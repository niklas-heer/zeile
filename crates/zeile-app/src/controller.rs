//! The editor controller: owns the workspace, background services, plugins, and config,
//! and implements [`EditorHost`] for the Rune adapter.
//!
//! Every background reply is tagged with `(buffer_id, revision)` or a request id; replies
//! that no longer match the buffer or the open request are dropped.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use zeile_core::DiskState;
use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, CommandId, CommandOutcome, DocumentText, Edit,
    HostRequest, ImePreedit, KeyInput, KeyStep, KeymapPreset, LanguageId, LineIdx, LogicalKey,
    Mode, PaneId, ProjectionKind, Revision, Severity, TextDocument, Transaction, Utf16Pos,
    Workspace,
};
use zeile_display::{BufferDecorations, RulerMark, ThemeCatalog};
use zeile_plugin_host::{
    ApprovalRequest, ApproveError, ConfigManager, DenyOutcome, PluginBrokerPolicy, PluginSupervisor,
};
use zeile_protocol::{GitStatusEntry, SymbolInfo, UiDocument, UiToast};
use zeile_services::{
    LspDiagnosticItem, LspEvent, LspRequestId, LspServerConfig, LspTextEdit, OrgAgendaItem,
    RequestId, ServiceHub, ServiceHubConfig, ServiceReply, SyntaxEngine, VaultGraph,
    WatchEventKind,
};
use zeile_ui_rune::{
    BufferTab, CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, HoverCard,
    LiveModuleLayout, LiveUi, OpenDialog, PasteRequest, QuitConfirm, SidebarPanel, StartPage,
    ThemePalette, UiCommand, UiOverlay, UiWaker, ViewPrefs, VmTelemetry,
};

use crate::advice::Original;
use crate::agents::AgentStudio;
use crate::convert;
use crate::git_workbench::GitWorkbench;
use crate::inspector::{INSPECTOR, InspectorState, InspectorTab};
use crate::languages::{LanguageSettings, ServerChoice};
use crate::live::LiveState;
use crate::notes::{FoldCycle, Knowledge};
use crate::overlay::OverlayState;
use crate::plugins::{DirListings, HostPayloads, Part, PathCache, ViewGate};
use crate::reviews::ForgeCache;
use crate::session::{self, Session};
use crate::settings::ConfigStudio;
use crate::shell::{
    BRANCH_INTERVAL, FILES_PLUGIN, PointerSelect, SearchMarks, ToastQueue, WrappedExport,
};
use crate::studio::Studio;
use crate::themes::{CustomThemes, FALLBACK_DARK};

/// Lines highlighted beyond the visible range, so small scrolls need no new request.
const HIGHLIGHT_MARGIN: usize = 60;
/// Lines highlighted around the cursor before the UI reports a viewport.
const HIGHLIGHT_DEFAULT: usize = 160;
/// Seconds between config/plugin file modification checks.
const HOT_RELOAD_INTERVAL: Duration = Duration::from_secs(1);
/// Seconds between session saves.
const SESSION_INTERVAL: f64 = 5.0;
/// Diff previews fetched after each git status (bounds the work per refresh).
const MAX_PREFETCHED_DIFFS: usize = 24;
/// Keys typed this soon after a capability prompt opens are ignored, so typing that was
/// meant for the editor can never answer a prompt a background reload just raised.
pub(crate) const PROMPT_GUARD: Duration = Duration::from_millis(500);
/// How long the choice of a prompt about an agent's work must rest before a key takes it.
/// A Tab typed in passing must not aim the Enter after it.
const CHOICE_REST: Duration = PROMPT_GUARD;

/// What marks the top folder of a project.
const PROJECT_FILES: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "go.mod",
    "pyproject.toml",
];

/// How the controller starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerOptions {
    pub root: PathBuf,
    /// Whether `root` is a folder someone opened. Otherwise Zeile only started there, and
    /// nothing looks through it ([`ServiceHubConfig::explore`]).
    pub project: bool,
    /// Where the session is saved; `None` disables persistence.
    pub session_path: Option<PathBuf>,
    /// Where approved plugin capabilities are kept; `None` keeps them in memory.
    pub lockfile_path: Option<PathBuf>,
    /// The user's `config.mr`; `None` uses the built-in defaults.
    pub config_path: Option<PathBuf>,
    /// Directory of user plugins named in `config.mr`.
    pub plugin_dir: Option<PathBuf>,
    /// Directory of standalone `*.mr` theme files; `None` loads none.
    pub themes_dir: Option<PathBuf>,
    /// Watch the workspace for external changes.
    pub watch: bool,
    /// Start language servers found on `PATH`.
    pub lsp: bool,
    /// The local usage database; `None` keeps stats in memory.
    pub stats_path: Option<PathBuf>,
    /// Read the machine: the live Omarchy theme, `repot` projects, and agent providers.
    /// Agent turns start real provider processes only when this is set.
    pub system: bool,
    /// The private agent thread store; `None` keeps threads in memory.
    pub agent_threads_path: Option<PathBuf>,
}

impl ControllerOptions {
    /// No persistence, no watcher, no language servers: for tests and headless renders.
    #[must_use]
    pub fn isolated(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            project: true,
            session_path: None,
            lockfile_path: None,
            config_path: None,
            plugin_dir: None,
            themes_dir: None,
            watch: false,
            lsp: false,
            stats_path: None,
            system: false,
            agent_threads_path: None,
        }
    }

    /// The interactive defaults: XDG session, lockfile, config, and plugins.
    #[must_use]
    pub fn interactive(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            session_path: session::default_session_path(&root),
            root,
            project: true,
            lockfile_path: session::default_lockfile_path(),
            config_path: zeile_plugin_host::default_config_path(),
            plugin_dir: session::user_plugin_dir(),
            themes_dir: zeile_plugin_host::default_themes_dir(),
            watch: true,
            lsp: true,
            stats_path: zeile_services::default_stats_path(),
            system: true,
            agent_threads_path: zeile_services::default_stats_path()
                .and_then(|p| p.parent().map(|d| d.join("threads.db"))),
        }
    }
}

/// What the services last saw of a text buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncState {
    pub(crate) revision: Revision,
    pub(crate) modified: bool,
    pub(crate) language: LanguageId,
    pub(crate) path: Option<PathBuf>,
    /// Generation of the language server that got `didOpen` for this buffer.
    pub(crate) lsp_open: Option<u64>,
}

/// One outstanding LSP request: the server instance it went to and the buffer revision it
/// describes. A reply from another server, for another id, or for an edited buffer is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingReq {
    pub(crate) language: LanguageId,
    pub(crate) server_gen: u64,
    pub(crate) request_id: LspRequestId,
    pub(crate) buffer: BufferId,
    pub(crate) revision: Revision,
}

impl PendingReq {
    fn matches(&self, language: LanguageId, server_gen: u64, request_id: LspRequestId) -> bool {
        self.language == language && self.server_gen == server_gen && self.request_id == request_id
    }
}

/// Outstanding LSP requests; a reply for anything else is stale.
#[derive(Debug, Default)]
pub(crate) struct PendingLsp {
    pub(crate) hover: Option<PendingReq>,
    pub(crate) definition: Option<PendingReq>,
    pub(crate) completion: Option<PendingReq>,
    pub(crate) rename: Option<PendingReq>,
    pub(crate) format: Option<PendingReq>,
}

impl PendingLsp {
    /// Takes the request in `slot` only when the reply is for it, so an older reply never
    /// clears a newer request.
    fn take(
        slot: &mut Option<PendingReq>,
        language: LanguageId,
        server_gen: u64,
        request_id: LspRequestId,
    ) -> Option<PendingReq> {
        if slot.is_some_and(|r| r.matches(language, server_gen, request_id)) {
            slot.take()
        } else {
            None
        }
    }

    /// Forgets every request sent to server `server_gen` of `language`.
    fn forget_server(&mut self, language: LanguageId, server_gen: u64) {
        for slot in [
            &mut self.hover,
            &mut self.definition,
            &mut self.completion,
            &mut self.rename,
            &mut self.format,
        ] {
            if slot.is_some_and(|r| r.language == language && r.server_gen == server_gen) {
                *slot = None;
            }
        }
    }
}

/// Which pending request a new LSP request fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LspSlot {
    Hover,
    Definition,
    Completion,
    Rename,
    Format,
}

/// The capability prompt on screen: what the user sees and exactly what approving grants.
#[derive(Debug, Clone)]
pub(crate) struct PromptState {
    pub(crate) ui: CapabilityPrompt,
    pub(crate) request: ApprovalRequest,
    /// When the prompt (or its latest content) appeared, or the last key that was no
    /// answer; see [`PROMPT_GUARD`].
    pub(crate) opened_at: Instant,
    /// When a key last moved the choice; see [`CHOICE_REST`].
    pub(crate) moved_at: Option<Instant>,
}

impl PromptState {
    fn new(request: ApprovalRequest) -> Self {
        Self {
            ui: CapabilityPrompt {
                plugin: request.name.clone(),
                lines: {
                    let mut lines = request.added.describe();
                    if !request.shared_modules.is_empty() {
                        lines.push(format!("Uses {}", request.shared_modules.join(", ")));
                    }
                    lines
                },
                expanded: request.expanded,
                ask: None,
            },
            request,
            opened_at: Instant::now(),
            moved_at: None,
        }
    }

    pub(crate) fn armed(&self) -> bool {
        self.opened_at.elapsed() >= PROMPT_GUARD
    }

    fn is_uninvited(&self) -> bool {
        let ask = self.ui.ask.as_ref();
        ask.is_some_and(zeile_ui_rune::CapabilityAsk::is_uninvited)
    }
}

/// The last isolated environment launch prepared by this controller (used for diagnostics
/// and deterministic tests when `ControllerOptions::system` is false).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvLaunchRecord {
    pub(crate) prepared: crate::environments::PreparedLaunch,
    pub(crate) spawned: bool,
}

/// The editor behind the UI.
pub struct Controller {
    pub(crate) ws: Workspace,
    pub(crate) workspace_epoch: u64,
    pub(crate) live_notes: crate::live_notes::LiveNotes,
    pub(crate) root: PathBuf,
    pub(crate) opts: ControllerOptions,
    pub(crate) hub: ServiceHub,
    pub(crate) waker: Arc<Mutex<Option<UiWaker>>>,
    pub(crate) plugins: PluginSupervisor,
    pub(crate) extensions: crate::extensions::ExtensionState,
    /// Set while the person has everything off that plugins and live sessions change.
    pub(crate) suspension: Option<crate::extensions::Suspension>,
    pub(crate) config: ConfigManager,
    /// The UI palette of [`Controller::theme_id`].
    pub(crate) theme: ThemePalette,
    /// Built-in and custom themes.
    pub(crate) themes: ThemeCatalog,
    /// The active (or, while the theme picker is open, previewed) catalog theme.
    pub(crate) theme_id: String,
    /// Where custom themes came from, and the files that failed.
    pub(crate) custom_themes: CustomThemes,
    pub(crate) styles: crate::styles::Styles,
    /// The inspector's tab and last replay verdict.
    pub(crate) inspector: InspectorState,
    /// The version, plugin runs and time the shown inspector was last built for.
    pub(crate) inspector_seen: (u64, u64, f64),
    pub(crate) authoring: crate::authoring::Authoring,
    /// `config.mr` keybindings applied on top of the keymap home.
    pub(crate) keymap_overrides: usize,
    /// The keybindings of the built-in default config; the keymap homes already carry
    /// their own equivalents, so only entries that differ are applied as overrides.
    pub(crate) default_bindings: BTreeMap<String, String>,
    pub(crate) decorations: HashMap<BufferId, BufferDecorations>,
    pub(crate) symbols: HashMap<BufferId, Vec<SymbolInfo>>,
    /// LSP diagnostics by absolute path.
    pub(crate) diagnostics: BTreeMap<PathBuf, Vec<LspDiagnosticItem>>,
    pub(crate) git_status: Vec<GitStatusEntry>,
    /// Diff lines by workspace-relative path and side (`true` = staged, index vs `HEAD`).
    pub(crate) git_diffs: BTreeMap<(String, bool), Vec<String>>,
    git_diff_requests: HashMap<RequestId, (String, bool)>,
    git_status_request: Option<RequestId>,
    /// Plugin name to its generated buffer.
    pub(crate) plugin_buffers: BTreeMap<String, BufferId>,
    /// Plugin shown in the sidebar.
    pub(crate) sidebar_plugin: Option<String>,
    pub(crate) sidebar: Vec<SidebarPanel>,
    /// Docked panels the person closed in this window, see [`Self::is_closed`].
    pub(crate) closed_panels: BTreeSet<String>,
    /// The panel the window should bring into view.
    pub(crate) panel_request: Option<String>,
    pub(crate) overlay: Option<OverlayState>,
    pub(crate) gallery_job: Option<crate::gallery::GalleryJob>,
    pub(crate) last_env_launch: Option<EnvLaunchRecord>,
    pub(crate) prompt: Option<PromptState>,
    pub(crate) conflict: Option<(BufferId, ConflictBanner)>,
    /// The unsaved-changes confirmation after a vetoed window close.
    pub(crate) quit_confirm: Option<QuitConfirm>,
    /// The user chose to discard unsaved changes and quit.
    force_quit: bool,
    /// The editor asks the UI to close the window.
    wants_quit: bool,
    /// `shutdown` ran (it is idempotent).
    shut_down: bool,
    pub(crate) version: u64,
    pub(crate) synced: HashMap<BufferId, SyncState>,
    highlighted: HashMap<BufferId, (Revision, Range<usize>)>,
    viewports: HashMap<BufferId, Range<usize>>,
    /// The text buffer plugins describe (the last focused text buffer).
    pub(crate) source: Option<BufferId>,
    pub(crate) telemetry: Option<VmTelemetry>,
    lsp_status: Option<String>,
    lsp_started: HashSet<LanguageId>,
    /// The user's `languages.toml`: extension mappings and language server overrides.
    pub(crate) languages: LanguageSettings,
    pub(crate) pending_lsp: PendingLsp,
    /// Bumped whenever plugin inputs change (diagnostics, git, symbols), so plugin views
    /// re-render only when something they read changed.
    pub(crate) inputs_rev: u64,
    /// The same for the parts that say so themselves; see [`Controller::part_changed`].
    pub(crate) part_revs: [u64; Part::ALL.len()],
    /// Counts what each plugin saved, so nobody else runs again for it.
    pub(crate) storage_revs: HashMap<String, u64>,
    /// Plugins to refresh once the service replies at hand are all applied.
    pub(crate) deferred_refresh: Option<BTreeSet<String>>,
    pub(crate) payloads: RefCell<HostPayloads>,
    pub(crate) paths: RefCell<PathCache>,
    pub(crate) started: Instant,
    pub(crate) view_gates: HashMap<String, ViewGate>,
    mtimes: HashMap<PathBuf, Option<SystemTime>>,
    last_reload_check: Instant,
    last_session_save: f64,
    last_session: Option<Session>,
    /// The theme and keymap home picked interactively; saved in the session so they
    /// survive restarts, and cleared when `config.mr` is reloaded.
    pub(crate) chosen_theme: Option<String>,
    pub(crate) shortcuts_requested: bool,
    /// A paste that waits for the system clipboard.
    paste_request: Option<PasteRequest>,
    /// Pastes that asked for the clipboard so far.
    pub(crate) pastes: u64,
    /// The key that runs a command now belongs to a plugin or a live session.
    pub(crate) others_key: bool,
    /// The latest paste when the person last pressed the way out. What a key of a plugin
    /// asked for until then is dropped.
    pub(crate) stopped_pastes: u64,
    /// The system dialog to show next.
    pub(crate) open_dialog: Option<OpenDialog>,
    pub(crate) chosen_keymap: Option<KeymapPreset>,
    /// The cursor line the outline last rendered for.
    outline_cursor: Option<(BufferId, usize)>,
    /// Scenes freeze the content: background replies for buffers are ignored.
    pub(crate) offline: bool,
    /// Distraction-free zen mode.
    pub(crate) zen_mode: bool,
    /// Minimal chrome: no top toolbar.
    pub(crate) minimal_mode: bool,
    pub(crate) compact_chrome: bool,
    /// Width of the zen text column (from `config.mr`, scenes may override it).
    pub(crate) zen_width: u32,
    /// The sidebar plugin shown before zen mode (restored on the way out).
    pub(crate) sidebar_before_zen: Option<Option<String>>,
    /// The workspace vault graph and Org agenda as last scanned from disk.
    pub(crate) vault_disk: VaultGraph,
    pub(crate) agenda_disk: Vec<OrgAgendaItem>,
    pub(crate) vault_request: Option<RequestId>,
    pub(crate) agenda_request: Option<RequestId>,
    /// Bumped whenever a disk scan arrives.
    pub(crate) knowledge_rev: u64,
    /// The disk scans overlaid with open note buffers, keyed by their inputs.
    pub(crate) knowledge_cache: RefCell<Option<Rc<Knowledge>>>,
    /// Global fold visibility per pane (`S-tab`).
    pub(crate) fold_cycle: HashMap<PaneId, FoldCycle>,
    /// The Knowledge Graph panel buffer, and the vault panel it draws.
    pub(crate) graph_buffer: Option<BufferId>,
    pub(crate) graph_doc: UiDocument,
    /// Terminal, projects, agents, stats, plugin management, and the Omarchy theme.
    pub(crate) studio: Studio,
    /// Toasts on screen: plugin `editor.notify` calls and host confirmations.
    pub(crate) toasts: ToastQueue,
    /// The start page while it is open.
    pub(crate) start: Option<StartPage>,
    /// The focused buffer and its revision when the start page opened: an edit under the
    /// page takes it down, so nobody types into a buffer they cannot see.
    pub(crate) start_anchor: Option<(BufferId, u64)>,
    /// The current git branch (`""` outside a repository).
    pub(crate) branch: String,
    last_branch_check: f64,
    /// Lines matching the last search, per buffer, for the overview ruler.
    pub(crate) search_marks: RefCell<HashMap<BufferId, SearchMarks>>,
    /// The command that renders the Wrapped PNG headlessly (this binary; the export adds
    /// `--snap PATH --scene wrapped`). Empty where there is none.
    pub(crate) export_renderer: Vec<OsString>,
    /// The Wrapped PNG render in flight.
    pub(crate) wrapped_export: Option<WrappedExport>,
    /// The theme every scene is painted in (`--theme NAME` next to `--scene`).
    pub(crate) scene_theme: Option<String>,
    /// Highlights palette previews of open buffers.
    pub(crate) preview_syntax: Option<SyntaxEngine>,
    /// Folder listings the file tree last read.
    pub(crate) dir_listings: DirListings,
    /// The full-canvas Git Workbench and what its answers belong to.
    pub(crate) git: GitWorkbench,
    /// What the forge last answered: the Reviews tab and the `forge_reviews` plugin read it.
    pub(crate) forge: ForgeCache,
    /// Installed fonts, the resolved typography, and the Config Studio.
    pub(crate) config_studio: ConfigStudio,
    /// The full-canvas Agent Studio: threads, providers, and the composer.
    pub(crate) agents: AgentStudio,
    /// Live sessions and the worker that prepares plugin versions.
    pub(crate) live: LiveState,
    /// Popups a plugin draws.
    pub(crate) popups: RefCell<crate::popup::Popups>,
}

impl Controller {
    /// Starts services and loads config and the built-in plugins.
    #[must_use]
    pub fn new(mut opts: ControllerOptions) -> Self {
        let root = std::fs::canonicalize(&opts.root).unwrap_or_else(|_| opts.root.clone());
        opts.root.clone_from(&root);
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
            explore: opts.project,
            waker: Some(hub_waker),
            ..ServiceHubConfig::new(root.clone())
        });
        let config = opts
            .config_path
            .as_deref()
            .map_or_else(ConfigManager::load_default, ConfigManager::load_or_default);
        zeile_protocol::sources::prepare_builtin_plugins();
        let (lockfile, created) = session::load_lockfile(opts.lockfile_path.as_deref());
        if created && let Some(path) = &opts.lockfile_path {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = lockfile.save(path);
        }
        let mut plugins = PluginSupervisor::new(lockfile, PluginBrokerPolicy::for_workspace(&root));
        plugins.set_shared_modules_dir(
            opts.config_path
                .as_deref()
                .or(opts.plugin_dir.as_deref())
                .and_then(Path::parent)
                .map(|dir| dir.join("modules")),
        );
        let agents = AgentStudio::new(
            opts.agent_threads_path
                .as_deref()
                .and_then(AgentStudio::open_store),
            opts.system,
        );
        let mut studio = Studio::new(opts.stats_path.as_deref());
        if opts.system {
            studio.omarchy = zeile_services::load_omarchy_theme();
            studio.omarchy_gen = zeile_services::omarchy_theme_generation();
        }
        let languages = LanguageSettings::load_beside(opts.config_path.as_deref());
        let mut c = Self {
            ws: Workspace::new(),
            workspace_epoch: 0,
            live_notes: Default::default(),
            root,
            opts,
            hub,
            waker,
            plugins,
            extensions: Default::default(),
            suspension: None,
            theme: ThemePalette::dark(),
            themes: ThemeCatalog::new(),
            theme_id: FALLBACK_DARK.to_owned(),
            custom_themes: CustomThemes::default(),
            styles: Default::default(),
            inspector: InspectorState::default(),
            inspector_seen: (0, 0, 0.0),
            authoring: Default::default(),
            keymap_overrides: 0,
            default_bindings: ConfigManager::load_default().config().keybindings.clone(),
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
            closed_panels: BTreeSet::new(),
            panel_request: None,
            overlay: None,
            gallery_job: None,
            last_env_launch: None,
            prompt: None,
            conflict: None,
            quit_confirm: None,
            force_quit: false,
            wants_quit: false,
            shut_down: false,
            version: 1,
            synced: HashMap::new(),
            highlighted: HashMap::new(),
            viewports: HashMap::new(),
            source: None,
            telemetry: None,
            lsp_status: None,
            lsp_started: HashSet::new(),
            languages,
            pending_lsp: PendingLsp::default(),
            inputs_rev: 0,
            part_revs: [0; Part::ALL.len()],
            storage_revs: HashMap::new(),
            deferred_refresh: None,
            payloads: RefCell::default(),
            paths: RefCell::default(),
            started: Instant::now(),
            view_gates: HashMap::new(),
            mtimes: HashMap::new(),
            last_reload_check: Instant::now(),
            last_session_save: 0.0,
            last_session: None,
            chosen_theme: None,
            shortcuts_requested: false,
            paste_request: None,
            pastes: 0,
            others_key: false,
            stopped_pastes: 0,
            open_dialog: None,
            chosen_keymap: None,
            outline_cursor: None,
            offline: false,
            zen_mode: false,
            minimal_mode: false,
            compact_chrome: false,
            zen_width: 780,
            sidebar_before_zen: None,
            vault_disk: VaultGraph::default(),
            agenda_disk: Vec::new(),
            vault_request: None,
            agenda_request: None,
            knowledge_rev: 0,
            knowledge_cache: RefCell::new(None),
            fold_cycle: HashMap::new(),
            graph_buffer: None,
            graph_doc: UiDocument::default(),
            studio,
            toasts: ToastQueue::default(),
            start: None,
            start_anchor: None,
            branch: String::new(),
            last_branch_check: 0.0,
            search_marks: RefCell::new(HashMap::new()),
            // The test harness is not an editor: tests name a renderer themselves.
            // The test binary is no renderer: a test names its own.
            export_renderer: std::env::current_exe()
                .ok()
                .filter(|_| !cfg!(test))
                .map(|exe| vec![exe.into_os_string()])
                .unwrap_or_default(),
            wrapped_export: None,
            scene_theme: None,
            preview_syntax: None,
            dir_listings: DirListings::default(),
            git: GitWorkbench::default(),
            forge: ForgeCache::default(),
            config_studio: ConfigStudio::default(),
            agents,
            live: LiveState::default(),
            popups: RefCell::default(),
        };
        c.live.work.reload_in_place = !c.opts.system;
        c.ws.set_folders(Some(c.root.clone()), dirs::home_dir());
        for (name, _) in zeile_protocol::BUILTIN_PLUGINS {
            if let Err(e) = c.plugins.load_builtin(name) {
                c.ws.set_status(Severity::Error, format!("plugin {name}: {e}"));
            }
        }
        if let Some(first) = c.languages.warnings.first() {
            let more = c.languages.warnings.len() - 1;
            let tail = if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            };
            c.ws.set_status(Severity::Warning, format!("languages.toml: {first}{tail}"));
        }
        c.refresh_config_origin();
        c.apply_config();
        c.load_user_plugins();
        c.mount_layout_panel();
        c.remember_mtimes();
        c.start_font_discovery();
        c.refresh_git_status();
        c.refresh_branch();
        c.request_knowledge();
        c
    }

    // ----- small accessors -----------------------------------------------------------

    pub(crate) fn bump(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    pub(crate) fn status(&mut self, severity: Severity, text: impl Into<String>) {
        let text = text.into();
        // An error also raises a toast: the status line is easy to miss.
        if severity == Severity::Error {
            self.error_toast(&text);
        }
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
        self.paths.borrow_mut().relative(&self.root, path)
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
        self.ws.place_cursor(ByteOffset((start + col).min(end)));
        self.bump();
    }

    // ----- opening buffers -----------------------------------------------------------

    /// Opens a file in the active pane (reusing its buffer when already open, even an
    /// unsaved in-memory one that has no file on disk yet).
    pub fn open_path(&mut self, path: &Path) -> Result<BufferId, String> {
        if let Some(id) = self.buffer_for_path(path) {
            self.show_text_buffer(id);
            self.start = None;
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

    /// Opens a user-chosen path (file picker, CLI argument, or drag-and-drop). Local
    /// `.zeile-env.json` bundles open in the static confirmation preview instead of running
    /// anything or overwriting config; ordinary files open normally.
    pub fn open_user_path(&mut self, path: &Path) -> Result<Option<BufferId>, String> {
        if crate::environments::is_bundle_path(path) && std::fs::symlink_metadata(path).is_ok() {
            self.open_environment_import(path);
            return Ok(None);
        }
        self.open_path(path).map(Some)
    }

    /// Opens CLI file arguments. Ordinary files open as text buffers; a `.zeile-env.json`
    /// bundle triggers the static confirmation screen without executing any bundled code.
    pub fn open_cli_paths(&mut self, files: &[PathBuf]) -> Vec<String> {
        let mut errors = Vec::new();
        let mut opened_normal = 0usize;
        let mut bundle_path: Option<PathBuf> = None;
        for f in files {
            if crate::environments::is_bundle_path(f) && std::fs::symlink_metadata(f).is_ok() {
                if bundle_path.is_none() {
                    bundle_path = Some(f.clone());
                }
                continue;
            }
            match self.open_path(f) {
                Ok(_) => opened_normal += 1,
                Err(e) => errors.push(e),
            }
        }
        if opened_normal > 0 {
            self.drop_empty_scratch();
        }
        if let Some(path) = bundle_path {
            if opened_normal == 0 && !self.offline {
                self.open_start_page();
            }
            self.open_environment_import(&path);
        }
        errors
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

    /// Opens a named buffer without a file (welcome text, samples, generated stress text):
    /// its tab shows `name`, and `:w` asks for a path instead of writing into the cwd.
    pub fn open_scratch(&mut self, name: &str, text: &str, language: LanguageId) -> BufferId {
        self.focus_text_pane();
        let id = self.ws.open_scratch(name, text, language);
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
        // Opening anything leaves the start page.
        self.start = None;
        self.apply_extension_mapping(id);
        if let Some(lang) = self.text_doc(id).map(TextDocument::language) {
            self.ensure_lsp(lang);
        }
        self.apply_cached_diagnostics(id);
        self.sync();
        self.refresh_open_plugins();
        self.bump();
    }

    /// Gives a file the parser `languages.toml` maps its extension to. Only a language
    /// that came from the path itself is replaced, so an explicit choice
    /// ([`Self::open_text`] with another language, scratch buffers) stays.
    fn apply_extension_mapping(&mut self, id: BufferId) {
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        let Some(path) = doc.path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(language) = self.languages.language_for_path(&path)
            && doc.language() == LanguageId::from_path(&path)
            && doc.language() != language
        {
            doc.set_language(language);
        }
    }

    // ----- config and plugins --------------------------------------------------------

    /// Applies the current config: custom themes, the theme, the keymap home, and the
    /// keybinding overrides on top of it.
    pub(crate) fn apply_config(&mut self) {
        let cfg = self.config.config().clone();
        self.apply_theme_config(&cfg);
        let preset = KeymapPreset::parse(&cfg.keymap).unwrap_or_else(|| {
            self.ws.set_status(
                Severity::Warning,
                format!("config: unknown keymap `{}`, using helix", cfg.keymap),
            );
            KeymapPreset::Helix
        });
        self.set_keymap_preset(preset);
        self.minimal_mode = cfg.minimal_chrome;
        self.zen_width = cfg.zen_width;
        self.bump();
    }

    /// Re-reads `config.mr` and re-applies it.
    pub fn reload_config(&mut self) {
        // An explicit reload makes `config.mr` the source of truth again.
        self.chosen_theme = None;
        self.chosen_keymap = None;
        if self.config.path().is_none() {
            self.apply_config();
            self.status(Severity::Info, "config: using built-in defaults");
            return;
        }
        self.remember_config_mtime();
        let previous = self.config.config().plugins.clone();
        match self.config.reload() {
            Ok(_) => {
                self.refresh_config_origin();
                self.apply_config();
                self.reconcile_plugins(&previous);
                self.refresh_settings_view();
                self.status(Severity::Info, "config reloaded");
            }
            Err(e) => self.status(Severity::Error, format!("config: {e}")),
        }
    }

    /// Drop registrations removed from config without disturbing plugins the
    /// user enabled separately in the manager.
    pub(crate) fn reconcile_plugins(&mut self, previous: &[String]) {
        for name in previous {
            if self.config.config().plugins.contains(name)
                || self.plugins.plugin(name).is_none_or(|p| p.builtin)
            {
                continue;
            }
            if self.prompt.as_ref().is_some_and(|p| p.ui.plugin == *name) {
                self.prompt = None;
            }
            self.close_plugin_views(name);
            self.plugins.unload(name);
        }
        self.load_user_plugins();
        self.poll_extensions();
    }

    /// Loads user plugins named in the config from the plugin directory.
    pub(crate) fn load_user_plugins(&mut self) {
        let Some(dir) = self.opts.plugin_dir.clone() else {
            return;
        };
        for (name, path) in self.missing_plugins(&dir) {
            if let Err(e) = self.plugins.load_from_file(&name, &path) {
                self.ws
                    .set_status(Severity::Error, format!("plugin {name}: {e}"));
            }
        }
        self.next_prompt();
    }

    /// The plugins `config.mr` names that have a file and are not loaded, because the file came
    /// later, such as from `zeile plugin install`.
    fn missing_plugins(&self, dir: &Path) -> Vec<(String, PathBuf)> {
        let names = self.config.config().plugins.iter();
        names
            .filter(|name| {
                self.plugins.plugin(name).is_none() && !self.studio.disabled.contains(*name)
            })
            .filter_map(|name| {
                // A Git install (`plugins/<name>/` with a manifest) or a single `<name>.mr`.
                let path = zeile_services::installed_plugin_entry(dir, name)?;
                Some((name.clone(), path))
            })
            .collect()
    }

    /// Hot-reloads every plugin (sources unchanged are skipped by the supervisor).
    pub fn reload_plugins(&mut self) {
        self.load_user_plugins();
        let names: Vec<String> = self
            .plugins
            .list_plugins()
            .into_iter()
            .map(|p| p.name)
            .collect();
        self.reload_plugins_named(names);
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
        // A directory timestamp catches newly created and removed imports, including
        // recovery after a failed compile. File timestamps catch in-place edits.
        if let Some(dir) = self.plugins.shared_modules_dir() {
            files.push(dir.to_owned());
            files.extend(
                zeile_protocol::SharedModuleDir::new(dir)
                    .list()
                    .iter()
                    .map(|name| dir.join(format!("{name}.mr"))),
            );
        }
        files
    }

    fn remember_mtimes(&mut self) {
        let mut files = self.watched_files();
        if let Some(dir) = &self.opts.plugin_dir {
            files.extend(self.missing_plugins(dir).into_iter().map(|(_, path)| path));
        }
        for path in files {
            let m = mtime(&path);
            self.mtimes.insert(path, m);
        }
    }

    /// Notes the config file's modification time as seen, so the hot-reload check does
    /// not answer a write (or reload) Zeile just made itself.
    pub(crate) fn remember_config_mtime(&mut self) {
        if let Some(path) = self.config.path().map(Path::to_path_buf) {
            self.remember_mtime(&path);
        }
    }

    /// The same for another watched file Zeile just wrote.
    pub(crate) fn remember_mtime(&mut self, path: &Path) {
        self.mtimes.insert(path.to_path_buf(), mtime(path));
    }

    /// Reloads config or plugins whose files changed on disk.
    pub(crate) fn check_hot_reload(&mut self) {
        let config_path = self.config.path().map(Path::to_path_buf);
        let mut config_changed = false;
        let mut modules_changed = false;
        let mut changed = HashSet::new();
        for path in self.watched_files() {
            let now = mtime(&path);
            let before = self.mtimes.insert(path.clone(), now);
            if before.is_some_and(|b| b != now) {
                if Some(&path) == config_path.as_ref() {
                    config_changed = true;
                } else {
                    modules_changed |= self
                        .plugins
                        .shared_modules_dir()
                        .is_some_and(|dir| path.starts_with(dir));
                    changed.insert(path);
                }
            }
        }
        if modules_changed {
            config_changed |= config_path.as_ref().is_some_and(|p| p.is_file());
            self.invalidate_module_preview();
        }
        if config_changed {
            self.config_file_changed();
        }
        if self.missing_plugin_changed() {
            self.load_user_plugins();
        }
        if changed.is_empty() {
            return;
        }
        // A plugin's own file concerns that plugin only. A shared module may be what any
        // plugin's failed update was waiting for, so everything read from disk tries again.
        let names = self
            .plugins
            .list_plugins()
            .into_iter()
            .filter(|p| {
                p.source_path
                    .as_ref()
                    .is_some_and(|path| modules_changed || changed.contains(path))
            })
            .map(|p| p.name)
            .collect();
        self.reload_plugins_named(names);
    }

    /// Whether a plugin that is not loaded got a new file.
    fn missing_plugin_changed(&mut self) -> bool {
        let Some(dir) = &self.opts.plugin_dir else {
            return false;
        };
        let mut changed = false;
        for (_, path) in self.missing_plugins(dir) {
            let now = mtime(&path);
            changed |= self.mtimes.insert(path, now) != Some(now);
        }
        changed
    }

    /// Shows the next plugin waiting for capability approval.
    pub(crate) fn next_prompt(&mut self) {
        if self.prompt.is_some() {
            return;
        }
        let keys = self.key_requests();
        let mut waiting = self.plugins.pending_approvals().into_iter().chain(keys);
        if let Some(request) = waiting.find(|r| self.may_prompt_for(r)) {
            self.open_prompt(request, false);
        }
        self.bump();
    }

    /// `entered` says that the person went to it, so it has the keyboard. One about a live
    /// change that opens on its own leaves even a half typed chord alone.
    pub(crate) fn open_prompt(&mut self, request: ApprovalRequest, entered: bool) {
        let mut state = self.prompt_state(request);
        if let Some(ask) = &mut state.ui.ask {
            ask.entered = entered;
        }
        if state.is_uninvited() {
            self.note_live_question(&state.request);
        } else {
            self.ws.keymap_mut().reset_pending();
        }
        self.prompt = Some(state);
        self.bump();
    }

    fn prompt_state(&self, request: ApprovalRequest) -> PromptState {
        let ask = self.live_ask(&request);
        let mut state = PromptState::new(request);
        if let Some((ask, lines)) = ask {
            state.ui.ask = Some(ask);
            state.ui.lines = lines;
        }
        state
    }

    /// Approves (only what the prompt showed) or denies (keeping any approved version).
    pub(crate) fn decide_capabilities(&mut self, plugin: &str, approve: bool) {
        let Some(state) = self.prompt.as_ref() else {
            return;
        };
        if state.ui.plugin != plugin {
            return;
        }
        if (approve || state.ui.ask.is_some()) && !state.armed() {
            return;
        }
        let req = state.request.clone();
        if req.name.starts_with(zeile_ui_rune::LIVE_KEYS) {
            self.decide_live_keys(&req, approve);
            self.next_prompt();
            return;
        }
        let mut lost = Vec::new();
        if approve && state.ui.ask.is_some() {
            let shown = state.ui.lines.clone();
            self.settle_layers();
            lost = self.lost_to_request(&req);
            let now = self.live_ask(&req).map(|(_, lines)| lines);
            if now.is_some_and(|now| now != shown) {
                // The same yes would take away something else by now.
                self.prompt = None;
                self.open_prompt(req, true);
                self.status(Severity::Info, "This changed. Read it again.");
                return;
            }
        }
        let answered = self.answer_words(&req, approve);
        if approve {
            self.prompt = None;
            if self.is_live(plugin) {
                let result = self.plugins.approve_pending_checked(
                    &req.name,
                    &req.source_hash,
                    &req.added_capabilities,
                );
                match result {
                    Ok(()) => {
                        if let Some(answered) = answered {
                            self.permission_answered(answered);
                        }
                        self.agree_to_module(plugin, lost);
                        self.start_approved_live(plugin, req.capabilities.externs);
                        self.status(Severity::Info, format!("approved {plugin}"));
                    }
                    Err(e) => self.approval_refused(plugin, e),
                }
            } else if self.plugins.has_offer(plugin) {
                self.replace_kept(&req);
            } else {
                self.start_approved(req);
            }
        } else if self.plugins.pending_approval(plugin).is_none_or(|now| {
            (now.generation, &now.source_hash) != (req.generation, &req.source_hash)
        }) {
            // Something else asks by now, and the answer is not about that.
            self.prompt = None;
        } else if self.refuse_kept(plugin) {
            self.prompt = None;
        } else {
            self.prompt = None;
            let live = self.is_live(plugin);
            // The same source under another name would only ask the same again.
            for copy in self.plugins.live_copies(plugin) {
                if self.plugins.deny_pending(&copy).is_ok() {
                    self.live_denied(&copy);
                }
            }
            match self.plugins.deny_pending(plugin) {
                Ok(outcome) if live => {
                    self.live_denied(plugin);
                    if outcome == DenyOutcome::Held {
                        self.take_back_held(plugin);
                    }
                    if let Some(answered) = answered {
                        self.permission_answered(answered);
                    }
                    self.status(Severity::Info, format!("{plugin}: change not allowed"));
                }
                Ok(DenyOutcome::KeptPrevious { .. }) => self.status(
                    Severity::Warning,
                    format!("plugin {plugin}: update denied; the approved version keeps running"),
                ),
                Ok(DenyOutcome::Unloaded) => {
                    self.status(Severity::Warning, format!("plugin {plugin} not approved"));
                    self.kept_decided(plugin);
                }
                Ok(DenyOutcome::NothingPending | DenyOutcome::Held) => {}
                Err(e) => self.status(Severity::Error, format!("plugin {plugin}: {e}")),
            }
        }
        self.refresh_inspector();
        self.next_prompt();
    }

    /// The approval of `plugin` did not count, because something else waits by now.
    pub(crate) fn approval_refused(&mut self, plugin: &str, error: ApproveError) {
        match error {
            ApproveError::Stale { current, .. } => {
                // A hot reload changed what is waiting: show that instead, re-armed.
                if self.prompt.is_none() {
                    self.open_prompt(*current, false);
                }
                self.status(
                    Severity::Warning,
                    "Plugin changed on disk; review updated capabilities",
                );
            }
            ApproveError::NotPending(_) => {}
            e => self.status(Severity::Error, format!("plugin {plugin}: {e}")),
        }
    }

    pub(crate) fn save_lockfile(&self) {
        if let Some(path) = &self.opts.lockfile_path {
            let _ = self.plugins.lockfile().save(path);
        }
    }

    /// The version of installed `plugin` the person approved runs now.
    pub(crate) fn plugin_approved(&mut self, plugin: &str) {
        self.save_lockfile();
        if self.config.config().layout.sidebar_panel == plugin {
            self.mount_layout_panel();
        }
        self.status(Severity::Info, format!("approved plugin {plugin}"));
        self.kept_decided(plugin);
        self.refresh_inspector();
        self.next_prompt();
    }

    // ----- service sync --------------------------------------------------------------

    /// Sends new buffer revisions to syntax, git, and LSP, and requests highlights. Closed
    /// buffers get `didClose` and lose their caches.
    pub(crate) fn sync(&mut self) {
        self.expire_input_filter();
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
            if let Some(state) = self.synced.remove(&id) {
                self.lsp_close(&state);
            }
            self.highlighted.remove(&id);
            self.decorations.remove(&id);
            self.symbols.remove(&id);
            self.viewports.remove(&id);
            self.live_notes.forget(id);
            self.forget_search_marks(id);
            self.hub.syntax_close(id);
            if self.source == Some(id) {
                self.source = None;
            }
            if self.conflict.as_ref().is_some_and(|(b, _)| *b == id) {
                self.conflict = None;
            }
        }
        for id in ids {
            self.sync_buffer(id);
        }
        self.request_visible_highlights();
    }

    /// `didClose` for a buffer the running server still knows.
    fn lsp_close(&self, state: &SyncState) {
        if let (Some(server_gen), Some(path)) = (state.lsp_open, &state.path)
            && self.hub.lsp_generation(state.language) == Some(server_gen)
        {
            self.hub.lsp_did_close(state.language, path);
        }
    }

    fn sync_buffer(&mut self, id: BufferId) {
        // A scratch buffer can acquire a suffix for the first time on Save As.
        if let Some(doc) = self.text_doc(id)
            && doc.path().is_some()
            && self
                .synced
                .get(&id)
                .is_some_and(|p| p.path.as_deref() != doc.path())
        {
            self.apply_extension_mapping(id);
            if let Some(language) = self.text_doc(id).map(TextDocument::language) {
                self.ensure_lsp(language);
            }
        }
        let Some(BufferKind::Text(doc)) = self.ws.buffer(id) else {
            return;
        };
        let revision = doc.revision();
        let modified = doc.is_modified();
        let language = doc.language();
        let path = doc.path().map(Path::to_path_buf);
        let want_lsp = if path.is_some() && !self.offline {
            self.hub.lsp_generation(language)
        } else {
            None
        };
        let prev = self.synced.get(&id).cloned();
        if prev.as_ref().is_some_and(|p| {
            p.revision == revision
                && p.modified == modified
                && p.language == language
                && p.path == path
                && p.lsp_open == want_lsp
        }) {
            return;
        }
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        if prev
            .as_ref()
            .is_none_or(|p| p.path != path || p.language != language)
        {
            self.live_notes.track_source(
                id,
                path.as_deref()
                    .filter(|p| zeile_core::document::code_embed_language(p).is_some()),
            );
        }
        if language == LanguageId::Markdown {
            self.live_notes.note_changed(id);
        }
        let edits = doc.take_syntax_edits();
        let text = doc.text().clone();
        if self.offline {
            self.synced.insert(
                id,
                SyncState {
                    revision,
                    modified,
                    language,
                    path,
                    lsp_open: None,
                },
            );
            return;
        }
        let changed = prev.as_ref().is_none_or(|p| p.revision != revision);
        let reopened = prev
            .as_ref()
            .is_none_or(|p| p.language != language || p.path != path);
        if reopened || (changed && edits.is_empty()) {
            self.highlighted.remove(&id);
            self.hub.syntax_open_with_grammar(
                id,
                revision,
                language,
                &text,
                path.as_deref().and_then(|p| self.languages.grammar(p)),
            );
        } else if changed {
            // The answers of the workers replace these, but may take a while.
            if let Some(deco) = self.decorations.get_mut(&id) {
                deco.follow(&edits);
            }
            self.follow_plugin_diagnostics(id, &edits);
            self.hub.syntax_edit(id, revision, edits, &text);
        }
        if changed || reopened {
            self.hub.request_symbols(id);
        }
        let mut lsp_open = prev.as_ref().and_then(|p| p.lsp_open);
        // A rename (`:w other.rs`) or language change closes the old document first.
        if let Some(p) = &prev
            && (p.path != path || p.language != language)
        {
            self.lsp_close(p);
            lsp_open = None;
        }
        // The server exited or was replaced: the new one has never seen this buffer.
        if lsp_open.is_some() && lsp_open != want_lsp {
            lsp_open = None;
        }
        let saved = prev.as_ref().is_some_and(|p| p.modified) && !modified;
        if changed || saved {
            self.record_buffer_activity(id, language, text.line_count(), saved);
        }
        if let Some(path) = &path {
            if changed || prev.as_ref().is_some_and(|p| p.path.as_ref() != Some(path)) {
                self.hub.request_git_gutter(id, revision, path, &text);
            }
            if let Some(server_gen) = want_lsp {
                let version = i32::try_from(revision.0).unwrap_or(i32::MAX);
                let content = text.to_string();
                if lsp_open.is_none() {
                    let lang_id = convert::lsp_language_id(language);
                    self.hub
                        .lsp_did_open(language, path, lang_id, version, &content);
                    lsp_open = Some(server_gen);
                } else if changed {
                    self.hub.lsp_did_change(language, path, version, &content);
                }
                if saved {
                    self.hub.lsp_did_save(language, path, Some(&content));
                }
            }
            if saved {
                self.refresh_git_status();
                if language.is_rich_prose() {
                    self.request_knowledge();
                }
            }
        }
        // `config.mr` saved in a pane applies at once: theme, keys, fonts, and sizes.
        let config_saved = saved && path.as_deref().is_some_and(|p| self.is_config_path(p));
        self.synced.insert(
            id,
            SyncState {
                revision,
                modified,
                language,
                path,
                lsp_open,
            },
        );
        if config_saved {
            self.config_file_changed();
        }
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
        // A batch of agent updates repaints only when it changed what is on screen.
        let visible = replies
            .iter()
            .any(|r| !matches!(r, ServiceReply::AgentStream { .. }));
        self.apply_replies(replies);
        if visible {
            self.bump();
        }
        any
    }

    /// Applies replies in order. A language server or Git answers file by file, so the
    /// plugins they concern refresh once, after the last one.
    pub(crate) fn apply_replies(&mut self, replies: Vec<ServiceReply>) {
        self.deferred_refresh = Some(BTreeSet::new());
        // Preserve the order of service replies, publishing consecutive agent
        // updates to the UI and Morrow together, once per batch.
        let mut batch = Vec::new();
        for reply in replies {
            if let ServiceReply::AgentStream { thread_id, event } = reply {
                batch.push((thread_id, event));
            } else {
                if !batch.is_empty() {
                    self.apply_agent_batch(batch.drain(..));
                }
                self.handle_reply(reply);
            }
        }
        if !batch.is_empty() {
            self.apply_agent_batch(batch);
        }
        for name in self.deferred_refresh.take().unwrap_or_default() {
            self.refresh_plugin(&name);
        }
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
                self.part_changed(Part::Symbols);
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
                        self.part_changed(Part::GitStatus);
                        self.prefetch_diffs();
                        self.part_changed(Part::GitDiffs);
                        self.refresh_plugin("git_status");
                        // The file tree badges its rows with the same status.
                        self.refresh_plugin(FILES_PLUGIN);
                    }
                    Err(e) => {
                        if self.plugin_buffers.contains_key("git_status") {
                            self.ws.set_status(Severity::Warning, format!("git: {e}"));
                        }
                    }
                }
            }
            ServiceReply::GitDiff { request_id, result } => {
                let Some(key) = self.git_diff_requests.remove(&request_id) else {
                    return;
                };
                if let Ok(diff) = result {
                    // The reply names its side; trust it over the request bookkeeping.
                    self.git_diffs.insert((key.0, diff.staged), diff.lines);
                    self.part_changed(Part::GitDiffs);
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
            ServiceReply::CodeEmbed {
                buffer_id,
                line,
                request_id,
                result,
                ..
            } => {
                self.receive_embed((buffer_id, line), request_id, result);
            }
            ServiceReply::VaultGraph { request_id, graph } => {
                self.on_vault_graph(request_id, graph);
            }
            ServiceReply::OrgAgenda { request_id, items } => {
                self.on_org_agenda(request_id, items);
            }
            ServiceReply::FileChanged(event) => {
                if Self::is_note_path(&event.path) {
                    self.request_knowledge();
                }
                if event.kind != WatchEventKind::Modified {
                    self.files_changed();
                }
                self.on_file_changed(&event.path, event.kind);
            }
            ServiceReply::Lsp {
                language,
                server_gen,
                event,
            } => self.on_lsp(language, server_gen, event),
            ServiceReply::AgentStream { thread_id, event } => {
                self.on_agent_stream(&thread_id, event);
            }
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

    /// Requests the staged and the unstaged diff of each changed file, so a partially staged
    /// file shows both sides.
    fn prefetch_diffs(&mut self) {
        self.git_diff_requests.clear();
        let wanted: Vec<(String, bool)> = self
            .git_status
            .iter()
            .filter(|e| e.status != zeile_protocol::GitFileStatus::Untracked)
            .flat_map(|e| {
                let staged = e.staged.then(|| (e.path.clone(), true));
                let unstaged = e.unstaged.then(|| (e.path.clone(), false));
                staged.into_iter().chain(unstaged)
            })
            .take(MAX_PREFETCHED_DIFFS)
            .collect();
        let keep: HashSet<&(String, bool)> = wanted.iter().collect();
        self.git_diffs.retain(|k, _| keep.contains(k));
        for (path, staged) in wanted {
            let id = self.hub.request_git_diff(Path::new(&path), staged);
            self.git_diff_requests.insert(id, (path, staged));
        }
    }

    pub(crate) fn on_file_changed(&mut self, path: &Path, kind: WatchEventKind) {
        self.live_notes.invalidate_file(&self.root, path);
        let buffer = self.buffer_for_path(path);
        // Unattributed watcher events must not navigate away from an agent conversation.
        let following = self.studio.agent.follow_enabled
            && !self.agents.open
            && !self.agents.follow_thread_only
            && kind != WatchEventKind::Removed;
        // The root is canonical; compare against the canonical path so symlinked
        // locations (macOS `/var` -> `/private/var`) still count as inside it.
        let inside_root = || {
            std::fs::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .starts_with(&self.root)
        };
        if buffer.is_none() && following && path.is_file() && inside_root() {
            self.follow_external_edit(path, None);
        }
        if let Some(id) = buffer {
            let state = self.text_doc(id).map(TextDocument::check_disk_conflict);
            match state {
                Some(DiskState::ExternallyModified) if following => {
                    let old = self.text_doc(id).map(|d| d.text().to_string());
                    self.reload_buffer(id);
                    self.follow_external_edit(path, old.as_deref());
                }
                Some(DiskState::Missing) if kind == WatchEventKind::Removed => {
                    self.ws.set_status(
                        Severity::Warning,
                        format!("{} was deleted on disk", self.rel_path(path)),
                    );
                }
                Some(state) => self.disk_changed(id, path, state),
                None => {}
            }
        }
        self.git_files_changed();
        if self.git_status_request.is_none() || self.plugin_buffers.contains_key("git_status") {
            self.hub.git_refresh();
            self.refresh_git_status();
        }
    }

    /// Shows what somebody else wrote to the file of buffer `id`, or asks when there are
    /// unsaved edits.
    pub(crate) fn disk_changed(&mut self, id: BufferId, path: &Path, state: DiskState) {
        match state {
            DiskState::ExternallyModified => self.reload_buffer(id),
            DiskState::Conflict => {
                let banner = ConflictBanner {
                    path: self.rel_path(path),
                    live: None,
                };
                self.conflict = Some((id, banner));
            }
            DiskState::Clean | DiskState::Missing => {}
        }
    }

    /// Replaces a buffer's text with the file on disk.
    pub(crate) fn reload_buffer(&mut self, id: BufferId) {
        let Some(BufferKind::Text(doc)) = self.ws.buffer(id) else {
            return;
        };
        let name = doc.path().map(|p| self.rel_path(p)).unwrap_or_default();
        let mut reloaded_lines = None;
        match self.ws.reload_buffer(id) {
            Ok(()) => {
                reloaded_lines = self.text_doc(id).map(|doc| doc.text().line_count());
                self.ws
                    .set_status(Severity::Info, format!("reloaded {name} from disk"));
            }
            Err(e) => self
                .ws
                .set_status(Severity::Error, format!("reload failed: {e:?}")),
        }
        // Text from disk (an agent, `git checkout`) is not typed by the user: move the
        // stats baseline so the next sync records no edit.
        if let Some(lines) = reloaded_lines {
            self.studio.set_line_baseline(id, lines);
        }
        self.sync();
        self.bump();
    }

    // ----- LSP -----------------------------------------------------------------------

    /// The folder a language server for `language` works in. Without an open project that is
    /// the project the file belongs to, or none: a server started in the home folder would
    /// read all of it.
    pub(crate) fn lsp_root(&self, language: LanguageId) -> Option<PathBuf> {
        if self.opts.project {
            return Some(self.root.clone());
        }
        self.ws
            .buffers()
            .filter_map(|(_, b)| match b {
                BufferKind::Text(doc) if doc.language() == language => doc.path(),
                _ => None,
            })
            .find_map(|path| {
                path.ancestors()
                    .skip(1)
                    .take_while(|dir| *dir != self.root)
                    .find(|dir| PROJECT_FILES.iter().any(|f| dir.join(f).exists()))
                    .map(Path::to_path_buf)
            })
    }

    fn ensure_lsp(&mut self, language: LanguageId) {
        if !self.opts.lsp || self.offline {
            return;
        }
        let Some(root) = self.lsp_root(language) else {
            return;
        };
        if !self.lsp_started.insert(language) {
            return;
        }
        let started = match self.languages.server(language) {
            None => self.hub.start_default_lsp_in(language, &root),
            Some(ServerChoice::Disabled) => Ok(false),
            Some(ServerChoice::Command { command, args }) => {
                if self.hub.lsp(language).is_some_and(|c| !c.has_exited()) {
                    Ok(false)
                } else {
                    LspServerConfig::custom(command, args, &root)
                        .and_then(|config| self.hub.start_lsp(language, config))
                        .map(|_| true)
                }
            }
        };
        match started {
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
    fn lsp_target(&self, req: &HostRequest) -> Option<(LanguageId, PathBuf, Utf16Pos)> {
        let doc = self.text_doc(req.buffer_id)?;
        let path = doc.path()?.to_path_buf();
        let cursor = req.cursor?;
        Some((doc.language(), path, doc.text().byte_to_utf16(cursor)))
    }

    /// Records a sent request in `slot`, cancelling the one it replaces.
    fn track_lsp(&mut self, slot: LspSlot, req: PendingReq) {
        let pending = &mut self.pending_lsp;
        let slot = match slot {
            LspSlot::Hover => &mut pending.hover,
            LspSlot::Definition => &mut pending.definition,
            LspSlot::Completion => &mut pending.completion,
            LspSlot::Rename => &mut pending.rename,
            LspSlot::Format => &mut pending.format,
        };
        if let Some(old) = slot.replace(req) {
            self.hub
                .lsp_cancel_request(old.language, old.server_gen, old.request_id);
        }
    }

    fn lsp_request(&mut self, req: &HostRequest) {
        let Some((language, path, pos)) = self.lsp_target(req) else {
            self.status(Severity::Warning, "LSP needs a file buffer");
            return;
        };
        self.ensure_lsp(language);
        // A server that just started must see `didOpen` before the request.
        self.sync();
        let revision = self
            .text_doc(req.buffer_id)
            .map_or(Revision(0), TextDocument::revision);
        let tab = self.config.config().tab_width;
        let sent = match &req.command {
            CommandId::Hover => self
                .hub
                .lsp_request_hover(language, &path, pos)
                .map(|r| (LspSlot::Hover, r)),
            CommandId::GotoDefinition => self
                .hub
                .lsp_request_definition(language, &path, pos)
                .map(|r| (LspSlot::Definition, r)),
            CommandId::TriggerCompletion => self
                .hub
                .lsp_request_completion(language, &path, pos)
                .map(|r| (LspSlot::Completion, r)),
            CommandId::FormatBuffer => self
                .hub
                .lsp_request_formatting(language, &path, tab, true)
                .map(|r| (LspSlot::Format, r)),
            _ => return,
        };
        match sent {
            Some((slot, (server_gen, request_id))) => self.track_lsp(
                slot,
                PendingReq {
                    language,
                    server_gen,
                    request_id,
                    buffer: req.buffer_id,
                    revision,
                },
            ),
            None => self.status(
                Severity::Warning,
                format!(
                    "no language server for {}",
                    convert::lsp_language_id(language)
                ),
            ),
        }
    }

    /// The identifier under the primary caret of the active buffer, with its UTF-16
    /// position, when the buffer is a file.
    pub(crate) fn rename_target(&self) -> Option<(BufferId, Revision, Utf16Pos, String)> {
        let pane = self.ws.active_pane();
        let doc = self.text_doc(pane.buffer_id)?;
        doc.path()?;
        let text = doc.text();
        let sel = pane.selections.primary();
        let cursor = if self.ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(text)
        };
        let (line, col) = text.line_col_bytes(cursor);
        let line_text = text.line_text_without_newline(line);
        let line_text: &str = line_text.as_ref();
        let col = col.min(line_text.len());
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let start = line_text[..col]
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(col, |(i, _)| i);
        let end = line_text[col..]
            .char_indices()
            .find(|(_, c)| !is_word(*c))
            .map_or(line_text.len(), |(i, _)| col + i);
        let word = line_text[start..end].to_owned();
        Some((
            pane.buffer_id,
            doc.revision(),
            text.byte_to_utf16(cursor),
            word,
        ))
    }

    /// Sends `textDocument/rename` for the symbol at `pos` of `buffer` as it was at
    /// `revision`.
    pub(crate) fn rename_at(
        &mut self,
        buffer: BufferId,
        revision: Revision,
        pos: Utf16Pos,
        new_name: &str,
    ) {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            self.status(Severity::Warning, "rename needs a new name");
            return;
        }
        let Some(doc) = self.text_doc(buffer) else {
            return;
        };
        if doc.revision() != revision {
            self.status(Severity::Warning, "rename cancelled: the buffer changed");
            return;
        }
        let language = doc.language();
        let Some(path) = doc.path().map(Path::to_path_buf) else {
            self.status(Severity::Warning, "rename needs a file buffer");
            return;
        };
        self.ensure_lsp(language);
        self.sync();
        match self.hub.lsp_request_rename(language, &path, pos, new_name) {
            Some((server_gen, request_id)) => self.track_lsp(
                LspSlot::Rename,
                PendingReq {
                    language,
                    server_gen,
                    request_id,
                    buffer,
                    revision,
                },
            ),
            None => self.status(Severity::Warning, "no language server for rename"),
        }
    }

    fn rename(&mut self, new_name: &str) {
        match self.rename_target() {
            Some((buffer, revision, pos, _)) => self.rename_at(buffer, revision, pos, new_name),
            None => self.status(Severity::Warning, "rename needs a file buffer"),
        }
    }

    /// True when the text of `buffer` is still at `revision`.
    fn at_revision(&self, buffer: BufferId, revision: Revision) -> bool {
        self.text_doc(buffer)
            .is_some_and(|d| d.revision() == revision)
    }

    pub(crate) fn on_lsp(&mut self, language: LanguageId, server_gen: u64, event: LspEvent) {
        let name = self
            .hub
            .lsp(language)
            .map(|c| server_name(&c.config().command))
            .unwrap_or_else(|| convert::lsp_language_id(language).to_owned());
        // A newer server for this language already runs: this event is from the old one.
        let superseded = self
            .hub
            .lsp_generation(language)
            .is_some_and(|g| g != server_gen);
        let pending = &mut self.pending_lsp;
        match event {
            LspEvent::Initialized => {
                if !superseded {
                    self.lsp_status = Some(format!("{name} ready"));
                }
            }
            LspEvent::Exited => {
                pending.forget_server(language, server_gen);
                if superseded {
                    return;
                }
                self.lsp_status = Some(format!("{name} exited"));
                self.lsp_started.remove(&language);
                // Only this language's buffers lose their server; others keep theirs.
                for s in self.synced.values_mut() {
                    if s.language == language {
                        s.lsp_open = None;
                    }
                }
            }
            LspEvent::Error(e) => self
                .ws
                .set_status(Severity::Warning, format!("{name}: {e}")),
            LspEvent::Diagnostics { path, mut items } => {
                if !superseded {
                    if language == LanguageId::Morrow && convert::lacks_editor_module(&items) {
                        items.clear();
                    }
                    self.set_diagnostics(PathBuf::from(path), items);
                }
            }
            LspEvent::Hover {
                request_id,
                markdown,
            } => {
                if PendingLsp::take(&mut pending.hover, language, server_gen, request_id).is_none()
                {
                    return;
                }
                if markdown.trim().is_empty() {
                    self.ws.set_status(Severity::Info, "no hover information");
                } else {
                    self.set_overlay(OverlayState::hover(HoverCard {
                        title: name,
                        markdown,
                    }));
                }
            }
            LspEvent::Definition {
                request_id,
                locations,
            } => {
                if PendingLsp::take(&mut pending.definition, language, server_gen, request_id)
                    .is_none()
                {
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
                let Some(req) =
                    PendingLsp::take(&mut pending.completion, language, server_gen, request_id)
                else {
                    return;
                };
                if !self.at_revision(req.buffer, req.revision)
                    || self.ws.active_buffer_id() != req.buffer
                {
                    // Typed on (or moved away) since asking: the ranges no longer fit.
                    return;
                }
                if items.is_empty() {
                    self.ws.set_status(Severity::Info, "no completions");
                } else {
                    self.set_overlay(OverlayState::completion(items, req.buffer, req.revision));
                }
            }
            LspEvent::Rename {
                request_id,
                edits_by_path,
            } => {
                let Some(req) =
                    PendingLsp::take(&mut pending.rename, language, server_gen, request_id)
                else {
                    return;
                };
                if !self.at_revision(req.buffer, req.revision) {
                    self.ws
                        .set_status(Severity::Warning, "rename dropped: the buffer changed");
                    return;
                }
                let origin = self
                    .text_doc(req.buffer)
                    .and_then(TextDocument::path)
                    .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
                let mut files = 0;
                for (path, edits) in edits_by_path {
                    let path = PathBuf::from(path);
                    let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    let (id, expected) = if Some(&canon) == origin.as_ref() {
                        (Some(req.buffer), Some(req.revision))
                    } else {
                        let id = self
                            .buffer_for_path(&path)
                            .or_else(|| self.open_path(&path).ok());
                        (id, None)
                    };
                    if let Some(id) = id
                        && self.apply_lsp_edits(id, &edits, expected)
                    {
                        files += 1;
                    }
                }
                if let Some(p) = self.pane_showing(req.buffer) {
                    self.ws.focus_pane(p);
                }
                self.ws
                    .set_status(Severity::Info, format!("renamed in {files} file(s)"));
            }
            LspEvent::Formatting {
                request_id, edits, ..
            } => {
                let Some(req) =
                    PendingLsp::take(&mut pending.format, language, server_gen, request_id)
                else {
                    return;
                };
                if !self.at_revision(req.buffer, req.revision) {
                    self.ws
                        .set_status(Severity::Warning, "format dropped: the buffer changed");
                    return;
                }
                if self.apply_lsp_edits(req.buffer, &edits, Some(req.revision)) {
                    self.ws.set_status(Severity::Info, "formatted");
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
            self.merge_plugin_diagnostics(id);
        }
        if items.is_empty() {
            self.diagnostics.remove(&canon);
        } else {
            self.diagnostics.insert(canon, items);
        }
        self.part_changed(Part::Diagnostics);
        self.refresh_plugin("diagnostics");
    }

    /// Shows diagnostics the server already published for a buffer's file.
    fn apply_cached_diagnostics(&mut self, id: BufferId) {
        let Some(doc) = self.text_doc(id) else {
            return;
        };
        let Some(path) = doc.path() else {
            return;
        };
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(items) = self.diagnostics.get(&canon) {
            let by_line = convert::inline_diagnostics(items, doc.text());
            self.decorations.entry(id).or_default().diagnostics_by_line = by_line;
            self.merge_plugin_diagnostics(id);
        }
    }

    /// LSP text edits (UTF-16 positions) as byte edits of `text`, sorted.
    pub(crate) fn lsp_edits_to_bytes(text: &DocumentText, edits: &[LspTextEdit]) -> Vec<Edit> {
        let mut out: Vec<Edit> = edits.iter().map(|e| convert::lsp_edit(text, e)).collect();
        out.sort_by_key(|e| (e.start, e.end));
        out
    }

    /// Applies LSP text edits to a text buffer as one transaction (one undo step). With
    /// `expected`, the transaction is refused when the buffer moved past that revision.
    pub(crate) fn apply_lsp_edits(
        &mut self,
        buffer: BufferId,
        edits: &[LspTextEdit],
        expected: Option<Revision>,
    ) -> bool {
        let Some(text) = self.text_doc(buffer).map(|d| d.text().clone()) else {
            return false;
        };
        let changes = Self::lsp_edits_to_bytes(&text, edits);
        if changes.is_empty() {
            return false;
        }
        let Ok(set) = ChangeSet::new(changes) else {
            self.ws
                .set_status(Severity::Error, "overlapping edits from server");
            return false;
        };
        let mut tx = Transaction::new(set);
        if let Some(rev) = expected {
            tx = tx.with_expected_revision(rev);
        }
        match self.ws.apply_transaction(buffer, &tx) {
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
        if self.replace_host_command(&req.command) {
            self.bump();
            return;
        }
        match &req.command {
            CommandId::PasteAfter | CommandId::PasteBefore => {
                self.pastes += 1;
                self.paste_request = Some(PasteRequest {
                    command: req.command.clone(),
                    id: self.pastes,
                    by_others: self.others_key,
                    overtaken: false,
                });
                self.extensions.advice.forget_paste();
            }
            CommandId::Save => self.save_live_tab(req.buffer_id, false),
            CommandId::SaveAll => {
                // The files were written first, and saving the tabs has news of its own.
                let failed = self.ws.status().filter(|s| s.severity == Severity::Error);
                if let Some(why) = failed.map(|s| s.text.clone()) {
                    self.toast("error", "Some files were not saved", &why);
                }
                self.save_live_tabs();
            }
            CommandId::OpenFilePicker => self.open_file_picker(),
            CommandId::OpenGlobalSearch => self.open_global_search(),
            CommandId::OpenCommandPalette => self.open_command_palette(),
            CommandId::OpenBufferPicker => self.open_buffer_picker(),
            CommandId::PluginCommand { plugin, action } => self.run_plugin_command(plugin, action),
            CommandId::PluginMode(name) => self.toggle_plugin_mode(name),
            CommandId::InspectPlugin(name) => self.inspect_plugin_source(name, ""),
            CommandId::OpenPluginBuffer(name) => self.open_plugin_buffer(&plugin_name(name)),
            CommandId::OpenPluginPanel(name) => self.open_panel(&plugin_name(name)),
            CommandId::OpenThemePicker => self.open_theme_picker(),
            CommandId::OpenKeymapPicker => self.open_keymap_picker(),
            CommandId::OpenInspector => self.toggle_inspector(),
            CommandId::CheckPlugin => self.request_plugin_check(false),
            CommandId::TestPlugin => self.request_plugin_check(true),
            CommandId::NewPlugin => self.new_plugin_example(),
            CommandId::SetKeymapHelix
            | CommandId::SetKeymapNeovim
            | CommandId::SetKeymapEmacs
            | CommandId::SetKeymapDoom
            | CommandId::SetKeymapVsCode
            | CommandId::SetKeymapZed => {
                if let Some(preset) = req.command.keymap_preset() {
                    self.switch_keymap_command(preset);
                }
            }
            CommandId::ReloadConfig => self.reload_config(),
            CommandId::ReloadPlugins => self.reload_plugins(),
            CommandId::TriggerCompletion if self.complete_morrow_api() => {}
            CommandId::FormatBuffer if self.format_with_plugin() => {}
            CommandId::TriggerCompletion if self.complete_with_plugin() => {}
            CommandId::Hover
            | CommandId::GotoDefinition
            | CommandId::TriggerCompletion
            | CommandId::FormatBuffer => self.lsp_request(req),
            CommandId::RenameSymbol => self.open_rename_prompt(),
            CommandId::ToggleSidebar => {
                if self.sidebar.is_empty() && self.sidebar_plugin.as_deref() != Some(INSPECTOR) {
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
                    if self.takes_no_keys(&plugin) {
                        self.say_plugins_off();
                        return;
                    }
                    let line = self.cursor_line(req.buffer_id);
                    self.plugin_key(&plugin, "Enter", line);
                }
            }
            CommandId::Quit => {
                if self.unkept_code().is_empty() || !self.ws.take_back_quit() {
                    self.save_session();
                } else {
                    self.on_close_request();
                }
            }
            CommandId::ToggleZenMode => self.toggle_zen(),
            CommandId::ToggleMinimalMode => self.toggle_minimal(),
            CommandId::ToggleCompactChrome => self.toggle_compact(),
            CommandId::FollowLink => self.follow_link(),
            CommandId::ToggleFoldAtCursor => self.toggle_fold_at_cursor(),
            CommandId::CycleGlobalFolds => self.cycle_global_folds(),
            CommandId::OrgCycleTodo => self.org_edit("org:cycle_todo"),
            CommandId::OrgToggleCheckbox => self.org_edit("org:toggle_checkbox"),
            CommandId::OrgPromote => self.org_edit("org:promote"),
            CommandId::OrgDemote => self.org_edit("org:demote"),
            CommandId::OpenVaultGraph => self.toggle_vault_graph(),
            CommandId::OpenOrgAgenda => self.open_org_agenda(),
            CommandId::ToggleTerminal => self.toggle_terminal(),
            CommandId::OpenProjects => self.open_projects(),
            CommandId::ToggleAgentMode => self.toggle_agent_studio(),
            CommandId::ToggleAgentFollow => self.toggle_agent_follow(),
            CommandId::OpenWrapped | CommandId::ToggleWrappedCanvas => self.toggle_wrapped(),
            CommandId::OpenPluginManager => self.toggle_sidebar_plugin("plugin_manager"),
            CommandId::OpenStartPage => self.toggle_start_page(),
            CommandId::ChangeZeile => self.live_line("ask"),
            CommandId::ToggleFileTree => self.toggle_sidebar_plugin(FILES_PLUGIN),
            CommandId::ExportWrappedPng => self.export_wrapped_png(),
            CommandId::OpenCheatsheet => self.open_cheatsheet(),
            CommandId::OpenGitWorkbench => self.toggle_git_workbench(),
            CommandId::OpenReviews => self.toggle_reviews(),
            CommandId::OpenSettings => self.toggle_settings(),
            CommandId::EditConfigSource => self.edit_config_source(),
            CommandId::ToggleLigatures
            | CommandId::ToggleNerdFont
            | CommandId::IncreaseFontSize
            | CommandId::DecreaseFontSize
            | CommandId::ResetFontSize => self.typography_command(&req.command),
            other => {
                self.status(
                    Severity::Warning,
                    format!("{} is not available", other.name()),
                );
            }
        }
        self.bump();
    }

    /// Runs a `:` line for [`Self::app_command`].
    pub(crate) fn run_app_line(&mut self, line: &str) -> bool {
        let line = line.trim();
        let (name, arg) = line
            .split_once(' ')
            .map_or((line, ""), |(n, a)| (n, a.trim()));
        match name {
            "input-filter" => {
                self.set_input_filter(arg);
                true
            }
            "run" | "plugin-mode" | "plugin-source" | "panel" => {
                match name {
                    "run" => match arg.split_once(':') {
                        Some((plugin, action)) => self.run_plugin_command(plugin, action),
                        None => self.status(Severity::Info, "Usage: :run plugin:action"),
                    },
                    "plugin-mode" => self.toggle_plugin_mode(arg),
                    "plugin-source" => self.inspect_plugin_source(arg, ""),
                    _ => self.panel_line(arg),
                }
                true
            }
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
            "inspect" | "inspector" => {
                match InspectorTab::parse(arg) {
                    Some(tab) => self.open_inspector(Some(tab)),
                    None => self.toggle_inspector(),
                }
                true
            }
            "theme" if !arg.is_empty() => {
                if self.set_theme(arg) {
                    self.chosen_theme = Some(self.theme_id.clone());
                    let name = self.theme_name();
                    self.status(Severity::Info, format!("Theme: {name}"));
                } else {
                    self.status(Severity::Warning, format!("no theme named `{arg}`"));
                }
                true
            }
            "theme" | "themes" => {
                self.open_theme_picker();
                true
            }
            "keymap" => {
                match KeymapPreset::parse(arg) {
                    Some(p) => self.switch_keymap(p),
                    None => self.open_keymap_picker(),
                }
                true
            }
            "agent-new" => {
                self.start_studio_draft();
                true
            }
            "env" | "environments" => {
                self.open_environments();
                true
            }
            "terminal" | "term" => {
                if arg.is_empty() {
                    self.toggle_terminal();
                } else if let Err(e) = self.terminal_open("", arg) {
                    self.status(Severity::Error, format!("terminal: {e}"));
                }
                true
            }
            "projects" | "project" => {
                if arg.is_empty() {
                    self.open_projects();
                } else {
                    let path = self.resolve(arg);
                    if let Err(e) = self.switch_project(&path.display().to_string()) {
                        self.status(Severity::Error, format!("projects: {e}"));
                    }
                }
                true
            }
            "live" => {
                self.live_line(arg);
                true
            }
            "ask" => {
                self.live_line(format!("ask {arg}").trim());
                true
            }
            "agent" => {
                match arg {
                    "" => self.toggle_sidebar_plugin("agent_studio"),
                    "follow" => self.toggle_agent_follow(),
                    task => {
                        if let Err(e) = self.agent_control("new_task", "", task) {
                            self.status(Severity::Error, format!("agent: {e}"));
                        }
                    }
                }
                true
            }
            "wrapped" | "stats" => {
                self.show_sidebar("wrapped");
                if !arg.is_empty() {
                    let action = zeile_protocol::Action::new(format!("wrap:period:{arg}"));
                    self.plugin_action("wrapped", action);
                }
                true
            }
            "plugins" | "plugin" => {
                let mut parts = arg.splitn(2, ' ');
                match (parts.next().unwrap_or(""), parts.next().map(str::trim)) {
                    ("", _) => self.toggle_sidebar_plugin("plugin_manager"),
                    (action, Some(spec)) if !spec.is_empty() => {
                        match self.plugin_manage(action, spec) {
                            Ok(msg) => self.status(Severity::Info, msg),
                            Err(e) => self.status(Severity::Error, format!("plugins: {e}")),
                        }
                    }
                    _ => self.status(
                        Severity::Warning,
                        "usage: :plugins [install|update|remove|enable|disable NAME]",
                    ),
                }
                true
            }
            _ => false,
        }
    }

    /// Shows plugin `name` in the sidebar, or hides it when it is already there.
    pub(crate) fn toggle_sidebar_plugin(&mut self, name: &str) {
        if self.sidebar_plugin.as_deref() == Some(name) && !self.sidebar.is_empty() {
            self.sidebar.clear();
            self.sidebar_plugin = None;
            self.bump();
        } else {
            if name == "projects" {
                self.refresh_projects();
            }
            self.show_sidebar(name);
        }
    }

    /// Text buffers with unsaved changes.
    pub(crate) fn dirty_buffer_count(&self) -> usize {
        self.dirty_buffers()
    }

    /// Replaces the service hub with one rooted at the current [`Self::root`].
    pub(crate) fn rebuild_services(&mut self) {
        self.hub.shutdown();
        let slot = Arc::clone(&self.waker);
        let waker: zeile_services::Waker = Arc::new(move || {
            if let Some(w) = slot.lock().ok().and_then(|g| g.clone()) {
                w();
            }
        });
        self.hub = ServiceHub::new(ServiceHubConfig {
            watch: self.opts.watch && !self.offline,
            explore: self.opts.project,
            waker: Some(waker),
            ..ServiceHubConfig::new(self.root.clone())
        });
    }

    /// Forgets everything that belonged to the previous project: buffers, caches, git,
    /// diagnostics, the vault, and pending requests. The keymap and theme stay.
    pub(crate) fn reset_workspace_state(&mut self) {
        let preset = self.ws.keymap().preset();
        self.workspace_epoch += 1;
        let clipboard = self.ws.has_system_clipboard();
        self.ws = Workspace::new();
        self.ws
            .set_folders(Some(self.root.clone()), dirs::home_dir());
        if clipboard {
            self.ws.use_system_clipboard();
        }
        self.live_notes = Default::default();
        self.live.forget_tabs();
        self.extensions = Default::default();
        self.compact_chrome = false;
        self.authoring = Default::default();
        self.set_keymap_preset(preset);
        self.decorations.clear();
        self.symbols.clear();
        self.diagnostics.clear();
        self.git_status.clear();
        self.git_diffs.clear();
        self.git_diff_requests.clear();
        self.git_status_request = None;
        self.plugin_buffers.clear();
        self.synced.clear();
        self.highlighted.clear();
        self.viewports.clear();
        self.source = None;
        self.lsp_status = None;
        self.lsp_started.clear();
        self.pending_lsp = PendingLsp::default();
        self.conflict = None;
        self.outline_cursor = None;
        self.vault_disk = VaultGraph::default();
        self.agenda_disk.clear();
        self.vault_request = None;
        self.agenda_request = None;
        self.knowledge_rev = self.knowledge_rev.wrapping_add(1);
        self.knowledge_cache.replace(None);
        self.fold_cycle.clear();
        self.graph_buffer = None;
        self.graph_doc = UiDocument::default();
        self.last_session = None;
        self.studio.reset_line_counts();
        self.search_marks.borrow_mut().clear();
        self.dir_listings = DirListings::default();
        self.paths.take();
        // The workbench showed the previous repository.
        self.git = GitWorkbench::default();
        self.forge = ForgeCache::default();
        self.refresh_branch();
        self.parts_changed(&Part::ALL);
        self.bump();
    }

    /// Switches the keymap home live and says so.
    /// A `keymap_*` command (the palette, `:keymap_vscode`): switches the home, which
    /// rests in its own mode (Insert for VS Code, Zed, and Emacs), and keeps the choice in
    /// `config.mr` when there is one.
    pub(crate) fn switch_keymap_command(&mut self, preset: KeymapPreset) {
        self.switch_keymap(preset);
        if self.config.path().is_some()
            && self.config.config().keymap != preset.id()
            && self.set_setting(
                "keymap",
                &zeile_protocol::SettingValue::Str(preset.id().to_owned()),
            )
        {
            // `config.mr` now holds the choice.
            self.chosen_keymap = None;
        }
    }

    pub(crate) fn switch_keymap(&mut self, preset: KeymapPreset) {
        self.set_keymap_preset(preset);
        self.chosen_keymap = Some(preset);
        self.status(
            Severity::Info,
            format!("Keymap: {} ({})", preset.label(), preset.badge()),
        );
    }

    /// Opens a generated 100,000-line Rust buffer.
    pub fn open_stress_buffer(&mut self) {
        let text = crate::scenes::stress_text(100_000);
        self.open_scratch("stress.rs", &text, LanguageId::Rust);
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
        let language = self.text_doc(buffer).map(TextDocument::language);
        if projection == ProjectionKind::MarkdownRich && language != Some(LanguageId::Markdown) {
            self.status(Severity::Warning, "rich Markdown needs a Markdown buffer");
            return;
        }
        if projection == ProjectionKind::OrgRich && language != Some(LanguageId::Org) {
            self.status(Severity::Warning, "rich Org needs an Org buffer");
            return;
        }
        if let Some(p) = self.ws.pane_mut(pane) {
            p.projection = projection;
        }
        self.bump();
    }

    fn toggle_projection(&mut self) {
        let pane = self.ws.active_pane_id();
        let id = self.ws.active_buffer_id();
        if self.rich_projection(id) == ProjectionKind::Code
            && (self.ws.active_pane().projection == ProjectionKind::RawSource
                || self
                    .decorations
                    .get(&id)
                    .is_some_and(|d| d.plugin.is_some()))
        {
            let raw = self.ws.active_pane().projection == ProjectionKind::RawSource;
            self.set_projection(
                pane,
                if raw {
                    ProjectionKind::Code
                } else {
                    ProjectionKind::RawSource
                },
            );
            return;
        }
        let rich = match self.rich_projection(self.ws.active_buffer_id()) {
            ProjectionKind::Code => ProjectionKind::MarkdownRich,
            rich => rich,
        };
        let next = if self.ws.active_pane().projection.is_rich() {
            ProjectionKind::RawSource
        } else {
            rich
        };
        self.set_projection(pane, next);
    }

    /// Focuses `pane` because someone pointed at it. A selection in the pane they leave ends,
    /// or the next key would act on whatever is under the cursor in the new one.
    pub(crate) fn focus_pane_by_hand(&mut self, pane: PaneId) -> bool {
        if pane != self.ws.active_pane_id() && self.ws.pane(pane).is_some() {
            self.ws.end_select();
        }
        self.ws.focus_pane(pane)
    }

    fn click(&mut self, pane: PaneId, offset: ByteOffset) {
        self.focus_pane_by_hand(pane);
        if self.ws.active_text().is_none() {
            return;
        }
        self.ws.place_cursor(offset);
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

    /// Applies only the saved theme and keymap home (used when files are named on the
    /// command line, so the session's files are not reopened).
    pub fn restore_preferences(&mut self) {
        let Some(path) = self.opts.session_path.clone() else {
            return;
        };
        if let Some(session) = Session::load(&path)
            && session.root == self.root
        {
            self.apply_session_preferences(&session);
        }
    }

    /// Re-applies the theme and keymap home picked in an earlier run, when they still exist.
    fn apply_session_preferences(&mut self, session: &Session) {
        self.compact_chrome = session.compact_chrome;
        if let Some(theme) = &session.theme
            && self.set_theme(theme)
        {
            self.chosen_theme = Some(self.theme_id.clone());
        }
        if let Some(preset) = session.keymap.as_deref().and_then(KeymapPreset::parse) {
            if self.ws.keymap().preset() != preset {
                self.set_keymap_preset(preset);
            }
            self.chosen_keymap = Some(preset);
        }
    }

    /// Reopens the files of `session` with their views, its split layout and focused pane
    /// (or, for sessions without a layout, its active file), and its picked theme and
    /// keymap. Files that moved or no longer exist are skipped and their panes dropped.
    pub fn restore(&mut self, session: &Session) -> usize {
        self.workspace_epoch += 1;
        self.apply_session_preferences(session);
        let files: Vec<_> = session.existing_files().into_iter().cloned().collect();
        let mut opened: Vec<(PathBuf, BufferId)> = Vec::new();
        for f in &files {
            if let Ok(id) = self.open_path(&f.path) {
                session::restore_file_view(&mut self.ws, f);
                opened.push((f.path.clone(), id));
            }
        }
        let focus = session.layout.as_ref().and_then(|layout| {
            session::restore_layout(&mut self.ws, layout, session.active.as_deref(), |p| {
                opened
                    .iter()
                    .find(|(q, _)| session::same_file(q, p))
                    .map(|(_, id)| *id)
            })
        });
        if let Some(pane) = focus {
            if let Some(buffer) = self.ws.pane(pane).map(|p| p.buffer_id) {
                self.source = Some(buffer);
            }
            self.sync();
            self.refresh_open_plugins();
            self.bump();
        } else if let Some(active) = &session.active
            && let Some(f) = files.iter().find(|f| session::same_file(&f.path, active))
            && self.open_path(&f.path).is_ok()
        {
            session::restore_file_view(&mut self.ws, f);
        }
        let opened = opened.len();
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
        let mut session = Session::capture(&self.ws, &self.root, active);
        self.preserve_tour_session(&mut session);
        session.compact_chrome = self.compact_chrome;
        session.theme.clone_from(&self.chosen_theme);
        session.keymap = self.chosen_keymap.map(|p| p.id().to_owned());
        session
    }

    /// Saves the session when persistence is on and it changed.
    pub fn save_session(&mut self) {
        let Some(path) = self.opts.session_path.clone() else {
            return;
        };
        let session = self.capture_session();
        let has_preferences = session.theme.is_some()
            || session.keymap.is_some()
            || session.compact_chrome
            || self.last_session.as_ref().is_some_and(|s| s.compact_chrome);
        if (session.files.is_empty() && !has_preferences)
            || self.last_session.as_ref() == Some(&session)
        {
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
        if banner.live.is_some() {
            self.decide_live_conflict(id, reload);
        } else if reload {
            self.reload_buffer(id);
        } else {
            self.status(
                Severity::Info,
                format!("kept your version of {}", banner.path),
            );
        }
    }

    // ----- keys ----------------------------------------------------------------------

    /// Keys while a capability prompt is up. For a plugin the person installed only an
    /// explicit `a` approves; Enter and Esc deny (keeping any approved version). Every key
    /// is swallowed, and none answers within [`PROMPT_GUARD`] of the prompt appearing or of
    /// a key that was no answer: whoever is typing must stop first.
    fn prompt_key(&mut self, key: KeyInput) -> bool {
        let Some(state) = self.prompt.as_mut() else {
            return false;
        };
        let plugin = state.ui.plugin.clone();
        let plain = !key.ctrl && !key.alt && !key.super_key;
        let armed = state.armed();
        let answer = if let Some(ask) = &mut state.ui.ask {
            // No letter answers this one, and none runs as a command behind it.
            match (key.key, key.printable_char()) {
                (
                    LogicalKey::Tab
                    | LogicalKey::Left
                    | LogicalKey::Right
                    | LogicalKey::Up
                    | LogicalKey::Down,
                    _,
                ) if plain => {
                    ask.on_yes = !ask.on_yes;
                    state.moved_at = Some(Instant::now());
                    self.bump();
                    return true;
                }
                // Too early it is no answer, but it is no typing either: the choice stays.
                (LogicalKey::Enter, _) if plain => {
                    let rested = state.moved_at.is_none_or(|at| at.elapsed() >= CHOICE_REST);
                    (armed && rested).then_some(ask.on_yes)
                }
                (LogicalKey::Escape, _) if ask.can_wait => {
                    self.put_prompt_aside();
                    return true;
                }
                (LogicalKey::Escape, _) => Some(false),
                _ => {
                    ask.on_yes = false;
                    None
                }
            }
        } else {
            match (key.key, key.printable_char()) {
                (_, Some('a')) => Some(true),
                (LogicalKey::Enter | LogicalKey::Escape, _) | (_, Some('n')) => Some(false),
                _ => None,
            }
        };
        match answer {
            Some(approve) if plain && armed => self.decide_capabilities(&plugin, approve),
            _ => {
                state.opened_at = Instant::now();
                self.settle_prompt();
            }
        }
        true
    }

    /// Text that is no answer: whoever writes it must stop first.
    fn typed_into_prompt(&mut self) {
        let Some(state) = &mut self.prompt else {
            return;
        };
        state.opened_at = Instant::now();
        if let Some(ask) = &mut state.ui.ask {
            ask.on_yes = false;
        }
        self.settle_prompt();
    }

    /// A question that opened on its own makes way for whoever goes on with their work.
    fn dismiss_uninvited(&mut self) {
        if self.prompt.as_ref().is_some_and(PromptState::is_uninvited) {
            self.put_prompt_aside();
        }
    }

    /// Text buffers with unsaved changes.
    fn dirty_buffers(&self) -> usize {
        self.ws
            .buffers()
            .filter(|(id, _)| self.ws.is_buffer_modified(*id))
            .count()
    }

    /// Keys while the unsaved-changes confirmation is up: `q` discards and quits, Esc
    /// cancels, and `:` opens the command line for `:w`, whatever it is bound to. A chord with
    /// Ctrl, Alt or Super dismisses it and reaches the editor. Every other key does nothing, as
    /// nobody sees what it would do behind the question.
    fn quit_confirm_key(&mut self, key: KeyInput) -> Option<bool> {
        self.quit_confirm.as_ref()?;
        let plain = !key.ctrl && !key.alt && !key.super_key;
        match (key.key, key.printable_char()) {
            (_, Some('q')) if plain => {
                self.decide_quit(true);
                Some(true)
            }
            (LogicalKey::Escape, _) => {
                self.decide_quit(false);
                Some(true)
            }
            (_, Some(':')) if plain => {
                self.quit_confirm = None;
                self.studio.drawer.focused = false;
                let out = self.ws.execute_command(CommandId::CommandMode);
                self.handle_outcome(out);
                self.bump();
                Some(true)
            }
            _ if plain => Some(true),
            _ => {
                self.quit_confirm = None;
                self.bump();
                None
            }
        }
    }

    fn decide_quit(&mut self, discard: bool) {
        self.quit_confirm = None;
        if discard {
            self.force_quit = true;
            self.wants_quit = true;
        }
        self.bump();
    }

    /// Flushes the session and stops services (language servers get `shutdown`/`exit`).
    /// Idempotent; also runs on drop.
    pub(crate) fn shutdown_now(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        self.stop_live();
        self.extensions.compute = None;
        self.extensions.data = None;
        self.authoring = Default::default();
        self.save_session();
        self.agents.flush();
        self.hub.shutdown();
    }

    /// Keys bound by a focused plugin buffer (`s` stage, `d` diff, ...) go to the plugin.
    ///
    /// They work in Normal mode and in the home's resting mode (Insert for Emacs), so a
    /// read-only plugin buffer never swallows `s` as typed text. A pending chord (`C-x`,
    /// `space`) and any Ctrl/Alt chord still go through the keymap first.
    fn generated_key(&mut self, key: KeyInput) -> bool {
        let mode = self.ws.mode();
        if (mode != Mode::Normal && mode != self.ws.resting_mode())
            || self.ws.keymap().is_pending()
            || key.ctrl
            || key.alt
            || key.super_key
        {
            return false;
        }
        let Some(BufferKind::Generated(g)) = self.ws.active_buffer() else {
            return false;
        };
        let plugin = g.plugin_id().to_owned();
        if self.takes_no_keys(&plugin) {
            return false;
        }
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
        if self.live_tab_line(&input) {
            return true;
        }
        let name = input.trim().split(' ').next().unwrap_or_default();
        if !matches!(
            name,
            "stress"
                | "run"
                | "input-filter"
                | "plugin-mode"
                | "plugin-source"
                | "panel"
                | "replay"
                | "rename"
                | "reload-config"
                | "config-reload"
                | "reload-plugins"
                | "plugins-reload"
                | "inspect"
                | "inspector"
                | "theme"
                | "themes"
                | "keymap"
                | "env"
                | "environments"
                | "terminal"
                | "term"
                | "projects"
                | "project"
                | "agent"
                | "live"
                | "ask"
                | "wrapped"
                | "stats"
                | "plugins"
                | "plugin"
        ) {
            return false;
        }
        self.ws.handle_key(KeyInput::new(LogicalKey::Escape));
        self.app_command(&input)
    }

    /// Does what a control of the window asks for, see [`Self::perform_ui`].
    pub(crate) fn ui_command(&mut self, command: UiCommand) {
        match command {
            UiCommand::FocusPane(p) => {
                self.focus_pane_by_hand(p);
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
            UiCommand::ClosePanel(name) => self.close_panel(&name),
            UiCommand::OpenPanel(name) => self.open_panel(&name),
            UiCommand::OpenPluginBuffer(name) => self.toggle_plugin_buffer(&plugin_name(&name)),
            UiCommand::OpenFilePicker => self.open_file_picker(),
            UiCommand::OpenFolder => self.open_dialog = Some(OpenDialog::Folder),
            UiCommand::OpenGlobalSearch => self.open_global_search(),
            UiCommand::OpenCommandPalette => self.open_command_palette(),
            UiCommand::OpenBufferPicker => self.open_buffer_picker(),
            UiCommand::OpenThemePicker => self.open_theme_picker(),
            UiCommand::OpenKeymapPicker => self.open_keymap_picker(),
            UiCommand::BrowseEnvironments => self.browse_gallery(),
            UiCommand::OpenEnvironments => self.open_environments(),
            UiCommand::EnvironmentSelect(i) => self.select_environment(i),
            UiCommand::EnvironmentLaunch(i) => self.choose_environment_button(Some(i), None),
            UiCommand::InstallGalleryProfile(name) => {
                self.choose_environment_button(None, Some(&name))
            }
            UiCommand::EnvironmentImportLaunch => self.environment_import_confirm(true),
            UiCommand::EnvironmentImportSave => self.environment_import_confirm(false),
            UiCommand::EnvironmentImportOpenRaw => self.environment_import_open_raw(),
            UiCommand::OpenInspector => self.toggle_inspector(),
            UiCommand::OpenVaultGraph => self.toggle_vault_graph(),
            UiCommand::OpenOrgAgenda => self.open_org_agenda(),
            UiCommand::ToggleZen => self.toggle_zen(),
            UiCommand::ToggleMinimal => self.toggle_minimal(),
            UiCommand::ToggleCompactChrome => self.toggle_compact(),
            UiCommand::ReloadPlugins => self.reload_plugins(),
            UiCommand::ReloadConfig => self.reload_config(),
            UiCommand::InspectPlugin { plugin, node } => {
                self.inspect_element(&format!("plugin:{plugin}"), &node)
            }
            UiCommand::PluginAction { plugin, action } => self.plugin_action(&plugin, action),
            UiCommand::OverlayPick(i) => self.overlay_pick(i),
            UiCommand::OverlaySelect(i) => self.overlay_select(i),
            UiCommand::FilterThemes(f) => self.filter_themes(f),
            UiCommand::OverlayClose => self.close_overlay(),
            UiCommand::CapabilityDecision { plugin, approve } => {
                self.decide_capabilities(&plugin, approve);
            }
            UiCommand::ConflictDecision { reload_from_disk } => {
                self.decide_conflict(reload_from_disk);
            }
            UiCommand::QuitDecision { discard } => self.decide_quit(discard),
            cmd @ (UiCommand::ToggleTerminal
            | UiCommand::FocusTerminal
            | UiCommand::BlurTerminal
            | UiCommand::TerminalEdit(_)
            | UiCommand::TerminalInput(_)
            | UiCommand::TerminalInterrupt
            | UiCommand::TerminalClear
            | UiCommand::TerminalKill
            | UiCommand::OpenTerminalError { .. }) => self.terminal_command(cmd),
            UiCommand::ToggleAgentFollow => self.toggle_agent_follow(),
            UiCommand::ToggleAgentMode => self.toggle_agent_studio(),
            UiCommand::OpenProjects => self.toggle_sidebar_plugin("projects"),
            UiCommand::OpenWrapped => self.toggle_wrapped(),
            UiCommand::OpenPluginManager => self.toggle_sidebar_plugin("plugin_manager"),
            #[cfg(target_os = "macos")]
            UiCommand::CheckUpdates => {
                if self.opts.system {
                    zeile_app::check_mac_updates();
                }
            }
            UiCommand::RunCommand(cmd) => self.run_command(cmd),
            UiCommand::DoubleClickCell { pane, offset } => {
                self.pointer_select(pane, offset, PointerSelect::Word);
            }
            UiCommand::TripleClickLine { pane, offset } => {
                self.pointer_select(pane, offset, PointerSelect::Line);
            }
            UiCommand::SelectRange { pane, range } if range.is_empty() => {
                self.click(pane, range.head);
            }
            UiCommand::SelectRange { pane, range } => {
                self.ws.focus_pane(pane);
                self.ws.select_range(range);
                self.note_focus();
            }
            UiCommand::ReplaceRange { pane, range, text } => {
                self.ws.focus_pane(pane);
                let out = self.ws.replace_range(range, &text);
                self.handle_outcome(out);
                self.note_focus();
            }
            UiCommand::DragSelectCell { pane, offset } => {
                self.pointer_select(pane, offset, PointerSelect::Extend);
            }
            UiCommand::ResizeSplit { pane, axis, delta } => {
                if delta.is_finite() {
                    self.ws.layout_mut().resize(pane, axis, delta);
                }
            }
            UiCommand::SwitchBuffer { pane, buffer } => self.switch_buffer(pane, buffer),
            UiCommand::CloseBuffer(buffer) => self.close_buffer(buffer),
            UiCommand::DropFiles(paths) => self.drop_files(&paths),
            UiCommand::RulerJump { pane, line } => {
                self.ws.focus_pane(pane);
                self.goto(line, 0);
            }
            UiCommand::DismissToast(index) => self.dismiss_toast(index),
            UiCommand::ToastAction(id) => self.toast_action(id),
            UiCommand::SelectKeymap(name) => self.select_keymap(&name),
            UiCommand::SelectTheme(name) => self.select_theme(&name),
            UiCommand::OpenRecentProject(path) => self.open_recent_project(&path),
            UiCommand::NewNote => self.new_note(),
            UiCommand::OpenCodeEmbed { pane, line } => self.open_embed(pane, line),
            UiCommand::StartTour => self.start_tour(),
            UiCommand::MakeZeileYours => self.start_workshop(),
            UiCommand::InspectElement { target, node } => self.inspect_element(&target, &node),
            UiCommand::CloseStartPage => self.close_start_page(),
            UiCommand::PreviewStartAction(name) => {
                self.status(Severity::Info, format!("Sandbox · {name} would open here"));
            }
            UiCommand::Git(cmd) => self.git_command(cmd),
            UiCommand::Settings(cmd) => self.settings_command(cmd),
            UiCommand::Agent(cmd) => self.agent_command(cmd),
            UiCommand::Live(cmd) => self.live_command(cmd),
            UiCommand::PauseOverrides => self.toggle_suspension(),
        }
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
        self.shutdown_now();
    }
}

impl EditorHost for Controller {
    fn style(&self) -> zeile_ui_rune::StyleStack<'_> {
        self.styles.stack()
    }

    fn draws_popup(&self, surface: &str) -> bool {
        self.popup_is_drawn(surface)
    }

    fn draw_popup(&self, data: &zeile_protocol::PopupData) -> Option<Rc<UiDocument>> {
        self.popup_document(data)
    }

    fn workspace_epoch(&self) -> u64 {
        self.workspace_epoch
    }

    fn take_shortcuts_request(&mut self) -> bool {
        std::mem::take(&mut self.shortcuts_requested)
    }

    fn workspace(&self) -> &Workspace {
        &self.ws
    }

    fn source_panel(
        &self,
        buffer: BufferId,
        plugin: &str,
        id: &str,
    ) -> Option<&zeile_protocol::UiDocument> {
        self.block_panel(buffer, plugin, id)
    }

    fn language_name(&self, buffer: BufferId) -> Option<&str> {
        self.language_provider(buffer)
            .map(|(_, lang)| lang.name.as_str())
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
                // The rail's Files button lights up for the `files` plugin.
                .chain(
                    (self.sidebar_plugin.as_deref() == Some(FILES_PLUGIN))
                        .then(|| "file_tree".to_owned()),
                )
                .collect(),
            theme_name: self.theme_name(),
            zen_mode: self.zen_mode,
            minimal_mode: self.shown_minimal() && !self.zen_mode,
            compact_chrome: self.compact_chrome,
            zen_width: self.shown_zen_width() as f32,
            zen_hint: self.zen_hint(),
            terminal_visible: self.studio.drawer.visible,
            agent_following: self.studio.agent.follow_enabled,
            branch: self.branch.clone(),
            agent_running: self.agent_running(),
            active_symbol: self.active_symbol(),
            layout: self.shown_layout(),
            status_replacement: self.chrome_replacement(crate::replacements::Surface::StatusLine),
            toolbar_replacement: self.chrome_replacement(crate::replacements::Surface::Toolbar),
            tabs_replacement: self.chrome_replacement(crate::replacements::Surface::Tabs),
            breadcrumb_replacement: self
                .chrome_replacement(crate::replacements::Surface::Breadcrumb),
        }
    }

    fn tabs(&self, pane: PaneId) -> Vec<BufferTab> {
        self.pane_tabs(pane)
    }

    fn ruler_marks(&self, pane: PaneId, buckets: usize) -> Vec<RulerMark> {
        self.pane_ruler_marks(pane, buckets)
    }

    fn toasts(&self) -> &[UiToast] {
        self.toasts.items()
    }

    fn toast_button(&self, index: usize) -> zeile_ui_rune::ToastButton {
        self.button_of_toast(index)
    }

    fn code_embed(&self, pane: PaneId, line: usize) -> Option<&zeile_ui_rune::CodeEmbedPreview> {
        self.embed_preview(pane, line)
    }

    fn start_page(&self) -> Option<&StartPage> {
        self.start.as_ref()
    }

    fn view_prefs(&self) -> ViewPrefs {
        self.resolved_view_prefs()
    }

    fn agent_studio(&self) -> Option<&zeile_ui_rune::AgentStudioView> {
        self.agents.view.as_ref().filter(|_| self.agents.open)
    }

    fn git_workbench(&self) -> Option<&zeile_ui_rune::GitWorkbenchView> {
        self.git.view.as_ref()
    }

    fn settings_view(&self) -> Option<&zeile_ui_rune::SettingsView> {
        self.config_studio.view.as_ref()
    }

    fn today(&self) -> zeile_display::CalendarDate {
        crate::studio::local_today()
    }

    fn terminal_drawer(&self) -> Option<&zeile_ui_rune::TerminalDrawer> {
        (self.studio.drawer.visible && !self.zen_mode).then_some(&self.studio.drawer)
    }

    fn agent_follow(&self) -> Option<&zeile_ui_rune::AgentFollowBanner> {
        self.studio.banner.active.then_some(&self.studio.banner)
    }

    fn overlay(&self) -> Option<&UiOverlay> {
        self.overlay_ui()
    }

    fn row_action(&self, index: usize) -> String {
        self.overlay_row_action(index)
    }

    fn preview_chips(&self, slot: &str) -> Vec<zeile_ui_rune::SurfaceItem> {
        Controller::preview_chips(self, slot)
    }
    fn surface_items(&self) -> &[zeile_ui_rune::SurfaceItem] {
        &self.extensions.items
    }

    fn canvas_export(&self, plugin: &str) -> Option<UiCommand> {
        (plugin == crate::shell::WRAPPED_PLUGIN)
            .then_some(UiCommand::RunCommand(CommandId::ExportWrappedPng))
    }

    fn panel_closed(&self, name: &str) -> bool {
        self.is_closed(name)
    }

    fn take_panel_request(&mut self) -> Option<String> {
        self.panel_request.take()
    }

    fn dock_title(&self, name: &str) -> Option<String> {
        self.docked_view(name).map(|(_, title)| title.to_owned())
    }

    fn stands_in_for(&self, live: &str) -> Option<&str> {
        let kept =
            zeile_protocol::live::is_live_plugin(live).then(|| self.plugins.kept_behind(live));
        kept.flatten().map(|kept| kept.name.as_str())
    }

    fn dock_panel(&self, name: &str) -> Option<SidebarPanel> {
        let (view, title) = self.docked_view(name)?;
        Some(SidebarPanel {
            plugin: name.into(),
            title: title.to_owned(),
            document: crate::plugins::sidebar_document(name, view, view.panel.nodes.is_empty()),
        })
    }

    fn sidebar(&self) -> &[SidebarPanel] {
        &self.sidebar
    }

    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument> {
        (self.graph_buffer == Some(buffer)).then_some(&self.graph_doc)
    }

    fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
        self.prompt.as_ref().map(|p| &p.ui)
    }

    fn quit_confirm(&self) -> Option<&QuitConfirm> {
        self.quit_confirm.as_ref()
    }

    fn quit_requested(&self) -> bool {
        self.wants_quit || self.ws.quit_requested()
    }

    fn on_close_request(&mut self) -> bool {
        if self.force_quit {
            return true;
        }
        let (dirty, live) = (self.dirty_buffers(), self.unkept_code());
        if dirty == 0 && live.is_empty() {
            return true;
        }
        self.close_overlay();
        self.ws.keymap_mut().reset_pending();
        self.quit_confirm = Some(QuitConfirm { dirty, live });
        self.bump();
        false
    }

    fn shutdown(&mut self) {
        self.shutdown_now();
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

    fn live(&self) -> Option<&LiveUi> {
        self.live_ui()
    }

    fn typed(&mut self) {
        self.studio.last_input = Some(Instant::now());
    }

    fn hold_questions(&mut self, hold: bool) {
        self.hold_live_questions(hold);
    }

    fn take_live_ask_request(&mut self) -> bool {
        std::mem::take(&mut self.live.ask_requested)
    }

    fn live_layout(&mut self, id: u64, layout: Vec<LiveModuleLayout>) {
        self.take_live_layout(id, &layout);
    }

    fn next_plugin_tick(&self) -> Option<std::time::Instant> {
        // A window at rest is polled only at these times. The files are checked then too, so
        // that what another program changes shows without a key press.
        let files = self.last_reload_check + HOT_RELOAD_INTERVAL;
        self.next_timer_deadline()
            .into_iter()
            .chain(self.next_live_tick())
            .chain(self.next_git_refresh())
            .chain(
                (!self.offline)
                    .then(|| self.toasts.next_deadline())
                    .flatten(),
            )
            .chain((!self.offline && self.opts.watch).then_some(files))
            .min()
    }

    fn poll(&mut self, now_secs: f64) -> bool {
        let before = self.version;
        #[cfg(target_os = "macos")]
        if self.opts.system {
            let item = zeile_app::poll_mac_menu(self.dirty_buffers() != 0);
            if self.prompt.is_none() && self.quit_confirm.is_none() {
                match item {
                    1 => {
                        let open = Original::Menu(|c| c.open_settings(None));
                        self.perform(&CommandId::OpenSettings, open);
                    }
                    2 => self.shortcuts_requested = true,
                    3 => self.open_command_palette(),
                    4 => {
                        let open = Original::Menu(Self::open_agent_studio);
                        self.perform(&CommandId::ToggleAgentMode, open);
                    }
                    _ => {}
                }
            }
        }
        self.process_replies();
        self.poll_gallery();
        self.poll_agent_models();
        self.poll_access();
        self.poll_file_preview();
        self.poll_git_workbench();
        self.poll_forge();
        self.poll_fonts();
        self.poll_authoring();
        self.poll_compute();
        self.poll_data();
        self.sync();
        self.poll_studio(now_secs);
        self.poll_live();
        self.settle_layers();
        self.refresh_styles();
        self.poll_extensions();
        self.poll_popups();
        self.poll_wrapped_export();
        self.expire_toasts();
        if (now_secs - self.last_branch_check).abs() >= BRANCH_INTERVAL {
            self.last_branch_check = now_secs;
            self.refresh_branch();
        }
        if self.last_reload_check.elapsed() >= HOT_RELOAD_INTERVAL {
            self.last_reload_check = Instant::now();
            self.check_hot_reload();
        }
        if now_secs - self.last_session_save >= SESSION_INTERVAL {
            self.last_session_save = now_secs;
            self.save_session();
        }
        self.poll_inspector(now_secs);
        self.refresh_agent_clock(now_secs);
        self.version != before
    }

    fn visible_lines(&mut self, pane: PaneId, lines: Range<usize>) {
        if let Some(buffer) = self.ws.pane(pane).map(|p| p.buffer_id) {
            self.viewports.insert(buffer, lines);
        }
    }

    fn pane_scrolled(&mut self, pane: PaneId, top_line: usize) {
        // Only the saved scroll changes; nothing on screen depends on it, so no repaint.
        if let Some(p) = self.ws.pane_mut(pane) {
            p.scroll_top_line = top_line;
        }
    }

    fn binds_key(&self, key: KeyInput) -> bool {
        if self.overlay_takes_text() || self.ws.keymap().is_pending() {
            return false;
        }
        self.ws
            .keymap()
            .lookup(self.ws.mode(), &[key.normalized()])
            .is_some()
            || (self.canvas_owner().is_none()
                && (self.inspector_shortcut(key) || self.plugin_mode_binds(key)))
    }

    fn handle_key(&mut self, key: KeyInput) -> bool {
        self.note_input();
        self.dismiss_uninvited();
        self.settle_layers();
        // Whatever Escape is bound to, it is a way out and nobody steps in.
        let escape = key.key == LogicalKey::Escape;
        let quiet = escape && self.extensions.advice.quiet(true);
        let used = if self.prompt.is_some() {
            self.prompt_key(key)
        } else if let Some(used) = self.quit_confirm_key(key) {
            used
        } else if let Some(used) = self.overlay_key(key) {
            used
        } else if self.agents.open {
            // Only global chords get here while the Agent Studio is open; nothing edits
            // the buffer hidden underneath.
            self.global_studio_key(key)
        } else if self.start_page_key(key)
            || self.canvas_key(key)
            || self.inspector_key(key)
            || self.command_line_enter(key)
            || self.generated_key(key)
            || self.plugin_mode_key(key)
        {
            true
        } else {
            match self.filtered_key(key) {
                KeyStep::Run(run) => {
                    let command = run.command().clone();
                    self.others_key = run.by_others();
                    self.perform(&command, Original::Key(run))
                }
                KeyStep::Done(out) => self.handle_outcome(out),
            }
        };
        self.others_key = false;
        if escape {
            self.extensions.advice.quiet(quiet);
        }
        // A composition belongs to Insert mode in the buffer; leaving it (or opening an
        // overlay) drops whatever the input method still showed.
        if self.ws.ime_preedit().is_some()
            && (self.ws.mode() != Mode::Insert || self.overlay.is_some())
        {
            self.ws.set_ime_preedit(None);
        }
        self.note_focus();
        self.sync();
        self.quit_hook();
        self.refresh_inspector();
        self.refresh_agent_view();
        self.sync_start_page();
        self.bump();
        used
    }

    fn use_system_clipboard(&mut self) {
        self.ws.use_system_clipboard();
    }

    fn take_clipboard_copy(&mut self) -> Option<String> {
        self.ws.take_clipboard_copy()
    }

    fn take_paste_request(&mut self) -> Option<PasteRequest> {
        self.paste_request.take()
    }

    fn paste(&mut self, request: Option<PasteRequest>, text: Option<&str>) {
        self.note_input();
        let stopped = |r: &PasteRequest| r.by_others && r.id <= self.stopped_pastes;
        if request.as_ref().is_some_and(stopped) {
            return;
        }
        let latest = request.as_ref().filter(|r| !r.overtaken).map(|r| r.id);
        let rest = latest.and_then(|id| self.resume_advised(id));
        let out = match request {
            Some(request) => self.ws.paste_clipboard(request.command, text),
            None => self.ws.paste_clipboard_at_caret(text),
        };
        self.handle_outcome(out);
        if let Some(rest) = rest {
            self.finish_advised(rest);
        }
        self.note_focus();
        self.sync();
        self.refresh_inspector();
        self.sync_start_page();
        self.bump();
    }

    fn take_open_dialog(&mut self) -> Option<(OpenDialog, PathBuf)> {
        self.open_dialog.take().map(|d| (d, self.root.clone()))
    }

    fn open_files(&mut self, paths: &[PathBuf]) {
        self.open_from_system(paths);
        self.note_focus();
        self.sync();
        self.refresh_inspector();
        self.refresh_agent_view();
        self.sync_start_page();
        self.bump();
    }

    fn open_dialog_failed(&mut self, why: &str) {
        let hint = format!("{why}. In a terminal, `zeile PATH` opens a file or folder.");
        self.toast("error", "Could not show the file dialog", &hint);
        self.bump();
    }

    fn field_takes_text(&self) -> bool {
        self.overlay_takes_text()
            || (self.overlay.is_none()
                && ((self.studio.drawer.visible && self.studio.drawer.focused)
                    || self.ws.mode() == Mode::CommandLine))
    }

    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        if !text.is_empty() {
            self.dismiss_uninvited();
        }
        let in_buffer = self.ws.mode() == Mode::Insert
            && !self.overlay_takes_text()
            && self.prompt.is_none()
            && self.canvas_owner().is_none();
        self.ws
            .set_ime_preedit((in_buffer && !text.is_empty()).then(|| ImePreedit {
                text: text.to_owned(),
                cursor,
            }));
        self.bump();
    }

    /// Composed text goes where typing goes: an open input overlay (picker, search, prompt),
    /// the `:` line, or the buffer in Insert mode.
    fn ime_commit(&mut self, text: &str) {
        self.ws.set_ime_preedit(None);
        if !text.is_empty() {
            self.dismiss_uninvited();
            self.typed_into_prompt();
        }
        if text.is_empty()
            || self.prompt.is_some()
            || self.quit_confirm.is_some()
            || (self.canvas_owner().is_some() && !self.overlay_takes_text())
        {
            self.bump();
            return;
        }
        if self.studio.drawer.visible && self.studio.drawer.focused {
            self.studio.drawer.input.push_str(text);
            self.bump();
            return;
        }
        if self.overlay_takes_text() {
            self.overlay_insert_text(text);
        } else if self.ws.mode() == Mode::CommandLine {
            for c in text.chars() {
                self.ws.handle_key(KeyInput::char(c));
            }
        } else if self.ws.mode() == Mode::Insert {
            let text = self.filtered_commit(text);
            let out = self.ws.execute_command(CommandId::InsertText(text));
            self.handle_outcome(out);
            self.sync();
        }
        self.sync_start_page();
        self.bump();
    }

    fn command(&mut self, command: UiCommand) {
        self.note_input();
        if let UiCommand::Agent(cmd @ zeile_ui_rune::AgentStudioCmd::ComposerEdit(_)) = command {
            self.agent_command(cmd);
            return;
        }
        self.settle_layers();
        self.perform_ui(command);
        self.note_focus();
        self.sync();
        self.refresh_inspector();
        self.refresh_agent_view();
        self.sync_start_page();
        self.bump();
    }

    fn apply_scene(&mut self, name: &str) {
        crate::scenes::apply(self, name);
        // `--theme NAME` repaints whichever scene was asked for.
        if let Some(theme) = self.scene_theme.clone()
            && !self.set_theme(&theme)
        {
            self.status(Severity::Warning, format!("no theme named `{theme}`"));
        }
        self.sync_start_page();
        self.bump();
    }
}

#[cfg(test)]
mod shared_module_tests {
    use super::*;
    use crate::test_dir;

    #[test]
    fn config_draft_and_approved_plugin_follow_shared_helpers() {
        let dir = test_dir("shared-config");
        let modules = dir.join("modules");
        std::fs::create_dir(&modules).unwrap();
        let palette = modules.join("palette.mr");
        let config_path = dir.join("config.mr");
        let plugin = dir.join("weekly.mr");
        let helper =
            |size| format!("import editor\npub pure fn size() -> editor.FontSize {{ {size} }}\n");
        std::fs::write(&palette, helper(15)).unwrap();
        std::fs::write(&config_path, "import editor\nimport shared.palette as pal\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig(font_size: pal.size()) }").unwrap();
        let draft = r#"import editor
import shared.palette as pal
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(s: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { s }
pub pure fn view(s: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: pal.size().to_string())
}"#;
        std::fs::write(&plugin, draft).unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config_path),
            ..ControllerOptions::isolated(&dir)
        });
        c.offline = true;
        assert_eq!(
            c.config.config().font_size,
            15,
            "{:?}",
            c.config.last_error()
        );
        c.plugins.load_from_file("weekly", &plugin).unwrap();
        c.next_prompt();
        assert!(
            c.prompt
                .as_ref()
                .unwrap()
                .ui
                .lines
                .iter()
                .any(|l| l.contains("shared.palette"))
        );
        c.plugins.approve_plugin("weekly").unwrap();
        c.prompt = None;
        c.open_scratch("draft.mr", draft, LanguageId::Morrow);
        c.request_plugin_check(false);
        let key = c.plugin_draft().unwrap();
        assert!(c.authoring.report(key).unwrap().ok);
        assert_eq!(
            c.authoring
                .preview(key)
                .unwrap()
                .session
                .view()
                .unwrap()
                .title,
            "15"
        );
        assert_eq!(c.render_view("weekly").unwrap().title, "15");
        std::fs::write(&palette, helper(18)).unwrap();
        c.mtimes.insert(palette.clone(), None);
        c.check_hot_reload();
        c.poll_authoring();
        assert_eq!(c.config.config().font_size, 18);
        assert_eq!(c.render_view("weekly").unwrap().title, "18");
        assert_eq!(
            c.authoring
                .preview(key)
                .unwrap()
                .session
                .view()
                .unwrap()
                .title,
            "18"
        );
        std::fs::write(&palette, "invalid source").unwrap();
        c.mtimes.insert(palette, None);
        c.check_hot_reload();
        assert_eq!(c.config.config().font_size, 18);
        assert_eq!(c.render_view("weekly").unwrap().title, "18");
    }
}

/// A plugin re-renders only when something it reads changed, so a change nobody announces
/// would leave it showing old state. These tests change every part of the editor the way
/// the editor does and compare each plugin with what it would show if it ran now.
#[cfg(test)]
mod plugin_refresh_tests {
    use super::*;
    use crate::plugins::Reads;
    use crate::test_dir;
    use zeile_protocol::EDITOR_EXTERNS;
    use zeile_services::{ExtractedSymbol, GitDiffOutput, GitStatusItem, VaultNode};

    /// Every extern that reads, and a Morrow expression that shows what it answers.
    const PROBES: &[(&str, &str)] = &[
        ("buffer_id", "editor.buffer_id().to_string()"),
        ("buffer_kind", "editor.buffer_kind()"),
        ("buffer_path", "editor.buffer_path()"),
        ("buffer_revision", "editor.buffer_revision().to_string()"),
        ("line_count", "editor.line_count().to_string()"),
        (
            "line_text",
            "match editor.line_text(0) { Some(t) => t, None => \"\" }",
        ),
        ("line_ending", "editor.line_ending(0)"),
        ("line_start_byte", "editor.line_start_byte(1).to_string()"),
        ("cursor_line", "editor.cursor_line().to_string()"),
        ("cursor_byte", "editor.cursor_byte().to_string()"),
        ("selections_json", "editor.selections_json()"),
        ("workspace_json", "editor.workspace_json()"),
        (
            "syntax_query",
            "editor.syntax_query(\"{\\\"op\\\":\\\"node\\\",\\\"start_byte\\\":0}\")",
        ),
        ("symbols_json", "editor.symbols_json()"),
        ("diagnostics_json", "editor.diagnostics_json()"),
        ("git_status_json", "editor.git_status_json()"),
        ("git_diff_json", "editor.git_diff_json(\"notes.txt\")"),
        ("vault_graph_json", "editor.vault_graph_json()"),
        ("org_agenda_json", "editor.org_agenda_json()"),
        ("terminal_snapshot_json", "editor.terminal_snapshot_json()"),
        ("projects_json", "editor.projects_json()"),
        ("agent_activity_json", "editor.agent_activity_json()"),
        ("agent_providers_json", "editor.agent_providers_json()"),
        ("agent_threads_json", "editor.agent_threads_json()"),
        ("stats_json", "editor.stats_json(\"year\")"),
        ("plugins_registry_json", "editor.plugins_registry_json()"),
        ("list_dir", "editor.list_dir(\"\")"),
        ("forge_list_json", "editor.forge_list_json()"),
        ("forge_detail_json", "editor.forge_detail_json(42)"),
        (
            "storage_get",
            "match editor.storage_get(\"count\") { Some(v) => v, None => \"\" }",
        ),
        ("appearance", "active_theme()"),
    ];

    /// A reply id no request of the test controller reaches.
    const REPLY: RequestId = RequestId(1_000_000);

    fn probe_source(extern_name: &str, shows: &str) -> String {
        let extra = match extern_name {
            "appearance" => {
                "fn active_theme() -> String {\n    let mut out = \"\"\n    for t in editor.appearance(\"theme\") { if t.active { out = t.id } }\n    out\n}\n"
            }
            _ => "",
        };
        let (commands, action) = match extern_name {
            "storage_get" => (
                "commands: [\"poke\": \"Poke storage\"], ",
                "    match ev {\n        editor.Event::Action(a) => { let _ = editor.storage_set(\"count\", a.name) },\n        _ => {},\n    }\n",
            ),
            _ => ("", ""),
        };
        format!(
            "import editor\n{extra}\
             pub pure fn extensions() -> editor.Extensions {{ editor.Extensions({commands}live: true) }}\n\
             pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}\n\
             pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{\n{action}    state\n}}\n\
             pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{\n    \
             editor.PluginView(title: {shows})\n}}\n"
        )
    }

    struct Bench {
        c: Controller,
        root: PathBuf,
        rust: BufferId,
    }

    impl Bench {
        /// An editor with one plugin per entry of [`PROBES`], all settled.
        fn new(name: &str) -> Self {
            let dir = std::fs::canonicalize(test_dir(name)).unwrap();
            let root = dir.join("work");
            let plugins = dir.join("probes");
            for d in [&root, &plugins] {
                std::fs::create_dir(d).unwrap();
            }
            std::fs::write(root.join("notes.txt"), "one\n").unwrap();
            let mut c = Controller::new(ControllerOptions {
                session_path: Some(dir.join("state").join("session.json")),
                ..ControllerOptions::isolated(&root)
            });
            // Folders and stored values are read again once a second. A start in the future
            // keeps that clock at zero, so a slow machine cannot add those runs.
            c.started = Instant::now() + Duration::from_secs(3600);
            let rust = c.open_text(
                &root.join("main.rs"),
                "fn main() {}\nfn other() {}\n",
                LanguageId::Rust,
            );
            for (name, shows) in PROBES {
                let path = plugins.join(format!("{name}.mr"));
                std::fs::write(&path, probe_source(name, shows)).unwrap();
                c.plugins.load_from_file(name, &path).unwrap();
                c.plugins.approve_plugin(name).unwrap();
            }
            c.prompt = None;
            let mut bench = Self { c, root, rust };
            bench.parsed();
            bench.c.poll_extensions();
            bench
        }

        /// Waits for the syntax tree of the open file, which arrives on its own.
        fn parsed(&mut self) {
            let (id, revision) = self.c.source_revision().unwrap();
            self.c.sync();
            let start = Instant::now();
            while self
                .c
                .hub
                .syntax_trees()
                .get(id)
                .is_none_or(|t| t.revision() != revision)
            {
                assert!(start.elapsed() < Duration::from_secs(20), "no syntax tree");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn shown(&self, name: &str) -> String {
            self.c.plugins.view(name).unwrap().title.clone()
        }

        fn runs(&self, name: &str) -> u64 {
            self.c.plugins.plugin(name).unwrap().run_count
        }

        fn keys(&mut self, text: &str) {
            for ch in text.chars() {
                self.c.handle_key(match ch {
                    '\u{1b}' => KeyInput::new(LogicalKey::Escape),
                    '\n' => KeyInput::new(LogicalKey::Enter),
                    ch => KeyInput::char(ch),
                });
            }
        }

        /// Makes one change, lets the editor refresh, and checks that every plugin shows
        /// what it reads now and that the change reached `changed`.
        fn change(
            &mut self,
            what: &str,
            changed: &[&'static str],
            seen: &mut BTreeSet<&'static str>,
            change: impl FnOnce(&mut Self),
        ) {
            let before: Vec<String> = PROBES.iter().map(|(n, _)| self.shown(n)).collect();
            change(self);
            self.c.poll_extensions();
            for ((name, _), before) in PROBES.iter().zip(before) {
                let shown = self.shown(name);
                let now = self.c.plugin_snapshot(name);
                let truth = self
                    .c
                    .plugins
                    .refresh_view(name, &now)
                    .unwrap()
                    .title
                    .clone();
                assert_eq!(shown, truth, "{what}: `{name}` was not refreshed");
                if changed.contains(name) {
                    assert_ne!(shown, before, "{what}: `{name}` should have changed");
                }
            }
            seen.extend(changed);
        }
    }

    #[test]
    fn every_reading_extern_has_a_probe() {
        for ext in EDITOR_EXTERNS {
            let name = ext.name.strip_prefix("editor.").unwrap();
            let reads = Reads::of_extern(ext.name);
            assert_ne!(
                reads,
                Reads::ALL,
                "`{name}` is unknown to Reads::of_extern: every change re-renders its plugins"
            );
            assert_eq!(
                reads != Reads::NONE,
                PROBES.iter().any(|(probe, _)| *probe == name),
                "`{name}` needs a probe here if and only if it reads editor state"
            );
        }
        for declared in ["keys:insert:C-j", "advice:instead:move_down", "popup:hover"] {
            assert_eq!(Reads::of_extern(declared), Reads::NONE, "{declared}");
        }
    }

    #[test]
    fn plugins_show_every_change_to_what_they_read() {
        let mut b = Bench::new("plugin-refresh");
        let mut seen = BTreeSet::new();
        let s = &mut seen;

        b.change(
            "moving the caret",
            &["cursor_line", "cursor_byte", "selections_json"],
            s,
            |b| {
                b.c.goto(1, 3);
            },
        );
        b.change(
            "typing",
            &[
                "line_text",
                "line_count",
                "line_start_byte",
                "buffer_revision",
                "cursor_byte",
                "workspace_json",
            ],
            s,
            |b| {
                b.c.goto(0, 0);
                b.keys("i// top\n\u{1b}");
                b.parsed();
            },
        );
        b.change("a syntax tree that goes away", &["syntax_query"], s, |b| {
            b.c.hub.syntax_trees().remove(b.rust);
        });
        b.change(
            "a syntax tree that arrives late",
            &["syntax_query"],
            s,
            |b| {
                let doc = b.c.text_doc(b.rust).unwrap();
                let mut engine = SyntaxEngine::new();
                engine.parse(b.rust, LanguageId::Rust, doc.revision(), doc.text());
                let tree = engine.tree_snapshot(b.rust, doc.text()).unwrap();
                b.c.hub.syntax_trees().publish(tree);
            },
        );
        b.change("symbols", &["symbols_json"], s, |b| {
            let revision = b.c.text_doc(b.rust).unwrap().revision();
            b.c.apply_replies(vec![ServiceReply::Symbols {
                buffer_id: b.rust,
                revision,
                symbols: vec![ExtractedSymbol {
                    name: "main".into(),
                    kind: "function".into(),
                    line: 1,
                    depth: 0,
                }],
            }]);
        });
        let diagnostic = |root: &Path, message: &str| LspDiagnosticItem {
            path: root.join("main.rs").display().to_string(),
            line: 0,
            col: 5,
            end_line: 0,
            end_col: 6,
            severity: "error".into(),
            message: message.into(),
            source: "test".into(),
        };
        b.change("diagnostics", &["diagnostics_json"], s, |b| {
            let item = diagnostic(&b.root, "first");
            b.c.set_diagnostics(b.root.join("main.rs"), vec![item]);
        });
        b.change(
            "text before a diagnostic",
            &["diagnostics_json", "line_text"],
            s,
            |b| {
                b.c.goto(0, 0);
                b.keys("ié\u{1b}");
                b.parsed();
            },
        );
        b.change("diagnostics that are gone", &["diagnostics_json"], s, |b| {
            b.c.set_diagnostics(b.root.join("main.rs"), Vec::new());
        });
        b.change("Git status", &["git_status_json", "list_dir"], s, |b| {
            b.c.apply_replies(vec![ServiceReply::GitStatus {
                request_id: REPLY,
                result: Ok(vec![GitStatusItem {
                    path: "notes.txt".into(),
                    staged: false,
                    unstaged: true,
                    status: "modified".into(),
                }]),
            }]);
        });
        b.change("a Git diff", &["git_diff_json"], s, |b| {
            b.c.git_diff_requests
                .insert(REPLY, ("notes.txt".into(), false));
            b.c.apply_replies(vec![ServiceReply::GitDiff {
                request_id: REPLY,
                result: Ok(GitDiffOutput {
                    path: "notes.txt".into(),
                    staged: false,
                    lines: vec!["-one".into(), "+two".into()],
                }),
            }]);
        });
        b.change("a file that appears", &["list_dir"], s, |b| {
            std::fs::write(b.root.join("new.txt"), "new\n").unwrap();
            b.c.files_changed();
        });
        b.change("a scan of the notes", &["vault_graph_json"], s, |b| {
            b.c.apply_replies(vec![ServiceReply::VaultGraph {
                request_id: REPLY,
                graph: VaultGraph {
                    nodes: vec![VaultNode {
                        id: "notes/a.md".into(),
                        rel_path: "notes/a.md".into(),
                        title: "A".into(),
                        kind: "markdown".into(),
                        ..VaultNode::default()
                    }],
                    edges: Vec::new(),
                },
            }]);
        });
        b.change("a scan of the agenda", &["org_agenda_json"], s, |b| {
            b.c.apply_replies(vec![ServiceReply::OrgAgenda {
                request_id: REPLY,
                items: vec![OrgAgendaItem {
                    path: "notes/plan.org".into(),
                    state: "TODO".into(),
                    title: "Plan".into(),
                    level: 1,
                    line: 0,
                    priority: None,
                    tags: Vec::new(),
                    scheduled: None,
                    deadline: None,
                }],
            }]);
        });
        b.change("terminal output", &["terminal_snapshot_json"], s, |b| {
            b.c.studio.terminal_mock = Some(zeile_services::TerminalSnapshot {
                cwd: "/tmp".into(),
                lines: vec![zeile_services::TerminalLine {
                    text: "$ ls".into(),
                    spans: Vec::new(),
                }],
                ..Default::default()
            });
            b.c.poll_studio(100.0);
        });
        b.change("a closed terminal", &["terminal_snapshot_json"], s, |b| {
            b.c.close_terminal_session();
        });
        b.change("a project scan", &["projects_json"], s, |b| {
            b.c.refresh_projects();
        });
        b.change("following agents", &["agent_activity_json"], s, |b| {
            b.c.agent_control("follow", "", "on").unwrap();
            b.c.agent_control("follow", "", "off").unwrap();
            b.c.agent_control("follow", "", "on").unwrap();
        });
        b.change(
            "agent providers",
            &["agent_providers_json", "agent_threads_json"],
            s,
            |b| {
                b.c.agents.set_providers(crate::scenes::demo_providers());
                b.c.agents.insert(zeile_services::AgentThread {
                    id: "one".into(),
                    project_path: b.root.clone(),
                    provider_id: "claude".into(),
                    status: zeile_services::ThreadStatus::Working,
                    ..Default::default()
                });
                b.c.agents_changed();
            },
        );
        b.change("a streamed agent reply", &["agent_threads_json"], s, |b| {
            b.c.apply_replies(vec![ServiceReply::AgentStream {
                thread_id: "one".into(),
                event: zeile_services::AgentStreamEvent::Delta("Hello".into()),
            }]);
        });
        b.change(
            "a plugin that is switched off",
            &["plugins_registry_json"],
            s,
            |b| {
                b.c.plugin_manage("disable", "outline").unwrap();
            },
        );
        b.change("a forge list", &["forge_list_json"], s, |b| {
            let review = zeile_services::ReviewSummary {
                number: 42,
                title: "Refresh".into(),
                state: "open".into(),
                ..Default::default()
            };
            b.c.on_forge_reply(zeile_services::ForgeReply::List {
                request_id: REPLY,
                result: Ok((Default::default(), vec![review])),
            });
        });
        b.change("a forge detail", &["forge_detail_json"], s, |b| {
            b.c.on_forge_reply(zeile_services::ForgeReply::Detail {
                request_id: REPLY,
                number: 42,
                result: Ok(Box::default()),
            });
        });
        b.change("a saved value", &["storage_get"], s, |b| {
            let (_, poke) = b.c.palette_rows("Poke storage").remove(0);
            b.c.run_command(poke);
        });
        b.change("a theme", &["appearance"], s, |b| {
            assert!(b.c.set_theme("tokyo-night"));
        });
        b.change("usage statistics", &["stats_json"], s, |b| {
            let now = i64::try_from(crate::studio::now_ms()).unwrap();
            crate::scenes::seed_stats(b.c.studio.stats.as_ref().unwrap(), now);
            b.c.studio.invalidate_stats();
            // Some time of use, and nothing else.
            b.c.studio.last_input = Some(Instant::now());
            b.c.poll_studio(1000.0);
        });
        b.change("a split", &["workspace_json"], s, |b| {
            b.c.run_command(CommandId::SplitVertical);
        });
        b.change(
            "another file",
            &[
                "buffer_id",
                "buffer_path",
                "buffer_kind",
                "line_text",
                "workspace_json",
                "vault_graph_json",
                "line_ending",
            ],
            s,
            |b| {
                b.c.open_text(
                    &b.root.join("today.md"),
                    "# Today\r\n[[main]]\r\n",
                    LanguageId::Markdown,
                );
            },
        );
        b.change("an open note", &["vault_graph_json"], s, |b| {
            b.keys("O[[other]]\u{1b}");
        });
        b.change(
            "a file saved in the background",
            &["workspace_json", "list_dir"],
            s,
            |b| {
                b.keys(":w\n");
                // The save made a new file, and the watcher says so.
                b.c.files_changed();
            },
        );

        let all: BTreeSet<_> = PROBES.iter().map(|(n, _)| *n).collect();
        assert_eq!(seen, all, "every extern needs a change that reaches it");
    }

    #[test]
    fn plugins_do_not_run_for_changes_they_cannot_read() {
        let mut b = Bench::new("plugin-quiet");
        let runs = |b: &Bench| -> BTreeMap<&'static str, u64> {
            PROBES.iter().map(|(n, _)| (*n, b.runs(n))).collect()
        };
        let ran = |before: &BTreeMap<&'static str, u64>, b: &Bench| -> Vec<&'static str> {
            before
                .iter()
                .filter(|(n, runs)| b.runs(n) != **runs)
                .map(|(n, _)| *n)
                .collect()
        };
        let publish = |b: &mut Bench, message: &str| {
            let path = b.root.join("main.rs");
            let item = LspDiagnosticItem {
                path: path.display().to_string(),
                line: 0,
                col: 0,
                end_line: 0,
                end_col: 2,
                severity: "error".into(),
                message: message.into(),
                source: "test".into(),
            };
            b.c.set_diagnostics(path, vec![item]);
            b.c.poll_extensions();
        };

        let before = runs(&b);
        publish(&mut b, "first");
        assert_eq!(ran(&before, &b), ["diagnostics_json"]);
        // A server that repeats itself runs nobody.
        let before = runs(&b);
        publish(&mut b, "first");
        assert_eq!(ran(&before, &b), [""; 0]);

        let before = runs(&b);
        b.c.goto(1, 0);
        b.c.poll_extensions();
        assert_eq!(
            ran(&before, &b),
            ["cursor_byte", "cursor_line", "selections_json"]
        );

        let before = runs(&b);
        b.c.studio_changed();
        for _ in 0..3 {
            b.c.poll_extensions();
        }
        assert_eq!(ran(&before, &b), [""; 0], "nothing in the studio changed");
    }

    #[test]
    fn a_batch_of_replies_refreshes_its_plugins_once() {
        let dir = std::fs::canonicalize(test_dir("plugin-batch")).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&dir));
        let id = c.open_text(&dir.join("main.rs"), "fn main() {}\n", LanguageId::Rust);
        c.show_sidebar("outline");
        let runs = c.plugins.plugin("outline").unwrap().run_count;
        let revision = c.text_doc(id).unwrap().revision();
        let symbols = |name: &str| ServiceReply::Symbols {
            buffer_id: id,
            revision,
            symbols: vec![ExtractedSymbol {
                name: name.into(),
                kind: "function".into(),
                line: 0,
                depth: 0,
            }],
        };
        c.apply_replies(vec![symbols("a"), symbols("b"), symbols("newest")]);
        assert_eq!(c.plugins.plugin("outline").unwrap().run_count, runs + 1);
        let shown = format!("{:?}", c.plugins.view("outline").unwrap());
        assert!(shown.contains("newest"), "{shown}");
        assert!(c.deferred_refresh.is_none());
        // Outside a batch a refresh runs at once.
        c.handle_reply(symbols("later"));
        assert_eq!(c.plugins.plugin("outline").unwrap().run_count, runs + 2);
    }

    #[test]
    fn saving_a_plugin_reloads_that_plugin_only() {
        let dir = std::fs::canonicalize(test_dir("plugin-reload")).unwrap();
        let modules = dir.join("modules");
        std::fs::create_dir(&modules).unwrap();
        std::fs::write(
            dir.join("config.mr"),
            "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig() }\n",
        )
        .unwrap();
        let source = |title: &str| {
            format!(
                "import editor\n\
                 pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}\n\
                 pub pure fn update(s: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ s }}\n\
                 pub pure fn view(s: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView(title: {title}) }}\n"
            )
        };
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(dir.join("config.mr")),
            ..ControllerOptions::isolated(&dir)
        });
        for name in ["one", "two"] {
            let path = dir.join(format!("{name}.mr"));
            std::fs::write(&path, source("\"old\"")).unwrap();
            c.plugins.load_from_file(name, &path).unwrap();
            c.plugins.approve_plugin(name).unwrap();
        }
        c.check_hot_reload();
        // Whole seconds apart, whatever the file system's clock can tell apart.
        let mut stamp = SystemTime::now();
        let mut save = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            stamp += Duration::from_secs(2);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        };
        let title = |c: &mut Controller, name: &str| c.render_view(name).unwrap().title;

        save(&dir.join("one.mr"), &source("\"new\""));
        c.check_hot_reload();
        assert_eq!(title(&mut c, "one"), "new");
        assert_eq!(c.plugins.plugin("two").unwrap().reload_count, 0);

        // A reload that fails for want of a module works once the module is there.
        let user = source("words.title()").replace(
            "import editor\n",
            "import editor\nimport shared.words as words\n",
        );
        save(&dir.join("two.mr"), &user);
        c.check_hot_reload();
        assert_eq!(title(&mut c, "two"), "old");
        save(
            &modules.join("words.mr"),
            "import editor\npub pure fn title() -> String { \"shared\" }\n",
        );
        c.check_hot_reload();
        assert_eq!(title(&mut c, "two"), "shared");
    }
    #[test]
    fn a_plugin_starts_once_its_file_is_there_and_works() {
        let dir = std::fs::canonicalize(test_dir("plugin-first-load")).unwrap();
        let plugins = dir.join("plugins");
        std::fs::create_dir(&plugins).unwrap();
        std::fs::write(
            dir.join("config.mr"),
            "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig(plugins: [\"one\", \"two\"]) }\n",
        )
        .unwrap();
        let good = "import editor\n\
             pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }\n\
             pub pure fn update(s: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { s }\n\
             pub pure fn view(s: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: \"x\") }\n";
        std::fs::write(plugins.join("one.mr"), "broken").unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(dir.join("config.mr")),
            plugin_dir: Some(plugins.clone()),
            ..ControllerOptions::isolated(&dir)
        });
        assert!(c.plugins.plugin("two").is_none());
        c.ws.set_status(Severity::Info, "quiet");
        c.check_hot_reload();
        assert_eq!(c.ws.status().unwrap().text, "quiet", "nothing changed");

        std::fs::write(plugins.join("one.mr"), good).unwrap();
        std::fs::File::options()
            .write(true)
            .open(plugins.join("one.mr"))
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        c.check_hot_reload();
        assert_eq!(c.prompt.as_ref().unwrap().request.name, "one");
        // One that `config.mr` names before it is installed.
        std::fs::write(plugins.join("two.mr"), good).unwrap();
        c.check_hot_reload();
        assert!(c.plugins.plugin("two").is_some());
    }
}
