//! What administrators of a server do: `hangar admin`.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use hangar_types::BayStatus;
use hangar_types::api::{ChangePerson, Code, Entry, Host, NewHost, NewPerson, OwnedBay, Person, Search};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::Value;

use crate::bays::{confirm, print_table};
use crate::location::Remote;
use crate::servers;

#[derive(Subcommand)]
pub enum Command {
    /// Manage the people who can sign in
    #[command(subcommand)]
    User(User),
    /// Manage the machines that bays run on
    #[command(subcommand)]
    Host(HostCommand),
    /// Manage everyone's bays
    #[command(subcommand)]
    Bay(Bay),
    /// List what people did, the newest last
    Record {
        /// Only what this person did
        #[arg(long, value_name = "NAME")]
        by: Option<String>,
        /// Only what was done to a person or host with this name, or a bay as in `ana/work`
        #[arg(long, value_name = "NAME")]
        about: Option<String>,
        /// Only this, such as `bay.connect`
        #[arg(long)]
        action: Option<String>,
        /// The most to list, up to 1000
        #[arg(long, default_value = "50")]
        limit: u32,
        /// Only what was done before the entry with this ID, which JSON has
        #[arg(long, value_name = "ID")]
        before: Option<u64>,
        #[command(flatten)]
        format: Format,
    },
}

#[derive(Subcommand)]
pub enum User {
    /// Add someone, and get a code to pass on, with which they choose a password
    Add {
        name: String,
        /// Let them manage the server
        #[arg(long)]
        admin: bool,
    },
    /// List everyone
    List(Format),
    /// Get a code with which someone can choose a new password, as when they forgot theirs
    Code { name: String },
    /// End someone's sessions, and don't let them sign in. Their bays stay
    Disable { name: String },
    /// Let someone sign in again
    Enable { name: String },
    /// Let someone manage the server
    Promote { name: String },
    /// Don't let someone manage the server any more
    Demote { name: String },
    /// Remove someone who has no bays
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum HostCommand {
    /// Add a machine, and get the command to run on it. Also for one that was set up anew
    Add { name: String },
    /// List the machines
    List(Format),
    /// Remove a machine that has no bays
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum Bay {
    /// List everyone's bays
    List(Format),
    /// Stop someone's bay and all that runs in it
    Stop {
        /// As in `ana/work`
        #[arg(value_parser = owned)]
        bay: (String, String),
    },
    /// Delete someone's bay and all files in it, its home included
    Remove {
        /// As in `ana/work`
        #[arg(value_parser = owned)]
        bay: (String, String),
        /// Don't ask
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Args)]
pub struct Format {
    /// Write JSON, for programs
    #[arg(long)]
    json: bool,
}

fn owned(text: &str) -> Result<(String, String), String> {
    let (owner, name) = text.split_once('/').ok_or("write it as in ana/work")?;
    Ok((owner.to_owned(), name.to_owned()))
}

pub fn run(command: Command, server: Option<&str>) -> Result<ExitCode> {
    let remote = servers::remote(server)?;
    match command {
        Command::User(command) => users(command, &remote)?,
        Command::Host(command) => hosts(command, &remote)?,
        Command::Bay(command) => bays(command, &remote)?,
        Command::Record { by, about, action, limit, before, format } => {
            record(&Search { who: by, about, action, before, limit: Some(limit) }, &format, &remote)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn users(command: User, remote: &Remote) -> Result<()> {
    let change = |name: &str, change: ChangePerson| remote.ask::<()>("PATCH", &format!("/people/{name}"), &change);
    match command {
        User::Add { name, admin } => {
            let code: Code = remote.ask("POST", "/people", &NewPerson { name: name.clone(), is_admin: admin })?;
            tell_code(remote, &name, &code);
        }
        User::Code { name } => {
            let code: Code = remote.ask("POST", &format!("/people/{name}/code"), &())?;
            tell_code(remote, &name, &code);
        }
        User::List(format) => {
            let people: Vec<Person> = remote.ask("GET", "/people", &())?;
            write(&format, &people, ["NAME", "ROLE", "STATUS"], |person| {
                let status = match (person.is_enabled, person.has_password) {
                    (false, _) => "disabled",
                    (true, false) => "no password yet",
                    (true, true) => "enabled",
                };
                [person.name.clone(), if person.is_admin { "administrator" } else { "user" }.into(), status.into()]
            })?;
        }
        User::Disable { name } => change(&name, ChangePerson { is_enabled: Some(false), is_admin: None })?,
        User::Enable { name } => change(&name, ChangePerson { is_enabled: Some(true), is_admin: None })?,
        User::Promote { name } => change(&name, ChangePerson { is_admin: Some(true), is_enabled: None })?,
        User::Demote { name } => change(&name, ChangePerson { is_admin: Some(false), is_enabled: None })?,
        User::Remove { name } => remote.ask("DELETE", &format!("/people/{name}"), &())?,
    }
    Ok(())
}

fn tell_code(remote: &Remote, name: &str, code: &Code) {
    println!("{name} can choose a password with this, once, within three days:\n");
    println!("    hangar login {} --code {}\n", remote.server.address(), code.code);
}

fn hosts(command: HostCommand, remote: &Remote) -> Result<()> {
    match command {
        HostCommand::Add { name } => {
            let code: Code = remote.ask("POST", "/hosts", &NewHost { name: name.clone() })?;
            println!("The machine becomes the host {name} with this, once, within a day:\n");
            println!("    hangar-host join {} {}\n", remote.server.address(), code.code);
        }
        HostCommand::List(format) => {
            let hosts: Vec<Host> = remote.ask("GET", "/hosts", &())?;
            write(&format, &hosts, ["NAME", "STATUS", "BAYS", "MEMORY", "CPUS"], |host| {
                [
                    host.name.clone(),
                    if host.is_connected { "connected" } else { "disconnected" }.into(),
                    host.bays.to_string(),
                    host.memory.map_or_else(|| "-".into(), |memory| format!("{}G", memory >> 30)),
                    host.processors.map_or_else(|| "-".into(), |processors| processors.to_string()),
                ]
            })?;
        }
        HostCommand::Remove { name } => remote.ask("DELETE", &format!("/hosts/{name}"), &())?,
    }
    Ok(())
}

fn bays(command: Bay, remote: &Remote) -> Result<()> {
    match command {
        Bay::List(format) => {
            let bays: Vec<OwnedBay> = remote.ask("GET", "/all-bays", &())?;
            write(&format, &bays, ["NAME", "STATUS", "HOST", "MEMORY", "FROM"], |owned| {
                let status = match owned.bay.status {
                    BayStatus::Running => "running",
                    BayStatus::Stopped => "stopped",
                    BayStatus::Unavailable => "unavailable",
                };
                let memory = owned.bay.size.map_or_else(|| "-".into(), |size| format!("{}M", size.memory >> 20));
                [format!("{}/{}", owned.owner, owned.bay.name), status.into(), owned.host.clone(), memory, owned.bay.template.clone()]
            })?;
        }
        Bay::Stop { bay: (owner, name) } => remote.follow(&format!("/all-bays/{owner}/{name}/stop"), &())?,
        Bay::Remove { bay: (owner, name), yes } => {
            if !yes {
                let bay = format!("{owner}/{name}");
                confirm(&format!("the bay {bay} and all files in it, its home included, on the server {}", remote.name), &bay)?;
            }
            remote.ask::<()>("DELETE", &format!("/all-bays/{owner}/{name}"), &()).with_context(|| "The bay wasn't deleted")?;
        }
    }
    Ok(())
}

fn record(search: &Search, format: &Format, remote: &Remote) -> Result<()> {
    let Value::Object(fields) = serde_json::to_value(search)? else { unreachable!("It is a structure") };
    let given = fields.iter().filter(|(_, value)| !value.is_null());
    let query: Vec<_> = given.map(|(name, value)| format!("{name}={}", encode(value.as_str().unwrap_or(&value.to_string())))).collect();
    let mut entries: Vec<Entry> = remote.ask("GET", &format!("/record?{}", query.join("&")), &())?;
    entries.reverse();
    write(format, &entries, ["TIME", "BY", "FROM", "ACTION", "ABOUT", "DETAILS"], |entry| {
        let text = |text: &Option<String>| text.clone().unwrap_or_else(|| "-".into());
        let details = entry.details.clone().unwrap_or_default();
        [time(entry.time), text(&entry.who), text(&entry.address), entry.action.clone(), text(&entry.about), details]
    })
}

/// As the person's own clock shows it.
fn time(seconds: u64) -> String {
    let time = Timestamp::from_second(seconds as i64).unwrap_or_default().to_zoned(TimeZone::system());
    time.strftime("%Y-%m-%d %H:%M:%S").to_string()
}

/// For a part of an address.
fn encode(text: &str) -> String {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte);
    text.bytes().map(|byte| if is_plain(byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") }).collect()
}

fn write<T: Serialize, const N: usize>(format: &Format, all: &[T], head: [&str; N], row: impl Fn(&T) -> [String; N]) -> Result<()> {
    if format.json {
        println!("{}", serde_json::to_string(all)?);
    } else {
        print_table(head, all.iter().map(row).collect());
    }
    Ok(())
}
