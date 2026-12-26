//! Environments: parts of the bay with a network, process IDs, a `/tmp` and a Docker of their own.
//!
//! Each is a systemd slice, which holds:
//!
//! - `hangar-env-NAME.service`, whose process makes the namespaces and keeps them (`hold`). The programs
//!   and the shells of terminals are below it too, in control groups of their own.
//! - `hangar-docker-NAME.service`, its Docker, which systemd starts at the first use of its socket.
//! - A service for each of its terminals.
//!
//! What is kept of it is in [`KEPT`], and what is gone when it stops in [`RUNNING`]. In the environment,
//! its folder in the latter is also at [`OWN`].

mod clean;
mod docker;
mod hold;
mod tools;
mod watch;

use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, chown, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Change, EnvironmentInfo, EnvironmentStatus, Limits};
use nix::errno::Errno;
use nix::libc;
use nix::sched::{CloneFlags, setns};
use nix::unistd::User;
use serde::{Deserialize, Serialize};

pub use clean::clean;
pub use docker::serve as serve_docker;
pub use hold::hold;
pub use watch::watch;

use tools::folder as docker_folder;

use crate::boot::USER_FILE;
use crate::images;
use crate::program::Group;

const KEPT: &str = "/var/lib/hangar/environments";

/// Where the bay's data is mounted, until it shuts down.
pub const DATA: &str = "/var/lib/hangar";

const RUNNING: &str = "/run/hangar/environments";
const OWN: &str = "/run/hangar/environment";

/// The name of the file with an environment's [`Settings`].
const SETTINGS: &str = "settings.json";

/// The name of the file with the version of Docker that a running environment uses.
const DOCKER_VERSION: &str = "docker-version";

/// How long programs have to end by themselves when an environment stops.
const TIME_TO_END: Duration = Duration::from_secs(5);

/// How long the kernel may take to freeze an environment. It waits for programs that are in the middle of something.
const TIME_TO_FREEZE: Duration = Duration::from_secs(10);

/// Told what is being done, for the person who waits.
pub type Progress<'a> = &'a mut dyn FnMut(&str) -> Result<()>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Settings {
    name: String,
    folder: String,
    created: u64,
    /// Makes its addresses. No two environments have the same.
    number: u16,
    limits: Limits,
}

pub fn create(name: &str, folder: &str, progress: Progress) -> Result<()> {
    check_name(name)?;
    let lock = lock()?;
    if kept(name).exists() {
        bail!("There is already an environment named {name}");
    }
    let user = person()?;
    let folder = resolve(folder, &user.dir, &user.dir);
    make_folder(&folder, &user)?;
    let used: Vec<_> = all()?.into_iter().map(|settings| settings.number).collect();
    let number = (0..hold::MOST).find(|number| !used.contains(number)).context("There are too many environments")?;
    let created = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let settings =
        Settings { name: name.to_owned(), folder: folder.to_string_lossy().into_owned(), created, number, limits: Limits::default() };
    let new = Path::new(KEPT).join(format!(".new-{name}"));
    let _ = fs::remove_dir_all(&new);
    fs::create_dir_all(&new)?;
    fs::write(new.join(SETTINGS), serde_json::to_vec_pretty(&settings)?)?;
    fs::rename(new, kept(name))?;
    drop(lock);
    start(name, progress)
}

pub fn list() -> Result<Vec<EnvironmentInfo>> {
    let mut environments: Vec<_> = all()?
        .into_iter()
        .map(|Settings { name, folder, created, limits, .. }| EnvironmentInfo { status: status(&name), name, folder, created, limits })
        .collect();
    environments.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(environments)
}

pub fn change(name: &str, change: Change, progress: Progress) -> Result<()> {
    settings(name)?;
    match change {
        Change::Start => start(name, progress),
        Change::Stop => stop(name),
        Change::Freeze => {
            let _lock = lock()?;
            freeze(name)
        }
        Change::Thaw => {
            let _lock = lock()?;
            thaw(name)
        }
        Change::Remove => remove(name),
    }
}

/// Changes the limits that are given, to none if zero.
pub fn limit(name: &str, limits: Limits) -> Result<()> {
    let _lock = lock()?;
    let mut settings = settings(name)?;
    if let Some(memory) = limits.memory {
        settings.limits.memory = Some(memory).filter(|&memory| memory > 0);
    }
    if let Some(processors) = limits.processors {
        settings.limits.processors = Some(processors).filter(|&processors| processors > 0.0);
    }
    let new = kept(name).join("settings.new");
    fs::write(&new, serde_json::to_vec_pretty(&settings)?)?;
    fs::rename(new, kept(name).join(SETTINGS))?;
    apply_limits(&settings)
}

/// Takes effect at once. systemd forgets it when the bay stops.
fn apply_limits(Settings { name, limits, .. }: &Settings) -> Result<()> {
    let memory = limits.memory.map_or("infinity".to_owned(), |memory| memory.to_string());
    let swap = if limits.memory.is_some() { "0" } else { "infinity" };
    let processors = limits.processors.map_or(String::new(), |processors| format!("{}%", (processors * 100.0).round()));
    let properties = [format!("MemoryMax={memory}"), format!("MemorySwapMax={swap}"), format!("CPUQuota={processors}")];
    let mut command = Command::new("systemctl");
    complete(command.args(["set-property", "--runtime", &slice(name)]).args(properties))
}

/// Starts it unless it runs, and thaws it if it is frozen.
pub fn start(name: &str, progress: Progress) -> Result<()> {
    let settings = settings(name)?;
    let _lock = lock()?;
    match status(name) {
        EnvironmentStatus::Running => return Ok(()),
        EnvironmentStatus::Frozen => return thaw(name),
        EnvironmentStatus::Stopped => {}
    }
    // Each time, as the bay may have a new system, or be used by a newer Hangar.
    tools::install(progress)?;
    crate::boot::add_host(name)?;
    start_images()?;
    images::add(name)?;
    apply_limits(&settings)?;
    link_docker()?;
    let running = running(name);
    let _ = fs::remove_dir_all(&running);
    fs::create_dir_all(&running)?;
    fs::write(running.join(DOCKER_VERSION), tools::VERSION)?;
    let holder = holder(name);
    unit(
        &holder,
        &format!("Hangar environment {name}"),
        &slice(name),
        &["environment", &serde_json::to_string(&settings)?],
        // The environment would end with it.
        &["Delegate=yes", "OOMScoreAdjust=-1000"],
    )?;

    let user = person()?;
    let docker = docker(name);
    // Those that follow are for the socket, of which systemd then makes the service.
    let socket = [
        format!("--socket-property=ListenStream={}", running.join("docker.sock").display()),
        format!("--socket-property=SocketUser={}", user.name),
        "--socket-property=SocketMode=0600".to_owned(),
        "--socket-property=Slice=hangar.slice".to_owned(),
        // Otherwise systemd wants to have it before the services that it is after.
        "--socket-property=DefaultDependencies=no".to_owned(),
        format!("--socket-property=BindsTo={holder}"),
        format!("--socket-property=After={holder}"),
    ];
    let mut command = systemd_run(&docker, &format!("Docker of the environment {name}"), &slice(name));
    command.args(socket);
    // Its containers end with it, but only once it had the time to stop them.
    command.args(["--property=Delegate=yes", "--property=DelegateSubgroup=daemon", "--property=NotifyAccess=all"]);
    command.args(["--property=KillMode=mixed", "--property=TimeoutStopSec=30", "--property=Restart=on-failure"]);
    // As Docker's own unit has it. Containers get the usual score.
    command.arg("--property=OOMScoreAdjust=-500");
    command.arg(format!("--property=BindsTo={holder}")).arg(format!("--property=After={holder}"));
    complete(command.arg("--").arg(std::env::current_exe()?).args(["docker", name]))?;
    // Otherwise containers that are to run always would wait for someone to use Docker.
    if docker::has_containers(name) {
        systemctl(&["start", "--no-block", &format!("{docker}.service")])?;
    }
    remove_unused_dockers()
}

/// The version of Docker that a running environment uses. One that an earlier Hangar started doesn't tell.
fn told_docker_version(name: &str) -> Option<String> {
    fs::read_to_string(running(name).join(DOCKER_VERSION)).ok()
}

fn docker_version(name: &str) -> String {
    told_docker_version(name).unwrap_or_else(|| tools::VERSION.to_owned())
}

/// Deletes the versions of Docker's programs that no running environment uses. All others start with this agent's.
fn remove_unused_dockers() -> Result<()> {
    let running = all()?.into_iter().map(|settings| settings.name).filter(|name| status(name) != EnvironmentStatus::Stopped);
    match running.map(|name| told_docker_version(&name)).collect::<Option<Vec<_>>>() {
        Some(used) => tools::remove_unused(&used).context("Couldn't delete an earlier version of Docker"),
        None => Ok(()),
    }
}

/// What is frozen can't end by itself, and would hold up the bay when that stops. So there is a unit that
/// thaws it when stopped, which the bay does before it stops the environment.
///
/// systemd isn't asked to do either: it thaws nothing that it is about to stop, and stops nothing that is frozen.
fn freeze(name: &str) -> Result<()> {
    match status(name) {
        EnvironmentStatus::Stopped => bail!("The environment {name} is stopped"),
        EnvironmentStatus::Frozen => return Ok(()),
        EnvironmentStatus::Running => {}
    }
    let mut command = Command::new("systemd-run");
    command.args(["--quiet", "--collect", "--service-type=oneshot", "--remain-after-exit", "--slice=hangar.slice"]);
    command.args(["--unit", &thawer(name), "--description", &format!("Frozen Hangar environment {name}")]);
    command.arg(format!("--property=After={} {}.service", holder(name), docker(name)));
    command.arg(format!("--property=ExecStop=/bin/sh -c 'echo 0 > {}'", freezer(name).display()));
    complete(command.args(["--", "true"]))?;
    fs::write(freezer(name), "1")?;
    let start = Instant::now();
    while status(name) != EnvironmentStatus::Frozen {
        if start.elapsed() > TIME_TO_FREEZE {
            thaw(name)?;
            bail!("The environment {name} has a program that can't be frozen now");
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

fn thaw(name: &str) -> Result<()> {
    let _ = systemctl(&["stop", &thawer(name)]);
    match fs::write(freezer(name), "0") {
        // It is stopped.
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

/// Freezes all that is in the environment, or thaws it.
fn freezer(name: &str) -> PathBuf {
    group_of_slice(name).join("cgroup.freeze")
}

fn thawer(name: &str) -> String {
    format!("hangar-thaw-{}.service", in_units(name))
}

fn stop(name: &str) -> Result<()> {
    let _lock = lock()?;
    thaw(name)?;
    let docker = docker(name);
    let _ = systemctl(&["stop", &format!("{docker}.socket"), &format!("{docker}.service")]);
    let programs = Group::new(programs(name));
    programs.signal(libc::SIGTERM);
    // An interactive shell ignores that.
    programs.signal(libc::SIGHUP);
    let start = Instant::now();
    while !programs.is_empty() && start.elapsed() < TIME_TO_END {
        thread::sleep(Duration::from_millis(20));
    }
    if status(name) != EnvironmentStatus::Stopped {
        systemctl(&["stop", &slice(name)])?;
    }
    Ok(())
}

fn remove(name: &str) -> Result<()> {
    stop(name)?;
    let _lock = lock()?;
    start_images()?;
    images::remove(name)?;
    crate::boot::remove_host(name)?;
    let _ = fs::remove_dir_all(running(name));
    fs::remove_dir_all(kept(name)).context("Couldn't delete the environment's files")
}

/// The folder that its programs start in.
pub fn folder(name: &str) -> Result<String> {
    Ok(settings(name)?.folder)
}

/// The folder that a person means: `~` is the home, and others are from `base`.
pub fn resolve(folder: &str, base: &Path, home: &Path) -> PathBuf {
    match folder.strip_prefix('~') {
        _ if folder.is_empty() => base.to_owned(),
        Some("" | "/") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => base.join(folder),
    }
}

/// Where the sockets of its terminals are.
pub fn terminals(name: &str) -> PathBuf {
    running(name).join("terminals")
}

/// The systemd slice with all that runs in it.
pub fn slice(name: &str) -> String {
    format!("hangar-env-{}.slice", in_units(name))
}

/// The control group for a new program in it.
pub fn group(name: &str) -> Result<Group> {
    let group = programs(name).join(crate::program::unit_name("run"));
    fs::create_dir_all(&group)?;
    Ok(Group::new(group))
}

/// Starts the command in the environment: with its network and its view of the system.
pub fn spawn(name: &str, mut command: Command, group: Option<&Group>) -> Result<Child> {
    let init: i32 =
        fs::read_to_string(running(name).join("init")).with_context(|| format!("The environment {name} isn't running"))?.trim().parse()?;
    // SAFETY: a new descriptor, which nothing else owns.
    let process = unsafe { OwnedFd::from_raw_fd(Errno::result(libc::syscall(libc::SYS_pidfd_open, init, 0))? as i32) };
    let processes = group.map(|group| File::options().write(true).open(group.path().join("cgroup.procs"))).transpose()?;
    let namespaces = CloneFlags::CLONE_NEWNS | CloneFlags::CLONE_NEWNET | CloneFlags::CLONE_NEWIPC | CloneFlags::CLONE_NEWUTS;
    let ids = process.try_clone()?;
    // SAFETY: only system calls.
    unsafe {
        command.pre_exec(move || {
            if let Some(processes) = &processes {
                nix::unistd::write(processes, b"0")?;
            }
            Ok(setns(&process, namespaces)?)
        });
    }
    // Process IDs change for children only, and a thread that did this can't start other threads.
    let child = thread::spawn(move || -> Result<Child> {
        setns(ids, CloneFlags::CLONE_NEWPID)?;
        Ok(command.spawn()?)
    });
    child
        .join()
        .map_err(|_| anyhow::anyhow!("Couldn't enter the environment"))?
        .with_context(|| format!("Couldn't enter the environment {name}"))
}

/// Enters the environment's network, with this thread.
pub fn enter_network(name: &str) -> Result<()> {
    let init = fs::read_to_string(running(name).join("init")).with_context(|| format!("The environment {name} isn't running"))?;
    Ok(setns(File::open(format!("/proc/{}/ns/net", init.trim()))?, CloneFlags::CLONE_NEWNET)?)
}

fn status(name: &str) -> EnvironmentStatus {
    if !is_active(&holder(name)) {
        return EnvironmentStatus::Stopped;
    }
    let events = fs::read_to_string(group_of_slice(name).join("cgroup.events")).unwrap_or_default();
    if events.lines().any(|line| line == "frozen 1") { EnvironmentStatus::Frozen } else { EnvironmentStatus::Running }
}

fn holder(name: &str) -> String {
    format!("hangar-env-{}.service", in_units(name))
}

/// The name in systemd's units, where `-` puts one slice into another. Environments' names have no `_`.
fn in_units(name: &str) -> String {
    name.replace('-', "_")
}

fn docker(name: &str) -> String {
    format!("hangar-docker-{}", in_units(name))
}

pub fn group_of_slice(name: &str) -> PathBuf {
    Path::new("/sys/fs/cgroup/hangar.slice/hangar-env.slice").join(slice(name))
}

fn programs(name: &str) -> PathBuf {
    group_of_slice(name).join(holder(name)).join("programs")
}

pub fn kept(name: &str) -> PathBuf {
    Path::new(KEPT).join(name)
}

fn running(name: &str) -> PathBuf {
    Path::new(RUNNING).join(name)
}

fn settings(name: &str) -> Result<Settings> {
    check_name(name)?;
    let text = match fs::read(kept(name).join(SETTINGS)) {
        Err(error) if error.kind() == ErrorKind::NotFound => bail!("There is no environment named {name}"),
        text => text?,
    };
    serde_json::from_slice(&text).with_context(|| format!("The settings of the environment {name} are damaged"))
}

fn all() -> Result<Vec<Settings>> {
    let mut found = vec![];
    match fs::read_dir(KEPT) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        folders => {
            for folder in folders? {
                let name = folder?.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') {
                    found.push(settings(&name)?);
                }
            }
        }
    }
    // Otherwise it would seem that there are none, and the computer would remember that.
    if !fs::read_to_string("/proc/self/mountinfo")?.contains(&format!(" {DATA} ")) {
        bail!("The bay is shutting down");
    }
    Ok(found)
}

fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        bail!("An environment's name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
    }
    Ok(())
}

/// Held while environments start and stop.
fn lock() -> Result<File> {
    fs::create_dir_all(RUNNING)?;
    let file = File::options().create(true).append(true).mode(0o600).open(Path::new(RUNNING).join("lock"))?;
    file.lock()?;
    Ok(file)
}

fn person() -> Result<User> {
    let name = fs::read_to_string(USER_FILE).context("The bay has no user")?;
    User::from_name(&name)?.with_context(|| format!("The bay has no user {name}"))
}

/// Makes the folder, and those above it, as the person's own.
fn make_folder(folder: &Path, user: &User) -> Result<()> {
    if !folder.exists() {
        if let Some(above) = folder.parent() {
            make_folder(above, user)?;
        }
        fs::create_dir(folder).with_context(|| format!("Couldn't make the folder {}", folder.display()))?;
        chown(folder, Some(user.uid.as_raw()), Some(user.gid.as_raw()))?;
    }
    Ok(())
}

/// Has Docker's usual address lead to the environment's own Docker. In the bay itself it leads nowhere.
fn link_docker() -> Result<()> {
    let usual = Path::new("/run/docker.sock");
    if fs::symlink_metadata(usual).is_err() {
        symlink(Path::new(OWN).join("docker.sock"), usual)?;
    }
    fs::create_dir_all(OWN)?;
    fs::set_permissions(RUNNING, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn start_images() -> Result<()> {
    if is_active("hangar-images.service") {
        return Ok(());
    }
    unit("hangar-images.service", "Hangar's store of Docker images", "hangar.slice", &["images"], &["Restart=always"])
}

/// Starts a service of the agent's, and waits until it is ready.
fn unit(name: &str, description: &str, slice: &str, arguments: &[&str], properties: &[&str]) -> Result<()> {
    let mut command = systemd_run(name, description, slice);
    command.args(properties.iter().map(|property| format!("--property={property}")));
    complete(command.arg("--").arg(std::env::current_exe()?).args(arguments))
}

fn systemd_run(name: &str, description: &str, slice: &str) -> Command {
    let mut command = Command::new("systemd-run");
    command.args(["--quiet", "--collect", "--service-type=notify", "--expand-environment=no", "--slice", slice]);
    command.args(["--unit", name, "--description", description]);
    command
}

fn is_active(unit: &str) -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", unit]).status().is_ok_and(|status| status.success())
}

fn systemctl(arguments: &[&str]) -> Result<()> {
    complete(Command::new("systemctl").args(arguments))
}

/// Runs it, and fails with what it wrote if it does.
fn complete(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.stdin(Stdio::null()).output().with_context(|| format!("Couldn't run {program}"))?;
    if !output.status.success() {
        bail!("{program}: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}
