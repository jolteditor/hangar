//! Starting programs, each in a systemd unit of its own, and reading what they write.

use std::fs::File;
use std::io::{self, PipeReader, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use hangar_proto::Size;
use nix::errno::Errno;
use nix::libc;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{Winsize, openpty};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;

use crate::enter::Launch;

/// The unit that all programs run in, outside environments.
pub const SLICE: &str = "hangar-box.slice";

/// A name for a systemd unit that no other has.
pub fn unit_name(kind: &str) -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros();
    format!("hangar-{kind}-{time}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed))
}

/// The command that becomes the program (`enter`), in a unit of its own if it is to have one. Without a
/// description, systemd would write the program's arguments to its log, which may hold secrets.
pub fn command(launch: &Launch, unit: Option<&str>) -> Result<Command> {
    let agent = std::env::current_exe()?;
    let mut command = match unit {
        Some(unit) => {
            let mut command = Command::new("systemd-run");
            command
                .args([
                    "--scope",
                    "--quiet",
                    "--collect",
                    "--expand-environment=no",
                    "--description=Hangar program",
                    "--slice",
                    SLICE,
                    "--unit",
                    unit,
                    "--",
                ])
                .arg(agent);
            command
        }
        None => Command::new(agent),
    };
    command.arg("enter").arg(serde_json::to_string(launch)?);
    Ok(command)
}

/// Starts it with a new terminal, and returns the terminal's controlling side.
pub fn spawn_in_terminal(mut command: Command, size: Size) -> Result<(Child, File)> {
    let pty = openpty(&window(size), None).context("Couldn't open a terminal")?;
    command.stdin(Stdio::from(pty.slave.try_clone()?)).stdout(Stdio::from(pty.slave.try_clone()?)).stderr(Stdio::from(pty.slave));
    // SAFETY: `setsid` and `ioctl` may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()?;
            Errno::result(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
            Ok(())
        });
    }
    let child = command.spawn().context("Couldn't start the program")?;
    Ok((child, File::from(pty.master)))
}

pub fn resize(terminal: &File, size: Size) {
    // SAFETY: the descriptor is open, and the structure is what the call reads.
    unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ as _, &window(size)) };
}

fn window(size: Size) -> Winsize {
    Winsize { ws_row: size.rows, ws_col: size.columns, ws_xpixel: 0, ws_ypixel: 0 }
}

/// Signals the program and what it started, unless they left its process group.
pub fn signal(program: u32, signal: Signal) {
    let _ = killpg(Pid::from_raw(program as i32), signal);
}

/// As shells report it: a signal's number plus 128.
pub fn exit_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(1)
}

/// Passes on what the program writes until everyone has closed the stream, or until the program has ended
/// (`ended` is closed) and all that it wrote is read. What it left running in the background may hold the
/// stream open for longer.
pub fn read_output(stream: impl Read + AsFd, ended: &PipeReader, mut pass: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut stream = stream;
    let mut buffer = vec![0; 64 << 10];
    loop {
        let (readable, has_ended) = {
            let mut waits = [PollFd::new(stream.as_fd(), PollFlags::POLLIN), PollFd::new(ended.as_fd(), PollFlags::POLLIN)];
            match poll(&mut waits, PollTimeout::NONE) {
                Err(Errno::EINTR) => continue,
                other => other?,
            };
            (waits[0].any().unwrap_or(true), waits[1].any().unwrap_or(true))
        };
        if readable {
            match stream.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(count) => pass(&buffer[..count])?,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // The last program in a terminal is gone.
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return Ok(()),
                Err(error) => return Err(error),
            }
        } else if has_ended {
            return Ok(());
        }
    }
}
