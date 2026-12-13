//! `editor.syntax_query` end to end through a real Morrow plugin and the broker: the
//! capability it asks for, query validation, the per-run budget, revision checks, and
//! the bounds the broker enforces on whatever the provider answers.

mod common;

use std::sync::{Arc, Mutex};

use common::supervisor;
use zeile_plugin_host::{HostSnapshot, PluginStatus, QueuedWrite};
use zeile_protocol::{
    Action, CapabilityKind, CheckedSyntaxQuery, MAX_SYNTAX_QUERIES_PER_RUN, PluginEvent,
    SyntaxNodeInfo, SyntaxQueryResult, SyntaxQueryStatus, SyntaxRelation,
};

const PLUGIN: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

fn report(s: String) -> Bool uses [editor.set_status] { editor.set_status(s) }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.syntax_query, editor.set_status, editor.set_selections, editor.buffer_id,
] {
    let editor.Event::Action(a) = ev else { return state }
    if a.name == "raw" {
        let _ = report(editor.syntax_query(a.text_arg))
    } else if a.name == "many" {
        let mut last = ""
        for i in 0..a.int_arg {
            let r: Result<editor.SyntaxQueryResult, String> = editor.syntax(editor.SyntaxQuery(start_byte: i))
            last = match r { Ok(res) => res.status, Err(e) => "decode: " + e }
        }
        let _ = report(last)
    } else if a.name == "grow" {
        let q = editor.SyntaxQuery(op: "enclosing", start_byte: 4, end_byte: 7)
        match editor.syntax_node(q) {
            Ok(Some(node)) => {
                let _ = editor.set_selections(editor.SelectionChange(
                    buffer_id: editor.buffer_id(),
                    ranges: [editor.node_selection(node)],
                ).to_json())
                let _ = report(node.kind + " " + node.field + " " + node.depth.to_string())
            },
            Ok(None) => { let _ = report("none") },
            Err(e) => { let _ = report("error " + e) },
        }
    }
    state
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.syntax_query] {
    let status = match editor.syntax(editor.SyntaxQuery(start_byte: 0)) {
        Ok(r) => r.status,
        Err(e) => e,
    }
    editor.PluginView(title: "Syntax " + status)
}
"#;

fn node(kind: &str, start: i64, end: i64) -> SyntaxNodeInfo {
    SyntaxNodeInfo {
        kind: kind.to_owned(),
        named: true,
        field: "value".to_owned(),
        start_byte: start,
        end_byte: end,
        depth: 2,
        index: 0,
        ..SyntaxNodeInfo::default()
    }
}

/// A snapshot whose reader records every checked query and answers `nodes` copies of a
/// node, so tests see exactly what reached the provider.
fn snap(nodes: usize, seen: &Arc<Mutex<Vec<CheckedSyntaxQuery>>>) -> HostSnapshot {
    let mut snap = HostSnapshot::from_lines(["let x = a + b;", "x"]);
    snap.buffer_id = 3;
    snap.buffer_revision = 9;
    let seen = Arc::clone(seen);
    snap.syntax_reader = Some(Arc::new(move |q: &CheckedSyntaxQuery| {
        seen.lock().unwrap().push(q.clone());
        SyntaxQueryResult {
            language: "rust".to_owned(),
            anchor: Some(node("identifier", 4, 5)),
            nodes: vec![node("binary_expression", 4, 9); nodes],
            ..SyntaxQueryResult::empty(SyntaxQueryStatus::Ok, 3, 9)
        }
    }));
    snap
}

fn approved() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("syn", PLUGIN).unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("a new plugin asks for approval: {status:?}");
    };
    assert!(caps.reaches("editor.syntax_query"));
    assert!(caps.has(CapabilityKind::ReadBuffer));
    assert!(!CapabilityKind::ReadBuffer.is_write());
    assert!(caps.unknown.is_empty());
    assert!(
        caps.describe()
            .iter()
            .any(|line| line.contains("read the syntax tree of the open file")),
        "{:?}",
        caps.describe()
    );
    sup.approve_plugin("syn").unwrap();
    sup
}

fn act(name: &str, int_arg: i64, text: &str) -> PluginEvent {
    PluginEvent::Action(Action {
        name: name.to_owned(),
        int_arg,
        text_arg: text.to_owned(),
    })
}

fn status_of(writes: &[QueuedWrite]) -> String {
    writes
        .iter()
        .find_map(|w| match w {
            QueuedWrite::SetStatus { message } => Some(message.clone()),
            _ => None,
        })
        .expect("a status write")
}

fn answer(
    sup: &mut zeile_plugin_host::PluginSupervisor,
    snap: &HostSnapshot,
    json: &str,
) -> SyntaxQueryResult {
    let result = sup.dispatch_event("syn", act("raw", 0, json), snap);
    assert_eq!(result.error, None);
    serde_json::from_str(&status_of(&result.writes)).unwrap()
}

#[test]
fn the_broker_checks_queries_before_the_provider_sees_them() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut sup = approved();
    let snap = snap(1, &seen);

    let ok = answer(
        &mut sup,
        &snap,
        r#"{"op":"ancestors","start_byte":4,"end_byte":5,"kinds":["block"],"limit":999,"with_text":true}"#,
    );
    assert!(ok.is_ok(), "{ok:?}");
    assert_eq!((ok.buffer_id, ok.revision), (3, 9));
    let checked = seen.lock().unwrap().pop().unwrap();
    assert_eq!(checked.relation, SyntaxRelation::Ancestors);
    assert_eq!((checked.start, checked.end), (4, 5));
    assert_eq!(checked.kinds, ["block"]);
    assert_eq!(checked.limit, 256);
    assert!(checked.text_bytes > 0);

    for (json, status) in [
        ("{", "invalid"),
        (r#"{"op":"cousins","start_byte":0}"#, "invalid"),
        (r#"{"op":"node","start_byte":-1}"#, "invalid"),
        (r#"{"op":"node","start_byte":5,"end_byte":2}"#, "invalid"),
        (r#"{"op":"node","start_byte":0,"revision":8}"#, "stale"),
    ] {
        let refused = answer(&mut sup, &snap, json);
        assert_eq!(refused.status, status, "{json}");
        assert!(!refused.error.is_empty(), "{json}");
        assert!(refused.nodes.is_empty() && refused.anchor.is_none());
    }
    // None of the refused queries reached the provider.
    assert!(seen.lock().unwrap().is_empty());
    // The run's own revision is accepted explicitly too.
    let pinned = answer(
        &mut sup,
        &snap,
        r#"{"op":"node","start_byte":0,"revision":9}"#,
    );
    assert!(pinned.is_ok());
}

#[test]
fn a_run_may_make_a_bounded_number_of_queries() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut sup = approved();
    let snap = snap(1, &seen);
    let max = i64::try_from(MAX_SYNTAX_QUERIES_PER_RUN).unwrap();
    let within = sup.dispatch_event("syn", act("many", max, ""), &snap);
    assert_eq!(status_of(&within.writes), "ok");
    let past = sup.dispatch_event("syn", act("many", max + 1, ""), &snap);
    assert_eq!(status_of(&past.writes), "budget");
    // The budget is per run: the next run starts fresh.
    let again = sup.dispatch_event("syn", act("many", 1, ""), &snap);
    assert_eq!(status_of(&again.writes), "ok");
    assert_eq!(
        seen.lock().unwrap().len(),
        MAX_SYNTAX_QUERIES_PER_RUN * 2 + 1
    );
}

#[test]
fn the_broker_caps_what_a_provider_answers_at_the_query_limit() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut sup = approved();
    let snap = snap(500, &seen);
    let capped = answer(
        &mut sup,
        &snap,
        r#"{"op":"descendants","start_byte":0,"limit":3}"#,
    );
    assert_eq!(capped.nodes.len(), 3);
    assert!(capped.truncated);
}

#[test]
fn typed_helpers_grow_a_selection_from_the_answer() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut sup = approved();
    let snap = snap(2, &seen);
    let result = sup.dispatch_event("syn", act("grow", 0, ""), &snap);
    assert_eq!(result.error, None);
    assert!(result.rejected.is_empty(), "{:?}", result.rejected);
    assert_eq!(status_of(&result.writes), "binary_expression value 2");
    let QueuedWrite::SetSelections(change) = &result.writes[0] else {
        panic!("{:?}", result.writes);
    };
    assert_eq!(change.buffer_id, 3);
    assert_eq!((change.ranges[0].anchor, change.ranges[0].head), (4, 9));
    // `syntax_node` asks for one node.
    let checked = seen.lock().unwrap().pop().unwrap();
    assert_eq!(checked.relation, SyntaxRelation::Enclosing);
    assert_eq!((checked.start, checked.end, checked.limit), (4, 7, 1));
}

#[test]
fn snapshots_without_a_tree_answer_no_tree_and_views_may_query() {
    let mut sup = approved();
    let mut bare = HostSnapshot::from_lines(["# notes"]);
    bare.buffer_id = 5;
    bare.buffer_revision = 2;
    let none = answer(&mut sup, &bare, r#"{"op":"node","start_byte":0}"#);
    assert_eq!(none.status, "no_tree");
    assert_eq!((none.buffer_id, none.revision), (5, 2));
    let grow = sup.dispatch_event("syn", act("grow", 0, ""), &bare);
    assert_eq!(status_of(&grow.writes), "error no_tree");

    // `view` is read-only, and a syntax query is a read.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let view = sup.refresh_view("syn", &snap(1, &seen)).unwrap();
    assert_eq!(view.title, "Syntax ok");
}
