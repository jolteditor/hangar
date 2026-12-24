//! The server that people sign in to for bays on shared machines.
//!
//! It knows who people are and where each bay is, and passes connections on. Bays are on hosts, which dial the server.

mod backups;
mod bays;
mod browser;
mod cluster;
mod db;
mod error;
mod hosts;
mod hub;
mod kubernetes;
mod limits;
mod listen;
mod metrics;
mod oidc;
mod people;
mod record;
mod secrets;
mod slowdown;
mod teams;
mod templates;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};
use hangar_types::api::Code;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::interval;

use backups::Backups;
use bays::{Bays, InCluster};
use browser::Browsers;
use cluster::Cluster;
use db::Db;
use hosts::Hosts;
use limits::Limits;
use listen::{Certificate, Client, Ready};
use oidc::Provider;
use people::People;
use record::Record;
use teams::Teams;
use templates::Templates;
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
    /// Have bays be pods of the Kubernetes cluster that this runs in, as this file says. The Helm chart makes it
    #[arg(long, env = "HANGAR_KUBERNETES", value_name = "FILE")]
    kubernetes: Option<PathBuf>,
    /// Where to listen for the pods of bays
    #[arg(long, env = "HANGAR_LISTEN_BAYS", default_value = "[::]:7071")]
    listen_bays: SocketAddr,
    /// Where to listen for a company's own monitoring, which reads `/metrics` there as Prometheus does. Everyone who reaches it can
    /// see whose bays there are, so it is for a private network. It isn't there unless this is set
    #[arg(long, env = "HANGAR_LISTEN_METRICS", value_name = "ADDRESS")]
    listen_metrics: Option<SocketAddr>,
    /// For how many days the record of what people did is kept
    #[arg(long, env = "HANGAR_KEEP_RECORD", value_name = "DAYS", default_value = "365")]
    keep_record: u32,
    /// A file with logins for the registries of templates, as `docker login` writes it. It may change at any time
    #[arg(long, env = "HANGAR_REGISTRIES", value_name = "FILE")]
    registries: Option<PathBuf>,
    /// Let people make bays only from what `hangar admin template set` gave a name, and not from any image
    #[arg(long, env = "HANGAR_ONLY_NAMED_TEMPLATES")]
    only_named_templates: bool,
    #[command(flatten)]
    backups: backups::Options,
    #[command(flatten)]
    oidc: oidc::Options,
    /// Let only these people sign in with a password, for when the provider doesn't work. All others need the provider
    #[arg(long, env = "HANGAR_PASSWORDS_FOR", value_name = "NAMES", value_delimiter = ',')]
    passwords_for: Vec<String>,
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
    let provider = Provider::new(options.oidc, &options.address)?;
    let passwords_for: Vec<_> = options.passwords_for.into_iter().filter(|name| !name.is_empty()).collect();
    if provider.is_none() && !passwords_for.is_empty() {
        bail!("--passwords-for needs a provider with which all others sign in. Say which with --oidc-issuer");
    }
    let people = People::new(db.clone(), provider, passwords_for);
    let failed = |error: error::Error| anyhow!(error.text());
    if let Some(Command::Recover { name }) = command {
        let code = people.recover(&name).await.map_err(failed)?;
        println!("{name} is an administrator, and can choose a new password with:\n\n    {}\n", login(&options.address, &code));
        return Ok(());
    }

    let backups = Backups::new(options.backups)?;
    let hosts = Hosts::new(db.clone());
    let cluster = match &options.kubernetes {
        Some(settings) => {
            let cluster = Cluster::open(settings).await?;
            let id = hosts.cluster().await.map_err(failed)?;
            let tokens = cluster.prepare_templates().await?;
            Some(InCluster::new(id, cluster, tokens))
        }
        None => None,
    };
    let for_bays = match &cluster {
        Some(InCluster { cluster, .. }) => Some(Ready::listen(options.listen_bays, Some(cluster.certificate())).await?),
        None => None,
    };
    let is_encrypted = options.certificate.is_some();
    let app = Arc::new(App {
        people,
        hosts,
        record: Record::new(db.clone(), options.keep_record),
        teams: Teams::new(db.clone()),
        limits: Limits::new(db.clone()),
        templates: Templates::open(db.clone(), options.registries, options.only_named_templates).map_err(failed)?,
        bays: Bays::new(db, cluster, backups),
        browsers: Browsers {
            is_encrypted: is_encrypted || options.proxy || options.address.starts_with("https://"),
            has_proxy: options.proxy,
            address: options.address.clone(),
        },
        has_proxy: options.proxy,
    });
    app.bays.tidy().await.map_err(failed)?;
    let certificate = options.certificate.zip(options.key).map(|(chain, key)| Certificate::Files { chain, key });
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
                if let Err(error) = app.record.clean().await {
                    log::error!("Couldn't delete the old part of the record: {}", error.text());
                }
            }
        }
    });

    tokio::spawn({
        let app = app.clone();
        async move { app.bays.stop_unused().await }
    });
    tokio::spawn({
        let app = app.clone();
        async move { app.bays.look_after_backups().await }
    });
    tokio::spawn({
        let app = app.clone();
        async move { app.people.look_after_sessions().await }
    });

    if let Some(listener) = for_bays {
        log::info!("Bays are pods of this cluster, and connect to {}", listener.address());
        tokio::spawn({
            let app = app.clone();
            async move { app.bays.look_after_cluster().await }
        });
        let service = web::router_for_hosts(app.clone()).into_make_service_with_connect_info::<Client>();
        tokio::spawn(async move { axum::serve(listener, service).await });
    }

    if let Some(address) = options.listen_metrics {
        let listener = Ready::listen(address, None).await?;
        log::info!("Metrics are at {}", listener.address());
        let service = web::router_for_metrics(app.clone()).into_make_service();
        tokio::spawn(async move { axum::serve(listener, service).await });
    }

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
