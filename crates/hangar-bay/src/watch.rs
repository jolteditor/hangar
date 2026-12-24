//! Follows the bays and their environments, for programs that show them.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use hangar_proto::{EnvironmentInfo, Message, Reply, Request, Usage};
use hangar_types::{Bay, Environment};

use crate::{Bays, Settings, Status, Type, container, told};

/// How often it is looked whether there are other bays, and whether VMs run. That is only a look at a few files.
const PAUSE: Duration = Duration::from_secs(1);

/// How long the first answer waits for bays that don't say what environments they have.
const TIME_TO_ANSWER: Duration = Duration::from_secs(5);

/// How long a bay that can't be connected to is left alone.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(5);

/// What to tell of bays, each with all of those before.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub enum Follow {
    Bays,
    Environments,
    Usage,
}

/// A bay as it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub bay: Bay,
    /// None if it isn't followed, or if the bay is stopped.
    pub usage: Option<Usage>,
    pub environments: Vec<(Environment, Option<Usage>)>,
}

/// What a running bay said last.
#[derive(Clone)]
struct Said {
    usage: Option<Usage>,
    environments: Vec<(EnvironmentInfo, Option<Usage>)>,
}

enum Event {
    /// The container bays that run, if Docker can be asked.
    Containers(Option<Vec<String>>),
    Said(String, Said),
    /// The connection to the bay is gone.
    Ended(String),
}

impl Bays {
    /// Tells of all bays, and again soon after each change and every now and then, until it is told to stop. A bay that is
    /// stopped isn't started for it.
    pub fn watch(&self, follow: Follow, mut tell: impl FnMut(Vec<Found>) -> Result<ControlFlow<()>>) -> Result<()> {
        let (sender, events) = mpsc::channel();
        let start = Instant::now();
        let mut follows_docker = false;
        let mut containers = None;
        // Those that are connected to, with what they said once they did.
        let mut connected: HashMap<String, Option<Said>> = HashMap::new();
        let mut has_told = false;
        loop {
            let bays = self.all()?;
            if !follows_docker && self.has_docker && bays.iter().any(|settings| settings.bay_type == Type::Container) {
                follows_docker = true;
                containers = container::running().ok();
                let sender = sender.clone();
                thread::spawn(move || container::watch(|running| drop(sender.send(Event::Containers(running)))));
            }
            let mut found = vec![];
            let mut is_complete = true;
            for settings in bays {
                let status = self.status(&settings, containers.as_deref());
                let mut said = Said { usage: None, environments: vec![] };
                if follow >= Follow::Environments {
                    if status == Status::Running && !connected.contains_key(&settings.name) {
                        connected.insert(settings.name.clone(), None);
                        self.follow(settings.clone(), follow, sender.clone());
                    }
                    match connected.get(&settings.name) {
                        Some(Some(last)) if status == Status::Running => said = last.clone(),
                        _ => {
                            is_complete &= status != Status::Running;
                            said.environments = without_usage(self.remembered(&settings.name)?);
                        }
                    }
                }
                let environments = said.environments.into_iter().map(|(environment, usage)| (told(&settings.name, environment), usage));
                found.push(Found { bay: settings.told(status)?, usage: said.usage, environments: environments.collect() });
            }
            has_told |= is_complete || start.elapsed() > TIME_TO_ANSWER;
            if has_told && tell(found)?.is_break() {
                return Ok(());
            }

            let mut event = events.recv_timeout(PAUSE).ok();
            while let Some(happened) = event {
                match happened {
                    Event::Containers(running) => containers = running,
                    Event::Said(name, said) => drop(connected.insert(name, Some(said))),
                    Event::Ended(name) => drop(connected.remove(&name)),
                }
                event = events.try_recv().ok();
            }
        }
    }

    /// Passes on what the bay says, in the background.
    fn follow(&self, settings: Settings, follow: Follow, to: Sender<Event>) {
        let bays = self.clone();
        thread::spawn(move || {
            let name = settings.name.clone();
            if bays.pass(&settings, follow, &to).is_err() {
                thread::sleep(TIME_TO_ASK_AGAIN);
            }
            to.send(Event::Ended(name))
        });
    }

    fn pass(&self, settings: &Settings, follow: Follow, to: &Sender<Event>) -> Result<()> {
        let Some(mut connection) = self.connect_running(settings)? else { return Ok(()) };
        let request = if follow == Follow::Usage { Request::WatchUsage } else { Request::WatchEnvironments };
        Message::Request(request).write(&mut connection.writer)?;
        while let Some(Message::Reply(reply)) = Message::read(&mut connection.reader)? {
            let said = match reply {
                Reply::Environments(environments) => {
                    self.remember(&settings.name, &environments)?;
                    Said { usage: None, environments: without_usage(environments) }
                }
                Reply::Usage { bay, environments } => {
                    let environments = environments.into_iter().map(|(environment, usage)| (environment, Some(usage)));
                    Said { usage: Some(bay), environments: environments.collect() }
                }
                _ => break,
            };
            to.send(Event::Said(settings.name.clone(), said))?;
        }
        Ok(())
    }
}

fn without_usage(environments: Vec<EnvironmentInfo>) -> Vec<(EnvironmentInfo, Option<Usage>)> {
    environments.into_iter().map(|environment| (environment, None)).collect()
}
