//! The API. See [`hangar_types::api`], and [`hangar_link::host`] for what hosts use.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use hangar_link::host::{BAY, CONNECTIONS, FromHost, HOST, Join, Joined};
use hangar_types::api::{
    About, Backup, BeginSignIn, ChangeHost, ChangeLimits, ChangePassword, ChangePerson, ChangeTeam, Changed, Code, Entry, Event,
    Everything, Failure, FinishSignIn, GoTo, Host, LimitsOf, MoveBay, NewBay, NewHost, NewPerson, NewSize, NewTeam, Opening, OwnLimits,
    OwnedBay, PATH, Person, Rebuild, Redeem, Restore, Search, Session, SetTemplate, SignIn, SignOut, Team, Ways,
};
use hangar_types::{Bay, Template};
use tokio::sync::broadcast;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{Interval, interval, sleep};
use tokio_stream::wrappers::UnboundedReceiverStream;

use crate::bays::{Bays, Dialler, Origin, Owner};
use crate::browser::{self, Browsers};
use crate::error::{Error, Result, refuse};
use crate::hosts::Hosts;
use crate::hub::join;
use crate::limits::Limits;
use crate::listen::Client;
use crate::metrics;
use crate::oidc::RETURN;
use crate::people::{Caller, People};
use crate::record::Record;
use crate::teams::Teams;
use crate::templates::Templates;

/// How often something is sent. Proxies end connections on which nothing is said for a minute.
const PING: Duration = Duration::from_secs(25);

/// The most bytes of a message. Nobody sends as much, and nobody can fill the server's memory.
const MAX_MESSAGE: usize = 1 << 20;

/// Changes come in groups. Those within this time are told together.
const TIME_TO_GATHER: Duration = Duration::from_millis(50);

pub struct App {
    pub people: People,
    pub hosts: Hosts,
    pub record: Record,
    pub teams: Teams,
    pub limits: Limits,
    pub templates: Templates,
    pub bays: Bays,
    pub browsers: Browsers,
    /// Whether requests come from a proxy, which says for whom.
    pub has_proxy: bool,
}

pub type Shared = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/sign-in", get(ways).post(sign_in))
        .route("/sign-in/provider", post(begin_sign_in))
        .route("/sign-in/provider/code", post(finish_sign_in))
        .route("/sign-in/code", post(redeem))
        .route("/sign-out", post(sign_out))
        .route("/me", get(me))
        .route("/me/password", put(change_password))
        .route("/me/limits", get(own_limits))
        .route("/server", get(about))
        .route("/changes", get(changes))
        .route("/own-bays", get(own_bays))
        .route("/bays", get(bays).post(create_bay))
        // A bay may have this name too.
        .route("/bays/watch", get(watch_bays).delete(async |app, caller| remove_bay(app, caller, Path("watch".into())).await))
        .route("/bays/{name}", delete(remove_bay))
        .route("/bays/{name}/start", post(start_bay))
        .route("/bays/{name}/stop", post(stop_bay))
        .route("/bays/{name}/suspend", post(suspend_bay))
        .route("/bays/{name}/rebuild", post(rebuild_bay))
        .route("/bays/{name}/size", put(resize_bay))
        .route("/bays/{name}/backup", post(back_up_bay))
        .route("/bays/{name}/connection", get(connect_bay))
        .route("/backups", get(backups))
        .route("/backups/{id}", delete(remove_backup))
        .route("/backups/{id}/restore", post(restore_backup))
        .route("/people", get(people).post(add_person))
        .route("/people/{name}", patch(change_person).delete(remove_person))
        .route("/people/{name}/code", post(new_code))
        .route("/hosts", get(hosts).post(add_host))
        .route("/hosts/join", post(join_host))
        .route("/hosts/{name}", patch(change_host).delete(remove_host))
        .route("/teams", get(teams).post(add_team))
        .route("/teams/{name}", patch(change_team).delete(remove_team))
        .route("/limits", get(limits).patch(change_limits))
        .route("/templates", get(templates))
        .route("/templates/{name}", put(set_template).delete(remove_template))
        .route("/record", get(record))
        .route("/all-bays", get(all_bays))
        .route("/all-bays/{owner}/{name}", delete(remove_any_bay))
        .route("/all-bays/{owner}/{name}/stop", post(stop_any_bay))
        .route("/all-bays/{owner}/{name}/move", post(move_bay))
        .route("/all-backups", get(all_backups))
        .route("/all-backups/{id}", delete(remove_any_backup))
        .route("/all-backups/{id}/restore", post(restore_any_backup))
        .merge(browser::for_sessions())
        .merge(for_hosts())
        .fallback(unknown)
        .layer(map_response(keep_nowhere));
    let pages = Router::new().route(RETURN, get(browser::return_from_provider)).fallback(browser::file);
    Router::new().route("/health", get(|| async { "ok" })).merge(pages).nest(PATH, api).with_state(app)
}

/// Only what a company's own monitoring reads.
pub fn router_for_metrics(app: Arc<App>) -> Router {
    let read = async |State(app): Shared| metrics::read(&app).await.map(|text| ([(header::CONTENT_TYPE, metrics::TYPE)], text));
    Router::new().route("/metrics", get(read)).with_state(app)
}

/// Only what hosts use, for those that can reach nothing else of this server.
pub fn router_for_hosts(app: Arc<App>) -> Router {
    Router::new().nest(PATH, for_hosts()).fallback(unknown).with_state(app)
}

fn for_hosts() -> Router<Arc<App>> {
    Router::new()
        .route(HOST, get(host_connection))
        .route(BAY, get(bay_connection))
        .route(&format!("{CONNECTIONS}{{id}}"), get(host_connected))
}

/// Browsers would otherwise keep answers, for whoever uses the computer next.
async fn keep_nowhere(mut response: Response) -> Response {
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn unknown() -> Response {
    (StatusCode::NOT_FOUND, Json(Failure { error: "This server doesn't know this request. It may be of an earlier version".into() }))
        .into_response()
}

fn token(headers: &HeaderMap) -> Result<&str> {
    let Some(token) = headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")) else {
        refuse!(UNAUTHORIZED, "You are not signed in");
    };
    Ok(token)
}

impl FromRequestParts<Arc<App>> for Caller {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self> {
        let From(address) = From::from_request_parts(parts, app).await.unwrap_or_else(|never| match never {});
        let in_cookie = if parts.headers.contains_key(header::AUTHORIZATION) { None } else { app.browsers.token(parts)? };
        let token = match &in_cookie {
            Some(token) => token,
            None => token(&parts.headers)?,
        };
        app.people.caller(token, address).await
    }
}

/// A caller that is no browser. So a page that someone else has got to can't use its person's session to get into bays.
struct Program(Caller);

impl FromRequestParts<Arc<App>> for Program {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self> {
        token(&parts.headers)?;
        Caller::from_request_parts(parts, app).await.map(Self)
    }
}

/// A caller who is an administrator.
struct Admin(Caller);

impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self> {
        let caller = Caller::from_request_parts(parts, app).await?;
        if !caller.is_admin {
            refuse!(FORBIDDEN, "Only an administrator can do that");
        }
        Ok(Self(caller))
    }
}

/// Where a request comes from.
pub struct From(pub String);

impl FromRequestParts<Arc<App>> for From {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> std::result::Result<Self, Infallible> {
        // A proxy adds the address that it sees at the end. The ones before are whatever the client says.
        let told = parts.headers.get_all("x-forwarded-for").iter().next_back().and_then(|value| value.to_str().ok()?.rsplit(',').next());
        let address =
            parts.extensions.get::<ConnectInfo<Client>>().map(|ConnectInfo(Client(address))| address.ip().to_canonical().to_string());
        Ok(Self(match told {
            Some(told) if app.has_proxy => told.trim().to_owned(),
            _ => address.unwrap_or_default(),
        }))
    }
}

async fn sign_in(State(app): Shared, From(address): From, Json(body): Json<SignIn>) -> Result<Json<Session>> {
    Ok(Json(app.people.sign_in(&body.name, body.password, &body.computer, &address).await?))
}

async fn ways(State(app): Shared) -> Json<Ways> {
    Json(app.people.ways())
}

async fn begin_sign_in(State(app): Shared, From(address): From, headers: HeaderMap, Json(begin): Json<BeginSignIn>) -> Result<Json<GoTo>> {
    let caller = match token(&headers) {
        Ok(token) => Some(app.people.caller(token, address.clone()).await?),
        Err(_) => None,
    };
    Ok(Json(GoTo { address: app.people.begin(begin, caller, &address).await? }))
}

async fn finish_sign_in(State(app): Shared, From(address): From, Json(finish): Json<FinishSignIn>) -> Result<Json<Session>> {
    Ok(Json(app.people.finish(finish, &address).await?))
}

async fn redeem(State(app): Shared, From(address): From, Json(body): Json<Redeem>) -> Result<Json<Session>> {
    Ok(Json(app.people.redeem(&body.code, body.password, &body.computer, &address).await?))
}

async fn sign_out(State(app): Shared, caller: Caller, Json(body): Json<SignOut>) -> Result<impl IntoResponse> {
    app.people.sign_out(&caller, body.everywhere).await?;
    Ok((app.browsers.forget(), Json(())))
}

async fn me(State(app): Shared, caller: Caller) -> Result<Json<Person>> {
    Ok(Json(app.people.get(caller.id).await?))
}

async fn own_limits(State(app): Shared, caller: Caller) -> Result<Json<OwnLimits>> {
    Ok(Json(app.limits.of(caller.id).await?))
}

async fn about(State(app): Shared, _: Caller) -> Result<Json<About>> {
    Ok(Json(About {
        version: env!("CARGO_PKG_VERSION").into(),
        types: app.bays.types().to_vec(),
        only_named_templates: app.templates.has_only_named(),
        sizes: app.bays.sizes().await?,
        backups: app.bays.backup_rules(),
        keep_record: app.record.days(),
    }))
}

async fn change_password(State(app): Shared, caller: Caller, Json(body): Json<ChangePassword>) -> Result<Json<()>> {
    Ok(Json(app.people.change_password(&caller, body.old, body.new).await?))
}

async fn bays(State(app): Shared, caller: Caller) -> Result<Json<Everything>> {
    Ok(Json(app.bays.everything_now(caller.id).await?))
}

async fn own_bays(State(app): Shared, caller: Caller) -> Result<Json<Vec<OwnedBay>>> {
    Ok(Json(app.bays.owned_by(Some(caller.id)).await?))
}

type ToClient = SplitSink<WebSocket, Message>;

/// Waits for a change to the bays of this person, or of anyone if none is given. Returns false if the client is gone.
async fn has_changed(changes: &mut broadcast::Receiver<i64>, person: Option<i64>, ping: &mut Interval, to_client: &mut ToClient) -> bool {
    loop {
        tokio::select! {
            change = changes.recv() => {
                if change.is_ok_and(|changed| person.is_some_and(|person| person != changed)) {
                    continue;
                }
                sleep(TIME_TO_GATHER).await;
                return true;
            }
            _ = ping.tick() => {
                if to_client.send(Message::Ping(Bytes::new())).await.is_err() {
                    return false;
                }
            }
        }
    }
}

async fn changes(State(app): Shared, caller: Caller, socket: WebSocketUpgrade) -> Response {
    socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |socket| {
        let (mut to_client, mut from_client) = socket.split();
        let telling = async {
            let mut changes = app.bays.changes();
            let mut ping = interval(PING);
            let person = (!caller.is_admin).then_some(caller.id);
            loop {
                // Those that came while it waited are in this one.
                changes = changes.resubscribe();
                let text = serde_json::to_string(&Changed::Bays).unwrap_or_default();
                if to_client.send(Message::text(text)).await.is_err() || !has_changed(&mut changes, person, &mut ping, &mut to_client).await
                {
                    return;
                }
            }
        };
        tokio::select! {
            () = telling => {}
            () = async { while let Some(Ok(_)) = from_client.next().await {} } => {}
            () = app.people.session_ends(&caller) => {}
        }
    })
}

async fn watch_bays(State(app): Shared, caller: Caller, socket: WebSocketUpgrade) -> Response {
    socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |socket| {
        let (mut to_client, mut from_client) = socket.split();
        let telling = async {
            let mut changes = app.bays.changes();
            let mut last = None;
            let mut ping = interval(PING);
            loop {
                let Ok(everything) = app.bays.everything(caller.id).await else { return };
                if last.as_ref() != Some(&everything) {
                    let Ok(text) = serde_json::to_string(&everything) else { return };
                    if to_client.send(Message::text(text)).await.is_err() {
                        return;
                    }
                    last = Some(everything);
                }
                if !has_changed(&mut changes, Some(caller.id), &mut ping, &mut to_client).await {
                    return;
                }
            }
        };
        tokio::select! {
            () = telling => {}
            () = async { while let Some(Ok(_)) = from_client.next().await {} } => {}
            () = app.people.session_ends(&caller) => {}
        }
    })
}

/// Answers with what the work tells, as events on lines of their own. The work goes on if nobody listens any more.
fn follow<F: Future<Output = Result<()>> + Send + 'static>(work: impl FnOnce(UnboundedSender<Event>) -> F) -> Response {
    let (sender, mut events) = unbounded_channel();
    let work = work(sender.clone());
    tokio::spawn(async move {
        let last = match work.await {
            Ok(()) => Event::Done,
            Err(error) => Event::Failed(error.text()),
        };
        let _ = sender.send(last);
    });
    let (to_body, body) = unbounded_channel();
    tokio::spawn(async move {
        let mut ping = interval(PING);
        loop {
            let (line, is_last) = tokio::select! {
                event = events.recv() => match event {
                    Some(event) => (serde_json::to_string(&event).unwrap_or_default(), !matches!(event, Event::Progress(_))),
                    None => return,
                },
                _ = ping.tick() => (String::new(), false),
            };
            if to_body.send(std::result::Result::<_, Infallible>::Ok(line + "\n")).is_err() || is_last {
                return;
            }
        }
    });
    ([(header::CONTENT_TYPE, "application/x-ndjson")], Body::from_stream(UnboundedReceiverStream::new(body))).into_response()
}

fn to(sender: UnboundedSender<Event>) -> impl FnMut(String) + Send {
    move |text| drop(sender.send(Event::Progress(text)))
}

async fn create_bay(State(app): Shared, caller: Caller, Json(new): Json<NewBay>) -> Result<Response> {
    let source = app.templates.find(&new.template).await?;
    let owner = Owner { id: caller.id, name: caller.name.clone() };
    let creation = app.bays.begin(&caller.actor(), owner, new, Origin::Template(source)).await?;
    Ok(follow(move |sender| async move { app.bays.create(creation, to(sender)).await }))
}

async fn rebuild_bay(State(app): Shared, caller: Caller, Path(name): Path<String>, Json(body): Json<Rebuild>) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    let source = app.templates.find(body.template.as_ref().unwrap_or(&row.template)).await?;
    Ok(follow(move |sender| async move { app.bays.rebuild(&caller.actor(), &row, source, to(sender)).await }))
}

async fn start_bay(State(app): Shared, caller: Caller, Path(name): Path<String>) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    Ok(follow(move |sender| async move { app.bays.start(&caller.actor(), &row, to(sender)).await }))
}

async fn stop_bay(State(app): Shared, caller: Caller, Path(name): Path<String>) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    Ok(follow(move |_| async move { app.bays.stop(&caller.actor(), &row).await }))
}

async fn suspend_bay(State(app): Shared, caller: Caller, Path(name): Path<String>) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    Ok(follow(move |_| async move { app.bays.suspend(&caller.actor(), &row).await }))
}

async fn resize_bay(State(app): Shared, caller: Caller, Path(name): Path<String>, Json(size): Json<NewSize>) -> Result<Json<Bay>> {
    Ok(Json(app.bays.resize(&caller.actor(), &app.bays.find(caller.id, &name).await?, size).await?))
}

async fn back_up_bay(State(app): Shared, caller: Caller, Path(name): Path<String>) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    Ok(follow(move |sender| async move { app.bays.back_up(&caller.actor(), &row, to(sender)).await }))
}

async fn backups(State(app): Shared, caller: Caller) -> Result<Json<Vec<Backup>>> {
    Ok(Json(app.bays.backups(Some(caller.id)).await?))
}

async fn all_backups(State(app): Shared, _: Admin) -> Result<Json<Vec<Backup>>> {
    Ok(Json(app.bays.backups(None).await?))
}

async fn restore(app: Arc<App>, by: Caller, owner: Option<i64>, id: &str, body: Restore) -> Result<Response> {
    let creation = app.bays.begin_from(&by.actor(), app.bays.find_backup(owner, id).await?, body.name).await?;
    Ok(follow(move |sender| async move { app.bays.create(creation, to(sender)).await }))
}

async fn restore_backup(State(app): Shared, caller: Caller, Path(id): Path<String>, Json(body): Json<Restore>) -> Result<Response> {
    let owner = caller.id;
    restore(app, caller, Some(owner), &id, body).await
}

async fn restore_any_backup(State(app): Shared, Admin(by): Admin, Path(id): Path<String>, Json(body): Json<Restore>) -> Result<Response> {
    restore(app, by, None, &id, body).await
}

async fn remove_backup(State(app): Shared, caller: Caller, Path(id): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.bays.remove_backup(&caller.actor(), &app.bays.find_backup(Some(caller.id), &id).await?).await?))
}

async fn remove_any_backup(State(app): Shared, Admin(by): Admin, Path(id): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.bays.remove_backup(&by.actor(), &app.bays.find_backup(None, &id).await?).await?))
}

async fn remove_bay(State(app): Shared, caller: Caller, Path(name): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.bays.remove(&caller.actor(), &app.bays.find(caller.id, &name).await?).await?))
}

async fn connect_bay(State(app): Shared, Program(caller): Program, Path(name): Path<String>, socket: WebSocketUpgrade) -> Result<Response> {
    let row = app.bays.find(caller.id, &name).await?;
    Ok(socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |mut client| {
        let (sender, mut progress) = unbounded_channel();
        let opened = {
            let opening = app.bays.connect(&caller, &row, move |text| drop(sender.send(text)));
            tokio::pin!(opening);
            loop {
                tokio::select! {
                    biased;
                    Some(text) = progress.recv() => tell(&mut client, &Opening::Progress(text)).await,
                    opened = &mut opening => break opened,
                }
            }
        };
        match opened {
            Ok(bay) => {
                tokio::select! {
                    () = join(client, bay) => {}
                    () = app.people.session_ends(&caller) => {}
                }
            }
            Err(error) => tell(&mut client, &Opening::Failed(error.text())).await,
        }
    }))
}

/// Nothing is done if the client is gone, as the next read or write notices.
async fn tell(client: &mut WebSocket, opening: &Opening) {
    let text = serde_json::to_string(opening).unwrap_or_default();
    let _ = client.send(Message::text(text)).await;
}

async fn people(State(app): Shared, _: Admin) -> Result<Json<Vec<Person>>> {
    Ok(Json(app.people.list().await?))
}

async fn add_person(State(app): Shared, Admin(by): Admin, Json(new): Json<NewPerson>) -> Result<Json<Code>> {
    Ok(Json(app.people.add(&by.actor(), &new.name, new.is_admin).await?))
}

async fn change_person(
    State(app): Shared,
    Admin(by): Admin,
    Path(name): Path<String>,
    Json(change): Json<ChangePerson>,
) -> Result<Json<()>> {
    Ok(Json(app.people.change(&by.actor(), &name, change).await?))
}

async fn remove_person(State(app): Shared, Admin(by): Admin, Path(name): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.people.remove(&by.actor(), &name).await?))
}

async fn new_code(State(app): Shared, Admin(by): Admin, Path(name): Path<String>) -> Result<Json<Code>> {
    Ok(Json(app.people.new_code(&by.actor(), &name).await?))
}

async fn teams(State(app): Shared, _: Admin) -> Result<Json<Vec<Team>>> {
    Ok(Json(app.teams.list().await?))
}

async fn add_team(State(app): Shared, Admin(by): Admin, Json(new): Json<NewTeam>) -> Result<Json<()>> {
    Ok(Json(app.teams.add(&by.actor(), &new).await?))
}

async fn change_team(State(app): Shared, Admin(by): Admin, Path(name): Path<String>, Json(change): Json<ChangeTeam>) -> Result<Json<()>> {
    Ok(Json(app.teams.follow(&by.actor(), &name, change.group.as_deref()).await?))
}

async fn remove_team(State(app): Shared, Admin(by): Admin, Path(name): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.teams.remove(&by.actor(), &name).await?))
}

async fn limits(State(app): Shared, _: Admin) -> Result<Json<Vec<LimitsOf>>> {
    Ok(Json(app.limits.list().await?))
}

async fn change_limits(State(app): Shared, Admin(by): Admin, Json(change): Json<ChangeLimits>) -> Result<Json<()>> {
    Ok(Json(app.limits.change(&by.actor(), change).await?))
}

async fn templates(State(app): Shared, _: Caller) -> Result<Json<Vec<Template>>> {
    Ok(Json(app.templates.list().await?))
}

async fn set_template(State(app): Shared, Admin(by): Admin, Path(name): Path<String>, Json(new): Json<SetTemplate>) -> Result<Json<()>> {
    Ok(Json(app.templates.set(&by.actor(), &name, &new.image).await?))
}

async fn remove_template(State(app): Shared, Admin(by): Admin, Path(name): Path<String>) -> Result<Json<()>> {
    Ok(Json(app.templates.remove(&by.actor(), &name).await?))
}

async fn hosts(State(app): Shared, _: Admin) -> Result<Json<Vec<Host>>> {
    Ok(Json(app.hosts.list(|id| app.bays.is_connected(id)).await?))
}

async fn add_host(State(app): Shared, Admin(by): Admin, Json(new): Json<NewHost>) -> Result<Json<Code>> {
    Ok(Json(app.hosts.add(&by.actor(), &new.name).await?))
}

async fn join_host(State(app): Shared, From(address): From, Json(body): Json<Join>) -> Result<Json<Joined>> {
    Ok(Json(app.hosts.join(&body.code, &address).await?))
}

async fn remove_host(State(app): Shared, Admin(by): Admin, Path(name): Path<String>) -> Result<Json<()>> {
    let id = app.hosts.remove(&by.actor(), &name).await?;
    app.bays.hosts.end(&id);
    Ok(Json(()))
}

async fn all_bays(State(app): Shared, _: Admin) -> Result<Json<Vec<OwnedBay>>> {
    Ok(Json(app.bays.owned_by(None).await?))
}

async fn record(State(app): Shared, _: Admin, Query(search): Query<Search>) -> Result<Json<Vec<Entry>>> {
    Ok(Json(app.record.find(&search).await?))
}

async fn stop_any_bay(State(app): Shared, Admin(by): Admin, Path((owner, name)): Path<(String, String)>) -> Result<Response> {
    let row = app.bays.find(app.people.find(&owner).await?, &name).await?;
    Ok(follow(move |_| async move { app.bays.stop(&by.actor(), &row).await }))
}

async fn move_bay(
    State(app): Shared,
    Admin(by): Admin,
    Path((owner, name)): Path<(String, String)>,
    Json(to): Json<MoveBay>,
) -> Result<Response> {
    let row = app.bays.find(app.people.find(&owner).await?, &name).await?;
    Ok(follow(move |sender| async move { app.bays.move_to(&by.actor(), &row, to.host.as_deref(), self::to(sender)).await }))
}

async fn change_host(State(app): Shared, Admin(by): Admin, Path(name): Path<String>, Json(change): Json<ChangeHost>) -> Result<Json<()>> {
    Ok(Json(app.hosts.change(&by.actor(), &name, change).await?))
}

async fn remove_any_bay(State(app): Shared, Admin(by): Admin, Path((owner, name)): Path<(String, String)>) -> Result<Json<()>> {
    let row = app.bays.find(app.people.find(&owner).await?, &name).await?;
    Ok(Json(app.bays.remove(&by.actor(), &row).await?))
}

async fn host_connection(State(app): Shared, headers: HeaderMap, socket: WebSocketUpgrade) -> Result<Response> {
    let token = token(&headers)?;
    if let Some(bay_type) = app.bays.templates_for(token) {
        let serve = async move |socket| app.bays.templates.serve(bay_type, socket, |_| (), async |_| Ok(())).await;
        return Ok(socket.max_message_size(MAX_MESSAGE).on_upgrade(serve));
    }
    let id = app.hosts.find(token).await?;
    Ok(socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |socket| {
        let is_new = |_: &_| {
            let app = app.clone();
            tokio::spawn(async move {
                if let Err(error) = app.bays.clear_host(id).await {
                    log::error!("Couldn't remove what a host was to remove: {}", error.text());
                }
            });
        };
        let told = async |message| {
            if let FromHost::Machine(machine) = message {
                app.hosts.describe(id, &machine).await?;
                app.bays.describe(id, machine);
            }
            Ok(())
        };
        app.bays.hosts.serve(id, socket, is_new, told).await;
    }))
}

async fn bay_connection(State(app): Shared, headers: HeaderMap, socket: WebSocketUpgrade) -> Result<Response> {
    let (id, owner) = app.bays.by_token(token(&headers)?).await?;
    Ok(socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |socket| {
        let told = async |message| {
            match message {
                FromHost::Bay(report) => app.bays.reported(&id, owner, &report).await?,
                FromHost::Used(used) => app.bays.uses(&id, owner, used),
                FromHost::Machine(_) | FromHost::Answer { .. } => {}
            }
            Ok(())
        };
        app.bays.connected.serve(id.clone(), socket, |_| app.bays.changed(owner), told).await;
        app.bays.changed(owner);
    }))
}

async fn host_connected(
    State(app): Shared,
    headers: HeaderMap,
    Path(connection): Path<String>,
    socket: WebSocketUpgrade,
) -> Result<Response> {
    let token = token(&headers)?;
    let dialler = match app.bays.templates_for(token) {
        Some(bay_type) => Dialler::Templates(bay_type),
        None => Dialler::Bay(app.bays.by_token(token).await?.0),
    };
    let waiting = app.bays.awaited(&connection, &dialler)?;
    Ok(socket.max_message_size(MAX_MESSAGE).on_upgrade(async move |socket| drop(waiting.send(socket))))
}
