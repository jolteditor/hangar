//! Bays that Hangar runs itself, in a process of its own for each: how to find that, and how to reach the agent in the bay.
//!
//! Each has a folder, in which the process holds a lock and has a socket that leads to the agent.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{AGENT, LOCK, Message, Request, introduce};
use nix::fcntl::{FcntlArg, fcntl};
use nix::libc;
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getuid};

use crate::agent::Agent;
use crate::{Carrier, Connection, Settings, short_hash};

/// What a VM writes to its console: messages of the kernel, and of what starts the system.
pub const CONSOLE: &str = "console.log";

/// What the process writes.
pub const LOG: &str = "machine.log";

/// The longest path of a folder with sockets. On a Mac, theirs may have 103 bytes.
const MAX_FOLDER_PATH: usize = 85;

/// How long a bay may take to start. One that ends is noticed at once, so this is only for one that hangs, and has to be
/// enough for a computer that is busy.
const TIME_TO_START: Duration = Duration::from_secs(120);

/// How long a bay may take to stop by itself.
const TIME_TO_STOP: Duration = Duration::from_secs(30);

/// The process that runs the bay in this folder, if any does.
pub fn process(folder: &Path) -> Option<Pid> {
    let file = File::options().read(true).write(true).open(folder.join(LOCK)).ok()?;
    let mut lock = write_lock();
    fcntl(&file, FcntlArg::F_GETLK(&mut lock)).ok()?;
    (lock.l_type != libc::F_UNLCK as libc::c_short).then_some(Pid::from_raw(lock.l_pid))
}

/// Has this process be the one that runs the bay in the current folder.
pub fn become_process() -> Result<()> {
    let file = File::options().write(true).create(true).truncate(false).open(LOCK)?;
    fcntl(&file, FcntlArg::F_SETLK(&write_lock())).context("The bay runs already")?;
    // Closing the file would end the lock.
    std::mem::forget(file);
    Ok(())
}

fn write_lock() -> libc::flock {
    // SAFETY: it is a plain structure, and all zeros is the whole file.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    lock.l_whence = libc::SEEK_SET as libc::c_short;
    lock
}

/// Connects to the bay's agent.
pub fn open(folder: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(short_path(folder)?.join(AGENT))
}

/// A path to a folder that sockets in it can have. The limit is for the path as it is given, which may go through a link.
/// The link stays until the bay is removed.
pub fn short_path(folder: &Path) -> io::Result<PathBuf> {
    if folder.as_os_str().len() <= MAX_FOLDER_PATH {
        return Ok(folder.to_owned());
    }
    let link = link(folder);
    match symlink(folder, &link) {
        // Everyone can write to `/tmp`, but only its owner can change a link there.
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::read_link(&link)? == folder
                && fs::symlink_metadata(&link)?.uid() == getuid().as_raw() =>
        {
            Ok(link)
        }
        result => result.map(|()| link),
    }
}

fn link(folder: &Path) -> PathBuf {
    PathBuf::from(format!("/tmp/hangar-{}", short_hash(folder.as_os_str().as_encoded_bytes())))
}

/// Deletes the folder, if there is one.
pub fn delete(folder: &Path) -> io::Result<()> {
    if fs::read_link(link(folder)).is_ok_and(|target| target == folder) {
        let _ = fs::remove_file(link(folder));
    }
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// What the bay said last, for when it doesn't start.
pub fn problem(folder: &Path) -> String {
    let mut lines = vec![];
    for file in [LOG, CONSOLE] {
        let text = fs::read(folder.join(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let last: Vec<_> = text.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect();
        lines.extend_from_slice(&last[last.len().saturating_sub(10)..]);
    }
    lines.join("\n")
}

/// None if the bay doesn't run, or ends before it answers.
pub fn wait_for_connection(settings: &Settings, folder: &Path, agent: &Agent) -> Result<Option<Connection>> {
    let start = Instant::now();
    while process(folder).is_some() {
        if let Some(connection) = try_connect(folder, agent) {
            return Ok(Some(connection));
        }
        if start.elapsed() > TIME_TO_START {
            bail!(no_start(settings, folder));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(None)
}

pub fn no_start(settings: &Settings, folder: &Path) -> String {
    format!("The bay {} didn't start. {}", settings.name, problem(folder))
}

/// None if the bay doesn't answer, as while it starts.
fn try_connect(folder: &Path, agent: &Agent) -> Option<Connection> {
    let mut socket = open(folder).ok()?;
    // macOS doesn't let it be set once the other end is gone, which is an answer too.
    socket.set_read_timeout(Some(TIME_TO_START)).ok()?;
    introduce(&mut socket, &agent.id, &agent.program).ok()?;
    connection(socket)
}

/// Makes a connection of one to a bay elsewhere, from [`crate::Bays::open_connection`] there. It fails with an [`io::Error`] if the
/// bay doesn't answer.
pub fn introduce_to(mut socket: UnixStream, architecture: &str) -> Result<Connection> {
    // It says which file is sent there.
    if !matches!(architecture, "aarch64" | "x86_64") {
        bail!("This version of Hangar doesn't know the bay's architecture");
    }
    let agent = Agent::find(architecture)?;
    introduce(&mut socket, &agent.id, &agent.program)?;
    connection(socket).ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof).into())
}

/// Waits for the agent to say that it is ready.
pub fn connection(socket: UnixStream) -> Option<Connection> {
    let mut reader: Box<dyn Read + Send> = Box::new(BufReader::new(socket.try_clone().ok()?));
    let Ok(Some(Message::Ready)) = Message::read(&mut reader) else { return None };
    socket.set_read_timeout(None).ok()?;
    let writer = Box::new(Writer(socket.try_clone().ok()?));
    Some(Connection { reader, writer, carrier: Carrier::Socket(socket) })
}

/// Tells the agent when there is nothing more to come.
struct Writer(UnixStream);

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

/// Has the bay's system shut down.
pub fn stop(settings: &Settings, folder: &Path) -> Result<()> {
    if process(folder).is_none() {
        return Ok(());
    }
    if let Some(connection) = try_connect(folder, &Agent::find(&settings.architecture)?)
        && connection.ask(Request::PowerOff, &mut |_| ()).is_ok()
    {
        let start = Instant::now();
        while start.elapsed() < TIME_TO_STOP {
            if process(folder).is_none() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    end(folder)
}

/// Starts a bay's process, and waits until it holds the lock.
pub fn start(command: &mut Command, folder: &Path) -> Result<()> {
    let log = File::create(folder.join(LOG))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .with_context(|| format!("Couldn't run {}", command.get_program().display()))?;
    while process(folder).is_none() {
        if child.try_wait()?.is_some() {
            bail!("The bay didn't start. {}", problem(folder));
        }
        thread::sleep(Duration::from_millis(2));
    }
    // So that nothing is left of it when it ends, if this program still runs then.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Ends a bay at once, as if its power were cut.
pub fn end(folder: &Path) -> Result<()> {
    while let Some(process) = process(folder) {
        // It may end by itself in between.
        let _ = kill(process, Signal::SIGKILL);
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
