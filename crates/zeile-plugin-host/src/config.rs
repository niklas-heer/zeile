//! Pure `config.mr` loading with last-known-good fallback.
//!
//! `zeile_protocol::eval_config` rejects any config whose `config()` export can reach an
//! `editor.*` extern (`morrow::export_reaches` must be empty), so evaluation has no side
//! effects. A config that fails to compile, is impure, traps, or decodes badly never
//! replaces the current one; the error is kept in [`ConfigManager::last_error`].
//!
//! Accepting a config also evaluates its keymap preset (`keymap: "neovim"`), so the app
//! can apply [`ConfigManager::preset_keybindings`] first and the user's own
//! `keybindings` on top.
//!
//! Settings changed in the editor go the other way: [`ConfigManager::save`],
//! [`ConfigManager::apply_setting`], and [`ConfigManager::toggle_setting`] render the new
//! config as `config.mr`, verify it, replace the file atomically, and make it current.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zeile_protocol::{
    DEFAULT_CONFIG_MR, EditorConfig, SettingValue, eval_config, eval_keymap_preset,
    write_config_mr_atomic,
};

/// The current valid editor configuration and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigManager {
    config: EditorConfig,
    path: Option<PathBuf>,
    last_error: Option<String>,
    /// Incremented each time a new config is accepted.
    generation: u64,
    /// Config sources evaluated after the embedded defaults, accepted or not.
    reload_count: u64,
    /// Bindings of `config.keymap`'s preset, evaluated when the config was accepted.
    preset_keybindings: BTreeMap<String, String>,
    /// The active config came from a user source (`config.mr`), not the embedded defaults.
    has_user_config: bool,
}

/// Snapshot of the config state for the Plugin & Config Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDiagnostics {
    /// `config.mr` being watched, or `None` for the built-in defaults.
    pub path: Option<PathBuf>,
    /// The most recent load or reload succeeded (`last_error` is `None`).
    pub loaded_ok: bool,
    /// Why the most recent load or reload failed; the previous config stays active.
    pub last_error: Option<String>,
    /// Config sources evaluated after the embedded defaults, accepted or not.
    pub reload_count: u64,
    /// Accepted configs, starting at 1 for the defaults.
    pub generation: u64,
    pub active_keymap: String,
    pub active_theme: String,
    /// Bindings the active keymap preset contributes.
    pub preset_bindings: usize,
    /// Entries in the user's own `keybindings`.
    pub keybinding_overrides: usize,
    /// Themes defined inline in `custom_themes`.
    pub custom_theme_count: usize,
    /// The active config came from the user's `config.mr` rather than the embedded
    /// defaults, so every entry in its `keybindings` is an explicit user choice.
    pub has_user_config: bool,
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::load_default()
    }
}

/// `$XDG_CONFIG_HOME/zeile/config.mr`, else `$HOME/.config/zeile/config.mr`.
pub fn default_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("zeile").join("config.mr"))
}

impl ConfigManager {
    /// Evaluate the embedded `DEFAULT_CONFIG_MR`. Should that ever fail, the Rust
    /// [`EditorConfig::default`] is used and the error recorded.
    pub fn load_default() -> Self {
        let (config, preset_keybindings, last_error) = match Self::evaluate(DEFAULT_CONFIG_MR) {
            Ok((config, preset)) => (config, preset, None),
            Err(e) => {
                let config = EditorConfig::default();
                let preset = eval_keymap_preset(&config.keymap).unwrap_or_default();
                (config, preset, Some(e))
            }
        };
        Self {
            config,
            path: None,
            last_error,
            generation: 1,
            reload_count: 0,
            preset_keybindings,
            has_user_config: false,
        }
    }

    /// Evaluate `src` and its keymap preset.
    fn evaluate(src: &str) -> Result<(EditorConfig, BTreeMap<String, String>), String> {
        let config = eval_config(src).map_err(|e| e.to_string())?;
        let preset = eval_keymap_preset(&config.keymap)
            .map_err(|e| format!("keymap `{}`: {e}", config.keymap))?;
        Ok((config, preset))
    }

    /// Start from the defaults, then load `path` if it exists. A missing file is not an
    /// error; a broken one keeps the defaults and records the error.
    pub fn load_or_default(path: &Path) -> Self {
        let mut manager = Self::load_default();
        manager.path = Some(path.to_owned());
        if path.exists() {
            let _ = manager.reload_from_file(path);
        }
        manager
    }

    pub const fn config(&self) -> &EditorConfig {
        &self.config
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Config sources evaluated after the embedded defaults, accepted or not.
    pub const fn reload_count(&self) -> u64 {
        self.reload_count
    }

    /// Bindings of the active keymap preset (`config().keymap`). Apply these first, then
    /// `config().keybindings`, so the user's own bindings win.
    pub const fn preset_keybindings(&self) -> &BTreeMap<String, String> {
        &self.preset_keybindings
    }

    /// True when the active config was accepted from a user source (`config.mr` via
    /// [`Self::reload_from_file`], or [`Self::reload_from_str`]) rather than the embedded
    /// defaults. A failed reload keeps the previous value along with the previous config.
    ///
    /// When true, apply every entry of `config().keybindings` as an explicit user
    /// binding, even one that equals a built-in default.
    pub const fn has_user_config(&self) -> bool {
        self.has_user_config
    }

    /// Everything the Plugin & Config Inspector shows about the config.
    pub fn diagnostics(&self) -> ConfigDiagnostics {
        ConfigDiagnostics {
            path: self.path.clone(),
            loaded_ok: self.last_error.is_none(),
            last_error: self.last_error.clone(),
            reload_count: self.reload_count,
            generation: self.generation,
            active_keymap: self.config.keymap.clone(),
            active_theme: self.config.theme.clone(),
            preset_bindings: self.preset_keybindings.len(),
            keybinding_overrides: self.config.keybindings.len(),
            custom_theme_count: self.config.custom_themes.len(),
            has_user_config: self.has_user_config,
        }
    }

    /// Evaluate `src` as a user config; on success it becomes the current config and
    /// [`Self::has_user_config`] becomes true.
    pub fn reload_from_str(&mut self, src: &str) -> Result<&EditorConfig, String> {
        self.reload_count += 1;
        match Self::evaluate(src) {
            Ok((config, preset)) => {
                self.config = config;
                self.preset_keybindings = preset;
                self.has_user_config = true;
                self.last_error = None;
                self.generation += 1;
                Ok(&self.config)
            }
            Err(msg) => {
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Read and evaluate `path`, remembering it for [`Self::reload`].
    pub fn reload_from_file(&mut self, path: &Path) -> Result<&EditorConfig, String> {
        self.path = Some(path.to_owned());
        match std::fs::read_to_string(path) {
            Ok(src) => self.reload_from_str(&src),
            Err(e) => {
                self.reload_count += 1;
                let msg = format!("{}: {e}", path.display());
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Re-read the remembered path (for file-watcher hot reload).
    pub fn reload(&mut self) -> Result<&EditorConfig, String> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| "no config path to reload".to_owned())?;
        self.reload_from_file(&path)
    }

    /// Write `config` to the remembered `config.mr` and make it the current config.
    ///
    /// The config is rendered as Morrow source, checked to load back to the same value,
    /// and swapped into place with one rename (`zeile_protocol::write_config_mr_atomic`).
    /// On any error nothing changes: the file, the current config, and
    /// [`Self::last_error`] stay as they were.
    ///
    /// This replaces the whole file, so comments and helper code in a hand-written
    /// `config.mr` are lost; `zeile_protocol::is_rendered_config_mr` tells the two apart.
    pub fn save(&mut self, config: &EditorConfig) -> Result<&EditorConfig, String> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| "no config path to write".to_owned())?;
        // Evaluate the preset first so a config that cannot become current is not written.
        let preset = eval_keymap_preset(&config.keymap)
            .map_err(|e| format!("keymap `{}`: {e}", config.keymap))?;
        write_config_mr_atomic(&path, config)?;
        self.config = config.clone();
        self.preset_keybindings = preset;
        self.has_user_config = true;
        self.last_error = None;
        self.generation += 1;
        Ok(&self.config)
    }

    /// Set one setting from `zeile_protocol::SETTINGS_CATALOG` and [`Self::save`] the
    /// result. An invalid value or a failed write leaves everything unchanged.
    pub fn apply_setting(
        &mut self,
        id: &str,
        value: &SettingValue,
    ) -> Result<&EditorConfig, String> {
        let mut next = self.config.clone();
        next.apply_setting(id, value)?;
        self.save(&next)
    }

    /// Flip one on/off setting, [`Self::save`] the result, and return the new value.
    pub fn toggle_setting(&mut self, id: &str) -> Result<bool, String> {
        let mut next = self.config.clone();
        let on = next.toggle_setting(id)?;
        self.save(&next)?;
        Ok(on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_user_config_tracks_the_config_source() {
        let mut manager = ConfigManager::load_default();
        assert!(!manager.has_user_config(), "embedded defaults");
        assert!(!manager.diagnostics().has_user_config);

        assert!(manager.reload_from_str("this is not morrow").is_err());
        assert!(
            !manager.has_user_config(),
            "a rejected config changes nothing"
        );

        manager
            .reload_from_str(DEFAULT_CONFIG_MR)
            .expect("the default source loads as a user config");
        assert!(
            manager.has_user_config(),
            "a user config counts even when it equals the defaults"
        );
        assert!(manager.diagnostics().has_user_config);

        assert!(manager.reload_from_str("still not morrow").is_err());
        assert!(
            manager.has_user_config(),
            "the previous user config stays active"
        );

        let missing =
            std::env::temp_dir().join(format!("zeile-no-config-{}/config.mr", std::process::id()));
        let manager = ConfigManager::load_or_default(&missing);
        assert!(
            !manager.has_user_config(),
            "a missing config.mr uses the defaults"
        );
    }
}
