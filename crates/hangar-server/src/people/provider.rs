//! People who sign in with the accounts of their company.

use std::sync::Arc;
use std::time::Duration;

use hangar_types::api::{BeginSignIn, BrowserSignIn, FinishSignIn, Session as NewSession, Ways};
use tokio::time::sleep;

use super::{COLUMNS, Caller, FREE_FOR_ADDRESS, People, Row, check_name, lock_admins, new_session};
use crate::db::Transaction;
use crate::error::{Result, refuse};
use crate::oidc::{Answer, Begun, Found, Link, Next, Place, Provider, Session, Who};
use crate::record::{Actor, note};
use crate::secrets;

/// How often it is looked whom to ask the provider about. It is asked once an hour about each.
const TIME_TO_LOOK: Duration = Duration::from_secs(30);

/// After so many failures in a row, the provider can't be reached.
const FAILURES: usize = 3;

impl People {
    pub fn ways(&self) -> Ways {
        Ways { provider: self.provider.as_ref().map(|provider| provider.name.clone()), has_passwords: self.passwords_for.is_empty() }
    }

    fn provider(&self) -> Result<&Arc<Provider>> {
        let Some(provider) = &self.provider else { refuse!(NOT_FOUND, "This server has no provider of accounts. Use a password") };
        Ok(provider)
    }

    /// Where the person has to go with a browser. If there is a caller, it is to be for their account.
    pub async fn begin(&self, begin: BeginSignIn, caller: Option<Caller>, address: &str) -> Result<String> {
        let Some(challenge) = decode_hex(&begin.challenge) else { refuse!(BAD_REQUEST, "The challenge is no hash") };
        let link = caller.map(|caller| Link { person: caller.id, code: None, session: None });
        let place = begin.port.map_or(Place::Page, Place::Port);
        self.go(Begun { challenge, place, computer: begin.computer, link }, begin.code, address).await
    }

    /// The same for the server's own pages. Also tells the secret, which the browser has to bring back.
    pub async fn begin_in_browser(&self, begin: BrowserSignIn, caller: Option<Caller>, address: &str) -> Result<(String, String)> {
        let verifier = secrets::token("sign-in")?;
        let link = caller.map(|caller| Link { person: caller.id, code: None, session: Some(caller.session) });
        let begun = Begun { challenge: secrets::hash(&verifier), place: Place::Browser, computer: begin.computer, link };
        Ok((self.go(begun, begin.code, address).await?, verifier))
    }

    async fn go(&self, mut begun: Begun, code: Option<String>, address: &str) -> Result<String> {
        let provider = self.provider()?;
        self.slowdown.attempt(&format!("address {address}"), FREE_FOR_ADDRESS)?;
        if let Some(code) = &code {
            let hash = secrets::hash(&code.to_lowercase());
            let mut tx = self.db.begin().await?;
            let person: Option<(i64,)> =
                sqlx::query_as("select person from codes where hash = $1 and expires > now()").bind(&hash).fetch_optional(&mut *tx).await?;
            let Some((person,)) = person else {
                refuse!(UNAUTHORIZED, "The code is wrong, or was used already, or is too old. An administrator can make another");
            };
            begun.link = Some(Link { person, code: Some(hash), session: None });
        }
        provider.begin(begun).await
    }

    pub async fn take_back(&self, answer: Answer) -> Result<Next> {
        self.provider()?.take_back(answer).await
    }

    pub async fn finish(&self, FinishSignIn { code, verifier }: FinishSignIn, address: &str) -> Result<NewSession> {
        let provider = self.provider()?;
        let key = format!("address {address}");
        self.slowdown.attempt(&key, FREE_FOR_ADDRESS)?;
        let (Begun { computer, link, .. }, Found { who, refresh }) = provider.finish(&code, &verifier)?;
        self.slowdown.succeeded(&key);
        let replaced = link.as_ref().and_then(|link| link.session);

        let mut tx = self.db.begin().await?;
        // Has two sign-ins of someone new take turns.
        sqlx::query("lock table identities in share row exclusive mode").execute(&mut *tx).await?;
        let known: Option<(i64, i64, String)> = sqlx::query_as(
            "select identities.id, people.id, name from identities join people on people.id = person where issuer = $1 and subject = $2",
        )
        .bind(&provider.issuer)
        .bind(&who.subject)
        .fetch_optional(&mut *tx)
        .await?;
        let actor = |name: &str| Actor { name: Some(name.to_owned()), address: Some(address.to_owned()) };
        let (identity, person) = match (known, link) {
            (Some((_, person, name)), Some(link)) if link.person != person => {
                refuse!(CONFLICT, "You are {name} here already when you sign in with {}", provider.name)
            }
            (Some((identity, person, _)), _) => (identity, person),
            (None, Some(link)) => {
                if let Some(code) = link.code {
                    let used = sqlx::query("delete from codes where hash = $1 and person = $2")
                        .bind(code)
                        .bind(link.person)
                        .execute(&mut *tx)
                        .await?;
                    if used.rows_affected() == 0 {
                        refuse!(UNAUTHORIZED, "The code was used already");
                    }
                }
                let name: Option<(String,)> =
                    sqlx::query_as("select name from people where id = $1").bind(link.person).fetch_optional(&mut *tx).await?;
                let Some((name,)) = name else { refuse!(UNAUTHORIZED, "The account was removed") };
                // Someone may have got another account there.
                sqlx::query("delete from identities where person = $1 and issuer = $2")
                    .bind(link.person)
                    .bind(&provider.issuer)
                    .execute(&mut *tx)
                    .await?;
                note(&mut tx, &actor(&name), "user.link", &name, &describe(provider, &who)).await?;
                (add_identity(&mut tx, provider, link.person, &who).await?, link.person)
            }
            (None, None) => {
                let Some(name) = new_name(&mut tx, provider, &who).await? else {
                    let text = format!("{} has no account", describe(provider, &who));
                    note(&mut tx, &Actor::unknown(address), "user.sign-in-failed", "", &text).await?;
                    tx.commit().await?;
                    refuse!(FORBIDDEN, "You have no account here. An administrator can add one, and give you a code for it");
                };
                let (person,): (i64,) = sqlx::query_as("insert into people (name, is_admin) values ($1, false) returning id")
                    .bind(&name)
                    .fetch_one(&mut *tx)
                    .await?;
                note(&mut tx, &actor(&name), "user.add", &name, &describe(provider, &who)).await?;
                (add_identity(&mut tx, provider, person, &who).await?, person)
            }
        };
        follow(&mut tx, provider, person, &who.groups).await?;
        let select = format!("select {COLUMNS} from people where id = $1 for share");
        let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(select)).bind(person).fetch_one(&mut *tx).await?;
        if !row.is_enabled {
            refuse!(FORBIDDEN, "Your account here is turned off");
        }
        let token = new_session(&mut tx, person, &computer).await?;
        sqlx::query("update sessions set identity = $1, refresh = $2, checked = now() where hash = $3")
            .bind(identity)
            .bind(refresh)
            .bind(secrets::hash(&token))
            .execute(&mut *tx)
            .await?;
        note(&mut tx, &actor(&row.name), "user.sign-in", &row.name, &format!("{computer}, with {}", provider.name)).await?;
        sqlx::query("delete from sessions where id = $1 and person = $2").bind(replaced).bind(person).execute(&mut *tx).await?;
        tx.commit().await?;
        let _ = self.ended.send(person);
        Ok(NewSession { token, person: row.into() })
    }

    /// Ends the sessions of those whom the provider doesn't let sign in any more, or hasn't said anything about for a day.
    pub async fn look_after_sessions(&self) {
        let Some(provider) = &self.provider else { return };
        loop {
            if let Err(error) = self.ask_provider(provider).await {
                log::error!("Couldn't ask {} whether people may still be signed in: {}", provider.name, error.text());
            }
            sleep(TIME_TO_LOOK).await;
        }
    }

    async fn ask_provider(&self, provider: &Arc<Provider>) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let due: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
            "select sessions.id, people.id, people.name, subject, refresh
             from sessions join identities on identities.id = identity join people on people.id = sessions.person
             where refresh is not null and checked < now() - interval '1 hour' and issuer = $1 order by checked",
        )
        .bind(&provider.issuer)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut failures = 0;
        for (session, person, name, subject, refresh) in due {
            match provider.ask_again(refresh, subject).await {
                Ok(Session::Active { refresh, who }) => {
                    failures = 0;
                    let mut tx = self.db.begin().await?;
                    sqlx::query("update sessions set checked = now(), refresh = coalesce($1, refresh) where id = $2")
                        .bind(refresh)
                        .bind(session)
                        .execute(&mut *tx)
                        .await?;
                    if let Some(who) = who {
                        follow(&mut tx, provider, person, &who.groups).await?;
                    }
                    tx.commit().await?;
                }
                Ok(Session::Ended) => {
                    failures = 0;
                    let mut tx = self.db.begin().await?;
                    sqlx::query("delete from sessions where id = $1").bind(session).execute(&mut *tx).await?;
                    let text = format!("{} doesn't let them sign in any more", provider.name);
                    note(&mut tx, &Actor::default(), "user.sign-out", &name, &text).await?;
                    tx.commit().await?;
                    let _ = self.ended.send(person);
                }
                Err(error) => {
                    log::error!("Couldn't ask {} about a session of {name}: {error:#}", provider.name);
                    failures += 1;
                    if failures == FAILURES {
                        break;
                    }
                }
            }
        }
        // Also those for which there is nothing to ask with.
        let mut tx = self.db.begin().await?;
        let old: Vec<(i64,)> =
            sqlx::query_as("delete from sessions where identity is not null and checked < now() - interval '1 day' returning person")
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        for (person,) in old {
            let _ = self.ended.send(person);
        }
        Ok(())
    }
}

/// For the record.
fn describe(provider: &Provider, who: &Who) -> String {
    format!("{} at {}", who.name.as_ref().unwrap_or(&who.subject), provider.name)
}

async fn add_identity(tx: &mut Transaction, provider: &Provider, person: i64, who: &Who) -> Result<i64> {
    let (id,) = sqlx::query_as("insert into identities (person, issuer, subject) values ($1, $2, $3) returning id")
        .bind(person)
        .bind(&provider.issuer)
        .bind(&who.subject)
        .fetch_one(&mut **tx)
        .await?;
    Ok(id)
}

/// What someone new is called here, like at the provider. None if they get no account.
async fn new_name(tx: &mut Transaction, provider: &Provider, who: &Who) -> Result<Option<String>> {
    if !provider.adds_people {
        return Ok(None);
    }
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_');
    let name = who.name.as_deref().unwrap_or_default().split('@').next().unwrap_or_default().to_lowercase();
    let name: String = name.chars().map(|c| if is_plain(c) { c } else { '-' }).take(28).collect();
    let name = name.trim_start_matches(|c: char| !c.is_ascii_lowercase()).trim_end_matches(['-', '_']);
    let name = if name.is_empty() { "person" } else { name };
    for number in 1..1000 {
        let new = if number == 1 { name.to_owned() } else { format!("{name}{number}") };
        if check_name(&new).is_err() {
            continue;
        }
        let other: Option<(bool,)> =
            sqlx::query_as("select exists (select from identities where person = people.id and issuer = $1) from people where name = $2")
                .bind(&provider.issuer)
                .bind(&new)
                .fetch_optional(&mut **tx)
                .await?;
        match other {
            None => return Ok(Some(new)),
            // Someone else at the provider.
            Some((true,)) => {}
            Some((false,)) => refuse!(
                CONFLICT,
                "There is an account named {new} here already, that isn't linked to {}. If it is yours, sign in with its password and \
                 link the two: on the page Account, or with hangar login --link. Otherwise ask an administrator",
                provider.name
            ),
        }
    }
    refuse!(CONFLICT, "Too many people are called {name} here")
}

/// Has the person be an administrator, and in a team, if their groups say so.
async fn follow(tx: &mut Transaction, provider: &Provider, person: i64, groups: &[String]) -> Result<()> {
    if let Some(admins) = &provider.admins {
        let is_admin = groups.contains(admins);
        lock_admins(tx).await?;
        // There is always someone who can sign in without the provider.
        let changed: Option<(String,)> = sqlx::query_as(
            "update people set is_admin = $1 where id = $2 and is_admin <> $1 and ($1 or exists (
                 select from people where id <> $2 and is_admin and is_enabled and password is not null
             )) returning name",
        )
        .bind(is_admin)
        .bind(person)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((name,)) = changed {
            let action = if is_admin { "user.promote" } else { "user.demote" };
            note(tx, &Actor::default(), action, &name, &format!("By their groups at {}", provider.name)).await?;
        }
    }
    // Who is in no such group leaves only a team that has one.
    let changed: Option<(String, Option<String>)> = sqlx::query_as(
        "with found as (
             select people.id, case
                 when mine.id is not null then mine.id
                 when now.provider_group is null then people.team
             end as team
             from people left join teams now on now.id = people.team
             left join lateral (select id from teams where provider_group = any ($1) order by name limit 1) mine on true
             where people.id = $2
         )
         update people set team = found.team from found where people.id = found.id and people.team is distinct from found.team
         returning people.name, (select teams.name from teams where teams.id = found.team)",
    )
    .bind(groups)
    .bind(person)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((name, team)) = changed {
        let details = team.map_or_else(|| "None".into(), |team| format!("To {team}"));
        note(tx, &Actor::default(), "user.change-team", &name, &format!("{details}, by their groups at {}", provider.name)).await?;
    }
    Ok(())
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    (0..32).map(|index| u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()).collect()
}
