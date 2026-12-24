//! How the `hangar` command and hosts reach a server: requests over HTTPS, and connections that are WebSockets.

mod carry;
pub mod host;
mod server;

pub use carry::carry;
pub use server::{Refused, Server, Socket, read, write};
