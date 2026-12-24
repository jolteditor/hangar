//! Teams, whose people have limits together.

use hangar_types::api::{NewTeam, Team};

use crate::db::{Db, Transaction};
use crate::error::{Result, refuse};
use crate::record::{Actor, note};

pub struct Teams {
    db: Db,
}

impl Teams {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    pub async fn list(&self) -> Result<Vec<Team>> {
        let mut tx = self.db.begin().await?;
        let rows: Vec<(String, Option<String>, Vec<String>)> = sqlx::query_as(
            "select teams.name, provider_group, coalesce(array_agg(people.name order by people.name) filter (where people.id is not null), '{}')
             from teams left join people on team = teams.id group by teams.id order by teams.name",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows.into_iter().map(|(name, group, people)| Team { name, group, people }).collect())
    }

    pub async fn add(&self, by: &Actor, NewTeam { name, group }: &NewTeam) -> Result<()> {
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
        if name.is_empty() || name.len() > 60 || !name.bytes().all(is_plain) {
            refuse!(BAD_REQUEST, "A team's name has up to 60 letters, digits, '-', '_' and '.'");
        }
        let mut tx = self.db.begin().await?;
        let added = sqlx::query("insert into teams (name, provider_group) values ($1, $2) on conflict do nothing")
            .bind(name)
            .bind(group)
            .execute(&mut *tx)
            .await?;
        if added.rows_affected() == 0 {
            refuse!(CONFLICT, "There is already a team named {name}");
        }
        note(&mut tx, by, "team.add", name, &describe(group.as_deref())).await?;
        Ok(tx.commit().await?)
    }

    /// Has those be in it who are in this group at the provider, from when they next sign in or the provider is asked about them. Those
    /// who are in it now stay until then.
    pub async fn follow(&self, by: &Actor, name: &str, group: Option<&str>) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let id = find(&mut tx, name).await?;
        sqlx::query("update teams set provider_group = $1 where id = $2").bind(group).bind(id).execute(&mut *tx).await?;
        note(&mut tx, by, "team.change-group", name, &describe(group)).await?;
        Ok(tx.commit().await?)
    }

    /// Its people stay, without a team.
    pub async fn remove(&self, by: &Actor, name: &str) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let id = find(&mut tx, name).await?;
        sqlx::query("delete from teams where id = $1").bind(id).execute(&mut *tx).await?;
        note(&mut tx, by, "team.remove", name, "").await?;
        Ok(tx.commit().await?)
    }
}

fn describe(group: Option<&str>) -> String {
    group.map(|group| format!("Those in the group {group}")).unwrap_or_default()
}

pub async fn find(tx: &mut Transaction, name: &str) -> Result<i64> {
    let found: Option<(i64,)> = sqlx::query_as("select id from teams where name = $1").bind(name).fetch_optional(&mut **tx).await?;
    let Some((id,)) = found else { refuse!(NOT_FOUND, "There is no team named {name}") };
    Ok(id)
}
