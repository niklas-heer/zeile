//! Rust function snippets for Markdown live notes.
//!
//! [`rust_snippet`] parses an in-memory Rust document with the linked
//! Tree-sitter grammar, finds exactly one `function_item` with the requested
//! name, and returns its first lines with highlight spans from the same
//! classifier the editor uses.

use std::collections::BTreeMap;

use tree_sitter::{Node, Parser, Point, Tree};
use zeile_core::{DocumentText, LanguageId, LineIdx};

use super::{SyntaxSpan, highlight_tree, node_text, tree_sitter_language};

/// The most lines a [`RustSnippet`] carries.
pub const RUST_SNIPPET_MAX_LINES: usize = 10;

/// The most UTF-8 bytes one snippet line carries. Longer lines are cut at the
/// last char boundary at or below this limit.
pub const RUST_SNIPPET_MAX_LINE_BYTES: usize = 240;

/// The largest document [`rust_snippet`] will parse, in bytes.
pub const RUST_SNIPPET_MAX_DOC_BYTES: usize = 8 * 1024 * 1024;

/// The opening lines of one Rust function, ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustSnippet {
    /// Zero-based document line where the function item starts.
    pub line: usize,
    /// Up to [`RUST_SNIPPET_MAX_LINES`] lines, beginning with the signature.
    /// The first line starts at the item; when only whitespace precedes it,
    /// that indentation is also removed from the following lines. The last
    /// line ends at the item's end. Each line is at most
    /// [`RUST_SNIPPET_MAX_LINE_BYTES`] bytes and has no line break.
    pub lines: Vec<String>,
    /// Number of document lines the whole function item spans.
    pub total_lines: usize,
    /// Highlight spans per entry of `lines`, as UTF-8 byte offsets into that
    /// line's text. Always the same length as `lines`.
    pub spans: Vec<Vec<SyntaxSpan>>,
}

/// Finds the single Rust `function_item` named `name` in `doc` (free
/// functions, methods, and nested functions alike) and returns its opening
/// lines with highlights.
///
/// # Errors
///
/// Returns a short reason when `name` is not a Rust identifier, the document
/// is too large or cannot be parsed, no function or more than one function has
/// that name, or the matching function contains syntax errors.
pub fn rust_snippet(doc: &DocumentText, name: &str) -> Result<RustSnippet, &'static str> {
    RustSource::parse(doc.clone())?.snippet(name)
}

/// A worker can answer several cards from the same immutable snapshot.
pub(crate) struct RustSource {
    doc: DocumentText,
    tree: Tree,
}

impl RustSource {
    pub(crate) fn parse(doc: DocumentText) -> Result<Self, &'static str> {
        if doc.len_bytes() > RUST_SNIPPET_MAX_DOC_BYTES {
            return Err("Rust source is too large for a snippet");
        }
        let tree = parse_rust(&doc).ok_or("Rust source could not be parsed")?;
        Ok(Self { doc, tree })
    }

    pub(crate) fn snippet(&self, symbol: &str) -> Result<RustSnippet, &'static str> {
        let (owner, name) = zeile_core::document::rust_symbol_parts(symbol)
            .ok_or("symbol name is not a Rust identifier")?;
        let item = find_function(&self.tree, &self.doc, owner, name)?;
        if item.has_error() || item.is_missing() {
            return Err("Rust function contains syntax errors");
        }
        Ok(build_snippet(&self.tree, &self.doc, item))
    }
}

// Only direct members of an impl qualify. A nested function in a method is
// still a free function. Strip generic arguments and any module prefix.
fn impl_matches(doc: &DocumentText, item: Node<'_>, owner: &str) -> bool {
    let Some(block) = item
        .parent()
        .and_then(|list| list.parent())
        .filter(|n| n.kind() == "impl_item")
    else {
        return false;
    };
    let Some(mut ty) = block.child_by_field_name("type") else {
        return false;
    };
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
    node_text(doc, ty) == owner
}

fn parse_rust(doc: &DocumentText) -> Option<Tree> {
    let language = tree_sitter_language(LanguageId::Rust)?;
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let mut read = |byte: usize, _point: Point| doc.chunks_for_tree_sitter(byte);
    parser.parse_with_options(&mut read, None, None)
}

fn find_function<'t>(
    tree: &'t Tree,
    doc: &DocumentText,
    owner: Option<&str>,
    name: &str,
) -> Result<Node<'t>, &'static str> {
    let mut found: Option<Node<'t>> = None;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "function_item"
            && let Some(name_node) = node.child_by_field_name("name")
            && node_text(doc, name_node) == name
            && owner.is_none_or(|ty| impl_matches(doc, node, ty))
        {
            if found.is_some() {
                return Err("Rust function name is ambiguous");
            }
            found = Some(node);
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return found.ok_or("Rust function not found");
            }
        }
    }
}

fn build_snippet(tree: &Tree, doc: &DocumentText, item: Node<'_>) -> RustSnippet {
    let start = item.start_position();
    let end = item.end_position();
    let end_row = if end.column == 0 && end.row > start.row {
        end.row - 1
    } else {
        end.row
    };
    let total_lines = end_row - start.row + 1;
    let shown = total_lines.min(RUST_SNIPPET_MAX_LINES);
    let rows = start.row..start.row + shown;

    let mut highlights = BTreeMap::new();
    highlight_tree(tree, doc, rows.clone(), &mut highlights);

    let first_text = doc.line_text_without_newline(LineIdx(start.row));
    let prefix = &first_text[..start.column.min(first_text.len())];
    let dedent = if prefix.bytes().all(|b| b == b' ' || b == b'\t') {
        prefix.len()
    } else {
        0
    };

    let mut lines = Vec::with_capacity(shown);
    let mut spans = Vec::with_capacity(shown);
    for row in rows {
        let text = doc.line_text_without_newline(LineIdx(row));
        let from = if row == start.row {
            start.column.min(text.len())
        } else {
            leading_whitespace(&text, dedent)
        };
        let to = if row == end.row {
            end.column.min(text.len()).max(from)
        } else {
            text.len()
        };
        let to = floor_char_boundary(&text, (from + RUST_SNIPPET_MAX_LINE_BYTES).min(to));
        lines.push(text[from..to].to_owned());
        spans.push(clip_spans(highlights.get(&row), from, to));
    }

    RustSnippet {
        line: start.row,
        lines,
        total_lines,
        spans,
    }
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
}
