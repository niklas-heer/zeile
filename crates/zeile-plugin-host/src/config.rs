//! Pure `config.mr` loading with last-known-good fallback.
//!
//! `zeile_protocol::eval_config` rejects any config whose `config()` export can reach an
//! `editor.*` extern (`morrow::export_reaches` must be empty), so evaluation has no side
//! effects. A config that fails to compile, is impure, traps, or decodes badly never
//! replaces the current one; the error is kept in [`ConfigManager::last_error`].

use std::path::{Path, PathBuf};

use zeile_protocol::{DEFAULT_CONFIG_MR, EditorConfig, eval_config};

/// The current valid editor configuration and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigManager {
    config: EditorConfig,
    path: Option<PathBuf>,
    last_error: Option<String>,
    /// Incremented each time a new config is accepted.
    generation: u64,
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
        let (config, last_error) = match eval_config(DEFAULT_CONFIG_MR) {
            Ok(config) => (config, None),
            Err(e) => (EditorConfig::default(), Some(e.to_string())),
        };
        Self {
            config,
            path: None,
            last_error,
            generation: 1,
        }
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

    /// Evaluate `src`; on success it becomes the current config.
    pub fn reload_from_str(&mut self, src: &str) -> Result<&EditorConfig, String> {
        match eval_config(src) {
            Ok(config) => {
                self.config = config;
                self.last_error = None;
                self.generation += 1;
                Ok(&self.config)
            }
            Err(e) => {
                let msg = e.to_string();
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
}
