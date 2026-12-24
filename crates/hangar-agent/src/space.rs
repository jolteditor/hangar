//! Keeps a VM bay within the space that it may take on the computer. Its disks seem to be larger, as they take only what is on them, and
//! they share that space. What is beyond it, the file systems hold back, so that programs learn in the usual way that there is no more.

use std::convert::Infallible;
use std::fs;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use nix::sys::statvfs::statvfs;

use crate::boot::SYSTEM;

/// The disks and where they are, at first and once the system runs.
pub const AT_FIRST: [(&str, &str); 2] = [("vda", SYSTEM), ("vdb", "/data")];
const LATER: [(&str, &str); 2] = [("vda", "/"), ("vdb", "/var/lib/hangar")];

/// More than programs write in a second. What one writes to a disk, the other may no longer have, which it learns after a pause. So that
/// is shorter the less space there is.
const SPEED: u64 = 8 << 30;
const SHORTEST_PAUSE: Duration = Duration::from_millis(50);
const LONGEST_PAUSE: Duration = Duration::from_secs(2);

/// Holds back what is beyond the limit, in bytes. The answer is how much is left.
pub fn hold_back(limit: u64, disks: [(&str, &str); 2]) -> Result<u64> {
    let mut found = vec![];
    let mut used = 0;
    for (name, path) in disks {
        let space = statvfs(path).with_context(|| format!("Couldn't look at the disk {name}"))?;
        let (block, free) = (space.fragment_size() as u64, space.blocks_free() as u64);
        used += (space.blocks() as u64 - free) * block;
        found.push((name, block, free));
    }
    let left = limit.saturating_sub(used);
    for (name, block, free) in found {
        let held = free.saturating_sub(left / block);
        fs::write(format!("/sys/fs/ext4/{name}/reserved_clusters"), held.to_string())
            .with_context(|| format!("Couldn't limit the disk {name}"))?;
    }
    Ok(left)
}

/// Goes on doing so.
pub fn keep(limit: u64) -> Result<Infallible> {
    loop {
        let left = hold_back(limit, LATER)?;
        thread::sleep(Duration::from_secs_f64(left as f64 / SPEED as f64).clamp(SHORTEST_PAUSE, LONGEST_PAUSE));
    }
}
