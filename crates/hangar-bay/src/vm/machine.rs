//! A virtual machine as `hangar-krun` runs it, in a folder that holds its files.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
pub use hangar_proto::AGENT;
use hangar_proto::{Shared, Start};
use nix::libc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Machines, programs};
use crate::agent::Agent;
pub use crate::process::{CONSOLE, become_process, delete, short_path};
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

/// A socket of a running machine, in its folder. It takes [`SUSPEND`], and answers once that is done with nothing, or else with what went wrong.
pub const CONTROL: &str = "control.sock";
pub const SUSPEND: &str = "suspend";

/// The folder with the memory of a machine that is suspended, which is there only once it is whole. The machine deletes it when it goes on.
pub const SUSPENDED: &str = "suspended";
/// The same while it is being written, and while it is being deleted.
pub const SUSPENDING: &str = "suspended.new";
const SET_ASIDE: &str = "suspended.old";

/// The program that the machine runs on where that has to be signed, and the one that suspended it, which so knows how to go on with it.
/// Another version may not.
pub const PROGRAM: &str = "hangar-krun";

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
        if let Err(error) = fs::remove_file(folder.join(PROGRAM))
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        // Left if the power failed.
        for memory in [SUSPENDING, SET_ASIDE] {
            delete(&folder.join(memory))?;
        }

        let mut program = self.krun()?;
        if cfg!(target_os = "macos") {
            // So that it is there to suspend the machine, however long that runs.
            let own = folder.join(PROGRAM);
            fs::hard_link(&program, &own).or_else(|_| fs::copy(&program, &own).map(drop))?;
            program = own;
        }
        // It isn't worth it to fail for this.
        let _ = self.delete_unused_programs();
        process::start(Command::new(program).arg(folder), folder)
    }

    /// Has a machine that is suspended go on. It is as it was made, whatever has changed since.
    pub(super) fn resume(&self, folder: &Path) -> Result<()> {
        // It is written by the version of Hangar that made the machine, whose files may be gone. The kernel is already in the machine's
        // memory, and is only looked for.
        let mut machine: Value = serde_json::from_slice(&fs::read(folder.join(DESCRIPTION))?)?;
        machine["kernel"] = serde_json::to_value(programs::kernel()?)?;
        machine["network"] = serde_json::to_value(self.gvproxy()?)?;
        fs::write(folder.join(DESCRIPTION), serde_json::to_vec_pretty(&machine)?)?;
        process::start(Command::new(folder.join(PROGRAM)).arg(folder), folder)
    }
}

/// Has the memory of a suspended machine never be used again, also if the power fails: what is on its disks changes from now on. It can
/// then be deleted from where this says.
pub fn set_aside(folder: &Path) -> io::Result<PathBuf> {
    let old = folder.join(SET_ASIDE);
    delete(&old)?;
    fs::rename(folder.join(SUSPENDED), &old)?;
    File::open(folder)?.sync_all()?;
    Ok(old)
}

/// Has a running machine be suspended, and waits until its process has ended.
pub(super) fn suspend(folder: &Path) -> Result<()> {
    let socket = process::short_path(folder)?.join(CONTROL);
    let mut socket = UnixStream::connect(socket).context("It was started by an earlier version of Hangar. Stop it, and start it again")?;
    writeln!(socket, "{SUSPEND}")?;
    let mut answer = String::new();
    socket.read_to_string(&mut answer)?;
    if !answer.is_empty() {
        bail!(answer);
    }
    while process::process(folder).is_some() {
        thread::sleep(Duration::from_millis(2));
    }
    if !folder.join(SUSPENDED).exists() {
        bail!("Its process ended: {}", process::problem(folder));
    }
    Ok(())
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
