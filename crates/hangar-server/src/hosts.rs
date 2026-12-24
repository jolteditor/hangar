//! The machines that run bays.

use hangar_link::host::{Joined, Machine};
use hangar_types::api::{ChangeHost, Code, Host};
use sqlx::FromRow;
use sqlx::types::Json;

use crate::db::Db;
use crate::error::{Result, refuse};
use crate::record::{Actor, note};
use crate::secrets;

pub struct Hosts {
    db: Db,
}

impl Hosts {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// `is_connected` tells whether a host is, by ID.
    pub async fn list(&self, is_connected: impl Fn(i64) -> bool) -> Result<Vec<Host>> {
        let mut tx = self.db.begin().await?;
        #[derive(FromRow)]
        struct Row {
            id: i64,
            name: String,
            machine: Option<Json<Machine>>,
            bays: i64,
            is_open: bool,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "select id, name, machine, (select count(*) from bays where host = hosts.id and state <> 'removing') as bays, is_open
             from hosts order by name",
        )
        .fetch_all(&mut *tx)
        .await?;
        let host = |Row { id, name, machine, bays, is_open }| Host {
            name,
            is_connected: is_connected(id),
            memory: machine.as_ref().map(|machine| machine.memory),
            processors: machine.as_ref().map(|machine| machine.processors),
            architecture: machine.map(|machine| machine.0.architecture),
            bays: bays as u32,
            is_open,
        };
        Ok(rows.into_iter().map(host).collect())
    }

    /// The ID of the Kubernetes cluster that the server runs in, as a host. It has no token, as the server itself does what such a host does.
    pub async fn cluster(&self) -> Result<i64> {
        let mut tx = self.db.begin().await?;
        sqlx::query("insert into hosts (name, is_cluster) values ('kubernetes', true) on conflict do nothing").execute(&mut *tx).await?;
        let found: Option<(i64,)> =
            sqlx::query_as("update hosts set token = null where is_cluster returning id").fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let Some((id,)) = found else { refuse!(CONFLICT, "There is a machine named kubernetes. Remove it first") };
        Ok(id)
    }

    /// Lets a machine join under this name. If one has already, another code lets it do so again, as after it was set up anew.
    pub async fn add(&self, by: &Actor, name: &str) -> Result<Code> {
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
        if name.is_empty() || name.len() > 60 || !name.bytes().all(is_plain) {
            refuse!(BAD_REQUEST, "A host's name has up to 60 letters, digits, '-', '_' and '.'");
        }
        let code = secrets::code()?;
        let mut tx = self.db.begin().await?;
        let added: Option<(i64,)> = sqlx::query_as(
            "insert into hosts (name, code, code_expires) values ($1, $2, now() + interval '1 day')
             on conflict (name) do update set code = excluded.code, code_expires = excluded.code_expires where not hosts.is_cluster
             returning extract(epoch from code_expires)::bigint",
        )
        .bind(name)
        .bind(secrets::hash(&code))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((expires,)) = added else { refuse!(CONFLICT, "The name {name} is taken by the cluster that the server runs in") };
        note(&mut tx, by, "host.add", name, "").await?;
        tx.commit().await?;
        Ok(Code { code, expires: expires as u64 })
    }

    pub async fn join(&self, code: &str, address: &str) -> Result<Joined> {
        let token = secrets::token("host")?;
        let mut tx = self.db.begin().await?;
        let joined: Option<(String,)> = sqlx::query_as(
            "update hosts set token = $1, code = null, code_expires = null where code = $2 and code_expires > now() returning name",
        )
        .bind(secrets::hash(&token))
        .bind(secrets::hash(&code.to_lowercase()))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((name,)) = joined else {
            refuse!(UNAUTHORIZED, "The code is wrong, or was used already, or is too old. Make another with: hangar admin host add NAME")
        };
        note(&mut tx, &Actor::unknown(address), "host.join", &name, "").await?;
        tx.commit().await?;
        Ok(Joined { name, token })
    }

    /// The host with this token.
    pub async fn find(&self, token: &str) -> Result<i64> {
        let mut tx = self.db.begin().await?;
        let found: Option<(i64,)> =
            sqlx::query_as("select id from hosts where token = $1").bind(secrets::hash(token)).fetch_optional(&mut *tx).await?;
        let Some((id,)) = found else { refuse!(UNAUTHORIZED, "The server doesn't know this host") };
        Ok(id)
    }

    pub async fn describe(&self, id: i64, machine: &Machine) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("update hosts set machine = $1 where id = $2").bind(Json(machine)).bind(id).execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }

    /// Has it get new bays, or not any more.
    pub async fn change(&self, by: &Actor, name: &str, ChangeHost { is_open }: ChangeHost) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let changed = sqlx::query("update hosts set is_open = $1 where name = $2 and not is_cluster")
            .bind(is_open)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        if changed.rows_affected() == 0 {
            refuse!(NOT_FOUND, "There is no host named {name}");
        }
        note(&mut tx, by, if is_open { "host.open" } else { "host.close" }, name, "").await?;
        Ok(tx.commit().await?)
    }

    /// The host's ID, once it is gone.
    pub async fn remove(&self, by: &Actor, name: &str) -> Result<i64> {
        let mut tx = self.db.begin().await?;
        let found: Option<(i64, bool)> =
            sqlx::query_as("select id, is_cluster from hosts where name = $1 for update").bind(name).fetch_optional(&mut *tx).await?;
        let Some((id, is_cluster)) = found else { refuse!(NOT_FOUND, "There is no host named {name}") };
        if is_cluster {
            refuse!(CONFLICT, "{name} is the cluster that the server runs in");
        }
        let (bays,): (i64,) =
            sqlx::query_as("select count(*) from bays where host = $1 and state <> 'removing'").bind(id).fetch_one(&mut *tx).await?;
        if bays > 0 {
            refuse!(CONFLICT, "The host {name} still has bays. Remove them first: hangar admin bay list");
        }
        // Those that it was to remove.
        sqlx::query("delete from bays where host = $1").bind(id).execute(&mut *tx).await?;
        sqlx::query("delete from hosts where id = $1").bind(id).execute(&mut *tx).await?;
        note(&mut tx, by, "host.remove", name, "").await?;
        tx.commit().await?;
        Ok(id)
    }
}
