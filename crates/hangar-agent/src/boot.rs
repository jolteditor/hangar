//! Starts a bay's system, as firmware and a boot loader would.
//!
//! What a container or a virtual machine starts with holds only the agent. The bay's system is in a volume or
//! disk at `/system`, and what is kept when that is replaced in one at `/data`.

use std::convert::Infallible;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, SHARED, User};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::unistd::{self, pivot_root};

use crate::enter::PATH;
use crate::{machine, shared};

pub const SYSTEM: &str = "/system";
const OLD_ROOT: &str = "/run/hangar/container";

/// Holds the name of the person's user.
pub const USER_FILE: &str = "/run/hangar/user";

/// Holds systemd units that last until the bay stops.
pub const UNITS: &str = "/run/systemd/system";

/// Starts a container bay. Never returns: the process becomes the system's `init`.
pub fn boot_container(boot: &Boot) -> Result<Infallible> {
    hand_out_controllers()?;
    bind("/", "/", MsFlags::MS_PRIVATE | MsFlags::MS_REC)?;
    bind(SYSTEM, SYSTEM, MsFlags::MS_BIND)?;
    prepare_system(boot)?;
    if Path::new(SHARED).exists() {
        let within = format!("{SYSTEM}{}", shared::GIVEN);
        fs::create_dir_all(&within)?;
        bind(SHARED, &within, MsFlags::MS_BIND | MsFlags::MS_REC)?;
    }
    unistd::chdir(SYSTEM)?;
    let old_root = format!(".{OLD_ROOT}");
    fs::create_dir_all(&old_root)?;
    pivot_root(".", old_root.as_str()).context("Couldn't enter the bay's system")?;
    unistd::chdir("/")?;
    umount2(OLD_ROOT, MntFlags::MNT_DETACH)?;
    fs::remove_dir(OLD_ROOT)?;
    if let Some(listen) = &boot.listen {
        machine::add_services(listen, &boot.agent_path)?;
        // Only the computer's own `root` may mount these.
        for unit in ["sys-kernel-config.mount", "sys-kernel-debug.mount", "sys-kernel-tracing.mount", "sys-fs-fuse-connections.mount"] {
            leave_out(unit)?;
        }
    }
    become_init(boot, &[("container", "docker")])
}

/// Goes on in the system, which has to be the root of the file system by now.
pub fn become_init(boot: &Boot, variables: &[(&str, &str)]) -> Result<Infallible> {
    name_host(&boot.host_name)?;
    add_user(&boot.user)?;
    shared::mount_all(&boot.shared, &boot.user.name, boot.owner)?;
    fs::write(USER_FILE, &boot.user.name)?;
    fs::create_dir_all(UNITS)?;
    // The kernel is not the system's own, which so has no modules for it. And a container sees the computer's own screen, where
    // it isn't to offer a sign-in.
    for unit in ["systemd-modules-load.service", "getty@.service", "autovt@.service"] {
        leave_out(unit)?;
    }
    // When memory runs out, the kernel ends a program. By default, systemd then ends all that was started with it.
    let scopes = Path::new(UNITS).join("hangar-run-.scope.d");
    fs::create_dir_all(&scopes)?;
    // One that doesn't end when asked to would hold up the bay's stop for 90 s.
    fs::write(scopes.join("hangar.conf"), "[Scope]\nOOMPolicy=continue\nTimeoutStopSec=5\n")?;
    let error = Command::new("/sbin/init").env_clear().envs(variables.iter().copied()).env("PATH", PATH).exec();
    Err(error).context("Couldn't start /sbin/init")
}

/// Has systemd not start a unit.
fn leave_out(unit: &str) -> Result<()> {
    Ok(symlink("/dev/null", Path::new(UNITS).join(unit))?)
}

/// Lets control groups limit memory and processors. Only a group without processes can hand that on, and
/// the bay's top one gets those of `docker exec`, unless it has done so before.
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

/// Puts what the bay has besides its system into it, at `/system`: the data, devices and Hangar's files.
pub fn prepare_system(boot: &Boot) -> Result<()> {
    let within = |path: &str| format!("{SYSTEM}{path}");
    for (data, path) in [("/data/home", "/home"), ("/data/hangar", "/var/lib/hangar")] {
        fs::create_dir_all(data)?;
        fs::create_dir_all(within(path))?;
        bind(data, &within(path), MsFlags::MS_BIND)?;
    }
    fs::create_dir_all(within("/run"))?;
    mount(Some("tmpfs"), within("/run").as_str(), Some("tmpfs"), MsFlags::MS_NOSUID | MsFlags::MS_NODEV, Some("mode=755"))
        .context("Couldn't mount /run")?;
    fs::create_dir_all(within("/run/hangar"))?;

    let agent = within(&boot.agent_path);
    fs::copy("/proc/self/exe", &agent).context("Couldn't copy the agent")?;
    fs::set_permissions(&agent, Permissions::from_mode(0o755))?;

    // Unless the person uses a DNS service of their own, which links the file elsewhere.
    let resolv = within("/etc/resolv.conf");
    if !fs::symlink_metadata(&resolv).is_ok_and(|file| file.is_symlink()) {
        match &boot.name_server {
            Some(address) => fs::write(&resolv, format!("nameserver {address}\n")),
            None => fs::copy("/etc/resolv.conf", &resolv).map(drop),
        }
        .context("Couldn't set up DNS")?;
    }
    for path in ["/proc", "/sys", "/dev"] {
        fs::create_dir_all(within(path))?;
        bind(path, &within(path), MsFlags::MS_MOVE)?;
    }
    Ok(())
}

pub fn bind(from: &str, to: &str, flags: MsFlags) -> Result<()> {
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

/// Adds the person's user, who may use `sudo` without a password, if the system has none of that name. In a
/// new system, the user gets the home that is already there.
fn add_user(user: &User) -> Result<()> {
    if unistd::User::from_name(&user.name)?.is_some() {
        return Ok(());
    }
    let id = user.id.to_string();
    let mut command = Command::new("useradd");
    command.env("PATH", PATH).args(["--create-home", "--shell", "/bin/bash"]);
    if unistd::User::from_uid(user.id.into())?.is_none() {
        command.args(["--uid", &id]);
    }
    // Files that are shared with a VM belong to a group of the same ID. By itself, useradd chooses none as low as a Mac's user has.
    let mut group = Command::new("groupadd");
    group.env("PATH", PATH).args(["--gid", &id, &user.name]).stderr(Stdio::null());
    if group.status().is_ok_and(|status| status.success()) {
        command.args(["--gid", &id]);
    } else {
        command.arg("--user-group");
    }
    let output = command.arg(&user.name).output().context("Couldn't run useradd")?;
    if !output.status.success() {
        bail!("Couldn't add the user {}: {}", user.name, String::from_utf8_lossy(&output.stderr).trim());
    }
    let user_added = unistd::User::from_name(&user.name)?.context("useradd added no user")?;
    let owner = fs::metadata(&user_added.dir)?.uid();
    // The user may have had another ID in the system before.
    if owner != user_added.uid.as_raw() {
        let mut command = Command::new("chown");
        command.env("PATH", PATH).args(["--recursive", "--no-dereference", &format!("--from={owner}"), &format!("{}:", user.name)]);
        if !command.arg(&user_added.dir).status()?.success() {
            bail!("Couldn't give the home to the user {}", user.name);
        }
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
