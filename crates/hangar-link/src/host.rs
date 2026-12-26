//! What a server and its hosts say to each other, as JSON.
//!
//! There are two kinds of hosts. That of a machine makes room for bays: it has a process for each. That of a bay is this process,
//! which has only the one. Both dial the server, and keep a connection on which it sends them [`Request`]s.
//!
//! A server and its hosts may be of different versions, so what is here may only gain something.

use hangar_types::api::{Event, NewSize};
use hangar_types::{Bay, Environment, Size};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where hosts of machines dial, below the API's path, with the token that they got by joining. In a cluster, one that only prepares
/// templates does too.
pub const HOST: &str = "/host/connection";

/// Where hosts of bays dial, with the token that the server made for the bay.
pub const BAY: &str = "/bay/connection";

/// Where hosts dial for each connection that they were asked for, followed by its ID.
pub const CONNECTIONS: &str = "/bay/connections/";

/// `POST /hosts/join` with the code that an administrator got answers with [`Joined`].
#[derive(Deserialize, Serialize)]
pub struct Join {
    pub code: String,
}

#[derive(Deserialize, Serialize)]
pub struct Joined {
    pub name: String,
    pub token: String,
}

/// Something for a host to do. It answers with [`Event`]s that have the same ID, also if it doesn't know the task.
#[derive(Deserialize, Serialize)]
pub struct Request {
    pub id: u64,
    /// A [`HostTask`] or a [`BayTask`].
    pub task: Value,
}

/// What a host sends: about itself, or an answer.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FromHost {
    Machine(Machine),
    Bay(Report),
    /// Every half a minute while the bay runs.
    Used(Used),
    Answer {
        id: u64,
        event: Event,
    },
}

/// What a bay that runs uses.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Used {
    /// How many seconds of a processor's time it has taken since it started.
    pub processor_time: f64,
    /// In bytes, without what is only kept of files.
    pub memory: u64,
    /// How many bytes are on its disks. None for a container.
    pub disk: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Machine {
    pub architecture: String,
    /// In bytes.
    pub memory: u64,
    pub processors: u32,
    /// How large the disk is that bays are on, in bytes.
    #[serde(default)]
    pub disk: Option<u64>,
}

/// How much memory the process of a VM needs that has this size: its own, and what the programs need that run it.
pub fn most_memory(size: Size) -> u64 {
    size.memory + size.memory / 4 + (1 << 30)
}

/// A bay as it is now. None until it is made.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub bay: Option<Bay>,
    pub environments: Vec<Environment>,
    /// Since when nobody has been connected to the bay while it runs, and nothing worked in it, in seconds since 1970. None if someone or
    /// something uses it.
    #[serde(default)]
    pub unused_since: Option<u64>,
}

/// The name and the password of someone who may download from a registry.
#[derive(Clone, Deserialize, Serialize)]
pub struct Login {
    pub name: String,
    pub password: String,
}

/// For the host of a machine.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostTask {
    /// Gets a template ready. A bay's host can't do that itself.
    Prepare {
        template: String,
        /// For the image's registry, if it wants one. A bay's host never gets it.
        #[serde(default)]
        login: Option<Login>,
    },
    /// Starts the host of a new bay, which then dials the server with the token.
    Add { id: String, token: String, size: Size },
    /// Has the host of a bay be allowed what a VM of this size needs. What it is allowed already stays until it starts again.
    Resize { id: String, size: Size },
    /// Ends the host of a bay and what runs in the bay, and deletes its files. Done also if there is no such bay.
    Remove { id: String },
    /// Dials the server for a connection, and writes a template to it, for a bay that keeps none itself.
    Send { template: String, connection: String },
}

/// For the host of a bay.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BayTask {
    /// Makes the bay and starts it.
    Create {
        name: String,
        template: String,
        size: Size,
        /// The name of the person's user in it.
        user: String,
        /// The connection to dial the server for to get the template. Without one, the bay's host prepares it.
        #[serde(default)]
        files: Option<String>,
    },
    Rebuild {
        template: Option<String>,
        #[serde(default)]
        files: Option<String>,
    },
    Resize(NewSize),
    Start,
    Stop,
    /// Writes a VM's memory to the machine's disk, until the bay is used again.
    Suspend,
    /// Stops the bay, or suspends it if that can be done, if it is still unused since then. Otherwise this fails.
    StopUnused {
        since: u64,
        #[serde(default)]
        suspend: bool,
    },
    /// Dials the server for a connection, and writes all that there is of the bay to it.
    Send {
        connection: String,
        /// Has a bay that runs go on, and writes how it is at this moment. It fails if the file system can't do that. Otherwise the bay is
        /// stopped.
        keep_running: bool,
    },
    /// Has what programs wrote be on the volume that the bay is on, for a copy of it.
    Sync,
    /// Dials the server for a connection with what another host wrote for [`BayTask::Send`], and makes the bay of it. It isn't started.
    Receive {
        connection: String,
        name: String,
        size: Size,
    },
    /// Sends a [`Report`], as it does by itself after each change.
    Report,
    /// Dials the server for a connection to the bay, which is started if needed. Done when that has ended.
    Connect {
        connection: String,
    },
}
