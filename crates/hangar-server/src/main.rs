//! The server that people sign in to for bays on shared machines.
//!
//! It knows who people are and where each bay is, and passes connections on. Bays are on hosts, which dial the server.

mod bays;
mod db;
mod error;
mod hosts;
mod hub;
mod listen;
mod people;
mod secrets;
mod slowdown;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use hangar_types::api::Code;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::interval;

use bays::Bays;
use db::Db;
use hosts::Hosts;
use listen::{Certificate, Client, Ready};
use people::People;
use web::App;

/// Gives people bays on shared machines
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(flatten)]
    options: Options,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args)]
struct Options {
    /// The Postgres database, as in `postgres://user:password@host/database`
    #[arg(long, env = "HANGAR_DATABASE", hide_env_values = true, global = true)]
    database: Option<String>,
    /// Where to listen
    #[arg(long, env = "HANGAR_LISTEN", default_value = "[::]:7070")]
    listen: SocketAddr,
    /// The server's own address, as people type it. Only for what the server tells its administrator
    #[arg(long, env = "HANGAR_ADDRESS", default_value = "ADDRESS", global = true)]
    address: String,
    /// The certificate, and those that vouch for it, as a PEM file. Without one, a proxy has to be before the server
    #[arg(long, env = "HANGAR_CERTIFICATE", requires = "key")]
    certificate: Option<PathBuf>,
    /// The certificate's key, as a PEM file
    #[arg(long, env = "HANGAR_KEY", requires = "certificate")]
    key: Option<PathBuf>,
    /// All requests come through a proxy, which says for whom in `X-Forwarded-For`
    #[arg(long, env = "HANGAR_PROXY")]
    proxy: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Let someone choose a new password, and make them an administrator. For when no administrator can sign in
    Recover {
        #[arg(default_value = FIRST_ADMIN)]
        name: String,
    },
}

const FIRST_ADMIN: &str = "admin";

#[tokio::main]
async fn main() -> ExitCode {
    env_logger::Builder::new().filter_level(log::LevelFilter::Info).parse_env("HANGAR_LOG").init();
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hangar-server: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(Cli { options, command }: Cli) -> Result<()> {
    let database = options.database.context("Say which database to use, with --database or HANGAR_DATABASE")?;
    let db = Db::open(&database).await?;
    let people = People::new(db.clone());
    let failed = |error: error::Error| anyhow!(error.text());
    if let Some(Command::Recover { name }) = command {
        let code = people.recover(&name).await.map_err(failed)?;
        println!("{name} is an administrator, and can choose a new password with:\n\n    {}\n", login(&options.address, &code));
        return Ok(());
    }

    let app = Arc::new(App { people, hosts: Hosts::new(db.clone()), bays: Bays::new(db), has_proxy: options.proxy });
    app.bays.tidy().await.map_err(failed)?;
    let certificate = options.certificate.zip(options.key).map(|(chain, key)| Certificate { chain, key });
    let is_encrypted = certificate.is_some();
    let listener = Ready::listen(options.listen, certificate).await?;
    log::info!("Listening on {}", listener.address());
    if !is_encrypted {
        log::warn!("There is no certificate, so nothing here is encrypted. Others may reach this only through a proxy that has one");
    }
    if let Some(code) = app.people.first_code(FIRST_ADMIN).await.map_err(failed)? {
        println!("Nobody has signed in yet. The administrator is {FIRST_ADMIN}, and chooses a password with:\n");
        println!("    {}\n", login(&options.address, &code));
    }
    tokio::spawn({
        let app = app.clone();
        async move {
            let mut hours = interval(Duration::from_secs(60 * 60));
            loop {
                hours.tick().await;
                if let Err(error) = app.people.clean().await {
                    log::error!("Couldn't delete old sessions: {}", error.text());
                }
            }
        }
    });

    // Connections last for days, so nobody waits for them.
    let service = web::router(app).into_make_service_with_connect_info::<Client>();
    let (mut interrupt, mut terminate) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    tokio::select! {
        result = async { axum::serve(listener, service).await } => Ok(result?),
        _ = interrupt.recv() => Ok(()),
        _ = terminate.recv() => Ok(()),
    }
}

/// What a person with this code is to run.
fn login(address: &str, code: &Code) -> String {
    format!("hangar login {address} --code {}", code.code)
}
