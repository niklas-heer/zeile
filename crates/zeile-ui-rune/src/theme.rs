//! Theme colors as plain sRGB hex values, and their conversion to Rune's linear colors.

use rune::{Color, Span};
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

    /// The palette for a theme name from `config.mr` (`light` or anything else for dark).
    #[must_use]
    pub fn named(name: &str) -> Self {
        if name.to_ascii_lowercase().contains("light") {
            Self::light()
        } else {
            Self::dark()
        }
    }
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

    #[test]
    fn named_theme_picks_light_or_dark() {
        assert!(!ThemePalette::named("zeile-light").dark);
        assert!(ThemePalette::named("tokyonight").dark);
    }
}
