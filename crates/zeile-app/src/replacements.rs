//! Plugin panels in place of editor-owned surfaces (`EditorConfig.replacements`).
//!
//! `replacements: ["start": "dashboard", "git": "mygit"]` in `config.mr` makes the entry
//! points of the Start Page and the Git Workbench show the named plugin's `view` panel in
//! the sidebar slot instead; a panel with `layout: "canvas"` fills the editor like the
//! surface it stands in for.
//!
//! The built-in surface still opens whenever the replacement cannot: the plugin is not
//! loaded, waits for capability approval, failed to load, or fails to render, or a trusted
//! prompt is on screen. The Agent Studio is never replaced while an agent waits for an
//! approval. A replacement only decides which view a user entry point shows: capability
//! approvals, the quit confirmation, the command palette, the plugin manager, and every
//! privileged action keep their own paths, and `Escape`, the toggle that opened a
//! replacement, or hiding the sidebar closes it again.
//!
//! Popups, such as the completion list, are drawn by a plugin in [`crate::popup`].

use zeile_core::{CommandId, KeyInput, LogicalKey, Severity};
use zeile_plugin_host::PluginStatus;

use crate::controller::{Controller, plugin_name};
use crate::shell::{FILES_PLUGIN, WRAPPED_PLUGIN};

/// An editor-owned surface a plugin panel may replace. Ids match
/// [`zeile_protocol::REPLACEABLE_SURFACES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    StartPage,
    GitWorkbench,
    AgentStudio,
    Settings,
    FilePicker,
    ProjectPicker,
    BufferPicker,
    GlobalSearch,
    ThemePicker,
    KeymapPicker,
    Outline,
    Diagnostics,
    FileTree,
    Wrapped,
    GitStatus,
    OrgMode,
    VaultGraph,
    AgentPanel,
    TerminalPanel,
    ForgeReviews,
    Editing,
    /// The status line, drawn in place from the plugin's `status` surface items.
    StatusLine,
    /// The command strip, drawn in place from the plugin's `toolbar` surface items.
    Toolbar,
    Tabs,
    Breadcrumb,
}

/// How the built-in surface is presented, which decides what a replacement closes on the
/// way in and whether `Escape` closes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presentation {
    /// Takes the place of the panes (Start Page, Git Workbench, Agent Studio, Settings).
    Page,
    /// A modal picker overlay.
    Picker,
    /// A sidebar plugin panel.
    Panel,
    /// Always-visible editor chrome the plugin's surface items fill in place.
    Chrome,
}

impl Surface {
    pub(crate) const ALL: [Self; 25] = [
        Self::StartPage,
        Self::GitWorkbench,
        Self::AgentStudio,
        Self::Settings,
        Self::FilePicker,
        Self::ProjectPicker,
        Self::BufferPicker,
        Self::GlobalSearch,
        Self::ThemePicker,
        Self::KeymapPicker,
        Self::Outline,
        Self::Diagnostics,
        Self::FileTree,
        Self::Wrapped,
        Self::GitStatus,
        Self::OrgMode,
        Self::VaultGraph,
        Self::AgentPanel,
        Self::TerminalPanel,
        Self::ForgeReviews,
        Self::Editing,
        Self::StatusLine,
        Self::Toolbar,
        Self::Tabs,
        Self::Breadcrumb,
    ];

    /// The key `EditorConfig.replacements` names this surface by.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::StartPage => "start",
            Self::GitWorkbench => "git",
            Self::AgentStudio => "agent",
            Self::Settings => "settings",
            Self::FilePicker => "file_picker",
            Self::ProjectPicker => "project_picker",
            Self::BufferPicker => "buffer_picker",
            Self::GlobalSearch => "global_search",
            Self::ThemePicker => "theme_picker",
            Self::KeymapPicker => "keymap_picker",
            Self::Outline => "outline",
            Self::Diagnostics => "diagnostics",
            Self::FileTree => "file_tree",
            Self::Wrapped => "wrapped",
            Self::GitStatus => "git_status",
            Self::OrgMode => "org_mode",
            Self::VaultGraph => "vault_graph",
            Self::AgentPanel => "agent_studio",
            Self::TerminalPanel => "terminal_panel",
            Self::ForgeReviews => "forge_reviews",
            Self::Editing => "editing",
            Self::StatusLine => "status_line",
            Self::Toolbar => "toolbar",
            Self::Tabs => "tabs",
            Self::Breadcrumb => "breadcrumb",
        }
    }

    /// The built-in plugin whose sidebar panel this surface is, if it is one.
    pub(crate) const fn builtin_plugin(self) -> Option<&'static str> {
        match self {
            Self::StartPage => Some("zeile_start"),
            Self::FilePicker => Some("zeile_files"),
            Self::GlobalSearch => Some("zeile_search"),
            Self::ThemePicker => Some("zeile_themes"),
            Self::KeymapPicker => Some("zeile_keymaps"),
            Self::ProjectPicker => Some("projects"),
            Self::BufferPicker => Some("buffers"),
            Self::GitStatus
            | Self::OrgMode
            | Self::VaultGraph
            | Self::AgentPanel
            | Self::TerminalPanel
            | Self::ForgeReviews
            | Self::Editing => Some(self.id()),
            Self::Outline => Some("outline"),
            Self::Diagnostics => Some("diagnostics"),
            Self::FileTree => Some(FILES_PLUGIN),
            Self::Wrapped => Some(WRAPPED_PLUGIN),
            _ => None,
        }
    }

    /// The surface the built-in plugin `name` is the panel of.
    pub(crate) fn for_plugin(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.builtin_plugin() == Some(name))
    }

    /// Whether this surface is chrome a plugin fills in place rather than a view it opens.
    pub(crate) const fn is_chrome(self) -> bool {
        matches!(self.presentation(), Presentation::Chrome)
    }

    /// The surface item slot whose items fill this chrome in place.
    pub(crate) const fn chrome_slot(self) -> Option<&'static str> {
        match self {
            Self::StatusLine => Some("status"),
            Self::Toolbar => Some("toolbar"),
            Self::Tabs => Some("tab"),
            Self::Breadcrumb => Some("breadcrumb"),
            _ => None,
        }
    }

    /// The chrome surface an inspect-mode layout region names.
    pub(crate) fn for_region(target: &str) -> Option<Self> {
        match target {
            "status" | "status_line" => Some(Self::StatusLine),
            "toolbar" => Some(Self::Toolbar),
            "pane-header" => Some(Self::Tabs),
            _ => None,
        }
    }

    const fn presentation(self) -> Presentation {
        match self {
            Self::StartPage | Self::GitWorkbench | Self::AgentStudio | Self::Settings => {
                Presentation::Page
            }
            Self::FilePicker
            | Self::BufferPicker
            | Self::GlobalSearch
            | Self::ThemePicker
            | Self::KeymapPicker => Presentation::Picker,
            Self::ProjectPicker | Self::Outline | Self::Diagnostics | Self::FileTree => {
                Presentation::Panel
            }
            // Wrapped is a canvas over the panes, but its built-in closes only by toggling.
            Self::Wrapped
            | Self::GitStatus
            | Self::OrgMode
            | Self::VaultGraph
            | Self::AgentPanel
            | Self::TerminalPanel
            | Self::ForgeReviews
            | Self::Editing => Presentation::Panel,
            Self::StatusLine | Self::Toolbar | Self::Tabs | Self::Breadcrumb => {
                Presentation::Chrome
            }
        }
    }
}

/// A choice in the host-owned tool picker. Resolve the name against the same
/// approved source when the user confirms, even if a reload arrived meanwhile.
#[derive(Clone, Debug)]
pub(crate) struct ToolChoice {
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) current: bool,
    plugin: Option<(String, String)>,
}

impl Surface {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::StartPage => "Start Page",
            Self::GitWorkbench => "Git Workbench",
            Self::AgentStudio => "Agent Studio",
            Self::Settings => "Settings",
            Self::FilePicker => "File picker",
            Self::ProjectPicker => "Project picker",
            Self::BufferPicker => "Buffer switcher",
            Self::GlobalSearch => "Global search",
            Self::ThemePicker => "Theme picker",
            Self::KeymapPicker => "Keymap picker",
            Self::Outline => "Outline",
            Self::Diagnostics => "Diagnostics",
            Self::FileTree => "File tree",
            Self::Wrapped => "Wrapped",
            Self::GitStatus => "Git status",
            Self::OrgMode => "Org agenda",
            Self::VaultGraph => "Knowledge graph",
            Self::AgentPanel => "Agent threads panel",
            Self::TerminalPanel => "Terminal panel",
            Self::ForgeReviews => "Forge reviews",
            Self::Editing => "Editing tools",
            Self::StatusLine => "Status line",
            Self::Toolbar => "Toolbar",
            Self::Tabs => "Tab strip",
            Self::Breadcrumb => "Breadcrumb",
        }
    }
}

impl Controller {
    /// Puts the built-in `surface` back, as "Use default" in the tool picker does.
    pub(crate) fn restore_default_tool(&mut self, surface: Surface) {
        if self.configured_replacement(surface).is_none() {
            self.say_live_replaces(surface);
            return;
        }
        let choice = ToolChoice {
            label: "Use default".into(),
            detail: surface.label().into(),
            current: false,
            plugin: None,
        };
        self.apply_tool_choice(surface, self.config.generation(), &choice);
    }

    pub(crate) fn tool_choices(&self, surface: Surface) -> Vec<ToolChoice> {
        let current = self.configured_replacement(surface);
        let mut choices = vec![ToolChoice {
            label: "Use default".into(),
            detail: surface.label().into(),
            current: current.is_none(),
            plugin: None,
        }];
        for p in self.plugins.active_plugins() {
            if p.has_pending_reload()
                || (!p.builtin && p.source_path.is_none())
                || Some(p.name.as_str()) == surface.builtin_plugin()
            {
                continue;
            }
            let detail = if p.builtin {
                "Built-in plugin"
            } else if self.config.config().plugins.contains(&p.name) {
                "Installed"
            } else {
                "Also load at startup"
            };
            choices.push(ToolChoice {
                label: p.name.clone(),
                detail: detail.into(),
                current: current.as_ref() == Some(&p.name),
                plugin: Some((p.name.clone(), p.sha256.clone())),
            });
        }
        // Keep the current assignment first, followed by the default and the
        // user's plugins. Enter without moving is a no-op on a running tool.
        choices[1..].sort_by_key(|c| self.plugins.is_reserved_builtin(&c.label));
        choices.sort_by_key(|c| !c.current);
        choices
    }

    pub(crate) fn apply_tool_choice(
        &mut self,
        surface: Surface,
        generation: u64,
        choice: &ToolChoice,
    ) {
        if choice.current {
            return;
        }
        if self.config.generation() != generation
            || self.prompt.is_some()
            || self.quit_confirm.is_some()
        {
            self.status(
                Severity::Warning,
                "Settings changed. Choose the tool again.",
            );
            return;
        }
        let mut next = self.config.config().clone();
        let id = surface.id();
        let advice = if let Some((name, hash)) = &choice.plugin {
            let Some(p) = self
                .plugins
                .plugin(name)
                .filter(|p| p.is_runnable() && !p.has_pending_reload() && &p.sha256 == hash)
            else {
                self.status(Severity::Warning, "Plugin changed. Choose the tool again.");
                return;
            };
            let mut advice = format!("Add \"{id}\": \"{name}\" to replacements.");
            if !p.builtin && !next.plugins.contains(name) {
                next.plugins.push(name.clone());
                advice.push_str(&format!(" Include \"{name}\" in plugins."));
            }
            next.replacements.insert(id.into(), name.clone());
            advice
        } else {
            next.replacements.remove(id);
            format!("Remove \"{id}\" from replacements.")
        };
        if !self.can_update_generated_config() {
            self.toast("info", "Kept your config.mr", &advice);
            return;
        }
        if self.commit_config(&next) {
            let tool = surface.label();
            let message = match &choice.plugin {
                Some((name, _)) if surface.is_chrome() => format!("{name} now draws the {tool}"),
                Some((name, _)) => format!("{tool} now opens {name}"),
                None => format!("Restored the default for {tool}"),
            };
            self.status(Severity::Info, message);
            self.say_live_replaces(surface);
            self.refresh_inspector();
        }
    }

    /// Explains why a choice of tool does not show: a live session replaced it on top.
    fn say_live_replaces(&mut self, surface: Surface) {
        if let Some(live) = self.live_replacement(surface) {
            self.status(
                Severity::Info,
                format!(
                    "{live} stands in for the {} until you undo it or end its session",
                    surface.label()
                ),
            );
        }
    }
}

impl Controller {
    /// The plugin that stands in for `surface`: the latest live module, else the
    /// configured one.
    pub(crate) fn replacement_for(&self, surface: Surface) -> Option<String> {
        self.live_replacement(surface)
            .or_else(|| self.configured_replacement(surface))
    }

    /// The plugin configured to replace `surface`, unless it names the surface's own
    /// built-in plugin (which is no replacement at all).
    fn configured_replacement(&self, surface: Surface) -> Option<String> {
        let plugin = self.config.config().replacements.get(surface.id())?;
        (surface.builtin_plugin() != Some(plugin.as_str()) && !self.plugins.rests(plugin))
            .then(|| plugin.clone())
    }

    /// The plugin drawing `surface` in place now, for the status line and the toolbar.
    ///
    /// The built-in chrome comes back whenever the replacement cannot stand in: the plugin
    /// is not runnable or contributes nothing to the slot, or a trusted prompt (capability
    /// approval, quit confirmation) is on screen.
    pub(crate) fn chrome_replacement(&self, surface: Surface) -> Option<String> {
        let slot = surface.chrome_slot()?;
        if self.prompt.is_some() || self.quit_confirm.is_some() {
            return None;
        }
        if self.preview_chrome(slot).is_some() {
            return Some(crate::inspector::INSPECTOR.into());
        }
        let plugin = self.replacement_for(surface)?;
        self.plugins.plugin(&plugin).filter(|p| p.is_runnable())?;
        if self.is_live(&plugin) && self.live_ui().is_some_and(|ui| ui.grant.is_some()) {
            return None;
        }
        self.extensions
            .items
            .iter()
            .any(|i| i.plugin == plugin && i.slot == slot)
            .then_some(plugin)
    }

    /// Whether `surface`'s replacement panel is on screen now.
    pub(crate) fn replacement_shown(&self, surface: Surface) -> bool {
        !surface.is_chrome()
            && self.replacement_for(surface).is_some_and(|plugin| {
                !self.sidebar.is_empty() && self.sidebar_plugin.as_deref() == Some(plugin.as_str())
            })
    }

    /// Shows `surface`'s replacement panel. Returns false when no replacement is
    /// configured or it cannot be shown now; the caller then opens the built-in surface.
    pub(crate) fn open_replacement(&mut self, surface: Surface) -> bool {
        if surface.is_chrome() {
            return false;
        }
        let Some(plugin) = self.replacement_for(surface) else {
            return false;
        };
        if self.takes_no_keys(&plugin) {
            return false;
        }
        // Trusted prompts stay in charge, and agent approvals stay where they are answered.
        if self.prompt.is_some() || self.quit_confirm.is_some() {
            return false;
        }
        if matches!(surface, Surface::AgentStudio | Surface::AgentPanel)
            && self
                .agents
                .threads
                .iter()
                .any(|t| t.pending_approval.is_some())
        {
            return false;
        }
        let why_not = match self.plugins.plugin(&plugin) {
            None => Some("is not loaded"),
            Some(p) if p.is_runnable() => None,
            Some(p) if matches!(p.status, PluginStatus::PendingApproval(_)) => {
                Some("waits for approval")
            }
            Some(_) => Some("failed to load"),
        };
        if let Some(why_not) = why_not {
            self.status(
                Severity::Warning,
                format!(
                    "replacements: plugin `{plugin}` {why_not}; showing the built-in {}",
                    surface.id()
                ),
            );
            return false;
        }
        // `render_view` reports a failing view itself.
        let Some(view) = self.render_view(&plugin) else {
            return false;
        };
        match surface.presentation() {
            Presentation::Page => {
                self.close_overlay();
                self.close_start_page();
                self.close_git_workbench();
                self.close_settings();
                self.close_agent_studio();
                self.ws.keymap_mut().reset_pending();
            }
            Presentation::Picker => self.close_overlay(),
            Presentation::Panel | Presentation::Chrome => {}
        }
        if let Some(opened) = self.present_design(surface, &view, Some(&plugin)) {
            return opened;
        }
        if view.panel.layout == "picker" {
            return self.present_picker(&plugin, &view);
        }
        self.leave_zen_for_panel();
        self.set_sidebar_panel(&plugin, &view);
        self.bump();
        true
    }

    /// Hides `surface`'s replacement panel when it is on screen.
    pub(crate) fn close_replacement(&mut self, surface: Surface) -> bool {
        if !self.replacement_shown(surface) {
            return false;
        }
        self.sidebar.clear();
        self.sidebar_plugin = None;
        self.bump();
        true
    }

    /// Hides `surface`'s replacement when it is shown, otherwise shows it. Returns false
    /// when the caller should toggle the built-in surface instead.
    pub(crate) fn toggle_replacement(&mut self, surface: Surface) -> bool {
        !self.replacement_rests(surface)
            && (self.close_replacement(surface) || self.open_replacement(surface))
    }

    /// Whether the person switched off the plugin that stands in for `surface`, so that the
    /// built-in one opens.
    fn replacement_rests(&self, surface: Surface) -> bool {
        self.replacement_for(surface)
            .is_some_and(|plugin| self.takes_no_keys(&plugin))
    }

    /// Generated buffers and the sidebar share a user-selected entry point.
    pub(crate) fn show_replacement_for_plugin(&mut self, name: &str) -> bool {
        Surface::for_plugin(name).is_some_and(|s| {
            !self.replacement_rests(s) && (self.replacement_shown(s) || self.open_replacement(s))
        })
    }

    /// Entry check of `show_sidebar`: the panel of a replaced built-in plugin toggles its
    /// replacement instead.
    pub(crate) fn replace_sidebar_plugin(&mut self, name: &str) -> bool {
        Surface::for_plugin(name).is_some_and(|surface| self.toggle_replacement(surface))
    }

    /// Entry check of `handle_host`: "show panel" commands for a replaced built-in panel
    /// show (never hide) the replacement.
    pub(crate) fn replace_host_command(&mut self, command: &CommandId) -> bool {
        match command {
            CommandId::OpenPluginPanel(name) => {
                self.show_replacement_for_plugin(&plugin_name(name))
            }
            _ => false,
        }
    }

    /// A plain `Escape` at rest closes a replacement that stands in for a page or a picker,
    /// as it would close the built-in.
    pub(crate) fn replacement_escape(&mut self, key: KeyInput) -> bool {
        let plain = !(key.ctrl || key.alt || key.shift || key.super_key);
        if key.key != LogicalKey::Escape
            || !plain
            || self.sidebar.is_empty()
            || self.ws.keymap().is_pending()
            || self.ws.mode() != self.ws.resting_mode()
        {
            return false;
        }
        let surface = Surface::ALL.into_iter().find(|s| {
            matches!(s.presentation(), Presentation::Page | Presentation::Picker)
                && self.replacement_shown(*s)
        });
        surface.is_some_and(|s| self.close_replacement(s))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use zeile_core::{CommandId, HostRequest, KeyInput, LogicalKey, Revision};
    use zeile_protocol::REPLACEABLE_SURFACES;
    use zeile_ui_rune::{EditorHost, UiCommand};

    use super::Surface;
    use crate::controller::{Controller, ControllerOptions};
    use crate::test_dir;

    /// A replacement panel that asks for no capabilities and fills the editor.
    const DASHBOARD: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(
        title: "Dashboard",
        panel: editor.UiDocument(
            roots: [0],
            nodes: [editor.UiNode(id: "title", kind: editor.NodeKind::Header, text: "My dashboard")],
            layout: "canvas",
        ),
    )
}
"#;

    /// A replacement that needs a capability, so an update to it waits for approval.
    const NEEDS_APPROVAL: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.git_stage(a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "Git") }
"#;

    /// A controller whose `config.mr` sets `replacements`, with `plugins` loaded from the
    /// given sources.
    fn controller(name: &str, replacements: &str, plugins: &[(&str, &str)]) -> Controller {
        let dir = test_dir(name);
        let config = dir.join("config.mr");
        std::fs::write(
            &config,
            format!(
                "import editor\n\npub pure fn config() -> editor.EditorConfig {{\n    \
                 editor.EditorConfig(replacements: [{replacements}])\n}}\n"
            ),
        )
        .unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config),
            ..ControllerOptions::isolated(&dir)
        });
        assert_eq!(c.config.last_error(), None, "config.mr loads");
        for (plugin, source) in plugins {
            let path = write_plugin(&dir, plugin, source);
            c.plugins.load_from_file(plugin, &path).unwrap();
            // Every user plugin starts out waiting for approval; `pending_*` ones stay so.
            if !plugin.starts_with("pending") {
                c.plugins.approve_plugin(plugin).unwrap();
            }
        }
        c
    }

    fn write_plugin(dir: &Path, name: &str, source: &str) -> PathBuf {
        let path = dir.join(format!("{name}.mr"));
        std::fs::write(&path, source).unwrap();
        path
    }

    fn host(c: &mut Controller, command: CommandId) {
        let pane = c.ws.active_pane();
        let req = HostRequest {
            command,
            pane_id: pane.id,
            buffer_id: pane.buffer_id,
            revision: Revision(0),
            cursor: None,
        };
        c.handle_host(&req);
    }

    fn sidebar_plugin(c: &Controller) -> Option<&str> {
        c.sidebar().first().map(|p| p.plugin.as_str())
    }

    #[test]
    fn appearance_designs_resolve_only_known_roles_and_stable_ids() {
        use zeile_ui_rune::UiOverlay;
        let home = include_str!("../../../plugins/zeile_start.mr")
            .replace("Change the editor itself in one line.", "My home");
        let maps = include_str!("../../../plugins/zeile_keymaps.mr")
            .replace("HIDE_ACTIVE = false", "HIDE_ACTIVE = true");
        let bad = include_str!("../../../plugins/zeile_themes.mr")
            .replace("text_arg: item.id", "text_arg: \"unknown\"");
        let mut c = controller(
            "appearance-copies",
            r#""start": "home", "keymap_picker": "maps", "theme_picker": "bad""#,
            &[("home", &home), ("maps", &maps), ("bad", &bad)],
        );
        c.open_start_page();
        let doc = c.start_page().unwrap().design.as_ref().unwrap();
        assert_eq!(doc.nodes[doc.roots[0]].text, "My home");
        c.close_start_page();
        let mut view = c.builtin_design(Surface::StartPage).unwrap();
        let action = view
            .panel
            .nodes
            .iter_mut()
            .find(|n| n.id == "open")
            .unwrap()
            .action
            .as_mut()
            .unwrap();
        action.name = "run_command".into();
        assert!(!c.show_start_design(&view, false));
        assert!(c.start_page().is_none());
        let current = c.ws.keymap().preset();
        c.show_sidebar("maps");
        let Some(UiOverlay::KeymapPicker(p)) = c.overlay() else {
            panic!("missing picker")
        };
        assert_eq!(p.rows.len(), 5);
        assert!(p.rows.iter().all(|r| !r.active));
        let next = p.rows[0].label.clone();
        c.overlay_pick(0);
        assert_ne!(current, c.ws.keymap().preset());
        assert_eq!(next, c.ws.keymap().preset().label());
        c.open_theme_picker();
        assert!(
            matches!(c.overlay(),Some(UiOverlay::ThemePicker(p)) if p.rows.len()==c.themes.all().len())
        );
    }

    #[test]
    fn surface_ids_match_the_protocol() {
        let ids: Vec<&str> = Surface::ALL.iter().map(|s| s.id()).collect();
        assert_eq!(ids, REPLACEABLE_SURFACES);
    }

    #[test]
    fn all_public_tools_can_open_a_replacement_without_redirecting_trusted_ui() {
        for (name, _) in zeile_protocol::BUILTIN_PLUGINS {
            assert_eq!(
                Surface::for_plugin(name).is_some(),
                *name != "plugin_manager",
                "{name}"
            );
        }
        let mut c = controller(
            "replace-tools",
            r#""git_status": "dashboard", "org_mode": "dashboard", "vault_graph": "dashboard""#,
            &[("dashboard", DASHBOARD)],
        );
        let count = c.ws.layout().panes().len();
        c.open_plugin_buffer("git_status");
        assert_eq!(sidebar_plugin(&c), Some("dashboard"));
        c.toggle_plugin_buffer("git_status");
        assert_eq!(sidebar_plugin(&c), None);
        c.open_org_agenda();
        assert_eq!(sidebar_plugin(&c), Some("dashboard"));
        c.toggle_plugin_buffer("org_mode");
        c.toggle_vault_graph();
        assert_eq!(sidebar_plugin(&c), Some("dashboard"));
        assert_eq!(c.ws.layout().panes().len(), count);
        assert!(c.graph_pane().is_none());
    }

    #[test]
    fn the_start_page_opens_the_replacement_and_escape_closes_it() {
        let mut c = controller(
            "replace-start",
            r#""start": "dashboard""#,
            &[("dashboard", DASHBOARD)],
        );
        c.open_start_page();
        assert!(c.start.is_none(), "the built-in start page stays closed");
        assert_eq!(sidebar_plugin(&c), Some("dashboard"));

        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert_eq!(sidebar_plugin(&c), None, "Escape closes the replacement");

        // The command toggles it like the built-in.
        host(&mut c, CommandId::OpenStartPage);
        assert_eq!(sidebar_plugin(&c), Some("dashboard"));
        host(&mut c, CommandId::OpenStartPage);
        assert_eq!(sidebar_plugin(&c), None);
        assert!(c.start.is_none());
    }

    #[test]
    fn a_page_replacement_closes_the_other_pages() {
        let mut c = controller("replace-git", r#""git": "mygit""#, &[("mygit", DASHBOARD)]);
        c.open_settings(None);
        assert!(c.config_studio.view.is_some());
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git.view.is_none(), "the built-in workbench stays closed");
        assert!(
            c.config_studio.view.is_none(),
            "the replacement takes the page"
        );
        assert_eq!(sidebar_plugin(&c), Some("mygit"));
        c.command(UiCommand::OpenProjects);
        assert_eq!(
            sidebar_plugin(&c),
            Some("projects"),
            "other panels still open"
        );
    }

    #[test]
    fn missing_or_pending_plugins_fall_back_to_the_built_in() {
        let mut c = controller(
            "replace-fallback",
            r#""git": "pending_git", "settings": "missing""#,
            &[("pending_git", NEEDS_APPROVAL)],
        );
        assert!(
            !c.plugins.plugin("pending_git").unwrap().is_runnable(),
            "a new plugin with capabilities waits for approval"
        );
        host(&mut c, CommandId::OpenGitWorkbench);
        assert!(c.git.view.is_some(), "the built-in workbench opens");
        assert!(
            c.ws.status()
                .is_some_and(|m| m.text.contains("waits for approval")),
            "{:?}",
            c.ws.status()
        );
        host(&mut c, CommandId::OpenSettings);
        assert!(c.config_studio.view.is_some(), "the built-in settings open");
        assert_ne!(sidebar_plugin(&c), Some("missing"));
    }

    #[test]
    fn pickers_and_panels_open_their_replacements() {
        let mut c = controller(
            "replace-pickers",
            r#""file_picker": "finder", "outline": "symbols""#,
            &[
                ("finder", DASHBOARD),
                ("symbols", &DASHBOARD.replace("\"canvas\"", "\"sidebar\"")),
            ],
        );
        host(&mut c, CommandId::OpenFilePicker);
        assert!(c.overlay.is_none(), "the built-in picker stays closed");
        assert_eq!(sidebar_plugin(&c), Some("finder"));
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert_eq!(sidebar_plugin(&c), None);

        // "Show outline" shows, it never hides.
        host(&mut c, CommandId::OpenPluginPanel("outline".into()));
        host(&mut c, CommandId::OpenPluginPanel("outline".into()));
        assert_eq!(sidebar_plugin(&c), Some("symbols"));
        // Panels do not close on Escape, like the built-in outline.
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert_eq!(sidebar_plugin(&c), Some("symbols"));
        // Hiding the sidebar is the way out, and showing it again brings back the outline's
        // replacement.
        host(&mut c, CommandId::ToggleSidebar);
        assert_eq!(sidebar_plugin(&c), None);
        host(&mut c, CommandId::ToggleSidebar);
        assert_eq!(sidebar_plugin(&c), Some("symbols"));
    }

    #[test]
    fn trusted_prompts_and_unreplaced_surfaces_keep_their_paths() {
        let mut c = controller(
            "replace-scope",
            r#""start": "dashboard""#,
            &[("dashboard", DASHBOARD)],
        );
        host(&mut c, CommandId::OpenCommandPalette);
        assert!(c.overlay.is_some(), "the palette is never replaced");
        c.close_overlay();
        host(&mut c, CommandId::OpenPluginManager);
        assert_eq!(sidebar_plugin(&c), Some("plugin_manager"));

        // An approved plugin whose update needs more capabilities puts up the trusted
        // prompt; a replacement never covers it.
        let dir = test_dir("replace-scope-prompt");
        let path = write_plugin(&dir, "grow", DASHBOARD);
        c.plugins.load_from_file("grow", &path).unwrap();
        c.plugins.approve_plugin("grow").unwrap();
        write_plugin(&dir, "grow", NEEDS_APPROVAL);
        c.reload_plugins();
        assert!(c.capability_prompt().is_some(), "{:?}", c.ws.status());
        c.open_start_page();
        assert!(c.start.is_some(), "the built-in opens under the prompt");
        assert!(c.capability_prompt().is_some(), "the prompt stays");
    }

    fn chrome_plugins() -> [(&'static str, String); 2] {
        [
            ("bar", crate::templates::chrome_source("bar", "status")),
            ("tbar", crate::templates::chrome_source("tbar", "toolbar")),
        ]
    }

    fn inspector(c: &mut Controller, name: &str) {
        c.command(UiCommand::PluginAction {
            plugin: crate::inspector::INSPECTOR.into(),
            action: zeile_protocol::Action::new(name),
        });
    }

    #[test]
    fn chrome_templates_replace_the_status_line_and_toolbar_in_place_and_restore() {
        let [(bar, status), (tbar, toolbar)] = chrome_plugins();
        let mut c = controller(
            "replace-chrome",
            r#""status_line": "bar", "toolbar": "tbar""#,
            &[(bar, &status), (tbar, &toolbar)],
        );
        c.poll_extensions();
        let chrome = c.chrome();
        assert_eq!(chrome.status_replacement.as_deref(), Some("bar"));
        assert_eq!(chrome.toolbar_replacement.as_deref(), Some("tbar"));
        for (plugin, slot) in [("bar", "status"), ("tbar", "toolbar")] {
            assert!(
                c.surface_items()
                    .iter()
                    .any(|i| i.plugin == plugin && i.slot == slot && i.node.id == "position"),
                "{plugin} publishes its {slot} items"
            );
        }
        // Chrome is drawn in place: it never takes the sidebar or an entry point.
        assert!(!c.open_replacement(Surface::StatusLine));
        assert!(!c.replacement_shown(Surface::Toolbar));
        assert_eq!(sidebar_plugin(&c), None);

        // A toolbar item's action runs through the plugin's `update`.
        let panes = c.ws.layout().panes().len();
        c.command(UiCommand::PluginAction {
            plugin: "tbar".into(),
            action: zeile_protocol::Action::new("split"),
        });
        assert_eq!(
            c.ws.layout().panes().len(),
            panes + 1,
            "{:?}",
            c.ws.status()
        );

        // Inspecting the replaced line opens the replacement's own source.
        c.inspect_element("status", "status-bar");
        let (draft, _) = c.plugin_draft().expect("a draft opens");
        let text = c.text_doc(draft).unwrap().text().to_string();
        assert!(text.contains("slot: \"status\""), "{text}");

        // A right click on a plugin item reports the owner, not the bar.
        c.command(UiCommand::InspectPlugin {
            plugin: "tbar".into(),
            node: "position".into(),
        });
        let (draft, _) = c.plugin_draft().expect("toolbar source opens");
        assert_eq!(c.authoring.workshop.target(draft), Some(Surface::Toolbar));

        // The host-owned Default button restores the built-in line, and only that one.
        let path = c.config.path().unwrap().to_path_buf();
        std::fs::write(&path, zeile_protocol::render_config_mr(c.config.config())).unwrap();
        inspector(&mut c, "inspector:restore_tool:status_line");
        assert!(!c.config.config().replacements.contains_key("status_line"));
        assert_eq!(c.chrome().status_replacement, None);
        assert_eq!(c.chrome().toolbar_replacement.as_deref(), Some("tbar"));
        inspector(&mut c, "inspector:restore_tool:toolbar");
        assert_eq!(c.chrome().toolbar_replacement, None);
    }

    #[test]
    fn chrome_falls_back_to_the_built_in_when_the_replacement_cannot_stand_in() {
        let [(_, status), _] = chrome_plugins();
        let silent = DASHBOARD.replace("\"canvas\"", "\"sidebar\"");
        let mut c = controller(
            "replace-chrome-fallback",
            r#""status_line": "pending_bar", "toolbar": "silent""#,
            &[("pending_bar", &status), ("silent", &silent)],
        );
        c.poll_extensions();
        // Waiting for approval, and contributing nothing to the slot, both keep the default.
        assert_eq!(c.chrome().status_replacement, None);
        assert_eq!(c.chrome().toolbar_replacement, None);
    }

    #[test]
    fn inspecting_the_built_in_chrome_opens_a_working_template() {
        let mut c = controller("replace-chrome-inspect", ":", &[]);
        for (region, slot, surface) in [
            ("status", "status", Surface::StatusLine),
            ("toolbar", "toolbar", Surface::Toolbar),
            ("tabs", "tab", Surface::Tabs),
            ("breadcrumb", "breadcrumb", Surface::Breadcrumb),
        ] {
            c.inspect_element(region, "status-bar");
            let (draft, _) = c.plugin_draft().expect("a template opens");
            let text = c.text_doc(draft).unwrap().text().to_string();
            assert!(text.contains(&format!("slot: \"{slot}\"")), "{text}");
            assert_eq!(c.authoring.workshop.target(draft), Some(surface));
            zeile_protocol::compile_plugin(&text, false).expect("the template compiles");
        }
    }
}
