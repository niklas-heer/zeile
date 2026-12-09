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
use zeile_protocol::{HostCodec, STATS_PERIODS, StatsInfo, TOAST_SEVERITIES, UiToast, WorkRequest};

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

    fn len_bytes(&self) -> Option<usize> {
        Some(Self::len_bytes(self))
    }

    fn line_start_byte(&self, index: usize) -> Option<usize> {
        (index < Self::line_count(self)).then(|| Self::line_start_byte(self, LineIdx(index)).0)
    }
}

/// Everything the nineteen read externs can observe. Implementations must be a consistent,
/// pinned view for the duration of one plugin run.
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
}

/// `editor.list_dir(path)` answer for an unknown, refused, or empty directory.
pub const EMPTY_DIR_LISTING_JSON: &str = "[]";

/// `editor.vault_graph_json()` answer when no note index is available.
pub const EMPTY_VAULT_GRAPH_JSON: &str = r#"{"nodes":[],"edges":[]}"#;

/// `editor.terminal_snapshot_json()` answer when no terminal is open.
pub const EMPTY_TERMINAL_SNAPSHOT_JSON: &str =
    r#"{"cwd":"","shell":"","running":false,"exit_code":null,"lines":[],"detected_errors":[]}"#;

/// `editor.agent_activity_json()` answer when no agent has run.
pub const EMPTY_AGENT_ACTIVITY_JSON: &str =
    r#"{"follow_enabled":false,"active_task_id":"","tasks":[]}"#;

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
    /// `period -> JSON StatsInfo` for `editor.stats_json`; a missing period answers
    /// [`empty_stats_json`].
    pub stats: BTreeMap<String, String>,
    /// JSON `List<PluginRegistryEntry>` for `editor.plugins_registry_json`.
    pub plugins_registry_json: String,
    /// `workspace-relative directory -> JSON List<DirEntry>` for `editor.list_dir`; the
    /// workspace root is `""`. A missing directory answers `"[]"`.
    pub dir_listings: BTreeMap<String, String>,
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
            stats: BTreeMap::new(),
            plugins_registry_json: "[]".to_owned(),
            dir_listings: BTreeMap::new(),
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
            .field("stats_periods", &self.stats.keys().collect::<Vec<_>>())
            .field("plugins_registry_bytes", &self.plugins_registry_json.len())
            .field(
                "dir_listings",
                &self.dir_listings.keys().collect::<Vec<_>>(),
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
            .map_or_else(|| EMPTY_DIR_LISTING_JSON.to_owned(), Clone::clone)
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
        }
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
}

const fn default_max_toasts() -> usize {
    4
}

const fn default_max_dir_listings() -> usize {
    64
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
        }
        Ok(write)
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
    pub(crate) writes: Vec<QueuedWrite>,
    /// Toasts from `editor.notify`, in call order. Transactional like `writes`.
    pub(crate) toasts: Vec<UiToast>,
    pub(crate) rejected: Vec<PolicyViolation>,
    /// `editor.list_dir` calls answered from the provider in this run.
    dir_listings: usize,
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
            writes: Vec::new(),
            toasts: Vec::new(),
            rejected: Vec::new(),
            dir_listings: 0,
        }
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
            "editor.stats_json" => {
                let period: String = arg(name, args, 0)?;
                text(s.stats_json(stats_period(&period)))
            }
            "editor.plugins_registry_json" => text(s.plugins_registry_json()),
            "editor.list_dir" => {
                let path: String = arg(name, args, 0)?;
                HostValue::String(self.list_dir(name, &path))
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
        other => return Err(HostError::new(format!("unknown host call `{other}`"))),
    };
    Ok(Ok(write))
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
    }
}
