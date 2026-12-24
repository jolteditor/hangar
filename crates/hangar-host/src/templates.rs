//! The host that prepares templates for the bays of a cluster, which get them through the server. It has no bays itself, so nobody whose
//! bay it is can change what others start from.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use clap::Args;
use hangar_bay::{Bays, Type};
use hangar_link::host::{CONNECTIONS, HOST, HostTask};
use hangar_link::{Server, carry};
use tokio::net::UnixStream;
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::spawn_blocking;

use crate::asked::{self, Answer, Told};
use crate::machine::check_template;
use crate::probe;

#[derive(Args)]
pub struct Options {
    /// Prepare them for containers, and not for VMs
    #[arg(long)]
    container: bool,
    /// The folder for the templates
    #[arg(long)]
    folder: PathBuf,
    /// The server's address
    #[arg(long)]
    server: String,
    /// The file with the host's token
    #[arg(long)]
    token: PathBuf,
    /// The only certificate that the server may have, as PEM
    #[arg(long)]
    certificate: Option<String>,
}

#[derive(Clone)]
struct Host {
    bays: Bays,
    bay_type: Type,
    server: Server,
    /// Has templates be prepared one after the other, as the pod has memory for one.
    turn: Arc<Mutex<()>>,
}

pub fn run(Options { container, folder, server, token, certificate }: Options) -> Result<()> {
    let bay_type = if container { Type::Container } else { Type::Vm };
    probe::can_run(bay_type)?;
    let token = fs::read_to_string(&token).context("Couldn't read the token")?.trim().to_owned();
    let host = Host {
        bays: Bays::open_in_pod(&folder)?,
        bay_type,
        server: Server::new(&server, Some(token))?.trusting(certificate),
        turn: Arc::default(),
    };
    let (sender, messages) = unbounded_channel();
    Runtime::new()?.block_on(async move {
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = asked::serve(&host.server, HOST, Told(sender), messages, || None, |task, answer| host.start(task, answer)) => {}
            _ = terminate.recv() => {}
        }
        // It would wait for a template that is being prepared.
        std::process::exit(0)
    })
}

impl Host {
    fn start(&self, task: HostTask, answer: Answer) {
        let host = self.clone();
        tokio::spawn(async move {
            let result = match task {
                HostTask::Prepare { template, login } => {
                    let answer = answer.clone();
                    let prepared = spawn_blocking(move || {
                        check_template(&template)?;
                        let _turn = host.turn.lock().unwrap();
                        let login = login.as_ref().map(|login| (&*login.name, &*login.password));
                        host.bays.prepare_template(host.bay_type, &template, login, &mut |text| answer.progress(text))
                    });
                    prepared.await.unwrap_or_else(|error| Err(error.into()))
                }
                HostTask::Send { template, connection } => host.send(template, &connection).await,
                _ => Err(anyhow::anyhow!("This host only prepares templates")),
            };
            answer.end(result);
        });
    }

    async fn send(&self, template: String, connection: &str) -> Result<()> {
        let socket = self.server.open(&format!("{CONNECTIONS}{connection}")).await?;
        let (stream, mut to) = std::os::unix::net::UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        let (bays, bay_type) = (self.bays.clone(), self.bay_type);
        let sending = spawn_blocking(move || bays.send_template(bay_type, &template, &mut to));
        carry(socket, UnixStream::from_std(stream)?).await?;
        if let Err(error) = sending.await? {
            bail!("The template wasn't sent in full: {error:#}");
        }
        Ok(())
    }
}
