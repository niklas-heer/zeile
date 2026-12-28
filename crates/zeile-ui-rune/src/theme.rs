//! Theme colors as plain sRGB hex values, and their conversion to Rune's linear colors.

use std::rc::Rc;

use rune::{Color, Span};
use serde::{Deserialize, Serialize};
use zeile_display::ThemePalette as DisplayPalette;
use zeile_display::{BgKind, DiagSeverity, DisplayFace, GutterMark, UnderlineKind};
use zeile_protocol::{Face, StyleTable};

/// Theme colors as `0xRRGGBB` sRGB values. The adapter converts them to the linear RGB
/// that Rune's `Color` expects.
///
/// The first block holds a theme's own colors; the second block (from `chrome` on) is the
/// workbench's elevation and editing-aid tokens, derived from the first by
/// [`ThemePalette::derive_aids`] so every built-in, Omarchy, and custom theme gets the same
/// calm four-level surface ladder and legible caret, guides, and bracket marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemePalette {
    pub dark: bool,
    pub bg: u32,
    pub surface: u32,
    pub surface_alt: u32,
    pub border: u32,
    pub active_row: u32,
    pub selection: u32,
    pub selection_secondary: u32,
    pub text: u32,
    pub muted: u32,
    pub dim: u32,
    pub accent: u32,
    pub caret: u32,
    pub caret_secondary: u32,
    pub success: u32,
    pub warning: u32,
    pub error: u32,
    pub info: u32,
    pub keyword: u32,
    pub type_: u32,
    pub function: u32,
    pub string: u32,
    pub comment: u32,
    pub number: u32,
    pub macro_: u32,
    pub attribute: u32,
    pub operator: u32,
    pub heading: u32,
    pub link: u32,
    pub code_fg: u32,
    pub code_bg: u32,
    pub diff_add_bg: u32,
    pub diff_del_bg: u32,
    pub diff_mod_bg: u32,
    pub search_bg: u32,
    /// Level 0: the rail behind the editor (command strip, sidebar, status line).
    pub chrome: u32,
    /// Level 2: cards and chips that sit on the canvas (inline code, keycaps, Mermaid).
    pub raised: u32,
    /// Level 3: floating popovers and sheets (palette, which-key, toasts).
    pub float: u32,
    /// A one-point separator that is always visible against the canvas and the rail.
    pub hairline: u32,
    /// A firmer separator for focused or hovered edges.
    pub hairline_strong: u32,
    /// The accent mixed into the canvas: active-line washes, selected list rows.
    pub accent_soft: u32,
    /// The accent's glow tone, drawn translucent under the caret and active controls.
    pub accent_glow: u32,
    /// Indent guides.
    pub guide: u32,
    /// The indent guide of the block that holds the caret.
    pub guide_active: u32,
    /// The background of a matched bracket pair.
    pub bracket_match: u32,
    /// The overview ruler's track.
    pub ruler_track: u32,
    /// Agent provenance: a violet that never reads as the accent.
    pub agent: u32,
    /// Text in an inactive pane.
    pub text_inactive: u32,
    /// The glyph drawn inside a block caret.
    pub on_caret: u32,
}

impl ThemePalette {
    /// The colour a style sheet calls `name` ([`zeile_protocol::THEME_TOKENS`]).
    pub(crate) fn token_mut(&mut self, name: &str) -> Option<&mut u32> {
        Some(match name {
            "bg" => &mut self.bg,
            "surface" => &mut self.surface,
            "surface_alt" => &mut self.surface_alt,
            "border" => &mut self.border,
            "active_row" => &mut self.active_row,
            "selection" => &mut self.selection,
            "selection_secondary" => &mut self.selection_secondary,
            "text" => &mut self.text,
            "muted" => &mut self.muted,
            "dim" => &mut self.dim,
            "accent" => &mut self.accent,
            "caret" => &mut self.caret,
            "caret_secondary" => &mut self.caret_secondary,
            "success" => &mut self.success,
            "warning" => &mut self.warning,
            "error" => &mut self.error,
            "info" => &mut self.info,
            "keyword" => &mut self.keyword,
            "type" => &mut self.type_,
            "function" => &mut self.function,
            "string" => &mut self.string,
            "comment" => &mut self.comment,
            "number" => &mut self.number,
            "macro" => &mut self.macro_,
            "attribute" => &mut self.attribute,
            "operator" => &mut self.operator,
            "heading" => &mut self.heading,
            "link" => &mut self.link,
            "code_fg" => &mut self.code_fg,
            "code_bg" => &mut self.code_bg,
            "diff_add_bg" => &mut self.diff_add_bg,
            "diff_del_bg" => &mut self.diff_del_bg,
            "diff_mod_bg" => &mut self.diff_mod_bg,
            "search_bg" => &mut self.search_bg,
            "chrome" => &mut self.chrome,
            "raised" => &mut self.raised,
            "float" => &mut self.float,
            "hairline" => &mut self.hairline,
            "hairline_strong" => &mut self.hairline_strong,
            "accent_soft" => &mut self.accent_soft,
            "accent_glow" => &mut self.accent_glow,
            "guide" => &mut self.guide,
            "guide_active" => &mut self.guide_active,
            "bracket_match" => &mut self.bracket_match,
            "ruler_track" => &mut self.ruler_track,
            "agent" => &mut self.agent,
            "text_inactive" => &mut self.text_inactive,
            "on_caret" => &mut self.on_caret,
            _ => return None,
        })
    }

    pub(crate) fn token(&self, name: &str) -> Option<u32> {
        let mut copy = *self;
        copy.token_mut(name).copied()
    }

    /// Zeile Dark: calm slate ink, a warm amber caret, and restrained syntax hues.
    #[must_use]
    pub fn dark() -> Self {
        let mut p = Self {
            dark: true,
            bg: 0x0f1117,
            surface: 0x161922,
            surface_alt: 0x1d212c,
            border: 0x262b38,
            active_row: 0x161a23,
            selection: 0x283a5e,
            selection_secondary: 0x222e48,
            text: 0xe2e6ee,
            muted: 0x8c94a8,
            dim: 0x6a7184,
            accent: 0x86aee0,
            caret: 0xe8a33d,
            caret_secondary: 0x9c7436,
            success: 0x93c08c,
            warning: 0xe8b25c,
            error: 0xec7a86,
            info: 0x7cc4d2,
            keyword: 0xb8a2e6,
            type_: 0xd9c084,
            function: 0x86aee0,
            string: 0x9fc290,
            comment: 0x6a7389,
            number: 0xe3a771,
            macro_: 0x7cc4d2,
            attribute: 0xd6ad74,
            operator: 0x93b5d0,
            heading: 0xf3f5f9,
            link: 0x86aee0,
            code_fg: 0xe8dfd0,
            code_bg: 0x1b202b,
            diff_add_bg: 0x1a2c22,
            diff_del_bg: 0x35191f,
            diff_mod_bg: 0x32291a,
            search_bg: 0x564316,
            ..Self::UNDERIVED
        };
        p.derive_aids();
        // The signature elevation ladder from the Zeile artwork.
        p.chrome = 0x0b0d12;
        p.raised = 0x161922;
        p.float = 0x1b202b;
        p
    }

    /// Zeile Light: warm editorial alabaster with an amber caret.
    #[must_use]
    pub fn light() -> Self {
        let mut p = Self {
            dark: false,
            bg: 0xfaf8f4,
            surface: 0xf2efe8,
            surface_alt: 0xe9e5dc,
            border: 0xd9d4c9,
            active_row: 0xf3efe6,
            selection: 0xd5dff2,
            selection_secondary: 0xe3e9f4,
            text: 0x26231f,
            muted: 0x635e55,
            dim: 0x7f796f,
            accent: 0x2f5fb8,
            caret: 0xc87d18,
            caret_secondary: 0xd9a865,
            success: 0x3c7f37,
            warning: 0x9a620a,
            error: 0xc23548,
            info: 0x1d7290,
            keyword: 0x7d46b5,
            type_: 0x8a5f00,
            function: 0x2f5fb8,
            string: 0x467528,
            comment: 0x857f74,
            number: 0xaf5119,
            macro_: 0x1d7290,
            attribute: 0x93611a,
            operator: 0x4a6782,
            heading: 0x15130f,
            link: 0x285ab0,
            code_fg: 0x3a352d,
            code_bg: 0xefebe2,
            diff_add_bg: 0xdcefd6,
            diff_del_bg: 0xf6dadd,
            diff_mod_bg: 0xf4e8cc,
            search_bg: 0xf3df9e,
            ..Self::UNDERIVED
        };
        p.derive_aids();
        p.chrome = 0xf1ede5;
        p.raised = 0xefebe2;
        p.float = 0xfffdf9;
        p
    }

    /// Every derived token zeroed, for building a palette before [`Self::derive_aids`].
    const UNDERIVED: Self = Self {
        dark: true,
        bg: 0,
        surface: 0,
        surface_alt: 0,
        border: 0,
        active_row: 0,
        selection: 0,
        selection_secondary: 0,
        text: 0,
        muted: 0,
        dim: 0,
        accent: 0,
        caret: 0,
        caret_secondary: 0,
        success: 0,
        warning: 0,
        error: 0,
        info: 0,
        keyword: 0,
        type_: 0,
        function: 0,
        string: 0,
        comment: 0,
        number: 0,
        macro_: 0,
        attribute: 0,
        operator: 0,
        heading: 0,
        link: 0,
        code_fg: 0,
        code_bg: 0,
        diff_add_bg: 0,
        diff_del_bg: 0,
        diff_mod_bg: 0,
        search_bg: 0,
        chrome: 0,
        raised: 0,
        float: 0,
        hairline: 0,
        hairline_strong: 0,
        accent_soft: 0,
        accent_glow: 0,
        guide: 0,
        guide_active: 0,
        bracket_match: 0,
        ruler_track: 0,
        agent: 0,
        text_inactive: 0,
        on_caret: 0,
    };

    /// The palette for a theme name from `config.mr`: a built-in theme by id, display name,
    /// or alias, else the default light or dark palette.
    #[must_use]
    pub fn named(name: &str) -> Self {
        if let Some(p) = zeile_display::builtin_theme_by_name(name) {
            return Self::from_display_palette(&p);
        }
        if name.to_ascii_lowercase().contains("light") {
            Self::light()
        } else {
            Self::dark()
        }
    }

    /// Fills the workbench tokens (from `chrome` on) from the theme's own colors: a four-level
    /// elevation ladder (rail, canvas, raised, float) with a visible step between neighbors,
    /// hairlines that never vanish, and editing aids (guides, bracket marks, the glyph inside
    /// the caret, the agent's violet) that keep their contrast on every background.
    pub fn derive_aids(&mut self) {
        let (bg, fg, dark) = (self.bg, self.text, self.dark);
        self.chrome = if dark {
            separate(mix(bg, 0x000000, 0.32), bg, RAIL_STEP, false)
        } else {
            separate(mix(bg, fg, 0.04), bg, RAIL_STEP, false)
        };
        self.raised = if dark {
            separate(mix(bg, fg, 0.045), bg, ELEVATION_STEP, true)
        } else {
            separate(mix(bg, fg, 0.035), bg, ELEVATION_STEP, false)
        };
        self.float = if dark {
            separate(mix(bg, fg, 0.085), self.raised, ELEVATION_STEP, true)
        } else {
            let lifted = mix(bg, 0xffffff, 0.75);
            if contrast(lifted, bg) >= 1.015 {
                lifted
            } else {
                separate(mix(bg, fg, 0.015), self.chrome, 1.02, true)
            }
        };
        let rule = |t: f32, min: f32| {
            let c = separate(mix(bg, fg, t), bg, min, dark);
            separate(c, self.chrome, min, dark)
        };
        self.hairline = rule(if dark { 0.11 } else { 0.13 }, HAIRLINE_FLOOR);
        self.hairline_strong = rule(if dark { 0.2 } else { 0.24 }, HAIRLINE_STRONG_FLOOR);
        self.accent_soft = mix(bg, self.accent, if dark { 0.16 } else { 0.12 });
        self.accent_glow = if dark {
            mix(self.accent, 0xffffff, 0.12)
        } else {
            self.accent
        };
        self.guide = separate(
            mix(bg, fg, if dark { 0.075 } else { 0.09 }),
            bg,
            GUIDE_FLOOR,
            dark,
        );
        self.guide_active = separate(mix(bg, self.accent, 0.45), bg, GUIDE_ACTIVE_FLOOR, dark);
        // The bracket fill recedes toward the canvas until text on it stays legible.
        let strength: f32 = if dark { 0.26 } else { 0.2 };
        self.bracket_match = (0..=10)
            .map(|i| mix(bg, self.accent, strength * (1.0 - i as f32 / 10.0)))
            .find(|c| contrast(fg, *c) >= 4.5)
            .unwrap_or(bg);
        self.ruler_track = mix(self.chrome, fg, if dark { 0.035 } else { 0.03 });
        self.agent = agent_violet(self.keyword, self.accent, bg, dark);
        self.text_inactive = ensure_contrast_srgb(mix(fg, bg, 0.24), bg, 4.5);
        self.on_caret = on_caret(self.caret, bg, fg);
    }

    /// Maps a catalog palette (`#RRGGBB` strings) onto every UI tone, deriving the secondary
    /// ones (active line, washes, dim text, heading) from the 16 base colors so dark and
    /// light palettes both keep clean contrast. Unparseable colors fall back to the default
    /// dark or light palette's value. Zeile's own themes map to their signature palettes.
    #[must_use]
    pub fn from_display_palette(p: &DisplayPalette) -> Self {
        match p.id.as_str() {
            "zeile-dark" => return Self::dark(),
            "zeile-light" => return Self::light(),
            _ => {}
        }
        let dark = !p.is_light;
        let base = if dark { Self::dark() } else { Self::light() };
        let bg = hex(&p.bg, base.bg);
        let elevated = hex(&p.bg_elevated, base.surface_alt);
        let panel = hex(&p.bg_panel, base.surface);
        let selection = hex(&p.bg_selection, base.selection);
        let border = hex(&p.border, base.border);
        let fg = hex(&p.fg, base.text);
        let muted = hex(&p.fg_muted, base.muted);
        let accent = hex(&p.accent, base.accent);
        let caret = hex(&p.caret, base.caret);
        let green = hex(&p.green, base.success);
        let yellow = hex(&p.yellow, base.warning);
        let red = hex(&p.red, base.error);
        let blue = hex(&p.blue, base.function);
        let purple = hex(&p.purple, base.keyword);
        let cyan = hex(&p.cyan, base.info);
        let orange = hex(&p.orange, base.number);
        // Contrast floors: syntax and status colors stay readable on the canvas, accents
        // and the caret stand out on both canvas and panels, and secondary text never fades
        // into the background (Catppuccin Latte's yellow, Kanagawa Lotus's muted text).
        let syntax = |c: u32| ensure_contrast_srgb(c, bg, SYNTAX_FLOOR);
        let both = |c: u32, min: f32| {
            let c = ensure_contrast_srgb(ensure_contrast_srgb(c, bg, min), panel, min);
            ensure_contrast_srgb(c, bg, min)
        };
        let green = syntax(green);
        let yellow = syntax(yellow);
        let red = syntax(red);
        let blue = syntax(blue);
        let purple = syntax(purple);
        let cyan = syntax(cyan);
        let orange = syntax(orange);
        let accent = both(accent, ACCENT_FLOOR);
        let caret = ensure_contrast_srgb(caret, bg, CARET_FLOOR);
        let muted = both(muted, SECONDARY_FLOOR);
        let dim = both(mix(muted, bg, 0.3), SECONDARY_FLOOR);
        let comment = ensure_contrast_srgb(mix(muted, bg, 0.08), bg, SECONDARY_FLOOR);
        let attribute = syntax(mix(yellow, orange, 0.5));
        // The selection fill must separate from the canvas without swallowing the text.
        let selection = ensure_contrast_srgb(selection, bg, SELECTION_FLOOR);
        // Washes are stronger on light backgrounds, where tinted surfaces read paler.
        let wash = if dark { 0.17 } else { 0.2 };
        // Pills and buttons need a surface that separates from both the panel and the canvas.
        let surface_alt = if contrast(elevated, panel) < 1.08 {
            mix(elevated, fg, if dark { 0.06 } else { 0.05 })
        } else {
            elevated
        };
        // A hairline that is never invisible against the panels it separates.
        let border = if contrast(border, panel) < 1.12 {
            mix(border, fg, if dark { 0.1 } else { 0.12 })
        } else {
            border
        };
        let code_bg = mix(elevated, fg, if dark { 0.05 } else { 0.04 });
        let mut out = Self {
            dark,
            bg,
            surface: panel,
            surface_alt,
            border,
            active_row: mix(bg, fg, if dark { 0.045 } else { 0.04 }),
            selection,
            selection_secondary: mix(selection, bg, 0.45),
            text: fg,
            muted,
            dim,
            accent,
            caret,
            caret_secondary: mix(caret, bg, 0.4),
            success: green,
            warning: yellow,
            error: red,
            info: cyan,
            keyword: purple,
            type_: yellow,
            function: blue,
            string: green,
            comment,
            number: orange,
            macro_: cyan,
            attribute,
            operator: cyan,
            heading: if dark {
                mix(fg, 0xffffff, 0.3)
            } else {
                mix(fg, 0x000000, 0.3)
            },
            link: blue,
            // Inline code stays neutral ink on its chip: a hint of the keyword hue, never a
            // saturated pink that bleeds into the prose around it.
            code_fg: ensure_contrast_srgb(mix(fg, purple, 0.12), code_bg, 4.5),
            code_bg,
            diff_add_bg: mix(bg, green, wash),
            diff_del_bg: mix(bg, red, wash),
            diff_mod_bg: mix(bg, yellow, wash),
            search_bg: mix(bg, yellow, if dark { 0.32 } else { 0.42 }),
            ..Self::UNDERIVED
        };
        out.derive_aids();
        out
    }
}

/// The smallest WCAG contrast between the rail and the canvas (a hairline separates them too).
pub(crate) const RAIL_STEP: f32 = 1.025;
/// The smallest WCAG contrast between neighboring elevation levels.
pub(crate) const ELEVATION_STEP: f32 = 1.05;
/// Hairlines stay visible against the canvas and the rail.
pub(crate) const HAIRLINE_FLOOR: f32 = 1.2;
/// Firm hairlines (focused edges, hovered controls).
pub(crate) const HAIRLINE_STRONG_FLOOR: f32 = 1.45;
/// Indent guides read as a whisper, never as noise.
pub(crate) const GUIDE_FLOOR: f32 = 1.15;
/// The guide of the caret's block stands out from the rest.
pub(crate) const GUIDE_ACTIVE_FLOOR: f32 = 1.7;
/// Minimum contrast of the glyph inside a block caret.
pub(crate) const ON_CARET_FLOOR: f32 = 4.5;

/// `c` pushed away from `from` until their contrast reaches `min`: toward white when
/// `lighter`, else toward black, and the other way when that extreme cannot get there.
pub(crate) fn separate(c: u32, from: u32, min: f32, lighter: bool) -> u32 {
    if contrast(c, from) >= min {
        return c;
    }
    let toward = |target: u32| {
        let mut t = 0.0_f32;
        while t < 1.0 {
            t = (t + 0.02).min(1.0);
            let m = mix(c, target, t);
            if contrast(m, from) >= min {
                return Some(m);
            }
        }
        None
    };
    let (first, second) = if lighter {
        (0xffffff, 0x000000)
    } else {
        (0x000000, 0xffffff)
    };
    toward(first).or_else(|| toward(second)).unwrap_or(c)
}

/// The glyph color inside a block caret: whichever of the canvas, the text, black, or white
/// reads best on `caret`, pushed until it clears [`ON_CARET_FLOOR`].
fn on_caret(caret: u32, bg: u32, fg: u32) -> u32 {
    let best = [bg, fg, 0x000000, 0xffffff]
        .into_iter()
        .max_by(|a, b| contrast(*a, caret).total_cmp(&contrast(*b, caret)))
        .unwrap_or(bg);
    // Prefer the theme's own ink when it already clears the floor.
    let own = [bg, fg]
        .into_iter()
        .filter(|c| contrast(*c, caret) >= ON_CARET_FLOOR)
        .max_by(|a, b| contrast(*a, caret).total_cmp(&contrast(*b, caret)));
    ensure_contrast_srgb(own.unwrap_or(best), caret, ON_CARET_FLOOR)
}

/// sRGB channels of `0xRRGGBB` in `0.0..=1.0`.
fn channels(c: u32) -> [f32; 3] {
    [
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
    ]
}

/// Hue (degrees), saturation, and lightness of `0xRRGGBB`.
pub(crate) fn to_hsl(c: u32) -> (f32, f32, f32) {
    let [r, g, b] = channels(c);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(f32::EPSILON);
    let h = if (max - r).abs() <= f32::EPSILON {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if (max - g).abs() <= f32::EPSILON {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l)
}

/// `0xRRGGBB` from hue (degrees), saturation, and lightness.
pub(crate) fn from_hsl(h: f32, s: f32, l: f32) -> u32 {
    let h = h.rem_euclid(360.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let ch = |v: f32| (((v + m).clamp(0.0, 1.0) * 255.0).round() as u32).min(255);
    (ch(r) << 16) | (ch(g) << 8) | ch(b)
}

/// The shortest distance between two hues, in degrees.
pub(crate) fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// The violet agents paint their edits with: the keyword hue pulled toward violet, kept
/// apart from the accent, and legible on the canvas.
fn agent_violet(keyword: u32, accent: u32, bg: u32, dark: bool) -> u32 {
    const VIOLET: f32 = 272.0;
    let (kh, ks, _) = to_hsl(keyword);
    let mut h = if ks < 0.15 {
        VIOLET
    } else {
        // Blend along the shorter arc from the keyword hue to violet.
        let delta = ((VIOLET - kh + 540.0).rem_euclid(360.0)) - 180.0;
        kh + delta * 0.7
    };
    let (ah, as_, _) = to_hsl(accent);
    if as_ > 0.2 && hue_distance(h, ah) < AGENT_HUE_GAP {
        let away = if (h - ah).rem_euclid(360.0) < 180.0 {
            1.0
        } else {
            -1.0
        };
        h = ah + away * AGENT_HUE_GAP;
    }
    let c = from_hsl(h, ks.clamp(0.5, 0.72), if dark { 0.72 } else { 0.47 });
    ensure_contrast_srgb(c, bg, SYNTAX_FLOOR)
}

/// The smallest hue gap between the agent violet and a saturated accent.
pub(crate) const AGENT_HUE_GAP: f32 = 28.0;

/// Paint-only padding of inline code chips (vertical breathing room; the horizontal room is
/// laid out by thin spaces the composer inserts).
pub(crate) const INLINE_CODE_PAD: f32 = 3.0;

/// Paint-only padding of note pills (tags, TODO keywords).
const PILL_PAD: f32 = 2.5;
/// Tag pills pad less, so the space between adjacent tags (`#architecture #editor`) shows
/// as a clear gap between two pills instead of their washes touching.
const TAG_PAD: f32 = 1.0;

/// A pill's text size: a fraction of the line's size, so pills on large headings stay
/// compact, but never smaller than readable body text allows.
fn pill_size(base_size: f32, scale: f32) -> f32 {
    (base_size * scale).max(11.0).min(base_size)
}

/// Minimum WCAG contrast of syntax and status colors on the editor canvas.
pub(crate) const SYNTAX_FLOOR: f32 = 3.8;
/// Minimum contrast of the accent on the canvas and panels.
pub(crate) const ACCENT_FLOOR: f32 = 3.2;
/// Minimum contrast of the caret on the canvas: WCAG's 3:1 for non-text marks.
pub(crate) const CARET_FLOOR: f32 = 3.0;
/// Minimum contrast of muted and dim text on the canvas and panels.
pub(crate) const SECONDARY_FLOOR: f32 = 3.0;
/// Minimum contrast between the selection fill and the canvas, so a selection is visible.
pub(crate) const SELECTION_FLOOR: f32 = 1.25;

/// `fg` nudged until its WCAG contrast on `bg` reaches `min_ratio`: darkened toward black
/// on a light background, lightened toward white on a dark one, in small sRGB steps so the
/// hue survives. Colors that already meet the floor come back unchanged.
#[must_use]
pub(crate) fn ensure_contrast_srgb(fg: u32, bg: u32, min_ratio: f32) -> u32 {
    if contrast(fg, bg) >= min_ratio {
        return fg;
    }
    // Move toward whichever extreme can separate further from this background.
    let target = if contrast(0x000000, bg) >= contrast(0xffffff, bg) {
        0x000000
    } else {
        0xffffff
    };
    let mut t = 0.0_f32;
    while t < 1.0 {
        t = (t + 0.02).min(1.0);
        let c = mix(fg, target, t);
        if contrast(c, bg) >= min_ratio {
            return c;
        }
    }
    target
}

/// `#RRGGBB` as `0xRRGGBB`, or `fallback` when it does not parse.
fn hex(color: &str, fallback: u32) -> u32 {
    zeile_display::parse_hex_rgb(color).map_or(fallback, |(r, g, b)| {
        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
    })
}

/// Interpolates two `0xRRGGBB` colors channel by channel in sRGB; `t = 0` is `a`.
#[must_use]
pub(crate) fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let x = ((a >> shift) & 0xff) as f32;
        let y = ((b >> shift) & 0xff) as f32;
        ((x + (y - x) * t).round() as u32).min(255) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// WCAG relative luminance of `0xRRGGBB`.
fn luminance(c: u32) -> f32 {
    let l = lin(c);
    0.2126 * l.r + 0.7152 * l.g + 0.0722 * l.b
}

/// WCAG contrast ratio of two `0xRRGGBB` colors.
#[must_use]
pub(crate) fn contrast(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::dark()
    }
}

/// Converts `0xRRGGBB` sRGB to Rune's linear color.
#[must_use]
pub(crate) fn lin(hex: u32) -> Color {
    fn to_lin(c: u32) -> f32 {
        let s = (c & 0xff) as f32 / 255.0;
        if s <= 0.040_45 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    Color {
        r: to_lin(hex >> 16),
        g: to_lin(hex >> 8),
        b: to_lin(hex),
        a: 1.0,
    }
}

/// Resolved theme colors, and the style of every part. Made once per change.
#[derive(Debug, Clone)]
pub(crate) struct Theme {
    /// What style layers change. Empty in [`crate::UiState::plain_theme`].
    pub styles: Rc<StyleTable>,
    pub dark: bool,
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub border: Color,
    pub active_row: Color,
    pub selection: Color,
    pub selection_secondary: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
    pub accent: Color,
    pub caret: Color,
    pub caret_secondary: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    pub keyword: Color,
    pub type_: Color,
    pub function: Color,
    pub string: Color,
    pub comment: Color,
    pub number: Color,
    pub macro_: Color,
    pub attribute: Color,
    pub operator: Color,
    pub heading: Color,
    pub link: Color,
    pub code_fg: Color,
    pub code_bg: Color,
    pub diff_add_bg: Color,
    pub diff_del_bg: Color,
    pub diff_mod_bg: Color,
    pub search_bg: Color,
    /// Drop shadows under floating cards.
    pub shadow: Color,
    /// The dimming layer behind modal overlays.
    pub scrim: Color,
    /// Text drawn on an `accent` fill.
    pub on_accent: Color,
    /// Text drawn on a `success` fill.
    pub on_success: Color,
    /// Text drawn on a `warning` fill.
    pub on_warning: Color,
    /// Text drawn on a `keyword` fill.
    pub on_keyword: Color,
    /// Notes and Org faces (wikilinks, tags, TODO pills, dates).
    pub notes: NoteTones<Color>,
    /// Elevation level 0: the rail (command strip, sidebar, status line).
    pub chrome: Color,
    /// Elevation level 2: chips and cards on the canvas.
    pub raised: Color,
    /// Elevation level 3: floating popovers and sheets.
    pub float: Color,
    pub hairline: Color,
    pub hairline_strong: Color,
    pub accent_soft: Color,
    pub accent_glow: Color,
    pub guide: Color,
    pub guide_active: Color,
    pub bracket_match: Color,
    pub ruler_track: Color,
    /// Agent provenance (violet).
    pub agent: Color,
    pub text_inactive: Color,
    /// The glyph inside a block caret.
    pub on_caret: Color,
    /// Text drawn on an `agent` fill.
    pub on_agent: Color,
}

/// Wash strength of note pills (tags, TODO keywords) over the canvas.
const PILL_WASH_DARK: f32 = 0.2;
const PILL_WASH_LIGHT: f32 = 0.16;
/// Minimum contrast of pill text on its own wash.
pub(crate) const PILL_FLOOR: f32 = 4.0;

/// The tones of the notes and Org faces: pill text with its wash, and plain tints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct NoteTones<C> {
    pub heading4: C,
    pub wiki: C,
    pub wiki_line: C,
    pub tag: C,
    pub tag_bg: C,
    pub todo: C,
    pub todo_bg: C,
    pub progress: C,
    pub progress_bg: C,
    pub done: C,
    pub done_bg: C,
    pub priority: C,
    pub date: C,
}

impl NoteTones<u32> {
    /// Derives the note tones from a palette in sRGB, so every pill keeps its text legible
    /// on its own wash and plain tints stay legible on the canvas.
    pub(crate) fn from_palette(p: &ThemePalette) -> Self {
        let wash_t = if p.dark {
            PILL_WASH_DARK
        } else {
            PILL_WASH_LIGHT
        };
        let pill = |c: u32| {
            let bg = mix(p.bg, c, wash_t);
            (ensure_contrast_srgb(c, bg, PILL_FLOOR), bg)
        };
        let (tag, tag_bg) = pill(p.keyword);
        let (todo, todo_bg) = pill(p.error);
        let (progress, progress_bg) = pill(p.warning);
        // Finished work recedes: a muted green on a fainter wash.
        let done_tone = mix(p.success, p.muted, 0.35);
        let done_bg = mix(p.bg, done_tone, wash_t * 0.75);
        let done = ensure_contrast_srgb(done_tone, done_bg, PILL_FLOOR);
        let wiki = ensure_contrast_srgb(p.accent, p.bg, 4.5);
        Self {
            heading4: ensure_contrast_srgb(mix(p.heading, p.accent, 0.25), p.bg, 4.5),
            wiki,
            wiki_line: mix(p.bg, wiki, 0.55),
            tag,
            tag_bg,
            todo,
            todo_bg,
            progress,
            progress_bg,
            done,
            done_bg,
            priority: ensure_contrast_srgb(p.number, p.bg, SYNTAX_FLOOR),
            date: ensure_contrast_srgb(p.info, p.bg, SYNTAX_FLOOR),
        }
    }

    fn lin(&self) -> NoteTones<Color> {
        NoteTones {
            heading4: lin(self.heading4),
            wiki: lin(self.wiki),
            wiki_line: lin(self.wiki_line),
            tag: lin(self.tag),
            tag_bg: lin(self.tag_bg),
            todo: lin(self.todo),
            todo_bg: lin(self.todo_bg),
            progress: lin(self.progress),
            progress_bg: lin(self.progress_bg),
            done: lin(self.done),
            done_bg: lin(self.done_bg),
            priority: lin(self.priority),
            date: lin(self.date),
        }
    }
}

/// Whichever of `bg` or `text` reads better on `fill`.
fn on_fill(p: &ThemePalette, fill: u32) -> Color {
    if contrast(fill, p.bg) >= contrast(fill, p.text) {
        lin(p.bg)
    } else {
        lin(p.text)
    }
}

impl Theme {
    pub(crate) fn from_palette(p: &ThemePalette) -> Self {
        Self {
            styles: Rc::default(),
            dark: p.dark,
            bg: lin(p.bg),
            surface: lin(p.surface),
            surface_alt: lin(p.surface_alt),
            border: lin(p.border),
            active_row: lin(p.active_row),
            selection: lin(p.selection),
            selection_secondary: lin(p.selection_secondary),
            text: lin(p.text),
            muted: lin(p.muted),
            dim: lin(p.dim),
            accent: lin(p.accent),
            caret: lin(p.caret),
            caret_secondary: lin(p.caret_secondary),
            success: lin(p.success),
            warning: lin(p.warning),
            error: lin(p.error),
            info: lin(p.info),
            keyword: lin(p.keyword),
            type_: lin(p.type_),
            function: lin(p.function),
            string: lin(p.string),
            comment: lin(p.comment),
            number: lin(p.number),
            macro_: lin(p.macro_),
            attribute: lin(p.attribute),
            operator: lin(p.operator),
            heading: lin(p.heading),
            link: lin(p.link),
            code_fg: lin(p.code_fg),
            code_bg: lin(p.code_bg),
            diff_add_bg: lin(p.diff_add_bg),
            diff_del_bg: lin(p.diff_del_bg),
            diff_mod_bg: lin(p.diff_mod_bg),
            search_bg: lin(p.search_bg),
            shadow: Color::BLACK.alpha(if p.dark { 0.5 } else { 0.16 }),
            scrim: Color::BLACK.alpha(if p.dark { 0.45 } else { 0.2 }),
            on_accent: on_fill(p, p.accent),
            on_success: on_fill(p, p.success),
            on_warning: on_fill(p, p.warning),
            on_keyword: on_fill(p, p.keyword),
            notes: NoteTones::from_palette(p).lin(),
            chrome: lin(p.chrome),
            raised: lin(p.raised),
            float: lin(p.float),
            hairline: lin(p.hairline),
            hairline_strong: lin(p.hairline_strong),
            accent_soft: lin(p.accent_soft),
            accent_glow: lin(p.accent_glow),
            guide: lin(p.guide),
            guide_active: lin(p.guide_active),
            bracket_match: lin(p.bracket_match),
            ruler_track: lin(p.ruler_track),
            agent: lin(p.agent),
            text_inactive: lin(p.text_inactive),
            on_caret: lin(p.on_caret),
            on_agent: on_fill(p, p.agent),
        }
    }

    /// The span a display face paints with, before any selection or caret is layered on.
    pub(crate) fn face_span(
        &self,
        face: DisplayFace,
        start: usize,
        end: usize,
        base_size: f32,
    ) -> Option<Span> {
        let span = Span::new(start, end);
        let span = match face {
            DisplayFace::Plain => return None,
            DisplayFace::Muted => span.color(self.muted),
            DisplayFace::SyntaxDim => span.color(self.dim),
            DisplayFace::Accent => span.color(self.accent).weight(600.0),
            DisplayFace::Keyword => span.color(self.keyword),
            DisplayFace::Type => span.color(self.type_),
            DisplayFace::Function => span.color(self.function),
            DisplayFace::String => span.color(self.string),
            DisplayFace::Comment => span.color(self.comment).italic(),
            DisplayFace::Number => span.color(self.number),
            DisplayFace::Macro => span.color(self.macro_),
            DisplayFace::Attribute => span.color(self.attribute),
            DisplayFace::Operator => span.color(self.operator),
            DisplayFace::Heading1 | DisplayFace::Heading2 | DisplayFace::Heading3 => {
                span.color(self.heading).weight(700.0)
            }
            DisplayFace::Bold => span.weight(700.0).color(self.heading),
            DisplayFace::Italic => span.italic(),
            // A neutral raised chip; the composer adds the fill as a padded span box so it
            // never touches the prose around it.
            DisplayFace::InlineCode => span
                .mono()
                .size((base_size - 1.5).max(9.0))
                .color(self.code_fg),
            DisplayFace::Quote => span.color(self.muted).italic(),
            DisplayFace::Link => span.color(self.link).underline(self.link.alpha(0.6)),
            DisplayFace::Strikethrough => span.color(self.muted),
            DisplayFace::DiffAdd => span.color(self.success),
            DisplayFace::DiffDel => span.color(self.error),
            DisplayFace::DiffMod => span.color(self.warning),
            DisplayFace::Error => span.color(self.error),
            DisplayFace::Warning => span.color(self.warning),
            DisplayFace::Info => span.color(self.info),
            DisplayFace::Hint => span.color(self.muted),
            DisplayFace::Heading4 => span.color(self.notes.heading4).weight(680.0),
            DisplayFace::WikiLink => span
                .color(self.notes.wiki)
                .weight(560.0)
                .underline(self.notes.wiki_line),
            DisplayFace::Tag => span
                .color(self.notes.tag)
                .weight(560.0)
                .size(pill_size(base_size, 0.66))
                .bg(self.notes.tag_bg, TAG_PAD),
            DisplayFace::OrgTodo => span
                .color(self.notes.todo)
                .weight(760.0)
                .size(pill_size(base_size, 0.72))
                .bg(self.notes.todo_bg, PILL_PAD),
            DisplayFace::OrgInProgress => span
                .color(self.notes.progress)
                .weight(760.0)
                .size(pill_size(base_size, 0.72))
                .bg(self.notes.progress_bg, PILL_PAD),
            DisplayFace::OrgDone => span
                .color(self.notes.done)
                .weight(600.0)
                .size(pill_size(base_size, 0.72))
                .bg(self.notes.done_bg, PILL_PAD),
            DisplayFace::OrgPriority => span.color(self.notes.priority).weight(760.0),
            DisplayFace::OrgDate => span.color(self.notes.date).weight(500.0),
        };
        Some(span)
    }

    pub(crate) fn face_color(&self, face: DisplayFace) -> Color {
        self.face_span(face, 0, 1, 14.0)
            .and_then(|s| s.color)
            .unwrap_or(self.text)
    }

    pub(crate) const fn bg_color(&self, bg: BgKind) -> Color {
        match bg {
            BgKind::DiffAdd => self.diff_add_bg,
            BgKind::DiffDel => self.diff_del_bg,
            BgKind::DiffMod => self.diff_mod_bg,
            BgKind::SearchMatch => self.search_bg,
            BgKind::Highlight => self.selection_secondary,
        }
    }

    pub(crate) fn underline_color(&self, kind: UnderlineKind, face: DisplayFace) -> Color {
        match (kind, face) {
            (_, DisplayFace::Error) => self.error,
            (_, DisplayFace::Warning) => self.warning,
            (_, DisplayFace::Info) => self.info,
            (UnderlineKind::Wavy, _) => self.error,
            _ => self.face_color(face),
        }
    }

    pub(crate) const fn severity_color(&self, severity: DiagSeverity) -> Color {
        match severity {
            DiagSeverity::Error => self.error,
            DiagSeverity::Warning => self.warning,
            DiagSeverity::Info => self.info,
            DiagSeverity::Hint => self.muted,
        }
    }

    pub(crate) const fn gutter_color(&self, mark: GutterMark) -> Option<Color> {
        match mark {
            GutterMark::None => None,
            GutterMark::Added => Some(self.success),
            GutterMark::Modified => Some(self.warning),
            GutterMark::Deleted => Some(self.error),
        }
    }

    pub(crate) const fn proto_face(&self, face: Face) -> Color {
        match face {
            Face::Default | Face::Code => self.text,
            Face::Muted => self.muted,
            Face::Accent | Face::Keyword => self.accent,
            Face::Success | Face::DiffAdd => self.success,
            Face::Warning => self.warning,
            Face::Error | Face::DiffDel => self.error,
            Face::Heading => self.heading,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_converts_to_linear_light() {
        let white = lin(0xffffff);
        assert!((white.r - 1.0).abs() < 1e-6);
        let mid = lin(0x808080);
        // sRGB 50% grey is about 21.6% linear light.
        assert!((mid.g - 0.2158).abs() < 1e-3, "{}", mid.g);
        assert_eq!(lin(0x000000).b, 0.0);
    }

    fn display(id: &str) -> ThemePalette {
        ThemePalette::from_display_palette(&zeile_display::builtin_theme_by_name(id).unwrap())
    }

    #[test]
    fn every_builtin_converts_with_legible_tones() {
        for p in zeile_display::builtin_themes() {
            let t = ThemePalette::from_display_palette(&p);
            assert_eq!(t.dark, !p.is_light, "{}", p.id);
            assert!(contrast(t.text, t.bg) >= 4.5, "{} text", p.id);
            assert!(contrast(t.border, t.surface) >= 1.08, "{} border", p.id);
            assert_ne!(t.active_row, t.bg, "{} active line", p.id);
            assert_ne!(t.diff_add_bg, t.bg, "{} diff wash", p.id);
        }
    }

    #[test]
    fn ensure_contrast_darkens_on_light_and_lightens_on_dark() {
        // Catppuccin Latte's yellow on its base is about 2.3:1.
        let latte_yellow = 0xdf8e1d;
        let latte_bg = 0xeff1f5;
        assert!(contrast(latte_yellow, latte_bg) < 3.0);
        let fixed = ensure_contrast_srgb(latte_yellow, latte_bg, 3.8);
        assert!(contrast(fixed, latte_bg) >= 3.8);
        assert!(luminance(fixed) < luminance(latte_yellow), "darkened");
        let dark = ensure_contrast_srgb(0x303040, 0x1e1e2e, 3.0);
        assert!(contrast(dark, 0x1e1e2e) >= 3.0);
        assert!(luminance(dark) > luminance(0x303040), "lightened");
        // Already legible colors are untouched.
        assert_eq!(ensure_contrast_srgb(0xffffff, 0x000000, 4.5), 0xffffff);
    }

    #[test]
    fn every_builtin_meets_its_contrast_floors() {
        let themes = zeile_display::builtin_themes();
        assert_eq!(themes.len(), 42);
        let (mut dark, mut light) = (0, 0);
        for p in themes {
            let t = ThemePalette::from_display_palette(&p);
            if t.dark {
                dark += 1;
            } else {
                light += 1;
            }
            let id = &p.id;
            let check = |name: &str, fg: u32, bg: u32, min: f32| {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= min,
                    "{id}: {name} {fg:06x} on {bg:06x} is {ratio:.2}:1, below {min}:1"
                );
            };
            check("fg", t.text, t.bg, 4.5);
            check("dim", t.dim, t.bg, SECONDARY_FLOOR);
            check("dim/panel", t.dim, t.surface, SECONDARY_FLOOR);
            check("muted", t.muted, t.bg, SECONDARY_FLOOR);
            check("muted/panel", t.muted, t.surface, SECONDARY_FLOOR);
            check("caret", t.caret, t.bg, CARET_FLOOR);
            check("accent", t.accent, t.bg, ACCENT_FLOOR);
            check("accent/panel", t.accent, t.surface, ACCENT_FLOOR);
            for (name, c) in [
                ("ty", t.type_),
                ("string", t.string),
                ("keyword", t.keyword),
                ("func", t.function),
                ("number", t.number),
                ("attr", t.attribute),
                ("error", t.error),
                ("warning", t.warning),
                ("info", t.info),
            ] {
                check(name, c, t.bg, SYNTAX_FLOOR);
            }
            check("selection", t.selection, t.bg, SELECTION_FLOOR);
            let n = NoteTones::from_palette(&t);
            for (name, fg, bg) in [
                ("tag pill", n.tag, n.tag_bg),
                ("todo pill", n.todo, n.todo_bg),
                ("progress pill", n.progress, n.progress_bg),
                ("done pill", n.done, n.done_bg),
            ] {
                check(name, fg, bg, PILL_FLOOR);
                assert_ne!(bg, t.bg, "{id}: {name} wash is visible");
            }
            check("heading4", n.heading4, t.bg, 4.5);
            check("wikilink", n.wiki, t.bg, 4.5);
            check("priority", n.priority, t.bg, SYNTAX_FLOOR);
            check("date", n.date, t.bg, SYNTAX_FLOOR);
            // Text stays readable on top of the selection.
            check("fg/selection", t.text, t.selection, 3.0);
        }
        assert!(dark > 0 && light > 0, "{dark} dark, {light} light");
    }

    #[test]
    fn catppuccin_mocha_maps_its_base_colors() {
        let t = display("catppuccin-mocha");
        assert!(t.dark);
        assert_eq!(t.bg, 0x1e1e2e);
        let latte = display("catppuccin-latte");
        assert!(!latte.dark);
        assert!(contrast(latte.text, latte.bg) >= 4.5);
        // Washes stay between the canvas and the tint.
        assert_ne!(latte.diff_del_bg, latte.bg);
    }

    #[test]
    fn mix_interpolates_channels() {
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(mix(0x102030, 0x102030, 0.7), 0x102030);
        assert_eq!(mix(0xff0000, 0x0000ff, 0.0), 0xff0000);
    }

    #[test]
    fn zeile_themes_carry_the_signature_amber_caret() {
        let dark = display("zeile-dark");
        assert_eq!(dark, ThemePalette::dark());
        assert_eq!(dark.caret, 0xe8a33d);
        assert_eq!(
            (dark.bg, dark.chrome, dark.raised, dark.float),
            (0x0f1117, 0x0b0d12, 0x161922, 0x1b202b)
        );
        let light = display("zeile-light");
        assert_eq!(light, ThemePalette::light());
        assert_eq!(light.caret, 0xc87d18);
        assert!(!light.dark);
        // Other themes stay faithful to their authors' canvases.
        assert_eq!(display("tokyo-night").bg, 0x1a1b26);
    }

    #[test]
    fn every_builtin_derives_a_separated_elevation_ladder_and_legible_aids() {
        let themes = zeile_display::builtin_themes();
        assert_eq!(themes.len(), 42);
        for p in themes {
            let t = ThemePalette::from_display_palette(&p);
            let id = &p.id;
            let check = |name: &str, a: u32, b: u32, min: f32| {
                let ratio = contrast(a, b);
                assert!(
                    ratio >= min - 1e-4,
                    "{id}: {name} {a:06x} vs {b:06x} is {ratio:.3}:1, below {min}:1"
                );
            };
            check("rail/canvas", t.chrome, t.bg, RAIL_STEP);
            check("raised/canvas", t.raised, t.bg, ELEVATION_STEP);
            if t.dark {
                check("float/raised", t.float, t.raised, ELEVATION_STEP);
                assert!(luminance(t.raised) > luminance(t.bg), "{id}: raised lifts");
                assert!(
                    luminance(t.float) > luminance(t.raised),
                    "{id}: float lifts"
                );
            } else {
                check("float/rail", t.float, t.chrome, 1.02);
            }
            check("hairline/canvas", t.hairline, t.bg, HAIRLINE_FLOOR);
            check("hairline/rail", t.hairline, t.chrome, HAIRLINE_FLOOR);
            check(
                "hairline strong",
                t.hairline_strong,
                t.bg,
                HAIRLINE_STRONG_FLOOR,
            );
            check("guide", t.guide, t.bg, GUIDE_FLOOR);
            check("active guide", t.guide_active, t.bg, GUIDE_ACTIVE_FLOOR);
            check("text/bracket", t.text, t.bracket_match, 4.5);
            check("glyph in caret", t.on_caret, t.caret, ON_CARET_FLOOR);
            check("inactive text", t.text_inactive, t.bg, 4.5);
            check("agent", t.agent, t.bg, SYNTAX_FLOOR);
            check("inline code", t.code_fg, t.raised, 4.5);
            assert_ne!(t.accent_soft, t.bg, "{id}: accent wash shows");
            let (ah, as_, _) = to_hsl(t.accent);
            let (gh, _, _) = to_hsl(t.agent);
            if as_ > 0.2 {
                assert!(
                    hue_distance(ah, gh) >= AGENT_HUE_GAP - 6.0,
                    "{id}: agent {:06x} too close to accent {:06x}",
                    t.agent,
                    t.accent
                );
            }
        }
    }

    #[test]
    fn hsl_round_trips_and_hue_distance_wraps() {
        for c in [0x7aa2f7, 0xe8a33d, 0x101010, 0xffffff, 0xbb9af7] {
            let (h, s, l) = to_hsl(c);
            let back = from_hsl(h, s, l);
            for shift in [16, 8, 0] {
                let a = (c >> shift) & 0xff;
                let b = (back >> shift) & 0xff;
                assert!(a.abs_diff(b) <= 1, "{c:06x} -> {back:06x}");
            }
        }
        assert!((hue_distance(350.0, 10.0) - 20.0).abs() < 1e-4);
        assert!((hue_distance(90.0, 270.0) - 180.0).abs() < 1e-4);
    }

    #[test]
    fn separate_moves_until_the_step_shows() {
        let c = separate(0x101010, 0x101010, 1.1, true);
        assert!(contrast(c, 0x101010) >= 1.1);
        assert!(luminance(c) > luminance(0x101010));
        // Pure black cannot get darker: it turns the other way.
        let c = separate(0x000000, 0x000000, 1.1, false);
        assert!(contrast(c, 0x000000) >= 1.1);
    }

    #[test]
    fn named_theme_picks_light_or_dark() {
        assert!(!ThemePalette::named("zeile-light").dark);
        assert!(ThemePalette::named("tokyonight").dark);
        assert!(!ThemePalette::named("my-light-custom").dark);
        assert!(ThemePalette::named("unknown").dark);
    }
}
