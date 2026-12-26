//! Docker's programs, which a bay downloads once.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};

use super::{Progress, complete};

const FOLDER: &str = "/var/lib/hangar/docker";

/// Changes with any of the versions below.
pub const VERSION: &str = "29.10.2-0.39.1-5.8.1";

struct Download {
    address: &'static str,
    /// Its SHA-256.
    hash: &'static str,
}

#[cfg(target_arch = "aarch64")]
const DOCKER: Download = Download {
    address: "https://download.docker.com/linux/static/stable/aarch64/docker-29.10.2.tgz",
    hash: "99b00c61e432feedd1c723fb95c9d8b639e7d46948d527346764f467611d205f",
};
#[cfg(target_arch = "aarch64")]
const BUILDX: Download = Download {
    address: "https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.linux-arm64",
    hash: "05c88e0f9152825e609a1cdb391faf14d5f94d23d071eaecb87bae69d98da8b8",
};
#[cfg(target_arch = "aarch64")]
const COMPOSE: Download = Download {
    address: "https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-linux-aarch64",
    hash: "e169103deb35aa6633a78eca0a2a0658275d573dd689a33c839c71badfa00cce",
};

#[cfg(target_arch = "x86_64")]
const DOCKER: Download = Download {
    address: "https://download.docker.com/linux/static/stable/x86_64/docker-29.10.2.tgz",
    hash: "6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9",
};
#[cfg(target_arch = "x86_64")]
const BUILDX: Download = Download {
    address: "https://github.com/docker/buildx/releases/download/v0.39.1/buildx-v0.39.1.linux-amd64",
    hash: "903090816da68f8bc1a2ff5346dd163a5adacfce4548d003c75df42cd47a9bf4",
};
#[cfg(target_arch = "x86_64")]
const COMPOSE: Download = Download {
    address: "https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-linux-x86_64",
    hash: "cf2713394ca63900da5d00e0be12045634cea93a504e1ab2f2ae24eed7f2d359",
};

/// The folder with `docker`, `dockerd` and what they need.
pub fn programs() -> PathBuf {
    folder(VERSION)
}

/// The same for any version.
pub fn folder(version: &str) -> PathBuf {
    Path::new(FOLDER).join(version).join("docker")
}

/// Deletes all versions but these and [`VERSION`].
pub fn remove_unused(used: &[String]) -> Result<()> {
    let versions = match fs::read_dir(FOLDER) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        versions => versions?,
    };
    for version in versions {
        let version = version?;
        let name = version.file_name();
        if name != VERSION && !used.iter().any(|used| name == used.as_str()) {
            fs::remove_dir_all(version.path())?;
        }
    }
    Ok(())
}

/// Puts them into the bay unless they are there.
pub fn install(progress: Progress) -> Result<()> {
    let folder = Path::new(FOLDER).join(VERSION);
    if !folder.exists() {
        progress("Downloading Docker, once for this bay")?;
        let new = Path::new(FOLDER).join("new");
        let _ = fs::remove_dir_all(&new);
        fs::create_dir_all(new.join("plugins"))?;
        let archive = new.join("docker.tgz");
        std::thread::scope(|scope| {
            let downloads =
                [(DOCKER, archive.clone()), (BUILDX, new.join("plugins/docker-buildx")), (COMPOSE, new.join("plugins/docker-compose"))];
            let threads = downloads.map(|(from, to)| scope.spawn(move || download(&from, &to)));
            threads.into_iter().try_for_each(|thread| thread.join().unwrap_or_else(|_| bail!("A download failed")))
        })?;
        complete(
            Command::new("tar")
                .arg("--extract")
                .arg("--gzip")
                .arg("--no-same-owner")
                .arg("--directory")
                .arg(&new)
                .arg("--file")
                .arg(&archive),
        )?;
        fs::remove_file(archive)?;
        fs::rename(new, &folder)?;
    }
    link("/usr/local/bin/docker", &programs().join("docker"))?;
    for plugin in ["docker-buildx", "docker-compose"] {
        link(&format!("/usr/local/lib/docker/cli-plugins/{plugin}"), &folder.join("plugins").join(plugin))?;
    }
    Ok(())
}

fn download(from: &Download, to: &Path) -> Result<()> {
    complete(
        Command::new("curl")
            .args(["--fail", "--silent", "--show-error", "--location", "--retry", "3", "--output"])
            .arg(to)
            .arg(from.address),
    )?;
    let hash: String = Sha256::digest(fs::read(to)?).iter().map(|byte| format!("{byte:02x}")).collect();
    if hash != from.hash {
        bail!("{} isn't what was expected: its SHA-256 is {hash}", from.address);
    }
    Ok(fs::set_permissions(to, fs::Permissions::from_mode(0o755))?)
}

/// Unless the person has put their own there.
fn link(from: &str, to: &Path) -> Result<()> {
    let from = Path::new(from);
    match fs::read_link(from) {
        Ok(current) if current == to => return Ok(()),
        Ok(current) if current.starts_with(FOLDER) => fs::remove_file(from)?,
        _ if fs::symlink_metadata(from).is_ok() => return Ok(()),
        _ => fs::create_dir_all(from.parent().unwrap_or(Path::new("/")))?,
    }
    Ok(symlink(to, from)?)
}
