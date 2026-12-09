//! The five first-party plugins run end to end through the supervisor.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{builtin_supervisor, snapshot};
use zeile_core::DocumentText;
use zeile_plugin_host::{HostSnapshot, PluginStatus, QueuedWrite};
use zeile_protocol::{
    Action, Face, OrgTaskInfo, PluginEvent, VaultGraphInfo, VaultLinkInfo, VaultNoteInfo,
    WorkRequest, json_payload,
};

#[test]
fn builtins_load_active_and_render_views() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    for name in [
        "outline",
        "diagnostics",
        "git_status",
        "org_mode",
        "vault_graph",
    ] {
        assert_eq!(sup.load_builtin(name), Ok(PluginStatus::Active), "{name}");
        let view = sup.refresh_view(name, &snap).unwrap().clone();
        assert!(!view.lines.is_empty(), "{name} renders lines");
        let plugin = sup.plugin(name).unwrap();
        assert_eq!(plugin.generation, 1);
        assert!(!plugin.view_dirty);
        assert!(plugin.telemetry.fuel_used > 0);
        assert!(plugin.telemetry.host_calls > 0);
    }
    let names: Vec<String> = sup.list_plugins().into_iter().map(|p| p.name).collect();
    assert_eq!(
        names,
        [
            "diagnostics",
            "git_status",
            "org_mode",
            "outline",
            "vault_graph"
        ]
    );

    let outline = sup.view("outline").unwrap();
    assert_eq!(outline.lines[0].text, "Outline: src/parser.rs");
    assert_eq!(outline.lines[3].text, "    fn parse  L5");
    let diagnostics = sup.view("diagnostics").unwrap();
    assert_eq!(
        diagnostics.lines[0].text,
        "Diagnostics: 0 errors, 1 warning"
    );
}

#[test]
fn builtins_without_approval_wait_for_the_user() {
    let mut sup = common::supervisor();
    let status = sup.load_builtin("git_status").unwrap();
    let PluginStatus::PendingApproval(caps) = status else {
        panic!("expected pending approval, got {status:?}");
    };
    assert!(caps.reaches("editor.git_stage"));
    let result = sup.dispatch_event("git_status", PluginEvent::Key("x".into()), &snapshot());
    assert!(result.error.is_some());
    sup.approve_plugin("git_status").unwrap();
    assert_eq!(
        sup.plugin("git_status").unwrap().status,
        PluginStatus::Active
    );
    assert!(sup.lockfile().get("git_status").is_some());
}

#[test]
fn outline_enter_jumps_and_filter_keys_change_state() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("outline").unwrap();
    sup.refresh_view("outline", &snap).unwrap();

    // `Enter` is unbound in the outline, so it activates the cursor line's jump action.
    let result = sup.dispatch_key("outline", "Enter", 3, &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 4
        }]
    );

    // `t` is bound with explicit arguments: filter to tasks.
    let result = sup.dispatch_key("outline", "t", 0, &snap);
    assert!(result.view_dirty);
    assert!(result.writes.is_empty());
    let view = sup.refresh_view("outline", &snap).unwrap();
    assert!(view.lines.iter().any(|l| l.text.starts_with("Tasks")));
    assert!(!view.lines.iter().any(|l| l.text.starts_with("Symbols")));
}

#[test]
fn diagnostics_enter_jumps_to_the_diagnostic() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("diagnostics").unwrap();
    let view = sup.refresh_view("diagnostics", &snap).unwrap();
    assert_eq!(
        view.lines[2].action,
        Some(Action::new("jump").with_int(4).with_text("src/parser.rs"))
    );
    let result = sup.dispatch_key("diagnostics", "Enter", 2, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 4
        }]
    );
}

fn unstaged_line(sup: &zeile_plugin_host::PluginSupervisor) -> usize {
    sup.view("git_status")
        .unwrap()
        .lines
        .iter()
        .position(|l| l.section == "unstaged" && l.action.is_some())
        .expect("unstaged entry")
}

#[test]
fn git_status_keys_inherit_the_cursor_line_path() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("git_status").unwrap();
    sup.refresh_view("git_status", &snap).unwrap();
    let line = unstaged_line(&sup);

    let result = sup.dispatch_key("git_status", "s", line, &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::GitStage {
                path: "src/parser.rs".to_owned()
            },
            QueuedWrite::SetStatus {
                message: "Staging src/parser.rs…".to_owned()
            },
            QueuedWrite::RequestWork(WorkRequest {
                id: "git_status.refresh".to_owned(),
                kind: "git.status".to_owned(),
                payload_json: "{}".to_owned(),
            }),
        ]
    );

    let result = sup.dispatch_key("git_status", "u", line, &snap);
    assert_eq!(
        result.writes[0],
        QueuedWrite::GitUnstage {
            path: "src/parser.rs".to_owned()
        }
    );

    let result = sup.dispatch_key("git_status", "Enter", line, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::OpenFile {
            path: "src/parser.rs".to_owned()
        }]
    );

    // `d` toggles the diff preview in plugin state; the next view shows it.
    let result = sup.dispatch_key("git_status", "d", line, &snap);
    assert!(result.writes.is_empty());
    assert!(result.view_dirty);
    let view = sup.refresh_view("git_status", &snap).unwrap();
    let faces: Vec<Face> = view
        .lines
        .iter()
        .filter(|l| l.section == "diff")
        .map(|l| l.spans[0].face)
        .collect();
    assert_eq!(
        faces,
        [Face::Heading, Face::Accent, Face::DiffDel, Face::DiffAdd]
    );

    // Work completion flows back in as an event.
    let result = sup.dispatch_event(
        "git_status",
        PluginEvent::WorkDone {
            id: "git_status.refresh".to_owned(),
            payload_json: "{}".to_owned(),
        },
        &snap,
    );
    assert_eq!(result.error, None);
}

#[test]
fn replay_trace_reproduces_the_last_run() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("git_status").unwrap();
    sup.refresh_view("git_status", &snap).unwrap();
    let line = unstaged_line(&sup);
    sup.dispatch_key("git_status", "s", line, &snap);

    let json = sup.export_replay_trace("git_status").expect("trace");
    let transcript = morrow::Transcript::from_json(&json).unwrap();
    assert_eq!(transcript.export, "update");
    let names: Vec<&str> = transcript
        .calls
        .iter()
        .map(|c| c.extern_name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "editor.git_stage",
            "editor.set_status",
            "editor.request_work"
        ]
    );
    let module = sup.plugin("git_status").unwrap().module.clone().unwrap();
    morrow::replay_transcript(&module.program, &transcript).expect("replays exactly");
    // init + update are recorded; successful views are not.
    assert_eq!(sup.replay().len("git_status"), 2);
}

// ---------------------------------------------------------------------------------------
// org_mode
// ---------------------------------------------------------------------------------------

const ORG_BUFFER: &[&str] = &[
    "#+TITLE: Plan",
    "* TODO [#A] Ship org mode",
    "* Groceries [1/3]",
    "- [X] milk",
    "- [ ] eggs",
    "- [ ] flour",
    "** Nested",
];

fn org_task(path: &str, line: usize, state: &str, title: &str) -> OrgTaskInfo {
    OrgTaskInfo {
        path: path.to_owned(),
        line,
        level: 1,
        state: state.to_owned(),
        title: title.to_owned(),
        ..OrgTaskInfo::default()
    }
}

fn org_snapshot(cursor: i64) -> HostSnapshot {
    let mut snap = HostSnapshot::from_lines(ORG_BUFFER.iter().copied());
    snap.buffer_id = 4;
    snap.buffer_path = "plan.org".to_owned();
    snap.cursor_line = cursor;
    snap.org_agenda_json = json_payload(&[
        OrgTaskInfo {
            priority: "A".to_owned(),
            deadline: "2026-12-10".to_owned(),
            ..org_task("plan.org", 1, "TODO", "Ship org mode")
        },
        org_task("work.org", 5, "IN-PROGRESS", "Review"),
        org_task("work.org", 9, "DONE", "Old"),
    ])
    .unwrap();
    snap
}

fn action(name: &str) -> PluginEvent {
    PluginEvent::Action(Action::new(name))
}

/// Byte offset of `line` in `ORG_BUFFER` joined with `\n`.
fn org_offset(line: usize) -> usize {
    ORG_BUFFER[..line].iter().map(|l| l.len() + 1).sum()
}

#[test]
fn org_cycle_todo_emits_one_exact_edit() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let snap = org_snapshot(1);
    let result = sup.dispatch_event("org_mode", action("org:cycle_todo"), &snap);
    assert_eq!(result.error, None);
    assert!(result.rejected.is_empty(), "{:?}", result.rejected);
    let start = org_offset(1);
    assert_eq!(
        result.writes,
        [QueuedWrite::ProposeEdit {
            buffer_id: 4,
            start_byte: start,
            end_byte: start + ORG_BUFFER[1].len(),
            insert: "* IN-PROGRESS [#A] Ship org mode".to_owned(),
        }]
    );

    // Promote refuses at level 1; demote adds a star.
    let result = sup.dispatch_event("org_mode", action("org:promote"), &snap);
    assert!(
        result
            .writes
            .iter()
            .all(|w| !matches!(w, QueuedWrite::ProposeEdit { .. }))
    );
    let result = sup.dispatch_event("org_mode", action("org:demote"), &org_snapshot(6));
    let start = org_offset(6);
    assert_eq!(
        result.writes,
        [QueuedWrite::ProposeEdit {
            buffer_id: 4,
            start_byte: start,
            end_byte: start + ORG_BUFFER[6].len(),
            insert: "*** Nested".to_owned(),
        }]
    );
}

#[test]
fn org_toggle_checkbox_updates_the_box_and_the_cookie() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let result = sup.dispatch_event("org_mode", action("org:toggle_checkbox"), &org_snapshot(4));
    assert_eq!(result.error, None);
    let checkbox = org_offset(4);
    let cookie = org_offset(2) + "* Groceries ".len();
    assert_eq!(
        result.writes,
        [
            QueuedWrite::ProposeEdit {
                buffer_id: 4,
                start_byte: checkbox,
                end_byte: checkbox + ORG_BUFFER[4].len(),
                insert: "- [X] eggs".to_owned(),
            },
            QueuedWrite::ProposeEdit {
                buffer_id: 4,
                start_byte: cookie,
                end_byte: cookie + "[1/3]".len(),
                insert: "[2/3]".to_owned(),
            },
        ]
    );
    // The writes are non-overlapping ranges of one snapshot: apply them back to front.
    let mut text = ORG_BUFFER.join("\n");
    let mut writes = result.writes.clone();
    writes.sort_by_key(|w| match w {
        QueuedWrite::ProposeEdit { start_byte, .. } => std::cmp::Reverse(*start_byte),
        _ => std::cmp::Reverse(0),
    });
    for w in writes {
        if let QueuedWrite::ProposeEdit {
            start_byte,
            end_byte,
            insert,
            ..
        } = w
        {
            text.replace_range(start_byte..end_byte, &insert);
        }
    }
    assert!(
        text.contains("* Groceries [2/3]\n- [X] milk\n- [X] eggs\n"),
        "{text}"
    );
}

#[test]
fn org_agenda_lines_jump_and_cycle_tasks() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let snap = org_snapshot(0);
    let view = sup.refresh_view("org_mode", &snap).unwrap().clone();
    let texts: Vec<&str> = view.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "Org Agenda: Agenda",
            "DEADLINES & SCHEDULED (1)",
            "  TODO [#A] Ship org mode  DEADLINE 2026-12-10  plan.org:2",
            "IN PROGRESS (1)",
            "  IN-PROGRESS Review  work.org:6",
        ]
    );

    // `Enter` is unbound, so it activates the task line's jump.
    let result = sup.dispatch_key("org_mode", "Enter", 4, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "work.org".to_owned(),
            line: 5
        }]
    );
    // `t` on a task in the active buffer edits it in place.
    let result = sup.dispatch_key("org_mode", "t", 2, &snap);
    assert!(matches!(
        result.writes.as_slice(),
        [QueuedWrite::ProposeEdit { insert, .. }] if insert == "* IN-PROGRESS [#A] Ship org mode"
    ));
    // `t` on a section header has no task: it reports instead of editing the cursor line.
    let result = sup.dispatch_key("org_mode", "t", 1, &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::SetStatus {
            message: "Move the cursor to a task to change its state".to_owned()
        }]
    );
    // `t` on a task in another file opens it first.
    let result = sup.dispatch_key("org_mode", "t", 4, &snap);
    assert_eq!(
        result.writes[0],
        QueuedWrite::JumpTo {
            path: "work.org".to_owned(),
            line: 5
        }
    );
    assert!(matches!(&result.writes[1], QueuedWrite::SetStatus { .. }));

    // Tabs switch through key bindings.
    let result = sup.dispatch_key("org_mode", "3", 0, &snap);
    assert!(result.view_dirty);
    let view = sup.refresh_view("org_mode", &snap).unwrap();
    assert_eq!(view.lines[1].text, "DONE (1)");
}

/// A snapshot over a rope-backed document, so line endings are exactly what is on disk.
fn org_document(text: &str, cursor: i64) -> HostSnapshot {
    let doc = DocumentText::from_bytes(text.as_bytes()).unwrap();
    let mut snap = HostSnapshot::new(Arc::new(doc));
    snap.buffer_id = 9;
    snap.buffer_path = "crlf.org".to_owned();
    snap.cursor_line = cursor;
    snap
}

/// Apply non-overlapping edits of one snapshot back to front.
fn apply_edits(text: &str, writes: &[QueuedWrite]) -> String {
    let mut edits: Vec<(usize, usize, &str)> = writes
        .iter()
        .filter_map(|w| match w {
            QueuedWrite::ProposeEdit {
                start_byte,
                end_byte,
                insert,
                ..
            } => Some((*start_byte, *end_byte, insert.as_str())),
            _ => None,
        })
        .collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_owned();
    for (start, end, insert) in edits {
        out.replace_range(start..end, insert);
    }
    out
}

#[test]
fn org_cycle_todo_is_byte_exact_on_crlf_documents() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let text = "* TODO A\r\n* TODO B\r\n";
    let result = sup.dispatch_event("org_mode", action("org:cycle_todo"), &org_document(text, 1));
    assert_eq!(result.error, None);
    assert!(result.rejected.is_empty(), "{:?}", result.rejected);
    assert_eq!(
        result.writes,
        [QueuedWrite::ProposeEdit {
            buffer_id: 9,
            start_byte: 10,
            end_byte: 18,
            insert: "* IN-PROGRESS B".to_owned(),
        }]
    );
    assert_eq!(
        apply_edits(text, &result.writes),
        "* TODO A\r\n* IN-PROGRESS B\r\n"
    );

    // Lone CR and Unicode line separators are line breaks too.
    let text = "* A\r* NEXT B\u{2028}* WAITING C\n";
    let result = sup.dispatch_event("org_mode", action("org:cycle_todo"), &org_document(text, 2));
    assert_eq!(
        apply_edits(text, &result.writes),
        "* A\r* NEXT B\u{2028}* IN-PROGRESS C\n"
    );
    let result = sup.dispatch_event("org_mode", action("org:cycle_todo"), &org_document(text, 1));
    assert_eq!(
        apply_edits(text, &result.writes),
        "* A\r* IN-PROGRESS B\u{2028}* WAITING C\n"
    );
}

#[test]
fn org_toggle_checkbox_is_byte_exact_on_crlf_documents() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let text = "#+TITLE: CRLF\r\n* Release [0/3]\r\n1. [X] build\r\n   - [ ] linux\r\n   - [ ] mac\r\n2) [ ] publish\r\n- [ ] announce\r\n* Next\r\n";
    let result = sup.dispatch_event(
        "org_mode",
        action("org:toggle_checkbox"),
        &org_document(text, 5),
    );
    assert_eq!(result.error, None);
    assert!(result.rejected.is_empty(), "{:?}", result.rejected);
    let checkbox = text.find("2) [ ] publish").unwrap();
    let cookie = text.find("[0/3]").unwrap();
    assert_eq!(
        result.writes,
        [
            QueuedWrite::ProposeEdit {
                buffer_id: 9,
                start_byte: checkbox,
                end_byte: checkbox + "2) [ ] publish".len(),
                insert: "2) [X] publish".to_owned(),
            },
            QueuedWrite::ProposeEdit {
                buffer_id: 9,
                start_byte: cookie,
                end_byte: cookie + "[0/3]".len(),
                // Top-level items only: build and publish of three; nested boxes ignored.
                insert: "[2/3]".to_owned(),
            },
        ]
    );
    assert_eq!(
        apply_edits(text, &result.writes),
        text.replace("[0/3]", "[2/3]")
            .replace("2) [ ] publish", "2) [X] publish")
    );
}

// ---------------------------------------------------------------------------------------
// vault_graph
// ---------------------------------------------------------------------------------------

fn vault_note(id: &str, tags: &[&str], in_degree: usize, out_degree: usize) -> VaultNoteInfo {
    VaultNoteInfo {
        id: id.to_owned(),
        rel_path: format!("notes/{id}.md"),
        title: id.to_uppercase(),
        kind: "markdown".to_owned(),
        tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        in_degree,
        out_degree,
        ..VaultNoteInfo::default()
    }
}

fn vault_link(from: &str, to: &str, line: usize, broken: bool) -> VaultLinkInfo {
    VaultLinkInfo {
        from: from.to_owned(),
        to: to.to_owned(),
        label: to.to_owned(),
        line,
        snippet: format!("see [[{to}]]"),
        broken,
    }
}

fn vault_snapshot() -> HostSnapshot {
    let mut snap = HostSnapshot::from_lines(["# A", "see [[b]]"]);
    snap.buffer_id = 2;
    snap.buffer_kind = "markdown".to_owned();
    snap.buffer_path = "notes/a.md".to_owned();
    snap.vault_graph_json = json_payload(&VaultGraphInfo {
        nodes: vec![
            vault_note("a", &["rust"], 1, 2),
            vault_note("b", &["rust", "lang"], 1, 1),
            vault_note("c", &["zig"], 0, 0),
        ],
        edges: vec![
            vault_link("a", "b", 1, false),
            vault_link("a", "nowhere", 3, true),
            vault_link("b", "a", 4, false),
        ],
    })
    .unwrap();
    snap
}

#[test]
fn vault_graph_renders_backlinks_and_a_valid_graph() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("vault_graph").unwrap();
    let snap = vault_snapshot();
    let view = sup.refresh_view("vault_graph", &snap).unwrap().clone();
    assert_eq!(view.lines[0].text, "Vault: A");
    assert_eq!(view.lines[2].text, "  B  L5  see [[a]]");
    let panel = &view.panel;
    assert_eq!(panel.validate(), Ok(()));
    let ids: Vec<&str> = panel.graph_nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "broken:nowhere"]);
    assert!(panel.graph_nodes[0].active);
    assert!(panel.graph_nodes[3].broken);
    assert_eq!(panel.graph_edges.len(), 3);
    assert!(
        panel
            .graph_edges
            .iter()
            .any(|e| e.broken && e.to == "broken:nowhere")
    );

    // `Enter` jumps to the backlink; `o` opens the linking note.
    let result = sup.dispatch_key("vault_graph", "Enter", 2, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "notes/b.md".to_owned(),
            line: 4
        }]
    );
    let result = sup.dispatch_key("vault_graph", "o", 2, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::OpenFile {
            path: "notes/b.md".to_owned()
        }]
    );
}

#[test]
fn vault_graph_filters_by_tag_and_opens_notes() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("vault_graph").unwrap();
    let snap = vault_snapshot();
    let result = sup.dispatch_event("vault_graph", action("vault:tag:zig"), &snap);
    assert!(result.view_dirty);
    let view = sup.refresh_view("vault_graph", &snap).unwrap().clone();
    let ids: BTreeSet<&str> = view
        .panel
        .graph_nodes
        .iter()
        .map(|n| n.id.as_str())
        .collect();
    // The open note stays; `b` lacks the tag and drops out with its edges.
    assert_eq!(ids, BTreeSet::from(["a", "c", "broken:nowhere"]));
    assert!(
        view.panel
            .graph_edges
            .iter()
            .all(|e| ids.contains(e.from.as_str()) && ids.contains(e.to.as_str()))
    );

    let result = sup.dispatch_event(
        "vault_graph",
        PluginEvent::Action(Action::new("vault:open").with_text("notes/c.md")),
        &snap,
    );
    assert_eq!(
        result.writes,
        [QueuedWrite::OpenFile {
            path: "notes/c.md".to_owned()
        }]
    );
    let result = sup.dispatch_event("vault_graph", action("vault:open:notes/../../etc"), &snap);
    assert!(result.writes.is_empty());
    assert_eq!(result.rejected.len(), 1);
}
