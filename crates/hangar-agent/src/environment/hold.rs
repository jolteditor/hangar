//! Makes an environment's namespaces, and keeps them until it is stopped.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use nix::errno::Errno;
use nix::libc;
use nix::mount::{MsFlags, mount};
use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{Pid, sethostname};

use super::{OWN, Settings, complete, kept, running};
use crate::program::notify_ready;

/// All addresses of environments. Each has four, of which two are used.
const NETWORK: &str = "10.213.0.0/16";

/// How many environments there are addresses for.
pub const MOST: u16 = 1 << 14;

/// The address of the bay and that of the environment, in the network that only they share.
fn addresses(number: u16) -> [String; 2] {
    [1, 2].map(|host| {
        let address = number * 4 + host;
        format!("10.213.{}.{}", address >> 8, address & 255)
    })
}

/// Runs as a service, with one thread.
pub fn hold(settings: &Settings) -> Result<()> {
    let (mut made, tell_made) = io::pipe()?;
    let (mut connected, tell_connected) = io::pipe()?;
    let namespaces = libc::CLONE_NEWNS | libc::CLONE_NEWNET | libc::CLONE_NEWPID | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
    // SAFETY: like `fork`, and this process has only one thread.
    let child = Errno::result(unsafe { libc::syscall(libc::SYS_clone, namespaces | libc::SIGCHLD, 0, 0, 0, 0) })?;
    if child == 0 {
        drop((made, tell_connected));
        // SAFETY: only sets what happens when the parent ends: this ends too, and with it all in the namespace.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
        let result = connected.read(&mut [0]).map_err(Into::into).and_then(|_| set_up(settings));
        if let Err(error) = result {
            eprintln!("hangar: {error:#}");
            std::process::exit(1);
        }
        let _ = (&tell_made).write_all(b"1");
        drop(tell_made);
        reap();
    }
    drop((connected, tell_made));
    connect(settings, child as i32)?;
    drop(tell_connected);
    if made.read(&mut [0])? == 0 {
        bail!("Couldn't set up the environment");
    }
    fs::write(running(&settings.name).join("init"), child.to_string())?;
    notify_ready()?;
    match waitpid(Pid::from_raw(child as i32), None)? {
        status @ (WaitStatus::Exited(..) | WaitStatus::Signaled(..)) => bail!("The environment ended: {status:?}"),
        _ => Ok(()),
    }
}

/// Joins the environment's network to the bay's.
fn connect(settings: &Settings, child: i32) -> Result<()> {
    let (interface, [own, _]) = (format!("hangar{}", settings.number), addresses(settings.number));
    // Left by one that didn't stop properly.
    let _ = complete(Command::new("ip").args(["link", "delete", &interface]));
    ip(&["link", "add", &interface, "type", "veth", "peer", "name", "eth0", "netns", &child.to_string()])?;
    ip(&["address", "add", &format!("{own}/30"), "dev", &interface])?;
    ip(&["link", "set", &interface, "up"])?;
    fs::write("/proc/sys/net/ipv4/ip_forward", "1")?;
    // A Docker of the bay itself would refuse what isn't its own.
    rule(&["FORWARD", "--source", NETWORK, "--jump", "ACCEPT"], "filter")?;
    rule(&["FORWARD", "--destination", NETWORK, "--jump", "ACCEPT"], "filter")?;
    rule(&["POSTROUTING", "--source", NETWORK, "!", "--destination", NETWORK, "--jump", "MASQUERADE"], "nat")
}

fn ip(arguments: &[&str]) -> Result<()> {
    complete(Command::new("ip").args(arguments))
}

/// Adds the rule in front of others, unless it is there.
fn rule(rule: &[&str], table: &str) -> Result<()> {
    let iptables = |action: &str| {
        let mut command = Command::new("iptables");
        command.args(["--wait", "--table", table, action]).args(rule);
        command
    };
    if complete(&mut iptables("--check")).is_err() {
        complete(&mut iptables("--insert"))?;
    }
    Ok(())
}

/// Runs in the new namespaces.
fn set_up(settings: &Settings) -> Result<()> {
    // What is mounted in the bay later comes here too, but not the other way around.
    mount_at(None, "/", None, MsFlags::MS_SLAVE | MsFlags::MS_REC, None)?;
    let own = running(&settings.name);
    mount_at(own.to_str(), OWN, None, MsFlags::MS_BIND, None)?;
    mount_at(Some("proc"), "/proc", Some("proc"), MsFlags::empty(), None)?;

    // Shows the environment's network devices. The control groups in it are kept.
    let groups = own.join("cgroup");
    fs::create_dir(&groups)?;
    let groups = groups.to_str().context("A folder's name isn't text")?;
    mount_at(Some("/sys/fs/cgroup"), groups, None, MsFlags::MS_BIND, None)?;
    mount_at(Some("sysfs"), "/sys", Some("sysfs"), MsFlags::empty(), None)?;
    mount_at(Some(groups), "/sys/fs/cgroup", None, MsFlags::MS_MOVE, None)?;

    let limits = MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
    mount_at(Some("tmpfs"), "/dev/shm", Some("tmpfs"), limits, Some("mode=1777"))?;
    if Path::new("/dev/mqueue").exists() {
        mount_at(Some("mqueue"), "/dev/mqueue", Some("mqueue"), limits, None)?;
    }
    let temporary = kept(&settings.name).join("tmp");
    let _ = fs::remove_dir_all(&temporary);
    fs::create_dir(&temporary)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o1777))?;
    mount_at(temporary.to_str(), "/tmp", None, MsFlags::MS_BIND, None)?;

    sethostname(&settings.name)?;
    let [gateway, address] = addresses(settings.number);
    ip(&["link", "set", "lo", "up"])?;
    ip(&["address", "add", &format!("{address}/30"), "dev", "eth0"])?;
    ip(&["link", "set", "eth0", "up"])?;
    ip(&["route", "add", "default", "via", &gateway])
}

fn mount_at(from: Option<&str>, to: &str, kind: Option<&str>, flags: MsFlags, options: Option<&str>) -> Result<()> {
    mount(from, to, kind, flags, options).with_context(|| format!("Couldn't mount {to}"))
}

/// As the first process of the environment, takes the exit codes of programs that nobody else waits for.
fn reap() -> ! {
    let children = SigSet::from(Signal::SIGCHLD);
    let _ = sigprocmask(SigmaskHow::SIG_BLOCK, Some(&children), None);
    loop {
        while matches!(waitpid(None, Some(WaitPidFlag::WNOHANG)), Ok(status) if status != WaitStatus::StillAlive) {}
        let _ = children.wait();
    }
}
