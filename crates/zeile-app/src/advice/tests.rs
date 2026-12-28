//! Plugins from files around commands of a real editor. Every action leaves its name at the
//! start of the text, so the text tells what ran and in which order: last one first.

use std::path::PathBuf;
use std::time::Duration;

use zeile_core::{CommandId, KeyInput, LanguageId, LogicalKey};
use zeile_ui_rune::{EditorHost as _, UiCommand};

use crate::controller::{Controller, ControllerOptions};
use crate::test_dir;

/// An editor on one file, with plugins that a test writes.
pub(crate) struct Editor {
    pub(crate) c: Controller,
    pub(crate) root: PathBuf,
}

/// What every plugin here can do.
const ACTIONS: &str = r#"
        editor.Event::Action(a) => if a.name == "fall" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "never ")
            let zero = state.version - state.version
            editor.StateEnvelope(version: 1 / zero)
        } else if a.name == "spin" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "never ")
            let mut i = 0
            while i >= 0 { i = i + 1 }
            state
        } else if a.name == "clash" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 2, "never ")
            let _ = editor.propose_edit(editor.buffer_id(), 1, 3, "never ")
            state
        } else if a.name == "both" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "both ")
            let _ = editor.call_original()
            let _ = editor.call_original()
            state
        } else if a.name == "told" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, a.text_arg + ":" + a.int_arg.to_string() + " ")
            state
        } else {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, a.name + " ")
            state
        },
        _ => state,"#;

fn source(extensions: &str) -> String {
    format!(
        r#"import editor
pub pure fn extensions() -> editor.Extensions {{ editor.Extensions({extensions}) }}
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope(version: 1) }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{
    match ev {{{ACTIONS}
    }}
}}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView() }}
"#
    )
}

/// `kind` advice for `command` that runs `action`.
pub(crate) fn advice(command: &str, kind: &str, action: &str) -> String {
    format!(
        r#"editor.Advice(command: "{command}", kind: editor.AdviceKind::{kind}, action: "{action}")"#
    )
}

impl Editor {
    pub(crate) fn open(name: &str, text: &str) -> Self {
        let root = test_dir(name);
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.open_text(&root.join("note.txt"), text, LanguageId::Plain);
        // A busy machine must not decide what these tests see.
        c.extensions.advice.limits.wall = Duration::from_secs(20);
        c.poll(0.0);
        Self { c, root }
    }

    /// Installs or replaces plugin `name`, and says yes to what it may do.
    pub(crate) fn plugin(&mut self, name: &str, extensions: &str) {
        let path = self.root.join(format!("{name}.mr"));
        std::fs::write(&path, source(extensions)).unwrap();
        if self.c.plugins.plugin(name).is_some() {
            self.c.plugins.reload_plugin(name).unwrap();
        } else {
            self.c.plugins.load_from_file(name, &path).unwrap();
        }
        self.c.plugins.approve_plugin(name).unwrap();
        self.c.poll(0.0);
    }

    fn advise(&mut self, name: &str, advice: &[String]) {
        self.plugin(name, &format!("advice: [{}]", advice.join(", ")));
    }

    pub(crate) fn text(&self) -> String {
        let doc = self.c.ws.active_document().unwrap();
        doc.text().to_string()
    }

    pub(crate) fn keys(&mut self, keys: &str) {
        for key in keys.chars() {
            self.c.handle_key(KeyInput::char(key));
        }
    }

    /// Titles of what popped up, and the status line.
    pub(crate) fn toasts(&self) -> Vec<String> {
        self.c.toasts().iter().map(|t| t.title.clone()).collect()
    }

    fn undo(&mut self) {
        self.c.run_command(CommandId::Undo);
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.c.shutdown_now();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn before_the_last_instead_then_after() {
    let mut e = Editor::open("advice-order", "abc");
    let all = |n: u8| {
        [
            advice("delete_selection", "After", &format!("after{n}")),
            advice("delete_selection", "Instead", &format!("instead{n}")),
            advice("delete_selection", "Before", &format!("before{n}")),
        ]
    };
    e.advise("one", &all(1));
    e.advise("two", &all(2));
    e.keys("d");
    assert_eq!(e.text(), "after2 after1 instead2 before2 before1 abc");
    // All of it is one step.
    e.undo();
    assert_eq!(e.text(), "abc");
    // Again, as often as the key is pressed.
    e.keys("dd");
    assert!(e.text().matches("instead2").count() == 2, "{}", e.text());
    e.undo();
    e.undo();
    assert_eq!(e.text(), "abc");
}

#[test]
fn the_command_runs_after_the_writes_of_an_action_that_asks_for_it_and_once() {
    let mut e = Editor::open("advice-original", "abc");
    e.advise("both", &[advice("delete_selection", "Instead", "both")]);
    e.keys("d");
    // The caret moved along with the text it was on.
    assert_eq!(e.text(), "both bc");
    e.undo();
    assert_eq!(e.text(), "abc");
}

#[test]
fn the_action_knows_the_command_and_the_count() {
    let mut e = Editor::open("advice-args", "abc");
    e.advise("told", &[advice("move_right", "Before", "told")]);
    e.keys("l");
    assert_eq!(e.text(), "move_right:1 abc");
}

#[test]
fn a_failure_leaves_nothing_behind_and_the_command_runs_once() {
    for action in ["fall", "spin", "clash"] {
        let mut e = Editor::open("advice-fails", "abcdef");
        e.advise("bad", &[advice("delete_selection", "Instead", action)]);
        e.keys("d");
        assert_eq!(e.text(), "bcdef", "{action}");
        let status = e.c.ws.status().unwrap().text.clone();
        assert!(
            status.contains("bad failed at `delete_selection`"),
            "{status}"
        );
        assert!(e.toasts().is_empty(), "{action}: once is not worth a toast");
        e.undo();
        assert_eq!(e.text(), "abcdef", "{action}");
        // Before and after the command it is the same.
        for kind in ["Before", "After"] {
            e.advise("bad", &[advice("delete_selection", kind, action)]);
            e.keys("d");
            assert_eq!(e.text(), "bcdef", "{action} {kind}");
            e.undo();
        }
    }
}

#[test]
fn an_action_that_takes_too_long_gives_way_to_the_command() {
    let mut e = Editor::open("advice-slow", "abc");
    e.c.extensions.advice.limits.fuel = u64::MAX;
    e.c.extensions.advice.limits.wall = Duration::from_millis(2);
    e.advise("slow", &[advice("delete_selection", "Instead", "spin")]);
    e.keys("d");
    assert_eq!(e.text(), "bc");
}

#[test]
fn three_failures_in_a_row_switch_it_off_with_one_notice() {
    let mut e = Editor::open("advice-off", "abcdefgh");
    // The last one is asked first.
    e.advise("early", &[advice("delete_selection", "Instead", "good")]);
    e.advise("late", &[advice("delete_selection", "Instead", "clash")]);
    e.keys("ddd");
    assert_eq!(e.text(), "defgh");
    assert_eq!(e.toasts(), ["Switched off advice for late"]);
    // What stood behind it gets its turn, and nobody hears about it again.
    e.keys("d");
    assert_eq!(e.text(), "good defgh");
    assert_eq!(e.toasts().len(), 1);
    // A new version starts afresh.
    e.advise("late", &[advice("delete_selection", "Instead", "better")]);
    e.keys("d");
    assert_eq!(e.text(), "better good defgh");
}

#[test]
fn a_command_inside_another_one_is_not_advised_again() {
    let mut e = Editor::open("advice-nested", "abc");
    e.plugin(
        "loop",
        &format!(
            r#"commands: ["go": "Go"], keys: ["C-y": "go"], advice: [{}, {}]"#,
            advice("toggle_zen_mode", "Before", "zen"),
            advice("toggle_minimal_mode", "Before", "minimal"),
        ),
    );
    // Whatever an advised command starts, counts as part of it.
    e.c.extensions.advice.running = true;
    e.c.run_command(CommandId::ToggleMinimalMode);
    assert_eq!(e.text(), "abc");
    e.c.extensions.advice.running = false;
    e.c.run_command(CommandId::ToggleMinimalMode);
    assert_eq!(e.text(), "minimal abc");
    assert!(!e.c.extensions.advice.running);
}

#[test]
fn every_way_to_run_a_command_is_advised_once() {
    let mut e = Editor::open("advice-ways", "abc");
    e.plugin(
        "ways",
        &format!(
            r#"keys: ["C-y": "toggle_zen_mode"], advice: [{}, {}, {}]"#,
            advice("toggle_zen_mode", "Before", "zen"),
            advice("open_theme_picker", "Before", "theme"),
            advice("open_settings", "Before", "settings"),
        ),
    );
    let mut zen = e.c.zen_mode;
    let mut expect = String::from("abc");
    let mut check = |e: &mut Editor, way: &str| {
        expect = format!("zen {expect}");
        zen = !zen;
        assert_eq!(e.text(), expect, "{way}");
        assert_eq!(e.c.zen_mode, zen, "{way}");
    };
    e.c.handle_key(KeyInput::ctrl('y'));
    check(&mut e, "a key");
    e.keys(":zen");
    e.c.handle_key(KeyInput::new(LogicalKey::Enter));
    check(&mut e, "the command line");
    e.c.command(UiCommand::ToggleZen);
    check(&mut e, "a button");
    e.c.command(UiCommand::RunCommand(CommandId::ToggleZenMode));
    check(&mut e, "a menu");
    e.c.command(UiCommand::ToastAction("toggle_zen_mode".into()));
    check(&mut e, "a toast");
    e.c.open_command_palette();
    e.keys("toggle zen");
    e.c.handle_key(KeyInput::new(LogicalKey::Enter));
    check(&mut e, "the palette");

    // Lines that only the app knows, and keys in a studio over the editor.
    let zens = e.text();
    e.keys(":theme");
    e.c.handle_key(KeyInput::new(LogicalKey::Enter));
    assert_eq!(e.text(), format!("theme {zens}"));
    assert!(e.c.overlay.is_some());
}

#[test]
fn typed_text_is_nobodys_business() {
    let mut e = Editor::open("advice-typing", "abc");
    // The declaration is refused whole, so its other half does nothing either.
    e.advise(
        "typist",
        &[
            advice("delete_selection", "Before", "never"),
            advice("undo", "Before", "never"),
        ],
    );
    assert_eq!(e.toasts(), ["typist is not fully on"]);
    e.keys("dix");
    assert_eq!(e.text(), "xbc");
}

#[test]
fn what_comes_after_a_paste_waits_for_the_clipboard() {
    let mut e = Editor::open("advice-paste", "abc");
    e.c.use_system_clipboard();
    e.advise("paste", &[advice("paste_after", "After", "after")]);
    e.keys("p");
    assert_eq!(e.text(), "abc", "nothing arrived yet");
    let request = e.c.take_paste_request();
    assert_eq!(request, Some(CommandId::PasteAfter));
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "after aXbc");
    e.undo();
    assert_eq!(e.text(), "abc");
}

#[test]
fn a_plugin_that_goes_takes_its_advice_along() {
    let mut e = Editor::open("advice-gone", "abc");
    e.advise("gone", &[advice("delete_selection", "Instead", "gone")]);
    e.plugin("gone", "");
    e.keys("d");
    assert_eq!(e.text(), "bc");
}
