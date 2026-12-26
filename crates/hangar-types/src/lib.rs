//! What Hangar tells programs: what the command writes with `--json`, and what a server answers. This crate has only types.
//! It runs nothing and opens nothing, so it can be used anywhere.
//!
//! The format is stable: something may be added to it, but nothing is removed or gets another meaning.

pub mod api;

use serde::{Deserialize, Serialize};

/// A Linux system that holds environments.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Bay {
    pub name: String,
    #[serde(rename = "type")]
    pub bay_type: BayType,
    /// What its system was made from: the name of a [`Template`], or an image.
    pub template: String,
    /// Its processor's, as Rust names it: `aarch64` or `x86_64`.
    pub architecture: String,
    pub status: BayStatus,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    /// None for a container, which uses what there is.
    pub size: Option<Size>,
    /// Folders of the computer that it shares from its next start on.
    pub shared: Vec<Shared>,
}

/// Something with a name that bays can be made from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Template {
    pub name: String,
    /// The image that an administrator of the server gave this name. None for Hangar's own.
    pub image: Option<String>,
}

/// The names of the templates that come with Hangar.
pub const TEMPLATES: [&str; 2] = ["ubuntu", "rocky"];

/// What a bay is made of.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum BayType {
    /// A virtual machine.
    Vm,
    /// A container: on a computer, a privileged one of Docker's, and in a cluster, a pod with a user namespace of its own.
    Container,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum BayStatus {
    Running,
    Stopped,
    /// What runs the bay can't be asked, as when Docker isn't running.
    Unavailable,
    /// A VM whose memory is on the disk. It goes on where it was once it is used.
    Suspended,
}

/// What a VM, or any bay in a cluster, has from its next start on. One that runs may still have another.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Size {
    /// In bytes.
    pub memory: u64,
    pub processors: u8,
    /// How much its files may take, in bytes. None for as much as there is.
    #[serde(default)]
    pub disk: Option<u64>,
}

/// A folder of the computer that a bay has too.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Shared {
    /// On the computer.
    pub folder: String,
    /// In the bay, with `~/` for its home.
    pub path: String,
    /// Whether the bay can only read it.
    pub read_only: bool,
}

/// A VM's files as they were at one moment, which it can go back to. It is deleted with the bay.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    /// The bay's name.
    pub bay: String,
    pub name: String,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    /// What the bay's system was made from.
    pub template: String,
    /// How much deleting it would free, in bytes. It grows with what the bay changes. None if the file system can't tell.
    pub size: Option<u64>,
}

/// A place in a bay with its own network, Docker and programs.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Environment {
    /// The bay's name.
    pub bay: String,
    pub name: String,
    /// Where its programs and terminals start, unless told otherwise.
    pub folder: String,
    pub status: EnvironmentStatus,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentStatus {
    Running,
    Frozen,
    Stopped,
}

/// What all that runs in an environment may use together. None is no limit.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Limits {
    /// In bytes.
    pub memory: Option<u64>,
    /// How many processors' time.
    pub processors: Option<f64>,
}

/// What a bay and its environments use.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct BayStats {
    pub name: String,
    pub status: BayStatus,
    /// None unless the bay runs.
    pub usage: Option<Usage>,
    pub environments: Vec<EnvironmentStats>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EnvironmentStats {
    pub name: String,
    pub status: EnvironmentStatus,
    /// None unless the bay runs.
    pub usage: Option<Usage>,
}

/// What something uses of the computer.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Usage {
    /// How many processors' time it took of late: 1.5 is one and a half.
    pub processors: f64,
    /// In bytes, without what is only kept of files in case they are read again.
    pub memory: u64,
    /// In bytes. For an environment, this is what removing it would free. None until it is added up, which can take a while.
    pub disk: Option<u64>,
}

/// A terminal in a bay or an environment.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct TerminalInfo {
    pub name: String,
    /// What runs in it last set as its title.
    pub title: String,
    /// When it was started, in seconds since 1970.
    pub started: u64,
    /// How many clients are attached.
    pub clients: usize,
}

/// A place that the command can work in: this computer, or a server that the person signed in to.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Server {
    /// What `hangar use` and `--server` take. This computer is `local`.
    pub name: String,
    /// None for this computer.
    pub address: Option<String>,
    /// The person's name there. None for this computer.
    pub person: Option<String>,
    /// Whether commands are about it unless told otherwise.
    pub in_use: bool,
}
