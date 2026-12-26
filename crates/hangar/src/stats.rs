//! What bays and environments use of the computer that they are on: `hangar stats`.

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Args;
use hangar_bay::{Follow, Found, Status};
use hangar_types::{BayStats, EnvironmentStats, EnvironmentStatus, Usage};

use crate::bays::{print_table, watch};
use crate::location::Location;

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

pub fn run(options: Options, location: &Location) -> Result<ExitCode> {
    if options.watch {
        watch(location, Follow::Usage, |found| found.into_iter().map(stats).collect::<Vec<_>>())?;
        return Ok(ExitCode::SUCCESS);
    }
    let start = Instant::now();
    location.watch(Follow::Usage, |found| {
        // The environments' come first.
        let waits = found.iter().any(|bay| bay.usage.is_some_and(|usage| usage.disk.is_none()));
        if waits && start.elapsed() < TIME_FOR_DISK {
            return Ok(ControlFlow::Continue(()));
        }
        let found: Vec<_> = found.into_iter().map(stats).collect();
        if options.json {
            println!("{}", serde_json::to_string(&found)?);
        } else {
            print(&found);
        }
        Ok(ControlFlow::Break(()))
    })?;
    Ok(ExitCode::SUCCESS)
}

fn stats(Found { bay, usage, environments }: Found) -> BayStats {
    let environments = environments.into_iter().map(|(environment, usage)| EnvironmentStats {
        name: environment.name,
        status: environment.status,
        usage: usage.map(rounded),
    });
    BayStats { name: bay.name, status: bay.status, usage: usage.map(rounded), environments: environments.collect() }
}

fn rounded(usage: Usage) -> Usage {
    Usage { processors: (usage.processors * 1000.0).round() / 1000.0, ..usage }
}

fn print(bays: &[BayStats]) {
    let mut rows = vec![];
    for bay in bays {
        let status = match bay.status {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Unavailable => "unavailable",
            Status::Suspended => "suspended",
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

pub fn size(bytes: u64) -> String {
    match bytes as f64 / f64::from(1 << 20) {
        megabytes if megabytes < 1000.0 => format!("{megabytes:.0}M"),
        megabytes => format!("{:.1}G", megabytes / 1024.0),
    }
}
