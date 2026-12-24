//! Takes bays from one machine to another.
//!
//! The other gets a bay of its own, which takes the place of the first once all is there. Until then, whatever fails, the first one is as
//! it was, but stopped.

use anyhow::Context as _;
use hangar_link::host::{BayTask, HostTask};
use tokio::time::timeout;

use super::{Bays, Claim, Dialler, Row, TIME_TO_CONNECT, TIME_TO_DIAL};
use crate::error::{Error, Result, refuse};
use crate::hub::{Peer, join};
use crate::record::{Actor, note};
use crate::secrets;

/// The bay on the other host.
struct Copy {
    id: String,
    token: String,
    host: i64,
    host_name: String,
}

impl Bays {
    /// Refuses to do something with a bay that is being moved.
    pub(super) fn check_moving(&self, row: &Row) -> Result<()> {
        if self.moving.lock().unwrap().contains(&row.id) {
            refuse!(CONFLICT, "The bay {} is being moved to another host. Try again in a few minutes", row.name);
        }
        Ok(())
    }

    /// Moves a bay to the host with this name, or to the one with the most room. It starts there if it ran.
    pub async fn move_to(&self, by: &Actor, row: &Row, host: Option<&str>, mut progress: impl FnMut(String) + Send) -> Result<()> {
        if self.cluster_of(row.host).is_some() {
            refuse!(BAD_REQUEST, "The bay is in the cluster, which finds nodes for bays itself");
        }
        let from = self.host(row)?;
        let Some(_claim) = Claim::new(&self.moving, &row.id) else {
            refuse!(CONFLICT, "The bay {} is being moved already", row.name);
        };
        // It may have changed since it was looked up.
        let row = self.find(row.owner, &row.name).await?;
        let copy = self.begin_copy(&row, host).await?;
        progress(format!("Moving the bay to {}", copy.host_name));
        let result = match self.copy(&row, &from, &copy, &mut progress).await {
            Ok(()) => self.take_place(by, &row, &copy).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            log::warn!("The bay {} wasn't moved: {}", row.full_name(), error.text());
            // If it has taken the bay's place after all, and only the database's answer was lost, it is the one to keep.
            if self.give_up(&copy).await? {
                self.go_on(&row, &from).await;
                if let Err(error) = self.clear(&copy.id, copy.host).await {
                    log::warn!("Couldn't delete what the host {} has of it: {}", copy.host_name, error.text());
                }
                return Err(error);
            }
        }
        self.changed(row.owner);
        // It goes on where it is now, whether the other host can delete its files or not.
        if let Err(error) = self.clear(&row.id, row.host).await {
            log::error!("Couldn't delete what the host {} has of a bay that was moved: {}", row.host_name, error.text());
        }
        Ok(())
    }

    /// Has the copy be removed, unless it is the bay by now. Tells whether it isn't.
    async fn give_up(&self, copy: &Copy) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let changed =
            sqlx::query("update bays set state = 'removing' where id = $1 and state = 'copying'").bind(&copy.id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(changed.rows_affected() > 0)
    }

    /// Starts a bay again that ran before it was to be moved.
    async fn go_on(&self, row: &Row, host: &Peer) {
        if !row.is_running() {
            return;
        }
        let start = async { host.ask(&BayTask::Start)?.done(|_| ()).await };
        if let Err(error) = start.await {
            log::warn!("The bay {}, which wasn't moved, didn't start again: {}", row.full_name(), error.text());
        }
    }

    /// Finds a host for it, and takes room there.
    async fn begin_copy(&self, row: &Row, host: Option<&str>) -> Result<Copy> {
        let Some(architecture) = self.architecture(row.host) else {
            refuse!(SERVICE_UNAVAILABLE, "The bay's host {} isn't connected", row.host_name);
        };
        let size = row.wanted().size;
        let mut tx = self.db.begin().await?;
        let hosts = self.hosts_with_room(&mut tx).await?;
        let fits = |id: i64| {
            let has_room = self
                .most(id)
                .is_some_and(|most| size.memory <= most.memory && size.processors <= most.processors && size.disk <= most.disk);
            id != row.host && has_room && self.architecture(id).as_ref() == Some(&architecture)
        };
        let (id, name) = match host {
            Some(name) => {
                let Some(host) = hosts.iter().find(|host| host.name == name) else {
                    refuse!(NOT_FOUND, "There is no host {name} that is connected");
                };
                if host.id == row.host {
                    refuse!(BAD_REQUEST, "The bay is on {name} already");
                }
                if !fits(host.id) {
                    refuse!(
                        BAD_REQUEST,
                        "The bay can't be on {name}, which has another kind of processor, or less than the bay is to have"
                    );
                }
                (host.id, &host.name)
            }
            None => {
                let Some(host) = hosts.iter().find(|host| host.is_open && fits(host.id)) else {
                    refuse!(SERVICE_UNAVAILABLE, "No other host is connected that could have the bay {}", row.full_name());
                };
                (host.id, &host.name)
            }
        };
        let copy = Copy { id: secrets::id()?, token: secrets::token("bay")?, host: id, host_name: name.clone() };
        sqlx::query(
            "insert into bays (id, owner, host, name, state, token, memory, processors, disk, is_container, template, created)
             select $1, owner, $2, name, 'copying', $3, memory, processors, disk, is_container, template, created
             from bays where id = $4",
        )
        .bind(&copy.id)
        .bind(copy.host)
        .bind(secrets::hash(&copy.token))
        .bind(&row.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(copy)
    }

    async fn copy(&self, row: &Row, from: &Peer, copy: &Copy, progress: &mut (impl FnMut(String) + Send)) -> Result<()> {
        let size = row.wanted().size;
        let Some(machine) = self.hosts.get(&copy.host) else {
            refuse!(SERVICE_UNAVAILABLE, "The host {} isn't connected any more", copy.host_name);
        };
        machine.ask(&HostTask::Add { id: copy.id.clone(), token: copy.token.clone(), size })?.done(|_| ()).await?;
        let Ok(to) = timeout(TIME_TO_DIAL, self.connected.wait(&copy.id)).await else {
            refuse!(BAD_GATEWAY, "The bay's process on {} didn't connect. The host's log may say why", copy.host_name);
        };
        let (sending, sender) = self.expect(Dialler::Bay(row.id.clone()))?;
        let (receiving, receiver) = self.expect(Dialler::Bay(copy.id.clone()))?;
        let received = to.ask(&BayTask::Receive { connection: receiving, name: row.name.clone(), size })?;
        let sent = from.ask(&BayTask::Send { connection: sending, keep_running: false })?;
        let joined = async {
            if let Ok(Ok((sender, receiver))) = timeout(TIME_TO_CONNECT, async { tokio::try_join!(sender, receiver) }).await {
                join(sender, receiver).await;
            }
        };
        let ((), sent, received) = tokio::join!(joined, sent.done(&mut *progress), received.done(|_| ()));
        // When one fails, so does the other.
        if let Err(error) = [sent, received].into_iter().collect::<Result<()>>() {
            return Err(Error::new(axum::http::StatusCode::BAD_GATEWAY, format!("The bay couldn't be copied: {}", error.text())));
        }
        if row.is_running() {
            to.ask(&BayTask::Start)?.done(&mut *progress).await?;
        }
        Ok(())
    }

    /// Has the copy be the bay from now on.
    async fn take_place(&self, by: &Actor, row: &Row, copy: &Copy) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update bays set state = 'removing' where id = $1").bind(&row.id).execute(&mut *tx).await?;
        sqlx::query("update bays set state = 'made' where id = $1").bind(&copy.id).execute(&mut *tx).await?;
        sqlx::query("update backups set bay = $1 where bay = $2").bind(&copy.id).bind(&row.id).execute(&mut *tx).await?;
        let details = format!("From {} to {}", row.host_name, copy.host_name);
        note(&mut tx, by, "bay.move", &row.full_name(), &details).await?;
        Ok(tx.commit().await.context("Couldn't keep where the bay is now")?)
    }
}
