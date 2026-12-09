//! Sample content: the welcome workspace, headless `--scene` setups, and `:stress`.
//!
//! Scenes compute syntax highlights, symbols, and git data synchronously and switch the
//! controller offline, so a snapshot shows the same frame every run.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

use zeile_core::{
    BufferId, ByteOffset, CommandId, KeyInput, LanguageId, LineIdx, LogicalKey, ProjectionKind,
    SelectionRange, SelectionSet, Workspace,
};
use zeile_protocol::{Action, GitDiff, GitFileStatus, GitStatusEntry};
use zeile_services::{
    ActivityEvent, AgentActivitySnapshot, AgentEdit, AgentTask, AnsiSpan, LspDiagnosticItem,
    StatsStore, SyntaxEngine, TerminalLine, TerminalSnapshot, compute_gutter_diff,
};
use zeile_ui_rune::TerminalDrawer;

use crate::controller::Controller;
use crate::convert;

/// Scene names accepted by `--scene`.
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
];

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
        "terminal" => terminal(c),
        "wrapped" => wrapped(c),
        other => c.ws.set_status(
            zeile_core::Severity::Error,
            format!(
                "unknown scene `{other}` (expected one of {})",
                SCENES.join(", ")
            ),
        ),
    }
}

/// Clears the workspace and stops background updates.
fn reset(c: &mut Controller) {
    c.offline = true;
    c.ws = Workspace::new();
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
    c.fold_cycle.clear();
    c.vault_disk = zeile_services::VaultGraph::default();
    c.agenda_disk.clear();
    c.knowledge_rev += 1;
    c.studio.reset_for_scene();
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
    let Some(doc) = c.text_doc(id) else {
        return id;
    };
    let doc_text = doc.text().clone();
    let mut engine = SyntaxEngine::new();
    engine.parse(id, language, doc.revision(), &doc_text);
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
    id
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

fn code(c: &mut Controller) {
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
    c.show_sidebar("outline");
    c.note_focus();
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

fn palette(c: &mut Controller) {
    code(c);
    c.sidebar.clear();
    c.sidebar_plugin = None;
    // `space` opens the pending-key infobox; the palette overlays the editor.
    let _ = c.ws.handle_key(KeyInput::char(' '));
    c.open_command_palette();
    for ch in "open".chars() {
        let _ = c.overlay_key(KeyInput::char(ch));
    }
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

/// Split view (Rust left, rich Markdown right) under the live theme picker, previewing
/// Catppuccin Mocha across the whole workspace.
fn themes(c: &mut Controller) {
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
    select(&mut c.ws, "fn parse_line");
    c.ws.execute_command(CommandId::SplitVertical);
    let md_lines = SAMPLE_MARKDOWN.lines().count() + 1;
    open_highlighted(
        c,
        SceneBuffer::Scratch("welcome.md"),
        SAMPLE_MARKDOWN,
        LanguageId::Markdown,
        0..md_lines,
    );
    c.ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
    c.ws.execute_command(CommandId::FocusLeft);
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
/// the inspector open on its Plugins tab.
fn inspector(c: &mut Controller) {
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
    c.open_inspector(Some(crate::inspector::InspectorTab::Plugins));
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
    c.ws.clear_status();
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

/// Zeile Wrapped for the year beside clean Rust code.
fn wrapped(c: &mut Controller) {
    config_rs(c);
    c.note_focus();
    if let Some(store) = &c.studio.stats {
        let now = i64::try_from(crate::studio::now_ms()).unwrap_or(0);
        seed_stats(store, now);
    }
    c.studio.invalidate_stats();
    c.studio_changed();
    c.show_sidebar("wrapped");
    c.plugin_action("wrapped", Action::new("wrap:period:year"));
    c.ws.clear_status();
}
