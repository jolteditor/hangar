//! The hosts that are connected, and what they are asked.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::http::StatusCode;
use futures_util::{SinkExt, StreamExt};
use hangar_link::host::{FromHost, Request};
use hangar_types::api::Event;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::timeout;

use crate::error::{Error, Result, refuse};

/// How long a host may say nothing. It sends something twice a minute.
const TIME_TO_HEAR: Duration = Duration::from_secs(90);

/// Hosts of one kind, by ID.
pub struct Peers<K> {
    connected: Mutex<HashMap<K, Peer>>,
    changed: Notify,
}

impl<K> Default for Peers<K> {
    fn default() -> Self {
        Self { connected: Mutex::default(), changed: Notify::new() }
    }
}

impl<K: Clone + Eq + Hash> Peers<K> {
    pub fn get(&self, id: &K) -> Option<Peer> {
        self.connected.lock().unwrap().get(id).cloned()
    }

    pub fn ids(&self) -> Vec<K> {
        self.connected.lock().unwrap().keys().cloned().collect()
    }

    /// Waits until the host is connected.
    pub async fn wait(&self, id: &K) -> Peer {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(peer) = self.get(id) {
                return peer;
            }
            changed.await;
        }
    }

    /// Ends the connection to the host.
    pub fn end(&self, id: &K) {
        if let Some(peer) = self.connected.lock().unwrap().remove(id) {
            peer.end();
        }
    }

    /// Has a host be connected for as long as it is. `is_new` is called once it can be asked, and `told` for what it says about itself.
    pub async fn serve<F: Future<Output = Result<()>>>(
        &self,
        id: K,
        socket: WebSocket,
        is_new: impl FnOnce(&Peer),
        told: impl Fn(FromHost) -> F,
    ) {
        let (peer, mut messages) = Peer::new();
        // One of an earlier connection, that is dead without having been noticed.
        if let Some(earlier) = self.connected.lock().unwrap().insert(id.clone(), peer.clone()) {
            earlier.end();
        }
        self.changed.notify_waiters();
        is_new(&peer);
        let (mut to_host, mut from_host) = socket.split();
        let sending = async {
            while let Some(Some(message)) = messages.recv().await {
                if to_host.send(Message::text(message)).await.is_err() {
                    break;
                }
            }
        };
        let receiving = async {
            while let Ok(Some(Ok(message))) = timeout(TIME_TO_HEAR, from_host.next()).await {
                let Message::Text(text) = message else { continue };
                match serde_json::from_str(&text) {
                    Ok(FromHost::Answer { id, event }) => peer.answered(id, event),
                    Ok(message) => {
                        if let Err(error) = told(message).await {
                            log::error!("Couldn't keep what a host said: {}", error.text());
                        }
                    }
                    Err(error) => log::warn!("A host said something that this server doesn't know: {error}"),
                }
            }
        };
        tokio::select! {
            () = sending => {}
            () = receiving => {}
        }
        peer.end();
        let mut connected = self.connected.lock().unwrap();
        if connected.get(&id).is_some_and(|now| Arc::ptr_eq(&now.0, &peer.0)) {
            connected.remove(&id);
        }
    }
}

/// A connected host.
#[derive(Clone)]
pub struct Peer(Arc<Inner>);

struct Inner {
    /// Takes what is to be sent, and None at the end.
    messages: UnboundedSender<Option<String>>,
    next: AtomicU64,
    /// Who waits for answers. None once the connection has ended.
    waiting: Mutex<Option<HashMap<u64, UnboundedSender<Event>>>>,
}

impl Peer {
    fn new() -> (Self, UnboundedReceiver<Option<String>>) {
        let (messages, receiver) = unbounded_channel();
        (Self(Arc::new(Inner { messages, next: AtomicU64::new(0), waiting: Mutex::new(Some(HashMap::new())) })), receiver)
    }

    fn end(&self) {
        // Those who wait learn of it by that.
        *self.0.waiting.lock().unwrap() = None;
        let _ = self.0.messages.send(None);
    }

    fn answered(&self, id: u64, event: Event) {
        let mut waiting = self.0.waiting.lock().unwrap();
        let Some(waiting) = waiting.as_mut() else { return };
        let is_last = !matches!(event, Event::Progress(_));
        if let Some(to) = waiting.get(&id) {
            let _ = to.send(event);
        }
        if is_last {
            waiting.remove(&id);
        }
    }

    pub fn ask(&self, task: &impl Serialize) -> Result<Answers> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::to_string(&Request { id, task: serde_json::to_value(task)? })?;
        let (sender, receiver) = unbounded_channel();
        if let Some(waiting) = self.0.waiting.lock().unwrap().as_mut() {
            waiting.insert(id, sender);
            let _ = self.0.messages.send(Some(request));
        }
        Ok(Answers(receiver))
    }
}

/// What a host answers to a request.
pub struct Answers(UnboundedReceiver<Event>);

impl Answers {
    /// Waits until it is done.
    pub async fn done(mut self, mut progress: impl FnMut(String)) -> Result<()> {
        loop {
            match self.0.recv().await {
                Some(Event::Progress(text)) => progress(text),
                Some(Event::Done) => return Ok(()),
                Some(Event::Failed(error)) => return Err(Error::new(StatusCode::UNPROCESSABLE_ENTITY, error)),
                None => refuse!(BAD_GATEWAY, "The connection to the bay's host was lost"),
            }
        }
    }
}

/// Passes on what comes from either side, until one is gone.
pub async fn join(one: WebSocket, other: WebSocket) {
    async fn pass(
        from: &mut (impl StreamExt<Item = std::result::Result<Message, axum::Error>> + Unpin),
        to: &mut (impl SinkExt<Message> + Unpin),
    ) {
        while let Some(Ok(message)) = from.next().await {
            let is_last = matches!(message, Message::Close(_));
            // Each side has its own pings.
            if !matches!(message, Message::Ping(_) | Message::Pong(_)) && to.send(message).await.is_err() || is_last {
                return;
            }
        }
        let _ = to.close().await;
    }
    let ((mut to_one, mut from_one), (mut to_other, mut from_other)) = (one.split(), other.split());
    tokio::select! {
        () = pass(&mut from_one, &mut to_other) => {}
        () = pass(&mut from_other, &mut to_one) => {}
    }
}
