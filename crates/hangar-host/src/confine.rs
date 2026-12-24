//! Confines the hosts of bays with systemd.
//!
//! What a guest that breaks out of its VM finds is this: a user that owns nothing but the bay's files, no privileges and no way to get
//! any, no device but `/dev/kvm`, no way into private networks or to this machine, and no port to listen on.

use std::ffi::OsString;
use std::fs;
use std::net::{IpAddr, TcpListener};
use std::os::unix::fs::{MetadataExt, lchown};
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use hangar_types::Size;

use crate::machine::{Folders, Record};

/// The first of the users that bays have here, which prepares templates. Systemd leaves these IDs to others.
const FIRST_USER: u32 = 1_900_000_000;

/// What isn't the internet.
const PRIVATE: &str = "0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.168.0.0/16 198.18.0.0/15 \
                       224.0.0.0/3 ::/127 64:ff9b::/96 64:ff9b:1::/48 fc00::/7 fe80::/10 ff00::/8";

/// The same for all.
const PROPERTIES: &[&str] = &[
    "Type=exec",
    "Slice=hangar.slice",
    "NoNewPrivileges=yes",
    // For `setpriv`, which gives them up.
    "CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP",
    "DevicePolicy=closed",
    "DeviceAllow=/dev/kvm rw",
    "ProtectSystem=strict",
    "ProtectHome=yes",
    "PrivateTmp=yes",
    "PrivateIPC=yes",
    "ProtectProc=invisible",
    "ProtectKernelTunables=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectControlGroups=yes",
    "ProtectHostname=yes",
    "RestrictNamespaces=yes",
    "RestrictRealtime=yes",
    "RestrictSUIDSGID=yes",
    "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
    "SocketBindDeny=any",
    "LockPersonality=yes",
    "SystemCallArchitectures=native",
    "SystemCallFilter=@system-service",
    "SystemCallFilter=~@privileged",
    "SystemCallFilter=@setuid capset",
    "SystemCallErrorNumber=EPERM",
    "TasksMax=4096",
    "LimitNOFILE=524288",
];

pub struct Confinement {
    /// What bays may reach although it is private.
    allowed: String,
    /// The group that may use `/dev/kvm`.
    group: u32,
}

impl Confinement {
    pub fn new(folders: &Folders, allow: Vec<String>) -> Result<Self> {
        if !nix::unistd::getuid().is_root() {
            bail!("This has to run as root, to give each bay a user of its own. To try Hangar out without that, add --unconfined");
        }
        // Names are looked up there.
        let settings = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
        let resolvers = settings.lines().filter_map(|line| line.strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok());
        let allowed: Vec<_> = allow.into_iter().chain(resolvers.map(|address| address.to_string())).collect();
        let new = Self { allowed: allowed.join(" "), group: fs::metadata("/dev/kvm").context("This machine can't run VMs")?.gid() };
        new.own(&folders.data.join("templates"), 0)?;
        new.check()?;
        Ok(new)
    }

    /// Makes sure that the network is closed from there. A systemd that can't do it only says so in its log.
    fn check(&self) -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut command = self.command("hangar-check");
        self.run_as(command.args(["--wait", "--pipe"]), 0)?;
        let output = command.arg("probe").arg(listener.local_addr()?.to_string()).output().context("Couldn't run systemd-run")?;
        if !output.status.success() {
            bail!("Bays can't be confined on this machine: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    }

    /// The start of a command that makes a unit. What the unit runs is missing.
    fn command(&self, unit: &str) -> Command {
        let mut command = Command::new("systemd-run");
        command.args(["--quiet", "--collect", "--unit", unit]);
        for property in PROPERTIES {
            command.args(["--property", property]);
        }
        command.args(["--property", &format!("IPAddressDeny={PRIVATE}"), "--property", &format!("IPAddressAllow={}", self.allowed)]);
        command
    }

    /// Has the unit run this program as one of the bays' users. Systemd itself wants users to have accounts.
    fn run_as(&self, command: &mut Command, number: u32) -> Result<()> {
        let user = (FIRST_USER + number).to_string();
        command.args(["--", "setpriv", "--reuid", &user, "--regid", &user, "--groups", &self.group.to_string()]);
        command.args(["--inh-caps=-all", "--bounding-set=-all", "--no-new-privs", "--"]).arg(hangar_bay::program()?);
        Ok(())
    }

    /// The start of a command that prepares templates, and writes its output here.
    pub fn prepare(&self, folders: &Folders) -> Result<Command> {
        let mut command = self.command(&format!("hangar-template-{}", unique()));
        command.args(["--wait", "--pipe", "--property", "UMask=0022", "--property"]);
        command.arg(property("ReadWritePaths=", &folders.data.join("templates")));
        self.run_as(&mut command, 0)?;
        Ok(command)
    }

    /// Gives a file or a folder, without what is in it, to one of the bays' users. A link stays what it is: the user could have made it
    /// lead to anything.
    pub fn own(&self, path: &Path, number: u32) -> Result<()> {
        let user = Some(FIRST_USER + number);
        lchown(path, user, user).with_context(|| format!("Couldn't give away {}", path.display()))
    }

    pub fn start(&self, folders: &Folders, id: &str, record: &Record) -> Result<()> {
        if systemctl(&["is-active", "--quiet", &unit(id)])? {
            return Ok(());
        }
        // One that is just being started again counts as running too.
        if systemctl(&["is-failed", "--quiet", &unit(id)])? {
            systemctl(&["reset-failed", &unit(id)])?;
        }
        let folder = folders.bay(id);
        let mut command = self.command(&unit(id));
        for property in ["UMask=0077", "Restart=always", "RestartSec=1", "KillMode=mixed", "TimeoutStopSec=45"] {
            command.args(["--property", property]);
        }
        command.args(["--property", &memory(record.size), "--property"]).arg(property("ReadWritePaths=", &folder));
        self.run_as(&mut command, record.number)?;
        command.arg("bay").arg("--folder").arg(&folder).arg("--common").arg(&folders.data);
        let output = command.arg("--through").arg(&folders.server).output().context("Couldn't run systemd-run")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            // It waits to be started again.
            if error.contains("already loaded") {
                return Ok(());
            }
            bail!("{}", error.trim());
        }
        Ok(())
    }

    /// Only ever allows more, as the bay may still have its old size. It gets what is right when its host is started again.
    pub fn allow(&self, id: &str, size: Size) -> Result<()> {
        let output = Command::new("systemctl").args(["show", "--property=MemoryMax", "--value", &unit(id)]).output()?;
        let now: u64 = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap_or(0);
        if most_memory(size) > now {
            systemctl(&["set-property", "--runtime", &unit(id), &memory(size)])?;
        }
        Ok(())
    }

    pub fn end(&self, id: &str) -> Result<()> {
        systemctl(&["stop", &unit(id)])?;
        if systemctl(&["is-active", "--quiet", &unit(id)])? {
            bail!("The bay's host doesn't end");
        }
        Ok(())
    }
}

fn unit(id: &str) -> String {
    format!("hangar-bay-{id}.service")
}

fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

fn property(name: &str, path: &Path) -> OsString {
    let mut property = OsString::from(name);
    property.push(path);
    property
}

/// The VM's memory, and what the programs need that run it.
fn most_memory(size: Size) -> u64 {
    size.memory + size.memory / 4 + (1 << 30)
}

fn memory(size: Size) -> String {
    format!("MemoryMax={}", most_memory(size))
}

/// Whether it succeeded.
fn systemctl(arguments: &[&str]) -> Result<bool> {
    let output = Command::new("systemctl").args(arguments).output().context("Couldn't run systemctl")?;
    Ok(output.status.success())
}
