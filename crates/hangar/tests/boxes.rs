//! Runs the `hangar` command with real boxes, in Docker. The agent has to be built first:
//!
//! ```sh
//! cargo build -p hangar-agent --target aarch64-unknown-linux-musl   # or x86_64
//! cargo test -p hangar -- --ignored
//! ```

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use nix::libc;
use nix::pty::{Winsize, openpty};
use tempfile::TempDir;

/// How long anything here may take, a box's start included.
const PATIENCE: Duration = Duration::from_secs(20);

/// A box that is removed at the end of the test.
struct TestBox {
    name: String,
    home: TempDir,
    program: PathBuf,
}

impl TestBox {
    fn create(template: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let made = Self { name, home: TempDir::new().unwrap(), program: env!("CARGO_BIN_EXE_hangar").into() };
        let output = made.hangar(&["create", &made.name, "--from", template]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        made
    }

    /// `hangar box` with these arguments.
    fn hangar(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.env("HANGAR_HOME", self.home.path()).arg("box").args(arguments).stdin(Stdio::null());
        command
    }

    fn run(&self, script: &str) -> Output {
        self.hangar(&["run", &self.name, "--", "bash", "-c", script]).output().unwrap()
    }

    /// What the script writes, which has to succeed.
    fn read(&self, script: &str) -> String {
        let output = self.run(script);
        assert!(output.status.success(), "{script}: {}{}", text(&output.stdout), text(&output.stderr));
        text(&output.stdout).trim_end().to_owned()
    }

    fn succeed(&self, arguments: &[&str]) -> String {
        let output = self.hangar(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
        text(&output.stdout)
    }

    fn status(&self) -> String {
        let boxes: serde_json::Value = serde_json::from_str(&self.succeed(&["list", "--json"])).unwrap();
        boxes[0]["status"].as_str().unwrap().to_owned()
    }

    fn shell(&self, terminal: &str) -> Window {
        Window::open(self.hangar(&["shell", &self.name, "--terminal", terminal]), 24, 80)
    }

    /// Has the tests go on with another build of Hangar, whose agent differs.
    fn update(&mut self) {
        let folder = self.home.path().join("update");
        fs::create_dir(&folder).unwrap();
        let program = folder.join("hangar");
        fs::copy(&self.program, &program).unwrap();
        for architecture in ["aarch64", "x86_64"] {
            let built = self.program.ancestors().nth(2).unwrap().join(format!("{architecture}-unknown-linux-musl/debug/hangar-agent"));
            if let Ok(mut agent) = fs::read(built) {
                // It is ignored there, but makes the file another.
                agent.push(0);
                fs::write(folder.join(format!("hangar-agent-{architecture}")), agent).unwrap();
            }
        }
        self.program = program;
    }
}

impl Drop for TestBox {
    fn drop(&mut self) {
        let _ = self.hangar(&["remove", &self.name, "--yes"]).output();
    }
}

/// A terminal window with the command in it.
struct Window {
    child: Child,
    keys: File,
    output: Receiver<Vec<u8>>,
    seen: String,
}

impl Window {
    fn open(mut command: Command, rows: u16, columns: u16) -> Self {
        let pty = openpty(&Winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 }, None).unwrap();
        command.env("TERM", "xterm-256color");
        command.stdin(pty.slave.try_clone().unwrap()).stdout(pty.slave.try_clone().unwrap()).stderr(pty.slave);
        // SAFETY: both may be called between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let keys = File::from(pty.master);
        let mut screen = keys.try_clone().unwrap();
        let (sender, output) = channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = screen.read(&mut buffer) {
                let _ = sender.send(buffer[..count].to_vec());
            }
        });
        Self { child, keys, output, seen: String::new() }
    }

    fn enter(&mut self, line: &str) {
        self.keys.write_all(format!("{line}\r").as_bytes()).unwrap();
    }

    /// Waits until the text is on the screen, and forgets what came up to it.
    fn expect(&mut self, wanted: &str) -> String {
        let start = Instant::now();
        loop {
            if let Some(at) = self.seen.find(wanted) {
                let rest = self.seen.split_off(at + wanted.len());
                return std::mem::replace(&mut self.seen, rest);
            }
            let left = PATIENCE.saturating_sub(start.elapsed());
            match self.output.recv_timeout(left) {
                Ok(bytes) => self.seen.push_str(&String::from_utf8_lossy(&bytes)),
                Err(_) => panic!("{wanted:?} didn't come: {:?}", self.seen),
            }
        }
    }

    fn resize(&self, rows: u16, columns: u16) {
        let size = Winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: the descriptor is open, and the structure is what the call reads.
        unsafe { libc::ioctl(self.keys.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    }

    /// Ends the command without a chance to say goodbye, as a lost connection does.
    fn lose(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn exit_code(mut self) -> Option<i32> {
        self.child.wait().unwrap().code()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < PATIENCE, "{what} didn't happen");
        thread::sleep(Duration::from_millis(100));
    }
}

fn volumes(name: &str) -> String {
    text(
        &Command::new("docker")
            .args(["volume", "ls", "--quiet", "--filter", &format!("label=dev.hangar.box={name}")])
            .output()
            .unwrap()
            .stdout,
    )
}

#[test]
#[ignore = "needs Docker"]
fn a_box_is_a_whole_system() {
    for template in ["ubuntu", "rocky"] {
        let made = TestBox::create(template);
        assert_eq!(made.read("systemctl is-system-running"), "running", "{template}");
        assert_eq!(made.read("systemctl --user is-system-running"), "running", "{template}");
        assert_eq!(made.read("hostname"), made.name);
        assert_eq!(made.read("sudo id -un"), "root");
        assert_eq!(made.read("getent hosts localhost | wc -l"), "1");
        let user = made.read("id -un");
        assert_eq!(made.read("pwd"), format!("/home/{user}"));
        assert_eq!(made.read("stat -c %U ~"), user);
    }
}

#[test]
#[ignore = "needs Docker"]
fn files_stay_when_a_box_stops_and_go_when_it_is_removed() {
    let made = TestBox::create("ubuntu");
    made.read("echo mine > ~/file; sudo sh -c 'echo tool > /usr/local/bin/tool'; sudo sh -c 'echo set > /etc/setting'");
    let id = made.read("cat /etc/machine-id");
    assert_eq!(made.status(), "running");
    made.succeed(&["stop", &made.name]);
    assert_eq!(made.status(), "stopped");
    // Any command starts it.
    assert_eq!(made.read("cat ~/file /usr/local/bin/tool /etc/setting"), "mine\ntool\nset");
    assert_eq!(made.read("cat /etc/machine-id"), id);
    assert_eq!(made.status(), "running");

    let refused = made.hangar(&["remove", &made.name]).output().unwrap();
    assert!(!refused.status.success());
    assert_eq!(volumes(&made.name).lines().count(), 2);
    made.succeed(&["remove", &made.name, "--yes"]);
    assert_eq!(volumes(&made.name), "");
    assert_eq!(made.succeed(&["list", "--json"]).trim(), "[]");
}

#[test]
#[ignore = "needs Docker"]
fn programs_run_as_if_they_were_here() {
    let made = TestBox::create("ubuntu");
    let output = made.run("echo out; echo error >&2; exit 3");
    assert_eq!((text(&output.stdout).as_str(), text(&output.stderr).as_str(), output.status.code()), ("out\n", "error\n", Some(3)));
    assert_eq!(made.run("kill -9 $$").status.code(), Some(137));
    let arguments = made.hangar(&["run", &made.name, "--", "printf", "%s|", "two words", "$HOME", "$$", "%h", "'", ""]).output().unwrap();
    assert_eq!(text(&arguments.stdout), "two words|$HOME|$$|%h|'||");
    let missing = made.hangar(&["run", &made.name, "--", "no-such-program"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(127));
    let folder = made.hangar(&["run", &made.name, "--dir", "/usr/lib", "--", "pwd"]).output().unwrap();
    assert_eq!(text(&folder.stdout), "/usr/lib\n");

    // What startup files print stays out of the program's output, and what they set applies.
    made.read("echo 'echo noise; export FROM_PROFILE=yes; cat' >> ~/.profile");
    let mut child = made
        .hangar(&["run", &made.name, "--", "bash", "-c", "echo $FROM_PROFILE; cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // More than any buffer on the way holds.
    let sent: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
    let mut stdin = child.stdin.take().unwrap();
    let input = sent.clone();
    let writer = thread::spawn(move || stdin.write_all(&input).unwrap());
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.stdout.starts_with(b"yes\n"));
    assert!(output.stdout[4..] == sent, "the bytes differ");
}

#[test]
#[ignore = "needs Docker"]
fn a_program_ends_with_its_command() {
    let made = TestBox::create("ubuntu");
    let is_running = |program: &str| made.run(&format!("pgrep -f '^{program}$'")).status.success();

    let mut interrupted = made.hangar(&["run", &made.name, "--", "sleep", "1001"]).stdin(Stdio::piped()).spawn().unwrap();
    // It never reads this.
    let mut stdin = interrupted.stdin.take().unwrap();
    thread::spawn(move || stdin.write_all(&vec![0; 30_000_000]));
    wait_until("the program's start", || is_running("sleep 1001"));
    // SAFETY: the process is this test's own.
    unsafe { libc::kill(interrupted.id() as i32, libc::SIGINT) };
    assert_eq!(interrupted.wait().unwrap().code(), Some(130));

    let mut killed = made.hangar(&["run", &made.name, "--", "bash", "-c", "sleep 1002 & sleep 1003"]).spawn().unwrap();
    wait_until("the program's start", || is_running("sleep 1003"));
    killed.kill().unwrap();
    killed.wait().unwrap();
    wait_until("the end of both", || !is_running("sleep 1002") && !is_running("sleep 1003"));

    // What it leaves in the background doesn't hold it up.
    let start = Instant::now();
    assert_eq!(made.read("sleep 1004 & echo done"), "done");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
#[ignore = "needs Docker"]
fn a_terminal_outlives_its_connections() {
    let made = TestBox::create("ubuntu");
    let mut first = made.shell("work");
    first.expect("$ ");
    first.enter("export KEPT=yes; stty size; seq 100; echo end-$((40+2))");
    first.expect("24 80");
    first.expect("end-42");
    first.lose();

    let mut second = made.shell("work");
    let screen = second.expect("end-42");
    assert!(["\n1\r", "\n50\r", "\n100\r"].iter().all(|line| strip(&screen).contains(line)), "{screen:?}");
    second.enter("echo kept-$KEPT");
    second.expect("kept-yes");
    second.resize(30, 90);
    second.enter("sleep 0.5; stty size");
    second.expect("30 90");

    let mut third = made.shell("work");
    third.expect("kept-yes");
    let list = made.succeed(&["terminals", &made.name, "--json"]);
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!((list[0]["name"].as_str(), list[0]["clients"].as_u64()), (Some("work"), Some(2)));
    second.enter("echo both-$((1+1))");
    second.expect("both-2");
    third.expect("both-2");
    third.enter("exit 5");
    assert_eq!((second.exit_code(), third.exit_code()), (Some(5), Some(5)));
    assert_eq!(made.succeed(&["terminals", &made.name, "--json"]).trim(), "[]");

    let mut closed = made.shell("other");
    closed.expect("$ ");
    made.succeed(&["close", &made.name, "other"]);
    closed.exit_code();
    assert!(!made.hangar(&["close", &made.name, "other"]).output().unwrap().status.success());
}

/// Without what only colours the text.
fn strip(screen: &str) -> String {
    screen.replace("\x1b[m", "")
}

#[test]
#[ignore = "needs Docker"]
fn an_update_ends_nothing() {
    let mut made = TestBox::create("ubuntu");
    let mut before = made.shell("work");
    before.expect("$ ");
    before.enter("export KEPT=yes; echo ready-$((1+1))");
    before.expect("ready-2");

    made.update();
    assert_eq!(made.read("ls /run/hangar | grep -c agent-"), "2");
    let mut after = made.shell("work");
    after.expect("ready-2");
    after.enter("echo kept-$KEPT");
    before.expect("kept-yes");
    after.expect("kept-yes");
    after.lose();
    before.lose();

    made.read("echo mine > ~/file");
    made.succeed(&["stop", &made.name]);
    assert_eq!(made.read("cat ~/file; ls /run/hangar | grep -c agent-"), "mine\n1");
}

#[test]
#[ignore = "needs Docker"]
fn an_image_that_cannot_start_is_refused() {
    let home = TempDir::new().unwrap();
    let hangar = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hangar")).env("HANGAR_HOME", home.path()).arg("box").args(arguments).output().unwrap()
    };
    let name = format!("test-{}-refused", std::process::id());
    let output = hangar(&["create", &name, "--from", "ubuntu:26.04"]);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("it has no /sbin/init"), "{}", text(&output.stderr));
    assert_eq!(text(&hangar(&["list", "--json"]).stdout).trim(), "[]");
    assert_eq!(volumes(&name), "");
}

#[test]
fn mistakes_are_explained() {
    let home = TempDir::new().unwrap();
    let error = |arguments: &[&str], path: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hangar"));
        let output = command.env("HANGAR_HOME", home.path()).env("PATH", path).arg("box").args(arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(125), "{arguments:?}");
        text(&output.stderr)
    };
    assert!(error(&["run", "--", "true"], home.path()).contains("hangar box create"));
    assert!(error(&["start", "none"], home.path()).contains("no box named none"));
    assert!(error(&["start", "../none"], home.path()).contains("A box's name"));
    assert!(error(&["create", "Capital"], home.path()).contains("A box's name"));
    assert!(error(&["create", "work"], home.path()).contains("Docker isn't installed"));
}
