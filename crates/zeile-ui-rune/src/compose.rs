//! Turns one [`RowSpec`] into the text, spans, and conceal ranges of a single Rune text
//! element: syntax or Markdown faces, diagnostics, selections, drawn carets, and the IME
//! composition, all layered as spans over the row's authored text.
//!
//! Rune merges overlapping spans field by field with later spans winning, so the layers are
//! pushed bottom-up: faces, backgrounds, diagnostics, selections, carets, preedit.

use std::ops::Range;

use rune::{Color, Span};
use zeile_display::{DisplayFace, RowSpec, ceil_char_boundary, floor_char_boundary};

use crate::theme::Theme;

/// A hair space painted (not padded) in the accent color as the Insert-mode bar caret, so
/// the bar shifts the text after it by no more than the hair space's own sliver.
pub(crate) const BAR_CARET: &str = "\u{200A}";

/// Paint-only padding of the Insert-mode bar caret.
const BAR_PAD: f32 = 0.9;
/// Paint-only padding of a block caret on a proportional (rich Markdown) row, so narrow
/// glyphs such as an italic `l` still get a legible block. Monospace rows keep exact cells.
const PROPORTIONAL_CARET_PAD: f32 = 1.5;

/// How carets in this row are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaretStyle {
    /// The row belongs to the focused pane.
    pub focused: bool,
    /// The row uses a proportional font.
    pub proportional: bool,
}

/// Everything one row's text element needs.
#[derive(Debug, Clone, Default)]
pub(crate) struct ComposedText {
    pub text: String,
    pub spans: Vec<Span>,
    pub conceal: Vec<Range<usize>>,
    pub strikes: Vec<(usize, usize)>,
    /// How composed offsets map back to row offsets.
    pub map: ComposedMap,
}

/// Maps a byte offset of the composed text (with carets and preedit inserted) back to the
/// row's authored text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ComposedMap {
    /// Composed range of each insertion with the row offset it was inserted at, sorted.
    inserts: Vec<(Range<usize>, usize)>,
    row_len: usize,
}

impl ComposedMap {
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

/// Composes a row. `base_size` is the row's font size (for inline-code sizing).
pub(crate) fn compose_row(
    row: &RowSpec,
    theme: &Theme,
    base_size: f32,
    style: CaretStyle,
) -> ComposedText {
    let text = row.text.as_str();
    let len = text.len();
    let mut inserts: Vec<Insertion> = Vec::new();
    let mut pad_bg: Option<Color> = None;
    let mut pad_fg: Option<Color> = None;

    // Carets: Insert-mode bars become inserted hair spaces; block carets past the last
    // character need a trailing pad cell to sit on.
    let caret_colors = |primary: bool| -> Color {
        let c = if primary {
            theme.caret
        } else {
            theme.caret_secondary
        };
        if style.focused { c } else { c.alpha(0.45) }
    };
    for caret in &row.carets {
        let at = floor_char_boundary(text, caret.byte_offset.min(len));
        if caret.is_insert {
            inserts.push(Insertion {
                at,
                kind: InsertKind::Bar {
                    primary: caret.is_primary,
                },
                text: BAR_CARET.to_owned(),
            });
        } else if at >= len {
            pad_bg = Some(caret_colors(caret.is_primary));
            pad_fg = Some(theme.bg);
        }
    }
    // A selection that runs over the line break shows as a selected pad cell.
    for sel in &row.selections {
        if sel.end > len && pad_bg.is_none() {
            pad_bg = Some(if sel.is_primary {
                theme.selection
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
    let back = ComposedMap {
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
    let clamp = |o: usize| ceil_char_boundary(text, o.min(len));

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
        if run.face == DisplayFace::Strikethrough {
            strikes.push((s, e));
        }
        if let Some(bg) = run.bg {
            let mut sp = span(s, e);
            sp.bg = Some(theme.bg_color(bg));
            sp.bg_pad = 1.0;
            spans.push(sp);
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

    // 3. Selections.
    for sel in &row.selections {
        let (ss, se) = (clamp(sel.start), clamp(sel.end));
        if ss < se {
            let (s, e) = map.range(ss, se);
            let mut sp = span(s, e);
            sp.bg = Some(if sel.is_primary {
                theme.selection
            } else {
                theme.selection_secondary
            });
            sp.bg_pad = 0.0;
            spans.push(sp);
        }
    }

    // 4. Block carets on the cursor grapheme.
    for caret in row.carets.iter().filter(|c| !c.is_insert) {
        let at = floor_char_boundary(text, caret.byte_offset.min(len));
        if at < len {
            let end = next_char_end(text, at);
            let (s, e) = map.range(at, end);
            let mut sp = span(s, e).color(theme.bg);
            sp.bg = Some(caret_colors(caret.is_primary));
            sp.bg_pad = if style.proportional {
                PROPORTIONAL_CARET_PAD
            } else {
                0.0
            };
            spans.push(sp);
        }
    }

    // 5. Inserted text: pad cell, preedit, bar carets.
    for (range, kind) in &placed {
        match kind {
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
                sp.bg_pad = BAR_PAD;
                spans.push(sp);
            }
        }
    }

    let conceal = row
        .conceal
        .iter()
        .filter(|c| c.start < c.end)
        .map(|c| {
            let (s, e) = map.range(clamp(c.start), clamp(c.end));
            s..e
        })
        .filter(|r| r.start < r.end)
        .collect();

    ComposedText {
        text: out,
        spans,
        conceal,
        strikes,
        map: back,
    }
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
        ConcealRange, DiagSeverity, GutterMark, InlineDiagnostic, RowCaret, RowKind, RowSelection,
        StyledRun,
    };

    use crate::theme::ThemePalette;

    fn row(text: &str) -> RowSpec {
        RowSpec {
            row_idx: 0,
            source_line: 0,
            source_byte_start: 0,
            source_byte_end: text.len(),
            kind: RowKind::CodeLine,
            text: text.to_owned(),
            runs: Vec::new(),
            conceal: Vec::new(),
            hanging_indent_px: 0.0,
            font_scale: 1.0,
            gutter: GutterMark::None,
            diagnostics: Vec::new(),
            carets: Vec::new(),
            selections: Vec::new(),
            is_active: true,
            ime_preedit: None,
        }
    }

    fn theme() -> Theme {
        Theme::from_palette(&ThemePalette::dark())
    }

    const FOCUSED: CaretStyle = CaretStyle {
        focused: true,
        proportional: false,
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
}
