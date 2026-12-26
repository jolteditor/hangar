//! What administrators of a server do: `hangar admin`.

use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use hangar_types::BayStatus;
use hangar_types::api::{
    ChangeHost, ChangeLimits, ChangePerson, ChangeTeam, Code, Entry, Host, LimitsOf, MoveBay, NewHost, NewPerson, NewTeam, OwnedBay,
    Person, Restore, Search, SetTemplate, Team, Ways, Whom,
};
use serde::Serialize;
use serde_json::Value;

use crate::backups;
use crate::bays::{confirm, plain, print_table, time};
use crate::environments::memory;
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
    /// Manage backups of everyone's bays
    #[command(subcommand)]
    Backup(BackupCommand),
    /// Manage teams, whose people have limits together
    #[command(subcommand)]
    Team(TeamCommand),
    /// Manage what bays may use
    #[command(subcommand)]
    Limit(Limit),
    /// Give images names that people can make bays from
    #[command(subcommand)]
    Template(TemplateCommand),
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
    /// Have someone be in a team, and in no other
    Team {
        name: String,
        /// The team, which shouldn't be one that follows a group. They are in none if it is left out
        team: Option<String>,
    },
    /// Remove someone who has no bays
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum TeamCommand {
    /// Add a team. Who is in it is for `hangar admin user team` to say, or for a group
    Add {
        name: String,
        /// Have those be in it who are in this group at the company's provider of accounts
        #[arg(long)]
        group: Option<String>,
    },
    /// List the teams, and who is in them
    List(Format),
    /// Have those be in a team who are in a group at the company's provider of accounts, once they next sign in or within an hour
    Group {
        name: String,
        /// The group. Who is in the team is for `hangar admin user team` to say if it is left out
        group: Option<String>,
    },
    /// Remove a team. Its people stay
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum Limit {
    /// List the limits, and what is used of them
    List(Format),
    /// Set limits for each person, or for one, or for a team together. `none` takes one away. What there is already stays
    Set {
        /// Only for this person, for whom they count instead of everyone's
        #[arg(long, value_name = "NAME", conflicts_with = "team")]
        user: Option<String>,
        /// For all in this team together
        #[arg(long, value_name = "NAME")]
        team: Option<String>,
        /// How many bays there can be. Those that are stopped count too, here and in the others
        #[arg(long, value_parser = number_or_none)]
        bays: Option<Amount>,
        /// How much memory all bays can have together, as in `16G`
        #[arg(long, value_parser = memory_or_none)]
        memory: Option<Amount>,
        /// How many processors
        #[arg(long, value_parser = number_or_none)]
        cpus: Option<Amount>,
        /// How much disk, as in `200G`
        #[arg(long, value_parser = memory_or_none)]
        disk: Option<Amount>,
        /// After how long a bay is stopped to which nobody is connected and in which nothing works, as in `8h` or `30m`
        #[arg(long, value_parser = time_or_none, value_name = "TIME")]
        unused: Option<Amount>,
    },
}

#[derive(Subcommand)]
pub enum TemplateCommand {
    /// Give an image a name, or give the name another image. Bays made from it before get that when they are rebuilt
    ///
    /// The server uses its logins for registries only for these images. A name of Hangar's own, such as `ubuntu`, is replaced by this.
    Set {
        name: String,
        /// The image, as for Docker, or a template of Hangar's own
        image: String,
    },
    /// Take the name away. Bays that were made from it stay
    Remove { name: String },
}

/// A limit, or that there is none.
#[derive(Clone, Copy)]
pub struct Amount(Option<u64>);

fn number_or_none(text: &str) -> Result<Amount, String> {
    if text == "none" {
        return Ok(Amount(None));
    }
    text.parse().map(|amount| Amount(Some(amount))).map_err(|_| "write a number, or none".into())
}

fn memory_or_none(text: &str) -> Result<Amount, String> {
    if text == "none" { Ok(Amount(None)) } else { memory(text).map(|bytes| Amount(Some(bytes))) }
}

fn time_or_none(text: &str) -> Result<Amount, String> {
    if text == "none" {
        return Ok(Amount(None));
    }
    let (number, unit) = text.split_at(text.len().saturating_sub(1));
    let seconds = match unit {
        "m" => 60,
        "h" => 60 * 60,
        "d" => 24 * 60 * 60,
        _ => return Err("write it as in 8h or 30m, or none".into()),
    };
    let number: u64 = number.parse().map_err(|_| "write it as in 8h or 30m, or none")?;
    Ok(Amount(Some(number.checked_mul(seconds).filter(|seconds| *seconds > 0).ok_or("that is no time")?)))
}

#[derive(Subcommand)]
pub enum HostCommand {
    /// Add a machine, and get the command to run on it. Also for one that was set up anew
    Add { name: String },
    /// List the machines
    List(Format),
    /// Give a machine no new bays, as before it is updated or taken away. Those that it has stay
    Close {
        name: String,
        /// Move its bays to other machines, one after another. Each is stopped while it is copied
        #[arg(long)]
        move_bays: bool,
    },
    /// Give a machine new bays again
    Open { name: String },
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
    /// Move someone's bay to another machine. It is stopped while it is copied, and starts there if it ran
    Move {
        /// As in `ana/work`
        #[arg(value_parser = owned)]
        bay: (String, String),
        /// The machine. The one with the most room if left out
        host: Option<String>,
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

#[derive(Subcommand)]
pub enum BackupCommand {
    /// List the backups of everyone's bays, the newest last
    List(Format),
    /// Make a new bay from a backup, for whom that belongs to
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
        Command::Team(command) => teams(command, &remote)?,
        Command::Limit(command) => limits(command, &remote)?,
        Command::Template(TemplateCommand::Set { name, image }) => {
            remote.ask("PUT", &format!("/templates/{name}"), &SetTemplate { image })?
        }
        Command::Template(TemplateCommand::Remove { name }) => remote.ask("DELETE", &format!("/templates/{name}"), &())?,
        Command::Backup(command) => backups(command, &remote)?,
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
            tell_code(remote, &name, &code)?;
        }
        User::Code { name } => {
            let code: Code = remote.ask("POST", &format!("/people/{name}/code"), &())?;
            tell_code(remote, &name, &code)?;
        }
        User::List(format) => {
            let people: Vec<Person> = remote.ask("GET", "/people", &())?;
            write(&format, &people, ["NAME", "ROLE", "TEAM", "STATUS"], |person| {
                let status = match (person.is_enabled, person.has_password || person.has_provider) {
                    (false, _) => "disabled",
                    (true, false) => "never signed in",
                    (true, true) => "enabled",
                };
                let role = if person.is_admin { "administrator" } else { "user" };
                [person.name.clone(), role.into(), person.team.clone().unwrap_or_else(|| "-".into()), status.into()]
            })?;
        }
        User::Disable { name } => change(&name, ChangePerson { is_enabled: Some(false), ..Default::default() })?,
        User::Enable { name } => change(&name, ChangePerson { is_enabled: Some(true), ..Default::default() })?,
        User::Promote { name } => change(&name, ChangePerson { is_admin: Some(true), ..Default::default() })?,
        User::Demote { name } => change(&name, ChangePerson { is_admin: Some(false), ..Default::default() })?,
        User::Team { name, team } => change(&name, ChangePerson { team: Some(team), ..Default::default() })?,
        User::Remove { name } => remote.ask("DELETE", &format!("/people/{name}"), &())?,
    }
    Ok(())
}

fn tell_code(remote: &Remote, name: &str, code: &Code) -> Result<()> {
    let Ways { provider, has_passwords } = remote.server.get("/sign-in")?;
    let link = if has_passwords { "" } else { " --link" };
    let what = if has_passwords { "choose a password" } else { "sign in" };
    println!("{name} can {what} with this, once, within three days:\n");
    println!("    hangar login {} --code {}{link}\n", remote.server.address(), code.code);
    if let Some(provider) = provider.filter(|_| has_passwords) {
        println!("With --link added, it is for signing in with {provider} instead.\n");
    }
    Ok(())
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
                    match (host.is_connected, host.is_open) {
                        (true, true) => "connected",
                        (true, false) => "closed",
                        (false, _) => "disconnected",
                    }
                    .into(),
                    host.bays.to_string(),
                    host.memory.map_or_else(|| "-".into(), |memory| format!("{}G", memory >> 30)),
                    host.processors.map_or_else(|| "-".into(), |processors| processors.to_string()),
                ]
            })?;
        }
        HostCommand::Close { name, move_bays } => {
            remote.ask::<()>("PATCH", &format!("/hosts/{name}"), &ChangeHost { is_open: false })?;
            if move_bays {
                move_all(&name, remote)?;
            }
        }
        HostCommand::Open { name } => remote.ask("PATCH", &format!("/hosts/{name}"), &ChangeHost { is_open: true })?,
        HostCommand::Remove { name } => remote.ask("DELETE", &format!("/hosts/{name}"), &())?,
    }
    Ok(())
}

/// Moves all bays away from a host. When one can't be moved, the others still are.
fn move_all(host: &str, remote: &Remote) -> Result<()> {
    let bays: Vec<OwnedBay> = remote.ask("GET", "/all-bays", &())?;
    let mut left = 0;
    for OwnedBay { owner, bay, .. } in bays.into_iter().filter(|owned| owned.host == host) {
        eprintln!("{owner}/{}:", bay.name);
        if let Err(error) = remote.follow(&format!("/all-bays/{owner}/{}/move", bay.name), &MoveBay::default()) {
            eprintln!("{}", plain(&format!("{error:#}")));
            left += 1;
        }
    }
    if left > 0 {
        bail!("{left} bays are still on the host {host}");
    }
    Ok(())
}

fn bays(command: Bay, remote: &Remote) -> Result<()> {
    match command {
        Bay::List(format) => {
            let bays: Vec<OwnedBay> = remote.ask("GET", "/all-bays", &())?;
            write(&format, &bays, ["NAME", "STATUS", "HOST", "MEMORY", "BACKUP", "FROM"], |owned| {
                let status = match owned.bay.status {
                    BayStatus::Running => "running",
                    BayStatus::Stopped => "stopped",
                    BayStatus::Unavailable => "unavailable",
                    BayStatus::Suspended => "suspended",
                };
                let memory = owned.bay.size.map_or_else(|| "-".into(), |size| format!("{}M", size.memory >> 20));
                let name = format!("{}/{}", owned.owner, owned.bay.name);
                [name, status.into(), owned.host.clone(), memory, owned.backup.map_or_else(|| "-".into(), time), owned.bay.template.clone()]
            })?;
        }
        Bay::Stop { bay: (owner, name) } => remote.follow(&format!("/all-bays/{owner}/{name}/stop"), &())?,
        Bay::Move { bay: (owner, name), host } => remote.follow(&format!("/all-bays/{owner}/{name}/move"), &MoveBay { host })?,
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

fn backups(command: BackupCommand, remote: &Remote) -> Result<()> {
    match command {
        BackupCommand::List(format) => {
            backups::list(remote, "/all-backups", format.json, |backup| format!("{}/{}", backup.owner, backup.bay))
        }
        BackupCommand::Restore { id, name } => remote.follow(&format!("/all-backups/{id}/restore"), &Restore { name }),
        BackupCommand::Remove { id, yes } => backups::remove(remote, "/all-backups", &id, yes),
    }
}

fn teams(command: TeamCommand, remote: &Remote) -> Result<()> {
    match command {
        TeamCommand::Add { name, group } => remote.ask("POST", "/teams", &NewTeam { name, group })?,
        TeamCommand::Group { name, group } => remote.ask("PATCH", &format!("/teams/{name}"), &ChangeTeam { group })?,
        TeamCommand::List(format) => {
            let teams: Vec<Team> = remote.ask("GET", "/teams", &())?;
            write(&format, &teams, ["NAME", "GROUP", "PEOPLE"], |team| {
                [team.name.clone(), team.group.clone().unwrap_or_else(|| "-".into()), team.people.join(", ")]
            })?;
        }
        TeamCommand::Remove { name } => remote.ask("DELETE", &format!("/teams/{name}"), &())?,
    }
    Ok(())
}

fn limits(command: Limit, remote: &Remote) -> Result<()> {
    match command {
        Limit::Set { user, team, bays, memory, cpus, disk, unused } => {
            let whom = team.map(Whom::Team).or(user.map(Whom::Person)).unwrap_or(Whom::Everyone);
            let [bays, memory, processors, disk, unused] =
                [bays, memory, cpus, disk, unused].map(|amount| amount.map(|Amount(amount)| amount));
            if [bays, memory, processors, disk, unused].iter().all(Option::is_none) {
                bail!("Say which limit, as with --bays 3");
            }
            remote.ask("PATCH", "/limits", &ChangeLimits { whom, bays, memory, processors, disk, unused })
        }
        Limit::List(format) => {
            let all: Vec<LimitsOf> = remote.ask("GET", "/limits", &())?;
            write(&format, &all, ["FOR", "BAYS", "MEMORY", "CPUS", "DISK", "STOPPED UNUSED"], |of| {
                let whom = match &of.whom {
                    Whom::Everyone => "each person".to_owned(),
                    Whom::Team(name) => format!("the team {name}"),
                    Whom::Person(name) => name.clone(),
                };
                let used = of.used.unwrap_or_default();
                let amount = |used: Option<u64>, limit: Option<u64>, shift: u32, unit: &str| {
                    let show = |amount: u64| format!("{}{unit}", amount >> shift);
                    match (used.map(show), limit.map(show)) {
                        (Some(used), Some(limit)) => format!("{used} of {limit}"),
                        (None, Some(limit)) => limit,
                        (Some(used), None) => used,
                        (None, None) => "-".into(),
                    }
                };
                [
                    whom,
                    amount(used.bays, of.limits.bays, 0, ""),
                    amount(used.memory, of.limits.memory, 30, "G"),
                    amount(used.processors, of.limits.processors, 0, ""),
                    amount(used.disk, of.limits.disk, 30, "G"),
                    of.limits.unused.map_or_else(|| "-".into(), |seconds| format!("after {}h{:02}m", seconds / 3600, seconds / 60 % 60)),
                ]
            })
        }
    }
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
