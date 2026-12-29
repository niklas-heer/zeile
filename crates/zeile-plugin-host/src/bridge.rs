//! The host side of the `editor.*` extern boundary.
//!
//! - [`HostDataProvider`]: the read-only editor state a plugin run sees. [`HostSnapshot`] is
//!   a ready-made, pinned implementation; the app may implement the trait directly over its
//!   live workspace instead.
//! - [`BufferReadView`]: line access without copying a whole buffer, implemented for
//!   `Vec<String>`, `[String]`, and [`zeile_core::DocumentText`].
//! - [`QueuedWrite`]: every write extern, captured during a run and committed by the app
//!   only when the run finishes cleanly. Toasts from `editor.notify` are collected the
//!   same way, as [`zeile_protocol::UiToast`]s.
//! - [`PluginBrokerPolicy`]: runtime scope checks applied to each write before it is queued.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use morrow::{HostError, HostValue};
use serde::{Deserialize, Serialize};
use zeile_core::{DocumentText, LineIdx};
use zeile_protocol::{
    CheckedSyntaxQuery, MAX_SYNTAX_QUERIES_PER_RUN, SyntaxQuery, SyntaxQueryResult,
    SyntaxQueryStatus,
};
use zeile_protocol::{
    FORGE_REVIEW_VERDICTS, HostCodec, STATS_PERIODS, StatsInfo, TOAST_SEVERITIES, UiToast,
    WorkRequest, is_valid_signal_topic,
};
use zeile_protocol::{HttpsUrl, MAX_DATA_REQUESTS_PER_RUN, check_request_id};

// ---------------------------------------------------------------------------------------
// Read side
// ---------------------------------------------------------------------------------------

/// Line access to the active buffer, so large buffers are read lazily, one line per
/// `editor.line_text` call, instead of being copied up front.
pub trait BufferReadView {
    /// Number of lines.
    fn line_count(&self) -> usize;

    /// Text of zero-based line `index` without its line ending, or `None` past the end.
    fn line_text(&self, index: usize) -> Option<Cow<'_, str>>;

    /// The separator following this line. Simple in-memory views join lines with LF.
    fn line_ending(&self, index: usize) -> Cow<'_, str> {
        Cow::Borrowed(if index.saturating_add(1) < self.line_count() {
            "\n"
        } else {
            ""
        })
    }

    /// Total length in UTF-8 bytes, when cheap to compute. Used to bound `propose_edit`.
    fn len_bytes(&self) -> Option<usize> {
        None
    }

    /// UTF-8 byte offset where zero-based line `index` starts, or `None` past the end.
    ///
    /// The default sums the preceding lines plus one `\n` each, which is exact for lines
    /// joined with LF (as in the in-memory test views). Rope-backed views override it with
    /// an exact lookup that honours every line ending.
    fn line_start_byte(&self, index: usize) -> Option<usize> {
        if index >= self.line_count() {
            return None;
        }
        let mut offset = 0usize;
        for i in 0..index {
            offset = offset
                .saturating_add(self.line_text(i)?.len())
                .saturating_add(1);
        }
        Some(offset)
    }
}

impl BufferReadView for [String] {
    fn line_count(&self) -> usize {
        self.len()
    }

    fn line_text(&self, index: usize) -> Option<Cow<'_, str>> {
        self.get(index).map(|l| Cow::Borrowed(l.as_str()))
    }
}

impl BufferReadView for Vec<String> {
    fn line_count(&self) -> usize {
        self.len()
    }

    fn line_text(&self, index: usize) -> Option<Cow<'_, str>> {
        self.as_slice().line_text(index)
    }
}

impl BufferReadView for DocumentText {
    fn line_count(&self) -> usize {
        Self::line_count(self)
    }

    fn line_text(&self, index: usize) -> Option<Cow<'_, str>> {
        (index < Self::line_count(self)).then(|| self.line_text_without_newline(LineIdx(index)))
    }

    fn line_ending(&self, index: usize) -> Cow<'_, str> {
        if index >= self.line_count() {
            return Cow::Borrowed("");
        }
        let line = LineIdx(index);
        self.slice_str(
            self.line_end_byte(line),
            self.line_end_byte_with_newline(line),
        )
    }

    fn len_bytes(&self) -> Option<usize> {
        Some(Self::len_bytes(self))
    }

    fn line_start_byte(&self, index: usize) -> Option<usize> {
        (index < Self::line_count(self)).then(|| Self::line_start_byte(self, LineIdx(index)).0)
    }
}

/// Everything the read externs can observe. Implementations must be a consistent, pinned
/// view for the duration of one plugin run.
pub trait HostDataProvider {
    fn buffer_id(&self) -> i64;
    /// `"code"` or `"markdown"`.
    fn buffer_kind(&self) -> Cow<'_, str>;
    /// Workspace-relative path, or `""` for an unsaved buffer.
    fn buffer_path(&self) -> Cow<'_, str>;
    /// Zero-based cursor line.
    fn cursor_line(&self) -> i64;
    fn buffer(&self) -> &dyn BufferReadView;
    /// JSON `List<SymbolInfo>`.
    fn symbols_json(&self) -> Cow<'_, str>;
    /// JSON `List<DiagnosticInfo>`.
    fn diagnostics_json(&self) -> Cow<'_, str>;
    /// JSON `List<GitStatusEntry>`.
    fn git_status_json(&self) -> Cow<'_, str>;
    /// JSON `GitDiff` for `path`, or `None` when unavailable.
    fn git_diff_json(&self, path: &str) -> Option<Cow<'_, str>>;
    /// JSON `VaultGraphInfo`. Defaults to an empty graph.
    fn vault_graph_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_VAULT_GRAPH_JSON)
    }
    /// JSON `List<OrgTaskInfo>`. Defaults to `"[]"`.
    fn org_agenda_json(&self) -> Cow<'_, str> {
        Cow::Borrowed("[]")
    }
    /// JSON `TerminalSnapshot` of the focused terminal. Defaults to
    /// [`EMPTY_TERMINAL_SNAPSHOT_JSON`] (no terminal open).
    fn terminal_snapshot_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_TERMINAL_SNAPSHOT_JSON)
    }
    /// JSON `List<ProjectInfo>`. Defaults to `"[]"`.
    fn projects_json(&self) -> Cow<'_, str> {
        Cow::Borrowed("[]")
    }
    /// JSON `AgentActivity`. Defaults to [`EMPTY_AGENT_ACTIVITY_JSON`].
    fn agent_activity_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_AGENT_ACTIVITY_JSON)
    }
    /// JSON `List<AgentProvider>` (`zeile_protocol::AgentProvider`): detected coding-agent
    /// providers on a terms-of-service-safe lane, at most
    /// `zeile_protocol::MAX_AGENT_PROVIDERS` (see `zeile_protocol::tos_safe_providers`).
    /// Defaults to [`EMPTY_AGENT_PROVIDERS_JSON`].
    fn agent_providers_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_AGENT_PROVIDERS_JSON)
    }
    /// JSON `AgentThreads` (`zeile_protocol::AgentThreads`, cut with
    /// `AgentThreads::capped`). Defaults to [`EMPTY_AGENT_THREADS_JSON`].
    fn agent_threads_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_AGENT_THREADS_JSON)
    }
    /// JSON `StatsInfo` for `period`, always one of [`STATS_PERIODS`] (the broker maps
    /// unknown periods to `"week"`). Defaults to [`empty_stats_json`].
    fn stats_json(&self, period: &str) -> Cow<'_, str> {
        Cow::Owned(empty_stats_json(period))
    }
    /// JSON `List<PluginRegistryEntry>`. Defaults to `"[]"`.
    fn plugins_registry_json(&self) -> Cow<'_, str> {
        Cow::Borrowed("[]")
    }
    /// JSON `List<DirEntry>` (`zeile_protocol::DirEntry`) for workspace directory `path`,
    /// directories first, at most `zeile_protocol::MAX_DIR_ENTRIES` entries. Defaults to
    /// `"[]"`.
    ///
    /// `path` already passed [`PluginBrokerPolicy::resolve_path`]: it is `""` for the
    /// workspace root, or a normalized workspace-relative path without `..` whose real
    /// target lies inside the workspace. Implementations still decide what to hide
    /// (ignored files, `.git`).
    fn list_dir(&self, _path: &str) -> String {
        EMPTY_DIR_LISTING_JSON.to_owned()
    }
    /// JSON `ForgeList` (`zeile_protocol::ForgeListInfo`): the forge of this repository and
    /// its open pull or merge requests, at most `zeile_protocol::MAX_FORGE_REVIEWS`.
    /// Defaults to [`EMPTY_FORGE_LIST_JSON`] (no forge tool installed).
    ///
    /// Answer from the last refresh. A plugin run must never wait for `gh` or `glab`; a
    /// plugin asks for fresh data with a `zeile_protocol::FORGE_REFRESH_WORK` request.
    fn forge_list_json(&self) -> String {
        EMPTY_FORGE_LIST_JSON.to_owned()
    }
    /// JSON `ForgeDetail` (`zeile_protocol::ForgeDetailInfo`) of review `number`, or `""`
    /// when it is not loaded. Defaults to `""`.
    ///
    /// `number` is always positive; the broker answers `""` for anything else itself. Like
    /// [`Self::forge_list_json`], answer from what is already loaded; a plugin asks for a
    /// review with a `zeile_protocol::FORGE_DETAIL_WORK` request.
    fn forge_detail_json(&self, _number: i64) -> String {
        String::new()
    }
    /// UTF-8 byte offset of the primary cursor in the active buffer. Defaults to `0`.
    fn cursor_byte(&self) -> i64 {
        0
    }
    /// Revision of the active buffer. Defaults to `0`.
    fn buffer_revision(&self) -> i64 {
        0
    }
    /// JSON `SelectionsInfo` ([`SelectionsInfo`]) of the active buffer. Defaults to one
    /// empty selection at [`Self::cursor_byte`].
    fn selections_json(&self) -> Cow<'_, str> {
        Cow::Owned(
            SelectionsInfo::point(self.buffer_id(), self.buffer_revision(), self.cursor_byte())
                .to_json(),
        )
    }
    /// JSON `WorkspaceLayout` ([`WorkspaceLayout`]). Defaults to
    /// [`EMPTY_WORKSPACE_LAYOUT_JSON`].
    fn workspace_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(EMPTY_WORKSPACE_LAYOUT_JSON)
    }
    fn appearance(&self, _kind: &str) -> &[zeile_protocol::AppearanceChoice] {
        &[]
    }
    /// The value the running plugin saved under `key` for this workspace
    /// (`editor.storage_get`), or `None`. Defaults to `None`: no storage.
    ///
    /// `key` already passed [`is_valid_storage_key`]. The broker answers from the run's own
    /// queued `storage_set` and `storage_remove` writes first, so implementations only
    /// describe what was committed before the run started.
    fn storage_get(&self, _key: &str) -> Option<String> {
        None
    }
    /// Answer a structural query about the active buffer's syntax tree
    /// (`editor.syntax_query`). Defaults to [`SyntaxQueryStatus::NoTree`].
    ///
    /// The broker already parsed and checked `query`, charged the run's query budget, and
    /// refused a `revision` other than the run's. Implementations answer from a tree
    /// pinned for this run, never parse, answer [`SyntaxQueryStatus::Stale`] when that
    /// tree trails [`Self::buffer_revision`], and list at most `query.limit` nodes.
    fn syntax_query(&self, _query: &CheckedSyntaxQuery) -> SyntaxQueryResult {
        SyntaxQueryResult::empty(
            SyntaxQueryStatus::NoTree,
            self.buffer_id(),
            self.buffer_revision().max(0),
        )
    }
}

/// Optional host callback answering `editor.syntax_query` from a syntax tree pinned when
/// the snapshot was taken. See [`HostDataProvider::syntax_query`].
pub type SyntaxReader = Arc<dyn Fn(&CheckedSyntaxQuery) -> SyntaxQueryResult + Send + Sync>;

/// Longest `editor.storage_*` key in bytes.
pub const MAX_STORAGE_KEY_BYTES: usize = 128;
/// Longest `editor.storage_set` value in bytes.
pub const MAX_STORAGE_VALUE_BYTES: usize = 64 * 1024;
/// Most keys one plugin may keep per workspace.
pub const MAX_STORAGE_KEYS: usize = 256;
/// Most bytes (keys plus values) one plugin may keep per workspace.
pub const MAX_STORAGE_BYTES: usize = 1024 * 1024;

/// Whether `key` may name a storage entry: 1 to [`MAX_STORAGE_KEY_BYTES`] bytes of ASCII
/// letters, digits, `.`, `_`, `-`, `:`, and `/`.
///
/// Keys never become file names (a plugin's whole store is one file), so this is about
/// keeping stores inspectable and bounded, not about path safety.
pub fn is_valid_storage_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_STORAGE_KEY_BYTES
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
}

/// Optional host callback answering `editor.storage_get` for committed values. The
/// callback receives keys that passed [`is_valid_storage_key`].
pub type StorageReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `editor.list_dir(path)` answer for an unknown, refused, or empty directory.
pub const EMPTY_DIR_LISTING_JSON: &str = "[]";

/// `editor.forge_list_json()` answer of a host without any forge tool: the JSON of
/// `zeile_protocol::ForgeListInfo::default()`.
pub const EMPTY_FORGE_LIST_JSON: &str = r#"{"forge":"","review_noun":"","cli_name":"","cli_available":false,"authenticated":false,"detail":"","reviews":[]}"#;

/// `editor.vault_graph_json()` answer when no note index is available.
pub const EMPTY_VAULT_GRAPH_JSON: &str = r#"{"nodes":[],"edges":[]}"#;

/// `editor.terminal_snapshot_json()` answer when no terminal is open.
pub const EMPTY_TERMINAL_SNAPSHOT_JSON: &str =
    r#"{"cwd":"","shell":"","running":false,"exit_code":null,"lines":[],"detected_errors":[]}"#;

/// `editor.agent_activity_json()` answer when no agent has run.
pub const EMPTY_AGENT_ACTIVITY_JSON: &str =
    r#"{"follow_enabled":false,"active_task_id":"","tasks":[]}"#;

/// `editor.agent_providers_json()` answer when no provider was detected.
pub const EMPTY_AGENT_PROVIDERS_JSON: &str = "[]";

/// `editor.agent_threads_json()` answer when the host tracks no thread: the JSON of
/// `zeile_protocol::AgentThreads::default()`, so plugins decode it like any other payload.
pub const EMPTY_AGENT_THREADS_JSON: &str = r#"{"active_thread_id":"","threads":[]}"#;

/// The period `editor.stats_json(period)` answers for: `period` itself when it is one of
/// [`STATS_PERIODS`], otherwise `"week"`.
pub fn stats_period(period: &str) -> &'static str {
    STATS_PERIODS
        .iter()
        .find(|p| **p == period)
        .copied()
        .unwrap_or("week")
}

/// `editor.stats_json(period)` answer without any recorded usage.
pub fn empty_stats_json(period: &str) -> String {
    let stats = StatsInfo {
        period: stats_period(period).to_owned(),
        ..StatsInfo::default()
    };
    serde_json::to_string(&stats).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------
// Live editing payloads (records of `editor.mr`, exchanged as JSON)
// ---------------------------------------------------------------------------------------

/// `editor.workspace_json()` answer of a host that reports no layout.
pub const EMPTY_WORKSPACE_LAYOUT_JSON: &str =
    r#"{"active_pane":-1,"source_buffer":-1,"panes":[],"buffers":[]}"#;

/// Axes `editor.split_pane` accepts: `"vertical"` (side by side) and `"horizontal"`
/// (stacked).
pub const SPLIT_AXES: &[&str] = &["vertical", "horizontal"];

/// Most panes a plugin may grow the layout to with `editor.split_pane`.
pub const MAX_PLUGIN_PANES: usize = 16;

/// `editor.SelectionInfo`: one selection as UTF-8 byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelectionInfo {
    pub anchor: i64,
    pub head: i64,
    pub start: i64,
    pub end: i64,
    /// Byte offset of the visible (block) cursor.
    pub cursor: i64,
}

/// `editor.SelectionsInfo`: the live multi-selection of the active buffer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelectionsInfo {
    pub buffer_id: i64,
    pub revision: i64,
    /// Pane whose selections these are, or `-1` when no pane shows the buffer.
    pub pane_id: i64,
    pub primary: i64,
    pub ranges: Vec<SelectionInfo>,
}

impl SelectionsInfo {
    /// One empty selection at `cursor`.
    pub fn point(buffer_id: i64, revision: i64, cursor: i64) -> Self {
        Self {
            buffer_id,
            revision,
            pane_id: -1,
            primary: 0,
            ranges: vec![SelectionInfo {
                anchor: cursor,
                head: cursor,
                start: cursor,
                end: cursor,
                cursor,
            }],
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// `editor.PaneInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PaneInfo {
    pub id: i64,
    pub buffer_id: i64,
    /// `"code"`, `"markdown"`, `"org"`, `"raw"`, or `"other"`.
    pub projection: String,
    pub focused: bool,
}

/// `editor.OpenBufferInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OpenBufferInfo {
    pub id: i64,
    /// `"text"`, `"generated"`, or `"panel"`.
    pub kind: String,
    pub title: String,
    /// Workspace-relative path, or `""`.
    pub path: String,
    pub modified: bool,
    pub visible: bool,
}

/// `editor.WorkspaceLayout`: panes in layout order and open buffers, most recent first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub active_pane: i64,
    pub source_buffer: i64,
    pub panes: Vec<PaneInfo>,
    pub buffers: Vec<OpenBufferInfo>,
}

impl Default for WorkspaceLayout {
    fn default() -> Self {
        Self {
            active_pane: -1,
            source_buffer: -1,
            panes: Vec::new(),
            buffers: Vec::new(),
        }
    }
}

impl WorkspaceLayout {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| EMPTY_WORKSPACE_LAYOUT_JSON.to_owned())
    }
}

/// `editor.SelectionSpec`: a selection to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelectionSpec {
    pub anchor: i64,
    pub head: i64,
}

/// `editor.SelectionChange`, the payload of `editor.set_selections`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SelectionChange {
    pub buffer_id: i64,
    pub ranges: Vec<SelectionSpec>,
    #[serde(default)]
    pub primary: i64,
}

/// `editor.TextEdit`: replace `[start_byte, end_byte)` with `insert`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TextEdit {
    pub start_byte: i64,
    pub end_byte: i64,
    pub insert: String,
}

/// `editor.EditBatch`, the payload of `editor.apply_edits`. After the broker admits it,
/// `revision` is the concrete revision the edits apply to (never `0` for "the run's"),
/// `edits` are sorted and disjoint, and every offset is non-negative.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EditBatch {
    pub buffer_id: i64,
    #[serde(default)]
    pub revision: i64,
    pub edits: Vec<TextEdit>,
    #[serde(default)]
    pub selections: Vec<SelectionSpec>,
    #[serde(default)]
    pub primary: i64,
}

/// Optional host callback for a normalized directory after broker checks.
/// The provider pins the first answer per directory for the life of this snapshot.
pub type DirectoryReader = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Immutable editor state pinned for one or more plugin runs.
#[derive(Clone)]
pub struct HostSnapshot {
    pub buffer_id: i64,
    pub buffer_kind: String,
    pub buffer_path: String,
    pub cursor_line: i64,
    /// Shared, lazily read buffer lines. Use `Arc::new(document.clone())` for a rope-backed
    /// [`DocumentText`] (cheap clone) or `Arc::new(vec_of_lines)` in tests.
    pub lines: Arc<dyn BufferReadView + Send + Sync>,
    pub symbols_json: String,
    pub diagnostics_json: String,
    pub git_status_json: String,
    /// `path -> JSON GitDiff`.
    pub git_diffs: BTreeMap<String, String>,
    /// JSON `VaultGraphInfo` for `editor.vault_graph_json`.
    pub vault_graph_json: String,
    /// JSON `List<OrgTaskInfo>` for `editor.org_agenda_json`.
    pub org_agenda_json: String,
    /// JSON `TerminalSnapshot` for `editor.terminal_snapshot_json`.
    pub terminal_snapshot_json: String,
    /// JSON `List<ProjectInfo>` for `editor.projects_json`.
    pub projects_json: String,
    /// JSON `AgentActivity` for `editor.agent_activity_json`.
    pub agent_activity_json: String,
    /// JSON `List<AgentProvider>` for `editor.agent_providers_json`.
    pub agent_providers_json: String,
    /// JSON `AgentThreads` for `editor.agent_threads_json`.
    pub agent_threads_json: String,
    /// `period -> JSON StatsInfo` for `editor.stats_json`; a missing period answers
    /// [`empty_stats_json`].
    pub stats: BTreeMap<String, String>,
    /// JSON `List<PluginRegistryEntry>` for `editor.plugins_registry_json`.
    pub plugins_registry_json: String,
    /// `workspace-relative directory -> JSON List<DirEntry>` for `editor.list_dir`; the
    /// workspace root is `""`. A missing directory answers `"[]"`.
    pub dir_listings: BTreeMap<String, String>,
    /// Live runs may resolve a missing key lazily. Drafts and fixtures default to no I/O.
    pub directory_reader: Option<DirectoryReader>,
    /// JSON `ForgeList` for `editor.forge_list_json`.
    pub forge_list_json: String,
    /// `review number -> JSON ForgeDetail` for `editor.forge_detail_json`; a missing
    /// number answers `""`.
    pub forge_details: BTreeMap<i64, String>,
    /// Byte offset of the primary cursor for `editor.cursor_byte`.
    pub cursor_byte: i64,
    /// Revision of the active buffer for `editor.buffer_revision`.
    pub buffer_revision: i64,
    /// JSON `SelectionsInfo` for `editor.selections_json`; `""` answers one empty
    /// selection at `cursor_byte`.
    pub selections_json: String,
    /// JSON `WorkspaceLayout` for `editor.workspace_json`.
    pub workspace_json: String,
    pub themes: Vec<zeile_protocol::AppearanceChoice>,
    pub keymaps: Vec<zeile_protocol::AppearanceChoice>,
    /// Committed `key -> value` entries for `editor.storage_get` (fixtures and tests).
    pub storage: BTreeMap<String, String>,
    /// Live runs may read committed storage lazily. Drafts and fixtures have none, so
    /// they never read the disk.
    pub storage_reader: Option<StorageReader>,
    /// Answers `editor.syntax_query` from a tree pinned with this snapshot. `None` (drafts,
    /// fixtures, buffers without a grammar) answers `no_tree`.
    pub syntax_reader: Option<SyntaxReader>,
}

impl HostSnapshot {
    /// A snapshot over `lines` with empty metadata.
    pub fn new(lines: Arc<dyn BufferReadView + Send + Sync>) -> Self {
        Self {
            buffer_id: 0,
            buffer_kind: "code".to_owned(),
            buffer_path: String::new(),
            cursor_line: 0,
            lines,
            symbols_json: "[]".to_owned(),
            diagnostics_json: "[]".to_owned(),
            git_status_json: "[]".to_owned(),
            git_diffs: BTreeMap::new(),
            vault_graph_json: EMPTY_VAULT_GRAPH_JSON.to_owned(),
            org_agenda_json: "[]".to_owned(),
            terminal_snapshot_json: EMPTY_TERMINAL_SNAPSHOT_JSON.to_owned(),
            projects_json: "[]".to_owned(),
            agent_activity_json: EMPTY_AGENT_ACTIVITY_JSON.to_owned(),
            agent_providers_json: EMPTY_AGENT_PROVIDERS_JSON.to_owned(),
            agent_threads_json: EMPTY_AGENT_THREADS_JSON.to_owned(),
            stats: BTreeMap::new(),
            plugins_registry_json: "[]".to_owned(),
            dir_listings: BTreeMap::new(),
            directory_reader: None,
            forge_list_json: EMPTY_FORGE_LIST_JSON.to_owned(),
            forge_details: BTreeMap::new(),
            cursor_byte: 0,
            buffer_revision: 0,
            selections_json: String::new(),
            workspace_json: EMPTY_WORKSPACE_LAYOUT_JSON.to_owned(),
            themes: Vec::new(),
            keymaps: Vec::new(),
            storage: BTreeMap::new(),
            storage_reader: None,
            syntax_reader: None,
        }
    }

    /// A snapshot over owned lines.
    pub fn from_lines<I, S>(lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let lines: Vec<String> = lines.into_iter().map(Into::into).collect();
        Self::new(Arc::new(lines))
    }
}

impl Default for HostSnapshot {
    fn default() -> Self {
        Self::new(Arc::new(Vec::<String>::new()))
    }
}

impl fmt::Debug for HostSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostSnapshot")
            .field("buffer_id", &self.buffer_id)
            .field("buffer_kind", &self.buffer_kind)
            .field("buffer_path", &self.buffer_path)
            .field("cursor_line", &self.cursor_line)
            .field("line_count", &self.lines.line_count())
            .field("git_diffs", &self.git_diffs.keys().collect::<Vec<_>>())
            .field("vault_graph_bytes", &self.vault_graph_json.len())
            .field("org_agenda_bytes", &self.org_agenda_json.len())
            .field("terminal_bytes", &self.terminal_snapshot_json.len())
            .field("projects_bytes", &self.projects_json.len())
            .field("agent_activity_bytes", &self.agent_activity_json.len())
            .field("agent_providers_bytes", &self.agent_providers_json.len())
            .field("agent_threads_bytes", &self.agent_threads_json.len())
            .field("stats_periods", &self.stats.keys().collect::<Vec<_>>())
            .field("plugins_registry_bytes", &self.plugins_registry_json.len())
            .field(
                "dir_listings",
                &self.dir_listings.keys().collect::<Vec<_>>(),
            )
            .field("forge_list_bytes", &self.forge_list_json.len())
            .field("cursor_byte", &self.cursor_byte)
            .field("buffer_revision", &self.buffer_revision)
            .field("selections_bytes", &self.selections_json.len())
            .field("workspace_bytes", &self.workspace_json.len())
            .field("storage_keys", &self.storage.len())
            .field("storage_reader", &self.storage_reader.is_some())
            .field("syntax_reader", &self.syntax_reader.is_some())
            .field(
                "forge_details",
                &self.forge_details.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl HostDataProvider for HostSnapshot {
    fn buffer_id(&self) -> i64 {
        self.buffer_id
    }

    fn buffer_kind(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.buffer_kind)
    }

    fn buffer_path(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.buffer_path)
    }

    fn cursor_line(&self) -> i64 {
        self.cursor_line
    }

    fn buffer(&self) -> &dyn BufferReadView {
        &*self.lines
    }

    fn symbols_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.symbols_json)
    }

    fn diagnostics_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.diagnostics_json)
    }

    fn git_status_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.git_status_json)
    }

    fn git_diff_json(&self, path: &str) -> Option<Cow<'_, str>> {
        self.git_diffs.get(path).map(|s| Cow::Borrowed(s.as_str()))
    }

    fn vault_graph_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.vault_graph_json)
    }

    fn org_agenda_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.org_agenda_json)
    }

    fn terminal_snapshot_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.terminal_snapshot_json)
    }

    fn projects_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.projects_json)
    }

    fn agent_activity_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.agent_activity_json)
    }

    fn agent_providers_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.agent_providers_json)
    }

    fn agent_threads_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.agent_threads_json)
    }

    fn stats_json(&self, period: &str) -> Cow<'_, str> {
        self.stats.get(period).map_or_else(
            || Cow::Owned(empty_stats_json(period)),
            |s| Cow::Borrowed(s.as_str()),
        )
    }

    fn plugins_registry_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.plugins_registry_json)
    }

    fn list_dir(&self, path: &str) -> String {
        self.dir_listings
            .get(path)
            .cloned()
            .or_else(|| self.directory_reader.as_ref().map(|read| read(path)))
            .unwrap_or_else(|| EMPTY_DIR_LISTING_JSON.to_owned())
    }

    fn forge_list_json(&self) -> String {
        self.forge_list_json.clone()
    }

    fn forge_detail_json(&self, number: i64) -> String {
        self.forge_details.get(&number).cloned().unwrap_or_default()
    }

    fn cursor_byte(&self) -> i64 {
        self.cursor_byte
    }

    fn buffer_revision(&self) -> i64 {
        self.buffer_revision
    }

    fn selections_json(&self) -> Cow<'_, str> {
        if self.selections_json.is_empty() {
            Cow::Owned(
                SelectionsInfo::point(self.buffer_id, self.buffer_revision, self.cursor_byte)
                    .to_json(),
            )
        } else {
            Cow::Borrowed(&self.selections_json)
        }
    }

    fn workspace_json(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.workspace_json)
    }
    fn appearance(&self, kind: &str) -> &[zeile_protocol::AppearanceChoice] {
        match kind {
            "theme" => &self.themes,
            "keymap" => &self.keymaps,
            _ => &[],
        }
    }

    fn storage_get(&self, key: &str) -> Option<String> {
        self.storage
            .get(key)
            .cloned()
            .or_else(|| self.storage_reader.as_ref().and_then(|read| read(key)))
    }

    fn syntax_query(&self, query: &CheckedSyntaxQuery) -> SyntaxQueryResult {
        match &self.syntax_reader {
            Some(read) => read(query),
            None => SyntaxQueryResult::empty(
                SyntaxQueryStatus::NoTree,
                self.buffer_id,
                self.buffer_revision.max(0),
            ),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Write side
// ---------------------------------------------------------------------------------------

/// A write extern call captured during a run. The app applies these, in order, only after
/// the run returned; a trap or cancellation discards them all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueuedWrite {
    ProposeEdit {
        buffer_id: i64,
        start_byte: usize,
        end_byte: usize,
        insert: String,
    },
    JumpTo {
        path: String,
        line: usize,
    },
    OpenFile {
        path: String,
    },
    SwitchProjection {
        kind: String,
    },
    SetStatus {
        message: String,
    },
    RequestWork(WorkRequest),
    GitStage {
        path: String,
    },
    GitUnstage {
        path: String,
    },
    GitCommit {
        message: String,
    },
    /// Open a terminal in `cwd` (`""`: the project root) running `command` (`""`: a shell).
    TerminalOpen {
        cwd: String,
        command: String,
    },
    /// Type `input` into the focused terminal.
    TerminalSend {
        input: String,
    },
    /// Make the project at absolute `path` the active workspace.
    SwitchProject {
        path: String,
    },
    /// One of [`AGENT_CONTROL_ACTIONS`] on task `task_id` with `payload`.
    AgentControl {
        action: String,
        task_id: String,
        payload: String,
    },
    /// One of [`PLUGIN_MANAGE_ACTIONS`] on `spec`.
    PluginManage {
        action: String,
        spec: String,
    },
    /// Open a pull or merge request of the current branch against `base` (`""`: the
    /// repository's default branch). `title` is one line, `body` is Markdown.
    ///
    /// Hand each field to the forge tool as its own argument, in `--flag=value` form, and
    /// never through a shell: `title` and `body` are free text and may start with `-`.
    ForgeCreate {
        title: String,
        body: String,
        base: String,
        draft: bool,
    },
    /// Submit `verdict` (one of `zeile_protocol::FORGE_REVIEW_VERDICTS`) on review
    /// `number` with the review text `body` (empty only for `"approve"`).
    ForgeReview {
        number: i64,
        verdict: String,
        body: String,
    },
    /// Check out the branch of review `number` into the working tree.
    ForgeCheckout {
        number: i64,
    },
    /// Replace the selections of a buffer (`editor.set_selections`). Offsets are
    /// non-negative and refer to the text after this run's edits; the app still checks
    /// them against the buffer end and character boundaries.
    SetSelections(SelectionChange),
    /// One atomic edit batch (`editor.apply_edits`), already normalized by the broker.
    ApplyEdits(EditBatch),
    /// Split the focused pane along `axis` (one of [`SPLIT_AXES`]) showing `buffer_id`
    /// (`-1`: the same buffer) in the new, focused pane.
    SplitPane {
        axis: String,
        buffer_id: i64,
    },
    /// Focus pane `pane_id`.
    FocusPane {
        pane_id: i64,
    },
    /// Show the open buffer `buffer_id` in the focused pane.
    ShowBuffer {
        buffer_id: i64,
    },
    /// Save `value` under `key` in the plugin's private storage for this workspace
    /// (`editor.storage_set`). `key` passed [`is_valid_storage_key`].
    StorageSet {
        key: String,
        value: String,
    },
    /// Delete `key` from the plugin's private storage (`editor.storage_remove`).
    StorageRemove {
        key: String,
    },
    /// Emit `payload_json` under `topic` to subscribed plugins (`editor.emit_signal`).
    /// `topic` passed `zeile_protocol::is_valid_signal_topic`. The app delivers it only
    /// after the run committed, read-only, to plugins that opted in.
    EmitSignal {
        topic: String,
        payload_json: String,
    },
    /// Read workspace file `path` in the background and answer `WorkDone(id, DataReply)`
    /// (`editor.read_workspace_file`). `path` is the normalized workspace-relative form
    /// from [`PluginBrokerPolicy::resolve_path`]. The app still checks the user's grant.
    ReadWorkspaceFile {
        id: String,
        path: String,
    },
    /// HTTPS GET `url` in the background and answer `WorkDone(id, DataReply)`
    /// (`editor.fetch_https`). `url` is the canonical form of a URL that passed
    /// `zeile_protocol::HttpsUrl::parse`. The app still checks the user's grant.
    FetchHttps {
        id: String,
        url: String,
    },
    /// Run the built-in command this advice stands in for (`editor.call_original`).
    CallOriginal,
}

/// Actions `editor.agent_control` accepts.
pub const AGENT_CONTROL_ACTIONS: &[&str] = &[
    "focus", "follow", "new_task", "stop", "approve", "reject", "retry",
];

/// Actions `editor.plugin_manage` accepts.
pub const PLUGIN_MANAGE_ACTIONS: &[&str] = &["install", "update", "remove", "enable", "disable"];

impl QueuedWrite {
    /// The qualified extern that produced this write.
    pub const fn extern_name(&self) -> &'static str {
        match self {
            Self::ProposeEdit { .. } => "editor.propose_edit",
            Self::JumpTo { .. } => "editor.jump_to",
            Self::OpenFile { .. } => "editor.open_file",
            Self::SwitchProjection { .. } => "editor.switch_projection",
            Self::SetStatus { .. } => "editor.set_status",
            Self::RequestWork(_) => "editor.request_work",
            Self::GitStage { .. } => "editor.git_stage",
            Self::GitUnstage { .. } => "editor.git_unstage",
            Self::GitCommit { .. } => "editor.git_commit",
            Self::TerminalOpen { .. } => "editor.terminal_open",
            Self::TerminalSend { .. } => "editor.terminal_send",
            Self::SwitchProject { .. } => "editor.switch_project",
            Self::AgentControl { .. } => "editor.agent_control",
            Self::PluginManage { .. } => "editor.plugin_manage",
            Self::ForgeCreate { .. } => "editor.forge_create",
            Self::ForgeReview { .. } => "editor.forge_review",
            Self::ForgeCheckout { .. } => "editor.forge_checkout",
            Self::SetSelections(_) => "editor.set_selections",
            Self::ApplyEdits(_) => "editor.apply_edits",
            Self::SplitPane { .. } => "editor.split_pane",
            Self::FocusPane { .. } => "editor.focus_pane",
            Self::ShowBuffer { .. } => "editor.show_buffer",
            Self::StorageSet { .. } => "editor.storage_set",
            Self::StorageRemove { .. } => "editor.storage_remove",
            Self::EmitSignal { .. } => "editor.emit_signal",
            Self::ReadWorkspaceFile { .. } => "editor.read_workspace_file",
            Self::FetchHttps { .. } => "editor.fetch_https",
            Self::CallOriginal => "editor.call_original",
        }
    }

    /// Whether this write changes buffer text (`propose_edit`, `apply_edits`).
    pub const fn is_edit(&self) -> bool {
        matches!(self, Self::ProposeEdit { .. } | Self::ApplyEdits(_))
    }

    /// Whether this write changes the pane layout or focus.
    pub const fn is_layout(&self) -> bool {
        matches!(
            self,
            Self::SplitPane { .. } | Self::FocusPane { .. } | Self::ShowBuffer { .. }
        )
    }

    /// Whether this write changes the plugin's private storage.
    pub const fn is_storage(&self) -> bool {
        matches!(self, Self::StorageSet { .. } | Self::StorageRemove { .. })
    }

    /// Whether this write emits a plugin signal (`editor.emit_signal`).
    pub const fn is_signal(&self) -> bool {
        matches!(self, Self::EmitSignal { .. })
    }

    /// Whether this write starts external data I/O (`read_workspace_file`, `fetch_https`).
    pub const fn is_data(&self) -> bool {
        matches!(
            self,
            Self::ReadWorkspaceFile { .. } | Self::FetchHttps { .. }
        )
    }

    /// Whether this write runs the forge's command-line tool (`gh`, `glab`).
    pub const fn is_forge(&self) -> bool {
        matches!(
            self,
            Self::ForgeCreate { .. } | Self::ForgeReview { .. } | Self::ForgeCheckout { .. }
        )
    }
}

/// Why the broker refused a write. The plugin sees `false`; the host sees this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyViolation {
    /// The export is not allowed to write at all (`init`, `view`, `migrate`).
    WritesDenied {
        extern_name: String,
    },
    /// A path argument is empty, absolute outside the workspace, or contains `..`.
    PathOutsideWorkspace {
        extern_name: String,
        path: String,
    },
    /// A negative offset, a reversed range, or a range past the buffer end.
    InvalidRange {
        start: i64,
        end: i64,
    },
    /// The edit targets a buffer other than the active one.
    WrongBuffer {
        expected: i64,
        found: i64,
    },
    TooManyEdits {
        limit: usize,
    },
    EditTooLarge {
        bytes: usize,
        limit: usize,
    },
    TooManyWrites {
        limit: usize,
    },
    MessageTooLong {
        bytes: usize,
        limit: usize,
    },
    EmptyArgument {
        extern_name: String,
    },
    UnknownProjection(String),
    NegativeLine(i64),
    /// A string argument contains a NUL byte.
    ContainsNul {
        extern_name: String,
    },
    /// A string argument is longer than the policy allows.
    ArgumentTooLong {
        extern_name: String,
        bytes: usize,
        limit: usize,
    },
    /// The `action` argument is not one the extern accepts.
    UnknownAction {
        extern_name: String,
        action: String,
    },
    /// A path argument that must be absolute is relative or contains `..`.
    NotAbsolute {
        extern_name: String,
        path: String,
    },
    /// An identifier argument contains whitespace or control characters.
    InvalidCharacters {
        extern_name: String,
    },
    /// `editor.notify` got a severity outside `zeile_protocol::TOAST_SEVERITIES`.
    UnknownSeverity(String),
    TooManyToasts {
        limit: usize,
    },
    /// One run listed more directories than the policy allows.
    TooManyDirListings {
        limit: usize,
    },
    /// A pull or merge request number that is zero or negative.
    InvalidReviewNumber {
        extern_name: String,
        number: i64,
    },
    /// A branch argument that cannot be a git branch name.
    InvalidBranch {
        extern_name: String,
        branch: String,
    },
    /// One run queued more forge writes than the policy allows.
    TooManyForgeWrites {
        limit: usize,
    },
    /// A JSON payload argument does not decode as the record the extern expects.
    MalformedPayload {
        extern_name: String,
        detail: String,
    },
    /// More selections than the policy allows, or none at all.
    InvalidSelectionCount {
        count: usize,
        limit: usize,
    },
    /// A selection offset is negative or past the buffer end.
    InvalidSelection {
        anchor: i64,
        head: i64,
    },
    /// An edit batch names a revision other than the one the run saw.
    StaleRevision {
        expected: i64,
        found: i64,
    },
    /// Two edits of one batch overlap.
    OverlappingEdits,
    /// One run mixed `apply_edits` with `propose_edit`, or used `apply_edits` twice.
    ConflictingEdits {
        extern_name: String,
    },
    /// A batch inserts more bytes in total than the policy allows.
    BatchTooLarge {
        bytes: usize,
        limit: usize,
    },
    /// One run queued more pane or focus changes than the policy allows.
    TooManyLayoutWrites {
        limit: usize,
    },
    /// `editor.split_pane` got an axis outside [`SPLIT_AXES`].
    UnknownSplitAxis(String),
    /// A pane or buffer id that cannot name one.
    InvalidId {
        extern_name: String,
        id: i64,
    },
    /// A storage key outside [`is_valid_storage_key`].
    InvalidStorageKey {
        extern_name: String,
    },
    /// One run queued more storage writes than the policy allows.
    TooManyStorageWrites {
        limit: usize,
    },
    /// A signal topic outside `zeile_protocol::is_valid_signal_topic`.
    InvalidSignalTopic {
        extern_name: String,
    },
    /// One run emitted more signals than the policy allows.
    TooManySignals {
        limit: usize,
    },
    /// One run queued more external data requests than
    /// `zeile_protocol::MAX_DATA_REQUESTS_PER_RUN`.
    TooManyDataRequests {
        limit: usize,
    },
    /// A data request id or URL that the host cannot accept.
    InvalidDataRequest {
        extern_name: String,
        reason: String,
    },
    /// `editor.call_original` was called outside an `instead` advice run.
    CallOriginalNotAllowed,
    /// `editor.call_original` was called more than once in one advice run.
    DuplicateCallOriginal,
}

impl fmt::Display for PolicyViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WritesDenied { extern_name } => {
                write!(f, "{extern_name} is not allowed from this export")
            }
            Self::PathOutsideWorkspace { extern_name, path } => {
                write!(f, "{extern_name}: path `{path}` is outside the workspace")
            }
            Self::InvalidRange { start, end } => write!(f, "invalid edit range {start}..{end}"),
            Self::WrongBuffer { expected, found } => {
                write!(
                    f,
                    "edit targets buffer {found}, active buffer is {expected}"
                )
            }
            Self::TooManyEdits { limit } => write!(f, "more than {limit} edits in one call"),
            Self::EditTooLarge { bytes, limit } => {
                write!(f, "edit inserts {bytes} bytes, limit is {limit}")
            }
            Self::TooManyWrites { limit } => write!(f, "more than {limit} writes in one call"),
            Self::MessageTooLong { bytes, limit } => {
                write!(f, "message is {bytes} bytes, limit is {limit}")
            }
            Self::EmptyArgument { extern_name } => write!(f, "{extern_name}: empty argument"),
            Self::UnknownProjection(kind) => write!(f, "unknown projection `{kind}`"),
            Self::NegativeLine(line) => write!(f, "negative line {line}"),
            Self::ContainsNul { extern_name } => {
                write!(f, "{extern_name}: argument contains a NUL byte")
            }
            Self::ArgumentTooLong {
                extern_name,
                bytes,
                limit,
            } => write!(
                f,
                "{extern_name}: argument is {bytes} bytes, limit is {limit}"
            ),
            Self::UnknownAction {
                extern_name,
                action,
            } => write!(f, "{extern_name}: unknown action `{action}`"),
            Self::NotAbsolute { extern_name, path } => {
                write!(f, "{extern_name}: `{path}` is not a plain absolute path")
            }
            Self::InvalidCharacters { extern_name } => {
                write!(
                    f,
                    "{extern_name}: argument contains whitespace or control characters"
                )
            }
            Self::UnknownSeverity(severity) => write!(f, "unknown severity `{severity}`"),
            Self::TooManyToasts { limit } => {
                write!(f, "more than {limit} notifications in one call")
            }
            Self::TooManyDirListings { limit } => {
                write!(f, "more than {limit} directory listings in one call")
            }
            Self::InvalidReviewNumber {
                extern_name,
                number,
            } => write!(
                f,
                "{extern_name}: {number} is not a pull or merge request number"
            ),
            Self::InvalidBranch {
                extern_name,
                branch,
            } => write!(f, "{extern_name}: `{branch}` is not a branch name"),
            Self::TooManyForgeWrites { limit } => {
                write!(f, "more than {limit} forge writes in one call")
            }
            Self::MalformedPayload {
                extern_name,
                detail,
            } => write!(f, "{extern_name}: malformed payload: {detail}"),
            Self::InvalidSelectionCount { count, limit } => {
                write!(f, "{count} selections, expected 1 to {limit}")
            }
            Self::InvalidSelection { anchor, head } => {
                write!(f, "invalid selection {anchor}..{head}")
            }
            Self::StaleRevision { expected, found } => write!(
                f,
                "edit batch targets revision {found}, buffer is at revision {expected}"
            ),
            Self::OverlappingEdits => write!(f, "edits of one batch overlap"),
            Self::ConflictingEdits { extern_name } => write!(
                f,
                "{extern_name}: one call may use either one apply_edits or propose_edit"
            ),
            Self::BatchTooLarge { bytes, limit } => {
                write!(f, "edit batch inserts {bytes} bytes, limit is {limit}")
            }
            Self::TooManyLayoutWrites { limit } => {
                write!(f, "more than {limit} pane changes in one call")
            }
            Self::UnknownSplitAxis(axis) => write!(f, "unknown split axis `{axis}`"),
            Self::InvalidId { extern_name, id } => write!(f, "{extern_name}: invalid id {id}"),
            Self::InvalidStorageKey { extern_name } => write!(
                f,
                "{extern_name}: storage keys are 1 to {MAX_STORAGE_KEY_BYTES} bytes of letters, digits, `.`, `_`, `-`, `:`, or `/`"
            ),
            Self::TooManyStorageWrites { limit } => {
                write!(f, "more than {limit} storage writes in one call")
            }
            Self::InvalidSignalTopic { extern_name } => write!(
                f,
                "{extern_name}: signal topics are 1 to {} bytes of letters, digits, `.`, `_`, or `-`",
                zeile_protocol::MAX_SIGNAL_TOPIC_BYTES
            ),
            Self::TooManySignals { limit } => {
                write!(f, "more than {limit} signals in one call")
            }
            Self::TooManyDataRequests { limit } => {
                write!(f, "more than {limit} data requests in one call")
            }
            Self::InvalidDataRequest {
                extern_name,
                reason,
            } => write!(f, "{extern_name}: {reason}"),
            Self::CallOriginalNotAllowed => {
                write!(
                    f,
                    "editor.call_original is only allowed in an `instead` advice run"
                )
            }
            Self::DuplicateCallOriginal => {
                write!(
                    f,
                    "editor.call_original may only be called once per advice run"
                )
            }
        }
    }
}

impl std::error::Error for PolicyViolation {}

/// A path argument that passed [`PluginBrokerPolicy::resolve_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    /// Lexically normalized, workspace-relative path (`.` for the root itself). Symlinks
    /// inside the workspace are kept as named, so git operates on the entry the plugin
    /// named. Queued writes carry this form.
    pub relative: PathBuf,
    /// The verified real target inside the canonical workspace root (symlinks followed),
    /// or `None` when the policy has no workspace root.
    pub canonical: Option<PathBuf>,
}

fn non_empty(path: PathBuf) -> PathBuf {
    if path.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        path
    }
}

/// Canonicalize the deepest existing ancestor of `path` and append the remaining
/// components. Returns `None` when a remaining component is a dangling symlink (its target
/// cannot be verified) or when no ancestor exists.
fn resolve_on_disk(path: &Path) -> Option<PathBuf> {
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut current = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(current) {
            let mut out = real;
            out.extend(rest.iter().rev());
            return Some(out);
        }
        // `canonicalize` failed: the entry is missing, or it is a symlink whose target is
        // missing. A dangling symlink could later be created outside the workspace.
        if std::fs::symlink_metadata(current).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
        rest.push(current.file_name()?);
        current = current.parent()?;
    }
}

/// Projections accepted by `editor.switch_projection`.
pub const PROJECTIONS: &[&str] = &["code", "markdown", "raw"];

/// Runtime scope guard applied to every write before it is queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginBrokerPolicy {
    /// Absolute paths must lie under this root. With `None`, only workspace-relative paths
    /// are accepted. `..` components are always rejected.
    pub workspace_root: Option<PathBuf>,
    /// Maximum `propose_edit` calls queued by one run.
    pub max_edits_per_call: usize,
    /// Maximum bytes inserted by one `propose_edit`.
    pub max_edit_bytes: usize,
    /// Maximum writes of any kind queued by one run.
    pub max_writes_per_call: usize,
    /// Maximum bytes of a status message, commit message, or work payload.
    pub max_message_bytes: usize,
    /// Maximum bytes of `terminal_send` input or a `terminal_open` command.
    pub max_terminal_input_bytes: usize,
    /// Maximum bytes of a `terminal_open` cwd or a `switch_project` path.
    pub max_path_bytes: usize,
    /// Maximum bytes of a `plugin_manage` spec, an `agent_control` task id, or a `notify`
    /// title or action command.
    pub max_spec_bytes: usize,
    /// Maximum `notify` toasts collected from one run.
    #[serde(default = "default_max_toasts")]
    pub max_toasts_per_call: usize,
    /// Maximum `list_dir` calls answered in one run; later calls answer `"[]"`. Each call
    /// may read a directory from disk, so this bounds a run's I/O.
    #[serde(default = "default_max_dir_listings")]
    pub max_dir_listings_per_call: usize,
    /// Maximum forge writes (`forge_create`, `forge_review`, `forge_checkout`) queued by
    /// one run. Each one runs the forge tool and most reach other people, so one run may
    /// only queue a few.
    #[serde(default = "default_max_forge_writes")]
    pub max_forge_writes_per_call: usize,
    /// Maximum selections one `set_selections` or `apply_edits` may set.
    #[serde(default = "default_max_selections")]
    pub max_selections: usize,
    /// Maximum pane changes (`split_pane`, `focus_pane`, `show_buffer`) queued by one run.
    #[serde(default = "default_max_layout_writes")]
    pub max_layout_writes_per_call: usize,
    /// Maximum storage writes (`storage_set`, `storage_remove`) queued by one run.
    #[serde(default = "default_max_storage_writes")]
    pub max_storage_writes_per_call: usize,
    /// Maximum signals (`emit_signal`) one run may emit. Each one fans out to other
    /// plugins, so one run may only emit a few.
    #[serde(default = "default_max_signals")]
    pub max_signals_per_call: usize,
}

const fn default_max_toasts() -> usize {
    4
}

const fn default_max_dir_listings() -> usize {
    64
}

const fn default_max_forge_writes() -> usize {
    8
}

const fn default_max_selections() -> usize {
    256
}

const fn default_max_layout_writes() -> usize {
    8
}

const fn default_max_storage_writes() -> usize {
    32
}

const fn default_max_signals() -> usize {
    4
}

impl Default for PluginBrokerPolicy {
    fn default() -> Self {
        Self {
            workspace_root: None,
            max_edits_per_call: 64,
            max_edit_bytes: 64 * 1024,
            max_writes_per_call: 256,
            max_message_bytes: 16 * 1024,
            max_terminal_input_bytes: 4 * 1024,
            max_path_bytes: 4 * 1024,
            max_spec_bytes: 512,
            max_toasts_per_call: default_max_toasts(),
            max_dir_listings_per_call: default_max_dir_listings(),
            max_forge_writes_per_call: default_max_forge_writes(),
            max_selections: default_max_selections(),
            max_layout_writes_per_call: default_max_layout_writes(),
            max_storage_writes_per_call: default_max_storage_writes(),
            max_signals_per_call: default_max_signals(),
        }
    }
}

impl PluginBrokerPolicy {
    /// A default policy scoped to `root`.
    pub fn for_workspace(root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: Some(root.into()),
            ..Self::default()
        }
    }

    /// Accept a non-empty path with no `..` that is relative, or absolute under the root,
    /// and whose real target (after following symlinks) stays inside the workspace.
    /// See [`Self::resolve_path`].
    pub fn check_path(&self, extern_name: &str, path: &str) -> Result<(), PolicyViolation> {
        self.resolve_path(extern_name, path).map(|_| ())
    }

    /// Check a plugin path argument against the workspace boundary and resolve it.
    ///
    /// Lexical rules: the path is non-empty, has no NUL byte, no `..`, and no Windows
    /// prefix; an absolute path must lie under the workspace root. With a root set, the
    /// path is then resolved on disk: the root is canonicalized (falling back to its
    /// literal form when it does not exist), the deepest existing ancestor of the target is
    /// canonicalized, the remaining components are appended, and the result must start with
    /// the canonical root. A symlink that leads outside the workspace, including a dangling
    /// one, is rejected.
    ///
    /// Without a root only relative paths are accepted and nothing is read from disk.
    pub fn resolve_path(
        &self,
        extern_name: &str,
        path: &str,
    ) -> Result<ResolvedPath, PolicyViolation> {
        let outside = || PolicyViolation::PathOutsideWorkspace {
            extern_name: extern_name.to_owned(),
            path: path.to_owned(),
        };
        if path.is_empty() {
            return Err(PolicyViolation::EmptyArgument {
                extern_name: extern_name.to_owned(),
            });
        }
        if path.contains('\0') {
            return Err(outside());
        }
        let p = Path::new(path);
        let mut absolute = false;
        let mut normalized = PathBuf::new();
        for component in p.components() {
            match component {
                Component::ParentDir | Component::Prefix(_) => return Err(outside()),
                Component::RootDir => absolute = true,
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
            }
        }
        let Some(root) = &self.workspace_root else {
            if absolute {
                return Err(outside());
            }
            return Ok(ResolvedPath {
                relative: non_empty(normalized),
                canonical: None,
            });
        };
        let canonical_root = resolve_on_disk(root).unwrap_or_else(|| root.clone());
        let relative = if absolute {
            // `normalized` dropped the leading `/`; compare the absolute form.
            let full = Path::new("/").join(&normalized);
            full.strip_prefix(root)
                .or_else(|_| full.strip_prefix(&canonical_root))
                .map_err(|_| outside())?
                .to_path_buf()
        } else {
            normalized
        };
        let canonical = resolve_on_disk(&canonical_root.join(&relative)).ok_or_else(outside)?;
        if !canonical.starts_with(&canonical_root) {
            return Err(outside());
        }
        Ok(ResolvedPath {
            relative: non_empty(relative),
            canonical: Some(canonical),
        })
    }

    fn check_buffer(buffer_id: i64, snap: &dyn HostDataProvider) -> Result<(), PolicyViolation> {
        if buffer_id == snap.buffer_id() {
            Ok(())
        } else {
            Err(PolicyViolation::WrongBuffer {
                expected: snap.buffer_id(),
                found: buffer_id,
            })
        }
    }

    /// 1 to `max_selections` ranges with non-negative offsets, at most `len` when known.
    fn check_selections(
        &self,
        ranges: &[SelectionSpec],
        len: Option<usize>,
    ) -> Result<(), PolicyViolation> {
        if ranges.is_empty() || ranges.len() > self.max_selections {
            return Err(PolicyViolation::InvalidSelectionCount {
                count: ranges.len(),
                limit: self.max_selections,
            });
        }
        let in_bounds =
            |offset: i64| usize::try_from(offset).is_ok_and(|o| len.is_none_or(|len| o <= len));
        match ranges
            .iter()
            .find(|r| !in_bounds(r.anchor) || !in_bounds(r.head))
        {
            Some(r) => Err(PolicyViolation::InvalidSelection {
                anchor: r.anchor,
                head: r.head,
            }),
            None => Ok(()),
        }
    }

    /// Validate an `apply_edits` batch against the run's snapshot and normalize it: pin
    /// `revision`, sort the edits, and require them disjoint and in bounds.
    fn check_batch(
        &self,
        batch: &mut EditBatch,
        snap: &dyn HostDataProvider,
    ) -> Result<(), PolicyViolation> {
        Self::check_buffer(batch.buffer_id, snap)?;
        let current = snap.buffer_revision();
        if batch.revision == 0 {
            batch.revision = current;
        } else if batch.revision != current {
            return Err(PolicyViolation::StaleRevision {
                expected: current,
                found: batch.revision,
            });
        }
        if batch.edits.is_empty() || batch.edits.len() > self.max_edits_per_call {
            return Err(PolicyViolation::TooManyEdits {
                limit: self.max_edits_per_call,
            });
        }
        let len = snap.buffer().len_bytes();
        let mut inserted = 0usize;
        for edit in &batch.edits {
            let start = usize::try_from(edit.start_byte);
            let end = usize::try_from(edit.end_byte);
            let valid = match (start, end) {
                (Ok(s), Ok(e)) => s <= e && len.is_none_or(|len| e <= len),
                _ => false,
            };
            if !valid {
                return Err(PolicyViolation::InvalidRange {
                    start: edit.start_byte,
                    end: edit.end_byte,
                });
            }
            if edit.insert.len() > self.max_edit_bytes {
                return Err(PolicyViolation::EditTooLarge {
                    bytes: edit.insert.len(),
                    limit: self.max_edit_bytes,
                });
            }
            if edit.insert.contains('\0') {
                return Err(PolicyViolation::ContainsNul {
                    extern_name: "editor.apply_edits".to_owned(),
                });
            }
            inserted = inserted.saturating_add(edit.insert.len());
        }
        // The whole batch may insert what `max_edits_per_call` single edits could, capped
        // so one batch cannot balloon the buffer.
        let limit = self.max_edit_bytes.saturating_mul(4);
        if inserted > limit {
            return Err(PolicyViolation::BatchTooLarge {
                bytes: inserted,
                limit,
            });
        }
        batch.edits.sort_by_key(|e| (e.start_byte, e.end_byte));
        // Disjoint: each edit starts at or after the previous end; two inserts at one
        // offset would have no defined order.
        let overlapping = batch.edits.windows(2).any(|w| {
            w[0].end_byte > w[1].start_byte
                || (w[0].start_byte == w[1].start_byte && w[0].end_byte == w[0].start_byte)
        });
        if overlapping {
            return Err(PolicyViolation::OverlappingEdits);
        }
        if !batch.selections.is_empty() {
            let new_len = len.map(|len| {
                let removed: usize = batch
                    .edits
                    .iter()
                    .map(|e| usize::try_from(e.end_byte - e.start_byte).unwrap_or(0))
                    .sum();
                len.saturating_sub(removed).saturating_add(inserted)
            });
            self.check_selections(&batch.selections, new_len)?;
        }
        Ok(())
    }

    fn check_message(&self, extern_name: &str, msg: &str) -> Result<(), PolicyViolation> {
        if msg.len() > self.max_message_bytes {
            return Err(PolicyViolation::MessageTooLong {
                bytes: msg.len(),
                limit: self.max_message_bytes,
            });
        }
        if msg.trim().is_empty() && extern_name != "editor.set_status" {
            return Err(PolicyViolation::EmptyArgument {
                extern_name: extern_name.to_owned(),
            });
        }
        Ok(())
    }

    fn check_text(
        &self,
        extern_name: &str,
        text: &str,
        limit: usize,
    ) -> Result<(), PolicyViolation> {
        if text.contains('\0') {
            return Err(PolicyViolation::ContainsNul {
                extern_name: extern_name.to_owned(),
            });
        }
        if text.len() > limit {
            return Err(PolicyViolation::ArgumentTooLong {
                extern_name: extern_name.to_owned(),
                bytes: text.len(),
                limit,
            });
        }
        Ok(())
    }

    fn check_non_empty(extern_name: &str, text: &str) -> Result<(), PolicyViolation> {
        if text.trim().is_empty() {
            return Err(PolicyViolation::EmptyArgument {
                extern_name: extern_name.to_owned(),
            });
        }
        Ok(())
    }

    fn check_action(
        extern_name: &str,
        action: &str,
        allowed: &[&str],
    ) -> Result<(), PolicyViolation> {
        if allowed.contains(&action) {
            Ok(())
        } else {
            Err(PolicyViolation::UnknownAction {
                extern_name: extern_name.to_owned(),
                action: action.to_owned(),
            })
        }
    }

    /// A bounded identifier or spec: non-empty, no whitespace or control characters.
    fn check_token(&self, extern_name: &str, token: &str) -> Result<(), PolicyViolation> {
        self.check_text(extern_name, token, self.max_spec_bytes)?;
        Self::check_non_empty(extern_name, token)?;
        if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(PolicyViolation::InvalidCharacters {
                extern_name: extern_name.to_owned(),
            });
        }
        Ok(())
    }

    /// An absolute path with no `..` components, no NUL, and at most
    /// [`Self::max_path_bytes`]. Projects and terminals may live outside the workspace, so
    /// it is not resolved against the workspace root.
    fn check_absolute(&self, extern_name: &str, path: &str) -> Result<(), PolicyViolation> {
        self.check_text(extern_name, path, self.max_path_bytes)?;
        Self::check_non_empty(extern_name, path)?;
        let p = Path::new(path);
        let plain = p.is_absolute()
            && p.components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        if !plain {
            return Err(PolicyViolation::NotAbsolute {
                extern_name: extern_name.to_owned(),
                path: path.to_owned(),
            });
        }
        Ok(())
    }

    /// A positive pull or merge request number.
    fn check_review_number(extern_name: &str, number: i64) -> Result<(), PolicyViolation> {
        if number > 0 {
            Ok(())
        } else {
            Err(PolicyViolation::InvalidReviewNumber {
                extern_name: extern_name.to_owned(),
                number,
            })
        }
    }

    /// A branch name git would accept, by its plainest rules: a bounded token that does
    /// not start with `-` (so no tool can read it as an option) and has no `..` and none
    /// of the characters git reserves.
    fn check_branch(&self, extern_name: &str, branch: &str) -> Result<(), PolicyViolation> {
        self.check_token(extern_name, branch)?;
        let reserved = |c: char| matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\');
        if branch.starts_with('-') || branch.contains("..") || branch.contains(reserved) {
            // Bound the echoed value: it is plugin-controlled.
            let branch = branch.chars().take(64).collect();
            return Err(PolicyViolation::InvalidBranch {
                extern_name: extern_name.to_owned(),
                branch,
            });
        }
        Ok(())
    }

    /// Check a toast from `editor.notify`, given how many this run already emitted: a known
    /// severity, a non-empty single-line title and a detail within the message limits, no
    /// NUL bytes, and an `action_cmd` that is empty or one command token.
    pub fn check_toast(&self, toast: &UiToast, emitted: usize) -> Result<(), PolicyViolation> {
        const NAME: &str = "editor.notify";
        if emitted >= self.max_toasts_per_call {
            return Err(PolicyViolation::TooManyToasts {
                limit: self.max_toasts_per_call,
            });
        }
        if !TOAST_SEVERITIES.contains(&toast.severity.as_str()) {
            // Bound the echoed value: it is plugin-controlled.
            let severity = toast.severity.chars().take(32).collect();
            return Err(PolicyViolation::UnknownSeverity(severity));
        }
        self.check_text(NAME, &toast.title, self.max_spec_bytes)?;
        Self::check_non_empty(NAME, &toast.title)?;
        if toast.title.chars().any(char::is_control) {
            return Err(PolicyViolation::InvalidCharacters {
                extern_name: NAME.to_owned(),
            });
        }
        self.check_text(NAME, &toast.detail, self.max_message_bytes)?;
        if !toast.action_cmd.is_empty() {
            self.check_token(NAME, &toast.action_cmd)?;
        }
        Ok(())
    }

    /// Check `write` against the policy, given the writes already queued in this run.
    pub fn check(
        &self,
        write: &QueuedWrite,
        queued: &[QueuedWrite],
        snap: &dyn HostDataProvider,
    ) -> Result<(), PolicyViolation> {
        self.admit(write.clone(), queued, snap).map(|_| ())
    }

    /// Check `write` like [`Self::check`] and return it with every path argument replaced
    /// by its verified, workspace-relative form ([`ResolvedPath::relative`]).
    pub fn admit(
        &self,
        mut write: QueuedWrite,
        queued: &[QueuedWrite],
        snap: &dyn HostDataProvider,
    ) -> Result<QueuedWrite, PolicyViolation> {
        if queued.len() >= self.max_writes_per_call {
            return Err(PolicyViolation::TooManyWrites {
                limit: self.max_writes_per_call,
            });
        }
        let name = write.extern_name();
        if write.is_layout() {
            let layout_writes = queued.iter().filter(|w| w.is_layout()).count();
            if layout_writes >= self.max_layout_writes_per_call {
                return Err(PolicyViolation::TooManyLayoutWrites {
                    limit: self.max_layout_writes_per_call,
                });
            }
        }
        // `apply_edits` is a whole change set: it cannot share a run with another edit.
        let batch_queued = queued
            .iter()
            .any(|w| matches!(w, QueuedWrite::ApplyEdits(_)));
        let conflicting = match &write {
            QueuedWrite::ApplyEdits(_) => queued.iter().any(QueuedWrite::is_edit),
            QueuedWrite::ProposeEdit { .. } => batch_queued,
            _ => false,
        };
        if conflicting {
            return Err(PolicyViolation::ConflictingEdits {
                extern_name: name.to_owned(),
            });
        }
        if write.is_storage() {
            let storage_writes = queued.iter().filter(|w| w.is_storage()).count();
            if storage_writes >= self.max_storage_writes_per_call {
                return Err(PolicyViolation::TooManyStorageWrites {
                    limit: self.max_storage_writes_per_call,
                });
            }
        }
        if write.is_forge() {
            let forge_writes = queued.iter().filter(|w| w.is_forge()).count();
            if forge_writes >= self.max_forge_writes_per_call {
                return Err(PolicyViolation::TooManyForgeWrites {
                    limit: self.max_forge_writes_per_call,
                });
            }
        }
        if write.is_data() {
            let requests = queued.iter().filter(|w| w.is_data()).count();
            if requests >= MAX_DATA_REQUESTS_PER_RUN {
                return Err(PolicyViolation::TooManyDataRequests {
                    limit: MAX_DATA_REQUESTS_PER_RUN,
                });
            }
        }
        if write.is_signal() {
            let signals = queued.iter().filter(|w| w.is_signal()).count();
            if signals >= self.max_signals_per_call {
                return Err(PolicyViolation::TooManySignals {
                    limit: self.max_signals_per_call,
                });
            }
        }
        match &mut write {
            QueuedWrite::ProposeEdit {
                buffer_id,
                start_byte,
                end_byte,
                insert,
            } => {
                if *buffer_id != snap.buffer_id() {
                    return Err(PolicyViolation::WrongBuffer {
                        expected: snap.buffer_id(),
                        found: *buffer_id,
                    });
                }
                let edits = queued
                    .iter()
                    .filter(|w| matches!(w, QueuedWrite::ProposeEdit { .. }))
                    .count();
                if edits >= self.max_edits_per_call {
                    return Err(PolicyViolation::TooManyEdits {
                        limit: self.max_edits_per_call,
                    });
                }
                if insert.len() > self.max_edit_bytes {
                    return Err(PolicyViolation::EditTooLarge {
                        bytes: insert.len(),
                        limit: self.max_edit_bytes,
                    });
                }
                let past_end = snap.buffer().len_bytes().is_some_and(|len| *end_byte > len);
                if start_byte > end_byte || past_end {
                    return Err(PolicyViolation::InvalidRange {
                        start: i64::try_from(*start_byte).unwrap_or(i64::MAX),
                        end: i64::try_from(*end_byte).unwrap_or(i64::MAX),
                    });
                }
            }
            // An empty path means "the active buffer".
            QueuedWrite::JumpTo { path, .. } if path.is_empty() => {}
            QueuedWrite::JumpTo { path, .. }
            | QueuedWrite::OpenFile { path }
            | QueuedWrite::GitStage { path }
            | QueuedWrite::GitUnstage { path } => {
                let resolved = self.resolve_path(name, path)?;
                *path = resolved.relative.to_string_lossy().into_owned();
            }
            QueuedWrite::SwitchProjection { kind } => {
                if !PROJECTIONS.contains(&kind.as_str()) {
                    return Err(PolicyViolation::UnknownProjection(kind.clone()));
                }
            }
            QueuedWrite::SetStatus { message } | QueuedWrite::GitCommit { message } => {
                self.check_message(name, message)?;
            }
            QueuedWrite::RequestWork(req) => {
                if req.id.is_empty() || req.kind.is_empty() {
                    return Err(PolicyViolation::EmptyArgument {
                        extern_name: name.to_owned(),
                    });
                }
                self.check_message(name, &req.payload_json)?;
            }
            QueuedWrite::TerminalOpen { cwd, command } => {
                // `""` means the project root; anything else must be a plain absolute path.
                if !cwd.is_empty() {
                    self.check_absolute(name, cwd)?;
                }
                self.check_text(name, command, self.max_terminal_input_bytes)?;
            }
            QueuedWrite::TerminalSend { input } => {
                self.check_text(name, input, self.max_terminal_input_bytes)?;
                if input.is_empty() {
                    return Err(PolicyViolation::EmptyArgument {
                        extern_name: name.to_owned(),
                    });
                }
            }
            QueuedWrite::SwitchProject { path } => self.check_absolute(name, path)?,
            QueuedWrite::AgentControl {
                action,
                task_id,
                payload,
            } => {
                Self::check_action(name, action, AGENT_CONTROL_ACTIONS)?;
                if !task_id.is_empty() {
                    self.check_token(name, task_id)?;
                }
                self.check_text(name, payload, self.max_message_bytes)?;
                match action.as_str() {
                    "follow" if payload != "on" && payload != "off" => {
                        return Err(PolicyViolation::UnknownAction {
                            extern_name: name.to_owned(),
                            action: format!("follow {payload}"),
                        });
                    }
                    "new_task" => Self::check_non_empty(name, payload)?,
                    "focus" | "stop" | "approve" | "reject" | "retry" => {
                        Self::check_non_empty(name, task_id)?;
                    }
                    _ => {}
                }
            }
            QueuedWrite::PluginManage { action, spec } => {
                Self::check_action(name, action, PLUGIN_MANAGE_ACTIONS)?;
                self.check_token(name, spec)?;
            }
            QueuedWrite::ForgeCreate {
                title, body, base, ..
            } => {
                self.check_text(name, title, self.max_spec_bytes)?;
                Self::check_non_empty(name, title)?;
                if title.chars().any(char::is_control) {
                    return Err(PolicyViolation::InvalidCharacters {
                        extern_name: name.to_owned(),
                    });
                }
                self.check_text(name, body, self.max_message_bytes)?;
                // `""` means the repository's default branch.
                if !base.is_empty() {
                    self.check_branch(name, base)?;
                }
            }
            QueuedWrite::ForgeReview {
                number,
                verdict,
                body,
            } => {
                Self::check_review_number(name, *number)?;
                Self::check_action(name, verdict, FORGE_REVIEW_VERDICTS)?;
                self.check_text(name, body, self.max_message_bytes)?;
                // Forges refuse a change request or a comment without text.
                if verdict != "approve" {
                    Self::check_non_empty(name, body)?;
                }
            }
            QueuedWrite::ForgeCheckout { number } => Self::check_review_number(name, *number)?,
            QueuedWrite::SetSelections(change) => {
                Self::check_buffer(change.buffer_id, snap)?;
                self.check_selections(&change.ranges, None)?;
            }
            QueuedWrite::ApplyEdits(batch) => self.check_batch(batch, snap)?,
            QueuedWrite::SplitPane { axis, buffer_id } => {
                if !SPLIT_AXES.contains(&axis.as_str()) {
                    return Err(PolicyViolation::UnknownSplitAxis(axis.clone()));
                }
                if *buffer_id < -1 {
                    return Err(PolicyViolation::InvalidId {
                        extern_name: name.to_owned(),
                        id: *buffer_id,
                    });
                }
            }
            QueuedWrite::FocusPane { pane_id: id } | QueuedWrite::ShowBuffer { buffer_id: id } => {
                if *id < 0 {
                    return Err(PolicyViolation::InvalidId {
                        extern_name: name.to_owned(),
                        id: *id,
                    });
                }
            }
            QueuedWrite::StorageSet { key, value } => {
                Self::check_storage_key(name, key)?;
                if value.len() > MAX_STORAGE_VALUE_BYTES {
                    return Err(PolicyViolation::ArgumentTooLong {
                        extern_name: name.to_owned(),
                        bytes: value.len(),
                        limit: MAX_STORAGE_VALUE_BYTES,
                    });
                }
            }
            QueuedWrite::StorageRemove { key } => Self::check_storage_key(name, key)?,
            QueuedWrite::CallOriginal => {
                if queued
                    .iter()
                    .any(|w| matches!(w, QueuedWrite::CallOriginal))
                {
                    return Err(PolicyViolation::DuplicateCallOriginal);
                }
            }
            QueuedWrite::EmitSignal {
                topic,
                payload_json,
            } => {
                if !is_valid_signal_topic(topic) {
                    return Err(PolicyViolation::InvalidSignalTopic {
                        extern_name: name.to_owned(),
                    });
                }
                self.check_text(name, payload_json, self.max_message_bytes)?;
            }
            QueuedWrite::ReadWorkspaceFile { id, path } => {
                Self::check_data_id(name, id)?;
                self.check_text(name, path, self.max_path_bytes)?;
                let resolved = self.resolve_path(name, path)?;
                if resolved.relative == Path::new(".") {
                    return Err(PolicyViolation::PathOutsideWorkspace {
                        extern_name: name.to_owned(),
                        path: path.clone(),
                    });
                }
                *path = resolved.relative.to_string_lossy().into_owned();
            }
            QueuedWrite::FetchHttps { id, url } => {
                Self::check_data_id(name, id)?;
                let parsed =
                    HttpsUrl::parse(url).map_err(|reason| PolicyViolation::InvalidDataRequest {
                        extern_name: name.to_owned(),
                        reason,
                    })?;
                *url = parsed.to_url();
            }
        }
        Ok(write)
    }

    fn check_data_id(extern_name: &str, id: &str) -> Result<(), PolicyViolation> {
        check_request_id(id).map_err(|reason| PolicyViolation::InvalidDataRequest {
            extern_name: extern_name.to_owned(),
            reason,
        })
    }

    fn check_storage_key(extern_name: &str, key: &str) -> Result<(), PolicyViolation> {
        if is_valid_storage_key(key) {
            Ok(())
        } else {
            Err(PolicyViolation::InvalidStorageKey {
                extern_name: extern_name.to_owned(),
            })
        }
    }
}

// ---------------------------------------------------------------------------------------
// Broker: answers one run's host calls
// ---------------------------------------------------------------------------------------

/// Whether a run may queue writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAccess {
    /// Writes are checked against the policy and queued (`update`, `work`).
    Transactional,
    /// Every write is refused with `false` (`init`, `view`, `migrate`).
    Denied,
}

/// Answers reads from the provider and captures writes for one run.
pub(crate) struct Broker<'a> {
    snap: &'a dyn HostDataProvider,
    policy: &'a PluginBrokerPolicy,
    access: WriteAccess,
    /// Whether `editor.call_original` is allowed in this run (`instead` advice only).
    allow_original: bool,
    pub(crate) writes: Vec<QueuedWrite>,
    /// Toasts from `editor.notify`, in call order. Transactional like `writes`.
    pub(crate) toasts: Vec<UiToast>,
    pub(crate) rejected: Vec<PolicyViolation>,
    /// `editor.list_dir` calls answered from the provider in this run.
    dir_listings: usize,
    /// `editor.syntax_query` calls made in this run, answered or not.
    syntax_queries: usize,
}

fn arg<T: HostCodec>(name: &str, args: &[HostValue], idx: usize) -> Result<T, HostError> {
    let value = args
        .get(idx)
        .ok_or_else(|| HostError::new(format!("{name}: missing argument {idx}")))?;
    T::from_host_value(value).map_err(|e| HostError::new(format!("{name}: argument {idx}: {e}")))
}

fn text(s: Cow<'_, str>) -> HostValue {
    HostValue::String(s.into_owned())
}

fn int(n: usize) -> HostValue {
    HostValue::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

impl<'a> Broker<'a> {
    pub(crate) fn new(
        snap: &'a dyn HostDataProvider,
        policy: &'a PluginBrokerPolicy,
        access: WriteAccess,
    ) -> Self {
        Self {
            snap,
            policy,
            access,
            allow_original: false,
            writes: Vec::new(),
            toasts: Vec::new(),
            rejected: Vec::new(),
            dir_listings: 0,
            syntax_queries: 0,
        }
    }

    pub(crate) const fn allow_original(mut self, allow: bool) -> Self {
        self.allow_original = allow;
        self
    }

    /// Answer the extern `name`. Reads return data, writes return `Bool`, and unknown
    /// externs or malformed arguments are host errors (they trap the run).
    pub(crate) fn answer(
        &mut self,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        let s = self.snap;
        let value = match name {
            "editor.buffer_id" => HostValue::Int(s.buffer_id()),
            "editor.buffer_kind" => text(s.buffer_kind()),
            "editor.buffer_path" => text(s.buffer_path()),
            "editor.line_count" => int(s.buffer().line_count()),
            "editor.cursor_line" => HostValue::Int(s.cursor_line()),
            "editor.line_text" => {
                let index: i64 = arg(name, args, 0)?;
                let line = usize::try_from(index)
                    .ok()
                    .and_then(|i| s.buffer().line_text(i))
                    .map(Cow::into_owned);
                line.to_host_value()
            }
            "editor.line_ending" => {
                let index: i64 = arg(name, args, 0)?;
                text(
                    usize::try_from(index)
                        .map(|i| s.buffer().line_ending(i))
                        .unwrap_or_default(),
                )
            }
            "editor.line_start_byte" => {
                let index: i64 = arg(name, args, 0)?;
                let start = usize::try_from(index)
                    .ok()
                    .and_then(|i| s.buffer().line_start_byte(i));
                start.map_or(HostValue::Int(-1), int)
            }
            "editor.symbols_json" => text(s.symbols_json()),
            "editor.diagnostics_json" => text(s.diagnostics_json()),
            "editor.git_status_json" => text(s.git_status_json()),
            "editor.git_diff_json" => {
                let path: String = arg(name, args, 0)?;
                text(s.git_diff_json(&path).unwrap_or(Cow::Borrowed("")))
            }
            "editor.vault_graph_json" => text(s.vault_graph_json()),
            "editor.org_agenda_json" => text(s.org_agenda_json()),
            "editor.terminal_snapshot_json" => text(s.terminal_snapshot_json()),
            "editor.projects_json" => text(s.projects_json()),
            "editor.agent_activity_json" => text(s.agent_activity_json()),
            "editor.agent_providers_json" => text(s.agent_providers_json()),
            "editor.agent_threads_json" => text(s.agent_threads_json()),
            "editor.cursor_byte" => HostValue::Int(s.cursor_byte().max(0)),
            "editor.buffer_revision" => HostValue::Int(s.buffer_revision().max(0)),
            "editor.selections_json" => text(s.selections_json()),
            "editor.workspace_json" => text(s.workspace_json()),
            "editor.appearance" => {
                let kind: String = arg(name, args, 0)?;
                HostValue::List(
                    s.appearance(&kind)
                        .iter()
                        .map(HostCodec::to_host_value)
                        .collect(),
                )
            }
            "editor.stats_json" => {
                let period: String = arg(name, args, 0)?;
                text(s.stats_json(stats_period(&period)))
            }
            "editor.plugins_registry_json" => text(s.plugins_registry_json()),
            "editor.storage_get" => {
                let key: String = arg(name, args, 0)?;
                self.storage_get(&key).to_host_value()
            }
            "editor.list_dir" => {
                let path: String = arg(name, args, 0)?;
                HostValue::String(self.list_dir(name, &path))
            }
            "editor.syntax_query" => {
                let query: String = arg(name, args, 0)?;
                HostValue::String(self.syntax_query(&query).to_json())
            }
            "editor.forge_list_json" => HostValue::String(s.forge_list_json()),
            "editor.forge_detail_json" => {
                let number: i64 = arg(name, args, 0)?;
                // Review numbers start at 1; anything else names no review.
                let detail = if number > 0 {
                    s.forge_detail_json(number)
                } else {
                    String::new()
                };
                HostValue::String(detail)
            }
            "editor.notify" => {
                let toast = UiToast {
                    severity: arg(name, args, 0)?,
                    title: arg(name, args, 1)?,
                    detail: arg(name, args, 2)?,
                    action_cmd: arg(name, args, 3)?,
                };
                HostValue::Bool(self.notify(name, toast))
            }
            _ => return self.write(name, args).map(HostValue::Bool),
        };
        Ok(value)
    }

    /// Answer `editor.syntax_query`: charge the run's query budget, parse and check the
    /// query against the pinned buffer, and refuse another revision, so the provider only
    /// sees well-formed questions about the text this run reads. Never a host error: a
    /// refused query answers its status and reason.
    fn syntax_query(&mut self, json: &str) -> SyntaxQueryResult {
        let s = self.snap;
        let (buffer_id, revision) = (s.buffer_id(), s.buffer_revision().max(0));
        let refuse =
            |status, error: String| SyntaxQueryResult::refused(status, buffer_id, revision, error);
        if self.syntax_queries >= MAX_SYNTAX_QUERIES_PER_RUN {
            return refuse(
                SyntaxQueryStatus::Budget,
                format!("a run may make {MAX_SYNTAX_QUERIES_PER_RUN} syntax queries"),
            );
        }
        self.syntax_queries += 1;
        let query = match SyntaxQuery::from_json(json) {
            Ok(query) => query,
            Err(e) => return refuse(SyntaxQueryStatus::Invalid, e),
        };
        if query.revision != 0 && query.revision != revision {
            return refuse(
                SyntaxQueryStatus::Stale,
                format!(
                    "query is for revision {}, the buffer is at {revision}",
                    query.revision
                ),
            );
        }
        // Views without a cheap length (test fixtures) leave the bound to the provider,
        // which clamps to the text its tree was parsed from.
        let len = s.buffer().len_bytes().unwrap_or(usize::MAX);
        let checked = match query.check(len) {
            Ok(checked) => checked,
            Err(e) => return refuse(SyntaxQueryStatus::Invalid, e),
        };
        let mut result = s.syntax_query(&checked);
        if result.nodes.len() > checked.limit {
            result.nodes.truncate(checked.limit);
            result.truncated = true;
        }
        result
    }

    /// Answer `editor.list_dir`: `""` and `"."` are the workspace root; any other path
    /// must resolve inside the workspace. A refused path or a run past its listing budget
    /// answers an empty listing and records why.
    fn list_dir(&mut self, name: &str, path: &str) -> String {
        let limit = self.policy.max_dir_listings_per_call;
        if self.dir_listings >= limit {
            // Record the refusal once, however often the plugin keeps asking.
            if self.dir_listings == limit {
                self.rejected
                    .push(PolicyViolation::TooManyDirListings { limit });
                self.dir_listings = limit.saturating_add(1);
            }
            return EMPTY_DIR_LISTING_JSON.to_owned();
        }
        let dir = if path.is_empty() {
            String::new()
        } else {
            let checked = self
                .policy
                .check_text(name, path, self.policy.max_path_bytes)
                .and_then(|()| self.policy.resolve_path(name, path));
            match checked {
                Ok(resolved) if resolved.relative == Path::new(".") => String::new(),
                Ok(resolved) => resolved.relative.to_string_lossy().into_owned(),
                Err(violation) => {
                    self.rejected.push(violation);
                    return EMPTY_DIR_LISTING_JSON.to_owned();
                }
            }
        };
        self.dir_listings += 1;
        self.snap.list_dir(&dir)
    }

    /// Answer `editor.storage_get`: the run's own latest queued write to `key` wins over
    /// the committed value, so a run reads what it wrote. An invalid key answers `None`.
    fn storage_get(&self, key: &str) -> Option<String> {
        if !is_valid_storage_key(key) {
            return None;
        }
        for write in self.writes.iter().rev() {
            match write {
                QueuedWrite::StorageSet { key: k, value } if k == key => {
                    return Some(value.clone());
                }
                QueuedWrite::StorageRemove { key: k } if k == key => return None,
                _ => {}
            }
        }
        self.snap.storage_get(key)
    }

    /// Answer `editor.notify`: collect the toast when the export may write and the toast
    /// passes [`PluginBrokerPolicy::check_toast`].
    fn notify(&mut self, name: &str, toast: UiToast) -> bool {
        if self.access == WriteAccess::Denied {
            return self.reject(PolicyViolation::WritesDenied {
                extern_name: name.to_owned(),
            });
        }
        match self.policy.check_toast(&toast, self.toasts.len()) {
            Ok(()) => {
                self.toasts.push(toast);
                true
            }
            Err(violation) => self.reject(violation),
        }
    }

    fn write(&mut self, name: &str, args: &[HostValue]) -> Result<bool, HostError> {
        let decoded = match decode_write(name, args)? {
            Ok(write) => write,
            Err(violation) => return Ok(self.reject(violation)),
        };
        if self.access == WriteAccess::Denied {
            return Ok(self.reject(PolicyViolation::WritesDenied {
                extern_name: name.to_owned(),
            }));
        }
        if matches!(decoded, QueuedWrite::CallOriginal) && !self.allow_original {
            return Ok(self.reject(PolicyViolation::CallOriginalNotAllowed));
        }
        match self.policy.admit(decoded, &self.writes, self.snap) {
            Ok(admitted) => {
                self.writes.push(admitted);
                Ok(true)
            }
            Err(violation) => Ok(self.reject(violation)),
        }
    }

    fn reject(&mut self, violation: PolicyViolation) -> bool {
        self.rejected.push(violation);
        false
    }
}

/// Decode a write extern call. The outer error is a malformed call (traps); the inner
/// error is a well-typed but invalid argument (refused with `false`).
fn decode_write(
    name: &str,
    args: &[HostValue],
) -> Result<Result<QueuedWrite, PolicyViolation>, HostError> {
    let string = |idx| arg::<String>(name, args, idx);
    let write = match name {
        "editor.propose_edit" => {
            let buffer_id: i64 = arg(name, args, 0)?;
            let start: i64 = arg(name, args, 1)?;
            let end: i64 = arg(name, args, 2)?;
            let insert = string(3)?;
            match (usize::try_from(start), usize::try_from(end)) {
                (Ok(start_byte), Ok(end_byte)) => QueuedWrite::ProposeEdit {
                    buffer_id,
                    start_byte,
                    end_byte,
                    insert,
                },
                _ => return Ok(Err(PolicyViolation::InvalidRange { start, end })),
            }
        }
        "editor.jump_to" => {
            let path = string(0)?;
            let line: i64 = arg(name, args, 1)?;
            match usize::try_from(line) {
                Ok(line) => QueuedWrite::JumpTo { path, line },
                Err(_) => return Ok(Err(PolicyViolation::NegativeLine(line))),
            }
        }
        "editor.open_file" => QueuedWrite::OpenFile { path: string(0)? },
        "editor.switch_projection" => QueuedWrite::SwitchProjection { kind: string(0)? },
        "editor.set_status" => QueuedWrite::SetStatus {
            message: string(0)?,
        },
        "editor.request_work" => QueuedWrite::RequestWork(arg(name, args, 0)?),
        "editor.git_stage" => QueuedWrite::GitStage { path: string(0)? },
        "editor.git_unstage" => QueuedWrite::GitUnstage { path: string(0)? },
        "editor.git_commit" => QueuedWrite::GitCommit {
            message: string(0)?,
        },
        "editor.terminal_open" => QueuedWrite::TerminalOpen {
            cwd: string(0)?,
            command: string(1)?,
        },
        "editor.terminal_send" => QueuedWrite::TerminalSend { input: string(0)? },
        "editor.switch_project" => QueuedWrite::SwitchProject { path: string(0)? },
        "editor.agent_control" => QueuedWrite::AgentControl {
            action: string(0)?,
            task_id: string(1)?,
            payload: string(2)?,
        },
        "editor.plugin_manage" => QueuedWrite::PluginManage {
            action: string(0)?,
            spec: string(1)?,
        },
        "editor.forge_create" => QueuedWrite::ForgeCreate {
            title: string(0)?,
            body: string(1)?,
            base: string(2)?,
            draft: arg(name, args, 3)?,
        },
        "editor.forge_review" => QueuedWrite::ForgeReview {
            number: arg(name, args, 0)?,
            verdict: string(1)?,
            body: string(2)?,
        },
        "editor.forge_checkout" => QueuedWrite::ForgeCheckout {
            number: arg(name, args, 0)?,
        },
        "editor.set_selections" => match decode_payload(name, &string(0)?) {
            Ok(change) => QueuedWrite::SetSelections(change),
            Err(violation) => return Ok(Err(violation)),
        },
        "editor.apply_edits" => match decode_payload(name, &string(0)?) {
            Ok(batch) => QueuedWrite::ApplyEdits(batch),
            Err(violation) => return Ok(Err(violation)),
        },
        "editor.split_pane" => QueuedWrite::SplitPane {
            axis: string(0)?,
            buffer_id: arg(name, args, 1)?,
        },
        "editor.focus_pane" => QueuedWrite::FocusPane {
            pane_id: arg(name, args, 0)?,
        },
        "editor.show_buffer" => QueuedWrite::ShowBuffer {
            buffer_id: arg(name, args, 0)?,
        },
        "editor.storage_set" => QueuedWrite::StorageSet {
            key: string(0)?,
            value: string(1)?,
        },
        "editor.storage_remove" => QueuedWrite::StorageRemove { key: string(0)? },
        "editor.emit_signal" => QueuedWrite::EmitSignal {
            topic: string(0)?,
            payload_json: string(1)?,
        },
        "editor.read_workspace_file" => QueuedWrite::ReadWorkspaceFile {
            id: string(0)?,
            path: string(1)?,
        },
        "editor.fetch_https" => QueuedWrite::FetchHttps {
            id: string(0)?,
            url: string(1)?,
        },
        "editor.call_original" => QueuedWrite::CallOriginal,
        other => return Err(HostError::new(format!("unknown host call `{other}`"))),
    };
    Ok(Ok(write))
}

/// Largest JSON payload `set_selections` or `apply_edits` decodes.
const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Decode a JSON record argument; a malformed one is refused, not trapped, because the
/// plugin may have built it from data.
fn decode_payload<T: serde::de::DeserializeOwned>(
    name: &str,
    json: &str,
) -> Result<T, PolicyViolation> {
    if json.len() > MAX_PAYLOAD_BYTES {
        return Err(PolicyViolation::ArgumentTooLong {
            extern_name: name.to_owned(),
            bytes: json.len(),
            limit: MAX_PAYLOAD_BYTES,
        });
    }
    serde_json::from_str(json).map_err(|e| PolicyViolation::MalformedPayload {
        extern_name: name.to_owned(),
        detail: e.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> PluginBrokerPolicy {
        PluginBrokerPolicy::for_workspace("/work/repo")
    }

    #[test]
    fn paths_must_stay_inside_the_workspace() {
        let p = policy();
        for ok in [
            "src/main.rs",
            "./README.md",
            "/work/repo/src/lib.rs",
            "a/b/c",
        ] {
            assert_eq!(p.check_path("editor.open_file", ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            "../../etc/passwd",
            "src/../../secret",
            "/etc/passwd",
            "/work/repo/../other",
            "/work/repository/x",
        ] {
            assert!(p.check_path("editor.open_file", bad).is_err(), "{bad}");
        }
        let unscoped = PluginBrokerPolicy::default();
        assert!(unscoped.check_path("editor.git_stage", "/tmp/x").is_err());
        assert!(unscoped.check_path("editor.git_stage", "x").is_ok());
    }

    #[test]
    fn accepted_paths_are_normalized_to_workspace_relative_form() {
        let p = policy();
        let rel = |path: &str| {
            p.resolve_path("editor.open_file", path)
                .unwrap()
                .relative
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(rel("./src/./main.rs"), "src/main.rs");
        assert_eq!(rel("/work/repo/src/lib.rs"), "src/lib.rs");
        assert_eq!(rel("/work/repo"), ".");
        let snap = HostSnapshot::default();
        let admitted = p
            .admit(
                QueuedWrite::GitStage {
                    path: "/work/repo/./a.rs".to_owned(),
                },
                &[],
                &snap,
            )
            .unwrap();
        assert_eq!(
            admitted,
            QueuedWrite::GitStage {
                path: "a.rs".to_owned()
            }
        );
    }

    /// A fresh directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("zeile-bridge-{}-{label}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape_the_workspace() {
        use std::os::unix::fs::symlink;

        let outside = Scratch::new("outside");
        let secret = outside.0.join("secret.txt");
        std::fs::write(&secret, "secret").unwrap();
        let ws = Scratch::new("ws");
        std::fs::create_dir_all(ws.0.join("src")).unwrap();
        std::fs::write(ws.0.join("src/real.rs"), "fn main() {}").unwrap();
        symlink(&secret, ws.0.join("leak.txt")).unwrap();
        symlink(&outside.0, ws.0.join("outdir")).unwrap();
        symlink("/etc/hosts", ws.0.join("hosts")).unwrap();
        symlink(outside.0.join("missing.txt"), ws.0.join("dangling")).unwrap();
        symlink(ws.0.join("src/real.rs"), ws.0.join("inner.rs")).unwrap();

        let p = PluginBrokerPolicy::for_workspace(&ws.0);
        let abs = |name: &str| ws.0.join(name).to_string_lossy().into_owned();
        for bad in [
            "leak.txt".to_owned(),
            "hosts".to_owned(),
            "outdir/secret.txt".to_owned(),
            "outdir/new-file.txt".to_owned(),
            "dangling".to_owned(),
            abs("leak.txt"),
            abs("outdir/secret.txt"),
        ] {
            assert!(
                matches!(
                    p.check_path("editor.open_file", &bad),
                    Err(PolicyViolation::PathOutsideWorkspace { .. })
                ),
                "{bad} must be rejected"
            );
        }

        let inner = p.resolve_path("editor.git_stage", "inner.rs").unwrap();
        assert_eq!(inner.relative, PathBuf::from("inner.rs"));
        let real_root = std::fs::canonicalize(&ws.0).unwrap();
        assert_eq!(inner.canonical, Some(real_root.join("src/real.rs")));
        let fresh = p
            .resolve_path("editor.open_file", "src/new/file.rs")
            .unwrap();
        assert_eq!(fresh.canonical, Some(real_root.join("src/new/file.rs")));
        assert_eq!(
            p.check_path("editor.open_file", &abs("src/real.rs")),
            Ok(())
        );

        // A workspace root reached through a symlink accepts both spellings.
        let alias_dir = Scratch::new("alias");
        let alias = alias_dir.0.join("ws");
        symlink(&ws.0, &alias).unwrap();
        let via_alias = PluginBrokerPolicy::for_workspace(&alias);
        let alias_path = alias.join("src/real.rs").to_string_lossy().into_owned();
        assert_eq!(
            via_alias
                .resolve_path("editor.open_file", &alias_path)
                .unwrap()
                .relative,
            PathBuf::from("src/real.rs")
        );
        let real_path = real_root.join("src/real.rs").to_string_lossy().into_owned();
        assert!(via_alias.check_path("editor.open_file", &real_path).is_ok());
        assert!(
            via_alias
                .check_path("editor.open_file", "leak.txt")
                .is_err()
        );
    }

    #[test]
    fn edits_are_bounded() {
        let p = PluginBrokerPolicy {
            max_edits_per_call: 1,
            max_edit_bytes: 4,
            ..policy()
        };
        let mut snap = HostSnapshot::from_lines(["abc"]);
        snap.buffer_id = 7;
        let edit = |id, start, end, insert: &str| QueuedWrite::ProposeEdit {
            buffer_id: id,
            start_byte: start,
            end_byte: end,
            insert: insert.to_owned(),
        };
        assert_eq!(p.check(&edit(7, 0, 1, "x"), &[], &snap), Ok(()));
        assert!(matches!(
            p.check(&edit(8, 0, 1, "x"), &[], &snap),
            Err(PolicyViolation::WrongBuffer { .. })
        ));
        assert!(matches!(
            p.check(&edit(7, 2, 1, "x"), &[], &snap),
            Err(PolicyViolation::InvalidRange { .. })
        ));
        assert!(matches!(
            p.check(&edit(7, 0, 0, "xxxxx"), &[], &snap),
            Err(PolicyViolation::EditTooLarge { .. })
        ));
        assert!(matches!(
            p.check(&edit(7, 0, 0, "x"), &[edit(7, 0, 0, "y")], &snap),
            Err(PolicyViolation::TooManyEdits { .. })
        ));
    }

    #[test]
    fn vault_and_org_externs_answer_from_the_snapshot() {
        let policy = policy();
        let mut snap = HostSnapshot::default();
        let answer = |snap: &HostSnapshot, name: &str| {
            Broker::new(snap, &policy, WriteAccess::Denied)
                .answer(name, &[])
                .unwrap()
        };
        let text = |s: &str| HostValue::String(s.to_owned());
        assert_eq!(
            answer(&snap, "editor.vault_graph_json"),
            text(EMPTY_VAULT_GRAPH_JSON)
        );
        assert_eq!(answer(&snap, "editor.org_agenda_json"), text("[]"));
        snap.vault_graph_json = r#"{"nodes":[{"id":"a"}],"edges":[]}"#.to_owned();
        snap.org_agenda_json = r#"[{"path":"a.org"}]"#.to_owned();
        assert_eq!(
            answer(&snap, "editor.vault_graph_json"),
            text(&snap.vault_graph_json)
        );
        assert_eq!(
            answer(&snap, "editor.org_agenda_json"),
            text(&snap.org_agenda_json)
        );

        /// A provider that only implements the required methods gets empty defaults.
        struct Minimal(Vec<String>);
        impl HostDataProvider for Minimal {
            fn buffer_id(&self) -> i64 {
                0
            }
            fn buffer_kind(&self) -> Cow<'_, str> {
                Cow::Borrowed("code")
            }
            fn buffer_path(&self) -> Cow<'_, str> {
                Cow::Borrowed("")
            }
            fn cursor_line(&self) -> i64 {
                0
            }
            fn buffer(&self) -> &dyn BufferReadView {
                &self.0
            }
            fn symbols_json(&self) -> Cow<'_, str> {
                Cow::Borrowed("[]")
            }
            fn diagnostics_json(&self) -> Cow<'_, str> {
                Cow::Borrowed("[]")
            }
            fn git_status_json(&self) -> Cow<'_, str> {
                Cow::Borrowed("[]")
            }
            fn git_diff_json(&self, _path: &str) -> Option<Cow<'_, str>> {
                None
            }
        }
        let minimal = Minimal(Vec::new());
        assert_eq!(minimal.vault_graph_json(), EMPTY_VAULT_GRAPH_JSON);
        assert_eq!(minimal.org_agenda_json(), "[]");
        // A host that knows no forge answers like one without a forge tool.
        assert_eq!(minimal.forge_list_json(), EMPTY_FORGE_LIST_JSON);
        // A host that tracks no providers or threads answers decodable empty payloads.
        assert_eq!(minimal.agent_providers_json(), EMPTY_AGENT_PROVIDERS_JSON);
        assert_eq!(minimal.agent_threads_json(), EMPTY_AGENT_THREADS_JSON);
        let threads: zeile_protocol::AgentThreads =
            serde_json::from_str(EMPTY_AGENT_THREADS_JSON).unwrap();
        assert_eq!(threads, zeile_protocol::AgentThreads::default());
        assert_eq!(
            serde_json::to_string(&zeile_protocol::AgentThreads::default()).unwrap(),
            EMPTY_AGENT_THREADS_JSON
        );
        assert_eq!(minimal.forge_detail_json(42), "");
    }

    #[test]
    fn workbench_externs_answer_from_the_snapshot_with_safe_defaults() {
        let policy = policy();
        let text = |s: &str| HostValue::String(s.to_owned());
        let answer = |snap: &HostSnapshot, name: &str, args: &[HostValue]| {
            Broker::new(snap, &policy, WriteAccess::Denied)
                .answer(name, args)
                .unwrap()
        };
        let mut snap = HostSnapshot::default();
        assert_eq!(
            answer(&snap, "editor.terminal_snapshot_json", &[]),
            text(EMPTY_TERMINAL_SNAPSHOT_JSON)
        );
        assert_eq!(answer(&snap, "editor.projects_json", &[]), text("[]"));
        assert_eq!(
            answer(&snap, "editor.agent_activity_json", &[]),
            text(EMPTY_AGENT_ACTIVITY_JSON)
        );
        assert_eq!(
            answer(&snap, "editor.agent_providers_json", &[]),
            text(EMPTY_AGENT_PROVIDERS_JSON)
        );
        assert_eq!(
            answer(&snap, "editor.agent_threads_json", &[]),
            text(EMPTY_AGENT_THREADS_JSON)
        );
        assert_eq!(
            answer(&snap, "editor.plugins_registry_json", &[]),
            text("[]")
        );
        let empty_month = answer(&snap, "editor.stats_json", &[text("month")]);
        assert_eq!(empty_month, text(&empty_stats_json("month")));
        let decoded: StatsInfo = serde_json::from_str(&empty_stats_json("month")).unwrap();
        assert_eq!(decoded.period, "month");
        assert_eq!(decoded.peak_hour, -1);

        snap.stats
            .insert("week".to_owned(), r#"{"period":"week"}"#.to_owned());
        snap.projects_json = r#"[{"name":"a"}]"#.to_owned();
        snap.agent_providers_json = r#"[{"id":"claude"}]"#.to_owned();
        snap.agent_threads_json = r#"{"active_thread_id":"th1","threads":[]}"#.to_owned();
        assert_eq!(
            answer(&snap, "editor.agent_providers_json", &[]),
            text(&snap.agent_providers_json)
        );
        assert_eq!(
            answer(&snap, "editor.agent_threads_json", &[]),
            text(&snap.agent_threads_json)
        );
        assert_eq!(
            answer(&snap, "editor.stats_json", &[text("week")]),
            text(r#"{"period":"week"}"#)
        );
        // Unknown periods answer like "week".
        assert_eq!(
            answer(&snap, "editor.stats_json", &[text("decade")]),
            text(r#"{"period":"week"}"#)
        );
        assert_eq!(stats_period("quarter"), "quarter");
        assert_eq!(stats_period(""), "week");
        assert_eq!(
            answer(&snap, "editor.projects_json", &[]),
            text(&snap.projects_json)
        );
        // A malformed call traps instead of guessing.
        assert!(
            Broker::new(&snap, &policy, WriteAccess::Denied)
                .answer("editor.stats_json", &[HostValue::Int(1)])
                .is_err()
        );
    }

    #[test]
    fn workbench_writes_are_bounded_and_validated() {
        let p = policy();
        let snap = HostSnapshot::default();
        let check = |w: QueuedWrite| p.check(&w, &[], &snap);
        let s = |v: &str| v.to_owned();

        assert_eq!(
            check(QueuedWrite::TerminalOpen {
                cwd: s(""),
                command: s("")
            }),
            Ok(())
        );
        assert_eq!(
            check(QueuedWrite::TerminalOpen {
                cwd: s("/src/zeile"),
                command: s("cargo test")
            }),
            Ok(())
        );
        for cwd in ["src", "./src", "/src/../etc", "/a\0b"] {
            assert!(
                check(QueuedWrite::TerminalOpen {
                    cwd: cwd.to_owned(),
                    command: s("")
                })
                .is_err(),
                "{cwd}"
            );
        }
        assert_eq!(
            check(QueuedWrite::TerminalSend {
                input: s("clear\n")
            }),
            Ok(())
        );
        assert!(matches!(
            check(QueuedWrite::TerminalSend { input: s("") }),
            Err(PolicyViolation::EmptyArgument { .. })
        ));
        assert!(matches!(
            check(QueuedWrite::TerminalSend { input: s("a\0b") }),
            Err(PolicyViolation::ContainsNul { .. })
        ));
        assert!(matches!(
            check(QueuedWrite::TerminalSend {
                input: "x".repeat(4 * 1024 + 1)
            }),
            Err(PolicyViolation::ArgumentTooLong { limit: 4096, .. })
        ));
        assert_eq!(
            check(QueuedWrite::TerminalSend {
                input: "x".repeat(4 * 1024)
            }),
            Ok(())
        );

        assert_eq!(
            check(QueuedWrite::SwitchProject {
                path: s("/home/me/src/hub")
            }),
            Ok(())
        );
        for bad in ["", "hub", "../hub", "/a/../b", "/a/b\0"] {
            assert!(
                check(QueuedWrite::SwitchProject {
                    path: bad.to_owned()
                })
                .is_err(),
                "{bad}"
            );
        }

        let agent = |action: &str, task: &str, payload: &str| {
            check(QueuedWrite::AgentControl {
                action: s(action),
                task_id: s(task),
                payload: s(payload),
            })
        };
        assert_eq!(agent("focus", "t1", "/src/hub"), Ok(()));
        assert_eq!(agent("follow", "", "on"), Ok(()));
        assert_eq!(agent("new_task", "", "Write docs"), Ok(()));
        assert!(matches!(
            agent("delete_everything", "t1", ""),
            Err(PolicyViolation::UnknownAction { .. })
        ));
        assert!(agent("follow", "", "maybe").is_err());
        assert!(agent("new_task", "", "  ").is_err());
        assert!(agent("stop", "", "").is_err());
        assert!(matches!(
            agent("stop", "t 1", ""),
            Err(PolicyViolation::InvalidCharacters { .. })
        ));

        let manage = |action: &str, spec: &str| {
            check(QueuedWrite::PluginManage {
                action: s(action),
                spec: s(spec),
            })
        };
        assert_eq!(manage("install", "github:ada/todo_board"), Ok(()));
        assert_eq!(manage("remove", "todo_board"), Ok(()));
        assert!(matches!(
            manage("publish", "x"),
            Err(PolicyViolation::UnknownAction { .. })
        ));
        assert!(manage("install", "").is_err());
        assert!(manage("install", "ada/x; rm -rf /").is_err());
        assert!(matches!(
            manage("install", &"a".repeat(513)),
            Err(PolicyViolation::ArgumentTooLong { limit: 512, .. })
        ));
    }

    #[test]
    fn forge_externs_answer_from_the_snapshot_with_safe_defaults() {
        let policy = policy();
        let text = |s: &str| HostValue::String(s.to_owned());
        let answer = |snap: &HostSnapshot, name: &str, args: &[HostValue]| {
            Broker::new(snap, &policy, WriteAccess::Denied)
                .answer(name, args)
                .unwrap()
        };
        let detail = |snap: &HostSnapshot, number: i64| {
            answer(snap, "editor.forge_detail_json", &[HostValue::Int(number)])
        };
        let mut snap = HostSnapshot::default();
        assert_eq!(
            answer(&snap, "editor.forge_list_json", &[]),
            text(EMPTY_FORGE_LIST_JSON)
        );
        // Morrow rejects a payload that lacks a field, so the empty list carries them all.
        assert_eq!(
            EMPTY_FORGE_LIST_JSON,
            zeile_protocol::json_payload(&zeile_protocol::ForgeListInfo::default()).unwrap()
        );
        assert_eq!(detail(&snap, 42), text(""));

        snap.forge_list_json = r#"{"forge":"github"}"#.to_owned();
        snap.forge_details
            .insert(42, r#"{"body":"Diffs"}"#.to_owned());
        assert_eq!(
            answer(&snap, "editor.forge_list_json", &[]),
            text(r#"{"forge":"github"}"#)
        );
        assert_eq!(detail(&snap, 42), text(r#"{"body":"Diffs"}"#));
        assert_eq!(detail(&snap, 41), text(""));

        // Numbers that cannot name a review never reach the provider.
        for number in [0, -1, i64::MIN] {
            snap.forge_details.insert(number, "leaked".to_owned());
            assert_eq!(detail(&snap, number), text(""), "{number}");
        }
        // A malformed call traps instead of guessing.
        for args in [vec![], vec![text("42")]] {
            assert!(
                Broker::new(&snap, &policy, WriteAccess::Denied)
                    .answer("editor.forge_detail_json", &args)
                    .is_err()
            );
        }
        let shown = format!("{snap:?}");
        assert!(shown.contains("forge_list_bytes: 18"), "{shown}");
    }

    #[test]
    fn forge_writes_are_bounded_and_validated() {
        let p = policy();
        let snap = HostSnapshot::default();
        let check = |w: QueuedWrite| p.check(&w, &[], &snap);
        let s = |v: &str| v.to_owned();

        let create = |title: &str, body: &str, base: &str| {
            check(QueuedWrite::ForgeCreate {
                title: s(title),
                body: s(body),
                base: s(base),
                draft: true,
            })
        };
        assert_eq!(create("Add diffs", "", ""), Ok(()));
        assert_eq!(
            create("Add diffs", "Why\n\nBecause.\n", "release/1.x"),
            Ok(())
        );
        for title in ["", "  "] {
            assert!(matches!(
                create(title, "body", ""),
                Err(PolicyViolation::EmptyArgument { .. })
            ));
        }
        assert!(matches!(
            create("two\nlines", "", ""),
            Err(PolicyViolation::InvalidCharacters { .. })
        ));
        assert!(matches!(
            create("a\0b", "", ""),
            Err(PolicyViolation::ContainsNul { .. })
        ));
        assert!(matches!(
            create(&"t".repeat(513), "", ""),
            Err(PolicyViolation::ArgumentTooLong { limit: 512, .. })
        ));
        assert_eq!(create(&"t".repeat(512), "", ""), Ok(()));
        assert!(matches!(
            create("Add diffs", &"b".repeat(16 * 1024 + 1), ""),
            Err(PolicyViolation::ArgumentTooLong { limit: 16384, .. })
        ));
        assert!(matches!(
            create("Add diffs", "a\0b", ""),
            Err(PolicyViolation::ContainsNul { .. })
        ));
        // A base is one git branch name. It can never pass as an option to the forge tool.
        for base in [
            "-main",
            "--repo=evil/x",
            "a..b",
            "feat:x",
            "a~1",
            "x^",
            "wild*",
            "what?",
            "[a]",
            "back\\slash",
        ] {
            assert!(
                matches!(
                    create("Add diffs", "", base),
                    Err(PolicyViolation::InvalidBranch { .. })
                ),
                "{base}"
            );
        }
        for base in ["two words", "tab\tbed", "line\nbreak", " "] {
            assert!(create("Add diffs", "", base).is_err(), "{base:?}");
        }
        // The echoed branch is bounded: it is plugin-controlled.
        let Err(PolicyViolation::InvalidBranch { branch, .. }) =
            create("Add diffs", "", &format!("-{}", "x".repeat(200)))
        else {
            panic!("expected an invalid branch");
        };
        assert_eq!(branch.chars().count(), 64);

        let review = |number: i64, verdict: &str, body: &str| {
            check(QueuedWrite::ForgeReview {
                number,
                verdict: s(verdict),
                body: s(body),
            })
        };
        assert_eq!(review(42, "approve", ""), Ok(()));
        assert_eq!(review(42, "approve", "Looks good"), Ok(()));
        assert_eq!(review(42, "request_changes", "Please rename"), Ok(()));
        assert_eq!(review(42, "comment", "A thought"), Ok(()));
        assert_eq!(
            FORGE_REVIEW_VERDICTS,
            ["approve", "request_changes", "comment"]
        );
        // No verdict merges, closes, or dismisses.
        for verdict in ["merge", "close", "dismiss", "APPROVE", "", "approve "] {
            assert!(
                matches!(
                    review(42, verdict, "text"),
                    Err(PolicyViolation::UnknownAction { .. })
                ),
                "{verdict:?}"
            );
        }
        for verdict in ["request_changes", "comment"] {
            for body in ["", "  \n"] {
                assert!(matches!(
                    review(42, verdict, body),
                    Err(PolicyViolation::EmptyArgument { .. })
                ));
            }
        }
        assert!(matches!(
            review(42, "approve", "a\0b"),
            Err(PolicyViolation::ContainsNul { .. })
        ));
        assert!(matches!(
            review(42, "comment", &"c".repeat(16 * 1024 + 1)),
            Err(PolicyViolation::ArgumentTooLong { .. })
        ));
        for number in [0, -7, i64::MIN] {
            assert_eq!(
                review(number, "approve", ""),
                Err(PolicyViolation::InvalidReviewNumber {
                    extern_name: s("editor.forge_review"),
                    number
                })
            );
            assert_eq!(
                check(QueuedWrite::ForgeCheckout { number }),
                Err(PolicyViolation::InvalidReviewNumber {
                    extern_name: s("editor.forge_checkout"),
                    number
                })
            );
        }
        assert_eq!(check(QueuedWrite::ForgeCheckout { number: 42 }), Ok(()));
        assert_eq!(
            check(QueuedWrite::ForgeCheckout { number: i64::MAX }),
            Ok(())
        );
    }

    #[test]
    fn one_run_queues_only_a_few_forge_writes() {
        let p = policy();
        assert_eq!(p.max_forge_writes_per_call, 8);
        let snap = HostSnapshot::default();
        let approve = |number: i64| QueuedWrite::ForgeReview {
            number,
            verdict: "approve".to_owned(),
            body: String::new(),
        };
        let mut queued: Vec<QueuedWrite> = (1..=7).map(approve).collect();
        // Writes that are not forge writes do not count toward the forge limit.
        queued.push(QueuedWrite::SetStatus {
            message: "busy".to_owned(),
        });
        assert_eq!(p.check(&approve(8), &queued, &snap), Ok(()));
        queued.push(approve(8));
        for write in [
            approve(9),
            QueuedWrite::ForgeCheckout { number: 9 },
            QueuedWrite::ForgeCreate {
                title: "Nine".to_owned(),
                body: String::new(),
                base: String::new(),
                draft: false,
            },
        ] {
            assert!(write.is_forge());
            assert_eq!(
                p.check(&write, &queued, &snap),
                Err(PolicyViolation::TooManyForgeWrites { limit: 8 })
            );
        }
        // The run may still do everything else.
        let status = QueuedWrite::SetStatus {
            message: "done".to_owned(),
        };
        assert!(!status.is_forge());
        assert_eq!(p.check(&status, &queued, &snap), Ok(()));
        assert_eq!(
            PolicyViolation::TooManyForgeWrites { limit: 8 }.to_string(),
            "more than 8 forge writes in one call"
        );

        // A policy saved before the forge limit existed loads with the default.
        let mut json = serde_json::to_value(&p).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove("max_forge_writes_per_call");
        let old: PluginBrokerPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(old, p);
    }

    #[test]
    fn forge_writes_are_refused_where_writes_are_denied() {
        let policy = policy();
        let snap = HostSnapshot::default();
        let text = |s: &str| HostValue::String(s.to_owned());
        let calls: [(&str, Vec<HostValue>); 3] = [
            (
                "editor.forge_create",
                vec![
                    text("Add diffs"),
                    text(""),
                    text(""),
                    HostValue::Bool(false),
                ],
            ),
            (
                "editor.forge_review",
                vec![HostValue::Int(42), text("approve"), text("")],
            ),
            ("editor.forge_checkout", vec![HostValue::Int(42)]),
        ];

        // `init`, `view`, and `migrate` run with writes denied: every forge write answers
        // `false` and nothing is queued, while the two reads still answer.
        let mut denied = Broker::new(&snap, &policy, WriteAccess::Denied);
        for (name, args) in &calls {
            assert_eq!(denied.answer(name, args).unwrap(), HostValue::Bool(false));
        }
        assert_eq!(
            denied.answer("editor.forge_list_json", &[]).unwrap(),
            text(EMPTY_FORGE_LIST_JSON)
        );
        assert!(denied.writes.is_empty());
        assert_eq!(denied.rejected.len(), 3);
        for (violation, (name, _)) in denied.rejected.iter().zip(&calls) {
            assert_eq!(
                violation,
                &PolicyViolation::WritesDenied {
                    extern_name: (*name).to_owned()
                }
            );
        }

        // `update` and `work` queue them, in order, decoded field for field.
        let mut allowed = Broker::new(&snap, &policy, WriteAccess::Transactional);
        for (name, args) in &calls {
            assert_eq!(allowed.answer(name, args).unwrap(), HostValue::Bool(true));
        }
        assert!(allowed.rejected.is_empty());
        assert_eq!(
            allowed.writes,
            [
                QueuedWrite::ForgeCreate {
                    title: "Add diffs".to_owned(),
                    body: String::new(),
                    base: String::new(),
                    draft: false,
                },
                QueuedWrite::ForgeReview {
                    number: 42,
                    verdict: "approve".to_owned(),
                    body: String::new(),
                },
                QueuedWrite::ForgeCheckout { number: 42 },
            ]
        );
        let names: Vec<&str> = allowed
            .writes
            .iter()
            .map(QueuedWrite::extern_name)
            .collect();
        assert_eq!(
            names,
            [
                "editor.forge_create",
                "editor.forge_review",
                "editor.forge_checkout"
            ]
        );

        // A write the policy refuses answers `false`; a malformed call traps.
        assert_eq!(
            allowed
                .answer("editor.forge_checkout", &[HostValue::Int(0)])
                .unwrap(),
            HostValue::Bool(false)
        );
        assert_eq!(allowed.writes.len(), 3);
        assert!(matches!(
            allowed.rejected.as_slice(),
            [PolicyViolation::InvalidReviewNumber { number: 0, .. }]
        ));
        assert!(
            allowed
                .answer(
                    "editor.forge_review",
                    &[text("42"), text("approve"), text("")]
                )
                .is_err()
        );
        assert!(
            allowed
                .answer("editor.forge_create", &[text("Add diffs")])
                .is_err()
        );
    }

    fn live_answer(broker: &mut Broker<'_>, name: &str, args: &[HostValue]) -> bool {
        matches!(broker.answer(name, args).unwrap(), HostValue::Bool(true))
    }

    #[test]
    fn live_editing_writes_are_budgeted_and_exclusive() {
        let snap = HostSnapshot::from_lines(["hello world"]);
        let p = PluginBrokerPolicy {
            max_layout_writes_per_call: 2,
            max_selections: 2,
            ..policy()
        };
        let mut b = Broker::new(&snap, &p, WriteAccess::Transactional);
        let s = |v: &str| HostValue::String(v.to_owned());
        // Layout writes stop at the budget.
        assert!(live_answer(
            &mut b,
            "editor.focus_pane",
            &[HostValue::Int(1)]
        ));
        assert!(live_answer(
            &mut b,
            "editor.split_pane",
            &[s("horizontal"), HostValue::Int(-1)]
        ));
        assert!(!live_answer(
            &mut b,
            "editor.show_buffer",
            &[HostValue::Int(0)]
        ));
        assert_eq!(
            b.rejected.last(),
            Some(&PolicyViolation::TooManyLayoutWrites { limit: 2 })
        );
        // Selections: 1..=max ranges, non-negative.
        let sel = |json: &str| [s(json)];
        assert!(live_answer(
            &mut b,
            "editor.set_selections",
            &sel(r#"{"buffer_id":0,"ranges":[{"anchor":0,"head":5},{"anchor":6,"head":6}]}"#)
        ));
        assert!(!live_answer(
            &mut b,
            "editor.set_selections",
            &sel(r#"{"buffer_id":0,"ranges":[]}"#)
        ));
        assert!(!live_answer(
            &mut b,
            "editor.set_selections",
            &sel(
                r#"{"buffer_id":0,"ranges":[{"anchor":0,"head":0},{"anchor":1,"head":1},{"anchor":2,"head":2}]}"#
            )
        ));
        assert!(!live_answer(
            &mut b,
            "editor.set_selections",
            &sel(r#"{"buffer_id":0,"ranges":[{"anchor":-1,"head":0}]}"#)
        ));
        // One batch per run, and never next to `propose_edit`.
        let batch = r#"{"buffer_id":0,"edits":[{"start_byte":0,"end_byte":5,"insert":"HELLO"}],"selections":[{"anchor":0,"head":5}]}"#;
        assert!(live_answer(&mut b, "editor.apply_edits", &[s(batch)]));
        assert!(!live_answer(&mut b, "editor.apply_edits", &[s(batch)]));
        assert!(!live_answer(
            &mut b,
            "editor.propose_edit",
            &[
                HostValue::Int(0),
                HostValue::Int(0),
                HostValue::Int(0),
                s("x")
            ]
        ));
        assert!(matches!(
            b.rejected.last(),
            Some(PolicyViolation::ConflictingEdits { .. })
        ));
        // An unknown axis and a negative pane id are refused, not trapped.
        let mut b = Broker::new(&snap, &p, WriteAccess::Transactional);
        assert!(!live_answer(
            &mut b,
            "editor.split_pane",
            &[s("diagonal"), HostValue::Int(-1)]
        ));
        assert!(!live_answer(
            &mut b,
            "editor.focus_pane",
            &[HostValue::Int(-3)]
        ));
        // Two inserts at one offset have no defined order.
        let twin = r#"{"buffer_id":0,"edits":[{"start_byte":1,"end_byte":1,"insert":"a"},{"start_byte":1,"end_byte":1,"insert":"b"}]}"#;
        assert!(!live_answer(&mut b, "editor.apply_edits", &[s(twin)]));
        assert_eq!(b.rejected.last(), Some(&PolicyViolation::OverlappingEdits));
        // `view` may read the live state but never write.
        let mut v = Broker::new(&snap, &p, WriteAccess::Denied);
        assert_eq!(
            v.answer("editor.cursor_byte", &[]).unwrap(),
            HostValue::Int(0)
        );
        assert!(
            matches!(v.answer("editor.selections_json", &[]).unwrap(), HostValue::String(j) if j.contains("\"ranges\""))
        );
        assert!(!live_answer(
            &mut v,
            "editor.set_selections",
            &sel(r#"{"buffer_id":0,"ranges":[{"anchor":0,"head":0}]}"#)
        ));
        assert!(matches!(
            v.rejected.last(),
            Some(PolicyViolation::WritesDenied { .. })
        ));
    }

    #[test]
    fn document_text_reads_lines_lazily() {
        let doc = DocumentText::from_bytes(b"one\ntwo\r\nthree").unwrap();
        let view: &dyn BufferReadView = &doc;
        assert_eq!(view.line_count(), 3);
        assert_eq!(view.line_text(1).as_deref(), Some("two"));
        assert_eq!(view.line_text(3), None);
        assert_eq!(view.len_bytes(), Some(14));
    }

    #[test]
    fn line_start_byte_is_exact_for_every_line_ending() {
        let doc = DocumentText::from_bytes("a\r\nbb\rc\u{2028}dd\n".as_bytes()).unwrap();
        let view: &dyn BufferReadView = &doc;
        assert_eq!(view.line_count(), 5);
        let starts: Vec<Option<usize>> = (0..6).map(|i| view.line_start_byte(i)).collect();
        assert_eq!(
            starts,
            [Some(0), Some(3), Some(6), Some(10), Some(13), None]
        );
        assert_eq!(view.line_text(3).as_deref(), Some("dd"));

        // In-memory views join lines with `\n`.
        let lines = vec!["ab".to_owned(), "ü".to_owned(), String::new()];
        let view: &dyn BufferReadView = &lines;
        let starts: Vec<Option<usize>> = (0..4).map(|i| view.line_start_byte(i)).collect();
        assert_eq!(starts, [Some(0), Some(3), Some(6), None]);

        // The broker answers `-1` out of range, including negative lines.
        let policy = policy();
        let snap = HostSnapshot::new(Arc::new(doc));
        let mut broker = Broker::new(&snap, &policy, WriteAccess::Denied);
        let mut ask = |line: i64| {
            broker
                .answer("editor.line_start_byte", &[HostValue::Int(line)])
                .unwrap()
        };
        assert_eq!(ask(1), HostValue::Int(3));
        assert_eq!(ask(3), HostValue::Int(10));
        assert_eq!(ask(5), HostValue::Int(-1));
        assert_eq!(ask(-2), HostValue::Int(-1));
        for (i, ending) in ["\r\n", "\r", "\u{2028}", "\n", "", ""].iter().enumerate() {
            assert_eq!(
                broker
                    .answer("editor.line_ending", &[HostValue::Int(i as i64)])
                    .unwrap(),
                text(Cow::Borrowed(ending))
            );
        }
    }

    #[test]
    fn storage_reads_see_the_run_and_writes_are_bounded() {
        let s = |v: &str| HostValue::String(v.to_owned());
        let get =
            |b: &mut Broker<'_>, key: &str| b.answer("editor.storage_get", &[s(key)]).unwrap();
        let mut snap = HostSnapshot::default();
        snap.storage.insert("kept".into(), "old".into());
        let policy = PluginBrokerPolicy {
            max_storage_writes_per_call: 3,
            ..policy()
        };

        // Without storage every read answers `None`; invalid keys never reach the host.
        let mut b = Broker::new(&snap, &policy, WriteAccess::Transactional);
        assert_eq!(get(&mut b, "kept"), Some("old".to_owned()).to_host_value());
        assert_eq!(get(&mut b, "missing"), None::<String>.to_host_value());
        assert_eq!(get(&mut b, "../kept"), None::<String>.to_host_value());

        // A run reads its own queued writes, latest first.
        let set = |b: &mut Broker<'_>, k: &str, v: &str| {
            b.answer("editor.storage_set", &[s(k), s(v)]).unwrap() == HostValue::Bool(true)
        };
        assert!(set(&mut b, "kept", "new"));
        assert_eq!(get(&mut b, "kept"), Some("new".to_owned()).to_host_value());
        assert_eq!(
            b.answer("editor.storage_remove", &[s("kept")]).unwrap(),
            HostValue::Bool(true)
        );
        assert_eq!(get(&mut b, "kept"), None::<String>.to_host_value());
        // Invalid keys, oversized values, and a fourth write are refused, not trapped.
        assert!(!set(&mut b, "has space", "v"));
        assert!(matches!(
            b.rejected.last(),
            Some(PolicyViolation::InvalidStorageKey { .. })
        ));
        assert!(!set(&mut b, &"k".repeat(MAX_STORAGE_KEY_BYTES + 1), "v"));
        assert!(!set(
            &mut b,
            "big",
            &"x".repeat(MAX_STORAGE_VALUE_BYTES + 1)
        ));
        assert!(matches!(
            b.rejected.last(),
            Some(PolicyViolation::ArgumentTooLong { .. })
        ));
        assert!(set(&mut b, "third", "ok"));
        assert!(!set(&mut b, "fourth", "no"));
        assert_eq!(
            b.rejected.last(),
            Some(&PolicyViolation::TooManyStorageWrites { limit: 3 })
        );
        assert_eq!(b.writes.len(), 3);
        assert!(b.writes.iter().all(QueuedWrite::is_storage));

        // `view` may read storage but never write it.
        let mut v = Broker::new(&snap, &policy, WriteAccess::Denied);
        assert_eq!(get(&mut v, "kept"), Some("old".to_owned()).to_host_value());
        assert!(!set(&mut v, "kept", "new"));
        assert!(v.writes.is_empty());

        // Keys stay inspectable.
        assert!(is_valid_storage_key("todo/items:v1.json-x_y"));
        for bad in ["", "a b", "naïve", "tab\t", "nul\0"] {
            assert!(!is_valid_storage_key(bad), "{bad:?}");
        }
    }

    #[test]
    fn signals_are_bounded_validated_and_refused_where_writes_are_denied() {
        let s = |v: &str| HostValue::String(v.to_owned());
        let snap = HostSnapshot::default();
        let policy = PluginBrokerPolicy {
            max_signals_per_call: 2,
            ..policy()
        };
        let emit = |b: &mut Broker<'_>, topic: &str, payload: &str| {
            b.answer("editor.emit_signal", &[s(topic), s(payload)])
                .unwrap()
                == HostValue::Bool(true)
        };

        let mut b = Broker::new(&snap, &policy, WriteAccess::Transactional);
        assert!(emit(&mut b, "build.done", r#"{"ok":true}"#));
        assert_eq!(
            b.writes.last(),
            Some(&QueuedWrite::EmitSignal {
                topic: "build.done".to_owned(),
                payload_json: r#"{"ok":true}"#.to_owned(),
            })
        );
        assert!(b.writes.iter().all(QueuedWrite::is_signal));

        // Invalid topics and oversized or NUL payloads are refused, not trapped.
        for bad_topic in ["", "a topic", "a/b", &"x".repeat(65)] {
            assert!(!emit(&mut b, bad_topic, "{}"), "{bad_topic:?}");
            assert!(matches!(
                b.rejected.last(),
                Some(PolicyViolation::InvalidSignalTopic { .. })
            ));
        }
        assert!(!emit(
            &mut b,
            "big",
            &"x".repeat(policy.max_message_bytes + 1)
        ));
        assert!(matches!(
            b.rejected.last(),
            Some(PolicyViolation::ArgumentTooLong { .. })
        ));
        assert!(!emit(&mut b, "nul", "a\0b"));
        assert!(matches!(
            b.rejected.last(),
            Some(PolicyViolation::ContainsNul { .. })
        ));

        // A third signal is over the per-run budget.
        assert!(emit(&mut b, "second", ""));
        assert!(!emit(&mut b, "third", "{}"));
        assert_eq!(
            b.rejected.last(),
            Some(&PolicyViolation::TooManySignals { limit: 2 })
        );
        assert_eq!(b.writes.len(), 2);

        // `view`, hooks, and signal deliveries deny writes, so a receiver can never emit
        // a signal of its own: no recursion.
        let mut denied = Broker::new(&snap, &policy, WriteAccess::Denied);
        assert!(!emit(&mut denied, "build.done", "{}"));
        assert!(denied.writes.is_empty());
        assert!(matches!(
            denied.rejected.last(),
            Some(PolicyViolation::WritesDenied { .. })
        ));
    }

    #[test]
    fn data_requests_are_normalized_bounded_and_refused_where_writes_are_denied() {
        let s = |v: &str| HostValue::String(v.to_owned());
        let snap = HostSnapshot::default();
        let policy = policy();
        let ask = |b: &mut Broker<'_>, name: &str, id: &str, target: &str| {
            b.answer(name, &[s(id), s(target)]).unwrap() == HostValue::Bool(true)
        };
        let (file, fetch) = ("editor.read_workspace_file", "editor.fetch_https");

        let mut b = Broker::new(&snap, &policy, WriteAccess::Transactional);
        assert!(!ask(&mut b, file, "a", "./data/../data/x.json"));
        assert!(ask(&mut b, file, "a", "./data/x.json"));
        assert!(ask(
            &mut b,
            fetch,
            "b",
            "https://API.example.com:443/v1?q=1"
        ));
        assert_eq!(
            b.writes,
            [
                QueuedWrite::ReadWorkspaceFile {
                    id: "a".into(),
                    path: "data/x.json".into()
                },
                QueuedWrite::FetchHttps {
                    id: "b".into(),
                    url: "https://api.example.com/v1?q=1".into()
                },
            ]
        );
        for (name, id, target) in [
            (file, "", "x"),
            (file, "a\n", "x"),
            (file, "a", "/etc/passwd"),
            (file, "a", "."),
            (fetch, "a", "http://example.com/"),
            (fetch, "a", "https://user@example.com/"),
            (fetch, "a", "file:///etc/passwd"),
        ] {
            assert!(!ask(&mut b, name, id, target), "{name} {target}");
        }
        assert!(ask(&mut b, file, "c", "y"));
        assert!(ask(&mut b, file, "d", "z"));
        assert!(!ask(&mut b, file, "e", "w"));
        assert_eq!(
            b.rejected.last(),
            Some(&PolicyViolation::TooManyDataRequests {
                limit: MAX_DATA_REQUESTS_PER_RUN
            })
        );
        assert_eq!(b.writes.iter().filter(|w| w.is_data()).count(), 4);

        // `view`, hooks, signals, and delivered replies deny writes: they start no I/O.
        let mut denied = Broker::new(&snap, &policy, WriteAccess::Denied);
        assert!(!ask(&mut denied, file, "a", "x"));
        assert!(!ask(&mut denied, fetch, "a", "https://example.com/"));
        assert!(denied.writes.is_empty());
        assert!(matches!(
            denied.rejected.last(),
            Some(PolicyViolation::WritesDenied { .. })
        ));
    }
}
