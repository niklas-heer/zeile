//! The local socket behind live sessions: `zeile live`, `zeile mcp` and agents that Agent
//! Studio starts all reach the running editor through it.
//!
//! The wire types are in [`zeile_protocol::live`]. This module moves them and keeps the
//! editor safe from the other end: every read, write, parse and wait happens on the
//! connection's own threads, every queue has a limit, and the UI thread only ever takes a
//! short lock. It also holds one rule the app cannot forget: until the app answers
//! `Hello` with `Welcome`, no other request reaches it.
//!
//! Each editor owns `<pid>.sock` and a `<pid>.json` sidecar in a private per-user
//! directory, so clients can list the running editors.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeile_protocol::live::{LIVE_PROTOCOL, LiveError, LiveRequest};

mod lines;
pub use lines::{Line, LineReader};

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod directory;
#[cfg(unix)]
mod key;
#[cfg(unix)]
mod server;
#[cfg(unix)]
pub use client::LiveClient;
#[cfg(unix)]
pub use directory::{live_instances, live_runtime_dir, live_secret};
#[cfg(unix)]
pub(crate) use key::KeySocket;
#[cfg(unix)]
pub use key::live_key;
#[cfg(unix)]
pub use server::LiveServer;

#[cfg(not(unix))]
mod unsupported;
#[cfg(not(unix))]
pub(crate) use unsupported::KeySocket;
#[cfg(not(unix))]
pub use unsupported::{
    LiveClient, LiveServer, live_instances, live_key, live_runtime_dir, live_secret,
};

#[cfg(all(test, unix))]
mod tests;

/// Names the socket of the editor that started an agent.
pub const LIVE_SOCKET_ENV: &str = "ZEILE_LIVE_SOCKET";
/// Names the socket where a program of an agent that Agent Studio started fetches its
/// token. Never the token itself: agents save what their commands print, and `env` prints
/// this.
pub const LIVE_KEY_ENV: &str = "ZEILE_LIVE_KEY";

/// Clients connected to one editor at a time.
pub const MAX_LIVE_CONNECTIONS: usize = 8;
/// Of those, clients that no one has let in yet. Keeps room for agents with a token.
pub const MAX_LIVE_STRANGERS: usize = 4;
/// Requests one client may have waiting for an answer.
pub const MAX_LIVE_IN_FLIGHT: usize = 16;
/// Longest client name, in characters.
pub const MAX_LIVE_CLIENT_NAME: usize = 60;

/// One connection to the editor. Never reused while the editor runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LiveConn(u64);

/// What [`LiveServer::try_recv`] hands to the app, in the order it happened.
#[derive(Debug)]
pub enum LiveEvent {
    Call(LiveInbound),
    /// The connection is gone. Sent once, and only for connections the app has seen.
    Closed(LiveConn),
}

/// A request to answer with [`LiveServer::reply`]. The first one on a connection is always
/// a checked `Hello`.
pub struct LiveInbound {
    pub conn: LiveConn,
    pub id: u64,
    pub request: LiveRequest,
}

impl fmt::Debug for LiveInbound {
    /// Leaves the request out: a `Hello` holds the token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveInbound")
            .field("conn", &self.conn)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A running editor that accepts live sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveInstance {
    pub pid: u32,
    /// The workspace root it was started with.
    pub root: PathBuf,
    /// Its version, such as `1.6.0`.
    pub zeile: String,
    #[serde(skip)]
    pub socket: PathBuf,
}

/// Why a client got no answer.
#[derive(Debug)]
pub enum LiveClientError {
    /// No editor listens there.
    NoEditor(String),
    /// The editor went away or closed the connection.
    Closed,
    /// No answer yet. It may still arrive: wait for the same id again.
    TimedOut,
    /// The editor answered with an error.
    Refused(Box<LiveError>),
    /// The message cannot be sent, or the answer makes no sense.
    Invalid(String),
}

impl fmt::Display for LiveClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEditor(why) | Self::Invalid(why) => f.write_str(why),
            Self::Closed => f.write_str("Zeile closed the connection"),
            Self::TimedOut => f.write_str("Zeile has not answered yet"),
            Self::Refused(error) => f.write_str(&error.message),
        }
    }
}

impl std::error::Error for LiveClientError {}

/// Checks what a client says about itself. The name and code appear in a prompt the person
/// trusts, so nothing that can disguise text gets through.
pub(crate) fn check_hello(protocol: u32, client: &str, code: Option<&str>) -> Result<(), String> {
    if protocol != LIVE_PROTOCOL {
        return Err(format!(
            "this Zeile speaks live protocol {LIVE_PROTOCOL}, the client speaks {protocol}. \
             Use the `zeile` that belongs to the running editor"
        ));
    }
    let plain = |c: char| {
        !c.is_control()
            && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    if client.trim().is_empty()
        || client.chars().count() > MAX_LIVE_CLIENT_NAME
        || !client.chars().all(plain)
    {
        return Err(format!(
            "`client` must be 1 to {MAX_LIVE_CLIENT_NAME} printable characters"
        ));
    }
    if code.is_some_and(|c| {
        !(4..=8).contains(&c.len())
            || !c
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    }) {
        return Err("`code` must be 4 to 8 capital letters or digits".into());
    }
    Ok(())
}
