//! Typed structural syntax queries: the payloads behind `editor.syntax_query`.
//!
//! A plugin asks about the Tree-sitter tree of the active buffer with a [`SyntaxQuery`]
//! and gets a [`SyntaxQueryResult`] back. A query names an anchor (the smallest node that
//! covers a byte range) and a relation from it: the node itself, the nearest node that
//! strictly encloses the range, its parent, ancestors, children, descendants, or
//! siblings. Every answer is bounded by [`MAX_SYNTAX_QUERY_NODES`] nodes, and one plugin
//! run may ask at most [`MAX_SYNTAX_QUERIES_PER_RUN`] questions.
//!
//! The tree is the one the syntax worker already keeps for highlighting, pinned when the
//! run starts. Queries never parse, never see another buffer, and answer
//! [`SyntaxQueryStatus::Stale`] instead of guessing when the tree trails the text the run
//! was pinned to. Field names match `editor.mr`; every field is always serialized
//! because Morrow's `parse_json` does not fill record defaults.

use serde::{Deserialize, Serialize};

/// Most nodes one answer lists.
pub const MAX_SYNTAX_QUERY_NODES: usize = 256;
/// Nodes an answer lists when the query leaves `limit` at `0`.
pub const DEFAULT_SYNTAX_QUERY_NODES: usize = 64;
/// Most `editor.syntax_query` calls one plugin run may make. Later calls answer
/// [`SyntaxQueryStatus::Budget`].
pub const MAX_SYNTAX_QUERIES_PER_RUN: usize = 64;
/// Longest query JSON in bytes.
pub const MAX_SYNTAX_QUERY_BYTES: usize = 4 * 1024;
/// Most node kinds one query may filter by.
pub const MAX_SYNTAX_QUERY_KINDS: usize = 16;
/// Longest node kind name in bytes.
pub const MAX_SYNTAX_KIND_BYTES: usize = 64;
/// Most bytes of source text one node carries when the query sets `with_text`. Longer
/// text is cut at a character boundary and the node is marked `text_truncated`.
pub const MAX_SYNTAX_NODE_TEXT_BYTES: usize = 256;
/// Most tree nodes one query may visit, whatever it lists. Bounds `descendants` and the
/// sibling walks on very wide or very deep trees.
pub const MAX_SYNTAX_QUERY_VISITS: usize = 20_000;

/// What a query lists, relative to its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxRelation {
    /// The anchor, or with `kinds` the nearest node of those kinds that contains it.
    Node,
    /// The smallest node strictly larger than the query range that contains it, or with
    /// `kinds` the smallest such node of those kinds. Grows a selection one step.
    Enclosing,
    /// The anchor's parent, or with `kinds` its nearest ancestor of those kinds.
    Parent,
    /// The anchor's ancestors, innermost first, up to the root.
    Ancestors,
    /// The anchor's children in source order.
    Children,
    /// The anchor's descendants in source order (pre-order), down to `max_depth` levels.
    Descendants,
    /// The children of the anchor's parent, the anchor included, in source order.
    Siblings,
    /// The first sibling after the anchor (of `kinds`, when given).
    NextSibling,
    /// The first sibling before the anchor (of `kinds`, when given).
    PrevSibling,
}

impl SyntaxRelation {
    /// Every relation with its `op` name, in documentation order.
    pub const ALL: [(Self, &'static str); 9] = [
        (Self::Node, "node"),
        (Self::Enclosing, "enclosing"),
        (Self::Parent, "parent"),
        (Self::Ancestors, "ancestors"),
        (Self::Children, "children"),
        (Self::Descendants, "descendants"),
        (Self::Siblings, "siblings"),
        (Self::NextSibling, "next_sibling"),
        (Self::PrevSibling, "prev_sibling"),
    ];

    /// The relation named `op`.
    pub fn parse(op: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(_, name)| *name == op)
            .map(|(r, _)| *r)
    }

    /// The `op` name of this relation.
    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(r, _)| *r == self)
            .map_or("node", |(_, name)| name)
    }
}

/// `editor.SyntaxQuery`: one question about the active buffer's syntax tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxQuery {
    /// One of the names in [`SyntaxRelation::ALL`].
    pub op: String,
    /// UTF-8 byte offset where the query range starts.
    pub start_byte: i64,
    /// UTF-8 byte offset where the query range ends, or `-1` for an empty range at
    /// `start_byte`.
    #[serde(default = "minus_one")]
    pub end_byte: i64,
    /// Revision the offsets refer to, or `0` for the revision the run was pinned to. A
    /// different revision answers [`SyntaxQueryStatus::Stale`].
    #[serde(default)]
    pub revision: i64,
    /// Only list nodes of these kinds, such as `"function_item"`. Empty lists every kind.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Skip anonymous nodes such as punctuation and keywords.
    #[serde(default = "yes")]
    pub named_only: bool,
    /// Most nodes to list, `0` for [`DEFAULT_SYNTAX_QUERY_NODES`]. Clamped to
    /// [`MAX_SYNTAX_QUERY_NODES`].
    #[serde(default)]
    pub limit: i64,
    /// For `descendants`, how many levels below the anchor to walk; `0` walks them all.
    #[serde(default)]
    pub max_depth: i64,
    /// Carry each node's source text, cut to [`MAX_SYNTAX_NODE_TEXT_BYTES`].
    #[serde(default)]
    pub with_text: bool,
}

fn minus_one() -> i64 {
    -1
}

fn yes() -> bool {
    true
}

impl Default for SyntaxQuery {
    fn default() -> Self {
        Self {
            op: "node".to_owned(),
            start_byte: 0,
            end_byte: -1,
            revision: 0,
            kinds: Vec::new(),
            named_only: true,
            limit: 0,
            max_depth: 0,
            with_text: false,
        }
    }
}

/// A [`SyntaxQuery`] that passed [`SyntaxQuery::check`]: a known relation, an ordered
/// range inside the buffer, and bounded filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedSyntaxQuery {
    pub relation: SyntaxRelation,
    pub start: usize,
    pub end: usize,
    pub kinds: Vec<String>,
    pub named_only: bool,
    /// 1 to [`MAX_SYNTAX_QUERY_NODES`].
    pub limit: usize,
    /// `None` walks every level.
    pub max_depth: Option<usize>,
    /// `0` when the query did not ask for text.
    pub text_bytes: usize,
}

impl SyntaxQuery {
    /// Parse a query sent by a plugin. Oversized or malformed JSON is an error message.
    pub fn from_json(json: &str) -> Result<Self, String> {
        if json.len() > MAX_SYNTAX_QUERY_BYTES {
            return Err(format!(
                "syntax query is {} bytes; the limit is {MAX_SYNTAX_QUERY_BYTES}",
                json.len()
            ));
        }
        serde_json::from_str(json).map_err(|e| format!("malformed syntax query: {e}"))
    }

    /// Validate against a buffer of `len_bytes` bytes. Offsets past the end are refused
    /// rather than clamped, so a plugin never acts on a node it did not ask about.
    pub fn check(&self, len_bytes: usize) -> Result<CheckedSyntaxQuery, String> {
        let relation = SyntaxRelation::parse(&self.op).ok_or_else(|| {
            let names: Vec<&str> = SyntaxRelation::ALL.iter().map(|(_, n)| *n).collect();
            format!(
                "unknown op {:?}; expected one of {}",
                self.op,
                names.join(", ")
            )
        })?;
        let start = usize::try_from(self.start_byte)
            .map_err(|_| format!("start_byte {} is negative", self.start_byte))?;
        let end = if self.end_byte == -1 {
            start
        } else {
            usize::try_from(self.end_byte)
                .map_err(|_| format!("end_byte {} is negative", self.end_byte))?
        };
        if end < start {
            return Err(format!("end_byte {end} is before start_byte {start}"));
        }
        if end > len_bytes {
            return Err(format!(
                "end_byte {end} is past the buffer end ({len_bytes})"
            ));
        }
        if self.kinds.len() > MAX_SYNTAX_QUERY_KINDS {
            return Err(format!(
                "{} kinds; the limit is {MAX_SYNTAX_QUERY_KINDS}",
                self.kinds.len()
            ));
        }
        if let Some(kind) = self
            .kinds
            .iter()
            .find(|k| k.is_empty() || k.len() > MAX_SYNTAX_KIND_BYTES)
        {
            return Err(format!(
                "kind {kind:?} must be 1 to {MAX_SYNTAX_KIND_BYTES} bytes"
            ));
        }
        if self.limit < 0 {
            return Err(format!("limit {} is negative", self.limit));
        }
        if self.max_depth < 0 {
            return Err(format!("max_depth {} is negative", self.max_depth));
        }
        let limit = match usize::try_from(self.limit).unwrap_or(usize::MAX) {
            0 => DEFAULT_SYNTAX_QUERY_NODES,
            n => n.min(MAX_SYNTAX_QUERY_NODES),
        };
        let max_depth = match usize::try_from(self.max_depth).unwrap_or(usize::MAX) {
            0 => None,
            n => Some(n),
        };
        Ok(CheckedSyntaxQuery {
            relation,
            start,
            end,
            kinds: self.kinds.clone(),
            named_only: self.named_only,
            limit,
            max_depth,
            text_bytes: if self.with_text {
                MAX_SYNTAX_NODE_TEXT_BYTES
            } else {
                0
            },
        })
    }
}

/// How a query was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxQueryStatus {
    /// Answered from a tree at the run's revision. `nodes` may still be empty.
    Ok,
    /// The active buffer has no Tree-sitter grammar (Markdown, Morrow, plain text), or
    /// the plugin run has no active buffer.
    NoTree,
    /// The tree or the query's `revision` does not match the text the run was pinned
    /// to. Ask again on the next run.
    Stale,
    /// The query was malformed or out of range; `error` says why.
    Invalid,
    /// The run already made [`MAX_SYNTAX_QUERIES_PER_RUN`] queries.
    Budget,
}

impl SyntaxQueryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoTree => "no_tree",
            Self::Stale => "stale",
            Self::Invalid => "invalid",
            Self::Budget => "budget",
        }
    }
}

/// `editor.SyntaxNode`: one node of the syntax tree. Offsets are UTF-8 bytes into the
/// active buffer; lines and columns are zero-based, columns in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SyntaxNodeInfo {
    /// Grammar node kind, such as `"function_item"` or `"identifier"`.
    pub kind: String,
    /// Named nodes are grammar rules; anonymous ones are literal tokens such as `"("`.
    pub named: bool,
    /// Field name in the parent, such as `"name"` or `"body"`, or `""`.
    pub field: String,
    pub start_byte: i64,
    pub end_byte: i64,
    pub start_line: i64,
    pub start_col: i64,
    pub end_line: i64,
    pub end_col: i64,
    /// Distance from the root, which has depth `0`.
    pub depth: i64,
    /// Position among the parent's children, counting only named children when the
    /// query set `named_only`; `-1` for the root or when it was too costly to count.
    pub index: i64,
    /// Children, counted like `index`.
    pub child_count: i64,
    /// The node is or contains a syntax error.
    pub has_error: bool,
    /// Source text when the query set `with_text`, otherwise `""`.
    pub text: String,
    /// `text` was cut to [`MAX_SYNTAX_NODE_TEXT_BYTES`].
    pub text_truncated: bool,
}

/// `editor.SyntaxQueryResult`: the answer to one [`SyntaxQuery`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxQueryResult {
    /// One of [`SyntaxQueryStatus::as_str`].
    pub status: String,
    /// Why the query was not answered, or `""`.
    pub error: String,
    pub buffer_id: i64,
    /// Revision of the text the answer describes.
    pub revision: i64,
    /// Language of the buffer's grammar, such as `"rust"`, or `""` without one.
    pub language: String,
    /// The smallest node covering the query range, when there is a tree.
    pub anchor: Option<SyntaxNodeInfo>,
    /// The nodes the relation lists, at most the query's limit.
    pub nodes: Vec<SyntaxNodeInfo>,
    /// More nodes matched than were listed, or the visit budget ran out.
    pub truncated: bool,
}

impl SyntaxQueryResult {
    /// An answer without nodes.
    pub fn empty(status: SyntaxQueryStatus, buffer_id: i64, revision: i64) -> Self {
        Self {
            status: status.as_str().to_owned(),
            error: String::new(),
            buffer_id,
            revision,
            language: String::new(),
            anchor: None,
            nodes: Vec::new(),
            truncated: false,
        }
    }

    /// A refusal with a reason.
    pub fn refused(
        status: SyntaxQueryStatus,
        buffer_id: i64,
        revision: i64,
        error: impl Into<String>,
    ) -> Self {
        Self {
            error: error.into(),
            ..Self::empty(status, buffer_id, revision)
        }
    }

    /// Whether the answer came from a current tree.
    pub fn is_ok(&self) -> bool {
        self.status == SyntaxQueryStatus::Ok.as_str()
    }

    /// Serialize for the extern.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_op_round_trips() {
        for (relation, name) in SyntaxRelation::ALL {
            assert_eq!(SyntaxRelation::parse(name), Some(relation));
            assert_eq!(relation.name(), name);
        }
        assert_eq!(SyntaxRelation::parse("cousins"), None);
    }

    #[test]
    fn missing_fields_take_their_defaults() {
        let q = SyntaxQuery::from_json(r#"{"op":"children","start_byte":4}"#).unwrap();
        assert_eq!(
            q,
            SyntaxQuery {
                op: "children".into(),
                start_byte: 4,
                ..SyntaxQuery::default()
            }
        );
        let checked = q.check(10).unwrap();
        assert_eq!((checked.start, checked.end), (4, 4));
        assert_eq!(checked.limit, DEFAULT_SYNTAX_QUERY_NODES);
        assert!(checked.named_only);
        assert_eq!(checked.max_depth, None);
        assert_eq!(checked.text_bytes, 0);
    }

    #[test]
    fn check_refuses_bad_ranges_and_filters_and_clamps_limits() {
        let q = |f: fn(&mut SyntaxQuery)| {
            let mut q = SyntaxQuery::default();
            f(&mut q);
            q.check(10)
        };
        assert!(q(|q| q.op = "cousins".into()).is_err());
        assert!(q(|q| q.start_byte = -1).is_err());
        assert!(q(|q| q.end_byte = -2).is_err());
        assert!(
            q(|q| {
                q.start_byte = 5;
                q.end_byte = 4;
            })
            .is_err()
        );
        assert!(q(|q| q.end_byte = 11).is_err());
        assert!(q(|q| q.start_byte = 11).is_err());
        assert!(q(|q| q.kinds = vec![String::new()]).is_err());
        assert!(q(|q| q.kinds = vec!["x".repeat(65)]).is_err());
        assert!(q(|q| q.kinds = vec!["x".into(); 17]).is_err());
        assert!(q(|q| q.limit = -1).is_err());
        assert!(q(|q| q.max_depth = -1).is_err());
        assert_eq!(
            q(|q| q.limit = 9_999).unwrap().limit,
            MAX_SYNTAX_QUERY_NODES
        );
        assert_eq!(q(|q| q.max_depth = 2).unwrap().max_depth, Some(2));
        assert_eq!(
            q(|q| q.with_text = true).unwrap().text_bytes,
            MAX_SYNTAX_NODE_TEXT_BYTES
        );
        assert_eq!(q(|q| q.end_byte = 10).unwrap().end, 10);
    }

    #[test]
    fn oversized_or_malformed_json_is_refused() {
        assert!(SyntaxQuery::from_json("{").is_err());
        assert!(SyntaxQuery::from_json(r#"{"start_byte":1}"#).is_err());
        let huge = format!(
            r#"{{"op":"node","start_byte":0,"kinds":["{}"]}}"#,
            "k".repeat(MAX_SYNTAX_QUERY_BYTES)
        );
        assert!(SyntaxQuery::from_json(&huge).unwrap_err().contains("limit"));
    }

    #[test]
    fn results_always_serialize_every_field() {
        let json = SyntaxQueryResult::empty(SyntaxQueryStatus::NoTree, 3, 7).to_json();
        for field in [
            "\"status\":\"no_tree\"",
            "\"error\":\"\"",
            "\"buffer_id\":3",
            "\"revision\":7",
            "\"language\":\"\"",
            "\"anchor\":null",
            "\"nodes\":[]",
            "\"truncated\":false",
        ] {
            assert!(json.contains(field), "{field} in {json}");
        }
        let node = serde_json::to_string(&SyntaxNodeInfo::default()).unwrap();
        for field in [
            "kind",
            "named",
            "field",
            "start_byte",
            "end_byte",
            "start_line",
            "start_col",
            "end_line",
            "end_col",
            "depth",
            "index",
            "child_count",
            "has_error",
            "text",
            "text_truncated",
        ] {
            assert!(node.contains(&format!("\"{field}\":")), "{field} in {node}");
        }
    }
}
