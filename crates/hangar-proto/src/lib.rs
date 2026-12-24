//! What the `hangar` command and the agent say to each other, over any byte stream.
//!
//! A connection serves one [`Request`]. The agent sends [`Message::Ready`], the command sends its
//! request, the agent answers with a [`Reply`], and after [`Reply::Started`] both sides send what the
//! program reads and writes until [`Message::Exit`].
//!
//! The command talks only to an agent of its own build, so the protocol has no version. The exception is
//! a terminal, which keeps the agent that it was started with: what is sent to one
//! ([`Request::Terminal`] and everything after it) may only gain optional fields.
//!
//! Types and their encoding only, no connections. Internal to Hangar: other programs run the command.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// How many bytes of input may be on their way, sent and not yet [`Message::Taken`]. A program that
/// doesn't read its input thus never holds up the messages behind it. Docker takes milliseconds to carry an
/// answer, so a small window would be slow.
pub const INPUT_WINDOW: usize = 4 << 20;

/// The most bytes that a message carries.
pub const MAX_PAYLOAD: usize = 1 << 20;

/// How a box is to start, given to the agent that starts it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Boot {
    /// The box's host name.
    pub host_name: String,
    /// Where the agent puts itself, for the command to find.
    pub agent_path: String,
    pub user: User,
}

/// The person's user in a box.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct User {
    pub name: String,
    pub id: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Runs a program, which ends with the connection.
    Run(Run),
    /// Attaches to a terminal, which is started if there is none of that name.
    Terminal(Terminal),
    /// Lists the terminals.
    Terminals,
    /// Ends a terminal and what runs in it.
    CloseTerminal(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Run {
    /// The program and its arguments.
    pub command: Vec<String>,
    /// The folder it starts in, the user's home if none.
    pub folder: Option<String>,
    /// Added to the program's environment.
    pub variables: Vec<(String, String)>,
    /// Runs it in a terminal of this size, rather than with separate streams.
    pub size: Option<Size>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Terminal {
    /// A name of its own is found for a terminal without one.
    pub name: Option<String>,
    /// For a terminal that is started, as for [`Run`].
    pub folder: Option<String>,
    pub variables: Vec<(String, String)>,
    pub size: Size,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// The program runs, or the terminal is attached to.
    Started {
        /// The terminal's name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<String>,
    },
    Terminals(Vec<TerminalInfo>),
    Done,
    Failed(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TerminalInfo {
    pub name: String,
    /// What runs in it last set as its title.
    pub title: String,
    /// When it was started, in seconds since 1970.
    pub started: u64,
    /// How many clients are attached.
    pub clients: usize,
}

/// A signal for the program. Its number depends on the system, so it is sent by name.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Hangup,
    Interrupt,
    Quit,
    Terminate,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// The agent's first message.
    Ready,
    Request(Request),
    Reply(Reply),
    Input(Vec<u8>),
    InputEnd,
    /// This many bytes of input have reached the program.
    Taken(u32),
    Resize(Size),
    Signal(Signal),
    Output(Vec<u8>),
    ErrorOutput(Vec<u8>),
    /// The program ended, with this exit code: the connection's last message.
    Exit(i32),
}

impl Message {
    /// Writes a kind (one byte), the payload's length (four, the highest first) and the payload.
    pub fn write(&self, to: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Ready => write(to, b'h', &[]),
            Self::Request(request) => write_json(to, b'q', request),
            Self::Reply(reply) => write_json(to, b'a', reply),
            Self::Input(bytes) => write(to, b'i', bytes),
            Self::InputEnd => write(to, b'd', &[]),
            Self::Taken(count) => write(to, b't', &count.to_be_bytes()),
            Self::Resize(size) => write_json(to, b'r', size),
            Self::Signal(signal) => write_json(to, b's', signal),
            Self::Output(bytes) => write(to, b'o', bytes),
            Self::ErrorOutput(bytes) => write(to, b'e', bytes),
            Self::Exit(code) => write(to, b'x', &code.to_be_bytes()),
        }
    }

    /// The next message, or none if the stream ended after the last one.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let mut kind = [0];
        loop {
            match from.read(&mut kind) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let mut length = [0; 4];
        from.read_exact(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        if length > MAX_PAYLOAD {
            return Err(invalid(format!("a message of {length} bytes")));
        }
        let mut payload = vec![0; length];
        from.read_exact(&mut payload)?;
        Ok(Some(match kind[0] {
            b'h' => Self::Ready,
            b'q' => Self::Request(json(&payload)?),
            b'a' => Self::Reply(json(&payload)?),
            b'i' => Self::Input(payload),
            b'd' => Self::InputEnd,
            b't' => Self::Taken(u32::from_be_bytes(number(&payload)?)),
            b'r' => Self::Resize(json(&payload)?),
            b's' => Self::Signal(json(&payload)?),
            b'o' => Self::Output(payload),
            b'e' => Self::ErrorOutput(payload),
            b'x' => Self::Exit(i32::from_be_bytes(number(&payload)?)),
            other => return Err(invalid(format!("a message of unknown kind {other}"))),
        }))
    }
}

fn write_json(to: &mut impl Write, kind: u8, value: &impl Serialize) -> io::Result<()> {
    write(to, kind, &serde_json::to_vec(value)?)
}

/// Writes it at once: a pipe's reader then rarely wakes for part of a message.
fn write(to: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(invalid(format!("a message of {} bytes", payload.len())));
    }
    let mut message = Vec::with_capacity(5 + payload.len());
    message.push(kind);
    message.extend((payload.len() as u32).to_be_bytes());
    message.extend(payload);
    to.write_all(&message)?;
    to.flush()
}

fn json<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    serde_json::from_slice(payload).map_err(|error| invalid(error.to_string()))
}

fn number(payload: &[u8]) -> io::Result<[u8; 4]> {
    payload.try_into().map_err(|_| invalid(format!("a number of {} bytes", payload.len())))
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Unexpected data from the other side: {what}"))
}
