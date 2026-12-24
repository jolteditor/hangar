//! Bays that are virtual machines, each run by a process of its own, `hangar-krun`.
//!
//! A bay is a folder with two disks: one for its system, and one for what is kept when that is replaced. The kernel
//! and the agent come from Hangar at each start.

mod disk;
pub mod machine;
mod programs;
pub use programs::download as download_programs;
mod registry;
mod template;

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, Message, Request, Start, introduce};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getuid};

use crate::agent::Agent;
use crate::{Carrier, Connection, Files, Progress, Settings};

/// How long a bay may take to start. One that ends is noticed at once, so this is only for one that hangs, and has to be
/// enough for a computer that is busy.
const TIME_TO_START: Duration = Duration::from_secs(120);

/// How long a bay may take to stop by itself.
const TIME_TO_STOP: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Machines {
    /// Holds a folder for each bay.
    folder: PathBuf,
    /// Holds a folder for each template, with the same disks.
    templates: PathBuf,
    /// Holds what the machines run on.
    programs: PathBuf,
}

impl Machines {
    /// The machines are in one folder, and what they share in another.
    pub fn new(home: &Path, common: &Path) -> Self {
        Self { folder: home.join("machines"), templates: common.join("templates"), programs: common.join("programs") }
    }

    pub fn prepare_programs(&self) -> Result<()> {
        check_computer()?;
        programs::kernel()?;
        self.krun()?;
        self.gvproxy().map(drop)
    }

    /// Opens a connection to the bay, on which nothing has been said.
    pub fn open(&self, name: &str) -> Result<UnixStream> {
        machine::open(&self.folder(name)).with_context(|| format!("Couldn't connect to the bay {name}"))
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// With files, they are what another computer's [`Self::send_template`] writes. Without, the template is prepared here.
    pub fn create(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        check_computer()?;
        let folder = self.folder(&settings.name);
        if folder.exists() {
            bail!("There is already a folder {}, which may be of an earlier bay. Delete it if you don't need its files", folder.display());
        }
        let mut source = self.source(settings, files, progress)?;
        fs::create_dir_all(&folder).with_context(|| format!("Couldn't make the folder {}", folder.display()))?;
        let mut copy = || {
            source.copy(machine::SYSTEM, &folder.join(system(settings)))?;
            source.copy(machine::DATA, &folder.join(machine::DATA))
        };
        let copied = copy();
        if copied.is_err() {
            let _ = machine::delete(&folder);
        }
        copied
    }

    fn source<'a>(&self, settings: &Settings, files: Files<'a>, progress: Progress) -> Result<Source<'a>> {
        match files {
            Some(files) => {
                progress("Copying the template");
                Ok(Source::Files(files))
            }
            None => Ok(Source::Folder(self.template(&settings.template, progress)?)),
        }
    }

    /// Makes the system that the settings name, beside another that the bay may have.
    pub fn make_system(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        let mut source = self.source(settings, files, progress)?;
        let copied = source.copy(machine::SYSTEM, &self.folder(&settings.name).join(system(settings)));
        if copied.is_err() {
            let _ = self.remove_system(settings);
        }
        copied
    }

    pub fn remove_system(&self, settings: &Settings) -> Result<()> {
        Ok(fs::remove_file(self.folder(&settings.name).join(system(settings)))?)
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.process(name).is_some()
    }

    /// The ID of the process that runs the bay.
    pub fn process(&self, name: &str) -> Option<i32> {
        machine::process(&self.folder(name)).map(Pid::as_raw)
    }

    pub fn stop(&self, settings: &Settings) -> Result<()> {
        let folder = self.folder(&settings.name);
        if machine::process(&folder).is_none() {
            return Ok(());
        }
        if let Some(connection) = try_connect(&folder, &Agent::find(&settings.architecture)?)
            && connection.ask(Request::PowerOff, &mut |_| ()).is_ok()
        {
            let start = Instant::now();
            while start.elapsed() < TIME_TO_STOP {
                if machine::process(&folder).is_none() {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        end(&folder)
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let folder = self.folder(name);
        end(&folder)?;
        machine::delete(&folder).context("Couldn't delete the bay's files")
    }

    /// None if the bay doesn't run. One that is shutting down doesn't answer any more, and is waited for.
    pub fn connect(&self, settings: &Settings) -> Result<Option<Connection>> {
        wait_for_connection(settings, &self.folder(&settings.name), &Agent::find(&settings.architecture)?)
    }

    pub fn boot(&self, settings: &Settings) -> Result<Connection> {
        let agent = Agent::find(&settings.architecture)?;
        let folder = self.folder(&settings.name);
        let disks = [system(settings), machine::DATA.to_owned()];
        if let Some(missing) = disks.iter().map(|disk| folder.join(disk)).find(|disk| !disk.exists()) {
            bail!("The bay's files are gone: there is no {}", missing.display());
        }
        let boot = Boot {
            host_name: settings.name.clone(),
            agent_path: agent.path(),
            user: settings.user.clone(),
            name_server: Some(machine::GATEWAY.to_owned()),
            shared: settings.shared_now()?,
            owner: getuid().as_raw(),
            disk: settings.size.disk,
        };
        self.start(&folder, &Start::Boot(boot), &agent, settings.size, &disks)?;
        wait_for_connection(settings, &folder, &agent)?.with_context(|| no_start(settings, &folder))
    }
}

/// Where a bay's disks are copied from.
enum Source<'a> {
    Folder(PathBuf),
    /// Has the disks in turn, that with the system first.
    Files(&'a mut dyn Read),
}

impl Source<'_> {
    fn copy(&mut self, disk: &str, to: &Path) -> Result<()> {
        match self {
            Self::Folder(folder) => disk::copy(&folder.join(disk), to).map_err(Into::into),
            Self::Files(files) => disk::receive(files, to),
        }
        .context("Couldn't copy the template")
    }
}

/// The disk with the bay's system.
fn system(settings: &Settings) -> String {
    format!("system-{}.img", settings.system)
}

/// Says what is missing if this computer can't run virtual machines.
fn check_computer() -> Result<()> {
    if cfg!(all(target_os = "macos", not(target_arch = "aarch64"))) {
        bail!("VMs need a Mac with Apple silicon. This one can have container bays");
    }
    if cfg!(target_os = "linux") {
        match File::options().read(true).write(true).open("/dev/kvm") {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                bail!("You may not run VMs on this computer. To be allowed to, run: sudo usermod -aG kvm $USER, and sign in again")
            }
            Err(error) => bail!("This computer can't run VMs, but it can have container bays. /dev/kvm: {error}"),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// None if the machine doesn't run, or ends before it answers.
fn wait_for_connection(settings: &Settings, folder: &Path, agent: &Agent) -> Result<Option<Connection>> {
    let start = Instant::now();
    while machine::process(folder).is_some() {
        if let Some(connection) = try_connect(folder, agent) {
            return Ok(Some(connection));
        }
        if start.elapsed() > TIME_TO_START {
            bail!(no_start(settings, folder));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(None)
}

fn no_start(settings: &Settings, folder: &Path) -> String {
    format!("The bay {} didn't start. {}", settings.name, machine::problem(folder))
}

/// None if the bay doesn't answer, as while it starts.
fn try_connect(folder: &Path, agent: &Agent) -> Option<Connection> {
    let mut socket = machine::open(folder).ok()?;
    // macOS doesn't let it be set once the other end is gone, which is an answer too.
    socket.set_read_timeout(Some(TIME_TO_START)).ok()?;
    introduce(&mut socket, &agent.id, &agent.program).ok()?;
    connection(socket)
}

/// Makes a connection of one to a bay elsewhere, from [`crate::Bays::open_connection`] there. It fails with an [`io::Error`] if the
/// bay doesn't answer.
pub fn introduce_to(mut socket: UnixStream, architecture: &str) -> Result<Connection> {
    // It says which file is sent there.
    if !matches!(architecture, "aarch64" | "x86_64") {
        bail!("This version of Hangar doesn't know the bay's architecture");
    }
    let agent = Agent::find(architecture)?;
    introduce(&mut socket, &agent.id, &agent.program)?;
    connection(socket).ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof).into())
}

/// Waits for the agent to say that it is ready.
fn connection(socket: UnixStream) -> Option<Connection> {
    let mut reader: Box<dyn Read + Send> = Box::new(BufReader::new(socket.try_clone().ok()?));
    let Ok(Some(Message::Ready)) = Message::read(&mut reader) else { return None };
    socket.set_read_timeout(None).ok()?;
    let writer = Box::new(Writer(socket.try_clone().ok()?));
    Some(Connection { reader, writer, carrier: Carrier::Socket(socket) })
}

/// Tells the agent when there is nothing more to come.
struct Writer(UnixStream);

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

/// Ends a machine at once, as if its power were cut.
fn end(folder: &Path) -> Result<()> {
    while let Some(process) = machine::process(folder) {
        // It may end by itself in between.
        let _ = kill(process, Signal::SIGKILL);
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
