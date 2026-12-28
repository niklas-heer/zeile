//! The editor's end against clients that behave badly, on real sockets.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zeile_protocol::live::{
    LiveAnswer, LiveError, LiveErrorCode, LiveModule, LiveOutcome, LivePicture, LiveReply,
    LiveRequest, LiveScope, LiveStatus, MAX_LIVE_LINE_BYTES,
};

use super::server::Patience;
use super::*;
use crate::test_support::TempDir;

const SOON: Duration = Duration::from_secs(10);

struct Editor {
    server: LiveServer,
    wakes: Arc<AtomicUsize>,
    dir: TempDir,
}

fn editor(patience: Patience) -> Editor {
    let dir = TempDir::new("live");
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    let server = LiveServer::start_with(
        dir.path(),
        Path::new("/work/demo"),
        "1.2.3",
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        patience,
    )
    .unwrap();
    Editor { server, wakes, dir }
}

impl Editor {
    fn event(&self) -> LiveEvent {
        let start = Instant::now();
        loop {
            if let Some(event) = self.server.try_recv() {
                return event;
            }
            assert!(start.elapsed() < SOON, "no event");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn call(&self) -> LiveInbound {
        match self.event() {
            LiveEvent::Call(call) => call,
            LiveEvent::Closed(conn) => panic!("{conn:?} closed"),
        }
    }

    fn raw(&self) -> Raw {
        let stream = UnixStream::connect(self.server.socket()).unwrap();
        // macOS refuses when the editor hung up already. Then no read waits either.
        let _ = stream.set_read_timeout(Some(SOON));
        Raw(BufReader::new(stream))
    }

    /// A connection that was let in.
    fn guest(&self) -> (Raw, LiveConn) {
        let mut raw = self.raw();
        raw.say(HELLO);
        let hello = self.call();
        assert!(self.server.reply(hello.conn, welcome(hello.id)));
        assert_eq!(raw.hear()["ok"]["kind"], "welcome");
        (raw, hello.conn)
    }

    fn quiet(&self) {
        std::thread::sleep(Duration::from_millis(50));
        assert!(self.server.try_recv().is_none());
    }
}

const HELLO: &str = r#"{"id":1,"op":"hello","protocol":1,"client":"Test","code":"AB12"}"#;

fn welcome(id: u64) -> LiveReply {
    LiveReply {
        id,
        outcome: LiveOutcome::Ok(LiveAnswer::Welcome {
            session: "s1".into(),
            scope: LiveScope::Interface,
            zeile: "1.2.3".into(),
            guide: String::new(),
        }),
    }
}

fn status(id: u64) -> LiveReply {
    LiveReply {
        id,
        outcome: LiveOutcome::Ok(LiveAnswer::Status(LiveStatus::default())),
    }
}

/// A client that can say anything.
struct Raw(BufReader<UnixStream>);

impl Raw {
    fn say(&mut self, line: &str) {
        let _ = self.0.get_mut().write_all(format!("{line}\n").as_bytes());
    }

    fn hear(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    fn hung_up(&mut self) -> bool {
        let mut rest = Vec::new();
        match self.0.read_to_end(&mut rest) {
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
        }
    }
}

fn code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or_default()
}

#[test]
fn the_list_follows_a_window_to_another_project() {
    let editor = editor(Patience::default());
    let sidecar = editor.server.socket().with_extension("json");
    let started = Instant::now();
    for at in 0..50 {
        editor.server.set_root(Path::new(&format!("/work/{at}")));
    }
    // Whoever looks meanwhile always finds the editor.
    while live_instances(editor.dir.path())[0].root != Path::new("/work/49") {
        assert!(started.elapsed() < SOON);
    }
    assert_eq!(std::fs::metadata(&sidecar).unwrap().mode() & 0o777, 0o600);
    assert!(LiveClient::connect(editor.server.socket()).is_ok());
    // Closing right after a switch leaves nothing behind.
    editor.server.set_root(Path::new("/work/last"));
    drop(editor.server);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!sidecar.exists());
}

#[test]
fn a_client_lists_connects_and_gets_answers() {
    let editor = editor(Patience::default());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().mode() & 0o777;
    assert_eq!(mode(editor.dir.path()), 0o700);
    assert_eq!(mode(editor.server.socket()), 0o600);

    let found = live_instances(editor.dir.path());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].pid, std::process::id());
    assert_eq!(found[0].root, Path::new("/work/demo"));
    assert_eq!(found[0].socket, editor.server.socket());
    let sidecar = found[0].socket.with_extension("json");
    assert_eq!(mode(&sidecar), 0o600);

    let mut client = LiveClient::connect(editor.server.socket()).unwrap();
    let hello = client
        .send(LiveRequest::Hello {
            protocol: 1,
            client: "Test".into(),
            token: Some("s3cret".into()),
            code: None,
        })
        .unwrap();
    let call = editor.call();
    assert!(!format!("{call:?}").contains("s3cret"));
    assert_eq!(
        editor.server.peer_pid(call.conn),
        cfg!(target_os = "linux").then(std::process::id)
    );
    // A slow person is not an error: the client can come back for the answer.
    assert!(matches!(
        client.wait(hello, Duration::from_millis(20)),
        Err(LiveClientError::TimedOut)
    ));
    editor.server.reply(call.conn, welcome(call.id));
    assert!(matches!(
        client.wait(hello, SOON),
        Ok(LiveAnswer::Welcome { .. })
    ));

    // Answers may come in any order, and each request gets one.
    let first = client.send(LiveRequest::Status).unwrap();
    let second = client.send(LiveRequest::Status).unwrap();
    let (a, b) = (editor.call(), editor.call());
    assert_eq!((a.id, b.id), (first, second));
    assert!(editor.server.reply(b.conn, status(b.id)));
    assert!(!editor.server.reply(b.conn, status(b.id)));
    assert!(matches!(
        client.wait(second, SOON),
        Ok(LiveAnswer::Status(_))
    ));
    assert!(editor.wakes.load(Ordering::SeqCst) >= 3);

    drop(client);
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == a.conn));
    assert!(!editor.server.reply(a.conn, status(a.id)));

    let socket = editor.server.socket().to_path_buf();
    drop(editor.server);
    assert!(!socket.exists() && !sidecar.exists());
    assert!(matches!(
        LiveClient::connect(&socket),
        Err(LiveClientError::NoEditor(_))
    ));
}

#[test]
fn nothing_reaches_the_app_before_the_person_agrees() {
    let editor = editor(Patience::default());
    let mut raw = editor.raw();
    raw.say(r#"{"id":4,"op":"status"}"#);
    let reply = raw.hear();
    assert_eq!((reply["id"].as_u64(), code(&reply)), (Some(4), "invalid"));
    raw.say(HELLO);
    let hello = editor.call();
    raw.say(r#"{"id":5,"op":"put","name":"x","source":""}"#);
    assert_eq!(code(&raw.hear()), "invalid");
    editor.quiet();

    editor.server.reply(
        hello.conn,
        LiveReply {
            id: hello.id,
            outcome: LiveOutcome::Error(LiveError::new(LiveErrorCode::Denied, "no")),
        },
    );
    assert_eq!(code(&raw.hear()), "denied");
    assert!(raw.hung_up());
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == hello.conn));
}

#[test]
fn a_hello_that_could_mislead_the_person_is_turned_away() {
    let editor = editor(Patience::default());
    for hello in [
        json!({"id":1,"op":"hello","protocol":99,"client":"Test"}),
        json!({"id":1,"op":"hello","protocol":1,"client":" "}),
        json!({"id":1,"op":"hello","protocol":1,"client":"a\nb"}),
        json!({"id":1,"op":"hello","protocol":1,"client":"evil\u{202e}liamg"}),
        json!({"id":1,"op":"hello","protocol":1,"client":"x".repeat(61)}),
        json!({"id":1,"op":"hello","protocol":1,"client":"Test","code":"ab 1"}),
    ] {
        let mut raw = editor.raw();
        raw.say(&hello.to_string());
        assert_eq!(code(&raw.hear()), "invalid", "{hello}");
        assert!(raw.hung_up());
    }
    editor.quiet();
}

#[test]
fn malformed_lines_get_an_answer_and_the_session_goes_on() {
    let editor = editor(Patience::default());
    let (mut raw, conn) = editor.guest();
    for (line, id) in [
        ("", 0),
        ("not json", 0),
        ("[1,2]", 0),
        (r#"{"id":7,"op":"format_disk"}"#, 7),
        (r#"{"id":8,"op":"put","name":"x"}"#, 8),
        (r#"{"id":-1,"op":"status"}"#, 0),
        (r#"{"id":9,"op":"hello","protocol":1,"client":"Test"}"#, 9),
    ] {
        raw.say(line);
        let reply = raw.hear();
        assert_eq!(
            (reply["id"].as_u64(), code(&reply)),
            (Some(id), "invalid"),
            "{line}"
        );
    }
    raw.0.get_mut().write_all(b"\xff\xfe\n").unwrap();
    assert_eq!(code(&raw.hear()), "invalid");
    raw.say(&"[".repeat(5000));
    assert_eq!(code(&raw.hear()), "invalid");

    raw.say(r#"{"id":10,"op":"status"}"#);
    let call = editor.call();
    assert_eq!((call.conn, call.id), (conn, 10));
}

#[test]
fn an_endless_line_ends_the_connection() {
    let editor = editor(Patience::default());
    let (mut raw, conn) = editor.guest();
    let stream = raw.0.get_ref().try_clone().unwrap();
    let flood = std::thread::spawn(move || {
        let chunk = [b'x'; 64 * 1024];
        let mut sent = 0usize;
        while (&stream).write_all(&chunk).is_ok() {
            sent += chunk.len();
        }
        sent
    });
    let reply = raw.hear();
    assert_eq!((reply["id"].as_u64(), code(&reply)), (Some(0), "invalid"));
    assert!(raw.hung_up());
    let sent = flood.join().unwrap();
    // Until the socket is closed for good, macOS takes what still arrives after the hang-up
    // and throws it away. The amount says nothing there.
    if !cfg!(target_os = "macos") {
        assert!(sent < MAX_LIVE_LINE_BYTES * 2);
    }
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == conn));
}

#[test]
fn a_source_over_its_limit_is_refused_with_the_limit() {
    let editor = editor(Patience::default());
    let (mut raw, _) = editor.guest();
    let source = "x".repeat(300 * 1024);
    raw.say(&json!({"id":2,"op":"put","name":"big","source":source}).to_string());
    let reply = raw.hear();
    assert_eq!(code(&reply), "invalid");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("262144")
    );
    editor.quiet();
}

#[test]
fn a_flood_hits_a_limit_and_leaves_the_rest_alone() {
    let editor = editor(Patience::default());
    let (mut raw, _) = editor.guest();
    for id in 100..100 + MAX_LIVE_IN_FLIGHT + 3 {
        raw.say(&format!(r#"{{"id":{id},"op":"status"}}"#));
    }
    for _ in 0..3 {
        assert_eq!(code(&raw.hear()), "limit");
    }
    let calls: Vec<_> = (0..MAX_LIVE_IN_FLIGHT).map(|_| editor.call()).collect();
    editor.quiet();
    raw.say(r#"{"id":100,"op":"status"}"#);
    assert_eq!(code(&raw.hear()), "invalid", "the id is still in use");
    editor.server.reply(calls[0].conn, status(calls[0].id));
    assert!(raw.hear()["ok"].is_object());
    raw.say(r#"{"id":100,"op":"status"}"#);
    assert_eq!(editor.call().id, 100);
}

#[test]
fn a_client_that_stops_reading_is_dropped_without_waiting() {
    let editor = editor(Patience {
        write: Duration::from_millis(100),
        ..Patience::default()
    });
    let (mut raw, conn) = editor.guest();
    let big = "x".repeat(900 * 1024);
    let mut slowest = Duration::ZERO;
    for id in 2..6 {
        raw.say(&format!(r#"{{"id":{id},"op":"status"}}"#));
        let call = editor.call();
        let answer = LiveReply {
            id: call.id,
            outcome: LiveOutcome::Ok(LiveAnswer::Text { text: big.clone() }),
        };
        let start = Instant::now();
        editor.server.reply(call.conn, answer);
        slowest = slowest.max(start.elapsed());
    }
    assert!(slowest < Duration::from_millis(50), "{slowest:?}");
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == conn));
}

#[test]
fn an_answer_over_the_limit_becomes_an_error() {
    let editor = editor(Patience::default());
    let (mut raw, _) = editor.guest();
    raw.say(r#"{"id":2,"op":"status"}"#);
    let call = editor.call();
    editor.server.reply(
        call.conn,
        LiveReply {
            id: 2,
            outcome: LiveOutcome::Ok(LiveAnswer::Text {
                text: "x".repeat(MAX_LIVE_LINE_BYTES),
            }),
        },
    );
    let reply = raw.hear();
    assert_eq!((reply["id"].as_u64(), code(&reply)), (Some(2), "limit"));
}

#[test]
fn a_picture_over_the_limit_costs_only_the_picture() {
    let editor = editor(Patience::default());
    let (mut raw, _) = editor.guest();
    raw.say(r#"{"id":2,"op":"picture","name":"timer"}"#);
    let call = editor.call();
    let module = LiveModule {
        view: "the outline".into(),
        picture: Some(Box::new(LivePicture {
            title: "x".repeat(MAX_LIVE_LINE_BYTES),
            ..LivePicture::default()
        })),
        ..LiveModule::default()
    };
    let outcome = LiveOutcome::Ok(LiveAnswer::Module(Box::new(module)));
    editor.server.reply(call.conn, LiveReply { id: 2, outcome });
    let module = &raw.hear()["ok"];
    assert_eq!(module["view"], "the outline", "{module}");
    assert!(module.get("picture").is_none());
    let why = module["diagnostics"][0]["message"].as_str().unwrap();
    assert!(why.contains("too much"), "{why}");
}

#[test]
fn a_client_may_think_but_not_stall() {
    let editor = editor(Patience {
        hello: Duration::from_millis(150),
        line: Duration::from_millis(150),
        ..Patience::default()
    });
    // Never says hello, not even when it keeps sending something.
    let mut silent = editor.raw();
    let mut dribble = editor.raw();
    let stream = dribble.0.get_ref().try_clone().unwrap();
    std::thread::spawn(move || {
        while (&stream).write_all(b" ").is_ok() {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert!(silent.hung_up() && dribble.hung_up());
    editor.quiet();

    let (mut raw, conn) = editor.guest();
    std::thread::sleep(Duration::from_millis(400));
    raw.say(r#"{"id":2,"op":"status"}"#);
    assert_eq!(editor.call().id, 2);
    raw.0.get_mut().write_all(b"{\"id\":3").unwrap();
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == conn));
}

#[test]
fn a_client_that_vanishes_takes_its_requests_along() {
    let editor = editor(Patience::default());
    let (mut raw, conn) = editor.guest();
    raw.say(r#"{"id":2,"op":"status"}"#);
    raw.0.get_mut().write_all(b"{\"id\":3,\"op\":\"st").unwrap();
    drop(raw);
    std::thread::sleep(Duration::from_millis(100));
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == conn));

    // One that leaves before the app ever looked leaves no trace.
    let mut raw = editor.raw();
    raw.say(HELLO);
    drop(raw);
    editor.quiet();
}

#[test]
fn connections_are_limited_and_come_back() {
    let editor = editor(Patience::default());
    let strangers: Vec<_> = (0..MAX_LIVE_STRANGERS).map(|_| editor.raw()).collect();
    let mut one_more = editor.raw();
    assert_eq!(code(&one_more.hear()), "limit");
    assert!(one_more.hung_up());
    drop(strangers);
    std::thread::sleep(Duration::from_millis(100));

    let mut guests: Vec<_> = (0..MAX_LIVE_CONNECTIONS).map(|_| editor.guest()).collect();
    assert_eq!(code(&editor.raw().hear()), "limit");
    // The place is free once the app knows that the client left.
    let (_, gone) = guests.pop().unwrap();
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == gone));
    editor.guest();
}

#[test]
fn the_app_can_end_a_session() {
    let editor = editor(Patience::default());
    let (mut raw, conn) = editor.guest();
    editor.server.close(conn);
    assert!(raw.hung_up());
    assert!(matches!(editor.event(), LiveEvent::Closed(c) if c == conn));
}

/// A socket nobody accepts connections on, as a crashed editor leaves it.
///
/// Closing a listener is not enough: a process that another test starts at that moment has
/// it open a little longer, and the socket still answers. This one never listened.
fn abandoned_socket(path: &Path) {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, socket};
    let socket = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
    bind(&socket, &SocketAddrUnix::new(path).unwrap()).unwrap();
}

#[test]
fn what_a_crashed_editor_left_is_cleared() {
    let dir = TempDir::new("live");
    let write = |pid: u32| {
        let sidecar = json!({"pid":pid,"root":"/gone","zeile":"1.0.0"}).to_string();
        dir.write(&format!("{pid}.json"), &sidecar);
        dir.path().join(format!("{pid}.sock"))
    };
    let stale = write(5_000_001);
    abandoned_socket(&stale);
    assert!(stale.exists());
    let alive = write(5_000_002);
    let _listener = UnixListener::bind(&alive).unwrap();

    let found = live_instances(dir.path());
    assert_eq!(found.iter().map(|i| i.pid).collect::<Vec<_>>(), [5_000_002]);
    assert!(!stale.exists() && !dir.path().join("5000001.json").exists());

    // The same process id again: the old socket does not get in the way.
    let own = write(std::process::id());
    abandoned_socket(&own);
    let server = LiveServer::start(dir.path(), Path::new("/new"), "2.0.0", Arc::new(|| {}));
    let server = server.unwrap();
    assert!(UnixStream::connect(server.socket()).is_ok());
}

#[test]
fn a_busy_editor_stays_in_the_list() {
    let dir = TempDir::new("live-busy");
    let pid = std::process::id();
    let socket = dir.path().join(format!("{pid}.sock"));
    let sidecar = json!({"pid":pid,"root":"/busy","zeile":"1.0.0"}).to_string();
    dir.write(&format!("{pid}.json"), &sidecar);
    let listener = UnixListener::bind(&socket).unwrap();
    // More than macOS lets wait in line. It refuses the last ones.
    let waiting: Vec<_> = (0..200).map(|_| UnixStream::connect(&socket)).collect();
    if cfg!(target_os = "macos") {
        assert!(waiting.iter().any(Result::is_err), "the line is full");
    }
    let editor = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        listener.set_nonblocking(true).unwrap();
        while listener.accept().is_ok() {}
        listener
    });
    let found = live_instances(dir.path());
    assert_eq!(found.iter().map(|i| i.pid).collect::<Vec<_>>(), [pid]);
    let _listener = editor.join().unwrap();
    assert!(LiveClient::connect(&socket).is_ok());
}

#[test]
fn what_a_running_process_left_is_kept_but_not_listed() {
    let dir = TempDir::new("live-kept");
    let socket = dir.path().join(format!("{}.sock", std::process::id()));
    abandoned_socket(&socket);
    assert!(live_instances(dir.path()).is_empty());
    assert!(socket.exists());
}

#[test]
fn a_directory_that_is_not_private_is_not_used() {
    let dir = TempDir::new("live-link");
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(LiveServer::start(&link, Path::new("/"), "1", Arc::new(|| {})).is_err());
}

/// Runs itself once more as the program an agent starts, in an environment of its own.
#[cfg(target_os = "macos")]
#[test]
fn a_client_with_another_environment_looks_where_the_editor_does() {
    const NAME: &str = "a_client_with_another_environment_looks_where_the_editor_does";
    let dir = live_runtime_dir().unwrap();
    if std::env::var_os("ZEILE_TEST_CLIENT").is_some() {
        println!("<{}>", dir.display());
        return;
    }
    let other = TempDir::new("live");
    let client = |set: &[&str]| {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", &format!("live::tests::{NAME}"), "--nocapture"]);
        cmd.env_clear().env("ZEILE_TEST_CLIENT", "1");
        for name in set {
            cmd.env(name, other.path());
        }
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    };
    let same = format!("<{}>", dir.display());
    for set in [&[][..], &["TMPDIR"], &["XDG_RUNTIME_DIR", "HOME"]] {
        let said = client(set);
        assert!(said.contains(&same), "{set:?}: {said}");
    }
}

#[test]
fn a_key_arrives_even_if_the_other_end_has_hung_up() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs.write_all(b"token").unwrap();
    drop(theirs);
    assert_eq!(super::key::read_key(ours).unwrap(), "token");
}

#[test]
fn secrets_are_long_and_differ() {
    let (a, b) = (live_secret().unwrap(), live_secret().unwrap());
    assert_eq!(a.len(), 64);
    assert_ne!(a, b);
}
