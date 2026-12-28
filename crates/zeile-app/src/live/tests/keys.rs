//! An agent binds keys: at once where they did nothing, and after a yes where they did.

use zeile_core::{KeyAction, KeyTrie, Mode};

use super::*;

const INTERFACE: LiveScope = LiveScope::Interface;

fn bind(keys: &[(&str, Option<&str>)]) -> LiveRequest {
    LiveRequest::Bind {
        keys: keys
            .iter()
            .map(|(k, c)| ((*k).to_owned(), c.map(str::to_owned)))
            .collect(),
    }
}

/// A module that binds `keys` to its own `commands`, or to others.
fn binder(keys: &str) -> String {
    let keys = if keys.is_empty() {
        "[:]".to_owned()
    } else {
        format!("[{keys}]")
    };
    format!(
        r#"import editor
pub pure fn extensions() -> editor.Extensions {{
    editor.Extensions(commands: ["mark": "Mark it"], keys: {keys})
}}
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope(json: "0") }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{
    match ev {{
        editor.Event::Action(a) => if a.name == "mark" {{ editor.StateEnvelope(json: "marked") }} else {{ state }},
        _ => state,
    }}
}}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{
    editor.PluginView(title: "Binder", panel: editor.panel("sidebar", [editor.leaf(editor.UiNode(id: "b", kind: editor.NodeKind::Badge, text: "Binder"))]))
}}
"#
    )
}

impl Window {
    fn bound(&self, keys: &str) -> Option<String> {
        let (mode, keys) = keys
            .strip_prefix("insert:")
            .map_or((Mode::Normal, keys), |keys| (Mode::Insert, keys));
        let keys = KeyInput::parse_sequence(keys).unwrap();
        match self.c.ws.keymap().lookup(mode, &keys)? {
            KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.name()),
            _ => None,
        }
    }

    fn binds(&mut self, agent: &mut LiveClient, keys: &[(&str, Option<&str>)]) -> LiveStatus {
        match self.call(agent, bind(keys)).unwrap() {
            LiveAnswer::Status(status) => status,
            other => panic!("{other:?}"),
        }
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.dir.join("config/config.mr")).unwrap_or_default()
    }
}

#[test]
fn a_key_that_did_nothing_works_at_once_and_goes_with_one_undo() {
    let mut w = Window::open("keys-free");
    let mut agent = w.granted("Agent", INTERFACE);
    let before = w.c.ws.keymap().bindings_summary();
    let status = w.binds(
        &mut agent,
        &[
            ("C-y", Some("toggle_zen_mode")),
            ("insert:C-j", Some("move_down")),
        ],
    );
    assert_eq!(status.keys.len(), 2);
    assert!(status.keys_waiting.is_empty());
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    assert_eq!(w.bound("insert:C-j").as_deref(), Some("move_down"));
    assert_eq!(w.ui().changes.len(), 1, "one request, one entry");
    w.key(KeyInput::ctrl('y'));
    assert!(w.c.zen_mode);

    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.c.ws.keymap().bindings_summary(), before);
    assert!(w.ui().changes.is_empty());
    assert!(w.status(&mut agent).keys.is_empty());
}

#[test]
fn null_gives_a_key_back() {
    let mut w = Window::open("keys-null");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    let status = w.binds(&mut agent, &[("C-y", None)]);
    assert!(status.keys.is_empty());
    assert_eq!(w.bound("C-y"), None);
    // Undo steps back through both.
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.bound("C-y"), None);
}

#[test]
fn one_bad_key_keeps_the_others_out() {
    let mut w = Window::open("keys-bad");
    let mut agent = w.granted("Agent", INTERFACE);
    let before = w.c.ws.keymap().bindings_summary();
    for (key, command, why) in [
        ("C-g", "no_such_command", "no_such_command"),
        ("wat-x", "move_down", "wat-x"),
        ("u", "move_down", "always works"),
        ("u x", "move_down", "always works"),
        ("esc", "move_down", "Escape"),
        ("insert:x", "move_down", "types text"),
        ("C-y", "ghost:mark", "ghost"),
    ] {
        let keys = [("C-t", Some("toggle_zen_mode")), (key, Some(command))];
        let e = w.refused(&mut agent, bind(&keys));
        assert_eq!(e.code, LiveErrorCode::Invalid, "{key}");
        assert!(e.message.contains(why), "{key}: {}", e.message);
        assert!(e.message.ends_with("No key was changed."), "{}", e.message);
        assert_eq!(w.c.ws.keymap().bindings_summary(), before, "{key}");
        assert!(w.ui().changes.is_empty());
    }
}

#[test]
fn a_key_that_did_something_waits_for_one_yes() {
    let mut w = Window::open("keys-ask");
    let mut agent = w.granted("Agent", INTERFACE);
    let was = w.bound("d").unwrap();
    let keys = [
        ("d", Some("toggle_zen_mode")),
        ("C-y", Some("toggle_zen_mode")),
    ];
    let status = w.binds(&mut agent, &keys);
    assert!(status.keys.is_empty(), "all of it or nothing");
    assert_eq!(status.keys_waiting.len(), 2);
    assert_eq!(w.bound("d").as_deref(), Some(&*was));

    w.until("the question", |w| {
        w.ui().permission.is_some() || w.c.capability_prompt().is_some()
    });
    w.enter();
    let prompt = w.c.capability_prompt().unwrap();
    let ask = prompt.ask.clone().unwrap();
    assert_eq!(ask.title, "Agent wants to change what a key does");
    assert_eq!(
        prompt.lines,
        [format!("`d` runs `toggle_zen_mode` instead of `{was}`")]
    );
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("d").as_deref(), Some("toggle_zen_mode"));
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));

    // The answer holds: the same key again is no second question.
    let status = w.binds(&mut agent, &[("d", None)]);
    assert!(status.keys_waiting.is_empty());
    assert_eq!(w.bound("d").as_deref(), Some(&*was));
    let status = w.binds(&mut agent, &[("d", Some("toggle_zen_mode"))]);
    assert!(status.keys_waiting.is_empty(), "{status:?}");
    // Another meaning is one.
    let status = w.binds(&mut agent, &[("d", Some("move_down"))]);
    assert_eq!(status.keys_waiting.len(), 1);
}

#[test]
fn a_no_leaves_every_key_as_it_was() {
    let mut w = Window::open("keys-no");
    let mut agent = w.granted("Agent", INTERFACE);
    let before = w.c.ws.keymap().bindings_summary();
    w.binds(
        &mut agent,
        &[("d", Some("move_down")), ("C-y", Some("move_down"))],
    );
    w.say_no();
    w.frame();
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(w.c.ws.keymap().bindings_summary(), before);
    let status = w.status(&mut agent);
    assert!(status.keys.is_empty() && status.keys_waiting.is_empty());
    assert!(w.ui().changes.is_empty());
}

#[test]
fn an_undo_while_the_question_waits_takes_the_question_away() {
    let mut w = Window::open("keys-undo-waiting");
    let mut agent = w.granted("Agent", INTERFACE);
    let was = w.bound("d");
    w.binds(&mut agent, &[("d", Some("move_down"))]);
    w.rest();
    w.press(LiveCmd::Undo { to: None });
    assert!(w.c.capability_prompt().is_none());
    assert!(w.status(&mut agent).keys_waiting.is_empty());
    assert_eq!(w.bound("d"), was);
}

#[test]
fn the_last_session_wins_and_its_end_uncovers_the_one_before() {
    let mut w = Window::open("keys-sessions");
    let mut one = w.granted("One", INTERFACE);
    let mut two = w.granted("Two", INTERFACE);
    w.binds(&mut one, &[("C-y", Some("toggle_zen_mode"))]);
    let status = w.binds(&mut two, &[("C-y", Some("move_down"))]);
    assert_eq!(status.keys_waiting.len(), 1, "it takes a key of One");
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
    let owner = |w: &Window| {
        let all = w.c.ws.keymap().bindings_summary();
        let row = all.into_iter().find(|b| b.chord == "C-y");
        row.and_then(|b| b.owner)
    };
    assert_eq!(owner(&w).as_deref(), Some("Two"));

    let clients = &w.ui().clients;
    let two = clients.iter().find(|c| c.name == "Two").unwrap();
    let id = two.session.clone();
    w.press(LiveCmd::End { session: Some(id) });
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.bound("C-y"), None);
}

#[test]
fn keep_writes_the_keys_into_the_config() {
    let mut w = Window::open("keys-keep");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
    let config = w.config();
    assert!(config.contains(r#""C-y": "toggle_zen_mode""#), "{config}");
    assert!(
        w.status(&mut agent).keys.is_empty(),
        "it is the person's now"
    );
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    w.press(LiveCmd::End { session: None });
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
}

#[test]
fn keep_leaves_a_handwritten_config_alone_and_says_what_to_add() {
    let mut w = Window::open("keys-handwritten");
    let mine = "import editor\n\n// mine\npub pure fn config() -> editor.EditorConfig {\n    \
                editor.EditorConfig(theme: \"tokyo-night\")\n}\n";
    std::fs::write(w.dir.join("config/config.mr"), mine).unwrap();
    w.c.reload_config();
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
    assert_eq!(w.config(), mine);
    let toasts = w.c.toasts();
    let told = toasts.iter().find(|t| t.title.contains("keybindings"));
    let told = told.expect("it says what to add");
    assert!(
        told.detail.contains(r#""C-y": "toggle_zen_mode","#),
        "{told:?}"
    );
    assert_eq!(
        w.bound("C-y").as_deref(),
        Some("toggle_zen_mode"),
        "still live"
    );
}

#[test]
fn a_session_can_bind_the_command_of_its_module() {
    let mut w = Window::open("keys-module");
    let mut agent = w.granted("Agent", INTERFACE);
    w.module(
        &mut agent,
        put("binder", &binder(""), None, LivePlace::Right),
    );
    w.binds(&mut agent, &[("C-y", Some("binder:mark"))]);
    assert_eq!(
        w.bound("C-y").as_deref(),
        Some("plugin_command:live_binder:mark")
    );
    w.key(KeyInput::ctrl('y'));
    assert_eq!(w.state("live_binder"), "marked");
    // The key belongs to the module, so that is kept first.
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
    assert!(!w.config().contains("C-y"), "{}", w.config());
    w.press(LiveCmd::Keep {
        module: Some("live_binder".into()),
    });
    w.approve("binder");
    assert_eq!(
        w.bound("C-y").as_deref(),
        Some("plugin_command:binder:mark")
    );
}

#[test]
fn a_module_asks_only_for_keys_that_did_something() {
    let mut w = Window::open("keys-declared");
    let mut agent = w.granted("Agent", INTERFACE);
    let free = binder(r#""C-y": "mark""#);
    let module = w.module(&mut agent, put("binder", &free, None, LivePlace::Right));
    assert_eq!(
        module.health,
        LiveHealth::Running,
        "a free key is no question"
    );
    w.key(KeyInput::ctrl('y'));
    assert_eq!(w.state("live_binder"), "marked");
    // Its own key does not count as taken when it changes.
    let base = module.generation;
    let more = binder(r#""C-y": "mark", "C-t": "mark""#);
    let module = w.module(&mut agent, change("binder", &more, base));
    assert_eq!(module.health, LiveHealth::Running);

    let taking = binder(r#""C-y": "mark", "d": "mark""#);
    let was = w.bound("d");
    let module = w.module(&mut agent, change("binder", &taking, module.generation));
    let LiveHealth::NeedsApproval { permissions, .. } = &module.health else {
        panic!("{module:?}");
    };
    let asked = permissions.join(" ");
    assert!(asked.contains('d') && !asked.contains("C-y"), "{asked}");
    assert_eq!(w.bound("d"), was);
    w.say_yes();
    w.until("the new version", |w| w.bound("d") != was);
    assert_eq!(
        w.bound("d").as_deref(),
        Some("plugin_command:live_binder:mark")
    );
}

#[test]
fn a_pause_takes_live_keys_away_and_brings_them_back() {
    let mut w = Window::open("keys-pause");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    w.c.command(UiCommand::PauseOverrides);
    w.frame();
    assert!(w.c.suspended() && w.ui().paused);
    assert_eq!(w.bound("C-y"), None);
    let e = w.refused(&mut agent, bind(&[("C-t", Some("move_down"))]));
    assert_eq!(e.code, LiveErrorCode::Paused);
    w.c.command(UiCommand::PauseOverrides);
    w.frame();
    assert!(!w.c.suspended() && !w.ui().paused);
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));

    // Paused by hand before, live sessions stay paused when plugins come back.
    w.press(LiveCmd::Pause);
    w.c.command(UiCommand::PauseOverrides);
    w.c.command(UiCommand::PauseOverrides);
    w.frame();
    assert!(!w.c.suspended() && w.ui().paused);
    assert_eq!(w.bound("C-y"), None);
    w.press(LiveCmd::Resume);
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
}

#[test]
fn a_question_about_keys_follows_what_is_beneath() {
    let mut w = Window::open("keys-moved");
    let mut agent = w.granted("Agent", INTERFACE);
    let mut other = w.granted("Other", INTERFACE);
    w.binds(&mut other, &[("C-y", Some("toggle_zen_mode"))]);
    let status = w.binds(&mut agent, &[("C-y", Some("move_down"))]);
    assert_eq!(status.keys_waiting.len(), 1);
    // The key is free again, so there is nothing left to ask.
    w.binds(&mut other, &[("C-y", None)]);
    let status = w.status(&mut agent);
    assert!(status.keys_waiting.is_empty(), "{status:?}");
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
    w.frame();
    assert!(w.c.capability_prompt().is_none());
}
