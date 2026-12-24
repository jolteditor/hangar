//! What a VM bay needs that a container has from Docker: a first process, a way in, and the time.

use std::convert::Infallible;
use std::fs::{self, File, Permissions};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{AGENT_PORT, Boot, Start};
use nix::mount::{MsFlags, mount};
use nix::sys::reboot::{RebootMode, reboot};
use nix::sys::time::TimeSpec;
use nix::time::{ClockId, clock_settime};
use nix::unistd;

use crate::boot::{SYSTEM, UNITS, become_init, bind, prepare_system};
use crate::{install, space};

/// What the kernel starts, with nothing but this, [`START`] and `/dev/null` in its file system.
pub const INIT: &str = "/init";

const START: &str = "/start.json";

const TIME_TO_GET_CONSOLE: Duration = Duration::from_secs(5);

/// The block size of the empty file system that Hangar's disks begin with.
const BLOCK: u64 = 4096;

/// The first process of a virtual machine, which ends with it.
pub fn run() -> ! {
    let Err(error) = start();
    // It goes to the console, whose end the command shows.
    eprintln!("hangar: {error:#}");
    power_off()
}

pub fn power_off() -> ! {
    unistd::sync();
    let _ = reboot(RebootMode::RB_POWER_OFF);
    std::process::exit(1)
}

fn start() -> Result<Infallible> {
    for (kind, path) in [("proc", "/proc"), ("sysfs", "/sys"), ("devtmpfs", "/dev")] {
        fs::create_dir_all(path)?;
        mount(Some(kind), path, Some(kind), MsFlags::empty(), None::<&str>).with_context(|| format!("Couldn't mount {path}"))?;
    }
    open_console()?;
    let start = serde_json::from_slice(&fs::read(START)?).context("Couldn't read how to start")?;
    mount_disk("vda", SYSTEM)?;
    mount_disk("vdb", "/data")?;
    match start {
        Start::Boot(boot) => boot_machine(&boot),
        Start::Install => {
            install::serve(install::wait()?, install::LAYERS_DISK)?;
            power_off()
        }
    }
}

/// Has this process write to the console. The kernel may have started it before there was one.
fn open_console() -> Result<()> {
    let start = Instant::now();
    let console = loop {
        match File::options().read(true).write(true).open("/dev/console") {
            Ok(console) => break console,
            Err(_) if start.elapsed() < TIME_TO_GET_CONSOLE => thread::sleep(Duration::from_millis(1)),
            Err(error) => return Err(error).context("There is no console"),
        }
    };
    unistd::dup2_stdin(&console)?;
    unistd::dup2_stdout(&console)?;
    Ok(unistd::dup2_stderr(&console)?)
}

/// Mounts a disk. Its file system grows if the disk is larger.
fn mount_disk(name: &str, path: &str) -> Result<()> {
    fs::create_dir_all(path)?;
    // What is deleted is given back to the host at once.
    mount(Some(format!("/dev/{name}").as_str()), path, Some("ext4"), MsFlags::empty(), Some("discard,noinit_itable"))
        .with_context(|| format!("Couldn't mount the disk {name}"))?;
    let sectors: u64 = fs::read_to_string(format!("/sys/class/block/{name}/size"))?.trim().parse()?;
    // SAFETY: the request takes a pointer to a number of blocks.
    unsafe { resize(File::open(path)?.as_raw_fd(), &(sectors * 512 / BLOCK)) }.with_context(|| format!("Couldn't grow the disk {name}"))?;
    Ok(())
}

// `EXT4_IOC_RESIZE_FS`.
nix::ioctl_write_ptr!(resize, b'f', 16, u64);

/// Never returns: the process becomes the system's `init`.
fn boot_machine(boot: &Boot) -> Result<Infallible> {
    if let Some(limit) = boot.disk {
        space::hold_back(limit, space::AT_FIRST)?;
    }
    prepare_system(boot)?;
    // They take memory until the bay stops.
    for file in [INIT, START] {
        fs::remove_file(file)?;
    }
    // The kernel's first file system can't be swapped for another, only covered.
    unistd::chdir(SYSTEM)?;
    bind(".", "/", MsFlags::MS_MOVE)?;
    unistd::chroot(".")?;
    unistd::chdir("/")?;
    add_services(&format!("vsock::{AGENT_PORT}"), &boot.agent_path)?;
    add_own_services(boot)?;
    become_init(boot, &[])
}

/// Has the system start an agent for each connection to this address, which is one of systemd's.
pub fn add_services(listen: &str, agent: &str) -> Result<()> {
    let socket = format!(
        "[Unit]\nDescription=Connections of the hangar command\n\
         [Socket]\nListenStream={listen}\nSocketMode=0600\nAccept=yes\nMaxConnections=4096\nTriggerLimitIntervalSec=0\n\
         PollLimitIntervalSec=0\n"
    );
    // One that fails is told of by the command.
    let service = format!(
        "[Unit]\nDescription=A connection of the hangar command\nCollectMode=inactive-or-failed\n\
         [Service]\nExecStart=-{agent} connect\nStandardInput=socket\nStandardOutput=socket\nStandardError=journal\n\
         LogLevelMax=notice\nTasksMax=infinity\nLimitNOFILE=infinity\n"
    );
    add_unit("hangar-connect.socket", &socket, Some("sockets.target.wants"))?;
    add_unit("hangar-connect@.service", &service, None)
}

/// What only a machine needs.
fn add_own_services(boot: &Boot) -> Result<()> {
    let agent = &boot.agent_path;
    let clock = format!("[Unit]\nDescription=Hangar's clock\n[Service]\nExecStart={agent} clock\nRestart=on-failure\n");
    add_unit("hangar-clock.service", &clock, Some("multi-user.target.wants"))?;
    if let Some(limit) = boot.disk {
        let space =
            format!("[Unit]\nDescription=Hangar's limit for disks\n[Service]\nExecStart={agent} space {limit}\nRestart=on-failure\n");
        add_unit("hangar-space.service", &space, Some("sysinit.target.wants"))?;
    }
    Ok(())
}

fn add_unit(name: &str, text: &str, wanted_by: Option<&str>) -> Result<()> {
    let units = Path::new(UNITS);
    fs::create_dir_all(units)?;
    fs::write(units.join(name), text)?;
    if let Some(target) = wanted_by {
        fs::create_dir_all(units.join(target))?;
        symlink(units.join(name), units.join(target).join(name))?;
    }
    Ok(())
}

/// Lets systemd stop everything and shut the machine down.
pub fn power_off_system() -> Result<()> {
    let output = Command::new("systemctl").arg("poweroff").output().context("Couldn't run systemctl")?;
    if !output.status.success() {
        bail!("The bay can't shut down: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Never returns: with the connection as its standard streams, the process becomes the agent that is asked for.
pub fn connect() -> Result<Infallible> {
    // SAFETY: descriptor 0 is the connection. It is not closed here, as the agent goes on with it.
    let mut connection = ManuallyDrop::new(unsafe { UnixStream::from_raw_fd(0) });
    let path = |id: &str| format!("/run/hangar/agent-{id}");
    let id = hangar_proto::meet(
        &mut *connection,
        |id| Path::new(&path(id)).exists(),
        |id, program| {
            // Several may bring it at once.
            let new = format!("{}.{}", path(id), std::process::id());
            fs::write(&new, program)?;
            fs::set_permissions(&new, Permissions::from_mode(0o755))?;
            fs::rename(new, path(id))
        },
    )?;
    Err(Command::new(path(&id)).arg("serve").exec()).context("Couldn't start the agent")
}

/// Follows the host's clock, as the machine's own stands still while the host sleeps.
pub fn keep_time() -> Result<Infallible> {
    loop {
        // It has whole seconds, so it can't make the clock more exact than this.
        let host = host_time()?;
        let own = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        if (host as f64 + 0.5 - own).abs() > 1.6 {
            clock_settime(ClockId::CLOCK_REALTIME, TimeSpec::new(host, 0)).context("Couldn't set the clock")?;
        }
        thread::sleep(Duration::from_secs(5));
    }
}

/// In seconds since 1970.
fn host_time() -> Result<i64> {
    let time = fs::read_to_string("/sys/class/rtc/rtc0/since_epoch").context("The machine has no clock")?;
    Ok(time.trim().parse()?)
}
