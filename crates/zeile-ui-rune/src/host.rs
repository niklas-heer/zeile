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
use zeile_protocol::{
    Action, EditorConfig, FONT_FAMILY_AUTO, MAX_FONT_SIZE, MAX_LINE_HEIGHT_PCT, MIN_FONT_SIZE,
    MIN_LINE_HEIGHT_PCT, SettingCategory, UiDocument, UiToast,
};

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

    /// The full-canvas Git Workbench, shown in place of the panes and sidebar while open.
    /// While it is open (and no overlay is), keys become [`UiCommand::Git`] commands and
    /// never reach [`Self::handle_key`].
    fn git_workbench(&self) -> Option<&GitWorkbenchView> {
        None
    }

    /// The full-canvas Config Studio, shown in place of the panes and sidebar while open.
    /// While it is open (and no overlay is), keys become [`UiCommand::Settings`] commands
    /// and never reach [`Self::handle_key`].
    fn settings_view(&self) -> Option<&SettingsView> {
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
    /// An action in the Git Workbench.
    Git(GitWorkbenchCmd),
    /// An action in the Config Studio.
    Settings(SettingsCmd),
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

/// The monospace family used when no coding font is known (Rune's system monospace slot).
pub const FALLBACK_MONO_FAMILY: &str = "ui-monospace";

/// The interface family used when no UI font is known. Zeile draws it with Rune's bundled
/// Inter ([`BUNDLED_UI_FAMILY`]), so the interface never falls back to an arbitrary face.
pub const FALLBACK_UI_FAMILY: &str = "system-ui";

/// The interface face Rune bundles, and the one its sans slot holds at launch.
pub const BUNDLED_UI_FAMILY: &str = "Inter";

/// Editor preferences the canvas reads every frame.
///
/// The typography fields hold resolved values: the host turns `font_family: "auto"` into an
/// installed family (or [`FALLBACK_MONO_FAMILY`]) before handing them over, and reports in
/// [`Self::nerd_font_active`] whether that family really is an installed Nerd Font.
#[derive(Debug, Clone, PartialEq)]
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
    /// The resolved code font family, e.g. `JetBrainsMono Nerd Font` or `ui-monospace`.
    pub mono_family: String,
    /// The resolved interface font family, e.g. `Inter` or `system-ui`.
    pub ui_family: String,
    /// Code font size in points (drawn clamped to `10.0..=28.0`).
    pub font_size: f32,
    /// Code row height as a percentage of the font size (drawn clamped to `115..=200`).
    pub line_height_pct: u32,
    /// OpenType programming ligatures (`calt`, `liga`) in code.
    pub ligatures: bool,
    /// The user prefers Nerd Fonts and their icon glyphs.
    pub nerd_font: bool,
    /// [`Self::mono_family`] is an installed Nerd Font, so its icon glyphs draw.
    pub nerd_font_active: bool,
}

impl Default for ViewPrefs {
    /// The preferences of [`EditorConfig::default`].
    fn default() -> Self {
        Self::from(&EditorConfig::default())
    }
}

impl From<&EditorConfig> for ViewPrefs {
    /// Preferences straight from a config. `"auto"` families become the fallbacks and
    /// [`Self::nerd_font_active`] is false: a host that discovers installed fonts overrides
    /// [`Self::mono_family`], [`Self::ui_family`], and [`Self::nerd_font_active`].
    fn from(c: &EditorConfig) -> Self {
        Self {
            relative_numbers: c.relative_numbers,
            indent_guides: c.indent_guides,
            caret_glide: c.caret_glide,
            whichkey_delay_ms: c.whichkey_delay_ms,
            dev_stats: c.dev_stats,
            mono_family: configured_family(&c.font_family, FALLBACK_MONO_FAMILY),
            ui_family: configured_family(&c.ui_font_family, FALLBACK_UI_FAMILY),
            font_size: c.clamped_font_size(),
            line_height_pct: c
                .line_height_pct
                .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT),
            ligatures: c.ligatures,
            nerd_font: c.nerd_font,
            nerd_font_active: false,
        }
    }
}

/// `configured` trimmed, or `fallback` for `"auto"` and empty.
fn configured_family(configured: &str, fallback: &str) -> String {
    let c = configured.trim();
    if c.is_empty() || c.eq_ignore_ascii_case(FONT_FAMILY_AUTO) {
        fallback.to_owned()
    } else {
        c.to_owned()
    }
}

/// `family` as one quoted entry of a CSS family list.
fn css_family(family: &str) -> String {
    let clean: String = family
        .chars()
        .filter(|c| !matches!(c, '"' | '\\' | ',' | ';') && !c.is_control())
        .collect();
    format!("\"{}\"", clean.trim())
}

/// Whether `family` names no particular font (empty, `auto`, or a fallback slot name).
fn is_generic(family: &str, fallback: &str) -> bool {
    let f = family.trim();
    f.is_empty() || f.eq_ignore_ascii_case(FONT_FAMILY_AUTO) || f.eq_ignore_ascii_case(fallback)
}

impl ViewPrefs {
    /// The code font size in points, clamped to `10.0..=28.0` (14 when not a number).
    #[must_use]
    pub fn code_font_size(&self) -> f32 {
        if self.font_size.is_finite() {
            self.font_size
                .clamp(MIN_FONT_SIZE as f32, MAX_FONT_SIZE as f32)
        } else {
            14.0
        }
    }

    /// The code line height as a factor of the font size, `1.15..=2.0`.
    #[must_use]
    pub fn line_height_factor(&self) -> f32 {
        self.line_height_pct
            .clamp(MIN_LINE_HEIGHT_PCT, MAX_LINE_HEIGHT_PCT) as f32
            / 100.0
    }

    /// The height of one code row in whole points, so rows land on pixel boundaries at every
    /// scale: 20 at 14pt and 145%.
    #[must_use]
    pub fn row_height(&self) -> f32 {
        let size = self.code_font_size();
        (size * self.line_height_factor())
            .round()
            .max(size.ceil() + 2.0)
    }

    /// The `(sans, mono)` CSS family lists for Rune's font slots, as
    /// `Tx::set_font_families` takes them. A named family keeps a fallback behind it, so an
    /// uninstalled name still draws: the bundled Inter for the interface, the system
    /// monospace for code. The fallbacks themselves map to exactly what Rune starts with.
    #[must_use]
    pub fn font_families(&self) -> (String, String) {
        let sans = if is_generic(&self.ui_family, FALLBACK_UI_FAMILY)
            || self
                .ui_family
                .trim()
                .eq_ignore_ascii_case(BUNDLED_UI_FAMILY)
        {
            BUNDLED_UI_FAMILY.to_owned()
        } else {
            format!("{}, {BUNDLED_UI_FAMILY}", css_family(&self.ui_family))
        };
        let mono = if is_generic(&self.mono_family, FALLBACK_MONO_FAMILY) {
            FALLBACK_MONO_FAMILY.to_owned()
        } else {
            format!("{}, {FALLBACK_MONO_FAMILY}", css_family(&self.mono_family))
        };
        (sans, mono)
    }

    /// Whether Nerd Font icon glyphs can draw: the user wants them and the code font has them.
    #[must_use]
    pub fn nerd_glyphs(&self) -> bool {
        self.nerd_font && self.nerd_font_active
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

// ----- Git Workbench ----------------------------------------------------------------------

/// The Git Workbench's tabs, in display order (`1`..`4` switch to them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitWorkbenchTab {
    #[default]
    Status,
    Log,
    Branches,
    Stashes,
}

impl GitWorkbenchTab {
    /// Every tab in display order.
    pub const ALL: [Self; 4] = [Self::Status, Self::Log, Self::Branches, Self::Stashes];

    /// The tab's title.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Log => "Log",
            Self::Branches => "Branches",
            Self::Stashes => "Stashes",
        }
    }

    /// The digit key that switches to the tab.
    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Self::Status => '1',
            Self::Log => '2',
            Self::Branches => '3',
            Self::Stashes => '4',
        }
    }
}

/// Which half of the Git Workbench takes `j`/`k` and the stage keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitWorkbenchFocus {
    /// The file, commit, branch, or stash list on the left.
    #[default]
    List,
    /// The hunks of the diff on the right.
    Diff,
}

/// The kind of one diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitDiffLineKind {
    #[default]
    Context,
    Added,
    Removed,
    /// A `\ No newline at end of file` style note inside a hunk.
    Header,
}

/// One line of a diff hunk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitDiffLine {
    pub kind: GitDiffLineKind,
    /// One-based line number on the old side (`None` for added lines).
    pub old_line: Option<u32>,
    /// One-based line number on the new side (`None` for removed lines).
    pub new_line: Option<u32>,
    /// The line without its `+`, `-`, or space marker.
    pub text: String,
}

/// One hunk of the selected file's diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitDiffHunkView {
    /// Index of the hunk in the file diff, as stage and discard commands name it.
    pub index: usize,
    /// The `@@ -a,b +c,d @@ context` header.
    pub header: String,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<GitDiffLine>,
}

/// Where a file sits in `git status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub enum GitSectionKind {
    Staged,
    #[default]
    Unstaged,
    Untracked,
    Conflicted,
}

impl GitSectionKind {
    /// Sections in display order.
    pub const ALL: [Self; 4] = [
        Self::Conflicted,
        Self::Staged,
        Self::Unstaged,
        Self::Untracked,
    ];

    /// The section heading.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Staged => "STAGED",
            Self::Unstaged => "UNSTAGED",
            Self::Untracked => "UNTRACKED",
            Self::Conflicted => "CONFLICTED",
        }
    }
}

/// One changed file in the Status tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatusItem {
    /// Path relative to the repository root.
    pub path: String,
    /// The short status code: `M`, `A`, `D`, `R`, `?`, `U`.
    pub status: String,
    pub section: GitSectionKind,
    /// Lines added and removed, when known.
    pub added: Option<usize>,
    pub removed: Option<usize>,
}

/// One branch in the Branches tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitBranchView {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub ahead: u32,
    pub behind: u32,
    /// Subject of the branch tip.
    pub subject: String,
}

/// One commit in the Log tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitLogView {
    pub sha: String,
    pub short_sha: String,
    /// The `git log --graph` rails before the commit, e.g. `* ` or `| * `.
    pub graph: String,
    pub author: String,
    /// e.g. `3 hours ago`.
    pub relative_time: String,
    /// Branch and tag names pointing at the commit, e.g. `HEAD -> main`, `tag: v0.5.0`.
    pub refs: Vec<String>,
    pub subject: String,
}

/// One stash in the Stashes tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStashView {
    pub index: usize,
    /// e.g. `stash@{0}`.
    pub selector: String,
    pub branch: String,
    pub message: String,
}

/// The commit composer, open over the workbench.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitCommitComposer {
    pub subject: String,
    pub body: String,
    /// Amend the last commit instead of creating a new one.
    pub amend: bool,
    /// Typing goes to the body (otherwise to the subject).
    pub focus_body: bool,
    /// Files staged for the commit.
    pub staged_count: usize,
}

impl GitCommitComposer {
    /// The longest subject line that reads well in `git log --oneline`.
    pub const SUBJECT_LIMIT: usize = 72;

    /// Characters in the subject line.
    #[must_use]
    pub fn subject_len(&self) -> usize {
        self.subject.chars().count()
    }

    /// Whether Commit may run: a subject (or amending, which keeps the old message).
    #[must_use]
    pub fn can_submit(&self) -> bool {
        self.amend || !self.subject.trim().is_empty()
    }
}

/// What a Git Workbench prompt asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitPromptKind {
    /// The name of a new branch to create and check out.
    NewBranch,
    /// An optional message for `git stash push`.
    StashMessage,
    /// Confirm discarding changes to a file or one hunk of it.
    ConfirmDiscard { label: String, is_hunk: bool },
}

/// A small prompt open over the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPromptState {
    pub kind: GitPromptKind,
    /// The text typed so far (unused by [`GitPromptKind::ConfirmDiscard`]).
    pub input: String,
}

/// Everything the Git Workbench shows. The host builds it from its Git worker; the adapter
/// never runs Git itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitWorkbenchView {
    /// The checked-out branch, or a detached `HEAD` description.
    pub branch: String,
    /// The upstream, e.g. `origin/main`.
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub head_short: String,
    pub head_subject: String,
    /// A running Git operation, e.g. `Pushing…`.
    pub busy: Option<String>,
    pub tab: GitWorkbenchTab,
    pub focus: GitWorkbenchFocus,
    /// Changed files in display order (see [`GitSectionKind::ALL`]).
    pub status_items: Vec<GitStatusItem>,
    /// The selected row of the active tab's list.
    pub selected_index: usize,
    /// The selected hunk of the diff.
    pub selected_hunk: usize,
    /// What the diff shows, e.g. `src/main.rs` or `a1b2c3d Fix the parser`.
    pub diff_title: String,
    /// The diff is of the staged version (hunks unstage instead of stage).
    pub diff_staged: bool,
    /// The selected file is binary: there are no hunks to show.
    pub diff_binary: bool,
    pub diff_hunks: Vec<GitDiffHunkView>,
    pub branches: Vec<GitBranchView>,
    pub log: Vec<GitLogView>,
    pub stashes: Vec<GitStashView>,
    pub composer: Option<GitCommitComposer>,
    pub prompt: Option<GitPromptState>,
    /// The full keycap overlay.
    pub show_help: bool,
}

impl GitWorkbenchView {
    /// Rows in the active tab's list.
    #[must_use]
    pub fn list_len(&self) -> usize {
        match self.tab {
            GitWorkbenchTab::Status => self.status_items.len(),
            GitWorkbenchTab::Log => self.log.len(),
            GitWorkbenchTab::Branches => self.branches.len(),
            GitWorkbenchTab::Stashes => self.stashes.len(),
        }
    }

    /// The selected changed file, on the Status tab.
    #[must_use]
    pub fn selected_status(&self) -> Option<&GitStatusItem> {
        (self.tab == GitWorkbenchTab::Status)
            .then(|| self.status_items.get(self.selected_index))
            .flatten()
    }

    /// The selected branch, on the Branches tab.
    #[must_use]
    pub fn selected_branch(&self) -> Option<&GitBranchView> {
        (self.tab == GitWorkbenchTab::Branches)
            .then(|| self.branches.get(self.selected_index))
            .flatten()
    }

    /// The selected stash, on the Stashes tab.
    #[must_use]
    pub fn selected_stash(&self) -> Option<&GitStashView> {
        (self.tab == GitWorkbenchTab::Stashes)
            .then(|| self.stashes.get(self.selected_index))
            .flatten()
    }

    /// Files staged for the next commit.
    #[must_use]
    pub fn staged_count(&self) -> usize {
        self.status_items
            .iter()
            .filter(|i| i.section == GitSectionKind::Staged)
            .count()
    }
}

/// Git Workbench actions. Text fields are replaced whole (`ComposerSubject`, `PromptInput`):
/// the adapter edits a copy of the shown text and sends the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitWorkbenchCmd {
    Close,
    SwitchTab(GitWorkbenchTab),
    SetFocus(GitWorkbenchFocus),
    /// Select row `n` of the active tab's list.
    SelectIndex(usize),
    SelectHunk(usize),
    /// Move the list selection by this many rows.
    Move(i32),
    StageSelected,
    UnstageSelected,
    StageAll,
    UnstageAll,
    StageHunk(usize),
    UnstageHunk(usize),
    /// Ask to discard the selected file's changes (opens a confirm prompt).
    RequestDiscard,
    /// Ask to discard hunk `n` of the selected file (opens a confirm prompt).
    RequestDiscardHunk(usize),
    /// Discard what the open confirm prompt names.
    ConfirmDiscard,
    OpenSelectedInEditor,
    OpenCommitComposer,
    ToggleAmend,
    CommitSubmit,
    CommitCancel,
    /// Move typing to the composer's body (`true`) or subject (`false`).
    ComposerFocusBody(bool),
    /// Replace the composer's subject line.
    ComposerSubject(String),
    /// Replace the composer's body.
    ComposerBody(String),
    Fetch,
    Pull,
    Push,
    OpenNewBranch,
    CheckoutBranch(String),
    DeleteBranch(String),
    OpenStashPush,
    StashApply(usize),
    StashPop(usize),
    StashDrop(usize),
    /// Replace the open prompt's input.
    PromptInput(String),
    PromptSubmit,
    PromptCancel,
    ToggleHelp,
    Refresh,
}

// ----- Config Studio ----------------------------------------------------------------------

/// An installed font family the Config Studio offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontOption {
    pub family: String,
    pub is_nerd_font: bool,
    pub supports_ligatures: bool,
}

/// The Config Studio's left rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsCategoryTab {
    /// Every setting.
    #[default]
    All,
    Category(SettingCategory),
    /// The rendered `config.mr` source.
    MorrowSource,
}

/// Everything the Config Studio shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsView {
    /// The search box.
    pub query: String,
    pub tab: SettingsCategoryTab,
    /// The live config the controls show.
    pub config: EditorConfig,
    /// `config` rendered as `config.mr` source.
    pub rendered_mr: String,
    /// Where the config lives, e.g. `~/.config/zeile/config.mr`.
    pub config_path: String,
    /// The file on disk is hand-written: saving backs it up to `config.mr.bak` first.
    pub is_handwritten_source: bool,
    /// Installed monospace families for the code font picker.
    pub mono_fonts: Vec<FontOption>,
    /// Installed proportional families for the interface font picker.
    pub ui_fonts: Vec<FontOption>,
    /// What `font_family` resolves to right now.
    pub resolved_mono: String,
    /// What `ui_font_family` resolves to right now.
    pub resolved_ui: String,
    /// [`Self::resolved_mono`] is an installed Nerd Font.
    pub nerd_font_active: bool,
    /// The text setting being edited, if any.
    pub editing_text_id: Option<String>,
    /// The edited text so far.
    pub text_draft: String,
    /// The setting the keyboard is on; `None` while typing goes to the search box.
    pub focused_setting_id: Option<String>,
}

/// Config Studio actions. Text is replaced whole (`QueryInput`, `TextDraftInput`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsCmd {
    Close,
    SetTab(SettingsCategoryTab),
    /// Replace the search query.
    QueryInput(String),
    /// Flip an on/off setting.
    Toggle(String),
    /// Change a stepper by `delta` in the setting's own units (one press moves it by the
    /// control's `step`, e.g. `1` for `font_size`, `5` for `line_height_pct`).
    Step {
        id: String,
        delta: i64,
    },
    /// Set a choice, font, or theme setting.
    SetString {
        id: String,
        value: String,
    },
    /// Start editing a text setting (its value becomes the draft).
    BeginTextEdit(String),
    /// Replace the text draft.
    TextDraftInput(String),
    CommitTextEdit,
    CancelTextEdit,
    /// Put the keyboard on a setting, or back on the search box with `None`.
    FocusSetting(Option<String>),
    OpenThemePicker,
    /// Open `config.mr` in an editor pane.
    OpenConfigSource,
    ResetDefaults,
}
