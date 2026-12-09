//! Controller flows against real services in a temporary workspace.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use zeile_core::{BufferKind, CommandId, KeyInput, LogicalKey, Mode, Revision};
use zeile_protocol::Action;
use zeile_services::ServiceReply;
use zeile_ui_rune::{EditorHost, ThemePalette, UiCommand, UiOverlay};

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
    assert_eq!(c.theme(), ThemePalette::dark());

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
    assert_eq!(c.theme(), ThemePalette::light(), "{:?}", c.ws.status());

    keys(&mut c, " x");
    assert!(
        matches!(c.overlay(), Some(UiOverlay::Picker(p)) if p.title == "Command palette"),
        "the new binding opens the palette"
    );
    // Typing filters; Enter runs the picked command.
    keys(&mut c, "split_v");
    let first = match c.overlay() {
        Some(UiOverlay::Picker(p)) => p.rows.first().map(|r| r.label.clone()),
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
    assert_eq!(c.theme(), ThemePalette::light());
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
