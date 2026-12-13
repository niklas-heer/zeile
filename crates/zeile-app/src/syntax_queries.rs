//! `editor.syntax_query` for live plugin runs: answer typed structural queries from the
//! syntax worker's latest tree.
//!
//! The reader is lazy. A snapshot that never queries costs one `Arc` clone; the first
//! query of a run pins the tree in a `OnceLock`, so every later query of that run sees
//! the same tree. A tree whose revision differs from the text the run was pinned to is
//! never consulted: the plugin gets `stale` and asks again on its next run. Nothing here
//! parses, and nothing runs per frame.

use std::sync::{Arc, OnceLock};

use zeile_core::{BufferId, Revision};
use zeile_plugin_host::{HostSnapshot, SyntaxReader};
use zeile_protocol::{
    CheckedSyntaxQuery, MAX_SYNTAX_QUERY_VISITS, SyntaxNodeInfo, SyntaxQueryResult,
    SyntaxQueryStatus, SyntaxRelation,
};
use zeile_services::{SyntaxNodeFacts, SyntaxSelect, SyntaxTreeSnapshot, SyntaxTrees, SyntaxWalk};

use crate::controller::Controller;

impl Controller {
    /// Let this plugin run query the active buffer's syntax tree. Only the source buffer
    /// the snapshot describes is reachable; buffers without a grammar answer `no_tree`.
    pub(crate) fn fill_syntax_snapshot(&self, snap: &mut HostSnapshot) {
        let Some(id) = self.source else {
            return;
        };
        let Some(doc) = self.text_doc(id) else {
            return;
        };
        snap.syntax_reader = Some(syntax_reader(self.hub.syntax_trees(), id, doc.revision()));
    }
}

/// A reader over `buffer`'s tree in `trees` that only answers at `revision`.
pub(crate) fn syntax_reader(
    trees: SyntaxTrees,
    buffer: BufferId,
    revision: Revision,
) -> SyntaxReader {
    let pinned: OnceLock<Option<SyntaxTreeSnapshot>> = OnceLock::new();
    let buffer_id = i64::try_from(buffer.0).unwrap_or(i64::MAX);
    let run_revision = i64::try_from(revision.0).unwrap_or(i64::MAX);
    Arc::new(move |query: &CheckedSyntaxQuery| {
        let Some(tree) = pinned.get_or_init(|| trees.get(buffer)) else {
            return SyntaxQueryResult::empty(SyntaxQueryStatus::NoTree, buffer_id, run_revision);
        };
        if tree.revision() != revision {
            return SyntaxQueryResult::refused(
                SyntaxQueryStatus::Stale,
                buffer_id,
                run_revision,
                format!(
                    "the syntax tree is at revision {}, the buffer at {}; ask again",
                    tree.revision().0,
                    revision.0
                ),
            );
        }
        let selection = tree.select(&select_of(query));
        SyntaxQueryResult {
            language: tree.language().name().to_owned(),
            anchor: selection.anchor.map(node_info),
            nodes: selection.nodes.into_iter().map(node_info).collect(),
            truncated: selection.truncated,
            ..SyntaxQueryResult::empty(SyntaxQueryStatus::Ok, buffer_id, run_revision)
        }
    })
}

fn select_of(query: &CheckedSyntaxQuery) -> SyntaxSelect {
    SyntaxSelect {
        walk: match query.relation {
            SyntaxRelation::Node => SyntaxWalk::Node,
            SyntaxRelation::Enclosing => SyntaxWalk::Enclosing,
            SyntaxRelation::Parent => SyntaxWalk::Parent,
            SyntaxRelation::Ancestors => SyntaxWalk::Ancestors,
            SyntaxRelation::Children => SyntaxWalk::Children,
            SyntaxRelation::Descendants => SyntaxWalk::Descendants,
            SyntaxRelation::Siblings => SyntaxWalk::Siblings,
            SyntaxRelation::NextSibling => SyntaxWalk::NextSibling,
            SyntaxRelation::PrevSibling => SyntaxWalk::PrevSibling,
        },
        start: query.start,
        end: query.end,
        kinds: query.kinds.clone(),
        named_only: query.named_only,
        limit: query.limit,
        max_depth: query.max_depth,
        text_bytes: query.text_bytes,
        max_visits: MAX_SYNTAX_QUERY_VISITS,
    }
}

fn int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn node_info(facts: SyntaxNodeFacts) -> SyntaxNodeInfo {
    SyntaxNodeInfo {
        kind: facts.kind,
        named: facts.named,
        field: facts.field.unwrap_or_default().to_owned(),
        start_byte: int(facts.start_byte),
        end_byte: int(facts.end_byte),
        start_line: int(facts.start_line),
        start_col: int(facts.start_col),
        end_line: int(facts.end_line),
        end_col: int(facts.end_col),
        depth: int(facts.depth),
        index: facts.index.map_or(-1, int),
        child_count: int(facts.child_count),
        has_error: facts.has_error,
        text: facts.text,
        text_truncated: facts.text_truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_core::{DocumentText, LanguageId};
    use zeile_protocol::SyntaxQuery;
    use zeile_services::SyntaxEngine;

    const SOURCE: &str = "fn main() {\n    let total = add(1, 2);\n}\n";

    fn trees_at(revision: Revision) -> SyntaxTrees {
        let mut engine = SyntaxEngine::new();
        let doc = DocumentText::from_bytes(SOURCE.as_bytes()).unwrap();
        engine.parse(BufferId(7), LanguageId::Rust, revision, &doc);
        let trees = SyntaxTrees::default();
        trees.publish(engine.tree_snapshot(BufferId(7), &doc).unwrap());
        trees
    }

    fn ask(reader: &SyntaxReader, json: &str) -> SyntaxQueryResult {
        let query = SyntaxQuery::from_json(json)
            .unwrap()
            .check(SOURCE.len())
            .unwrap();
        reader(&query)
    }

    #[test]
    fn a_current_tree_answers_typed_nodes_for_the_pinned_buffer() {
        let reader = syntax_reader(trees_at(Revision(4)), BufferId(7), Revision(4));
        let at = SOURCE.find("1, 2").unwrap();
        let result = ask(
            &reader,
            &format!(r#"{{"op":"siblings","start_byte":{at},"with_text":true}}"#),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!((result.buffer_id, result.revision), (7, 4));
        assert_eq!(result.language, "rust");
        let texts: Vec<&str> = result.nodes.iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, ["1", "2"]);
        assert_eq!(result.nodes[1].index, 1);
        assert_eq!(result.nodes[0].start_line, 1);

        let call = ask(
            &reader,
            &format!(r#"{{"op":"node","start_byte":{at},"kinds":["call_expression"]}}"#),
        );
        assert_eq!(call.nodes[0].kind, "call_expression");
        assert_eq!(call.nodes[0].field, "value");

        let root = ask(
            &reader,
            &format!(r#"{{"op":"ancestors","start_byte":{at}}}"#),
        );
        let last = root.nodes.last().unwrap();
        assert_eq!(
            (last.kind.as_str(), last.index, last.depth),
            ("source_file", -1, 0)
        );
        // The answer parses in Morrow as `editor.SyntaxQueryResult`: every field is there.
        let json = root.to_json();
        assert!(json.contains("\"anchor\":{") && json.contains("\"text_truncated\":false"));
    }

    #[test]
    fn a_tree_from_another_revision_or_buffer_is_never_used() {
        let stale = syntax_reader(trees_at(Revision(3)), BufferId(7), Revision(4));
        let result = ask(&stale, r#"{"op":"node","start_byte":0}"#);
        assert_eq!(result.status, "stale");
        assert!(result.nodes.is_empty() && result.anchor.is_none());

        let other = syntax_reader(trees_at(Revision(4)), BufferId(8), Revision(4));
        assert_eq!(
            ask(&other, r#"{"op":"node","start_byte":0}"#).status,
            "no_tree"
        );
    }

    #[test]
    fn the_first_query_pins_the_tree_for_the_rest_of_the_run() {
        let trees = trees_at(Revision(4));
        let reader = syntax_reader(trees.clone(), BufferId(7), Revision(4));
        assert!(ask(&reader, r#"{"op":"node","start_byte":0}"#).is_ok());
        // The worker moving on (or the buffer closing) does not change this run's view.
        trees.remove(BufferId(7));
        assert!(ask(&reader, r#"{"op":"node","start_byte":0}"#).is_ok());
        // A run that starts afterwards sees no tree.
        let later = syntax_reader(trees, BufferId(7), Revision(4));
        assert_eq!(
            ask(&later, r#"{"op":"node","start_byte":0}"#).status,
            "no_tree"
        );
    }
}
