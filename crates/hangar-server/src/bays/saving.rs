//! Backups of bays, and bays that are made from them.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt, stream};
use hangar_link::host::BayTask;
use hangar_types::api::{self, NewBay, NewSize};
use hangar_types::{BayType, Size};
use sqlx::FromRow;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

use super::{Bays, Claim, Creation, Dialler, Origin, Owner, Row, SELECT, TIME_TO_CONNECT, TIME_TO_LOOK_FOR_UNUSED, TIME_TO_TELL};
use crate::backups::{Store, Upload};
use crate::cluster::{Cluster, Snapshot};
use crate::error::{Error, Result, refuse};
use crate::hub::Peer;
use crate::record::{Actor, note};
use crate::secrets;

/// When it is tried again what failed.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(60 * 60);

/// How many bays are saved at the same time, so that something is left for those who work.
const AT_ONCE: usize = 2;

/// How long the cluster may take for a snapshot, which some send to other storage first, and how long that may go wrong.
const TIME_FOR_SNAPSHOT: Duration = Duration::from_secs(6 * 60 * 60);
const TIME_TO_RECOVER: Duration = Duration::from_secs(2 * 60);

/// How often it is looked how a snapshot is.
const TIME_TO_LOOK: Duration = Duration::from_secs(1);

/// The most bytes that are sent at once.
const MESSAGE: usize = 1 << 20;

#[derive(Clone, FromRow)]
pub struct Backup {
    id: String,
    owner: i64,
    owner_name: String,
    name: String,
    is_snapshot: bool,
    template: String,
    pub(super) architecture: Option<String>,
    memory: i64,
    processors: i16,
    disk: Option<i64>,
    is_container: bool,
    size: Option<i64>,
    created: i64,
}

const BACKUPS: &str = "select backups.id, owner, people.name as owner_name, backups.name, is_snapshot, template, architecture, memory,
        processors, disk, is_container, size, extract(epoch from backups.created)::bigint as created
    from backups join people on people.id = owner where state = 'made'";

impl Backup {
    pub(super) fn is_snapshot(&self) -> bool {
        self.is_snapshot
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn template(&self) -> &str {
        &self.template
    }

    pub(super) fn full_name(&self) -> String {
        format!("{}/{}", self.owner_name, self.name)
    }

    fn told(self) -> api::Backup {
        api::Backup {
            id: self.id,
            owner: self.owner_name,
            bay: self.name,
            template: self.template,
            created: self.created as u64,
            size: self.size.map(|size| size as u64),
        }
    }
}

impl Bays {
    /// The person's backups, or everyone's. The newest is the last.
    pub async fn backups(&self, owner: Option<i64>) -> Result<Vec<api::Backup>> {
        let mut tx = self.db.begin().await?;
        let select = format!("{BACKUPS} and ($1 is null or owner = $1) order by backups.created, backups.id");
        let backups: Vec<Backup> = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(owner).fetch_all(&mut *tx).await?;
        Ok(backups.into_iter().map(Backup::told).collect())
    }

    pub async fn find_backup(&self, owner: Option<i64>, id: &str) -> Result<Backup> {
        let mut tx = self.db.begin().await?;
        let select = format!("{BACKUPS} and ($1 is null or owner = $1) and backups.id = $2");
        let found = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(owner).bind(id).fetch_optional(&mut *tx).await?;
        let Some(backup) = found else { refuse!(NOT_FOUND, "There is no backup {id}") };
        Ok(backup)
    }

    pub async fn remove_backup(&self, by: &Actor, backup: &Backup) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update backups set state = 'removing' where id = $1 and state = 'made'").bind(&backup.id).execute(&mut *tx).await?;
        note(&mut tx, by, "backup.remove", &backup.full_name(), &format!("The backup {}", backup.id)).await?;
        tx.commit().await?;
        self.changed(backup.owner);
        self.delete(&backup.id, backup.is_snapshot).await
    }

    /// Checks that a bay can be made from the backup, and takes its name. It is for whom the backup belongs to.
    pub async fn begin_from(&self, by: &Actor, backup: Backup, name: Option<String>) -> Result<Creation> {
        let size = NewSize {
            memory: Some(backup.memory as u64),
            processors: u8::try_from(backup.processors).ok(),
            disk: backup.disk.map(|disk| disk as u64),
        };
        let new = NewBay {
            name: name.unwrap_or_else(|| backup.name.clone()),
            bay_type: if backup.is_container { BayType::Container } else { BayType::Vm },
            template: backup.template.clone(),
            size,
        };
        let owner = Owner { id: backup.owner, name: backup.owner_name.clone() };
        self.begin(by, owner, new, Origin::Backup(backup)).await
    }

    /// Makes a backup of the bay as it is now.
    pub async fn back_up(&self, by: &Actor, row: &Row, progress: impl FnMut(String) + Send) -> Result<()> {
        self.save(row, progress).await?;
        self.note(by, "bay.backup", row, "").await
    }

    async fn save(&self, row: &Row, mut progress: impl FnMut(String) + Send) -> Result<()> {
        self.check_moving(row)?;
        let Some(_claim) = Claim::new(&self.saving, &row.id) else {
            refuse!(CONFLICT, "A backup of the bay {} is being made already", row.name);
        };
        let cluster = self.cluster_of(row.host);
        let id = secrets::id()?;
        let begin = async |is_snapshot: bool| -> Result<()> {
            let mut tx = self.db.begin().await?;
            // What happens in the bay from now on isn't in the backup.
            sqlx::query("update bays set is_changed = $1 where id = $2").bind(row.is_running()).bind(&row.id).execute(&mut *tx).await?;
            sqlx::query(
                "insert into backups (id, owner, bay, name, state, is_snapshot, template, architecture, memory, processors, disk, is_container)
                 select $1, owner, id, name, 'making', $2, template, $3, memory, processors, disk, is_container from bays where id = $4",
            )
            .bind(&id)
            .bind(is_snapshot)
            .bind(self.architecture(row.host))
            .bind(&row.id)
            .execute(&mut *tx)
            .await?;
            Ok(tx.commit().await?)
        };
        let result = match (cluster, &self.backups.store) {
            (Some(cluster), _) if cluster.settings.snapshots.is_some() => {
                begin(true).await?;
                self.take_snapshot(cluster, row, &id, &mut progress).await.map(|()| None)
            }
            (None, Some(store)) => {
                let host = self.host(row)?;
                begin(false).await?;
                self.store(store, &host, row, &id, &mut progress).await.map(Some)
            }
            _ => refuse!(BAD_REQUEST, "This server keeps no backups of bays"),
        };
        let mut tx = self.db.begin().await?;
        match &result {
            Ok(size) => {
                sqlx::query("update backups set state = 'made', size = $1 where id = $2")
                    .bind(size.map(|size| size as i64))
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
            }
            Err(_) => {
                sqlx::query("update backups set state = 'removing' where id = $1").bind(&id).execute(&mut *tx).await?;
                sqlx::query("update bays set is_changed = true where id = $1").bind(&row.id).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        self.changed(row.owner);
        if result.is_err()
            && let Err(error) = self.delete(&id, cluster.is_some()).await
        {
            // That is tried again later.
            log::warn!("Couldn't delete what there is of the backup {id}: {}", error.text());
        }
        result.map(drop)
    }

    /// Has the bay's host send it, and writes it to the storage. Tells how large it is.
    async fn store(&self, store: &Store, host: &Peer, row: &Row, id: &str, progress: &mut (impl FnMut(String) + Send)) -> Result<u64> {
        let (connection, receiver) = self.expect(Dialler::Bay(row.id.clone()))?;
        let sent = host.ask(&BayTask::Send { connection, keep_running: true })?;
        let limit = row.wanted().size.disk;
        // The first is None if the host didn't dial, and the second whether all came. The host's answer says why not.
        let (written, sent) = tokio::join!(write(store, id, limit, receiver), sent.done(progress));
        match (written, sent) {
            (Ok(Some((upload, true))), Ok(())) => Ok(upload.finish().await?),
            (written, sent) => {
                if let Ok(Some((upload, _))) = written {
                    upload.give_up().await;
                } else {
                    written?;
                }
                sent?;
                refuse!(BAD_GATEWAY, "The connection to the bay's host was lost");
            }
        }
    }

    async fn take_snapshot(&self, cluster: &Cluster, row: &Row, id: &str, progress: &mut (impl FnMut(String) + Send)) -> Result<()> {
        if let Some(host) = self.connected.get(&row.id).filter(|_| row.is_running())
            && let Err(error) = host.ask(&BayTask::Sync)?.done(|_| ()).await
        {
            log::warn!("The snapshot of the bay {} may lack what was written last: {}", row.full_name(), error.text());
        }
        cluster.take_snapshot(&row.id, id).await?;
        progress("Waiting for the snapshot of the bay's volume".into());
        let (start, mut failing) = (Instant::now(), None);
        loop {
            match cluster.snapshot(id).await? {
                Snapshot::Ready => return Ok(()),
                Snapshot::Waiting => failing = None,
                Snapshot::Failing(text) => {
                    if failing.get_or_insert_with(Instant::now).elapsed() > TIME_TO_RECOVER {
                        refuse!(BAD_GATEWAY, "The cluster can't make a snapshot of the bay's volume: {text}");
                    }
                }
            }
            if start.elapsed() > TIME_FOR_SNAPSHOT {
                refuse!(GATEWAY_TIMEOUT, "The cluster takes too long for a snapshot of the bay's volume");
            }
            sleep(TIME_TO_LOOK).await;
        }
    }

    /// Has the host of a new bay make it from what is in the storage.
    pub(super) async fn load(
        &self,
        backup: &Backup,
        host: &Peer,
        (id, name, size): (&str, &str, Size),
        progress: &mut (impl FnMut(String) + Send),
    ) -> Result<()> {
        let Some(store) = &self.backups.store else { refuse!(BAD_REQUEST, "This server has no storage for backups any more") };
        let bytes = store.read(&backup.id).await.map_err(|error| Error::new(axum::http::StatusCode::BAD_GATEWAY, format!("{error:#}")))?;
        let (connection, receiver) = self.expect(Dialler::Bay(id.to_owned()))?;
        let received = host.ask(&BayTask::Receive { connection, name: name.to_owned(), size })?;
        let total = backup.size.unwrap_or_default().max(1) as u64;
        let (sent, received) = tokio::join!(send(bytes, total, receiver, progress), received.done(|_| ()));
        sent?;
        received
    }

    /// Deletes the files of a backup that is to be removed, and then forgets it.
    async fn delete(&self, id: &str, is_snapshot: bool) -> Result<()> {
        match (is_snapshot, &self.cluster, &self.backups.store) {
            (true, Some(cluster), _) => cluster.cluster.remove_snapshot(id).await?,
            (false, _, Some(store)) => store.remove(id).await?,
            // It isn't there to be asked. It may be again.
            _ => return Ok(()),
        }
        let mut tx = self.db.begin().await?;
        sqlx::query("delete from backups where id = $1 and state = 'removing'").bind(id).execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }

    /// Makes backups of bays when it is time for them, and deletes old ones.
    pub async fn look_after_backups(&self) {
        if let Some(store) = &self.backups.store
            && let Err(error) = store.check().await
        {
            log::error!("Backups can't be written: {error:#}");
        }
        let mut failed = HashMap::new();
        loop {
            if let Err(error) = self.look_after_backups_once(&mut failed).await {
                log::error!("Couldn't look after backups: {}", error.text());
            }
            sleep(TIME_TO_LOOK_FOR_UNUSED).await;
        }
    }

    /// `failed` has when that was, by the ID of the bay or the backup.
    async fn look_after_backups_once(&self, failed: &mut HashMap<String, Instant>) -> Result<()> {
        failed.retain(|_, at| at.elapsed() < TIME_TO_TRY_AGAIN);
        let due: Vec<_> = self.due().await?.into_iter().filter(|row| !failed.contains_key(&row.id)).collect();
        let saved = stream::iter(due).map(|row| async move { (self.save(&row, |_| ()).await, row) }).buffer_unordered(AT_ONCE);
        let results: Vec<_> = saved.collect().await;
        for (result, row) in results {
            if let Err(error) = result {
                log::warn!("There is no new backup of the bay {}: {}", row.full_name(), error.text());
                failed.insert(row.id, Instant::now());
            }
        }
        for (id, is_snapshot) in self.old_backups().await? {
            if failed.contains_key(&id) {
                continue;
            }
            if let Err(error) = self.delete(&id, is_snapshot).await {
                log::error!("The backup {id} couldn't be deleted: {}", error.text());
                failed.insert(id, Instant::now());
            }
        }
        Ok(())
    }

    /// Bays that have run since their last backup, if that is long enough ago. Those whose host isn't there have to wait.
    async fn due(&self) -> Result<Vec<Row>> {
        let has_snapshots = self.cluster.as_ref().is_some_and(|cluster| cluster.cluster.settings.snapshots.is_some());
        let mut tx = self.db.begin().await?;
        let select = format!(
            "{SELECT} and is_changed and bays.created < now() - make_interval(hours => $1) and not exists (
                 select from backups where bay = bays.id and state <> 'removing' and created > now() - make_interval(hours => $1)
             )"
        );
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(self.backups.hours).fetch_all(&mut *tx).await?;
        let can_be_saved = |row: &Row| match self.cluster_of(row.host) {
            Some(_) => has_snapshots,
            None => self.backups.store.is_some() && self.connected.get(&row.id).is_some(),
        };
        Ok(rows.into_iter().filter(can_be_saved).collect())
    }

    /// Finds backups that aren't kept any longer, and those that are left from before.
    async fn old_backups(&self) -> Result<Vec<(String, bool)>> {
        let mut tx = self.db.begin().await?;
        sqlx::query(
            "update backups set orphaned = now() where orphaned is null
                 and not exists (select from bays where bays.id = backups.bay and bays.state <> 'removing')",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update backups set state = 'removing' where state = 'made' and (
                 owner is null or orphaned <= now() - make_interval(days => $1) or $2 <= (
                     select count(*) from backups newer
                     where newer.bay = backups.bay and newer.state = 'made' and newer.created > backups.created
                 )
             )",
        )
        .bind(self.backups.days)
        .bind(self.backups.number)
        .execute(&mut *tx)
        .await?;
        let old = sqlx::query_as("select id, is_snapshot from backups where state = 'removing'").fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(old)
    }
}

/// Writes what comes from a bay's host. None if it doesn't dial. Also tells whether all came.
async fn write(store: &Store, id: &str, limit: Option<u64>, host: oneshot::Receiver<WebSocket>) -> Result<Option<(Upload, bool)>> {
    let Ok(Ok(mut host)) = timeout(TIME_TO_CONNECT, host).await else { return Ok(None) };
    let mut upload = store.write(id, limit).await?;
    while let Some(Ok(message)) = host.recv().await {
        match message {
            // Which says that no more come.
            Message::Binary(bytes) if bytes.is_empty() => return Ok(Some((upload, true))),
            Message::Binary(bytes) => {
                if let Err(error) = upload.write(&bytes).await {
                    upload.give_up().await;
                    return Err(error.into());
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    Ok(Some((upload, false)))
}

/// Sends a file to a bay's host, and waits until that has taken it all. If it doesn't, its answer says why.
async fn send(
    mut bytes: impl stream::Stream<Item = anyhow::Result<Bytes>> + Unpin,
    total: u64,
    host: oneshot::Receiver<WebSocket>,
    progress: &mut (impl FnMut(String) + Send),
) -> Result<()> {
    let Ok(Ok(host)) = timeout(TIME_TO_CONNECT, host).await else { return Ok(()) };
    let (mut to_host, mut from_host) = host.split();
    let sending = async {
        let (mut count, mut told) = (0, Instant::now());
        while let Some(next) = bytes.next().await {
            let mut next = next?;
            count += next.len() as u64;
            while !next.is_empty() {
                let message = next.split_to(next.len().min(MESSAGE));
                if to_host.send(Message::Binary(message)).await.is_err() {
                    return Ok(());
                }
            }
            if told.elapsed() > TIME_TO_TELL {
                progress(format!("Copying the bay's files: {}% of {} MB", count * 100 / total, total >> 20));
                told = Instant::now();
            }
        }
        let _ = to_host.send(Message::Binary(Bytes::new())).await;
        Result::Ok(())
    };
    let ending = async { while let Some(Ok(_)) = from_host.next().await {} };
    tokio::pin!(ending);
    tokio::select! {
        result = sending => result?,
        () = &mut ending => return Ok(()),
    }
    ending.await;
    Ok(())
}
