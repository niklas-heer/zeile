//! Controller flows against real services in a temporary workspace.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use zeile_core::{BufferKind, ByteOffset, CommandId, KeyInput, LogicalKey, Mode, Revision};
use zeile_core::{KeymapPreset, Severity, SplitAxis, SplitNode};
use zeile_protocol::{Action, PanelLayout, UiToast};
use zeile_protocol::{NodeKind, UiDocument};
use zeile_services::ServiceReply;
use zeile_ui_rune::{EditorHost, PickerKind, PickerOverlay, UiCommand, UiOverlay, ViewPrefs};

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
    let dir = test_dir("flow");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let file = dir.join("src/main.rs");
    std::fs::write(&file, SAMPLE_RUST).unwrap();
    (dir, file)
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
    assert!(matches!(c.overlay(), Some(UiOverlay::KeymapPicker(p)) if p.rows.len() == 4));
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
        system: false,
    }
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

    // A plugin that compiles against the ABI, tests included.
    let v = cli_json(&env, &["init", "plugin", "word_tally", "--json"]);
    assert_eq!(v["files"].as_array().unwrap().len(), 3);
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
    assert_eq!(c.view_prefs(), ViewPrefs::from(c.config.config()));
    assert_eq!(c.view_prefs(), ViewPrefs::default());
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
    c.command(UiCommand::ToastAction(toast.action_cmd));
    assert_eq!(c.tabs(pane).len(), 1);
    assert!(c.toasts().is_empty());

    // A pane showing a plugin buffer has that one tab.
    c.open_plugin_buffer("outline");
    let plugin_tabs = c.tabs(c.ws.active_pane_id());
    assert_eq!(plugin_tabs.len(), 1);
    assert!(plugin_tabs[0].active && plugin_tabs[0].path.is_empty());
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
    c.command(UiCommand::ToastAction("open_start_page".to_owned()));
    assert!(c.start_page().is_some());
    assert!(c.toasts().is_empty());
    c.command(UiCommand::ToastAction("no_such_command".to_owned()));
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
fn the_start_page_lists_recent_projects_and_opens_one() {
    let dir = test_dir("shell-recent");
    let other = test_dir("shell-recent-other");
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
fn the_shell_scenes_show_what_they_promise() {
    let dir = test_dir("shell-scenes");
    let mut c = Controller::new(ControllerOptions::isolated(&dir));
    assert_eq!(
        crate::scenes::SCENES.len(),
        16,
        "Rune has sixteen scene slots"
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

    c.apply_scene("light");
    assert_eq!(c.theme_id, "zeile-light");
    assert!(!c.theme().dark);

    c.apply_scene("wrapped");
    assert_eq!(c.theme_id, "zeile-dark", "the next scene starts over");
    let wrapped = c.sidebar().iter().find(|p| p.plugin == "wrapped").unwrap();
    assert_eq!(wrapped.document.panel_layout(), PanelLayout::Canvas);

    c.apply_scene("markdown");
    let outline = panel_text(&c, "outline");
    for heading in ["How it fits together", "Find anything", "Themes"] {
        assert!(outline.contains(heading), "{outline}");
    }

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
