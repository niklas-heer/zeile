//! `zeile live` and `zeile mcp` against a small editor on a real socket.
//!
//! The editor here compiles and runs modules with the real plugin host, so errors, views
//! and state are what a client gets from Zeile. To try a real agent on it, run
//! `ZEILE_FAKE_EDITOR=600 cargo test -p zeile-app fake_editor_for_real_agents -- --ignored --nocapture`.

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use zeile_plugin_host::{CapabilityLockfile, HostSnapshot, PluginBrokerPolicy, PluginSupervisor};
use zeile_protocol::PluginEvent;
use zeile_protocol::live::{LiveModuleSummary, LivePicture, LiveReply, LiveTiming};
use zeile_services::live::{LiveConn, LiveEvent, LiveInbound, LiveServer};
use zeile_ui_rune::PictureLook;

use super::*;

const TOKEN: &str = "f00dfeedf00dfeed";

/// What the person at the fake editor does about a client without a token.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Person {
    Allows,
    Denies,
    /// Allows after this time.
    Hesitates(Duration),
}

struct Module {
    source: String,
    generation: u64,
    place: LivePlace,
    earlier: Vec<String>,
}

struct Model {
    person: Person,
    host: PluginSupervisor,
    modules: BTreeMap<String, Module>,
    style: BTreeMap<String, Value>,
    sheet: StyleSheet,
    keys: BTreeMap<String, String>,
    /// Requests in the order they came, without the token.
    log: Arc<Mutex<Vec<LiveRequest>>>,
    verbose: bool,
}

impl Model {
    fn answer(&mut self, request: LiveRequest) -> Result<LiveAnswer, LiveError> {
        let err = |code, message: &str| Err(LiveError::new(code, message));
        match request {
            LiveRequest::Hello { .. } => unreachable!("answered before"),
            LiveRequest::Status => Ok(LiveAnswer::Status(LiveStatus {
                modules: self
                    .modules
                    .iter()
                    .map(|(name, m)| LiveModuleSummary {
                        name: name.clone(),
                        generation: m.generation,
                        health: LiveHealth::Running,
                        place: m.place.clone(),
                        session: "s1".into(),
                    })
                    .collect(),
                style: self.style.clone(),
                sheet: self.sheet.clone(),
                keys: self.keys.clone(),
                keys_waiting: BTreeMap::new(),
                ..LiveStatus::default()
            })),
            LiveRequest::Api { query } => Ok(LiveAnswer::Text {
                text: guide::api(&query),
            }),
            LiveRequest::Source { name } => {
                let live = live_plugin_name(&name).and_then(|n| self.modules.get(&n));
                match live
                    .map(|m| m.source.as_str())
                    .or_else(|| zeile_protocol::builtin_plugin_source(&name))
                {
                    Some(text) => Ok(LiveAnswer::Text { text: text.into() }),
                    None => err(LiveErrorCode::NotFound, "no such module"),
                }
            }
            LiveRequest::Put {
                name,
                source,
                base,
                place,
                ..
            } => {
                let Some(name) = live_plugin_name(&name) else {
                    return err(LiveErrorCode::Invalid, "not a module name");
                };
                let current = self.modules.get(&name).map(|m| m.generation);
                if current.is_none() && base.is_some() {
                    return err(LiveErrorCode::NotFound, "not running any more");
                }
                if current != base {
                    return Err(LiveError {
                        current,
                        ..LiveError::new(LiveErrorCode::Stale, "the module changed since `base`")
                    });
                }
                self.load(&name, &source)?;
                let module = self.modules.entry(name.clone()).or_insert(Module {
                    source: String::new(),
                    generation: 0,
                    place: LivePlace::Right,
                    earlier: Vec::new(),
                });
                module.generation += 1;
                module.place = place.unwrap_or(module.place.clone());
                module
                    .earlier
                    .push(std::mem::replace(&mut module.source, source));
                self.show(&name, Vec::new())
            }
            LiveRequest::Bind { keys } => {
                for (key, command) in keys {
                    match command {
                        Some(command) => self.keys.insert(key, command),
                        None => self.keys.remove(&key),
                    };
                }
                self.answer(LiveRequest::Status)
            }
            LiveRequest::Style { settings, sheet } => {
                self.style.extend(settings);
                self.sheet.patch(&sheet);
                Ok(LiveAnswer::Text {
                    text: "changed".into(),
                })
            }
            LiveRequest::Eval { expression, .. } => {
                match zeile_plugin_host::playground::evaluate("", &expression) {
                    Ok(text) => Ok(LiveAnswer::Text { text }),
                    Err(e) => err(LiveErrorCode::Compile, &e),
                }
            }
            LiveRequest::Look { name: Some(name) } => {
                self.show(&live_plugin_name(&name).unwrap_or(name), Vec::new())
            }
            LiveRequest::Picture { name } => {
                let name = live_plugin_name(&name).unwrap_or(name);
                let mut answer = self.show(&name, Vec::new())?;
                if let (LiveAnswer::Module(m), Some(view)) = (&mut answer, self.host.view(&name)) {
                    m.picture = Some(Box::new(LivePicture {
                        panel: Some(view.panel.clone()),
                        size: [316.0, 500.0],
                        look: serde_json::to_value(PictureLook::default()).unwrap(),
                        ..LivePicture::default()
                    }));
                }
                Ok(answer)
            }
            LiveRequest::Look { name: None } => Ok(LiveAnswer::Text {
                text: "window 1200 × 800".into(),
            }),
            LiveRequest::Send { name, action } => {
                let name = live_plugin_name(&name).unwrap_or(name);
                if !self.modules.contains_key(&name) {
                    return err(LiveErrorCode::NotFound, "no such module");
                }
                let snapshot = HostSnapshot::default();
                self.host
                    .dispatch_event(&name, PluginEvent::Action(action), &snapshot);
                let _ = self.host.refresh_view(&name, &snapshot);
                self.show(&name, Vec::new())
            }
            LiveRequest::Undo { name } => {
                let name = name
                    .and_then(|n| live_plugin_name(&n))
                    .or_else(|| self.modules.keys().next().cloned())
                    .unwrap_or_default();
                let earlier = self.modules.get_mut(&name).and_then(|m| m.earlier.pop());
                match earlier {
                    Some(source) if !source.is_empty() => {
                        self.load(&name, &source)?;
                        if let Some(m) = self.modules.get_mut(&name) {
                            m.source = source;
                            m.generation += 1;
                        }
                        self.show(&name, Vec::new())
                    }
                    Some(_) => {
                        self.modules.remove(&name);
                        Ok(LiveAnswer::Text {
                            text: format!("removed {name}"),
                        })
                    }
                    None => err(LiveErrorCode::NotFound, "nothing to undo"),
                }
            }
            LiveRequest::Remove { name } => {
                let name = live_plugin_name(&name).unwrap_or(name);
                match self.modules.remove(&name) {
                    Some(_) => Ok(LiveAnswer::Text {
                        text: format!("removed {name}"),
                    }),
                    None => err(LiveErrorCode::NotFound, "no such module"),
                }
            }
        }
    }

    fn load(&mut self, name: &str, source: &str) -> Result<(), LiveError> {
        if let Err(e) = zeile_protocol::compile_plugin(source, true) {
            return Err(LiveError {
                diagnostics: vec![LiveDiagnostic {
                    severity: "error".into(),
                    message: e.to_string(),
                    line: 0,
                    column: 0,
                }],
                ..LiveError::new(LiveErrorCode::Compile, "The source does not compile.")
            });
        }
        let runtime = |e: String| LiveError::new(LiveErrorCode::Runtime, e);
        self.host.unload(name);
        self.host.load_from_source(name, source).map_err(runtime)?;
        let _ = self.host.approve_plugin(name);
        self.host
            .refresh_view(name, &HostSnapshot::default())
            .map(|_| ())
            .map_err(runtime)
    }

    fn show(&self, name: &str, effects: Vec<String>) -> Result<LiveAnswer, LiveError> {
        let missing = || LiveError::new(LiveErrorCode::NotFound, "no such module");
        let module = self.modules.get(name).ok_or_else(missing)?;
        let view = self.host.view(name).ok_or_else(missing)?;
        let nodes = view
            .panel
            .nodes
            .iter()
            .chain(view.surfaces.iter().map(|s| &s.node));
        let mut outline = format!("{}\n", view.title);
        for n in nodes {
            let _ = write!(
                outline,
                "  {:?} #{} {:?} {:?}",
                n.kind, n.id, n.text, n.detail
            );
            if let Some(a) = &n.action {
                let _ = write!(outline, " -> {}({})", a.name, a.int_arg);
            }
            outline.push('\n');
        }
        let state = self.host.plugin(name).map(|p| p.state.json.clone());
        Ok(LiveAnswer::Module(Box::new(LiveModule {
            name: name.to_owned(),
            generation: module.generation,
            place: module.place.clone(),
            view: outline,
            state: state.unwrap_or_default(),
            effects,
            timing: LiveTiming {
                compile_us: 1200,
                swap_us: 90,
                view_us: 40,
                fuel: 321,
            },
            ..LiveModule::default()
        })))
    }
}

/// An editor that runs until it is dropped.
struct FakeEditor {
    dir: PathBuf,
    socket: PathBuf,
    log: Arc<Mutex<Vec<LiveRequest>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeEditor {
    fn start(person: Person) -> Self {
        Self::start_with(person, false)
    }

    fn start_with(person: Person, verbose: bool) -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zeile-cli-live-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::SeqCst)
        ));
        let (wake, woken) = mpsc::channel();
        let server = LiveServer::start(
            &dir,
            Path::new("/work/demo"),
            "9.9.9",
            Arc::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap();
        let socket = server.socket().to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let model = Model {
            person,
            host: PluginSupervisor::new(
                CapabilityLockfile::default(),
                PluginBrokerPolicy::default(),
            ),
            modules: BTreeMap::new(),
            style: BTreeMap::new(),
            sheet: StyleSheet::default(),
            keys: BTreeMap::new(),
            log: Arc::clone(&log),
            verbose,
        };
        let stopping = Arc::clone(&stop);
        let thread = std::thread::spawn(move || run_editor(&server, model, &woken, &stopping));
        Self {
            dir,
            socket,
            log,
            stop,
            thread: Some(thread),
        }
    }

    /// How a client finds this editor. `token` is for agents Zeile started itself.
    fn env(&self, token: Option<&str>) -> LiveEnv {
        LiveEnv {
            socket: token.map(|_| self.socket.clone()),
            token: token.map(str::to_owned),
            dir: Some(self.dir.clone()),
            cwd: PathBuf::from("/"),
        }
    }

    fn requests(&self) -> Vec<LiveRequest> {
        self.log.lock().unwrap().clone()
    }

    fn quit(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

impl Drop for FakeEditor {
    fn drop(&mut self) {
        self.quit();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn run_editor(
    server: &LiveServer,
    mut model: Model,
    woken: &mpsc::Receiver<()>,
    stop: &AtomicBool,
) {
    let reply = |conn: LiveConn, id, outcome| server.reply(conn, LiveReply { id, outcome });
    let mut undecided: Vec<(Instant, LiveInbound)> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        let _ = woken.recv_timeout(Duration::from_millis(10));
        while let Some(event) = server.try_recv() {
            let LiveEvent::Call(call) = event else {
                continue;
            };
            if model.verbose {
                eprintln!("{}", describe(&call.request));
            }
            if let LiveRequest::Hello { token, .. } = &call.request {
                let mut shown = call.request.clone();
                if let LiveRequest::Hello { token, .. } = &mut shown {
                    *token = None;
                }
                model.log.lock().unwrap().push(shown);
                let wait = match (token.as_deref(), model.person) {
                    (Some(TOKEN), _) | (None, Person::Allows) => Duration::ZERO,
                    (None, Person::Hesitates(wait)) => wait,
                    _ => {
                        let no = LiveError::new(LiveErrorCode::Denied, "not allowed");
                        reply(call.conn, call.id, LiveOutcome::Error(no));
                        continue;
                    }
                };
                undecided.push((Instant::now() + wait, call));
                continue;
            }
            model.log.lock().unwrap().push(call.request.clone());
            let outcome = match model.answer(call.request) {
                Ok(answer) => LiveOutcome::Ok(answer),
                Err(error) => LiveOutcome::Error(error),
            };
            reply(call.conn, call.id, outcome);
        }
        undecided.retain(|(at, call)| {
            let later = Instant::now() < *at;
            if !later {
                let welcome = LiveAnswer::Welcome {
                    session: "s1".into(),
                    scope: LiveScope::Interface,
                    zeile: "9.9.9".into(),
                    guide: guide::GUIDE.into(),
                };
                reply(call.conn, call.id, LiveOutcome::Ok(welcome));
            }
            later
        });
    }
}

fn describe(request: &LiveRequest) -> String {
    match request {
        LiveRequest::Hello {
            client,
            token,
            code,
            ..
        } => format!(
            "hello from {client:?}, code {code:?}, {}",
            match token.as_deref() {
                Some(TOKEN) => "right token",
                Some(_) => "wrong token",
                None => "no token",
            }
        ),
        LiveRequest::Put { name, note, .. } => format!("put {name:?}, note {note:?}"),
        other => format!("{other:?}"),
    }
}

const COUNTER: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "0") }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    if let editor.Event::Action(a) = ev {
        return editor.StateEnvelope(json: (state.json.parse_int().unwrap_or(0) + a.int_arg).to_string())
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Counter", panel: editor.panel("sidebar", [
        editor.button("more", "Count " + state.json, editor.Action(name: "add", int_arg: 1)),
    ]))
}
"#;

/// Exit code, standard output and standard error.
fn cli(env: &LiveEnv, args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = live(env, &args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn file(editor: &FakeEditor, name: &str, text: &str) -> String {
    let path = editor.dir.join(name);
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn the_terminal_says_that_the_window_asks_only_when_it_does() {
    let editor = FakeEditor::start(Person::Hesitates(FIRST_WAIT * 2));
    let (code, _, err) = cli(&editor.env(None), &["status"]);
    assert_eq!(code, OK, "{err}");
    let LiveRequest::Hello { code, .. } = &editor.requests()[0] else {
        panic!("no hello");
    };
    // The terminal shows the code that the window shows.
    assert!(err.contains(code.as_deref().unwrap()), "{err}");

    let editor = FakeEditor::start(Person::Denies);
    let (code, _, err) = cli(&editor.env(None), &["status"]);
    assert_eq!(code, NO_SESSION);
    assert!(
        err.contains("not allowed") && !err.contains("permission"),
        "{err}"
    );
}

#[test]
fn one_shot_commands_change_the_editor() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let counter = file(&editor, "my-counter.mr", COUNTER);

    let (code, out, err) = cli(&env, &["put", &counter, "--at", "left", "--note", "First"]);
    assert_eq!(code, OK, "{err}");
    assert!(out.starts_with("live_my_counter · generation 1 · left · running"));
    assert!(
        out.contains("\"Count 0\"") && out.contains("state\n  0"),
        "{out}"
    );
    let LiveRequest::Hello { client, code, .. } = &editor.requests()[0] else {
        panic!("no hello");
    };
    assert_eq!(client, "Terminal");
    assert!(code.is_some() && err.is_empty(), "nobody was asked: {err}");

    // A new connection builds on what runs.
    let (code, out, _) = cli(&env, &["put", &counter, "--json"]);
    assert_eq!(code, OK);
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["ok"]["generation"], 2);

    let (code, out, _) = cli(&env, &["send", "my_counter", "add", "5"]);
    assert_eq!(code, OK);
    assert!(out.contains("state\n  5"), "{out}");
    let (code, out, _) = cli(&env, &["eval", "1", "+", "2"]);
    assert_eq!((code, out.as_str()), (OK, "3 : Int\n"));
    let (_, out, _) = cli(&env, &["eval", "-1 + 2"]);
    assert_eq!(out, "1 : Int\n");
    cli(&env, &["style", "font_size", "18"]);
    cli(&env, &["style", "font_family", "Fira", "Code"]);
    let (_, out, _) = cli(&env, &["status"]);
    assert!(out.contains("style font_size = 18\n"), "{out}");
    assert!(out.contains("style font_family = \"Fira Code\"\n"), "{out}");
    let (code, out, _) = cli(&env, &["bind", "insert:C-j", "move_down"]);
    assert_eq!(code, OK);
    assert!(out.contains("key insert:C-j = move_down\n"), "{out}");
    let (_, out, _) = cli(&env, &["bind", "insert:C-j", "null"]);
    assert!(!out.contains("key "), "{out}");
    let (code, out, _) = cli(&env, &["bind", "g", "k", "move_down"]);
    assert_eq!(code, OK);
    assert!(out.contains("key g k = move_down\n"), "{out}");
    let (code, out, _) = cli(&env, &["remove", "my_counter"]);
    assert_eq!((code, out.as_str()), (OK, "removed live_my_counter\n"));
}

#[test]
fn parts_and_colours_are_restyled_and_taken_back() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    for args in [
        &["style", "editor.caret:insert", "shape=bar", "width=3"][..],
        &["style", "status", "bg=$accent/20"],
        &["style", "$accent", "#ff8800"],
        &["style", "font_size", "18"],
    ] {
        assert_eq!(cli(&env, args).0, OK, "{args:?}");
    }
    let (_, out, _) = cli(&env, &["status"]);
    for line in [
        "style font_size = 18\n",
        "style $accent #ff8800\n",
        "style editor.caret:insert width=3 shape=bar\n",
        "style status bg=$accent/20\n",
    ] {
        assert!(out.contains(line), "{out}");
    }
    cli(&env, &["style", "status", "height=30", "gap=4"]);
    cli(&env, &["style", "status", "height=null", "bg=null"]);
    let (_, out, _) = cli(&env, &["status"]);
    assert!(out.contains("style status gap=4\n"), "{out}");
    cli(&env, &["style", "status", "null"]);
    cli(&env, &["style", "$accent", "null"]);
    let (_, out, _) = cli(&env, &["status"]);
    assert!(!out.contains("accent"), "{out}");

    // Mistakes never reach the person, and name what there is.
    let before = editor.requests().len();
    for (args, hint) in [
        (
            &["style", "nowhere:x", "bg=#000000"][..],
            "no part `nowhere`",
        ),
        (&["style", "status", "colour=red"], "has: fg, bg"),
        (&["style", "status", "red"], "PROPERTY=VALUE"),
        (&["style", "$accent", "#ff8800", "x"], "one colour"),
        (&["style", "status"], "style"),
        (
            &["style", "nonexistent", "height=30"],
            "zeile live api style",
        ),
        (&["style", "statusbar", "height=30"], "`status`"),
        (&["style", "nonexistent", "null"], "zeile live api style"),
        (&["style", "nonexistent", "5"], "zeile live api style"),
        (&["style", "font_sise", "18"], "`font_size`"),
        (&["style", "agent_command", "x"], "only change how"),
        (&["style", "$bad-name", "#ff8800"], "no token name"),
        (&["style", "$bad-name", "null"], "no token name"),
        (&["style", "$mine", "orange"], "#RRGGBB"),
        (&["style", "status", "colour=null"], "has: fg, bg"),
    ] {
        let (code, _, err) = cli(&env, args);
        assert_eq!(code, USAGE, "{args:?}");
        assert!(err.contains(hint), "{err}");
    }
    assert_eq!(editor.requests().len(), before);

    let (code, out, _) = cli(&env, &["api", "style"]);
    assert_eq!(code, OK);
    assert!(
        out.contains("editor.caret: ") && out.contains("Caret shapes"),
        "{out}"
    );
    let (_, out, _) = cli(&env, &["api", "style", "editor.caret:insert"]);
    assert!(out.starts_with("editor.caret"), "{out}");
    let (_, help, _) = cli(&env, &["help"]);
    assert!(help.contains("api bind [WORD]"), "{help}");
    let (_, out, _) = cli(&env, &["api", "bind", "save"]);
    assert!(out.contains("(sealed)"), "{out}");
    let (_, out, _) = cli(&env, &["api", "style", "zzz"]);
    assert!(out.contains("These exist: "), "{out}");
}

#[test]
fn exit_codes_tell_a_refusal_from_a_missing_editor() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let broken = file(&editor, "broken.mr", "import editor\npub fn init( {");
    let (code, out, err) = cli(&env, &["put", &broken]);
    assert_eq!((code, out.as_str()), (FAILED, ""));
    assert!(
        err.contains("does not compile") && err.contains("error: "),
        "{err}"
    );
    let (code, out, _) = cli(&env, &["put", &broken, "--json"]);
    assert_eq!(code, FAILED);
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["error"]["code"], "compile");
    assert_eq!(cli(&env, &["put", "/no/such/file.mr"]).0, FAILED);

    // Wrong usage never reaches the person.
    let before = editor.requests().len();
    for args in [
        &["fly"][..],
        &["put"],
        &["put", "x.mr", "--at", "middle"],
        &["put", "x.mr", "--base", "two"],
        &["put", "Ünfug.mr"],
        &["eval", "1", "--watch"],
        &["look", "../x"],
        &["status", "--nonsense"],
        &["bind", "C-j"],
    ] {
        assert_eq!(cli(&env, args).0, USAGE, "{args:?}");
    }
    assert_eq!(editor.requests().len(), before);

    let nobody = LiveEnv {
        dir: Some(editor.dir.join("empty")),
        ..editor.env(None)
    };
    let (code, _, err) = cli(&nobody, &["status"]);
    assert_eq!(code, NO_SESSION);
    assert!(err.contains("no running Zeile"), "{err}");
    let (code, out, _) = cli(&nobody, &["status", "--json"]);
    assert_eq!(code, NO_SESSION);
    assert!(out.contains("\"no_editor\""));
    // The manual needs neither.
    let (code, out, _) = cli(&nobody, &["api", "UiNode"]);
    assert_eq!(code, OK);
    assert!(out.contains("UiNode"), "{out}");
    let (code, out, _) = cli(&nobody, &["api", "bind", "down"]);
    assert_eq!(code, OK);
    assert!(out.contains("move_down"), "{out}");
    let (code, _, err) = cli(&env, &["status", "--instance", "1"]);
    assert_eq!(code, NO_SESSION);
    assert!(err.contains("process id 1"), "{err}");

    let denies = FakeEditor::start(Person::Denies);
    let (code, _, err) = cli(&denies.env(None), &["status"]);
    assert_eq!(code, NO_SESSION);
    assert!(err.contains("not allowed"), "{err}");
}

#[test]
fn instances_are_listed_and_chosen() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let (code, out, _) = cli(&env, &["list"]);
    assert_eq!(code, OK);
    assert!(out.contains("9.9.9") && out.contains("/work/demo"), "{out}");
    let pid = std::process::id().to_string();
    assert_eq!(cli(&env, &["status", "--instance", &pid]).0, OK);

    // Two more, as sockets that accept and nothing else. The current directory decides.
    let mut keep = Vec::new();
    for (pid, root) in [(4_000_003, "/work"), (4_000_004, "/work/demo/inner")] {
        let sidecar = json!({"pid":pid,"root":root,"zeile":"1.0.0"}).to_string();
        std::fs::write(editor.dir.join(format!("{pid}.json")), sidecar).unwrap();
        let socket = editor.dir.join(format!("{pid}.sock"));
        keep.push(std::os::unix::net::UnixListener::bind(socket).unwrap());
    }
    let at = |cwd: &str| {
        let env = LiveEnv {
            cwd: PathBuf::from(cwd),
            ..editor.env(None)
        };
        env.socket(None)
    };
    assert_eq!(at("/work/demo/src").unwrap(), editor.socket);
    assert!(at("/work/demo/inner/x").unwrap().ends_with("4000004.sock"));
    let error = at("/elsewhere").unwrap_err().to_string();
    assert!(
        error.contains("--instance PID") && error.contains("4000003"),
        "{error}"
    );
}

#[test]
fn a_person_who_undid_a_change_is_overruled_only_on_purpose() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let path = PathBuf::from(file(&editor, "counter.mr", COUNTER));
    let put = PutFile {
        path,
        name: "live_counter".into(),
        place: None,
        base: None,
        reset: false,
        dry_run: false,
        note: String::new(),
    };
    let (mut mine, _) = open(&env, None, &mut Vec::new()).unwrap();
    mine.put_file(&put).unwrap();
    let (mut other, _) = open(&env, None, &mut Vec::new()).unwrap();
    other.put_file(&put).unwrap();
    let Err(LiveClientError::Refused(error)) = mine.put_file(&put) else {
        panic!("the change of the other session was lost");
    };
    assert_eq!((error.code, error.current), (LiveErrorCode::Stale, Some(2)));
    mine.put_file(&put).unwrap();
}

#[test]
fn a_module_that_is_gone_can_be_put_again() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let counter = file(&editor, "counter.mr", COUNTER);
    let (session, _) = open(&env, None, &mut Vec::new()).unwrap();
    let (printer, lines) = collecting();
    let mut prompt = prompt::Prompt::new(session, printer, Paint(false));
    let mut say = |line: &str| {
        lines.lock().unwrap().clear();
        assert_eq!(prompt.line(line), None);
        lines.lock().unwrap().join("\n")
    };
    let put = format!(":put \"{counter}\"");
    for gone in [":undo", ":undo counter", ":remove counter"] {
        assert!(say(&put).contains("generation 1"), "{gone}");
        assert!(say(gone).contains("removed"), "{gone}");
    }
    assert!(say(&put).contains("generation 1"));
    // Taken away by someone else: that is said once.
    assert_eq!(cli(&env, &["remove", "counter"]).0, OK);
    let told = say(&put);
    assert!(
        told.contains("`counter` was undone") && !told.contains("base"),
        "{told}"
    );
    assert!(say(&put).contains("generation 1"));

    let mut agent = Agent::start(editor.env(Some(TOKEN)));
    let mut source = json!({"name":"other","source":COUNTER,"place":"right","note":"n"});
    for _ in 0..2 {
        let (text, failed) = agent.tool("zeile_put", source.clone());
        assert!(!failed && text.contains("generation 1"), "{text}");
        assert!(!agent.tool("zeile_undo", json!({"name":"other"})).1);
    }
    source["base"] = json!(1);
    assert!(agent.tool("zeile_put", source).1, "an explicit base counts");
}

#[test]
fn each_command_explains_itself() {
    let nobody = LiveEnv {
        socket: None,
        token: None,
        dir: None,
        cwd: PathBuf::from("/"),
    };
    for args in [&["--help"][..], &["-h"], &["help"], &["put", "--help"]] {
        assert_eq!(cli(&nobody, args), (OK, HELP.into(), String::new()));
    }
    for command in ["live", "mcp"] {
        let asked = [command, "--help"].map(str::to_owned);
        assert!(crate::cli::has_own_help(&asked));
        assert_eq!(run(&asked), OK);
    }
    assert!(MCP_HELP.starts_with("usage: zeile mcp"));
    assert!(!crate::cli::has_own_help(&["--help".to_owned()]));
}

/// Lines that a prompt printed.
fn collecting() -> (prompt::Printer, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let print = move |text: String| sink.lock().unwrap().push(text);
    (Arc::new(Mutex::new(print)), lines)
}

#[test]
fn the_prompt_evaluates_runs_commands_and_watches() {
    let mut editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    let counter = file(&editor, "counter.mr", COUNTER);
    let (session, _) = open(&env, None, &mut Vec::new()).unwrap();
    let (printer, lines) = collecting();
    let mut prompt = prompt::Prompt::new(session, printer, Paint(false));
    let mut say = |line: &str| {
        lines.lock().unwrap().clear();
        let code = prompt.line(line);
        (code, lines.lock().unwrap().join("\n"))
    };
    assert_eq!(say("  "), (None, String::new()));
    assert_eq!(say("2 * 21"), (None, "42 : Int".into()));
    assert!(
        say(":nonsense")
            .1
            .contains("unknown command `nonsense` (:help")
    );
    assert!(
        say(":send x")
            .1
            .contains("usage: send NAME ACTION [INT] [TEXT] (")
    );
    assert!(say(":help").1.contains(":watch"));
    assert!(
        say(&format!(":watch \"{counter}\" --at bottom"))
            .1
            .contains("generation 1")
    );
    assert!(say(":look counter").1.contains("bottom"));
    say(":in counter");
    say("state.json");
    let LiveRequest::Eval { module, .. } = editor.requests().pop().unwrap() else {
        panic!("no eval");
    };
    assert_eq!(module.as_deref(), Some("live_counter"));

    // A save shows up on its own, an unchanged file does not.
    let changed = COUNTER.replace("\"Count \"", "\"Total \"");
    std::fs::write(&counter, changed).unwrap();
    let start = Instant::now();
    while !lines
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("generation 2"))
    {
        assert!(start.elapsed() < Duration::from_secs(10), "{lines:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut say = |line: &str| {
        lines.lock().unwrap().clear();
        let code = prompt.line(line);
        (code, lines.lock().unwrap().join("\n"))
    };
    assert!(say(":look counter").1.contains("Total 0"));
    assert_eq!(say(":unwatch").0, None);
    editor.quit();
    let (code, text) = say("1");
    assert_eq!(code, Some(NO_SESSION));
    assert!(text.contains("closed the connection"), "{text}");
}

#[test]
fn piped_commands_stop_at_the_first_failure() {
    let editor = FakeEditor::start(Person::Allows);
    let run = |text: &str| {
        let (session, _) = open(&editor.env(None), None, &mut Vec::new()).unwrap();
        let (printer, lines) = collecting();
        let code = prompt::Prompt::new(session, printer, Paint(false)).read_all(text.as_bytes());
        (code, lines.lock().unwrap().join("|"))
    };
    assert_eq!(run("1\n2\n"), (OK, "1 : Int|2 : Int".into()));
    let (code, text) = run("1\n:remove nothing\n3\n");
    assert_eq!((code, text.contains("|3")), (FAILED, false), "{text}");
    assert_eq!(run(":quit\n3\n"), (OK, String::new()));
}

/// An agent at the other end of `zeile mcp`.
struct Agent {
    input: Option<std::os::unix::net::UnixStream>,
    output: BufReader<std::os::unix::net::UnixStream>,
    server: Option<JoinHandle<()>>,
    /// Everything the server wrote.
    transcript: String,
    last: u64,
}

impl Agent {
    fn start(env: LiveEnv) -> Self {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let output = theirs.try_clone().unwrap();
        let server = std::thread::spawn(move || mcp::serve(theirs, output, env, None));
        let mut agent = Self {
            input: Some(ours.try_clone().unwrap()),
            output: BufReader::new(ours),
            server: Some(server),
            transcript: String::new(),
            last: 0,
        };
        let hello = agent.ask(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},
                   "clientInfo":{"name":"claude-code","version":"2"}}),
        );
        assert_eq!(hello["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(hello["result"]["instructions"], guide::INSTRUCTIONS);
        agent.write(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        agent
    }

    fn write(&mut self, line: &str) {
        let input = self.input.as_mut().unwrap();
        input.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        self.transcript.push_str(&line);
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.last += 1;
        let id = self.last;
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string());
        let answer = self.read();
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    /// The text of a tool's answer and whether it is an error.
    fn tool(&mut self, name: &str, arguments: Value) -> (String, bool) {
        let answer = self.ask("tools/call", json!({"name":name,"arguments":arguments}));
        let result = &answer["result"];
        (
            result["content"][0]["text"].as_str().unwrap().to_owned(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn hang_up(&mut self) {
        let input = self.input.take().unwrap();
        input.shutdown(std::net::Shutdown::Write).unwrap();
        self.server.take().unwrap().join().unwrap();
    }
}

#[test]
fn an_agents_tools_fetch_their_token_and_never_ask_the_person_without_it() {
    let editor = FakeEditor::start(Person::Allows);
    let key = editor.dir.join("key");
    let door = std::os::unix::net::UnixListener::bind(&key).unwrap();
    let turn = std::thread::spawn(move || {
        door.accept()
            .unwrap()
            .0
            .write_all(TOKEN.as_bytes())
            .unwrap();
    });
    let env = || {
        LiveEnv::from_vars(|name| match name {
            LIVE_SOCKET_ENV => Some(editor.socket.clone().into()),
            LIVE_KEY_ENV => Some(key.clone().into()),
            _ => None,
        })
    };
    let (code, _, err) = cli(&env(), &["status"]);
    assert_eq!(code, OK, "{err}");
    turn.join().unwrap();
    // The turn is over. The person would let anyone in who asked them.
    let (code, _, _) = cli(&env(), &["status"]);
    assert_eq!(code, NO_SESSION);
}

#[test]
fn an_agent_builds_something_with_the_tools() {
    let editor = FakeEditor::start(Person::Denies);
    // With a token nobody is asked.
    let mut agent = Agent::start(editor.env(Some(TOKEN)));
    let tools = agent.ask("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 11);
    assert!(editor.requests().is_empty(), "connected without need");

    let (guide, failed) = agent.tool("zeile_api", json!({}));
    assert!(!failed && guide == guide::GUIDE.trim_end());
    let hello = &editor.requests()[0];
    assert!(
        matches!(hello, LiveRequest::Hello { client, code: None, .. } if client == "Claude Code")
    );

    let put = |source: &str| json!({"name":"counter","source":source,"place":"right","note":"n"});
    let (text, failed) = agent.tool("zeile_put", put("import editor\nnonsense"));
    assert!(failed && text.contains("does not compile"), "{text}");
    let (text, failed) = agent.tool("zeile_put", put(COUNTER));
    assert!(!failed && text.contains("generation 1"), "{text}");
    let (text, _) = agent.tool(
        "zeile_send",
        json!({"name":"counter","action":"add","int_arg":2}),
    );
    assert!(text.contains("Count 2"), "{text}");
    // The second put knows its base, unless someone else was there in the meantime.
    let (text, failed) = agent.tool("zeile_put", put(COUNTER));
    assert!(!failed && text.contains("generation 2"), "{text}");
    let person = editor.env(Some(TOKEN));
    assert_eq!(cli(&person, &["undo", "counter"]).0, OK);
    for _ in 0..2 {
        let (text, failed) = agent.tool("zeile_put", put(COUNTER));
        assert!(failed && text.contains("generation 3 runs now"), "{text}");
    }
    let mut based = put(COUNTER);
    based["base"] = json!(3);
    assert!(!agent.tool("zeile_put", based).1);

    let (text, failed) = agent.tool("zeile_put", json!({"name":"counter"}));
    assert!(failed && text.contains("`source`"), "{text}");
    let keys = json!({"keys": {"C-y": "toggle_zen_mode", "insert:C-j": null}});
    let (text, failed) = agent.tool("zeile_bind", keys);
    assert!(!failed && text.contains("C-y"), "{text}");
    let sent = editor.requests().pop().unwrap();
    assert!(
        matches!(sent, LiveRequest::Bind { keys } if keys["insert:C-j"].is_none()
            && keys["C-y"].as_deref() == Some("toggle_zen_mode"))
    );
    agent.hang_up();
    assert!(!agent.transcript.contains(TOKEN));
    assert!(!agent.transcript.contains(editor.socket.to_str().unwrap()));
}

#[test]
fn an_agent_sees_a_panel_when_it_looks_and_only_then() {
    let editor = FakeEditor::start(Person::Denies);
    let mut agent = Agent::start(editor.env(Some(TOKEN)));
    let mut call = |name: &str, arguments: Value| {
        let answer = agent.ask("tools/call", json!({"name":name,"arguments":arguments}));
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        let content = answer["result"]["content"].as_array().unwrap().clone();
        let text = content[0]["text"].as_str().unwrap().to_owned();
        (text, content.get(1).cloned())
    };
    let put = json!({"name":"counter","source":COUNTER,"place":"right","note":"n"});
    let (text, picture) = call("zeile_put", put.clone());
    assert!(text.contains("zeile_look") && picture.is_none(), "{text}");
    let (text, picture) = call("zeile_put", put);
    assert!(!text.contains("zeile_look") && picture.is_none(), "{text}");

    let (text, picture) = call("zeile_look", json!({"name":"counter"}));
    assert!(text.contains("Count 0"), "{text}");
    if zeile_ui_rune::Painter::new().is_ok() {
        let picture = picture.expect("a picture");
        assert_eq!(picture["type"], "image");
        assert_eq!(picture["mimeType"], "image/png");
        let png = BASE64_STANDARD
            .decode(picture["data"].as_str().unwrap())
            .unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert!(text.contains("In the picture"), "{text}");
    } else {
        assert!(picture.is_none() && text.contains("There is no picture: this computer"));
    }
    let words = json!({"name":"counter","picture":false});
    for arguments in [words, json!({}), json!({"picture":true})] {
        assert!(call("zeile_look", arguments).1.is_none());
    }
}

#[test]
fn a_picture_is_saved_next_to_the_words() {
    let editor = FakeEditor::start(Person::Allows);
    let env = editor.env(None);
    // Mistakes are found before anybody is asked.
    let mistakes = [
        &["look", "counter", "--image", "x.jpg"][..],
        &["look", "--image", "x.png"],
        &["status", "--image", "x.png"],
        &["look", "counter", "--image"],
    ];
    for args in mistakes {
        assert_eq!(cli(&env, args).0, USAGE, "{args:?}");
    }
    assert!(editor.requests().is_empty());
    let counter = file(&editor, "counter.mr", COUNTER);
    assert_eq!(cli(&env, &["put", &counter]).0, OK);
    let path = editor.dir.join("counter.png");
    let args = [
        "look",
        "counter",
        "--json",
        "--image",
        path.to_str().unwrap(),
    ];
    let (code, out, err) = cli(&env, &args);
    if zeile_ui_rune::Painter::new().is_err() {
        assert!(
            code == FAILED && out.contains("There is no picture"),
            "{out}"
        );
        return;
    }
    assert_eq!(code, OK, "{err}");
    assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
    assert!(out.contains("Saved the picture to"), "{out}");
    assert!(!out.contains("\"look\":"), "{out}");
    let args = ["look", "counter", "--image", "/no/such/folder/x.png"];
    let (code, _, err) = cli(&env, &args);
    assert!(
        code == FAILED && err.contains("/no/such/folder/x.png"),
        "{err}"
    );
}

#[test]
fn an_agent_from_outside_waits_for_the_person() {
    // Slower than the first call and a ping, faster than the wait of the second.
    let editor = FakeEditor::start(Person::Hesitates(Duration::from_secs(2)));
    let mut agent = Agent::start(editor.env(None));
    assert!(agent.tool("zeile_status", json!({})).1);
    agent.write(
        r#"{"jsonrpc":"2.0","id":90,"method":"tools/call","params":{"name":"zeile_status"}}"#,
    );
    agent.write(r#"{"jsonrpc":"2.0","id":91,"method":"ping"}"#);
    let first = agent.read();
    assert_eq!((&first["id"], &first["result"]), (&json!(91), &json!({})));
    let second = agent.read();
    assert_eq!(second["id"], 90);
    assert_eq!(second["result"]["isError"], false, "{second}");
    agent.hang_up();
}

#[test]
fn an_agent_learns_why_there_is_no_session() {
    let denies = FakeEditor::start(Person::Denies);
    let mut agent = Agent::start(denies.env(None));
    for _ in 0..3 {
        let (text, failed) = agent.tool("zeile_status", json!({}));
        assert!(failed && text.contains("Do not try again"), "{text}");
    }
    assert_eq!(denies.requests().len(), 1, "the person was asked again");

    let mut editor = FakeEditor::start(Person::Allows);
    let mut agent = Agent::start(editor.env(None));
    assert!(!agent.tool("zeile_status", json!({})).1);
    editor.quit();
    let (text, failed) = agent.tool("zeile_status", json!({}));
    assert!(failed && text.contains("closed the connection"), "{text}");
    // A session that ended leaves its modules, and only the next one can tell.
    assert!(text.contains("may still be there"), "{text}");
    let (text, failed) = agent.tool("zeile_status", json!({}));
    assert!(failed && text.contains("Start Zeile first"), "{text}");
}

#[test]
fn an_undecided_person_is_explained_and_not_asked_twice() {
    let editor = FakeEditor::start(Person::Hesitates(Duration::from_secs(3)));
    let mut link = mcp::Editor::new(editor.env(None), None);
    // The first call comes back at once, so the agent can tell the person the code.
    let started = Instant::now();
    let error = link.call("Agent", "zeile_status", json!({})).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2));
    // On a busy machine the client may give up before the editor has read its hello.
    while editor.requests().is_empty() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let LiveRequest::Hello { code, .. } = &editor.requests()[0] else {
        panic!("no hello");
    };
    assert!(error.contains(code.as_deref().unwrap()), "{error}");
    assert!(error.contains("call this tool again"), "{error}");
    // The next one waits for the answer.
    link.call("Agent", "zeile_status", json!({})).unwrap();
    assert_eq!(editor.requests().len(), 2);
}

#[test]
fn a_confused_agent_gets_json_rpc_errors() {
    let editor = FakeEditor::start(Person::Allows);
    let mut agent = Agent::start(editor.env(None));
    let mut code = |line: &str| {
        agent.write(line);
        agent.read()["error"]["code"].as_i64().unwrap()
    };
    assert_eq!(code("{oops"), -32700);
    assert_eq!(
        code(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#),
        -32600
    );
    assert_eq!(code(r#"{"id":1}"#), -32600);
    assert_eq!(code(r#"{"id":1,"method":"resources/list"}"#), -32601);
    assert_eq!(
        code(r#"{"id":"a","method":"tools/call","params":{"name":"rm"}}"#),
        -32602
    );
    assert_eq!(code(&"x".repeat(3 * 1024 * 1024)), -32600);
    agent.write("");
    agent.write(r#"{"method":"notifications/cancelled","params":{"requestId":1}}"#);
    agent.write(r#"{"id":5,"result":{}}"#);
    assert_eq!(agent.ask("ping", json!({}))["result"], json!({}));
    agent.hang_up();
    let mut rest = String::new();
    agent.output.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "");
}

#[test]
fn text_from_the_editor_cannot_control_the_terminal() {
    let answer = LiveAnswer::Module(Box::new(LiveModule {
        name: "live_x".into(),
        view: "a\u{1b}]0;gotcha\u{7}b".into(),
        state: "x".repeat(10_000),
        health: LiveHealth::NeedsApproval {
            permissions: vec!["read the web".into()],
            previous: Some(4),
        },
        effects: vec!["open src/a.rs".into()],
        ..LiveModule::default()
    }));
    let text = answer_text(&answer, Paint(false));
    assert!(!text.contains('\u{1b}') && !text.contains('\u{7}'));
    assert!(
        text.contains("allows: read the web. Generation 4 keeps running"),
        "{text}"
    );
    assert!(text.contains("more bytes") && text.len() < 6000);
    assert!(text.contains("would also\n  open src/a.rs"), "{text}");
}

#[test]
fn a_test_press_says_first_that_nothing_happened() {
    let warned = |message: &str| LiveDiagnostic {
        severity: "warning".into(),
        message: message.into(),
        ..LiveDiagnostic::default()
    };
    let mut module = LiveModule {
        name: "live_clock".into(),
        view: "text \"paused\"".into(),
        state: "paused".into(),
        diagnostics: vec![warned("Test only. Nothing changed."), warned("Other.")],
        effects: vec!["run timers".into()],
        ..LiveModule::default()
    };
    let shown =
        |m: &LiveModule| answer_text(&LiveAnswer::Module(Box::new(m.clone())), Paint(false));
    let text = shown(&module);
    assert!(text.starts_with("Test only. Nothing changed.\n"), "{text}");
    assert_eq!(text.matches("Test only").count(), 1, "{text}");
    assert!(text.contains("warning: Other."), "{text}");
    assert!(text.contains("view after a real press\n"), "{text}");
    assert!(text.contains("state after a real press\n"), "{text}");
    module.effects.clear();
    assert!(shown(&module).starts_with("live_clock"));
}

/// Runs an editor for as many seconds as `ZEILE_FAKE_EDITOR` says and prints what clients
/// ask for. Not a check: it is here to try real agents without a window.
#[test]
#[ignore = "waits for a real agent"]
fn fake_editor_for_real_agents() {
    let seconds = std::env::var("ZEILE_FAKE_EDITOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let editor = FakeEditor::start_with(Person::Allows, true);
    eprintln!("socket {}\ntest token {TOKEN}", editor.socket.display());
    std::thread::sleep(Duration::from_secs(seconds));
}

#[test]
fn a_status_names_what_the_person_kept() {
    let status = LiveStatus {
        kept: vec![zeile_protocol::live::LiveKept {
            name: "timer".into(),
            generation: 2,
        }],
        ..LiveStatus::default()
    };
    let text = status_text(&status, Paint(false));
    assert!(
        text.contains("timer · generation 2 · the person kept it"),
        "{text}"
    );
}
