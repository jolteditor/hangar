//! What bays and environments use of this computer: `hangar stats`.

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Args;
use hangar_bay::{Bays, Follow, Found, Status};
use hangar_proto::{EnvironmentStatus, Usage};
use serde::Serialize;

use crate::bays::{print_table, watch};

/// How long to wait for the space on the disk, which takes the longer the more files there are.
const TIME_FOR_DISK: Duration = Duration::from_secs(5);

#[derive(Args)]
pub struct Options {
    /// Write JSON, for programs
    #[arg(long)]
    json: bool,
    /// Go on, and write it all again on a line of its own every second or so
    #[arg(long, requires = "json")]
    watch: bool,
}

/// A bay as programs read it. The format is stable.
#[derive(Serialize)]
struct ListedBay {
    name: String,
    status: Status,
    /// None unless the bay runs.
    usage: Option<Usage>,
    environments: Vec<ListedEnvironment>,
}

#[derive(Serialize)]
struct ListedEnvironment {
    name: String,
    status: EnvironmentStatus,
    /// None unless the bay runs.
    usage: Option<Usage>,
}

pub fn run(options: Options) -> Result<ExitCode> {
    let bays = Bays::open()?;
    if options.watch {
        watch(&bays, Follow::Usage, |found| Ok(found.into_iter().map(listed).collect::<Vec<_>>()))?;
        return Ok(ExitCode::SUCCESS);
    }
    let start = Instant::now();
    bays.watch(Follow::Usage, |found| {
        // The environments' come first.
        let waits = found.iter().any(|bay| bay.usage.is_some_and(|usage| usage.disk.is_none()));
        if waits && start.elapsed() < TIME_FOR_DISK {
            return Ok(ControlFlow::Continue(()));
        }
        let found: Vec<_> = found.into_iter().map(listed).collect();
        if options.json {
            println!("{}", serde_json::to_string(&found)?);
        } else {
            print(&found);
        }
        Ok(ControlFlow::Break(()))
    })?;
    Ok(ExitCode::SUCCESS)
}

fn listed(Found { settings, status, usage, environments }: Found) -> ListedBay {
    let environments = environments.into_iter().map(|(environment, usage)| ListedEnvironment {
        name: environment.name,
        status: environment.status,
        usage: usage.map(rounded),
    });
    ListedBay { name: settings.name, status, usage: usage.map(rounded), environments: environments.collect() }
}

fn rounded(usage: Usage) -> Usage {
    Usage { processors: (usage.processors * 1000.0).round() / 1000.0, ..usage }
}

fn print(bays: &[ListedBay]) {
    let mut rows = vec![];
    for bay in bays {
        let status = match bay.status {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
        };
        rows.push(row(bay.name.clone(), status, bay.usage));
        for environment in &bay.environments {
            let status = match environment.status {
                EnvironmentStatus::Running => "running",
                EnvironmentStatus::Frozen => "frozen",
                EnvironmentStatus::Stopped => "stopped",
            };
            rows.push(row(format!("  {}", environment.name), status, environment.usage));
        }
    }
    print_table(["NAME", "STATUS", "CPUS", "MEMORY", "DISK"], rows);
}

fn row(name: String, status: &str, usage: Option<Usage>) -> [String; 5] {
    let unknown = || "-".to_owned();
    [
        name,
        status.to_owned(),
        usage.map_or_else(unknown, |usage| format!("{:.2}", usage.processors)),
        usage.map_or_else(unknown, |usage| size(usage.memory)),
        usage.and_then(|usage| usage.disk).map_or_else(unknown, size),
    ]
}

fn size(bytes: u64) -> String {
    match bytes as f64 / f64::from(1 << 20) {
        megabytes if megabytes < 1000.0 => format!("{megabytes:.0}M"),
        megabytes => format!("{:.1}G", megabytes / 1024.0),
    }
}
