//! Files that are disks. They take only as much space as what is on them.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use nix::libc;
use ruzstd::decoding::StreamingDecoder;

/// How large a disk seems to be, which is as much as it can hold. The empty file system is as large.
const SIZE: u64 = 1 << 40;

const BLOCK: usize = 4096;

/// How much is read at once.
const BUFFER: usize = 1 << 20;

/// An empty file system. See `templates/empty-disk.sh`.
const EMPTY: &[u8] = include_bytes!("../../../../templates/empty-disk.zst");

/// Makes an empty file of this size. macOS may fill the gaps between what is written to a file that grows by it, and doesn't do so when
/// the file has its size from the start.
fn new_disk(path: &Path, size: u64) -> io::Result<File> {
    let file = File::create(path)?;
    file.set_len(size)?;
    Ok(file)
}

/// Makes a disk with an empty file system.
pub fn create(path: &Path) -> Result<()> {
    let mut file = new_disk(path, SIZE)?;
    let mut blocks = StreamingDecoder::new(EMPTY).map_err(|error| anyhow!("{error}"))?;
    let mut entry = [0; 4 + BLOCK];
    while blocks.read(&mut entry[..1])? > 0 {
        blocks.read_exact(&mut entry[1..])?;
        let (number, block) = entry.split_at(4);
        file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(number.try_into()?)) * BLOCK as u64))?;
        file.write_all(block)?;
    }
    Ok(())
}

/// Copies a disk. Where the file system can, both share what neither has changed, which takes no time.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if clone(from, to).is_ok() {
        return Ok(());
    }
    let mut source = File::open(from)?;
    let mut target = new_disk(to, source.metadata()?.len())?;
    let mut position = 0;
    while let Some((start, length)) = next_part(&source, position)? {
        source.seek(SeekFrom::Start(start))?;
        target.seek(SeekFrom::Start(start))?;
        io::copy(&mut (&source).take(length), &mut target)?;
        position = start + length;
    }
    Ok(())
}

/// Writes what is on a disk: each part's start and length, as 8 bytes, and then the part. One without a length is the end.
pub fn send(from: &Path, to: &mut dyn Write) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut buffer = vec![0; BUFFER];
    let mut position = 0;
    while let Some((start, length)) = next_part(&source, position)? {
        source.seek(SeekFrom::Start(start))?;
        to.write_all(&start.to_le_bytes())?;
        to.write_all(&length.to_le_bytes())?;
        let mut left = length;
        while left > 0 {
            let count = source.read(&mut buffer[..left.min(BUFFER as u64) as usize])?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            to.write_all(&buffer[..count])?;
            left -= count as u64;
        }
        position = start + length;
    }
    to.write_all(&[0; 16])
}

/// Makes a disk of what [`send`] writes.
pub fn receive(from: &mut dyn Read, to: &Path) -> Result<()> {
    let mut target = new_disk(to, SIZE)?;
    loop {
        let mut number = || {
            let mut bytes = [0; 8];
            from.read_exact(&mut bytes).map(|()| u64::from_le_bytes(bytes))
        };
        let (start, length) = (number()?, number()?);
        if length == 0 {
            return Ok(());
        }
        if start.checked_add(length).is_none_or(|end| end > SIZE) {
            bail!("It isn't a disk");
        }
        target.seek(SeekFrom::Start(start))?;
        if io::copy(&mut from.take(length), &mut target)? < length {
            bail!("It broke off");
        }
    }
}

/// The start and length of the next part from `position` on that isn't empty.
fn next_part(disk: &File, position: u64) -> io::Result<Option<(u64, u64)>> {
    let Some(start) = seek(disk, position, libc::SEEK_DATA)? else { return Ok(None) };
    let end = seek(disk, start, libc::SEEK_HOLE)?.map_or_else(|| disk.metadata().map(|data| data.len()), Ok)?;
    Ok(Some((start, end - start)))
}

/// Copies a file at once. Both share what neither has changed. It fails where the file system can't do that.
#[cfg(target_os = "macos")]
pub fn clone(from: &Path, to: &Path) -> io::Result<()> {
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

/// Copies a file at once. Both share what neither has changed. It fails where the file system can't do that.
#[cfg(target_os = "linux")]
pub fn clone(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    let (from, to) = (File::open(from)?, File::create(to)?);
    // SAFETY: both descriptors are open.
    match unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE as _, from.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// How many bytes only this file has, and none that shares them after [`clone`].
#[cfg(target_os = "macos")]
pub fn own_size(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    /// `ATTR_CMNEXT_PRIVATESIZE`, which is asked for in place of an attribute of forks with `FSOPT_ATTR_CMN_EXTENDED`.
    const PRIVATE_SIZE: u32 = 8;
    const EXTENDED: u32 = 0x20;

    #[repr(C, packed(4))]
    struct Answer {
        length: u32,
        size: i64,
    }

    // SAFETY: all zeros is none of the attributes.
    let mut wanted: libc::attrlist = unsafe { std::mem::zeroed() };
    wanted.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    wanted.forkattr = PRIVATE_SIZE;
    let mut answer = Answer { length: 0, size: 0 };
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path ends with a zero, and the system is told how large the answer may be.
    let result =
        unsafe { libc::getattrlist(path.as_ptr(), (&raw mut wanted).cast(), (&raw mut answer).cast(), size_of::<Answer>(), EXTENDED) };
    if result == 0 { Ok(answer.size.max(0) as u64) } else { Err(io::Error::last_os_error()) }
}

/// How many bytes only this file has, and none that shares them after [`clone`].
#[cfg(target_os = "linux")]
pub fn own_size(path: &Path) -> io::Result<u64> {
    use std::os::fd::AsRawFd;

    const LAST: u32 = 1;
    const SHARED: u32 = 0x2000;
    /// How many parts are asked for at once.
    const PARTS: usize = 256;

    /// `struct fiemap_extent`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Part {
        start: u64,
        place: u64,
        length: u64,
        unused: [u64; 2],
        flags: u32,
        also_unused: [u32; 3],
    }

    /// `struct fiemap`.
    #[repr(C)]
    struct Parts {
        start: u64,
        length: u64,
        flags: u32,
        found: u32,
        room: u32,
        unused: u32,
        parts: [Part; PARTS],
    }

    /// `FS_IOC_FIEMAP`.
    const FIND: u32 = 0xc020_660b;

    let file = File::open(path)?;
    let mut size = 0;
    let mut start = 0;
    loop {
        let room = PARTS as u32;
        let mut parts = Parts { start, length: u64::MAX - start, flags: 0, found: 0, room, unused: 0, parts: [Part::default(); PARTS] };
        // SAFETY: the descriptor is open, and the system is told how much room there is.
        if unsafe { libc::ioctl(file.as_raw_fd(), FIND as _, &raw mut parts) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let found = &parts.parts[..parts.found.min(room) as usize];
        size += found.iter().filter(|part| part.flags & SHARED == 0).map(|part| part.length).sum::<u64>();
        match found.last() {
            Some(last) if last.flags & LAST == 0 => start = last.start + last.length,
            _ => return Ok(size),
        }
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
