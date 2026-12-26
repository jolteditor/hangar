use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use tar::{Archive, Entry, EntryType};

/// Where copies are to be.
pub struct Target {
    path: PathBuf,
    /// Whether it is a folder already, which gets the copies. Otherwise it is what the only copy is called.
    is_folder: bool,
    /// What each copy is called in the folder, as [`crate::name`] says.
    names: Vec<Option<OsString>>,
}

impl Target {
    /// With what is to be copied there, which says how many there are and how they are called.
    pub fn new(path: PathBuf, names: Vec<Option<OsString>>) -> Result<Self> {
        let is_folder = path.is_dir();
        if !is_folder {
            for folder in [&*path, folder_of(&path)].into_iter().skip(usize::from(names.len() < 2)) {
                if !folder.is_dir() {
                    bail!("There is no folder {}", folder.display());
                }
            }
        }
        // A link that is named here stands for the file that it leads to. Later, it might be one that the archive brought.
        let path = if path.is_file() { path.canonicalize()? } else { path };
        Ok(Self { path, is_folder, names })
    }

    /// Puts there what is in the archive. A file that is there already is replaced once the whole new one has arrived, and
    /// a folder keeps what else is in it.
    pub fn read(&self, from: impl Read) -> Result<()> {
        // Those that may not be changed, in which files are still to be put.
        let mut closed = vec![];
        let mut last_parent = PathBuf::new();
        for entry in Archive::new(from).entries()? {
            let mut entry = entry?;
            let path = PathBuf::from(OsStr::from_bytes(&entry.path_bytes()));
            let (root, below) = self.place(&path).with_context(|| format!("Unexpected path in what is copied: {}", path.display()))?;
            let place = if below.as_os_str().is_empty() { root.clone() } else { root.join(below) };
            if let Some(parent) = place.parent().filter(|parent| parent.starts_with(&root) && *parent != last_parent) {
                self.check_folders(parent, &root)?;
                last_parent = parent.to_owned();
            }
            let context = || format!("Couldn't write {}", place.display());
            match entry.header().entry_type() {
                EntryType::Directory => {
                    let mode = entry.header().mode()? & 0o777;
                    if self.make_folder(&place, mode)? && mode & 0o700 != 0o700 {
                        closed.push((place, mode));
                    }
                }
                EntryType::Regular => write_file(&place, &mut entry).with_context(context)?,
                EntryType::Symlink => {
                    let target = entry.link_name_bytes().context("A link without a target")?.into_owned();
                    replace(&place, |path| symlink(OsStr::from_bytes(&target), path)).with_context(context)?;
                }
                other => bail!("Unexpected kind of file in what is copied: {other:?}"),
            }
        }
        for (path, mode) in closed.into_iter().rev() {
            let current = fs::metadata(&path)?.permissions().mode();
            fs::set_permissions(&path, Permissions::from_mode(current & (mode | 0o077)))?;
        }
        Ok(())
    }

    /// Where the copy is that this path in the archive belongs to, and the path in it.
    fn place<'a>(&self, path: &'a Path) -> Option<(PathBuf, &'a Path)> {
        let mut parts = path.components();
        let Component::Normal(number) = parts.next()? else { return None };
        let name = self.names.get(number.to_str()?.parse::<usize>().ok()?)?;
        let below = parts.as_path();
        if parts.any(|part| !matches!(part, Component::Normal(_))) {
            return None;
        }
        let root = match name {
            Some(name) if self.is_folder => self.path.join(name),
            _ => self.path.clone(),
        };
        Some((root, below))
    }

    /// Whether these are folders, and not links to some: the archive may have brought those. The target itself may be one.
    fn check_folders(&self, last: &Path, root: &Path) -> Result<()> {
        for folder in last.ancestors().take_while(|folder| folder.starts_with(root)) {
            let is_folder = if self.is_folder && folder == self.path {
                folder.is_dir()
            } else {
                fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir())
            };
            if !is_folder {
                bail!("{} is not a folder", folder.display());
            }
        }
        Ok(())
    }

    /// Whether it wasn't there yet. The person can put files in it for now.
    fn make_folder(&self, path: &Path, mode: u32) -> Result<bool> {
        match DirBuilder::new().mode(mode | 0o700).create(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => self.check_folders(path, path).map(|()| false),
            Err(error) => Err(error).with_context(|| format!("Couldn't make the folder {}", path.display())),
        }
    }
}

fn write_file(place: &Path, entry: &mut Entry<impl Read>) -> Result<()> {
    if place.as_os_str().as_bytes().ends_with(b"/") {
        bail!("There is no such folder");
    }
    check_replaceable(place)?;
    let (mode, size) = (entry.header().mode()? & 0o777, entry.size());
    let mut file = tempfile::Builder::new().permissions(Permissions::from_mode(mode)).tempfile_in(folder_of(place))?;
    if io::copy(entry, &mut file)? != size {
        bail!("Not all of it arrived");
    }
    file.persist(place).map_err(|error| error.error)?;
    Ok(())
}

fn folder_of(place: &Path) -> &Path {
    place.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Puts what is made in the place of a file that may be there.
fn replace(place: &Path, make: impl Fn(&Path) -> io::Result<()>) -> Result<()> {
    check_replaceable(place)?;
    let made = tempfile::Builder::new().make_in(folder_of(place), make)?;
    made.into_temp_path().persist(place).map_err(|error| error.error)?;
    Ok(())
}

/// A folder isn't replaced by a file, nor is something like `/dev/null`.
fn check_replaceable(place: &Path) -> Result<()> {
    match fs::symlink_metadata(place) {
        Ok(there) if there.is_dir() => bail!("It is a folder"),
        Ok(there) if !there.is_file() && !there.is_symlink() => bail!("It is neither a file nor a folder"),
        _ => Ok(()),
    }
}
