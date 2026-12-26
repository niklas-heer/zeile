//! Closing docked plugin panels and opening them again.
//!
//! A closed panel is off this window only. The plugin stays installed, a live module keeps
//! running, and `config.mr` stays as it is, so nothing is lost and nothing has to be asked.

use zeile_core::Severity;
use zeile_protocol::PluginView;
use zeile_protocol::live::live_plugin_name;

use crate::controller::Controller;
use crate::live::{MAX_DOCKS, bare};

impl Controller {
    /// Whether the person closed the panel of `name`. A live change of a plugin they kept
    /// has the panel of that plugin.
    pub(crate) fn is_closed(&self, name: &str) -> bool {
        self.closed_panels.contains(self.panel_owner(name))
    }

    fn panel_owner<'a>(&'a self, name: &'a str) -> &'a str {
        self.plugins
            .kept_behind(name)
            .map_or(name, |kept| &kept.name)
    }

    /// `name`, or the live module that runs in place of this plugin.
    pub(crate) fn running_name(&self, name: &str) -> String {
        live_plugin_name(name)
            .filter(|_| self.plugins.rests(name))
            .unwrap_or_else(|| name.to_owned())
    }

    /// The plugins whose panels are open, in the sidebar or docked beside it.
    pub(crate) fn open_panels(&self) -> Vec<String> {
        let sidebar = self.sidebar.iter().map(|p| p.plugin.clone());
        let docked = self.shown_layout().panels.into_keys();
        sidebar
            .chain(docked.filter(|name| self.docked_view(name).is_some()))
            .collect()
    }

    /// What the panel of `name` shows and its title, while it is docked.
    pub(crate) fn docked_view<'a>(&'a self, name: &'a str) -> Option<(&'a PluginView, &'a str)> {
        let in_pane = |id| self.ws.panes().any(|p| p.buffer_id == id);
        if self.sidebar_plugin.as_deref() == Some(name)
            || self.is_closed(name)
            || !(self.config.config().layout.panels.contains_key(name) || self.live_docked(name))
            || self.plugin_buffer(name).is_some_and(in_pane)
        {
            return None;
        }
        // A live module that fails keeps its last view until it recovers or goes back.
        let p = self
            .plugins
            .plugin(name)
            .filter(|p| p.is_runnable() && (p.last_error.is_none() || p.live().is_some()))?;
        let view = p.view.as_ref()?;
        // What came from a live session goes on under the title it had there.
        let titled = p.live().is_some() || self.plugins.lockfile().is_kept(name);
        Some((view, if titled { &view.title } else { name }))
    }

    /// Takes the panel of `name` off the window.
    pub(crate) fn close_panel(&mut self, name: &str) {
        if !self.open_panels().iter().any(|open| open == name) {
            self.status(Severity::Warning, format!("No open panel is named {name}"));
            return;
        }
        if self.sidebar_plugin.as_deref() == Some(name) {
            self.sidebar.clear();
            self.sidebar_plugin = None;
        }
        let shown = bare(name).to_owned();
        if self.config.config().layout.panels.contains_key(name) || self.live_docked(name) {
            self.closed_panels.insert(self.panel_owner(name).to_owned());
        }
        let still = if self.is_live(name) {
            " It keeps running."
        } else {
            ""
        };
        self.status(
            Severity::Info,
            format!("Closed {shown}.{still} :panel {shown} opens it again."),
        );
        self.bump();
    }

    /// Shows the panel of `name`: in front where it docks, or in the sidebar if it has no
    /// edge of its own.
    pub(crate) fn open_panel(&mut self, name: &str) {
        let running = self.running_name(name);
        if self.docked_view(&running).is_some() {
            self.status(Severity::Info, format!("{} is open", bare(&running)));
            self.bring_forward(&running);
        } else {
            self.show_sidebar(name);
        }
    }

    fn bring_forward(&mut self, name: &str) {
        self.leave_zen_for_panel();
        self.panel_request = Some(name.to_owned());
        self.bump();
    }

    /// Puts the closed panel of `name` back where it docks. Returns `false` when it is not
    /// closed.
    pub(crate) fn open_closed_panel(&mut self, name: &str) -> bool {
        if !self.is_closed(name) {
            return false;
        }
        let name = &self.running_name(name);
        if self.say_live_held(name) {
            return true;
        }
        if self.shown_layout().panels.len() >= MAX_DOCKS {
            self.status(
                Severity::Warning,
                format!("The window docks {MAX_DOCKS} panels. Close one of them first."),
            );
            return true;
        }
        let owner = self.panel_owner(name).to_owned();
        self.closed_panels.remove(&owner);
        self.refresh_plugin_now(name);
        // The line that said how to open it is out of date.
        self.status(Severity::Info, format!("Opened {}", bare(name)));
        self.bring_forward(name);
        true
    }

    /// `:panel NAME` and `:panel close NAME`.
    pub(crate) fn panel_line(&mut self, arg: &str) {
        let (close, name) = match arg.split_once(' ') {
            Some(("close", name)) => (true, name.trim()),
            _ => (
                arg == "close" && self.plugins.plugin("close").is_none(),
                arg,
            ),
        };
        if !close {
            let live = live_plugin_name(name).filter(|live| self.is_closed(live));
            let name = live.unwrap_or_else(|| name.to_owned());
            self.open_panel(&name);
            return;
        }
        let open = self.open_panels();
        let named = |n: &&String| n.as_str() == name || bare(n) == name;
        match (open.iter().find(named), open.as_slice()) {
            (Some(plugin), _) => self.close_panel(&plugin.clone()),
            (None, [only]) if arg == "close" => self.close_panel(&only.clone()),
            (None, _) if arg == "close" => {
                self.status(Severity::Info, "Usage: :panel close NAME");
            }
            _ => self.close_panel(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::{KeyInput, LogicalKey};
    use zeile_ui_rune::{EditorHost, UiCommand, UiOverlay};

    use crate::controller::{Controller, ControllerOptions};

    fn controller(name: &str) -> Controller {
        let dir = crate::test_dir(name);
        let config = dir.join("config.mr");
        std::fs::write(
            &config,
            "import editor\n\npub pure fn config() -> editor.EditorConfig {\n    \
             editor.EditorConfig(layout: editor.EditorLayout(panels: [\n        \
             \"outline\": editor.SidebarSide::Right,\n        \
             \"diagnostics\": editor.SidebarSide::Right,\n    ]))\n}\n",
        )
        .unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config),
            ..ControllerOptions::isolated(&dir)
        });
        assert_eq!(c.config.last_error(), None);
        c.refresh_open_plugins();
        assert_eq!(c.open_panels(), ["diagnostics", "outline"]);
        c
    }

    fn status(c: &Controller) -> String {
        c.ws.status().map(|m| m.text.clone()).unwrap_or_default()
    }

    /// The rows of the command palette for `query`, and picks the first.
    fn pick(c: &mut Controller, query: &str) -> Vec<String> {
        c.command(UiCommand::OpenCommandPalette);
        for ch in query.chars() {
            c.handle_key(KeyInput::char(ch));
        }
        let Some(UiOverlay::Picker(p)) = c.overlay() else {
            panic!("the palette is open");
        };
        let rows = p.rows.iter().map(|r| r.label.clone()).collect();
        c.handle_key(KeyInput::new(LogicalKey::Enter));
        rows
    }

    #[test]
    fn the_palette_closes_a_panel_and_opens_it_again() {
        let mut c = controller("panels-palette");
        let before = c.config.config().clone();
        let rows = pick(&mut c, "close panel");
        assert_eq!(
            rows[..2],
            ["Close panel: diagnostics", "Close panel: outline"]
        );
        assert_eq!(c.open_panels(), ["outline"]);
        assert!(c.panel_closed("diagnostics"));
        assert!(!c.chrome().layout.panels.contains_key("diagnostics"));
        // The plugin stays, and so does the file.
        assert!(c.plugins.plugin("diagnostics").is_some());
        assert_eq!(*c.config.config(), before);
        assert!(status(&c).contains(":panel diagnostics"), "{}", status(&c));

        let rows = pick(&mut c, "open panel");
        assert_eq!(rows[0], "Open panel: diagnostics");
        assert_eq!(c.open_panels(), ["diagnostics", "outline"]);
        assert_eq!(status(&c), "Opened diagnostics", "not that it is closed");
        // The window brings it to the front of its column.
        assert_eq!(c.take_panel_request().as_deref(), Some("diagnostics"));
        assert_eq!(c.take_panel_request(), None);
    }

    #[test]
    fn the_palette_has_one_row_to_open_a_panel_and_closed_ones_come_first() {
        let mut c = controller("panels-one-row");
        let dir = crate::test_dir("panels-one-row-plugins");
        for name in ["alpha", "beta", "gamma"] {
            let path = dir.join(format!("{name}.mr"));
            let source = "import editor\n\
                pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }\n\
                pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }\n\
                pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {\n\
                    editor.PluginView(title: \"Mine\", panel: editor.list_panel(\"sidebar\", []))\n\
                }\n";
            std::fs::write(&path, source).unwrap();
            c.plugins.load_from_file(name, &path).unwrap();
            if !c.plugins.plugin(name).unwrap().is_runnable() {
                c.plugins.approve_plugin(name).unwrap();
            }
        }
        let mut next = c.config.config().clone();
        next.layout.panels.clear();
        for name in ["beta", "gamma"] {
            let side = zeile_protocol::SidebarSide::Right;
            next.layout.panels.insert(name.into(), side);
        }
        assert!(c.use_config(&next));
        c.refresh_open_plugins();
        assert_eq!(c.open_panels(), ["beta", "gamma"]);
        c.close_panel("gamma");

        // Alpha has no edge of its own and beta is open already.
        let rows = pick(&mut c, "open panel");
        assert_eq!(status(&c), "Opened gamma");
        let ours = rows.iter().filter(|r| {
            let opens = r.contains("Open panel") || r.contains("Show panel");
            opens && ["alpha", "beta", "gamma"].iter().any(|n| r.contains(n))
        });
        let expected = ["Open panel: gamma", "Open panel: alpha", "Show panel: beta"];
        assert_eq!(ours.collect::<Vec<_>>(), expected);
        c.close_panel("gamma");
        // The name finds it too, before and after the words.
        for query in ["gamma open", "open gamma", "gamma"] {
            assert!(
                pick(&mut c, query).contains(&"Open panel: gamma".to_owned()),
                "{query}"
            );
            c.close_panel("gamma");
        }

        // One that is open comes to the front where it is.
        c.take_panel_request();
        assert_eq!(pick(&mut c, "beta show")[0], "Show panel: beta");
        assert_eq!(c.take_panel_request().as_deref(), Some("beta"));
        assert_eq!(c.sidebar_plugin, None, "and does not go to the sidebar");
        c.panel_line("beta");
        assert_eq!(c.take_panel_request().as_deref(), Some("beta"));
        assert_eq!(c.sidebar_plugin, None);
        c.panel_line("alpha");
        assert_eq!(c.sidebar_plugin.as_deref(), Some("alpha"));
    }

    #[test]
    fn a_module_with_the_name_of_a_plugin_does_not_stand_in_for_it() {
        let mut c = controller("panels-stand-in");
        for name in ["live_outline", "outline"] {
            assert_eq!(c.stands_in_for(name), None, "{name} came with Zeile");
        }
        // One that the person kept from a live session is another matter.
        c.plugins.lockfile_mut().mark_kept("outline", "");
        assert_eq!(c.stands_in_for("live_outline"), Some("outline"));
        assert_eq!(c.stands_in_for("outline"), None);
    }

    #[test]
    fn the_command_line_closes_by_name_and_opens_where_it_docked() {
        let mut c = controller("panels-line");
        c.panel_line("close");
        assert!(status(&c).contains("Usage"), "which one is not clear");
        c.panel_line("close nothing");
        assert!(status(&c).contains("No open panel"), "{}", status(&c));
        c.panel_line("close outline");
        assert_eq!(c.open_panels(), ["diagnostics"]);
        c.panel_line("outline");
        assert_eq!(
            c.sidebar_plugin, None,
            "back at its edge, not in the sidebar"
        );
        assert_eq!(c.open_panels(), ["diagnostics", "outline"]);
        // A panel in the sidebar closes the same way.
        c.panel_line("git_status");
        assert_eq!(c.sidebar_plugin.as_deref(), Some("git_status"));
        c.panel_line("close git_status");
        assert_eq!(c.sidebar_plugin, None);
        assert!(!c.panel_closed("git_status"), "it has no edge to return to");
    }

    #[test]
    fn a_panel_added_to_the_layout_again_shows() {
        let mut c = controller("panels-config");
        c.close_panel("outline");
        let mut next = c.config.config().clone();
        next.font_size += 1;
        assert!(c.use_config(&next));
        assert!(c.panel_closed("outline"), "another setting changes nothing");
        let side = next.layout.panels.remove("outline").unwrap();
        assert!(c.use_config(&next));
        next.layout.panels.insert("outline".into(), side);
        assert!(c.use_config(&next));
        c.refresh_open_plugins();
        assert_eq!(c.open_panels(), ["diagnostics", "outline"]);
    }
}
