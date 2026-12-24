//! Runs a server that seems to have been used for a while, for work on the web interface and for its tests. It has people, teams and
//! bays, though its hosts only pretend to have the latter. It needs Docker, and nothing of it is left once it ends.
//!
//! ```sh
//! cargo build && cargo run -p hangar-server --example sample    # and then `npm run dev` in `web`
//! ```
//!
//! `ana` is the administrator. [`PASSWORD`] is that of everyone who has one. `noor` has a code instead, which it tells. `kim` has no bays.

#[path = "../tests/pretend/mod.rs"]
mod pretend;
#[allow(dead_code)]
#[path = "../tests/provider/mod.rs"]
mod provider;

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use hangar_link::Server;
use hangar_link::host::{Join, Joined, Machine};
use hangar_types::api::{Code, Redeem, Session};
use pretend::Look;
use provider::Provider;
use serde_json::{Value, json};
use tokio::runtime::{Handle, Runtime};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

const PASSWORD: &str = "correct horse battery staple";
const GB: u64 = 1 << 30;
const HOUR: f64 = 1.0 / 24.0;

#[derive(Parser)]
struct Options {
    #[arg(long, default_value_t = 7070)]
    port: u16,
    /// Where browsers reach it, if that isn't this port, as with `npm run dev`
    #[arg(long, default_value = "http://127.0.0.1:5173")]
    address: String,
    /// Without a company's provider, and so with passwords only
    #[arg(long)]
    no_provider: bool,
    /// As on its first day: only with the administrator `admin`, and without a provider or a place for backups
    #[arg(long)]
    empty: bool,
}

struct Sample {
    owner: &'static str,
    name: &'static str,
    host: &'static str,
    memory: u64,
    /// In GB, if it runs.
    used: Option<f64>,
    processors: f64,
    disk: u64,
    template: &'static str,
    /// How many days ago the newest backup was made, if there is one, and the bay.
    backup: Option<f64>,
    created: f64,
}

#[rustfmt::skip]
const BAYS: &[Sample] = &[
    Sample { owner: "ana", name: "api", host: "north-1", memory: 16, used: Some(9.1), processors: 0.38, disk: 41, template: "backend", backup: Some(3.0 * HOUR), created: 42.0 },
    Sample { owner: "ana", name: "docs", host: "north-1", memory: 8, used: None, processors: 0.0, disk: 12, template: "ubuntu", backup: Some(4.0 * HOUR), created: 22.0 },
    Sample { owner: "ana", name: "old-api", host: "south-1", memory: 8, used: None, processors: 0.0, disk: 38, template: "backend", backup: Some(6.0), created: 106.0 },
    Sample { owner: "jonas", name: "fixtures", host: "south-1", memory: 16, used: Some(3.2), processors: 0.02, disk: 22, template: "ubuntu", backup: Some(3.0 * HOUR), created: 26.0 },
    Sample { owner: "jonas", name: "mobile", host: "north-2", memory: 32, used: Some(21.4), processors: 0.64, disk: 78, template: "android", backup: Some(4.0 * HOUR), created: 68.0 },
    Sample { owner: "lucas", name: "importer", host: "north-2", memory: 16, used: Some(5.8), processors: 0.11, disk: 35, template: "backend", backup: Some(4.0 * HOUR), created: 21.0 },
    Sample { owner: "lucas", name: "reports", host: "south-1", memory: 8, used: Some(2.6), processors: 0.01, disk: 19, template: "rocky", backup: Some(3.0 * HOUR), created: 33.0 },
    Sample { owner: "mei", name: "reindex", host: "north-2", memory: 32, used: Some(28.7), processors: 0.91, disk: 84, template: "backend", backup: Some(5.0 * HOUR), created: 16.0 },
    Sample { owner: "mei", name: "search", host: "north-1", memory: 24, used: Some(14.2), processors: 0.27, disk: 66, template: "backend", backup: Some(3.0 * HOUR), created: 85.0 },
    Sample { owner: "priya", name: "ledger", host: "north-1", memory: 16, used: Some(7.7), processors: 0.09, disk: 47, template: "backend", backup: Some(3.0 * HOUR), created: 71.0 },
    Sample { owner: "priya", name: "scratch", host: "north-1", memory: 8, used: None, processors: 0.0, disk: 6, template: "ubuntu", backup: Some(9.0), created: 13.0 },
    Sample { owner: "sam", name: "playground", host: "south-1", memory: 8, used: None, processors: 0.0, disk: 4, template: "ubuntu", backup: None, created: 1.0 },
    Sample { owner: "sam", name: "web", host: "north-2", memory: 16, used: Some(6.9), processors: 0.15, disk: 29, template: "node", backup: Some(4.0 * HOUR), created: 49.0 },
    Sample { owner: "tomas", name: "bench", host: "north-2", memory: 16, used: None, processors: 0.0, disk: 58, template: "backend", backup: Some(2.0), created: 35.0 },
    Sample { owner: "tomas", name: "checkout", host: "north-1", memory: 32, used: Some(18.3), processors: 0.44, disk: 92, template: "backend", backup: Some(3.0), created: 84.0 },
    // This one is deleted afterwards, and leaves its backup.
    Sample { owner: "viktor", name: "spike", host: "south-1", memory: 8, used: None, processors: 0.0, disk: 9, template: "backend", backup: Some(5.0), created: 60.0 },
];

/// Their names, teams and whether they come from the company's provider, and how many days ago they were added.
const PEOPLE: &[(&str, Option<&str>, bool, u32)] = &[
    ("ana", Some("Payments"), false, 112),
    ("jonas", Some("Apps"), true, 106),
    ("kim", None, false, 4),
    ("lucas", Some("Search"), true, 106),
    ("mei", Some("Search"), true, 106),
    ("priya", Some("Payments"), false, 71),
    ("sam", Some("Apps"), true, 52),
    ("tomas", Some("Payments"), false, 112),
    ("viktor", None, false, 106),
];

/// Hours before now, who, action, about, details and address.
type Entry = (f64, Option<&'static str>, &'static str, Option<&'static str>, Option<&'static str>, &'static str);

#[rustfmt::skip]
const RECORD: &[Entry] = &[
    (0.1, Some("ana"), "bay.move", Some("jonas/mobile"), Some("From north-1 to north-2"), "192.0.2.17"),
    (0.3, Some("tomas"), "bay.resize", Some("tomas/checkout"), Some("32 GB of memory"), "192.0.2.44"),
    (0.7, Some("mei"), "bay.rebuild", Some("mei/reindex"), Some("From backend"), "192.0.2.63"),
    (1.0, Some("ana"), "host.close", Some("south-1"), None, "192.0.2.17"),
    (2.2, Some("ana"), "bay.stop", Some("ana/docs"), None, "192.0.2.17"),
    (3.0, None, "bay.backup", Some("ana/api"), None, ""),
    (3.0, None, "bay.backup", Some("mei/search"), None, ""),
    (3.0, None, "bay.backup", Some("priya/ledger"), None, ""),
    (3.5, Some("ana"), "user.limit", Some("mei"), Some("memory: 68719476736"), "192.0.2.17"),
    (3.8, Some("lucas"), "bay.start", Some("lucas/importer"), None, "192.0.2.58"),
    (4.4, Some("ana"), "template.set", Some("backend"), Some("registry.example.com/dev/backend:12"), "192.0.2.17"),
    (4.6, Some("ana"), "user.disable", Some("viktor"), None, "192.0.2.17"),
    (5.4, Some("sam"), "user.sign-in", Some("sam"), Some("Firefox on Linux"), "192.0.2.41"),
    (5.7, Some("tomas"), "user.sign-in", Some("tomas"), Some("Chrome on macOS"), "192.0.2.44"),
    (5.7, None, "user.sign-in-failed", Some("tomas"), None, "192.0.2.44"),
    (6.5, None, "bay.stop", Some("sam/playground"), Some("Unused"), ""),
    (26.0, Some("sam"), "bay.create", Some("sam/playground"), Some("A VM from ubuntu"), "192.0.2.41"),
    (27.1, Some("jonas"), "bay.connect", Some("jonas/mobile"), None, "192.0.2.52"),
    (29.0, Some("ana"), "user.limit", Some("sam"), Some("unused: 7200"), "192.0.2.17"),
    (31.5, Some("viktor"), "bay.remove", Some("viktor/spike"), None, "192.0.2.70"),
    (54.0, Some("ana"), "team.limit", Some("Payments"), Some("memory: 137438953472"), "192.0.2.17"),
    (55.0, Some("ana"), "user.limit", Some("everyone"), Some("bays: 3, memory: 51539607552, processors: 16"), "192.0.2.17"),
];

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

fn look(owner: &str, name: &str) -> Look {
    let environments = match name {
        "api" => vec![("main".into(), "~/api".into(), true), ("payments-v2".into(), "~/api-v2".into(), false)],
        "ledger" => vec![("main".into(), "~/ledger".into(), true), ("exports".into(), "~/exports".into(), false)],
        _ => vec![("main".into(), "~/code".into(), true)],
    };
    let Some(sample) = BAYS.iter().find(|sample| sample.name == name && (sample.owner == owner || owner.is_empty())) else {
        return Look { memory: 0.2, processors: 0.05, disk: 3 * GB, environments: vec![], created: None };
    };
    Look {
        memory: sample.used.unwrap_or(1.0) / sample.memory as f64,
        processors: sample.processors,
        disk: sample.disk * GB,
        environments,
        created: (!owner.is_empty()).then(|| (now() - sample.created * 86_400.0) as u64),
    }
}

/// A program that ends with this one.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Database {
    container: String,
    _program: Program,
}

impl Database {
    fn start() -> Result<(Self, String)> {
        let container = format!("hangar-sample-{}", std::process::id());
        // It reads until this process has gone.
        let script = "docker-entrypoint.sh postgres -c fsync=off > /dev/null 2>&1 & cat";
        let mut command = Command::new("docker");
        command.args(["run", "--rm", "--interactive", "--name", &container, "--env", "POSTGRES_HOST_AUTH_METHOD=trust"]);
        command.args(["--publish", "127.0.0.1::5432", "postgres:18-alpine", "sh", "-c", script]);
        let program = Program(command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().context("Docker is needed")?);
        let database = Self { container, _program: program };
        let start = Instant::now();
        while docker(&database.container, &["pg_isready", "--host", "127.0.0.1", "--username", "postgres"]).is_err() {
            ensure!(start.elapsed() < Duration::from_secs(60), "The database doesn't start");
            thread::sleep(Duration::from_millis(100));
        }
        let port = Command::new("docker").args(["port", &database.container, "5432"]).output()?;
        let port = String::from_utf8(port.stdout)?.trim().rsplit(':').next().unwrap_or_default().to_owned();
        Ok((database, format!("postgres://postgres@127.0.0.1:{port}/postgres")))
    }
}

fn docker(container: &str, arguments: &[&str]) -> Result<()> {
    let output = Command::new("docker").args(["exec", container]).args(arguments).output()?;
    ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

/// Begins the server, and returns the code for its first administrator as well.
fn serve(arguments: &[String]) -> Result<(Program, String)> {
    let path: PathBuf = std::env::current_exe()?.parent().and_then(|folder| folder.parent()).context("Cargo runs this")?.into();
    let mut command = Command::new(path.join("hangar-server"));
    let child = command.args(arguments).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().context("Run `cargo build` first")?;
    let mut program = Program(child);
    let mut lines = BufReader::new(program.0.stdout.take().unwrap()).lines();
    let code = lines.by_ref().map_while(Result::ok).find_map(|line| Some(line.split_once("--code ")?.1.trim().to_owned()));
    thread::spawn(move || lines.for_each(drop));
    Ok((program, code.context("The server ended")?))
}

fn redeem(address: &str, code: String) -> Result<Server> {
    let redeem = Redeem { code, password: PASSWORD.into(), computer: "Sample".into() };
    let Session { token, .. } = Server::new(address, None)?.ask("POST", "/sign-in/code", &redeem)?;
    Server::new(address, Some(token))
}

fn fill(address: &str, code: String, container: &str, runtime: &Handle) -> Result<()> {
    let admin = redeem(address, code)?;
    let send = |method: &str, path: &str, body: Value| admin.ask::<Value>(method, path, &body);
    for (name, memory) in [("Payments", Some(128)), ("Search", None), ("Apps", Some(96))] {
        send("POST", "/teams", json!({"name": name, "group": (name == "Search").then_some("search-engineers")}))?;
        if let Some(memory) = memory {
            send("PATCH", "/limits", json!({"whom": {"team": name}, "memory": memory * GB}))?;
        }
    }
    for (name, image) in [("android", "android:35"), ("backend", "backend:12"), ("node", "node:24")] {
        send("PUT", &format!("/templates/{name}"), json!({"image": format!("registry.example.com/dev/{image}")}))?;
    }
    for (name, memory, processors) in [("north-1", 128, 32), ("north-2", 128, 32), ("south-1", 64, 16)] {
        let Code { code, .. } = admin.ask("POST", "/hosts", &json!({"name": name}))?;
        let Joined { token, .. } = Server::new(address, None)?.ask("POST", "/hosts/join", &Join { code })?;
        let machine = Machine { architecture: "x86_64".into(), memory: memory * GB, processors, disk: Some(4096 * GB) };
        runtime.spawn(pretend::host(address.to_owned(), token, machine, look));
    }

    let add = |name: &'static str, team: Option<&str>| {
        let Code { code, .. } = admin.ask("POST", "/people", &json!({"name": name, "is_admin": name == "ana"}))?;
        send("PATCH", &format!("/people/{name}"), json!({"team": team}))?;
        Ok((name, redeem(address, code)?))
    };
    let people = thread::scope(|scope| {
        let all: Vec<_> = PEOPLE.iter().map(|(name, team, ..)| scope.spawn(|| add(name, *team))).collect();
        all.into_iter().map(|added| added.join().unwrap()).collect::<Result<Vec<_>>>()
    })?;
    // All of a host's bays at once, so that each gets to the host that it is to be on.
    for host in ["north-1", "north-2", "south-1"] {
        for other in ["north-1", "north-2", "south-1"] {
            send("PATCH", &format!("/hosts/{other}"), json!({"is_open": other == host}))?;
        }
        while !admin.get::<Vec<Value>>("/hosts")?.iter().any(|one| one["name"] == host && one["is_connected"] == true) {
            thread::sleep(Duration::from_millis(50));
        }
        thread::scope(|scope| {
            let on = BAYS.iter().filter(|sample| sample.host == host).map(|sample| {
                let (_, person) = people.iter().find(|(name, _)| *name == sample.owner).unwrap();
                scope.spawn(|| make(person, sample))
            });
            on.collect::<Vec<_>>().into_iter().try_for_each(|made| made.join().unwrap())
        })?;
    }
    for name in ["north-1", "north-2"] {
        send("PATCH", &format!("/hosts/{name}"), json!({"is_open": true}))?;
    }
    send("PATCH", "/hosts/south-1", json!({"is_open": false}))?;
    people.iter().find(|(name, _)| *name == "viktor").unwrap().1.ask::<Value>("DELETE", "/bays/spike", &())?;
    send("PATCH", "/people/viktor", json!({"is_enabled": false}))?;
    let everyone = json!({"bays": 3, "memory": 48 * GB, "processors": 16, "disk": 400 * GB, "unused": 8 * 3600});
    send("PATCH", "/limits", [json!({"whom": "everyone"}), everyone].iter().fold(json!({}), merge))?;
    send("PATCH", "/limits", json!({"whom": {"person": "mei"}, "memory": 64 * GB}))?;
    send("PATCH", "/limits", json!({"whom": {"person": "sam"}, "unused": 2 * 3600}))?;
    let Code { code, .. } = admin.ask("POST", "/people", &json!({"name": "noor", "is_admin": false}))?;
    println!("The code of noor is {code}");
    docker(container, &["psql", "--username", "postgres", "--set", "ON_ERROR_STOP=1", "--command", &pass_time()])
}

fn merge(mut one: Value, other: &Value) -> Value {
    one.as_object_mut().unwrap().extend(other.as_object().unwrap().clone());
    one
}

fn make(person: &Server, sample: &Sample) -> Result<()> {
    let Sample { name, template, memory, used, backup, .. } = sample;
    let follow = |path: &str, body: Value| person.follow(path, &body, &mut |_| ());
    let size = json!({"memory": memory * GB, "processors": memory / 4, "disk": 100 * GB});
    follow("/bays", json!({"name": name, "type": "vm", "template": template, "size": size}))?;
    if backup.is_some() {
        follow(&format!("/bays/{name}/backup"), json!(null))?;
    }
    if used.is_none() {
        follow(&format!("/bays/{name}/stop"), json!(null))?;
    }
    Ok(())
}

/// Has everything be as old as it seems to be, and the first administrator be gone.
fn pass_time() -> String {
    let text = |text: Option<&str>| text.map_or("null".to_owned(), |text| format!("'{text}'"));
    let mut changes = vec!["delete from people where name = 'admin'".to_owned(), "delete from record".into()];
    for (name, _, is_linked, days) in PEOPLE {
        changes.push(format!("update people set created = now() - interval '{days} days' where name = '{name}'"));
        if *is_linked {
            changes.push(format!("update people set password = null where name = '{name}'"));
            changes.push(format!(
                "insert into identities (person, issuer, subject) select id, 'sample', name from people where name = '{name}'"
            ));
        }
    }
    for Sample { owner, name, backup, .. } in BAYS {
        if let Some(days) = backup {
            let of = format!("name = '{name}' and owner = (select id from people where name = '{owner}')");
            let size = "(memory / 4 + abs(hashtext(id)) % 2000000000)";
            changes.push(format!("update backups set created = now() - interval '1 day' * {days}, size = {size} where {of}"));
        }
    }
    changes.push("update bays set is_changed = false".into());
    for (hours, who, action, about, details, address) in RECORD.iter().rev() {
        let (who, about, details) = (text(*who), text(*about), text(*details));
        let address = text(Some(*address).filter(|address| !address.is_empty()));
        changes.push(format!(
            "insert into record (time, who, address, action, about, details)
             values (now() - interval '1 hour' * {hours}, {who}, {address}, '{action}', {about}, {details})"
        ));
    }
    changes.join("; ")
}

fn main() -> Result<()> {
    let Options { port, address: public, no_provider, empty } = Options::parse();
    let address = format!("http://127.0.0.1:{port}");
    ensure!(TcpStream::connect(("127.0.0.1", port)).is_err(), "Something else is at {address}");
    let runtime = Runtime::new()?;
    let folder = tempfile::Builder::new().prefix("hangar-sample-").tempdir()?;
    let provider = Provider::start();
    provider.is("newcomer", "robin", &["search-engineers"]);

    let (database, place) = Database::start()?;
    let backups = folder.path().join("backups");
    fs::create_dir(&backups)?;
    let mut arguments: Vec<String> =
        ["--listen", &format!("127.0.0.1:{port}"), "--database", &place, "--address", &public].map(str::to_owned).to_vec();
    if !empty {
        let backups = backups.to_str().context("The folder for temporary files has an odd name")?;
        arguments.extend(["--backups", backups].map(str::to_owned));
    }
    if !no_provider && !empty {
        arguments.extend(provider.options().into_iter().chain(["--oidc-add-people".into()]));
    }
    // Both end when this function does, which the thread doesn't keep it from.
    let (_server, code) = serve(&arguments)?;
    let (told, filled) = oneshot::channel();
    let container = database.container.clone();
    let handle = runtime.handle().clone();
    thread::spawn(move || {
        let filled = if empty { redeem(&address, code).map(drop) } else { fill(&address, code, &container, &handle) };
        told.send(filled.inspect(|()| println!("Ready at {address}")))
    });
    runtime.block_on(async {
        let mut terminated = signal(SignalKind::terminate())?;
        let ended = async {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminated.recv() => {}
            }
        };
        tokio::pin!(ended);
        tokio::select! {
            () = &mut ended => return Ok(()),
            filled = filled => filled??,
        }
        ended.await;
        Ok(())
    })
}
