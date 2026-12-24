//! Runs bays for a server, which it dials.
//!
//! Each bay has a process of its own, `hangar-host bay`, that knows the server and the one bay. `hangar-host run` starts these on a
//! machine. There, each is confined to what a bay needs, so that who breaks out of a VM finds little.

mod asked;
mod bay;
mod confine;
mod machine;
mod place;
mod probe;
mod templates;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

/// Runs bays on this machine for a server
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Have this machine be a host of a server, with the code from `hangar admin host add`
    Join {
        #[command(flatten)]
        data: Data,
        address: String,
        code: String,
        /// Accept a server that is reached without encryption
        #[arg(long)]
        insecure: bool,
    },
    /// Run the server's bays, until interrupted
    Run {
        #[command(flatten)]
        data: Data,
        /// Don't confine bays, for trying Hangar out. Who breaks out of a VM is then the user who runs this
        #[arg(long)]
        unconfined: bool,
        /// Networks that bays may reach although they are private, as in `10.1.0.0/16`
        #[arg(long, env = "HANGAR_ALLOW", value_delimiter = ',')]
        allow: Vec<String>,
    },
    /// Run one bay
    #[command(hide = true)]
    Bay(bay::Options),
    /// Get a template ready, and tell on each line how that goes
    #[command(hide = true)]
    Prepare {
        #[arg(long)]
        common: PathBuf,
        template: String,
    },
    /// Fail if this address can be connected to, or a port listened on
    #[command(hide = true)]
    Probe { address: std::net::SocketAddr },
    /// Wait until a pod can't reach the cluster, and fail if it still can after a while
    #[command(hide = true)]
    ProbePod,
    /// Prepare templates for the bays of a cluster, until interrupted
    #[command(hide = true)]
    Templates(templates::Options),
    /// Download the programs that aren't built with Hangar into a folder
    #[command(hide = true)]
    Programs { folder: PathBuf },
}

#[derive(Args)]
struct Data {
    /// The folder for the bays and all else that this keeps
    #[arg(long, env = "HANGAR_DATA", default_value = "/var/lib/hangar")]
    data: PathBuf,
}

fn main() -> ExitCode {
    env_logger::Builder::new().filter_level(log::LevelFilter::Info).format_timestamp(None).parse_env("HANGAR_LOG").init();
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hangar-host: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Join { data: Data { data }, address, code, insecure } => machine::join(&data, &address, &code, insecure),
        Command::Run { data: Data { data }, unconfined, allow } => machine::run(&data, unconfined, allow),
        Command::Bay(options) => bay::run(options),
        Command::Prepare { common, template } => machine::prepare(&common, &template),
        Command::Probe { address } => probe::machine(address),
        Command::ProbePod => probe::pod(),
        Command::Templates(options) => templates::run(options),
        Command::Programs { folder } => hangar_bay::download_programs(&folder),
    }
}
