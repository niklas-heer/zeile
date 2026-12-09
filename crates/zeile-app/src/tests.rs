//! Controller flows against real services in a temporary workspace.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use zeile_core::{BufferKind, CommandId, KeyInput, LogicalKey, Mode, Revision};
use zeile_core::{KeymapPreset, Severity};
use zeile_protocol::Action;
use zeile_protocol::{NodeKind, UiDocument};
use zeile_services::ServiceReply;
use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};

use crate::inspector::InspectorTab;

use crate::controller::{Controller, ControllerOptions};
use crate::scenes::SAMPLE_RUST;
use crate::session::Session;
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
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Open file"));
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
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Open file"));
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
    assert_eq!(c.ws.layout().panes().len(), 2);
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
    assert!(matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Open file"));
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
        matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Open file"),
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
