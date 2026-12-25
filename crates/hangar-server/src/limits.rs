//! What people and teams may use, and which bays are stopped as nobody uses them.

use hangar_types::Size;
use hangar_types::api::{BayLimits, ChangeLimits, LimitsOf, OwnLimits, Whom};
use sqlx::FromRow;

use crate::db::{Db, Transaction};
use crate::error::{Result, refuse};
use crate::people;
use crate::record::{Actor, note};
use crate::teams;

pub struct Limits {
    db: Db,
}

#[derive(Clone, Copy, Default, FromRow)]
struct Row {
    bays: Option<i64>,
    memory: Option<i64>,
    processors: Option<i64>,
    disk: Option<i64>,
    #[sqlx(default)]
    unused: Option<i64>,
}

impl From<Row> for BayLimits {
    fn from(row: Row) -> Self {
        let amount = |amount: Option<i64>| amount.map(|amount| amount as u64);
        Self {
            bays: amount(row.bays),
            memory: amount(row.memory),
            processors: amount(row.processors),
            disk: amount(row.disk),
            unused: amount(row.unused),
        }
    }
}

/// What all bays use together whose owner this condition is about.
const USED: &str =
    "select count(*) as bays, coalesce(sum(memory), 0)::bigint as memory, coalesce(sum(processors), 0)::bigint as processors,
        coalesce(sum(disk), 0)::bigint as disk
    from bays where state in ('creating', 'made') and";

impl Limits {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Those of everyone, of all teams, and of people who have their own.
    pub async fn list(&self) -> Result<Vec<LimitsOf>> {
        let mut tx = self.db.begin().await?;
        let mut all = vec![];
        let select =
            "select person, limits.team, people.name as person_name, teams.name as team_name, bays, memory, processors, disk, unused
            from limits full join teams on teams.id = team left join people on people.id = person
            order by team_name nulls first, person_name nulls first";
        #[derive(FromRow)]
        struct Named {
            person: Option<i64>,
            person_name: Option<String>,
            team_name: Option<String>,
            #[sqlx(flatten)]
            limits: Row,
        }
        for Named { person, person_name, team_name, limits } in sqlx::query_as::<_, Named>(select).fetch_all(&mut *tx).await? {
            let (whom, used) = match (team_name, person_name.zip(person)) {
                (Some(team), _) => {
                    let used =
                        format!("{USED} owner in (select people.id from people join teams on teams.id = team where teams.name = $1)");
                    let used: Row = sqlx::query_as(sqlx::AssertSqlSafe(used)).bind(&team).fetch_one(&mut *tx).await?;
                    (Whom::Team(team), Some(used.into()))
                }
                (None, Some((name, person))) => (Whom::Person(name), Some(used_by(&mut tx, person, "").await?.into())),
                (None, None) => (Whom::Everyone, None),
            };
            all.push(LimitsOf { whom, limits: limits.into(), used });
        }
        all.sort_by_key(|limits| match &limits.whom {
            Whom::Everyone => (0, String::new()),
            Whom::Team(name) => (1, name.clone()),
            Whom::Person(name) => (2, name.clone()),
        });
        Ok(all)
    }

    /// What this person may use, and what their team may.
    pub async fn of(&self, person: i64) -> Result<OwnLimits> {
        let mut tx = self.db.begin().await?;
        let (name,): (String,) = sqlx::query_as("select name from people where id = $1").bind(person).fetch_one(&mut *tx).await?;
        let limits = for_person(&mut tx, person).await?.into();
        let used = used_by(&mut tx, person, "").await?.into();
        let team = for_team(&mut tx, person, "").await?;
        let team = team.map(|(name, limits, used)| LimitsOf { whom: Whom::Team(name), limits: limits.into(), used: Some(used.into()) });
        Ok(OwnLimits { person: LimitsOf { whom: Whom::Person(name), limits, used: Some(used) }, team })
    }

    pub async fn change(&self, by: &Actor, ChangeLimits { whom, bays, memory, processors, disk, unused }: ChangeLimits) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let (person, team) = match &whom {
            Whom::Everyone => (None, None),
            Whom::Person(name) => (Some(people::find(&mut tx, name).await?), None),
            Whom::Team(name) => (None, Some(teams::find(&mut tx, name).await?)),
        };
        if person.or(team).is_some() {
            sqlx::query("insert into limits (person, team) values ($1, $2) on conflict do nothing")
                .bind(person)
                .bind(team)
                .execute(&mut *tx)
                .await?;
        }
        let mut told = vec![];
        for (column, change) in [("bays", bays), ("memory", memory), ("processors", processors), ("disk", disk), ("unused", unused)] {
            let Some(amount) = change else { continue };
            let update = format!("update limits set {column} = $1 where person is not distinct from $2 and team is not distinct from $3");
            sqlx::query(sqlx::AssertSqlSafe(update))
                .bind(amount.map(|amount| i64::try_from(amount).unwrap_or(i64::MAX)))
                .bind(person)
                .bind(team)
                .execute(&mut *tx)
                .await?;
            told.push(format!("{column}: {}", amount.map_or_else(|| "none".into(), |amount| amount.to_string())));
        }
        let about = match &whom {
            Whom::Everyone => "everyone",
            Whom::Person(name) | Whom::Team(name) => name,
        };
        note(&mut tx, by, if team.is_some() { "team.limit" } else { "user.limit" }, about, &told.join(", ")).await?;
        Ok(tx.commit().await?)
    }
}

async fn used_by(tx: &mut Transaction, person: i64, except: &str) -> Result<Row> {
    let used = format!("{USED} owner = $1 and id <> $2");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(used)).bind(person).bind(except).fetch_one(&mut **tx).await?)
}

/// What applies to someone: their own limits, or else those of their team for unused bays and of everyone.
async fn for_person(tx: &mut Transaction, person: i64) -> Result<Row> {
    let limits = sqlx::query_as(
        "select coalesce(own.bays, everyone.bays) as bays, coalesce(own.memory, everyone.memory) as memory,
             coalesce(own.processors, everyone.processors) as processors, coalesce(own.disk, everyone.disk) as disk,
             coalesce(own.unused, of_team.unused, everyone.unused) as unused
         from people cross join limits everyone left join limits own on own.person = people.id
             left join limits of_team on of_team.team = people.team
         where people.id = $1 and everyone.person is null and everyone.team is null",
    );
    Ok(limits.bind(person).fetch_one(&mut **tx).await?)
}

/// The name of the person's team, with its limits and what it uses besides this bay.
async fn for_team(tx: &mut Transaction, person: i64, except: &str) -> Result<Option<(String, Row, Row)>> {
    let team: Option<(i64, String)> =
        sqlx::query_as("select teams.id, teams.name from teams join people on team = teams.id where people.id = $1")
            .bind(person)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((team, name)) = team else { return Ok(None) };
    let limits: Option<Row> = sqlx::query_as("select bays, memory, processors, disk, unused from limits where team = $1")
        .bind(team)
        .fetch_optional(&mut **tx)
        .await?;
    let used = format!("{USED} owner in (select id from people where team = $1) and id <> $2");
    let used = sqlx::query_as(sqlx::AssertSqlSafe(used)).bind(team).bind(except).fetch_one(&mut **tx).await?;
    Ok(Some((name, limits.unwrap_or_default(), used)))
}

/// Refuses a bay of this size, or this new size of a bay, if its owner or their team would have too much then. Those who call this take
/// turns, as they lock all hosts.
pub async fn check(tx: &mut Transaction, owner: i64, bay: &str, old: Option<Size>, new: Size) -> Result<()> {
    let limits = for_person(tx, owner).await?;
    let used = used_by(tx, owner, bay).await?;
    compare("You", "your", limits, used, old, new)?;
    let Some((name, limits, used)) = for_team(tx, owner, bay).await? else { return Ok(()) };
    compare(&format!("The team {name}"), "its", limits, used, old, new)
}

/// So many bytes as people say them: `48`, or `1.5`.
pub fn gigabytes(bytes: u64) -> String {
    let text = format!("{:.2}", bytes as f64 / f64::from(1 << 30));
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn compare(who: &str, whose: &str, limits: Row, used: Row, old: Option<Size>, new: Size) -> Result<()> {
    let size = |size: Size| [size.memory, size.processors.into(), size.disk.unwrap_or_default()];
    let is_over =
        |limit: Option<i64>, used: Option<i64>, new: u64| limit.filter(|limit| used.unwrap_or_default() as u64 + new > *limit as u64);
    if old.is_none()
        && let Some(limit) = is_over(limits.bays, used.bays, 1)
    {
        let many = if limit == 1 { "1 bay, and that one is".into() } else { format!("{limit} bays, and those are") };
        refuse!(FORBIDDEN, "{who} can have {many} there already");
    }
    let number: fn(u64) -> String = |number| number.to_string();
    let all = [
        (limits.memory, used.memory, "GB of memory", gigabytes as fn(u64) -> String),
        (limits.processors, used.processors, "processors", number),
        (limits.disk, used.disk, "GB of disk", gigabytes),
    ];
    let old = old.map_or([0; 3], size);
    for (((limit, used, what, text), old), new) in all.into_iter().zip(old).zip(size(new)) {
        // One that gets smaller is no worse than before.
        if let Some(limit) = is_over(limit, used, new).filter(|_| new > old) {
            let [limit, used, new] = [limit as u64, used.unwrap_or_default() as u64, new].map(text);
            refuse!(
                FORBIDDEN,
                "{who} can have {limit} {what} in all of {whose} bays. The others have {used}, and this one would have {new}"
            );
        }
    }
    Ok(())
}
