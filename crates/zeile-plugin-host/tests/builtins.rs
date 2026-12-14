//! The first-party plugins run end to end through the supervisor.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{builtin_supervisor, snapshot, workbench_snapshot};
use zeile_core::DocumentText;
use zeile_plugin_host::{HostSnapshot, PluginStatus, PolicyViolation, QueuedWrite};
use zeile_protocol::{
    Action, AgentApproval, AgentProvider, AgentThread, AgentThreads, AgentToolCall, AgentTurn,
    BUILTIN_PLUGINS, Face, NodeKind, OrgTaskInfo, PanelLayout, PluginEvent, UiNode, UiToast,
    VaultGraphInfo, VaultLinkInfo, VaultNoteInfo, WorkRequest, json_payload,
};

#[test]
fn builtins_load_active_and_render_views() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    for (name, _) in BUILTIN_PLUGINS {
        assert_eq!(sup.load_builtin(name), Ok(PluginStatus::Active), "{name}");
        let view = sup.refresh_view(name, &snap).unwrap().clone();
        assert!(!view.lines.is_empty(), "{name} renders lines");
        let plugin = sup.plugin(name).unwrap();
        assert_eq!(plugin.generation, 1);
        assert!(!plugin.view_dirty);
        assert!(plugin.telemetry.fuel_used > 0);
        if matches!(*name, "editing" | "zeile_files" | "zeile_search") {
            assert_eq!(plugin.telemetry.host_calls, 0, "{name} renders a pure view");
        } else {
            assert!(plugin.telemetry.host_calls > 0);
        }
    }
    let names: Vec<String> = sup.list_plugins().into_iter().map(|p| p.name).collect();
    assert_eq!(
        names,
        [
            "agent_studio",
            "buffers",
            "diagnostics",
            "editing",
            "files",
            "forge_reviews",
            "git_status",
            "org_mode",
            "outline",
            "plugin_manager",
            "projects",
            "terminal_panel",
            "vault_graph",
            "wrapped",
            "zeile_files",
            "zeile_keymaps",
            "zeile_search",
            "zeile_start",
            "zeile_themes",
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

// ---------------------------------------------------------------------------------------
// Workbench plugins: agent_studio, projects, terminal_panel, wrapped, plugin_manager
// ---------------------------------------------------------------------------------------

fn act(name: &str) -> PluginEvent {
    PluginEvent::Action(Action::new(name))
}

fn act_text(name: &str, text: &str) -> PluginEvent {
    PluginEvent::Action(Action::new(name).with_text(text))
}

fn status(message: &str) -> QueuedWrite {
    QueuedWrite::SetStatus {
        message: message.to_owned(),
    }
}

fn list_items(nodes: &[UiNode]) -> Vec<(&str, &str, &str, usize, bool)> {
    nodes
        .iter()
        .filter(|n| n.kind == NodeKind::ListItem)
        .map(|n| {
            (
                n.text.as_str(),
                n.icon.as_str(),
                n.detail.as_str(),
                n.indent_level(),
                n.active,
            )
        })
        .collect()
}

#[test]
fn outline_panel_is_the_clickable_symbol_tree() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("outline").unwrap();
    let view = sup.refresh_view("outline", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(
        list_items(&view.panel.nodes),
        [
            ("Parser", "struct", "L1", 0, false),
            ("parse", "function", "L5", 1, true),
            ("// TODO: track spans", "circle", "L2", 0, false),
        ]
    );
    let stat = view.panel.node_by_id("outline.stat").unwrap().1;
    assert_eq!(
        (stat.kind, stat.text.as_str()),
        (NodeKind::StatLine, "2 symbols · 1 task · Rust")
    );

    // Clicking a row jumps there through the same public extern any plugin has.
    let click = view
        .panel
        .node_by_id("outline.sym.1")
        .unwrap()
        .1
        .action
        .clone()
        .expect("row action");
    let result = sup.dispatch_event("outline", PluginEvent::Action(click), &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 4
        }]
    );
    let named = sup.dispatch_event("outline", act("outline:jump:0"), &snap);
    assert_eq!(
        named.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 0
        }]
    );

    // An empty buffer gets a calm empty state instead of a blank panel.
    let empty = HostSnapshot::default();
    let view = sup.refresh_view("outline", &empty).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let none = view.panel.node_by_id("outline.empty").unwrap().1;
    assert_eq!(
        (none.kind, none.text.as_str()),
        (NodeKind::Empty, "Nothing to outline")
    );
}

#[test]
fn files_lists_the_workspace_and_opens_files_through_public_externs() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    sup.load_builtin("files").unwrap();
    let view = sup.refresh_view("files", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(
        list_items(&view.panel.nodes),
        [
            ("src", "folder", "", 0, false),
            ("Cargo.toml", "file-toml", "", 0, false),
            ("notes.md", "file-md", "?", 0, false),
        ]
    );
    let stat = view.panel.node_by_id("files.stat").unwrap().1;
    assert_eq!(stat.text, "3 entries · 1 changed");

    // Expanding a folder is plugin state; the next view lists it one level deeper.
    let toggle = view
        .panel
        .node_by_id("files.item:src")
        .unwrap()
        .1
        .action
        .clone()
        .expect("folder action");
    assert_eq!(toggle, Action::new("files:toggle").with_text("src"));
    let result = sup.dispatch_event("files", PluginEvent::Action(toggle), &snap);
    assert_eq!(result.error, None);
    assert!(result.writes.is_empty() && result.toasts.is_empty());
    assert!(result.view_dirty);
    let view = sup.refresh_view("files", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(
        list_items(&view.panel.nodes),
        [
            ("src", "folder-open", "", 0, false),
            // The open buffer is `src/parser.rs`.
            ("parser.rs", "file-rust", "M", 1, true),
            ("Cargo.toml", "file-toml", "", 0, false),
            ("notes.md", "file-md", "?", 0, false),
        ]
    );

    // Clicking a file queues exactly one open, in verified workspace-relative form.
    let open = view
        .panel
        .node_by_id("files.item:src/parser.rs")
        .unwrap()
        .1
        .action
        .clone()
        .expect("file action");
    let result = sup.dispatch_event("files", PluginEvent::Action(open), &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [QueuedWrite::OpenFile {
            path: "src/parser.rs".to_owned()
        }]
    );
    assert!(result.toasts.is_empty());

    // A path the broker refuses is reported as a structured error toast, not a write.
    let result = sup.dispatch_event("files", act("files:open:/etc/passwd"), &snap);
    assert_eq!(result.error, None);
    assert!(result.writes.is_empty());
    assert!(matches!(
        result.rejected[..],
        [PolicyViolation::PathOutsideWorkspace { .. }]
    ));
    assert_eq!(
        result.toasts,
        [UiToast {
            severity: "error".to_owned(),
            title: "Could not open file".to_owned(),
            detail: "/etc/passwd".to_owned(),
            action_cmd: String::new(),
        }]
    );

    // Without a listing the plugin shows an empty state.
    let view = sup
        .refresh_view("files", &HostSnapshot::default())
        .unwrap()
        .clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let none = view.panel.node_by_id("files.none").unwrap().1;
    assert_eq!(
        (none.kind, none.text.as_str()),
        (NodeKind::Empty, "No files")
    );
}

#[test]
fn agent_studio_focuses_tasks_follows_and_jumps_through_public_externs() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("agent_studio").unwrap();
    let view = sup.refresh_view("agent_studio", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    // The active task is a plain titled card, not a hero card, above the edit timeline.
    assert!(
        view.panel
            .nodes
            .iter()
            .all(|n| n.kind != NodeKind::HeroCard)
    );
    let card = view.panel.node_by_id("agent.active").unwrap().1;
    assert_eq!((card.kind, card.face), (NodeKind::Section, Face::Heading));
    assert_eq!(card.text, "Teach the parser spans");
    let file = view.panel.node_by_id("agent.active.file").unwrap().1;
    assert_eq!(file.kind, NodeKind::ListItem);
    assert_eq!(file.text, "src/parser.rs:5");
    assert!(file.active);
    let edit = view.panel.node_by_id("agent.live.edit.0").unwrap().1;
    assert_eq!(edit.kind, NodeKind::ListItem);
    assert_eq!(edit.text, "src/parser.rs:2");
    assert_eq!(edit.detail, "+12 −3");
    let stat = view.panel.node_by_id("agent.stat").unwrap().1;
    assert_eq!(stat.kind, NodeKind::StatLine);
    assert_eq!(stat.text, "1 running · 0 waiting · 1 done");

    let result = sup.dispatch_event("agent_studio", act_text("agent:focus", "t-docs"), &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::AgentControl {
                action: "focus".to_owned(),
                task_id: "t-docs".to_owned(),
                payload: "/work/hub".to_owned(),
            },
            QueuedWrite::SwitchProject {
                path: "/work/hub".to_owned()
            },
            status("Focused Document sync in hub"),
        ]
    );

    let result = sup.dispatch_event("agent_studio", act("agent:toggle_follow"), &snap);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::AgentControl {
                action: "follow".to_owned(),
                task_id: String::new(),
                payload: "on".to_owned(),
            },
            status("Following the active agent"),
        ]
    );

    // `Enter` is unbound, so it activates the edit line's own jump action.
    let line = view
        .lines
        .iter()
        .position(|l| l.text.starts_with("  src/parser.rs:2"))
        .expect("edit line");
    let result = sup.dispatch_key("agent_studio", "Enter", line, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 1
        }]
    );

    // The host prompt answers the "+ Run Task" button with the task text.
    let result = sup.dispatch_event(
        "agent_studio",
        act_text("agent:new_task", "Add tests"),
        &snap,
    );
    assert_eq!(
        result.writes[0],
        QueuedWrite::AgentControl {
            action: "new_task".to_owned(),
            task_id: String::new(),
            payload: "Add tests".to_owned(),
        }
    );
}

/// The workbench snapshot plus a Claude thread with a pending approval on the running
/// task and three detected providers (one on a lane Zeile never shows).
fn multi_provider_snapshot() -> HostSnapshot {
    let mut snap = workbench_snapshot();
    snap.agent_threads_json = json_payload(&AgentThreads {
        active_thread_id: "th-parse".to_owned(),
        threads: vec![AgentThread {
            id: "th-parse".to_owned(),
            task_id: "t-parse".to_owned(),
            title: "Teach the parser spans".to_owned(),
            project: "repo".to_owned(),
            project_path: "/work/repo".to_owned(),
            provider: "claude".to_owned(),
            model: "claude-opus-5-5".to_owned(),
            status: "running".to_owned(),
            branch: "agent/parser-spans".to_owned(),
            worktree: "/work/repo-wt/parser-spans".to_owned(),
            turns: vec![AgentTurn {
                id: "a1".to_owned(),
                role: "assistant".to_owned(),
                text: "Running the parser tests".to_owned(),
                tool_calls: vec![AgentToolCall {
                    id: "c1".to_owned(),
                    name: "bash".to_owned(),
                    status: "pending".to_owned(),
                    summary: "cargo test -p parser".to_owned(),
                    path: String::new(),
                }],
            }],
            pending_approvals: vec![AgentApproval {
                id: "ap-1".to_owned(),
                kind: "command".to_owned(),
                summary: "Run cargo test -p parser".to_owned(),
                detail: "cargo test -p parser".to_owned(),
            }],
        }],
    })
    .unwrap();
    snap.agent_providers_json = json_payload(&[
        AgentProvider {
            id: "claude".to_owned(),
            name: "Claude Code".to_owned(),
            lane: "Official CLI".to_owned(),
            available: true,
            status: "ready".to_owned(),
            models: vec!["claude-opus-5-5".to_owned()],
            default_model: "claude-opus-5-5".to_owned(),
            ..AgentProvider::default()
        },
        AgentProvider {
            id: "ollama".to_owned(),
            name: "Ollama".to_owned(),
            lane: "Local".to_owned(),
            available: false,
            status: "missing".to_owned(),
            ..AgentProvider::default()
        },
        AgentProvider {
            id: "proxy".to_owned(),
            name: "Session Proxy".to_owned(),
            lane: "Browser session".to_owned(),
            available: true,
            status: "ready".to_owned(),
            ..AgentProvider::default()
        },
    ])
    .unwrap();
    snap
}

#[test]
fn agent_studio_shows_threads_and_answers_approvals_through_public_externs() {
    let mut sup = builtin_supervisor();
    let snap = multi_provider_snapshot();
    sup.load_builtin("agent_studio").unwrap();
    let view = sup.refresh_view("agent_studio", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let text = |id: &str| view.panel.node_by_id(id).unwrap().1.text.clone();
    assert_eq!(text("agent.live.provider"), "claude");
    assert_eq!(text("agent.live.model"), "claude-opus-5-5");
    assert_eq!(text("agent.live.branch"), "⎇ agent/parser-spans");
    assert_eq!(
        text("agent.live.turn"),
        "assistant: Running the parser tests · 1 tool"
    );
    assert_eq!(
        text("agent.stat"),
        "1 running · 0 waiting · 1 done · 1 approval"
    );
    assert_eq!(text("agent.approval.0"), "Run cargo test -p parser");
    let approve = view
        .panel
        .node_by_id("agent.approval.0.approve")
        .unwrap()
        .1
        .action
        .clone()
        .unwrap();

    // The Approve button answers the approval with its id.
    let result = sup.dispatch_event("agent_studio", PluginEvent::Action(approve), &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::AgentControl {
                action: "approve".to_owned(),
                task_id: "t-parse".to_owned(),
                payload: "ap-1".to_owned(),
            },
            status("Approved: Run cargo test -p parser"),
        ]
    );

    // `d` on the approval line denies it through the cursor-target rule ("reject").
    let line = view
        .lines
        .iter()
        .position(|l| l.text.starts_with("  [command] Run cargo test -p parser"))
        .expect("approval line");
    let result = sup.dispatch_key("agent_studio", "d", line, &snap);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::AgentControl {
                action: "reject".to_owned(),
                task_id: "t-parse".to_owned(),
                payload: "ap-1".to_owned(),
            },
            status("Denied: Run cargo test -p parser"),
        ]
    );
    // `Enter` on the same line only selects the approval.
    let result = sup.dispatch_key("agent_studio", "Enter", line, &snap);
    assert_eq!(
        result.writes,
        [status(
            "Press a to approve or d to deny: cargo test -p parser"
        )]
    );
    // `a` on a task line answers nothing.
    let task_line = view
        .lines
        .iter()
        .position(|l| l.text.starts_with("▸ Teach the parser spans"))
        .expect("task line");
    let result = sup.dispatch_key("agent_studio", "a", task_line, &snap);
    assert_eq!(
        result.writes,
        [status("Move the cursor to an approval to answer it")]
    );

    // The providers tab lists only providers on a terms-of-service-safe lane.
    sup.dispatch_event("agent_studio", act("agent:tab:providers"), &snap);
    let view = sup.refresh_view("agent_studio", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let providers: Vec<&str> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::ListItem && n.id.starts_with("agent.provider."))
        .map(|n| n.text.as_str())
        .collect();
    assert_eq!(providers, ["Claude Code", "Ollama"]);
    assert_eq!(
        view.panel.node_by_id("agent.providers").unwrap().1.detail,
        "1 of 2 detected"
    );
    assert!(view.lines.iter().all(|l| !l.text.contains("Session Proxy")));
}

#[test]
fn projects_switches_only_to_absolute_paths() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("projects").unwrap();
    let view = sup.refresh_view("projects", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert_eq!(view.lines[1].text, "▸ repo  main ●  /work/repo");

    let result = sup.dispatch_key("projects", "Enter", 2, &snap);
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::SwitchProject {
                path: "/work/hub".to_owned()
            },
            status("Switching to /work/hub…"),
        ]
    );

    let result = sup.dispatch_event("projects", act_text("proj:switch", "../escape"), &snap);
    assert_eq!(result.writes, [status("Could not switch to ../escape")]);
    assert!(matches!(
        result.rejected.as_slice(),
        [PolicyViolation::NotAbsolute { .. }]
    ));
}

#[test]
fn terminal_panel_runs_commands_and_jumps_to_detected_errors() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("terminal_panel").unwrap();
    let view = sup.refresh_view("terminal_panel", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    let badge = view.panel.node_by_id("term.status").unwrap().1;
    assert_eq!((badge.text.as_str(), badge.face), ("Exit 101", Face::Error));
    // The panel lists the error, never the raw output the terminal already shows.
    assert!(view.panel.node_by_id("term.output").is_none());
    assert!(view.panel.nodes.iter().all(|n| n.face != Face::Code));
    let error = view.panel.node_by_id("term.error.0").unwrap().1;
    assert_eq!(
        (error.kind, error.text.as_str()),
        (NodeKind::ListItem, "src/parser.rs:5")
    );
    let groups: Vec<&str> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Section)
        .map(|n| n.text.as_str())
        .collect();
    assert_eq!(groups, ["Quick commands", "Session", "Errors"]);

    let result = sup.dispatch_event("terminal_panel", act("term:run:cargo test"), &snap);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::TerminalSend {
                input: "cargo test\n".to_owned()
            },
            status("Running `cargo test`…"),
        ]
    );

    let result = sup.dispatch_event("terminal_panel", act("term:open"), &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::TerminalOpen {
            cwd: "/work/repo".to_owned(),
            command: String::new(),
        }]
    );

    let line = view
        .lines
        .iter()
        .position(|l| l.section == "errors" && l.action.is_some())
        .expect("error line");
    let result = sup.dispatch_key("terminal_panel", "Enter", line, &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::JumpTo {
            path: "src/parser.rs".to_owned(),
            line: 4
        }]
    );

    // Over-long input never reaches the terminal; the plugin reports the refusal.
    let long = format!("term:run:{}", "x".repeat(5_000));
    let result = sup.dispatch_event("terminal_panel", act(&long), &snap);
    assert!(
        result
            .writes
            .iter()
            .all(|w| !matches!(w, QueuedWrite::TerminalSend { .. }))
    );
    assert!(matches!(
        result.rejected.as_slice(),
        [PolicyViolation::ArgumentTooLong { .. }]
    ));
}

#[test]
fn wrapped_renders_a_hero_card_and_sparkline_per_period_without_writes() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("wrapped").unwrap();
    let view = sup.refresh_view("wrapped", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    // Wrapped asks for the wide canvas instead of the sidebar column.
    assert_eq!(view.panel.panel_layout(), PanelLayout::Canvas);
    let hero = view.panel.node_by_id("wrap.hero").unwrap().1;
    assert_eq!(hero.kind, NodeKind::HeroCard);
    assert_eq!(hero.detail, "Top language: Rust · Peak coding at 10:00");
    let theme = view.panel.node_by_id("wrap.theme").unwrap().1;
    assert_eq!(theme.text, "Top theme: dark");
    let keymap = view.panel.node_by_id("wrap.keymap").unwrap().1;
    assert_eq!(keymap.text, "Top keymap: helix");
    let hours = view.panel.node_by_id("wrap.metric.hours").unwrap().1;
    assert_eq!(hours.detail, "42h");
    let tabs: Vec<&str> = ["week", "month", "quarter", "year", "all"]
        .map(|p| {
            view.panel
                .node_by_id(&format!("wrap.period.{p}"))
                .unwrap()
                .1
                .text
                .as_str()
        })
        .to_vec();
    assert_eq!(tabs, ["Week", "Month", "Qtr", "Year", "All"]);
    // Bars carry the item's percentage share on a fixed 0..=100 scale. Rust is the
    // only language in the fixture, so its honest share is the whole bar.
    let rust = view.panel.node_by_id("wrap.languages.0").unwrap().1;
    assert_eq!((rust.value, rust.max), (100, 100));
    let spark = view.panel.node_by_id("wrap.activity").unwrap().1;
    assert_eq!(spark.kind, NodeKind::Sparkline);
    assert_eq!(spark.values, (0..14).map(|d| d * 10).collect::<Vec<i64>>());
    assert!((spark.sparkline_fractions()[13] - 1.0).abs() < f32::EPSILON);

    let result = sup.dispatch_event("wrapped", act("wrap:period:year"), &snap);
    assert!(result.writes.is_empty() && result.view_dirty);
    // No stats for the year: the host default answers an empty wrap.
    let view = sup.refresh_view("wrapped", &snap).unwrap();
    let hero = view.panel.node_by_id("wrap.hero").unwrap().1;
    assert_eq!(hero.text, "Nothing to wrap yet");
}

#[test]
fn plugin_manager_installs_updates_and_protects_builtins() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("plugin_manager").unwrap();
    let view = sup.refresh_view("plugin_manager", &snap).unwrap().clone();
    assert_eq!(view.panel.validate(), Ok(()));
    assert!(view.panel.node_by_id("pm.update.0").is_some());

    let result = sup.dispatch_event("plugin_manager", act_text("pm:install", "ada/notes"), &snap);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::PluginManage {
                action: "install".to_owned(),
                spec: "github:ada/notes".to_owned(),
            },
            status("Installing github:ada/notes…"),
        ]
    );

    // `u` on the line under the cursor updates that plugin.
    let line = view
        .lines
        .iter()
        .position(|l| l.text.starts_with("  todo_board"))
        .expect("plugin line");
    let result = sup.dispatch_key("plugin_manager", "u", line, &snap);
    assert_eq!(
        result.writes[0],
        QueuedWrite::PluginManage {
            action: "update".to_owned(),
            spec: "todo_board".to_owned(),
        }
    );

    let result = sup.dispatch_event("plugin_manager", act("pm:remove:outline"), &snap);
    assert_eq!(
        result.writes,
        [status(
            "outline is built in: it updates with Zeile and can only be disabled"
        )]
    );

    let result = sup.dispatch_event("plugin_manager", act("pm:install:ada/x;rm -rf ~"), &snap);
    assert!(matches!(
        result.rejected.as_slice(),
        [PolicyViolation::InvalidCharacters { .. }]
    ));
}
