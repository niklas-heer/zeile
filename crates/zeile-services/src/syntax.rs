//! Incremental Tree-sitter parsing, viewport highlighting, and symbol extraction.
//!
//! [`SyntaxEngine`] keeps one cached [`tree_sitter::Tree`] per buffer. Trees are
//! built from rope chunks ([`DocumentText::chunks_for_tree_sitter`]) so large
//! files never need a contiguous `String`, and edits from a
//! [`zeile_core::ChangeSet`] are applied incrementally through
//! [`tree_sitter::Tree::edit`] before reparsing against the old tree.
//!
//! Morrow and Markdown have no linked grammar; they use small line lexers that
//! only look at the requested lines.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use serde::{Deserialize, Serialize};
use tree_sitter::{InputEdit, Language, Node, Parser, Point, Tree, TreeCursor};
use zeile_core::{
    BufferId, ByteOffset, DocumentText, LanguageId, LineIdx, Revision, TreeSitterEdit,
};

mod grammar;
pub use grammar::LineGrammar;
mod query;
mod snippet;
mod sql;
pub use query::{
    SyntaxNodeFacts, SyntaxSelect, SyntaxSelection, SyntaxTreeSnapshot, SyntaxTrees, SyntaxWalk,
};
pub(crate) use snippet::SnippetSource;

pub use snippet::{
    CodeSnippet, RUST_SNIPPET_MAX_DOC_BYTES, RUST_SNIPPET_MAX_LINE_BYTES, RUST_SNIPPET_MAX_LINES,
    RustSnippet, code_snippet, rust_snippet,
};

/// The highlight class of a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SyntaxTokenKind {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Macro,
    Attribute,
    Operator,
}

/// A highlighted span inside one line. Offsets are UTF-8 bytes relative to the
/// start of the line and never include the line break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SyntaxSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub kind: SyntaxTokenKind,
}

/// A document symbol for outlines and symbol pickers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExtractedSymbol {
    pub name: String,
    /// A lowercase kind such as `function`, `method`, `struct`, `enum`,
    /// `trait`, `impl`, `class`, `heading`, `task`, or `task-done`.
    pub kind: String,
    /// Zero-based line of the symbol's name.
    pub line: usize,
    /// Nesting depth: the number of enclosing symbols (heading level - 1 for
    /// Markdown headings).
    pub depth: usize,
}

/// The Tree-sitter grammar linked for `language`, if any.
#[must_use]
pub fn tree_sitter_language(language: LanguageId) -> Option<Language> {
    Some(match language {
        LanguageId::Rust => tree_sitter_rust::LANGUAGE.into(),
        LanguageId::Json => tree_sitter_json::LANGUAGE.into(),
        LanguageId::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        LanguageId::Python => tree_sitter_python::LANGUAGE.into(),
        LanguageId::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        LanguageId::Bash => tree_sitter_bash::LANGUAGE.into(),
        LanguageId::C => tree_sitter_c::LANGUAGE.into(),
        LanguageId::Go => tree_sitter_go::LANGUAGE.into(),
        LanguageId::Markdown
        | LanguageId::Morrow
        | LanguageId::Org
        | LanguageId::Sql
        | LanguageId::Plain => return None,
    })
}

/// True when `language` is parsed with a linked Tree-sitter grammar.
#[must_use]
pub fn has_tree_sitter_grammar(language: LanguageId) -> bool {
    tree_sitter_language(language).is_some()
}

struct BufferSyntax {
    grammar: Option<LineGrammar>,
    language: LanguageId,
    revision: Revision,
    tree: Option<Tree>,
}

/// Per-buffer syntax state: cached trees, languages, and revisions.
pub struct SyntaxEngine {
    parsers: HashMap<LanguageId, Parser>,
    buffers: HashMap<BufferId, BufferSyntax>,
}

impl Default for SyntaxEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SyntaxEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxEngine")
            .field("buffers", &self.buffers.len())
            .finish_non_exhaustive()
    }
}

impl SyntaxEngine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            parsers: HashMap::new(),
            buffers: HashMap::new(),
        }
    }

    /// Parses `doc` from scratch and caches the tree for `buffer_id`.
    /// Languages without a grammar are recorded without a tree.
    pub fn parse(
        &mut self,
        buffer_id: BufferId,
        language: LanguageId,
        revision: Revision,
        doc: &DocumentText,
    ) {
        self.parse_with_grammar(buffer_id, language, revision, doc, None);
    }

    pub fn parse_with_grammar(
        &mut self,
        buffer_id: BufferId,
        language: LanguageId,
        revision: Revision,
        doc: &DocumentText,
        grammar: Option<LineGrammar>,
    ) {
        let tree = self.parse_doc(language, doc, None);
        self.buffers.insert(
            buffer_id,
            BufferSyntax {
                language,
                revision,
                tree,
                grammar,
            },
        );
    }

    /// Applies `edits` (in the order returned by [`zeile_core::ChangeSet::apply`])
    /// to the cached tree and reparses incrementally. `doc` must be the text
    /// after the edits. Falls back to a full parse when no tree is cached.
    /// Returns false when `buffer_id` is unknown.
    pub fn apply_edits(
        &mut self,
        buffer_id: BufferId,
        revision: Revision,
        edits: &[TreeSitterEdit],
        doc: &DocumentText,
    ) -> bool {
        let Some(mut state) = self.buffers.remove(&buffer_id) else {
            return false;
        };
        let new_tree = match state.tree.take() {
            Some(mut tree) => {
                for e in edits {
                    tree.edit(&to_input_edit(e));
                }
                self.parse_doc(state.language, doc, Some(&tree))
            }
            None => self.parse_doc(state.language, doc, None),
        };
        state.tree = new_tree;
        state.revision = revision;
        self.buffers.insert(buffer_id, state);
        true
    }

    /// Forgets `buffer_id`.
    pub fn remove(&mut self, buffer_id: BufferId) {
        self.buffers.remove(&buffer_id);
    }

    /// The revision the cached state for `buffer_id` was computed against.
    #[must_use]
    pub fn revision(&self, buffer_id: BufferId) -> Option<Revision> {
        self.buffers.get(&buffer_id).map(|b| b.revision)
    }

    /// The language recorded for `buffer_id`.
    #[must_use]
    pub fn language(&self, buffer_id: BufferId) -> Option<LanguageId> {
        self.buffers.get(&buffer_id).map(|b| b.language)
    }

    /// True when a Tree-sitter tree is cached for `buffer_id`.
    #[must_use]
    pub fn has_tree(&self, buffer_id: BufferId) -> bool {
        self.buffers
            .get(&buffer_id)
            .is_some_and(|b| b.tree.is_some())
    }

    /// The S-expression of the cached tree (for debugging and tests).
    #[must_use]
    pub fn tree_sexp(&self, buffer_id: BufferId) -> Option<String> {
        self.buffers
            .get(&buffer_id)
            .and_then(|b| b.tree.as_ref())
            .map(|t| t.root_node().to_sexp())
    }

    fn parse_doc(
        &mut self,
        language: LanguageId,
        doc: &DocumentText,
        old_tree: Option<&Tree>,
    ) -> Option<Tree> {
        let ts_language = tree_sitter_language(language)?;
        let parser = match self.parsers.entry(language) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut parser = Parser::new();
                parser.set_language(&ts_language).ok()?;
                v.insert(parser)
            }
        };
        let mut read = |byte: usize, _point: Point| doc.chunks_for_tree_sitter(byte);
        parser.parse_with_options(&mut read, old_tree, None)
    }

    /// Highlight spans for the zero-based lines in `line_range`, keyed by line.
    /// Only Tree-sitter nodes that intersect the range are visited.
    #[must_use]
    pub fn highlight_range(
        &self,
        buffer_id: BufferId,
        doc: &DocumentText,
        line_range: Range<usize>,
    ) -> BTreeMap<usize, Vec<SyntaxSpan>> {
        let mut out = BTreeMap::new();
        let line_count = doc.line_count();
        let first = line_range.start.min(line_count);
        let last = line_range.end.min(line_count);
        if first >= last {
            return out;
        }
        let Some(state) = self.buffers.get(&buffer_id) else {
            return out;
        };
        if let Some(g) = &state.grammar {
            return g.highlight(doc, first..last);
        }
        match (&state.tree, state.language) {
            (Some(tree), _) => highlight_tree(tree, doc, first..last, &mut out),
            (None, LanguageId::Morrow) => {
                for line in first..last {
                    let text = doc.line_text_without_newline(LineIdx(line));
                    push_line(&mut out, line, lex_morrow_line(&text));
                }
            }
            (None, LanguageId::Markdown) => {
                for line in first..last {
                    let text = doc.line_text_without_newline(LineIdx(line));
                    push_line(&mut out, line, lex_markdown_line(&text));
                }
            }
            (None, LanguageId::Org) => {
                for line in first..last {
                    let text = doc.line_text_without_newline(LineIdx(line));
                    push_line(&mut out, line, lex_org_line(&text));
                }
            }
            (None, LanguageId::Sql) => out = sql::highlight(doc, first..last),
            (None, _) => {}
        }
        out
    }

    /// Outline symbols for `buffer_id`.
    #[must_use]
    pub fn extract_symbols(&self, buffer_id: BufferId, doc: &DocumentText) -> Vec<ExtractedSymbol> {
        let Some(state) = self.buffers.get(&buffer_id) else {
            return Vec::new();
        };
        if let Some(grammar) = &state.grammar {
            return grammar.symbols(doc);
        }
        match (&state.tree, state.language) {
            (Some(tree), language) => tree_symbols(tree, doc, language),
            (None, LanguageId::Morrow) => morrow_symbols(doc),
            (None, LanguageId::Markdown) => markdown_symbols(doc),
            (None, LanguageId::Org) => org_symbols(doc),
            (None, LanguageId::Sql) => sql::symbols(doc),
            (None, _) => Vec::new(),
        }
    }
}

fn push_line(out: &mut BTreeMap<usize, Vec<SyntaxSpan>>, line: usize, spans: Vec<SyntaxSpan>) {
    if !spans.is_empty() {
        out.insert(line, spans);
    }
}

fn to_point(p: zeile_core::TreeSitterPoint) -> Point {
    Point {
        row: p.row,
        column: p.column,
    }
}

fn to_input_edit(e: &TreeSitterEdit) -> InputEdit {
    InputEdit {
        start_byte: e.start_byte,
        old_end_byte: e.old_end_byte,
        new_end_byte: e.new_end_byte,
        start_position: to_point(e.start_position),
        old_end_position: to_point(e.old_end_position),
        new_end_position: to_point(e.new_end_position),
    }
}

// ----- Tree-sitter highlighting ---------------------------------------------

/// Kind and field of one ancestor on the cursor path.
#[derive(Clone, Copy)]
struct Ancestor {
    kind: &'static str,
    field: Option<&'static str>,
}

fn highlight_tree(
    tree: &Tree,
    doc: &DocumentText,
    lines: Range<usize>,
    out: &mut BTreeMap<usize, Vec<SyntaxSpan>>,
) {
    let range_start = doc.line_start_byte(LineIdx(lines.start)).0;
    let range_end = doc
        .line_end_byte(LineIdx(lines.end - 1))
        .0
        .max(range_start + 1);
    let mut cursor: TreeCursor<'_> = tree.walk();
    let mut ancestors: Vec<Ancestor> = Vec::new();
    'outer: loop {
        let node = cursor.node();
        let field = cursor.field_name();
        let past_end = node.start_byte() >= range_end;
        let intersects =
            !past_end && node.end_byte() > range_start && node.end_byte() > node.start_byte();
        if intersects {
            let parent = ancestors.last().copied();
            let grandparent = ancestors.len().checked_sub(2).map(|i| ancestors[i]);
            if let Some(kind) = classify_whole(node, field, parent) {
                emit_node(doc, node, kind, &lines, out);
            } else if node.child_count() == 0 {
                if let Some(kind) = classify_leaf(node, field, parent, grandparent) {
                    emit_node(doc, node, kind, &lines, out);
                }
            } else if cursor.goto_first_child_for_byte(range_start).is_some() {
                ancestors.push(Ancestor {
                    kind: node.kind(),
                    field,
                });
                continue 'outer;
            }
        }
        let mut try_sibling = !past_end;
        loop {
            if try_sibling && cursor.goto_next_sibling() {
                continue 'outer;
            }
            if !cursor.goto_parent() {
                break 'outer;
            }
            ancestors.pop();
            try_sibling = true;
        }
    }
    for spans in out.values_mut() {
        spans.sort_by_key(|s| (s.start_byte, s.end_byte));
        spans.dedup_by(|b, a| b.start_byte < a.end_byte);
    }
}

/// Splits a node's byte range into per-line spans clipped to `lines`.
fn emit_node(
    doc: &DocumentText,
    node: Node<'_>,
    kind: SyntaxTokenKind,
    lines: &Range<usize>,
    out: &mut BTreeMap<usize, Vec<SyntaxSpan>>,
) {
    let (start, end) = (node.start_byte(), node.end_byte());
    let first = node.start_position().row.max(lines.start);
    let last_row =
        if node.end_position().column == 0 && node.end_position().row > node.start_position().row {
            node.end_position().row - 1
        } else {
            node.end_position().row
        };
    let last = last_row.min(lines.end.saturating_sub(1));
    for line in first..=last {
        let ls = doc.line_start_byte(LineIdx(line)).0;
        let le = doc.line_end_byte(LineIdx(line)).0;
        let s = start.max(ls);
        let e = end.min(le);
        if e > s {
            out.entry(line).or_default().push(SyntaxSpan {
                start_byte: s - ls,
                end_byte: e - ls,
                kind,
            });
        }
    }
}

fn is_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "string"
            | "raw_string"
            | "template_string"
            | "interpreted_string_literal"
            | "rune_literal"
            | "system_lib_string"
            | "basic_string"
            | "literal_string"
            | "ml_basic_string"
            | "ml_literal_string"
            | "heredoc_body"
            | "ansi_c_string"
            | "regex"
    )
}

fn is_number_kind(kind: &str) -> bool {
    matches!(
        kind,
        "integer_literal"
            | "float_literal"
            | "number"
            | "integer"
            | "float"
            | "int_literal"
            | "imaginary_literal"
            | "number_literal"
            | "boolean_literal"
            | "boolean"
            | "true"
            | "false"
            | "null"
            | "none"
            | "nil"
            | "iota"
            | "offset_date_time"
            | "local_date_time"
            | "local_date"
            | "local_time"
    )
}

/// Nodes highlighted as a whole without descending into their children.
fn classify_whole(
    node: Node<'_>,
    field: Option<&str>,
    parent: Option<Ancestor>,
) -> Option<SyntaxTokenKind> {
    let kind = node.kind();
    if !node.is_named() {
        return None;
    }
    if kind.contains("comment") {
        return Some(SyntaxTokenKind::Comment);
    }
    // JSON object keys read better as attributes than as plain strings.
    if field == Some("key") && parent.is_some_and(|p| p.kind == "pair") {
        return Some(SyntaxTokenKind::Attribute);
    }
    if is_string_kind(kind) {
        return Some(SyntaxTokenKind::String);
    }
    if is_number_kind(kind) {
        return Some(SyntaxTokenKind::Number);
    }
    match kind {
        "attribute_item" | "inner_attribute_item" | "decorator" => Some(SyntaxTokenKind::Attribute),
        "bare_key" | "quoted_key" => Some(SyntaxTokenKind::Attribute),
        "lifetime" => Some(SyntaxTokenKind::Type),
        "command_name" => Some(SyntaxTokenKind::Function),
        "preproc_arg" => Some(SyntaxTokenKind::Macro),
        _ => None,
    }
}

const FUNCTION_DEFS: &[&str] = &[
    "function_item",
    "function_signature_item",
    "function_definition",
    "function_declaration",
    "generator_function_declaration",
    "method_declaration",
    "method_definition",
    "method_spec",
];

const OPERATORS: &[&str] = &[
    "=", "==", "!=", "===", "!==", "+", "-", "*", "/", "%", "&&", "||", "!", "<", ">", "<=", ">=",
    "=>", "->", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=", "&", "|", "^", "~",
    "<<", ">>", "?", "::", "..", "..=", "...", ":=", "**", "//", "<-", "++", "--", "??", "?.",
];

fn classify_leaf(
    node: Node<'_>,
    field: Option<&str>,
    parent: Option<Ancestor>,
    grandparent: Option<Ancestor>,
) -> Option<SyntaxTokenKind> {
    let kind = node.kind();
    let parent_kind = parent.map_or("", |p| p.kind);
    if !node.is_named() {
        if parent_kind == "macro_invocation" && kind == "!" {
            return Some(SyntaxTokenKind::Macro);
        }
        if kind.starts_with('#') && kind.len() > 1 {
            return Some(SyntaxTokenKind::Macro);
        }
        let first = kind.chars().next()?;
        if first.is_alphabetic() && kind.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Some(SyntaxTokenKind::Keyword);
        }
        if OPERATORS.contains(&kind) {
            return Some(SyntaxTokenKind::Operator);
        }
        return None;
    }
    match kind {
        "type_identifier"
        | "primitive_type"
        | "predefined_type"
        | "builtin_type"
        | "sized_type_specifier"
        | "package_identifier" => return Some(SyntaxTokenKind::Type),
        "self" | "crate" | "super" | "mutable_specifier" | "metavariable" => {
            return Some(SyntaxTokenKind::Keyword);
        }
        "escape_sequence" => return Some(SyntaxTokenKind::String),
        _ => {}
    }
    let is_ident = matches!(
        kind,
        "identifier" | "field_identifier" | "property_identifier" | "word"
    );
    if !is_ident {
        return None;
    }
    if parent_kind == "macro_invocation" && field == Some("macro") {
        return Some(SyntaxTokenKind::Macro);
    }
    if parent_kind == "macro_definition" && field == Some("name") {
        return Some(SyntaxTokenKind::Macro);
    }
    if field == Some("name") && FUNCTION_DEFS.contains(&parent_kind) {
        return Some(SyntaxTokenKind::Function);
    }
    if field == Some("name")
        && matches!(
            parent_kind,
            "class_definition" | "class_declaration" | "type_spec" | "struct_item" | "enum_item"
        )
    {
        return Some(SyntaxTokenKind::Type);
    }
    if field == Some("declarator") && parent_kind == "function_declarator" {
        return Some(SyntaxTokenKind::Function);
    }
    if field == Some("function") && matches!(parent_kind, "call_expression" | "call") {
        return Some(SyntaxTokenKind::Function);
    }
    // `a.b()`: the field of a member expression that is itself called.
    if matches!(field, Some("field" | "property" | "attribute" | "name"))
        && matches!(
            parent_kind,
            "field_expression"
                | "member_expression"
                | "selector_expression"
                | "attribute"
                | "scoped_identifier"
        )
        && parent.is_some_and(|p| p.field == Some("function"))
        && grandparent.is_some_and(|g| matches!(g.kind, "call_expression" | "call"))
    {
        return Some(SyntaxTokenKind::Function);
    }
    None
}

// ----- Tree-sitter symbols --------------------------------------------------

fn node_text(doc: &DocumentText, node: Node<'_>) -> String {
    doc.slice_str(ByteOffset(node.start_byte()), ByteOffset(node.end_byte()))
        .into_owned()
}

/// Finds the identifier inside a C declarator chain (`*foo(int)` → `foo`).
fn c_declarator_name(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..16 {
        match node.kind() {
            "identifier" | "field_identifier" => return Some(node),
            _ => node = node.child_by_field_name("declarator")?,
        }
    }
    None
}

fn symbol_for<'t>(
    node: Node<'t>,
    language: LanguageId,
    enclosing: Option<&'static str>,
) -> Option<(&'static str, Node<'t>, Option<String>)> {
    let name = |n: Node<'t>| n.child_by_field_name("name");
    let in_type = matches!(enclosing, Some("impl" | "trait" | "class"));
    let fn_kind = if in_type { "method" } else { "function" };
    match (language, node.kind()) {
        (LanguageId::Rust, "function_item" | "function_signature_item") => {
            Some((fn_kind, name(node)?, None))
        }
        (LanguageId::Rust, "struct_item") => Some(("struct", name(node)?, None)),
        (LanguageId::Rust, "enum_item") => Some(("enum", name(node)?, None)),
        (LanguageId::Rust, "union_item") => Some(("union", name(node)?, None)),
        (LanguageId::Rust, "trait_item") => Some(("trait", name(node)?, None)),
        (LanguageId::Rust, "mod_item") => Some(("module", name(node)?, None)),
        (LanguageId::Rust, "macro_definition") => Some(("macro", name(node)?, None)),
        (LanguageId::Rust, "type_item") => Some(("type", name(node)?, None)),
        (LanguageId::Rust, "const_item" | "static_item") => Some(("constant", name(node)?, None)),
        (LanguageId::Rust, "impl_item") => {
            let ty = node.child_by_field_name("type")?;
            Some(("impl", ty, None))
        }
        (LanguageId::Python, "function_definition") => Some((fn_kind, name(node)?, None)),
        (LanguageId::Python, "class_definition") => Some(("class", name(node)?, None)),
        (LanguageId::JavaScript, "function_declaration" | "generator_function_declaration") => {
            Some(("function", name(node)?, None))
        }
        (LanguageId::JavaScript, "class_declaration") => Some(("class", name(node)?, None)),
        (LanguageId::JavaScript, "method_definition") => Some(("method", name(node)?, None)),
        (LanguageId::JavaScript, "variable_declarator") => {
            let value = node.child_by_field_name("value")?;
            if matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "function"
            ) {
                Some(("function", name(node)?, None))
            } else {
                None
            }
        }
        (LanguageId::Go, "function_declaration") => Some(("function", name(node)?, None)),
        (LanguageId::Go, "method_declaration") => Some(("method", name(node)?, None)),
        (LanguageId::Go, "type_spec") => Some(("type", name(node)?, None)),
        (LanguageId::C, "function_definition") => {
            let decl = node.child_by_field_name("declarator")?;
            Some(("function", c_declarator_name(decl)?, None))
        }
        (LanguageId::C, "struct_specifier" | "enum_specifier" | "union_specifier") => {
            node.child_by_field_name("body")?;
            let kind = match node.kind() {
                "struct_specifier" => "struct",
                "enum_specifier" => "enum",
                _ => "union",
            };
            Some((kind, name(node)?, None))
        }
        (LanguageId::Bash, "function_definition") => Some(("function", name(node)?, None)),
        (LanguageId::Toml, "table" | "table_array_element") => {
            let mut c = node.walk();
            let key = node
                .named_children(&mut c)
                .find(|n| matches!(n.kind(), "bare_key" | "dotted_key" | "quoted_key"))?;
            Some(("table", key, None))
        }
        _ => None,
    }
}

fn tree_symbols(tree: &Tree, doc: &DocumentText, language: LanguageId) -> Vec<ExtractedSymbol> {
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    // One entry per ancestor on the path: the symbol kind it opened, if any.
    let mut path: Vec<Option<&'static str>> = Vec::new();
    let mut enclosing: Vec<&'static str> = Vec::new();
    loop {
        let node = cursor.node();
        let opened =
            symbol_for(node, language, enclosing.last().copied()).map(|(kind, name_node, name)| {
                let mut name = name.unwrap_or_else(|| node_text(doc, name_node));
                if kind == "impl"
                    && let Some(tr) = node.child_by_field_name("trait")
                {
                    name = format!("{} for {name}", node_text(doc, tr));
                }
                out.push(ExtractedSymbol {
                    name,
                    kind: kind.to_owned(),
                    line: name_node.start_position().row,
                    depth: enclosing.len(),
                });
                kind
            });
        if cursor.goto_first_child() {
            path.push(opened);
            if let Some(kind) = opened {
                enclosing.push(kind);
            }
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return out;
            }
            if let Some(Some(_)) = path.pop() {
                enclosing.pop();
            }
        }
    }
}

// ----- Line lexers ----------------------------------------------------------

const MORROW_KEYWORDS: &[&str] = &[
    "fn", "pub", "record", "enum", "let", "mut", "match", "if", "else", "while", "return",
    "import", "extern", "expect", "test", "mock", "for", "in", "break", "continue", "as", "type",
    "const", "use", "trait", "impl", "loop", "and", "or", "not", "self",
];

const MORROW_CONSTANTS: &[&str] = &["true", "false", "none", "nil"];

const LINE_OPERATORS: &[&str] = &[
    "..=", "...", "==", "!=", "<=", ">=", "=>", "->", "&&", "||", "+=", "-=", "*=", "/=", "::",
    "..", "|>", "=", "+", "-", "*", "/", "%", "<", ">", "!", "&", "|", "^", "?",
];

fn span(start: usize, end: usize, kind: SyntaxTokenKind) -> SyntaxSpan {
    SyntaxSpan {
        start_byte: start,
        end_byte: end,
        kind,
    }
}

/// Lexes one line of Morrow source. Stateless: block comments are only
/// recognised when they open and close on the same line.
#[must_use]
pub fn lex_morrow_line(line: &str) -> Vec<SyntaxSpan> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut prev_word: Option<&str> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let rest = &line[i..];
        if rest.starts_with("//") || rest.starts_with('#') && !rest.starts_with("#[") {
            out.push(span(i, bytes.len(), SyntaxTokenKind::Comment));
            break;
        }
        if rest.starts_with("/*") {
            let end = rest.find("*/").map_or(bytes.len(), |p| i + p + 2);
            out.push(span(i, end, SyntaxTokenKind::Comment));
            i = end;
            continue;
        }
        if rest.starts_with("#[") || c == b'@' {
            let end = if c == b'@' {
                i + 1
                    + rest[1..]
                        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '.'))
                        .unwrap_or(rest.len() - 1)
            } else {
                rest.find(']').map_or(bytes.len(), |p| i + p + 1)
            };
            out.push(span(i, end, SyntaxTokenKind::Attribute));
            i = end;
            continue;
        }
        if c == b'"' || c == b'\'' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == c {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = j.min(bytes.len());
            out.push(span(i, end, SyntaxTokenKind::String));
            i = end;
            prev_word = None;
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || (bytes[j] == b'.' && bytes.get(j + 1).is_some_and(u8::is_ascii_digit)))
            {
                j += 1;
            }
            out.push(span(i, j, SyntaxTokenKind::Number));
            i = j;
            prev_word = None;
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        if ch.is_alphabetic() || ch == '_' {
            let len = rest
                .find(|x: char| !(x.is_alphanumeric() || x == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..len];
            let end = i + len;
            let next_non_ws = line[end..].trim_start();
            let kind = if MORROW_KEYWORDS.contains(&word) {
                Some(SyntaxTokenKind::Keyword)
            } else if MORROW_CONSTANTS.contains(&word) {
                Some(SyntaxTokenKind::Number)
            } else if prev_word == Some("fn") || next_non_ws.starts_with('(') {
                Some(SyntaxTokenKind::Function)
            } else if next_non_ws.starts_with('!') && !next_non_ws.starts_with("!=") {
                Some(SyntaxTokenKind::Macro)
            } else if ch.is_uppercase() {
                Some(SyntaxTokenKind::Type)
            } else {
                None
            };
            if let Some(kind) = kind {
                out.push(span(i, end, kind));
            }
            prev_word = Some(word);
            i = end;
            continue;
        }
        if let Some(op) = LINE_OPERATORS.iter().find(|op| rest.starts_with(**op)) {
            out.push(span(i, i + op.len(), SyntaxTokenKind::Operator));
            i += op.len();
            prev_word = None;
            continue;
        }
        i += ch.len_utf8();
        prev_word = None;
    }
    out
}

/// Parses a Markdown task item (`- [ ] text`, `* [x] text`): returns the
/// indentation, whether it is done, and the byte offset of the task text.
fn markdown_task(line: &str) -> Option<(usize, bool, usize)> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let after_bullet = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))?;
    let done = if after_bullet.starts_with("[ ]") {
        false
    } else if after_bullet.starts_with("[x]") || after_bullet.starts_with("[X]") {
        true
    } else {
        return None;
    };
    Some((indent, done, indent + 2 + 3))
}

fn markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((level, rest.trim().trim_end_matches('#').trim_end()))
}

/// Lexes one line of Markdown source for code-view highlighting.
#[must_use]
pub fn lex_markdown_line(line: &str) -> Vec<SyntaxSpan> {
    let mut out = Vec::new();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        out.push(span(indent, line.len(), SyntaxTokenKind::String));
        return out;
    }
    if markdown_heading(line).is_some() {
        out.push(span(indent, line.len(), SyntaxTokenKind::Keyword));
        return out;
    }
    if trimmed.starts_with('>') {
        out.push(span(indent, line.len(), SyntaxTokenKind::Comment));
        return out;
    }
    let mut body = indent;
    if let Some((ind, _, text_at)) = markdown_task(line) {
        out.push(span(ind, ind + 1, SyntaxTokenKind::Operator));
        out.push(span(ind + 2, text_at, SyntaxTokenKind::Attribute));
        body = text_at;
    } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        out.push(span(indent, indent + 1, SyntaxTokenKind::Operator));
        body = indent + 1;
    }
    // Inline code spans.
    let bytes = line.as_bytes();
    let mut i = body;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(p) = line[i + 1..].find('`') {
                let end = i + 1 + p + 1;
                out.push(span(i, end, SyntaxTokenKind::String));
                i = end;
                continue;
            }
            break;
        }
        i += 1;
    }
    out
}

fn morrow_symbols(doc: &DocumentText) -> Vec<ExtractedSymbol> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    for line_idx in 0..doc.line_count() {
        let text = doc.line_text_without_newline(LineIdx(line_idx));
        let code = strip_morrow_noise(&text);
        let mut words = code
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty());
        let mut first = words.next();
        if first == Some("pub") {
            first = words.next();
        }
        let kind = match first {
            Some("fn") => Some(if depth > 0 { "method" } else { "function" }),
            Some("record") => Some("record"),
            Some("enum") => Some("enum"),
            Some("extern") => {
                if words.next() == Some("fn") {
                    Some("function")
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(kind) = kind {
            if let Some(name) = words.next() {
                out.push(ExtractedSymbol {
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                    line: line_idx,
                    depth,
                });
            }
        } else if code.trim_start().starts_with("test ")
            && let Some(name) = text.split('"').nth(1)
        {
            out.push(ExtractedSymbol {
                name: name.to_owned(),
                kind: "test".to_owned(),
                line: line_idx,
                depth,
            });
        }
        for c in code.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    out
}

/// The line with strings and comments blanked so brace counting and keyword
/// scanning ignore them.
fn strip_morrow_noise(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                in_str = None;
            }
            out.push(' ');
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if c == '"' {
            in_str = Some(c);
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

fn markdown_symbols(doc: &DocumentText) -> Vec<ExtractedSymbol> {
    let mut out = Vec::new();
    let mut in_fence: Option<&'static str> = None;
    for line_idx in 0..doc.line_count() {
        let text = doc.line_text_without_newline(LineIdx(line_idx));
        let trimmed = text.trim_start();
        let fence = if trimmed.starts_with("```") {
            Some("```")
        } else if trimmed.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(f) = fence {
            match in_fence {
                Some(open) if open == f => in_fence = None,
                Some(_) => {}
                None => in_fence = Some(f),
            }
            continue;
        }
        if in_fence.is_some() {
            continue;
        }
        if let Some((level, title)) = markdown_heading(&text) {
            out.push(ExtractedSymbol {
                name: title.to_owned(),
                kind: "heading".to_owned(),
                line: line_idx,
                depth: level - 1,
            });
        } else if let Some((indent, done, text_at)) = markdown_task(&text) {
            out.push(ExtractedSymbol {
                name: text[text_at..].trim().to_owned(),
                kind: if done { "task-done" } else { "task" }.to_owned(),
                line: line_idx,
                depth: indent / 2,
            });
        }
    }
    out
}

/// Byte length of an Org timestamp (`<2026-12-10 Thu>` or `[2026-12-10]`)
/// starting at `rest`, if any.
fn org_timestamp_len(rest: &str) -> Option<usize> {
    let close = match rest.as_bytes().first()? {
        b'<' => '>',
        b'[' => ']',
        _ => return None,
    };
    let date = rest.as_bytes().get(1..6)?;
    if !(date[..4].iter().all(u8::is_ascii_digit) && date[4] == b'-') {
        return None;
    }
    rest.find(close).map(|p| p + 1)
}

/// Inline Org markup from `from` on: links, planning keywords, timestamps.
fn lex_org_inline(line: &str, from: usize, out: &mut Vec<SyntaxSpan>) {
    let mut i = from;
    while i < line.len() {
        let rest = &line[i..];
        if rest.starts_with("[[") {
            let end = rest.find("]]").map_or(line.len(), |p| i + p + 2);
            out.push(span(i, end, SyntaxTokenKind::String));
            i = end;
            continue;
        }
        if let Some(kw) = ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
            .iter()
            .find(|k| rest.starts_with(**k))
        {
            out.push(span(i, i + kw.len(), SyntaxTokenKind::Keyword));
            i += kw.len();
            continue;
        }
        if let Some(len) = org_timestamp_len(rest) {
            out.push(span(i, i + len, SyntaxTokenKind::Number));
            i += len;
            continue;
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
}

/// Lexes one line of Org source: headings (stars, TODO state, `[#A]`
/// priority, title, `:tags:`), `#+KEYWORD:` lines and blocks, `# comments`,
/// list bullets and checkboxes, `SCHEDULED:` / `DEADLINE:` planning,
/// timestamps, and `[[links]]`.
#[must_use]
pub fn lex_org_line(line: &str) -> Vec<SyntaxSpan> {
    let mut out = Vec::new();
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if trimmed == "#" || trimmed.starts_with("# ") {
        out.push(span(indent, line.len(), SyntaxTokenKind::Comment));
        return out;
    }
    if crate::org::org_block_marker(line).is_some() {
        out.push(span(indent, line.len(), SyntaxTokenKind::Macro));
        return out;
    }
    if trimmed.starts_with("#+") {
        let end = trimmed.find(':').map_or(line.len(), |p| indent + p + 1);
        out.push(span(indent, end, SyntaxTokenKind::Macro));
        lex_org_inline(line, end, &mut out);
        return out;
    }
    if let Some(h) = crate::org::parse_org_heading(line) {
        out.push(span(0, h.level, SyntaxTokenKind::Operator));
        let mut at = h.level;
        let mut rest = line[at..].trim_start();
        at = line.len() - rest.len();
        if !h.state.is_empty() {
            let word_len = rest.find([' ', '\t']).unwrap_or(rest.len());
            let kind = if crate::org::ORG_CLOSED_STATES.contains(&h.state) {
                SyntaxTokenKind::Comment
            } else {
                SyntaxTokenKind::Keyword
            };
            out.push(span(at, at + word_len, kind));
            rest = rest[word_len..].trim_start();
            at = line.len() - rest.len();
        }
        if h.priority.is_some() {
            out.push(span(at, at + 4, SyntaxTokenKind::Number));
            rest = rest[4..].trim_start();
            at = line.len() - rest.len();
        }
        let (title, tags) = crate::org::split_org_tags(rest);
        if !title.is_empty() {
            out.push(span(at, at + title.len(), SyntaxTokenKind::Function));
        }
        if !tags.is_empty() {
            let end = line.trim_end().len();
            let start = line[..end].rfind([' ', '\t']).map_or(at, |p| p + 1);
            out.push(span(start, end, SyntaxTokenKind::Attribute));
        }
        return out;
    }
    let mut body = indent;
    if let Some((ind, _, text_at)) = markdown_task(line) {
        out.push(span(ind, ind + 1, SyntaxTokenKind::Operator));
        out.push(span(ind + 2, text_at, SyntaxTokenKind::Attribute));
        body = text_at;
    } else if trimmed.starts_with("- [-]") || trimmed.starts_with("+ [-]") {
        out.push(span(indent, indent + 1, SyntaxTokenKind::Operator));
        out.push(span(indent + 2, indent + 5, SyntaxTokenKind::Attribute));
        body = indent + 5;
    } else if trimmed.starts_with("- ") || trimmed.starts_with("+ ") {
        out.push(span(indent, indent + 1, SyntaxTokenKind::Operator));
        body = indent + 1;
    }
    lex_org_inline(line, body, &mut out);
    out
}

/// Outline symbols for Org text: headings (`heading`, or `task` /
/// `task-done` when they carry a TODO state) and checkboxes.
#[must_use]
pub fn org_outline(text: &str) -> Vec<ExtractedSymbol> {
    let mut out = Vec::new();
    let mut in_block = false;
    for (line_idx, line) in text.lines().enumerate() {
        if let Some(open) = crate::org::org_block_marker(line) {
            in_block = open;
            continue;
        }
        if in_block {
            continue;
        }
        if let Some(h) = crate::org::parse_org_heading(line) {
            let kind = if h.state.is_empty() {
                "heading"
            } else if crate::org::ORG_CLOSED_STATES.contains(&h.state) {
                "task-done"
            } else {
                "task"
            };
            out.push(ExtractedSymbol {
                name: h.title.to_owned(),
                kind: kind.to_owned(),
                line: line_idx,
                depth: h.level - 1,
            });
        } else if let Some((indent, done, text_at)) = markdown_task(line) {
            out.push(ExtractedSymbol {
                name: line[text_at..].trim().to_owned(),
                kind: if done { "task-done" } else { "task" }.to_owned(),
                line: line_idx,
                depth: indent / 2,
            });
        }
    }
    out
}

/// [`org_outline`] over a document.
#[must_use]
pub fn org_symbols(doc: &DocumentText) -> Vec<ExtractedSymbol> {
    org_outline(&doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use zeile_core::{ChangeSet, Edit};

    const RUST_SRC: &str = "\
/// Docs.
#[derive(Debug)]
pub struct Point {
    x: i32,
}

enum Shape { Circle, Square }

trait Area {
    fn area(&self) -> f64;
}

impl Area for Point {
    fn area(&self) -> f64 {
        let s = \"hi\";
        println!(\"{}\", s);
        42.0
    }
}

fn main() {
    let p = Point { x: 1 };
    helper(p);
}
";

    fn kinds_on(
        spans: &BTreeMap<usize, Vec<SyntaxSpan>>,
        doc: &DocumentText,
        line: usize,
    ) -> Vec<(String, SyntaxTokenKind)> {
        let text = doc.line_text_without_newline(LineIdx(line));
        spans
            .get(&line)
            .map(|v| {
                v.iter()
                    .map(|s| (text[s.start_byte..s.end_byte].to_owned(), s.kind))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn all_linked_grammars_parse() {
        let samples = [
            (LanguageId::Rust, "fn main() {}\n"),
            (LanguageId::Json, "{\"a\": [1, true, null]}\n"),
            (LanguageId::Toml, "[package]\nname = \"x\"\n"),
            (LanguageId::Python, "def f(x):\n    return 1\n"),
            (LanguageId::JavaScript, "function f() { return 'a'; }\n"),
            (LanguageId::Bash, "echo \"hi\" # c\n"),
            (LanguageId::C, "int main(void) { return 0; }\n"),
            (LanguageId::Go, "package main\nfunc main() {}\n"),
        ];
        let mut engine = SyntaxEngine::new();
        for (i, (lang, src)) in samples.iter().enumerate() {
            let id = BufferId(i as u64);
            let doc = DocumentText::from(*src);
            engine.parse(id, *lang, Revision(1), &doc);
            assert!(engine.has_tree(id), "{lang:?} should parse");
            let sexp = engine.tree_sexp(id).expect("tree");
            assert!(!sexp.contains("ERROR"), "{lang:?}: {sexp}");
            let spans = engine.highlight_range(id, &doc, 0..doc.line_count());
            assert!(!spans.is_empty(), "{lang:?} should produce highlights");
        }
    }

    #[test]
    fn rust_highlight_classes() {
        let mut engine = SyntaxEngine::new();
        let doc = DocumentText::from(RUST_SRC);
        let id = BufferId(1);
        engine.parse(id, LanguageId::Rust, Revision(1), &doc);
        let spans = engine.highlight_range(id, &doc, 0..doc.line_count());
        assert_eq!(
            kinds_on(&spans, &doc, 0),
            vec![("/// Docs.".into(), SyntaxTokenKind::Comment)]
        );
        assert_eq!(
            kinds_on(&spans, &doc, 1),
            vec![("#[derive(Debug)]".into(), SyntaxTokenKind::Attribute)]
        );
        let l2 = kinds_on(&spans, &doc, 2);
        assert!(
            l2.contains(&("pub".into(), SyntaxTokenKind::Keyword)),
            "{l2:?}"
        );
        assert!(l2.contains(&("struct".into(), SyntaxTokenKind::Keyword)));
        assert!(l2.contains(&("Point".into(), SyntaxTokenKind::Type)));
        let l14 = kinds_on(&spans, &doc, 14);
        assert!(
            l14.contains(&("\"hi\"".into(), SyntaxTokenKind::String)),
            "{l14:?}"
        );
        let l15 = kinds_on(&spans, &doc, 15);
        assert!(
            l15.contains(&("println".into(), SyntaxTokenKind::Macro)),
            "{l15:?}"
        );
        assert!(l15.contains(&("!".into(), SyntaxTokenKind::Macro)));
        let l16 = kinds_on(&spans, &doc, 16);
        assert_eq!(l16, vec![("42.0".into(), SyntaxTokenKind::Number)]);
        let l20 = kinds_on(&spans, &doc, 20);
        assert!(
            l20.contains(&("main".into(), SyntaxTokenKind::Function)),
            "{l20:?}"
        );
        let l22 = kinds_on(&spans, &doc, 22);
        assert!(
            l22.contains(&("helper".into(), SyntaxTokenKind::Function)),
            "{l22:?}"
        );
    }

    #[test]
    fn rust_symbols() {
        let mut engine = SyntaxEngine::new();
        let doc = DocumentText::from(RUST_SRC);
        let id = BufferId(1);
        engine.parse(id, LanguageId::Rust, Revision(1), &doc);
        let syms: Vec<(String, String, usize, usize)> = engine
            .extract_symbols(id, &doc)
            .into_iter()
            .map(|s| (s.name, s.kind, s.line, s.depth))
            .collect();
        assert_eq!(
            syms,
            vec![
                ("Point".into(), "struct".into(), 2, 0),
                ("Shape".into(), "enum".into(), 6, 0),
                ("Area".into(), "trait".into(), 8, 0),
                ("area".into(), "method".into(), 9, 1),
                ("Area for Point".into(), "impl".into(), 12, 0),
                ("area".into(), "method".into(), 13, 1),
                ("main".into(), "function".into(), 20, 0),
            ]
        );
    }

    #[test]
    fn incremental_edit_matches_fresh_parse() {
        let mut engine = SyntaxEngine::new();
        let mut doc = DocumentText::from(RUST_SRC);
        let id = BufferId(7);
        engine.parse(id, LanguageId::Rust, Revision(1), &doc);

        // Two edits at once: rename `main` and insert a new function and a comment.
        let main_at = RUST_SRC.find("fn main").expect("main") + 3;
        let changes = ChangeSet::new(vec![
            Edit::insert(ByteOffset(0), "// header\n"),
            Edit::new(ByteOffset(main_at), ByteOffset(main_at + 4), "start"),
            Edit::insert(
                ByteOffset(RUST_SRC.len()),
                "\nfn added(v: u8) -> u8 { v + 1 }\n",
            ),
        ])
        .expect("valid");
        let ts_edits = changes.apply(&mut doc).expect("apply");
        assert_eq!(ts_edits.len(), 3);
        assert!(engine.apply_edits(id, Revision(2), &ts_edits, &doc));
        assert_eq!(engine.revision(id), Some(Revision(2)));

        let mut fresh = SyntaxEngine::new();
        fresh.parse(id, LanguageId::Rust, Revision(2), &doc);

        assert_eq!(engine.tree_sexp(id), fresh.tree_sexp(id));
        let all = 0..doc.line_count();
        assert_eq!(
            engine.highlight_range(id, &doc, all.clone()),
            fresh.highlight_range(id, &doc, all)
        );
        let inc_syms = engine.extract_symbols(id, &doc);
        assert_eq!(inc_syms, fresh.extract_symbols(id, &doc));
        assert!(
            inc_syms
                .iter()
                .any(|s| s.name == "start" && s.kind == "function" && s.line == 21)
        );
        assert!(
            inc_syms
                .iter()
                .any(|s| s.name == "added" && s.kind == "function")
        );
        assert!(!inc_syms.iter().any(|s| s.name == "main"));
        let spans = engine.highlight_range(id, &doc, 0..1);
        assert_eq!(
            kinds_on(&spans, &doc, 0),
            vec![("// header".into(), SyntaxTokenKind::Comment)]
        );
    }

    #[test]
    fn highlight_viewport_of_100k_line_file_is_fast() {
        let mut src = String::with_capacity(100_000 * 40);
        let mut lines = 0;
        while lines < 100_000 {
            src.push_str(
                "/// Doc comment.\nfn f(x: u32) -> u32 {\n    let s = \"str\";\n    x + 1\n}\n",
            );
            lines += 5;
        }
        let doc = DocumentText::from(src.as_str());
        assert!(doc.line_count() >= 100_000);
        let mut engine = SyntaxEngine::new();
        let id = BufferId(9);
        engine.parse(id, LanguageId::Rust, Revision(1), &doc);
        assert!(engine.has_tree(id));

        let viewport = 70_000..70_060;
        let spans = engine.highlight_range(id, &doc, viewport.clone());
        // On a busy machine any run can be slow, but not all of them.
        let fastest = (0..10)
            .map(|_| {
                let start = Instant::now();
                let _ = engine.highlight_range(id, &doc, viewport.clone());
                start.elapsed()
            })
            .min()
            .unwrap();
        assert!(spans.keys().all(|l| viewport.contains(l)));
        assert!(
            spans.len() >= 45,
            "most lines have highlights: {}",
            spans.len()
        );
        let l = 70_000; // 70_000 % 5 == 0 → doc comment line
        assert_eq!(spans[&l], vec![span(0, 16, SyntaxTokenKind::Comment)]);
        assert!(
            fastest.as_millis() < 50,
            "viewport highlight took {fastest:?}"
        );
    }

    #[test]
    fn morrow_line_lexer() {
        let line = "pub fn greet(name: Str) -> Str { let n = 42 // hi";
        let spans = lex_morrow_line(line);
        let got: Vec<(&str, SyntaxTokenKind)> = spans
            .iter()
            .map(|s| (&line[s.start_byte..s.end_byte], s.kind))
            .collect();
        assert_eq!(
            got,
            vec![
                ("pub", SyntaxTokenKind::Keyword),
                ("fn", SyntaxTokenKind::Keyword),
                ("greet", SyntaxTokenKind::Function),
                ("Str", SyntaxTokenKind::Type),
                ("->", SyntaxTokenKind::Operator),
                ("Str", SyntaxTokenKind::Type),
                ("let", SyntaxTokenKind::Keyword),
                ("=", SyntaxTokenKind::Operator),
                ("42", SyntaxTokenKind::Number),
                ("// hi", SyntaxTokenKind::Comment),
            ]
        );
        let s = lex_morrow_line("expect \"a \\\" b\" == x");
        assert_eq!(s[0].kind, SyntaxTokenKind::Keyword);
        assert_eq!(
            (s[1].start_byte, s[1].end_byte, s[1].kind),
            (7, 15, SyntaxTokenKind::String)
        );
    }

    #[test]
    fn morrow_and_markdown_symbols() {
        let mut engine = SyntaxEngine::new();
        let mr = DocumentText::from(
            "import std\nrecord User {\n  name: Str,\n}\nenum Color { Red }\npub fn main() {\n  let s = \"fn nope\"\n}\nextern fn read_file(p: Str) -> Str\ntest \"adds\" {\n}\n",
        );
        engine.parse(BufferId(1), LanguageId::Morrow, Revision(1), &mr);
        let syms: Vec<(String, String, usize)> = engine
            .extract_symbols(BufferId(1), &mr)
            .into_iter()
            .map(|s| (s.name, s.kind, s.line))
            .collect();
        assert_eq!(
            syms,
            vec![
                ("User".into(), "record".into(), 1),
                ("Color".into(), "enum".into(), 4),
                ("main".into(), "function".into(), 5),
                ("read_file".into(), "function".into(), 8),
                ("adds".into(), "test".into(), 9),
            ]
        );
        let hl = engine.highlight_range(BufferId(1), &mr, 0..mr.line_count());
        assert_eq!(hl[&0][0].kind, SyntaxTokenKind::Keyword);

        let md = DocumentText::from(
            "# Title\n\n## Tasks\n- [ ] write\n  - [x] done\n```\n# not heading\n```\n### Deep ###\n",
        );
        engine.parse(BufferId(2), LanguageId::Markdown, Revision(1), &md);
        let syms: Vec<(String, String, usize, usize)> = engine
            .extract_symbols(BufferId(2), &md)
            .into_iter()
            .map(|s| (s.name, s.kind, s.line, s.depth))
            .collect();
        assert_eq!(
            syms,
            vec![
                ("Title".into(), "heading".into(), 0, 0),
                ("Tasks".into(), "heading".into(), 2, 1),
                ("write".into(), "task".into(), 3, 0),
                ("done".into(), "task-done".into(), 4, 1),
                ("Deep".into(), "heading".into(), 8, 2),
            ]
        );
        let hl = engine.highlight_range(BufferId(2), &md, 0..md.line_count());
        assert_eq!(hl[&0], vec![span(0, 7, SyntaxTokenKind::Keyword)]);
        assert_eq!(hl[&3][1], span(2, 5, SyntaxTokenKind::Attribute));
    }

    #[test]
    fn other_language_symbols() {
        type Case<'a> = (LanguageId, &'a str, &'a [(&'a str, &'a str)]);
        let mut engine = SyntaxEngine::new();
        let cases: &[Case<'_>] = &[
            (
                LanguageId::Python,
                "class A:\n    def m(self):\n        pass\n\ndef top():\n    pass\n",
                &[("A", "class"), ("m", "method"), ("top", "function")],
            ),
            (
                LanguageId::JavaScript,
                "function a() {}\nconst b = () => 1;\nclass C { m() {} }\n",
                &[
                    ("a", "function"),
                    ("b", "function"),
                    ("C", "class"),
                    ("m", "method"),
                ],
            ),
            (
                LanguageId::Go,
                "package main\ntype T struct{}\nfunc (t T) M() {}\nfunc main() {}\n",
                &[("T", "type"), ("M", "method"), ("main", "function")],
            ),
            (
                LanguageId::C,
                "struct S { int x; };\nstatic int *make(int n) { return 0; }\n",
                &[("S", "struct"), ("make", "function")],
            ),
            (
                LanguageId::Bash,
                "greet() { echo hi; }\n",
                &[("greet", "function")],
            ),
            (
                LanguageId::Toml,
                "[package]\nname = \"x\"\n[dependencies.serde]\n",
                &[("package", "table"), ("dependencies.serde", "table")],
            ),
        ];
        for (i, (lang, src, want)) in cases.iter().enumerate() {
            let id = BufferId(100 + i as u64);
            let doc = DocumentText::from(*src);
            engine.parse(id, *lang, Revision(1), &doc);
            let got: Vec<(String, String)> = engine
                .extract_symbols(id, &doc)
                .into_iter()
                .map(|s| (s.name, s.kind))
                .collect();
            let want: Vec<(String, String)> = want
                .iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
                .collect();
            assert_eq!(got, want, "{lang:?}");
        }
    }

    #[test]
    fn org_line_lexing() {
        use SyntaxTokenKind as K;
        let kinds = |line: &str| -> Vec<(String, K)> {
            lex_org_line(line)
                .into_iter()
                .map(|s| (line[s.start_byte..s.end_byte].to_owned(), s.kind))
                .collect()
        };
        assert_eq!(
            kinds("** TODO [#A] Ship it :work:zeile:"),
            vec![
                ("**".to_owned(), K::Operator),
                ("TODO".to_owned(), K::Keyword),
                ("[#A]".to_owned(), K::Number),
                ("Ship it".to_owned(), K::Function),
                (":work:zeile:".to_owned(), K::Attribute),
            ]
        );
        assert_eq!(kinds("* DONE old")[1], ("DONE".to_owned(), K::Comment));
        assert_eq!(
            kinds("#+TITLE: Plan"),
            vec![("#+TITLE:".to_owned(), K::Macro)]
        );
        assert_eq!(
            kinds("#+begin_src rust"),
            vec![("#+begin_src rust".to_owned(), K::Macro)]
        );
        assert_eq!(kinds("# note"), vec![("# note".to_owned(), K::Comment)]);
        assert_eq!(
            kinds("  SCHEDULED: <2026-12-10 Thu> see [[file:a.org][a]]"),
            vec![
                ("SCHEDULED:".to_owned(), K::Keyword),
                ("<2026-12-10 Thu>".to_owned(), K::Number),
                ("[[file:a.org][a]]".to_owned(), K::String),
            ]
        );
        assert_eq!(
            kinds("- [X] done"),
            vec![
                ("-".to_owned(), K::Operator),
                ("[X]".to_owned(), K::Attribute)
            ]
        );
        assert!(lex_org_line("plain text").is_empty());
        assert!(lex_org_line("").is_empty());
    }

    #[test]
    fn org_outline_symbols() {
        let syms = org_outline(
            "* Intro\n** TODO Task :x:\n#+BEGIN_SRC\n* no\n#+END_SRC\n*** DONE Old\n- [ ] item\n",
        );
        let got: Vec<(&str, &str, usize, usize)> = syms
            .iter()
            .map(|s| (s.name.as_str(), s.kind.as_str(), s.line, s.depth))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Intro", "heading", 0, 0),
                ("Task", "task", 1, 1),
                ("Old", "task-done", 5, 2),
                ("item", "task", 6, 0),
            ]
        );
    }
}
