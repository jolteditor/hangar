use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use tar::{Builder, EntryType, Header};

/// Files that are to be copied.
pub struct Found {
    /// What was named.
    roots: Vec<PathBuf>,
    /// Everything there is, as the number of a root and a path below it, which is empty for the root itself. A folder
    /// comes before what is in it.
    files: Vec<(usize, PathBuf)>,
    /// Folders that couldn't be looked into.
    unread: Vec<String>,
}

enum Content {
    Folder,
    File(File),
    Link(PathBuf),
    /// A socket, for instance.
    Other,
}

impl Found {
    /// Finds all files at these paths before any is copied, so that a copy into one of the folders has an end. A link that
    /// is named here stands for what it leads to. Those in folders are copied as links.
    pub fn new(roots: Vec<PathBuf>, with_folders: bool) -> Result<Self> {
        let mut found = Self { files: vec![], unread: vec![], roots };
        for number in 0..found.roots.len() {
            let root = &found.roots[number];
            let shown = root.display();
            let metadata = match fs::metadata(root) {
                Err(error) if error.kind() == ErrorKind::NotFound => bail!("There is no {shown}"),
                metadata => metadata.with_context(|| format!("Couldn't read {shown}"))?,
            };
            if metadata.is_dir() && !with_folders {
                bail!("{shown} is a folder. Add -r to copy it with all that is in it");
            }
            if !metadata.is_dir() && !metadata.is_file() {
                bail!("{shown} is neither a file nor a folder");
            }
            found.add(number, PathBuf::new(), metadata.is_dir());
        }
        Ok(found)
    }

    fn add(&mut self, number: usize, path: PathBuf, is_folder: bool) {
        self.files.push((number, path.clone()));
        if !is_folder {
            return;
        }
        let place = self.place(number, &path);
        let files = fs::read_dir(&place).and_then(|files| {
            files.map(|file| file.and_then(|file| Ok((file.file_name(), file.file_type()?.is_dir())))).collect::<io::Result<Vec<_>>>()
        });
        match files {
            Ok(files) => files.into_iter().for_each(|(name, is_folder)| self.add(number, path.join(name), is_folder)),
            Err(error) => self.unread.push(couldnt_read(&place, &error)),
        }
    }

    fn place(&self, number: usize, path: &Path) -> PathBuf {
        let root = &self.roots[number];
        // Joined with nothing, it would end with a slash, which a file can't.
        if path.as_os_str().is_empty() { root.clone() } else { root.join(path) }
    }

    /// Writes the archive. What can't be read is left out and told, and the result is then false.
    pub fn write(self, to: impl Write, mut tell: impl FnMut(&str)) -> Result<bool> {
        let mut is_complete = self.unread.is_empty();
        self.unread.iter().for_each(|unread| tell(unread));
        let mut archive = Builder::new(to);
        for (number, path) in &self.files {
            let place = self.place(*number, path);
            let mut header = Header::new_gnu();
            header.set_size(0);
            let name = Path::new(&number.to_string()).join(path);
            let (metadata, content) = match open(&place, path.as_os_str().is_empty()) {
                Ok(opened) => opened,
                Err(error) => {
                    tell(&couldnt_read(&place, &error));
                    is_complete = false;
                    continue;
                }
            };
            header.set_mode(metadata.permissions().mode() & 0o777);
            match content {
                Content::Folder => {
                    header.set_entry_type(EntryType::Directory);
                    archive.append_data(&mut header, name, io::empty())?;
                }
                Content::File(file) => {
                    header.set_size(metadata.len());
                    let mut data = Exactly { file, left: metadata.len(), problem: None };
                    archive.append_data(&mut header, name, &mut data)?;
                    if let Some(problem) = data.problem {
                        tell(&couldnt_read(&place, &problem));
                        is_complete = false;
                    }
                }
                Content::Link(target) => {
                    header.set_entry_type(EntryType::Symlink);
                    // `append_link` would tidy up the target. A long one is stored as it is.
                    if header.set_link_name_literal(target.as_os_str().as_bytes()).is_ok() {
                        archive.append_data(&mut header, name, io::empty())?;
                    } else {
                        archive.append_link(&mut header, name, target)?;
                    }
                }
                Content::Other => tell(&format!("{} is left out, as it is neither a file, a folder nor a link", place.display())),
            }
        }
        archive.into_inner()?.flush()?;
        Ok(is_complete)
    }
}

fn open(path: &Path, is_named: bool) -> io::Result<(Metadata, Content)> {
    let metadata = if is_named { fs::metadata(path)? } else { fs::symlink_metadata(path)? };
    Ok(if metadata.is_dir() {
        (metadata, Content::Folder)
    } else if metadata.is_symlink() {
        (metadata, Content::Link(fs::read_link(path)?))
    } else if metadata.is_file() {
        let file = File::open(path)?;
        (file.metadata()?, Content::File(file))
    } else {
        (metadata, Content::Other)
    })
}

fn couldnt_read(path: &Path, error: &io::Error) -> String {
    format!("Couldn't read {}: {error}", path.display())
}

/// As many bytes of a file as were announced, also if it changes meanwhile. What is missing is zeros.
struct Exactly {
    file: File,
    left: u64,
    problem: Option<io::Error>,
}

impl Read for Exactly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = buffer.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let buffer = &mut buffer[..count];
        let mut read = 0;
        if self.problem.is_none() && count > 0 {
            match self.file.read(buffer) {
                Ok(0) => self.problem = Some(io::Error::other("it became shorter meanwhile")),
                Ok(count) => read = count,
                Err(error) if error.kind() == ErrorKind::Interrupted => return Err(error),
                Err(error) => self.problem = Some(error),
            }
        }
        if self.problem.is_some() {
            buffer.fill(0);
            read = count;
        }
        self.left -= read as u64;
        Ok(read)
    }
}
