//! Unpacked layers, and each environment's snapshots of them, on the disk.
//!
//! ```text
//! layers/7/fs, layers/7/work     a layer's files, and what overlayfs needs beside them while it is written
//! snapshots/api/12.json          a snapshot of the environment `api`
//! ```
//!
//! What a layer is and who uses it follows from the snapshots, so there is nothing to keep in step.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, chown};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::{Answer, Error, same};

/// The label with which containerd says which layer it is about to unpack: its chain ID.
pub const TARGET_LABEL: &str = "containerd.io/snapshot.ref";

/// How the name of a layer's folder ends that is being deleted.
const DELETED: &str = "deleted";

/// The longest that anyone waits for that.
const TIME_TO_DELETE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Read only.
    View,
    /// Being written: a container's files, or a layer that is unpacked.
    Active,
    /// A finished layer.
    Committed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    /// Names its file.
    id: u64,
    pub name: String,
    /// The name of the snapshot below it, or nothing.
    pub parent: String,
    pub kind: Kind,
    pub labels: BTreeMap<String, String>,
    /// Since 1970.
    pub created: Duration,
    pub updated: Duration,
    /// The layer with its files. A view of another snapshot has none.
    layer: Option<u64>,
    /// The layer's chain ID, if it is an image's.
    chain: Option<String>,
}

/// As containerd's `Mount`.
pub struct Mount {
    pub kind: &'static str,
    pub source: String,
    pub options: Vec<String>,
}

#[derive(Default)]
struct State {
    environments: HashMap<String, HashMap<String, Snapshot>>,
    /// How many snapshots use each layer.
    uses: HashMap<u64, usize>,
    /// The layer with each chain ID.
    chains: HashMap<String, u64>,
    /// The sizes of finished layers that someone asked for.
    sizes: HashMap<u64, (u64, u64)>,
    last_id: u64,
}

pub struct Layers {
    folder: PathBuf,
    state: Mutex<State>,
}

impl Layers {
    pub fn open(folder: &Path) -> Result<Self> {
        let (layers, snapshots) = (folder.join("layers"), folder.join("snapshots"));
        fs::create_dir_all(&layers)?;
        fs::create_dir_all(&snapshots)?;
        let mut state = State::default();
        for environment in fs::read_dir(&snapshots)? {
            let environment = environment?;
            let mut found = HashMap::new();
            for file in fs::read_dir(environment.path())? {
                let path = file?.path();
                if path.extension().is_none_or(|extension| extension != "json") {
                    // Not finished when the computer stopped.
                    fs::remove_file(&path)?;
                    continue;
                }
                let snapshot: Snapshot =
                    serde_json::from_slice(&fs::read(&path)?).with_context(|| format!("Couldn't read {}", path.display()))?;
                state.last_id = state.last_id.max(snapshot.id);
                if let Some(layer) = snapshot.layer {
                    *state.uses.entry(layer).or_default() += 1;
                    if let Some(chain) = &snapshot.chain {
                        state.chains.insert(chain.clone(), layer);
                    }
                }
                found.insert(snapshot.name.clone(), snapshot);
            }
            state.environments.insert(environment.file_name().to_string_lossy().into_owned(), found);
        }
        let store = Self { folder: folder.to_owned(), state: Mutex::default() };
        for layer in fs::read_dir(&layers)? {
            let layer = layer?;
            let id = layer.file_name().to_string_lossy().parse().ok();
            state.last_id = state.last_id.max(id.unwrap_or(0));
            if !id.is_some_and(|id| state.uses.contains_key(&id)) {
                delete(layer.path());
            }
        }
        *store.state() = state;
        Ok(store)
    }

    pub fn environments(&self) -> Vec<String> {
        self.state().environments.keys().cloned().collect()
    }

    pub fn add(&self, environment: &str) -> Result<()> {
        fs::create_dir_all(self.folder.join("snapshots").join(environment))?;
        self.state().environments.entry(environment.to_owned()).or_default();
        Ok(())
    }

    /// Removes all of the environment's snapshots, and the layers that no other uses.
    pub fn remove_environment(&self, environment: &str) -> Result<()> {
        let mut state = self.state();
        for snapshot in state.environments.remove(environment).into_iter().flat_map(HashMap::into_values) {
            self.release(&mut state, snapshot.layer);
        }
        Ok(fs::remove_dir_all(self.folder.join("snapshots").join(environment))?)
    }

    /// Makes a snapshot on top of another: one to write to, or a view.
    pub fn prepare(&self, environment: &str, name: &str, parent: &str, kind: Kind, labels: BTreeMap<String, String>) -> Answer<Vec<Mount>> {
        let mut state = self.state();
        let snapshots = state.of(environment)?;
        if snapshots.contains_key(name) {
            return Err(Error::Exists(name.to_owned()));
        }
        if !parent.is_empty() && find(snapshots, parent)?.kind != Kind::Committed {
            return Err(Error::Refused(format!("{parent} isn't finished")));
        }
        let target = labels.get(TARGET_LABEL).filter(|_| kind == Kind::Active).cloned();
        let time = now();
        let id = state.next_id();
        let mut snapshot = Snapshot {
            id,
            name: name.to_owned(),
            parent: parent.to_owned(),
            kind,
            labels,
            created: time,
            updated: time,
            layer: None,
            chain: None,
        };
        // containerd then looks for a finished snapshot with this label, and leaves out the unpacking.
        if let Some(target) = target
            && let Some(&layer) = state.chains.get(&target)
        {
            snapshot.kind = Kind::Committed;
            snapshot.layer = Some(layer);
            snapshot.chain = Some(target.clone());
            self.put(&mut state, environment, snapshot)?;
            return Err(Error::Exists(target));
        }
        if kind == Kind::Active || parent.is_empty() {
            let above = if parent.is_empty() { None } else { find(state.of(environment)?, parent)?.layer };
            self.make_layer(id, above)?;
            snapshot.layer = Some(id);
        }
        self.put(&mut state, environment, snapshot)?;
        self.mounts_of(state.of(environment)?, name)
    }

    pub fn mounts(&self, environment: &str, name: &str) -> Answer<Vec<Mount>> {
        self.mounts_of(self.state().of(environment)?, name)
    }

    /// Finishes a layer that was written, and gives it a new name.
    pub fn commit(&self, environment: &str, name: &str, key: &str, labels: BTreeMap<String, String>) -> Answer<()> {
        // Without the lock, as it takes a while.
        let built = self.find_built(environment, name, key, &labels)?;
        let mut state = self.state();
        let snapshots = state.of(environment)?;
        if snapshots.contains_key(name) {
            return Err(Error::Exists(name.to_owned()));
        }
        let before = find(snapshots, key)?.clone();
        if before.kind != Kind::Active {
            return Err(Error::Refused(format!("{key} isn't being written")));
        }
        let chain = chain_of(name, &labels, &before);
        // Another environment may have unpacked it in the meantime, and that of the build may be gone.
        let known = chain.as_ref().and_then(|chain| state.chains.get(chain)).copied();
        let known = known.or(built.filter(|layer| state.uses.contains_key(layer)));
        let snapshot = Snapshot {
            id: state.next_id(),
            name: name.to_owned(),
            kind: Kind::Committed,
            labels,
            updated: now(),
            layer: known.or(before.layer),
            chain,
            ..before
        };
        if let Some(layer) = snapshot.layer.filter(|_| known.is_none()) {
            // Only what is being written needs it.
            fs::remove_dir_all(self.layer(layer).join("work"))?;
        }
        self.put(&mut state, environment, snapshot)?;
        self.take(&mut state, environment, key)
    }

    /// The layer in the build cache with the same files as an image's layer that was just unpacked.
    fn find_built(&self, environment: &str, name: &str, key: &str, labels: &BTreeMap<String, String>) -> Answer<Option<u64>> {
        let (unpacked, below, candidates) = {
            let mut state = self.state();
            let snapshots = state.of(environment)?;
            let snapshot = find(snapshots, key)?;
            let (Some(chain), Some(unpacked)) = (chain_of(name, labels, snapshot), snapshot.layer) else { return Ok(None) };
            let below = layers_below(snapshots, snapshot)?;
            let mut candidates = vec![];
            for other in snapshots.values().filter(|other| other.kind == Kind::Committed && other.chain.is_none()) {
                if layers_below(snapshots, other)? == below {
                    candidates.extend(other.layer);
                }
            }
            if state.chains.contains_key(&chain) {
                return Ok(None);
            }
            (unpacked, below, candidates)
        };
        let is_same = |layer: &u64| {
            same::are_same(&self.folder.join("layers"), [*layer, unpacked], &below).unwrap_or_else(|error| {
                eprintln!("hangar: a layer isn't shared with the build cache: {error:#}");
                false
            })
        };
        Ok(candidates.into_iter().find(is_same))
    }

    pub fn remove(&self, environment: &str, name: &str) -> Answer<()> {
        let mut state = self.state();
        let snapshots = state.of(environment)?;
        find(snapshots, name)?;
        if snapshots.values().any(|snapshot| snapshot.parent == name) {
            return Err(Error::Refused(format!("{name} is below another snapshot")));
        }
        self.take(&mut state, environment, name)
    }

    pub fn find(&self, environment: &str, name: &str) -> Answer<Snapshot> {
        find(self.state().of(environment)?, name).cloned()
    }

    pub fn list(&self, environment: &str) -> Answer<Vec<Snapshot>> {
        Ok(self.state().of(environment)?.values().cloned().collect())
    }

    pub fn change_labels(&self, environment: &str, name: &str, change: impl FnOnce(&mut BTreeMap<String, String>)) -> Answer<Snapshot> {
        let mut state = self.state();
        let mut snapshot = find(state.of(environment)?, name)?.clone();
        change(&mut snapshot.labels);
        snapshot.updated = now();
        self.write(environment, &snapshot)?;
        state.of(environment)?.insert(name.to_owned(), snapshot.clone());
        Ok(snapshot)
    }

    /// The bytes and files of the snapshot's own layer.
    pub fn size(&self, environment: &str, name: &str) -> Answer<(u64, u64)> {
        let (layer, is_finished) = {
            let mut state = self.state();
            let snapshot = find(state.of(environment)?, name)?;
            let Some(layer) = snapshot.layer else { return Ok((0, 0)) };
            let is_finished = snapshot.kind == Kind::Committed;
            if let Some(&size) = state.sizes.get(&layer) {
                return Ok(size);
            }
            (layer, is_finished)
        };
        // Without the lock, as it takes a while.
        let mut size = (0, 0);
        measure(&self.layer(layer).join("fs"), &mut HashSet::new(), &mut size)?;
        if is_finished {
            self.state().sizes.insert(layer, size);
        }
        Ok(size)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn layer(&self, id: u64) -> PathBuf {
        self.folder.join("layers").join(id.to_string())
    }

    fn make_layer(&self, id: u64, above: Option<u64>) -> Result<()> {
        let folder = self.layer(id);
        fs::create_dir(&folder)?;
        let files = folder.join("fs");
        DirBuilder::new().mode(0o755).create(&files)?;
        DirBuilder::new().mode(0o711).create(folder.join("work"))?;
        if let Some(above) = above {
            let above = fs::metadata(self.layer(above).join("fs"))?;
            chown(&files, Some(above.uid()), Some(above.gid()))?;
        }
        Ok(())
    }

    fn mounts_of(&self, snapshots: &HashMap<String, Snapshot>, name: &str) -> Answer<Vec<Mount>> {
        let snapshot = find(snapshots, name)?;
        if snapshot.kind == Kind::Committed {
            return Err(Error::Refused(format!("{name} is finished")));
        }
        let files = |layer: u64| self.layer(layer).join("fs").to_string_lossy().into_owned();
        let below: Vec<_> = layers_below(snapshots, snapshot)?.into_iter().map(files).collect();
        let bind = |source: String, access: &str| Mount { kind: "bind", source, options: vec![access.into(), "rbind".into()] };
        let access = if snapshot.kind == Kind::View { "ro" } else { "rw" };
        Ok(vec![match (snapshot.layer, below.as_slice()) {
            (Some(layer), []) => bind(files(layer), access),
            (None, [only]) => bind(only.clone(), access),
            (layer, _) => {
                let mut options = vec!["index=off".to_owned()];
                if let Some(layer) = layer {
                    options.push(format!("workdir={}", self.layer(layer).join("work").display()));
                    options.push(format!("upperdir={}", files(layer)));
                }
                options.push(format!("lowerdir={}", below.join(":")));
                Mount { kind: "overlay", source: "overlay".into(), options }
            }
        }])
    }

    fn put(&self, state: &mut State, environment: &str, snapshot: Snapshot) -> Result<()> {
        self.write(environment, &snapshot)?;
        if let Some(layer) = snapshot.layer {
            *state.uses.entry(layer).or_default() += 1;
            if let Some(chain) = &snapshot.chain {
                state.chains.insert(chain.clone(), layer);
            }
        }
        state.environments.entry(environment.to_owned()).or_default().insert(snapshot.name.clone(), snapshot);
        Ok(())
    }

    /// Removes the snapshot, and its layer if nothing else uses it.
    fn take(&self, state: &mut State, environment: &str, name: &str) -> Answer<()> {
        let snapshot = find(state.of(environment)?, name)?.clone();
        fs::remove_file(self.file(environment, snapshot.id))?;
        state.of(environment)?.remove(name);
        self.release(state, snapshot.layer);
        Ok(())
    }

    fn release(&self, state: &mut State, layer: Option<u64>) {
        let Some(layer) = layer else { return };
        let uses = state.uses.entry(layer).or_default();
        *uses = uses.saturating_sub(1);
        if *uses == 0 {
            state.uses.remove(&layer);
            state.sizes.remove(&layer);
            state.chains.retain(|_, other| *other != layer);
            delete(self.layer(layer));
        }
    }

    fn file(&self, environment: &str, id: u64) -> PathBuf {
        self.folder.join("snapshots").join(environment).join(format!("{id}.json"))
    }

    fn write(&self, environment: &str, snapshot: &Snapshot) -> Result<()> {
        let path = self.file(environment, snapshot.id);
        let new = path.with_extension("new");
        fs::write(&new, serde_json::to_vec(snapshot)?)?;
        Ok(fs::rename(new, path)?)
    }
}

impl State {
    fn of(&mut self, environment: &str) -> Answer<&mut HashMap<String, Snapshot>> {
        self.environments.get_mut(environment).ok_or_else(|| Error::Missing(environment.to_owned()))
    }

    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }
}

fn find<'a>(snapshots: &'a HashMap<String, Snapshot>, name: &str) -> Answer<&'a Snapshot> {
    snapshots.get(name).ok_or_else(|| Error::Missing(name.to_owned()))
}

/// From the top.
fn layers_below(snapshots: &HashMap<String, Snapshot>, snapshot: &Snapshot) -> Answer<Vec<u64>> {
    let mut below = vec![];
    let mut parent = snapshot.parent.as_str();
    while !parent.is_empty() {
        let snapshot = find(snapshots, parent)?;
        below.extend(snapshot.layer);
        parent = &snapshot.parent;
    }
    Ok(below)
}

/// The chain ID of a layer that is about to be finished with this name and these labels.
fn chain_of(name: &str, labels: &BTreeMap<String, String>, snapshot: &Snapshot) -> Option<String> {
    labels.get(TARGET_LABEL).or(snapshot.labels.get(TARGET_LABEL)).cloned().or_else(|| chain_in(name))
}

/// The chain ID at the end of a finished layer's name. Builds don't give it as a label.
fn chain_in(name: &str) -> Option<String> {
    let last = name.rsplit('/').next()?;
    let is_hash = last.strip_prefix("sha256:").is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    is_hash.then(|| last.to_owned())
}

/// In the background, as there may be many files. What is left when the computer stops is deleted when the
/// store is opened.
fn delete(folder: PathBuf) {
    let gone = folder.with_extension(DELETED);
    if fs::rename(&folder, &gone).is_ok() {
        thread::spawn(move || fs::remove_dir_all(gone));
    }
}

/// Waits until what was removed is deleted, which takes a while and is done meanwhile.
pub fn wait_for_deletion(folder: &Path) -> Result<()> {
    let start = Instant::now();
    let is_going = |entry: io::Result<fs::DirEntry>| entry.is_ok_and(|entry| entry.path().extension().is_some_and(|end| end == DELETED));
    while fs::read_dir(folder.join("layers"))?.any(is_going) && start.elapsed() < TIME_TO_DELETE {
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// The folders of the layers that only one environment uses, by the environment's name. It reads what the service keeps.
pub fn of_one_environment(folder: &Path) -> Result<HashMap<String, Vec<PathBuf>>> {
    let mut users: HashMap<u64, HashSet<String>> = HashMap::new();
    for environment in fs::read_dir(folder.join("snapshots"))? {
        let environment = environment?;
        for file in fs::read_dir(environment.path())? {
            // It may be removed just now, or be written.
            let Some(snapshot) = fs::read(file?.path()).ok().and_then(|text| serde_json::from_slice::<Snapshot>(&text).ok()) else {
                continue;
            };
            if let Some(layer) = snapshot.layer {
                users.entry(layer).or_default().insert(environment.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut found: HashMap<_, Vec<_>> = HashMap::new();
    for (layer, users) in users {
        if users.len() == 1 {
            found.entry(users.into_iter().next().unwrap_or_default()).or_default().push(folder.join("layers").join(layer.to_string()));
        }
    }
    Ok(found)
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Adds up the space of the files below, each file once however many names it has.
fn measure(folder: &Path, seen: &mut HashSet<u64>, size: &mut (u64, u64)) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let file = entry.metadata()?;
        if seen.insert(file.ino()) {
            size.0 += file.blocks() * 512;
            size.1 += 1;
        }
        if file.is_dir() {
            measure(&entry.path(), seen, size)?;
        }
    }
    Ok(())
}
