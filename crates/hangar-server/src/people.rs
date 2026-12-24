//! Accounts, and the sessions of those who signed in.

mod provider;

use std::sync::Arc;

use anyhow::Context as _;
use hangar_types::api::{ChangePerson, Code, Person, Session};
use sqlx::FromRow;
use tokio::sync::broadcast;

use crate::db::{Db, Transaction};
use crate::error::{Result, refuse};
use crate::oidc::Provider;
use crate::record::{Actor, note};
use crate::secrets;
use crate::slowdown::Slowdown;
use crate::teams;

/// How many wrong passwords in a row cost nothing: for an account, and for an address, which many people may share.
const FREE_FOR_ACCOUNT: u32 = 5;
const FREE_FOR_ADDRESS: u32 = 20;

/// Names that systems use themselves, as a person's name is that of their user in a bay.
const TAKEN: [&str; 30] = [
    "root",
    "daemon",
    "bin",
    "sys",
    "sync",
    "games",
    "man",
    "lp",
    "mail",
    "news",
    "uucp",
    "proxy",
    "www-data",
    "backup",
    "list",
    "irc",
    "nobody",
    "adm",
    "sudo",
    "wheel",
    "operator",
    "halt",
    "shutdown",
    "ftp",
    "dbus",
    "polkitd",
    "messagebus",
    "sshd",
    "docker",
    "tss",
];

pub struct People {
    db: Db,
    slowdown: Slowdown,
    provider: Option<Arc<Provider>>,
    /// Who can sign in with a password. Everyone who has one, if this is empty.
    passwords_for: Vec<String>,
    /// Tells of people some of whose sessions have ended.
    ended: broadcast::Sender<i64>,
}

/// Who sent a request.
#[derive(Clone, FromRow)]
pub struct Caller {
    pub id: i64,
    pub name: String,
    pub is_admin: bool,
    pub session: i64,
    /// Whether the session began with a password.
    by_password: bool,
    /// Where they are.
    #[sqlx(skip)]
    pub address: String,
}

impl Caller {
    pub fn actor(&self) -> Actor {
        Actor { name: Some(self.name.clone()), address: Some(self.address.clone()) }
    }
}

#[derive(FromRow)]
struct Row {
    id: i64,
    name: String,
    is_admin: bool,
    is_enabled: bool,
    has_password: bool,
    has_provider: bool,
    team: Option<String>,
    created: i64,
}

impl From<Row> for Person {
    fn from(row: Row) -> Self {
        let Row { name, is_admin, is_enabled, has_password, has_provider, team, created, .. } = row;
        Self { name, is_admin, is_enabled, has_password, has_provider, team, created: created as u64 }
    }
}

const COLUMNS: &str =
    "id, name, is_admin, is_enabled, password is not null as has_password,
        exists (select from identities where person = people.id) as has_provider, (select teams.name from teams where teams.id = team) as team,
        extract(epoch from created)::bigint as created";

impl People {
    pub fn new(db: Db, provider: Option<Provider>, passwords_for: Vec<String>) -> Self {
        Self { db, slowdown: Slowdown::default(), provider: provider.map(Arc::new), passwords_for, ended: broadcast::channel(256).0 }
    }

    fn can_have_password(&self, name: &str) -> bool {
        self.passwords_for.is_empty() || self.passwords_for.iter().any(|other| other == name)
    }

    /// A code for the first administrator, until someone has chosen a password.
    pub async fn first_code(&self, name: &str) -> Result<Option<Code>> {
        let mut tx = self.db.begin().await?;
        let (is_used,): (bool,) =
            sqlx::query_as("select exists (select from people where password is not null)").fetch_one(&mut *tx).await?;
        tx.commit().await?;
        if is_used { Ok(None) } else { self.recover(name).await.map(Some) }
    }

    /// Has this person be an administrator, whether there is an account or not, and lets them choose a new password.
    pub async fn recover(&self, name: &str) -> Result<Code> {
        check_name(name)?;
        let mut tx = self.db.begin().await?;
        let (id,) = sqlx::query_as(
            "insert into people (name, is_admin) values ($1, true)
             on conflict (name) do update set is_admin = true, is_enabled = true returning id",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        let code = new_code(&mut tx, id).await?;
        note(&mut tx, &Actor::default(), "user.recover", name, "").await?;
        tx.commit().await?;
        Ok(code)
    }

    pub async fn sign_in(&self, name: &str, password: String, computer: &str, address: &str) -> Result<Session> {
        let name = name.trim().to_lowercase();
        let keys = [format!("person {name}"), format!("address {address}")];
        self.slowdown.attempt(&keys[1], FREE_FOR_ADDRESS)?;
        self.slowdown.attempt(&keys[0], FREE_FOR_ACCOUNT)?;
        let mut tx = self.db.begin().await?;
        let found: Option<(i64, Option<String>)> =
            sqlx::query_as("select id, password from people where name = $1 and is_enabled").bind(&name).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let (id, hash) = found.unzip();
        let hash = hash.filter(|_| self.can_have_password(&name));
        if !secrets::verify_password(password, hash.clone().flatten()).await? {
            // What was typed as a name that nobody has may be someone's password.
            let (about, details) = if id.is_some() { (name.as_str(), "") } else { ("", "There is no such account") };
            let mut tx = self.db.begin().await?;
            note(&mut tx, &Actor::unknown(address), "user.sign-in-failed", about, details).await?;
            tx.commit().await?;
            match self.provider.as_ref().filter(|_| !self.passwords_for.is_empty()) {
                Some(provider) => {
                    refuse!(UNAUTHORIZED, "The name or the password is wrong. Most people sign in with {} here", provider.name)
                }
                None => refuse!(UNAUTHORIZED, "The name or the password is wrong"),
            }
        }
        keys.iter().for_each(|key| self.slowdown.succeeded(key));
        let mut tx = self.db.begin().await?;
        // The account may have changed while the password was looked at.
        let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from people where id = $1 and is_enabled and password = $2 for share"
        )))
        .bind(id)
        .bind(hash.flatten())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { refuse!(UNAUTHORIZED, "The name or the password is wrong") };
        let token = new_session(&mut tx, row.id, computer).await?;
        note(&mut tx, &Actor { name: Some(name), address: Some(address.to_owned()) }, "user.sign-in", &row.name, computer).await?;
        tx.commit().await?;
        Ok(Session { token, person: row.into() })
    }

    /// Lets someone with a code choose their password. All sessions that they have end.
    pub async fn redeem(&self, code: &str, password: String, computer: &str, address: &str) -> Result<Session> {
        let key = format!("address {address}");
        self.slowdown.attempt(&key, FREE_FOR_ADDRESS)?;
        let code = secrets::hash(&code.to_lowercase());
        let select =
            "select people.id, name from codes join people on people.id = person where hash = $1 and expires > now() and is_enabled";
        let mut tx = self.db.begin().await?;
        let found: Option<(i64, String)> = sqlx::query_as(select).bind(&code).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let Some((id, name)) = found else {
            refuse!(UNAUTHORIZED, "The code is wrong, or was used already, or is too old. An administrator can make another")
        };
        self.slowdown.succeeded(&key);
        if !self.can_have_password(&name) {
            refuse!(FORBIDDEN, "You can't have a password here. Add --link to the command, to sign in with your company's account");
        }
        secrets::check_password(&password, &name)?;
        let password = secrets::hash_password(password).await?;
        let mut tx = self.db.begin().await?;
        // Of several at once, only one gets it.
        let used = sqlx::query("delete from codes where hash = $1").bind(&code).execute(&mut *tx).await?;
        if used.rows_affected() == 0 {
            refuse!(UNAUTHORIZED, "The code was used already");
        }
        let update = format!("update people set password = $1 where id = $2 returning {COLUMNS}");
        let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(update)).bind(password).bind(id).fetch_one(&mut *tx).await?;
        sqlx::query("delete from sessions where person = $1").bind(id).execute(&mut *tx).await?;
        let token = new_session(&mut tx, id, computer).await?;
        note(&mut tx, &Actor { name: Some(name), address: Some(address.to_owned()) }, "user.redeem-code", &row.name, computer).await?;
        tx.commit().await?;
        let _ = self.ended.send(id);
        Ok(Session { token, person: row.into() })
    }

    /// Whom the session with this token belongs to.
    pub async fn caller(&self, token: &str, address: String) -> Result<Caller> {
        let mut tx = self.db.begin().await?;
        let caller: Option<Caller> = sqlx::query_as(
            "select people.id, name, is_admin, sessions.id as session, identity is null as by_password
             from sessions join people on people.id = person
             where hash = $1 and is_enabled and used > now() - interval '30 days'
                 and (identity is null or checked > now() - interval '1 day')",
        )
        .bind(secrets::hash(token))
        .fetch_optional(&mut *tx)
        .await?;
        let caller = caller.filter(|caller| !caller.by_password || self.can_have_password(&caller.name));
        let Some(caller) = caller else { refuse!(UNAUTHORIZED, "You are not signed in, or your session has ended") };
        sqlx::query("update sessions set used = now() where id = $1 and used < now() - interval '1 hour'")
            .bind(caller.session)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Caller { address, ..caller })
    }

    /// Returns when the caller's session has ended.
    pub async fn session_ends(&self, caller: &Caller) {
        let mut ended = self.ended.subscribe();
        loop {
            if !self.has_session(caller).await.unwrap_or(true) {
                return;
            }
            // Looks again also if it missed some.
            while ended.recv().await.is_ok_and(|person| person != caller.id) {}
        }
    }

    async fn has_session(&self, caller: &Caller) -> Result<bool> {
        let mut tx = self.db.begin().await?;
        let (has,) = sqlx::query_as("select exists (select from sessions where id = $1)").bind(caller.session).fetch_one(&mut *tx).await?;
        Ok(has)
    }

    pub async fn sign_out(&self, caller: &Caller, everywhere: bool) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("delete from sessions where id = $1 or ($2 and person = $3)")
            .bind(caller.session)
            .bind(everywhere)
            .bind(caller.id)
            .execute(&mut *tx)
            .await?;
        note(&mut tx, &caller.actor(), "user.sign-out", &caller.name, if everywhere { "Everywhere" } else { "" }).await?;
        tx.commit().await?;
        let _ = self.ended.send(caller.id);
        Ok(())
    }

    /// Ends the person's other sessions.
    pub async fn change_password(&self, caller: &Caller, old: String, new: String) -> Result<()> {
        if !self.can_have_password(&caller.name) {
            refuse!(FORBIDDEN, "You can't have a password here");
        }
        let key = format!("person {}", caller.name);
        self.slowdown.attempt(&key, FREE_FOR_ACCOUNT)?;
        let mut tx = self.db.begin().await?;
        let (hash,): (Option<String>,) =
            sqlx::query_as("select password from people where id = $1").bind(caller.id).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        if !secrets::verify_password(old, hash.clone()).await? {
            refuse!(FORBIDDEN, "The old password is wrong");
        }
        self.slowdown.succeeded(&key);
        secrets::check_password(&new, &caller.name)?;
        let new = secrets::hash_password(new).await?;
        let mut tx = self.db.begin().await?;
        let changed = sqlx::query("update people set password = $1 where id = $2 and password = $3")
            .bind(new)
            .bind(caller.id)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
        if changed.rows_affected() == 0 {
            refuse!(CONFLICT, "The password was changed just now by someone else");
        }
        sqlx::query("delete from sessions where person = $1 and id <> $2").bind(caller.id).bind(caller.session).execute(&mut *tx).await?;
        note(&mut tx, &caller.actor(), "user.change-password", &caller.name, "").await?;
        tx.commit().await?;
        let _ = self.ended.send(caller.id);
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<Person>> {
        let mut tx = self.db.begin().await?;
        let select = format!("select {COLUMNS} from people order by name");
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(select)).fetch_all(&mut *tx).await?;
        Ok(rows.into_iter().map(Person::from).collect())
    }

    pub async fn get(&self, id: i64) -> Result<Person> {
        let mut tx = self.db.begin().await?;
        let select = format!("select {COLUMNS} from people where id = $1");
        let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(id).fetch_one(&mut *tx).await?;
        Ok(row.into())
    }

    /// The ID of someone.
    pub async fn find(&self, name: &str) -> Result<i64> {
        find(&mut self.db.begin().await?, name).await
    }

    pub async fn add(&self, by: &Actor, name: &str, is_admin: bool) -> Result<Code> {
        check_name(name)?;
        let mut tx = self.db.begin().await?;
        let added: Option<(i64,)> =
            sqlx::query_as("insert into people (name, is_admin) values ($1, $2) on conflict do nothing returning id")
                .bind(name)
                .bind(is_admin)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((id,)) = added else { refuse!(CONFLICT, "There is already someone named {name}") };
        let code = new_code(&mut tx, id).await?;
        note(&mut tx, by, "user.add", name, if is_admin { "As an administrator" } else { "" }).await?;
        tx.commit().await?;
        Ok(code)
    }

    /// Lets someone choose a new password. The one that they have works until they do.
    pub async fn new_code(&self, by: &Actor, name: &str) -> Result<Code> {
        let mut tx = self.db.begin().await?;
        let id = find(&mut tx, name).await?;
        let code = new_code(&mut tx, id).await?;
        note(&mut tx, by, "user.make-code", name, "").await?;
        tx.commit().await?;
        Ok(code)
    }

    pub async fn change(&self, by: &Actor, name: &str, change: ChangePerson) -> Result<()> {
        let mut tx = self.db.begin().await?;
        lock_admins(&mut tx).await?;
        let id = find(&mut tx, name).await?;
        sqlx::query("update people set is_admin = coalesce($1, is_admin), is_enabled = coalesce($2, is_enabled) where id = $3")
            .bind(change.is_admin)
            .bind(change.is_enabled)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if let Some(team) = &change.team {
            let team_id = match team {
                Some(team) => Some(teams::find(&mut tx, team).await?),
                None => None,
            };
            sqlx::query("update people set team = $1 where id = $2").bind(team_id).bind(id).execute(&mut *tx).await?;
            let details = team.as_ref().map_or_else(|| "None".into(), |team| format!("To {team}"));
            note(&mut tx, by, "user.change-team", name, &details).await?;
        }
        if change.is_enabled == Some(false) {
            for table in ["sessions", "codes"] {
                sqlx::query(sqlx::AssertSqlSafe(format!("delete from {table} where person = $1"))).bind(id).execute(&mut *tx).await?;
            }
        }
        check_admins(&mut tx).await?;
        let promoted = change.is_admin.map(|is_admin| if is_admin { "user.promote" } else { "user.demote" });
        let enabled = change.is_enabled.map(|is_enabled| if is_enabled { "user.enable" } else { "user.disable" });
        for action in promoted.into_iter().chain(enabled) {
            note(&mut tx, by, action, name, "").await?;
        }
        tx.commit().await?;
        let _ = self.ended.send(id);
        Ok(())
    }

    pub async fn remove(&self, by: &Actor, name: &str) -> Result<()> {
        let mut tx = self.db.begin().await?;
        lock_admins(&mut tx).await?;
        let id = find(&mut tx, name).await?;
        // Nobody can make a bay for someone who is locked.
        sqlx::query("select from people where id = $1 for update").bind(id).execute(&mut *tx).await?;
        let bays: Vec<(String, bool)> =
            sqlx::query_as("select name, state = 'removing' from bays where owner = $1 order by name").bind(id).fetch_all(&mut *tx).await?;
        if !bays.is_empty() {
            let bays: Vec<_> = bays.into_iter().filter(|(_, is_removed)| !is_removed).map(|(name, _)| name).collect();
            if bays.is_empty() {
                refuse!(CONFLICT, "A host still has files of {name}. Try again once all hosts are connected");
            }
            refuse!(CONFLICT, "{name} still has bays: {}. Remove them first, or turn off the account", bays.join(", "));
        }
        sqlx::query("delete from people where id = $1").bind(id).execute(&mut *tx).await?;
        check_admins(&mut tx).await?;
        note(&mut tx, by, "user.remove", name, "").await?;
        tx.commit().await?;
        let _ = self.ended.send(id);
        Ok(())
    }

    /// Deletes what is of no use any more.
    pub async fn clean(&self) -> Result<()> {
        let mut tx = self.db.begin().await?;
        sqlx::query("delete from sessions where used < now() - interval '30 days'").execute(&mut *tx).await?;
        sqlx::query("delete from codes where expires < now()").execute(&mut *tx).await?;
        Ok(tx.commit().await?)
    }
}

pub async fn find(tx: &mut Transaction, name: &str) -> Result<i64> {
    let found: Option<(i64,)> = sqlx::query_as("select id from people where name = $1").bind(name).fetch_optional(&mut **tx).await?;
    let Some((id,)) = found else { refuse!(NOT_FOUND, "There is nobody named {name}") };
    Ok(id)
}

async fn new_code(tx: &mut Transaction, person: i64) -> Result<Code> {
    let code = secrets::code()?;
    let (expires,): (i64,) = sqlx::query_as(
        "insert into codes (person, hash, expires) values ($1, $2, now() + interval '3 days')
         on conflict (person) do update set hash = excluded.hash, expires = excluded.expires
         returning extract(epoch from expires)::bigint",
    )
    .bind(person)
    .bind(secrets::hash(&code))
    .fetch_one(&mut **tx)
    .await?;
    Ok(Code { code, expires: expires as u64 })
}

async fn new_session(tx: &mut Transaction, person: i64, computer: &str) -> Result<String> {
    let token = secrets::token("session")?;
    let computer: String = computer.chars().filter(|c| !c.is_control()).take(100).collect();
    sqlx::query("insert into sessions (person, hash, computer) values ($1, $2, $3)")
        .bind(person)
        .bind(secrets::hash(&token))
        .bind(computer)
        .execute(&mut **tx)
        .await
        .context("Couldn't keep the session")?;
    Ok(token)
}

/// Has changes to administrators take turns, so that each sees what the one before did.
async fn lock_admins(tx: &mut Transaction) -> Result<()> {
    sqlx::query("select from people where is_admin order by id for update").execute(&mut **tx).await?;
    Ok(())
}

/// Refuses what would leave nobody to manage the server.
async fn check_admins(tx: &mut Transaction) -> Result<()> {
    let (has_one,): (bool,) = sqlx::query_as("select exists (select from people where is_admin and is_enabled and password is not null)")
        .fetch_one(&mut **tx)
        .await?;
    if !has_one {
        refuse!(CONFLICT, "Nobody else could manage the server then. It needs another administrator first");
    }
    Ok(())
}

/// A person's name is that of their user in bays too.
fn check_name(name: &str) -> Result<()> {
    let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_');
    if name.len() > 32 || !name.starts_with(|c: char| c.is_ascii_lowercase()) || !name.bytes().all(is_plain) {
        refuse!(BAD_REQUEST, "A name has up to 32 small letters, digits, '-' and '_', and starts with a letter");
    }
    if TAKEN.contains(&name) || name.starts_with("systemd-") {
        refuse!(BAD_REQUEST, "Linux systems use the name {name} themselves. Take another");
    }
    Ok(())
}
