//! Puts a system on a VM's empty disks or into a container's empty folders, which bays are then copied from.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use hangar_proto::{AGENT_PORT, Install, Message, Reply, Request};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::socket::{AddressFamily, Backlog, SockFlag, SockType, VsockAddr, accept, bind, listen, socket};
use nix::{libc, unistd};

use crate::boot::{self, SYSTEM};
use crate::enter::PATH;
use crate::serve::{reply, send};

/// The layers, for a machine and for a container.
pub const LAYERS_DISK: &str = "/dev/vdc";
pub const LAYERS_FILE: &str = "/layers";

/// The command that started the machine connects at once, unless it was interrupted.
const TIME_TO_CONNECT: u16 = 60_000;

/// How much of what a failed script wrote is shown.
const LINES: usize = 15;

/// Waits for the one connection that this machine is for.
pub fn wait() -> Result<File> {
    let listener = socket(AddressFamily::Vsock, SockType::Stream, SockFlag::empty(), None)?;
    bind(listener.as_raw_fd(), &VsockAddr::new(libc::VMADDR_CID_ANY, AGENT_PORT))?;
    listen(&listener, Backlog::new(1)?)?;
    if poll(&mut [PollFd::new(listener.as_fd(), PollFlags::POLLIN)], TIME_TO_CONNECT)? == 0 {
        bail!("Nobody wants the machine");
    }
    Ok(File::from(accept(&listener)?))
}

/// Does what is asked for on the connection, once.
pub fn serve(mut input: File, layers: &str) -> Result<()> {
    let output = Mutex::new(input.try_clone()?);
    send(&output, &Message::Ready)?;
    let Some(Message::Request(Request::Install(request))) = Message::read(&mut input)? else { bail!("Expected what to install") };
    let answer = match install(&request, layers, &mut |text| reply(&output, Reply::Progress(text.to_owned()))) {
        Ok(()) => Reply::Done,
        Err(error) => Reply::Failed(format!("{error:#}")),
    };
    reply(&output, answer)?;
    // The command ends the connection once it has the answer.
    let _ = input.read(&mut [0]);
    Ok(())
}

fn install(request: &Install, layers: &str, progress: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
    progress("Unpacking the image")?;
    // What `mke2fs` makes.
    for disk in [SYSTEM, "/data"] {
        let _ = fs::remove_dir(Path::new(disk).join("lost+found"));
    }
    let mut layers = BufReader::with_capacity(1 << 20, File::open(layers)?);
    for size in &request.layers {
        let mut layer = (&mut layers).take(*size);
        unpack(&mut layer, Path::new(SYSTEM)).context("Couldn't unpack the image")?;
        std::io::copy(&mut layer, &mut std::io::sink())?;
    }

    let within = |path: &str| format!("{SYSTEM}{path}");
    let mounts = [("/proc", "/proc"), ("/sys", "/sys"), ("/dev", "/dev"), ("/data", "/.hangar/data")];
    for (from, to) in mounts {
        fs::create_dir_all(within(to))?;
        boot::bind(from, &within(to), MsFlags::MS_BIND | MsFlags::MS_REC)?;
    }
    for path in ["/run", "/tmp"] {
        fs::create_dir_all(within(path))?;
        mount(Some("tmpfs"), within(path).as_str(), Some("tmpfs"), MsFlags::empty(), None::<&str>)?;
    }
    let resolv = within("/etc/resolv.conf");
    let _ = fs::remove_file(&resolv);
    fs::write(&resolv, format!("nameserver {}\n", request.name_server))?;

    for (name, script) in &request.scripts {
        progress(name)?;
        run(script, &request.variables)?;
    }

    for path in ["/run", "/tmp", "/.hangar/data", "/dev", "/sys", "/proc"] {
        umount2(within(path).as_str(), MntFlags::MNT_DETACH)?;
    }
    fs::remove_dir_all(within("/.hangar"))?;
    unistd::sync();
    Ok(())
}

/// Adds a layer to what those below it made.
fn unpack(layer: &mut dyn Read, target: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(layer);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    archive.set_unpack_xattrs(true);
    // What the layer itself has.
    let mut own = HashSet::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path: PathBuf = entry.path()?.components().filter(|part| matches!(part, std::path::Component::Normal(_))).collect();
        let place = target.join(&path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // A file of such a name says that something of the layers below is gone.
        if name == ".wh..wh..opq" {
            let folder = path.parent().unwrap_or(Path::new(""));
            for file in fs::read_dir(target.join(folder)).into_iter().flatten().flatten() {
                if !own.contains(&folder.join(file.file_name())) {
                    remove(&file.path())?;
                }
            }
            continue;
        }
        if let Some(gone) = name.strip_prefix(".wh.") {
            remove(&place.with_file_name(gone))?;
            continue;
        }
        // Whatever is there makes way, except a folder for a folder, which keeps what is in it.
        if !entry.header().entry_type().is_dir() || fs::symlink_metadata(&place).is_ok_and(|file| !file.is_dir()) {
            remove(&place)?;
        }
        entry.unpack_in(target).with_context(|| format!("Couldn't unpack {}", path.display()))?;
        own.insert(path);
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(file) if file.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error).with_context(|| format!("Couldn't delete {}", path.display())),
        _ => Ok(()),
    }
}

/// Runs a script in the system.
fn run(script: &str, variables: &[String]) -> Result<()> {
    let (mut output, input) = std::io::pipe()?;
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]).env_clear().env("PATH", PATH).env("HOME", "/root");
    command.envs(variables.iter().filter_map(|variable| variable.split_once('=')));
    command.stdin(Stdio::null()).stdout(input.try_clone()?).stderr(input);
    // SAFETY: these are only system calls.
    unsafe {
        command.pre_exec(|| {
            unistd::chroot(SYSTEM)?;
            Ok(unistd::chdir("/")?)
        })
    };
    let mut process = command.spawn().context("The image has no /bin/sh")?;
    // It holds the other end of the pipe.
    drop(command);
    let mut text = vec![];
    output.read_to_end(&mut text)?;
    if !process.wait()?.success() {
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<_> = text.trim_end().lines().collect();
        bail!("{}", lines[lines.len().saturating_sub(LINES)..].join("\n"));
    }
    Ok(())
}
