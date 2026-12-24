//! The `hangar` command.

mod boxes;
mod environments;
mod session;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Isolated environments for coding agents, on this computer or one reached over SSH.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage boxes, the Linux systems that hold environments
    #[command(subcommand)]
    Box(boxes::Command),
    #[command(flatten)]
    Environments(environments::Command),
}

/// What Hangar itself exits with when it fails, so that it differs from what most programs exit with.
const FAILED: u8 = 125;

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Box(command) => boxes::run(command),
        Command::Environments(command) => environments::run(command),
    };
    result.unwrap_or_else(|error| {
        eprintln!("hangar: {error:#}");
        ExitCode::from(FAILED)
    })
}
