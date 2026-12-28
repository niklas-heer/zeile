//! An agent binds keys: at once where they did nothing, and after a yes where they did.

use std::collections::BTreeMap;

use zeile_core::{CommandId, KeyAction, KeyTrie, Mode};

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

#[test]
fn a_module_command_named_like_a_built_in_one_still_asks_for_its_key() {
    let mut w = Window::open("keys-builtin-name");
    let mut agent = w.granted("Agent", INTERFACE);
    let was = w.bound("d").unwrap();
    let source = binder(r#""d": "mark""#).replace("mark", &was);
    let module = w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    assert_eq!(w.bound("d"), Some(was), "{:?}", module.health);
    assert!(matches!(module.health, LiveHealth::NeedsApproval { .. }));
}

#[test]
fn undo_takes_the_yes_back_too() {
    let mut w = Window::open("keys-undo-yes");
    let mut agent = w.granted("Agent", INTERFACE);
    let keys = [("d", Some("move_down"))];
    w.binds(&mut agent, &keys);
    w.say_yes();
    w.frame();
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.binds(&mut agent, &keys).keys_waiting.len(), 1);
}

#[test]
fn a_key_the_config_binds_later_is_the_persons_until_they_say_yes() {
    let mut w = Window::open("keys-config-later");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("move_down"))]);
    std::fs::write(
        w.dir.join("config/config.mr"),
        "import editor\npub pure fn config() -> editor.EditorConfig {\n    \
         editor.EditorConfig(keybindings: [\"C-y\": \"move_up\"])\n}\n",
    )
    .unwrap();
    w.c.reload_config();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("move_up"));
    assert_eq!(w.status(&mut agent).keys_waiting.len(), 1);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
}

#[test]
fn a_question_about_a_module_names_the_key_and_what_it_did() {
    let mut w = Window::open("keys-module-names");
    let mut agent = w.granted("Agent", INTERFACE);
    let was = w.bound("d").unwrap();
    let source = binder(r#""d": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    w.enter();
    let lines = w.c.capability_prompt().unwrap().lines.join("\n");
    assert!(lines.contains("`d`") && lines.contains(&was), "{lines}");
}

#[test]
fn a_clipboard_shortcut_is_not_free() {
    let mut w = Window::open("keys-clipboard");
    let mut agent = w.granted("Agent", INTERFACE);
    let status = w.binds(&mut agent, &[("C-v", Some("close_buffer_force"))]);
    assert_eq!(status.keys_waiting.len(), 1, "{:?}", status.keys);
}

#[test]
fn keep_writes_no_key_that_is_refused() {
    let mut w = Window::open("keys-keep-refused");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("insert:C-y", Some("move_down"))]);
    w.c.switch_keymap_command(zeile_core::KeymapPreset::VsCode);
    assert_eq!(w.bound("insert:C-y").as_deref(), Some("redo"));
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
    assert!(!w.config().contains("C-y"), "{}", w.config());
    w.c.command(UiCommand::PauseOverrides);
    assert_eq!(w.bound("insert:C-y").as_deref(), Some("redo"));
}

#[test]
fn after_keep_the_same_command_wins() {
    let mut w = Window::open("keys-keep-winner");
    let mut one = w.granted("One", INTERFACE);
    let mut two = w.granted("Two", INTERFACE);
    w.binds(&mut one, &[("C-y", Some("move_up"))]);
    w.binds(&mut two, &[("C-y", Some("move_down"))]);
    w.say_yes();
    w.frame();
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
}

#[test]
fn another_agent_takes_over_no_key_and_no_yes() {
    let mut w = Window::open("keys-handover");
    let link = w.c.live_link("t1", INTERFACE).unwrap();
    let mut one = w.client();
    w.call(&mut one, hello("One", Some(link.token))).unwrap();
    let was = w.bound("d");
    w.binds(&mut one, &[("d", Some("move_down"))]);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("d").as_deref(), Some("move_down"));
    w.c.revoke_live_link("t1");
    w.c.hand_over_live("t1", "t2");
    let link = w.c.live_link("t2", INTERFACE).unwrap();
    w.frame();
    assert_eq!(w.bound("d"), was);
    let mut two = w.client();
    w.call(&mut two, hello("Two", Some(link.token))).unwrap();
    let status = w.binds(&mut two, &[("d", Some("move_down"))]);
    assert_eq!(status.keys_waiting.len(), 1, "the yes was for One");
}

#[test]
fn backspace_over_a_marked_region_always_deletes() {
    let mut w = Window::open("keys-backspace");
    let mut agent = w.granted("Agent", INTERFACE);
    w.c.set_keymap_preset(zeile_core::KeymapPreset::Emacs);
    for key in ["select:backspace", "select:backspace x"] {
        let e = w.refused(&mut agent, bind(&[(key, Some("move_down"))]));
        assert!(e.message.contains("always works"), "{key}: {}", e.message);
    }
}

fn keep(w: &mut Window) {
    w.press(LiveCmd::Keep {
        module: Some("keys:".into()),
    });
}

fn write_config(w: &mut Window, keybindings: &str) {
    let keybindings = if keybindings.is_empty() {
        ":"
    } else {
        keybindings
    };
    let text = format!(
        "import editor\npub pure fn config() -> editor.EditorConfig {{\n    \
         editor.EditorConfig(keybindings: [{keybindings}])\n}}\n"
    );
    std::fs::write(w.dir.join("config/config.mr"), text).unwrap();
    w.c.reload_config();
    w.frame();
}

fn lines(w: &Window) -> Vec<String> {
    w.c.capability_prompt()
        .map(|p| p.lines.clone())
        .unwrap_or_default()
}

#[test]
fn a_chord_that_hides_a_clipboard_shortcut_asks_and_says_so() {
    let mut w = Window::open("keys-clipboard-chord");
    let mut agent = w.granted("Agent", INTERFACE);
    let status = w.binds(&mut agent, &[("insert:C-v x", Some("move_down"))]);
    assert_eq!(status.keys_waiting.len(), 1);
    w.enter();
    let line = "`C-v x` in insert mode runs `move_down`, and `C-v` no longer runs `paste`";
    assert_eq!(lines(&w), [line]);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("insert:C-v x").as_deref(), Some("move_down"));
}

#[test]
fn a_question_leaves_no_key_out() {
    let mut w = Window::open("keys-many");
    let mut agent = w.granted("Agent", INTERFACE);
    let all = w.c.ws.keymap().bindings_summary();
    let plain = all
        .iter()
        .filter(|b| b.keys.len() == 1 && !b.command.is_sealed());
    let taken: Vec<&str> = plain
        .map(|b| b.chord.as_str())
        .filter(|key| !key.contains("esc") && *key != ":")
        .take(30)
        .collect();
    assert_eq!(taken.len(), 30);
    let keys: Vec<_> = taken
        .iter()
        .map(|k| (*k, Some("toggle_zen_mode")))
        .collect();
    let status = w.binds(&mut agent, &keys);
    assert_eq!(status.keys_waiting.len(), 30);
    w.enter();
    let lines = lines(&w);
    for key in taken {
        let start = format!("`{key}` runs ");
        assert!(
            lines.iter().any(|l| l.starts_with(&start)),
            "{key}: {lines:?}"
        );
    }
    let ask = w.c.capability_prompt().unwrap().ask.clone().unwrap();
    assert!(ask.detail.contains("all 30"), "{}", ask.detail);
}

#[test]
fn a_question_about_a_module_names_commands_and_popups_too() {
    let mut w = Window::open("keys-module-all");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder("").replace(
        "keys: [:]",
        r#"advice: [editor.Advice(command: "goto_definition", kind: editor.AdviceKind::Instead, action: "mark")]"#,
    );
    let place = LivePlace::Replace("command_palette".into());
    let source = format!(
        "{source}\npub pure fn popup(state: editor.StateEnvelope, data: editor.PopupData) -> \
         editor.UiDocument {{ editor.panel(\"popup\", []) }}\n"
    );
    w.module(&mut agent, put("binder", &source, None, place));
    w.enter();
    let lines = lines(&w).join("\n");
    assert!(lines.contains("instead of `goto_definition`"), "{lines}");
    assert!(lines.contains("Draw the command palette"), "{lines}");
}

#[test]
fn a_key_waits_when_what_it_takes_changes_and_comes_back_when_it_takes_nothing() {
    let mut w = Window::open("keys-hold");
    let mut agent = w.granted("Agent", INTERFACE);
    let keys = [("C-y", Some("move_down")), ("C-t", Some("toggle_zen_mode"))];
    w.binds(&mut agent, &keys);
    let changes = w.ui().changes.len();
    write_config(&mut w, r#""C-y": "move_up""#);
    let status = w.status(&mut agent);
    assert_eq!(w.bound("C-y").as_deref(), Some("move_up"));
    assert_eq!(status.keys_waiting.len(), 1);
    assert_eq!(status.keys.len(), 1, "the other key goes on");
    assert_eq!(w.bound("C-t").as_deref(), Some("toggle_zen_mode"));
    w.enter();
    assert_eq!(lines(&w), ["`C-y` runs `move_down` instead of `move_up`"]);

    write_config(&mut w, "");
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
    assert!(w.c.capability_prompt().is_none());
    assert_eq!(w.ui().changes.len(), changes, "nothing happened");

    // A yes is about one loss. Another one is a question again.
    write_config(&mut w, r#""C-y": "move_up""#);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
    write_config(&mut w, r#""C-y": "line_end""#);
    assert_eq!(w.bound("C-y").as_deref(), Some("line_end"));
    write_config(&mut w, r#""C-y": "move_up""#);
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
}

#[test]
fn a_key_waits_when_another_keymap_home_or_a_plugin_uses_it() {
    let mut w = Window::open("keys-hold-home");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("insert:C-b", Some("move_down"))]);
    assert_eq!(w.bound("insert:C-b").as_deref(), Some("move_down"));
    w.c.set_keymap_preset(zeile_core::KeymapPreset::VsCode);
    assert_eq!(w.bound("insert:C-b").as_deref(), Some("toggle_sidebar"));
    assert_eq!(w.status(&mut agent).keys_waiting.len(), 1);
    w.c.set_keymap_preset(zeile_core::KeymapPreset::Helix);
    assert_eq!(w.bound("insert:C-b").as_deref(), Some("move_down"));

    let source = binder(r#""insert:C-b": "mark""#);
    w.c.plugins.load_from_source("mine", &source).unwrap();
    w.c.plugins.approve_plugin("mine").unwrap();
    w.frame();
    assert_eq!(
        w.bound("insert:C-b").as_deref(),
        Some("plugin_command:mine:mark")
    );
    assert_eq!(w.status(&mut agent).keys_waiting.len(), 1);
}

#[test]
fn a_free_key_of_a_live_module_waits_too() {
    let mut w = Window::open("keys-hold-module");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""C-y": "mark", "C-t": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    let mark = Some("plugin_command:live_binder:mark");
    assert_eq!(w.bound("C-y").as_deref(), mark);
    write_config(&mut w, r#""C-y": "move_up""#);
    assert_eq!(w.bound("C-y").as_deref(), Some("move_up"));
    assert_eq!(w.bound("C-t").as_deref(), mark, "the other key goes on");
    assert!(w.docked("live_binder"), "so does the module");

    w.enter();
    let ask = w.c.capability_prompt().unwrap().ask.clone().unwrap();
    assert_eq!(
        ask.title,
        "Agent wants its binder panel to change what a key does"
    );
    assert!(
        lines(&w)[0].ends_with("instead of `move_up`"),
        "{:?}",
        lines(&w)
    );
    w.say_no();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("move_up"));
    w.enter();
    assert!(w.c.capability_prompt().is_none(), "a no is not asked again");

    // Something else to lose is another question, and a yes puts the key in force.
    write_config(&mut w, r#""C-y": "move_left""#);
    w.c.live.denied_at = None;
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), mark);
    write_config(&mut w, "");
    assert_eq!(w.bound("C-y").as_deref(), mark);
}

#[test]
fn a_yes_counts_only_for_what_the_question_showed() {
    let mut w = Window::open("keys-shown");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""d": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    w.enter();
    let before = lines(&w);
    let yes = |w: &mut Window| {
        w.c.command(UiCommand::CapabilityDecision {
            plugin: "live_binder".into(),
            approve: true,
        });
    };
    // The key does something else by the time of the answer.
    let text = "import editor\npub pure fn config() -> editor.EditorConfig {\n    \
                editor.EditorConfig(keybindings: [\"d\": \"move_up\"])\n}\n";
    std::fs::write(w.dir.join("config/config.mr"), text).unwrap();
    w.c.reload_config();
    yes(&mut w);
    assert_ne!(lines(&w), before, "it shows what the yes would mean now");
    assert_eq!(w.bound("d").as_deref(), Some("move_up"));
    w.say_yes();
    w.until("the module", |w| w.bound("d").as_deref() != Some("move_up"));
}

#[test]
fn a_request_is_measured_before_it_is_read() {
    let mut w = Window::open("keys-limits");
    let mut agent = w.granted("Agent", INTERFACE);
    let long = "x".repeat(200_000);
    let e = w.refused(&mut agent, bind(&[(&long, Some("move_down"))]));
    assert!(e.message.contains("48 bytes"), "{}", e.message);
    assert!(e.message.len() < 400);
    let e = w.refused(&mut agent, bind(&[("C-y", Some(&long))]));
    assert!(e.message.contains("bytes") && e.message.len() < 400);

    // Removals count too, or the list would have no end.
    let many: Vec<String> = (0..200)
        .map(|i| format!("F12 F{} {:03}", i % 9 + 1, i))
        .collect();
    let give_back: Vec<_> = many.iter().map(|k| (k.as_str(), None)).collect();
    let e = w.refused(&mut agent, bind(&give_back));
    assert_eq!(e.code, LiveErrorCode::Limit);

    // Neither does a request that waits grow without end.
    let wants = |from: usize| -> Vec<(&str, Option<&str>)> {
        let keys = many[from..from + 100].iter();
        keys.map(|k| (k.as_str(), Some("toggle_zen_mode")))
            .collect()
    };
    let mut first = wants(0);
    first.push(("d", Some("toggle_zen_mode")));
    assert_eq!(w.binds(&mut agent, &first).keys_waiting.len(), 101);
    let e = w.refused(&mut agent, bind(&wants(100)));
    assert_eq!(e.code, LiveErrorCode::Limit);
    assert_eq!(w.status(&mut agent).keys_waiting.len(), 101);
    // Giving back what it never had leaves nothing behind.
    let status = w.binds(&mut agent, &[("C-y", None), ("d", None)]);
    assert!(status.keys_waiting.is_empty(), "{status:?}");
    assert_eq!(status.keys.len(), 100);
}

#[test]
fn keep_names_the_keys_it_left_out() {
    let mut w = Window::open("keys-keep-left");
    let mut agent = w.granted("Agent", INTERFACE);
    // A plugin lies over the config, so a key it has cannot be kept there.
    let source = binder(r#""C-t": "mark""#);
    w.c.plugins.load_from_source("mine", &source).unwrap();
    w.c.plugins.approve_plugin("mine").unwrap();
    w.frame();
    let keys = [("C-t", Some("move_down")), ("C-y", Some("toggle_zen_mode"))];
    w.binds(&mut agent, &keys);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-t").as_deref(), Some("move_down"));
    keep(&mut w);
    let config = w.config();
    assert!(config.contains(r#""C-y": "toggle_zen_mode""#), "{config}");
    assert!(!config.contains("C-t"), "{config}");
    let toasts = w.c.toasts();
    let told = toasts.iter().find(|t| t.title == "Kept the keys").unwrap();
    assert!(told.detail.contains("`C-t`"), "{}", told.detail);
    assert!(!told.detail.contains("`C-y`"), "{}", told.detail);
    assert_eq!(w.bound("C-t").as_deref(), Some("move_down"), "still live");
    assert_eq!(w.status(&mut agent).keys.len(), 1);
}

#[test]
fn undo_after_keep_leaves_the_kept_keys_alone() {
    let mut w = Window::open("keys-keep-undo");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("C-y", Some("move_up"))]);
    w.binds(&mut agent, &[("C-y", Some("move_down"))]);
    keep(&mut w);
    assert!(w.ui().changes.is_empty());
    assert_eq!(w.bound("C-y").as_deref(), Some("move_down"));
    assert!(w.status(&mut agent).keys.is_empty());
}

#[test]
fn a_kept_module_takes_its_answers_along() {
    let mut w = Window::open("keys-keep-module");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""C-y": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    // The session takes the key of its own module, which needs a yes.
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    w.press(LiveCmd::Keep {
        module: Some("live_binder".into()),
    });
    w.approve("binder");
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("toggle_zen_mode"));
    assert!(w.status(&mut agent).keys_waiting.is_empty());
}

#[test]
fn a_client_that_comes_back_shows_which_keys_it_may_take() {
    let mut w = Window::open("keys-back");
    let mut agent = w.granted("Agent", INTERFACE);
    w.binds(&mut agent, &[("d", Some("move_down"))]);
    w.say_yes();
    w.frame();
    drop(agent);
    w.frame();
    w.until("it to leave", |w| {
        w.c.live.sessions.list.iter().all(|s| !s.is_connected())
    });
    let mut next = w.client();
    next.send(hello("Agent", None)).unwrap();
    w.until("the question", |w| w.ui().grant.is_some());
    let keeps = w.ui().grant.clone().unwrap().keeps;
    let keys = "change what this key does: `d`".to_owned();
    assert_eq!(keeps, [(keys, vec!["1 key".to_owned()])]);
}

#[test]
fn an_agent_learns_which_key_of_its_module_is_off() {
    let mut w = Window::open("keys-module-told");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""C-y": "mark""#);
    let module = w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    assert!(module.diagnostics.is_empty(), "{:?}", module.diagnostics);
    write_config(&mut w, r#""C-y": "move_up""#);
    let base = module.generation;
    let look = LiveRequest::Look {
        name: Some("binder".into()),
    };
    let module = w.module(&mut agent, look);
    assert_eq!(module.generation, base);
    let told = module
        .diagnostics
        .iter()
        .any(|d| d.message.contains("`C-y` runs"));
    assert!(told, "{:?}", module.diagnostics);
}

#[test]
fn a_new_loss_asks_about_the_whole_key_again() {
    let mut w = Window::open("keys-whole");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""C-y": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    write_config(&mut w, r#""C-y a": "move_up""#);
    w.say_no();
    w.frame();
    write_config(&mut w, r#""C-y a": "move_up", "C-y b": "move_down""#);
    w.c.live.denied_at = None;
    w.enter();
    assert_eq!(lines(&w).len(), 2, "{:?}", lines(&w));
    w.say_yes();
    w.frame();
    assert_eq!(
        w.bound("C-y").as_deref(),
        Some("plugin_command:live_binder:mark")
    );
}

#[test]
fn a_client_that_comes_back_shows_every_key_of_its_modules_too() {
    let mut w = Window::open("keys-back-module");
    let mut agent = w.granted("Agent", INTERFACE);
    let source = binder(r#""C-y": "mark""#);
    w.module(&mut agent, put("binder", &source, None, LivePlace::Right));
    write_config(&mut w, r#""C-y": "move_up""#);
    w.say_yes();
    w.frame();
    assert_eq!(
        w.bound("C-y").as_deref(),
        Some("plugin_command:live_binder:mark")
    );
    let keys = ["d", "x", "insert:C-v", "C-v"].map(|key| (key, Some("move_down")));
    w.binds(&mut agent, &keys);
    w.say_yes();
    w.frame();
    drop(agent);
    w.until("it to leave", |w| {
        w.c.live.sessions.list.iter().all(|s| !s.is_connected())
    });
    let mut next = w.client();
    next.send(hello("Agent", None)).unwrap();
    w.until("the question", |w| w.ui().grant.is_some());
    // The window cuts what is in brackets, so no key may be there.
    let keeps = w.ui().grant.clone().unwrap().keeps;
    let all = "change what these keys do: `C-v`, `C-y`, `d`, `x`, `C-v` in insert mode";
    assert_eq!(keeps, [(all.to_owned(), vec!["5 keys".to_owned()])]);
}

#[test]
fn enter_over_a_marked_region_asks_even_for_the_same_command() {
    let mut w = Window::open("keys-region-enter");
    let mut agent = w.granted("Agent", INTERFACE);
    w.c.set_keymap_preset(zeile_core::KeymapPreset::Emacs);
    let path = w.dir.join("demo.txt");
    w.c.open_text(&path, "abc", LanguageId::Plain);
    let status = w.binds(&mut agent, &[("select:enter", Some("insert_newline"))]);
    assert_eq!(status.keys_waiting.len(), 1);
    w.enter();
    assert!(
        lines(&w)[0].contains("replace_region_with_newline"),
        "{:?}",
        lines(&w)
    );
    w.say_no();
    for key in ["C-e", "C-space", "C-b", "ret"] {
        w.key(KeyInput::parse(key).unwrap());
    }
    assert_eq!(w.c.ws.active_text().unwrap().to_string(), "ab\n");
}

#[test]
fn a_key_without_its_module_gives_way_and_is_not_kept() {
    let mut w = Window::open("keys-target-gone");
    let mut agent = w.granted("Agent", INTERFACE);
    w.module(
        &mut agent,
        put("binder", &binder(""), None, LivePlace::Right),
    );
    let before = w.bound("d");
    let keys = [("C-y", Some("binder:mark")), ("d", Some("binder:mark"))];
    w.binds(&mut agent, &keys);
    w.say_yes();
    w.frame();
    let mark = Some("plugin_command:live_binder:mark");
    assert_eq!(w.bound("d").as_deref(), mark);
    let name = "binder".to_owned();
    w.call(&mut agent, LiveRequest::Remove { name }).unwrap();
    w.frame();
    assert_eq!(w.bound("C-y"), None);
    assert_eq!(w.bound("d"), before, "what was there before works again");
    keep(&mut w);
    assert!(!w.config().contains("binder"), "{}", w.config());
    let status = w.c.ws.status().unwrap().text.clone();
    assert!(
        status.contains("`C-y`") && status.contains("`d`"),
        "{status}"
    );
    // The keys come back with the module.
    w.module(
        &mut agent,
        put("binder", &binder(""), None, LivePlace::Right),
    );
    w.frame();
    assert_eq!(w.bound("d").as_deref(), mark);
}

#[test]
fn keep_leaves_text_alone_that_reads_like_the_module() {
    let mut w = Window::open("keys-keep-literal");
    let mut agent = w.granted("Agent", INTERFACE);
    w.module(
        &mut agent,
        put("binder", &binder(""), None, LivePlace::Right),
    );
    let keys = [
        ("C-y", Some("insert_text:live_binder")),
        ("C-t", Some("open_plugin_buffer:live_binder")),
    ];
    w.binds(&mut agent, &keys);
    w.say_yes();
    w.frame();
    w.press(LiveCmd::Keep {
        module: Some("live_binder".into()),
    });
    w.approve("binder");
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("insert_text:live_binder"));
    assert_eq!(w.bound("C-t").as_deref(), Some("open_plugin_buffer:binder"));
}

#[test]
fn the_line_keeps_what_the_button_keeps() {
    let mut w = Window::open("keys-keep-line");
    let mut agent = w.granted("Agent", INTERFACE);
    w.c.live_line("keep");
    assert!(w.c.toasts().is_empty(), "there is nothing to keep");

    // The look first, as with the button, and the keys are named.
    w.style(&mut agent, json!({"font_size": 21})).unwrap();
    w.binds(&mut agent, &[("C-y", Some("toggle_zen_mode"))]);
    w.c.live_line("keep");
    assert_eq!(w.c.config.config().font_size, 21);
    let said: Vec<_> = w.c.toasts().iter().map(|t| t.title.clone()).collect();
    assert_eq!(said, ["Kept the look", "The keys are not kept"]);
    assert!(!w.config().contains("toggle_zen_mode"));

    // Then only keys are left.
    w.c.live_line("keep");
    let config = w.config();
    assert!(config.contains(r#""C-y": "toggle_zen_mode""#), "{config}");
    assert_eq!(w.c.toasts().last().unwrap().title, "Kept the keys");
    assert!(w.status(&mut agent).keys.is_empty());

    // Nothing is written while it is paused, as the button is off then.
    w.style(&mut agent, json!({"font_size": 23})).unwrap();
    w.press(LiveCmd::Pause);
    w.c.live_line("keep");
    assert_eq!(w.c.config.config().font_size, 21);
}

/// A free key may take nothing away and still run something that does.
#[test]
fn a_free_key_that_runs_a_sealed_command_is_asked_about_by_name() {
    let mut w = Window::open("keys-sealed-target");
    let mut agent = w.granted("Agent", INTERFACE);
    for (command, says) in [
        (
            "close_buffer_force",
            "`C-y` runs `close_buffer_force`, which throws unsaved changes away",
        ),
        ("buffer_close_force", "`close_buffer_force`"),
        ("undo", "`C-y` runs `undo`"),
        ("quit", "`C-y` runs `quit`"),
    ] {
        let keys = [
            ("C-y", Some(command)),
            ("insert:C-j", Some("toggle_zen_mode")),
        ];
        let status = w.binds(&mut agent, &keys);
        assert!(status.keys.is_empty(), "{command}: all of it or nothing");
        assert_eq!(status.keys_waiting.len(), 2, "{command}");
        assert_eq!(w.bound("C-y"), None, "{command}");
        w.enter();
        let lines = w.c.capability_prompt().expect(command).lines.clone();
        assert!(lines.len() == 1 && lines[0].contains(says), "{lines:?}");
        w.say_no();
        w.frame();
        assert_eq!(w.bound("C-y"), None, "{command}");
        w.c.live.denied_at = None;
    }

    w.binds(&mut agent, &[("C-y", Some("undo"))]);
    w.say_yes();
    w.frame();
    assert_eq!(w.bound("C-y").as_deref(), Some("undo"));
    // The yes is about this command and no other.
    let status = w.binds(&mut agent, &[("C-y", Some("close_buffer_force"))]);
    assert_eq!(status.keys_waiting.len(), 1);
    assert_eq!(w.bound("C-y").as_deref(), Some("undo"));
}

/// An action of another plugin has the permissions of that one, not those of the session.
#[test]
fn a_free_key_that_runs_what_somebody_else_made_is_asked_about() {
    let mut w = Window::open("keys-foreign-target");
    let mut one = w.granted("One", INTERFACE);
    w.module(&mut one, put("binder", &binder(""), None, LivePlace::Right));
    let status = w.binds(&mut one, &[("C-y", Some("binder:mark"))]);
    assert!(status.keys_waiting.is_empty(), "its own is no question");
    let mut two = w.granted("Two", INTERFACE);
    let status = w.binds(&mut two, &[("C-t", Some("binder:mark"))]);
    assert_eq!(status.keys_waiting.len(), 1, "{status:?}");
    w.enter();
    let lines = w.c.capability_prompt().unwrap().lines.join("\n");
    assert!(lines.contains("plugin_command:live_binder:mark"), "{lines}");
}

/// Every command there is, also those that take an argument, as a free key of a session that
/// did not make the module `binder`.
#[test]
fn every_command_that_reaches_somebody_elses_action_asks() {
    let mut w = Window::open("keys-every-command");
    let mut one = w.granted("One", INTERFACE);
    w.module(&mut one, put("binder", &binder(""), None, LivePlace::Right));
    let mut two = w.granted("Two", INTERFACE);
    let clients = w.ui().clients.clone();
    let session = clients.iter().find(|c| c.name == "Two").unwrap();
    let session = session.session.clone();
    // These run somebody else's action, or are the ways out.
    let asks = [
        "close_buffer_force",
        "open_command_palette",
        "backspace",
        "change_zeile",
        "delete_forward",
        "format_buffer",
        "insert_text:live_binder:mark",
        "normal_mode",
        "open_plugin_manager",
        "org_cycle_todo",
        "org_demote",
        "org_promote",
        "org_toggle_checkbox",
        "plugin_command:live_binder:mark",
        "plugin_key_action:live_binder:mark",
        "plugin_mode:live_binder",
        "quit",
        "redo",
        "reload_config",
        "reload_plugins",
        "save",
        "save_all",
        "undo",
    ];
    let mut found = Vec::new();
    for command in CommandId::every("live_binder:mark").chain([
        CommandId::PluginMode("live_binder".into()),
        CommandId::OpenPluginBuffer("live_binder".into()),
        CommandId::OpenPluginPanel("live_binder".into()),
    ]) {
        let keys = BTreeMap::from([("C-y".to_owned(), command.name())]);
        if !w.c.lost_to(&session, &keys).unwrap().is_empty() {
            found.push(command.name());
        }
    }
    found.sort();
    let mut asks = asks.map(str::to_owned);
    asks.sort();
    // `plugin_mode:live_binder:mark` is about a plugin of that name, and there is none.
    assert_eq!(found, asks);

    // What the key does in a plugin's view is not in its name, so the question says it.
    let status = w.binds(&mut two, &[("C-t", Some("plugin_key_action:noop"))]);
    assert_eq!(status.keys_waiting.len(), 1, "{status:?}");
    assert_eq!(w.bound("C-t"), None);
    w.enter();
    let lines = w.c.capability_prompt().unwrap().lines.join("\n");
    assert!(
        lines.contains("`plugin_key_action:noop`, which does what Enter does"),
        "{lines}"
    );
    w.say_no();
    w.frame();
    w.c.live.denied_at = None;

    // The formatter is one of a plugin too, and it may write files.
    let status = w.binds(&mut two, &[("C-t", Some("format_buffer"))]);
    assert_eq!(status.keys_waiting.len(), 1, "{status:?}");
    w.enter();
    let lines = w.c.capability_prompt().unwrap().lines.join("\n");
    assert!(
        lines.contains("runs the formatter of any plugin"),
        "{lines}"
    );
}

/// The same for the keys a live module brings along, also when it had the key before.
#[test]
fn a_module_that_binds_a_sealed_command_asks_by_name() {
    let mut w = Window::open("keys-module-sealed");
    let mut agent = w.granted("Agent", INTERFACE);
    let free = binder(r#""C-y": "mark""#);
    let module = w.module(&mut agent, put("binder", &free, None, LivePlace::Right));
    assert_eq!(module.health, LiveHealth::Running);
    let sealed = binder(r#""C-y": "close_buffer_force""#);
    w.module(&mut agent, change("binder", &sealed, module.generation));
    assert_ne!(w.bound("C-y").as_deref(), Some("close_buffer_force"));
    w.enter();
    let lines = w.c.capability_prompt().unwrap().lines.join("\n");
    assert!(lines.contains("`C-y` runs `close_buffer_force`"), "{lines}");
    w.say_yes();
    w.until("the key", |w| {
        w.bound("C-y").as_deref() == Some("close_buffer_force")
    });
}
