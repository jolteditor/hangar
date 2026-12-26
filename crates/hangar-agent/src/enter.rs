//! Turns this process into a program that the person runs.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result};
use hangar_proto::Files;
use nix::libc;
use nix::unistd::{self, User};
use serde::{Deserialize, Serialize};

use crate::boot::USER_FILE;
use crate::{environment, files};

pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

#[derive(Debug, Deserialize, Serialize)]
pub struct Launch {
    /// The environment that it is started in, which it is told.
    pub environment: Option<String>,
    pub task: Task,
    pub folder: Option<String>,
    pub variables: Vec<(String, String)>,
    /// Whether it runs in a terminal.
    pub terminal: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Task {
    /// The user's shell.
    Shell,
    /// The program and its arguments.
    Program(Vec<String>),
    /// This process does it itself, without the user's startup files.
    Copy(Files),
}

/// Never returns: the process becomes the program.
pub fn enter(launch: &Launch) -> Result<Infallible> {
    let name = fs::read_to_string(USER_FILE).context("The bay has no user")?;
    let user = User::from_name(&name)?.with_context(|| format!("The bay has no user {name}"))?;
    // What holds a terminal is never ended when memory runs out. Its programs may be.
    let score = |score: &str| fs::write("/proc/self/oom_score_adj", score);
    match score("0") {
        // In a pod, the bay's own system can't go below what Kubernetes gave to all in it, so programs go above that.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => score("1000"),
        result => result,
    }?;
    unistd::initgroups(&CString::new(name)?, user.gid)?;
    unistd::setgid(user.gid)?;
    unistd::setuid(user.uid)?;
    let base = match &launch.environment {
        Some(environment) => PathBuf::from(environment::folder(environment)?),
        None => user.dir.clone(),
    };
    if let Task::Copy(files) = &launch.task {
        std::process::exit(if files::copy(files, |path| environment::resolve(path, &base, &user.dir))? { 0 } else { 1 });
    }
    let folder = environment::resolve(launch.folder.as_deref().unwrap_or_default(), &base, &user.dir);
    std::env::set_current_dir(&folder).with_context(|| format!("Couldn't open the folder {}", folder.display()))?;

    let shell = if user.shell.as_os_str().is_empty() { PathBuf::from("/bin/sh") } else { user.shell.clone() };
    let mut command = if let Task::Program(command) = &launch.task {
        through_shell(&shell, command, launch.terminal)?
    } else {
        let mut command = Command::new(&shell);
        // A name that starts with `-` makes a login shell of it.
        command.arg0(format!("-{}", file_name(&shell)));
        command
    };
    command.env_clear().envs(variables(&user, &shell, launch));
    Err(command.exec()).with_context(|| format!("Couldn't start {}", shell.display()))
}

/// The program, started by a login shell, as many tools add themselves to the `PATH` in its startup
/// files. What those files print would mix with the program's output, so they get streams of their own.
fn through_shell(shell: &Path, program: &[String], in_terminal: bool) -> Result<Command> {
    let is_posix = matches!(file_name(shell).as_str(), "sh" | "bash" | "dash" | "ksh" | "zsh");
    let mut command = Command::new(if is_posix { shell } else { Path::new("/bin/sh") });
    let script = if in_terminal {
        r#"exec "$@""#
    } else {
        // SAFETY: nothing uses descriptors 3 and 4 yet, and the standard streams are only replaced.
        unsafe {
            libc::dup2(0, 3);
            libc::dup2(1, 4);
            let null = File::options().read(true).write(true).open("/dev/null")?;
            libc::dup2(null.as_raw_fd(), 0);
            libc::dup2(null.as_raw_fd(), 1);
        }
        r#"exec "$@" <&3 >&4 3<&- 4>&-"#
    };
    command.args(["-l", "-c", script, "hangar"]).args(program);
    Ok(command)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn variables(user: &User, shell: &Path, launch: &Launch) -> BTreeMap<String, String> {
    let mut variables = BTreeMap::from([("PATH".to_owned(), PATH.to_owned()), ("LANG".to_owned(), "C.UTF-8".to_owned())]);
    variables.extend(system_variables(&fs::read_to_string("/etc/environment").unwrap_or_default()));
    let mut set = |name: &str, value: String| variables.insert(name.to_owned(), value);
    set("HOME", user.dir.to_string_lossy().into_owned());
    set("USER", user.name.clone());
    set("LOGNAME", user.name.clone());
    set("SHELL", shell.to_string_lossy().into_owned());
    let runtime = format!("/run/user/{}", user.uid);
    if Path::new(&runtime).is_dir() {
        set("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={runtime}/bus"));
        set("XDG_RUNTIME_DIR", runtime);
    }
    if let Some(environment) = &launch.environment {
        variables.insert("HANGAR_ENVIRONMENT".to_owned(), environment.clone());
    }
    variables.extend(launch.variables.iter().cloned());
    if let Some(terminal) = variables.get_mut("TERM")
        && !knows_terminal(terminal)
    {
        *terminal = "xterm-256color".to_owned();
    }
    variables
}

/// Whether programs in the bay can look up what the terminal can do. New ones are often missing.
fn knows_terminal(name: &str) -> bool {
    let folders = ["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"];
    name.chars().next().is_some_and(|first| folders.iter().any(|folder| Path::new(folder).join(first.to_string()).join(name).exists()))
}

/// The variables that `/etc/environment` sets, one `NAME=value` a line.
fn system_variables(text: &str) -> impl Iterator<Item = (String, String)> {
    text.lines().filter_map(|line| {
        let (name, value) = line.trim().trim_start_matches("export ").split_once('=')?;
        let value = value.trim();
        let unquoted = ['"', '\''].iter().find_map(|&quote| value.strip_prefix(quote)?.strip_suffix(quote));
        (!name.starts_with('#')).then(|| (name.trim().to_owned(), unquoted.unwrap_or(value).to_owned()))
    })
}
