//! Where backups of bays are kept: a folder, or storage like S3. Those of bays in a cluster are snapshots, which the cluster keeps.

use std::path::Path as Folder;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use axum::body::Bytes;
use clap::Args;
use futures_util::{Stream, StreamExt, stream};
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::{Error, ObjectStore, ObjectStoreExt, WriteMultipart, parse_url_opts};
use tokio::time::timeout;

/// Storage like S3 takes files in up to 10,000 parts, all as large, of 5 MB or more.
const MOST_PARTS: u64 = 9_000;
const LEAST_PART: u64 = 8 << 20;

/// How many parts are sent at once. All are in memory.
const PARTS_AT_ONCE: usize = 2;

/// The most bytes of a bay, if it has no limit.
const MOST_BYTES: u64 = 1 << 40;

/// How long a file may take. By default it is half a minute, which a bay takes longer than.
const TIME_TO_CARRY: &str = "1day";

/// How long the storage may take for a part, and how long it may send nothing.
const TIME_FOR_PART: Duration = Duration::from_secs(60 * 60);
const TIME_FOR_BYTES: Duration = Duration::from_secs(5 * 60);

#[derive(Args)]
#[group(id = "backup")]
pub struct Options {
    /// Where to keep backups of bays: a folder, or storage such as `s3://bucket/folder`, `gs://…` or `az://…`. The variables that it is
    /// known by have the login, such as `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_ENDPOINT_URL`
    #[arg(long, env = "HANGAR_BACKUPS", value_name = "PLACE")]
    backups: Option<String>,
    /// After how many hours a bay gets another backup, if it ran in the meantime
    #[arg(long, env = "HANGAR_BACKUP_EVERY", value_name = "HOURS", default_value = "24", value_parser = clap::value_parser!(u32).range(1..))]
    backup_every: u32,
    /// How many backups of each bay are kept
    #[arg(long, env = "HANGAR_KEEP_BACKUPS", value_name = "NUMBER", default_value = "7", value_parser = clap::value_parser!(u32).range(1..))]
    keep_backups: u32,
    /// For how many days the backups of a bay are kept that was deleted
    #[arg(long, env = "HANGAR_KEEP_BACKUPS_OF_DELETED", value_name = "DAYS", default_value = "30")]
    keep_backups_of_deleted: u32,
}

/// Which backups are made and kept.
pub struct Backups {
    /// For bays on machines.
    pub store: Option<Store>,
    pub hours: i32,
    pub number: i64,
    pub days: i32,
}

impl Backups {
    pub fn new(options: Options) -> Result<Self> {
        let place = options.backups.filter(|place| !place.is_empty());
        Ok(Self {
            store: place.map(|place| Store::open(&place)).transpose()?,
            hours: i32::try_from(options.backup_every)?,
            number: options.keep_backups.into(),
            days: i32::try_from(options.keep_backups_of_deleted)?,
        })
    }
}

pub struct Store {
    files: Box<dyn ObjectStore>,
    folder: Path,
}

impl Store {
    fn open(place: &str) -> Result<Self> {
        let problem = || format!("Backups can't be kept in {place}");
        if !place.contains("://") {
            std::fs::create_dir_all(place).with_context(problem)?;
            let files = LocalFileSystem::new_with_prefix(Folder::new(place)).with_context(problem)?;
            return Ok(Self { files: Box::new(files), folder: Path::default() });
        }
        let set = std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
        // Compose sets some to nothing.
        let options = set.filter(|(_, value)| !value.is_empty()).chain([("timeout".to_owned(), TIME_TO_CARRY.to_owned())]);
        let (files, folder) = parse_url_opts(&place.parse().with_context(problem)?, options).with_context(problem)?;
        Ok(Self { files, folder })
    }

    /// Finds out whether files can be written there and deleted again.
    pub async fn check(&self) -> Result<()> {
        let file = self.folder.clone().join("check");
        self.files.put(&file, "Hangar can write here".into()).await?;
        Ok(self.files.delete(&file).await?)
    }

    fn file(&self, id: &str) -> Path {
        self.folder.clone().join(format!("{id}.bay"))
    }

    /// Begins a file. Nothing is there until it is finished. It gets no larger than a bay with this limit can.
    pub async fn write(&self, id: &str, limit: Option<u64>) -> Result<Upload> {
        let upload = self.files.put_multipart(&self.file(id)).await.context("Couldn't write a backup")?;
        let part = limit.unwrap_or(MOST_BYTES).div_ceil(MOST_PARTS).max(LEAST_PART);
        Ok(Upload { parts: WriteMultipart::new_with_chunk_size(upload, usize::try_from(part)?), size: 0 })
    }

    pub async fn read(&self, id: &str) -> Result<impl Stream<Item = Result<Bytes>> + Unpin + Send + use<>> {
        let file = match self.files.get(&self.file(id)).await {
            Err(Error::NotFound { .. }) => bail!("The backup {id} isn't in the storage any more"),
            file => file.context("Couldn't read a backup")?,
        };
        let next = |mut bytes: stream::BoxStream<'static, object_store::Result<Bytes>>| async {
            let next = timeout(TIME_FOR_BYTES, bytes.next()).await.context("The storage sends nothing more")?;
            anyhow::Ok(next.transpose().context("Couldn't read a backup")?.map(|next| (next, bytes)))
        };
        Ok(Box::pin(stream::try_unfold(file.into_stream(), next)))
    }

    /// Done too if there is no such file.
    pub async fn remove(&self, id: &str) -> Result<()> {
        match self.files.delete(&self.file(id)).await {
            Err(Error::NotFound { .. }) => Ok(()),
            result => result.context("Couldn't delete a backup"),
        }
    }
}

/// A file that is being written.
pub struct Upload {
    parts: WriteMultipart,
    size: u64,
}

impl Upload {
    pub async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let ready = timeout(TIME_FOR_PART, self.parts.wait_for_capacity(PARTS_AT_ONCE)).await;
        ready.context("The storage takes too long")?.context("Couldn't write a backup")?;
        self.parts.write(bytes);
        self.size += bytes.len() as u64;
        Ok(())
    }

    /// Has the file be there, and tells how large it is.
    pub async fn finish(self) -> Result<u64> {
        let done = timeout(TIME_FOR_PART, self.parts.finish()).await;
        done.context("The storage takes too long")?.context("Couldn't write a backup")?;
        Ok(self.size)
    }

    /// Leaves nothing of it, as far as that can be done.
    pub async fn give_up(self) {
        if let Err(error) = self.parts.abort().await {
            log::warn!("Couldn't delete what was written of a backup: {error}");
        }
    }
}
