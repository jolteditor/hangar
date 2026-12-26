//! The commands for snapshots of bays on this computer: `hangar snapshot`.

use anyhow::{Result, bail};
use clap::Subcommand;
use hangar_types::Snapshot;

use crate::bays::{confirm, print_table, progress, time};
use crate::location::Location;

#[derive(Subcommand)]
pub enum Command {
    /// Keep a VM's files as they are now, its home included. What runs in it goes on
    ///
    /// Where the file system can copy files at once (APFS, Btrfs, XFS), this takes no time, and only the space of what the bay changes
    /// afterwards. On others, the bay has to be stopped, and all its files are copied.
    Create {
        bay: String,
        /// What to call it. Otherwise it gets a number, which is written to the output
        name: Option<String>,
    },
    /// List the snapshots, the oldest first
    List {
        /// The bay, or all bays if left out
        bay: Option<String>,
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Have a bay's files be again as they were in a snapshot
    Restore {
        bay: String,
        snapshot: String,
        /// Make a new bay with this name of the snapshot instead, and leave the other as it is
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
    /// Delete a snapshot. The bay stays as it is
    Remove {
        bay: String,
        snapshot: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(command: Command, location: &Location) -> Result<()> {
    let Location::Here(bays) = location else {
        bail!("Only bays on this computer have snapshots. For those on a server there are backups: hangar backup");
    };
    let find = |bay: &str, snapshot: &str| -> Result<Snapshot> {
        match bays.snapshots(Some(bay))?.into_iter().find(|found| found.name == snapshot) {
            Some(found) => Ok(found),
            None => bail!("The bay {bay} has no snapshot named {snapshot}"),
        }
    };
    match command {
        Command::Create { bay, name } => {
            let made = bays.take_snapshot(&bay, name.as_deref())?;
            if name.is_none() {
                println!("{made}");
            }
        }
        Command::List { bay, json } => list(&bays.snapshots(bay.as_deref())?, json)?,
        Command::Restore { bay, snapshot, name: Some(name), .. } => bays.copy(&bay, Some(&snapshot), &name, &mut progress)?,
        Command::Restore { bay, snapshot, name: None, yes } => {
            let made = time(find(&bay, &snapshot)?.created);
            if !yes {
                confirm(&format!("all that was changed in the bay since {made}, in its home too, and ends what runs in it"), &bay)?;
            }
            bays.restore(&bay, &snapshot, &mut progress)?;
        }
        Command::Remove { bay, snapshot, yes } => {
            let made = time(find(&bay, &snapshot)?.created);
            if !yes {
                confirm(&format!("the snapshot {snapshot} of the bay {bay}, which was made on {made}"), &snapshot)?;
            }
            bays.remove_snapshot(&bay, &snapshot)?;
        }
    }
    Ok(())
}

fn list(snapshots: &[Snapshot], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(snapshots)?);
        return Ok(());
    }
    let row = |snapshot: &Snapshot| {
        let size = snapshot.size.map_or_else(|| "-".into(), |size| format!("{}M", size.div_ceil(1 << 20)));
        [snapshot.bay.clone(), snapshot.name.clone(), time(snapshot.created), size, snapshot.template.clone()]
    };
    print_table(["BAY", "NAME", "TIME", "SIZE", "FROM"], snapshots.iter().map(row).collect());
    Ok(())
}
