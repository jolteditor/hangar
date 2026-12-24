//! The `hangar` command.

use clap::Parser;

/// Isolated environments for coding agents, on this computer or one you reach over SSH.
#[derive(Parser)]
#[command(name = "hangar", version, arg_required_else_help = true)]
struct Cli {}

fn main() {
    Cli::parse();
}
