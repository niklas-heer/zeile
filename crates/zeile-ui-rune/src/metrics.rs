//! Layout metrics shared by the views and the row cache: fixed chrome sizes, and the code
//! typography ([`CodeMetrics`]) that follows the user's font size and line height.

use zeile_protocol::{Part, PartState, PartStyle};

use crate::theme::Theme;

/// The OpenType features of code text: programming ligatures (`calt` contextual alternates
/// and `liga` standard ligatures) on, or both explicitly off so `->`, `!=`, and `>=` draw as
/// their separate characters.
#[must_use]
pub fn code_font_features(ligatures: bool) -> [([u8; 4], u16); 2] {
    let value = u16::from(ligatures);
    [(*b"calt", value), (*b"liga", value)]
}

/// Applies programming ligatures (`calt`, `liga`, `clig`) to a monospace code `El`.
///
/// Rune disables ligatures on `Family::Mono` at the element default level, while
/// span-level features (`El::span_features`) layer after that default. Setting them across
/// `0..byte_len` enables real OpenType ligatures when `ligatures` is true, and leaves
/// Rune's unligated default when false.
pub(crate) fn apply_code_ligatures(el: rune::El, byte_len: usize, ligatures: bool) -> rune::El {
    let el = el.font_features(code_font_features(ligatures));
    if ligatures && byte_len > 0 {
        el.span_features(0..byte_len, [(*b"calt", 1), (*b"liga", 1), (*b"clig", 1)])
    } else {
        el
    }
}

/// Code typography and geometry for the frame being built, from the host's view preferences
/// and active style rules (`editor.text`, `editor.gutter`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CodeMetrics {
    /// Code font size in points.
    pub font: f32,
    /// Height of a Code, raw, or generated row, in whole points. Fixed per frame so
    /// `virtual_row_heights` is exact.
    pub line_h: f32,
    /// Advance of one monospace column in the code font, measured including `letter_spacing`
    /// (pointer mapping, caret placement, horizontal scroll, hanging indents).
    pub char_w: f32,
    /// Programming ligatures are on.
    pub ligatures: bool,
    /// Extra letter spacing in points, from `editor.text` `spacing` (tenths of a point).
    pub letter_spacing: f32,
    /// Extra horizontal inset beside code text, from `editor.text` `pad_x`.
    pub text_pad_x: f32,
    /// Explicit line-number column width, from `editor.gutter` `width`.
    pub gutter_width: Option<f32>,
    /// Horizontal padding around the gutter, from `editor.gutter` `pad_x`.
    pub gutter_pad_x: f32,
}

impl Default for CodeMetrics {
    fn default() -> Self {
        Self {
            font: 14.0,
            line_h: 20.0,
            char_w: 14.0 * MONO_ADVANCE_EM,
            ligatures: true,
            letter_spacing: 0.0,
            text_pad_x: 0.0,
            gutter_width: None,
            gutter_pad_x: 0.0,
        }
    }
}

impl CodeMetrics {
    /// The OpenType features for code text ([`code_font_features`]).
    pub(crate) fn features(self) -> [([u8; 4], u16); 2] {
        code_font_features(self.ligatures)
    }

    /// Width of the line-number column: explicit `editor.gutter` `width` when styled, else
    /// five digits of the code font, never narrower than [`GUTTER_W`].
    pub(crate) fn gutter_w(self) -> f32 {
        self.gutter_width
            .unwrap_or_else(|| (self.char_w * 5.0 + 10.0).max(GUTTER_W).round())
    }

    /// Left edge of code text inside a row: gutter padding, git bar, line numbers, fold
    /// column, and text inset.
    pub(crate) fn code_text_x(self) -> f32 {
        MARK_W + self.gutter_w() + TEXT_GAP + self.gutter_pad_x * 2.0 + self.text_pad_x
    }

    /// A key that changes whenever row specs projected with these metrics would differ.
    pub(crate) fn cache_key(self) -> [u32; 6] {
        [
            self.char_w.to_bits(),
            self.line_h.to_bits(),
            self.letter_spacing.to_bits(),
            self.text_pad_x.to_bits(),
            self.gutter_width.map_or(u32::MAX, f32::to_bits),
            self.gutter_pad_x.to_bits(),
        ]
    }
}

/// Advance of one column of a typical monospace face, in ems: the estimate used before the
/// code font can be measured.
pub(crate) const MONO_ADVANCE_EM: f32 = 0.6;
/// Body font size of rich Markdown.
pub(crate) const MD_FONT: f32 = 15.5;
/// Base line height of rich Markdown, used for row estimates.
pub(crate) const MD_LINE_H: f32 = 27.0;
/// Width of the line-number column.
pub(crate) const GUTTER_W: f32 = 52.0;
/// Width of the git change bar plus its margin.
pub(crate) const MARK_W: f32 = 10.0;
/// Width of the fold and diagnostic column after the line numbers.
pub(crate) const FOLD_W: f32 = 12.0;
/// Gap between the line numbers and the text (the fold column included).
pub(crate) const TEXT_GAP: f32 = 14.0;
/// Horizontal padding of rich Markdown rows.
pub(crate) const MD_PAD_X: f32 = 36.0;
/// Height of the top command strip.
pub(crate) const STRIP_H: f32 = 34.0;
/// Height of the top command strip in compact chrome.
pub(crate) const COMPACT_STRIP_H: f32 = 26.0;
/// Height of a pane's tab strip.
pub(crate) const TAB_H: f32 = 32.0;
/// Height of a pane's tab strip in compact chrome.
pub(crate) const COMPACT_TAB_H: f32 = 26.0;
/// Height of a pane's breadcrumb.
pub(crate) const CRUMB_H: f32 = 22.0;
/// Height of the status line.
pub(crate) const STATUS_H: f32 = 24.0;

/// Height of the top command strip for the active chrome density.
pub(crate) const fn strip_h(compact: bool) -> f32 {
    if compact { COMPACT_STRIP_H } else { STRIP_H }
}

/// Height of a pane's tab strip for the active chrome density.
pub(crate) const fn tab_h(compact: bool) -> f32 {
    if compact { COMPACT_TAB_H } else { TAB_H }
}

/// The finished size of the window's bars, after the density and the style. What draws a bar,
/// what sizes the text beside it and what floats over it all read them here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Bars {
    pub strip: f32,
    pub tabs: f32,
    pub crumb: f32,
    pub status: f32,
    /// How wide a split divider is, its grab area included.
    pub divider: f32,
}

impl Bars {
    /// The bars of the theme `t`. They are measured once per theme, so this only reads them.
    pub(crate) const fn of(t: &Theme, compact: bool) -> Self {
        t.bars[compact as usize]
    }

    /// The bars without any rule.
    pub(crate) const fn built(compact: bool) -> Self {
        Self {
            strip: strip_h(compact),
            tabs: tab_h(compact),
            crumb: CRUMB_H,
            status: STATUS_H,
            divider: DIVIDER_HIT,
        }
    }

    /// The bars of `t` with its rules. A bar grows with its own text and line and with what it
    /// holds, in whichever state that takes the most room.
    pub(crate) fn measure(t: &Theme, compact: bool) -> Self {
        const RESTS: [Option<PartState>; 2] = [None, Some(PartState::Selected)];
        let built = Self::built(compact);
        let line = |part: Part| t.part(part).border_width.map_or(0.0, f32::from);
        // `least` is what the bar holds as built, `holds` what a rule makes larger. The line of
        // the bar runs beside both, on `sides` of it.
        let height = |part: Part, built: f32, least: f32, sides: f32, holds: f32| {
            let bar = t.look(part, None);
            let own = match bar.now().height {
                Some(height) => f32::from(height),
                None => built + (line(part) - 1.0).max(0.0),
            };
            own.max(bar.fit(least).max(holds) + sides * line(part))
        };
        // The room for `part` inside `bar`, whose built-in content is `content` points tall.
        let room = |part: Part, bar: Part, states: &[Option<PartState>], content: f32| {
            states
                .iter()
                .map(|&state| t.look(part, state).within(t.part(bar)).room(content))
                .fold(0.0, f32::max)
        };
        // The search field holds the keys that open the palette.
        let keys = t.look(Part::Key, None).room(13.0);
        let field = |state| {
            let look = t.look(Part::Input, state).within(t.part(Part::Toolbar));
            look.room(keys.max(16.0))
        };
        let strip = keys
            .max(field(None))
            .max(field(Some(PartState::Focused)))
            .max(room(Part::Button, Part::Toolbar, &RESTS, 17.0));
        let away = t.look_away(Part::Tab).within(t.part(Part::Tabs));
        let mut tabs = room(Part::Button, Part::Tabs, &RESTS, 15.0)
            .max(room(Part::Tab, Part::Tabs, &RESTS, 16.0))
            .max(away.room(16.0));
        if compact {
            // The path is in the row of tabs then.
            tabs = tabs.max(t.look(Part::Breadcrumb, None).fit(0.0));
        }
        let modes = [
            None,
            Some(PartState::Normal),
            Some(PartState::Insert),
            Some(PartState::Select),
            Some(PartState::Inactive),
        ];
        let mode = modes
            .iter()
            .map(|&state| t.look(Part::StatusMode, state).room(13.0))
            .fold(0.0, f32::max);
        let status = mode
            .max(room(Part::StatusItem, Part::Status, &RESTS, 15.0))
            .max(t.look(Part::CommandLine, None).room(16.0));
        let least = if compact { 22.0 } else { 26.0 };
        Self {
            strip: height(Part::Toolbar, built.strip, least, 1.0, strip),
            tabs: height(Part::Tabs, built.tabs, 22.0, 1.0, tabs),
            // Its border runs all around.
            crumb: height(Part::Breadcrumb, built.crumb, 16.0, 2.0, 0.0),
            status: height(Part::Status, built.status, 18.0, 1.0, status),
            divider: t
                .part(Part::Divider)
                .width
                .map_or(DIVIDER_HIT, |w| f32::from(w).max(DIVIDER_HIT)),
        }
    }
}

/// The room a pane keeps free around itself and its border, on every side.
pub(crate) fn pane_inset(style: &PartStyle) -> f32 {
    let width = style.border_width.map(f32::from);
    let border = width.unwrap_or(if style.border.is_some() { 1.0 } else { 0.0 });
    style.gap.map_or(0.0, f32::from) + border
}

/// Total pane chrome height around a pane's text body: the tab strip (unless the layout
/// hides it) plus the breadcrumb row (unless minimal or compact chrome folds it, or the
/// layout turns it off).
pub(crate) fn pane_chrome_h(
    bars: &Bars,
    zen: bool,
    minimal: bool,
    compact: bool,
    tabs: bool,
    breadcrumb: bool,
) -> f32 {
    if zen {
        return 0.0;
    }
    let tabs = if tabs { bars.tabs } else { 0.0 };
    let crumb = if breadcrumb && !minimal && !compact {
        bars.crumb
    } else {
        0.0
    };
    tabs + crumb
}
/// Width of a pane's overview ruler.
pub(crate) const RULER_W: f32 = 10.0;
/// Hit area of a split divider (it draws as a 1pt hairline).
pub(crate) const DIVIDER_HIT: f32 = 6.0;
/// Rich prose never runs wider than about 72 characters.
pub(crate) const PROSE_MAX_W: f32 = 720.0;
/// Deepest indent guide drawn.
pub(crate) const MAX_GUIDES: u8 = 12;
/// Default height of the terminal drawer, and its drag limits.
pub(crate) const DRAWER_MIN_H: f32 = 120.0;
pub(crate) const DRAWER_MAX_H: f32 = 640.0;
/// The palette shows its preview pane only in windows at least this wide.
pub(crate) const PREVIEW_MIN_WINDOW_W: f32 = 960.0;
/// Width of the theme picker sheet.
pub(crate) const THEME_SHEET_W: f32 = 420.0;
/// Rows kept visible between the caret and the top or bottom of a pane (scrolloff).
pub(crate) const SCROLLOFF_ROWS: usize = 3;
/// Mermaid diagrams never get narrower than this.
pub(crate) const MERMAID_MIN_W: f32 = 320.0;
/// Mermaid diagrams never get wider than this.
pub(crate) const MERMAID_MAX_W: f32 = 740.0;
/// Left edge of code text in zen mode, where the gutter is hidden.
pub(crate) const ZEN_TEXT_X: f32 = 28.0;
/// Narrowest and widest zen text column.
pub(crate) const ZEN_MIN_W: f32 = 560.0;
pub(crate) const ZEN_MAX_W: f32 = 1100.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_metrics_geometry_and_cache_key_track_every_style_dimension() {
        let base = CodeMetrics::default();
        assert_eq!(base.code_text_x(), MARK_W + base.gutter_w() + TEXT_GAP);

        let wide_gutter = CodeMetrics {
            gutter_width: Some(100.0),
            ..base
        };
        assert_eq!(wide_gutter.gutter_w(), 100.0);
        assert_eq!(wide_gutter.code_text_x(), MARK_W + 100.0 + TEXT_GAP);
        assert_ne!(wide_gutter.cache_key(), base.cache_key());

        let padded = CodeMetrics {
            gutter_pad_x: 8.0,
            text_pad_x: 12.0,
            ..wide_gutter
        };
        assert_eq!(
            padded.code_text_x(),
            MARK_W + 100.0 + TEXT_GAP + 16.0 + 12.0
        );
        assert_ne!(padded.cache_key(), wide_gutter.cache_key());

        let spaced = CodeMetrics {
            letter_spacing: 2.0,
            char_w: base.char_w + 2.0,
            ..base
        };
        assert_ne!(spaced.cache_key(), base.cache_key());
    }
}
