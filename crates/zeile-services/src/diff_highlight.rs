//! Syntax highlighting and changed-word emphasis for parsed diffs.
//!
//! Every [`DiffLine`] gets [`DiffLine::spans`] (syntax) and
//! [`DiffLine::emphasis`] (changed words), both UTF-8 byte ranges relative to
//! the line's `text`.
//!
//! Highlighting has two modes, chosen per line:
//!
//! - **Full file** ([`highlight_parsed_diff_with_files`]): the old and new
//!   file text is parsed once with [`SyntaxEngine`], and each diff line takes
//!   the spans of its line in that file. Multi-line strings, block comments,
//!   and enclosing items are exact. A line is only used when the file's line
//!   reads exactly like the diff line, so a stale or filtered source can never
//!   paint the wrong tokens.
//! - **Fragment** ([`highlight_parsed_diff_partial`]): when no file text is
//!   available (commit and pull request patches, a missing blob, an oversized
//!   file), each hunk side is rebuilt as a contiguous fragment (context plus
//!   removed lines, context plus added lines) and parsed on its own.
//!   Tree-sitter's error recovery still classifies keywords, types,
//!   functions, strings, comments, and operators in partial code; Morrow,
//!   Markdown, and Org use the crate's line lexers. When the hunk header names
//!   an enclosing scope (`@@ -31,6 +31,9 @@ impl fmt::Display for Value`) and
//!   the hunk starts indented, that scope is replayed as a one-line preamble
//!   (`impl fmt::Display for Value {`) so methods and fields parse in context.
//!
//! [`compute_intraline_emphasis`] pairs each run of removed lines with the
//! added lines that follow it and records the changed words of similar pairs.
//! [`parse_multi_file_diff`] splits a whole `git show`, `gh pr diff`, or
//! `glab mr diff` patch into files and runs both passes on each.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use similar::{Algorithm, DiffTag, TextDiff};
use zeile_core::{BufferId, DocumentText, LanguageId, LineIdx, Revision};

use crate::git::{DiffHunk, DiffLineKind, ParsedFileDiff, parse_unified_diff};
use crate::syntax::{SyntaxEngine, SyntaxSpan, has_tree_sitter_grammar};

/// The largest file text highlighted as a whole; larger files fall back to
/// fragment highlighting.
pub const MAX_HIGHLIGHT_SOURCE_BYTES: usize = 2 * 1024 * 1024;

/// Lines longer than this get no changed-word emphasis (minified code would
/// make the word diff slow and the result useless).
pub const MAX_INTRALINE_BYTES: usize = 4096;

/// Below this share of unchanged non-blank text, a removed/added pair counts
/// as rewritten rather than edited and gets no emphasis.
const MIN_INTRALINE_SIMILARITY: f32 = 0.4;

const INTRALINE_TIMEOUT: Duration = Duration::from_millis(50);

/// Engine slots for the local, throwaway parses of this module.
const OLD_FILE: BufferId = BufferId(1);
const NEW_FILE: BufferId = BufferId(2);
const FRAGMENT: BufferId = BufferId(3);

/// True when [`SyntaxEngine`] produces spans for `language`: a linked
/// Tree-sitter grammar or one of the line lexers (Morrow, Markdown, Org).
#[must_use]
pub fn language_highlights(language: LanguageId) -> bool {
    has_tree_sitter_grammar(language)
        || matches!(
            language,
            LanguageId::Morrow | LanguageId::Markdown | LanguageId::Org
        )
}

/// Highlights `diff` from the full old and new file text: `old_src` for
/// removed lines (a `HEAD:` or index blob), `new_src` for added and context
/// lines (the index blob or working tree file). Each side is parsed once.
/// Lines whose side has no source, lies out of range, or reads differently
/// from the diff fall back to fragment highlighting of their hunk (see the
/// module docs). Replaces any earlier spans. The language follows
/// [`LanguageId::from_path`] of `diff.path`.
pub fn highlight_parsed_diff_with_files(
    diff: &mut ParsedFileDiff,
    old_src: Option<&str>,
    new_src: Option<&str>,
) {
    highlight_with_engine(&mut SyntaxEngine::new(), diff, old_src, new_src);
}

/// Highlights `diff` from its hunks alone, for patches whose files are not on
/// disk (commits, pull and merge requests, pasted hunks). Each hunk side is
/// rebuilt as a contiguous fragment and parsed on its own (see the module
/// docs). Replaces any earlier spans.
pub fn highlight_parsed_diff_partial(diff: &mut ParsedFileDiff) {
    highlight_with_engine(&mut SyntaxEngine::new(), diff, None, None);
}

/// [`highlight_parsed_diff_with_files`] with a caller's engine, so a
/// multi-file patch reuses its Tree-sitter parsers.
pub(crate) fn highlight_with_engine(
    engine: &mut SyntaxEngine,
    diff: &mut ParsedFileDiff,
    old_src: Option<&str>,
    new_src: Option<&str>,
) {
    for line in diff.hunks.iter_mut().flat_map(|h| h.lines.iter_mut()) {
        line.spans.clear();
    }
    if diff.binary || diff.hunks.is_empty() {
        return;
    }
    let language = LanguageId::from_path(Path::new(&diff.path));
    if !language_highlights(language) {
        return;
    }
    let old_full = old_src.and_then(|s| FullSource::new(engine, language, s, diff, Side::Old));
    let new_full = new_src.and_then(|s| FullSource::new(engine, language, s, diff, Side::New));
    for hunk in &mut diff.hunks {
        let spans = hunk_spans(engine, language, hunk, old_full.as_ref(), new_full.as_ref());
        for (line, spans) in hunk.lines.iter_mut().zip(spans) {
            line.spans = spans;
        }
    }
}

/// Which file of a diff a line is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Old,
    New,
}

impl Side {
    /// True for the line kinds present in this side's file.
    fn includes(self, kind: DiffLineKind) -> bool {
        matches!(
            (self, kind),
            (_, DiffLineKind::Context)
                | (Self::Old, DiffLineKind::Removed)
                | (Self::New, DiffLineKind::Added)
        )
    }

    /// The `(start, count)` of `hunk` in this side's file.
    fn range(self, hunk: &DiffHunk) -> (u32, u32) {
        match self {
            Self::Old => (hunk.old_start, hunk.old_count),
            Self::New => (hunk.new_start, hunk.new_count),
        }
    }
}

/// One side's file text, parsed once, with spans for every hunk's lines.
struct FullSource {
    doc: DocumentText,
    /// Spans keyed by zero-based line, only for lines inside hunks.
    spans: BTreeMap<usize, Vec<SyntaxSpan>>,
}

impl FullSource {
    fn new(
        engine: &mut SyntaxEngine,
        language: LanguageId,
        src: &str,
        diff: &ParsedFileDiff,
        side: Side,
    ) -> Option<Self> {
        if src.len() > MAX_HIGHLIGHT_SOURCE_BYTES {
            return None;
        }
        let doc = DocumentText::from(sanitize_text(src).as_ref());
        let id = match side {
            Side::Old => OLD_FILE,
            Side::New => NEW_FILE,
        };
        engine.parse(id, language, Revision(0), &doc);
        let mut spans = BTreeMap::new();
        for hunk in &diff.hunks {
            let (start, count) = side.range(hunk);
            if count == 0 {
                continue;
            }
            let first = start.saturating_sub(1) as usize;
            spans.extend(engine.highlight_range(id, &doc, first..first + count as usize));
        }
        engine.remove(id);
        Some(Self { doc, spans })
    }

    /// The spans of 1-based `line_no`, when the file's line reads exactly
    /// `text`.
    fn line(&self, line_no: Option<u32>, text: &str) -> Option<Vec<SyntaxSpan>> {
        let idx = (line_no? as usize).checked_sub(1)?;
        if idx >= self.doc.line_count() {
            return None;
        }
        if self.doc.line_text_without_newline(LineIdx(idx)) != sanitize_text(text) {
            return None;
        }
        Some(clamp_spans(
            self.spans.get(&idx).cloned().unwrap_or_default(),
            text,
        ))
    }
}

/// Spans for every line of `hunk`, in order: full-file spans where they fit,
/// fragment spans otherwise. Context lines prefer the new file, then the old
/// one. Fragments are only parsed for sides that need them.
fn hunk_spans(
    engine: &mut SyntaxEngine,
    language: LanguageId,
    hunk: &DiffHunk,
    old_full: Option<&FullSource>,
    new_full: Option<&FullSource>,
) -> Vec<Vec<SyntaxSpan>> {
    let full = |src: Option<&FullSource>, line_no: Option<u32>, text: &str| {
        src.and_then(|s| s.line(line_no, text))
    };
    let mut old_fragment: Option<Vec<Option<Vec<SyntaxSpan>>>> = None;
    let mut new_fragment: Option<Vec<Option<Vec<SyntaxSpan>>>> = None;
    let mut out = Vec::with_capacity(hunk.lines.len());
    for (i, line) in hunk.lines.iter().enumerate() {
        let spans = match line.kind {
            DiffLineKind::Header => None,
            DiffLineKind::Removed => full(old_full, line.old_line, &line.text).or_else(|| {
                old_fragment
                    .get_or_insert_with(|| fragment_spans(engine, language, hunk, Side::Old))[i]
                    .clone()
            }),
            DiffLineKind::Added => full(new_full, line.new_line, &line.text).or_else(|| {
                new_fragment
                    .get_or_insert_with(|| fragment_spans(engine, language, hunk, Side::New))[i]
                    .clone()
            }),
            DiffLineKind::Context => full(new_full, line.new_line, &line.text)
                .or_else(|| full(old_full, line.old_line, &line.text))
                .or_else(|| {
                    new_fragment
                        .get_or_insert_with(|| fragment_spans(engine, language, hunk, Side::New))[i]
                        .clone()
                }),
        };
        out.push(spans.unwrap_or_default());
    }
    out
}

/// Parses one side of `hunk` as a contiguous fragment and returns spans for
/// that side's lines, aligned with `hunk.lines` (`None` for the other side's
/// lines and headers).
fn fragment_spans(
    engine: &mut SyntaxEngine,
    language: LanguageId,
    hunk: &DiffHunk,
    side: Side,
) -> Vec<Option<Vec<SyntaxSpan>>> {
    let indent = |t: &str| t.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
    let non_blank = |t: &str| !t.trim().is_empty();
    let included = || {
        hunk.lines
            .iter()
            .filter(move |l| side.includes(l.kind))
            .map(|l| l.text.as_str())
    };
    // Python blocks are indentation: shift the fragment left so its
    // shallowest line is top level, and let the preamble open the scope of
    // any deeper lines before it.
    let dedent = if language == LanguageId::Python {
        included()
            .filter(|t| non_blank(t))
            .map(indent)
            .min()
            .unwrap_or(0)
    } else {
        0
    };
    let first_indented = included()
        .find(|t| non_blank(t))
        .is_some_and(|t| indent(t) > dedent);
    let preamble = if first_indented {
        scope_preamble(language, hunk_context(&hunk.header))
    } else {
        None
    };
    // Per hunk line: the fragment row and the indentation bytes cut from it.
    let mut rows: Vec<Option<(usize, usize)>> = vec![None; hunk.lines.len()];
    let mut body = String::new();
    let mut body_rows = 0;
    for (i, line) in hunk.lines.iter().enumerate() {
        if side.includes(line.kind) {
            let cut = indent(&line.text).min(dedent);
            body.push_str(&sanitize_text(&line.text[cut..]));
            body.push('\n');
            rows[i] = Some((body_rows, cut));
            body_rows += 1;
        }
    }
    if body_rows == 0 {
        return vec![None; hunk.lines.len()];
    }
    // Balance the braces a fragment cut open, so Tree-sitter sees whole
    // items rather than error nodes: openers before it for closers it
    // starts with (inside the preamble's scope, shaped as a function body so
    // statements are valid), closers after it for blocks it leaves open.
    let mut text = String::new();
    let mut body_start = 0;
    let (min_depth, end_depth) = brace_balance(language, &body).unwrap_or((0, 0));
    let preamble_opens = i32::from(preamble.as_deref().is_some_and(|p| p.ends_with('{')));
    let openers = (-min_depth - preamble_opens).max(0);
    if let Some(preamble) = &preamble {
        text.push_str(&sanitize_text(preamble));
        text.push('\n');
        body_start += 1;
    }
    if openers > 0 {
        text.push_str(&synthetic_openers(language, openers as usize));
        text.push('\n');
        body_start += 1;
    }
    text.push_str(&body);
    let closers = openers + preamble_opens + end_depth;
    if closers > 0 {
        text.push_str(&"}".repeat(closers as usize));
        text.push('\n');
    }
    let row = body_start + body_rows;
    let rows: Vec<Option<(usize, usize)>> = rows
        .into_iter()
        .map(|r| r.map(|(r, cut)| (r + body_start, cut)))
        .collect();
    let doc = DocumentText::from(text.as_str());
    engine.parse(FRAGMENT, language, Revision(0), &doc);
    let mut spans = engine.highlight_range(FRAGMENT, &doc, body_start..row);
    engine.remove(FRAGMENT);
    rows.iter()
        .zip(&hunk.lines)
        .map(|(r, line)| {
            r.map(|(r, cut)| {
                let shifted = spans
                    .remove(&r)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| SyntaxSpan {
                        start_byte: s.start_byte + cut,
                        end_byte: s.end_byte + cut,
                        kind: s.kind,
                    })
                    .collect();
                clamp_spans(shifted, &line.text)
            })
        })
        .collect()
}

/// The text after the second `@@` of a hunk header: git's enclosing-scope
/// line (`fn main() {`, `impl Foo for Bar`, `def run(self):`), or `""`.
fn hunk_context(header: &str) -> &str {
    header
        .strip_prefix("@@ ")
        .and_then(|rest| rest.split_once(" @@"))
        .map_or("", |(_, ctx)| ctx.trim())
}

/// A one-line scope opener replayed before a fragment so its lines parse
/// inside their enclosing item, or `None` when `context` does not open one.
fn scope_preamble(language: LanguageId, context: &str) -> Option<String> {
    let ctx = context.trim();
    if ctx.is_empty() || !has_tree_sitter_grammar(language) || !brackets_balanced(ctx) {
        return None;
    }
    match language {
        LanguageId::Python => ctx.ends_with(':').then(|| ctx.to_owned()),
        LanguageId::Bash => ctx.ends_with('{').then(|| ctx.to_owned()),
        LanguageId::Rust | LanguageId::C | LanguageId::Go | LanguageId::JavaScript => {
            if ctx.ends_with('{') {
                return Some(ctx.to_owned());
            }
            if ctx.ends_with([';', ',', '(', '[', '=', '}', '\\']) {
                return None;
            }
            opens_brace_scope(language, ctx).then(|| format!("{ctx} {{"))
        }
        _ => None,
    }
}

/// True for an item header that takes a `{ … }` body in `language`.
fn opens_brace_scope(language: LanguageId, ctx: &str) -> bool {
    let words: Vec<&str> = ctx.split_whitespace().take(6).collect();
    let has_word = |keywords: &[&str]| {
        words.iter().any(|w| {
            keywords
                .iter()
                .any(|k| w == k || w.strip_prefix(k).is_some_and(|r| r.starts_with('<')))
        })
    };
    match language {
        LanguageId::Rust => has_word(&[
            "fn", "impl", "trait", "mod", "struct", "enum", "union", "loop",
        ]),
        LanguageId::Go => {
            words.first() == Some(&"func")
                || (words.first() == Some(&"type")
                    && (ctx.ends_with("struct") || ctx.ends_with("interface")))
        }
        LanguageId::JavaScript => {
            has_word(&["function", "function*", "class"])
                || (ctx.ends_with(')') && !ctx.contains('='))
        }
        LanguageId::C => {
            has_word(&["struct", "union", "enum"]) || (ctx.ends_with(')') && ctx.contains('('))
        }
        _ => false,
    }
}

/// `n` scope openers on one line: a throwaway function body, then plain
/// blocks, so statements inside them parse.
fn synthetic_openers(language: LanguageId, n: usize) -> String {
    let first = match language {
        LanguageId::Rust => "fn __zeile_fragment() {",
        LanguageId::C => "void __zeile_fragment(void) {",
        LanguageId::Go => "func __zeile_fragment() {",
        LanguageId::JavaScript => "function __zeile_fragment() {",
        _ => "{",
    };
    format!("{first}{}", "{".repeat(n.saturating_sub(1)))
}

/// `(lowest, final)` brace depth of `text` for brace languages, counting
/// `{` and `}` outside strings and comments that open and close on one line;
/// `None` for other languages.
fn brace_balance(language: LanguageId, text: &str) -> Option<(i32, i32)> {
    let single_quoted_strings = match language {
        LanguageId::C | LanguageId::Go | LanguageId::JavaScript => true,
        LanguageId::Rust | LanguageId::Json => false,
        _ => return None,
    };
    let (mut depth, mut lowest) = (0i32, 0i32);
    for line in text.lines() {
        let mut chars = line.chars().peekable();
        let mut quote: Option<char> = None;
        let mut block_comment = false;
        while let Some(c) = chars.next() {
            if block_comment {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    block_comment = false;
                }
                continue;
            }
            if let Some(q) = quote {
                if c == '\\' {
                    chars.next();
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '/' if chars.peek() == Some(&'/') => break,
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    block_comment = true;
                }
                '"' | '`' => quote = Some(c),
                '\'' if single_quoted_strings => quote = Some(c),
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    lowest = lowest.min(depth);
                }
                _ => {}
            }
        }
    }
    Some((lowest, depth))
}

fn brackets_balanced(text: &str) -> bool {
    let count = |c: char| text.chars().filter(|x| *x == c).count();
    count('(') == count(')') && count('[') == count(']')
}

/// `text` with every character the rope treats as a line break, other than
/// `\n` and `\r\n`, replaced by spaces of the same byte length, so rope lines
/// match Git's `\n`-separated lines and byte offsets stay valid.
fn sanitize_text(text: &str) -> Cow<'_, str> {
    let is_break = |c: char| {
        matches!(
            c,
            '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    if !text.contains(is_break) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            out.push(c);
        } else if is_break(c) {
            out.extend(std::iter::repeat_n(' ', c.len_utf8()));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

fn floor_boundary(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `spans` clipped to `text` and moved onto its char boundaries.
fn clamp_spans(spans: Vec<SyntaxSpan>, text: &str) -> Vec<SyntaxSpan> {
    spans
        .into_iter()
        .filter_map(|s| {
            let end = floor_boundary(text, s.end_byte);
            let start = floor_boundary(text, s.start_byte.min(end));
            (end > start).then_some(SyntaxSpan {
                start_byte: start,
                end_byte: end,
                kind: s.kind,
            })
        })
        .collect()
}

// ----- changed-word emphasis -------------------------------------------------

/// Records the changed words of paired lines in [`DiffLine::emphasis`]. Each
/// run of removed lines is paired 1:1, in order, with the run of added lines
/// right after it (`\ No newline` markers in between are skipped); surplus
/// lines stay unpaired. A pair is emphasized only when its lines are similar
/// enough that marking words helps (at least 40% of their non-blank text
/// unchanged) and both are at most [`MAX_INTRALINE_BYTES`]. Words are runs of
/// letters, digits, and `_`, runs of whitespace, or single punctuation
/// characters, so `foo(1)` vs `foo(2)` marks only the digit. Replaces any
/// earlier emphasis.
pub fn compute_intraline_emphasis(diff: &mut ParsedFileDiff) {
    for hunk in &mut diff.hunks {
        for line in &mut hunk.lines {
            line.emphasis.clear();
        }
        let is_marker =
            |kind: DiffLineKind, text: &str| kind == DiffLineKind::Header && text.starts_with('\\');
        let n = hunk.lines.len();
        let mut i = 0;
        while i < n {
            if hunk.lines[i].kind != DiffLineKind::Removed {
                i += 1;
                continue;
            }
            let mut removed = Vec::new();
            while i < n {
                let l = &hunk.lines[i];
                if l.kind == DiffLineKind::Removed {
                    removed.push(i);
                } else if !is_marker(l.kind, &l.text) {
                    break;
                }
                i += 1;
            }
            let mut added = Vec::new();
            while i < n {
                let l = &hunk.lines[i];
                if l.kind == DiffLineKind::Added {
                    added.push(i);
                } else if !is_marker(l.kind, &l.text) {
                    break;
                }
                i += 1;
            }
            for (&r, &a) in removed.iter().zip(&added) {
                if let Some((old, new)) = word_emphasis(&hunk.lines[r].text, &hunk.lines[a].text) {
                    hunk.lines[r].emphasis = old;
                    hunk.lines[a].emphasis = new;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Space,
    Punct,
}

fn char_class(c: char) -> CharClass {
    if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Space
    } else {
        CharClass::Punct
    }
}

/// Words, whitespace runs, and single punctuation characters of `text`, in
/// order; concatenated they are `text`.
fn tokenize(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev: Option<CharClass> = None;
    for (i, c) in text.char_indices() {
        let class = char_class(c);
        let joins = prev == Some(class) && class != CharClass::Punct;
        if !joins && i > start {
            out.push(&text[start..i]);
            start = i;
        }
        prev = Some(class);
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn non_blank_len(tokens: &[&str]) -> usize {
    tokens
        .iter()
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.len())
        .sum()
}

/// Changed byte ranges of the old line and of the new line.
type LineEmphasis = (Vec<Range<usize>>, Vec<Range<usize>>);

/// Changed byte ranges of `old` and `new`, or `None` when the lines are equal,
/// too long, or too different for word emphasis to help.
fn word_emphasis(old: &str, new: &str) -> Option<LineEmphasis> {
    if old == new || old.len() > MAX_INTRALINE_BYTES || new.len() > MAX_INTRALINE_BYTES {
        return None;
    }
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(INTRALINE_TIMEOUT)
        .diff_slices(old_tokens.as_slice(), new_tokens.as_slice());
    let offsets = |tokens: &[&str]| {
        let mut acc = vec![0];
        for t in tokens {
            acc.push(acc.last().copied().unwrap_or(0) + t.len());
        }
        acc
    };
    let (old_at, new_at) = (offsets(&old_tokens), offsets(&new_tokens));
    let mut unchanged = 0;
    let (mut old_ranges, mut new_ranges) = (Vec::new(), Vec::new());
    for op in diff.ops() {
        let (tag, o, n) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => unchanged += non_blank_len(&old_tokens[o]),
            DiffTag::Delete => old_ranges.push(old_at[o.start]..old_at[o.end]),
            DiffTag::Insert => new_ranges.push(new_at[n.start]..new_at[n.end]),
            DiffTag::Replace => {
                old_ranges.push(old_at[o.start]..old_at[o.end]);
                new_ranges.push(new_at[n.start]..new_at[n.end]);
            }
        }
    }
    let total = non_blank_len(&old_tokens) + non_blank_len(&new_tokens);
    if total == 0 {
        return None;
    }
    let similarity = (2 * unchanged) as f32 / total as f32;
    if similarity < MIN_INTRALINE_SIMILARITY {
        return None;
    }
    Some((tidy_ranges(old, old_ranges), tidy_ranges(new, new_ranges)))
}

/// Merges ranges separated only by whitespace and trims whitespace from the
/// ends of ranges that are not whitespace only.
fn tidy_ranges(text: &str, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in ranges.into_iter().filter(|r| r.end > r.start) {
        if let Some(last) = merged.last_mut()
            && r.start >= last.end
            && text[last.end..r.start].trim().is_empty()
        {
            last.end = r.end;
            continue;
        }
        merged.push(r);
    }
    merged
        .into_iter()
        .map(|r| {
            let slice = &text[r.clone()];
            if slice.trim().is_empty() {
                return r;
            }
            let lead = slice.len() - slice.trim_start().len();
            let trail = slice.len() - slice.trim_end().len();
            r.start + lead..r.end - trail
        })
        .collect()
}

// ----- multi-file patches ----------------------------------------------------

/// One file's part of a multi-file patch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct DiffSection {
    /// The path before the change; `None` for an added file.
    pub old_path: Option<String>,
    /// The path after the change; `None` for a deleted file.
    pub new_path: Option<String>,
    /// The section's lines, from its `diff --git` (or `---`) line on.
    pub text: String,
    /// A combined (`diff --cc`) merge section, which has no unified hunks.
    pub combined: bool,
}

impl DiffSection {
    /// The path the file is shown under: the new path, else the old one.
    pub fn path(&self) -> String {
        self.new_path
            .clone()
            .or_else(|| self.old_path.clone())
            .unwrap_or_default()
    }
}

fn strip_eol(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// `(old_count, new_count)` of a `@@ -a,b +c,d @@` header.
fn hunk_counts(line: &str) -> Option<(u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |r: &str| -> Option<u32> {
        match r.split_once(',') {
            Some((_, count)) => count.parse().ok(),
            None => r.parse::<u32>().ok().map(|_| 1),
        }
    };
    Some((count(old)?, count(new)?))
}

/// Splits a patch into per-file sections. A section starts at `diff --git`
/// (or `diff --cc`), or, in plain `diff -u` output, at a `--- ` line followed
/// by `+++ ` once the current file has hunks. Hunk bodies are consumed by
/// their header counts, so content lines such as `--- x` never split a file.
/// Lines before the first file (a commit header, a diffstat) are dropped.
pub(crate) fn split_diff_sections(raw: &str) -> Vec<DiffSection> {
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let mut sections: Vec<DiffSection> = Vec::new();
    let mut seen_hunk = false;
    let (mut old_left, mut new_left) = (0u32, 0u32);
    for (i, line) in lines.iter().enumerate() {
        let bare = strip_eol(line);
        if old_left > 0 || new_left > 0 {
            let in_body = match bare.as_bytes().first() {
                Some(b'+') => {
                    new_left = new_left.saturating_sub(1);
                    true
                }
                Some(b'-') => {
                    old_left = old_left.saturating_sub(1);
                    true
                }
                Some(b' ') | None => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    true
                }
                Some(b'\\') => true,
                _ => {
                    // A malformed hunk ends early.
                    old_left = 0;
                    new_left = 0;
                    false
                }
            };
            if in_body {
                if let Some(s) = sections.last_mut() {
                    s.text.push_str(line);
                }
                continue;
            }
        }
        let git_header = bare.starts_with("diff --git ");
        let combined = bare.starts_with("diff --cc ") || bare.starts_with("diff --combined ");
        let plain_header = bare.starts_with("--- ")
            && lines.get(i + 1).is_some_and(|n| n.starts_with("+++ "))
            && (sections.is_empty() || seen_hunk);
        if git_header || combined || plain_header {
            sections.push(DiffSection {
                combined,
                ..DiffSection::default()
            });
            seen_hunk = false;
        }
        let Some(section) = sections.last_mut() else {
            continue;
        };
        section.text.push_str(line);
        if bare.starts_with("@@ ")
            && let Some((old, new)) = hunk_counts(bare)
        {
            seen_hunk = true;
            (old_left, new_left) = (old, new);
        }
    }
    for section in &mut sections {
        (section.old_path, section.new_path) = section_paths(&section.text);
    }
    sections
}

/// Decodes a C-style quoted path (`"a/caf\303\251.rs"`); the text after the
/// closing quote is returned too.
fn unquote_c(quoted: &str) -> Option<(String, &str)> {
    let body = quoted.strip_prefix('"')?;
    let bytes = body.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &body[i + 1..])),
            b'\\' => {
                let next = *bytes.get(i + 1)?;
                if (b'0'..=b'7').contains(&next) {
                    let digits = bytes.get(i + 1..i + 4)?;
                    let text = std::str::from_utf8(digits).ok()?;
                    out.push(u8::from_str_radix(text, 8).ok()?);
                    i += 4;
                    continue;
                }
                out.push(match next {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b'f' => 0x0C,
                    b'v' => 0x0B,
                    other => other,
                });
                i += 2;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

/// A path from a `---`/`+++` line or a header field: unquoted, without a
/// trailing timestamp, without `prefix` (`a/`, `b/`); `None` for
/// `/dev/null`.
fn header_path(value: &str, prefix: &str) -> Option<String> {
    let value = value.trim_end();
    let path = if value.starts_with('"') {
        unquote_c(value).map(|(p, _)| p)?
    } else {
        value.split('\t').next().unwrap_or_default().to_owned()
    };
    if path == "/dev/null" || path.is_empty() {
        return None;
    }
    Some(
        path.strip_prefix(prefix)
            .map_or(path.clone(), str::to_owned),
    )
}

/// `(old, new)` paths of a `diff --git a/x b/y` line.
fn git_header_paths(rest: &str) -> (Option<String>, Option<String>) {
    if rest.starts_with('"') {
        let Some((old, tail)) = unquote_c(rest) else {
            return (None, None);
        };
        let old = old.strip_prefix("a/").map(str::to_owned).or(Some(old));
        return (old, header_path(tail.trim_start(), "b/"));
    }
    // `a/P b/P` for every non-rename: split in the middle when both halves
    // name the same path, so paths with spaces survive.
    if let Some(body) = rest.strip_prefix("a/")
        && body.len() >= 3
        && (body.len() - 3) % 2 == 0
    {
        let half = (body.len() - 3) / 2;
        if body.is_char_boundary(half)
            && let (left, Some(right)) = (&body[..half], body[half..].strip_prefix(" b/"))
            && left == right
        {
            return (Some(left.to_owned()), Some(right.to_owned()));
        }
    }
    match rest.rsplit_once(" b/") {
        Some((old, new)) => (
            Some(old.strip_prefix("a/").unwrap_or(old).to_owned()),
            header_path(new, ""),
        ),
        None => (None, None),
    }
}

/// `(old, new)` paths of one section, from its header lines.
fn section_paths(section: &str) -> (Option<String>, Option<String>) {
    let mut git_paths = (None, None);
    let (mut minus, mut plus) = (None, None);
    let (mut from, mut to) = (None, None);
    let (mut created, mut deleted) = (false, false);
    for line in section.lines() {
        if line.starts_with("@@") {
            break;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            git_paths = git_header_paths(rest);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            minus = Some(header_path(rest, "a/"));
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            plus = Some(header_path(rest, "b/"));
        } else if let Some(rest) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("copy from "))
        {
            from = header_path(rest, "");
        } else if let Some(rest) = line
            .strip_prefix("rename to ")
            .or_else(|| line.strip_prefix("copy to "))
        {
            to = header_path(rest, "");
        } else if line.starts_with("new file mode ") {
            created = true;
        } else if line.starts_with("deleted file mode ") {
            deleted = true;
        }
    }
    let old = minus.unwrap_or_else(|| from.or(git_paths.0));
    let new = plus.unwrap_or_else(|| to.or(git_paths.1));
    (
        if created { None } else { old },
        if deleted { None } else { new },
    )
}

/// Splits a multi-file unified patch (`git show`, `git diff`, `gh pr diff`,
/// `glab mr diff`, or plain `diff -u` output) into one [`ParsedFileDiff`]
/// per file, each with fragment syntax highlighting
/// ([`highlight_parsed_diff_partial`]) and changed-word emphasis
/// ([`compute_intraline_emphasis`]). A file is named by its new path, or its
/// old path when deleted. Combined merge sections (`diff --cc`) are skipped.
#[must_use]
pub fn parse_multi_file_diff(raw: &str) -> Vec<ParsedFileDiff> {
    let mut engine = SyntaxEngine::new();
    split_diff_sections(raw)
        .into_iter()
        .filter(|s| !s.combined)
        .map(|section| {
            let mut diff = parse_unified_diff(&section.path(), false, &section.text);
            highlight_with_engine(&mut engine, &mut diff, None, None);
            compute_intraline_emphasis(&mut diff);
            diff
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::SyntaxTokenKind as K;

    /// The text of every span of `line` with its kind.
    fn tokens(text: &str, spans: &[SyntaxSpan]) -> Vec<(String, K)> {
        spans
            .iter()
            .map(|s| (text[s.start_byte..s.end_byte].to_owned(), s.kind))
            .collect()
    }

    fn has(text: &str, spans: &[SyntaxSpan], token: &str, kind: K) -> bool {
        tokens(text, spans)
            .iter()
            .any(|(t, k)| t == token && *k == kind)
    }

    /// The line of `diff` whose text is `text` (first match).
    fn line<'a>(diff: &'a ParsedFileDiff, text: &str) -> &'a crate::git::DiffLine {
        diff.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .find(|l| l.text == text)
            .unwrap_or_else(|| panic!("no line {text:?}"))
    }

    fn assert_has(diff: &ParsedFileDiff, text: &str, token: &str, kind: K) {
        let l = line(diff, text);
        assert!(
            has(&l.text, &l.spans, token, kind),
            "{token:?} as {kind:?} in {text:?}: {:?}",
            tokens(&l.text, &l.spans)
        );
    }

    fn assert_spans_valid(diff: &ParsedFileDiff) {
        for l in diff.hunks.iter().flat_map(|h| &h.lines) {
            let mut end = 0;
            for s in &l.spans {
                assert!(s.start_byte >= end && s.start_byte < s.end_byte, "{l:?}");
                assert!(s.end_byte <= l.text.len(), "{l:?}");
                assert!(
                    l.text.is_char_boundary(s.start_byte) && l.text.is_char_boundary(s.end_byte)
                );
                end = s.end_byte;
            }
            for r in &l.emphasis {
                assert!(r.start < r.end && r.end <= l.text.len(), "{l:?}");
                assert!(l.text.is_char_boundary(r.start) && l.text.is_char_boundary(r.end));
            }
            if l.kind == DiffLineKind::Header {
                assert!(l.spans.is_empty() && l.emphasis.is_empty());
            }
        }
    }

    const OLD_RS: &str = "\
/// Doubles a value.
///
/// The doc comment spans lines.
pub fn double(x: i32) -> i32 {
    x * 2
}

/* A block comment
   that keeps going
   across lines */
const GREETING: &str = \"hi
there\";

fn main() {
    println!(\"{}\", double(2));
}
";

    const NEW_RS: &str = "\
/// Doubles a value.
///
/// The doc comment spans lines.
pub fn double(x: i32) -> i32 {
    x * 3
}

/* A block comment
   that keeps going
   across lines, still */
const GREETING: &str = \"hi
there\";

fn main() {
    println!(\"{}\", double(4));
    let total: u64 = 7;
}
";

    fn unified(path: &str, old: &str, new: &str) -> String {
        let body = similar::TextDiff::from_lines(old, new)
            .unified_diff()
            .context_radius(1)
            .header(&format!("a/{path}"), &format!("b/{path}"))
            .to_string();
        format!("diff --git a/{path} b/{path}\n{body}")
    }

    #[test]
    fn full_file_rust_highlighting_is_exact_for_multiline_constructs() {
        let raw = unified("src/lib.rs", OLD_RS, NEW_RS);
        let mut diff = parse_unified_diff("src/lib.rs", false, &raw);
        assert!(diff.hunks.len() >= 2, "{diff:#?}");
        highlight_parsed_diff_with_files(&mut diff, Some(OLD_RS), Some(NEW_RS));
        assert_spans_valid(&diff);
        // A doc comment line in context, the middle of a block comment, and
        // the second line of a string literal: only a full parse knows.
        assert_has(
            &diff,
            "   that keeps going",
            "   that keeps going",
            K::Comment,
        );
        assert_has(
            &diff,
            "   across lines */",
            "   across lines */",
            K::Comment,
        );
        assert_has(
            &diff,
            "   across lines, still */",
            "   across lines, still */",
            K::Comment,
        );
        assert_has(&diff, "    x * 2", "2", K::Number);
        assert_has(&diff, "    x * 3", "3", K::Number);
        assert_has(&diff, "    let total: u64 = 7;", "let", K::Keyword);
        assert_has(&diff, "    let total: u64 = 7;", "u64", K::Type);
        assert_has(
            &diff,
            "    println!(\"{}\", double(4));",
            "println",
            K::Macro,
        );
        assert_has(
            &diff,
            "    println!(\"{}\", double(2));",
            "\"{}\"",
            K::String,
        );

        // The same diff without sources cannot know the block comment.
        let mut partial = parse_unified_diff("src/lib.rs", false, &raw);
        highlight_parsed_diff_partial(&mut partial);
        assert!(!has(
            "   that keeps going",
            &line(&partial, "   that keeps going").spans,
            "   that keeps going",
            K::Comment
        ));
    }

    #[test]
    fn full_file_mode_falls_back_to_fragments_for_mismatched_lines() {
        let raw = unified("src/lib.rs", OLD_RS, NEW_RS);
        let mut diff = parse_unified_diff("src/lib.rs", false, &raw);
        // A stale new source: every new-side line falls back to fragments,
        // and lines past its end are out of range.
        highlight_parsed_diff_with_files(&mut diff, Some(OLD_RS), Some("fn other() {}\n"));
        assert_spans_valid(&diff);
        assert_has(&diff, "    let total: u64 = 7;", "let", K::Keyword);
        assert_has(&diff, "    let total: u64 = 7;", "7", K::Number);
        // The old side still comes from the full file.
        assert_has(&diff, "    x * 2", "2", K::Number);
        // No sources at all is the same as partial highlighting.
        let mut none = parse_unified_diff("src/lib.rs", false, &raw);
        highlight_parsed_diff_with_files(&mut none, None, None);
        let mut partial = parse_unified_diff("src/lib.rs", false, &raw);
        highlight_parsed_diff_partial(&mut partial);
        assert_eq!(none, partial);
    }

    #[test]
    fn partial_rust_fragment_starting_mid_function_highlights() {
        let raw = "\
diff --git a/src/value.rs b/src/value.rs
--- a/src/value.rs
+++ b/src/value.rs
@@ -31,5 +31,7 @@ impl fmt::Display for Value
     fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
         match self {
-            Value::Int(n) => write!(f, \"{n}\"),
+            Value::Int(n) => write!(f, \"{n:>4}\"),
+            // Strings are quoted.
+            Value::Str(s) => write!(f, \"{s:?}\"),
             Value::Bool(b) => b.fmt(f),
         }
";
        let mut diff = parse_unified_diff("src/value.rs", false, raw);
        highlight_parsed_diff_partial(&mut diff);
        assert_spans_valid(&diff);
        let sig = "    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {";
        assert_has(&diff, sig, "fn", K::Keyword);
        assert_has(&diff, sig, "fmt", K::Function);
        assert_has(&diff, sig, "self", K::Keyword);
        assert_has(&diff, sig, "Formatter", K::Type);
        assert_has(&diff, sig, "Result", K::Type);
        assert_has(&diff, "        match self {", "match", K::Keyword);
        let added = "            Value::Int(n) => write!(f, \"{n:>4}\"),";
        assert_has(&diff, added, "write", K::Macro);
        assert_has(&diff, added, "\"{n:>4}\"", K::String);
        assert_has(&diff, added, "=>", K::Operator);
        assert_has(
            &diff,
            "            // Strings are quoted.",
            "// Strings are quoted.",
            K::Comment,
        );
        let removed = "            Value::Int(n) => write!(f, \"{n}\"),";
        assert_has(&diff, removed, "\"{n}\"", K::String);
        assert_has(&diff, removed, "=>", K::Operator);
        // Headers stay plain.
        assert!(diff.hunks[0].lines[0].spans.is_empty());
    }

    #[test]
    fn scope_preambles_follow_the_hunk_header() {
        let rust = LanguageId::Rust;
        assert_eq!(
            scope_preamble(rust, "impl fmt::Display for Value").as_deref(),
            Some("impl fmt::Display for Value {")
        );
        assert_eq!(
            scope_preamble(rust, "pub(crate) fn run<T: Copy>(x: T) -> T").as_deref(),
            Some("pub(crate) fn run<T: Copy>(x: T) -> T {")
        );
        assert_eq!(
            scope_preamble(rust, "fn main() {").as_deref(),
            Some("fn main() {")
        );
        assert_eq!(scope_preamble(rust, "pub fn long("), None);
        assert_eq!(scope_preamble(rust, "use std::fmt;"), None);
        assert_eq!(scope_preamble(rust, ""), None);
        assert_eq!(
            scope_preamble(LanguageId::Python, "def area(self):").as_deref(),
            Some("def area(self):")
        );
        assert_eq!(scope_preamble(LanguageId::Python, "x = 1"), None);
        assert_eq!(
            scope_preamble(LanguageId::Go, "func (s *Server) Run() error").as_deref(),
            Some("func (s *Server) Run() error {")
        );
        assert_eq!(
            scope_preamble(LanguageId::JavaScript, "class Widget extends Base").as_deref(),
            Some("class Widget extends Base {")
        );
        assert_eq!(
            scope_preamble(LanguageId::C, "static int parse(const char *s)").as_deref(),
            Some("static int parse(const char *s) {")
        );
        assert_eq!(scope_preamble(LanguageId::Morrow, "fn main() {"), None);
        assert_eq!(
            hunk_context("@@ -31,6 +31,9 @@ impl fmt::Display for Value"),
            "impl fmt::Display for Value"
        );
        assert_eq!(hunk_context("@@ -1 +1 @@"), "");
    }

    #[test]
    fn fragments_are_brace_balanced() {
        assert_eq!(
            brace_balance(LanguageId::Rust, "    }\n}\nfn x() {\n    let s = \"{\";\n"),
            Some((-2, -1))
        );
        assert_eq!(
            brace_balance(LanguageId::JavaScript, "f('{', `}`); // {\n/* } */ {\n"),
            Some((0, 1))
        );
        assert_eq!(brace_balance(LanguageId::Python, "{"), None);
        // A hunk that closes two blocks and opens a new item still knows the
        // new function.
        let raw = "\
--- a/src/b.rs
+++ b/src/b.rs
@@ -8,4 +8,7 @@ impl Server
         self.stop();
     }
 }
+
+fn restart(server: &mut Server) -> bool {
+    server.start()
";
        let mut diff = parse_unified_diff("src/b.rs", false, raw);
        highlight_parsed_diff_partial(&mut diff);
        let sig = "fn restart(server: &mut Server) -> bool {";
        assert_has(&diff, sig, "restart", K::Function);
        assert_has(&diff, sig, "bool", K::Type);
        assert_has(&diff, "    server.start()", "start", K::Function);
        assert_has(&diff, "        self.stop();", "stop", K::Function);
    }

    #[test]
    fn partial_python_fragment_highlights() {
        let raw = "\
--- a/shapes.py
+++ b/shapes.py
@@ -10,4 +10,5 @@ class Circle(Shape):
         self.radius = radius

     def area(self):
-        return 3.14 * self.radius ** 2
+        \"\"\"The enclosed area.\"\"\"
+        return math.pi * self.radius ** 2
";
        let diff = parse_multi_file_diff(raw);
        assert_eq!(diff.len(), 1);
        let diff = &diff[0];
        assert_eq!(diff.path, "shapes.py");
        assert_spans_valid(diff);
        assert_has(diff, "    def area(self):", "def", K::Keyword);
        assert_has(diff, "    def area(self):", "area", K::Function);
        assert_has(
            diff,
            "        return 3.14 * self.radius ** 2",
            "return",
            K::Keyword,
        );
        assert_has(
            diff,
            "        return 3.14 * self.radius ** 2",
            "3.14",
            K::Number,
        );
        assert_has(
            diff,
            "        \"\"\"The enclosed area.\"\"\"",
            "\"\"\"The enclosed area.\"\"\"",
            K::String,
        );
        assert_has(
            diff,
            "        return math.pi * self.radius ** 2",
            "return",
            K::Keyword,
        );
    }

    #[test]
    fn partial_morrow_and_markdown_use_the_line_lexers() {
        let raw = "\
diff --git a/config.mr b/config.mr
--- a/config.mr
+++ b/config.mr
@@ -3,3 +3,3 @@ pub fn main() {
   let theme = \"dark\"
-  let size = 13
+  let size = 14
 }
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1,2 +1,2 @@
-# Old title
+# New title
 Body text.
";
        let files = parse_multi_file_diff(raw);
        assert_eq!(files.len(), 2);
        let mr = &files[0];
        assert_eq!(mr.path, "config.mr");
        assert_spans_valid(mr);
        assert_has(mr, "  let theme = \"dark\"", "let", K::Keyword);
        assert_has(mr, "  let theme = \"dark\"", "\"dark\"", K::String);
        assert_has(mr, "  let size = 14", "14", K::Number);
        assert_has(mr, "  let size = 13", "13", K::Number);
        let md = &files[1];
        assert_eq!(md.path, "README.md");
        assert!(!line(md, "# New title").spans.is_empty());
    }

    #[test]
    fn intraline_emphasis_marks_the_changed_token() {
        let raw = "\
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,4 @@
 fn main() {
-    let limit = compute(10, \"slow\");
+    let limit = compute(25, \"slow\");
     run();
 }
";
        let mut diff = parse_unified_diff("src/a.rs", false, raw);
        compute_intraline_emphasis(&mut diff);
        let old = line(&diff, "    let limit = compute(10, \"slow\");");
        let new = line(&diff, "    let limit = compute(25, \"slow\");");
        let pick = |l: &crate::git::DiffLine| {
            l.emphasis
                .iter()
                .map(|r| l.text[r.clone()].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(pick(old), vec!["10"]);
        assert_eq!(pick(new), vec!["25"]);
        assert!(line(&diff, "    run();").emphasis.is_empty());
        assert_spans_valid(&diff);
    }

    #[test]
    fn intraline_emphasis_pairs_runs_and_skips_rewrites() {
        let raw = "\
--- a/notes.txt
+++ b/notes.txt
@@ -1,4 +1,4 @@
-alpha beta gamma
-totally different line
+alpha BETA gamma
+nothing in common here
 tail
-é unicode wörd
+é unicode wort
";
        let mut diff = parse_unified_diff("notes.txt", false, raw);
        compute_intraline_emphasis(&mut diff);
        let pick = |text: &str| {
            let l = line(&diff, text);
            l.emphasis
                .iter()
                .map(|r| l.text[r.clone()].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(pick("alpha beta gamma"), vec!["beta"]);
        assert_eq!(pick("alpha BETA gamma"), vec!["BETA"]);
        assert!(pick("totally different line").is_empty());
        assert!(pick("nothing in common here").is_empty());
        assert_eq!(pick("é unicode wörd"), vec!["wörd"]);
        assert_eq!(pick("é unicode wort"), vec!["wort"]);
        // Recomputing is idempotent.
        let before = diff.clone();
        compute_intraline_emphasis(&mut diff);
        assert_eq!(before, diff);

        let (old, new) = word_emphasis("é unicode wörd", "é unicode wort").expect("similar");
        assert_eq!(&"é unicode wörd"[old[0].clone()], "wörd");
        assert_eq!(&"é unicode wort"[new[0].clone()], "wort");
        // A pure insertion marks only the new words; separated words merge
        // across whitespace.
        let (old, new) = word_emphasis("call(a)", "call(a, b c)").expect("similar");
        assert!(old.is_empty());
        assert_eq!(&"call(a, b c)"[new[0].clone()], ", b c");
        assert_eq!(word_emphasis("same", "same"), None);
        assert_eq!(word_emphasis(&"x".repeat(5000), "y"), None);
        assert_eq!(
            tokenize("foo(bar_1, 2)"),
            vec!["foo", "(", "bar_1", ",", " ", "2", ")"]
        );
    }

    #[test]
    fn multi_file_diff_splits_git_show_output() {
        let raw = "\
commit 0123456789abcdef0123456789abcdef01234567
Author: Zeile Test <zeile@example.invalid>

    Touch several files

    --- not a header: message lines are indented
---
 src/a.rs | 2 +-
diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn a() {
--- old_marker();
+++ new_marker();
 }
diff --git a/docs/new file.md b/docs/new file.md
new file mode 100644
--- /dev/null
+++ b/docs/new file.md
@@ -0,0 +1,2 @@
+# Hello
+World
diff --git a/gone.py b/gone.py
deleted file mode 100644
--- a/gone.py
+++ /dev/null
@@ -1 +0,0 @@
-print(\"bye\")
diff --git a/img.png b/img.png
Binary files a/img.png and b/img.png differ
diff --git a/old name.rs b/new name.rs
similarity index 100%
rename from old name.rs
rename to new name.rs
diff --git \"a/caf\\303\\251.rs\" \"b/caf\\303\\251.rs\"
--- \"a/caf\\303\\251.rs\"
+++ \"b/caf\\303\\251.rs\"
@@ -1 +1 @@
-const A: u8 = 1;
+const A: u8 = 2;
";
        let sections = split_diff_sections(raw);
        let paths: Vec<(Option<&str>, Option<&str>)> = sections
            .iter()
            .map(|s| (s.old_path.as_deref(), s.new_path.as_deref()))
            .collect();
        assert_eq!(
            paths,
            vec![
                (Some("src/a.rs"), Some("src/a.rs")),
                (None, Some("docs/new file.md")),
                (Some("gone.py"), None),
                (Some("img.png"), Some("img.png")),
                (Some("old name.rs"), Some("new name.rs")),
                (Some("café.rs"), Some("café.rs")),
            ]
        );
        let files = parse_multi_file_diff(raw);
        let names: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "src/a.rs",
                "docs/new file.md",
                "gone.py",
                "img.png",
                "new name.rs",
                "café.rs"
            ]
        );
        // Content lines that look like headers stay in their hunk.
        let a = &files[0];
        assert_eq!(a.hunks.len(), 1);
        assert_eq!(a.hunks[0].removed(), 1);
        assert_eq!(a.hunks[0].added(), 1);
        assert_eq!(line(a, "-- old_marker();").kind, DiffLineKind::Removed);
        assert_has(a, "fn a() {", "fn", K::Keyword);
        assert_eq!(files[1].hunks[0].added(), 2);
        assert_has(&files[2], "print(\"bye\")", "\"bye\"", K::String);
        assert!(files[3].binary && files[3].hunks.is_empty());
        assert!(files[4].hunks.is_empty());
        let cafe = &files[5];
        assert_has(cafe, "const A: u8 = 2;", "const", K::Keyword);
        assert_eq!(
            line(cafe, "const A: u8 = 2;")
                .emphasis
                .iter()
                .map(|r| &line(cafe, "const A: u8 = 2;").text[r.clone()])
                .collect::<Vec<_>>(),
            vec!["2"]
        );
        for f in &files {
            assert_spans_valid(f);
        }
    }

    #[test]
    fn multi_file_diff_splits_plain_unified_diffs() {
        let raw = "\
--- a.js\t2026-01-01 00:00:00
+++ a.js\t2026-01-02 00:00:00
@@ -1 +1 @@
-const x = 1;
+const x = 2;
--- b.go
+++ b.go
@@ -1,2 +1,2 @@
 package main
-func run() {}
+func run() { go work() }
";
        let files = parse_multi_file_diff(raw);
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a.js", "b.go"]
        );
        assert_has(&files[0], "const x = 2;", "const", K::Keyword);
        assert_has(&files[1], "func run() { go work() }", "func", K::Keyword);
        assert!(parse_multi_file_diff("").is_empty());
        assert!(parse_multi_file_diff("just some text\n").is_empty());
    }

    #[test]
    fn sanitizing_keeps_byte_offsets_and_line_count() {
        let text = "a\rb\u{2028}c\r\nd";
        let clean = sanitize_text(text);
        assert_eq!(clean.len(), text.len());
        assert_eq!(clean, "a b   c\r\nd");
        assert!(matches!(sanitize_text("plain"), Cow::Borrowed(_)));
        let spans = clamp_spans(
            vec![SyntaxSpan {
                start_byte: 2,
                end_byte: 99,
                kind: K::String,
            }],
            "é€x",
        );
        assert_eq!(spans[0].start_byte, 2);
        assert_eq!(spans[0].end_byte, "é€x".len());
        let mid = clamp_spans(
            vec![SyntaxSpan {
                start_byte: 3,
                end_byte: 4,
                kind: K::String,
            }],
            "é€x",
        );
        assert!(mid.is_empty(), "{mid:?}");
    }

    #[test]
    fn lines_with_stray_breaks_stay_aligned() {
        let old = "let a = 1;\nlet b = \"x\ry\";\nlet c = 3;\n";
        let new = "let a = 1;\nlet b = \"x\ry\";\nlet c = 4;\n";
        let raw = "--- a/s.rs\n+++ b/s.rs\n@@ -1,3 +1,3 @@\n let a = 1;\n let b = \"x\ry\";\n-let c = 3;\n+let c = 4;\n";
        let mut diff = parse_unified_diff("s.rs", false, raw);
        highlight_parsed_diff_with_files(&mut diff, Some(old), Some(new));
        assert_spans_valid(&diff);
        assert_has(&diff, "let c = 4;", "4", K::Number);
        assert_has(&diff, "let b = \"x\ry\";", "let", K::Keyword);
    }

    #[test]
    fn serde_round_trips_highlighted_diffs() {
        let raw = unified("src/lib.rs", OLD_RS, NEW_RS);
        let mut diff = parse_unified_diff("src/lib.rs", false, &raw);
        highlight_parsed_diff_with_files(&mut diff, Some(OLD_RS), Some(NEW_RS));
        compute_intraline_emphasis(&mut diff);
        let json = serde_json::to_string(&diff).expect("serialize");
        let back: ParsedFileDiff = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, diff);
        // Older payloads without spans or emphasis still read.
        let bare = r#"{"kind":"Added","old_line":null,"new_line":3,"text":"x"}"#;
        let line: crate::git::DiffLine = serde_json::from_str(bare).expect("old line");
        assert!(line.spans.is_empty() && line.emphasis.is_empty());
    }
}
