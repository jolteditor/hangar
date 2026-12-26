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
//! Internal to Hangar: other programs run the command.

mod introduction;
mod links;
mod window;

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use hangar_types::{EnvironmentStatus, Limits, Shared, TerminalInfo, Usage};
pub use introduction::{introduce, meet};
pub use links::Links;
pub use window::Window;

/// How many bytes of input may be on their way, sent and not yet [`Message::Taken`]. A program that
/// doesn't read its input thus never holds up the messages behind it. Docker takes milliseconds to carry an
/// answer, so a small window would be slow.
pub const INPUT_WINDOW: usize = 4 << 20;

/// The most bytes that a message carries.
pub const MAX_PAYLOAD: usize = 1 << 20;

/// The vsock port of a VM bay at which its agents are reached. It must stay the same.
pub const AGENT_PORT: u32 = 1024;

/// What the agent is to do as a virtual machine's first process.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// Start the bay on its disks.
    Boot(Boot),
    /// Wait for [`Request::Install`].
    Install,
}

/// A system to put on an empty disk, for bays to be copied from it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Install {
    /// The sizes of the image's layers: tar archives, one after the other on the machine's third disk.
    pub layers: Vec<u64>,
    /// Shell scripts, each with what it is called, to be run in the system one after the other. The folder
    /// `/.hangar/data` is the data disk.
    pub scripts: Vec<(String, String)>,
    /// As in `NAME=value`, for the scripts.
    pub variables: Vec<String>,
    /// The address of the DNS server.
    pub name_server: String,
}

/// How a bay is to start, given to the agent that starts it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Boot {
    /// The bay's host name.
    pub host_name: String,
    /// Where the agent puts itself, for the command to find.
    pub agent_path: String,
    pub user: User,
    /// The address of the DNS server, unless the one it is started with is right.
    pub name_server: Option<String>,
    /// The bay gets each under its number: a container at that name in [`SHARED`], and a VM as a device with [`shared_tag`].
    pub shared: Vec<Shared>,
    /// The person's ID on the computer, whose files in shared folders are to be the user's in the bay.
    pub owner: u32,
    /// The most bytes that a VM's disks may take together. As much as there is if none is given.
    #[serde(default)]
    pub disk: Option<u64>,
    /// Where a container listens for connections, unless Docker leads them into it.
    #[serde(default)]
    pub listen: Option<String>,
}

impl Boot {
    /// With nothing that not every bay has.
    pub fn new(host_name: &str, agent_path: String, user: User) -> Self {
        let host_name = host_name.to_owned();
        Self { host_name, agent_path, user, name_server: None, shared: vec![], owner: 0, disk: None, listen: None }
    }
}

/// A container that the agent makes itself, in a pod, where there is no Docker. It is started in the bay's folder.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Contain {
    /// The folders with the bay's system and with its data.
    pub system: String,
    pub data: String,
    /// The most memory that all in it may use together, in bytes, and how many processors.
    pub memory: Option<u64>,
    pub processors: Option<u8>,
    /// What to do in it. To install a system, the agent has the connection as its input, and the image's layers in the file `layers`.
    pub start: Start,
}

/// Locked by a bay's process, in the bay's folder, for as long as it runs.
pub const LOCK: &str = "lock";

/// The socket that leads to a bay's agent, in the bay's folder.
pub const AGENT: &str = "agent.sock";

/// Where a container finds the folders that are shared with it.
pub const SHARED: &str = "/shared";

pub fn shared_tag(number: usize) -> String {
    format!("shared{number}")
}

/// The person's user in a bay.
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
    /// Fills a VM's empty disks. Only an agent that was started for it does.
    Install(Install),
    /// Shuts a VM bay down. The answer comes before it does.
    PowerOff,
    /// Runs a program, which ends with the connection.
    Run(Run),
    /// Copies files as the person's user. What does it is served as a program of [`Request::Run`], with an archive of the files as
    /// its output or its input.
    Copy {
        environment: String,
        files: Files,
    },
    /// Attaches to a terminal, which is started if there is none of that name.
    Terminal(Terminal),
    /// Lists the terminals of an environment, or of the bay itself.
    Terminals {
        environment: Option<String>,
    },
    /// Ends a terminal and what runs in it.
    CloseTerminal {
        environment: Option<String>,
        name: String,
    },
    /// Connects to ports of the environment, for the [`Message::Link`]s that follow.
    Forward {
        environment: String,
    },
    Environments,
    /// Answers with the environments, and again each time that something about them changes, until the connection ends.
    WatchEnvironments,
    /// Answers every second or so with what the bay and its environments use, until the connection ends.
    WatchUsage,
    /// Answers with [`Reply::Used`].
    Used,
    /// Deletes what environments' Dockers can build or download again. Answers with [`Reply::Cleaned`].
    Clean {
        /// Also images that have a name, unless a container uses them.
        images: bool,
    },
    /// Has what programs wrote be on the bay's disks, for a copy of them.
    Sync,
    /// The same, and gives back what memory can be spared, before a VM is suspended.
    Suspend,
    /// The VM goes on after it was suspended. Its clock stood still meanwhile.
    Resumed {
        /// The time now, in seconds since 1970.
        time: f64,
    },
    CreateEnvironment {
        name: String,
        folder: String,
    },
    ChangeEnvironment {
        name: String,
        change: Change,
    },
    /// Changes the limits that are given. Zero lifts one.
    LimitEnvironment {
        name: String,
        limits: Limits,
    },
}

/// What can be done with an environment.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Start,
    Stop,
    /// Pauses all that runs in it.
    Freeze,
    Thaw,
    /// Stops it, and deletes its Docker's containers, volumes and images.
    Remove,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EnvironmentInfo {
    pub name: String,
    /// Where its programs and terminals start, unless told otherwise.
    pub folder: String,
    pub status: EnvironmentStatus,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    pub limits: Limits,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Run {
    /// The environment to run it in, which is started if it is stopped, or none for the bay itself.
    pub environment: Option<String>,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// The folder it starts in. If none, it is the environment's, or the user's home in the bay itself.
    pub folder: Option<String>,
    /// Added to the program's environment.
    pub variables: Vec<(String, String)>,
    /// Runs it in a terminal of this size, rather than with separate streams.
    pub size: Option<Size>,
}

/// Files to copy out of an environment, or into it. Their paths are as [`Run::folder`].
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    Out {
        paths: Vec<String>,
        /// Whether folders may be among them.
        folders: bool,
    },
    /// Before the archive, the input has a line of JSON, as there may be many names: what each is called there if `to` is a
    /// folder, or null for one whose content goes right into it.
    In { to: String },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Terminal {
    /// As for [`Run`].
    #[serde(default)]
    pub environment: Option<String>,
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
    Environments(Vec<EnvironmentInfo>),
    Usage {
        bay: Usage,
        environments: Vec<(EnvironmentInfo, Usage)>,
    },
    /// What all in the bay uses.
    Used {
        /// How many seconds of a processor's time it has taken since the bay started.
        processor_time: f64,
        /// In bytes, without what is only kept of files.
        memory: u64,
        /// How many bytes are on the bay's disks. None for a container, which has none of its own.
        disk: Option<u64>,
    },
    Cleaned {
        /// How many bytes less are on the bay's disks.
        freed: u64,
        /// The environments that weren't cleaned: they are frozen, or are stopped and have containers that would start.
        left_out: Vec<String>,
    },
    /// Not the answer yet: what is being done, for the person who waits.
    Progress(String),
    Done,
    Failed(String),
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
    /// About one of the connections that are carried over this one, which the number names.
    Link(u32, Link),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// Opens it, to this port.
    Open(u16),
    Data(Vec<u8>),
    /// This many bytes have arrived.
    Taken(u32),
    /// No more data comes from this side.
    End,
    /// It is gone for both sides. Says why, if there is something to say.
    Closed(String),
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
            Self::Link(id, Link::Open(port)) => write_link(to, b'O', *id, &port.to_be_bytes()),
            Self::Link(id, Link::Data(bytes)) => write_link(to, b'D', *id, bytes),
            Self::Link(id, Link::Taken(count)) => write_link(to, b'T', *id, &count.to_be_bytes()),
            Self::Link(id, Link::End) => write_link(to, b'E', *id, &[]),
            Self::Link(id, Link::Closed(error)) => write_link(to, b'C', *id, error.as_bytes()),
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
            kind @ (b'O' | b'D' | b'T' | b'E' | b'C') => {
                let (id, rest) = payload.split_at_checked(4).ok_or_else(|| invalid("a link without a number".into()))?;
                let link = match kind {
                    b'O' => Link::Open(u16::from_be_bytes(number(rest)?)),
                    b'D' => Link::Data(rest.to_vec()),
                    b'T' => Link::Taken(u32::from_be_bytes(number(rest)?)),
                    b'E' => Link::End,
                    _ => Link::Closed(String::from_utf8_lossy(rest).into_owned()),
                };
                Self::Link(u32::from_be_bytes(number(id)?), link)
            }
            other => return Err(invalid(format!("a message of unknown kind {other}"))),
        }))
    }
}

fn write_json(to: &mut impl Write, kind: u8, value: &impl Serialize) -> io::Result<()> {
    write(to, kind, &serde_json::to_vec(value)?)
}

fn write_link(to: &mut impl Write, kind: u8, id: u32, rest: &[u8]) -> io::Result<()> {
    write(to, kind, &[&id.to_be_bytes(), rest].concat())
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

fn number<const SIZE: usize>(payload: &[u8]) -> io::Result<[u8; SIZE]> {
    payload.try_into().map_err(|_| invalid(format!("a number of {} bytes", payload.len())))
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Unexpected data from the other side: {what}"))
}
