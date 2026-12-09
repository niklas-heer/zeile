//! The UI-agnostic contract between the Rune adapter and the editor controller.
//!
//! Nothing in this module mentions `rune`: the controller in `zeile-app` implements
//! [`EditorHost`] over plain data from `zeile-core`, `zeile-display`, and `zeile-protocol`,
//! and the adapter turns that data into Rune elements.

use std::path::PathBuf;
use std::sync::Arc;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, KeyInput, PaneId, ProjectionKind, SplitAxis,
    Workspace,
};
use zeile_display::{BufferDecorations, RulerMark, RulerSources, StyledRun, collect_ruler_marks};
use zeile_protocol::{Action, EditorConfig, UiDocument, UiToast};

use crate::terminal::{AgentFollowBanner, TerminalDrawer};
use crate::theme::ThemePalette;

/// A callback other threads run when new data is ready, waking the UI loop.
pub type UiWaker = Arc<dyn Fn() + Send + Sync>;

/// The editor behind the UI. The adapter reads state through `&self` while it builds a
/// frame and routes input through `&mut self`.
pub trait EditorHost: std::any::Any {
    /// The workspace: buffers, panes, split layout, modal state.
    fn workspace(&self) -> &Workspace;

    /// Syntax, git gutter, and diagnostic decorations of a buffer, when known.
    fn decorations(&self, buffer: BufferId) -> Option<&BufferDecorations>;

    /// A counter that changes whenever anything the UI shows changed. Row caches are keyed
    /// on it, so bump it after every handled input and every applied background reply.
    fn version(&self) -> u64;

    /// Top and bottom bar information.
    fn chrome(&self) -> ChromeInfo;

    /// The open overlay (picker, search, hover, completion), if any.
    fn overlay(&self) -> Option<&UiOverlay>;

    /// Plugin panels shown in the right-hand sidebar.
    fn sidebar(&self) -> &[SidebarPanel];

    /// The structured view of a [`zeile_core::BufferKind::Panel`] buffer.
    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument>;

    /// A plugin waiting for the user to approve its capabilities.
    fn capability_prompt(&self) -> Option<&CapabilityPrompt>;

    /// A file changed on disk while its buffer had unsaved edits.
    fn conflict(&self) -> Option<&ConflictBanner>;

    /// The unsaved-changes confirmation shown after a vetoed window close, if any.
    fn quit_confirm(&self) -> Option<&QuitConfirm> {
        None
    }

    /// The bottom terminal drawer, when the host has one.
    fn terminal_drawer(&self) -> Option<&TerminalDrawer> {
        None
    }

    /// The live agent-follow HUD and the lines it highlights, when following.
    fn agent_follow(&self) -> Option<&AgentFollowBanner> {
        None
    }

    /// The buffers shown as tabs above `pane`, in tab order. The default lists every text
    /// buffer in id order with the pane's own buffer active.
    fn tabs(&self, pane: PaneId) -> Vec<BufferTab> {
        let ws = self.workspace();
        let shown = ws.pane(pane).map(|p| p.buffer_id);
        let mut tabs: Vec<BufferTab> = ws
            .buffers()
            .filter(|(id, b)| matches!(b, BufferKind::Text(_)) || Some(*id) == shown)
            .map(|(id, b)| BufferTab {
                buffer: id,
                title: b.title(),
                path: b
                    .as_text_document()
                    .and_then(|d| d.path())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                dirty: b.as_text_document().is_some_and(|d| d.is_modified()),
                active: Some(id) == shown,
            })
            .collect();
        tabs.sort_by_key(|t| t.buffer.0);
        tabs
    }

    /// Marks for the overview ruler beside `pane`, bucketed to `buckets` rows. The default
    /// collects diagnostics, git changes, the caret, and lines the followed agent edited.
    fn ruler_marks(&self, pane: PaneId, buckets: usize) -> Vec<RulerMark> {
        let ws = self.workspace();
        let Some(p) = ws.pane(pane) else {
            return Vec::new();
        };
        let Some(text) = ws.buffer(p.buffer_id).and_then(BufferKind::text) else {
            return Vec::new();
        };
        let caret = text.line_col_bytes(p.selections.primary().cursor(text)).0.0;
        let agent: &[usize] = self
            .agent_follow()
            .filter(|b| b.active && b.buffer.is_none_or(|id| id == p.buffer_id))
            .map_or(&[], |b| b.highlighted_lines.as_slice());
        collect_ruler_marks(
            &RulerSources {
                decorations: self.decorations(p.buffer_id),
                search_lines: &[],
                agent_edit_lines: agent,
                caret_lines: &[caret],
            },
            text.line_count(),
            buckets,
        )
    }

    /// Frosted notifications for the bottom-right corner, oldest first.
    fn toasts(&self) -> &[UiToast] {
        &[]
    }

    /// The start page, shown in place of the panes while it is open.
    fn start_page(&self) -> Option<&StartPage> {
        None
    }

    /// Editor preferences the canvas reads (line numbers, guides, caret glide, which-key).
    fn view_prefs(&self) -> ViewPrefs {
        ViewPrefs::default()
    }

    /// Local calendar date used for Org relative date badges (`Today`, `in 9 days`).
    fn today(&self) -> zeile_display::CalendarDate {
        zeile_display::CalendarDate::today_utc()
    }

    /// Colors for the current theme.
    fn theme(&self) -> ThemePalette {
        ThemePalette::dark()
    }

    /// Called once at startup with a waker background threads use to wake the UI.
    fn setup(&mut self, waker: UiWaker);

    /// Called at the start of every frame. Returns true when visible state changed.
    fn poll(&mut self, now_secs: f64) -> bool;

    /// A key press. Returns true when the editor consumed it.
    fn handle_key(&mut self, key: KeyInput) -> bool;

    /// The input method's current composition (empty `text` ends it).
    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>);

    /// Text the input method composed, to insert at the carets.
    fn ime_commit(&mut self, text: &str);

    /// The input method turned off: drop any composition still shown.
    fn on_ime_cancel(&mut self) {
        self.ime_preedit("", None);
    }

    /// A button, row, or overlay item the user activated with the pointer.
    fn command(&mut self, command: UiCommand);

    /// Source lines of `pane` the UI just built rows for, so the host can fetch syntax
    /// highlights for what is on screen.
    fn visible_lines(&mut self, pane: PaneId, lines: std::ops::Range<usize>) {
        let _ = (pane, lines);
    }

    /// Applies a named headless scene (`--scene NAME`).
    fn apply_scene(&mut self, name: &str);

    /// True once the editor wants the window closed.
    fn quit_requested(&self) -> bool {
        self.workspace().quit_requested()
    }

    /// The user asked to close the window (close button, Cmd-Q, logout). Returns true to let
    /// the window close, false to keep it open (for example to confirm unsaved changes first).
    fn on_close_request(&mut self) -> bool {
        true
    }

    /// The app is about to exit: flush state and stop background work. Rune may end the
    /// process without running destructors, so this is the last reliable hook. Must be
    /// idempotent.
    fn shutdown(&mut self) {}
}

/// Pointer-driven actions the UI reports to the host.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    /// Focus a pane without moving its caret.
    FocusPane(PaneId),
    /// Focus `pane` and put its caret at `offset` (absolute buffer bytes).
    Click {
        pane: PaneId,
        offset: ByteOffset,
    },
    /// Activate the action of a generated line (double click).
    ActivateLine {
        pane: PaneId,
        line: usize,
    },
    /// Pick a projection for a pane.
    SetProjection {
        pane: PaneId,
        projection: ProjectionKind,
    },
    /// Toggle the active pane between Code / rich Markdown / raw.
    ToggleProjection,
    /// Unfold the fold starting at `start_line`.
    ToggleFold {
        pane: PaneId,
        start_line: usize,
    },
    /// Open or focus a plugin's generated buffer (`outline`, `diagnostics`, `git_status`).
    OpenPluginBuffer(String),
    OpenFilePicker,
    OpenGlobalSearch,
    OpenCommandPalette,
    OpenBufferPicker,
    /// The live theme picker.
    OpenThemePicker,
    /// The keymap home picker (Helix, Neovim, Emacs, Doom).
    OpenKeymapPicker,
    /// Toggle the plugin, extension, and config inspector in the sidebar.
    OpenInspector,
    /// Toggle the Knowledge Graph pane (and the vault backlinks sidebar).
    OpenVaultGraph,
    /// Open the Org agenda buffer and its sidebar.
    OpenOrgAgenda,
    /// Toggle distraction-free zen mode.
    ToggleZen,
    /// Toggle minimal chrome (no top toolbar).
    ToggleMinimal,
    ReloadPlugins,
    ReloadConfig,
    /// A plugin panel button or item.
    PluginAction {
        plugin: String,
        action: Action,
    },
    /// Choose the overlay row at `index`.
    OverlayPick(usize),
    OverlayClose,
    /// Approve or deny a pending plugin.
    CapabilityDecision {
        plugin: String,
        approve: bool,
    },
    /// Resolve the disk conflict banner.
    ConflictDecision {
        reload_from_disk: bool,
    },
    /// Answer the unsaved-changes confirmation: discard and quit, or keep editing.
    QuitDecision {
        discard: bool,
    },
    /// Show or hide the bottom terminal drawer.
    ToggleTerminal,
    /// Give the terminal prompt keyboard focus.
    FocusTerminal,
    /// Return keyboard focus from the terminal to the editor.
    BlurTerminal,
    /// Replace the line typed at the terminal prompt.
    TerminalEdit(String),
    /// Run a line in the terminal (Enter at the prompt).
    TerminalInput(String),
    /// Send `C-c` to the terminal.
    TerminalInterrupt,
    /// Clear the terminal scrollback.
    TerminalClear,
    /// Stop the terminal's process.
    TerminalKill,
    /// Open a `path:line[:col]` location printed in the terminal (`line` one-based).
    OpenTerminalError {
        path: String,
        line: usize,
        col: usize,
    },
    /// Toggle live follow of the active agent's edits.
    ToggleAgentFollow,
    /// Show or hide the Agent Studio panel.
    ToggleAgentMode,
    /// Open the project switcher.
    OpenProjects,
    /// Open Zeile Wrapped.
    OpenWrapped,
    /// Open the plugin manager.
    OpenPluginManager,
    /// Run any editor command, exactly as its key binding would (split, equalize, export
    /// Wrapped, the cheatsheet, ...).
    RunCommand(CommandId),
    /// Select the word at `offset` (double click).
    DoubleClickCell {
        pane: PaneId,
        offset: ByteOffset,
    },
    /// Select the whole line at `offset` (triple click).
    TripleClickLine {
        pane: PaneId,
        offset: ByteOffset,
    },
    /// Extend the primary selection to `offset` while the pointer drags.
    DragSelectCell {
        pane: PaneId,
        offset: ByteOffset,
    },
    /// A split divider dragged: grow `pane` by `delta` (a share of the split, negative
    /// shrinks) along `axis`, as `Workspace::layout_mut().resize(pane, axis, delta)` does.
    /// A double-clicked divider sends `RunCommand(CommandId::EqualizeSplits)`.
    ResizeSplit {
        pane: PaneId,
        axis: SplitAxis,
        delta: f32,
    },
    /// Show `buffer` in `pane` (a tab click).
    SwitchBuffer {
        pane: PaneId,
        buffer: BufferId,
    },
    /// Close `buffer` (a tab's ×, or a middle click on the tab).
    CloseBuffer(BufferId),
    /// Files dropped onto the window, to open.
    DropFiles(Vec<PathBuf>),
    /// Scroll `pane` so zero-based `line` is in view (an overview ruler click or drag).
    RulerJump {
        pane: PaneId,
        line: usize,
    },
    /// Close the toast at `index` of [`EditorHost::toasts`].
    DismissToast(usize),
    /// Run a toast's action command (its `action_cmd`).
    ToastAction(String),
    /// Choose a keymap home by preset id (`helix`, `neovim`, `emacs`, `doom`).
    SelectKeymap(String),
    /// Apply a theme by id.
    SelectTheme(String),
    /// Open a recent project from the start page by its path.
    OpenRecentProject(String),
    /// Start-page quick actions.
    NewNote,
    StartTour,
    CloseStartPage,
}

/// Information for the top and bottom bars.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChromeInfo {
    /// Project or workspace name shown next to the app title.
    pub project: String,
    /// The most recent Morrow VM run, e.g. `outline 182µs · 41k fuel`.
    pub telemetry: Option<VmTelemetry>,
    /// Language server state, e.g. `rust-analyzer ready`.
    pub lsp_status: Option<String>,
    /// Plugins whose generated buffers are open (highlights their toggle buttons). The
    /// inspector counts as `inspector` while it is in the sidebar.
    pub open_plugins: Vec<String>,
    /// Display name of the active theme, e.g. `Catppuccin Mocha`.
    pub theme_name: String,
    /// Distraction-free mode: no toolbar, sidebar, pane headers, gutters, or status bar;
    /// the active pane is centered at [`Self::zen_width`].
    pub zen_mode: bool,
    /// Minimal chrome: no top toolbar, panes and the status bar stay.
    pub minimal_mode: bool,
    /// Width of the centered zen text column in points (clamped to 560..=1100 when drawn).
    pub zen_width: f32,
    /// The key sequence that toggles zen mode in the active keymap, e.g. `space z` or
    /// `C-c z`; empty when it has none.
    pub zen_hint: String,
    /// The bottom terminal drawer is open.
    pub terminal_visible: bool,
    /// The editor follows the active agent's edits.
    pub agent_following: bool,
    /// The current git branch, e.g. `main`; empty outside a repository.
    pub branch: String,
    /// An agent is working right now (the violet live dot on the Agent button).
    pub agent_running: bool,
    /// The symbol around the caret for the breadcrumb, e.g. `impl Editor › fn save`.
    pub active_symbol: String,
}

/// One buffer in a pane's tab strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferTab {
    pub buffer: BufferId,
    /// The tab label, usually the file name.
    pub title: String,
    /// The file path, or empty for scratch and generated buffers. Picks the file icon.
    pub path: String,
    /// Unsaved changes.
    pub dirty: bool,
    /// Shown in the pane.
    pub active: bool,
}

/// Editor preferences the canvas reads every frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewPrefs {
    /// Line numbers count from the caret line.
    pub relative_numbers: bool,
    /// Draw indent guides.
    pub indent_guides: bool,
    /// The caret glides between cells instead of jumping.
    pub caret_glide: bool,
    /// Milliseconds a chord waits before the which-key sheet appears.
    pub whichkey_delay_ms: u32,
    /// Show Morrow plugin timings in the status line.
    pub dev_stats: bool,
}

impl Default for ViewPrefs {
    fn default() -> Self {
        Self {
            relative_numbers: false,
            indent_guides: true,
            caret_glide: true,
            whichkey_delay_ms: 200,
            dev_stats: false,
        }
    }
}

impl From<&EditorConfig> for ViewPrefs {
    fn from(c: &EditorConfig) -> Self {
        Self {
            relative_numbers: c.relative_numbers,
            indent_guides: c.indent_guides,
            caret_glide: c.caret_glide,
            whichkey_delay_ms: c.whichkey_delay_ms,
            dev_stats: c.dev_stats,
        }
    }
}

/// The start page: a first-run and empty-window home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartPage {
    /// Recent projects, newest first.
    pub recent: Vec<RecentProject>,
    /// Preset id of the active keymap home (`helix`, `neovim`, `emacs`, `doom`).
    pub keymap: String,
    /// Id of the active theme.
    pub theme: String,
}

/// A project on the start page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentProject {
    pub name: String,
    /// Absolute path; [`UiCommand::OpenRecentProject`] carries it back.
    pub path: String,
    /// When it was last opened, e.g. `2 days ago`.
    pub when: String,
}

/// The palette's live preview of the selected row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PalettePreview {
    /// File or symbol the preview shows, e.g. `src/main.rs`.
    pub title: String,
    /// Lines of source around the target.
    pub lines: Vec<PreviewLine>,
    /// Index into `lines` of the target line, highlighted.
    pub focus: Option<usize>,
    /// One-based number of `lines[0]`.
    pub first_line: usize,
}

/// One syntax-highlighted line of a [`PalettePreview`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewLine {
    pub text: String,
    pub runs: Vec<StyledRun>,
}

/// Cost of the last Morrow plugin run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmTelemetry {
    pub plugin: String,
    pub duration_us: u128,
    pub fuel: u64,
}

/// A plugin panel for the sidebar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidebarPanel {
    pub plugin: String,
    pub title: String,
    pub document: UiDocument,
}

/// The modal or floating overlay.
#[derive(Debug, Clone, PartialEq)]
pub enum UiOverlay {
    /// File picker, command palette, or buffer picker.
    Picker(PickerOverlay),
    /// Workspace grep.
    Search(SearchOverlay),
    /// LSP hover documentation.
    Hover(HoverCard),
    /// LSP completion list.
    Completion(CompletionOverlay),
    /// A one-line text prompt (rename symbol, commit message).
    Prompt(PromptOverlay),
    /// The live theme picker: moving the selection previews the theme.
    ThemePicker(ThemePickerOverlay),
    /// The keymap home picker.
    KeymapPicker(KeymapPickerOverlay),
}

/// The live theme picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePickerOverlay {
    pub query: String,
    pub rows: Vec<ThemeRow>,
    pub selected: usize,
    /// e.g. `42 themes · 2 custom`.
    pub status: String,
}

/// One theme in the picker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeRow {
    pub id: String,
    pub name: String,
    /// Family tag, e.g. `Catppuccin` or `Custom`.
    pub family: String,
    pub is_light: bool,
    pub is_custom: bool,
    /// The theme committed before the picker opened (or the one now active).
    pub active: bool,
    /// `[bg, accent, green, purple, yellow]` as `0xRRGGBB`.
    pub swatches: [u32; 5],
    /// Byte ranges of `name` that matched the query.
    pub matched: Vec<(usize, usize)>,
}

/// The keymap home picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapPickerOverlay {
    pub rows: Vec<KeymapRow>,
    pub selected: usize,
}

/// One keymap home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeymapRow {
    /// `Helix`, `Neovim`, `Emacs`, `Doom Emacs`.
    pub label: String,
    /// `HELIX`, `NVIM`, `EMACS`, `DOOM`.
    pub badge: String,
    pub description: String,
    /// Signature chords, e.g. `["space f", "x", "g d"]`.
    pub chords: Vec<String>,
    pub active: bool,
}

/// A one-line text prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptOverlay {
    pub title: String,
    /// Short label in front of the input, such as `Name` or `Message`.
    pub label: String,
    pub input: String,
    /// Key help shown under the input.
    pub hint: String,
}

/// What a picker lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickerKind {
    Files,
    Commands,
    Buffers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerOverlay {
    pub kind: PickerKind,
    pub title: String,
    pub query: String,
    pub rows: Vec<PickerRow>,
    pub selected: usize,
    /// e.g. `128 files` or `indexing…`.
    pub status: String,
    /// Live preview of the selected row, drawn beside the list in wide windows.
    pub preview: Option<PalettePreview>,
}

/// One picker entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickerRow {
    pub label: String,
    pub detail: String,
    /// A key hint shown at the right, such as `space f`.
    pub hint: String,
    /// A category pill shown before the hint, such as `Theme` or `LSP`.
    pub category: String,
    /// Byte ranges of `label` that matched the query.
    pub matched: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOverlay {
    pub query: String,
    pub rows: Vec<SearchRow>,
    pub selected: usize,
    pub status: String,
}

/// One grep hit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchRow {
    pub path: String,
    /// One-based line number.
    pub line: usize,
    pub snippet: String,
    /// Byte range of the match inside `snippet`.
    pub match_range: (usize, usize),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HoverCard {
    pub title: String,
    pub markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionOverlay {
    pub rows: Vec<CompletionRow>,
    pub selected: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionRow {
    pub label: String,
    pub detail: String,
    pub kind: String,
}

/// A plugin that asks for capabilities before it may run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityPrompt {
    pub plugin: String,
    /// Plain-English capability lines (`CapabilitySummary::describe`).
    pub lines: Vec<String>,
    /// True when an already approved plugin asks for more.
    pub expanded: bool,
}

/// Unsaved buffers block closing the window until the user decides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuitConfirm {
    /// Number of text buffers with unsaved changes.
    pub dirty: usize,
}

impl QuitConfirm {
    /// The banner text.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "Unsaved changes in {} buffer(s). Press [q] to discard & quit, [Esc] to cancel, or save with :w",
            self.dirty
        )
    }
}

/// An external change that conflicts with unsaved edits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictBanner {
    pub path: String,
}

/// How the window starts.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub title: &'static str,
    pub size: (f32, f32),
    /// Scene names accepted by `--scene NAME`; each calls [`EditorHost::apply_scene`].
    pub scenes: Vec<&'static str>,
    /// Arguments for Rune's own flags (`--snap`, `--scene`, ...). `None` reads the process
    /// arguments.
    pub rune_args: Option<Vec<String>>,
}

impl Default for LaunchSpec {
    fn default() -> Self {
        Self {
            title: "Zeile",
            size: (1440.0, 900.0),
            scenes: Vec::new(),
            rune_args: None,
        }
    }
}
