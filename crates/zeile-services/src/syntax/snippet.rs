//! Live code snippets for Markdown notes.
//!
//! [`SnippetSource`] holds one immutable document snapshot (and its Tree-sitter
//! tree when the language has a linked grammar) so a worker can answer several
//! embeds from one parse. [`SnippetSource::snippet`] accepts two kinds of
//! symbol:
//!
//! - **Line ranges** in every language, as understood by
//!   [`zeile_core::document::code_line_range`]: one-based and inclusive, such
//!   as `L10-L25` or `L10`.
//! - **Unique named functions** where the language supports them:
//!
//!   | Language   | Forms                                                        |
//!   |------------|--------------------------------------------------------------|
//!   | Rust       | `name`, `Type::name` (impl or trait member)                  |
//!   | Python     | `name`, `Class.name` (direct class member)                   |
//!   | JavaScript | `name`, `Class.name`; declarations, methods, `const f = () =>` |
//!   | Go         | `Name`, `Type.Name`, `(*Type).Name`                          |
//!   | C          | `name` (function definitions)                                |
//!   | Bash       | `name` (both `name()` and `function name`)                   |
//!   | Morrow     | `name` (`fn`, `pub fn`, `pure fn` with a body)               |
//!
//!   JSON, TOML, Markdown, Org and plain text accept line ranges only.
//!
//! Highlights come from the same engines the editor uses: the Tree-sitter
//! classifier for linked grammars and the line lexers for Morrow, Markdown
//! and Org.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use tree_sitter::{Node, Parser, Point, Tree};
use zeile_core::{DocumentText, LanguageId, LineIdx};

use super::{
    SyntaxSpan, c_declarator_name, highlight_tree, lex_markdown_line, lex_morrow_line,
    lex_org_line, node_text, strip_morrow_noise, tree_sitter_language,
};

/// The most lines a [`CodeSnippet`] carries.
pub const RUST_SNIPPET_MAX_LINES: usize = 10;

/// The most UTF-8 bytes one snippet line carries. Longer lines are cut at the
/// last char boundary at or below this limit.
pub const RUST_SNIPPET_MAX_LINE_BYTES: usize = 240;

/// The largest document a snippet will be taken from, in bytes.
pub const RUST_SNIPPET_MAX_DOC_BYTES: usize = 8 * 1024 * 1024;

/// How far below a Morrow `fn` header its opening brace may be.
const MORROW_MAX_HEADER_LINES: usize = 32;

/// The opening lines of one function or line range, ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeSnippet {
    /// Zero-based document line where the function or range starts.
    pub line: usize,
    /// Up to [`RUST_SNIPPET_MAX_LINES`] lines. For a function the first line
    /// starts at the item; when only whitespace precedes it, that indentation
    /// is also removed from the following lines, and the last line ends at
    /// the item's end. For a line range the indentation common to the shown
    /// lines is removed. Each line is at most [`RUST_SNIPPET_MAX_LINE_BYTES`]
    /// bytes and has no line break.
    pub lines: Vec<String>,
    /// Number of document lines the whole function or range spans.
    pub total_lines: usize,
    /// Highlight spans per entry of `lines`, as UTF-8 byte offsets into that
    /// line's text. Always the same length as `lines`.
    pub spans: Vec<Vec<SyntaxSpan>>,
}

/// The Rust-era name of [`CodeSnippet`].
pub type RustSnippet = CodeSnippet;

/// Finds the single Rust `function_item` named `name` in `doc` (free
/// functions, methods, and nested functions alike), or the line range it
/// names, and returns its opening lines with highlights.
///
/// # Errors
///
/// See [`code_snippet`].
pub fn rust_snippet(doc: &DocumentText, name: &str) -> Result<RustSnippet, &'static str> {
    code_snippet(doc, LanguageId::Rust, name)
}

/// Resolves `symbol` (a function name or a line range, see the module docs)
/// in `doc` written in `language` and returns its opening lines with
/// highlights.
///
/// # Errors
///
/// Returns a short reason when the document is too large or cannot be parsed,
/// the line range falls outside the document, `symbol` is not a supported
/// name for the language, no function or more than one function has that
/// name, or the matching function contains syntax errors.
pub fn code_snippet(
    doc: &DocumentText,
    language: LanguageId,
    symbol: &str,
) -> Result<CodeSnippet, &'static str> {
    SnippetSource::parse(doc.clone(), language)?.snippet(symbol)
}

/// A `&'static str` naming `$lang` between `$pre` and `$post`.
macro_rules! msg {
    ($lang:expr, $pre:literal, $post:literal) => {
        match $lang {
            LanguageId::Rust => concat!($pre, "Rust", $post),
            LanguageId::Json => concat!($pre, "JSON", $post),
            LanguageId::Toml => concat!($pre, "TOML", $post),
            LanguageId::Python => concat!($pre, "Python", $post),
            LanguageId::JavaScript => concat!($pre, "JavaScript", $post),
            LanguageId::Bash => concat!($pre, "Bash", $post),
            LanguageId::C => concat!($pre, "C", $post),
            LanguageId::Go => concat!($pre, "Go", $post),
            LanguageId::Sql => concat!($pre, "SQL", $post),
            LanguageId::Markdown => concat!($pre, "Markdown", $post),
            LanguageId::Morrow => concat!($pre, "Morrow", $post),
            LanguageId::Org => concat!($pre, "Org", $post),
            LanguageId::Plain => concat!($pre, "plain text", $post),
        }
    };
}

/// A worker can answer several embeds from the same immutable snapshot.
pub(crate) struct SnippetSource {
    doc: DocumentText,
    language: LanguageId,
    tree: Option<Tree>,
}

impl SnippetSource {
    pub(crate) fn parse(doc: DocumentText, language: LanguageId) -> Result<Self, &'static str> {
        if doc.len_bytes() > RUST_SNIPPET_MAX_DOC_BYTES {
            return Err(msg!(language, "", " source is too large for a snippet"));
        }
        let tree = match tree_sitter_language(language) {
            Some(grammar) => Some(parse_tree(&doc, &grammar).ok_or(msg!(
                language,
                "",
                " source could not be parsed"
            ))?),
            None => None,
        };
        Ok(Self {
            doc,
            language,
            tree,
        })
    }

    pub(crate) fn snippet(&self, symbol: &str) -> Result<CodeSnippet, &'static str> {
        if let Some(range) = zeile_core::document::code_line_range(symbol) {
            return self.range_snippet(range);
        }
        let lang = self.language;
        if !supports_functions(lang) {
            return Err(msg!(
                lang,
                "",
                " snippets need a line range such as #L10-L25"
            ));
        }
        let (owner, name) = zeile_core::document::code_symbol_parts(lang, symbol).ok_or(msg!(
            lang,
            "symbol name is not a ",
            " identifier"
        ))?;
        if lang == LanguageId::Morrow {
            let (start, end) = morrow_function(&self.doc, name)?;
            return Ok(self.build(start, end, Layout::Item));
        }
        let tree = self
            .tree
            .as_ref()
            .ok_or(msg!(lang, "", " source could not be parsed"))?;
        let item = find_function(tree, &self.doc, lang, owner, name)?;
        if item.has_error() || item.is_missing() {
            return Err(msg!(lang, "", " function contains syntax errors"));
        }
        Ok(self.build(item.start_position(), item.end_position(), Layout::Item))
    }

    /// `range` is one-based and inclusive.
    fn range_snippet(&self, range: RangeInclusive<usize>) -> Result<CodeSnippet, &'static str> {
        let (first, last) = (*range.start(), *range.end());
        if first == 0 || last < first {
            return Err("line range is invalid");
        }
        let lines = content_lines(&self.doc);
        if first > lines {
            return Err("line range starts past the end of the file");
        }
        if last > lines {
            return Err("line range ends past the end of the file");
        }
        let (start_row, end_row) = (first - 1, last - 1);
        let end_col = self.doc.line_text_without_newline(LineIdx(end_row)).len();
        Ok(self.build(
            Point::new(start_row, 0),
            Point::new(end_row, end_col),
            Layout::Range,
        ))
    }

    fn highlights(&self, rows: std::ops::Range<usize>) -> BTreeMap<usize, Vec<SyntaxSpan>> {
        let mut out = BTreeMap::new();
        if rows.is_empty() {
            return out;
        }
        if let Some(tree) = &self.tree {
            highlight_tree(tree, &self.doc, rows, &mut out);
            return out;
        }
        if self.language == LanguageId::Sql {
            return super::sql::highlight(&self.doc, rows);
        }
        let lex: fn(&str) -> Vec<SyntaxSpan> = match self.language {
            LanguageId::Morrow => lex_morrow_line,
            LanguageId::Markdown => lex_markdown_line,
            LanguageId::Org => lex_org_line,
            _ => return out,
        };
        for row in rows {
            let spans = lex(&self.doc.line_text_without_newline(LineIdx(row)));
            if !spans.is_empty() {
                out.insert(row, spans);
            }
        }
        out
    }

    /// Cuts `start..end` (an exclusive end position) into snippet lines.
    fn build(&self, start: Point, end: Point, layout: Layout) -> CodeSnippet {
        let doc = &self.doc;
        let end_row = if end.column == 0 && end.row > start.row {
            end.row - 1
        } else {
            end.row
        };
        let total_lines = end_row - start.row + 1;
        let shown = total_lines.min(RUST_SNIPPET_MAX_LINES);
        let rows = start.row..start.row + shown;
        let highlights = self.highlights(rows.clone());

        let texts: Vec<_> = rows
            .clone()
            .map(|row| doc.line_text_without_newline(LineIdx(row)))
            .collect();
        let dedent = match layout {
            Layout::Item => {
                let prefix = &texts[0][..start.column.min(texts[0].len())];
                if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
                    prefix.len()
                } else {
                    0
                }
            }
            Layout::Range => texts
                .iter()
                .filter(|t| !t.trim().is_empty())
                .map(|t| leading_whitespace(t, usize::MAX))
                .min()
                .unwrap_or(0),
        };

        let mut lines = Vec::with_capacity(shown);
        let mut spans = Vec::with_capacity(shown);
        for (row, text) in rows.zip(&texts) {
            let from = if row == start.row && layout == Layout::Item {
                start.column.min(text.len())
            } else {
                leading_whitespace(text, dedent)
            };
            let to = if row == end.row {
                end.column.min(text.len()).max(from)
            } else {
                text.len()
            };
            let to = floor_char_boundary(text, (from + RUST_SNIPPET_MAX_LINE_BYTES).min(to));
            lines.push(text[from..to].to_owned());
            spans.push(clip_spans(highlights.get(&row), from, to));
        }

        CodeSnippet {
            line: start.row,
            lines,
            total_lines,
            spans,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// A syntax item: starts at its column, dedented by its own indentation.
    Item,
    /// Whole lines, dedented by their common indentation.
    Range,
}

/// Lines with content, not counting the empty line after a final newline.
fn content_lines(doc: &DocumentText) -> usize {
    let count = doc.line_count();
    if count > 1 && doc.line_text_without_newline(LineIdx(count - 1)).is_empty() {
        count - 1
    } else {
        count
    }
}

fn supports_functions(language: LanguageId) -> bool {
    matches!(
        language,
        LanguageId::Rust
            | LanguageId::Python
            | LanguageId::JavaScript
            | LanguageId::Go
            | LanguageId::C
            | LanguageId::Bash
            | LanguageId::Morrow
    )
}

fn parse_tree(doc: &DocumentText, grammar: &tree_sitter::Language) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(grammar).ok()?;
    let mut read = |byte: usize, _point: Point| doc.chunks_for_tree_sitter(byte);
    parser.parse_with_options(&mut read, None, None)
}

/// The name node and the node the snippet shows, when `node` defines a
/// function in `language`.
fn definition<'t>(language: LanguageId, node: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    let name = || node.child_by_field_name("name");
    match (language, node.kind()) {
        (LanguageId::Rust, "function_item")
        | (LanguageId::Python, "function_definition")
        | (
            LanguageId::JavaScript,
            "function_declaration" | "generator_function_declaration" | "method_definition",
        )
        | (LanguageId::Go, "function_declaration" | "method_declaration")
        | (LanguageId::Bash, "function_definition") => Some((name()?, node)),
        (LanguageId::JavaScript, "variable_declarator") => {
            let value = node.child_by_field_name("value")?;
            if !is_js_function_value(value) {
                return None;
            }
            // Show `const f = () => {}` whole when it declares only `f`.
            let shown = node
                .parent()
                .filter(|p| {
                    matches!(p.kind(), "lexical_declaration" | "variable_declaration")
                        && p.named_child_count() == 1
                })
                .unwrap_or(node);
            Some((name()?, shown))
        }
        (LanguageId::JavaScript, "field_definition") => {
            let value = node.child_by_field_name("value")?;
            is_js_function_value(value)
                .then(|| node.child_by_field_name("property"))
                .flatten()
                .map(|n| (n, node))
        }
        (LanguageId::C, "function_definition") => Some((c_declarator_name(node)?, node)),
        _ => None,
    }
}

fn is_js_function_value(value: Node<'_>) -> bool {
    matches!(
        value.kind(),
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

/// The type name a definition belongs to, when it is a direct member of one.
fn owner_name(language: LanguageId, doc: &DocumentText, item: Node<'_>) -> Option<String> {
    let grandparent = || item.parent()?.parent();
    let ty = match language {
        LanguageId::Rust => {
            let block = grandparent()?;
            match block.kind() {
                "impl_item" => {
                    let mut ty = block.child_by_field_name("type")?;
                    if ty.kind() == "generic_type"
                        && let Some(base) = ty.child_by_field_name("type")
                    {
                        ty = base;
                    }
                    if ty.kind() == "scoped_type_identifier"
                        && let Some(base) = ty.child_by_field_name("name")
                    {
                        ty = base;
                    }
                    ty
                }
                "trait_item" => block.child_by_field_name("name")?,
                _ => return None,
            }
        }
        LanguageId::Python => {
            // Decorators wrap the definition one level deeper.
            let item = item
                .parent()
                .filter(|p| p.kind() == "decorated_definition")
                .unwrap_or(item);
            item.parent()?.parent()
        }
        .filter(|n| n.kind() == "class_definition")?
        .child_by_field_name("name")?,
        LanguageId::JavaScript => grandparent()
            .filter(|n| matches!(n.kind(), "class_declaration" | "class"))?
            .child_by_field_name("name")?,
        LanguageId::Go => {
            let receiver = item.child_by_field_name("receiver")?;
            let param = receiver.named_child(0)?;
            let mut ty = param.child_by_field_name("type")?;
            for _ in 0..4 {
                ty = match ty.kind() {
                    "pointer_type" => ty.named_child(0)?,
                    "generic_type" => ty.child_by_field_name("type")?,
                    "parenthesized_type" => ty.named_child(0)?,
                    _ => break,
                };
            }
            ty
        }
        _ => return None,
    };
    Some(node_text(doc, ty))
}

fn find_function<'t>(
    tree: &'t Tree,
    doc: &DocumentText,
    language: LanguageId,
    owner: Option<&str>,
    name: &str,
) -> Result<Node<'t>, &'static str> {
    let mut found: Option<Node<'t>> = None;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if let Some((name_node, shown)) = definition(language, node)
            && name_node.byte_range().len() == name.len()
            && node_text(doc, name_node) == name
            && owner.is_none_or(|ty| owner_name(language, doc, node).as_deref() == Some(ty))
        {
            if found.is_some() {
                return Err(msg!(language, "", " function name is ambiguous"));
            }
            found = Some(shown);
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return found.ok_or(msg!(language, "", " function not found"));
            }
        }
    }
}

/// Words that may precede `fn` in a Morrow function header.
const MORROW_MODIFIERS: &[&str] = &["pub", "pure"];

/// Words that start a new top-level Morrow item.
const MORROW_ITEM_STARTS: &[&str] = &[
    "fn", "pub", "pure", "extern", "record", "enum", "test", "import", "const", "type",
];

/// The start and exclusive end of the single Morrow function named `name`.
fn morrow_function(doc: &DocumentText, name: &str) -> Result<(Point, Point), &'static str> {
    let mut found: Option<usize> = None;
    for row in 0..doc.line_count() {
        let code = strip_morrow_noise(&doc.line_text_without_newline(LineIdx(row)));
        let mut words = code
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty());
        let mut word = words.next();
        while word.is_some_and(|w| MORROW_MODIFIERS.contains(&w)) {
            word = words.next();
        }
        if word == Some("fn") && words.next() == Some(name) {
            if found.is_some() {
                return Err("Morrow function name is ambiguous");
            }
            found = Some(row);
        }
    }
    let start_row = found.ok_or("Morrow function not found")?;
    let first = doc.line_text_without_newline(LineIdx(start_row));
    let start = Point::new(start_row, leading_whitespace(&first, usize::MAX));

    let mut depth = 0usize;
    let mut opened = false;
    for row in start_row..doc.line_count() {
        let text = doc.line_text_without_newline(LineIdx(row));
        let code = strip_morrow_noise(&text);
        if !opened && row > start_row {
            let head = code.trim_start();
            let first_word = head
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default();
            let at_column_zero = !code.starts_with([' ', '\t']);
            if row - start_row > MORROW_MAX_HEADER_LINES
                || (at_column_zero && MORROW_ITEM_STARTS.contains(&first_word))
            {
                return Err("Morrow function has no body");
            }
        }
        for (index, c) in code.chars().enumerate() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' if opened => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        // Stripping keeps one char per char, so map back by index.
                        let col = text
                            .char_indices()
                            .nth(index + 1)
                            .map_or(text.len(), |(byte, _)| byte);
                        return Ok((start, Point::new(row, col)));
                    }
                }
                _ => {}
            }
        }
    }
    Err(if opened {
        "Morrow function contains syntax errors"
    } else {
        "Morrow function has no body"
    })
}

/// Bytes of leading spaces and tabs in `text`, at most `limit`.
fn leading_whitespace(text: &str, limit: usize) -> usize {
    text.bytes()
        .take(limit)
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count()
}

fn floor_char_boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Clips line-relative spans to `from..to` and rebases them on `from`.
fn clip_spans(spans: Option<&Vec<SyntaxSpan>>, from: usize, to: usize) -> Vec<SyntaxSpan> {
    spans
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let start = s.start_byte.max(from);
            let end = s.end_byte.min(to);
            (end > start).then(|| SyntaxSpan {
                start_byte: start - from,
                end_byte: end - from,
                kind: s.kind,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::SyntaxTokenKind;

    fn snippet(src: &str, name: &str) -> Result<RustSnippet, &'static str> {
        rust_snippet(&DocumentText::from(src), name)
    }

    /// The highlighted texts on snippet line `i`.
    fn tokens(s: &RustSnippet, i: usize) -> Vec<(&str, SyntaxTokenKind)> {
        s.spans[i]
            .iter()
            .map(|sp| (&s.lines[i][sp.start_byte..sp.end_byte], sp.kind))
            .collect()
    }

    fn assert_aligned(s: &RustSnippet) {
        assert_eq!(s.lines.len(), s.spans.len());
        for (line, spans) in s.lines.iter().zip(&s.spans) {
            assert!(line.len() <= RUST_SNIPPET_MAX_LINE_BYTES);
            for sp in spans {
                assert!(sp.start_byte < sp.end_byte && sp.end_byte <= line.len());
                assert!(line.is_char_boundary(sp.start_byte));
                assert!(line.is_char_boundary(sp.end_byte));
            }
        }
    }

    const SRC: &str = "\
//! Module docs.

/// Adds one.
#[inline]
pub fn add_one(x: u32) -> u32 {
    // fn decoy() {}
    let s = \"fn decoy() {}\";
    if x > 0 { { x + 1 } } else { 1 }
}

struct Counter;

impl Counter {
    pub async fn tick(&mut self) -> usize {
        fn inner() -> usize { 7 }
        inner()
    }
}

trait Named {
    fn name(&self) -> &str;
}
";

    #[test]
    fn free_function_with_nested_braces_and_decoys() {
        let s = snippet(SRC, "add_one").expect("snippet");
        assert_eq!(s.line, 4);
        assert_eq!(s.total_lines, 5);
        assert_eq!(
            s.lines,
            [
                "pub fn add_one(x: u32) -> u32 {",
                "    // fn decoy() {}",
                "    let s = \"fn decoy() {}\";",
                "    if x > 0 { { x + 1 } } else { 1 }",
                "}",
            ]
        );
        assert_aligned(&s);
        let first = tokens(&s, 0);
        assert!(first.contains(&("fn", SyntaxTokenKind::Keyword)));
        assert!(first.contains(&("add_one", SyntaxTokenKind::Function)));
        assert!(first.contains(&("u32", SyntaxTokenKind::Type)));
        assert_eq!(
            tokens(&s, 1),
            [("// fn decoy() {}", SyntaxTokenKind::Comment)]
        );
        assert!(tokens(&s, 2).contains(&("\"fn decoy() {}\"", SyntaxTokenKind::String)));
    }

    #[test]
    fn method_is_dedented_and_nested_function_is_found() {
        let s = snippet(SRC, "tick").expect("method");
        assert_eq!(s.line, 13);
        assert_eq!(s.total_lines, 4);
        assert_eq!(
            s.lines,
            [
                "pub async fn tick(&mut self) -> usize {",
                "    fn inner() -> usize { 7 }",
                "    inner()",
                "}",
            ]
        );
        assert_aligned(&s);
        assert!(tokens(&s, 0).contains(&("tick", SyntaxTokenKind::Function)));

        let inner = snippet(SRC, "inner").expect("nested fn");
        assert_eq!(inner.line, 14);
        assert_eq!(inner.lines, ["fn inner() -> usize { 7 }"]);
        assert_eq!(inner.total_lines, 1);
        assert_aligned(&inner);
    }

    #[test]
    fn one_line_item_is_clipped_to_its_own_bytes() {
        let src = "impl A { fn a(&self) {} } fn b() { a(); }\n";
        let s = snippet(src, "a").expect("a");
        assert_eq!(s.lines, ["fn a(&self) {}"]);
        assert_aligned(&s);
        assert_eq!(tokens(&s, 0)[0], ("fn", SyntaxTokenKind::Keyword));
        let b = snippet(src, "b").expect("b");
        assert_eq!(b.lines, ["fn b() { a(); }"]);
    }

    #[test]
    fn long_functions_keep_ten_lines_and_count_all() {
        let mut src = String::from("fn long() {\n");
        for i in 0..20 {
            src.push_str(&format!("    let v{i} = {i};\n"));
        }
        src.push_str("}\n");
        let s = snippet(&src, "long").expect("long");
        assert_eq!(s.total_lines, 22);
        assert_eq!(s.lines.len(), RUST_SNIPPET_MAX_LINES);
        assert_eq!(s.lines[9], "    let v8 = 8;");
        assert_aligned(&s);
    }

    #[test]
    fn overlong_lines_are_cut_on_char_boundaries() {
        let text = "é".repeat(400);
        let src = format!("fn wide() {{\n    let s = \"{text}\";\n}}\n");
        let s = snippet(&src, "wide").expect("wide");
        assert!(s.lines[1].len() <= RUST_SNIPPET_MAX_LINE_BYTES);
        assert!(s.lines[1].len() > RUST_SNIPPET_MAX_LINE_BYTES - 2);
        assert!(s.lines[1].starts_with("    let s = \"éé"));
        assert_aligned(&s);
        let last = s.spans[1].last().expect("string span");
        assert_eq!(last.kind, SyntaxTokenKind::String);
        assert_eq!(last.end_byte, s.lines[1].len());
    }

    #[test]
    fn crlf_and_raw_identifiers() {
        let src = "fn r#match() {\r\n    1;\r\n}\r\n";
        let s = snippet(src, "r#match").expect("raw ident");
        assert_eq!(s.lines, ["fn r#match() {", "    1;", "}"]);
        assert_aligned(&s);
    }

    #[test]
    fn refuses_ambiguous_missing_and_signature_only() {
        let dup = "fn helper() {}\nmod tests {\n    fn helper() {}\n}\n";
        assert_eq!(
            snippet(dup, "helper"),
            Err("Rust function name is ambiguous")
        );
        assert_eq!(snippet(SRC, "nope"), Err("Rust function not found"));
        // A trait method without a body is a signature, not a function item.
        assert_eq!(snippet(SRC, "name"), Err("Rust function not found"));
        // Names that only appear in comments, strings, or as other items.
        assert_eq!(snippet(SRC, "decoy"), Err("Rust function not found"));
        assert_eq!(snippet(SRC, "Counter"), Err("Rust function not found"));
        assert_eq!(snippet("", "main"), Err("Rust function not found"));
    }

    #[test]
    fn qualified_methods_match_the_impl_even_with_generics() {
        let src = "impl A { fn new() { fn local() {} } }\nimpl<T> crate::B<T> { fn new() {} }";
        assert_eq!(snippet(src, "new"), Err("Rust function name is ambiguous"));
        assert_eq!(snippet(src, "B::new").unwrap().line, 1);
        assert_eq!(snippet(src, "A::new").unwrap().line, 0);
        assert_eq!(snippet(src, "A::local"), Err("Rust function not found"));
        assert_eq!(snippet(src, "C::new"), Err("Rust function not found"));
    }

    #[test]
    fn refuses_bad_names_and_broken_functions() {
        for bad in ["", "_", "9lives", "a b", "foo::bar::baz", "r#", "fn()"] {
            assert_eq!(
                snippet(SRC, bad),
                Err("symbol name is not a Rust identifier"),
                "{bad:?}"
            );
        }
        let broken = "fn ok() {}\nfn broken(x: u32 {\n    x +\n}\n";
        assert_eq!(
            snippet(broken, "broken"),
            Err("Rust function contains syntax errors")
        );
        // Errors elsewhere in the file do not block a well-formed function.
        let s = snippet(broken, "ok").expect("ok");
        assert_eq!(s.lines, ["fn ok() {}"]);
    }

    // ----- Other languages and line ranges ----------------------------------

    fn code(language: LanguageId, src: &str, symbol: &str) -> Result<CodeSnippet, &'static str> {
        code_snippet(&DocumentText::from(src), language, symbol)
    }

    #[test]
    fn rust_trait_default_methods_qualify_by_trait() {
        let src = "trait Greet {\n    fn hi(&self) {\n        say();\n    }\n}\n";
        let s = snippet(src, "Greet::hi").expect("trait method");
        assert_eq!(s.lines, ["fn hi(&self) {", "    say();", "}"]);
    }

    const PY: &str = "\
import os

def helper(x):
    return x + 1

class Greeter:
    @staticmethod
    def greet(name):
        \"\"\"def decoy(): pass\"\"\"
        def inner():
            return name
        return inner()

class Other:
    async def greet(self):
        pass
";

    #[test]
    fn python_functions_and_class_methods() {
        let s = code(LanguageId::Python, PY, "helper").expect("helper");
        assert_eq!(s.line, 2);
        assert_eq!(s.lines, ["def helper(x):", "    return x + 1"]);
        assert_aligned(&s);
        assert!(tokens(&s, 0).contains(&("def", SyntaxTokenKind::Keyword)));
        assert!(tokens(&s, 0).contains(&("helper", SyntaxTokenKind::Function)));

        assert_eq!(
            code(LanguageId::Python, PY, "greet"),
            Err("Python function name is ambiguous")
        );
        let g = code(LanguageId::Python, PY, "Greeter.greet").expect("Greeter.greet");
        assert_eq!(g.line, 7);
        assert_eq!(g.lines[0], "def greet(name):");
        assert_eq!(g.lines[1], "    \"\"\"def decoy(): pass\"\"\"");
        assert_eq!(g.total_lines, 5);
        let o = code(LanguageId::Python, PY, "Other.greet").expect("Other.greet");
        assert_eq!(o.lines, ["async def greet(self):", "    pass"]);
        assert!(code(LanguageId::Python, PY, "inner").is_ok());
        assert_eq!(
            code(LanguageId::Python, PY, "Greeter.inner"),
            Err("Python function not found")
        );
        assert_eq!(
            code(LanguageId::Python, PY, "decoy"),
            Err("Python function not found")
        );
        assert_eq!(
            code(LanguageId::Python, PY, "a.b.c"),
            Err("symbol name is not a Python identifier")
        );
    }

    const JS: &str = "\
function add(a, b) {
  return a + b;
}
function* ids() { yield 1; }
const double = (x) => {
  return x * 2;
};
let a = 1, triple = function (x) { return x * 3; };
class Shop {
  #secret() { return 1; }
  total(items) {
    return items.length;
  }
  static make = () => new Shop();
}
";

    #[test]
    fn javascript_declarations_arrows_and_methods() {
        let s = code(LanguageId::JavaScript, JS, "add").expect("add");
        assert_eq!(s.lines, ["function add(a, b) {", "  return a + b;", "}"]);
        assert_aligned(&s);
        assert!(tokens(&s, 0).contains(&("add", SyntaxTokenKind::Function)));
        assert_eq!(
            code(LanguageId::JavaScript, JS, "ids").unwrap().lines,
            ["function* ids() { yield 1; }"]
        );
        let d = code(LanguageId::JavaScript, JS, "double").expect("arrow");
        assert_eq!(
            d.lines,
            ["const double = (x) => {", "  return x * 2;", "};"]
        );
        let t = code(LanguageId::JavaScript, JS, "triple").expect("multi declarator");
        assert_eq!(t.lines, ["triple = function (x) { return x * 3; }"]);
        let m = code(LanguageId::JavaScript, JS, "Shop.total").expect("method");
        assert_eq!(m.line, 10);
        assert_eq!(m.lines, ["total(items) {", "  return items.length;", "}"]);
        assert!(code(LanguageId::JavaScript, JS, "Shop.#secret").is_ok());
        assert_eq!(
            code(LanguageId::JavaScript, JS, "Shop.make").unwrap().lines,
            ["static make = () => new Shop()"]
        );
        assert_eq!(
            code(LanguageId::JavaScript, JS, "a"),
            Err("JavaScript function not found")
        );
        assert_eq!(
            code(LanguageId::JavaScript, JS, "Cart.total"),
            Err("JavaScript function not found")
        );
    }

    const GO: &str = "\
package main

func Hello(name string) string {
\treturn \"hi \" + name
}

type Box[T any] struct{ v T }

func (b *Box[T]) Get() T {
\treturn b.v
}

func (s Stack) Get() int { return 0 }
";

    #[test]
    fn go_functions_and_receiver_methods() {
        let s = code(LanguageId::Go, GO, "Hello").expect("Hello");
        assert_eq!(s.lines[0], "func Hello(name string) string {");
        assert_aligned(&s);
        assert!(tokens(&s, 0).contains(&("Hello", SyntaxTokenKind::Function)));
        assert_eq!(
            code(LanguageId::Go, GO, "Get"),
            Err("Go function name is ambiguous")
        );
        assert_eq!(code(LanguageId::Go, GO, "Box.Get").unwrap().line, 8);
        assert_eq!(code(LanguageId::Go, GO, "(*Box).Get").unwrap().line, 8);
        assert_eq!(
            code(LanguageId::Go, GO, "Stack.Get").unwrap().lines,
            ["func (s Stack) Get() int { return 0 }"]
        );
        assert_eq!(
            code(LanguageId::Go, GO, "Nope.Get"),
            Err("Go function not found")
        );
    }

    #[test]
    fn c_function_definitions_only() {
        let src = "\
int add(int a, int b);
static char *name_of(int id) {
    return \"x\";
}
int add(int a, int b) { return a + b; }
";
        let s = code(LanguageId::C, src, "add").expect("definition, not prototype");
        assert_eq!(s.line, 4);
        assert_eq!(s.lines, ["int add(int a, int b) { return a + b; }"]);
        let p = code(LanguageId::C, src, "name_of").expect("pointer return");
        assert_eq!(p.lines.len(), 3);
        assert!(tokens(&p, 0).contains(&("name_of", SyntaxTokenKind::Function)));
        assert_eq!(
            code(LanguageId::C, src, "x.add"),
            Err("symbol name is not a C identifier")
        );
    }

    #[test]
    fn bash_both_function_forms() {
        let src = "\
#!/bin/sh
greet() {
  echo \"hi $1\"
}
function build-all {
  make all
}
";
        let s = code(LanguageId::Bash, src, "greet").expect("greet");
        assert_eq!(s.lines, ["greet() {", "  echo \"hi $1\"", "}"]);
        assert_aligned(&s);
        let b = code(LanguageId::Bash, src, "build-all").expect("function keyword");
        assert_eq!(b.line, 4);
        assert_eq!(b.total_lines, 3);
        assert_eq!(
            code(LanguageId::Bash, src, "echo"),
            Err("Bash function not found")
        );
    }

    const MR: &str = "\
import editor

/// Docs mention fn decoy() { }.
pub pure fn config() -> Int {
    let s = \"} not a brace\"
    if true { 1 } else { 2 }
}

fn status(msg: String) uses [editor.set_status]
    requires !msg.is_empty() else \"empty\"
{
    let _ = editor.set_status(msg) // }
}

extern fn host() -> Int
fn after() -> Int { 1 }
";

    #[test]
    fn morrow_functions_with_lexer_highlights() {
        let s = code(LanguageId::Morrow, MR, "config").expect("config");
        assert_eq!(s.line, 3);
        assert_eq!(s.total_lines, 4);
        assert_eq!(s.lines[3], "}");
        assert_aligned(&s);
        assert!(tokens(&s, 1).contains(&("\"} not a brace\"", SyntaxTokenKind::String)));

        let st = code(LanguageId::Morrow, MR, "status").expect("status");
        assert_eq!(st.total_lines, 5);
        assert_eq!(st.lines[4], "}");
        assert_eq!(
            code(LanguageId::Morrow, MR, "after").unwrap().lines,
            ["fn after() -> Int { 1 }"]
        );
        assert_eq!(
            code(LanguageId::Morrow, MR, "host"),
            Err("Morrow function not found")
        );
        assert_eq!(
            code(LanguageId::Morrow, MR, "decoy"),
            Err("Morrow function not found")
        );
        let bodiless = "fn a() -> Int\nfn b() -> Int { 1 }\n";
        assert_eq!(
            code(LanguageId::Morrow, bodiless, "a"),
            Err("Morrow function has no body")
        );
        let open = "fn a() {\n    1\n";
        assert_eq!(
            code(LanguageId::Morrow, open, "a"),
            Err("Morrow function contains syntax errors")
        );
        let dup = "fn a() {}\npub fn a() {}\n";
        assert_eq!(
            code(LanguageId::Morrow, dup, "a"),
            Err("Morrow function name is ambiguous")
        );
    }

    #[test]
    fn line_ranges_work_in_every_language() {
        let json = "{\n  \"a\": {\n    \"b\": [1, true]\n  }\n}\n";
        let s = code(LanguageId::Json, json, "L2-L4").expect("json range");
        assert_eq!(s.line, 1);
        assert_eq!(s.total_lines, 3);
        assert_eq!(s.lines, ["\"a\": {", "  \"b\": [1, true]", "}"]);
        assert_aligned(&s);
        assert!(tokens(&s, 0).contains(&("\"a\"", SyntaxTokenKind::Attribute)));
        assert!(tokens(&s, 1).contains(&("1", SyntaxTokenKind::Number)));

        let toml = "[package]\nname = \"zeile\"\n";
        let t = code(LanguageId::Toml, toml, "L2").expect("toml line");
        assert_eq!(t.lines, ["name = \"zeile\""]);
        assert!(tokens(&t, 0).contains(&("\"zeile\"", SyntaxTokenKind::String)));

        // A multi-line string that opens before the range still highlights.
        let rust = "fn a() {\n    let s = \"one\ntwo\";\n}\n";
        let r = rust_snippet(&DocumentText::from(rust), "L3").expect("rust line");
        assert_eq!(r.lines, ["two\";"]);
        assert_eq!(tokens(&r, 0)[0], ("two\"", SyntaxTokenKind::String));

        for (lang, src) in [
            (LanguageId::Markdown, "# Title\n\ntext\n"),
            (LanguageId::Org, "* Title\ntext\n"),
            (LanguageId::Plain, "one\ntwo\n"),
            (LanguageId::Morrow, "fn a() {}\n"),
            (LanguageId::Python, "x = 1\n"),
            (LanguageId::Sql, "select 1;\n"),
        ] {
            let s = code(lang, src, "L1").unwrap_or_else(|e| panic!("{lang:?}: {e}"));
            assert_eq!(s.line, 0);
            assert_eq!(s.lines.len(), 1);
            assert_aligned(&s);
        }
        let md = code(LanguageId::Markdown, "# Title\n", "L1").unwrap();
        assert!(!md.spans[0].is_empty());
    }

    #[test]
    fn line_ranges_are_bounded_and_checked() {
        let mut src = String::new();
        for i in 1..=30 {
            src.push_str(&format!("    line {i}\n"));
        }
        let s = code(LanguageId::Plain, &src, "L5-L30").expect("long range");
        assert_eq!(s.total_lines, 26);
        assert_eq!(s.lines.len(), RUST_SNIPPET_MAX_LINES);
        assert_eq!(s.lines[0], "line 5");
        assert!(code(LanguageId::Plain, &src, "L30").is_ok());
        assert_eq!(
            code(LanguageId::Plain, &src, "L31"),
            Err("line range starts past the end of the file")
        );
        assert_eq!(
            code(LanguageId::Plain, &src, "L29-L31"),
            Err("line range ends past the end of the file")
        );
        // Common indentation only; deeper lines keep their relative indent.
        let nested = "a {\n    b {\n        c\n    }\n";
        assert_eq!(
            code(LanguageId::Plain, nested, "L2-L4").unwrap().lines,
            ["b {", "    c", "}"]
        );
        // Ranges ignore syntax errors elsewhere and inside the range.
        let broken = "fn broken(x: u32 {\n    x +\n}\n";
        assert_eq!(snippet(broken, "L1-L2").unwrap().lines.len(), 2);
        // Reversed, zero and malformed ranges are not ranges.
        for bad in ["L0", "L5-L2", "L1-", "#L1"] {
            assert!(code(LanguageId::Json, "{}\n", bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            code(LanguageId::Json, "{}\n", "main"),
            Err("JSON snippets need a line range such as #L10-L25")
        );
        assert_eq!(
            code(LanguageId::Toml, "a = 1\n", "L2"),
            Err("line range starts past the end of the file")
        );
    }

    #[test]
    fn oversized_documents_are_refused_for_every_language() {
        let big = DocumentText::from(" ".repeat(RUST_SNIPPET_MAX_DOC_BYTES + 1).as_str());
        assert_eq!(
            code_snippet(&big, LanguageId::Json, "L1").err(),
            Some("JSON source is too large for a snippet")
        );
        assert_eq!(
            code_snippet(&big, LanguageId::Morrow, "main").err(),
            Some("Morrow source is too large for a snippet")
        );
    }
}
