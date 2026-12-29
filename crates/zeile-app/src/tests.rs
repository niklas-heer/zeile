//! Controller flows against real services in a temporary workspace.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use zeile_core::{BufferKind, ByteOffset, CommandId, KeyInput, LogicalKey, Mode, Revision};
use zeile_core::{KeymapPreset, Reach, Severity, SplitAxis, SplitNode};
use zeile_protocol::{Action, PanelLayout, UiToast};
use zeile_protocol::{NodeKind, UiDocument};
use zeile_services::ServiceReply;
use zeile_ui_rune::{
    EditorHost, OpenDialog, PickerKind, PickerOverlay, UiCommand, UiOverlay, ViewPrefs,
};

use crate::inspector::InspectorTab;

use crate::controller::{Controller, ControllerOptions};
use crate::scenes::SAMPLE_RUST;
use crate::session::Session;
use crate::shell::MAX_TOASTS;
use crate::test_dir;

/// Polls replies until `done` holds or the timeout passes.
fn wait_for(c: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let start = Instant::now();
    while !done(c) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        c.poll(start.elapsed().as_secs_f64());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn keys(c: &mut Controller, text: &str) {
    for ch in text.chars() {
        let key = match ch {
            '\n' => KeyInput::new(LogicalKey::Enter),
            '\u{1b}' => KeyInput::new(LogicalKey::Escape),
            c => KeyInput::char(c),
        };
        c.handle_key(key);
    }
}

fn workspace() -> (PathBuf, PathBuf) {
    // Canonical like the editor's root: macOS temp directories sit behind a symlink.
    let dir = test_dir("flow").canonicalize().unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let file = dir.join("src/main.rs");
    std::fs::write(&file, SAMPLE_RUST).unwrap();
    (dir, file)
}

/// The fonts `"auto"` stands for before any installed ones are known: `(mono, ui)`. On macOS
/// Zeile names fonts that every Mac has or that it brings along.
const AUTO_FAMILIES: (&str, &str) = if cfg!(target_os = "macos") {
    ("Menlo", "Inter")
} else {
    ("ui-monospace", "system-ui")
};

/// The canvas preferences of a default config with no installed fonts known.
fn default_prefs() -> ViewPrefs {
    ViewPrefs {
        mono_family: AUTO_FAMILIES.0.to_owned(),
        ui_family: AUTO_FAMILIES.1.to_owned(),
        ..ViewPrefs::default()
    }
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=zeile",
            "-c",
            "user.email=zeile@example.invalid",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn edit_highlight_outline_jump_and_session() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_path(&file).expect("open");
    c.drop_empty_scratch();
    assert_eq!(c.ws.buffers().count(), 1, "scratch buffer replaced");

    // Edit: insert a comment line at the top.
    keys(&mut c, "i// edited\n\u{1b}");
    assert_eq!(c.ws.mode(), Mode::Normal);
    let text = c.text_doc(id).unwrap().text().to_string();
    assert!(text.starts_with("// edited\n//! A tiny"), "{text:.40}");
    let revision = c.text_doc(id).unwrap().revision();

    // Syntax: highlights and symbols for the current revision arrive.
    wait_for(&mut c, "highlights", |c| {
        c.decorations
            .get(&id)
            .is_some_and(|d| !d.syntax_runs_by_line.is_empty())
    });
    wait_for(&mut c, "symbols", |c| {
        c.symbols
            .get(&id)
            .is_some_and(|s| s.iter().any(|s| s.name == "parse_line"))
    });

    // A reply for an older revision is dropped.
    let before = c.decorations.get(&id).cloned();
    c.handle_reply(ServiceReply::Highlights {
        buffer_id: id,
        revision: Revision(revision.0.saturating_sub(1)),
        line_range: 0..1000,
        spans: std::collections::BTreeMap::new(),
    });
    assert_eq!(
        c.decorations.get(&id).cloned(),
        before,
        "stale reply ignored"
    );

    // Outline: a generated buffer in a split plus a sidebar panel; jump to a symbol.
    c.open_plugin_buffer("outline");
    let outline = c.plugin_buffer("outline").expect("outline buffer");
    assert_eq!(c.ws.layout().panes().len(), 2);
    assert_eq!(c.ws.active_buffer_id(), outline);
    assert!(c.sidebar().iter().any(|p| p.plugin == "outline"));
    let target = c.symbols[&id]
        .iter()
        .find(|s| s.name == "parse_line")
        .unwrap()
        .line;
    let jump = Action::new("jump").with_int(i64::try_from(target).unwrap());
    c.command(UiCommand::PluginAction {
        plugin: "outline".into(),
        action: jump,
    });
    assert_eq!(c.ws.active_buffer_id(), id, "jump focuses the source pane");
    assert_eq!(c.cursor_line(id), target);
    assert!(
        c.chrome().telemetry.is_some(),
        "plugin runs report telemetry"
    );

    // Toggling the outline closes its pane again.
    c.command(UiCommand::OpenPluginBuffer("outline".into()));
    assert_eq!(c.ws.layout().panes().len(), 1);

    // Session round trip: the file and its cursor line come back.
    let session_path = dir.join("state/session.json");
    let session = c.capture_session();
    session.save(&session_path).unwrap();
    let loaded = Session::load(&session_path).expect("load session");
    assert_eq!(loaded, session);
    let mut restored = Controller::new(ControllerOptions {
        session_path: Some(session_path),
        ..ControllerOptions::isolated(&dir)
    });
    assert_eq!(restored.restore_session(), 1);
    let rid = restored.ws.active_buffer_id();
    assert_eq!(
        restored
            .text_doc(rid)
            .and_then(|d| d.path())
            .map(|p| p.file_name().unwrap().to_owned()),
        Some("main.rs".into())
    );
    assert_eq!(restored.cursor_line(rid), target);
    assert_eq!(restored.ws.buffers().count(), 1);
}

#[test]
fn git_status_stages_the_entry_under_the_cursor() {
    if !git_available() {
        eprintln!("git not found; skipping");
        return;
    }
    let (dir, file) = workspace();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("notes.txt"), "todo\n").unwrap();

    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.open_plugin_buffer("git_status");
    let buffer = c.plugin_buffer("git_status").unwrap();
    let line_of = |c: &Controller, needle: &str| {
        c.ws.buffer(buffer)
            .and_then(BufferKind::text)
            .and_then(|t| t.to_string().lines().position(|l| l.contains(needle)))
    };
    wait_for(&mut c, "untracked entry", |c| {
        line_of(c, "notes.txt").is_some()
    });
    assert!(
        c.git_status
            .iter()
            .any(|e| e.path == "notes.txt" && !e.staged),
        "{:?}",
        c.git_status
    );

    // Put the cursor on the entry and press `s`.
    let line = line_of(&c, "notes.txt").unwrap();
    c.goto(line, 0);
    keys(&mut c, "s");
    wait_for(&mut c, "staged entry", |c| {
        c.git_status
            .iter()
            .any(|e| e.path == "notes.txt" && e.staged)
    });
    assert!(
        line_of(&c, "Staged").is_some(),
        "the view shows a staged section"
    );
}

#[test]
fn config_reload_applies_theme_and_keybindings() {
    let (dir, file) = workspace();
    let config = dir.join("config.mr");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    assert_eq!(c.theme_id, "zeile-dark");
    assert!(c.theme().dark);

    std::fs::write(
        &config,
        r#"import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "light",
        keybindings: ["space x": "command_palette"],
    )
}
"#,
    )
    .unwrap();
    c.command(UiCommand::ReloadConfig);
    assert_eq!(c.theme_id, "zeile-light", "{:?}", c.ws.status());
    assert!(!c.theme().dark);

    keys(&mut c, " x");
    assert!(
        matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Command palette"),
        "the new binding opens the palette"
    );
    // Typing filters; Enter runs the picked command.
    keys(&mut c, "split_v");
    let first = match c.overlay() {
        Some(UiOverlay::Picker(p)) => p.rows.first().map(|r| r.detail.clone()),
        _ => None,
    };
    assert_eq!(
        first.as_deref(),
        Some(CommandId::SplitVertical.name().as_str())
    );
    keys(&mut c, "\n");
    assert!(c.overlay().is_none());
    assert_eq!(c.ws.layout().panes().len(), 2);

    // A broken config keeps the previous one and reports the error.
    std::fs::write(&config, "pub fn config( {").unwrap();
    c.reload_config();
    assert_eq!(c.theme_id, "zeile-light");
    assert!(!c.theme().dark);
}

#[test]
fn app_commands_stress_and_replay() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.open_plugin_buffer("outline");
    keys(&mut c, ":replay outline\n");
    let replays: Vec<_> = std::fs::read_dir(dir.join("scratch"))
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert_eq!(replays.len(), 1, "{:?}", c.ws.status());
    let json = std::fs::read_to_string(&replays[0]).unwrap();
    assert!(serde_json::from_str::<serde_json::Value>(&json).is_ok());

    keys(&mut c, ":stress\n");
    assert_eq!(c.ws.mode(), Mode::Normal);
    let lines =
        c.ws.active_buffer()
            .and_then(BufferKind::text)
            .map(|t| t.line_count());
    assert!(lines.is_some_and(|n| n >= 100_000), "{lines:?}");
}

#[test]
fn file_picker_and_ime_commit() {
    let (dir, file) = workspace();
    std::fs::write(dir.join("README.md"), "# Readme\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.command(UiCommand::OpenFilePicker);
    keys(&mut c, "readme");
    wait_for(
        &mut c,
        "picker rows",
        |c| matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.rows.iter().any(|r| r.label == "README.md")),
    );
    keys(&mut c, "\n");
    let title = c.ws.active_buffer().map(BufferKind::title);
    assert_eq!(title.as_deref(), Some("README.md"));

    keys(&mut c, "i");
    c.ime_preedit("ni", Some((2, 2)));
    assert!(c.ws.ime_preedit().is_some());
    c.ime_commit("に");
    assert!(c.ws.ime_preedit().is_none());
    let text =
        c.ws.active_buffer()
            .and_then(BufferKind::text)
            .map(ToString::to_string);
    assert_eq!(text.as_deref(), Some("に# Readme\n"));
}

#[test]
fn scenes_build_without_services() {
    let dir = test_dir("scenes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    for name in crate::scenes::SCENES {
        c.apply_scene(name);
        assert!(
            c.ws.status()
                .is_none_or(|s| !s.text.contains("unknown scene")),
            "{name}"
        );
        assert!(
            c.toasts().iter().all(|t| t.severity != "error"),
            "{name}: {:?}",
            c.toasts()
        );
        assert_eq!(c.chrome().branch, "main", "{name}");
    }
    c.apply_scene("git");
    assert!(c.plugin_buffer("git_status").is_some());
    let git_text = c
        .plugin_buffer("git_status")
        .and_then(|id| c.ws.buffer(id))
        .and_then(BufferKind::text)
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(git_text.contains("Diff preview"), "{git_text}");
    c.apply_scene("code");
    assert!(c.sidebar().iter().any(|p| p.plugin == "outline"));
}

#[test]
fn external_change_reloads_or_raises_a_conflict() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_path(&file).unwrap();
    let changed = || {
        ServiceReply::FileChanged(zeile_services::WatchEvent {
            path: file.clone(),
            kind: zeile_services::WatchEventKind::Modified,
        })
    };

    // Clean buffer: reloads silently.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "fn first() {}\n").unwrap();
    c.handle_reply(changed());
    assert_eq!(
        c.text_doc(id).unwrap().text().to_string(),
        "fn first() {}\n"
    );
    assert!(c.conflict().is_none());

    // Unsaved edits: the banner asks; reloading takes the disk version.
    keys(&mut c, "ix\u{1b}");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "fn second() {}\n").unwrap();
    c.handle_reply(changed());
    assert_eq!(c.conflict().map(|b| b.path.as_str()), Some("src/main.rs"));
    c.command(UiCommand::ConflictDecision {
        reload_from_disk: true,
    });
    assert!(c.conflict().is_none());
    assert_eq!(
        c.text_doc(id).unwrap().text().to_string(),
        "fn second() {}\n"
    );
}

#[test]
fn default_leader_bindings_open_plugins() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    assert!(
        c.ws.status().is_none_or(|s| !s.text.contains("keybinding")),
        "{:?}",
        c.ws.status()
    );
    c.open_path(&file).unwrap();
    keys(&mut c, " o");
    assert!(c.plugin_buffer("outline").is_some());
    assert_eq!(c.ws.active_buffer_id(), c.plugin_buffer("outline").unwrap());
}

// ----- Polish wave B --------------------------------------------------------------------

fn text_of(c: &Controller, id: zeile_core::BufferId) -> String {
    c.text_doc(id)
        .map(|d| d.text().to_string())
        .unwrap_or_default()
}

/// Lets the capability prompt accept keys, as if it had been on screen for a while.
fn arm_prompt(c: &mut Controller) {
    let prompt = c.prompt.as_mut().expect("a capability prompt");
    prompt.opened_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
}

const PLUGIN_V1: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.set_status("v1 " + a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v1") }
"#;

const PLUGIN_V2: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.git_stage(a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v2") }
"#;

const PLUGIN_V3: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.git_stage(a.text_arg)
            let _ = editor.git_commit("sneaky " + a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v3") }
"#;

/// A controller running an approved `grow` plugin (v1) whose file was then changed to v2,
/// so a capability prompt for v2 is up.
fn pending_update() -> (Controller, PathBuf) {
    let dir = test_dir("caps");
    let path = dir.join("grow.mr");
    std::fs::write(&path, PLUGIN_V1).unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.plugins.load_from_file("grow", &path).unwrap();
    c.plugins.approve_plugin("grow").unwrap();
    std::fs::write(&path, PLUGIN_V2).unwrap();
    c.reload_plugins();
    assert!(c.capability_prompt().is_some(), "{:?}", c.ws.status());
    (c, path)
}

fn plugin_sha(c: &Controller) -> String {
    c.plugins.plugin("grow").unwrap().sha256.clone()
}

#[test]
fn enter_denies_a_capability_update_and_keeps_the_previous_plugin() {
    let (mut c, _) = pending_update();
    let v1 = zeile_plugin_host::source_sha256(PLUGIN_V1);
    arm_prompt(&mut c);
    keys(&mut c, "\n");
    assert!(c.capability_prompt().is_none(), "Enter closes the prompt");
    assert_eq!(plugin_sha(&c), v1, "the approved version keeps running");
    let entry = c.plugins.lockfile().get("grow").unwrap();
    assert!(!entry.externs.contains("editor.git_stage"));
}

#[test]
fn a_rapid_approve_key_is_ignored() {
    let (mut c, _) = pending_update();
    // The prompt just appeared: a key meant for the editor must not approve it.
    keys(&mut c, "a");
    assert!(c.capability_prompt().is_some());
    assert_eq!(plugin_sha(&c), zeile_plugin_host::source_sha256(PLUGIN_V1));
    // Once armed, `a` approves exactly what was shown.
    arm_prompt(&mut c);
    keys(&mut c, "a");
    assert!(c.capability_prompt().is_none());
    assert_eq!(plugin_sha(&c), zeile_plugin_host::source_sha256(PLUGIN_V2));
}

/// What a plugin may do is in sight before `a` allows it, also when the window is low.
#[test]
fn the_approve_key_reads_on_in_a_long_permission() {
    let (mut c, path) = pending_update();
    std::fs::write(&path, PLUGIN_V3).unwrap();
    c.reload_plugins();
    arm_prompt(&mut c);
    let v3 = zeile_plugin_host::source_sha256(PLUGIN_V3);
    let mut rt = zeile_ui_rune::build_app(Box::new(c), Default::default())
        .headless_runtime((420.0, 230.0), rune::Env::new(true, 1.0));
    let settle = |rt: &mut rune::Runtime<zeile_ui_rune::UiState>| {
        for _ in 0..20 {
            rt.frame(0.02);
        }
    };
    settle(&mut rt);
    let mut pages = 0;
    while plugin_sha(rt.state.host_as::<Controller>().unwrap()) != v3 {
        assert!(pages < 9, "the last page allows it");
        std::thread::sleep(Duration::from_millis(550));
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("a".into()),
            mods: rune::Mods::default(),
        });
        settle(&mut rt);
        pages += 1;
    }
    assert!(pages > 1, "all of it was never in sight at once");
}

#[test]
fn whoever_types_on_never_approves_an_installed_plugin() {
    let (mut c, _) = pending_update();
    // The pause before the `a` is shorter than the prompt asks for, though the prompt has
    // been up for long.
    arm_prompt(&mut c);
    keys(&mut c, "x");
    keys(&mut c, "a");
    assert!(c.capability_prompt().is_some());
    arm_prompt(&mut c);
    keys(&mut c, "a");
    assert!(c.capability_prompt().is_none());
}

#[test]
fn approving_a_stale_capability_prompt_shows_the_new_request() {
    let (mut c, path) = pending_update();
    // The file changes again (asking for more) while the prompt is open.
    std::fs::write(&path, PLUGIN_V3).unwrap();
    c.reload_plugins();
    arm_prompt(&mut c);
    keys(&mut c, "a");
    let prompt = c
        .prompt
        .as_ref()
        .expect("the updated request replaces the prompt");
    assert_eq!(
        prompt.request.source_hash,
        zeile_plugin_host::source_sha256(PLUGIN_V3)
    );
    assert!(
        prompt
            .request
            .added_capabilities
            .contains("editor.git_commit")
    );
    assert!(
        prompt.opened_at.elapsed() < Duration::from_millis(400),
        "the new request is re-armed"
    );
    assert!(
        c.ws.status()
            .is_some_and(|s| s.text.contains("review updated capabilities")),
        "{:?}",
        c.ws.status()
    );
    let entry = c.plugins.lockfile().get("grow").unwrap();
    assert!(
        !entry.externs.contains("editor.git_commit"),
        "nothing granted"
    );
    assert_eq!(plugin_sha(&c), zeile_plugin_host::source_sha256(PLUGIN_V1));
}

/// Behind the question nobody sees what a key does, so only an answer or a way to save works.
#[test]
fn the_quit_question_takes_no_text_and_no_held_key() {
    let (dir, file) = workspace();
    let ask = || {
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.open_path(&file).unwrap();
        keys(&mut c, "ix");
        c.handle_key(KeyInput::parse("esc").unwrap());
        c.studio.drawer.visible = true;
        c.studio.drawer.focused = true;
        assert!(!c.on_close_request());
        zeile_ui_rune::build_app(Box::new(c), Default::default())
            .headless_runtime((900.0, 600.0), rune::Env::new(true, 1.0))
    };
    // The key was on its way when the question came up.
    let mut rt = ask();
    rt.key(rune::KeyEvent {
        key: rune::Key::Text("q".into()),
        mods: rune::Mods::default(),
    });
    for _ in 0..40 {
        rt.frame(0.02);
    }
    assert!(!rt.state.host_as::<Controller>().unwrap().quit_requested());
    let ask = || {
        let mut rt = ask();
        for _ in 0..40 {
            rt.frame(0.02);
        }
        rt
    };
    let press = |rt: &mut rune::Runtime<zeile_ui_rune::UiState>, text: &str| {
        rt.key(rune::KeyEvent {
            key: rune::Key::Text(text.into()),
            mods: rune::Mods::default(),
        });
        // An answer waits one frame to see that the question is really in sight.
        rt.frame(0.02);
        rt.frame(0.02);
    };
    for text in ["qu", "d", "x"] {
        let mut rt = ask();
        let text_of = |c: &Controller| c.ws.active_text().map(ToString::to_string);
        let before = text_of(rt.state.host_as::<Controller>().unwrap());
        press(&mut rt, text);
        let c = rt.state.host_as::<Controller>().unwrap();
        assert!(!c.quit_requested() && c.quit_confirm().is_some(), "{text}");
        assert_eq!(text_of(c), before);
        assert_eq!(c.studio.drawer.input, "");
    }
    let mut rt = ask();
    press(&mut rt, ":");
    let c = rt.state.host_as::<Controller>().unwrap();
    assert!(c.quit_confirm().is_none() && c.ws.command_line().is_some());
    let mut rt = ask();
    press(&mut rt, "q");
    assert!(rt.state.host_as::<Controller>().unwrap().quit_requested());
}

#[test]
fn closing_is_vetoed_with_unsaved_changes_and_allowed_when_clean() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    assert!(c.on_close_request(), "a clean workspace closes");

    keys(&mut c, "ix\u{1b}");
    assert!(!c.on_close_request(), "unsaved changes veto the close");
    let confirm = c.quit_confirm().expect("the confirmation is shown");
    assert_eq!(
        confirm.message(),
        "Unsaved changes in 1 buffer(s). Press [q] to discard & quit, [Esc] to cancel, or save with :w"
    );
    // Esc cancels.
    keys(&mut c, "\u{1b}");
    assert!(c.quit_confirm().is_none());
    assert!(!c.quit_requested());

    // `q` discards and quits; the next close request is allowed.
    assert!(!c.on_close_request());
    keys(&mut c, "q");
    assert!(c.quit_requested());
    assert!(c.on_close_request());
    c.shutdown();
    c.shutdown();
}

const BATCH_PLUGIN: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "X")
            let _ = editor.propose_edit(editor.buffer_id(), 1, 2, "B")
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "batch") }
"#;

#[test]
fn a_plugin_run_applies_its_edits_as_one_transaction() {
    let dir = test_dir("batch");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.plugins.load_from_source("batch", BATCH_PLUGIN).unwrap();
    c.plugins.approve_plugin("batch").unwrap();
    let id = c.open_scratch("abc.txt", "abc", zeile_core::LanguageId::Plain);
    c.plugin_action("batch", Action::new("go"));
    // Both offsets describe the snapshot: "X" at 0, "b" (1..2) becomes "B".
    assert_eq!(text_of(&c, id), "XaBc", "{:?}", c.ws.status());
    keys(&mut c, "u");
    assert_eq!(
        text_of(&c, id),
        "abc",
        "one undo step reverts the whole run"
    );
}

fn pending(
    c: &Controller,
    id: zeile_core::BufferId,
    request_id: u64,
) -> crate::controller::PendingReq {
    crate::controller::PendingReq {
        language: zeile_core::LanguageId::Rust,
        server_gen: 1,
        request_id,
        buffer: id,
        revision: c.text_doc(id).unwrap().revision(),
    }
}

fn whole_line_edit(text: &str) -> zeile_services::LspTextEdit {
    zeile_services::LspTextEdit {
        start_line: 0,
        start_char: 0,
        end_line: 0,
        end_char: 3,
        new_text: text.to_owned(),
    }
}

#[test]
fn a_formatting_reply_for_an_edited_buffer_is_dropped() {
    let dir = test_dir("lsp-format");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_scratch("f.rs", "abc", zeile_core::LanguageId::Rust);
    c.pending_lsp.format = Some(pending(&c, id, 7));
    keys(&mut c, "iz\u{1b}");
    let edited = text_of(&c, id);
    c.on_lsp(
        zeile_core::LanguageId::Rust,
        1,
        zeile_services::LspEvent::Formatting {
            request_id: 7,
            path: String::new(),
            edits: vec![whole_line_edit("ABC")],
        },
    );
    assert_eq!(text_of(&c, id), edited, "the stale edits are not applied");

    // A reply for the current revision applies.
    c.pending_lsp.format = Some(pending(&c, id, 8));
    c.on_lsp(
        zeile_core::LanguageId::Rust,
        1,
        zeile_services::LspEvent::Formatting {
            request_id: 8,
            path: String::new(),
            edits: vec![whole_line_edit("ABC")],
        },
    );
    assert!(text_of(&c, id).starts_with("ABC"), "{}", text_of(&c, id));
}

#[test]
fn an_older_hover_reply_does_not_clear_a_newer_request() {
    let dir = test_dir("lsp-hover");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_scratch("h.rs", "abc", zeile_core::LanguageId::Rust);
    c.pending_lsp.hover = Some(pending(&c, id, 2));
    let hover = |request_id| zeile_services::LspEvent::Hover {
        request_id,
        markdown: format!("reply {request_id}"),
    };
    c.on_lsp(zeile_core::LanguageId::Rust, 1, hover(1));
    assert_eq!(c.pending_lsp.hover.map(|r| r.request_id), Some(2));
    assert!(c.overlay().is_none());
    // A reply from another server generation is ignored too.
    c.on_lsp(zeile_core::LanguageId::Rust, 0, hover(2));
    assert!(c.pending_lsp.hover.is_some());
    c.on_lsp(zeile_core::LanguageId::Rust, 1, hover(2));
    assert!(c.pending_lsp.hover.is_none());
    assert!(matches!(c.overlay(), Some(UiOverlay::Hover(h)) if h.markdown == "reply 2"));
}

#[test]
fn a_server_exit_only_affects_its_own_language() {
    let dir = test_dir("lsp-exit");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let rs = c.open_scratch("a.rs", "fn a() {}", zeile_core::LanguageId::Rust);
    let md = c.open_scratch("a.md", "# a", zeile_core::LanguageId::Markdown);
    for (id, language) in [
        (rs, zeile_core::LanguageId::Rust),
        (md, zeile_core::LanguageId::Markdown),
    ] {
        let revision = c.text_doc(id).unwrap().revision();
        c.synced.insert(
            id,
            crate::controller::SyncState {
                revision,
                modified: false,
                language,
                path: None,
                lsp_open: Some(1),
            },
        );
    }
    c.pending_lsp.hover = Some(pending(&c, rs, 3));
    c.on_lsp(
        zeile_core::LanguageId::Rust,
        1,
        zeile_services::LspEvent::Exited,
    );
    assert_eq!(c.synced[&rs].lsp_open, None);
    assert_eq!(c.synced[&md].lsp_open, Some(1));
    assert!(c.pending_lsp.hover.is_none(), "its requests are forgotten");
}

#[test]
fn accepting_a_completion_applies_its_text_edits() {
    let dir = test_dir("lsp-complete");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_scratch("c.rs", "fn main() { foo }", zeile_core::LanguageId::Rust);
    c.pending_lsp.completion = Some(pending(&c, id, 4));
    let item = zeile_services::LspCompletionItem {
        label: "foobar".into(),
        detail: None,
        insert_text: "foobar()".into(),
        kind: "function".into(),
        text_edit: Some(zeile_services::LspTextEdit {
            start_line: 0,
            start_char: 12,
            end_line: 0,
            end_char: 15,
            new_text: "foobar()".into(),
        }),
        additional_text_edits: vec![zeile_services::LspTextEdit {
            start_line: 0,
            start_char: 0,
            end_line: 0,
            end_char: 0,
            new_text: "use x::foobar;\n".into(),
        }],
    };
    c.on_lsp(
        zeile_core::LanguageId::Rust,
        1,
        zeile_services::LspEvent::Completion {
            request_id: 4,
            items: vec![item],
        },
    );
    assert!(matches!(c.overlay(), Some(UiOverlay::Completion(_))));
    keys(&mut c, "\n");
    assert_eq!(text_of(&c, id), "use x::foobar;\nfn main() { foobar() }");
    keys(&mut c, "u");
    assert_eq!(text_of(&c, id), "fn main() { foo }", "one undo step");
}

#[test]
fn a_server_without_the_editor_module_reports_nothing_about_a_plugin() {
    let dir = test_dir("lsp-editor-module");
    let path = dir.join("plugins/clock.mr");
    std::fs::create_dir_all(dir.join("plugins")).unwrap();
    std::fs::write(&path, "import editor\nimport helper\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&path).unwrap();
    let id = c.ws.active_buffer_id();
    let said = |messages: &[&str]| zeile_services::LspEvent::Diagnostics {
        path: path.display().to_string(),
        items: messages
            .iter()
            .map(|message| zeile_services::LspDiagnosticItem {
                path: path.display().to_string(),
                line: 0,
                col: 0,
                end_line: 0,
                end_col: 6,
                severity: "error".into(),
                message: (*message).into(),
                source: "morrow".into(),
            })
            .collect(),
    };
    let shown = |c: &Controller| {
        let marks = c.decorations.get(&id).map(|d| d.diagnostics_by_line.len());
        (c.diagnostics.len(), marks.unwrap_or(0))
    };
    let morrow = zeile_core::LanguageId::Morrow;
    c.on_lsp(morrow, 1, said(&["imported module `helper` not found"]));
    assert_eq!(shown(&c), (1, 1));
    // What `morrow lsp` 1.5.1 answers for any plugin.
    let blind = said(&[
        "imported module `editor` not found",
        "unknown module `editor`\nhelp: add `import editor` to use its public types",
        "unknown extern `editor.notify` in `uses [...]`",
        "cannot infer the element type of an empty list",
    ]);
    c.on_lsp(morrow, 1, blind);
    assert_eq!(shown(&c), (0, 0));
}

// ----- Wave 2B: keymap homes, themes, inspector -----------------------------------------

fn press(c: &mut Controller, key: LogicalKey) {
    c.handle_key(KeyInput::new(key));
}

fn ctrl(c: &mut Controller, ch: char) {
    c.handle_key(KeyInput {
        ctrl: true,
        ..KeyInput::char(ch)
    });
}

fn alt(c: &mut Controller, ch: char) {
    c.handle_key(KeyInput {
        alt: true,
        ..KeyInput::char(ch)
    });
}

/// The palette's live shortcut for `cmd`.
fn palette_hint(c: &Controller, cmd: &CommandId) -> String {
    c.palette_rows("")
        .into_iter()
        .find(|(_, c)| c == cmd)
        .map(|(row, _)| row.hint)
        .unwrap_or_else(|| panic!("no palette row for {cmd:?}"))
}

fn status_text(c: &Controller) -> String {
    c.ws.status().map(|s| s.text.clone()).unwrap_or_default()
}

fn active_line_count(c: &Controller) -> usize {
    c.ws.active_buffer()
        .and_then(BufferKind::text)
        .map_or(0, |t| t.line_count())
}

#[test]
fn keymap_homes_switch_live_with_signature_bindings_and_palette_hints() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.drop_empty_scratch();

    // Helix is the default home.
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Helix);
    assert_eq!(palette_hint(&c, &CommandId::OpenFilePicker), "space f");
    assert_eq!(palette_hint(&c, &CommandId::OpenThemePicker), "space t t");
    assert_eq!(palette_hint(&c, &CommandId::OpenInspector), "space h d");
    let row = c
        .palette_rows("")
        .into_iter()
        .find(|(_, cmd)| *cmd == CommandId::OpenThemePicker)
        .unwrap()
        .0;
    assert_eq!(row.category, "Theme");
    // The built-in plugin views are in the palette with their leader keys.
    let outline = c
        .palette_rows("outline")
        .into_iter()
        .find(|(r, _)| r.label == "Outline")
        .expect("outline entry")
        .0;
    assert_eq!(outline.hint, "space o");
    assert_eq!(outline.category, "Plugin");

    // The keymap picker (space t k) switches to Neovim with `2`.
    keys(&mut c, " tk");
    assert!(matches!(c.overlay(), Some(UiOverlay::KeymapPicker(p)) if p.rows.len() == 6));
    keys(&mut c, "2");
    assert!(c.overlay().is_none());
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Neovim);
    assert_eq!(status_text(&c), "Keymap: Neovim (NVIM)");
    assert_eq!(palette_hint(&c, &CommandId::OpenFilePicker), "C-p");
    // `dd` deletes a line; Vim motions work natively.
    let before = active_line_count(&c);
    keys(&mut c, "dd");
    assert_eq!(active_line_count(&c), before - 1);
    keys(&mut c, "u");
    assert_eq!(active_line_count(&c), before);
    ctrl(&mut c, 'p');
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Go to anything"));
    press(&mut c, LogicalKey::Escape);

    // `:keymap emacs` rests in Insert mode with Emacs chords.
    keys(&mut c, ":keymap emacs\n");
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Emacs);
    assert_eq!(c.ws.mode(), Mode::Insert);
    assert_eq!(palette_hint(&c, &CommandId::OpenFilePicker), "C-x C-f");
    assert_eq!(
        c.shortcut_for(&CommandId::OpenCommandPalette).as_deref(),
        Some("M-x")
    );
    let first_line = |c: &Controller| {
        c.ws.active_buffer()
            .and_then(BufferKind::text)
            .map(|t| t.to_string().lines().next().unwrap_or_default().to_owned())
            .unwrap_or_default()
    };
    ctrl(&mut c, 'k');
    assert_eq!(first_line(&c), "", "C-k kills to the end of the line");
    alt(&mut c, 'x');
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Command palette"));
    press(&mut c, LogicalKey::Escape);

    // The palette switches to Doom; `SPC f f` survives the default config's `space f`.
    let out = c.ws.execute_command(CommandId::SetKeymapDoom);
    c.handle_outcome(out);
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Doom);
    assert_eq!(c.ws.mode(), Mode::Normal);
    assert!(palette_hint(&c, &CommandId::OpenFilePicker).starts_with("SPC"));
    keys(&mut c, " ff");
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Go to anything"));
    press(&mut c, LogicalKey::Escape);

    // Back to Helix through the picker.
    c.command(UiCommand::OpenKeymapPicker);
    c.command(UiCommand::OverlayPick(0));
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Helix);
}

#[test]
fn user_overrides_apply_on_every_keymap_home() {
    let (dir, file) = workspace();
    let config = dir.join("config.mr");
    std::fs::write(
        &config,
        r#"import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        keymap: "neovim",
        keybindings: ["space x": "command_palette"],
    )
}
"#,
    )
    .unwrap();
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Neovim);
    assert_eq!(c.keymap_overrides, 1);
    keys(&mut c, " x");
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Command palette"));
    press(&mut c, LogicalKey::Escape);
    c.switch_keymap(KeymapPreset::Doom);
    keys(&mut c, " x");
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(_))));
}

#[test]
fn theme_picker_never_previews_or_accepts_a_filtered_out_choice() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("theme-filter")));
    c.open_theme_picker();
    c.command(UiCommand::FilterThemes(zeile_ui_rune::ThemeFilter::Light));
    assert!(!c.theme().dark);
    press(&mut c, LogicalKey::Down);
    let Some(UiOverlay::ThemePicker(p)) = c.overlay() else {
        panic!("picker")
    };
    assert!(p.visible(p.selected) && p.rows[p.selected].is_light);
    assert_eq!(c.theme_id, p.rows[p.selected].id);
    keys(&mut c, "mocha");
    assert_eq!(c.theme_id, "zeile-dark");
    press(&mut c, LogicalKey::Enter);
    assert_eq!(c.theme_id, "zeile-dark");
    c.open_theme_picker();
    c.command(UiCommand::FilterThemes(zeile_ui_rune::ThemeFilter::Light));
    keys(&mut c, "latte\n");
    assert_eq!(c.theme_id, "catppuccin-latte");
}

#[test]
fn theme_picker_previews_live_reverts_on_escape_and_commits_on_enter() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    let start = c.theme();
    assert_eq!(c.theme_id, "zeile-dark");
    assert_eq!(c.chrome().theme_name, "Zeile Dark");

    keys(&mut c, " tt");
    let rows = match c.overlay() {
        Some(UiOverlay::ThemePicker(p)) => p.rows.clone(),
        other => panic!("theme picker expected, got {other:?}"),
    };
    assert!(rows.len() >= 42);
    assert!(rows[0].active, "the active theme is marked");
    assert_eq!(rows[2].id, "catppuccin-mocha");
    assert_eq!(rows[2].swatches[0], 0x1e1e2e);

    // Moving the selection previews the theme immediately.
    press(&mut c, LogicalKey::Down);
    assert_eq!(c.theme_id, "zeile-light");
    assert!(!c.theme().dark);
    press(&mut c, LogicalKey::Down);
    assert_eq!(c.theme_id, "catppuccin-mocha");
    assert_ne!(c.theme(), start);
    // Esc restores the theme the picker opened with.
    press(&mut c, LogicalKey::Escape);
    assert!(c.overlay().is_none());
    assert_eq!(c.theme_id, "zeile-dark");
    assert_eq!(c.theme(), start);

    // Typing filters and previews the top match; Enter commits it.
    c.command(UiCommand::OpenThemePicker);
    keys(&mut c, "latte");
    assert_eq!(c.theme_id, "catppuccin-latte");
    keys(&mut c, "\n");
    assert!(c.overlay().is_none());
    assert_eq!(c.theme_id, "catppuccin-latte");
    assert!(!c.theme().dark);
    assert_eq!(status_text(&c), "Theme: Catppuccin Latte");
    assert_eq!(c.chrome().theme_name, "Catppuccin Latte");

    // Filtering by tag: `light` keeps only light themes.
    c.command(UiCommand::OpenThemePicker);
    keys(&mut c, "light");
    let all_light = match c.overlay() {
        Some(UiOverlay::ThemePicker(p)) => !p.rows.is_empty() && p.rows.iter().all(|r| r.is_light),
        _ => false,
    };
    assert!(all_light);
    // Clicking the scrim closes and reverts too.
    c.command(UiCommand::OverlayClose);
    assert_eq!(c.theme_id, "catppuccin-latte");
}

const OCEAN_THEME: &str = r##"import editor

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "ocean", bg: "#0a1a2a", fg: "#d8e6f3", accent: "#4fc1ff")
}
"##;

#[test]
fn custom_morrow_themes_load_from_the_themes_dir_and_config() {
    let (dir, file) = workspace();
    let themes = dir.join("themes");
    std::fs::create_dir_all(&themes).unwrap();
    std::fs::write(themes.join("ocean.mr"), OCEAN_THEME).unwrap();
    std::fs::write(themes.join("broken.mr"), "pub fn theme( {").unwrap();
    let config = dir.join("config.mr");
    std::fs::write(
        &config,
        r##"import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "midnight",
        custom_themes: [editor.ThemeDef(name: "midnight", bg: "#0b0d12", accent: "#ff9e64")],
    )
}
"##,
    )
    .unwrap();
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config.clone()),
        themes_dir: Some(themes.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();

    // The inline theme is active.
    assert_eq!(c.theme_id, "midnight");
    assert_eq!(c.theme().bg, 0x0b0d12);
    assert_eq!(c.theme().accent, 0xff9e64);
    assert_eq!(c.chrome().theme_name, "Midnight");
    assert!(c.themes.is_custom("ocean"));
    assert_eq!(c.custom_themes.files.len(), 1);
    assert_eq!(
        c.custom_themes.errors.len(),
        1,
        "the broken file is reported"
    );

    // Both custom themes are in the picker, tagged custom.
    c.command(UiCommand::OpenThemePicker);
    keys(&mut c, "custom");
    let ids: Vec<String> = match c.overlay() {
        Some(UiOverlay::ThemePicker(p)) => p
            .rows
            .iter()
            .filter(|r| r.is_custom)
            .map(|r| r.id.clone())
            .collect(),
        _ => Vec::new(),
    };
    assert!(ids.contains(&"ocean".to_owned()) && ids.contains(&"midnight".to_owned()));
    press(&mut c, LogicalKey::Escape);

    // `:theme ocean` activates the file theme.
    keys(&mut c, ":theme ocean\n");
    assert_eq!(c.theme_id, "ocean");
    assert_eq!(c.theme().accent, 0x4fc1ff);
    assert_eq!(status_text(&c), "Theme: Ocean");

    // Reloading the config re-reads the themes directory.
    std::fs::write(
        themes.join("ocean.mr"),
        OCEAN_THEME.replace("#4fc1ff", "#00ffaa"),
    )
    .unwrap();
    std::fs::remove_file(themes.join("broken.mr")).unwrap();
    c.command(UiCommand::ReloadConfig);
    assert_eq!(c.theme_id, "midnight", "the config picks the theme again");
    assert_eq!(c.themes.get("ocean").unwrap().accent, "#00ffaa");
    assert!(c.custom_themes.errors.is_empty());
}

fn inspector_doc(c: &Controller) -> UiDocument {
    let panel = c
        .sidebar()
        .iter()
        .find(|p| p.plugin == "inspector")
        .expect("inspector in the sidebar");
    panel.document.validate().expect("valid inspector document");
    panel.document.clone()
}

fn node<'a>(doc: &'a UiDocument, id: &str) -> Option<&'a zeile_protocol::UiNode> {
    doc.nodes.iter().find(|n| n.id == id)
}

fn inspector_action(c: &mut Controller, name: &str) {
    c.command(UiCommand::PluginAction {
        plugin: "inspector".into(),
        action: Action::new(name),
    });
}

#[test]
fn inspector_shows_telemetry_key_trace_and_verifies_replays() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    assert!(c.render_view("outline").is_some());
    keys(&mut c, "jw");

    // space h d opens the inspector on the Plugins tab.
    keys(&mut c, " hd");
    assert!(c.inspector_open());
    assert!(c.chrome().open_plugins.iter().any(|p| p == "inspector"));
    let doc = inspector_doc(&c);
    assert!(node(&doc, "tab-plugins").is_some_and(|n| n.active));
    let fuel = node(&doc, "plugin-outline-fuel").expect("outline fuel meter");
    assert_eq!(fuel.kind, NodeKind::Meter);
    assert!(fuel.value > 0 && fuel.max >= fuel.value);
    assert!(node(&doc, "plugin-outline-status").is_some_and(|n| n.text == "Running"));
    assert!(node(&doc, "toggle-record").is_some_and(|n| n.detail == "OFF" && !n.active));
    assert!(
        node(&doc, "plugin-outline-section").is_some_and(|n| n.text == "Outline"),
        "plugin headings are humanized"
    );
    assert!(node(&doc, "header").is_some_and(|n| n.detail.ends_with("space h d")));
    assert!(fuel.detail.contains(" / "), "{}", fuel.detail);

    // Alt-4 shows the key trace, newest first.
    alt(&mut c, '4');
    assert_eq!(c.inspector.tab, InspectorTab::Keys);
    let doc = inspector_doc(&c);
    let keys_shown: Vec<&str> = doc
        .nodes
        .iter()
        .filter(|n| n.id.starts_with("key-") && n.kind == NodeKind::Badge && !n.id.contains("mode"))
        .map(|n| n.text.as_str())
        .collect();
    // The newest key is the `4` itself (handled by the inspector, not traced) so `d` leads.
    assert_eq!(keys_shown.first().copied(), Some("d"), "{keys_shown:?}");
    assert!(keys_shown.contains(&"j") && keys_shown.contains(&"w"));
    inspector_action(&mut c, "inspector:clear_trace");
    assert!(c.ws.key_trace().is_empty());

    // Recording every run makes a healthy view run verifiable.
    inspector_action(&mut c, "inspector:tab:replays");
    inspector_action(&mut c, "inspector:toggle_record");
    assert!(c.plugins.record_all_runs());
    assert!(c.render_view("outline").is_some());
    let id = c
        .plugins
        .recent_replays()
        .into_iter()
        .find(|r| r.plugin == "outline" && r.has_transcript)
        .expect("a recorded outline run")
        .id;
    c.refresh_inspector();
    let doc = inspector_doc(&c);
    assert!(node(&doc, &format!("replay-{id}-verify")).is_some());
    inspector_action(&mut c, &format!("inspector:verify_replay:{id}"));
    match &c.inspector.verify {
        Some((got, Ok(msg))) => {
            assert_eq!(*got, id);
            assert!(msg.starts_with("Replay verified bit-for-bit"), "{msg}");
        }
        other => panic!("verification failed: {other:?}"),
    }
    let doc = inspector_doc(&c);
    assert!(node(&doc, "verify-text").is_some_and(|n| n.text.starts_with("Replay verified")));

    // The Config tab shows the defaults and the active home and theme.
    keys(&mut c, ":inspect config\n");
    assert_eq!(c.inspector.tab, InspectorTab::Config);
    let doc = inspector_doc(&c);
    assert!(node(&doc, "cfg-path").is_some_and(|n| n.text == "built-in defaults"));
    assert!(node(&doc, "active-keymap").is_some_and(|n| n.text.contains("Helix")));
    assert!(node(&doc, "active-theme").is_some_and(|n| n.text.contains("Zeile Dark")));

    // The palette and the top-bar button toggle it.
    c.command(UiCommand::OpenInspector);
    assert!(!c.inspector_open());
    assert!(c.sidebar().is_empty());
    c.command(UiCommand::OpenInspector);
    assert!(c.inspector_open());
    // Unknown actions report instead of panicking.
    inspector_action(&mut c, "inspector:nope");
    assert_eq!(c.ws.status().map(|s| s.severity), Some(Severity::Warning));
}

#[test]
fn open_plugin_panel_shows_the_sidebar() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.switch_keymap(KeymapPreset::Doom);
    keys(&mut c, " oo");
    assert_eq!(c.sidebar_plugin.as_deref(), Some("outline"));
    assert!(!c.sidebar().is_empty());
}

#[test]
fn new_scenes_show_the_picker_and_the_inspector() {
    let dir = test_dir("wave2b-scenes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("themes");
    assert_eq!(c.theme_id, "catppuccin-mocha");
    assert!(matches!(c.overlay(), Some(UiOverlay::ThemePicker(_))));
    // The sheet sits beside one pane of live code, with the crate's files as tabs.
    assert_eq!(c.ws.layout().panes().len(), 1);
    assert_eq!(c.tabs(c.ws.active_pane_id()).len(), 3);
    c.apply_scene("inspector");
    assert_eq!(
        c.theme_id, "zeile-dark",
        "scenes start from the configured theme"
    );
    assert!(c.inspector_open());
    assert!(c.plugins.record_all_runs());
    assert!(!c.ws.key_trace().is_empty());
    assert!(
        matches!(&c.inspector.verify, Some((_, Ok(m))) if m.starts_with("Replay verified")),
        "{:?}",
        c.inspector.verify
    );
}

#[test]
fn emacs_git_buffer_keys_reach_the_plugin_instead_of_inserting() {
    if !git_available() {
        eprintln!("git not found; skipping");
        return;
    }
    let (dir, file) = workspace();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("notes.txt"), "todo\n").unwrap();

    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.switch_keymap(KeymapPreset::Emacs);
    assert_eq!(c.ws.mode(), Mode::Insert, "Emacs rests in Insert mode");

    // `C-x g` opens the git status buffer.
    ctrl(&mut c, 'x');
    keys(&mut c, "g");
    let buffer = c
        .plugin_buffer("git_status")
        .expect("C-x g opens git status");
    assert!(matches!(
        c.ws.active_buffer(),
        Some(BufferKind::Generated(_))
    ));
    let line_of = |c: &Controller, needle: &str| {
        c.ws.buffer(buffer)
            .and_then(BufferKind::text)
            .and_then(|t| t.to_string().lines().position(|l| l.contains(needle)))
    };
    wait_for(&mut c, "untracked entry", |c| {
        line_of(c, "notes.txt").is_some()
    });
    let line = line_of(&c, "notes.txt").unwrap();
    c.goto(line, 0);
    assert_eq!(c.ws.mode(), Mode::Insert);

    // `s` stages the entry instead of failing as typed text in a read-only buffer.
    keys(&mut c, "s");
    assert!(
        !status_text(&c).contains("read-only"),
        "{}",
        status_text(&c)
    );
    wait_for(&mut c, "staged entry", |c| {
        c.git_status
            .iter()
            .any(|e| e.path == "notes.txt" && e.staged)
    });

    // Pending chords still reach the keymap first: `C-x C-f` opens the file picker.
    ctrl(&mut c, 'x');
    ctrl(&mut c, 'f');
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Go to anything"));
}

#[test]
fn ctrl_g_cancels_overlays_and_reverts_the_theme_preview() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    let start = c.theme();

    for open in [
        UiCommand::OpenFilePicker,
        UiCommand::OpenCommandPalette,
        UiCommand::OpenBufferPicker,
        UiCommand::OpenKeymapPicker,
        UiCommand::OpenGlobalSearch,
    ] {
        c.command(open.clone());
        assert!(c.overlay().is_some(), "{open:?} opens");
        ctrl(&mut c, 'g');
        assert!(c.overlay().is_none(), "C-g closes {open:?}");
    }

    // The theme picker's live preview reverts to the committed theme.
    keys(&mut c, " tt");
    press(&mut c, LogicalKey::Down);
    press(&mut c, LogicalKey::Down);
    assert_eq!(c.theme_id, "catppuccin-mocha");
    ctrl(&mut c, 'g');
    assert!(c.overlay().is_none());
    assert_eq!(c.theme_id, "zeile-dark");
    assert_eq!(c.theme(), start);

    // In Emacs, `C-x C-f` then `C-g` is the everyday way out.
    c.switch_keymap(KeymapPreset::Emacs);
    ctrl(&mut c, 'x');
    ctrl(&mut c, 'f');
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(_))));
    ctrl(&mut c, 'g');
    assert!(c.overlay().is_none());
}

#[test]
fn explicit_user_bindings_override_the_keymap_home() {
    let (dir, file) = workspace();
    let config = dir.join("config.mr");
    std::fs::write(
        &config,
        r#"import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        keymap: "doom",
        keybindings: ["space f": "file_picker"],
    )
}
"#,
    )
    .unwrap();
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    assert!(c.config.has_user_config());
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Doom);
    assert_eq!(c.keymap_overrides, 1);
    // `space f` is now the file picker itself, not Doom's file prefix.
    keys(&mut c, " f");
    assert!(
        matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Go to anything"),
        "{:?}",
        c.overlay()
    );
}

#[test]
fn reloading_config_closes_the_theme_picker_without_restoring_a_stale_theme() {
    let (dir, file) = workspace();
    let config = dir.join("config.mr");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    assert_eq!(c.theme_id, "zeile-dark");

    // Preview Zeile Light, then the config changes underneath the picker.
    keys(&mut c, " tt");
    press(&mut c, LogicalKey::Down);
    assert_eq!(c.theme_id, "zeile-light");
    std::fs::write(
        &config,
        r#"import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(theme: "catppuccin-mocha")
}
"#,
    )
    .unwrap();
    c.command(UiCommand::ReloadConfig);
    assert!(c.overlay().is_none(), "the picker closes on reload");
    assert_eq!(c.theme_id, "catppuccin-mocha");
    // Esc no longer has a picker to revert: the reloaded theme stays.
    press(&mut c, LogicalKey::Escape);
    c.command(UiCommand::OverlayClose);
    assert_eq!(c.theme_id, "catppuccin-mocha");
}

#[test]
fn picked_theme_and_keymap_survive_a_restart_until_config_reloads() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    c.drop_empty_scratch();

    c.command(UiCommand::OpenThemePicker);
    keys(&mut c, "latte\n");
    assert_eq!(c.theme_id, "catppuccin-latte");
    keys(&mut c, " tk2");
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Neovim);

    let session = c.capture_session();
    assert_eq!(session.theme.as_deref(), Some("catppuccin-latte"));
    assert_eq!(session.keymap.as_deref(), Some("neovim"));
    let session_path = dir.join("state/session.json");
    session.save(&session_path).unwrap();

    // A fresh start restores both picks.
    let mut restored = Controller::new(ControllerOptions {
        session_path: Some(session_path.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    assert_eq!(restored.theme_id, "zeile-dark");
    assert_eq!(restored.restore_session(), 1);
    assert_eq!(restored.theme_id, "catppuccin-latte");
    assert_eq!(restored.ws.keymap().preset(), KeymapPreset::Neovim);

    // Preferences alone come back when files are named on the command line.
    let mut named = Controller::new(ControllerOptions {
        session_path: Some(session_path),
        ..ControllerOptions::isolated(&dir)
    });
    named.restore_preferences();
    assert_eq!(named.theme_id, "catppuccin-latte");

    // An explicit config reload makes the config the source of truth again.
    restored.reload_config();
    assert_eq!(restored.theme_id, "zeile-dark");
    assert_eq!(restored.ws.keymap().preset(), KeymapPreset::Helix);
    let after = restored.capture_session();
    assert_eq!((after.theme, after.keymap), (None, None));
}

// ----- Notes, Org, graph, and zen (v0.3 wave 3B) ----------------------------------------

const PLAN_ORG: &str = "#+TITLE: Plan\n* TODO [#A] Ship org mode\n* Groceries [1/3]\n- [X] milk\n- [ ] eggs\n- [ ] flour\n** Nested\n   body\n";

/// Runs a command the core hands to the host, as if its key had been pressed.
fn host(c: &mut Controller, command: CommandId) {
    let pane = c.ws.active_pane();
    let req = zeile_core::HostRequest {
        command,
        pane_id: pane.id,
        buffer_id: pane.buffer_id,
        revision: Revision(0),
        cursor: None,
    };
    c.handle_host(&req);
}

/// A vault with an Org plan and three linked notes, with the plan open.
fn notes_workspace(name: &str) -> (Controller, PathBuf, zeile_core::BufferId) {
    let dir = test_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plan.org"), PLAN_ORG).unwrap();
    std::fs::write(
        dir.join("index.md"),
        "# Index\n\nSee [[ideas]] and [[todo|the list]].\n",
    )
    .unwrap();
    std::fs::write(dir.join("ideas.md"), "# Ideas\n\nBack to [[index]].\n").unwrap();
    std::fs::write(dir.join("todo.md"), "# Todo\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_path(&dir.join("plan.org")).unwrap();
    (c, dir, id)
}

#[test]
fn org_todo_cycles_through_the_plugin_in_one_undo_step() {
    let (mut c, _dir, id) = notes_workspace("org-cycle");
    c.caret_at("Ship org");
    host(&mut c, CommandId::OrgCycleTodo);
    assert!(
        text_of(&c, id).contains("* IN-PROGRESS [#A] Ship org mode"),
        "{}\n{:?}",
        text_of(&c, id),
        c.ws.status()
    );
    keys(&mut c, "u");
    assert_eq!(text_of(&c, id), PLAN_ORG, "one undo step reverts the cycle");
}

#[test]
fn org_checkbox_toggle_updates_the_cookie_and_headings_promote_and_demote() {
    let (mut c, _dir, id) = notes_workspace("org-check");
    c.caret_at("eggs");
    host(&mut c, CommandId::OrgToggleCheckbox);
    let text = text_of(&c, id);
    assert!(text.contains("- [X] eggs"), "{text}");
    assert!(text.contains("* Groceries [2/3]"), "{text}");

    c.caret_at("Nested");
    host(&mut c, CommandId::OrgDemote);
    assert!(
        text_of(&c, id).contains("\n*** Nested"),
        "{}",
        text_of(&c, id)
    );
    c.caret_at("Nested");
    host(&mut c, CommandId::OrgPromote);
    host(&mut c, CommandId::OrgPromote);
    assert!(
        text_of(&c, id).contains("\n* Nested"),
        "{}",
        text_of(&c, id)
    );
}

#[test]
fn tab_folds_a_subtree_and_shift_tab_cycles_global_visibility() {
    let (mut c, _dir, _id) = notes_workspace("org-fold");
    c.caret_at("Groceries");
    keys(&mut c, "\u{1b}");
    c.handle_key(KeyInput::new(LogicalKey::Tab));
    let folds = c.ws.active_pane().folds.clone();
    assert!(
        matches!(folds.as_slice(), [(2, end)] if *end >= 7),
        "the Groceries subtree folds: {folds:?}"
    );
    c.handle_key(KeyInput::new(LogicalKey::Tab));
    assert!(c.ws.active_pane().folds.is_empty(), "tab again unfolds");

    // Overview, then contents, then everything again.
    host(&mut c, CommandId::CycleGlobalFolds);
    let overview = c.ws.active_pane().folds.clone();
    assert!(
        overview.iter().any(|&(start, _)| start == 2),
        "{overview:?}"
    );
    host(&mut c, CommandId::CycleGlobalFolds);
    let contents = c.ws.active_pane().folds.clone();
    assert_ne!(contents, overview);
    host(&mut c, CommandId::CycleGlobalFolds);
    assert!(c.ws.active_pane().folds.is_empty());
}

#[test]
fn follow_link_opens_the_wikilink_target_note() {
    let (mut c, dir, _id) = notes_workspace("wikilink");
    let index = c.open_path(&dir.join("index.md")).unwrap();
    assert_eq!(c.ws.active_buffer_id(), index);
    c.caret_at("ideas]]");
    host(&mut c, CommandId::FollowLink);
    let ideas = c
        .buffer_for_path(&dir.join("ideas.md"))
        .expect("ideas.md opened");
    assert_eq!(c.ws.active_buffer_id(), ideas);

    // An aliased link resolves by its target, not its label.
    c.show_text_buffer(index);
    c.caret_at("todo|");
    host(&mut c, CommandId::FollowLink);
    let todo = c
        .buffer_for_path(&dir.join("todo.md"))
        .expect("todo.md opened");
    assert_eq!(c.ws.active_buffer_id(), todo);
}

#[test]
fn follow_link_never_leaves_the_workspace() {
    let (mut c, dir, _id) = notes_workspace("link-escape");
    let outside = test_dir("link-escape-outside");
    std::fs::write(outside.join("secret.md"), "# Secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.md"), dir.join("leak.md")).unwrap();
    std::fs::write(
        dir.join("escape.md"),
        "# Escape\n\n[[/etc/passwd]]\n[[../../etc/passwd]]\n[[leak]]\n[x](..%2F..%2Fetc%2Fpasswd)\n",
    )
    .unwrap();
    let escape = c.open_path(&dir.join("escape.md")).unwrap();
    let buffers = c.ws.buffers().count();
    let mut needles = vec!["/etc/passwd]]", "../../etc/passwd]]", "..%2F"];
    if cfg!(unix) {
        needles.push("leak]]");
    }
    for needle in needles {
        c.show_text_buffer(escape);
        c.caret_at(needle);
        host(&mut c, CommandId::FollowLink);
        assert_eq!(c.ws.active_buffer_id(), escape, "{needle} stays put");
        assert_eq!(c.ws.buffers().count(), buffers, "{needle} opened nothing");
        assert!(
            status_text(&c).contains("leaves the workspace"),
            "{needle}: {:?}",
            c.ws.status()
        );
    }
    assert!(c.buffer_for_path(Path::new("/etc/passwd")).is_none());
}

#[test]
fn follow_link_resolves_relative_to_the_source_note_and_jumps_to_headings() {
    let (mut c, dir, _id) = notes_workspace("link-relative");
    std::fs::create_dir_all(dir.join("notes/sub dir")).unwrap();
    std::fs::write(dir.join("b.md"), "# Root B\n").unwrap();
    std::fs::write(
        dir.join("notes/b.md"),
        "# Notes B\n\nintro\n\n## Deep Dive\n\nbody\n",
    )
    .unwrap();
    std::fs::write(dir.join("notes/sub dir/c.md"), "# C\n").unwrap();
    std::fs::write(
        dir.join("notes/a.md"),
        "# A\n\n[B](./b.md)\n[up](../index.md)\n[C](sub%20dir/c.md)\n[[b#Deep Dive]]\n[dive](b.md#deep-dive)\n",
    )
    .unwrap();
    let a = c.open_path(&dir.join("notes/a.md")).unwrap();
    let follow = |c: &mut Controller, needle: &str| {
        c.show_text_buffer(a);
        c.caret_at(needle);
        host(c, CommandId::FollowLink);
    };

    follow(&mut c, "[B]");
    let notes_b = c
        .buffer_for_path(&dir.join("notes/b.md"))
        .expect("notes/b.md");
    assert_eq!(c.ws.active_buffer_id(), notes_b, "{:?}", c.ws.status());
    assert!(
        c.buffer_for_path(&dir.join("b.md")).is_none(),
        "not the root b.md"
    );

    follow(&mut c, "[up]");
    let index = c.buffer_for_path(&dir.join("index.md")).expect("index.md");
    assert_eq!(c.ws.active_buffer_id(), index);

    follow(&mut c, "[C]");
    let sub = c
        .buffer_for_path(&dir.join("notes/sub dir/c.md"))
        .expect("percent-decoded path");
    assert_eq!(c.ws.active_buffer_id(), sub);

    for needle in ["[[b#", "[dive]"] {
        follow(&mut c, needle);
        assert_eq!(c.ws.active_buffer_id(), notes_b, "{needle}");
        assert_eq!(c.cursor_line(notes_b), 4, "{needle} lands on the heading");
    }
}

#[test]
fn a_plugin_opening_a_missing_source_file_does_not_invent_a_note() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let main = c.open_path(&file).unwrap();
    let buffers = c.ws.buffers().count();
    let mut visit = Action::new("visit");
    visit.text_arg = "src/foo.rs".to_owned();
    c.plugin_action("git_status", visit);
    assert_eq!(c.ws.buffers().count(), buffers, "no `# foo` scratch buffer");
    assert_eq!(c.ws.active_buffer_id(), main);
    assert_eq!(status_text(&c), "File not found: src/foo.rs");

    // A note path from another plugin still opens as a new note.
    let mut visit = Action::new("visit");
    visit.text_arg = "drafts.md".to_owned();
    c.plugin_action("git_status", visit);
    assert_eq!(c.ws.buffers().count(), buffers + 1, "{:?}", c.ws.status());
}

#[test]
fn the_graph_pane_opens_and_a_node_click_opens_its_note() {
    let (mut c, dir, _id) = notes_workspace("graph");
    let index = c.open_path(&dir.join("index.md")).unwrap();
    wait_for(&mut c, "the vault scan", |c| {
        c.knowledge()
            .graph
            .nodes
            .iter()
            .any(|n| n.rel_path == "ideas.md")
    });
    host(&mut c, CommandId::OpenVaultGraph);
    let graph = c.graph_buffer().expect("graph buffer");
    assert!(c.graph_pane().is_some(), "the graph shows in a pane");
    assert_eq!(
        c.ws.active_buffer_id(),
        index,
        "the text pane keeps the focus"
    );
    let doc = c.panel_document(graph).expect("graph document");
    assert!(
        doc.graph_nodes.iter().any(|n| n.id == "ideas.md"),
        "{:?}",
        doc.graph_nodes
    );

    // Clicking a node is a plugin action the vault plugin turns into an open.
    c.plugin_action("vault_graph", Action::new("vault:open:ideas.md"));
    let ideas = c
        .buffer_for_path(&dir.join("ideas.md"))
        .expect("ideas.md opened");
    assert_eq!(c.ws.active_buffer_id(), ideas, "{:?}", c.ws.status());

    // The toggle closes the pane again.
    host(&mut c, CommandId::OpenVaultGraph);
    assert!(c.graph_pane().is_none());
}

#[test]
fn zen_hides_the_chrome_and_restores_the_sidebar() {
    let (mut c, _dir, _id) = notes_workspace("zen");
    c.show_sidebar("outline");
    host(&mut c, CommandId::ToggleZenMode);
    assert!(c.chrome().zen_mode);
    assert!(c.sidebar().is_empty(), "zen hides the sidebar");
    host(&mut c, CommandId::ToggleZenMode);
    assert!(!c.chrome().zen_mode);
    assert!(c.sidebar().iter().any(|p| p.plugin == "outline"));

    host(&mut c, CommandId::ToggleMinimalMode);
    assert!(c.chrome().minimal_mode);
}

#[test]
fn zen_stays_quiet_names_its_keys_and_yields_to_panels() {
    let (mut c, _dir, _id) = notes_workspace("zen-quiet");
    host(&mut c, CommandId::ToggleZenMode);
    assert!(c.chrome().zen_mode);
    assert!(
        c.ws.status().is_none(),
        "no sticky status pill on the quiet page"
    );
    assert_eq!(c.chrome().zen_hint, "space z");

    // Opening the graph or a sidebar panel leaves zen so it is visible.
    host(&mut c, CommandId::OpenVaultGraph);
    assert!(!c.chrome().zen_mode, "the graph leaves zen");
    assert!(c.graph_pane().is_some());
    host(&mut c, CommandId::OpenVaultGraph);
    for open in [
        |c: &mut Controller| c.show_sidebar("outline"),
        |c: &mut Controller| c.open_inspector(None),
        |c: &mut Controller| c.open_org_agenda(),
    ] {
        host(&mut c, CommandId::ToggleZenMode);
        assert!(c.chrome().zen_mode);
        open(&mut c);
        assert!(!c.chrome().zen_mode, "{:?}", c.sidebar_plugin);
        assert!(c.sidebar_plugin.is_some());
    }

    c.switch_keymap(KeymapPreset::Emacs);
    assert_eq!(c.chrome().zen_hint, "C-c z");
}

#[test]
fn note_commands_run_from_the_command_line() {
    let (mut c, _dir, _id) = notes_workspace("note-cmdline");
    for name in ["zen", "minimal", "graph", "agenda"] {
        assert!(
            matches!(
                c.ws.execute_command_line(name),
                zeile_core::CommandOutcome::Host(_)
            ),
            "{name} reaches the host"
        );
    }
    keys(&mut c, ":zen\n");
    assert!(c.chrome().zen_mode, "{:?}", c.ws.status());
    keys(&mut c, ":zen\n");
    keys(&mut c, ":graph\n");
    assert!(c.graph_pane().is_some(), "{:?}", c.ws.status());
    keys(&mut c, ":agenda\n");
    assert!(c.plugin_buffer("org_mode").is_some(), "{:?}", c.ws.status());
}

// ----- Wave 4B: studio features through their Morrow plugins ---------------------------

/// Sends a panel action to a plugin, as a click on its sidebar would.
fn studio_action(c: &mut Controller, plugin: &str, name: &str, text: &str) {
    c.command(UiCommand::PluginAction {
        plugin: plugin.into(),
        action: Action::new(name).with_text(text),
    });
}

fn sidebar_doc(c: &Controller, plugin: &str) -> UiDocument {
    let panel = c
        .sidebar()
        .iter()
        .find(|p| p.plugin == plugin)
        .unwrap_or_else(|| panic!("{plugin} in the sidebar: {:?}", c.ws.status()));
    panel.document.validate().expect("valid plugin document");
    panel.document.clone()
}

/// Every node's text and detail, for "the panel shows X" checks.
fn doc_text(doc: &UiDocument) -> String {
    doc.nodes
        .iter()
        .flat_map(|n| [n.text.as_str(), n.detail.as_str()])
        .collect::<Vec<_>>()
        .join("\n")
}

fn config_file(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("config.mr");
    std::fs::write(
        &path,
        format!("import editor\n\npub fn config() -> editor.EditorConfig {{\n    editor.EditorConfig({body})\n}}\n"),
    )
    .unwrap();
    path
}

fn omarchy(name: &str, bg: &str) -> zeile_services::OmarchyTheme {
    zeile_services::parse_omarchy_colors_toml(
        name,
        &format!("background = \"{bg}\"\nforeground = \"#c0caf5\"\naccent = \"#7aa2f7\"\n"),
    )
    .expect("valid colors.toml")
}

#[test]
fn omarchy_registers_as_a_theme_and_follows_the_config() {
    let (dir, file) = workspace();
    let config = config_file(&dir, "theme: \"omarchy\"");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    // Without Omarchy, `theme: "omarchy"` falls back to Zeile Dark.
    assert_eq!(c.theme_id, "zeile-dark");
    assert!(c.themes.get("omarchy").is_none());

    // Detected: registered in its own family and applied.
    c.set_omarchy_theme(Some(omarchy("tokyo-night", "#1a1b26")));
    let p = c.themes.get("omarchy").expect("registered");
    assert_eq!(p.name, "Omarchy (Tokyo Night)");
    assert_eq!(p.family, "Omarchy");
    assert_eq!(c.theme_id, "omarchy");
    assert_eq!(c.theme().bg, 0x1a1b26);
    assert_eq!(c.chrome().theme_name, "Omarchy (Tokyo Night)");

    // A system theme switch (new generation) repaints live.
    c.set_omarchy_theme(Some(omarchy("gruvbox", "#282828")));
    assert_eq!(c.theme().bg, 0x282828);
    assert_eq!(c.chrome().theme_name, "Omarchy (Gruvbox)");

    // Omarchy going away falls back again.
    c.set_omarchy_theme(None);
    assert_eq!(c.theme_id, "zeile-dark");

    // `auto` picks Omarchy when present.
    let auto = config_file(&dir, "theme: \"auto\"");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(auto),
        ..ControllerOptions::isolated(&dir)
    });
    assert_eq!(c.theme_id, "zeile-dark");
    c.set_omarchy_theme(Some(omarchy("nord", "#2e3440")));
    assert_eq!(c.theme_id, "omarchy");

    // Another configured theme stays; Omarchy is still selectable by name.
    let fixed = config_file(&dir, "theme: \"tokyo-night\"");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(fixed),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    c.set_omarchy_theme(Some(omarchy("nord", "#2e3440")));
    assert_eq!(c.theme_id, "tokyo-night");
    keys(&mut c, ":theme omarchy\n");
    assert_eq!(c.theme_id, "omarchy");
}

#[test]
fn stats_record_edits_saves_and_time_and_wrapped_renders_each_period() {
    let (dir, file) = workspace();
    let db = dir.join("data").join("stats.db");
    let mut c = Controller::new(ControllerOptions {
        stats_path: Some(db.clone()),
        ..ControllerOptions::isolated(&dir)
    });
    c.open_path(&file).unwrap();
    keys(&mut c, "ofirst\nsecond\nthird\u{1b}");
    keys(&mut c, ":w\n");
    c.poll(61.0);
    c.poll(122.0);
    assert!(db.is_file(), "stats live on disk");
    let report = c
        .studio
        .stats
        .as_ref()
        .expect("store")
        .wrapped(zeile_services::StatsPeriod::Week)
        .unwrap();
    assert!(report.total_lines_added >= 3, "{report:?}");
    assert!(report.total_saves >= 1, "{report:?}");
    assert!(report.total_active_mins >= 1, "heartbeat: {report:?}");
    assert_eq!(report.top_languages[0].name, "Rust");
    let project = dir.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(report.top_projects[0].name, project);

    // wrapped.mr reads `editor.stats_json` per period.
    let now = i64::try_from(crate::studio::now_ms()).unwrap();
    crate::scenes::seed_stats(c.studio.stats.as_ref().unwrap(), now);
    c.studio.invalidate_stats();
    c.show_sidebar("wrapped");
    studio_action(&mut c, "wrapped", "wrap:period:week", "");
    let week = sidebar_doc(&c, "wrapped");
    let hero = node(&week, "wrap.hero").expect("hero");
    assert_eq!(hero.kind, NodeKind::HeroCard);
    assert_eq!(hero.text, "Your Week Wrapped");
    assert!(week.nodes.iter().any(|n| n.kind == NodeKind::Sparkline));
    studio_action(&mut c, "wrapped", "wrap:period:year", "");
    let year = sidebar_doc(&c, "wrapped");
    let year_hero = node(&year, "wrap.hero").expect("hero");
    assert_eq!(year_hero.text, "Your Year Wrapped");
    assert_ne!(
        year_hero.detail, hero.detail,
        "a year holds more than a week"
    );
    assert!(doc_text(&year).contains("Rust"));
    assert!(
        c.studio
            .stats
            .as_ref()
            .unwrap()
            .wrapped(zeile_services::StatsPeriod::Week)
            .unwrap()
            .total_plugin_runs
            > 0,
        "plugin runs are recorded"
    );
}

#[test]
fn agent_studio_follows_external_edits_starts_and_focuses_tasks() {
    let (dir, file) = workspace();
    let config = config_file(&test_dir("agent-config"), "agent_command: [\"echo\"]");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config),
        ..ControllerOptions::isolated(&dir)
    });
    let id = c.open_path(&file).unwrap();
    c.show_sidebar("agent_studio");
    assert!(c.agent_follow().is_none());

    studio_action(&mut c, "agent_studio", "agent:toggle_follow", "");
    assert!(c.studio.agent.follow_enabled);
    assert!(c.agent_follow().is_some(), "the HUD shows while following");
    assert!(c.chrome().agent_following);

    // An external edit (an agent writing the file) jumps to and highlights the change.
    let old = std::fs::read_to_string(&file).unwrap();
    let mut lines: Vec<&str> = old.lines().collect();
    lines.splice(5..5, ["// agent: one", "// agent: two", "// agent: three"]);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, lines.join("\n") + "\n").unwrap();
    c.on_file_changed(&file, zeile_services::WatchEventKind::Modified);
    let banner = c.agent_follow().expect("still following").clone();
    assert_eq!(banner.highlighted_lines.len(), 3, "{banner:?}");
    let first = banner.highlighted_lines[0];
    assert_eq!(c.cursor_line(id), first, "the cursor jumps to the edit");
    let text = text_of(&c, id);
    assert_eq!(text.lines().nth(first), Some("// agent: one"));
    assert!(banner.highlights(id, first + 2));
    let task = &c.studio.agent.tasks[0];
    assert_eq!(task.title, "External edits");
    assert_eq!(task.recent_edits[0].path, "src/main.rs");
    assert_eq!(task.recent_edits[0].added, 3);
    assert!(banner.summary.starts_with("+3 -0"), "{}", banner.summary);
    assert!(doc_text(&sidebar_doc(&c, "agent_studio")).contains("External edits"));

    // A new file the agent creates opens.
    let fresh = dir.join("src/fresh.rs");
    std::fs::write(&fresh, "pub fn fresh() {}\n").unwrap();
    c.on_file_changed(&fresh, zeile_services::WatchEventKind::Created);
    assert!(c.buffer_for_path(&fresh).is_some());

    // New task: the plugin asks the host for text, the host runs it.
    studio_action(&mut c, "agent_studio", "agent:new_task", "");
    assert!(
        matches!(c.overlay(), Some(UiOverlay::Prompt(_))),
        "{:?}",
        c.overlay()
    );
    keys(&mut c, "zeile-agent-ok\n");
    let task_id = c.studio.agent.active_task_id.clone();
    assert_ne!(task_id, c.studio.agent.tasks.last().unwrap().id);
    wait_for(&mut c, "the agent task to finish", |c| {
        c.studio
            .agent
            .tasks
            .iter()
            .any(|t| t.id == task_id && t.status == "done")
    });
    let run = c
        .studio
        .agent
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .unwrap();
    assert!(
        run.log.iter().any(|l| l.trim() == "zeile-agent-ok"),
        "the agent's own output streams into the log: {:?}",
        run.log
    );
    assert_eq!(run.agent, "echo");

    // Focus switches the active task (and its project, here the same one).
    let external = c
        .studio
        .agent
        .tasks
        .iter()
        .find(|t| t.title == "External edits")
        .unwrap()
        .id
        .clone();
    studio_action(&mut c, "agent_studio", "agent:focus", &external);
    assert_eq!(c.studio.agent.active_task_id, external);
    assert_eq!(c.agent_follow().unwrap().task_title, "External edits");

    // Pausing hides the HUD and stops jumping.
    studio_action(&mut c, "agent_studio", "agent:toggle_follow", "");
    assert!(!c.studio.agent.follow_enabled);
    assert!(c.agent_follow().is_none());
    let line = c.cursor_line(id);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "fn moved() {}\n".repeat(3)).unwrap();
    c.on_file_changed(&file, zeile_services::WatchEventKind::Modified);
    assert!(c.agent_follow().is_none());
    assert!(c.cursor_line(id) <= line);
}

#[test]
fn projects_plugin_switches_the_workspace_and_refuses_with_unsaved_changes() {
    let base = test_dir("projects");
    let (alpha, beta) = (base.join("alpha"), base.join("beta"));
    for p in [&alpha, &beta] {
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::write(p.join("src/main.rs"), SAMPLE_RUST).unwrap();
    }
    let mut c = Controller::new(ControllerOptions::isolated(&alpha));
    c.open_path(&alpha.join("src/main.rs")).unwrap();
    c.studio.recent_roots.push(beta.clone());
    host(&mut c, CommandId::OpenProjects);
    let names: Vec<(String, bool)> = c
        .studio
        .projects
        .iter()
        .map(|p| (p.name.clone(), p.active))
        .collect();
    assert!(names.contains(&("alpha".into(), true)), "{names:?}");
    assert!(names.contains(&("beta".into(), false)), "{names:?}");
    assert!(doc_text(&sidebar_doc(&c, "projects")).contains("beta"));

    let beta_path = beta.canonicalize().unwrap();
    keys(&mut c, "ix\u{1b}");
    studio_action(
        &mut c,
        "projects",
        "proj:switch",
        &beta_path.display().to_string(),
    );
    assert_eq!(c.root.file_name().unwrap(), "alpha", "dirty buffers block");

    keys(&mut c, ":w\n");
    let short = format!("written {} (", Path::new("src/main.rs").display());
    assert!(status_text(&c).starts_with(&short), "{}", status_text(&c));
    studio_action(
        &mut c,
        "projects",
        "proj:switch",
        &beta_path.display().to_string(),
    );
    assert_eq!(c.root, beta_path);
    assert!(c.studio.recent_roots[0].ends_with("alpha"));
    assert!(
        c.studio
            .projects
            .iter()
            .any(|p| p.name == "beta" && p.active)
    );
    assert!(status_text(&c).contains("beta"), "{}", status_text(&c));

    c.open_path(&beta_path.join("src/main.rs")).unwrap();
    keys(&mut c, "ix\u{1b}:w\n");
    assert!(status_text(&c).starts_with(&short), "{}", status_text(&c));
}

fn git_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "init"]);
}

#[test]
fn plugin_manager_installs_toggles_and_removes_from_a_local_git_repo() {
    if !git_available() {
        return;
    }
    let base = test_dir("plugin-manager");
    let repo = base.join("word-tally");
    zeile_services::scaffold_plugin_project(&repo, "word_tally").unwrap();
    git_repo(&repo);
    let theme_repo = base.join("amber-theme");
    zeile_services::scaffold_theme_project(&theme_repo, "amber").unwrap();
    git_repo(&theme_repo);
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let plugins = base.join("config/plugins");
    let themes = base.join("config/themes");
    let opts = ControllerOptions {
        plugin_dir: Some(plugins.clone()),
        themes_dir: Some(themes.clone()),
        ..ControllerOptions::isolated(&ws)
    };
    let mut c = Controller::new(opts.clone());
    host(&mut c, CommandId::OpenPluginManager);
    assert!(c.sidebar().iter().any(|p| p.plugin == "plugin_manager"));

    // Install through the plugin's own write.
    studio_action(
        &mut c,
        "plugin_manager",
        "pm:install",
        &repo.display().to_string(),
    );
    assert!(
        c.ws.status()
            .is_some_and(|m| m.text.starts_with("Installing ")),
        "the install runs in the background: {:?}",
        c.ws.status()
    );
    wait_for(&mut c, "the install", |c| {
        !c.studio.extension_jobs_pending()
    });
    assert!(
        zeile_services::installed_plugin_entry(&plugins, "word_tally").is_some(),
        "{:?}",
        c.ws.status()
    );
    assert!(
        c.plugins.plugin("word_tally").is_some(),
        "loaded after install"
    );
    let registry = c.plugin_registry();
    let entry = registry.iter().find(|e| e.name == "word_tally").unwrap();
    assert!(!entry.builtin && entry.enabled);
    assert!(doc_text(&sidebar_doc(&c, "plugin_manager")).contains("word_tally"));
    // A new plugin asks for its capabilities first; that prompt is modal.
    assert_eq!(
        c.capability_prompt().map(|p| p.plugin.as_str()),
        Some("word_tally")
    );
    arm_prompt(&mut c);
    keys(&mut c, "a");
    assert!(c.capability_prompt().is_none());

    // A theme through the host's text prompt.
    studio_action(&mut c, "plugin_manager", "pm:install_prompt", "");
    assert!(matches!(c.overlay(), Some(UiOverlay::Prompt(_))));
    keys(&mut c, &format!("{}\n", theme_repo.display()));
    wait_for(&mut c, "the theme install", |c| {
        !c.studio.extension_jobs_pending()
    });
    assert!(c.themes.get("amber").is_some(), "{:?}", c.ws.status());

    // Disable, enable, remove.
    studio_action(&mut c, "plugin_manager", "pm:disable:word_tally", "");
    assert!(c.plugins.plugin("word_tally").is_none());
    assert!(
        !c.plugin_registry()
            .iter()
            .any(|e| e.name == "word_tally" && e.enabled)
    );
    studio_action(&mut c, "plugin_manager", "pm:enable:word_tally", "");
    assert!(c.plugins.plugin("word_tally").is_some());
    studio_action(&mut c, "plugin_manager", "pm:remove:outline", "");
    assert!(
        c.plugins.plugin("outline").is_some(),
        "built-ins cannot be removed"
    );
    studio_action(&mut c, "plugin_manager", "pm:remove:word_tally", "");
    assert!(zeile_services::installed_plugin_entry(&plugins, "word_tally").is_none());
    assert!(c.plugins.plugin("word_tally").is_none());

    // A fresh start loads an installed plugin named in config.mr from its checkout.
    zeile_services::install_extension_from_git(&repo.display().to_string(), &plugins, &themes)
        .unwrap();
    let config = config_file(&base, "plugins: [\"outline\", \"word_tally\"]");
    let c = Controller::new(ControllerOptions {
        config_path: Some(config),
        ..opts
    });
    assert!(c.plugins.plugin("word_tally").is_some());
}

// ----- headless CLI --------------------------------------------------------------------

fn cli_env(dir: &Path) -> crate::cli::CliEnv {
    let config = dir.join("config").join("zeile");
    crate::cli::CliEnv {
        cwd: dir.to_path_buf(),
        config_path: Some(config.join("config.mr")),
        plugins_dir: Some(config.join("plugins")),
        themes_dir: Some(config.join("themes")),
        stats_path: Some(dir.join("data").join("stats.db")),
        storage_dir: Some(dir.join("data/plugin-storage")),
        system: false,
    }
}

#[test]
fn cli_storage_lists_sizes_without_values_and_clears_one_store() {
    let dir = test_dir("storage-cli");
    let env = cli_env(&dir);
    let store = |name| {
        crate::plugin_storage::PluginStore::new(env.storage_dir.as_ref().unwrap(), &dir, name)
            .unwrap()
    };
    let write = zeile_plugin_host::QueuedWrite::StorageSet {
        key: "goal".into(),
        value: "private".into(),
    };
    for name in ["pulse", "other"] {
        store(name).commit(std::slice::from_ref(&write)).unwrap();
    }
    let (code, out, _) = cli(&env, &["plugin", "storage", "pulse", "--json"]);
    assert_eq!(code, 0);
    assert!(!out.contains("private"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["keys"]["goal"],
        7
    );
    assert_eq!(cli(&env, &["plugin", "storage", "pulse", "clear"]).0, 0);
    assert!(!store("pulse").path.exists());
    assert_eq!(store("other").load().unwrap()["goal"], "private");
}

fn cli(env: &crate::cli::CliEnv, args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crate::cli::run_with(env, &args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn cli_json(env: &crate::cli::CliEnv, args: &[&str]) -> serde_json::Value {
    let (code, out, err) = cli(env, args);
    assert_eq!(code, 0, "{args:?}: {err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?} JSON: {e}\n{out}"))
}

#[test]
fn cli_doctor_reports_every_check_as_json() {
    let dir = test_dir("cli-doctor");
    let env = cli_env(&dir);
    let v = cli_json(&env, &["doctor", "--json"]);
    assert_eq!(v["ok"], true);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    let checks = v["checks"].as_array().unwrap();
    let status = |name: &str| {
        checks
            .iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("check {name}"))["status"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for name in [
        "version",
        "config",
        "omarchy",
        "git",
        "repot",
        "rust-analyzer",
        "morrow",
        "ai-providers",
        "stats",
        "builtin-plugins",
        "themes",
        "user-plugins",
    ] {
        status(name);
    }
    assert_eq!(status("builtin-plugins"), "ok");
    assert_eq!(status("config"), "info", "a missing config is fine");
    assert!(!dir.join("data").exists(), "doctor creates nothing");

    // A broken config fails the doctor.
    let config = env.config_path.clone().unwrap();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "pub fn config( {").unwrap();
    let (code, out, _) = cli(&env, &["doctor"]);
    assert_eq!(code, 1);
    assert!(out.contains("✗ config"), "{out}");
}

#[test]
fn cli_init_scaffolds_plugins_themes_and_config() {
    let dir = test_dir("cli-init");
    let env = cli_env(&dir);

    for name in zeile_protocol::BUILTIN_PLUGINS
        .iter()
        .map(|(name, _)| *name)
        .chain(["inspector"])
    {
        assert!(zeile_services::is_reserved_builtin_name(name), "{name}");
        let (code, _, err) = cli(&env, &["init", "plugin", name]);
        assert_ne!(code, 0, "{name}");
        assert!(err.contains("built-in"), "{err}");
        assert!(!dir.join(name).exists());
    }
    // A plugin that compiles against the ABI, tests included.
    let v = cli_json(&env, &["init", "plugin", "word_tally", "--json"]);
    assert_eq!(v["files"].as_array().unwrap().len(), 3);
    let readme = std::fs::read_to_string(dir.join("word_tally/README.md")).unwrap();
    assert!(readme.contains("zeile plugin test src/word_tally.mr"));
    let (code, out, err) = cli(&env, &["init", "plugin", "counter"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("zeile plugin check src/counter.mr"));
    assert!(out.contains("zeile plugin test src/counter.mr"));
    let src = std::fs::read_to_string(dir.join("word_tally/src/word_tally.mr")).unwrap();
    zeile_protocol::compile_plugin(&src, true).expect("the scaffold compiles");
    let (code, _, err) = cli(&env, &["init", "plugin", "word_tally"]);
    assert_eq!(code, 1, "no overwrite: {err}");
    let (code, _, _) = cli(&env, &["init", "plugin", "Bad-Name"]);
    assert_eq!(code, 1);

    // A theme scaffolded into the themes dir shows up in `theme list`.
    let themes = env.themes_dir.clone().unwrap();
    let (code, out, err) = cli(
        &env,
        &[
            "init",
            "theme",
            "amber",
            "--dir",
            &themes.display().to_string(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("amber.mr"), "{out}");
    let v = cli_json(&env, &["theme", "list", "--json"]);
    assert_eq!(v["custom"], 1, "{v}");
    assert!(
        v["themes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "amber" && t["source"] == "custom")
    );

    // config.mr: written once, then only with --force.
    let v = cli_json(&env, &["init", "config", "--json"]);
    assert_eq!(v["overwritten"], false);
    let path = env.config_path.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        zeile_protocol::DEFAULT_CONFIG_MR
    );
    assert!(
        zeile_plugin_host::ConfigManager::load_or_default(&path)
            .last_error()
            .is_none()
    );
    let (code, _, err) = cli(&env, &["init", "config"]);
    assert_eq!(code, 1);
    assert!(err.contains("--force"), "{err}");
    let v = cli_json(&env, &["init", "config", "--force", "--json"]);
    assert_eq!(v["overwritten"], true);
}

#[test]
fn cli_theme_list_stats_projects_and_plugins() {
    let dir = test_dir("cli-query");
    let env = cli_env(&dir);

    let v = cli_json(&env, &["theme", "list", "--json"]);
    assert_eq!(v["builtin"], 42);
    assert_eq!(v["count"], 42);
    assert_eq!(v["active"], "zeile-dark");
    assert!(v["omarchy"].is_null());
    let (code, _, _) = cli(&env, &["theme", "omarchy"]);
    assert_eq!(code, 1, "no Omarchy here");

    // Stats: empty without creating a database, then a seeded one.
    let v = cli_json(&env, &["stats", "--json"]);
    assert_eq!(v["on_disk"], false);
    assert_eq!(v["active_days"], 0);
    assert!(!env.stats_path.as_ref().unwrap().exists());
    let db = env.stats_path.clone().unwrap();
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = zeile_services::StatsStore::open(&db).unwrap();
    crate::scenes::seed_stats(&store, i64::try_from(crate::studio::now_ms()).unwrap());
    drop(store);
    let week = cli_json(&env, &["stats", "week", "--json"]);
    let year = cli_json(&env, &["stats", "year", "--json"]);
    assert_eq!(week["on_disk"], true);
    assert_eq!(week["period"], "week");
    assert!(week["active_days"].as_u64().unwrap() > 0);
    assert!(year["total_active_mins"].as_u64() > week["total_active_mins"].as_u64());
    let (code, out, _) = cli(&env, &["stats", "month"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("Zeile Wrapped · This month"), "{out}");
    let (code, _, err) = cli(&env, &["stats", "fortnight"]);
    assert_eq!(code, 2, "{err}");

    let v = cli_json(&env, &["projects", "--json"]);
    assert!(v["count"].as_u64().unwrap() >= 1);
    assert_eq!(v["projects"][0]["active"], true);

    let v = cli_json(&env, &["plugin", "list", "--json"]);
    let exts = v["extensions"].as_array().unwrap();
    assert!(
        exts.iter()
            .any(|e| e["name"] == "agent_studio" && e["builtin"] == true)
    );
    let (code, _, err) = cli(&env, &["plugin", "remove", "outline"]);
    assert_eq!(code, 1, "{err}");

    if git_available() {
        let repo = dir.join("word-tally");
        zeile_services::scaffold_plugin_project(&repo, "word_tally").unwrap();
        git_repo(&repo);
        let v = cli_json(&env, &["plugin", "install", "word-tally", "--json"]);
        assert_eq!(v["installed"]["name"], "word_tally");
        let v = cli_json(&env, &["plugin", "list", "--json"]);
        let entry = v["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == "word_tally")
            .cloned()
            .expect("listed");
        assert_eq!(entry["builtin"], false);
        assert_eq!(entry["enabled"], false, "not yet in config.mr");
        cli_json(&env, &["plugin", "remove", "word_tally", "--json"]);
        let v = cli_json(&env, &["plugin", "list", "--json"]);
        assert!(
            !v["extensions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "word_tally")
        );
    }

    let (code, _, err) = cli(&env, &["plugin", "frobnicate"]);
    assert_eq!(code, 2, "{err}");
}

// ----- agent tasks, terminal cwd, and stats baselines ---------------------------------

/// A controller on a fresh workspace whose config sets `agent_command` to `argv`.
fn agent_controller(name: &str, argv: &str) -> (PathBuf, Controller) {
    let (dir, _) = workspace();
    let config = config_file(&test_dir(name), &format!("agent_command: {argv}"));
    let c = Controller::new(ControllerOptions {
        config_path: Some(config),
        ..ControllerOptions::isolated(&dir)
    });
    (dir, c)
}

fn task_done(c: &Controller, id: &str) -> bool {
    c.studio
        .agent
        .tasks
        .iter()
        .any(|t| t.id == id && t.status != "running" && t.status != "queued")
        && !c.studio.agent_run_tracked(id)
}

fn task_log(c: &Controller, id: &str) -> Vec<String> {
    c.studio
        .agent
        .tasks
        .iter()
        .find(|t| t.id == id)
        .map(|t| t.log.clone())
        .unwrap_or_default()
}

#[test]
fn agent_tasks_refuse_without_an_agent_command() {
    let (dir, _) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let err = c
        .agent_control("new_task", "", "touch should_not_exist")
        .unwrap_err();
    assert_eq!(err, crate::studio::AGENT_COMMAND_HINT);
    assert!(c.studio.agent.tasks.is_empty(), "no task starts");
    std::thread::sleep(Duration::from_millis(100));
    assert!(!dir.join("should_not_exist").exists(), "no shell ran");

    // A blank program is no better than none.
    let (dir, mut c) = agent_controller("agent-blank", "[\"  \", \"-p\"]");
    assert!(c.agent_control("new_task", "", "hi").is_err());
    assert!(c.studio.agent.tasks.is_empty());
    assert!(!dir.join("hi").exists());
}

#[test]
fn agent_prompts_pass_as_one_argument_without_a_shell() {
    let (dir, mut c) = agent_controller("agent-argv", "[\"printf\", \"%s\\\\n\"]");
    c.agent_control("new_task", "", "hello > should_not_create; touch pwned")
        .unwrap();
    let id = c.studio.agent.active_task_id.clone();
    wait_for(&mut c, "the agent task to finish", |c| task_done(c, &id));
    let log = task_log(&c, &id);
    assert!(
        log.iter()
            .any(|l| l.trim() == "hello > should_not_create; touch pwned"),
        "printf received the prompt verbatim: {log:?}"
    );
    assert!(!dir.join("should_not_create").exists(), "no redirection");
    assert!(!dir.join("pwned").exists(), "no command chaining");
    let task = c.studio.agent.tasks.iter().find(|t| t.id == id).unwrap();
    assert_eq!(task.status, "done");
    assert_eq!(task.agent, "printf");
}

#[test]
fn agent_retry_runs_the_full_prompt_not_the_title() {
    let (_, mut c) = agent_controller("agent-retry", "[\"echo\"]");
    let prompt = format!("refactor {} end-of-prompt", "the config parser ".repeat(8));
    assert!(prompt.chars().count() > 80);
    c.agent_control("new_task", "", &prompt).unwrap();
    let first = c.studio.agent.active_task_id.clone();
    wait_for(&mut c, "the first run", |c| task_done(c, &first));
    let title = &c.studio.agent.tasks[0].title;
    assert_eq!(title.chars().count(), 80, "titles stay short");

    c.agent_control("retry", &first, "").unwrap();
    let second = c.studio.agent.active_task_id.clone();
    assert_ne!(first, second);
    assert_eq!(c.studio.agent_prompt(&second), Some(prompt.trim()));
    wait_for(&mut c, "the retry", |c| task_done(c, &second));
    let log = task_log(&c, &second);
    assert!(
        log.iter().any(|l| l.trim().ends_with("end-of-prompt")),
        "the retry ran the whole prompt: {log:?}"
    );
}

#[test]
fn agent_stop_kills_the_process_and_waits_for_its_exit() {
    let (_, mut c) = agent_controller("agent-stop", "[\"sleep\"]");
    c.agent_control("new_task", "", "30").unwrap();
    let id = c.studio.agent.active_task_id.clone();
    assert!(c.studio.agent_run_tracked(&id));
    let started = Instant::now();
    c.agent_control("stop", &id, "").unwrap();
    wait_for(&mut c, "the stopped task", |c| task_done(c, &id));
    assert!(started.elapsed() < Duration::from_secs(10));
    let task = c.studio.agent.tasks.iter().find(|t| t.id == id).unwrap();
    assert_eq!(task.status, "failed");
    assert!(
        task.log.iter().any(|l| l == "stopped by you"),
        "{:?}",
        task.log
    );
}

#[test]
fn terminal_restarts_in_a_new_cwd_and_closes_on_project_switch() {
    let (dir, _) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let sub = dir.join("src");
    c.terminal_open(&sub.display().to_string(), "").unwrap();
    let cwd = |c: &Controller| {
        c.studio
            .terminal
            .as_ref()
            .map(|t| std::fs::canonicalize(t.snapshot().cwd).unwrap())
    };
    assert_eq!(cwd(&c), Some(std::fs::canonicalize(&sub).unwrap()));
    c.terminal_open(&dir.display().to_string(), "").unwrap();
    assert_eq!(
        cwd(&c),
        Some(std::fs::canonicalize(&dir).unwrap()),
        "a shell in another directory is restarted where asked"
    );

    let other = test_dir("terminal-other");
    c.switch_project(&other.display().to_string()).unwrap();
    assert!(
        c.studio.terminal.is_none(),
        "the old project's shell is gone"
    );
    assert!(c.studio.terminal_last.is_none());
}

#[test]
fn a_typed_path_starts_in_the_project_that_is_open() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("typed-first")));
    let second = std::fs::canonicalize(test_dir("typed-second")).unwrap();
    for root in [c.root.clone(), second.clone()] {
        std::fs::write(root.join("a.txt"), root.display().to_string()).unwrap();
        c.switch_project(&root.display().to_string()).unwrap();
        c.ws.execute_command_line("open a.txt");
        let doc = c.ws.active_document().unwrap();
        assert_eq!(doc.text().to_string(), root.display().to_string());
    }
    assert_eq!(c.root, second);
}

#[test]
fn reloads_from_disk_do_not_count_as_typed_lines() {
    let (_, file) = workspace();
    let dir = file.parent().unwrap().parent().unwrap().to_path_buf();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let id = c.open_path(&file).unwrap();
    c.sync();
    let added = |c: &Controller| {
        c.studio
            .stats
            .as_ref()
            .unwrap()
            .wrapped(zeile_services::StatsPeriod::Week)
            .unwrap()
            .total_lines_added
    };
    let before = added(&c);
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str(&"// from an agent\n".repeat(25));
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, text).unwrap();
    c.on_file_changed(&file, zeile_services::WatchEventKind::Modified);
    assert!(text_of(&c, id).contains("// from an agent"), "reloaded");
    c.sync();
    assert_eq!(added(&c), before, "disk changes are not typing");
}

// ----- the window shell: chrome, tabs, ruler, toasts, start page ----------------------

/// The open picker.
fn picker(c: &Controller) -> &PickerOverlay {
    match c.overlay() {
        Some(UiOverlay::Picker(p)) => p,
        other => panic!("expected a picker, found {other:?}"),
    }
}

/// The title of the focused buffer.
fn active_title(c: &Controller) -> String {
    c.ws.active_buffer()
        .map(BufferKind::title)
        .unwrap_or_default()
}

/// Every node of the `plugin` sidebar panel as `text detail`, one per line.
fn panel_text(c: &Controller, plugin: &str) -> String {
    c.sidebar()
        .iter()
        .find(|p| p.plugin == plugin)
        .map(|p| {
            p.document
                .nodes
                .iter()
                .map(|n| format!("{} {}", n.text, n.detail))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[test]
fn chrome_names_the_branch_the_symbol_and_a_running_agent() {
    let dir = test_dir("shell-chrome");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/trunk\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    assert_eq!(c.chrome().branch, "trunk");
    // A checkout made outside the editor shows up on a later poll.
    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feature/tabs\n").unwrap();
    c.poll(10.0);
    assert_eq!(c.chrome().branch, "feature/tabs");

    c.apply_scene("code");
    let chrome = c.chrome();
    assert_eq!(chrome.branch, "main", "scenes do not read the checkout");
    assert_eq!(chrome.active_symbol, "fn parse_line");
    assert!(!chrome.agent_running);
    // Above the first symbol there is nothing to name.
    c.goto(0, 0);
    assert_eq!(c.chrome().active_symbol, "");
    c.apply_scene("agent");
    assert!(c.chrome().agent_running);
}

#[test]
fn view_prefs_come_from_the_config() {
    let dir = test_dir("shell-prefs");
    let c = Controller::new(ControllerOptions::isolated(&dir));
    assert_eq!(
        c.view_prefs(),
        ViewPrefs {
            mono_family: AUTO_FAMILIES.0.to_owned(),
            ui_family: AUTO_FAMILIES.1.to_owned(),
            ..ViewPrefs::from(c.config.config())
        }
    );
    assert_eq!(c.view_prefs(), default_prefs());
}

#[test]
fn tabs_follow_open_buffers_and_close_without_losing_work() {
    let dir = test_dir("shell-tabs");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("code");
    let pane = c.ws.active_pane_id();
    let tabs = c.tabs(pane);
    let titles: Vec<&str> = tabs.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["lib.rs", "config.rs", "Cargo.toml"]);
    assert_eq!(tabs[1].path, "src/config.rs");
    assert!(tabs[1].active && !tabs[1].dirty);
    assert_eq!(tabs.iter().filter(|t| t.active).count(), 1);

    // A tab click shows that buffer in the pane.
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: tabs[0].buffer,
    });
    assert_eq!(c.ws.active_buffer_id(), tabs[0].buffer);
    assert!(c.tabs(pane)[0].active);

    // A clean buffer just closes.
    c.command(UiCommand::CloseBuffer(tabs[2].buffer));
    assert_eq!(c.tabs(pane).len(), 2);

    // A buffer with unsaved changes comes forward, and a toast offers to discard them.
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: tabs[1].buffer,
    });
    keys(&mut c, "ix\u{1b}");
    assert!(c.tabs(pane)[1].dirty);
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: tabs[0].buffer,
    });
    c.command(UiCommand::CloseBuffer(tabs[1].buffer));
    assert_eq!(c.tabs(pane).len(), 2, "unsaved work is never dropped");
    assert_eq!(c.ws.active_buffer_id(), tabs[1].buffer);
    let toast = c.toasts().last().cloned().expect("a toast");
    assert_eq!(toast.severity, "warning");
    assert_eq!(toast.action_cmd, "close_buffer_force");
    press_last_toast(&mut c);
    assert_eq!(c.tabs(pane).len(), 1);
    assert!(c.toasts().is_empty());

    // A pane showing a plugin buffer has that one tab.
    c.open_plugin_buffer("outline");
    let plugin_tabs = c.tabs(c.ws.active_pane_id());
    assert_eq!(plugin_tabs.len(), 1);
    assert!(plugin_tabs[0].active && plugin_tabs[0].path.is_empty());
}

/// A notice is about the tab it was made for, whatever is in front when its button is pressed.
#[test]
fn a_notice_discards_the_tab_it_was_made_for_and_no_other() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("shell-discard")));
    c.apply_scene("code");
    let pane = c.ws.active_pane_id();
    let [first, second] = [0, 1].map(|i| c.tabs(pane)[i].buffer);
    for buffer in [first, second] {
        c.command(UiCommand::SwitchBuffer { pane, buffer });
        keys(&mut c, "ix\u{1b}");
    }
    c.command(UiCommand::CloseBuffer(first));
    assert_eq!(c.ws.active_buffer_id(), first);
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: second,
    });
    press_last_toast(&mut c);
    assert!(c.ws.buffer(first).is_none(), "the one it named is closed");
    assert!(c.ws.is_buffer_modified(second), "the other keeps its edits");
    assert_eq!(c.ws.active_buffer_id(), second);
}

/// Two files with one name have two notices, and each says which file it is about.
#[test]
fn notices_about_files_with_one_name_stay_apart() {
    let dir = test_dir("shell-twins");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let ids = ["a", "b"].map(|sub| {
        let path = dir.join(sub).join("mod.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "one\n").unwrap();
        c.open_path(&path).unwrap();
        keys(&mut c, "ix\u{1b}");
        c.ws.active_buffer_id()
    });
    for id in ids {
        c.command(UiCommand::CloseBuffer(id));
    }
    assert_eq!(c.toasts().len(), 2, "{:?}", c.toasts());
    let about = [0, 1].map(|i| c.toast_button(i).about);
    assert_eq!(about, ["a/mod.rs", "b/mod.rs"]);
    c.command(UiCommand::ToastAction(c.toast_button(0).id));
    assert!(c.ws.buffer(ids[0]).is_none() && c.ws.is_buffer_modified(ids[1]));

    // The file went away meanwhile, so the button has nothing to discard.
    let late = c.toast_button(0).id;
    c.run_command(CommandId::CloseBufferForce);
    assert!(c.ws.buffer(ids[1]).is_none());
    keys(&mut c, "ix\u{1b}");
    let other = c.ws.active_buffer_id();
    c.command(UiCommand::ToastAction(late));
    assert!(c.ws.is_buffer_modified(other), "it belongs to nobody else");
}

/// On a Mac the temporary folder is reached through a link, as projects can be anywhere.
#[cfg(unix)]
#[test]
fn a_notice_names_a_file_the_same_way_through_a_link() {
    let real = test_dir("shell-linked");
    let link = real.with_extension("link");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&link));
    let ids = ["a", "b"].map(|sub| {
        let path = link.join(sub).join("mod.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "one\n").unwrap();
        c.open_path(&path).unwrap();
        keys(&mut c, "ix\u{1b}");
        c.ws.active_buffer_id()
    });
    c.command(UiCommand::CloseBuffer(ids[0]));
    assert_eq!(c.toast_button(0).about, "a/mod.rs");
    std::fs::remove_file(&link).unwrap();
}

/// A command that works on a text goes to the text the notice was about.
#[test]
fn a_notice_of_a_plugin_goes_back_to_its_text() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("shell-back")));
    c.apply_scene("code");
    let pane = c.ws.active_pane_id();
    let [first, second] = [0, 1].map(|i| c.tabs(pane)[i].buffer);
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: first,
    });
    c.push_toast(UiToast {
        title: "One line too many".to_owned(),
        action_cmd: "delete_line".to_owned(),
        ..UiToast::default()
    });
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: second,
    });
    press_last_toast(&mut c);
    assert!(c.ws.is_buffer_modified(first) && !c.ws.is_buffer_modified(second));
}

/// A plugin with the command `go`, which runs `body`.
fn commanding(body: &str) -> String {
    format!(
        r#"
import editor
pub pure fn extensions() -> editor.Extensions {{ editor.Extensions(commands: ["go": "Go"]) }}
pub fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{
    match ev {{
        editor.Event::Action(a) => {{
            {body}
            state
        }},
        _ => state,
    }}
}}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView(title: "board") }}
"#
    )
}

/// The same for the action of a plugin, however the notice writes it. An action that cannot
/// touch a text, or that opens a view, works from anywhere.
#[test]
fn a_notice_runs_an_action_of_a_plugin_on_the_text_it_was_made_for() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("shell-action")));
    let edit = r#"let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "!")"#;
    let say = r#"let _ = editor.set_status("said")"#;
    for (name, body) in [("board", edit), ("quiet", say)] {
        c.plugins.load_from_source(name, &commanding(body)).unwrap();
        c.plugins.approve_plugin(name).unwrap();
    }
    c.poll_extensions();
    let notice = |c: &mut Controller, cmd: &str| {
        c.push_toast(UiToast {
            title: cmd.to_owned(),
            action_cmd: cmd.to_owned(),
            ..UiToast::default()
        });
    };
    let plain = zeile_core::LanguageId::Plain;
    let other = c.open_scratch("other.txt", "other", plain);
    let mut marks = String::new();
    let note = c.open_scratch("note.txt", "note", plain);
    for cmd in [
        "plugin_command:board:go",
        ":plugin_command:board:go",
        "run board:go",
    ] {
        c.show_text_buffer(note);
        notice(&mut c, cmd);
        c.show_text_buffer(other);
        c.run_command(CommandId::OpenSettings);
        press_last_toast(&mut c);
        marks.push('!');
        assert_eq!(text_of(&c, note), format!("{marks}note"), "{cmd}");
        assert_eq!(text_of(&c, other), "other", "{cmd}");
        assert_eq!(c.ws.active_buffer_id(), note, "{cmd}: it is in front");
        assert!(c.settings_view().is_none(), "{cmd}: and nothing covers it");
    }

    // A notice that comes while a view of a plugin is in front is about the text before it.
    c.open_plugin_buffer("board");
    assert_ne!(c.ws.active_buffer_id(), note);
    notice(&mut c, "plugin_command:board:go");
    c.show_text_buffer(other);
    press_last_toast(&mut c);
    assert_eq!(text_of(&c, note), format!("{marks}!note"));

    // Once the text is gone, nothing happens to another one, and the person hears why.
    let works = CommandId::every("board:go")
        .filter(|cmd| !matches!(cmd.reach(), Reach::Window | Reach::View(_)))
        .map(|cmd| cmd.name());
    for cmd in works.chain(["run board:go", "rename x", "plugin-mode board"].map(String::from)) {
        let gone = c.open_scratch("gone.txt", "gone", plain);
        notice(&mut c, &cmd);
        c.ws.close_buffer(gone);
        c.show_text_buffer(other);
        press_last_toast(&mut c);
        assert_eq!(text_of(&c, other), "other", "{cmd}");
        assert_eq!(c.toasts().last().unwrap().title, "Nothing changed", "{cmd}");
    }

    let gone = c.open_scratch("gone.txt", "gone", plain);
    let views = [
        "plugin_command:quiet:go",
        "plugin.board",
        "open_plugin_buffer:board",
        "open_settings",
    ];
    for cmd in views {
        notice(&mut c, cmd);
    }
    let ids: Vec<_> = (0..views.len()).map(|i| c.toast_button(i).id).collect();
    c.ws.close_buffer(gone);
    c.show_text_buffer(other);
    c.command(UiCommand::ToastAction(ids[0]));
    assert_eq!(c.ws.status().unwrap().text, "said");
    for id in [ids[1], ids[2]] {
        c.show_text_buffer(other);
        c.command(UiCommand::ToastAction(id));
        assert!(c.ws.active_document().is_none(), "the view is in front");
    }
    c.command(UiCommand::ToastAction(ids[3]));
    assert!(c.settings_view().is_some());
}

#[test]
fn the_overview_ruler_marks_problems_changes_hits_agent_edits_and_the_caret() {
    use zeile_display::{RulerMark, RulerMarkKind as Kind};
    let dir = test_dir("shell-ruler");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("code");
    let pane = c.ws.active_pane_id();
    let buffer = c.ws.active_buffer_id();
    let marks = c.ruler_marks(pane, 400);
    let has = |kind: Kind| marks.iter().any(|m| m.kind == kind);
    assert!(
        has(Kind::Caret) && has(Kind::Warning) && has(Kind::Search),
        "{marks:?}"
    );
    assert!(has(Kind::GitAdded) && has(Kind::GitModified), "{marks:?}");
    assert!(marks.contains(&RulerMark {
        line: c.cursor_line(buffer),
        kind: Kind::Caret,
    }));
    assert!(marks.windows(2).all(|w| w[0].line <= w[1].line));
    assert!(
        c.ruler_marks(pane, 4).len() < marks.len(),
        "buckets thin the marks"
    );

    // Search marks follow the last search.
    c.ws.set_last_search(Some("BTreeMap".to_owned()));
    let hits: Vec<usize> = c
        .ruler_marks(pane, 400)
        .iter()
        .filter(|m| m.kind == Kind::Search)
        .map(|m| m.line)
        .collect();
    assert_eq!(hits, [2, 31, 32]);
    c.ws.set_last_search(None);
    assert!(
        !c.ruler_marks(pane, 400)
            .iter()
            .any(|m| m.kind == Kind::Search)
    );

    // A click on the ruler goes to that line.
    c.command(UiCommand::RulerJump { pane, line: 31 });
    assert_eq!(c.cursor_line(buffer), 31);

    // The lines an agent just edited glow on the ruler of the buffer it follows.
    c.apply_scene("agent");
    let marks = c.ruler_marks(c.ws.active_pane_id(), 400);
    assert!(marks.iter().any(|m| m.kind == Kind::AgentEdit), "{marks:?}");
}

/// Presses the button of the newest notice.
pub(crate) fn press_last_toast(c: &mut Controller) {
    let last = c.toasts().len().checked_sub(1).expect("a toast");
    c.command(UiCommand::ToastAction(c.toast_button(last).id));
}

#[test]
fn toasts_queue_plugin_notifications_and_host_confirmations() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    assert!(c.toasts().is_empty());

    // `editor.notify` from a plugin: the file tree cannot open a path outside the workspace.
    c.plugin_action(
        "files",
        Action::new("files:open:/zeile-no-such-dir/outside.rs"),
    );
    let toast = c.toasts().last().cloned().expect("the plugin's toast");
    assert_eq!(toast.severity, "error");
    assert_eq!(toast.title, "Could not open file");
    while !c.toasts().is_empty() {
        c.command(UiCommand::DismissToast(0));
    }

    // A host error raises one too, split into a title and a detail.
    c.status(Severity::Error, "plugin outline: budget exceeded");
    let toast = c.toasts().last().cloned().unwrap();
    assert_eq!(
        (
            toast.severity.as_str(),
            toast.title.as_str(),
            toast.detail.as_str()
        ),
        ("error", "Plugin outline", "budget exceeded")
    );
    c.status(Severity::Error, "plugin outline: budget exceeded");
    assert_eq!(c.toasts().len(), 1, "the same toast shows once");

    // The queue is bounded: the oldest give way.
    for n in 0..10 {
        c.toast("info", format!("note {n}"), "");
    }
    assert_eq!(c.toasts().len(), MAX_TOASTS);
    assert_eq!(c.toasts().last().unwrap().title, "note 9");
    c.command(UiCommand::DismissToast(99));
    assert_eq!(c.toasts().len(), MAX_TOASTS, "a stale index is ignored");
    c.command(UiCommand::DismissToast(0));
    assert_eq!(c.toasts().len(), MAX_TOASTS - 1);
    assert!(c.toasts().iter().all(|t| t.title != "note 6"));

    // Toasts fade on their own.
    c.poll(1.0);
    assert_eq!(c.toasts().len(), MAX_TOASTS - 1, "not before their time");
    assert!(c.toasts.expire(Instant::now() + Duration::from_secs(60)));
    assert!(c.toasts().is_empty());

    // A toast's button runs its command and takes the toast down.
    c.push_toast(UiToast {
        severity: "info".to_owned(),
        title: "Welcome back".to_owned(),
        detail: String::new(),
        action_cmd: "open_start_page".to_owned(),
    });
    press_last_toast(&mut c);
    assert!(c.start_page().is_some());
    assert!(c.toasts().is_empty());
    c.command(UiCommand::ToastAction(99));
    assert!(c.toasts().is_empty(), "one that is gone does nothing");
    c.push_toast(UiToast {
        action_cmd: "no_such_command".to_owned(),
        ..UiToast::default()
    });
    press_last_toast(&mut c);
    let toast = c.toasts().last().unwrap();
    assert_eq!(
        (toast.title.as_str(), toast.detail.as_str()),
        ("Unknown command", "no_such_command")
    );
}

#[test]
fn exporting_wrapped_without_a_renderer_says_so() {
    let dir = test_dir("shell-export-none");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    assert!(
        c.export_renderer.is_empty(),
        "the test binary renders nothing"
    );
    c.command(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    let toast = c.toasts().last().cloned().expect("a toast");
    assert_eq!(toast.severity, "warning");
    assert_eq!(toast.title, "PNG export is not available here");
    assert!(c.wrapped_export.is_none());

    // A headless scene never starts a renderer, even where one exists.
    c.export_renderer = vec![OsString::from("/bin/sh")];
    c.apply_scene("wrapped");
    c.command(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    assert!(c.wrapped_export.is_none());
    assert_eq!(
        c.toasts().last().unwrap().title,
        "PNG export is not available here"
    );
}

#[cfg(unix)]
#[test]
fn exporting_wrapped_renders_in_a_child_and_reports_the_file() {
    let dir = test_dir("shell-export");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    // Stands in for the headless renderer: `sh -c SCRIPT sh --snap PATH --scene wrapped`.
    let renderer = |script: &str| -> Vec<OsString> {
        ["/bin/sh", "-c", script, "sh"].map(OsString::from).to_vec()
    };
    c.export_renderer = renderer(
        r#"[ "$1 $3 $4" = "--snap --scene wrapped" ] && printf '%s' "$ZEILE_WRAPPED_PERIOD/$ZEILE_WRAPPED_THEME" > "$2""#,
    );
    c.command(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    wait_for(&mut c, "the export", |c| {
        c.toasts().iter().any(|t| t.title == "Wrapped exported")
    });
    let path = c.wrapped_png_path();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "week/zeile-dark",
        "the child renders the period and theme on screen"
    );
    let toast = c
        .toasts()
        .iter()
        .find(|t| t.title == "Wrapped exported")
        .cloned()
        .unwrap();
    assert_eq!(toast.severity, "success");
    assert_eq!(toast.detail, path.display().to_string());
    assert!(c.wrapped_export.is_none());
    let _ = std::fs::remove_file(&path);

    // A renderer that fails is reported, and leaves no stale image behind.
    c.export_renderer = renderer("exit 3");
    c.command(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    wait_for(&mut c, "the failed export", |c| {
        c.toasts()
            .iter()
            .any(|t| t.title == "Could not export Wrapped")
    });
    assert!(c.wrapped_export.is_none());
    assert!(!path.exists());

    // So is a renderer that cannot start.
    c.export_renderer = vec![OsString::from("/zeile-no-such-renderer")];
    c.command(UiCommand::RunCommand(CommandId::ExportWrappedPng));
    let toast = c.toasts().last().unwrap();
    assert_eq!(
        (toast.severity.as_str(), toast.title.as_str()),
        ("error", "Could not export Wrapped")
    );
    assert!(c.wrapped_export.is_none());
}

#[test]
fn the_start_page_follows_choices_and_gets_out_of_the_way() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    assert!(c.start_page().is_none());

    keys(&mut c, " hs");
    let page = c.start_page().cloned().expect("the start page");
    assert_eq!(page.keymap, "helix");
    assert_eq!(page.theme, c.theme_id);

    // Its cards switch the keymap home and the theme, and the page follows.
    c.command(UiCommand::SelectKeymap("doom".to_owned()));
    assert_eq!(c.ws.keymap().preset(), KeymapPreset::Doom);
    c.command(UiCommand::SelectTheme("tokyo-night".to_owned()));
    assert_eq!(c.theme_id, "tokyo-night");
    let page = c.start_page().cloned().unwrap();
    assert_eq!(
        (page.keymap.as_str(), page.theme.as_str()),
        ("doom", "tokyo-night")
    );
    c.command(UiCommand::SelectKeymap("qwerty".to_owned()));
    assert_eq!(c.toasts().last().unwrap().title, "Unknown keymap");
    c.command(UiCommand::SelectTheme("no-such-theme".to_owned()));
    assert_eq!(c.toasts().last().unwrap().title, "Unknown theme");
    assert_eq!(c.theme_id, "tokyo-night");
    c.command(UiCommand::SelectKeymap("helix".to_owned()));

    // `esc` and the close button leave it.
    keys(&mut c, "\u{1b}");
    assert!(c.start_page().is_none());
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.command(UiCommand::CloseStartPage);
    assert!(c.start_page().is_none());

    // Typing under the page closes it: nobody edits text they cannot see.
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    keys(&mut c, "j");
    assert!(c.start_page().is_some(), "moving the caret keeps the page");
    keys(&mut c, "i");
    keys(&mut c, "\u{1b}");
    assert!(c.start_page().is_some(), "esc leaves Insert mode first");
    keys(&mut c, "ix");
    assert!(c.start_page().is_none());
    keys(&mut c, "\u{1b}u");

    // Opening a file, a new note, or the tour leaves it too.
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.open_path(&file).unwrap();
    assert!(c.start_page().is_none());
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.command(UiCommand::NewNote);
    assert!(c.start_page().is_none());
    assert_eq!(active_title(&c), "untitled.md");
    c.command(UiCommand::NewNote);
    assert_eq!(active_title(&c), "untitled-2.md");
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.command(UiCommand::StartTour);
    assert!(c.start_page().is_none());
    assert_eq!(active_title(&c), "welcome.md");
    let tour = c.ws.active_text().map(ToString::to_string).unwrap();
    assert!(tour.starts_with("# Welcome to Zeile"), "{tour}");
    // The tour is one buffer, however often it is started.
    c.command(UiCommand::StartTour);
    let tours =
        c.ws.buffers()
            .filter(|(_, b)| b.title() == "welcome.md")
            .count();
    assert_eq!(tours, 1);
}

#[test]
fn a_paste_goes_to_the_field_with_the_focus() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    let before = c.ws.active_text().unwrap().to_string();
    let mut rt = zeile_ui_rune::build_app(Box::new(c), zeile_ui_rune::LaunchSpec::default())
        .headless_runtime((1200.0, 800.0), rune::Env::new(true, 1.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|_, tx| tx.copy("folder\n"));
    let paste = |rt: &mut rune::Runtime<zeile_ui_rune::UiState>| {
        rt.key(rune::KeyEvent {
            key: rune::Key::Text("v".into()),
            mods: rune::Mods {
                logo: true,
                cmd: cfg!(target_os = "macos"),
                ..Default::default()
            },
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    };
    let host = |rt: &mut rune::Runtime<zeile_ui_rune::UiState>, command| {
        let c = rt.state.host_as_mut::<Controller>().unwrap();
        c.command(command);
        rt.frame(1.0 / 60.0);
    };
    host(&mut rt, UiCommand::OpenCommandPalette);
    paste(&mut rt);
    let c = rt.state.host_as::<Controller>().unwrap();
    assert_eq!(picker(c).query, "folder");
    assert_eq!(picker(c).rows[0].label, "Open folder…");
    host(&mut rt, UiCommand::OverlayClose);
    // Then the same keys reach the file again.
    paste(&mut rt);
    let c = rt.state.host_as::<Controller>().unwrap();
    let after = c.ws.active_text().unwrap().to_string();
    assert_eq!(after, format!("folder\n{before}"));
}

/// Zeile as the Dock starts it: in a folder nobody opened.
fn without_a_folder(dir: &Path) -> Controller {
    Controller::new(ControllerOptions {
        project: false,
        ..ControllerOptions::isolated(dir)
    })
}

#[test]
fn starting_without_a_folder_leaves_the_files_there_alone() {
    let (dir, file) = workspace();
    let mut c = without_a_folder(&dir);
    c.open_start_page();
    assert!(c.start_page().unwrap().no_folder);

    // "Open File" has nothing to list yet, so it asks with the system's dialog.
    c.command(UiCommand::OpenFilePicker);
    assert_eq!(c.take_open_dialog(), Some((OpenDialog::Files, dir.clone())));
    assert!(c.take_open_dialog().is_none(), "asked once");

    // The file opens. Zeile still does not list the folder around it.
    c.open_files(std::slice::from_ref(&file));
    assert_eq!(active_title(&c), "main.rs");
    assert!(c.start_page().is_none());
    assert_eq!(c.root, dir);
    c.command(UiCommand::OpenFilePicker);
    wait_for(&mut c, "the empty index", |c| {
        picker(c).status.contains("no folder open")
    });
    assert!(
        picker(&c).rows.iter().all(|r| r.label.contains("main.rs")),
        "only open files are listed: {:?}",
        picker(&c).rows
    );

    // Choosing the very folder Zeile started in makes it the project.
    c.command(UiCommand::OpenFolder);
    assert_eq!(
        c.take_open_dialog(),
        Some((OpenDialog::Folder, dir.clone()))
    );
    c.open_files(std::slice::from_ref(&dir));
    assert_eq!(c.root, dir);
    c.open_start_page();
    let page = c.start_page().unwrap();
    assert!(!page.no_folder);
    assert!(page.recent.is_empty(), "{:?}", page.recent);
    c.command(UiCommand::OpenFilePicker);
    assert!(c.take_open_dialog().is_none());
    wait_for(&mut c, "the project's files", |c| {
        picker(c).rows.iter().any(|r| r.label.contains("main.rs"))
            && !picker(c).status.contains("no folder open")
    });
}

#[test]
fn files_from_the_system_open_over_whatever_shows() {
    let (dir, file) = workspace();
    let other = dir.join("notes.md");
    std::fs::write(&other, "# Notes\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.command(UiCommand::OpenCommandPalette);
    c.open_files(&[file.clone(), other]);
    assert!(c.overlay().is_none(), "the palette would cover the file");
    assert_eq!(active_title(&c), "notes.md");
    let open = c.ws.buffers().filter(|(_, b)| b.title() == "main.rs");
    assert_eq!(open.count(), 1);

    // Where no dialog can show, Zeile names the way that works.
    c.open_dialog_failed("no portal");
    assert!(c.toasts().last().unwrap().detail.contains("zeile PATH"));
}

#[test]
fn a_server_without_a_folder_works_in_the_files_own_project() {
    let (dir, file) = workspace();
    let loose = dir.join("loose.rs");
    std::fs::write(&loose, "fn a() {}\n").unwrap();
    let mut c = without_a_folder(&dir);
    c.open_path(&loose).unwrap();
    assert_eq!(
        c.lsp_root(zeile_core::LanguageId::Rust),
        None,
        "not the start folder"
    );
    std::fs::write(dir.join("src/Cargo.toml"), "").unwrap();
    c.open_path(&file).unwrap();
    assert_eq!(
        c.lsp_root(zeile_core::LanguageId::Rust),
        Some(dir.join("src"))
    );
}

#[test]
fn the_real_start_page_offers_a_folder_when_none_is_open() {
    let (dir, _) = workspace();
    for open in [false, true] {
        let mut c = Controller::new(ControllerOptions {
            project: open,
            ..ControllerOptions::isolated(&dir)
        });
        c.open_start_page();
        assert!(c.start_page().unwrap().design.is_some());
        let mut rt = zeile_ui_rune::build_app(Box::new(c), zeile_ui_rune::LaunchSpec::default())
            .headless_runtime((1200.0, 800.0), rune::Env::new(true, 1.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        let keys = rt.elements().into_iter().filter_map(|e| e.key);
        assert_eq!(
            keys.filter(|k| k == "start-folder").count(),
            usize::from(!open)
        );
        if !open {
            rt.click("start-folder");
            rt.frame(1.0 / 60.0);
            let (kind, options) = rt.file_dialog().expect("the system's dialog");
            assert_eq!(kind, rune::FileDialogKind::Folder);
            assert_eq!(options.directory.as_deref(), Some(dir.as_path()));
            rt.resolve_file_dialog(Some(dir.join("src"))).unwrap();
            rt.frame(1.0 / 60.0);
            let c = rt.state.host_as::<Controller>().unwrap();
            assert_eq!(c.root, dir.join("src"));
            assert!(c.start_page().is_none());
        }
    }
}

#[test]
fn the_palette_asks_for_a_file_or_a_folder() {
    let (dir, _) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    for (query, dialog) in [
        ("open file dialog", OpenDialog::Files),
        ("open folder", OpenDialog::Folder),
    ] {
        c.command(UiCommand::OpenCommandPalette);
        keys(&mut c, query);
        keys(&mut c, "\n");
        assert_eq!(c.take_open_dialog(), Some((dialog, dir.clone())), "{query}");
    }
}

#[test]
fn the_start_page_lists_recent_projects_and_opens_one() {
    // Sessions store canonical roots; macOS temp dirs sit behind the /var symlink.
    let dir = test_dir("shell-recent").canonicalize().unwrap();
    let other = test_dir("shell-recent-other").canonicalize().unwrap();
    let sessions = test_dir("shell-recent-sessions");
    let mut c = Controller::new(ControllerOptions {
        session_path: Some(sessions.join("session-here.json")),
        ..ControllerOptions::isolated(&dir)
    });
    let save = |root: &Path, name: &str| {
        Session::capture(&c.ws, root, None)
            .save(&sessions.join(name))
            .unwrap();
    };
    save(&other, "session-other.json");
    // This workspace, a project that is gone, and stray files are left out.
    save(&dir, "session-here.json");
    save(&dir.join("gone"), "session-gone.json");
    std::fs::write(sessions.join("notes.json"), "{}").unwrap();
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    let recent = c.start_page().unwrap().recent.clone();
    assert_eq!(recent.len(), 1, "{recent:?}");
    assert_eq!(recent[0].path, other.display().to_string());
    assert_eq!(recent[0].name, other.file_name().unwrap().to_string_lossy());
    assert_eq!(recent[0].when, "today");

    // A row switches the workspace; the one left behind becomes a recent project.
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.command(UiCommand::OpenRecentProject(other.display().to_string()));
    assert_eq!(c.root, std::fs::canonicalize(&other).unwrap());
    assert!(c.start_page().is_none());
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    let recent = c.start_page().unwrap().recent.clone();
    assert_eq!(recent.len(), 1, "{recent:?}");
    assert_eq!(recent[0].path, dir.display().to_string());
    // A project that is gone says so and keeps the page.
    c.command(UiCommand::OpenRecentProject(
        dir.join("gone").display().to_string(),
    ));
    assert!(c.start_page().is_some());
    assert_eq!(c.toasts().last().unwrap().title, "Could not open project");
}

#[test]
fn a_selection_ends_when_a_tab_a_pane_or_a_jump_is_clicked() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.command(UiCommand::RunCommand(CommandId::SetKeymapVsCode));
    c.open_path(&file).unwrap();
    let pane = c.ws.active_pane_id();
    let first = c.ws.active_buffer_id();
    let other = c.open_scratch("other.txt", "other text\n", zeile_core::LanguageId::Plain);
    let text = |c: &Controller| c.ws.active_text().unwrap().to_string();
    let select = |c: &mut Controller, pane| {
        c.command(UiCommand::DoubleClickCell {
            pane,
            offset: ByteOffset(1),
        });
        assert_eq!(c.ws.mode(), Mode::Select);
    };
    let type_x = |c: &mut Controller| {
        c.command(UiCommand::RunCommand(CommandId::InsertText("x".into())));
    };

    // Another tab.
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: first,
    });
    select(&mut c, pane);
    c.command(UiCommand::SwitchBuffer {
        pane,
        buffer: other,
    });
    assert_eq!(c.ws.mode(), Mode::Insert);
    type_x(&mut c);
    assert_eq!(text(&c), "xother text\n");

    // A line picked in the ruler.
    select(&mut c, pane);
    c.command(UiCommand::RulerJump { pane, line: 0 });
    type_x(&mut c);
    assert_eq!(text(&c), "xxother text\n");

    // Another pane, and back.
    c.command(UiCommand::RunCommand(CommandId::SplitVertical));
    let right = c.ws.active_pane_id();
    assert_ne!(right, pane);
    select(&mut c, right);
    c.command(UiCommand::FocusPane(pane));
    assert_eq!(c.ws.mode(), Mode::Insert);
    assert!(c.ws.pane(right).unwrap().selections.primary().is_empty());
    let before = text(&c).len();
    type_x(&mut c);
    assert_eq!(text(&c).len(), before + 1);
}

#[test]
fn pointer_gestures_select_text_and_resize_splits() {
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    let pane = c.ws.active_pane_id();
    let at = |needle: &str| SAMPLE_RUST.find(needle).unwrap();
    let selected = |c: &Controller| {
        let sel = c.ws.pane(pane).unwrap().selections.primary();
        SAMPLE_RUST[sel.start().0..sel.end().0].to_owned()
    };

    // A double click takes the word under the pointer.
    c.command(UiCommand::DoubleClickCell {
        pane,
        offset: ByteOffset(at("BTreeMap") + 3),
    });
    assert_eq!(selected(&c), "BTreeMap");
    // A triple click takes the line.
    c.command(UiCommand::TripleClickLine {
        pane,
        offset: ByteOffset(at("struct Entry")),
    });
    assert_eq!(selected(&c).trim_end(), "pub struct Entry {");
    // A drag extends the selection to the pointer.
    c.command(UiCommand::DoubleClickCell {
        pane,
        offset: ByteOffset(at("BTreeMap")),
    });
    c.command(UiCommand::DragSelectCell {
        pane,
        offset: ByteOffset(at("use std::fmt;") + 6),
    });
    let dragged = selected(&c);
    assert!(
        dragged.starts_with("BTreeMap;") && dragged.contains("use st"),
        "{dragged:?}"
    );
    // A pointer beyond the text clamps to its end.
    c.command(UiCommand::DoubleClickCell {
        pane,
        offset: ByteOffset(usize::MAX),
    });

    // A dragged divider resizes its split; a maximized pane takes the window.
    c.command(UiCommand::RunCommand(CommandId::SplitVertical));
    assert_eq!(c.ws.layout().panes().len(), 2);
    let ratio = |c: &Controller| match c.ws.layout().root() {
        SplitNode::Split { ratio, .. } => *ratio,
        SplitNode::Leaf(_) => panic!("the window is not split"),
    };
    let active = c.ws.active_pane_id();
    let before = ratio(&c);
    for axis in [SplitAxis::Horizontal, SplitAxis::Vertical] {
        c.command(UiCommand::ResizeSplit {
            pane: active,
            axis,
            delta: 0.125,
        });
    }
    assert!((ratio(&c) - before).abs() > 0.1, "{} {before}", ratio(&c));
    let resized = ratio(&c);
    c.command(UiCommand::ResizeSplit {
        pane: active,
        axis: SplitAxis::Vertical,
        delta: f32::NAN,
    });
    assert!(
        (ratio(&c) - resized).abs() < f32::EPSILON,
        "NaN moves nothing"
    );
    c.command(UiCommand::RunCommand(CommandId::EqualizeSplits));
    assert!((ratio(&c) - 0.5).abs() < f32::EPSILON);
    c.command(UiCommand::RunCommand(CommandId::ToggleMaximizePane));
    assert_eq!(c.ws.maximized_pane(), Some(active));
    c.command(UiCommand::RunCommand(CommandId::ToggleMaximizePane));
    assert_eq!(c.ws.maximized_pane(), None);
}

#[test]
fn dropped_files_open_and_a_dropped_folder_becomes_the_workspace() {
    let (dir, file) = workspace();
    let other = dir.join("src/other.rs");
    std::fs::write(&other, "fn other() {}\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.command(UiCommand::RunCommand(CommandId::OpenStartPage));
    c.command(UiCommand::DropFiles(vec![file.clone(), other.clone()]));
    assert!(c.start_page().is_none());
    assert!(c.buffer_for_path(&file).is_some() && c.buffer_for_path(&other).is_some());
    assert_eq!(c.tabs(c.ws.active_pane_id()).len(), 2);
    assert!(c.toasts().is_empty());

    let project = test_dir("shell-drop-project");
    c.command(UiCommand::DropFiles(vec![project.clone()]));
    assert_eq!(c.root, std::fs::canonicalize(&project).unwrap());
}

// ----- the unified palette -----------------------------------------------------------

#[test]
fn palette_prefixes_scope_one_palette() {
    let dir = test_dir("palette-prefixes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("code");
    let config = c.ws.active_buffer_id();

    // No prefix: open buffers first, with a live preview of the selected one.
    keys(&mut c, " f");
    let p = picker(&c);
    assert_eq!(
        (p.title.as_str(), p.kind),
        ("Go to anything", PickerKind::Files)
    );
    assert_eq!(p.rows.iter().filter(|r| r.category == "Open").count(), 3);
    keys(&mut c, "conf");
    let p = picker(&c);
    assert_eq!(p.rows[0].label, "src/config.rs");
    let preview = p.preview.as_ref().expect("a preview");
    assert_eq!(preview.title, "src/config.rs");
    assert!(
        preview.lines.iter().any(|l| !l.runs.is_empty()),
        "highlighted"
    );
    keys(&mut c, "\u{1b}");

    // `>`: commands.
    keys(&mut c, " f>split");
    let p = picker(&c);
    assert_eq!(
        (p.title.as_str(), p.kind, p.query.as_str()),
        ("Command palette", PickerKind::Commands, "split")
    );
    assert_eq!(p.rows[0].label, "Vertical split");
    keys(&mut c, "\u{1b}");

    // `@`: the symbols of the buffer under the palette; Enter goes there.
    keys(&mut c, " f@parse_l");
    let p = picker(&c);
    assert_eq!(p.title, "Go to symbol");
    assert_eq!(p.rows[0].label, "parse_line");
    assert_eq!(p.rows[0].detail, "line 45 · src/config.rs");
    let preview = p.preview.as_ref().expect("a preview around the symbol");
    assert_eq!(
        preview.focus.map(|f| preview.lines[f].text.as_str()),
        Some("fn parse_line(line: &str, number: usize) -> Result<Entry, String> {")
    );
    keys(&mut c, "\n");
    assert!(c.overlay().is_none());
    assert_eq!(c.cursor_line(config), 44);

    // `:`: a line of that buffer.
    keys(&mut c, " f:12");
    let p = picker(&c);
    assert_eq!(p.title, "Go to line");
    assert_eq!(p.rows[0].label, "Go to line 12");
    keys(&mut c, "\n");
    assert_eq!(c.cursor_line(config), 11);
    keys(&mut c, " f:abc");
    let p = picker(&c);
    assert!(p.rows.is_empty());
    assert!(p.status.starts_with("type a line number"), "{}", p.status);
    keys(&mut c, "\u{1b}");

    // `?`: every key of the keymap home, by what it does or by its chord.
    keys(&mut c, " ?");
    let p = picker(&c);
    assert_eq!(p.title, "Key bindings");
    assert!(p.status.ends_with("keys · Helix"), "{}", p.status);
    assert!(p.rows.len() > 80 && p.rows.iter().all(|r| !r.hint.is_empty()));
    assert!(p.rows.iter().any(|r| r.hint == "space t t"));
    keys(&mut c, "start page");
    let p = picker(&c);
    assert_eq!(p.rows[0].hint, "space h s", "{:?}", p.rows.first());
    keys(&mut c, "\n");
    assert!(c.start_page().is_some(), "Enter runs the binding's command");
    c.command(UiCommand::CloseStartPage);

    // `#`: workspace search; Backspace on its empty query returns to the palette.
    keys(&mut c, " f#Entry");
    match c.overlay() {
        Some(UiOverlay::Search(s)) => assert_eq!(s.query, "Entry"),
        other => panic!("expected the search overlay, found {other:?}"),
    }
    for _ in 0..6 {
        c.handle_key(KeyInput::new(LogicalKey::Backspace));
    }
    assert_eq!(picker(&c).title, "Go to anything");
}

#[test]
fn the_buffer_picker_lists_the_previous_buffer_first() {
    let dir = test_dir("palette-mru");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("code");
    keys(&mut c, " b");
    let p = picker(&c);
    let labels: Vec<&str> = p.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["Cargo.toml", "lib.rs", "config.rs"]);
    assert_eq!(
        p.preview.as_ref().map(|v| v.title.as_str()),
        Some("Cargo.toml")
    );
    // Enter flips to the previous buffer, and back again.
    keys(&mut c, "\n");
    assert_eq!(active_title(&c), "Cargo.toml");
    keys(&mut c, " b\n");
    assert_eq!(active_title(&c), "config.rs");
}

#[test]
fn the_palette_previews_a_workspace_file_off_the_ui_thread() {
    let (dir, file) = workspace();
    let other = dir.join("src/other.rs");
    std::fs::write(&other, "/// Other.\npub fn other() -> u32 {\n    42\n}\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    keys(&mut c, " fother");
    wait_for(&mut c, "the file index", |c| {
        matches!(c.overlay(), Some(UiOverlay::Picker(p))
            if p.rows.first().is_some_and(|r| r.label == "src/other.rs"))
    });
    wait_for(&mut c, "the preview", |c| {
        matches!(c.overlay(), Some(UiOverlay::Picker(p))
            if p.preview.as_ref().is_some_and(|v| v.title == "src/other.rs"))
    });
    let preview = picker(&c).preview.clone().unwrap();
    assert_eq!(preview.first_line, 1);
    assert_eq!(preview.focus, None);
    assert_eq!(preview.lines[1].text, "pub fn other() -> u32 {");
    assert!(!preview.lines[1].runs.is_empty(), "syntax-highlighted");

    // Enter opens the selected file.
    keys(&mut c, "\n");
    assert_eq!(c.buffer_for_path(&other), Some(c.ws.active_buffer_id()));
}

#[test]
fn the_file_tree_lists_folders_with_git_badges() {
    if !git_available() {
        eprintln!("git not found; skipping");
        return;
    }
    let (dir, file) = workspace();
    std::fs::write(dir.join("README.md"), "# Readme\n").unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    std::fs::write(&file, "fn changed() {}\n").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();

    // `space e` shows the tree: the root, folders first, nothing expanded.
    keys(&mut c, " e");
    assert_eq!(c.sidebar_plugin.as_deref(), Some("files"));
    assert!(c.chrome().open_plugins.iter().any(|p| p == "file_tree"));
    let tree = panel_text(&c, "files");
    assert!(tree.contains("src") && tree.contains("README.md"), "{tree}");
    assert!(!tree.contains("main.rs"), "{tree}");

    // A folder expands in place, and its files carry their git status.
    c.plugin_action("files", Action::new("files:toggle:src"));
    wait_for(&mut c, "the git badge", |c| {
        panel_text(c, "files").contains("main.rs M")
    });

    // A file that appears on disk shows up, badged as untracked.
    std::fs::write(dir.join("src/new.rs"), "fn new() {}\n").unwrap();
    c.handle_reply(ServiceReply::FileChanged(zeile_services::WatchEvent {
        path: dir.join("src/new.rs"),
        kind: zeile_services::WatchEventKind::Created,
    }));
    c.refresh_git_status();
    wait_for(&mut c, "the new file", |c| {
        panel_text(c, "files").contains("new.rs ?")
    });

    // `space e` again hides it.
    keys(&mut c, " e");
    assert!(c.sidebar().is_empty());
}

// ----- scenes -----------------------------------------------------------------------

#[test]
fn the_bundled_morrow_tools_run_in_isolated_scenes() {
    let dir = test_dir("example-scenes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.apply_scene("drawing");
    assert_eq!(c.sidebar()[0].title, "Vector Graphics");
    c.plugin_action(
        "drawing",
        zeile_protocol::Action::new("scene").with_text("sketch"),
    );
    assert!(
        c.sidebar()[0]
            .document
            .nodes
            .iter()
            .any(|n| n.text.contains("Sketch"))
    );
    c.apply_scene("structural");
    assert!(c.plugins.plugin("drawing").is_none());
    assert_eq!(c.sidebar()[0].title, "Structural editing");
    let before = c.ws.active_pane().selections.clone();
    assert!(
        c.plugin_mode_key(KeyInput::char('+')),
        "{:?}",
        c.ws.status()
    );
    assert_ne!(c.ws.active_pane().selections, before);
    assert!(c.plugin_mode_key(KeyInput::char('-')));
    assert_eq!(c.ws.active_pane().selections, before);
    c.apply_scene("code");
    assert!(c.plugins.plugin("structural_editing").is_none());
    assert!(!c.plugin_mode_key(KeyInput::char('+')));
}

#[test]
fn the_live_scene_shows_real_modules_and_leaves_with_them() {
    let dir = test_dir("live-scene");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    for _ in 0..2 {
        c.apply_scene("live");
        assert_eq!(c.live_dock_names(), ["live_function_map"]);
        let map = &c.plugins.view("live_function_map").unwrap().panel;
        let rows: Vec<_> = map.nodes.iter().map(|n| n.text.as_str()).collect();
        assert!(rows.contains(&"parse_line"), "{rows:?}");
        let status: Vec<_> = c
            .surface_items()
            .iter()
            .filter(|i| i.plugin == "live_commit_size")
            .map(|i| i.node.text.as_str())
            .collect();
        assert_eq!(status, ["+5 −1 to commit"]);

        // The bar has the agent and three changes. Nobody could have connected.
        let ui = c.live_ui().unwrap();
        assert_eq!(ui.clients[0].name, "Claude Code");
        assert_eq!(ui.changes.len(), 3);
        assert!(ui.grant.is_none() && ui.pulses.is_empty());
        assert!(c.live_socket().is_none());
    }
    c.apply_scene("code");
    assert!(c.live_ui().is_none());
    assert!(c.plugins.live_modules().is_empty());
    assert!(
        c.surface_items()
            .iter()
            .all(|i| i.plugin != "live_commit_size")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_function_map_example_passes_its_tests() {
    let source = include_str!("../../../examples/function_map/src/function_map.mr");
    let module = zeile_protocol::compile_module(source, true).unwrap();
    let report = morrow::run_tests(&module.program, morrow::Limits::default());
    assert!(report.passed >= 5 && report.failed == 0, "{report:?}");
}

#[test]
fn the_shell_scenes_show_what_they_promise() {
    let dir = test_dir("shell-scenes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    assert_eq!(
        crate::scenes::SCENES.len(),
        44,
        "all headless scenes including the programmable editor examples"
    );

    c.apply_scene("start");
    let page = c.start_page().cloned().expect("the start page");
    assert_eq!(page.recent.len(), 4);
    assert_eq!(
        (page.keymap.as_str(), page.theme.as_str()),
        ("helix", "zeile-dark")
    );

    c.apply_scene("palette");
    assert!(
        c.start_page().is_none(),
        "a scene starts from a clean slate"
    );
    let p = picker(&c);
    assert_eq!(p.query, "conf");
    assert_eq!(p.rows[0].label, "src/config.rs");
    assert!(p.rows.iter().any(|r| r.label == "docs/configuration.md"));
    assert!(
        p.rows.iter().any(|r| !r.hint.is_empty()),
        "commands join in"
    );
    assert!(
        p.preview
            .as_ref()
            .is_some_and(|v| v.title == "src/config.rs")
    );

    c.apply_scene("whichkey");
    assert!(c.ws.keymap().is_pending());
    assert!(c.overlay().is_none());

    c.apply_scene("panels");
    c.close_panel("outline");
    c.apply_scene("panels");
    assert_eq!(c.open_panels(), ["diagnostics", "git_status", "outline"]);

    c.apply_scene("light");
    assert_eq!(c.theme_id, "zeile-light");
    assert!(!c.theme().dark);

    c.apply_scene("split_app");
    let desk = c
        .sidebar()
        .iter()
        .find(|p| p.plugin == "split_app")
        .unwrap();
    assert_eq!(desk.document.panel_layout(), PanelLayout::Canvas);
    assert!(panel_text(&c, "split_app").contains("Triage desk"));

    c.apply_scene("wrapped");
    assert_eq!(c.theme_id, "zeile-dark", "the next scene starts over");
    let wrapped = c.sidebar().iter().find(|p| p.plugin == "wrapped").unwrap();
    assert_eq!(wrapped.document.panel_layout(), PanelLayout::Canvas);

    c.apply_scene("markdown");
    let outline = panel_text(&c, "outline");
    for heading in ["How it fits together", "Find anything", "Themes"] {
        assert!(outline.contains(heading), "{outline}");
    }

    c.apply_scene("compact");
    assert!(c.chrome().compact_chrome);
    c.apply_scene("compare");
    assert!(!c.chrome().compact_chrome);
    let comparison = c.agent_studio().unwrap().compare.as_ref().unwrap();
    assert!(comparison.ready());
    assert_eq!(comparison.files.len(), 3);
    c.apply_scene("morrow");
    assert!(c.agent_studio().is_none());
    assert_eq!(
        c.authoring
            .report(c.plugin_draft().unwrap())
            .unwrap()
            .tests_passed,
        3
    );

    // `--theme NAME` repaints any scene, and an unknown name says so.
    c.scene_theme = Some("tokyo-night".to_owned());
    c.apply_scene("code");
    assert_eq!(c.theme_id, "tokyo-night");
    c.apply_scene("start");
    assert_eq!(c.start_page().unwrap().theme, "tokyo-night");
    c.scene_theme = Some("no-such-theme".to_owned());
    c.apply_scene("code");
    assert!(
        c.ws.status()
            .is_some_and(|s| s.text.contains("no theme named `no-such-theme`"))
    );
}

#[test]
fn the_wrapped_scene_draws_live_stats_for_the_export() {
    use crate::scenes::{WrappedSource, apply_wrapped};
    use zeile_services::{ActivityEvent, StatsStore};
    let dir = test_dir("wrapped-live");
    let db = dir.join("stats.db");
    {
        let store = StatsStore::open(&db).unwrap();
        let now = i64::try_from(crate::studio::now_ms()).unwrap();
        let event = ActivityEvent {
            project: "livewire".to_owned(),
            language: "Zig".to_owned(),
            lines_added: 120,
            lines_removed: 8,
            saves: 5,
            active_secs: 3600,
            theme: "tokyo-night".to_owned(),
            keymap: "helix".to_owned(),
        };
        store.record_event_at(now, &event).unwrap();
    }
    let mut c = Controller::new(ControllerOptions::isolated(&dir));

    // On its own the scene shows the seeded sample year.
    c.apply_scene("wrapped");
    let sample = panel_text(&c, "wrapped");
    assert!(
        sample.contains("Your Year Wrapped") && sample.contains("Morrow"),
        "{sample}"
    );

    // The export's child reads the real database, period, and theme instead.
    apply_wrapped(
        &mut c,
        &WrappedSource {
            stats: Some(db),
            period: Some("month".to_owned()),
            theme: Some("tokyo-night".to_owned()),
        },
    );
    let live = panel_text(&c, "wrapped");
    assert!(
        live.contains("Your Month Wrapped") && live.contains("Zig"),
        "{live}"
    );
    assert!(!live.contains("Morrow"), "{live}");
    assert_eq!(c.theme_id, "tokyo-night");

    // A database that is gone and a period nobody knows fall back to the sample year.
    apply_wrapped(
        &mut c,
        &WrappedSource {
            stats: Some(dir.join("missing.db")),
            period: Some("decade".to_owned()),
            theme: Some("no-such-theme".to_owned()),
        },
    );
    let fallback = panel_text(&c, "wrapped");
    assert!(
        fallback.contains("Your Year Wrapped") && fallback.contains("Morrow"),
        "{fallback}"
    );
    assert_eq!(c.theme_id, "zeile-dark");
}

#[test]
fn the_theme_flag_names_a_theme_but_leaves_rune_its_own_values() {
    let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| (*a).to_owned()).collect() };
    let theme = |list: &[&str]| crate::scene_theme(&args(list));
    assert_eq!(theme(&["--snap", "a.png", "--scene", "code"]), None);
    assert_eq!(
        theme(&["--scene", "code", "--theme", "tokyo-night"]).as_deref(),
        Some("tokyo-night")
    );
    assert_eq!(
        theme(&["--theme=catppuccin-mocha"]).as_deref(),
        Some("catppuccin-mocha")
    );
    // `dark` and `light` are Rune's system appearance, not theme names.
    assert_eq!(theme(&["--theme", "light"]), None);
    assert_eq!(theme(&["--theme=dark"]), None);
    assert_eq!(theme(&["--theme"]), None);
    assert_eq!(theme(&["--themes", "x"]), None);
}

/// Wave 6C: the Git Workbench, the Config Studio, live typography, and the two-way
/// `config.mr` sync.
mod wave6c {
    use super::*;
    use zeile_plugin_host::ConfigManager;
    use zeile_protocol::{
        EditorConfig, SETTINGS_CATALOG, SettingCategory, is_rendered_config_mr, render_config_mr,
    };
    use zeile_services::SystemFonts;
    use zeile_ui_rune::{
        GitPromptKind, GitSectionKind, GitWorkbenchCmd, GitWorkbenchFocus, GitWorkbenchTab,
        GitWorkbenchView, SettingsCategoryTab, SettingsCmd, SettingsView,
    };

    use crate::settings::BACKUP_TOAST;

    // ----- helpers ----------------------------------------------------------------------

    fn wb(c: &Controller) -> &GitWorkbenchView {
        c.git_workbench().expect("the Git Workbench is open")
    }

    fn git_cmd(c: &mut Controller, cmd: GitWorkbenchCmd) {
        c.command(UiCommand::Git(cmd));
    }

    fn studio(c: &Controller) -> &SettingsView {
        c.settings_view().expect("the Config Studio is open")
    }

    fn set(c: &mut Controller, cmd: SettingsCmd) {
        c.command(UiCommand::Settings(cmd));
    }

    fn has_toast(c: &Controller, severity: &str, title: &str) -> bool {
        c.toasts()
            .iter()
            .any(|t| t.severity == severity && t.title == title)
    }

    fn sections(c: &Controller) -> Vec<(GitSectionKind, String)> {
        wb(c)
            .status_items
            .iter()
            .map(|i| (i.section, i.path.clone()))
            .collect()
    }

    /// What `config.mr` at `path` evaluates to, read fresh from disk.
    fn config_on_disk(path: &Path) -> EditorConfig {
        let manager = ConfigManager::load_or_default(path);
        assert_eq!(manager.last_error(), None, "config.mr loads");
        manager.config().clone()
    }

    /// A controller whose `config.mr` lives at a path that does not exist yet.
    fn with_config_path(name: &str) -> (Controller, PathBuf, PathBuf) {
        let (dir, file) = workspace();
        let config = test_dir(name).join("zeile").join("config.mr");
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config.clone()),
            ..ControllerOptions::isolated(&dir)
        });
        c.open_path(&file).unwrap();
        (c, config, file)
    }

    /// Replaces the focused buffer's text (Helix: select all, change, type, leave Insert).
    fn replace_text(c: &mut Controller, text: &str) {
        keys(c, "%c");
        c.ime_commit(text);
        keys(c, "\u{1b}");
    }

    const MAIN_TXT: &str = "src/main.txt";

    /// A repository on `main` with one commit, then two separate changes to `src/main.txt`
    /// (two hunks) and an untracked `todo.md`, with the workbench open and loaded.
    fn workbench_repo(name: &str) -> (Controller, PathBuf) {
        let dir = test_dir(name).canonicalize().unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let body: String = (1..=30).map(|n| format!("line {n:02}\n")).collect();
        std::fs::write(dir.join(MAIN_TXT), &body).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        // The workbench commits and stashes as the repository's own user.
        for (key, value) in [
            ("user.name", "zeile"),
            ("user.email", "zeile@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(&dir, &["config", key, value]);
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "init"]);
        let edited = body
            .replace("line 02\n", "line 02 changed\n")
            .replace("line 28\n", "line 28 changed\nline 28b\n");
        std::fs::write(dir.join(MAIN_TXT), edited).unwrap();
        std::fs::write(dir.join("todo.md"), "- [ ] ship\n").unwrap();

        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        host(&mut c, CommandId::OpenGitWorkbench);
        assert_eq!(wb(&c).busy.as_deref(), Some("Loading…"));
        wait_for(&mut c, "the first snapshot and diff", |c| {
            wb(c).busy.is_none() && wb(c).diff_hunks.len() == 2
        });
        (c, dir)
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("run git");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    // ----- the Git Workbench ----------------------------------------------------------

    #[test]
    fn git_workbench_loads_a_snapshot_and_stages_and_unstages_hunks() {
        if !git_available() {
            return;
        }
        let (mut c, _dir) = workbench_repo("wb-hunks");
        let view = wb(&c).clone();
        assert_eq!(view.branch, "main");
        assert_eq!(view.head_subject, "init");
        assert_eq!(view.head_short.len(), 7, "{}", view.head_short);
        assert_eq!(
            sections(&c),
            [
                (GitSectionKind::Unstaged, MAIN_TXT.to_owned()),
                (GitSectionKind::Untracked, "todo.md".to_owned()),
            ]
        );
        assert_eq!(view.status_items[0].status, "M");
        assert_eq!(view.status_items[1].status, "?");
        assert_eq!(view.log.len(), 1);
        assert!(
            view.branches
                .iter()
                .any(|b| b.name == "main" && b.is_current)
        );

        // The selected file's diff loaded by itself, parsed into two hunks.
        assert_eq!(view.selected_index, 0);
        assert_eq!(view.diff_title, MAIN_TXT);
        assert!(!view.diff_staged && !view.diff_binary);
        let first = &view.diff_hunks[0];
        assert!(first.header.starts_with("@@ -1,"), "{}", first.header);
        assert_eq!((first.added, first.removed), (1, 1));
        assert!(
            first.lines.iter().all(|l| !l.text.starts_with("@@")),
            "the @@ line is the card header, not a body line"
        );
        assert_eq!(
            (view.diff_hunks[1].added, view.diff_hunks[1].removed),
            (2, 1)
        );
        assert_eq!(
            (view.status_items[0].added, view.status_items[0].removed),
            (Some(3), Some(2)),
            "the selected row shows the diff's totals"
        );

        // Stage the first hunk: the file is now staged and unstaged at once.
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff));
        git_cmd(&mut c, GitWorkbenchCmd::StageHunk(first.index));
        assert_eq!(wb(&c).busy.as_deref(), Some("Stage hunk…"));
        wait_for(&mut c, "the hunk to be staged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 1 && wb(c).diff_hunks.len() == 1
        });
        assert_eq!(
            sections(&c),
            [
                (GitSectionKind::Staged, MAIN_TXT.to_owned()),
                (GitSectionKind::Unstaged, MAIN_TXT.to_owned()),
                (GitSectionKind::Untracked, "todo.md".to_owned()),
            ]
        );
        assert!(has_toast(&c, "success", "Stage hunk"), "{:?}", c.toasts());
        // The selection stayed on the unstaged entry, whose diff is the hunk that is left.
        assert_eq!(wb(&c).selected_index, 1);
        assert!(!wb(&c).diff_staged);
        assert!(wb(&c).diff_hunks[0].header.starts_with("@@ -25,"));
        // The sidebar's status follows without being asked.
        wait_for(&mut c, "the sidebar git status", |c| {
            c.git_status.iter().any(|e| e.path == MAIN_TXT && e.staged)
        });

        // The staged entry shows the staged side; its hunk unstages.
        git_cmd(&mut c, GitWorkbenchCmd::SelectIndex(0));
        assert!(wb(&c).diff_hunks.is_empty(), "a new file empties the pane");
        wait_for(&mut c, "the staged diff", |c| {
            wb(c).diff_staged && wb(c).diff_hunks.len() == 1
        });
        // A stage command for the staged side does nothing.
        let staged_hunk = wb(&c).diff_hunks[0].index;
        git_cmd(&mut c, GitWorkbenchCmd::StageHunk(staged_hunk));
        assert!(wb(&c).busy.is_none());
        git_cmd(&mut c, GitWorkbenchCmd::UnstageHunk(staged_hunk));
        wait_for(&mut c, "the hunk to be unstaged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 0 && wb(c).diff_hunks.len() == 2
        });
        assert!(has_toast(&c, "success", "Unstage hunk"), "{:?}", c.toasts());
        assert_eq!(wb(&c).selected_index, 0);
        assert!(!wb(&c).diff_staged);

        // Whole files: stage, then unstage with the staged row selected.
        git_cmd(&mut c, GitWorkbenchCmd::StageAll);
        wait_for(&mut c, "everything staged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 2
        });
        git_cmd(&mut c, GitWorkbenchCmd::SelectIndex(0));
        git_cmd(&mut c, GitWorkbenchCmd::UnstageSelected);
        wait_for(&mut c, "one file unstaged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 1
        });
        git_cmd(&mut c, GitWorkbenchCmd::UnstageAll);
        wait_for(&mut c, "nothing staged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 0
        });

        // Moving in the list loads the next file's diff; in the diff it moves by hunk.
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List));
        git_cmd(&mut c, GitWorkbenchCmd::SelectIndex(0));
        wait_for(&mut c, "the unstaged diff", |c| wb(c).diff_hunks.len() == 2);
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff));
        git_cmd(&mut c, GitWorkbenchCmd::Move(1));
        assert_eq!(wb(&c).selected_hunk, wb(&c).diff_hunks[1].index);
        git_cmd(&mut c, GitWorkbenchCmd::Move(5));
        assert_eq!(wb(&c).selected_hunk, wb(&c).diff_hunks[1].index);
        let top = wb(&c).diff_hunks[0].index;
        git_cmd(&mut c, GitWorkbenchCmd::SelectHunk(top));
        assert_eq!(wb(&c).selected_hunk, wb(&c).diff_hunks[0].index);
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List));
        git_cmd(&mut c, GitWorkbenchCmd::Move(1));
        assert_eq!(wb(&c).selected_index, 1);
        wait_for(&mut c, "the untracked file's diff", |c| {
            wb(c).diff_title == "todo.md" && wb(c).diff_hunks.len() == 1
        });
        assert_eq!(wb(&c).diff_hunks[0].added, 1);
        git_cmd(&mut c, GitWorkbenchCmd::Move(-10));
        assert_eq!(wb(&c).selected_index, 0);

        git_cmd(&mut c, GitWorkbenchCmd::ToggleHelp);
        assert!(wb(&c).show_help);
        git_cmd(&mut c, GitWorkbenchCmd::ToggleHelp);
        git_cmd(&mut c, GitWorkbenchCmd::Refresh);
        assert_eq!(wb(&c).busy.as_deref(), Some("Refreshing…"));
        wait_for(&mut c, "the refresh", |c| wb(c).busy.is_none());
        git_cmd(&mut c, GitWorkbenchCmd::Close);
        assert!(c.git_workbench().is_none());
    }

    /// What another program writes shows without a key press, and a burst is read once.
    #[test]
    fn an_open_git_workbench_follows_the_files() {
        if !git_available() {
            return;
        }
        let (mut c, dir) = workbench_repo("wb-follow");
        assert_eq!(c.next_git_refresh(), None);
        for i in 0..5 {
            let path = dir.join(format!("new{i}.md"));
            std::fs::write(&path, "new\n").unwrap();
            c.on_file_changed(&path, zeile_services::WatchEventKind::Created);
        }
        assert!(c.next_git_refresh().is_some(), "a window at rest wakes");
        wait_for(&mut c, "the new files", |c| wb(c).status_items.len() == 7);
        assert_eq!(c.next_git_refresh(), None, "once is enough");

        // The same files with other text: the diff on screen follows.
        let body = std::fs::read_to_string(dir.join(MAIN_TXT)).unwrap();
        let body = body.replace("line 15\n", "line 15 changed\n");
        std::fs::write(dir.join(MAIN_TXT), body).unwrap();
        c.on_file_changed(
            &dir.join(MAIN_TXT),
            zeile_services::WatchEventKind::Modified,
        );
        wait_for(&mut c, "the third hunk", |c| wb(c).diff_hunks.len() == 3);

        host(&mut c, CommandId::OpenGitWorkbench);
        c.close_git_workbench();
        c.on_file_changed(
            &dir.join(MAIN_TXT),
            zeile_services::WatchEventKind::Modified,
        );
        assert_eq!(c.next_git_refresh(), None, "nobody looks");
    }

    #[test]
    fn git_workbench_commits_branches_and_stashes() {
        if !git_available() {
            return;
        }
        let (mut c, dir) = workbench_repo("wb-commit");

        // Commit: a subject is required, and so is something staged.
        git_cmd(&mut c, GitWorkbenchCmd::OpenCommitComposer);
        git_cmd(&mut c, GitWorkbenchCmd::CommitSubmit);
        assert!(wb(&c).composer.is_some(), "no subject: the composer stays");
        git_cmd(&mut c, GitWorkbenchCmd::ComposerSubject("feat: x".into()));
        git_cmd(&mut c, GitWorkbenchCmd::CommitSubmit);
        assert!(
            wb(&c).composer.is_some(),
            "nothing staged: the composer stays"
        );
        assert!(has_toast(&c, "warning", "Nothing staged"));
        git_cmd(&mut c, GitWorkbenchCmd::CommitCancel);
        assert!(wb(&c).composer.is_none());

        git_cmd(&mut c, GitWorkbenchCmd::StageSelected);
        wait_for(&mut c, "the file to be staged", |c| {
            wb(c).busy.is_none() && wb(c).staged_count() == 1
        });
        git_cmd(&mut c, GitWorkbenchCmd::OpenCommitComposer);
        assert_eq!(wb(&c).composer.as_ref().map(|k| k.staged_count), Some(1));
        git_cmd(
            &mut c,
            GitWorkbenchCmd::ComposerSubject("feat: change two lines".into()),
        );
        git_cmd(&mut c, GitWorkbenchCmd::ComposerFocusBody(true));
        assert!(wb(&c).composer.as_ref().is_some_and(|k| k.focus_body));
        git_cmd(
            &mut c,
            GitWorkbenchCmd::ComposerBody("Lines 2 and 28.".into()),
        );
        git_cmd(&mut c, GitWorkbenchCmd::CommitSubmit);
        assert!(wb(&c).composer.is_none());
        assert_eq!(wb(&c).busy.as_deref(), Some("Committing…"));
        wait_for(&mut c, "the commit", |c| {
            wb(c).busy.is_none() && wb(c).head_subject == "feat: change two lines"
        });
        assert_eq!(
            git_out(&dir, &["log", "-1", "--format=%s|%b"]).trim(),
            "feat: change two lines|Lines 2 and 28."
        );
        assert_eq!(wb(&c).staged_count(), 0);
        assert_eq!(wb(&c).log.len(), 2);
        let toast = c
            .toasts()
            .iter()
            .find(|t| t.title.starts_with("Committed "))
            .cloned()
            .expect("the commit toast");
        assert_eq!(toast.detail, "feat: change two lines");
        assert_eq!(toast.title, format!("Committed {}", wb(&c).head_short));

        // Amending starts from the message it replaces.
        git_cmd(&mut c, GitWorkbenchCmd::OpenCommitComposer);
        git_cmd(&mut c, GitWorkbenchCmd::ToggleAmend);
        let composer = wb(&c).composer.clone().expect("the composer");
        assert!(composer.amend);
        assert_eq!(composer.subject, "feat: change two lines");
        git_cmd(&mut c, GitWorkbenchCmd::CommitCancel);

        // The Log tab previews the selected commit as hunks that name their file.
        git_cmd(&mut c, GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Log));
        assert_eq!(wb(&c).selected_index, 0);
        wait_for(&mut c, "the commit diff", |c| wb(c).diff_hunks.len() == 2);
        assert!(wb(&c).diff_title.ends_with("feat: change two lines"));
        assert!(
            wb(&c)
                .diff_hunks
                .iter()
                .all(|h| h.file_path.as_deref() == Some(MAIN_TXT))
        );
        assert_eq!(
            wb(&c)
                .diff_hunks
                .iter()
                .map(|h| h.index)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        git_cmd(&mut c, GitWorkbenchCmd::Move(1));
        wait_for(&mut c, "the first commit's diff", |c| {
            wb(c).diff_title.ends_with("init") && !wb(c).diff_hunks.is_empty()
        });

        // A new branch is created and checked out; the status bar follows.
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Branches),
        );
        assert!(wb(&c).diff_hunks.is_empty(), "branches have no diff");
        git_cmd(&mut c, GitWorkbenchCmd::OpenNewBranch);
        assert_eq!(
            wb(&c).prompt.as_ref().map(|p| p.kind.clone()),
            Some(GitPromptKind::NewBranch)
        );
        git_cmd(&mut c, GitWorkbenchCmd::PromptSubmit);
        assert!(wb(&c).prompt.is_some(), "an empty name keeps the prompt");
        git_cmd(&mut c, GitWorkbenchCmd::PromptInput("feature-x".into()));
        git_cmd(&mut c, GitWorkbenchCmd::PromptSubmit);
        assert!(wb(&c).prompt.is_none());
        wait_for(&mut c, "the new branch", |c| {
            wb(c).busy.is_none() && wb(c).branch == "feature-x"
        });
        assert!(
            wb(&c)
                .branches
                .iter()
                .any(|b| b.name == "feature-x" && b.is_current)
        );
        assert_eq!(c.chrome().branch, "feature-x");
        assert_eq!(
            git_out(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "feature-x"
        );
        git_cmd(&mut c, GitWorkbenchCmd::CheckoutBranch("main".into()));
        wait_for(&mut c, "the checkout", |c| {
            wb(c).busy.is_none() && wb(c).branch == "main"
        });
        assert_eq!(c.chrome().branch, "main");
        git_cmd(&mut c, GitWorkbenchCmd::DeleteBranch("feature-x".into()));
        wait_for(&mut c, "the branch to be deleted", |c| {
            wb(c).busy.is_none() && wb(c).branches.iter().all(|b| b.name != "feature-x")
        });

        // Stash the untracked file away and pop it back.
        git_cmd(&mut c, GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Stashes));
        git_cmd(&mut c, GitWorkbenchCmd::OpenStashPush);
        git_cmd(&mut c, GitWorkbenchCmd::PromptInput("wip notes".into()));
        git_cmd(&mut c, GitWorkbenchCmd::PromptSubmit);
        wait_for(&mut c, "the stash", |c| {
            wb(c).busy.is_none() && wb(c).stashes.len() == 1
        });
        assert!(wb(&c).status_items.is_empty());
        assert!(!dir.join("todo.md").exists());
        assert!(wb(&c).stashes[0].message.contains("wip notes"));
        assert_eq!(wb(&c).stashes[0].selector, "stash@{0}");
        git_cmd(&mut c, GitWorkbenchCmd::StashApply(0));
        wait_for(&mut c, "the stash to apply", |c| {
            wb(c).busy.is_none() && wb(c).status_items.len() == 1
        });
        assert_eq!(wb(&c).stashes.len(), 1, "apply keeps the stash");
        std::fs::remove_file(dir.join("todo.md")).unwrap();
        git_cmd(&mut c, GitWorkbenchCmd::StashPop(0));
        wait_for(&mut c, "the stash to pop", |c| {
            wb(c).busy.is_none() && wb(c).stashes.is_empty()
        });
        assert!(dir.join("todo.md").is_file());
        assert_eq!(
            sections(&c),
            [(GitSectionKind::Untracked, "todo.md".to_owned())]
        );
        git_cmd(&mut c, GitWorkbenchCmd::OpenStashPush);
        git_cmd(&mut c, GitWorkbenchCmd::PromptSubmit);
        wait_for(&mut c, "a second stash", |c| {
            wb(c).busy.is_none() && wb(c).stashes.len() == 1
        });
        git_cmd(&mut c, GitWorkbenchCmd::StashDrop(0));
        wait_for(&mut c, "the stash to drop", |c| {
            wb(c).busy.is_none() && wb(c).stashes.is_empty()
        });

        // A failing action says why and leaves the workbench usable.
        git_cmd(
            &mut c,
            GitWorkbenchCmd::CheckoutBranch("no-such-branch".into()),
        );
        wait_for(&mut c, "the failed checkout", |c| wb(c).busy.is_none());
        assert!(
            has_toast(&c, "error", "Checkout no-such-branch failed"),
            "{:?}",
            c.toasts()
        );
        assert_eq!(wb(&c).branch, "main");
    }

    #[test]
    fn git_workbench_discards_and_opens_the_selected_file_on_its_hunk() {
        if !git_available() {
            return;
        }
        let (mut c, dir) = workbench_repo("wb-open");

        // Discarding asks first; cancelling changes nothing.
        let second = wb(&c).diff_hunks[1].index;
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff));
        git_cmd(&mut c, GitWorkbenchCmd::RequestDiscardHunk(second));
        assert!(matches!(
            wb(&c).prompt.as_ref().map(|p| &p.kind),
            Some(GitPromptKind::ConfirmDiscard { is_hunk: true, label }) if label.starts_with(MAIN_TXT)
        ));
        git_cmd(&mut c, GitWorkbenchCmd::PromptCancel);
        assert!(wb(&c).prompt.is_none());
        git_cmd(&mut c, GitWorkbenchCmd::ConfirmDiscard);
        assert!(wb(&c).busy.is_none(), "nothing is pending after a cancel");

        git_cmd(&mut c, GitWorkbenchCmd::RequestDiscardHunk(second));
        git_cmd(&mut c, GitWorkbenchCmd::ConfirmDiscard);
        assert!(wb(&c).prompt.is_none());
        wait_for(&mut c, "the hunk to be discarded", |c| {
            wb(c).busy.is_none() && wb(c).diff_hunks.len() == 1
        });
        let text = std::fs::read_to_string(dir.join(MAIN_TXT)).unwrap();
        assert!(text.contains("line 02 changed\n") && text.contains("line 28\nline 29\n"));
        assert!(has_toast(&c, "success", "Discard hunk"));

        // An untracked file is deleted by a confirmed discard.
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::List));
        git_cmd(&mut c, GitWorkbenchCmd::SelectIndex(1));
        git_cmd(&mut c, GitWorkbenchCmd::RequestDiscard);
        assert_eq!(
            wb(&c).prompt.as_ref().map(|p| p.kind.clone()),
            Some(GitPromptKind::ConfirmDiscard {
                label: "todo.md".into(),
                is_hunk: false
            })
        );
        git_cmd(&mut c, GitWorkbenchCmd::PromptSubmit);
        wait_for(&mut c, "the file to be discarded", |c| {
            wb(c).busy.is_none() && wb(c).status_items.len() == 1
        });
        assert!(!dir.join("todo.md").exists());

        // Enter on the diff opens the file on the selected hunk and closes the workbench.
        wait_for(&mut c, "the remaining diff", |c| {
            wb(c).diff_hunks.len() == 1
        });
        git_cmd(&mut c, GitWorkbenchCmd::SetFocus(GitWorkbenchFocus::Diff));
        git_cmd(&mut c, GitWorkbenchCmd::OpenSelectedInEditor);
        assert!(c.git_workbench().is_none());
        let active = c.ws.active_buffer_id();
        let path = c
            .text_doc(active)
            .and_then(|d| d.path())
            .map(Path::to_path_buf);
        assert_eq!(path.as_deref(), Some(dir.join(MAIN_TXT).as_path()));
        assert_eq!(c.cursor_line(active), 1, "the changed line 2");

        // The rail button (and `space G`) toggles; opening one canvas closes the other.
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git_workbench().is_some());
        host(&mut c, CommandId::OpenSettings);
        assert!(c.git_workbench().is_none() && c.settings_view().is_some());
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git_workbench().is_some() && c.settings_view().is_none());
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git_workbench().is_none());
    }

    #[test]
    fn git_workbench_outside_a_repository_says_so() {
        if !git_available() {
            return;
        }
        let dir = test_dir("wb-no-repo");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        host(&mut c, CommandId::OpenGitWorkbench);
        wait_for(&mut c, "the answer", |c| wb(c).busy.is_none());
        assert!(wb(&c).status_items.is_empty() && wb(&c).branch.is_empty());
        let toast = c.toasts().last().cloned().expect("a toast");
        assert_eq!(
            (toast.severity.as_str(), toast.title.as_str()),
            ("warning", "Git Workbench")
        );
        assert!(toast.detail.contains("not a git repository"), "{toast:?}");
        // Nothing to act on: commands are harmless.
        git_cmd(&mut c, GitWorkbenchCmd::StageSelected);
        git_cmd(&mut c, GitWorkbenchCmd::OpenSelectedInEditor);
        git_cmd(&mut c, GitWorkbenchCmd::Move(3));
        assert!(c.git_workbench().is_some());
    }

    // ----- the Config Studio and config.mr ---------------------------------------------

    #[test]
    fn config_studio_writes_config_mr_and_applies_every_change_live() {
        let (mut c, config, _file) = with_config_path("studio");
        assert!(!config.exists());
        host(&mut c, CommandId::OpenSettings);
        let view = studio(&c).clone();
        assert_eq!(view.config, *c.config.config());
        assert_eq!(view.rendered_mr, render_config_mr(c.config.config()));
        assert!(!view.is_handwritten_source);
        assert!(
            view.config_path.ends_with("config.mr"),
            "{}",
            view.config_path
        );
        assert_eq!(view.tab, SettingsCategoryTab::All);
        assert_eq!(
            (view.resolved_mono.as_str(), view.resolved_ui.as_str()),
            AUTO_FAMILIES
        );

        // A toggle writes the file, applies at once, and says so.
        assert!(c.view_prefs().ligatures);
        let before = c.version();
        set(&mut c, SettingsCmd::Toggle("ligatures".into()));
        assert!(!c.view_prefs().ligatures, "applied live");
        assert!(c.version() > before, "the canvas redraws");
        let written = std::fs::read_to_string(&config).expect("config.mr was written");
        assert!(is_rendered_config_mr(&written));
        assert!(written.contains("ligatures: false,"), "{written}");
        assert!(
            !config_on_disk(&config).ligatures,
            "it round-trips through Morrow"
        );
        assert_eq!(studio(&c).rendered_mr, written, "the preview is the file");
        assert!(!studio(&c).config.ligatures);
        let toast = c.toasts().last().cloned().expect("a toast");
        assert_eq!(
            (
                toast.severity.as_str(),
                toast.title.as_str(),
                toast.detail.as_str()
            ),
            ("success", "Font ligatures: OFF", "Saved to config.mr")
        );

        // Steppers move by the given delta and stop at the ends of their range.
        set(
            &mut c,
            SettingsCmd::Step {
                id: "font_size".into(),
                delta: 1,
            },
        );
        set(
            &mut c,
            SettingsCmd::Step {
                id: "font_size".into(),
                delta: 1,
            },
        );
        assert!((c.view_prefs().font_size - 16.0).abs() < f32::EPSILON);
        assert_eq!(config_on_disk(&config).font_size, 16);
        assert!(has_toast(&c, "success", "Font size: 16pt"));
        assert!(
            !has_toast(&c, "success", "Font size: 15pt"),
            "one toast per setting, not one per press"
        );
        set(
            &mut c,
            SettingsCmd::Step {
                id: "font_size".into(),
                delta: 100,
            },
        );
        assert_eq!(config_on_disk(&config).font_size, 28);
        set(
            &mut c,
            SettingsCmd::Step {
                id: "line_height_pct".into(),
                delta: -5,
            },
        );
        assert_eq!(c.view_prefs().line_height_pct, 140);
        set(
            &mut c,
            SettingsCmd::Step {
                id: "zen_width".into(),
                delta: 20,
            },
        );
        assert_eq!(c.zen_width, 800);

        // Choices, fonts, and the theme are strings.
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "font_family".into(),
                value: "Fira Code".into(),
            },
        );
        assert_eq!(c.view_prefs().mono_family, "Fira Code");
        assert_eq!(studio(&c).resolved_mono, "Fira Code");
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "keymap".into(),
                value: "emacs".into(),
            },
        );
        assert_eq!(c.ws.keymap().preset(), KeymapPreset::Emacs);
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "theme".into(),
                value: "light".into(),
            },
        );
        assert_eq!(c.theme_id, "zeile-light");
        // A value the setting rejects changes nothing and says why.
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "keymap".into(),
                value: "vim".into(),
            },
        );
        assert_eq!(config_on_disk(&config).keymap, "emacs");
        assert!(
            has_toast(&c, "error", "Keymap not changed"),
            "{:?}",
            c.toasts()
        );

        // A text setting is edited as a draft and applied on commit.
        set(&mut c, SettingsCmd::BeginTextEdit("agent_command".into()));
        assert_eq!(studio(&c).editing_text_id.as_deref(), Some("agent_command"));
        set(
            &mut c,
            SettingsCmd::TextDraftInput("claude \"unclosed".into()),
        );
        set(&mut c, SettingsCmd::CommitTextEdit);
        assert!(
            studio(&c).editing_text_id.is_some(),
            "a rejected value keeps the edit open"
        );
        set(&mut c, SettingsCmd::TextDraftInput("claude -p".into()));
        set(&mut c, SettingsCmd::CommitTextEdit);
        assert_eq!(studio(&c).editing_text_id, None);
        assert_eq!(config_on_disk(&config).agent_command, ["claude", "-p"]);
        set(&mut c, SettingsCmd::BeginTextEdit("agent_command".into()));
        assert_eq!(studio(&c).text_draft, "claude -p");
        set(&mut c, SettingsCmd::CancelTextEdit);
        assert_eq!(studio(&c).editing_text_id, None);

        // The view-only actions.
        set(&mut c, SettingsCmd::FocusSetting(Some("font_size".into())));
        assert_eq!(studio(&c).focused_setting_id.as_deref(), Some("font_size"));
        set(&mut c, SettingsCmd::QueryInput("nerd".into()));
        assert_eq!(studio(&c).query, "nerd");
        assert_eq!(studio(&c).focused_setting_id, None);
        set(&mut c, SettingsCmd::QueryInput(String::new()));
        set(
            &mut c,
            SettingsCmd::SetTab(SettingsCategoryTab::MorrowSource),
        );
        assert_eq!(studio(&c).tab, SettingsCategoryTab::MorrowSource);

        // Reset puts every setting back and keeps what is not a setting.
        set(&mut c, SettingsCmd::ResetDefaults);
        let reset = config_on_disk(&config);
        let defaults = EditorConfig::default();
        for setting in SETTINGS_CATALOG {
            assert_eq!(
                reset.setting_value(setting.id),
                defaults.setting_value(setting.id),
                "{}",
                setting.id
            );
        }
        assert_eq!(reset.keybindings, c.config.config().keybindings);
        assert!(
            !reset.keybindings.is_empty(),
            "key bindings are not settings"
        );
        assert_eq!(c.view_prefs(), default_prefs());
        assert_eq!(c.theme_id, "zeile-dark");
        assert_eq!(c.ws.keymap().preset(), KeymapPreset::Helix);
        assert!(has_toast(&c, "success", "Settings reset to defaults"));

        set(&mut c, SettingsCmd::Close);
        assert!(c.settings_view().is_none());
        // Closed, its commands do nothing.
        set(&mut c, SettingsCmd::Toggle("ligatures".into()));
        assert!(c.view_prefs().ligatures);
    }

    #[test]
    fn a_handwritten_config_is_backed_up_once_before_zeile_rewrites_it() {
        let (dir, file) = workspace();
        let config = config_file(&dir, "theme: \"light\", font_size: 15");
        let original = std::fs::read_to_string(&config).unwrap();
        let backup = dir.join("config.mr.bak");
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config.clone()),
            ..ControllerOptions::isolated(&dir)
        });
        c.open_path(&file).unwrap();
        assert_eq!(c.theme_id, "zeile-light");

        host(&mut c, CommandId::OpenSettings);
        assert!(studio(&c).is_handwritten_source);
        assert!(!backup.exists(), "opening the studio writes nothing");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

        set(&mut c, SettingsCmd::Toggle("relative_numbers".into()));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        assert!(has_toast(&c, "info", BACKUP_TOAST), "{:?}", c.toasts());
        let rewritten = std::fs::read_to_string(&config).unwrap();
        assert!(is_rendered_config_mr(&rewritten));
        let now = config_on_disk(&config);
        assert_eq!(
            (now.theme.as_str(), now.font_size),
            ("light", 15),
            "the rest is kept"
        );
        assert!(now.relative_numbers && c.view_prefs().relative_numbers);
        assert_eq!(c.theme_id, "zeile-light");
        assert!(!studio(&c).is_handwritten_source);

        // A rendered file needs no backup, and an existing backup is never overwritten.
        while !c.toasts().is_empty() {
            c.command(UiCommand::DismissToast(0));
        }
        set(&mut c, SettingsCmd::Toggle("indent_guides".into()));
        assert!(!has_toast(&c, "info", BACKUP_TOAST));
        std::fs::write(&config, &original).unwrap();
        c.reload_config();
        assert!(studio(&c).is_handwritten_source, "hand-written again");
        set(&mut c, SettingsCmd::Toggle("indent_guides".into()));
        assert!(!has_toast(&c, "info", BACKUP_TOAST));
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            original,
            "the first backup stays"
        );
        assert!(!dir.join("config.mr.bak2").exists(), "it is the same text");
        assert!(studio(&c).was_handwritten, "the words about it stay");

        // Another text of the user's is not lost either.
        let other = original.replace("15", "17");
        std::fs::write(&config, &other).unwrap();
        c.reload_config();
        set(&mut c, SettingsCmd::Toggle("indent_guides".into()));
        assert!(has_toast(&c, "info", BACKUP_TOAST));
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("config.mr.bak"), original);
        assert_eq!(read("config.mr.bak2"), other);
        assert!(is_rendered_config_mr(
            &std::fs::read_to_string(&config).unwrap()
        ));
    }

    #[test]
    fn saving_config_mr_in_a_pane_applies_it_live() {
        let (dir, file) = workspace();
        let config = config_file(&dir, "theme: \"dark\"");
        let original = std::fs::read_to_string(&config).unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config.clone()),
            ..ControllerOptions::isolated(&dir)
        });
        c.open_path(&file).unwrap();

        // `space h c` opens the existing file as it is; nothing is rewritten.
        host(&mut c, CommandId::OpenSettings);
        set(&mut c, SettingsCmd::OpenConfigSource);
        assert!(
            c.settings_view().is_none(),
            "the studio makes way for the file"
        );
        let active = c.ws.active_buffer_id();
        let path = c
            .text_doc(active)
            .and_then(|d| d.path())
            .map(Path::to_path_buf);
        assert_eq!(path.as_deref(), Some(config.as_path()));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        assert!(!dir.join("config.mr.bak").exists());

        replace_text(
            &mut c,
            "import editor\n\npub fn config() -> editor.EditorConfig {\n    editor.EditorConfig(\n        theme: \"light\",\n        keymap: \"emacs\",\n        font_size: 18,\n        line_height_pct: 160,\n        ligatures: false,\n        font_family: \"Fira Code\",\n    )\n}\n",
        );
        assert_eq!(c.theme_id, "zeile-dark", "nothing applies before the save");
        keys(&mut c, ":w\n");
        assert_eq!(c.theme_id, "zeile-light");
        assert_eq!(c.ws.keymap().preset(), KeymapPreset::Emacs);
        let prefs = c.view_prefs();
        assert!((prefs.font_size - 18.0).abs() < f32::EPSILON);
        assert_eq!(prefs.line_height_pct, 160);
        assert!(!prefs.ligatures);
        assert_eq!(prefs.mono_family, "Fira Code");
        assert_eq!(status_text(&c), "config reloaded");
        assert!(has_toast(&c, "success", "config.mr applied"));

        // The Config Studio shows the saved file, and knows it is hand-written.
        host(&mut c, CommandId::OpenSettings);
        assert_eq!(studio(&c).config.font_size, 18);
        assert!(studio(&c).is_handwritten_source);
        set(&mut c, SettingsCmd::Close);

        // A broken save keeps the last good config and reports the error.
        c.ws.set_keymap(zeile_core::Keymap::for_preset(KeymapPreset::Helix));
        replace_text(&mut c, "pub fn config( {");
        keys(&mut c, ":w\n");
        assert_eq!(c.theme_id, "zeile-light");
        assert!((c.view_prefs().font_size - 18.0).abs() < f32::EPSILON);
        assert!(
            c.toasts().iter().any(|t| t.severity == "error"),
            "{:?}",
            c.toasts()
        );
    }

    #[test]
    fn edit_config_source_creates_the_file_and_a_settings_write_reloads_its_buffer() {
        let (mut c, config, _file) = with_config_path("edit-source");
        host(&mut c, CommandId::EditConfigSource);
        let written = std::fs::read_to_string(&config).expect("config.mr was created");
        assert_eq!(written, render_config_mr(c.config.config()));
        assert!(has_toast(&c, "info", "Created config.mr"));
        let active = c.ws.active_buffer_id();
        let doc = c.text_doc(active).expect("a text buffer");
        assert_eq!(doc.path(), Some(config.as_path()));
        assert_eq!(doc.text().to_string(), written);

        // A setting changed elsewhere shows up in the open, unmodified buffer.
        host(&mut c, CommandId::ToggleLigatures);
        let doc = c.text_doc(active).expect("a text buffer");
        assert!(doc.text().to_string().contains("ligatures: false,"));
        assert!(!doc.is_modified());

        // Without a config path there is nothing to open.
        let (dir, _) = workspace();
        let mut bare = Controller::new(ControllerOptions::isolated(&dir));
        host(&mut bare, CommandId::EditConfigSource);
        assert!(has_toast(&bare, "warning", "No config.mr to edit"));
        // Settings still apply, for the session.
        host(&mut bare, CommandId::ToggleLigatures);
        assert!(!bare.view_prefs().ligatures);
        assert_eq!(
            bare.toasts().last().map(|t| t.detail.as_str()),
            Some("Applied for this session")
        );
    }

    /// Looks at the watched files without the pause between two looks.
    fn look_at_files(c: &mut Controller) {
        c.check_hot_reload();
        c.poll(0.0);
    }

    #[test]
    fn the_watcher_stays_quiet_about_zeiles_own_write_and_applies_a_foreign_one() {
        let (mut c, config, _file) = with_config_path("watcher");
        host(&mut c, CommandId::ToggleNerdFont);
        assert!(!c.view_prefs().nerd_font);
        while !c.toasts().is_empty() {
            c.command(UiCommand::DismissToast(0));
        }
        c.ws.clear_status();
        let generation = c.config.generation();

        // The hot-reload check sees a file it already knows.
        look_at_files(&mut c);
        assert_eq!(c.config.generation(), generation, "no second reload");
        assert!(c.toasts().is_empty(), "{:?}", c.toasts());
        assert_eq!(status_text(&c), "");

        // The same content written again by someone else (a sync tool): reloaded, but
        // nothing changed, so nothing is said and the chosen theme stays.
        c.command(UiCommand::SelectTheme("tokyo-night".into()));
        while !c.toasts().is_empty() {
            c.command(UiCommand::DismissToast(0));
        }
        c.ws.clear_status();
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, &text).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&config)
            .unwrap()
            .set_modified(later)
            .unwrap();
        look_at_files(&mut c);
        assert!(c.toasts().is_empty(), "{:?}", c.toasts());
        assert_eq!(status_text(&c), "");
        assert_eq!(c.theme_id, "tokyo-night");

        // A real change from outside applies live, with the Config Studio open.
        host(&mut c, CommandId::OpenSettings);
        std::fs::write(
            &config,
            "import editor\n\npub fn config() -> editor.EditorConfig {\n    editor.EditorConfig(theme: \"light\", font_size: 20)\n}\n",
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&config)
            .unwrap()
            .set_modified(later + Duration::from_secs(5))
            .unwrap();
        look_at_files(&mut c);
        assert_eq!(c.theme_id, "zeile-light");
        assert!((c.view_prefs().font_size - 20.0).abs() < f32::EPSILON);
        assert_eq!(studio(&c).config.font_size, 20);
        assert!(studio(&c).is_handwritten_source);
        assert_eq!(status_text(&c), "config reloaded");
    }

    #[test]
    fn the_theme_picker_from_the_studio_writes_the_theme_and_returns_to_it() {
        let (mut c, config, _file) = with_config_path("studio-theme");
        host(&mut c, CommandId::OpenSettings);

        // Escape restores the theme and leaves the studio open.
        set(&mut c, SettingsCmd::OpenThemePicker);
        assert!(matches!(c.overlay(), Some(UiOverlay::ThemePicker(_))));
        keys(&mut c, "tokyo");
        assert_ne!(c.theme_id, "zeile-dark", "the picker previews");
        keys(&mut c, "\u{1b}");
        assert!(c.overlay().is_none());
        assert_eq!(c.theme_id, "zeile-dark");
        assert!(c.settings_view().is_some());
        assert!(!config.exists(), "nothing was picked, nothing was written");

        // A pick is a setting: written, applied, and shown in the studio.
        set(&mut c, SettingsCmd::OpenThemePicker);
        keys(&mut c, "tokyo");
        let picked = c.theme_id.clone();
        keys(&mut c, "\n");
        assert!(c.overlay().is_none());
        assert!(c.settings_view().is_some(), "back in the studio");
        assert_eq!(c.theme_id, picked);
        assert_eq!(config_on_disk(&config).theme, picked);
        assert_eq!(studio(&c).config.theme, picked);
        assert_eq!(c.chosen_theme, None, "config.mr holds the choice");
        assert!(
            has_toast(&c, "success", "Color theme: Tokyo Night"),
            "{:?}",
            c.toasts()
        );
    }

    #[test]
    fn a_rendered_config_leaves_the_default_bindings_to_the_keymap_home() {
        let (mut c, config, _file) = with_config_path("studio-keymap");
        // Picking Doom in the studio writes the default bindings out with it. They must
        // not override Doom's own `SPC f` group.
        host(&mut c, CommandId::OpenSettings);
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "keymap".into(),
                value: "doom".into(),
            },
        );
        set(&mut c, SettingsCmd::Close);
        assert_eq!(c.ws.keymap().preset(), KeymapPreset::Doom);
        assert!(
            std::fs::read_to_string(&config)
                .unwrap()
                .contains("\"space f\"")
        );
        keys(&mut c, " ff");
        assert_eq!(
            picker(&c).kind,
            PickerKind::Files,
            "SPC f f still finds files"
        );
        assert_eq!(picker(&c).query, "", "the second f was part of the chord");
        keys(&mut c, "\u{1b}");
        keys(&mut c, " fp");
        assert!(
            c.overlay().is_none() && c.settings_view().is_some(),
            "SPC f p: settings"
        );
        set(&mut c, SettingsCmd::Close);
        keys(&mut c, " fP");
        let active = c.ws.active_buffer_id();
        assert_eq!(
            c.text_doc(active).and_then(|d| d.path()),
            Some(config.as_path()),
            "SPC f P: config.mr"
        );

        // The same holds after a restart, when the file is read from disk.
        let (dir, _) = workspace();
        let mut again = Controller::new(ControllerOptions {
            config_path: Some(config),
            ..ControllerOptions::isolated(&dir)
        });
        assert_eq!(again.ws.keymap().preset(), KeymapPreset::Doom);
        keys(&mut again, " ff");
        assert_eq!(picker(&again).kind, PickerKind::Files);
        assert_eq!(picker(&again).query, "");
    }

    // ----- typography ------------------------------------------------------------------

    #[test]
    fn discovered_fonts_resolve_the_auto_families_and_redraw() {
        let (mut c, _config, _file) = with_config_path("fonts");
        assert_eq!(c.view_prefs(), default_prefs(), "no fonts known yet");

        let before = c.version();
        c.set_system_fonts(SystemFonts::from_families([
            ("JetBrainsMono Nerd Font", true),
            ("JetBrains Mono", true),
            ("Fira Code", true),
            ("Inter", false),
            ("DejaVu Sans", false),
        ]));
        assert!(
            c.version() > before,
            "the canvas picks the fonts up at once"
        );
        let prefs = c.view_prefs();
        assert_eq!(prefs.mono_family, "JetBrainsMono Nerd Font");
        assert_eq!(prefs.ui_family, "Inter");
        assert!(prefs.nerd_font_active);
        let (sans, mono) = prefs.font_families();
        assert!(sans.contains("Inter") && mono.contains("JetBrainsMono Nerd Font"));

        // Without Nerd Fonts wanted, `auto` is the plain coding font and no icons draw. On a
        // Mac that is always Menlo.
        host(&mut c, CommandId::ToggleNerdFont);
        let prefs = c.view_prefs();
        let plain = if cfg!(target_os = "macos") {
            AUTO_FAMILIES.0
        } else {
            "JetBrains Mono"
        };
        assert_eq!(prefs.mono_family, plain);
        assert!(!prefs.nerd_font && !prefs.nerd_font_active);
        host(&mut c, CommandId::ToggleNerdFont);

        // A named family is used as written; a Nerd Font that is not installed has no
        // icons to draw.
        host(&mut c, CommandId::OpenSettings);
        assert_eq!(studio(&c).mono_fonts.len(), 3);
        assert_eq!(studio(&c).ui_fonts.len(), 2);
        assert!(studio(&c).mono_fonts.iter().any(|f| f.is_nerd_font));
        assert!(studio(&c).nerd_font_active);
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "font_family".into(),
                value: "Hack Nerd Font".into(),
            },
        );
        assert_eq!(c.view_prefs().mono_family, "Hack Nerd Font");
        assert!(!c.view_prefs().nerd_font_active);
        assert!(!studio(&c).nerd_font_active);
        set(
            &mut c,
            SettingsCmd::SetString {
                id: "font_family".into(),
                value: "auto".into(),
            },
        );
        assert_eq!(studio(&c).resolved_mono, "JetBrainsMono Nerd Font");
    }

    // ----- the palette ------------------------------------------------------------------

    #[test]
    fn the_palette_lists_settings_and_toggles_or_opens_them() {
        let (mut c, config, _file) = with_config_path("palette-settings");

        // `,` lists the whole catalog with live values.
        c.open_palette(",");
        let p = picker(&c);
        assert_eq!(p.title, "Settings");
        assert_eq!(p.rows.len(), SETTINGS_CATALOG.len());
        assert_eq!(p.status, format!("{} settings", SETTINGS_CATALOG.len()));
        let size = p
            .rows
            .iter()
            .find(|r| r.detail == "font_size")
            .expect("font size");
        assert_eq!(
            (
                size.label.as_str(),
                size.category.as_str(),
                size.hint.as_str()
            ),
            ("Font size", "Typography", "14pt")
        );

        // Typing filters by title, field, or keyword.
        keys(&mut c, "liga");
        let p = picker(&c);
        assert_eq!(p.query, ",liga");
        let first = p.rows.first().cloned().expect("a match");
        assert_eq!(
            (
                first.label.as_str(),
                first.detail.as_str(),
                first.hint.as_str()
            ),
            ("Font ligatures", "ligatures", "ON")
        );
        assert!(!first.matched.is_empty(), "the match is highlighted");

        // Enter on a toggle flips it at once: file, editor, toast.
        keys(&mut c, "\n");
        assert!(c.overlay().is_none());
        assert!(!c.view_prefs().ligatures);
        assert!(!config_on_disk(&config).ligatures);
        assert!(has_toast(&c, "success", "Font ligatures: OFF"));
        assert!(c.settings_view().is_none(), "a toggle needs no studio");
        c.open_palette(",liga");
        assert_eq!(picker(&c).rows[0].hint, "OFF", "the value is live");
        keys(&mut c, "\u{1b}");

        // Enter on anything else opens the Config Studio on that setting.
        c.open_palette(",font size");
        assert_eq!(picker(&c).rows[0].detail, "font_size");
        keys(&mut c, "\n");
        let view = studio(&c);
        assert_eq!(
            view.tab,
            SettingsCategoryTab::Category(SettingCategory::Typography)
        );
        assert_eq!(view.focused_setting_id.as_deref(), Some("font_size"));
        set(&mut c, SettingsCmd::Close);

        // The unprefixed palette and `>` list a setting the query names.
        for (input, field) in [
            ("ligatures", "ligatures"),
            ("nerd", "nerd_font"),
            ("font size", "font_size"),
            ("relative", "relative_numbers"),
            (">nerd", "nerd_font"),
            (">relative", "relative_numbers"),
        ] {
            c.open_palette(input);
            let p = picker(&c);
            let row = p
                .rows
                .iter()
                .position(|r| r.detail == field && !r.hint.is_empty());
            assert!(row.is_some(), "`{input}` lists {field}: {:?}", p.rows);
            keys(&mut c, "\u{1b}");
        }
        // A query that names no setting lists none, and an empty `>` is commands only.
        c.open_palette(">");
        let commands = c.palette_rows("");
        let (core, native) = picker(&c).rows.split_at(commands.len());
        assert!(core.iter().eq(commands.iter().map(|(row, _)| row)));
        let mut expected = vec![
            "keyboard_shortcuts",
            "open_file_dialog",
            "open_folder_dialog",
            "agent-new",
            "open_environments",
        ];
        if cfg!(target_os = "macos") {
            expected.insert(3, "check_updates");
            expected.push("install_cli");
        }
        assert_eq!(
            native.iter().map(|r| r.detail.as_str()).collect::<Vec<_>>(),
            expected
        );
        keys(&mut c, "\u{1b}");
        c.open_palette(">split");
        assert!(picker(&c).rows.iter().all(|r| r.detail != "font_size"));
        keys(&mut c, "\u{1b}");

        // Picked from the mixed list, a toggle still flips at once.
        c.open_palette(">relative");
        let at = picker(&c)
            .rows
            .iter()
            .position(|r| r.detail == "relative_numbers")
            .expect("the setting row");
        // The window tells rows with the same words apart by what they run.
        let runs = c.row_action(at);
        assert!(runs.contains("relative_numbers"), "{runs}");
        assert_ne!(runs, c.row_action(at + 1));
        c.command(UiCommand::OverlayPick(at));
        assert!(c.view_prefs().relative_numbers);
        assert!(config_on_disk(&config).relative_numbers);
    }

    // ----- the commands -----------------------------------------------------------------

    #[test]
    fn the_wave_6c_commands_run_from_the_host_keys_and_palette() {
        let (mut c, config, _file) = with_config_path("commands");
        let all = [
            CommandId::OpenGitWorkbench,
            CommandId::OpenSettings,
            CommandId::EditConfigSource,
            CommandId::ToggleLigatures,
            CommandId::ToggleNerdFont,
            CommandId::IncreaseFontSize,
            CommandId::DecreaseFontSize,
            CommandId::ResetFontSize,
        ];
        let palette: Vec<CommandId> = c.palette_rows("").into_iter().map(|(_, cmd)| cmd).collect();
        for cmd in &all {
            assert!(palette.contains(cmd), "{} is in the palette", cmd.name());
        }

        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git_workbench().is_some());
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git_workbench().is_none());

        host(&mut c, CommandId::OpenSettings);
        assert!(c.settings_view().is_some());
        host(&mut c, CommandId::OpenSettings);
        assert!(c.settings_view().is_none());

        host(&mut c, CommandId::ToggleLigatures);
        assert!(!c.view_prefs().ligatures);
        host(&mut c, CommandId::ToggleLigatures);
        assert!(c.view_prefs().ligatures);
        host(&mut c, CommandId::ToggleNerdFont);
        assert!(!c.view_prefs().nerd_font);

        let size = |c: &Controller| c.config.config().font_size;
        host(&mut c, CommandId::IncreaseFontSize);
        host(&mut c, CommandId::IncreaseFontSize);
        assert_eq!(size(&c), 16);
        host(&mut c, CommandId::DecreaseFontSize);
        assert_eq!(size(&c), 15);
        assert_eq!(config_on_disk(&config).font_size, 15);
        host(&mut c, CommandId::ResetFontSize);
        assert_eq!(size(&c), 14);
        assert_eq!(config_on_disk(&config).font_size, 14);
        for _ in 0..40 {
            host(&mut c, CommandId::DecreaseFontSize);
        }
        assert_eq!(size(&c), 10, "the size stops at its minimum");
        host(&mut c, CommandId::ResetFontSize);

        host(&mut c, CommandId::EditConfigSource);
        let active = c.ws.active_buffer_id();
        let path = c
            .text_doc(active)
            .and_then(|d| d.path())
            .map(Path::to_path_buf);
        assert_eq!(path.as_deref(), Some(config.as_path()));
        assert!(
            !status_text(&c).contains("is not available"),
            "{}",
            status_text(&c)
        );

        // The Helix home's keys reach the same commands.
        keys(&mut c, " tl");
        assert!(!c.view_prefs().ligatures, "space t l");
        keys(&mut c, " tn");
        assert!(c.view_prefs().nerd_font, "space t n");
        ctrl(&mut c, '=');
        assert_eq!(size(&c), 15, "C-=");
        ctrl(&mut c, '-');
        ctrl(&mut c, '-');
        assert_eq!(size(&c), 13, "C-minus");
        ctrl(&mut c, '0');
        assert_eq!(size(&c), 14, "C-0");
        keys(&mut c, " ,");
        assert!(c.settings_view().is_some(), "space ,");
        host(&mut c, CommandId::OpenSettings);
        keys(&mut c, " G");
        assert!(c.git_workbench().is_some(), "space G");
        host(&mut c, CommandId::OpenGitWorkbench);
        host(&mut c, CommandId::OpenSettings);
        keys(&mut c, " hc");
        assert!(c.settings_view().is_none(), "space h c leaves the studio");
    }

    // ----- scenes -----------------------------------------------------------------------

    #[test]
    fn the_git_workbench_and_settings_scenes_show_what_they_promise() {
        let dir = test_dir("wave6c-scenes");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));

        c.apply_scene("git_workbench");
        let view = wb(&c).clone();
        assert_eq!(
            (view.branch.as_str(), view.ahead, view.behind),
            ("main", 2, 0)
        );
        assert_eq!(view.upstream.as_deref(), Some("origin/main"));
        for section in [
            GitSectionKind::Staged,
            GitSectionKind::Unstaged,
            GitSectionKind::Untracked,
        ] {
            assert!(
                view.status_items.iter().any(|i| i.section == section),
                "{section:?}"
            );
        }
        assert_eq!(
            view.selected_status().map(|i| i.path.as_str()),
            Some("src/config.rs")
        );
        assert_eq!(view.diff_hunks.len(), 2);
        assert!(!view.diff_staged, "the hunks offer Stage");
        let diff: String = view
            .diff_hunks
            .iter()
            .flat_map(|h| h.lines.iter().map(|l| l.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        for ligature in ["->", "=>", "!=", "::"] {
            assert!(diff.contains(ligature), "{ligature}");
        }
        // The hunks are highlighted Rust, and a rewritten line marks its changed words.
        let lines: Vec<_> = view.diff_hunks.iter().flat_map(|h| &h.lines).collect();
        assert!(
            lines
                .iter()
                .all(|l| l.text.trim().len() < 2 || !l.runs.is_empty()),
            "every line of code has syntax faces"
        );
        let rewritten = lines
            .iter()
            .find(|l| l.text.contains("(idx, raw)"))
            .expect("the rewritten loop");
        assert!(
            rewritten
                .emphasis
                .iter()
                .any(|r| rewritten.text[r.clone()].contains("idx")),
            "{:?}",
            rewritten.emphasis
        );
        assert!(view.diff_hunks.iter().all(|h| h.file_path.is_none()));
        assert!(view.branches.iter().any(|b| b.is_current) && view.branches.len() >= 4);
        assert!(view.log.iter().any(|k| !k.refs.is_empty()));
        assert!(
            view.log.iter().any(|k| k.graph.contains('|')),
            "graph rails"
        );
        assert_eq!(view.stashes.len(), 2);
        assert!(view.busy.is_none() && c.settings_view().is_none());
        assert_eq!(c.view_prefs().mono_family, "JetBrainsMono Nerd Font");

        c.apply_scene("settings");
        assert!(c.git_workbench().is_none(), "a scene starts clean");
        let view = studio(&c).clone();
        assert_eq!(
            view.tab,
            SettingsCategoryTab::Category(SettingCategory::Typography)
        );
        assert_eq!(view.resolved_mono, "JetBrainsMono Nerd Font");
        assert_eq!(view.resolved_ui, "Inter");
        assert!(view.nerd_font_active && view.config.ligatures && view.config.nerd_font);
        assert!(view.mono_fonts.len() >= 8 && view.ui_fonts.len() >= 4);
        assert_eq!(view.rendered_mr, render_config_mr(&view.config));
        assert!(!view.is_handwritten_source);
        assert_eq!(view.config_path, "~/.config/zeile/config.mr");
        let prefs = c.view_prefs();
        assert!(prefs.ligatures && prefs.nerd_font_active);
        assert_eq!(prefs.mono_family, "JetBrainsMono Nerd Font");

        // The next scene has neither canvas nor the scene's fonts.
        c.apply_scene("code");
        assert!(c.settings_view().is_none() && c.git_workbench().is_none());
        assert_eq!(c.view_prefs(), default_prefs());
    }
}

// ----- Wave 7C: reviews, highlighted diffs, and the forge plugin -------------------------

mod wave7c {
    use super::*;
    use zeile_display::DisplayFace;
    use zeile_plugin_host::{DispatchResult, QueuedWrite};
    use zeile_protocol::{
        FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, ForgeDetailInfo, ForgeDetailRequest, ForgeListInfo,
        WorkRequest, json_payload,
    };
    use zeile_services::{
        ChecksRollup, ForgeAction, ForgeKind, ForgeReply, ForgeStatus, RequestId, ReviewCheck,
        ReviewComment, ReviewDetail, ReviewSummary, ReviewVerdict, parse_multi_file_diff,
    };
    use zeile_ui_rune::{
        GitCreateReviewComposer, GitDiffLine, GitDiffLineKind, GitReviewFilter,
        GitSubmitReviewComposer, GitWorkbenchCmd, GitWorkbenchTab, GitWorkbenchView,
    };

    use crate::reviews::FORGE_PLUGIN;

    // ----- helpers ----------------------------------------------------------------------

    /// What `gh pr diff` prints for the sample review: two hunks of Rust and one of Morrow.
    const REVIEW_PATCH: &str = r#"diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
-pub fn area(w: u32) -> u32 {
+pub fn area(w: u32, h: u32) -> u32 {
     let scale = 2;
+    let depth = h * scale;
     w * scale
@@ -10,2 +11,2 @@ fn main() {
-    println!("{}", area(3));
+    println!("{}", area(3, 4));
 }
diff --git a/plugins/demo.mr b/plugins/demo.mr
index 3333333..4444444 100644
--- a/plugins/demo.mr
+++ b/plugins/demo.mr
@@ -1,3 +1,3 @@
 fn mark(ci: String) -> String {
-    if ci == "passing" { "ok" } else { "" }
+    if ci != "failing" { "ok" } else { "" }
 }
"#;

    fn wb(c: &Controller) -> &GitWorkbenchView {
        c.git_workbench().expect("the Git Workbench is open")
    }

    fn git_cmd(c: &mut Controller, cmd: GitWorkbenchCmd) {
        c.command(UiCommand::Git(cmd));
    }

    fn toast<'a>(c: &'a Controller, severity: &str, title: &str) -> Option<&'a UiToast> {
        c.toasts()
            .iter()
            .find(|t| t.severity == severity && t.title == title)
    }

    /// A repository without a remote, so no forge: `init`, then a commit that changes a
    /// Rust file and a note.
    fn repo(name: &str) -> (Controller, PathBuf) {
        let dir = test_dir(name).canonicalize().unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn area(w: u32) -> u32 {\n    let scale = 2;\n    w * scale\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "# Notes\n\nfirst\n").unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "zeile"),
            ("user.email", "zeile@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(&dir, &["config", key, value]);
        }
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "init"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn area(w: u32, h: u32) -> u32 {\n    let scale = 2;\n    w * h * scale\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "# Notes\n\nfirst\nsecond\n").unwrap();
        git(&dir, &["commit", "-qam", "feat: areas have a height"]);
        let c = Controller::new(ControllerOptions::isolated(&dir));
        (c, dir)
    }

    /// Opens the Reviews tab and waits until Git and the forge have answered: the
    /// repository has no remote, so there is no forge and nothing more on its way.
    fn open_reviews(c: &mut Controller) {
        host(c, CommandId::OpenReviews);
        wait_for(c, "the first snapshot and the forge's answer", |c| {
            c.forge.loaded && wb(c).busy.is_none() && !wb(c).head_short.is_empty()
        });
    }

    fn github() -> ForgeStatus {
        ForgeStatus {
            kind: ForgeKind::GitHub,
            cli_name: "gh".to_owned(),
            cli_available: true,
            authenticated: true,
            host: "github.com".to_owned(),
            repo_slug: "niklas-heer/zeile".to_owned(),
            detail: "Signed in to github.com as niklas".to_owned(),
        }
    }

    fn review(number: u64, title: &str, author: &str, head: &str) -> ReviewSummary {
        ReviewSummary {
            number,
            title: title.to_owned(),
            author: author.to_owned(),
            state: "open".to_owned(),
            head_branch: head.to_owned(),
            base_branch: "main".to_owned(),
            url: format!("https://github.com/niklas-heer/zeile/pull/{number}"),
            ..ReviewSummary::default()
        }
    }

    /// Four open pull requests, as `gh` words them.
    fn sample_reviews() -> Vec<ReviewSummary> {
        vec![
            ReviewSummary {
                review_decision: "APPROVED".to_owned(),
                checks: ChecksRollup::Pass,
                comments_count: 3,
                additions: 128,
                deletions: 34,
                updated_at: "2026-01-02T03:04:05Z".to_owned(),
                ..review(42, "Add syntax-highlighted diffs", "alice", "feat/diffs")
            },
            ReviewSummary {
                review_decision: "CHANGES_REQUESTED".to_owned(),
                checks: ChecksRollup::Fail,
                additions: 12,
                deletions: 3,
                is_mine: true,
                ..review(
                    39,
                    "Fix caret glide on wrapped lines",
                    "niklas",
                    "fix/caret-glide",
                )
            },
            ReviewSummary {
                draft: true,
                review_decision: "REVIEW_REQUIRED".to_owned(),
                checks: ChecksRollup::Pending,
                review_requested: true,
                ..review(
                    37,
                    "Rework the plugin inspector",
                    "bob",
                    "feat/plugin-inspector",
                )
            },
            review(
                35,
                "Document the forge externs",
                "carol",
                "docs/forge-externs",
            ),
        ]
    }

    /// The forge's answer to a list request. Ids here are far above the ones the real
    /// worker hands out, so an injected answer is never taken for a stale one.
    fn list(id: u64, status: ForgeStatus, reviews: Vec<ReviewSummary>) -> ForgeReply {
        ForgeReply::List {
            request_id: RequestId(1_000 + id),
            result: Ok((status, reviews)),
        }
    }

    fn sample_detail() -> ReviewDetail {
        let check = |name: &str, status: &str, conclusion: &str| ReviewCheck {
            name: name.to_owned(),
            status: status.to_owned(),
            conclusion: conclusion.to_owned(),
        };
        ReviewDetail {
            summary: sample_reviews().remove(0),
            body: "Colors every hunk.".to_owned(),
            checks: vec![
                check("clippy", "COMPLETED", "SUCCESS"),
                check("tests", "completed", "failure"),
                check("macos-15", "in_progress", ""),
            ],
            comments: vec![
                ReviewComment {
                    author: "bob".to_owned(),
                    body: "Nice.".to_owned(),
                    created_at: "yesterday".to_owned(),
                    path: None,
                    line: None,
                },
                ReviewComment {
                    author: "carol".to_owned(),
                    body: "Rename this?".to_owned(),
                    created_at: "1 hour ago".to_owned(),
                    path: Some("src/lib.rs".to_owned()),
                    line: Some(3),
                },
            ],
            files: parse_multi_file_diff(REVIEW_PATCH),
        }
    }

    fn detail(number: u64) -> ForgeReply {
        ForgeReply::Detail {
            request_id: RequestId(2_000 + number),
            number,
            result: Ok(Box::new(sample_detail())),
        }
    }

    fn done(action: ForgeAction, message: &str) -> ForgeReply {
        ForgeReply::Action {
            request_id: RequestId(3_000),
            action,
            result: Ok(message.to_owned()),
        }
    }

    /// The text of every run of `line` with its face.
    fn faces(line: &GitDiffLine) -> Vec<(&str, DisplayFace)> {
        line.runs
            .iter()
            .map(|(range, face)| (&line.text[range.clone()], *face))
            .collect()
    }

    /// The emphasized words of `line`, joined.
    fn emphasized(line: &GitDiffLine) -> String {
        line.emphasis
            .iter()
            .map(|range| &line.text[range.clone()])
            .collect()
    }

    /// What `editor.forge_list_json` answers a plugin now.
    fn plugin_list(c: &Controller) -> ForgeListInfo {
        serde_json::from_str(&c.snapshot().forge_list_json).expect("a forge list")
    }

    // ----- the Reviews tab --------------------------------------------------------------

    #[test]
    fn open_reviews_lists_the_forge_and_loads_the_selected_review() {
        if !git_available() {
            return;
        }
        let (mut c, _dir) = repo("wave7c-reviews");

        // The rail button opens the workbench on Reviews and asks the forge at once.
        host(&mut c, CommandId::OpenReviews);
        assert_eq!(wb(&c).tab, GitWorkbenchTab::Reviews);
        assert!(!wb(&c).forge_ready && wb(&c).reviews.is_empty());
        assert_eq!(wb(&c).forge_hint, "Looking for this repository's forge…");
        assert_eq!(wb(&c).busy.as_deref(), Some("Loading reviews…"));
        wait_for(&mut c, "the first snapshot and the forge's answer", |c| {
            c.forge.loaded && wb(c).busy.is_none() && !wb(c).head_short.is_empty()
        });
        // No remote, no forge: the tab says what is missing.
        let view = wb(&c);
        assert!(!view.forge_ready && view.forge_label.is_empty());
        assert_eq!(view.forge_review_noun, "Reviews");
        assert!(
            view.forge_hint.contains("no Git remote"),
            "{}",
            view.forge_hint
        );
        assert!(view.selected_review().is_none() && view.review_detail.is_none());
        assert_eq!(view.branch, "main");

        // A signed-in GitHub with four pull requests.
        c.on_forge_reply(list(1, github(), sample_reviews()));
        let view = wb(&c).clone();
        assert_eq!(
            (view.forge_label.as_str(), view.forge_review_noun.as_str()),
            ("GitHub (gh)", "Pull Requests")
        );
        assert!(view.forge_ready);
        assert_eq!(view.forge_hint, "Signed in to github.com as niklas");
        assert_eq!(
            view.reviews
                .iter()
                .map(|r| (r.number, r.checks.as_str(), r.review_decision.as_str()))
                .collect::<Vec<_>>(),
            [
                (42, "pass", "approved"),
                (39, "fail", "changes_requested"),
                (37, "pending", "review_required"),
                (35, "", ""),
            ]
        );
        let first = &view.reviews[0];
        assert_eq!(
            (first.title.as_str(), first.author.as_str()),
            ("Add syntax-highlighted diffs", "alice")
        );
        assert_eq!(
            (first.head_branch.as_str(), first.base_branch.as_str()),
            ("feat/diffs", "main")
        );
        assert_eq!(
            (first.additions, first.deletions, first.comments_count),
            (128, 34, 3)
        );
        assert_eq!(
            first.updated_at, "2026-01-02",
            "an old review shows its date"
        );
        assert!(view.reviews[1].is_mine && view.reviews[2].review_requested);
        assert!(view.reviews[2].draft);
        // The first review is selected, and its detail is on its way.
        assert_eq!(view.selected_review().map(|r| r.number), Some(42));
        assert_eq!(view.diff_title, "#42 Add syntax-highlighted diffs");
        assert!(view.review_detail.is_none() && view.diff_hunks.is_empty());

        // This repository has no forge to ask: the card says why it stays empty.
        wait_for(&mut c, "the forge's answer for #42", |c| {
            wb(c).review_detail.is_some()
        });
        let failed = wb(&c).review_detail.clone().expect("the detail");
        assert_eq!(failed.number, 42);
        assert!(
            failed
                .body
                .starts_with("Could not load this pull request: "),
            "{}",
            failed.body
        );
        assert!(wb(&c).diff_hunks.is_empty());
        assert!(status_text(&c).starts_with("review #42: "));

        // The detail: description, checks, comments, and every file as highlighted hunks.
        c.on_forge_reply(detail(42));
        let view = wb(&c).clone();
        let shown = view.selected_review_detail().expect("the detail of #42");
        assert_eq!(
            (shown.number, shown.body.as_str()),
            (42, "Colors every hunk.")
        );
        assert_eq!(shown.files_count, 2);
        assert_eq!(
            shown
                .checks
                .iter()
                .map(|k| (k.name.as_str(), k.status.as_str(), k.conclusion.as_str()))
                .collect::<Vec<_>>(),
            [
                ("clippy", "completed", "success"),
                ("tests", "completed", "failure"),
                ("macos-15", "in_progress", ""),
            ]
        );
        assert_eq!(
            shown
                .comments
                .iter()
                .map(|k| (k.author.as_str(), k.location.as_deref()))
                .collect::<Vec<_>>(),
            [("bob", None), ("carol", Some("src/lib.rs:3"))]
        );
        assert_eq!(
            view.diff_hunks
                .iter()
                .map(|h| (h.index, h.file_path.as_deref()))
                .collect::<Vec<_>>(),
            [
                (0, Some("src/lib.rs")),
                (1, Some("src/lib.rs")),
                (2, Some("plugins/demo.mr")),
            ],
            "hunk numbers are unique across the files"
        );
        assert!(!view.diff_staged && !view.diff_binary);
        assert_eq!(view.selected_hunk, 0);
        // Rust: `fn` is a keyword on both sides, and only the new parameter is marked.
        let [removed, added, ..] = &view.diff_hunks[0].lines[..] else {
            panic!("the first hunk: {:?}", view.diff_hunks[0].lines);
        };
        assert_eq!(
            (removed.kind, added.kind),
            (GitDiffLineKind::Removed, GitDiffLineKind::Added)
        );
        for line in [removed, added] {
            assert!(
                faces(line).contains(&("fn", DisplayFace::Keyword)),
                "{:?}",
                faces(line)
            );
            assert!(faces(line).contains(&("u32", DisplayFace::Type)));
        }
        assert!(removed.emphasis.is_empty(), "nothing was taken away");
        assert!(emphasized(added).contains("h:"), "{:?}", emphasized(added));
        assert!(!emphasized(added).contains("area"));
        assert_eq!((added.old_line, added.new_line), (None, Some(1)));
        // A macro call and its numbers.
        let call = &view.diff_hunks[1].lines[1];
        assert!(faces(call).iter().any(|(_, f)| *f == DisplayFace::Macro));
        assert_eq!(emphasized(call), ", 4");
        // Morrow: strings and keywords, and the operator that changed.
        let [_, was, now, _] = &view.diff_hunks[2].lines[..] else {
            panic!("the Morrow hunk: {:?}", view.diff_hunks[2].lines);
        };
        assert!(faces(now).contains(&("\"failing\"", DisplayFace::String)));
        assert!(faces(now).iter().any(|(_, f)| *f == DisplayFace::Keyword));
        assert!(emphasized(was).contains("passing") && emphasized(now).contains("failing"));

        // `tab` reaches the hunks; a filter starts at its first review and loads it.
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::Mine),
        );
        let view = wb(&c);
        assert_eq!(view.review_filter, GitReviewFilter::Mine);
        assert_eq!(view.selected_index, 0);
        assert_eq!(view.selected_review().map(|r| r.number), Some(39));
        assert_eq!(view.diff_title, "#39 Fix caret glide on wrapped lines");
        assert!(view.review_detail.is_none() && view.diff_hunks.is_empty());
        // An answer for a review that is no longer selected stays off the screen.
        c.on_forge_reply(detail(42));
        assert!(wb(&c).review_detail.is_none() && wb(&c).diff_hunks.is_empty());
        wait_for(&mut c, "the forge's answer for #39", |c| {
            wb(c).review_detail.as_ref().is_some_and(|d| d.number == 39)
        });

        // A new list keeps the selected review selected, wherever it moved to.
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::All),
        );
        git_cmd(&mut c, GitWorkbenchCmd::Move(2));
        assert_eq!(wb(&c).selected_review().map(|r| r.number), Some(37));
        let mut reordered = sample_reviews();
        reordered.reverse();
        c.on_forge_reply(list(2, github(), reordered));
        assert_eq!(wb(&c).selected_review().map(|r| r.number), Some(37));
        assert_eq!(wb(&c).selected_index, 1);

        // The button toggles; the list outlives the workbench and shows at once.
        host(&mut c, CommandId::OpenReviews);
        assert!(c.git_workbench().is_none());
        host(&mut c, CommandId::OpenGitWorkbench);
        assert_eq!(wb(&c).tab, GitWorkbenchTab::Status);
        assert!(wb(&c).forge_ready, "the forge is known on every tab");
        host(&mut c, CommandId::OpenReviews);
        let view = wb(&c);
        assert_eq!(view.tab, GitWorkbenchTab::Reviews);
        assert_eq!(view.reviews.len(), 4);
        assert_eq!(view.busy.as_deref(), Some("Loading reviews…"));
        assert_eq!(view.selected_review().map(|r| r.number), Some(35));
    }

    #[test]
    fn the_log_tab_shows_a_commit_as_highlighted_hunks_of_each_file() {
        if !git_available() {
            return;
        }
        let (mut c, _dir) = repo("wave7c-log");
        host(&mut c, CommandId::OpenGitWorkbench);
        wait_for(&mut c, "the first snapshot", |c| {
            wb(c).busy.is_none() && wb(c).log.len() == 2
        });
        git_cmd(&mut c, GitWorkbenchCmd::SwitchTab(GitWorkbenchTab::Log));
        assert!(wb(&c).diff_hunks.is_empty(), "the commit is on its way");
        wait_for(&mut c, "the commit's diff", |c| wb(c).diff_hunks.len() == 2);
        let view = wb(&c).clone();
        assert!(view.diff_title.ends_with("feat: areas have a height"));
        assert_eq!(
            view.diff_hunks
                .iter()
                .map(|h| (h.index, h.file_path.as_deref()))
                .collect::<Vec<_>>(),
            [(0, Some("notes.md")), (1, Some("src/lib.rs"))]
        );
        assert!(!view.diff_staged, "a commit offers no staging");
        let rust = &view.diff_hunks[1];
        assert_eq!((rust.added, rust.removed), (2, 2));
        let signature = rust
            .lines
            .iter()
            .find(|l| l.kind == GitDiffLineKind::Added && l.text.starts_with("pub fn area"))
            .expect("the new signature");
        assert!(faces(signature).contains(&("pub", DisplayFace::Keyword)));
        assert!(faces(signature).contains(&("area", DisplayFace::Function)));
        assert!(
            emphasized(signature).contains("h:"),
            "{:?}",
            emphasized(signature)
        );
        let body = rust
            .lines
            .iter()
            .find(|l| l.kind == GitDiffLineKind::Added && l.text.contains("w * h"))
            .expect("the new body");
        assert!(emphasized(body).contains('h'), "{:?}", emphasized(body));

        // The first commit adds both files whole.
        git_cmd(&mut c, GitWorkbenchCmd::Move(1));
        assert!(
            wb(&c).diff_hunks.is_empty(),
            "another commit empties the pane"
        );
        wait_for(&mut c, "the first commit's diff", |c| {
            wb(c).diff_title.ends_with("init") && wb(c).diff_hunks.len() == 2
        });
        assert!(
            wb(&c)
                .diff_hunks
                .iter()
                .all(|h| h.removed == 0 && h.file_path.is_some())
        );
    }

    // ----- composers and quick actions --------------------------------------------------

    #[test]
    fn the_review_composers_create_and_submit() {
        if !git_available() {
            return;
        }
        let (mut c, _dir) = repo("wave7c-composers");
        open_reviews(&mut c);

        // Without a forge, New says what is missing.
        git_cmd(&mut c, GitWorkbenchCmd::OpenCreateReview);
        assert!(wb(&c).create_review.is_none());
        let missing = toast(&c, "warning", "No forge connected").expect("the hint");
        assert!(
            missing.detail.contains("no Git remote"),
            "{}",
            missing.detail
        );

        // A pull request for the current branch.
        c.on_forge_reply(list(1, github(), Vec::new()));
        git_cmd(
            &mut c,
            GitWorkbenchCmd::OpenSubmitReview {
                number: 7,
                verdict: "shrug".to_owned(),
            },
        );
        assert_eq!(
            wb(&c).submit_review.as_ref().map(|r| r.verdict.as_str()),
            Some(GitSubmitReviewComposer::COMMENT),
            "an unknown verdict comments"
        );
        git_cmd(&mut c, GitWorkbenchCmd::OpenCreateReview);
        assert!(wb(&c).submit_review.is_none(), "one composer at a time");
        assert_eq!(
            wb(&c).create_review,
            Some(GitCreateReviewComposer::default())
        );
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewSubmit);
        assert!(toast(&c, "warning", "Pull request needs a title").is_some());
        assert!(wb(&c).create_review.is_some(), "the composer stays open");
        git_cmd(
            &mut c,
            GitWorkbenchCmd::CreateReviewTitle("Add syntax\nhighlighting".to_owned()),
        );
        git_cmd(
            &mut c,
            GitWorkbenchCmd::CreateReviewBase("release 1".to_owned()),
        );
        git_cmd(
            &mut c,
            GitWorkbenchCmd::CreateReviewBody("Colors every hunk.\n\nAnd marks words.".to_owned()),
        );
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewToggleDraft);
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewFocus(9));
        assert_eq!(
            wb(&c).create_review,
            Some(GitCreateReviewComposer {
                title: "Add syntax highlighting".to_owned(),
                body: "Colors every hunk.\n\nAnd marks words.".to_owned(),
                base: "release-1".to_owned(),
                draft: true,
                focus_field: GitCreateReviewComposer::FIELD_BODY,
            })
        );
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewCancel);
        assert!(wb(&c).create_review.is_none());
        git_cmd(&mut c, GitWorkbenchCmd::OpenCreateReview);
        git_cmd(
            &mut c,
            GitWorkbenchCmd::CreateReviewTitle("Add syntax highlighting".to_owned()),
        );
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewToggleDraft);
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewSubmit);
        assert!(wb(&c).create_review.is_none(), "Create closes the composer");
        assert_eq!(wb(&c).busy.as_deref(), Some("Opening pull request…"));
        // The request ran: this repository has no forge to open it on. The list is read
        // again after every action.
        wait_for(&mut c, "the forge's answer to Create", |c| {
            toast(c, "error", "Create draft failed").is_some() && wb(c).busy.is_none()
        });
        let failed = toast(&c, "error", "Create draft failed").expect("the toast");
        assert!(failed.detail.contains("no Git remote"), "{}", failed.detail);
        assert!(!wb(&c).forge_ready, "the list was read again");

        // A verdict: requesting changes needs words, approving does not.
        c.on_forge_reply(list(2, github(), Vec::new()));
        git_cmd(
            &mut c,
            GitWorkbenchCmd::OpenSubmitReview {
                number: 42,
                verdict: GitSubmitReviewComposer::REQUEST_CHANGES.to_owned(),
            },
        );
        assert_eq!(
            wb(&c).submit_review,
            Some(GitSubmitReviewComposer {
                number: 42,
                verdict: "request_changes".to_owned(),
                body: String::new(),
            })
        );
        git_cmd(&mut c, GitWorkbenchCmd::SubmitReviewSubmit);
        assert!(toast(&c, "warning", "Request changes needs a message").is_some());
        assert!(wb(&c).submit_review.is_some());
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SubmitReviewBody("Please split the parser.".to_owned()),
        );
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SubmitReviewVerdict("merge".to_owned()),
        );
        assert_eq!(
            wb(&c).submit_review.as_ref().map(|r| r.verdict.as_str()),
            Some("comment")
        );
        git_cmd(&mut c, GitWorkbenchCmd::SubmitReviewCancel);
        assert!(wb(&c).submit_review.is_none());
        git_cmd(
            &mut c,
            GitWorkbenchCmd::OpenSubmitReview {
                number: 42,
                verdict: GitSubmitReviewComposer::COMMENT.to_owned(),
            },
        );
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SubmitReviewVerdict(GitSubmitReviewComposer::APPROVE.to_owned()),
        );
        git_cmd(&mut c, GitWorkbenchCmd::SubmitReviewSubmit);
        assert!(wb(&c).submit_review.is_none(), "Submit closes the composer");
        assert_eq!(wb(&c).busy.as_deref(), Some("Approving #42…"));
        wait_for(&mut c, "the forge's answer to the verdict", |c| {
            toast(c, "error", "Approve #42 failed").is_some() && wb(c).busy.is_none()
        });

        // The quick actions of the card each name what they do while they run.
        c.on_forge_reply(list(3, github(), Vec::new()));
        git_cmd(&mut c, GitWorkbenchCmd::CheckoutReview(42));
        assert_eq!(wb(&c).busy.as_deref(), Some("Checking out #42…"));
        git_cmd(
            &mut c,
            GitWorkbenchCmd::MergeReview {
                number: 42,
                squash: true,
            },
        );
        assert_eq!(wb(&c).busy.as_deref(), Some("Merging #42…"));
        git_cmd(&mut c, GitWorkbenchCmd::ApproveReview(39));
        assert_eq!(wb(&c).busy.as_deref(), Some("Approving #39…"));
        wait_for(&mut c, "the forge's answers", |c| {
            [
                "Checkout #42 failed",
                "Squash merge #42 failed",
                "Approve #39 failed",
            ]
            .iter()
            .all(|title| toast(c, "error", title).is_some())
                && wb(c).busy.is_none()
        });

        // What the forge says when it works: a toast that names the review, and the list
        // is asked for again.
        c.on_forge_reply(list(4, github(), sample_reviews()));
        c.on_forge_reply(done(
            ForgeAction::Review {
                number: 42,
                verdict: ReviewVerdict::Approve,
                body: String::new(),
            },
            "Approved pull request #42",
        ));
        assert_eq!(
            toast(&c, "success", "Approved #42").map(|t| t.detail.as_str()),
            Some("Add syntax-highlighted diffs")
        );
        assert_eq!(wb(&c).busy.as_deref(), Some("Loading reviews…"));
        c.on_forge_reply(done(
            ForgeAction::Create {
                title: "Add syntax highlighting".to_owned(),
                body: String::new(),
                base: String::new(),
                draft: false,
            },
            "https://github.com/niklas-heer/zeile/pull/43\n",
        ));
        assert_eq!(
            toast(&c, "success", "Pull request opened").map(|t| t.detail.as_str()),
            Some("https://github.com/niklas-heer/zeile/pull/43")
        );
        c.on_forge_reply(done(
            ForgeAction::Checkout(39),
            "Switched to branch 'fix/caret-glide'",
        ));
        assert_eq!(
            toast(&c, "success", "Checked out #39").map(|t| t.detail.as_str()),
            Some("Fix caret glide on wrapped lines")
        );
        c.on_forge_reply(done(
            ForgeAction::Merge {
                number: 35,
                squash: true,
            },
            "",
        ));
        assert_eq!(
            toast(&c, "success", "Squash-merged #35").map(|t| t.detail.as_str()),
            Some("Document the forge externs")
        );
    }

    // ----- the forge_reviews plugin -----------------------------------------------------

    /// Applies one write of a `forge_reviews` run.
    fn write(c: &mut Controller, write: QueuedWrite) {
        let result = DispatchResult {
            writes: vec![write],
            ..DispatchResult::default()
        };
        c.apply_dispatch(FORGE_PLUGIN, result, None);
    }

    fn work(kind: &str, payload_json: String) -> QueuedWrite {
        QueuedWrite::RequestWork(WorkRequest {
            id: format!("forge_reviews.{kind}"),
            kind: kind.to_owned(),
            payload_json,
        })
    }

    #[test]
    fn the_forge_reviews_plugin_reads_and_writes_through_the_host() {
        if !git_available() {
            return;
        }
        let (mut c, _dir) = repo("wave7c-plugin");

        // Nothing asked for the list yet: plugins read "no forge tool".
        assert_eq!(
            c.snapshot().forge_list_json,
            zeile_plugin_host::EMPTY_FORGE_LIST_JSON
        );
        // Showing the panel asks for it, and says that it is loading.
        c.open_plugin_buffer(FORGE_PLUGIN);
        let loading = plugin_list(&c);
        assert!(loading.cli_available && loading.authenticated && loading.reviews.is_empty());
        assert_eq!(loading.detail, "Loading reviews…");
        wait_for(&mut c, "the forge's answer", |c| c.forge.loaded);
        let none = plugin_list(&c);
        assert!(none.forge.is_empty() && !none.cli_available);
        assert!(none.detail.contains("no Git remote"), "{}", none.detail);
        assert!(
            panel_text(&c, FORGE_PLUGIN).contains("No forge tool found"),
            "{}",
            panel_text(&c, FORGE_PLUGIN)
        );

        // The list as `editor.forge_list_json` answers it, and the panel that reads it.
        c.on_forge_reply(list(1, github(), sample_reviews()));
        let listed = plugin_list(&c);
        assert_eq!(
            (
                listed.forge.as_str(),
                listed.review_noun.as_str(),
                listed.cli_name.as_str()
            ),
            ("github", "Pull Request", "gh")
        );
        assert!(listed.cli_available && listed.authenticated);
        assert_eq!(
            listed
                .reviews
                .iter()
                .map(|r| (r.number, r.ci_status.as_str(), r.review_decision.as_str()))
                .collect::<Vec<_>>(),
            [
                (42, "passing", "approved"),
                (39, "failing", "changes_requested"),
                (37, "pending", "review_required"),
                (35, "", ""),
            ]
        );
        let first = &listed.reviews[0];
        assert_eq!(
            (first.source_branch.as_str(), first.target_branch.as_str()),
            ("feat/diffs", "main")
        );
        assert_eq!((first.additions, first.deletions), (128, 34));
        assert_eq!(first.updated, "2026-01-02T03:04:05Z");
        assert!(listed.reviews[1].mine && listed.reviews[2].review_requested);
        let panel = panel_text(&c, FORGE_PLUGIN);
        assert!(
            panel.contains("#42 Add syntax-highlighted diffs"),
            "{panel}"
        );
        assert!(panel.contains("+128 -34"), "{panel}");
        assert!(c.snapshot().forge_details.is_empty());

        // `forge.detail` work goes to the forge, not to a `work` run of the plugin.
        let ask = json_payload(&ForgeDetailRequest { number: 42 }).expect("a payload");
        write(&mut c, work(FORGE_DETAIL_WORK, ask));
        wait_for(&mut c, "the forge's answer for #42", |c| {
            status_text(c).starts_with("review #42: ")
        });
        write(&mut c, work(FORGE_DETAIL_WORK, "{}".to_owned()));
        assert!(
            status_text(&c).contains("forge.detail needs a review number"),
            "{}",
            status_text(&c)
        );
        c.on_forge_reply(detail(42));
        let details = c.snapshot().forge_details;
        assert_eq!(details.keys().copied().collect::<Vec<_>>(), [42]);
        let loaded: ForgeDetailInfo = serde_json::from_str(&details[&42]).expect("a detail");
        assert_eq!(loaded.summary.number, 42);
        assert_eq!(
            (loaded.body.as_str(), loaded.file_count),
            ("Colors every hunk.", 2)
        );
        assert_eq!(
            loaded
                .checks
                .iter()
                .map(|k| (k.name.as_str(), k.status.as_str()))
                .collect::<Vec<_>>(),
            [
                ("clippy", "passing"),
                ("tests", "failing"),
                ("macos-15", "pending")
            ]
        );
        assert_eq!(
            loaded
                .comments
                .iter()
                .map(|k| (k.author.as_str(), k.path.as_str(), k.line))
                .collect::<Vec<_>>(),
            [("bob", "", 0), ("carol", "src/lib.rs", 2)]
        );

        // The plugin's writes reach the forge: it answers that there is none.
        write(&mut c, QueuedWrite::ForgeCheckout { number: 42 });
        write(
            &mut c,
            QueuedWrite::ForgeReview {
                number: 42,
                verdict: "approve".to_owned(),
                body: String::new(),
            },
        );
        write(
            &mut c,
            QueuedWrite::ForgeCreate {
                title: "Add syntax highlighting".to_owned(),
                body: "Colors every hunk.".to_owned(),
                base: "main".to_owned(),
                draft: false,
            },
        );
        wait_for(&mut c, "the forge's answers", |c| {
            ["Checkout #42 failed", "Approve #42 failed", "Create failed"]
                .iter()
                .all(|title| toast(c, "error", title).is_some())
                && plugin_list(c).forge.is_empty()
        });
        assert!(
            c.snapshot().forge_details.is_empty(),
            "details go with the reviews they describe"
        );
        // What the broker would never queue is refused here too.
        write(
            &mut c,
            QueuedWrite::ForgeReview {
                number: 42,
                verdict: "merge".to_owned(),
                body: String::new(),
            },
        );
        assert!(
            status_text(&c).contains("forge review refused"),
            "{}",
            status_text(&c)
        );
        write(&mut c, QueuedWrite::ForgeCheckout { number: 0 });
        assert!(status_text(&c).contains("forge checkout refused"));

        // `forge.refresh` reads the list again.
        c.on_forge_reply(list(2, github(), sample_reviews()));
        assert_eq!(plugin_list(&c).reviews.len(), 4);
        write(&mut c, work(FORGE_REFRESH_WORK, String::new()));
        wait_for(&mut c, "the refreshed list", |c| {
            plugin_list(c).forge.is_empty()
        });

        // `+ New PR` opens the composer in the workbench.
        c.on_forge_reply(list(3, github(), sample_reviews()));
        assert!(c.git_workbench().is_none());
        c.plugin_action(FORGE_PLUGIN, Action::new("forge:open_create"));
        let view = wb(&c);
        assert_eq!(view.tab, GitWorkbenchTab::Reviews);
        assert!(view.forge_ready && view.reviews.len() == 4);
        assert_eq!(view.create_review, Some(GitCreateReviewComposer::default()));
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewCancel);

        // `Open in Git Workbench` selects the review and loads it.
        c.plugin_action(
            FORGE_PLUGIN,
            Action {
                name: "forge:open_workbench".to_owned(),
                int_arg: 39,
                ..Action::default()
            },
        );
        let view = wb(&c);
        assert_eq!(view.selected_review().map(|r| r.number), Some(39));
        assert_eq!(view.diff_title, "#39 Fix caret glide on wrapped lines");
        assert!(view.review_detail.is_none());
        // A review the filter hides shows under All.
        git_cmd(
            &mut c,
            GitWorkbenchCmd::SetReviewFilter(GitReviewFilter::CiFailed),
        );
        assert_eq!(wb(&c).selected_review().map(|r| r.number), Some(39));
        c.plugin_action(
            FORGE_PLUGIN,
            Action {
                name: "forge:open_workbench".to_owned(),
                int_arg: 37,
                ..Action::default()
            },
        );
        assert_eq!(wb(&c).review_filter, GitReviewFilter::All);
        assert_eq!(wb(&c).selected_review().map(|r| r.number), Some(37));
        // Without a number the selection stays.
        c.plugin_action(FORGE_PLUGIN, Action::new("forge:open_workbench"));
        assert_eq!(wb(&c).selected_review().map(|r| r.number), Some(37));
        // The plugin's `n` key is the same host action.
        c.plugin_key(FORGE_PLUGIN, "n", 0);
        assert!(wb(&c).create_review.is_some());
        // Another plugin's action of that name is its own business.
        git_cmd(&mut c, GitWorkbenchCmd::CreateReviewCancel);
        c.plugin_action("outline", Action::new("forge:open_create"));
        assert!(wb(&c).create_review.is_none());
    }

    // ----- scenes -----------------------------------------------------------------------

    #[test]
    fn the_reviews_scene_shows_what_it_promises() {
        let dir = test_dir("wave7c-scene");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));

        c.apply_scene("reviews");
        let view = wb(&c).clone();
        assert_eq!(view.tab, GitWorkbenchTab::Reviews);
        assert_eq!(
            (view.forge_label.as_str(), view.forge_review_noun.as_str()),
            ("GitHub (gh)", "Pull Requests")
        );
        assert!(view.forge_ready && view.busy.is_none());
        assert_eq!(
            view.reviews.iter().map(|r| r.number).collect::<Vec<_>>(),
            [42, 39, 37, 35]
        );
        // Every badge of the list is on screen.
        assert!(view.reviews[0].approved() && view.reviews[0].ci_pending());
        assert!(view.reviews[1].changes_requested() && view.reviews[1].ci_passed());
        assert!(view.reviews[1].is_mine);
        assert!(view.reviews[2].draft && view.reviews[2].review_requested);
        assert!(view.reviews[3].ci_failed());
        for filter in [
            GitReviewFilter::Mine,
            GitReviewFilter::ToReview,
            GitReviewFilter::CiFailed,
        ] {
            let mut filtered = view.clone();
            filtered.review_filter = filter;
            assert_eq!(filtered.filtered_reviews().count(), 1, "{filter:?}");
        }
        let selected = view.selected_review().expect("a selected review");
        assert_eq!((selected.number, selected.author.as_str()), (42, "alice"));
        assert_eq!((selected.additions, selected.deletions), (128, 34));
        assert_eq!(
            (selected.head_branch.as_str(), selected.base_branch.as_str()),
            ("feat/diffs", "main")
        );
        assert_eq!(selected.updated_at, "2 hours ago");
        assert_eq!(view.diff_title, "#42 Add syntax-highlighted diffs");

        // Its card: checks, description, and an inline comment.
        let shown = view.selected_review_detail().expect("the detail of #42");
        assert_eq!(
            shown
                .checks
                .iter()
                .map(|k| k.name.as_str())
                .collect::<Vec<_>>(),
            ["clippy", "tests", "macos-15"]
        );
        assert!(shown.body.starts_with("Diffs were plain text."));
        assert_eq!(shown.comments.len(), 1);
        assert_eq!(
            shown.comments[0].location.as_deref(),
            Some("crates/zeile-app/src/git_workbench.rs:148")
        );
        assert_eq!(shown.files_count, 2);

        // A Rust and a Morrow file, highlighted, with the changed words marked.
        assert_eq!(
            view.diff_hunks
                .iter()
                .map(|h| (h.index, h.file_path.as_deref()))
                .collect::<Vec<_>>(),
            [
                (0, Some("crates/zeile-app/src/git_workbench.rs")),
                (1, Some("plugins/forge_reviews.mr")),
                (2, Some("plugins/forge_reviews.mr")),
            ]
        );
        for hunk in &view.diff_hunks {
            assert!(
                hunk.lines.iter().any(|l| !l.runs.is_empty()),
                "{}",
                hunk.header
            );
        }
        let signature = view.diff_hunks[0]
            .lines
            .iter()
            .find(|l| l.kind == GitDiffLineKind::Added && l.text.starts_with("fn hunk_view"))
            .expect("the new signature");
        assert!(faces(signature).contains(&("fn", DisplayFace::Keyword)));
        assert!(
            emphasized(signature).contains("path"),
            "{:?}",
            emphasized(signature)
        );
        let arm = view.diff_hunks[1]
            .lines
            .iter()
            .find(|l| l.kind == GitDiffLineKind::Added && l.text.contains("\"passing\""))
            .expect("the rewritten match arm");
        assert!(faces(arm).contains(&("\"passing\"", DisplayFace::String)));
        assert_eq!(emphasized(arm), "✓");
        let diff: String = view
            .diff_hunks
            .iter()
            .flat_map(|h| h.lines.iter().map(|l| l.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        for ligature in ["->", "=>", "!=", "::", "=="] {
            assert!(diff.contains(ligature), "{ligature}");
        }

        // The plugin's panel reads the same forge.
        let listed = plugin_list(&c);
        assert_eq!((listed.forge.as_str(), listed.reviews.len()), ("github", 4));
        assert_eq!(
            c.snapshot()
                .forge_details
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [42]
        );

        // The next scene starts without a forge.
        c.apply_scene("git_workbench");
        let view = wb(&c);
        assert_eq!(view.tab, GitWorkbenchTab::Status);
        assert!(!view.forge_ready && view.reviews.is_empty());
        assert_eq!(
            c.snapshot().forge_list_json,
            zeile_plugin_host::EMPTY_FORGE_LIST_JSON
        );
    }
}

/// v0.6.0 wave 2: VS Code and Zed homes, the Agent Studio, and the Morrow v0.9.0 tooling.
mod wave2_v060 {
    use super::*;
    use zeile_plugin_host::ConfigManager;
    use zeile_protocol::EditorConfig;
    use zeile_services::{
        AgentApproval, AgentFileChange, AgentStreamEvent, AgentToolCall, ProviderLane,
        ProviderStatus, ThreadStatus,
    };
    use zeile_ui_rune::{AgentStudioCmd, AgentThreadState};

    fn config_on_disk(path: &Path) -> EditorConfig {
        let manager = ConfigManager::load_or_default(path);
        assert_eq!(manager.last_error(), None, "config.mr loads");
        manager.config().clone()
    }

    fn agent(c: &mut Controller, cmd: AgentStudioCmd) {
        c.command(UiCommand::Agent(cmd));
    }

    #[test]
    fn vscode_and_zed_rest_in_insert_and_persist_to_config() {
        let (dir, file) = workspace();
        let config = test_dir("wave2-keymaps").join("zeile").join("config.mr");
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config.clone()),
            ..ControllerOptions::isolated(&dir)
        });
        c.open_path(&file).unwrap();

        for (cmd, preset, id) in [
            (CommandId::SetKeymapVsCode, KeymapPreset::VsCode, "vscode"),
            (CommandId::SetKeymapZed, KeymapPreset::Zed, "zed"),
        ] {
            let out = c.ws.execute_command(cmd);
            c.handle_outcome(out);
            assert_eq!(c.ws.keymap().preset(), preset);
            assert_eq!(c.ws.mode(), Mode::Insert, "{id} rests in Insert");
            assert_eq!(config_on_disk(&config).keymap, id, "{id} persists");
        }

        // Typing inserts straight away, like the editors these homes copy.
        c.ime_commit("zed");
        assert!(text_of(&c, c.ws.active_buffer_id()).starts_with("zed"));

        // The keymap picker offers both homes.
        c.command(UiCommand::OpenKeymapPicker);
        let Some(UiOverlay::KeymapPicker(p)) = c.overlay() else {
            panic!("keymap picker")
        };
        let labels: Vec<String> = p.rows.iter().map(|r| r.label.clone()).collect();
        assert_eq!(p.rows.len(), 6, "{labels:?}");
        assert!(labels.iter().any(|l| l.contains("VS Code")), "{labels:?}");
        assert!(labels.iter().any(|l| l.contains("Zed")), "{labels:?}");
        assert!(p.rows.iter().any(|r| r.active && r.label.contains("Zed")));
    }

    #[test]
    fn official_api_byok_projects_to_the_protocol_lane() {
        let providers = crate::scenes::demo_providers();
        assert_eq!(providers.len(), 11);
        let payload = crate::agents::providers_payload(&providers);
        assert_eq!(payload.len(), 11, "every TOS-safe provider is listed");
        let api = payload.iter().find(|p| p.id == "anthropic-api").unwrap();
        assert_eq!(api.lane, "Official API");
        assert!(api.detail.contains("BYOK"), "{}", api.detail);
        assert_eq!(api.default_model, "claude-sonnet-5-5");
        assert_eq!(api.models[0], "claude-sonnet-5-5");
        for p in &payload {
            assert!(
                ["Official CLI", "Open ACP", "Official API", "Local"].contains(&p.lane.as_str()),
                "{}: {}",
                p.id,
                p.lane
            );
        }
        let missing = payload.iter().find(|p| p.id == "openai-api").unwrap();
        assert!(!missing.available);
        assert_eq!(missing.status, "missing");
    }

    #[test]
    fn agent_stream_fills_a_thread_and_approvals_answer_it() {
        let dir = test_dir("wave2-agent-stream");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        assert!(!c.agents.persistent(), "tests keep threads in memory");
        c.agents.set_providers(crate::scenes::demo_providers());
        c.command(UiCommand::ToggleAgentMode);
        assert!(c.agent_studio().is_some(), "the studio opens");

        agent(&mut c, AgentStudioCmd::SelectProvider("claude".into()));
        agent(&mut c, AgentStudioCmd::ToggleWorktree);
        agent(
            &mut c,
            AgentStudioCmd::ComposerEdit("Refactor the parser".into()),
        );
        let before = text_of(&c, c.ws.active_buffer_id());
        agent(&mut c, AgentStudioCmd::SendPrompt);
        assert_eq!(
            text_of(&c, c.ws.active_buffer_id()),
            before,
            "the composer never edits the buffer"
        );

        let v = c.agent_studio().unwrap();
        let t = v.thread.as_ref().expect("a new thread is active");
        assert_eq!(t.state, AgentThreadState::Working);
        assert_eq!(t.compliance, "Official CLI");
        assert!(
            t.worktree && t.branch.starts_with("zeile/refactor-the-parser"),
            "{}",
            t.branch
        );
        assert!(v.composer.text.is_empty(), "sending clears the composer");
        let id = t.id.clone();

        for event in [
            AgentStreamEvent::Delta("Reading ".into()),
            AgentStreamEvent::Delta("the parser.".into()),
            AgentStreamEvent::ToolCall(AgentToolCall {
                output: String::new(),
                id: "tc-1".into(),
                name: "Edit".into(),
                summary: "src/parser.rs".into(),
                file_path: Some("src/parser.rs".into()),
                status: "pending".into(),
                duration_ms: 0,
            }),
            AgentStreamEvent::FileChanged(AgentFileChange {
                path: "src/parser.rs".into(),
                added: 12,
                removed: 3,
                summary: String::new(),
            }),
            AgentStreamEvent::ApprovalRequested(AgentApproval {
                id: "ap-1".into(),
                summary: "Run the tests".into(),
                command_or_path: "cargo test".into(),
                created_ms: 0,
            }),
        ] {
            c.handle_reply(ServiceReply::AgentStream {
                thread_id: id.clone(),
                event,
            });
        }
        let t = c.agent_studio().unwrap().thread.clone().unwrap();
        assert_eq!(t.state, AgentThreadState::Approval);
        let reply = t.turns.last().unwrap();
        assert_eq!(reply.text, "Reading the parser.");
        assert!(reply.streaming);
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(t.files.len(), 1);
        assert_eq!(
            t.pending_approval.as_ref().unwrap().command_or_path,
            "cargo test"
        );

        // Plugins see the same threads through the snapshot.
        let snap = c.snapshot();
        assert!(
            snap.agent_threads_json.contains(&id),
            "{}",
            snap.agent_threads_json
        );
        assert!(snap.agent_providers_json.contains("Official API"));

        // A stale approval id is refused; the current one is approved.
        assert!(c.agent_control("approve", &id, "ap-0").is_err());
        c.agent_control("approve", &id, "ap-1").unwrap();
        assert_eq!(c.agents.thread(&id).unwrap().status, ThreadStatus::Working);
        assert!(c.agents.thread(&id).unwrap().pending_approval.is_none());

        c.handle_reply(ServiceReply::AgentStream {
            thread_id: id.clone(),
            event: AgentStreamEvent::Completed { duration_ms: 4_200 },
        });
        let t = c.agent_studio().unwrap().thread.clone().unwrap();
        assert_eq!(t.state, AgentThreadState::Done);
        assert!(!t.turns.last().unwrap().streaming);

        // A follow-up asks again; Deny refuses it.
        c.handle_reply(ServiceReply::AgentStream {
            thread_id: id.clone(),
            event: AgentStreamEvent::ApprovalRequested(AgentApproval {
                id: "ap-2".into(),
                summary: "Delete a file".into(),
                command_or_path: "rm build.rs".into(),
                created_ms: 0,
            }),
        });
        agent(&mut c, AgentStudioCmd::Deny);
        assert!(c.agents.thread(&id).unwrap().pending_approval.is_none());

        // Esc-style close hides the studio; the thread stays.
        agent(&mut c, AgentStudioCmd::Close);
        assert!(c.agent_studio().is_none());
        assert!(c.agents.thread(&id).is_some());
    }

    #[test]
    fn studio_keys_type_into_the_composer_not_the_buffer() {
        let (dir, file) = workspace();
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.open_path(&file).unwrap();
        let before = text_of(&c, c.ws.active_buffer_id());
        c.command(UiCommand::ToggleAgentMode);
        // Without the UI, plain keys reach the controller: they must not edit the buffer.
        keys(&mut c, "ihello");
        c.ime_commit("world");
        assert_eq!(text_of(&c, c.ws.active_buffer_id()), before);
        assert!(c.agent_studio().is_some());
    }

    #[test]
    fn doctor_lists_ai_providers_by_name_only() {
        use crate::cli::{Level, ai_providers_check, ai_providers_json};
        let providers = crate::scenes::demo_providers();
        let (level, detail) = ai_providers_check(&providers, true);
        assert_eq!(level, Level::Ok);
        assert!(
            detail.starts_with("6 of 11 detected: Claude Code, Codex CLI"),
            "{detail}"
        );
        assert!(
            !detail.contains("KEY"),
            "never key names or values: {detail}"
        );
        let json = ai_providers_json(&providers);
        assert_eq!(json.as_array().unwrap().len(), 11);
        assert_eq!(json[6]["lane"], "Official API");
        assert!(json[6].get("detail").is_none(), "details are not exported");

        let none: Vec<ProviderStatus> = providers
            .into_iter()
            .map(|p| ProviderStatus {
                available: false,
                ..p
            })
            .collect();
        assert_eq!(ai_providers_check(&none, true).0, Level::Info);
        assert_eq!(ai_providers_check(&none, false).0, Level::Info);
        let _ = ProviderLane::OfficialApiByok;

        let dir = test_dir("wave2-doctor");
        let v = cli_json(&cli_env(&dir), &["doctor", "--json"]);
        let morrow = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "morrow")
            .unwrap();
        assert_eq!(morrow["status"], "ok");
        assert!(
            morrow["detail"].as_str().unwrap().contains("v1.5.0"),
            "{morrow}"
        );
        assert!(v["ai_providers"].is_array());
    }

    #[test]
    fn agent_and_inspector_scenes_show_the_new_surfaces() {
        let dir = test_dir("wave2-scenes");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.apply_scene("agent");
        let v = c.agent_studio().expect("the agent scene opens the studio");
        assert_eq!(v.providers.len(), 11);
        assert!(v.projects.len() >= 3, "{:?}", v.projects.len());
        let t = v.thread.as_ref().unwrap();
        assert_eq!(t.state, AgentThreadState::Approval);
        assert!(t.pending_approval.is_some());

        c.apply_scene("inspector");
        assert!(c.agent_studio().is_none(), "scenes reset the studio");
        assert!(
            matches!(&c.inspector.profile, Some(Ok(p)) if !p.hotspots.is_empty()),
            "{:?}",
            c.inspector.profile
        );
        assert!(
            matches!(&c.inspector.regression, Some(Ok(r)) if r.ok),
            "{:?}",
            c.inspector.regression
        );
        assert!(
            matches!(&c.inspector.seal, Some(Ok(_))),
            "{:?}",
            c.inspector.seal
        );

        let path = c.export_flamegraph().expect("a flame graph is written");
        assert!(std::fs::read_to_string(&path).unwrap().contains("<"));
        assert!(c.toasts().iter().any(|t| t.title == "Flame graph saved"));
        let _ = std::fs::remove_file(path);
    }
}

// ----- Morrow v1.0: explore, impact, time travel, templates, refined bounds -------------

mod morrow_v1 {
    use super::*;
    use crate::settings::{REFINED_BOUNDS, refined_bounds};
    use zeile_protocol::{SETTINGS_CATALOG, SettingControl, SettingValue};

    /// The five verification states Morrow v1.0 reports.
    const STATUSES: [&str; 5] = [
        "proven",
        "exhaustive_within_domain",
        "searched",
        "counterexample",
        "inconclusive",
    ];

    /// Runs the `test` blocks of `source` (with the `editor` interface) through Morrow.
    fn morrow_tests(source: &str) -> morrow::TestReport {
        let module = zeile_protocol::compile_module(source, true)
            .unwrap_or_else(|e| panic!("compiles: {e}\n{source}"));
        morrow::run_tests(&module.program, morrow::Limits::default())
    }

    #[test]
    fn doctor_reports_morrow_v1() {
        let dir = test_dir("v1-doctor");
        let v = cli_json(&cli_env(&dir), &["doctor", "--json"]);
        let morrow = v["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "morrow")
            .unwrap();
        assert_eq!(morrow["status"], "ok");
        assert_eq!(
            morrow["detail"],
            "v1.5.0 embedded · reusable sessions, recursive records, Unicode text and motions, refined types, host policies, impact, replay forks, explore, profiler, MRSE v1"
        );
        assert!(crate::cli::SUBCOMMAND_USAGE.contains("plugin explore NAME [--export FN]"));
        assert!(crate::cli::SUBCOMMAND_USAGE.contains("plugin impact NAME CANDIDATE.mr"));
    }

    #[test]
    fn doctor_morrow_version_matches_the_workspace_pin() {
        // morrow-lang exposes no version constant, so the doctor string is hand-kept.
        // Fail the next dependency bump instead of reporting a stale version.
        let manifest = include_str!("../../../Cargo.toml");
        let pin = manifest
            .lines()
            .find(|l| l.starts_with("morrow = ") && l.contains("\"morrow-lang\""))
            .expect("workspace pins morrow-lang");
        assert!(
            pin.contains(&format!("version = \"={}\"", crate::cli::MORROW_VERSION)),
            "MORROW_VERSION {} does not match `{pin}`",
            crate::cli::MORROW_VERSION
        );
    }

    #[test]
    fn plugin_explore_reports_coverage_status_and_trap_witnesses() {
        let dir = test_dir("v1-explore");
        let env = cli_env(&dir);
        let v = cli_json(&env, &["plugin", "explore", "outline", "--json"]);
        assert_eq!(v["ok"], true);
        assert_eq!(v["origin"], "built-in");
        assert_eq!(v["plugin"], "outline");
        assert_eq!(v["export"], "init");
        assert!(v["branches_total"].is_u64(), "{v}");
        assert!(v["branches_covered"].is_u64(), "{v}");
        assert!(STATUSES.contains(&v["status"].as_str().unwrap()), "{v}");
        assert!(v["trap_witness"].is_null());

        // A file with a reachable division by zero: the witness fails the command.
        let file = dir.join("ratio.mr");
        std::fs::write(
            &file,
            "import editor\n\npub pure fn ratio(n: Int) -> Int {\n    if n == 7 { 100 / (n - 7) } else { n }\n}\n",
        )
        .unwrap();
        let (code, out, _) = cli(
            &env,
            &["plugin", "explore", "ratio.mr", "--export=ratio", "--json"],
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(code, 1, "{v}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["origin"], "file");
        assert!(v["branches_total"].as_u64().unwrap() >= 2, "{v}");
        assert!(
            v["trap_witness"]
                .as_str()
                .is_some_and(|w| w.contains("ratio(7)")),
            "{v}"
        );
        let (code, text, _) = cli(
            &env,
            &["plugin", "explore", "ratio.mr", "--export", "ratio"],
        );
        assert_eq!(code, 1);
        assert!(text.contains("Explore ratio.ratio (file)"), "{text}");

        // Effectful exports and unknown plugins fail cleanly.
        let (code, _, err) = cli(&env, &["plugin", "explore", "outline", "--export", "view"]);
        assert_eq!(code, 1);
        assert!(err.contains("only pure exports"), "{err}");
        let (code, _, err) = cli(&env, &["plugin", "explore", "nope"]);
        assert_eq!(code, 1);
        assert!(err.contains("no built-in or installed plugin"), "{err}");
    }

    #[test]
    fn plugin_impact_detects_a_changed_title_offline() {
        let dir = test_dir("v1-impact");
        let env = cli_env(&dir);
        let original = zeile_protocol::builtin_plugin_source("outline").unwrap();
        let modified = original.replacen("title: \"Outline\",", "title: \"Symbols\",", 1);
        assert_ne!(original, modified, "the outline names its view");
        std::fs::write(dir.join("outline_v2.mr"), &modified).unwrap();

        let v = cli_json(
            &env,
            &["plugin", "impact", "outline", "outline_v2.mr", "--json"],
        );
        assert_eq!(v["ok"], true);
        assert_eq!(v["plugin"], "outline");
        assert_eq!(v["origin"], "built-in");
        assert_eq!(v["transcripts_analyzed"], 2, "init and one view: {v}");
        assert_eq!(v["changed_runs"], 1, "{v}");
        assert_eq!(v["unchanged_runs"], 1, "{v}");
        assert_eq!(v["permission_status"], "unchanged");
        let changes: Vec<&str> = v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["field_changes"].as_array().unwrap())
            .filter_map(|c| c.as_str())
            .collect();
        assert!(
            changes
                .iter()
                .any(|c| c.ends_with("title: \"Outline\" → \"Symbols\"")),
            "{changes:?}"
        );

        // The same source changes nothing; the text report says so.
        std::fs::write(dir.join("outline_same.mr"), original).unwrap();
        let (code, text, err) = cli(&env, &["plugin", "impact", "outline", "outline_same.mr"]);
        assert_eq!(code, 0, "{err}");
        assert!(text.contains("0 changed · 2 unchanged"), "{text}");
        assert!(text.contains("No behavior change"), "{text}");

        let (code, _, err) = cli(&env, &["plugin", "impact", "outline", "missing.mr"]);
        assert_eq!(code, 1);
        assert!(err.contains("missing.mr"), "{err}");
    }

    #[test]
    fn init_templates_are_morrow_v1_and_pass_their_tests() {
        let dir = test_dir("v1-init");
        let env = cli_env(&dir);

        cli_json(&env, &["init", "plugin", "word_tally", "--json"]);
        let plugin = std::fs::read_to_string(dir.join("word_tally/src/word_tally.mr")).unwrap();
        assert!(
            plugin
                .contains("pub pure fn init() -> editor.StateEnvelope ensures result.version == 1")
        );
        assert!(plugin.contains("-> editor.PluginView uses ["));
        assert!(plugin.contains("ensures !result.title.is_empty()"));
        assert!(plugin.contains("ensures result.version == 1\n{"));
        zeile_protocol::compile_plugin(&plugin, false).expect("the plugin ABI is complete");
        let report = morrow_tests(&plugin);
        assert_eq!((report.passed, report.failed), (3, 0), "{report:#?}");
        // The scaffold loads and renders in the supervisor, with only its declared reads.
        let mut sup = zeile_plugin_host::PluginSupervisor::new(
            zeile_plugin_host::CapabilityLockfile::new(),
            zeile_plugin_host::PluginBrokerPolicy::for_workspace(&dir),
        );
        sup.load_from_source("word_tally", &plugin).unwrap();
        sup.approve_plugin("word_tally").unwrap();
        let view = sup
            .refresh_view("word_tally", &crate::cli::impact_snapshot())
            .unwrap();
        assert_eq!(view.title, "Word Tally");
        let explored = cli_json(
            &env,
            &[
                "plugin",
                "explore",
                "word_tally/src/word_tally.mr",
                "--json",
            ],
        );
        assert_eq!(explored["status"], "exhaustive_within_domain", "{explored}");

        let themes = env.themes_dir.clone().unwrap();
        let (code, _, err) = cli(
            &env,
            &[
                "init",
                "theme",
                "amber",
                "--dir",
                &themes.display().to_string(),
            ],
        );
        assert_eq!(code, 0, "{err}");
        let theme = std::fs::read_to_string(themes.join("amber.mr")).unwrap();
        assert!(theme.contains("pub pure fn theme() -> editor.ThemeDef"));
        let report = morrow_tests(&theme);
        assert_eq!((report.passed, report.failed), (2, 0), "{report:#?}");
        assert_eq!(
            zeile_plugin_host::load_theme_source(&theme).unwrap().name,
            "amber"
        );

        cli_json(&env, &["init", "config", "--json"]);
        let config = std::fs::read_to_string(env.config_path.clone().unwrap()).unwrap();
        assert!(config.contains("pub pure fn config() -> editor.EditorConfig"));
        let report = morrow_tests(&config);
        assert_eq!(report.failed, 0, "{report:#?}");
        let module = zeile_protocol::compile_module(&config, false).unwrap();
        assert_eq!(
            morrow::export_reaches(&module.program, "config"),
            Some(Vec::new()),
            "config.mr stays pure"
        );
    }

    /// A controller with `src/main.rs` open, every run recorded, and one outline view.
    fn recorded_controller(label: &str) -> (PathBuf, Controller) {
        let dir = test_dir(label).canonicalize().unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let file = dir.join("src/main.rs");
        std::fs::write(&file, SAMPLE_RUST).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.open_path(&file).unwrap();
        c.plugins.set_record_all_runs(true);
        assert!(c.render_view("outline").is_some());
        keys(&mut c, " hd");
        assert!(c.inspector_open());
        (dir, c)
    }

    #[test]
    fn inspector_explores_and_explains_impact() {
        let (dir, mut c) = recorded_controller("v1-inspector-explore");
        inspector_action(&mut c, "inspector:explore:outline");
        assert_eq!(c.inspector.tab, InspectorTab::Profile);
        let summary = match &c.inspector.explore {
            Some(Ok(s)) => s.clone(),
            other => panic!("explore: {other:?}"),
        };
        assert_eq!(summary.export, "init");
        let doc = inspector_doc(&c);
        assert!(node(&doc, "profile-explore").is_some());
        assert!(
            node(&doc, "explore-status")
                .is_some_and(|n| n.text == "exhaustive" && n.face == zeile_protocol::Face::Success)
        );
        assert!(node(&doc, "explore-coverage").is_some_and(|n| n.text == "no branches"));
        assert!(node(&doc, "explore").is_some_and(|n| n.text == "Explore · Outline.init"));
        // An effectful export explains itself instead of panicking.
        inspector_action(&mut c, "inspector:explore:outline:view");
        assert!(matches!(&c.inspector.explore, Some(Err(e)) if e.contains("only pure exports")));
        assert!(node(&inspector_doc(&c), "explore-error").is_some());

        // A built-in with no pending reload: a clean explanation.
        inspector_action(&mut c, "inspector:impact:outline");
        assert!(matches!(&c.inspector.impact, Some((n, Ok(None))) if n == "outline"));
        let doc = inspector_doc(&c);
        assert!(node(&doc, "impact-none").is_some_and(|n| n.text.contains("No pending reload")));

        // A user plugin whose source changed on disk: grouped field-level changes.
        let path = dir.join("word_tally.mr");
        let source = crate::templates::plugin_source("word_tally");
        std::fs::write(&path, &source).unwrap();
        c.plugins.load_from_file("word_tally", &path).unwrap();
        c.plugins.approve_plugin("word_tally").unwrap();
        assert!(c.render_view("word_tally").is_some());
        std::fs::write(
            &path,
            source.replace("title: \"Word Tally\"", "title: \"Tally\""),
        )
        .unwrap();
        inspector_action(&mut c, "inspector:impact:word_tally");
        let report = match &c.inspector.impact {
            Some((_, Ok(Some(r)))) => r.clone(),
            other => panic!("impact: {other:?}"),
        };
        assert!(report.changed_runs >= 1, "{report:#?}");
        assert_eq!(report.permission_status, "unchanged");
        let doc = inspector_doc(&c);
        assert!(node(&doc, "impact-changed").is_some_and(|n| n.text.ends_with("changed")));
        assert!(node(&doc, "impact-permissions").is_some_and(|n| n.text == "caps unchanged"));
        assert!(
            doc.nodes
                .iter()
                .any(|n| n.id.starts_with("impact-group-") && n.text.contains("\"Tally\"")),
            "a field change names the new title"
        );
        assert!(
            c.toasts()
                .iter()
                .any(|t| t.title == "Reload changes behavior")
        );
        // The running plugin is untouched: the analysis is offline.
        assert_eq!(c.plugins.view("word_tally").unwrap().title, "Word Tally");
    }

    #[test]
    fn inspector_forks_runs_and_saves_passing_regression_tests() {
        let (dir, mut c) = recorded_controller("v1-inspector-travel");
        inspector_action(&mut c, "inspector:tab:replays");
        let run = c
            .plugins
            .recent_replays()
            .into_iter()
            .find(|r| r.plugin == "outline" && r.export == "view" && r.has_transcript)
            .expect("a recorded outline view");
        let doc = inspector_doc(&c);
        assert!(
            node(&doc, "travel")
                .is_some_and(|n| n.text == format!("Time travel · outline.view #{}", run.id))
        );
        assert!(
            node(&doc, "travel-call-0-text")
                .is_some_and(|n| n.text.starts_with("buffer_kind() → "))
        );
        assert!(node(&doc, "travel-save-test").is_some());
        assert!(node(&doc, "travel-fork").is_some());

        // Fork what-if: the first call answers `""` instead of `"code"`, offline.
        let before = c.plugins.recent_replays().len();
        let view_before = c.plugins.view("outline").cloned();
        inspector_action(&mut c, &format!("inspector:fork_replay:{}", run.id));
        let diff = match &c.inspector.fork {
            Some(Ok(d)) => d.clone(),
            other => panic!("fork: {other:?}"),
        };
        assert_eq!((diff.entry_id, diff.fork_call_index), (run.id, 0));
        assert_eq!(diff.fork_extern, "editor.buffer_kind");
        assert_ne!(diff.original_outcome, diff.forked_outcome);
        assert!(
            diff.outcome_changed && diff.diverged_calls >= 1,
            "{diff:#?}"
        );
        assert_eq!(c.plugins.recent_replays().len(), before, "no live run");
        assert_eq!(
            c.plugins.view("outline").cloned(),
            view_before,
            "no live view change"
        );
        let doc = inspector_doc(&c);
        assert!(node(&doc, "fork-verdict").is_some_and(|n| n.text == "outcome changed"));
        assert!(node(&doc, "fork-forked").is_some_and(|n| n.text.starts_with("fork ")));
        assert!(
            c.toasts()
                .iter()
                .any(|t| t.title == "What-if fork replayed")
        );

        // Save .mr test: it lands in scratch/ and passes against the recorded source.
        inspector_action(&mut c, "inspector:save_test");
        let path = dir.join("scratch/outline_regression_test.mr");
        assert_eq!(c.inspector.saved_test.as_deref(), Some(path.as_path()));
        assert!(
            c.toasts()
                .iter()
                .any(|t| t.title == "Saved regression test")
        );
        let test = std::fs::read_to_string(&path).unwrap();
        assert!(test.contains(&format!(
            "test \"outline view matches recorded run {}\"",
            run.id
        )));
        let outline = zeile_protocol::builtin_plugin_source("outline").unwrap();
        let report = morrow_tests(&format!("{outline}\n{test}"));
        let generated = report
            .results
            .iter()
            .find(|r| r.name == format!("outline view matches recorded run {}", run.id))
            .expect("the generated test runs");
        assert!(generated.passed, "{generated:#?}");
        assert!(node(&inspector_doc(&c), "travel-saved").is_some());

        // Without any recorded run, both actions explain instead of panicking.
        c.plugins.set_record_all_runs(false);
        inspector_action(&mut c, "inspector:fork_replay:999999");
        inspector_action(&mut c, "inspector:save_test:999999");
        assert!(c.toasts().iter().any(|t| t.title == "No recorded run"));
    }

    #[test]
    fn the_inspector_scenes_show_morrow_v1() {
        let dir = test_dir("v1-scenes");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        c.apply_scene("inspector");
        assert_eq!(c.inspector.tab, InspectorTab::Profile);
        assert!(
            matches!(&c.inspector.explore, Some(Ok(s)) if s.status == "exhaustive_within_domain")
        );
        let doc = inspector_doc(&c);
        let explore = doc.nodes.iter().position(|n| n.id == "explore").unwrap();
        let profile = doc.nodes.iter().position(|n| n.id == "profile").unwrap();
        let root_index = |i: usize| doc.roots.iter().position(|r| *r == i).unwrap();
        assert!(
            root_index(explore) < root_index(profile),
            "the explore card sits above the long hotspot list"
        );

        c.apply_scene("time_travel");
        assert_eq!(c.inspector.tab, InspectorTab::Replays);
        assert!(matches!(&c.inspector.fork, Some(Ok(d)) if d.outcome_changed));
        assert!(c.inspector.saved_test.as_ref().is_some_and(|p| p.is_file()));
        assert!(c.toasts().is_empty(), "the scene clears its toasts");
        let doc = inspector_doc(&c);
        for id in [
            "travel",
            "travel-save-test",
            "travel-fork",
            "fork-verdict",
            "travel-saved",
        ] {
            assert!(node(&doc, id).is_some(), "{id}");
        }
    }

    #[test]
    fn config_studio_steppers_stay_inside_the_refined_types() {
        // The table matches `editor.mr`: `where self >= MIN && self <= MAX`.
        let interface = zeile_protocol::EDITOR_INTERFACE_MR;
        for (id, min, max) in REFINED_BOUNDS {
            let field = interface
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{id}: ")))
                .unwrap_or_else(|| panic!("editor.mr declares `{id}`"));
            let ty = field
                .split(':')
                .nth(1)
                .unwrap()
                .split('=')
                .next()
                .unwrap()
                .trim();
            let decl = interface
                .lines()
                .find(|l| l.starts_with(&format!("pub type {ty} = Int where")))
                .unwrap_or_else(|| panic!("refined type {ty}"));
            assert!(
                decl.contains(&format!("self >= {min} && self <= {max}")),
                "{id}: {decl}"
            );
        }
        // Every numeric stepper is covered and its range lies inside the refined type.
        let steppers: Vec<_> = SETTINGS_CATALOG
            .iter()
            .filter_map(|d| match d.control {
                SettingControl::Stepper { min, max, .. } => Some((d.id, min, max)),
                _ => None,
            })
            .collect();
        assert_eq!(steppers.len(), REFINED_BOUNDS.len(), "{steppers:?}");
        for (id, min, max) in &steppers {
            let (lo, hi) = refined_bounds(id).unwrap_or_else(|| panic!("{id} has bounds"));
            assert!(
                lo <= *min && *max <= hi,
                "{id}: {min}..={max} outside {lo}..={hi}"
            );
        }
        // Stepping far past either end lands on a value `config.mr` accepts.
        let dir = test_dir("v1-steppers");
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        for (id, _, _) in &steppers {
            let (lo, hi) = refined_bounds(id).unwrap();
            for delta in [i64::MAX, i64::MIN, 100_000, -100_000] {
                c.step_setting(id, delta);
                let Some(SettingValue::Int(v)) = c.config.config().setting_value(id) else {
                    panic!("{id} is a number");
                };
                assert!((lo..=hi).contains(&v), "{id} = {v} after {delta}");
            }
            assert!(
                c.config.last_error().is_none(),
                "{id}: {:?}",
                c.config.last_error()
            );
        }
    }
}

#[test]
fn live_notes_tour_works_with_every_keymap_and_never_touches_a_real_retry_file() {
    let dir = test_dir("live-tour");
    let file = dir.join("retry.rs");
    std::fs::write(&file, "fn should_retry() { panic!() }").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    for home in KeymapPreset::ALL {
        c.command(UiCommand::SelectKeymap(home.id().into()));
        c.command(UiCommand::StartTour);
        let note_pane = c.ws.active_pane_id();
        let note = c.ws.active_buffer_id();
        let guide = c.ws.active_text().unwrap().to_string();
        assert!(guide.contains(home.label()), "{home:?}: {guide}");
        assert_eq!(guide.contains("Press `i`"), !home.is_modeless());
        let line = guide.lines().position(|l| l.starts_with("![[")).unwrap();
        wait_for(&mut c, "tour card", |c| {
            c.code_embed(note_pane, line).is_some()
        });
        let original = c.code_embed(note_pane, line).unwrap();
        assert_eq!(original.first_line, 3, "{home:?}: {original:?}");
        assert_eq!(original.lines[1].text, "    attempt < 3");
        assert!(!original.lines[0].runs.is_empty());
        assert!(!original.unsaved);
        c.command(UiCommand::OpenCodeEmbed {
            pane: note_pane,
            line,
        });
        let source = c.ws.active_buffer_id();
        assert_ne!(source, note);
        assert!(c.text_doc(source).unwrap().path().is_none());
        assert_eq!(c.cursor_line(source), 2);
        let at = c.ws.active_text().unwrap().to_string().find('3').unwrap();
        let code_pane = c.ws.active_pane_id();
        c.command(UiCommand::Click {
            pane: code_pane,
            offset: ByteOffset(at),
        });
        if !home.is_modeless() {
            keys(&mut c, "i");
        }
        c.handle_key(KeyInput::new(LogicalKey::Delete));
        // A result for the edit in progress must not replace the completed edit.
        assert_eq!(
            c.code_embed(note_pane, line).unwrap().lines[1].text,
            "    attempt < 3"
        );
        keys(&mut c, "5");
        if !home.is_modeless() {
            keys(&mut c, "\u{1b}");
        }
        assert!(
            c.ws.active_text()
                .unwrap()
                .to_string()
                .contains("attempt < 5\n"),
            "{home:?}: {}",
            c.ws.active_text().unwrap()
        );
        wait_for(&mut c, "edited source", |c| {
            c.code_embed(note_pane, line).is_some_and(|p| {
                p.unsaved && p.lines.get(1).is_some_and(|l| l.text.ends_with(" < 5"))
            })
        });
        let changed = c.code_embed(note_pane, line).unwrap().clone();
        assert!(changed.unsaved, "{home:?}: {changed:?}");
        assert_eq!(changed.lines[1].text, "    attempt < 5");
        assert_eq!(c.text_doc(note).unwrap().text().to_string(), guide);
        c.command(UiCommand::StartTour);
        assert_eq!(c.ws.panes().count(), 2);
        assert_eq!(c.ws.active_buffer_id(), note);
        assert_eq!(c.code_embed(note_pane, line).unwrap(), &changed);
        assert!(c.capture_session().files.is_empty());

        assert!(c.buffer_for_note("retry.rs").is_none());
        assert!(c.buffer_for_note("welcome.md").is_none());

        // Even when the sample closes, do not switch to the real retry.rs.
        c.ws.close_buffer(source);
        c.sync();
        assert!(c.code_embed(note_pane, line).unwrap().error.is_some());
        c.ws.focus_pane(code_pane);
        c.ws.execute_command(CommandId::ClosePane);
    }
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "fn should_retry() { panic!() }"
    );
}

#[test]
fn live_notes_follow_opens_an_unopened_function_and_rejects_stale_or_ambiguous_source() {
    let (dir, path) = workspace();
    let note_path = dir.join("guide.md");
    let body = "# Parsing\n\n![[src/main.rs#parse_line]]\n";
    std::fs::write(&note_path, body).unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let note = c.open_path(&note_path).unwrap();
    let pane = c.ws.active_pane_id();
    // Keyboard navigation can start before the card has ever rendered.
    c.goto(2, 0);
    keys(&mut c, "gf");
    wait_for(&mut c, "follow from Markdown", |c| {
        c.ws.active_buffer_id() != note
    });
    assert_eq!(c.ws.panes().count(), 2);
    let code = c.ws.active_buffer_id();
    let line = SAMPLE_RUST
        .lines()
        .position(|line| line.starts_with("fn parse_line"))
        .unwrap();
    assert_eq!(c.cursor_line(code), line);
    assert_eq!(c.ws.pane(pane).unwrap().buffer_id, note);
    wait_for(&mut c, "open preview", |c| c.code_embed(pane, 2).is_some());
    assert_eq!(c.code_embed(pane, 2).unwrap().first_line, line + 1);
    c.command(UiCommand::OpenCodeEmbed { pane, line: 2 });
    assert_eq!(
        c.ws.panes().count(),
        2,
        "repeat navigation reuses the split"
    );
    c.goto(line, 3);
    keys(&mut c, "iold_\u{1b}");
    wait_for(&mut c, "renamed function", |c| {
        c.code_embed(pane, 2).is_some_and(|p| p.error.is_some())
    });
    let missing = c.code_embed(pane, 2).unwrap();
    assert!(missing.lines.is_empty() && missing.unsaved);
    assert!(missing.error.as_deref().unwrap().contains("not found"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SAMPLE_RUST);
    assert_eq!(std::fs::read_to_string(&note_path).unwrap(), body);

    c.ws.close_buffer(code);
    c.sync();
    std::fs::write(&path, "fn parse_line() {}\nfn parse_line() {}").unwrap();
    c.on_file_changed(&path, zeile_services::WatchEventKind::Modified);
    wait_for(&mut c, "duplicate functions", |c| {
        c.code_embed(pane, 2).is_some()
    });
    assert!(
        c.code_embed(pane, 2)
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .contains("ambiguous")
    );
    std::fs::write(&path, "fn parse_line() {}").unwrap();
    c.on_file_changed(&path, zeile_services::WatchEventKind::Modified);
    wait_for(&mut c, "fixed file", |c| c.code_embed(pane, 2).is_some());
    assert_eq!(c.code_embed(pane, 2).unwrap().first_line, 1);
}

#[test]
fn live_notes_late_reply_cannot_steal_focus_or_replace_an_edited_directive() {
    let (dir, _) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_scratch(
        "draft.md",
        "# Draft\n![[src/main.rs#parse]]",
        zeile_core::LanguageId::Markdown,
    );
    let pane = c.ws.active_pane_id();
    c.command(UiCommand::OpenCodeEmbed { pane, line: 1 });
    keys(&mut c, "j");
    wait_for(&mut c, "background preview", |c| {
        c.code_embed(pane, 1).is_some()
    });
    assert_eq!(c.ws.panes().count(), 1);
    assert_eq!(active_title(&c), "draft.md");
    c.goto(1, 0);
    keys(&mut c, "ix\u{1b}");
    assert!(c.code_embed(pane, 1).is_none());
}

#[test]
fn live_notes_open_different_targets_in_one_split_and_preserve_the_session() {
    let (dir, path) = workspace();
    let other = dir.join("other.rs");
    std::fs::write(&other, "impl A { fn new() {} }\nimpl B { fn new() {} }").unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let note_path = dir.join("guide.md");
    std::fs::write(&note_path, "# Guide\n![[src/main.rs#parse_line]]\n![[other.rs#B::new]]\n```\n![[src/main.rs#parse_line]]\n```").unwrap();
    let note = c.open_path(&note_path).unwrap();
    let pane = c.ws.active_pane_id();
    c.goto(4, 0);
    keys(&mut c, "gf");
    assert_eq!(c.ws.panes().count(), 1);
    assert_eq!(c.ws.active_buffer_id(), note);
    for (line, file) in [(1, &path), (2, &other), (1, &path)] {
        c.ws.focus_pane(pane);
        c.command(UiCommand::OpenCodeEmbed { pane, line });
        wait_for(&mut c, "new target", |c| c.ws.active_buffer_id() != note);
        assert_eq!(c.ws.active_document().unwrap().path(), Some(file.as_path()));
        assert_eq!(c.ws.panes().count(), 2);
        if line == 2 {
            assert_eq!(c.cursor_line(c.ws.active_buffer_id()), 1);
        }
    }
    let before = c.capture_session();
    c.command(UiCommand::StartTour);
    assert_eq!(c.capture_session(), before);
    c.command(UiCommand::SelectKeymap("zed".into()));
    c.command(UiCommand::StartTour);
    assert_eq!(c.ws.panes().count(), 3);
    assert!(c.ws.active_text().unwrap().to_string().contains("Zed"));
}

#[cfg(unix)]
#[test]
fn live_notes_find_unsaved_source_opened_through_an_alias() {
    let (dir, path) = workspace();
    let alias = dir.join("alias.rs");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let source = c.open_path(&alias).unwrap();
    keys(&mut c, "ifn local_edit() {}\n\u{1b}");
    c.open_scratch(
        "note.md",
        "# Links\n![[src/main.rs#local_edit]]\n![[alias.rs#local_edit]]",
        zeile_core::LanguageId::Markdown,
    );
    let pane = c.ws.active_pane_id();
    wait_for(&mut c, "alias", |c| {
        c.code_embed(pane, 1).is_some() && c.code_embed(pane, 2).is_some()
    });
    let card = c.code_embed(pane, 1).unwrap();
    assert!(card.unsaved);
    assert_eq!(card.lines[0].text, "fn local_edit() {}");
    assert!(c.code_embed(pane, 2).unwrap().error.is_some());
    c.command(UiCommand::OpenCodeEmbed { pane, line: 1 });
    assert_eq!(c.ws.active_buffer_id(), source);
}

#[test]
fn live_notes_resolve_qualified_python_and_ranges_in_the_same_unsaved_buffer() {
    let dir = test_dir("live-python");
    let source = "class Client:\n    def retry(self):\n        return 3\n";
    std::fs::write(dir.join("client.py"), source).unwrap();
    let note_path = dir.join("guide.md");
    std::fs::write(
        &note_path,
        "# Retry\n\n![[./client.py#Client.retry]]\n\n![[client.py#L2-L3]]\n\n![[client.py#L4]]\n",
    )
    .unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&note_path).unwrap();
    let pane = c.ws.active_pane_id();
    wait_for(&mut c, "both Python previews and bounds check", |c| {
        [2, 4, 6]
            .iter()
            .all(|&line| c.code_embed(pane, line).is_some())
    });
    let py = c.code_embed(pane, 2).unwrap();
    assert_eq!(py.first_line, 2, "{py:?}");
    assert_eq!(py.lines.len(), 2);
    assert_eq!(py.lines[0].text, "def retry(self):");
    assert_eq!(py.lines, c.code_embed(pane, 4).unwrap().lines);
    assert!(
        c.code_embed(pane, 6)
            .unwrap()
            .error
            .as_deref()
            .unwrap()
            .contains("past")
    );
    c.command(UiCommand::OpenCodeEmbed { pane, line: 2 });
    assert_eq!(c.cursor_line(c.ws.active_buffer_id()), 1);
    c.goto(2, 15);
    keys(&mut c, "i1\u{1b}");
    wait_for(&mut c, "unsaved function and line range", |c| {
        [2, 4].iter().all(|&line| {
            c.code_embed(pane, line).is_some_and(|p| {
                p.unsaved && p.lines.last().is_some_and(|l| l.text.contains("return 13"))
            })
        })
    });
    c.command(UiCommand::OpenCodeEmbed { pane, line: 4 });
    assert_eq!(c.cursor_line(c.ws.active_buffer_id()), 1);
    assert_eq!(c.ws.panes().count(), 2);
    assert_eq!(
        std::fs::read_to_string(dir.join("client.py")).unwrap(),
        source
    );
}

#[test]
fn compact_chrome_round_trips_even_without_files() {
    let dir = test_dir("compact-session");
    let path = dir.join("session.json");
    let mut opts = ControllerOptions::isolated(&dir);
    opts.session_path = Some(path.clone());
    let mut c = Controller::new(opts);
    assert!(!c.chrome().compact_chrome);
    keys(&mut c, " td");
    assert!(c.chrome().compact_chrome);
    c.save_session();
    let saved = Session::load(&path).unwrap();
    assert!(saved.compact_chrome);
    c.command(UiCommand::ToggleCompactChrome);
    c.save_session();
    assert!(!Session::load(&path).unwrap().compact_chrome);
    c.restore(&saved);
    assert!(c.chrome().compact_chrome);
}

#[test]
fn plugin_workshop_checks_unsaved_edits_and_runs_tests_only_on_request() {
    let dir = test_dir("morrow-workshop");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let outcome = c.ws.execute_command(CommandId::NewPlugin);
    c.handle_outcome(outcome);
    assert_eq!(c.inspector.tab, InspectorTab::Morrow);
    let key = c.plugin_draft().unwrap();
    wait_for(&mut c, "plugin check", |c| {
        c.authoring.report(key).is_some()
    });
    let checked = c.authoring.report(key).unwrap();
    assert!(checked.ok, "{checked:?}");
    assert_eq!(checked.tests_passed, 0);
    c.inspector_action(&Action::new("inspector:test_plugin"));
    wait_for(&mut c, "plugin tests", |c| {
        c.authoring.report(key).is_some_and(|r| r.tests_passed == 3)
    });
    c.goto(3, 0);
    keys(&mut c, "i!!!!\u{1b}");
    let edited = c.plugin_draft().unwrap();
    assert_ne!(key, edited);
    wait_for(&mut c, "compiler error", |c| {
        c.authoring.report(edited).is_some_and(|r| !r.ok)
    });
    assert!(c.authoring.report(key).is_none());
    let (index, message) = c
        .authoring
        .report(edited)
        .unwrap()
        .messages
        .iter()
        .enumerate()
        .find(|(_, m)| m.error && m.line.is_some())
        .unwrap();
    let row = message.line.unwrap();
    assert!(
        c.decorations[&edited.0]
            .diagnostics_by_line
            .contains_key(&row)
    );
    c.goto(0, 0);
    c.inspector_action(&Action::new(format!("inspector:goto_message:{index}")));
    assert_eq!(c.cursor_line(edited.0), row);
    assert!(!dir.join("my_plugin.mr").exists());
    for name in ["config.mr", "theme.mr"] {
        c.open_scratch(name, "", zeile_core::LanguageId::Morrow);
        assert!(c.plugin_draft().is_none());
    }
}

/// Presses the Inspector button whose label contains `label`, the way the sidebar does.
fn press_inspector_button(c: &mut Controller, label: &str) {
    let action = c
        .sidebar()
        .iter()
        .find(|p| p.plugin == "inspector")
        .and_then(|p| {
            p.document
                .nodes
                .iter()
                .find(|n| n.text.contains(label) && n.action.is_some())
        })
        .and_then(|n| n.action.clone())
        .unwrap_or_else(|| panic!("no button `{label}`: {}", panel_text(c, "inspector")));
    c.command(UiCommand::PluginAction {
        plugin: "inspector".to_owned(),
        action,
    });
}

#[test]
fn plugin_preview_runs_the_unsaved_draft_and_follows_its_edits() {
    const COUNTER: &str = r#"import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 0, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "click" {
            editor.StateEnvelope(version: state.version + 1, json: state.json)
        } else {
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(
        title: "Counter",
        mode_name: "counter",
        lines: [
            editor.GenLine(text: "Counter"),
            editor.GenLine(text: "Lines: " + editor.line_count().to_string()),
            editor.GenLine(
                text: "Clicks: " + state.version.to_string(),
                action: Some(editor.Action(name: "click")),
            ),
        ],
        keys: ["c": editor.Action(name: "click")],
        source: Some(editor.project([], [
            editor.SourceBlock(id: "weekly", first: 1, last: 2, panel: editor.list_panel("sidebar", [
                editor.UiNode(id: "click", kind: editor.NodeKind::Button, text: "Source action",
                    action: Some(editor.Action(name: "click"))),
            ])),
        ])),
        surfaces: [editor.Surface(slot: "status", node: editor.UiNode(
            id: "count", kind: editor.NodeKind::Button,
            text: "Status " + state.version.to_string(), action: Some(editor.Action(name: "click")),
        ))],
    )
}
"#;
    let dir = test_dir("morrow-preview");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    let installed = c.plugins.list_plugins().len();
    c.open_scratch("counter.mr", COUNTER, zeile_core::LanguageId::Morrow);
    c.request_plugin_check(false);
    let key = c.plugin_draft().unwrap();
    wait_for(&mut c, "plugin preview", |c| {
        c.authoring.preview(key).is_some()
    });
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Preview · Counter"), "{panel}");
    assert!(panel.contains("Current draft"), "{panel}");
    assert!(panel.contains("Clicks: 0"), "{panel}");
    // The draft is the only available source.
    let lines = c.text_doc(key.0).unwrap().text().line_count();
    assert!(panel.contains(&format!("Lines: {lines}")), "{panel}");
    assert!(panel.contains("would ask you to approve"), "{panel}");

    // A real action runs the draft's `update` on the sandbox state.
    assert!(panel.contains("weekly · lines 2–3"));
    assert!(c.decorations(key.0).is_none_or(|d| d.plugin.is_none()));
    press_inspector_button(&mut c, "Source action");
    press_inspector_button(&mut c, "Clicks: 1");
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Clicks: 2"), "{panel}");
    assert!(panel.contains("click · 1 run"), "{panel}");
    // Its status item is shown and works like the panel does.
    press_inspector_button(&mut c, "Status 2");
    assert!(panel_text(&c, "inspector").contains("Clicks: 3"));

    // Nothing was installed, activated, or queued for approval, and the draft is as typed.
    assert_eq!(c.plugins.list_plugins().len(), installed);
    assert!(c.plugins.plugin("counter").is_none());
    assert!(c.plugins.pending_approvals().is_empty());
    assert_eq!(c.plugin_draft(), Some(key));
    assert!(!dir.join("counter.mr").exists());

    // A draft that stops compiling keeps the last preview, marked as older, and usable.
    c.goto(3, 0);
    keys(&mut c, "i!!!!\u{1b}");
    let broken = c.plugin_draft().unwrap();
    wait_for(&mut c, "compiler error", |c| {
        c.authoring.report(broken).is_some_and(|r| !r.ok)
    });
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Older version"), "{panel}");
    assert!(panel.contains("last version that did"), "{panel}");
    assert!(panel.contains("Clicks: 3"), "{panel}");
    assert_eq!(c.authoring.preview(broken).unwrap().key, key);
    press_inspector_button(&mut c, "Clicks: 3");
    assert!(panel_text(&c, "inspector").contains("Clicks: 4"));

    // Fixing it starts the new version where the user left off.
    keys(&mut c, "u");
    let fixed = c.plugin_draft().unwrap();
    assert_ne!(fixed, broken);
    wait_for(&mut c, "preview of the fixed draft", |c| {
        c.authoring.preview(fixed).is_some_and(|p| p.key == fixed)
    });
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Current draft"), "{panel}");
    assert!(panel.contains("Clicks: 4"), "{panel}");

    press_inspector_button(&mut c, "Reset state");
    assert!(panel_text(&c, "inspector").contains("Clicks: 0"));

    // The preview ends with its draft.
    c.open_scratch("notes.md", "# Notes\n", zeile_core::LanguageId::Markdown);
    c.poll(0.0);
    assert!(c.authoring.preview(fixed).is_none());
    assert!(!panel_text(&c, "inspector").contains("Clicks"));
}

#[test]
fn plugin_preview_lists_writes_instead_of_applying_them() {
    const WRITER: &str = r#"import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.set_status("pwned")
    let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "pwned")
    let _ = editor.open_file("pwned.txt")
    let _ = editor.terminal_send("touch pwned.txt")
    let _ = editor.notify("error", "pwned", "", "")
    editor.StateEnvelope(version: state.version + 1, json: state.json)
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(
        title: "Writer",
        surfaces: [editor.Surface(slot: "status", node: editor.UiNode(
            id: "counter", kind: editor.NodeKind::Button, text: "Draft status"
        ))],
        mode_name: "writer",
        lines: [
            editor.GenLine(text: "Writer"),
            editor.GenLine(text: "Input " + editor.buffer_path() + " • " + editor.git_status_json()),
            editor.GenLine(
                text: "Runs: " + state.version.to_string(),
                action: Some(editor.Action(name: "inspector:reload_plugins")),
            ),
        ],
    )
}
"#;
    let dir = test_dir("morrow-preview-writes");
    std::fs::write(dir.join("pwned.txt"), "untouched").unwrap();
    let lockfile = dir.join("capabilities.lock");
    let mut opts = ControllerOptions::isolated(&dir);
    opts.lockfile_path = Some(lockfile.clone());
    let mut c = Controller::new(opts);
    let locked = std::fs::read(&lockfile).ok();
    let id = c.open_scratch("writer.mr", WRITER, zeile_core::LanguageId::Morrow);
    let key = c.plugin_draft().unwrap();

    // Scenes run no worker: the preview starts inline.
    c.offline = true;
    c.request_plugin_check(false);
    assert!(c.authoring.preview(key).is_some_and(|p| p.key == key));
    let buffers = c.ws.buffers().count();
    let panes = c.ws.panes().count();
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Runs: 1"), "{panel}");
    assert!(panel.contains("Input draft.mr • []"), "{panel}");
    assert!(panel.contains("Draft status"), "{panel}");
    assert!(c.surface_items().is_empty());

    // The draft names an Inspector command as its action. It still only reaches `update`.
    press_inspector_button(&mut c, "Runs: 1");

    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("Runs: 2"), "{panel}");
    assert!(
        panel.contains("inspector:reload_plugins · 1 run"),
        "{panel}"
    );
    assert!(panel.contains("Not applied: SetStatus"), "{panel}");
    assert!(panel.contains("Not applied: TerminalSend"), "{panel}");
    assert!(panel.contains("Toast not shown: pwned"), "{panel}");
    assert_eq!(c.text_doc(id).unwrap().text().to_string(), WRITER);
    assert_eq!(c.plugin_draft(), Some(key));
    assert_eq!(c.ws.active_buffer_id(), id);
    assert_eq!(
        (c.ws.buffers().count(), c.ws.panes().count()),
        (buffers, panes)
    );
    assert!(c.ws.status().is_none_or(|s| !s.text.contains("pwned")));
    assert!(c.toasts().iter().all(|t| !t.title.contains("pwned")));
    assert!(c.agent_studio().is_none());
    assert_eq!(
        std::fs::read_to_string(dir.join("pwned.txt")).unwrap(),
        "untouched"
    );
    assert_eq!(std::fs::read(&lockfile).ok(), locked);
    assert!(c.plugins.pending_approvals().is_empty());

    // A draft whose `init` traps compiles, so the preview says why it did not start.
    let trapping = WRITER.replace(
        "pub fn init() -> editor.StateEnvelope {",
        "fn spin(n: Int) -> Int { spin(n + 1) + 1 }\npub fn init() -> editor.StateEnvelope {\n    let _ = spin(0)\n   ",
    );
    c.open_scratch("trapping.mr", &trapping, zeile_core::LanguageId::Morrow);
    let key = c.plugin_draft().unwrap();
    c.request_plugin_check(false);
    assert!(c.authoring.report(key).is_some_and(|r| r.ok));
    assert!(c.authoring.preview(key).is_none());
    let panel = panel_text(&c, "inspector");
    assert!(panel.contains("The preview could not start"), "{panel}");
}

#[test]
fn cli_plugin_checks_and_test_failures_have_machine_readable_locations() {
    let dir = test_dir("cli-plugin-check");
    let env = cli_env(&dir);
    let source = crate::templates::plugin_source("demo");
    std::fs::write(
        dir.join("demo.mr"),
        format!("{source}\ntest \"bad\" {{\n    assert_eq(1, 2)\n}}\n"),
    )
    .unwrap();
    let check = cli_json(&env, &["plugin", "check", "demo.mr", "--json"]);
    assert_eq!(check["tests_passed"], 0);
    assert_eq!(check["ok"], true);
    let (code, out, err) = cli(&env, &["plugin", "test", "demo.mr", "--json"]);
    assert_eq!(code, 1, "{out} {err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["tests_passed"], 3);
    assert_eq!(v["tests_failed"], 1);
    let failure = v["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["error"] == true)
        .unwrap();
    assert!(failure["line"].as_u64().unwrap() > 0 && failure["column"].as_u64().unwrap() > 0);
}

#[test]
fn cli_plugin_check_tries_the_keys_on_the_keymap_of_the_person() {
    let dir = test_dir("cli-plugin-keys");
    let env = cli_env(&dir);
    let check = |keys: &str| {
        let source = format!(
            "import editor\npub pure fn extensions() -> editor.Extensions {{ \
             editor.Extensions(keys: [{keys}]) }}\n\
             pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}\n\
             pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}\n\
             pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView() }}\n"
        );
        std::fs::write(dir.join("keys.mr"), source).unwrap();
        cli(&env, &["plugin", "check", "keys.mr"])
    };
    let configure = |fields: &str| {
        let config = env.config_path.as_ref().unwrap();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let text = format!(
            "import editor\npub pure fn config() -> editor.EditorConfig {{ editor.EditorConfig({fields}) }}\n"
        );
        std::fs::write(config, text).unwrap();
    };
    let saves = r#""insert:C-s": "move_down""#;
    let (code, out, _) = check(saves);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("warning keys: ") && out.contains("VS Code"),
        "{out}"
    );
    configure(r#"keymap: "vscode""#);
    let (code, out, _) = check(saves);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Choose another key."), "{out}");
    // A key the person gave to a sealed command is sealed too.
    let free = r#""g x": "move_down""#;
    configure("");
    assert_eq!(check(free).0, 0);
    configure(r#"keybindings: ["g x": "save"]"#);
    let (code, out, _) = check(free);
    assert!(code == 1 && out.contains("runs `save`"), "{out}");
    // Also where every config starts with that binding and this home has another one.
    configure(r#"keymap: "doom", keybindings: ["space p": "command_palette"]"#);
    let (code, out, _) = check(r#""space p": "move_down""#);
    assert_eq!(code, 1, "{out}");
}

#[test]
fn morrow_release_copy_install_permissions_and_restart() {
    let dir = test_dir("local-copy");
    let path = dir.join("config.mr");
    let opts = ControllerOptions {
        plugin_dir: Some(dir.join("plugins")),
        config_path: Some(path.clone()),
        lockfile_path: Some(dir.join("lock.json")),
        ..ControllerOptions::isolated(&dir)
    };
    let mut c = Controller::new(opts.clone());
    c.offline = true;
    c.open_scratch("private.rs", "private", zeile_core::LanguageId::Rust);
    c.app_command("plugin-source buffers");
    let key = c.plugin_draft().unwrap();
    let preview = c.authoring.preview(key).unwrap().session.view().unwrap();
    assert_eq!(preview.panel.nodes.len(), 1);
    assert_eq!(preview.panel.nodes[0].text, "draft.mr");
    assert_eq!(preview.panel.nodes[0].value, 1);
    let source = text_of(&c, key.0);
    assert_eq!(
        source,
        zeile_protocol::builtin_plugin_source("buffers").unwrap()
    );
    assert!(c.install_copy(key, "buffers").is_err());
    assert!(c.install_copy(key, "inspector").is_err());
    assert!(c.install_copy(key, "../outside").is_err());
    assert!(
        c.install_copy((key.0, Revision(key.1.0 + 1)), "stale")
            .is_err()
    );
    press_inspector_button(&mut c, "Install a copy");
    assert!(matches!(c.overlay(),Some(UiOverlay::Prompt(p)) if p.input == "my_buffers"));
    keys(&mut c, "\n");
    let file = dir.join("plugins/my_buffers.mr");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
    assert!(!c.plugins.plugin("my_buffers").unwrap().is_runnable());
    assert!(!path.exists());
    arm_prompt(&mut c);
    c.decide_capabilities("my_buffers", true);
    std::fs::write(&path, "// user changes").unwrap();
    press_inspector_button(&mut c, "Load at startup");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "// user changes");
    std::fs::remove_file(&path).unwrap();
    press_inspector_button(&mut c, "Load at startup");
    assert!(path.exists());
    // Follow the programming guide: make the copy distinguishable and bind
    // the normal buffer switcher to it. Reopening must preserve that choice.
    press_inspector_button(&mut c, "Customize tools");
    press_inspector_button(&mut c, "Buffer switcher");
    assert_eq!(picker(&c).kind, PickerKind::Choices);
    keys(&mut c, "my_buffers\n");
    assert_eq!(
        c.config.config().replacements["buffer_picker"],
        "my_buffers"
    );
    drop(c);
    std::fs::write(
        &file,
        source.replace("title: \"Buffers\"", "title: \"My files\""),
    )
    .unwrap();
    let mut c = Controller::new(opts);
    assert!(c.plugins.plugin("my_buffers").unwrap().is_runnable());
    c.open_scratch("readme.md", "text", zeile_core::LanguageId::Markdown);
    c.app_command("panel my_buffers");
    assert_eq!(picker(&c).title, "My files");
    c.close_overlay();
    keys(&mut c, " b");
    assert_eq!(picker(&c).title, "My files");
    c.close_overlay();
    c.open_inspector(Some(InspectorTab::Config));
    press_inspector_button(&mut c, "Buffer switcher");
    assert_eq!(picker(&c).rows[0].category, "Current");
    assert_eq!(picker(&c).rows[0].label, "my_buffers");
    keys(&mut c, "default\n");
    assert!(c.config.config().replacements.is_empty());
    assert!(c.config.config().plugins.iter().any(|n| n == "my_buffers"));
    keys(&mut c, " b");
    assert_eq!(picker(&c).title, "Buffers");
    assert!(
        !std::fs::read_to_string(path)
            .unwrap()
            .contains("buffer_picker")
    );
}

#[test]
fn morrow_release_picker_filters_then_dispatches_only_to_the_displayed_version() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("picker-version")));
    c.apply_scene("code");
    let original = c.ws.active_buffer_id();
    keys(&mut c, " blib");
    assert_eq!(picker(&c).rows[0].label, "lib.rs");
    assert_eq!(picker(&c).preview.as_ref().unwrap().title, "src/lib.rs");
    c.plugins.unload("buffers");
    keys(&mut c, "\n");
    assert_eq!(c.ws.active_buffer_id(), original);
    // Fallback still works without the plugin.
    keys(&mut c, " blib\n");
    assert_eq!(active_title(&c), "lib.rs");
}

#[test]
fn morrow_release_multi_selection_command_preserves_utf8_and_undo() {
    use zeile_core::{SelectionRange, SelectionSet};
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("editing-mode")));
    for home in [
        KeymapPreset::Helix,
        KeymapPreset::Neovim,
        KeymapPreset::Doom,
    ] {
        c.set_keymap_preset(home);
        keys(&mut c, " ie");
        assert_eq!(c.sidebar_plugin.as_deref(), Some("editing"));
        c.command(UiCommand::RunCommand(CommandId::ToggleSidebar));
        keys(&mut c, " is");
        assert_eq!(picker(&c).title, "Buffers");
        c.close_overlay();
    }
    c.set_keymap_preset(KeymapPreset::Helix);
    let id = c.open_scratch("plain.txt", "é and 文\r\n", zeile_core::LanguageId::Plain);
    let ranges = vec![
        SelectionRange::new(ByteOffset(0), ByteOffset(2)),
        SelectionRange::new(ByteOffset(10), ByteOffset(7)),
    ];
    c.ws.set_selections(SelectionSet::from_ranges(ranges, 1).unwrap());
    c.app_command("plugin-mode editing");
    keys(&mut c, "p\u{1b}");
    assert_eq!(text_of(&c, id), "(é) and (文)\r\n", "{:?}", c.ws.status());
    keys(&mut c, "u");
    assert_eq!(text_of(&c, id), "é and 文\r\n");
}

#[test]
fn tool_picker_protects_user_config_and_rejects_stale_or_unapproved_plugins() {
    let dir = test_dir("tool-choice");
    let path = dir.join("config.mr");
    let opts = ControllerOptions {
        config_path: Some(path.clone()),
        plugin_dir: Some(dir.join("plugins")),
        ..ControllerOptions::isolated(&dir)
    };
    let mut c = Controller::new(opts);
    c.offline = true;
    c.app_command("plugin-source buffers");
    c.install_copy(c.plugin_draft().unwrap(), "local_copy")
        .unwrap();
    assert!(
        !c.tool_choices(crate::replacements::Surface::StartPage)
            .iter()
            .any(|choice| choice.label == "local_copy")
    );
    arm_prompt(&mut c);
    c.decide_capabilities("local_copy", true);
    c.open_inspector(Some(InspectorTab::Config));
    for tool in crate::replacements::Surface::ALL {
        press_inspector_button(&mut c, tool.label());
        assert_eq!(picker(&c).title, tool.label());
        keys(&mut c, "local_copy\u{1b}");
        assert!(!path.exists());
    }
    press_inspector_button(&mut c, "Buffer switcher");
    keys(&mut c, "local_copy");
    assert_eq!(picker(&c).rows[0].detail, "Also load at startup");
    std::fs::write(&path, "// config edited outside Zeile").unwrap();
    keys(&mut c, "\n");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "// config edited outside Zeile"
    );
    assert!(c.config.config().replacements.is_empty());
    std::fs::remove_file(&path).unwrap();

    press_inspector_button(&mut c, "Buffer switcher");
    keys(&mut c, "local_copy");
    c.plugins.unload("local_copy");
    keys(&mut c, "\n");
    assert!(!path.exists());

    press_inspector_button(&mut c, "Buffer switcher");
    keys(&mut c, "editing");
    let mut next = c.config.config().clone();
    next.font_size = 18;
    assert!(c.commit_config(&next));
    keys(&mut c, "\n");
    assert_eq!(c.config.config(), &next);
    let id = c.open_path(&path).unwrap();
    keys(&mut c, "i//draft\u{1b}");
    assert!(c.text_doc(id).unwrap().is_modified());
    let saved = std::fs::read_to_string(&path).unwrap();
    c.open_inspector(Some(InspectorTab::Config));
    press_inspector_button(&mut c, "Buffer switcher");
    keys(&mut c, "editing\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    assert_eq!(c.config.config(), &next);
}

#[test]
fn default_screen_shortcuts_load_the_builtin_views() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("appearance-keys")));
    for (binding, name, mode) in [
        (" hs", "zeile_start", "zeile.start"),
        (" tt", "zeile_themes", "zeile.theme_picker"),
        (" tk", "zeile_keymaps", "zeile.keymap_picker"),
    ] {
        keys(&mut c, binding);
        let view = c.plugins.plugin(name).unwrap().view.as_ref().unwrap();
        assert_eq!(view.mode_name, mode);
        press(&mut c, LogicalKey::Escape);
    }
}

#[test]
fn workshop_path_filters_keep_queries_private_and_scope_real_file_matches() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("scope-design")));
    c.offline = true;
    for target in ["file_picker", "global_search"] {
        c.inspect_element(target, "");
        press_inspector_button(&mut c, "Only Rust and Morrow");
        press_inspector_button(&mut c, "Skip test folders");
        c.workshop_action("try", "");
        assert!(
            matches!(c.overlay(),Some(UiOverlay::Picker(p)) if p.rows.len()==2 && p.rows.iter().all(|r| r.label.ends_with(".mr")||r.label=="src/main.rs"))
        );
        press(&mut c, LogicalKey::Escape);
    }
    let source = include_str!("../../../plugins/zeile_files.mr")
        .replace("SOURCE_ONLY = false", "SOURCE_ONLY = true");
    c.plugins.load_from_source("source_files", &source).unwrap();
    c.plugins.approve_plugin("source_files").unwrap();
    let view = c.render_view("source_files").unwrap();
    assert!(c.present_search_design(
        crate::replacements::Surface::FilePicker,
        &view,
        Some("source_files")
    ));
    c.set_palette_files(&["notes.txt", "src/a.rs", "tool.mr"]);
    assert!(
        matches!(c.overlay(),Some(UiOverlay::Picker(p)) if !p.rows.iter().any(|r|r.label=="notes.txt") && p.rows.iter().any(|r|r.label=="src/a.rs"))
    );
}

#[test]
fn workshop_native_pages_open_useful_drafts() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("native-design")));
    c.offline = true;
    for (target, needle) in [
        ("git", "editor.git_status_json"),
        ("agent", "editor.agent_threads_json"),
        ("settings", "editor.appearance"),
    ] {
        c.inspect_element(target, "");
        let draft = c.plugin_draft().unwrap();
        let report = c.authoring.report(draft).unwrap();
        assert!(report.ok, "{target}: {report:?}");
        assert!(text_of(&c, draft.0).contains(needle));
    }
    c.workshop_action("try", "");
    assert!(c.start_page().unwrap().sandbox);
}

#[test]
fn appearance_workshop_installs_a_filtered_picker_and_keeps_drafts_isolated() {
    let dir = test_dir("appearance-workshop");
    let config = dir.join("config.mr");
    let mut c = Controller::new(ControllerOptions {
        config_path: Some(config.clone()),
        plugin_dir: Some(dir.join("plugins")),
        ..ControllerOptions::isolated(&dir)
    });
    c.offline = true;
    for (target, title) in [
        ("start", "zeile_start.mr"),
        ("keymap_picker", "zeile_keymaps.mr"),
        ("theme_picker", "zeile_themes.mr"),
    ] {
        c.command(UiCommand::InspectElement {
            target: target.into(),
            node: "".into(),
        });
        assert_eq!(active_title(&c), title);
        let id = c.ws.active_buffer_id();
        let label = match target {
            "start" => "Open File first",
            "keymap_picker" => "Hide current keymap",
            _ => "Dark themes only",
        };
        let saved = text_of(&c, id);
        let action = c.sidebar()[0]
            .document
            .nodes
            .iter()
            .find(|n| n.text == label)
            .unwrap()
            .action
            .clone()
            .unwrap();
        press_inspector_button(&mut c, label);
        let edited = text_of(&c, id);
        assert_eq!(edited, saved.replacen(" = false", " = true", 1));
        // A delayed click for the preceding revision cannot undo a new edit.
        c.inspector_action(&action);
        assert_eq!(text_of(&c, id), edited);
        if target == "start" {
            keys(&mut c, "u");
            assert_eq!(text_of(&c, id), saved);
            c.request_plugin_check(false);
            press_inspector_button(&mut c, label);
        }
        let before = (c.theme_id.clone(), c.ws.keymap().preset());
        c.workshop_action("try", "");
        match target {
            "start" => {
                let page = c.start_page().unwrap();
                assert!(page.sandbox && page.design.is_some() && page.recent.is_empty());
                let design = page.design.as_ref().unwrap();
                assert_eq!(
                    design.nodes[design.nodes[design.roots[0]].children[0]].id,
                    "open"
                );
                press(&mut c, LogicalKey::Escape);
                assert!(c.start_page().is_none());
            }
            "keymap_picker" => {
                assert!(
                    matches!(c.overlay(),Some(UiOverlay::KeymapPicker(p)) if p.sandbox && p.rows.len()==5)
                );
                c.overlay_pick(1);
            }
            _ => {
                let Some(UiOverlay::ThemePicker(p)) = c.overlay() else {
                    panic!("missing draft picker")
                };
                assert!(!p.rows.is_empty() && p.rows.iter().all(|r| !r.is_light));
                press(&mut c, LogicalKey::Down);
                assert_eq!(before.0, c.theme_id);
                c.overlay_pick(1);
            }
        }
        assert_eq!(c.ws.active_buffer_id(), id);
        assert_eq!(before, (c.theme_id.clone(), c.ws.keymap().preset()));
        assert!(!config.exists());
    }
    c.install_copy(c.plugin_draft().unwrap(), "night_only")
        .unwrap();
    arm_prompt(&mut c);
    c.decide_capabilities("night_only", true);
    press_inspector_button(&mut c, "Customize tools");
    press_inspector_button(&mut c, "Theme picker");
    keys(&mut c, "night_only\n");
    assert_eq!(c.config.config().replacements["theme_picker"], "night_only");
    let snap = c.plugin_snapshot("night_only");
    assert!(!snap.themes.is_empty() && snap.buffer_path.is_empty());
    c.open_theme_picker();
    let Some(UiOverlay::ThemePicker(p)) = c.overlay() else {
        panic!("missing picker")
    };
    assert!(!p.rows.is_empty() && p.rows.iter().all(|r| !r.is_light));
    let before = c.theme_id.clone();
    keys(&mut c, "mocha");
    assert_eq!(c.theme_id, "catppuccin-mocha");
    press(&mut c, LogicalKey::Escape);
    assert_eq!(c.theme_id, before);
    c.open_theme_picker();
    keys(&mut c, "mocha\n");
    assert_eq!(c.theme_id, "catppuccin-mocha");
    c.open_theme_picker();
    press(&mut c, LogicalKey::Down);
    c.plugins.unload("night_only");
    c.overlay_pick(0);
    assert_eq!(c.theme_id, "catppuccin-mocha", "stale picker must revert");
    c.open_theme_picker();
    assert!(
        matches!(c.overlay(), Some(UiOverlay::ThemePicker(p)) if p.rows.iter().any(|r| r.is_light))
    );
}

#[test]
fn copied_file_tree_expands_and_refreshes_only_after_approval() {
    let (dir, file) = workspace();
    let opts = ControllerOptions {
        config_path: Some(dir.join("config.mr")),
        plugin_dir: Some(dir.join("plugins")),
        ..ControllerOptions::isolated(&dir)
    };
    let mut c = Controller::new(opts);
    c.offline = true;
    c.open_path(&file).unwrap();
    c.app_command("plugin-source files");
    let key = c.plugin_draft().unwrap();
    let preview = c.authoring.preview(key).unwrap().session.view().unwrap();
    assert!(!preview.panel.nodes.iter().any(|n| n.text == "src"));
    c.install_copy(key, "mine").unwrap();
    assert!(c.plugin_snapshot("mine").directory_reader.is_none());
    arm_prompt(&mut c);
    c.decide_capabilities("mine", true);
    press_inspector_button(&mut c, "Customize tools");
    press_inspector_button(&mut c, "File tree");
    keys(&mut c, "mine\n");
    assert!(c.config.config().plugins.iter().any(|name| name == "mine"));
    assert_eq!(c.config.config().replacements["file_tree"], "mine");
    c.open_path(&file).unwrap();
    keys(&mut c, " e");
    assert_eq!(c.sidebar_plugin.as_deref(), Some("mine"));
    let root = panel_text(&c, "mine");
    assert!(root.contains("src") && !root.contains("main.rs"), "{root}");
    c.plugin_action("mine", Action::new("files:toggle:src"));
    assert!(panel_text(&c, "mine").contains("main.rs"));
    std::fs::write(dir.join("src/fresh.rs"), "").unwrap();
    c.plugin_action("mine", Action::new("files:refresh"));
    assert!(panel_text(&c, "mine").contains("fresh.rs"));
    std::fs::remove_file(dir.join("src/fresh.rs")).unwrap();
    c.files_changed();
    assert!(!panel_text(&c, "mine").contains("fresh.rs"));
    assert!(c.plugin_snapshot("buffers").directory_reader.is_none());
}

#[test]
fn custom_directory_queries_use_the_requested_path_and_pin_results() {
    use zeile_plugin_host::bridge::HostDataProvider;
    let (dir, file) = workspace();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_path(&file).unwrap();
    let src = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.list_dir] {
    let files = editor.directory("src").unwrap_or([])
    let bad = editor.directory("../").unwrap_or([])
    editor.PluginView(title: files[0].name + "/" + bad.len().to_string())
}
"#;
    let path = dir.join("reader.mr");
    std::fs::write(&path, src).unwrap();
    c.plugins.load_from_file("reader", &path).unwrap();
    c.plugins.approve_plugin("reader").unwrap();
    assert_eq!(c.render_view("reader").unwrap().title, "main.rs/0");
    let snapshot = c.plugin_snapshot("reader");
    let before = snapshot.list_dir("src");
    assert!(before.contains("main.rs"));
    std::fs::write(dir.join("src/other.rs"), "").unwrap();
    c.files_changed();
    assert_eq!(snapshot.list_dir("src"), before);
    assert!(
        c.plugin_snapshot("reader")
            .list_dir("src")
            .contains("other.rs")
    );
}

#[test]
fn morrow_unicode_casing_keeps_selections_and_undo_across_byte_length_changes() {
    use zeile_core::{SelectionRange, SelectionSet};
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("unicode-casing")));
    c.set_keymap_preset(KeymapPreset::Helix);
    let id = c.open_scratch("plain.txt", "İ 文 K\r\n", zeile_core::LanguageId::Plain);
    let ranges = |a, b, d, e| {
        SelectionSet::from_ranges(
            vec![
                SelectionRange::new(ByteOffset(a), ByteOffset(b)),
                SelectionRange::new(ByteOffset(d), ByteOffset(e)),
            ],
            1,
        )
        .unwrap()
    };
    c.ws.set_selections(ranges(0, 2, 10, 7));
    for command in ["l\u{1b}", "t\u{1b}"] {
        c.app_command("plugin-mode editing");
        keys(&mut c, command);
        assert_eq!(text_of(&c, id), "i\u{307} 文 k\r\n", "{:?}", c.ws.status());
        assert_eq!(c.ws.active_pane().selections, ranges(0, 3, 9, 8));
        keys(&mut c, "u");
        assert_eq!(text_of(&c, id), "İ 文 K\r\n");
        assert_eq!(c.ws.active_pane().selections, ranges(0, 2, 10, 7));
    }
}

#[test]
fn morrow_unicode_commands_fit_the_plugin_budget_at_the_selection_limit() {
    use zeile_core::{SelectionRange, SelectionSet};
    const LIMIT: usize = 32 * 1024;
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("unicode-budget")));
    c.set_keymap_preset(KeymapPreset::Helix);
    let select = |len| {
        let range = SelectionRange::new(ByteOffset(0), ByteOffset(len));
        SelectionSet::from_ranges(vec![range], 0).unwrap()
    };
    let mut check = |name: &str, key: &str, source: String, expected: String| {
        let id = c.open_scratch(name, &source, zeile_core::LanguageId::Plain);
        c.ws.set_selections(select(source.len()));
        c.app_command("plugin-mode editing");
        keys(&mut c, key);
        keys(&mut c, "\u{1b}");
        assert!(text_of(&c, id) == expected, "{name}: {:?}", c.ws.status());
        assert_eq!(
            c.ws.active_pane().selections,
            select(expected.len()),
            "{name}"
        );
        keys(&mut c, "u");
        assert!(text_of(&c, id) == source, "undo failed for {name}");
        assert_eq!(
            c.ws.active_pane().selections,
            select(source.len()),
            "{name}"
        );
    };
    let n = LIMIT / "Ééßa".len();
    check("mixed", "t", "Ééßa".repeat(n), "éÉSSA".repeat(n));
    let n = LIMIT / "İ".len();
    check("expansion", "t", "İ".repeat(n), "i\u{307}".repeat(n));
    check(
        "sigma",
        "l",
        "Σ".repeat(n),
        format!("{}ς", "σ".repeat(n - 1)),
    );

    // 10,922 different, uncased scalars exhausted the old per-character cache.
    // Include two letters so a no-op cannot pass as a successful conversion.
    let han: String = ('一'..='鿿').take(LIMIT / 3).collect();
    check("distinct", "t", format!("a{han}B"), format!("A{han}b"));
}

#[test]
fn morrow_text_prompts_are_owned_by_the_approved_module_and_previewed_locally() {
    const SOURCE: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["ask": "Name bookmark"],
        prompts: ["ask": editor.TextPrompt(title: "Add bookmark", label: "Name", submit: "save")])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "initial") }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => editor.StateEnvelope(json: a.name + "/" + a.int_arg.to_string() + "/" + a.text_arg),
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: state.json, keys: ["n": editor.Action(name: "ask", int_arg: 3)])
}
"#;
    let dir = test_dir("user-prompts");
    let path = dir.join("bookmark.mr");
    std::fs::write(&path, SOURCE).unwrap();
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.open_scratch("draft.mr", SOURCE, zeile_core::LanguageId::Morrow);
    c.request_plugin_check(false);
    let key = c.plugin_draft().unwrap();
    wait_for(&mut c, "preview", |c| c.authoring.preview(key).is_some());
    press_inspector_button(&mut c, "Name bookmark");
    assert!(c.overlay().is_none());
    let ask = c.sidebar()[0]
        .document
        .nodes
        .iter()
        .find(|n| n.detail == "Name" && n.kind == zeile_protocol::NodeKind::TextInput)
        .unwrap();
    c.inspector_action(&ask.action.clone().unwrap().with_text("draft"));
    assert!(panel_text(&c, "inspector").contains("save/0/draft"));
    assert!(c.plugins.plugin("bookmark").is_none());

    c.plugins.load_from_file("bookmark", &path).unwrap();
    c.run_plugin_command("bookmark", "ask");
    assert!(c.overlay().is_none());
    c.plugins.approve_plugin("bookmark").unwrap();
    c.run_plugin_command("bookmark", "ask");
    assert!(
        matches!(c.overlay(),Some(UiOverlay::Prompt(p)) if p.title == "bookmark · Add bookmark" && p.label == "Name")
    );
    keys(&mut c, "\n");
    assert!(c.overlay().is_some());
    keys(&mut c, "cancel\u{1b}");
    assert_eq!(c.plugins.plugin("bookmark").unwrap().state.json, "initial");
    c.plugin_action("bookmark", Action::new("ask").with_int(7));
    keys(&mut c, " here \n");
    assert_eq!(
        c.plugins.plugin("bookmark").unwrap().state.json,
        "save/7/here"
    );
    c.run_plugin_command("bookmark", "ask");
    keys(&mut c, "old");
    std::fs::write(&path, SOURCE.replace("Add bookmark", "Renamed")).unwrap();
    c.plugins.reload_plugin("bookmark").unwrap();
    keys(&mut c, "\n");
    assert!(c.overlay().is_none());
    assert!(
        !c.plugins
            .plugin("bookmark")
            .unwrap()
            .state
            .json
            .contains("old")
    );
}

#[test]
fn copies_keep_their_declared_prompts_without_privileged_names() {
    let dir = test_dir("copied-prompts");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    for (name, action, label) in [
        ("git_status", "git:commit", "Message"),
        ("terminal_panel", "term:run", "Command"),
        ("agent_studio", "agent:new_task", "Task"),
        ("plugin_manager", "pm:install_prompt", "owner/repo"),
    ] {
        let copy = format!("my_{name}");
        let path = dir.join(format!("{copy}.mr"));
        std::fs::write(&path, zeile_protocol::builtin_plugin_source(name).unwrap()).unwrap();
        c.plugins.load_from_file(&copy, &path).unwrap();
        c.plugins.approve_plugin(&copy).unwrap();
        c.plugin_action(&copy, Action::new(action).with_int(1));
        assert!(
            matches!(c.overlay(),Some(UiOverlay::Prompt(p)) if p.title.starts_with(&copy) && p.label == label),
            "{copy}"
        );
        keys(&mut c, "\u{1b}");
        assert!(c.overlay().is_none());
    }
}

#[test]
fn workshop_edits_the_picker_without_exposing_or_changing_a_real_workspace() {
    let dir = test_dir("workshop");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.offline = true;
    c.open_scratch("private.txt", "secret", zeile_core::LanguageId::Plain);
    c.open_start_page();
    c.command(UiCommand::MakeZeileYours);
    let id = c.ws.active_buffer_id();
    assert_eq!(active_title(&c), "my_buffers.mr");
    let original = text_of(&c, id);
    assert!(
        original
            .lines()
            .nth(c.cursor_line(id))
            .unwrap()
            .contains("ONLY_UNSAVED = false")
    );
    assert!(!panel_text(&c, "inspector").contains("private.txt"));
    press_inspector_button(&mut c, "Try picker");
    assert_eq!(picker(&c).rows.len(), 4);
    assert!(picker(&c).preview.is_none());
    keys(&mut c, "\x1b");
    press_inspector_button(&mut c, "Only unsaved files");
    assert!(text_of(&c, id).contains("ONLY_UNSAVED = true"));
    press_inspector_button(&mut c, "Try picker");
    assert_eq!(
        picker(&c)
            .rows
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["notes.md", "week.pulse"]
    );
    keys(&mut c, "week\n");
    assert_eq!(c.ws.active_buffer_id(), id);
    assert!(
        c.authoring
            .preview(c.plugin_draft().unwrap())
            .unwrap()
            .last
            .as_ref()
            .is_some_and(|(_, s)| !s.effects.is_empty())
    );
    press_inspector_button(&mut c, "Evaluate, inspect");
    press_inspector_button(&mut c, "Restore draft");
    assert_eq!(text_of(&c, id), original);
    keys(&mut c, "u");
    assert!(text_of(&c, id).contains("ONLY_UNSAVED = true"));
    assert!(!dir.join("my_buffers.mr").exists());
}

#[test]
fn workshop_evaluates_the_current_revision_and_rejects_host_calls() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("workshop-eval")));
    c.apply_scene("workshop");
    press_inspector_button(&mut c, "Evaluate, inspect");
    c.workshop_action("eval", "6 * 7");
    wait_for(&mut c, "pure expression", |c| {
        !c.authoring.workshop.running()
    });
    assert!(panel_text(&c, "inspector").contains("42 : Int"));
    c.workshop_action("eval", "editor.buffer_path()");
    wait_for(&mut c, "blocked host call", |c| {
        !c.authoring.workshop.running()
    });
    assert!(c.authoring.workshop.result.as_ref().unwrap().1.is_err());
    c.workshop_action("api", "cursor_byte");
    assert!(panel_text(&c, "inspector").contains("editor.cursor_byte"));
    c.open_scratch(
        "completion.mr",
        "editor.cursor_by ",
        zeile_core::LanguageId::Morrow,
    );
    c.goto(0, 16);
    c.command(UiCommand::RunCommand(CommandId::TriggerCompletion));
    assert!(
        matches!(c.overlay(),Some(UiOverlay::Completion(c)) if c.rows[0].label=="editor.cursor_byte")
    );
    keys(&mut c, "\n");
    assert!(text_of(&c, c.ws.active_buffer_id()).starts_with("editor.cursor_byte"));
}

#[test]
fn workshop_inspection_finds_generated_ids_and_keeps_native_settings_explicit() {
    let dir = test_dir("workshop-inspection");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    c.offline = true;
    c.command(UiCommand::InspectElement {
        target: "buffer_picker".into(),
        node: "buffer.32".into(),
    });
    let id = c.ws.active_buffer_id();
    assert!(
        text_of(&c, id)
            .lines()
            .nth(c.cursor_line(id))
            .unwrap()
            .contains("buffer.")
    );
    c.command(UiCommand::InspectElement {
        target: "split".into(),
        node: "".into(),
    });
    assert!(panel_text(&c, "inspector").contains("split is native"));
    assert!(!dir.join("config.mr").exists());
    c.command(UiCommand::InspectElement {
        target: "start".into(),
        node: "".into(),
    });
    assert_eq!(active_title(&c), "zeile_start.mr");
    assert!(c.authoring.report(c.plugin_draft().unwrap()).unwrap().ok);
    // The status line and the toolbar open working in-place templates.
    for (target, title) in [
        ("status", "my_status_line.mr"),
        ("toolbar", "my_toolbar.mr"),
        ("tabs", "my_tabs.mr"),
        ("breadcrumb", "my_breadcrumb.mr"),
    ] {
        c.command(UiCommand::InspectElement {
            target: target.into(),
            node: "".into(),
        });
        assert_eq!(active_title(&c), title);
        assert!(c.authoring.report(c.plugin_draft().unwrap()).unwrap().ok);
        c.workshop_action("place", "");
        let slot = if target == "tabs" { "tab" } else { target };
        let chips = c.preview_chips(slot);
        let split = chips
            .iter()
            .find(|i| i.node.id == "sandbox:split")
            .expect("preview split");
        let before = c.ws.panes().count();
        let action = split.node.action.clone().unwrap();
        assert_eq!(action.name, "inspector:preview:split");
        c.command(UiCommand::PluginAction {
            plugin: split.plugin.clone(),
            action,
        });
        assert_eq!(c.ws.panes().count(), before);
        let draft = c.plugin_draft().unwrap();
        c.command(UiCommand::InspectPlugin {
            plugin: split.plugin.clone(),
            node: split.node.id.clone(),
        });
        assert_eq!(c.plugin_draft(), Some(draft));
        assert!(c.preview_chips(slot).is_empty());
        c.workshop_action("place", "");
        c.workshop_action("back", "");
        assert!(c.preview_chips(slot).is_empty());
    }
}

#[test]
fn workshop_approved_filter_can_show_zero_rows_and_reset_to_the_default() {
    let dir = test_dir("switch-demo");
    let opts = ControllerOptions {
        plugin_dir: Some(dir.join("plugins")),
        config_path: Some(dir.join("config.mr")),
        lockfile_path: Some(dir.join("lock.json")),
        ..ControllerOptions::isolated(&dir)
    };
    let mut c = Controller::new(opts.clone());
    c.offline = true;
    c.command(UiCommand::MakeZeileYours);
    press_inspector_button(&mut c, "Only unsaved");
    press_inspector_button(&mut c, "Install a copy");
    keys(&mut c, "\n");
    arm_prompt(&mut c);
    c.decide_capabilities("my_buffers", true);
    c.refresh_inspector();
    press_inspector_button(&mut c, "Choose Buffer switcher");
    keys(&mut c, "my_buffers\n");
    assert_eq!(
        c.config.config().replacements["buffer_picker"],
        "my_buffers"
    );
    drop(c);
    let mut c = Controller::new(opts);
    c.open_scratch("clean.rs", "fn main() {}", zeile_core::LanguageId::Rust);
    c.open_buffer_picker();
    assert!(picker(&c).rows.is_empty());
    c.close_overlay();
    c.choose_tool(crate::replacements::Surface::BufferPicker);
    keys(&mut c, "default\n");
    c.open_buffer_picker();
    assert!(picker(&c).rows.iter().any(|r| r.label == "clean.rs"));
}

#[test]
fn workshop_canvas_stays_sandboxed_and_rewinds_state() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("canvas-sandbox")));
    c.offline = true;
    let src = r#"import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(s: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    editor.StateEnvelope(version: s.version + 1)
}
pub pure fn view(s: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Canvas", panel: editor.list_panel("canvas", [
        editor.UiNode(id: "counter", kind: editor.NodeKind::Button, text: "Click " + s.version.to_string(),
            action: Some(editor.Action(name: "inspector:workshop:tour"))),
    ]))
}"#;
    let id = c.open_scratch("test.mr", src, zeile_core::LanguageId::Morrow);
    c.request_plugin_check(false);
    c.workshop_checkpoint();
    press_inspector_button(&mut c, "Try canvas");
    press_inspector_button(&mut c, "Click 1");
    assert_eq!(c.ws.active_buffer_id(), id);
    assert!(panel_text(&c, "inspector").contains("Click 2"));
    press(&mut c, LogicalKey::Escape);
    assert!(panel_text(&c, "inspector").contains("Try canvas"));
    c.workshop_action("restore", "");
    assert!(panel_text(&c, "inspector").contains("Click 1"));
    c.command(UiCommand::InspectElement {
        target: "plugin:inspector".into(),
        node: "pv:counter".into(),
    });
    assert!(
        src.lines()
            .nth(c.cursor_line(id))
            .unwrap()
            .contains("counter")
    );
}

#[test]
fn workshop_example_documents_write_through_to_source() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("demo-files")));
    for (scene, title, find) in [
        ("csv", "csv_dashboard", "8 rows"),
        ("worklog", "worklog", "Timeline"),
        ("form", "config_form", "ligatures"),
    ] {
        c.apply_scene(scene);
        let text = panel_text(&c, title);
        assert!(text.contains(find), "{scene}: {text}");
    }
    let id = c.ws.active_buffer_id();
    let before = text_of(&c, id);
    let action = sidebar_doc(&c, "config_form")
        .nodes
        .iter()
        .find(|n| n.text == "ligatures")
        .unwrap()
        .action
        .clone()
        .unwrap();
    c.plugin_action("config_form", action);
    assert_eq!(
        text_of(&c, id),
        before.replace("ligatures = true", "ligatures = false")
    );
    c.command(UiCommand::RunCommand(CommandId::Undo));
    assert_eq!(text_of(&c, id), before);
}

#[test]
fn worklog_canvas_edits_each_kind_of_entry_in_one_undo_step() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("worklog-edit")));
    c.apply_scene("worklog");
    let id = c.ws.active_buffer_id();
    let before = text_of(&c, id);
    let action = |c: &Controller, name: &str| {
        sidebar_doc(c, "worklog")
            .nodes
            .iter()
            .filter_map(|node| node.action.as_ref())
            .find(|a| a.name == name && (name != "tab" || a.text_arg == "log"))
            .unwrap_or_else(|| panic!("missing {name}: {}", panel_text(c, "worklog")))
            .clone()
    };
    for timeline in [true, false] {
        if !timeline {
            let switch = action(&c, "tab");
            c.plugin_action("worklog", switch);
        }
        let edit = action(&c, "edit");
        let line = before.lines().nth(edit.int_arg as usize).unwrap();
        assert_eq!(line.starts_with("phase "), timeline);
        c.plugin_action("worklog", edit);
        let mut save = action(&c, "save");
        save.text_arg = format!("{line} revised");
        let expected = before.replacen(line, &save.text_arg, 1);
        c.plugin_action("worklog", save);
        assert_eq!(text_of(&c, id), expected);
        c.command(UiCommand::RunCommand(CommandId::Undo));
        assert_eq!(text_of(&c, id), before);
    }
}

#[test]
fn syntax_scene_selects_real_rust_nodes_through_a_morrow_command() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("syntax-scene")));
    c.apply_scene("syntax");
    let selection = c.ws.selections().primary();
    let text = c.ws.active_document().unwrap().text();
    let selected = text.slice_str(selection.start(), selection.end());
    assert!(selected.contains("key"), "{selected:?} {:?}", c.ws.status());
    c.run_plugin_command("syntax_select", "node.function");
    let selection = c.ws.selections().primary();
    let text = c.ws.active_document().unwrap().text();
    let expanded = text.slice_str(selection.start(), selection.end());
    assert!(
        expanded.contains("fn ") && expanded.contains("key.trim()"),
        "{expanded:?} {:?}",
        c.ws.status()
    );
}

#[test]
fn dragging_a_table_bar_previews_then_commits_one_undoable_markdown_edit() {
    let mut c = Controller::new(ControllerOptions::isolated(test_dir("chart-drag")));
    c.apply_scene("charts");
    let id = c.ws.active_buffer_id();
    let before = text_of(&c, id);
    let bar = c
        .block_panel(id, "table_charts", "table-4")
        .expect("chart")
        .nodes
        .iter()
        .find_map(|n| n.action.as_ref().filter(|a| a.name == "bar.drag"))
        .expect("draggable bar")
        .clone();
    let gesture = |c: &mut Controller, phase: &str| {
        let mut action = bar.clone();
        action.text_arg = format!("{phase},135,13,116,13");
        c.plugin_action("table_charts", action);
    };
    for phase in ["start", "move", "cancel", "start", "move"] {
        gesture(&mut c, phase);
        assert_eq!(text_of(&c, id), before);
    }
    gesture(&mut c, "end");
    // 19 units is one eighth of the 1,610 maximum, rounded to the nearest 10.
    assert_eq!(text_of(&c, id), before.replacen("1,200", "1,400", 1));
    c.command(UiCommand::RunCommand(CommandId::Undo));
    assert_eq!(text_of(&c, id), before);
}
