//! Copies of a machine's disks as they were at one moment.
//!
//! Each snapshot is a folder in the bay's own, with the two disks and [`ABOUT`], without which it isn't whole. Where the file system can,
//! the bay and its snapshots share what the bay hasn't changed since.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use hangar_proto::EnvironmentInfo;
use serde::{Deserialize, Serialize};

use super::{Machines, disk, machine, system};
use crate::{Settings, process};

const FOLDER: &str = "snapshots";

/// A [`Taken`].
const ABOUT: &str = "snapshot.json";

/// The data that is about to take the place of the bay's.
const NEW_DATA: &str = "data.new";

/// What is kept of a snapshot besides the disks.
#[derive(Deserialize, Serialize)]
pub struct Taken {
    /// When, in milliseconds since 1970, as several may be made in a second.
    pub created: u128,
    /// What the system was made from.
    pub template: String,
    pub environments: Vec<EnvironmentInfo>,
}

/// A folder that holds a system and the data that goes with it.
struct Disks {
    system: PathBuf,
    data: PathBuf,
}

impl Disks {
    fn of_snapshot(folder: &Path) -> Self {
        Self { system: folder.join(machine::SYSTEM), data: folder.join(machine::DATA) }
    }
}

impl Machines {
    fn snapshots(&self, settings: &Settings) -> PathBuf {
        self.folder(settings).join(FOLDER)
    }

    fn disks(&self, settings: &Settings) -> Disks {
        let folder = self.folder(settings);
        Disks { system: folder.join(system(settings)), data: folder.join(machine::DATA) }
    }

    /// The bay's snapshots with their names, the oldest first.
    pub fn taken(&self, settings: &Settings) -> Result<Vec<(String, Taken)>> {
        let folders = match fs::read_dir(self.snapshots(settings)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(vec![]),
            folders => folders?,
        };
        let mut found = vec![];
        for folder in folders {
            let folder = folder?;
            match fs::read(folder.path().join(ABOUT)) {
                // It is being made or deleted.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                about => found.push((folder.file_name().to_string_lossy().into_owned(), serde_json::from_slice::<Taken>(&about?)?)),
            }
        }
        found.sort_by_key(|(_, taken)| taken.created);
        Ok(found)
    }

    /// How much deleting the snapshot would free, if the file system can tell.
    pub fn snapshot_size(&self, settings: &Settings, name: &str) -> Option<u64> {
        let Disks { system, data } = Disks::of_snapshot(&self.snapshots(settings).join(name));
        Some(disk::own_size(&system).ok()? + disk::own_size(&data).ok()?)
    }

    pub fn take(&self, settings: &Settings, name: &str, taken: &Taken) -> Result<()> {
        let folder = self.snapshots(settings).join(name);
        // One may be left that isn't whole.
        process::delete(&folder)?;
        fs::create_dir_all(&folder).context("Couldn't make a folder for the snapshot")?;
        let make = || {
            self.copy_disks(settings, &self.disks(settings), &Disks::of_snapshot(&folder))?;
            let new = folder.join("new");
            fs::write(&new, serde_json::to_vec(taken)?)?;
            Ok(fs::rename(new, folder.join(ABOUT))?)
        };
        make().inspect_err(|_| drop(process::delete(&folder)))
    }

    pub fn remove_snapshot(&self, settings: &Settings, name: &str) -> Result<()> {
        let folder = self.snapshots(settings).join(name);
        fs::remove_file(folder.join(ABOUT))?;
        process::delete(&folder).context("Couldn't delete the snapshot's files")
    }

    /// Puts a snapshot's system beside the one that the bay has, as that of these settings, and its data beside the bay's.
    pub fn prepare_return(&self, new: &Settings, snapshot: &str) -> Result<()> {
        let to = Disks { data: self.folder(new).join(NEW_DATA), ..self.disks(new) };
        let from = Disks::of_snapshot(&self.snapshots(new).join(snapshot));
        // The bay's own disks are left alone, so it can go on running.
        copy(&from.system, &to.system).and_then(|()| copy(&from.data, &to.data)).inspect_err(|_| self.give_up_return(new))
    }

    /// Gives the bay, which doesn't run, the data of the snapshot.
    pub fn return_data(&self, settings: &Settings) -> Result<()> {
        let folder = self.folder(settings);
        fs::rename(folder.join(NEW_DATA), folder.join(machine::DATA)).context("Couldn't replace the bay's data")
    }

    pub fn give_up_return(&self, new: &Settings) {
        let _ = fs::remove_file(self.disks(new).system);
        let _ = fs::remove_file(self.folder(new).join(NEW_DATA));
    }

    /// Makes a bay's files of another's as they are now, or of one of its snapshots.
    pub fn copy_to(&self, settings: &Settings, snapshot: Option<&str>, new: &Settings) -> Result<()> {
        let folder = self.folder(new);
        if folder.exists() {
            bail!("There is already a folder {}, which may be of an earlier bay. Delete it if you don't need its files", folder.display());
        }
        fs::create_dir(&folder).with_context(|| format!("Couldn't make the folder {}", folder.display()))?;
        let to = self.disks(new);
        let copied = match snapshot {
            Some(name) => {
                let from = Disks::of_snapshot(&self.snapshots(settings).join(name));
                copy(&from.system, &to.system).and_then(|()| copy(&from.data, &to.data))
            }
            None => self.copy_disks(settings, &self.disks(settings), &to),
        };
        copied.inspect_err(|_| drop(process::delete(&folder)))
    }

    /// Copies disks that the bay may be using.
    fn copy_disks(&self, settings: &Settings, from: &Disks, to: &Disks) -> Result<()> {
        let is_running = process::process(&self.folder(settings)).is_some();
        for (from, to) in [(&from.system, &to.system), (&from.data, &to.data)] {
            if !is_running {
                copy(from, to)?;
            } else if disk::clone(from, to).is_err() {
                bail!(crate::cant_copy_running(&settings.name));
            }
        }
        Ok(())
    }
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    disk::copy(from, to).with_context(|| format!("Couldn't copy {}", from.display()))
}
