//! An environment's Docker: `containerd` and `dockerd`, with their images in the store that all share.

use std::fs;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use nix::sys::signal::{SigSet, Signal, kill};
use nix::unistd::Pid;

use super::tools::programs;
use super::{OWN, kept, running, spawn};
use crate::images;

/// Whether there are any, running or not.
pub fn has_containers(environment: &str) -> bool {
    fs::read_dir(kept(environment).join("docker/containers")).is_ok_and(|mut containers| containers.next().is_some())
}

/// Runs both until told to stop, as a service that systemd starts with the socket for `dockerd`.
pub fn serve(environment: &str) -> Result<()> {
    let signals = SigSet::from_iter([Signal::SIGTERM, Signal::SIGINT, Signal::SIGCHLD]);
    signals.thread_block()?;
    let (kept, running) = (kept(environment), running(environment));
    let configuration = running.join("containerd.toml");
    fs::write(&configuration, containerd_configuration(&kept, environment))?;
    // As it has a stale one after a crash.
    let _ = fs::remove_file(running.join("containerd.sock"));
    let mut path = programs().into_os_string();
    path.push(":");
    path.push(crate::enter::PATH);

    let mut command = Command::new(programs().join("containerd"));
    command.arg("--config").arg(&configuration).env("PATH", &path).env_remove("NOTIFY_SOCKET");
    command.env_remove("LISTEN_FDS").env_remove("LISTEN_PID");
    let mut containerd = spawn(environment, command, None)?;
    while UnixStream::connect(running.join("containerd.sock")).is_err() {
        if containerd.try_wait()?.is_some() {
            bail!("containerd didn't start");
        }
        thread::sleep(Duration::from_millis(10));
    }

    // systemd names the process that the socket is for by an ID that `dockerd` only has once it is started.
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r#"LISTEN_PID=$$ exec "$0" "$@""#]).arg(programs().join("dockerd")).env("PATH", &path);
    command.args(["--host", "fd://", "--containerd", &format!("{OWN}/containerd.sock"), "--storage-driver", "hangar"]);
    command.arg("--data-root").arg(kept.join("docker")).args(["--exec-root", &format!("{OWN}/docker")]);
    command.args(["--pidfile", &format!("{OWN}/docker.pid"), "--exec-opt", "native.cgroupdriver=cgroupfs"]);
    command.args(["--cgroup-parent", &containers_group()?]);
    // SAFETY: only a system call. The socket is meant for it, and so stays open.
    unsafe {
        command.pre_exec(|| {
            nix::fcntl::fcntl(std::os::fd::BorrowedFd::borrow_raw(3), nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty()))?;
            Ok(())
        });
    }
    let mut dockerd = spawn(environment, command, None)?;

    loop {
        if signals.wait()? != Signal::SIGCHLD {
            end(&mut dockerd)?;
            return end(&mut containerd);
        }
        if let Some(status) = dockerd.try_wait()? {
            end(&mut containerd)?;
            bail!("dockerd ended: {status}");
        }
        if let Some(status) = containerd.try_wait()? {
            end(&mut dockerd)?;
            bail!("containerd ended: {status}");
        }
    }
}

fn end(child: &mut Child) -> Result<()> {
    let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
    child.wait()?;
    Ok(())
}

/// The control group for containers, beside the one that this process is in.
fn containers_group() -> Result<String> {
    let own = fs::read_to_string("/proc/self/cgroup")?;
    let own = own.trim().strip_prefix("0::").context("The bay has no unified control groups")?;
    let service = Path::new(own).parent().context("This isn't a service")?;
    Ok(service.join("containers").to_string_lossy().into_owned())
}

fn containerd_configuration(kept: &Path, environment: &str) -> String {
    let images = images::socket(environment);
    let (root, images) = (kept.join("containerd"), images.display());
    format!(
        r#"version = 3
root = "{}"
state = "{OWN}/containerd"
disabled_plugins = [
  "io.containerd.content.v1.content",
  "io.containerd.cri.v1.images",
  "io.containerd.cri.v1.runtime",
  "io.containerd.grpc.v1.cri",
]

[grpc]
  address = "{OWN}/containerd.sock"

[ttrpc]
  address = "{OWN}/containerd.sock.ttrpc"

[proxy_plugins.hangar]
  type = "snapshot"
  address = "{images}"

[proxy_plugins.hangar-content]
  type = "content"
  address = "{images}"
"#,
        root.display()
    )
}
