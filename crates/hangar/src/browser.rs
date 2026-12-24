//! Has the person sign in with a browser.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};

/// The server knows of it for as long.
const TIME_TO_SIGN_IN: Duration = Duration::from_secs(10 * 60);

/// Browsers open connections that they may not use.
const TIME_TO_ASK: Duration = Duration::from_secs(30);

const PAGE: &str = "<!doctype html><html lang=en><meta charset=utf-8><title>Hangar</title><style>:root { color-scheme: light dark } \
                    body { font: 1rem/1.5 system-ui, sans-serif; max-width: 34rem; margin: 15vh auto; padding: 0 1rem }</style>\
                    <h1>Hangar</h1><p>Go on in the terminal. You can close this page.</p></html>";

/// Waits for the browser to bring a code.
pub struct Listener(TcpListener);

impl Listener {
    pub fn new() -> Result<Self> {
        Ok(Self(TcpListener::bind(("127.0.0.1", 0)).context("Couldn't wait for the browser. Use --no-browser")?))
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.0.local_addr()?.port())
    }

    pub fn wait(self) -> Result<String> {
        let (sender, codes) = channel();
        thread::spawn(move || {
            for connection in self.0.incoming().flatten() {
                let sender = sender.clone();
                thread::spawn(move || {
                    if let Some(code) = answer(connection) {
                        let _ = sender.send(code);
                    }
                });
            }
        });
        codes.recv_timeout(TIME_TO_SIGN_IN).context("Nobody signed in with the browser. If it is on another computer, use --no-browser")
    }
}

/// Answers a browser, and returns the code that it brought.
fn answer(mut connection: TcpStream) -> Option<String> {
    connection.set_read_timeout(Some(TIME_TO_ASK)).ok()?;
    let mut lines = BufReader::new(connection.try_clone().ok()?).lines();
    let code = lines.next()?.ok()?.strip_prefix("GET /?code=")?.split([' ', '&']).next()?.to_owned();
    // Otherwise the browser may find the connection broken.
    while lines.next()?.is_ok_and(|line| !line.is_empty()) {}
    let length = PAGE.len();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length:";
    let _ = write!(connection, "{head} {length}\r\n\r\n{PAGE}");
    Some(code)
}

/// Whether there is likely to be a browser on this computer that the person sees.
pub fn is_likely() -> bool {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    is_set("BROWSER") || !is_set("SSH_CONNECTION") && (cfg!(target_os = "macos") || is_set("DISPLAY") || is_set("WAYLAND_DISPLAY"))
}

pub fn open(address: &str) -> Result<()> {
    let usual = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let program = std::env::var("BROWSER").ok().filter(|program| !program.is_empty()).unwrap_or_else(|| usual.into());
    let mut command = Command::new(&program);
    command.arg(address).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command.spawn().with_context(|| format!("Couldn't run {program}")).map(drop)
}
