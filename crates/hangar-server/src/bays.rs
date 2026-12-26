//! Whose bays there are, and on which host. What a bay is, its host knows best, and tells.

mod moving;
mod saving;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::extract::ws::WebSocket;
use hangar_link::host::{BayTask, HostTask, Machine, Report, Used};
use hangar_types::api::{self, BackupRules, Everything, NewBay, NewSize, OwnedBay, Sizes};
use hangar_types::{Bay, BayStatus, BayType, EnvironmentStatus, Size};
use sqlx::FromRow;
use sqlx::types::Json;
use tokio::sync::{broadcast, oneshot};
use tokio::time::{sleep, timeout};

use crate::backups::Backups;
use crate::cluster::{Cluster, Settings, State, Wanted};
use crate::db::{Db, Transaction};
use crate::error::{Result, refuse};
use crate::hub::{Peer, Peers, join};
use crate::limits::{self, gigabytes};
use crate::people::Caller;
use crate::record::{Actor, note};
use crate::secrets;
use crate::templates::Source;

pub use saving::Backup;

/// What a bay gets if nobody says, unless its host has less. It takes only as much memory as it uses.
const USUAL_SIZE: Size = Size { memory: 4 << 30, processors: 4, disk: Some(100 << 30) };
const LEAST_MEMORY: u64 = 512 << 20;
const LEAST_DISK: u64 = 5 << 30;

/// The most that a bay can have, however many its host has.
const MOST_PROCESSORS: u8 = 64;

/// How long the host of a new bay may take to dial.
const TIME_TO_DIAL: Duration = Duration::from_secs(60);

/// How long the host of a bay may take to dial for a connection, which it does before it starts the bay.
const TIME_TO_CONNECT: Duration = Duration::from_secs(20);

/// How long a pod may take to run. The cluster may have to get another node for it first.
const TIME_TO_GET_POD: Duration = Duration::from_secs(15 * 60);

/// How long a pod may fail for. Some things, such as a download of its image, work the next time.
const TIME_TO_RECOVER: Duration = Duration::from_secs(20);

/// How long a person waits for a pod before they are told what for.
const TIME_TO_TELL: Duration = Duration::from_secs(2);

/// How often it is looked how a pod is.
const TIME_TO_LOOK: Duration = Duration::from_millis(500);

/// How long a bay may be stopped before its pod ends. It starts sooner with one.
const TIME_TO_PARK: Duration = Duration::from_secs(5 * 60);

/// How often it is looked for bays that nobody uses.
const TIME_TO_LOOK_FOR_UNUSED: Duration = Duration::from_secs(30);

/// How often it is recorded that someone uses a bay, as each command connects anew.
const TIME_TO_NOTE: Duration = Duration::from_secs(60 * 60);

/// How long a list waits for bays that don't answer.
const TIME_TO_REPORT: Duration = Duration::from_secs(2);

pub struct Bays {
    db: Db,
    /// The hosts of machines.
    pub hosts: Peers<i64>,
    machines: Mutex<HashMap<i64, Machine>>,
    /// The hosts of bays.
    pub connected: Peers<String>,
    /// Connections that hosts were asked to dial for: which, and who waits.
    awaited: Mutex<HashMap<String, (Dialler, oneshot::Sender<WebSocket>)>>,
    /// Tells of people some of whose bays have changed.
    changed: broadcast::Sender<i64>,
    /// The cluster that the server runs in, if bays are to be there.
    cluster: Option<InCluster>,
    /// The hosts there that prepare templates, each for one kind of bays.
    pub templates: Peers<BayType>,
    /// Has those who start and end the pod of a bay take turns.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// When it was last recorded that someone uses a bay, by their session and the bay.
    noted: Mutex<HashMap<(i64, String), Instant>>,
    /// Those that are being moved to another host.
    moving: Mutex<HashSet<String>>,
    /// Those of which a backup is being made.
    saving: Mutex<HashSet<String>>,
    backups: Backups,
    /// What bays said last that they use.
    used: Mutex<HashMap<String, Measured>>,
}

/// What a bay used at some time.
#[derive(Clone, Copy)]
struct Measured {
    at: Instant,
    used: Used,
    /// How many processors' time it took since it was measured before.
    processors: Option<f64>,
}

/// Holds that something is being done with a bay, which nobody else can begin to do until this is dropped.
struct Claim<'a> {
    claimed: &'a Mutex<HashSet<String>>,
    id: String,
}

impl<'a> Claim<'a> {
    fn new(claimed: &'a Mutex<HashSet<String>>, id: &str) -> Option<Self> {
        claimed.lock().unwrap().insert(id.to_owned()).then(|| Self { claimed, id: id.to_owned() })
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.claimed.lock().unwrap().remove(&self.id);
    }
}

/// A connected machine.
struct HostWithRoom {
    id: i64,
    name: String,
    /// Whether it gets new bays.
    is_open: bool,
}

/// The cluster that the server runs in.
pub struct InCluster {
    /// Its ID as a host.
    id: i64,
    pub cluster: Cluster,
    /// The hashes of the tokens of the hosts there that prepare templates.
    templates: Vec<(BayType, Vec<u8>)>,
}

impl InCluster {
    pub fn new(id: i64, cluster: Cluster, tokens: Vec<(BayType, String)>) -> Self {
        let templates = tokens.into_iter().map(|(bay_type, token)| (bay_type, secrets::hash(&token))).collect();
        Self { id, cluster, templates }
    }
}

/// A host that was asked to dial for a connection.
#[derive(Eq, PartialEq)]
pub enum Dialler {
    /// The one that prepares templates for such bays.
    Templates(BayType),
    Bay(String),
}

#[derive(Clone, FromRow)]
pub struct Row {
    pub id: String,
    host: i64,
    host_name: String,
    pub owner: i64,
    owner_name: String,
    name: String,
    report: Option<Json<Report>>,
    memory: i64,
    processors: i16,
    disk: Option<i64>,
    is_container: bool,
    /// What its owner made it from.
    pub template: String,
    /// Whether it is in the cluster, and if so, has no pod.
    is_cluster: bool,
    is_parked: bool,
    /// When its last backup was made, in seconds since 1970.
    backup: Option<i64>,
}

impl Row {
    fn wanted(&self) -> Wanted<'_> {
        let size = Size { memory: self.memory as u64, processors: self.processors as u8, disk: self.disk.map(|disk| disk as u64) };
        Wanted { id: &self.id, name: &self.name, owner: &self.owner_name, bay_type: self.bay_type(), size }
    }

    fn bay_type(&self) -> BayType {
        if self.is_container { BayType::Container } else { BayType::Vm }
    }

    /// What it is called among everyone's.
    fn full_name(&self) -> String {
        format!("{}/{}", self.owner_name, self.name)
    }

    fn is_running(&self) -> bool {
        self.status() == Some(BayStatus::Running)
    }

    /// As its host said last.
    fn status(&self) -> Option<BayStatus> {
        Some(self.report.as_ref()?.bay.as_ref()?.status)
    }
}

const SELECT: &str = "select bays.id, host, hosts.name as host_name, owner, people.name as owner_name, bays.name, report,
        memory, processors, disk, is_container, bays.template, is_cluster, is_parked,
        (select extract(epoch from max(backups.created))::bigint from backups where bay = bays.id and backups.state = 'made') as backup
    from bays join people on people.id = owner join hosts on hosts.id = host where bays.state = 'made'";

/// Whom a bay is for.
pub struct Owner {
    pub id: i64,
    pub name: String,
}

/// What a bay is made from.
pub enum Origin {
    Template(Source),
    Backup(Backup),
}

impl Origin {
    /// The name of the template that the bay's system is from.
    fn template(&self) -> &str {
        match self {
            Self::Template(source) => &source.name,
            Self::Backup(backup) => backup.template(),
        }
    }
}

/// A bay that is being made. Its name is taken.
pub struct Creation {
    id: String,
    token: String,
    host: i64,
    size: Size,
    by: Actor,
    owner: Owner,
    new: NewBay,
    origin: Origin,
}

impl Bays {
    pub fn new(db: Db, cluster: Option<InCluster>, backups: Backups) -> Self {
        Self {
            db,
            hosts: Peers::default(),
            machines: Mutex::default(),
            connected: Peers::default(),
            awaited: Mutex::default(),
            changed: broadcast::channel(256).0,
            cluster,
            templates: Peers::default(),
            turns: Mutex::default(),
            noted: Mutex::default(),
            moving: Mutex::default(),
            saving: Mutex::default(),
            backups,
            used: Mutex::default(),
        }
    }

    /// Gives up the bays and backups that were being made, and the copies of bays that were being moved, when the server ended.
    pub async fn tidy(&self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = 'removing' where state in ('creating', 'copying')").execute(&mut *tx).await?;
        sqlx::query("update backups set state = 'removing' where state = 'making'").execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }

    pub fn describe(&self, host: i64, machine: Machine) {
        self.machines.lock().unwrap().insert(host, machine);
    }

    /// Whether a host can have bays now.
    pub fn is_connected(&self, host: i64) -> bool {
        self.hosts.get(&host).is_some() || self.cluster_of(host).is_some()
    }

    fn cluster_of(&self, host: i64) -> Option<&Cluster> {
        self.cluster.as_ref().filter(|cluster| cluster.id == host).map(|cluster| &cluster.cluster)
    }

    /// For which bays the host with this token prepares templates, if it is one that does.
    pub fn templates_for(&self, token: &str) -> Option<BayType> {
        let hash = secrets::hash(token);
        self.cluster.as_ref()?.templates.iter().find(|(_, known)| *known == hash).map(|(bay_type, _)| *bay_type)
    }

    /// The bay whose host has this token, and its owner.
    pub async fn by_token(&self, token: &str) -> Result<(String, i64)> {
        let mut tx = self.db.begin().await?;
        let found = sqlx::query_as("select id, owner from bays where token = $1 and state <> 'removing'")
            .bind(secrets::hash(token))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(found) = found else { refuse!(UNAUTHORIZED, "The server doesn't know this bay") };
        Ok(found)
    }

    /// Keeps what the bay's host says.
    pub async fn reported(&self, id: &str, owner: i64, report: &Report) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let is_running = report.bay.as_ref().is_some_and(|bay| bay.status == BayStatus::Running);
        let update = "update bays set report = $1, is_changed = is_changed or $3 where id = $2 and report is distinct from $1";
        let changed = sqlx::query(update).bind(Json(report)).bind(id).bind(is_running).execute(&mut *tx).await?;
        tx.commit().await?;
        if changed.rows_affected() > 0 {
            self.changed(owner);
        }
        Ok(())
    }

    /// Keeps what the bay uses. That is a change only once something is known of it that wasn't before.
    pub fn uses(&self, id: &str, owner: i64, used: Used) {
        let at = Instant::now();
        let mut all = self.used.lock().unwrap();
        let before = all.get(id);
        let was_known = before.is_some_and(|before| before.processors.is_some());
        let processors = before.and_then(|before| {
            let taken = used.processor_time - before.used.processor_time;
            // It counts from the bay's start, so it was started in between if there is less.
            (taken >= 0.0).then(|| taken / (at - before.at).as_secs_f64())
        });
        all.insert(id.to_owned(), Measured { at, used, processors });
        drop(all);
        if !was_known || processors.is_none() {
            self.changed(owner);
        }
    }

    /// All bays, with what those that run use.
    pub async fn measured(&self) -> Result<Vec<(OwnedBay, Size, Option<Used>)>> {
        let rows = self.rows(None).await?;
        self.used.lock().unwrap().retain(|id, _| rows.iter().any(|row| row.id == *id));
        let measured = |row: Row| {
            let (id, size) = (row.id.clone(), row.wanted().size);
            let owned = self.owned(row)?;
            let used = self.used.lock().unwrap().get(&id).map(|measured| measured.used);
            let used = used.filter(|_| owned.bay.status == BayStatus::Running);
            Some((owned, size, used))
        };
        Ok(rows.into_iter().filter_map(measured).collect())
    }

    pub fn changed(&self, owner: i64) {
        let _ = self.changed.send(owner);
    }

    /// Tells when something about someone's bays changes, by ID. It may miss some, which counts as a change too.
    pub fn changes(&self) -> broadcast::Receiver<i64> {
        self.changed.subscribe()
    }

    async fn rows(&self, owner: Option<i64>) -> Result<Vec<Row>> {
        let mut tx = self.db.begin().await?;
        let select = format!("{SELECT} and ($1 is null or owner = $1) order by people.name, bays.name");
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(owner).fetch_all(&mut *tx).await?)
    }

    /// The person's bay with this name.
    pub async fn find(&self, owner: i64, name: &str) -> Result<Row> {
        let mut tx = self.db.begin().await?;
        let select = format!("{SELECT} and owner = $1 and bays.name = $2");
        let row = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(owner).bind(name).fetch_optional(&mut *tx).await?;
        let Some(row) = row else { refuse!(NOT_FOUND, "There is no bay named {name}") };
        Ok(row)
    }

    /// What is known of the person's bays and environments.
    pub async fn everything(&self, owner: i64) -> Result<Everything> {
        let mut everything = Everything::default();
        for row in self.rows(Some(owner)).await? {
            everything.bays.extend(self.bay(&row));
            if let Some(Json(report)) = row.report {
                let is_connected = self.connected.get(&row.id).is_some();
                everything.environments.extend(report.environments.into_iter().map(|mut environment| {
                    environment.bay = row.name.clone();
                    if !is_connected {
                        environment.status = EnvironmentStatus::Stopped;
                    }
                    environment
                }));
            }
        }
        Ok(everything)
    }

    /// The same, after having asked the bays that run.
    pub async fn everything_now(&self, owner: i64) -> Result<Everything> {
        let mut asked = vec![];
        for row in self.rows(Some(owner)).await? {
            if self.bay(&row).is_some_and(|bay| bay.status == BayStatus::Running)
                && let Some(host) = self.connected.get(&row.id)
            {
                asked.push(host.ask(&BayTask::Report)?);
            }
        }
        let _ = timeout(TIME_TO_REPORT, async {
            for answers in asked {
                let _ = answers.done(|_| ()).await;
            }
        })
        .await;
        self.everything(owner).await
    }

    /// The person's bays with what else is known of them, or everyone's.
    pub async fn owned_by(&self, owner: Option<i64>) -> Result<Vec<OwnedBay>> {
        let rows = self.rows(owner).await?;
        Ok(rows.into_iter().filter_map(|row| self.owned(row)).collect())
    }

    fn owned(&self, row: Row) -> Option<OwnedBay> {
        let bay = self.bay(&row)?;
        let measured = self.used.lock().unwrap().get(&row.id).copied();
        let running = measured.filter(|_| bay.status == BayStatus::Running);
        let used = api::Used {
            processors: running.and_then(|measured| measured.processors),
            memory: running.map(|measured| measured.used.memory),
            disk: measured.and_then(|measured| measured.used.disk),
        };
        let backup = row.backup.map(|time| time as u64);
        let can_be_suspended = self.can_suspend(&row);
        Some(OwnedBay { most: self.most(row.host), owner: row.owner_name, host: row.host_name, backup, used, can_be_suspended, bay })
    }

    fn bay(&self, row: &Row) -> Option<Bay> {
        let mut bay = row.report.as_ref()?.bay.clone()?;
        // The bay's host is confined as someone may have broken into it, so it can't say that it is another one.
        bay.name = row.name.clone();
        bay.template = row.template.clone();
        if row.is_parked {
            bay.status = BayStatus::Stopped;
        } else if self.connected.get(&row.id).is_none() {
            bay.status = BayStatus::Unavailable;
        }
        if row.is_cluster {
            // Its pod learns of it at the bay's next start.
            bay.size = Some(row.wanted().size);
        }
        Some(bay)
    }

    fn host(&self, row: &Row) -> Result<Peer> {
        self.check_moving(row)?;
        let Some(host) = self.connected.get(&row.id) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay {} can't be reached, as its host {} isn't connected", row.name, row.host_name);
        };
        Ok(host)
    }

    /// The bay's host. In the cluster, a bay that is stopped may get a pod for it first, or another one if that isn't as it is to be.
    async fn reach(&self, row: &Row, progress: &mut (impl FnMut(String) + Send)) -> Result<Peer> {
        let Some(cluster) = self.cluster_of(row.host) else { return self.host(row) };
        if let Some(host) = self.connected.get(&row.id).filter(|_| row.is_running()) {
            return Ok(host);
        }
        let turn = self.turn(&row.id);
        let _turn = turn.lock().await;
        // Someone else may have done so before.
        let row = self.find(row.owner, &row.name).await?;
        if let Some(host) = self.connected.get(&row.id).filter(|_| row.is_running()) {
            return Ok(host);
        }
        self.set_parked(&row, false).await?;
        cluster.wake(&row.wanted()).await?;
        let result = self.wait_for_pod(cluster, &row.wanted(), progress).await;
        if let Err(error) = &result {
            log::warn!("The bay {} of {} didn't start: {}", row.name, row.owner_name, error.text());
            // Without this, the next one to use it would wait for what Kubernetes has put off by then. A bay that runs isn't ended.
            if cluster.state(&row.wanted()).await? != State::Running {
                self.park(cluster, &row).await?;
            }
        }
        result
    }

    fn turn(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.turns.lock().unwrap().entry(id.to_owned()).or_default().clone()
    }

    async fn set_parked(&self, row: &Row, is_parked: bool) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set is_parked = $1 where id = $2").bind(is_parked).bind(&row.id).execute(&mut *tx).await?;
        tx.commit().await?;
        self.changed(row.owner);
        Ok(())
    }

    /// Waits until the bay's pod is as it is wanted, and the host in it is connected.
    async fn wait_for_pod(&self, cluster: &Cluster, bay: &Wanted<'_>, progress: &mut (impl FnMut(String) + Send)) -> Result<Peer> {
        let start = Instant::now();
        let (mut told, mut failing, mut running) = (String::new(), None, None);
        loop {
            let state = cluster.state(bay).await?;
            if state != State::Running {
                // What is connected is an earlier pod.
                self.connected.end(&bay.id.to_owned());
            }
            match state {
                State::Running => {
                    if let Ok(host) = timeout(TIME_TO_LOOK, self.connected.wait(&bay.id.to_owned())).await {
                        return Ok(host);
                    }
                    if running.get_or_insert_with(Instant::now).elapsed() > TIME_TO_DIAL {
                        refuse!(GATEWAY_TIMEOUT, "The bay's pod runs, but doesn't connect to the server. The pod's log may say why");
                    }
                }
                State::Failed(text) => refuse!(BAD_GATEWAY, "{text}"),
                State::Outdated => cluster.renew(bay.id).await?,
                State::Waiting(text) => {
                    if start.elapsed() > TIME_TO_TELL && text != told {
                        progress(text.clone());
                        told = text;
                    }
                    failing = None;
                }
                State::Failing(text) => {
                    if failing.get_or_insert_with(Instant::now).elapsed() > TIME_TO_RECOVER {
                        refuse!(BAD_GATEWAY, "{text}");
                    }
                }
            }
            if start.elapsed() > TIME_TO_GET_POD {
                refuse!(GATEWAY_TIMEOUT, "The bay's pod doesn't run. {told}");
            }
            sleep(TIME_TO_LOOK / 2).await;
        }
    }

    /// Suspends or stops bays that nobody has used for as long as their owner's limits say, or those of the owner's team or of everyone.
    pub async fn stop_unused(&self) {
        loop {
            sleep(TIME_TO_LOOK_FOR_UNUSED).await;
            if let Err(error) = self.stop_unused_now().await {
                log::error!("Couldn't stop bays that nobody uses: {}", error.text());
            }
        }
    }

    async fn stop_unused_now(&self) -> Result<()> {
        for row in self.unused().await? {
            self.stop_if_unused(&row).await?;
        }
        Ok(())
    }

    async fn unused(&self) -> Result<Vec<Row>> {
        let mut tx = self.db.begin().await?;
        let select = format!(
            "{SELECT} and (report->>'unused_since')::bigint + (
                 select coalesce(own.unused, of_team.unused, everyone.unused) from limits everyone
                 left join limits own on own.person = people.id left join limits of_team on of_team.team = people.team
                 where everyone.person is null and everyone.team is null
             ) <= extract(epoch from now())"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(select)).fetch_all(&mut *tx).await?)
    }

    async fn stop_if_unused(&self, row: &Row) -> Result<()> {
        if self.check_moving(row).is_err() {
            return Ok(());
        }
        let since = row.report.as_ref().and_then(|report| report.unused_since);
        let (Some(host), Some(since)) = (self.connected.get(&row.id).filter(|_| row.is_running()), since) else { return Ok(()) };
        // It may be used again by now.
        if let Err(error) = host.ask(&BayTask::StopUnused { since, suspend: self.can_suspend(row) })?.done(|_| ()).await {
            log::info!("The bay {} isn't stopped: {}", row.full_name(), error.text());
            return Ok(());
        }
        // Its host has told by now how the bay is.
        let is_suspended = self.find(row.owner, &row.name).await?.status() == Some(BayStatus::Suspended);
        self.note(&Actor::default(), if is_suspended { "bay.suspend" } else { "bay.stop" }, row, "Nobody used it").await
    }

    /// In a cluster, a bay may go on at another node, which has another processor.
    fn can_suspend(&self, row: &Row) -> bool {
        !row.is_container && self.cluster_of(row.host).is_none()
    }

    pub async fn suspend(&self, by: &Actor, row: &Row) -> Result<()> {
        if !self.can_suspend(row) {
            refuse!(BAD_REQUEST, "Bays can't be suspended here, but only stopped");
        }
        self.host(row)?.ask(&BayTask::Suspend)?.done(|_| ()).await?;
        self.note(by, "bay.suspend", row, "").await
    }

    /// Ends the pods of bays that have been stopped for a while, as someone may shut a bay down from inside. Also deletes what couldn't be
    /// deleted before.
    pub async fn look_after_cluster(&self) {
        let Some(InCluster { id, cluster, .. }) = &self.cluster else { return };
        let mut stopped: HashMap<String, Instant> = HashMap::new();
        loop {
            if let Err(error) = self.clear_host(*id).await {
                log::error!("Couldn't delete what is left of bays: {}", error.text());
            }
            if let Err(error) = self.park_stopped(cluster, &mut stopped).await {
                log::error!("Couldn't end the pods of stopped bays: {}", error.text());
            }
            sleep(TIME_TO_PARK / 5).await;
        }
    }

    async fn park_stopped(&self, cluster: &Cluster, stopped: &mut HashMap<String, Instant>) -> Result<()> {
        let is_stopped =
            |row: &Row| self.cluster_of(row.host).is_some() && !row.is_parked && !row.is_running() && self.connected.get(&row.id).is_some();
        let rows: Vec<_> = self.rows(None).await?.into_iter().filter(is_stopped).collect();
        stopped.retain(|id, _| rows.iter().any(|row| row.id == *id));
        for row in rows {
            if stopped.entry(row.id.clone()).or_insert_with(Instant::now).elapsed() < TIME_TO_PARK {
                continue;
            }
            let turn = self.turn(&row.id);
            // Whoever has it is about to use the bay.
            let Ok(_turn) = turn.try_lock() else { continue };
            let row = self.find(row.owner, &row.name).await?;
            if is_stopped(&row) {
                self.park(cluster, &row).await?;
            }
        }
        Ok(())
    }

    async fn park(&self, cluster: &Cluster, row: &Row) -> Result<()> {
        self.set_parked(row, true).await?;
        cluster.park(&row.id).await?;
        self.connected.end(&row.id);
        Ok(())
    }

    /// The host of the machine that the bay is on.
    fn machine(&self, row: &Row) -> Result<Peer> {
        let Some(host) = self.hosts.get(&row.host) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay's host {} isn't connected", row.host_name);
        };
        Ok(host)
    }

    /// Which types of bays there can be.
    pub fn types(&self) -> &[BayType] {
        self.cluster.as_ref().map_or(&[BayType::Vm], |cluster| &cluster.cluster.settings.types)
    }

    /// Which backups are made and kept, if any are.
    pub fn backup_rules(&self) -> Option<BackupRules> {
        let Backups { store, hours, number, days } = &self.backups;
        let has_some = self.cluster.as_ref().map_or(store.is_some(), |cluster| cluster.cluster.settings.snapshots.is_some());
        has_some.then_some(BackupRules { every: *hours as u32, kept: *number as u32, kept_of_deleted: *days as u32 })
    }

    /// The sizes that a new bay can have, on the largest host that would get it.
    pub async fn sizes(&self) -> Result<Option<Sizes>> {
        let mut tx = self.db.begin().await?;
        let open: Vec<(i64,)> = sqlx::query_as("select id from hosts where is_open and (is_cluster or $1)")
            .bind(self.cluster.is_none())
            .fetch_all(&mut *tx)
            .await?;
        let connected = open.into_iter().map(|(id,)| id).filter(|id| self.is_connected(*id));
        let largest = connected.filter_map(|id| Some((id, self.most(id)?))).max_by_key(|(_, most)| most.memory);
        Ok(largest.and_then(|(host, most)| Some(Sizes { usual: size(self.usual(host, NewSize::default()), most).ok()?, most })))
    }

    /// Checks that the bay can be made, and takes its name.
    pub async fn begin(&self, by: &Actor, owner: Owner, new: NewBay, origin: Origin) -> Result<Creation> {
        check_name(&new.name)?;
        let types = self.types();
        if !types.contains(&new.bay_type) {
            match new.bay_type {
                BayType::Container => refuse!(BAD_REQUEST, "This server has no bays that are containers. Use --type vm"),
                BayType::Vm => refuse!(BAD_REQUEST, "This server has no bays that are VMs. Use --type container"),
            }
        }
        let (id, token) = (secrets::id()?, secrets::token("bay")?);
        let mut tx = self.db.begin().await?;
        let hosts = self.hosts_with_room(&mut tx).await?;
        sqlx::query("select from people where id = $1 for share").bind(owner.id).execute(&mut *tx).await?;
        // Which node a bay is on is for the cluster to say.
        let cluster = self.cluster.as_ref().map(|cluster| cluster.id);
        let roomiest = |architecture: Option<&String>| {
            let fits =
                |host: &&HostWithRoom| host.is_open && (architecture.is_none() || self.architecture(host.id).as_ref() == architecture);
            hosts.iter().find(fits).map(|host| host.id)
        };
        let host = match &origin {
            Origin::Template(_) => cluster.or_else(|| roomiest(None)),
            Origin::Backup(backup) if backup.is_snapshot() => cluster,
            Origin::Backup(backup) => roomiest(backup.architecture.as_ref()),
        };
        let Some(host) = host else { refuse!(SERVICE_UNAVAILABLE, "No host is connected that could have the bay") };
        let size = size(self.usual(host, new.size), self.most(host).context("The host was connected")?)?;
        limits::check(&mut tx, owner.id, &id, None, size).await?;
        let added = sqlx::query(
            "insert into bays (id, owner, host, name, state, token, memory, processors, disk, is_container, template)
             values ($1, $2, $3, $4, 'creating', $5, $6, $7, $8, $9, $10)
             on conflict do nothing",
        )
        .bind(&id)
        .bind(owner.id)
        .bind(host)
        .bind(&new.name)
        .bind(secrets::hash(&token))
        .bind(size.memory as i64)
        .bind(i16::from(size.processors))
        .bind(size.disk.map(|disk| disk as i64))
        .bind(new.bay_type == BayType::Container)
        .bind(origin.template())
        .execute(&mut *tx)
        .await?;
        if added.rows_affected() == 0 {
            refuse!(CONFLICT, "There is already a bay named {}", new.name);
        }
        tx.commit().await?;
        Ok(Creation { id, token, host, size, by: by.clone(), owner, new, origin })
    }

    /// The connected machines, that with the most memory first that isn't promised to bays. Until the transaction ends, bays are given to
    /// no other, and no host is removed.
    async fn hosts_with_room(&self, tx: &mut Transaction) -> Result<Vec<HostWithRoom>> {
        sqlx::query("select from hosts order by id for update").execute(&mut **tx).await?;
        let rows: Vec<(i64, String, bool, i64)> = sqlx::query_as(
            "select id, name, is_open, coalesce((select sum(memory) from bays where host = hosts.id), 0)::bigint from hosts
             where not is_cluster",
        )
        .fetch_all(&mut **tx)
        .await?;
        let machines = self.machines.lock().unwrap();
        let mut hosts: Vec<_> = rows
            .into_iter()
            .filter(|(id, ..)| self.hosts.get(id).is_some())
            .filter_map(|(id, name, is_open, promised)| {
                Some((machines.get(&id)?.memory as i64 - promised, HostWithRoom { id, name, is_open }))
            })
            .collect();
        hosts.sort_by_key(|(room, _)| -room);
        Ok(hosts.into_iter().map(|(_, host)| host).collect())
    }

    fn architecture(&self, host: i64) -> Option<String> {
        self.machines.lock().unwrap().get(&host).map(|machine| machine.architecture.clone())
    }

    /// What is wanted, with what a cluster's bays get unless someone says otherwise.
    fn usual(&self, host: i64, size: NewSize) -> NewSize {
        NewSize { disk: size.disk.or_else(|| Some(self.cluster_of(host)?.settings.disk)), ..size }
    }

    /// The most that a bay on this host can have.
    fn most(&self, host: i64) -> Option<Size> {
        if let Some(cluster) = self.cluster_of(host) {
            let Settings { most_memory, most_processors, most_disk, .. } = cluster.settings;
            return Some(Size { memory: most_memory, processors: most_processors.min(MOST_PROCESSORS), disk: Some(most_disk) });
        }
        let machine = self.machines.lock().unwrap().get(&host).filter(|_| self.is_connected(host))?.clone();
        let processors = u8::try_from(machine.processors).unwrap_or(u8::MAX).min(MOST_PROCESSORS);
        Some(Size { memory: machine.memory, processors, disk: machine.disk })
    }

    /// Makes the bay, or leaves nothing of it.
    pub async fn create(&self, creation: Creation, mut progress: impl FnMut(String) + Send) -> Result<()> {
        let result = self.make(&creation, &mut progress).await;
        let state = if result.is_ok() { "made" } else { "removing" };
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = $1 where id = $2").bind(state).bind(&creation.id).execute(&mut *tx).await?;
        if result.is_ok() {
            let Creation { by, owner, new, origin, .. } = &creation;
            let kind = if new.bay_type == BayType::Vm { "A VM" } else { "A container" };
            let (action, details) = match origin {
                Origin::Template(source) => ("bay.create", format!("{kind} from {}", source.name)),
                Origin::Backup(backup) => ("bay.restore", format!("From the backup {} of {}", backup.id(), backup.full_name())),
            };
            note(&mut tx, by, action, &format!("{}/{}", owner.name, new.name), &details).await?;
        }
        tx.commit().await?;
        if result.is_err() {
            self.clear(&creation.id, creation.host).await?;
        }
        self.changed(creation.owner.id);
        result
    }

    async fn make(&self, creation: &Creation, progress: &mut (impl FnMut(String) + Send)) -> Result<()> {
        let Creation { id, token, host, size, owner, new, origin, .. } = creation;
        let user = &owner.name;
        let mut files = None;
        let bay = if let Some(cluster) = self.cluster_of(*host) {
            let wanted = Wanted { id, name: &new.name, owner: user, bay_type: new.bay_type, size: *size };
            let source = match origin {
                Origin::Template(source) => source,
                Origin::Backup(backup) => {
                    cluster.add(&wanted, token, Some(backup.id())).await?;
                    // Which tells what is on the volume.
                    let bay = self.wait_for_pod(cluster, &wanted, progress).await?;
                    return bay.ask(&BayTask::Report)?.done(|_| ()).await;
                }
            };
            cluster.add(&wanted, token, None).await?;
            // The pod starts in the meantime.
            let templates = self.prepare_template(new.bay_type, source, progress).await?;
            let bay = self.wait_for_pod(cluster, &wanted, progress).await?;
            if let Some(templates) = templates {
                files = Some(self.send_template(&templates, new.bay_type, &source.image, id)?);
            }
            bay
        } else {
            let Some(host) = self.hosts.get(host) else { refuse!(SERVICE_UNAVAILABLE, "The host for the bay isn't connected any more") };
            if let Origin::Template(source) = origin {
                host.ask(&prepare(source))?.done(&mut *progress).await?;
            }
            host.ask(&HostTask::Add { id: id.clone(), token: token.clone(), size: *size })?.done(|_| ()).await?;
            let Ok(bay) = timeout(TIME_TO_DIAL, self.connected.wait(id)).await else {
                refuse!(BAD_GATEWAY, "The bay's process on the host didn't connect. The host's log may say why");
            };
            bay
        };
        let source = match origin {
            Origin::Template(source) => source,
            Origin::Backup(backup) => return self.load(backup, &bay, (id, &new.name, *size), progress).await,
        };
        let create = BayTask::Create { name: new.name.clone(), template: source.image.clone(), size: *size, user: user.clone(), files };
        bay.ask(&create)?.done(progress).await
    }

    /// Has the cluster's host for templates prepare one. None if there is no such host at the moment, so that the bay's has to do it.
    async fn prepare_template(
        &self,
        bay_type: BayType,
        source: &Source,
        progress: &mut (impl FnMut(String) + Send),
    ) -> Result<Option<Peer>> {
        // It may have been started with the server just now.
        let Ok(host) = timeout(TIME_TO_CONNECT, self.templates.wait(&bay_type)).await else {
            if source.login.is_some() {
                refuse!(SERVICE_UNAVAILABLE, "The pod that prepares templates isn't connected, and no other gets the login for this one");
            }
            log::warn!("The pod that prepares templates isn't connected, so a bay prepares its own");
            return Ok(None);
        };
        host.ask(&prepare(source))?.done(progress).await?;
        Ok(Some(host))
    }

    /// Has it send the template to a bay, which gets it by the connection with this ID.
    fn send_template(&self, host: &Peer, bay_type: BayType, template: &str, bay: &str) -> Result<String> {
        let (from, sender) = self.expect(Dialler::Templates(bay_type))?;
        let (to, receiver) = self.expect(Dialler::Bay(bay.to_owned()))?;
        let sent = host.ask(&HostTask::Send { template: template.to_owned(), connection: from })?;
        tokio::spawn(async move {
            if let Ok(Ok((sender, receiver))) = timeout(TIME_TO_CONNECT, async { tokio::try_join!(sender, receiver) }).await {
                join(sender, receiver).await;
            }
            if let Err(error) = sent.done(|_| ()).await {
                log::error!("A bay didn't get its template: {}", error.text());
            }
        });
        Ok(to)
    }

    /// Has the host delete what it has of a bay that is to be removed. If the host isn't connected, that is done once it is.
    async fn clear(&self, id: &str, host: i64) -> Result<()> {
        self.connected.end(&id.to_owned());
        if let Some(cluster) = self.cluster_of(host) {
            cluster.remove(id).await?;
        } else {
            let Some(host) = self.hosts.get(&host) else { return Ok(()) };
            host.ask(&HostTask::Remove { id: id.to_owned() })?.done(|_| ()).await?;
        }
        self.turns.lock().unwrap().remove(id);
        let mut tx = self.db.begin().await?;
        sqlx::query("delete from bays where id = $1 and state = 'removing'").bind(id).execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }

    /// Does so for all that such a host missed.
    pub async fn clear_host(&self, host: i64) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let bays: Vec<(String,)> =
            sqlx::query_as("select id from bays where host = $1 and state = 'removing'").bind(host).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        for (id,) in bays {
            self.clear(&id, host).await?;
        }
        Ok(())
    }

    async fn note(&self, by: &Actor, action: &str, row: &Row, details: &str) -> Result<()> {
        let mut tx = self.db.begin().await?;
        note(&mut tx, by, action, &row.full_name(), details).await?;
        Ok(tx.commit().await?)
    }

    pub async fn remove(&self, by: &Actor, row: &Row) -> Result<()> {
        self.check_moving(row)?;
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = 'removing' where id = $1").bind(&row.id).execute(&mut *tx).await?;
        note(&mut tx, by, "bay.remove", &row.full_name(), "").await?;
        tx.commit().await?;
        self.changed(row.owner);
        self.clear(&row.id, row.host).await
    }

    pub async fn start(&self, by: &Actor, row: &Row, mut progress: impl FnMut(String) + Send) -> Result<()> {
        self.reach(row, &mut progress).await?.ask(&BayTask::Start)?.done(progress).await?;
        self.note(by, "bay.start", row, "").await
    }

    pub async fn stop(&self, by: &Actor, row: &Row) -> Result<()> {
        self.stop_now(row).await?;
        self.note(by, "bay.stop", row, "").await
    }

    async fn stop_now(&self, row: &Row) -> Result<()> {
        let Some(cluster) = self.cluster_of(row.host) else { return self.host(row)?.ask(&BayTask::Stop)?.done(|_| ()).await };
        let turn = self.turn(&row.id);
        let _turn = turn.lock().await;
        let row = self.find(row.owner, &row.name).await?;
        if row.is_parked {
            return Ok(());
        }
        // Without it, the pod stops the bay itself when it ends.
        if let Some(host) = self.connected.get(&row.id) {
            host.ask(&BayTask::Stop)?.done(|_| ()).await?;
        }
        self.park(cluster, &row).await
    }

    pub async fn rebuild(&self, by: &Actor, row: &Row, source: Source, mut progress: impl FnMut(String) + Send) -> Result<()> {
        let bay = self.reach(row, &mut progress).await?;
        let mut files = None;
        if self.cluster_of(row.host).is_none() {
            self.machine(row)?.ask(&prepare(&source))?.done(&mut progress).await?;
        } else if let Some(host) = self.prepare_template(row.bay_type(), &source, &mut progress).await? {
            files = Some(self.send_template(&host, row.bay_type(), &source.image, &row.id)?);
        }
        bay.ask(&BayTask::Rebuild { template: Some(source.image), files })?.done(progress).await?;
        let mut tx = self.db.begin().await?;
        let changed = sqlx::query("update bays set template = $1 where id = $2 and state = 'made'")
            .bind(&source.name)
            .bind(&row.id)
            .execute(&mut *tx)
            .await?;
        if changed.rows_affected() == 0 {
            refuse!(CONFLICT, "The bay was moved to another host or removed meanwhile, and wasn't rebuilt");
        }
        note(&mut tx, by, "bay.rebuild", &row.full_name(), &format!("From {}", source.name)).await?;
        tx.commit().await?;
        self.changed(row.owner);
        Ok(())
    }

    /// The bay as it is after that.
    pub async fn resize(&self, by: &Actor, row: &Row, new: NewSize) -> Result<Bay> {
        let Some(most) = self.most(row.host) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay's host {} isn't connected", row.host_name);
        };
        let now = row.wanted().size;
        let new = NewSize {
            memory: Some(new.memory.unwrap_or(now.memory)),
            processors: Some(new.processors.unwrap_or(now.processors)),
            disk: new.disk.or(now.disk),
        };
        let size = size(new, most)?;
        if let Some(cluster) = self.cluster_of(row.host) {
            if size.disk < now.disk {
                refuse!(BAD_REQUEST, "The bay's volume can't get smaller");
            }
            self.set_size(by, row, Some(now), size).await?;
            if size.disk > now.disk
                && let Err(error) = cluster.grow(&Wanted { size, ..row.wanted() }).await
            {
                self.set_size(&Actor::default(), row, None, now).await?;
                return Err(error.into());
            }
        } else {
            let (bay, machine) = (self.host(row)?, self.machine(row)?);
            self.set_size(by, row, Some(now), size).await?;
            let resize = async {
                machine.ask(&HostTask::Resize { id: row.id.clone(), size })?.done(|_| ()).await?;
                bay.ask(&BayTask::Resize(new))?.done(|_| ()).await
            };
            if let Err(error) = resize.await {
                self.set_size(&Actor::default(), row, None, now).await?;
                return Err(error);
            }
        }
        self.changed(row.owner);
        let row = self.find(row.owner, &row.name).await?;
        let Some(bay) = self.bay(&row) else { refuse!(BAD_GATEWAY, "The bay's host said nothing of it") };
        Ok(bay)
    }

    /// Keeps a new size, if the owner's limits allow it. They aren't looked at if no old one is given.
    async fn set_size(&self, by: &Actor, row: &Row, old: Option<Size>, new: Size) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("select from hosts order by id for update").execute(&mut *tx).await?;
        if old.is_some() {
            limits::check(&mut tx, row.owner, &row.id, old, new).await?;
        }
        sqlx::query("update bays set memory = $1, processors = $2, disk = $3 where id = $4")
            .bind(new.memory as i64)
            .bind(i16::from(new.processors))
            .bind(new.disk.map(|disk| disk as i64))
            .bind(&row.id)
            .execute(&mut *tx)
            .await?;
        note(&mut tx, by, "bay.resize", &row.full_name(), &describe(new)).await?;
        Ok(tx.commit().await?)
    }

    /// A connection to the bay, dialled by its host.
    pub async fn connect(&self, by: &Caller, row: &Row, mut progress: impl FnMut(String) + Send) -> Result<WebSocket> {
        if self.is_to_note(by.session, &row.id) {
            self.note(&by.actor(), "bay.connect", row, "").await?;
        }
        let host = self.reach(row, &mut progress).await?;
        let (connection, dialled) = self.expect(Dialler::Bay(row.id.clone()))?;
        let answers = host.ask(&BayTask::Connect { connection })?;
        tokio::select! {
            Ok(socket) = dialled => return Ok(socket),
            result = answers.done(|_| ()) => result?,
            () = sleep(TIME_TO_CONNECT) => {}
        }
        refuse!(BAD_GATEWAY, "The bay's host didn't connect")
    }

    fn is_to_note(&self, session: i64, bay: &str) -> bool {
        let mut noted = self.noted.lock().unwrap();
        noted.retain(|_, last| last.elapsed() < TIME_TO_NOTE);
        noted.insert((session, bay.to_owned()), Instant::now()).is_none()
    }

    /// The ID of a connection for this host to dial for, and what gets it then.
    fn expect(&self, dialler: Dialler) -> Result<(String, oneshot::Receiver<WebSocket>)> {
        let id = secrets::token("connection")?;
        let (sender, receiver) = oneshot::channel();
        let mut awaited = self.awaited.lock().unwrap();
        // Those for which nobody waits any more.
        awaited.retain(|_, (_, sender)| !sender.is_closed());
        awaited.insert(id.clone(), (dialler, sender));
        Ok((id, receiver))
    }

    /// Whom the connection is for that this host has dialled.
    pub fn awaited(&self, connection: &str, dialler: &Dialler) -> Result<oneshot::Sender<WebSocket>> {
        let mut awaited = self.awaited.lock().unwrap();
        if awaited.get(connection).is_none_or(|(wanted, _)| wanted != dialler) {
            refuse!(NOT_FOUND, "Nobody waits for this connection");
        }
        let (_, sender) = awaited.remove(connection).unwrap();
        Ok(sender)
    }
}

fn prepare(source: &Source) -> HostTask {
    HostTask::Prepare { template: source.image.clone(), login: source.login.clone() }
}

/// What a bay gets where it can have at most that.
fn size(wanted: NewSize, most: Size) -> Result<Size> {
    let memory = wanted.memory.unwrap_or(USUAL_SIZE.memory.min(most.memory / 2));
    let processors = wanted.processors.unwrap_or(USUAL_SIZE.processors.min(most.processors));
    if memory > most.memory {
        refuse!(BAD_REQUEST, "A bay can have only {} GB of memory there", gigabytes(most.memory));
    }
    if memory < LEAST_MEMORY {
        refuse!(BAD_REQUEST, "A bay needs at least {} GB of memory", gigabytes(LEAST_MEMORY));
    }
    if processors == 0 || processors > most.processors {
        refuse!(BAD_REQUEST, "A bay can have 1 to {} processors there", most.processors);
    }
    let disk = wanted.disk.or(USUAL_SIZE.disk.min(most.disk.map(|most| most / 2)));
    if let Some((wanted, most)) = disk.zip(most.disk).filter(|(wanted, most)| wanted > most) {
        refuse!(BAD_REQUEST, "A bay can have only {} GB of disk there, not {}", most >> 30, wanted >> 30);
    }
    if disk.is_some_and(|disk| disk < LEAST_DISK) {
        refuse!(BAD_REQUEST, "A bay needs at least {} GB of disk", LEAST_DISK >> 30);
    }
    Ok(Size { memory, processors, disk })
}

fn describe(size: Size) -> String {
    let disk = size.disk.map(|disk| format!(", {} GB of disk", gigabytes(disk))).unwrap_or_default();
    format!("{} GB of memory, {} processors{disk}", gigabytes(size.memory), size.processors)
}

/// A bay's name is its host name too.
fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        refuse!(BAD_REQUEST, "A bay's name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
    }
    Ok(())
}
