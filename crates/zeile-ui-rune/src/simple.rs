//! [`SimpleHost`]: a minimal [`EditorHost`] over a bare [`Workspace`], with no background
//! services. It backs the adapter's own headless tests and previews, and documents the
//! smallest correct host.

use std::collections::HashMap;
use std::sync::Arc;

use zeile_core::{
    BufferId, BufferKind, ByteOffset, CommandId, CommandOutcome, ImePreedit, KeyInput, LineIdx,
    Mode, PaneId, ProjectionKind, SelectionRange, SelectionSet, Workspace,
};
use zeile_display::BufferDecorations;
use zeile_protocol::{
    EditorConfig, EditorLayout, FONT_FAMILY_AUTO, PopupData, SettingValue, StyleSheet, UiDocument,
    UiToast, render_config_mr,
};

use crate::agent_studio::{AgentStudioCmd, AgentStudioView};
use crate::host::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, GitCommitComposer,
    GitCreateReviewComposer, GitPromptKind, GitPromptState, GitSectionKind,
    GitSubmitReviewComposer, GitWorkbenchCmd, GitWorkbenchTab, GitWorkbenchView, PasteRequest,
    QuitConfirm, SettingsCmd, SettingsView, SidebarPanel, StartPage, StyleLayer, StyleOwner,
    StyleStack, SurfaceItem, UiCommand, UiOverlay, UiWaker, ViewPrefs,
};
use crate::live::{LIVE_KEYS, LiveCmd, LiveModuleLayout, LiveUi, StyleEdit};
use crate::terminal::{AgentFollowBanner, TerminalDrawer};
use crate::theme::ThemePalette;

/// Draws a popup in place of a plugin.
pub type PopupFn = Box<dyn Fn(&PopupData) -> Option<UiDocument>>;

/// A host that edits a workspace directly and records every [`UiCommand`].
#[derive(Default)]
pub struct SimpleHost {
    ws: Workspace,
    decorations: HashMap<BufferId, BufferDecorations>,
    panels: HashMap<BufferId, UiDocument>,
    source_panels: HashMap<(BufferId, String, String), UiDocument>,
    sidebar: Vec<SidebarPanel>,
    docks: Vec<SidebarPanel>,
    /// Docked panels the person closed, and the one to bring into view.
    closed: std::collections::BTreeSet<String>,
    panel_request: Option<String>,
    /// Live modules and the kept plugins they run in place of.
    stand_ins: std::collections::BTreeMap<String, String>,
    documents_read: std::cell::RefCell<std::collections::BTreeSet<String>>,
    canvas_export: Option<UiCommand>,
    overlay: Option<UiOverlay>,
    row_actions: Vec<String>,
    capability: Option<CapabilityPrompt>,
    conflict: Option<ConflictBanner>,
    quit_confirm: Option<QuitConfirm>,
    commands: Vec<UiCommand>,
    waker: Option<UiWaker>,
    version: u64,
    polled_version: u64,
    theme: ThemePalette,
    theme_name: String,
    zen: bool,
    minimal: bool,
    compact: bool,
    layout: EditorLayout,
    active_symbol: String,
    terminal: Option<TerminalDrawer>,
    agent: Option<AgentFollowBanner>,
    toasts: Vec<UiToast>,
    start: Option<StartPage>,
    prefs: ViewPrefs,
    branch: String,
    agent_running: bool,
    git: Option<GitWorkbenchView>,
    settings: Option<SettingsView>,
    agent_studio: Option<AgentStudioView>,
    surface_items: Vec<SurfaceItem>,
    status_replacement: Option<String>,
    toolbar_replacement: Option<String>,
    pane_replacement: Option<String>,
    live: Option<LiveUi>,
    style: Vec<StyleLayer>,
    /// What the person restyled, without a preview.
    person_style: StyleSheet,
    style_rev: u64,
    live_ask: bool,
    paste_request: Option<PasteRequest>,
    pastes: u64,
    pasted: Vec<PasteRequest>,
    typed: usize,
    live_layouts: Vec<(u64, Vec<LiveModuleLayout>)>,
    popups: HashMap<String, PopupFn>,
    popup_data: std::cell::RefCell<Vec<PopupData>>,
}

impl SimpleHost {
    #[must_use]
    pub fn new(ws: Workspace) -> Self {
        Self {
            ws,
            ..Self::default()
        }
    }

    /// Plugin contributions to the editor surfaces; bumps the version.
    pub fn set_surface_items(&mut self, items: Vec<SurfaceItem>) {
        self.surface_items = items;
        self.version += 1;
    }

    /// Draws popup `surface` with `draw` from now on.
    pub fn set_popup(&mut self, surface: &str, draw: PopupFn) {
        self.popups.insert(surface.into(), draw);
        self.version += 1;
    }

    /// What the UI asked to have drawn, oldest first.
    pub fn popup_data(&self) -> Vec<PopupData> {
        self.popup_data.borrow().clone()
    }

    /// The requests the UI answered, oldest first.
    pub fn pasted(&self) -> &[PasteRequest] {
        &self.pasted
    }

    /// Shows live sessions, or takes them off offer.
    pub fn set_live(&mut self, live: Option<LiveUi>) {
        self.live = live;
        self.version += 1;
    }

    /// Replaces the style layers under what the person restyles.
    pub fn set_style(&mut self, layers: Vec<StyleLayer>) {
        self.style = layers;
        self.style_rev += 1;
        self.version += 1;
    }

    /// Draws what the inspector asks for, as the person's layer on top.
    fn edit_style(&mut self, edit: &StyleEdit) {
        let shown = edit.apply(&self.person_style);
        if edit.commits() {
            self.person_style = shown.clone();
        }
        self.style.retain(|l| !l.owner.is_person());
        if !shown.is_empty() {
            self.style.push(StyleLayer {
                owner: StyleOwner::Live(StyleOwner::PERSON.to_owned()),
                sheet: std::sync::Arc::new(shown),
            });
        }
        self.style_rev += 1;
        self.version += 1;
    }

    /// How many keys the host was told about by [`EditorHost::typed`].
    pub fn typed_keys(&self) -> usize {
        self.typed
    }

    /// Asks the UI to open the Ask field, as the palette command does.
    pub fn request_live_ask(&mut self) {
        self.live_ask = true;
        self.version += 1;
    }

    /// Every layout the UI reported, with the id of its request.
    pub fn live_layouts(&self) -> &[(u64, Vec<LiveModuleLayout>)] {
        &self.live_layouts
    }

    /// Does to the view what a live manager would, without running anything.
    fn live_command(&mut self, cmd: &LiveCmd) {
        if let LiveCmd::Style(edit) = cmd {
            self.edit_style(edit);
        }
        if let LiveCmd::Unset(patch) = cmd {
            for layer in &mut self.style {
                if layer.owner == StyleOwner::Config {
                    Arc::make_mut(&mut layer.sheet).patch(patch);
                }
            }
            self.style_rev += 1;
        }
        let Some(live) = &mut self.live else {
            return;
        };
        match cmd {
            LiveCmd::Pause => live.paused = true,
            LiveCmd::Resume => live.paused = false,
            LiveCmd::Undo { to: None } => {
                live.changes.pop();
            }
            LiveCmd::Undo { to: Some(id) } => live.changes.retain(|c| c.id <= *id),
            LiveCmd::Keep { module } => live.changes.retain(|c| match module {
                Some(module) if module == LIVE_KEYS => !c.is_keys(),
                Some(module) => *module != c.module,
                None => c.of_module().is_none(),
            }),
            LiveCmd::End { .. } => {
                live.clients.clear();
                live.changes.clear();
                live.paused = false;
            }
            LiveCmd::Grant { .. } | LiveCmd::Deny { .. } => live.grant = None,
            LiveCmd::Stop { session } => live.clients.retain(|c| c.session != *session),
            LiveCmd::DismissNews { .. } => live.news = None,
            LiveCmd::EnterPrompt => {
                if let Some(ask) = self.capability.as_mut().and_then(|p| p.ask.as_mut()) {
                    ask.entered = true;
                }
            }
            LiveCmd::PutAside => {
                if let Some(prompt) = self.capability.take() {
                    live.permission = Some(crate::live::LivePermission {
                        module: prompt.plugin,
                        ..Default::default()
                    });
                }
            }
            LiveCmd::AskOf { provider } => {
                for agent in &mut live.ask_agents {
                    agent.next = agent.id == *provider;
                }
                let next = live.ask_agents.iter().find(|a| a.next);
                live.ask_to = next.map(|a| a.name.clone());
                live.ask_refusal = None;
            }
            LiveCmd::Ask(_)
            | LiveCmd::Answer { .. }
            | LiveCmd::Eval(_)
            | LiveCmd::Style(_)
            | LiveCmd::Unset(_)
            | LiveCmd::FindAgents
            | LiveCmd::Review { .. }
            | LiveCmd::Edit { .. } => {}
        }
    }

    pub fn set_pane_replacement(&mut self, plugin: &str) {
        self.pane_replacement = Some(plugin.into());
    }

    /// The plugins drawing the status line and the toolbar in place; bumps the version.
    pub fn set_chrome_replacements(&mut self, status: Option<&str>, toolbar: Option<&str>) {
        self.status_replacement = status.map(str::to_owned);
        self.toolbar_replacement = toolbar.map(str::to_owned);
        self.version += 1;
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

    pub fn set_source_panel(
        &mut self,
        buffer: BufferId,
        plugin: &str,
        id: &str,
        panel: UiDocument,
    ) {
        self.source_panels
            .insert((buffer, plugin.to_owned(), id.to_owned()), panel);
        self.version += 1;
    }

    pub fn set_panel_document(&mut self, buffer: BufferId, doc: UiDocument) {
        self.panels.insert(buffer, doc);
        self.version += 1;
    }

    pub fn set_canvas_export(&mut self, command: UiCommand) {
        self.canvas_export = Some(command);
        self.version += 1;
    }

    /// Asks for the panel of `plugin` to come into view, as the palette does.
    pub fn request_panel(&mut self, plugin: &str) {
        self.closed.remove(plugin);
        self.panel_request = Some(plugin.to_owned());
        self.version += 1;
    }

    fn open_dock(&self, name: &str) -> Option<&SidebarPanel> {
        let mut docks = self.docks.iter();
        docks.find(|p| p.plugin == name && !self.closed.contains(name))
    }

    /// Has live module `live` run in place of the kept plugin `plugin`.
    pub fn set_stand_in(&mut self, live: &str, plugin: &str) {
        self.stand_ins.insert(live.to_owned(), plugin.to_owned());
    }

    /// The docked panels whose documents the window read since the last call.
    pub fn take_documents_read(&self) -> Vec<String> {
        self.documents_read.take().into_iter().collect()
    }

    pub fn set_docks(&mut self, panels: Vec<SidebarPanel>) {
        self.docks = panels;
        self.version += 1;
    }
    pub fn set_sidebar(&mut self, panels: Vec<SidebarPanel>) {
        self.sidebar = panels;
        self.version += 1;
    }

    /// What the rows of the overlay run, for [`EditorHost::row_action`].
    pub fn set_row_actions(&mut self, actions: Vec<String>) {
        self.row_actions = actions;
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

    /// Turns compact chrome on or off.
    pub fn set_compact_chrome(&mut self, compact: bool) {
        self.compact = compact;
        self.version += 1;
    }

    /// Sets the window layout: bar positions and where the sidebar docks.
    pub fn set_layout(&mut self, layout: EditorLayout) {
        self.layout = layout;
        self.version += 1;
    }

    /// Sets the active symbol shown in the pane breadcrumb (or compact inline trail).
    pub fn set_active_symbol(&mut self, symbol: impl Into<String>) {
        self.active_symbol = symbol.into();
        self.version += 1;
    }

    pub fn set_quit_confirm(&mut self, asked: Option<QuitConfirm>) {
        self.quit_confirm = asked;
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

    /// Shows (or hides) the full-canvas Agent Studio.
    pub fn set_agent_studio(&mut self, view: Option<AgentStudioView>) {
        self.agent_studio = view;
        self.version += 1;
    }

    /// The Agent Studio as the last command left it.
    #[must_use]
    pub fn agent_studio_view(&self) -> Option<&AgentStudioView> {
        self.agent_studio.as_ref()
    }

    /// Opens (or with `None` closes) the Git Workbench.
    pub fn set_git_workbench(&mut self, view: Option<GitWorkbenchView>) {
        self.git = view;
        self.version += 1;
    }

    /// Opens (or with `None` closes) the Config Studio. Its typography drives the canvas,
    /// as a real host's config does.
    pub fn set_settings_view(&mut self, view: Option<SettingsView>) {
        self.settings = view;
        self.sync_prefs_from_settings();
        self.version += 1;
    }

    /// The editor preferences the canvas reads.
    #[must_use]
    pub fn view_prefs_ref(&self) -> &ViewPrefs {
        &self.prefs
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
        self.ws.place_cursor(offset);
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
        self.ws.extend_selection_to_offset(offset);
    }

    /// The canvas typography follows the open Config Studio's config.
    fn sync_prefs_from_settings(&mut self) {
        if let Some(v) = &self.settings {
            let mut prefs = ViewPrefs::from(&v.config);
            prefs.nerd_font_active = v.nerd_font_active;
            // `auto` takes whichever family the app resolved; a named family stays as set.
            if v.config
                .font_family
                .trim()
                .eq_ignore_ascii_case(FONT_FAMILY_AUTO)
                && !v.resolved_mono.is_empty()
            {
                prefs.mono_family = v.resolved_mono.clone();
            }
            self.prefs = prefs;
        }
    }

    /// A minimal Git Workbench: selection, focus, the composers and prompts, the review
    /// filter, and staging that moves files between sections. It runs no Git and talks to no
    /// forge.
    fn git_command(&mut self, cmd: GitWorkbenchCmd) {
        let Some(g) = &mut self.git else {
            return;
        };
        let last = g.list_len().saturating_sub(1);
        match cmd {
            GitWorkbenchCmd::Close => self.git = None,
            GitWorkbenchCmd::SwitchTab(tab) => {
                g.tab = tab;
                g.selected_index = 0;
            }
            GitWorkbenchCmd::SetFocus(focus) => g.focus = focus,
            GitWorkbenchCmd::SelectIndex(i) => g.selected_index = i.min(last),
            GitWorkbenchCmd::SelectHunk(i) => g.selected_hunk = i,
            GitWorkbenchCmd::Move(delta) => {
                let at = i64::try_from(g.selected_index).unwrap_or(0) + i64::from(delta);
                g.selected_index = usize::try_from(at.max(0)).unwrap_or(0).min(last);
            }
            GitWorkbenchCmd::ToggleHelp => g.show_help = !g.show_help,
            GitWorkbenchCmd::OpenCommitComposer => {
                g.composer = Some(GitCommitComposer {
                    staged_count: g.staged_count(),
                    ..GitCommitComposer::default()
                });
            }
            GitWorkbenchCmd::ComposerSubject(text) => {
                if let Some(c) = &mut g.composer {
                    c.subject = text;
                }
            }
            GitWorkbenchCmd::ComposerBody(text) => {
                if let Some(c) = &mut g.composer {
                    c.body = text;
                }
            }
            GitWorkbenchCmd::ComposerFocusBody(body) => {
                if let Some(c) = &mut g.composer {
                    c.focus_body = body;
                }
            }
            GitWorkbenchCmd::ToggleAmend => {
                if let Some(c) = &mut g.composer {
                    c.amend = !c.amend;
                }
            }
            GitWorkbenchCmd::CommitSubmit | GitWorkbenchCmd::CommitCancel => g.composer = None,
            GitWorkbenchCmd::OpenNewBranch | GitWorkbenchCmd::OpenStashPush => {
                g.prompt = Some(GitPromptState {
                    kind: if cmd == GitWorkbenchCmd::OpenNewBranch {
                        GitPromptKind::NewBranch
                    } else {
                        GitPromptKind::StashMessage
                    },
                    input: String::new(),
                });
            }
            GitWorkbenchCmd::RequestDiscard | GitWorkbenchCmd::RequestDiscardHunk(_) => {
                if let Some(item) = g.selected_status() {
                    g.prompt = Some(GitPromptState {
                        kind: GitPromptKind::ConfirmDiscard {
                            label: item.path.clone(),
                            is_hunk: matches!(cmd, GitWorkbenchCmd::RequestDiscardHunk(_)),
                        },
                        input: String::new(),
                    });
                }
            }
            GitWorkbenchCmd::PromptInput(text) => {
                if let Some(p) = &mut g.prompt {
                    p.input = text;
                }
            }
            GitWorkbenchCmd::PromptSubmit
            | GitWorkbenchCmd::PromptCancel
            | GitWorkbenchCmd::ConfirmDiscard => g.prompt = None,
            GitWorkbenchCmd::StageSelected | GitWorkbenchCmd::UnstageSelected => {
                let staged = cmd == GitWorkbenchCmd::StageSelected;
                if let Some(item) = g.status_items.get_mut(g.selected_index) {
                    item.section = if staged {
                        GitSectionKind::Staged
                    } else {
                        GitSectionKind::Unstaged
                    };
                }
            }
            GitWorkbenchCmd::StageAll | GitWorkbenchCmd::UnstageAll => {
                let staged = cmd == GitWorkbenchCmd::StageAll;
                for item in &mut g.status_items {
                    item.section = if staged {
                        GitSectionKind::Staged
                    } else {
                        GitSectionKind::Unstaged
                    };
                }
            }
            GitWorkbenchCmd::SetReviewFilter(filter) => {
                g.review_filter = filter;
                g.selected_index = 0;
            }
            GitWorkbenchCmd::OpenCreateReview => {
                g.create_review = Some(GitCreateReviewComposer::default());
            }
            GitWorkbenchCmd::CreateReviewTitle(text) => {
                if let Some(c) = &mut g.create_review {
                    c.title = text;
                }
            }
            GitWorkbenchCmd::CreateReviewBase(text) => {
                if let Some(c) = &mut g.create_review {
                    c.base = text;
                }
            }
            GitWorkbenchCmd::CreateReviewBody(text) => {
                if let Some(c) = &mut g.create_review {
                    c.body = text;
                }
            }
            GitWorkbenchCmd::CreateReviewToggleDraft => {
                if let Some(c) = &mut g.create_review {
                    c.draft = !c.draft;
                }
            }
            GitWorkbenchCmd::CreateReviewFocus(field) => {
                if let Some(c) = &mut g.create_review {
                    c.focus_field = field.min(GitCreateReviewComposer::FIELDS - 1);
                }
            }
            GitWorkbenchCmd::CreateReviewSubmit | GitWorkbenchCmd::CreateReviewCancel => {
                g.create_review = None;
            }
            GitWorkbenchCmd::OpenSubmitReview { number, verdict } => {
                g.submit_review = Some(GitSubmitReviewComposer {
                    number,
                    verdict,
                    body: String::new(),
                });
            }
            GitWorkbenchCmd::SubmitReviewVerdict(verdict) => {
                if let Some(c) = &mut g.submit_review {
                    c.verdict = verdict;
                }
            }
            GitWorkbenchCmd::SubmitReviewBody(text) => {
                if let Some(c) = &mut g.submit_review {
                    c.body = text;
                }
            }
            GitWorkbenchCmd::SubmitReviewSubmit | GitWorkbenchCmd::SubmitReviewCancel => {
                g.submit_review = None;
            }
            _ => {}
        }
    }

    /// A minimal Config Studio over an in-memory [`EditorConfig`].
    /// A minimal Agent Studio: the composer, menus, toggles, and thread selection. It runs
    /// no agent.
    fn agent_command(&mut self, cmd: AgentStudioCmd) {
        let Some(v) = &mut self.agent_studio else {
            return;
        };
        match cmd {
            AgentStudioCmd::Close => self.agent_studio = None,
            AgentStudioCmd::BeginField(field) => {
                v.field = Some(field);
                v.input.clear();
            }
            AgentStudioCmd::CancelField | AgentStudioCmd::SubmitField => v.field = None,
            AgentStudioCmd::EditField(input) => v.input = input,
            AgentStudioCmd::ComposerEdit(text) => v.composer.text = text,
            AgentStudioCmd::SendPrompt => v.composer.text.clear(),
            AgentStudioCmd::CycleRuntimeMode => v.composer.runtime = v.composer.runtime.next(),
            AgentStudioCmd::ToggleWorktree => v.composer.worktree = !v.composer.worktree,
            AgentStudioCmd::ToggleFollow => v.follow_enabled = !v.follow_enabled,
            AgentStudioCmd::ToggleProviders => v.show_providers = !v.show_providers,
            AgentStudioCmd::ToggleProviderMenu => {
                v.provider_menu = !v.provider_menu;
                v.model_menu = false;
            }
            AgentStudioCmd::ToggleModelMenu => {
                v.model_menu = !v.model_menu;
                v.provider_menu = false;
            }
            AgentStudioCmd::CloseMenus => {
                v.provider_menu = false;
                v.model_menu = false;
            }
            AgentStudioCmd::SelectProvider(id) => {
                v.composer.provider_id = id;
                v.provider_menu = false;
            }
            AgentStudioCmd::FilterModels(q) => {
                v.catalog.query = q;
                v.catalog.index = 0;
            }
            AgentStudioCmd::MoveModel(step) => {
                v.catalog.index = v
                    .catalog
                    .index
                    .saturating_add_signed(step as isize)
                    .min(v.model_choices().len().saturating_sub(1));
            }
            AgentStudioCmd::SelectModel(model) => {
                v.composer.model = model;
                v.model_menu = false;
            }
            AgentStudioCmd::SelectThread(id) => {
                for r in v.projects.iter_mut().flat_map(|p| p.threads.iter_mut()) {
                    r.selected = r.id == id;
                }
            }
            AgentStudioCmd::Approve | AgentStudioCmd::Deny => {
                if let Some(t) = &mut v.thread {
                    t.pending_approval = None;
                }
            }
            _ => {}
        }
    }

    fn settings_command(&mut self, cmd: SettingsCmd) {
        let Some(v) = &mut self.settings else {
            return;
        };
        match cmd {
            SettingsCmd::Close => {
                self.settings = None;
                return;
            }
            SettingsCmd::SetTab(tab) => {
                v.tab = tab;
                v.focused_setting_id = None;
            }
            SettingsCmd::QueryInput(query) => {
                v.query = query;
                v.focused_setting_id = None;
            }
            SettingsCmd::Toggle(id) => {
                let _ = v.config.toggle_setting(&id);
            }
            SettingsCmd::Step { id, delta } => {
                if let Some(SettingValue::Int(n)) = v.config.setting_value(&id) {
                    let _ = v.config.apply_setting(&id, &SettingValue::Int(n + delta));
                }
            }
            SettingsCmd::SetString { id, value } => {
                let _ = v.config.apply_setting(&id, &SettingValue::Str(value));
            }
            SettingsCmd::BeginTextEdit(id) => {
                v.text_draft = match v.config.setting_value(&id) {
                    Some(SettingValue::Str(s)) => s,
                    _ => String::new(),
                };
                v.editing_text_id = Some(id);
            }
            SettingsCmd::TextDraftInput(text) => v.text_draft = text,
            SettingsCmd::CommitTextEdit => {
                if let Some(id) = v.editing_text_id.take() {
                    let draft = std::mem::take(&mut v.text_draft);
                    let _ = v.config.apply_setting(&id, &SettingValue::Str(draft));
                }
            }
            SettingsCmd::CancelTextEdit => {
                v.editing_text_id = None;
                v.text_draft.clear();
            }
            SettingsCmd::FocusSetting(id) => v.focused_setting_id = id,
            SettingsCmd::ResetDefaults => v.config = EditorConfig::default(),
            SettingsCmd::OpenThemePicker | SettingsCmd::OpenConfigSource => {}
        }
        v.rendered_mr = render_config_mr(&v.config);
        self.sync_prefs_from_settings();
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
    fn style(&self) -> StyleStack<'_> {
        StyleStack {
            rev: self.style_rev,
            layers: &self.style,
        }
    }

    fn draws_popup(&self, surface: &str) -> bool {
        self.popups.contains_key(surface)
    }

    fn draw_popup(&self, data: &PopupData) -> Option<std::rc::Rc<UiDocument>> {
        self.popup_data.borrow_mut().push(data.clone());
        self.popups.get(&data.surface)?(data).map(std::rc::Rc::new)
    }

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
            compact_chrome: self.compact,
            layout: {
                let mut layout = self.layout.clone();
                layout.panels.retain(|name, _| !self.closed.contains(name));
                layout
            },
            zen_width: 760.0,
            terminal_visible: self.terminal.as_ref().is_some_and(|t| t.visible),
            agent_following: self.agent.as_ref().is_some_and(|a| a.active),
            branch: self.branch.clone(),
            agent_running: self.agent_running,
            active_symbol: self.active_symbol.clone(),
            status_replacement: self.status_replacement.clone(),
            toolbar_replacement: self.toolbar_replacement.clone(),
            tabs_replacement: self.pane_replacement.clone(),
            breadcrumb_replacement: self.pane_replacement.clone(),
            ..ChromeInfo::default()
        }
    }

    fn theme(&self) -> ThemePalette {
        self.theme
    }

    fn overlay(&self) -> Option<&UiOverlay> {
        self.overlay.as_ref()
    }

    fn row_action(&self, index: usize) -> String {
        self.row_actions.get(index).cloned().unwrap_or_default()
    }

    fn canvas_export(&self, _plugin: &str) -> Option<UiCommand> {
        self.canvas_export.clone()
    }

    fn dock_panel(&self, name: &str) -> Option<SidebarPanel> {
        self.documents_read.borrow_mut().insert(name.to_owned());
        self.open_dock(name).cloned()
    }
    fn dock_title(&self, name: &str) -> Option<String> {
        self.open_dock(name).map(|panel| panel.title.clone())
    }
    fn stands_in_for(&self, live: &str) -> Option<&str> {
        self.stand_ins.get(live).map(String::as_str)
    }
    fn panel_closed(&self, name: &str) -> bool {
        self.closed.contains(name)
    }
    fn take_panel_request(&mut self) -> Option<String> {
        self.panel_request.take()
    }
    fn sidebar(&self) -> &[SidebarPanel] {
        &self.sidebar
    }

    fn source_panel(&self, buffer: BufferId, plugin: &str, id: &str) -> Option<&UiDocument> {
        self.source_panels
            .get(&(buffer, plugin.to_owned(), id.to_owned()))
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

    fn surface_items(&self) -> &[SurfaceItem] {
        &self.surface_items
    }

    fn start_page(&self) -> Option<&StartPage> {
        self.start.as_ref()
    }

    fn view_prefs(&self) -> ViewPrefs {
        self.prefs.clone()
    }

    fn agent_studio(&self) -> Option<&AgentStudioView> {
        self.agent_studio.as_ref()
    }

    fn git_workbench(&self) -> Option<&GitWorkbenchView> {
        self.git.as_ref()
    }

    fn settings_view(&self) -> Option<&SettingsView> {
        self.settings.as_ref()
    }

    fn quit_confirm(&self) -> Option<&QuitConfirm> {
        self.quit_confirm.as_ref()
    }

    fn conflict(&self) -> Option<&ConflictBanner> {
        self.conflict.as_ref()
    }

    fn setup(&mut self, waker: UiWaker) {
        self.waker = Some(waker);
    }

    fn poll(&mut self, _now_secs: f64) -> bool {
        if self.polled_version != self.version {
            self.polled_version = self.version;
            true
        } else {
            false
        }
    }

    fn handle_key(&mut self, key: KeyInput) -> bool {
        let out = self.ws.handle_key(key);
        if let CommandOutcome::Host(req) = &out
            && matches!(req.command, CommandId::PasteAfter | CommandId::PasteBefore)
        {
            self.pastes += 1;
            self.paste_request = Some(PasteRequest {
                command: req.command.clone(),
                id: self.pastes,
                by_others: false,
                overtaken: false,
            });
        }
        self.version += 1;
        !matches!(out, CommandOutcome::Unhandled)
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
        match request {
            Some(request) => {
                self.pasted.push(request.clone());
                self.ws.paste_clipboard(request.command, text)
            }
            None => self.ws.paste_clipboard_at_caret(text),
        };
        self.version += 1;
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
        let free = self.capability.is_none();
        if free && self.ws.mode() == Mode::Insert && !text.is_empty() {
            self.ws
                .execute_command(CommandId::InsertText(text.to_owned()));
        } else if free && self.ws.mode() == Mode::CommandLine {
            for c in text.chars() {
                self.ws.handle_key(KeyInput::char(c));
            }
        }
        self.version += 1;
    }

    fn live(&self) -> Option<&LiveUi> {
        self.live.as_ref()
    }

    fn typed(&mut self) {
        self.typed += 1;
    }

    fn take_live_ask_request(&mut self) -> bool {
        std::mem::take(&mut self.live_ask)
    }

    fn live_layout(&mut self, id: u64, layout: Vec<LiveModuleLayout>) {
        self.live_layouts.push((id, layout));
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
            UiCommand::ClosePanel(plugin) => {
                self.closed.insert(plugin);
            }
            UiCommand::OpenPanel(plugin) => self.request_panel(&plugin),
            UiCommand::ToggleZen => self.zen = !self.zen,
            UiCommand::ToggleMinimal => self.minimal = !self.minimal,
            UiCommand::ToggleCompactChrome => self.compact = !self.compact,
            UiCommand::FilterThemes(filter) => {
                if let Some(UiOverlay::ThemePicker(p)) = &mut self.overlay {
                    p.set_filter(filter);
                }
            }
            UiCommand::OverlayClose | UiCommand::OverlayPick(_) => self.overlay = None,
            UiCommand::OverlaySelect(i) => {
                if let Some(UiOverlay::Picker(p)) = &mut self.overlay
                    && i < p.rows.len()
                {
                    p.selected = i;
                }
            }
            UiCommand::EnvironmentSelect(i) => {
                if let Some(UiOverlay::EnvironmentChooser(chooser)) = &mut self.overlay
                    && i < chooser.rows.len()
                {
                    chooser.selected = i;
                }
            }
            UiCommand::EnvironmentLaunch(_)
            | UiCommand::InstallGalleryProfile(_)
            | UiCommand::EnvironmentImportLaunch
            | UiCommand::EnvironmentImportSave
            | UiCommand::EnvironmentImportOpenRaw => self.overlay = None,
            UiCommand::CapabilityDecision { .. } => self.capability = None,
            UiCommand::QuitDecision { .. } => self.quit_confirm = None,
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
            UiCommand::SelectRange { pane, range } if range.is_empty() => {
                self.click(pane, range.head);
            }
            UiCommand::SelectRange { pane, range } => {
                self.ws.focus_pane(pane);
                self.ws.select_range(range);
            }
            UiCommand::ReplaceRange { pane, range, text } => {
                self.ws.focus_pane(pane);
                self.ws.replace_range(range, &text);
            }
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
            UiCommand::RunCommand(CommandId::OpenGitWorkbench) => {
                self.git.get_or_insert_with(GitWorkbenchView::default);
            }
            UiCommand::RunCommand(CommandId::OpenReviews) => {
                let g = self.git.get_or_insert_with(GitWorkbenchView::default);
                g.tab = GitWorkbenchTab::Reviews;
                g.selected_index = 0;
            }
            UiCommand::RunCommand(CommandId::OpenSettings) => {
                let config = EditorConfig::default();
                self.settings.get_or_insert_with(|| SettingsView {
                    rendered_mr: render_config_mr(&config),
                    config,
                    ..SettingsView::default()
                });
                self.sync_prefs_from_settings();
            }
            UiCommand::RunCommand(CommandId::ToggleLigatures) => {
                self.prefs.ligatures = !self.prefs.ligatures;
            }
            UiCommand::RunCommand(CommandId::ToggleNerdFont) => {
                self.prefs.nerd_font = !self.prefs.nerd_font;
            }
            UiCommand::RunCommand(CommandId::IncreaseFontSize) => {
                self.prefs.font_size = (self.prefs.code_font_size() + 1.0).min(28.0);
            }
            UiCommand::RunCommand(CommandId::DecreaseFontSize) => {
                self.prefs.font_size = (self.prefs.code_font_size() - 1.0).max(10.0);
            }
            UiCommand::RunCommand(CommandId::ResetFontSize) => {
                self.prefs.font_size = ViewPrefs::default().font_size;
            }
            UiCommand::RunCommand(cmd) => {
                let _ = self.ws.execute_command(cmd);
            }
            UiCommand::Git(cmd) => self.git_command(cmd),
            UiCommand::Agent(cmd) => self.agent_command(cmd),
            UiCommand::Live(cmd) => self.live_command(&cmd),
            UiCommand::PauseOverrides => {
                if let Some(live) = &mut self.live {
                    live.paused = !live.paused;
                }
            }
            UiCommand::ToggleAgentMode => {
                self.agent_studio = match self.agent_studio.take() {
                    Some(_) => None,
                    None => Some(AgentStudioView::default()),
                };
            }
            UiCommand::Settings(cmd) => self.settings_command(cmd),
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
