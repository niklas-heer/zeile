//! Sample content: the welcome workspace, headless `--scene` setups, and `:stress`.
//!
//! Scenes compute syntax highlights, symbols, and git data synchronously and switch the
//! controller offline, so a snapshot shows the same frame every run.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use zeile_core::{
    BufferId, ByteOffset, CommandId, KeyInput, LanguageId, LineIdx, LogicalKey, ProjectionKind,
    SelectionRange, SelectionSet, Workspace,
};
use zeile_protocol::live::LivePlace;
use zeile_protocol::{Action, GitDiff, GitFileStatus, GitStatusEntry};
use zeile_services::{
    ActivityEvent, AgentActivitySnapshot, AgentApproval, AgentEdit, AgentFileChange, AgentTask,
    AgentThread, AgentToolCall, AgentTurn, AnsiSpan, ChecksRollup, ForgeKind, ForgeReply,
    ForgeStatus, LspDiagnosticItem, ProviderLane, ProviderStatus, RequestId, ReviewCheck,
    ReviewComment, ReviewDetail, ReviewSummary, StatsStore, SyntaxEngine, TerminalLine,
    TerminalSnapshot, ThreadStatus, compute_gutter_diff,
};
use zeile_ui_rune::{
    GitBranchView, GitDiffHunkView, GitLogView, GitSectionKind, GitStashView, GitStatusItem,
    GitWorkbenchTab, GitWorkbenchView, RecentProject, SettingsCategoryTab, StartPage,
    TerminalDrawer,
};

use crate::controller::Controller;
use crate::convert;
use crate::shell::{WRAPPED_PERIOD_ENV, WRAPPED_STATS_ENV, WRAPPED_THEME_ENV};

/// Scene names accepted by `--scene`. Each takes one of the UI adapter's scene slots.
pub const SCENES: &[&str] = &[
    "code",
    "markdown",
    "git",
    "palette",
    "stress",
    "themes",
    "inspector",
    "org",
    "graph",
    "zen",
    "agent",
    "terminal",
    "wrapped",
    "start",
    "whichkey",
    "light",
    "clay",
    "git_workbench",
    "settings",
    "reviews",
    "time_travel",
    "live_notes",
    "compare",
    "morrow",
    "compact",
    "board",
    "pulse",
    "layout",
    "drawing",
    "structural",
    "csv",
    "charts",
    "form",
    "packing",
    "worklog",
    "workshop",
    "syntax",
    "environments",
    "split_app",
    "providers",
    "models",
    "shortcuts",
    "live",
    "panels",
];

/// The manifest beside the sample parser: a second tab in the code scenes.
const SAMPLE_TOML: &str = r#"[package]
name = "zeile-config"
version = "0.4.0"
edition = "2024"
description = "A tiny line-oriented config parser"
license = "MIT"

[dependencies]

[lints.rust]
unsafe_code = "forbid"
"#;

/// The crate root of the sample parser: a third tab in the code scenes.
const SAMPLE_LIB: &str = r#"//! Line-oriented `key = value` configuration.

mod config;

pub use config::{Entry, Value, parse};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bools_and_ints() {
        let entries = parse("fast = true\nversion = 1\n").expect("valid config");
        assert_eq!(entries["fast"].value, Value::Bool(true));
        assert_eq!(entries["version"].value, Value::Int(1));
    }
}
"#;

pub const SAMPLE_RUST: &str = r#"//! A tiny line-oriented config parser.

use std::collections::BTreeMap;
use std::fmt;

/// One `key = value` entry with its source line.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: String,
    pub value: Value,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Text(String),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(b) => write!(f, "{b}"),
            Self::Int(n) => write!(f, "{n}"),
            Self::Text(s) => write!(f, "{s:?}"),
        }
    }
}

/// Parses `src`, skipping blank lines and `#` comments.
pub fn parse(src: &str) -> Result<BTreeMap<String, Entry>, String> {
    let mut entries = BTreeMap::new();
    for (idx, raw) in src.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let entry = parse_line(line, idx + 1)?;
        entries.insert(entry.key.clone(), entry);
    }
    Ok(entries)
}

fn parse_line(line: &str, number: usize) -> Result<Entry, String> {
    let (key, raw) = line
        .split_once('=')
        .ok_or_else(|| format!("line {number}: expected `key = value`"))?;
    let unused = raw.len();
    let value = match raw.trim() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        v => v.parse().map_or_else(|_| Value::Text(v.to_owned()), Value::Int),
    };
    Ok(Entry { key: key.trim().to_owned(), value, line: number })
}

fn main() {
    let src = "name = zeile\nversion = 1\nfast = true\n";
    for (key, entry) in parse(src).expect("valid config") {
        println!("{key} = {} (line {})", entry.value, entry.line);
    }
}
"#;

pub const SAMPLE_MARKDOWN: &str = r#"# Welcome to Zeile

Zeile is a **modal editor** with *live* Markdown: press `i` and the markers reveal under the cursor.

- [x] Helix keys: `space f` files, `space /` search, `space p` palette
- [ ] Write your first Morrow plugin

## How it fits together

```mermaid
flowchart LR
  Keys[Modal keys] --> Core[zeile-core]
  Core --> Display[Projections]
  Display --> UI[Rune UI]
  Plugins[Morrow plugins] --> Core
```

> Plugins run sandboxed and write only through capabilities you approve.

## Find anything

`space f` opens one palette for files, open buffers, and commands. A prefix narrows it:

| Prefix | Finds                         |
|--------|-------------------------------|
| `>`    | commands                      |
| `@`    | symbols in this file          |
| `#`    | text across the workspace     |
| `:`    | a line number                 |
| `?`    | every key of your keymap home |

## Make it yours

### Keymap homes

Helix, Neovim, Emacs, and Doom share one editor. `space t k` switches the home, and `space ?` lists its keys.

### Themes

`space t t` previews every theme live on your own text.

### Start page

`space h s` brings back the start page with your recent projects.
"#;

/// A Rust buffer with `lines` lines.
#[must_use]
pub fn stress_text(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 48);
    let mut i = 0;
    while i < lines {
        match i % 8 {
            0 => {
                let _ = writeln!(out, "/// Generated function number {}.", i / 8);
            }
            1 => {
                let _ = writeln!(out, "pub fn generated_{}(input: u64) -> u64 {{", i / 8);
            }
            2..=5 => {
                let _ = writeln!(
                    out,
                    "    let step_{} = input.wrapping_mul({}) ^ 0x5a5a;",
                    i % 8,
                    i
                );
            }
            6 => out.push_str("    step_2 + step_3 + step_4 + step_5\n"),
            _ => out.push_str("}\n"),
        }
        i += 1;
    }
    out
}

/// Opens the sample Rust file and the Markdown guide side by side.
pub fn welcome(c: &mut Controller) {
    c.open_scratch("sample.rs", SAMPLE_RUST, LanguageId::Rust);
    c.ws.execute_command(CommandId::SplitVertical);
    c.open_scratch("welcome.md", SAMPLE_MARKDOWN, LanguageId::Markdown);
    c.drop_empty_scratch();
}

/// Applies a named scene.
pub fn apply(c: &mut Controller, name: &str) {
    reset(c);
    match name {
        "code" => code(c),
        "compact" => {
            c.compact_chrome = true;
            code(c);
        }
        "compare" => compare(c),
        "live" => live(c),
        "layout" => layout(c),
        "panels" => panels(c),
        "pulse" => {
            c.open_scratch(
                "week.pulse",
                include_str!("../../../examples/pulse/week.pulse"),
                LanguageId::Plain,
            );
            example(
                c,
                "pulse",
                include_str!("../../../examples/pulse/src/pulse.mr"),
            );
        }
        "board" => {
            c.open_scratch("release.md", BOARD_NOTE, LanguageId::Markdown);
            c.goto(2, 0);
            example(
                c,
                "task_board",
                include_str!("../../../examples/task_board/src/task_board.mr"),
            );
            c.show_sidebar("task_board");
        }
        "split_app" => {
            example(
                c,
                "split_app",
                include_str!("../../../examples/split_app/src/split_app.mr"),
            );
            c.show_sidebar("split_app");
        }
        "drawing" => {
            example(
                c,
                "drawing",
                include_str!("../../../examples/drawing/src/drawing.mr"),
            );
            c.show_sidebar("drawing");
        }
        "structural" => {
            c.open_scratch("practice.txt", "Try + to grow the selection. Press - to shrink it.\nTry 3w to move three words. Escape leaves this mode.\n\nlet report = weekly.summary(week, [walk, music, writing]);\n", LanguageId::Plain);
            c.goto(3, 35);
            example(
                c,
                "structural_editing",
                include_str!("../../../examples/structural_editing/src/structural_editing.mr"),
            );
            c.show_sidebar("structural_editing");
            c.toggle_plugin_mode("structural_editing");
        }
        "csv" => {
            c.open_scratch(
                "sales.csv",
                include_str!("../../../examples/csv_dashboard/sales.csv"),
                LanguageId::Plain,
            );
            example(
                c,
                "csv_dashboard",
                include_str!("../../../examples/csv_dashboard/src/csv_dashboard.mr"),
            );
            c.show_sidebar("csv_dashboard");
        }
        "charts" => {
            c.open_scratch(
                "report.md",
                include_str!("../../../examples/table_charts/report.md"),
                LanguageId::Markdown,
            );
            example(
                c,
                "table_charts",
                include_str!("../../../examples/table_charts/src/table_charts.mr"),
            );
        }
        "form" => {
            c.open_scratch(
                "app.ini",
                include_str!("../../../examples/config_form/app.ini"),
                LanguageId::Plain,
            );
            example(
                c,
                "config_form",
                include_str!("../../../examples/config_form/src/config_form.mr"),
            );
            c.show_sidebar("config_form");
        }
        "packing" => {
            c.open_scratch(
                "trip.pack",
                include_str!("../../../examples/language_tools/trip.pack"),
                LanguageId::Plain,
            );
            example(
                c,
                "language_tools",
                include_str!("../../../examples/language_tools/src/language_tools.mr"),
            );
        }
        "worklog" => {
            c.open_scratch(
                "project.wlog",
                include_str!("../../../examples/worklog/project.wlog"),
                LanguageId::Plain,
            );
            example(
                c,
                "worklog",
                include_str!("../../../examples/worklog/src/worklog.mr"),
            );
            c.show_sidebar("worklog");
        }
        "syntax" => {
            code_buffers(c);
            caret_on(c, "key.trim()");
            example(
                c,
                "syntax_select",
                include_str!("../../../examples/syntax_select/src/syntax_select.mr"),
            );
            c.show_sidebar("syntax_select");
            c.run_plugin_command("syntax_select", "node.grow");
        }
        "workshop" => {
            c.start_workshop();
            let id = c.ws.active_buffer_id();
            highlight_buffer(c, id, LanguageId::Morrow, 0..128);
        }
        "morrow" => {
            let source = crate::templates::plugin_source("my_plugin");
            open_highlighted(
                c,
                SceneBuffer::Scratch("my_plugin.mr"),
                &source,
                LanguageId::Morrow,
                0..source.lines().count(),
            );
            c.show_authoring_report(zeile_plugin_host::authoring::check_source(&source, true));
            c.open_inspector(Some(crate::inspector::InspectorTab::Morrow));
        }
        "markdown" => markdown(c),
        "git" => git(c),
        "palette" => palette(c),
        "stress" => stress(c),
        "themes" => themes(c),
        "inspector" => inspector(c),
        "org" => org(c),
        "graph" => graph(c),
        "zen" => zen(c),
        "agent" => agent(c),
        "models" => {
            agent(c);
            c.agent_command(zeile_ui_rune::AgentStudioCmd::ToggleModelMenu);
        }
        "shortcuts" => {
            code(c);
            c.shortcuts_requested = true;
        }
        "providers" => {
            agent(c);
            c.agent_command(zeile_ui_rune::AgentStudioCmd::ToggleProviders);
        }
        "terminal" => terminal(c),
        "wrapped" => wrapped(c, &WrappedSource::from_env()),
        "start" => start(c),
        "environments" => {
            start(c);
            c.open_environments();
        }
        "whichkey" => whichkey(c),
        "light" => light(c),
        "clay" => clay(c),
        "git_workbench" => git_workbench(c),
        "settings" => settings(c),
        "reviews" => reviews(c),
        "time_travel" => time_travel(c),
        "live_notes" => {
            c.start_tour();
            if let Some(code) = c.prime_tour() {
                highlight_buffer(c, code, LanguageId::Rust, 0..20);
            }
        }
        other => c.ws.set_status(
            zeile_core::Severity::Error,
            format!(
                "unknown scene `{other}` (expected one of {})",
                SCENES.join(", ")
            ),
        ),
    }
}

const BOARD_NOTE: &str = "# Release checklist

- [ ] Record the walkthrough #docs
- [/] Test on a small screen #ui
- [x] Package the plugin #build
- [x] Write the quickstart #docs

## Editor
- [ ] Check the key bindings #ui
- [/] Review the color themes #ui
- [x] Restore cursor positions #editor

## Documentation
- [ ] Publish the tutorial #docs
- [/] Update the screenshots #docs
- [x] Check the examples #build
";

/// Only the embedded demo in a scripted, isolated controller receives this
/// in-memory approval. Never touch the interactive lockfile.
fn example(c: &mut Controller, name: &str, source: &'static str) {
    assert!(c.opts.lockfile_path.is_none());
    c.plugins
        .load_from_source(name, source)
        .expect("compile bundled example");
    c.plugins
        .approve_plugin(name)
        .expect("initialize bundled example");
    c.poll_extensions();
}

/// Clears the workspace and stops background updates.
fn reset(c: &mut Controller) {
    c.offline = true;
    // The `layout` scene rearranges the chrome; every other scene starts from the classic one.
    if c.config.config().layout != zeile_protocol::EditorLayout::default() {
        let mut cfg = c.config.config().clone();
        cfg.layout = zeile_protocol::EditorLayout::default();
        let _ = c
            .config
            .reload_from_str(&zeile_protocol::render_config_mr(&cfg));
    }
    c.clear_live_scene();
    if c.opts.lockfile_path.is_none() {
        c.plugins.unload("task_board");
        c.plugins.unload("csv_dashboard");
        c.plugins.unload("table_charts");
        c.plugins.unload("config_form");
        c.plugins.unload("language_tools");
        c.plugins.unload("worklog");
        c.plugins.unload("syntax_select");
        c.plugins.unload("pulse");
        c.plugins.unload("drawing");
        c.plugins.unload("split_app");
        c.plugins.unload("structural_editing");
    }
    for (id, _) in c.ws.buffers() {
        c.hub.syntax_trees().remove(id);
    }
    c.extensions = Default::default();
    c.workspace_epoch += 1;
    c.ws = Workspace::new();
    c.live_notes = Default::default();
    c.compact_chrome = false;
    c.closed_panels.clear();
    c.panel_request = None;
    c.authoring = Default::default();
    c.decorations.clear();
    c.symbols.clear();
    c.diagnostics.clear();
    c.git_status.clear();
    c.git_diffs.clear();
    c.plugin_buffers.clear();
    c.sidebar.clear();
    c.sidebar_plugin = None;
    c.overlay = None;
    c.prompt = None;
    c.source = None;
    c.inspector = crate::inspector::InspectorState::default();
    c.zen_mode = false;
    c.sidebar_before_zen = None;
    c.graph_buffer = None;
    c.graph_doc = zeile_protocol::UiDocument::default();
    c.toasts.clear();
    c.start = None;
    c.start_anchor = None;
    // No scene reads the checkout it runs in: the branch is part of the picture.
    c.branch = "main".to_owned();
    c.search_marks.borrow_mut().clear();
    c.dir_listings = Default::default();
    c.wrapped_export = None;
    c.fold_cycle.clear();
    c.vault_disk = zeile_services::VaultGraph::default();
    c.agenda_disk.clear();
    c.knowledge_rev += 1;
    c.studio.reset_for_scene();
    c.git = crate::git_workbench::GitWorkbench::default();
    c.forge = crate::reviews::ForgeCache::default();
    c.config_studio.view = None;
    // Scenes never read or write the real thread store.
    c.agents = crate::agents::AgentStudio::default();
    c.restore_fonts();
    c.plugins.set_record_all_runs(false);
    // Fresh plugin state, so a scene looks the same however often it is applied.
    for (name, _) in zeile_protocol::BUILTIN_PLUGINS {
        c.plugins.unload(name);
        let _ = c.plugins.load_builtin(name);
    }
    c.apply_config();
}

/// Where a scene buffer lives: a file under the root, or a pathless named scratch buffer.
#[derive(Clone, Copy)]
enum SceneBuffer<'a> {
    File(&'a str),
    Scratch(&'a str),
}

/// Opens `text` and computes its highlights and symbols synchronously.
fn open_highlighted(
    c: &mut Controller,
    buffer: SceneBuffer<'_>,
    text: &str,
    language: LanguageId,
    lines: Range<usize>,
) -> BufferId {
    let id = match buffer {
        SceneBuffer::File(rel) => {
            let path = c.root.join(rel);
            c.open_text(&path, text, language)
        }
        SceneBuffer::Scratch(name) => c.open_scratch(name, text, language),
    };
    c.drop_empty_scratch();
    highlight_buffer(c, id, language, lines);
    id
}

fn highlight_buffer(c: &mut Controller, id: BufferId, language: LanguageId, lines: Range<usize>) {
    let Some(doc) = c.text_doc(id) else {
        return;
    };
    let doc_text = doc.text().clone();
    let mut engine = SyntaxEngine::new();
    engine.parse(id, language, doc.revision(), &doc_text);
    if let Some(tree) = engine.tree_snapshot(id, &doc_text) {
        c.hub.syntax_trees().publish(tree);
    }
    let spans = engine.highlight_range(id, &doc_text, lines.clone());
    c.apply_highlights(id, lines, &spans);
    let symbols = engine
        .extract_symbols(id, &doc_text)
        .into_iter()
        .map(|s| zeile_protocol::SymbolInfo {
            name: s.name,
            kind: s.kind,
            line: s.line,
            depth: s.depth,
        })
        .collect();
    c.symbols.insert(id, symbols);
}

/// Selects `needle`'s first occurrence (anchor at its start, head on its last byte).
fn select(ws: &mut Workspace, needle: &str) {
    let Some(text) = ws.active_document().map(|d| d.text().to_string()) else {
        return;
    };
    if let Some(start) = text.find(needle) {
        let end = start + needle.len();
        ws.set_selections(SelectionSet::from_range(SelectionRange::new(
            ByteOffset(start),
            ByteOffset(end),
        )));
    }
}

/// Puts the caret on the first byte of `needle`'s first occurrence.
fn caret_on(c: &mut Controller, needle: &str) {
    let Some(text) = c.ws.active_document().map(|d| d.text().clone()) else {
        return;
    };
    if let Some(at) = text.to_string().find(needle) {
        c.ws.set_selections(SelectionSet::from_range(
            SelectionRange::point(ByteOffset(at)).min_width_1(&text),
        ));
    }
}

fn git_gutter(c: &mut Controller, id: BufferId, base: &str) {
    let Some(current) = c.text_doc(id).map(|d| d.text().to_string()) else {
        return;
    };
    let deco = c.decorations.entry(id).or_default();
    deco.gutter_by_line = compute_gutter_diff(base, &current)
        .into_iter()
        .map(|(l, ch)| (l, convert::gutter_mark(ch)))
        .collect();
}

/// The sample as it is in `HEAD`: one line changed and two not yet written.
fn sample_base() -> String {
    SAMPLE_RUST
        .replace("    let unused = raw.len();\n", "")
        .replace("Parses `src`, skipping blank lines and `#` comments.", "Parses `src`.")
        .replace("        if line.is_empty() || line.starts_with('#') {\n            continue;\n        }\n", "")
}

/// What `git diff` says about it.
const SAMPLE_DIFF: &str = "\
--- a/src/config.rs
+++ b/src/config.rs
@@ -31,3 +31,3 @@
-/// Parses `src`.
+/// Parses `src`, skipping blank lines and `#` comments.
 pub fn parse(src: &str) -> Result<BTreeMap<String, Entry>, String> {
@@ -35,2 +35,5 @@
         let line = raw.trim();
+        if line.is_empty() || line.starts_with('#') {
+            continue;
+        }
@@ -45,2 +48,3 @@
+    let unused = raw.len();
     let value = match raw.trim() {
";

fn sample_diagnostic(c: &mut Controller, id: BufferId) {
    let Some(doc) = c.text_doc(id) else {
        return;
    };
    let text = doc.text().clone();
    let path = doc.path().map(Path::to_path_buf).unwrap_or_default();
    let src = text.to_string();
    let Some(at) = src.find("let unused") else {
        return;
    };
    let (line, col) = text.line_col_bytes(ByteOffset(at + 4));
    let items = vec![LspDiagnosticItem {
        path: path.to_string_lossy().into_owned(),
        line: line.0,
        col,
        end_line: line.0,
        end_col: col + "unused".len(),
        severity: "warning".into(),
        message: "unused variable: `unused`".into(),
        source: "rustc".into(),
    }];
    c.set_diagnostics(path, items);
}

/// Three tabs of one small crate: `src/lib.rs`, `src/config.rs` (focused, with its git
/// gutter and a warning), and `Cargo.toml`.
fn code_buffers(c: &mut Controller) -> BufferId {
    let whole = |text: &str| 0..text.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::File("src/lib.rs"),
        SAMPLE_LIB,
        LanguageId::Rust,
        whole(SAMPLE_LIB),
    );
    let id = config_rs(c);
    sample_diagnostic(c, id);
    open_highlighted(
        c,
        SceneBuffer::File("Cargo.toml"),
        SAMPLE_TOML,
        LanguageId::Toml,
        whole(SAMPLE_TOML),
    );
    c.show_text_buffer(id);
    id
}

/// The everyday editor: tabs, the breadcrumb, the outline, the git gutter, a warning, and
/// the caret on a brace so its partner, the indent guides, and the ruler all show.
fn code(c: &mut Controller) {
    code_buffers(c);
    // The opening brace of the `Entry` literal: its partner closes on the same line.
    caret_on(c, "{ key: key.trim()");
    // A finished search leaves its hits on the overview ruler.
    c.ws.set_last_search(Some("Entry".to_owned()));
    c.show_sidebar("outline");
    c.note_focus();
}

/// One change in the timeline of the live scene.
pub(crate) struct LiveSceneChange<'a> {
    pub(crate) module: &'a str,
    pub(crate) source: &'a str,
    pub(crate) place: LivePlace,
    pub(crate) note: &'a str,
}

/// The status item of the live scene: how much the next commit holds so far.
const COMMIT_SIZE: &str = r#"import editor

/// Changed lines after which a commit gets hard to review.
const MANY = 200

pub pure fn extensions() -> editor.Extensions { editor.Extensions(live: true) }

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pure fn count(lines: List<String>, sign: String) -> Int {
    lines.filter(|l| l.starts_with(sign) && !l.starts_with(sign + sign)).len()
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.git_diff_json, editor.git_status_json] {
    let mut added = 0
    let mut removed = 0
    for file in editor.git_status().unwrap_or([]) {
        if let Ok(diff) = editor.git_diff(file.path) {
            added = added + count(diff.lines, "+")
            removed = removed + count(diff.lines, "-")
        }
    }
    editor.PluginView(title: "Commit size", surfaces: [
        editor.Surface(slot: "status", node: editor.UiNode(id: "size", kind: editor.NodeKind::Badge,
            text: "+" + added.to_string() + " −" + removed.to_string() + " to commit",
            face: if added + removed > MANY { editor.Face::Warning } else { editor.Face::Success })),
    ])
}
"#;

/// The code scene while an agent changes the window: it built a panel in two steps and
/// added an item to the status line. Both are real modules.
fn live(c: &mut Controller) {
    code(c);
    c.git_status = vec![entry("src/config.rs", false, true, GitFileStatus::Modified)];
    let diff = SAMPLE_DIFF.lines().map(str::to_owned).collect();
    c.git_diffs.insert(("src/config.rs".into(), false), diff);
    c.parts_changed(&[
        crate::plugins::Part::GitStatus,
        crate::plugins::Part::GitDiffs,
    ]);
    c.sidebar.clear();
    c.sidebar_plugin = None;

    let map = include_str!("../../../examples/function_map/src/function_map.mr");
    let first = map.replace("const SHAPE = true", "const SHAPE = false");
    let change = |module, source, place, note| LiveSceneChange {
        module,
        source,
        place,
        note,
    };
    c.show_live_scene(
        "Claude Code",
        "changed function map",
        &[
            change(
                "function_map",
                &first,
                LivePlace::Right,
                "List long functions",
            ),
            change(
                "commit_size",
                COMMIT_SIZE,
                LivePlace::Surfaces,
                "Show commit size",
            ),
            change(
                "function_map",
                map,
                LivePlace::Right,
                "Draw the file’s shape",
            ),
        ],
    )
    .expect("show the live scene");
}

/// The code scene in a rearranged layout: rail on the left, status line on top, toolbar at
/// the bottom, tabs under the text. Built from `config.mr` source, as a user would write it.
fn layout(c: &mut Controller) {
    let mut cfg = c.config.config().clone();
    cfg.layout = zeile_protocol::EditorLayout {
        toolbar: zeile_protocol::BarPosition::Bottom,
        status: zeile_protocol::BarPosition::Top,
        tabs: zeile_protocol::BarPosition::Bottom,
        sidebar: zeile_protocol::SidebarSide::Left,
        sidebar_width: 280,
        ..zeile_protocol::EditorLayout::default()
    };
    c.config
        .reload_from_str(&zeile_protocol::render_config_mr(&cfg))
        .expect("the layout scene's config.mr loads");
    code(c);
}

/// Three plugin panels that share the right edge, in a column or as tabs or folded away,
/// whatever the window has room for.
fn panels(c: &mut Controller) {
    let mut cfg = c.config.config().clone();
    cfg.layout.panels = ["diagnostics", "git_status", "outline"]
        .map(|name| (name.to_owned(), zeile_protocol::SidebarSide::Right))
        .into();
    c.config
        .reload_from_str(&zeile_protocol::render_config_mr(&cfg))
        .expect("the panels scene's config.mr loads");
    code(c);
    c.git_status = vec![
        entry("src/config.rs", false, true, GitFileStatus::Modified),
        entry("README.md", true, false, GitFileStatus::Modified),
    ];
    c.parts_changed(&[crate::plugins::Part::GitStatus]);
    c.sidebar.clear();
    c.sidebar_plugin = None;
    c.refresh_open_plugins();
}

fn markdown(c: &mut Controller) {
    let lines = SAMPLE_MARKDOWN.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::Scratch("welcome.md"),
        SAMPLE_MARKDOWN,
        LanguageId::Markdown,
        0..lines,
    );
    // Cursor inside the inline code on the intro line: its markers reveal there.
    let line = SAMPLE_MARKDOWN
        .lines()
        .position(|l| l.starts_with("Zeile is"))
        .unwrap_or(2);
    if let Some(text) = c.ws.active_document().map(|d| d.text().clone()) {
        let start = text.line_start_byte(LineIdx(line)).0;
        let col = SAMPLE_MARKDOWN
            .lines()
            .nth(line)
            .and_then(|l| l.find("live"))
            .unwrap_or(0);
        c.ws.set_selections(SelectionSet::from_range(
            SelectionRange::point(ByteOffset(start + col)).min_width_1(&text),
        ));
    }
    c.show_sidebar("outline");
    c.note_focus();
}

fn git(c: &mut Controller) {
    let lines = SAMPLE_RUST.lines().count() + 1;
    let id = open_highlighted(
        c,
        SceneBuffer::File("src/config.rs"),
        SAMPLE_RUST,
        LanguageId::Rust,
        0..lines,
    );
    git_gutter(c, id, &sample_base());
    select(&mut c.ws, "fn parse_line");
    c.git_status = vec![
        entry("Cargo.toml", true, false, GitFileStatus::Modified),
        entry("src/lib.rs", true, true, GitFileStatus::Modified),
        entry("src/config.rs", false, true, GitFileStatus::Modified),
        entry("src/legacy.rs", false, true, GitFileStatus::Deleted),
        entry("docs/welcome.md", false, false, GitFileStatus::Untracked),
        entry("notes/todo.md", false, false, GitFileStatus::Untracked),
    ];
    let diff = GitDiff {
        path: "src/config.rs".into(),
        lines: [
            "diff --git a/src/config.rs b/src/config.rs",
            "--- a/src/config.rs",
            "+++ b/src/config.rs",
            "@@ -31,7 +31,10 @@ impl fmt::Display for Value {",
            "-/// Parses `src`.",
            "+/// Parses `src`, skipping blank lines and `#` comments.",
            " pub fn parse(src: &str) -> Result<BTreeMap<String, Entry>, String> {",
            "     let mut entries = BTreeMap::new();",
            "     for (idx, raw) in src.lines().enumerate() {",
            "         let line = raw.trim();",
            "+        if line.is_empty() || line.starts_with('#') {",
            "+            continue;",
            "+        }",
        ]
        .map(str::to_owned)
        .to_vec(),
    };
    c.git_diffs.insert((diff.path, false), diff.lines);
    c.open_plugin_buffer("git_status");
    c.plugin_action(
        "git_status",
        Action::new("toggle_diff").with_text("src/config.rs"),
    );
    // Put the cursor on the unstaged `src/config.rs` entry.
    if let Some(text) =
        c.ws.active_buffer()
            .and_then(zeile_core::BufferKind::text)
            .cloned()
    {
        let src = text.to_string();
        if let Some(line) = src
            .lines()
            .position(|l| l.ends_with("src/config.rs") && l.contains("modified"))
        {
            let start = text.line_start_byte(LineIdx(line));
            c.ws.set_selections(SelectionSet::from_range(
                SelectionRange::point(start).min_width_1(&text),
            ));
        }
    }
}

fn entry(path: &str, staged: bool, unstaged: bool, status: GitFileStatus) -> GitStatusEntry {
    GitStatusEntry {
        path: path.to_owned(),
        staged,
        unstaged,
        status,
    }
}

/// Workspace files the palette lists in a scene, where no file index answers.
const PALETTE_FILES: &[&str] = &[
    "Cargo.toml",
    "README.md",
    "docs/configuration.md",
    "src/config.rs",
    "src/config/defaults.rs",
    "src/lib.rs",
    "src/main.rs",
    "tests/config.rs",
];

/// The unified palette over the editor: a fuzzy query matching an open buffer, files, and
/// commands, with the selected buffer previewed beside the list.
fn palette(c: &mut Controller) {
    code(c);
    c.sidebar.clear();
    c.sidebar_plugin = None;
    c.open_file_picker();
    c.set_palette_files(PALETTE_FILES);
    for ch in "conf".chars() {
        let _ = c.overlay_key(KeyInput::char(ch));
    }
}

/// The start page over a quiet workspace: six keymap homes, the signature themes, and
/// recent projects.
fn start(c: &mut Controller) {
    // A clean buffer behind the page: no diff counts or warnings in the status bar.
    let lines = SAMPLE_RUST.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::File("src/config.rs"),
        SAMPLE_RUST,
        LanguageId::Rust,
        0..lines,
    );
    c.note_focus();
    let recent = [
        ("zeile", "~/Projects/zeile", "today"),
        ("morrow", "~/Projects/morrow", "yesterday"),
        ("repot", "~/Projects/repot", "3 days ago"),
        ("notes", "~/Documents/notes", "6 days ago"),
    ]
    .map(|(name, path, when)| RecentProject {
        name: name.to_owned(),
        path: path.to_owned(),
        when: when.to_owned(),
    })
    .to_vec();
    let design = c
        .builtin_design(crate::replacements::Surface::StartPage)
        .map(|v| v.panel);
    c.show_start_page(StartPage {
        no_folder: false,
        palettes: Default::default(),
        sandbox: false,
        design,
        recent,
        keymap: c.ws.keymap().preset().id().to_owned(),
        theme: c.theme_id.clone(),
    });
    c.ws.clear_status();
}

/// The code scene with `space` pressed: the which-key sheet lists what can follow.
fn whichkey(c: &mut Controller) {
    code(c);
    let _ = c.ws.handle_key(KeyInput::char(' '));
}

/// The code scene in Zeile Light.
fn light(c: &mut Controller) {
    code(c);
    let _ = c.set_theme("zeile-light");
}

/// The file picker over the code scene, with every part in the look of `examples/clay`.
fn clay(c: &mut Controller) {
    palette(c);
    c.show_sidebar("outline");
    let look = zeile_protocol::eval_config(include_str!("../../../examples/clay/config.mr"));
    let look = look.expect("the example is valid");
    let next = zeile_protocol::EditorConfig {
        theme: look.theme,
        style: look.style,
        ..c.config.config().clone()
    };
    c.use_config(&next);
}

/// The unstaged change to `src/config.rs` in the workbench scene, as `git diff` prints it.
const CONFIG_PATCH: &str = r##"diff --git a/src/config.rs b/src/config.rs
index 762e94a..a71bdee 100644
--- a/src/config.rs
+++ b/src/config.rs
@@ -31,5 +31,8 @@ impl fmt::Display for Value
 pub fn parse(src: &str) -> Result<BTreeMap<String, Entry>, String> {
     let mut entries = BTreeMap::new();
-    for raw in src.lines() {
+    for (idx, raw) in src.lines().enumerate() {
         let line = raw.trim();
+        if line.is_empty() || line.starts_with('#') {
+            continue;
+        }
         let entry = parse_line(line).map_err(|e| format!("{idx}: {e}"))?;
@@ -52,6 +55,8 @@ fn parse_value(raw: &str) -> Value
     match raw {
         "true" => Value::Bool(true),
         "false" => Value::Bool(false),
-        other => Value::Text(other.to_owned()),
+        other if other.parse::<i64>().is_ok() => Value::Int(other.parse().unwrap_or(0)),
+        other if other != "null" => Value::Text(other.to_owned()),
+        _ => Value::Null,
     }
 }
"##;

/// The changes of pull request #42 in the reviews scene, as `gh pr diff` prints them: one
/// hunk of Rust and two of a Morrow plugin, short enough that both files show at once.
const REVIEW_PATCH: &str = r##"diff --git a/crates/zeile-app/src/git_workbench.rs b/crates/zeile-app/src/git_workbench.rs
index c7cf8dd..479123c 100644
--- a/crates/zeile-app/src/git_workbench.rs
+++ b/crates/zeile-app/src/git_workbench.rs
@@ -148,5 +148,6 @@ fn status_items(status: &GitStatus) -> Vec<GitStatusItem> {
-fn hunk_view(hunk: &DiffHunk) -> GitDiffHunkView {
+fn hunk_view(hunk: &DiffHunk, path: Option<&str>) -> GitDiffHunkView {
     let count = |kind| hunk.lines.iter().filter(|l| l.kind == kind).count();
     GitDiffHunkView {
         index: hunk.index,
+        file_path: path.map(str::to_owned),
         header: hunk.header.clone(),
diff --git a/plugins/forge_reviews.mr b/plugins/forge_reviews.mr
index 6e7a9c7..b836688 100644
--- a/plugins/forge_reviews.mr
+++ b/plugins/forge_reviews.mr
@@ -377,7 +377,8 @@ fn diffstat(r: editor.ForgeReview) -> String {
 fn ci_mark(ci: String) -> String {
     match ci {
-        "passing" => "",
+        "passing" => "✓",
         "failing" => "CI ✗",
+        "pending" => "CI …",
         _ => "",
     }
 }
@@ -398,5 +399,9 @@ fn row_detail(r: editor.ForgeReview) -> String {
     if r.additions > 0 || r.deletions > 0 {
         parts.push(diffstat(r))
     }
+    let ci = ci_mark(r.ci_status)
+    if ci != "" {
+        parts.push(ci)
+    }
     parts.join(" · ")
 }
"##;

/// The hunks of a scene patch for one file, read the way the services read a diff from
/// Git: fragment syntax highlighting and the changed words of each rewritten line.
fn patch_hunks(path: &str, patch: &str) -> Vec<GitDiffHunkView> {
    let mut diff = zeile_services::parse_unified_diff(path, false, patch);
    zeile_services::highlight_parsed_diff_partial(&mut diff);
    zeile_services::compute_intraline_emphasis(&mut diff);
    crate::git_workbench::file_hunks(&diff)
}

/// The full-canvas Git Workbench on `main`, two commits ahead: staged, unstaged, and
/// untracked files, the unstaged diff of `src/config.rs` as two hunks (full of `->`, `=>`,
/// `!=`, and `::` for the ligatures), and filled Log, Branches, and Stashes tabs.
fn git_workbench(c: &mut Controller) {
    config_rs(c);
    c.note_focus();
    showcase_fonts(c);
    c.git.view = Some(workbench_view());
    c.ws.clear_status();
}

/// The repository of the workbench scenes: `main`, two commits ahead, on its Status tab
/// with `src/config.rs` selected.
fn workbench_view() -> GitWorkbenchView {
    let file = |path: &str, status: &str, section, added: usize, removed: usize| GitStatusItem {
        path: path.to_owned(),
        status: status.to_owned(),
        section,
        added: Some(added),
        removed: Some(removed),
    };
    let branch =
        |name: &str, current: bool, remote: bool, ahead, behind, subject: &str| GitBranchView {
            name: name.to_owned(),
            is_current: current,
            is_remote: remote,
            ahead,
            behind,
            subject: subject.to_owned(),
        };
    let commit =
        |sha: &str, graph: &str, author: &str, when: &str, refs: &[&str], subject: &str| {
            GitLogView {
                sha: format!("{sha}{}", "0".repeat(40 - sha.len())),
                short_sha: sha.to_owned(),
                graph: graph.to_owned(),
                author: author.to_owned(),
                relative_time: when.to_owned(),
                refs: refs.iter().map(|r| (*r).to_owned()).collect(),
                subject: subject.to_owned(),
            }
        };
    let stash = |index: usize, branch: &str, message: &str| GitStashView {
        index,
        selector: format!("stash@{{{index}}}"),
        branch: branch.to_owned(),
        message: message.to_owned(),
    };
    GitWorkbenchView {
        branch: "main".to_owned(),
        upstream: Some("origin/main".to_owned()),
        ahead: 2,
        behind: 0,
        head_short: "a1b2c3d".to_owned(),
        head_subject: "feat(config): skip blank lines and comments".to_owned(),
        status_items: vec![
            file("Cargo.toml", "M", GitSectionKind::Staged, 2, 1),
            file("src/lib.rs", "M", GitSectionKind::Staged, 14, 3),
            file("src/config.rs", "M", GitSectionKind::Unstaged, 7, 2),
            file("src/legacy.rs", "D", GitSectionKind::Unstaged, 0, 48),
            file("docs/welcome.md", "?", GitSectionKind::Untracked, 23, 0),
            file("notes/todo.md", "?", GitSectionKind::Untracked, 9, 0),
        ],
        selected_index: 2,
        diff_title: "src/config.rs".to_owned(),
        diff_hunks: patch_hunks("src/config.rs", CONFIG_PATCH),
        branches: vec![
            branch(
                "main",
                true,
                false,
                2,
                0,
                "feat(config): skip blank lines and comments",
            ),
            branch(
                "feat/git-workbench",
                false,
                false,
                5,
                1,
                "feat(ui): hunk cards with stage controls",
            ),
            branch(
                "feat/config-studio",
                false,
                false,
                3,
                0,
                "feat(ui): the typography showcase card",
            ),
            branch(
                "fix/ligature-shaping",
                false,
                false,
                1,
                4,
                "fix(text): shape != and => as one cluster",
            ),
            branch("origin/main", false, true, 0, 0, "release: v0.5.0"),
            branch(
                "origin/feat/git-workbench",
                false,
                true,
                0,
                0,
                "feat(ui): the workbench top strip",
            ),
        ],
        log: vec![
            commit(
                "a1b2c3d",
                "*",
                "Niklas",
                "12 minutes ago",
                &["HEAD -> main"],
                "feat(config): skip blank lines and comments",
            ),
            commit(
                "9f8e7d6",
                "*",
                "Niklas",
                "2 hours ago",
                &[],
                "feat(config): typed values with Display",
            ),
            commit(
                "5c4b3a2",
                "*",
                "Niklas",
                "5 hours ago",
                &["origin/main"],
                "Merge branch 'feat/nerd-fonts'",
            ),
            commit(
                "3d2e1f0",
                "| *",
                "Ada",
                "6 hours ago",
                &["feat/nerd-fonts"],
                "feat(fonts): prefer installed Nerd Fonts",
            ),
            commit(
                "7a6b5c4",
                "| *",
                "Ada",
                "9 hours ago",
                &[],
                "feat(fonts): discover families off the UI thread",
            ),
            commit(
                "1c75a8f",
                "*",
                "Niklas",
                "yesterday",
                &["tag: v0.5.0"],
                "release: v0.5.0",
            ),
            commit(
                "e4d3c2b",
                "*",
                "Grace",
                "2 days ago",
                &[],
                "fix(parser): report the line of a bad entry",
            ),
            commit(
                "0b9a8f7",
                "*",
                "Niklas",
                "3 days ago",
                &[],
                "docs: explain the config format",
            ),
        ],
        stashes: vec![
            stash(0, "main", "WIP on main: ligature shaping experiments"),
            stash(
                1,
                "feat/config-studio",
                "On feat/config-studio: font chips layout",
            ),
        ],
        ..GitWorkbenchView::default()
    }
}

/// The Git Workbench on its Reviews tab: four open GitHub pull requests (approved, changes
/// requested, a draft, failing CI) and #42 selected with its checks, description, an inline
/// comment, and a Rust and a Morrow file changed. The forge's answers go through the same
/// path as live ones, so the `forge_reviews` panel lists the same reviews.
fn reviews(c: &mut Controller) {
    config_rs(c);
    c.note_focus();
    showcase_fonts(c);
    let review = |number: u64, title: &str, author: &str, head: &str| ReviewSummary {
        number,
        title: title.to_owned(),
        author: author.to_owned(),
        state: "open".to_owned(),
        head_branch: head.to_owned(),
        base_branch: "main".to_owned(),
        url: format!("https://github.com/niklas-heer/zeile/pull/{number}"),
        ..ReviewSummary::default()
    };
    // The forge sends timestamps; a scene says how long ago, so the picture never ages.
    let reviews = vec![
        ReviewSummary {
            review_decision: "APPROVED".to_owned(),
            checks: ChecksRollup::Pending,
            comments_count: 3,
            additions: 128,
            deletions: 34,
            updated_at: "2 hours ago".to_owned(),
            ..review(42, "Add syntax-highlighted diffs", "alice", "feat/diffs")
        },
        ReviewSummary {
            review_decision: "CHANGES_REQUESTED".to_owned(),
            checks: ChecksRollup::Pass,
            comments_count: 5,
            additions: 12,
            deletions: 3,
            updated_at: "5 hours ago".to_owned(),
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
            additions: 310,
            deletions: 45,
            updated_at: "yesterday".to_owned(),
            review_requested: true,
            ..review(
                37,
                "Rework the plugin inspector",
                "bob",
                "feat/plugin-inspector",
            )
        },
        ReviewSummary {
            checks: ChecksRollup::Fail,
            comments_count: 1,
            additions: 46,
            deletions: 8,
            updated_at: "3 days ago".to_owned(),
            ..review(
                35,
                "Document the forge externs",
                "carol",
                "docs/forge-externs",
            )
        },
    ];
    let check = |name: &str, status: &str, conclusion: &str| ReviewCheck {
        name: name.to_owned(),
        status: status.to_owned(),
        conclusion: conclusion.to_owned(),
    };
    let detail = ReviewDetail {
        summary: reviews[0].clone(),
        body: "Diffs were plain text. This colors every hunk with the theme's syntax faces \
               and marks the words that changed inside a rewritten line. Commits and \
               reviews highlight from the patch alone."
            .to_owned(),
        checks: vec![
            check("clippy", "completed", "success"),
            check("tests", "completed", "success"),
            check("macos-15", "in_progress", ""),
        ],
        comments: vec![ReviewComment {
            author: "carol".to_owned(),
            body: "Could `hunk_view` borrow the path from the file it belongs to? Then the \
                   banner and the hunk can never disagree."
                .to_owned(),
            created_at: "1 hour ago".to_owned(),
            path: Some("crates/zeile-app/src/git_workbench.rs".to_owned()),
            line: Some(148),
        }],
        files: zeile_services::parse_multi_file_diff(REVIEW_PATCH),
    };
    c.git.view = Some(GitWorkbenchView {
        tab: GitWorkbenchTab::Reviews,
        selected_index: 0,
        ..workbench_view()
    });
    c.on_forge_reply(ForgeReply::List {
        request_id: RequestId(1),
        result: Ok((
            ForgeStatus {
                kind: ForgeKind::GitHub,
                cli_name: "gh".to_owned(),
                cli_available: true,
                authenticated: true,
                host: "github.com".to_owned(),
                repo_slug: "niklas-heer/zeile".to_owned(),
                detail: "Signed in to github.com as niklas".to_owned(),
            },
            reviews,
        )),
    });
    c.on_forge_reply(ForgeReply::Detail {
        request_id: RequestId(2),
        number: 42,
        result: Ok(Box::new(detail)),
    });
    c.ws.clear_status();
}

/// The Config Studio on Typography: the live showcase card in `JetBrainsMono Nerd Font` with
/// ligatures on and the Nerd Font glyph strip, the font chips, steppers, and toggles. The
/// fonts are the scene's own, so the picture is the same on a machine without them.
fn settings(c: &mut Controller) {
    config_rs(c);
    c.note_focus();
    showcase_fonts(c);
    c.open_settings(None);
    if let Some(view) = &mut c.config_studio.view {
        view.tab = SettingsCategoryTab::Category(zeile_protocol::SettingCategory::Typography);
        "~/.config/zeile/config.mr".clone_into(&mut view.config_path);
        view.is_handwritten_source = false;
    }
    c.ws.clear_status();
}

/// The fonts the typography scenes pretend are installed: with `font_family: "auto"` the
/// code font resolves to `JetBrainsMono Nerd Font` and the interface font to `Inter`.
fn showcase_fonts(c: &mut Controller) {
    let mono = [
        "JetBrainsMono Nerd Font",
        "JetBrains Mono",
        "FiraCode Nerd Font",
        "Fira Code",
        "CaskaydiaCove Nerd Font",
        "Cascadia Code",
        "Hack Nerd Font",
        "Iosevka",
        "Source Code Pro",
        "DejaVu Sans Mono",
    ];
    let ui = [
        "Inter",
        "IBM Plex Sans",
        "Noto Sans",
        "Cantarell",
        "DejaVu Sans",
    ];
    c.set_scene_fonts(zeile_services::SystemFonts::from_families(
        mono.iter()
            .map(|f| (*f, true))
            .chain(ui.iter().map(|f| (*f, false))),
    ));
}

fn stress(c: &mut Controller) {
    let text = stress_text(100_000);
    let target = 50_000;
    open_highlighted(
        c,
        SceneBuffer::Scratch("stress.rs"),
        &text,
        LanguageId::Rust,
        target - 80..target + 120,
    );
    c.goto(target, 4);
    c.ws.set_status(zeile_core::Severity::Info, "stress buffer: 100,000 lines");
}

/// The theme picker as a sheet on the right, previewing Catppuccin Mocha live on the code
/// beside it.
fn themes(c: &mut Controller) {
    code_buffers(c);
    select(&mut c.ws, "fn parse_line");
    c.note_focus();
    c.open_theme_picker();
    // Walk the selection down to Catppuccin Mocha: every step previews live.
    for _ in 0..8 {
        let on_mocha = c.theme_id == "catppuccin-mocha";
        if on_mocha {
            break;
        }
        let _ = c.overlay_key(KeyInput::new(LogicalKey::Down));
    }
}

/// `config.rs` with a populated key trace, every view run recorded, a verified replay, and
/// the inspector open on its Profile tab: Morrow v1.0 fuel hotspots, a regression replay,
/// a sealed checkpoint, and the symbolic branch exploration of the outline's `init`.
fn inspector(c: &mut Controller) {
    inspector_session(c);
    // Morrow v0.9: where the outline's fuel goes, the call-level regression verdict, and a
    // sealed checkpoint of its state, next to the bit-for-bit replay proof above.
    c.profile_plugin("outline");
    c.regression_replay("outline");
    c.seal_plugin_checkpoint("outline");
    // Morrow v1.0: symbolic exploration proves `init` total over its whole input domain.
    c.explore_plugin_branches("outline", "init");
    c.toasts.clear();
    c.ws.clear_status();
    c.open_inspector(Some(crate::inspector::InspectorTab::Profile));
}

/// The inspector's Replays tab after Morrow v1.0 time travel: the recorded host calls of
/// the outline's newest view run, a what-if fork of its first call replayed offline, and
/// the run saved as a `.mr` regression test under `scratch/`.
fn time_travel(c: &mut Controller) {
    let recorded = inspector_session(c);
    c.fork_replay(recorded);
    c.save_regression_test(recorded);
    c.toasts.clear();
    c.ws.clear_status();
    c.open_inspector(Some(crate::inspector::InspectorTab::Replays));
}

/// The shared inspector setup: `config.rs`, real keystrokes, every view run recorded, the
/// inspector open, and the newest recorded outline run verified. Returns that run.
fn inspector_session(c: &mut Controller) -> Option<u64> {
    let lines = SAMPLE_RUST.lines().count() + 1;
    let id = open_highlighted(
        c,
        SceneBuffer::File("src/config.rs"),
        SAMPLE_RUST,
        LanguageId::Rust,
        0..lines,
    );
    git_gutter(c, id, &sample_base());
    sample_diagnostic(c, id);
    select(&mut c.ws, "match raw.trim()");
    c.note_focus();
    c.plugins.set_record_all_runs(true);
    // Realistic keystrokes: open and dismiss the file picker, move, then open the inspector.
    let typed = [
        KeyInput::char(' '),
        KeyInput::char('f'),
        KeyInput::new(LogicalKey::Escape),
        KeyInput::char('j'),
        KeyInput::char('j'),
        KeyInput::char('w'),
        KeyInput::char('b'),
    ];
    for key in typed {
        zeile_ui_rune::EditorHost::handle_key(c, key);
    }
    for name in ["outline", "diagnostics", "git_status"] {
        let _ = c.render_view(name);
    }
    let _ = c.render_view("outline");
    let recorded = c
        .plugins
        .recent_replays()
        .into_iter()
        .find(|r| r.plugin == "outline" && r.has_transcript)
        .map(|r| r.id);
    for key in [
        KeyInput::char(' '),
        KeyInput::char('h'),
        KeyInput::char('d'),
    ] {
        zeile_ui_rune::EditorHost::handle_key(c, key);
    }
    if !c.inspector_open() {
        c.open_inspector(None);
    }
    if let Some(id) = recorded {
        c.verify_replay(id);
    }
    recorded
}

/// The Org roadmap: scaled headings, TODO pills, priorities, tags, dates, a progress cookie,
/// one folded subtree, and a table and Mermaid block under their own heading.
pub const SAMPLE_ORG: &str = r#"#+TITLE: Zeile Q4 Release Plan
* IN-PROGRESS [#A] Ship the v0.3 notes release :core:morrow:
  SCHEDULED: <2026-12-09 Wed> DEADLINE: <2026-12-18 Fri>
** DONE Rich Org projection :display:
** IN-PROGRESS [#A] Org commands in Morrow [1/2] :morrow:
   - [X] Cycle TODO states in one undo step
   - [ ] Agenda filters by tag, see [[architecture]]
** TODO [#B] Knowledge graph pane :ui:
   DEADLINE: <2026-12-15 Tue>
   Fruchterman-Reingold, seeded on a golden-angle spiral.
   Click a node to open its note.
** Release metrics & flow
| Family      | Variants | Contrast |
|-------------+----------+----------|
| Catppuccin  |        4 | AA       |
#+BEGIN_SRC mermaid
flowchart LR
  Plan --> Build --> Review --> Ship
#+END_SRC
* TODO [#B] Theme polish :themes:
  SCHEDULED: <2026-12-12 Sat>
* DONE [#C] v0.2 retrospective :process:
"#;

fn org(c: &mut Controller) {
    let lines = SAMPLE_ORG.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::File("roadmap.org"),
        SAMPLE_ORG,
        LanguageId::Org,
        0..lines,
    );
    c.ws.active_pane_mut().projection = ProjectionKind::OrgRich;
    // Fold the graph task's notes (its planning line and two body lines) with the real
    // `tab` command, leaving the metrics heading, table, and diagram in view.
    caret_on_line(c, "** TODO [#B] Knowledge graph", 0);
    c.toggle_fold_at_cursor();
    // Caret on the planning line of the first task, so markup stays concealed elsewhere.
    caret_on_line(c, "  SCHEDULED: <2026-12-09", 2);
    c.note_focus();
    c.show_sidebar(crate::notes::ORG_PLUGIN);
    c.ws.clear_status();
}

/// The notes of the graph scene: `(path, text)`.
pub const VAULT_NOTES: &[(&str, &str)] = &[
    (
        "index.md",
        "# Zeile Vault\n\nWelcome to the **Zeile** vault. Start with the [[architecture|System Architecture]], then read [[morrow-plugins]] and [[rune-rendering]].\n\n#architecture #editor\n\n## Map of content\n\n- [[org-mode]] plans work with `TODO` states\n- [[themes]] and [[keymaps]] tune the feel\n- [[roadmap.org|Q4 roadmap]] tracks the release\n- [[ideas]] and the dream of a [[mobile-port]]\n\n> Every note is plain text; the graph is only links.\n",
    ),
    (
        "architecture.md",
        "# System Architecture\n\nCrates: core, display, services, protocol, plugin host, and the Rune UI.\nRendering lives in [[rune-rendering]]; extensions in [[morrow-plugins]].\nBack to [[index|Zeile Vault]].\n\n#architecture #core\n",
    ),
    (
        "morrow-plugins.md",
        "# Morrow Plugins\n\nSandboxed plugins with explicit capabilities. The [[org-mode]] and vault plugins are built in.\nSee [[architecture]].\n\n#morrow #plugins\n",
    ),
    (
        "rune-rendering.md",
        "# Rune Rendering\n\nGPU text, Mermaid cards, and this graph. Colors come from [[themes]].\n\n#rune #ui\n",
    ),
    (
        "org-mode.md",
        "# Org Mode\n\nTODO cycling, checkboxes, and the agenda. Plans live in [[roadmap.org]].\nWritten as [[morrow-plugins]]. Part of [[index|Zeile Vault]].\n\n- [ ] Agenda filters\n- [x] Promote and demote\n\n#org #morrow\n",
    ),
    (
        "themes.md",
        "# Themes\n\nForty-two built-in themes with contrast floors. Pair them with [[keymaps]].\n\n#ui #themes\n",
    ),
    (
        "keymaps.md",
        "# Keymaps\n\nHelix, Neovim, Emacs, and Doom homes. See [[architecture]].\n\n#editor\n",
    ),
    (
        "roadmap.org",
        "#+TITLE: Q4 Roadmap\n\n* TODO [#A] Ship notes :core:\n  Links: [[index]] and [[ideas]]\n* TODO Graph polish :ui:\n* DONE Org projection\n",
    ),
    (
        "ideas.md",
        "# Ideas\n\n- [ ] A [[mobile-port]]\n- [ ] Plugin marketplace\n- [ ] Shared vaults\n\n#ideas\n",
    ),
];

fn graph(c: &mut Controller) {
    let mut index = None;
    for (path, text) in VAULT_NOTES {
        let language = LanguageId::from_path(Path::new(path));
        let lines = text.lines().count() + 1;
        let id = open_highlighted(c, SceneBuffer::File(path), text, language, 0..lines);
        if *path == "index.md" {
            index = Some(id);
        }
    }
    if let Some(id) = index {
        c.show_text_buffer(id);
        c.ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
    }
    caret_on_line(c, "- [[org-mode]]", 4);
    c.note_focus();
    c.toggle_vault_graph();
    c.ws.clear_status();
}

/// The note written in zen mode.
pub const SAMPLE_ZEN: &str = r#"# The Quiet Page

Writing is thinking made *visible*. Zen mode clears the toolbar, the sidebar, and the gutters so only the words remain, centered at a calm measure.

## Morning pages

Open a note, press `space z`, and write. Links such as [[daily-notes]] stay live, and `inline code` keeps its quiet pill.

- [x] Hide every panel
- [x] Center the text column
- [ ] Write three pages

> The page is quiet. The work is loud.

```mermaid
flowchart LR
  Idea --> Draft --> Edit --> Publish
```
"#;

fn zen(c: &mut Controller) {
    let lines = SAMPLE_ZEN.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::Scratch("zen.md"),
        SAMPLE_ZEN,
        LanguageId::Markdown,
        0..lines,
    );
    c.ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
    caret_on_line(c, "- [ ] Write three pages", 6);
    c.note_focus();
    c.show_sidebar("outline");
    c.zen_width = 760;
    c.toggle_zen();
    c.ws.clear_status();
}

/// Puts the caret `col` bytes into the first line starting with `prefix`.
fn caret_on_line(c: &mut Controller, prefix: &str, col: usize) {
    let Some(text) = c.ws.active_document().map(|d| d.text().clone()) else {
        return;
    };
    let src = text.to_string();
    let Some(line) = src.lines().position(|l| l.starts_with(prefix)) else {
        return;
    };
    let start = text.line_start_byte(LineIdx(line)).0;
    let end = text.line_end_byte(LineIdx(line)).0;
    c.ws.set_selections(SelectionSet::from_range(
        SelectionRange::point(ByteOffset((start + col).min(end))).min_width_1(&text),
    ));
}

/// The sample config parser as `src/config.rs`, highlighted, with its git gutter.
fn config_rs(c: &mut Controller) -> BufferId {
    let lines = SAMPLE_RUST.lines().count() + 1;
    let id = open_highlighted(
        c,
        SceneBuffer::File("src/config.rs"),
        SAMPLE_RUST,
        LanguageId::Rust,
        0..lines,
    );
    git_gutter(c, id, &sample_base());
    id
}

fn edit(path: &str, line: usize, added: usize, removed: usize, summary: &str) -> AgentEdit {
    AgentEdit {
        path: path.to_owned(),
        line,
        added,
        removed,
        summary: summary.to_owned(),
        ts_ms: 0,
    }
}

/// Three agents across `zeile`, `morrow`, and `repot`; the editor follows the one
/// refactoring the config parser, with its freshly edited lines glowing.
fn agent(c: &mut Controller) {
    let id = config_rs(c);
    let root = c.root.display().to_string();
    let sibling = |name: &str| {
        c.root
            .parent()
            .map_or_else(|| name.to_owned(), |p| p.join(name).display().to_string())
    };
    let mut refactor = AgentTask {
        id: "t1".into(),
        project: "zeile".into(),
        project_path: root,
        title: "Refactor config parser".into(),
        agent: "claude".into(),
        status: "running".into(),
        ..AgentTask::default()
    };
    for e in [
        edit("src/config.rs", 2, 1, 0, "Import the error type"),
        edit("src/config.rs", 44, 8, 3, "Return typed parse errors"),
        edit("src/config.rs", 31, 15, 3, "Skip comments in one pass"),
    ] {
        refactor.push_edit(e);
    }
    for line in [
        "Reading src/config.rs (64 lines)",
        "Plan: typed errors, one-pass comment skipping, keep line numbers",
        "Edited parse(): skip blank lines and `#` comments in one pass",
        "Running cargo test -p zeile-config …",
        "41 passed; following edits live",
    ] {
        refactor.push_log(line);
    }
    let mut lowering = AgentTask {
        id: "t2".into(),
        project: "morrow".into(),
        project_path: sibling("morrow"),
        title: "Lower trait objects to vtables".into(),
        agent: "codex".into(),
        status: "waiting".into(),
        active_file: "src/lower/traits.rs".into(),
        active_line: 118,
        ..AgentTask::default()
    };
    lowering.push_edit(edit(
        "src/lower/traits.rs",
        118,
        42,
        9,
        "Emit vtable layout",
    ));
    lowering.push_log("Waiting for review: 3 files changed");
    let mut cache = AgentTask {
        id: "t3".into(),
        project: "repot".into(),
        project_path: sibling("repot"),
        title: "Cache repository scans".into(),
        agent: "claude".into(),
        status: "done".into(),
        active_file: "src/scan.rs".into(),
        active_line: 57,
        ..AgentTask::default()
    };
    cache.push_edit(edit(
        "src/scan.rs",
        57,
        19,
        4,
        "Memoize git status per root",
    ));
    cache.push_log("Done: scans 4.2x faster");
    c.studio.agent = AgentActivitySnapshot {
        follow_enabled: true,
        active_task_id: "t1".into(),
        tasks: vec![refactor, lowering, cache],
    };
    c.update_agent_banner();
    c.studio.banner.buffer = Some(id);
    c.studio.banner.highlighted_lines = (31..38).collect();
    c.goto(37, 0);
    c.note_focus();
    c.studio_changed();
    c.show_sidebar("agent_studio");
    seed_agent_threads(c);
    c.open_agent_studio();
    c.ws.clear_status();
}

/// The available provider types as a scene shows them: no PATH or
/// environment is read, so every snapshot is the same.
pub(crate) fn demo_providers() -> Vec<ProviderStatus> {
    use ProviderLane::{Local, OfficialApiByok, OfficialCli, OpenAcp};
    [
        (
            "claude",
            "Claude Code",
            OfficialCli,
            true,
            "/usr/local/bin/claude",
            "sonnet",
            &["sonnet", "opus", "haiku"][..],
        ),
        (
            "codex",
            "Codex CLI",
            OfficialCli,
            true,
            "/usr/local/bin/codex",
            "",
            &[][..],
        ),
        (
            "gemini",
            "Gemini CLI",
            OfficialCli,
            false,
            "Install Gemini CLI and add it to PATH",
            "",
            &[][..],
        ),
        (
            "opencode",
            "OpenCode",
            OpenAcp,
            true,
            "/usr/local/bin/opencode",
            "",
            &[][..],
        ),
        (
            "pi",
            "Pi",
            OfficialCli,
            true,
            "/usr/local/bin/pi",
            "",
            &[][..],
        ),
        (
            "acp",
            "Custom ACP",
            OpenAcp,
            false,
            "Choose an ACP executable",
            "",
            &[][..],
        ),
        (
            "anthropic-api",
            "Anthropic API",
            OfficialApiByok,
            true,
            "ANTHROPIC_API_KEY is configured",
            "claude-sonnet-5-5",
            &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"][..],
        ),
        (
            "openai-api",
            "OpenAI API",
            OfficialApiByok,
            false,
            "Set OPENAI_API_KEY",
            "",
            &[][..],
        ),
        (
            "gemini-api",
            "Gemini API",
            OfficialApiByok,
            false,
            "Set GEMINI_API_KEY",
            "",
            &[][..],
        ),
        (
            "openrouter",
            "OpenRouter",
            OfficialApiByok,
            false,
            "Set OPENROUTER_API_KEY",
            "",
            &[][..],
        ),
        (
            "ollama",
            "Ollama (Local)",
            Local,
            true,
            "/usr/local/bin/ollama",
            "qwen3-coder",
            &["qwen3-coder", "llama3.3"][..],
        ),
    ]
    .into_iter()
    .map(
        |(id, name, lane, available, detail, model, models)| ProviderStatus {
            id: id.to_owned(),
            name: name.to_owned(),
            lane,
            lane_label: lane.label().to_owned(),
            available,
            detail: detail.to_owned(),
            default_model: model.to_owned(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            compliance_note: String::new(),
        },
    )
    .collect()
}

fn tool(
    id: &str,
    name: &str,
    summary: &str,
    file: Option<&str>,
    status: &str,
    ms: u64,
) -> AgentToolCall {
    AgentToolCall {
        output: String::new(),
        id: id.to_owned(),
        name: name.to_owned(),
        summary: summary.to_owned(),
        file_path: file.map(str::to_owned),
        status: status.to_owned(),
        duration_ms: ms,
    }
}

fn turn(role: &str, text: &str, tool_calls: Vec<AgentToolCall>, ms: u64) -> AgentTurn {
    AgentTurn {
        id: format!("{role}-{}", text.len()),
        role: role.to_owned(),
        text: text.to_owned(),
        tool_calls,
        duration_ms: ms,
        ..AgentTurn::default()
    }
}

/// Five threads across `zeile`, `morrow`, and `repot`: one streaming in an isolated
/// worktree and waiting on an approval, the rest done, idle, or failed.
pub(crate) fn seed_agent_threads(c: &mut Controller) {
    let sibling = |name: &str| {
        c.root
            .parent()
            .map_or_else(|| PathBuf::from(name), |p| p.join(name))
    };
    let now = crate::studio::now_ms();
    let thread = |id: &str,
                  project: PathBuf,
                  title: &str,
                  provider: &str,
                  model: &str,
                  status: ThreadStatus,
                  ago_min: u64| AgentThread {
        id: id.to_owned(),
        project_name: project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        project_path: project,
        title: title.to_owned(),
        provider_id: provider.to_owned(),
        model: model.to_owned(),
        status,
        created_ms: now.saturating_sub(ago_min * 60_000 + 60_000),
        updated_ms: now.saturating_sub(ago_min * 60_000),
        ..AgentThread::default()
    };
    let root = c.root.clone();
    let mut refactor = thread(
        "th-refactor",
        root.clone(),
        "Refactor the config parser",
        "claude",
        "sonnet",
        ThreadStatus::WaitingApproval,
        0,
    );
    refactor.worktree_path = Some(root.join(".zeile-worktrees/refactor-config-parser"));
    refactor.branch = Some("zeile/refactor-config-parser".to_owned());
    refactor.session_id = Some("sess-demo".to_owned());
    refactor.turns = vec![
        turn(
            "user",
            "Return typed parse errors from src/config.rs and skip comments in one pass. Keep line numbers in every error.",
            Vec::new(),
            0,
        ),
        turn(
            "assistant",
            "I read the parser and its tests. Errors now carry a `ParseError { line, kind }`, and blank lines and `#` comments are skipped in the same loop, so line numbers stay exact. Next I want to run the crate's tests",
            vec![
                tool(
                    "c1",
                    "Read",
                    "src/config.rs (64 lines)",
                    Some("src/config.rs"),
                    "done",
                    120,
                ),
                tool(
                    "c2",
                    "Edit",
                    "Return typed parse errors",
                    Some("src/config.rs"),
                    "done",
                    840,
                ),
                tool(
                    "c3",
                    "Write",
                    "New error module",
                    Some("src/error.rs"),
                    "done",
                    310,
                ),
                tool(
                    "c4",
                    "Bash",
                    "cargo test -p zeile-config",
                    None,
                    "pending",
                    0,
                ),
            ],
            0,
        ),
    ];
    refactor.touched_files = vec![
        AgentFileChange {
            path: "src/config.rs".to_owned(),
            added: 15,
            removed: 3,
            summary: "Typed errors, one-pass comments".to_owned(),
        },
        AgentFileChange {
            path: "src/error.rs".to_owned(),
            added: 22,
            removed: 0,
            summary: "ParseError".to_owned(),
        },
    ];
    refactor.pending_approval = Some(AgentApproval {
        id: "ap-1".to_owned(),
        summary: "Run the crate's tests".to_owned(),
        command_or_path: "cargo test -p zeile-config".to_owned(),
        created_ms: now,
    });
    let mut keymaps = thread(
        "th-zed",
        root.clone(),
        "Cover the Zed keymap home with tests",
        "codex",
        "",
        ThreadStatus::Done,
        12,
    );
    keymaps.turns = vec![
        turn("user", "Add tests for the Zed keymap home.", Vec::new(), 0),
        turn(
            "assistant",
            "Added six tests for C-p, C-j, and the modeless resting mode. All pass.",
            vec![tool(
                "z1",
                "Bash",
                "cargo test -p zeile-core zed",
                None,
                "done",
                4_200,
            )],
            38_000,
        ),
    ];
    let mut lowering = thread(
        "th-vtables",
        sibling("morrow"),
        "Lower trait objects to vtables",
        "opencode",
        "",
        ThreadStatus::Working,
        2,
    );
    lowering.worktree_path = Some(sibling("morrow").join(".zeile-worktrees/lower-vtables"));
    lowering.branch = Some("zeile/lower-vtables".to_owned());
    let hotspots = thread(
        "th-hotspots",
        sibling("morrow"),
        "Explain the profiler hotspots",
        "ollama",
        "qwen3-coder",
        ThreadStatus::Idle,
        95,
    );
    let mut cache = thread(
        "th-cache",
        sibling("repot"),
        "Cache repository scans",
        "anthropic-api",
        "claude-sonnet-5-5",
        ThreadStatus::Failed,
        180,
    );
    cache.turns = vec![
        turn("user", "Memoize git status per root.", Vec::new(), 0),
        AgentTurn {
            error: Some("Rate limited by the API; try again in a minute".to_owned()),
            ..turn("assistant", "Looking at src/scan.rs", Vec::new(), 9_000)
        },
    ];
    c.agents.set_providers(demo_providers());
    c.agents.threads = vec![refactor, lowering, keymaps, hotspots, cache];
    c.agents.active = "th-refactor".to_owned();
    c.agents.composer.provider_id = "claude".to_owned();
    c.agents.composer.model = "sonnet".to_owned();
    c.agents.composer.worktree = true;
    c.agents.composer.text = "Then update the docs for the new errors".to_owned();
}

/// One ANSI-colored output line: `(text, [(start, end, color, bold)])`.
fn term_line(text: &str, spans: &[(usize, usize, &str, bool)]) -> TerminalLine {
    TerminalLine {
        text: text.to_owned(),
        spans: spans
            .iter()
            .map(|&(start, end, fg, bold)| AnsiSpan {
                start,
                end,
                fg: fg.to_owned(),
                bold,
            })
            .collect(),
    }
}

/// `cargo test` output with a warning in `src/config.rs:49` and one failing test.
pub(crate) fn sample_cargo_test() -> Vec<TerminalLine> {
    vec![
        term_line("$ cargo test --workspace", &[(0, 1, "green", true)]),
        term_line(
            "   Compiling zeile-config v0.4.0 (crates/zeile-config)",
            &[(3, 12, "green", true)],
        ),
        term_line(
            "warning: unused variable: `unused`",
            &[(0, 7, "yellow", true), (7, 34, "", true)],
        ),
        term_line("  --> src/config.rs:49:9", &[(2, 5, "blue", true)]),
        term_line(
            "   = note: `#[warn(unused_variables)]` on by default",
            &[(3, 4, "blue", true)],
        ),
        term_line(
            "    Finished `test` profile [unoptimized + debuginfo] in 2.41s",
            &[(4, 12, "green", true)],
        ),
        term_line(
            "     Running unittests src/lib.rs",
            &[(5, 12, "green", true)],
        ),
        term_line("running 42 tests", &[]),
        term_line(
            "test config::parses_bools_and_ints ... ok",
            &[(39, 41, "green", false)],
        ),
        term_line(
            "test config::skips_comments ... ok",
            &[(32, 34, "green", false)],
        ),
        term_line(
            "test config::keeps_line_numbers ... FAILED",
            &[(36, 42, "red", true)],
        ),
        term_line(
            "test result: FAILED. 41 passed; 1 failed; finished in 0.08s",
            &[(13, 19, "red", true)],
        ),
    ]
}

/// `config.rs` above the terminal drawer running the tests, with the Morrow terminal
/// panel beside it.
fn terminal(c: &mut Controller) {
    config_rs(c);
    sample_diagnostic_line(c);
    let lines = sample_cargo_test();
    let detected_errors = zeile_services::detect_error_links(&lines);
    // A fixed, home-free cwd keeps the screenshot deterministic on every machine.
    let emitted = u64::try_from(lines.len()).unwrap_or(0);
    let mock = TerminalSnapshot {
        cwd: "~/Projects/zeile".into(),
        shell: "zsh".into(),
        running: false,
        exit_code: Some(101),
        cols: 120,
        rows: 30,
        lines,
        detected_errors,
        total_lines_emitted: emitted,
        first_line_index: 0,
    };
    c.studio.drawer = TerminalDrawer {
        visible: true,
        focused: true,
        input: "cargo test --workspace".into(),
        snapshot: crate::studio::drawer_snapshot(&mock),
    };
    c.studio.terminal_last = Some(mock.clone());
    c.studio.terminal_mock = Some(mock);
    c.goto(48, 8);
    c.note_focus();
    c.studio_changed();
    c.show_sidebar("terminal_panel");
    c.ws.clear_status();
}

/// The warning the scene's `cargo test` prints, as a diagnostic on line 49.
fn sample_diagnostic_line(c: &mut Controller) {
    if let Some(id) = c.source {
        sample_diagnostic(c, id);
    }
}

/// A deterministic year of local activity across four projects and languages.
pub(crate) fn seed_stats(store: &StatsStore, now_ms: i64) {
    const DAY: i64 = 86_400_000;
    let today = now_ms - now_ms.rem_euclid(DAY);
    let projects = [("zeile", 9), ("morrow", 5), ("repot", 3), ("hub", 2)];
    let languages = [("Rust", 10), ("Morrow", 5), ("Markdown", 3), ("TOML", 1)];
    let pick = |table: &[(&'static str, u64)], r: u64| -> &'static str {
        let total: u64 = table.iter().map(|(_, w)| w).sum();
        let mut x = r % total;
        for (name, w) in table {
            if x < *w {
                return name;
            }
            x -= w;
        }
        table[0].0
    };
    let mut seed: u64 = 0x5eed_2026;
    let mut next = move || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed >> 33
    };
    for back in 0..300_i64 {
        let r = next();
        // Weekends and a few gaps stay quiet; the last two weeks are a streak.
        if back > 13 && (r % 7 == 0 || back % 7 == 5) {
            continue;
        }
        let sessions = 2 + (r % 3);
        for s in 0..sessions {
            let hour = [9_i64, 10, 10, 11, 14, 15, 21][usize::try_from((r + s) % 7).unwrap_or(0)];
            let ts = today - back * DAY + hour * 3_600_000;
            let weight = 1 + (13 - back.min(13)).unsigned_abs() / 3;
            let event = ActivityEvent {
                project: pick(&projects, next()).to_owned(),
                language: pick(&languages, next()).to_owned(),
                lines_added: 20 + next() % 90 * weight,
                lines_removed: 4 + next() % 30,
                saves: 3 + next() % 9,
                active_secs: (20 + next() % 35) * 60,
                theme: if back % 9 == 0 {
                    "catppuccin-mocha"
                } else {
                    "tokyo-night"
                }
                .into(),
                keymap: "helix".into(),
            };
            let _ = store.record_event_at(ts, &event);
        }
        for p in 0..(1 + next() % 5) {
            let plugin = ["outline", "git_status", "agent_studio", "wrapped"]
                [usize::try_from(p % 4).unwrap_or(0)];
            let _ = store.record_plugin_run_at(today - back * DAY + 12 * 3_600_000, plugin, 40_000);
        }
    }
}

/// What the Wrapped scene shows instead of its seeded sample year. The PNG export passes
/// these to the headless child through the environment.
#[derive(Debug, Default)]
pub(crate) struct WrappedSource {
    /// The stats database to read.
    pub(crate) stats: Option<PathBuf>,
    /// `week`, `month`, `quarter`, `year`, or `all`.
    pub(crate) period: Option<String>,
    /// Theme id.
    pub(crate) theme: Option<String>,
}

impl WrappedSource {
    fn from_env() -> Self {
        Self {
            stats: std::env::var_os(WRAPPED_STATS_ENV).map(PathBuf::from),
            period: std::env::var(WRAPPED_PERIOD_ENV).ok(),
            theme: std::env::var(WRAPPED_THEME_ENV).ok(),
        }
    }
}

/// Applies the Wrapped scene for `source`.
#[cfg(test)]
pub(crate) fn apply_wrapped(c: &mut Controller, source: &WrappedSource) {
    reset(c);
    wrapped(c, source);
}

/// Zeile Wrapped as a full canvas. A snapshot shows a seeded year; the PNG export runs this
/// same scene in a headless child and points it at the live stats, period, and theme.
fn wrapped(c: &mut Controller, source: &WrappedSource) {
    config_rs(c);
    c.note_focus();
    let live = source
        .stats
        .as_deref()
        .filter(|p| p.is_file())
        .and_then(|p| StatsStore::open(p).ok());
    if let Some(store) = live {
        store.set_utc_offset_secs(crate::studio::local_utc_offset_secs());
        c.studio.stats = Some(store);
    } else if let Some(store) = &c.studio.stats {
        let now = i64::try_from(crate::studio::now_ms()).unwrap_or(0);
        seed_stats(store, now);
    }
    c.studio.invalidate_stats();
    c.studio_changed();
    if let Some(theme) = &source.theme {
        let _ = c.set_theme(theme);
    }
    c.show_sidebar("wrapped");
    // The plugin ignores a period it does not know, so the year stays the fallback.
    c.plugin_action("wrapped", Action::new("wrap:period:year"));
    if let Some(period) = &source.period {
        c.plugin_action("wrapped", Action::new(format!("wrap:period:{period}")));
    }
    c.ws.clear_status();
}

/// Compare two offline attempts at the same task.
fn compare(c: &mut Controller) {
    use zeile_ui_rune::AgentStudioCmd;
    seed_agent_threads(c);
    let mut other = c.agents.threads[0].clone();
    other.status = ThreadStatus::Done;
    other.pending_approval = None;
    other.session_id = None;
    other.branch = Some("zeile/parser-tests".into());
    other.worktree_path = Some(c.root.join(".zeile-worktrees/parser-tests"));
    other.id = "th-parser-tests".to_owned();
    other.title = "Keep parser errors local".to_owned();
    other.provider_id = "codex".to_owned();
    other.model = "gpt-5.4".to_owned();
    other.turns = vec![
        c.agents.threads[0].turns[0].clone(),
        turn(
            "assistant",
            "I kept ParseError next to the parser and added regression tests for blank lines, comments and invalid keys. All 18 tests passed.",
            vec![tool(
                "test-parser",
                "Bash",
                "cargo test -p zeile-config",
                None,
                "done",
                960,
            )],
            0,
        ),
    ];
    other.touched_files = vec![
        AgentFileChange {
            path: "src/config.rs".into(),
            added: 21,
            removed: 5,
            summary: "Inline ParseError".into(),
        },
        AgentFileChange {
            path: "tests/parser.rs".into(),
            added: 36,
            removed: 0,
            summary: "Regression tests".into(),
        },
    ];
    c.agents.threads.insert(1, other);
    c.open_agent_studio();
    c.agent_command(AgentStudioCmd::ToggleCompare);
    c.agent_command(AgentStudioCmd::CompareWith("th-parser-tests".into()));
}
