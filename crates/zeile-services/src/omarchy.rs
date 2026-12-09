//! Omarchy live system theme reader.
//!
//! Omarchy keeps the active theme under `~/.local/state/omarchy/current/` (older
//! releases: `~/.config/omarchy/current/`): the name in `theme.name`, the palette in
//! `theme/colors.toml`, and a value in `theme.generation` that changes on every switch.
//! [`parse_omarchy_colors_toml`] maps that palette onto Zeile's theme fields without
//! touching the file system.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// An Omarchy palette mapped onto Zeile's theme fields. Every color is a lowercase
/// `#rrggbb` string.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OmarchyTheme {
    pub name: String,
    pub is_light: bool,
    pub bg: String,
    pub bg_elevated: String,
    pub bg_panel: String,
    pub bg_selection: String,
    pub border: String,
    pub fg: String,
    pub fg_muted: String,
    pub accent: String,
    pub caret: String,
    pub green: String,
    pub yellow: String,
    pub red: String,
    pub blue: String,
    pub purple: String,
    pub cyan: String,
    pub orange: String,
}

/// Parses Omarchy's `colors.toml`.
///
/// `background` and `foreground` are required. Every other key is optional and falls
/// back to a related key: `lighter_background` and `dark_background` to `background`,
/// `muted` to `dark_foreground`, `accent` to `blue`, `cursor` to `accent`, `orange` to
/// `yellow`, and the ANSI colors to the legacy `color1`–`color6` keys, then to a mix of
/// background and foreground. Colors may be `#rgb`, `#rrggbb`, `#rrggbbaa`, `0xrrggbb`,
/// or bare hex.
pub fn parse_omarchy_colors_toml(name: &str, toml_src: &str) -> Result<OmarchyTheme, String> {
    let table: toml::Table = toml_src
        .parse()
        .map_err(|e: toml::de::Error| format!("colors.toml: {}", e.message()))?;
    let color = |key: &str| -> Option<String> {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .and_then(normalize_hex)
    };
    let first = |keys: &[&str]| keys.iter().find_map(|k| color(k));

    let bg = first(&["background", "color0"]).ok_or("colors.toml: missing `background`")?;
    let fg = first(&["foreground", "color7"]).ok_or("colors.toml: missing `foreground`")?;
    let mid = mix_hex(&bg, &fg, 0.5);

    let is_light = match table.get("mode").and_then(toml::Value::as_str) {
        Some(m) if m.eq_ignore_ascii_case("light") => true,
        Some(m) if m.eq_ignore_ascii_case("dark") => false,
        _ => luminance(&bg) > 0.5,
    };

    let bg_elevated = color("lighter_background").unwrap_or_else(|| mix_hex(&bg, &fg, 0.08));
    let bg_panel = first(&["dark_background", "darker_background"]).unwrap_or_else(|| bg.clone());
    let bg_selection =
        first(&["selection", "selection_background"]).unwrap_or_else(|| mix_hex(&bg, &fg, 0.2));
    let fg_muted = first(&["muted", "dark_foreground", "color8"]).unwrap_or_else(|| mid.clone());
    let border = mix_hex(&bg, &fg_muted, 0.45);
    let blue = first(&["blue", "color4"]).unwrap_or_else(|| mid.clone());
    let accent = color("accent").unwrap_or_else(|| blue.clone());
    let caret = first(&["cursor", "caret"]).unwrap_or_else(|| accent.clone());
    let red = first(&["red", "color1"]).unwrap_or_else(|| mid.clone());
    let green = first(&["green", "color2"]).unwrap_or_else(|| mid.clone());
    let yellow = first(&["yellow", "color3"]).unwrap_or_else(|| mid.clone());
    let purple = first(&["magenta", "purple", "color5"]).unwrap_or_else(|| mid.clone());
    let cyan = first(&["cyan", "color6"]).unwrap_or_else(|| mid.clone());
    let orange = first(&["orange", "bright_red", "yellow"]).unwrap_or_else(|| mid.clone());

    Ok(OmarchyTheme {
        name: name.trim().to_owned(),
        is_light,
        bg,
        bg_elevated,
        bg_panel,
        bg_selection,
        border,
        fg,
        fg_muted,
        accent,
        caret,
        green,
        yellow,
        red,
        blue,
        purple,
        cyan,
        orange,
    })
}

/// `~/.local/state/omarchy` when it exists, else `~/.config/omarchy` when it exists.
#[must_use]
pub fn omarchy_state_dir() -> Option<PathBuf> {
    candidate_roots().into_iter().find(|p| p.is_dir())
}

/// The active Omarchy theme, or `None` when Omarchy is not installed or the files are
/// unreadable.
#[must_use]
pub fn load_omarchy_theme() -> Option<OmarchyTheme> {
    candidate_roots()
        .iter()
        .find_map(|root| load_omarchy_theme_from(&root.join("current")))
}

/// Reads `theme.name` and `theme/colors.toml` from an Omarchy `current` directory.
/// Without `theme.name`, the name is the target of the `theme` symlink or `"omarchy"`.
#[must_use]
pub fn load_omarchy_theme_from(current: &Path) -> Option<OmarchyTheme> {
    let src = read_small(&current.join("theme").join("colors.toml"))?;
    let name = read_small(&current.join("theme.name"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::fs::read_link(current.join("theme"))
                .ok()
                .and_then(|t| t.file_name().map(|n| n.to_string_lossy().into_owned()))
        })
        .unwrap_or_else(|| "omarchy".to_owned());
    parse_omarchy_colors_toml(&name, &src).ok()
}

/// The contents of `current/theme.generation`, which changes whenever the theme does.
/// Cheap enough to poll.
#[must_use]
pub fn omarchy_theme_generation() -> Option<String> {
    candidate_roots().iter().find_map(|root| {
        read_small(&root.join("current").join("theme.generation"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

fn candidate_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let state = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    if let Some(state) = state {
        roots.push(state.join("omarchy"));
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".config").join("omarchy"));
    }
    roots
}

/// Reads a text file of at most 64 KiB.
fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Lowercase `#rrggbb`, or `None` for anything that is not a hex color.
#[must_use]
pub fn normalize_hex(raw: &str) -> Option<String> {
    let s = raw.trim();
    let digits = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("0x"))
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digits = digits.to_ascii_lowercase();
    let rgb = match digits.len() {
        3 | 4 => digits.chars().take(3).flat_map(|c| [c, c]).collect(),
        6 | 8 => digits[..6].to_owned(),
        _ => return None,
    };
    Some(format!("#{rgb}"))
}

fn rgb(hex: &str) -> [f64; 3] {
    let h = hex.trim_start_matches('#');
    let ch = |i: usize| {
        h.get(i..i + 2)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .map_or(0.0, f64::from)
    };
    [ch(0), ch(2), ch(4)]
}

/// `a` moved `t` (0–1) of the way toward `b`.
fn mix_hex(a: &str, b: &str, t: f64) -> String {
    let (a, b) = (rgb(a), rgb(b));
    let ch = |i: usize| {
        let v = (b[i] - a[i]).mul_add(t, a[i]).round().clamp(0.0, 255.0);
        // In range 0..=255 after the clamp.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let v = v as u8;
        v
    };
    format!("#{:02x}{:02x}{:02x}", ch(0), ch(1), ch(2))
}

/// Relative luminance, 0–1.
fn luminance(hex: &str) -> f64 {
    let [r, g, b] = rgb(hex);
    (0.0722f64.mul_add(b, 0.2126f64.mul_add(r, 0.7152 * g))) / 255.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARKULA: &str = r##"mode = "dark"

accent = "#8be9fd"
selection = "#44475a"
muted = "#6272a4"

background = "#0a0e19"
dark_background = "#080a12"
darker_background = "#05070f"
lighter_background = "#282a36"

foreground = "#f8f8f2"
dark_foreground = "#6272a4"
light_foreground = "#e2e4f0"
bright_foreground = "#ffffff"

hyprland_active_border = "rgba(8be9fdee) rgba(ff79c6ee) 45deg"

red = "#ff5555"
yellow = "#f1fa8c"
orange = "#ffb86c"
green = "#50fa7b"
cyan = "#8be9fd"
blue = "#bd93f9"
magenta = "#ff79c6"
brown = "#8b4f6f"
"##;

    const FIREWATCH: &str = r##"# Firewatch Night -- palette taken from the fire lookout wallpaper.
mode = "dark"

# Primary
background = "#0B0A22"
dark_background = "#070614"
darker_background = "#04030C"
lighter_background = "#1C1738"
foreground = "#EDE7F6"
dark_foreground = "#8A82A6"

# Accents
accent = "#FFC857"
selection = "#3B2D63"
muted = "#6E6787"

red = "#F2637A"
yellow = "#FFC857"
orange = "#FF8F4D"
green = "#7BD9AE"
cyan = "#5FD3EE"
blue = "#4C9FE8"
magenta = "#C77DD6"
"##;

    const WHITE: &str = r##"mode = "light"
accent = "#6e6e6e"
selection = "#c0c0c0"
muted = "#808080"
background = "#ffffff"
dark_background = "#f5f5f5"
lighter_background = "#c0c0c0"
foreground = "#000000"
red = "#2a2a2a"
yellow = "#4a4a4a"
green = "#3a3a3a"
cyan = "#3e3e3e"
blue = "#1a1a1a"
magenta = "#2e2e2e"
"##;

    fn is_hex(s: &str) -> bool {
        s.len() == 7
            && s.starts_with('#')
            && s[1..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    fn all_colors(t: &OmarchyTheme) -> [&str; 16] {
        [
            &t.bg,
            &t.bg_elevated,
            &t.bg_panel,
            &t.bg_selection,
            &t.border,
            &t.fg,
            &t.fg_muted,
            &t.accent,
            &t.caret,
            &t.green,
            &t.yellow,
            &t.red,
            &t.blue,
            &t.purple,
            &t.cyan,
            &t.orange,
        ]
    }

    #[test]
    fn darkula_maps_onto_zeile_fields() {
        let t = parse_omarchy_colors_toml("darkula\n", DARKULA).unwrap();
        assert_eq!(t.name, "darkula");
        assert!(!t.is_light);
        assert_eq!(t.bg, "#0a0e19");
        assert_eq!(t.bg_elevated, "#282a36");
        assert_eq!(t.bg_panel, "#080a12");
        assert_eq!(t.bg_selection, "#44475a");
        assert_eq!(t.fg, "#f8f8f2");
        assert_eq!(t.fg_muted, "#6272a4");
        assert_eq!(t.accent, "#8be9fd");
        assert_eq!(t.caret, "#8be9fd");
        assert_eq!(t.purple, "#ff79c6");
        assert_eq!(t.orange, "#ffb86c");
        assert!(all_colors(&t).iter().all(|c| is_hex(c)));
    }

    #[test]
    fn firewatch_uppercase_hex_is_normalized() {
        let t = parse_omarchy_colors_toml("firewatch", FIREWATCH).unwrap();
        assert_eq!(t.bg, "#0b0a22");
        assert_eq!(t.accent, "#ffc857");
        assert_eq!(t.blue, "#4c9fe8");
        assert_eq!(t.fg_muted, "#6e6787");
        assert!(all_colors(&t).iter().all(|c| is_hex(c)));
        // The border sits between the background and the muted text.
        assert_ne!(t.border, t.bg);
        assert_ne!(t.border, t.fg_muted);
    }

    #[test]
    fn light_theme_without_orange_falls_back() {
        let t = parse_omarchy_colors_toml("white", WHITE).unwrap();
        assert!(t.is_light);
        assert_eq!(t.bg, "#ffffff");
        assert_eq!(t.orange, "#4a4a4a", "orange falls back to yellow");
        assert!(all_colors(&t).iter().all(|c| is_hex(c)));
    }

    #[test]
    fn minimal_palette_infers_mode_and_fills_gaps() {
        let t = parse_omarchy_colors_toml(
            "paper",
            "background = \"#fafafa\"\nforeground = \"0x202020\"",
        )
        .unwrap();
        assert!(
            t.is_light,
            "bright background without `mode` reads as light"
        );
        assert_eq!(t.fg, "#202020");
        assert!(all_colors(&t).iter().all(|c| is_hex(c)));
        let legacy = parse_omarchy_colors_toml(
            "legacy",
            "background = \"#000\"\nforeground = \"#fff\"\ncolor1 = \"#ff0000\"",
        )
        .unwrap();
        assert_eq!(legacy.red, "#ff0000");
        assert!(!legacy.is_light);
    }

    #[test]
    fn missing_required_keys_and_bad_toml_are_errors() {
        assert!(parse_omarchy_colors_toml("x", "foreground = \"#fff\"").is_err());
        assert!(parse_omarchy_colors_toml("x", "background = ").is_err());
    }

    #[test]
    fn hex_normalization() {
        assert_eq!(normalize_hex("#ABC").as_deref(), Some("#aabbcc"));
        assert_eq!(normalize_hex("8be9fdee").as_deref(), Some("#8be9fd"));
        assert_eq!(normalize_hex("rgba(1,2,3)"), None);
        assert_eq!(normalize_hex("#12345"), None);
    }

    #[test]
    fn loads_from_a_current_directory() {
        let dir = crate::test_support::TempDir::new("omarchy");
        dir.write("current/theme.name", "firewatch\n");
        dir.write("current/theme/colors.toml", FIREWATCH);
        let t = load_omarchy_theme_from(&dir.path().join("current")).unwrap();
        assert_eq!(t.name, "firewatch");
        assert!(load_omarchy_theme_from(&dir.path().join("absent")).is_none());
    }
}
