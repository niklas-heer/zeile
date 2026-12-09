//! [`SimpleHost`]: a minimal [`EditorHost`] over a bare [`Workspace`], with no background
//! services. It backs the adapter's own headless tests and previews, and documents the
//! smallest correct host.

use std::collections::HashMap;

use zeile_core::{
    BufferId, BufferKind, CommandId, CommandOutcome, ImePreedit, KeyInput, Mode, ProjectionKind,
    SelectionRange, SelectionSet, Workspace,
};
use zeile_display::BufferDecorations;
use zeile_protocol::UiDocument;

use crate::host::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, SidebarPanel, UiCommand, UiOverlay,
    UiWaker,
};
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
            _ => {}
        }
        self.version += 1;
    }

    fn apply_scene(&mut self, _name: &str) {}
}
