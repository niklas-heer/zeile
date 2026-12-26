//! Capability approval and transactional hot reload.

mod common;

use common::{TempDir, snapshot, supervisor};
use zeile_plugin_host::{
    ApprovalStatus, CapabilityLockfile, PluginStatus, PluginSupervisor, QueuedWrite, ReloadOutcome,
    source_sha256,
};
use zeile_protocol::{Action, CapabilitySummary, PluginEvent};

const STATUS_ONLY: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.set_status("v1 " + a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v1") }
"#;

const STATUS_AND_STAGE: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.git_stage(a.text_arg)
            let _ = editor.set_status("v2 " + a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v2") }
"#;

fn act(path: &str) -> PluginEvent {
    PluginEvent::Action(Action::new("go").with_text(path))
}

#[test]
fn external_plugins_wait_for_approval_and_expansions_reprompt() {
    let dir = TempDir::new("approval");
    let path = dir.write("stager.mr", STATUS_AND_STAGE);
    let mut sup = supervisor();
    let snap = snapshot();

    let status = sup.load_from_file("stager", &path).unwrap();
    let PluginStatus::PendingApproval(caps) = &status else {
        panic!("expected pending approval, got {status:?}");
    };
    assert!(caps.reaches("editor.git_stage"));
    assert!(
        caps.describe()
            .iter()
            .any(|l| l.starts_with("Change git: can stage files in git"))
    );
    // Nothing runs before approval.
    assert!(
        sup.dispatch_event("stager", act("a.rs"), &snap)
            .error
            .is_some()
    );
    assert!(sup.refresh_view("stager", &snap).is_err());

    sup.approve_plugin("stager").unwrap();
    assert_eq!(sup.plugin("stager").unwrap().status, PluginStatus::Active);
    let approved = sup.lockfile().get("stager").unwrap();
    assert!(approved.externs.contains("editor.git_stage"));
    assert_eq!(approved.sha256, source_sha256(STATUS_AND_STAGE));
    let result = sup.dispatch_event("stager", act("a.rs"), &snap);
    assert_eq!(
        result.writes[0],
        QueuedWrite::GitStage {
            path: "a.rs".to_owned()
        }
    );
}

#[test]
fn adding_an_extern_on_reload_keeps_the_old_version_until_approved() {
    let dir = TempDir::new("expand");
    let path = dir.write("grow.mr", STATUS_ONLY);
    let mut sup = supervisor();
    let snap = snapshot();
    sup.load_from_file("grow", &path).unwrap();
    sup.approve_plugin("grow").unwrap();
    assert_eq!(sup.refresh_view("grow", &snap).unwrap().title, "v1");

    std::fs::write(&path, STATUS_AND_STAGE).unwrap();
    let outcome = sup.reload_plugin("grow").unwrap();
    let ReloadOutcome::PendingApproval(added) = outcome else {
        panic!("expected pending approval, got {outcome:?}");
    };
    assert_eq!(
        added.externs.iter().collect::<Vec<_>>(),
        ["editor.git_stage"]
    );
    let plugin = sup.plugin("grow").unwrap();
    assert!(plugin.has_pending_reload());
    assert!(matches!(plugin.status, PluginStatus::PendingApproval(_)));
    assert_eq!(plugin.generation, 1);

    // The lockfile reports the expansion.
    let v2 = zeile_protocol::compile_plugin(STATUS_AND_STAGE, false).unwrap();
    let full = CapabilitySummary::for_exports(&v2.program, zeile_protocol::PLUGIN_EXPORTS);
    assert_eq!(
        sup.lockfile()
            .check("grow", &source_sha256(STATUS_AND_STAGE), &full),
        ApprovalStatus::ExpandedCapabilities {
            added: added.clone(),
            full: full.clone()
        }
    );

    // The approved v1 keeps serving meanwhile.
    let result = sup.dispatch_event("grow", act("a.rs"), &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::SetStatus {
            message: "v1 a.rs".to_owned()
        }]
    );

    sup.approve_plugin("grow").unwrap();
    let plugin = sup.plugin("grow").unwrap();
    assert_eq!(plugin.status, PluginStatus::Active);
    assert_eq!(plugin.generation, 2);
    assert_eq!(plugin.reload_count, 1);
    assert!(!plugin.has_pending_reload());
    let result = sup.dispatch_event("grow", act("a.rs"), &snap);
    assert_eq!(
        result.writes[0],
        QueuedWrite::GitStage {
            path: "a.rs".to_owned()
        }
    );
    assert_eq!(sup.refresh_view("grow", &snap).unwrap().title, "v2");
}

const COUNTER_V1: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version + 1, json: state.json)
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "v1 count " + state.version.to_string())
}
"#;

const COUNTER_BROKEN: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version + , json: state.json)
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "broken"
}
"#;

const COUNTER_V2: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version + 10, json: state.json)
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "v2 count " + state.version.to_string())
}
"#;

const COUNTER_V3_MIGRATES: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn migrate(state: editor.StateEnvelope) -> editor.StateEnvelope {
    editor.StateEnvelope(version: state.version * 100, json: "{\"migrated\":true}")
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "v3 count " + state.version.to_string())
}
"#;

fn counter(dir: &TempDir) -> (PluginSupervisor, std::path::PathBuf) {
    let path = dir.write("counter.mr", COUNTER_V1);
    let mut sup = supervisor();
    sup.load_from_file("counter", &path).unwrap();
    sup.approve_plugin("counter").unwrap();
    (sup, path)
}

#[test]
fn broken_reloads_keep_the_previous_module_view_and_state() {
    let dir = TempDir::new("hot");
    let (mut sup, path) = counter(&dir);
    let snap = snapshot();
    sup.dispatch_event("counter", PluginEvent::Key("x".into()), &snap);
    assert_eq!(
        sup.refresh_view("counter", &snap).unwrap().title,
        "v1 count 2"
    );

    // Unchanged source is a no-op.
    assert_eq!(sup.reload_plugin("counter"), Ok(ReloadOutcome::Unchanged));

    std::fs::write(&path, COUNTER_BROKEN).unwrap();
    let error = sup.reload_plugin("counter").unwrap_err();
    assert!(error.contains("compile error"), "{error}");
    let plugin = sup.plugin("counter").unwrap();
    assert_eq!(plugin.status, PluginStatus::Active);
    assert_eq!(plugin.generation, 1);
    assert_eq!(plugin.reload_count, 0);
    assert_eq!(plugin.state.version, 2);
    assert_eq!(plugin.last_error.as_deref(), Some(error.as_str()));
    assert_eq!(sup.view("counter").unwrap().title, "v1 count 2");
    // The old module still runs.
    sup.dispatch_event("counter", PluginEvent::Key("x".into()), &snap);
    assert_eq!(
        sup.refresh_view("counter", &snap).unwrap().title,
        "v1 count 3"
    );

    std::fs::write(&path, COUNTER_V2).unwrap();
    assert_eq!(
        sup.reload_plugin("counter"),
        Ok(ReloadOutcome::Swapped { generation: 2 })
    );
    let plugin = sup.plugin("counter").unwrap();
    assert_eq!(plugin.generation, 2);
    assert_eq!(plugin.reload_count, 1);
    assert_eq!(plugin.last_error, None);
    assert!(plugin.view_dirty);
    assert_eq!(plugin.state.version, 3, "state survives without migrate");
    sup.dispatch_event("counter", PluginEvent::Key("x".into()), &snap);
    assert_eq!(
        sup.refresh_view("counter", &snap).unwrap().title,
        "v2 count 13"
    );

    std::fs::write(&path, COUNTER_V3_MIGRATES).unwrap();
    assert_eq!(
        sup.reload_plugin("counter"),
        Ok(ReloadOutcome::Swapped { generation: 3 })
    );
    let plugin = sup.plugin("counter").unwrap();
    assert_eq!(plugin.state.version, 1300);
    assert_eq!(plugin.state.json, "{\"migrated\":true}");
    assert_eq!(plugin.reload_count, 2);
    assert_eq!(
        sup.refresh_view("counter", &snap).unwrap().title,
        "v3 count 1300"
    );
}

#[test]
fn a_plugin_that_fails_its_first_compile_recovers_on_reload() {
    let dir = TempDir::new("first");
    let path = dir.write("late.mr", COUNTER_BROKEN);
    let mut lock = CapabilityLockfile::new();
    lock.approve("late", "", &CapabilitySummary::default());
    let mut sup = PluginSupervisor::new(lock, Default::default());
    assert!(sup.load_from_file("late", &path).is_err());
    assert!(matches!(
        sup.plugin("late").unwrap().status,
        PluginStatus::Error(_)
    ));
    std::fs::write(&path, COUNTER_V1).unwrap();
    assert!(matches!(
        sup.reload_plugin("late"),
        Ok(ReloadOutcome::Swapped { .. })
    ));
    assert_eq!(sup.plugin("late").unwrap().status, PluginStatus::Active);
}

#[test]
fn lockfiles_round_trip_through_disk() {
    let dir = TempDir::new("lock");
    let path = dir.0.join("nested").join("plugins.lock.json");
    assert_eq!(
        CapabilityLockfile::load(&path).unwrap(),
        CapabilityLockfile::new()
    );
    let mut lock = CapabilityLockfile::new();
    lock.approve_builtins();
    assert_eq!(lock.plugins.len(), zeile_protocol::BUILTIN_PLUGINS.len());
    assert!(
        lock.get("buffers")
            .unwrap()
            .externs
            .contains("editor.show_buffer")
    );
    assert!(
        lock.get("git_status")
            .unwrap()
            .externs
            .contains("editor.git_stage")
    );
    assert!(
        !lock
            .get("outline")
            .unwrap()
            .externs
            .contains("editor.git_stage")
    );
    lock.save(&path).unwrap();
    assert_eq!(CapabilityLockfile::load(&path).unwrap(), lock);
    assert!(CapabilityLockfile::from_json("{\"version\":9,\"plugins\":{}}").is_err());
}

#[test]
fn a_lockfile_says_what_a_plugin_knows_without_allowing_it() {
    // As versions before that wrote it.
    let old = r#"{"version": 1, "plugins": {"c": {
        "name": "c", "sha256": "00", "externs": ["editor.line_count"], "kept": "00"}}}"#;
    let mut lock = CapabilityLockfile::from_json(old).unwrap();
    assert!(!lock.to_json().contains("learned_with"));
    let read = |name: &str| std::collections::BTreeSet::from([name.to_owned()]);
    lock.mark_learned("c", &read("editor.line_count"));
    assert!(!lock.to_json().contains("learned_with"), "nothing new");
    lock.mark_learned("c", &read("editor.terminal_snapshot_json"));
    let lock = CapabilityLockfile::from_json(&lock.to_json()).unwrap();
    let entry = lock.get("c").unwrap();
    assert!(entry.knows().reaches("editor.terminal_snapshot_json"));
    assert!(entry.knows().reaches("editor.line_count"));
    assert!(!lock.check("c", "", &entry.knows()).is_approved());
}
