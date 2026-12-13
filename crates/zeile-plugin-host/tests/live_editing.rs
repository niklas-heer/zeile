//! Live-editing externs: selections, cursor, workspace layout, edit batches, and panes,
//! end to end through a real Morrow plugin, the broker, and the capability lockfile.

mod common;

use common::{snapshot, supervisor};
use zeile_plugin_host::bridge::{
    EditBatch, OpenBufferInfo, PaneInfo, SelectionChange, SelectionInfo, SelectionSpec,
    SelectionsInfo, TextEdit, WorkspaceLayout,
};
use zeile_plugin_host::{HostSnapshot, PluginStatus, PolicyViolation, QueuedWrite};
use zeile_protocol::{Action, CapabilityKind, PluginEvent};

/// A custom editing command plugin: wraps every selection in parentheses, adds a cursor,
/// and drives the pane layout, all from typed records.
const LIVE: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

fn wrap() -> Bool {
    let parsed: Result<editor.SelectionsInfo, String> = editor.selections_json().parse_json()
    match parsed {
        Ok(info) => {
            let mut edits: List<editor.TextEdit> = []
            let mut after: List<editor.SelectionSpec> = []
            let mut shift = 0
            for r in info.ranges {
                edits.push(editor.TextEdit(start_byte: r.start, end_byte: r.start, insert: "("))
                edits.push(editor.TextEdit(start_byte: r.end, end_byte: r.end, insert: ")"))
                after.push(editor.SelectionSpec(anchor: r.start + shift, head: r.end + shift + 2))
                shift = shift + 2
            }
            editor.apply_edits(editor.EditBatch(
                buffer_id: info.buffer_id,
                revision: info.revision,
                edits: edits,
                selections: after,
                primary: info.primary,
            ).to_json())
        },
        Err(_) => false,
    }
}

fn add_cursor() -> Bool {
    let here = editor.cursor_byte()
    let change = editor.SelectionChange(
        buffer_id: editor.buffer_id(),
        ranges: [editor.SelectionSpec(anchor: here, head: here), editor.SelectionSpec(anchor: 0, head: 3)],
        primary: 1,
    )
    editor.set_selections(change.to_json())
}

fn layout() -> Bool {
    let parsed: Result<editor.WorkspaceLayout, String> = editor.workspace_json().parse_json()
    match parsed {
        Ok(ws) => {
            let mut ok = editor.split_pane("vertical", -1)
            for b in ws.buffers {
                if !b.visible {
                    ok = ok && editor.show_buffer(b.id)
                }
            }
            if let Some(p) = ws.panes.first() {
                ok = ok && editor.focus_pane(p.id)
            }
            ok
        },
        Err(_) => false,
    }
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let ok = if a.name == "wrap" {
                wrap()
            } else if a.name == "cursor" {
                add_cursor()
            } else if a.name == "layout" {
                layout()
            } else if a.name == "raw" {
                editor.apply_edits(a.text_arg)
            } else if a.name == "trap" {
                let _ = wrap()
                let zero = state.version - state.version
                10 / zero == 1
            } else {
                false
            }
            editor.StateEnvelope(version: if ok { 1 } else { 0 }, json: state.json)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let _ = editor.split_pane("vertical", -1)
    editor.PluginView(title: "rev " + editor.buffer_revision().to_string())
}
"#;

fn live_snapshot() -> HostSnapshot {
    let mut snap = snapshot();
    snap.buffer_revision = 7;
    snap.cursor_byte = 30;
    snap.selections_json = serde_json::to_string(&SelectionsInfo {
        buffer_id: 1,
        revision: 7,
        pane_id: 1,
        primary: 0,
        ranges: vec![
            SelectionInfo {
                anchor: 4,
                head: 10,
                start: 4,
                end: 10,
                cursor: 9,
            },
            SelectionInfo {
                anchor: 18,
                head: 12,
                start: 12,
                end: 18,
                cursor: 12,
            },
        ],
    })
    .unwrap();
    snap.workspace_json = WorkspaceLayout {
        active_pane: 1,
        source_buffer: 1,
        panes: vec![PaneInfo {
            id: 1,
            buffer_id: 1,
            projection: "code".to_owned(),
            focused: true,
        }],
        buffers: vec![
            OpenBufferInfo {
                id: 1,
                kind: "text".to_owned(),
                title: "parser.rs".to_owned(),
                path: "src/parser.rs".to_owned(),
                modified: false,
                visible: true,
            },
            OpenBufferInfo {
                id: 4,
                kind: "text".to_owned(),
                title: "lib.rs".to_owned(),
                path: "src/lib.rs".to_owned(),
                modified: true,
                visible: false,
            },
        ],
    }
    .to_json();
    snap
}

fn live() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("live", LIVE).unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("a new plugin asks for approval: {status:?}");
    };
    // Capability truth: the prompt names exactly what the code can reach.
    for kind in [
        CapabilityKind::ReadBuffer,
        CapabilityKind::ReadWorkspaceMetadata,
        CapabilityKind::Navigate,
        CapabilityKind::EditBuffer,
    ] {
        assert!(caps.has(kind), "{kind:?}");
    }
    for ext in [
        "editor.selections_json",
        "editor.cursor_byte",
        "editor.buffer_revision",
        "editor.workspace_json",
        "editor.set_selections",
        "editor.apply_edits",
        "editor.split_pane",
        "editor.focus_pane",
        "editor.show_buffer",
    ] {
        assert!(caps.reaches(ext), "{ext}");
    }
    assert!(caps.unknown.is_empty());
    assert!(!caps.has(CapabilityKind::Terminal) && !caps.has(CapabilityKind::GitMutate));
    sup.approve_plugin("live").unwrap();
    sup
}

fn action(name: &str, text: &str) -> PluginEvent {
    PluginEvent::Action(Action {
        name: name.to_owned(),
        int_arg: 0,
        text_arg: text.to_owned(),
    })
}

#[test]
fn a_custom_command_wraps_every_selection_in_one_batch() {
    let mut sup = live();
    let result = sup.dispatch_event("live", action("wrap", ""), &live_snapshot());
    assert_eq!(result.error, None);
    assert!(result.rejected.is_empty(), "{:?}", result.rejected);
    assert_eq!(
        result.writes,
        [QueuedWrite::ApplyEdits(EditBatch {
            buffer_id: 1,
            revision: 7,
            edits: vec![
                TextEdit {
                    start_byte: 4,
                    end_byte: 4,
                    insert: "(".to_owned()
                },
                TextEdit {
                    start_byte: 10,
                    end_byte: 10,
                    insert: ")".to_owned()
                },
                TextEdit {
                    start_byte: 12,
                    end_byte: 12,
                    insert: "(".to_owned()
                },
                TextEdit {
                    start_byte: 18,
                    end_byte: 18,
                    insert: ")".to_owned()
                },
            ],
            selections: vec![
                SelectionSpec {
                    anchor: 4,
                    head: 12
                },
                SelectionSpec {
                    anchor: 14,
                    head: 22
                },
            ],
            primary: 0,
        })]
    );
    assert_eq!(sup.plugin("live").unwrap().state.version, 1);
}

#[test]
fn a_trap_discards_the_batch() {
    let mut sup = live();
    let result = sup.dispatch_event("live", action("trap", ""), &live_snapshot());
    assert!(result.error.is_some());
    assert!(result.writes.is_empty());
}

#[test]
fn selections_and_layout_writes_are_typed_and_queued_in_order() {
    let mut sup = live();
    let result = sup.dispatch_event("live", action("cursor", ""), &live_snapshot());
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::SetSelections(SelectionChange {
            buffer_id: 1,
            ranges: vec![
                SelectionSpec {
                    anchor: 30,
                    head: 30
                },
                SelectionSpec { anchor: 0, head: 3 },
            ],
            primary: 1,
        })]
    );

    let result = sup.dispatch_event("live", action("layout", ""), &live_snapshot());
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::SplitPane {
                axis: "vertical".to_owned(),
                buffer_id: -1
            },
            QueuedWrite::ShowBuffer { buffer_id: 4 },
            QueuedWrite::FocusPane { pane_id: 1 },
        ]
    );
}

#[test]
fn malformed_stale_and_overlapping_batches_are_refused() {
    let mut sup = live();
    let cases = [
        ("not json", "MalformedPayload"),
        (
            r#"{"buffer_id":1,"revision":6,"edits":[{"start_byte":0,"end_byte":0,"insert":"x"}]}"#,
            "StaleRevision",
        ),
        (
            r#"{"buffer_id":2,"edits":[{"start_byte":0,"end_byte":0,"insert":"x"}]}"#,
            "WrongBuffer",
        ),
        (
            r#"{"buffer_id":1,"edits":[{"start_byte":0,"end_byte":5,"insert":""},{"start_byte":3,"end_byte":6,"insert":""}]}"#,
            "OverlappingEdits",
        ),
        (
            r#"{"buffer_id":1,"edits":[{"start_byte":5,"end_byte":2,"insert":""}]}"#,
            "InvalidRange",
        ),
        (r#"{"buffer_id":1,"edits":[]}"#, "TooManyEdits"),
    ];
    for (payload, expected) in cases {
        let result = sup.dispatch_event("live", action("raw", payload), &live_snapshot());
        assert_eq!(result.error, None, "{payload}");
        assert!(result.writes.is_empty(), "{payload}");
        assert!(
            format!("{:?}", result.rejected).contains(expected),
            "{payload}: {:?}",
            result.rejected
        );
        assert_eq!(sup.plugin("live").unwrap().state.version, 0, "{payload}");
    }
    // `revision: 0` means the revision the run saw; the broker pins it.
    let result = sup.dispatch_event(
        "live",
        action(
            "raw",
            r#"{"buffer_id":1,"edits":[{"start_byte":0,"end_byte":0,"insert":"x"}]}"#,
        ),
        &live_snapshot(),
    );
    assert!(matches!(
        result.writes.as_slice(),
        [QueuedWrite::ApplyEdits(EditBatch { revision: 7, .. })]
    ));
}

#[test]
fn view_reads_but_cannot_change_the_layout() {
    let mut sup = live();
    // `view` calls `split_pane`; the broker answers `false` and queues nothing, so the
    // view still renders from its reads.
    let view = sup.refresh_view("live", &live_snapshot()).unwrap();
    assert_eq!(view.title, "rev 7");
    let run = sup.dispatch_event("live", action("noop", ""), &live_snapshot());
    assert!(run.writes.is_empty() && run.rejected.is_empty());
}

#[test]
fn snapshot_defaults_describe_one_cursor() {
    let mut snap = HostSnapshot::from_lines(["abc"]);
    snap.buffer_id = 3;
    snap.cursor_byte = 2;
    snap.buffer_revision = 5;
    let info: SelectionsInfo =
        serde_json::from_str(&zeile_plugin_host::HostDataProvider::selections_json(&snap)).unwrap();
    assert_eq!(info.buffer_id, 3);
    assert_eq!(info.revision, 5);
    assert_eq!(info.ranges.len(), 1);
    assert_eq!(info.ranges[0].cursor, 2);
    let layout: WorkspaceLayout = serde_json::from_str(&snap.workspace_json).unwrap();
    assert_eq!(layout, WorkspaceLayout::default());
    let _ = PolicyViolation::OverlappingEdits;
}
