//! The bays on this computer: Linux systems that hold environments.
//!
//! A bay's files are with what runs it, a [`Runner`]: in Docker's volumes, on the disks of a VM, or in a pod's volume. Besides, there is a file with
//! each bay's settings.

mod agent;
mod container;
mod docker;
mod pod;
mod process;
mod registry;
mod shared;
mod snapshots;
mod template;
mod templates;
mod vm;
mod watch;

use std::fs::{self, DirBuilder, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{EnvironmentInfo, EnvironmentStatus, Message, Reply, Request, Shared, User};
use hangar_types::{Bay, Environment};
use lz4_flex::frame::{BlockSize, FrameDecoder, FrameEncoder, FrameInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use agent::program;
pub use hangar_types::{BayStatus as Status, BayType as Type};
pub use process::introduce_to;
pub use registry::Login;
use vm::Machines;
pub use vm::download_programs;
pub use vm::machine;
pub use vm::machine::computer;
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
    /// Of a VM, or a container in a pod.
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
        let size = if self.bay_type == Type::Vm || self.size.memory.is_some() {
            let (memory, processors) = self.size.resolve()?;
            Some(hangar_types::Size { memory, processors, disk: self.size.disk })
        } else {
            None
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
    /// The template of a bay that Hangar runs itself, which is prepared here if none is given.
    pub files: Files<'a>,
}

/// A template as [`Bays::send_template`] writes it elsewhere.
pub type Files<'a> = Option<&'a mut dyn Read>;

/// With half of it, a VM starts, but Docker in it has too little.
const LEAST_MEMORY: u64 = 512 << 20;

/// Enough for the system and what an environment needs to start.
const LEAST_DISK: u64 = 2 << 30;

/// A folder with copies of a bay's files, which is deleted with this.
struct Copy(PathBuf);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What is sent of a bay before its files.
#[derive(Deserialize, Serialize)]
struct About {
    settings: Settings,
    environments: Vec<EnvironmentInfo>,
}

/// The most bytes of that.
const MOST_ABOUT: u64 = 16 << 20;

/// What all in a bay uses.
pub struct Used {
    /// How many seconds of a processor's time it has taken since the bay started.
    pub processor_time: f64,
    /// In bytes, without what is only kept of files.
    pub memory: u64,
    /// How many bytes are on a VM's disks.
    pub disk: Option<u64>,
}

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

/// Runs the bays of one kind, and keeps their files.
trait Runner: Send + Sync {
    /// Makes a bay's files. The template may be given as [`New::files`].
    fn create(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()>;
    /// Makes the system that the settings name, beside another that the bay may have.
    fn make_system(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()>;
    fn remove_system(&self, settings: &Settings) -> Result<()>;
    /// Starts a bay that doesn't run, or has one go on that is suspended.
    fn boot(&self, settings: &Settings) -> Result<Connection>;
    /// None if the bay doesn't run. One that is shutting down doesn't answer any more, and is waited for.
    fn connect(&self, settings: &Settings) -> Result<Option<Connection>>;
    fn stop(&self, settings: &Settings) -> Result<()>;
    fn remove(&self, settings: &Settings) -> Result<()>;

    // The rest is only for bays that Hangar runs itself.

    /// The ID of the process that runs the bay.
    fn process(&self, _: &Settings) -> Option<i32> {
        None
    }

    /// Writes a bay's memory to the disk and ends its process. What runs in it goes on at the next [`Runner::boot`].
    fn suspend(&self, _: &Settings) -> Result<()> {
        bail!("Only a VM can be suspended")
    }

    fn is_suspended(&self, _: &Settings) -> bool {
        false
    }

    /// Has a bay that is suspended be one that was stopped, as if its power had been cut.
    fn forget(&self, _: &Settings) -> Result<()> {
        Ok(())
    }

    /// Opens a connection to the bay, on which nothing has been said.
    fn open(&self, _: &Settings) -> Result<UnixStream> {
        bail!("A container of Docker's can't be reached from elsewhere")
    }

    fn prepare_template(&self, _: &str, _: Option<Login>, _: Progress) -> Result<()> {
        bail!("Docker has its own images")
    }

    /// Copies a bay's files as they are at this moment, which takes no time, and no space until the bay changes them. None if the file
    /// system can't do that.
    fn copy(&self, _: &Settings) -> Result<Option<Copy>> {
        Ok(None)
    }

    /// Writes a bay's files, or those of a copy, for [`Runner::receive`].
    fn send(&self, _: &Settings, _: Option<&Copy>, _: &mut dyn Write, _: Progress) -> Result<()> {
        bail!("Only a VM can be copied")
    }

    /// Makes a bay's files of what [`Runner::send`] wrote.
    fn receive(&self, _: &Settings, _: &mut dyn Read) -> Result<()> {
        bail!("Only a VM can be copied")
    }

    /// Writes a template, for [`New::files`]. It is made ready first if it isn't.
    fn send_template(&self, _: &str, _: &mut dyn Write) -> Result<()> {
        bail!("Docker has its own images")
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
    machines: Arc<Machines>,
    containers: Arc<dyn Runner>,
    /// Whether Docker runs the containers, which is asked for all at once.
    has_docker: bool,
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
        Ok(Self {
            folder: home.join("bays"),
            environments: home.join("environments"),
            machines: Arc::new(Machines::new(&home, &common)),
            containers: Arc::new(container::Docker),
            has_docker: true,
            home,
        })
    }

    /// The same in a pod, where Hangar runs containers itself.
    pub fn open_in_pod(folder: &Path) -> Result<Self> {
        let bays = Self::open_in(folder, folder)?;
        Ok(Self { containers: Arc::new(pod::Containers::new(folder, folder)), has_docker: false, ..bays })
    }

    fn runner(&self, bay_type: Type) -> &dyn Runner {
        match bay_type {
            Type::Vm => &*self.machines,
            Type::Container => &*self.containers,
        }
    }

    /// The containers that run, if there may be some and Docker can be asked.
    fn containers(&self, bays: &[Settings]) -> Option<Vec<String>> {
        let has_containers = self.has_docker && bays.iter().any(|settings| settings.bay_type == Type::Container);
        if has_containers { container::running().ok() } else { None }
    }

    /// The folder that holds all that Hangar keeps.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Gets ready the programs that VMs run on.
    pub fn prepare_programs(&self) -> Result<()> {
        self.machines.prepare_programs()
    }

    /// Gets ready a template for bays that Hangar runs itself.
    ///
    /// The login is for the image's registry. Bays need none then.
    pub fn prepare_template(&self, bay_type: Type, template: &str, login: Option<Login>, progress: Progress) -> Result<()> {
        self.runner(bay_type).prepare_template(template, login, progress)
    }

    /// Writes such a template, for [`New::files`] of bays elsewhere. It is made ready first if it isn't.
    pub fn send_template(&self, bay_type: Type, template: &str, to: &mut dyn Write) -> Result<()> {
        self.runner(bay_type).send_template(template, to)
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
                Type::Container if self.has_docker => container::architecture()?,
                _ => std::env::consts::ARCH.to_owned(),
            },
            created: now()?,
            user: user.map_or_else(person, Ok)?,
            size,
            shared,
        };
        self.runner(bay_type).create(&settings, files, progress)?;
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
        self.runner(new.bay_type).make_system(&new, files, progress)?;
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

    /// Writes a bay with all its files, for [`Bays::receive`]. One that runs is stopped first, or goes on if it is to `keep_running`: then what
    /// is written is how it is now. That fails if the file system can't copy files at once.
    pub fn send(&self, name: &str, keep_running: bool, to: &mut dyn Write, progress: Progress) -> Result<()> {
        self.settings(name)?;
        let turn = self.turn(name)?;
        let settings = self.settings(name)?;
        let runner = self.runner(settings.bay_type);
        // If it runs, it knows best. If it doesn't answer, there is what it last said.
        let _ = self.environments_now(name, Status::Running);
        if !keep_running {
            runner.stop(&settings)?;
        }
        let is_running = runner.process(&settings).is_some();
        // The agent of a bay that has run for long may not know of this. The copy then lacks what was written in the last seconds.
        let _ = self.sync(name);
        let copy = if keep_running { runner.copy(&settings)? } else { None };
        if is_running && copy.is_none() {
            bail!(cant_copy_running(name));
        }
        let environments = self.remembered(&settings)?;
        // Nothing starts the bay while its own files are read.
        let _turn = copy.is_none().then_some(turn);

        let mut to = FrameEncoder::with_frame_info(FrameInfo::new().block_size(BlockSize::Max4MB).content_checksum(true), to);
        let about = serde_json::to_vec(&About { settings: settings.clone(), environments })?;
        to.write_all(&u32::try_from(about.len())?.to_le_bytes())?;
        to.write_all(&about)?;
        runner.send(&settings, copy.as_ref(), &mut to, progress)?;
        to.finish()?;
        Ok(())
    }

    /// Has what programs in the bay wrote be on its disks, and on those of this computer. Nothing is done if it doesn't run.
    pub fn sync(&self, name: &str) -> Result<()> {
        if let Some(connection) = self.connect_running(&self.settings(name)?)? {
            connection.ask(Request::Sync, &mut |_| ())?;
            nix::unistd::sync();
        }
        Ok(())
    }

    /// Makes a bay with this name and size of what [`Bays::send`] wrote. It isn't started.
    pub fn receive(&self, name: &str, size: Size, from: &mut dyn Read) -> Result<()> {
        check_name(name)?;
        fs::create_dir_all(&self.folder)?;
        let _turn = self.turn(name)?;
        if self.path(name).exists() {
            bail!("There is already a bay named {name}");
        }
        size.check()?;
        let mut from = FrameDecoder::new(from);
        let mut length = [0; 4];
        from.read_exact(&mut length).context("Nothing was sent")?;
        let length = u64::from(u32::from_le_bytes(length));
        if length > MOST_ABOUT {
            bail!("It isn't a bay");
        }
        let mut about = vec![];
        (&mut from).take(length).read_to_end(&mut about)?;
        let About { settings: sent, environments } = serde_json::from_slice(&about).context("It isn't a bay")?;
        if sent.architecture != std::env::consts::ARCH {
            bail!("The bay is for another processor, {}", sent.architecture);
        }
        // What becomes part of paths, or lets it reach something here, isn't for the sender to say.
        let settings = Settings { name: name.to_owned(), id: new_id(), system: new_id(), size, shared: vec![], ..sent };
        let runner = self.runner(settings.bay_type);
        runner.receive(&settings, &mut from)?;
        // It is checked at the end whether all is as it was sent.
        if let Err(error) = io::copy(&mut from, &mut io::sink()) {
            runner.remove(&settings)?;
            return Err(error).context("The bay's files are damaged");
        }
        self.remember(name, &environments)?;
        self.keep(&settings)
    }

    fn remove_system(&self, settings: &Settings) -> Result<()> {
        self.runner(settings.bay_type).remove_system(settings)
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
        if settings.bay_type == Type::Container && self.has_docker {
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
        Ok(self.status(&settings, self.containers(std::slice::from_ref(&settings)).as_deref()))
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
        let containers = self.containers(&bays);
        bays.iter().map(|settings| settings.told(self.status(settings, containers.as_deref()))).collect()
    }

    /// Told with [`container::running`], if Docker can be asked.
    fn status(&self, settings: &Settings, containers: Option<&[String]>) -> Status {
        let is_running = match (settings.bay_type, containers) {
            (Type::Container, Some(running)) => running.contains(&settings.unique_name()),
            (Type::Container, None) if self.has_docker => return Status::Unavailable,
            _ => self.runner(settings.bay_type).process(settings).is_some(),
        };
        match is_running {
            true => Status::Running,
            false if self.runner(settings.bay_type).is_suspended(settings) => Status::Suspended,
            false => Status::Stopped,
        }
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
        let settings = self.settings(name)?;
        // Otherwise it can be done while another command waits for the bay to start.
        let _turn = if self.runner(settings.bay_type).is_suspended(&settings) { Some(self.turn(name)?) } else { None };
        self.stop_now(&settings)
    }

    /// One that is suspended goes on for this, so that what runs in it can end by itself.
    fn stop_now(&self, settings: &Settings) -> Result<()> {
        let runner = self.runner(settings.bay_type);
        if runner.is_suspended(settings) && runner.boot(settings).is_err() {
            runner.forget(settings)?;
        }
        runner.stop(settings)
    }

    /// Puts a VM aside with all that runs in it, until it is used again. Nothing is done if it doesn't run.
    pub fn suspend(&self, name: &str) -> Result<()> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        let settings = self.settings(name)?;
        let runner = self.runner(settings.bay_type);
        if settings.bay_type == Type::Vm && runner.process(&settings).is_none() {
            return Ok(());
        }
        // They are told while it is suspended.
        let _ = self.environments_now(name, Status::Running);
        runner.suspend(&settings)
    }

    /// Removes the bay and all files in it.
    pub fn remove(&self, name: &str) -> Result<()> {
        self.settings(name)?;
        let _turn = self.turn(name)?;
        let settings = self.settings(name)?;
        self.runner(settings.bay_type).remove(&settings)?;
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

    /// A connection to a bay for a command that is elsewhere, which introduces itself with [`introduce_to`]. The bay is started if it is
    /// stopped. `known` is the process of the bay that answered last, which isn't waited for again. When that one is shutting
    /// down, the introduction fails.
    pub fn open_connection(&self, name: &str, known: &Mutex<Option<i32>>, progress: Progress) -> Result<UnixStream> {
        let settings = self.settings(name)?;
        let runner = self.runner(settings.bay_type);
        let process = runner.process(&settings);
        if process.is_none() || *known.lock().unwrap() != process {
            drop(self.connect(name, progress)?);
            *known.lock().unwrap() = runner.process(&settings);
        }
        runner.open(&settings)
    }

    /// None if the bay doesn't run.
    fn connect_running(&self, settings: &Settings) -> Result<Option<Connection>> {
        self.runner(settings.bay_type).connect(settings)
    }

    /// Starts the bay unless it runs, and connects to it. It has to be this command's turn.
    fn start_now(&self, settings: &Settings, progress: Progress) -> Result<Connection> {
        if let Some(connection) = self.connect_running(settings)? {
            return Ok(connection);
        }
        let runner = self.runner(settings.bay_type);
        let what = if runner.is_suspended(settings) { "Resuming" } else { "Starting" };
        progress(&format!("{what} the bay {}", settings.name));
        runner.boot(settings)
    }

    /// The bay's environments. A bay that is stopped isn't started for it: they are those that it last had.
    pub fn environments(&self, name: &str, status: Status) -> Result<Vec<Environment>> {
        Ok(self.environments_now(name, status)?.into_iter().map(|environment| told(name, environment)).collect())
    }

    /// What all in the bay uses at this moment. None if it doesn't run.
    pub fn used(&self, name: &str) -> Result<Option<Used>> {
        let Some(connection) = self.connect_running(&self.settings(name)?)? else { return Ok(None) };
        let Reply::Used { processor_time, memory, disk } = connection.ask(Request::Used, &mut |_| ())? else {
            bail!("Unexpected answer from the bay {name}");
        };
        Ok(Some(Used { processor_time, memory, disk }))
    }

    fn environments_now(&self, name: &str, status: Status) -> Result<Vec<EnvironmentInfo>> {
        // It may have been stopped since.
        if status == Status::Running
            && let Some(connection) = self.connect_running(&self.settings(name)?)?
        {
            let Reply::Environments(environments) = connection.ask(Request::Environments, &mut |_| ())? else {
                bail!("Unexpected answer from the bay {name}");
            };
            self.remember(name, &environments)?;
            return Ok(environments);
        }
        self.remembered(&self.settings(name)?)
    }

    fn remember(&self, name: &str, environments: &[EnvironmentInfo]) -> Result<()> {
        fs::create_dir_all(&self.environments)?;
        let new = self.environments.join(format!("{name}.{}.new", std::process::id()));
        fs::write(&new, serde_json::to_vec(environments)?)?;
        Ok(fs::rename(new, self.environments.join(format!("{name}.json")))?)
    }

    /// The environments that the bay last had, as they are while it doesn't run.
    fn remembered(&self, settings: &Settings) -> Result<Vec<EnvironmentInfo>> {
        let mut environments: Vec<EnvironmentInfo> = match fs::read(self.environments.join(format!("{}.json", settings.name))) {
            Err(error) if error.kind() == ErrorKind::NotFound => vec![],
            text => serde_json::from_slice(&text?)?,
        };
        let is_suspended = self.runner(settings.bay_type).is_suspended(settings);
        for environment in &mut environments {
            environment.status = match environment.status {
                EnvironmentStatus::Stopped => EnvironmentStatus::Stopped,
                _ if is_suspended => EnvironmentStatus::Frozen,
                _ => EnvironmentStatus::Stopped,
            };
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

fn cant_copy_running(name: &str) -> String {
    format!("The file system that the bay {name} is on can't copy a bay that runs, as XFS and Btrfs can. Stop the bay first")
}

/// In seconds since 1970.
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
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
    check_name_of("bay", name)
}

fn check_name_of(what: &str, name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        bail!("A {what}'s name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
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
