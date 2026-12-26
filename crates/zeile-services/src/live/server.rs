//! The editor's end of the socket.
//!
//! One thread accepts, and each connection has a reader and a writer. A client that floods
//! gets errors, one that stalls in the middle of a line or stops reading gets dropped, and
//! none of them can make [`LiveServer::try_recv`] or [`LiveServer::reply`] wait.

use std::collections::{HashMap, HashSet};
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use zeile_protocol::live::{
    LiveAnswer, LiveCall, LiveDiagnostic, LiveError, LiveErrorCode, LiveOutcome, LiveReply,
    LiveRequest, MAX_LIVE_LINE_BYTES, MAX_LIVE_SOURCE_BYTES,
};

use super::directory::{
    at_least_a_moment, own_uid, peer, private_dir, scan, sidecar_path, socket_path, write_sidecar,
};
use super::{
    Line, LineReader, LiveConn, LiveEvent, LiveInbound, LiveInstance, MAX_LIVE_CONNECTIONS,
    MAX_LIVE_IN_FLIGHT, MAX_LIVE_STRANGERS, check_hello,
};
use crate::Waker;

/// Answers one connection may have waiting for its writer. Above the number of open
/// requests, so only a client that does not read can fill it.
const MAX_UNSENT: usize = MAX_LIVE_IN_FLIGHT * 2;

/// How long a client may keep a thread waiting.
#[derive(Debug, Clone, Copy)]
pub(super) struct Patience {
    /// From connecting to a complete `Hello`.
    pub hello: Duration,
    /// From the first byte of a line to its end.
    pub line: Duration,
    /// For one write to make progress.
    pub write: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            hello: Duration::from_secs(5),
            line: Duration::from_secs(10),
            write: Duration::from_secs(5),
        }
    }
}

enum Outgoing {
    Reply(LiveReply),
    /// Send everything before this, then hang up.
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Connected, no `Hello` yet.
    Fresh,
    /// The app has the `Hello` with this id and has not answered it.
    Asked(u64),
    /// Let in.
    Open,
    /// Gone. The entry stays until the app takes [`LiveEvent::Closed`], so clients that
    /// come and go cannot pile up events.
    Closed,
}

struct Conn {
    stage: Stage,
    /// Only used to hang up. `None` once the reader stopped: macOS keeps a client that is
    /// writing waiting until the last handle is closed.
    stream: Option<UnixStream>,
    outgoing: Option<SyncSender<Outgoing>>,
    /// Requests the app has not answered.
    open: HashSet<u64>,
    /// The app took an event of this connection.
    seen: bool,
    pid: Option<u32>,
}

impl Conn {
    /// Queues without waiting. A full queue means the client stopped reading: hang up.
    fn send(&self, message: Outgoing) {
        if let Some(outgoing) = &self.outgoing
            && outgoing.try_send(message).is_err()
        {
            self.hang_up();
        }
    }

    fn hang_up(&self) {
        if let Some(stream) = &self.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

struct Shared {
    conns: Mutex<HashMap<LiveConn, Conn>>,
    events: Sender<LiveEvent>,
    waker: Waker,
    patience: Patience,
    /// What the sidecar should say.
    root: Mutex<PathBuf>,
    /// Taken while the sidecar is written, and `true` once it must be gone.
    removed: Mutex<bool>,
}

impl Shared {
    fn conns(&self) -> MutexGuard<'_, HashMap<LiveConn, Conn>> {
        lock(&self.conns)
    }

    fn emit(&self, event: LiveEvent) {
        if self.events.send(event).is_ok() {
            (self.waker)();
        }
    }

    /// Handles one line on the connection's reader thread. Only sound requests of clients
    /// that were let in reach the app. `false` ends the connection.
    fn receive(&self, id: LiveConn, line: &[u8]) -> bool {
        let call = match serde_json::from_slice::<LiveCall>(line) {
            Ok(call) => call,
            Err(e) => {
                // Clients match answers by id, so save it from an otherwise bad message.
                let call = serde_json::from_slice::<serde_json::Value>(line)
                    .ok()
                    .and_then(|v| v.get("id")?.as_u64())
                    .unwrap_or(0);
                return self.refuse(id, call, LiveErrorCode::Invalid, e.to_string());
            }
        };
        let event = {
            let mut conns = self.conns();
            let Some(conn) = conns.get_mut(&id) else {
                return false;
            };
            match conn.accept(&call) {
                Ok(()) => LiveEvent::Call(LiveInbound {
                    conn: id,
                    id: call.id,
                    request: call.request,
                }),
                Err((code, message)) => {
                    conn.send(refusal(call.id, code, message));
                    // A client that cannot introduce itself will not get better.
                    let hello = matches!(call.request, LiveRequest::Hello { .. });
                    if conn.stage == Stage::Fresh && hello {
                        conn.send(Outgoing::Close);
                    }
                    return true;
                }
            }
        };
        self.emit(event);
        true
    }

    fn refuse(&self, id: LiveConn, call: u64, code: LiveErrorCode, message: String) -> bool {
        let conns = self.conns();
        if let Some(conn) = conns.get(&id) {
            conn.send(refusal(call, code, message));
        }
        true
    }

    /// The reader stopped, whatever the reason.
    fn finish(&self, id: LiveConn) {
        {
            let mut conns = self.conns();
            let Some(conn) = conns.get_mut(&id) else {
                return;
            };
            // The writer sends what is queued and ends.
            conn.outgoing = None;
            conn.stream = None;
            if conn.stage == Stage::Fresh {
                conns.remove(&id);
                return;
            }
            conn.stage = Stage::Closed;
        }
        self.emit(LiveEvent::Closed(id));
    }
}

impl Conn {
    /// Whether the app gets to see `call`, and why not.
    fn accept(&mut self, call: &LiveCall) -> Result<(), (LiveErrorCode, String)> {
        let invalid = |message: &str| Err((LiveErrorCode::Invalid, message.to_owned()));
        match (self.stage, &call.request) {
            (
                Stage::Fresh,
                LiveRequest::Hello {
                    protocol,
                    client,
                    code,
                    ..
                },
            ) => {
                check_hello(*protocol, client, code.as_deref())
                    .map_err(|e| (LiveErrorCode::Invalid, e))?;
                self.stage = Stage::Asked(call.id);
            }
            (Stage::Fresh, _) => return invalid("the first message must be `hello`"),
            (Stage::Asked(_), _) => {
                return invalid("wait for the answer to `hello` before sending requests");
            }
            (Stage::Closed, _) => return invalid("this connection is closing"),
            (Stage::Open, LiveRequest::Hello { .. }) => {
                return invalid("this connection already has a session");
            }
            (Stage::Open, LiveRequest::Put { source, .. })
                if source.len() > MAX_LIVE_SOURCE_BYTES =>
            {
                return Err((
                    LiveErrorCode::Invalid,
                    format!(
                        "the source has {} bytes, the limit is {MAX_LIVE_SOURCE_BYTES}",
                        source.len()
                    ),
                ));
            }
            (Stage::Open, _) => {}
        }
        if self.open.contains(&call.id) {
            return invalid("another request with this id is still open");
        }
        if self.open.len() >= MAX_LIVE_IN_FLIGHT {
            return Err((
                LiveErrorCode::Limit,
                format!("{MAX_LIVE_IN_FLIGHT} requests are open. Wait for an answer first"),
            ));
        }
        self.open.insert(call.id);
        Ok(())
    }
}

fn refusal(id: u64, code: LiveErrorCode, message: impl Into<String>) -> Outgoing {
    Outgoing::Reply(LiveReply {
        id,
        outcome: LiveOutcome::Error(LiveError::new(code, message)),
    })
}

/// Accepts live sessions for one running editor. Dropping it closes every connection and
/// removes the socket.
pub struct LiveServer {
    shared: Arc<Shared>,
    events: Receiver<LiveEvent>,
    socket: PathBuf,
    sidecar: PathBuf,
    /// A byte tells the accepting thread to write the sidecar again. Closing it ends the
    /// thread.
    stop: Option<UnixStream>,
}

impl LiveServer {
    /// Listens in `dir`, normally [`super::live_runtime_dir`]. `root` and `version` are
    /// what clients see when they choose an editor. `waker` runs on a background thread
    /// whenever [`Self::try_recv`] has something new.
    pub fn start(dir: &Path, root: &Path, version: &str, waker: Waker) -> io::Result<Self> {
        Self::start_with(dir, root, version, waker, Patience::default())
    }

    pub(super) fn start_with(
        dir: &Path,
        root: &Path,
        version: &str,
        waker: Waker,
        patience: Patience,
    ) -> io::Result<Self> {
        private_dir(dir)?;
        let pid = std::process::id();
        let socket = socket_path(dir, pid);
        let sidecar = sidecar_path(dir, pid);
        // Bind under another name first. The final name then always has its permissions and
        // accepts connections, and a refusal there proves that the editor is gone.
        let draft = dir.join(format!("{pid}.sock.new"));
        let _ = fs::remove_file(&draft);
        let listener = UnixListener::bind(&draft)?;
        fs::set_permissions(&draft, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let mut instance = LiveInstance {
            pid,
            root: root.to_path_buf(),
            zeile: version.to_owned(),
            socket: socket.clone(),
        };
        write_sidecar(dir, &instance)?;
        fs::rename(&draft, &socket)?;

        let (events_tx, events) = mpsc::channel();
        let shared = Arc::new(Shared {
            conns: Mutex::new(HashMap::new()),
            events: events_tx,
            waker,
            patience,
            root: Mutex::new(root.to_path_buf()),
            removed: Mutex::new(false),
        });
        let (stop, stopped) = UnixStream::pair()?;
        let accepting = Arc::clone(&shared);
        let dir = dir.to_path_buf();
        thread::Builder::new()
            .name("live-accept".into())
            .spawn(move || {
                // Clears out what crashed editors left.
                scan(&dir, Some(pid));
                accept_loop(&accepting, &listener, &stopped, || {
                    instance.root.clone_from(&lock(&accepting.root));
                    let removed = lock(&accepting.removed);
                    if !*removed {
                        // Clients that choose by root find the old one, no worse than before.
                        let _ = write_sidecar(&dir, &instance);
                    }
                });
            })?;
        Ok(Self {
            shared,
            events,
            socket,
            sidecar,
            stop: Some(stop),
        })
    }

    /// The path to hand to an agent as [`super::LIVE_SOCKET_ENV`].
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The window shows another project now. Writes nothing on the calling thread.
    pub fn set_root(&self, root: &Path) {
        root.clone_into(&mut lock(&self.shared.root));
        if let Some(mut stop) = self.stop.as_ref() {
            let _ = stop.write(&[1]);
        }
    }

    /// The next event, without waiting. Requests of a client that has left are skipped.
    pub fn try_recv(&self) -> Option<LiveEvent> {
        loop {
            let event = self.events.try_recv().ok()?;
            let mut conns = self.shared.conns();
            match &event {
                LiveEvent::Call(call) => {
                    if let Some(conn) = conns.get_mut(&call.conn)
                        && conn.stage != Stage::Closed
                    {
                        conn.seen = true;
                        return Some(event);
                    }
                }
                LiveEvent::Closed(id) => {
                    if conns.remove(id).is_some_and(|conn| conn.seen) {
                        return Some(event);
                    }
                }
            }
        }
    }

    /// Answers a request, without waiting. `Welcome` lets the client in; an error as the
    /// answer to `Hello` hangs up. Returns `false` when the client is gone or the request
    /// was already answered.
    pub fn reply(&self, conn: LiveConn, reply: LiveReply) -> bool {
        let mut conns = self.shared.conns();
        let Some(conn) = conns.get_mut(&conn) else {
            return false;
        };
        if conn.stage == Stage::Closed || !conn.open.remove(&reply.id) {
            return false;
        }
        let mut turned_away = false;
        if conn.stage == Stage::Asked(reply.id) {
            match reply.outcome {
                LiveOutcome::Ok(LiveAnswer::Welcome { .. }) => conn.stage = Stage::Open,
                _ => turned_away = true,
            }
        }
        conn.send(Outgoing::Reply(reply));
        if turned_away {
            conn.send(Outgoing::Close);
        }
        true
    }

    /// Ends a connection after what is queued for it. [`LiveEvent::Closed`] follows.
    pub fn close(&self, conn: LiveConn) {
        if let Some(conn) = self.shared.conns().get(&conn) {
            conn.send(Outgoing::Close);
        }
    }

    /// The client's process, where the system tells (Linux). Unlike its name, a client
    /// cannot make this up.
    pub fn peer_pid(&self, conn: LiveConn) -> Option<u32> {
        self.shared.conns().get(&conn)?.pid
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        self.stop = None;
        for conn in self.shared.conns().values() {
            conn.hang_up();
        }
        let _ = fs::remove_file(&self.socket);
        let mut removed = lock(&self.shared.removed);
        *removed = true;
        let _ = fs::remove_file(&self.sidecar);
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `moved` runs when the window has another root.
fn accept_loop(
    shared: &Arc<Shared>,
    listener: &UnixListener,
    mut stopped: &UnixStream,
    mut moved: impl FnMut(),
) {
    let mut next = 0;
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
            // Without a byte the server was dropped.
            if !matches!(stopped.read(&mut [0; 16]), Ok(1..)) {
                return;
            }
            moved();
        }
        match listener.accept() {
            Ok((stream, _)) => {
                next += 1;
                admit(shared, LiveConn(next), stream);
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            // Out of file descriptors, most likely. The client stays in the backlog, so
            // wait instead of spinning.
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Starts the threads of a new connection, unless it may not connect.
fn admit(shared: &Arc<Shared>, id: LiveConn, stream: UnixStream) {
    let Ok(peer) = peer(&stream) else { return };
    if peer.uid != own_uid() || stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_write_timeout(Some(shared.patience.write));
    let (Ok(for_reader), Ok(for_writer)) = (stream.try_clone(), stream.try_clone()) else {
        return;
    };
    let (outgoing, unsent) = mpsc::sync_channel(MAX_UNSENT);
    {
        let mut conns = shared.conns();
        let strangers = conns
            .values()
            .filter(|c| matches!(c.stage, Stage::Fresh | Stage::Asked(_)))
            .count();
        if conns.len() >= MAX_LIVE_CONNECTIONS || strangers >= MAX_LIVE_STRANGERS {
            drop(conns);
            // Fits into the empty socket buffer, so this cannot hold up the next client.
            write_out(
                &for_writer,
                &refusal(0, LiveErrorCode::Limit, "too many live connections"),
            );
            return;
        }
        conns.insert(
            id,
            Conn {
                stage: Stage::Fresh,
                stream: Some(stream),
                outgoing: Some(outgoing),
                open: HashSet::new(),
                seen: false,
                pid: peer.pid,
            },
        );
    }
    let writer = thread::Builder::new()
        .name("live-write".into())
        .spawn(move || write_loop(&for_writer, &unsent));
    let reading = Arc::clone(shared);
    let reader = writer.and_then(|_| {
        thread::Builder::new()
            .name("live-read".into())
            .spawn(move || {
                read_loop(&reading, id, for_reader);
                reading.finish(id);
            })
    });
    if reader.is_err() {
        shared.conns().remove(&id);
    }
}

/// Reads until the client leaves, breaks the rules or runs out of time.
fn read_loop(shared: &Shared, id: LiveConn, stream: UnixStream) {
    let patience = shared.patience;
    let mut lines = LineReader::new(stream, MAX_LIVE_LINE_BYTES);
    let mut deadline = Some(Instant::now() + patience.hello);
    let mut greeted = false;
    loop {
        match lines.buffered() {
            Some(Line::Text(line)) => {
                if !shared.receive(id, &line) {
                    return;
                }
                greeted = greeted
                    || shared
                        .conns()
                        .get(&id)
                        .is_some_and(|c| c.stage != Stage::Fresh);
                if greeted {
                    deadline = None;
                }
                continue;
            }
            Some(_) => {
                shared.refuse(
                    id,
                    0,
                    LiveErrorCode::Invalid,
                    format!("a message may have at most {MAX_LIVE_LINE_BYTES} bytes"),
                );
                if let Some(conn) = shared.conns().get(&id) {
                    conn.send(Outgoing::Close);
                }
                return;
            }
            None => {}
        }
        // Someone who was let in may think for hours, but not in the middle of a line.
        if greeted {
            deadline = lines
                .in_line()
                .then(|| deadline.unwrap_or_else(|| Instant::now() + patience.line));
        }
        let wait = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if wait.is_some_and(|w| w.is_zero())
            || lines
                .get_ref()
                .set_read_timeout(wait.map(at_least_a_moment))
                .is_err()
        {
            break;
        }
        match lines.fill() {
            Ok(true) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Ok(false) | Err(_) => break,
        }
    }
    let _ = lines.get_ref().shutdown(Shutdown::Both);
}

fn write_loop(stream: &UnixStream, unsent: &Receiver<Outgoing>) {
    while let Ok(message) = unsent.recv() {
        if !write_out(stream, &message) {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

fn write_out(mut stream: &UnixStream, message: &Outgoing) -> bool {
    let Outgoing::Reply(reply) = message else {
        return false;
    };
    let encode = |reply: &LiveReply| serde_json::to_vec(reply).unwrap_or_default();
    let mut line = encode(reply);
    if line.len() > MAX_LIVE_LINE_BYTES
        && let LiveOutcome::Ok(LiveAnswer::Module(module)) = &reply.outcome
        && module.picture.is_some()
    {
        // The rest of the answer is worth having without it.
        let mut module = module.clone();
        module.picture = None;
        module.diagnostics.push(LiveDiagnostic {
            severity: "warning".into(),
            message: "The module draws too much to send for a picture.".into(),
            ..LiveDiagnostic::default()
        });
        line = encode(&LiveReply {
            id: reply.id,
            outcome: LiveOutcome::Ok(LiveAnswer::Module(module)),
        });
    }
    if line.is_empty() || line.len() > MAX_LIVE_LINE_BYTES {
        line = encode(&LiveReply {
            id: reply.id,
            outcome: LiveOutcome::Error(LiveError::new(
                LiveErrorCode::Limit,
                "the answer is too large to send. Ask for less at once",
            )),
        });
    }
    line.push(b'\n');
    stream.write_all(&line).is_ok()
}
