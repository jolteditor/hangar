use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::{MissedTickBehavior, interval};
use tokio_tungstenite::tungstenite::Message;

use crate::Socket;

/// How often something is sent. Proxies end connections on which nothing is said for a minute.
pub(crate) const PING: Duration = Duration::from_secs(25);

/// Carries bytes between a connection to a bay and a stream until no more come from either side, or the other is gone. An empty
/// message says that no more come from there.
pub async fn carry(socket: Socket, stream: UnixStream) -> io::Result<()> {
    let (mut to_socket, mut from_socket) = socket.split();
    let (mut from_stream, mut to_stream) = stream.into_split();
    // Whether no more come from the stream, and from the connection.
    let ended = [AtomicBool::new(false), AtomicBool::new(false)];
    let sending = async {
        let mut buffer = vec![0; 64 << 10];
        let mut ping = interval(PING);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                read = from_stream.read(&mut buffer), if !ended[0].load(Relaxed) => {
                    // It fails if the other end was closed with something unread.
                    let count = read.unwrap_or(0);
                    ended[0].store(count == 0, Relaxed);
                    Message::binary(buffer[..count].to_vec())
                }
                _ = ping.tick() => Message::Ping(vec![].into()),
            };
            if to_socket.send(message).await.is_err() || ended.iter().all(|ended| ended.load(Relaxed)) {
                return;
            }
        }
    };
    let receiving = async {
        while let Some(Ok(message)) = from_socket.next().await {
            match message {
                Message::Binary(bytes) if bytes.is_empty() => {
                    // That fails if the other end is closed.
                    let _ = to_stream.shutdown().await;
                    ended[1].store(true, Relaxed);
                    if ended[0].load(Relaxed) {
                        break;
                    }
                }
                Message::Binary(bytes) => to_stream.write_all(&bytes).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        io::Result::Ok(())
    };
    tokio::select! {
        () = sending => Ok(()),
        result = receiving => result,
    }
}
