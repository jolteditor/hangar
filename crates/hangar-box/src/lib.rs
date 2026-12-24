//! The boxes on this computer: Linux systems that hold environments.
//!
//! A box's files are with what runs it: in Docker's volumes, or on the disks of a VM. Besides, there is a file with
//! each box's settings.

mod agent;
mod container;
mod docker;
mod template;
mod vm;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Child;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{EnvironmentInfo, EnvironmentStatus, Message, Reply, Request, User};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use vm::Machines;
pub use vm::machine;

/// What a box is made of.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    /// A virtual machine.
    Vm,
    /// A privileged Docker container.
    Container,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Stopped,
    /// What runs the box can't be asked, as when Docker isn't running.
    Unavailable,
}

/// What is kept of a box on this computer.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Settings {
    pub name: String,
    #[serde(rename = "type")]
    pub box_type: Type,
    /// What its system was made from: the name of one of Hangar's own templates, or an image.
    pub template: String,
    /// Its processor's, as Rust names it.
    pub architecture: String,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    /// The person's user in it.
    pub user: User,
    /// Of a VM.
    #[serde(default)]
    pub size: Size,
}

/// How much of this computer a VM may use at most.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Size {
    /// In bytes. Half of this computer's if none is given.
    pub memory: Option<u64>,
    /// All of this computer's if none is given.
    pub processors: Option<u8>,
}

/// Told what is being done, for the person who waits.
pub type Progress<'a> = &'a mut dyn FnMut(&str);

/// A connection to a box's agent, which has said that it is ready.
pub struct Connection {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    carrier: Carrier,
}

/// What carries a connection.
enum Carrier {
    Process(Child),
    Socket(UnixStream),
}

impl Drop for Connection {
    fn drop(&mut self) {
        match &mut self.carrier {
            Carrier::Process(process) => {
                let _ = process.kill();
                let _ = process.wait();
            }
            Carrier::Socket(socket) => {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
    }
}

impl Connection {
    /// The answer to a request that is not for a program.
    pub fn ask(mut self, request: Request, progress: Progress) -> Result<Reply> {
        Message::Request(request).write(&mut self.writer)?;
        loop {
            match Message::read(&mut self.reader)? {
                Some(Message::Reply(Reply::Progress(text))) => progress(&text),
                Some(Message::Reply(Reply::Failed(error))) => bail!(error),
                Some(Message::Reply(reply)) => return Ok(reply),
                _ => bail!("The box closed the connection"),
            }
        }
    }
}

pub struct Boxes {
    /// Holds a file for each box.
    folder: PathBuf,
    /// Holds a file for each box with the environments that it last had.
    environments: PathBuf,
    machines: Machines,
}

impl Boxes {
    /// The boxes of this user: in `$HANGAR_HOME`, or where the system keeps data of programs.
    pub fn open() -> Result<Self> {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let home = set("HANGAR_HOME")
            .or_else(|| set("XDG_DATA_HOME").map(|folder| folder.join("hangar")))
            .or_else(|| set("HOME").map(|folder| folder.join(".local/share/hangar")))
            .context("There is no home folder: HOME is not set")?;
        let home = std::path::absolute(home)?;
        Ok(Self { folder: home.join("boxes"), environments: home.join("environments"), machines: Machines::new(&home) })
    }

    /// Makes a box from a template, and starts it.
    pub fn create(&self, name: &str, box_type: Type, template: &str, size: Size, progress: Progress) -> Result<()> {
        check_name(name)?;
        if self.path(name).exists() {
            bail!("There is already a box named {name}");
        }
        let settings = Settings {
            name: name.to_owned(),
            box_type,
            template: template.to_owned(),
            architecture: match box_type {
                Type::Vm => std::env::consts::ARCH.to_owned(),
                Type::Container => container::architecture()?,
            },
            created: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            user: person()?,
            size,
        };
        fs::create_dir_all(&self.folder).with_context(|| format!("Couldn't make the folder {}", self.folder.display()))?;
        match box_type {
            Type::Vm => self.machines.create(&settings, progress)?,
            Type::Container => container::create(&settings, progress)?,
        }
        fs::write(self.path(name), serde_json::to_string_pretty(&settings)? + "\n").context("Couldn't keep the box's settings")?;
        self.start(name, progress)
    }

    /// All boxes, by name.
    pub fn list(&self) -> Result<Vec<(Settings, Status)>> {
        let boxes = self.all()?;
        let has_containers = boxes.iter().any(|settings| settings.box_type == Type::Container);
        let running = if has_containers { container::running().ok() } else { None };
        let status = |settings: &Settings| match (settings.box_type, &running) {
            (Type::Vm, _) if self.machines.is_running(&settings.name) => Status::Running,
            (Type::Container, Some(running)) if running.contains(&settings.name) => Status::Running,
            (Type::Container, None) => Status::Unavailable,
            _ => Status::Stopped,
        };
        Ok(boxes.into_iter().map(|settings| (settings.clone(), status(&settings))).collect())
    }

    /// The box with this name, or the only one if none is given.
    pub fn find(&self, name: Option<&str>) -> Result<String> {
        if let Some(name) = name {
            return Ok(self.settings(name)?.name);
        }
        let names: Vec<_> = self.all()?.into_iter().map(|settings| settings.name).collect();
        match names.as_slice() {
            [] => bail!("There is no box yet. Make one with: hangar box create NAME --type vm (or container)"),
            [name] => Ok(name.clone()),
            _ => bail!("Say which box: {}", names.join(", ")),
        }
    }

    pub fn start(&self, name: &str, progress: Progress) -> Result<()> {
        // It is started once its agent answers.
        self.connect(name, progress).map(drop)
    }

    pub fn stop(&self, name: &str) -> Result<()> {
        let settings = self.settings(name)?;
        match settings.box_type {
            Type::Vm => self.machines.stop(&settings),
            Type::Container => container::stop(name),
        }
    }

    /// Removes the box and all files in it.
    pub fn remove(&self, name: &str) -> Result<()> {
        let settings = self.settings(name)?;
        match settings.box_type {
            Type::Vm => self.machines.remove(name)?,
            Type::Container => container::remove(name)?,
        }
        let _ = fs::remove_file(self.environments.join(format!("{name}.json")));
        fs::remove_file(self.path(name)).context("Couldn't remove the box's settings")
    }

    /// Connects to the box's agent. The box is started if it is stopped.
    pub fn connect(&self, name: &str, progress: Progress) -> Result<Connection> {
        let settings = self.settings(name)?;
        match settings.box_type {
            Type::Vm => self.machines.connect(&settings, progress),
            Type::Container => container::connect(&settings, progress),
        }
    }

    /// The box's environments. A box that is stopped isn't started for it: they are those that it last had.
    pub fn environments(&self, name: &str, status: Status) -> Result<Vec<EnvironmentInfo>> {
        let file = self.environments.join(format!("{name}.json"));
        if status == Status::Running {
            let Reply::Environments(environments) = self.connect(name, &mut |_| ())?.ask(Request::Environments, &mut |_| ())? else {
                bail!("Unexpected answer from the box {name}");
            };
            fs::create_dir_all(&self.environments)?;
            let new = file.with_extension(format!("{}.new", std::process::id()));
            fs::write(&new, serde_json::to_vec(&environments)?)?;
            fs::rename(new, file)?;
            return Ok(environments);
        }
        let mut environments: Vec<EnvironmentInfo> = match fs::read(file) {
            Err(error) if error.kind() == ErrorKind::NotFound => vec![],
            text => serde_json::from_slice(&text?)?,
        };
        for environment in &mut environments {
            environment.status = EnvironmentStatus::Stopped;
        }
        Ok(environments)
    }

    fn all(&self) -> Result<Vec<Settings>> {
        let files = match fs::read_dir(&self.folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(vec![]),
            files => files?,
        };
        let mut boxes = vec![];
        for file in files {
            let path = file?.path();
            if let Some(name) = path.file_name().and_then(|name| name.to_str()?.strip_suffix(".json")) {
                boxes.push(self.settings(name)?);
            }
        }
        boxes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(boxes)
    }

    fn settings(&self, name: &str) -> Result<Settings> {
        check_name(name)?;
        let text = match fs::read_to_string(self.path(name)) {
            Err(error) if error.kind() == ErrorKind::NotFound => bail!("There is no box named {name}"),
            text => text.with_context(|| format!("Couldn't read the settings of the box {name}"))?,
        };
        serde_json::from_str(&text).with_context(|| format!("The settings of the box {name} are damaged"))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.json"))
    }
}

/// Names what the bytes are.
fn short_hash(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// A box's name is its host name too.
fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        bail!("A box's name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
    }
    Ok(())
}

/// The user that a person gets in their boxes: their name and ID here, unless they are `root`.
fn person() -> Result<User> {
    let id = nix::unistd::getuid();
    if id.is_root() {
        return Ok(User { name: "hangar".into(), id: 1000 });
    }
    let user = nix::unistd::User::from_uid(id)?.context("This user has no name")?;
    let mut name: String =
        user.name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).take(32).collect();
    if !name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') {
        name.insert(0, '_');
    }
    Ok(User { name, id: id.as_raw() })
}
