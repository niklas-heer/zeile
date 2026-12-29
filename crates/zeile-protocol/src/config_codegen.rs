//! Turn an [`EditorConfig`] back into Morrow `config.mr` source.
//!
//! The Config Studio changes settings on an `EditorConfig` value; this module writes that
//! value out as the pure Morrow program a person would write by hand, so the same file can
//! be edited in the Studio or as source.
//!
//! - [`render_config_mr`] produces the source.
//! - [`render_and_verify_config_mr`] also loads the result through [`eval_config`] and
//!   checks it evaluates back to the same config, so nothing unverified reaches disk.
//! - [`write_config_mr_atomic`] verifies, then replaces the file in one rename.
//!
//! The generated file sets every catalog setting ([`crate::SETTINGS_CATALOG`]) explicitly,
//! grouped by category. `plugins`, `keybindings`, `custom_themes`, `replacements`, and
//! `layout` appear only when they differ from the `editor.EditorConfig` defaults, and a
//! custom theme or layout lists only the fields it changes.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::abi::{EditorConfig, EditorLayout, ThemeDef};
use crate::settings::{SettingCategory, SettingControl, Slot, slot};
use crate::sources::{eval_config, validate_config};
use crate::style::{Prop, StyleRule, StyleSheet};

/// Widest line a list is kept on before it is broken into one item per line.
const MAX_LINE_WIDTH: usize = 96;

const HEADER: &str = "\
import editor

/// Zeile user configuration.
///
/// The Config Studio rewrites this whole file whenever you change a setting there, so
/// comments and helper code you add by hand last only until then. Zeile reloads the file
/// when it changes on disk; if it fails to load, the previous settings stay active.
///
/// `config()` must stay pure: it builds values and never calls an `editor.*` function.
/// `pure` makes the compiler check that, and the ranged settings (`font_size`,
/// `tab_width`, ...) only accept values inside the range their comment names.

pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(
";

/// The export line [`render_config_mr`] wrote before it declared `config()` `pure`. Files
/// with it still count as rendered, so the Config Studio keeps managing them.
const LEGACY_EXPORT_LINE: &str = "pub fn config() -> editor.EditorConfig {";

/// The export line [`render_config_mr`] writes today.
const EXPORT_LINE: &str = "pub pure fn config() -> editor.EditorConfig {";

/// Render `cfg` as a complete, pure `config.mr`.
///
/// The output is deterministic: equal configs render to identical text. Use
/// [`render_and_verify_config_mr`] before writing it anywhere.
pub fn render_config_mr(cfg: &EditorConfig) -> String {
    let mut out = String::from(HEADER);
    let mut first_section = true;
    let mut section = |out: &mut String, comment: &str| {
        if !std::mem::take(&mut first_section) {
            out.push('\n');
        }
        let _ = writeln!(out, "        // {comment}");
    };

    for category in SettingCategory::ALL {
        section(&mut out, category.label());
        for setting in category.settings() {
            let Some(value) = slot(cfg, setting.id) else {
                continue;
            };
            let field = setting.mr_field;
            let value = match value {
                Slot::Bool(on) => on.to_string(),
                Slot::Int(n) => n.to_string(),
                Slot::Str(s) => string_literal(s),
                Slot::Argv(args) => string_list(args, 8, field.len() + 2),
            };
            let _ = write!(out, "        {field}: {value},");
            if let Some(hint) = value_hint(setting.control) {
                let _ = write!(out, " // {hint}");
            }
            out.push('\n');
        }
    }

    if cfg.plugins != EditorConfig::default().plugins {
        section(&mut out, "Plugins loaded at startup");
        let plugins = string_list(&cfg.plugins, 8, "plugins: ".len());
        let _ = writeln!(out, "        plugins: {plugins},");
    }

    if !cfg.keybindings.is_empty() {
        section(
            &mut out,
            "Key bindings, applied on top of the keymap chosen above",
        );
        out.push_str("        keybindings: [\n");
        for (keys, command) in &cfg.keybindings {
            let _ = writeln!(
                out,
                "            {}: {},",
                string_literal(keys),
                string_literal(command)
            );
        }
        out.push_str("        ],\n");
    }

    if !cfg.custom_themes.is_empty() {
        section(
            &mut out,
            "Your own themes; select one by name with `theme`. Unset colors keep the defaults",
        );
        out.push_str("        custom_themes: [\n");
        for theme in &cfg.custom_themes {
            render_theme(&mut out, theme);
        }
        out.push_str("        ],\n");
    }

    if !cfg.replacements.is_empty() {
        section(
            &mut out,
            "Plugin panels shown in place of built-in surfaces, as surface: plugin",
        );
        out.push_str("        replacements: [\n");
        for (surface, plugin) in &cfg.replacements {
            let _ = writeln!(
                out,
                "            {}: {},",
                string_literal(surface),
                string_literal(plugin)
            );
        }
        out.push_str("        ],\n");
    }

    if cfg.layout != EditorLayout::default() {
        section(
            &mut out,
            "Window layout: bar positions, where the sidebar docks and its size, a panel mounted at startup",
        );
        render_layout(&mut out, &cfg.layout);
    }

    if !cfg.style.is_empty() {
        section(
            &mut out,
            "Your own look on top of the theme. `zeile live api style` lists what a rule can name",
        );
        let _ = writeln!(out, "        style: {},", style_literal(&cfg.style, 8));
    }

    out.push_str("    )\n}\n");
    out
}

/// Render `cfg`, load the result as a real `config.mr`, and return the source only if it
/// is pure, valid Morrow that evaluates back to exactly `cfg`.
///
/// A config [`eval_config`] would reject (an unknown `keymap`, a broken custom theme) is
/// reported with the same message a hand-written config gets.
pub fn render_and_verify_config_mr(cfg: &EditorConfig) -> Result<String, String> {
    validate_config(cfg).map_err(|e| e.to_string())?;
    let source = render_config_mr(cfg);
    let parsed =
        eval_config(&source).map_err(|e| format!("the generated config.mr does not load: {e}"))?;
    if parsed == *cfg {
        Ok(source)
    } else {
        Err(format!(
            "the generated config.mr does not evaluate back to the same settings (differs in: {})",
            differing_fields(cfg, &parsed)
        ))
    }
}

/// Verify `cfg` with [`render_and_verify_config_mr`], then write it to `path` and return
/// the written source.
///
/// Missing parent directories are created. The source goes to a temporary file next to
/// `path` and is renamed over it, so `path` always holds either the old or the new
/// complete file; a failure at any step leaves the old one untouched. A `path` that is a
/// symbolic link keeps pointing at its target, which is the file replaced.
pub fn write_config_mr_atomic(path: &Path, cfg: &EditorConfig) -> Result<String, String> {
    let source = render_and_verify_config_mr(cfg)?;
    write_file_atomic(path, source.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(source)
}

/// Whether `source` is exactly what [`render_config_mr`] writes for the config it
/// evaluates to, or what it wrote before `config()` was declared `pure`.
///
/// `false` means the file was written or edited by hand (or does not load), so rewriting
/// it from an `EditorConfig` would discard its comments and helper code.
pub fn is_rendered_config_mr(source: &str) -> bool {
    eval_config(source).is_ok_and(|cfg| {
        let rendered = render_config_mr(&cfg);
        rendered == source || rendered.replacen(EXPORT_LINE, LEGACY_EXPORT_LINE, 1) == source
    })
}

/// A trailing comment naming the values a setting accepts, when that is not obvious.
fn value_hint(control: SettingControl) -> Option<String> {
    match control {
        SettingControl::Stepper {
            min, max, unit: "", ..
        } => Some(format!("{min} to {max}")),
        SettingControl::Stepper { min, max, unit, .. } => Some(format!("{min} to {max} {unit}")),
        SettingControl::Choice(options) => Some(options.join(", ")),
        SettingControl::FontPicker => Some("\"auto\" or an installed font family".to_owned()),
        SettingControl::Text => Some("a program and its leading arguments".to_owned()),
        SettingControl::Toggle | SettingControl::ThemePicker => None,
    }
}

/// One `editor.ThemeDef(...)` list item, naming only what differs from the defaults.
fn render_theme(out: &mut String, theme: &ThemeDef) {
    let defaults = ThemeDef::default();
    let mut fields = vec![("name", string_literal(&theme.name))];
    if theme.is_light != defaults.is_light {
        fields.push(("is_light", theme.is_light.to_string()));
    }
    for ((field, color), (_, default)) in theme.colors().into_iter().zip(defaults.colors()) {
        if color != default {
            fields.push((field, string_literal(color)));
        }
    }
    if !theme.style.is_empty() {
        fields.push(("style", style_literal(&theme.style, 16)));
    }
    if let [(field, value)] = fields.as_slice() {
        let _ = writeln!(out, "            editor.ThemeDef({field}: {value}),");
        return;
    }
    out.push_str("            editor.ThemeDef(\n");
    for (field, value) in fields {
        let _ = writeln!(out, "                {field}: {value},");
    }
    out.push_str("            ),\n");
}

/// `editor.StyleSheet(...)` for a field that sits `indent` columns in.
fn style_literal(style: &StyleSheet, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = String::from("editor.StyleSheet(\n");
    if !style.tokens.is_empty() {
        let _ = writeln!(out, "{pad}    tokens: [");
        for (name, value) in &style.tokens {
            let (name, value) = (string_literal(name), string_literal(value));
            let _ = writeln!(out, "{pad}        {name}: {value},");
        }
        let _ = writeln!(out, "{pad}    ],");
    }
    if !style.rules.is_empty() {
        let _ = writeln!(out, "{pad}    rules: [");
        for rule in &style.rules {
            let _ = writeln!(out, "{pad}        {},", rule_literal(rule));
        }
        let _ = writeln!(out, "{pad}    ],");
    }
    let _ = write!(out, "{pad})");
    out
}

/// One rule as Morrow source, naming only what it changes. Also what "Copy as Morrow" copies.
#[must_use]
pub fn rule_literal(rule: &StyleRule) -> String {
    let mut out = format!("editor.StyleRule(part: {}", string_literal(&rule.part));
    if !rule.state.is_empty() {
        let _ = write!(out, ", state: {}", string_literal(&rule.state));
    }
    for prop in Prop::ALL {
        if let Some(value) = rule.get(*prop) {
            let value = if prop.range().is_some() {
                value
            } else {
                string_literal(&value)
            };
            let _ = write!(out, ", {}: {value}", prop.id());
        }
    }
    out.push(')');
    out
}

/// The `layout: editor.EditorLayout(...)` field, naming only what differs from the defaults.
fn render_layout(out: &mut String, layout: &EditorLayout) {
    let defaults = EditorLayout::default();
    let bar = |p: crate::abi::BarPosition| format!("editor.BarPosition::{}", p.name());
    let mut fields: Vec<(&str, String)> = Vec::new();
    if layout.toolbar != defaults.toolbar {
        fields.push(("toolbar", bar(layout.toolbar)));
    }
    if layout.status != defaults.status {
        fields.push(("status", bar(layout.status)));
    }
    if layout.tabs != defaults.tabs {
        fields.push(("tabs", bar(layout.tabs)));
    }
    if layout.breadcrumb != defaults.breadcrumb {
        fields.push(("breadcrumb", layout.breadcrumb.to_string()));
    }
    if layout.sidebar != defaults.sidebar {
        fields.push((
            "sidebar",
            format!("editor.SidebarSide::{}", layout.sidebar.name()),
        ));
    }
    if layout.sidebar_width != defaults.sidebar_width {
        fields.push(("sidebar_width", layout.sidebar_width.to_string()));
    }
    if layout.rail_switcher != defaults.rail_switcher {
        fields.push(("rail_switcher", layout.rail_switcher.to_string()));
    }
    if layout.sidebar_panel != defaults.sidebar_panel {
        fields.push(("sidebar_panel", string_literal(&layout.sidebar_panel)));
    }
    if !layout.panels.is_empty() {
        let pairs = layout
            .panels
            .iter()
            .map(|(name, side)| {
                format!(
                    "{}: editor.SidebarSide::{}",
                    string_literal(name),
                    side.name()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        fields.push(("panels", format!("[{pairs}]")));
    }
    if layout.sidebar_height != defaults.sidebar_height {
        fields.push(("sidebar_height", layout.sidebar_height.to_string()));
    }
    out.push_str("        layout: editor.EditorLayout(\n");
    for (field, value) in fields {
        let _ = writeln!(out, "            {field}: {value},");
    }
    out.push_str("        ),\n");
}

/// A `List<String>` literal. It stays on one line when that fits after `prefix_len`
/// columns of field name at `indent`; otherwise each item gets its own line.
fn string_list(items: &[String], indent: usize, prefix_len: usize) -> String {
    let literals: Vec<String> = items.iter().map(|item| string_literal(item)).collect();
    let inline = format!("[{}]", literals.join(", "));
    // One more column for the comma that follows the list.
    if indent + prefix_len + inline.chars().count() < MAX_LINE_WIDTH {
        return inline;
    }
    let mut out = String::from("[\n");
    for literal in literals {
        let _ = writeln!(out, "{:width$}{literal},", "", width = indent + 4);
    }
    let _ = write!(out, "{:indent$}]", "");
    out
}

/// `value` as a Morrow string literal.
///
/// Backslash, double quote, newline, carriage return, tab, and NUL use their short
/// escapes. Other control characters and invisible characters that change how a line
/// reads (line separators, bidirectional controls, the byte order mark) are written as
/// `\u{..}`, so the generated file always shows what it contains.
fn string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if needs_unicode_escape(c) => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const fn needs_unicode_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// Names of the fields in which `a` and `b` differ, for an error message.
fn differing_fields(a: &EditorConfig, b: &EditorConfig) -> String {
    let (Ok(serde_json::Value::Object(a)), Ok(serde_json::Value::Object(b))) =
        (serde_json::to_value(a), serde_json::to_value(b))
    else {
        return "unknown fields".to_owned();
    };
    let names: Vec<&str> = a
        .iter()
        .filter(|(name, value)| b.get(*name) != Some(*value))
        .map(|(name, _)| name.as_str())
        .collect();
    names.join(", ")
}

/// Replace `path` with `contents` through a temporary sibling file and one rename.
pub fn write_file_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    // Replace what a symlink points at, not the link, so a linked config stays linked.
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
        }
        _ => path.to_owned(),
    };
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy()
        .into_owned();
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&dir)?;

    let (temp, mut file) = create_temp_file(&dir, &name)?;
    let written = (|| {
        file.write_all(contents)?;
        if let Ok(existing) = fs::metadata(&target) {
            file.set_permissions(existing.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &target)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    // Make the rename itself durable where the platform lets a directory be synced.
    if let Ok(dir) = fs::File::open(&dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Create a new, uniquely named hidden file in `dir` for the replacement of `name`.
fn create_temp_file(dir: &Path, name: &str) -> io::Result<(PathBuf, fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".{name}.{pid}.{n}.tmp"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            // A leftover from an earlier process with the same id: take the next name.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1024 => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CapabilitySummary;
    use crate::settings::SETTINGS_CATALOG;
    use crate::sources::{CONFIG_EXPORT, DEFAULT_CONFIG_MR, compile_module};

    /// A fresh, empty directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("zeile-protocol-{}-{label}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    /// Sorted names of everything in `dir`.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Two rules, one with every kind of value, and a token.
    fn sheet(part: &str) -> StyleSheet {
        let caret = StyleRule {
            part: "editor.caret".to_owned(),
            state: "insert".to_owned(),
            bg: "$brand/60".to_owned(),
            shape: "bar".to_owned(),
            width: 3,
            motion_ms: 0,
            ..StyleRule::default()
        };
        let text = StyleRule {
            part: part.to_owned(),
            italic: 1,
            ..StyleRule::default()
        };
        StyleSheet {
            tokens: [("brand".to_owned(), "#ff8800".to_owned())].into(),
            rules: vec![caret, text],
        }
    }

    /// A config that changes every field and uses every character that needs escaping.
    fn customized() -> EditorConfig {
        let mut config = EditorConfig {
            theme: "midnight".to_owned(),
            font_size: 16,
            line_height_pct: 160,
            tab_width: 2,
            show_line_numbers: false,
            markdown_live_conceal: false,
            plugins: vec!["git_status".to_owned(), "outline".to_owned()],
            keymap: "neovim".to_owned(),
            custom_themes: vec![
                ThemeDef {
                    name: "midnight".to_owned(),
                    bg: "#0b0d12".to_owned(),
                    accent: "#ff9e64".to_owned(),
                    ..ThemeDef::default()
                },
                ThemeDef {
                    name: "paper".to_owned(),
                    is_light: true,
                    bg: "#fbf7ee".to_owned(),
                    bg_elevated: "#f3eee2".to_owned(),
                    bg_panel: "#efe9da".to_owned(),
                    bg_selection: "#dfd6bf".to_owned(),
                    border: "#d6ccb4".to_owned(),
                    fg: "#2b2a27".to_owned(),
                    fg_muted: "#7a7566".to_owned(),
                    accent: "#b4571b".to_owned(),
                    caret: "#b4571b".to_owned(),
                    green: "#4f7a28".to_owned(),
                    yellow: "#a87608".to_owned(),
                    red: "#b3312d".to_owned(),
                    blue: "#2f6aa8".to_owned(),
                    purple: "#7c4fa3".to_owned(),
                    cyan: "#2a7f86".to_owned(),
                    orange: "#c0621c".to_owned(),
                    style: sheet("syntax.comment"),
                },
                ThemeDef {
                    name: "plain".to_owned(),
                    ..ThemeDef::default()
                },
            ],
            minimal_chrome: true,
            zen_width: 900,
            agent_command: vec![
                "claude".to_owned(),
                "-p".to_owned(),
                "--append-system-prompt".to_owned(),
                "Say \"done\" when finished; keep C:\\paths\\ intact.".to_owned(),
            ],
            relative_numbers: true,
            indent_guides: false,
            caret_glide: false,
            whichkey_delay_ms: 450,
            dev_stats: true,
            font_family: "JetBrainsMono Nerd Font".to_owned(),
            ui_font_family: "Inter \"Display\"".to_owned(),
            ligatures: false,
            nerd_font: false,
            style: sheet("markup.bold"),
            layout: crate::abi::EditorLayout {
                toolbar: crate::abi::BarPosition::Bottom,
                status: crate::abi::BarPosition::Top,
                tabs: crate::abi::BarPosition::Hidden,
                breadcrumb: false,
                sidebar: crate::abi::SidebarSide::Floating,
                sidebar_width: 400,
                rail_switcher: false,
                sidebar_panel: "outline".to_owned(),
                sidebar_height: 300,
                panels: [("diagnostics".into(), crate::abi::SidebarSide::Left)].into(),
            },
            ..EditorConfig::default()
        };
        config.keybindings.extend(
            [
                ("space g", "plugin.git_status"),
                ("ctrl-s", "save"),
                ("\"", "select_register"),
                ("\\", "split \"right\""),
                ("space n\tt", "line one\nline two\r\n"),
                ("{braces}", "f\"{not} interpolated\""),
                (
                    "unicode",
                    "Rosé Pine 🌲 \u{feff}\u{202e}\u{2028}\u{7f}\0\u{1b}",
                ),
            ]
            .map(|(keys, command)| (keys.to_owned(), command.to_owned())),
        );
        config.replacements.extend(
            [("start", "dashboard"), ("git", "mygit")]
                .map(|(surface, plugin)| (surface.to_owned(), plugin.to_owned())),
        );
        config
    }

    #[test]
    fn default_config_round_trips() {
        let config = EditorConfig::default();
        let source = render_and_verify_config_mr(&config).expect("verifies");
        assert_eq!(eval_config(&source).expect("evaluates"), config);
        assert_eq!(source, render_config_mr(&config), "rendering is stable");
        assert!(source.starts_with("import editor\n"), "{source}");
        assert!(source.contains("pub pure fn config() -> editor.EditorConfig {"));
        // Collections equal to the record defaults are left to those defaults.
        for field in [
            "plugins:",
            "keybindings:",
            "custom_themes:",
            "replacements:",
            "layout:",
        ] {
            assert!(!source.contains(field), "{field} in\n{source}");
        }
    }

    #[test]
    fn a_layout_writes_only_the_fields_it_changes_and_round_trips() {
        let config = EditorConfig {
            layout: EditorLayout {
                sidebar: crate::abi::SidebarSide::Left,
                status: crate::abi::BarPosition::Hidden,
                ..EditorLayout::default()
            },
            ..EditorConfig::default()
        };
        let source = render_and_verify_config_mr(&config).expect("verifies");
        assert!(
            source.contains(
                "        layout: editor.EditorLayout(\n            \
                 status: editor.BarPosition::Hidden,\n            \
                 sidebar: editor.SidebarSide::Left,\n        ),\n"
            ),
            "{source}"
        );
        assert!(!source.contains("toolbar:"), "{source}");
        assert!(is_rendered_config_mr(&source));

        let bad = EditorConfig {
            layout: EditorLayout {
                sidebar_panel: "Not A Plugin".to_owned(),
                ..EditorLayout::default()
            },
            ..EditorConfig::default()
        };
        let err = render_and_verify_config_mr(&bad).expect_err("rejected before writing");
        assert!(err.contains("sidebar_panel"), "{err}");
    }

    #[test]
    fn a_hand_written_layout_with_an_unknown_position_does_not_compile() {
        let source = "import editor\n\npub pure fn config() -> editor.EditorConfig {\n    \
                      editor.EditorConfig(layout: editor.EditorLayout(toolbar: \
                      editor.BarPosition::Left))\n}\n";
        assert!(eval_config(source).is_err());
        let narrow = "import editor\n\npub pure fn config() -> editor.EditorConfig {\n    \
                      editor.EditorConfig(layout: editor.EditorLayout(sidebar_width: 90))\n}\n";
        let err = eval_config(narrow).expect_err("refined width").to_string();
        assert!(err.contains("sidebar_width"), "{err}");
        let low = "import editor\n\npub pure fn config() -> editor.EditorConfig {\n    \
                   editor.EditorConfig(layout: editor.EditorLayout(sidebar_height: 50))\n}\n";
        let err = eval_config(low).expect_err("refined height").to_string();
        assert!(err.contains("sidebar_height"), "{err}");
    }

    #[test]
    fn every_dock_side_loads_from_a_hand_written_layout() {
        use crate::abi::SidebarSide;
        for side in SidebarSide::ALL {
            let source = format!(
                "import editor\n\npub pure fn config() -> editor.EditorConfig {{\n    \
                 editor.EditorConfig(layout: editor.EditorLayout(sidebar: \
                 editor.SidebarSide::{}, sidebar_height: 400))\n}}\n",
                side.name()
            );
            let config = eval_config(&source).expect("loads");
            assert_eq!(config.layout.sidebar, *side);
            assert_eq!(config.layout.sidebar_height, 400);
        }
    }

    #[test]
    fn embedded_default_config_round_trips_with_its_keybindings() {
        let config = eval_config(DEFAULT_CONFIG_MR).expect("evaluates");
        assert!(!config.keybindings.is_empty());
        let source = render_and_verify_config_mr(&config).expect("verifies");
        assert!(source.contains("            \"space f\": \"file_picker\",\n"));
    }

    #[test]
    fn customized_config_round_trips() {
        let original = customized();
        let source = render_and_verify_config_mr(&original).expect("verifies");
        let parsed = eval_config(&source).expect("evaluates");
        assert_eq!(parsed, original);

        for line in [
            "        theme: \"midnight\",\n",
            "        keymap: \"neovim\", // helix, neovim, emacs, doom, vscode, zed\n",
            "        font_family: \"JetBrainsMono Nerd Font\", // \"auto\" or an installed font family\n",
            "        ui_font_family: \"Inter \\\"Display\\\"\", // \"auto\" or an installed font family\n",
            "        font_size: 16, // 10 to 28 pt\n",
            "        line_height_pct: 160, // 115 to 200 %\n",
            "        ligatures: false,\n",
            "        nerd_font: false,\n",
            "        show_line_numbers: false,\n",
            "        plugins: [\"git_status\", \"outline\"],\n",
            "            \"\\\\\": \"split \\\"right\\\"\",\n",
            "            \"space n\\tt\": \"line one\\nline two\\r\\n\",\n",
            "            editor.ThemeDef(name: \"plain\"),\n",
            "        replacements: [\n            \"git\": \"mygit\",\n            \"start\": \"dashboard\",\n        ],\n",
            "                is_light: true,\n",
            "            \"Say \\\"done\\\" when finished; keep C:\\\\paths\\\\ intact.\",\n",
        ] {
            assert!(source.contains(line), "missing {line:?} in\n{source}");
        }
        // The first theme names only the two colors it changes.
        let midnight = "            editor.ThemeDef(\n                name: \"midnight\",\n                bg: \"#0b0d12\",\n                accent: \"#ff9e64\",\n            ),\n";
        assert!(source.contains(midnight), "{source}");
        // Invisible characters are spelled out, never written raw.
        assert!(source.contains("\\u{feff}\\u{202e}\\u{2028}\\u{7f}\\0\\u{1b}"));
        assert!(source.contains("Rosé Pine 🌲"));
        assert!(!source.contains(['\u{feff}', '\u{202e}', '\u{2028}', '\u{7f}', '\0']));
    }

    #[test]
    fn generated_source_is_pure() {
        for config in [EditorConfig::default(), customized()] {
            let source = render_config_mr(&config);
            let module = compile_module(&source, false).expect("compiles");
            assert!(CapabilitySummary::for_exports(&module.program, &[CONFIG_EXPORT]).is_pure());
        }
    }

    #[test]
    fn every_catalog_setting_is_written() {
        let source = render_config_mr(&EditorConfig::default());
        for setting in SETTINGS_CATALOG {
            let needle = format!("\n        {}: ", setting.mr_field);
            assert_eq!(source.matches(&needle).count(), 1, "{}", setting.mr_field);
        }
        for category in SettingCategory::ALL {
            assert!(source.contains(&format!("        // {}\n", category.label())));
        }
    }

    #[test]
    fn each_changed_setting_round_trips_on_its_own() {
        // Change one field at a time so a field that is dropped or mixed up is named.
        let custom = customized();
        let (Ok(serde_json::Value::Object(base)), Ok(serde_json::Value::Object(changed))) = (
            serde_json::to_value(EditorConfig::default()),
            serde_json::to_value(&custom),
        ) else {
            panic!("EditorConfig serializes as an object");
        };
        for (field, value) in &changed {
            assert_ne!(base.get(field), Some(value), "customized() changes {field}");
            let mut json = base.clone();
            json.insert(field.clone(), value.clone());
            let config: EditorConfig =
                serde_json::from_value(serde_json::Value::Object(json)).unwrap();
            let source = render_and_verify_config_mr(&config)
                .unwrap_or_else(|e| panic!("{field} does not round-trip: {e}"));
            assert_eq!(eval_config(&source).unwrap(), config, "{field}");
        }
    }

    #[test]
    fn empty_collections_that_differ_from_the_defaults_are_written() {
        let config = EditorConfig {
            plugins: Vec::new(),
            ..EditorConfig::default()
        };
        let source = render_and_verify_config_mr(&config).expect("verifies");
        assert!(source.contains("        plugins: [],\n"), "{source}");
        assert!(eval_config(&source).unwrap().plugins.is_empty());
    }

    #[test]
    fn replacements_round_trip_and_unknown_surfaces_are_refused() {
        let mut config = EditorConfig::default();
        config
            .replacements
            .insert("settings".to_owned(), "my_settings".to_owned());
        config
            .replacements
            .insert("command_palette".to_owned(), "my_palette".to_owned());
        let source = render_and_verify_config_mr(&config).expect("verifies");
        assert_eq!(eval_config(&source).expect("evaluates"), config);

        config
            .replacements
            .insert("permission".to_owned(), "palette".to_owned());
        let error = render_and_verify_config_mr(&config).unwrap_err();
        assert!(error.contains("unknown surface `permission`"), "{error}");

        config.replacements.remove("permission");
        config
            .replacements
            .insert("git".to_owned(), "../escape".to_owned());
        let error = render_and_verify_config_mr(&config).unwrap_err();
        assert!(error.contains("is not a plugin name"), "{error}");
    }

    #[test]
    fn long_lists_break_one_item_per_line() {
        let mut config = EditorConfig::default();
        config.plugins.reverse();
        let source = render_and_verify_config_mr(&config).expect("verifies");
        let items: String = config
            .plugins
            .iter()
            .map(|name| format!("            \"{name}\",\n"))
            .collect();
        assert!(
            source.contains(&format!("        plugins: [\n{items}        ],")),
            "{source}"
        );
        for line in source.lines().filter(|line| !line.contains("//")) {
            assert!(line.chars().count() <= MAX_LINE_WIDTH, "{line}");
        }
    }

    #[test]
    fn configs_the_loader_rejects_are_not_rendered_as_verified() {
        let bad_keymap = EditorConfig {
            keymap: "neovm".to_owned(),
            ..EditorConfig::default()
        };
        let error = render_and_verify_config_mr(&bad_keymap).unwrap_err();
        assert!(error.contains("unknown keymap `neovm`"), "{error}");

        let bad_theme = EditorConfig {
            custom_themes: vec![ThemeDef {
                name: "Not A Name".to_owned(),
                ..ThemeDef::default()
            }],
            ..EditorConfig::default()
        };
        let error = render_and_verify_config_mr(&bad_theme).unwrap_err();
        assert!(error.contains("custom_themes[0]"), "{error}");
    }

    #[test]
    fn files_rendered_before_config_was_pure_still_count_as_rendered() {
        let current = render_config_mr(&customized());
        let legacy = current.replacen(EXPORT_LINE, LEGACY_EXPORT_LINE, 1);
        assert_ne!(legacy, current);
        assert_eq!(eval_config(&legacy), eval_config(&current));
        assert!(is_rendered_config_mr(&legacy));
        // A legacy header on an otherwise edited file is still hand-written.
        assert!(!is_rendered_config_mr(
            &legacy.replace("// Typography", "// Fonts")
        ));
    }

    #[test]
    fn out_of_range_settings_are_refused_with_the_range() {
        for (config, headline) in [
            (
                EditorConfig {
                    font_size: 40,
                    ..EditorConfig::default()
                },
                "font_size must be between 10 and 28 pt",
            ),
            (
                EditorConfig {
                    tab_width: 0,
                    ..EditorConfig::default()
                },
                "tab_width must be between 1 and 16 spaces",
            ),
            (
                EditorConfig {
                    zen_width: 200,
                    ..EditorConfig::default()
                },
                "zen_width must be between 400 and 1600 px",
            ),
        ] {
            let error = render_and_verify_config_mr(&config).unwrap_err();
            assert!(error.contains("does not load"), "{error}");
            assert!(error.contains(headline), "{error}");
        }
    }

    #[test]
    fn every_stepper_bound_renders_to_a_config_that_loads() {
        for setting in SETTINGS_CATALOG {
            let SettingControl::Stepper { min, max, .. } = setting.control else {
                continue;
            };
            for bound in [min, max] {
                let mut config = EditorConfig::default();
                config
                    .apply_setting(setting.id, &crate::SettingValue::Int(bound))
                    .unwrap_or_else(|e| panic!("{}: {e}", setting.id));
                render_and_verify_config_mr(&config)
                    .unwrap_or_else(|e| panic!("{} = {bound}: {e}", setting.id));
            }
        }
    }

    #[test]
    fn rendered_sources_are_recognized_and_hand_written_ones_are_not() {
        assert!(is_rendered_config_mr(&render_config_mr(&customized())));
        assert!(!is_rendered_config_mr(DEFAULT_CONFIG_MR));
        assert!(!is_rendered_config_mr("not morrow"));
        let edited =
            render_config_mr(&EditorConfig::default()).replace("// Typography", "// Fonts");
        assert!(eval_config(&edited).is_ok());
        assert!(!is_rendered_config_mr(&edited));
    }

    #[test]
    fn atomic_write_creates_directories_and_replaces_the_file() {
        let dir = TempDir::new("codegen");
        let parent = dir.0.join("nested").join("zeile");
        let path = parent.join("config.mr");

        let first = write_config_mr_atomic(&path, &EditorConfig::default()).expect("writes");
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        assert_eq!(eval_config(&first).unwrap(), EditorConfig::default());

        let custom = customized();
        let second = write_config_mr_atomic(&path, &custom).expect("overwrites");
        assert_ne!(first, second);
        let on_disk = fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, second);
        assert_eq!(eval_config(&on_disk).unwrap(), custom);
        assert_eq!(entries(&parent), ["config.mr"], "no temp file is left");
    }

    #[test]
    fn failed_writes_leave_the_existing_file_untouched() {
        let dir = TempDir::new("codegen-fail");
        let path = dir.0.join("config.mr");
        let good = write_config_mr_atomic(&path, &EditorConfig::default()).expect("writes");

        // A config that does not verify is never written.
        let invalid = EditorConfig {
            keymap: "neovm".to_owned(),
            ..EditorConfig::default()
        };
        assert!(write_config_mr_atomic(&path, &invalid).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), good);

        // Neither is one whose rename cannot succeed: the destination is a directory.
        let occupied = dir.0.join("occupied.mr");
        fs::create_dir_all(occupied.join("child")).unwrap();
        let error = write_config_mr_atomic(&occupied, &customized()).unwrap_err();
        assert!(error.contains("occupied.mr"), "{error}");
        assert!(occupied.join("child").is_dir());
        assert_eq!(
            entries(&dir.0),
            ["config.mr", "occupied.mr"],
            "the temp file is removed after a failed rename"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_keeps_symlinks_and_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("codegen-link");
        let real_dir = dir.0.join("dotfiles");
        fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("config.mr");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.0.join("config.mr");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let source = write_config_mr_atomic(&link, &customized()).expect("writes");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), source);
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(entries(&real_dir), ["config.mr"]);
    }

    #[test]
    fn string_literals_escape_what_morrow_requires() {
        assert_eq!(string_literal("plain"), "\"plain\"");
        assert_eq!(string_literal("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(string_literal("\n\r\t\0"), "\"\\n\\r\\t\\0\"");
        assert_eq!(string_literal("\u{1b}\u{85}"), "\"\\u{1b}\\u{85}\"");
        assert_eq!(string_literal("{x} é 🌲"), "\"{x} é 🌲\"");
    }
}
