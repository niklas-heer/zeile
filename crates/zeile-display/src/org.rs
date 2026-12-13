//! Live Org-mode analysis over [`DocumentText`], plus outline fold helpers
//! shared by Org and Markdown.
//!
//! The Org parser is line-oriented and produces the same caret-independent
//! structure as the Markdown parser, so the rich Org projection reuses the
//! Markdown row kinds, conceal/reveal rules, and islands:
//!
//! - `*` headings scale (H1 1.65, H2 1.35, H3 1.15, H4+ 1.05) and conceal
//!   their stars; TODO keywords, priority cookies, progress cookies, and
//!   trailing `:tags:` get their own faces.
//! - `SCHEDULED:` / `DEADLINE:` / `CLOSED:` and timestamps use
//!   [`DisplayFace::OrgDate`].
//! - `- [ ]` / `- [X]` items become [`RowKind::MarkdownTask`] rows.
//! - `*bold*`, `/italic/`, `~code~`, `=verbatim=`, `+strike+`, `_underline_`,
//!   and `[[target][label]]` links conceal their markers.
//! - `#+BEGIN_SRC mermaid` blocks and `|`-tables collapse into islands while
//!   no caret touches them; other source blocks style as code.
//! - `#+TITLE:` renders as a large title with its keyword concealed.
//!
//! As with Markdown, [`parse_org_document`] is the expensive, caret-free
//! stage (cache it per buffer revision) and [`analyze_parsed_org`] applies
//! carets every frame.

use zeile_core::{ByteOffset, DocumentText, LanguageId, LineIdx};

use crate::links::wikilinks_in_line;
use crate::markdown::{
    Analyzer, MarkdownAnalysis, MarkdownBlock, MarkdownBlockKind, MarkdownOptions, PRIO_BULLET,
    PRIO_CODE_FENCE, PRIO_CODE_LINE, PRIO_HEADING, PRIO_QUOTE, PRIO_TABLE, PRIO_TASK,
    ParsedMarkdown, Touch, apply_touches, heading_scale, leading_ws, markdown_row_estimates,
};
use crate::runs::{TIER_BLOCK, TIER_INLINE, TIER_SYNTAX};
use crate::scene::{DisplayFace, RowKind, UnderlineKind};

/// The font scale for an Org heading level.
#[must_use]
pub const fn org_heading_scale(level: u8) -> f32 {
    match level {
        0 => 1.0,
        1 => 1.65,
        2 => 1.35,
        3 => 1.15,
        _ => 1.05,
    }
}

/// The face of an Org TODO keyword, or `None` when `word` is not one.
#[must_use]
pub fn org_todo_face(word: &str) -> Option<DisplayFace> {
    match word {
        "TODO" => Some(DisplayFace::OrgTodo),
        "NEXT" | "IN-PROGRESS" | "INPROGRESS" | "STARTED" | "WAITING" | "WAIT" | "HOLD" => {
            Some(DisplayFace::OrgInProgress)
        }
        "DONE" | "CANCELLED" | "CANCELED" => Some(DisplayFace::OrgDone),
        _ => None,
    }
}

/// One Org `*` heading.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrgHeading {
    /// Source line of the heading.
    pub line: usize,
    /// Number of stars (1-based).
    pub level: usize,
    /// The TODO keyword after the stars, if any (`TODO`, `DONE`, ...).
    pub keyword: Option<String>,
    /// The priority letter of a `[#A]` cookie.
    pub priority: Option<char>,
    /// The title without stars, keyword, priority, and tags.
    pub title: String,
    /// Trailing `:tag1:tag2:` tags.
    pub tags: Vec<String>,
}

/// The caret-independent result of parsing an Org document. Build it once
/// per buffer revision with [`parse_org_document`].
#[derive(Debug, Clone, Default)]
pub struct ParsedOrg {
    inner: ParsedMarkdown,
    headings: Vec<OrgHeading>,
}

impl ParsedOrg {
    /// Number of source lines.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.inner.line_count()
    }

    /// Byte length of the parsed source.
    #[must_use]
    pub const fn source_len(&self) -> usize {
        self.inner.source_len()
    }

    /// True when this parse plausibly belongs to `text`.
    #[must_use]
    pub fn matches(&self, text: &DocumentText) -> bool {
        self.inner.matches(text)
    }

    /// Source blocks and tables, in source order.
    #[must_use]
    pub fn blocks(&self) -> &[MarkdownBlock] {
        self.inner.blocks()
    }

    /// The row kind of `line`, before carets are applied.
    #[must_use]
    pub fn line_kind(&self, line: usize) -> Option<&RowKind> {
        self.inner.line_kind(line)
    }

    /// The `*` level of `line`, if it is an Org heading. `#+TITLE:` is not
    /// a heading here even though it renders large.
    #[must_use]
    pub fn heading_level(&self, line: usize) -> Option<usize> {
        self.heading_at(line).map(|h| h.level)
    }

    /// The heading on `line`, if any.
    #[must_use]
    pub fn heading_at(&self, line: usize) -> Option<&OrgHeading> {
        self.headings
            .binary_search_by_key(&line, |h| h.line)
            .ok()
            .map(|i| &self.headings[i])
    }

    /// Every heading, in source order.
    #[must_use]
    pub fn headings(&self) -> &[OrgHeading] {
        &self.headings
    }

    /// The font scale of `line` with heading scaling on.
    #[must_use]
    pub fn font_scale(&self, line: usize) -> f32 {
        self.inner.font_scale(line)
    }

    /// The shared Markdown-shaped parse the projection consumes.
    #[must_use]
    pub const fn as_markdown(&self) -> &ParsedMarkdown {
        &self.inner
    }
}

/// Analyzes `text` as Org. Parses the whole document; to reuse a parse
/// across caret moves, see [`parse_org_document`].
#[must_use]
pub fn analyze_org(
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    analyze_parsed_org(&parse_org_document(text), text, touches, options)
}

/// Applies carets and options to a cached Org parse. A parse that does not
/// [match](ParsedOrg::matches) `text` is redone.
#[must_use]
pub fn analyze_parsed_org(
    parsed: &ParsedOrg,
    text: &DocumentText,
    touches: &[Touch],
    options: MarkdownOptions,
) -> MarkdownAnalysis {
    if !parsed.matches(text) {
        return apply_touches(
            parse_org_document(text).as_markdown(),
            text,
            touches,
            options,
        );
    }
    apply_touches(&parsed.inner, text, touches, options)
}

/// One estimated height per display row of a rich Org document, with
/// untouched Mermaid blocks and tables collapsed into islands.
#[must_use]
pub fn org_row_estimates(parsed: &ParsedOrg, touches: &[Touch], line_height_px: f32) -> Vec<f32> {
    markdown_row_estimates(
        &parsed.inner,
        touches,
        MarkdownOptions::RICH,
        line_height_px,
    )
}

/// Parses `text` as Org into its caret-independent structure.
#[must_use]
pub fn parse_org_document(text: &DocumentText) -> ParsedOrg {
    let src = text.slice_str(ByteOffset(0), ByteOffset(text.len_bytes()));
    let mut an = Analyzer::new(&src, text);
    let mut headings = Vec::new();
    let n = an.line_count();
    let mut line = 0;
    while line < n {
        let trimmed = an.line_text(line).trim_start();
        if let Some((name, lang)) = block_begin(trimmed) {
            let end = (line + 1..n).find(|&l| is_block_end(an.line_text(l), &name));
            let last = end.unwrap_or(n - 1);
            org_block(&mut an, line, last, end.is_some(), &name, &lang);
            line = last + 1;
            continue;
        }
        if trimmed.starts_with('|') {
            let mut last = line;
            while last + 1 < n && an.line_text(last + 1).trim_start().starts_with('|') {
                last += 1;
            }
            org_table(&mut an, line, last);
            line = last + 1;
            continue;
        }
        org_line(&mut an, line, &mut headings);
        line += 1;
    }
    ParsedOrg {
        inner: an.finish(),
        headings,
    }
}

/// `(name, lang)` of a `#+BEGIN_NAME lang` line, lowercased name.
fn block_begin(trimmed: &str) -> Option<(String, String)> {
    let rest = strip_prefix_ci(trimmed, "#+begin_")?;
    let mut words = rest.split_whitespace();
    let name = words.next()?.to_ascii_lowercase();
    let lang = words.next().unwrap_or("").to_owned();
    Some((name, lang))
}

fn is_block_end(line: &str, name: &str) -> bool {
    strip_prefix_ci(line.trim_start(), "#+end_").is_some_and(|rest| {
        rest.split_whitespace()
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn org_block(
    an: &mut Analyzer<'_>,
    first: usize,
    last: usize,
    closed: bool,
    name: &str,
    lang: &str,
) {
    let body_end = if closed { last } else { last + 1 };
    let mut source = String::new();
    for l in first + 1..body_end {
        source.push_str(an.line_text(l));
        source.push('\n');
    }
    if name == "src" {
        let kind = if lang.eq_ignore_ascii_case("mermaid") {
            MarkdownBlockKind::Mermaid { source }
        } else {
            MarkdownBlockKind::FencedCode {
                lang: lang.to_owned(),
                source,
            }
        };
        an.blocks.push(MarkdownBlock {
            kind,
            start_line: first,
            end_line: last,
        });
    }
    for line in first..=last {
        let (ls, le) = (an.starts[line], an.ends[line]);
        if line == first || (closed && line == last) {
            an.set_kind(line, RowKind::MarkdownCodeFence, PRIO_CODE_FENCE);
            an.layer(ls, le, TIER_SYNTAX, DisplayFace::SyntaxDim);
            continue;
        }
        match name {
            "quote" => {
                an.set_kind(line, RowKind::MarkdownQuote { depth: 1 }, PRIO_QUOTE);
                an.layer(ls, le, TIER_BLOCK, DisplayFace::Quote);
                let text = an.line_text(line);
                let start = leading_ws(text);
                inline(an, line, start, text.len());
            }
            "verse" | "center" => {
                let text = an.line_text(line);
                let start = leading_ws(text);
                inline(an, line, start, text.len());
            }
            _ => an.set_kind(line, RowKind::MarkdownCodeLine, PRIO_CODE_LINE),
        }
    }
}

fn is_table_separator(trimmed: &str) -> bool {
    trimmed.starts_with("|-")
}

fn table_cells(trimmed: &str) -> Vec<String> {
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.trim_end();
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|c| c.trim().to_owned()).collect()
}

fn org_table(an: &mut Analyzer<'_>, first: usize, last: usize) {
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut header_line = None;
    for line in first..=last {
        let trimmed = an.line_text(line).trim_start();
        if is_table_separator(trimmed) {
            continue;
        }
        if header_line.is_none() {
            header_line = Some(line);
        }
        table_rows.push(table_cells(trimmed));
    }
    let has_separator = (first..=last).any(|l| is_table_separator(an.line_text(l).trim_start()));
    let mut rows = table_rows.into_iter();
    let headers = rows.next().unwrap_or_default();
    an.blocks.push(MarkdownBlock {
        kind: MarkdownBlockKind::Table {
            headers,
            rows: rows.collect(),
        },
        start_line: first,
        end_line: last,
    });
    for line in first..=last {
        an.set_kind(line, RowKind::MarkdownTableRow, PRIO_TABLE);
        let (ls, le) = (an.starts[line], an.ends[line]);
        let text = an.line_text(line);
        if is_table_separator(text.trim_start()) {
            an.layer(ls, le, TIER_SYNTAX, DisplayFace::Muted);
            continue;
        }
        if has_separator && header_line == Some(line) {
            an.layer(ls, le, TIER_BLOCK, DisplayFace::Bold);
        }
        let pipes: Vec<usize> = text
            .bytes()
            .enumerate()
            .filter(|&(_, b)| b == b'|')
            .map(|(i, _)| i)
            .collect();
        for p in pipes {
            an.layer(ls + p, ls + p + 1, TIER_SYNTAX, DisplayFace::Muted);
        }
    }
}

fn org_line(an: &mut Analyzer<'_>, line: usize, headings: &mut Vec<OrgHeading>) {
    let text = an.line_text(line);
    let (ls, le) = (an.starts[line], an.ends[line]);
    let stars = text.bytes().take_while(|&b| b == b'*').count();
    if stars > 0 && matches!(text.as_bytes().get(stars), None | Some(b' ' | b'\t')) {
        headings.push(org_heading(an, line, stars));
        return;
    }
    let indent = leading_ws(text);
    let trimmed = &text[indent..];
    if trimmed.starts_with("#+") {
        org_keyword(an, line, indent);
        return;
    }
    if trimmed == "#" || trimmed.starts_with("# ") {
        an.layer(ls, le, TIER_BLOCK, DisplayFace::Comment);
        return;
    }
    if is_drawer_line(trimmed) {
        let key_end = indent + 1 + trimmed[1..].find(':').map_or(0, |i| i + 1);
        an.layer(ls + indent, ls + key_end, TIER_SYNTAX, DisplayFace::Muted);
        timestamps(an, line, key_end, text.len());
        return;
    }
    if trimmed.len() >= 5 && trimmed.bytes().all(|b| b == b'-') {
        an.layer(ls + indent, le, TIER_SYNTAX, DisplayFace::Muted);
        return;
    }
    if ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
        .iter()
        .any(|k| trimmed.starts_with(k))
    {
        for kw in ["SCHEDULED:", "DEADLINE:", "CLOSED:"] {
            let mut from = 0;
            while let Some(i) = text[from..].find(kw) {
                let at = from + i;
                an.layer(
                    ls + at,
                    ls + at + kw.len(),
                    TIER_INLINE,
                    DisplayFace::OrgDate,
                );
                from = at + kw.len();
            }
        }
        timestamps(an, line, indent, text.len());
        return;
    }
    let content = org_list_item(an, line).unwrap_or(indent);
    cookies(an, line, content, text.len());
    inline(an, line, content, text.len());
    timestamps(an, line, content, text.len());
}

/// `:PROPERTIES:`, `:END:`, `:KEY: value`.
fn is_drawer_line(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix(':') else {
        return false;
    };
    let Some(close) = rest.find(':') else {
        return false;
    };
    close > 0
        && rest[..close]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
}

fn org_heading(an: &mut Analyzer<'_>, line: usize, stars: usize) -> OrgHeading {
    let text = an.line_text(line);
    let (ls, le) = (an.starts[line], an.ends[line]);
    let level = u8::try_from(stars).unwrap_or(u8::MAX);
    an.set_kind(line, RowKind::MarkdownHeading(level.min(6)), PRIO_HEADING);
    an.set_font_scale(line, org_heading_scale(level));
    an.layer(ls, le, TIER_BLOCK, DisplayFace::org_heading(level));
    let prefix_end = stars + text[stars..].len() - text[stars..].trim_start().len();
    an.marker(ls, ls + prefix_end, (ls, le));
    an.set_content_start(line, prefix_end);

    let mut pos = prefix_end;
    let mut keyword = None;
    let word_len = text[pos..].find([' ', '\t']).unwrap_or(text.len() - pos);
    if let Some(face) = org_todo_face(&text[pos..pos + word_len]) {
        keyword = Some(text[pos..pos + word_len].to_owned());
        an.layer(ls + pos, ls + pos + word_len, TIER_INLINE, face);
        pos += word_len;
        pos += text[pos..].len() - text[pos..].trim_start().len();
    }
    let mut priority = None;
    let pb = text.as_bytes();
    if pb.get(pos) == Some(&b'[')
        && pb.get(pos + 1) == Some(&b'#')
        && pb.get(pos + 3) == Some(&b']')
        && pb.get(pos + 2).is_some_and(u8::is_ascii_alphanumeric)
    {
        priority = pb.get(pos + 2).map(|&b| char::from(b));
        an.layer(
            ls + pos,
            ls + pos + 4,
            TIER_INLINE,
            DisplayFace::OrgPriority,
        );
        pos += 4;
        pos += text[pos..].len() - text[pos..].trim_start().len();
    }
    let (title_end, tags) = match heading_tags(text, pos) {
        Some((start, tags)) => {
            an.layer(
                ls + start,
                ls + text.trim_end().len(),
                TIER_INLINE,
                DisplayFace::Tag,
            );
            (start, tags)
        }
        None => (text.len(), Vec::new()),
    };
    cookies(an, line, pos, title_end);
    inline(an, line, pos, title_end);
    timestamps(an, line, pos, title_end);
    OrgHeading {
        line,
        level: stars,
        keyword,
        priority,
        title: text[pos.min(title_end)..title_end].trim().to_owned(),
        tags,
    }
}

/// The start of trailing `:a:b:` tags after `from`, with the tag names.
fn heading_tags(text: &str, from: usize) -> Option<(usize, Vec<String>)> {
    let trimmed = text.trim_end();
    if !trimmed.ends_with(':') || trimmed.len() <= from {
        return None;
    }
    let start = trimmed[from..]
        .rfind([' ', '\t'])
        .map_or(from, |i| from + i + 1);
    let cand = &trimmed[start..];
    let valid = cand.len() >= 3
        && cand.starts_with(':')
        && !cand.contains("::")
        && cand[1..cand.len() - 1]
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '%' | ':'));
    if !valid {
        return None;
    }
    let tags = cand
        .split(':')
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect();
    Some((start, tags))
}

fn org_keyword(an: &mut Analyzer<'_>, line: usize, indent: usize) {
    let text = an.line_text(line);
    let (ls, le) = (an.starts[line], an.ends[line]);
    let rest = &text[indent + 2..];
    let Some(colon) = rest.find(':') else {
        an.layer(ls, le, TIER_SYNTAX, DisplayFace::Muted);
        return;
    };
    let key = rest[..colon].to_ascii_lowercase();
    let key_end = indent + 2 + colon + 1;
    let value_start = key_end + text[key_end..].len() - text[key_end..].trim_start().len();
    match key.as_str() {
        "title" => {
            an.set_kind(line, RowKind::MarkdownHeading(1), PRIO_HEADING);
            an.set_font_scale(line, heading_scale(1));
            an.layer(ls, le, TIER_BLOCK, DisplayFace::Heading1);
            an.marker(ls, ls + value_start, (ls, le));
            an.set_content_start(line, value_start);
            inline(an, line, value_start, text.len());
        }
        "filetags" => {
            an.layer(ls + indent, ls + key_end, TIER_SYNTAX, DisplayFace::Muted);
            an.layer(ls + value_start, le, TIER_INLINE, DisplayFace::Tag);
        }
        "date" => {
            an.layer(ls + indent, ls + key_end, TIER_SYNTAX, DisplayFace::Muted);
            an.layer(ls + value_start, le, TIER_INLINE, DisplayFace::OrgDate);
        }
        "author" | "email" | "subtitle" | "description" => {
            an.layer(ls + indent, ls + key_end, TIER_SYNTAX, DisplayFace::Muted);
            inline(an, line, value_start, text.len());
        }
        _ => an.layer(ls + indent, le, TIER_SYNTAX, DisplayFace::Muted),
    }
}

/// Styles a list item and returns its line-local content start.
fn org_list_item(an: &mut Analyzer<'_>, line: usize) -> Option<usize> {
    let text = an.line_text(line);
    let (ls, le) = (an.starts[line], an.ends[line]);
    let indent = leading_ws(text);
    let bytes = &text.as_bytes()[indent..];
    let glyph = match bytes.first() {
        Some(b'-' | b'+') => 1,
        Some(b'*') if indent > 0 => 1,
        Some(b'0'..=b'9') => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            match bytes.get(digits) {
                Some(b'.' | b')') => digits + 1,
                _ => return None,
            }
        }
        _ => return None,
    };
    if !matches!(bytes.get(glyph), None | Some(b' ' | b'\t')) {
        return None;
    }
    let spaces = bytes[glyph..]
        .iter()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count();
    let content = indent + glyph + spaces;
    let after = &text.as_bytes()[content..];
    let checkbox = match (after.first(), after.get(1), after.get(2)) {
        (Some(b'['), Some(&c @ (b' ' | b'X' | b'x' | b'-')), Some(b']'))
            if matches!(after.get(3), None | Some(b' ' | b'\t')) =>
        {
            Some(matches!(c, b'X' | b'x'))
        }
        _ => None,
    };
    if let Some(checked) = checkbox {
        let mut end = content + 3;
        if text.as_bytes().get(end) == Some(&b' ') {
            end += 1;
        }
        an.set_kind(line, RowKind::MarkdownTask { checked }, PRIO_TASK);
        an.marker(ls + indent, ls + end, (ls, le));
        an.set_content_start(line, end);
        Some(end)
    } else {
        an.set_kind(line, RowKind::MarkdownBullet, PRIO_BULLET);
        an.layer(
            ls + indent,
            ls + indent + glyph,
            TIER_SYNTAX,
            DisplayFace::Muted,
        );
        an.set_content_start(line, content);
        Some(content)
    }
}

/// Progress cookies `[2/4]` and `[50%]` in `from..to` take the comment face.
fn cookies(an: &mut Analyzer<'_>, line: usize, from: usize, to: usize) {
    let text = an.line_text(line);
    let ls = an.starts[line];
    let bytes = text.as_bytes();
    let mut i = from;
    while i < to {
        if bytes[i] == b'['
            && let Some(close) = text[i..to].find(']').map(|c| i + c)
        {
            let inner = &text[i + 1..close];
            let is_cookie = match inner.split_once('/') {
                Some((a, b)) => {
                    a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit())
                }
                None => inner
                    .strip_suffix('%')
                    .is_some_and(|n| n.bytes().all(|c| c.is_ascii_digit())),
            };
            if is_cookie {
                an.layer(ls + i, ls + close + 1, TIER_INLINE, DisplayFace::Comment);
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
}

/// Active `<2026-12-09 Wed>` and inactive `[2026-12-09 Wed]` timestamps in
/// `from..to` take [`DisplayFace::OrgDate`].
fn timestamps(an: &mut Analyzer<'_>, line: usize, from: usize, to: usize) {
    let text = an.line_text(line);
    let ls = an.starts[line];
    for (s, e) in timestamp_ranges(&text[..to.min(text.len())], from) {
        an.layer(ls + s, ls + e, TIER_INLINE, DisplayFace::OrgDate);
    }
}

fn timestamp_ranges(text: &str, from: usize) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = from;
    while i < bytes.len() {
        let close = match bytes[i] {
            b'<' => b'>',
            b'[' => b']',
            _ => {
                i += 1;
                continue;
            }
        };
        let date = bytes.get(i + 1..i + 11);
        let is_date = date.is_some_and(|d| {
            d.iter().enumerate().all(|(k, &b)| match k {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
        });
        if is_date && let Some(end) = bytes[i + 11..].iter().position(|&b| b == close) {
            let end = i + 11 + end + 1;
            out.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Org emphasis, verbatim, and links in `from..to` of `line`.
fn inline(an: &mut Analyzer<'_>, line: usize, from: usize, to: usize) {
    let text = an.line_text(line);
    let ls = an.starts[line];
    let to = to.min(text.len());
    if from >= to {
        return;
    }
    let mut excluded: Vec<(usize, usize)> = Vec::new();
    for link in wikilinks_in_line(text) {
        if link.start_byte < from || link.end_byte > to {
            continue;
        }
        let span = (ls + link.start_byte, ls + link.end_byte);
        an.layer_with(
            ls + link.label_start,
            ls + link.label_end,
            TIER_INLINE,
            DisplayFace::Link,
            Some(UnderlineKind::Solid),
        );
        an.marker(span.0, ls + link.label_start, span);
        an.marker(ls + link.label_end, span.1, span);
        excluded.push((link.start_byte, link.end_byte));
    }
    excluded.extend(timestamp_ranges(&text[..to], from));
    let hit = |a: usize, b: usize, ex: &[(usize, usize)]| ex.iter().any(|&(s, e)| a < e && b > s);
    let bytes = text.as_bytes();
    let mut i = from;
    while i < to {
        let c = bytes[i];
        let is_marker = matches!(c, b'*' | b'/' | b'~' | b'=' | b'+' | b'_');
        let pre_ok = i == 0
            || bytes[i - 1].is_ascii_whitespace()
            || matches!(bytes[i - 1], b'-' | b'(' | b'{' | b'\'' | b'"');
        let border_ok = bytes
            .get(i + 1)
            .is_some_and(|&n| i + 1 < to && !n.is_ascii_whitespace() && n != c);
        if is_marker && pre_ok && border_ok && !hit(i, i + 1, &excluded) {
            let close = (i + 2..to).find(|&j| {
                bytes[j] == c
                    && !bytes[j - 1].is_ascii_whitespace()
                    && (j + 1 >= to
                        || bytes[j + 1].is_ascii_whitespace()
                        || matches!(
                            bytes[j + 1],
                            b'-' | b'.'
                                | b','
                                | b':'
                                | b'!'
                                | b'?'
                                | b';'
                                | b'\''
                                | b'"'
                                | b')'
                                | b'}'
                                | b'['
                        ))
            });
            if let Some(j) = close.filter(|&j| !hit(i, j + 1, &excluded)) {
                let (a, b) = (ls + i, ls + j + 1);
                match c {
                    b'*' => an.delimited(a, b, 1, DisplayFace::Bold),
                    b'/' => an.delimited(a, b, 1, DisplayFace::Italic),
                    b'~' | b'=' => an.delimited(a, b, 1, DisplayFace::InlineCode),
                    b'+' => an.delimited(a, b, 1, DisplayFace::Strikethrough),
                    _ => {
                        an.layer_with(
                            a + 1,
                            b - 1,
                            TIER_INLINE,
                            DisplayFace::Plain,
                            Some(UnderlineKind::Solid),
                        );
                        an.marker(a, a + 1, (a, b));
                        an.marker(b - 1, b, (a, b));
                    }
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
}

// ----- outline folding ---------------------------------------------------------

/// The heading syntax of an outline document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutlineSyntax {
    /// ATX `#` headings, skipping fenced code.
    Markdown,
    /// `*` headings at column 0, skipping `#+BEGIN_` blocks.
    Org,
}

impl OutlineSyntax {
    /// The syntax for a buffer language, if it has an outline.
    #[must_use]
    pub const fn from_language(language: LanguageId) -> Option<Self> {
        match language {
            LanguageId::Markdown => Some(Self::Markdown),
            LanguageId::Org => Some(Self::Org),
            _ => None,
        }
    }

    /// Detects the syntax from the document's path, falling back to its
    /// content: `#+KEYWORD` lines or `*` headings without `#` headings mean
    /// Org; everything else is Markdown.
    #[must_use]
    pub fn detect(doc: &DocumentText) -> Self {
        if let Some(syntax) = doc
            .path()
            .and_then(|p| Self::from_language(LanguageId::from_path(p)))
        {
            return syntax;
        }
        let (mut org_keyword, mut org_star, mut md_hash) = (false, false, false);
        for line in 0..doc.line_count() {
            let text = doc.line_text_without_newline(LineIdx(line));
            if text.starts_with("#+") || text.trim() == ":PROPERTIES:" {
                org_keyword = true;
                break;
            }
            org_star |= org_level(&text).is_some();
            md_hash |= atx_level(&text).is_some();
        }
        if org_keyword || (org_star && !md_hash) {
            Self::Org
        } else {
            Self::Markdown
        }
    }
}

/// A foldable line range: `start_line` (the heading) stays visible and
/// `start_line + 1..=end_line` collapse, matching `Pane::folds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FoldRange {
    pub start_line: usize,
    pub end_line: usize,
    /// Heading level of `start_line` (1-based).
    pub level: usize,
}

impl FoldRange {
    /// The `(start_line, end_line)` pair stored in `Pane::folds`.
    #[must_use]
    pub const fn as_pair(self) -> (usize, usize) {
        (self.start_line, self.end_line)
    }
}

fn org_level(line: &str) -> Option<usize> {
    let stars = line.bytes().take_while(|&b| b == b'*').count();
    (stars > 0 && matches!(line.as_bytes().get(stars), None | Some(b' ' | b'\t'))).then_some(stars)
}

fn atx_level(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let hashes = bytes[indent..].iter().take_while(|&&b| b == b'#').count();
    ((1..=6).contains(&hashes) && matches!(bytes.get(indent + hashes), None | Some(b' ' | b'\t')))
        .then_some(hashes)
}

/// One heading level per line (`None` for body lines), skipping code blocks.
#[must_use]
pub fn outline_heading_levels(doc: &DocumentText, syntax: OutlineSyntax) -> Vec<Option<usize>> {
    let mut out = Vec::with_capacity(doc.line_count());
    let mut fence: Option<String> = None;
    for line in 0..doc.line_count() {
        let text = doc.line_text_without_newline(LineIdx(line));
        let trimmed = text.trim_start();
        let level = match syntax {
            OutlineSyntax::Markdown => {
                let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
                match (&fence, marker) {
                    (Some(open), Some(m)) if open == m => {
                        fence = None;
                        None
                    }
                    (Some(_), _) => None,
                    (None, Some(m)) => {
                        fence = Some(m.to_owned());
                        None
                    }
                    (None, None) => atx_level(&text),
                }
            }
            OutlineSyntax::Org => match &fence {
                Some(name) => {
                    if is_block_end(&text, name) {
                        fence = None;
                    }
                    None
                }
                None => {
                    if let Some((name, _)) = block_begin(trimmed) {
                        fence = Some(name);
                        None
                    } else {
                        org_level(&text)
                    }
                }
            },
        };
        out.push(level);
    }
    out
}

fn subtree_end(levels: &[Option<usize>], heading: usize, level: usize) -> usize {
    levels[heading + 1..]
        .iter()
        .position(|l| l.is_some_and(|l| l <= level))
        .map_or(levels.len() - 1, |i| heading + i)
}

/// The subtree containing `line` in the given syntax: `(heading_line,
/// last_descendant_line)`. A body line resolves to its nearest heading
/// above. `None` before the first heading. The range may be a single line
/// when the heading has no body.
#[must_use]
pub fn subtree_range(
    doc: &DocumentText,
    line: usize,
    syntax: OutlineSyntax,
) -> Option<(usize, usize)> {
    let levels = outline_heading_levels(doc, syntax);
    let line = line.min(levels.len().checked_sub(1)?);
    let heading = (0..=line).rev().find(|&l| levels[l].is_some())?;
    let level = levels[heading]?;
    Some((heading, subtree_end(&levels, heading, level)))
}

/// [`subtree_range`] with the syntax detected from the document: works for
/// Org `*` headings and Markdown `#` headings.
#[must_use]
pub fn org_subtree_range(doc: &DocumentText, line: usize) -> Option<(usize, usize)> {
    subtree_range(doc, line, OutlineSyntax::detect(doc))
}

/// Folds for global visibility cycling, with the syntax detected:
/// `Some(1)` is Overview (only top-level headings), `Some(n)` shows headings
/// down to level `n` and hides everything else, `None` shows all (no folds).
#[must_use]
pub fn all_heading_fold_ranges(doc: &DocumentText, level_cap: Option<usize>) -> Vec<FoldRange> {
    heading_fold_ranges(doc, level_cap, OutlineSyntax::detect(doc))
}

/// [`all_heading_fold_ranges`] for an explicit syntax.
#[must_use]
pub fn heading_fold_ranges(
    doc: &DocumentText,
    level_cap: Option<usize>,
    syntax: OutlineSyntax,
) -> Vec<FoldRange> {
    let Some(cap) = level_cap else {
        return Vec::new();
    };
    let levels = outline_heading_levels(doc, syntax);
    levels
        .iter()
        .enumerate()
        .filter_map(|(line, level)| {
            let level = level.filter(|&l| l <= cap)?;
            let end = subtree_end(&levels, line, cap);
            (end > line).then_some(FoldRange {
                start_line: line,
                end_line: end,
                level,
            })
        })
        .collect()
}

// ----- relative dates and tag pills ------------------------------------------

/// A proleptic Gregorian calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CalendarDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CalendarDate {
    /// A date, or `None` when `month` or `day` is out of range.
    #[must_use]
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        let date = Self { year, month, day };
        (Self::from_days(date.to_days()) == date).then_some(date)
    }

    /// Days since 1970-01-01 (negative before it).
    #[must_use]
    pub fn to_days(self) -> i64 {
        // Howard Hinnant's `days_from_civil`.
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// The date `days` after 1970-01-01.
    #[must_use]
    pub fn from_days(days: i64) -> Self {
        // Howard Hinnant's `civil_from_days`.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year: i32::try_from(year).unwrap_or(i32::MAX),
            month: u8::try_from(month).unwrap_or(1),
            day: u8::try_from(day).unwrap_or(1),
        }
    }

    /// Today in UTC from the system clock. Hosts that know the local time
    /// zone should pass their own date to [`Projection::with_today`](crate::Projection::with_today).
    #[must_use]
    pub fn today_utc() -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self::from_days(i64::try_from(secs / 86_400).unwrap_or(0))
    }

    /// Parses the `YYYY-MM-DD` at the start of `s`.
    #[must_use]
    pub fn parse_iso(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let year = s.get(0..4)?.parse().ok()?;
        let month = s.get(5..7)?.parse().ok()?;
        let day = s.get(8..10)?.parse().ok()?;
        Self::new(year, month, day)
    }
}

/// Where a date falls relative to today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelativeDay {
    Today,
    Tomorrow,
    /// Two or more days ahead.
    InDays(u32),
    /// Yesterday or earlier, for an active (scheduling) timestamp.
    Overdue(u32),
    /// Yesterday or earlier, for an inactive (logging) timestamp.
    DaysAgo(u32),
}

impl RelativeDay {
    /// Classifies `date` against `today`. Past dates are [`Overdue`] when
    /// `active` and [`DaysAgo`] otherwise.
    ///
    /// [`Overdue`]: RelativeDay::Overdue
    /// [`DaysAgo`]: RelativeDay::DaysAgo
    #[must_use]
    pub fn between(today: CalendarDate, date: CalendarDate, active: bool) -> Self {
        let delta = date.to_days() - today.to_days();
        let n = u32::try_from(delta.unsigned_abs()).unwrap_or(u32::MAX);
        match delta {
            0 => Self::Today,
            1 => Self::Tomorrow,
            d if d > 1 => Self::InDays(n),
            _ if active => Self::Overdue(n),
            _ => Self::DaysAgo(n),
        }
    }

    /// `Today`, `Tomorrow`, `in 3 days`, `1 day overdue`, `Yesterday`, or
    /// `5 days ago`.
    #[must_use]
    pub fn label(self) -> String {
        let days = |n: u32| {
            if n == 1 {
                "1 day".to_owned()
            } else {
                format!("{n} days")
            }
        };
        match self {
            Self::Today => "Today".to_owned(),
            Self::Tomorrow => "Tomorrow".to_owned(),
            Self::InDays(n) => format!("in {}", days(n)),
            Self::Overdue(n) => format!("{} overdue", days(n)),
            Self::DaysAgo(1) => "Yesterday".to_owned(),
            Self::DaysAgo(n) => format!("{} ago", days(n)),
        }
    }

    /// True for past active dates.
    #[must_use]
    pub const fn is_overdue(self) -> bool {
        matches!(self, Self::Overdue(_))
    }
}

/// An Org timestamp in a line, with its line-local byte range.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrgTimestamp {
    pub range: std::ops::Range<usize>,
    pub date: CalendarDate,
    /// `HH:MM` (or `HH:MM-HH:MM`) when the timestamp has a time.
    pub time: Option<String>,
    /// `<…>` rather than `[…]`.
    pub active: bool,
}

/// Every valid `<YYYY-MM-DD …>` and `[YYYY-MM-DD …]` timestamp in `line`.
#[must_use]
pub fn org_timestamps_in_line(line: &str) -> Vec<OrgTimestamp> {
    timestamp_ranges(line, 0)
        .into_iter()
        .filter_map(|(s, e)| {
            let inner = &line[s + 1..e - 1];
            let date = CalendarDate::parse_iso(inner)?;
            let time = inner
                .split_whitespace()
                .find(|w| w.as_bytes().get(2) == Some(&b':') && w.as_bytes()[0].is_ascii_digit())
                .map(str::to_owned);
            Some(OrgTimestamp {
                range: s..e,
                date,
                time,
                active: line.as_bytes()[s] == b'<',
            })
        })
        .collect()
}

/// One Org tag in a line: `range` covers the tag name with its leading colon
/// (and the closing colon for the last tag), so the ranges of a tag group
/// tile it exactly.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OrgTag {
    pub range: std::ops::Range<usize>,
    pub name: String,
}

/// The trailing `:a:b:` tags of an Org heading line, or the tags of a
/// `#+FILETAGS:` line. Empty for other lines.
#[must_use]
pub fn org_tags_in_line(line: &str) -> Vec<OrgTag> {
    let stars = line.bytes().take_while(|&b| b == b'*').count();
    let start = if stars > 0 && matches!(line.as_bytes().get(stars), Some(b' ' | b'\t')) {
        heading_tags(line, stars + 1).map(|(start, _)| start)
    } else {
        let indent = leading_ws(line);
        strip_prefix_ci(&line[indent..], "#+filetags:").and_then(|rest| {
            let value = rest.trim();
            (value.starts_with(':') && value.ends_with(':') && value.len() >= 3)
                .then(|| line.len() - rest.len() + (rest.len() - rest.trim_start().len()))
        })
    };
    let Some(start) = start else {
        return Vec::new();
    };
    let end = line.trim_end().len();
    let group = &line[start..end];
    let mut out = Vec::new();
    let mut at = start;
    for name in group.split(':').skip(1) {
        if name.is_empty() {
            break;
        }
        let range_end = at + 1 + name.len();
        out.push(OrgTag {
            range: at..range_end,
            name: name.to_owned(),
        });
        at = range_end;
    }
    if let Some(last) = out.last_mut() {
        last.range.end = end;
    }
    out
}

/// Badges for an Org line: relative-date pills for its timestamps and tag
/// pills for heading and `#+FILETAGS:` tags, sorted by position.
#[must_use]
pub fn org_line_badges(line: &str, today: CalendarDate) -> Vec<crate::scene::RowBadge> {
    use crate::scene::{BadgeKind, RowBadge};
    let mut out: Vec<RowBadge> = org_timestamps_in_line(line)
        .into_iter()
        .map(|ts| {
            let relative = RelativeDay::between(today, ts.date, ts.active);
            let label = match &ts.time {
                Some(t) => format!("{} {t}", relative.label()),
                None => relative.label(),
            };
            RowBadge {
                range: ts.range,
                kind: BadgeKind::RelativeDate {
                    label,
                    relative,
                    active: ts.active,
                },
            }
        })
        .collect();
    out.extend(org_tags_in_line(line).into_iter().map(|t| RowBadge {
        range: t.range,
        kind: BadgeKind::Tag { name: t.name },
    }));
    out.sort_by_key(|b| b.range.start);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::LineDisplayMap;
    use crate::scene::IslandKind;

    fn analyze(src: &str, touches: &[Touch]) -> MarkdownAnalysis {
        analyze_org(&DocumentText::from(src), touches, MarkdownOptions::RICH)
    }

    fn visible(src: &str, analysis: &MarkdownAnalysis, line: usize) -> String {
        let text = src.lines().nth(line).unwrap_or("");
        LineDisplayMap::new(text.len(), &analysis.lines[line].conceal).visible_text(text)
    }

    fn line_start(src: &str, line: usize) -> usize {
        src.split_inclusive('\n').take(line).map(str::len).sum()
    }

    fn face_text<'a>(
        src: &'a str,
        a: &MarkdownAnalysis,
        line: usize,
        face: DisplayFace,
    ) -> Vec<&'a str> {
        let text = src.lines().nth(line).unwrap_or("");
        a.lines[line]
            .runs
            .iter()
            .filter(|r| r.face == face)
            .map(|r| &text[r.start..r.end])
            .collect()
    }

    const DOC: &str = "#+TITLE: Zeile Plan\n\
* TODO [#A] Ship Org support [1/2] :work:urgent:\n\
SCHEDULED: <2026-12-10 Thu> DEADLINE: <2026-12-12 Sat>\n\
** DONE Write *parser* and /tests/\n\
*** NEXT Check ~code~ and =verbatim= [[file:a.org][the spec]]\n\
**** Deep\n\
- [ ] open item\n\
\x20\x20- [X] nested done\n\
+ plain bullet\n\
end\n";

    #[test]
    fn headings_scale_conceal_and_highlight_keywords() {
        let away = analyze(DOC, &[Touch::point(DOC.len())]);
        assert_eq!(visible(DOC, &away, 0), "Zeile Plan");
        assert_eq!(away.lines[0].kind, RowKind::MarkdownHeading(1));
        assert_eq!(away.lines[1].kind, RowKind::MarkdownHeading(1));
        assert!((away.lines[1].font_scale - 1.65).abs() < f32::EPSILON);
        assert!((away.lines[3].font_scale - 1.35).abs() < f32::EPSILON);
        assert!((away.lines[4].font_scale - 1.15).abs() < f32::EPSILON);
        assert!((away.lines[5].font_scale - 1.05).abs() < f32::EPSILON);
        assert_eq!(
            visible(DOC, &away, 1),
            "TODO [#A] Ship Org support [1/2] :work:urgent:"
        );
        assert_eq!(face_text(DOC, &away, 1, DisplayFace::OrgTodo), vec!["TODO"]);
        assert_eq!(
            face_text(DOC, &away, 1, DisplayFace::OrgPriority),
            vec!["[#A]"]
        );
        assert_eq!(
            face_text(DOC, &away, 1, DisplayFace::Comment),
            vec!["[1/2]"]
        );
        assert_eq!(
            face_text(DOC, &away, 1, DisplayFace::Tag),
            vec![":work:urgent:"]
        );
        assert_eq!(face_text(DOC, &away, 3, DisplayFace::OrgDone), vec!["DONE"]);
        assert_eq!(
            face_text(DOC, &away, 4, DisplayFace::OrgInProgress),
            vec!["NEXT"]
        );
        assert!(
            away.lines[5]
                .runs
                .iter()
                .any(|r| r.face == DisplayFace::Heading4)
        );
        // Caret on the heading reveals its stars.
        let on = analyze(DOC, &[Touch::point(line_start(DOC, 3) + 4)]);
        assert!(on.lines[3].conceal.is_empty());
        assert_eq!(face_text(DOC, &on, 3, DisplayFace::SyntaxDim)[0], "** ");
    }

    #[test]
    fn planning_inline_markup_links_and_checkboxes() {
        let a = analyze(DOC, &[Touch::point(DOC.len())]);
        let dates = face_text(DOC, &a, 2, DisplayFace::OrgDate);
        assert_eq!(
            dates,
            vec![
                "SCHEDULED:",
                "<2026-12-10 Thu>",
                "DEADLINE:",
                "<2026-12-12 Sat>"
            ]
        );
        assert_eq!(visible(DOC, &a, 3), "DONE Write parser and tests");
        assert_eq!(face_text(DOC, &a, 3, DisplayFace::Bold), vec!["*parser*"]);
        assert_eq!(face_text(DOC, &a, 3, DisplayFace::Italic), vec!["/tests/"]);
        assert_eq!(visible(DOC, &a, 4), "NEXT Check code and verbatim the spec");
        assert_eq!(
            face_text(DOC, &a, 4, DisplayFace::InlineCode),
            vec!["~code~", "=verbatim="]
        );
        assert_eq!(face_text(DOC, &a, 4, DisplayFace::Link), vec!["the spec"]);
        assert_eq!(a.lines[6].kind, RowKind::MarkdownTask { checked: false });
        assert_eq!(visible(DOC, &a, 6), "open item");
        assert_eq!(a.lines[7].kind, RowKind::MarkdownTask { checked: true });
        assert_eq!(visible(DOC, &a, 7), "  nested done");
        assert_eq!(a.lines[8].kind, RowKind::MarkdownBullet);
        assert_eq!(a.lines[8].content_start, 2);
        assert_eq!(a.lines[9].kind, RowKind::MarkdownParagraph);
        // The active line reveals the link and markup.
        let on = analyze(DOC, &[Touch::point(line_start(DOC, 4))]);
        assert!(on.lines[4].conceal.is_empty());
    }

    #[test]
    fn mermaid_and_table_islands() {
        let src = "intro\n#+begin_src mermaid\ngraph TD\nA-->B\n#+END_SRC\n| a | b |\n|---+---|\n| 1 | 2 |\nafter";
        let away = analyze(src, &[Touch::point(0)]);
        assert_eq!(
            away.islands,
            vec![
                IslandKind::Mermaid {
                    source: "graph TD\nA-->B\n".into(),
                    start_line: 1,
                    end_line: 4,
                },
                IslandKind::Table {
                    headers: vec!["a".into(), "b".into()],
                    rows: vec![vec!["1".into(), "2".into()]],
                    start_line: 5,
                    end_line: 7,
                },
            ]
        );
        let inside = analyze(src, &[Touch::point(line_start(src, 2))]);
        assert_eq!(inside.islands.len(), 1, "only the table stays collapsed");
        assert_eq!(inside.lines[1].kind, RowKind::MarkdownCodeFence);
        assert_eq!(inside.lines[2].kind, RowKind::MarkdownCodeLine);
        assert_eq!(inside.lines[4].kind, RowKind::MarkdownCodeFence);
        let in_table = analyze(src, &[Touch::point(line_start(src, 7))]);
        assert_eq!(in_table.islands.len(), 1);
        assert_eq!(in_table.lines[5].kind, RowKind::MarkdownTableRow);
    }

    #[test]
    fn src_blocks_style_as_code_and_hide_headings() {
        let src = "#+BEGIN_SRC rust\n* not a heading\n#+END_SRC\n#+AUTHOR: Me\n# comment\n:PROPERTIES:\n:ID: x\n:END:";
        let parsed = parse_org_document(&DocumentText::from(src));
        assert!(parsed.headings().is_empty());
        assert_eq!(parsed.line_kind(1), Some(&RowKind::MarkdownCodeLine));
        assert!(matches!(
            parsed.blocks()[0].kind,
            MarkdownBlockKind::FencedCode { ref lang, .. } if lang == "rust"
        ));
        let a = analyze(src, &[Touch::point(0)]);
        assert!(
            a.islands.is_empty(),
            "code block islands are off by default"
        );
        assert_eq!(face_text(src, &a, 3, DisplayFace::Muted), vec!["#+AUTHOR:"]);
        assert_eq!(
            face_text(src, &a, 4, DisplayFace::Comment),
            vec!["# comment"]
        );
        assert_eq!(face_text(src, &a, 6, DisplayFace::Muted), vec![":ID:"]);
    }

    #[test]
    fn parsed_headings_carry_metadata() {
        let parsed = parse_org_document(&DocumentText::from(DOC));
        let h = parsed.heading_at(1).expect("heading");
        assert_eq!(h.level, 1);
        assert_eq!(h.keyword.as_deref(), Some("TODO"));
        assert_eq!(h.priority, Some('A'));
        assert_eq!(h.title, "Ship Org support [1/2]");
        assert_eq!(h.tags, vec!["work", "urgent"]);
        assert_eq!(parsed.heading_level(5), Some(4));
        assert_eq!(parsed.heading_level(0), None);
        let est = org_row_estimates(&parsed, &[Touch::point(0)], 10.0);
        assert_eq!(est.len(), parsed.line_count());
        assert!((est[1] - 16.5).abs() < 1e-4);
    }

    #[test]
    fn subtree_ranges_for_org_and_markdown() {
        let org = DocumentText::from("* A\nbody\n** A1\ntext\n* B\n#+begin_src\n* x\n#+end_src\n");
        assert_eq!(OutlineSyntax::detect(&org), OutlineSyntax::Org);
        assert_eq!(org_subtree_range(&org, 0), Some((0, 3)));
        assert_eq!(org_subtree_range(&org, 3), Some((2, 3)));
        assert_eq!(org_subtree_range(&org, 6), Some((4, 8)));
        let md = DocumentText::from("intro\n# A\n## A1\n```\n# no\n```\n# B\nx");
        assert_eq!(OutlineSyntax::detect(&md), OutlineSyntax::Markdown);
        assert_eq!(org_subtree_range(&md, 0), None);
        assert_eq!(org_subtree_range(&md, 1), Some((1, 5)));
        assert_eq!(org_subtree_range(&md, 4), Some((2, 5)));

        let overview = all_heading_fold_ranges(&org, Some(1));
        assert_eq!(
            overview.iter().map(|f| f.as_pair()).collect::<Vec<_>>(),
            vec![(0, 3), (4, 8)]
        );
        let contents = all_heading_fold_ranges(&org, Some(2));
        assert_eq!(
            contents.iter().map(|f| f.as_pair()).collect::<Vec<_>>(),
            vec![(0, 1), (2, 3), (4, 8)]
        );
        assert!(all_heading_fold_ranges(&org, None).is_empty());
    }

    #[test]
    fn org_edge_cases_do_not_panic() {
        for src in [
            "",
            "*",
            "* ",
            "*bold* start",
            "#+",
            "#+BEGIN_SRC",
            "| unclosed",
            "- [",
            "<2026-1",
            "* TODO",
            "* :tag:",
            "/a/ /b",
            "中文 *粗体* end",
        ] {
            let a = analyze(src, &[Touch::point(0)]);
            assert_eq!(
                a.lines.len(),
                DocumentText::from(src).line_count(),
                "{src:?}"
            );
        }
        let a = analyze("中文 *粗体* end\nx", &[Touch::point(20)]);
        assert_eq!(visible("中文 *粗体* end", &a, 0), "中文 粗体 end");
    }

    #[test]
    fn calendar_dates_round_trip_and_reject_invalid_days() {
        use super::CalendarDate;
        for days in [-800_000_i64, -1, 0, 1, 19_000, 20_431, 2_000_000] {
            assert_eq!(CalendarDate::from_days(days).to_days(), days);
        }
        let epoch = CalendarDate::new(1970, 1, 1).expect("epoch");
        assert_eq!(epoch.to_days(), 0);
        let leap = CalendarDate::new(2028, 2, 29).expect("leap day");
        assert_eq!(
            CalendarDate::from_days(leap.to_days() + 1),
            CalendarDate::new(2028, 3, 1).expect("date")
        );
        assert_eq!(CalendarDate::new(2026, 2, 29), None);
        assert_eq!(CalendarDate::new(2026, 13, 1), None);
        assert_eq!(CalendarDate::new(2026, 4, 0), None);
        assert_eq!(
            CalendarDate::parse_iso("2026-12-09 Wed"),
            CalendarDate::new(2026, 12, 9)
        );
        assert_eq!(CalendarDate::parse_iso("2026-1-09"), None);
    }

    #[test]
    fn relative_days_label_future_today_and_past() {
        use super::{CalendarDate, RelativeDay};
        let today = CalendarDate::new(2026, 12, 30).expect("date");
        let at = |days: i64| CalendarDate::from_days(today.to_days() + days);
        let label = |days: i64, active: bool| RelativeDay::between(today, at(days), active).label();
        assert_eq!(label(0, true), "Today");
        assert_eq!(label(1, true), "Tomorrow");
        assert_eq!(label(5, true), "in 5 days", "across the year end");
        assert_eq!(label(-1, true), "1 day overdue");
        assert_eq!(label(-9, true), "9 days overdue");
        assert_eq!(label(-1, false), "Yesterday");
        assert_eq!(label(-4, false), "4 days ago");
        assert!(RelativeDay::between(today, at(-2), true).is_overdue());
        assert!(!RelativeDay::between(today, at(-2), false).is_overdue());
    }

    #[test]
    fn timestamps_and_tags_are_found_with_exact_ranges() {
        use super::{org_tags_in_line, org_timestamps_in_line};
        let ts = org_timestamps_in_line("x <2026-12-09 Wed 09:30-10:00 +1w> [2026-01-02] <nope>");
        assert_eq!(ts.len(), 2);
        assert_eq!(ts[0].range, 2..34);
        assert_eq!(ts[0].time.as_deref(), Some("09:30-10:00"));
        assert!(ts[0].active);
        assert_eq!(ts[1].range, 35..47);
        assert!(!ts[1].active && ts[1].time.is_none());
        assert!(
            org_timestamps_in_line("<2026-02-30 Mon>").is_empty(),
            "invalid day"
        );

        let tags = org_tags_in_line("** DONE Ship it :a:b_2:  ");
        let names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["a", "b_2"]);
        assert_eq!(tags[0].range, 16..18);
        assert_eq!(
            tags[1].range,
            18..23,
            "the last tag takes the closing colon"
        );
        let file = org_tags_in_line("#+FILETAGS: :x:yz:");
        assert_eq!(
            file.iter().map(|t| t.range.clone()).collect::<Vec<_>>(),
            [12..14, 14..18]
        );
        assert!(org_tags_in_line("plain :not:tags:").is_empty());
        assert!(org_tags_in_line("* Title only").is_empty());
    }

    #[test]
    fn org_never_matches_markdown_rust_embeds() {
        let src = "* Heading\n![[src/lib.rs#add_one]]\nafter\n";
        let doc = DocumentText::from(src);
        let parsed = parse_org_document(&doc);
        assert!(
            !parsed
                .blocks()
                .iter()
                .any(|b| matches!(b.kind, MarkdownBlockKind::RustEmbed { .. }))
        );
        let analysis = analyze_parsed_org(&parsed, &doc, &[Touch::point(0)], MarkdownOptions::RICH);
        assert!(analysis.islands.is_empty());
    }
}
