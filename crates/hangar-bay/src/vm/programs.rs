//! What a machine runs on: Hangar's kernel and `hangar-krun`, and `gvproxy`, which is downloaded.

use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};

use super::Machines;
use crate::registry;
use crate::templates::{TIME_TO_KEEP, Templates};
use crate::{agent, short_hash};

const GVPROXY_VERSION: &str = "0.9.1";

/// The files of that release, and their hashes.
const GVPROXY: [(&str, &str, &str, &str); 4] = [
    ("macos", "aarch64", "darwin", "25d14c07b1aa04a99ceca014be7fb723be045a8884320b59e5b14dbe58e1eff3"),
    ("macos", "x86_64", "darwin", "25d14c07b1aa04a99ceca014be7fb723be045a8884320b59e5b14dbe58e1eff3"),
    ("linux", "aarch64", "linux-arm64", "f5aa87a85f24d644b9533db705d874409d4ac4729e3d28e9f3c17928ab816300"),
    ("linux", "x86_64", "linux-amd64", "57130c0ca7f7d26e6980a8065afb097b7081bda81f866c87357b3eb614b8b4e3"),
];

pub fn kernel() -> Result<PathBuf> {
    let architecture = std::env::consts::ARCH;
    agent::find(
        &format!("hangar-kernel-{architecture}"),
        |target, _| target.join("kernel").join(architecture).join("kernel"),
        &format!("kernel/build.sh {architecture}"),
    )
}

impl Machines {
    /// `hangar-krun`, which on a Mac is a copy that is signed as having to do with virtual machines. Without that, macOS
    /// doesn't let it. Each build has its own copy, as machines run on them.
    pub(super) fn krun(&self) -> Result<PathBuf> {
        let built = agent::find("hangar-krun", |target, profile| target.join(profile).join("hangar-krun"), "cargo build -p hangar-krun")?;
        if !cfg!(target_os = "macos") {
            return Ok(built);
        }
        let program = fs::read(&built)?;
        let signed = self.programs.join(format!("hangar-krun-{}", short_hash(&program)));
        if signed.exists() {
            touch(&signed);
            return Ok(signed);
        }
        fs::create_dir_all(&self.programs)?;
        let folder = tempfile::tempdir_in(&self.programs)?;
        let (new, entitlements) = (folder.path().join("hangar-krun"), folder.path().join("entitlements"));
        fs::write(&new, &program)?;
        fs::set_permissions(&new, Permissions::from_mode(0o755))?;
        fs::write(&entitlements, include_str!("hypervisor.entitlements"))?;
        let output = Command::new("codesign").args(["--force", "--sign", "-", "--entitlements"]).args([&entitlements, &new]).output()?;
        if !output.status.success() {
            bail!("Couldn't sign hangar-krun: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        fs::rename(new, &signed)?;
        Ok(signed)
    }

    /// Deletes the programs of earlier versions of Hangar that no machine was started with for long.
    pub(super) fn delete_unused_programs(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.programs)? {
            let entry = entry?;
            let data = entry.metadata()?;
            // The time of a file may be ahead.
            if data.is_file() && data.modified()?.elapsed().is_ok_and(|unused| unused > TIME_TO_KEEP) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Where `gvproxy` is, once it has been downloaded. It may also be beside this program.
    pub(super) fn gvproxy(&self) -> Result<PathBuf> {
        let name = format!("gvproxy-{GVPROXY_VERSION}");
        let beside = agent::program()?.with_file_name(&name);
        let path = self.programs.join(&name);
        if let Some(path) = [beside, path.clone()].into_iter().find(|path| path.exists()) {
            touch(&path);
            return Ok(path);
        }
        let (system, architecture) = (std::env::consts::OS, std::env::consts::ARCH);
        let build = GVPROXY.iter().find(|build| (build.0, build.1) == (system, architecture));
        let (_, _, name, hash) = build.with_context(|| format!("There is no gvproxy for {system} on {architecture}"))?;
        let address = format!("https://github.com/containers/gvisor-tap-vsock/releases/download/v{GVPROXY_VERSION}/gvproxy-{name}");
        let response = registry::client().get(&address).call().with_context(|| format!("Couldn't reach {address}"))?;
        if response.status() != 200 {
            bail!("Couldn't download {address}: the server answered with the status {}", response.status().as_u16());
        }
        fs::create_dir_all(&self.programs)?;
        let mut new = tempfile::NamedTempFile::new_in(&self.programs)?;
        let mut writer = Hashing { file: new.as_file_mut(), hash: Sha256::new() };
        io::copy(&mut response.into_body().into_with_config().limit(u64::MAX).reader(), &mut writer)?;
        if registry::hex(&writer.hash.finalize()) != *hash {
            bail!("{address} isn't the file that Hangar expects");
        }
        new.as_file().set_permissions(Permissions::from_mode(0o755))?;
        new.persist(&path)?;
        Ok(path)
    }
}

/// Has the file count as used now. It may be someone else's, who then sees to it.
fn touch(path: &Path) {
    let _ = File::open(path).and_then(|file| file.set_modified(SystemTime::now()));
}

/// Downloads what isn't built with Hangar into this folder, for who puts it beside this program.
pub fn download(folder: &Path) -> Result<()> {
    let templates = Templates { folder: PathBuf::new() };
    Machines { folder: PathBuf::new(), templates, programs: folder.to_owned() }.gvproxy().map(drop)
}

struct Hashing<'a> {
    file: &'a mut File,
    hash: Sha256,
}

impl Write for Hashing<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.file.write(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
