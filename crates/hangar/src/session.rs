//! Connects a program in a bay to this process's own streams, or to the terminal it runs in.

use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context as _, Result, bail};
use hangar_bay::Connection;
use hangar_proto::{INPUT_WINDOW, Links, Message, Reply, Request, Run, Signal, Size, Terminal, Window};
use nix::sys::termios::{SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use crate::bays::progress;

/// What a program exits with whose output nobody reads any more, as shells report it.
const BROKEN_PIPE: u8 = 141;

/// What a terminal may have been left in by a program that still runs: another screen, a hidden cursor,
/// mouse reports, marked pastes, colours.
const RESET: &[u8] = b"\x1b[?1049l\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b>\x1b[m\r\n";

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

/// The size of the terminal that this process runs in, if all its streams are in one.
pub fn terminal_size() -> Option<Size> {
    let is_terminal = io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal();
    is_terminal.then(size)
}

fn size() -> Size {
    // SAFETY: the structure is plain numbers, which the call fills in.
    let size = unsafe {
        let mut size: nix::libc::winsize = std::mem::zeroed();
        nix::libc::ioctl(0, nix::libc::TIOCGWINSZ, &mut size);
        size
    };
    // Some terminals don't know theirs.
    if size.ws_col == 0 || size.ws_row == 0 { Size { columns: 80, rows: 24 } } else { Size { columns: size.ws_col, rows: size.ws_row } }
}

/// What a program in the bay is told of this terminal.
pub fn variables(in_terminal: bool) -> Vec<(String, String)> {
    let names: &[&str] = if in_terminal { &["TERM", "COLORTERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"] } else { &[] };
    names.iter().filter_map(|&name| Some((name.to_owned(), std::env::var(name).ok()?))).collect()
}

/// Runs a program and exits as it does.
pub fn run(connection: Connection, run: Run) -> Result<ExitCode> {
    let in_terminal = run.size.is_some();
    match serve(connection, Request::Run(run), in_terminal, true)?.1 {
        End::Exited(code) => Ok(code),
        End::Lost => bail!("The connection to the bay was lost"),
    }
}

/// Attaches to a terminal. `hint` is the command to attach to it again.
pub fn shell(
    connection: Connection,
    environment: Option<String>,
    name: Option<String>,
    folder: Option<String>,
    hint: impl Fn(&str) -> String,
) -> Result<ExitCode> {
    let size = terminal_size().context("This needs a terminal. To run a program without one, use `run`")?;
    let request = Terminal { environment, name, folder, variables: variables(true), size };
    let (terminal, end) = serve(connection, Request::Terminal(request), true, false)?;
    match end {
        End::Exited(code) => Ok(code),
        End::Lost => bail!("The connection was lost. The terminal is still there: {}", hint(&terminal.unwrap_or_default())),
    }
}

/// Carries connections to these ports of this computer to the ports of the environment, until interrupted.
pub fn forward(mut connection: Connection, environment: String, listeners: Vec<(TcpListener, u16)>) -> Result<()> {
    Message::Request(Request::Forward { environment }).write(&mut connection.writer)?;
    if wait_for_start(&mut connection)?.is_none() {
        bail!("The connection to the bay was lost");
    }
    let links = Links::new(std::mem::replace(&mut connection.writer, Box::new(io::sink())));
    for (listener, port) in listeners {
        let links = links.clone();
        thread::spawn(move || listener.incoming().flatten().for_each(|stream| links.carry(stream, port)));
    }
    let nothing = |_| Err("The bay can't connect to this computer".to_owned());
    links.serve(&mut connection.reader, nothing, |error| eprintln!("hangar: {error}"));
    bail!("The connection to the bay was lost")
}

/// The name of the terminal that was started, if it is one. None if the connection is lost.
pub fn wait_for_start(connection: &mut Connection) -> Result<Option<Option<String>>> {
    loop {
        match Message::read(&mut connection.reader)? {
            Some(Message::Reply(Reply::Progress(text))) => progress(&text),
            Some(Message::Reply(Reply::Started { terminal })) => return Ok(Some(terminal)),
            Some(Message::Reply(Reply::Failed(error))) => bail!(error),
            _ => return Ok(None),
        }
    }
}

enum End {
    Exited(ExitCode),
    Lost,
}

/// Also returns the name of the terminal, if it is one.
fn serve(mut connection: Connection, request: Request, in_terminal: bool, passes_signals: bool) -> Result<(Option<String>, End)> {
    let writer: Writer = Arc::new(Mutex::new(std::mem::replace(&mut connection.writer, Box::new(io::sink()))));
    let send = |message: Message| message.write(&mut *writer.lock().unwrap());
    send(Message::Request(request))?;
    let Some(name) = wait_for_start(&mut connection)? else { return Ok((None, End::Lost)) };

    let raw = in_terminal.then(RawTerminal::enter).transpose()?;
    let window = Arc::new(Window::new(INPUT_WINDOW));
    let (to, room) = (writer.clone(), window.clone());
    thread::spawn(move || send_input(&to, &room));
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH])?;
    let to = writer.clone();
    let before = raw.as_ref().map(|raw| raw.before.clone());
    thread::spawn(move || {
        for signal in signals.forever() {
            let message = match signal {
                SIGWINCH if in_terminal => Message::Resize(size()),
                SIGWINCH => continue,
                // A terminal stays when its window closes.
                _ if !passes_signals => {
                    if let Some(before) = &before {
                        restore(before);
                    }
                    std::process::exit(128 + signal);
                }
                SIGHUP => Message::Signal(Signal::Hangup),
                SIGINT => Message::Signal(Signal::Interrupt),
                SIGQUIT => Message::Signal(Signal::Quit),
                _ => Message::Signal(Signal::Terminate),
            };
            let _ = message.write(&mut *to.lock().unwrap());
        }
    });

    let end = loop {
        let result = match Message::read(&mut connection.reader) {
            Ok(Some(Message::Output(bytes))) => pass(&mut io::stdout().lock(), &bytes),
            Ok(Some(Message::ErrorOutput(bytes))) => pass(&mut io::stderr().lock(), &bytes),
            Ok(Some(Message::Taken(count))) => {
                window.free(count as usize);
                Ok(())
            }
            Ok(Some(Message::Exit(code))) => break End::Exited(ExitCode::from(code as u8)),
            Ok(Some(_)) => Ok(()),
            Ok(None) | Err(_) => {
                if in_terminal {
                    let _ = pass(&mut io::stdout().lock(), RESET);
                }
                break End::Lost;
            }
        };
        match result {
            Err(error) if error.kind() == ErrorKind::BrokenPipe => break End::Exited(ExitCode::from(BROKEN_PIPE)),
            result => result.context("Couldn't write the program's output")?,
        }
    };
    Ok((name, end))
}

fn pass(to: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    to.write_all(bytes)?;
    to.flush()
}

fn send_input(writer: &Writer, window: &Window) {
    let mut buffer = vec![0; 32 << 10];
    let mut input = io::stdin().lock();
    loop {
        let message = match input.read(&mut buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => Message::InputEnd,
            Ok(count) => {
                window.take(count);
                Message::Input(buffer[..count].to_vec())
            }
        };
        let is_last = message == Message::InputEnd;
        if message.write(&mut *writer.lock().unwrap()).is_err() || is_last {
            return;
        }
    }
}

/// Has this terminal pass on every key as it is, until dropped.
struct RawTerminal {
    before: Termios,
}

impl RawTerminal {
    fn enter() -> Result<Self> {
        let before = tcgetattr(io::stdin()).context("Couldn't read the terminal's settings")?;
        let mut raw = before.clone();
        cfmakeraw(&mut raw);
        tcsetattr(io::stdin(), SetArg::TCSANOW, &raw).context("Couldn't change the terminal's settings")?;
        Ok(Self { before })
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        restore(&self.before);
    }
}

fn restore(before: &Termios) {
    let _ = tcsetattr(io::stdin(), SetArg::TCSADRAIN, before);
}
