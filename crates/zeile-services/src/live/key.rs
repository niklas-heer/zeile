//! Hands the token of a turn to the `zeile mcp` an agent starts, past the agent itself.
//!
//! An agent only learns where to fetch the token. Whatever it writes down, such as its
//! configuration, its arguments or what a command like `env` printed, holds no secret.

use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};

use super::directory::{is_own_socket, own_uid, peer};

/// Longer than any token.
const MAX_KEY_BYTES: u64 = 256;

/// Gives the token to every program of this user that connects, until it is dropped. An
/// agent with helpers may start `zeile mcp` more than once in a turn.
pub(crate) struct KeySocket {
    /// Closing this end stops the thread.
    _stop: UnixStream,
}

impl KeySocket {
    /// Listens at `path`, which belongs in a directory only this user can enter.
    pub(crate) fn open(path: &Path, token: String) -> io::Result<Self> {
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        let (stop, stopped) = UnixStream::pair()?;
        thread::Builder::new()
            .name("zeile-live-key".into())
            .spawn(move || hand_out(&listener, &stopped, &token))?;
        Ok(Self { _stop: stop })
    }
}

fn hand_out(listener: &UnixListener, stopped: &UnixStream, token: &str) {
    loop {
        let mut fds = [
            PollFd::new(listener, PollFlags::IN),
            PollFd::new(stopped, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return,
        }
        if !fds[1].revents().is_empty() {
            return;
        }
        match listener.accept() {
            // So short a text fits the socket's buffer, so nobody can hold this up.
            Ok((mut stream, _)) => {
                if peer(&stream).is_ok_and(|peer| peer.uid == own_uid()) {
                    let _ = stream.write_all(token.as_bytes());
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            // Out of file descriptors, most likely.
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Fetches the token behind [`super::LIVE_KEY_ENV`]. Fails once the turn is over.
pub fn live_key(path: &Path) -> io::Result<String> {
    let stranger = || io::Error::new(ErrorKind::PermissionDenied, "it belongs to someone else");
    if path.exists() && !is_own_socket(path) {
        return Err(stranger());
    }
    let stream = UnixStream::connect(path)?;
    if peer(&stream)?.uid != own_uid() {
        return Err(stranger());
    }
    read_key(stream)
}

pub(super) fn read_key(stream: UnixStream) -> io::Result<String> {
    match stream.set_read_timeout(Some(Duration::from_secs(5))) {
        // macOS says this when the other end has already written the token and hung up.
        // Nothing is left to wait for then.
        Err(e) if e.kind() == ErrorKind::InvalidInput => {}
        set => set?,
    }
    let mut token = String::new();
    stream.take(MAX_KEY_BYTES).read_to_string(&mut token)?;
    if token.is_empty() {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(token)
}
