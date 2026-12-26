//! Deletes what environments can do without: what can be built or downloaded again.

use std::fs;
use std::io::ErrorKind;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use hangar_proto::{Change, EnvironmentInfo, EnvironmentStatus};
use serde_json::Value;

use super::{OWN, Progress, change, docker_folder, docker_version, kept, list, lock, programs, remove_unused_dockers, spawn, start};
use crate::images;
use crate::program::Group;

/// Deletes the build caches and the images without a name, or all images that no container uses. Says which environments it left out.
pub fn clean(all_images: bool, progress: Progress) -> Result<Vec<String>> {
    let mut left_out = vec![];
    for EnvironmentInfo { name, status, .. } in list()? {
        if !kept(&name).join("docker").exists() {
            continue;
        }
        let was_stopped = status == EnvironmentStatus::Stopped;
        if status == EnvironmentStatus::Frozen || was_stopped && has_containers_that_start(&name)? {
            left_out.push(name);
            continue;
        }
        progress(&format!("Cleaning the environment {name}"))?;
        if was_stopped {
            start(&name, progress)?;
        }
        let result = clean_one(&name, all_images);
        // Someone may have begun to use it.
        if was_stopped && Group::new(programs(&name)).is_empty() && docker(&name, &["ps", "--quiet"])?.is_empty() {
            change(&name, Change::Stop, progress)?;
        }
        result.with_context(|| format!("Couldn't clean the environment {name}"))?;
    }
    let _lock = lock()?;
    remove_unused_dockers()?;
    if !list()?.is_empty() {
        images::wait_for_deletion()?;
    }
    Ok(left_out)
}

fn clean_one(name: &str, all_images: bool) -> Result<()> {
    docker(name, if all_images { &["image", "prune", "--force", "--all"] } else { &["image", "prune", "--force"] })?;
    docker(name, &["builder", "prune", "--force", "--all"]).map(drop)
}

/// Whether some would run as soon as the environment's Docker does.
fn has_containers_that_start(name: &str) -> Result<bool> {
    let containers = match fs::read_dir(kept(name).join("docker/containers")) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        containers => containers?,
    };
    for container in containers {
        // It has none if it was being made or deleted when Docker ended.
        let Ok(settings) = fs::read(container?.path().join("hostconfig.json")) else { continue };
        let settings: Value = serde_json::from_slice(&settings).unwrap_or_default();
        if !matches!(settings["RestartPolicy"]["Name"].as_str(), Some("" | "no")) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs `docker` in the environment, and gives what it writes.
fn docker(name: &str, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new(docker_folder(&docker_version(name)).join("docker"));
    command.args(["--host", &format!("unix://{OWN}/docker.sock")]).args(arguments);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = spawn(name, command, None)?.wait_with_output()?;
    if !output.status.success() {
        bail!("docker: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
