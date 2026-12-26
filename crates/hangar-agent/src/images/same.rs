//! Tells whether two layers make the same files of what is below them.
//!
//! Docker unpacks each image that it has built, although its build cache has the layers already. The copy has the same files, but isn't quite
//! the same: its times are of whole seconds, and it lacks what the build only touched. So this looks at both as a container would.

use std::collections::BTreeSet;
use std::ffi::{CString, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Result, anyhow};
use nix::errno::Errno;
use nix::libc;
use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};

/// Two empty folders, at which the layers are mounted where nobody else sees it.
const VIEWS: &str = "/run/hangar/same";

/// The folder has the files of each layer at `ID/fs`. Those below are the same for both, from the top.
pub fn are_same(folder: &Path, layers: [u64; 2], below: &[u64]) -> Result<bool> {
    let compare = || -> Result<bool> {
        unshare(CloneFlags::CLONE_NEWNS)?;
        mount(None::<&str>, "/", None::<&str>, MsFlags::MS_REC | MsFlags::MS_PRIVATE, None::<&str>)?;
        // Of this thread only. Paths from here are short enough for the most layers that an image can have.
        std::env::set_current_dir(folder)?;
        let mut paths = BTreeSet::new();
        for layer in layers {
            collect(&files(layer), Path::new(""), &mut paths)?;
        }
        let views = [view(0, layers[0], below)?, view(1, layers[1], below)?];
        let mut contents = vec![];
        for path in paths {
            let both = views.each_ref().map(|view| view.join(&path));
            match both.each_ref().map(fs::symlink_metadata) {
                [Ok(one), Ok(other)] if is_alike(&both, [&one, &other])? => contents.extend(one.is_file().then_some(both)),
                // Deleted by both.
                [Err(one), Err(other)] if [one.kind(), other.kind()] == [ErrorKind::NotFound; 2] => {}
                _ => return Ok(false),
            }
        }
        for [one, other] in contents {
            if !has_same_content(&one, &other)? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    // The namespace ends with the thread.
    thread::scope(|scope| scope.spawn(compare).join()).map_err(|_| anyhow!("Couldn't compare two layers"))?
}

fn files(layer: u64) -> PathBuf {
    PathBuf::from(format!("{layer}/fs"))
}

/// Where the layer's files are as they look above the others.
fn view(number: usize, layer: u64, below: &[u64]) -> Result<PathBuf> {
    if below.is_empty() {
        return Ok(files(layer));
    }
    let place = Path::new(VIEWS).join(number.to_string());
    fs::create_dir_all(&place)?;
    let layers: Vec<_> = [layer].iter().chain(below).map(|layer| files(*layer).to_string_lossy().into_owned()).collect();
    let options = format!("lowerdir={}", layers.join(":"));
    mount(Some("overlay"), &place, Some("overlay"), MsFlags::MS_RDONLY, Some(options.as_str()))?;
    Ok(place)
}

/// The paths of all that is in the folder, from there.
fn collect(folder: &Path, inside: &Path, paths: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder.join(inside))? {
        let entry = entry?;
        let path = inside.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            collect(folder, &path, paths)?;
        }
        paths.insert(path);
    }
    Ok(())
}

/// Whether both are the same but for their content.
fn is_alike(paths: &[PathBuf; 2], [one, other]: [&Metadata; 2]) -> io::Result<bool> {
    let about = |file: &Metadata| (file.mode(), file.uid(), file.gid(), file.rdev());
    if about(one) != about(other) {
        return Ok(false);
    }
    let [one_path, other_path] = paths;
    let is_alike = if one.is_dir() {
        // Its time is another as soon as something was in it for a while.
        names(one_path)? == names(other_path)?
    } else {
        (one.len(), one.mtime()) == (other.len(), other.mtime())
            && (!one.is_symlink() || fs::read_link(one_path)? == fs::read_link(other_path)?)
    };
    Ok(is_alike && attributes(one_path)? == attributes(other_path)?)
}

fn names(folder: &Path) -> io::Result<BTreeSet<OsString>> {
    fs::read_dir(folder)?.map(|entry| Ok(entry?.file_name())).collect()
}

/// The extended attributes, such as what a program may do without being `root`, by name.
fn attributes(path: &Path) -> io::Result<BTreeSet<(CString, Vec<u8>)>> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: both get a buffer of the size that they are told.
    let names = read_whole(|buffer, size| unsafe { libc::llistxattr(path.as_ptr(), buffer.cast(), size) })?;
    let names = names.split(|&byte| byte == 0).filter(|name| !name.is_empty());
    names
        .map(|name| {
            let name = CString::new(name)?;
            let value = read_whole(|buffer, size| unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), buffer.cast(), size) })?;
            Ok((name, value))
        })
        .collect()
}

/// `read` tells the size that it needs if it is given none.
fn read_whole(read: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    let size = match Errno::result(read(std::ptr::null_mut(), 0)) {
        Err(Errno::ENOTSUP) => 0,
        size => size?,
    };
    let mut bytes = vec![0; size as usize];
    if size > 0 {
        let size = Errno::result(read(bytes.as_mut_ptr(), bytes.len()))?;
        bytes.truncate(size as usize);
    }
    Ok(bytes)
}

fn has_same_content(one: &Path, other: &Path) -> io::Result<bool> {
    let mut files = [File::open(one)?, File::open(other)?];
    let mut buffers = [vec![0; 128 << 10], vec![0; 128 << 10]];
    loop {
        let mut counts = [0; 2];
        for ((file, buffer), count) in files.iter_mut().zip(&mut buffers).zip(&mut counts) {
            while let read @ 1.. = file.read(&mut buffer[*count..])? {
                *count += read;
            }
        }
        let [one, other] = [&buffers[0][..counts[0]], &buffers[1][..counts[1]]];
        if one != other {
            return Ok(false);
        }
        if one.is_empty() {
            return Ok(true);
        }
    }
}
