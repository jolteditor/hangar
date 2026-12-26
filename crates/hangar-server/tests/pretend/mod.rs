//! Hosts that only say that they have bays, for what doesn't need real ones. No bay can be rebuilt from a template that is `broken`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use hangar_link::host::{BAY, BayTask, CONNECTIONS, FromHost, HOST, HostTask, Machine, Report, Request, Used};
use hangar_link::{Server, Socket, read, write};
use hangar_types::api::Event;
use hangar_types::{Bay, BayStatus, BayType, Environment, EnvironmentStatus, Limits, Size};
use tokio::task::AbortHandle;
use tokio::time::{interval, sleep};
use tokio_tungstenite::tungstenite::Message;

/// The server takes those for gone that say nothing for longer.
const PING: Duration = Duration::from_secs(10);

/// How often a bay tells what it uses. Real ones take longer.
const TIME_TO_MEASURE: Duration = Duration::from_secs(1);

/// How long each step takes of what takes a while.
const STEP: Duration = Duration::from_millis(400);

/// What a bay seems to do.
#[derive(Clone)]
pub struct Look {
    /// Parts of what it has.
    pub memory: f64,
    pub processors: f64,
    /// In bytes.
    pub disk: u64,
    /// The names and folders of its environments, and whether they run while it does.
    pub environments: Vec<(String, String, bool)>,
    /// In seconds since 1970, if it wasn't just now.
    pub created: Option<u64>,
}

/// Tells how the bay of this person with this name looks. Nobody is given for those that are made from backups.
pub type Looks = fn(&str, &str) -> Look;

/// Is this host for as long as nobody stops it, and all bays that it gets.
pub async fn host(address: String, token: String, machine: Machine, looks: Looks) -> Result<()> {
    let mut socket = Server::new(&address, Some(token))?.open(HOST).await?;
    let architecture = machine.architecture.clone();
    write(&mut socket, &FromHost::Machine(machine)).await?;
    let mut bays: HashMap<String, AbortHandle> = HashMap::new();
    let mut templates = HashSet::new();
    let mut ping = interval(PING);
    loop {
        let request: Option<Request> = tokio::select! {
            request = read(&mut socket) => request?,
            _ = ping.tick() => {
                socket.send(Message::Ping(vec![].into())).await?;
                continue;
            }
        };
        let Some(Request { id, task }) = request else { return Ok(()) };
        match serde_json::from_value(task)? {
            HostTask::Prepare { template, .. } if templates.insert(template.clone()) => {
                for text in [format!("Downloading {template}"), format!("Preparing {template}")] {
                    write(&mut socket, &FromHost::Answer { id, event: Event::Progress(text) }).await?;
                    sleep(STEP).await;
                }
            }
            HostTask::Add { id, token, .. } => {
                let bay = bay(address.clone(), token, architecture.clone(), looks);
                let running = tokio::spawn(async move {
                    if let Err(error) = bay.await {
                        eprintln!("A pretended bay ended: {error:#}");
                    }
                });
                bays.insert(id, running.abort_handle());
            }
            HostTask::Remove { id } => drop(bays.remove(&id).map(|bay| bay.abort())),
            HostTask::Prepare { .. } | HostTask::Resize { .. } | HostTask::Send { .. } => {}
        }
        write(&mut socket, &FromHost::Answer { id, event: Event::Done }).await?;
    }
}

async fn bay(address: String, token: String, architecture: String, looks: Looks) -> Result<()> {
    let server = Server::new(&address, Some(token))?;
    let mut socket = server.open(BAY).await?;
    let mut bay: Option<Bay> = None;
    let mut look: Option<Look> = None;
    // The size that it has from its next start on is told, and what it uses is of the one that it has.
    let mut size = None;
    let (mut last, mut processor_time) = (Instant::now(), 0.0);
    let mut ticks = interval(TIME_TO_MEASURE);
    loop {
        let request: Option<Request> = tokio::select! {
            request = read(&mut socket) => request?,
            _ = ticks.tick() => {
                let running = bay.as_ref().filter(|bay| bay.status == BayStatus::Running);
                if let (Some(_), Some(look), Some(Size { memory, processors, .. })) = (running, &look, size) {
                    processor_time += look.processors * f64::from(processors) * last.elapsed().as_secs_f64();
                    let used = Used { processor_time, memory: (look.memory * memory as f64) as u64, disk: Some(look.disk) };
                    write(&mut socket, &FromHost::Used(used)).await?;
                } else {
                    socket.send(Message::Ping(vec![].into())).await?;
                }
                last = Instant::now();
                continue;
            }
        };
        let Some(Request { id, task }) = request else { return Ok(()) };
        let mut event = Event::Done;
        let set_running = |bay: &mut Option<Bay>, is_running| {
            if let Some(bay) = bay {
                bay.status = if is_running { BayStatus::Running } else { BayStatus::Stopped };
            }
        };
        match serde_json::from_value(task)? {
            BayTask::Create { name, template, size: new, user, .. } => {
                tell(&mut socket, id, "Making the disk").await?;
                tell(&mut socket, id, "Starting the bay").await?;
                let new_look = looks(&user, &name);
                let created = new_look.created.unwrap_or_else(now);
                look = Some(new_look);
                size = Some(new);
                bay = Some(Bay {
                    name,
                    bay_type: BayType::Vm,
                    template,
                    architecture: architecture.clone(),
                    status: BayStatus::Running,
                    created,
                    size,
                    shared: vec![],
                });
            }
            BayTask::Receive { connection, name, size: new } => {
                let mut from = server.open(&format!("{CONNECTIONS}{connection}")).await?;
                while let Some(Ok(Message::Binary(bytes))) = from.next().await {
                    if bytes.is_empty() {
                        break;
                    }
                }
                let new_look = looks("", &name);
                let (template, created) = ("ubuntu".to_owned(), new_look.created.unwrap_or_else(now));
                look = Some(new_look);
                size = Some(new);
                let (bay_type, status, architecture) = (BayType::Vm, BayStatus::Stopped, architecture.clone());
                bay = Some(Bay { name, bay_type, template, architecture, status, created, size, shared: vec![] });
            }
            BayTask::Send { connection, keep_running } => {
                tell(&mut socket, id, "Reading the disk").await?;
                let mut to = server.open(&format!("{CONNECTIONS}{connection}")).await?;
                for bytes in [vec![7; 1 << 16], vec![]] {
                    to.send(Message::binary(bytes)).await?;
                }
                // It ends once the server has all.
                while let Some(Ok(_)) = to.next().await {}
                if !keep_running {
                    set_running(&mut bay, false);
                }
            }
            BayTask::Rebuild { template: Some(template), .. } if template.contains("broken") => {
                tell(&mut socket, id, "Replacing the system").await?;
                event = Event::Failed(format!("There is no system in {template}"));
            }
            BayTask::Rebuild { template, .. } => {
                tell(&mut socket, id, "Replacing the system").await?;
                if let (Some(bay), Some(template)) = (&mut bay, template) {
                    bay.template = template;
                }
                set_running(&mut bay, true);
            }
            BayTask::Resize(new) => {
                if let Some(size) = bay.as_mut().and_then(|bay| bay.size.as_mut()) {
                    size.memory = new.memory.unwrap_or(size.memory);
                    size.processors = new.processors.unwrap_or(size.processors);
                    size.disk = new.disk.or(size.disk);
                }
            }
            BayTask::Start => {
                tell(&mut socket, id, "Starting the bay").await?;
                size = bay.as_ref().and_then(|bay| bay.size);
                processor_time = 0.0;
                set_running(&mut bay, true);
            }
            BayTask::Stop => set_running(&mut bay, false),
            BayTask::Suspend | BayTask::StopUnused { .. } => {
                if let Some(bay) = &mut bay {
                    bay.status = BayStatus::Suspended;
                }
            }
            BayTask::Sync | BayTask::Report => {}
            BayTask::Connect { .. } => event = Event::Failed("There is nothing to connect to in a pretended bay".into()),
        }
        write(&mut socket, &FromHost::Bay(report(bay.as_ref(), look.as_ref()))).await?;
        write(&mut socket, &FromHost::Answer { id, event }).await?;
    }
}

async fn tell(socket: &mut Socket, id: u64, text: &str) -> Result<()> {
    write(socket, &FromHost::Answer { id, event: Event::Progress(text.into()) }).await?;
    sleep(STEP).await;
    Ok(())
}

fn report(bay: Option<&Bay>, look: Option<&Look>) -> Report {
    let is_running = bay.is_some_and(|bay| bay.status == BayStatus::Running);
    let environment = |(name, folder, runs): (String, String, bool)| Environment {
        bay: bay.map(|bay| bay.name.clone()).unwrap_or_default(),
        name,
        folder,
        status: if is_running && runs { EnvironmentStatus::Running } else { EnvironmentStatus::Stopped },
        created: bay.map_or(0, |bay| bay.created),
        limits: Limits::default(),
    };
    let environments = look.into_iter().flat_map(|look| look.environments.clone()).map(environment).collect();
    Report { bay: bay.cloned(), environments, unused_since: None }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}
