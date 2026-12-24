//! A virtual machine as `hangar-krun` runs it, in a folder that holds its files.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use anyhow::{Context as _, Result};
pub use hangar_proto::AGENT;
use hangar_proto::{Shared, Start};
use nix::libc;
use serde::{Deserialize, Serialize};

use super::{Machines, programs};
use crate::agent::Agent;
pub use crate::process::{CONSOLE, become_process, short_path};
use crate::{Size, process};

/// What `hangar-krun` is given. The files are in its folder unless they have a longer path.
#[derive(Debug, Deserialize, Serialize)]
pub struct Machine {
    pub kernel: PathBuf,
    pub kernel_options: String,
    pub processors: u8,
    /// In MiB.
    pub memory: u32,
    /// Raw images, in the order in which the machine has them.
    pub disks: Vec<PathBuf>,
    /// `gvproxy`, which connects the machine to the network.
    pub network: PathBuf,
    /// Folders of this computer that the machine has too, in the order of their tags.
    pub shared: Vec<Shared>,
    /// The user and group that all files in them belong to in the machine. Here they belong to who runs it.
    pub owner: u32,
}

/// The description of the machine: a [`Machine`].
pub const DESCRIPTION: &str = "machine.json";

/// The disks of a template: a system, and what is kept when a bay gets another system.
pub const SYSTEM: &str = "system.img";
pub const DATA: &str = "data.img";

/// What the kernel starts with: a cpio archive that holds the agent.
pub const START: &str = "start.cpio";

/// The machine's address in its own network, and the address of that network's router and DNS server.
pub const ADDRESS: &str = "192.168.127.2";
pub const GATEWAY: &str = "192.168.127.1";
const NETWORK_MASK: &str = "255.255.255.0";

/// The most processors that Hangar's kernel can use.
const MAX_PROCESSORS: usize = 64;

impl Machines {
    /// Starts a machine. Its disks have to be in the folder.
    pub(super) fn start(&self, folder: &Path, start: &Start, agent: &Agent, size: Size, disks: &[String]) -> Result<()> {
        let (memory, processors) = size.resolve()?;
        let (shared, owner) = match start {
            Start::Boot(boot) => (boot.shared.clone(), boot.user.id),
            Start::Install => (vec![], 0),
        };
        let machine = Machine {
            kernel: programs::kernel()?,
            kernel_options: kernel_options(),
            processors,
            memory: (memory >> 20).try_into().context("That is too much memory")?,
            disks: disks.iter().map(PathBuf::from).collect(),
            network: self.gvproxy()?,
            shared,
            owner,
        };
        fs::write(folder.join(DESCRIPTION), serde_json::to_vec_pretty(&machine)?)?;
        write_start(&folder.join(START), start, agent).context("Couldn't write what the machine starts with")?;

        process::start(Command::new(self.krun()?).arg(folder), folder)
    }
}

fn kernel_options() -> String {
    [
        "console=hvc0 quiet panic=-1",
        // The kernel sets the address itself, whatever the system's network manager is.
        &format!("ip={ADDRESS}::{GATEWAY}:{NETWORK_MASK}::eth0:off dummy.numdummies=0"),
        // Protecting the programs in a bay from each other isn't worth the time that it takes.
        "mitigations=off",
        // The console is a file. Nobody can sign in there, or answer systemd's questions about it.
        "systemd.getty_auto=no systemd.tty.term.console=dumb systemd.tty.rows.console=50 systemd.tty.columns.console=200",
        // Drops what was read from files and not used for minutes, so that this computer gets the memory back. By default that
        // is done only when memory is short. Looking twice a second is enough, and takes 0.4% of one processor.
        "damon_reclaim.enabled=Y damon_reclaim.min_age=120000000 damon_reclaim.skip_anon=Y damon_reclaim.sample_interval=500000 \
         damon_reclaim.aggr_interval=10000000 damon_reclaim.wmarks_high=1000 damon_reclaim.wmarks_mid=1000 damon_reclaim.wmarks_low=0",
    ]
    .join(" ")
}

/// This computer's memory, in bytes, and how many processors a machine can have on it.
pub fn computer() -> Result<(u64, u8)> {
    // SAFETY: only system calls.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    Ok((pages.max(0) as u64 * size.max(0) as u64, thread::available_parallelism()?.get().min(MAX_PROCESSORS) as u8))
}

/// Writes the archive that the kernel makes its first files of, in cpio's `newc` format.
fn write_start(path: &Path, start: &Start, agent: &Agent) -> Result<()> {
    let mut file = io::BufWriter::new(File::create(path)?);
    let start = serde_json::to_vec(start)?;
    // The last one marks the end.
    let entries: [(&str, usize, [usize; 2], &[u8]); 5] = [
        ("init", 0o100755, [0, 0], &agent.program),
        ("start.json", 0o100600, [0, 0], &start),
        ("dev", 0o040755, [0, 0], &[]),
        // A program that starts without open files, as when there is no console yet, opens this in their place.
        ("dev/null", 0o020666, [1, 3], &[]),
        ("TRAILER!!!", 0, [0, 0], &[]),
    ];
    for (number, (name, mode, [major, minor], contents)) in entries.into_iter().enumerate() {
        let name = format!("{name}\0");
        let fields = [number + 1, mode, 0, 0, 1, 0, contents.len(), 0, 0, major, minor, name.len(), 0];
        let fields: String = fields.iter().map(|field| format!("{field:08X}")).collect();
        let head = format!("070701{fields}{name}");
        file.write_all(head.as_bytes())?;
        file.write_all(&[0; 4][..head.len().next_multiple_of(4) - head.len()])?;
        file.write_all(contents)?;
        file.write_all(&[0; 4][..contents.len().next_multiple_of(4) - contents.len()])?;
    }
    Ok(file.flush()?)
}
