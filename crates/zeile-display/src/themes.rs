//! Built-in color theme catalog.
//!
//! Every palette is plain data: `#RRGGBB` strings with no UI types attached, so
//! any frontend can map them onto its own color representation. The catalog
//! ships 42 built-in themes across popular families, plus room for user
//! custom themes registered at runtime.
//!
//! Each palette passes the legibility checks in this module's tests: WCAG 2.1
//! contrast of at least 4.5:1 between `bg` and `fg`, and at least 2.5:1
//! between `bg` and `fg_muted`.

use std::collections::BTreeSet;

/// A complete editor color palette. Every color is a `#RRGGBB` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePalette {
    /// Canonical slug, e.g. `"catppuccin-mocha"`.
    pub id: String,
    /// Display name, e.g. `"Catppuccin Mocha"`.
    pub name: String,
    /// Family group, e.g. `"Catppuccin"`, `"Tokyo Night"`, `"Zeile"`.
    pub family: String,
    /// Whether the palette has a light background.
    pub is_light: bool,
    /// Primary editor canvas background.
    pub bg: String,
    /// Chrome, header, overlays, and the active line base.
    pub bg_elevated: String,
    /// Sidebar, status bar, and panels.
    pub bg_panel: String,
    /// Selection highlight.
    pub bg_selection: String,
    /// Hairline separators.
    pub border: String,
    /// Primary text.
    pub fg: String,
    /// Line numbers, comments, and secondary text.
    pub fg_muted: String,
    /// Primary interactive accent (pills, focus, links).
    pub accent: String,
    /// Cursor highlight.
    pub caret: String,
    /// Strings, git added, success.
    pub green: String,
    /// Types, warnings, git modified.
    pub yellow: String,
    /// Errors, git deleted.
    pub red: String,
    /// Functions, headings, info.
    pub blue: String,
    /// Keywords, macros.
    pub purple: String,
    /// Attributes, constants, operators.
    pub cyan: String,
    /// Numbers, special accents.
    pub orange: String,
}

impl ThemePalette {
    /// Five representative colors for a swatch preview:
    /// `[bg, accent, green, purple, yellow]`.
    #[must_use]
    pub fn swatches(&self) -> [&str; 5] {
        [
            &self.bg,
            &self.accent,
            &self.green,
            &self.purple,
            &self.yellow,
        ]
    }

    /// Every color field paired with its field name, in declaration order.
    #[must_use]
    pub fn color_fields(&self) -> [(&'static str, &str); 16] {
        [
            ("bg", &self.bg),
            ("bg_elevated", &self.bg_elevated),
            ("bg_panel", &self.bg_panel),
            ("bg_selection", &self.bg_selection),
            ("border", &self.border),
            ("fg", &self.fg),
            ("fg_muted", &self.fg_muted),
            ("accent", &self.accent),
            ("caret", &self.caret),
            ("green", &self.green),
            ("yellow", &self.yellow),
            ("red", &self.red),
            ("blue", &self.blue),
            ("purple", &self.purple),
            ("cyan", &self.cyan),
            ("orange", &self.orange),
        ]
    }

    /// Whether `query` names this palette: its id or display name, compared
    /// case-insensitively.
    #[must_use]
    pub fn matches_name(&self, query: &str) -> bool {
        let query = query.trim();
        self.id.eq_ignore_ascii_case(query) || self.name.to_lowercase() == query.to_lowercase()
    }
}

/// Parses a strict `#RRGGBB` hex color into its sRGB channels.
#[must_use]
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    Some((channel(0)?, channel(2)?, channel(4)?))
}

/// WCAG 2.1 relative luminance of an sRGB color, in `0.0..=1.0`.
#[must_use]
pub fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    fn linear(channel: u8) -> f64 {
        let c = f64::from(channel) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// WCAG 2.1 contrast ratio between two `#RRGGBB` colors, in `1.0..=21.0`.
/// Returns `None` if either color does not parse.
#[must_use]
pub fn contrast_ratio(hex_a: &str, hex_b: &str) -> Option<f64> {
    let luminance = |hex: &str| {
        let (r, g, b) = parse_hex_rgb(hex)?;
        Some(relative_luminance(r, g, b))
    };
    let a = luminance(hex_a)?;
    let b = luminance(hex_b)?;
    let (light, dark) = if a >= b { (a, b) } else { (b, a) };
    Some((light + 0.05) / (dark + 0.05))
}

/// Short names accepted in addition to ids and display names.
const ALIASES: &[(&str, &str)] = &[
    ("dark", "zeile-dark"),
    ("light", "zeile-light"),
    ("catppuccin", "catppuccin-mocha"),
    ("gruvbox", "gruvbox-dark"),
    ("tokyonight", "tokyo-night"),
    ("rosepine", "rose-pine"),
    ("kanagawa", "kanagawa-wave"),
    ("everforest", "everforest-dark"),
    ("solarized", "solarized-dark"),
    ("monokai", "monokai-pro"),
];

/// Resolves a compatibility alias (case-insensitive) to its canonical id.
#[must_use]
pub fn resolve_theme_alias(query: &str) -> Option<&'static str> {
    let query = query.trim();
    ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(query))
        .map(|&(_, id)| id)
}

/// Compact static description of a built-in palette.
struct Spec {
    id: &'static str,
    name: &'static str,
    family: &'static str,
    is_light: bool,
    /// `bg, bg_elevated, bg_panel, bg_selection, border, fg, fg_muted, accent,
    /// caret, green, yellow, red, blue, purple, cyan, orange`.
    colors: [&'static str; 16],
}

impl Spec {
    fn palette(&self) -> ThemePalette {
        let [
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
        ] = self.colors.map(str::to_owned);
        ThemePalette {
            id: self.id.to_owned(),
            name: self.name.to_owned(),
            family: self.family.to_owned(),
            is_light: self.is_light,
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
        }
    }
}

const DARK: bool = false;
const LIGHT: bool = true;

#[rustfmt::skip]
const BUILTIN: &[Spec] = &[
    // id, name, family, light,
    // [bg, elevated, panel, selection, border, fg, muted, accent, caret,
    //  green, yellow, red, blue, purple, cyan, orange]

    // Zeile
    Spec { id: "zeile-dark", name: "Zeile Dark", family: "Zeile", is_light: DARK, colors: [
        "#0f1117", "#1d212c", "#161922", "#2c3d63", "#272c3a", "#e4e8f1", "#8b93a7", "#7aa2f7", "#7ee2a8",
        "#9ece6a", "#e0c27a", "#f7768e", "#7aa2f7", "#bb9af7", "#7dcfff", "#ff9e64"] },
    Spec { id: "zeile-light", name: "Zeile Light", family: "Zeile", is_light: LIGHT, colors: [
        "#fbfbfd", "#e8eaf0", "#f1f2f6", "#c9d8f7", "#d5d8e0", "#1f2330", "#5d6475", "#2e5bd8", "#1a9c5b",
        "#3c7d1e", "#9a6b00", "#d23a50", "#2e5bd8", "#8a3fd1", "#1f7fb3", "#c2551d"] },

    // Catppuccin
    Spec { id: "catppuccin-mocha", name: "Catppuccin Mocha", family: "Catppuccin", is_light: DARK, colors: [
        "#1e1e2e", "#313244", "#181825", "#45475a", "#313244", "#cdd6f4", "#7f849c", "#89b4fa", "#f5e0dc",
        "#a6e3a1", "#f9e2af", "#f38ba8", "#89b4fa", "#cba6f7", "#94e2d5", "#fab387"] },
    Spec { id: "catppuccin-macchiato", name: "Catppuccin Macchiato", family: "Catppuccin", is_light: DARK, colors: [
        "#24273a", "#363a4f", "#1e2030", "#494d64", "#363a4f", "#cad3f5", "#8087a2", "#8aadf4", "#f4dbd6",
        "#a6da95", "#eed49f", "#ed8796", "#8aadf4", "#c6a0f6", "#8bd5ca", "#f5a97f"] },
    Spec { id: "catppuccin-frappe", name: "Catppuccin Frappé", family: "Catppuccin", is_light: DARK, colors: [
        "#303446", "#414559", "#292c3c", "#51576d", "#414559", "#c6d0f5", "#838ba7", "#8caaee", "#f2d5cf",
        "#a6d189", "#e5c890", "#e78284", "#8caaee", "#ca9ee6", "#81c8be", "#ef9f76"] },
    Spec { id: "catppuccin-latte", name: "Catppuccin Latte", family: "Catppuccin", is_light: LIGHT, colors: [
        "#eff1f5", "#e6e9ef", "#dce0e8", "#bcc0cc", "#ccd0da", "#4c4f69", "#7c7f93", "#1e66f5", "#dc8a78",
        "#40a02b", "#df8e1d", "#d20f39", "#1e66f5", "#8839ef", "#179299", "#fe640b"] },

    // Tokyo Night
    Spec { id: "tokyo-night", name: "Tokyo Night", family: "Tokyo Night", is_light: DARK, colors: [
        "#1a1b26", "#292e42", "#16161e", "#283457", "#3b4261", "#c0caf5", "#565f89", "#7aa2f7", "#c0caf5",
        "#9ece6a", "#e0af68", "#f7768e", "#7aa2f7", "#bb9af7", "#7dcfff", "#ff9e64"] },
    Spec { id: "tokyo-night-storm", name: "Tokyo Night Storm", family: "Tokyo Night", is_light: DARK, colors: [
        "#24283b", "#292e42", "#1f2335", "#2e3c64", "#3b4261", "#c0caf5", "#737aa2", "#7aa2f7", "#c0caf5",
        "#9ece6a", "#e0af68", "#f7768e", "#7aa2f7", "#bb9af7", "#7dcfff", "#ff9e64"] },
    Spec { id: "tokyo-night-day", name: "Tokyo Night Day", family: "Tokyo Night", is_light: LIGHT, colors: [
        "#e1e2e7", "#c4c8da", "#d0d5e3", "#b7c1e3", "#a8aecb", "#3760bf", "#68709a", "#2e7de9", "#3760bf",
        "#587539", "#8c6c3e", "#f52a65", "#2e7de9", "#9854f1", "#007197", "#b15c00"] },

    // Kanagawa
    Spec { id: "kanagawa-wave", name: "Kanagawa Wave", family: "Kanagawa", is_light: DARK, colors: [
        "#1f1f28", "#2a2a37", "#16161d", "#2d4f67", "#363646", "#dcd7ba", "#727169", "#7e9cd8", "#c8c093",
        "#98bb6c", "#e6c384", "#e46876", "#7e9cd8", "#957fb8", "#7aa89f", "#ffa066"] },
    Spec { id: "kanagawa-dragon", name: "Kanagawa Dragon", family: "Kanagawa", is_light: DARK, colors: [
        "#181616", "#282727", "#12120f", "#2d4f67", "#393836", "#c5c9c5", "#737c73", "#8ba4b0", "#c8c093",
        "#87a987", "#c4b28a", "#c4746e", "#8ba4b0", "#8992a7", "#8ea4a2", "#b6927b"] },
    Spec { id: "kanagawa-lotus", name: "Kanagawa Lotus", family: "Kanagawa", is_light: LIGHT, colors: [
        "#f2ecbc", "#e5ddb0", "#e7dba0", "#c9cbd1", "#d5cea3", "#545464", "#8a8980", "#4d699b", "#43436c",
        "#6f894e", "#77713f", "#c84053", "#4d699b", "#624c83", "#597b75", "#cc6d00"] },

    // Gruvbox
    Spec { id: "gruvbox-dark", name: "Gruvbox Dark", family: "Gruvbox", is_light: DARK, colors: [
        "#282828", "#3c3836", "#1d2021", "#665c54", "#504945", "#ebdbb2", "#928374", "#fe8019", "#fabd2f",
        "#b8bb26", "#fabd2f", "#fb4934", "#83a598", "#d3869b", "#8ec07c", "#fe8019"] },
    Spec { id: "gruvbox-dark-hard", name: "Gruvbox Dark Hard", family: "Gruvbox", is_light: DARK, colors: [
        "#1d2021", "#3c3836", "#282828", "#665c54", "#504945", "#ebdbb2", "#928374", "#fe8019", "#fabd2f",
        "#b8bb26", "#fabd2f", "#fb4934", "#83a598", "#d3869b", "#8ec07c", "#fe8019"] },
    Spec { id: "gruvbox-light", name: "Gruvbox Light", family: "Gruvbox", is_light: LIGHT, colors: [
        "#fbf1c7", "#ebdbb2", "#f2e5bc", "#d5c4a1", "#bdae93", "#3c3836", "#928374", "#af3a03", "#b57614",
        "#79740e", "#b57614", "#9d0006", "#076678", "#8f3f71", "#427b58", "#af3a03"] },

    // Rosé Pine
    Spec { id: "rose-pine", name: "Rosé Pine", family: "Rosé Pine", is_light: DARK, colors: [
        "#191724", "#26233a", "#1f1d2e", "#403d52", "#26233a", "#e0def4", "#6e6a86", "#ebbcba", "#ebbcba",
        "#9ccfd8", "#f6c177", "#eb6f92", "#31748f", "#c4a7e7", "#9ccfd8", "#f6c177"] },
    Spec { id: "rose-pine-moon", name: "Rosé Pine Moon", family: "Rosé Pine", is_light: DARK, colors: [
        "#232136", "#393552", "#2a273f", "#44415a", "#393552", "#e0def4", "#6e6a86", "#ea9a97", "#ea9a97",
        "#9ccfd8", "#f6c177", "#eb6f92", "#3e8fb0", "#c4a7e7", "#9ccfd8", "#f6c177"] },
    Spec { id: "rose-pine-dawn", name: "Rosé Pine Dawn", family: "Rosé Pine", is_light: LIGHT, colors: [
        "#faf4ed", "#f2e9e1", "#fffaf3", "#dfdad9", "#cecacd", "#575279", "#9893a5", "#d7827e", "#d7827e",
        "#56949f", "#ea9d34", "#b4637a", "#286983", "#907aa9", "#56949f", "#ea9d34"] },

    // Everforest
    Spec { id: "everforest-dark", name: "Everforest Dark", family: "Everforest", is_light: DARK, colors: [
        "#2d353b", "#343f44", "#232a2e", "#543a48", "#475258", "#d3c6aa", "#859289", "#7fbbb3", "#a7c080",
        "#a7c080", "#dbbc7f", "#e67e80", "#7fbbb3", "#d699b6", "#83c092", "#e69875"] },
    Spec { id: "everforest-light", name: "Everforest Light", family: "Everforest", is_light: LIGHT, colors: [
        "#fdf6e3", "#f4f0d9", "#efebd4", "#eaedc8", "#e0dcc7", "#5c6a72", "#829181", "#3a94c5", "#8da101",
        "#8da101", "#dfa000", "#f85552", "#3a94c5", "#df69ba", "#35a77c", "#f57d26"] },

    // Solarized
    Spec { id: "solarized-dark", name: "Solarized Dark", family: "Solarized", is_light: DARK, colors: [
        "#002b36", "#073642", "#00212b", "#274642", "#073642", "#839496", "#586e75", "#268bd2", "#93a1a1",
        "#859900", "#b58900", "#dc322f", "#268bd2", "#6c71c4", "#2aa198", "#cb4b16"] },
    Spec { id: "solarized-light", name: "Solarized Light", family: "Solarized", is_light: LIGHT, colors: [
        "#fdf6e3", "#eee8d5", "#eee8d5", "#e4ddc8", "#ddd6c1", "#586e75", "#839496", "#268bd2", "#657b83",
        "#859900", "#b58900", "#dc322f", "#268bd2", "#6c71c4", "#2aa198", "#cb4b16"] },

    // GitHub
    Spec { id: "github-dark", name: "GitHub Dark", family: "GitHub", is_light: DARK, colors: [
        "#0d1117", "#161b22", "#010409", "#264f78", "#30363d", "#e6edf3", "#8b949e", "#58a6ff", "#2f81f7",
        "#7ee787", "#e3b341", "#f85149", "#58a6ff", "#d2a8ff", "#79c0ff", "#ffa657"] },
    Spec { id: "github-dark-dimmed", name: "GitHub Dark Dimmed", family: "GitHub", is_light: DARK, colors: [
        "#22272e", "#2d333b", "#1c2128", "#264166", "#444c56", "#adbac7", "#768390", "#539bf5", "#539bf5",
        "#8ddb8c", "#daaa3f", "#e5534b", "#539bf5", "#dcbdfb", "#96d0ff", "#f69d50"] },
    Spec { id: "github-light", name: "GitHub Light", family: "GitHub", is_light: LIGHT, colors: [
        "#ffffff", "#f6f8fa", "#f6f8fa", "#b6e3ff", "#d0d7de", "#1f2328", "#656d76", "#0969da", "#0969da",
        "#1a7f37", "#9a6700", "#d1242f", "#0969da", "#8250df", "#1b7c83", "#953800"] },

    // Ayu
    Spec { id: "ayu-dark", name: "Ayu Dark", family: "Ayu", is_light: DARK, colors: [
        "#0d1017", "#131721", "#0b0e14", "#273747", "#1e232b", "#bfbdb6", "#5c6773", "#e6b450", "#e6b450",
        "#aad94c", "#ffb454", "#f07178", "#59c2ff", "#d2a6ff", "#95e6cb", "#ff8f40"] },
    Spec { id: "ayu-mirage", name: "Ayu Mirage", family: "Ayu", is_light: DARK, colors: [
        "#1f2430", "#242936", "#1c212b", "#33415e", "#171b24", "#cccac2", "#707a8c", "#ffcc66", "#ffcc66",
        "#d5ff80", "#ffd173", "#f28779", "#73d0ff", "#dfbfff", "#95e6cb", "#ffad66"] },
    Spec { id: "ayu-light", name: "Ayu Light", family: "Ayu", is_light: LIGHT, colors: [
        "#fcfcfc", "#f3f4f5", "#f8f9fa", "#d1e4f4", "#e7eaed", "#5c6166", "#8a9199", "#ffaa33", "#ffaa33",
        "#86b300", "#f2ae49", "#f07171", "#399ee6", "#a37acc", "#4cbf99", "#fa8d3e"] },

    // One
    Spec { id: "one-dark", name: "One Dark", family: "One", is_light: DARK, colors: [
        "#282c34", "#2c313a", "#21252b", "#3e4451", "#181a1f", "#abb2bf", "#7f848e", "#61afef", "#528bff",
        "#98c379", "#e5c07b", "#e06c75", "#61afef", "#c678dd", "#56b6c2", "#d19a66"] },
    Spec { id: "one-light", name: "One Light", family: "One", is_light: LIGHT, colors: [
        "#fafafa", "#f0f0f1", "#eaeaeb", "#e5e5e6", "#dbdbdc", "#383a42", "#696c77", "#4078f2", "#526fff",
        "#50a14f", "#c18401", "#e45649", "#4078f2", "#a626a4", "#0184bc", "#986801"] },

    // Flexoki
    Spec { id: "flexoki-dark", name: "Flexoki Dark", family: "Flexoki", is_light: DARK, colors: [
        "#100f0f", "#1c1b1a", "#1c1b1a", "#343331", "#282726", "#cecdc3", "#878580", "#4385be", "#3aa99f",
        "#879a39", "#d0a215", "#d14d41", "#4385be", "#8b7ec8", "#3aa99f", "#da702c"] },
    Spec { id: "flexoki-light", name: "Flexoki Light", family: "Flexoki", is_light: LIGHT, colors: [
        "#fffcf0", "#f2f0e5", "#f2f0e5", "#dad8ce", "#e6e4d9", "#100f0f", "#6f6e69", "#205ea6", "#24837b",
        "#66800b", "#ad8301", "#af3029", "#205ea6", "#5e409d", "#24837b", "#bc5215"] },

    // Nightfox
    Spec { id: "nightfox", name: "Nightfox", family: "Nightfox", is_light: DARK, colors: [
        "#192330", "#29394f", "#131a24", "#2b3b51", "#39506d", "#cdcecf", "#738091", "#719cd6", "#63cdcf",
        "#81b29a", "#dbc074", "#c94f6d", "#719cd6", "#9d79d6", "#63cdcf", "#f4a261"] },
    Spec { id: "carbonfox", name: "Carbonfox", family: "Nightfox", is_light: DARK, colors: [
        "#161616", "#2a2a2a", "#0c0c0c", "#525253", "#2a2a2a", "#f2f4f8", "#6e6f70", "#78a9ff", "#f2f4f8",
        "#25be6a", "#08bdba", "#ee5396", "#78a9ff", "#be95ff", "#33b1ff", "#3ddbd9"] },
    Spec { id: "dayfox", name: "Dayfox", family: "Nightfox", is_light: LIGHT, colors: [
        "#f6f2ee", "#dbd1dd", "#e4dcd4", "#e7d2be", "#d3c7bb", "#3d2b5a", "#837a72", "#2848a9", "#3d2b5a",
        "#396847", "#ac5402", "#a5222f", "#2848a9", "#6e33ce", "#287980", "#955f61"] },

    // Classics & Favorites
    Spec { id: "nord", name: "Nord", family: "Nord", is_light: DARK, colors: [
        "#2e3440", "#3b4252", "#3b4252", "#434c5e", "#4c566a", "#eceff4", "#7b88a1", "#88c0d0", "#d8dee9",
        "#a3be8c", "#ebcb8b", "#bf616a", "#81a1c1", "#b48ead", "#8fbcbb", "#d08770"] },
    Spec { id: "dracula", name: "Dracula", family: "Dracula", is_light: DARK, colors: [
        "#282a36", "#343746", "#21222c", "#44475a", "#191a21", "#f8f8f2", "#6272a4", "#ff79c6", "#f8f8f2",
        "#50fa7b", "#f1fa8c", "#ff5555", "#bd93f9", "#bd93f9", "#8be9fd", "#ffb86c"] },
    Spec { id: "monokai-pro", name: "Monokai Pro", family: "Monokai", is_light: DARK, colors: [
        "#2d2a2e", "#403e41", "#221f22", "#5b595c", "#19181a", "#fcfcfa", "#727072", "#ff6188", "#fcfcfa",
        "#a9dc76", "#ffd866", "#ff6188", "#78dce8", "#ab9df2", "#78dce8", "#fc9867"] },
    Spec { id: "oxocarbon-dark", name: "Oxocarbon Dark", family: "Oxocarbon", is_light: DARK, colors: [
        "#161616", "#262626", "#0c0c0c", "#525252", "#393939", "#f2f4f8", "#6f6f6f", "#78a9ff", "#f2f4f8",
        "#42be65", "#08bdba", "#ee5396", "#78a9ff", "#be95ff", "#33b1ff", "#ff7eb6"] },
    Spec { id: "vesper", name: "Vesper", family: "Vesper", is_light: DARK, colors: [
        "#101010", "#1c1c1c", "#161616", "#343434", "#282828", "#ffffff", "#8b8b8b", "#ffc799", "#ffc799",
        "#99ffe4", "#ffc799", "#ff8080", "#ffc799", "#a0a0a0", "#99ffe4", "#ffc799"] },
    Spec { id: "poimandres", name: "Poimandres", family: "Poimandres", is_light: DARK, colors: [
        "#1b1e28", "#282c3c", "#171922", "#303340", "#303340", "#a6accd", "#767c9d", "#5de4c7", "#a6accd",
        "#5de4c7", "#fffac2", "#d0679d", "#89ddff", "#fcc5e9", "#add7ff", "#5fb3a1"] },
    Spec { id: "synthwave-84", name: "SynthWave '84", family: "SynthWave", is_light: DARK, colors: [
        "#262335", "#34294f", "#241b2f", "#463465", "#171520", "#ffffff", "#848bbd", "#36f9f6", "#72f1b8",
        "#72f1b8", "#fede5d", "#fe4450", "#03edf9", "#ff7edb", "#36f9f6", "#ff8b39"] },
];

/// All 42 built-in palettes, in catalog order (grouped by family).
#[must_use]
pub fn builtin_themes() -> Vec<ThemePalette> {
    BUILTIN.iter().map(Spec::palette).collect()
}

/// Looks up a built-in palette by id, display name, or compatibility alias,
/// case-insensitively.
#[must_use]
pub fn builtin_theme_by_name(query: &str) -> Option<ThemePalette> {
    find_spec(query).map(Spec::palette)
}

fn find_spec(query: &str) -> Option<&'static Spec> {
    let by_name = |q: &str| {
        let lower = q.trim().to_lowercase();
        BUILTIN
            .iter()
            .find(|spec| spec.id.eq_ignore_ascii_case(&lower) || spec.name.to_lowercase() == lower)
    };
    by_name(query).or_else(|| resolve_theme_alias(query).and_then(by_name))
}

/// Built-in palettes plus user custom palettes, addressable by id, name, or
/// alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeCatalog {
    themes: Vec<ThemePalette>,
    custom_ids: BTreeSet<String>,
}

impl Default for ThemeCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeCatalog {
    /// A catalog holding the 42 built-in palettes and no custom ones.
    #[must_use]
    pub fn new() -> Self {
        Self {
            themes: builtin_themes(),
            custom_ids: BTreeSet::new(),
        }
    }

    /// Adds a custom palette. A palette with the same id (built-in or custom)
    /// is replaced in place; otherwise the palette is appended.
    pub fn register_custom(&mut self, palette: ThemePalette) {
        self.custom_ids.insert(palette.id.clone());
        match self.themes.iter_mut().find(|t| t.id == palette.id) {
            Some(slot) => *slot = palette,
            None => self.themes.push(palette),
        }
    }

    /// Every palette: built-ins in catalog order, then appended custom ones.
    #[must_use]
    pub fn all(&self) -> &[ThemePalette] {
        &self.themes
    }

    /// Looks up a palette by id, display name, or compatibility alias,
    /// case-insensitively. Ids win over display names, which win over aliases.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ThemePalette> {
        let by_id = |q: &str| {
            let q = q.trim();
            self.themes.iter().find(|t| t.id.eq_ignore_ascii_case(q))
        };
        by_id(name)
            .or_else(|| self.themes.iter().find(|t| t.matches_name(name)))
            .or_else(|| resolve_theme_alias(name).and_then(by_id))
    }

    /// Whether `id` names a palette registered through [`Self::register_custom`],
    /// including custom overrides of built-in ids.
    #[must_use]
    pub fn is_custom(&self, id: &str) -> bool {
        self.custom_ids.contains(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_IDS: [&str; 42] = [
        "zeile-dark",
        "zeile-light",
        "catppuccin-mocha",
        "catppuccin-macchiato",
        "catppuccin-frappe",
        "catppuccin-latte",
        "tokyo-night",
        "tokyo-night-storm",
        "tokyo-night-day",
        "kanagawa-wave",
        "kanagawa-dragon",
        "kanagawa-lotus",
        "gruvbox-dark",
        "gruvbox-dark-hard",
        "gruvbox-light",
        "rose-pine",
        "rose-pine-moon",
        "rose-pine-dawn",
        "everforest-dark",
        "everforest-light",
        "solarized-dark",
        "solarized-light",
        "github-dark",
        "github-dark-dimmed",
        "github-light",
        "ayu-dark",
        "ayu-mirage",
        "ayu-light",
        "one-dark",
        "one-light",
        "flexoki-dark",
        "flexoki-light",
        "nightfox",
        "carbonfox",
        "dayfox",
        "nord",
        "dracula",
        "monokai-pro",
        "oxocarbon-dark",
        "vesper",
        "poimandres",
        "synthwave-84",
    ];

    fn luminance_of(hex: &str) -> f64 {
        let (r, g, b) = parse_hex_rgb(hex).expect("valid hex");
        relative_luminance(r, g, b)
    }

    #[test]
    fn ships_exactly_the_42_expected_unique_ids() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 42);
        let ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ALL_IDS);
        let unique: BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), 42, "duplicate theme ids");
        let names: BTreeSet<String> = themes.iter().map(|t| t.name.to_lowercase()).collect();
        assert_eq!(names.len(), 42, "duplicate display names");
    }

    #[test]
    fn every_color_is_strict_rrggbb() {
        let mut bad = Vec::new();
        for theme in builtin_themes() {
            for (field, value) in theme.color_fields() {
                let strict = value.len() == 7 && parse_hex_rgb(value).is_some();
                if !strict {
                    bad.push(format!("{}.{field} = {value:?}", theme.id));
                }
            }
        }
        assert!(bad.is_empty(), "malformed colors: {bad:#?}");
    }

    #[test]
    fn every_theme_is_legible() {
        let mut bad = Vec::new();
        for theme in builtin_themes() {
            let fg = contrast_ratio(&theme.bg, &theme.fg).expect("parse");
            let muted = contrast_ratio(&theme.bg, &theme.fg_muted).expect("parse");
            if fg < 4.5 {
                bad.push(format!("{}: bg/fg {fg:.2} < 4.5", theme.id));
            }
            if muted < 2.5 {
                bad.push(format!("{}: bg/fg_muted {muted:.2} < 2.5", theme.id));
            }
        }
        assert!(bad.is_empty(), "illegible themes: {bad:#?}");
    }

    #[test]
    fn is_light_matches_background_luminance() {
        let mut bad = Vec::new();
        for theme in builtin_themes() {
            let lum = luminance_of(&theme.bg);
            if theme.is_light != (lum > 0.35) {
                bad.push(format!(
                    "{}: is_light={} but luminance {lum:.3}",
                    theme.id, theme.is_light
                ));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn families_cover_the_catalog() {
        let themes = builtin_themes();
        let count = |family: &str| themes.iter().filter(|t| t.family == family).count();
        assert_eq!(count("Zeile"), 2);
        assert_eq!(count("Catppuccin"), 4);
        assert_eq!(count("Tokyo Night"), 3);
        assert_eq!(count("Kanagawa"), 3);
        assert_eq!(count("Gruvbox"), 3);
        assert_eq!(count("Rosé Pine"), 3);
        assert_eq!(count("Nightfox"), 3);
        assert_eq!(themes.iter().filter(|t| t.is_light).count(), 13);
    }

    #[test]
    fn anchor_colors_are_authentic() {
        let pair = |id: &str| {
            let t = builtin_theme_by_name(id).expect(id);
            (t.bg, t.fg)
        };
        let expect = |id: &str, bg: &str, fg: &str| {
            assert_eq!(pair(id), (bg.to_owned(), fg.to_owned()), "{id}");
        };
        expect("zeile-dark", "#0f1117", "#e4e8f1");
        expect("catppuccin-mocha", "#1e1e2e", "#cdd6f4");
        expect("tokyo-night", "#1a1b26", "#c0caf5");
        expect("gruvbox-dark", "#282828", "#ebdbb2");
        expect("nord", "#2e3440", "#eceff4");
        expect("dracula", "#282a36", "#f8f8f2");
        expect("rose-pine", "#191724", "#e0def4");
        expect("kanagawa-wave", "#1f1f28", "#dcd7ba");
        expect("solarized-light", "#fdf6e3", "#586e75");
    }

    #[test]
    fn swatches_pick_the_preview_colors() {
        let mocha = builtin_theme_by_name("catppuccin-mocha").unwrap();
        assert_eq!(
            mocha.swatches(),
            ["#1e1e2e", "#89b4fa", "#a6e3a1", "#cba6f7", "#f9e2af"]
        );
    }

    #[test]
    fn hex_parsing_is_strict() {
        assert_eq!(parse_hex_rgb("#1e1E2e"), Some((0x1e, 0x1e, 0x2e)));
        assert_eq!(parse_hex_rgb("1e1e2e"), None);
        assert_eq!(parse_hex_rgb("#1e1e2"), None);
        assert_eq!(parse_hex_rgb("#1e1e2e0"), None);
        assert_eq!(parse_hex_rgb("#1e1g2e"), None);
        assert_eq!(parse_hex_rgb("#+1e1e2"), None);
        assert_eq!(parse_hex_rgb("#ééé"), None);
    }

    #[test]
    fn contrast_matches_wcag_reference_values() {
        let black_white = contrast_ratio("#000000", "#ffffff").unwrap();
        assert!((black_white - 21.0).abs() < 1e-9);
        assert!((contrast_ratio("#777777", "#777777").unwrap() - 1.0).abs() < 1e-12);
        // WebAIM reference: #767676 on white is 4.54:1.
        let gray = contrast_ratio("#ffffff", "#767676").unwrap();
        assert!((gray - 4.54).abs() < 0.01, "{gray}");
        assert_eq!(contrast_ratio("#ffffff", "white"), None);
        assert!(relative_luminance(0, 0, 0).abs() < 1e-12);
        assert!((relative_luminance(255, 255, 255) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn lookup_accepts_ids_names_and_aliases() {
        let id_of = |q: &str| builtin_theme_by_name(q).map(|t| t.id);
        let cases = [
            ("dark", "zeile-dark"),
            ("light", "zeile-light"),
            ("catppuccin", "catppuccin-mocha"),
            ("gruvbox", "gruvbox-dark"),
            ("tokyonight", "tokyo-night"),
            ("rosepine", "rose-pine"),
            ("kanagawa", "kanagawa-wave"),
            ("everforest", "everforest-dark"),
            ("solarized", "solarized-dark"),
            ("monokai", "monokai-pro"),
            ("DARK", "zeile-dark"),
            ("Catppuccin-Frappe", "catppuccin-frappe"),
            ("Catppuccin Frappé", "catppuccin-frappe"),
            ("ROSÉ PINE DAWN", "rose-pine-dawn"),
            ("  tokyo night storm ", "tokyo-night-storm"),
            ("SynthWave '84", "synthwave-84"),
        ];
        for (query, id) in cases {
            assert_eq!(id_of(query).as_deref(), Some(id), "{query:?}");
        }
        assert_eq!(id_of("no-such-theme"), None);
        assert_eq!(id_of(""), None);
    }

    #[test]
    fn catalog_lookup_matches_builtin_lookup() {
        let catalog = ThemeCatalog::default();
        assert_eq!(catalog.all().len(), 42);
        for id in ALL_IDS {
            assert_eq!(catalog.get(id), builtin_theme_by_name(id).as_ref());
            assert!(!catalog.is_custom(id));
        }
        assert_eq!(catalog.get("tokyonight").unwrap().id, "tokyo-night");
        assert_eq!(catalog.get("Nord").unwrap().id, "nord");
        assert!(catalog.get("missing").is_none());
    }

    #[test]
    fn register_custom_appends_new_ids() {
        let mut catalog = ThemeCatalog::new();
        let mut custom = builtin_theme_by_name("nord").unwrap();
        custom.id = "my-nord".to_owned();
        custom.name = "My Nord".to_owned();
        custom.family = "Custom".to_owned();
        custom.accent = "#ff0000".to_owned();
        catalog.register_custom(custom.clone());

        assert_eq!(catalog.all().len(), 43);
        assert_eq!(catalog.all().last(), Some(&custom));
        assert_eq!(catalog.get("my nord"), Some(&custom));
        assert!(catalog.is_custom("my-nord"));
        assert!(!catalog.is_custom("nord"));
        assert_eq!(catalog.get("nord").unwrap().accent, "#88c0d0");

        // Re-registering the same id replaces the custom entry in place.
        custom.accent = "#00ff00".to_owned();
        catalog.register_custom(custom);
        assert_eq!(catalog.all().len(), 43);
        assert_eq!(catalog.get("my-nord").unwrap().accent, "#00ff00");
    }

    #[test]
    fn register_custom_overrides_builtin_ids_in_place() {
        let mut catalog = ThemeCatalog::new();
        let position = catalog.all().iter().position(|t| t.id == "dracula");
        let mut tweaked = builtin_theme_by_name("dracula").unwrap();
        tweaked.bg = "#1e1f29".to_owned();
        catalog.register_custom(tweaked.clone());

        assert_eq!(catalog.all().len(), 42);
        assert_eq!(
            catalog.all().iter().position(|t| t.id == "dracula"),
            position
        );
        assert_eq!(catalog.get("dracula"), Some(&tweaked));
        assert!(catalog.is_custom("dracula"));
        // The pure built-in lookup is unaffected.
        assert_eq!(builtin_theme_by_name("dracula").unwrap().bg, "#282a36");
    }

    #[test]
    fn custom_ids_shadow_aliases() {
        let mut catalog = ThemeCatalog::new();
        let mut custom = builtin_theme_by_name("vesper").unwrap();
        custom.id = "dark".to_owned();
        custom.name = "Pitch".to_owned();
        catalog.register_custom(custom);
        assert_eq!(catalog.get("dark").unwrap().name, "Pitch");
        assert_eq!(builtin_theme_by_name("dark").unwrap().id, "zeile-dark");
    }
}
