//! Folders of this computer that bays have too.

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use hangar_proto::Shared;

use crate::Settings;

/// What a bay has of its own, and couldn't run without.
const OF_SYSTEMS: [&str; 15] =
    ["bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "proc", "root", "run", "sbin", "sys", "tmp", "usr", "var"];

/// Finds out where a bay has the folder: at the same place in its home, or else at the same path.
pub fn find(folder: &Path, read_only: bool, hangar: &Path) -> Result<Shared> {
    let real = fs::canonicalize(folder).with_context(|| format!("Couldn't open the folder {}", folder.display()))?;
    if !real.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    let folder = absolute(folder)?;
    let path = path(&folder)?;
    let hangar = fs::canonicalize(hangar)?;
    if hangar.starts_with(&real) || real.starts_with(&hangar) {
        bail!("Hangar keeps its bays in {}, which can't be shared with one. Share a folder without it", hangar.display());
    }
    let text = |path: &Path| path.to_str().map(str::to_owned).context("Only folders whose paths are text can be shared");
    Ok(Shared { folder: text(&folder)?, path: text(&path)?, read_only })
}

/// As the person names it, so not where links in it lead.
fn absolute(folder: &Path) -> Result<PathBuf> {
    let folder = std::path::absolute(folder)?;
    let is_plain = folder.components().all(|part| part != Component::ParentDir);
    Ok(if is_plain { folder } else { fs::canonicalize(folder)? })
}

fn path(folder: &Path) -> Result<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let homes = home.iter().cloned().chain(home.iter().filter_map(|home| fs::canonicalize(home).ok()));
    for home in homes {
        if home.starts_with(folder) {
            bail!("A bay has a home of its own. Share folders in yours instead");
        }
        if let Ok(rest) = folder.strip_prefix(home) {
            return Ok(Path::new("~").join(rest));
        }
    }
    let Some(Component::Normal(first)) = folder.components().nth(1) else { bail!("A bay has files of its own, so / can't be shared") };
    if OF_SYSTEMS.iter().any(|name| *name == first) {
        bail!("A bay has its own /{}, so {} can't be shared", first.display(), folder.display());
    }
    Ok(folder.to_owned())
}

/// Adds it, or changes what is there of the same folder. Those in others come after them, which is the order to mount them in.
pub fn add(shared: &mut Vec<Shared>, new: Shared) {
    shared.retain(|other| other.path != new.path);
    shared.push(new);
    shared.sort_by(|a, b| a.path.cmp(&b.path));
}

pub fn remove(shared: &mut Vec<Shared>, folder: &Path) -> Result<()> {
    // It may be gone.
    let absolute = absolute(folder).unwrap_or_else(|_| folder.to_owned());
    let before = shared.len();
    shared.retain(|other| Path::new(&other.folder) != absolute);
    if shared.len() == before {
        bail!("The bay doesn't share {}", absolute.display());
    }
    Ok(())
}

impl Settings {
    /// The folders that the bay shares, with where links in their paths lead now.
    pub(crate) fn shared_now(&self) -> Result<Vec<Shared>> {
        let now = |shared: &Shared| {
            let real = fs::canonicalize(&shared.folder).ok().filter(|folder| folder.is_dir());
            let Some(real) = real else {
                bail!(
                    "The bay {name} shares the folder {folder}, which isn't there. To start it without, run: hangar bay unshare {name} '{folder}'",
                    name = self.name,
                    folder = shared.folder
                );
            };
            let folder = real.to_str().context("Only folders whose paths are text can be shared")?.to_owned();
            Ok(Shared { folder, ..shared.clone() })
        };
        self.shared.iter().map(now).collect()
    }
}
