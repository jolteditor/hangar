//! Bays that are virtual machines, each run by a process of its own, `hangar-krun`.
//!
//! A bay is a folder with two disks: one for its system, and one for what is kept when that is replaced. The kernel
//! and the agent come from Hangar at each start.

mod disk;
pub mod machine;
mod programs;
pub use programs::download as download_programs;
mod snapshots;
pub use snapshots::Taken;
mod template;

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, Request, Start};
use nix::unistd::{Pid, getuid};

use crate::agent::Agent;
use crate::registry::Login;
use crate::templates::Templates;
use crate::{Connection, Copy, Files, Progress, Runner, Settings, process};

/// Where a copy of the bay's disks is while it is sent, in the bay's folder.
const COPY: &str = "copy";

/// How often it is told how a copy goes.
const TIME_TO_TELL: Duration = Duration::from_secs(2);

pub struct Machines {
    /// Holds a folder for each bay.
    folder: PathBuf,
    /// Each has the same disks.
    templates: Templates,
    /// Holds what the machines run on.
    programs: PathBuf,
}

impl Machines {
    /// The machines are in one folder, and what they share in another.
    pub fn new(home: &Path, common: &Path) -> Self {
        let templates = Templates { folder: common.join("templates") };
        Self { folder: home.join("machines"), templates, programs: common.join("programs") }
    }

    pub fn prepare_programs(&self) -> Result<()> {
        check_computer()?;
        programs::kernel()?;
        self.krun()?;
        self.gvproxy().map(drop)
    }

    fn folder(&self, settings: &Settings) -> PathBuf {
        self.folder.join(&settings.name)
    }

    /// Has a bay go on that is suspended.
    fn go_on(&self, settings: &Settings, agent: &Agent) -> Result<Connection> {
        let folder = self.folder(settings);
        let connect = || {
            self.resume(&folder)?;
            process::wait_for_connection(settings, &folder, agent)?.with_context(|| process::problem(&folder))
        };
        let gone = || format!("The bay {0} can't go on. To give up what ran in it, and keep its files: hangar bay stop {0}", settings.name);
        let time = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        connect().with_context(gone)?.ask(Request::Resumed { time: time() }, &mut |_| ())?;
        process::wait_for_connection(settings, &folder, agent)?.with_context(|| process::problem(&folder)).with_context(gone)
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
}

impl Runner for Machines {
    fn create(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        check_computer()?;
        let folder = self.folder(settings);
        if folder.exists() {
            bail!("There is already a folder {}, which may be of an earlier bay. Delete it if you don't need its files", folder.display());
        }
        let mut source = self.source(settings, files, progress)?;
        fs::create_dir_all(&folder).with_context(|| format!("Couldn't make the folder {}", folder.display()))?;
        let mut copy = || {
            source.copy(machine::SYSTEM, &folder.join(system(settings)))?;
            source.copy(machine::DATA, &folder.join(machine::DATA))
        };
        copy().inspect_err(|_| drop(process::delete(&folder)))
    }

    fn make_system(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        let mut source = self.source(settings, files, progress)?;
        let copied = source.copy(machine::SYSTEM, &self.folder(settings).join(system(settings)));
        copied.inspect_err(|_| drop(self.remove_system(settings)))
    }

    fn remove_system(&self, settings: &Settings) -> Result<()> {
        Ok(fs::remove_file(self.folder(settings).join(system(settings)))?)
    }

    fn boot(&self, settings: &Settings) -> Result<Connection> {
        let agent = Agent::find(&settings.architecture)?;
        let folder = self.folder(settings);
        if self.is_suspended(settings) {
            return self.go_on(settings, &agent);
        }
        let disks = [system(settings), machine::DATA.to_owned()];
        if let Some(missing) = disks.iter().map(|disk| folder.join(disk)).find(|disk| !disk.exists()) {
            bail!("The bay's files are gone: there is no {}", missing.display());
        }
        let boot = Boot {
            name_server: Some(machine::GATEWAY.to_owned()),
            shared: settings.shared_now()?,
            owner: getuid().as_raw(),
            disk: settings.size.disk,
            ..Boot::new(&settings.name, agent.path(), settings.user.clone())
        };
        self.start(&folder, &Start::Boot(boot), &agent, settings.size, &disks)?;
        process::wait_for_connection(settings, &folder, &agent)?.with_context(|| process::no_start(settings, &folder))
    }

    fn connect(&self, settings: &Settings) -> Result<Option<Connection>> {
        process::wait_for_connection(settings, &self.folder(settings), &Agent::find(&settings.architecture)?)
    }

    fn stop(&self, settings: &Settings) -> Result<()> {
        process::stop(settings, &self.folder(settings))
    }

    fn suspend(&self, settings: &Settings) -> Result<()> {
        if let Some(connection) = self.connect(settings)? {
            connection.ask(Request::Suspend, &mut |_| ())?;
        }
        machine::suspend(&self.folder(settings)).with_context(|| format!("Couldn't suspend the bay {}", settings.name))
    }

    fn is_suspended(&self, settings: &Settings) -> bool {
        self.folder(settings).join(machine::SUSPENDED).exists()
    }

    fn forget(&self, settings: &Settings) -> Result<()> {
        if self.is_suspended(settings) {
            process::delete(&machine::set_aside(&self.folder(settings))?)?;
        }
        Ok(())
    }

    fn remove(&self, settings: &Settings) -> Result<()> {
        let folder = self.folder(settings);
        process::end(&folder)?;
        process::delete(&folder).context("Couldn't delete the bay's files")
    }

    fn process(&self, settings: &Settings) -> Option<i32> {
        process::process(&self.folder(settings)).map(Pid::as_raw)
    }

    fn open(&self, settings: &Settings) -> Result<UnixStream> {
        process::open(&self.folder(settings)).with_context(|| format!("Couldn't connect to the bay {}", settings.name))
    }

    fn copy(&self, settings: &Settings) -> Result<Option<Copy>> {
        let folder = self.folder(settings);
        let copy = folder.join(COPY);
        // One may be left from when this ended in the middle.
        process::delete(&copy)?;
        fs::create_dir(&copy).context("Couldn't make a folder for a copy of the bay")?;
        let copy = Copy(copy);
        for disk in [system(settings), machine::DATA.to_owned()] {
            if let Err(error) = disk::clone(&folder.join(&disk), &copy.0.join(&disk)) {
                if error.kind() == io::ErrorKind::NotFound {
                    return Err(error).context("The bay's files are gone");
                }
                return Ok(None);
            }
        }
        Ok(Some(copy))
    }

    fn send(&self, settings: &Settings, copy: Option<&Copy>, to: &mut dyn Write, progress: Progress) -> Result<()> {
        let folder = copy.map_or_else(|| self.folder(settings), |copy| copy.0.clone());
        let disks = [system(settings), machine::DATA.to_owned()].map(|disk| folder.join(disk));
        let size = |disk: &PathBuf| fs::metadata(disk).map(|data| data.blocks() * 512);
        let total = disks.iter().map(size).sum::<io::Result<u64>>().context("The bay's files are gone")?;
        let mut to = Counted { to, count: 0, total, told: Instant::now(), progress };
        for disk in &disks {
            disk::send(disk, &mut to).context("Couldn't send the bay's files")?;
        }
        Ok(())
    }

    fn receive(&self, settings: &Settings, from: &mut dyn Read) -> Result<()> {
        check_computer()?;
        let folder = self.folder(settings);
        if folder.exists() {
            bail!("There is already a folder {}", folder.display());
        }
        fs::create_dir_all(&folder).with_context(|| format!("Couldn't make the folder {}", folder.display()))?;
        let mut receive = || {
            disk::receive(from, &folder.join(system(settings)))?;
            disk::receive(from, &folder.join(machine::DATA))
        };
        receive().context("Couldn't get the bay's files").inspect_err(|_| drop(process::delete(&folder)))
    }

    fn prepare_template(&self, name: &str, login: Option<Login>, progress: Progress) -> Result<()> {
        self.prepare(name, login, progress)
    }

    fn send_template(&self, name: &str, to: &mut dyn Write) -> Result<()> {
        self.send(name, to)
    }
}

/// Tells how much of a bay's files has been written.
struct Counted<'a> {
    to: &'a mut dyn Write,
    count: u64,
    total: u64,
    told: Instant,
    progress: Progress<'a>,
}

impl Write for Counted<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.to.write(bytes)?;
        self.count += count as u64;
        if self.told.elapsed() > TIME_TO_TELL {
            self.told = Instant::now();
            let part = (self.count * 100 / self.total.max(1)).min(100);
            (self.progress)(&format!("Copying the bay's files: {part}% of {} MB", self.total >> 20));
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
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
