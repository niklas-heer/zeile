//! Session persistence and the capability lockfile location.
//!
//! A session remembers the open files, the active file, the split layout with its focused
//! pane, and each pane's view (selections as line and character column, projection, and
//! scroll line) in `$XDG_DATA_HOME/zeile/session-<hash>.json`, one file per workspace
//! root. Headless renders (`--snap`, `--scene`) never read or write it.
//!
//! Only file-backed text buffers that exist on disk are remembered, and only by path and
//! position: buffer text, scratch buffers, generated and plugin panels, and anything else
//! virtual never reach the session file. The richer fields are optional and parsed
//! leniently, so sessions written by older builds still restore (by cursor line) and
//! older builds still read the files and cursor lines of newer sessions.

use std::io;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use zeile_core::{
    BufferId, BufferKind, ByteOffset, DocumentText, LanguageId, LineIdx, Mode, Pane, PaneId,
    ProjectionKind, SelectionRange, SelectionSet, SplitAxis, SplitNode, Workspace,
};
use zeile_plugin_host::CapabilityLockfile;

/// Bumped when the session format changes incompatibly. Optional, additive fields (the
/// layout and per-pane views) keep the version so older builds can still read the files.
const SESSION_VERSION: u32 = 1;

/// The most panes a restored layout rebuilds; further panes are dropped.
const MAX_PANES: usize = 64;
/// The most selections a restored pane keeps (the primary is always kept).
const MAX_SELECTIONS: usize = 256;

/// One open file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionFile {
    pub path: PathBuf,
    /// Zero-based line of the primary cursor. Kept next to `view` so older builds, and
    /// sessions written by them, still restore the line.
    pub cursor_line: usize,
    /// The file's view in the pane that showed it (the focused pane when it did).
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub view: Option<SessionView>,
}

/// A position as zero-based line and column in Unicode scalar values (chars) from the
/// line start. Unlike a byte column it never lands inside a UTF-8 sequence, and restore
/// clamps it to the line and snaps it to a grapheme boundary when the file changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPos {
    pub line: usize,
    pub col: usize,
}

/// One selection range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRange {
    pub anchor: SessionPos,
    pub head: SessionPos,
}

/// How one pane showed its file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionView {
    #[serde(default)]
    pub selections: Vec<SessionRange>,
    /// Index of the primary range in `selections`.
    #[serde(default)]
    pub primary: usize,
    /// Omitted or unknown (from a newer build) means the language's default.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub projection: Option<ProjectionKind>,
    /// The top source line. Rune restores this for fixed-height rows.
    #[serde(default)]
    pub scroll_top_line: usize,
}

/// One pane of a saved layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionPane {
    pub path: PathBuf,
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub view: Option<SessionView>,
    /// True for the pane that had focus.
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
}

/// The saved split layout. Only panes showing saved files are kept; a split that lost a
/// side is replaced by the other side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionNode {
    Pane(SessionPane),
    Split {
        axis: SplitAxis,
        /// The share of the area `first` receives.
        ratio: f32,
        first: Box<SessionNode>,
        second: Box<SessionNode>,
    },
}

/// What `zeile` restores when started without arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    /// The workspace root the files belong to.
    pub root: PathBuf,
    pub files: Vec<SessionFile>,
    /// The file shown in the focused pane.
    pub active: Option<PathBuf>,
    /// The theme picked interactively (theme picker or `:theme`); a `config.mr` reload
    /// clears it so the config wins again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The keymap home picked interactively (keymap picker, palette, or `:keymap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap: Option<String>,
    /// The split layout and focus. Missing in sessions from older builds, and dropped
    /// (not the whole session) when it does not parse.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub layout: Option<SessionNode>,
}

impl Session {
    /// The saved files of `ws` with their views, and the layout of the panes showing them.
    #[must_use]
    pub fn capture(ws: &Workspace, root: &Path, active: Option<&Path>) -> Self {
        let mut files = Vec::new();
        for (id, buffer) in ws.buffers() {
            let Some((path, doc_text)) = saved_path(buffer) else {
                continue;
            };
            let pane = Some(ws.active_pane())
                .filter(|p| p.buffer_id == id)
                .or_else(|| ws.panes().find(|p| p.buffer_id == id));
            let cursor = pane.map_or(ByteOffset(0), |p| p.selections.primary().cursor(doc_text));
            files.push(SessionFile {
                path,
                cursor_line: doc_text.byte_to_line(cursor).0,
                view: pane.map(|p| capture_view(doc_text, p)),
            });
        }
        Self {
            version: SESSION_VERSION,
            root: absolute(root),
            files,
            active: active.map(absolute).filter(|p| p.to_str().is_some()),
            theme: None,
            keymap: None,
            layout: capture_node(ws, ws.layout().root()),
        }
    }

    /// Reads a session; `None` when missing, unreadable, or from another format version.
    #[must_use]
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let session: Self = serde_json::from_str(&text).ok()?;
        (session.version == SESSION_VERSION).then_some(session)
    }

    /// Writes the session atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// The files that still exist, in order.
    #[must_use]
    pub fn existing_files(&self) -> Vec<&SessionFile> {
        self.files.iter().filter(|f| f.path.is_file()).collect()
    }
}

/// The absolute path of a file-backed text buffer whose file exists, when it can be
/// written to the session (JSON paths must be UTF-8).
fn saved_path(buffer: &BufferKind) -> Option<(PathBuf, &DocumentText)> {
    let BufferKind::Text(doc) = buffer else {
        return None;
    };
    let path = absolute(doc.path()?);
    (path.is_file() && path.to_str().is_some()).then_some((path, doc.text()))
}

fn capture_view(text: &DocumentText, pane: &Pane) -> SessionView {
    let primary = pane.selections.primary_index();
    let skip = primary.saturating_sub(MAX_SELECTIONS - 1);
    SessionView {
        selections: pane
            .selections
            .ranges()
            .iter()
            .skip(skip)
            .take(MAX_SELECTIONS)
            .map(|r| SessionRange {
                anchor: to_pos(text, r.anchor),
                head: to_pos(text, r.head),
            })
            .collect(),
        primary: primary - skip,
        projection: Some(pane.projection),
        scroll_top_line: pane.scroll_top_line,
    }
}

fn capture_node(ws: &Workspace, node: &SplitNode) -> Option<SessionNode> {
    match node {
        SplitNode::Leaf(id) => {
            let pane = ws.pane(*id)?;
            let buffer = ws.buffer(pane.buffer_id)?;
            let (path, text) = saved_path(buffer)?;
            Some(SessionNode::Pane(SessionPane {
                path,
                view: Some(capture_view(text, pane)),
                focused: *id == ws.active_pane_id(),
            }))
        }
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => match (capture_node(ws, first), capture_node(ws, second)) {
            (Some(first), Some(second)) => Some(SessionNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (one, other) => one.or(other),
        },
    }
}

/// `offset` as line and char column.
#[must_use]
pub fn to_pos(text: &DocumentText, offset: ByteOffset) -> SessionPos {
    let offset = text.snap(offset);
    let line = text.byte_to_line(offset);
    let start = text.line_start_byte(line);
    SessionPos {
        line: line.0,
        col: text.slice_str(start, offset).chars().count(),
    }
}

/// The byte offset of `pos` in `text`: the line is clamped to the text, the column to
/// the line's content, and a column inside a grapheme cluster moves to its start.
#[must_use]
pub fn from_pos(text: &DocumentText, pos: SessionPos) -> ByteOffset {
    let line = LineIdx(pos.line.min(text.last_line().0));
    let start = text.line_start_byte(line);
    let end = text.line_end_byte(line);
    let bytes: usize = text
        .slice_str(start, end)
        .chars()
        .take(pos.col)
        .map(char::len_utf8)
        .sum();
    let at = ByteOffset(start.0 + bytes);
    if at >= end {
        return end;
    }
    text.prev_grapheme(text.next_grapheme(at)).max(start)
}

/// Moves the active pane's cursor to the start of `line`, clamped to the buffer.
pub fn set_cursor_line(ws: &mut Workspace, line: usize) {
    let Some(text) = ws.active_document().map(|d| d.text().clone()) else {
        return;
    };
    let line = line.min(text.line_count().saturating_sub(1));
    let start = text.line_start_byte(LineIdx(line));
    ws.set_selections(SelectionSet::from_range(
        SelectionRange::point(start).min_width_1(&text),
    ));
}

/// Restores `file`'s view (or, from older sessions, its cursor line) in the active pane.
pub fn restore_file_view(ws: &mut Workspace, file: &SessionFile) {
    match &file.view {
        Some(view) => apply_view(ws, ws.active_pane_id(), view),
        None => set_cursor_line(ws, file.cursor_line),
    }
}

/// Applies `view` to `pane`: its selections (clamped and snapped to the current text),
/// a projection the buffer's language supports, and its scroll line.
pub fn apply_view(ws: &mut Workspace, pane: PaneId, view: &SessionView) {
    let Some(buffer) = ws.pane(pane).map(|p| p.buffer_id) else {
        return;
    };
    let Some(doc) = ws.buffer(buffer).and_then(BufferKind::as_text_document) else {
        return;
    };
    let text = doc.text().clone();
    let language = doc.language();
    let block = ws.mode() != Mode::Insert;
    let primary = view.primary.min(view.selections.len().saturating_sub(1));
    // Keep the primary even when the list is cut short.
    let skip = primary.saturating_sub(MAX_SELECTIONS - 1);
    let ranges: Vec<SelectionRange> = view
        .selections
        .iter()
        .skip(skip)
        .take(MAX_SELECTIONS)
        .map(|r| {
            let range = SelectionRange::new(from_pos(&text, r.anchor), from_pos(&text, r.head));
            if block {
                range.min_width_1(&text)
            } else {
                range
            }
        })
        .collect();
    let selections = SelectionSet::from_ranges(ranges, primary - skip);
    let projection = view.projection.filter(|p| projection_fits(*p, language));
    let Some(p) = ws.pane_mut(pane) else {
        return;
    };
    if let Some(selections) = selections {
        p.selections = selections;
    }
    if let Some(projection) = projection {
        p.projection = projection;
    }
    p.scroll_top_line = view.scroll_top_line.min(text.last_line().0);
}

/// Rich projections need their language; source projections fit every buffer.
fn projection_fits(projection: ProjectionKind, language: LanguageId) -> bool {
    match projection {
        ProjectionKind::MarkdownRich => language == LanguageId::Markdown,
        ProjectionKind::OrgRich => language == LanguageId::Org,
        ProjectionKind::Code | ProjectionKind::RawSource => true,
    }
}

/// A saved layout pruned to the files `resolve` opened.
enum Plan<'a> {
    Pane(BufferId, &'a SessionPane),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<Plan<'a>>,
        second: Box<Plan<'a>>,
    },
}

fn plan<'a>(
    node: &'a SessionNode,
    resolve: &mut impl FnMut(&Path) -> Option<BufferId>,
    budget: &mut usize,
) -> Option<Plan<'a>> {
    match node {
        SessionNode::Pane(pane) => {
            if *budget == 0 {
                return None;
            }
            let id = resolve(&pane.path)?;
            *budget -= 1;
            Some(Plan::Pane(id, pane))
        }
        SessionNode::Split {
            axis,
            ratio,
            first,
            second,
        } => match (plan(first, resolve, budget), plan(second, resolve, budget)) {
            (Some(first), Some(second)) => Some(Plan::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (one, other) => one.or(other),
        },
    }
}

/// Builds `plan` in `pane`, collecting `(pane, saved pane)` in layout order.
fn build<'a>(
    ws: &mut Workspace,
    pane: PaneId,
    plan: Plan<'a>,
    out: &mut Vec<(PaneId, &'a SessionPane)>,
) {
    match plan {
        Plan::Pane(buffer, saved) => {
            ws.focus_pane(pane);
            ws.show_buffer(buffer);
            if let Some(view) = &saved.view {
                apply_view(ws, pane, view);
            }
            out.push((pane, saved));
        }
        Plan::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let Some(other) = ws.split_pane(pane, axis, ratio) else {
                build(ws, pane, *first, out);
                return;
            };
            build(ws, pane, *first, out);
            build(ws, other, *second, out);
        }
    }
}

/// Rebuilds `layout` in a single-pane workspace and focuses the saved focused pane, or
/// the pane showing `active`, or the first pane. `resolve` maps a saved path to its open
/// buffer; panes whose file did not open are dropped and their splits collapse. Returns
/// the focused pane, or `None` (leaving `ws` unchanged) when the workspace already has
/// splits or no saved pane could be shown.
pub fn restore_layout(
    ws: &mut Workspace,
    layout: &SessionNode,
    active: Option<&Path>,
    mut resolve: impl FnMut(&Path) -> Option<BufferId>,
) -> Option<PaneId> {
    if ws.layout().panes().len() != 1 {
        return None;
    }
    let mut budget = MAX_PANES;
    let plan = plan(layout, &mut resolve, &mut budget)?;
    let root = ws.active_pane_id();
    let mut panes = Vec::new();
    build(ws, root, plan, &mut panes);
    let focus = panes
        .iter()
        .find(|(_, saved)| saved.focused)
        .or_else(|| {
            panes
                .iter()
                .find(|(_, saved)| Some(saved.path.as_path()) == active)
        })
        .or_else(|| panes.first())
        .map(|(id, _)| *id)?;
    ws.focus_pane(focus);
    Some(focus)
}

/// True when `a` and `b` name the same file (equal, or equal once canonicalized).
#[must_use]
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// Parses an optional field, turning a value this build does not understand into `None`
/// instead of rejecting the whole session.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `$XDG_DATA_HOME/zeile/session-<hash>.json` (or the platform equivalent), keyed by the
/// canonical workspace root so each project keeps its own session.
#[must_use]
pub fn default_session_path(root: &Path) -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("zeile").join(session_file_name(root)))
}

/// `session-<16 hex digits>.json`: a stable FNV-1a hash of the canonical root path.
#[must_use]
pub fn session_file_name(root: &Path) -> String {
    let canonical = absolute(root);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("session-{hash:016x}.json")
}

/// `$XDG_CONFIG_HOME/zeile/capabilities.json` (or the platform equivalent).
#[must_use]
pub fn default_lockfile_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("zeile").join("capabilities.json"))
}

/// `$XDG_CONFIG_HOME/zeile/plugins`, where user plugins named in `config.mr` live.
#[must_use]
pub fn user_plugin_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("zeile").join("plugins"))
}

/// Loads the capability lockfile at `path` (a fresh one when missing or unreadable) and
/// approves the embedded first-party plugins. Returns the lockfile and whether it was
/// created now, so the caller can persist it on first launch.
#[must_use]
pub fn load_lockfile(path: Option<&Path>) -> (CapabilityLockfile, bool) {
    let existing = path
        .filter(|p| p.is_file())
        .and_then(|p| CapabilityLockfile::load(p).ok());
    let created = existing.is_none();
    let mut lockfile = existing.unwrap_or_default();
    // Built-ins ship inside the binary; approving them on every launch keeps their entry
    // current when an upgrade changes their source hash.
    lockfile.approve_builtins();
    (lockfile, created)
}

fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|d| d.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_foreign_sessions_load_as_none() {
        let dir = crate::test_dir("session-missing");
        assert!(Session::load(&dir.join("nope.json")).is_none());
        let path = dir.join("old.json");
        std::fs::write(
            &path,
            r#"{"version":99,"root":"/","files":[],"active":null}"#,
        )
        .unwrap();
        assert!(Session::load(&path).is_none());
    }

    #[test]
    fn sessions_without_theme_or_keymap_still_load() {
        let dir = crate::test_dir("session-compat");
        let path = dir.join("v1.json");
        std::fs::write(
            &path,
            r#"{"version":1,"root":"/","files":[],"active":null}"#,
        )
        .unwrap();
        let session = Session::load(&path).expect("a v1 session without preferences loads");
        assert_eq!(session.theme, None);
        assert_eq!(session.keymap, None);
        assert_eq!(session.layout, None);
    }

    /// A temp root holding `files`, canonicalized (macOS temp dirs sit behind a symlink).
    fn root_with(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = crate::test_dir(name).canonicalize().unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        dir
    }

    fn select(ws: &mut Workspace, pane: PaneId, ranges: &[(usize, usize)], primary: usize) {
        let ranges = ranges
            .iter()
            .map(|&(a, h)| SelectionRange::new(ByteOffset(a), ByteOffset(h)))
            .collect();
        ws.pane_mut(pane).unwrap().selections = SelectionSet::from_ranges(ranges, primary).unwrap();
    }

    fn path_of(ws: &Workspace, pane: PaneId) -> PathBuf {
        let buffer = ws.pane(pane).unwrap().buffer_id;
        let doc = ws.buffer(buffer).unwrap().as_text_document().unwrap();
        doc.path().unwrap().to_path_buf()
    }

    /// Opens the session's existing files in a fresh workspace and rebuilds its layout.
    fn reopen(session: &Session) -> (Workspace, Option<PaneId>) {
        let mut ws = Workspace::new();
        let mut opened = Vec::new();
        for f in session.existing_files() {
            let id = ws.open_file(&f.path).unwrap();
            restore_file_view(&mut ws, f);
            opened.push((f.path.clone(), id));
        }
        let focus = session.layout.as_ref().and_then(|layout| {
            restore_layout(&mut ws, layout, session.active.as_deref(), |p| {
                opened
                    .iter()
                    .find(|(q, _)| same_file(q, p))
                    .map(|(_, id)| *id)
            })
        });
        (ws, focus)
    }

    #[test]
    fn legacy_sessions_restore_the_cursor_line() {
        let root = root_with("session-legacy", &[("a.rs", "one\ntwo\nthree\n")]);
        let json = serde_json::json!({
            "version": 1,
            "root": root,
            "files": [{"path": root.join("a.rs"), "cursor_line": 2}],
            "active": root.join("a.rs"),
        });
        let path = root.join("session.json");
        std::fs::write(&path, json.to_string()).unwrap();
        let session = Session::load(&path).expect("legacy session loads");
        assert_eq!(session.files[0].view, None);
        let (ws, focus) = reopen(&session);
        assert_eq!(focus, None, "no layout to rebuild");
        let text = ws.active_document().unwrap().text();
        assert_eq!(
            text.byte_to_line(ws.selections().primary().cursor(text)).0,
            2
        );
    }

    #[test]
    fn unknown_or_malformed_rich_fields_drop_alone() {
        let dir = crate::test_dir("session-lenient");
        let path = dir.join("s.json");
        std::fs::write(
            &path,
            r#"{"version":1,"root":"/","active":null,
                "files":[{"path":"/a.rs","cursor_line":3,
                          "view":{"selections":[],"projection":"Hologram","scroll_top_line":4}},
                         {"path":"/b.rs","cursor_line":1,"view":"garbage"}],
                "layout":{"kind":"tabs","panes":[]}}"#,
        )
        .unwrap();
        let session = Session::load(&path).expect("the session survives bad optional fields");
        assert_eq!(session.layout, None);
        assert_eq!(session.files[0].cursor_line, 3);
        let view = session.files[0]
            .view
            .as_ref()
            .expect("the view keeps known fields");
        assert_eq!(
            view.projection, None,
            "an unknown projection means the default"
        );
        assert_eq!(view.scroll_top_line, 4);
        assert_eq!(session.files[1].view, None);
    }

    #[test]
    fn positions_round_trip_through_unicode_lines() {
        let text = DocumentText::from("aé🙂\r\nx👩\u{200d}👩\u{200d}👧y e\u{301}z\n世界\n");
        let mut at = ByteOffset(0);
        loop {
            let pos = to_pos(&text, at);
            assert_eq!(from_pos(&text, pos), at, "{at:?} -> {pos:?}");
            if at.0 >= text.len_bytes() {
                break;
            }
            at = text.next_grapheme(at);
        }
        // `🙂` is the third char of line 0, whatever its byte width.
        assert_eq!(to_pos(&text, ByteOffset(3)), SessionPos { line: 0, col: 2 });
    }

    #[test]
    fn positions_clamp_and_snap_when_the_file_changed() {
        let text = DocumentText::from("ab\nx👩\u{200d}👧y\n");
        // Inside the ZWJ family cluster: back to the cluster's start.
        assert_eq!(
            from_pos(&text, SessionPos { line: 1, col: 3 }),
            ByteOffset(4)
        );
        // Past the line's end: the line end, before the break.
        assert_eq!(
            from_pos(&text, SessionPos { line: 0, col: 99 }),
            ByteOffset(2)
        );
        // Past the last line: the last line.
        let last = text.line_start_byte(text.last_line());
        assert_eq!(from_pos(&text, SessionPos { line: 99, col: 0 }), last);
    }

    #[test]
    fn splits_focus_selections_projection_and_scroll_round_trip() {
        let root = root_with(
            "session-layout",
            &[
                ("main.rs", "fn main() {\n    println!(\"hi\");\n}\n"),
                ("naïve 日本.md", "# Tïtle 🙂\n\nbody text\nmore\n"),
            ],
        );
        let (rs, md) = (root.join("main.rs"), root.join("naïve 日本.md"));
        let mut ws = Workspace::new();
        let left = ws.active_pane_id();
        ws.open_file(&rs).unwrap();
        select(&mut ws, left, &[(3, 7), (16, 23)], 1);
        let right = ws.split_pane(left, SplitAxis::Vertical, 0.3).unwrap();
        ws.focus_pane(right);
        ws.open_file(&md).unwrap();
        // Anchor in `body`, head on `🙂`: a backward selection across lines.
        select(&mut ws, right, &[(18, 9)], 0);
        ws.pane_mut(right).unwrap().projection = ProjectionKind::RawSource;
        ws.pane_mut(right).unwrap().scroll_top_line = 2;
        let below = ws.split_pane(right, SplitAxis::Horizontal, 0.6).unwrap();
        select(&mut ws, below, &[(0, 1)], 0);
        ws.pane_mut(below).unwrap().projection = ProjectionKind::MarkdownRich;
        ws.focus_pane(right);

        let session = Session::capture(&ws, &root, Some(&md));
        let path = root.join("state/session.json");
        session.save(&path).unwrap();
        let loaded = Session::load(&path).unwrap();
        assert_eq!(loaded, session);

        let (restored, focus) = reopen(&loaded);
        let panes = restored.layout().panes();
        assert_eq!(panes.len(), 3);
        assert_eq!(focus, Some(restored.active_pane_id()));
        assert_eq!(
            restored.active_pane_id(),
            panes[1],
            "the focused pane comes back"
        );
        assert_eq!(path_of(&restored, panes[0]), rs);
        assert_eq!(path_of(&restored, panes[1]), md);
        assert_eq!(path_of(&restored, panes[2]), md);
        let SplitNode::Split {
            axis,
            ratio,
            second,
            ..
        } = restored.layout().root()
        else {
            panic!("a split root");
        };
        assert_eq!((*axis, *ratio), (SplitAxis::Vertical, 0.3));
        assert!(matches!(
            **second,
            SplitNode::Split { axis: SplitAxis::Horizontal, ratio, .. } if ratio == 0.6
        ));
        for (old, new) in [(left, panes[0]), (right, panes[1]), (below, panes[2])] {
            let (old, new) = (ws.pane(old).unwrap(), restored.pane(new).unwrap());
            assert_eq!(new.selections, old.selections);
            assert_eq!(new.projection, old.projection);
            assert_eq!(new.scroll_top_line, old.scroll_top_line);
        }
        assert_eq!(
            restored.pane(panes[1]).unwrap().projection,
            ProjectionKind::RawSource
        );
        assert_eq!(
            restored.pane(panes[2]).unwrap().projection,
            ProjectionKind::MarkdownRich
        );
    }

    #[test]
    fn missing_files_drop_their_panes_and_focus_falls_back() {
        let root = root_with(
            "session-missing-file",
            &[("a.rs", "a\n"), ("b.rs", "b\nb\n")],
        );
        let (a, b) = (root.join("a.rs"), root.join("b.rs"));
        let mut ws = Workspace::new();
        let first = ws.active_pane_id();
        ws.open_file(&a).unwrap();
        let second = ws.split_pane(first, SplitAxis::Vertical, 0.5).unwrap();
        ws.focus_pane(second);
        ws.open_file(&b).unwrap();
        select(&mut ws, second, &[(2, 3)], 0);
        let session = Session::capture(&ws, &root, Some(&b));
        // The focused file moves away before the next start.
        std::fs::rename(&b, root.join("moved.rs")).unwrap();
        let (restored, focus) = reopen(&session);
        assert_eq!(restored.layout().panes().len(), 1, "the split collapses");
        assert_eq!(focus, Some(restored.active_pane_id()));
        assert_eq!(path_of(&restored, restored.active_pane_id()), a);
        assert_eq!(restored.buffers().count(), 2, "a.rs and the start scratch");
    }

    #[test]
    fn layouts_only_rebuild_in_a_single_pane() {
        let root = root_with("session-busy", &[("a.rs", "a\n")]);
        let mut ws = Workspace::new();
        ws.open_file(root.join("a.rs")).unwrap();
        let session = Session::capture(&ws, &root, None);
        let layout = session.layout.as_ref().unwrap();
        let mut busy = Workspace::new();
        let id = busy.open_file(root.join("a.rs")).unwrap();
        busy.split_pane(busy.active_pane_id(), SplitAxis::Vertical, 0.5);
        let before = busy.layout().clone();
        assert_eq!(restore_layout(&mut busy, layout, None, |_| Some(id)), None);
        assert_eq!(busy.layout(), &before);
    }

    #[test]
    fn rich_projections_need_their_language() {
        let root = root_with("session-projection", &[("a.rs", "fn a() {}\n")]);
        let mut ws = Workspace::new();
        ws.open_file(root.join("a.rs")).unwrap();
        let mut session = Session::capture(&ws, &root, None);
        let Some(SessionNode::Pane(pane)) = session.layout.as_mut() else {
            panic!("one pane");
        };
        pane.view.as_mut().unwrap().projection = Some(ProjectionKind::MarkdownRich);
        let (restored, _) = reopen(&session);
        assert_eq!(restored.active_pane().projection, ProjectionKind::Code);
    }

    #[test]
    fn unsaved_scratch_and_virtual_buffers_stay_out() {
        let root = root_with("session-virtual", &[("saved.rs", "x\n")]);
        let mut ws = Workspace::new();
        ws.open_file(root.join("saved.rs")).unwrap();
        // A path that was never written (a new note), a scratch buffer, and a split on it.
        ws.open_file(root.join("unsaved.md")).unwrap();
        let scratch_pane = ws
            .split_pane(ws.active_pane_id(), SplitAxis::Vertical, 0.5)
            .unwrap();
        ws.focus_pane(scratch_pane);
        ws.open_scratch("welcome.md", "secret scratch text", LanguageId::Markdown);
        let session = Session::capture(&ws, &root, None);
        let paths: Vec<_> = session.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(paths, vec![root.join("saved.rs")]);
        assert_eq!(session.layout, None, "no pane shows a saved file");
        let json = serde_json::to_string(&session).unwrap();
        assert!(
            !json.contains("secret") && !json.contains("unsaved"),
            "{json}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_skipped_so_the_session_still_saves() {
        use std::os::unix::ffi::OsStrExt;
        let root = root_with("session-bytes", &[("ok.rs", "ok\n")]);
        let odd = root.join(std::ffi::OsStr::from_bytes(b"bad-\xff.rs"));
        if std::fs::write(&odd, "x\n").is_err() {
            return; // The file system rejects non-UTF-8 names.
        }
        let mut ws = Workspace::new();
        ws.open_file(root.join("ok.rs")).unwrap();
        ws.open_file(&odd).unwrap();
        let session = Session::capture(&ws, &root, Some(&odd));
        assert_eq!(session.files.len(), 1);
        assert_eq!(session.active, None);
        session
            .save(&root.join("s.json"))
            .expect("saves without the odd path");
    }

    #[test]
    fn the_controller_restores_layout_and_focus() {
        use crate::controller::{Controller, ControllerOptions};
        let root = root_with(
            "session-controller",
            &[("a.rs", "a\nb\nc\n"), ("b.md", "# b\n")],
        );
        let session_path = root.join("state/session.json");
        let opts = || ControllerOptions {
            session_path: Some(session_path.clone()),
            ..ControllerOptions::isolated(&root)
        };
        let mut c = Controller::new(opts());
        c.open_path(&root.join("a.rs")).unwrap();
        let left = c.ws.active_pane_id();
        select(&mut c.ws, left, &[(4, 5)], 0);
        let right = c.ws.split_pane(left, SplitAxis::Vertical, 0.4).unwrap();
        c.ws.focus_pane(right);
        c.open_path(&root.join("b.md")).unwrap();
        c.ws.focus_pane(left);
        c.save_session();

        let mut restored = Controller::new(opts());
        assert_eq!(restored.restore_session(), 2);
        let panes = restored.ws.layout().panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(restored.ws.active_pane_id(), panes[0]);
        assert_eq!(path_of(&restored.ws, panes[0]), root.join("a.rs"));
        assert_eq!(path_of(&restored.ws, panes[1]), root.join("b.md"));
        assert_eq!(
            restored.ws.active_pane().selections,
            c.ws.pane(left).unwrap().selections
        );
        assert_eq!(
            restored.ws.buffers().count(),
            2,
            "the start scratch is gone"
        );
    }
}
