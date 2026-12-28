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

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::Range;

use zeile_core::{
    BufferKind, ByteOffset, DocumentText, GeneratedBuffer, ImePreedit, LanguageId, LineIdx,
    ProjectionKind, SelectionSet, bracket_pair_at,
};

use crate::diff::{WordDiffChange, WordDiffKind};
use crate::heights::{HeightIndex, ScrollAnchor};
use crate::mapping::LineDisplayMap;
use crate::markdown::{
    MarkdownAnalysis, MarkdownOptions, ParsedMarkdown, Touch, apply_touches, island_height,
    leading_ws, line_scale, parse_markdown_document, styled_line,
};
use crate::org::{CalendarDate, ParsedOrg, org_line_badges, parse_org_document};
use crate::runs::{Layer, TIER_INLINE, TIER_OVERLAY, TIER_SYNTAX, flatten};
use crate::scene::{
    BgKind, COMPACT_BLANK_SCALE, ConcealRange, DisplayFace, GutterMark, InlineDiagnostic,
    IslandKind, MAX_INDENT_LEVELS, RowCaret, RowKind, RowSelection, RowSpec, StyledRun,
};

/// The indent width assumed when a buffer gives no clear signal.
pub const DEFAULT_INDENT_WIDTH: usize = 4;
/// How far a blank line looks for non-blank neighbours to inherit guides.
const BLANK_SCAN_LINES: usize = 128;
/// How far the active indent scope extends from the caret.
const SCOPE_SCAN_LINES: usize = 1024;
/// How far bracket matching looks from the caret.
const BRACKET_SCAN_BYTES: usize = 64 * 1024;
/// How many leading lines indent-width detection samples.
const INDENT_SAMPLE_LINES: usize = 1000;

/// The display layer only needs source coordinates. Widget documents stay in the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginProjection {
    pub revision: zeile_core::Revision,
    pub blocks: Vec<IslandKind>,
    pub highlights: BTreeMap<usize, Vec<(usize, usize, DisplayFace)>>,
}

/// Decorations computed outside the display crate (Tree-sitter, VCS, LSP).
/// All byte offsets are line-local.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BufferDecorations {
    pub plugin: Option<PluginProjection>,
    pub syntax_runs_by_line: BTreeMap<usize, Vec<(usize, usize, DisplayFace)>>,
    pub gutter_by_line: BTreeMap<usize, GutterMark>,
    pub diagnostics_by_line: BTreeMap<usize, Vec<InlineDiagnostic>>,
    /// Word-level changes, as produced by [`crate::diff::word_diff_changes`].
    pub word_diff_changes: Vec<WordDiffChange>,
}

/// Options that do not come from the buffer or pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectionOptions {
    /// Draw bar carets at selection heads (Insert mode, and Select mode in
    /// editors without Normal mode) instead of block carets on the cursor
    /// grapheme.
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

/// A caret move changes reveal state and the row map. Inline styles depend
/// on that state, but only visible rows need them during normal rendering.
#[derive(Debug, Clone)]
struct Prose {
    parsed: ParsedMarkdown,
    options: MarkdownOptions,
    touches: Vec<Touch>,
    touched_lines: Vec<bool>,
    full: OnceCell<MarkdownAnalysis>,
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
    markdown: Option<Prose>,
    decorations: &'a BufferDecorations,
    plugin: Option<&'a PluginProjection>,
    word_diff: BTreeMap<usize, Vec<(usize, usize, WordDiffKind)>>,
    /// Absolute caret offsets with their primary flag, sorted.
    carets: Vec<(usize, bool)>,
    /// Absolute selection ranges with their primary flag, sorted.
    selections: Vec<(usize, usize, bool)>,
    primary_caret: Option<usize>,
    primary_line: Option<usize>,
    ime: Option<&'a ImePreedit>,
    options: ProjectionOptions,
    /// Code and raw projections draw indent guides.
    indent_guides: bool,
    /// Detected on first use, so construction stays cheap.
    indent_width: OnceCell<usize>,
    /// `(first_line, last_line, guide)` of the block holding the caret,
    /// computed on first use.
    active_scope: OnceCell<Option<(usize, usize, u8)>>,
    /// Absolute `(open, close)` offsets of the bracket pair at the caret.
    bracket_pair: Option<(usize, usize)>,
    /// Per source line, for rich prose: a blank line after a blank line.
    compact_lines: Vec<bool>,
    today: CalendarDate,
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
            (Source::Text(_), ProjectionKind::RawSource) if matches!(buffer, BufferKind::Text(doc) if doc.language() == LanguageId::Markdown) => {
                Mode::Markdown { rich: false }
            }
            (Source::Text(_), ProjectionKind::RawSource) => Mode::Code,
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
        let prose = match (mode, source) {
            (Mode::Markdown { rich }, Source::Text(text)) => {
                let parse = match parsed {
                    Parsed::Markdown(p) if p.matches(text) => p.clone(),
                    _ => parse_markdown_document(text),
                };
                Some((parse, rich_options(rich)))
            }
            (Mode::Org { rich }, Source::Text(text)) => {
                let parse = match parsed {
                    Parsed::Org(p) if p.matches(text) => p.as_markdown().clone(),
                    _ => parse_org_document(text).as_markdown().clone(),
                };
                Some((parse, rich_options(rich)))
            }
            _ => None,
        };
        let markdown = prose.map(|(parsed, options)| {
            let touched_lines = parsed.touched_lines(&touches);
            islands = parsed.islands(&touched_lines, options);
            Prose {
                parsed,
                options,
                touches,
                touched_lines,
                full: OnceCell::new(),
            }
        });
        let plugin = decorations.plugin.as_ref().filter(|view| {
            kind != ProjectionKind::RawSource
                && matches!(buffer, BufferKind::Text(doc) if doc.revision() == view.revision
                    && (kind != ProjectionKind::Code || !doc.language().is_rich_prose()))
        });
        if let (Some(view), Source::Text(text)) = (plugin, source) {
            for block in &view.blocks {
                let (first, last) = block.line_range();
                if first > last
                    || last >= line_count
                    || !matches!(block, IslandKind::PluginBlock { .. })
                {
                    continue;
                }
                let start = text.line_start_byte(LineIdx(first)).0;
                let end = if last + 1 == line_count {
                    usize::MAX
                } else {
                    text.line_start_byte(LineIdx(last + 1)).0
                };
                // Any caret, including a secondary caret at EOF, reveals source.
                let caret = carets.partition_point(|&(p, _)| p < start);
                let selection = sels.partition_point(|&(_, hi, _)| hi <= start);
                if carets.get(caret).is_some_and(|&(p, _)| p < end)
                    || sels.get(selection).is_some_and(|&(lo, _, _)| lo < end)
                {
                    continue;
                }
                islands.push(block.clone());
            }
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
        // Earliest, then widest. An approved custom projection of exactly
        // the same lines replaces the built-in Markdown rendering. Keep folds
        // ahead of both so an explicit fold can always hide its contents.
        islands.sort_by_key(|k| {
            let (s, e) = k.line_range();
            let priority = match k {
                IslandKind::FoldPlaceholder { .. } => 0,
                IslandKind::PluginBlock { .. } => 1,
                _ => 2,
            };
            (s, std::cmp::Reverse(e), priority)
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

        let indent_guides = matches!(
            mode,
            Mode::Code | Mode::Markdown { rich: false } | Mode::Org { rich: false }
        );
        let text = source.text().filter(|_| !matches!(mode, Mode::Generated));
        let bracket_pair = text.zip(primary_caret).and_then(|(t, p)| {
            bracket_pair_at(t, ByteOffset(p), BRACKET_SCAN_BYTES).map(|(a, b)| (a.0, b.0))
        });
        let compact_lines = match (mode, text, &markdown) {
            (Mode::Markdown { rich: true } | Mode::Org { rich: true }, Some(t), Some(md)) => {
                compact_blank_lines(t, md, &carets, &sels)
            }
            _ => Vec::new(),
        };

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
            plugin,
            word_diff,
            carets,
            selections: sels,
            primary_caret,
            primary_line,
            ime: ime_preedit,
            options,
            indent_guides,
            indent_width: OnceCell::new(),
            active_scope: OnceCell::new(),
            bracket_pair,
            compact_lines,
            today: CalendarDate::today_utc(),
        }
    }

    /// Uses `width` columns per indent stop (a tab counts as one stop)
    /// instead of the width detected from the buffer.
    #[must_use]
    pub fn with_indent_width(mut self, width: usize) -> Self {
        self.indent_width = OnceCell::from(width.max(1));
        self.active_scope = OnceCell::new();
        self
    }

    /// Uses `today` for relative Org dates instead of today's UTC date.
    #[must_use]
    pub const fn with_today(mut self, today: CalendarDate) -> Self {
        self.today = today;
        self
    }

    /// The columns per indent stop used for indent guides: set with
    /// [`Projection::with_indent_width`] or detected from the buffer's
    /// first lines ([`DEFAULT_INDENT_WIDTH`] without a clear signal).
    #[must_use]
    pub fn indent_width(&self) -> usize {
        *self.indent_width.get_or_init(|| match self.source.text() {
            Some(t) if self.indent_guides => detect_indent_width(t),
            _ => DEFAULT_INDENT_WIDTH,
        })
    }

    /// `(first_line, last_line, guide)` of the indent block holding the
    /// primary caret, for Code and raw projections.
    #[must_use]
    pub fn active_indent_scope(&self) -> Option<(usize, usize, u8)> {
        *self.active_scope.get_or_init(|| {
            let width = self.indent_width();
            match (self.source.text(), self.primary_line) {
                (Some(t), Some(line)) if self.indent_guides => active_scope(t, line, width),
                _ => None,
            }
        })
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

    /// Native source widgets can give code panes variable-height rows.
    #[must_use]
    pub const fn is_fixed_height(&self) -> bool {
        !matches!(
            self.mode,
            Mode::Markdown { rich: true } | Mode::Org { rich: true }
        ) && !matches!(self.plugin, Some(view) if !view.blocks.is_empty())
    }

    /// The prose analysis, for Markdown and Org projections. Org analyses
    /// use the same row kinds and faces as Markdown.
    #[must_use]
    pub fn markdown(&self) -> Option<&MarkdownAnalysis> {
        let p = self.markdown.as_ref()?;
        let text = self.source.text()?;
        Some(
            p.full
                .get_or_init(|| apply_touches(&p.parsed, text, &p.touches, p.options)),
        )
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
                let p = self.markdown.as_ref().expect("prose projection");
                let md = styled_line(
                    &p.parsed,
                    line,
                    &line_text,
                    &p.touches,
                    &p.touched_lines,
                    p.options,
                );
                let md_kind = md.kind;
                layers.extend(md.runs.iter().map(|&r| Layer::from_run(r, TIER_INLINE)));
                conceal = md.conceal;
                font_scale = md.font_scale;
                content_start = md.content_start;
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
        if let Some(spans) = self.plugin.and_then(|v| v.highlights.get(&line)) {
            layers.extend(spans.iter().filter_map(|&(s, e, face)| {
                line_text
                    .get(s..e)
                    .map(|_| Layer::face(s, e, TIER_INLINE, face))
            }));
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

        let indent_levels = if self.indent_guides {
            resolved_level(text, line, self.indent_width())
        } else {
            0
        };
        let active_indent_level = self
            .active_indent_scope()
            .filter(|&(s, e, g)| (s..=e).contains(&line) && indent_levels > g)
            .map(|(_, _, g)| g);
        let bracket_marks = match self.bracket_pair {
            Some((open, close)) if !matches!(self.mode, Mode::Generated) => {
                let map = LineDisplayMap::new(line_text.len(), &conceal);
                [open, close]
                    .into_iter()
                    .filter(|&p| (ls..le).contains(&p))
                    .map(|p| p - ls)
                    .filter(|&p| !map.is_hidden(p))
                    .map(|p| p..p + 1)
                    .collect()
            }
            _ => Vec::new(),
        };
        let compact_blank = self.compact_lines.get(line).copied().unwrap_or(false);
        let badges = if matches!(self.mode, Mode::Org { rich: true })
            && carets.is_empty()
            && selections.is_empty()
            && !matches!(kind, RowKind::MarkdownCodeLine | RowKind::MarkdownCodeFence)
        {
            org_line_badges(&line_text, self.today)
        } else {
            Vec::new()
        };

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
            indent_levels,
            active_indent_level,
            bracket_marks,
            compact_blank,
            badges,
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
            gutter,
            ..RowSpec::default()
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
                if self.compact_lines.get(line).copied().unwrap_or(false) {
                    return line_height_px * COMPACT_BLANK_SCALE;
                }
                let scale = self
                    .markdown
                    .as_ref()
                    .map_or(1.0, |m| line_scale(&m.parsed, line, m.options));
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
        ..RowSpec::default()
    }
}

// ----- indent guides --------------------------------------------------------

/// Leading-whitespace columns of `line` (a tab advances to the next stop),
/// or `None` for a blank line.
fn indent_cols(line: &str, width: usize) -> Option<usize> {
    let mut cols = 0;
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols = (cols / width + 1) * width,
            c if c.is_whitespace() => {}
            _ => return Some(cols),
        }
    }
    None
}

fn line_level(text: &DocumentText, line: usize, width: usize) -> Option<u8> {
    let cols = indent_cols(&text.line_text_without_newline(LineIdx(line)), width)?;
    Some(u8::try_from(cols / width).map_or(MAX_INDENT_LEVELS, |l| l.min(MAX_INDENT_LEVELS)))
}

/// A line's guide count; blank lines take the smaller level of their
/// nearest non-blank neighbours (0 when one side has none nearby).
fn resolved_level(text: &DocumentText, line: usize, width: usize) -> u8 {
    if let Some(level) = line_level(text, line, width) {
        return level;
    }
    let count = text.line_count();
    let up = (line.saturating_sub(BLANK_SCAN_LINES)..line)
        .rev()
        .find_map(|l| line_level(text, l, width));
    let down =
        (line + 1..count.min(line + 1 + BLANK_SCAN_LINES)).find_map(|l| line_level(text, l, width));
    up.zip(down).map_or(0, |(a, b)| a.min(b))
}

/// The most common positive indent step between consecutive non-blank,
/// space-indented lines among the first lines of `text`.
fn detect_indent_width(text: &DocumentText) -> usize {
    let mut counts = [0usize; 9];
    let mut prev: Option<usize> = None;
    for line in 0..text.line_count().min(INDENT_SAMPLE_LINES) {
        let s = text.line_text_without_newline(LineIdx(line));
        let lead = &s[..s.len() - s.trim_start().len()];
        if s.trim().is_empty() {
            continue;
        }
        if lead.contains('\t') {
            prev = None;
            continue;
        }
        let n = lead.len();
        if let Some(p) = prev
            && n > p
            && n - p >= 2
            && n - p <= 8
        {
            counts[n - p] += 1;
        }
        prev = Some(n);
    }
    counts
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c > 0)
        .max_by_key(|&(w, &c)| (c, std::cmp::Reverse(w)))
        .map_or(DEFAULT_INDENT_WIDTH, |(w, _)| w)
}

/// The block that contains `caret_line`: `(first, last, guide)`. A caret on
/// a line that opens a deeper block (`fn main() {`) selects that block's
/// body; otherwise the caret's own block, one guide left of its text.
fn active_scope(
    text: &DocumentText,
    caret_line: usize,
    width: usize,
) -> Option<(usize, usize, u8)> {
    let count = text.line_count();
    let caret_level = resolved_level(text, caret_line, width);
    let caret_blank = line_level(text, caret_line, width).is_none();
    let next_level = (caret_line + 1..count.min(caret_line + 1 + SCOPE_SCAN_LINES))
        .find_map(|l| line_level(text, l, width));
    let (guide, seed) = match next_level {
        Some(n) if !caret_blank && n > caret_level && caret_line + 1 < count => {
            (caret_level, caret_line + 1)
        }
        _ if caret_level > 0 => (caret_level - 1, caret_line),
        _ => return None,
    };
    let inside = |l: usize| line_level(text, l, width).is_none_or(|lv| lv > guide);
    let lo = seed.saturating_sub(SCOPE_SCAN_LINES);
    let hi = count.saturating_sub(1).min(seed + SCOPE_SCAN_LINES);
    let mut start = seed;
    while start > lo && inside(start - 1) {
        start -= 1;
    }
    let mut end = seed;
    while end < hi && inside(end + 1) {
        end += 1;
    }
    while start < end && line_level(text, start, width).is_none() {
        start += 1;
    }
    while end > start && line_level(text, end, width).is_none() {
        end -= 1;
    }
    Some((start, end, guide.min(MAX_INDENT_LEVELS - 1)))
}

// ----- rich prose rhythm ----------------------------------------------------

/// Marks blank prose lines that directly follow another blank prose line,
/// except lines a caret or selection touches.
fn compact_blank_lines(
    text: &DocumentText,
    md: &Prose,
    carets: &[(usize, bool)],
    selections: &[(usize, usize, bool)],
) -> Vec<bool> {
    let mut out = md.parsed.compact_lines.to_vec();
    for &(p, _) in carets {
        if let Some(slot) = out.get_mut(text.byte_to_line(ByteOffset(p)).0) {
            *slot = false;
        }
    }
    for &(s, e, _) in selections {
        let first = text.byte_to_line(ByteOffset(s)).0;
        let last = text.byte_to_line(ByteOffset(e)).0;
        for slot in out.iter_mut().take(last + 1).skip(first) {
            *slot = false;
        }
    }
    out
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
    fn plugin_rows_reveal_selections_ignore_stale_data_and_preserve_byte_boundaries() {
        let src = "école\none\ntwo\nend";
        let buf = text_buffer(src);
        let BufferKind::Text(ref doc) = buf else {
            unreachable!()
        };
        let mut deco = BufferDecorations {
            plugin: Some(PluginProjection {
                revision: doc.revision(),
                blocks: vec![
                    IslandKind::PluginBlock {
                        plugin: "p".into(),
                        id: "a".into(),
                        start_line: 1,
                        end_line: 2,
                    },
                    IslandKind::PluginBlock {
                        plugin: "p".into(),
                        id: "b".into(),
                        start_line: 3,
                        end_line: 3,
                    },
                ],
                highlights: BTreeMap::from([(
                    0,
                    vec![(1, 3, DisplayFace::Keyword), (2, 6, DisplayFace::Function)],
                )]),
            }),
            ..Default::default()
        };
        let select = |a, b| SelectionRange::new(ByteOffset(a), ByteOffset(b));
        let code = ProjectionKind::Code;
        let p = Projection::new(&buf, code, &caret(0), &[], &deco, None);
        assert_eq!(p.row_count(), 3);
        assert_eq!(p.source_line_to_row(2), 1);
        assert_eq!(p.row_to_source_line(2), 3);
        assert!(p.row_spec(1).is_island());
        assert!(p.row_spec(2).is_island());
        let title = p.row_spec(0);
        assert!(title.runs.iter().any(|r| r.face == DisplayFace::Function));
        assert!(title.runs.iter().all(|r| r.face != DisplayFace::Keyword));
        let multi =
            SelectionSet::from_ranges(vec![select(0, 0), select(src.len(), src.len())], 0).unwrap();
        let p = Projection::new(&buf, code, &multi, &[], &deco, None);
        assert!(p.row_spec(1).is_island());
        assert_eq!(p.row_spec(2).text, "end");
        let spanning = SelectionSet::from_range(select(0, src.len()));
        let p = Projection::new(&buf, code, &spanning, &[], &deco, None);
        assert_eq!(p.row_count(), 4);
        assert_eq!(p.row_spec(2).text, "two");
        let raw = Projection::new(&buf, ProjectionKind::RawSource, &caret(0), &[], &deco, None);
        assert!(raw.is_fixed_height());
        assert_eq!(raw.row_count(), 4);
        deco.plugin.as_mut().unwrap().revision.0 += 1;
        let stale = Projection::new(&buf, code, &caret(0), &[], &deco, None);
        assert_eq!(stale.row_count(), 4);
        assert!(!stale.row_spec(3).is_island());
        assert!(
            stale
                .row_spec(0)
                .runs
                .iter()
                .all(|r| r.face != DisplayFace::Function)
        );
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
    fn custom_table_chart_wins_an_exact_tie_but_reveals_markdown_at_the_caret() {
        let src = "intro\n\n| x | y |\n|---|---|\n| a | 1 |\n";
        let buf = text_buffer(src);
        let BufferKind::Text(ref doc) = buf else {
            unreachable!()
        };
        let deco = BufferDecorations {
            plugin: Some(PluginProjection {
                revision: doc.revision(),
                blocks: vec![IslandKind::PluginBlock {
                    plugin: "chart".into(),
                    id: "data".into(),
                    start_line: 2,
                    end_line: 4,
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let rich = ProjectionKind::MarkdownRich;
        let outside = Projection::new(&buf, rich, &caret(0), &[], &deco, None);
        assert!(matches!(
            outside.islands(),
            [IslandKind::PluginBlock { .. }]
        ));
        let inside = Projection::new(&buf, rich, &caret(line_start(src, 4)), &[], &deco, None);
        assert!(inside.islands().is_empty());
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
            let _ = cached.rows(0..3).count();
            assert!(
                cached.markdown.as_ref().unwrap().full.get().is_none(),
                "viewport projection stays lazy"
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

        // On a busy machine any run can be slow, but not all of them.
        let fastest = |work: &dyn Fn()| {
            let time = |_| {
                let t = Instant::now();
                work();
                t.elapsed()
            };
            (0..5).map(time).min().unwrap()
        };
        let new = || Projection::new(&buf, ProjectionKind::Code, &sels, &[], &deco, None);
        let build = fastest(&|| drop(new()));
        let p = new();
        assert_eq!(p.row_count(), 100_001);
        assert!(
            build < Duration::from_millis(5),
            "construction took {build:?}"
        );

        let read = |rows: &mut dyn Iterator<Item = usize>| {
            let bytes: usize = rows.map(|r| p.row_spec(r).text.len()).sum();
            assert!(bytes > 1000);
        };
        let random = fastest(&|| read(&mut (0..1000).map(|i| (i * 7919) % 100_001)));
        let tail = fastest(&|| read(&mut (99_000..100_000)));
        // Building all 100K rows up front would take far longer than this.
        let limit = Duration::from_millis(if cfg!(debug_assertions) { 250 } else { 10 });
        assert!(random < limit, "1000 random row specs took {random:?}");
        assert!(tail < limit, "1000 tail row specs took {tail:?}");
        assert_eq!(p.row_spec(99_999).text, "let value_99999 = compute(99999);");
        assert_eq!(p.row_spec(99_999).runs[0].face, DisplayFace::Keyword);
    }

    fn org_buffer(src: &str) -> BufferKind {
        let mut doc = TextDocument::new(DocumentText::from(src));
        doc.set_language(LanguageId::Org);
        BufferKind::Text(doc)
    }

    fn markdown_buffer(src: &str) -> BufferKind {
        let mut doc = TextDocument::new(DocumentText::from(src));
        doc.set_language(LanguageId::Markdown);
        BufferKind::Text(doc)
    }

    #[test]
    fn indent_guides_follow_blocks_and_the_caret_scope() {
        let src = "fn main() {\n    if x {\n        a();\n\n        b();\n    }\n    c();\n}\n";
        let buf = text_buffer(src);
        let deco = BufferDecorations::default();
        let levels = |p: &Projection<'_>| -> Vec<u8> {
            (0..p.row_count())
                .map(|r| p.row_spec(r).indent_levels)
                .collect()
        };
        let active = |p: &Projection<'_>| -> Vec<Option<u8>> {
            (0..p.row_count())
                .map(|r| p.row_spec(r).active_indent_level)
                .collect()
        };

        let on_a = caret(line_start(src, 2) + 8);
        let p = Projection::new(&buf, ProjectionKind::Code, &on_a, &[], &deco, None);
        assert_eq!(p.indent_width(), 4);
        assert_eq!(
            levels(&p),
            vec![0, 1, 2, 2, 2, 1, 1, 0, 0],
            "blank line inherits"
        );
        assert_eq!(p.active_indent_scope(), Some((2, 4, 1)));
        assert_eq!(
            active(&p),
            vec![
                None,
                None,
                Some(1),
                Some(1),
                Some(1),
                None,
                None,
                None,
                None
            ]
        );

        // On a line that opens a block, the block's body is active.
        let on_if = caret(line_start(src, 1) + 4);
        let p = Projection::new(&buf, ProjectionKind::Code, &on_if, &[], &deco, None);
        assert_eq!(p.active_indent_scope(), Some((2, 4, 1)));
        let on_fn = caret(0);
        let p = Projection::new(&buf, ProjectionKind::Code, &on_fn, &[], &deco, None);
        assert_eq!(p.active_indent_scope(), Some((1, 6, 0)));
        assert_eq!(p.row_spec(6).active_indent_level, Some(0));
        assert_eq!(p.row_spec(7).active_indent_level, None);

        // Rich prose has no guides.
        let md = markdown_buffer("- a\n    - b\n");
        let p = Projection::new(
            &md,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
        );
        assert_eq!(p.row_spec(1).indent_levels, 0);
    }

    #[test]
    fn indent_width_detects_two_spaces_and_counts_tabs_as_stops() {
        let deco = BufferDecorations::default();
        let two = text_buffer("a:\n  b:\n    c\n  d\n");
        let p = Projection::new(&two, ProjectionKind::Code, &caret(0), &[], &deco, None);
        assert_eq!(p.indent_width(), 2);
        let levels: Vec<u8> = p.rows(0..4).map(|r| r.indent_levels).collect();
        assert_eq!(levels, vec![0, 1, 2, 1]);

        let tabs = text_buffer("x\n\ty\n\t\tz\n");
        let p = Projection::new(&tabs, ProjectionKind::Code, &caret(0), &[], &deco, None);
        let levels: Vec<u8> = p.rows(0..3).map(|r| r.indent_levels).collect();
        assert_eq!(levels, vec![0, 1, 2]);

        let deep = text_buffer(&format!("{}x\n", " ".repeat(200)));
        let p = Projection::new(&deep, ProjectionKind::Code, &caret(0), &[], &deco, None)
            .with_indent_width(4);
        assert_eq!(p.row_spec(0).indent_levels, MAX_INDENT_LEVELS);
    }

    #[test]
    fn bracket_marks_cover_the_pair_at_the_caret() {
        let deco = BufferDecorations::default();
        let src = "call(a, [b])\nx\n";
        let buf = text_buffer(src);
        let marks = |sel: &SelectionSet| {
            Projection::new(&buf, ProjectionKind::Code, sel, &[], &deco, None)
                .row_spec(0)
                .bracket_marks
        };
        assert_eq!(marks(&caret(4)), vec![4..5, 11..12]);
        assert_eq!(marks(&caret(8)), vec![8..9, 10..11], "nested pair");
        assert!(marks(&caret(1)).is_empty());

        // A pair across lines marks each row; an unmatched bracket marks none.
        let multi = "f {\n  x\n}";
        let buf = text_buffer(multi);
        let p = Projection::new(&buf, ProjectionKind::Code, &caret(2), &[], &deco, None);
        assert_eq!(p.row_spec(0).bracket_marks, vec![2..3]);
        assert!(p.row_spec(1).bracket_marks.is_empty());
        assert_eq!(p.row_spec(2).bracket_marks, vec![0..1]);
        let open = text_buffer("f (\n");
        let p = Projection::new(&open, ProjectionKind::Code, &caret(2), &[], &deco, None);
        assert!(p.row_spec(0).bracket_marks.is_empty());

        // Insert mode: a bar caret right after the closing bracket.
        let buf = text_buffer(src);
        let opts = ProjectionOptions {
            insert_mode: true,
            ..ProjectionOptions::default()
        };
        let p = Projection::with_options(
            &buf,
            ProjectionKind::Code,
            &caret(12),
            &[],
            &deco,
            None,
            opts,
        );
        assert_eq!(p.row_spec(0).bracket_marks, vec![4..5, 11..12]);
    }

    #[test]
    fn rich_prose_compacts_blank_runs_but_keeps_mapping_and_the_caret_row() {
        let src = "# T\n\n\n\npara\n\n\nend";
        let buf = markdown_buffer(src);
        let deco = BufferDecorations::default();
        let p = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(src.len()),
            &[],
            &deco,
            None,
        );
        assert_eq!(p.row_count(), 8, "no row disappears");
        let compact: Vec<bool> = p.rows(0..8).map(|r| r.compact_blank).collect();
        assert_eq!(
            compact,
            vec![false, false, true, true, false, false, true, false]
        );
        for row in 0..8 {
            assert_eq!(p.row_to_source_line(row), row);
            assert_eq!(p.source_line_to_row(row), row);
        }
        let h = p.estimated_row_height(2, 20.0);
        assert!((h - 20.0 * COMPACT_BLANK_SCALE).abs() < 1e-4, "{h}");
        assert!((p.estimated_row_height(1, 20.0) - 20.0).abs() < 1e-4);

        // A caret on a compact line keeps that row full height.
        let on_blank = caret(line_start(src, 3));
        let p = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &on_blank,
            &[],
            &deco,
            None,
        );
        assert!(p.row_spec(2).compact_blank);
        let r3 = p.row_spec(3);
        assert!(!r3.compact_blank && r3.is_active);
        assert_eq!(r3.carets.len(), 1);

        // Raw source and code never compact; code fences keep their blanks.
        let p = Projection::new(&buf, ProjectionKind::RawSource, &caret(0), &[], &deco, None);
        assert!(p.rows(0..8).all(|r| !r.compact_blank));
        let fence = "```\na\n\n\nb\n```\n";
        let buf = markdown_buffer(fence);
        let p = Projection::new(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
        );
        assert!(p.rows(0..p.row_count()).all(|r| !r.compact_blank));

        // Org rich follows the same rhythm.
        let org = "* A\n\n\n\nbody\n";
        let buf = org_buffer(org);
        let p = Projection::new(&buf, ProjectionKind::OrgRich, &caret(0), &[], &deco, None);
        let compact: Vec<bool> = p.rows(0..5).map(|r| r.compact_blank).collect();
        assert_eq!(compact, vec![false, false, true, true, false]);
    }

    #[test]
    fn org_rows_badge_dates_and_tags_unless_the_caret_is_on_them() {
        use crate::org::{CalendarDate, RelativeDay};
        use crate::scene::{BadgeKind, RowBadge};
        let src = "* TODO Ship :work:home:\nSCHEDULED: <2026-12-09 Wed 10:00>\nDEADLINE: <2026-12-07 Mon>\nCLOSED: [2026-12-08 Tue]\nnext <2026-12-12 Sat>\ntomorrow <2026-12-10 Thu>\n";
        let buf = org_buffer(src);
        let deco = BufferDecorations::default();
        let today = CalendarDate::new(2026, 12, 9).expect("date");
        let p = Projection::new(
            &buf,
            ProjectionKind::OrgRich,
            &caret(src.len()),
            &[],
            &deco,
            None,
        )
        .with_today(today);
        let date = |row: usize| match &p.row_spec(row).badges[..] {
            [
                RowBadge {
                    kind: BadgeKind::RelativeDate { label, .. },
                    range,
                },
            ] => (label.clone(), range.clone()),
            other => panic!("row {row}: {other:?}"),
        };
        let heading = p.row_spec(0);
        assert_eq!(
            heading.badges,
            vec![
                RowBadge {
                    range: 12..17,
                    kind: BadgeKind::Tag {
                        name: "work".into()
                    }
                },
                RowBadge {
                    range: 17..23,
                    kind: BadgeKind::Tag {
                        name: "home".into()
                    }
                },
            ]
        );
        assert!(heading.conceal.iter().all(|c| c.end <= 12), "raw tags stay");
        assert_eq!(date(1), ("Today 10:00".to_owned(), 11..33));
        assert_eq!(date(2).0, "2 days overdue");
        assert_eq!(date(3).0, "Yesterday");
        assert_eq!(date(4).0, "in 3 days");
        assert_eq!(date(5).0, "Tomorrow");
        assert!(matches!(
            p.row_spec(2).badges[0].kind,
            BadgeKind::RelativeDate {
                relative: RelativeDay::Overdue(2),
                active: true,
                ..
            }
        ));

        // The caret's line shows raw source.
        let on_scheduled = caret(line_start(src, 1) + 2);
        let p = Projection::new(
            &buf,
            ProjectionKind::OrgRich,
            &on_scheduled,
            &[],
            &deco,
            None,
        )
        .with_today(today);
        assert!(p.row_spec(1).badges.is_empty());
        assert_eq!(p.row_spec(2).badges.len(), 1);
        // Raw Org source never badges.
        let p = Projection::new(
            &buf,
            ProjectionKind::RawSource,
            &caret(src.len()),
            &[],
            &deco,
            None,
        );
        assert!(p.row_spec(1).badges.is_empty());
    }

    #[test]
    fn code_embed_projection_collapses_and_reveals_on_caret_or_selection() {
        let src = "intro\n![[src/lib.rs#add_one]]\nafter\n";
        let mut doc = TextDocument::new(DocumentText::from(src));
        doc.set_language(LanguageId::Markdown);
        let buf = BufferKind::Text(doc);
        let deco = BufferDecorations::default();
        let parsed = crate::markdown::parse_markdown_document(buf.text().expect("text"));

        // Untouched in rich Markdown: collapses to CodeEmbed island.
        let away = Projection::with_parsed_markdown(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(0),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        assert_eq!(away.row_count(), 4);
        let embed = away.row_spec(1);
        assert_eq!(
            embed.kind,
            RowKind::Island(IslandKind::CodeEmbed {
                path: "src/lib.rs".into(),
                symbol: "add_one".into(),
                start_line: 1,
                end_line: 1,
            })
        );
        assert_eq!(embed.source_line, 1);
        assert_eq!(embed.source_byte_start, line_start(src, 1));
        assert_eq!(
            embed.source_byte_end,
            line_start(src, 1) + "![[src/lib.rs#add_one]]".len()
        );
        assert_eq!(away.source_line_to_row(1), 1);
        assert_eq!(away.row_to_source_line(1), 1);
        let heights = away.height_index(20.0);
        assert!(heights.height(1) > 20.0);

        // Caret on embed line: reveals original raw text.
        let on_embed = Projection::with_parsed_markdown(
            &buf,
            ProjectionKind::MarkdownRich,
            &caret(line_start(src, 1) + 5),
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        let raw_row = on_embed.row_spec(1);
        assert_eq!(raw_row.kind, RowKind::MarkdownParagraph);
        assert_eq!(raw_row.text, "![[src/lib.rs#add_one]]");
        assert!(raw_row.conceal.is_empty());
        assert_eq!(raw_row.visible_text(), "![[src/lib.rs#add_one]]");
        assert!(raw_row.is_active);

        // Selection spanning across the embed line (caret on line 2): reveals raw text.
        let spanning = SelectionSet::from_range(SelectionRange::new(
            ByteOffset(0),
            ByteOffset(line_start(src, 2) + 3),
        ));
        let selected = Projection::with_parsed_markdown(
            &buf,
            ProjectionKind::MarkdownRich,
            &spanning,
            &[],
            &deco,
            None,
            ProjectionOptions::default(),
            &parsed,
        );
        let sel_row = selected.row_spec(1);
        assert_eq!(sel_row.kind, RowKind::MarkdownParagraph);
        assert!(sel_row.conceal.is_empty());
        assert_eq!(sel_row.visible_text(), "![[src/lib.rs#add_one]]");

        // RawSource, Code, and OrgRich never collapse code embeds.
        for kind in [ProjectionKind::RawSource, ProjectionKind::Code] {
            let p = Projection::new(&buf, kind, &caret(0), &[], &deco, None);
            assert!(!p.row_spec(1).is_island(), "{kind:?}");
            assert_eq!(p.row_spec(1).visible_text(), "![[src/lib.rs#add_one]]");
        }
        let mut org_doc = TextDocument::new(DocumentText::from(src));
        org_doc.set_language(LanguageId::Org);
        let org_buf = BufferKind::Text(org_doc);
        let org = Projection::new(
            &org_buf,
            ProjectionKind::OrgRich,
            &caret(0),
            &[],
            &deco,
            None,
        );
        assert!(!org.row_spec(1).is_island());
    }
}
