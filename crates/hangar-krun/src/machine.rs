use std::convert::Infallible;
use std::fs::{self, File};
use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread;

use anyhow::{Context as _, Result};
use hangar_bay::machine::{AGENT, CONSOLE, CONTROL, DESCRIPTION, Machine, START, SUSPENDED, become_process, delete, set_aside, short_path};
use hangar_proto::{AGENT_PORT, shared_tag};
use krun::{
    BalloonDevice, BlockDevice, ConsoleDevice, DeviceManager as _, DiskFormat, FreePageReportingMode, FsDevice, KernelFormat,
    MmioDeviceManager, NetDevice, NetFlags, Payload, PermissionSemantics, RngDevice, SyncMode, TermSize, TsiFlags, VmmBuilder, VsockDevice,
};
use nix::sys::resource::{Resource, getrlimit, setrlimit};

use crate::{control, network};

/// Its number among the ends of vsock connections. The host is 2.
const MACHINE_ID: u64 = 3;

/// The kernel's file, as libkrun loads one.
const KERNEL: KernelFormat = if cfg!(target_arch = "x86_64") { KernelFormat::Elf } else { KernelFormat::Raw };

/// How many files a program may have open. macOS doesn't take a higher number.
const MAX_FILES: u64 = if cfg!(target_os = "macos") { 10240 } else { u64::MAX };

/// How many of a disk's requests this process works on at once, one for each processor of the machine up to this. With more, a disk
/// is slower.
const MAX_DISK_QUEUES: usize = 4;

/// How long the machine doesn't ask again what a shared folder has, in milliseconds. What is changed here shows only then, so it
/// is less than starting a program takes. With no such time, `git add` takes five times as long, and with more it's hardly quicker.
const SHARED_CACHE: u32 = 20;

pub fn run() -> Result<Infallible> {
    env_logger::Builder::new().filter_level(log::LevelFilter::Warn).parse_env("HANGAR_KRUN_LOG").init();
    let folder = std::env::args_os().nth(1).context("hangar-krun is started by the hangar command")?;
    std::env::set_current_dir(&folder).with_context(|| format!("Couldn't open {}", Path::new(&folder).display()))?;
    become_process()?;
    // So that it outlives the terminal it is started from. It fails if that is so already.
    let _ = nix::unistd::setsid();
    // Each connection to the agent takes one, and on Linux each file in a shared folder that the machine knows of.
    let (_, most) = getrlimit(Resource::RLIMIT_NOFILE)?;
    setrlimit(Resource::RLIMIT_NOFILE, most.min(MAX_FILES), most)?;

    let machine: Machine = serde_json::from_slice(&fs::read(DESCRIPTION)?)?;
    for socket in [AGENT, CONTROL, network::SOCKET] {
        // An earlier machine's.
        let _ = fs::remove_file(socket);
    }
    // Both programs want whole paths of sockets, for which there is a limit.
    let folder = short_path(Path::new(&folder))?;
    network::start(&machine.network, &folder)?;

    let console = File::create(CONSOLE)?;
    let mut devices = MmioDeviceManager::new();
    let mut builder = ConsoleDevice::builder();
    builder.add_inout_port("console", None, Some(console.as_fd()), Some(&TermSize { cols: 200, rows: 50 }))?;
    devices.add(builder.build()?);

    for (index, disk) in machine.disks.iter().enumerate() {
        let mut device = BlockDevice::new(&format!("disk{index}"), disk, DiskFormat::Raw)?;
        // What the machine has written survives a crash of it or of this process. When the computer loses power, the last
        // seconds may be lost, as for any program on it.
        device.set_sync_mode(SyncMode::Relaxed);
        device.set_num_queues(usize::from(machine.processors).min(MAX_DISK_QUEUES));
        devices.add(device);
    }

    // The machine has a network of its own, rather than libkrun making its connections here (TSI).
    let mut vsock = VsockDevice::new(MACHINE_ID, TsiFlags::empty())?;
    vsock.add_unix_port(AGENT_PORT, &folder.join(AGENT), true);
    devices.add(vsock);
    devices.add(NetDevice::new_unixgram_path("network", &folder.join(network::SOCKET), network::HARDWARE_ADDRESS, 0, NetFlags::VFKIT)?);

    for (number, shared) in machine.shared.iter().enumerate() {
        let make = if shared.read_only { FsDevice::new_read_only } else { FsDevice::new };
        let mut device = make(&shared_tag(number), Path::new(&shared.folder))?;
        device.set_permission_semantics(PermissionSemantics::LinuxSimplifiedFixedOwner)?;
        device.set_fixed_owner(machine.owner, machine.owner)?;
        device.set_cache_timeouts(SHARED_CACHE, SHARED_CACHE)?;
        devices.add(device);
    }

    let mut balloon = BalloonDevice::new()?;
    // Otherwise a Mac doesn't get back memory that the machine has used and freed.
    balloon.set_free_page_reporting_mode(FreePageReportingMode::Replace);
    devices.add(balloon);
    devices.add(RngDevice::new()?);

    let payload = Payload::load_external(&machine.kernel, KERNEL, Some(Path::new(START)), &machine.kernel_options)
        .with_context(|| format!("Couldn't load the kernel {}", machine.kernel.display()))?;
    let mut vmm = VmmBuilder::new();
    vmm.vcpus(machine.processors)?.ram_mib(machine.memory)?.payload(payload).devices(devices);
    if cfg!(target_os = "linux") {
        // Much quicker, on hosts that give them only to who asks.
        vmm.transparent_huge_pages(true)?;
    }
    if cfg!(target_arch = "x86_64") {
        vmm.acpi(true)?;
    }
    let is_suspended = Path::new(SUSPENDED).exists();
    if is_suspended {
        vmm.restore(Path::new(SUSPENDED))?;
    }
    let vmm = vmm.build().context("Couldn't make the virtual machine")?;
    if is_suspended {
        let memory = set_aside(Path::new("."))?;
        thread::spawn(move || delete(&memory));
    }
    control::serve(UnixListener::bind(folder.join(CONTROL))?, vmm.handle()?, machine.disks);
    match vmm.run_and_exit()? {}
}
