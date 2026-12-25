//! A client's end of the socket, for `zeile live` and `zeile mcp`.

use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use zeile_protocol::live::{
    LiveAnswer, LiveCall, LiveOutcome, LiveReply, LiveRequest, MAX_LIVE_LINE_BYTES,
};

use super::directory::{at_least_a_moment, is_own_socket, own_uid, peer};
use super::{Line, LineReader, LiveClientError};

/// A blocking connection to one editor.
pub struct LiveClient {
    lines: LineReader<UnixStream>,
    last_id: u64,
}

impl LiveClient {
    pub fn connect(socket: &Path) -> Result<Self, LiveClientError> {
        // The first message may carry a token, so make sure who gets it.
        if socket.exists() && !is_own_socket(socket) {
            return Err(LiveClientError::NoEditor(
                "the live socket belongs to someone else".into(),
            ));
        }
        // Without the path: this ends up in the transcripts of agents.
        let gone = |e: &dyn std::fmt::Display| {
            LiveClientError::NoEditor(format!("the Zeile to talk to is not running ({e})"))
        };
        let stream = UnixStream::connect(socket).map_err(|e| gone(&e))?;
        let peer = peer(&stream).map_err(|e| gone(&e))?;
        if peer.uid != own_uid() {
            return Err(gone(&"it belongs to someone else"));
        }
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        Ok(Self {
            lines: LineReader::new(stream, MAX_LIVE_LINE_BYTES),
            last_id: 0,
        })
    }

    /// Sends a request and returns the id to [`Self::wait`] for.
    pub fn send(&mut self, request: LiveRequest) -> Result<u64, LiveClientError> {
        self.last_id += 1;
        let id = self.last_id;
        let mut line = serde_json::to_vec(&LiveCall { id, request })
            .map_err(|e| LiveClientError::Invalid(e.to_string()))?;
        if line.len() > MAX_LIVE_LINE_BYTES {
            return Err(LiveClientError::Invalid(format!(
                "the message has {} bytes, the limit is {MAX_LIVE_LINE_BYTES}",
                line.len()
            )));
        }
        line.push(b'\n');
        // On failure still read: the editor may have said why it hung up.
        let _ = self.lines.get_ref().write_all(&line);
        Ok(id)
    }

    /// Waits for the answer to `id`. Answers to other requests that arrive meanwhile are
    /// dropped, so wait for one at a time.
    pub fn wait(&mut self, id: u64, timeout: Duration) -> Result<LiveAnswer, LiveClientError> {
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(line) = self.lines.buffered() {
                let Line::Text(line) = line else {
                    return Err(LiveClientError::Closed);
                };
                let reply: LiveReply = serde_json::from_slice(&line).map_err(|e| {
                    LiveClientError::Invalid(format!(
                        "Zeile sent an answer this version cannot read ({e})"
                    ))
                })?;
                match reply.outcome {
                    // Id 0 is about the connection, not about one request.
                    LiveOutcome::Error(error) if reply.id == id || reply.id == 0 => {
                        return Err(LiveClientError::Refused(Box::new(error)));
                    }
                    LiveOutcome::Ok(answer) if reply.id == id => return Ok(answer),
                    _ => {}
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LiveClientError::TimedOut);
            }
            let _ = self
                .lines
                .get_ref()
                .set_read_timeout(Some(at_least_a_moment(left)));
            match self.lines.fill() {
                Ok(true) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Ok(false) | Err(_) => return Err(LiveClientError::Closed),
            }
        }
    }

    pub fn call(
        &mut self,
        request: LiveRequest,
        timeout: Duration,
    ) -> Result<LiveAnswer, LiveClientError> {
        let id = self.send(request)?;
        self.wait(id, timeout)
    }
}
