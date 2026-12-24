//! The computer's folders that the bay has too.

use std::ffi::CString;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, chown};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use hangar_proto::{Shared, shared_tag};
use nix::errno::Errno;
use nix::libc;
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, clone};
use nix::sys::signal::{Signal, kill};
use nix::sys::wait::waitpid;
use nix::unistd::{User, pause};

use crate::boot::bind;

/// Where a container's system has what Docker gave, until each folder is at its path.
pub const GIVEN: &str = "/run/hangar/shared";

/// Puts each at its path. What the bay itself has there is covered, and is back once the folder isn't shared any more.
pub fn mount_all(shared: &[Shared], user: &str, owner: u32) -> Result<()> {
    let user = User::from_name(user)?.context("The bay's user is missing")?;
    let is_container = Path::new(GIVEN).exists();
    for (number, shared) in shared.iter().enumerate() {
        let path = match shared.path.strip_prefix("~/") {
            Some(rest) => {
                make_folder(&user.dir.join(rest), Some(&user))?;
                user.dir.join(rest)
            }
            None => {
                make_folder(Path::new(&shared.path), None)?;
                PathBuf::from(&shared.path)
            }
        };
        let path = path.to_str().context("The home's path isn't text")?;
        if is_container {
            let given = format!("{GIVEN}/{number}");
            // Not all file systems can do that. Those by which Docker has a Mac's files don't need it: all belongs to who asks.
            if owner == user.uid.as_raw() || bind_mapped(&given, path, owner, &user).is_err() {
                bind(&given, path, MsFlags::MS_BIND | MsFlags::MS_REC)?;
            }
        } else {
            let flags = if shared.read_only { MsFlags::MS_RDONLY } else { MsFlags::empty() };
            let flags = flags | MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
            mount(Some(shared_tag(number).as_str()), path, Some("virtiofs"), flags, None::<&str>)
                .with_context(|| format!("Couldn't mount the shared folder {path}"))?;
        }
    }
    if is_container {
        umount2(GIVEN, MntFlags::MNT_DETACH)?;
        fs::remove_dir(GIVEN)?;
    }
    Ok(())
}

/// Mounts a folder so that what belongs to `owner`, and to the group of that ID, is the user's there, and the other way around.
fn bind_mapped(from: &str, to: &str, owner: u32, user: &User) -> Result<()> {
    let users = user_namespace(&swap(owner, user.uid.as_raw()), &swap(owner, user.gid.as_raw()))?;
    let (from, to, here) = (CString::new(from)?, CString::new(to)?, c"");
    let attributes = MountAttributes { set: libc::MOUNT_ATTR_IDMAP, clear: 0, propagation: 0, users: users.as_raw_fd() as u64 };
    // SAFETY: the kernel reads the texts and the attributes, which outlive the calls, and returns a new file.
    unsafe {
        let flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_RECURSIVE as libc::c_uint;
        let tree = Errno::result(libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, from.as_ptr(), flags))?;
        let tree = OwnedFd::from_raw_fd(tree as i32);
        let flags = libc::AT_EMPTY_PATH | libc::AT_RECURSIVE;
        let size = size_of::<MountAttributes>();
        Errno::result(libc::syscall(libc::SYS_mount_setattr, tree.as_raw_fd(), here.as_ptr(), flags, &attributes, size))?;
        let flags = libc::MOVE_MOUNT_F_EMPTY_PATH;
        Errno::result(libc::syscall(libc::SYS_move_mount, tree.as_raw_fd(), here.as_ptr(), libc::AT_FDCWD, to.as_ptr(), flags))?;
    }
    Ok(())
}

/// The kernel's `struct mount_attr`.
#[repr(C)]
struct MountAttributes {
    set: u64,
    clear: u64,
    propagation: u64,
    users: u64,
}

/// A map of IDs, as the kernel reads one, that swaps two and keeps all others.
fn swap(a: u32, b: u32) -> String {
    let (low, high) = (a.min(b), a.max(b));
    let parts = if low == high {
        vec![(0, 0, u32::MAX)]
    } else {
        vec![(0, 0, low), (low, high, 1), (low + 1, low + 1, high - low - 1), (high, low, 1), (high + 1, high + 1, u32::MAX - high - 1)]
    };
    parts.iter().filter(|(_, _, count)| *count > 0).map(|(from, to, count)| format!("{from} {to} {count}\n")).collect()
}

/// A namespace with these maps, for the kernel to read them from.
fn user_namespace(users: &str, groups: &str) -> Result<File> {
    let mut stack = vec![0; 64 << 10];
    let wait = Box::new(|| {
        pause();
        0
    });
    // SAFETY: it only waits, and is ended before the stack is freed.
    let process = unsafe { clone(wait, &mut stack, CloneFlags::CLONE_NEWUSER, Some(libc::SIGCHLD)) }?;
    let folder = PathBuf::from(format!("/proc/{process}"));
    let namespace = fs::write(folder.join("uid_map"), users)
        .and_then(|()| fs::write(folder.join("gid_map"), groups))
        .and_then(|()| File::open(folder.join("ns/user")));
    kill(process, Signal::SIGKILL)?;
    waitpid(process, None)?;
    Ok(namespace?)
}

/// Those that are missing above it are made too, and belong to the owner.
fn make_folder(path: &Path, owner: Option<&User>) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_folder(parent, owner)?;
    }
    match fs::DirBuilder::new().mode(0o755).create(path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("A folder can't be shared at {}, which is a file in the bay", path.display()));
        }
        made => made.with_context(|| format!("Couldn't make the folder {}", path.display()))?,
    }
    if let Some(owner) = owner {
        chown(path, Some(owner.uid.as_raw()), Some(owner.gid.as_raw()))?;
    }
    Ok(())
}
