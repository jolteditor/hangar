//! Copies files between this computer and environments. In an environment, the agent reads or writes them.

use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use clap::Args;
use hangar_bay::Connection;
use hangar_files::{Found, Target, name};
use hangar_proto::{Files, INPUT_WINDOW, Message, Request, Window};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::FAILED;
use crate::bays::{folder, plain};
use crate::environments::Place;
use crate::location::Location;
use crate::session::wait_for_start;

/// How much is sent at once.
const PIECE: usize = 256 << 10;

/// How long what is half copied has to be deleted after an interruption.
const TIME_TO_END: Duration = Duration::from_secs(1);

/// The signal that ends this process, or zero.
static INTERRUPTED: AtomicI32 = AtomicI32::new(0);

#[derive(Args)]
#[command(after_help = "\
`NAME:PATH` is in the environment NAME. PATH starts in the environment's folder, or in the home with `~/`. Any other path is on this
computer. As with `cp`, a copy goes into TO if that is a folder, and is called TO otherwise.

  hangar cp notes.txt api:          into the environment's folder
  hangar cp -r src api:/srv/app     a folder, as /srv/app if there is none yet
  hangar cp api:out.log .           out of the environment")]
pub struct Options {
    /// What to copy
    #[arg(required = true)]
    from: Vec<String>,
    /// Where to
    to: String,
    /// Also copy folders, with all that is in them
    #[arg(short, long)]
    recursive: bool,
    #[command(flatten)]
    place: Place,
}

/// A path as the person gives it.
enum Side<'a> {
    Here(&'a str),
    In(&'a str, &'a str),
}

impl<'a> Side<'a> {
    /// `./a:b` is a file here.
    fn of(text: &'a str) -> Self {
        match text.split_once(':') {
            Some((environment, path)) if !environment.is_empty() && !environment.contains('/') => Self::In(environment, path),
            _ => Self::Here(text),
        }
    }

    fn environment(&self) -> Option<&'a str> {
        match self {
            Self::Here(_) => None,
            Self::In(environment, _) => Some(environment),
        }
    }

    fn path(&self) -> &'a str {
        match self {
            Self::Here(path) | Self::In(_, path) => path,
        }
    }

    /// What its copy is called in a folder. None if all that is in it goes right into the folder.
    fn name(&self) -> Option<&'a str> {
        match self {
            // What the environment's folder and the home are called is known only there.
            Self::In(environment, path) if matches!(path.trim_end_matches('/'), "" | "~") && !path.starts_with('/') => Some(environment),
            _ => name(Path::new(self.path()))?.to_str(),
        }
    }
}

pub fn run(options: Options, location: &Location) -> Result<ExitCode> {
    let from: Vec<_> = options.from.iter().map(|text| Side::of(text)).collect();
    let to = Side::of(&options.to);
    let source = from[0].environment();
    if from.iter().any(|side| side.environment() != source) {
        bail!("Copy from one environment at a time, or from this computer");
    }
    let names: Vec<_> = from.iter().map(Side::name).collect();
    let connect = |environment: &str, files| start(location, &options.place, environment, files);
    let read_from = |environment: &str| {
        let paths = from.iter().map(|side| folder(side.path().to_owned())).collect();
        connect(environment, Files::Out { paths, folders: options.recursive }).map(Received::new)
    };
    // What is wrong here is found before a bay is started.
    let is_complete = match (source, to) {
        (None, Side::Here(_)) => bail!("Say which environment to copy to or from, as in NAME:PATH"),
        (None, Side::In(environment, path)) => {
            let found = Found::new(from.iter().map(|side| PathBuf::from(side.path())).collect(), options.recursive)?;
            let connection = connect(environment, Files::In { to: folder(path.to_owned()) })?;
            follow_signals()?;
            send(connection, &names, |to| found.write(to, |text| eprintln!("hangar: {}", plain(text))))
        }
        (Some(environment), Side::Here(path)) => {
            let target = Target::new(path.into(), names.iter().map(|name| name.map(Into::into)).collect())?;
            let mut received = read_from(environment)?;
            follow_signals()?;
            target.read(&mut received).and_then(|()| received.end())
        }
        (Some(environment), Side::In(other, path)) => {
            let mut received = read_from(environment)?;
            let connection = connect(other, Files::In { to: folder(path.to_owned()) })?;
            follow_signals()?;
            send(connection, &names, |mut to| {
                io::copy(&mut received, &mut to)?;
                received.end()
            })
        }
    };
    match INTERRUPTED.load(Ordering::Relaxed) {
        // It has been told what is missing.
        0 => Ok(if is_complete? { ExitCode::SUCCESS } else { ExitCode::from(FAILED) }),
        signal => Ok(ExitCode::from(128 + signal as u8)),
    }
}

/// Has the agent start to copy.
fn start(location: &Location, place: &Place, environment: &str, files: Files) -> Result<Connection> {
    let mut connection = location.connect(place.bay_name.as_deref())?.1;
    Message::Request(Request::Copy { environment: environment.to_owned(), files }).write(&mut connection.writer)?;
    wait_for_start(&mut connection)?.ok_or_else(lost)?;
    Ok(connection)
}

fn lost() -> anyhow::Error {
    anyhow!("The connection to the bay was lost")
}

/// From now on, a signal ends the copying at the next piece, so that nothing half copied stays here.
fn follow_signals() -> Result<()> {
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            INTERRUPTED.store(signal, Ordering::Relaxed);
            // There may be no next piece.
            thread::sleep(TIME_TO_END);
            std::process::exit(128 + signal);
        }
    });
    Ok(())
}

fn check_interrupted() -> io::Result<()> {
    if INTERRUPTED.load(Ordering::Relaxed) == 0 { Ok(()) } else { Err(io::Error::other("It was interrupted")) }
}

/// How the copying in an environment ended: whether all was copied. If not, the agent has told why.
fn ended(code: i32) -> Result<bool> {
    match code {
        0 => Ok(true),
        // By a signal.
        128.. => bail!("The copying was ended in the bay"),
        _ => Ok(false),
    }
}

/// Sends files to an environment. `write` writes the archive, and says whether that has all of them.
fn send(mut connection: Connection, names: &[Option<&str>], write: impl FnOnce(&mut dyn Write) -> Result<bool>) -> Result<bool> {
    let window = Arc::new(Window::new(INPUT_WINDOW));
    let writer = std::mem::replace(&mut connection.writer, Box::new(io::sink()));
    let ending = listen(connection, window.clone());
    let mut to = BufWriter::with_capacity(PIECE, Sent { writer, window, is_refused: false });
    serde_json::to_writer(&mut to, names)?;
    to.write_all(b"\n")?;
    let written = write(&mut to).and_then(|is_complete| {
        to.flush()?;
        to.get_mut().send(&Message::InputEnd)?;
        Ok(is_complete)
    });
    match written {
        // The agent has stopped reading, and says why.
        Err(_) if to.get_ref().is_refused => {}
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let is_complete = ended(ending.join().map_err(|_| lost())??)?;
    Ok(is_complete && written.is_ok_and(|is_complete| is_complete))
}

/// Follows what the agent says while files are sent to it, and returns the exit code.
fn listen(mut connection: Connection, window: Arc<Window>) -> JoinHandle<Result<i32>> {
    thread::spawn(move || {
        let code = loop {
            match Message::read(&mut connection.reader) {
                Ok(Some(Message::Taken(count))) => window.free(count as usize),
                Ok(Some(Message::ErrorOutput(bytes))) => eprint!("{}", plain(&String::from_utf8_lossy(&bytes))),
                Ok(Some(Message::Exit(code))) => break Ok(code),
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break Err(lost()),
            }
        };
        window.close();
        code
    })
}

/// The input of what copies files into an environment.
struct Sent {
    writer: Box<dyn Write + Send>,
    window: Arc<Window>,
    /// Whether nobody reads it any more.
    is_refused: bool,
}

impl Sent {
    fn send(&mut self, message: &Message) -> io::Result<()> {
        message.write(&mut self.writer).inspect_err(|_| self.is_refused = true)
    }
}

impl Write for Sent {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        check_interrupted()?;
        let count = bytes.len().min(PIECE);
        if !self.window.take(count) {
            self.is_refused = true;
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.send(&Message::Input(bytes[..count].to_vec())).map(|()| count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The output of what copies files out of an environment.
struct Received {
    connection: Connection,
    piece: io::Cursor<Vec<u8>>,
    code: Option<i32>,
}

impl Received {
    fn new(connection: Connection) -> Self {
        Self { connection, piece: io::Cursor::default(), code: None }
    }

    /// Whether all was copied, once all that is of use was read.
    fn end(mut self) -> Result<bool> {
        io::copy(&mut self, &mut io::sink())?;
        ended(self.code.ok_or_else(lost)?)
    }
}

impl Read for Received {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            check_interrupted()?;
            let count = self.piece.read(buffer)?;
            if count > 0 || self.code.is_some() || buffer.is_empty() {
                return Ok(count);
            }
            match Message::read(&mut self.connection.reader) {
                Ok(Some(Message::Output(bytes))) => self.piece = io::Cursor::new(bytes),
                Ok(Some(Message::ErrorOutput(bytes))) => eprint!("{}", plain(&String::from_utf8_lossy(&bytes))),
                Ok(Some(Message::Exit(code))) => self.code = Some(code),
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return Err(io::Error::other(lost())),
            }
        }
    }
}
