//! Follows the bays and their environments, for programs that show them.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use hangar_proto::{EnvironmentInfo, Message, Reply, Request};

use crate::{Bays, Settings, Status, Type, container};

/// How often it is looked whether there are other bays, and whether VMs run. That is only a look at a few files.
const PAUSE: Duration = Duration::from_secs(1);

/// How long the first answer waits for bays that don't say what environments they have.
const TIME_TO_ANSWER: Duration = Duration::from_secs(5);

/// How long a bay that can't be connected to is left alone.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(5);

/// A bay as it is now.
pub struct Found {
    pub settings: Settings,
    pub status: Status,
    /// None are found unless they are followed.
    pub environments: Vec<EnvironmentInfo>,
}

enum Event {
    /// The container bays that run, if Docker can be asked.
    Containers(Option<Vec<String>>),
    Environments(String, Vec<EnvironmentInfo>),
    /// The connection to the bay is gone.
    Ended(String),
}

impl Bays {
    /// Tells of all bays, and again soon after each change and every now and then, until it is told to stop. A bay that is
    /// stopped isn't started for it.
    pub fn watch(&self, with_environments: bool, mut tell: impl FnMut(Vec<Found>) -> Result<ControlFlow<()>>) -> Result<()> {
        let (sender, events) = mpsc::channel();
        let start = Instant::now();
        let mut follows_docker = false;
        let mut containers = None;
        // Those that are connected to, with their environments once they answered.
        let mut connected: HashMap<String, Option<Vec<EnvironmentInfo>>> = HashMap::new();
        let mut has_told = false;
        loop {
            let bays = self.all()?;
            if !follows_docker && bays.iter().any(|settings| settings.bay_type == Type::Container) {
                follows_docker = true;
                containers = container::running().ok();
                let sender = sender.clone();
                thread::spawn(move || container::watch(|running| drop(sender.send(Event::Containers(running)))));
            }
            let mut found = vec![];
            let mut is_complete = true;
            for settings in bays {
                let status = self.status(&settings, containers.as_deref());
                let mut environments = vec![];
                if with_environments {
                    if status == Status::Running && !connected.contains_key(&settings.name) {
                        connected.insert(settings.name.clone(), None);
                        self.follow(settings.clone(), sender.clone());
                    }
                    environments = match connected.get(&settings.name) {
                        Some(Some(environments)) if status == Status::Running => environments.clone(),
                        _ => {
                            is_complete &= status != Status::Running;
                            self.remembered(&settings.name)?
                        }
                    };
                }
                found.push(Found { settings, status, environments });
            }
            has_told |= is_complete || start.elapsed() > TIME_TO_ANSWER;
            if has_told && tell(found)?.is_break() {
                return Ok(());
            }

            let mut event = events.recv_timeout(PAUSE).ok();
            while let Some(happened) = event {
                match happened {
                    Event::Containers(running) => containers = running,
                    Event::Environments(name, environments) => drop(connected.insert(name, Some(environments))),
                    Event::Ended(name) => drop(connected.remove(&name)),
                }
                event = events.try_recv().ok();
            }
        }
    }

    /// Passes on what the bay says of its environments, in the background.
    fn follow(&self, settings: Settings, to: Sender<Event>) {
        let bays = self.clone();
        thread::spawn(move || {
            let name = settings.name.clone();
            if bays.pass_environments(&settings, &to).is_err() {
                thread::sleep(TIME_TO_ASK_AGAIN);
            }
            to.send(Event::Ended(name))
        });
    }

    fn pass_environments(&self, settings: &Settings, to: &Sender<Event>) -> Result<()> {
        let connection = match settings.bay_type {
            Type::Vm => self.machines.connect_running(settings)?,
            Type::Container => container::connect_running(settings)?,
        };
        let Some(mut connection) = connection else { return Ok(()) };
        Message::Request(Request::WatchEnvironments).write(&mut connection.writer)?;
        while let Some(Message::Reply(reply)) = Message::read(&mut connection.reader)? {
            if let Reply::Environments(environments) = reply {
                self.remember(&settings.name, &environments)?;
                to.send(Event::Environments(settings.name.clone(), environments))?;
            }
        }
        Ok(())
    }
}
