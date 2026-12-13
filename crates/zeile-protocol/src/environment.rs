//! Where an isolated Zeile environment keeps its files.
//!
//! `zeile env launch NAME` starts the editor with [`ENVIRONMENT_HOME_ENV`] pointing at the
//! environment's folder. Every default path that names user configuration or local data
//! then resolves inside that folder, so trying an environment never touches the user's own
//! profile. The process keeps `HOME` and the `XDG_*` variables, so git, shells, language
//! servers and the Omarchy theme still see the real machine.

use std::path::PathBuf;

/// Absolute folder of the active isolated environment, set by `zeile env launch`.
pub const ENVIRONMENT_HOME_ENV: &str = "ZEILE_ENVIRONMENT_HOME";
/// Name of the active isolated environment, shown in the window title.
pub const ENVIRONMENT_NAME_ENV: &str = "ZEILE_ENVIRONMENT";

/// The active environment folder. Relative or empty values are ignored.
#[must_use]
pub fn environment_home() -> Option<PathBuf> {
    std::env::var_os(ENVIRONMENT_HOME_ENV)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// `<environment>/config`: `config.mr`, `plugins/`, `themes/`, `modules/` and
/// `capabilities.json` of the active environment, in place of `~/.config/zeile`.
#[must_use]
pub fn environment_config_dir() -> Option<PathBuf> {
    environment_home().map(|home| home.join("config"))
}

/// `<environment>/data`: sessions, stats, agent threads and plugin storage of the active
/// environment, in place of the platform's local data folder.
#[must_use]
pub fn environment_data_dir() -> Option<PathBuf> {
    environment_home().map(|home| home.join("data"))
}
