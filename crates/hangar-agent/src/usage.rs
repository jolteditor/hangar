//! What the bay and its environments use of the computer.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use hangar_proto::{EnvironmentInfo, Reply, Usage};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::statvfs::statvfs;

use crate::{environment, images};

/// The control group of all that runs in the bay.
const BAY: &str = "/sys/fs/cgroup";

/// The time between answers, in milliseconds. The first comes sooner.
const PAUSE: u16 = 1000;
const FIRST_PAUSE: u16 = 300;

/// How long the space on the disk isn't added up again: this long, or this many times as long as it took.
const DISK_PAUSE: Duration = Duration::from_secs(30);
const DISK_PAUSES: u32 = 20;

#[derive(Clone, Default)]
struct Disk {
    bay: Option<u64>,
    environments: HashMap<String, u64>,
}

/// The processors' time that the bay and each environment have taken so far.
struct Taken {
    at: Instant,
    bay: Duration,
    environments: HashMap<String, Duration>,
}

/// Tells what is used, again and again until the connection that `input` belongs to ends.
pub fn watch(mut input: impl Read + AsFd, mut tell: impl FnMut(Usage, Vec<(EnvironmentInfo, Usage)>) -> Result<()>) -> Result<()> {
    let disk = Arc::new(Mutex::new(Disk::default()));
    let measured = disk.clone();
    // It ends with this process.
    thread::spawn(move || {
        loop {
            let start = Instant::now();
            measure(&measured);
            thread::sleep(DISK_PAUSE.max(start.elapsed() * DISK_PAUSES));
        }
    });

    let mut before = taken(&environment::list()?)?;
    let mut pause = FIRST_PAUSE;
    loop {
        let mut wait = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
        match poll(&mut wait, PollTimeout::from(pause)) {
            Ok(0) => {}
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
            // Nothing more is said on the connection, so this is its end.
            Ok(_) if !matches!(input.read(&mut [0; 64]), Ok(1..)) => return Ok(()),
            Ok(_) => continue,
        }
        pause = PAUSE;

        let environments = environment::list()?;
        let now = taken(&environments)?;
        let disk = disk.lock().unwrap().clone();
        let seconds = (now.at - before.at).as_secs_f64();
        let processors = |now: Duration, before: Duration| now.saturating_sub(before).as_secs_f64() / seconds;
        let usages = environments.into_iter().map(|environment| {
            let name = &environment.name;
            // One that wasn't there before has nothing to compare with.
            let time = now.environments.get(name).zip(before.environments.get(name));
            let usage = Usage {
                processors: time.map_or(0.0, |(now, before)| processors(*now, *before)),
                memory: memory(&environment::group_of_slice(name)).unwrap_or_default(),
                disk: disk.environments.get(name).copied(),
            };
            (environment, usage)
        });
        let usages = usages.collect();
        let bay = Usage { processors: processors(now.bay, before.bay), memory: memory_of_bay()?, disk: disk.bay };
        tell(bay, usages)?;
        before = now;
    }
}

/// What all in the bay uses at this moment.
pub fn used() -> Result<Reply> {
    Ok(Reply::Used { processor_time: processor_time()?, memory: memory_of_bay()?, disk: (!is_container()).then(on_disks) })
}

/// The processors' time that all in the bay has taken, in seconds.
fn processor_time() -> Result<f64> {
    Ok(time(Path::new(BAY)).context("The bay's control group doesn't tell its time")?.as_secs_f64())
}

fn taken(environments: &[EnvironmentInfo]) -> Result<Taken> {
    let of = |EnvironmentInfo { name, .. }: &EnvironmentInfo| Some((name.clone(), time(&environment::group_of_slice(name))?));
    Ok(Taken {
        at: Instant::now(),
        bay: Duration::from_secs_f64(processor_time()?),
        environments: environments.iter().filter_map(of).collect(),
    })
}

/// None if nothing runs in the group.
fn time(group: &Path) -> Option<Duration> {
    Some(Duration::from_micros(value(&fs::read_to_string(group.join("cpu.stat")).ok()?, "usage_usec")))
}

fn memory(group: &Path) -> Option<u64> {
    let all: u64 = fs::read_to_string(group.join("memory.current")).ok()?.trim().parse().ok()?;
    let parts = fs::read_to_string(group.join("memory.stat")).ok()?;
    let of_files = ["inactive_file", "active_file", "slab_reclaimable"].map(|part| value(&parts, part));
    Some(all.saturating_sub(of_files.iter().sum()))
}

fn memory_of_bay() -> Result<u64> {
    // A VM's topmost group has no such file.
    if let Some(memory) = memory(Path::new(BAY)) {
        return Ok(memory);
    }
    let memory = fs::read_to_string("/proc/meminfo")?;
    Ok(value(&memory, "MemTotal:").saturating_sub(value(&memory, "MemAvailable:")) << 10)
}

/// The number after the name, in a file that has one of each on a line.
fn value(text: &str, name: &str) -> u64 {
    let mut lines = text.lines().map(str::split_whitespace);
    lines.find_map(|mut line| (line.next() == Some(name)).then(|| line.next()?.parse().ok())?).unwrap_or_default()
}

/// What can't be read counts as nothing: files come and go as this looks at them.
fn measure(disk: &Mutex<Disk>) {
    let mounts = mounts();
    let mut own = images::of_one_environment().unwrap_or_default();
    for environment in environment::list().unwrap_or_default() {
        let mut places = own.remove(&environment.name).unwrap_or_default();
        places.push(environment::kept(&environment.name));
        let size = size(places, &mounts);
        disk.lock().unwrap().environments.insert(environment.name, size);
    }
    let bay = if is_container() { size(["/", "/home", environment::DATA].map(PathBuf::from).to_vec(), &mounts) } else { on_disks() };
    disk.lock().unwrap().bay = Some(bay);
}

/// Whether the bay is a container, which has no disks of its own. systemd makes this file in one.
fn is_container() -> bool {
    Path::new("/run/systemd/container").exists()
}

/// How much space what is kept of the bay's data takes, in bytes.
pub fn of_data() -> u64 {
    if is_container() { size(vec![environment::DATA.into()], &mounts()) } else { on_disks() }
}

/// How much is on a VM's disks.
fn on_disks() -> u64 {
    ["/", environment::DATA].iter().filter_map(|disk| statvfs(*disk).ok()).fold(0, |sum, disk| {
        // Their types depend on the processor.
        #[allow(clippy::unnecessary_cast)]
        let used = (disk.blocks() as u64 - disk.blocks_free() as u64) * disk.fragment_size() as u64;
        sum + used
    })
}

/// Where something is mounted in the bay. A folder that is shared with it can be on the same disk as the bay's own.
fn mounts() -> HashSet<PathBuf> {
    let text = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let paths = text.lines().filter_map(|line| line.split(' ').nth(4));
    // How the kernel writes characters that would end the word or line. The backslash comes last, as it starts the others.
    let plain = |path: &str| path.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\");
    paths.map(|path| plain(path).into()).collect()
}

/// The space that these take with all that is in them, but not what else is mounted there.
fn size(places: Vec<PathBuf>, mounts: &HashSet<PathBuf>) -> u64 {
    let mut size = 0;
    // Folders, and files with several names.
    let mut seen = HashSet::new();
    for place in places {
        let mut left = vec![place.clone()];
        while let Some(path) = left.pop() {
            if path != place && mounts.contains(&path) {
                continue;
            }
            let Ok(file) = fs::symlink_metadata(&path) else { continue };
            if (file.is_dir() || file.nlink() > 1) && !seen.insert((file.dev(), file.ino())) {
                continue;
            }
            size += file.blocks() * 512;
            if file.is_dir() {
                left.extend(fs::read_dir(path).into_iter().flatten().flatten().map(|entry| entry.path()));
            }
        }
    }
    size
}
