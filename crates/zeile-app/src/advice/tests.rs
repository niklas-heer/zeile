//! Plugins from files around commands of a real editor. Every action leaves its name at the
//! start of the text, so the text tells what ran and in which order: last one first.

use std::path::PathBuf;
use std::time::Duration;

use zeile_core::{
    CommandId, KeyAction, KeyInput, Keymap, KeymapPreset, LanguageId, LogicalKey, Mode,
};
use zeile_ui_rune::{EditorHost as _, PasteRequest, UiCommand};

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
        self.install(name, &source(extensions));
    }

    pub(crate) fn install(&mut self, name: &str, source: &str) {
        let path = self.root.join(format!("{name}.mr"));
        std::fs::write(&path, source).unwrap();
        if self.c.plugins.plugin(name).is_some() {
            self.c.plugins.reload_plugin(name).unwrap();
        } else {
            self.c.plugins.load_from_file(name, &path).unwrap();
        }
        self.c.plugins.approve_plugin(name).unwrap();
        self.c.poll(0.0);
    }

    /// Makes plugin `name` do `body` around `command`.
    fn plugin_that(&mut self, name: &str, command: &str, kind: &str, body: &str) {
        let declared = format!("advice: [{}]", advice(command, kind, "act"));
        let own = format!("editor.Event::Action(_) => {{\n{body}\nstate\n}},\n_ => state,");
        self.install(name, &source(&declared).replace(ACTIONS, &own));
    }

    /// Presses `keys` and takes the clipboard request they made.
    pub(crate) fn ask(&mut self, keys: &str) -> Option<PasteRequest> {
        self.keys(keys);
        self.c.take_paste_request()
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
fn the_action_knows_the_command_and_always_gets_one() {
    let mut e = Editor::open("advice-args", "abc");
    e.advise("told", &[advice("move_right", "Before", "told")]);
    e.keys("l");
    assert_eq!(e.text(), "move_right:1 abc");
}

/// No keymap reads digits as a count. If one starts to, the action has to get the number.
#[test]
fn a_digit_before_a_command_is_no_count_that_the_action_could_get() {
    for preset in KeymapPreset::ALL {
        let bound = (1..=9).any(|digit| {
            let key = KeyInput::parse(&digit.to_string()).unwrap();
            Keymap::for_preset(preset)
                .lookup(Mode::Normal, &[key])
                .is_some()
        });
        assert!(!bound, "{preset:?}");
    }
    let mut e = Editor::open("advice-count", "a\nb\nc\nd\n");
    e.c.set_keymap_preset(KeymapPreset::Neovim);
    e.advise("told", &[advice("delete_line", "After", "told")]);
    e.keys("3dd");
    assert_eq!(e.text(), "delete_line:1 b\nc\nd\n");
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
    e.c.push_toast(zeile_protocol::UiToast {
        action_cmd: "toggle_zen_mode".into(),
        ..Default::default()
    });
    crate::tests::press_last_toast(&mut e.c);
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
    assert_eq!(request.as_ref().unwrap().command, CommandId::PasteAfter);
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

#[test]
fn the_way_out_stops_what_waits_for_the_clipboard() {
    for presses in [1, 2] {
        let mut e = Editor::open("advice-paste-pause", "abc");
        e.c.use_system_clipboard();
        e.advise(
            "paste",
            &[
                advice("paste_after", "Before", "before"),
                advice("paste_after", "After", "after"),
            ],
        );
        let request = e.ask("p");
        // Also when everything is back before the clipboard answers.
        for _ in 0..presses {
            e.c.command(UiCommand::PauseOverrides);
        }
        e.c.paste(request, Some("X"));
        assert_eq!(e.text(), "before aXbc", "{presses}");
        e.undo();
        assert_eq!(e.text(), "abc", "{presses}: still one step");
    }
}

#[test]
fn what_waits_for_the_clipboard_belongs_to_one_version_of_a_plugin() {
    let after = [advice("paste_after", "After", "after")];
    for what in ["reloaded", "changed", "without advice", "gone", "back"] {
        let mut e = Editor::open("advice-paste-version", "abc");
        e.c.use_system_clipboard();
        e.advise("paste", &after);
        let request = e.ask("p");
        match what {
            // With the same advice as before.
            "reloaded" => {
                let more = format!(r#"commands: ["go": "Go"], advice: [{}]"#, after[0]);
                e.plugin("paste", &more);
            }
            "changed" => e.advise("paste", &[advice("paste_after", "After", "other")]),
            "without advice" => e.plugin("paste", ""),
            // Nothing looks at the plugins between this and the answer.
            _ => assert!(e.c.plugins.unload("paste")),
        }
        if what == "back" {
            let path = e.root.join("paste.mr");
            e.c.plugins.load_from_file("paste", &path).unwrap();
            e.c.plugins.approve_plugin("paste").unwrap();
        }
        e.c.paste(request, Some("X"));
        assert_eq!(e.text(), "aXbc", "{what}");
    }
    // News about another plugin is nobody else's business.
    let mut e = Editor::open("advice-paste-version", "abc");
    e.c.use_system_clipboard();
    e.advise("paste", &after);
    let request = e.ask("p");
    e.advise("other", &[advice("move_right", "After", "other")]);
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "after aXbc");
}

#[test]
fn an_edit_while_a_paste_waits_stays_a_step_of_its_own() {
    let mut e = Editor::open("advice-paste-steps", "abc");
    e.c.use_system_clipboard();
    e.advise(
        "paste",
        &[
            advice("paste_after", "Before", "before"),
            advice("paste_after", "After", "after"),
        ],
    );
    let request = e.ask("p");
    assert_eq!(e.text(), "before abc");
    e.c.run_command(CommandId::DeleteSelection);
    assert_eq!(e.text(), "before bc");
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "after before bXc");
    for left in ["before bc", "before abc", "abc"] {
        e.undo();
        assert_eq!(e.text(), left);
    }
}

#[test]
fn a_paste_that_waits_leaves_other_buffers_alone() {
    let mut e = Editor::open("advice-paste-buffers", "abc");
    e.c.use_system_clipboard();
    e.advise("paste", &[advice("paste_after", "After", "after")]);
    let first = e.c.ws.active_buffer_id();
    let other = e.root.join("other.txt");
    e.c.open_text(&other, "xyz", LanguageId::Plain);
    let second = e.c.ws.active_buffer_id();

    // An edit elsewhere stays out of the step.
    e.c.show_text_buffer(first);
    let request = e.ask("p");
    e.c.show_text_buffer(second);
    e.c.run_command(CommandId::DeleteSelection);
    e.c.run_command(CommandId::DeleteSelection);
    e.c.show_text_buffer(first);
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "after aXbc");
    e.undo();
    assert_eq!(e.text(), "abc");
    e.c.show_text_buffer(second);
    assert_eq!(e.text(), "z");
    e.undo();
    assert_eq!(e.text(), "yz", "one undo for each of the two");
    e.undo();

    // A paste goes where the person is by then, and the advice with it.
    e.c.show_text_buffer(first);
    let request = e.ask("p");
    e.c.show_text_buffer(second);
    e.c.paste(request, Some("X"));
    assert_eq!(e.text(), "after xXyz");
    e.undo();
    assert_eq!(e.text(), "xyz");
}

#[test]
fn only_the_latest_paste_brings_its_advice() {
    let mut e = Editor::open("advice-paste-latest", "abc");
    e.c.use_system_clipboard();
    e.advise("paste", &[advice("paste_after", "After", "after")]);
    // The first answer comes after the second paste has begun.
    let (first, second) = (e.ask("p"), e.ask("p"));
    e.c.paste(first, Some("1"));
    assert_eq!(e.text(), "a1bc");
    e.c.paste(second, Some("2"));
    assert_eq!(e.text(), "after a12bc");
    e.undo();
    assert_eq!(e.text(), "a1bc");
    e.undo();

    // A paste without advice takes its place too, and so does the desktop's shortcut.
    let (first, second) = (e.ask("p"), e.ask("P"));
    e.c.paste(second, Some("2"));
    e.c.paste(first, Some("1"));
    assert!(!e.text().contains("after"), "{}", e.text());
    let request = e.ask("p").map(PasteRequest::overtaken);
    e.c.paste(request, Some("3"));
    assert!(e.text().contains('3') && !e.text().contains("after"));

    // Another command with advice does not.
    e.advise("mover", &[advice("move_right", "After", "moved")]);
    let request = e.ask("p");
    e.c.run_command(CommandId::MoveRight);
    e.c.paste(request, Some("4"));
    assert!(e.text().starts_with("after moved "), "{}", e.text());
}

#[test]
fn nobody_steps_in_when_someone_presses_escape() {
    let esc = KeyInput::new(LogicalKey::Escape);
    for preset in KeymapPreset::all() {
        let mut e = Editor::open("advice-escape", "abc");
        e.c.set_keymap_preset(*preset);
        let modes = [Mode::Normal, Mode::Insert, Mode::Select];
        let mut runs: Vec<CommandId> = modes
            .iter()
            .flat_map(|mode| e.c.ws.keymap().bindings(*mode))
            .filter(|(keys, _)| keys.contains(&esc))
            .filter_map(|(_, action)| match action {
                KeyAction::Command(command) => Some(command),
                KeyAction::AwaitChar { .. } => None,
            })
            .collect();
        assert!(!runs.is_empty(), "{preset}");
        // `config.mr` may give the key any command.
        runs.push(CommandId::MoveRight);
        let caught: Vec<_> = runs
            .iter()
            .filter(|command| !command.is_sealed())
            .map(|command| advice(&command.name(), "Instead", "caught"))
            .collect();
        e.advise("catch", &caught);
        for mode in modes {
            let command = match mode {
                Mode::Insert => CommandId::InsertBefore,
                Mode::Select => CommandId::SelectMode,
                _ => CommandId::NormalMode,
            };
            e.c.run_command(command);
            e.c.handle_key(esc);
            assert_eq!(e.text(), "abc", "{preset} {mode:?}");
        }
        for mode in modes {
            let km = e.c.ws.keymap_mut();
            km.bind(mode, &[esc], CommandId::MoveRight);
        }
        e.c.handle_key(esc);
        assert_eq!(e.text(), "abc", "{preset}: a key of config.mr");
        // The same command from elsewhere is as open to plugins as any other.
        e.c.run_command(CommandId::MoveRight);
        assert_eq!(e.text(), "caught abc", "{preset}");
    }
}

#[test]
fn an_edit_batch_that_does_not_fit_leaves_the_command_to_run() {
    let mut e = Editor::open("advice-batch", "ébc");
    let batch = |start: usize, selections: &str| {
        format!(
            r#"let item = editor.TextEdit(start_byte: {start}, end_byte: {start}, insert: "x")
            let _ = editor.edit(editor.EditBatch(
                buffer_id: editor.buffer_id(), edits: [item], selections: [{selections}],
            ))"#
        )
    };
    // The middle of a character, before the edit and after it.
    let middle = "editor.SelectionSpec(anchor: 2, head: 2)";
    for body in [batch(1, ""), batch(0, middle)] {
        e.plugin_that("batch", "delete_selection", "Instead", &body);
        e.keys("d");
        assert_eq!(e.text(), "bc", "{:?}", e.c.ws.status());
        e.undo();
        assert_eq!(e.text(), "ébc");
    }
    let fits = batch(2, "editor.SelectionSpec(anchor: 3, head: 3)");
    e.plugin_that("batch", "delete_selection", "Instead", &fits);
    e.keys("d");
    assert_eq!(e.text(), "éxbc");
}

#[test]
fn a_plugin_forgets_a_run_whose_writes_are_refused() {
    let mut e = Editor::open("advice-forgets", "ébc");
    let declared = format!("advice: [{}]", advice("delete_selection", "Instead", "act"));
    let state = |e: &Editor| e.c.plugins.plugin("forgets").unwrap().state.json.clone();
    // The first place is inside a character, the second is not.
    for (at, remembers) in [(1, false), (2, true)] {
        let act = format!(
            r#"editor.Event::Action(_) => {{
                let item = editor.TextEdit(start_byte: {at}, end_byte: {at}, insert: "x")
                let _ = editor.edit(editor.EditBatch(buffer_id: editor.buffer_id(), edits: [item]))
                editor.StateEnvelope(json: "after")
            }},
            _ => state,"#
        );
        e.install("forgets", &source(&declared).replace(ACTIONS, &act));
        let before = state(&e);
        assert_ne!(before, "after");
        e.keys("d");
        assert_eq!(state(&e) == "after", remembers, "{:?}", e.c.ws.status());
        e.undo();
    }
}

#[test]
fn one_write_that_cannot_be_made_drops_them_all() {
    let mut e = Editor::open("advice-writes", "ébc");
    let select = |at: usize| {
        format!(
            "editor.select(editor.SelectionChange(buffer_id: editor.buffer_id(), \
             ranges: [editor.SelectionSpec(anchor: {at}, head: {at})]))"
        )
    };
    let elsewhere = e.root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let refused = [
        // `é` begins at 6 once "never " is in front of it.
        select(7),
        "editor.focus_pane(999)".into(),
        "editor.show_buffer(999)".into(),
        r#"editor.split_pane("vertical", 999)"#.into(),
        r#"editor.open_file("nowhere.txt")"#.into(),
        r#"editor.jump_to("nowhere.txt", 1)"#.into(),
        r#"editor.request_work(editor.timer("soon", 1, 1))"#.into(),
        r#"editor.request_work(editor.WorkRequest(id: "a", kind: "other"))"#.into(),
        // There is an unsaved edit by then.
        format!(r#"editor.switch_project("{}")"#, elsewhere.display()),
        r#"editor.agent_control("focus", "nobody", "")"#.into(),
        r#"editor.plugin_manage("enable", "nobody")"#.into(),
        r#"editor.plugin_manage("remove", "git_status")"#.into(),
    ];
    let act = |write: &str| {
        format!(
            r#"let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "never ")
            let _ = if !{write} {{ editor.set_status("the broker refused it") }} else {{ false }}
            "#
        )
    };
    for write in &refused {
        e.plugin_that("writer", "delete_selection", "Instead", &act(write));
        e.keys("d");
        assert_eq!(e.text(), "bc", "{write}: {:?}", e.c.ws.status());
        let status = e.c.ws.status().unwrap().text.clone();
        assert!(status.starts_with("writer failed at"), "{write}: {status}");
        e.undo();
        assert_eq!(e.text(), "ébc", "{write}: the command ran once");
        assert_eq!(e.c.ws.layout().panes().len(), 1, "{write}");
    }
    // What fits is made, also when it needs what came before it.
    let fits = format!(
        "{}\nlet _ = {}",
        act(r#"editor.split_pane("vertical", -1)"#),
        select(6)
    );
    e.plugin_that("writer", "delete_selection", "Instead", &fits);
    e.keys("d");
    assert_eq!(e.text(), "never ébc", "{:?}", e.c.ws.status());
    assert_eq!(e.c.ws.layout().panes().len(), 2);
    let selections = &e.c.ws.active_pane().selections;
    assert_eq!(selections.primary().start().0, 6);
}

/// The example of the guide does what the text around it says.
#[test]
fn work_after_the_original_belongs_in_an_after_action() {
    let guide = include_str!("../../../../docs/overrides.md");
    let example = guide
        .split("```morrow\n")
        .filter_map(|block| block.split("```").next())
        .find(|code| code.contains("call_original()"))
        .unwrap();
    let mut e = Editor::open("advice-guide", "one\ntwo\nthree");
    let rest = "pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }\n\
                pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }\n";
    e.install("guide", &format!("import editor\n{example}\n{rest}"));
    e.c.run_command(CommandId::DeleteLine);
    assert_eq!(e.text(), "two\nthree");
    let said = e.c.ws.status().map(|s| s.text.clone()).unwrap_or_default();
    assert!(said.contains("3 lines before, 2 after"), "{said}");
}
