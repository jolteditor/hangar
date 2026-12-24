//! Bays that are containers which Hangar runs itself, in a pod of Kubernetes. There, no Docker can be asked for one. The pod has a user
//! namespace of its own, so `root` in it, which this program and the bay are, has no rights outside.
//!
//! A bay is a folder with one folder for its system, and one for what is kept when that is replaced.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Boot, Contain, Request, Start};
use nix::unistd::Pid;

use crate::agent::Agent;
use crate::registry::{Image, Login};
use crate::templates::{Templates, download};
use crate::{Connection, Files, Progress, Runner, Settings, Size, process};

/// A template's parts.
const SYSTEM: &str = "system";
const DATA: &str = "data";

/// Where the agent in the bay listens.
const LISTEN: &str = "/run/hangar/connect.sock";

/// Runs them.
pub struct Containers {
    /// Holds a folder for each bay.
    folder: PathBuf,
    templates: Templates,
}

impl Containers {
    pub fn new(home: &Path, common: &Path) -> Self {
        Self { folder: home.join("machines"), templates: Templates { folder: common.join("templates") } }
    }

    fn folder(&self, settings: &Settings) -> PathBuf {
        self.folder.join(&settings.name)
    }

    /// A folder with a system and data, for the bay to take over. There is no other bay that would need the template.
    fn source(&self, settings: &Settings, files: Files, progress: Progress) -> Result<PathBuf> {
        let Some(files) = files else { return self.template(&settings.template, progress) };
        progress("Copying the template");
        let folder = self.folder.join(format!("{}.new", settings.name));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder)?;
        let mut tar = tar(&folder).arg("--extract").stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().context("Couldn't run tar")?;
        let copied = std::io::copy(files, &mut tar.stdin.take().context("No input")?);
        finish(tar, copied).inspect_err(|_| drop(fs::remove_dir_all(&folder))).context("Couldn't copy the template")?;
        Ok(folder)
    }

    fn template(&self, name: &str, progress: Progress) -> Result<PathBuf> {
        self.templates.get(name, [SYSTEM, DATA], &make, progress)
    }
}

/// Puts the image's system into a folder.
fn make(folder: &Path, image: &mut Image, scripts: Vec<String>, progress: Progress) -> Result<()> {
    let request = download(folder, image, scripts, name_server()?, progress)?;
    for part in [SYSTEM, DATA] {
        fs::create_dir(folder.join(part))?;
    }
    let (ours, theirs) = UnixStream::pair()?;
    let contain = Contain { system: SYSTEM.into(), data: DATA.into(), memory: None, processors: None, start: Start::Install };
    let mut child = command(folder, &contain)?.stdin(OwnedFd::from(theirs)).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let answer = match process::connection(ours) {
        Some(connection) => connection.ask(Request::Install(request), progress).map(drop),
        None => Err(anyhow::anyhow!("The container for it didn't start")),
    };
    let mut said = String::new();
    child.stderr.take().context("No output")?.read_to_string(&mut said)?;
    child.wait()?;
    answer.with_context(|| said.trim().to_owned())
}

/// The agent, which makes a container in this folder.
fn command(folder: &Path, contain: &Contain) -> Result<Command> {
    let mut command = Command::new(Agent::find(std::env::consts::ARCH)?.file);
    command.arg("contain").arg(serde_json::to_string(contain)?).current_dir(folder);
    Ok(command)
}

/// The pod's.
fn name_server() -> Result<String> {
    let text = fs::read_to_string("/etc/resolv.conf")?;
    let server = text.lines().find_map(|line| line.strip_prefix("nameserver ")).context("The pod has no DNS server")?;
    Ok(server.trim().to_owned())
}

/// Keeps all that a system's files have besides their contents.
fn tar(folder: &Path) -> Command {
    let mut command = Command::new("tar");
    command.args(["--numeric-owner", "--preserve-permissions", "--xattrs", "--xattrs-include=*"]).arg("--directory").arg(folder);
    command
}

fn finish(tar: std::process::Child, copied: std::io::Result<u64>) -> Result<()> {
    let output = tar.wait_with_output()?;
    if !output.status.success() {
        bail!("tar: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(copied.map(drop)?)
}

/// The folder with the bay's system.
fn system(settings: &Settings) -> String {
    format!("{SYSTEM}-{}", settings.system)
}

impl Runner for Containers {
    fn create(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        let (folder, source) = (self.folder(settings), self.source(settings, files, progress)?);
        let take = || {
            fs::create_dir_all(&folder)?;
            fs::rename(source.join(SYSTEM), folder.join(system(settings)))?;
            fs::rename(source.join(DATA), folder.join(DATA))
        };
        let taken = take();
        let _ = fs::remove_dir_all(&source);
        taken.inspect_err(|_| drop(process::delete(&folder))).context("Couldn't take the template over")
    }

    fn make_system(&self, settings: &Settings, files: Files, progress: Progress) -> Result<()> {
        let source = self.source(settings, files, progress)?;
        let taken = fs::rename(source.join(SYSTEM), self.folder(settings).join(system(settings)));
        let _ = fs::remove_dir_all(&source);
        taken.context("Couldn't take the template over")
    }

    fn remove_system(&self, settings: &Settings) -> Result<()> {
        Ok(fs::remove_dir_all(self.folder(settings).join(system(settings)))?)
    }

    fn boot(&self, settings: &Settings) -> Result<Connection> {
        let agent = Agent::find(&settings.architecture)?;
        let folder = self.folder(settings);
        let boot = Boot { listen: Some(LISTEN.to_owned()), ..Boot::new(&settings.name, agent.path(), settings.user.clone()) };
        let Size { memory, processors, .. } = settings.size;
        let contain = Contain { system: system(settings), data: DATA.into(), memory, processors, start: Start::Boot(boot) };
        process::start(&mut command(&folder, &contain)?, &folder)?;
        process::wait_for_connection(settings, &folder, &agent)?.with_context(|| process::no_start(settings, &folder))
    }

    fn connect(&self, settings: &Settings) -> Result<Option<Connection>> {
        process::wait_for_connection(settings, &self.folder(settings), &Agent::find(&settings.architecture)?)
    }

    fn stop(&self, settings: &Settings) -> Result<()> {
        process::stop(settings, &self.folder(settings))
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

    fn prepare_template(&self, name: &str, login: Option<Login>, progress: Progress) -> Result<()> {
        self.templates.prepare(name, login, [SYSTEM, DATA], &make, progress)
    }

    fn send_template(&self, name: &str, to: &mut dyn Write) -> Result<()> {
        let folder = self.template(name, &mut |_| ())?;
        let mut tar = tar(&folder).args(["--create", SYSTEM, DATA]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let copied = std::io::copy(&mut tar.stdout.take().context("No output")?, to);
        finish(tar, copied)
    }
}
