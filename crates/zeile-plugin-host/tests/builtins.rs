//! The three first-party plugins run end to end through the supervisor.

mod common;

use common::{builtin_supervisor, snapshot};
use zeile_plugin_host::{PluginStatus, QueuedWrite};
use zeile_protocol::{Action, Face, PluginEvent, WorkRequest};

#[test]
fn builtins_load_active_and_render_views() {
    let mut sup = builtin_supervisor();
    let snap = snapshot();
    for name in ["outline", "diagnostics", "git_status"] {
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
    assert_eq!(names, ["diagnostics", "git_status", "outline"]);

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
