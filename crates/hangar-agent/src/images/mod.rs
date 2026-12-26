//! Keeps Docker's images once for all environments.
//!
//! Each environment has a Docker of its own, whose containerd stores nothing by itself: it asks this
//! service, through its interfaces for storage plugins. To each it looks as if it were alone: it sees and
//! removes only its own. Below that, a file is known by the hash of its content, and an unpacked layer by
//! the hash of its content and of the layers under it, and each is stored once. An environment that wants
//! what another has gets it at once, without a download.

mod downloads;
mod layers;
mod same;
mod service;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::program::notify_ready;
use downloads::Downloads;
use layers::Layers;

/// In the bay's data, so that images stay when its system is replaced.
const FOLDER: &str = "/var/lib/hangar/images";

const SOCKETS: &str = "/run/hangar/images";

/// Takes requests to add and to remove an environment, one a connection.
const CONTROL: &str = "/run/hangar/images.sock";

#[derive(Debug)]
pub enum Error {
    Exists(String),
    Missing(String),
    /// Someone else is at it.
    Busy(String),
    /// It can't be done in the state that the snapshot is in.
    Refused(String),
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Error {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

type Answer<T> = std::result::Result<T, Error>;

/// The socket for an environment's containerd.
pub fn socket(environment: &str) -> PathBuf {
    Path::new(SOCKETS).join(format!("{environment}.sock"))
}

/// Has the running service make the environment's socket.
pub fn add(environment: &str) -> Result<()> {
    ask(&format!("add {environment}"))
}

/// Has the running service delete what only this environment uses. Its containerd has to be stopped.
pub fn remove(environment: &str) -> Result<()> {
    ask(&format!("remove {environment}"))
}

fn ask(request: &str) -> Result<()> {
    let mut stream = UnixStream::connect(CONTROL).context("Couldn't reach the store of Docker's images")?;
    writeln!(stream, "{request}")?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    match answer.trim() {
        "" => bail!("The store of Docker's images gave no answer"),
        "ok" => Ok(()),
        error => bail!("The store of Docker's images: {error}"),
    }
}

/// Waits until layers that were removed no longer take space.
pub fn wait_for_deletion() -> Result<()> {
    layers::wait_for_deletion(&Path::new(FOLDER).join("unpacked"))
}

/// The files and folders that only one environment uses, by the environment's name.
pub fn of_one_environment() -> Result<HashMap<String, Vec<PathBuf>>> {
    let folder = Path::new(FOLDER);
    let mut found = layers::of_one_environment(&folder.join("unpacked"))?;
    for part in ["environments", "unfinished"] {
        for environment in fs::read_dir(folder.join("downloads").join(part))? {
            let environment = environment?;
            let files = fs::read_dir(environment.path())?.flatten();
            // Those of others have further links. See `downloads`.
            let own = files.filter(|file| part == "unfinished" || file.metadata().is_ok_and(|file| file.nlink() == 2));
            found.entry(environment.file_name().to_string_lossy().into_owned()).or_default().extend(own.map(|file| file.path()));
        }
    }
    Ok(found)
}

/// What serves each environment.
type Served = HashMap<String, JoinHandle<()>>;

#[derive(Clone)]
struct Images {
    layers: Arc<Layers>,
    downloads: Arc<Downloads>,
}

/// Runs the service.
pub fn serve() -> Result<()> {
    let folder = Path::new(FOLDER);
    let images = Images {
        layers: Arc::new(Layers::open(&folder.join("unpacked"))?),
        downloads: Arc::new(Downloads::open(&folder.join("downloads"))?),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    fs::create_dir_all(SOCKETS)?;
    let mut served = HashMap::new();
    for environment in images.layers.environments() {
        images.add(&runtime, &mut served, &environment)?;
    }
    let _ = fs::remove_file(CONTROL);
    let control = UnixListener::bind(CONTROL)?;
    notify_ready()?;
    for stream in control.incoming().flatten() {
        let mut request = String::new();
        let _ = BufReader::new(&stream).read_line(&mut request);
        let result = match request.trim().split_once(' ') {
            Some((_, name)) if name.is_empty() || name.contains(['/', '.', ' ']) => {
                Err(anyhow::anyhow!("{name:?} is no environment's name"))
            }
            Some(("add", environment)) => images.add(&runtime, &mut served, environment),
            Some(("remove", environment)) => images.remove(&mut served, environment),
            _ => Err(anyhow::anyhow!("Unknown request")),
        };
        let answer = result.map_or_else(|error| format!("{error:#}"), |()| "ok".to_owned());
        let _ = writeln!(&stream, "{answer}");
    }
    Ok(())
}

impl Images {
    /// Serves the environment's containerd, in the background.
    fn add(&self, runtime: &Runtime, served: &mut Served, environment: &str) -> Result<()> {
        if served.contains_key(environment) {
            return Ok(());
        }
        self.layers.add(environment)?;
        self.downloads.add(environment)?;
        let path = socket(environment);
        // Left by this service's last run. Clients connect again by the path.
        let _ = fs::remove_file(&path);
        let _guard = runtime.enter();
        let listener = tokio::net::UnixListener::bind(&path).with_context(|| format!("Couldn't listen at {}", path.display()))?;
        let task = runtime.spawn(service::serve(self.clone(), environment.to_owned(), listener));
        served.insert(environment.to_owned(), task);
        Ok(())
    }

    fn remove(&self, served: &mut Served, environment: &str) -> Result<()> {
        if let Some(task) = served.remove(environment) {
            task.abort();
        }
        let _ = fs::remove_file(socket(environment));
        self.layers.remove_environment(environment)?;
        self.downloads.remove_environment(environment)
    }
}
