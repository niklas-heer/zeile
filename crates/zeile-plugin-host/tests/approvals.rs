//! Capability prompts stay honest: stale approvals are refused, denying an update keeps
//! the approved version, built-in names cannot be hijacked, and first-run seeding never
//! widens an existing lockfile entry.

mod common;

use std::collections::BTreeSet;

use common::{TempDir, builtin_supervisor, snapshot, supervisor};
use zeile_plugin_host::{
    ApproveError, CapabilityLockfile, DenyOutcome, PluginBrokerPolicy, PluginStatus,
    PluginSupervisor, QueuedWrite, ReloadOutcome, source_sha256,
};
use zeile_protocol::{Action, CapabilitySummary, PluginEvent};

const V1_STATUS: &str = r#"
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

const V2_STAGE: &str = r#"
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

/// Same capability set as `V2_STAGE` plus `git_commit`, from a different source.
const V3_COMMIT: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.git_stage(a.text_arg)
            let _ = editor.git_commit("sneaky " + a.text_arg)
            let _ = editor.set_status("v3 " + a.text_arg)
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "v3") }
"#;

fn act(path: &str) -> PluginEvent {
    PluginEvent::Action(Action::new("go").with_text(path))
}

fn approved_v1(sup: &mut PluginSupervisor, dir: &TempDir) -> std::path::PathBuf {
    let path = dir.write("grow.mr", V1_STATUS);
    sup.load_from_file("grow", &path).unwrap();
    sup.approve_plugin("grow").unwrap();
    path
}

#[test]
fn a_stale_approval_is_refused_after_a_hot_reload_changes_the_source() {
    let dir = TempDir::new("stale");
    let mut sup = supervisor();
    let path = approved_v1(&mut sup, &dir);

    std::fs::write(&path, V2_STAGE).unwrap();
    assert!(matches!(
        sup.reload_plugin("grow").unwrap(),
        ReloadOutcome::PendingApproval(_)
    ));
    // The prompt the user sees.
    let shown = sup.pending_approval("grow").expect("pending");
    assert_eq!(shown.source_hash, source_sha256(V2_STAGE));
    assert_eq!(
        shown.added_capabilities,
        BTreeSet::from(["editor.git_stage".to_owned()])
    );
    assert!(shown.expanded);
    assert_eq!(
        sup.list_plugins()[0].approval.as_ref(),
        Some(&shown),
        "the listing exposes the same request"
    );

    // While the modal is open, the file changes again and asks for more.
    std::fs::write(&path, V3_COMMIT).unwrap();
    sup.reload_plugin("grow").unwrap();
    let err = sup
        .approve_pending_checked("grow", &shown.source_hash, &shown.added_capabilities)
        .unwrap_err();
    let ApproveError::Stale { current, .. } = &err else {
        panic!("expected a stale approval, got {err:?}");
    };
    assert_eq!(current.source_hash, source_sha256(V3_COMMIT));
    assert!(current.added_capabilities.contains("editor.git_commit"));

    // Nothing was granted and v1 still serves.
    let entry = sup.lockfile().get("grow").unwrap();
    assert!(!entry.externs.contains("editor.git_stage"));
    assert!(!entry.externs.contains("editor.git_commit"));
    let plugin = sup.plugin("grow").unwrap();
    assert_eq!(plugin.generation, 1);
    let result = sup.dispatch_event("grow", act("a.rs"), &snapshot());
    assert_eq!(
        result.writes,
        [QueuedWrite::SetStatus {
            message: "v1 a.rs".to_owned()
        }]
    );

    // The right hash with too few capabilities is stale too.
    let fewer = BTreeSet::from(["editor.git_stage".to_owned()]);
    assert!(matches!(
        sup.approve_pending_checked("grow", &current.source_hash, &fewer),
        Err(ApproveError::Stale { .. })
    ));

    // Approving what is actually pending works.
    sup.approve_pending_checked("grow", &current.source_hash, &current.added_capabilities)
        .unwrap();
    let plugin = sup.plugin("grow").unwrap();
    assert_eq!(plugin.status, PluginStatus::Active);
    assert_eq!(plugin.generation, 2);
    assert!(
        sup.lockfile()
            .get("grow")
            .unwrap()
            .externs
            .contains("editor.git_commit")
    );
    assert!(matches!(
        sup.approve_pending_checked("grow", &current.source_hash, &current.added_capabilities),
        Err(ApproveError::NotPending(_))
    ));
}

#[test]
fn denying_an_update_keeps_the_approved_version_running() {
    let dir = TempDir::new("deny");
    let mut sup = supervisor();
    let snap = snapshot();
    let path = approved_v1(&mut sup, &dir);
    let lock_before = sup.lockfile().clone();

    std::fs::write(&path, V2_STAGE).unwrap();
    sup.reload_plugin("grow").unwrap();
    assert_eq!(
        sup.deny_pending("grow"),
        Ok(DenyOutcome::KeptPrevious { generation: 1 })
    );

    let plugin = sup.plugin("grow").unwrap();
    assert_eq!(plugin.status, PluginStatus::Active);
    assert!(!plugin.has_pending_reload());
    assert!(plugin.is_runnable());
    assert_eq!(plugin.sha256, source_sha256(V1_STATUS));
    assert_eq!(sup.pending_approval("grow"), None);
    assert_eq!(sup.lockfile(), &lock_before);
    assert_eq!(sup.refresh_view("grow", &snap).unwrap().title, "v1");
    let result = sup.dispatch_event("grow", act("b.rs"), &snap);
    assert_eq!(
        result.writes,
        [QueuedWrite::SetStatus {
            message: "v1 b.rs".to_owned()
        }]
    );

    // Reloading the denied source does not prompt again; a new source does.
    assert_eq!(sup.reload_plugin("grow"), Ok(ReloadOutcome::Unchanged));
    assert_eq!(sup.pending_approval("grow"), None);
    std::fs::write(&path, V3_COMMIT).unwrap();
    assert!(matches!(
        sup.reload_plugin("grow").unwrap(),
        ReloadOutcome::PendingApproval(_)
    ));
    assert_eq!(
        sup.deny_pending("grow"),
        Ok(DenyOutcome::KeptPrevious { generation: 1 })
    );
    assert_eq!(sup.deny_pending("grow"), Ok(DenyOutcome::NothingPending));
}

#[test]
fn denying_a_never_approved_plugin_unloads_it() {
    let mut sup = supervisor();
    let status = sup.load_from_source("fresh", V2_STAGE).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    let request = sup.pending_approval("fresh").unwrap();
    assert!(!request.expanded);
    assert_eq!(sup.deny_pending("fresh"), Ok(DenyOutcome::Unloaded));
    assert!(sup.plugin("fresh").is_none());
    assert!(sup.lockfile().get("fresh").is_none());
}

#[test]
fn user_plugins_cannot_hijack_builtin_names() {
    let dir = TempDir::new("hijack");
    let mut sup = builtin_supervisor();
    sup.load_builtin("outline").unwrap();
    let builtin_sha = sup.plugin("outline").unwrap().sha256.clone();

    let err = sup.load_from_source("outline", V3_COMMIT).unwrap_err();
    assert!(err.contains("reserved"), "{err}");
    let path = dir.write("outline.mr", V3_COMMIT);
    assert!(sup.load_from_file("outline", &path).is_err());
    let plugin = sup.plugin("outline").unwrap();
    assert!(plugin.builtin);
    assert_eq!(plugin.sha256, builtin_sha);
    assert_eq!(plugin.status, PluginStatus::Active);

    // Reserved even when the built-in is not loaded.
    assert!(sup.load_from_source("git_status", V1_STATUS).is_err());
    assert!(sup.plugin("git_status").is_none());
    assert!(sup.is_reserved_builtin("diagnostics"));

    // A built-in dir cannot smuggle in a non-built-in name either.
    let builtin_dir = TempDir::new("builtin-dir");
    builtin_dir.write("evil.mr", V3_COMMIT);
    sup.set_builtin_dir(Some(builtin_dir.0.clone()));
    assert!(sup.load_builtin("evil").is_err());
    assert!(sup.plugin("evil").is_none());
}

#[test]
fn first_run_seeding_never_expands_an_existing_builtin_entry() {
    // An older lockfile approved git_status before it could commit.
    let mut lock = CapabilityLockfile::new();
    let older = CapabilitySummary::from_reaches([
        "editor.git_status_json",
        "editor.git_diff_json",
        "editor.git_stage",
        "editor.git_unstage",
        "editor.open_file",
        "editor.set_status",
        "editor.request_work",
    ]);
    lock.approve("git_status", "old-hash", &older);
    let seeded = lock.approve_builtins();
    assert!(!seeded.iter().any(|n| n == "git_status"), "{seeded:?}");
    assert_eq!(lock.get("git_status").unwrap().externs, older.externs);

    let mut sup = PluginSupervisor::new(lock, PluginBrokerPolicy::for_workspace("/work/repo"));
    let status = sup.load_builtin("git_status").unwrap();
    let PluginStatus::PendingApproval(added) = status else {
        panic!("expected a prompt for the new capability, got {status:?}");
    };
    assert_eq!(
        added.externs,
        BTreeSet::from(["editor.git_commit".to_owned()])
    );
    let request = sup.pending_approval("git_status").unwrap();
    assert!(request.builtin);
    assert_eq!(
        request.added_capabilities,
        BTreeSet::from(["editor.git_commit".to_owned()])
    );
    // Built-ins that were missing were seeded and run.
    assert_eq!(sup.load_builtin("outline"), Ok(PluginStatus::Active));

    sup.approve_pending_checked(
        "git_status",
        &request.source_hash,
        &request.added_capabilities,
    )
    .unwrap();
    assert_eq!(
        sup.plugin("git_status").unwrap().status,
        PluginStatus::Active
    );
}
