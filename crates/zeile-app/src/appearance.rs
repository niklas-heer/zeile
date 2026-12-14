//! Morrow chooses the contents of native tools. Only direct user gestures
//! can apply a choice, in the matching screen, using the editor's own IDs.
use crate::{controller::Controller, replacements::Surface};
use zeile_core::KeymapPreset;
use zeile_display::ThemeCatalog;
use zeile_plugin_host::HostSnapshot;
use zeile_protocol::{AppearanceChoice, NodeKind, PluginView, UiNode};

pub(crate) fn sample_themes() -> &'static ThemeCatalog {
    static THEMES: std::sync::OnceLock<ThemeCatalog> = std::sync::OnceLock::new();
    THEMES.get_or_init(ThemeCatalog::new)
}

pub(crate) fn fill(
    snap: &mut HostSnapshot,
    catalog: &ThemeCatalog,
    current: &str,
    home: KeymapPreset,
) {
    snap.themes = catalog
        .all()
        .iter()
        .take(256)
        .map(|p| AppearanceChoice {
            id: p.id.clone(),
            label: p.name.clone(),
            detail: p.family.clone(),
            active: current == p.id,
            light: p.is_light,
            custom: catalog.is_custom(&p.id),
        })
        .collect();
    snap.keymaps = KeymapPreset::all()
        .iter()
        .map(|p| AppearanceChoice {
            id: p.id().into(),
            label: p.label().into(),
            detail: p.description().into(),
            active: *p == home,
            ..Default::default()
        })
        .collect();
}

pub(crate) fn design_surface(view: &PluginView) -> Option<Surface> {
    match view.mode_name.as_str() {
        "zeile.start" => Some(Surface::StartPage),
        "zeile.settings" => Some(Surface::Settings),
        "zeile.file_picker" => Some(Surface::FilePicker),
        "zeile.global_search" => Some(Surface::GlobalSearch),
        "zeile.theme_picker" => Some(Surface::ThemePicker),
        "zeile.keymap_picker" => Some(Surface::KeymapPicker),
        _ => None,
    }
}

impl Controller {
    pub(crate) fn reads_appearance(&self, name: &str) -> bool {
        self.plugins.plugin(name).is_some_and(|p| {
            p.is_runnable() && p.capabilities.externs.contains("editor.appearance")
        })
    }

    pub(crate) fn builtin_design(&mut self, s: Surface) -> Option<PluginView> {
        let name = s.builtin_plugin()?;
        self.plugins.plugin(name).filter(|p| p.is_runnable())?;
        self.render_view(name)
            .filter(|v| design_surface(v) == Some(s))
    }

    // None means an ordinary canvas/picker plugin. Invalid designs return
    // Some(false) so the caller can use the built-in instead.
    pub(crate) fn present_design(
        &mut self,
        s: Surface,
        view: &PluginView,
        owner: Option<&str>,
    ) -> Option<bool> {
        if design_surface(view)? != s {
            return Some(false);
        }
        let sandbox = owner.is_none();
        if matches!(s, Surface::FilePicker | Surface::GlobalSearch) {
            return Some(self.present_search_design(s, view, owner));
        }
        if matches!(s, Surface::StartPage | Surface::Settings) {
            return Some(self.show_start_design(view, sandbox));
        }
        let Some(rows) = self.appearance_rows(s, view, sandbox) else {
            return Some(false);
        };
        match s {
            Surface::ThemePicker => self.show_theme_choices(Some(rows), sandbox),
            Surface::KeymapPicker => self.show_keymap_choices(Some(rows), sandbox),
            _ => unreachable!(),
        }
        if let Some(name) = owner {
            self.pin_appearance_picker(name);
        }
        Some(true)
    }

    pub(crate) fn appearance_rows(
        &self,
        s: Surface,
        view: &PluginView,
        sandbox: bool,
    ) -> Option<Vec<UiNode>> {
        let catalog = if sandbox {
            sample_themes()
        } else {
            &self.themes
        };
        let panel = &view.panel;
        if panel.layout != "picker" || panel.roots.is_empty() || panel.roots.len() > 256 {
            return None;
        }
        let mut seen = std::collections::BTreeSet::new();
        panel
            .roots
            .iter()
            .map(|&i| {
                let row = panel.nodes.get(i)?;
                let a = row.action.as_ref()?;
                let id = a.text_arg.as_str();
                let known = match s {
                    Surface::ThemePicker => {
                        a.name == "theme" && catalog.all().iter().any(|t| t.id == id)
                    }
                    Surface::KeymapPicker => {
                        a.name == "keymap" && KeymapPreset::all().iter().any(|p| p.id() == id)
                    }
                    _ => false,
                };
                (known
                    && row.kind == NodeKind::ListItem
                    && !row.text.trim().is_empty()
                    && seen.insert(id))
                .then(|| row.clone())
            })
            .collect()
    }
}
