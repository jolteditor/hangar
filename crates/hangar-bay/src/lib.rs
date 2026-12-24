//! The bays on this computer: Linux systems that hold environments.
//!
//! A bay's files are with what runs it: in Docker's volumes, or on the disks of a VM. Besides, there is a file with
//! each bay's settings.

mod agent;
mod container;
mod docker;
mod shared;
mod template;
mod vm;
mod watch;

use std::fs::{self, DirBuilder, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{EnvironmentInfo, EnvironmentStatus, Message, Reply, Request, Shared, User};
use hangar_types::{Bay, Environment};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use agent::program;
pub use hangar_types::{BayStatus as Status, BayType as Type};
use vm::Machines;
pub use vm::machine;
pub use vm::machine::computer;
pub use vm::{download_programs, introduce_to};
pub use watch::{Follow, Found};

/// What is kept of a bay on this computer.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Settings {
    pub name: String,
    /// Tells it from bays of the same name that other people on this computer have.
    pub id: String,
    /// Names the system that it has now: another one is made beside it when it is rebuilt.
    pub system: String,
    #[serde(rename = "type")]
    pub bay_type: Type,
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
    /// Folders of this computer that it has too, by their paths in it.
    #[serde(default)]
    pub shared: Vec<Shared>,
}

impl Settings {
    fn unique_name(&self) -> String {
        format!("{}-{}", self.name, self.id)
    }

    /// What programs are told of the bay.
    fn told(&self, status: Status) -> Result<Bay> {
        let size = match self.bay_type {
            Type::Vm => {
                let (memory, processors) = self.size.resolve()?;
                Some(hangar_types::Size { memory, processors, disk: self.size.disk })
            }
            Type::Container => None,
        };
        Ok(Bay {
            name: self.name.clone(),
            bay_type: self.bay_type,
            template: self.template.clone(),
            architecture: self.architecture.clone(),
            status,
            created: self.created,
            size,
            shared: self.shared.clone(),
        })
    }
}

/// How much of this computer a VM may use at most.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Size {
    /// In bytes. Half of this computer's if none is given.
    pub memory: Option<u64>,
    /// All of this computer's if none is given.
    pub processors: Option<u8>,
    /// How much its files may take, in bytes. As much as there is if none is given.
    #[serde(default)]
    pub disk: Option<u64>,
}

impl Size {
    /// What a VM of this size has on this computer.
    pub fn resolve(self) -> Result<(u64, u8)> {
        let (memory, processors) = vm::machine::computer()?;
        Ok((self.memory.unwrap_or(memory / 2), self.processors.unwrap_or(processors)))
    }

    fn check(self) -> Result<()> {
        let (memory, processors) = vm::machine::computer()?;
        if self.memory.is_some_and(|wanted| wanted > memory) {
            bail!("This computer has only {} MB of memory", memory >> 20);
        }
        if self.memory.is_some_and(|wanted| wanted < LEAST_MEMORY) {
            bail!("A VM needs at least {} MB of memory", LEAST_MEMORY >> 20);
        }
        if self.processors.is_some_and(|wanted| wanted > processors) {
            bail!("A VM can have only {processors} processors on this computer");
        }
        if self.disk.is_some_and(|wanted| wanted < LEAST_DISK) {
            bail!("A VM needs at least {} GB of disk", LEAST_DISK >> 30);
        }
        Ok(())
    }
}

/// What a bay is to be.
pub struct New<'a> {
    pub name: &'a str,
    pub bay_type: Type,
    pub template: &'a str,
    pub size: Size,
    /// Folders of this computer that it shares, each read-only or not.
    pub folders: &'a [(PathBuf, bool)],
    /// The person's user in it. One like the user here if none is given.
    pub user: Option<User>,
    /// For a VM, its template, which is prepared here if none is given.
    pub files: Files<'a>,
}

/// A template for VMs as [`Bays::send_template`] writes it elsewhere.
pub type Files<'a> = Option<&'a mut dyn Read>;

/// With half of it, a VM starts, but Docker in it has too little.
const LEAST_MEMORY: u64 = 512 << 20;

/// Enough for the system and what an environment needs to start.
const LEAST_DISK: u64 = 2 << 30;

/// Told what is being done, for the person who waits.
pub type Progress<'a> = &'a mut dyn FnMut(&str);

/// A connection to a bay's agent, which has said that it is ready.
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
                _ => bail!("The bay closed the connection"),
            }
        }
    }
}

#[derive(Clone)]
pub struct Bays {
    /// Holds all that Hangar keeps.
    home: PathBuf,
    /// Holds a file for each bay.
    folder: PathBuf,
    /// Holds a file for each bay with the environments that it last had.
    environments: PathBuf,
    machines: Machines,
}

impl Bays {
    /// The bays of this user: in `$HANGAR_HOME`, or where the system keeps data of programs.
    pub fn open() -> Result<Self> {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let home = set("HANGAR_HOME")
            .or_else(|| set("XDG_DATA_HOME").map(|folder| folder.join("hangar")))
            .or_else(|| set("HOME").map(|folder| folder.join(".local/share/hangar")))
            .context("There is no home folder: HOME is not set")?;
        Self::open_in(&home, &home)
    }

    /// The bays in a folder. The templates and programs that they need are in another, which several such folders can share.
    pub fn open_in(home: &Path, common: &Path) -> Result<Self> {
        // Later there may be another one in its place.
        program()?;
        let (home, common) = (std::path::absolute(home)?, std::path::absolute(common)?);
        // What is in bays is for nobody else on this computer to read.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&home)
            .with_context(|| format!("Couldn't make the folder {}", home.display()))?;
        Ok(Self { folder: home.join("bays"), environments: home.join("environments"), machines: Machines::new(&home, &common), home })
    }

    /// The folder that holds all that Hangar keeps.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Gets ready the programs that VMs run on.
    pub fn prepare_programs(&self) -> Result<()> {
        self.machines.prepare_programs()
    }

    /// Gets ready a template for VMs.
    pub fn prepare_template(&self, template: &str, progress: Progress) -> Result<()> {
        self.machines.template(template, progress).map(drop)
    }

    /// Writes a template for VMs, for [`New::files`] of bays elsewhere. It is made ready first if it isn't.
    pub fn send_template(&self, template: &str, to: &mut dyn Write) -> Result<()> {
        self.machines.send_template(template, to)
    }

    /// Makes a bay from a template, and starts it.
    pub fn create(&self, new: New, progress: Progress) -> Result<()> {
        let New { name, bay_type, template, size, folders, user, files } = new;
        check_name(name)?;
        fs::create_dir_all(&self.folder).with_context(|| format!("Couldn't make the folder {}", self.folder.display()))?;
        let _turn = self.turn(name)?;
        if self.path(name).exists() {
            bail!("There is already a bay named {name}");
        }
        size.check()?;
        let mut shared = vec![];
        for (folder, read_only) in folders {
            shared::add(&mut shared, shared::find(folder, *read_only, &self.home)?);
        }
        let settings = Settings {
            name: name.to_owned(),
            id: new_id(),
            system: new_id(),
            bay_type,
            template: template.to_owned(),
            architecture: match bay_type {
                Type::Vm => std::env::consts::ARCH.to_owned(),
                Type::Container => container::architecture()?,
            },
            created: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            user: user.map_or_else(person, Ok)?,
            size,
            shared,
        };
        match bay_type {
            Type::Vm => self.machines.create(&settings, files, progress)?,
            Type::Container => container::create(&settings, progress)?,
        }
        self.keep(&settings)?;
        self.start_whole(&settings, progress)
    }

    /// Gives the bay a new system, made from the template that it has or another, and starts it. Its data stays. So does its
    /// earlier system, if the new one can't be made or doesn't start. The template may be given as [`New::files`].
    pub fn rebuild(&self, name: &str, template: Option<&str>, files: Files, progress: Progress) -> Result<()> {
        let system = new_id();
        let renew = |settings: &Settings| {
            let template = template.unwrap_or(&settings.template).to_owned();
            Settings { template, system: system.clone(), ..settings.clone() }
        };
        // What runs in the bay goes on for as long as this takes.
        let new = renew(&self.settings(name)?);
        match new.bay_type {
            Type::Vm => self.machines.make_system(&new, files, progress)?,
            Type::Container => container::make_system(&new, progress)?,
        }
        let result = self.replace_system(name, renew, progress);
        if result.is_err() {
            let _ = self.remove_system(&new);
        }
        result
    }

    fn replace_system(&self, name: &str, renew: impl Fn(&Settings) -> Settings, progress: Progress) -> Result<()> {
        let _turn = self.turn(name)?;
        // It may have changed since.
        let old = self.settings(name)?;
        let new = renew(&old);
        self.stop_now(&old)?;
        self.keep(&new)?;
        if let Err(error) = self.start_whole(&new, progress) {
            let _ = self.stop_now(&new);
            self.keep(&old)?;
            return Err(error.context("The bay keeps the system that it had, as the new one doesn't start"));
        }
        self.remove_system(&old)
    }

    fn remove_system(&self, settings: &Settings) -> Result<()> {
        match settings.bay_type {
            Type::Vm => self.machines.remove_system(settings),
            Type::Container => container::remove_system(settings),
        }
    }

    /// Waits until no other command makes, starts, changes or removes the bay, and then has others wait until this is dropped.
    fn turn(&self, name: &str) -> Result<File> {
        let file = File::create(self.folder.join(format!("{name}.lock")))?;
        file.lock()?;
        Ok(file)
    }

    /// Changes what is given of a VM's size, from its next start on. Tells whether it runs, and so still has the old one.
    pub fn resize(&self, name: &str, size: Size) -> Result<Status> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        let mut settings = self.settings(name)?;
        if settings.bay_type == Type::Container {
            bail!("Only a VM has a size. A container uses what there is");
        }
        size.check()?;
        settings.size = Size {
            memory: size.memory.or(settings.size.memory),
            processors: size.processors.or(settings.size.processors),
            disk: size.disk.or(settings.size.disk),
        };
        self.keep(&settings)?;
        Ok(self.status(&settings, None))
    }

    /// Has the bay share a folder of this computer from its next start on. Tells whether it runs, and so doesn't do so yet.
    pub fn share(&self, name: &str, folder: &Path, read_only: bool) -> Result<Status> {
        let new = shared::find(folder, read_only, &self.home)?;
        self.change_shared(name, |shared| {
            shared::add(shared, new);
            Ok(())
        })
    }

    /// Has the bay no longer share a folder, from its next start on. Tells whether it runs, and so still does.
    pub fn unshare(&self, name: &str, folder: &Path) -> Result<Status> {
        self.change_shared(name, |shared| shared::remove(shared, folder))
    }

    fn change_shared(&self, name: &str, change: impl FnOnce(&mut Vec<Shared>) -> Result<()>) -> Result<Status> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        let mut settings = self.settings(name)?;
        change(&mut settings.shared)?;
        self.keep(&settings)?;
        let containers = if settings.bay_type == Type::Container { container::running().ok() } else { None };
        Ok(self.status(&settings, containers.as_deref()))
    }

    fn keep(&self, settings: &Settings) -> Result<()> {
        // Another command may read them just now, and has to find all or nothing.
        let new = self.folder.join(format!("{}.{}.new", settings.name, std::process::id()));
        fs::write(&new, serde_json::to_string_pretty(settings)? + "\n").context("Couldn't keep the bay's settings")?;
        Ok(fs::rename(new, self.path(&settings.name))?)
    }

    /// All bays, by name.
    pub fn list(&self) -> Result<Vec<Bay>> {
        let bays = self.all()?;
        let has_containers = bays.iter().any(|settings| settings.bay_type == Type::Container);
        let containers = if has_containers { container::running().ok() } else { None };
        bays.iter().map(|settings| settings.told(self.status(settings, containers.as_deref()))).collect()
    }

    /// Told with [`container::running`], if Docker can be asked.
    fn status(&self, settings: &Settings, containers: Option<&[String]>) -> Status {
        let is_running = match (settings.bay_type, containers) {
            (Type::Vm, _) => self.machines.is_running(&settings.name),
            (Type::Container, Some(running)) => running.contains(&settings.unique_name()),
            (Type::Container, None) => return Status::Unavailable,
        };
        if is_running { Status::Running } else { Status::Stopped }
    }

    /// The bay with this name, or the only one if none is given.
    pub fn find(&self, name: Option<&str>) -> Result<String> {
        if let Some(name) = name {
            return Ok(self.settings(name)?.name);
        }
        let names: Vec<_> = self.all()?.into_iter().map(|settings| settings.name).collect();
        match names.as_slice() {
            [] => bail!("There is no bay yet. Make one with: hangar bay create NAME --type vm (or container)"),
            [name] => Ok(name.clone()),
            _ => bail!("Say which bay: {}", names.join(", ")),
        }
    }

    pub fn start(&self, name: &str, progress: Progress) -> Result<()> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        self.start_whole(&self.settings(name)?, progress)
    }

    /// Starts the bay unless it runs, and waits until its system has started. The agent is ready to connect to before that,
    /// and answers once it is so.
    fn start_whole(&self, settings: &Settings, progress: Progress) -> Result<()> {
        self.start_now(settings, progress)?.ask(Request::Environments, &mut |_| ()).map(drop)
    }

    pub fn stop(&self, name: &str) -> Result<()> {
        self.stop_now(&self.settings(name)?)
    }

    fn stop_now(&self, settings: &Settings) -> Result<()> {
        match settings.bay_type {
            Type::Vm => self.machines.stop(settings),
            Type::Container => container::stop(settings),
        }
    }

    /// Removes the bay and all files in it.
    pub fn remove(&self, name: &str) -> Result<()> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        let settings = self.settings(name)?;
        match settings.bay_type {
            Type::Vm => self.machines.remove(name)?,
            Type::Container => container::remove(&settings)?,
        }
        let _ = fs::remove_file(self.environments.join(format!("{name}.json")));
        fs::remove_file(self.path(name)).context("Couldn't remove the bay's settings")?;
        let _ = fs::remove_file(self.folder.join(format!("{name}.lock")));
        Ok(())
    }

    /// Connects to the bay's agent. The bay is started if it is stopped.
    pub fn connect(&self, name: &str, progress: Progress) -> Result<Connection> {
        // Nearly always the bay runs.
        if let Some(connection) = self.connect_running(&self.settings(name)?)? {
            return Ok(connection);
        }
        let _turn = self.turn(name)?;
        // It may have another system by now.
        self.start_now(&self.settings(name)?, progress)
    }

    /// A connection to a VM bay for a command that is elsewhere, which introduces itself with [`introduce_to`]. The bay is started if it
    /// is stopped. `known` is the process of the bay that answered last, which isn't waited for again. When that one is shutting
    /// down, the introduction fails.
    pub fn open_connection(&self, name: &str, known: &Mutex<Option<i32>>, progress: Progress) -> Result<UnixStream> {
        if self.settings(name)?.bay_type != Type::Vm {
            bail!("Only a VM can be reached from elsewhere");
        }
        let process = self.machines.process(name);
        if process.is_none() || *known.lock().unwrap() != process {
            drop(self.connect(name, progress)?);
            *known.lock().unwrap() = self.machines.process(name);
        }
        self.machines.open(name)
    }

    /// None if the bay doesn't run.
    fn connect_running(&self, settings: &Settings) -> Result<Option<Connection>> {
        match settings.bay_type {
            Type::Vm => self.machines.connect(settings),
            Type::Container => container::connect(settings),
        }
    }

    /// Starts the bay unless it runs, and connects to it. It has to be this command's turn.
    fn start_now(&self, settings: &Settings, progress: Progress) -> Result<Connection> {
        if let Some(connection) = self.connect_running(settings)? {
            return Ok(connection);
        }
        progress(&format!("Starting the bay {}", settings.name));
        match settings.bay_type {
            Type::Vm => self.machines.boot(settings),
            Type::Container => container::boot(settings),
        }
    }

    /// The bay's environments. A bay that is stopped isn't started for it: they are those that it last had.
    pub fn environments(&self, name: &str, status: Status) -> Result<Vec<Environment>> {
        Ok(self.environments_now(name, status)?.into_iter().map(|environment| told(name, environment)).collect())
    }

    fn environments_now(&self, name: &str, status: Status) -> Result<Vec<EnvironmentInfo>> {
        if status == Status::Running {
            let Reply::Environments(environments) = self.connect(name, &mut |_| ())?.ask(Request::Environments, &mut |_| ())? else {
                bail!("Unexpected answer from the bay {name}");
            };
            self.remember(name, &environments)?;
            return Ok(environments);
        }
        self.remembered(name)
    }

    fn remember(&self, name: &str, environments: &[EnvironmentInfo]) -> Result<()> {
        fs::create_dir_all(&self.environments)?;
        let new = self.environments.join(format!("{name}.{}.new", std::process::id()));
        fs::write(&new, serde_json::to_vec(environments)?)?;
        Ok(fs::rename(new, self.environments.join(format!("{name}.json")))?)
    }

    /// The environments that the bay last had, as they are while it is stopped.
    fn remembered(&self, name: &str) -> Result<Vec<EnvironmentInfo>> {
        let mut environments: Vec<EnvironmentInfo> = match fs::read(self.environments.join(format!("{name}.json"))) {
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
        let mut bays = vec![];
        for file in files {
            let path = file?.path();
            if let Some(name) = path.file_name().and_then(|name| name.to_str()?.strip_suffix(".json")) {
                match self.settings(name) {
                    // It was removed just now.
                    Err(_) if !path.exists() => {}
                    settings => bays.push(settings?),
                }
            }
        }
        bays.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(bays)
    }

    fn settings(&self, name: &str) -> Result<Settings> {
        check_name(name)?;
        let text = match fs::read_to_string(self.path(name)) {
            Err(error) if error.kind() == ErrorKind::NotFound => bail!("There is no bay named {name}"),
            text => text.with_context(|| format!("Couldn't read the settings of the bay {name}"))?,
        };
        serde_json::from_str(&text).with_context(|| format!("The settings of the bay {name} are damaged"))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.json"))
    }
}

/// What programs are told of a bay's environment.
fn told(bay: &str, EnvironmentInfo { name, folder, status, created, limits }: EnvironmentInfo) -> Environment {
    Environment { bay: bay.to_owned(), name, folder, status, created, limits }
}

fn new_id() -> String {
    // A new hasher starts with random numbers.
    format!("{:08x}", RandomState::new().hash_one(()) as u32)
}

/// Names what the bytes are.
fn short_hash(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// A bay's name is its host name too.
fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        bail!("A bay's name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
    }
    Ok(())
}

/// The user that a person gets in their bays: their name and ID here, unless they are `root`.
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
