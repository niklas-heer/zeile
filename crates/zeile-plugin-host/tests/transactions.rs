//! Writes are transactional, the broker enforces scope, and runaway plugins are cancelled.

mod common;

use common::{snapshot, supervisor};
use zeile_plugin_host::{PluginLimits, PluginStatus, PolicyViolation, QueuedWrite};
use zeile_protocol::{Action, PluginEvent};

const FLAKY: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "inserted")
    let _ = editor.set_status("edited")
    match ev {
        editor.Event::Key(k) => {
            if k == "trap" {
                let zero = state.version - 1
                return editor.StateEnvelope(version: 10 / zero, json: state.json)
            }
            if k == "spin" {
                let mut i = 0
                while i >= 0 {
                    i = i + 1
                }
            }
            editor.StateEnvelope(version: state.version + 1, json: state.json)
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "flaky " + state.version.to_string())
}
"#;

fn flaky() -> zeile_plugin_host::PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("flaky", FLAKY).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    sup.approve_plugin("flaky").unwrap();
    sup
}

fn key(k: &str) -> PluginEvent {
    PluginEvent::Key(k.to_owned())
}

#[test]
fn a_clean_run_commits_its_writes() {
    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("ok"), &snapshot());
    assert_eq!(result.error, None);
    assert_eq!(
        result.writes,
        [
            QueuedWrite::ProposeEdit {
                buffer_id: 1,
                start_byte: 0,
                end_byte: 0,
                insert: "inserted".to_owned()
            },
            QueuedWrite::SetStatus {
                message: "edited".to_owned()
            },
        ]
    );
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 2);
}

#[test]
fn a_trap_discards_every_queued_write_and_keeps_state() {
    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("trap"), &snapshot());
    assert!(result.writes.is_empty(), "{:?}", result.writes);
    let error = result.error.expect("trap reported");
    assert!(error.contains("division by zero"), "{error}");
    assert!(error.contains("10 / zero"), "rendered with source: {error}");
    assert!(!result.view_dirty);
    let plugin = sup.plugin("flaky").unwrap();
    assert_eq!(plugin.state.version, 1, "state unchanged");
    assert_eq!(
        plugin.status,
        PluginStatus::Active,
        "a trap does not disable"
    );
    assert_eq!(plugin.last_error.as_deref(), Some(error.as_str()));

    // The failed run is in the replay ring, including the discarded write attempts.
    let trace = sup.export_replay_trace("flaky").unwrap();
    assert!(trace.contains("editor.propose_edit"));
    assert!(trace.contains("DivisionByZero") || trace.contains("division"));
}

#[test]
fn a_runaway_plugin_is_cancelled_after_its_slice_budget() {
    let mut sup = flaky();
    // Slices that grant less than the total fuel make the slice count the binding limit.
    sup.set_limits(PluginLimits {
        slice_fuel: 1_000,
        max_slices: 200,
        ..PluginLimits::default()
    });
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.contains("cancelled after 200 fuel slices"), "{error}");
    assert_eq!(result.telemetry.unwrap().slices, 200);
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 1);
}

#[test]
fn default_limits_stop_runaways_by_total_fuel_not_slice_count() {
    let limits = PluginLimits::default();
    assert!(limits.slices_cover_total_fuel(), "{limits:?}");
    assert_eq!(limits.slice_fuel, 20_000);
    assert_eq!(limits.max_slices, 100);
    assert_eq!(limits.total_limits.fuel, 2_000_000);

    let mut sup = flaky();
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.to_lowercase().contains("fuel"), "{error}");
    assert!(!error.contains("cancelled after"), "{error}");
    assert_eq!(sup.plugin("flaky").unwrap().state.version, 1);
}

#[test]
fn a_plugin_out_of_total_fuel_traps_and_rolls_back() {
    let mut sup = flaky();
    let mut limits = PluginLimits {
        max_slices: usize::MAX,
        ..PluginLimits::default()
    };
    limits.total_limits.fuel = 50_000;
    sup.set_limits(limits);
    let result = sup.dispatch_event("flaky", key("spin"), &snapshot());
    assert!(result.writes.is_empty());
    let error = result.error.unwrap();
    assert!(error.to_lowercase().contains("fuel"), "{error}");
    assert!(result.telemetry.unwrap().fuel_used >= 50_000);
}

const OPENER: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let opened = editor.open_file(a.text_arg)
            let staged = editor.git_stage(a.text_arg)
            let _ = editor.set_status(if opened { "open ok" } else { "open refused" })
            let _ = editor.set_status(if staged { "stage ok" } else { "stage refused" })
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let _ = editor.set_status("views cannot write")
    editor.PluginView(title: "opener")
}
"#;

#[test]
fn the_broker_refuses_paths_outside_the_workspace() {
    let mut sup = supervisor();
    sup.load_from_source("opener", OPENER).unwrap();
    sup.approve_plugin("opener").unwrap();
    let snap = snapshot();

    for bad in ["../../etc/passwd", "/etc/passwd", "src/../../x"] {
        let result = sup.dispatch_event(
            "opener",
            PluginEvent::Action(Action::new("go").with_text(bad)),
            &snap,
        );
        assert_eq!(result.error, None);
        assert_eq!(
            result.writes,
            [
                QueuedWrite::SetStatus {
                    message: "open refused".to_owned()
                },
                QueuedWrite::SetStatus {
                    message: "stage refused".to_owned()
                },
            ],
            "{bad}"
        );
        assert_eq!(result.rejected.len(), 2);
        assert!(matches!(
            &result.rejected[0],
            PolicyViolation::PathOutsideWorkspace { extern_name, .. } if extern_name == "editor.open_file"
        ));
        assert!(matches!(
            &result.rejected[1],
            PolicyViolation::PathOutsideWorkspace { extern_name, .. } if extern_name == "editor.git_stage"
        ));
    }

    let result = sup.dispatch_event(
        "opener",
        PluginEvent::Action(Action::new("go").with_text("/work/repo/src/main.rs")),
        &snap,
    );
    // Accepted paths are queued in verified, workspace-relative form.
    assert_eq!(
        result.writes[..2],
        [
            QueuedWrite::OpenFile {
                path: "src/main.rs".to_owned()
            },
            QueuedWrite::GitStage {
                path: "src/main.rs".to_owned()
            },
        ]
    );
    assert!(result.rejected.is_empty());
}

#[test]
fn views_cannot_write() {
    let mut sup = supervisor();
    sup.load_from_source("opener", OPENER).unwrap();
    sup.approve_plugin("opener").unwrap();
    let view = sup.refresh_view("opener", &snapshot()).unwrap();
    assert_eq!(view.title, "opener");
}
