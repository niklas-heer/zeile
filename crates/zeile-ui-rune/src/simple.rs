//! [`SimpleHost`]: a minimal [`EditorHost`] over a bare [`Workspace`], with no background
//! services. It backs the adapter's own headless tests and previews, and documents the
//! smallest correct host.

use std::collections::HashMap;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, CommandOutcome, ImePreedit, KeyInput, LineIdx,
    Mode, PaneId, ProjectionKind, SelectionRange, SelectionSet, Workspace,
};
use zeile_display::BufferDecorations;
use zeile_protocol::{UiDocument, UiToast};

use crate::host::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, SidebarPanel, StartPage, UiCommand,
    UiOverlay, UiWaker, ViewPrefs,
};
use crate::terminal::{AgentFollowBanner, TerminalDrawer};
use crate::theme::ThemePalette;

/// A host that edits a workspace directly and records every [`UiCommand`].
#[derive(Default)]
pub struct SimpleHost {
    ws: Workspace,
    decorations: HashMap<BufferId, BufferDecorations>,
    panels: HashMap<BufferId, UiDocument>,
    sidebar: Vec<SidebarPanel>,
    overlay: Option<UiOverlay>,
    capability: Option<CapabilityPrompt>,
    conflict: Option<ConflictBanner>,
    commands: Vec<UiCommand>,
    waker: Option<UiWaker>,
    version: u64,
    theme: ThemePalette,
    theme_name: String,
    zen: bool,
    minimal: bool,
    terminal: Option<TerminalDrawer>,
    agent: Option<AgentFollowBanner>,
    toasts: Vec<UiToast>,
    start: Option<StartPage>,
    prefs: ViewPrefs,
    branch: String,
    agent_running: bool,
}

impl SimpleHost {
    #[must_use]
    pub fn new(ws: Workspace) -> Self {
        Self {
            ws,
            ..Self::default()
        }
    }

    /// The workspace, for setup; bumps the version.
    pub fn workspace_mut(&mut self) -> &mut Workspace {
        self.version += 1;
        &mut self.ws
    }

    pub fn set_decorations(&mut self, buffer: BufferId, decorations: BufferDecorations) {
        self.decorations.insert(buffer, decorations);
        self.version += 1;
    }

    /// Shows (or with `None` removes) the bottom terminal drawer.
    pub fn set_terminal(&mut self, drawer: Option<TerminalDrawer>) {
        self.terminal = drawer;
        self.version += 1;
    }

    /// The terminal drawer as the UI last edited it.
    #[must_use]
    pub fn terminal(&self) -> Option<&TerminalDrawer> {
        self.terminal.as_ref()
    }

    /// Shows (or with `None` hides) the agent-follow HUD.
    pub fn set_agent_follow(&mut self, banner: Option<AgentFollowBanner>) {
        self.agent = banner;
        self.version += 1;
    }

    pub fn set_panel_document(&mut self, buffer: BufferId, doc: UiDocument) {
        self.panels.insert(buffer, doc);
        self.version += 1;
    }

    pub fn set_sidebar(&mut self, panels: Vec<SidebarPanel>) {
        self.sidebar = panels;
        self.version += 1;
    }

    pub fn set_overlay(&mut self, overlay: Option<UiOverlay>) {
        self.overlay = overlay;
        self.version += 1;
    }

    pub fn set_capability_prompt(&mut self, prompt: Option<CapabilityPrompt>) {
        self.capability = prompt;
        self.version += 1;
    }

    /// Paints with `palette`, named `name` in the status bar.
    pub fn set_theme(&mut self, palette: ThemePalette, name: impl Into<String>) {
        self.theme = palette;
        self.theme_name = name.into();
        self.version += 1;
    }

    /// Turns zen mode and minimal chrome on or off.
    pub fn set_chrome_modes(&mut self, zen: bool, minimal: bool) {
        self.zen = zen;
        self.minimal = minimal;
        self.version += 1;
    }

    pub fn set_conflict(&mut self, conflict: Option<ConflictBanner>) {
        self.conflict = conflict;
        self.version += 1;
    }

    /// Every command the UI reported, in order.
    /// Replaces the frosted notifications.
    pub fn set_toasts(&mut self, toasts: Vec<UiToast>) {
        self.toasts = toasts;
        self.version += 1;
    }

    /// Shows (or with `None` hides) the start page.
    pub fn set_start_page(&mut self, start: Option<StartPage>) {
        self.start = start;
        self.version += 1;
    }

    /// Replaces the editor preferences the canvas reads.
    pub fn set_view_prefs(&mut self, prefs: ViewPrefs) {
        self.prefs = prefs;
        self.version += 1;
    }

    /// Sets the Git branch the command strip and status line show, and whether an agent runs.
    pub fn set_branch(&mut self, branch: impl Into<String>, agent_running: bool) {
        self.branch = branch.into();
        self.agent_running = agent_running;
        self.version += 1;
    }

    #[must_use]
    pub fn commands(&self) -> &[UiCommand] {
        &self.commands
    }

    /// True once the UI handed over its waker.
    #[must_use]
    pub fn has_waker(&self) -> bool {
        self.waker.is_some()
    }

    fn click(&mut self, pane: zeile_core::PaneId, offset: zeile_core::ByteOffset) {
        self.ws.focus_pane(pane);
        let insert = self.ws.mode() == Mode::Insert;
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let offset = text.snap(offset.min(zeile_core::ByteOffset(text.len_bytes())));
        let range = SelectionRange::point(offset);
        let range = if insert {
            range
        } else {
            range.min_width_1(text)
        };
        self.ws.set_selections(SelectionSet::from_range(range));
    }

    /// Selects the word (or the run of other non-space characters) around `offset`.
    fn select_word(&mut self, pane: PaneId, offset: ByteOffset) {
        self.click(pane, offset);
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let line = text.byte_to_line(offset);
        let start = text.line_start_byte(line);
        let content = text.slice_str(start, text.line_end_byte(line)).into_owned();
        let at = offset.0.saturating_sub(start.0).min(content.len());
        let class = |c: char| {
            if c.is_alphanumeric() || c == '_' {
                1
            } else if c.is_whitespace() {
                0
            } else {
                2
            }
        };
        let Some(here) = content[at..].chars().next().map(class) else {
            return;
        };
        let lo = content[..at]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| class(c) == here)
            .last()
            .map_or(at, |(i, _)| i);
        let hi = content[at..]
            .char_indices()
            .find(|&(_, c)| class(c) != here)
            .map_or(content.len(), |(i, _)| at + i);
        self.ws
            .set_selections(SelectionSet::from_range(SelectionRange::new(
                ByteOffset(start.0 + lo),
                ByteOffset(start.0 + hi),
            )));
    }

    /// Selects the whole line at `offset`, line break included.
    fn select_line(&mut self, pane: PaneId, offset: ByteOffset) {
        self.click(pane, offset);
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let line = text.byte_to_line(offset);
        let range = SelectionRange::new(
            text.line_start_byte(line),
            text.line_end_byte_with_newline(line),
        );
        self.ws.set_selections(SelectionSet::from_range(range));
    }

    /// Extends the primary selection's head to `offset`.
    fn drag_select(&mut self, pane: PaneId, offset: ByteOffset) {
        self.ws.focus_pane(pane);
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let head = text.snap(offset.min(ByteOffset(text.len_bytes())));
        let anchor = self
            .ws
            .pane(pane)
            .map_or(head, |p| p.selections.primary().anchor);
        self.ws
            .set_selections(SelectionSet::from_range(SelectionRange::new(anchor, head)));
    }

    /// Puts `pane`'s caret at the start of zero-based `line`.
    fn jump_to_line(&mut self, pane: PaneId, line: usize) {
        self.ws.focus_pane(pane);
        let Some(text) = self.ws.active_text() else {
            return;
        };
        let last = text.line_count().saturating_sub(1);
        let offset = text.line_start_byte(LineIdx(line.min(last)));
        self.click(pane, offset);
    }
}

impl EditorHost for SimpleHost {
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
            project: "preview".to_owned(),
            open_plugins: self
                .ws
                .buffers()
                .filter_map(|(_, b)| match b {
                    BufferKind::Generated(g) => Some(g.plugin_id().to_owned()),
                    _ => None,
                })
                .collect(),
            theme_name: if self.theme_name.is_empty() {
                "Zeile Dark".to_owned()
            } else {
                self.theme_name.clone()
            },
            zen_mode: self.zen,
            minimal_mode: self.minimal,
            zen_width: 760.0,
            terminal_visible: self.terminal.as_ref().is_some_and(|t| t.visible),
            agent_following: self.agent.as_ref().is_some_and(|a| a.active),
            branch: self.branch.clone(),
            agent_running: self.agent_running,
            ..ChromeInfo::default()
        }
    }

    fn theme(&self) -> ThemePalette {
        self.theme
    }

    fn overlay(&self) -> Option<&UiOverlay> {
        self.overlay.as_ref()
    }

    fn sidebar(&self) -> &[SidebarPanel] {
        &self.sidebar
    }

    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument> {
        self.panels.get(&buffer)
    }

    fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
        self.capability.as_ref()
    }

    fn terminal_drawer(&self) -> Option<&TerminalDrawer> {
        self.terminal.as_ref().filter(|t| t.visible)
    }

    fn agent_follow(&self) -> Option<&AgentFollowBanner> {
        self.agent.as_ref().filter(|a| a.active)
    }

    fn toasts(&self) -> &[UiToast] {
        &self.toasts
    }

    fn start_page(&self) -> Option<&StartPage> {
        self.start.as_ref()
    }

    fn view_prefs(&self) -> ViewPrefs {
        self.prefs
    }

    fn conflict(&self) -> Option<&ConflictBanner> {
        self.conflict.as_ref()
    }

    fn setup(&mut self, waker: UiWaker) {
        self.waker = Some(waker);
    }

    fn poll(&mut self, _now_secs: f64) -> bool {
        false
    }

    fn handle_key(&mut self, key: KeyInput) -> bool {
        let out = self.ws.handle_key(key);
        self.version += 1;
        !matches!(out, CommandOutcome::Unhandled)
    }

    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        self.ws
            .set_ime_preedit((!text.is_empty()).then(|| ImePreedit {
                text: text.to_owned(),
                cursor,
            }));
        self.version += 1;
    }

    fn ime_commit(&mut self, text: &str) {
        self.ws.set_ime_preedit(None);
        if self.ws.mode() == Mode::Insert && !text.is_empty() {
            self.ws
                .execute_command(CommandId::InsertText(text.to_owned()));
        }
        self.version += 1;
    }

    fn command(&mut self, command: UiCommand) {
        self.commands.push(command.clone());
        match command {
            UiCommand::FocusPane(p) => {
                self.ws.focus_pane(p);
            }
            UiCommand::Click { pane, offset } => self.click(pane, offset),
            UiCommand::SetProjection { pane, projection } => {
                if let Some(p) = self.ws.pane_mut(pane) {
                    p.projection = projection;
                }
            }
            UiCommand::ToggleProjection => {
                let pane = self.ws.active_pane_mut();
                pane.projection = match pane.projection {
                    ProjectionKind::MarkdownRich => ProjectionKind::RawSource,
                    _ => ProjectionKind::MarkdownRich,
                };
            }
            UiCommand::ToggleFold { pane, start_line } => {
                if let Some(p) = self.ws.pane_mut(pane) {
                    p.folds
                        .retain(|&(s, _)| s + 1 != start_line && s != start_line);
                }
            }
            UiCommand::ToggleZen => self.zen = !self.zen,
            UiCommand::ToggleMinimal => self.minimal = !self.minimal,
            UiCommand::OverlayClose | UiCommand::OverlayPick(_) => self.overlay = None,
            UiCommand::CapabilityDecision { .. } => self.capability = None,
            UiCommand::ConflictDecision { .. } => self.conflict = None,
            UiCommand::ToggleTerminal => {
                let t = self.terminal.get_or_insert_with(TerminalDrawer::default);
                t.visible = !t.visible;
                t.focused = t.visible;
            }
            UiCommand::FocusTerminal => {
                if let Some(t) = &mut self.terminal {
                    t.focused = t.visible;
                }
            }
            UiCommand::BlurTerminal => {
                if let Some(t) = &mut self.terminal {
                    t.focused = false;
                }
            }
            UiCommand::TerminalEdit(input) => {
                if let Some(t) = &mut self.terminal {
                    t.input = input;
                }
            }
            UiCommand::TerminalInput(_) => {
                if let Some(t) = &mut self.terminal {
                    t.input.clear();
                }
            }
            UiCommand::ToggleAgentFollow => {
                if let Some(a) = &mut self.agent {
                    a.active = !a.active;
                }
            }
            UiCommand::DoubleClickCell { pane, offset } => self.select_word(pane, offset),
            UiCommand::TripleClickLine { pane, offset } => self.select_line(pane, offset),
            UiCommand::DragSelectCell { pane, offset } => self.drag_select(pane, offset),
            UiCommand::ResizeSplit { pane, axis, delta } => {
                self.ws.layout_mut().resize(pane, axis, delta);
            }
            UiCommand::SwitchBuffer { pane, buffer } => {
                self.ws.focus_pane(pane);
                self.ws.show_buffer(buffer);
            }
            UiCommand::CloseBuffer(buffer) => {
                self.ws.close_buffer(buffer);
            }
            UiCommand::RunCommand(cmd) => {
                let _ = self.ws.execute_command(cmd);
            }
            UiCommand::RulerJump { pane, line } => self.jump_to_line(pane, line),
            UiCommand::DismissToast(i) => {
                if i < self.toasts.len() {
                    self.toasts.remove(i);
                }
            }
            UiCommand::CloseStartPage | UiCommand::OpenRecentProject(_) | UiCommand::NewNote => {
                self.start = None;
            }
            _ => {}
        }
        self.version += 1;
    }

    fn apply_scene(&mut self, _name: &str) {}
}
