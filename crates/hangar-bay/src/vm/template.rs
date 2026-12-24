//! Makes the disks that bays are copied from. A machine does it itself, as macOS can't write its file system.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use hangar_proto::{Request, Start};

use super::{Machines, disk, machine};
use crate::agent::Agent;
use crate::registry::{Image, Login};
use crate::templates::{LAYERS, download};
use crate::{Connection, Progress, Size, process};

const DISKS: [&str; 2] = [machine::SYSTEM, machine::DATA];

/// What the machine that makes them has. A pod that does so is allowed not much more.
const MEMORY: u64 = 2 << 30;

/// How long the machine may take to be ready.
const TIME_TO_START: Duration = Duration::from_secs(120);

impl Machines {
    /// The folder of the template's disks, which are made if there are none.
    pub fn template(&self, name: &str, progress: Progress) -> Result<PathBuf> {
        self.templates.get(name, DISKS, &|folder, image, scripts, progress| self.make(folder, image, scripts, progress), progress)
    }

    pub fn prepare(&self, name: &str, login: Option<Login>, progress: Progress) -> Result<()> {
        let make = |folder: &Path, image: &mut Image, scripts, progress: Progress| self.make(folder, image, scripts, progress);
        self.templates.prepare(name, login, DISKS, &make, progress)
    }

    fn make(&self, folder: &Path, image: &mut Image, scripts: Vec<String>, progress: Progress) -> Result<()> {
        let request = download(folder, image, scripts, machine::GATEWAY.to_owned(), progress)?;
        for disk in DISKS {
            disk::create(&folder.join(disk))?;
        }
        let disks = [machine::SYSTEM, machine::DATA, LAYERS].map(str::to_owned);
        let size = Size { memory: Some(MEMORY.min(machine::computer()?.0 / 2)), processors: None, disk: None };
        self.start(folder, &Start::Install, &Agent::find(std::env::consts::ARCH)?, size, &disks)?;
        wait_for_connection(folder)?.ask(Request::Install(request), progress)?;
        let start = Instant::now();
        while process::process(folder).is_some() {
            if start.elapsed() > TIME_TO_START {
                bail!("The machine doesn't shut down");
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Writes a template's disks, for [`disk::receive`].
    pub fn send(&self, name: &str, to: &mut dyn Write) -> Result<()> {
        let folder = self.template(name, &mut |_| ())?;
        for disk in DISKS {
            disk::send(&folder.join(disk), to)?;
        }
        Ok(())
    }
}

fn wait_for_connection(folder: &Path) -> Result<Connection> {
    let start = Instant::now();
    loop {
        if let Ok(socket) = process::open(folder)
            && let Some(connection) = process::connection(socket)
        {
            return Ok(connection);
        }
        if process::process(folder).is_none() || start.elapsed() > TIME_TO_START {
            bail!("The machine for it didn't start. {}", process::problem(folder));
        }
        thread::sleep(Duration::from_millis(10));
    }
}
