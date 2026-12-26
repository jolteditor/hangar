//! Runs a server with a real database, and uses it with the `hangar` command. The tests in `bays` also run a host with real VMs, not
//! confined, and that in `confined` one that is. Hangar's other parts have to be built first, as for the tests of `hangar`:
//!
//! ```sh
//! cargo build && cargo test -p hangar-server -- --ignored    # or only `people::`, `browsers::`, `company::` or `bays::`
//! cargo test -p hangar-server --config 'target."cfg(unix)".runner="sudo"' -- --ignored confined::    # Linux only
//! HANGAR_TEST_CLUSTER=values.yaml cargo test -p hangar-server -- --ignored cluster::
//! ```
//!
//! The last one installs the Helm chart with these values in the cluster that `kubectl` is set up for. They name the images at least.
//! Without them, that test does nothing.

mod pretend;
mod provider;

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use provider::Provider;
use serde_json::{Value, json};
use tempfile::TempDir;

const PASSWORD: &str = "correct horse battery staple";

/// How long anything here may take.
const PATIENCE: Duration = Duration::from_secs(60);

/// Another of Hangar's programs.
fn program(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_hangar-server")).with_file_name(name);
    assert!(path.exists(), "Build {name} first");
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < PATIENCE, "It never came to this: {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// The container with the databases, and its port.
static CONTAINER: OnceLock<(String, u16)> = OnceLock::new();

/// A new database in a container that all tests share. It ends with this process.
fn database() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let (container, port) = CONTAINER.get_or_init(|| {
        let name = format!("hangar-test-database-{}", std::process::id());
        // It reads until this process has gone.
        let script = "docker-entrypoint.sh postgres -c fsync=off -c max_connections=500 > /dev/null 2>&1 & cat";
        let mut command = Command::new("docker");
        command.args(["run", "--rm", "--interactive", "--name", &name, "--env", "POSTGRES_HOST_AUTH_METHOD=trust"]);
        command.args(["--publish", "127.0.0.1::5432", "postgres:18-alpine", "sh", "-c", script]);
        std::mem::forget(command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap());
        wait_until("the database runs", || {
            let ready =
                Command::new("docker").args(["exec", &name, "pg_isready", "--host", "127.0.0.1", "--username", "postgres"]).output();
            ready.unwrap().status.success()
        });
        let port = Command::new("docker").args(["port", &name, "5432"]).output().unwrap();
        (name, text(&port.stdout).trim().rsplit(':').next().unwrap().parse().unwrap())
    });
    let name = format!("test{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let made = Command::new("docker").args(["exec", container, "createdb", "--username", "postgres", &name]).status().unwrap();
    assert!(made.success());
    format!("postgres://postgres@127.0.0.1:{port}/{name}")
}

/// A server that ends with the test.
struct Server {
    folder: TempDir,
    database: String,
    options: Vec<String>,
    port: u16,
    child: Child,
}

impl Server {
    fn start() -> Self {
        Self::start_with(&[])
    }

    /// One whose people have accounts at a company's provider.
    fn start_for(provider: &Provider, options: &[&str]) -> Self {
        // The server has to know it before.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let address = format!("http://127.0.0.1:{port}");
        let more = provider.options();
        let options: Vec<_> = more.iter().map(String::as_str).chain(["--address", &address]).chain(options.iter().copied()).collect();
        Self::start_at(port, &options)
    }

    fn start_with(options: &[&str]) -> Self {
        Self::start_at(0, options)
    }

    fn start_at(port: u16, options: &[&str]) -> Self {
        let folder = tempfile::Builder::new().prefix("server-").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let database = database();
        let options: Vec<_> = options.iter().map(|option| option.to_string()).collect();
        let (child, port) = Self::run(&folder, &database, port, &options);
        Self { folder, database, options, port, child }
    }

    fn run(folder: &TempDir, database: &str, port: u16, options: &[String]) -> (Child, u16) {
        let log = folder.path().join("server.log");
        let output = File::create(&log).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_hangar-server"));
        command.args(["--listen", &format!("127.0.0.1:{port}"), "--database", database]).args(options);
        let child = command.stdout(output.try_clone().unwrap()).stderr(output).spawn().unwrap();
        let mut found = 0;
        wait_until("the server listens", || {
            let log = fs::read_to_string(&log).unwrap();
            let address = log.lines().find_map(|line| line.split("Listening on 127.0.0.1:").nth(1));
            found = address.map_or(0, |port| port.trim().parse().unwrap());
            found != 0
        });
        // It is told after that.
        thread::sleep(Duration::from_millis(100));
        (child, found)
    }

    /// Changes something in the database, as if time had passed.
    fn change(&self, change: &str) {
        let name = self.database.rsplit('/').next().unwrap();
        let container = &CONTAINER.get().unwrap().0;
        let changed =
            Command::new("docker").args(["exec", container, "psql", "--username", "postgres", name, "--command", change]).output();
        assert!(changed.unwrap().status.success());
    }

    /// The only value that this finds in the database.
    fn query(&self, query: &str) -> String {
        let name = self.database.rsplit('/').next().unwrap();
        let mut command = Command::new("docker");
        command.args(["exec", &CONTAINER.get().unwrap().0, "psql", "--username", "postgres", name, "--tuples-only", "--no-align"]);
        text(&command.args(["--command", query]).output().unwrap().stdout).trim().to_owned()
    }

    fn end(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn start_again(&mut self) {
        self.end();
        (self.child, self.port) = Self::run(&self.folder, &self.database, self.port, &self.options);
    }

    fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.folder.path().join("server.log")).unwrap()
    }

    /// The code that it told for the first administrator, if it did.
    fn first_code(&self) -> Option<String> {
        self.log().split("--code ").nth(1).map(|rest| rest.split_whitespace().next().unwrap().to_owned())
    }

    /// The same, of a server that nobody has signed in to.
    fn code(&self) -> String {
        wait_until("the server told its code", || self.first_code().is_some());
        self.first_code().unwrap()
    }

    /// The first administrator.
    fn admin(&self) -> Person {
        let person = self.nobody();
        person.redeem(&self.code(), PASSWORD);
        person
    }

    /// Someone who hasn't signed in.
    fn nobody(&self) -> Person {
        let home = tempfile::tempdir_in(self.folder.path()).unwrap();
        Person { home, address: self.address() }
    }

    /// Someone whom the administrator has added.
    fn person(&self, admin: &Person, name: &str) -> Person {
        let person = self.nobody();
        person.redeem(&code(&admin.succeed(&["admin", "user", "add", name])), PASSWORD);
        person
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking() {
            eprintln!("The server's log:\n{}", self.log());
        }
    }
}

/// The code in what the command wrote.
fn code(output: &str) -> String {
    output.split("--code ").nth(1).unwrap().split_whitespace().next().unwrap().to_owned()
}

/// Someone with a computer of their own.
struct Person {
    home: TempDir,
    address: String,
}

impl Person {
    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(program("hangar"));
        command.env("HANGAR_HOME", self.home.path()).env_remove("HANGAR_SERVER").args(arguments).stdin(Stdio::null());
        command
    }

    fn with_input(&self, arguments: &[&str], input: &str) -> Output {
        let mut child = self.command(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut to = child.stdin.take().unwrap();
        thread::scope(|scope| {
            // It may end without having read it.
            scope.spawn(move || drop(to.write_all(input.as_bytes())));
            child.wait_with_output().unwrap()
        })
    }

    fn succeed(&self, arguments: &[&str]) -> String {
        let output = self.command(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
        text(&output.stdout)
    }

    /// What it says when it fails, which it has to.
    fn fail(&self, arguments: &[&str]) -> String {
        let output = self.command(arguments).output().unwrap();
        assert!(!output.status.success(), "{arguments:?} succeeded");
        text(&output.stderr)
    }

    fn json(&self, arguments: &[&str]) -> Value {
        serde_json::from_str(&self.succeed(arguments)).unwrap()
    }

    fn redeem(&self, code: &str, password: &str) {
        let output = self.with_input(&["login", &self.address, "--name", "test", "--code", code], password);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    fn sign_in(&self, name: &str, password: &str) -> Output {
        self.with_input(&["login", &self.address, "--name", "test", "--user", name], password)
    }

    /// Signs in with the company's account, in a browser that needs no further word.
    fn sign_in_with_browser(&self, options: &[&str]) -> Output {
        let browser = self.home.path().join("browser");
        if !browser.exists() {
            fs::write(&browser, "#!/bin/sh\nexec curl --silent --location --output /dev/null \"$1\"\n").unwrap();
            fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut command = self.command(&["login", &self.address, "--name", "test"]);
        command.args(options).env("BROWSER", browser).output().unwrap()
    }

    /// The names in a list that the command writes as JSON.
    fn names(&self, arguments: &[&str]) -> Vec<String> {
        let list = self.json(arguments);
        list.as_array().unwrap().iter().map(|entry| entry["name"].as_str().unwrap().to_owned()).collect()
    }
}

/// A browser with the server's own pages.
struct Browser {
    folder: TempDir,
    address: String,
}

/// What it was answered.
struct Answer {
    status: u16,
    headers: String,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("{} {}", self.status, self.text))
    }
}

impl Browser {
    fn new(server: &Server) -> Self {
        Self { folder: tempfile::tempdir_in(server.folder.path()).unwrap(), address: server.address() }
    }

    /// Sends a request with these headers, besides the cookies that it has.
    fn send(&self, method: &str, path: &str, body: Option<Value>, headers: &[&str]) -> Answer {
        let cookies = self.folder.path().join("cookies");
        let mut command = Command::new("curl");
        // One that is answered with a WebSocket goes on.
        command.args(["--silent", "--include", "--no-buffer", "--max-time", "5", "--request", method]);
        command.arg("--cookie").arg(&cookies).arg("--cookie-jar").arg(&cookies);
        for header in headers {
            command.args(["--header", header]);
        }
        if let Some(body) = body {
            command.args(["--header", "Content-Type: application/json", "--data", &body.to_string()]);
        }
        let output = text(&command.arg(format!("{}{path}", self.address)).output().unwrap().stdout);
        let (headers, text) = output.split_once("\r\n\r\n").unwrap();
        let status = headers.split(' ').nth(1).unwrap().parse().unwrap();
        Answer { status, headers: headers.to_lowercase(), text: text.to_owned() }
    }

    fn ask(&self, method: &str, path: &str, body: Option<Value>) -> Answer {
        self.send(method, &format!("/api/v1{path}"), body, &["Sec-Fetch-Site: same-origin"])
    }

    fn sign_in(&self, name: &str, password: &str) -> Answer {
        self.ask("POST", "/browser/sign-in", Some(json!({"name": name, "password": password, "computer": "A browser"})))
    }

    /// The name of who is signed in.
    fn person(&self) -> Option<String> {
        let answer = self.ask("GET", "/me", None);
        (answer.status == 200).then(|| answer.json()["name"].as_str().unwrap().to_owned())
    }

    /// Goes to the company's provider and back, and says where that led.
    fn sign_in_with_provider(&self, begin: Value) -> Answer {
        let begun = self.ask("POST", "/browser/sign-in/provider", Some(begin));
        assert_eq!(begun.status, 200, "{}", begun.text);
        let address = way_back(&begun);
        self.send("GET", address.strip_prefix(&self.address).unwrap(), None, &["Sec-Fetch-Site: cross-site"])
    }
}

/// Where the provider sends the browser that begins to sign in so.
fn way_back(begun: &Answer) -> String {
    let mut command = Command::new("curl");
    command.args(["--silent", "--output", "/dev/null", "--write-out", "%{redirect_url}", begun.json()["address"].as_str().unwrap()]);
    text(&command.output().unwrap().stdout)
}

/// What the record says, as `who action about`.
fn record(admin: &Person, arguments: &[&str]) -> Vec<String> {
    let entries = admin.json(&[&["admin", "record", "--json"], arguments].concat());
    let text = |value: &Value| value.as_str().unwrap_or("-").to_owned();
    let entry = |entry: &Value| [&entry["who"], &entry["action"], &entry["about"]].map(text).join(" ");
    entries.as_array().unwrap().iter().map(entry).collect()
}

/// A machine that runs bays for the server, and ends with the test.
struct Host {
    data: TempDir,
    child: Child,
}

impl Host {
    fn join(server: &Server, admin: &Person, name: &str) -> Self {
        let data = tempfile::Builder::new().prefix("host-").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        for name in ["templates", "programs"] {
            // Those of the tests of `hangar`, as they take a while to make.
            let shared = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
            fs::create_dir_all(&shared).unwrap();
            symlink(shared, data.path().join(name)).unwrap();
        }
        let output = admin.succeed(&["admin", "host", "add", name]);
        let code = output.split(&server.address()).nth(1).unwrap().split_whitespace().next().unwrap();
        let joined = Command::new(program("hangar-host")).args(["join", &server.address(), code, "--data"]).arg(data.path()).output();
        let joined = joined.unwrap();
        assert!(joined.status.success(), "{}", text(&joined.stderr));
        let child = Self::run(&data);
        let host = Self { data, child };
        host.wait(admin, name);
        host
    }

    fn run(data: &TempDir) -> Child {
        let log = File::options().create(true).append(true).open(data.path().join("host.log")).unwrap();
        let mut command = Command::new(program("hangar-host"));
        command.args(["run", "--unconfined", "--data"]).arg(data.path());
        command.stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap()
    }

    fn wait(&self, admin: &Person, name: &str) {
        wait_until("the host is connected", || {
            let hosts = admin.json(&["admin", "host", "list", "--json"]);
            hosts.as_array().unwrap().iter().any(|host| host["name"] == name && host["is_connected"] == true)
        });
    }

    /// Ends it, and with it the bays.
    fn end(&mut self) {
        Command::new("kill").arg(self.child.id().to_string()).status().unwrap();
        self.child.wait().unwrap();
    }

    /// The folders of bays.
    fn bays(&self) -> usize {
        fs::read_dir(self.data.path().join("bays")).unwrap().filter(|file| file.as_ref().unwrap().path().is_dir()).count()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.end();
        }
        if thread::panicking() {
            eprintln!("The host's log:\n{}", fs::read_to_string(self.data.path().join("host.log")).unwrap());
        }
    }
}

/// A registry that wants a login, with images that bays can be made from. It ends with this process.
struct Registry {
    /// Holds the login, as Docker has it.
    folder: TempDir,
    name: String,
    images: Vec<String>,
}

impl Registry {
    /// `secret-of-the-registry`, as `htpasswd` has it.
    const LOGIN: &str = "puller:$2y$05$VxLdqCBw96Px48cxGcuFPe07AaDtZdjNgvZtx7I6x4SbcRI9u4ute";

    fn start() -> Self {
        let container = format!("hangar-test-registry-{}", std::process::id());
        let script = r#"echo "$LOGIN" > /login; registry serve /etc/distribution/config.yml > /dev/null 2>&1 & cat"#;
        let mut command = Command::new("docker");
        command.args(["run", "--rm", "--interactive", "--name", &container, "--publish", "127.0.0.1::5000", "--entrypoint", "sh"]);
        for variable in ["REGISTRY_AUTH=htpasswd", "REGISTRY_AUTH_HTPASSWD_REALM=test", "REGISTRY_AUTH_HTPASSWD_PATH=/login"] {
            command.args(["--env", variable]);
        }
        command.args(["--env", &format!("LOGIN={}", Self::LOGIN), "registry:3", "-c", script]);
        std::mem::forget(command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap());
        let mut name = String::new();
        wait_until("the registry runs", || {
            let port = Command::new("docker").args(["port", &container, "5000"]).output().unwrap();
            name = text(&port.stdout).trim().replace("127.0.0.1", "localhost");
            port.status.success() && std::net::TcpStream::connect(&name).is_ok()
        });
        let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        // `puller` and the password.
        let login = format!(r#"{{"auths":{{"{name}":{{"auth":"cHVsbGVyOnNlY3JldC1vZi10aGUtcmVnaXN0cnk="}}}}}}"#);
        fs::write(folder.path().join("config.json"), login).unwrap();
        Self { folder, name, images: vec![] }
    }

    fn logins(&self) -> String {
        self.folder.path().join("config.json").to_str().unwrap().to_owned()
    }

    /// Adds an image like Hangar's own, in which this text is in `/made`. Returns its name.
    fn add(&mut self, made: &str) -> String {
        let image = format!("{}/team/bay:{made}", self.name);
        let mut build = Command::new("docker").args(["build", "--quiet", "--tag", &image, "-"]).stdin(Stdio::piped()).spawn().unwrap();
        let dockerfile = concat!(include_str!("../../../templates/ubuntu.Dockerfile"), "\nRUN echo ");
        build.stdin.take().unwrap().write_all(format!("{dockerfile}{made} > /made\n").as_bytes()).unwrap();
        assert!(build.wait().unwrap().success());
        self.images.push(image.clone());
        // Another folder with settings doesn't know where Docker is.
        let docker = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().unwrap();
        let mut push = Command::new("docker");
        push.env("DOCKER_HOST", text(&docker.stdout).trim()).arg("--config").arg(self.folder.path()).args(["push", "--quiet", &image]);
        assert!(push.status().unwrap().success());
        image
    }
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["image", "rm"]).args(&self.images).output();
    }
}

mod people {
    use super::*;

    #[test]
    #[ignore = "needs Docker"]
    fn the_first_administrator_needs_the_servers_code() {
        let mut server = Server::start();
        let first = server.code();
        // It wasn't used, so there is another.
        server.start_again();
        let code = server.code();
        let person = server.nobody();
        let login = |code: &str, password: &str| {
            let output = person.with_input(&["login", &server.address(), "--name", "test", "--code", code], password);
            (output.status.success(), text(&output.stderr))
        };
        assert!(login(&first, PASSWORD).1.contains("The code is wrong"));
        assert!(login(&code, "too short").1.contains("15 characters"));
        assert!(login(&code, "passwordpassword").1.contains("easy to guess"));
        assert!(login(&code.to_uppercase(), PASSWORD).0);
        assert!(login(&code, PASSWORD).1.contains("The code is wrong"));
        let me = person.json(&["admin", "user", "list", "--json"]);
        assert_eq!((&me[0]["name"], &me[0]["is_admin"]), (&"admin".into(), &true.into()));
        server.start_again();
        assert_eq!(server.first_code(), None);
        // The session is still good.
        person.succeed(&["list"]);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn people_can_be_kept_to_templates_with_names() {
        let server = Server::start_with(&["--only-named-templates"]);
        let admin = server.admin();
        assert!(admin.names(&["template", "list", "--json"]).is_empty());
        let refused = || admin.fail(&["bay", "create", "work", "--type", "vm", "--from", "ubuntu"]);
        assert!(refused().contains("This server has no template ubuntu"));
        admin.succeed(&["admin", "template", "set", "ubuntu", "ubuntu"]);
        assert_eq!(admin.names(&["template", "list", "--json"]), ["ubuntu"]);
        // That is Hangar's own, and there is no host yet.
        assert!(refused().contains("No host is connected"));
        assert!(admin.fail(&["admin", "template", "set", "Node", "ubuntu"]).contains("small letters"));
        assert!(admin.fail(&["admin", "template", "remove", "node"]).contains("no template named node"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn people_sign_in_with_their_passwords() {
        let server = Server::start();
        let admin = server.admin();
        let ana = server.person(&admin, "ana");
        assert!(text(&ana.sign_in("ana", "correct horse battery stable").stderr).contains("The name or the password is wrong"));
        assert!(text(&ana.sign_in("nobody", PASSWORD).stderr).contains("The name or the password is wrong"));
        assert!(ana.sign_in("Ana", PASSWORD).status.success());

        // Another computer is signed out when the password changes, and this one stays.
        let laptop = server.nobody();
        assert!(laptop.sign_in("ana", PASSWORD).status.success());
        let new = "seven purple umbrellas dancing";
        assert!(text(&ana.with_input(&["password"], &format!("wrong\n{new}\n")).stderr).contains("The old password is wrong"));
        assert!(ana.with_input(&["password"], &format!("{PASSWORD}\n{new}\n")).status.success());
        ana.succeed(&["list"]);
        assert!(laptop.fail(&["list"]).contains("Sign in with: hangar login"));
        assert!(!laptop.sign_in("ana", PASSWORD).status.success());
        assert!(laptop.sign_in("ana", new).status.success());

        ana.succeed(&["logout", "--everywhere"]);
        assert!(laptop.fail(&["list"]).contains("Sign in with"));
        // Commands are about this computer again.
        assert_eq!(ana.succeed(&["list", "--json"]).trim(), "[]");
    }

    #[test]
    #[ignore = "needs Docker"]
    fn administrators_manage_people() {
        let server = Server::start();
        let admin = server.admin();
        let ana = server.person(&admin, "ana");
        assert!(ana.fail(&["admin", "user", "list"]).contains("Only an administrator"));
        assert!(admin.fail(&["admin", "user", "add", "ana"]).contains("already someone named ana"));
        for name in ["root", "Ana", "-ana", "a b", ""] {
            admin.fail(&["admin", "user", "add", "--", name]);
        }

        // Somebody has to stay who can manage the server, and someone without a password can't.
        for command in ["disable", "demote", "remove"] {
            assert!(admin.fail(&["admin", "user", command, "admin"]).contains("another administrator first"));
        }
        admin.succeed(&["admin", "user", "add", "ben", "--admin"]);
        assert!(admin.fail(&["admin", "user", "demote", "admin"]).contains("another administrator first"));
        admin.succeed(&["admin", "user", "promote", "ana"]);
        ana.succeed(&["admin", "user", "demote", "admin"]);
        assert!(admin.fail(&["admin", "user", "list"]).contains("Only an administrator"));

        // Someone who is turned off is signed out at once, and can't come back until they are turned on.
        ana.succeed(&["admin", "user", "disable", "admin"]);
        assert!(admin.fail(&["list"]).contains("Sign in with"));
        assert!(!admin.sign_in("admin", PASSWORD).status.success());
        ana.succeed(&["admin", "user", "enable", "admin"]);
        assert!(admin.sign_in("admin", PASSWORD).status.success());

        // A forgotten password is replaced with a code, which ends the sessions that there are.
        let code = code(&ana.succeed(&["admin", "user", "code", "admin"]));
        admin.succeed(&["list"]);
        server.nobody().redeem(&code, "seven purple umbrellas dancing");
        assert!(admin.fail(&["list"]).contains("Sign in with"));

        ana.succeed(&["admin", "user", "remove", "ben"]);
        assert_eq!(ana.names(&["admin", "user", "list", "--json"]), ["admin", "ana"]);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn what_people_do_is_recorded() {
        let server = Server::start();
        let admin = server.admin();
        let ana = server.person(&admin, "ana");
        ana.sign_in("ana", "not the right password");
        // What nobody is called may be a password that was typed at the wrong time.
        ana.sign_in(PASSWORD, "ana");
        let code = code(&admin.succeed(&["admin", "user", "code", "ana"]));
        server.nobody().redeem(&code, "seven purple umbrellas dancing");
        admin.succeed(&["admin", "user", "disable", "ana"]);
        admin.fail(&["admin", "user", "disable", "admin"]);
        let all = [
            "- user.recover admin",
            "admin user.redeem-code admin",
            "admin user.add ana",
            "ana user.redeem-code ana",
            "- user.sign-in-failed ana",
            "- user.sign-in-failed -",
            "admin user.make-code ana",
            "ana user.redeem-code ana",
            "admin user.disable ana",
        ];
        assert_eq!(record(&admin, &[]), all);
        assert!(!server.log().contains(PASSWORD));
        assert_eq!(record(&admin, &["--limit", "2"]), all[7..]);
        assert_eq!(record(&admin, &["--by", "ana", "--about", "ana"]), ["ana user.redeem-code ana"; 2]);
        assert_eq!(record(&admin, &["--action", "user.disable"]), all[8..]);
        let last = admin.json(&["admin", "record", "--json", "--limit", "1"]);
        assert_eq!(last[0]["address"], "127.0.0.1");
        assert_eq!(record(&admin, &["--before", &last[0]["id"].to_string()]), all[..8]);
        assert!(admin.succeed(&["admin", "record"]).lines().last().unwrap().contains("user.disable"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn a_locked_out_administrator_is_let_in_where_the_server_is() {
        let server = Server::start();
        let admin = server.admin();
        let output = Command::new(env!("CARGO_BIN_EXE_hangar-server"))
            .args(["recover", "admin", "--database", &server.database, "--address", &server.address()])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        server.nobody().redeem(&code(&text(&output.stdout)), "seven purple umbrellas dancing");
        // The server is another process, and finds out by the next request.
        assert!(admin.fail(&["list"]).contains("Sign in with"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn guessing_gets_slow() {
        let server = Server::start();
        let admin = server.admin();
        server.person(&admin, "ana");
        let attacker = server.nobody();
        let answers: Vec<_> = (0..7).map(|_| text(&attacker.sign_in("ana", "not the right password").stderr)).collect();
        assert!(answers[..5].iter().all(|answer| answer.contains("is wrong")), "{answers:?}");
        assert!(answers[5..].iter().any(|answer| answer.contains("too many attempts")), "{answers:?}");
        // Others aren't held up.
        assert!(server.nobody().sign_in("admin", PASSWORD).status.success());
    }

    #[test]
    #[ignore = "needs Docker"]
    fn commands_are_about_the_server_in_use() {
        let (one, two) = (Server::start(), Server::start());
        let person = one.admin();
        let output = person.with_input(&["login", &two.address(), "--name", "test", "--code", "x"], PASSWORD);
        assert!(text(&output.stderr).contains("Another server is called test already"));
        let output = person.with_input(&["login", &two.address(), "--name", "two", "--code", &two.code()], PASSWORD);
        assert!(output.status.success(), "{}", text(&output.stderr));
        person.succeed(&["admin", "user", "add", "only-on-two"]);

        let count = |arguments: &[&str]| person.names(&[&["admin", "user", "list", "--json"], arguments].concat()).len();
        assert_eq!((count(&[]), count(&["--server", "test"])), (2, 1));
        person.succeed(&["use", "test"]);
        assert_eq!((count(&[]), count(&["--server", "two"])), (1, 2));
        let mut command = person.command(&["servers", "--json"]);
        let servers: Value = serde_json::from_slice(&command.env("HANGAR_SERVER", "two").output().unwrap().stdout).unwrap();
        let in_use: Vec<_> = servers.as_array().unwrap().iter().map(|server| (&server["name"], &server["in_use"])).collect();
        assert_eq!(in_use, [(&"local".into(), &false.into()), (&"test".into(), &false.into()), (&"two".into(), &true.into())]);

        person.succeed(&["use", "local"]);
        assert!(person.fail(&["admin", "user", "list"]).contains("Say which with --server"));
        assert!(person.fail(&["use", "three"]).contains("You aren't signed in to a server named three"));
        person.succeed(&["use", "two"]);
        person.succeed(&["logout"]);
        assert_eq!(person.names(&["servers", "--json"]), ["local", "test"]);
        // Nobody else can read the sessions.
        let file = fs::metadata(person.home.path().join("servers.json")).unwrap();
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o777, 0o600);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn passwords_go_nowhere_without_encryption() {
        let server = Server::start();
        let person = server.nobody();
        let output = person.with_input(&["login", "http://hangar.example.com", "--user", "ana"], PASSWORD);
        assert!(text(&output.stderr).contains("isn't encrypted"));
    }

    /// Elsewhere, the command asks the system whom to trust, which a test can't change.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs Docker"]
    fn a_certificate_has_to_be_trusted() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        let openssl = |arguments: &str| {
            let arguments = arguments.split(' ').map(|word| if word.ends_with(".pem") { path(word) } else { word.to_owned() });
            let output = Command::new("openssl").args(arguments).output().unwrap();
            assert!(output.status.success(), "{}", text(&output.stderr));
        };
        openssl("req -x509 -newkey rsa:2048 -nodes -subj /CN=authority -keyout authority-key.pem -out authority.pem");
        openssl(
            "req -x509 -newkey rsa:2048 -nodes -subj /CN=localhost -addext subjectAltName=DNS:localhost \
                 -addext basicConstraints=critical,CA:FALSE -CA authority.pem -CAkey authority-key.pem -keyout key.pem -out certificate.pem"
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .as_str(),
        );
        let mut server = Server::start();
        server.end();
        let log = File::create(server.folder.path().join("server.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_hangar-server"));
        command.args(["--listen", &format!("127.0.0.1:{}", server.port), "--database", &server.database]);
        command.args(["--certificate", &path("certificate.pem"), "--key", &path("key.pem")]);
        server.child = command.stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap();

        let person = server.nobody();
        let code = server.code();
        let login = |trusted: Option<&str>| {
            let mut command = person.command(&["login", &format!("https://localhost:{}", server.port), "--code", &code]);
            command.stdin(Stdio::piped()).stderr(Stdio::piped());
            if let Some(trusted) = trusted {
                command.env("SSL_CERT_FILE", path(trusted));
            }
            let mut child = command.spawn().unwrap();
            child.stdin.take().unwrap().write_all(PASSWORD.as_bytes()).unwrap();
            child.wait_with_output().unwrap()
        };
        assert!(text(&login(None).stderr).contains("Couldn't reach the server"));
        let output = login(Some("authority.pem"));
        assert!(output.status.success(), "{}", text(&output.stderr));
        // A connection that stays is encrypted in another way than a request.
        let mut watched = person.command(&["bay", "list", "--json", "--watch"]);
        let mut watched = watched.env("SSL_CERT_FILE", path("authority.pem")).stdout(Stdio::piped()).spawn().unwrap();
        assert_eq!(BufReader::new(watched.stdout.take().unwrap()).lines().next().unwrap().unwrap(), "[]");
        watched.kill().unwrap();
        watched.wait().unwrap();
    }

    #[test]
    #[ignore = "needs Docker"]
    fn a_host_joins_once() {
        let server = Server::start();
        let admin = server.admin();
        assert!(admin.fail(&["bay", "create", "work", "--type", "vm"]).contains("No host is connected"));
        assert!(admin.fail(&["bay", "create", "work", "--type", "container"]).contains("no bays that are containers"));
        let output = admin.succeed(&["admin", "host", "add", "box"]);
        let code = output.split(&server.address()).nth(1).unwrap().split_whitespace().next().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let join = || {
            let mut command = Command::new(program("hangar-host"));
            command.args(["join", &server.address(), code, "--data"]).arg(folder.path()).output().unwrap()
        };
        assert!(join().status.success());
        assert!(text(&join().stderr).contains("The code is wrong"));
        assert_eq!(admin.json(&["admin", "host", "list", "--json"])[0]["is_connected"], false);
        admin.succeed(&["admin", "host", "remove", "box"]);
        assert_eq!(admin.names(&["admin", "host", "list", "--json"]), [""; 0]);
    }
}

mod browsers {
    use hangar_link::host::{Join, Joined, Machine};
    use pretend::Look;

    use super::*;

    #[test]
    #[ignore = "needs Docker"]
    fn a_session_is_a_cookie_that_no_page_can_read() {
        let server = Server::start();
        server.admin();
        let browser = Browser::new(&server);
        assert_eq!(browser.sign_in("admin", "wrong").status, 401);
        assert_eq!(browser.person(), None);
        let answer = browser.sign_in("Admin ", PASSWORD);
        assert_eq!((answer.status, &answer.json()["name"]), (200, &json!("admin")));
        assert!(!answer.text.contains("hangar-session"));
        let cookie = answer.headers.lines().find(|line| line.starts_with("set-cookie: hangar-session=")).unwrap();
        assert!(cookie.contains("; httponly; samesite=strict") && !cookie.contains("secure"));
        assert!(answer.headers.contains("cache-control: no-store"));
        assert_eq!(browser.person().as_deref(), Some("admin"));

        // Another one of the same person goes on when this one signs out.
        let other = Browser::new(&server);
        other.sign_in("admin", PASSWORD);
        assert_eq!(browser.ask("POST", "/sign-out", Some(json!({"everywhere": false}))).status, 200);
        assert_eq!((browser.person(), other.person().as_deref()), (None, Some("admin")));
        assert!(!fs::read_to_string(browser.folder.path().join("cookies")).unwrap().contains("hangar-session"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn cookies_need_https_where_the_server_has_it() {
        let server = Server::start_with(&["--proxy"]);
        server.admin();
        let answer = Browser::new(&server).sign_in("admin", PASSWORD);
        let cookie = answer.headers.lines().find(|line| line.starts_with("set-cookie: ")).unwrap();
        assert!(cookie.starts_with("set-cookie: __host-hangar-session=") && cookie.contains("; path=/;") && cookie.ends_with("; secure"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn other_sites_cannot_use_a_session() {
        let server = Server::start_with(&["--address", "https://hangar.example.com"]);
        server.admin();
        // The address says that browsers use HTTPS, so what they have for the server is named otherwise.
        let browser = Browser::new(&server);
        let answer = browser.sign_in("admin", PASSWORD);
        let cookie = answer.headers.lines().find_map(|line| line.strip_prefix("set-cookie: __host-")).unwrap().split(';').next().unwrap();
        let cookie = format!("Cookie: __Host-{cookie}");
        let own = format!("Origin: {}", server.address());
        let send = |method: &str, path: &str, headers: &[&str]| {
            let body = (method == "POST").then(|| json!({"name": "ben"}));
            browser.send(method, &format!("/api/v1{path}"), body, &[&[&*cookie], headers].concat()).status
        };
        assert_eq!(send("POST", "/people", &["Sec-Fetch-Site: cross-site", &own]), 403);
        assert_eq!(send("POST", "/people", &["Sec-Fetch-Site: same-site"]), 403);
        assert_eq!(send("POST", "/people", &["Origin: https://other.example.com"]), 403);
        assert_eq!(send("POST", "/people", &["Origin: null"]), 403);
        assert_eq!(send("POST", "/people", &[]), 403);
        assert_eq!(send("GET", "/people", &["Origin: https://other.example.com"]), 403);
        assert_eq!(send("GET", "/people", &[]), 200);
        assert_eq!(send("GET", "/people", &[&own]), 200);
        assert_eq!(send("GET", "/people", &["Origin: https://hangar.example.com"]), 200);
        assert_eq!(send("POST", "/people", &["Sec-Fetch-Site: same-origin"]), 200);
        // Signing someone in as someone else is refused too.
        let sign_in = json!({"name": "admin", "password": PASSWORD, "computer": ""});
        let path = "/api/v1/browser/sign-in";
        assert_eq!(browser.send("POST", path, Some(sign_in), &["Sec-Fetch-Site: cross-site"]).status, 403);

        let upgrade = [
            "Connection: Upgrade",
            "Upgrade: websocket",
            "Sec-WebSocket-Version: 13",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "Origin: https://other.example.com",
        ];
        assert_eq!(send("GET", "/changes", &upgrade), 403);
        let with_own = [&upgrade[..4], &[&own]].concat();
        assert_eq!(send("GET", "/changes", &with_own), 101);
        // No page gets into bays, not even one of the server's own.
        assert_eq!(send("GET", "/bays/work/connection", &with_own), 401);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn a_code_works_in_a_browser() {
        let server = Server::start();
        let admin = server.admin();
        let added = code(&admin.succeed(&["admin", "user", "add", "ana"]));
        let browser = Browser::new(&server);
        let redeem = |password: &str| {
            browser.ask("POST", "/browser/sign-in/code", Some(json!({"code": added, "password": password, "computer": "A browser"})))
        };
        assert!(redeem("short").json()["error"].as_str().unwrap().contains("15 characters"));
        assert_eq!(redeem(PASSWORD).status, 200);
        assert_eq!(browser.person().as_deref(), Some("ana"));
        assert_eq!(redeem(PASSWORD).status, 401);
        assert_eq!(browser.ask("GET", "/people", None).status, 403);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn people_sign_in_with_their_companys_accounts() {
        let provider = Provider::start();
        let server = Server::start_for(&provider, &["--oidc-add-people"]);
        let admin = server.admin();
        provider.is("1", "ana", &[]);
        let sign_in = json!({"computer": "A browser"});
        let browser = Browser::new(&server);
        let answer = browser.sign_in_with_provider(sign_in.clone());
        assert_eq!(answer.status, 303);
        assert!(answer.headers.contains("location: /\r\n"));
        assert_eq!(browser.person().as_deref(), Some("ana"));

        // Someone who is sent the way back of another person's sign-in isn't signed in by it.
        let back = way_back(&browser.ask("POST", "/browser/sign-in/provider", Some(sign_in.clone())));
        let other = Browser::new(&server);
        let answer = other.send("GET", back.strip_prefix(&server.address()).unwrap(), None, &[]);
        assert_eq!((answer.status, other.person()), (400, None));
        assert!(answer.text.contains("The code is wrong"));

        // Who has a password links the account.
        server.person(&admin, "ben");
        provider.is("2", "ben", &[]);
        let ben = Browser::new(&server);
        assert!(ben.sign_in_with_provider(sign_in.clone()).text.contains("isn't linked to Example"));
        let link = json!({"computer": "A browser", "link": true});
        assert_eq!(ben.ask("POST", "/browser/sign-in/provider", Some(link.clone())).status, 401);
        ben.sign_in("ben", PASSWORD);
        assert!(ben.sign_in_with_provider(link).headers.contains("location: /account\r\n"));
        assert_eq!(ben.ask("GET", "/me", None).json()["has_provider"], true);
        assert_eq!(server.query("select count(*) from sessions join people on people.id = person where name = 'ben'"), "2");

        // Or uses the code of an administrator.
        let added = code(&admin.succeed(&["admin", "user", "add", "cleo"]));
        provider.is("3", "someone", &[]);
        let cleo = Browser::new(&server);
        cleo.sign_in_with_provider(json!({"computer": "A browser", "code": added}));
        assert_eq!(cleo.person().as_deref(), Some("cleo"));

        provider.refuse();
        let answer = cleo.sign_in_with_provider(sign_in);
        assert!(answer.text.contains("Example didn't let you sign in: You are not assigned"));
    }

    fn look(_: &str, _: &str) -> Look {
        let environments = vec![("main".into(), "~/code".into(), true), ("old".into(), "~/old".into(), false)];
        Look { memory: 0.25, processors: 0.5, disk: 7 << 30, environments, created: None }
    }

    /// Adds a host that only says that it has bays, until the test ends.
    fn pretend(server: &Server, admin: &Person, name: &str) -> tokio::runtime::Runtime {
        let output = admin.succeed(&["admin", "host", "add", name]);
        let code = output.split(&server.address()).nth(1).unwrap().split_whitespace().next().unwrap().to_owned();
        let Joined { token, .. } =
            hangar_link::Server::new(&server.address(), None).unwrap().ask("POST", "/hosts/join", &Join { code }).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let machine = Machine { architecture: "x86_64".into(), memory: 64 << 30, processors: 16, disk: Some(1 << 40) };
        runtime.spawn(pretend::host(server.address(), token, machine, look));
        wait_until("the host is connected", || {
            let hosts = admin.json(&["admin", "host", "list", "--json"]);
            hosts.as_array().unwrap().iter().any(|host| host["name"] == name && host["is_connected"] == true)
        });
        runtime
    }

    #[test]
    #[ignore = "needs Docker"]
    fn pages_learn_what_there_is() {
        let backups = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let server = Server::start_with(&["--backups", backups.path().to_str().unwrap(), "--keep-backups", "3"]);
        let admin = server.admin();
        server.person(&admin, "ana");
        admin.succeed(&["admin", "team", "add", "core"]);
        admin.succeed(&["admin", "user", "team", "ana", "core"]);
        admin.succeed(&["admin", "limit", "set", "--bays", "3", "--memory", "48G", "--unused", "8h"]);
        admin.succeed(&["admin", "limit", "set", "--user", "ana", "--memory", "32G"]);
        admin.succeed(&["admin", "limit", "set", "--team", "core", "--cpus", "20"]);
        let browser = Browser::new(&server);
        browser.sign_in("ana", PASSWORD);

        let about = browser.ask("GET", "/server", None).json();
        assert_eq!((&about["types"], &about["sizes"]), (&json!(["vm"]), &Value::Null));
        assert_eq!(about["backups"], json!({"every": 24, "kept": 3, "kept_of_deleted": 30}));
        let _host = pretend(&server, &admin, "north");
        let about = browser.ask("GET", "/server", None).json();
        let gigabytes = |size: &Value| (size["memory"].as_u64().unwrap() >> 30, size["processors"].as_u64().unwrap());
        assert_eq!((gigabytes(&about["sizes"]["usual"]), gigabytes(&about["sizes"]["most"])), ((4, 4), (64, 16)));

        let events = browser.ask("POST", "/bays", Some(json!({"name": "watch", "type": "vm", "template": "ubuntu"}))).text;
        assert!(events.contains("Downloading ubuntu") && events.trim().ends_with("\"done\""), "{events}");
        let bay = || browser.ask("GET", "/own-bays", None).json()[0].clone();
        wait_until("it was measured twice", || bay()["used"]["processors"].is_f64());
        let bay = bay();
        assert_eq!((&bay["owner"], &bay["host"], &bay["name"]), (&json!("ana"), &json!("north"), &json!("watch")));
        assert_eq!((&bay["used"]["memory"], &bay["used"]["disk"]), (&json!(1_u64 << 30), &json!(7_u64 << 30)));
        assert!((1.5..2.5).contains(&bay["used"]["processors"].as_f64().unwrap()));
        assert_eq!(gigabytes(&bay["most"]), (64, 16));

        let limits = browser.ask("GET", "/me/limits", None).json();
        let person = &limits["person"];
        assert_eq!((&person["limits"]["bays"], &person["limits"]["memory"]), (&json!(3), &json!(32_u64 << 30)));
        assert_eq!((&person["limits"]["unused"], &person["used"]["memory"]), (&json!(8 * 60 * 60), &json!(4_u64 << 30)));
        assert_eq!((&limits["team"]["whom"], &limits["team"]["limits"]["processors"]), (&json!({"team": "core"}), &json!(20)));

        assert!(browser.ask("POST", "/bays/watch/backup", Some(Value::Null)).text.trim().ends_with("\"done\""));
        assert_eq!(browser.ask("GET", "/backups", None).json()[0]["bay"], "watch");
        assert_eq!(bay["can_be_suspended"], true);
        assert!(browser.ask("POST", "/bays/watch/suspend", Some(Value::Null)).text.trim().ends_with("\"done\""));
        assert_eq!(browser.ask("GET", "/own-bays", None).json()[0]["status"], "suspended");
        assert!(browser.ask("POST", "/bays/watch/stop", Some(Value::Null)).text.trim().ends_with("\"done\""));
        let stopped = browser.ask("GET", "/own-bays", None).json()[0]["used"].clone();
        assert_eq!(stopped, json!({"processors": null, "memory": null, "disk": 7_u64 << 30}));
        // Its name is also a part of the API.
        assert_eq!(browser.ask("DELETE", "/bays/watch", None).status, 200);
        assert_eq!(browser.ask("GET", "/own-bays", None).json(), json!([]));

        let found = |action: &str| {
            let entries = record(&admin, &["--about", "ana/watch", "--action", action]);
            entries.iter().map(|entry| entry.split(' ').nth(1).unwrap().to_owned()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(found("bay.*"), "bay.create bay.backup bay.suspend bay.stop bay.remove");
        assert_eq!(found("bay.stop, bay.create"), "bay.create bay.stop");
        assert_eq!(found("bay"), "");
    }

    #[test]
    #[ignore = "needs Docker"]
    fn addresses_of_pages_are_pages() {
        let server = Server::start();
        let browser = Browser::new(&server);
        let page = browser.send("GET", "/hosts/north-1", None, &[]);
        assert!(page.headers.contains("content-type: text/html") && page.headers.contains("frame-ancestors 'none'"));
        assert_eq!(browser.send("GET", "/assets/none.js", None, &[]).status, 404);
        // Programs get what they can read.
        assert!(browser.send("GET", "/api/v1/none", None, &[]).json()["error"].is_string());
        assert!(browser.send("POST", "/none", None, &[]).json()["error"].is_string());
    }
}

mod company {
    use super::*;

    /// Whom someone is signed in as.
    fn signed_in(person: &Person, options: &[&str]) -> String {
        let output = person.sign_in_with_browser(options);
        assert!(output.status.success(), "{}", text(&output.stderr));
        person.json(&["servers", "--json"])[1]["person"].as_str().unwrap().to_owned()
    }

    fn refused(person: &Person, options: &[&str]) -> String {
        let output = person.sign_in_with_browser(options);
        assert!(!output.status.success());
        text(&output.stderr)
    }

    #[test]
    #[ignore = "needs Docker"]
    fn people_sign_in_with_their_companys_accounts() {
        let provider = Provider::start();
        let server = Server::start_for(&provider, &["--oidc-add-people"]);
        let admin = server.admin();
        provider.is("1", "Ana.Berg@example.com", &[]);
        let ana = server.nobody();
        assert_eq!(signed_in(&ana, &[]), "ana-berg");
        assert_eq!(signed_in(&server.nobody(), &[]), "ana-berg");
        // It is the provider's ID that counts, not the name.
        provider.is("1", "ana.miller@example.com", &[]);
        assert_eq!(signed_in(&server.nobody(), &[]), "ana-berg");
        provider.is("2", "ana.berg@example.org", &[]);
        assert_eq!(signed_in(&server.nobody(), &[]), "ana-berg2");
        provider.is("3", "root", &[]);
        assert_eq!(signed_in(&server.nobody(), &[]), "root2");
        assert_eq!(admin.names(&["admin", "user", "list", "--json"]), ["admin", "ana-berg", "ana-berg2", "root2"]);

        // An account that isn't linked may be someone else's.
        let ben = server.person(&admin, "ben");
        provider.is("4", "ben", &[]);
        assert!(refused(&server.nobody(), &[]).contains("isn't linked to Example"));
        assert_eq!(signed_in(&ben, &["--link"]), "ben");
        assert_eq!(signed_in(&server.nobody(), &[]), "ben");
        assert!(server.nobody().sign_in("ben", PASSWORD).status.success());
        // One there is for one here.
        assert!(refused(&admin, &["--link"]).contains("You are ben here already"));

        provider.refuse();
        assert!(refused(&server.nobody(), &[]).contains("Example didn't let you sign in: You are not assigned"));
        admin.succeed(&["admin", "user", "disable", "ben"]);
        provider.is("4", "ben", &[]);
        assert!(refused(&server.nobody(), &[]).contains("turned off"));
        assert_eq!(record(&admin, &["--action", "user.link"]), ["ben user.link ben"]);
    }

    #[test]
    #[ignore = "needs Docker"]
    fn a_browser_elsewhere_shows_a_code() {
        let provider = Provider::start();
        let server = Server::start_for(&provider, &["--oidc-add-people"]);
        provider.is("1", "ana", &[]);
        // Runs the command, takes the browser where it says, and gives it a code.
        let sign_in = |person: &Person, other_code: Option<&str>| {
            let mut command = person.command(&["login", &server.address(), "--name", "test", "--no-browser"]);
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
            let mut lines = BufReader::new(child.stderr.take().unwrap()).lines().map(Result::unwrap);
            let address = lines.find(|line| line.trim().starts_with("http")).unwrap();
            let page = Command::new("curl").args(["--silent", "--location", address.trim()]).output().unwrap();
            let page = text(&page.stdout);
            let code = page.split("<strong><code>").nth(1).unwrap().split('<').next().unwrap().to_owned();
            writeln!(child.stdin.take().unwrap(), "{}", other_code.unwrap_or(&code)).unwrap();
            let rest: Vec<_> = lines.collect();
            (child.wait().unwrap().success(), rest.join("\n"), code)
        };
        let (is_in, _, code) = sign_in(&server.nobody(), None);
        assert!(is_in);
        // Used already.
        assert!(sign_in(&server.nobody(), Some(&code)).1.contains("The code is wrong"));
        // Good, but for another command, as it would be for someone who was talked into passing it on.
        let (_, _, unused) = sign_in(&server.nobody(), Some("other"));
        assert!(sign_in(&server.nobody(), Some(&unused)).1.contains("The code is wrong"));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn who_leaves_the_company_is_out() {
        let provider = Provider::start();
        let mut server = Server::start_for(&provider, &["--oidc-add-people", "--oidc-admins", "ops"]);
        let admin = server.admin();
        admin.succeed(&["admin", "team", "add", "core", "--group", "developers"]);
        admin.succeed(&["admin", "team", "add", "guests"]);
        let about = |name: &str| {
            let people = admin.json(&["admin", "user", "list", "--json"]);
            let person = people.as_array().unwrap().iter().find(|person| person["name"] == name).unwrap().clone();
            (person["is_admin"] == true, person["team"].as_str().unwrap_or("-").to_owned())
        };
        let ana = server.nobody();
        provider.is("1", "ana", &["developers", "staff"]);
        signed_in(&ana, &[]);
        assert_eq!(about("ana"), (false, "core".into()));

        // The provider is asked after an hour.
        let later = |server: &mut Server, time: &str| {
            server.change(&format!("update sessions set checked = now() - interval '{time}' where checked is not null"));
            server.start_again();
        };
        provider.is("1", "ana", &["ops"]);
        later(&mut server, "2 hours");
        wait_until("the groups are followed", || about("ana") == (true, "-".into()));
        ana.succeed(&["admin", "user", "team", "ana", "guests"]);
        // It gave another token to ask with. Teams without a group are for administrators to say.
        provider.is("1", "ana", &[]);
        later(&mut server, "2 hours");
        wait_until("the groups are followed again", || about("ana") == (false, "guests".into()));

        // Without the provider, people go on for a day.
        provider.is_down(true);
        later(&mut server, "20 hours");
        thread::sleep(Duration::from_secs(1));
        ana.succeed(&["list"]);
        later(&mut server, "25 hours");
        assert!(ana.fail(&["list"]).contains("your session has ended"));

        provider.is_down(false);
        signed_in(&ana, &[]);
        provider.dismiss("1");
        later(&mut server, "2 hours");
        wait_until("the session has ended", || !ana.command(&["list"]).output().unwrap().status.success());
        assert!(record(&admin, &["--action", "user.sign-out"]).contains(&"- user.sign-out ana".to_owned()));
    }

    #[test]
    #[ignore = "needs Docker"]
    fn passwords_can_be_for_a_few() {
        let provider = Provider::start();
        let mut server = Server::start_for(&provider, &[]);
        let admin = server.admin();
        let ben = server.person(&admin, "ben");
        server.options.extend(["--passwords-for", "admin"].map(str::to_owned));
        server.start_again();
        admin.succeed(&["list"]);
        assert!(ben.fail(&["list"]).contains("not signed in"));
        assert!(text(&ben.sign_in("ben", PASSWORD).stderr).contains("Most people sign in with Example"));

        // Only who was added gets in, with the code.
        provider.is("1", "someone", &[]);
        assert!(refused(&server.nobody(), &[]).contains("You have no account here"));
        let added = admin.succeed(&["admin", "user", "add", "cleo"]);
        assert!(added.contains("--link"));
        assert!(!added.contains("password"));
        let cleo = server.nobody();
        assert!(text(&cleo.with_input(&["login", &server.address(), "--code", &code(&added)], PASSWORD).stderr).contains("--link"));
        assert_eq!(signed_in(&cleo, &["--link", "--code", &code(&added)]), "cleo");
        assert!(refused(&server.nobody(), &["--link", "--code", &code(&added)]).contains("was used already"));
        assert_eq!(signed_in(&server.nobody(), &[]), "cleo");
    }
}

mod bays {
    use super::*;

    fn create(person: &Person, name: &str) {
        person.succeed(&["bay", "create", name, "--type", "vm", "--memory", "2G", "--cpus", "2"]);
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn a_bay_on_a_server_is_like_one_here() {
        let server = Server::start();
        let admin = server.admin();
        let host = Host::join(&server, &admin, "box");
        let ana = server.person(&admin, "ana");
        create(&ana, "work");
        assert_eq!(ana.succeed(&["bay", "run", "work", "--", "sh", "-c", "whoami; hostname"]), "ana\nwork\n");
        assert!(ana.fail(&["bay", "create", "work", "--type", "vm"]).contains("already a bay named work"));

        // Programs run as if they were here.
        let output = ana.with_input(&["bay", "run", "--", "sh", "-c", "cat; echo error >&2; exit 7"], "input");
        assert_eq!((text(&output.stdout), text(&output.stderr), output.status.code()), ("input".into(), "error\n".into(), Some(7)));
        let many = "0123456789abcde\n".repeat(1 << 20);
        assert!(ana.with_input(&["bay", "run", "--", "cat"], &many).stdout == many.as_bytes());

        ana.succeed(&["create", "api"]);
        assert_eq!(ana.names(&["list", "--json"]), ["api"]);
        let stats = ana.json(&["stats", "--json"]);
        assert!(stats[0]["usage"]["memory"].as_u64().unwrap() > 0 && stats[0]["environments"][0]["name"] == "api", "{stats}");
        let (file, copy) = (ana.home.path().join("file"), ana.home.path().join("copy"));
        fs::write(&file, &many).unwrap();
        ana.succeed(&["cp", file.to_str().unwrap(), "api:/tmp"]);
        ana.succeed(&["cp", "api:/tmp/file", copy.to_str().unwrap()]);
        assert!(fs::read(&copy).unwrap() == many.as_bytes());
        assert!(ana.fail(&["bay", "share", "work", "/usr/share"]).contains("can't share folders of this computer"));
        ana.succeed(&["run", "api", "--", "docker", "pull", "-q", "busybox:1.37"]);
        assert!(ana.succeed(&["bay", "clean", "--images"]).starts_with("Freed "));
        assert_eq!(ana.succeed(&["run", "api", "--", "docker", "images", "-q"]), "");

        // A stopped bay is started when it is needed.
        ana.succeed(&["bay", "resize", "work", "--cpus", "1"]);
        ana.succeed(&["bay", "stop", "work"]);
        let bays = ana.json(&["bay", "list", "--json"]);
        assert_eq!((&bays[0]["status"], &bays[0]["size"]["processors"]), (&"stopped".into(), &1.into()));
        assert_eq!(ana.json(&["list", "--json"])[0]["status"], "stopped");
        assert_eq!(ana.succeed(&["bay", "run", "--", "nproc"]), "1\n");

        // A new system keeps the homes.
        ana.succeed(&["bay", "run", "--", "sh", "-c", "touch ~/kept; sudo touch /opt/gone"]);
        ana.succeed(&["bay", "rebuild", "work", "--yes"]);
        assert_eq!(ana.succeed(&["bay", "run", "--", "sh", "-c", "ls ~ /opt"]).matches("kept").count(), 1);
        assert!(!ana.succeed(&["bay", "run", "--", "ls", "/opt"]).contains("gone"));

        ana.succeed(&["bay", "remove", "work", "--yes"]);
        assert_eq!((ana.names(&["bay", "list", "--json"]).len(), host.bays()), (0, 0));
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn people_have_only_their_own_bays() {
        let server = Server::start();
        let admin = server.admin();
        let host = Host::join(&server, &admin, "box");
        let (ana, ben) = (server.person(&admin, "ana"), server.person(&admin, "ben"));
        thread::scope(|scope| {
            for person in [&ana, &ben] {
                scope.spawn(|| create(person, "work"));
            }
        });
        for (person, name) in [(&ana, "ana\n"), (&ben, "ben\n")] {
            assert_eq!(person.succeed(&["bay", "run", "work", "--", "whoami"]), name);
        }
        ana.succeed(&["bay", "run", "--", "sh", "-c", "echo secret > ~/file"]);
        ben.fail(&["bay", "run", "--", "sh", "-c", "cat ~/file"]);

        // An administrator sees them and can stop and remove them, but can't get in.
        assert!(admin.fail(&["bay", "run", "work", "--", "true"]).contains("no bay named work"));
        assert!(admin.succeed(&["admin", "bay", "list"]).contains("ana/work"));
        assert!(ana.fail(&["admin", "bay", "list"]).contains("Only an administrator"));
        admin.succeed(&["admin", "bay", "stop", "ben/work"]);
        assert_eq!(ben.json(&["bay", "list", "--json"])[0]["status"], "stopped");
        assert!(admin.fail(&["admin", "user", "remove", "ben"]).contains("still has bays: work"));
        assert!(admin.fail(&["admin", "host", "remove", "box"]).contains("still has bays"));
        admin.succeed(&["admin", "bay", "remove", "ben/work", "--yes"]);
        admin.succeed(&["admin", "user", "remove", "ben"]);
        assert_eq!(host.bays(), 1);
        // Who used a bay is recorded once, and not for each command.
        assert_eq!(record(&admin, &["--about", "ana/work"]), ["ana bay.create ana/work", "ana bay.connect ana/work"]);
        let about_ben = ["ben bay.create", "ben bay.connect", "admin bay.stop", "admin bay.remove"];
        assert_eq!(record(&admin, &["--about", "ben/work"]), about_ben.map(|entry| format!("{entry} ben/work")));

        // What someone runs ends with their account.
        let mut running = ana.command(&["bay", "run", "work", "--", "sleep", "1000"]).spawn().unwrap();
        wait_until("the program runs", || ana.command(&["bay", "run", "work", "--", "pgrep", "sleep"]).output().unwrap().status.success());
        admin.succeed(&["admin", "user", "disable", "ana"]);
        wait_until("the connection has ended", || running.try_wait().unwrap().is_some());
        assert_eq!(admin.json(&["admin", "bay", "list", "--json"])[0]["owner"], "ana");
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn bays_go_on_without_the_server() {
        let mut server = Server::start();
        let admin = server.admin();
        let mut host = Host::join(&server, &admin, "box");
        create(&admin, "work");
        let mut watched =
            admin.command(&["bay", "list", "--json", "--watch"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut lines = BufReader::new(watched.stdout.take().unwrap()).lines();
        assert!(lines.next().unwrap().unwrap().contains("running"));

        let started = "sudo systemd-run --quiet --unit counting sleep 1000";
        admin.succeed(&["bay", "run", "work", "--", "sh", "-c", started]);
        server.start_again();
        host.wait(&admin, "box");
        wait_until("the bay is connected", || admin.json(&["bay", "list", "--json"])[0]["status"] == "running");
        admin.succeed(&["bay", "run", "work", "--", "systemctl", "is-active", "counting"]);
        assert!(watched.wait().unwrap().code() == Some(125));

        // Changes are told as they happen.
        let mut watched = admin.command(&["bay", "list", "--json", "--watch"]).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(watched.stdout.take().unwrap()).lines();
        assert!(lines.next().unwrap().unwrap().contains("running"));
        admin.succeed(&["bay", "stop", "work"]);
        assert!(lines.next().unwrap().unwrap().contains("stopped"));

        // A bay of a host that is away can't be used. If it is removed, the host deletes it when it is back.
        host.end();
        assert!(lines.next().unwrap().unwrap().contains("unavailable"));
        watched.kill().unwrap();
        watched.wait().unwrap();
        assert!(admin.fail(&["bay", "run", "work", "--", "true"]).contains("isn't connected"));
        admin.succeed(&["bay", "remove", "work", "--yes"]);
        assert_eq!((admin.names(&["bay", "list", "--json"]).len(), host.bays()), (0, 1));
        host.child = Host::run(&host.data);
        wait_until("the bay's files are gone", || host.bays() == 0);
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn people_and_teams_have_limits() {
        let server = Server::start();
        let admin = server.admin();
        let _host = Host::join(&server, &admin, "box");
        let (ana, ben) = (server.person(&admin, "ana"), server.person(&admin, "ben"));
        let limit = |arguments: &[&str]| admin.succeed(&[&["admin", "limit", "set"], arguments].concat());
        let refused = |person: &Person, arguments: &[&str]| person.fail(&[&["bay"], arguments, &["--memory", "2G"]].concat());
        let new = ["create", "other", "--type", "vm"];

        limit(&["--bays", "1", "--memory", "3G"]);
        create(&ana, "work");
        assert!(refused(&ana, &new).contains("You can have 1 bay, and that one is there already"));
        limit(&["--user", "ana", "--bays", "5"]);
        let said = refused(&ana, &new);
        assert!(said.contains("You can have 3 GB of memory in all of your bays. The others have 2, and this one would have 2"), "{said}");
        assert!(ana.fail(&["bay", "resize", "work", "--memory", "4G"]).contains("this one would have 4"));
        assert_eq!(ana.json(&["bay", "list", "--json"])[0]["size"]["memory"], 2u64 << 30);

        // A team has its limits together.
        admin.succeed(&["admin", "team", "add", "core"]);
        for name in ["ana", "ben"] {
            admin.succeed(&["admin", "user", "team", name, "core"]);
        }
        assert_eq!(admin.json(&["admin", "team", "list", "--json"])[0]["people"], serde_json::json!(["ana", "ben"]));
        limit(&["--team", "core", "--cpus", "3"]);
        let said = refused(&ben, &["create", "work", "--type", "vm", "--cpus", "2"]);
        assert!(said.contains("The team core can have 3 processors in all of its bays. The others have 2"), "{said}");
        let all = admin.json(&["admin", "limit", "list", "--json"]);
        assert_eq!((&all[0]["whom"], &all[0]["limits"]["bays"]), (&"everyone".into(), &1.into()));
        assert_eq!((&all[1]["whom"]["team"], &all[1]["used"]["processors"]), (&"core".into(), &2.into()));
        assert_eq!((&all[2]["whom"]["person"], &all[2]["used"]["memory"]), (&"ana".into(), &(2u64 << 30).into()));

        // What there is already may stay as it is and get smaller, whatever the limits are now.
        limit(&["--user", "ana", "--memory", "1G"]);
        ana.succeed(&["bay", "resize", "work", "--memory", "1536M"]);
        admin.succeed(&["admin", "team", "remove", "core"]);
        create(&ben, "work");
        assert!(admin.fail(&["admin", "limit", "set", "--team", "core", "--bays", "1"]).contains("no team named core"));
        assert_eq!(record(&admin, &["--action", "team.limit"]), ["admin team.limit core"]);
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn bays_move_between_machines() {
        let server = Server::start();
        let admin = server.admin();
        let one = Host::join(&server, &admin, "one");
        let ana = server.person(&admin, "ana");
        create(&ana, "work");
        ana.succeed(&["create", "api"]);
        ana.succeed(&[
            "run",
            "api",
            "--",
            "sh",
            "-c",
            "head -c 50M /dev/urandom > big; sha256sum big > sum; echo kept | sudo tee /etc/kept",
        ]);
        let is_whole = |person: &Person| {
            person.succeed(&["run", "api", "--", "sh", "-c", "sha256sum --check sum && cat /etc/kept"]);
        };
        let bay = || {
            let all = admin.json(&["admin", "bay", "list", "--json"]);
            assert_eq!(all.as_array().unwrap().len(), 1);
            (all[0]["host"].as_str().unwrap().to_owned(), all[0]["status"].as_str().unwrap().to_owned())
        };
        assert!(admin.fail(&["admin", "bay", "move", "ana/work"]).contains("No other host is connected"));

        let mut two = Host::join(&server, &admin, "two");
        assert!(admin.fail(&["admin", "bay", "move", "ana/work", "one"]).contains("on one already"));
        assert!(ana.fail(&["admin", "bay", "move", "ana/work", "two"]).contains("administrator"));
        // In MB.
        let size = |host: &Host| -> u64 {
            let output = Command::new("du").arg("-sm").arg(host.data.path().join("bays")).output().unwrap();
            text(&output.stdout).split_whitespace().next().unwrap().parse().unwrap()
        };
        let before = size(&one);
        // The copy doesn't count as another bay.
        admin.succeed(&["admin", "limit", "set", "--user", "ana", "--bays", "1"]);
        let mut moving = admin.command(&["admin", "bay", "move", "ana/work", "two"]).stderr(Stdio::null()).spawn().unwrap();
        let mut refusals = vec![];
        let result = loop {
            if let Some(result) = moving.try_wait().unwrap() {
                break result;
            }
            let output = ana.command(&["bay", "start", "work"]).output().unwrap();
            if !output.status.success() {
                refusals.push(text(&output.stderr));
            }
        };
        assert!(result.success());
        assert!(refusals.iter().any(|refusal| refusal.contains("is being moved to another host")), "{refusals:?}");
        assert!(size(&two) < before + 500, "{} MB became {}", before, size(&two));
        assert_eq!(bay(), ("two".into(), "running".into()));
        assert_eq!((one.bays(), two.bays()), (0, 1));
        is_whole(&ana);
        assert_eq!(ana.names(&["list", "--json"]), ["api"]);

        // One that can't be moved goes on where it is.
        let bays = one.data.path().join("bays");
        fs::set_permissions(&bays, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(!admin.fail(&["admin", "bay", "move", "ana/work"]).is_empty());
        fs::set_permissions(&bays, fs::Permissions::from_mode(0o711)).unwrap();
        assert_eq!(bay(), ("two".into(), "running".into()));
        is_whole(&ana);

        // A stopped one stays stopped. Its host gets no others.
        ana.succeed(&["bay", "stop", "work"]);
        admin.succeed(&["admin", "host", "close", "two", "--move-bays"]);
        assert_eq!(bay(), ("one".into(), "stopped".into()));
        assert_eq!((one.bays(), two.bays()), (1, 0));
        is_whole(&ana);
        admin.succeed(&["admin", "host", "close", "one"]);
        assert!(ana.fail(&["bay", "create", "other", "--type", "vm"]).contains("No host is connected"));
        admin.succeed(&["admin", "host", "open", "one"]);
        two.end();
        assert!(admin.fail(&["admin", "bay", "move", "ana/work", "two"]).contains("no host two that is connected"));
        assert_eq!(record(&admin, &["--action", "bay.move"]), ["admin bay.move ana/work", "admin bay.move ana/work"]);
    }

    #[test]
    #[ignore = "needs a kernel, to be allowed virtual machines, and a file system that can copy files at once, as APFS and XFS can"]
    fn bays_are_backed_up() {
        let storage = tempfile::Builder::new().prefix("backups-").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let place = storage.path().to_str().unwrap();
        let server = Server::start_with(&["--backups", place, "--keep-backups", "2"]);
        let admin = server.admin();
        let mut one = Host::join(&server, &admin, "one");
        let ana = server.person(&admin, "ana");
        let ben = server.person(&admin, "ben");
        let backups = |person: &Person| -> Vec<String> {
            let list = person.json(&["backup", "list", "--json"]);
            list.as_array().unwrap().iter().map(|backup| backup["id"].as_str().unwrap().to_owned()).collect()
        };
        let files = || fs::read_dir(place).unwrap().count();
        assert!(ana.fail(&["--server", "local", "backup", "list"]).contains("Only servers keep backups"));
        create(&ana, "work");
        ana.succeed(&["create", "api"]);
        let write = |text: &str| drop(ana.succeed(&["run", "api", "--", "sh", "-c", &format!("echo {text} > file")]));
        let read = |bay: &str| ana.succeed(&["run", "--bay", bay, "api", "--", "cat", "file"]).trim().to_owned();
        write("first");
        ana.succeed(&["bay", "run", "work", "--", "sudo", "systemd-run", "--quiet", "--unit", "counting", "sleep", "1000"]);
        ana.succeed(&["backup", "create"]);
        // The bay went on meanwhile.
        ana.succeed(&["bay", "run", "work", "--", "systemctl", "is-active", "counting"]);
        write("second");
        let first = backups(&ana).remove(0);

        // It has what the bay had then, beside the bay.
        assert!(ana.fail(&["backup", "restore", &first]).contains("already a bay named work"));
        ana.succeed(&["backup", "restore", &first, "--as", "old"]);
        assert_eq!(ana.names(&["bay", "list", "--json"]), ["old", "work"]);
        assert_eq!((read("old"), read("work")), ("first".into(), "second".into()));
        ana.succeed(&["bay", "remove", "old", "--yes"]);

        // It is only for whom it belongs to, and within their limits.
        assert!(backups(&ben).is_empty());
        assert!(ben.fail(&["backup", "restore", &first]).contains("There is no backup"));
        assert!(ben.fail(&["backup", "remove", &first, "--yes"]).contains("There is no backup"));
        assert!(ben.fail(&["admin", "backup", "list"]).contains("administrator"));
        admin.succeed(&["admin", "limit", "set", "--user", "ana", "--bays", "1"]);
        assert!(ana.fail(&["backup", "restore", &first, "--as", "old"]).contains("can have 1 bay"));
        admin.succeed(&["admin", "limit", "set", "--user", "ana", "--bays", "none"]);

        // Of one that is damaged, nothing is left.
        let file = storage.path().join(format!("{first}.bay"));
        let whole = fs::read(&file).unwrap();
        let mut damaged = whole.clone();
        damaged[whole.len() / 2] ^= 1;
        fs::write(&file, damaged).unwrap();
        assert!(!ana.fail(&["backup", "restore", &first, "--as", "old"]).is_empty());
        fs::write(&file, &whole[..whole.len() / 2]).unwrap();
        assert!(!ana.fail(&["backup", "restore", &first, "--as", "old"]).is_empty());
        fs::write(&file, whole).unwrap();
        assert_eq!((ana.names(&["bay", "list", "--json"]), one.bays()), (vec!["work".to_owned()], 1));

        // The server makes them by itself, and keeps only the last ones.
        let days_pass = |days: u32| {
            for table in ["bays", "backups"] {
                server.change(&format!("update {table} set created = created - interval '{days} days'"));
            }
        };
        days_pass(2);
        wait_until("there is another backup", || backups(&ana).len() == 2);
        days_pass(2);
        wait_until("the first is gone", || files() == 2 && !backups(&ana).contains(&first));

        // The machine breaks, and another takes its place.
        let last = backups(&ana).pop().unwrap();
        one.end();
        admin.succeed(&["admin", "bay", "remove", "ana/work", "--yes"]);
        admin.succeed(&["admin", "host", "remove", "one"]);
        let two = Host::join(&server, &admin, "two");
        admin.succeed(&["admin", "backup", "restore", &last]);
        assert_eq!(read("work"), "second");
        assert_eq!(two.bays(), 1);
        ana.succeed(&["backup", "remove", &last, "--yes"]);
        assert_eq!(files(), 1);
        // That of a bay that is gone.
        server.change("update backups set orphaned = now() - interval '31 days'");
        wait_until("the last is gone", || files() == 0);
        assert!(backups(&ana).is_empty());
        assert_eq!(record(&admin, &["--action", "bay.restore"]), ["ana bay.restore ana/old", "admin bay.restore ana/work"]);
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn administrators_give_images_names() {
        let mut registry = Registry::start();
        let first = registry.add("first");
        let server = Server::start_with(&["--registries", &registry.logins()]);
        let admin = server.admin();
        let host = Host::join(&server, &admin, "box");
        let ana = server.person(&admin, "ana");
        admin.succeed(&["admin", "template", "set", "node", &first]);
        assert!(ana.fail(&["admin", "template", "set", "node", "alpine"]).contains("administrator"));
        assert_eq!(ana.names(&["template", "list", "--json"]), ["node", "rocky", "ubuntu"]);

        // Only for what the administrator chose, the server's login counts.
        assert!(ana.fail(&["bay", "create", "work", "--type", "vm", "--from", &first]).contains("The registry needs a login"));
        ana.succeed(&["bay", "create", "work", "--type", "vm", "--memory", "2G", "--from", "node"]);
        assert!(ana.fail(&["bay", "create", "other", "--type", "vm", "--from", &first]).contains("The registry needs a login"));
        let made = || ana.succeed(&["bay", "run", "work", "--", "cat", "/made"]);
        let template = || ana.json(&["bay", "list", "--json"])[0]["template"].clone();
        assert_eq!((made().as_str(), template()), ("first\n", "node".into()));
        assert_eq!(host.bays(), 1);

        // Another image under the name is for the next rebuild.
        let second = registry.add("second");
        admin.succeed(&["admin", "template", "set", "node", &second]);
        assert_eq!(made(), "first\n");
        ana.succeed(&["bay", "rebuild", "work", "--yes"]);
        assert_eq!((made().as_str(), template()), ("second\n", "node".into()));

        admin.succeed(&["admin", "template", "remove", "node"]);
        assert_eq!((made().as_str(), template()), ("second\n", second.into()));
        assert!(ana.fail(&["bay", "rebuild", "work", "--yes"]).contains("The registry needs a login"));
        ana.succeed(&["bay", "rebuild", "work", "--yes", "--from", "ubuntu"]);
        assert_eq!(template(), "ubuntu");
        let said = record(&admin, &["--about", "node"]);
        assert_eq!(said, ["admin template.set node", "admin template.set node", "admin template.remove node"]);
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn monitoring_reads_what_bays_use() {
        let server = Server::start_with(&["--listen-metrics", "127.0.0.1:0"]);
        let admin = server.admin();
        let _host = Host::join(&server, &admin, "box");
        let address = server.log().split("Metrics are at ").nth(1).unwrap().split_whitespace().next().unwrap().to_owned();
        let read = |path: &str| {
            let output = Command::new("curl").args(["--silent", &format!("http://{address}{path}")]).output().unwrap();
            text(&output.stdout)
        };
        let value = |name: &str| -> Option<f64> {
            let metrics = read("/metrics");
            metrics.lines().find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
        };
        create(&admin, "work");
        let bay = r#"{owner="admin",bay="work",host="box"}"#;
        assert_eq!(value(r#"hangar_host_connected{host="box"}"#), Some(1.0));
        assert_eq!(value(r#"hangar_host_promised_memory_bytes{host="box"}"#), Some(2.0 * f64::from(1 << 30)));
        assert_eq!(value(&format!("hangar_bay_running{bay}")), Some(1.0));
        assert_eq!(value(&format!("hangar_bay_processors{bay}")), Some(2.0));
        wait_until("the bay tells what it uses", || value(&format!("hangar_bay_memory_bytes{bay}")).is_some());
        let memory = value(&format!("hangar_bay_memory_bytes{bay}")).unwrap();
        assert!((10e6..2e9).contains(&memory), "{memory}");
        assert!(value(&format!("hangar_bay_processor_seconds_total{bay}")).unwrap() > 0.1);
        assert!(value(&format!("hangar_bay_disk_bytes{bay}")).unwrap() > 100e6);

        admin.succeed(&["bay", "stop", "work"]);
        assert_eq!(value(&format!("hangar_bay_running{bay}")), Some(0.0));
        assert_eq!(value(&format!("hangar_bay_memory_bytes{bay}")), None);
        // Nothing else is there, and these aren't where people are.
        assert_eq!(read("/api/v1/bays"), "");
        assert!(
            !text(&Command::new("curl").args(["--silent", &format!("{}/metrics", server.address())]).output().unwrap().stdout)
                .contains("hangar_bay")
        );
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn bays_that_nobody_uses_are_suspended() {
        let server = Server::start();
        let admin = server.admin();
        let _host = Host::join(&server, &admin, "box");
        let names = ["unused", "connected", "working"];
        thread::scope(|scope| {
            for name in names {
                let admin = &admin;
                scope.spawn(move || create(admin, name));
            }
        });
        let mut connected = admin.command(&["bay", "run", "connected", "--", "sleep", "1000"]).spawn().unwrap();
        // Nobody is connected to it, as when an agent goes on by itself.
        let work = "sudo systemd-run --quiet sh -c 'while :; do timeout 0.1 sh -c \"while :; do :; done\"; sleep 1; done'";
        admin.succeed(&["bay", "run", "working", "--", "sh", "-c", work]);
        admin.succeed(&["bay", "run", "unused", "--", "sudo", "systemd-run", "--quiet", "--unit", "idle", "sleep", "1000"]);
        admin.succeed(&["admin", "limit", "set", "--unused", "1m"]);
        let running = || {
            let bays = admin.json(&["bay", "list", "--json"]);
            let running = bays.as_array().unwrap().iter().filter(|bay| bay["status"] == "running");
            running.map(|bay| bay["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        let start = Instant::now();
        while running().len() == 3 && start.elapsed() < 4 * PATIENCE {
            thread::sleep(Duration::from_secs(1));
        }
        assert_eq!(running(), ["connected", "working"]);
        assert_eq!(record(&admin, &["--action", "bay.suspend, bay.stop"]), ["- bay.suspend admin/unused"]);
        thread::sleep(PATIENCE);
        assert_eq!(running(), ["connected", "working"]);
        connected.kill().unwrap();
        connected.wait().unwrap();
        // It goes on when it is needed, with what ran in it.
        assert_eq!(admin.succeed(&["bay", "run", "unused", "--", "systemctl", "is-active", "idle"]), "active\n");

        // Also when someone says so.
        admin.succeed(&["bay", "suspend", "unused"]);
        assert!(!running().contains(&"unused".to_owned()));
        assert_eq!(admin.succeed(&["bay", "run", "unused", "--", "systemctl", "is-active", "idle"]), "active\n");
    }

    #[test]
    #[ignore = "needs a kernel, and to be allowed virtual machines"]
    fn nothing_is_left_of_a_bay_that_cannot_be_made() {
        let server = Server::start();
        let admin = server.admin();
        let host = Host::join(&server, &admin, "box");
        let error = admin.fail(&["bay", "create", "work", "--type", "vm", "--from", "localhost:1/no/image"]);
        assert!(error.contains("localhost:1"), "{error}");
        for (what, amount) in [("--memory", "9000G"), ("--disk", "9000000G"), ("--disk", "1G")] {
            let said = admin.fail(&["bay", "create", "work", "--type", "vm", what, amount]);
            assert!(said.contains(if amount == "1G" { "at least" } else { "can have only" }), "{said}");
        }
        assert_eq!((admin.names(&["bay", "list", "--json"]).len(), host.bays()), (0, 0));
        // Its name can be used again.
        create(&admin, "work");
    }
}

/// The programs and bays are outside of homes and folders for temporary files, which bays don't have.
#[cfg(target_os = "linux")]
mod confined {
    use std::net::TcpListener;

    use super::*;

    fn shell(script: &str) -> String {
        let output = Command::new("bash").args(["-c", script]).output().unwrap();
        assert!(output.status.success(), "{script}: {}", text(&output.stderr));
        text(&output.stdout).trim().to_owned()
    }

    /// The service of a machine, as systemd runs it.
    struct Service {
        folder: String,
    }

    impl Service {
        fn start(&self) {
            let Self { folder } = self;
            shell(&format!("systemd-run --quiet --collect --unit hangar-host-test {folder}/hangar-host run --data {folder}/data"));
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            if thread::panicking() {
                eprintln!("{}", shell("journalctl --unit 'hangar-*' --since -3min --output cat | tail -50"));
            }
            let Self { folder } = self;
            // The templates stay for the next time, as they take a while to make.
            shell(&format!(
                "systemctl stop hangar-host-test
                 for bay in {folder}/data/bays/*.json; do systemctl stop hangar-bay-$(basename $bay .json); done
                 rm -rf /var/lib/hangar-test-templates
                 mv {folder}/data/templates /var/lib/hangar-test-templates; rm -rf {folder}"
            ));
        }
    }

    #[test]
    #[ignore = "needs root, systemd and a kernel, and to be allowed virtual machines"]
    fn a_bay_finds_nothing_but_itself() {
        let backups = tempfile::tempdir().unwrap();
        let server = Server::start_with(&["--backups", backups.path().to_str().unwrap()]);
        let admin = server.admin();
        let folder = format!("/var/lib/hangar-test-{}", std::process::id());
        let programs = program("hangar-host").parent().unwrap().to_str().unwrap().to_owned();
        let architecture = std::env::consts::ARCH;
        shell(&format!(
            "mkdir -p {folder}/data; cd {programs}; cp hangar-host hangar-krun {folder}
             cp ../{architecture}-unknown-linux-musl/debug/hangar-agent {folder}/hangar-agent-{architecture}
             cp ../kernel/{architecture}/kernel {folder}/hangar-kernel-{architecture}
             if [ -d /var/lib/hangar-test-templates ]; then mv /var/lib/hangar-test-templates {folder}/data/templates; fi"
        ));
        let service = Service { folder: folder.clone() };
        let output = admin.succeed(&["admin", "host", "add", "box"]);
        let code = output.split(&server.address()).nth(1).unwrap().split_whitespace().next().unwrap();
        shell(&format!("{folder}/hangar-host join {} {code} --data {folder}/data", server.address()));
        service.start();
        let wait_for_host = || {
            wait_until("the host is connected", || admin.json(&["admin", "host", "list", "--json"])[0]["is_connected"] == true);
        };
        wait_for_host();
        for name in ["one", "two"] {
            admin.succeed(&["bay", "create", name, "--type", "vm", "--memory", "1G", "--cpus", "2"]);
        }

        // Neither this machine nor its networks can be reached, by none of their addresses.
        let listener = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || listener.incoming().flatten().for_each(|mut stream| drop(stream.write_all(b"reached\n"))));
        let read = |address: &str| format!("timeout 2 bash -c 'cat < /dev/tcp/{address}/{port}' 2> /dev/null || true");
        assert_eq!(shell(&read("127.0.0.1")), "reached");
        for address in shell("hostname -I; echo 192.168.127.254").split_whitespace().filter(|address| !address.contains(':')) {
            assert_eq!(admin.succeed(&["bay", "run", "one", "--", "bash", "-c", &read(address)]), "", "{address}");
        }

        // Who breaks out of a VM is a user without privileges, which is another one for each bay, and has only the bay's files.
        let mut users = vec![];
        for process in shell("pgrep --full hangar-krun").split_whitespace() {
            let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
            let value =
                |name: &str| status.lines().find_map(|line| line.strip_prefix(name)).unwrap().split_whitespace().collect::<Vec<_>>();
            assert!(value("Uid:").iter().all(|user| user.parse::<u32>().unwrap() > 1_900_000_000), "{status}");
            for capabilities in ["CapInh:", "CapPrm:", "CapEff:", "CapBnd:", "CapAmb:"] {
                assert_eq!(value(capabilities), ["0000000000000000"], "{status}");
            }
            assert_eq!((value("NoNewPrivs:"), value("Seccomp:")), (vec!["1"], vec!["2"]), "{status}");
            users.push(value("Uid:")[0].to_owned());
        }
        users.sort();
        users.dedup();
        assert_eq!(users.len(), 2);
        let folders = shell(&format!("stat --format '%u %a' $(find {folder}/data/bays -mindepth 1 -maxdepth 1 -type d) | sort"));
        assert_eq!(folders, format!("{} 700\n{} 700", users[0], users[1]));
        let user = &users[0];
        let as_user = format!("setpriv --reuid {user} --regid {user} --clear-groups --");
        shell(&format!("! {as_user} ls {folder}/data/bays && ! {as_user} cat {folder}/data/host.json"));

        // Bays go on when the service ends.
        admin.succeed(&["bay", "run", "one", "--", "sudo", "systemd-run", "--quiet", "--unit", "counting", "sleep", "1000"]);
        shell("systemctl kill --signal KILL hangar-host-test; while systemctl is-active hangar-host-test; do sleep 0.1; done");
        service.start();
        wait_for_host();
        wait_until("the bay is connected", || {
            admin.command(&["bay", "run", "one", "--", "systemctl", "is-active", "counting"]).output().unwrap().status.success()
        });

        // All of it can be copied all the same. Whether that works while it runs is up to the file system.
        admin.succeed(&["bay", "run", "one", "--", "sh", "-c", "echo mine > file"]);
        let output = admin.command(&["backup", "create", "one"]).output().unwrap();
        if !output.status.success() {
            assert!(text(&output.stderr).contains("can't copy a bay that runs"), "{}", text(&output.stderr));
            admin.succeed(&["bay", "stop", "one"]);
            admin.succeed(&["backup", "create", "one"]);
        }
        let id = admin.json(&["backup", "list", "--json"])[0]["id"].as_str().unwrap().to_owned();
        admin.succeed(&["backup", "restore", &id, "--as", "three"]);
        assert_eq!(admin.succeed(&["bay", "run", "three", "--", "cat", "file"]), "mine\n");

        for name in ["one", "two", "three"] {
            admin.succeed(&["bay", "remove", name, "--yes"]);
        }
        assert_eq!(shell(&format!("ls {folder}/data/bays")), "");
        // The pattern doesn't match itself.
        shell(&format!("! pgrep --full '[h]angar-(host bay|krun).*{folder}'"));
    }
}

mod cluster {
    use super::*;

    /// The chart in a namespace of its own. It is deleted with the test.
    struct Cluster {
        namespace: String,
        /// Has a port here lead to the server.
        forward: Option<Child>,
    }

    impl Cluster {
        /// With this kind of bays. None if there is no cluster to test with.
        fn install(bay_type: &str) -> Option<Self> {
            Self::install_with(bay_type, "backups.enabled=false")
        }

        fn install_with(bay_type: &str, setting: &str) -> Option<Self> {
            let Ok(values) = std::env::var("HANGAR_TEST_CLUSTER") else {
                eprintln!("Nothing is tested without HANGAR_TEST_CLUSTER");
                return None;
            };
            let namespace = format!("hangar-test-{bay_type}-{}", std::process::id());
            let cluster = Self { namespace, forward: None };
            let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart");
            cluster.kubectl(&["create", "namespace", &cluster.namespace]);
            let standard = if bay_type == "vm" { "restricted" } else { "privileged" };
            let label = format!("pod-security.kubernetes.io/enforce={standard}");
            cluster.kubectl(&["label", "namespace", &cluster.namespace, &label]);
            let mut command = Command::new("helm");
            command.args(["install", "test", "--namespace", &cluster.namespace, "--values", &values, "--wait"]);
            command
                .args(["--set", &format!("address=http://localhost,database.own.enabled=true,bays.types={{{bay_type}}},{setting}")])
                .arg(chart);
            let output = command.output().unwrap();
            assert!(output.status.success(), "{}", text(&output.stderr));
            Some(cluster)
        }

        fn kubectl(&self, arguments: &[&str]) -> String {
            let output = Command::new("kubectl").args(["--namespace", &self.namespace]).args(arguments).output().unwrap();
            assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
            text(&output.stdout)
        }

        fn address_of(&self, namespace: &str, service: &str) -> String {
            self.kubectl(&["--namespace", namespace, "get", "service", service, "--output", "jsonpath={.spec.clusterIP}"])
        }

        /// The address that leads to the server from now on.
        fn forward(&mut self) -> String {
            self.end_forward();
            let mut command = Command::new("kubectl");
            command.args(["--namespace", &self.namespace, "port-forward", "deployment/test", ":7070"]);
            let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
            let mut line = String::new();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            output.read_line(&mut line).unwrap();
            // It says each connection there.
            thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
            self.forward = Some(child);
            let port = line.split("127.0.0.1:").nth(1).unwrap().split_whitespace().next().unwrap();
            format!("http://127.0.0.1:{port}")
        }

        fn end_forward(&mut self) {
            if let Some(mut child) = self.forward.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        /// What there is of bays, of this kind.
        fn of_bays(&self, kind: &str) -> String {
            self.kubectl(&["get", kind, "--selector", "app.kubernetes.io/name=hangar-bay", "--output", "name"])
        }
    }

    impl Drop for Cluster {
        fn drop(&mut self) {
            self.end_forward();
            if thread::panicking() {
                let output = Command::new("kubectl").args(["--namespace", &self.namespace, "logs", "deployment/test"]).output();
                eprintln!("The server's log:\n{}", output.map(|output| text(&output.stdout)).unwrap_or_default());
            }
            let _ = Command::new("helm").args(["uninstall", "test", "--namespace", &self.namespace]).output();
            let _ = Command::new("kubectl").args(["delete", "namespace", &self.namespace, "--wait=false"]).output();
        }
    }

    #[test]
    #[ignore = "needs a Kubernetes cluster with /dev/kvm"]
    fn a_bay_is_a_pod_of_its_own() {
        let Some(mut cluster) = Cluster::install("vm") else { return };
        let admin = Person { home: tempfile::tempdir().unwrap(), address: cluster.forward() };
        admin.redeem(&code(&cluster.kubectl(&["logs", "deployment/test"])), PASSWORD);
        let run = |person: &Person, script: &str| person.succeed(&["bay", "run", "work", "--", "sh", "-c", script]);

        admin.succeed(&["bay", "create", "work", "--type", "vm", "--memory", "1G", "--cpus", "1", "--disk", "10G"]);
        run(&admin, "echo mine > file; sudo systemd-run --quiet --unit counting sleep 1000");
        assert_eq!(cluster.of_bays("pods").lines().count(), 1);

        // It reaches neither the cluster nor what people use of the server.
        for address in [cluster.address_of("default", "kubernetes") + ":443", cluster.address_of(&cluster.namespace, "test") + ":80"] {
            let said = run(&admin, &format!("curl --silent --max-time 3 {address} || echo unreachable"));
            assert_eq!(said, "unreachable\n", "{address}");
        }

        // The server may start again.
        cluster.kubectl(&["rollout", "restart", "deployment/test"]);
        cluster.kubectl(&["rollout", "status", "deployment/test"]);
        let admin = Person { home: tempfile::tempdir().unwrap(), address: cluster.forward() };
        assert!(admin.sign_in("admin", PASSWORD).status.success());
        assert_eq!(run(&admin, "systemctl is-active counting"), "active\n");

        // A bay that is stopped has no pod, and one again when it is used.
        admin.succeed(&["bay", "resize", "work", "--cpus", "2"]);
        admin.succeed(&["bay", "stop", "work"]);
        wait_until("the pod has ended", || cluster.of_bays("pods").is_empty());
        assert_eq!(admin.json(&["bay", "list", "--json"])[0]["status"], "stopped");
        assert_eq!(run(&admin, "cat file; nproc"), "mine\n2\n");
        // The volume has 10 GiB, of which it needs some itself.
        let free: u64 = run(&admin, "df --output=avail --block-size=1M . | tail -1").trim().parse().unwrap();
        assert!((7500..9000).contains(&free), "{free}");

        // It gets another system from the template, which is prepared once for all bays, and not by them.
        let output = admin.command(&["bay", "rebuild", "work", "--yes"]).output().unwrap();
        let said = text(&output.stderr);
        assert!(output.status.success() && said.contains("Copying the template") && !said.contains("Preparing"), "{said}");
        assert_eq!(run(&admin, "cat file"), "mine\n");

        // As when its node is emptied.
        cluster.kubectl(&["delete", "pod", "--selector", "app.kubernetes.io/name=hangar-bay"]);
        assert_eq!(run(&admin, "cat file"), "mine\n");

        // It doesn't start where nothing keeps it from the cluster, and does as soon as something does.
        let policy = cluster.kubectl(&["get", "networkpolicy", "test-bays", "--output", "json"]);
        admin.succeed(&["bay", "stop", "work"]);
        cluster.kubectl(&["delete", "networkpolicy", "test-bays"]);
        let said = admin.fail(&["bay", "start", "work"]);
        assert!(said.contains("Bays aren't kept from the cluster's network"), "{said}");
        let file = admin.home.path().join("policy.json");
        fs::write(&file, policy).unwrap();
        cluster.kubectl(&["create", "--filename", file.to_str().unwrap()]);
        assert_eq!(run(&admin, "cat file"), "mine\n");

        admin.succeed(&["bay", "remove", "work", "--yes"]);
        for kind in ["statefulsets", "pods", "persistentvolumeclaims", "secrets"] {
            wait_until("nothing is left of the bay", || cluster.of_bays(kind).is_empty());
        }
    }

    fn snapshots_are_backups(bay_type: &str) {
        let Some(mut cluster) = Cluster::install_with(bay_type, "backups.enabled=true") else { return };
        let admin = Person { home: tempfile::tempdir().unwrap(), address: cluster.forward() };
        admin.redeem(&code(&cluster.kubectl(&["logs", "deployment/test"])), PASSWORD);
        let run = |bay: &str, script: &str| admin.succeed(&["bay", "run", bay, "--", "sh", "-c", script]);
        admin.succeed(&["bay", "create", "work", "--type", bay_type, "--memory", "1G", "--cpus", "1", "--disk", "10G"]);
        run("work", "echo first > file; sudo systemd-run --quiet --unit counting sleep 1000");
        admin.succeed(&["backup", "create"]);
        assert_eq!(run("work", "echo second > file; systemctl is-active counting"), "active\n");

        let backups = || admin.json(&["backup", "list", "--json"]).as_array().unwrap().clone();
        let id = backups()[0]["id"].as_str().unwrap().to_owned();
        admin.succeed(&["backup", "restore", &id, "--as", "old"]);
        assert_eq!((run("old", "cat file"), run("work", "cat file")), ("first\n".into(), "second\n".into()));

        // A bay that is stopped needs no pod for it.
        admin.succeed(&["bay", "remove", "old", "--yes"]);
        admin.succeed(&["bay", "stop", "work"]);
        wait_until("the pods have ended", || cluster.of_bays("pods").is_empty());
        admin.succeed(&["backup", "create"]);
        assert!(cluster.of_bays("pods").is_empty());

        // They outlive their bay.
        admin.succeed(&["bay", "remove", "work", "--yes"]);
        wait_until("the volumes are gone", || cluster.of_bays("persistentvolumeclaims").is_empty());
        let last = backups()[1]["id"].as_str().unwrap().to_owned();
        admin.succeed(&["backup", "restore", &last]);
        assert_eq!(run("work", "cat file"), "second\n");
        for id in [id, last] {
            admin.succeed(&["backup", "remove", &id, "--yes"]);
        }
        wait_until("no snapshot is left", || cluster.of_bays("volumesnapshots").is_empty());
        admin.succeed(&["bay", "remove", "work", "--yes"]);
    }

    #[test]
    #[ignore = "needs a Kubernetes cluster with /dev/kvm, whose volumes can have snapshots"]
    fn a_snapshot_is_a_backup() {
        snapshots_are_backups("vm");
    }

    #[test]
    #[ignore = "needs a Kubernetes cluster with a runtime class for containers, whose volumes can have snapshots"]
    fn a_snapshot_is_a_backup_of_a_container() {
        snapshots_are_backups("container");
    }

    #[test]
    #[ignore = "needs a Kubernetes cluster with a runtime class for containers"]
    fn a_container_bay_is_a_pod_without_rights_outside() {
        let Some(mut cluster) = Cluster::install("container") else { return };
        let admin = Person { home: tempfile::tempdir().unwrap(), address: cluster.forward() };
        admin.redeem(&code(&cluster.kubectl(&["logs", "deployment/test"])), PASSWORD);
        let run = |script: &str| admin.succeed(&["bay", "run", "work", "--", "sh", "-c", script]);

        let said = admin.fail(&["bay", "create", "work", "--type", "vm"]);
        assert!(said.contains("Use --type container"), "{said}");
        admin.succeed(&["bay", "create", "work", "--type", "container", "--memory", "1G", "--cpus", "1"]);

        // It is a whole system, whose `root` is a user without rights on the node.
        assert_eq!(run("cat /proc/1/comm; systemctl is-system-running --wait"), "systemd\nrunning\n");
        assert_ne!(run("cat /proc/self/uid_map").split_whitespace().nth(1), Some("0"));
        assert!(run("cat /sys/fs/cgroup/cgroup.controllers").contains("memory"));
        for address in [cluster.address_of("default", "kubernetes") + ":443", cluster.address_of(&cluster.namespace, "test") + ":80"] {
            assert_eq!(run(&format!("curl --silent --max-time 3 {address} || echo unreachable")), "unreachable\n", "{address}");
        }

        // What takes too much memory is ended, and nothing else.
        run("echo mine > file; sudo systemd-run --quiet --unit counting sleep 1000");
        let greedy = "sh -c 'all=$(head -c 3G /dev/zero | tr \"\\0\" a)'";
        assert_eq!(run(&format!("{greedy} 2> /dev/null; echo $?; systemctl is-active counting")), "137\nactive\n");

        // Environments have their own Docker.
        admin.succeed(&["create", "one"]);
        assert_eq!(admin.succeed(&["run", "one", "--", "docker", "run", "--rm", "busybox:1.37", "echo", "works"]), "works\n");

        admin.succeed(&["bay", "resize", "work", "--memory", "2G"]);
        admin.succeed(&["bay", "stop", "work"]);
        wait_until("the pod has ended", || cluster.of_bays("pods").is_empty());
        assert_eq!(run("cat file"), "mine\n");
        assert_eq!(admin.succeed(&["run", "one", "--", "docker", "images", "--quiet"]).lines().count(), 1);

        let output = admin.command(&["bay", "rebuild", "work", "--yes"]).output().unwrap();
        let said = text(&output.stderr);
        assert!(output.status.success() && said.contains("Copying the template") && !said.contains("Preparing"), "{said}");
        assert_eq!(run("cat file"), "mine\n");

        admin.succeed(&["bay", "remove", "work", "--yes"]);
        for kind in ["statefulsets", "pods", "persistentvolumeclaims", "secrets"] {
            wait_until("nothing is left of the bay", || cluster.of_bays(kind).is_empty());
        }
    }
}
