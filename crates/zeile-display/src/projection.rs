//! The unified projection from a buffer to display rows.
//!
//! A [`Projection`] maps source lines to rows. Most rows show one source line;
//! a collapsed island (Mermaid, table, fold) shows several lines as one row.
//! The mapping is stored as a short list of segments, so construction does not
//! touch every line of a Code buffer and [`Projection::row_spec`] builds one
//! row on demand.
//!
//! Rich Markdown and rich Org share one row pipeline: both analyses produce a
//! [`MarkdownAnalysis`] with the same row kinds, conceal ranges, and islands.

use std::collections::BTreeMap;
use std::ops::Range;

use zeile_core::{
    BufferKind, ByteOffset, DocumentText, GeneratedBuffer, ImePreedit, LanguageId, LineIdx,
    ProjectionKind, SelectionSet,
};

use crate::diff::{WordDiffChange, WordDiffKind};
use crate::heights::{HeightIndex, ScrollAnchor};
use crate::mapping::LineDisplayMap;
use crate::markdown::{
    MarkdownAnalysis, MarkdownOptions, ParsedMarkdown, Touch, analyze_markdown,
    analyze_parsed_markdown, island_height, leading_ws,
};
use crate::org::{ParsedOrg, analyze_org, analyze_parsed_org};
use crate::runs::{Layer, TIER_INLINE, TIER_OVERLAY, TIER_SYNTAX, flatten};
use crate::scene::{
    BgKind, ConcealRange, DisplayFace, GutterMark, InlineDiagnostic, IslandKind, RowCaret, RowKind,
    RowSelection, RowSpec, StyledRun,
};

/// Decorations computed outside the display crate (Tree-sitter, VCS, LSP).
/// All byte offsets are line-local.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BufferDecorations {
    pub syntax_runs_by_line: BTreeMap<usize, Vec<(usize, usize, DisplayFace)>>,
    pub gutter_by_line: BTreeMap<usize, GutterMark>,
    pub diagnostics_by_line: BTreeMap<usize, Vec<InlineDiagnostic>>,
    /// Word-level changes, as produced by [`crate::diff::word_diff_changes`].
    pub word_diff_changes: Vec<WordDiffChange>,
}

/// Options that do not come from the buffer or pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectionOptions {
    /// Draw bar carets at selection heads (Insert mode) instead of block
    /// carets on the cursor grapheme.
    pub insert_mode: bool,
    /// Width of one column, used for hanging indents.
    pub char_width_px: f32,
    /// Overrides the Markdown (and Org) options implied by the projection
    /// kind.
    pub markdown: Option<MarkdownOptions>,
}

impl Default for ProjectionOptions {
    fn default() -> Self {
        Self {
            insert_mode: false,
            char_width_px: 8.0,
            markdown: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Source<'a> {
    Text(&'a DocumentText),
    Generated(&'a GeneratedBuffer),
    Empty,
}

impl<'a> Source<'a> {
    fn text(self) -> Option<&'a DocumentText> {
        match self {
            Self::Text(t) => Some(t),
            Self::Generated(g) => Some(g.text()),
            Self::Empty => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Code,
    Markdown { rich: bool },
    Org { rich: bool },
    Generated,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    Lines,
    /// One row for `first_line..=end_line`; index into `islands`.
    Collapsed {
        end_line: usize,
        island: usize,
    },
}

/// A cached caret-independent parse handed to [`Projection::build`].
#[derive(Debug, Clone, Copy)]
enum Parsed<'p> {
    None,
    Markdown(&'p ParsedMarkdown),
    Org(&'p ParsedOrg),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    first_row: usize,
    first_line: usize,
    body: Body,
}

/// A lazily evaluated view of a buffer as display rows.
#[derive(Debug, Clone)]
pub struct Projection<'a> {
    source: Source<'a>,
    mode: Mode,
    line_count: usize,
    segments: Vec<Segment>,
    row_count: usize,
    islands: Vec<IslandKind>,
    markdown: Option<MarkdownAnalysis>,
    decorations: &'a BufferDecorations,
    word_diff: BTreeMap<usize, Vec<(usize, usize, WordDiffKind)>>,
    /// Absolute caret offsets with their primary flag, sorted.
    carets: Vec<(usize, bool)>,
    /// Absolute selection ranges with their primary flag, sorted.
    selections: Vec<(usize, usize, bool)>,
    primary_caret: Option<usize>,
    primary_line: Option<usize>,
    ime: Option<&'a ImePreedit>,
    options: ProjectionOptions,
}

impl<'a> Projection<'a> {
    /// Builds a projection with default [`ProjectionOptions`].
    #[must_use]
    pub fn new(
        buffer: &'a BufferKind,
        kind: ProjectionKind,
        selections: &SelectionSet,
        folds: &[(usize, usize)],
        decorations: &'a BufferDecorations,
        ime_preedit: Option<&'a ImePreedit>,
    ) -> Self {
        Self::with_options(
            buffer,
            kind,
            selections,
            folds,
            decorations,
            ime_preedit,
            ProjectionOptions::default(),
        )
    }

    /// Builds a projection. `folds` are inclusive line ranges whose first line
    /// stays visible and whose remaining lines collapse into a placeholder row.
    #[must_use]
    pub fn with_options(
        buffer: &'a BufferKind,
        kind: ProjectionKind,
        selections: &SelectionSet,
        folds: &[(usize, usize)],
        decorations: &'a BufferDecorations,
        ime_preedit: Option<&'a ImePreedit>,
        options: ProjectionOptions,
    ) -> Self {
        Self::build(
            buffer,
            kind,
            selections,
            folds,
            decorations,
            ime_preedit,
            options,
            Parsed::None,
        )
    }

    /// Like [`Projection::with_options`], but reuses a Markdown parse cached
    /// for the buffer's current revision instead of running `pulldown-cmark`
    /// again. `parsed` is ignored for non-Markdown projections and reparsed
    /// when it does not match the buffer text.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn with_parsed_markdown(
        buffer: &'a BufferKind,
        kind: ProjectionKind,
        selections: &SelectionSet,
        folds: &[(usize, usize)],
        decorations: &'a BufferDecorations,
        ime_preedit: Option<&'a ImePreedit>,
        options: ProjectionOptions,
        parsed: &ParsedMarkdown,
    ) -> Self {
        Self::build(
            buffer,
            kind,
            selections,
            folds,
            decorations,
            ime_preedit,
            options,
            Parsed::Markdown(parsed),
        )
    }

    /// Like [`Projection::with_options`], but reuses an Org parse cached for
    /// the buffer's current revision. `parsed` is ignored for non-Org
    /// projections and reparsed when it does not match the buffer text.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn with_parsed_org(
        buffer: &'a BufferKind,
        kind: ProjectionKind,
        selections: &SelectionSet,
        folds: &[(usize, usize)],
        decorations: &'a BufferDecorations,
        ime_preedit: Option<&'a ImePreedit>,
        options: ProjectionOptions,
        parsed: &ParsedOrg,
    ) -> Self {
        Self::build(
            buffer,
            kind,
            selections,
            folds,
            decorations,
            ime_preedit,
            options,
            Parsed::Org(parsed),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        buffer: &'a BufferKind,
        kind: ProjectionKind,
        selections: &SelectionSet,
        folds: &[(usize, usize)],
        decorations: &'a BufferDecorations,
        ime_preedit: Option<&'a ImePreedit>,
        options: ProjectionOptions,
        parsed: Parsed<'_>,
    ) -> Self {
        let source = match buffer {
            BufferKind::Text(doc) => Source::Text(doc.text()),
            BufferKind::Generated(g) => Source::Generated(g),
            BufferKind::Panel(_) => Source::Empty,
        };
        let is_org = matches!(buffer, BufferKind::Text(doc) if doc.language() == LanguageId::Org);
        let mode = match (source, kind) {
            (Source::Empty, _) => Mode::Empty,
            (Source::Generated(_), _) => Mode::Generated,
            (Source::Text(_), ProjectionKind::Code) => Mode::Code,
            (Source::Text(_), ProjectionKind::MarkdownRich) => Mode::Markdown { rich: true },
            (Source::Text(_), ProjectionKind::OrgRich) => Mode::Org { rich: true },
            (Source::Text(_), ProjectionKind::RawSource) if is_org => Mode::Org { rich: false },
            (Source::Text(_), ProjectionKind::RawSource) => Mode::Markdown { rich: false },
        };
        let line_count = source.text().map_or(0, DocumentText::line_count);

        let mut carets = Vec::new();
        let mut sels = Vec::new();
        let mut touches = Vec::new();
        let mut primary_caret = None;
        if let Some(text) = source.text() {
            let len = text.len_bytes();
            for (i, r) in selections.ranges().iter().enumerate() {
                let is_primary = i == selections.primary_index();
                let pos = if options.insert_mode {
                    r.head
                } else {
                    r.cursor(text)
                }
                .0
                .min(len);
                carets.push((pos, is_primary));
                touches.push(Touch::point(pos));
                if is_primary {
                    primary_caret = Some(pos);
                }
                let (start, end) = (r.start().0.min(len), r.end().0.min(len));
                if end > text.next_grapheme(ByteOffset(start)).0 {
                    sels.push((start, end, is_primary));
                    touches.push(Touch::range(start, end));
                }
            }
        }
        carets.sort_unstable();
        sels.sort_unstable();
        let primary_line = source
            .text()
            .zip(primary_caret)
            .map(|(t, p)| t.byte_to_line(ByteOffset(p)).0);

        let mut islands: Vec<IslandKind> = Vec::new();
        let rich_options = |rich: bool| {
            options.markdown.unwrap_or(if rich {
                MarkdownOptions::RICH
            } else {
                MarkdownOptions::RAW
            })
        };
        let markdown = match (mode, source) {
            (Mode::Markdown { rich }, Source::Text(text)) => {
                let md_options = rich_options(rich);
                Some(match parsed {
                    Parsed::Markdown(p) => analyze_parsed_markdown(p, text, &touches, md_options),
                    _ => analyze_markdown(text, &touches, md_options),
                })
            }
            (Mode::Org { rich }, Source::Text(text)) => {
                let org_options = rich_options(rich);
                Some(match parsed {
                    Parsed::Org(p) => analyze_parsed_org(p, text, &touches, org_options),
                    _ => analyze_org(text, &touches, org_options),
                })
            }
            _ => None,
        };
        if let Some(analysis) = &markdown {
            islands.extend(analysis.islands.iter().cloned());
        }
        for &(start, end) in folds {
            let end = end.min(line_count.saturating_sub(1));
            if end > start {
                islands.push(IslandKind::FoldPlaceholder {
                    hidden_lines: end - start,
                    start_line: start + 1,
                    end_line: end,
                });
            }
        }
        // Sort by start; on equal starts keep the widest; drop overlaps.
        islands.sort_by_key(|k| {
            let (s, e) = k.line_range();
            (s, std::cmp::Reverse(e))
        });
        let mut kept: Vec<IslandKind> = Vec::with_capacity(islands.len());
        for island in islands {
            let (s, e) = island.line_range();
            let overlaps = kept.last().is_some_and(|p| s <= p.line_range().1);
            if !overlaps && e < line_count {
                kept.push(island);
            }
        }

        let mut segments = Vec::with_capacity(kept.len() * 2 + 1);
        let (mut row, mut line) = (0usize, 0usize);
        for (i, island) in kept.iter().enumerate() {
            let (s, e) = island.line_range();
            if s > line {
                segments.push(Segment {
                    first_row: row,
                    first_line: line,
                    body: Body::Lines,
                });
                row += s - line;
            }
            segments.push(Segment {
                first_row: row,
                first_line: s,
                body: Body::Collapsed {
                    end_line: e,
                    island: i,
                },
            });
            row += 1;
            line = e + 1;
        }
        if line < line_count {
            segments.push(Segment {
                first_row: row,
                first_line: line,
                body: Body::Lines,
            });
            row += line_count - line;
        }

        let mut word_diff: BTreeMap<usize, Vec<(usize, usize, WordDiffKind)>> = BTreeMap::new();
        for c in &decorations.word_diff_changes {
            word_diff
                .entry(c.line)
                .or_default()
                .push((c.start, c.end, c.kind));
        }

        Self {
            source,
            mode,
            line_count,
            segments,
            row_count: row,
            islands: kept,
            markdown,
            decorations,
            word_diff,
            carets,
            selections: sels,
            primary_caret,
            primary_line,
            ime: ime_preedit,
            options,
        }
    }

    /// Number of display rows.
    #[must_use]
    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    /// Number of source lines.
    #[must_use]
    pub const fn line_count(&self) -> usize {
        self.line_count
    }

    /// True when every row has the same height (Code, raw, and generated).
    #[must_use]
    pub const fn is_fixed_height(&self) -> bool {
        !matches!(
            self.mode,
            Mode::Markdown { rich: true } | Mode::Org { rich: true }
        )
    }

    /// The prose analysis, for Markdown and Org projections. Org analyses
    /// use the same row kinds and faces as Markdown.
    #[must_use]
    pub const fn markdown(&self) -> Option<&MarkdownAnalysis> {
        self.markdown.as_ref()
    }

    /// The collapsed islands (Markdown blocks and folds), sorted by line.
    #[must_use]
    pub fn islands(&self) -> &[IslandKind] {
        &self.islands
    }

    fn segment_for_row(&self, row: usize) -> Option<&Segment> {
        let i = self.segments.partition_point(|s| s.first_row <= row);
        self.segments.get(i.checked_sub(1)?)
    }

    fn segment_for_line(&self, line: usize) -> Option<&Segment> {
        let i = self.segments.partition_point(|s| s.first_line <= line);
        self.segments.get(i.checked_sub(1)?)
    }

    /// The row showing source `line` (the island row for a collapsed line).
    /// Lines past the end map to the last row.
    #[must_use]
    pub fn source_line_to_row(&self, line: usize) -> usize {
        let line = line.min(self.line_count.saturating_sub(1));
        self.segment_for_line(line).map_or(0, |seg| match seg.body {
            Body::Lines => seg.first_row + (line - seg.first_line),
            Body::Collapsed { .. } => seg.first_row,
        })
    }

    /// The first source line shown by `row`. Rows past the end map to the
    /// last line.
    #[must_use]
    pub fn row_to_source_line(&self, row_idx: usize) -> usize {
        let row = row_idx.min(self.row_count.saturating_sub(1));
        self.segment_for_row(row).map_or(0, |seg| match seg.body {
            Body::Lines => seg.first_line + (row - seg.first_row),
            Body::Collapsed { .. } => seg.first_line,
        })
    }

    /// The row containing an absolute byte offset.
    #[must_use]
    pub fn row_for_byte(&self, offset: ByteOffset) -> usize {
        self.source
            .text()
            .map_or(0, |t| self.source_line_to_row(t.byte_to_line(offset).0))
    }

    /// The rows in `range` (clamped), built lazily.
    pub fn rows(&self, range: Range<usize>) -> impl Iterator<Item = RowSpec> + '_ {
        let end = range.end.min(self.row_count);
        (range.start.min(end)..end).map(|r| self.row_spec(r))
    }

    /// Builds the spec for one row. Cost is independent of the buffer size
    /// apart from logarithmic rope and map lookups. Out-of-range rows clamp to
    /// the last row; an empty projection yields a blank row.
    #[must_use]
    pub fn row_spec(&self, row_idx: usize) -> RowSpec {
        let row = row_idx.min(self.row_count.saturating_sub(1));
        match self.segment_for_row(row).copied() {
            Some(Segment {
                first_row,
                first_line,
                body: Body::Lines,
            }) => self.line_row(row, first_line + (row - first_row)),
            Some(Segment {
                first_row,
                first_line,
                body: Body::Collapsed { end_line, island },
            }) => self.island_row(first_row, first_line, end_line, island),
            None => blank_row(row),
        }
    }

    fn line_row(&self, row: usize, line: usize) -> RowSpec {
        let Some(text) = self.source.text() else {
            return blank_row(row);
        };
        let li = LineIdx(line);
        let ls = text.line_start_byte(li).0;
        let le = text.line_end_byte(li).0;
        let line_text = text.line_text_without_newline(li).into_owned();
        let deco = self.decorations;

        let mut layers: Vec<Layer> = Vec::new();
        let mut conceal: Vec<ConcealRange> = Vec::new();
        let mut font_scale = 1.0;
        let mut content_start = leading_ws(&line_text);
        let with_syntax;
        let kind = match self.mode {
            Mode::Markdown { .. } | Mode::Org { .. } => {
                let md = self.markdown.as_ref().and_then(|m| m.lines.get(line));
                let md_kind = md.map_or(RowKind::MarkdownParagraph, |m| m.kind.clone());
                if let Some(md) = md {
                    layers.extend(md.runs.iter().map(|&r| Layer::from_run(r, TIER_INLINE)));
                    conceal.clone_from(&md.conceal);
                    font_scale = md.font_scale;
                    content_start = md.content_start;
                }
                with_syntax = matches!(md_kind, RowKind::MarkdownCodeLine)
                    || matches!(
                        self.mode,
                        Mode::Markdown { rich: false } | Mode::Org { rich: false }
                    );
                md_kind
            }
            Mode::Generated => {
                with_syntax = false;
                let generated = match self.source {
                    Source::Generated(g) => g.line(li),
                    _ => None,
                };
                if let Some(g) = generated {
                    layers.extend(g.spans.iter().map(|s| {
                        Layer::face(
                            s.start,
                            s.end,
                            TIER_SYNTAX,
                            DisplayFace::from_theme_face(&s.face),
                        )
                    }));
                }
                RowKind::GeneratedLine {
                    depth: generated.map_or(0, |g| g.depth),
                }
            }
            Mode::Code | Mode::Empty => {
                with_syntax = true;
                RowKind::CodeLine
            }
        };
        if with_syntax && let Some(runs) = deco.syntax_runs_by_line.get(&line) {
            layers.extend(
                runs.iter()
                    .map(|&(s, e, face)| Layer::face(s, e, TIER_SYNTAX, face)),
            );
        }
        if let Some(changes) = self.word_diff.get(&line) {
            layers.extend(changes.iter().map(|&(s, e, k)| Layer {
                start: s,
                end: e,
                tier: TIER_OVERLAY,
                face: None,
                underline: None,
                bg: Some(match k {
                    WordDiffKind::Added => BgKind::DiffAdd,
                    WordDiffKind::Modified => BgKind::DiffMod,
                }),
            }));
        }
        let runs: Vec<StyledRun> = flatten(&line_text, &layers);

        // Carets and selections on this line; a caret on the line break
        // belongs to the line.
        let next_ls = if line + 1 >= self.line_count {
            usize::MAX
        } else {
            text.line_start_byte(LineIdx(line + 1)).0
        };
        let local = |abs: usize| (abs.saturating_sub(ls)).min(line_text.len());
        let first = self.carets.partition_point(|&(p, _)| p < ls);
        let carets: Vec<RowCaret> = self.carets[first..]
            .iter()
            .take_while(|&&(p, _)| p < next_ls)
            .map(|&(p, is_primary)| RowCaret {
                byte_offset: local(p),
                is_primary,
                is_insert: self.options.insert_mode,
            })
            .collect();
        // A selection that covers this line's break ends one past the text
        // (`end == text.len() + 1`) so the composer draws the selected
        // newline, even on an empty line.
        let has_break = next_ls != usize::MAX && next_ls > le;
        let first = self.selections.partition_point(|&(_, e, _)| e <= ls);
        let selections: Vec<RowSelection> = self.selections[first..]
            .iter()
            .take_while(|&&(s, _, _)| s < next_ls)
            .filter_map(|&(s, e, is_primary)| {
                let a = local(s);
                let b = if has_break && e > le {
                    line_text.len() + 1
                } else {
                    local(e.min(le))
                };
                (a < b).then_some(RowSelection {
                    start: a,
                    end: b,
                    is_primary,
                })
            })
            .collect();

        let is_active = self.primary_line == Some(line);
        let ime_preedit = match (self.ime, self.primary_caret) {
            (Some(ime), Some(p)) if is_active && !ime.text.is_empty() => {
                Some((local(p), ime.text.clone()))
            }
            _ => None,
        };
        let diagnostics = deco
            .diagnostics_by_line
            .get(&line)
            .map(|list| {
                list.iter()
                    .map(|d| InlineDiagnostic {
                        start: d.start.min(line_text.len()),
                        end: d.end.min(line_text.len()),
                        ..d.clone()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let hanging_indent_px =
            indent_columns(&line_text, &conceal, content_start) as f32 * self.options.char_width_px;

        RowSpec {
            row_idx: row,
            source_line: line,
            source_byte_start: ls,
            source_byte_end: le,
            kind,
            text: line_text,
            runs,
            conceal,
            hanging_indent_px,
            font_scale,
            gutter: deco.gutter_by_line.get(&line).copied().unwrap_or_default(),
            diagnostics,
            carets,
            selections,
            is_active,
            ime_preedit,
        }
    }

    fn island_row(&self, row: usize, first: usize, last: usize, island: usize) -> RowSpec {
        let (start, end) = self.source.text().map_or((0, 0), |t| {
            (
                t.line_start_byte(LineIdx(first)).0,
                t.line_end_byte(LineIdx(last)).0,
            )
        });
        let gutter = self
            .decorations
            .gutter_by_line
            .range(first..=last)
            .map(|(_, &m)| m)
            .find(|&m| m != GutterMark::None)
            .unwrap_or_default();
        RowSpec {
            row_idx: row,
            source_line: first,
            source_byte_start: start,
            source_byte_end: end,
            kind: RowKind::Island(self.islands[island].clone()),
            text: String::new(),
            runs: Vec::new(),
            conceal: Vec::new(),
            hanging_indent_px: 0.0,
            font_scale: 1.0,
            gutter,
            diagnostics: Vec::new(),
            carets: Vec::new(),
            selections: Vec::new(),
            is_active: false,
            ime_preedit: None,
        }
    }

    /// An estimated height for `row` without building its spec.
    #[must_use]
    pub fn estimated_row_height(&self, row: usize, line_height_px: f32) -> f32 {
        let Some(seg) = self.segment_for_row(row) else {
            return line_height_px;
        };
        match seg.body {
            Body::Lines => {
                let line = seg.first_line + (row - seg.first_row);
                let scale = self
                    .markdown
                    .as_ref()
                    .and_then(|m| m.lines.get(line))
                    .map_or(1.0, |l| l.font_scale);
                line_height_px * scale
            }
            Body::Collapsed { island, .. } => island_height(&self.islands[island], line_height_px),
        }
    }

    /// A height index with one estimate per row. O(rows).
    #[must_use]
    pub fn height_index(&self, line_height_px: f32) -> HeightIndex {
        if self.is_fixed_height() {
            return HeightIndex::new(self.row_count, line_height_px);
        }
        let estimates: Vec<f32> = (0..self.row_count)
            .map(|r| self.estimated_row_height(r, line_height_px))
            .collect();
        HeightIndex::from_estimates(&estimates)
    }

    /// Captures a scroll anchor at `scroll_y` in `heights`.
    #[must_use]
    pub fn anchor_at(&self, heights: &HeightIndex, scroll_y: f32) -> ScrollAnchor {
        heights.anchor_at(scroll_y, |r| self.row_to_source_line(r))
    }

    /// The scroll position that restores `anchor` in this projection.
    #[must_use]
    pub fn resolve_anchor(&self, heights: &HeightIndex, anchor: ScrollAnchor) -> f32 {
        heights.resolve_anchor(anchor, |l| self.source_line_to_row(l))
    }
}

fn blank_row(row: usize) -> RowSpec {
    RowSpec {
        row_idx: row,
        source_line: 0,
        source_byte_start: 0,
        source_byte_end: 0,
        kind: RowKind::CodeLine,
        text: String::new(),
        runs: Vec::new(),
        conceal: Vec::new(),
        hanging_indent_px: 0.0,
        font_scale: 1.0,
        gutter: GutterMark::None,
        diagnostics: Vec::new(),
        carets: Vec::new(),
        selections: Vec::new(),
        is_active: false,
        ime_preedit: None,
    }
}

/// Visible columns before `content_start` (tabs count as four).
fn indent_columns(text: &str, conceal: &[ConcealRange], content_start: usize) -> usize {
    let map = LineDisplayMap::new(text.len(), conceal);
    text.char_indices()
        .take_while(|&(i, _)| i < content_start)
        .filter(|&(i, _)| !map.is_hidden(i))
        .map(|(_, c)| if c == '\t' { 4 } else { 1 })
        .sum()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zeile_core::{
        GeneratedLine, ImePreedit, LanguageId, SelectionRange, TextDocument, TextFaceSpan,
    };

    use super::*;
    use crate::diff::word_diff_changes;
    use crate::scene::{DiagSeverity, UnderlineKind};

    fn text_buffer(src: &str) -> BufferKind {
        BufferKind::Text(TextDocument::new(DocumentText::from(src)))
    }

    fn caret(offset: usize) -> SelectionSet {
        SelectionSet::single(ByteOffset(offset))
    }

    fn line_start(src: &str, line: usize) -> usize {
        src.split_inclusive('\n').take(line).map(str::len).sum()
    }

    #[test]
    fn code_rows_carry_decorations_carets_and_ime() {
        let src = "fn main() {\n    let x = 1;\n}\n";
        let buf = text_buffer(src);
        let mut deco = BufferDecorations::default();
        deco.syntax_runs_by_line.insert(
            0,
            vec![(0, 2, DisplayFace::Keyword), (3, 7, DisplayFace::Function)],
        );
        deco.gutter_by_line.insert(1, GutterMark::Modified);
        deco.diagnostics_by_line.insert(
            1,
            vec![InlineDiagnostic {
                start: 8,
                end: 99,
                severity: DiagSeverity::Warning,
                message: "unused".into(),
            }],
        );
        deco.word_diff_changes = word_diff_changes("fn main() {\n    let y = 1;\n}\n", src);
        let at = line_start(src, 1) + 8;
        let sels = SelectionSet::from_ranges(
            vec![
                SelectionRange::new(ByteOffset(at), ByteOffset(at + 1)),
                SelectionRange::new(ByteOffset(0), ByteOffset(5)),
            ],
            0,
        )
        .expect("ranges");
        let ime = ImePreedit {
            text: "ü".into(),
            cursor: None,
        };
        let p = Projection::new(&buf, ProjectionKind::Code, &sels, &[], &deco, Some(&ime));
        assert!(p.is_fixed_height());
        assert_eq!(p.row_count(), 4);

        let r0 = p.row_spec(0);
        assert_eq!(r0.kind, RowKind::CodeLine);
        assert_eq!(r0.runs[0], StyledRun::new(0, 2, DisplayFace::Keyword));
        assert_eq!(
            r0.selections,
            vec![RowSelection {
                start: 0,
                end: 5,
                is_primary: false
            }]
        );
        assert_eq!(r0.carets.len(), 1);
        assert_eq!(r0.carets[0].byte_offset, 4);
        assert!(!r0.is_active);

        let r1 = p.row_spec(1);
        assert_eq!(r1.text, "    let x = 1;");
        assert_eq!(r1.gutter, GutterMark::Modified);
        assert_eq!(r1.diagnostics[0].end, r1.text.len());
        assert!(r1.is_active);
        assert_eq!(
            r1.carets,
            vec![RowCaret {
                byte_offset: 8,
                is_primary: true,
                is_insert: false
            }]
        );
        assert_eq!(r1.ime_preedit, Some((8, "ü".to_owned())));
        assert_eq!(r1.hanging_indent_px, 32.0);
        assert!(
            r1.runs
                .iter()
                .any(|r| r.start == 8 && r.end == 9 && r.bg == Some(BgKind::DiffMod)),
            "{:?}",
            r1.runs
        );
        assert_eq!(r1.source_byte_start, line_start(src, 1));
    }

    #[test]
    fn org_rich_projection_scales_conceals_and_collapses() {
        let src = "* TODO Plan :work:\nbody\n#+BEGIN_SRC mermaid\ngraph TD\n#+END_SRC\nend";
        let mut doc = TextDocument::new(DocumentText::from(src));
        doc.set_language(LanguageId::Org);
        let buf = BufferKind::Text(doc);
        let deco = BufferDecorations::default();
        let at_end = caret(src.len());
        let p = Projection::new(&buf, ProjectionKind::OrgRich, &at_end, &[], &deco, None);
        assert!(!p.is_fixed_height());
        assert_eq!(p.row_count(), 4, "mermaid block collapses into one row");
        let h = p.row_spec(0);
        assert_eq!(h.kind, RowKind::MarkdownHeading(1));
        assert!((h.font_scale - 1.65).abs() < f32::EPSILON);
        assert_eq!(h.visible_text(), "TODO Plan :work:");
        assert!(matches!(
            p.row_spec(2).kind,
            RowKind::Island(IslandKind::Mermaid { .. })
        ));

        let parsed = crate::org::parse_org_document(buf.text().expect("text"));
        let on_heading = Projection::with_parsed_org(
            &buf,
            ProjectionKind::OrgRich,
            &caret(2),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        assert_eq!(on_heading.row_spec(0).visible_text(), "* TODO Plan :work:");

        // Raw source on an Org buffer keeps Org faces without conceal.
        let raw = Projection::new(&buf, ProjectionKind::RawSource, &at_end, &[], &deco, None);
        assert!(raw.is_fixed_height());
        assert_eq!(raw.row_count(), 6);
        assert!(raw.row_spec(0).conceal.is_empty());
        assert!(
            raw.row_spec(0)
                .runs
                .iter()
                .any(|r| r.face == DisplayFace::OrgTodo)
        );
    }

    #[test]
    fn folds_collapse_into_placeholders() {
        let src: String = (0..10).map(|i| format!("line {i}\n")).collect();
        let buf = text_buffer(&src);
        let deco = BufferDecorations::default();
        let p = Projection::new(
            &buf,
            ProjectionKind::Code,
            &caret(0),
            &[(2, 5), (3, 4), (8, 8)],
            &deco,
            None,
        );
        // 11 lines (trailing empty line), 3 hidden behind one placeholder.
        assert_eq!(p.row_count(), 11 - 3 + 1);
        assert_eq!(p.row_spec(2).text, "line 2");
        assert_eq!(
            p.row_spec(3).kind,
            RowKind::Island(IslandKind::FoldPlaceholder {
                hidden_lines: 3,
                start_line: 3,
                end_line: 5
            })
        );
        assert_eq!(p.row_spec(4).text, "line 6");
        assert_eq!(p.source_line_to_row(4), 3);
        assert_eq!(p.source_line_to_row(6), 4);
        assert_eq!(p.row_to_source_line(3), 3);
        assert_eq!(p.row_to_source_line(4), 6);
        for row in 0..p.row_count() {
            assert_eq!(p.source_line_to_row(p.row_to_source_line(row)), row);
        }
    }

    #[test]
    fn markdown_rich_conceals_and_reveals_with_caret() {
        let src = "# Title\n\nSome **bold** text\n";
        let mut doc = TextDocument::new(DocumentText::from(src));
        doc.set_language(LanguageId::Markdown);
        let buf = BufferKind::Text(doc);
        let deco = BufferDecorations::default();

        let away = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(8),
            &[],
            &deco,
            None,
        );
        assert!(!away.is_fixed_height());
        let h = away.row_spec(0);
        assert_eq!(h.kind, RowKind::MarkdownHeading(1));
        assert_eq!(h.text, "# Title");
        assert_eq!(h.visible_text(), "Title");
        assert!((h.font_scale - 1.9).abs() < f32::EPSILON);
        assert_eq!(away.row_spec(2).visible_text(), "Some bold text");

        let on = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(line_start(src, 2) + 1),
            &[],
            &deco,
            None,
        );
        let row = on.row_spec(2);
        assert!(row.conceal.is_empty());
        assert!(row.runs.iter().any(|r| r.face == DisplayFace::SyntaxDim));
        assert!(row.is_active);
        assert_eq!(on.row_spec(0).visible_text(), "Title");

        let raw = Projection::new(&buf, ProjectionKind::RawSource, &caret(8), &[], &deco, None);
        assert!(raw.is_fixed_height());
        assert!(raw.row_spec(0).conceal.is_empty());
        assert!((raw.row_spec(0).font_scale - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn mermaid_and_table_islands_follow_the_caret() {
        let src = "intro\n```mermaid\ngraph TD\nA-->B\n```\n| a | b |\n|---|---|\n| 1 | 2 |\n\nend";
        let buf = text_buffer(src);
        let deco = BufferDecorations::default();
        let away = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
        );
        // intro, mermaid island, table island, blank, end.
        assert_eq!(away.row_count(), 5);
        let mermaid = away.row_spec(1);
        assert!(matches!(
            mermaid.kind,
            RowKind::Island(IslandKind::Mermaid {
                start_line: 1,
                end_line: 4,
                ..
            })
        ));
        assert_eq!(mermaid.source_byte_start, line_start(src, 1));
        assert!(matches!(
            away.row_spec(2).kind,
            RowKind::Island(IslandKind::Table { .. })
        ));
        assert_eq!(away.source_line_to_row(3), 1);
        assert_eq!(away.source_line_to_row(7), 2);
        assert_eq!(away.row_to_source_line(3), 8);
        let heights = away.height_index(20.0);
        assert!(heights.height(1) > 100.0);

        let inside = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(line_start(src, 2)),
            &[],
            &deco,
            None,
        );
        assert_eq!(inside.row_count(), 1 + 4 + 1 + 1 + 1);
        assert_eq!(inside.row_spec(1).kind, RowKind::MarkdownCodeFence);
        assert_eq!(inside.row_spec(2).kind, RowKind::MarkdownCodeLine);
        assert!(inside.row_spec(2).is_active);

        let in_table = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(line_start(src, 7) + 2),
            &[],
            &deco,
            None,
        );
        assert_eq!(in_table.row_count(), 1 + 1 + 3 + 1 + 1);
        assert_eq!(in_table.row_spec(4).kind, RowKind::MarkdownTableRow);
        assert_eq!(in_table.row_spec(4).text, "| 1 | 2 |");
    }

    #[test]
    fn scroll_anchor_survives_island_measurement() {
        let mut src = String::from("top\n```mermaid\ngraph\n```\n");
        for i in 0..50 {
            src.push_str(&format!("para {i}\n"));
        }
        let buf = text_buffer(&src);
        let deco = BufferDecorations::default();
        let p = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
        );
        let mut heights = p.height_index(20.0);
        let scroll = heights.row_offset_y(p.source_line_to_row(30)) + 5.0;
        let anchor = p.anchor_at(&heights, scroll);
        assert_eq!(anchor.source_line, 30);
        heights.measure(1, 400.0);
        let restored = p.resolve_anchor(&heights, anchor);
        let (row, off) = heights.row_at_y(restored);
        assert_eq!(p.row_to_source_line(row), 30);
        assert!((off - 5.0).abs() < 1e-3);
    }

    #[test]
    fn generated_rows_map_faces_depth_and_folds() {
        let mut header = GeneratedLine::new("Staged");
        header.spans.push(TextFaceSpan {
            start: 0,
            end: 6,
            face: "ui.text.focus".into(),
        });
        let mut child = GeneratedLine::new("+ added");
        child.depth = 1;
        child.spans.push(TextFaceSpan {
            start: 0,
            end: 1,
            face: "diff.plus".into(),
        });
        let mut child2 = GeneratedLine::new("- gone");
        child2.depth = 1;
        let footer = GeneratedLine::new("Footer");
        let generated = GeneratedBuffer::new("git", "Status", vec![header, child, child2, footer]);
        let fold = generated.fold_range_at(LineIdx(0)).expect("fold");
        let buf = BufferKind::Generated(generated);
        let deco = BufferDecorations::default();

        let open = Projection::new(&buf, ProjectionKind::Code, &caret(0), &[], &deco, None);
        assert_eq!(open.row_count(), 4);
        assert_eq!(open.row_spec(0).runs[0].face, DisplayFace::Accent);
        let child_row = open.row_spec(1);
        assert_eq!(child_row.kind, RowKind::GeneratedLine { depth: 1 });
        assert_eq!(child_row.runs[0].face, DisplayFace::DiffAdd);

        let folded = Projection::new(&buf, ProjectionKind::Code, &caret(0), &[fold], &deco, None);
        assert_eq!(folded.row_count(), 3);
        assert!(matches!(
            folded.row_spec(1).kind,
            RowKind::Island(IslandKind::FoldPlaceholder {
                hidden_lines: 2,
                ..
            })
        ));
        assert_eq!(folded.row_spec(2).text, "Footer");
    }

    #[test]
    fn selections_cover_line_breaks_including_empty_lines() {
        let src = "ab\n\ncd\nef";
        let buf = text_buffer(src);
        let deco = BufferDecorations::default();
        // Select from "b" through "c": covers line 0's break, all of the
        // empty line 1 (its break included), and part of line 2.
        let sels = SelectionSet::from_range(SelectionRange::new(ByteOffset(1), ByteOffset(5)));
        let p = Projection::new(&buf, ProjectionKind::Code, &sels, &[], &deco, None);
        let r0 = p.row_spec(0);
        assert_eq!(r0.selections[0].start, 1);
        assert_eq!(r0.selections[0].end, 3, "one past \"ab\"");
        assert!(r0.selections[0].selects_newline(r0.text.len()));
        let r1 = p.row_spec(1);
        assert_eq!(r1.text, "");
        assert_eq!(
            r1.selections,
            vec![RowSelection {
                start: 0,
                end: 1,
                is_primary: true
            }],
            "the empty line shows its selected newline"
        );
        let r2 = p.row_spec(2);
        assert_eq!((r2.selections[0].start, r2.selections[0].end), (0, 1));
        assert!(!r2.selections[0].selects_newline(r2.text.len()));

        // A Helix `x` line selection (line text plus its break).
        let line = SelectionSet::from_range(SelectionRange::new(ByteOffset(4), ByteOffset(7)));
        let p = Projection::new(&buf, ProjectionKind::Code, &line, &[], &deco, None);
        let r2 = p.row_spec(2);
        assert_eq!((r2.selections[0].start, r2.selections[0].end), (0, 3));
        assert!(r2.selections[0].selects_newline(r2.text.len()));
        // The last line has no break to select.
        let all = SelectionSet::from_range(SelectionRange::new(ByteOffset(0), ByteOffset(10)));
        let p = Projection::new(&buf, ProjectionKind::Code, &all, &[], &deco, None);
        let r3 = p.row_spec(3);
        assert_eq!((r3.selections[0].start, r3.selections[0].end), (0, 2));
    }

    #[test]
    fn cached_markdown_parse_matches_fresh_projection() {
        use crate::markdown::{PARSE_COUNT, markdown_row_estimates, parse_markdown_document};

        let src = "# Title\n\nSome **bold** and [link](http://x).\n\n```mermaid\ngraph TD\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [ ] task\n";
        let buf = text_buffer(src);
        let BufferKind::Text(doc) = &buf else {
            unreachable!()
        };
        let deco = BufferDecorations::default();
        let parsed = parse_markdown_document(doc.text());
        assert_eq!(parsed.heading_level(0), Some(1));
        assert_eq!(parsed.blocks().len(), 2);

        let line_count = doc.text().line_count();
        for line in 0..line_count {
            let sels = caret(line_start(src, line));
            let fresh =
                Projection::new(&buf, ProjectionKind::MarkdownRich, &sels, &[], &deco, None);
            let before = PARSE_COUNT.with(std::cell::Cell::get);
            let cached = Projection::with_parsed_markdown(
                &buf,
                ProjectionKind::MarkdownRich,
                &sels,
                &[],
                &deco,
                None,
                ProjectionOptions::default(),
                &parsed,
            );
            assert_eq!(
                PARSE_COUNT.with(std::cell::Cell::get),
                before,
                "line {line}: the cached parse is reused"
            );
            assert_eq!(fresh.markdown(), cached.markdown(), "line {line}");
            assert_eq!(fresh.islands(), cached.islands(), "line {line}");
            assert_eq!(fresh.row_count(), cached.row_count(), "line {line}");
            let fresh_rows: Vec<RowSpec> = fresh.rows(0..fresh.row_count()).collect();
            let cached_rows: Vec<RowSpec> = cached.rows(0..cached.row_count()).collect();
            assert_eq!(fresh_rows, cached_rows, "line {line}");
            let touches = [Touch::point(line_start(src, line))];
            let estimates = markdown_row_estimates(&parsed, &touches, MarkdownOptions::RICH, 20.0);
            let expected: Vec<f32> = (0..fresh.row_count())
                .map(|r| fresh.estimated_row_height(r, 20.0))
                .collect();
            assert_eq!(estimates, expected, "line {line}");
        }

        // Caret on the heading reveals its marker; elsewhere it is concealed.
        let on = Projection::with_parsed_markdown(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        assert!(on.row_spec(0).conceal.is_empty());
        let away = Projection::with_parsed_markdown(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(line_start(src, 2)),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        assert!(!away.row_spec(0).conceal.is_empty());

        // A stale parse is detected and redone rather than misapplied.
        let other = text_buffer("plain\n");
        let p = Projection::with_parsed_markdown(
            &other,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        assert_eq!(p.row_spec(0).text, "plain");
    }

    #[test]
    fn insert_mode_carets_sit_at_the_head() {
        let buf = text_buffer("abc");
        let deco = BufferDecorations::default();
        let sels = SelectionSet::from_range(SelectionRange::new(ByteOffset(0), ByteOffset(2)));
        let opts = ProjectionOptions {
            insert_mode: true,
            ..ProjectionOptions::default()
        };
        let p = Projection::with_options(&buf, ProjectionKind::Code, &sels, &[], &deco, None, opts);
        let row = p.row_spec(0);
        assert_eq!(row.carets[0].byte_offset, 2);
        assert!(row.carets[0].is_insert);
        assert_eq!(row.selections.len(), 1);
        let normal = Projection::new(&buf, ProjectionKind::Code, &sels, &[], &deco, None);
        assert_eq!(normal.row_spec(0).carets[0].byte_offset, 1);
    }

    #[test]
    fn link_runs_survive_projection() {
        let src = "see [docs](http://x) now\n\nx";
        let buf = text_buffer(src);
        let deco = BufferDecorations::default();
        let p = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(src.len()),
            &[],
            &deco,
            None,
        );
        let row = p.row_spec(0);
        assert_eq!(row.visible_text(), "see docs now");
        let link = row
            .runs
            .iter()
            .find(|r| r.face == DisplayFace::Link)
            .expect("link");
        assert_eq!(&row.text[link.start..link.end], "docs");
        assert_eq!(link.underline, Some(UnderlineKind::Solid));
    }

    #[test]
    fn panel_buffers_have_no_rows() {
        let buf = BufferKind::Panel(zeile_core::PanelBuffer::default());
        let deco = BufferDecorations::default();
        let p = Projection::new(&buf, ProjectionKind::Code, &caret(0), &[], &deco, None);
        assert_eq!(p.row_count(), 0);
        assert_eq!(p.row_spec(3).text, "");
        assert_eq!(p.source_line_to_row(9), 0);
    }

    #[test]
    fn hundred_thousand_line_row_spec_is_lazy() {
        let mut src = String::with_capacity(100_000 * 32);
        for i in 0..100_000 {
            src.push_str(&format!("let value_{i} = compute({i});\n"));
        }
        let buf = text_buffer(&src);
        let mut deco = BufferDecorations::default();
        for line in (0..100_000).step_by(3) {
            deco.syntax_runs_by_line
                .insert(line, vec![(0, 3, DisplayFace::Keyword)]);
        }
        let sels = caret(src.len() / 2);

        let t = Instant::now();
        let p = Projection::new(&buf, ProjectionKind::Code, &sels, &[], &deco, None);
        let build = t.elapsed();
        assert_eq!(p.row_count(), 100_001);
        assert!(
            build < Duration::from_millis(5),
            "construction took {build:?}"
        );

        let rows: Vec<usize> = (0..1000).map(|i| (i * 7919) % 100_001).collect();
        let t = Instant::now();
        let mut bytes = 0;
        for &r in &rows {
            bytes += p.row_spec(r).text.len();
        }
        let random = t.elapsed();
        assert!(bytes > 0);

        let t = Instant::now();
        for r in 99_000..100_000 {
            bytes += p.row_spec(r).text.len();
        }
        let tail = t.elapsed();
        assert!(bytes > 1000);
        // Building all 100K rows up front would take far longer than this.
        let limit = Duration::from_millis(if cfg!(debug_assertions) { 250 } else { 10 });
        assert!(random < limit, "1000 random row specs took {random:?}");
        assert!(tail < limit, "1000 tail row specs took {tail:?}");
        assert_eq!(p.row_spec(99_999).text, "let value_99999 = compute(99999);");
        assert_eq!(p.row_spec(99_999).runs[0].face, DisplayFace::Keyword);
    }
}
