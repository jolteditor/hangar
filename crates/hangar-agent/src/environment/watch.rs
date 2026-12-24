//! Follows the environments, whatever changes them: a command, a limit, systemd or a crash.

use std::io::Read;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use hangar_proto::EnvironmentInfo;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};

use super::{DATA, KEPT, RUNNING, all, group_of_slice, kept, list, running};

/// systemd tells its commands of a change only a moment after the files show it. So after one, the environments are looked at
/// this often, for [`TIME_TO_SETTLE`].
const PAUSE: u16 = 200;
const TIME_TO_SETTLE: Duration = Duration::from_secs(1);

/// Tells of the environments, and again after each change, until the connection that `input` belongs to ends.
pub fn watch(mut input: impl Read + AsFd, mut tell: impl FnMut(Vec<EnvironmentInfo>) -> Result<()>) -> Result<()> {
    let changes = Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC)?;
    let mut told = None;
    let mut changed = Instant::now();
    loop {
        // Those that are watched already stay so.
        for path in places() {
            let flags = AddWatchFlags::IN_CREATE | AddWatchFlags::IN_DELETE | AddWatchFlags::IN_MOVE | AddWatchFlags::IN_MODIFY;
            match changes.add_watch(&path, flags) {
                Ok(_) | Err(Errno::ENOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let is_settling = changed.elapsed() < TIME_TO_SETTLE;
        match list() {
            Ok(environments) => {
                if told.as_ref() != Some(&environments) {
                    tell(environments.clone())?;
                    told = Some(environments);
                }
            }
            // One may be removed just now.
            Err(_) if is_settling => {}
            Err(error) => return Err(error),
        }

        let mut waits = [PollFd::new(changes.as_fd(), PollFlags::POLLIN), PollFd::new(input.as_fd(), PollFlags::POLLIN)];
        match poll(&mut waits, if is_settling { PollTimeout::from(PAUSE) } else { PollTimeout::NONE }) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
        }
        let (has_changed, has_input) = (waits[0].any().unwrap_or(true), waits[1].any().unwrap_or(true));
        // Nothing more is said on the connection, so this is its end.
        if has_input && !matches!(input.read(&mut [0; 64]), Ok(1..)) {
            return Ok(());
        }
        if has_changed {
            while changes.read_events().is_ok() {}
            changed = Instant::now();
        }
    }
}

/// The files and folders that show a change. Not all exist at any time.
fn places() -> Vec<PathBuf> {
    let groups = Path::new("/sys/fs/cgroup/hangar.slice");
    let mut places = vec![DATA.into(), KEPT.into(), "/run/hangar".into(), RUNNING.into()];
    places.extend([groups.into(), groups.join("hangar-env.slice")]);
    for settings in all().unwrap_or_default() {
        let group = group_of_slice(&settings.name);
        // The file tells when it is frozen, and when its last process ends.
        places.extend([kept(&settings.name), running(&settings.name), group.join("cgroup.events"), group]);
    }
    places
}
