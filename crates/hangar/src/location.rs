//! Where the bays are that a command is about: on this computer, or on a server.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::os::unix::net::UnixStream;
use std::sync::LazyLock;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use hangar_bay::{Bays, Connection, Follow, Found, New, Size, Status};
use hangar_link::{Refused, Server, carry, read};
use hangar_proto::{EnvironmentInfo, Message, Reply, Request, Usage};
use hangar_types::api::{Everything, NewBay, NewSize, Opening, Rebuild};
use hangar_types::{Bay, Environment, TEMPLATES, Template};
use tokio::runtime::Runtime;

use crate::bays::progress;

/// How often it is looked whether anyone still listens.
const PAUSE: Duration = Duration::from_secs(1);

/// How long a bay may take to shut down.
const TIME_TO_STOP: Duration = Duration::from_secs(40);

/// Carries connections in the background.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build();
    runtime.expect("the system can start threads")
});

pub enum Location {
    Here(Bays),
    Server(Remote),
}

/// A server that the person signed in to.
#[derive(Clone)]
pub struct Remote {
    pub name: String,
    pub server: Server,
}

impl Location {
    /// Follows what is deleted when the person is asked about it.
    pub fn described(&self) -> String {
        match self {
            Self::Here(_) => String::new(),
            Self::Server(remote) => format!(", on the server {}", remote.name),
        }
    }

    /// This computer's bays, for what only they can do.
    pub fn here(&self) -> Result<&Bays> {
        match self {
            Self::Here(bays) => Ok(bays),
            Self::Server(_) => bail!("A bay on a server can't share folders of this computer"),
        }
    }

    pub fn create(&self, new: New) -> Result<()> {
        match self {
            Self::Here(bays) => bays.create(new, &mut progress),
            Self::Server(remote) => {
                if !new.folders.is_empty() {
                    self.here()?;
                }
                let size = NewSize { memory: new.size.memory, processors: new.size.processors, disk: new.size.disk };
                let new = NewBay { name: new.name.to_owned(), bay_type: new.bay_type, template: new.template.to_owned(), size };
                remote.follow("/bays", &new)
            }
        }
    }

    pub fn rebuild(&self, name: &str, template: Option<String>) -> Result<()> {
        match self {
            Self::Here(bays) => bays.rebuild(name, template.as_deref(), None, &mut progress),
            Self::Server(remote) => remote.follow(&format!("/bays/{name}/rebuild"), &Rebuild { template }),
        }
    }

    /// Those with names, by name.
    pub fn templates(&self) -> Result<Vec<Template>> {
        match self {
            Self::Here(_) => {
                let mut names = TEMPLATES;
                names.sort_unstable();
                Ok(names.map(|name| Template { name: name.into(), image: None }).into())
            }
            Self::Server(remote) => remote.ask("GET", "/templates", &()),
        }
    }

    /// Tells whether the bay runs, and so still has its old size.
    pub fn resize(&self, name: &str, size: Size) -> Result<Status> {
        match self {
            Self::Here(bays) => bays.resize(name, size),
            Self::Server(remote) => {
                let size = NewSize { memory: size.memory, processors: size.processors, disk: size.disk };
                Ok(remote.ask::<Bay>("PUT", &format!("/bays/{name}/size"), &size)?.status)
            }
        }
    }

    pub fn start(&self, name: &str) -> Result<()> {
        match self {
            Self::Here(bays) => bays.start(name, &mut progress),
            Self::Server(remote) => remote.follow(&format!("/bays/{name}/start"), &()),
        }
    }

    pub fn stop(&self, name: &str) -> Result<()> {
        match self {
            Self::Here(bays) => bays.stop(name),
            Self::Server(remote) => remote.follow(&format!("/bays/{name}/stop"), &()),
        }
    }

    pub fn suspend(&self, name: &str) -> Result<()> {
        match self {
            Self::Here(bays) => bays.suspend(name),
            Self::Server(remote) => remote.follow(&format!("/bays/{name}/suspend"), &()),
        }
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match self {
            Self::Here(bays) => bays.remove(name),
            Self::Server(remote) => remote.ask("DELETE", &format!("/bays/{name}"), &()),
        }
    }

    /// All bays, by name.
    pub fn bays(&self) -> Result<Vec<Bay>> {
        match self {
            Self::Here(bays) => bays.list(),
            Self::Server(remote) => Ok(remote.everything()?.bays),
        }
    }

    /// The environments of all bays.
    pub fn environments(&self) -> Result<Vec<Environment>> {
        let bays = match self {
            Self::Here(bays) => bays,
            Self::Server(remote) => return Ok(remote.everything()?.environments),
        };
        thread::scope(|scope| {
            let threads: Vec<_> = bays
                .list()?
                .into_iter()
                .map(|bay| (bay.name.clone(), scope.spawn(move || bays.environments(&bay.name, bay.status))))
                .collect();
            let mut found = vec![];
            for (name, thread) in threads {
                found.extend(thread.join().map_err(|_| anyhow!("Couldn't ask the bay {name}"))??);
            }
            Ok(found)
        })
    }

    /// The bay with this name, or the only one if none is given.
    pub fn find(&self, name: Option<&str>) -> Result<String> {
        let remote = match self {
            Self::Here(bays) => return bays.find(name),
            Self::Server(remote) => remote,
        };
        let names: Vec<_> = remote.everything()?.bays.into_iter().map(|bay| bay.name).collect();
        match (name, names.as_slice()) {
            (Some(name), _) if names.iter().any(|found| found == name) => Ok(name.to_owned()),
            (Some(name), _) => bail!("There is no bay named {name} on the server {}", remote.name),
            (None, []) => bail!("There is no bay yet on the server {}. Make one with: hangar bay create NAME --type vm", remote.name),
            (None, [name]) => Ok(name.clone()),
            (None, _) => bail!("Say which bay: {}", names.join(", ")),
        }
    }

    /// Connects to the bay with this name, or to the only one. It is started if it is stopped.
    pub fn connect(&self, name: Option<&str>) -> Result<(String, Connection)> {
        match (self, name) {
            // The server says itself if there is no such bay.
            (Self::Server(remote), Some(name)) => Ok((name.to_owned(), remote.connect(name)?)),
            (Self::Server(remote), None) => {
                let name = self.find(None)?;
                let connection = remote.connect(&name)?;
                Ok((name, connection))
            }
            (Self::Here(bays), _) => {
                let name = bays.find(name)?;
                let connection = bays.connect(&name, &mut progress)?;
                Ok((name, connection))
            }
        }
    }

    /// Has the bay's environments be known when it is stopped, after they were changed.
    pub fn remember(&self, name: &str) -> Result<()> {
        match self {
            Self::Here(bays) => bays.environments(name, Status::Running).map(drop),
            Self::Server(_) => Ok(()),
        }
    }

    /// As [`Bays::watch`].
    pub fn watch(&self, follow: Follow, tell: impl FnMut(Vec<Found>) -> Result<ControlFlow<()>>) -> Result<()> {
        match self {
            Self::Here(bays) => bays.watch(follow, tell),
            Self::Server(remote) => remote.watch(follow, tell),
        }
    }
}

/// What a bay said that it and its environments use.
type Used = (Usage, Vec<(EnvironmentInfo, Usage)>);

enum Event {
    Everything(Everything),
    Used(String, Used),
    /// The connection to the bay is gone.
    Ended(String),
    /// That to the server is.
    Lost(anyhow::Error),
}

impl Remote {
    /// Says what to do if the session has ended.
    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        result.map_err(|error| match error.downcast_ref::<Refused>() {
            Some(Refused { status: 401, .. }) => anyhow!("{error}. Sign in with: hangar login {}", self.server.address()),
            _ => error,
        })
    }

    pub fn ask<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: &impl serde::Serialize) -> Result<T> {
        self.checked(self.server.ask(method, path, body))
    }

    /// Asks for something that takes a while, and tells the person how it goes.
    pub fn follow(&self, path: &str, body: &impl serde::Serialize) -> Result<()> {
        self.checked(self.server.follow(path, body, &mut progress))
    }

    fn everything(&self) -> Result<Everything> {
        self.ask("GET", "/bays", &())
    }

    fn connect(&self, name: &str) -> Result<Connection> {
        let start = Instant::now();
        loop {
            let (socket, architecture) = self.open(name)?;
            match hangar_bay::introduce_to(socket, &architecture) {
                // The bay is shutting down, and is started once it has.
                Err(error) if error.is::<std::io::Error>() && start.elapsed() < TIME_TO_STOP => thread::sleep(PAUSE / 4),
                connection => return connection.context("The connection to the bay was lost"),
            }
        }
    }

    /// Has a connection to the bay lead to a socket here. Also tells the architecture of the bay.
    fn open(&self, name: &str) -> Result<(UnixStream, String)> {
        let mut socket = self.checked(RUNTIME.block_on(self.server.open(&format!("/bays/{name}/connection"))))?;
        let architecture = loop {
            match RUNTIME.block_on(read(&mut socket))? {
                Some(Opening::Progress(text)) => progress(&text),
                Some(Opening::Ready { architecture }) => break architecture,
                Some(Opening::Failed(error)) => bail!(error),
                None => bail!("The connection to the server was lost"),
            }
        };
        let (ours, theirs) = UnixStream::pair()?;
        theirs.set_nonblocking(true)?;
        RUNTIME.spawn(async move { carry(socket, tokio::net::UnixStream::from_std(theirs)?).await });
        Ok((ours, architecture))
    }

    fn watch(&self, follow: Follow, mut tell: impl FnMut(Vec<Found>) -> Result<ControlFlow<()>>) -> Result<()> {
        let mut socket = self.checked(RUNTIME.block_on(self.server.open("/bays/watch")))?;
        let (sender, events) = channel();
        let to = sender.clone();
        RUNTIME.spawn(async move {
            loop {
                let event = match read(&mut socket).await {
                    Ok(Some(everything)) => Event::Everything(everything),
                    Ok(None) => Event::Lost(anyhow!("The connection to the server was lost")),
                    Err(error) => Event::Lost(error.context("The connection to the server was lost")),
                };
                let is_last = matches!(event, Event::Lost(_));
                if to.send(event).is_err() || is_last {
                    return;
                }
            }
        });
        let mut everything = None;
        // Those that are asked what they use, with what they said last.
        let mut asked: HashMap<String, Option<Used>> = HashMap::new();
        loop {
            match events.recv_timeout(PAUSE) {
                Ok(Event::Everything(new)) => everything = Some(new),
                Ok(Event::Used(name, used)) => drop(asked.insert(name, Some(used))),
                Ok(Event::Ended(name)) => drop(asked.remove(&name)),
                Ok(Event::Lost(error)) => return Err(error),
                Err(_) => {}
            }
            let Some(Everything { bays, environments }) = everything.clone() else { continue };
            if follow == Follow::Usage {
                for bay in bays.iter().filter(|bay| bay.status == Status::Running) {
                    if !asked.contains_key(&bay.name) {
                        asked.insert(bay.name.clone(), None);
                        self.follow_usage(bay.name.clone(), sender.clone());
                    }
                }
                // The bays that run haven't said it yet.
                if bays.iter().any(|bay| bay.status == Status::Running && asked.get(&bay.name).is_some_and(Option::is_none)) {
                    continue;
                }
            }
            if tell(found(bays, environments, &asked))?.is_break() {
                return Ok(());
            }
        }
    }

    /// Passes on what the bay says that it uses, in the background.
    fn follow_usage(&self, name: String, to: Sender<Event>) {
        let remote = self.clone();
        thread::spawn(move || {
            let pass = || -> Result<()> {
                let mut connection = remote.connect(&name)?;
                Message::Request(Request::WatchUsage).write(&mut connection.writer)?;
                while let Some(Message::Reply(Reply::Usage { bay, environments })) = Message::read(&mut connection.reader)? {
                    to.send(Event::Used(name.clone(), (bay, environments)))?;
                }
                Ok(())
            };
            let _ = pass().context("Couldn't ask the bay");
            // It may be about to stop.
            thread::sleep(PAUSE);
            to.send(Event::Ended(name))
        });
    }
}

fn found(bays: Vec<Bay>, environments: Vec<Environment>, asked: &HashMap<String, Option<Used>>) -> Vec<Found> {
    let of = |bay: Bay| {
        let used = asked.get(&bay.name).and_then(Option::as_ref).filter(|_| bay.status == Status::Running);
        let usage_of = |name: &str| Some(used?.1.iter().find(|(environment, _)| environment.name == name)?.1);
        let own = environments.iter().filter(|environment| environment.bay == bay.name);
        let environments = own.map(|environment| (environment.clone(), usage_of(&environment.name))).collect();
        Found { usage: used.map(|(usage, _)| *usage), environments, bay }
    };
    bays.into_iter().map(of).collect()
}
