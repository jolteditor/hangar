//! Whose bays there are, and on which host. What a bay is, its host knows best, and tells.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::ws::WebSocket;
use hangar_link::host::{BayTask, HostTask, Machine, Report};
use hangar_types::api::{Everything, NewBay, NewSize, OwnedBay};
use hangar_types::{Bay, BayStatus, BayType, EnvironmentStatus, Size};
use sqlx::FromRow;
use sqlx::types::Json;
use tokio::sync::{broadcast, oneshot};
use tokio::time::{sleep, timeout};

use crate::db::Db;
use crate::error::{Result, refuse};
use crate::hub::{Peer, Peers};
use crate::people::Caller;
use crate::secrets;

/// What a VM gets if nobody says, unless its host has less. It takes only as much memory as it uses.
const USUAL_SIZE: Size = Size { memory: 4 << 30, processors: 4 };
const LEAST_MEMORY: u64 = 512 << 20;

/// How long the host of a new bay may take to dial.
const TIME_TO_DIAL: Duration = Duration::from_secs(60);

/// How long the host of a bay may take to dial for a connection, which it does before it starts the bay.
const TIME_TO_CONNECT: Duration = Duration::from_secs(20);

/// How long a list waits for bays that don't answer.
const TIME_TO_REPORT: Duration = Duration::from_secs(2);

pub struct Bays {
    db: Db,
    /// The hosts of machines.
    pub hosts: Peers<i64>,
    machines: Mutex<HashMap<i64, Machine>>,
    /// The hosts of bays.
    pub connected: Peers<String>,
    /// Connections that hosts of bays were asked to dial for: the bay, and who waits.
    awaited: Mutex<HashMap<String, (String, oneshot::Sender<WebSocket>)>>,
    /// Tells of people some of whose bays have changed.
    changed: broadcast::Sender<i64>,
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
}

const SELECT: &str = "select bays.id, host, hosts.name as host_name, owner, people.name as owner_name, bays.name, report
    from bays join people on people.id = owner join hosts on hosts.id = host where state = 'made'";

/// A bay that is being made. Its name is taken.
pub struct Creation {
    id: String,
    token: String,
    host: i64,
    size: Size,
    owner: i64,
    user: String,
    new: NewBay,
}

impl Bays {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            hosts: Peers::default(),
            machines: Mutex::default(),
            connected: Peers::default(),
            awaited: Mutex::default(),
            changed: broadcast::channel(256).0,
        }
    }

    /// Gives up the bays that were being made when the server ended.
    pub async fn tidy(&self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = 'removing' where state = 'creating'").execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }

    pub fn describe(&self, host: i64, machine: Machine) {
        self.machines.lock().unwrap().insert(host, machine);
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
        let changed = sqlx::query("update bays set report = $1 where id = $2 and report is distinct from $1")
            .bind(Json(report))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if changed.rows_affected() > 0 {
            self.changed(owner);
        }
        Ok(())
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

    pub async fn all(&self) -> Result<Vec<OwnedBay>> {
        let rows = self.rows(None).await?;
        let owned = |row: Row| {
            let bay = self.bay(&row)?;
            Some(OwnedBay { owner: row.owner_name, host: row.host_name, bay })
        };
        Ok(rows.into_iter().filter_map(owned).collect())
    }

    fn bay(&self, row: &Row) -> Option<Bay> {
        let mut bay = row.report.as_ref()?.bay.clone()?;
        // The bay's host is confined as someone may have broken into it, so it can't say that it is another one.
        bay.name = row.name.clone();
        if self.connected.get(&row.id).is_none() {
            bay.status = BayStatus::Unavailable;
        }
        Some(bay)
    }

    fn host(&self, row: &Row) -> Result<Peer> {
        let Some(host) = self.connected.get(&row.id) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay {} can't be reached, as its host {} isn't connected", row.name, row.host_name);
        };
        Ok(host)
    }

    /// The host of the machine that the bay is on.
    fn machine(&self, row: &Row) -> Result<Peer> {
        let Some(host) = self.hosts.get(&row.host) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay's host {} isn't connected", row.host_name);
        };
        Ok(host)
    }

    /// Checks that the bay can be made, and takes its name.
    pub async fn begin(&self, caller: &Caller, new: NewBay) -> Result<Creation> {
        check_name(&new.name)?;
        if new.bay_type != BayType::Vm {
            refuse!(BAD_REQUEST, "This server has only bays that are VMs, as with a container, one could take over the host");
        }
        let (id, token) = (secrets::id()?, secrets::token("bay")?);
        let mut tx = self.db.begin().await?;
        // Has bays be given to hosts one after another, and nobody remove the person or the host now.
        sqlx::query("select from hosts order by id for update").execute(&mut *tx).await?;
        sqlx::query("select from people where id = $1 for share").bind(caller.id).execute(&mut *tx).await?;
        let promised: Vec<(i64, i64)> =
            sqlx::query_as("select host, sum(memory)::bigint from bays group by host").fetch_all(&mut *tx).await?;
        let promised: HashMap<_, _> = promised.into_iter().collect();
        let Some((host, machine)) = self.roomiest(&promised) else {
            refuse!(SERVICE_UNAVAILABLE, "No host is connected that could have the bay");
        };
        let size = size(new.size, &machine)?;
        let added = sqlx::query(
            "insert into bays (id, owner, host, name, state, token, memory) values ($1, $2, $3, $4, 'creating', $5, $6) on conflict do nothing",
        )
        .bind(&id)
        .bind(caller.id)
        .bind(host)
        .bind(&new.name)
        .bind(secrets::hash(&token))
        .bind(size.memory as i64)
        .execute(&mut *tx)
        .await?;
        if added.rows_affected() == 0 {
            refuse!(CONFLICT, "There is already a bay named {}", new.name);
        }
        tx.commit().await?;
        Ok(Creation { id, token, host, size, owner: caller.id, user: caller.name.clone(), new })
    }

    /// The connected host with the most memory that isn't promised to bays.
    fn roomiest(&self, promised: &HashMap<i64, i64>) -> Option<(i64, Machine)> {
        let machines = self.machines.lock().unwrap();
        let hosts = self.hosts.ids().into_iter().filter_map(|id| Some((id, machines.get(&id)?.clone())));
        hosts.max_by_key(|(id, machine)| machine.memory as i64 - promised.get(id).unwrap_or(&0))
    }

    /// Makes the bay, or leaves nothing of it.
    pub async fn create(&self, creation: Creation, mut progress: impl FnMut(String)) -> Result<()> {
        let result = self.make(&creation, &mut progress).await;
        let state = if result.is_ok() { "made" } else { "removing" };
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = $1 where id = $2").bind(state).bind(&creation.id).execute(&mut *tx).await?;
        tx.commit().await?;
        if result.is_err() {
            self.clear(&creation.id, creation.host).await?;
        }
        self.changed(creation.owner);
        result
    }

    async fn make(&self, creation: &Creation, progress: &mut impl FnMut(String)) -> Result<()> {
        let Creation { id, token, host, size, user, new, .. } = creation;
        let Some(host) = self.hosts.get(host) else { refuse!(SERVICE_UNAVAILABLE, "The host for the bay isn't connected any more") };
        host.ask(&HostTask::Prepare { template: new.template.clone() })?.done(&mut *progress).await?;
        host.ask(&HostTask::Add { id: id.clone(), token: token.clone(), size: *size })?.done(|_| ()).await?;
        let Ok(bay) = timeout(TIME_TO_DIAL, self.connected.wait(id)).await else {
            refuse!(BAD_GATEWAY, "The bay's process on the host didn't connect. The host's log may say why");
        };
        let create = BayTask::Create { name: new.name.clone(), template: new.template.clone(), size: *size, user: user.clone() };
        bay.ask(&create)?.done(progress).await
    }

    /// Has the host delete what it has of a bay that is to be removed. If the host isn't connected, that is done once it is.
    async fn clear(&self, id: &str, host: i64) -> Result<()> {
        self.connected.end(&id.to_owned());
        let Some(host) = self.hosts.get(&host) else { return Ok(()) };
        host.ask(&HostTask::Remove { id: id.to_owned() })?.done(|_| ()).await?;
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

    pub async fn remove(&self, row: &Row) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = 'removing' where id = $1").bind(&row.id).execute(&mut *tx).await?;
        tx.commit().await?;
        self.changed(row.owner);
        self.clear(&row.id, row.host).await
    }

    pub async fn start(&self, row: &Row) -> Result<()> {
        self.host(row)?.ask(&BayTask::Start)?.done(|_| ()).await
    }

    pub async fn stop(&self, row: &Row) -> Result<()> {
        self.host(row)?.ask(&BayTask::Stop)?.done(|_| ()).await
    }

    pub async fn rebuild(&self, row: &Row, template: Option<String>, mut progress: impl FnMut(String)) -> Result<()> {
        let bay = self.host(row)?;
        if let Some(template) = template.clone().or_else(|| Some(self.bay(row)?.template)) {
            self.machine(row)?.ask(&HostTask::Prepare { template })?.done(&mut progress).await?;
        }
        bay.ask(&BayTask::Rebuild { template })?.done(progress).await
    }

    /// The bay as it is after that.
    pub async fn resize(&self, row: &Row, new: NewSize) -> Result<Bay> {
        let Some(machine) = self.machines.lock().unwrap().get(&row.host).cloned() else {
            refuse!(SERVICE_UNAVAILABLE, "The bay's host {} isn't connected", row.host_name);
        };
        let Some(now) = self.bay(row).and_then(|bay| bay.size) else { refuse!(CONFLICT, "The bay {} has no size", row.name) };
        let new = NewSize { memory: Some(new.memory.unwrap_or(now.memory)), processors: Some(new.processors.unwrap_or(now.processors)) };
        let size = size(new, &machine)?;
        let bay = self.host(row)?;
        self.machine(row)?.ask(&HostTask::Resize { id: row.id.clone(), size })?.done(|_| ()).await?;
        bay.ask(&BayTask::Resize(new))?.done(|_| ()).await?;
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set memory = $1 where id = $2").bind(size.memory as i64).bind(&row.id).execute(&mut *tx).await?;
        tx.commit().await?;
        let row = self.find(row.owner, &row.name).await?;
        let Some(bay) = self.bay(&row) else { refuse!(BAD_GATEWAY, "The bay's host said nothing of it") };
        Ok(bay)
    }

    /// A connection to the bay, dialled by its host.
    pub async fn connect(&self, row: &Row) -> Result<WebSocket> {
        let host = self.host(row)?;
        let connection = secrets::token("connection")?;
        let (sender, receiver) = oneshot::channel();
        self.awaited.lock().unwrap().insert(connection.clone(), (row.id.clone(), sender));
        let answers = host.ask(&BayTask::Connect { connection: connection.clone() })?;
        let failed = tokio::select! {
            Ok(socket) = receiver => return Ok(socket),
            result = answers.done(|_| ()) => result,
            () = sleep(TIME_TO_CONNECT) => Ok(()),
        };
        self.awaited.lock().unwrap().remove(&connection);
        failed?;
        refuse!(BAD_GATEWAY, "The bay's host didn't connect")
    }

    /// Whom the connection is for that the host of this bay has dialled.
    pub fn awaited(&self, connection: &str, bay: &str) -> Result<oneshot::Sender<WebSocket>> {
        let mut awaited = self.awaited.lock().unwrap();
        if awaited.get(connection).is_none_or(|(wanted, _)| wanted != bay) {
            refuse!(NOT_FOUND, "Nobody waits for this connection");
        }
        let (_, sender) = awaited.remove(connection).unwrap();
        Ok(sender)
    }
}

/// What a VM on this machine gets.
fn size(wanted: NewSize, machine: &Machine) -> Result<Size> {
    let most = u8::try_from(machine.processors).unwrap_or(u8::MAX).min(64);
    let memory = wanted.memory.unwrap_or(USUAL_SIZE.memory.min(machine.memory / 2));
    let processors = wanted.processors.unwrap_or(USUAL_SIZE.processors.min(most));
    if memory > machine.memory {
        refuse!(BAD_REQUEST, "The host has only {} MB of memory", machine.memory >> 20);
    }
    if memory < LEAST_MEMORY {
        refuse!(BAD_REQUEST, "A VM needs at least {} MB of memory", LEAST_MEMORY >> 20);
    }
    if processors == 0 || processors > most {
        refuse!(BAD_REQUEST, "A VM can have 1 to {most} processors on the host");
    }
    Ok(Size { memory, processors })
}

/// A bay's name is its host name too.
fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if name.is_empty() || name.len() > 40 || name.starts_with('-') || name.ends_with('-') || !name.bytes().all(is_plain) {
        refuse!(BAD_REQUEST, "A bay's name has up to 40 small letters, digits and '-', and doesn't start or end with '-'");
    }
    Ok(())
}
