//! Where the hosts of bays run on a machine.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use hangar_link::host::Login;
use hangar_types::Size;
use hangar_types::api::Event;
use nix::sys::signal::{Signal, kill};
use nix::sys::statvfs::statvfs;
use nix::unistd::Pid;

use crate::confine::Confinement;
use crate::machine::{Folders, Record};

pub enum Place {
    /// Each in a unit of systemd, as a user of its own.
    Confined(Confinement),
    /// As children of this process.
    Unconfined(Mutex<HashMap<String, Child>>),
}

impl Place {
    pub fn new(unconfined: bool, folders: &Folders, allow: Vec<String>) -> Result<Self> {
        if unconfined {
            return Ok(Self::Unconfined(Mutex::default()));
        }
        if !cfg!(target_os = "linux") {
            bail!("Bays can be confined only on Linux. To try Hangar out here, add --unconfined");
        }
        Ok(Self::Confined(Confinement::new(folders, allow)?))
    }

    pub fn prepare(&self, folders: &Folders, template: &str, login: Option<&Login>, progress: &mut dyn FnMut(&str)) -> Result<()> {
        let mut command = match self {
            Self::Confined(confinement) => confinement.prepare(folders)?,
            Self::Unconfined(_) => Command::new(hangar_bay::program()?),
        };
        command.args(["prepare", "--common"]).arg(&folders.data).args(["--", template]);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        // Everyone on the machine can see the arguments. If it doesn't read this, it says why it ended.
        let _ = child.stdin.take().context("There is no input")?.write_all(&serde_json::to_vec(&login)?);
        let mut last = None;
        for line in BufReader::new(child.stdout.take().context("There is no output")?).lines() {
            match serde_json::from_str(&line?)? {
                Event::Progress(text) => progress(&text),
                event => last = Some(event),
            }
        }
        let mut error = String::new();
        child.stderr.take().context("There is no output")?.read_to_string(&mut error)?;
        child.wait()?;
        match last {
            Some(Event::Done) => Ok(()),
            Some(Event::Failed(error)) => bail!(error),
            _ => bail!("Couldn't prepare the template {template}: {}", error.trim()),
        }
    }

    /// Gives a file or a folder, without what is in it, to the bay's user.
    pub fn own(&self, path: &Path, number: u32) -> Result<()> {
        match self {
            Self::Confined(confinement) => confinement.own(path, number),
            Self::Unconfined(_) => Ok(()),
        }
    }

    /// Starts a bay's host, unless it runs.
    pub fn start(&self, folders: &Folders, id: &str, record: &Record) -> Result<()> {
        match self {
            Self::Confined(confinement) => confinement.start(folders, id, record),
            Self::Unconfined(children) => {
                let mut children = children.lock().unwrap();
                if let Some(child) = children.get_mut(id)
                    && child.try_wait()?.is_none()
                {
                    return Ok(());
                }
                if crate::bay::is_hosted(&folders.bay(id)) {
                    return Ok(());
                }
                let mut command = Command::new(hangar_bay::program()?);
                command.arg("bay").arg("--folder").arg(folders.bay(id)).arg("--common").arg(&folders.data).stdin(Stdio::null());
                children.insert(id.to_owned(), command.spawn().context("Couldn't start the bay's host")?);
                Ok(())
            }
        }
    }

    /// Lets the bay use what a VM of this size needs.
    pub fn allow(&self, id: &str, size: Size) -> Result<()> {
        match self {
            Self::Confined(confinement) => confinement.allow(id, size),
            Self::Unconfined(_) => Ok(()),
        }
    }

    /// Ends a bay's host, which stops the bay first.
    pub fn end(&self, id: &str) -> Result<()> {
        match self {
            Self::Confined(confinement) => confinement.end(id),
            Self::Unconfined(children) => {
                let child = children.lock().unwrap().remove(id);
                if let Some(mut child) = child {
                    let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
                    child.wait()?;
                }
                Ok(())
            }
        }
    }

    /// Bays go on without this process if they are units of systemd. Children end with it.
    pub fn close(&self) {
        if let Self::Unconfined(children) = self {
            let mut children = children.lock().unwrap();
            for child in children.values() {
                let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
            }
            for child in children.values_mut() {
                let _ = child.wait();
            }
        }
    }
}

/// How large the disk with this folder is, in bytes.
pub fn disk(folder: &Path) -> Result<u64> {
    let space = statvfs(folder).with_context(|| format!("Couldn't look at the disk with {}", folder.display()))?;
    Ok(space.blocks() as u64 * space.fragment_size() as u64)
}
