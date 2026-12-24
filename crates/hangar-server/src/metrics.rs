//! What a company's own monitoring reads, in the format of Prometheus.

use std::fmt::{Display, Write as _};

use hangar_types::BayStatus;

use crate::error::Result;
use crate::web::App;

/// The format's type.
pub const TYPE: &str = "text/plain; version=0.0.4";

/// All values of one name.
struct Metric {
    text: String,
    name: &'static str,
}

impl Metric {
    /// `kind` is `gauge`, or `counter` for what only grows.
    fn new(name: &'static str, kind: &str, help: &str) -> Self {
        Self { text: format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"), name }
    }

    fn add(&mut self, labels: &[(&str, &str)], value: impl Display) {
        let labels: Vec<_> = labels.iter().map(|(label, text)| format!("{label}=\"{}\"", escape(text))).collect();
        let _ = writeln!(self.text, "{}{{{}}} {value}", self.name, labels.join(","));
    }
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

pub async fn read(app: &App) -> Result<String> {
    let gauge = |name, help| Metric::new(name, "gauge", help);
    let bays = app.bays.measured().await?;

    let mut connected = gauge("hangar_host_connected", "Whether the host is connected.");
    let mut open = gauge("hangar_host_open", "Whether the host gets new bays.");
    let mut memory = gauge("hangar_host_memory_bytes", "The memory that the host has for bays.");
    let mut promised = gauge("hangar_host_promised_memory_bytes", "The memory that bays on the host may take together.");
    let mut processors = gauge("hangar_host_processors", "The processors that the host has.");
    for host in app.hosts.list(|id| app.bays.is_connected(id)).await? {
        let labels = [("host", host.name.as_str())];
        connected.add(&labels, u8::from(host.is_connected));
        open.add(&labels, u8::from(host.is_open));
        if let Some(bytes) = host.memory {
            memory.add(&labels, bytes);
        }
        if let Some(count) = host.processors {
            processors.add(&labels, count);
        }
        promised.add(&labels, bays.iter().filter(|(bay, ..)| bay.host == host.name).map(|(_, size, _)| size.memory).sum::<u64>());
    }
    let mut all = vec![connected, open, memory, promised, processors];

    let mut running = gauge("hangar_bay_running", "Whether the bay runs.");
    let mut most_memory = gauge("hangar_bay_memory_limit_bytes", "The most memory that the bay may take.");
    let mut most_processors = gauge("hangar_bay_processors", "The processors that the bay has.");
    let mut most_disk = gauge("hangar_bay_disk_limit_bytes", "The most bytes that the bay's files may take.");
    let mut memory = gauge("hangar_bay_memory_bytes", "The memory that the bay uses, without what it only keeps of files.");
    let mut disk = gauge("hangar_bay_disk_bytes", "The bytes that are on the bay's disks.");
    let mut time = Metric::new("hangar_bay_processor_seconds_total", "counter", "The processors' time that the bay has taken.");
    let mut backup = gauge("hangar_bay_backup_timestamp_seconds", "When the last backup of the bay was made.");
    for (owned, size, used) in &bays {
        let labels = [("owner", owned.owner.as_str()), ("bay", &owned.bay.name), ("host", &owned.host)];
        running.add(&labels, u8::from(owned.bay.status == BayStatus::Running));
        most_memory.add(&labels, size.memory);
        most_processors.add(&labels, size.processors);
        if let Some(bytes) = size.disk {
            most_disk.add(&labels, bytes);
        }
        if let Some(seconds) = owned.backup {
            backup.add(&labels, seconds);
        }
        let Some(used) = used else { continue };
        memory.add(&labels, used.memory);
        time.add(&labels, used.processor_time);
        if let Some(bytes) = used.disk {
            disk.add(&labels, bytes);
        }
    }
    all.extend([running, most_memory, most_processors, most_disk, memory, disk, time, backup]);
    Ok(all.into_iter().map(|metric| metric.text).collect())
}
