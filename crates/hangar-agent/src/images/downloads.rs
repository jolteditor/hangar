//! Files as registries have them, by the SHA-256 of their content: descriptions of images, and packed layers.
//!
//! ```text
//! files/HASH                  the file
//! environments/api/HASH       a hard link to it, for each environment that has it
//! unfinished/api/HASH/        a file that is being written, in a folder named by the hash of its name
//! ```
//!
//! A file that only `files` has a link to is unused.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Answer, Error};

pub struct Downloads {
    folder: PathBuf,
    /// The names of files that are being written, each with its environment. Also held while links change.
    writing: Mutex<HashSet<(String, String)>>,
}

pub struct FileInfo {
    /// As `sha256:HASH`.
    pub digest: String,
    pub size: u64,
    /// Since 1970.
    pub created: Duration,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Unfinished {
    pub name: String,
    /// The size that it will have, or 0 if that isn't known.
    pub total: u64,
    pub expected: String,
    pub started: Duration,
    #[serde(skip)]
    pub updated: Duration,
    #[serde(skip)]
    pub size: u64,
}

/// A file that is being written. Nobody else can write one of that name until it is dropped.
pub struct Writer {
    downloads: Arc<Downloads>,
    environment: String,
    pub status: Unfinished,
    data: File,
    hash: Sha256,
}

impl Downloads {
    pub fn open(folder: &Path) -> Result<Self> {
        for part in ["files", "environments", "unfinished"] {
            fs::create_dir_all(folder.join(part))?;
        }
        for file in fs::read_dir(folder.join("files"))? {
            remove_unused(&file?.path())?;
        }
        Ok(Self { folder: folder.to_owned(), writing: Mutex::default() })
    }

    pub fn add(&self, environment: &str) -> Result<()> {
        fs::create_dir_all(self.folder.join("environments").join(environment))?;
        Ok(fs::create_dir_all(self.folder.join("unfinished").join(environment))?)
    }

    pub fn remove_environment(&self, environment: &str) -> Result<()> {
        let _writing = self.writing();
        let folder = self.folder.join("environments").join(environment);
        for file in fs::read_dir(&folder)? {
            let file = file?;
            fs::remove_file(file.path())?;
            remove_unused(&self.folder.join("files").join(file.file_name()))?;
        }
        fs::remove_dir(folder)?;
        Ok(fs::remove_dir_all(self.folder.join("unfinished").join(environment))?)
    }

    /// The environment's file. It gets it now if only others have it: containerd asks for a file that it
    /// doesn't know just before it would download it.
    pub fn find(&self, environment: &str, digest: &str) -> Answer<FileInfo> {
        let hash = hash_of(digest)?;
        let _writing = self.writing();
        let link = self.link(environment, hash);
        if !link.exists() {
            match fs::hard_link(self.folder.join("files").join(hash), &link) {
                Err(error) if error.kind() == ErrorKind::NotFound => return Err(Error::Missing(digest.to_owned())),
                result => result?,
            }
        }
        Ok(info(hash, &link)?)
    }

    pub fn list(&self, environment: &str) -> Answer<Vec<FileInfo>> {
        let _writing = self.writing();
        let files = fs::read_dir(self.folder.join("environments").join(environment))?;
        let files = files.map(|file| file.and_then(|file| info(&file.file_name().to_string_lossy(), &file.path())));
        Ok(files.collect::<io::Result<_>>()?)
    }

    pub fn read(&self, environment: &str, digest: &str) -> Answer<File> {
        File::open(self.link(environment, hash_of(digest)?)).map_err(|error| missing(error, digest))
    }

    pub fn remove(&self, environment: &str, digest: &str) -> Answer<()> {
        let hash = hash_of(digest)?;
        let _writing = self.writing();
        fs::remove_file(self.link(environment, hash)).map_err(|error| missing(error, digest))?;
        Ok(remove_unused(&self.folder.join("files").join(hash))?)
    }

    /// Goes on with the file of this name, if some of it is there.
    pub fn write(self: &Arc<Self>, environment: &str, name: &str, total: u64, expected: &str) -> Answer<Writer> {
        if !expected.is_empty() && self.find(environment, expected).is_ok() {
            return Err(Error::Exists(expected.to_owned()));
        }
        if !self.writing().insert((environment.to_owned(), name.to_owned())) {
            return Err(Error::Busy(name.to_owned()));
        }
        let writer = self.open_writer(environment, name, total, expected);
        if writer.is_err() {
            self.writing().remove(&(environment.to_owned(), name.to_owned()));
        }
        Ok(writer?)
    }

    fn open_writer(self: &Arc<Self>, environment: &str, name: &str, total: u64, expected: &str) -> Result<Writer> {
        let folder = self.unfinished(environment, name);
        fs::create_dir_all(&folder)?;
        let mut data = File::options().read(true).append(true).create(true).open(folder.join("data"))?;
        let mut hash = Sha256::new();
        let size = io::copy(&mut data, &mut Hasher(&mut hash))?;
        let status = match self.unfinished_status(&folder) {
            Ok(status) => Unfinished { size, ..status },
            Err(_) => {
                let (started, name) = (now(), name.to_owned());
                let status = Unfinished { name, total, expected: expected.to_owned(), started, updated: started, size };
                fs::write(folder.join("status.json"), serde_json::to_vec(&status)?)?;
                status
            }
        };
        Ok(Writer { downloads: self.clone(), environment: environment.to_owned(), status, data, hash })
    }

    pub fn status(&self, environment: &str, name: &str) -> Answer<Unfinished> {
        self.unfinished_status(&self.unfinished(environment, name)).map_err(|_| Error::Missing(name.to_owned()))
    }

    pub fn statuses(&self, environment: &str) -> Answer<Vec<Unfinished>> {
        let folders = fs::read_dir(self.folder.join("unfinished").join(environment))?;
        // One may be finished in the meantime.
        Ok(folders.filter_map(|folder| self.unfinished_status(&folder.ok()?.path()).ok()).collect())
    }

    pub fn abort(&self, environment: &str, name: &str) -> Answer<()> {
        fs::remove_dir_all(self.unfinished(environment, name)).map_err(|error| missing(error, name))
    }

    fn unfinished_status(&self, folder: &Path) -> Result<Unfinished> {
        let status: Unfinished = serde_json::from_slice(&fs::read(folder.join("status.json"))?)?;
        let data = fs::metadata(folder.join("data"))?;
        Ok(Unfinished { size: data.len(), updated: since_1970(data.modified()?), ..status })
    }

    fn unfinished(&self, environment: &str, name: &str) -> PathBuf {
        self.folder.join("unfinished").join(environment).join(hex(&Sha256::digest(name)))
    }

    fn link(&self, environment: &str, hash: &str) -> PathBuf {
        self.folder.join("environments").join(environment).join(hash)
    }

    fn writing(&self) -> MutexGuard<'_, HashSet<(String, String)>> {
        self.writing.lock().unwrap()
    }
}

impl Writer {
    pub fn write(&mut self, bytes: &[u8]) -> Answer<()> {
        self.data.write_all(bytes)?;
        self.hash.update(bytes);
        self.status.size += bytes.len() as u64;
        Ok(())
    }

    /// Starts over.
    pub fn clear(&mut self) -> Answer<()> {
        self.data.set_len(0)?;
        self.hash = Sha256::new();
        self.status.size = 0;
        Ok(())
    }

    pub fn digest(&self) -> String {
        format!("sha256:{}", hex(&self.hash.clone().finalize()))
    }

    /// Whether the file is there already, as another environment may have finished it first.
    pub fn is_known(&self, digest: &str) -> bool {
        self.downloads.find(&self.environment, digest).is_ok()
    }

    /// Deletes what there is of it.
    pub fn discard(&self) -> Answer<()> {
        self.downloads.abort(&self.environment, &self.status.name)
    }

    /// Makes it a file of the environment, if it is what was expected.
    pub fn finish(&mut self, total: u64, expected: &str) -> Answer<()> {
        let digest = self.digest();
        if total > 0 && total != self.status.size {
            return Err(Error::Refused(format!("{} has {} bytes rather than {total}", self.status.name, self.status.size)));
        }
        if !expected.is_empty() && expected != digest {
            return Err(Error::Refused(format!("{} is {digest} rather than {expected}", self.status.name)));
        }
        self.data.sync_all()?;
        let unfinished = self.downloads.unfinished(&self.environment, &self.status.name);
        let hash = hash_of(&digest)?;
        let file = self.downloads.folder.join("files").join(hash);
        {
            let _writing = self.downloads.writing();
            if !file.exists() {
                fs::rename(unfinished.join("data"), &file)?;
            }
            match fs::hard_link(&file, self.downloads.link(&self.environment, hash)) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                result => result?,
            }
        }
        Ok(fs::remove_dir_all(unfinished)?)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.downloads.writing().remove(&(self.environment.clone(), self.status.name.clone()));
    }
}

struct Hasher<'a>(&'a mut Sha256);

impl Write for Hasher<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The part of the file from `offset`, of `size` bytes or up to its end, a piece at a time.
pub fn pieces(file: File, offset: u64, size: Option<u64>, mut pass: impl FnMut(u64, Vec<u8>) -> bool) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut offset = offset;
    let mut file = file;
    file.seek(SeekFrom::Start(offset))?;
    let mut file = file.take(size.unwrap_or(u64::MAX));
    loop {
        let mut piece = Vec::with_capacity((1 << 20).min(file.limit() as usize));
        (&mut file).take(1 << 20).read_to_end(&mut piece)?;
        let count = piece.len() as u64;
        if count == 0 || !pass(offset, piece) {
            return Ok(());
        }
        offset += count;
    }
}

fn info(hash: &str, path: &Path) -> io::Result<FileInfo> {
    let file = fs::metadata(path)?;
    Ok(FileInfo { digest: format!("sha256:{hash}"), size: file.len(), created: since_1970(file.modified()?) })
}

fn remove_unused(file: &Path) -> io::Result<()> {
    if fs::metadata(file)?.nlink() == 1 { fs::remove_file(file) } else { Ok(()) }
}

fn hash_of(digest: &str) -> Answer<&str> {
    let hash = digest.strip_prefix("sha256:").filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    hash.ok_or_else(|| Error::Refused(format!("{digest:?} is no SHA-256 digest")))
}

fn missing(error: io::Error, what: &str) -> Error {
    if error.kind() == ErrorKind::NotFound { Error::Missing(what.to_owned()) } else { error.into() }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now() -> Duration {
    since_1970(SystemTime::now())
}

fn since_1970(time: SystemTime) -> Duration {
    time.duration_since(UNIX_EPOCH).unwrap_or_default()
}
