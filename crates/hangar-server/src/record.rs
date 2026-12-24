//! What people did, for administrators to look up. What someone does in a bay isn't in it.

use hangar_types::api::{Entry, Search};
use sqlx::FromRow;

use crate::db::{Db, Transaction};
use crate::error::Result;

/// The most that is told at once.
const MOST: u32 = 1000;

/// Who does something, and from where.
#[derive(Clone, Debug, Default)]
pub struct Actor {
    /// None for the server itself, and for someone who isn't known.
    pub name: Option<String>,
    pub address: Option<String>,
}

impl Actor {
    /// Someone who hasn't signed in.
    pub fn unknown(address: &str) -> Self {
        Self { name: None, address: Some(address.to_owned()) }
    }
}

/// Records something together with the change that it tells of.
pub async fn note(tx: &mut Transaction, actor: &Actor, action: &str, about: &str, details: &str) -> Result<()> {
    log::info!("{action} {about} {details} by {} from {}", actor.name.as_deref().unwrap_or("-"), actor.address.as_deref().unwrap_or("-"));
    sqlx::query("insert into record (who, address, action, about, details) values ($1, $2, $3, nullif($4, ''), nullif($5, ''))")
        .bind(&actor.name)
        .bind(&actor.address)
        .bind(action)
        .bind(about)
        .bind(details)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub struct Record {
    db: Db,
    /// How long it is kept.
    days: u32,
}

#[derive(FromRow)]
struct Row {
    id: i64,
    time: i64,
    who: Option<String>,
    address: Option<String>,
    action: String,
    about: Option<String>,
    details: Option<String>,
}

impl Record {
    pub fn new(db: Db, days: u32) -> Self {
        Self { db, days }
    }

    pub fn days(&self) -> u32 {
        self.days
    }

    /// The newest first.
    pub async fn find(&self, search: &Search) -> Result<Vec<Entry>> {
        let actions: Option<Vec<_>> = search.action.as_ref().map(|actions| actions.split(',').map(str::trim).collect());
        let mut tx = self.db.begin().await?;
        let rows: Vec<Row> = sqlx::query_as(
            "select id, extract(epoch from time)::bigint as time, who, address, action, about, details from record
             where ($1 is null or id < $1) and ($2 is null or who = $2) and ($3 is null or about = $3) and ($4 is null or exists (
                 select from unnest($4) wanted where action = wanted or wanted like '%*' and starts_with(action, rtrim(wanted, '*'))
             ))
             order by id desc limit $5",
        )
        .bind(search.before.map(|id| id as i64))
        .bind(&search.who)
        .bind(&search.about)
        .bind(actions)
        .bind(i64::from(search.limit.unwrap_or(100).min(MOST)))
        .fetch_all(&mut *tx)
        .await?;
        let entry = |Row { id, time, who, address, action, about, details }| Entry {
            id: id as u64,
            time: time as u64,
            who,
            address,
            action,
            about,
            details,
        };
        Ok(rows.into_iter().map(entry).collect())
    }

    /// Deletes what is older than it is to be kept.
    pub async fn clean(&self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("delete from record where time < now() - make_interval(days => $1)").bind(self.days as i32).execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }
}
