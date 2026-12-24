//! Carries many TCP connections over one, for the ports of an environment. Both sides use this.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use crate::{Link, Message, Window};

/// How many bytes may be on their way in each connection and direction. Someone who doesn't read holds
/// up only their own connection.
const WINDOW: usize = 1 << 20;

pub struct Links {
    to: Mutex<Box<dyn Write + Send>>,
    open: Mutex<HashMap<u32, Arc<Open>>>,
    last: AtomicU32,
}

struct Open {
    /// Set once there is a connection.
    stream: OnceLock<TcpStream>,
    /// Bytes for the stream, and none at their end.
    incoming: Sender<Option<Vec<u8>>>,
    window: Window,
    /// How many of the two directions have ended.
    ended: AtomicUsize,
}

impl Links {
    pub fn new(to: Box<dyn Write + Send>) -> Arc<Self> {
        Arc::new(Self { to: Mutex::new(to), open: Mutex::default(), last: AtomicU32::new(0) })
    }

    /// Has the other side connect to the port, and passes on what comes and goes.
    pub fn carry(self: &Arc<Self>, stream: TcpStream, port: u16) {
        let id = self.last.fetch_add(1, Ordering::Relaxed);
        let links = self.clone();
        self.open(id, move || {
            links.send(id, Link::Open(port));
            Ok(stream)
        });
    }

    /// Reads what the other side sends, until it is gone. `connect` finds what it wants to reach, and
    /// `failed` gets to know why the other side couldn't.
    pub fn serve(
        self: &Arc<Self>,
        mut from: impl Read,
        connect: impl Fn(u16) -> Result<TcpStream, String> + Clone + Send + 'static,
        failed: impl Fn(&str),
    ) {
        while let Ok(Some(message)) = Message::read(&mut from) {
            let Message::Link(id, message) = message else { continue };
            if let Link::Open(port) = message {
                let connect = connect.clone();
                self.open(id, move || connect(port));
                continue;
            }
            // One that ended on this side may still get some.
            let Some(open) = self.open.lock().unwrap().get(&id).cloned() else { continue };
            match message {
                Link::Data(bytes) => drop(open.incoming.send(Some(bytes))),
                Link::End => drop(open.incoming.send(None)),
                Link::Taken(count) => open.window.free(count as usize),
                Link::Closed(error) => {
                    self.open.lock().unwrap().remove(&id);
                    open.close();
                    if !error.is_empty() {
                        failed(&error);
                    }
                }
                Link::Open(_) => {}
            }
        }
        for (_, open) in self.open.lock().unwrap().drain() {
            open.close();
        }
    }

    /// What comes before there is a connection waits for it.
    fn open(self: &Arc<Self>, id: u32, connect: impl FnOnce() -> Result<TcpStream, String> + Send + 'static) {
        let (incoming, bytes) = channel();
        let open = Arc::new(Open { stream: OnceLock::new(), incoming, window: Window::new(WINDOW), ended: AtomicUsize::new(0) });
        self.open.lock().unwrap().insert(id, open.clone());
        let links = self.clone();
        thread::spawn(move || {
            let streams = connect().and_then(|stream| {
                let _ = stream.set_nodelay(true);
                let copies = stream.try_clone().and_then(|from| Ok((from, stream.try_clone()?)));
                let _ = open.stream.set(stream);
                copies.map_err(|error| error.to_string())
            });
            let (from, to) = match streams {
                Ok(streams) => streams,
                Err(error) => return links.close(id, &error),
            };
            if !links.open.lock().unwrap().contains_key(&id) {
                // The other side gave up meanwhile.
                return open.close();
            }
            let (outgoing, its) = (links.clone(), open.clone());
            thread::spawn(move || outgoing.read(id, &its, from));
            links.write(id, &open, to, bytes);
        });
    }

    fn read(&self, id: u32, open: &Open, mut from: TcpStream) {
        let mut buffer = vec![0; 32 << 10];
        loop {
            match from.read(&mut buffer) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return self.close(id, ""),
                Ok(0) => {
                    self.send(id, Link::End);
                    return self.end(id, open);
                }
                Ok(count) => {
                    if !open.window.take(count) {
                        return;
                    }
                    self.send(id, Link::Data(buffer[..count].to_vec()));
                }
            }
        }
    }

    fn write(&self, id: u32, open: &Open, mut to: TcpStream, bytes: Receiver<Option<Vec<u8>>>) {
        while let Ok(Some(bytes)) = bytes.recv() {
            if to.write_all(&bytes).is_err() {
                return self.close(id, "");
            }
            self.send(id, Link::Taken(bytes.len() as u32));
        }
        let _ = to.shutdown(Shutdown::Write);
        self.end(id, open);
    }

    /// Notes the end of one direction.
    fn end(&self, id: u32, open: &Open) {
        if open.ended.fetch_add(1, Ordering::Relaxed) == 1 {
            self.open.lock().unwrap().remove(&id);
        }
    }

    fn close(&self, id: u32, error: &str) {
        let open = self.open.lock().unwrap().remove(&id);
        if let Some(open) = open {
            open.close();
            self.send(id, Link::Closed(error.to_owned()));
        }
    }

    /// If it fails, the other side is gone, which `serve` finds out.
    fn send(&self, id: u32, message: Link) {
        let _: io::Result<()> = Message::Link(id, message).write(&mut *self.to.lock().unwrap());
    }
}

impl Open {
    /// Ends both threads.
    fn close(&self) {
        let _ = self.incoming.send(None);
        self.window.close();
        if let Some(stream) = self.stream.get() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}
