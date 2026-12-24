//! The connection on which the server asks for something.

use std::time::Duration;

use anyhow::{Result, bail};
use futures_util::{SinkExt, StreamExt};
use hangar_link::host::{FromHost, Request};
use hangar_link::{Server, Socket};
use hangar_types::api::Event;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::{interval, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

/// How often something is sent, and how long nothing may come.
const PING: Duration = Duration::from_secs(25);
const TIME_TO_HEAR: Duration = Duration::from_secs(90);

/// The longest time between two attempts to connect.
const LONGEST_PAUSE: Duration = Duration::from_secs(15);

/// Where answers go. It stays the same when the connection is lost and there is another.
#[derive(Clone)]
pub struct Told(pub UnboundedSender<FromHost>);

impl Told {
    pub fn tell(&self, message: FromHost) {
        let _ = self.0.send(message);
    }
}

/// How the task with this ID goes.
#[derive(Clone)]
pub struct Answer {
    id: u64,
    told: Told,
}

impl Answer {
    pub fn progress(&self, text: &str) {
        self.event(Event::Progress(text.to_owned()));
    }

    pub fn end(&self, result: Result<()>) {
        self.event(match result {
            Ok(()) => Event::Done,
            Err(error) => Event::Failed(format!("{error:#}")),
        });
    }

    fn event(&self, event: Event) {
        self.told.tell(FromHost::Answer { id: self.id, event });
    }
}

/// Stays connected to the server. Each time, `hello` tells what the server has to know first. `start` starts a task, and doesn't wait
/// for it.
pub async fn serve<T: DeserializeOwned>(
    server: &Server,
    path: &str,
    told: Told,
    mut messages: UnboundedReceiver<FromHost>,
    hello: impl Fn() -> Option<FromHost>,
    start: impl Fn(T, Answer),
) -> ! {
    let mut pause = Duration::from_millis(250);
    loop {
        match server.open(path).await {
            Ok(socket) => {
                pause = Duration::from_millis(250);
                log::info!("Connected to {}", server.address());
                let error = connected(socket, &told, &mut messages, &hello, &start).await.err();
                let error = error.map_or_else(String::new, |error| format!(": {error:#}"));
                log::warn!("The connection to the server was lost{error}");
            }
            Err(error) => log::warn!("{error:#}"),
        }
        sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

async fn connected<T: DeserializeOwned>(
    socket: Socket,
    told: &Told,
    messages: &mut UnboundedReceiver<FromHost>,
    hello: &impl Fn() -> Option<FromHost>,
    start: &impl Fn(T, Answer),
) -> Result<()> {
    // Answers to what was asked on an earlier connection. Nobody waits for them any more.
    while messages.try_recv().is_ok() {}
    if let Some(hello) = hello() {
        told.tell(hello);
    }
    let (mut to_server, mut from_server) = socket.split();
    let sending = async {
        let mut ping = interval(PING);
        loop {
            let message = tokio::select! {
                Some(message) = messages.recv() => Message::text(serde_json::to_string(&message)?),
                _ = ping.tick() => Message::Ping(vec![].into()),
            };
            to_server.send(message).await?;
        }
    };
    let receiving = async {
        while let Some(message) = timeout(TIME_TO_HEAR, from_server.next()).await? {
            let text = match message? {
                Message::Text(text) => text,
                Message::Close(_) => break,
                _ => continue,
            };
            let request: Request = serde_json::from_str(&text)?;
            let answer = Answer { id: request.id, told: told.clone() };
            match serde_json::from_value(request.task) {
                Ok(task) => start(task, answer),
                Err(_) => answer.end(Err(anyhow::anyhow!("The host is of an earlier version than the server, and can't do that"))),
            }
        }
        bail!("the server closed it")
    };
    tokio::select! {
        result = sending => result,
        result = receiving => result,
    }
}
