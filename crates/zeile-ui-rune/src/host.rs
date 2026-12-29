//! The UI-agnostic contract between the Rune adapter and the editor controller.
//!
//! Nothing in this module mentions `rune`: the controller in `zeile-app` implements
//! [`EditorHost`] over plain data from `zeile-core`, `zeile-display`, and `zeile-protocol`,
//! and the adapter turns that data into Rune elements.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, KeyInput, Mode, PaneId, ProjectionKind,
    SelectionRange, SplitAxis, Workspace,
};
use zeile_display::{
    BufferDecorations, DisplayFace, RulerMark, RulerSources, StyledRun, collect_ruler_marks,
};
use zeile_protocol::{
    Action, EditorConfig, FONT_FAMILY_AUTO, MAX_FONT_SIZE, MAX_LINE_HEIGHT_PCT, MIN_FONT_SIZE,
    MIN_LINE_HEIGHT_PCT, PopupData, SettingCategory, StyleSheet, UiDocument, UiNode, UiToast,
};

use crate::agent_studio::{AgentStudioCmd, AgentStudioView};
use crate::live::{LiveCmd, LiveModuleLayout, LiveUi};
use crate::terminal::{AgentFollowBanner, TerminalDrawer};
use crate::theme::ThemePalette;

/// What a system dialog asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenDialog {
    Files,
    Folder,
}

/// A paste command that waits for the system clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteRequest {
    pub command: CommandId,
    /// Tells it from every other request of the host, which counts from 1.
    pub id: u64,
    /// The key that asked for it belongs to a plugin or a live session.
    pub by_others: bool,
    /// A later paste began before this one was answered.
    pub overtaken: bool,
}

impl PasteRequest {
    /// The person has pasted again before this one was answered. Its text still goes in, but
    /// nothing else that waited for it happens.
    #[must_use]
    pub fn overtaken(self) -> Self {
        Self {
            overtaken: true,
            ..self
        }
    }
}

/// A callback other threads run when new data is ready, waking the UI loop.
pub type UiWaker = Arc<dyn Fn() + Send + Sync>;

/// Who a style layer belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StyleOwner {
    /// The active theme.
    Theme(String),
    /// `config.mr`.
    Config,
    Plugin(String),
    /// A live session, by its id.
    Live(String),
}

impl StyleOwner {
    /// The id of the layer with what the person changed in the inspector. It lies over all
    /// sessions, and no session can get this id.
    pub const PERSON: &'static str = "you";

    #[must_use]
    pub fn is_person(&self) -> bool {
        matches!(self, Self::Live(id) if id == Self::PERSON)
    }
}

/// One sheet on top of the theme's colours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleLayer {
    pub owner: StyleOwner,
    pub sheet: Arc<StyleSheet>,
}

/// Every style layer, weakest first. `rev` changes with them, so the finished look is
/// resolved once per change and never per frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct StyleStack<'a> {
    pub rev: u64,
    pub layers: &'a [StyleLayer],
}

/// The editor behind the UI. The adapter reads state through `&self` while it builds a
/// frame and routes input through `&mut self`.
pub trait EditorHost: std::any::Any {
    /// Style sheets to draw with.
    fn style(&self) -> StyleStack<'_> {
        StyleStack::default()
    }
    /// Whether a plugin draws the popup `surface`, one of
    /// [`zeile_protocol::POPUP_SURFACES`]. Cheap: it is asked before any data is gathered.
    fn draws_popup(&self, _surface: &str) -> bool {
        false
    }
    /// What the plugin draws for `data`, or `None` for the native popup. The host keeps the
    /// last answer, so asking again with the same data runs nothing.
    fn draw_popup(&self, _data: &PopupData) -> Option<std::rc::Rc<UiDocument>> {
        None
    }
    /// The workspace: buffers, panes, split layout, modal state.
    fn workspace(&self) -> &Workspace;
    /// Consume a shortcut guide request from a native menu or the palette.
    fn take_shortcuts_request(&mut self) -> bool {
        false
    }
    /// Live sessions, or `None` where they are not on offer (then `Ctrl+Alt+Space` and
    /// `Ctrl+Alt+Escape` stay ordinary keys).
    fn live(&self) -> Option<&LiveUi> {
        None
    }
    /// The person pressed a key, wherever it goes. What an agent wants to ask them waits for
    /// a pause.
    fn typed(&mut self) {}
    /// Whether the person writes a wish, which a question of an agent would cover.
    fn hold_questions(&mut self, _hold: bool) {}
    /// Consume a request to open the Ask field, from the palette or a key binding.
    fn take_live_ask_request(&mut self) -> bool {
        false
    }
    /// Receives the answer to [`LiveUi::layout_request`] `id`: one entry per asked module,
    /// without rectangles when it draws nothing.
    fn live_layout(&mut self, id: u64, layout: Vec<LiveModuleLayout>) {
        let _ = (id, layout);
    }

    /// Changes when a project or restored session reuses pane and buffer ids.
    fn workspace_epoch(&self) -> u64 {
        0
    }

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
    /// The panel of plugin `name` for a dock. Its title is what the dock is called.
    fn dock_panel(&self, _name: &str) -> Option<SidebarPanel> {
        None
    }

    /// The title of the docked panel of this plugin while [`Self::dock_panel`] has one. It
    /// is asked for in every frame, so a host with long documents answers without them.
    fn dock_title(&self, name: &str) -> Option<String> {
        self.dock_panel(name).map(|panel| panel.title)
    }

    /// The kept plugin that this live module runs in place of, or did until it ended.
    fn stands_in_for(&self, _live: &str) -> Option<&str> {
        None
    }

    /// The person closed the docked panel of this plugin and can open it again.
    fn panel_closed(&self, _name: &str) -> bool {
        false
    }

    /// Consume a request to bring the panel of a plugin into view.
    fn take_panel_request(&mut self) -> Option<String> {
        None
    }

    /// Only the host can offer a native file export for a canvas.
    fn canvas_export(&self, _plugin: &str) -> Option<UiCommand> {
        None
    }

    /// The structured view of a [`zeile_core::BufferKind::Panel`] buffer.
    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument>;

    /// An approved document projection for the current text revision.
    fn source_panel(&self, _buffer: BufferId, _plugin: &str, _id: &str) -> Option<&UiDocument> {
        None
    }

    fn language_name(&self, _buffer: BufferId) -> Option<&str> {
        None
    }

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

    /// The live preview of the code excerpt embedded at source `line` (zero-based, the embed
    /// directive's first line) of the buffer in `pane`. `None` while it is still loading.
    fn code_embed(&self, pane: PaneId, line: usize) -> Option<&CodeEmbedPreview> {
        let _ = (pane, line);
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

    /// What row `index` of the open list runs, arguments included, so that two rows with the
    /// same words are still told apart.
    fn row_action(&self, _index: usize) -> String {
        String::new()
    }

    /// Frosted notifications for the bottom-right corner, oldest first.
    fn toasts(&self) -> &[UiToast] {
        &[]
    }

    /// What the button of the toast at `index` stands for.
    fn toast_button(&self, index: usize) -> ToastButton {
        ToastButton {
            id: index as u64,
            about: String::new(),
        }
    }

    /// Plugin contributions to the editor surfaces (status line, toolbar, tab strip,
    /// gutter, inline, and the editor context menu), in display order. Bump
    /// [`Self::version`] when they change so cached rows redraw.
    fn surface_items(&self) -> &[SurfaceItem] {
        &[]
    }

    fn preview_chips(&self, _slot: &str) -> Vec<SurfaceItem> {
        vec![]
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

    /// The full-canvas Agent Studio, shown in place of the panes and sidebar while open.
    /// While it is open (and no overlay is), keys become [`UiCommand::Agent`] commands:
    /// typing fills its composer and never reaches [`Self::handle_key`]; only unclaimed
    /// Ctrl or Super chords do.
    fn agent_studio(&self) -> Option<&AgentStudioView> {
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

    /// Earliest outstanding plugin deadline. Idle windows sleep when there are no timers.
    fn next_plugin_tick(&self) -> Option<std::time::Instant> {
        None
    }

    /// A key press. Returns true when the editor consumed it.
    fn handle_key(&mut self, key: KeyInput) -> bool;

    /// Whether `key` starts something in the editor right now. Option also types characters on
    /// a Mac, and only a key with a use may take one away.
    fn binds_key(&self, key: KeyInput) -> bool {
        let ws = self.workspace();
        !ws.keymap().is_pending() && ws.keymap().lookup(ws.mode(), &[key]).is_some()
    }

    /// The window has a system clipboard: yanks go there, and pastes read it first.
    fn use_system_clipboard(&mut self) {}

    /// Text a command yanked since the last call, for the system clipboard.
    fn take_clipboard_copy(&mut self) -> Option<String> {
        None
    }

    /// The paste command that waits for the system clipboard. [`EditorHost::paste`] runs it.
    fn take_paste_request(&mut self) -> Option<PasteRequest> {
        None
    }

    /// Pastes `text` from the system clipboard, or the yanked text when it has none. `None`
    /// for `request` pastes at the caret, as `Cmd+V` does everywhere on a Mac.
    fn paste(&mut self, request: Option<PasteRequest>, text: Option<&str>) {
        let _ = (request, text);
    }

    /// The system dialog the host wants, with the folder it starts in. What the person picks
    /// comes back through [`EditorHost::open_files`].
    fn take_open_dialog(&mut self) -> Option<(OpenDialog, PathBuf)> {
        None
    }

    /// Files and folders from outside: the Finder, `open -a`, or the system's dialog.
    fn open_files(&mut self, paths: &[PathBuf]) {
        let _ = paths;
    }

    fn open_dialog_failed(&mut self, _why: &str) {}

    /// Whether [`EditorHost::ime_commit`] goes to a field other than the document: a picker,
    /// the `:` line, or the terminal prompt.
    fn field_takes_text(&self) -> bool {
        self.workspace().mode() == Mode::CommandLine
    }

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

    /// `pane` now shows source `top_line` at the top of its viewport, as laid out: the
    /// offset of fixed-height (code) rows maps to it exactly, and rich Markdown and Org rows
    /// report the first row their list laid out in view. Reported only after the pane's saved
    /// scroll was applied. Hosts keep it as the pane's scroll so a saved session reopens where
    /// the user was.
    fn pane_scrolled(&mut self, pane: PaneId, top_line: usize) {
        let _ = (pane, top_line);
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

/// One plugin contribution to a named editor surface.
///
/// `slot` is one of [`SurfaceItem::SLOTS`]; items in other slots are not drawn. The UI
/// reads `node.text`, `node.detail`, `node.icon`, `node.face`, and `node.action`: a press
/// sends [`UiCommand::PluginAction`] with the node's action and a secondary press sends
/// [`UiCommand::InspectPlugin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceItem {
    /// The contributing plugin.
    pub plugin: String,
    /// The surface: `status`, `toolbar`, `tab`, `gutter`, `inline`, or `context`.
    pub slot: String,
    /// What to draw and do.
    pub node: UiNode,
    /// Zero-based source line of the active source pane, for `gutter` and `inline` items.
    /// Items in those slots without a line are not drawn; other slots ignore it.
    pub line: Option<usize>,
}

impl SurfaceItem {
    pub const STATUS: &'static str = "status";
    pub const TOOLBAR: &'static str = "toolbar";
    pub const BREADCRUMB: &str = "breadcrumb";
    pub const TAB: &'static str = "tab";
    pub const GUTTER: &'static str = "gutter";
    pub const INLINE: &'static str = "inline";
    pub const CONTEXT: &'static str = "context";
    /// Every slot the UI draws.
    pub const SLOTS: [&'static str; 7] = [
        Self::BREADCRUMB,
        Self::STATUS,
        Self::TOOLBAR,
        Self::TAB,
        Self::GUTTER,
        Self::INLINE,
        Self::CONTEXT,
    ];
}

/// The button of a toast. A command alone does not say which text it is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToastButton {
    /// Tells this toast from every other one, also from one with the same words.
    pub id: u64,
    /// The name of the text that was in front when the toast was made, if that is still open.
    pub about: String,
}

/// Pointer-driven actions the UI reports to the host.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    #[cfg(target_os = "macos")]
    CheckUpdates,
    /// `Ctrl+Alt+Escape`: switch off every style, key, command and popup that plugins and
    /// live sessions changed, or bring them back.
    PauseOverrides,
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
    /// Open the code excerpt a rich-Markdown embed card shows, from its source `line`
    /// (zero-based, the embed directive's first line) in `pane`.
    OpenCodeEmbed {
        pane: PaneId,
        line: usize,
    },
    /// Take the docked panel of a plugin off the window. The plugin keeps running.
    ClosePanel(String),
    /// Put a closed panel back where it docks.
    OpenPanel(String),
    /// Open or focus a plugin's generated buffer (`outline`, `diagnostics`, `git_status`).
    OpenPluginBuffer(String),
    OpenFilePicker,
    /// Choose the workspace folder with the system's dialog.
    OpenFolder,
    OpenGlobalSearch,
    OpenCommandPalette,
    OpenBufferPicker,
    /// The live theme picker.
    OpenThemePicker,
    /// The keymap home picker (Helix, Neovim, Emacs, Doom, VS Code, Zed).
    OpenKeymapPicker,
    /// The native environments chooser (presets + saved profiles).
    OpenEnvironments,
    BrowseEnvironments,
    /// Select row `index` in the environments chooser to preview its permissions.
    EnvironmentSelect(usize),
    /// Launch row `index` of the environments chooser in an isolated window.
    EnvironmentLaunch(usize),
    InstallGalleryProfile(String),
    /// Import the previewed `.zeile-env.json` bundle as an isolated profile and launch it.
    EnvironmentImportLaunch,
    /// Import the previewed `.zeile-env.json` bundle as a saved profile without launching.
    EnvironmentImportSave,
    /// Open the previewed `.zeile-env.json` file as an ordinary raw JSON buffer.
    EnvironmentImportOpenRaw,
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
    /// Toggle compact chrome (slimmer top strip and tab strip, inline pane context).
    ToggleCompactChrome,
    ReloadPlugins,
    ReloadConfig,
    /// A plugin panel button or item.
    PluginAction {
        plugin: String,
        action: Action,
    },
    /// Secondary click on a plugin contribution: show where `plugin` built node `node`
    /// (open its source).
    InspectPlugin {
        plugin: String,
        node: String,
    },
    /// Choose the overlay row at `index`.
    OverlayPick(usize),
    /// Move the selection of the overlay to the row at `index`, without choosing it.
    OverlaySelect(usize),
    FilterThemes(ThemeFilter),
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
    /// Open or close the full-canvas Agent Studio.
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
    /// A screen reader moves the caret or selects: exactly `range`, a caret when it is empty.
    SelectRange {
        pane: PaneId,
        range: SelectionRange,
    },
    /// Text from a screen reader or from dictation, in place of `range`.
    ReplaceRange {
        pane: PaneId,
        range: SelectionRange,
        text: String,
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
    /// Press the button of the toast with this [`ToastButton::id`].
    ToastAction(u64),
    /// Choose a keymap home by preset id (`helix`, `neovim`, `emacs`, `doom`, `vscode`,
    /// `zed`).
    SelectKeymap(String),
    /// Apply a theme by id.
    SelectTheme(String),
    /// Open a recent project from the start page by its path.
    OpenRecentProject(String),
    /// Start-page quick actions.
    NewNote,
    StartTour,
    MakeZeileYours,
    /// Inspect mode picked an element: `target` is a replaceable surface id (`start`,
    /// `git`, `outline`, ...) where one fits, a layout region (`toolbar`, `status`, `tabs`,
    /// `breadcrumb`, `sidebar`, `editor`, ...) otherwise, or `plugin:<name>` for a plugin's
    /// own control. `node` is the plugin node id, or the picked element's layout key.
    /// `docs/inspect.md` lists every target.
    InspectElement {
        target: String,
        node: String,
    },
    CloseStartPage,
    PreviewStartAction(String),
    /// An action in the Git Workbench.
    Git(GitWorkbenchCmd),
    /// An action in the Config Studio.
    Settings(SettingsCmd),
    /// An action in the Agent Studio.
    Agent(AgentStudioCmd),
    /// What the person does with live sessions.
    Live(LiveCmd),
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
    /// Compact chrome: slimmer command strip and tab strip, with the pane breadcrumb folded
    /// inline into the tab strip to give more vertical room to the editor canvas.
    pub compact_chrome: bool,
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
    /// The configured chrome arrangement (`EditorConfig.layout`): where the toolbar, the
    /// status line, and the tab strips sit, and the sidebar's edge and width. Zen mode and
    /// [`Self::minimal_mode`] still hide what they hide on top of it.
    pub layout: zeile_protocol::EditorLayout,
    /// The approved plugin drawing the status line in place (`replacements: ["status_line":
    /// ...]`), when it can stand in right now. The mode, prompts and messages stay.
    pub status_replacement: Option<String>,
    /// The approved plugin drawing the command strip in place (`"toolbar"`). The brand
    /// mark, the palette launcher and the inspect toggle stay.
    pub toolbar_replacement: Option<String>,
    pub tabs_replacement: Option<String>,
    pub breadcrumb_replacement: Option<String>,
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    pub palettes: std::collections::BTreeMap<String, ThemePalette>,
    pub design: Option<UiDocument>,
    pub sandbox: bool,
    /// Recent projects, newest first.
    pub recent: Vec<RecentProject>,
    /// Preset id of the active keymap home (`helix`, `neovim`, `emacs`, `doom`).
    pub keymap: String,
    /// Id of the active theme.
    pub theme: String,
    /// No folder is open, so the page offers to open one.
    pub no_folder: bool,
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

/// The live, read-only source of a code excerpt embedded in rich Markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeEmbedPreview {
    /// One-based number of `lines[0]` in its file.
    pub first_line: usize,
    /// Syntax-highlighted lines of the symbol, possibly cut short of `total_lines`.
    pub lines: Vec<PreviewLine>,
    /// How many lines the whole symbol spans.
    pub total_lines: usize,
    /// The preview reads an open buffer with edits not yet saved to disk.
    pub unsaved: bool,
    /// Why the symbol could not be shown (file missing, symbol not found), when it could not.
    pub error: Option<String>,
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
    /// Native environments chooser: presets + saved profiles with permission summary.
    EnvironmentChooser(EnvironmentChooserOverlay),
    /// Confirmation screen when opening a local `.zeile-env.json` environment bundle.
    EnvironmentImport(EnvironmentImportOverlay),
}

/// One bundled plugin and its statically proved editor access inside an environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentPluginSummary {
    pub name: String,
    /// Plain-English capability lines (`CapabilitySummary::describe`).
    pub capabilities: Vec<String>,
    /// Approval state on first launch (`approved`, `asks on first launch`, `changed code: asks again`).
    pub approval: String,
}

/// Static preview of an environment's settings and bundled plugin permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentPreview {
    pub name: String,
    pub title: String,
    pub description: String,
    /// `example`, `profile`, `import`, `file`, etc.
    pub origin: String,
    pub theme: String,
    pub keymap: String,
    pub extra_keybindings: usize,
    pub font_size: u32,
    pub line_height_pct: u32,
    pub layout: String,
    pub enabled_plugins: Vec<String>,
    pub bundled_themes: Vec<String>,
    pub shared_modules: Vec<String>,
    /// Bundled user plugins and what Morrow proves they can reach.
    pub plugins: Vec<EnvironmentPluginSummary>,
    /// Static inspection error if the profile or bundle could not be checked.
    pub error: Option<String>,
}

/// One environment listed in the native environments chooser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentRow {
    pub name: String,
    pub title: String,
    pub description: String,
    /// Short kind badge (`Preset`, `Preset · saved`, `Imported`, `Profile`).
    pub badge: String,
    /// True when a saved profile folder already exists for this name.
    pub has_profile: bool,
    /// True when this process runs inside this environment.
    pub running_here: bool,
    /// True when the user's setup was switched to this environment.
    pub current_setup: bool,
    /// Static settings and permission preview for this environment.
    pub preview: EnvironmentPreview,
}

/// The native environments chooser overlay: presets and saved profiles with live preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentChooserOverlay {
    pub gallery_pending: bool,
    pub rows: Vec<EnvironmentRow>,
    pub selected: usize,
    pub status: String,
}

/// Confirmation screen shown when opening a local `.zeile-env.json` bundle.
/// Nothing in the bundle runs automatically; the user reviews the profile name and
/// static permission summary, then chooses to launch in an isolated window, import as a
/// saved profile, open the raw JSON, or cancel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentImportOverlay {
    pub source_path: String,
    pub profile_name: String,
    /// True when a saved profile with `profile_name` already exists on disk.
    pub name_exists: bool,
    /// Validation error for `profile_name`, if invalid.
    pub name_error: Option<String>,
    /// Static bundle inspection error, if the file is not a valid environment bundle.
    pub error: Option<String>,
    /// Static settings and permission preview when the bundle passed inspection.
    pub preview: Option<Box<EnvironmentPreview>>,
}

/// Which themes the theme sheet lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeFilter {
    #[default]
    All,
    Dark,
    Light,
}

impl ThemePickerOverlay {
    /// Keep gesture indices stable while filtering. Keyboard navigation,
    /// live previews and clicks must all agree on the visible rows.
    pub fn visible(&self, index: usize) -> bool {
        self.rows.get(index).is_some_and(|row| match self.filter {
            ThemeFilter::All => true,
            ThemeFilter::Light => row.is_light,
            ThemeFilter::Dark => !row.is_light,
        })
    }

    pub fn set_filter(&mut self, filter: ThemeFilter) {
        self.filter = filter;
        if !self.visible(self.selected) {
            self.selected = (0..self.rows.len()).find(|&i| self.visible(i)).unwrap_or(0);
        }
    }
}

/// The live theme picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePickerOverlay {
    pub filter: ThemeFilter,
    pub sandbox: bool,
    pub query: String,
    pub rows: Vec<ThemeRow>,
    pub selected: usize,
    /// e.g. `42 themes · 2 custom`.
    pub status: String,
}

/// One theme in the picker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeRow {
    pub source_node: String,
    pub palette: Option<ThemePalette>,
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
    pub sandbox: bool,
    pub rows: Vec<KeymapRow>,
    pub selected: usize,
}

/// One keymap home.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeymapRow {
    pub source_node: String,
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
    Choices,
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
    /// Set for what an agent made. The prompt then asks this question, `lines` say what a
    /// yes allows, and no letter answers it.
    pub ask: Option<CapabilityAsk>,
}

/// A permission question in the person's words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct CapabilityAsk {
    /// Who wants what, as one sentence.
    pub title: String,
    /// What a yes means, before the lines.
    pub detail: String,
    /// The button that says yes.
    pub yes: String,
    /// Enter presses yes. It presses Deny until the person moves the choice.
    pub on_yes: bool,
    /// It has been on screen undisturbed for long enough to take an answer.
    pub ready: bool,
    /// It may open on its own, and can go back to the live bar without an answer. See
    /// [`LiveCmd::PutAside`](crate::LiveCmd::PutAside).
    pub can_wait: bool,
    /// The person went to it with F6 or Review, so it has the keyboard. Until then one that
    /// [can wait](Self::can_wait) must not take a key.
    pub entered: bool,
}

impl CapabilityAsk {
    /// It opened on its own, over whatever the person was doing, and has no claim to a key.
    #[must_use]
    pub const fn is_uninvited(&self) -> bool {
        self.can_wait && !self.entered
    }
}

/// Unsaved buffers and live code nobody kept block closing the window until the user decides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuitConfirm {
    /// Number of text buffers with unsaved changes.
    pub dirty: usize,
    /// Live modules whose code the person wrote, which ends with the window.
    pub live: Vec<String>,
}

impl QuitConfirm {
    #[must_use]
    pub const fn title(&self) -> &'static str {
        if self.dirty == 0 {
            "Quit without keeping your code?"
        } else {
            "Quit with unsaved changes?"
        }
    }

    /// The banner text.
    #[must_use]
    pub fn message(&self) -> String {
        let unsaved = format!("Unsaved changes in {} buffer(s).", self.dirty);
        if self.live.is_empty() {
            return format!(
                "{unsaved} Press [q] to discard & quit, [Esc] to cancel, or save with :w"
            );
        }
        let live = format!(
            "Your code for {} is gone when Zeile closes. To have it next time, cancel and choose Keep in the bar at the bottom, or type :live keep.",
            self.live.join(", ")
        );
        if self.dirty == 0 {
            live
        } else {
            format!("{unsaved} Save them with :w. {live}")
        }
    }
}

/// An external change that conflicts with unsaved edits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictBanner {
    /// The file, or the live module.
    pub path: String,
    /// Set for a live module: who changed it, or nothing when that is not known.
    pub live: Option<String>,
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

/// The Git Workbench's tabs, in display order (`1`..`5` switch to them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitWorkbenchTab {
    #[default]
    Status,
    Log,
    Branches,
    Stashes,
    /// Pull requests (GitHub, Gitea) or merge requests (GitLab) of the repository's forge.
    Reviews,
}

impl GitWorkbenchTab {
    /// Every tab in display order.
    pub const ALL: [Self; 5] = [
        Self::Status,
        Self::Log,
        Self::Branches,
        Self::Stashes,
        Self::Reviews,
    ];

    /// The tab's title. The Reviews tab shows [`GitWorkbenchView::forge_review_noun`] in its
    /// place when the host knows the forge.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Log => "Log",
            Self::Branches => "Branches",
            Self::Stashes => "Stashes",
            Self::Reviews => "Reviews",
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
            Self::Reviews => '5',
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
    /// Syntax tokens: UTF-8 byte ranges into [`Self::text`] and their faces, drawn with the
    /// theme's syntax colors. Sorted; where ranges overlap the later one wins. Ranges off a
    /// char boundary or past the end are clamped, never trusted.
    pub runs: Vec<(std::ops::Range<usize>, DisplayFace)>,
    /// Changed words of an added or removed line (intraline diff): UTF-8 byte ranges into
    /// [`Self::text`], drawn on a brighter green or red box over the line's wash.
    pub emphasis: Vec<std::ops::Range<usize>>,
}

/// One hunk of the selected file's diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitDiffHunkView {
    /// Index of the hunk in the file diff, as stage and discard commands name it. In a
    /// multi-file diff (a commit or a review) hunks are numbered across files, so every
    /// index on screen is unique.
    pub index: usize,
    /// The file the hunk belongs to, in multi-file diffs. A file banner opens the diff
    /// wherever it changes from one hunk to the next; `None` draws no banner.
    pub file_path: Option<String>,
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

/// Which reviews the Reviews tab lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitReviewFilter {
    /// Every open review.
    #[default]
    All,
    /// Reviews the signed-in user opened.
    Mine,
    /// Reviews that ask the signed-in user for a review.
    ToReview,
    /// Reviews whose CI failed.
    CiFailed,
}

impl GitReviewFilter {
    /// Every filter in display order.
    pub const ALL: [Self; 4] = [Self::All, Self::Mine, Self::ToReview, Self::CiFailed];

    /// The filter pill's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Mine => "Mine",
            Self::ToReview => "To Review",
            Self::CiFailed => "CI Failed",
        }
    }

    /// The filter after (`step` 1) or before (`step` -1) this one, wrapping around.
    #[must_use]
    pub fn cycle(self, step: i32) -> Self {
        let n = Self::ALL.len() as i32;
        let at = Self::ALL.iter().position(|f| *f == self).unwrap_or(0) as i32;
        Self::ALL[(at + step).rem_euclid(n) as usize]
    }

    /// Whether `review` passes the filter.
    #[must_use]
    pub fn matches(self, review: &GitReviewSummaryView) -> bool {
        match self {
            Self::All => true,
            Self::Mine => review.is_mine,
            Self::ToReview => review.review_requested,
            Self::CiFailed => review.ci_failed(),
        }
    }
}

/// One pull request or merge request in the Reviews list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitReviewSummaryView {
    /// The PR number (GitHub, Gitea) or MR IID (GitLab).
    pub number: u64,
    pub title: String,
    /// The author's login, without `@`.
    pub author: String,
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    /// `approved`, `changes_requested`, `review_required`, or empty.
    pub review_decision: String,
    /// The CI rollup: `pass`, `fail`, `pending`, or empty when there are no checks.
    pub checks: String,
    pub comments_count: usize,
    /// Lines added and deleted; 0 where the forge does not say.
    pub additions: usize,
    pub deletions: usize,
    /// When it last changed, as the host words it (`2 hours ago` or an ISO timestamp).
    pub updated_at: String,
    /// Opened by the signed-in user.
    pub is_mine: bool,
    /// The signed-in user is asked to review it.
    pub review_requested: bool,
}

impl GitReviewSummaryView {
    /// The review was approved.
    #[must_use]
    pub fn approved(&self) -> bool {
        self.review_decision.eq_ignore_ascii_case("approved")
    }

    /// A reviewer asked for changes.
    #[must_use]
    pub fn changes_requested(&self) -> bool {
        self.review_decision
            .eq_ignore_ascii_case("changes_requested")
    }

    /// At least one CI check failed.
    #[must_use]
    pub fn ci_failed(&self) -> bool {
        matches!(
            self.checks.trim().to_ascii_lowercase().as_str(),
            "fail" | "failure" | "failed" | "error"
        )
    }

    /// CI is still running.
    #[must_use]
    pub fn ci_pending(&self) -> bool {
        matches!(
            self.checks.trim().to_ascii_lowercase().as_str(),
            "pending" | "running" | "queued" | "in_progress"
        )
    }

    /// Every CI check passed.
    #[must_use]
    pub fn ci_passed(&self) -> bool {
        matches!(
            self.checks.trim().to_ascii_lowercase().as_str(),
            "pass" | "success" | "passed"
        )
    }
}

/// One CI check of a review.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitReviewCheckView {
    pub name: String,
    /// Lowercase run state: `queued`, `in_progress`, `completed`, `pending`, ...
    pub status: String,
    /// Lowercase outcome: `success`, `failure`, `skipped`, ..., or empty while running.
    pub conclusion: String,
}

/// How a CI check ended, for its pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GitCheckOutcome {
    Passed,
    Failed,
    Running,
    Skipped,
}

impl GitReviewCheckView {
    /// How the check ended, or [`GitCheckOutcome::Running`] while it has no conclusion.
    #[must_use]
    pub fn outcome(&self) -> GitCheckOutcome {
        match self.conclusion.trim().to_ascii_lowercase().as_str() {
            "success" | "pass" | "passed" => GitCheckOutcome::Passed,
            "skipped" | "neutral" | "stale" => GitCheckOutcome::Skipped,
            "failure" | "fail" | "failed" | "error" | "cancelled" | "canceled" | "timed_out"
            | "action_required" | "startup_failure" => GitCheckOutcome::Failed,
            _ => GitCheckOutcome::Running,
        }
    }
}

/// A conversation or inline review comment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitReviewCommentView {
    pub author: String,
    /// The comment as Markdown source.
    pub body: String,
    pub created_at: String,
    /// Where an inline comment sits, e.g. `src/main.rs:42`.
    pub location: Option<String>,
}

/// The selected review's description, checks, and comments. The host fills
/// [`GitWorkbenchView::diff_hunks`] with its changed files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitReviewDetailView {
    /// The review this detail belongs to; it shows only while that review is selected.
    pub number: u64,
    /// The description, as Markdown source.
    pub body: String,
    pub checks: Vec<GitReviewCheckView>,
    /// Conversation and inline comments, oldest first.
    pub comments: Vec<GitReviewCommentView>,
    /// Changed files.
    pub files_count: usize,
}

/// The new pull/merge request composer, open over the workbench.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitCreateReviewComposer {
    pub title: String,
    pub body: String,
    /// The branch to merge into, e.g. `main`.
    pub base: String,
    /// Open it as a draft.
    pub draft: bool,
    /// The field typing goes to: [`Self::FIELD_TITLE`], [`Self::FIELD_BASE`], or
    /// [`Self::FIELD_BODY`].
    pub focus_field: u8,
}

impl GitCreateReviewComposer {
    pub const FIELD_TITLE: u8 = 0;
    pub const FIELD_BASE: u8 = 1;
    pub const FIELD_BODY: u8 = 2;
    /// Fields in tab order.
    pub const FIELDS: u8 = 3;

    /// Whether Create may run: a title.
    #[must_use]
    pub fn can_submit(&self) -> bool {
        !self.title.trim().is_empty()
    }

    /// The text of the focused field.
    #[must_use]
    pub fn focused_text(&self) -> &str {
        match self.focus_field {
            Self::FIELD_BASE => &self.base,
            Self::FIELD_BODY => &self.body,
            _ => &self.title,
        }
    }
}

/// The review verdict composer, open over the workbench.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSubmitReviewComposer {
    /// The review being reviewed.
    pub number: u64,
    /// [`Self::APPROVE`], [`Self::REQUEST_CHANGES`], or [`Self::COMMENT`].
    pub verdict: String,
    pub body: String,
}

impl GitSubmitReviewComposer {
    pub const APPROVE: &'static str = "approve";
    pub const REQUEST_CHANGES: &'static str = "request_changes";
    pub const COMMENT: &'static str = "comment";
    /// Verdicts in display order with their labels.
    pub const VERDICTS: [(&'static str, &'static str); 3] = [
        (Self::APPROVE, "Approve"),
        (Self::REQUEST_CHANGES, "Request changes"),
        (Self::COMMENT, "Comment"),
    ];

    /// The verdict after (`step` 1) or before (`step` -1) the current one, wrapping around.
    #[must_use]
    pub fn cycle_verdict(&self, step: i32) -> &'static str {
        let n = Self::VERDICTS.len() as i32;
        let at = Self::VERDICTS
            .iter()
            .position(|(v, _)| *v == self.verdict)
            .unwrap_or(0) as i32;
        Self::VERDICTS[(at + step).rem_euclid(n) as usize].0
    }

    /// The label of the current verdict.
    #[must_use]
    pub fn verdict_label(&self) -> &'static str {
        Self::VERDICTS
            .iter()
            .find(|(v, _)| *v == self.verdict)
            .map_or("Comment", |(_, label)| label)
    }

    /// Whether Submit may run: approving needs no words, the other verdicts need a body.
    #[must_use]
    pub fn can_submit(&self) -> bool {
        self.verdict == Self::APPROVE || !self.body.trim().is_empty()
    }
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
    /// The forge and its CLI, e.g. `GitHub (gh)`, `GitLab (glab)`, `Gitea (tea)`.
    pub forge_label: String,
    /// What the forge calls its reviews: `Pull Requests`, `Merge Requests`, or `Reviews`.
    pub forge_review_noun: String,
    /// The forge CLI is installed and signed in, so reviews can be listed.
    pub forge_ready: bool,
    /// What is missing and how to fix it, e.g. `Install gh and run gh auth login`.
    pub forge_hint: String,
    pub review_filter: GitReviewFilter,
    /// Open reviews, newest first. The list shows those [`Self::review_filter`] passes.
    pub reviews: Vec<GitReviewSummaryView>,
    /// The selected review's description, checks, and comments, once loaded.
    pub review_detail: Option<GitReviewDetailView>,
    pub create_review: Option<GitCreateReviewComposer>,
    pub submit_review: Option<GitSubmitReviewComposer>,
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
            GitWorkbenchTab::Reviews => self.filtered_reviews().count(),
        }
    }

    /// The reviews the Reviews list shows, in order: those the filter passes.
    pub fn filtered_reviews(&self) -> impl Iterator<Item = &GitReviewSummaryView> {
        let filter = self.review_filter;
        self.reviews.iter().filter(move |r| filter.matches(r))
    }

    /// The selected review, on the Reviews tab.
    #[must_use]
    pub fn selected_review(&self) -> Option<&GitReviewSummaryView> {
        if self.tab != GitWorkbenchTab::Reviews {
            return None;
        }
        self.filtered_reviews().nth(self.selected_index)
    }

    /// The loaded detail of the selected review, if it is the one shown.
    #[must_use]
    pub fn selected_review_detail(&self) -> Option<&GitReviewDetailView> {
        let number = self.selected_review()?.number;
        self.review_detail.as_ref().filter(|d| d.number == number)
    }

    /// One review in the forge's words: `Pull Request`, `Merge Request`, or `Review`.
    #[must_use]
    pub fn review_noun_singular(&self) -> String {
        let noun = self.forge_review_noun.trim();
        if noun.is_empty() {
            return "Review".to_owned();
        }
        noun.strip_suffix('s').unwrap_or(noun).to_owned()
    }

    /// The Reviews tab's title: [`Self::forge_review_noun`], or `Reviews`.
    #[must_use]
    pub fn reviews_title(&self) -> &str {
        let noun = self.forge_review_noun.trim();
        if noun.is_empty() {
            GitWorkbenchTab::Reviews.label()
        } else {
            noun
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
    /// Show only the reviews this filter passes (the selection moves to the first row).
    SetReviewFilter(GitReviewFilter),
    /// Open the new pull/merge request composer for the current branch.
    OpenCreateReview,
    /// Replace the composer's title.
    CreateReviewTitle(String),
    /// Replace the composer's base branch.
    CreateReviewBase(String),
    /// Replace the composer's body.
    CreateReviewBody(String),
    CreateReviewToggleDraft,
    /// Move typing to a field ([`GitCreateReviewComposer::FIELD_TITLE`] and friends).
    CreateReviewFocus(u8),
    CreateReviewSubmit,
    CreateReviewCancel,
    /// Open the verdict composer for review `number`, with `verdict` preselected.
    OpenSubmitReview {
        number: u64,
        verdict: String,
    },
    /// Pick the verdict composer's verdict (`approve`, `request_changes`, `comment`).
    SubmitReviewVerdict(String),
    /// Replace the verdict composer's body.
    SubmitReviewBody(String),
    SubmitReviewSubmit,
    SubmitReviewCancel,
    /// Approve review `n` right away, with no comment.
    ApproveReview(u64),
    /// Check out review `n` locally.
    CheckoutReview(u64),
    /// Merge review `number`, squashing its commits when `squash`.
    MergeReview {
        number: u64,
        squash: bool,
    },
    /// List the forge's reviews again.
    RefreshReviews,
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
    /// The file on disk is hand-written: saving backs it up first.
    pub is_handwritten_source: bool,
    /// It was, when Settings opened. The words about it keep their place, so that nothing
    /// jumps under the pointer after the first change.
    pub was_handwritten: bool,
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
