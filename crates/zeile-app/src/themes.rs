//! The theme catalog: 42 built-ins plus custom pure-Morrow themes from `config.mr` and
//! `~/.config/zeile/themes/*.mr`, the active theme, and live preview.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use zeile_core::Severity;
use zeile_display::{ThemeCatalog, ThemePalette as DisplayPalette};
use zeile_plugin_host::{ThemeLoadError, load_themes_dir};
use zeile_protocol::{EditorConfig, StyleSheet, ThemeDef};
use zeile_ui_rune::ThemePalette;

use crate::controller::Controller;

/// The theme used when the configured one is unknown.
pub(crate) const FALLBACK_DARK: &str = "zeile-dark";
pub(crate) const FALLBACK_LIGHT: &str = "zeile-light";

/// Catalog id of the live Omarchy system theme.
pub(crate) const OMARCHY_ID: &str = "omarchy";
/// Config value that follows the system: Omarchy when detected, else Zeile Dark.
pub(crate) const AUTO_THEME: &str = "auto";

/// Whether a configured theme name asks for the system theme.
pub(crate) fn wants_omarchy(name: &str) -> bool {
    let n = name.trim();
    n.eq_ignore_ascii_case(OMARCHY_ID) || n.eq_ignore_ascii_case(AUTO_THEME)
}

/// `tokyo-night` → `Tokyo Night`.
pub(crate) fn title_case(slug: &str) -> String {
    display_name(slug)
}

/// The detected Omarchy theme as a catalog palette (`omarchy`, family `Omarchy`).
pub(crate) fn omarchy_palette(om: &zeile_services::OmarchyTheme) -> DisplayPalette {
    DisplayPalette {
        id: OMARCHY_ID.to_owned(),
        name: format!("Omarchy ({})", title_case(&om.name)),
        family: "Omarchy".to_owned(),
        is_light: om.is_light,
        bg: om.bg.clone(),
        bg_elevated: om.bg_elevated.clone(),
        bg_panel: om.bg_panel.clone(),
        bg_selection: om.bg_selection.clone(),
        border: om.border.clone(),
        fg: om.fg.clone(),
        fg_muted: om.fg_muted.clone(),
        accent: om.accent.clone(),
        caret: om.caret.clone(),
        green: om.green.clone(),
        yellow: om.yellow.clone(),
        red: om.red.clone(),
        blue: om.blue.clone(),
        purple: om.purple.clone(),
        cyan: om.cyan.clone(),
        orange: om.orange.clone(),
    }
}

/// Where each custom theme came from, and the files that failed to load.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CustomThemes {
    /// Theme names defined inline in `config.mr`.
    pub(crate) inline: Vec<String>,
    /// Theme files that loaded, with their theme name.
    pub(crate) files: Vec<(PathBuf, String)>,
    /// Theme files that failed to load.
    pub(crate) errors: Vec<ThemeLoadError>,
    /// What each theme restyles besides its colours, by theme name, and a number that no
    /// other sheet has.
    styles: BTreeMap<String, (u64, StyleSheet)>,
}

impl CustomThemes {
    pub(crate) fn count(&self) -> usize {
        self.inline.len() + self.files.len()
    }

    pub(crate) fn style(&self, name: &str) -> Option<(u64, &StyleSheet)> {
        self.styles.get(name).map(|(made, sheet)| (*made, sheet))
    }

    /// A later theme of the same name replaces the earlier one with its style.
    fn set_style(&mut self, theme: &ThemeDef) {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        if theme.style.is_empty() {
            self.styles.remove(&theme.name);
        } else {
            self.styles
                .insert(theme.name.clone(), (made, theme.style.clone()));
        }
    }
}

/// `midnight-blue` → `Midnight Blue`.
fn display_name(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_uppercase().chain(c).collect::<String>()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A `config.mr` / theme-file definition as a catalog palette in the `Custom` family.
pub(crate) fn palette_from_def(def: &ThemeDef) -> DisplayPalette {
    DisplayPalette {
        id: def.name.clone(),
        name: display_name(&def.name),
        family: "Custom".to_owned(),
        is_light: def.is_light,
        bg: def.bg.clone(),
        bg_elevated: def.bg_elevated.clone(),
        bg_panel: def.bg_panel.clone(),
        bg_selection: def.bg_selection.clone(),
        border: def.border.clone(),
        fg: def.fg.clone(),
        fg_muted: def.fg_muted.clone(),
        accent: def.accent.clone(),
        caret: def.caret.clone(),
        green: def.green.clone(),
        yellow: def.yellow.clone(),
        red: def.red.clone(),
        blue: def.blue.clone(),
        purple: def.purple.clone(),
        cyan: def.cyan.clone(),
        orange: def.orange.clone(),
    }
}

/// The built-ins plus every custom theme: files from `themes_dir` first, then inline themes
/// from `config` (so `config.mr` wins on a name clash).
pub(crate) fn build_catalog(
    config: &EditorConfig,
    themes_dir: Option<&std::path::Path>,
    omarchy: Option<&zeile_services::OmarchyTheme>,
) -> (ThemeCatalog, CustomThemes) {
    let mut catalog = ThemeCatalog::new();
    let mut custom = CustomThemes::default();
    if let Some(om) = omarchy {
        catalog.register_custom(omarchy_palette(om));
    }
    if let Some(dir) = themes_dir {
        let report = load_themes_dir(dir);
        for loaded in report.themes {
            catalog.register_custom(palette_from_def(&loaded.theme));
            custom.set_style(&loaded.theme);
            custom.files.push((loaded.path, loaded.theme.name));
        }
        custom.errors = report.errors;
    }
    for def in &config.custom_themes {
        match def.validate() {
            Ok(()) => {
                catalog.register_custom(palette_from_def(def));
                custom.set_style(def);
                custom.inline.push(def.name.clone());
            }
            Err(e) => custom.errors.push(ThemeLoadError {
                path: PathBuf::from("config.mr"),
                message: format!("custom theme `{}`: {e}", def.name),
            }),
        }
    }
    (catalog, custom)
}

impl Controller {
    /// The active (or previewed) catalog palette.
    pub(crate) fn active_theme(&self) -> Option<&DisplayPalette> {
        self.themes.get(&self.theme_id)
    }

    /// Display name of the active theme.
    pub(crate) fn theme_name(&self) -> String {
        self.active_theme()
            .map_or_else(|| self.theme_id.clone(), |p| p.name.clone())
    }

    /// Paints with catalog theme `name` (id, display name, or alias). Returns false when
    /// no theme has that name.
    pub(crate) fn set_theme(&mut self, name: &str) -> bool {
        let Some(p) = self.themes.get(name) else {
            return false;
        };
        let id = p.id.clone();
        let palette = ThemePalette::from_display_palette(p);
        if self.theme_id != id || self.theme != palette {
            self.theme_id = id;
            self.theme = palette;
            self.bump();
        }
        true
    }

    /// Rebuilds the catalog from the config and the themes directory, then applies the
    /// configured theme (falling back to Zeile Dark or Light with a warning).
    pub(crate) fn apply_theme_config(&mut self, config: &EditorConfig) {
        self.dismiss_theme_picker();
        let (catalog, custom) = build_catalog(
            config,
            self.opts.themes_dir.as_deref(),
            self.studio.omarchy.as_ref(),
        );
        self.themes = catalog;
        let errors = custom.errors.len();
        self.custom_themes = custom;
        let has_omarchy = self.studio.omarchy.is_some();
        let wanted = if config.theme.trim().eq_ignore_ascii_case(AUTO_THEME) {
            if has_omarchy {
                OMARCHY_ID
            } else {
                FALLBACK_DARK
            }
        } else {
            config.theme.as_str()
        };
        if wanted.eq_ignore_ascii_case(OMARCHY_ID) && !has_omarchy {
            self.set_theme(FALLBACK_DARK);
            self.ws.set_status(
                Severity::Warning,
                format!("config: no Omarchy theme detected, using {FALLBACK_DARK}"),
            );
        } else if !self.set_theme(wanted) {
            let fallback = if config.theme.to_ascii_lowercase().contains("light") {
                FALLBACK_LIGHT
            } else {
                FALLBACK_DARK
            };
            self.set_theme(fallback);
            self.ws.set_status(
                Severity::Warning,
                format!("config: unknown theme `{}`, using {fallback}", config.theme),
            );
        } else if errors > 0 {
            self.ws.set_status(
                Severity::Warning,
                format!("themes: {errors} file(s) failed to load (see the inspector)"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_title_case_slugs() {
        assert_eq!(display_name("midnight"), "Midnight");
        assert_eq!(display_name("deep-sea_blue"), "Deep Sea Blue");
    }

    #[test]
    fn inline_themes_override_and_invalid_ones_are_reported() {
        let cfg = EditorConfig {
            custom_themes: vec![
                ThemeDef {
                    name: "midnight".into(),
                    accent: "#ff9e64".into(),
                    ..ThemeDef::default()
                },
                ThemeDef {
                    name: "Bad Name".into(),
                    ..ThemeDef::default()
                },
            ],
            ..EditorConfig::default()
        };
        let (catalog, custom) = build_catalog(&cfg, None, None);
        assert!(catalog.is_custom("midnight"));
        assert_eq!(catalog.get("midnight").unwrap().accent, "#ff9e64");
        assert_eq!(custom.inline, ["midnight"]);
        assert_eq!(custom.errors.len(), 1);
        assert_eq!(catalog.all().len(), 43);
    }
}
