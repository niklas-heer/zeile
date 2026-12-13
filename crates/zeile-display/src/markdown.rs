//! Focal-style live Markdown analysis over [`DocumentText`].
//!
//! The analyzer parses the source with `pulldown-cmark` and maps every block
//! and inline element back onto source lines. It produces, per line, a
//! [`RowKind`], styled runs, and conceal ranges for syntax markers. Markers on
//! lines touched by a caret or selection (or inside a touched span) are
//! revealed in [`DisplayFace::SyntaxDim`] instead of concealed. Mermaid blocks
//! and GFM tables that no caret touches become source-backed islands.
//!
//! Analysis runs in two stages. [`parse_markdown_document`] runs
//! `pulldown-cmark` once and keeps everything that does not depend on carets
//! or options as a [`ParsedMarkdown`]; hosts cache it per `(BufferId,
//! Revision)`. [`analyze_parsed_markdown`] then applies carets and options,
//! which is cheap enough to run every frame. [`analyze_markdown`] does both.
//!
//! Obsidian-style `[[wikilinks]]` (with optional `|alias`) and inline
//! `#tags` are recognized on top of CommonMark: wikilinks conceal their
//! brackets and target, and tags take [`DisplayFace::Tag`].

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::sync::Arc;
use zeile_core::{ByteOffset, DocumentText, LineIdx};

use crate::links::{code_embed_in_line, tags_in_line, wikilinks_in_line};
use crate::runs::{Layer, TIER_BLOCK, TIER_INLINE, TIER_MARKER, TIER_SYNTAX, flatten};
use crate::scene::{
    ConcealRange, DisplayFace, IslandKind, RowKind, StyledRun, UnderlineKind, normalize_conceal,
};

/// What the analyzer may hide or collapse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MarkdownOptions {
    /// Conceal syntax markers on untouched lines and spans.
    pub conceal: bool,
    /// Collapse untouched Mermaid blocks, tables, and standalone code embeds
    /// into islands.
    pub islands: bool,
    /// Also collapse other untouched fenced code blocks into islands.
    pub code_block_islands: bool,
    /// Keep a linked function visible after following it into another pane.
    pub inactive_embeds: bool,
    /// Scale heading rows (H1 1.9, H2 1.45, H3 1.2).
    pub scale_headings: bool,
}

impl MarkdownOptions {
    /// Live rich Markdown: conceal, islands, and scaled headings.
    pub const RICH: Self = Self {
        conceal: true,
        islands: true,
        code_block_islands: false,
        inactive_embeds: false,
        scale_headings: true,
    };

    /// Raw source: faces only, every marker visible, no islands.
    pub const RAW: Self = Self {
        conceal: false,
        islands: false,
        code_block_islands: false,
        inactive_embeds: false,
        scale_headings: false,
    };
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self::RICH
    }
}

/// A region a caret or selection touches: the closed byte interval
/// `[start, end]` in absolute document offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Touch {
    pub start: usize,
    pub end: usize,
}

impl Touch {
    /// A caret at `offset`.
    #[must_use]
    pub const fn point(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    /// A selection covering the half-open range `start..end`.
    #[must_use]
    pub fn range(start: usize, end: usize) -> Self {
        let (a, b) = (start.min(end), start.max(end));
        Self {
            start: a,
            end: if b > a { b - 1 } else { a },
        }
    }

    /// True when the touch meets the closed interval `[a, b]`.
    #[must_use]
    pub const fn hits(&self, a: usize, b: usize) -> bool {
        self.start <= b && self.end >= a
    }
}

/// The analysis of one source line.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownLine {
    pub kind: RowKind,
    /// Line-local, sorted, non-overlapping runs.
    pub runs: Vec<StyledRun>,
    /// Line-local, normalized conceal ranges.
    pub conceal: Vec<ConcealRange>,
    pub font_scale: f32,
    /// Line-local byte where the content starts after block markers and
    /// indentation; wrapped continuation rows indent to it.
    pub content_start: usize,
}

/// The analysis of a whole Markdown document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MarkdownAnalysis {
    /// One entry per [`DocumentText`] line.
    pub lines: Vec<MarkdownLine>,
    /// Collapsed islands, sorted by start line and non-overlapping.
    pub islands: Vec<IslandKind>,
}

/// The font scale for a heading level.
#[must_use]
pub const fn heading_scale(level: u8) -> f32 {
    match level {
        1 => 1.9,
        2 => 1.45,
        3 => 1.2,
        4 => 1.1,
        _ => 1.0,
    }
}

pub(crate) const PRIO_PARAGRAPH: u8 = 0;
pub(crate) const PRIO_QUOTE: u8 = 1;
pub(crate) const PRIO_BULLET: u8 = 2;
pub(crate) const PRIO_TASK: u8 = 3;
pub(crate) const PRIO_HEADING: u8 = 4;
pub(crate) const PRIO_TABLE: u8 = 5;
pub(crate) const PRIO_CODE_LINE: u8 = 6;
pub(crate) const PRIO_CODE_FENCE: u8 = 7;

/// A fenced code block, table, or standalone code embed that may collapse into
/// an island.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MarkdownBlock {
    pub kind: MarkdownBlockKind,
    /// First source line (inclusive).
    pub start_line: usize,
    /// Last source line (inclusive).
    pub end_line: usize,
}

/// The kind of a [`MarkdownBlock`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MarkdownBlockKind {
    /// A fenced block whose info string is `mermaid`.
    Mermaid { source: String },
    /// Any other fenced code block.
    FencedCode { lang: String, source: String },
    /// A GFM table.
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// A standalone live code embed (`![[path/to/file.rs#symbol]]`).
    CodeEmbed { path: String, symbol: String },
}

/// The caret-independent result of parsing a Markdown document: per-line
/// kinds, faces, concealable markers, heading scales, and block candidates.
///
/// Build it once per buffer revision with [`parse_markdown_document`] and
/// pass it to [`analyze_parsed_markdown`], [`markdown_row_estimates`], or
/// [`crate::Projection::with_parsed_markdown`] as carets move.
#[derive(Debug, Clone, Default)]
pub struct ParsedMarkdown {
    source_len: usize,
    // A projection shares the immutable parse, even when the caller's cache
    // handle goes out of scope before the first row is requested.
    starts: Arc<[usize]>,
    lines: Arc<[LineAcc]>,
    blocks: Arc<[MarkdownBlock]>,
    pub(crate) compact_lines: Arc<[bool]>,
}

impl ParsedMarkdown {
    /// Number of source lines.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Byte length of the parsed source.
    #[must_use]
    pub const fn source_len(&self) -> usize {
        self.source_len
    }

    /// True when this parse plausibly belongs to `text` (same length and line
    /// count). Callers should still key their cache by buffer revision.
    #[must_use]
    pub fn matches(&self, text: &DocumentText) -> bool {
        self.source_len == text.len_bytes() && self.lines.len() == text.line_count()
    }

    /// Fenced code blocks, tables, and standalone code embeds, in source order.
    #[must_use]
    pub fn blocks(&self) -> &[MarkdownBlock] {
        &self.blocks
    }

    /// The row kind of `line`, before carets are applied.
    #[must_use]
    pub fn line_kind(&self, line: usize) -> Option<&RowKind> {
        self.lines.get(line).map(|l| &l.kind)
    }

    /// The heading level of `line`, if it is a heading line.
    #[must_use]
    pub fn heading_level(&self, line: usize) -> Option<u8> {
        match self.line_kind(line)? {
            RowKind::MarkdownHeading(level) => Some(*level),
            _ => None,
        }
    }

    /// The font scale of `line` with heading scaling on.
    #[must_use]
    pub fn font_scale(&self, line: usize) -> f32 {
        self.lines.get(line).map_or(1.0, |l| l.font_scale)
    }

    fn line_of(&self, abs: usize) -> usize {
        self.starts.partition_point(|&s| s <= abs).saturating_sub(1)
    }

    /// One flag per line: whether any touch meets it.
    pub(crate) fn touched_lines(&self, touches: &[Touch]) -> Vec<bool> {
        let mut touched = vec![false; self.lines.len()];
        for t in touches {
            let (a, b) = (self.line_of(t.start), self.line_of(t.end));
            for flag in touched.iter_mut().take(b + 1).skip(a) {
                *flag = true;
            }
        }
        touched
    }

    /// The islands for these touches and options, sorted and non-overlapping.
    pub(crate) fn islands(
        &self,
        touched_lines: &[bool],
        options: MarkdownOptions,
    ) -> Vec<IslandKind> {
        if !options.islands {
            return Vec::new();
        }
        let mut islands: Vec<IslandKind> = self
            .blocks
            .iter()
            .filter(|b| {
                (options.inactive_embeds && matches!(b.kind, MarkdownBlockKind::CodeEmbed { .. }))
                    || !touched_lines
                        .get(b.start_line..=b.end_line)
                        .is_some_and(|ls| ls.iter().any(|&t| t))
            })
            .filter_map(|b| {
                let (start_line, end_line) = (b.start_line, b.end_line);
                match &b.kind {
                    MarkdownBlockKind::Mermaid { source } => Some(IslandKind::Mermaid {
                        source: source.clone(),
                        start_line,
                        end_line,
                    }),
                    MarkdownBlockKind::FencedCode { lang, source } => {
                        options.code_block_islands.then(|| IslandKind::CodeBlock {
                            lang: lang.clone(),
                            source: source.clone(),
                            start_line,
                            end_line,
                        })
                    }
                    MarkdownBlockKind::Table { headers, rows } => Some(IslandKind::Table {
                        headers: headers.clone(),
                        rows: rows.clone(),
                        start_line,
                        end_line,
                    }),
                    MarkdownBlockKind::CodeEmbed { path, symbol } => Some(IslandKind::CodeEmbed {
                        path: path.clone(),
                        symbol: symbol.clone(),
                        start_line,
                        end_line,
                    }),
                }
            })
            .collect();
        islands.sort_by_key(|k| k.line_range().0);
        let mut kept: Vec<IslandKind> = Vec::with_capacity(islands.len());
        for island in islands {
            let overlaps = kept
                .last()
                .is_some_and(|prev| island.line_range().0 <= prev.line_range().1);
            if !overlaps {
                kept.push(island);
            }
        }
        kept
    }
}

/// An estimated height for a collapsed island row.
pub(crate) fn island_height(island: &IslandKind, line_height_px: f32) -> f32 {
    match island {
        IslandKind::Mermaid { .. } => line_height_px * 12.0,
        IslandKind::Table { rows, .. } => line_height_px * 1.4 * (rows.len() + 1) as f32,
        IslandKind::CodeBlock { source, .. } => {
            line_height_px * source.lines().count().max(1) as f32
        }
        IslandKind::CodeEmbed { .. } => line_height_px * 8.0,
        IslandKind::PluginBlock { .. } => line_height_px * 5.0,
        IslandKind::FoldPlaceholder { .. } => line_height_px,
    }
}

#[derive(Debug, Clone, Copy)]
struct Marker {
    start: usize,
    end: usize,
    /// Absolute closed interval whose touch reveals the marker.
    span: (usize, usize),
}

#[derive(Debug, Clone)]
struct LineAcc {
    kind: RowKind,
    prio: u8,
    layers: Vec<Layer>,
    markers: Vec<Marker>,
    font_scale: f32,
    content_start: Option<usize>,
}

impl Default for LineAcc {
    fn default() -> Self {
        Self {
            kind: RowKind::MarkdownParagraph,
            prio: PRIO_PARAGRAPH,
            layers: Vec::new(),
            markers: Vec::new(),
            font_scale: 1.0,
            content_start: None,
        }
    }
}

struct LinkCtx {
    start: usize,
    end: usize,
    text_lo: Option<usize>,
    text_hi: usize,
}

struct CodeCtx {
    start: usize,
    end: usize,
    lang: String,
    fenced: bool,
    source: String,
}

#[derive(Default)]
struct TableCtx {
    start: usize,
    end: usize,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Option<String>,
}

/// The parse stage: records faces, markers, and block candidates without
/// looking at carets or options. Shared by the Markdown and Org parsers.
pub(crate) struct Analyzer<'s> {
    pub(crate) src: &'s str,
    pub(crate) starts: Vec<usize>,
    pub(crate) ends: Vec<usize>,
    lines: Vec<LineAcc>,
    pub(crate) blocks: Vec<MarkdownBlock>,
    /// Absolute half-open ranges of inline code spans.
    code_spans: Vec<(usize, usize)>,
    /// Absolute half-open ranges (HTML blocks, links/images, multi-line
    /// inline spans) where standalone code embeds must not match.
    non_embed_spans: Vec<(usize, usize)>,
}

impl<'s> Analyzer<'s> {
    /// An analyzer over `src`, which must be the full text of `text`.
    pub(crate) fn new(src: &'s str, text: &DocumentText) -> Self {
        let line_count = text.line_count();
        let mut starts = Vec::with_capacity(line_count);
        let mut ends = Vec::with_capacity(line_count);
        for line in 0..line_count {
            starts.push(text.line_start_byte(LineIdx(line)).0);
            ends.push(text.line_end_byte(LineIdx(line)).0);
        }
        Self {
            src,
            starts,
            ends,
            lines: vec![LineAcc::default(); line_count],
            blocks: Vec::new(),
            code_spans: Vec::new(),
            non_embed_spans: Vec::new(),
        }
    }

    pub(crate) fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub(crate) fn set_font_scale(&mut self, line: usize, scale: f32) {
        self.lines[line].font_scale = scale;
    }

    fn line_of(&self, abs: usize) -> usize {
        self.starts.partition_point(|&s| s <= abs).saturating_sub(1)
    }

    /// Inclusive line range of an absolute half-open byte range.
    fn line_span(&self, start: usize, end: usize) -> (usize, usize) {
        let first = self.line_of(start);
        let last = self.line_of(end.saturating_sub(1).max(start));
        (first, last.max(first))
    }

    pub(crate) fn line_text(&self, line: usize) -> &'s str {
        let src: &'s str = self.src;
        &src[self.starts[line]..self.ends[line]]
    }

    pub(crate) fn set_kind(&mut self, line: usize, kind: RowKind, prio: u8) {
        let acc = &mut self.lines[line];
        if prio >= acc.prio {
            acc.kind = kind;
            acc.prio = prio;
        }
    }

    /// Adds a face over an absolute range, split across lines.
    pub(crate) fn layer(&mut self, start: usize, end: usize, tier: u8, face: DisplayFace) {
        self.layer_with(start, end, tier, face, None);
    }

    pub(crate) fn layer_with(
        &mut self,
        start: usize,
        end: usize,
        tier: u8,
        face: DisplayFace,
        underline: Option<UnderlineKind>,
    ) {
        if start >= end {
            return;
        }
        let (first, last) = self.line_span(start, end);
        for line in first..=last {
            let (ls, le) = (self.starts[line], self.ends[line]);
            let (a, b) = (start.max(ls), end.min(le));
            if a < b {
                self.lines[line].layers.push(Layer {
                    underline,
                    ..Layer::face(a - ls, b - ls, tier, face)
                });
            }
        }
    }

    /// Adds a concealable marker over an absolute range.
    pub(crate) fn marker(&mut self, start: usize, end: usize, span: (usize, usize)) {
        if start >= end {
            return;
        }
        let (first, last) = self.line_span(start, end);
        for line in first..=last {
            let (ls, le) = (self.starts[line], self.ends[line]);
            let (a, b) = (start.max(ls), end.min(le));
            if a < b {
                self.lines[line].markers.push(Marker {
                    start: a - ls,
                    end: b - ls,
                    span,
                });
            }
        }
    }

    pub(crate) fn set_content_start(&mut self, line: usize, local: usize) {
        let acc = &mut self.lines[line];
        acc.content_start = Some(acc.content_start.map_or(local, |c| c.max(local)));
    }

    fn heading(&mut self, level: u8, start: usize, end: usize) {
        let (first, last) = self.line_span(start, end);
        // Scaling is undone in the analysis stage when the options turn it off.
        let scale = heading_scale(level);
        let face = DisplayFace::heading(level);
        // Block ranges include the trailing line break; reveal only on the
        // heading's own lines.
        let span = (self.starts[first], self.ends[last]);
        for line in first..=last {
            self.set_kind(line, RowKind::MarkdownHeading(level), PRIO_HEADING);
            self.lines[line].font_scale = scale;
            let (ls, le) = (self.starts[line], self.ends[line]);
            self.layer(ls, le, TIER_BLOCK, face);
        }
        let text = self.line_text(first);
        let ls = self.starts[first];
        if let Some(marker_end) = atx_prefix(text) {
            self.marker(ls, ls + marker_end, span);
            self.set_content_start(first, marker_end);
            if let Some(closing) = atx_closing(text, marker_end) {
                self.marker(ls + closing, ls + text.len(), span);
            }
        } else if last > first && is_setext_underline(self.line_text(last)) {
            let (us, ue) = (self.starts[last], self.ends[last]);
            self.lines[last].font_scale = 1.0;
            self.marker(us, ue, span);
        }
    }

    fn block_quote(&mut self, depth: u8, start: usize, end: usize) {
        let (first, last) = self.line_span(start, end);
        for line in first..=last {
            self.set_kind(line, RowKind::MarkdownQuote { depth }, PRIO_QUOTE);
            let (ls, le) = (self.starts[line], self.ends[line]);
            self.layer(ls, le, TIER_BLOCK, DisplayFace::Quote);
            let prefix = quote_prefix(self.line_text(line));
            if prefix > 0 {
                self.marker(ls, ls + prefix, (ls, le));
                self.set_content_start(line, prefix);
            }
        }
    }

    fn item(&mut self, start: usize) {
        let line = self.line_of(start);
        let ls = self.starts[line];
        let local = start - ls;
        let rest = &self.line_text(line)[local..];
        let (glyph_len, marker_len) = list_marker(rest);
        self.set_kind(line, RowKind::MarkdownBullet, PRIO_BULLET);
        if glyph_len > 0 {
            self.layer(start, start + glyph_len, TIER_SYNTAX, DisplayFace::Muted);
        }
        self.set_content_start(line, local + marker_len);
    }

    fn task(&mut self, item_start: Option<usize>, start: usize, end: usize, checked: bool) {
        let line = self.line_of(start);
        let (ls, le) = (self.starts[line], self.ends[line]);
        self.set_kind(line, RowKind::MarkdownTask { checked }, PRIO_TASK);
        let marker_start = item_start
            .filter(|&s| s >= ls && s < start)
            .unwrap_or(start);
        let mut marker_end = end;
        if self.src.as_bytes().get(marker_end) == Some(&b' ') && marker_end < le {
            marker_end += 1;
        }
        self.marker(marker_start, marker_end, (ls, le));
        self.set_content_start(line, marker_end - ls);
    }

    pub(crate) fn delimited(&mut self, start: usize, end: usize, delim: usize, face: DisplayFace) {
        let delim = delim.min((end - start) / 2);
        self.layer(start, end, TIER_INLINE, face);
        if delim > 0 {
            self.marker(start, start + delim, (start, end));
            self.marker(end - delim, end, (start, end));
        }
    }

    fn link(&mut self, ctx: &LinkCtx) {
        let span = (ctx.start, ctx.end);
        match ctx.text_lo {
            Some(lo) if lo >= ctx.start && ctx.text_hi <= ctx.end && lo < ctx.text_hi => {
                self.layer_with(
                    lo,
                    ctx.text_hi,
                    TIER_INLINE,
                    DisplayFace::Link,
                    Some(UnderlineKind::Solid),
                );
                self.marker(ctx.start, lo, span);
                self.marker(ctx.text_hi, ctx.end, span);
            }
            _ => self.layer_with(
                ctx.start,
                ctx.end,
                TIER_INLINE,
                DisplayFace::Link,
                Some(UnderlineKind::Solid),
            ),
        }
    }

    fn code_block(&mut self, ctx: CodeCtx) {
        let (first, last) = self.line_span(ctx.start, ctx.end);
        let closed = ctx.fenced && last > first && is_fence(self.line_text(last));
        if ctx.fenced {
            let kind = if ctx.lang.eq_ignore_ascii_case("mermaid") {
                MarkdownBlockKind::Mermaid {
                    source: ctx.source.clone(),
                }
            } else {
                MarkdownBlockKind::FencedCode {
                    lang: ctx.lang.clone(),
                    source: ctx.source.clone(),
                }
            };
            self.blocks.push(MarkdownBlock {
                kind,
                start_line: first,
                end_line: last,
            });
        }
        for line in first..=last {
            let is_fence_line = ctx.fenced && (line == first || (closed && line == last));
            if is_fence_line {
                self.set_kind(line, RowKind::MarkdownCodeFence, PRIO_CODE_FENCE);
                let (ls, le) = (self.starts[line], self.ends[line]);
                self.layer(ls, le, TIER_SYNTAX, DisplayFace::SyntaxDim);
            } else {
                self.set_kind(line, RowKind::MarkdownCodeLine, PRIO_CODE_LINE);
            }
        }
    }

    fn table(&mut self, ctx: TableCtx) {
        let (first, last) = self.line_span(ctx.start, ctx.end);
        self.blocks.push(MarkdownBlock {
            kind: MarkdownBlockKind::Table {
                headers: ctx.headers,
                rows: ctx.rows,
            },
            start_line: first,
            end_line: last,
        });
        for line in first..=last {
            self.set_kind(line, RowKind::MarkdownTableRow, PRIO_TABLE);
            let ls = self.starts[line];
            let text = self.line_text(line);
            if line == first + 1 {
                let len = text.len();
                self.layer(ls, ls + len, TIER_SYNTAX, DisplayFace::Muted);
                continue;
            }
            let pipes: Vec<usize> = pipe_positions(text);
            if line == first {
                let len = text.len();
                self.layer(ls, ls + len, TIER_BLOCK, DisplayFace::Bold);
            }
            for p in pipes {
                self.layer(ls + p, ls + p + 1, TIER_SYNTAX, DisplayFace::Muted);
            }
        }
    }

    /// Recognizes standalone `![[path/to/file.rs#symbol]]` lines outside code,
    /// HTML, links/images, and multi-line inline spans as collapsible code
    /// embeds. Returns one flag per line marking recognized embeds.
    fn code_embeds(&mut self) -> Vec<bool> {
        let mut is_embed = vec![false; self.lines.len()];
        let mut added = false;
        for line in 0..self.lines.len() {
            if self.lines[line].kind != RowKind::MarkdownParagraph {
                continue;
            }
            let text = self.line_text(line);
            let Some((path, symbol)) = code_embed_in_line(text) else {
                continue;
            };
            let (ls, le) = (self.starts[line], self.ends[line]);
            if overlaps_any(ls, le, &self.code_spans) || overlaps_any(ls, le, &self.non_embed_spans)
            {
                continue;
            }
            is_embed[line] = true;
            added = true;
            self.blocks.push(MarkdownBlock {
                kind: MarkdownBlockKind::CodeEmbed {
                    path: path.to_owned(),
                    symbol: symbol.to_owned(),
                },
                start_line: line,
                end_line: line,
            });
            // Clear any accidental intra-line CommonMark emphasis/markers
            // (e.g. `_helper_` in `![[src/lib.rs#_helper_]]`) so the raw
            // source reveals cleanly without bogus conceal ranges.
            self.lines[line].layers.clear();
            self.lines[line].markers.clear();
            let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
            let trail = text.len() - text.trim_end_matches([' ', '\t']).len();
            let embed_start = ls + lead;
            let embed_end = ls + text.len() - trail;
            self.layer(
                embed_start,
                embed_start + 3,
                TIER_SYNTAX,
                DisplayFace::SyntaxDim,
            );
            self.layer(
                embed_start + 3,
                embed_end - 2,
                TIER_INLINE,
                DisplayFace::WikiLink,
            );
            self.layer(
                embed_end - 2,
                embed_end,
                TIER_SYNTAX,
                DisplayFace::SyntaxDim,
            );
        }
        if added {
            self.blocks.sort_by_key(|b| b.start_line);
        }
        is_embed
    }

    /// Styles Obsidian `[[wikilinks]]` and inline `#tags` outside code.
    /// Wikilinks conceal `[[`, `target|`, and `]]`; tags skip headings.
    fn wikilinks_and_tags(&mut self, skip_lines: &[bool]) {
        for line in 0..self.lines.len() {
            if skip_lines.get(line).copied().unwrap_or(false) {
                continue;
            }
            let kind = self.lines[line].kind.clone();
            if matches!(kind, RowKind::MarkdownCodeLine | RowKind::MarkdownCodeFence) {
                continue;
            }
            let text = self.line_text(line);
            let ls = self.starts[line];
            let links = wikilinks_in_line(text);
            for link in &links {
                let (a, b) = (ls + link.start_byte, ls + link.end_byte);
                if overlaps_any(a, b, &self.code_spans) {
                    continue;
                }
                let span = (a, b);
                self.layer(
                    ls + link.label_start,
                    ls + link.label_end,
                    TIER_INLINE,
                    DisplayFace::WikiLink,
                );
                self.marker(a, ls + link.label_start, span);
                self.marker(ls + link.label_end, b, span);
            }
            if matches!(kind, RowKind::MarkdownHeading(_)) {
                continue;
            }
            for tag in tags_in_line(text) {
                let (a, b) = (ls + tag.start_byte, ls + tag.end_byte);
                let in_link = links
                    .iter()
                    .any(|l| tag.start_byte < l.end_byte && tag.end_byte > l.start_byte);
                if !in_link && !overlaps_any(a, b, &self.code_spans) {
                    self.layer(a, b, TIER_INLINE, DisplayFace::Tag);
                }
            }
        }
    }

    pub(crate) fn finish(self) -> ParsedMarkdown {
        // Find blank runs while the parser still has direct string slices.
        // Caret moves only have to exempt touched lines from compaction.
        let mut previous_blank = false;
        let compact_lines = self
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let text = self.line_text(i);
                let blank = line.kind == RowKind::MarkdownParagraph
                    && text.len() <= 256
                    && text.trim().is_empty();
                let compact = blank && previous_blank;
                previous_blank = blank;
                compact
            })
            .collect();
        ParsedMarkdown {
            source_len: self.src.len(),
            starts: self.starts.into(),
            lines: self.lines.into(),
            blocks: self.blocks.into(),
            compact_lines,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread ran `pulldown-cmark`, so tests can prove reuse.
    pub(crate) static PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Analyzes `text` as Markdown. `touches` are the carets and selections that
/// reveal markers and expand islands. Parses the whole document; to reuse a
/// parse across caret moves, see [`parse_markdown_document`].
#[must_use]
pub fn analyze_markdown(
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    analyze_parsed_markdown(&parse_markdown_document(text), text, touches, options)
}

/// Applies carets and options to a cached parse. `text` must be the text
/// `parsed` came from; a parse that does not [match](ParsedMarkdown::matches)
/// `text` is redone so the result is never out of bounds.
#[must_use]
pub fn analyze_parsed_markdown(
    parsed: &ParsedMarkdown,
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    if !parsed.matches(text) {
        return analyze_parsed_markdown(&parse_markdown_document(text), text, touches, options);
    }
    apply_touches(parsed, text, touches, options)
}

/// Resolve inline styles and conceal ranges for one materialized row.
pub(crate) fn styled_line(
    parsed: &ParsedMarkdown,
    i: usize,
    text: &str,
    touches: &[Touch],
    touched_lines: &[bool],
    options: MarkdownOptions,
) -> MarkdownLine {
    let acc = &parsed.lines[i];
    let revealed = !options.conceal || touched_lines[i];
    let mut layers = acc.layers.clone();
    let mut conceal = Vec::new();
    for m in &acc.markers {
        let span_touched = touches.iter().any(|t| t.hits(m.span.0, m.span.1));
        if revealed || span_touched {
            layers.push(Layer::face(
                m.start,
                m.end,
                TIER_MARKER,
                DisplayFace::SyntaxDim,
            ));
        } else {
            conceal.push(ConcealRange::new(m.start, m.end));
        }
    }
    let content_start = acc.content_start.unwrap_or_else(|| leading_ws(text));
    MarkdownLine {
        kind: acc.kind.clone(),
        runs: flatten(text, &layers),
        conceal: normalize_conceal(text, &conceal),
        font_scale: if options.scale_headings {
            acc.font_scale
        } else {
            1.0
        },
        content_start: content_start.min(text.len()),
    }
}

/// Applies carets and options to a parse that matches `text`.
pub(crate) fn apply_touches(
    parsed: &ParsedMarkdown,
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    let touched_lines = parsed.touched_lines(touches);
    let lines = (0..parsed.line_count())
        .map(|i| {
            let text = text.line_text_without_newline(LineIdx(i));
            styled_line(parsed, i, &text, touches, &touched_lines, options)
        })
        .collect();
    MarkdownAnalysis {
        lines,
        islands: parsed.islands(&touched_lines, options),
    }
}

/// One estimated height per display row of a Markdown document, with
/// untouched blocks collapsed into islands as [`analyze_parsed_markdown`]
/// would. Folds are not applied. Does not parse or build runs.
#[must_use]
pub fn markdown_row_estimates(
    parsed: &ParsedMarkdown,
    touches: &[Touch],
    options: MarkdownOptions,
    line_height_px: f32,
) -> Vec<f32> {
    let touched_lines = parsed.touched_lines(touches);
    let islands = parsed.islands(&touched_lines, options);
    let mut out = Vec::with_capacity(parsed.line_count());
    let mut line = 0;
    for island in &islands {
        let (s, e) = island.line_range();
        if e >= parsed.line_count() || s < line {
            continue;
        }
        out.extend((line..s).map(|l| line_height_px * line_scale(parsed, l, options)));
        out.push(island_height(island, line_height_px));
        line = e + 1;
    }
    out.extend(
        (line..parsed.line_count()).map(|l| line_height_px * line_scale(parsed, l, options)),
    );
    out
}

pub(crate) fn line_scale(parsed: &ParsedMarkdown, line: usize, options: MarkdownOptions) -> f32 {
    if options.scale_headings {
        parsed.font_scale(line)
    } else {
        1.0
    }
}

/// Parses `text` with `pulldown-cmark` into its caret-independent
/// structure. Cache the result per buffer revision.
#[must_use]
pub fn parse_markdown_document(text: &DocumentText) -> ParsedMarkdown {
    #[cfg(test)]
    PARSE_COUNT.with(|c| c.set(c.get() + 1));
    let src = text.slice_str(ByteOffset(0), ByteOffset(text.len_bytes()));
    let mut an = Analyzer::new(&src, text);

    let parser_options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut quote_depth: u8 = 0;
    let mut items: Vec<usize> = Vec::new();
    let mut links: Vec<LinkCtx> = Vec::new();
    let mut code: Option<CodeCtx> = None;
    let mut table: Option<TableCtx> = None;

    for (event, range) in Parser::new_ext(&src, parser_options).into_offset_iter() {
        let (start, end) = (range.start, range.end.min(src.len()));
        let ends_link = matches!(event, Event::End(TagEnd::Link | TagEnd::Image));
        if !ends_link && let Some(link) = links.last_mut() {
            link.text_lo = Some(link.text_lo.map_or(start, |lo| lo.min(start)));
            link.text_hi = link.text_hi.max(end);
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => an.heading(level as u8, start, end),
                Tag::BlockQuote(_) => {
                    quote_depth = quote_depth.saturating_add(1);
                    an.block_quote(quote_depth, start, end);
                }
                Tag::Item => {
                    items.push(start);
                    an.item(start);
                }
                Tag::Emphasis => {
                    if an.line_of(start) != an.line_of(end.saturating_sub(1).max(start)) {
                        an.non_embed_spans.push((start, end));
                    }
                    an.delimited(start, end, 1, DisplayFace::Italic);
                }
                Tag::Strong => {
                    if an.line_of(start) != an.line_of(end.saturating_sub(1).max(start)) {
                        an.non_embed_spans.push((start, end));
                    }
                    an.delimited(start, end, 2, DisplayFace::Bold);
                }
                Tag::Strikethrough => {
                    if an.line_of(start) != an.line_of(end.saturating_sub(1).max(start)) {
                        an.non_embed_spans.push((start, end));
                    }
                    let tildes = src[start..end].bytes().take_while(|&b| b == b'~').count();
                    an.delimited(start, end, tildes.min(2), DisplayFace::Strikethrough);
                }
                Tag::Link { .. } | Tag::Image { .. } => {
                    an.non_embed_spans.push((start, end));
                    links.push(LinkCtx {
                        start,
                        end,
                        text_lo: None,
                        text_hi: 0,
                    });
                }
                Tag::HtmlBlock => an.non_embed_spans.push((start, end)),
                Tag::CodeBlock(kind) => {
                    let (fenced, lang) = match kind {
                        CodeBlockKind::Fenced(info) => (
                            true,
                            info.split_whitespace().next().unwrap_or("").to_owned(),
                        ),
                        CodeBlockKind::Indented => (false, String::new()),
                    };
                    code = Some(CodeCtx {
                        start,
                        end,
                        lang,
                        fenced,
                        source: String::new(),
                    });
                }
                Tag::Table(_) => {
                    table = Some(TableCtx {
                        start,
                        end,
                        ..TableCtx::default()
                    });
                }
                Tag::TableRow => {
                    if let Some(t) = table.as_mut() {
                        t.row.clear();
                    }
                }
                Tag::TableCell => {
                    if let Some(t) = table.as_mut() {
                        t.cell = Some(String::new());
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::BlockQuote(_) => quote_depth = quote_depth.saturating_sub(1),
                TagEnd::Item => {
                    items.pop();
                }
                TagEnd::Link | TagEnd::Image => {
                    if let Some(ctx) = links.pop() {
                        an.link(&ctx);
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(ctx) = code.take() {
                        an.code_block(ctx);
                    }
                }
                TagEnd::TableCell => {
                    if let Some(t) = table.as_mut()
                        && let Some(cell) = t.cell.take()
                    {
                        t.row.push(cell.trim().to_owned());
                    }
                }
                TagEnd::TableHead => {
                    if let Some(t) = table.as_mut() {
                        t.headers = std::mem::take(&mut t.row);
                    }
                }
                TagEnd::TableRow => {
                    if let Some(t) = table.as_mut() {
                        let row = std::mem::take(&mut t.row);
                        t.rows.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some(ctx) = table.take() {
                        an.table(ctx);
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                if let Some(c) = code.as_mut() {
                    c.source.push_str(&t);
                } else if let Some(cell) = table.as_mut().and_then(|t| t.cell.as_mut()) {
                    cell.push_str(&t);
                }
            }
            Event::Code(t) => {
                if let Some(cell) = table.as_mut().and_then(|t| t.cell.as_mut()) {
                    cell.push_str(&t);
                }
                let ticks = src[start..end].bytes().take_while(|&b| b == b'`').count();
                an.code_spans.push((start, end));
                an.delimited(start, end, ticks, DisplayFace::InlineCode);
            }
            Event::TaskListMarker(checked) => an.task(items.last().copied(), start, end, checked),
            Event::Rule => an.layer(start, end, TIER_SYNTAX, DisplayFace::Muted),
            Event::Html(_) | Event::InlineHtml(_) => an.non_embed_spans.push((start, end)),
            _ => {}
        }
    }
    let embed_lines = an.code_embeds();
    an.wikilinks_and_tags(&embed_lines);
    an.finish()
}

fn overlaps_any(a: usize, b: usize, spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(s, e)| a < e && b > s)
}

/// Byte length of an ATX heading prefix (`## `), or `None`.
fn atx_prefix(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let hashes = bytes[i..].iter().take_while(|&&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    i += hashes;
    match bytes.get(i) {
        None => Some(i),
        Some(b' ' | b'\t') => Some(
            i + bytes[i..]
                .iter()
                .take_while(|&&b| b == b' ' || b == b'\t')
                .count(),
        ),
        Some(_) => None,
    }
}

/// Start of an ATX closing sequence (` ##`), if any.
fn atx_closing(line: &str, content_start: usize) -> Option<usize> {
    let trimmed = line.trim_end();
    if !trimmed.ends_with('#') || trimmed.len() <= content_start {
        return None;
    }
    let without = trimmed.trim_end_matches('#');
    if without.len() < content_start || !(without.ends_with(' ') || without.ends_with('\t')) {
        return None;
    }
    Some(without.trim_end().len().max(content_start))
}

fn is_setext_underline(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && (t.bytes().all(|b| b == b'=') || t.bytes().all(|b| b == b'-'))
}

fn is_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

/// Byte length of a block quote prefix such as `> > `.
fn quote_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut end = 0;
    loop {
        let spaces = bytes[i..]
            .iter()
            .take(3)
            .take_while(|&&b| b == b' ')
            .count();
        if bytes.get(i + spaces) != Some(&b'>') {
            break;
        }
        i += spaces + 1;
        if bytes.get(i) == Some(&b' ') {
            i += 1;
        }
        end = i;
    }
    end
}

/// `(glyph_len, marker_len)` of a list marker at the start of `rest`, where
/// the marker includes trailing spaces.
fn list_marker(rest: &str) -> (usize, usize) {
    let bytes = rest.as_bytes();
    let glyph = match bytes.first() {
        Some(b'-' | b'*' | b'+') => 1,
        Some(b'0'..=b'9') => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            match bytes.get(digits) {
                Some(b'.' | b')') => digits + 1,
                _ => 0,
            }
        }
        _ => 0,
    };
    if glyph == 0 {
        return (0, 0);
    }
    let spaces = bytes[glyph..]
        .iter()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count();
    (glyph, glyph + spaces)
}

fn pipe_positions(line: &str) -> Vec<usize> {
    let bytes = line.as_bytes();
    let mut in_code = false;
    let mut out = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'`' => in_code = !in_code,
            b'|' if !in_code && (i == 0 || bytes[i - 1] != b'\\') => out.push(i),
            _ => {}
        }
    }
    out
}

pub(crate) fn leading_ws(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::LineDisplayMap;

    fn analyze(src: &str, touches: &[Touch]) -> MarkdownAnalysis {
        analyze_markdown(&DocumentText::from(src), touches, MarkdownOptions::RICH)
    }

    fn visible(src: &str, analysis: &MarkdownAnalysis, line: usize) -> String {
        let text = src.lines().nth(line).unwrap_or("");
        LineDisplayMap::new(text.len(), &analysis.lines[line].conceal).visible_text(text)
    }

    fn line_start(src: &str, line: usize) -> usize {
        src.split_inclusive('\n').take(line).map(str::len).sum()
    }

    const DOC: &str =
        "# Title\n\nSome **bold** and *it* and `code` and ~~gone~~ and [link](http://x).\n";

    #[test]
    fn conceals_markers_when_caret_is_away() {
        let a = analyze(DOC, &[Touch::point(line_start(DOC, 1))]);
        assert_eq!(a.lines[0].kind, RowKind::MarkdownHeading(1));
        assert!((a.lines[0].font_scale - 1.9).abs() < f32::EPSILON);
        assert_eq!(visible(DOC, &a, 0), "Title");
        assert_eq!(
            visible(DOC, &a, 2),
            "Some bold and it and code and gone and link."
        );
        let faces: Vec<DisplayFace> = a.lines[2].runs.iter().map(|r| r.face).collect();
        for face in [
            DisplayFace::Bold,
            DisplayFace::Italic,
            DisplayFace::InlineCode,
            DisplayFace::Strikethrough,
            DisplayFace::Link,
        ] {
            assert!(faces.contains(&face), "{face:?} in {faces:?}");
        }
        assert!(!faces.contains(&DisplayFace::SyntaxDim));
        let link = a.lines[2]
            .runs
            .iter()
            .find(|r| r.face == DisplayFace::Link)
            .expect("link run");
        assert_eq!(link.underline, Some(UnderlineKind::Solid));
    }

    #[test]
    fn reveals_markers_on_the_active_line() {
        let caret = line_start(DOC, 2) + 3;
        let a = analyze(DOC, &[Touch::point(caret)]);
        assert!(a.lines[2].conceal.is_empty());
        let dim: Vec<(usize, usize)> = a.lines[2]
            .runs
            .iter()
            .filter(|r| r.face == DisplayFace::SyntaxDim)
            .map(|r| (r.start, r.end))
            .collect();
        let text = DOC.lines().nth(2).unwrap_or("");
        assert!(dim.contains(&(5, 7)), "{dim:?}");
        assert!(dim.iter().any(|&(s, e)| &text[s..e] == "](http://x)"));
        // The heading stays concealed.
        assert_eq!(visible(DOC, &a, 0), "Title");
    }

    #[test]
    fn touched_span_reveals_across_lines() {
        let src = "**bold\nstill** after\n\nother";
        let caret = line_start(src, 1) + 2;
        let a = analyze(src, &[Touch::point(caret)]);
        // Line 0 is not touched, but the strong span is.
        assert!(a.lines[0].conceal.is_empty());
        assert_eq!(a.lines[0].runs[0].face, DisplayFace::SyntaxDim);
        let far = analyze(src, &[Touch::point(line_start(src, 3))]);
        assert_eq!(visible(src, &far, 0), "bold");
        assert_eq!(visible(src, &far, 1), "still after");
    }

    #[test]
    fn block_kinds_and_list_markers() {
        let src =
            "## Sub\n### Third\n- item\n- [ ] todo\n- [x] done\n> quote\n> > deep\n1. first\n---\n";
        let a = analyze(src, &[Touch::point(src.len())]);
        assert_eq!(a.lines[0].kind, RowKind::MarkdownHeading(2));
        assert!((a.lines[0].font_scale - 1.45).abs() < f32::EPSILON);
        assert!((a.lines[1].font_scale - 1.2).abs() < f32::EPSILON);
        assert_eq!(a.lines[2].kind, RowKind::MarkdownBullet);
        assert_eq!(a.lines[2].content_start, 2);
        assert_eq!(a.lines[3].kind, RowKind::MarkdownTask { checked: false });
        assert_eq!(visible(src, &a, 3), "todo");
        assert_eq!(a.lines[4].kind, RowKind::MarkdownTask { checked: true });
        assert_eq!(a.lines[5].kind, RowKind::MarkdownQuote { depth: 1 });
        assert_eq!(visible(src, &a, 5), "quote");
        assert_eq!(a.lines[6].kind, RowKind::MarkdownQuote { depth: 2 });
        assert_eq!(visible(src, &a, 6), "deep");
        assert_eq!(a.lines[7].kind, RowKind::MarkdownBullet);
        assert_eq!(a.lines[7].content_start, 3);
    }

    #[test]
    fn mermaid_island_collapses_and_expands() {
        let src = "intro\n```mermaid\ngraph TD\nA-->B\n```\nafter";
        let away = analyze(src, &[Touch::point(0)]);
        assert_eq!(
            away.islands,
            vec![IslandKind::Mermaid {
                source: "graph TD\nA-->B\n".to_owned(),
                start_line: 1,
                end_line: 4,
            }]
        );
        let inside = analyze(src, &[Touch::point(line_start(src, 2) + 1)]);
        assert!(inside.islands.is_empty());
        assert_eq!(inside.lines[1].kind, RowKind::MarkdownCodeFence);
        assert_eq!(inside.lines[2].kind, RowKind::MarkdownCodeLine);
        assert_eq!(inside.lines[4].kind, RowKind::MarkdownCodeFence);
    }

    #[test]
    fn table_island_collapses_and_expands() {
        let src = "| a | `b` |\n|---|---|\n| 1 | 2 |\n| x | y |\n\npara";
        let away = analyze(src, &[Touch::point(line_start(src, 5))]);
        assert_eq!(
            away.islands,
            vec![IslandKind::Table {
                headers: vec!["a".into(), "b".into()],
                rows: vec![vec!["1".into(), "2".into()], vec!["x".into(), "y".into()]],
                start_line: 0,
                end_line: 3,
            }]
        );
        let inside = analyze(src, &[Touch::point(line_start(src, 2))]);
        assert!(inside.islands.is_empty());
        assert_eq!(inside.lines[0].kind, RowKind::MarkdownTableRow);
        assert_eq!(inside.lines[3].kind, RowKind::MarkdownTableRow);
    }

    #[test]
    fn raw_options_never_conceal_or_collapse() {
        let src = "# H\n```mermaid\nx\n```\n**b**";
        let a = analyze_markdown(
            &DocumentText::from(src),
            &[Touch::point(0)],
            MarkdownOptions::RAW,
        );
        assert!(a.islands.is_empty());
        assert!(a.lines.iter().all(|l| l.conceal.is_empty()));
        assert!(
            a.lines
                .iter()
                .all(|l| (l.font_scale - 1.0).abs() < f32::EPSILON)
        );
        assert_eq!(a.lines[0].kind, RowKind::MarkdownHeading(1));
        assert!(
            a.lines[4]
                .runs
                .iter()
                .any(|r| r.face == DisplayFace::SyntaxDim)
        );
    }

    #[test]
    fn unicode_inline_markers() {
        let src = "中文 **粗体😀** end\n\nx";
        let a = analyze(src, &[Touch::point(src.len())]);
        assert_eq!(visible(src, &a, 0), "中文 粗体😀 end");
        for c in &a.lines[0].conceal {
            let line = src.lines().next().unwrap_or("");
            assert!(line.is_char_boundary(c.start) && line.is_char_boundary(c.end));
        }
    }

    #[test]
    fn edge_cases_do_not_panic() {
        assert_eq!(analyze("", &[Touch::point(0)]).lines.len(), 1);
        let crlf = "# Hi\r\n\r\n**b**\r\n";
        let a = analyze(crlf, &[Touch::point(crlf.len())]);
        assert_eq!(a.lines[0].conceal, vec![ConcealRange::new(0, 2)]);
        assert_eq!(
            a.lines[2].conceal,
            vec![ConcealRange::new(0, 2), ConcealRange::new(3, 5)]
        );
        let setext = "Title\n=====\n\nx";
        let a = analyze(setext, &[Touch::point(setext.len())]);
        assert_eq!(a.lines[0].kind, RowKind::MarkdownHeading(1));
        assert_eq!(a.lines[1].conceal, vec![ConcealRange::new(0, 5)]);
        let unclosed = "x\n```mermaid\ngraph";
        let a = analyze(unclosed, &[Touch::point(0)]);
        assert!(matches!(
            a.islands.as_slice(),
            [IslandKind::Mermaid {
                start_line: 1,
                end_line: 2,
                ..
            }]
        ));
    }

    #[test]
    fn wikilinks_conceal_and_tags_style() {
        let src = "See [[architecture|System Architecture]] and [[notes]] #project/sub `[[code]] #no`\n## Head #nottag\n```\n[[fenced]] #fenced\n```\nend";
        let a = analyze(src, &[Touch::point(src.len())]);
        assert_eq!(
            visible(src, &a, 0),
            "See System Architecture and notes #project/sub [[code]] #no"
        );
        let text = src.lines().next().unwrap_or("");
        let faces = |line: usize, face: DisplayFace| -> Vec<String> {
            let text = src.lines().nth(line).unwrap_or("");
            a.lines[line]
                .runs
                .iter()
                .filter(|r| r.face == face)
                .map(|r| text[r.start..r.end].to_owned())
                .collect()
        };
        assert_eq!(
            faces(0, DisplayFace::WikiLink),
            vec!["System Architecture", "notes"]
        );
        assert_eq!(faces(0, DisplayFace::Tag), vec!["#project/sub"]);
        assert!(faces(1, DisplayFace::Tag).is_empty(), "no tags in headings");
        assert!(
            faces(3, DisplayFace::WikiLink).is_empty(),
            "no links in code"
        );
        assert!(faces(3, DisplayFace::Tag).is_empty());
        assert!(text.contains("[[code]]"));
        // The caret on the line reveals the raw link.
        let on = analyze(src, &[Touch::point(2)]);
        assert!(on.lines[0].conceal.is_empty());
        assert_eq!(visible(src, &on, 0), text);
    }

    #[test]
    fn atx_helpers() {
        assert_eq!(atx_prefix("## Hi"), Some(3));
        assert_eq!(atx_prefix("#Hi"), None);
        assert_eq!(atx_prefix("#######"), None);
        assert_eq!(atx_prefix("#"), Some(1));
        assert_eq!(atx_closing("## Hi ##", 3), Some(5));
        assert_eq!(atx_closing("## C#", 3), None);
        assert_eq!(quote_prefix("> > x"), 4);
        assert_eq!(list_marker("12) x"), (3, 4));
    }

    #[test]
    fn code_embed_island_collapses_expands_and_preserves_order() {
        let src = "\
intro
![[src/lib.rs#add_one]]
```mermaid
graph TD
```
![[src/über_🦀.rs#berechne_größe]]
![[src/lib.rs#_helper_]]
after";
        let doc = DocumentText::from(src);
        let parsed = parse_markdown_document(&doc);
        assert_eq!(
            parsed.blocks(),
            &[
                MarkdownBlock {
                    kind: MarkdownBlockKind::CodeEmbed {
                        path: "src/lib.rs".into(),
                        symbol: "add_one".into(),
                    },
                    start_line: 1,
                    end_line: 1,
                },
                MarkdownBlock {
                    kind: MarkdownBlockKind::Mermaid {
                        source: "graph TD\n".into(),
                    },
                    start_line: 2,
                    end_line: 4,
                },
                MarkdownBlock {
                    kind: MarkdownBlockKind::CodeEmbed {
                        path: "src/über_🦀.rs".into(),
                        symbol: "berechne_größe".into(),
                    },
                    start_line: 5,
                    end_line: 5,
                },
                MarkdownBlock {
                    kind: MarkdownBlockKind::CodeEmbed {
                        path: "src/lib.rs".into(),
                        symbol: "_helper_".into(),
                    },
                    start_line: 6,
                    end_line: 6,
                },
            ]
        );

        let away =
            analyze_parsed_markdown(&parsed, &doc, &[Touch::point(0)], MarkdownOptions::RICH);
        assert_eq!(
            away.islands,
            vec![
                IslandKind::CodeEmbed {
                    path: "src/lib.rs".into(),
                    symbol: "add_one".into(),
                    start_line: 1,
                    end_line: 1,
                },
                IslandKind::Mermaid {
                    source: "graph TD\n".into(),
                    start_line: 2,
                    end_line: 4,
                },
                IslandKind::CodeEmbed {
                    path: "src/über_🦀.rs".into(),
                    symbol: "berechne_größe".into(),
                    start_line: 5,
                    end_line: 5,
                },
                IslandKind::CodeEmbed {
                    path: "src/lib.rs".into(),
                    symbol: "_helper_".into(),
                    start_line: 6,
                    end_line: 6,
                },
            ]
        );

        // Estimated heights reflect the collapsed code embed islands.
        let est = markdown_row_estimates(&parsed, &[Touch::point(0)], MarkdownOptions::RICH, 20.0);
        assert!(est[1] > 20.0);

        // Caret on line 1 expands only line 1 to original raw source.
        let on_first = analyze_parsed_markdown(
            &parsed,
            &doc,
            &[Touch::point(line_start(src, 1) + 4)],
            MarkdownOptions::RICH,
        );
        assert_eq!(on_first.islands.len(), 3);
        assert!(on_first.lines[1].conceal.is_empty());
        assert_eq!(visible(src, &on_first, 1), "![[src/lib.rs#add_one]]");

        // Underscore-delimited symbol reveals raw without bogus italic conceal.
        let on_helper = analyze_parsed_markdown(
            &parsed,
            &doc,
            &[Touch::point(line_start(src, 6) + 2)],
            MarkdownOptions::RICH,
        );
        assert!(on_helper.lines[6].conceal.is_empty());
        assert_eq!(visible(src, &on_helper, 6), "![[src/lib.rs#_helper_]]");
        assert!(
            on_helper.lines[6]
                .runs
                .iter()
                .all(|r| r.face != DisplayFace::Italic)
        );

        // Selection spanning lines 5..=6 expands both embeds.
        let span_sel = analyze_parsed_markdown(
            &parsed,
            &doc,
            &[Touch::range(line_start(src, 5) + 2, line_start(src, 7))],
            MarkdownOptions::RICH,
        );
        assert_eq!(span_sel.islands.len(), 2);
        assert_eq!(
            visible(src, &span_sel, 5),
            "![[src/über_🦀.rs#berechne_größe]]"
        );
        assert_eq!(visible(src, &span_sel, 6), "![[src/lib.rs#_helper_]]");

        let inactive = analyze_parsed_markdown(
            &parsed,
            &doc,
            &[Touch::point(doc.line_start_byte(LineIdx(1)).0)],
            MarkdownOptions {
                inactive_embeds: true,
                ..MarkdownOptions::RICH
            },
        );
        assert!(
            inactive
                .islands
                .iter()
                .any(|island| matches!(island, IslandKind::CodeEmbed { start_line: 1, .. }))
        );

        // RAW and islands=false never collapse or conceal the embed.
        for opts in [
            MarkdownOptions::RAW,
            MarkdownOptions {
                islands: false,
                ..MarkdownOptions::RICH
            },
        ] {
            let a = analyze_parsed_markdown(&parsed, &doc, &[Touch::point(0)], opts);
            assert!(a.islands.is_empty());
            assert!(a.lines[1].conceal.is_empty());
            assert_eq!(visible(src, &a, 1), "![[src/lib.rs#add_one]]");
            assert!(a.lines[5].conceal.is_empty());
            assert!(a.lines[6].conceal.is_empty());
        }
    }

    #[test]
    fn code_embed_ignores_code_inline_html_quotes_headings_and_refs() {
        let src = "\
See ![[src/lib.rs#inline]] here.

```markdown
![[src/lib.rs#in_fenced]]
```

~~~rust
![[src/lib.rs#in_tilde]]
~~~

    ![[src/lib.rs#in_indented]]

`code
![[src/lib.rs#in_code_span]]
end`

<!--
![[src/lib.rs#in_html_comment]]
-->

**bold
![[src/lib.rs#in_bold]]
end**

> quote
![[src/lib.rs#in_quote]]

![[src/lib.rs#in_setext]]
===

![[src/lib.rs#as_ref_image]]

[src/lib.rs#as_ref_image]: https://example.com/img.png

| ![[src/lib.rs#in_table]] |
|---|

![[notes.md#heading]]
![[src/lib.rs#foo|alias]]

```
![[src/lib.rs#in_unclosed_fence]]";
        let doc = DocumentText::from(src);
        let parsed = parse_markdown_document(&doc);
        assert!(
            !parsed
                .blocks()
                .iter()
                .any(|b| matches!(b.kind, MarkdownBlockKind::CodeEmbed { .. })),
            "unexpected CodeEmbed blocks: {:?}",
            parsed.blocks()
        );
        let analysis = analyze_parsed_markdown(&parsed, &doc, &[], MarkdownOptions::RICH);
        assert!(
            !analysis
                .islands
                .iter()
                .any(|i| matches!(i, IslandKind::CodeEmbed { .. })),
            "unexpected CodeEmbed islands: {:?}",
            analysis.islands
        );
    }

    #[test]
    fn code_embed_handles_crlf_and_utf8_boundaries() {
        let src = "中文\r\n![[src/lib.rs#r#match]]\r\nend\r\n";
        let doc = DocumentText::from(src);
        let away = analyze_markdown(&doc, &[Touch::point(0)], MarkdownOptions::RICH);
        assert_eq!(
            away.islands,
            vec![IslandKind::CodeEmbed {
                path: "src/lib.rs".into(),
                symbol: "r#match".into(),
                start_line: 1,
                end_line: 1,
            }]
        );
        let on = analyze_markdown(
            &doc,
            &[Touch::point(line_start(src, 1))],
            MarkdownOptions::RICH,
        );
        assert!(on.islands.is_empty());
        assert!(on.lines[1].conceal.is_empty());
        assert_eq!(
            doc.line_text_without_newline(LineIdx(1)),
            "![[src/lib.rs#r#match]]"
        );
    }
}
