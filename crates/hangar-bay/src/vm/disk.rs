//! Files that are disks. They take only as much space as what is on them.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, anyhow};
use nix::libc;
use ruzstd::decoding::StreamingDecoder;

/// How large a disk seems to be, which is as much as it can hold. The empty file system is as large.
const SIZE: u64 = 1 << 40;

const BLOCK: usize = 4096;

/// An empty file system. See `templates/empty-disk.sh`.
const EMPTY: &[u8] = include_bytes!("../../../../templates/empty-disk.zst");

/// Makes a disk with an empty file system.
pub fn create(path: &Path) -> Result<()> {
    let mut file = File::create(path)?;
    let mut blocks = StreamingDecoder::new(EMPTY).map_err(|error| anyhow!("{error}"))?;
    let mut entry = [0; 4 + BLOCK];
    while blocks.read(&mut entry[..1])? > 0 {
        blocks.read_exact(&mut entry[1..])?;
        let (number, block) = entry.split_at(4);
        file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(number.try_into()?)) * BLOCK as u64))?;
        file.write_all(block)?;
    }
    Ok(file.set_len(SIZE)?)
}

/// Copies a disk. Where the file system can, both share what neither has changed, which takes no time.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if clone(from, to).is_ok() {
        return Ok(());
    }
    let mut source = File::open(from)?;
    let mut target = File::create(to)?;
    let size = source.metadata()?.len();
    let mut position = 0;
    // Only what isn't empty.
    while let Some(start) = seek(&source, position, libc::SEEK_DATA)? {
        let end = seek(&source, start, libc::SEEK_HOLE)?.unwrap_or(size);
        source.seek(SeekFrom::Start(start))?;
        target.seek(SeekFrom::Start(start))?;
        io::copy(&mut (&source).take(end - start), &mut target)?;
        position = end;
    }
    target.set_len(size)
}

#[cfg(target_os = "macos")]
fn clone(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = |path: &Path| CString::new(path.as_os_str().as_bytes());
    let (from, to) = (path(from)?, path(to)?);
    // SAFETY: both are strings that end with a zero.
    match unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(target_os = "linux")]
fn clone(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let (from, to) = (File::open(from)?, File::create(to)?);
    // SAFETY: both descriptors are open.
    match unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE as _, from.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The next place from `position` on that has data, or none. None too if there is none.
fn seek(file: &File, position: u64, kind: libc::c_int) -> io::Result<Option<u64>> {
    use std::os::fd::AsRawFd;

    // SAFETY: only a system call.
    let found = unsafe { libc::lseek(file.as_raw_fd(), position as libc::off_t, kind) };
    if found >= 0 {
        return Ok(Some(found as u64));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENXIO) { Ok(None) } else { Err(error) }
}
