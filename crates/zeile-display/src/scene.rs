//! Plain display types handed to the UI: faces, styled runs, conceal ranges,
//! islands, and the per-row [`RowSpec`].
//!
//! Every byte offset in a [`RowSpec`] is a UTF-8 byte offset relative to the
//! row's authored [`RowSpec::text`]. The renderer hides [`RowSpec::conceal`]
//! ranges; it never receives rewritten text.

use std::ops::Range;

/// The most indent guides a row reports.
pub const MAX_INDENT_LEVELS: u8 = 12;

/// The height of a [`RowSpec::compact_blank`] row relative to a body line.
pub const COMPACT_BLANK_SCALE: f32 = 0.25;

/// A semantic text face. The UI maps each face to theme colors and font
/// weights; this crate never sees concrete colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DisplayFace {
    #[default]
    Plain,
    Muted,
    /// Markdown syntax markers revealed on the active line or span.
    SyntaxDim,
    Accent,
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Macro,
    Attribute,
    Operator,
    Heading1,
    Heading2,
    Heading3,
    /// Fourth-level and deeper headings (Org `****`).
    Heading4,
    Bold,
    Italic,
    InlineCode,
    Quote,
    Link,
    Strikethrough,
    DiffAdd,
    DiffDel,
    DiffMod,
    Error,
    Warning,
    Info,
    Hint,
    /// The visible label of an Obsidian `[[wikilink]]`.
    WikiLink,
    /// An inline `#tag` or an Org heading `:tag:`.
    Tag,
    /// An open Org TODO keyword (`TODO`).
    OrgTodo,
    /// An active Org keyword (`NEXT`, `IN-PROGRESS`, `WAITING`, `HOLD`).
    OrgInProgress,
    /// A closed Org keyword (`DONE`, `CANCELLED`).
    OrgDone,
    /// An Org priority cookie (`[#A]`).
    OrgPriority,
    /// Org planning keywords and timestamps (`SCHEDULED: <2026-12-09 Wed>`).
    OrgDate,
}

impl DisplayFace {
    /// Maps a Helix-style theme scope (as used by [`zeile_core::TextFaceSpan`])
    /// to a face. The longest matching prefix wins; unknown names are `Plain`.
    #[must_use]
    pub fn from_theme_face(name: &str) -> Self {
        const TABLE: &[(&str, DisplayFace)] = &[
            ("diff.plus", DisplayFace::DiffAdd),
            ("diff.minus", DisplayFace::DiffDel),
            ("diff.delta", DisplayFace::DiffMod),
            ("diagnostic.error", DisplayFace::Error),
            ("diagnostic.warning", DisplayFace::Warning),
            ("diagnostic.info", DisplayFace::Info),
            ("diagnostic.hint", DisplayFace::Hint),
            ("error", DisplayFace::Error),
            ("warning", DisplayFace::Warning),
            ("info", DisplayFace::Info),
            ("hint", DisplayFace::Hint),
            ("keyword", DisplayFace::Keyword),
            ("type", DisplayFace::Type),
            ("constructor", DisplayFace::Type),
            ("function.macro", DisplayFace::Macro),
            ("function", DisplayFace::Function),
            ("string", DisplayFace::String),
            ("comment", DisplayFace::Comment),
            ("constant.numeric", DisplayFace::Number),
            ("constant", DisplayFace::Number),
            ("attribute", DisplayFace::Attribute),
            ("operator", DisplayFace::Operator),
            ("punctuation", DisplayFace::Operator),
            ("markup.heading.1", DisplayFace::Heading1),
            ("markup.heading.2", DisplayFace::Heading2),
            ("markup.heading", DisplayFace::Heading3),
            ("markup.bold", DisplayFace::Bold),
            ("markup.italic", DisplayFace::Italic),
            ("markup.strikethrough", DisplayFace::Strikethrough),
            ("markup.raw", DisplayFace::InlineCode),
            ("markup.quote", DisplayFace::Quote),
            ("markup.link", DisplayFace::Link),
            ("ui.text.focus", DisplayFace::Accent),
            ("ui.text.inactive", DisplayFace::Muted),
            ("ui.virtual", DisplayFace::Muted),
            ("ui.linenr", DisplayFace::Muted),
            ("accent", DisplayFace::Accent),
            ("muted", DisplayFace::Muted),
        ];
        let mut best: Option<(usize, DisplayFace)> = None;
        for &(prefix, face) in TABLE {
            let matches = name == prefix
                || (name.starts_with(prefix) && name.as_bytes().get(prefix.len()) == Some(&b'.'));
            if matches && best.is_none_or(|(len, _)| prefix.len() > len) {
                best = Some((prefix.len(), face));
            }
        }
        best.map_or(Self::Plain, |(_, face)| face)
    }

    /// The heading face for a Markdown heading level (1-based).
    #[must_use]
    pub const fn heading(level: u8) -> Self {
        match level {
            0 | 1 => Self::Heading1,
            2 => Self::Heading2,
            _ => Self::Heading3,
        }
    }

    /// The heading face for an Org outline level (1-based): levels four and
    /// deeper share [`DisplayFace::Heading4`].
    #[must_use]
    pub const fn org_heading(level: u8) -> Self {
        match level {
            0 | 1 => Self::Heading1,
            2 => Self::Heading2,
            3 => Self::Heading3,
            _ => Self::Heading4,
        }
    }
}

/// How a run is underlined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnderlineKind {
    Solid,
    Wavy,
    Dotted,
}

/// A background highlight behind a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BgKind {
    DiffAdd,
    DiffDel,
    DiffMod,
    SearchMatch,
    Highlight,
}

/// A styled byte range of a row's authored text. Bytes not covered by any run
/// render as [`DisplayFace::Plain`]. Runs are sorted and non-overlapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StyledRun {
    pub start: usize,
    pub end: usize,
    pub face: DisplayFace,
    pub underline: Option<UnderlineKind>,
    pub bg: Option<BgKind>,
}

impl StyledRun {
    /// A run with only a face.
    #[must_use]
    pub const fn new(start: usize, end: usize, face: DisplayFace) -> Self {
        Self {
            start,
            end,
            face,
            underline: None,
            bg: None,
        }
    }
}

/// A hidden byte range of a row's authored text. Ranges in a [`RowSpec`] are
/// sorted, non-overlapping, and lie on char boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConcealRange {
    pub start: usize,
    pub end: usize,
}

impl ConcealRange {
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// Clamps conceal ranges to `text`, widens them to char boundaries, sorts them,
/// and merges overlapping or touching ranges. Empty ranges are dropped.
#[must_use]
pub fn normalize_conceal(text: &str, ranges: &[ConcealRange]) -> Vec<ConcealRange> {
    let mut out: Vec<ConcealRange> = ranges
        .iter()
        .filter_map(|r| {
            let start = floor_char_boundary(text, r.start.min(text.len()));
            let end = ceil_char_boundary(text, r.end.min(text.len()));
            (start < end).then_some(ConcealRange::new(start, end))
        })
        .collect();
    out.sort_unstable();
    let mut merged: Vec<ConcealRange> = Vec::with_capacity(out.len());
    for r in out {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// The largest char boundary `<= i` (with `i` clamped to `text.len()`).
#[must_use]
pub fn floor_char_boundary(text: &str, i: usize) -> usize {
    let mut i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest char boundary `>= i` (with `i` clamped to `text.len()`).
#[must_use]
pub fn ceil_char_boundary(text: &str, i: usize) -> usize {
    let mut i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// A change marker in the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GutterMark {
    #[default]
    None,
    Added,
    Modified,
    Deleted,
}

/// Diagnostic severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DiagSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

impl DiagSeverity {
    /// The face used to draw the diagnostic.
    #[must_use]
    pub const fn face(self) -> DisplayFace {
        match self {
            Self::Error => DisplayFace::Error,
            Self::Warning => DisplayFace::Warning,
            Self::Info => DisplayFace::Info,
            Self::Hint => DisplayFace::Hint,
        }
    }
}

/// A diagnostic shown inline on a row. Offsets are line-local bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InlineDiagnostic {
    pub start: usize,
    pub end: usize,
    pub severity: DiagSeverity,
    pub message: String,
}

/// A caret on a row, at a row-local byte offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowCaret {
    pub byte_offset: usize,
    pub is_primary: bool,
    /// Insert-mode bar caret instead of a block caret.
    pub is_insert: bool,
}

/// The part of a selection on a row, as row-local bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowSelection {
    pub start: usize,
    /// Exclusive end. `text.len() + 1` means the selection also covers the
    /// row's line break (see [`RowSelection::selects_newline`]).
    pub end: usize,
    pub is_primary: bool,
}

impl RowSelection {
    /// True when the selection covers the line break after a row whose text
    /// is `text_len` bytes long.
    #[must_use]
    pub const fn selects_newline(&self, text_len: usize) -> bool {
        self.end > text_len
    }
}

/// A source-backed block that renders as one structured row while no caret
/// or selection touches its lines. Line ranges are inclusive.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IslandKind {
    Mermaid {
        source: String,
        start_line: usize,
        end_line: usize,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        start_line: usize,
        end_line: usize,
    },
    CodeBlock {
        lang: String,
        source: String,
        start_line: usize,
        end_line: usize,
    },
    /// A standalone live code embed (`![[path/to/file.rs#symbol]]`).
    CodeEmbed {
        path: String,
        symbol: String,
        start_line: usize,
        end_line: usize,
    },
    /// An approved Morrow panel anchored to an inclusive source range.
    PluginBlock {
        plugin: String,
        id: String,
        start_line: usize,
        end_line: usize,
    },
    /// Folded lines collapsed into one placeholder row.
    FoldPlaceholder {
        hidden_lines: usize,
        start_line: usize,
        end_line: usize,
    },
}

impl IslandKind {
    /// The inclusive source line range the island covers.
    #[must_use]
    pub const fn line_range(&self) -> (usize, usize) {
        match self {
            Self::Mermaid {
                start_line,
                end_line,
                ..
            }
            | Self::Table {
                start_line,
                end_line,
                ..
            }
            | Self::CodeBlock {
                start_line,
                end_line,
                ..
            }
            | Self::CodeEmbed {
                start_line,
                end_line,
                ..
            }
            | Self::PluginBlock {
                start_line,
                end_line,
                ..
            }
            | Self::FoldPlaceholder {
                start_line,
                end_line,
                ..
            } => (*start_line, *end_line),
        }
    }
}

/// What a row shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum RowKind {
    #[default]
    CodeLine,
    MarkdownParagraph,
    MarkdownHeading(u8),
    MarkdownBullet,
    MarkdownTask {
        checked: bool,
    },
    MarkdownQuote {
        depth: u8,
    },
    MarkdownCodeFence,
    MarkdownCodeLine,
    MarkdownTableRow,
    GeneratedLine {
        depth: u16,
    },
    Island(IslandKind),
}

/// How a [`RowBadge`] presents its source range.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BadgeKind {
    /// An Org timestamp shown as a relative date (`Today`, `in 3 days`,
    /// `2 days overdue`), with the time of day when the timestamp has one.
    RelativeDate {
        label: String,
        relative: crate::org::RelativeDay,
        /// Active `<…>` timestamps schedule; inactive `[…]` ones only log.
        active: bool,
    },
    /// One Org heading or `#+FILETAGS:` tag, shown as a quiet pill without
    /// its colons.
    Tag { name: String },
}

/// Source text the UI may draw as a pill instead of the raw characters.
/// Badges appear only on rows no caret or selection touches; the row then
/// still lists the raw text in [`RowSpec::text`] and does not conceal it, so
/// a renderer without badge support shows the source unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowBadge {
    /// Row-local byte range the badge replaces.
    pub range: Range<usize>,
    pub kind: BadgeKind,
}

/// Everything the UI needs to draw one display row.
#[derive(Debug, Clone, PartialEq)]
pub struct RowSpec {
    pub row_idx: usize,
    /// The first source line the row shows.
    pub source_line: usize,
    /// Absolute byte range of the row's source (for islands, the whole block).
    pub source_byte_start: usize,
    pub source_byte_end: usize,
    pub kind: RowKind,
    /// Authored source text of the row (empty for islands). Concealed Markdown
    /// keeps its markers here and lists them in `conceal`.
    pub text: String,
    pub runs: Vec<StyledRun>,
    pub conceal: Vec<ConcealRange>,
    pub hanging_indent_px: f32,
    /// 1.0 for body text, 1.9 for H1, 1.45 for H2, 1.2 for H3.
    pub font_scale: f32,
    pub gutter: GutterMark,
    pub diagnostics: Vec<InlineDiagnostic>,
    pub carets: Vec<RowCaret>,
    pub selections: Vec<RowSelection>,
    /// True when the primary caret is on this row.
    pub is_active: bool,
    /// Row-local byte offset and text of an IME composition.
    pub ime_preedit: Option<(usize, String)>,
    /// Indent guides to draw: the number of indent stops in the row's
    /// leading whitespace, capped at [`MAX_INDENT_LEVELS`]. Blank lines take
    /// the smaller level of their nearest non-blank neighbours so guides run
    /// through them. Zero outside Code and raw projections.
    pub indent_levels: u8,
    /// The guide (0-based, `< indent_levels`) of the block that contains the
    /// primary caret, drawn as `guide_active`. `None` on rows outside that
    /// block.
    pub active_indent_level: Option<u8>,
    /// Row-local byte ranges of the bracket pair the primary caret sits on
    /// or right after. Never inside a conceal range.
    pub bracket_marks: Vec<Range<usize>>,
    /// A blank line that follows another blank line in a rich Markdown or
    /// Org projection. The renderer may draw it at
    /// [`COMPACT_BLANK_SCALE`] height; it still maps to its source line, and
    /// rows with a caret or selection are never compact.
    pub compact_blank: bool,
    /// Pills for Org timestamps and tags on rows no caret touches.
    pub badges: Vec<RowBadge>,
}

impl Default for RowSpec {
    fn default() -> Self {
        Self {
            row_idx: 0,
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
            indent_levels: 0,
            active_indent_level: None,
            bracket_marks: Vec::new(),
            compact_blank: false,
            badges: Vec::new(),
        }
    }
}

impl RowSpec {
    /// A display map for this row's conceal ranges.
    #[must_use]
    pub fn display_map(&self) -> crate::mapping::LineDisplayMap {
        crate::mapping::LineDisplayMap::new(self.text.len(), &self.conceal)
    }

    /// The text the renderer shows: `text` without the concealed ranges.
    #[must_use]
    pub fn visible_text(&self) -> String {
        self.display_map().visible_text(&self.text)
    }

    /// True when the row is an island (Mermaid, table, code block, code embed,
    /// or fold).
    #[must_use]
    pub const fn is_island(&self) -> bool {
        matches!(self.kind, RowKind::Island(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_faces_use_longest_prefix() {
        assert_eq!(
            DisplayFace::from_theme_face("diff.plus"),
            DisplayFace::DiffAdd
        );
        assert_eq!(
            DisplayFace::from_theme_face("function.macro"),
            DisplayFace::Macro
        );
        assert_eq!(
            DisplayFace::from_theme_face("function.method"),
            DisplayFace::Function
        );
        assert_eq!(
            DisplayFace::from_theme_face("markup.heading.2"),
            DisplayFace::Heading2
        );
        assert_eq!(
            DisplayFace::from_theme_face("markup.heading.5"),
            DisplayFace::Heading3
        );
        assert_eq!(DisplayFace::from_theme_face("keywords"), DisplayFace::Plain);
        assert_eq!(DisplayFace::from_theme_face("nope"), DisplayFace::Plain);
    }

    #[test]
    fn conceal_normalization_snaps_and_merges() {
        let text = "a€b**c";
        // € is bytes 1..4.
        let out = normalize_conceal(
            text,
            &[
                ConcealRange::new(5, 7),
                ConcealRange::new(2, 3),
                ConcealRange::new(4, 5),
                ConcealRange::new(9, 20),
                ConcealRange::new(3, 3),
            ],
        );
        assert_eq!(out, vec![ConcealRange::new(1, 7)]);
    }
}
