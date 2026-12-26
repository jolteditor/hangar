//! The host of one bay. It has nothing to do with the machine's other bays.

use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use clap::Args;
use hangar_bay::{Bays, Follow, New, Size, Type};
use hangar_link::host::{BAY, BayTask, CONNECTIONS, FromHost, Report, Used};
use hangar_link::{Server, carry, write};
use hangar_proto::User;
use hangar_types::api::Opening;
use hangar_types::{Bay, BayStatus, Environment};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::spawn_blocking;

use crate::asked::{self, Answer, Told};
use crate::{place, probe};

/// How a host of a bay is told what it is for: a file in the bay's folder.
pub const SETTINGS: &str = "host.json";

/// Locked for as long as the bay's host runs.
pub const LOCK: &str = "host.lock";

/// How often it is looked whether anything works in the bay, and how much of a processor's time that takes at least. A bay
/// with an idle database takes a quarter of it.
const TIME_TO_MEASURE: Duration = Duration::from_secs(30);
/// The same while it isn't known yet what a bay uses that has just started. The use of processors is known after two times.
const TIME_TO_BEGIN: Duration = Duration::from_secs(3);
const LITTLE: f64 = 0.01;

/// The person's user in a bay has this ID, as the first one of a system does.
const USER: u32 = 1000;

#[derive(Args)]
pub struct Options {
    /// The bay's own folder
    #[arg(long)]
    folder: PathBuf,
    /// The folder with templates and programs
    #[arg(long)]
    common: PathBuf,
    /// A socket that leads to the server
    #[arg(long)]
    through: Option<PathBuf>,
    #[command(flatten)]
    pod: Option<Pod>,
}

/// What a pod is told by its arguments, as others make its folder.
#[derive(Args)]
#[group(requires_all = ["server", "token", "memory", "processors", "disk"])]
struct Pod {
    /// The server's address
    #[arg(long, required = false)]
    server: String,
    /// The file with the bay's token
    #[arg(long, required = false)]
    token: PathBuf,
    /// The only certificate that the server may have, as PEM
    #[arg(long)]
    certificate: Option<String>,
    /// Run the bay as a container, and not as a VM
    #[arg(long)]
    container: bool,
    /// What the bay is to have, in bytes
    #[arg(long, required = false)]
    memory: u64,
    #[arg(long, required = false)]
    processors: u8,
    /// How large the volume is meant to be with all of the bay's files
    #[arg(long, required = false)]
    disk: u64,
}

impl Pod {
    fn bay_type(&self) -> Type {
        if self.container { Type::Container } else { Type::Vm }
    }

    /// A VM's disks get a bit less than the volume has, which needs some of it itself, and has two systems while the bay is rebuilt. The
    /// files of a container are on the volume itself.
    fn size(&self, folder: &Path) -> Result<Size> {
        if self.container {
            return Ok(Size { memory: Some(self.memory), processors: Some(self.processors), disk: None });
        }
        let volume = place::disk(folder)?.min(self.disk);
        let disk = (volume - volume / 20).saturating_sub(1 << 30);
        Ok(Size { memory: Some(self.memory), processors: Some(self.processors), disk: Some(disk) })
    }
}

#[derive(Deserialize, Serialize)]
pub struct Settings {
    /// The server's address.
    pub address: String,
    pub token: String,
}

#[derive(Clone)]
struct Host {
    bays: Bays,
    server: Server,
    told: Told,
    bay_type: Type,
    /// What a pod's bay is to have.
    size: Option<Size>,
    /// The environments as they were last heard of.
    environments: Arc<Mutex<Vec<Environment>>>,
    /// The process of the bay that answered last.
    known: Arc<Mutex<Option<i32>>>,
    /// How many tasks and connections there are.
    busy: Arc<AtomicUsize>,
    /// How the bay is used.
    used: Arc<Mutex<Use>>,
}

struct Use {
    /// How many connections there are.
    connections: usize,
    /// When someone or something last used it, in seconds since 1970.
    last: u64,
    /// The same once that is a while ago.
    unused_since: Option<u64>,
}

pub fn run(Options { folder, common, through, pod }: Options) -> Result<()> {
    let settings = match &pod {
        Some(pod) => {
            probe::can_run(pod.bay_type())?;
            let token = fs::read_to_string(&pod.token).context("Couldn't read the bay's token")?.trim().to_owned();
            Settings { address: pod.server.clone(), token }
        }
        None => serde_json::from_slice(&fs::read(folder.join(SETTINGS)).context("Couldn't read the bay's settings")?)?,
    };
    let (certificate, size, bay_type, bays) = match pod {
        Some(pod) => (pod.certificate.clone(), Some(pod.size(&folder)?), pod.bay_type(), Bays::open_in_pod(&folder)?),
        None => (None, None, Type::Vm, Bays::open_in(&folder, &common)?),
    };
    let lock = fs::File::create(folder.join(LOCK))?;
    let _lock = Flock::lock(lock, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| error).context("The bay has a host already")?;
    let (sender, messages) = unbounded_channel();
    let host = Host {
        bays,
        bay_type,
        server: Server::new(&settings.address, Some(settings.token))?.through(through).trusting(certificate),
        told: Told(sender),
        size,
        environments: Arc::default(),
        known: Arc::default(),
        busy: Arc::default(),
        used: Arc::new(Mutex::new(Use { connections: 0, last: now(), unused_since: None })),
    };
    if let (Some(size), Some(bay)) = (size, only(&host.bays)?) {
        host.bays.resize(&bay.name, size)?;
    }
    let build = build();
    thread::spawn({
        let host = host.clone();
        move || host.watch(build)
    });
    thread::spawn({
        let host = host.clone();
        move || host.measure()
    });
    Runtime::new()?.block_on(async move {
        let (mut interrupt, mut terminate) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
        let hello = || host.report().ok().map(FromHost::Bay);
        let start = |task, answer| host.start(task, answer);
        tokio::select! {
            _ = asked::serve(&host.server, BAY, host.told.clone(), messages, hello, start) => {}
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        // The machine is about to shut down, or the bay to be removed.
        let bays = host.bays.clone();
        spawn_blocking(move || match only(&bays)? {
            Some(bay) => bays.stop(&bay.name),
            None => Ok(()),
        })
        .await?
    })
}

/// Tells one build of this program from another, which may have taken its place.
fn build() -> Option<(u64, u64)> {
    let data = fs::metadata(hangar_bay::program().ok()?).ok()?;
    Some((data.ino(), data.mtime() as u64))
}

/// In seconds since 1970.
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The bay, if it has been made.
fn only(bays: &Bays) -> Result<Option<Bay>> {
    Ok(bays.list()?.into_iter().next())
}

impl Host {
    /// Tells of each change to the bay. Ends this process when it can be replaced by one of a newer version, which who runs it does.
    fn watch(&self, build: Option<(u64, u64)>) {
        loop {
            let mut last = None;
            let watched = self.bays.watch(Follow::Environments, |found| {
                let Some(found) = found.into_iter().next() else { return Ok(ControlFlow::Continue(())) };
                let environments: Vec<_> = found.environments.into_iter().map(|(environment, _)| environment).collect();
                *self.environments.lock().unwrap() = environments.clone();
                let is_running = found.bay.status == BayStatus::Running;
                let report = Report { bay: Some(found.bay), environments, unused_since: self.unused_since() };
                if last.as_ref() != Some(&report) {
                    last = Some(report.clone());
                    self.told.tell(FromHost::Bay(report));
                }
                if !is_running && self.busy.load(Ordering::SeqCst) == 0 && self::build() != build {
                    log::info!("There is another version of this program, which takes over");
                    std::process::exit(0);
                }
                Ok(ControlFlow::Continue(()))
            });
            if let Err(error) = watched {
                log::error!("Couldn't follow the bay: {error:#}");
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    /// Finds out whether the bay is used.
    fn measure(&self) {
        let used = || {
            let bay = only(&self.bays)?.filter(|bay| bay.status == BayStatus::Running);
            bay.map_or(Ok(None), |bay| self.bays.used(&bay.name))
        };
        let mut before: Option<(Instant, f64)> = None;
        let mut times = 0;
        loop {
            thread::sleep(if times < 2 { TIME_TO_BEGIN } else { TIME_TO_MEASURE });
            let used = used().unwrap_or_else(|error| {
                log::warn!("Couldn't ask the bay what it uses: {error:#}");
                None
            });
            if let Some(hangar_bay::Used { processor_time, memory, disk }) = used {
                self.told.tell(FromHost::Used(Used { processor_time, memory, disk }));
            }
            let taken = used.map(|used| used.processor_time);
            let at = Instant::now();
            // One that doesn't run isn't unused, and one that has just started isn't yet.
            let is_quiet = before
                .zip(taken)
                .is_some_and(|((before_at, before), taken)| (0.0..LITTLE).contains(&((taken - before) / (at - before_at).as_secs_f64())));
            before = taken.map(|taken| (at, taken));
            times = if taken.is_some() { times + 1 } else { 0 };
            let is_new = {
                let mut used = self.used.lock().unwrap();
                if used.connections > 0 || !is_quiet {
                    used.last = now();
                }
                let since = (now().saturating_sub(used.last) >= TIME_TO_MEASURE.as_secs()).then_some(used.last);
                std::mem::replace(&mut used.unused_since, since) != since
            };
            if is_new && let Ok(report) = self.report() {
                self.told.tell(FromHost::Bay(report));
            }
        }
    }

    fn unused_since(&self) -> Option<u64> {
        self.used.lock().unwrap().unused_since
    }

    fn report(&self) -> Result<Report> {
        let environments = self.environments.lock().unwrap().clone();
        Ok(Report { bay: only(&self.bays)?, environments, unused_since: self.unused_since() })
    }

    /// The same, after having asked the bay.
    fn report_now(&self) -> Result<Report> {
        let Some(bay) = only(&self.bays)? else { return Ok(Report { bay: None, environments: vec![], unused_since: None }) };
        let environments = self.bays.environments(&bay.name, bay.status)?;
        *self.environments.lock().unwrap() = environments.clone();
        Ok(Report { bay: Some(bay), environments, unused_since: self.unused_since() })
    }

    fn start(&self, task: BayTask, answer: Answer) {
        let host = self.clone();
        self.busy.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let result = match task {
                BayTask::Connect { connection } => {
                    host.use_bay(true);
                    let result = host.connect(&connection).await;
                    host.use_bay(false);
                    result
                }
                task => host.work(task, answer.clone()).await,
            };
            answer.end(result);
            host.busy.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// Someone connects to the bay, or did until now.
    fn use_bay(&self, is_new: bool) {
        let mut used = self.used.lock().unwrap();
        used.connections = if is_new { used.connections + 1 } else { used.connections - 1 };
        used.last = now();
        used.unused_since = None;
    }

    async fn work(&self, task: BayTask, answer: Answer) -> Result<()> {
        let connection = match &task {
            BayTask::Create { files, .. } | BayTask::Rebuild { files, .. } => files.as_ref(),
            BayTask::Send { connection, .. } | BayTask::Receive { connection, .. } => Some(connection),
            _ => None,
        };
        let Some(connection) = connection else { return self.do_now(task, None, answer).await };
        let socket = self.server.open(&format!("{CONNECTIONS}{connection}")).await?;
        let (stream, files) = std::os::unix::net::UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        let is_sent = matches!(task, BayTask::Send { .. });
        let mut carrying = tokio::spawn(carry(socket, UnixStream::from_std(stream)?));
        let result = self.do_now(task, Some(files), answer).await;
        if result.is_ok() && is_sent {
            // What was written may still be on its way.
            (&mut carrying).await??;
        }
        carrying.abort();
        result
    }

    async fn do_now(&self, task: BayTask, files: Option<std::os::unix::net::UnixStream>, answer: Answer) -> Result<()> {
        let host = self.clone();
        let done = spawn_blocking(move || {
            host.do_task(task, files, &mut |text| answer.progress(text))?;
            // So that who waits for the answer finds the bay as it is now.
            host.told.tell(FromHost::Bay(host.report_now()?));
            Ok(())
        });
        done.await?
    }

    fn do_task(&self, task: BayTask, mut files: Option<std::os::unix::net::UnixStream>, progress: &mut dyn FnMut(&str)) -> Result<()> {
        if let (BayTask::Send { keep_running, .. }, Some(to)) = (&task, &mut files) {
            return self.bays.send(&self.name()?, *keep_running, to, progress);
        }
        let files = files.as_mut().map(|files| files as &mut dyn Read);
        match task {
            BayTask::Create { name, template, size, user, .. } => {
                if only(&self.bays)?.is_some() {
                    bail!("The bay is there already");
                }
                let told = Size { memory: Some(size.memory), processors: Some(size.processors), disk: size.disk };
                let size = self.size.unwrap_or(told);
                let user = Some(User { name: user, id: USER });
                self.bays
                    .create(New { name: &name, bay_type: self.bay_type, template: &template, size, folders: &[], user, files }, progress)
            }
            BayTask::Rebuild { template, .. } => self.bays.rebuild(&self.name()?, template.as_deref(), files, progress),
            BayTask::Resize(size) => {
                self.bays.resize(&self.name()?, Size { memory: size.memory, processors: size.processors, disk: size.disk }).map(drop)
            }
            BayTask::Start => self.bays.start(&self.name()?, progress),
            BayTask::Stop => self.bays.stop(&self.name()?),
            BayTask::Suspend => self.bays.suspend(&self.name()?),
            BayTask::StopUnused { since, suspend } => {
                if self.unused_since() != Some(since) {
                    bail!("The bay is used again");
                }
                let name = self.name()?;
                if suspend {
                    match self.bays.suspend(&name) {
                        Ok(()) => return Ok(()),
                        Err(error) => log::warn!("The bay is stopped instead: {error:#}"),
                    }
                }
                self.bays.stop(&name)
            }
            BayTask::Receive { name, size, .. } => {
                if only(&self.bays)?.is_some() {
                    bail!("The bay is there already");
                }
                let size = Size { memory: Some(size.memory), processors: Some(size.processors), disk: size.disk };
                self.bays.receive(&name, size, files.context("There is no connection")?)
            }
            BayTask::Sync => self.bays.sync(&self.name()?),
            BayTask::Send { .. } | BayTask::Report | BayTask::Connect { .. } => Ok(()),
        }
    }

    fn name(&self) -> Result<String> {
        Ok(only(&self.bays)?.context("The bay hasn't been made")?.name)
    }

    /// Dials the server for a connection to the bay, and carries it until it ends.
    async fn connect(&self, connection: &str) -> Result<()> {
        let mut socket = self.server.open(&format!("{CONNECTIONS}{connection}")).await?;
        let (sender, mut progress) = unbounded_channel();
        let host = self.clone();
        let opening = spawn_blocking(move || {
            let bay = only(&host.bays)?.context("The bay hasn't been made")?;
            let stream = host.bays.open_connection(&bay.name, &host.known, &mut |text| drop(sender.send(text.to_owned())))?;
            stream.set_nonblocking(true)?;
            anyhow::Ok((stream, bay.architecture))
        });
        while let Some(text) = progress.recv().await {
            write(&mut socket, &Opening::Progress(text)).await?;
        }
        match opening.await? {
            Ok((stream, architecture)) => {
                write(&mut socket, &Opening::Ready { architecture }).await?;
                Ok(carry(socket, UnixStream::from_std(stream)?).await?)
            }
            Err(error) => write(&mut socket, &Opening::Failed(format!("{error:#}"))).await,
        }
    }
}

/// Whether the bay in this folder has a host.
pub fn is_hosted(folder: &Path) -> bool {
    let Ok(file) = fs::File::open(folder.join(LOCK)) else { return false };
    Flock::lock(file, FlockArg::LockSharedNonblock).is_err()
}
