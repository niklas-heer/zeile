//! Turns one [`RowSpec`] into the text, spans, and conceal ranges of a single Rune text
//! element: syntax or Markdown faces, diagnostics, selections, drawn carets, and the IME
//! composition, all layered as spans over the row's authored text.
//!
//! Rune merges overlapping spans field by field with later spans winning, so the layers are
//! pushed bottom-up: faces, backgrounds, diagnostics, selections, carets, preedit.

use std::ops::Range;

use rune::{Color, Span, SpanBox};
use zeile_display::{
    BadgeKind, BgKind, DisplayFace, RelativeDay, RowCaret, RowSpec, ceil_char_boundary,
    floor_char_boundary,
};
use zeile_protocol::{Part, PartState, PartStyle, Shape};

use crate::style::paint;
use crate::theme::{INLINE_CODE_PAD, Theme};

/// A hair space painted (not padded) in the accent color as the Insert-mode bar caret, so
/// the bar shifts the text after it by no more than the hair space's own sliver.
pub(crate) const BAR_CARET: &str = "\u{200A}";

/// Paint-only padding of the Insert-mode bar caret.
const BAR_PAD: f32 = 0.9;
/// Paint-only padding of a block caret on a proportional (rich Markdown) row, so narrow
/// glyphs such as an italic `l` still get a legible block. Monospace rows keep exact cells.
const PROPORTIONAL_CARET_PAD: f32 = 1.5;

/// How carets in this row are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct CaretStyle {
    /// The row belongs to the focused pane.
    pub focused: bool,
    /// The row uses a proportional font.
    pub proportional: bool,
    /// A separate caret layer paints the primary caret under the text: the row only tints
    /// the glyph under a block caret and inserts nothing for a bar.
    pub layer: bool,
    /// Draw Org badges as chips (rich rows only).
    pub badges: bool,
    /// Resolved visual shape of the primary caret when styled (`None` follows `is_insert`).
    pub shape: Option<Shape>,
    /// Override color for the primary caret (already contrast-checked).
    pub caret_bg: Option<Color>,
    /// Override glyph color inside a primary block caret.
    pub caret_fg: Option<Color>,
    /// How wide a rule makes the primary bar caret, in points.
    pub bar_width: Option<u16>,
}

/// Everything one row's text element needs.
#[derive(Debug, Clone, Default)]
pub(crate) struct ComposedText {
    pub text: String,
    pub spans: Vec<Span>,
    pub conceal: Vec<Range<usize>>,
    pub strikes: Vec<(usize, usize)>,
    /// Padded chips (inline code, Org badges) that reserve room in the line.
    pub boxes: Vec<(Range<usize>, SpanBox)>,
    /// How composed offsets map back to row offsets.
    pub map: ComposedMap,
}

/// Maps a byte offset of the text on screen (with carets and preedit inserted, and without
/// the hidden markers) back to the row's authored text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ComposedMap {
    /// Composed range of each insertion with the row offset it was inserted at, sorted.
    inserts: Vec<(Range<usize>, usize)>,
    /// Composed ranges that take no room on screen, sorted.
    hidden: Vec<Range<usize>>,
    row_len: usize,
}

impl ComposedMap {
    /// The row offset of the offset `shown` that Rune's hit test gives, which counts only what
    /// is on screen.
    #[must_use]
    pub(crate) fn hit(&self, shown: usize) -> usize {
        let composed = self.hidden.iter().fold(shown, |at, hidden| {
            at + if hidden.start <= at { hidden.len() } else { 0 }
        });
        self.row_offset(composed)
    }

    /// The row offset of composed offset `composed`; offsets inside an insertion map to the
    /// offset it was inserted at.
    #[must_use]
    pub(crate) fn row_offset(&self, composed: usize) -> usize {
        let mut shift = 0;
        for (range, at) in &self.inserts {
            if composed <= range.start {
                break;
            }
            if composed < range.end {
                return *at;
            }
            shift += range.len();
        }
        composed.saturating_sub(shift).min(self.row_len)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum InsertKind {
    Badge(usize),
    Preedit,
    Bar { primary: bool },
    Pad,
}

#[derive(Debug, Clone)]
struct Insertion {
    at: usize,
    kind: InsertKind,
    text: String,
}

/// Maps authored offsets to composed offsets across insertions.
struct OffsetMap {
    /// `(at, len)` sorted by `at`.
    inserts: Vec<(usize, usize)>,
}

impl OffsetMap {
    /// Range starts move past text inserted at the same offset.
    fn start(&self, o: usize) -> usize {
        o + self
            .inserts
            .iter()
            .filter(|(at, _)| *at <= o)
            .map(|(_, len)| len)
            .sum::<usize>()
    }

    /// Range ends stay before text inserted at the same offset.
    fn end(&self, o: usize) -> usize {
        o + self
            .inserts
            .iter()
            .filter(|(at, _)| *at < o)
            .map(|(_, len)| len)
            .sum::<usize>()
    }

    fn range(&self, start: usize, end: usize) -> (usize, usize) {
        let s = self.start(start);
        (s, self.end(end).max(s))
    }
}

fn next_char_end(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end)
}

/// Emits a zero-pad [`SpanBox`] when `part` sets `radius` or `border`, returning whether it did.
fn push_styled_box(
    boxes: &mut Vec<(Range<usize>, SpanBox)>,
    range: Range<usize>,
    bg: Color,
    part: &PartStyle,
) -> bool {
    if part.radius.is_none() && part.border.is_none() {
        return false;
    }
    let mut bx = SpanBox::new().bg(bg).pad_y(0.0, 0.0);
    if let Some(rad) = part.radius {
        bx = bx.radius(f32::from(rad));
    }
    match (part.border_width.map(f32::from), part.border.map(paint)) {
        (Some(w), Some(c)) if w > 0.0 => bx = bx.border(c, w),
        (None, Some(c)) => bx = bx.border(c, 1.0),
        _ => {}
    }
    boxes.push((range, bx));
    true
}

/// Composes a row. `base_size` is the row's font size (for inline-code sizing).
pub(crate) fn compose_row(
    row: &RowSpec,
    theme: &Theme,
    base_size: f32,
    style: CaretStyle,
) -> ComposedText {
    let text = row.text.as_str();
    let len = text.len();
    // About how wide the hair space of a bar caret is.
    let hair = base_size * 0.08;
    let mut inserts: Vec<Insertion> = Vec::new();
    let mut pad_bg: Option<Color> = None;
    let mut pad_fg: Option<Color> = None;

    // Carets: Insert-mode bars become inserted hair spaces; block carets past the last
    // character need a trailing pad cell to sit on.
    let caret_colors = |primary: bool| -> Color {
        if primary && let Some(bg) = style.caret_bg {
            return bg;
        }
        let c = if primary {
            theme.caret
        } else {
            theme.caret_secondary
        };
        if style.focused { c } else { c.alpha(0.45) }
    };
    let caret_shape = |c: &RowCaret| -> Shape {
        if c.is_primary
            && let Some(shape) = style.shape
        {
            shape
        } else if c.is_insert {
            Shape::Bar
        } else {
            Shape::Block
        }
    };
    // The caret layer paints the primary caret itself.
    let layered = |primary: bool| style.layer && primary;
    for caret in &row.carets {
        let at = floor_char_boundary(text, caret.byte_offset.min(len));
        if layered(caret.is_primary) {
            continue;
        }
        let shape = caret_shape(caret);
        if shape == Shape::Bar {
            inserts.push(Insertion {
                at,
                kind: InsertKind::Bar {
                    primary: caret.is_primary,
                },
                text: BAR_CARET.to_owned(),
            });
        } else if at >= len && shape == Shape::Block {
            pad_bg = Some(caret_colors(caret.is_primary));
            pad_fg = Some(
                style
                    .caret_fg
                    .filter(|_| caret.is_primary)
                    .unwrap_or(theme.bg),
            );
        }
    }
    // The layered block caret lies under the text, so no background may cover its cell.
    let caret_cell = row
        .carets
        .iter()
        .find(|c| style.focused && layered(c.is_primary) && caret_shape(c) == Shape::Block)
        .map(|c| floor_char_boundary(text, c.byte_offset.min(len)));
    // A selection that runs over the line break shows as a selected pad cell.
    for sel in &row.selections {
        if sel.end > len && pad_bg.is_none() && caret_cell != Some(len) {
            pad_bg = Some(if sel.is_primary {
                theme.selection_bg(style.focused)
            } else {
                theme.selection_secondary
            });
        }
    }
    if let Some((at, pre)) = &row.ime_preedit
        && !pre.is_empty()
    {
        inserts.push(Insertion {
            at: floor_char_boundary(text, (*at).min(len)),
            kind: InsertKind::Preedit,
            text: pre.clone(),
        });
    }
    // Org badges: the label as a chip in place of the concealed source.
    let mut badge_conceal: Vec<(usize, usize)> = Vec::new();
    if style.badges {
        for (i, b) in row.badges.iter().enumerate() {
            let (bs, be) = (clamp_to(text, b.range.start), clamp_to(text, b.range.end));
            if bs >= be {
                continue;
            }
            let label = match &b.kind {
                BadgeKind::RelativeDate { label, .. } => label.clone(),
                BadgeKind::Tag { name } => name.clone(),
            };
            if label.is_empty() {
                continue;
            }
            inserts.push(Insertion {
                at: bs,
                kind: InsertKind::Badge(i),
                text: label,
            });
            badge_conceal.push((bs, be));
        }
    }
    if pad_bg.is_some() {
        inserts.push(Insertion {
            at: len,
            kind: InsertKind::Pad,
            text: " ".to_owned(),
        });
    }
    inserts.sort_by_key(|a| (a.at, a.kind));

    // Build the composed string and remember where each insertion landed.
    let mut out = String::with_capacity(len + 8);
    let mut placed: Vec<(Range<usize>, InsertKind)> = Vec::with_capacity(inserts.len());
    let mut cursor = 0;
    for ins in &inserts {
        out.push_str(&text[cursor..ins.at]);
        cursor = ins.at;
        let start = out.len();
        out.push_str(&ins.text);
        placed.push((start..out.len(), ins.kind));
    }
    out.push_str(&text[cursor..]);
    let mut back = ComposedMap {
        hidden: Vec::new(),
        inserts: placed
            .iter()
            .zip(&inserts)
            .map(|((range, _), ins)| (range.clone(), ins.at))
            .collect(),
        row_len: len,
    };
    let map = OffsetMap {
        inserts: inserts.iter().map(|i| (i.at, i.text.len())).collect(),
    };

    let mut spans: Vec<Span> = Vec::new();
    let mut strikes = Vec::new();
    let mut boxes: Vec<(Range<usize>, SpanBox)> = Vec::new();
    let clamp = |o: usize| ceil_char_boundary(text, o.min(len));
    let primary_caret = row
        .carets
        .iter()
        .find(|c| c.is_primary)
        .map(|c| floor_char_boundary(text, c.byte_offset.min(len)));

    // 1. Faces, run backgrounds, and run underlines.
    for run in &row.runs {
        let (rs, re) = (clamp(run.start), clamp(run.end));
        if rs >= re {
            continue;
        }
        let (s, e) = map.range(rs, re);
        if let Some(sp) = theme.face_span(run.face, s, e, base_size) {
            spans.push(sp);
        }
        // Inline code sits on a neutral raised chip. Proportional rows give it layout room;
        // monospace rows keep exact cells and only paint the fill.
        if run.face == DisplayFace::InlineCode {
            if style.proportional {
                boxes.push((
                    s..e,
                    SpanBox::new()
                        .bg(theme.inline_code_bg)
                        .pad_x(INLINE_CODE_PAD, INLINE_CODE_PAD),
                ));
            } else {
                spans.push(span(s, e).bg(theme.inline_code_bg, 0.0));
            }
        }
        if run.face == DisplayFace::Strikethrough {
            strikes.push((s, e));
        }
        if let Some(bg) = run.bg {
            let color = theme.bg_color(bg);
            if bg == BgKind::SearchMatch {
                let selected = style.focused && primary_caret.is_some_and(|c| c >= rs && c < re);
                let match_style = if selected {
                    theme.part_in(Part::SearchMatch, PartState::Selected)
                } else {
                    theme.part(Part::SearchMatch)
                };
                let color = if selected {
                    match_style.bg.map(paint).unwrap_or(color)
                } else {
                    color
                };
                let fg = if selected {
                    match_style.fg.map(paint).or(theme.search_match_fg)
                } else {
                    theme.search_match_fg
                };
                if let Some(fg) = fg {
                    spans.push(span(s, e).color(fg));
                }
                if !push_styled_box(&mut boxes, s..e, color, match_style) {
                    let mut sp = span(s, e);
                    sp.bg = Some(color);
                    sp.bg_pad = 1.0;
                    spans.push(sp);
                }
            } else {
                let mut sp = span(s, e);
                sp.bg = Some(color);
                sp.bg_pad = 1.0;
                spans.push(sp);
            }
        }
        if let Some(kind) = run.underline {
            spans.push(span(s, e).underline(theme.underline_color(kind, run.face)));
        }
    }

    // 2. Diagnostics underline their range (an empty range marks the next character).
    for d in &row.diagnostics {
        let ds = clamp(d.start);
        let de = if d.end > d.start {
            clamp(d.end)
        } else {
            next_char_end(text, ds)
        };
        if ds < de {
            let (s, e) = map.range(ds, de);
            spans.push(span(s, e).underline(theme.severity_color(d.severity)));
        }
    }

    // 2b. The bracket pair at the caret: a quiet fill and a bolder weight.
    if !row.bracket_marks.is_empty() {
        let bracket_style = theme.part(Part::Bracket);
        for b in &row.bracket_marks {
            let (bs, be) = (clamp(b.start), clamp(b.end));
            if bs < be {
                let (s, e) = map.range(bs, be);
                let sp = if caret_cell == Some(bs)
                    || push_styled_box(&mut boxes, s..e, theme.bracket_bg, bracket_style)
                {
                    span(s, e).weight(700.0)
                } else {
                    span(s, e).bg(theme.bracket_bg, 0.0).weight(700.0)
                };
                spans.push(sp);
            }
        }
    }

    // 3. Selections.
    if !row.selections.is_empty() {
        let sel_style = theme.part_in(
            Part::Selection,
            if style.focused {
                PartState::Focused
            } else {
                PartState::Inactive
            },
        );
        for sel in &row.selections {
            let (ss, se) = (clamp(sel.start), clamp(sel.end));
            let parts = match caret_cell.filter(|at| (ss..se).contains(at)) {
                Some(at) => [(ss, at), (next_char_end(text, at), se)],
                None => [(ss, se), (se, se)],
            };
            let color = if sel.is_primary {
                theme.selection_bg(style.focused)
            } else {
                theme.selection_secondary
            };
            for (ss, se) in parts {
                if ss < se {
                    let (s, e) = map.range(ss, se);
                    if sel.is_primary && push_styled_box(&mut boxes, s..e, color, sel_style) {
                        continue;
                    }
                    let mut sp = span(s, e);
                    sp.bg = Some(color);
                    sp.bg_pad = 0.0;
                    spans.push(sp);
                }
            }
        }
    }

    // 4. Non-bar carets on the cursor grapheme. A layered primary block caret only tints its glyph.
    for caret in &row.carets {
        let shape = caret_shape(caret);
        if shape == Shape::Bar {
            continue;
        }
        let at = floor_char_boundary(text, caret.byte_offset.min(len));
        if at >= len {
            continue;
        }
        let (s, e) = map.range(at, next_char_end(text, at));
        if layered(caret.is_primary) {
            if style.focused && shape == Shape::Block {
                spans.push(span(s, e).color(style.caret_fg.unwrap_or(theme.on_caret)));
            }
        } else {
            let bg = caret_colors(caret.is_primary);
            match shape {
                Shape::Block => {
                    let fg = style
                        .caret_fg
                        .filter(|_| caret.is_primary)
                        .unwrap_or(theme.on_caret);
                    let mut sp = span(s, e).color(fg);
                    sp.bg = Some(bg);
                    sp.bg_pad = if style.proportional {
                        PROPORTIONAL_CARET_PAD
                    } else {
                        0.0
                    };
                    spans.push(sp);
                }
                Shape::Underline => {
                    spans.push(span(s, e).underline(bg));
                }
                Shape::Hollow => {
                    boxes.push((s..e, SpanBox::new().pad_y(0.0, 0.0).border(bg, 1.5)));
                }
                Shape::Bar => {}
            }
        }
    }

    // 5. Inserted text: badges, pad cell, preedit, bar carets.
    for (range, kind) in &placed {
        match kind {
            InsertKind::Badge(i) => {
                let (fg, bg) = badge_colors(theme, &row.badges[*i].kind);
                spans.push(
                    span(range.start, range.end)
                        .color(fg)
                        .weight(600.0)
                        .size((base_size * 0.78).max(9.0)),
                );
                boxes.push((range.clone(), SpanBox::new().bg(bg).pad_x(5.0, 5.0)));
            }
            InsertKind::Pad => {
                let mut sp = span(range.start, range.end);
                sp.bg = pad_bg;
                sp.bg_pad = 0.0;
                sp.color = pad_fg;
                spans.push(sp);
            }
            InsertKind::Preedit => {
                spans.push(
                    span(range.start, range.end)
                        .color(theme.accent)
                        .underline(theme.accent),
                );
            }
            InsertKind::Bar { primary } => {
                let mut sp = span(range.start, range.end).color(caret_colors(*primary));
                sp.bg = Some(caret_colors(*primary));
                // The hair space is about as wide as its padding on both sides.
                sp.bg_pad = match style.bar_width.filter(|_| *primary) {
                    Some(width) => ((f32::from(width) - hair) * 0.5).max(0.0),
                    None => BAR_PAD,
                };
                spans.push(sp);
            }
        }
    }

    let mut conceal: Vec<Range<usize>> = row
        .conceal
        .iter()
        .filter(|c| c.start < c.end)
        .map(|c| (c.start, c.end))
        .chain(badge_conceal)
        .map(|(cs, ce)| {
            let (s, e) = map.range(clamp(cs), clamp(ce));
            s..e
        })
        .filter(|r| r.start < r.end)
        .collect();
    conceal.sort_unstable_by_key(|r| (r.start, r.end));
    for next in &conceal {
        match back.hidden.last_mut() {
            Some(last) if next.start <= last.end => last.end = last.end.max(next.end),
            _ => back.hidden.push(next.clone()),
        }
    }

    ComposedText {
        text: out,
        spans,
        conceal,
        strikes,
        boxes,
        map: back,
    }
}

/// `o` clamped into `text` on a character boundary.
fn clamp_to(text: &str, o: usize) -> usize {
    ceil_char_boundary(text, o.min(text.len()))
}

/// Text and chip colours of an Org badge: overdue in the error tone, today in the caret's
/// amber, the near future in the accent, logged dates and tags neutral.
fn badge_colors(t: &Theme, kind: &BadgeKind) -> (Color, Color) {
    let tone = match kind {
        BadgeKind::RelativeDate {
            relative, active, ..
        } => match relative {
            RelativeDay::Overdue(_) => t.error,
            RelativeDay::Today if *active => t.warning,
            RelativeDay::Today | RelativeDay::Tomorrow | RelativeDay::InDays(_) if *active => {
                t.accent
            }
            _ => t.muted,
        },
        BadgeKind::Tag { .. } => t.muted,
    };
    (tone, tone.alpha(if t.dark { 0.16 } else { 0.12 }))
}

/// The composed-text byte offset of authored `offset` on this row, for pointer mapping.
#[cfg(test)]
pub(crate) fn display_offset(row: &RowSpec, offset: usize) -> usize {
    row.display_map()
        .source_to_display(offset.min(row.text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_display::{
        ConcealRange, DiagSeverity, InlineDiagnostic, RowBadge, RowCaret, RowSelection, StyledRun,
    };

    use crate::theme::ThemePalette;

    fn row(text: &str) -> RowSpec {
        RowSpec {
            source_byte_end: text.len(),
            text: text.to_owned(),
            is_active: true,
            ..RowSpec::default()
        }
    }

    fn theme() -> Theme {
        Theme::from_palette(&ThemePalette::dark())
    }

    const FOCUSED: CaretStyle = CaretStyle {
        focused: true,
        proportional: false,
        layer: false,
        badges: false,
        shape: None,
        caret_bg: None,
        caret_fg: None,
        bar_width: None,
    };

    #[test]
    fn block_caret_paints_the_cursor_grapheme() {
        let mut r = row("fn main");
        r.carets.push(RowCaret {
            byte_offset: 3,
            is_primary: true,
            is_insert: false,
        });
        let c = compose_row(&r, &theme(), 13.0, FOCUSED);
        assert_eq!(c.text, "fn main");
        let caret = c.spans.last().unwrap();
        assert_eq!((caret.start, caret.end), (3, 4));
        assert_eq!(caret.bg, Some(theme().caret));
    }

    #[test]
    fn block_caret_at_line_end_gets_a_pad_cell() {
        let mut r = row("ab");
        r.carets.push(RowCaret {
            byte_offset: 2,
            is_primary: true,
            is_insert: false,
        });
        let c = compose_row(&r, &theme(), 13.0, FOCUSED);
        assert_eq!(c.text, "ab ");
        assert!(
            c.spans
                .iter()
                .any(|s| s.start == 2 && s.end == 3 && s.bg.is_some())
        );
    }

    #[test]
    fn a_rule_sets_how_wide_the_primary_bar_caret_is() {
        let mut r = row("ab");
        for (byte_offset, is_primary) in [(1, true), (2, false)] {
            r.carets.push(RowCaret {
                byte_offset,
                is_primary,
                is_insert: true,
            });
        }
        let pads = |bar_width| -> Vec<f32> {
            let style = CaretStyle {
                bar_width,
                ..FOCUSED
            };
            let c = compose_row(&r, &theme(), 15.0, style);
            assert_eq!(c.text, format!("a{BAR_CARET}b{BAR_CARET}"), "no text moves");
            c.spans.iter().map(|s| s.bg_pad).collect()
        };
        assert_eq!(pads(None), [BAR_PAD, BAR_PAD]);
        let wide = pads(Some(6));
        assert!(wide[0] > 2.0 && wide[0] < 3.0, "{wide:?}");
        assert_eq!(wide[1], BAR_PAD, "only the primary caret has a style");
    }

    #[test]
    fn insert_bar_shifts_later_spans_and_conceal() {
        let mut r = row("a **b** c");
        r.runs.push(StyledRun::new(4, 5, DisplayFace::Bold));
        r.conceal = vec![ConcealRange::new(2, 4), ConcealRange::new(5, 7)];
        r.carets.push(RowCaret {
            byte_offset: 1,
            is_primary: true,
            is_insert: true,
        });
        let c = compose_row(&r, &theme(), 15.0, FOCUSED);
        let bar = BAR_CARET.len();
        assert_eq!(c.text, format!("a{BAR_CARET} **b** c"));
        let caret = c
            .spans
            .iter()
            .find(|s| s.bg == Some(theme().caret))
            .unwrap();
        assert_eq!((caret.start as usize, caret.end as usize), (1, 1 + bar));
        assert!(caret.bg_pad > 0.0, "the bar is painted, not laid out");
        // Composed offsets map back across the bar.
        assert_eq!(c.map.row_offset(0), 0);
        assert_eq!(c.map.row_offset(1), 1);
        assert_eq!(c.map.row_offset(2), 1);
        assert_eq!(c.map.row_offset(1 + bar), 1);
        assert_eq!(c.map.row_offset(4 + bar), 4);
        assert_eq!(c.map.row_offset(100), r.text.len());
        let bold = c.spans.iter().find(|s| s.weight == Some(700.0)).unwrap();
        assert_eq!((bold.start as usize, bold.end as usize), (4 + bar, 5 + bar));
        assert_eq!(c.conceal, vec![2 + bar..4 + bar, 5 + bar..7 + bar]);
    }

    #[test]
    fn preedit_is_inserted_with_an_underline_before_the_bar() {
        let mut r = row("ab");
        r.carets.push(RowCaret {
            byte_offset: 1,
            is_primary: true,
            is_insert: true,
        });
        r.ime_preedit = Some((1, "か".to_owned()));
        let c = compose_row(&r, &theme(), 13.0, FOCUSED);
        assert_eq!(c.text, format!("aか{BAR_CARET}b"));
        let pre = c.spans.iter().find(|s| s.underline.is_some()).unwrap();
        assert_eq!((pre.start, pre.end), (1, 4));
        // A click inside the composition lands on its insertion point; after it, on `b`.
        assert_eq!(c.map.row_offset(2), 1);
        assert_eq!(c.map.row_offset(4 + BAR_CARET.len()), 1);
        assert_eq!(c.map.row_offset(5 + BAR_CARET.len()), 2);
    }

    #[test]
    fn proportional_block_caret_gets_paint_padding() {
        let mut r = row("a *live* line");
        r.carets.push(RowCaret {
            byte_offset: 3,
            is_primary: true,
            is_insert: false,
        });
        let style = CaretStyle {
            focused: true,
            proportional: true,
            ..FOCUSED
        };
        let c = compose_row(&r, &theme(), 15.5, style);
        assert_eq!(c.text, "a *live* line", "no text is inserted");
        let caret = c.spans.last().unwrap();
        assert_eq!((caret.start, caret.end), (3, 4));
        assert!((caret.bg_pad - PROPORTIONAL_CARET_PAD).abs() < f32::EPSILON);
        let mono = compose_row(&r, &theme(), 13.0, FOCUSED);
        assert!(mono.spans.last().unwrap().bg_pad.abs() < f32::EPSILON);
    }

    #[test]
    fn selections_and_diagnostics_layer_over_faces() {
        let mut r = row("let x = 1;");
        r.runs.push(StyledRun::new(0, 3, DisplayFace::Keyword));
        r.selections.push(RowSelection {
            start: 0,
            end: 5,
            is_primary: true,
        });
        r.diagnostics.push(InlineDiagnostic {
            start: 4,
            end: 5,
            severity: DiagSeverity::Warning,
            message: "unused".into(),
        });
        let c = compose_row(&r, &theme(), 13.0, FOCUSED);
        let t = theme();
        assert!(c.spans.iter().any(|s| s.color == Some(t.keyword)));
        assert!(c.spans.iter().any(|s| s.underline == Some(t.warning)));
        let sel = c.spans.iter().find(|s| s.bg == Some(t.selection)).unwrap();
        assert_eq!((sel.start, sel.end), (0, 5));
        assert_eq!(display_offset(&r, 4), 4);
    }

    #[test]
    fn selection_over_the_line_break_pads() {
        let mut r = row("ab");
        r.selections.push(RowSelection {
            start: 0,
            end: 3,
            is_primary: false,
        });
        let c = compose_row(&r, &theme(), 13.0, FOCUSED);
        assert_eq!(c.text, "ab ");
        assert!(
            c.spans
                .iter()
                .any(|s| s.start == 2 && s.bg == Some(theme().selection_secondary))
        );
    }

    #[test]
    fn a_layered_caret_tints_only_its_glyph_and_inserts_no_bar() {
        let t = theme();
        let layered = CaretStyle {
            layer: true,
            ..FOCUSED
        };
        let mut r = row("fn main");
        r.carets.push(RowCaret {
            byte_offset: 3,
            is_primary: true,
            is_insert: false,
        });
        let c = compose_row(&r, &t, 13.0, layered);
        let glyph = c.spans.last().unwrap();
        assert_eq!((glyph.start, glyph.end), (3, 4));
        assert_eq!(glyph.color, Some(t.on_caret));
        assert_eq!(glyph.bg, None, "the layer paints the block");
        r.carets[0].is_insert = true;
        let c = compose_row(&r, &t, 13.0, layered);
        assert_eq!(c.text, "fn main", "no hair space for a layered bar");
        r.carets[0] = RowCaret {
            byte_offset: 7,
            is_primary: true,
            is_insert: false,
        };
        assert_eq!(compose_row(&r, &t, 13.0, layered).text, "fn main");
    }

    #[test]
    fn a_selection_leaves_the_cell_of_a_layered_caret_free() {
        let t = theme();
        let layered = CaretStyle {
            layer: true,
            ..FOCUSED
        };
        let mut r = row("fn main");
        r.carets.push(RowCaret {
            byte_offset: 3,
            is_primary: true,
            is_insert: false,
        });
        let selected = |r: &RowSpec, style| {
            let c = compose_row(r, &t, 13.0, style);
            let cells: Vec<_> = c
                .spans
                .iter()
                .filter(|s| s.bg == Some(t.selection))
                .map(|s| (s.start, s.end))
                .collect();
            (cells, c.text)
        };
        let select = |start, end| RowSelection {
            start,
            end,
            is_primary: true,
        };
        r.selections = vec![select(1, 4)];
        assert_eq!(selected(&r, layered).0, [(1, 3)]);
        r.selections = vec![select(3, 6)];
        assert_eq!(selected(&r, layered).0, [(4, 6)]);
        r.selections = vec![select(0, 7)];
        assert_eq!(selected(&r, layered).0, [(0, 3), (4, 7)]);
        assert_eq!(selected(&r, FOCUSED).0, [(0, 7)]);
        // On the line break the caret takes the place of the selected pad cell.
        r.carets[0].byte_offset = 7;
        r.selections = vec![select(0, 8)];
        assert_eq!(selected(&r, layered), (vec![(0, 7)], "fn main".to_owned()));
    }

    #[test]
    fn bracket_marks_are_bold_on_the_match_fill() {
        let t = theme();
        let mut r = row("f(x)");
        r.bracket_marks = vec![1..2, 3..4];
        let c = compose_row(&r, &t, 13.0, FOCUSED);
        let marks: Vec<_> = c
            .spans
            .iter()
            .filter(|s| s.bg == Some(t.bracket_match))
            .collect();
        assert_eq!(marks.len(), 2);
        assert!(marks.iter().all(|s| s.weight == Some(700.0)));
    }

    #[test]
    fn inline_code_gets_a_padded_chip_only_in_prose() {
        let t = theme();
        let mut r = row("run `cargo` now");
        r.runs.push(StyledRun::new(5, 10, DisplayFace::InlineCode));
        let prose = CaretStyle {
            proportional: true,
            ..FOCUSED
        };
        let c = compose_row(&r, &t, 15.5, prose);
        assert_eq!(c.boxes.len(), 1);
        assert_eq!(c.boxes[0].0, 5..10);
        let mono = compose_row(&r, &t, 13.0, FOCUSED);
        assert!(mono.boxes.is_empty());
        assert!(mono.spans.iter().any(|s| s.bg == Some(t.raised)));
    }

    #[test]
    fn org_badges_replace_their_source_with_a_chip() {
        let t = theme();
        let mut r = row("* Plan :work:");
        r.badges.push(RowBadge {
            range: 7..13,
            kind: BadgeKind::Tag {
                name: "work".into(),
            },
        });
        let raw = compose_row(&r, &t, 15.5, FOCUSED);
        assert_eq!(raw.text, "* Plan :work:", "no chips without badge support");
        let chips = CaretStyle {
            proportional: true,
            badges: true,
            ..FOCUSED
        };
        let c = compose_row(&r, &t, 15.5, chips);
        assert_eq!(c.text, "* Plan work:work:");
        assert_eq!(c.boxes.len(), 1);
        assert_eq!(c.boxes[0].0, 7..11);
        assert_eq!(c.conceal, vec![11..17]);
        // A click on the chip lands on the badge's source start.
        assert_eq!(c.map.row_offset(9), 7);
    }

    #[test]
    fn non_block_layered_caret_keeps_selection_and_glyph_intact() {
        use std::sync::Arc;
        use zeile_protocol::{StyleRule, StyleSheet};

        use crate::host::{StyleLayer, StyleOwner, StyleStack};
        use crate::style::themed;

        let base = ThemePalette::dark();
        let sheet = StyleSheet {
            rules: vec![
                StyleRule {
                    part: "editor.selection".into(),
                    state: "inactive".into(),
                    bg: "#334455".into(),
                    ..StyleRule::default()
                },
                StyleRule {
                    part: "editor.search_match".into(),
                    fg: "#111111".into(),
                    bg: "#ffee00".into(),
                    radius: 3,
                    ..StyleRule::default()
                },
                StyleRule {
                    part: "markup.code".into(),
                    bg: "#223344".into(),
                    ..StyleRule::default()
                },
            ],
            ..StyleSheet::default()
        };
        let layers = [StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        let t = themed(
            &base,
            StyleStack {
                rev: 1,
                layers: &layers,
            },
        );
        let mut r = row("fn main");
        r.carets.push(RowCaret {
            byte_offset: 3,
            is_primary: true,
            is_insert: false,
        });
        r.selections.push(RowSelection {
            start: 0,
            end: 7,
            is_primary: true,
        });

        // A hollow or underline layered caret does not carve out the selection or tint the glyph.
        for shape in [Shape::Hollow, Shape::Underline, Shape::Bar] {
            let c = compose_row(
                &r,
                &t,
                14.0,
                CaretStyle {
                    focused: true,
                    layer: true,
                    shape: Some(shape),
                    ..FOCUSED
                },
            );
            assert!(
                c.spans
                    .iter()
                    .any(|s| s.start == 0 && s.end == 7 && s.bg == Some(t.selection)),
                "{shape:?} keeps continuous selection"
            );
            assert!(
                !c.spans.iter().any(|s| s.color == Some(t.on_caret)),
                "{shape:?} does not tint glyph with on_caret"
            );
        }

        // Inactive selection uses the inactive selection bg.
        let inactive = compose_row(
            &r,
            &t,
            14.0,
            CaretStyle {
                focused: false,
                layer: true,
                ..FOCUSED
            },
        );
        assert!(
            inactive
                .spans
                .iter()
                .any(|s| s.bg == Some(t.selection_inactive))
        );

        // Styled search match emits fg + rounded SpanBox.
        let mut sm = row("find me");
        let mut run = StyledRun::new(0, 4, DisplayFace::Plain);
        run.bg = Some(BgKind::SearchMatch);
        sm.runs.push(run);
        let composed = compose_row(&sm, &t, 14.0, FOCUSED);
        assert_eq!(composed.boxes.len(), 1);
        assert_eq!(composed.boxes[0].0, 0..4);
        assert!(composed.spans.iter().any(|s| s.color == t.search_match_fg));
    }
}
