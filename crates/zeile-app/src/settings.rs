//! Config Studio, live typography, and the two-way `config.mr` sync.
//!
//! Every setting change, whether it comes from the Config Studio, the palette's `,` scope,
//! or a shortcut, goes through [`Controller::commit_config`]: the config is rendered as
//! Morrow, verified, written atomically, and applied to the running editor at once. The
//! other direction is [`Controller::config_file_changed`]: a `config.mr` saved in a Zeile
//! pane or changed by another program is re-read and applied the same way.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use zeile_core::Severity;
use zeile_protocol::{
    EditorConfig, SETTINGS_CATALOG, SettingControl, SettingDescriptor, SettingValue,
    is_rendered_config_mr, render_config_mr, setting_descriptor,
};
use zeile_services::{
    FontChoice, SystemFonts, discover_system_fonts_async, is_nerd_font_family, resolve_mono_family,
    resolve_ui_family,
};
use zeile_ui_rune::{FontOption, SettingsCategoryTab, SettingsCmd, SettingsView, ViewPrefs};

use crate::controller::Controller;

/// How long opening the Config Studio waits for a font discovery still in flight.
const FONT_WAIT: Duration = Duration::from_secs(2);
/// The toast title after a hand-written `config.mr` was copied aside.
pub(crate) const BACKUP_TOAST: &str = "Backed up your own config.mr";

/// What the resolved preferences follow: the config, the installed fonts, and what live
/// sessions lay over both.
type PrefsKey = (u64, u64, u64);

/// Installed fonts, the resolved typography, and the Config Studio while it is open.
#[derive(Debug, Default)]
pub(crate) struct ConfigStudio {
    /// The Config Studio while it is open.
    pub(crate) view: Option<SettingsView>,
    /// Installed font families; empty until discovery answers (and in isolated runs).
    pub(crate) fonts: SystemFonts,
    /// Bumped whenever [`Self::fonts`] is replaced.
    fonts_rev: u64,
    /// The font discovery in flight.
    fonts_rx: Option<Receiver<SystemFonts>>,
    /// The machine's fonts while a scene shows its own set.
    real_fonts: Option<SystemFonts>,
    /// The resolved preferences for one config generation and font set.
    prefs: RefCell<Option<(PrefsKey, ViewPrefs)>>,
    /// `config.mr` on disk is a file Zeile rendered (or there is none): its key bindings
    /// equal to the built-in defaults came from Zeile, not from the user.
    pub(crate) generated: bool,
}

/// Whether the file at `path` is exactly what Zeile would render (a missing file counts:
/// nothing hand-written can be lost).
pub(crate) fn config_is_generated(path: &Path) -> bool {
    std::fs::read_to_string(path).map_or(true, |source| is_rendered_config_mr(&source))
}

/// `config.mr` → `config.mr.bak`, next to it, then `config.mr.bak2` and so on.
fn backup_path(path: &Path, nth: usize) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".bak");
    if nth > 1 {
        name.push(nth.to_string());
    }
    path.with_file_name(name)
}

/// Writes `text` to a backup of `path` of its own, unless one holds the same already. No
/// backup is ever replaced. Returns the file when it is new.
fn back_up(path: &Path, text: &str) -> Result<Option<PathBuf>, String> {
    use std::io::Write as _;
    let mut nth = 1;
    loop {
        let backup = backup_path(path, nth);
        let failed = |e| format!("could not back up to {}: {e}", backup.display());
        match std::fs::File::create_new(&backup) {
            Ok(mut file) => {
                file.write_all(text.as_bytes()).map_err(failed)?;
                return Ok(Some(backup));
            }
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(failed(e)),
            Err(_) if std::fs::read(&backup).is_ok_and(|old| old == text.as_bytes()) => {
                return Ok(None);
            }
            Err(_) => nth += 1,
        }
    }
}

/// `path` with the home directory written as `~`.
fn display_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn font_option(font: &FontChoice) -> FontOption {
    FontOption {
        family: font.family.clone(),
        is_nerd_font: font.is_nerd_font,
        supports_ligatures: font.supports_ligatures,
    }
}

// Keep the first frame and the post-discovery frame on the same fonts on
// macOS. A file named SFNS.ttf does not imply a family registered as SF Pro.
fn editor_families(cfg: &EditorConfig, fonts: &SystemFonts, mac: bool) -> (String, String) {
    let auto = |s: &str| s.trim().is_empty() || s.trim().eq_ignore_ascii_case("auto");
    let ui = if mac && auto(&cfg.ui_font_family) {
        zeile_ui_rune::BUNDLED_UI_FAMILY.to_owned()
    } else {
        resolve_ui_family(&cfg.ui_font_family, fonts)
    };
    let mono =
        if mac && auto(&cfg.font_family) && !(cfg.nerd_font && fonts.preferred_nerd_font.is_some())
        {
            "Menlo".to_owned()
        } else {
            resolve_mono_family(&cfg.font_family, cfg.nerd_font, fonts)
        };
    (ui, mono)
}

#[test]
fn mac_fonts_are_stable_and_explicit_choices_win() {
    let mut cfg = EditorConfig {
        font_family: "auto".into(),
        ui_font_family: "auto".into(),
        ..Default::default()
    };
    let fonts = SystemFonts::default();
    assert_eq!(
        editor_families(&cfg, &fonts, true),
        ("Inter".into(), "Menlo".into())
    );
    cfg.font_family = "Fira Code".into();
    cfg.ui_font_family = "Helvetica Neue".into();
    assert_eq!(
        editor_families(&cfg, &fonts, true),
        ("Helvetica Neue".into(), "Fira Code".into())
    );
}

/// Whether the icon glyphs of a Nerd Font draw: the user wants them and the code font is
/// one. Once the installed fonts are known, the family must also be among them.
fn nerd_font_active(cfg: &EditorConfig, mono: &str, fonts: &SystemFonts) -> bool {
    let known = !fonts.mono.is_empty() || !fonts.ui.is_empty();
    cfg.nerd_font && is_nerd_font_family(mono) && (!known || fonts.contains(mono))
}

/// The tab the Config Studio opens on to show `setting`.
fn tab_for(setting: &SettingDescriptor) -> SettingsCategoryTab {
    SettingsCategoryTab::Category(setting.category)
}

impl Controller {
    // ----- fonts ---------------------------------------------------------------------

    /// Lists the installed fonts on a background thread. Only an interactive editor reads
    /// the machine; tests and headless scenes keep the fallbacks (or a scene's own fonts).
    pub(crate) fn start_font_discovery(&mut self) {
        if !self.opts.system || self.config_studio.fonts_rx.is_some() {
            return;
        }
        let slot = std::sync::Arc::clone(&self.waker);
        let waker: zeile_services::Waker = std::sync::Arc::new(move || {
            if let Some(w) = slot.lock().ok().and_then(|g| g.clone()) {
                w();
            }
        });
        self.config_studio.fonts_rx = Some(discover_system_fonts_async(Some(waker)));
    }

    /// Takes the discovered fonts once they are there.
    pub(crate) fn poll_fonts(&mut self) {
        let Some(rx) = &self.config_studio.fonts_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(fonts) => {
                self.config_studio.fonts_rx = None;
                // A scene's fonts stay on screen; the real ones wait behind them.
                if let Some(real) = &mut self.config_studio.real_fonts {
                    *real = fonts;
                } else {
                    self.set_system_fonts(fonts);
                }
            }
            Err(TryRecvError::Disconnected) => self.config_studio.fonts_rx = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    /// Waits (briefly) for a discovery still in flight, so the Config Studio never opens
    /// with empty font pickers.
    fn ensure_fonts(&mut self) {
        let Some(rx) = self.config_studio.fonts_rx.take() else {
            return;
        };
        match rx.recv_timeout(FONT_WAIT) {
            Ok(fonts) => self.set_system_fonts(fonts),
            Err(RecvTimeoutError::Timeout) => self.config_studio.fonts_rx = Some(rx),
            Err(RecvTimeoutError::Disconnected) => {}
        }
    }

    /// Replaces the installed fonts: the code and interface families resolve again, and
    /// the canvas picks them up on its next frame.
    pub(crate) fn set_system_fonts(&mut self, fonts: SystemFonts) {
        self.config_studio.fonts = fonts;
        self.config_studio.fonts_rev = self.config_studio.fonts_rev.wrapping_add(1);
        self.refresh_settings_view();
        self.bump();
    }

    /// Shows `fonts` as the installed ones for a scene, so its snapshot is the same on every
    /// machine. [`Self::restore_fonts`] brings the real ones back.
    pub(crate) fn set_scene_fonts(&mut self, fonts: SystemFonts) {
        let real = std::mem::take(&mut self.config_studio.fonts);
        self.config_studio.real_fonts.get_or_insert(real);
        self.set_system_fonts(fonts);
    }

    /// Undoes [`Self::set_scene_fonts`].
    pub(crate) fn restore_fonts(&mut self) {
        if let Some(real) = self.config_studio.real_fonts.take() {
            self.set_system_fonts(real);
        }
    }

    /// The canvas preferences: the config with `"auto"` fonts resolved against what is
    /// installed. Cached per config generation and font set, since the canvas asks every
    /// frame.
    pub(crate) fn resolved_view_prefs(&self) -> ViewPrefs {
        let key = (
            self.config.generation(),
            self.config_studio.fonts_rev,
            self.live_style_rev(),
        );
        if let Some((cached, prefs)) = &*self.config_studio.prefs.borrow()
            && *cached == key
        {
            return prefs.clone();
        }
        let cfg = self.shown_config();
        let fonts = &self.config_studio.fonts;
        let mut prefs = ViewPrefs::from(cfg);
        (prefs.ui_family, prefs.mono_family) =
            editor_families(cfg, fonts, cfg!(target_os = "macos"));
        prefs.nerd_font_active = nerd_font_active(cfg, &prefs.mono_family, fonts);
        self.config_studio.prefs.replace(Some((key, prefs.clone())));
        prefs
    }

    // ----- where the config came from -------------------------------------------------

    /// Re-reads whether `config.mr` on disk is a file Zeile rendered.
    pub(crate) fn refresh_config_origin(&mut self) {
        self.config_studio.generated = self.config.path().is_none_or(config_is_generated);
    }

    /// Whether `path` is the user's `config.mr`.
    pub(crate) fn is_config_path(&self, path: &Path) -> bool {
        let Some(config) = self.config.path() else {
            return false;
        };
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        config == path || canon(config) == canon(path)
    }

    // ----- writing settings ----------------------------------------------------------

    /// Recheck both the open buffer and the file immediately before an
    /// Inspector action persists a plugin choice. A handwritten configuration
    /// belongs to the user, including changes the watcher hasn't seen yet.
    pub(crate) fn can_update_generated_config(&self) -> bool {
        let Some(path) = self.config.path() else {
            return false;
        };
        let editing = self
            .buffer_for_path(path)
            .and_then(|b| self.text_doc(b))
            .is_some_and(|doc| doc.is_modified());
        let unchanged = match std::fs::read_to_string(path) {
            Ok(source) => source == zeile_protocol::render_config_mr(self.config.config()),
            Err(err) => {
                err.kind() == std::io::ErrorKind::NotFound && !self.config.has_user_config()
            }
        };
        !editing && unchanged
    }

    /// Copies a hand-written `config.mr` to a backup beside it, before Zeile rewrites the
    /// file. A backup that cannot be written stops the rewrite.
    fn backup_handwritten_config(&mut self, path: &Path) -> Result<(), String> {
        let Ok(existing) = std::fs::read_to_string(path) else {
            return Ok(());
        };
        if is_rendered_config_mr(&existing) {
            return Ok(());
        }
        if let Some(backup) = back_up(path, &existing)? {
            self.toast("info", BACKUP_TOAST, &display_path(&backup));
        }
        Ok(())
    }

    /// Makes `next` the config: written to `config.mr` (verified and atomic) and applied
    /// to the running editor. Without a config path it applies for this session only.
    /// Returns false, with an error toast, when it could not be written.
    pub(crate) fn commit_config(&mut self, next: &EditorConfig) -> bool {
        let prev = self.config.config().clone();
        let written = match self.config.path().map(Path::to_path_buf) {
            Some(path) => self
                .backup_handwritten_config(&path)
                .and_then(|()| self.config.save(next).map(|_| ())),
            None => return self.use_config(next),
        };
        if let Err(e) = written {
            self.toast("error", "Could not save config.mr", &e);
            return false;
        }
        self.config_studio.generated = true;
        // The watcher must not answer our own write with a second reload.
        self.remember_config_mtime();
        self.apply_config_live(&prev);
        self.reload_config_buffer();
        self.refresh_settings_view();
        true
    }

    /// Makes `next` the config of this window and writes nothing. The next change of
    /// `config.mr` replaces it.
    pub(crate) fn use_config(&mut self, next: &EditorConfig) -> bool {
        let prev = self.config.config().clone();
        if let Err(e) = self.config.reload_from_str(&render_config_mr(next)) {
            self.toast("error", "Could not apply the config", &e);
            return false;
        }
        self.apply_config_live(&prev);
        self.refresh_settings_view();
        true
    }

    /// Applies the current config after a change from `prev`, keeping what the user chose
    /// at runtime (a picked theme or keymap home, toggled chrome) unless that very setting
    /// changed.
    fn apply_config_live(&mut self, prev: &EditorConfig) {
        let minimal = self.minimal_mode;
        let zen_width = self.zen_width;
        self.apply_config();
        let cfg = self.config.config().clone();
        if cfg.theme == prev.theme && cfg.custom_themes == prev.custom_themes {
            if let Some(theme) = self.chosen_theme.clone()
                && !self.set_theme(&theme)
            {
                self.chosen_theme = None;
            }
        } else {
            self.chosen_theme = None;
        }
        if cfg.keymap == prev.keymap {
            if let Some(preset) = self.chosen_keymap {
                self.set_keymap_preset(preset);
            }
        } else {
            self.chosen_keymap = None;
        }
        if cfg.minimal_chrome == prev.minimal_chrome {
            self.minimal_mode = minimal;
        }
        if cfg.zen_width == prev.zen_width {
            self.zen_width = zen_width;
        }
        if cfg.plugins != prev.plugins {
            self.reconcile_plugins(&prev.plugins);
        }
        // A panel that is new in the layout shows, also when an earlier one was closed.
        let (now, before) = (&cfg.layout.panels, &prev.layout.panels);
        self.closed_panels
            .retain(|n| now.contains_key(n) == before.contains_key(n));
        if cfg.layout.sidebar_panel != prev.layout.sidebar_panel {
            // The panel the old layout mounted makes way for the new one (or for none).
            let old = prev.layout.sidebar_panel.as_str();
            if !old.is_empty() && self.sidebar_plugin.as_deref() == Some(old) {
                self.sidebar.clear();
                self.sidebar_plugin = None;
            }
            self.mount_layout_panel();
        }
        self.bump();
    }

    /// Mounts the config's `layout.sidebar_panel` plugin in the sidebar rail, at startup
    /// and when the setting changes. It never replaces a panel the user opened, and a
    /// plugin that is not loaded leaves the rail closed with a warning instead of an error,
    /// so a stale layout never blocks startup.
    pub(crate) fn mount_layout_panel(&mut self) {
        let name = self.config.config().layout.sidebar_panel.clone();
        if name.is_empty() || self.sidebar_plugin.is_some() {
            return;
        }
        if name != crate::inspector::INSPECTOR && self.plugins.plugin(&name).is_none() {
            self.status(
                Severity::Warning,
                format!(
                    "layout: sidebar_panel `{name}` is not a loaded plugin; the rail stays closed"
                ),
            );
            return;
        }
        self.show_sidebar(&name);
    }

    /// An open, unmodified `config.mr` buffer shows what was just written.
    fn reload_config_buffer(&mut self) {
        let Some(path) = self.config.path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(id) = self.buffer_for_path(&path)
            && self.text_doc(id).is_some_and(|d| !d.is_modified())
        {
            self.reload_buffer(id);
        }
    }

    /// `config.mr` changed on disk: saved in a Zeile pane, or by another program. Applies
    /// it live. A file that still evaluates to the current config (our own write seen by
    /// the watcher) changes nothing and says nothing.
    pub(crate) fn config_file_changed(&mut self) {
        if self.config.path().is_none() {
            return;
        }
        self.remember_config_mtime();
        let before = (
            self.config.config().clone(),
            self.config.has_user_config(),
            self.config_studio.generated,
        );
        if let Err(e) = self.config.reload() {
            self.status(Severity::Error, format!("config: {e}"));
            return;
        }
        self.refresh_config_origin();
        let after = (
            self.config.config(),
            self.config.has_user_config(),
            self.config_studio.generated,
        );
        if (after.0, after.1, after.2) == (&before.0, before.1, before.2) {
            self.refresh_settings_view();
            return;
        }
        // The file is the source of truth again, as after an explicit reload.
        self.chosen_theme = None;
        self.chosen_keymap = None;
        self.apply_config();
        self.reconcile_plugins(&before.0.plugins);
        self.refresh_settings_view();
        self.status(Severity::Info, "config reloaded");
        self.toast(
            "success",
            "config.mr applied",
            "Theme, keys, and fonts are live",
        );
    }

    /// A settings toast, replacing an earlier one for the same setting so a held key
    /// does not stack them.
    fn setting_toast(&mut self, title: &str, value: &str) {
        let prefix = format!("{title}: ");
        while let Some(i) = self
            .toasts
            .items()
            .iter()
            .position(|t| t.title.starts_with(&prefix))
        {
            self.toasts.remove(i);
        }
        let detail = if self.config.path().is_some() {
            "Saved to config.mr"
        } else {
            "Applied for this session"
        };
        self.toast("success", format!("{prefix}{value}"), detail);
    }

    /// Sets setting `id` to `value`, writes `config.mr`, applies it, and says so. Returns
    /// false when the value was rejected or the file could not be written.
    pub(crate) fn set_setting(&mut self, id: &str, value: &SettingValue) -> bool {
        let Some(descriptor) = setting_descriptor(id) else {
            self.toast("warning", "Unknown setting", id);
            return false;
        };
        let mut next = self.config.config().clone();
        if let Err(e) = next.apply_setting(id, value) {
            self.toast("error", format!("{} not changed", descriptor.title), &e);
            return false;
        }
        if next == *self.config.config() {
            return true;
        }
        if !self.commit_config(&next) {
            return false;
        }
        let shown = if id == "theme" {
            self.theme_name()
        } else {
            self.config.config().get_setting_display(id)
        };
        self.setting_toast(descriptor.title, &shown);
        true
    }

    /// Flips the on/off setting `id`.
    pub(crate) fn toggle_setting(&mut self, id: &str) -> bool {
        match self.config.config().setting_value(id) {
            Some(SettingValue::Bool(on)) => self.set_setting(id, &SettingValue::Bool(!on)),
            _ => {
                self.toast("warning", "Not an on/off setting", id);
                false
            }
        }
    }

    /// Moves the stepper setting `id` by `delta` in its own units, within its range and
    /// within the Morrow refined type `editor.mr` gives the field ([`REFINED_BOUNDS`]), so
    /// the Config Studio can never write a `config.mr` that fails its type check.
    pub(crate) fn step_setting(&mut self, id: &str, delta: i64) -> bool {
        let Some(SettingValue::Int(now)) = self.config.config().setting_value(id) else {
            self.toast("warning", "Not a number setting", id);
            return false;
        };
        let mut next = now.saturating_add(delta);
        if let Some(SettingControl::Stepper { min, max, .. }) =
            setting_descriptor(id).map(|d| d.control)
        {
            next = next.clamp(min, max);
        }
        if let Some((min, max)) = refined_bounds(id) {
            next = next.clamp(min, max);
        }
        self.set_setting(id, &SettingValue::Int(next))
    }

    /// Puts setting `id` back to its built-in default.
    pub(crate) fn reset_setting(&mut self, id: &str) -> bool {
        match EditorConfig::default().setting_value(id) {
            Some(value) => self.set_setting(id, &value),
            None => false,
        }
    }

    /// Every catalog setting back to its default. Key bindings, plugins, and custom themes
    /// are not settings and stay as they are.
    fn reset_settings(&mut self) {
        let defaults = EditorConfig::default();
        let mut next = self.config.config().clone();
        for setting in SETTINGS_CATALOG {
            if let Some(value) = defaults.setting_value(setting.id) {
                let _ = next.apply_setting(setting.id, &value);
            }
        }
        if next == *self.config.config() {
            self.toast("info", "Settings already at their defaults", "");
            return;
        }
        if self.commit_config(&next) {
            self.toast(
                "success",
                "Settings reset to defaults",
                "Key bindings, plugins, and custom themes kept",
            );
        }
    }

    // ----- the Config Studio ---------------------------------------------------------

    /// The Config Studio as it should look now, keeping the search, tab, focus, and text
    /// edit of `prev`.
    pub(crate) fn settings_model(&self, prev: Option<&SettingsView>) -> SettingsView {
        let cfg = self.config.config().clone();
        let prefs = self.resolved_view_prefs();
        let fonts = &self.config_studio.fonts;
        let path = self.config.path();
        let mut view = prev.cloned().unwrap_or_default();
        view.rendered_mr = render_config_mr(&cfg);
        view.config = cfg;
        view.config_path = path.map_or_else(
            || "config.mr (built-in defaults, this session only)".to_owned(),
            display_path,
        );
        view.was_handwritten |= view.is_handwritten_source;
        view.is_handwritten_source = !self.config_studio.generated;
        view.mono_fonts = fonts.mono.iter().map(font_option).collect();
        view.ui_fonts = fonts.ui.iter().map(font_option).collect();
        view.resolved_mono = prefs.mono_family;
        view.resolved_ui = prefs.ui_family;
        view.nerd_font_active = prefs.nerd_font_active;
        view
    }

    /// Brings an open Config Studio up to date with the config and the installed fonts.
    pub(crate) fn refresh_settings_view(&mut self) {
        if self.config_studio.view.is_some() {
            let view = self.settings_model(self.config_studio.view.as_ref());
            self.config_studio.view = Some(view);
            self.bump();
        }
    }

    /// Opens the Config Studio, or closes it when it is open (the rail button toggles).
    pub(crate) fn toggle_settings(&mut self) {
        if self.config_studio.view.is_none()
            && self.toggle_replacement(crate::replacements::Surface::Settings)
        {
            return;
        }
        if self.config_studio.view.is_some() {
            self.close_settings();
        } else {
            self.open_settings(None);
        }
    }

    /// Opens the Config Studio; with `setting` on that setting's category, focused on it.
    pub(crate) fn open_settings(&mut self, setting: Option<&str>) {
        self.close_overlay();
        self.close_git_workbench();
        self.close_agent_studio();
        self.ws.keymap_mut().reset_pending();
        self.ensure_fonts();
        self.refresh_config_origin();
        let mut view = self.settings_model(None);
        if let Some(descriptor) = setting.and_then(setting_descriptor) {
            view.tab = tab_for(descriptor);
            view.focused_setting_id = Some(descriptor.id.to_owned());
        }
        self.config_studio.view = Some(view);
        self.bump();
    }

    pub(crate) fn close_settings(&mut self) {
        if self.config_studio.view.take().is_some() {
            self.bump();
        }
    }

    /// `space h c` and the studio's "Edit config.mr": opens the user's `config.mr` in the
    /// editor pane, writing the current config there first when the file does not exist.
    pub(crate) fn edit_config_source(&mut self) {
        let Some(path) = self.config.path().map(Path::to_path_buf) else {
            self.toast(
                "warning",
                "No config.mr to edit",
                "Zeile is running on its built-in defaults",
            );
            return;
        };
        if !path.exists() {
            let current = self.config.config().clone();
            if let Err(e) = self.config.save(&current) {
                self.toast("error", "Could not create config.mr", &e);
                return;
            }
            self.config_studio.generated = true;
            self.remember_config_mtime();
            self.apply_config_live(&current);
            self.toast("info", "Created config.mr", &display_path(&path));
        }
        self.close_overlay();
        self.close_settings();
        self.close_git_workbench();
        match self.open_path(&path) {
            Ok(_) => self.bump(),
            Err(e) => self.status(Severity::Error, e),
        }
    }

    /// A theme picked while the Config Studio is open is written to `config.mr`. When that
    /// fails, the theme the picker opened with (`original`) comes back.
    pub(crate) fn persist_theme_pick(&mut self, original: &str) {
        let id = self.theme_id.clone();
        // The configured theme is the choice now, not an earlier pick of this session.
        self.chosen_theme = None;
        if !self.set_setting("theme", &SettingValue::Str(id)) {
            self.set_theme(original);
        }
    }

    /// Closes the full-canvas views, so what was just opened in a pane is on screen.
    pub(crate) fn close_canvases(&mut self) {
        self.close_git_workbench();
        self.close_settings();
    }

    /// Runs one Config Studio action.
    pub(crate) fn settings_command(&mut self, cmd: SettingsCmd) {
        if self.config_studio.view.is_none() {
            return;
        }
        match cmd {
            SettingsCmd::Close => self.close_settings(),
            SettingsCmd::Toggle(id) => {
                self.toggle_setting(&id);
            }
            SettingsCmd::Step { id, delta } => {
                self.step_setting(&id, delta);
            }
            SettingsCmd::SetString { id, value } => {
                self.set_setting(&id, &SettingValue::Str(value));
            }
            SettingsCmd::CommitTextEdit => self.commit_text_edit(),
            SettingsCmd::OpenThemePicker => self.open_theme_picker(),
            SettingsCmd::OpenConfigSource => self.edit_config_source(),
            SettingsCmd::ResetDefaults => self.reset_settings(),
            cmd => {
                let draft = match &cmd {
                    SettingsCmd::BeginTextEdit(id) => {
                        match self.config.config().setting_value(id) {
                            Some(SettingValue::Str(text)) => text,
                            _ => String::new(),
                        }
                    }
                    _ => String::new(),
                };
                if let Some(view) = &mut self.config_studio.view {
                    edit_view(view, cmd, draft);
                }
            }
        }
        self.bump();
    }

    /// Applies the text being edited; a rejected value keeps the edit open to be fixed.
    fn commit_text_edit(&mut self) {
        let Some(view) = &mut self.config_studio.view else {
            return;
        };
        let Some(id) = view.editing_text_id.clone() else {
            return;
        };
        let draft = view.text_draft.clone();
        if self.set_setting(&id, &SettingValue::Str(draft))
            && let Some(view) = &mut self.config_studio.view
        {
            view.editing_text_id = None;
            view.text_draft.clear();
        }
    }

    /// Runs one of the typography shortcuts (`space t l`, `C-=`, …).
    pub(crate) fn typography_command(&mut self, command: &zeile_core::CommandId) {
        use zeile_core::CommandId;
        match command {
            CommandId::ToggleLigatures => self.toggle_setting("ligatures"),
            CommandId::ToggleNerdFont => self.toggle_setting("nerd_font"),
            CommandId::IncreaseFontSize => self.step_setting("font_size", font_size_step()),
            CommandId::DecreaseFontSize => self.step_setting("font_size", -font_size_step()),
            CommandId::ResetFontSize => self.reset_setting("font_size"),
            _ => false,
        };
    }
}

/// The Morrow v1.0 refined-type bounds of every numeric setting in `editor.mr`
/// (`pub type FontSize = Int where self >= 10 && self <= 28`, ...), as `(id, min, max)`.
/// Each stepper's own range must lie inside these; a test checks them against the source.
pub(crate) const REFINED_BOUNDS: [(&str, i64, i64); 5] = [
    ("font_size", 10, 28),
    ("line_height_pct", 115, 200),
    ("tab_width", 1, 16),
    ("zen_width", 400, 1600),
    ("whichkey_delay_ms", 0, 5000),
];

/// The refined-type bounds of numeric setting `id`.
pub(crate) fn refined_bounds(id: &str) -> Option<(i64, i64)> {
    REFINED_BOUNDS
        .iter()
        .find(|(name, _, _)| *name == id)
        .map(|&(_, min, max)| (min, max))
}

/// One press of `C-=` or `C-minus`, in points.
fn font_size_step() -> i64 {
    match setting_descriptor("font_size").map(|d| d.control) {
        Some(SettingControl::Stepper { step, .. }) => step,
        _ => 1,
    }
}

/// The Config Studio actions that only change the view. `draft` is the text a
/// [`SettingsCmd::BeginTextEdit`] starts from.
fn edit_view(view: &mut SettingsView, cmd: SettingsCmd, draft: String) {
    match cmd {
        SettingsCmd::SetTab(tab) => {
            view.tab = tab;
            view.focused_setting_id = None;
        }
        SettingsCmd::QueryInput(query) => {
            view.query = query;
            view.focused_setting_id = None;
        }
        SettingsCmd::BeginTextEdit(id) => {
            view.text_draft = draft;
            view.focused_setting_id = Some(id.clone());
            view.editing_text_id = Some(id);
        }
        SettingsCmd::TextDraftInput(text) => view.text_draft = text,
        SettingsCmd::CancelTextEdit => {
            view.editing_text_id = None;
            view.text_draft.clear();
        }
        SettingsCmd::FocusSetting(id) => view.focused_setting_id = id,
        _ => {}
    }
}

#[cfg(test)]
mod layout_tests {
    use zeile_protocol::{BarPosition, EditorLayout, SidebarSide};
    use zeile_ui_rune::EditorHost;

    use crate::controller::{Controller, ControllerOptions};
    use crate::test_dir;

    /// A controller whose `config.mr` sets `layout` to the given `editor.EditorLayout(...)`
    /// arguments.
    fn controller(name: &str, layout: &str) -> Controller {
        let dir = test_dir(name);
        let config = dir.join("config.mr");
        std::fs::write(
            &config,
            format!(
                "import editor\n\npub pure fn config() -> editor.EditorConfig {{\n    \
                 editor.EditorConfig(layout: editor.EditorLayout({layout}))\n}}\n"
            ),
        )
        .unwrap();
        Controller::new(ControllerOptions {
            config_path: Some(config),
            ..ControllerOptions::isolated(&dir)
        })
    }

    #[test]
    fn config_layout_reaches_the_chrome_and_mounts_its_panel() {
        let mut c = controller(
            "layout-mount",
            "sidebar: editor.SidebarSide::Left, status: editor.BarPosition::Top, \
             tabs: editor.BarPosition::Bottom, sidebar_width: 400, sidebar_panel: \"outline\"",
        );
        assert_eq!(c.config.last_error(), None, "config.mr loads");
        let layout = c.chrome().layout;
        assert_eq!(layout.sidebar, SidebarSide::Left);
        assert_eq!(layout.status, BarPosition::Top);
        assert_eq!(layout.tabs, BarPosition::Bottom);
        assert!((layout.clamped_sidebar_width() - 400.0).abs() < f32::EPSILON);
        assert_eq!(
            c.sidebar_plugin.as_deref(),
            Some("outline"),
            "mounted at startup"
        );

        // Changing the mounted panel through the Config Studio path swaps it live, and the
        // written file evaluates back to the same layout.
        let mut next = c.config.config().clone();
        next.layout.sidebar_panel = "diagnostics".to_owned();
        assert!(c.commit_config(&next));
        assert_eq!(c.sidebar_plugin.as_deref(), Some("diagnostics"));
        assert_eq!(c.config.config().layout, next.layout);

        next.layout = EditorLayout::default();
        assert!(c.commit_config(&next));
        assert_eq!(c.sidebar_plugin, None, "clearing it closes the rail");
        assert_eq!(c.chrome().layout, EditorLayout::default());
    }

    #[test]
    fn independent_panels_follow_approved_plugins() {
        let mut c = controller(
            "layout-extra",
            r#"panels: ["outline": editor.SidebarSide::Left, "diagnostics": editor.SidebarSide::Floating]"#,
        );
        assert_eq!(c.config.last_error(), None);
        c.refresh_open_plugins();
        assert!(c.dock_panel("outline").is_some());
        assert!(c.dock_panel("diagnostics").is_some());
        c.show_sidebar("outline");
        assert!(c.dock_panel("outline").is_none());
        assert!(c.dock_panel("diagnostics").is_some());
    }

    #[test]
    fn a_missing_layout_panel_warns_and_leaves_the_rail_closed() {
        let c = controller("layout-missing", "sidebar_panel: \"not_installed\"");
        assert_eq!(c.config.last_error(), None);
        assert_eq!(c.sidebar_plugin, None);
        let status = c.ws.status().map(|m| m.text.clone()).unwrap_or_default();
        assert!(status.contains("not_installed"), "{status}");
    }

    #[test]
    fn an_invalid_layout_keeps_the_previous_settings() {
        let mut c = controller("layout-invalid", "sidebar: editor.SidebarSide::Left");
        let path = c.config.path().unwrap().to_path_buf();
        std::fs::write(
            &path,
            "import editor\n\npub pure fn config() -> editor.EditorConfig {\n    \
             editor.EditorConfig(layout: editor.EditorLayout(sidebar_width: 9000))\n}\n",
        )
        .unwrap();
        c.config_file_changed();
        assert_eq!(
            c.chrome().layout.sidebar,
            SidebarSide::Left,
            "old layout stays"
        );
        assert!((c.chrome().layout.clamped_sidebar_width() - 316.0).abs() < f32::EPSILON);
    }
}
