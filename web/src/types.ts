// Made from crates/hangar-types by its test. See there.

/**
 * A Linux system that holds environments.
 */
export type Bay = { name: string, type: BayType, 
/**
 * What its system was made from: the name of a [`Template`], or an image.
 */
template: string, 
/**
 * Its processor's, as Rust names it: `aarch64` or `x86_64`.
 */
architecture: string, status: BayStatus, 
/**
 * When it was made, in seconds since 1970.
 */
created: number, 
/**
 * None for a container, which uses what there is.
 */
size: Size | null, 
/**
 * Folders of the computer that it shares from its next start on.
 */
shared: Array<Shared>, };

/**
 * Something with a name that bays can be made from.
 */
export type Template = { name: string, 
/**
 * The image that an administrator of the server gave this name. None for Hangar's own.
 */
image: string | null, };

/**
 * What a bay is made of.
 */
export type BayType = "vm" | "container";

export type BayStatus = "running" | "stopped" | "unavailable" | "suspended";

/**
 * What a VM, or any bay in a cluster, has from its next start on. One that runs may still have another.
 */
export type Size = { 
/**
 * In bytes.
 */
memory: number, processors: number, 
/**
 * How much its files may take, in bytes. None for as much as there is.
 */
disk: number | null, };

/**
 * A folder of the computer that a bay has too.
 */
export type Shared = { 
/**
 * On the computer.
 */
folder: string, 
/**
 * In the bay, with `~/` for its home.
 */
path: string, 
/**
 * Whether the bay can only read it.
 */
read_only: boolean, };

/**
 * A place in a bay with its own network, Docker and programs.
 */
export type Environment = { 
/**
 * The bay's name.
 */
bay: string, name: string, 
/**
 * Where its programs and terminals start, unless told otherwise.
 */
folder: string, status: EnvironmentStatus, 
/**
 * When it was made, in seconds since 1970.
 */
created: number, limits: Limits, };

export type EnvironmentStatus = "running" | "frozen" | "stopped";

/**
 * What all that runs in an environment may use together. None is no limit.
 */
export type Limits = { 
/**
 * In bytes.
 */
memory: number | null, 
/**
 * How many processors' time.
 */
processors: number | null, };

/**
 * The answer to a request that failed.
 */
export type Failure = { 
/**
 * For the person to read.
 */
error: string, };

/**
 * How something goes that takes a while. The last one is either of the other two.
 */
export type Event = { "progress": string } | "done" | { "failed": string };

/**
 * `GET /sign-in`: how people sign in here.
 */
export type Ways = { 
/**
 * What the provider of the company's accounts is called, if there is one.
 */
provider: string | null, 
/**
 * Whether everyone can have a password. If not, only a few can, for when the provider doesn't work.
 */
has_passwords: boolean, };

export type GoTo = { 
/**
 * Where the person signs in, with a browser.
 */
address: string, };

/**
 * `POST /sign-in` answers with a [`Session`].
 */
export type SignIn = { name: string, password: string, 
/**
 * Names the computer, for the person to know the session by.
 */
computer: string, };

/**
 * `POST /sign-in/code` answers with a [`Session`]. The code is one that an administrator passed on, and works once.
 */
export type Redeem = { code: string, 
/**
 * The password that the person chose.
 */
password: string, computer: string, };

/**
 * `POST /browser/sign-in/provider` answers with [`GoTo`]. For browsers, there are also `POST /browser/sign-in`, which takes a [`SignIn`],
 * and `POST /browser/sign-in/code`, which takes a [`Redeem`]. All of them have the browser keep the session itself, where no page can read
 * it. The last two answer with the [`Person`].
 */
export type BrowserSignIn = { 
/**
 * One that an administrator passed on. The company's account is for that person from now on.
 */
code: string | null, 
/**
 * Whether it is for who is signed in from now on.
 */
link: boolean, computer: string, };

/**
 * `GET /me`, and of everyone for administrators: `GET /people`.
 */
export type Person = { name: string, is_admin: boolean, 
/**
 * Someone who isn't can't sign in, and their bays stay.
 */
is_enabled: boolean, 
/**
 * Whether they have chosen a password yet.
 */
has_password: boolean, 
/**
 * Whether they sign in with the company's account.
 */
has_provider: boolean, team: string | null, 
/**
 * In seconds since 1970.
 */
created: number, };

/**
 * `POST /sign-out`.
 */
export type SignOut = { 
/**
 * Ends all sessions of the person.
 */
everywhere: boolean, };

/**
 * `PUT /me/password`. Ends the person's other sessions.
 */
export type ChangePassword = { old: string, new: string, };

/**
 * `GET /bays`: what the person has. `GET /bays/watch` is a WebSocket with it as text, now and after each change.
 */
export type Everything = { bays: Array<Bay>, environments: Array<Environment>, };

/**
 * `GET /changes` is a WebSocket. It tells of changes as text, so that a program knows when to ask again. The first ones come at once.
 */
export type Changed = "bays";

/**
 * `GET /server`: what there is here, for everyone who is signed in.
 */
export type About = { version: string, 
/**
 * Which types of bays people can have.
 */
types: Array<BayType>, 
/**
 * Whether bays can be made only from the templates that `GET /templates` lists, and not from any image.
 */
only_named_templates: boolean, 
/**
 * The sizes of a new bay. None while no host could have one.
 */
sizes: Sizes | null, 
/**
 * None if bays aren't backed up here.
 */
backups: BackupRules | null, 
/**
 * For how many days the record is kept.
 */
keep_record: number, };

export type Sizes = { 
/**
 * What a bay gets unless the person says otherwise.
 */
usual: Size, most: Size, };

export type BackupRules = { 
/**
 * After how many hours a bay gets another, if it ran in the meantime.
 */
every: number, 
/**
 * How many of each bay are kept.
 */
kept: number, 
/**
 * For how many days those of a deleted bay are kept.
 */
kept_of_deleted: number, };

/**
 * `POST /bays`. Answers with events, as do `POST /bays/{name}/start`, `POST /bays/{name}/stop` and `POST /bays/{name}/suspend`, which take
 * nothing.
 */
export type NewBay = { name: string, type: BayType, template: string, size: NewSize, };

/**
 * What a VM is to have. The server decides on what isn't given. Also `PUT /bays/{name}/size`, which changes what is given.
 */
export type NewSize = { 
/**
 * In bytes.
 */
memory: number | null, processors: number | null, 
/**
 * In bytes.
 */
disk: number | null, };

/**
 * `POST /bays/{name}/rebuild`. Answers with events.
 */
export type Rebuild = { 
/**
 * What the bay was made from if none is given.
 */
template: string | null, };

/**
 * `POST /people`, for administrators. Answers with a [`Code`].
 */
export type NewPerson = { name: string, is_admin: boolean, };

/**
 * `PATCH /people/{name}`, for administrators.
 */
export type ChangePerson = { is_admin: boolean | null, is_enabled: boolean | null, 
/**
 * Null takes them out of the team that they are in.
 */
team?: string | null | null, };

/**
 * `GET /teams`, for administrators. `POST /teams` takes a [`NewTeam`], `PATCH /teams/{name}` a [`ChangeTeam`], and
 * `DELETE /teams/{name}` nothing.
 */
export type Team = { name: string, 
/**
 * The group at the company's provider whose people are in it. None if administrators say who is.
 */
group: string | null, 
/**
 * The names of those in it. Nobody is in two.
 */
people: Array<string>, };

export type NewTeam = { name: string, group: string | null, };

export type ChangeTeam = { 
/**
 * See [`Team::group`].
 */
group: string | null, };

/**
 * What bays may use together, or do use, those that are stopped included. None is no limit.
 */
export type BayLimits = { 
/**
 * How many there are.
 */
bays: number | null, 
/**
 * In bytes.
 */
memory: number | null, processors: number | null, 
/**
 * In bytes.
 */
disk: number | null, 
/**
 * After how many seconds a bay is suspended to which nobody is connected, and in which nothing works. It is stopped if it can't be suspended.
 */
unused: number | null, };

/**
 * Whom limits are for.
 */
export type Whom = "everyone" | { "team": string } | { "person": string };

/**
 * `PUT /templates/{name}`, for administrators, gives an image this name, or another image to the name. `DELETE /templates/{name}` takes
 * nothing. `GET /templates` answers everyone with each [`Template`](crate::Template) that they can use.
 */
export type SetTemplate = { 
/**
 * The name of an image, or of one of Hangar's own templates.
 */
image: string, };

/**
 * `GET /limits`, for administrators: those of everyone, of all teams, and of people who have their own.
 */
export type LimitsOf = { whom: Whom, limits: BayLimits, 
/**
 * What their bays use now. None for everyone.
 */
used: BayLimits | null, };

/**
 * `GET /me/limits`: what the person's bays may use, and what they use.
 */
export type OwnLimits = { 
/**
 * Those of everyone where the person has none of their own.
 */
person: LimitsOf, 
/**
 * What all in their team may use together. None if they are in none.
 */
team: LimitsOf | null, };

/**
 * `PATCH /limits`, for administrators. What isn't given stays, and null takes a limit away. For a person, what applies to everyone
 * counts again then.
 */
export type ChangeLimits = { whom: Whom, bays?: number | null | null, memory?: number | null | null, processors?: number | null | null, disk?: number | null | null, unused?: number | null | null, };

/**
 * Lets one person choose their password, or one machine join, once. For people, `POST /people/{name}/code` makes a new one.
 */
export type Code = { code: string, 
/**
 * In seconds since 1970.
 */
expires: number, };

/**
 * Something that was done: `GET /record`, for administrators, which takes a [`Search`] in its address. The newest are first.
 */
export type Entry = { id: number, 
/**
 * In seconds since 1970.
 */
time: number, 
/**
 * The name of who did it. None if it was the server itself, or someone who isn't known.
 */
who: string | null, 
/**
 * Where they did it from.
 */
address: string | null, 
/**
 * What was done, such as `bay.create`. There may be others in later versions.
 */
action: string, 
/**
 * What it was done to: a person's or a host's name, or a bay as in `ana/work`.
 */
about: string | null, details: string | null, };

/**
 * Which entries of the record are wanted.
 */
export type Search = { who: string | null, about: string | null, 
/**
 * One or more, with commas between them. `bay.*` is all that begin with `bay.`.
 */
action: string | null, 
/**
 * Only those older than the one with this ID.
 */
before: number | null, 
/**
 * How many. 100 if none is given, and 1000 at most.
 */
limit: number | null, };

/**
 * `POST /hosts`, for administrators. Answers with a [`Code`].
 */
export type NewHost = { name: string, };

/**
 * A machine that runs bays: `GET /hosts`, for administrators.
 */
export type Host = { name: string, is_connected: boolean, 
/**
 * None until it has been connected. In bytes.
 */
memory: number | null, processors: number | null, architecture: string | null, 
/**
 * How many bays are on it.
 */
bays: number, 
/**
 * Whether it gets new ones.
 */
is_open: boolean, };

/**
 * `PATCH /hosts/{name}`, for administrators.
 */
export type ChangeHost = { is_open: boolean, };

/**
 * A backup of a bay: `GET /backups`, or everyone's for administrators, `GET /all-backups`. `POST /bays/{name}/backup` makes one, and answers
 * with events.
 */
export type Backup = { id: string, 
/**
 * The name of the person whom it belongs to.
 */
owner: string, 
/**
 * The name of the bay when it was made.
 */
bay: string, 
/**
 * What the bay's system was from.
 */
template: string, 
/**
 * When it was made, in seconds since 1970.
 */
created: number, 
/**
 * How many bytes it takes. None if only the cluster knows.
 */
size: number | null, };

/**
 * `POST /backups/{id}/restore`, or `/all-backups/{id}/restore` for administrators. Makes a new bay of it for whom it belongs to, and answers
 * with events.
 */
export type Restore = { 
/**
 * What to call the bay. As it was called if none is given.
 */
name: string | null, };

/**
 * `POST /all-bays/{owner}/{name}/move`, for administrators. Answers with events. The bay is stopped for as long as that takes.
 */
export type MoveBay = { 
/**
 * The host to move it to. The one with the most room if none is given.
 */
host: string | null, };

/**
 * Someone's bay: `GET /all-bays`, for administrators, and the person's own: `GET /own-bays`. `POST /all-bays/{owner}/{name}/stop` answers
 * with events.
 */
export type OwnedBay = { 
/**
 * The name of the person whom it belongs to.
 */
owner: string, 
/**
 * The name of the host that it is on.
 */
host: string, 
/**
 * When its last backup was made, in seconds since 1970.
 */
backup: number | null, used: Used, 
/**
 * The most that it could have where it is. None while its host isn't connected.
 */
most: Size | null, 
/**
 * Whether it can be put aside with all that runs in it, rather than only be stopped.
 */
can_be_suspended: boolean, name: string, type: BayType, 
/**
 * What its system was made from: the name of a [`Template`], or an image.
 */
template: string, 
/**
 * Its processor's, as Rust names it: `aarch64` or `x86_64`.
 */
architecture: string, status: BayStatus, 
/**
 * When it was made, in seconds since 1970.
 */
created: number, 
/**
 * None for a container, which uses what there is.
 */
size: Size | null, 
/**
 * Folders of the computer that it shares from its next start on.
 */
shared: Array<Shared>, };

/**
 * What a bay uses, as it was measured last. None for what isn't known, such as the first two while it doesn't run.
 */
export type Used = { 
/**
 * How many processors' time it took of late: 1.5 is one and a half.
 */
processors: number | null, 
/**
 * In bytes, without what is only kept of files in case they are read again.
 */
memory: number | null, 
/**
 * How many bytes are on its disks.
 */
disk: number | null, };
