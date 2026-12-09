//! Theme colors as plain sRGB hex values, and their conversion to Rune's linear colors.

use rune::{Color, Span};
use zeile_display::ThemePalette as DisplayPalette;
use zeile_display::{BgKind, DiagSeverity, DisplayFace, GutterMark, UnderlineKind};
use zeile_protocol::Face;

/// Theme colors as `0xRRGGBB` sRGB values. The adapter converts them to the linear RGB
/// that Rune's `Color` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
}

impl ThemePalette {
    /// The default dark theme.
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            dark: true,
            bg: 0x0f1117,
            surface: 0x161922,
            surface_alt: 0x1d212c,
            border: 0x272c3a,
            active_row: 0x1a1f2b,
            selection: 0x2c3d63,
            selection_secondary: 0x263350,
            text: 0xe4e8f1,
            muted: 0x8b93a7,
            dim: 0x596176,
            accent: 0x7aa2f7,
            caret: 0x7ee2a8,
            caret_secondary: 0x5fae86,
            success: 0x7ee2a8,
            warning: 0xf2c36b,
            error: 0xf7768e,
            info: 0x7dcfff,
            keyword: 0xbb9af7,
            type_: 0xe0c27a,
            function: 0x7aa2f7,
            string: 0x9ece6a,
            comment: 0x5f6b85,
            number: 0xff9e64,
            macro_: 0x7dcfff,
            attribute: 0xe0af68,
            operator: 0x89ddff,
            heading: 0xf0f3fa,
            link: 0x7dcfff,
            code_fg: 0xf2a6c2,
            code_bg: 0x232838,
            diff_add_bg: 0x1d3527,
            diff_del_bg: 0x3d1f27,
            diff_mod_bg: 0x3a3220,
            search_bg: 0x5a4a1c,
        }
    }

    /// A light theme.
    #[must_use]
    pub const fn light() -> Self {
        Self {
            dark: false,
            bg: 0xfbfbfd,
            surface: 0xf1f2f6,
            surface_alt: 0xe8eaf0,
            border: 0xd5d8e0,
            active_row: 0xf0f3fa,
            selection: 0xc9d8f7,
            selection_secondary: 0xdbe4f8,
            text: 0x1f2330,
            muted: 0x5d6475,
            dim: 0x9aa1b2,
            accent: 0x2e5bd8,
            caret: 0x1a9c5b,
            caret_secondary: 0x5fb98a,
            success: 0x1a9c5b,
            warning: 0xb7791f,
            error: 0xd23a50,
            info: 0x1f7fb3,
            keyword: 0x8a3fd1,
            type_: 0x9a6b00,
            function: 0x2e5bd8,
            string: 0x3c7d1e,
            comment: 0x8890a2,
            number: 0xc2551d,
            macro_: 0x1f7fb3,
            attribute: 0xa1661b,
            operator: 0x3a6a8a,
            heading: 0x10131c,
            link: 0x1f6fb3,
            code_fg: 0xb0336a,
            code_bg: 0xe9ebf2,
            diff_add_bg: 0xd9f2df,
            diff_del_bg: 0xf8dadf,
            diff_mod_bg: 0xf6ecd0,
            search_bg: 0xf6e3a1,
        }
    }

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

    /// Maps a catalog palette (`#RRGGBB` strings) onto every UI tone, deriving the secondary
    /// ones (active line, washes, dim text, heading) from the 16 base colors so dark and
    /// light palettes both keep clean contrast. Unparseable colors fall back to the default
    /// dark or light palette's value.
    #[must_use]
    pub fn from_display_palette(p: &DisplayPalette) -> Self {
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
        let caret = ensure_contrast_srgb(caret, bg, ACCENT_FLOOR);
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
        Self {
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
            code_fg: mix(red, purple, 0.35),
            code_bg: mix(elevated, fg, if dark { 0.05 } else { 0.04 }),
            diff_add_bg: mix(bg, green, wash),
            diff_del_bg: mix(bg, red, wash),
            diff_mod_bg: mix(bg, yellow, wash),
            search_bg: mix(bg, yellow, if dark { 0.32 } else { 0.42 }),
        }
    }
}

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
/// Minimum contrast of the accent (canvas and panels) and the caret (canvas).
pub(crate) const ACCENT_FLOOR: f32 = 3.2;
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

/// Resolved theme colors for one frame.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Theme {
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
            DisplayFace::InlineCode => span
                .mono()
                .size((base_size - 1.5).max(9.0))
                .color(self.code_fg)
                .bg(self.code_bg, 3.0),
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
            check("caret", t.caret, t.bg, ACCENT_FLOOR);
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
    fn named_theme_picks_light_or_dark() {
        assert!(!ThemePalette::named("zeile-light").dark);
        assert!(ThemePalette::named("tokyonight").dark);
        assert!(!ThemePalette::named("my-light-custom").dark);
        assert!(ThemePalette::named("unknown").dark);
    }
}
