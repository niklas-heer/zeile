//! Focal-style live Markdown analysis over [`DocumentText`].
//!
//! The analyzer parses the source with `pulldown-cmark` and maps every block
//! and inline element back onto source lines. It produces, per line, a
//! [`RowKind`], styled runs, and conceal ranges for syntax markers. Markers on
//! lines touched by a caret or selection (or inside a touched span) are
//! revealed in [`DisplayFace::SyntaxDim`] instead of concealed. Mermaid blocks
//! and GFM tables that no caret touches become source-backed islands.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use zeile_core::{ByteOffset, DocumentText, LineIdx};

use crate::runs::{Layer, TIER_BLOCK, TIER_INLINE, TIER_MARKER, TIER_SYNTAX, flatten};
use crate::scene::{
    ConcealRange, DisplayFace, IslandKind, RowKind, StyledRun, UnderlineKind, normalize_conceal,
};

/// What the analyzer may hide or collapse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MarkdownOptions {
    /// Conceal syntax markers on untouched lines and spans.
    pub conceal: bool,
    /// Collapse untouched Mermaid blocks and tables into islands.
    pub islands: bool,
    /// Also collapse other untouched fenced code blocks into islands.
    pub code_block_islands: bool,
    /// Scale heading rows (H1 1.9, H2 1.45, H3 1.2).
    pub scale_headings: bool,
}

impl MarkdownOptions {
    /// Live rich Markdown: conceal, islands, and scaled headings.
    pub const RICH: Self = Self {
        conceal: true,
        islands: true,
        code_block_islands: false,
        scale_headings: true,
    };

    /// Raw source: faces only, every marker visible, no islands.
    pub const RAW: Self = Self {
        conceal: false,
        islands: false,
        code_block_islands: false,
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

const PRIO_PARAGRAPH: u8 = 0;
const PRIO_QUOTE: u8 = 1;
const PRIO_BULLET: u8 = 2;
const PRIO_TASK: u8 = 3;
const PRIO_HEADING: u8 = 4;
const PRIO_TABLE: u8 = 5;
const PRIO_CODE_LINE: u8 = 6;
const PRIO_CODE_FENCE: u8 = 7;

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

struct Analyzer<'s> {
    src: &'s str,
    starts: Vec<usize>,
    ends: Vec<usize>,
    lines: Vec<LineAcc>,
    touched_lines: Vec<bool>,
    touches: &'s [Touch],
    options: MarkdownOptions,
    islands: Vec<IslandKind>,
}

impl<'s> Analyzer<'s> {
    fn line_of(&self, abs: usize) -> usize {
        self.starts.partition_point(|&s| s <= abs).saturating_sub(1)
    }

    /// Inclusive line range of an absolute half-open byte range.
    fn line_span(&self, start: usize, end: usize) -> (usize, usize) {
        let first = self.line_of(start);
        let last = self.line_of(end.saturating_sub(1).max(start));
        (first, last.max(first))
    }

    fn line_text(&self, line: usize) -> &'s str {
        let src: &'s str = self.src;
        &src[self.starts[line]..self.ends[line]]
    }

    fn lines_touched(&self, first: usize, last: usize) -> bool {
        self.touched_lines[first..=last].iter().any(|&t| t)
    }

    fn set_kind(&mut self, line: usize, kind: RowKind, prio: u8) {
        let acc = &mut self.lines[line];
        if prio >= acc.prio {
            acc.kind = kind;
            acc.prio = prio;
        }
    }

    /// Adds a face over an absolute range, split across lines.
    fn layer(&mut self, start: usize, end: usize, tier: u8, face: DisplayFace) {
        self.layer_with(start, end, tier, face, None);
    }

    fn layer_with(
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
    fn marker(&mut self, start: usize, end: usize, span: (usize, usize)) {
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

    fn set_content_start(&mut self, line: usize, local: usize) {
        let acc = &mut self.lines[line];
        acc.content_start = Some(acc.content_start.map_or(local, |c| c.max(local)));
    }

    fn heading(&mut self, level: u8, start: usize, end: usize) {
        let (first, last) = self.line_span(start, end);
        let scale = if self.options.scale_headings {
            heading_scale(level)
        } else {
            1.0
        };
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

    fn delimited(&mut self, start: usize, end: usize, delim: usize, face: DisplayFace) {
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
        let touched = self.lines_touched(first, last);
        if self.options.islands && !touched && ctx.fenced {
            if ctx.lang.eq_ignore_ascii_case("mermaid") {
                self.islands.push(IslandKind::Mermaid {
                    source: ctx.source.clone(),
                    start_line: first,
                    end_line: last,
                });
            } else if self.options.code_block_islands {
                self.islands.push(IslandKind::CodeBlock {
                    lang: ctx.lang.clone(),
                    source: ctx.source.clone(),
                    start_line: first,
                    end_line: last,
                });
            }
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
        if self.options.islands && !self.lines_touched(first, last) {
            self.islands.push(IslandKind::Table {
                headers: ctx.headers,
                rows: ctx.rows,
                start_line: first,
                end_line: last,
            });
        }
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

    fn finish(self) -> MarkdownAnalysis {
        let Self {
            src,
            starts,
            ends,
            lines,
            touched_lines,
            touches,
            options,
            mut islands,
        } = self;
        let out_lines = lines
            .into_iter()
            .enumerate()
            .map(|(i, mut acc)| {
                let text = &src[starts[i]..ends[i]];
                let revealed = !options.conceal || touched_lines[i];
                let mut conceal = Vec::new();
                for m in &acc.markers {
                    let span_touched = touches.iter().any(|t| t.hits(m.span.0, m.span.1));
                    if revealed || span_touched {
                        acc.layers.push(Layer::face(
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
                    kind: acc.kind,
                    runs: flatten(text, &acc.layers),
                    conceal: normalize_conceal(text, &conceal),
                    font_scale: acc.font_scale,
                    content_start: content_start.min(text.len()),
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
        MarkdownAnalysis {
            lines: out_lines,
            islands: kept,
        }
    }
}

/// Analyzes `text` as Markdown. `touches` are the carets and selections that
/// reveal markers and expand islands.
#[must_use]
pub fn analyze_markdown(
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    let src = text.slice_str(ByteOffset(0), ByteOffset(text.len_bytes()));
    let line_count = text.line_count();
    let mut starts = Vec::with_capacity(line_count);
    let mut ends = Vec::with_capacity(line_count);
    for line in 0..line_count {
        starts.push(text.line_start_byte(LineIdx(line)).0);
        ends.push(text.line_end_byte(LineIdx(line)).0);
    }
    let mut touched_lines = vec![false; line_count];
    let line_of = |abs: usize| starts.partition_point(|&s| s <= abs).saturating_sub(1);
    for t in touches {
        let (a, b) = (line_of(t.start), line_of(t.end));
        for flag in touched_lines.iter_mut().take(b + 1).skip(a) {
            *flag = true;
        }
    }
    let mut an = Analyzer {
        src: &src,
        starts,
        ends,
        lines: vec![LineAcc::default(); line_count],
        touched_lines,
        touches,
        options,
        islands: Vec::new(),
    };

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
                Tag::Emphasis => an.delimited(start, end, 1, DisplayFace::Italic),
                Tag::Strong => an.delimited(start, end, 2, DisplayFace::Bold),
                Tag::Strikethrough => {
                    let tildes = src[start..end].bytes().take_while(|&b| b == b'~').count();
                    an.delimited(start, end, tildes.min(2), DisplayFace::Strikethrough);
                }
                Tag::Link { .. } | Tag::Image { .. } => links.push(LinkCtx {
                    start,
                    end,
                    text_lo: None,
                    text_hi: 0,
                }),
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
                an.delimited(start, end, ticks, DisplayFace::InlineCode);
            }
            Event::TaskListMarker(checked) => an.task(items.last().copied(), start, end, checked),
            Event::Rule => an.layer(start, end, TIER_SYNTAX, DisplayFace::Muted),
            _ => {}
        }
    }
    an.finish()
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
}
