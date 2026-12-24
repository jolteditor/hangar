//! Makes a bay's container itself, in a pod, where there is no Docker. The pod's `root` can do this as it has a user namespace of its own.

use std::convert::Infallible;
use std::fs::{self, File};
use std::os::fd::FromRawFd;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use hangar_proto::{AGENT, Contain, LOCK, Start};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, fcntl};
use nix::libc;
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, unshare};
use nix::sys::prctl::set_pdeathsig;
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{self, ForkResult, fork, pivot_root};

use crate::boot::{SYSTEM, bind, boot_container};
use crate::install::{self, LAYERS_FILE};

const GROUPS: &str = "/sys/fs/cgroup";

/// In which a group gets its share of the processors, in microseconds.
const PERIOD: u64 = 100_000;

/// Where the container's files are put together. What the pod has there isn't needed.
const ROOT: &str = "/tmp";

/// Runs until the container ends.
pub fn run(contain: &Contain) -> Result<ExitCode> {
    let is_bay = matches!(contain.start, Start::Boot(_));
    if is_bay {
        lock()?;
    }
    let group = make_group(contain, if is_bay { "bay" } else { "install" })?;
    let namespaces = [CloneFlags::CLONE_NEWNS, CloneFlags::CLONE_NEWPID, CloneFlags::CLONE_NEWUTS, CloneFlags::CLONE_NEWIPC];
    unshare(namespaces.into_iter().collect()).context("The pod may not make a container. It needs a user namespace of its own")?;
    // SAFETY: this process has only one thread.
    match unsafe { fork() }? {
        ForkResult::Child => {
            // Who ends the bay ends the process that holds the lock.
            set_pdeathsig(Signal::SIGKILL)?;
            // Only this process is in the group, as it can't limit what is in it otherwise.
            fs::write(group.join("cgroup.procs"), "0").context("Couldn't enter the bay's control group")?;
            unshare(CloneFlags::CLONE_NEWCGROUP)?;
            match start(contain)? {}
        }
        ForkResult::Parent { child } => {
            if is_bay {
                let _ = fs::remove_file(AGENT);
                symlink(format!("/proc/{child}/root{}", listen(contain)), AGENT)?;
            }
            let ended = loop {
                match waitpid(child, None) {
                    Err(Errno::EINTR) => {}
                    ended => break ended?,
                }
            };
            Ok(if matches!(ended, WaitStatus::Exited(_, 0)) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
    }
}

fn listen(contain: &Contain) -> &str {
    match &contain.start {
        Start::Boot(boot) => boot.listen.as_deref().unwrap_or_default(),
        Start::Install => "",
    }
}

/// Tells others that the bay runs.
fn lock() -> Result<()> {
    let file = File::options().write(true).create(true).truncate(false).open(LOCK)?;
    // SAFETY: it is a plain structure, and all zeros is the whole file.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    fcntl(&file, FcntlArg::F_SETLK(&lock)).context("The bay runs already")?;
    // Closing the file would end the lock.
    std::mem::forget(file);
    Ok(())
}

/// Makes the control group that is the top one which the container sees, with its limits.
fn make_group(contain: &Contain, name: &str) -> Result<PathBuf> {
    let (top, own) = (Path::new(GROUPS), Path::new(GROUPS).join(name));
    // Of an earlier container of this name, which has ended.
    remove_group(&own)?;
    fs::create_dir(&own).context("The pod may not make control groups. Its runtime class needs cgroup_writable")?;
    // Only a group without processes can hand on control of memory and processors.
    let others = top.join("host");
    fs::create_dir_all(&others)?;
    for process in fs::read_to_string(top.join("cgroup.procs"))?.lines() {
        // It may have ended.
        let _ = fs::write(others.join("cgroup.procs"), process);
    }
    for controller in fs::read_to_string(top.join("cgroup.controllers"))?.split_whitespace() {
        let _ = fs::write(top.join("cgroup.subtree_control"), format!("+{controller}"));
    }
    if let Some(memory) = contain.memory {
        // Of the pod's own limit, the kernel would end all that is in the pod at once.
        fs::write(own.join("memory.max"), memory.to_string()).context("The pod may not limit the bay's memory")?;
    }
    if let Some(processors) = contain.processors {
        fs::write(own.join("cpu.max"), format!("{} {PERIOD}", u64::from(processors) * PERIOD))
            .context("The pod may not limit the bay's processors")?;
    }
    Ok(own)
}

fn remove_group(group: &Path) -> Result<()> {
    let Ok(entries) = fs::read_dir(group) else { return Ok(()) };
    for entry in entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())) {
        remove_group(&entry.path())?;
    }
    // Its last process may still be ending.
    for _ in 0..200 {
        match fs::remove_dir(group) {
            Err(error) if error.raw_os_error() == Some(libc::EBUSY) => thread::sleep(Duration::from_millis(10)),
            _ => return Ok(()),
        }
    }
    bail!("{} is still in use", group.display())
}

/// The container's first process. It has the files that one of Docker's would have.
fn start(contain: &Contain) -> Result<Infallible> {
    bind("/", "/", MsFlags::MS_PRIVATE | MsFlags::MS_REC)?;
    let within = |path: &str| format!("{ROOT}{path}");
    // The pod's folder for temporary files is covered by this.
    let folder = std::env::current_dir()?;
    mount(Some("tmpfs"), ROOT, Some("tmpfs"), MsFlags::empty(), Some("mode=755")).context("Couldn't mount the container's files")?;
    for path in [SYSTEM, "/data", "/proc", "/sys", "/dev", "/etc", "/run", "/tmp"] {
        fs::create_dir(within(path))?;
    }
    for (part, path) in [(&contain.system, SYSTEM), (&contain.data, "/data")] {
        let part = folder.join(part);
        bind(part.to_str().context("The folder has no usual name")?, &within(path), MsFlags::MS_BIND)?;
    }
    fs::copy("/etc/resolv.conf", within("/etc/resolv.conf"))?;
    let kernel = |kind: &str, path: &str| {
        mount(Some(kind), within(path).as_str(), Some(kind), MsFlags::empty(), None::<&str>)
            .with_context(|| format!("Couldn't mount {path}"))
    };
    kernel("proc", "/proc")?;
    mount_sys(&within("/sys"))?;
    kernel("cgroup2", GROUPS)?;
    make_devices(&within("/dev"))?;
    if matches!(contain.start, Start::Install) {
        fs::write(within(LAYERS_FILE), "")?;
        let layers = folder.join(LAYERS_FILE.trim_start_matches('/'));
        bind(layers.to_str().context("The folder has no usual name")?, &within(LAYERS_FILE), MsFlags::MS_BIND)?;
    }
    unistd::chdir(ROOT)?;
    // Without another place for the old one, it is on top of the new one, and goes with this.
    pivot_root(".", ".").context("Couldn't enter the container")?;
    umount2(".", MntFlags::MNT_DETACH)?;
    unistd::chdir("/")?;
    match &contain.start {
        Start::Boot(boot) => {
            unistd::sethostname(&boot.host_name)?;
            boot_container(boot)
        }
        Start::Install => {
            // SAFETY: descriptor 0 is the connection, and nothing else uses it.
            install::serve(unsafe { File::from_raw_fd(0) }, LAYERS_FILE)?;
            std::process::exit(0)
        }
    }
}

/// Where the pod's own can only be read, so can this one.
pub fn mount_sys(path: &str) -> Result<()> {
    let mount = |flags| mount(Some("sysfs"), path, Some("sysfs"), flags, None::<&str>);
    match mount(MsFlags::empty()) {
        Err(Errno::EPERM) => mount(MsFlags::MS_RDONLY),
        result => result,
    }
    .context("Couldn't mount /sys")
}

/// The devices that Docker gives every container. They are those of the pod.
fn make_devices(dev: &str) -> Result<()> {
    mount(Some("tmpfs"), dev, Some("tmpfs"), MsFlags::MS_NOSUID, Some("mode=755"))?;
    for name in ["null", "zero", "full", "random", "urandom", "tty"] {
        fs::write(format!("{dev}/{name}"), "")?;
        bind(&format!("/dev/{name}"), &format!("{dev}/{name}"), MsFlags::MS_BIND)?;
    }
    for (kind, name, options) in
        [("devpts", "pts", "newinstance,ptmxmode=0666,mode=0620,gid=5"), ("tmpfs", "shm", "mode=1777"), ("mqueue", "mqueue", "")]
    {
        let path = format!("{dev}/{name}");
        fs::create_dir(&path)?;
        mount(Some(kind), path.as_str(), Some(kind), MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC, Some(options))
            .with_context(|| format!("Couldn't mount /dev/{name}"))?;
    }
    for (name, target) in [
        ("ptmx", "pts/ptmx"),
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        symlink(target, format!("{dev}/{name}"))?;
    }
    Ok(())
}
