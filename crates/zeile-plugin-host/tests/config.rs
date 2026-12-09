//! `config.mr` stays pure and a bad config never replaces a good one.

mod common;

use common::TempDir;
use zeile_plugin_host::ConfigManager;
use zeile_protocol::EditorConfig;

const CUSTOM: &str = r#"
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "light",
        font_size: 16,
        keybindings: ["space g": "plugin.git_status", "ctrl-s": "save"],
        plugins: ["git_status"],
    )
}
"#;

const IMPURE: &str = r#"
import editor

pub fn config() -> editor.EditorConfig {
    let _ = editor.set_status("configuring")
    editor.EditorConfig(theme: "sneaky")
}
"#;

const TRAPS: &str = r#"
import editor

pub fn config() -> editor.EditorConfig {
    let sizes = [12]
    editor.EditorConfig(font_size: sizes[3])
}
"#;

#[test]
fn defaults_come_from_the_embedded_config() {
    let manager = ConfigManager::load_default();
    assert_eq!(manager.last_error(), None);
    let config = manager.config();
    assert_eq!(config.theme, "dark");
    assert_eq!(
        config.keybindings.get("space g").map(String::as_str),
        Some("plugin.git_status")
    );
    assert_eq!(config.plugins, EditorConfig::default().plugins);
}

#[test]
fn valid_configs_replace_settings_and_keybindings() {
    let mut manager = ConfigManager::load_default();
    let generation = manager.generation();
    let config = manager.reload_from_str(CUSTOM).unwrap();
    assert_eq!(config.theme, "light");
    assert_eq!(config.font_size, 16);
    assert_eq!(config.tab_width, 4, "unset fields keep Morrow defaults");
    assert_eq!(
        config.keybindings.get("ctrl-s").map(String::as_str),
        Some("save")
    );
    assert_eq!(config.plugins, ["git_status"]);
    assert_eq!(manager.generation(), generation + 1);
}

#[test]
fn impure_or_failing_configs_keep_the_last_valid_config() {
    let mut manager = ConfigManager::load_default();
    manager.reload_from_str(CUSTOM).unwrap();
    let good = manager.config().clone();

    let error = manager.reload_from_str(IMPURE).unwrap_err();
    assert!(error.contains("must be pure"), "{error}");
    assert!(error.contains("editor.set_status"), "{error}");
    assert_eq!(manager.config(), &good);
    assert_eq!(manager.last_error(), Some(error.as_str()));

    let error = manager.reload_from_str(TRAPS).unwrap_err();
    assert!(error.contains("evaluation failed"), "{error}");
    assert_eq!(manager.config(), &good);

    let error = manager.reload_from_str("pub fn config( {").unwrap_err();
    assert!(error.contains("compile error"), "{error}");
    assert_eq!(manager.config(), &good);

    manager.reload_from_str(CUSTOM).unwrap();
    assert_eq!(manager.last_error(), None);
}

#[test]
fn file_configs_reload_from_their_path() {
    let dir = TempDir::new("config");
    let path = dir.write("config.mr", CUSTOM);
    let missing = dir.0.join("absent.mr");
    let manager = ConfigManager::load_or_default(&missing);
    assert_eq!(manager.config().theme, "dark");
    assert_eq!(manager.last_error(), None);

    let mut manager = ConfigManager::load_or_default(&path);
    assert_eq!(manager.config().theme, "light");
    assert_eq!(manager.path(), Some(path.as_path()));

    std::fs::write(&path, IMPURE).unwrap();
    assert!(manager.reload().is_err());
    assert_eq!(manager.config().theme, "light");

    std::fs::write(&path, CUSTOM.replace("light", "solarized")).unwrap();
    assert_eq!(manager.reload().unwrap().theme, "solarized");
}
