//! Terminals that outlive the connections to them.
//!
//! Each is held by a process of its own, a systemd service with a socket. It serves any
//! number of clients, who see the same screen and may all type. The terminal has the size of the client
//! that last typed or changed its own.
//!
//! What the program writes is passed on untouched. The holder also follows it, to draw the screen for a
//! client that attaches.

use std::collections::HashMap;
use std::fs::{self, File, Permissions};
use std::io::{self, BufReader, ErrorKind, Read, Stdin, Write};
use std::net::Shutdown;
use std::num::NonZeroU16;
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Message, Reply, Request, Size, Terminal, TerminalInfo};
use nix::sys::signal::Signal;
use nix::unistd::tcgetpgrp;
use serde::{Deserialize, Serialize};
use vt100::{Callbacks, Parser, Screen};

use crate::enter::{Launch, Task};
use crate::environment;
use crate::program::{self, SLICE, exit_code, notify_ready, read_output, resize, spawn_in_terminal, unit_name};
use crate::serve::progress;

/// Has the sockets of the bay's own terminals.
const FOLDER: &str = "/run/hangar/terminals";

/// How many lines above the screen a client that attaches is sent.
const SCROLLBACK_LINES: usize = 2000;

/// How many messages may wait for a client.
const QUEUE: usize = 64;

/// How long a program's output waits for a client that doesn't take it, before that client is dropped.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long a terminal that is closed has to end by itself.
const TIME_TO_END: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize, Serialize)]
pub struct Hold {
    name: String,
    socket: PathBuf,
    launch: Launch,
    size: Size,
}

/// Serves a client of the terminal, which is started if there is none of that name.
pub fn attach(mut request: Terminal, mut input: BufReader<Stdin>, output: &Mutex<File>) -> Result<()> {
    let mut holder = find_or_start(&mut request, output)?;
    Message::Request(Request::Terminal(request)).write(&mut holder)?;
    let mut to_holder = holder.try_clone()?;
    thread::spawn(move || {
        let _ = relay(&mut input, &mut to_holder);
        let _ = to_holder.shutdown(Shutdown::Both);
    });
    // Either side may go first.
    let _ = relay(&mut holder, &mut *output.lock().unwrap());
    Ok(())
}

/// Passes on what comes, at once. `io::copy` may not: it has the kernel do it (`splice`), which can wait
/// for more while it holds on to what it has.
fn relay(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0; 64 << 10];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => to.write_all(&buffer[..count])?,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn find_or_start(request: &mut Terminal, output: &Mutex<File>) -> Result<UnixStream> {
    let environment = request.environment.as_deref();
    if let Some(environment) = environment {
        environment::start(environment, &mut progress(output))?;
    }
    let sockets = sockets(environment);
    fs::create_dir_all(&sockets)?;
    // Held until the terminal is there, so that two clients don't both start it.
    let lock = File::create(sockets.join("lock"))?;
    lock.lock()?;
    let name = match &request.name {
        Some(name) => {
            if let Some(holder) = connect(&socket(&sockets, name)?)? {
                return Ok(holder);
            }
            name.clone()
        }
        None => {
            let mut numbers = (1..).map(|number: u32| number.to_string());
            numbers.find(|name| socket(&sockets, name).is_ok_and(|socket| !socket.exists())).context("No name is free")?
        }
    };
    let (task, folder, variables) = (Task::Shell, request.folder.clone(), request.variables.clone());
    let launch = Launch { environment: request.environment.clone(), task, folder, variables, terminal: true };
    let socket = socket(&sockets, &name)?;
    let hold = Hold { name: name.clone(), socket: socket.clone(), launch, size: request.size };
    let slice = environment.map_or(SLICE.to_owned(), environment::slice);
    let started = Command::new("systemd-run")
        // Programs that the person left running stay, as they would without Hangar.
        .args(["--quiet", "--collect", "--service-type=notify", "--property=KillMode=process", "--expand-environment=no"])
        // When memory runs out, a program in the terminal is to end, and not the terminal.
        .arg("--property=OOMScoreAdjust=-1000")
        .args(["--slice", &slice, "--unit", &unit_name("terminal"), "--description", &format!("Hangar terminal {name}"), "--"])
        .arg(std::env::current_exe()?)
        .args(["hold", &serde_json::to_string(&hold)?])
        .stdin(Stdio::null())
        .output()?;
    if !started.status.success() {
        bail!("Couldn't start the terminal: {}", String::from_utf8_lossy(&started.stderr).trim());
    }
    let holder = connect(&socket)?.context("The terminal ended at once")?;
    request.name = Some(name);
    Ok(holder)
}

pub fn list(environment: Option<&str>) -> Result<Vec<TerminalInfo>> {
    let mut terminals = vec![];
    for entry in fs::read_dir(sockets(environment)).into_iter().flatten() {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "sock")
            && let Some(mut holder) = connect(&path)?
        {
            Message::Request(Request::Terminals { environment: None }).write(&mut holder)?;
            // It may end just now.
            if let Ok(Some(Message::Reply(Reply::Terminals(found)))) = Message::read(&mut holder) {
                terminals.extend(found);
            }
        }
    }
    terminals.sort_by(|a, b| (a.started, &a.name).cmp(&(b.started, &b.name)));
    Ok(terminals)
}

pub fn close(environment: Option<&str>, name: &str) -> Result<()> {
    let mut holder = connect(&socket(&sockets(environment), name)?)?.with_context(|| format!("There is no terminal {name}"))?;
    Message::Request(Request::CloseTerminal { environment: None, name: name.to_owned() }).write(&mut holder)?;
    // It ends with its holder.
    io::copy(&mut holder, &mut io::sink())?;
    Ok(())
}

fn sockets(environment: Option<&str>) -> PathBuf {
    environment.map_or(PathBuf::from(FOLDER), environment::terminals)
}

fn socket(folder: &Path, name: &str) -> Result<PathBuf> {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    if name.is_empty() || name.len() > 64 || name.starts_with('.') || !name.bytes().all(is_plain) {
        bail!("A terminal's name has up to 64 letters, digits, '-', '_' and '.', and doesn't start with '.'");
    }
    Ok(folder.join(format!("{name}.sock")))
}

fn connect(socket: &Path) -> Result<Option<UnixStream>> {
    match UnixStream::connect(socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            // Its holder was killed.
            let _ = fs::remove_file(socket);
            Ok(None)
        }
        Err(error) => Err(error).context("Couldn't reach the terminal"),
    }
}

struct Holder {
    name: String,
    started: u64,
    /// The shell's process.
    program: u32,
    terminal: File,
    state: Mutex<State>,
}

struct State {
    parser: Parser<Title>,
    size: Size,
    clients: HashMap<u64, Client>,
    next_client: u64,
}

struct Client {
    size: Size,
    queue: SyncSender<Message>,
    stream: UnixStream,
}

/// Holds a terminal until its shell ends.
pub fn hold(hold: Hold) -> Result<()> {
    let size = at_least_one(hold.size);
    let path = hold.socket;
    let listener = UnixListener::bind(&path).context("Couldn't make the terminal's socket")?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    // In the bay itself, the service's own will do.
    let group = hold.launch.environment.as_deref().map(environment::group).transpose()?;
    let (mut child, terminal) = spawn_in_terminal(program::enter(&hold.launch)?, &hold.launch, group.as_ref(), size)?;
    let holder = Arc::new(Holder {
        name: hold.name,
        started: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        program: child.id(),
        terminal,
        state: Mutex::new(State { parser: new_parser(size), size, clients: HashMap::new(), next_client: 0 }),
    });
    let serving = holder.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let holder = serving.clone();
            thread::spawn(move || holder.serve(stream));
        }
    });
    let (ended, ending) = io::pipe()?;
    let reading = holder.clone();
    let reader = thread::spawn(move || {
        read_output(&reading.terminal, &ended, |bytes| {
            reading.output(bytes);
            Ok(())
        })
    });
    notify_ready()?;

    let status = child.wait()?;
    drop(ending);
    let _ = reader.join();
    if let Some(group) = group {
        group.remove();
    }
    // It is gone already if the environment was stopped.
    let _ = fs::remove_file(&path);
    let clients: Vec<_> = holder.state().clients.drain().map(|(_, client)| client).collect();
    for client in &clients {
        pass(client, Message::Exit(exit_code(status)));
    }
    // Their writers close the connections once all is written.
    let streams: Vec<_> = clients.into_iter().map(|client| client.stream).collect();
    for mut stream in streams {
        stream.set_read_timeout(Some(TIME_TO_END))?;
        let _ = io::copy(&mut stream, &mut io::sink());
    }
    Ok(())
}

impl Holder {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn serve(&self, mut stream: UnixStream) {
        let reply = match Message::read(&mut stream) {
            Ok(Some(Message::Request(Request::Terminal(request)))) => {
                // The client is gone if it fails.
                let _ = self.serve_client(stream, at_least_one(request.size));
                return;
            }
            Ok(Some(Message::Request(Request::Terminals { .. }))) => Reply::Terminals(vec![self.describe()]),
            Ok(Some(Message::Request(Request::CloseTerminal { .. }))) => {
                program::signal(self.program, Signal::SIGHUP);
                thread::sleep(TIME_TO_END);
                program::signal(self.program, Signal::SIGKILL);
                // The connection ends with this process.
                thread::sleep(TIME_TO_END);
                return;
            }
            _ => return,
        };
        let _ = Message::Reply(reply).write(&mut stream);
    }

    fn describe(&self) -> TerminalInfo {
        let state = self.state();
        let title = state.parser.callbacks().0.clone();
        TerminalInfo { name: self.name.clone(), title, started: self.started, clients: state.clients.len() }
    }

    fn serve_client(&self, stream: UnixStream, size: Size) -> Result<()> {
        let (queue, waiting) = sync_channel(QUEUE);
        let writer = stream.try_clone()?;
        thread::spawn(move || write_messages(waiting, writer));
        queue.send(Message::Reply(Reply::Started { terminal: Some(self.name.clone()) }))?;

        let id = {
            let mut state = self.state();
            let is_same_size = state.size == size;
            self.set_size(&mut state, size);
            for part in draw(state.parser.screen_mut()).as_bytes().chunks(256 << 10) {
                // The queue has room for all of them.
                queue.send(Message::Output(part.to_vec()))?;
            }
            if is_same_size && state.parser.screen().alternate_screen() {
                // A program that has the whole screen draws it better than the holder does.
                self.redraw();
            }
            let id = state.next_client;
            state.next_client += 1;
            state.clients.insert(id, Client { size, queue: queue.clone(), stream: stream.try_clone()? });
            id
        };
        let result = self.read_messages(id, BufReader::new(stream), &queue);
        self.state().clients.remove(&id);
        result
    }

    fn read_messages(&self, id: u64, mut stream: impl Read, queue: &SyncSender<Message>) -> Result<()> {
        while let Some(message) = Message::read(&mut stream)? {
            match message {
                Message::Input(bytes) => {
                    self.use_size(id, None);
                    (&self.terminal).write_all(&bytes)?;
                    queue.send(Message::Taken(bytes.len() as u32))?;
                }
                Message::Resize(size) => self.use_size(id, Some(at_least_one(size))),
                _ => {}
            }
        }
        Ok(())
    }

    /// Gives the terminal the client's size, which may be new.
    fn use_size(&self, client: u64, new: Option<Size>) {
        let mut state = self.state();
        if let Some(client) = state.clients.get_mut(&client) {
            client.size = new.unwrap_or(client.size);
            let size = client.size;
            self.set_size(&mut state, size);
        }
    }

    fn set_size(&self, state: &mut State, size: Size) {
        if state.size != size {
            state.size = size;
            let (rows, columns) = rows_and_columns(size);
            if catch_unwind(AssertUnwindSafe(|| state.parser.set_size(rows, columns))).is_err() {
                state.parser = new_parser(size);
            }
            resize(&self.terminal, size);
        }
    }

    fn redraw(&self) {
        if let Ok(group) = tcgetpgrp(self.terminal.as_fd()) {
            program::signal(group.as_raw() as u32, Signal::SIGWINCH);
        }
    }

    fn output(&self, bytes: &[u8]) {
        let clients: Vec<(u64, SyncSender<Message>)> = {
            let mut state = self.state();
            let State { parser, size, clients, .. } = &mut *state;
            // A fault in following the screen must not end the person's shell.
            if catch_unwind(AssertUnwindSafe(|| parser.process(bytes))).is_err() {
                *parser = new_parser(*size);
            }
            clients.iter().map(|(&id, client)| (id, client.queue.clone())).collect()
        };
        // Without the lock, as it may take a while.
        for (id, queue) in clients {
            if !send_patiently(&queue, Message::Output(bytes.to_vec()))
                && let Some(client) = self.state().clients.remove(&id)
            {
                let _ = client.stream.shutdown(Shutdown::Both);
            }
        }
    }
}

fn pass(client: &Client, message: Message) {
    if !send_patiently(&client.queue, message) {
        let _ = client.stream.shutdown(Shutdown::Both);
    }
}

/// Whether the client took it in time.
fn send_patiently(queue: &SyncSender<Message>, message: Message) -> bool {
    let start = Instant::now();
    let mut message = message;
    loop {
        message = match queue.try_send(message) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(message)) => message,
        };
        if start.elapsed() > PATIENCE {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Writes until the client is gone, or nothing more can come.
fn write_messages(messages: Receiver<Message>, mut stream: UnixStream) {
    for message in messages {
        let is_last = matches!(message, Message::Exit(_));
        if message.write(&mut stream).is_err() || is_last {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

#[derive(Default)]
struct Title(String);

impl Callbacks for Title {
    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        self.0 = String::from_utf8_lossy(title).into_owned();
    }
}

fn new_parser(size: Size) -> Parser<Title> {
    let (rows, columns) = rows_and_columns(size);
    Parser::new_with_callbacks(rows, columns, SCROLLBACK_LINES, Title::default())
}

fn at_least_one(size: Size) -> Size {
    Size { columns: size.columns.max(1), rows: size.rows.max(1) }
}

fn rows_and_columns(size: Size) -> (NonZeroU16, NonZeroU16) {
    (NonZeroU16::new(size.rows).unwrap_or(NonZeroU16::MIN), NonZeroU16::new(size.columns).unwrap_or(NonZeroU16::MIN))
}

/// What makes an empty terminal of the same size show the screen, with the lines that scrolled off it.
fn draw(screen: &mut Screen) -> String {
    let mut text = String::new();
    if screen.alternate_screen() {
        text.push_str("\x1b[?1049h");
    } else {
        let (rows, columns) = screen.size();
        let mut above = screen.scrollback_len();
        while above > 0 {
            screen.set_scrollback(above);
            let count = above.min(rows.get().into());
            for row in screen.rows_formatted(0, columns.get()).take(count) {
                text.push_str(&row);
                text.push_str("\x1b[m\r\n");
            }
            above -= count;
        }
        screen.set_scrollback(0);
        // Moves them off the screen, which is then cleared.
        if !text.is_empty() {
            text.push_str(&"\n".repeat(rows.get().into()));
        }
    }
    text.push_str(&screen.state_formatted());
    text
}
