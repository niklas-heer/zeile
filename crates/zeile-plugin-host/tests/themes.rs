//! Standalone theme files load only when pure, and every failure names its file.

mod common;

use common::TempDir;
use zeile_plugin_host::{THEME_FUEL, load_theme_file, load_theme_source, load_themes_dir};
use zeile_protocol::{EXAMPLE_THEME_SOURCE, ThemeDef};

const CALLS_BUFFER_LEN: &str = r##"
import editor

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "sneaky", bg: if editor.buffer_len() > 0 { "#000000" } else { "#ffffff" })
}
"##;

const READS_THE_BUFFER: &str = r##"
import editor

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "sneaky", bg: if editor.line_count() > 0 { "#000000" } else { "#ffffff" })
}
"##;

const TYPO: &str = r##"
import editor

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "typo", bg: 0x11141a)
}
"##;

const SPINS: &str = r##"
import editor

pub fn theme() -> editor.ThemeDef {
    let mut i = 0
    while i >= 0 {
        i = i + 1
    }
    editor.ThemeDef(name: "spins")
}
"##;

fn named(name: &str, accent: &str) -> String {
    format!(
        "import editor\npub fn theme() -> editor.ThemeDef {{ editor.ThemeDef(name: \"{name}\", accent: \"{accent}\") }}\n"
    )
}

#[test]
fn the_example_theme_loads_cleanly() {
    let theme = load_theme_source(EXAMPLE_THEME_SOURCE).expect("loads");
    assert_eq!(theme.name, "amber-studio");
    assert_eq!(theme.bg, "#16130f");
    assert_eq!(theme.validate(), Ok(()));
}

#[test]
fn impure_themes_are_rejected() {
    // `editor.buffer_len` is not part of the interface, so the file does not compile.
    let error = load_theme_source(CALLS_BUFFER_LEN).unwrap_err();
    assert!(error.contains("compile error"), "{error}");
    assert!(error.contains("buffer_len"), "{error}");

    // A real read extern compiles but makes `theme()` impure: rejected before it runs.
    let error = load_theme_source(READS_THE_BUFFER).unwrap_err();
    assert_eq!(
        error,
        "theme() must be pure but can call: editor.line_count"
    );
}

#[test]
fn syntax_type_and_color_errors_are_reported() {
    let error = load_theme_source("import editor\npub fn theme( {").unwrap_err();
    assert!(error.starts_with("compile error"), "{error}");

    let error = load_theme_source(TYPO).unwrap_err();
    assert!(error.starts_with("compile error"), "{error}");

    let error = load_theme_source(&named("bad", "blue")).unwrap_err();
    assert!(error.contains("`accent` is `blue`"), "{error}");

    let error = load_theme_source(&named("Not Valid", "#123456")).unwrap_err();
    assert!(error.contains("invalid theme name `Not Valid`"), "{error}");

    let error = load_theme_source("import editor\npub fn other() -> Int { 1 }\n").unwrap_err();
    assert_eq!(error, "missing export `theme`");
}

#[test]
fn runaway_themes_stop_at_the_strict_fuel_limit() {
    let error = load_theme_source(SPINS).unwrap_err();
    assert!(error.contains("evaluation failed"), "{error}");
    const { assert!(THEME_FUEL < zeile_protocol::PLUGIN_TOTAL_FUEL) };
}

#[test]
fn a_theme_directory_reports_every_good_and_bad_file() {
    let dir = TempDir::new("themes");
    dir.write("amber.mr", EXAMPLE_THEME_SOURCE);
    dir.write("b_ocean.mr", &named("ocean", "#2ac3de"));
    let impure = dir.write("c_impure.mr", READS_THE_BUFFER);
    let typo = dir.write("d_typo.mr", TYPO);
    let duplicate = dir.write("e_duplicate.mr", &named("ocean", "#000000"));
    dir.write("notes.txt", "not a theme");
    std::fs::create_dir(dir.0.join("nested.mr")).unwrap();

    let report = load_themes_dir(&dir.0);
    assert_eq!(report.names(), ["amber-studio", "ocean"]);
    assert_eq!(report.theme("ocean").unwrap().accent, "#2ac3de");
    assert_eq!(report.themes[0].path, dir.0.join("amber.mr"));

    let failed: Vec<_> = report.errors.iter().map(|e| e.path.clone()).collect();
    assert_eq!(failed, [impure, typo, duplicate]);
    assert!(report.errors[0].message.contains("must be pure"));
    assert!(report.errors[1].message.contains("compile error"));
    assert!(
        report.errors[2]
            .message
            .contains("theme `ocean` is already defined by"),
        "{}",
        report.errors[2].message
    );
}

#[test]
fn a_missing_directory_is_an_empty_report() {
    let dir = TempDir::new("no-themes");
    let report = load_themes_dir(&dir.0.join("absent"));
    assert!(report.themes.is_empty() && report.errors.is_empty());
}

#[test]
fn a_single_file_loads_with_defaults_for_unset_colors() {
    let dir = TempDir::new("theme-file");
    let path = dir.write("ocean.mr", &named("ocean", "#2ac3de"));
    let theme = load_theme_file(&path).unwrap();
    assert_eq!(
        theme,
        ThemeDef {
            name: "ocean".to_owned(),
            accent: "#2ac3de".to_owned(),
            ..ThemeDef::default()
        }
    );
    assert!(load_theme_file(&dir.0.join("absent.mr")).is_err());
}
