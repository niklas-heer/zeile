//! `editor.syntax_query` across the real interface: an appended, read-only extern whose
//! Rust payloads decode as the Morrow records, typed helpers, and the bundled example.

use std::collections::BTreeSet;

use morrow::{Limits, export_reaches, run_tests};
use zeile_protocol::{
    CapabilityKind, CapabilitySummary, EDITOR_EXTERNS, EDITOR_INTERFACE_MR, SyntaxNodeInfo,
    SyntaxQuery, SyntaxQueryResult, SyntaxQueryStatus, compile_module, compile_plugin,
};

fn declared() -> Vec<&'static str> {
    EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect()
}

#[test]
fn syntax_query_is_an_appended_read_buffer_extern() {
    // ABI v1 stays backward-compatible: it comes after every extern that was there
    // before, including `emit_signal`.
    let declared = declared();
    let at = declared.iter().position(|n| *n == "syntax_query").unwrap();
    let signal = declared.iter().position(|n| *n == "emit_signal").unwrap();
    assert!(at > signal, "{declared:?}");
    assert!(declared[..at].contains(&"storage_remove"));
    let signature: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter(|l| l.starts_with("pub extern fn syntax_query"))
        .collect();
    assert_eq!(
        signature,
        ["pub extern fn syntax_query(query_json: String) -> String"]
    );

    let cap = EDITOR_EXTERNS
        .iter()
        .find(|c| c.name == "editor.syntax_query")
        .unwrap();
    assert_eq!(cap.kind, CapabilityKind::ReadBuffer);
    assert!(!cap.kind.is_write());
    // The table follows declaration order, so the new row sits after the signal row.
    let row = |name: &str| EDITOR_EXTERNS.iter().position(|c| c.name == name).unwrap();
    assert!(row("editor.syntax_query") > row("editor.emit_signal"));
}

/// A plugin whose tests decode `json` (a Rust answer) through the typed helpers.
fn decoding_plugin(json: &str) -> String {
    format!(
        r##"
import editor

pub fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView() }}

test "rust answers decode as editor records" {{
    mock editor.syntax_query = |q| r#"{json}"#
    let r = editor.syntax(editor.SyntaxQuery(op: "siblings", start_byte: 4)).unwrap_or(
        editor.SyntaxQueryResult(status: "decode failed", error: "", buffer_id: 0, revision: 0,
            language: "", anchor: None, nodes: [], truncated: false))
    assert_eq(r.status, "ok")
    assert_eq(r.language, "rust")
    assert_eq(r.nodes.len(), 2)
    assert_eq(r.nodes[1].kind, "integer_literal")
    assert_eq(r.nodes[1].index, 1)
    assert_eq(r.anchor.map(|a| a.field), Some("value"))
    let first = editor.syntax_node(editor.SyntaxQuery(start_byte: 0))
    assert_eq(first.map(|n| n.map(|x| editor.node_selection(x))), Ok(Some(editor.forward(4, 5))))
}}

test "refusals become errors with their reason" {{
    mock editor.syntax_query = |q| r#"{refused}"#
    assert_eq(editor.syntax_nodes(editor.SyntaxQuery(start_byte: 0)), Err("stale: tree at 6"))
}}

test "queries encode every field the host reads" {{
    mock editor.syntax_query = |q| {{
        assert(q.contains("\"op\":\"children\""))
        assert(q.contains("\"end_byte\":-1"))
        assert(q.contains("\"named_only\":true"))
        assert(q.contains("\"kinds\":[\"block\"]"))
        r#"{json}"#
    }}
    let _ = editor.syntax(editor.SyntaxQuery(op: "children", start_byte: 2, kinds: ["block"]))
}}
"##,
        refused = SyntaxQueryResult::refused(SyntaxQueryStatus::Stale, 3, 7, "tree at 6").to_json(),
    )
}

#[test]
fn rust_payloads_decode_as_morrow_records_and_morrow_queries_decode_in_rust() {
    let node = |kind: &str, index: i64, start: i64, end: i64| SyntaxNodeInfo {
        kind: kind.to_owned(),
        named: true,
        field: "value".to_owned(),
        start_byte: start,
        end_byte: end,
        index,
        ..SyntaxNodeInfo::default()
    };
    let result = SyntaxQueryResult {
        language: "rust".to_owned(),
        anchor: Some(node("integer_literal", 0, 4, 5)),
        nodes: vec![
            node("integer_literal", 0, 4, 5),
            node("integer_literal", 1, 7, 8),
        ],
        ..SyntaxQueryResult::empty(SyntaxQueryStatus::Ok, 3, 7)
    };
    let source = decoding_plugin(&result.to_json());
    let module = compile_module(&source, true).unwrap();
    let report = run_tests(&module.program, Limits::default());
    assert!(report.passed == 3 && report.failed == 0, "{report:?}");

    // What `SyntaxQuery(...).to_json()` produces in Morrow parses with the Rust defaults.
    let from_morrow = SyntaxQuery::from_json(
        r#"{"op":"children","start_byte":2,"end_byte":-1,"revision":0,"kinds":["block"],"named_only":true,"limit":0,"max_depth":0,"with_text":false}"#,
    )
    .unwrap();
    assert_eq!(from_morrow.kinds, ["block"]);
    assert_eq!(from_morrow.check(10).unwrap().end, 2);
}

#[test]
fn the_guide_example_compiles_and_reaches_what_it_says() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/syntax-queries.md");
    let guide = std::fs::read_to_string(&path).unwrap();
    let block = guide
        .split("```morrow\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("a Morrow example");
    let plugin = compile_plugin(block, false).unwrap();
    assert_eq!(plugin.extensions.commands.len(), 1);
    let module = compile_module(block, false).unwrap();
    let reaches: BTreeSet<String> = export_reaches(&module.program, "update")
        .unwrap()
        .into_iter()
        .collect();
    assert!(reaches.contains("editor.syntax_query"), "{reaches:?}");
}

#[test]
fn the_syntax_select_example_is_read_only_where_it_must_be_and_passes_its_tests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/syntax_select/src/syntax_select.mr");
    let source = std::fs::read_to_string(&path).unwrap();
    let module = compile_module(&source, true).unwrap();
    for export in ["init", "view", "extensions"] {
        let reaches = export_reaches(&module.program, export).unwrap();
        assert!(reaches.is_empty(), "{export} reaches {reaches:?}");
    }
    let update: BTreeSet<String> = export_reaches(&module.program, "update")
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(
        update,
        BTreeSet::from(
            [
                "editor.selections_json",
                "editor.set_selections",
                "editor.set_status",
                "editor.syntax_query",
            ]
            .map(String::from)
        )
    );
    let caps = CapabilitySummary::from_reaches(&update);
    assert_eq!(
        caps.kinds,
        BTreeSet::from([CapabilityKind::ReadBuffer, CapabilityKind::Navigate])
    );
    let report = run_tests(&module.program, Limits::default());
    assert!(report.passed >= 6 && report.failed == 0, "{report:?}");

    let plugin = compile_plugin(&source, false).unwrap();
    assert_eq!(plugin.extensions.commands.len(), 5);
    assert!(plugin.extensions.commands.contains_key("node.grow"));
}
