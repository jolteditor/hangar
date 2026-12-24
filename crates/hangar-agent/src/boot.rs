//! Starts a container box's system, as a virtual machine's firmware and boot loader would.
//!
//! The container's own files hold only the agent. The box's system is in a volume at `/system`, and what
//! is kept when that is replaced in one at `/data`.

use std::convert::Infallible;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, User};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::unistd::{self, pivot_root};

use crate::enter::PATH;

const SYSTEM: &str = "/system";
const OLD_ROOT: &str = "/run/hangar/container";

/// Holds the name of the person's user.
pub const USER_FILE: &str = "/run/hangar/user";

/// Never returns: the process becomes the system's `init`.
pub fn boot(boot: &Boot) -> Result<Infallible> {
    hand_out_controllers()?;
    enter_system(boot)?;
    name_host(&boot.host_name)?;
    add_user(&boot.user)?;
    fs::write(USER_FILE, &boot.user.name)?;
    // Containers use the host's kernel, whose modules aren't the box's to load.
    let units = Path::new("/run/systemd/system");
    fs::create_dir_all(units)?;
    symlink("/dev/null", units.join("systemd-modules-load.service"))?;
    let error = Command::new("/sbin/init").env_clear().env("container", "docker").env("PATH", PATH).exec();
    Err(error).context("Couldn't start /sbin/init")
}

/// Lets control groups limit memory and processors. Only a group without processes can hand that on, and
/// the box's top one gets those of `docker exec`, unless it has done so before.
fn hand_out_controllers() -> Result<()> {
    let top = Path::new("/sys/fs/cgroup");
    let Ok(controllers) = fs::read_to_string(top.join("cgroup.controllers")) else { return Ok(()) };
    // Where systemd would put itself.
    let own = top.join("init.scope");
    fs::create_dir_all(&own)?;
    fs::write(own.join("cgroup.procs"), "0")?;
    for controller in controllers.split_whitespace() {
        // Some can't be handed on everywhere.
        let _ = fs::write(top.join("cgroup.subtree_control"), format!("+{controller}"));
    }
    Ok(())
}

/// Makes the volume the root of the file system, with the container's devices and Hangar's files in it.
fn enter_system(boot: &Boot) -> Result<()> {
    let within = |path: &str| format!("{SYSTEM}{path}");
    bind("/", "/", MsFlags::MS_PRIVATE | MsFlags::MS_REC)?;
    bind(SYSTEM, SYSTEM, MsFlags::MS_BIND)?;
    for (data, path) in [("/data/home", "/home"), ("/data/hangar", "/var/lib/hangar")] {
        fs::create_dir_all(data)?;
        fs::create_dir_all(within(path))?;
        bind(data, &within(path), MsFlags::MS_BIND)?;
    }
    fs::create_dir_all(within("/run"))?;
    mount(Some("tmpfs"), within("/run").as_str(), Some("tmpfs"), MsFlags::MS_NOSUID | MsFlags::MS_NODEV, Some("mode=755"))
        .context("Couldn't mount /run")?;
    fs::create_dir_all(within(OLD_ROOT))?;

    let agent = within(&boot.agent_path);
    fs::copy("/proc/self/exe", &agent).context("Couldn't copy the agent")?;
    fs::set_permissions(&agent, Permissions::from_mode(0o755))?;
    for path in ["/proc", "/sys", "/dev"] {
        fs::create_dir_all(within(path))?;
        bind(path, &within(path), MsFlags::MS_MOVE)?;
    }

    // Unless the person uses a DNS service of their own, which links the file elsewhere.
    let resolv = within("/etc/resolv.conf");
    if !fs::symlink_metadata(&resolv).is_ok_and(|file| file.is_symlink()) {
        fs::copy("/etc/resolv.conf", &resolv).context("Couldn't set up DNS")?;
    }

    unistd::chdir(SYSTEM)?;
    pivot_root(".", OLD_ROOT.trim_start_matches('/')).context("Couldn't enter the box's system")?;
    unistd::chdir("/")?;
    umount2(OLD_ROOT, MntFlags::MNT_DETACH)?;
    fs::remove_dir(OLD_ROOT)?;
    Ok(())
}

fn bind(from: &str, to: &str, flags: MsFlags) -> Result<()> {
    mount(Some(from), to, None::<&str>, flags, None::<&str>).with_context(|| format!("Couldn't mount {from} at {to}"))
}

fn name_host(name: &str) -> Result<()> {
    fs::write("/etc/hostname", format!("{name}\n"))?;
    add_host(name)
}

/// Has the name lead to the computer that asks. `sudo` looks up the name of its own.
pub fn add_host(name: &str) -> Result<()> {
    let hosts = fs::read_to_string("/etc/hosts").unwrap_or_default();
    let named = |line: &str| line.split('#').next().unwrap_or_default().split_whitespace().skip(1).any(|other| other == name);
    if !hosts.lines().any(named) {
        let start = if hosts.trim().is_empty() { "127.0.0.1 localhost\n::1 localhost\n" } else { hosts.as_str() };
        fs::write("/etc/hosts", format!("{}\n127.0.1.1 {name}\n", start.trim_end()))?;
    }
    Ok(())
}

pub fn remove_host(name: &str) -> Result<()> {
    let hosts = fs::read_to_string("/etc/hosts").unwrap_or_default();
    let others: Vec<_> = hosts.lines().filter(|line| *line != format!("127.0.1.1 {name}")).collect();
    Ok(fs::write("/etc/hosts", others.join("\n") + "\n")?)
}

/// Adds the person's user, who may use `sudo` without a password, if the system has none of that name. A
/// new system then uses the home that is already there.
fn add_user(user: &User) -> Result<()> {
    if unistd::User::from_name(&user.name)?.is_some() {
        return Ok(());
    }
    let mut command = Command::new("useradd");
    command.env("PATH", PATH).args(["--create-home", "--user-group", "--shell", "/bin/bash"]);
    if unistd::User::from_uid(user.id.into())?.is_none() {
        command.args(["--uid", &user.id.to_string()]);
    }
    let output = command.arg(&user.name).output().context("Couldn't run useradd")?;
    if !output.status.success() {
        bail!("Couldn't add the user {}: {}", user.name, String::from_utf8_lossy(&output.stderr).trim());
    }
    if Path::new("/etc/sudoers.d").is_dir() {
        let file = "/etc/sudoers.d/hangar";
        fs::write(file, format!("{} ALL=(ALL) NOPASSWD: ALL\n", user.name))?;
        fs::set_permissions(file, Permissions::from_mode(0o440))?;
    }
    // Keeps the user's own services (`systemctl --user`) running without a login.
    fs::create_dir_all("/var/lib/systemd/linger")?;
    fs::write(format!("/var/lib/systemd/linger/{}", user.name), "")?;
    Ok(())
}
