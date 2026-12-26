//! Snapshots of bays, and bays that are copies of others. Only VMs have them.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use hangar_types::Snapshot;

use crate::vm::Taken;
use crate::{Bays, Progress, Settings, Status, Type, check_name, check_name_of, new_id, now};

impl Bays {
    /// The snapshots of the bay, or of all bays. Each bay's are together, the oldest first.
    pub fn snapshots(&self, name: Option<&str>) -> Result<Vec<Snapshot>> {
        let bays = match name {
            Some(name) => vec![self.settings(name)?],
            None => self.all()?,
        };
        let mut found = vec![];
        for settings in bays.iter().filter(|settings| settings.bay_type == Type::Vm) {
            for (name, taken) in self.machines.taken(settings)? {
                let size = self.machines.snapshot_size(settings, &name);
                let created = (taken.created / 1000) as u64;
                found.push(Snapshot { bay: settings.name.clone(), name, created, template: taken.template, size });
            }
        }
        Ok(found)
    }

    /// Makes a snapshot, whose name is told: the next number if none is given. A bay that runs goes on, if the file system can copy files at
    /// once.
    pub fn take_snapshot(&self, name: &str, snapshot: Option<&str>) -> Result<String> {
        if let Some(snapshot) = snapshot {
            check_name_of("snapshot", snapshot)?;
        }
        self.vm(name)?;
        let _turn = self.turn(name)?;
        let settings = self.vm(name)?;
        let others = self.machines.taken(&settings)?;
        let number = || others.iter().filter_map(|(name, _)| name.parse::<u64>().ok()).max().unwrap_or(0) + 1;
        let snapshot = snapshot.map_or_else(|| number().to_string(), str::to_owned);
        if others.iter().any(|(other, _)| *other == snapshot) {
            bail!("The bay {name} already has a snapshot named {snapshot}");
        }
        let taken = self.now_in(&settings)?;
        self.machines.take(&settings, &snapshot, &taken)?;
        Ok(snapshot)
    }

    /// What a copy of the bay's disks that is made next has. What was written before is on them.
    fn now_in(&self, settings: &Settings) -> Result<Taken> {
        // If it runs, it knows best. If it doesn't answer, there is what it last said.
        let _ = self.environments_now(&settings.name, Status::Running);
        // An agent that doesn't know of this leaves out what was written in the last seconds.
        let _ = self.sync(&settings.name);
        let created = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        Ok(Taken { created, template: settings.template.clone(), environments: self.remembered(settings)? })
    }

    pub fn remove_snapshot(&self, name: &str, snapshot: &str) -> Result<()> {
        self.vm(name)?;
        let _turn = self.turn(name)?;
        let settings = self.vm(name)?;
        self.find_snapshot(&settings, snapshot)?;
        self.machines.remove_snapshot(&settings, snapshot)
    }

    /// Has the bay's files be again as they were, and starts it again if it runs. Its size and shared folders stay as they are now.
    pub fn restore(&self, name: &str, snapshot: &str, progress: Progress) -> Result<()> {
        self.vm(name)?;
        let _turn = self.turn(name)?;
        let old = self.vm(name)?;
        let taken = self.find_snapshot(&old, snapshot)?;
        let new = Settings { system: new_id(), template: taken.template, ..old.clone() };
        progress("Copying the snapshot");
        self.machines.prepare_return(&new, snapshot)?;
        let was_running = self.runner(old.bay_type).process(&old).is_some();
        let replace = || {
            // What goes with the files that it has now is of no more use.
            self.runner(old.bay_type).forget(&old)?;
            self.stop_now(&old)?;
            self.machines.return_data(&new)?;
            self.remember(name, &taken.environments)?;
            self.keep(&new)
        };
        replace().inspect_err(|_| self.machines.give_up_return(&new))?;
        self.remove_system(&old)?;
        if was_running { self.start_whole(&new, progress) } else { Ok(()) }
    }

    /// Makes another bay that is like this one now, or as it was in a snapshot. It isn't started.
    pub fn copy(&self, name: &str, snapshot: Option<&str>, new_name: &str, progress: Progress) -> Result<()> {
        check_name(new_name)?;
        self.vm(name)?;
        let _new_turn = self.turn(new_name)?;
        if self.path(new_name).exists() {
            bail!("There is already a bay named {new_name}");
        }
        let _turn = self.turn(name)?;
        let settings = self.vm(name)?;
        let taken = match snapshot {
            Some(snapshot) => self.find_snapshot(&settings, snapshot)?,
            None => self.now_in(&settings)?,
        };
        let new = Settings {
            name: new_name.to_owned(),
            id: new_id(),
            system: new_id(),
            template: taken.template,
            created: now()?,
            ..settings.clone()
        };
        progress(&format!("Copying the bay {name}"));
        self.machines.copy_to(&settings, snapshot, &new)?;
        self.remember(new_name, &taken.environments)?;
        self.keep(&new)
    }

    fn find_snapshot(&self, settings: &Settings, snapshot: &str) -> Result<Taken> {
        let found = self.machines.taken(settings)?.into_iter().find(|(name, _)| name == snapshot);
        found.map(|(_, taken)| taken).with_context(|| format!("The bay {} has no snapshot named {snapshot}", settings.name))
    }

    /// The settings of a bay that is a VM.
    fn vm(&self, name: &str) -> Result<Settings> {
        let settings = self.settings(name)?;
        if settings.bay_type != Type::Vm {
            bail!("The bay {name} is a container. Only a VM can be copied");
        }
        Ok(settings)
    }
}
