//! Backups of bays on a server: `hangar backup`, and for administrators `hangar admin backup`.

use anyhow::{Result, bail};
use clap::Subcommand;
use hangar_types::api::{Backup, Restore};

use crate::bays::{confirm, print_table, time};
use crate::location::{Location, Remote};

#[derive(Subcommand)]
pub enum Command {
    /// List the backups of your bays, the newest last
    List {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Make a backup of a bay now. The server also makes them by itself
    Create {
        /// The bay. It can be left out if there is only one
        bay: Option<String>,
    },
    /// Make a new bay from a backup
    Restore {
        /// The backup's ID, from the list
        id: String,
        /// What to call the new bay. Otherwise it has the name of the one that the backup is of
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
    },
    /// Delete a backup
    Remove {
        id: String,
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(command: Command, location: &Location) -> Result<()> {
    let Location::Server(remote) = location else {
        bail!("Only servers keep backups. Choose one with --server, or: hangar use NAME");
    };
    match command {
        Command::List { json } => list(remote, "/backups", json, |backup| backup.bay.clone()),
        Command::Create { bay } => remote.follow(&format!("/bays/{}/backup", location.find(bay.as_deref())?), &()),
        Command::Restore { id, name } => remote.follow(&format!("/backups/{id}/restore"), &Restore { name }),
        Command::Remove { id, yes } => remove(remote, "/backups", &id, yes),
    }
}

pub fn list(remote: &Remote, path: &str, json: bool, name: impl Fn(&Backup) -> String) -> Result<()> {
    let backups: Vec<Backup> = remote.ask("GET", path, &())?;
    if json {
        println!("{}", serde_json::to_string(&backups)?);
        return Ok(());
    }
    let row = |backup: &Backup| {
        let size = backup.size.map_or_else(|| "-".into(), |size| format!("{}M", size.div_ceil(1 << 20)));
        [backup.id.clone(), name(backup), time(backup.created), size, backup.template.clone()]
    };
    print_table(["ID", "BAY", "TIME", "SIZE", "FROM"], backups.iter().map(row).collect());
    Ok(())
}

pub fn remove(remote: &Remote, path: &str, id: &str, yes: bool) -> Result<()> {
    if !yes {
        confirm(&format!("the backup {id} on the server {}", remote.name), id)?;
    }
    remote.ask("DELETE", &format!("{path}/{id}"), &())
}
