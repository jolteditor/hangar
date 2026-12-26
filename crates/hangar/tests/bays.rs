//! Runs the `hangar` command with real bays of both types. Hangar's other parts have to be built first:
//!
//! ```sh
//! cargo build -p hangar-agent --target aarch64-unknown-linux-musl   # or x86_64
//! cargo build -p hangar-krun && kernel/build.sh
//! cargo test -p hangar -- --ignored    # or only `container::` or `vm::`
//! ```

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::libc;
use nix::pty::{Winsize, openpty};
use tempfile::TempDir;

/// In Cargo's target folder.
const KERNEL: &str = if cfg!(target_arch = "aarch64") { "kernel/aarch64/kernel" } else { "kernel/x86_64/kernel" };

/// How long anything here may take, a bay's start included.
const PATIENCE: Duration = Duration::from_secs(20);

/// Makes a test for each type of bay.
macro_rules! for_both_types {
    ($($test:ident)*) => {
        mod container {
            $(#[test] #[ignore = "needs Docker"] fn $test() { super::$test("container"); })*
        }
        mod vm {
            $(#[test] #[ignore = "needs a kernel, and to be allowed virtual machines"] fn $test() { super::$test("vm"); })*
        }
    };
}

for_both_types! {
    a_bay_is_a_whole_system
    files_stay_when_a_bay_stops_and_go_when_it_is_removed
    programs_run_as_if_they_were_here
    a_program_ends_with_its_command
    files_are_copied_in_and_out
    a_terminal_outlives_its_connections
    an_update_ends_nothing
    an_image_that_cannot_start_is_refused
    environments_keep_apart
    environments_have_limits_terminals_and_reachable_ports
    environments_have_dockers_that_store_images_once
    what_docker_can_do_without_is_deleted
    programs_that_no_vm_runs_on_are_deleted
    changes_are_told_as_they_happen
    people_can_use_the_same_names
    a_vm_can_have_another_size
    a_vm_can_have_a_limit_for_its_files
    a_rebuilt_bay_has_a_new_system_and_its_data
    a_bay_keeps_its_system_if_there_is_no_new_one
    stats_tell_what_is_used
    folders_are_shared
    a_vm_goes_back_to_its_snapshots
    a_vm_can_be_copied
    a_vm_that_is_suspended_goes_on
    a_suspended_vm_can_be_given_up
}

/// A bay that is removed at the end of the test.
struct TestBay {
    bay_type: &'static str,
    name: String,
    home: TempDir,
    program: PathBuf,
}

impl TestBay {
    fn create(bay_type: &'static str, template: &str) -> Self {
        Self::create_named(bay_type, template, new_name())
    }

    fn create_named(bay_type: &'static str, template: &str, name: String) -> Self {
        let made = Self { bay_type, name, home: home(), program: env!("CARGO_BIN_EXE_hangar").into() };
        let mut arguments = vec!["create", &made.name, "--type", bay_type, "--from", template];
        if bay_type == "vm" {
            // Many run at once.
            arguments.extend(["--memory", "2G", "--cpus", "4"]);
        }
        let output = made.hangar(&arguments).output().unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        made
    }

    /// Whether anything is left of its files.
    fn has_files(&self) -> bool {
        has_files(self.bay_type, &self.home, &self.name)
    }

    /// How many systems it has, of which it uses one.
    fn systems(&self) -> usize {
        if self.bay_type == "vm" {
            let files = fs::read_dir(self.home.path().join("machines").join(&self.name)).unwrap();
            return files.filter(|file| file.as_ref().unwrap().file_name().to_string_lossy().starts_with("system-")).count();
        }
        let filter = format!("name=hangar-bay-{}-", self.name);
        let volumes = Command::new("docker").args(["volume", "ls", "--quiet", "--filter", &filter]).output().unwrap();
        text(&volumes.stdout).lines().filter(|name| !name.ends_with("-data")).count()
    }

    /// `hangar bay` with these arguments.
    fn hangar(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.env("HANGAR_HOME", self.home.path()).arg("bay").args(arguments).stdin(Stdio::null());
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

    /// `hangar` itself, for environments.
    fn environments(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command.env("HANGAR_HOME", self.home.path()).args(arguments).stdin(Stdio::null());
        command
    }

    fn change(&self, arguments: &[&str]) {
        let output = self.environments(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
    }

    fn run_in(&self, environment: &str, script: &str) -> Output {
        self.environments(&["run", environment, "--", "bash", "-c", script]).output().unwrap()
    }

    /// What the script writes, which has to succeed.
    fn read_in(&self, environment: &str, script: &str) -> String {
        let output = self.run_in(environment, script);
        assert!(output.status.success(), "{environment}: {script}: {}{}", text(&output.stdout), text(&output.stderr));
        text(&output.stdout).trim_end().to_owned()
    }

    /// The environments as `NAME STATUS`.
    fn list(&self) -> Vec<String> {
        let output = self.environments(&["list", "--json"]).output().unwrap();
        names_and_statuses(&text(&output.stdout))
    }

    fn status(&self) -> String {
        let bays: serde_json::Value = serde_json::from_str(&self.succeed(&["list", "--json"])).unwrap();
        bays[0]["status"].as_str().unwrap().to_owned()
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
        // What only VMs need.
        for (built, name) in
            [("debug/hangar-krun", "hangar-krun".to_owned()), (KERNEL, format!("hangar-kernel-{}", std::env::consts::ARCH))]
        {
            symlink(self.program.ancestors().nth(2).unwrap().join(built), folder.join(name)).unwrap();
        }
        self.program = program;
    }
}

/// A new place for bays, which shares what takes long to make with all others.
fn home() -> TempDir {
    // Longer than the paths of sockets may be. The usual folder for such files is often in memory, which VMs' disks would fill.
    let home = tempfile::Builder::new().prefix(&"long-".repeat(20)).tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    for name in ["templates", "programs"] {
        let shared = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(&shared).unwrap();
        symlink(shared, home.path().join(name)).unwrap();
    }
    home
}

fn new_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!("test-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed))
}

fn has_files(bay_type: &str, home: &TempDir, name: &str) -> bool {
    if bay_type == "vm" {
        return home.path().join("machines").join(name).exists();
    }
    let filter = format!("name=hangar-bay-{name}-");
    let volumes = Command::new("docker").args(["volume", "ls", "--quiet", "--filter", &filter]).output().unwrap();
    !volumes.stdout.is_empty()
}

impl Drop for TestBay {
    fn drop(&mut self) {
        let _ = self.hangar(&["remove", &self.name, "--yes"]).output();
    }
}

/// Another bay in the same home, which is removed too.
struct OtherBay<'a>(&'a TestBay, &'a str);

impl Drop for OtherBay<'_> {
    fn drop(&mut self) {
        let _ = self.0.hangar(&["remove", self.1, "--yes"]).output();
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

/// A command that goes on telling of changes.
struct Watch {
    child: Child,
    lines: Receiver<String>,
}

impl Watch {
    fn start(mut command: Command) -> Self {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = channel();
        thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
        Self { child, lines }
    }

    fn next(&self) -> String {
        self.lines.recv_timeout(PATIENCE).expect("nothing more is told")
    }

    /// Waits until it tells of these, as `NAME STATUS`.
    fn expect(&self, wanted: &[&str]) {
        let start = Instant::now();
        let mut told = vec![];
        while start.elapsed() < PATIENCE {
            if let Ok(line) = self.lines.recv_timeout(Duration::from_millis(100)) {
                told.push(names_and_statuses(&line));
                if told.last().unwrap() == wanted {
                    return;
                }
            }
        }
        panic!("{wanted:?} wasn't told, but {told:?}");
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The bays or environments in a list for programs, as `NAME STATUS`.
fn names_and_statuses(list: &str) -> Vec<String> {
    let list: serde_json::Value = serde_json::from_str(list).unwrap();
    let name = |listed: &serde_json::Value| format!("{} {}", listed["name"].as_str().unwrap(), listed["status"].as_str().unwrap());
    list.as_array().unwrap().iter().map(name).collect()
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

fn a_bay_is_a_whole_system(bay_type: &'static str) {
    for template in ["ubuntu", "rocky"] {
        let made = TestBay::create(bay_type, template);
        assert_eq!(
            made.read("systemctl is-system-running || (systemctl --failed; sudo journalctl -b -p warning)"),
            "running",
            "{template}"
        );
        assert_eq!(made.read("systemctl --user is-system-running"), "running", "{template}");
        assert_eq!(made.read("hostname"), made.name);
        assert_eq!(made.read("sudo id -un"), "root");
        assert_eq!(made.read("getent hosts localhost | wc -l"), "1");
        let user = made.read("id -un");
        assert_eq!(made.read("pwd"), format!("/home/{user}"));
        assert_eq!(made.read("stat -c %U ~"), user);
        if bay_type == "vm" {
            // The router of its network could open ports on this computer, but not for a bay.
            let ask = "exec 3<> /dev/tcp/192.168.127.1/80; printf 'GET /services/forwarder/all HTTP/1.0\\r\\n\\r\\n' >&3; head -1 <&3";
            assert!(made.read(ask).contains("401"), "{template}");
        }
    }
}

fn files_stay_when_a_bay_stops_and_go_when_it_is_removed(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.read("echo mine > ~/file; sudo sh -c 'echo tool > /usr/local/bin/tool'; sudo sh -c 'echo set > /etc/setting'");
    let id = made.read("cat /etc/machine-id");
    assert_eq!(made.status(), "running");
    made.succeed(&["stop", &made.name]);
    assert_eq!(made.status(), "stopped");
    // Any command starts it.
    assert_eq!(made.read("cat ~/file /usr/local/bin/tool /etc/setting"), "mine\ntool\nset");
    assert_eq!(made.read("cat /etc/machine-id"), id);
    assert_eq!(made.status(), "running");

    // Nor does it take long to restart when a program doesn't want to end.
    made.read("(trap '' TERM; while :; do sleep 1; done) > /dev/null 2>&1 &");
    made.run("sudo reboot");
    wait_until("the bay's end", || made.status() == "stopped");
    assert_eq!(made.read("cat ~/file; pgrep -c sleep || true"), "mine\n0");

    let refused = made.hangar(&["remove", &made.name]).output().unwrap();
    assert!(!refused.status.success());
    assert!(made.has_files());
    made.succeed(&["remove", &made.name, "--yes"]);
    assert!(!made.has_files());
    assert_eq!(made.succeed(&["list", "--json"]).trim(), "[]");
}

fn programs_run_as_if_they_were_here(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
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

fn files_are_copied_in_and_out(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.change(&["create", "api", "--dir", "~/api"]);
    made.change(&["create", "web"]);
    let here = tempfile::tempdir().unwrap();
    let copy = |arguments: &[&str]| made.environments(&[&["cp"], arguments].concat()).current_dir(here.path()).output().unwrap();
    let succeed = |arguments: &[&str]| {
        let output = copy(arguments);
        assert!(output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(), "{arguments:?}: {}", text(&output.stderr));
    };
    let fail = |arguments: &[&str]| {
        let output = copy(arguments);
        assert_eq!(output.status.code(), Some(125), "{arguments:?}");
        text(&output.stderr)
    };
    // More than any buffer on the way holds, and more names than an argument of a program may have.
    let bytes: Vec<u8> = (0..20_000_000u32).map(|number| (number % 251) as u8).collect();
    fs::create_dir_all(here.path().join("src/deep")).unwrap();
    fs::write(here.path().join("src/deep/big"), &bytes).unwrap();
    symlink("deep/big", here.path().join("src/link")).unwrap();
    fs::write(here.path().join("a note"), "note").unwrap();
    let many: Vec<_> = (0..5000).map(|number| format!("many/a-file-with-a-long-name-{number}")).collect();
    fs::create_dir(here.path().join("many")).unwrap();
    many.iter().for_each(|path| fs::write(here.path().join(path), path).unwrap());

    // In, where a path starts in the environment's folder, and the person's home here is the one there.
    succeed(&["a note", "api:"]);
    succeed(&["a note", "api:~/home note"]);
    succeed(&["a note", &format!("api:{}/other", std::env::var("HOME").unwrap())]);
    assert_eq!(made.read("cat ~/api/'a note' ~/'home note' ~/other; test -O ~/other && test -O ~/api/'a note'"), "notenotenote");
    succeed(&["-r", "src", "a note", "api:/tmp"]);
    assert_eq!(
        made.read_in("api", "readlink /tmp/src/link; stat -c %s /tmp/src/link/ 2>&1 /tmp/src/deep/big | tail -1"),
        "deep/big\n20000000"
    );
    made.read_in("api", "mkdir many");
    let mut arguments: Vec<_> = many.iter().map(String::as_str).collect();
    arguments.push("api:many");
    succeed(&arguments);
    assert_eq!(made.read_in("api", "ls many | wc -l; cat many/*-4999"), "5000\nmany/a-file-with-a-long-name-4999");

    // Out, with what may be run, and from one environment's `/tmp` to that of another.
    made.read_in("api", "chmod 700 /tmp/src/deep; printf '#!/bin/sh' > script; chmod 755 script");
    succeed(&["-r", "api:/tmp/src", "api:script", "."]);
    assert_eq!(fs::metadata(here.path().join("script")).unwrap().mode() & 0o777, 0o755);
    succeed(&["-r", "api:/tmp/src", "web:/tmp/moved"]);
    succeed(&["-r", "web:/tmp/moved/", "back"]);
    assert!(fs::read(here.path().join("back/link")).unwrap() == bytes, "the bytes differ");
    succeed(&["-r", "api:", "."]);
    assert_eq!(fs::read_dir(here.path().join("api/many")).unwrap().count(), 5000);
    fs::create_dir(here.path().join("all")).unwrap();
    succeed(&["-r", "api:.", "all"]);
    assert!(here.path().join("all/script").is_file());

    // A stopped environment is started.
    made.change(&["stop", "web"]);
    let output = copy(&["a note", "web:"]);
    assert!(output.status.success(), "{}", text(&output.stderr));

    // What goes wrong is told once, whichever side finds it.
    assert_eq!(fail(&["none", "api:"]), "hangar: There is no none\n");
    assert_eq!(fail(&["src", "api:"]), "hangar: src is a folder. Add -r to copy it with all that is in it\n");
    assert_eq!(fail(&["api:/none", "."]), "hangar: There is no /none\n");
    assert_eq!(fail(&["api:/tmp", "."]), "hangar: /tmp is a folder. Add -r to copy it with all that is in it\n");
    assert_eq!(fail(&["a note", "api:/none/note"]), "hangar: There is no folder /none\n");
    assert_eq!(fail(&["api:script", "none/script"]), "hangar: There is no folder none\n");
    assert!(fail(&["-r", "src", "api:/etc"]).starts_with("hangar: Couldn't make the folder /etc/src: Permission denied"));
    assert_eq!(fail(&["a note", "none:"]), "hangar: There is no environment named none\n");
    assert_eq!(fail(&["a note", "other"]), "hangar: Say which environment to copy to or from, as in NAME:PATH\n");
    assert_eq!(fail(&["a note", "api:script", "web:"]), "hangar: Copy from one environment at a time, or from this computer\n");
    made.read_in("api", "mkdir part; echo secret > part/secret; sudo chown root part/secret; sudo chmod 600 part/secret; touch part/open");
    assert!(fail(&["-r", "api:part", "."]).starts_with("hangar: Couldn't read "));
    assert_eq!(fs::read_dir(here.path().join("part")).unwrap().count(), 1);

    // Nothing half copied is left, on either side, and what was there stays.
    made.read_in("api", "mkdir slow; echo old > slow/huge; truncate -s 100G huge");
    File::create(here.path().join("huge")).unwrap().set_len(100 << 30).unwrap();
    fs::create_dir(here.path().join("slow")).unwrap();
    let slow = here.path().join("slow");
    for (from, to) in [("huge", "api:slow"), ("api:huge", "slow")] {
        let mut copying = made.environments(&["cp", from, to]).current_dir(here.path()).spawn().unwrap();
        let has_begun =
            || if to == "slow" { slow.read_dir().unwrap().count() > 0 } else { made.read_in("api", "ls -A slow | wc -l") == "2" };
        wait_until("the copying's start", has_begun);
        // SAFETY: the process is this test's own.
        unsafe { libc::kill(copying.id() as i32, libc::SIGINT) };
        assert_eq!(copying.wait().unwrap().code(), Some(130));
    }
    wait_until("the end of what was half copied", || made.read_in("api", "ls -A slow; cat slow/huge") == "huge\nold");
    assert_eq!(slow.read_dir().unwrap().count(), 0);
}

fn a_program_ends_with_its_command(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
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

fn a_terminal_outlives_its_connections(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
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

fn an_update_ends_nothing(bay_type: &'static str) {
    let mut made = TestBay::create(bay_type, "ubuntu");
    let mut before = made.shell("work");
    before.expect("$ ");
    before.enter("export KEPT=yes; echo ready-$((1+1))");
    before.expect("ready-2");
    made.change(&["create", "old"]);
    made.read_in("old", "echo kept > /tmp/file");

    made.update();
    assert_eq!(made.read("ls /run/hangar | grep -c agent-"), "2");
    let mut after = made.shell("work");
    after.expect("ready-2");
    after.enter("echo kept-$KEPT");
    before.expect("kept-yes");
    after.expect("kept-yes");
    after.lose();
    before.lose();
    assert_eq!(made.read_in("old", "cat /tmp/file; docker ps -q | wc -l"), "kept\n0");
    made.change(&["create", "new"]);
    assert_eq!(made.read_in("new", "docker ps -q | wc -l"), "0");
    made.change(&["remove", "old", "--yes"]);

    made.read("echo mine > ~/file");
    made.succeed(&["stop", &made.name]);
    assert_eq!(made.read("cat ~/file; ls /run/hangar | grep -c agent-"), "mine\n1");
}

fn an_image_that_cannot_start_is_refused(bay_type: &'static str) {
    let home = home();
    let hangar = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_hangar")).env("HANGAR_HOME", home.path()).arg("bay").args(arguments).output().unwrap()
    };
    let name = format!("test-{}-refused", std::process::id());
    let output = hangar(&["create", &name, "--type", bay_type, "--from", "ubuntu:26.04"]);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("it has no "), "{}", text(&output.stderr));
    assert_eq!(text(&hangar(&["list", "--json"]).stdout).trim(), "[]");
    assert!(!has_files(bay_type, &home, &name));
}

fn environments_keep_apart(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.change(&["create", "one", "--dir", "src/one"]);
    made.change(&["create", "number-two"]);
    assert_eq!(made.list(), ["number-two running", "one running"]);

    // Files are shared, but for `/tmp`.
    let home = made.read("echo ~");
    assert_eq!(made.read_in("one", "pwd; hostname; echo $HANGAR_ENVIRONMENT; umask"), format!("{home}/src/one\none\none\n0022"));
    assert_eq!(made.read_in("number-two", "pwd; sudo id -un"), format!("{home}\nroot"));
    made.read_in("one", "echo shared > ~/file; echo own > /tmp/file");
    assert_eq!(made.read_in("number-two", "cat ~/file; ls /tmp"), "shared");

    // Both use the same port, and neither sees the other's processes.
    let serve = r#"exec perl -MIO::Socket::INET -e '
        $server = IO::Socket::INET->new(Listen => 5, LocalPort => 3000) or die;
        while ($client = $server->accept) {
            <$client>;
            print $client "HTTP/1.0 200 OK\r\n\r\n$ENV{HANGAR_ENVIRONMENT}"; close $client;
        }'"#;
    let mut servers = ["one", "number-two"].map(|name| {
        let command = &["run", name, "--", "bash", "-c", serve];
        made.environments(command).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    });
    for name in ["one", "number-two"] {
        wait_until("the server's start", || text(&made.run_in(name, "curl -sm 5 localhost:3000").stdout).trim() == name);
    }
    assert!(!made.run("curl -sm 5 localhost:3000").status.success());
    assert_eq!(made.read_in("one", "pgrep -c perl"), "1");
    assert_eq!(made.read_in("one", "curl -sI http://deb.debian.org | head -1 | tr -d '\\r'"), "HTTP/1.1 200 OK");

    // Freezing one does nothing to the other.
    made.change(&["freeze", "one"]);
    assert_eq!(made.list(), ["number-two running", "one frozen"]);
    assert_eq!(made.read_in("number-two", "curl -sm 5 localhost:3000"), "number-two");
    made.change(&["thaw", "one"]);
    assert_eq!(made.read_in("one", "curl -sm 5 localhost:3000"), "one");
    made.change(&["freeze", "one"]);
    // Whoever uses it wants it to run.
    assert_eq!(made.read_in("one", "curl -sm 5 localhost:3000"), "one");

    made.change(&["stop", "one"]);
    assert_eq!(made.list(), ["number-two running", "one stopped"]);
    assert_ne!(servers[0].wait().unwrap().code(), Some(0));
    assert_eq!(made.read_in("number-two", "curl -sm 5 localhost:3000"), "number-two");
    assert_eq!(made.read_in("one", "ls /tmp; pgrep -c perl || true"), "0");

    // What is frozen doesn't hold up the bay.
    made.change(&["freeze", "one"]);
    let start = Instant::now();
    made.succeed(&["stop", &made.name]);
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(made.list(), ["number-two stopped", "one stopped"]);
    servers[1].wait().unwrap();
    assert_eq!(made.read_in("one", "cat ~/file"), "shared");
    made.change(&["remove", "one", "--yes"]);
    assert_eq!(made.list(), ["number-two stopped"]);
    assert_eq!(made.read("ls -d ~/src/one; grep -c one /etc/hosts || true"), format!("{home}/src/one\n0"));
}

fn environments_have_limits_terminals_and_reachable_ports(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "rocky");
    made.change(&["create", "api"]);
    let hog = "head -c 200M /dev/zero | tail | wc -c";
    // Only what takes too much ends, each time.
    let hogs = "for i in 1 2 3 4 5 6 7 8; do tail /dev/zero; echo $?; done; sleep 1; echo rest";
    let ended = format!("{}rest", "137\n".repeat(8));
    assert_eq!(made.read_in("api", hog), "209715200");
    made.change(&["limit", "api", "--memory", "100M"]);
    assert_eq!(made.read_in("api", hogs), ended);
    made.change(&["stop", "api"]);
    assert_eq!(made.read_in("api", hogs), ended);
    made.read("sudo systemctl set-property --runtime hangar-bay.slice MemoryMax=100M MemorySwapMax=0");
    assert_eq!(made.read(hogs), ended);
    made.read("sudo systemctl set-property --runtime hangar-bay.slice MemoryMax=infinity MemorySwapMax=infinity");
    made.change(&["limit", "api", "--memory", "none", "--cpus", "0.5"]);
    assert_eq!(made.read_in("api", hog), "209715200");

    let shell = || Window::open(made.environments(&["shell", "api", "--terminal", "work"]), 24, 80);
    let mut first = shell();
    first.expect("$ ");
    first.enter("echo $HANGAR_ENVIRONMENT-$((1+1)); export KEPT=yes");
    first.expect("api-2");
    first.lose();
    let mut second = shell();
    second.enter("echo kept-$KEPT");
    second.expect("kept-yes");
    let terminals = made.environments(&["terminals", "api", "--json"]).output().unwrap();
    assert!(text(&terminals.stdout).contains("\"work\""), "{}", text(&terminals.stdout));
    assert_eq!(made.succeed(&["terminals", &made.name, "--json"]).trim(), "[]");
    // It ends with the environment, and another can have its name.
    made.change(&["stop", "api"]);
    second.exit_code();
    let mut third = shell();
    third.expect("$ ");
    made.change(&["close", "api", "work"]);
    third.exit_code();

    // Answers with what it gets, and an end with an end.
    let echo = "import socketserver as s, shutil
class Echo(s.StreamRequestHandler):
    def handle(self): shutil.copyfileobj(self.rfile, self.wfile)
s.ThreadingTCPServer.request_queue_size = 128
s.ThreadingTCPServer(('127.0.0.1', 4000), Echo).serve_forever()";
    made.read("command -v python3 || sudo dnf install -y -q python3");
    let mut server = made.environments(&["run", "api", "--", "python3", "-c", echo]).spawn().unwrap();
    wait_until("the server's start", || made.run_in("api", "echo > /dev/tcp/127.0.0.1/4000").status.success());
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let ports = [format!("{port}:4000"), format!("{}:4001", port ^ 1)];
    let mut forward = made.environments(&["forward", "api", &ports[0], &ports[1]]).stderr(Stdio::piped()).spawn().unwrap();
    let mut said = BufReader::new(forward.stderr.take().unwrap()).lines().map(Result::unwrap);
    assert_eq!(said.next().unwrap(), format!("localhost:{port} leads to port 4000 of api"));
    said.next();
    // One that reads nothing doesn't hold up the others.
    let connect = |port| TcpStream::connect(("127.0.0.1", port)).unwrap();
    let stuck = connect(port);
    let mut to_stuck = stuck.try_clone().unwrap();
    thread::spawn(move || to_stuck.write_all(&vec![1; 100_000_000]));
    let sent: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
    let echoed: Vec<_> = (0..20)
        .map(|_| {
            let (mut to, sent) = (connect(port), sent.clone());
            thread::spawn(move || {
                let mut from = to.try_clone().unwrap();
                let expected = sent.clone();
                let writer = thread::spawn(move || {
                    let written = to.write_all(&sent);
                    // Also if that failed, as this would otherwise wait for the rest.
                    to.shutdown(Shutdown::Write).unwrap();
                    written.unwrap();
                });
                let mut got = vec![];
                from.read_to_end(&mut got).unwrap();
                writer.join().unwrap();
                assert!(got == expected, "{} bytes came back", got.len());
            })
        })
        .collect();
    echoed.into_iter().for_each(|thread| thread.join().unwrap());
    let mut nothing = vec![];
    assert_eq!(connect(port ^ 1).read_to_end(&mut nothing).unwrap_or(0), 0);
    assert!(said.next().unwrap().contains("Nothing answers at port 4001 of the environment api"));
    forward.kill().unwrap();
    forward.wait().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
}

fn environments_have_dockers_that_store_images_once(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    for name in ["one", "two"] {
        made.change(&["create", name]);
    }
    let stored = || made.read("sudo du -sk /var/lib/hangar/images | cut -f1").parse::<u32>().unwrap();
    let image = "busybox:1.37";
    made.read_in("one", &format!("docker pull -q {image}"));
    let once = stored();
    assert!(once > 1000);
    made.read_in("two", &format!("docker pull -q {image}"));
    assert!(stored() <= once + 200, "{} KB rather than {once}", stored());
    // What is built is in the build cache and in the image, but only once on the disk.
    let steps = "RUN echo made > /made && rm /bin/yes\\nRUN head -c 20000000 /dev/zero > /large";
    made.read_in("two", &format!("mkdir -p build; printf \"FROM {image}\\n{steps}\" > build/Dockerfile"));
    made.read_in("two", "docker build -q -t made build");
    assert!((once + 19_000..once + 25_000).contains(&stored()), "{} KB rather than {once}", stored());
    assert_eq!(made.read_in("two", "docker run --rm made sh -c 'wc -c < /large; ls /bin/yes 2> /dev/null || echo gone'"), "20000000\ngone");
    assert_eq!(made.read_in("one", "docker images -q | wc -l"), "1");

    // The same name and port in both, with a folder of the environment's own.
    let run = "echo $HANGAR_ENVIRONMENT > /tmp/index.html; docker run -d --init --name web -v /tmp:/web -p 3000:3000 --restart always";
    made.read_in("one", &format!("{run} {image} httpd -f -p 3000 -h /web"));
    made.read_in("two", &format!("{run} made httpd -f -p 3000 -h /web"));
    let answers = |name: &str| text(&made.run_in(name, "curl -sm 5 localhost:3000").stdout).trim() == name;
    wait_until("the containers' start", || answers("one") && answers("two"));
    assert_eq!(made.read_in("two", "docker exec web cat /made"), "made");
    assert_eq!(made.read_in("one", "docker compose version > /dev/null; docker ps -q | wc -l"), "1");

    // What one removes, the other keeps.
    made.read_in("one", "docker rm -f web; docker system prune -af");
    assert_eq!(made.read_in("one", "docker images -q | wc -l"), "0");
    assert!(answers("two"));
    assert_eq!(made.read_in("two", &format!("docker run --rm {image} expr 6 \\* 7")), "42");

    // Containers go on when the store is started anew, and come back with their environment.
    made.read("sudo systemctl kill -s KILL hangar-images");
    assert!(answers("two"));
    // The store is back at once, but a containerd that asked it just before waits a second or more to ask again.
    wait_until("the store's return", || text(&made.run_in("two", "docker run --rm made cat /made").stdout).trim() == "made");
    made.change(&["stop", "two"]);
    made.change(&["start", "two"]);
    wait_until("the container's return", || text(&made.run_in("two", "docker ps -q | wc -l").stdout).trim() == "1");

    made.change(&["remove", "two", "--yes"]);
    assert_eq!(made.read("sudo find /var/lib/hangar/images -type f | wc -l"), "0");
}

fn what_docker_can_do_without_is_deleted(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let configure = |settings: &str| made.read(&format!("sudo mkdir -p /etc/docker; echo '{settings}' | sudo tee /etc/docker/daemon.json"));
    let limits =
        |name: &str| made.read_in(name, "docker buildx inspect | grep 'Max Used Space' | sort -u | tail -1 | tr -s ' '").trim().to_owned();
    for name in ["runs", "stopped", "restarts", "frozen"] {
        made.change(&["create", name]);
    }
    // The build cache has a limit, unless the person has another.
    configure(r#"{"labels": ["is=kept"]}"#);
    assert_eq!(limits("runs"), "Max Used Space: 20GiB");
    assert_eq!(made.read_in("runs", "docker info --format '{{.Labels}}'"), "[is=kept]");
    configure(r#"{"builder": {"gc": {"enabled": true, "defaultMaxUsedSpace": "7GB"}}}"#);
    assert_eq!(limits("stopped"), "Max Used Space: 7GiB");

    let build = "mkdir -p build; printf 'FROM busybox:1.37\\nRUN head -c 20000000 /dev/zero > /large' > build/Dockerfile;
        docker build -q -t made build; docker build -q -t other --build-arg A=1 build";
    for name in ["runs", "stopped", "restarts"] {
        made.read_in(name, build);
    }
    made.read_in("stopped", "docker run --name ended -v kept:/kept made touch /kept/file");
    made.read_in("restarts", "docker run -d --init --restart always --name goes-on made sleep 1000");
    made.change(&["stop", "stopped"]);
    made.change(&["stop", "restarts"]);
    made.read_in("frozen", "docker images");
    made.change(&["freeze", "frozen"]);

    // Of Docker's versions, those stay that an environment uses.
    let versions = "/var/lib/hangar/docker";
    let current = made.read(&format!("ls {versions}"));
    made.read(&format!("cd {versions}; sudo cp -al {current} used; sudo cp -al {current} unused"));
    made.read("echo -n used | sudo tee /run/hangar/environments/runs/docker-version");

    let clean = |options: &[&str]| {
        let output = made.hangar(&[&["clean", &made.name], options].concat()).output().unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(text(&output.stdout).starts_with("Freed "), "{}", text(&output.stdout));
        let said = text(&output.stderr);
        said.lines().last().unwrap().rsplit_once(": ").unwrap().1.to_owned()
    };
    let cached = |name: &str| made.read_in(name, "docker system df --format '{{.Type}} {{.TotalCount}}' | grep Build");
    assert_ne!(cached("runs"), "Build Cache 0");
    assert_eq!(clean(&[]), "frozen, restarts");
    assert_eq!(made.list(), ["frozen frozen", "restarts stopped", "runs running", "stopped stopped"]);
    assert_eq!(made.read(&format!("ls {versions}")), format!("{current}\nused"));
    assert_eq!(cached("runs"), "Build Cache 0");
    assert_eq!(made.read_in("runs", "docker run --rm made wc -c /large"), "20000000 /large");
    assert_eq!(cached("stopped"), "Build Cache 0");
    let kept = "docker ps -aq --filter name=ended | wc -l; docker run --rm -v kept:/kept --pull never made ls /kept";
    assert_eq!(made.read_in("stopped", kept), "1\nfile");
    assert_ne!(cached("restarts"), "Build Cache 0");

    // Images only if told to, and none that a container uses.
    made.change(&["stop", "restarts"]);
    made.read_in("runs", "docker pull -q busybox:1.37");
    assert_eq!(clean(&["--images"]), "frozen, restarts");
    assert_eq!(made.read_in("runs", "docker images -q | wc -l"), "0");
    assert_eq!(made.read_in("stopped", kept), "1\nfile");
}

fn programs_that_no_vm_runs_on_are_deleted(bay_type: &'static str) {
    if bay_type == "container" {
        return;
    }
    let made = TestBay::create(bay_type, "ubuntu");
    // Other tests use the same folder.
    let program = |age: u64| {
        let path = made.home.path().join("programs").join(format!("{}-{age}", made.name));
        File::create(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age * 24 * 3600)).unwrap();
        path
    };
    let (old, recent) = (program(40), program(20));
    made.succeed(&["stop", &made.name]);
    made.read("true");
    let is_there = [old.exists(), recent.exists()];
    fs::remove_file(recent).unwrap();
    assert_eq!(is_there, [false, true]);
    if cfg!(target_os = "macos") {
        // It has its own, whatever happens to that which all share.
        assert!(of_machine(&made, "hangar-krun").metadata().unwrap().nlink() > 1);
    }
}

#[test]
fn mistakes_are_explained() {
    let home = TempDir::new().unwrap();
    let error = |arguments: &[&str], path: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hangar"));
        let output = command.env("HANGAR_HOME", home.path()).env("PATH", path).arg("bay").args(arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(125), "{arguments:?}");
        text(&output.stderr)
    };
    assert!(error(&["run", "--", "true"], home.path()).contains("hangar bay create"));
    assert!(error(&["start", "none"], home.path()).contains("no bay named none"));
    assert!(error(&["start", "../none"], home.path()).contains("A bay's name"));
    assert!(error(&["create", "Capital", "--type", "container"], home.path()).contains("A bay's name"));
    assert!(error(&["create", "work", "--type", "container"], home.path()).contains("Docker isn't installed"));
}

fn changes_are_told_as_they_happen(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.change(&["create", "one"]);
    let bays = Watch::start(made.hangar(&["list", "--json", "--watch"]));
    let environments = Watch::start(made.environments(&["list", "--json", "--watch"]));
    // The first line has everything, as without `--watch`.
    assert_eq!(bays.next().trim(), made.succeed(&["list", "--json"]).trim());
    assert_eq!(environments.next().trim(), text(&made.environments(&["list", "--json"]).output().unwrap().stdout).trim());

    made.change(&["freeze", "one"]);
    environments.expect(&["one frozen"]);
    made.change(&["thaw", "one"]);
    environments.expect(&["one running"]);
    made.change(&["limit", "one", "--cpus", "2"]);
    assert!(environments.next().contains(r#""processors":2.0"#));
    made.change(&["create", "two"]);
    environments.expect(&["one running", "two running"]);
    // Whatever ends it.
    made.read("sudo systemctl kill --signal KILL hangar-env-one.service");
    environments.expect(&["one stopped", "two running"]);
    made.change(&["remove", "two", "--yes"]);
    environments.expect(&["one stopped"]);
    made.change(&["start", "one"]);
    environments.expect(&["one running"]);

    let (runs, is_stopped) = (format!("{} running", made.name), format!("{} stopped", made.name));
    made.succeed(&["stop", &made.name]);
    bays.expect(&[&is_stopped]);
    environments.expect(&["one stopped"]);
    // Looking at a bay doesn't start it.
    thread::sleep(Duration::from_secs(2));
    assert_eq!(made.status(), "stopped");
    made.change(&["start", "one"]);
    bays.expect(&[&runs]);
    environments.expect(&["one running"]);

    // It ends once nobody reads it, even if nothing changes.
    let mut unread = made.environments(&["list", "--json", "--watch"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(unread.stdout.take().unwrap()).read_line(&mut line).unwrap();
    wait_until("the end of what nobody reads", || unread.try_wait().unwrap().is_some());

    made.succeed(&["remove", &made.name, "--yes"]);
    bays.expect(&[]);
    environments.expect(&[]);
}

/// Each person has a home of their own, but all share the computer's Docker.
fn people_can_use_the_same_names(bay_type: &'static str) {
    let name = new_name();
    let create = || TestBay::create_named(bay_type, "ubuntu", name.clone());
    let (one, other) = thread::scope(|scope| {
        let other = scope.spawn(create);
        (create(), other.join().unwrap())
    });
    one.read("echo one > ~/owner");
    other.read("echo other > ~/owner");
    assert_eq!(one.read("cat ~/owner"), "one");

    other.succeed(&["stop", &name]);
    assert_eq!((one.status(), other.status()), ("running".to_owned(), "stopped".to_owned()));
    other.succeed(&["remove", &name, "--yes"]);
    assert_eq!(one.read("cat ~/owner"), "one");
}

fn a_vm_can_have_another_size(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let resize = |arguments: &[&str]| made.hangar(&[&["resize", &made.name], arguments].concat()).output().unwrap();
    if bay_type == "container" {
        assert!(text(&resize(&["--cpus", "2"]).stderr).contains("Only a VM has a size"));
        return;
    }
    let size = || {
        let megabytes = made.read("awk '/MemTotal/ { print int($2 / 1024) }' /proc/meminfo").parse::<u32>().unwrap();
        // The kernel keeps some for itself.
        (made.read("nproc"), megabytes.div_ceil(1024))
    };
    let listed = || {
        let bays: serde_json::Value = serde_json::from_str(&made.succeed(&["list", "--json"])).unwrap();
        (bays[0]["size"]["processors"].as_u64().unwrap(), bays[0]["size"]["memory"].as_u64().unwrap() >> 30)
    };
    assert_eq!((size(), listed()), (("4".to_owned(), 2), (4, 2)));

    // What runs goes on.
    made.read("echo kept > /tmp/file");
    let output = resize(&["--memory", "3G", "--cpus", "2"]);
    assert!(output.status.success() && text(&output.stderr).contains("until it is stopped"), "{}", text(&output.stderr));
    assert_eq!(made.read("cat /tmp/file"), "kept");
    assert_eq!((size(), listed()), (("4".to_owned(), 2), (2, 3)));

    made.succeed(&["stop", &made.name]);
    assert_eq!(size(), ("2".to_owned(), 3));
    made.succeed(&["stop", &made.name]);
    // What isn't said stays. A bay that is stopped has nothing to go on with.
    let output = resize(&["--cpus", "3"]);
    assert!(output.status.success() && output.stderr.is_empty(), "{}", text(&output.stderr));
    assert_eq!(size(), ("3".to_owned(), 3));

    assert!(text(&resize(&["--memory", "100M"]).stderr).contains("at least 512 MB"));
    assert!(text(&resize(&["--memory", "9999G"]).stderr).contains("This computer has only"));
}

fn a_vm_can_have_a_limit_for_its_files(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let resize = |disk: &str| made.hangar(&["resize", &made.name, "--disk", disk]).output().unwrap();
    if bay_type == "container" {
        assert!(text(&resize("3G").stderr).contains("Only a VM has a size"));
        return;
    }
    // In MiB.
    let free = |path: &str| made.read(&format!("df --output=avail --block-size=1M {path} | tail -1")).trim().parse::<u64>().unwrap();
    assert!(free("/") > 100_000 && free("/home") > 100_000);
    assert!(text(&resize("1G").stderr).contains("at least 2 GB"));
    assert!(resize("3G").status.success());
    made.succeed(&["stop", &made.name]);
    let at_first = free("/home");
    assert!((2000..3000).contains(&at_first) && free("/").abs_diff(at_first) < 50, "{at_first}");

    // What is written to one disk, the other no longer has.
    made.read("sudo dd if=/dev/zero of=/usr/file bs=1M count=1000 conv=fsync status=none");
    wait_until("the other disk having less space", || free("/home") < at_first - 900);
    let output = made.run("dd if=/dev/zero of=file bs=1M count=3000 status=none");
    assert!(!output.status.success() && text(&output.stderr).contains("No space left"), "{}", text(&output.stderr));
    let files = fs::read_dir(made.home.path().join("machines").join(&made.name)).unwrap().map(|file| file.unwrap());
    let taken: u64 = files.filter(|file| file.path().extension().is_some_and(|end| end == "img")).map(taken).sum();
    assert!(taken < 3300 << 20, "{} MiB", taken >> 20);

    made.read("sudo rm /usr/file file; sync");
    wait_until("both having the space back", || free("/home") > at_first - 100);
}

/// How much space a file takes, in bytes.
fn taken(file: fs::DirEntry) -> u64 {
    file.metadata().unwrap().blocks() * 512
}

fn a_rebuilt_bay_has_a_new_system_and_its_data(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.change(&["create", "one", "--dir", "work"]);
    made.change(&["limit", "one", "--cpus", "2"]);
    made.read_in(
        "one",
        "docker pull -q busybox:1.37; docker volume create kept; docker run --rm -v kept:/kept busybox:1.37 touch /kept/file",
    );
    made.read_in("one", "echo mine > ~/file; echo mine > ~/.bashrc; ln -s /etc/passwd ~/link");
    made.read("sudo touch /etc/changed /usr/local/bin/installed");
    // As if the user's ID were another in the new system.
    made.read("sudo chown -hR 4321 ~; sudo touch ~/of-root");

    assert!(text(&made.hangar(&["rebuild", &made.name]).output().unwrap().stderr).contains("--yes"));
    assert_eq!(made.read("ls /etc/changed"), "/etc/changed");
    made.succeed(&["rebuild", &made.name, "--from", "rocky", "--yes"]);

    assert_eq!(made.read(". /etc/os-release; echo $ID; ls /etc/changed /usr/local/bin/installed 2> /dev/null || true"), "rocky");
    assert!(made.succeed(&["list", "--json"]).contains(r#""template":"rocky""#));
    assert_eq!(
        made.read("cat ~/file ~/.bashrc; cd; stat -c %U file link of-root /etc/passwd | xargs"),
        "mine\nmine\nME ME root root".replace("ME", &made.read("id -un"))
    );
    let environments = text(&made.environments(&["list", "--json"]).output().unwrap().stdout);
    assert!(environments.contains(r#""status":"stopped""#) && environments.contains(r#""processors":2.0"#), "{environments}");
    // With its folder, its name in the network, and its Docker's images and volumes.
    assert_eq!(made.read_in("one", "basename $PWD; grep -c '127.0.1.1 one' /etc/hosts; docker images -q | wc -l"), "work\n1\n1");
    assert_eq!(made.read_in("one", "docker run --rm --pull never -v kept:/kept busybox:1.37 ls /kept"), "file");

    // Nothing is left of the earlier system. Without `--from`, the template stays the same.
    made.succeed(&["rebuild", &made.name, "--yes"]);
    assert_eq!(made.read(". /etc/os-release; echo $ID; cat ~/file"), "rocky\nmine");
    assert_eq!(made.systems(), 1);
}

fn a_bay_keeps_its_system_if_there_is_no_new_one(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    made.read("sudo touch /etc/changed; echo mine > ~/file");
    let fails = |template: &str, why: &str| {
        let output = made.hangar(&["rebuild", &made.name, "--from", template, "--yes"]).output().unwrap();
        assert!(!output.status.success());
        assert!(text(&output.stderr).contains(why), "{}", text(&output.stderr));
        assert_eq!(made.read("ls /etc/changed; cat ~/file"), "/etc/changed\nmine");
        assert!(made.succeed(&["list", "--json"]).contains(r#""template":"ubuntu""#));
        assert_eq!(made.systems(), 1);
    };
    fails("ubuntu:26.04", "it has no ");
    if bay_type == "container" {
        // It has all that is looked for beforehand, and yet doesn't start.
        let image = format!("{}-broken", made.name);
        let script =
            "docker build -q -t $0 - <<< \"FROM $(docker images --format '{{.Repository}}:{{.Tag}}' 'hangar/template-ubuntu' | head -1)
            RUN rm /sbin/init && ln -s /bin/false /sbin/init\"";
        assert!(Command::new("bash").args(["-c", script, &image]).status().unwrap().success());
        fails(&image, "The bay keeps the system that it had");
        assert!(Command::new("docker").args(["image", "rm", &image]).status().unwrap().success());
    }
}

/// Makes a snapshot of the bay, which goes on running if the file system can copy files at once. Tells its name, and whether it did go on.
fn take_snapshot(made: &TestBay, name: &[&str]) -> (String, bool) {
    let take = || made.environments(&[&["snapshot", "create", &made.name], name].concat()).output().unwrap();
    let output = take();
    if output.status.success() {
        return (text(&output.stdout).trim_end().to_owned(), true);
    }
    assert!(text(&output.stderr).contains("Stop the bay first"), "{}", text(&output.stderr));
    made.succeed(&["stop", &made.name]);
    let output = take();
    assert!(output.status.success(), "{}", text(&output.stderr));
    (text(&output.stdout).trim_end().to_owned(), false)
}

fn a_vm_goes_back_to_its_snapshots(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let fails = |arguments: &[&str], why: &str| {
        let output = made.environments(&[&["snapshot"], arguments].concat()).output().unwrap();
        assert!(!output.status.success() && text(&output.stderr).contains(why), "{arguments:?}: {}", text(&output.stderr));
    };
    if bay_type == "container" {
        return fails(&["create", &made.name], "Only a VM can be copied");
    }
    let snapshots = || {
        let list = text(&made.environments(&["snapshot", "list", "--json"]).output().unwrap().stdout);
        serde_json::from_str::<Vec<serde_json::Value>>(&list).unwrap()
    };
    let names = || snapshots().iter().map(|snapshot| snapshot["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert!(names().is_empty());

    made.change(&["create", "one"]);
    made.read("echo first > ~/file; sudo touch /etc/first");
    made.read("echo runs > /tmp/runs");
    let (name, went_on) = take_snapshot(&made, &[]);
    assert_eq!(name, "1");
    assert_eq!(made.run("cat /tmp/runs").status.success(), went_on);

    made.read("echo second > ~/file; sudo rm /etc/first; sudo touch /etc/second; sync");
    made.change(&["create", "two"]);
    assert_eq!(take_snapshot(&made, &["before-more"]).0, "");
    assert_eq!(take_snapshot(&made, &[]).0, "2");
    assert_eq!(names(), ["1", "before-more", "2"]);
    fails(&["create", &made.name, "before-more"], "already has a snapshot");
    fails(&["create", &made.name, "../more"], "A snapshot's name");

    // Not without being told so.
    fails(&["restore", &made.name, "1"], "--yes");
    fails(&["restore", &made.name, "3", "--yes"], "no snapshot named 3");
    assert_eq!(made.read("cat ~/file"), "second");
    made.change(&["snapshot", "restore", &made.name, "1", "--yes"]);
    assert_eq!(made.status(), "running");
    assert_eq!(made.read("cat ~/file; ls /etc/first; ls /etc/second /tmp/runs 2> /dev/null || true"), "first\n/etc/first");
    assert_eq!(made.list(), ["one stopped"]);
    assert_eq!(made.systems(), 1);

    // It can go forth again, and to a snapshot more than once. One that is stopped stays so.
    made.read("rm ~/file");
    made.succeed(&["stop", &made.name]);
    made.change(&["snapshot", "restore", &made.name, "before-more", "--yes"]);
    assert_eq!(made.status(), "stopped");
    assert_eq!(made.list(), ["one stopped", "two stopped"]);
    assert_eq!(made.read("cat ~/file; ls /etc/second"), "second\n/etc/second");
    made.change(&["snapshot", "restore", &made.name, "1", "--yes"]);
    assert_eq!(made.read("cat ~/file"), "first");

    // A new system doesn't take them away, and they have the earlier one.
    made.succeed(&["rebuild", &made.name, "--from", "rocky", "--yes"]);
    made.change(&["snapshot", "restore", &made.name, "1", "--yes"]);
    assert_eq!(made.read(". /etc/os-release; echo $ID; ls /etc/first"), "ubuntu\n/etc/first");
    assert!(made.succeed(&["list", "--json"]).contains(r#""template":"ubuntu""#));

    // Only what the bay has changed since takes space, if the files are shared.
    made.change(&["snapshot", "remove", &made.name, "2", "--yes"]);
    made.change(&["snapshot", "remove", &made.name, "before-more", "--yes"]);
    assert_eq!(names(), ["1"]);
    let size = snapshots()[0]["size"].as_u64().unwrap() >> 20;
    assert_eq!(size < 300, went_on, "{size} MiB");
    fails(&["remove", &made.name, "2", "--yes"], "no snapshot named 2");
}

fn a_vm_can_be_copied(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let name = format!("{}-copy", made.name);
    if bay_type == "container" {
        let output = made.hangar(&["copy", &made.name, &name]).output().unwrap();
        return assert!(text(&output.stderr).contains("Only a VM can be copied"));
    }
    made.change(&["create", "one", "--dir", "work"]);
    made.read_in(
        "one",
        "docker pull -q busybox:1.37; docker volume create kept; docker run --rm -v kept:/kept busybox:1.37 touch /kept/file",
    );
    made.read("echo same > ~/file; sudo touch /etc/changed");
    let (_, can_copy_running) = take_snapshot(&made, &["early"]);
    made.read("echo changed > ~/file");
    if !can_copy_running {
        made.succeed(&["stop", &made.name]);
    }
    let copy = OtherBay(&made, &name);
    made.succeed(&["copy", &made.name, &name]);
    let in_copy = |script: &str| {
        let output = made.hangar(&["run", &name, "--", "bash", "-c", script]).output().unwrap();
        assert!(output.status.success(), "{script}: {}", text(&output.stderr));
        text(&output.stdout).trim_end().to_owned()
    };
    assert_eq!(in_copy("cat ~/file; ls /etc/changed; hostname"), format!("changed\n/etc/changed\n{name}"));

    // Neither changes the other, and both run at once.
    in_copy("echo of-copy > ~/file");
    assert_eq!(made.read("cat ~/file; hostname"), format!("changed\n{}", made.name));
    let in_one =
        ["run", "one", "--bay", &name, "--", "bash", "-c", "pwd; docker run --rm --pull never -v kept:/kept busybox:1.37 ls /kept"];
    let output = made.environments(&in_one).output().unwrap();
    assert!(text(&output.stdout).ends_with("/work\nfile\n"), "{}{}", text(&output.stdout), text(&output.stderr));

    let output = made.hangar(&["copy", &made.name, &name]).output().unwrap();
    assert!(text(&output.stderr).contains("already a bay"), "{}", text(&output.stderr));
    made.succeed(&["remove", &name, "--yes"]);
    assert!(!has_files(bay_type, &made.home, &name));

    // Also of what it was.
    made.change(&["snapshot", "restore", &made.name, "early", "--as", &name]);
    assert_eq!(in_copy("cat ~/file"), "same");
    assert_eq!(made.read("cat ~/file"), "changed");
    drop(copy);
    assert!(!has_files(bay_type, &made.home, &name));
}

/// The machine's file or folder with this name.
fn of_machine(made: &TestBay, name: &str) -> PathBuf {
    made.home.path().join("machines").join(&made.name).join(name)
}

fn a_vm_that_is_suspended_goes_on(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let suspend = || made.succeed(&["suspend", &made.name]);
    if bay_type == "container" {
        let output = made.hangar(&["suspend", &made.name]).output().unwrap();
        return assert!(text(&output.stderr).contains("Only a VM can be suspended"), "{}", text(&output.stderr));
    }
    let folder = tempfile::Builder::new().prefix("shared").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let folder = folder.path();
    made.succeed(&["stop", &made.name]);
    made.succeed(&["share", &made.name, folder.to_str().unwrap()]);
    let home = std::env::var("HOME").unwrap();
    let in_bay = folder.strip_prefix(&home).map_or(folder.display().to_string(), |rest| format!("$HOME/{}", rest.display()));

    // Memory, a program with a file of the computer open, a terminal, and a container.
    let count = format!("cd \"{in_bay}\"; exec >> counted; while :; do echo $((n += 1)); sleep 0.1; done");
    made.read(&format!("sudo systemd-run --quiet --uid $(id -u) --setenv HOME=$HOME --unit counting bash -c '{count}'"));
    made.read("head -c 100M /dev/urandom > /dev/shm/much; sha256sum /dev/shm/much > ~/sum");
    for name in ["one", "two"] {
        made.change(&["create", name]);
    }
    made.change(&["freeze", "two"]);
    made.read_in("one", "docker run -d --init --name web -p 3000:3000 busybox:1.37 sh -c 'echo here > index.html; httpd -f -p 3000'");
    let mut shell = made.shell("work");
    shell.expect("$ ");
    shell.enter("KEPT=yes; echo set-$KEPT");
    shell.expect("set-yes");
    shell.lose();
    let process = made.read("systemctl show --property MainPID --value counting; cat /proc/sys/kernel/random/boot_id");
    let counted = || -> usize { fs::read_to_string(folder.join("counted")).unwrap().lines().last().unwrap().parse().unwrap() };

    // More than once, as what goes on is another process of the computer each time.
    for _ in 0..2 {
        suspend();
        assert_eq!((made.status(), made.list()), ("suspended".into(), vec!["one frozen".to_owned(), "two frozen".into()]));
        let before = counted();
        let size: u64 = fs::read_dir(of_machine(&made, "suspended")).unwrap().map(|file| taken(file.unwrap())).sum();
        assert!((100..1200).contains(&(size >> 20)), "{} MiB", size >> 20);
        // Nothing is done to one that is suspended, or by asking about it.
        suspend();
        thread::sleep(Duration::from_secs(1));
        assert_eq!((made.status(), counted()), ("suspended".into(), before));

        assert_eq!(made.read("systemctl show --property MainPID --value counting; cat /proc/sys/kernel/random/boot_id"), process);
        assert_eq!((made.status(), made.list()), ("running".into(), vec!["one running".to_owned(), "two frozen".into()]));
        assert!(!of_machine(&made, "suspended").exists());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
        let there: f64 = made.read("date +%s.%N").parse().unwrap();
        assert!((there - now).abs() < 2.0, "{there} rather than {now}");
        wait_until("the program to go on", || counted() > before + 5);
        made.read("sha256sum --quiet --check ~/sum");
        assert_eq!(made.read_in("one", "curl -sm 5 localhost:3000"), "here");
        // Its network leads out again.
        made.read_in("one", "docker pull -q busybox:1.37");
    }
    let numbers = fs::read_to_string(folder.join("counted")).unwrap();
    assert!(numbers.lines().enumerate().all(|(index, line)| line == (index + 1).to_string()), "{numbers}");
    let mut shell = made.shell("work");
    shell.expect("set-yes");
    shell.enter("echo still-$KEPT");
    shell.expect("still-yes");
    shell.lose();

    // By an earlier version of Hangar. It has its size from then on.
    made.succeed(&["suspend", "--all"]);
    let mut made = made;
    made.update();
    let output = made.hangar(&["resize", &made.name, "--cpus", "2"]).output().unwrap();
    assert!(output.status.success() && text(&output.stderr).contains("keeps its old size"), "{}", text(&output.stderr));
    assert_eq!(made.read("nproc; systemctl is-active counting"), "4\nactive");

    // Stopping ends programs by themselves, although they are suspended.
    let end = "trap \"echo ended > ~/ended; exit\" TERM; while :; do sleep 0.1; done";
    made.read(&format!("sudo systemd-run --quiet --uid $(id -u) --setenv HOME=$HOME --unit ending bash -c '{end}'"));
    made.succeed(&["suspend", &made.name]);
    made.succeed(&["stop", &made.name]);
    assert_eq!((made.status(), made.list()), ("stopped".into(), vec!["one stopped".to_owned(), "two stopped".into()]));
    assert_eq!(made.read("cat ~/ended; nproc"), "ended\n2");
}

fn a_suspended_vm_can_be_given_up(bay_type: &'static str) {
    if bay_type == "container" {
        return;
    }
    let made = TestBay::create(bay_type, "ubuntu");
    let runs = || made.run("cat /dev/shm/runs").status.success();
    let suspend = || made.succeed(&["suspend", &made.name]);
    made.read("echo first > ~/file; touch /dev/shm/runs");

    // If it can't be, it goes on.
    fs::write(of_machine(&made, "suspended.new"), "").unwrap();
    let output = made.hangar(&["suspend", &made.name]).output().unwrap();
    assert!(!output.status.success() && text(&output.stderr).contains("Couldn't suspend"), "{}", text(&output.stderr));
    fs::remove_file(of_machine(&made, "suspended.new")).unwrap();
    assert!(made.status() == "running" && runs());

    // A snapshot and a copy have the files as they are, and it stays suspended.
    suspend();
    made.change(&["snapshot", "create", &made.name, "before"]);
    let name = format!("{}-copy", made.name);
    let copy = OtherBay(&made, &name);
    made.succeed(&["copy", &made.name, &name]);
    let output = made.hangar(&["run", &name, "--", "bash", "-c", "cat ~/file; ls /dev/shm/runs 2> /dev/null || true"]).output().unwrap();
    assert_eq!(text(&output.stdout), "first\n");
    drop(copy);
    assert!(made.status() == "suspended" && runs());

    // Its memory doesn't fit to other files.
    made.read("echo second > ~/file");
    suspend();
    made.change(&["snapshot", "restore", &made.name, "before", "--yes"]);
    assert_eq!(made.status(), "stopped");
    assert!(!runs());
    assert_eq!(made.read("cat ~/file"), "first");

    // One that can't go on says so, until it is given up.
    made.read("echo third > ~/file; touch /dev/shm/runs");
    suspend();
    let memory = of_machine(&made, "suspended/memory.img");
    File::options().write(true).open(memory).unwrap().set_len(1 << 20).unwrap();
    let output = made.run("true");
    let said = text(&output.stderr);
    assert!(!output.status.success() && said.contains("can't go on") && said.contains(&format!("hangar bay stop {}", made.name)), "{said}");
    assert_eq!(made.status(), "suspended");
    made.succeed(&["stop", &made.name]);
    assert_eq!(made.status(), "stopped");
    assert!(!runs());
    assert_eq!(made.read("cat ~/file"), "third");

    suspend();
    made.succeed(&["remove", &made.name, "--yes"]);
    assert!(!made.has_files());
}

fn stats_tell_what_is_used(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    for name in ["one", "two"] {
        made.change(&["create", name]);
        // Both have it, so removing one of them would free nothing of it.
        made.read_in(name, "docker pull -q busybox:1.37");
    }
    made.read_in("one", "docker run --name writer busybox:1.37 dd if=/dev/urandom of=/big bs=1M count=50");
    let work = "$x = 'x'; $x x= 200_000_000; print qq(ready\\n); $| = 1; print qq(\\n); 1 while 1";
    let mut working = made.environments(&["run", "one", "--", "perl", "-e", work]).stdout(Stdio::piped()).spawn().unwrap();
    BufReader::new(working.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();

    let stats = || -> serde_json::Value {
        let output = made.environments(&["stats", "--json"]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        let bays: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        bays[0].clone()
    };
    let megabytes = |usage: &serde_json::Value, of: &str| usage[of].as_u64().unwrap() >> 20;
    let bay = stats();
    let [one, two] = [0, 1].map(|index| &bay["environments"][index]["usage"]);
    let processors = |usage: &serde_json::Value| usage["processors"].as_f64().unwrap();
    assert!((0.5..1.5).contains(&processors(one)) && processors(two) < 0.3 && processors(&bay["usage"]) > processors(one) * 0.9, "{bay}");
    let (of_one, of_two) = (megabytes(one, "memory"), megabytes(two, "memory"));
    assert!((190..700).contains(&of_one) && of_two < 150 && megabytes(&bay["usage"], "memory") > of_one, "{bay}");
    assert!((50..60).contains(&megabytes(one, "disk")) && megabytes(two, "disk") < 3, "{bay}");
    assert!((300..2000).contains(&megabytes(&bay["usage"], "disk")), "{bay}");

    // It goes on telling, until the bay stops.
    let telling = Watch::start(made.environments(&["stats", "--json", "--watch"]));
    assert!(telling.next().contains(r#""usage":{"#));
    assert_ne!(telling.next(), telling.next());
    made.succeed(&["stop", &made.name]);
    wait_until("the end of the numbers", || telling.next().contains(r#""usage":null"#));
    let bay = stats();
    assert!(bay["status"] == "stopped" && bay["usage"].is_null() && bay["environments"][1]["usage"].is_null(), "{bay}");
    working.wait().unwrap();
}

fn folders_are_shared(bay_type: &'static str) {
    let made = TestBay::create(bay_type, "ubuntu");
    let folder = tempfile::Builder::new().prefix("shared, \"it's\" ").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let folder = folder.path();
    fs::create_dir(folder.join("inner")).unwrap();
    fs::write(folder.join("file"), "from here").unwrap();
    let only_read = tempfile::Builder::new().prefix("read").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::write(only_read.path().join("file"), "only to read").unwrap();
    let [path, read_path] = [folder, only_read.path()].map(|folder| folder.to_str().unwrap());

    // The bay's own, from before.
    let run = |environment: Option<&str>, script: &str, folder: &str| {
        let place = environment.map_or(vec!["bay", "run", &made.name], |name| vec!["run", name]);
        let output = made.environments(&[&place[..], &["--dir", folder, "--", "bash", "-c", script]].concat()).output().unwrap();
        (output.status.success(), text(&output.stdout) + &text(&output.stderr))
    };
    let home = std::env::var("HOME").unwrap();
    let in_bay = folder.strip_prefix(&home).map_or(path.to_owned(), |rest| format!("$HOME/{}", rest.display()));
    let quoted = format!("\"{}\"", in_bay.replace('"', "\\\""));
    made.read(&format!("mkdir -p {quoted} && echo covered > {quoted}/own"));

    let output = made.hangar(&["share", &made.name, path]).output().unwrap();
    assert!(output.status.success() && text(&output.stderr).contains("once it is stopped"), "{}", text(&output.stderr));
    assert_eq!(run(None, "ls", path).1, "own\n");
    made.succeed(&["stop", &made.name]);
    assert!(made.succeed(&["share", &made.name, read_path, "--read-only"]).is_empty());
    let shared = || -> serde_json::Value {
        let bays: serde_json::Value = serde_json::from_str(&made.succeed(&["list", "--json"])).unwrap();
        bays[0]["shared"].clone()
    };
    assert_eq!(shared().as_array().unwrap().iter().filter(|shared| shared["read_only"] == true).count(), 1, "{}", shared());

    // An environment has them too, and both sides see at once what the other does.
    made.change(&["create", "one"]);
    for environment in [None, Some("one")] {
        assert_eq!(run(environment, "cat file", path), (true, "from here".to_owned()));
        let (_, owners) = run(environment, "stat -c %U . file inner | sort -u; id -un", path);
        assert!(matches!(owners.lines().collect::<Vec<_>>()[..], [owner, user] if owner == user), "{owners}");
        for text in ["short", "something longer", "end"] {
            fs::write(folder.join("file"), text).unwrap();
            assert_eq!(run(environment, "cat file", path), (true, text.to_owned()));
        }
        let script =
            "mkdir made && echo 'from the bay' > made/file && mv made inner/ && chmod 755 inner/made/file && ln -s file link && rm file";
        assert_eq!(run(environment, script, path), (true, String::new()));
        assert_eq!(fs::read_to_string(folder.join("inner/made/file")).unwrap(), "from the bay\n");
        let file = fs::metadata(folder.join("inner/made/file")).unwrap();
        assert_eq!((file.uid(), file.mode() & 0o777), (nix::unistd::getuid().as_raw(), 0o755));
        assert!(!folder.join("file").exists() && fs::read_link(folder.join("link")).unwrap() == Path::new("file"));
        fs::remove_dir_all(folder.join("inner/made")).unwrap();
        fs::remove_file(folder.join("link")).unwrap();
        assert_eq!(run(environment, "ls -A . inner", path).1, ".:\ninner\n\ninner:\n");
        fs::write(folder.join("file"), "from here").unwrap();

        assert_eq!(run(environment, "cat file", read_path), (true, "only to read".to_owned()));
        for script in ["touch new", "echo changed > file", "rm file", "sudo touch new"] {
            let (succeeded, output) = run(environment, script, read_path);
            assert!(!succeeded && output.contains("Read-only file system"), "{script}: {output}");
        }
    }
    made.read_in("one", &format!("docker run --rm --volume {quoted}/inner:/inner busybox:1.37 touch /inner/from-docker"));
    assert!(folder.join("inner/from-docker").exists());

    // A new system has them as well, and one that isn't there is told of.
    made.succeed(&["rebuild", &made.name, "--yes"]);
    assert_eq!(run(Some("one"), "cat file", path), (true, "from here".to_owned()));
    made.succeed(&["stop", &made.name]);
    let moved = folder.with_extension("moved");
    fs::rename(folder, &moved).unwrap();
    let output = made.hangar(&["start", &made.name]).output().unwrap();
    assert!(!output.status.success() && text(&output.stderr).contains("hangar bay unshare"), "{}", text(&output.stderr));
    made.succeed(&["unshare", &made.name, path]);
    made.succeed(&["start", &made.name]);
    assert_eq!(run(None, "cat own", path), (true, "covered\n".to_owned()));
    assert_eq!(shared().as_array().unwrap().len(), 1);
    assert!(text(&made.hangar(&["unshare", &made.name, path]).output().unwrap().stderr).contains("doesn't share"));
    // Its files are still here once the bay is gone.
    fs::rename(&moved, folder).unwrap();
    made.succeed(&["stop", &made.name]);
    made.succeed(&["share", &made.name, path]);
    assert!(run(None, "ls", path).1.contains("inner"));
    made.succeed(&["remove", &made.name, "--yes"]);
    assert_eq!(fs::read_to_string(folder.join("file")).unwrap(), "from here");

    for (folder, problem) in [("/etc", "its own /etc"), ("/", "bay"), (&home, "home of its own"), ("/nothing", "Couldn't open")] {
        let output = made.hangar(&["create", "other", "--type", bay_type, "--share", folder]).output().unwrap();
        assert!(!output.status.success() && text(&output.stderr).contains(problem), "{folder}: {}", text(&output.stderr));
    }
}
