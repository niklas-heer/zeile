//! Read-only structural queries over a pinned Tree-sitter tree.
//!
//! The syntax worker publishes a [`SyntaxTreeSnapshot`] into [`SyntaxTrees`] after every
//! parse. A snapshot is a reference-counted copy of the tree plus the rope it was parsed
//! from, so taking one costs two pointer copies and querying it never parses. Plugins
//! reach this through `editor.syntax_query`; the app pins one snapshot per plugin run and
//! answers only when its revision matches the text the run sees.
//!
//! Every walk is bounded twice: by the number of nodes it lists and by the number of tree
//! nodes it visits, so a very wide or very deep tree cannot stall a plugin run.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tree_sitter::{Node, Tree, TreeCursor};
use zeile_core::{BufferId, ByteOffset, DocumentText, LanguageId, Revision};

use super::SyntaxEngine;

/// What a [`SyntaxSelect`] lists, relative to its anchor (the smallest node that covers
/// the range). See `zeile_protocol::SyntaxRelation` for the plugin-facing names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxWalk {
    /// The anchor, or with kinds the nearest node of those kinds containing it.
    Node,
    /// The smallest node strictly larger than the range that contains it.
    Enclosing,
    /// The nearest ancestor of the anchor.
    Parent,
    /// Every ancestor of the anchor, innermost first.
    Ancestors,
    /// The anchor's children.
    Children,
    /// The anchor's descendants in pre-order.
    Descendants,
    /// The children of the anchor's parent, the anchor included.
    Siblings,
    /// The first sibling after the anchor.
    NextSibling,
    /// The first sibling before the anchor.
    PrevSibling,
}

/// One bounded structural query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxSelect {
    pub walk: SyntaxWalk,
    /// UTF-8 byte range; clamped to the text.
    pub start: usize,
    pub end: usize,
    /// Only list nodes of these kinds; empty lists every kind.
    pub kinds: Vec<String>,
    /// Skip anonymous nodes (literal tokens) when listing and counting.
    pub named_only: bool,
    /// Most nodes to list.
    pub limit: usize,
    /// Levels below the anchor `Descendants` walks; `None` walks all of them.
    pub max_depth: Option<usize>,
    /// Bytes of source text to attach to each node; `0` attaches none.
    pub text_bytes: usize,
    /// Most tree nodes the walk may visit.
    pub max_visits: usize,
}

/// One node as a plugin sees it. Offsets are UTF-8 bytes; lines and columns are
/// zero-based and follow the document's own line breaks, columns in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyntaxNodeFacts {
    pub kind: String,
    pub named: bool,
    /// Field name in the parent, such as `name` or `body`.
    pub field: Option<&'static str>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// Distance from the root.
    pub depth: usize,
    /// Position among the parent's children, counting named children only when the query
    /// is `named_only`; `None` for the root or when counting ran out of budget.
    pub index: Option<usize>,
    /// Children, counted like `index`.
    pub child_count: usize,
    pub has_error: bool,
    pub text: String,
    pub text_truncated: bool,
}

/// The answer to a [`SyntaxSelect`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyntaxSelection {
    pub anchor: Option<SyntaxNodeFacts>,
    pub nodes: Vec<SyntaxNodeFacts>,
    /// More nodes matched than `limit`, or the visit budget ran out.
    pub truncated: bool,
}

/// A tree pinned at one revision with the text it was parsed from.
#[derive(Clone)]
pub struct SyntaxTreeSnapshot {
    buffer_id: BufferId,
    revision: Revision,
    language: LanguageId,
    tree: Tree,
    doc: DocumentText,
}

impl std::fmt::Debug for SyntaxTreeSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxTreeSnapshot")
            .field("buffer_id", &self.buffer_id)
            .field("revision", &self.revision)
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

impl SyntaxEngine {
    /// The cached tree of `buffer_id` with `doc`, the text it was parsed from, or `None`
    /// when the buffer is unknown or its language has no grammar. Cheap: the tree and the
    /// rope are shared, not copied.
    #[must_use]
    pub fn tree_snapshot(
        &self,
        buffer_id: BufferId,
        doc: &DocumentText,
    ) -> Option<SyntaxTreeSnapshot> {
        let state = self.buffers.get(&buffer_id)?;
        Some(SyntaxTreeSnapshot {
            buffer_id,
            revision: state.revision,
            language: state.language,
            tree: state.tree.clone()?,
            doc: doc.clone(),
        })
    }
}

/// The latest tree of every open buffer, shared between the syntax worker (writer) and
/// the plugin host (reader). Clones share one map.
#[derive(Clone, Default)]
pub struct SyntaxTrees(Arc<Mutex<HashMap<BufferId, SyntaxTreeSnapshot>>>);

impl std::fmt::Debug for SyntaxTrees {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.0.lock().map_or(0, |m| m.len());
        f.debug_struct("SyntaxTrees")
            .field("buffers", &len)
            .finish()
    }
}

impl SyntaxTrees {
    /// The latest tree of `buffer_id`, whatever its revision. Compare
    /// [`SyntaxTreeSnapshot::revision`] before trusting its offsets.
    #[must_use]
    pub fn get(&self, buffer_id: BufferId) -> Option<SyntaxTreeSnapshot> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&buffer_id)
            .cloned()
    }

    /// Replace the tree of the snapshot's buffer.
    pub fn publish(&self, snapshot: SyntaxTreeSnapshot) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(snapshot.buffer_id, snapshot);
    }

    /// Forget `buffer_id`.
    pub fn remove(&self, buffer_id: BufferId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&buffer_id);
    }
}

/// Visits left before a walk gives up and marks its answer truncated.
struct Budget {
    left: usize,
    exhausted: bool,
}

impl Budget {
    /// Spend one visit; `false` once the budget is gone.
    fn visit(&mut self) -> bool {
        if self.left == 0 {
            self.exhausted = true;
            return false;
        }
        self.left -= 1;
        true
    }
}

impl SyntaxTreeSnapshot {
    #[must_use]
    pub fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }

    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    #[must_use]
    pub fn language(&self) -> LanguageId {
        self.language
    }

    /// Length of the parsed text in bytes.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.doc.len_bytes()
    }

    /// Answer `query` from this tree.
    #[must_use]
    pub fn select(&self, query: &SyntaxSelect) -> SyntaxSelection {
        let len = self.doc.len_bytes();
        let end = query.end.min(len);
        let start = query.start.min(end);
        let mut budget = Budget {
            left: query.max_visits,
            exhausted: false,
        };
        let root = self.tree.root_node();
        let anchor = if query.named_only {
            root.named_descendant_for_byte_range(start, end)
        } else {
            root.descendant_for_byte_range(start, end)
        }
        .unwrap_or(root);
        // Root first, anchor last. The anchor's depth is its index here.
        let path = path_to(root, anchor, &mut budget);
        let walk = Walk {
            snap: self,
            query,
            budget,
            out: SyntaxSelection::default(),
        };
        walk.run(&path, start, end)
    }

    fn facts(
        &self,
        node: Node<'_>,
        depth: usize,
        index: Option<usize>,
        field: Option<&'static str>,
        query: &SyntaxSelect,
    ) -> SyntaxNodeFacts {
        let (start_line, start_col) = self.doc.line_col_bytes(ByteOffset(node.start_byte()));
        let (end_line, end_col) = self.doc.line_col_bytes(ByteOffset(node.end_byte()));
        let (text, text_truncated) = self.text(node, query.text_bytes);
        SyntaxNodeFacts {
            kind: node.kind().to_owned(),
            named: node.is_named(),
            field,
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            start_line: start_line.0,
            start_col,
            end_line: end_line.0,
            end_col,
            depth,
            index,
            child_count: if query.named_only {
                node.named_child_count()
            } else {
                node.child_count()
            },
            has_error: node.has_error(),
            text,
            text_truncated,
        }
    }

    /// At most `max` bytes of `node`'s text, cut back to a character boundary. Only the
    /// kept bytes are copied out of the rope, so a node spanning the file stays cheap.
    fn text(&self, node: Node<'_>, max: usize) -> (String, bool) {
        if max == 0 {
            return (String::new(), false);
        }
        let start = node.start_byte().min(self.doc.len_bytes());
        let end = node.end_byte().min(self.doc.len_bytes()).max(start);
        let mut cut = end.min(start.saturating_add(max));
        while cut > start && !self.doc.is_char_boundary(ByteOffset(cut)) {
            cut -= 1;
        }
        let text = self.doc.slice_str(ByteOffset(start), ByteOffset(cut));
        (text.into_owned(), cut < end)
    }
}

/// Root to `target`, both included. Falls back to `[root]` when the budget runs out.
fn path_to<'t>(root: Node<'t>, target: Node<'t>, budget: &mut Budget) -> Vec<Node<'t>> {
    let mut path = vec![root];
    let mut node = root;
    while node != target {
        if !budget.visit() {
            return vec![root];
        }
        match node.child_with_descendant(target) {
            Some(next) if next != node => {
                path.push(next);
                node = next;
            }
            _ => break,
        }
    }
    path
}

struct Walk<'s, 'q> {
    snap: &'s SyntaxTreeSnapshot,
    query: &'q SyntaxSelect,
    budget: Budget,
    out: SyntaxSelection,
}

impl Walk<'_, '_> {
    fn counts(&self, node: Node<'_>) -> bool {
        !self.query.named_only || node.is_named()
    }

    fn kind_matches(&self, node: Node<'_>) -> bool {
        self.query.kinds.is_empty() || self.query.kinds.iter().any(|k| k == node.kind())
    }

    fn wanted(&self, node: Node<'_>) -> bool {
        self.counts(node) && self.kind_matches(node)
    }

    /// Add a node; `false` (and truncated) once the limit is reached.
    fn push(&mut self, facts: SyntaxNodeFacts) -> bool {
        if self.out.nodes.len() >= self.query.limit {
            self.out.truncated = true;
            return false;
        }
        self.out.nodes.push(facts);
        true
    }

    /// Facts for a node on the anchor path, with its index and field in its parent.
    fn path_facts(&mut self, path: &[Node<'_>], at: usize) -> SyntaxNodeFacts {
        let node = path[at];
        let (index, field) = match at.checked_sub(1) {
            Some(parent) => self.position(path[parent], node),
            None => (None, None),
        };
        self.snap.facts(node, at, index, field, self.query)
    }

    /// Index (counted like the query counts) and field of `child` in `parent`.
    fn position(
        &mut self,
        parent: Node<'_>,
        child: Node<'_>,
    ) -> (Option<usize>, Option<&'static str>) {
        let mut cursor = parent.walk();
        if !cursor.goto_first_child() {
            return (None, None);
        }
        let mut index = 0;
        loop {
            if !self.budget.visit() {
                return (None, None);
            }
            let node = cursor.node();
            if node == child {
                return (Some(index), cursor.field_name());
            }
            if self.counts(node) {
                index += 1;
            }
            if !cursor.goto_next_sibling() {
                return (None, None);
            }
        }
    }

    fn run(mut self, path: &[Node<'_>], start: usize, end: usize) -> SyntaxSelection {
        let anchor_at = path.len() - 1;
        let anchor = path[anchor_at];
        self.out.anchor = Some(self.path_facts(path, anchor_at));
        match self.query.walk {
            SyntaxWalk::Node => {
                if self.query.kinds.is_empty() {
                    let facts = self.out.anchor.clone().unwrap_or_default();
                    self.push(facts);
                } else {
                    self.first_on_path(path, anchor_at + 1, |_| true);
                }
            }
            SyntaxWalk::Enclosing => {
                let width = end - start;
                self.first_on_path(path, anchor_at + 1, |n| {
                    n.end_byte() - n.start_byte() > width
                });
            }
            SyntaxWalk::Parent => {
                self.first_on_path(path, anchor_at, |_| true);
            }
            SyntaxWalk::Ancestors => {
                for at in (0..anchor_at).rev() {
                    if self.wanted(path[at]) {
                        let facts = self.path_facts(path, at);
                        if !self.push(facts) {
                            break;
                        }
                    }
                }
            }
            SyntaxWalk::Children => self.children(anchor, anchor_at + 1, None),
            SyntaxWalk::Descendants => self.descendants(anchor, anchor_at),
            SyntaxWalk::Siblings => {
                if let Some(parent) = anchor_at.checked_sub(1) {
                    self.children(path[parent], anchor_at, None);
                }
            }
            SyntaxWalk::NextSibling | SyntaxWalk::PrevSibling => {
                if let Some(parent) = anchor_at.checked_sub(1) {
                    let forward = self.query.walk == SyntaxWalk::NextSibling;
                    self.children(path[parent], anchor_at, Some((anchor, forward)));
                }
            }
        }
        self.out.truncated |= self.budget.exhausted;
        self.out
    }

    /// List the innermost wanted node among `path[..below]` that also passes `extra`.
    fn first_on_path(&mut self, path: &[Node<'_>], below: usize, extra: impl Fn(Node<'_>) -> bool) {
        for at in (0..below).rev() {
            if self.wanted(path[at]) && extra(path[at]) {
                let facts = self.path_facts(path, at);
                self.push(facts);
                return;
            }
        }
    }

    /// List the children of `parent` (at `depth`). With `sibling_of`, list only the
    /// first wanted child after (`true`) or the last one before (`false`) that node.
    fn children(&mut self, parent: Node<'_>, depth: usize, sibling_of: Option<(Node<'_>, bool)>) {
        let mut cursor = parent.walk();
        if !cursor.goto_first_child() {
            return;
        }
        let mut index = 0;
        let mut seen_anchor = false;
        let mut before: Option<SyntaxNodeFacts> = None;
        loop {
            if !self.budget.visit() {
                break;
            }
            let node = cursor.node();
            let counted = self.counts(node);
            let wanted = counted && self.kind_matches(node);
            match sibling_of {
                None if wanted => {
                    let facts = self.facts_at(&cursor, depth, index);
                    if !self.push(facts) {
                        return;
                    }
                }
                None => {}
                Some((anchor, forward)) => {
                    if node == anchor {
                        seen_anchor = true;
                        if !forward {
                            break;
                        }
                    } else if wanted && forward && seen_anchor {
                        let facts = self.facts_at(&cursor, depth, index);
                        self.push(facts);
                        return;
                    } else if wanted && !forward {
                        before = Some(self.facts_at(&cursor, depth, index));
                    }
                }
            }
            if counted {
                index += 1;
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        if let Some(facts) = before.filter(|_| seen_anchor) {
            self.push(facts);
        }
    }

    fn facts_at(&self, cursor: &TreeCursor<'_>, depth: usize, index: usize) -> SyntaxNodeFacts {
        self.snap.facts(
            cursor.node(),
            depth,
            Some(index),
            cursor.field_name(),
            self.query,
        )
    }

    /// Pre-order walk below `anchor` (at `anchor_depth`), at most `max_depth` levels.
    fn descendants(&mut self, anchor: Node<'_>, anchor_depth: usize) {
        let mut cursor = anchor.walk();
        if !cursor.goto_first_child() {
            return;
        }
        // Levels below the anchor, and the child index counter of every open level.
        let mut level = 1usize;
        let mut counters = vec![0usize];
        loop {
            if !self.budget.visit() {
                return;
            }
            let node = cursor.node();
            if self.counts(node) {
                let index = counters.last().copied().unwrap_or(0);
                if let Some(counter) = counters.last_mut() {
                    *counter += 1;
                }
                if self.kind_matches(node) {
                    let facts = self.facts_at(&cursor, anchor_depth + level, index);
                    if !self.push(facts) {
                        return;
                    }
                }
            }
            let deeper = self.query.max_depth.is_none_or(|max| level < max);
            if deeper && cursor.goto_first_child() {
                level += 1;
                counters.push(0);
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if level == 1 || !cursor.goto_parent() {
                    return;
                }
                level -= 1;
                counters.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: &str = "fn add(a: i32, b: i32) -> i32 {\n    let sum = a + b;\n    sum\n}\n\nstruct Point { x: i32 }\n";

    fn tree(language: LanguageId, text: &str) -> SyntaxTreeSnapshot {
        let mut engine = SyntaxEngine::new();
        let doc = DocumentText::from_bytes(text.as_bytes()).unwrap();
        engine.parse(BufferId(1), language, Revision(5), &doc);
        engine.tree_snapshot(BufferId(1), &doc).expect("tree")
    }

    fn select(walk: SyntaxWalk, at: usize) -> SyntaxSelect {
        SyntaxSelect {
            walk,
            start: at,
            end: at,
            kinds: Vec::new(),
            named_only: true,
            limit: 64,
            max_depth: None,
            text_bytes: 64,
            max_visits: 20_000,
        }
    }

    fn kinds(sel: &SyntaxSelection) -> Vec<&str> {
        sel.nodes.iter().map(|n| n.kind.as_str()).collect()
    }

    fn texts(sel: &SyntaxSelection) -> Vec<&str> {
        sel.nodes.iter().map(|n| n.text.as_str()).collect()
    }

    #[test]
    fn the_anchor_is_the_smallest_named_node_with_its_place_in_the_tree() {
        let snap = tree(LanguageId::Rust, RUST);
        assert_eq!(snap.revision(), Revision(5));
        assert_eq!(snap.language(), LanguageId::Rust);
        let at = RUST.find("sum =").unwrap();
        let sel = snap.select(&select(SyntaxWalk::Node, at + 1));
        let anchor = sel.anchor.clone().unwrap();
        assert_eq!(anchor.kind, "identifier");
        assert_eq!(anchor.text, "sum");
        assert_eq!(anchor.field, Some("pattern"));
        assert_eq!((anchor.start_byte, anchor.end_byte), (at, at + 3));
        assert_eq!((anchor.start_line, anchor.start_col), (1, 8));
        assert_eq!((anchor.end_line, anchor.end_col), (1, 11));
        assert_eq!(anchor.index, Some(0));
        // source_file > function_item > block > let_declaration > identifier
        assert_eq!(anchor.depth, 4);
        assert_eq!(kinds(&sel), ["identifier"]);
        assert!(!sel.truncated);
    }

    #[test]
    fn ancestors_parent_and_kind_filters_walk_up_innermost_first() {
        let snap = tree(LanguageId::Rust, RUST);
        let at = RUST.find("a + b").unwrap();
        let sel = snap.select(&select(SyntaxWalk::Ancestors, at));
        assert_eq!(
            kinds(&sel),
            [
                "binary_expression",
                "let_declaration",
                "block",
                "function_item",
                "source_file"
            ]
        );
        let depths: Vec<usize> = sel.nodes.iter().map(|n| n.depth).collect();
        assert_eq!(depths, [4, 3, 2, 1, 0]);
        assert_eq!(sel.nodes[3].index, Some(0));
        assert_eq!(sel.nodes[4].index, None);

        let parent = snap.select(&select(SyntaxWalk::Parent, at));
        assert_eq!(kinds(&parent), ["binary_expression"]);
        assert_eq!(parent.nodes[0].field, Some("value"));

        let function = snap.select(&SyntaxSelect {
            kinds: vec!["function_item".into()],
            text_bytes: 16,
            ..select(SyntaxWalk::Node, at)
        });
        assert_eq!(kinds(&function), ["function_item"]);
        assert_eq!(function.nodes[0].start_byte, 0);
        assert!(function.nodes[0].text_truncated);
        assert_eq!(function.nodes[0].text, "fn add(a: i32, b");
    }

    #[test]
    fn enclosing_grows_a_selection_one_step_at_a_time() {
        let snap = tree(LanguageId::Rust, RUST);
        let at = RUST.find("a + b").unwrap();
        // A caret grows to the identifier, then the expression, then the statement.
        let mut range = (at, at);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let sel = snap.select(&SyntaxSelect {
                start: range.0,
                end: range.1,
                ..select(SyntaxWalk::Enclosing, 0)
            });
            let node = &sel.nodes[0];
            seen.push(node.kind.clone());
            range = (node.start_byte, node.end_byte);
        }
        assert_eq!(seen, ["identifier", "binary_expression", "let_declaration"]);
    }

    #[test]
    fn children_and_siblings_count_named_nodes_and_carry_fields() {
        let snap = tree(LanguageId::Rust, RUST);
        let params = RUST.find("(a: i32").unwrap();
        let children = snap.select(&select(SyntaxWalk::Children, params));
        assert_eq!(kinds(&children), ["parameter", "parameter"]);
        assert_eq!(texts(&children), ["a: i32", "b: i32"]);
        let indices: Vec<_> = children.nodes.iter().map(|n| n.index).collect();
        assert_eq!(indices, [Some(0), Some(1)]);
        assert_eq!(children.anchor.as_ref().unwrap().child_count, 2);

        // Without `named_only` a caret anchors on the `(` token, so select the list.
        let all = snap.select(&SyntaxSelect {
            named_only: false,
            start: params,
            end: params + "(a: i32, b: i32)".len(),
            ..select(SyntaxWalk::Children, 0)
        });
        assert_eq!(kinds(&all), ["(", "parameter", ",", "parameter", ")"]);

        let b = RUST.find("b: i32").unwrap();
        let a = RUST.find("a: i32").unwrap();
        // A caret on `a` anchors on the identifier, whose next sibling is its type.
        let next = snap.select(&select(SyntaxWalk::NextSibling, a));
        assert_eq!(texts(&next), ["i32"]);
        assert_eq!(next.nodes[0].field, Some("type"));
        // Selecting the whole parameter anchors on it instead.
        let next = snap.select(&SyntaxSelect {
            start: a,
            end: a + 6,
            ..select(SyntaxWalk::NextSibling, 0)
        });
        assert_eq!(texts(&next), ["b: i32"]);
        let prev = snap.select(&SyntaxSelect {
            start: b,
            end: b + 6,
            ..select(SyntaxWalk::PrevSibling, 0)
        });
        assert_eq!(texts(&prev), ["a: i32"]);
        // The first parameter has no named sibling before it.
        let first = snap.select(&SyntaxSelect {
            start: a,
            end: a + 6,
            ..select(SyntaxWalk::PrevSibling, 0)
        });
        assert!(first.nodes.is_empty());

        let items = snap.select(&select(SyntaxWalk::Siblings, RUST.find("struct").unwrap()));
        assert_eq!(kinds(&items), ["function_item", "struct_item"]);
        assert_eq!(items.nodes[1].index, Some(1));
        let fields = snap.select(&select(SyntaxWalk::Siblings, RUST.find("add").unwrap()));
        let names: Vec<_> = fields.nodes.iter().map(|n| n.field).collect();
        assert_eq!(
            names,
            [
                Some("name"),
                Some("parameters"),
                Some("return_type"),
                Some("body")
            ]
        );
    }

    #[test]
    fn descendants_respect_depth_kinds_limit_and_visit_budget() {
        let snap = tree(LanguageId::Rust, RUST);
        let top = snap.select(&SyntaxSelect {
            max_depth: Some(1),
            ..select(SyntaxWalk::Descendants, 0)
        });
        // A caret at 0 anchors on the `fn` keyword's named parent: the function.
        assert_eq!(top.anchor.as_ref().unwrap().kind, "function_item");
        assert_eq!(
            kinds(&top),
            ["identifier", "parameters", "primitive_type", "block"]
        );

        let source_root = snap.select(&SyntaxSelect {
            start: 0,
            end: RUST.len(),
            kinds: vec!["identifier".into(), "field_identifier".into()],
            ..select(SyntaxWalk::Descendants, 0)
        });
        assert_eq!(source_root.anchor.as_ref().unwrap().kind, "source_file");
        assert_eq!(
            texts(&source_root),
            ["add", "a", "b", "sum", "a", "b", "sum", "x"]
        );
        let depth_of_sum = source_root.nodes[3].depth;
        assert_eq!(depth_of_sum, 4);

        let limited = snap.select(&SyntaxSelect {
            limit: 2,
            ..select(SyntaxWalk::Descendants, 0)
        });
        assert_eq!(limited.nodes.len(), 2);
        assert!(limited.truncated);

        let starved = snap.select(&SyntaxSelect {
            start: 0,
            end: RUST.len(),
            max_visits: 6,
            ..select(SyntaxWalk::Descendants, 0)
        });
        assert!(starved.truncated);
        assert!(starved.nodes.len() < 6);
    }

    #[test]
    fn other_grammars_answer_and_text_cuts_at_character_boundaries() {
        let json = "{\"größe\": [1, 2, 3]}";
        let snap = tree(LanguageId::Json, json);
        let at = json.find('2').unwrap();
        let sel = snap.select(&select(SyntaxWalk::Siblings, at));
        assert_eq!(texts(&sel), ["1", "2", "3"]);
        let key = snap.select(&SyntaxSelect {
            text_bytes: 4,
            kinds: vec!["pair".into()],
            ..select(SyntaxWalk::Parent, json.find('g').unwrap())
        });
        assert_eq!(key.nodes[0].kind, "pair");
        // `{"gr` then `ö` would cross the 4-byte cut, so it stops before it.
        assert_eq!(key.nodes[0].text, "\"gr");
        assert!(key.nodes[0].text_truncated);

        let py = tree(LanguageId::Python, "def f(x):\n    return x\n");
        let ret = py.select(&SyntaxSelect {
            kinds: vec!["function_definition".into()],
            ..select(SyntaxWalk::Ancestors, 20)
        });
        assert_eq!(kinds(&ret), ["function_definition"]);
        assert_eq!(ret.nodes[0].end_line, 1);
    }

    #[test]
    fn languages_without_a_grammar_have_no_snapshot_and_the_store_shares_trees() {
        let mut engine = SyntaxEngine::new();
        let doc = DocumentText::from_bytes(b"# Title\n").unwrap();
        engine.parse(BufferId(2), LanguageId::Markdown, Revision(1), &doc);
        assert!(engine.tree_snapshot(BufferId(2), &doc).is_none());
        assert!(engine.tree_snapshot(BufferId(9), &doc).is_none());

        let trees = SyntaxTrees::default();
        let reader = trees.clone();
        trees.publish(tree(LanguageId::Rust, RUST));
        assert_eq!(reader.get(BufferId(1)).unwrap().revision(), Revision(5));
        trees.remove(BufferId(1));
        assert!(reader.get(BufferId(1)).is_none());
    }

    #[test]
    fn out_of_range_offsets_clamp_to_the_text() {
        let snap = tree(LanguageId::Rust, RUST);
        let sel = snap.select(&SyntaxSelect {
            start: 10_000,
            end: 20_000,
            ..select(SyntaxWalk::Node, 0)
        });
        assert!(sel.anchor.is_some());
    }
}
