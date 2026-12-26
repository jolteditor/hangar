//! What a server is asked and answers over HTTPS, below [`PATH`]. Requests carry the token of a session, as a bearer token. A browser has it
//! as a cookie instead, which counts only for requests of the server's own pages.
//!
//! What takes longer, such as making a bay, answers with an [`Event`] on each line, and with empty lines in between.

use serde::{Deserialize, Deserializer, Serialize};

use crate::{Bay, BayType, Environment, Size};

pub const PATH: &str = "/api/v1";

/// The answer to a request that failed.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Failure {
    /// For the person to read.
    pub error: String,
}

/// How something goes that takes a while. The last one is either of the other two.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// What is being done, for the person who waits.
    Progress(String),
    Done,
    /// Why it failed.
    Failed(String),
}

/// `GET /sign-in`: how people sign in here.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Ways {
    /// What the provider of the company's accounts is called, if there is one.
    pub provider: Option<String>,
    /// Whether everyone can have a password. If not, only a few can, for when the provider doesn't work.
    pub has_passwords: bool,
}

/// `POST /sign-in/provider` answers with [`GoTo`]. After that, the person gets a code, for [`FinishSignIn`].
///
/// With the token of a session, or with a code that an administrator passed on, it is for that account from now on.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct BeginSignIn {
    /// The SHA-256 hash of [`FinishSignIn::verifier`], in hexadecimal.
    pub challenge: String,
    /// The port of `127.0.0.1` where the browser is to go with `/?code=` when it is done. Without one, it shows the code.
    pub port: Option<u16>,
    pub code: Option<String>,
    pub computer: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct GoTo {
    /// Where the person signs in, with a browser.
    pub address: String,
}

/// `POST /sign-in/provider/code` answers with a [`Session`].
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct FinishSignIn {
    pub code: String,
    /// Something random, that shows that it is for who began.
    pub verifier: String,
}

/// `POST /sign-in` answers with a [`Session`].
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct SignIn {
    pub name: String,
    pub password: String,
    /// Names the computer, for the person to know the session by.
    pub computer: String,
}

/// `POST /sign-in/code` answers with a [`Session`]. The code is one that an administrator passed on, and works once.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Redeem {
    pub code: String,
    /// The password that the person chose.
    pub password: String,
    pub computer: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Session {
    pub token: String,
    pub person: Person,
}

/// `POST /browser/sign-in/provider` answers with [`GoTo`]. For browsers, there are also `POST /browser/sign-in`, which takes a [`SignIn`],
/// and `POST /browser/sign-in/code`, which takes a [`Redeem`]. All of them have the browser keep the session itself, where no page can read
/// it. The last two answer with the [`Person`].
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct BrowserSignIn {
    /// One that an administrator passed on. The company's account is for that person from now on.
    pub code: Option<String>,
    /// Whether it is for who is signed in from now on.
    #[serde(default)]
    pub link: bool,
    pub computer: String,
}

/// `GET /me`, and of everyone for administrators: `GET /people`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Person {
    pub name: String,
    pub is_admin: bool,
    /// Someone who isn't can't sign in, and their bays stay.
    pub is_enabled: bool,
    /// Whether they have chosen a password yet.
    pub has_password: bool,
    /// Whether they sign in with the company's account.
    #[serde(default)]
    pub has_provider: bool,
    #[serde(default)]
    pub team: Option<String>,
    /// In seconds since 1970.
    pub created: u64,
}

/// `POST /sign-out`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct SignOut {
    /// Ends all sessions of the person.
    pub everywhere: bool,
}

/// `PUT /me/password`. Ends the person's other sessions.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ChangePassword {
    pub old: String,
    pub new: String,
}

/// `GET /bays`: what the person has. `GET /bays/watch` is a WebSocket with it as text, now and after each change.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Everything {
    pub bays: Vec<Bay>,
    pub environments: Vec<Environment>,
}

/// `GET /changes` is a WebSocket. It tells of changes as text, so that a program knows when to ask again. The first ones come at once.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Changed {
    /// Something about the person's bays or backups, or about anyone's for administrators.
    Bays,
}

/// `GET /server`: what there is here, for everyone who is signed in.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct About {
    pub version: String,
    /// Which types of bays people can have.
    pub types: Vec<BayType>,
    /// Whether bays can be made only from the templates that `GET /templates` lists, and not from any image.
    pub only_named_templates: bool,
    /// The sizes of a new bay. None while no host could have one.
    pub sizes: Option<Sizes>,
    /// None if bays aren't backed up here.
    pub backups: Option<BackupRules>,
    /// For how many days the record is kept.
    pub keep_record: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Sizes {
    /// What a bay gets unless the person says otherwise.
    pub usual: Size,
    pub most: Size,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct BackupRules {
    /// After how many hours a bay gets another, if it ran in the meantime.
    pub every: u32,
    /// How many of each bay are kept.
    pub kept: u32,
    /// For how many days those of a deleted bay are kept.
    pub kept_of_deleted: u32,
}

/// `POST /bays`. Answers with events, as do `POST /bays/{name}/start`, `POST /bays/{name}/stop` and `POST /bays/{name}/suspend`, which take
/// nothing.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct NewBay {
    pub name: String,
    #[serde(rename = "type")]
    pub bay_type: BayType,
    pub template: String,
    #[serde(default)]
    pub size: NewSize,
}

/// `GET /bays/{name}/connection` is a WebSocket. It starts with these as text, until the last one, which is either of the other two.
/// After that, binary messages carry the bytes of a connection to the bay's agent. An empty one says that no more come from there.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Opening {
    /// What is being done, for the person who waits.
    Progress(String),
    /// The bay runs, and has a processor of this architecture.
    Ready { architecture: String },
    /// Why there is no connection.
    Failed(String),
}

/// What a VM is to have. The server decides on what isn't given. Also `PUT /bays/{name}/size`, which changes what is given.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct NewSize {
    /// In bytes.
    pub memory: Option<u64>,
    pub processors: Option<u8>,
    /// In bytes.
    #[serde(default)]
    pub disk: Option<u64>,
}

/// `POST /bays/{name}/rebuild`. Answers with events.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Rebuild {
    /// What the bay was made from if none is given.
    pub template: Option<String>,
}

/// `POST /people`, for administrators. Answers with a [`Code`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct NewPerson {
    pub name: String,
    #[serde(default)]
    pub is_admin: bool,
}

/// `PATCH /people/{name}`, for administrators.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ChangePerson {
    pub is_admin: Option<bool>,
    pub is_enabled: Option<bool>,
    /// Null takes them out of the team that they are in.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub team: Option<Option<String>>,
}

/// Tells null from what isn't given.
fn given<'de, T: Deserialize<'de>, D: Deserializer<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `GET /teams`, for administrators. `POST /teams` takes a [`NewTeam`], `PATCH /teams/{name}` a [`ChangeTeam`], and
/// `DELETE /teams/{name}` nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Team {
    pub name: String,
    /// The group at the company's provider whose people are in it. None if administrators say who is.
    #[serde(default)]
    pub group: Option<String>,
    /// The names of those in it. Nobody is in two.
    pub people: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct NewTeam {
    pub name: String,
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ChangeTeam {
    /// See [`Team::group`].
    pub group: Option<String>,
}

/// What bays may use together, or do use, those that are stopped included. None is no limit.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct BayLimits {
    /// How many there are.
    pub bays: Option<u64>,
    /// In bytes.
    pub memory: Option<u64>,
    pub processors: Option<u64>,
    /// In bytes.
    pub disk: Option<u64>,
    /// After how many seconds a bay is suspended to which nobody is connected, and in which nothing works. It is stopped if it can't be suspended.
    pub unused: Option<u64>,
}

/// Whom limits are for.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Whom {
    /// Each person who has none of their own.
    Everyone,
    /// All in the team together.
    Team(String),
    Person(String),
}

/// `PUT /templates/{name}`, for administrators, gives an image this name, or another image to the name. `DELETE /templates/{name}` takes
/// nothing. `GET /templates` answers everyone with each [`Template`](crate::Template) that they can use.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct SetTemplate {
    /// The name of an image, or of one of Hangar's own templates.
    pub image: String,
}

/// `GET /limits`, for administrators: those of everyone, of all teams, and of people who have their own.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct LimitsOf {
    pub whom: Whom,
    pub limits: BayLimits,
    /// What their bays use now. None for everyone.
    pub used: Option<BayLimits>,
}

/// `GET /me/limits`: what the person's bays may use, and what they use.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct OwnLimits {
    /// Those of everyone where the person has none of their own.
    pub person: LimitsOf,
    /// What all in their team may use together. None if they are in none.
    pub team: Option<LimitsOf>,
}

/// `PATCH /limits`, for administrators. What isn't given stays, and null takes a limit away. For a person, what applies to everyone
/// counts again then.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ChangeLimits {
    pub whom: Whom,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub bays: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub memory: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub processors: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub disk: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "given")]
    pub unused: Option<Option<u64>>,
}

/// Lets one person choose their password, or one machine join, once. For people, `POST /people/{name}/code` makes a new one.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Code {
    pub code: String,
    /// In seconds since 1970.
    pub expires: u64,
}

/// Something that was done: `GET /record`, for administrators, which takes a [`Search`] in its address. The newest are first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Entry {
    pub id: u64,
    /// In seconds since 1970.
    pub time: u64,
    /// The name of who did it. None if it was the server itself, or someone who isn't known.
    pub who: Option<String>,
    /// Where they did it from.
    pub address: Option<String>,
    /// What was done, such as `bay.create`. There may be others in later versions.
    pub action: String,
    /// What it was done to: a person's or a host's name, or a bay as in `ana/work`.
    pub about: Option<String>,
    pub details: Option<String>,
}

/// Which entries of the record are wanted.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Search {
    pub who: Option<String>,
    pub about: Option<String>,
    /// One or more, with commas between them. `bay.*` is all that begin with `bay.`.
    pub action: Option<String>,
    /// Only those older than the one with this ID.
    pub before: Option<u64>,
    /// How many. 100 if none is given, and 1000 at most.
    pub limit: Option<u32>,
}

/// `POST /hosts`, for administrators. Answers with a [`Code`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct NewHost {
    pub name: String,
}

/// A machine that runs bays: `GET /hosts`, for administrators.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Host {
    pub name: String,
    pub is_connected: bool,
    /// None until it has been connected. In bytes.
    pub memory: Option<u64>,
    pub processors: Option<u32>,
    pub architecture: Option<String>,
    /// How many bays are on it.
    pub bays: u32,
    /// Whether it gets new ones.
    #[serde(default = "yes")]
    pub is_open: bool,
}

fn yes() -> bool {
    true
}

/// `PATCH /hosts/{name}`, for administrators.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ChangeHost {
    pub is_open: bool,
}

/// A backup of a bay: `GET /backups`, or everyone's for administrators, `GET /all-backups`. `POST /bays/{name}/backup` makes one, and answers
/// with events.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Backup {
    pub id: String,
    /// The name of the person whom it belongs to.
    pub owner: String,
    /// The name of the bay when it was made.
    pub bay: String,
    /// What the bay's system was from.
    pub template: String,
    /// When it was made, in seconds since 1970.
    pub created: u64,
    /// How many bytes it takes. None if only the cluster knows.
    pub size: Option<u64>,
}

/// `POST /backups/{id}/restore`, or `/all-backups/{id}/restore` for administrators. Makes a new bay of it for whom it belongs to, and answers
/// with events.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Restore {
    /// What to call the bay. As it was called if none is given.
    pub name: Option<String>,
}

/// `POST /all-bays/{owner}/{name}/move`, for administrators. Answers with events. The bay is stopped for as long as that takes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct MoveBay {
    /// The host to move it to. The one with the most room if none is given.
    pub host: Option<String>,
}

/// Someone's bay: `GET /all-bays`, for administrators, and the person's own: `GET /own-bays`. `POST /all-bays/{owner}/{name}/stop` answers
/// with events.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct OwnedBay {
    /// The name of the person whom it belongs to.
    pub owner: String,
    /// The name of the host that it is on.
    pub host: String,
    /// When its last backup was made, in seconds since 1970.
    #[serde(default)]
    pub backup: Option<u64>,
    #[serde(default)]
    pub used: Used,
    /// The most that it could have where it is. None while its host isn't connected.
    #[serde(default)]
    pub most: Option<Size>,
    /// Whether it can be put aside with all that runs in it, rather than only be stopped.
    #[serde(default)]
    pub can_be_suspended: bool,
    #[serde(flatten)]
    pub bay: Bay,
}

/// What a bay uses, as it was measured last. None for what isn't known, such as the first two while it doesn't run.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Used {
    /// How many processors' time it took of late: 1.5 is one and a half.
    pub processors: Option<f64>,
    /// In bytes, without what is only kept of files in case they are read again.
    pub memory: Option<u64>,
    /// How many bytes are on its disks.
    pub disk: Option<u64>,
}
