//! End to end: clients on a real socket, a real editor behind it, and a stand-in for the
//! window that polls, says where things are painted, and presses what a person would.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zeile_core::{CommandId, KeyInput, LanguageId, LogicalKey};
use zeile_protocol::live::{
    LIVE_PROTOCOL, LiveAnswer, LiveError, LiveErrorCode, LiveHealth, LiveModule, LivePlace,
    LiveRect, LiveRequest, LiveScope, LiveStatus,
};
use zeile_protocol::{Action, BarPosition, SettingValue, SidebarSide, StyleSheet};
use zeile_services::live::{LiveClient, LiveClientError};
use zeile_ui_rune::{
    EditorHost as _, LiveChangeState, LiveCmd, LiveModuleLayout, LiveNews, LivePulseTarget, LiveUi,
    PictureLook, UiCommand,
};

use super::work::{MAX_CLIENT_JOBS, MAX_SESSION_JOBS};
use super::{Change, MAX_CHANGES};
use crate::controller::{Controller, ControllerOptions};

mod edit;
mod held;
mod kept;
mod keys;
mod popup;
mod sheet;

/// A panel with a counter. `label` tells versions apart, `step` is what one press adds.
fn tally(label: &str, step: u32) -> String {
    format!(
        r#"import editor

record Tally {{ count: Int }}

pure fn read(state: editor.StateEnvelope) -> Tally {{
    let parsed: Result<Tally, String> = state.json.parse_json()
    parsed.unwrap_or(Tally(count: 0))
}}

pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope(json: Tally(count: 0).to_json()) }}

pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{
    match ev {{
        editor.Event::Action(a) => if a.name == "add" {{
            editor.StateEnvelope(json: Tally(count: read(state).count + {step}).to_json())
        }} else {{ state }},
        _ => state,
    }}
}}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    editor.PluginView(title: "{label}", panel: editor.panel("sidebar", [
        editor.leaf(editor.UiNode(id: "total", kind: editor.NodeKind::Metric,
            text: "{label}", detail: read(state).count.to_string())),
        editor.button("add", "Add", editor.Action(name: "add")),
    ]))
}}
"#
    )
}

/// An item in `slot`, drawn by a `live` module that reads the open file.
fn item(slot: &str, text: &str) -> String {
    format!(
        r#"import editor
pub pure fn extensions() -> editor.Extensions {{ editor.Extensions(live: true) }}
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.line_count] {{
    editor.PluginView(title: "Item", surfaces: [
        editor.Surface(slot: "{slot}", node: editor.UiNode(id: "item", kind: editor.NodeKind::Badge,
            text: "{text} " + editor.line_count().to_string())),
    ])
}}
"#
    )
}

/// A panel whose press runs `body`, with `uses` as its effects.
fn acting(uses: &str, body: &str) -> String {
    format!(
        r#"import editor
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [{uses}] {{
    if let editor.Event::Action(a) = ev {{
        if a.name == "go" {{ {body} }}
    }}
    state
}}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    editor.PluginView(title: "Acting", panel: editor.panel("sidebar", [
        editor.button("go", "Go", editor.Action(name: "go")),
    ]))
}}
"#
    )
}

fn put(name: &str, source: &str, base: Option<u64>, place: LivePlace) -> LiveRequest {
    LiveRequest::Put {
        name: name.into(),
        source: source.into(),
        base,
        place: Some(place),
        reset: false,
        dry_run: false,
        note: format!("a change to {name}"),
    }
}

/// The same without naming a place.
fn change(name: &str, source: &str, base: u64) -> LiveRequest {
    LiveRequest::Put {
        name: name.into(),
        source: source.into(),
        base: Some(base),
        place: None,
        reset: false,
        dry_run: false,
        note: String::new(),
    }
}

fn hello(name: &str, token: Option<String>) -> LiveRequest {
    LiveRequest::Hello {
        protocol: LIVE_PROTOCOL,
        client: name.into(),
        token,
        code: Some("GR7K".into()),
    }
}

struct Window {
    c: Controller,
    dir: PathBuf,
    /// Holds the socket. Its path has room for about 100 bytes on macOS, where the temp
    /// directory alone takes half, so it stays apart from a test's long name.
    run: PathBuf,
    /// Whether it answers where things are painted, as a hidden window does not.
    paints: bool,
}

impl Window {
    /// An editor with every file it could write in its own directory, and one open note.
    fn open(name: &str) -> Self {
        let dir = crate::test_dir(name);
        let config = dir.join("config");
        std::fs::create_dir_all(config.join("plugins")).unwrap();
        std::fs::create_dir_all(dir.join("work")).unwrap();
        let run = crate::test_dir("run");
        let mut c = Controller::new(ControllerOptions {
            session_path: Some(dir.join("state/session.json")),
            lockfile_path: Some(config.join("capabilities.json")),
            config_path: Some(config.join("config.mr")),
            plugin_dir: Some(config.join("plugins")),
            ..ControllerOptions::isolated(dir.join("work"))
        });
        c.start_live(&run).unwrap();
        let note = dir.join("work/note.txt");
        std::fs::write(&note, "one\ntwo\nthree\n").unwrap();
        c.open_path(&note).unwrap();
        let mut window = Self {
            c,
            dir,
            run,
            paints: true,
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.c.poll(0.0);
        let Some(request) = self.ui().layout_request.clone().filter(|_| self.paints) else {
            return;
        };
        let rect = |node: &str| LiveRect {
            node: node.into(),
            w: 10.0,
            h: 10.0,
            ..LiveRect::default()
        };
        let layout = if request.modules.is_empty() {
            vec![LiveModuleLayout {
                module: String::new(),
                rects: vec![rect("window")],
                size: None,
                window: [1280.0, 800.0],
            }]
        } else {
            let shown = |name: &str| self.c.dock_panel(name).is_some() || self.in_sidebar(name);
            request
                .modules
                .iter()
                .map(|name| LiveModuleLayout {
                    module: name.clone(),
                    rects: shown(name).then(|| rect("total")).into_iter().collect(),
                    size: shown(name).then_some([300.0, 500.0]),
                    window: [1280.0, 800.0],
                })
                .collect()
        };
        self.c.live_layout(request.id, layout);
    }

    fn ui(&self) -> &LiveUi {
        self.c.live().expect("live sessions are on")
    }

    fn in_sidebar(&self, name: &str) -> bool {
        self.c.sidebar().iter().any(|p| p.plugin == name)
    }

    fn press(&mut self, cmd: LiveCmd) {
        self.c.command(UiCommand::Live(cmd));
        self.frame();
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let begun = Instant::now();
        while !done(self) {
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "waiting for {what}"
            );
            self.frame();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn client(&self) -> LiveClient {
        LiveClient::connect(self.c.live_socket().unwrap()).unwrap()
    }

    /// A client the person let in.
    fn granted(&mut self, name: &str, scope: LiveScope) -> LiveClient {
        let mut client = self.client();
        let id = client.send(hello(name, None)).unwrap();
        self.until("the grant prompt", |w| w.ui().grant.is_some());
        let prompt = self.ui().grant.clone().unwrap();
        assert_eq!(
            (prompt.client.as_str(), prompt.code.as_str()),
            (name, "GR7K")
        );
        self.press(LiveCmd::Grant {
            id: prompt.id,
            scope,
        });
        let answer = self.wait(&mut client, id).unwrap();
        assert!(matches!(answer, LiveAnswer::Welcome { scope: s, .. } if s == scope));
        client
    }

    fn wait(&mut self, client: &mut LiveClient, id: u64) -> Result<LiveAnswer, LiveError> {
        let begun = Instant::now();
        loop {
            self.frame();
            match client.wait(id, Duration::from_millis(2)) {
                Ok(answer) => return Ok(answer),
                Err(LiveClientError::Refused(e)) => return Err(*e),
                Err(LiveClientError::TimedOut) => {}
                Err(e) => panic!("{e}"),
            }
            assert!(
                begun.elapsed() < Duration::from_secs(20),
                "no answer to {id}"
            );
        }
    }

    fn call(
        &mut self,
        client: &mut LiveClient,
        request: LiveRequest,
    ) -> Result<LiveAnswer, LiveError> {
        let id = client.send(request).unwrap();
        self.wait(client, id)
    }

    fn module(&mut self, client: &mut LiveClient, request: LiveRequest) -> LiveModule {
        match self.call(client, request).unwrap() {
            LiveAnswer::Module(module) => *module,
            other => panic!("{other:?}"),
        }
    }

    fn refused(&mut self, client: &mut LiveClient, request: LiveRequest) -> LiveError {
        self.call(client, request)
            .expect_err("it should be refused")
    }

    fn status(&mut self, client: &mut LiveClient) -> LiveStatus {
        match self.call(client, LiveRequest::Status).unwrap() {
            LiveAnswer::Status(status) => status,
            other => panic!("{other:?}"),
        }
    }

    fn style(&mut self, client: &mut LiveClient, settings: Value) -> Result<LiveAnswer, LiveError> {
        let settings: BTreeMap<String, Value> = serde_json::from_value(settings).unwrap();
        self.call(
            client,
            LiveRequest::Style {
                settings,
                sheet: StyleSheet::default(),
            },
        )
    }

    fn title(&self, name: &str) -> Option<String> {
        self.c.plugins.view(name).map(|v| v.title.clone())
    }

    fn state(&self, name: &str) -> String {
        self.c.plugins.plugin(name).unwrap().state.json.clone()
    }

    fn docked(&self, name: &str) -> bool {
        self.c.chrome().layout.panels.contains_key(name) && self.c.dock_panel(name).is_some()
    }

    /// Says yes to the prompt for the installed copy `name`.
    fn approve(&mut self, name: &str) {
        self.until("the prompt", |w| w.c.capability_prompt().is_some());
        assert_eq!(self.c.capability_prompt().unwrap().plugin, name);
        self.say_yes();
        self.frame();
        assert!(self.c.plugins.plugin(name).unwrap().is_runnable());
    }

    /// Moves the choice of the prompt to yes and takes it, as somebody who reads it does.
    fn say_yes(&mut self) {
        self.enter();
        self.key(KeyInput::new(LogicalKey::Tab));
        self.rest();
        self.key(KeyInput::new(LogicalKey::Enter));
    }

    /// Takes the choice the prompt starts with.
    fn say_no(&mut self) {
        self.enter();
        self.key(KeyInput::new(LogicalKey::Enter));
    }

    /// Goes to the question, which may have opened on its own, and waits until it takes keys.
    fn enter(&mut self) {
        self.rest();
        self.press(LiveCmd::EnterPrompt);
        self.rest();
    }

    fn click(&mut self, plugin: &str, action: &str) {
        self.c.command(UiCommand::PluginAction {
            plugin: plugin.into(),
            action: Action::new(action),
        });
    }

    fn key(&mut self, key: KeyInput) {
        self.c.handle_key(key);
    }

    fn caret(&self) -> usize {
        let pane = self.c.ws.active_pane_id();
        let pane = self.c.ws.pane(pane).unwrap();
        pane.selections.primary().head.0
    }

    fn text(&self) -> String {
        let id = self.c.source.unwrap();
        self.c.text_doc(id).unwrap().text().to_string()
    }

    /// Lets the pause in typing and the time a prompt ignores keys pass.
    fn rest(&mut self) {
        let ago = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        self.c.studio.last_input = Some(ago);
        self.frame();
        if let Some(prompt) = &mut self.c.prompt {
            prompt.opened_at = ago;
            prompt.moved_at = prompt.moved_at.map(|_| ago);
        }
    }

    /// Everything on disk under the config, state and run directories.
    fn files(&self) -> BTreeMap<PathBuf, String> {
        fn walk(dir: &std::path::Path, found: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    found.insert(path, text);
                }
            }
        }
        let mut found = BTreeMap::new();
        for part in ["config", "state", "run"] {
            walk(&self.dir.join(part), &mut found);
        }
        found
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.c.shutdown_now();
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(&self.run);
    }
}

#[test]
fn a_panel_appears_changes_with_its_state_and_goes_back() {
    let mut w = Window::open("live-panel");
    let mut agent = w.granted("Claude Code", LiveScope::Interface);
    let caret = w.c.ws.active_pane_id();

    let first = w.module(
        &mut agent,
        put("tally", &tally("One", 1), None, LivePlace::Right),
    );
    assert_eq!((first.name.as_str(), first.generation), ("live_tally", 1));
    assert_eq!(first.health, LiveHealth::Running);
    assert!(first.view.contains("One"), "{}", first.view);
    assert_eq!(first.layout.len(), 1, "it says where it was painted");
    assert!(w.docked("live_tally"));

    w.click("live_tally", "add");
    w.click("live_tally", "add");
    assert_eq!(w.state("live_tally"), r#"{"count":2}"#);

    // The person types while the next version compiles.
    let id = agent.send(change("tally", &tally("Two", 10), 1)).unwrap();
    w.key(KeyInput::char('i'));
    let before = w.text();
    for c in "typed while it compiles ".chars() {
        w.key(KeyInput::char(c));
        w.frame();
    }
    let LiveAnswer::Module(second) = w.wait(&mut agent, id).unwrap() else {
        panic!("expected a module");
    };
    assert_eq!(second.generation, 2);
    assert_eq!(second.state, r#"{"count":2}"#, "state is carried over");
    assert_eq!(w.text(), format!("typed while it compiles {before}"));
    assert_eq!(w.c.ws.active_pane_id(), caret, "focus stays");
    assert_eq!(w.title("live_tally").as_deref(), Some("Two"));
    w.click("live_tally", "add");
    assert_eq!(w.state("live_tally"), r#"{"count":12}"#);

    // A broken change leaves everything as it is.
    for (source, code) in [
        ("import editor\npub fn view(", LiveErrorCode::Compile),
        (
            &*format!("{}\ntest \"no\" {{ assert_eq(1, 2) }}\n", tally("Bad", 1)),
            LiveErrorCode::Compile,
        ),
        (
            &*tally("Bad", 1).replace("pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {",
                "pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {\n    let bad = [1][5]\n"),
            LiveErrorCode::Runtime,
        ),
    ] {
        let e = w.refused(&mut agent, change("tally", source, 2));
        assert_eq!(e.code, code, "{e:?}");
        assert_eq!(w.title("live_tally").as_deref(), Some("Two"));
        assert_eq!(w.state("live_tally"), r#"{"count":12}"#);
        assert!(w.docked("live_tally"));
    }
    // One written against an old version is refused with the current one.
    let e = w.refused(&mut agent, change("tally", &tally("Old", 1), 1));
    assert_eq!((e.code, e.current), (LiveErrorCode::Stale, Some(2)));

    // Undo brings source and state back together.
    let back = w.module(&mut agent, LiveRequest::Undo { name: None });
    assert!(back.generation > 2 && back.view.contains("One"));
    assert_eq!(w.state("live_tally"), r#"{"count":2}"#);
    // Undoing the first change removes the module.
    assert!(matches!(
        w.call(&mut agent, LiveRequest::Undo { name: None }),
        Ok(LiveAnswer::Text { .. })
    ));
    assert!(w.c.plugins.plugin("live_tally").is_none() && !w.docked("live_tally"));
    assert!(w.ui().changes.is_empty());
    let e = w.refused(&mut agent, LiveRequest::Undo { name: None });
    assert_eq!(e.code, LiveErrorCode::NotFound);
}

#[test]
fn a_dry_run_shows_and_changes_nothing() {
    let mut w = Window::open("live-dry");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let LiveRequest::Put {
        name,
        source,
        base,
        place,
        reset,
        note,
        ..
    } = put("tally", &tally("Dry", 1), None, LivePlace::Right)
    else {
        unreachable!();
    };
    let report = w.module(
        &mut agent,
        LiveRequest::Put {
            name,
            source,
            base,
            place,
            reset,
            note,
            dry_run: true,
        },
    );
    assert_eq!(report.health, LiveHealth::Checked);
    assert!(report.view.contains("Dry"));
    assert!(w.c.plugins.plugin("live_tally").is_none());
    assert!(w.ui().changes.is_empty() && w.ui().pulses.is_empty());
}

#[test]
fn a_version_that_keeps_failing_goes_back_and_its_agent_learns_why() {
    let mut w = Window::open("live-rollback");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("lines", &item("status", "good"), None, LivePlace::Surfaces),
    );
    // It works for the open file and fails once the file grows.
    let fragile = item("status", "fragile").replace(
        "    editor.PluginView(title: \"Item\"",
        "    let _ = [1, 2, 3, 4, 5][editor.line_count()]\n    editor.PluginView(title: \"Item\"",
    );
    let bad = w.module(&mut agent, change("lines", &fragile, 1));
    assert_eq!(bad.generation, 2);
    w.key(KeyInput::char('i'));
    w.key(KeyInput::new(LogicalKey::Enter));
    w.key(KeyInput::new(LogicalKey::Enter));
    w.until("the rollback", |w| {
        matches!(
            w.ui().changes.last().unwrap().state,
            LiveChangeState::RolledBack(_)
        )
    });
    w.frame();
    let shown: Vec<_> =
        w.c.surface_items()
            .iter()
            .map(|i| i.node.text.clone())
            .collect();
    assert!(shown.iter().any(|t| t.starts_with("good")), "{shown:?}");
    let status = w.status(&mut agent);
    let LiveHealth::RolledBack { reason, restored } = &status.modules[0].health else {
        panic!("{:?}", status.modules[0].health);
    };
    assert!(
        !reason.is_empty() && *restored == Some(1),
        "{reason} {restored:?}"
    );
    assert!(w.c.toasts().iter().any(|t| t.title.contains("lines")));
    assert_eq!(w.ui().clients[0].activity, "", "that change is gone");
    // Undoing it costs nothing that works, whoever does it.
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.ui().changes.len(), 1);
    assert!(w.c.plugins.plugin("live_lines").unwrap().is_runnable());
    let base = w.status(&mut agent).modules[0].generation;
    let fragile = fragile.replace("4, 5]", "4, 5, 6, 7, 8]");
    w.module(&mut agent, change("lines", &fragile, base));
    for _ in 0..5 {
        w.key(KeyInput::new(LogicalKey::Enter));
    }
    w.until("the rollback", |w| {
        matches!(
            w.ui().changes.last().unwrap().state,
            LiveChangeState::RolledBack(_)
        )
    });
    w.call(&mut agent, LiveRequest::Undo { name: None })
        .unwrap();
    w.frame();
    assert_eq!(w.ui().changes.len(), 1);
    assert!(w.c.plugins.plugin("live_lines").unwrap().is_runnable());
    // The next one takes the version that is left.
    w.press(LiveCmd::Undo { to: None });
    assert!(w.c.plugins.plugin("live_lines").is_none());
    assert!(w.ui().changes.is_empty());
}

#[test]
fn an_approved_change_that_fails_is_not_called_one_that_kept_failing() {
    let mut w = Window::open("live-never-started");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("mark", &tally("One", 1), None, LivePlace::Right),
    );
    let broken = acting("editor.git_commit", "let _ = editor.git_commit(\"x\")").replace(
        "    editor.PluginView(title",
        "    let _ = [1][5]\n    editor.PluginView(title",
    );
    let asked = w.module(&mut agent, change("mark", &broken, 1));
    assert!(matches!(asked.health, LiveHealth::NeedsApproval { .. }));
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.say_yes();
    w.until("the failure", |w| !w.c.toasts().is_empty());
    let told = w.c.toasts().last().unwrap().clone();
    assert_eq!(told.title, "Could not start mark");
    assert!(told.detail.contains("you allowed"), "{told:?}");
    assert_eq!(w.title("live_mark").as_deref(), Some("One"));
}

#[test]
fn a_wish_that_reaches_nobody_goes_back_to_the_field() {
    let mut w = Window::open("live-refused-ask");
    for n in 1..3 {
        w.press(LiveCmd::Ask(" ".into()));
        assert_eq!(w.ui().refused_asks, n);
    }
}

#[test]
fn the_palette_finds_the_ask_field_by_the_words_people_look_for() {
    let mut w = Window::open("live-palette");
    for word in ["change", "ask", "live", "customize"] {
        let rows = w.c.palette_rows(word);
        let row = rows.iter().find(|(_, cmd)| *cmd == CommandId::ChangeZeile);
        let (row, _) = row.unwrap_or_else(|| panic!("nothing for {word}"));
        assert_eq!(row.hint, zeile_ui_rune::LIVE_ASK_KEYS);
    }
    w.c.command(UiCommand::RunCommand(CommandId::ChangeZeile));
    assert!(w.c.take_live_ask_request());
    w.c.stop_live();
    let rows = w.c.palette_rows("change");
    assert!(rows.iter().all(|(_, cmd)| *cmd != CommandId::ChangeZeile));
}

#[test]
fn an_answer_waits_for_the_person_and_a_question_for_an_answer() {
    let mut w = Window::open("live-news-age");
    let later = |secs| Instant::now() + Duration::from_secs(secs);
    let news = |asks| LiveNews {
        text: "It is there.".into(),
        asks,
        ..LiveNews::default()
    };
    w.c.studio.last_input = None;
    w.c.show_live_news("t1", 0, news(false));
    w.c.age_news(later(600));
    assert!(w.c.live_news().is_some(), "nobody was there to read it");
    w.c.studio.last_input = Some(later(1));
    w.c.age_news(later(10));
    assert!(w.c.next_live_tick().is_some(), "it goes on its own");
    assert!(w.c.live_news().is_some());
    w.c.age_news(later(30));
    assert!(w.c.live_news().is_none());

    w.c.show_live_news("t1", 0, news(true));
    w.c.studio.last_input = Some(later(1));
    w.c.age_news(later(600));
    assert!(w.c.live_news().is_some());
    // The next wish is the answer.
    w.c.agents.set_providers(crate::scenes::demo_providers());
    w.press(LiveCmd::Pause);
    w.press(LiveCmd::Ask("Yes".into()));
    assert_eq!(w.ui().refused_asks, 1, "nothing it does would arrive");
    assert!(w.c.live_news().is_some());
    w.press(LiveCmd::Resume);
    w.c.live_command(LiveCmd::Ask("Yes".into()));
    assert!(w.c.live_news().is_none());
}

#[test]
fn whoever_loses_their_place_is_named() {
    let mut w = Window::open("live-fifth");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let mut add = |w: &mut Window, name: &str| {
        w.module(
            &mut agent,
            put(name, &tally(name, 1), None, LivePlace::Right),
        )
    };
    for name in ["one", "two", "three", "four"] {
        let module = add(&mut w, name);
        assert!(module.diagnostics.is_empty(), "{:?}", module.diagnostics);
    }
    let fifth = add(&mut w, "five");
    let said = &fifth.diagnostics.last().unwrap().message;
    assert!(said.contains("`live_one` is off screen"), "{said}");
    let status = w.c.ws.status().unwrap().text.clone();
    assert_eq!(status, "one made way for five");
    assert!(!w.docked("live_one") && w.docked("live_five"));
    // A new version of a panel that is there already moves nothing.
    let again = change("five", &tally("again", 1), 1);
    let again = w.module(&mut agent, again);
    assert!(again.diagnostics.is_empty(), "{:?}", again.diagnostics);
    // One that comes back in takes the place of the oldest there.
    let back = LiveRequest::Put {
        name: "one".into(),
        source: tally("one", 1),
        base: Some(1),
        place: Some(LivePlace::Left),
        reset: false,
        dry_run: false,
        note: String::new(),
    };
    let back = w.module(&mut agent, back);
    let said = &back.diagnostics.last().unwrap().message;
    assert!(said.contains("`live_two` is off screen"), "{said}");
    // So does one that leaves the bars for an edge.
    let badge = item("status", "x");
    w.module(&mut agent, put("bar", &badge, None, LivePlace::Surfaces));
    let edge = w.module(&mut agent, put("bar", &badge, Some(1), LivePlace::Right));
    let said = &edge.diagnostics.last().unwrap().message;
    assert!(said.contains("`live_three` is off screen"), "{said}");
}

#[test]
fn a_tested_press_leaves_no_state_of_what_never_happened() {
    let mut w = Window::open("live-send-back");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let press = |name: &str| LiveRequest::Send {
        name: "clock".into(),
        action: Action::new(name),
    };
    let source = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "stopped") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.request_work, editor.storage_set] {
    if let editor.Event::Action(a) = ev {
        if a.name == "start" {
            let _ = editor.request_work(editor.timer("clock", 1000, 60))
            return editor.StateEnvelope(json: "running")
        }
        if a.name == "save" {
            let _ = editor.storage_set("a", "b")
            return editor.StateEnvelope(json: "saved")
        }
        if a.name == "label" { return editor.StateEnvelope(json: "labelled") }
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: state.json, panel: editor.panel("sidebar", [
        editor.button("start", state.json, editor.Action(name: "start")),
        editor.button("save", "Save", editor.Action(name: "save")),
        editor.button("label", "Label", editor.Action(name: "label")),
    ]))
}
"#;
    w.module(&mut agent, put("clock", source, None, LivePlace::Right));
    for (name, led_to) in [("start", "running"), ("save", "saved")] {
        let tested = w.module(&mut agent, press(name));
        assert_eq!(tested.effects.len(), 1, "{:?}", tested.effects);
        assert_eq!(tested.state, led_to, "what it would have led to");
        assert!(tested.view.contains(led_to), "{}", tested.view);
        let said = &tested.diagnostics[0].message;
        let told = "Test only. The clock panel in the window did not change. ";
        assert!(said.starts_with(told), "{said}");
        assert_eq!(w.state("live_clock"), "stopped");
        assert_eq!(w.title("live_clock").as_deref(), Some("stopped"));
    }
    // One that runs is named, so nobody says that the press stopped it.
    w.click("live_clock", "start");
    let tested = w.module(&mut agent, press("start"));
    let said = &tested.diagnostics[0].message;
    assert!(
        said.contains("did not change; its timer still runs. "),
        "{said}"
    );
    // In the words that the person gets to read when they are asked for it.
    let would = "would run timers and tasks in the background (editor.request_work)";
    assert_eq!(tested.effects, [would]);
    let tested = w.module(&mut agent, press("label"));
    assert!(tested.effects.is_empty() && tested.diagnostics.is_empty());
    assert_eq!(w.state("live_clock"), "labelled", "nothing was withheld");
    assert_eq!(w.title("live_clock").as_deref(), Some("labelled"));
}

#[test]
fn an_icon_that_does_not_exist_is_named_with_ones_that_do() {
    let mut w = Window::open("live-icons");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = |icon: &str| {
        format!(
            r#"import editor
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    editor.PluginView(title: "Icons", panel: editor.panel("sidebar", [
        editor.leaf(editor.UiNode(id: "a", kind: editor.NodeKind::ListItem, text: "A", icon: "{icon}")),
    ]))
}}
"#
        )
    };
    for (n, (icon, close)) in [
        ("check-circle", Some("circle-check")),
        ("fodler", Some("folder")),
        ("folder", None),
        ("drag-x", None),
    ]
    .into_iter()
    .enumerate()
    {
        let base = n.checked_sub(1).map(|_| n as u64);
        let module = w.module(
            &mut agent,
            put("icons", &source(icon), base, LivePlace::Right),
        );
        match close {
            Some(close) => {
                let said = &module.diagnostics[0].message;
                assert!(said.contains(&format!("no icon `{icon}`")), "{said}");
                assert!(said.contains(close), "{said}");
            }
            None => assert!(module.diagnostics.is_empty(), "{:?}", module.diagnostics),
        }
    }
}

#[test]
fn the_bar_says_nothing_that_is_no_longer_so() {
    let mut w = Window::open("live-activity");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let says = |w: &Window| w.ui().clients[0].activity.clone();
    w.module(
        &mut agent,
        put("tally", &tally("One", 1), None, LivePlace::Right),
    );
    let e = w.refused(&mut agent, change("tally", "import editor\nfn (", 1));
    assert_eq!(e.code, LiveErrorCode::Compile);
    assert_eq!(says(&w), "is fixing tally");
    w.module(&mut agent, change("tally", &tally("Two", 1), 1));
    assert_eq!(says(&w), "changed tally");
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(says(&w), "");
    w.style(&mut agent, json!({"font_size": 20})).unwrap();
    assert_eq!(says(&w), "changed how the window looks");
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(says(&w), "");
    // What a session did to something else is still so.
    w.module(
        &mut agent,
        put("other", &tally("Other", 1), None, LivePlace::Left),
    );
    let first = w.ui().changes[0].id;
    w.press(LiveCmd::Undo { to: Some(first) });
    assert_eq!(says(&w), "");
    assert!(w.docked("live_tally"));
}

#[test]
fn a_live_status_line_stands_in_and_gives_way() {
    let mut w = Window::open("live-replace");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let place = LivePlace::Replace("status_line".into());
    assert_eq!(w.c.chrome().status_replacement, None);
    w.module(
        &mut agent,
        put("first", &item("status", "first"), None, place.clone()),
    );
    w.frame();
    assert_eq!(
        w.c.chrome().status_replacement.as_deref(),
        Some("live_first")
    );
    w.module(
        &mut agent,
        put("second", &item("status", "second"), None, place),
    );
    w.frame();
    assert_eq!(
        w.c.chrome().status_replacement.as_deref(),
        Some("live_second")
    );
    // Changing the older one does not push the newer one aside.
    w.module(&mut agent, change("first", &item("status", "again"), 1));
    w.frame();
    assert_eq!(
        w.c.chrome().status_replacement.as_deref(),
        Some("live_second")
    );
    let gone = LiveRequest::Remove {
        name: "second".into(),
    };
    w.call(&mut agent, gone).unwrap();
    w.frame();
    assert_eq!(
        w.c.chrome().status_replacement.as_deref(),
        Some("live_first")
    );
    // A trusted prompt always has the built-in status line.
    w.c.quit_confirm = Some(zeile_ui_rune::QuitConfirm {
        dirty: 1,
        live: Vec::new(),
    });
    assert_eq!(w.c.chrome().status_replacement, None);
    w.c.quit_confirm = None;
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.c.chrome().status_replacement, None);

    // The places where the person answers agents cannot be replaced.
    let mut agent = w.granted("Agent", LiveScope::Edit);
    for surface in ["agent", "agent_studio"] {
        let e = w.refused(
            &mut agent,
            put(
                "x",
                &tally("x", 1),
                None,
                LivePlace::Replace(surface.into()),
            ),
        );
        assert_eq!(e.code, LiveErrorCode::Refused);
    }
    let e = w.refused(
        &mut agent,
        put(
            "x",
            &tally("x", 1),
            None,
            LivePlace::Replace("permission".into()),
        ),
    );
    assert_eq!(e.code, LiveErrorCode::NotFound);

    // Nor does one stand next to the question whether to let somebody in.
    let place = LivePlace::Replace("status_line".into());
    w.module(
        &mut agent,
        put("third", &item("status", "third"), None, place),
    );
    assert!(w.c.chrome().status_replacement.is_some());
    let mut other = w.client();
    other.send(hello("Other", None)).unwrap();
    w.until("the prompt", |w| w.ui().grant.is_some());
    assert_eq!(w.c.chrome().status_replacement, None);
    let id = w.ui().grant.clone().unwrap().id;
    w.press(LiveCmd::Deny { id });
    assert!(w.c.chrome().status_replacement.is_some());
}

#[test]
fn a_failing_module_out_of_sight_lets_the_window_sleep() {
    let mut w = Window::open("live-idle");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Hidden", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Surfaces));
    let gate = w.c.view_gates.entry("live_tally".into()).or_default();
    gate.retry_at = Some(Instant::now());
    assert!(w.c.next_live_tick().is_some());
    w.frame();
    assert_eq!(w.c.next_live_tick(), None);
}

#[test]
fn an_open_panel_is_replaced_in_place_and_comes_back() {
    let mut w = Window::open("live-panel-replace");
    w.c.show_sidebar("outline");
    assert!(w.in_sidebar("outline"));
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let place = LivePlace::Replace("outline".into());
    w.module(&mut agent, put("tree", &tally("Mine", 1), None, place));
    assert!(w.in_sidebar("live_tree"));
    w.press(LiveCmd::Pause);
    assert!(w.in_sidebar("outline"), "a pause brings the original back");
    w.press(LiveCmd::Resume);
    assert!(w.in_sidebar("live_tree"));
    w.press(LiveCmd::Undo { to: None });
    assert!(w.in_sidebar("outline"));
}

#[test]
fn style_lies_over_the_config_and_never_in_it() {
    let mut w = Window::open("live-style");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let (theme, size) = (w.c.theme_id.clone(), w.c.view_prefs().font_size);
    w.c.save_session();
    let before = w.files();
    w.style(
        &mut agent,
        json!({"font_size": 22, "theme": "zeile-light", "layout.status": "top", "zen_width": 900}),
    )
    .unwrap();
    assert!((w.c.view_prefs().font_size - 22.0).abs() < f32::EPSILON);
    assert_eq!(w.c.theme_id, "zeile-light");
    assert_eq!(w.c.chrome().layout.status, BarPosition::Top);
    assert!((w.c.chrome().zen_width - 900.0).abs() < f32::EPSILON);
    assert!(matches!(
        w.ui().pulses.last().unwrap().target,
        LivePulseTarget::Window
    ));
    w.c.save_session();
    assert_eq!(w.files(), before, "nothing was written");

    // Nothing that names a program, a plugin or a key.
    for id in [
        "agent_command",
        "keymap",
        "plugins",
        "keybindings",
        "layout.panels",
        "x",
    ] {
        let e = w.style(&mut agent, json!({ id: "sh" })).unwrap_err();
        assert_eq!(e.code, LiveErrorCode::NotFound, "{id}");
    }
    // A size the window would not show is refused with the ones it does.
    let e = w.style(&mut agent, json!({"font_size": 200})).unwrap_err();
    assert_eq!(e.code, LiveErrorCode::Invalid);
    assert!(e.message.contains("10 to 28"), "{}", e.message);
    // One bad value refuses all of them.
    let e = w
        .style(
            &mut agent,
            json!({"font_size": 25, "theme": "no-such-theme"}),
        )
        .unwrap_err();
    assert_eq!(e.code, LiveErrorCode::NotFound);
    assert!((w.c.view_prefs().font_size - 22.0).abs() < f32::EPSILON);

    // Null gives one setting back, undo brings the override back.
    w.style(&mut agent, json!({ "font_size": null })).unwrap();
    assert!((w.c.view_prefs().font_size - size).abs() < f32::EPSILON);
    w.call(&mut agent, LiveRequest::Undo { name: None })
        .unwrap();
    assert!((w.c.view_prefs().font_size - 22.0).abs() < f32::EPSILON);

    // The person's own later choice wins and stays.
    assert!(w.c.app_command("theme catppuccin-mocha"));
    w.frame();
    assert_eq!(w.c.theme_id, "catppuccin-mocha");
    let mut status = w.status(&mut agent);
    assert!(status.style.remove("theme").is_none() && status.style.len() == 3);

    w.press(LiveCmd::End { session: None });
    assert_eq!(w.c.theme_id, "catppuccin-mocha");
    assert!((w.c.view_prefs().font_size - size).abs() < f32::EPSILON);
    assert_eq!(w.c.chrome().layout.status, BarPosition::Bottom);
    assert_ne!(w.c.theme_id, theme);
}

#[test]
fn a_theme_from_a_session_goes_when_it_ends() {
    let mut w = Window::open("live-theme");
    let theme = w.c.theme_id.clone();
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.style(&mut agent, json!({"theme": "zeile-light"}))
        .unwrap();
    w.style(&mut agent, json!({"theme": "catppuccin-mocha"}))
        .unwrap();
    w.press(LiveCmd::Pause);
    assert_eq!(w.c.theme_id, theme);
    w.press(LiveCmd::Resume);
    assert_eq!(w.c.theme_id, "catppuccin-mocha");
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.c.theme_id, "zeile-light");
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.c.theme_id, theme);
}

#[test]
fn pause_takes_everything_away_and_resume_brings_it_back() {
    let mut w = Window::open("live-pause");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Panel", 1), None, LivePlace::Right),
    );
    w.module(
        &mut agent,
        put("lines", &item("status", "item"), None, LivePlace::Surfaces),
    );
    let moded = tally("Moded", 1).replace(
        "record Tally",
        "pub pure fn extensions() -> editor.Extensions {\n    editor.Extensions(commands: [\"add\": \"Add\"], mode: \"Tally\", mode_keys: [\"x\": \"add\"])\n}\n\nrecord Tally",
    );
    w.module(&mut agent, put("moded", &moded, None, LivePlace::Surfaces));
    w.style(&mut agent, json!({"font_size": 25})).unwrap();
    w.click("live_tally", "add");
    w.c.toggle_plugin_mode("live_moded");
    w.key(KeyInput::char('x'));
    assert_eq!(w.state("live_moded"), r#"{"count":1}"#);
    w.frame();
    assert!(w.docked("live_tally") && !w.c.surface_items().is_empty());

    // One change is on its way when the person says stop.
    let late = agent.send(change("tally", &tally("Late", 1), 1)).unwrap();
    w.press(LiveCmd::Pause);
    assert!(w.ui().paused);
    assert!(!w.docked("live_tally"));
    assert!(w.c.surface_items().is_empty(), "{:?}", w.c.surface_items());
    assert!((w.c.view_prefs().font_size - 25.0).abs() > f32::EPSILON);
    let text = w.text();
    w.key(KeyInput::char('x'));
    assert_eq!(
        w.state("live_moded"),
        r#"{"count":1}"#,
        "its keys are the editor's"
    );
    w.key(KeyInput::char('u'));
    assert_eq!(w.text(), text);
    let mut palette = Vec::new();
    w.c.extend_palette(&mut palette);
    assert!(!palette.iter().any(|(_, label)| label.contains("live_")));
    w.click("live_tally", "add");
    w.c.run_plugin_command("live_moded", "add");
    w.c.show_sidebar("live_tally");
    w.c.open_plugin_buffer("live_tally");
    assert!(!w.in_sidebar("live_tally"));
    assert_eq!(w.state("live_tally"), r#"{"count":1}"#);

    let e = w.wait(&mut agent, late).unwrap_err();
    assert_eq!(e.code, LiveErrorCode::Paused);
    for request in [
        put("new", &tally("New", 1), None, LivePlace::Right),
        LiveRequest::Undo { name: None },
        LiveRequest::Remove {
            name: "tally".into(),
        },
        LiveRequest::Send {
            name: "tally".into(),
            action: Action::new("add"),
        },
        LiveRequest::Style {
            sheet: StyleSheet::default(),
            settings: BTreeMap::from([("font_size".into(), json!(30))]),
        },
    ] {
        assert_eq!(w.refused(&mut agent, request).code, LiveErrorCode::Paused);
    }
    assert!(w.status(&mut agent).paused);

    w.press(LiveCmd::Resume);
    w.frame();
    assert!(w.docked("live_tally") && !w.c.surface_items().is_empty());
    assert_eq!(w.title("live_tally").as_deref(), Some("Panel"));
    assert_eq!(w.state("live_tally"), r#"{"count":1}"#);
    assert!((w.c.view_prefs().font_size - 25.0).abs() < f32::EPSILON);
}

#[test]
fn sessions_cannot_touch_each_other() {
    let mut w = Window::open("live-two");
    let mut one = w.granted("One", LiveScope::Interface);
    let mut two = w.granted("Two", LiveScope::Edit);
    w.module(
        &mut one,
        put("tally", &tally("Mine", 1), None, LivePlace::Right),
    );
    let name = || "tally".to_owned();
    for request in [
        change("tally", &tally("Theirs", 1), 1),
        LiveRequest::Undo { name: Some(name()) },
        LiveRequest::Remove { name: name() },
        LiveRequest::Source { name: name() },
        LiveRequest::Look { name: Some(name()) },
        LiveRequest::Picture { name: name() },
        LiveRequest::Eval {
            expression: "state.json".into(),
            module: Some(name()),
        },
        LiveRequest::Send {
            name: name(),
            action: Action::new("add"),
        },
        // Nor a control of an installed plugin.
        LiveRequest::Send {
            name: "outline".into(),
            action: Action::new("open"),
        },
        LiveRequest::Remove {
            name: "outline".into(),
        },
    ] {
        let e = w.refused(&mut two, request.clone());
        assert!(
            matches!(e.code, LiveErrorCode::Denied | LiveErrorCode::NotFound),
            "{request:?}: {e:?}"
        );
    }
    let e = w.refused(&mut two, LiveRequest::Undo { name: None });
    assert_eq!(e.code, LiveErrorCode::NotFound);
    assert_eq!(w.title("live_tally").as_deref(), Some("Mine"));
    assert_eq!(w.state("live_tally"), r#"{"count":0}"#);
    // It learns that the name is taken, and nothing about the module.
    assert!(w.status(&mut two).modules.is_empty());
    assert_eq!(w.status(&mut one).modules.len(), 1);
    let look = LiveRequest::Look { name: None };
    let LiveAnswer::Text { text } = w.call(&mut two, look).unwrap() else {
        panic!("an outline");
    };
    assert!(text.contains("live_tally of another session"), "{text}");

    // Ending one leaves the other.
    w.module(
        &mut two,
        put("other", &tally("Other", 1), None, LivePlace::Left),
    );
    let id = w.ui().clients.iter().find(|c| c.name == "One").unwrap();
    let end = LiveCmd::End {
        session: Some(id.session.clone()),
    };
    w.press(end);
    assert!(w.c.plugins.plugin("live_tally").is_none() && w.docked("live_other"));
    assert!(
        one.call(LiveRequest::Status, Duration::from_secs(1))
            .is_err()
    );
    assert_eq!(w.status(&mut two).modules.len(), 1);
}

#[test]
fn a_client_that_vanishes_leaves_what_it_made_and_nothing_else() {
    let mut w = Window::open("live-vanish");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Kept", 1), None, LivePlace::Right),
    );
    agent.send(change("tally", &tally("Unseen", 1), 1)).unwrap();
    agent
        .send(put("late", &tally("Late", 1), None, LivePlace::Left))
        .unwrap();
    // Let the first one start before the line goes dead.
    w.until("the put", |w| w.ui().clients.iter().any(|c| c.working));
    drop(agent);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    for _ in 0..300 {
        w.frame();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(w.title("live_tally").as_deref(), Some("Kept"));
    assert!(w.c.plugins.plugin("live_late").is_none());
    assert!(w.docked("live_tally"), "what was there stays");
    assert_eq!(w.ui().changes.last().unwrap().client, "Agent");

    // Back under its name, it continues where it was.
    let mut again = w.granted("Agent", LiveScope::Interface);
    let next = w.module(&mut again, change("tally", &tally("Next", 1), 1));
    assert_eq!(next.generation, 2);
    drop(again);
    w.until("the goodbye", |w| w.ui().clients.is_empty());
    w.press(LiveCmd::Undo { to: Some(0) });
    assert!(w.c.plugins.plugin("live_tally").is_none());
}

#[test]
fn a_prompt_nobody_waits_for_is_withdrawn_and_a_no_holds() {
    let mut w = Window::open("live-knock");
    let mut shy = w.client();
    shy.send(hello("Shy", None)).unwrap();
    w.until("the prompt", |w| w.ui().grant.is_some());
    // Without an answer it can do nothing at all.
    let id = shy.send(LiveRequest::Status).unwrap();
    assert!(w.wait(&mut shy, id).is_err());
    let old = w.ui().grant.clone().unwrap().id;
    drop(shy);
    w.until("the withdrawal", |w| w.ui().grant.is_none());
    w.press(LiveCmd::Grant {
        id: old,
        scope: LiveScope::Edit,
    });
    assert!(w.ui().clients.is_empty());

    let mut pest = w.client();
    let id = pest.send(hello("Pest", None)).unwrap();
    w.until("the prompt", |w| w.ui().grant.is_some());
    let id2 = w.ui().grant.clone().unwrap().id;
    w.press(LiveCmd::Deny { id: id2 });
    assert_eq!(
        w.wait(&mut pest, id).unwrap_err().code,
        LiveErrorCode::Denied
    );
    let mut pest = w.client();
    let e = w.refused(&mut pest, hello("Pest", None));
    assert_eq!(e.code, LiveErrorCode::Denied);
    assert!(w.ui().grant.is_none());

    let mut thief = w.client();
    let e = w.refused(&mut thief, hello("Thief", Some("0".repeat(32))));
    assert_eq!(e.code, LiveErrorCode::Denied);
}

#[test]
fn a_link_lets_one_thread_in_until_it_is_revoked() {
    let mut w = Window::open("live-link");
    let old = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let link = w.c.live_link("t1", LiveScope::Edit).unwrap();
    assert_eq!(Some(link.socket.as_path()), w.c.live_socket());
    let mut agent = w.client();
    let e = w.refused(&mut agent, hello("Old", Some(old.token)));
    assert_eq!(e.code, LiveErrorCode::Denied);
    let mut agent = w.client();
    let answer = w.call(&mut agent, hello("Codex", Some(link.token.clone())));
    assert!(
        matches!(
            answer,
            Ok(LiveAnswer::Welcome {
                scope: LiveScope::Edit,
                ..
            })
        ),
        "{answer:?}"
    );
    assert!(w.ui().grant.is_none(), "nobody was asked again");
    w.module(
        &mut agent,
        put("tally", &tally("Mine", 1), None, LivePlace::Right),
    );
    w.c.revoke_live_link("t1");
    w.frame();
    assert!(w.ui().clients.is_empty());
    assert!(
        w.docked("live_tally"),
        "its work stays until the person ends it"
    );
    let mut agent = w.client();
    let e = w.refused(&mut agent, hello("Codex", Some(link.token)));
    assert_eq!(e.code, LiveErrorCode::Denied);
    // The thread's next turn continues with its modules.
    let link = w.c.live_link("t1", LiveScope::Interface).unwrap();
    let mut agent = w.client();
    w.call(&mut agent, hello("Codex", Some(link.token.clone())))
        .unwrap();
    w.module(&mut agent, change("tally", &tally("More", 1), 1));
    w.press(LiveCmd::End { session: None });
    assert!(w.c.plugins.plugin("live_tally").is_none());
    let mut agent = w.client();
    let e = w.refused(&mut agent, hello("Codex", Some(link.token)));
    assert_eq!(e.code, LiveErrorCode::Denied);
}

#[test]
fn a_plugins_edit_is_undone_apart_from_the_typing_around_it() {
    let mut w = Window::open("live-undo-step");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    for (name, effect, edit) in [
        (
            "one",
            "editor.propose_edit, editor.buffer_id",
            "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
        ),
        (
            "many",
            "editor.apply_edits, editor.buffer_id, editor.buffer_revision",
            "let _ = editor.apply_edits(editor.EditBatch(
                buffer_id: editor.buffer_id(), revision: editor.buffer_revision(),
                edits: [editor.TextEdit(start_byte: 0, end_byte: 0, insert: \"!\")]).to_json())",
        ),
    ] {
        let source = acting(effect, edit);
        w.module(&mut agent, put(name, &source, None, LivePlace::Right));
        let before = w.text();
        let typing = |w: &mut Window, text: &str| {
            text.chars().for_each(|c| w.key(KeyInput::char(c)));
        };
        w.key(KeyInput::char('i'));
        typing(&mut w, "ab");
        w.click(&format!("live_{name}"), "go");
        w.until("the edit", |w| w.text().starts_with('!'));
        typing(&mut w, "cd");
        assert_eq!(w.text(), format!("!abcd{before}"), "{name}");
        w.key(KeyInput::new(LogicalKey::Escape));
        for left in [format!("!ab{before}"), format!("ab{before}"), before] {
            w.key(KeyInput::char('u'));
            assert_eq!(w.text(), left, "{name}");
        }
    }
}

#[test]
fn a_permission_is_asked_once_and_never_answered_by_typing() {
    let mut w = Window::open("live-ask");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.key(KeyInput::char('i'));
    let locked = w.files();
    let asked = w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    assert!(
        matches!(
            &asked.health,
            LiveHealth::NeedsApproval { previous: None, .. }
        ),
        "{asked:?}"
    );
    assert_eq!(
        w.ui().changes.last().unwrap().state,
        LiveChangeState::Waiting
    );
    assert!(w.c.capability_prompt().is_none(), "the person is typing");
    assert!(!w.docked("live_mark"));
    // It cannot be pressed, looked behind, or talked past the prompt.
    let send = LiveRequest::Send {
        name: "mark".into(),
        action: Action::new("go"),
    };
    assert!(w.call(&mut agent, send.clone()).is_err());

    w.rest();
    let prompt = w.c.capability_prompt().unwrap().clone();
    assert_eq!(prompt.plugin, "live_mark");
    let ask = prompt.ask.unwrap();
    assert_eq!(ask.title, "Agent wants its mark panel to change your text");
    assert!(!ask.on_yes, "Deny is chosen at first");
    // F6 gives it the keyboard, but no letter answers it or gets past it.
    w.press(LiveCmd::EnterPrompt);
    let before = w.text();
    for c in "andthenanyotherwords".chars() {
        w.rest();
        w.key(KeyInput::char(c));
    }
    w.rest();
    w.c.ime_commit("也");
    assert_eq!(w.text(), before);
    let still = w.c.capability_prompt().and_then(|p| p.ask.clone());
    assert!(still.is_some_and(|ask| !ask.on_yes && !ask.ready));
    // Typing on takes an aim back.
    let aimed = |w: &Window| {
        w.c.capability_prompt()
            .unwrap()
            .ask
            .as_ref()
            .unwrap()
            .on_yes
    };
    // Tab and the arrows choose at once. Only Enter has to wait.
    w.press(LiveCmd::EnterPrompt);
    w.key(KeyInput::new(LogicalKey::Tab));
    assert!(aimed(&w));
    w.key(KeyInput::new(LogicalKey::Enter));
    assert!(w.c.capability_prompt().is_some(), "too early");
    assert!(aimed(&w));
    w.key(KeyInput::new(LogicalKey::Right));
    assert!(!aimed(&w));
    w.key(KeyInput::new(LogicalKey::Down));
    assert!(aimed(&w));
    w.rest();
    w.c.ime_commit("也");
    assert!(!aimed(&w), "composed text takes the aim back too");
    w.rest();
    w.key(KeyInput::new(LogicalKey::Right));
    assert!(aimed(&w));
    w.key(KeyInput::char('j'));
    assert!(!aimed(&w));
    w.rest();
    w.key(KeyInput::new(LogicalKey::Tab));
    w.rest();
    w.key(KeyInput::char(' '));
    assert!(!aimed(&w));
    // An early Enter answers nothing and keeps the choice, and the wait starts anew.
    w.rest();
    w.key(KeyInput::new(LogicalKey::Tab));
    for _ in 0..3 {
        w.key(KeyInput::new(LogicalKey::Enter));
        assert!(aimed(&w));
        assert!(!w.c.prompt.as_ref().unwrap().armed());
    }
    w.c.prompt.as_mut().unwrap().opened_at = Instant::now();
    w.c.decide_capabilities("live_mark", true);
    assert!(
        w.c.capability_prompt().is_some(),
        "nor does a click at once"
    );
    w.rest();
    w.frame();
    assert!(w.c.capability_prompt().unwrap().ask.as_ref().unwrap().ready);
    w.key(KeyInput::new(LogicalKey::Enter));
    w.until("the start", |w| w.docked("live_mark"));
    assert_eq!(
        w.ui().changes.last().unwrap().state,
        LiveChangeState::Applied
    );
    assert_eq!(w.ui().changes.len(), 1);
    assert_eq!(w.files(), locked, "a live approval is not remembered");

    // A click by the person edits; the same press by the agent only says what it would do.
    let text = w.text();
    let tried = w.module(&mut agent, send);
    assert!(!tried.effects.is_empty());
    assert_eq!(w.text(), text);
    w.click("live_mark", "go");
    assert_eq!(w.text(), format!("!{text}"));

    // More of the same kind needs no second prompt, another kind does and may be denied.
    let more = edits.replace("\"!\"", "\"?\"");
    let next = w.module(&mut agent, change("mark", &more, asked.generation));
    assert_eq!(next.health, LiveHealth::Running);
    let commits = acting("editor.git_commit", "let _ = editor.git_commit(\"x\")");
    let asked = w.module(&mut agent, change("mark", &commits, next.generation));
    assert!(matches!(
        asked.health,
        LiveHealth::NeedsApproval {
            previous: Some(_),
            ..
        }
    ));
    w.say_no();
    assert!(w.c.capability_prompt().is_none());
    assert!(w.docked("live_mark"), "the version before keeps running");
    let e = w.refused(&mut agent, change("mark", &commits, next.generation));
    assert_eq!(e.code, LiveErrorCode::Denied, "a no is not asked again");

    // Nor is it in other words: the person has some peace first.
    let again = commits.replace("\"x\"", "\"y\"");
    w.module(&mut agent, change("mark", &again, next.generation));
    w.rest();
    assert!(w.c.capability_prompt().is_none());
    assert!(w.c.next_live_tick().unwrap() > Instant::now());
    w.c.live.denied_at = None;
    w.rest();
    assert!(w.c.capability_prompt().is_some());

    // A copy under another name goes with it, and what ran before it stays.
    let calm = tally("copy", 1);
    w.module(&mut agent, put("copy", &calm, None, LivePlace::Right));
    assert!(w.docked("live_copy"));
    w.module(&mut agent, change("copy", &again, 1));
    w.module(&mut agent, put("third", &again, None, LivePlace::Right));
    w.say_no();
    assert!(w.docked("live_copy"));
    assert!(w.c.plugins.plugin("live_third").is_none());
    w.c.live.denied_at = None;
    w.rest();
    assert!(w.c.capability_prompt().is_none(), "nothing is left to ask");

    // Some things are never on offer.
    let manage = acting(
        "editor.plugin_manage",
        "let _ = editor.plugin_manage(\"enable\", \"x\")",
    );
    let e = w.refused(&mut agent, put("boss", &manage, None, LivePlace::Right));
    assert_eq!(e.code, LiveErrorCode::Refused, "{e:?}");
}

#[test]
fn a_question_waits_in_the_bar_while_the_person_types() {
    let mut w = Window::open("live-calm-ask");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    let typed = |w: &mut Window, ago: u64| {
        let at = Instant::now().checked_sub(Duration::from_millis(ago));
        w.c.studio.last_input = at;
        w.frame();
    };
    let asks = |w: &Window| w.ui().permission.clone().map(|p| p.client);
    let review = || LiveCmd::Review {
        module: "live_mark".into(),
    };
    typed(&mut w, 0);
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    typed(&mut w, 2000);
    assert!(
        w.c.capability_prompt().is_none(),
        "two seconds are a thought"
    );
    assert_eq!(asks(&w).as_deref(), Some("Agent"));
    assert!(w.c.next_live_tick().is_some());

    // The Ask field would close under a prompt.
    w.c.hold_questions(true);
    typed(&mut w, 9000);
    assert!(w.c.capability_prompt().is_none());
    w.c.hold_questions(false);
    w.frame();
    assert!(
        w.c.capability_prompt().is_none(),
        "not the moment it closes"
    );
    typed(&mut w, 3100);
    assert!(w.c.capability_prompt().is_some());
    assert_eq!(asks(&w), None);

    // Whoever works on has it back in the bar, where it stays: it opens on its own once.
    w.press(LiveCmd::PutAside);
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(asks(&w).as_deref(), Some("Agent"));
    typed(&mut w, 9000);
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(w.c.next_live_tick(), None);
    w.press(review());
    let prompt = w.c.capability_prompt().unwrap().ask.clone().unwrap();
    assert!(!prompt.on_yes && !prompt.ready);
    // Escape says neither yes nor no.
    w.key(KeyInput::new(LogicalKey::Escape));
    w.frame();
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(asks(&w).as_deref(), Some("Agent"));
    w.press(review());
    w.say_yes();
    w.until("the start", |w| w.docked("live_mark"));
    assert_eq!(asks(&w), None);
    // With nothing to ask there is nothing to see.
    w.press(review());
    assert!(w.c.capability_prompt().is_none());
}

/// A line break after a moment of thought is a line break, and Escape leaves Insert mode.
#[test]
fn enter_and_escape_after_a_pause_answer_nothing() {
    for (name, key) in [
        ("live-pause-enter", LogicalKey::Enter),
        ("live-pause-escape", LogicalKey::Escape),
    ] {
        let mut w = Window::open(name);
        let mut agent = w.granted("Agent", LiveScope::Interface);
        assert_eq!(w.c.ws.keymap().preset(), zeile_core::KeymapPreset::Helix);
        w.key(KeyInput::char('i'));
        w.key(KeyInput::char('a'));
        let edits = acting(
            "editor.propose_edit, editor.buffer_id",
            "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
        );
        w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
        w.rest();
        assert!(w.c.capability_prompt().is_some());
        w.key(KeyInput::new(key));
        w.frame();
        if key == LogicalKey::Enter {
            assert!(w.text().starts_with("a\n"), "{:?}", w.text());
        } else {
            assert_eq!(w.c.ws.mode(), zeile_core::Mode::Normal);
        }
        assert!(w.ui().permission.is_some(), "it still waits");
        assert_eq!(w.ui().changes[0].state, LiveChangeState::Waiting);
        assert!(w.c.live.denied_at.is_none());
    }
}

/// It appears over whatever the person is doing. Every key does what it did before.
#[test]
fn a_question_that_opens_on_its_own_takes_no_key() {
    let mut w = Window::open("live-question-keys");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.key(KeyInput::char('i'));
    let keys = [
        KeyInput::char('a'),
        KeyInput::char('['),
        KeyInput::new(LogicalKey::Right),
        KeyInput::new(LogicalKey::Tab),
        KeyInput::new(LogicalKey::Enter),
        KeyInput::new(LogicalKey::Escape),
    ];
    let opens = |w: &mut Window, agent: &mut LiveClient, n: usize| {
        let source = format!("{edits}// {n}\n");
        let base = (n > 0).then_some(n as u64);
        w.module(agent, put("mark", &source, base, LivePlace::Right));
        w.rest();
        assert!(w.c.capability_prompt().is_some(), "{n}");
        assert!(
            !w.c.prompt
                .as_ref()
                .unwrap()
                .ui
                .ask
                .as_ref()
                .unwrap()
                .entered
        );
    };
    for (n, key) in keys.into_iter().enumerate() {
        opens(&mut w, &mut agent, n);
        let before = (w.text(), w.caret());
        let mode = w.c.ws.mode();
        w.key(key);
        // Two in a row are what chose Allow and took it.
        w.rest();
        w.key(KeyInput::new(LogicalKey::Enter));
        let after = (w.text(), w.caret());
        assert!(after != before || w.c.ws.mode() != mode, "{key:?} was lost");
        assert!(w.c.capability_prompt().is_none(), "{key:?}");
        assert!(w.ui().permission.is_some(), "{key:?} was an answer");
        assert!(!w.docked("live_mark"));
    }
    w.key(KeyInput::char('i'));
    opens(&mut w, &mut agent, keys.len());
    let before = w.text();
    w.c.ime_preedit("ni", None);
    assert!(w.c.capability_prompt().is_none());
    w.c.ime_commit("你");
    assert_ne!(w.text(), before);
    assert!(w.text().contains('你'));
}

#[test]
fn a_question_outlives_the_changes_after_it() {
    let mut w = Window::open("live-old-question");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    for _ in 0..=MAX_CHANGES {
        let id = w.c.live.id();
        w.c.live.record(Change {
            id,
            session: "someone".into(),
            client: "Someone".into(),
            module: String::new(),
            note: String::new(),
            generation: 0,
            state: LiveChangeState::Applied,
            yours: false,
            before: Default::default(),
        });
    }
    assert_eq!(w.c.live.changes.len(), MAX_CHANGES);
    w.c.studio.last_input = Some(Instant::now());
    w.frame();
    let asks = w.ui().permission.clone().map(|p| p.client);
    assert_eq!(asks.as_deref(), Some("Agent"));
    w.say_yes();
    w.until("the start", |w| w.docked("live_mark"));
    let change = w.ui().changes.iter().find(|c| c.module == "live_mark");
    assert_eq!(change.unwrap().state, LiveChangeState::Applied);
}

#[test]
fn a_question_that_cannot_open_lets_the_window_sleep() {
    let mut w = Window::open("live-question-idle");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    let sleeps = |w: &mut Window, why: &str| {
        w.c.studio.last_input = Instant::now().checked_sub(Duration::from_secs(9));
        w.frame();
        w.frame();
        let wakes = w.c.next_live_tick();
        assert!(wakes.is_none_or(|at| at > Instant::now()), "{why}");
    };
    w.c.hold_questions(true);
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    sleeps(&mut w, "the Ask field is open");
    w.press(LiveCmd::Pause);
    sleeps(&mut w, "paused");
    w.press(LiveCmd::Resume);
    w.c.hold_questions(false);
    w.c.live.denied_at = Some(Instant::now());
    sleeps(&mut w, "after a no");
    w.c.live.denied_at = None;
    w.rest();
    assert!(w.c.capability_prompt().is_some());
    w.module(&mut agent, put("other", &edits, None, LivePlace::Right));
    sleeps(&mut w, "another question is open");
}

#[test]
fn a_prompt_goes_when_its_change_does() {
    let mut w = Window::open("live-prompt-gone");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    w.rest();
    assert!(w.c.capability_prompt().is_some());
    w.press(LiveCmd::Pause);
    assert!(
        w.c.capability_prompt().is_none(),
        "the way out clears it too"
    );
    w.press(LiveCmd::Resume);
    w.rest();
    let module = w.ui().permission.clone().unwrap().module;
    w.press(LiveCmd::Review { module });
    assert!(w.c.capability_prompt().is_some());
    // Another source under an open prompt cannot be approved through it.
    let asked = w.module(&mut agent, change("mark", &edits.replace('!', "#"), 1));
    w.rest();
    let hash = &w.c.prompt.as_ref().unwrap().request.source_hash;
    let waiting = w.c.plugins.pending_approval("live_mark").unwrap();
    assert_eq!(*hash, waiting.source_hash);
    assert_eq!(asked.generation, 2);
    w.press(LiveCmd::Undo { to: Some(0) });
    assert!(w.c.capability_prompt().is_none());
    assert!(w.c.plugins.plugin("live_mark").is_none());
}

#[test]
fn floating_panels_never_lie_over_a_question() {
    let mut w = Window::open("live-float");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Float", 1), None, LivePlace::Floating),
    );
    assert!(w.docked("live_tally"));
    let mut other = w.client();
    other.send(hello("Other", None)).unwrap();
    w.until("the prompt", |w| w.ui().grant.is_some());
    assert!(!w.docked("live_tally"));
    let id = w.ui().grant.clone().unwrap().id;
    w.press(LiveCmd::Deny { id });
    assert!(w.docked("live_tally"));
    w.c.quit_confirm = Some(zeile_ui_rune::QuitConfirm {
        dirty: 1,
        live: Vec::new(),
    });
    assert!(!w.docked("live_tally"));
}

#[test]
fn an_agent_cannot_turn_a_panel_into_a_page() {
    let mut w = Window::open("live-canvas");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Side", 1), None, LivePlace::Surfaces),
    );
    w.c.show_sidebar("live_tally");
    assert!(w.in_sidebar("live_tally") && w.c.canvas_owner().is_none());
    let page = tally("Page", 1).replace("editor.panel(\"sidebar\"", "editor.panel(\"canvas\"");
    w.module(&mut agent, change("tally", &page, 1));
    assert_eq!(w.title("live_tally").as_deref(), Some("Page"));
    assert!(w.c.canvas_owner().is_none(), "a page takes the keyboard");
    // The person can still open it as one.
    w.c.show_sidebar("live_tally");
    assert_eq!(w.c.canvas_owner(), Some("live_tally"));
}

#[test]
fn storage_of_a_live_module_stays_in_memory() {
    let mut w = Window::open("live-storage");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.storage_set] {
    if let editor.Event::Action(a) = ev { let _ = editor.storage_set("name", "saved") }
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.storage_get] {
    editor.PluginView(title: editor.storage_get("name").unwrap_or("nothing"),
        panel: editor.panel("sidebar", [editor.button("go", "Go", editor.Action(name: "go"))]))
}
"#;
    let before = w.files();
    w.module(&mut agent, put("memo", source, None, LivePlace::Right));
    assert_eq!(w.title("live_memo").as_deref(), Some("nothing"));
    let send = LiveRequest::Send {
        name: "memo".into(),
        action: Action::new("go"),
    };
    w.module(&mut agent, send);
    assert_eq!(w.title("live_memo").as_deref(), Some("nothing"));
    w.click("live_memo", "go");
    w.c.refresh_plugin_now("live_memo");
    assert_eq!(w.title("live_memo").as_deref(), Some("saved"));
    let changed = source.replace("\"Go\"", "\"Save\"");
    w.module(&mut agent, change("memo", &changed, 1));
    assert_eq!(w.title("live_memo").as_deref(), Some("saved"));
    assert_eq!(w.files(), before);
    // Keeping it takes what it saved along.
    w.press(LiveCmd::Keep { module: None });
    w.approve("memo");
    assert!(w.c.plugins.plugin("live_memo").is_none());
    w.c.refresh_plugin_now("memo");
    assert_eq!(w.title("memo").as_deref(), Some("saved"));
}

#[test]
fn keep_installs_a_module_the_usual_way() {
    let mut w = Window::open("live-keep");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Keeper", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Left));
    w.press(LiveCmd::Keep {
        module: Some("live_tally".into()),
    });
    w.approve("tally");
    assert!(w.c.plugins.plugin("live_tally").is_none());
    assert!(w.docked("tally"));
    let file = w.dir.join("config/plugins/tally.mr");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert!(
        config.contains("tally") && !config.contains("live_tally"),
        "{config}"
    );
    // It is the person's now, and outlives its agent.
    w.press(LiveCmd::End { session: None });
    assert!(w.docked("tally"));

    // A name that is taken gets a number.
    std::fs::write(w.dir.join("config/plugins/mine.mr"), &source).unwrap();
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(&mut agent, put("mine", &source, None, LivePlace::Left));
    w.press(LiveCmd::Keep { module: None });
    w.approve("mine_2");
}

#[test]
fn a_kept_panel_keeps_the_title_its_module_gives() {
    let mut w = Window::open("live-keep-title");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Focus", 1);
    let module = put("focus_timer", &source, None, LivePlace::Right);
    w.module(&mut agent, module);
    let title = |w: &Window, name: &str| w.c.dock_panel(name).unwrap().title;
    assert_eq!(title(&w, "live_focus_timer"), "Focus");
    w.press(LiveCmd::Keep { module: None });
    w.approve("focus_timer");
    assert_eq!(title(&w, "focus_timer"), "Focus");

    // A plugin that came another way goes by its name.
    w.c.plugins.load_from_source("other", &source).unwrap();
    w.c.plugins.approve_plugin("other").unwrap();
    let mut config = w.c.config.config().clone();
    config
        .layout
        .panels
        .insert("other".into(), SidebarSide::Left);
    w.c.use_config(&config);
    w.c.refresh_plugin_now("other");
    assert_eq!(title(&w, "other"), "other");
}

/// Counts the ticks of a clock its button starts.
const CLOCK: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "0") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.request_work] {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.request_work(editor.timer("clock", 100, 3000))
            state
        },
        editor.Event::WorkDone(id, tick) => editor.StateEnvelope(json: tick),
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: state.json, panel: editor.panel("sidebar", [
        editor.button("go", "Go", editor.Action(name: "go")),
    ]))
}
"#;

#[test]
fn a_kept_module_goes_on_where_it_was() {
    let mut w = Window::open("live-keep-state");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let keeper = tally("Keeper", 1);
    w.module(&mut agent, put("tally", &keeper, None, LivePlace::Right));
    w.module(&mut agent, put("clock", CLOCK, None, LivePlace::Left));
    w.click("live_tally", "add");
    w.click("live_clock", "go");
    let ticks = |w: &Window, name: &str| w.state(name).parse::<u32>().unwrap();
    w.until("a tick", |w| ticks(w, "live_clock") > 0);

    w.press(LiveCmd::Keep {
        module: Some("live_tally".into()),
    });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    // It runs on while the person reads.
    w.click("live_tally", "add");
    w.approve("tally");
    assert_eq!(w.state("tally"), r#"{"count":2}"#);
    let shown = &w.c.plugins.view("tally").unwrap().panel.nodes;
    assert!(shown.iter().any(|n| n.detail == "2"), "{shown:?}");
    w.click("tally", "add");
    assert_eq!(w.state("tally"), r#"{"count":3}"#);

    w.press(LiveCmd::Keep { module: None });
    w.approve("clock");
    let kept = ticks(&w, "clock");
    assert!(kept > 0 && w.c.plugins.plugin("live_clock").is_none());
    w.until("the next tick", |w| ticks(w, "clock") > kept);
    let on_disk = w.files();
    assert!(!on_disk.values().any(|text| text.contains(r#""count":"#)));
}

#[test]
fn timers_go_on_in_the_next_version_and_come_back_with_an_undo() {
    let mut w = Window::open("live-timers");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(&mut agent, put("clock", CLOCK, None, LivePlace::Right));
    let ticks = |w: &Window| w.state("live_clock").parse::<u32>().unwrap();
    let goes_on = |w: &mut Window, what: &str| {
        let now = ticks(w);
        w.until(what, |w| ticks(w) > now);
    };
    w.click("live_clock", "go");
    goes_on(&mut w, "a tick");

    // The next version of the agent, and one of the person.
    let next = CLOCK.replace("\"Go\"", "\"Start\"");
    w.module(&mut agent, change("clock", &next, 1));
    let first = ticks(&w);
    goes_on(&mut w, "a tick after a put");
    w.line(":live edit clock");
    let tab = w.c.ws.active_buffer_id();
    w.retype(tab, "\"Start\"", "\"Begin\"");
    w.save(tab);
    goes_on(&mut w, "a tick after an edit");

    // One that cannot have started it does not hear from it.
    let source = w.source(&mut agent, "clock");
    let deaf = source.replace(" uses [editor.request_work]", "").replace(
        "            let _ = editor.request_work(editor.timer(\"clock\", 100, 3000))\n",
        "",
    );
    w.module(&mut agent, change("clock", &deaf, 3));
    let now = ticks(&w);
    let quiet = Instant::now();
    w.until("nothing", |_| quiet.elapsed() > Duration::from_millis(300));
    assert_eq!(ticks(&w), now);

    // Undo brings the state back, and what ran then goes on from there.
    w.press(LiveCmd::Undo { to: None });
    goes_on(&mut w, "a tick after an undo");
    w.press(LiveCmd::Undo { to: None });
    w.press(LiveCmd::Undo { to: None });
    assert!(ticks(&w) <= first + 1, "from where it was then");
    goes_on(&mut w, "a tick of the first version");

    // From `init` nothing runs.
    let base = w.status(&mut agent).modules[0].generation;
    let mut again = change("clock", &next, base);
    if let LiveRequest::Put { reset, .. } = &mut again {
        *reset = true;
    }
    w.module(&mut agent, again);
    let quiet = Instant::now();
    w.until("nothing", |_| quiet.elapsed() > Duration::from_millis(300));
    assert_eq!(ticks(&w), 0);
}

#[test]
fn a_closed_live_panel_keeps_running_and_opens_where_it_was() {
    let mut w = Window::open("live-close-panel");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let place = || LivePlace::Right;
    w.module(&mut agent, put("tally", &tally("A", 1), None, place()));
    w.click("live_tally", "add");
    w.c.command(UiCommand::ClosePanel("live_tally".into()));
    w.frame();
    assert!(!w.docked("live_tally"));
    // Nothing is lost: it runs, its state is there, and Undo still knows the change.
    assert_eq!(w.state("live_tally"), r#"{"count":1}"#);
    assert_eq!(w.c.live.changes.len(), 1);

    // The agent learns of it and cannot open it over the person's choice.
    let seen = w.module(&mut agent, put("tally", &tally("B", 1), Some(1), place()));
    let told = format!("{:?}", seen.diagnostics);
    assert!(told.contains("The person closed its panel"), "{told}");
    assert!(!w.docked("live_tally"));

    w.c.panel_line("tally");
    w.frame();
    assert!(w.docked("live_tally"));
    assert_eq!(w.title("live_tally").as_deref(), Some("B"));

    // Kept while it is closed, it stays closed here and docks in the next window.
    w.c.command(UiCommand::ClosePanel("live_tally".into()));
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    assert!(!w.docked("tally") && w.c.panel_closed("tally"));
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert!(config.contains("\"tally\": "), "{config}");
    w.c.command(UiCommand::OpenPanel("tally".into()));
    assert!(w.docked("tally"));
}

#[test]
fn keep_finishes_after_the_agent_took_the_module_away() {
    let mut w = Window::open("live-keep-gone");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = tally("Keeper", 1);
    w.module(&mut agent, put("tally", &source, None, LivePlace::Right));
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let gone = LiveRequest::Remove {
        name: "tally".into(),
    };
    w.call(&mut agent, gone).unwrap();
    // One that takes its name meanwhile has nothing to do with it.
    let other = tally("Other", 1);
    w.module(&mut agent, put("tally", &other, None, LivePlace::Left));
    w.approve("tally");
    assert!(w.docked("tally") && w.docked("live_tally"));
    assert_eq!(w.title("tally").as_deref(), Some("Keeper"));
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert!(config.contains("tally"), "{config}");
}

#[test]
fn keep_asks_for_permissions_and_a_no_leaves_no_file() {
    let mut w = Window::open("live-keep-ask");
    let mut agent = w.granted("Agent", LiveScope::Edit);
    let edits = acting(
        "editor.propose_edit, editor.buffer_id",
        "let _ = editor.propose_edit(editor.buffer_id(), 0, 0, \"!\")",
    );
    w.module(&mut agent, put("mark", &edits, None, LivePlace::Right));
    let before = w.files();
    for kept in [false, true] {
        w.press(LiveCmd::Keep { module: None });
        w.until("the prompt", |w| w.c.capability_prompt().is_some());
        assert_eq!(w.c.capability_prompt().unwrap().plugin, "mark");
        assert!(w.docked("live_mark"), "it runs until the copy may");
        let ask = w.c.capability_prompt().unwrap().ask.clone().unwrap();
        assert_eq!(ask.title, "Keep the mark panel?");
        assert!(ask.detail.contains("next time"), "{}", ask.detail);
        if kept {
            w.say_yes();
        } else {
            w.rest();
            w.key(KeyInput::new(LogicalKey::Escape));
        }
        w.frame();
        assert_eq!(w.c.plugins.plugin("mark").is_some(), kept);
        assert_eq!(w.c.plugins.plugin("live_mark").is_some(), !kept);
        if !kept {
            assert_eq!(w.files(), before);
        }
    }
    let lock = std::fs::read_to_string(w.dir.join("config/capabilities.json")).unwrap();
    assert!(lock.contains("mark") && !lock.contains("live_mark"));
}

#[test]
fn keep_says_what_it_leaves_out_and_offers_to_keep_the_look() {
    let mut w = Window::open("live-keep-both");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Wide", 1), None, LivePlace::Right),
    );
    w.style(&mut agent, json!({"layout.sidebar_width": 560}))
        .unwrap();
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let ask = w.c.capability_prompt().unwrap().ask.clone().unwrap();
    assert!(
        ask.detail.contains("new look (sidebar width)"),
        "{}",
        ask.detail
    );
    w.say_yes();
    w.frame();
    assert!(w.docked("tally"));
    assert_ne!(w.c.config.config().layout.sidebar_width, 560);
    let told = w.c.toasts().last().unwrap().clone();
    assert_eq!(told.detail, "You kept tally, but not the sidebar width.");
    let last = w.c.toasts().len() - 1;
    w.c.toast_action(w.c.button_of_toast(last).id);
    assert_eq!(w.c.config.config().layout.sidebar_width, 560);
    assert!(w.ui().changes.is_empty());
    assert_eq!(w.c.toasts().last().unwrap().title, "Kept the look");
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert!(
        config.contains("560") && config.contains("tally"),
        "{config}"
    );
}

#[test]
fn keep_writes_a_style_and_respects_a_handwritten_config() {
    let mut w = Window::open("live-keep-style");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let look = || LiveCmd::Keep {
        module: Some(String::new()),
    };
    w.style(&mut agent, json!({"font_size": 21, "theme": "zeile-light"}))
        .unwrap();
    // Keeping what was built does not touch the config on the side.
    let before = w.files();
    w.module(
        &mut agent,
        put("side", &tally("Side", 1), None, LivePlace::Right),
    );
    w.c.live_line("keep");
    assert_eq!(w.files(), before);
    let how = w.c.toasts().last().unwrap().detail.clone();
    assert!(how.contains(":live keep look"), "{how}");
    w.approve("side");
    w.c.live_line("keep look");
    assert_eq!(w.c.config.config().font_size, 21);
    assert!(w.ui().changes.is_empty());
    assert!(w.status(&mut agent).style.is_empty());
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.c.theme_id, "zeile-light");
    assert!((w.c.view_prefs().font_size - 21.0).abs() < f32::EPSILON);

    let config = w.dir.join("config/config.mr");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n// my own line\n");
    std::fs::write(&config, &text).unwrap();
    w.c.reload_config();
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Hand", 1), None, LivePlace::Right),
    );
    w.press(LiveCmd::Keep { module: None });
    w.approve("tally");
    assert!(w.dir.join("config/plugins/tally.mr").is_file());
    let told = w.c.toasts().last().unwrap().clone();
    assert!(told.title.contains("tally") && told.detail.contains("layout.panels"));
    assert_eq!(told.action_cmd, "edit_config");
    // One copy runs, and keeping again does not write it again.
    assert!(w.docked("tally") && w.c.plugins.plugin("live_tally").is_none());
    let before = w.files();
    w.press(LiveCmd::Keep { module: None });
    w.frame();
    assert_eq!(w.files(), before);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);

    // The look is theirs to add as well, and what they are told to add is what they see.
    w.style(
        &mut agent,
        json!({"font_size": 24, "ui_font_family": "Inter", "layout.status": "top",
            "layout.sidebar": "right", "layout.sidebar_width": 300}),
    )
    .unwrap();
    w.press(look());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    assert!((w.c.view_prefs().font_size - 24.0).abs() < f32::EPSILON);
    let lines = w.c.toasts().last().unwrap().detail.clone();
    assert_eq!(lines.lines().count(), 3, "{lines}");
    let own = format!(
        "import editor\npub pure fn config() -> editor.EditorConfig {{\n    editor.EditorConfig(\n{lines}\n)\n}}\n"
    );
    std::fs::write(&config, own).unwrap();
    w.press(LiveCmd::End { session: None });
    w.c.config_file_changed();
    assert!((w.c.view_prefs().font_size - 24.0).abs() < f32::EPSILON);
    let layout = w.c.chrome().layout.clone();
    assert_eq!(
        (layout.status, layout.sidebar, layout.sidebar_width),
        (BarPosition::Top, SidebarSide::Right, 300)
    );
}

#[test]
fn keep_runs_one_copy_when_the_config_cannot_be_written() {
    let mut w = Window::open("live-keep-unwritable");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Keeper", 1), None, LivePlace::Right),
    );
    w.press(LiveCmd::Keep { module: None });
    // Nothing can be saved where a directory is.
    std::fs::create_dir_all(w.dir.join("config/config.mr/x")).unwrap();
    w.approve("tally");
    assert!(w.docked("tally") && w.c.plugins.plugin("live_tally").is_none());
    let told = w.c.toasts().last().unwrap().clone();
    assert!(told.detail.contains("config.mr"), "{told:?}");
}

#[test]
fn a_theme_goes_when_its_session_takes_it_back_under_an_open_picker() {
    let mut w = Window::open("live-theme-picker");
    let theme = w.c.theme_id.clone();
    let mut agent = w.granted("Agent", LiveScope::Interface);
    for undo in [false, true] {
        w.style(&mut agent, json!({"theme": "zeile-light"}))
            .unwrap();
        w.c.open_theme_picker();
        w.frame();
        assert!(w.c.overlay.is_some());
        if undo {
            w.call(&mut agent, LiveRequest::Undo { name: None })
                .unwrap();
        } else {
            w.style(&mut agent, json!({ "theme": null })).unwrap();
        }
        w.c.close_overlay();
        w.frame();
        assert_eq!(w.c.theme_id, theme, "undone: {undo}");
    }
}

#[test]
fn undo_never_brings_back_what_the_person_changed_since() {
    let mut w = Window::open("live-style-taken");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let size = |w: &Window| w.c.view_prefs().font_size.round();
    w.style(&mut agent, json!({"font_size": 20})).unwrap();
    w.style(&mut agent, json!({"font_size": 22, "zen_width": 900}))
        .unwrap();
    assert!(w.c.set_setting("font_size", &SettingValue::Int(17)));
    w.frame();
    assert_eq!(w.ui().changes.len(), 1, "one had nothing else in it");
    w.press(LiveCmd::Undo { to: None });
    assert_eq!((size(&w), w.ui().changes.len()), (17.0, 0));

    // The same when nothing overrides it at that moment.
    w.style(&mut agent, json!({"font_size": 20})).unwrap();
    w.style(&mut agent, json!({ "font_size": null })).unwrap();
    assert!(w.c.set_setting("font_size", &SettingValue::Int(15)));
    w.frame();
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(size(&w), 15.0);

    // And while everything is paused.
    w.style(&mut agent, json!({"font_size": 20})).unwrap();
    w.press(LiveCmd::Pause);
    assert!(w.c.set_setting("font_size", &SettingValue::Int(16)));
    w.frame();
    w.press(LiveCmd::Resume);
    assert_eq!(size(&w), 16.0);
}

#[test]
fn look_eval_and_a_hidden_window() {
    let mut w = Window::open("live-look");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Seen", 1), None, LivePlace::Right),
    );
    let LiveAnswer::Text { text } = w
        .call(&mut agent, LiveRequest::Look { name: None })
        .unwrap()
    else {
        panic!("expected text");
    };
    assert!(text.contains("window") && text.contains("note.txt") && text.contains("live_tally"));
    let eval = |expression: &str, module: Option<&str>| LiveRequest::Eval {
        expression: expression.into(),
        module: module.map(str::to_owned),
    };
    for (expression, module, want) in [
        ("1 + 2", None, "3 : Int"),
        ("editor.line_count()", None, "4 : Int"),
        ("read(state).count", Some("tally"), "0 : Int"),
    ] {
        match w.call(&mut agent, eval(expression, module)) {
            Ok(LiveAnswer::Text { text }) => assert_eq!(text, want, "{expression}"),
            other => panic!("{expression}: {other:?}"),
        }
    }
    let writes = eval("editor.propose_edit(editor.buffer_id(), 0, 0, \"x\")", None);
    let (text, answer) = (w.text(), w.call(&mut agent, writes).unwrap());
    assert!(matches!(answer, LiveAnswer::Text { text } if text.contains("not applied")));
    assert_eq!(w.text(), text);
    for expression in [
        "editor.terminal_snapshot_json()",
        "editor.agent_threads_json()",
    ] {
        let e = w.refused(&mut agent, eval(expression, None));
        assert_eq!(e.code, LiveErrorCode::Refused, "{expression}: {e:?}");
    }
    w.press(LiveCmd::Eval("20 + 1".into()));
    w.until("the result", |w| {
        w.ui()
            .eval
            .as_ref()
            .is_some_and(|e| e.result == Some(Ok("21 : Int".into())))
    });

    // A window that does not paint still answers, without rectangles.
    w.paints = false;
    let begun = Instant::now();
    let module = w.module(&mut agent, change("tally", &tally("Unseen", 1), 1));
    assert!(module.layout.is_empty() && begun.elapsed() < Duration::from_secs(5));
}

#[test]
fn saving_a_plugin_compiles_off_the_ui_thread() {
    let mut w = Window::open("live-reload");
    w.c.live.work.reload_in_place = false;
    let file = w.dir.join("config/plugins/mine.mr");
    std::fs::write(&file, tally("Before", 1)).unwrap();
    w.c.plugins.load_from_file("mine", &file).unwrap();
    w.c.plugins.approve_plugin("mine").unwrap();
    w.c.show_sidebar("mine");
    std::fs::write(&file, tally("After", 1)).unwrap();
    w.c.reload_plugins();
    assert_eq!(
        w.title("mine").as_deref(),
        Some("Before"),
        "not here and now"
    );
    w.until("the reload", |w| {
        w.title("mine").as_deref() == Some("After")
    });
    assert!(
        w.c.ws
            .status()
            .unwrap()
            .text
            .contains("plugins reloaded (1 changed)")
    );
    assert_eq!(w.c.sidebar()[0].title, "After");
}

#[test]
fn only_a_window_offers_live_sessions() {
    let c = Controller::new(ControllerOptions::isolated(crate::test_dir("live-off")));
    assert!(c.live().is_none() && c.live_socket().is_none());
    let mut w = Window::open("live-scratch");
    w.c.open_scratch("other", "text", LanguageId::Plain);
    let socket = w.c.live_socket().unwrap().to_owned();
    w.c.shutdown_now();
    assert!(LiveClient::connect(&socket).is_err());
}

/// A formatter for text files.
fn formatter(title: &str) -> String {
    tally(title, 1).replacen(
        "pub pure fn init",
        r#"pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["add": "Add"], language: Some(editor.Language(name: "Text", extensions: ["txt"], formatter: "add")))
}

pub pure fn init"#,
        1,
    )
}

#[test]
fn a_live_module_never_takes_a_file_type_from_an_installed_plugin() {
    let mut w = Window::open("live-language");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let owner = |w: &Window| {
        let buffer = w.c.source.unwrap();
        w.c.language_provider(buffer)
            .map(|(name, _)| name.to_owned())
    };
    w.module(
        &mut agent,
        put("zz", &formatter("Mine"), None, LivePlace::Right),
    );
    assert_eq!(owner(&w).as_deref(), Some("live_zz"), "nobody else does it");
    w.press(LiveCmd::Keep {
        module: Some("live_zz".into()),
    });
    w.approve("zz");
    w.module(
        &mut agent,
        put("aa", &formatter("Other"), None, LivePlace::Right),
    );
    assert_eq!(owner(&w).as_deref(), Some("zz"));
}

#[test]
fn keep_leaves_a_newer_change_alone() {
    let mut w = Window::open("live-keep-newer");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("One", 1), None, LivePlace::Right),
    );
    w.click("live_tally", "add");
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    w.module(&mut agent, change("tally", &tally("Two", 1), 1));
    w.approve("tally");
    assert_eq!(w.title("tally").as_deref(), Some("One"), "what they kept");
    assert_eq!(w.state("tally"), r#"{"count":0}"#, "not half of the other");
    assert_eq!(w.title("live_tally").as_deref(), Some("Two"));
    assert_eq!(w.ui().changes.len(), 2, "and it can still be undone");
    assert!(
        w.c.toasts().iter().any(|t| t.detail.contains("newer")),
        "{:?}",
        w.c.toasts()
    );

    // The same goes for a change that waits for the person.
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let commits = acting("editor.git_commit", "let _ = editor.git_commit(\"x\")");
    let asked = w.module(&mut agent, change("tally", &commits, 2));
    assert!(matches!(asked.health, LiveHealth::NeedsApproval { .. }));
    w.approve("tally_2");
    assert!(w.c.plugins.pending_approval("live_tally").is_some());
}

#[test]
fn undo_stops_where_the_history_does() {
    let mut w = Window::open("live-history");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("v1", 1), None, LivePlace::Right),
    );
    for n in 1..23 {
        let next = tally(&format!("v{}", n + 1), 1);
        w.module(&mut agent, change("tally", &next, n));
    }
    // The running version and the 20 before it.
    assert_eq!(w.ui().changes.len(), 21);
    w.press(LiveCmd::Undo { to: Some(0) });
    assert_eq!(w.title("live_tally").as_deref(), Some("v3"));
    assert!(w.docked("live_tally"), "nobody asked to take it away");
    let said = w.c.ws.status().unwrap().text.clone();
    assert!(said.contains("no earlier version left"), "{said}");
    let e = w.refused(&mut agent, LiveRequest::Undo { name: None });
    assert_eq!(e.code, LiveErrorCode::NotFound);
    assert_eq!(w.ui().changes.len(), 1, "it can still be kept or ended");
    assert!(w.docked("live_tally"));
}

#[test]
fn a_flood_of_requests_leaves_the_others_their_turn() {
    let mut w = Window::open("live-flood");
    w.c.live.work.reload_in_place = false;
    let file = w.dir.join("config/plugins/mine.mr");
    std::fs::write(&file, tally("Before", 1)).unwrap();
    w.c.plugins.load_from_file("mine", &file).unwrap();
    w.c.plugins.approve_plugin("mine").unwrap();
    w.c.show_sidebar("mine");

    let eval = || LiveRequest::Eval {
        expression: "1 + 2".into(),
        module: None,
    };
    let busy = w.c.hold_worker(true);
    let mut agents = Vec::new();
    for n in 0..MAX_CLIENT_JOBS / MAX_SESSION_JOBS {
        let mut agent = w.granted(&format!("Agent {n}"), LiveScope::Interface);
        for i in 0..MAX_SESSION_JOBS {
            // New modules count as much as questions do.
            let request = if i % 2 == 0 {
                eval()
            } else {
                put(
                    &format!("m{n}_{i}"),
                    &tally("x", 1),
                    None,
                    LivePlace::Surfaces,
                )
            };
            agent.send(request).unwrap();
        }
        let e = w.refused(&mut agent, eval());
        assert_eq!(e.code, LiveErrorCode::Limit);
        agents.push(agent);
    }
    let mut last = w.granted("Last", LiveScope::Interface);
    assert_eq!(w.refused(&mut last, eval()).code, LiveErrorCode::Limit);
    assert_eq!(w.c.live.work.awaited(), MAX_CLIENT_JOBS);

    // What the person does goes first, even when the clients never finish.
    let stuck = w.c.hold_worker(false);
    std::fs::write(&file, tally("After", 1)).unwrap();
    w.c.reload_plugins();
    // Everybody who hangs up makes room at once.
    let id = agents[1].send(LiveRequest::Status).unwrap();
    w.wait(&mut agents[1], id).unwrap();
    agents.truncate(1);
    w.until("the goodbyes", |w| w.ui().clients.len() == 2);
    assert_eq!(w.c.live.work.awaited(), MAX_SESSION_JOBS + 1);
    drop(busy);
    w.until("the reload", |w| {
        w.title("mine").as_deref() == Some("After")
    });
    drop(stuck);
    w.until("the clients", |w| w.c.live.work.awaited() == 0);
    w.call(&mut last, eval()).unwrap();

    let long = LiveRequest::Eval {
        expression: "1 + ".repeat(10_000) + "1",
        module: None,
    };
    assert_eq!(w.refused(&mut last, long).code, LiveErrorCode::Invalid);
}

#[test]
fn a_rollback_is_shown_while_another_change_waits() {
    let mut w = Window::open("live-rollback-waiting");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("lines", &item("status", "good"), None, LivePlace::Surfaces),
    );
    let fragile = item("status", "fragile").replace(
        "    editor.PluginView(title: \"Item\"",
        "    let _ = [1, 2, 3, 4, 5][editor.line_count()]\n    editor.PluginView(title: \"Item\"",
    );
    w.module(&mut agent, change("lines", &fragile, 1));
    // The person types on, so the question waits.
    w.c.studio.last_input = Instant::now().checked_add(Duration::from_secs(60));
    let commits = acting("editor.git_commit", "let _ = editor.git_commit(\"x\")");
    let asked = w.module(&mut agent, change("lines", &commits, 2));
    assert!(matches!(asked.health, LiveHealth::NeedsApproval { .. }));
    w.key(KeyInput::char('i'));
    w.key(KeyInput::new(LogicalKey::Enter));
    w.key(KeyInput::new(LogicalKey::Enter));
    w.until("the rollback", |w| {
        w.c.toasts().iter().any(|t| t.title.contains("lines"))
    });
    w.frame();
    let states: Vec<_> = w.ui().changes.iter().map(|c| c.state.clone()).collect();
    assert!(
        matches!(
            states.as_slice(),
            [
                LiveChangeState::Applied,
                LiveChangeState::RolledBack(_),
                LiveChangeState::Waiting
            ]
        ),
        "{states:?}"
    );
}

#[test]
fn undo_puts_the_session_back_under_the_other() {
    let mut w = Window::open("live-style-order");
    let mut one = w.granted("One", LiveScope::Interface);
    let mut two = w.granted("Two", LiveScope::Interface);
    w.style(&mut one, json!({"theme": "zeile-light"})).unwrap();
    w.style(&mut two, json!({"theme": "catppuccin-mocha"}))
        .unwrap();
    // The session that changed something last has its whole style on top.
    w.style(&mut one, json!({"font_size": 22})).unwrap();
    assert_eq!(w.c.theme_id, "zeile-light");
    w.call(&mut one, LiveRequest::Undo { name: None }).unwrap();
    assert_eq!(w.c.theme_id, "catppuccin-mocha");
}

#[test]
fn a_yes_starts_the_kept_copy_off_the_ui_thread() {
    let mut w = Window::open("live-keep-worker");
    w.c.live.work.reload_in_place = false;
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(
        &mut agent,
        put("tally", &tally("Keeper", 1), None, LivePlace::Right),
    );
    w.press(LiveCmd::Keep { module: None });
    w.until("the prompt", |w| w.c.capability_prompt().is_some());
    let busy = w.c.hold_worker(true);
    w.say_yes();
    w.frame();
    assert!(w.c.capability_prompt().is_none(), "asked once");
    assert!(!w.c.plugins.plugin("tally").unwrap().is_runnable());
    assert!(w.docked("live_tally"), "it runs until its copy does");
    drop(busy);
    w.until("the copy", |w| w.docked("tally"));
    assert!(w.c.plugins.plugin("live_tally").is_none());
    let config = std::fs::read_to_string(w.dir.join("config/config.mr")).unwrap();
    assert!(config.contains("tally"), "{config}");
}

/// Saves on every press and shows what it saved.
const MEMO: &str = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.storage_set] {
    if let editor.Event::Action(a) = ev { let _ = editor.storage_set("name", a.name) }
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.storage_get] {
    editor.PluginView(title: editor.storage_get("name").unwrap_or("nothing"),
        panel: editor.panel("sidebar", [editor.button("go", "Go", editor.Action(name: "go"))]))
}
"#;

#[test]
fn what_is_saved_while_an_update_waits_is_in_its_first_view() {
    let mut w = Window::open("live-storage-late");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.module(&mut agent, put("memo", MEMO, None, LivePlace::Right));
    let busy = w.c.hold_worker(true);
    let next = MEMO.replace("\"Go\"", "\"Save\"");
    let id = agent.send(change("memo", &next, 1)).unwrap();
    w.until("the change", |w| w.c.live.work.awaited() > 0);
    w.click("live_memo", "go");
    drop(busy);
    w.wait(&mut agent, id).unwrap();
    assert_eq!(w.title("live_memo").as_deref(), Some("go"));
}

#[test]
fn what_one_module_saves_runs_no_other() {
    let mut w = Window::open("live-storage-quiet");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let live = MEMO.replace(
        "pub pure fn init",
        "pub pure fn extensions() -> editor.Extensions { editor.Extensions(live: true) }\npub pure fn init",
    );
    for name in ["memo", "other"] {
        w.module(&mut agent, put(name, &live, None, LivePlace::Right));
    }
    let runs = |w: &Window| w.c.plugins.plugin("live_other").unwrap().run_count;
    let clock = |w: &Window| w.c.started.elapsed().as_secs();
    loop {
        // Once a second everybody looks whether another window wrote their file.
        let (begun, before) = (clock(&w), runs(&w));
        w.click("live_memo", "go");
        for _ in 0..3 {
            w.frame();
        }
        if clock(&w) == begun {
            assert_eq!(runs(&w), before);
            break;
        }
    }
    assert_eq!(w.title("live_memo").as_deref(), Some("go"));
}

#[test]
fn a_paused_window_sleeps_whatever_timers_wait() {
    let mut w = Window::open("live-timer-pause");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let clock = acting(
        "editor.request_work",
        "let _ = editor.request_work(editor.timer(\"clock\", 1000, 60))",
    );
    w.module(&mut agent, put("clock", &clock, None, LivePlace::Right));
    w.click("live_clock", "go");
    assert!(w.c.next_timer_deadline().is_some());
    w.press(LiveCmd::Pause);
    assert_eq!(w.c.next_plugin_tick(), None);
    w.press(LiveCmd::Resume);
    assert!(w.c.next_timer_deadline().is_some());
}

#[test]
fn a_second_round_reads_what_the_first_one_did() {
    let mut w = Window::open("live-again-reads");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let plain = tally("Plain", 1);
    let reads = plain.replace(
        "pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {",
        "pub fn view(state: editor.StateEnvelope) -> editor.PluginView {\n    \
         let _ = [1][if editor.plugins_registry_json() == \"[]\" { 9 } else { 0 }]\n",
    );
    // The person allows it once, and the version after that does without.
    w.module(&mut agent, put("tally", &reads, None, LivePlace::Right));
    if w.c.plugins.pending_approval("live_tally").is_some() {
        w.until("the prompt", |w| w.c.capability_prompt().is_some());
        w.say_yes();
        w.until("the start", |w| w.docked("live_tally"));
    }
    w.module(&mut agent, change("tally", &plain, 1));
    let busy = w.c.hold_worker(true);
    let id = agent.send(change("tally", &reads, 2)).unwrap();
    w.until("the change", |w| w.c.live.work.awaited() > 0);
    // A press meanwhile means one more round.
    w.click("live_tally", "add");
    drop(busy);
    w.wait(&mut agent, id).unwrap();
    assert_eq!(w.state("live_tally"), r#"{"count":1}"#);
}

#[test]
fn a_picture_carries_the_module_and_nothing_of_the_person() {
    let mut w = Window::open("live-picture");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let ask = |name: &str| LiveRequest::Picture { name: name.into() };
    w.module(
        &mut agent,
        put("tally", &tally("Seen", 1), None, LivePlace::Right),
    );
    let module = w.module(&mut agent, ask("tally"));
    let picture = module.picture.expect("the module draws a panel");
    assert_eq!((picture.size, picture.on_screen), ([300.0, 500.0], true));
    assert_eq!(
        (picture.title.as_str(), picture.author.as_str()),
        ("Seen", "Agent")
    );
    let panel = picture.panel.as_ref().expect("a panel");
    assert!(panel.nodes.iter().any(|n| n.id == "total"), "{panel:?}");
    let look: PictureLook = serde_json::from_value(picture.look.clone()).unwrap();
    assert_eq!((look.palette, look.prefs), (w.c.theme(), w.c.view_prefs()));
    assert_eq!((look.styles, look.window), (vec![], Some([1280.0, 800.0])));
    let sent = serde_json::to_string(&picture).unwrap();
    for private in ["note.txt", w.text().trim()] {
        assert!(!sent.contains(private), "{private}");
    }

    // It looks as in the window, also after a change of the look.
    let restyle = LiveRequest::Style {
        settings: BTreeMap::new(),
        sheet: zeile_protocol::StyleSheet {
            tokens: [("accent".to_owned(), "#ff8800".to_owned())].into(),
            ..Default::default()
        },
    };
    w.call(&mut agent, restyle).unwrap();
    let picture = w.module(&mut agent, ask("tally")).picture.unwrap();
    let look: PictureLook = serde_json::from_value(picture.look).unwrap();
    assert_eq!(look.styles.len(), 1);
    assert_eq!(look.styles[0].tokens["accent"], "#ff8800");

    // Out of sight, it has the size from the settings.
    w.paints = false;
    let picture = w.module(&mut agent, ask("tally")).picture.unwrap();
    let width = w.c.config.config().layout.clamped_sidebar_width();
    assert_eq!((picture.size[0], picture.on_screen), (width, false));
    w.paints = true;

    // A look in words stays small.
    let look = LiveRequest::Look {
        name: Some("tally".into()),
    };
    assert_eq!(w.module(&mut agent, look).picture, None);

    let bar = LivePlace::Replace("status_line".into());
    w.module(&mut agent, put("bar", &item("status", "Lines"), None, bar));
    let picture = w.module(&mut agent, ask("bar")).picture.unwrap();
    assert_eq!((picture.panel, picture.surfaces.len()), (None, 1));
}
