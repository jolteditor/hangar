//! The `hangar` command.

mod admin;
mod backups;
mod bays;
mod browser;
mod copy;
mod environments;
mod location;
mod servers;
mod session;
mod snapshots;
mod stats;
mod templates;

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// Isolated environments for coding agents
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    /// What the command is about: `local` for this computer, or a server that you signed in to
    #[arg(long, global = true, env = "HANGAR_SERVER", value_name = "SERVER")]
    server: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage bays, the Linux systems that hold environments
    #[command(subcommand)]
    Bay(bays::Command),
    /// See what bays can be made from
    #[command(subcommand)]
    Template(templates::Command),
    /// Manage snapshots of bays, which they can go back to
    #[command(subcommand)]
    Snapshot(snapshots::Command),
    /// Manage backups of bays that are on a server
    #[command(subcommand)]
    Backup(backups::Command),
    #[command(flatten)]
    Environments(environments::Command),
    /// Copy files into an environment, out of one, or from one to another
    Cp(copy::Options),
    /// Show what bays and environments use
    Stats(stats::Options),
    /// Sign in to a server, for bays that are on its machines
    Login(servers::Login),
    /// End your session on a server
    Logout {
        /// The server, or the one in use if left out
        name: Option<String>,
        /// Also end those on other computers
        #[arg(long)]
        everywhere: bool,
    },
    /// Choose what commands are about: `local` for this computer, or a server
    Use { name: String },
    /// List this computer and the servers that you are signed in to
    Servers {
        /// Write JSON, for programs
        #[arg(long)]
        json: bool,
    },
    /// Change your password on a server
    Password,
    /// Manage a server
    #[command(subcommand)]
    Admin(admin::Command),
}

/// What Hangar itself exits with when it fails, so that it differs from what most programs exit with.
const FAILED: u8 = 125;

fn run(command: Command, server: Option<&str>) -> Result<ExitCode> {
    match command {
        Command::Bay(command) => return bays::run(command, &servers::location(server)?),
        Command::Environments(command) => return environments::run(command, &servers::location(server)?),
        Command::Cp(options) => return copy::run(options, &servers::location(server)?),
        Command::Template(command) => templates::run(command, &servers::location(server)?)?,
        Command::Snapshot(command) => snapshots::run(command, &servers::location(server)?)?,
        Command::Backup(command) => backups::run(command, &servers::location(server)?)?,
        Command::Stats(options) => return stats::run(options, &servers::location(server)?),
        Command::Login(options) => servers::login(options)?,
        Command::Logout { name, everywhere } => servers::logout(name.or_else(|| server.map(str::to_owned)), everywhere)?,
        Command::Use { name } => servers::choose(&name)?,
        Command::Servers { json } => servers::list(server, json)?,
        Command::Password => servers::change_password(server)?,
        Command::Admin(command) => return admin::run(command, server),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let Cli { server, command } = Cli::parse();
    run(command, server.as_deref().filter(|server| !server.is_empty())).unwrap_or_else(|error| {
        eprintln!("hangar: {}", bays::plain(&format!("{error:#}")));
        ExitCode::from(FAILED)
    })
}
