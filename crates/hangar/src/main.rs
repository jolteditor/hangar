//! The `hangar` command.

mod bays;
mod environments;
mod session;
mod stats;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Isolated environments for coding agents
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage bays, the Linux systems that hold environments
    #[command(subcommand)]
    Bay(bays::Command),
    #[command(flatten)]
    Environments(environments::Command),
    /// Show what bays and environments use of this computer
    Stats(stats::Options),
}

/// What Hangar itself exits with when it fails, so that it differs from what most programs exit with.
const FAILED: u8 = 125;

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Bay(command) => bays::run(command),
        Command::Environments(command) => environments::run(command),
        Command::Stats(options) => stats::run(options),
    };
    result.unwrap_or_else(|error| {
        eprintln!("hangar: {error:#}");
        ExitCode::from(FAILED)
    })
}
