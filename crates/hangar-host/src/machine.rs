//! The host of a machine: makes room for bays, and starts a host for each.

use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use hangar_bay::{Bays, Type};
use hangar_link::Server;
use hangar_link::host::{FromHost, HOST, HostTask, Join, Joined, Login, Machine};
use hangar_types::Size;
use hangar_types::api::Event;
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::unbounded_channel;
use tokio::task::spawn_blocking;
use tokio::time::sleep;

use crate::asked::{self, Answer, Told};
use crate::bay;
use crate::place::{self, Place};

/// How often it is looked whether all bays have their hosts.
const PAUSE: Duration = Duration::from_secs(5);

/// What the machine knows of the server.
#[derive(Deserialize, Serialize)]
struct Settings {
    /// The host's name there.
    name: String,
    address: String,
    token: String,
}

/// What the machine keeps about a bay. The bay's host can't change it.
#[derive(Deserialize, Serialize)]
pub struct Record {
    /// Tells the bay's user on this machine from those of others.
    pub number: u32,
    pub size: Size,
}

/// Where everything is.
#[derive(Clone)]
pub struct Folders {
    /// Also has `templates` and `programs`.
    pub data: PathBuf,
    /// Has a folder for each bay, and a file with its [`Record`].
    pub bays: PathBuf,
    /// The socket by which the hosts of bays reach the server.
    pub server: PathBuf,
}

impl Folders {
    fn new(data: &Path) -> Result<Self> {
        let data = std::path::absolute(data)?;
        Ok(Self { bays: data.join("bays"), server: data.join("server.sock"), data })
    }

    pub fn bay(&self, id: &str) -> PathBuf {
        self.bays.join(id)
    }

    fn record(&self, id: &str) -> PathBuf {
        self.bays.join(format!("{id}.json"))
    }

    fn records(&self) -> Result<Vec<(String, Record)>> {
        let mut records = vec![];
        for file in fs::read_dir(&self.bays)? {
            let path = file?.path();
            if let Some(id) = path.file_name().and_then(|name| name.to_str()?.strip_suffix(".json")) {
                records.push((id.to_owned(), self.read(id)?));
            }
        }
        Ok(records)
    }

    fn read(&self, id: &str) -> Result<Record> {
        let path = self.record(id);
        serde_json::from_slice(&fs::read(&path)?).with_context(|| format!("Couldn't read {}", path.display()))
    }
}

/// Writes a file that only its owner can read, in one go.
fn write(path: &Path, contents: &impl Serialize) -> Result<()> {
    let new = path.with_extension("new");
    let _ = fs::remove_file(&new);
    let mut file = File::options().write(true).create_new(true).mode(0o600).open(&new)?;
    file.write_all(&serde_json::to_vec_pretty(contents)?)?;
    file.sync_all()?;
    Ok(fs::rename(new, path)?)
}

pub fn join(data: &Path, address: &str, code: &str, insecure: bool) -> Result<()> {
    let folders = Folders::new(data)?;
    let server = Server::new(address, None)?;
    if !insecure {
        server.check_encrypted()?;
    }
    DirBuilder::new().recursive(true).mode(0o711).create(&folders.bays).context("Couldn't make the folder for bays")?;
    let path = folders.data.join("host.json");
    if let Ok(earlier) = fs::read(&path)
        && serde_json::from_slice::<Settings>(&earlier)?.address != server.address()
        && !folders.records()?.is_empty()
    {
        bail!("This machine has bays of another server. Remove them there first");
    }
    let Joined { name, token } = server.ask("POST", "/hosts/join", &Join { code: code.to_owned() })?;
    write(&path, &Settings { name: name.clone(), address: server.address().to_owned(), token })?;
    println!("This machine is the host {name} of {}, once `hangar-host run` runs", server.address());
    Ok(())
}

#[derive(Clone)]
struct Host {
    folders: Folders,
    address: String,
    place: Arc<Place>,
    /// Has changes to the list of bays take turns.
    turn: Arc<Mutex<()>>,
}

pub fn run(data: &Path, unconfined: bool, allow: Vec<String>) -> Result<()> {
    let folders = Folders::new(data)?;
    let settings = match fs::read(folders.data.join("host.json")) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("This machine is no host of a server yet. For how to join one, run where you are signed in: hangar admin host add NAME")
        }
        settings => serde_json::from_slice::<Settings>(&settings.context("Couldn't read the host's settings")?)?,
    };
    for folder in ["templates", "programs"] {
        fs::create_dir_all(folders.data.join(folder))?;
    }
    // Bays' users have to get to what is below, but not to see what there is.
    for folder in [&folders.data, &folders.bays] {
        fs::set_permissions(folder, Permissions::from_mode(0o711))?;
    }
    Bays::open_in(&folders.data, &folders.data)?.prepare_programs()?;
    let server = Server::new(&settings.address, Some(settings.token))?;
    let place = Place::new(unconfined, &folders, allow)?;
    log::info!("This is the host {}", settings.name);

    let host = Host { folders, address: settings.address, place: Arc::new(place), turn: Arc::default() };
    let (memory, processors) = hangar_bay::computer()?;
    let disk = Some(place::disk(&host.folders.bays)?);
    let machine = Machine { architecture: std::env::consts::ARCH.to_owned(), memory, processors: processors.into(), disk };
    Runtime::new()?.block_on(async move {
        let (sender, messages) = unbounded_channel();
        let (mut interrupt, mut terminate) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
        let through = host.lead(&server)?;
        let hello = || Some(FromHost::Machine(machine.clone()));
        let start = |task, answer| host.start(task, answer);
        tokio::select! {
            _ = asked::serve(&server, HOST, Told(sender), messages, hello, start) => {}
            () = through => {}
            () = host.supervise() => {}
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        host.place.close();
        Ok(())
    })
}

impl Host {
    /// Has the hosts of bays reach the server by a socket, as confined ones can't dial it if its address is private. They encrypt what
    /// they say themselves.
    fn lead(&self, server: &Server) -> Result<impl Future<Output = ()> + use<>> {
        let path = &self.folders.server;
        let _ = fs::remove_file(path);
        let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("Couldn't make the socket {}", path.display()))?;
        fs::set_permissions(path, Permissions::from_mode(0o666))?;
        let address = (server.host(), server.port());
        Ok(async move {
            loop {
                let Ok((mut from, _)) = listener.accept().await else {
                    sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let address = address.clone();
                tokio::spawn(async move {
                    if let Ok(mut to) = tokio::net::TcpStream::connect(address).await {
                        let _ = to.set_nodelay(true);
                        let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                    }
                });
            }
        })
    }

    /// Has each bay have its host, also after the machine was started again.
    async fn supervise(&self) {
        loop {
            let host = self.clone();
            if let Ok(Err(error)) = spawn_blocking(move || host.start_all()).await {
                log::error!("Couldn't look after the bays: {error:#}");
            }
            sleep(PAUSE).await;
        }
    }

    fn start_all(&self) -> Result<()> {
        let _turn = self.turn.lock().unwrap();
        for (id, record) in self.folders.records()? {
            if let Err(error) = self.place.start(&self.folders, &id, &record) {
                log::error!("Couldn't start the host of the bay {id}: {error:#}");
            }
        }
        Ok(())
    }

    fn start(&self, task: HostTask, answer: Answer) {
        let host = self.clone();
        spawn_blocking(move || {
            let result = match task {
                HostTask::Prepare { template, login } => check_template(&template)
                    .and_then(|()| host.place.prepare(&host.folders, &template, login.as_ref(), &mut |text| answer.progress(text))),
                HostTask::Add { id, token, size } => host.add(&id, token, size),
                HostTask::Resize { id, size } => host.resize(&id, size),
                HostTask::Remove { id } => host.remove(&id),
                HostTask::Send { .. } => Err(anyhow!("Bays on this machine have its templates already")),
            };
            answer.end(result);
        });
    }

    fn add(&self, id: &str, token: String, size: Size) -> Result<()> {
        check(id)?;
        let _turn = self.turn.lock().unwrap();
        let number = self.folders.records()?.iter().map(|(_, record)| record.number).max().unwrap_or(0) + 1;
        let (folder, record) = (self.folders.bay(id), Record { number, size });
        DirBuilder::new().mode(0o700).create(&folder).context("Couldn't make the bay's folder")?;
        let settings = folder.join(bay::SETTINGS);
        write(&settings, &bay::Settings { address: self.address.clone(), token })?;
        self.place.own(&settings, number)?;
        // From here on, nothing may be written there as this user, who could be led elsewhere.
        self.place.own(&folder, number)?;
        write(&self.folders.record(id), &record)?;
        self.place.start(&self.folders, id, &record)
    }

    fn resize(&self, id: &str, size: Size) -> Result<()> {
        check(id)?;
        let _turn = self.turn.lock().unwrap();
        let record = Record { size, ..self.folders.read(id)? };
        write(&self.folders.record(id), &record)?;
        self.place.allow(id, size)
    }

    fn remove(&self, id: &str) -> Result<()> {
        check(id)?;
        // Nothing starts it again after that.
        {
            let _turn = self.turn.lock().unwrap();
            let _ = fs::remove_file(self.folders.record(id));
        }
        self.place.end(id)?;
        match fs::remove_dir_all(self.folders.bay(id)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error).context("Couldn't delete the bay's files"),
            _ => Ok(()),
        }
    }
}

/// It becomes part of paths.
fn check(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        bail!("This is no ID of a bay");
    }
    Ok(())
}

/// It becomes part of a command, in which systemd would replace variables.
pub fn check_template(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 500 || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:/@-".contains(&byte)) {
        bail!("This is no name of a template or an image");
    }
    Ok(())
}

/// Gets a template ready, and tells how it goes as an [`Event`] on each line. The input is the registry's login, or null.
pub fn prepare(common: &Path, template: &str) -> Result<()> {
    let tell = |event| println!("{}", serde_json::to_string(&event).unwrap_or_default());
    let login: Option<Login> = serde_json::from_reader(std::io::stdin()).context("Couldn't read the registry's login")?;
    let login = login.as_ref().map(|login| (&*login.name, &*login.password));
    let mut progress = |text: &str| tell(Event::Progress(text.to_owned()));
    let result = Bays::open_in(common, common)?.prepare_template(Type::Vm, template, login, &mut progress);
    tell(match result {
        Ok(()) => Event::Done,
        Err(error) => Event::Failed(format!("{error:#}")),
    });
    Ok(())
}
