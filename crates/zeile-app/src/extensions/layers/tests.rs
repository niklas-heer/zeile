//! The keymap out of its layers, and the key that takes them away.

use zeile_core::{CommandId, KeyAction, KeyInput, KeyTrie, LogicalKey, Mode};
use zeile_ui_rune::{EditorHost as _, UiCommand};

use crate::advice::tests::{Editor, advice};

fn bound(e: &Editor, mode: Mode, keys: &str) -> Option<String> {
    let keys = KeyInput::parse_sequence(keys).unwrap();
    match e.c.ws.keymap().lookup(mode, &keys)? {
        KeyTrie::Leaf(KeyAction::Command(c)) => Some(c.name()),
        _ => None,
    }
}

#[test]
fn layers_lie_on_each_other_and_come_off_again() {
    let mut e = Editor::open("layers", "abc");
    let delete = bound(&e, Mode::Normal, "d");
    e.plugin(
        "aa",
        r#"commands: ["mine": "My action"], keys: ["d": "mine", "C-y": "undo"]"#,
    );
    assert_eq!(
        bound(&e, Mode::Normal, "d").as_deref(),
        Some("plugin_command:aa:mine")
    );
    e.keys("d");
    assert_eq!(e.text(), "mine abc");
    e.c.handle_key(KeyInput::ctrl('y'));
    assert_eq!(e.text(), "abc");

    // The next one lies on top.
    e.plugin("bb", r#"keys: ["d": "toggle_zen_mode"]"#);
    assert_eq!(
        bound(&e, Mode::Normal, "d").as_deref(),
        Some("toggle_zen_mode")
    );
    let summary = e.c.ws.keymap().bindings_summary();
    let owner = |key: &str| {
        let row = summary.iter().find(|b| b.chord == key);
        row.and_then(|b| b.owner.clone())
    };
    assert_eq!(owner("d").as_deref(), Some("bb"));
    assert_eq!(owner("C-y").as_deref(), Some("aa"));

    e.plugin("bb", "");
    assert_eq!(
        bound(&e, Mode::Normal, "d").as_deref(),
        Some("plugin_command:aa:mine")
    );
    e.plugin("aa", "");
    assert_eq!(bound(&e, Mode::Normal, "d"), delete);
    assert_eq!(bound(&e, Mode::Normal, "C-y"), None);
}

#[test]
fn a_layer_with_something_wrong_changes_nothing() {
    let sealed = "`u` runs `undo`, and that key always works";
    for (keys, why) in [
        (
            r#""C-y": "undo", "d": "no_such_command""#,
            "no_such_command",
        ),
        (r#""C-y": "undo", "wat-x": "undo""#, "wat-x"),
        (r#""C-y": "undo", "u": "toggle_zen_mode""#, sealed),
        (r#""C-y": "undo", "u x": "toggle_zen_mode""#, sealed),
        (r#""C-y": "undo", "esc": "toggle_zen_mode""#, "Escape"),
    ] {
        let mut e = Editor::open("layer-bad", "abc");
        let before = e.c.ws.keymap().bindings_summary();
        e.plugin("bad", &format!("keys: [{keys}]"));
        assert_eq!(e.c.ws.keymap().bindings_summary(), before, "{keys}");
        let toasts = e.c.toasts();
        assert_eq!(toasts.len(), 1, "{keys}");
        assert_eq!(toasts[0].title, "bad is not fully on");
        assert!(toasts[0].detail.contains(why), "{}", toasts[0].detail);
        // It is said once, not on every key.
        e.keys("lll");
        assert_eq!(e.c.toasts().len(), 1, "{keys}");
    }
}

#[test]
fn a_chord_that_waits_goes_on_when_the_keys_change() {
    let mut e = Editor::open("layer-chord", "one\ntwo\nthree");
    e.keys("jg");
    assert!(!e.c.ws.pending_hints().is_empty());
    e.plugin("late", r#"keys: ["g z z": "toggle_zen_mode"]"#);
    e.keys("g");
    assert_eq!(
        e.c.cursor_line(e.c.ws.active_buffer_id()),
        0,
        "g g still goes up"
    );

    // A chord that leads nowhere any more ends, and the next key starts afresh.
    e.keys("gz");
    e.plugin("late", "");
    e.keys("d");
    assert_eq!(e.text(), "ne\ntwo\nthree");
}

#[test]
fn lists_of_keys_name_the_owner() {
    let mut e = Editor::open("layer-lists", "abc");
    e.plugin(
        "tidy",
        r#"commands: ["sweep": "Sweep up"], keys: ["g z": "sweep"]"#,
    );
    e.keys("g");
    let hints = e.c.ws.pending_hints();
    let hint = hints.iter().find(|(key, _)| key == "z").unwrap();
    assert_eq!(hint.1, "Sweep up · tidy");
    e.c.handle_key(KeyInput::new(LogicalKey::Escape));
}

fn pause(e: &mut Editor) {
    e.c.command(UiCommand::PauseOverrides);
}

fn guarded(name: &str) -> Editor {
    let mut e = Editor::open(name, "abc");
    let instead = advice("delete_selection", "Instead", "instead");
    e.plugin(
        "guard",
        &format!(r#"keys: ["C-y": "undo", "g z": "undo"], advice: [{instead}]"#),
    );
    e
}

#[test]
fn the_pause_key_takes_everything_of_plugins_away_and_brings_it_back() {
    let mut e = guarded("pause");
    assert!(e.c.live().is_none(), "no live sessions here");
    pause(&mut e);
    assert!(e.c.suspended());
    assert_eq!(e.toasts(), ["Only your own setup is on"]);
    assert_eq!(bound(&e, Mode::Normal, "C-y"), None);
    e.keys("d");
    assert_eq!(e.text(), "bc");
    // Something that comes meanwhile waits as well.
    e.plugin("more", r#"keys: ["C-g": "undo"]"#);
    assert_ne!(bound(&e, Mode::Normal, "C-g").as_deref(), Some("undo"));

    pause(&mut e);
    assert!(!e.c.suspended());
    // Not next to a toast that says the opposite.
    assert_eq!(e.toasts(), ["Changes of plugins are back"]);
    assert_eq!(bound(&e, Mode::Normal, "C-y").as_deref(), Some("undo"));
    assert_eq!(bound(&e, Mode::Normal, "C-g").as_deref(), Some("undo"));
    e.keys("d");
    assert_eq!(e.text(), "instead bc");
}

#[test]
fn the_pause_key_takes_styles_away_but_leaves_those_of_the_config() {
    let mut e = Editor::open("pause-style", "abc");
    e.plugin(
        "looks",
        r#"style: editor.StyleSheet(rules: [editor.StyleRule(part: "status", height: 30)])"#,
    );
    assert_eq!(e.c.style().layers.len(), 1);
    // A pause of live sessions alone is not about installed plugins.
    e.c.pause_live();
    e.c.poll(0.0);
    assert_eq!(e.c.style().layers.len(), 1);
    e.c.resume_live();

    pause(&mut e);
    e.c.poll(0.0);
    assert!(e.c.style().layers.is_empty());
    pause(&mut e);
    e.c.poll(0.0);
    assert_eq!(e.c.style().layers.len(), 1);
}

#[test]
fn a_reload_leaves_the_order_of_styles_alone() {
    let mut e = Editor::open("style-order", "abc");
    let sheet = |height: u32| {
        format!(
            r#"style: editor.StyleSheet(rules: [editor.StyleRule(part: "status", height: {height})])"#
        )
    };
    let order = |e: &Editor| -> Vec<_> {
        let layers = e.c.style().layers.iter();
        layers.map(|l| l.owner.clone()).collect()
    };
    e.plugin("aa", &sheet(30));
    e.plugin("bb", &sheet(31));
    let before = order(&e);
    assert_eq!(before.len(), 2);
    e.plugin("aa", &sheet(32));
    assert_eq!(order(&e), before);
}

#[test]
fn the_pause_key_works_during_a_chord_a_palette_and_a_question() {
    let mut e = guarded("pause-anywhere");
    // The rest of the chord is gone with the plugin that bound it.
    e.keys("gz");
    e.keys("g");
    pause(&mut e);
    e.keys("z");
    assert_eq!(e.text(), "abc");
    pause(&mut e);

    e.c.open_command_palette();
    pause(&mut e);
    assert!(e.c.suspended());
    assert!(e.c.overlay.is_none(), "nothing of a plugin stays open");
    pause(&mut e);

    let path = e.root.join("asks.mr");
    let source = "import editor
pub pure fn extensions() -> editor.Extensions { editor.Extensions(keys: [\"d\": \"undo\"]) }
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
";
    std::fs::write(&path, source).unwrap();
    e.c.plugins.load_from_file("asks", &path).unwrap();
    e.c.next_prompt();
    let question = e.c.capability_prompt().map(|p| p.plugin.clone());
    assert_eq!(question.as_deref(), Some("asks"), "keys are asked about");
    pause(&mut e);
    assert!(e.c.suspended());
    let still = e.c.capability_prompt().map(|p| p.plugin.clone());
    assert_eq!(still, question, "only an answer closes a question");
    assert_eq!(bound(&e, Mode::Normal, "C-y"), None);
}

#[test]
fn config_keys_stay_while_plugins_are_paused() {
    let mut e = guarded("pause-config");
    let config = "import editor
pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(keybindings: [\"C-t\": \"toggle_zen_mode\"])
}
";
    e.c.config.reload_from_str(config).unwrap();
    e.c.set_keymap_preset(e.c.ws.keymap().preset());
    pause(&mut e);
    assert_eq!(
        bound(&e, Mode::Normal, "C-t").as_deref(),
        Some("toggle_zen_mode")
    );
}

#[test]
fn the_pause_key_ends_a_plugin_mode_and_what_was_typed_in_it() {
    let mut e = Editor::open("pause-mode", "abcdef");
    e.plugin(
        "mode",
        r#"mode: "Demo", mode_keys: ["d": "mark", "x d": "mark"], mode_exit: "mark", keys: ["C-y": "plugin_mode:mode"]"#,
    );
    e.c.handle_key(KeyInput::ctrl('y'));
    e.keys("x");
    pause(&mut e);
    assert_eq!(e.text(), "abcdef", "the plugin does nothing on its way out");
    e.keys("d");
    assert_eq!(e.text(), "bcdef");

    // Nobody gets back into it before the plugins are back.
    e.c.run_command(CommandId::PluginMode("mode".into()));
    e.keys("d");
    assert_eq!(e.text(), "cdef");

    // The second press brings the key back, not the mode.
    pause(&mut e);
    e.keys("d");
    assert_eq!(e.text(), "def");
    e.c.handle_key(KeyInput::ctrl('y'));
    e.keys("d");
    assert_eq!(e.text(), "mark def");
}

#[test]
fn the_pause_key_ends_every_chord_and_a_typing_filter() {
    let mut e = Editor::open("pause-typing", "abc");
    e.keys("g");
    pause(&mut e);
    e.keys("d");
    assert_eq!(e.text(), "bc", "the key after it starts afresh");
    pause(&mut e);

    e.c.app_command("input-filter editing");
    e.keys("i“");
    assert_eq!(e.text(), "\"bc");
    pause(&mut e);
    e.keys("“");
    assert_eq!(e.text(), "\"“bc");
    e.c.app_command("input-filter editing");
    e.keys("“");
    assert_eq!(e.text(), "\"““bc");
}

/// `:` answers the quit question with the command line, whatever a plugin made of it.
#[test]
fn a_remapped_colon_changes_nothing_behind_the_quit_question() {
    let mut e = Editor::open("quit-colon", "abc");
    e.plugin("remap", r#"keys: [":": "delete_selection"]"#);
    e.keys("ix");
    e.c.handle_key(KeyInput::new(LogicalKey::Escape));
    assert!(!e.c.on_close_request());
    let before = e.text();
    e.keys(":");
    assert_eq!(e.text(), before);
    assert!(e.c.ws.command_line().is_some() && e.c.quit_confirm().is_none());
}

/// A plugin that fills the window and takes `d` and Enter for itself.
fn board(e: &mut Editor) {
    let source = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.set_status,
] {
    match ev {
        editor.Event::Action(a) => { let _ = editor.set_status("board got " + a.name) },
        editor.Event::Key(k) => { let _ = editor.set_status("board got " + k) },
        _ => {},
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(
        title: "Board",
        lines: [editor.GenLine(text: "first", action: Some(editor.Action(name: "enter")))],
        keys: ["d": editor.Action(name: "own")],
        panel: editor.UiDocument(layout: "canvas", roots: [0], nodes: [
            editor.UiNode(id: "t", kind: editor.NodeKind::Text, text: "All of the window"),
        ]),
    )
}
"#;
    e.install("board", source);
}

fn told(e: &Editor) -> String {
    let status = e.c.ws.status().map(|s| s.text.clone());
    status.unwrap_or_default()
}

#[test]
fn the_pause_key_gives_the_editor_back_from_a_canvas_and_the_next_press_returns_it() {
    let mut e = Editor::open("pause-canvas", "abc");
    board(&mut e);
    e.c.show_sidebar("board");
    e.keys("d");
    assert_eq!(told(&e), "board got own");
    assert_eq!(e.text(), "abc");

    pause(&mut e);
    assert_eq!(e.c.canvas_owner(), None);
    assert_eq!(e.c.sidebar().len(), 1, "it stands beside the text");
    e.keys("d");
    assert_eq!(e.text(), "bc");
    // Neither a new view of it nor opening it again takes the keyboard back.
    e.c.refresh_plugin_now("board");
    e.keys("d");
    e.c.show_sidebar("board");
    e.keys("d");
    assert_eq!(e.text(), "");
    e.keys("u");
    assert_eq!(e.text(), "c", "undo works");

    pause(&mut e);
    assert_eq!(e.c.canvas_owner(), Some("board"));
    e.keys("d");
    assert_eq!(told(&e), "board got own");
    assert_eq!(e.text(), "c");
}

#[test]
fn the_buffer_of_a_plugin_gets_no_keys_while_plugins_are_off() {
    let mut e = Editor::open("pause-buffer", "abc");
    board(&mut e);
    e.c.open_plugin_buffer("board");
    e.keys("d");
    assert_eq!(told(&e), "board got own");
    pause(&mut e);
    for key in [KeyInput::char('d'), KeyInput::new(LogicalKey::Enter)] {
        e.c.handle_key(key);
        assert!(!told(&e).contains("board got"), "{}", told(&e));
    }
    pause(&mut e);
    e.keys("d");
    assert_eq!(told(&e), "board got own");
}

#[test]
fn built_in_tools_open_while_the_plugin_in_their_place_is_off() {
    let mut e = Editor::open("pause-replacement", "abc");
    board(&mut e);
    let config = "import editor
pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(replacements: [\"file_picker\": \"board\"])
}
";
    e.c.config.reload_from_str(config).unwrap();
    e.c.run_command(CommandId::OpenFilePicker);
    assert_eq!(e.c.canvas_owner(), Some("board"));
    pause(&mut e);
    e.c.run_command(CommandId::OpenFilePicker);
    assert!(e.c.overlay.is_some());
}

#[test]
fn the_pause_key_drops_a_paste_that_a_key_of_a_plugin_started() {
    for presses in [1, 2] {
        let mut e = Editor::open("pause-paste", "abc");
        e.c.use_system_clipboard();
        e.plugin("paster", r#"keys: ["g z": "paste_after"]"#);
        let theirs = e.ask("gz");
        let own = e.ask("p");
        // The person has pasted since, and the answer to the first is late.
        let late = theirs.clone().map(zeile_ui_rune::PasteRequest::overtaken);
        for _ in 0..presses {
            pause(&mut e);
        }
        e.c.paste(theirs, Some("X"));
        e.c.paste(late, Some("Y"));
        assert_eq!(e.text(), "abc", "{presses}");
        // What the person asked for with their own key still comes.
        e.c.paste(own, Some("Z"));
        assert_eq!(e.text(), "aZbc", "{presses}");
    }
    // Without the way out it arrives, and so does one that is asked for afterwards.
    let mut e = Editor::open("pause-paste", "abc");
    e.c.use_system_clipboard();
    e.plugin("paster", r#"keys: ["g z": "paste_after"]"#);
    pause(&mut e);
    pause(&mut e);
    let request = e.ask("gz");
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "aXbc");
}
