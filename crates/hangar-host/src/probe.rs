//! Checks from inside that a bay's process can't reach what it isn't to.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_bay::Type;

/// Where clouds tell a machine about itself, and give it keys.
const METADATA: &str = "169.254.169.254:80";

/// How long a cluster may take to apply its policies to a new pod.
const TIME_TO_CLOSE: Duration = Duration::from_secs(20);

const PAUSE: Duration = Duration::from_millis(200);

fn is_open(address: SocketAddr) -> bool {
    TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
}

/// In a unit of systemd: nothing is reached at this address, where something listens.
pub fn machine(address: SocketAddr) -> Result<()> {
    if is_open(address) {
        bail!("{address} can be connected to");
    }
    if TcpListener::bind("0.0.0.0:0").is_ok() {
        bail!("ports can be listened on");
    }
    Ok(())
}

/// Checks that this pod can run bays of a kind. If not, it says what to change.
pub fn can_run(bay_type: Type) -> Result<()> {
    match bay_type {
        Type::Vm => devices(),
        Type::Container => containers(),
    }
}

/// Whoever is `root` in a container is so in the pod, so that may not be the node's.
fn containers() -> Result<()> {
    let users = fs::read_to_string("/proc/self/uid_map")?;
    if users.split_whitespace().nth(1) == Some("0") {
        bail!("The pod has no user namespace of its own, so a container isn't safe in it. Its node doesn't support hostUsers: false");
    }
    let group = Path::new("/sys/fs/cgroup/host");
    if let Err(error) = fs::create_dir_all(group) {
        bail!("The pod can't make control groups: {error}. The runtime class for containers needs cgroup_writable = true in containerd");
    }
    Ok(())
}

fn devices() -> Result<()> {
    let device = "/dev/kvm";
    let Err(error) = File::options().read(true).write(true).open(device) else { return Ok(()) };
    match fs::metadata(device) {
        Ok(data) if error.kind() == ErrorKind::PermissionDenied => {
            bail!(
                "The pod may not use {device}, which belongs to the group {} on its node. Add that to kvm.groups in the chart",
                data.gid()
            )
        }
        _ => bail!("The pod has no {device}: {error}"),
    }
}

/// In a pod: neither the cluster's API nor the cloud's metadata is reached.
pub fn pod() -> Result<()> {
    let set = |name: &str| std::env::var(name).with_context(|| format!("This is no pod: {name} isn't set"));
    let (host, port) = (set("KUBERNETES_SERVICE_HOST")?, set("KUBERNETES_SERVICE_PORT")?);
    let api = SocketAddr::new(host.parse()?, port.parse()?);
    let start = Instant::now();
    loop {
        let Some(open) = [api, METADATA.parse()?].into_iter().find(|address| is_open(*address)) else { return Ok(()) };
        if start.elapsed() > TIME_TO_CLOSE {
            bail!(
                "Bays aren't kept from the cluster's network: {open} can be connected to. The cluster has to enforce network policies. To \
                 do without, set networkPolicy.check to false in the chart"
            );
        }
        thread::sleep(PAUSE);
    }
}
