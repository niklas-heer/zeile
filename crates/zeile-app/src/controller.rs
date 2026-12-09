//! The editor controller: owns the workspace, background services, plugins, and config,
//! and implements [`EditorHost`] for the Rune adapter.
//!
//! Every background reply is tagged with `(buffer_id, revision)` or a request id; replies
//! that no longer match the buffer or the open request are dropped.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use zeile_core::DiskState;
use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, CommandOutcome, DocumentText, Edit,
    HostRequest, ImePreedit, KeyInput, LanguageId, LineIdx, LogicalKey, Mode, PaneId,
    ProjectionKind, Revision, SelectionRange, SelectionSet, Severity, TextDocument, Transaction,
    Workspace,
};
use zeile_display::BufferDecorations;
use zeile_plugin_host::{ConfigManager, PluginBrokerPolicy, PluginSupervisor};
use zeile_protocol::{GitStatusEntry, SymbolInfo, UiDocument};
use zeile_services::{
    LspDiagnosticItem, LspEvent, LspRequestId, LspTextEdit, RequestId, ServiceHub,
    ServiceHubConfig, ServiceReply, WatchEventKind,
};
use zeile_ui_rune::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, HoverCard, SidebarPanel,
    ThemePalette, UiCommand, UiOverlay, UiWaker, VmTelemetry,
};

use crate::convert;
use crate::overlay::OverlayState;
use crate::session::{self, Session};

/// Lines highlighted beyond the visible range, so small scrolls need no new request.
const HIGHLIGHT_MARGIN: usize = 60;
/// Lines highlighted around the cursor before the UI reports a viewport.
const HIGHLIGHT_DEFAULT: usize = 160;
/// Seconds between config/plugin file modification checks.
const HOT_RELOAD_INTERVAL: f64 = 1.0;
/// Seconds between session saves.
const SESSION_INTERVAL: f64 = 5.0;
/// Diff previews fetched after each git status (bounds the work per refresh).
const MAX_PREFETCHED_DIFFS: usize = 24;

/// How the controller starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerOptions {
    pub root: PathBuf,
    /// Where the session is saved; `None` disables persistence.
    pub session_path: Option<PathBuf>,
    /// Where approved plugin capabilities are kept; `None` keeps them in memory.
    pub lockfile_path: Option<PathBuf>,
    /// The user's `config.mr`; `None` uses the built-in defaults.
    pub config_path: Option<PathBuf>,
    /// Directory of user plugins named in `config.mr`.
    pub plugin_dir: Option<PathBuf>,
    /// Watch the workspace for external changes.
    pub watch: bool,
    /// Start language servers found on `PATH`.
    pub lsp: bool,
}

impl ControllerOptions {
    /// No persistence, no watcher, no language servers: for tests and headless renders.
    #[must_use]
    pub fn isolated(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            session_path: None,
            lockfile_path: None,
            config_path: None,
            plugin_dir: None,
            watch: false,
            lsp: false,
        }
    }

    /// The interactive defaults: XDG session, lockfile, config, and plugins.
    #[must_use]
    pub fn interactive(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            session_path: session::default_session_path(),
            lockfile_path: session::default_lockfile_path(),
            config_path: zeile_plugin_host::default_config_path(),
            plugin_dir: session::user_plugin_dir(),
            watch: true,
            lsp: true,
        }
    }
}

/// What the services last saw of a text buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SyncState {
    revision: Revision,
    modified: bool,
    lsp_open: bool,
}

/// Outstanding LSP requests; a reply for anything else is stale.
#[derive(Debug, Default)]
struct PendingLsp {
    hover: Option<LspRequestId>,
    definition: Option<LspRequestId>,
    completion: Option<(LspRequestId, BufferId)>,
    rename: Option<LspRequestId>,
    format: Option<(LspRequestId, BufferId)>,
}

/// The editor behind the UI.
pub struct Controller {
    pub(crate) ws: Workspace,
    pub(crate) root: PathBuf,
    opts: ControllerOptions,
    pub(crate) hub: ServiceHub,
    waker: Arc<Mutex<Option<UiWaker>>>,
    pub(crate) plugins: PluginSupervisor,
    pub(crate) config: ConfigManager,
    pub(crate) theme: ThemePalette,
    pub(crate) decorations: HashMap<BufferId, BufferDecorations>,
    pub(crate) symbols: HashMap<BufferId, Vec<SymbolInfo>>,
    /// LSP diagnostics by absolute path.
    pub(crate) diagnostics: BTreeMap<PathBuf, Vec<LspDiagnosticItem>>,
    pub(crate) git_status: Vec<GitStatusEntry>,
    /// Workspace-relative path to JSON `GitDiff`.
    pub(crate) git_diffs: BTreeMap<String, String>,
    git_diff_requests: HashMap<RequestId, String>,
    git_status_request: Option<RequestId>,
    /// Plugin name to its generated buffer.
    pub(crate) plugin_buffers: BTreeMap<String, BufferId>,
    /// Plugin shown in the sidebar.
    pub(crate) sidebar_plugin: Option<String>,
    pub(crate) sidebar: Vec<SidebarPanel>,
    pub(crate) overlay: Option<OverlayState>,
    pub(crate) prompt: Option<CapabilityPrompt>,
    conflict: Option<(BufferId, ConflictBanner)>,
    pub(crate) version: u64,
    synced: HashMap<BufferId, SyncState>,
    highlighted: HashMap<BufferId, (Revision, Range<usize>)>,
    viewports: HashMap<BufferId, Range<usize>>,
    /// The text buffer plugins describe (the last focused text buffer).
    pub(crate) source: Option<BufferId>,
    pub(crate) telemetry: Option<VmTelemetry>,
    lsp_status: Option<String>,
    lsp_started: HashSet<LanguageId>,
    pending_lsp: PendingLsp,
    mtimes: HashMap<PathBuf, Option<SystemTime>>,
    last_reload_check: f64,
    last_session_save: f64,
    last_session: Option<Session>,
    /// The cursor line the outline last rendered for.
    outline_cursor: Option<(BufferId, usize)>,
    /// Scenes freeze the content: background replies for buffers are ignored.
    pub(crate) offline: bool,
}

impl Controller {
    /// Starts services and loads config and the built-in plugins.
    #[must_use]
    pub fn new(opts: ControllerOptions) -> Self {
        let root = std::fs::canonicalize(&opts.root).unwrap_or_else(|_| opts.root.clone());
        let waker: Arc<Mutex<Option<UiWaker>>> = Arc::new(Mutex::new(None));
        let hub_waker = {
            let slot = Arc::clone(&waker);
            Arc::new(move || {
                if let Some(w) = slot.lock().ok().and_then(|g| g.clone()) {
                    w();
                }
            })
        };
        let hub = ServiceHub::new(ServiceHubConfig {
            watch: opts.watch,
            waker: Some(hub_waker),
            ..ServiceHubConfig::new(root.clone())
        });
        let config = opts
            .config_path
            .as_deref()
            .map_or_else(ConfigManager::load_default, ConfigManager::load_or_default);
        let (lockfile, created) = session::load_lockfile(opts.lockfile_path.as_deref());
        if created && let Some(path) = &opts.lockfile_path {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = lockfile.save(path);
        }
        let plugins = PluginSupervisor::new(lockfile, PluginBrokerPolicy::for_workspace(&root));
        let mut c = Self {
            ws: Workspace::new(),
            root,
            opts,
            hub,
            waker,
            plugins,
            theme: ThemePalette::dark(),
            config,
            decorations: HashMap::new(),
            symbols: HashMap::new(),
            diagnostics: BTreeMap::new(),
            git_status: Vec::new(),
            git_diffs: BTreeMap::new(),
            git_diff_requests: HashMap::new(),
            git_status_request: None,
            plugin_buffers: BTreeMap::new(),
            sidebar_plugin: None,
            sidebar: Vec::new(),
            overlay: None,
            prompt: None,
            conflict: None,
            version: 1,
            synced: HashMap::new(),
            highlighted: HashMap::new(),
            viewports: HashMap::new(),
            source: None,
            telemetry: None,
            lsp_status: None,
            lsp_started: HashSet::new(),
            pending_lsp: PendingLsp::default(),
            mtimes: HashMap::new(),
            last_reload_check: 0.0,
            last_session_save: 0.0,
            last_session: None,
            outline_cursor: None,
            offline: false,
        };
        for (name, _) in zeile_protocol::BUILTIN_PLUGINS {
            if let Err(e) = c.plugins.load_builtin(name) {
                c.ws.set_status(Severity::Error, format!("plugin {name}: {e}"));
            }
        }
        c.apply_config();
        c.load_user_plugins();
        c.remember_mtimes();
        c.refresh_git_status();
        c
    }

    // ----- small accessors -----------------------------------------------------------

    pub(crate) fn bump(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    pub(crate) fn status(&mut self, severity: Severity, text: impl Into<String>) {
        self.ws.set_status(severity, text);
        self.bump();
    }

    /// The UI overlay currently shown.
    #[must_use]
    pub fn overlay_ui(&self) -> Option<&UiOverlay> {
        self.overlay.as_ref().map(|o| &o.ui)
    }

    /// Resolves `path` against the workspace root.
    pub(crate) fn resolve(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.root.join(p)
        }
    }

    pub(crate) fn rel_path(&self, path: &Path) -> String {
        convert::relative(&self.root, path)
    }

    pub(crate) fn text_doc(&self, id: BufferId) -> Option<&TextDocument> {
        self.ws.buffer(id).and_then(BufferKind::as_text_document)
    }

    /// The pane showing `buffer`, preferring the active pane.
    pub(crate) fn pane_showing(&self, buffer: BufferId) -> Option<PaneId> {
        if self.ws.active_pane().buffer_id == buffer {
            return Some(self.ws.active_pane_id());
        }
        self.ws
            .panes()
            .find(|p| p.buffer_id == buffer)
            .map(|p| p.id)
    }

    /// The primary cursor line of `buffer` in the pane showing it.
    pub(crate) fn cursor_line(&self, buffer: BufferId) -> usize {
        let Some(text) = self.ws.buffer(buffer).and_then(BufferKind::text) else {
            return 0;
        };
        self.pane_showing(buffer)
            .and_then(|p| self.ws.pane(p))
            .map_or(0, |p| {
                text.byte_to_line(p.selections.primary().cursor(text)).0
            })
    }

    /// Focuses a pane showing a text buffer (the source buffer first) so file-opening
    /// actions from a generated buffer land in the editor pane.
    pub(crate) fn focus_text_pane(&mut self) {
        if matches!(self.ws.active_buffer(), Some(BufferKind::Text(_))) {
            return;
        }
        let target = self.source.and_then(|s| self.pane_showing(s)).or_else(|| {
            self.ws
                .panes()
                .find(|p| matches!(self.ws.buffer(p.buffer_id), Some(BufferKind::Text(_))))
                .map(|p| p.id)
        });
        if let Some(p) = target {
            self.ws.focus_pane(p);
        }
    }

    /// Moves the active pane's cursor to `line` (and `col` bytes).
    pub(crate) fn goto(&mut self, line: usize, col: usize) {
        let Some(text) = self.ws.active_buffer().and_then(BufferKind::text).cloned() else {
            return;
        };
        let line = line.min(text.line_count().saturating_sub(1));
        let start = text.line_start_byte(LineIdx(line)).0;
        let end = text.line_end_byte(LineIdx(line)).0;
        let at = ByteOffset((start + col).min(end));
        let range = SelectionRange::point(at);
        let range = if self.ws.mode() == Mode::Insert {
            range
        } else {
            range.min_width_1(&text)
        };
        self.ws.set_selections(SelectionSet::from_range(range));
        self.bump();
    }

    // ----- opening buffers -----------------------------------------------------------

    /// Opens a file in the active pane (reusing its buffer when already open).
    pub fn open_path(&mut self, path: &Path) -> Result<BufferId, String> {
        if let Some(id) = self.buffer_for_path(path)
            && let Some(pane) = self.pane_showing(id)
        {
            self.ws.focus_pane(pane);
            self.source = Some(id);
            self.bump();
            return Ok(id);
        }
        self.focus_text_pane();
        let id = self
            .ws
            .open_file(path)
            .map_err(|e| format!("{}: {e:?}", path.display()))?;
        self.after_open(id);
        Ok(id)
    }

    /// Opens in-memory text as a buffer named `path` (which need not exist).
    pub fn open_text(&mut self, path: &Path, text: &str, language: LanguageId) -> BufferId {
        let mut t = DocumentText::from(text);
        t.set_path(Some(path.to_path_buf()));
        let mut doc = TextDocument::new(t);
        doc.set_language(language);
        self.focus_text_pane();
        let id = self.ws.open_document(doc);
        self.after_open(id);
        id
    }

    /// The open text buffer for `path`, compared canonically.
    pub(crate) fn buffer_for_path(&self, path: &Path) -> Option<BufferId> {
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.ws.buffers().find_map(|(id, b)| {
            let p = b.as_text_document()?.path()?;
            let pc = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            (pc == canon).then_some(id)
        })
    }

    fn after_open(&mut self, id: BufferId) {
        self.source = Some(id);
        if let Some(lang) = self.text_doc(id).map(TextDocument::language) {
            self.ensure_lsp(lang);
        }
        self.sync();
        self.refresh_open_plugins();
        self.bump();
    }

    // ----- config and plugins --------------------------------------------------------

    /// Applies the current config: theme and keybinding overrides.
    pub(crate) fn apply_config(&mut self) {
        let cfg = self.config.config().clone();
        self.theme = ThemePalette::named(&cfg.theme);
        // `plugin.NAME` is the config shorthand for opening a plugin's buffer.
        let bindings: BTreeMap<String, String> = cfg
            .keybindings
            .iter()
            .map(|(k, v)| {
                let v = v
                    .strip_prefix("plugin.")
                    .map_or_else(|| v.clone(), |name| format!("open_plugin_buffer:{name}"));
                (k.clone(), v)
            })
            .collect();
        match self.ws.keymap_mut().apply_overrides(&bindings) {
            Ok(_) => {}
            Err(errors) => {
                let first = errors.first().map(|e| format!("{e:?}")).unwrap_or_default();
                self.ws.set_status(
                    Severity::Warning,
                    format!("config: {} keybinding error(s): {first}", errors.len()),
                );
            }
        }
        self.bump();
    }

    /// Re-reads `config.mr` and re-applies it.
    pub fn reload_config(&mut self) {
        if self.config.path().is_none() {
            self.apply_config();
            self.status(Severity::Info, "config: using built-in defaults");
            return;
        }
        match self.config.reload() {
            Ok(_) => {
                self.apply_config();
                self.load_user_plugins();
                self.status(Severity::Info, "config reloaded");
            }
            Err(e) => self.status(Severity::Error, format!("config: {e}")),
        }
    }

    /// Loads user plugins named in the config from the plugin directory.
    fn load_user_plugins(&mut self) {
        let Some(dir) = self.opts.plugin_dir.clone() else {
            return;
        };
        for name in self.config.config().plugins.clone() {
            if self.plugins.plugin(&name).is_some() {
                continue;
            }
            let path = dir.join(format!("{name}.mr"));
            if !path.is_file() {
                continue;
            }
            if let Err(e) = self.plugins.load_from_file(&name, &path) {
                self.ws
                    .set_status(Severity::Error, format!("plugin {name}: {e}"));
            }
        }
        self.next_prompt();
    }

    /// Hot-reloads every plugin (sources unchanged are skipped by the supervisor).
    pub fn reload_plugins(&mut self) {
        let names: Vec<String> = self
            .plugins
            .list_plugins()
            .into_iter()
            .map(|p| p.name)
            .collect();
        let mut swapped = 0;
        let mut errors = Vec::new();
        for name in names {
            match self.plugins.reload_plugin(&name) {
                Ok(zeile_plugin_host::ReloadOutcome::Swapped { .. }) => swapped += 1,
                Ok(_) => {}
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
        self.next_prompt();
        self.refresh_open_plugins();
        if errors.is_empty() {
            self.status(
                Severity::Info,
                format!("plugins reloaded ({swapped} changed)"),
            );
        } else {
            self.status(Severity::Error, errors.join("; "));
        }
    }

    fn watched_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = self
            .plugins
            .list_plugins()
            .into_iter()
            .filter_map(|p| p.source_path)
            .collect();
        if let Some(p) = self.config.path() {
            files.push(p.to_path_buf());
        }
        files
    }

    fn remember_mtimes(&mut self) {
        for path in self.watched_files() {
            let m = mtime(&path);
            self.mtimes.insert(path, m);
        }
    }

    /// Reloads config or plugins whose files changed on disk.
    fn check_hot_reload(&mut self) {
        let config_path = self.config.path().map(Path::to_path_buf);
        let mut config_changed = false;
        let mut plugins_changed = false;
        for path in self.watched_files() {
            let now = mtime(&path);
            let before = self.mtimes.insert(path.clone(), now);
            if before.is_some_and(|b| b != now) {
                if Some(&path) == config_path.as_ref() {
                    config_changed = true;
                } else {
                    plugins_changed = true;
                }
            }
        }
        if config_changed {
            self.reload_config();
        }
        if plugins_changed {
            self.reload_plugins();
        }
    }

    /// Shows the next plugin waiting for capability approval.
    pub(crate) fn next_prompt(&mut self) {
        if self.prompt.is_some() {
            return;
        }
        self.prompt = self
            .plugins
            .list_plugins()
            .into_iter()
            .find(|p| {
                matches!(
                    p.status,
                    zeile_plugin_host::PluginStatus::PendingApproval(_)
                )
            })
            .map(|p| CapabilityPrompt {
                plugin: p.name,
                lines: p.capability_lines,
                expanded: p.pending_reload,
            });
        self.bump();
    }

    fn decide_capabilities(&mut self, plugin: &str, approve: bool) {
        self.prompt = None;
        if approve {
            match self.plugins.approve_plugin(plugin) {
                Ok(()) => {
                    if let Some(path) = &self.opts.lockfile_path {
                        let _ = self.plugins.lockfile().save(path);
                    }
                    self.refresh_plugin(plugin);
                    self.status(Severity::Info, format!("approved plugin {plugin}"));
                }
                Err(e) => self.status(Severity::Error, format!("plugin {plugin}: {e}")),
            }
        } else {
            self.plugins.unload(plugin);
            self.status(Severity::Warning, format!("plugin {plugin} not approved"));
        }
        self.next_prompt();
    }

    // ----- service sync --------------------------------------------------------------

    /// Sends new buffer revisions to syntax, git, and LSP, and requests highlights.
    pub(crate) fn sync(&mut self) {
        let ids: Vec<BufferId> = self
            .ws
            .buffers()
            .filter(|(_, b)| matches!(b, BufferKind::Text(_)))
            .map(|(id, _)| id)
            .collect();
        let live: HashSet<BufferId> = ids.iter().copied().collect();
        let closed: Vec<BufferId> = self
            .synced
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in closed {
            self.synced.remove(&id);
            self.highlighted.remove(&id);
            self.decorations.remove(&id);
            self.symbols.remove(&id);
            self.hub.syntax_close(id);
        }
        for id in ids {
            self.sync_buffer(id);
        }
        self.request_visible_highlights();
    }

    fn sync_buffer(&mut self, id: BufferId) {
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        let revision = doc.revision();
        let modified = doc.is_modified();
        let prev = self.synced.get(&id).copied();
        if prev.is_some_and(|p| p.revision == revision && p.modified == modified) {
            return;
        }
        let edits = doc.take_syntax_edits();
        let language = doc.language();
        let text = doc.text().clone();
        let path = doc.path().map(Path::to_path_buf);
        if self.offline {
            self.synced.insert(
                id,
                SyncState {
                    revision,
                    modified,
                    lsp_open: false,
                },
            );
            return;
        }
        let mut state = prev.unwrap_or(SyncState {
            revision,
            modified,
            lsp_open: false,
        });
        if prev.is_none() {
            self.hub.syntax_open(id, revision, language, &text);
        } else if prev.is_some_and(|p| p.revision != revision) {
            if edits.is_empty() {
                self.hub.syntax_open(id, revision, language, &text);
            } else {
                self.hub.syntax_edit(id, revision, edits, &text);
            }
        }
        self.hub.request_symbols(id);
        if let Some(path) = &path {
            self.hub.request_git_gutter(id, revision, path, &text);
            if let Some(lsp) = self.hub.lsp(language) {
                let version = i32::try_from(revision.0).unwrap_or(i32::MAX);
                let content = text.to_string();
                if state.lsp_open {
                    if prev.is_some_and(|p| p.revision != revision) {
                        lsp.did_change(path, version, &content);
                    }
                } else {
                    lsp.did_open(path, convert::lsp_language_id(language), version, &content);
                    state.lsp_open = true;
                }
                if prev.is_some_and(|p| p.modified) && !modified {
                    lsp.did_save(path, Some(&content));
                }
            }
            if prev.is_some_and(|p| p.modified) && !modified {
                self.refresh_git_status();
            }
        }
        state.revision = revision;
        state.modified = modified;
        self.synced.insert(id, state);
    }

    /// Requests highlights for the reported (or cursor) viewport of each visible buffer.
    fn request_visible_highlights(&mut self) {
        if self.offline {
            return;
        }
        let shown: HashSet<BufferId> = self.ws.panes().map(|p| p.buffer_id).collect();
        for id in shown {
            let Some(doc) = self.text_doc(id) else {
                continue;
            };
            let revision = doc.revision();
            let lines = doc.text().line_count();
            let want = self.viewports.get(&id).cloned().unwrap_or_else(|| {
                let c = self.cursor_line(id);
                c.saturating_sub(HIGHLIGHT_DEFAULT / 2)..c + HIGHLIGHT_DEFAULT
            });
            let want = want.start.min(lines)..want.end.min(lines).max(want.start.min(lines));
            let covered = self.highlighted.get(&id).is_some_and(|(rev, r)| {
                *rev == revision && r.start <= want.start && r.end >= want.end
            });
            if covered {
                continue;
            }
            let range = want.start.saturating_sub(HIGHLIGHT_MARGIN)
                ..(want.end + HIGHLIGHT_MARGIN).min(lines);
            self.hub.request_highlights(id, range.clone());
            self.highlighted.insert(id, (revision, range));
        }
    }

    pub(crate) fn refresh_git_status(&mut self) {
        if self.offline {
            return;
        }
        self.git_status_request = Some(self.hub.request_git_status());
    }

    // ----- background replies --------------------------------------------------------

    /// Applies every available service reply. Returns true when anything changed.
    pub fn process_replies(&mut self) -> bool {
        let replies = self.hub.poll_replies();
        if self.offline {
            // A frozen scene ignores everything the services report.
            return false;
        }
        let any = !replies.is_empty();
        for reply in replies {
            self.handle_reply(reply);
        }
        if any {
            self.bump();
        }
        any
    }

    fn is_current(&self, buffer: BufferId, revision: Revision) -> bool {
        !self.offline
            && self
                .ws
                .buffer(buffer)
                .is_some_and(|b| b.revision() == revision)
    }

    pub(crate) fn handle_reply(&mut self, reply: ServiceReply) {
        if let Some((buffer, revision)) = reply.buffer_tag()
            && !self.is_current(buffer, revision)
        {
            return;
        }
        match reply {
            ServiceReply::SyntaxReady { .. } | ServiceReply::FileIndex { .. } => {}
            ServiceReply::Highlights {
                buffer_id,
                line_range,
                spans,
                ..
            } => self.apply_highlights(buffer_id, line_range, &spans),
            ServiceReply::Symbols {
                buffer_id, symbols, ..
            } => {
                let infos = symbols
                    .into_iter()
                    .map(|s| SymbolInfo {
                        name: s.name,
                        kind: s.kind,
                        line: s.line,
                        depth: s.depth,
                    })
                    .collect();
                self.symbols.insert(buffer_id, infos);
                if self.source == Some(buffer_id) {
                    self.refresh_plugin("outline");
                }
            }
            ServiceReply::GitGutter {
                buffer_id, changes, ..
            } => {
                let deco = self.decorations.entry(buffer_id).or_default();
                deco.gutter_by_line = changes
                    .into_iter()
                    .map(|(line, c)| (line, convert::gutter_mark(c)))
                    .collect();
            }
            ServiceReply::Picker {
                request_id,
                candidates,
                ..
            } => self.on_picker_reply(request_id, candidates),
            ServiceReply::Grep {
                request_id, result, ..
            } => self.on_grep_reply(request_id, result),
            ServiceReply::GitStatus { request_id, result } => {
                if self.git_status_request.is_some_and(|r| r > request_id) {
                    return;
                }
                match result {
                    Ok(items) => {
                        self.git_status = items.iter().map(convert::git_entry).collect();
                        self.prefetch_diffs();
                        self.refresh_plugin("git_status");
                    }
                    Err(e) => {
                        if self.plugin_buffers.contains_key("git_status") {
                            self.ws.set_status(Severity::Warning, format!("git: {e}"));
                        }
                    }
                }
            }
            ServiceReply::GitDiff { request_id, result } => {
                let Some(path) = self.git_diff_requests.remove(&request_id) else {
                    return;
                };
                if let Ok(diff) = result {
                    let diff = zeile_protocol::GitDiff {
                        path: path.clone(),
                        lines: diff.lines,
                    };
                    if let Ok(json) = zeile_protocol::json_payload(&diff) {
                        self.git_diffs.insert(path, json);
                    }
                    if self.git_diff_requests.is_empty() {
                        self.refresh_plugin("git_status");
                    }
                }
            }
            ServiceReply::GitOp { op, result, .. } => {
                if let Err(e) = result {
                    self.ws
                        .set_status(Severity::Error, format!("git {op:?}: {e}"));
                }
            }
            ServiceReply::FileChanged(event) => self.on_file_changed(&event.path, event.kind),
            ServiceReply::Lsp { language, event } => self.on_lsp(language, event),
            ServiceReply::Error(e) => self.ws.set_status(Severity::Warning, e),
        }
    }

    pub(crate) fn apply_highlights(
        &mut self,
        buffer: BufferId,
        line_range: Range<usize>,
        spans: &BTreeMap<usize, Vec<zeile_services::SyntaxSpan>>,
    ) {
        let deco = self.decorations.entry(buffer).or_default();
        let keys: Vec<usize> = deco
            .syntax_runs_by_line
            .range(line_range.clone())
            .map(|(k, _)| *k)
            .collect();
        for k in keys {
            deco.syntax_runs_by_line.remove(&k);
        }
        for (line, line_spans) in spans {
            let runs: Vec<_> = line_spans
                .iter()
                .filter_map(|s| convert::token_face(s.kind).map(|f| (s.start_byte, s.end_byte, f)))
                .collect();
            if !runs.is_empty() {
                deco.syntax_runs_by_line.insert(*line, runs);
            }
        }
    }

    fn prefetch_diffs(&mut self) {
        self.git_diff_requests.clear();
        let wanted: Vec<(String, bool)> = self
            .git_status
            .iter()
            .filter(|e| e.status != zeile_protocol::GitFileStatus::Untracked)
            .take(MAX_PREFETCHED_DIFFS)
            .map(|e| (e.path.clone(), e.staged && !e.unstaged))
            .collect();
        for (path, staged) in wanted {
            let id = self.hub.request_git_diff(Path::new(&path), staged);
            self.git_diff_requests.insert(id, path);
        }
    }

    fn on_file_changed(&mut self, path: &Path, kind: WatchEventKind) {
        let buffer = self.buffer_for_path(path);
        if let Some(id) = buffer {
            let state = self.text_doc(id).map(TextDocument::check_disk_conflict);
            match state {
                Some(DiskState::ExternallyModified) => self.reload_buffer(id),
                Some(DiskState::Conflict) => {
                    self.conflict = Some((
                        id,
                        ConflictBanner {
                            path: self.rel_path(path),
                        },
                    ));
                }
                Some(DiskState::Missing) if kind == WatchEventKind::Removed => {
                    self.ws.set_status(
                        Severity::Warning,
                        format!("{} was deleted on disk", self.rel_path(path)),
                    );
                }
                _ => {}
            }
        }
        if self.git_status_request.is_none() || self.plugin_buffers.contains_key("git_status") {
            self.hub.git_refresh();
            self.refresh_git_status();
        }
    }

    /// Replaces a buffer's text with the file on disk.
    pub(crate) fn reload_buffer(&mut self, id: BufferId) {
        let selection = self
            .pane_showing(id)
            .and_then(|p| self.ws.pane(p))
            .map_or_else(
                || SelectionSet::single(ByteOffset(0)),
                |p| p.selections.clone(),
            );
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        match doc.reload_from_disk(&selection) {
            Ok(applied) => {
                let name = doc
                    .path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                if let Some(p) = self.pane_showing(id).and_then(|p| self.ws.pane_mut(p)) {
                    p.selections = applied.selection;
                }
                self.ws
                    .set_status(Severity::Info, format!("reloaded {name} from disk"));
            }
            Err(e) => self
                .ws
                .set_status(Severity::Error, format!("reload failed: {e:?}")),
        }
        self.sync();
        self.bump();
    }

    // ----- LSP -----------------------------------------------------------------------

    fn ensure_lsp(&mut self, language: LanguageId) {
        if !self.opts.lsp || self.offline || !self.lsp_started.insert(language) {
            return;
        }
        match self.hub.start_default_lsp(language) {
            Ok(true) => {
                let name = self
                    .hub
                    .lsp(language)
                    .map(|c| server_name(&c.config().command))
                    .unwrap_or_default();
                self.lsp_status = Some(format!("{name} starting…"));
            }
            Ok(false) => {}
            Err(e) => self.lsp_status = Some(format!("LSP failed: {e}")),
        }
    }

    /// The language server and position for an LSP request at the primary cursor.
    fn lsp_target(&self, req: &HostRequest) -> Option<(LanguageId, PathBuf, zeile_core::Utf16Pos)> {
        let doc = self.text_doc(req.buffer_id)?;
        let path = doc.path()?.to_path_buf();
        let cursor = req.cursor?;
        Some((doc.language(), path, doc.text().byte_to_utf16(cursor)))
    }

    fn lsp_request(&mut self, req: &HostRequest) {
        let Some((language, path, pos)) = self.lsp_target(req) else {
            self.status(Severity::Warning, "LSP needs a file buffer");
            return;
        };
        self.ensure_lsp(language);
        let Some(lsp) = self.hub.lsp(language) else {
            self.status(
                Severity::Warning,
                format!(
                    "no language server for {}",
                    convert::lsp_language_id(language)
                ),
            );
            return;
        };
        match &req.command {
            CommandId::Hover => self.pending_lsp.hover = Some(lsp.request_hover(&path, pos)),
            CommandId::GotoDefinition => {
                self.pending_lsp.definition = Some(lsp.request_definition(&path, pos));
            }
            CommandId::TriggerCompletion => {
                self.pending_lsp.completion =
                    Some((lsp.request_completion(&path, pos), req.buffer_id));
            }
            CommandId::FormatBuffer => {
                let tab = self.config.config().tab_width;
                self.pending_lsp.format =
                    Some((lsp.request_formatting(&path, tab, true), req.buffer_id));
            }
            _ => {}
        }
    }

    fn rename(&mut self, new_name: &str) {
        let pane = self.ws.active_pane();
        let req = HostRequest {
            command: CommandId::RenameSymbol,
            pane_id: pane.id,
            buffer_id: pane.buffer_id,
            revision: Revision(0),
            cursor: self
                .ws
                .active_buffer()
                .and_then(BufferKind::text)
                .map(|t| pane.selections.primary().cursor(t)),
        };
        let Some((language, path, pos)) = self.lsp_target(&req) else {
            self.status(Severity::Warning, "rename needs a file buffer");
            return;
        };
        match self.hub.lsp(language) {
            Some(lsp) => self.pending_lsp.rename = Some(lsp.request_rename(&path, pos, new_name)),
            None => self.status(Severity::Warning, "no language server for rename"),
        }
    }

    fn on_lsp(&mut self, language: LanguageId, event: LspEvent) {
        let name = self
            .hub
            .lsp(language)
            .map(|c| server_name(&c.config().command))
            .unwrap_or_else(|| convert::lsp_language_id(language).to_owned());
        match event {
            LspEvent::Initialized => self.lsp_status = Some(format!("{name} ready")),
            LspEvent::Exited => {
                self.lsp_status = Some(format!("{name} exited"));
                self.lsp_started.remove(&language);
                self.hub.stop_lsp(language);
                for s in self.synced.values_mut() {
                    s.lsp_open = false;
                }
            }
            LspEvent::Error(e) => self
                .ws
                .set_status(Severity::Warning, format!("{name}: {e}")),
            LspEvent::Diagnostics { path, items } => {
                self.set_diagnostics(PathBuf::from(path), items)
            }
            LspEvent::Hover {
                request_id,
                markdown,
            } => {
                if self.pending_lsp.hover.take() == Some(request_id) {
                    if markdown.trim().is_empty() {
                        self.ws.set_status(Severity::Info, "no hover information");
                    } else {
                        self.overlay = Some(OverlayState::hover(HoverCard {
                            title: name,
                            markdown,
                        }));
                    }
                }
            }
            LspEvent::Definition {
                request_id,
                locations,
            } => {
                if self.pending_lsp.definition.take() != Some(request_id) {
                    return;
                }
                match locations.first() {
                    Some(loc) => {
                        let path = PathBuf::from(&loc.path);
                        if self.open_path(&path).is_ok() {
                            let at = self
                                .ws
                                .active_buffer()
                                .and_then(BufferKind::text)
                                .map(|t| convert::utf16_offset(t, loc.line, loc.col));
                            if let Some(at) = at {
                                let (line, col) = self
                                    .ws
                                    .active_buffer()
                                    .and_then(BufferKind::text)
                                    .map(|t| t.line_col_bytes(at))
                                    .unwrap_or((LineIdx(loc.line), 0));
                                self.goto(line.0, col);
                            }
                        }
                    }
                    None => self.ws.set_status(Severity::Info, "no definition found"),
                }
            }
            LspEvent::Completion { request_id, items } => {
                if let Some((id, buffer)) = self.pending_lsp.completion
                    && id == request_id
                {
                    self.pending_lsp.completion = None;
                    if items.is_empty() {
                        self.ws.set_status(Severity::Info, "no completions");
                    } else if self.ws.active_buffer_id() == buffer {
                        self.overlay = Some(OverlayState::completion(items));
                    }
                }
            }
            LspEvent::Rename {
                request_id,
                edits_by_path,
            } => {
                if self.pending_lsp.rename.take() != Some(request_id) {
                    return;
                }
                let mut files = 0;
                for (path, edits) in edits_by_path {
                    let path = PathBuf::from(path);
                    if let Ok(id) = self.open_path(&path)
                        && self.apply_lsp_edits(id, &edits)
                    {
                        files += 1;
                    }
                }
                self.ws
                    .set_status(Severity::Info, format!("renamed in {files} file(s)"));
            }
            LspEvent::Formatting {
                request_id, edits, ..
            } => {
                if let Some((id, buffer)) = self.pending_lsp.format
                    && id == request_id
                {
                    self.pending_lsp.format = None;
                    if self.apply_lsp_edits(buffer, &edits) {
                        self.ws.set_status(Severity::Info, "formatted");
                    }
                }
            }
        }
    }

    /// Replaces the diagnostics of `path` (inline decorations and the plugin index).
    pub(crate) fn set_diagnostics(&mut self, path: PathBuf, items: Vec<LspDiagnosticItem>) {
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let buffer = self.buffer_for_path(&path);
        if let Some(id) = buffer
            && let Some(text) = self.text_doc(id).map(|d| d.text().clone())
        {
            self.decorations.entry(id).or_default().diagnostics_by_line =
                convert::inline_diagnostics(&items, &text);
        }
        if items.is_empty() {
            self.diagnostics.remove(&canon);
        } else {
            self.diagnostics.insert(canon, items);
        }
        self.refresh_plugin("diagnostics");
    }

    /// Applies LSP text edits (UTF-16 positions) to a text buffer as one transaction.
    pub(crate) fn apply_lsp_edits(&mut self, buffer: BufferId, edits: &[LspTextEdit]) -> bool {
        let Some(text) = self.text_doc(buffer).map(|d| d.text().clone()) else {
            return false;
        };
        let mut changes: Vec<Edit> = edits
            .iter()
            .map(|e| {
                let start =
                    convert::utf16_offset(&text, e.start_line as usize, e.start_char as usize);
                let end = convert::utf16_offset(&text, e.end_line as usize, e.end_char as usize);
                Edit::new(start, end.max(start), e.new_text.clone())
            })
            .collect();
        if changes.is_empty() {
            return false;
        }
        changes.sort_by_key(|e| (e.start, e.end));
        let Ok(set) = ChangeSet::new(changes) else {
            self.ws
                .set_status(Severity::Error, "overlapping edits from server");
            return false;
        };
        match self.ws.apply_transaction(buffer, &Transaction::new(set)) {
            Ok(_) => {
                self.sync();
                self.bump();
                true
            }
            Err(e) => {
                self.ws
                    .set_status(Severity::Error, format!("edit failed: {e:?}"));
                false
            }
        }
    }

    /// Moves to the next or previous inline diagnostic in the active buffer.
    fn jump_diagnostic(&mut self, forward: bool) {
        let id = self.ws.active_buffer_id();
        let line = self.cursor_line(id);
        let Some(deco) = self.decorations.get(&id) else {
            self.status(Severity::Info, "no diagnostics");
            return;
        };
        let lines: Vec<(usize, usize)> = deco
            .diagnostics_by_line
            .iter()
            .flat_map(|(l, ds)| ds.iter().map(move |d| (*l, d.start)))
            .collect();
        let target = if forward {
            lines
                .iter()
                .find(|(l, _)| *l > line)
                .or_else(|| lines.first())
        } else {
            lines
                .iter()
                .rev()
                .find(|(l, _)| *l < line)
                .or_else(|| lines.last())
        };
        match target.copied() {
            Some((l, c)) => self.goto(l, c),
            None => self.status(Severity::Info, "no diagnostics"),
        }
    }

    // ----- commands ------------------------------------------------------------------

    /// Applies the result of a key or command.
    pub(crate) fn handle_outcome(&mut self, outcome: CommandOutcome) -> bool {
        match outcome {
            CommandOutcome::Unhandled => false,
            CommandOutcome::Host(req) => {
                self.handle_host(&req);
                true
            }
            _ => true,
        }
    }

    /// Runs a command the core hands to the host.
    pub(crate) fn handle_host(&mut self, req: &HostRequest) {
        match &req.command {
            CommandId::OpenFilePicker => self.open_file_picker(),
            CommandId::OpenGlobalSearch => self.open_global_search(),
            CommandId::OpenCommandPalette => self.open_command_palette(),
            CommandId::OpenBufferPicker => self.open_buffer_picker(),
            CommandId::OpenPluginBuffer(name) => self.open_plugin_buffer(&plugin_name(name)),
            CommandId::ReloadConfig => self.reload_config(),
            CommandId::ReloadPlugins => self.reload_plugins(),
            CommandId::Hover
            | CommandId::GotoDefinition
            | CommandId::TriggerCompletion
            | CommandId::FormatBuffer => self.lsp_request(req),
            CommandId::RenameSymbol => {
                self.status(Severity::Info, "type :rename NEW_NAME to rename the symbol");
            }
            CommandId::ToggleSidebar => {
                if self.sidebar.is_empty() {
                    let plugin = self
                        .sidebar_plugin
                        .clone()
                        .unwrap_or_else(|| "outline".into());
                    self.show_sidebar(&plugin);
                } else {
                    self.sidebar.clear();
                    self.sidebar_plugin = None;
                }
            }
            CommandId::NextDiagnostic => self.jump_diagnostic(true),
            CommandId::PrevDiagnostic => self.jump_diagnostic(false),
            CommandId::PluginKeyAction(_) => {
                if let Some(BufferKind::Generated(g)) = self.ws.buffer(req.buffer_id) {
                    let plugin = g.plugin_id().to_owned();
                    let line = self.cursor_line(req.buffer_id);
                    self.plugin_key(&plugin, "Enter", line);
                }
            }
            CommandId::Quit => self.save_session(),
            other => {
                self.status(
                    Severity::Warning,
                    format!("{} is not available", other.name()),
                );
            }
        }
        self.bump();
    }

    /// Commands typed on the `:` line that only the app understands. Returns true when
    /// `line` was one of them.
    pub(crate) fn app_command(&mut self, line: &str) -> bool {
        let line = line.trim();
        let (name, arg) = line
            .split_once(' ')
            .map_or((line, ""), |(n, a)| (n, a.trim()));
        match name {
            "stress" => {
                self.open_stress_buffer();
                true
            }
            "replay" => {
                self.export_replay(arg);
                true
            }
            "rename" if !arg.is_empty() => {
                self.rename(arg);
                true
            }
            "reload-config" | "config-reload" => {
                self.reload_config();
                true
            }
            "reload-plugins" | "plugins-reload" => {
                self.reload_plugins();
                true
            }
            _ => false,
        }
    }

    /// Opens a generated 100,000-line Rust buffer.
    pub fn open_stress_buffer(&mut self) {
        let text = crate::scenes::stress_text(100_000);
        let path = self.root.join("stress.rs");
        self.open_text(&path, &text, LanguageId::Rust);
        self.status(Severity::Info, "stress buffer: 100,000 lines");
    }

    /// Writes the latest replay transcript of `plugin` to `scratch/`.
    pub fn export_replay(&mut self, plugin: &str) -> Option<PathBuf> {
        let plugin = if plugin.is_empty() {
            self.telemetry
                .as_ref()
                .map(|t| t.plugin.clone())
                .unwrap_or_default()
        } else {
            plugin_name(plugin)
        };
        let Some(json) = self.plugins.export_replay_trace(&plugin) else {
            self.status(
                Severity::Warning,
                format!("no recorded runs for plugin `{plugin}`"),
            );
            return None;
        };
        let dir = self.root.join("scratch");
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = dir.join(format!("replay-{plugin}-{stamp}.json"));
        let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, json));
        match written {
            Ok(()) => {
                let shown = self.rel_path(&path);
                self.status(Severity::Info, format!("replay written to {shown}"));
                Some(path)
            }
            Err(e) => {
                self.status(Severity::Error, format!("replay: {e}"));
                None
            }
        }
    }

    fn set_projection(&mut self, pane: PaneId, projection: ProjectionKind) {
        let Some(buffer) = self.ws.pane(pane).map(|p| p.buffer_id) else {
            return;
        };
        let is_markdown = self
            .text_doc(buffer)
            .is_some_and(|d| d.language() == LanguageId::Markdown);
        if projection == ProjectionKind::MarkdownRich && !is_markdown {
            self.status(Severity::Warning, "rich Markdown needs a Markdown buffer");
            return;
        }
        if let Some(p) = self.ws.pane_mut(pane) {
            p.projection = projection;
        }
        self.bump();
    }

    fn toggle_projection(&mut self) {
        let pane = self.ws.active_pane_id();
        let next = match self.ws.active_pane().projection {
            ProjectionKind::MarkdownRich => ProjectionKind::RawSource,
            _ => ProjectionKind::MarkdownRich,
        };
        self.set_projection(pane, next);
    }

    fn click(&mut self, pane: PaneId, offset: ByteOffset) {
        self.ws.focus_pane(pane);
        let Some(text) = self.ws.active_buffer().and_then(BufferKind::text).cloned() else {
            return;
        };
        let at = ByteOffset(offset.0.min(text.len_bytes()));
        let range = SelectionRange::point(at);
        let range = if self.ws.mode() == Mode::Insert {
            range
        } else {
            range.min_width_1(&text)
        };
        self.ws.set_selections(SelectionSet::from_range(range));
        self.note_focus();
    }

    /// Tracks the text buffer plugins describe and keeps the outline on the cursor.
    pub(crate) fn note_focus(&mut self) {
        let active = self.ws.active_buffer_id();
        if matches!(self.ws.buffer(active), Some(BufferKind::Text(_)))
            && self.source != Some(active)
        {
            self.source = Some(active);
            self.outline_cursor = None;
            self.refresh_open_plugins();
        }
        if let Some(src) = self.source
            && self.plugin_visible("outline")
        {
            let line = self.cursor_line(src);
            if self.outline_cursor != Some((src, line)) {
                self.outline_cursor = Some((src, line));
                self.refresh_plugin("outline");
            }
        }
    }

    // ----- session -------------------------------------------------------------------

    /// Restores the saved session; returns the number of files reopened.
    pub fn restore_session(&mut self) -> usize {
        let Some(path) = self.opts.session_path.clone() else {
            return 0;
        };
        let Some(session) = Session::load(&path) else {
            return 0;
        };
        if session.root != self.root {
            return 0;
        }
        self.restore(&session)
    }

    /// Reopens the files of `session` and its active file.
    pub fn restore(&mut self, session: &Session) -> usize {
        let mut opened = 0;
        let files: Vec<_> = session.existing_files().into_iter().cloned().collect();
        for f in &files {
            if self.open_path(&f.path).is_ok() {
                session::set_cursor_line(&mut self.ws, f.cursor_line);
                opened += 1;
            }
        }
        if let Some(active) = &session.active
            && let Some(f) = files.iter().find(|f| &f.path == active)
            && self.open_path(&f.path).is_ok()
        {
            session::set_cursor_line(&mut self.ws, f.cursor_line);
        }
        self.drop_empty_scratch();
        self.last_session = Some(self.capture_session());
        opened
    }

    /// Removes the initial empty scratch buffer once real files are open.
    pub fn drop_empty_scratch(&mut self) {
        let scratch: Vec<BufferId> = self
            .ws
            .buffers()
            .filter(|(_, b)| {
                b.as_text_document().is_some_and(|d| {
                    d.path().is_none() && d.text().len_bytes() == 0 && !d.is_modified()
                })
            })
            .map(|(id, _)| id)
            .collect();
        let has_other = self.ws.buffers().count() > scratch.len();
        if has_other {
            for id in scratch {
                if !self.ws.panes().any(|p| p.buffer_id == id) {
                    self.ws.close_buffer(id);
                }
            }
        }
    }

    #[must_use]
    pub fn capture_session(&self) -> Session {
        let active = self
            .source
            .and_then(|s| self.text_doc(s))
            .and_then(TextDocument::path);
        Session::capture(&self.ws, &self.root, active)
    }

    /// Saves the session when persistence is on and it changed.
    pub fn save_session(&mut self) {
        let Some(path) = self.opts.session_path.clone() else {
            return;
        };
        let session = self.capture_session();
        if session.files.is_empty() || self.last_session.as_ref() == Some(&session) {
            return;
        }
        if session.save(&path).is_ok() {
            self.last_session = Some(session);
        }
    }

    // ----- disk conflicts ------------------------------------------------------------

    fn decide_conflict(&mut self, reload: bool) {
        let Some((id, banner)) = self.conflict.take() else {
            return;
        };
        if reload {
            self.reload_buffer(id);
        } else {
            self.status(
                Severity::Info,
                format!("kept your version of {}", banner.path),
            );
        }
    }

    // ----- keys ----------------------------------------------------------------------

    fn prompt_key(&mut self, key: KeyInput) -> bool {
        let Some(plugin) = self.prompt.as_ref().map(|p| p.plugin.clone()) else {
            return false;
        };
        match (key.key, key.printable_char()) {
            (LogicalKey::Enter, _) | (_, Some('y')) => self.decide_capabilities(&plugin, true),
            (LogicalKey::Escape, _) | (_, Some('n')) => self.decide_capabilities(&plugin, false),
            _ => {}
        }
        true
    }

    /// Keys bound by a focused plugin buffer (`s` stage, `d` diff, ...) go to the plugin.
    fn generated_key(&mut self, key: KeyInput) -> bool {
        if self.ws.mode() != Mode::Normal || self.ws.keymap().is_pending() {
            return false;
        }
        let Some(BufferKind::Generated(g)) = self.ws.active_buffer() else {
            return false;
        };
        let plugin = g.plugin_id().to_owned();
        let name = match (key.key, key.printable_char()) {
            (LogicalKey::Enter, _) if !key.ctrl && !key.alt => "Enter".to_owned(),
            (_, Some(c)) => c.to_string(),
            _ => return false,
        };
        let bound = name == "Enter"
            || self
                .plugins
                .view(&plugin)
                .is_some_and(|v| v.keys.contains_key(&name));
        if !bound {
            return false;
        }
        let line = self.cursor_line(self.ws.active_buffer_id());
        self.plugin_key(&plugin, &name, line);
        true
    }

    fn command_line_enter(&mut self, key: KeyInput) -> bool {
        if self.ws.mode() != Mode::CommandLine || key.key != LogicalKey::Enter {
            return false;
        }
        let Some(cl) = self.ws.command_line() else {
            return false;
        };
        if cl.kind != zeile_core::PromptKind::Command {
            return false;
        }
        let input = cl.input.clone();
        let name = input.trim().split(' ').next().unwrap_or_default();
        if !matches!(
            name,
            "stress"
                | "replay"
                | "rename"
                | "reload-config"
                | "config-reload"
                | "reload-plugins"
                | "plugins-reload"
        ) {
            return false;
        }
        self.ws.handle_key(KeyInput::new(LogicalKey::Escape));
        self.app_command(&input)
    }

    fn quit_hook(&mut self) {
        if self.ws.quit_requested() {
            self.save_session();
        }
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn server_name(command: &str) -> String {
    Path::new(command)
        .file_name()
        .map_or_else(|| command.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Accepts `git.status`, `git-status`, and `git_status` for the built-in plugin names.
pub(crate) fn plugin_name(name: &str) -> String {
    name.trim().replace(['.', '-'], "_")
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.save_session();
        self.hub.shutdown();
    }
}

impl EditorHost for Controller {
    fn workspace(&self) -> &Workspace {
        &self.ws
    }

    fn decorations(&self, buffer: BufferId) -> Option<&BufferDecorations> {
        self.decorations.get(&buffer)
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn chrome(&self) -> ChromeInfo {
        ChromeInfo {
            project: self
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            telemetry: self.telemetry.clone(),
            lsp_status: self.lsp_status.clone(),
            open_plugins: self
                .plugin_buffers
                .iter()
                .filter(|(_, id)| self.ws.panes().any(|p| p.buffer_id == **id))
                .map(|(name, _)| name.clone())
                .chain(self.sidebar_plugin.iter().cloned())
                .collect(),
        }
    }

    fn overlay(&self) -> Option<&UiOverlay> {
        self.overlay_ui()
    }

    fn sidebar(&self) -> &[SidebarPanel] {
        &self.sidebar
    }

    fn panel_document(&self, _buffer: BufferId) -> Option<&UiDocument> {
        None
    }

    fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
        self.prompt.as_ref()
    }

    fn conflict(&self) -> Option<&ConflictBanner> {
        self.conflict.as_ref().map(|(_, b)| b)
    }

    fn theme(&self) -> ThemePalette {
        self.theme
    }

    fn setup(&mut self, waker: UiWaker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    fn poll(&mut self, now_secs: f64) -> bool {
        let before = self.version;
        self.process_replies();
        self.sync();
        if now_secs - self.last_reload_check >= HOT_RELOAD_INTERVAL {
            self.last_reload_check = now_secs;
            self.check_hot_reload();
        }
        if now_secs - self.last_session_save >= SESSION_INTERVAL {
            self.last_session_save = now_secs;
            self.save_session();
        }
        self.version != before
    }

    fn visible_lines(&mut self, pane: PaneId, lines: Range<usize>) {
        if let Some(buffer) = self.ws.pane(pane).map(|p| p.buffer_id) {
            self.viewports.insert(buffer, lines);
        }
    }

    fn handle_key(&mut self, key: KeyInput) -> bool {
        let used = if self.prompt.is_some() {
            self.prompt_key(key)
        } else if let Some(used) = self.overlay_key(key) {
            used
        } else if self.command_line_enter(key) || self.generated_key(key) {
            true
        } else {
            let out = self.ws.handle_key(key);
            self.handle_outcome(out)
        };
        self.note_focus();
        self.sync();
        self.quit_hook();
        self.bump();
        used
    }

    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        self.ws
            .set_ime_preedit((!text.is_empty()).then(|| ImePreedit {
                text: text.to_owned(),
                cursor,
            }));
        self.bump();
    }

    fn ime_commit(&mut self, text: &str) {
        self.ws.set_ime_preedit(None);
        if self.ws.mode() == Mode::Insert && !text.is_empty() {
            let out = self
                .ws
                .execute_command(CommandId::InsertText(text.to_owned()));
            self.handle_outcome(out);
            self.sync();
        }
        self.bump();
    }

    fn command(&mut self, command: UiCommand) {
        match command {
            UiCommand::FocusPane(p) => {
                self.ws.focus_pane(p);
            }
            UiCommand::Click { pane, offset } => self.click(pane, offset),
            UiCommand::ActivateLine { pane, line } => {
                self.ws.focus_pane(pane);
                self.goto(line, 0);
                if let Some(BufferKind::Generated(g)) = self.ws.active_buffer() {
                    let plugin = g.plugin_id().to_owned();
                    self.plugin_key(&plugin, "Enter", line);
                }
            }
            UiCommand::SetProjection { pane, projection } => self.set_projection(pane, projection),
            UiCommand::ToggleProjection => self.toggle_projection(),
            UiCommand::ToggleFold { pane, start_line } => {
                if let Some(p) = self.ws.pane_mut(pane) {
                    p.folds
                        .retain(|&(s, _)| s + 1 != start_line && s != start_line);
                }
            }
            UiCommand::OpenPluginBuffer(name) => self.toggle_plugin_buffer(&plugin_name(&name)),
            UiCommand::OpenFilePicker => self.open_file_picker(),
            UiCommand::OpenGlobalSearch => self.open_global_search(),
            UiCommand::OpenCommandPalette => self.open_command_palette(),
            UiCommand::OpenBufferPicker => self.open_buffer_picker(),
            UiCommand::ReloadPlugins => self.reload_plugins(),
            UiCommand::ReloadConfig => self.reload_config(),
            UiCommand::PluginAction { plugin, action } => self.plugin_action(&plugin, action),
            UiCommand::OverlayPick(i) => self.overlay_pick(i),
            UiCommand::OverlayClose => self.overlay = None,
            UiCommand::CapabilityDecision { plugin, approve } => {
                self.decide_capabilities(&plugin, approve);
            }
            UiCommand::ConflictDecision { reload_from_disk } => {
                self.decide_conflict(reload_from_disk)
            }
        }
        self.note_focus();
        self.sync();
        self.bump();
    }

    fn apply_scene(&mut self, name: &str) {
        crate::scenes::apply(self, name);
        self.bump();
    }
}
