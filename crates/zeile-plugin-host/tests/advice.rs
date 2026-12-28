//! Command advice runner, circuit breaker, declared reaches, free keys, and authoring checks.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{TempDir, snapshot, supervisor};
use zeile_core::{Keymap, KeymapPreset};
use zeile_plugin_host::authoring::{
    AuthoringMessage, KeysOver, MessageKind, PreviewSession, check_source, check_source_over,
};
use zeile_plugin_host::{
    ADVICE_FAULT_LIMIT, ADVICE_FUEL, ADVICE_WALL, AdviceLimits, ApprovalStatus, CapabilityLockfile,
    LiveCommit, PluginBrokerPolicy, PluginStatus, PluginSupervisor, PolicyViolation, QueuedWrite,
    ReloadCommit, ReloadOutcome, diff_plugin_capabilities, eval_live, prepare,
};
use zeile_protocol::live::{LiveHealth, LiveScope};
use zeile_protocol::{Action, CapabilityKind, CapabilitySummary, PluginEvent};

const ADVICE_SRC: &str = r#"
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["act": "Run action"],
        keys: ["g a": "act"],
        advice: [
            editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "replace"),
        ],
    )
}

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "init") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "ok" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "ok ")
            let _ = editor.set_status("ran")
            editor.StateEnvelope(version: state.version + 1, json: "ok")
        } else if a.name == "call_orig" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "pre ")
            let first = editor.call_original()
            let second = editor.call_original()
            editor.StateEnvelope(
                version: state.version + 1,
                json: (if first { "1" } else { "0" }) + ":" + (if second { "1" } else { "0" }),
            )
        } else if a.name == "trap" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "rolled back")
            let _ = editor.set_status("should vanish")
            let _ = editor.notify("info", "Nope", "", "")
            let zero = state.version - state.version
            editor.StateEnvelope(version: 1 / zero, json: "bad")
        } else if a.name == "spin" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "rolled back")
            let _ = editor.set_status("should vanish")
            let mut i = 0
            while i >= 0 {
                i = i + 1
            }
            editor.StateEnvelope(version: state.version + 1, json: "never")
        } else {
            state
        },
        _ => state,
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let orig = editor.call_original()
    editor.PluginView(title: if orig { "orig" } else { "no-orig" })
}
"#;

/// The normal limits with time to spare: a busy machine must not decide what tests see.
fn unhurried() -> AdviceLimits {
    AdviceLimits {
        wall: Duration::from_secs(20),
        ..AdviceLimits::default()
    }
}

fn loaded_advice() -> PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source("adv", ADVICE_SRC).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    sup.approve_plugin("adv").unwrap();
    sup
}

#[test]
fn advice_defaults_match_budget() {
    let limits = AdviceLimits::default();
    assert_eq!(limits.fuel, ADVICE_FUEL);
    assert_eq!(limits.fuel, 50_000);
    assert_eq!(limits.wall, ADVICE_WALL);
    assert_eq!(limits.wall, Duration::from_millis(2));
    assert!(!limits.allow_original);
}

#[test]
fn advice_rolls_back_state_and_writes_on_trap_fuel_end_and_wall_timeout() {
    let snap = snapshot();

    // 1. Trap rolls back writes, toasts, and state; `instead` falls back to original.
    let mut sup = loaded_advice();
    let run = sup.dispatch_advice(
        "adv",
        &Action::new("trap"),
        &snap,
        AdviceLimits {
            allow_original: true,
            ..unhurried()
        },
    );
    assert!(run.result.error.is_some());
    assert!(run.result.writes.is_empty());
    assert!(run.result.toasts.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 1);
    assert_eq!(sup.plugin("adv").unwrap().state.json, "init");

    // 2. Fuel exhaustion rolls back writes and state.
    let mut sup = loaded_advice();
    let run = sup.dispatch_advice(
        "adv",
        &Action::new("spin"),
        &snap,
        AdviceLimits {
            fuel: 5_000,
            wall: Duration::from_secs(5),
            allow_original: true,
        },
    );
    let err = run.result.error.expect("fuel error");
    assert!(err.to_lowercase().contains("fuel"), "{err}");
    assert!(run.result.writes.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 1);

    // 3. Wall-clock timeout stops an endless loop within ~2 ms plus one slice (generous bound).
    let mut sup = loaded_advice();
    let run = sup.dispatch_advice(
        "adv",
        &Action::new("spin"),
        &snap,
        AdviceLimits {
            fuel: 50_000_000,
            wall: Duration::from_millis(2),
            allow_original: true,
        },
    );
    let err = run.result.error.expect("wall timeout");
    assert!(err.contains("wall limit"), "{err}");
    assert!(run.result.writes.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 1);
    assert!(
        run.took < Duration::from_millis(100),
        "endless loop took too long: {:?}",
        run.took
    );

    // The VM session stays healthy after a wall timeout.
    let ok = sup.dispatch_advice(
        "adv",
        &Action::new("ok"),
        &snap,
        AdviceLimits {
            allow_original: false,
            ..unhurried()
        },
    );
    assert_eq!(ok.result.error, None);
    assert!(!ok.call_original);
    assert_eq!(ok.result.writes.len(), 2);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 2);
}

#[test]
fn call_original_succeeds_once_and_only_where_allowed() {
    let snap = snapshot();
    let mut sup = loaded_advice();

    // Allowed (`instead`): first call succeeds, second returns false, CallOriginal is stripped from writes.
    let run = sup.dispatch_advice(
        "adv",
        &Action::new("call_orig"),
        &snap,
        AdviceLimits {
            allow_original: true,
            ..unhurried()
        },
    );
    assert_eq!(run.result.error, None);
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.json, "1:0");
    assert_eq!(run.result.writes.len(), 1);
    assert!(
        run.result
            .writes
            .iter()
            .all(|w| !matches!(w, QueuedWrite::CallOriginal))
    );
    assert_eq!(
        run.result.rejected,
        [PolicyViolation::DuplicateCallOriginal]
    );

    // Disallowed (`before` / `after`): broker answers false both times.
    let run = sup.dispatch_advice(
        "adv",
        &Action::new("call_orig"),
        &snap,
        AdviceLimits {
            allow_original: false,
            ..unhurried()
        },
    );
    assert_eq!(run.result.error, None);
    assert!(!run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.json, "0:0");
    assert_eq!(
        run.result.rejected,
        [
            PolicyViolation::CallOriginalNotAllowed,
            PolicyViolation::CallOriginalNotAllowed,
        ]
    );

    // Normal event: broker answers false.
    let ev = sup.dispatch_event("adv", PluginEvent::Action(Action::new("call_orig")), &snap);
    assert_eq!(ev.error, None);
    assert_eq!(sup.plugin("adv").unwrap().state.json, "0:0");
    assert!(
        ev.writes
            .iter()
            .all(|w| !matches!(w, QueuedWrite::CallOriginal))
    );

    // Hook / signal: broker answers false.
    let hook = sup.dispatch_hook("adv", Action::new("call_orig"), &snap);
    assert_eq!(hook.error, None);
    assert_eq!(sup.plugin("adv").unwrap().state.json, "0:0");

    // View: broker answers false.
    let view = sup.refresh_view("adv", &snap).unwrap();
    assert_eq!(view.title, "no-orig");

    // Eval: broker answers false.
    let eval_job = sup
        .eval_job(
            "s",
            LiveScope::Interface,
            None,
            "editor.call_original()",
            snap.clone(),
        )
        .unwrap();
    let evaluated = eval_live(&eval_job).unwrap();
    assert!(evaluated.starts_with("false : Bool"), "{evaluated}");
}

#[test]
fn advice_skips_when_busy_held_or_unapproved() {
    let snap = snapshot();
    let instead = AdviceLimits {
        allow_original: true,
        ..unhurried()
    };

    // Unapproved plugin skips and counts as run original.
    let mut sup = supervisor();
    sup.load_from_source("adv", ADVICE_SRC).unwrap();
    assert!(!sup.advice_enabled("adv"));
    let run = sup.dispatch_advice("adv", &Action::new("ok"), &snap, instead);
    assert_eq!(run.result.error, None);
    assert!(run.result.writes.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().run_count, 0);

    // Approved, then marked busy: skips without running or faulting.
    sup.approve_plugin("adv").unwrap();
    assert!(sup.advice_enabled("adv"));
    sup.set_busy("adv", true);
    assert!(sup.is_busy("adv"));
    let run = sup.dispatch_advice("adv", &Action::new("ok"), &snap, instead);
    assert_eq!(run.result.error, None);
    assert!(run.result.writes.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 1);
    sup.set_busy("adv", false);

    // Live module that becomes held (grants forgotten / scope narrowed): skips.
    let mut sup = supervisor();
    let job = sup
        .live_job(
            "s",
            "m",
            ADVICE_SRC.to_owned(),
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    assert!(matches!(
        sup.commit_live(prepared, None, String::new()).unwrap(),
        LiveCommit::Done(_)
    ));
    let req = sup.pending_approval("live_m").unwrap();
    let start_job = sup
        .approve_pending_job(
            "live_m",
            &req.source_hash,
            &req.added_capabilities,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(start_job).unwrap();
    assert!(matches!(
        sup.commit_live(prepared, None, String::new()).unwrap(),
        LiveCommit::Done(_)
    ));
    assert!(sup.advice_enabled("live_m"));

    sup.forget_live_grants("s");
    sup.set_live_scope("s", LiveScope::Interface);
    assert!(sup.plugin("live_m").unwrap().is_held());
    assert!(!sup.advice_enabled("live_m"));
    let run = sup.dispatch_advice("live_m", &Action::new("ok"), &snap, instead);
    assert_eq!(run.result.error, None);
    assert!(run.result.writes.is_empty());
    assert!(run.call_original);
    assert_eq!(sup.plugin("live_m").unwrap().state.version, 1);
}

#[test]
fn advice_breaker_switches_off_after_three_faults_and_resets_on_source_change() {
    let dir = TempDir::new("advice-breaker");
    let path = dir.write("adv.mr", ADVICE_SRC);
    let snap = snapshot();
    let mut sup = supervisor();
    sup.load_from_file("adv", &path).unwrap();
    sup.approve_plugin("adv").unwrap();

    // Non-advice faults do not count toward the advice breaker.
    for _ in 0..5 {
        let ev = sup.dispatch_event("adv", PluginEvent::Action(Action::new("trap")), &snap);
        assert!(ev.error.is_some());
    }
    assert!(sup.advice_enabled("adv"));

    let instead = AdviceLimits {
        allow_original: true,
        ..unhurried()
    };

    // Faults 1 and 2: advice stays enabled, no notice toast yet.
    for _ in 1..ADVICE_FAULT_LIMIT {
        let run = sup.dispatch_advice("adv", &Action::new("trap"), &snap, instead);
        assert!(run.result.error.is_some());
        assert!(run.result.toasts.is_empty());
        assert!(run.call_original);
        assert!(sup.advice_enabled("adv"));
    }

    // Fault 3 within 5 s: switches off advice and emits ONE warning toast.
    let run = sup.dispatch_advice("adv", &Action::new("trap"), &snap, instead);
    assert!(run.result.error.is_some());
    assert!(run.call_original);
    assert!(!sup.advice_enabled("adv"));
    assert_eq!(run.result.toasts.len(), 1);
    assert_eq!(run.result.toasts[0].severity, "warning");
    assert!(run.result.toasts[0].title.contains("adv"));

    // Subsequent advice calls skip without running or emitting another notice.
    let runs_before = sup.plugin("adv").unwrap().run_count;
    let skipped = sup.dispatch_advice("adv", &Action::new("ok"), &snap, instead);
    assert_eq!(skipped.result.error, None);
    assert!(skipped.result.writes.is_empty());
    assert!(skipped.result.toasts.is_empty());
    assert!(skipped.call_original);
    assert_eq!(sup.plugin("adv").unwrap().run_count, runs_before);

    // Reloading unchanged source keeps advice disabled.
    assert_eq!(sup.reload_plugin("adv").unwrap(), ReloadOutcome::Unchanged);
    assert!(!sup.advice_enabled("adv"));

    // Changing the source and reloading re-enables advice.
    let fixed = ADVICE_SRC.replace("\"ran\"", "\"fixed\"");
    std::fs::write(&path, fixed).unwrap();
    assert!(matches!(
        sup.reload_plugin("adv").unwrap(),
        ReloadOutcome::Swapped { .. }
    ));
    assert!(sup.advice_enabled("adv"));
    let ok = sup.dispatch_advice("adv", &Action::new("ok"), &snap, instead);
    assert_eq!(ok.result.error, None);
    assert!(!ok.call_original);
    assert_eq!(ok.result.writes.len(), 2);
}

#[test]
fn approvals_include_declared_keys_and_advice_and_old_lockfiles_keep_working() {
    let dir = TempDir::new("declared-approvals");
    let plain = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.set_status("hi")
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "p") }
"#;
    // An old lockfile JSON with no keys/advice entries still approves a plugin that declares nothing.
    let old_lock_json = r#"{
        "version": 1,
        "plugins": {
            "p": {
                "name": "p",
                "sha256": "old-hash",
                "externs": ["editor.set_status"]
            }
        }
    }"#;
    let lock = CapabilityLockfile::from_json(old_lock_json).unwrap();
    let mut sup = PluginSupervisor::new(lock, PluginBrokerPolicy::for_workspace("/work/repo"));
    let path = dir.write("p.mr", plain);
    assert_eq!(
        sup.load_from_file("p", &path).unwrap(),
        PluginStatus::Active
    );

    // Adding a key asks for approval.
    let one_key = format!(
        r#"
import editor
pub pure fn extensions() -> editor.Extensions {{
    editor.Extensions(keys: ["insert:C-j": "move_down"])
}}
{}
"#,
        plain.replace("import editor", "")
    );
    std::fs::write(&path, &one_key).unwrap();
    let ReloadOutcome::PendingApproval(added) = sup.reload_plugin("p").unwrap() else {
        panic!("expected PendingApproval after adding a key");
    };
    assert_eq!(
        added.externs,
        BTreeSet::from(["keys:insert:C-j => move_down".to_owned()])
    );
    assert!(added.has(CapabilityKind::BindKeys));
    let req = sup.pending_approval("p").unwrap();
    sup.approve_pending_checked("p", &req.source_hash, &req.added_capabilities)
        .unwrap();

    // Adding ONE more key asks again for only the new key.
    let two_keys = one_key.replace(
        r#"["insert:C-j": "move_down"]"#,
        r#"["insert:C-j": "move_down", "g x": "undo"]"#,
    );
    std::fs::write(&path, &two_keys).unwrap();
    let ReloadOutcome::PendingApproval(added) = sup.reload_plugin("p").unwrap() else {
        panic!("expected PendingApproval after adding second key");
    };
    assert_eq!(
        added.externs,
        BTreeSet::from(["keys:g x => undo".to_owned()])
    );

    // Capability diff (ReachSnapshot) also reports declared reaches.
    let diff = diff_plugin_capabilities(&one_key, &two_keys).unwrap();
    assert_eq!(diff.added_externs, ["keys:g x => undo".to_owned()]);
    assert!(diff.needs_approval() && diff.widens);

    // A key that runs another command of Zeile than the person agreed to asks again.
    let closes = two_keys.replace(r#""g x": "undo""#, r#""g x": "close_buffer_force""#);
    let diff = diff_plugin_capabilities(&two_keys, &closes).unwrap();
    assert_eq!(diff.added_externs, ["keys:g x => close_buffer_force"]);
    assert!(diff.needs_approval());

    // Lockfile round-trips declared reaches cleanly.
    let saved = sup.lockfile().to_json();
    let reloaded = CapabilityLockfile::from_json(&saved).unwrap();
    assert_eq!(
        reloaded.check(
            "p",
            "any",
            &CapabilitySummary::from_reaches(["editor.set_status", "keys:insert:C-j => move_down"])
        ),
        ApprovalStatus::Approved
    );
}

#[test]
fn live_free_keys_skip_prompt_but_remain_in_capabilities() {
    let snap = snapshot();
    let src = r#"
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["hi": "Say hi"],
        keys: ["g x": "hi"],
    )
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "hi" {
            editor.StateEnvelope(version: state.version + 1, json: "hi")
        } else {
            state
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "k") }
"#;

    // Without free keys, binding `g x` asks for approval.
    let mut sup = supervisor();
    let job = sup
        .live_job(
            "s",
            "k",
            src.to_owned(),
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    assert!(prepared.needs_approval());
    let LiveCommit::Done(module) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("expected Done");
    };
    assert!(matches!(module.health, LiveHealth::NeedsApproval { .. }));
    assert_eq!(
        sup.pending_approval("live_k").unwrap().added_capabilities,
        BTreeSet::from(["keys:g x".to_owned()])
    );

    // With `keys:g x` marked free, no prompt is shown, yet capabilities still record it.
    let mut sup = supervisor();
    sup.set_live_free_keys(BTreeSet::from(["keys:g x".to_owned()]));
    let job = sup
        .live_job(
            "s",
            "k",
            src.to_owned(),
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    assert!(!prepared.needs_approval());
    let LiveCommit::Done(module) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("expected Done");
    };
    assert_eq!(module.health, LiveHealth::Running);
    assert_eq!(sup.pending_approval("live_k"), None);
    let plugin = sup.plugin("live_k").unwrap();
    assert!(plugin.is_runnable());
    assert!(!plugin.is_held());
    assert!(plugin.capabilities.reaches("keys:g x"));
    assert!(plugin.capabilities.has(CapabilityKind::BindKeys));
    assert!(plugin.live().unwrap().knows.contains("keys:g x"));

    // `declared_actions` knows the command named by `keys`, so `send_live` accepts it.
    sup.send_live("s", "k", Action::new("hi"), &snap).unwrap();
    assert_eq!(sup.plugin("live_k").unwrap().state.version, 2);

    // Mixing one free key and one occupied key asks ONLY for the occupied key.
    let mixed = src.replace(r#"["g x": "hi"]"#, r#"["g x": "hi", "j": "move_down"]"#);
    let mut sup = supervisor();
    let job = sup
        .live_job(
            "s",
            "m",
            mixed,
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap()
        .with_free_keys(BTreeSet::from(["keys:g x".to_owned()]));
    let prepared = prepare(job).unwrap();
    assert!(prepared.needs_approval());
    let LiveCommit::Done(_) = sup.commit_live(prepared, None, String::new()).unwrap() else {
        panic!("expected Done");
    };
    let req = sup.pending_approval("live_m").unwrap();
    assert_eq!(
        req.added_capabilities,
        BTreeSet::from(["keys:j => move_down".to_owned()])
    );
    assert!(req.capabilities.reaches("keys:g x"));
    assert!(req.capabilities.reaches("keys:j => move_down"));
    // Non-command built-in target `move_down` is not a plugin action; `send_live` rejects it.
    let start_job = sup
        .approve_pending_job(
            "live_m",
            &req.source_hash,
            &req.added_capabilities,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(start_job).unwrap();
    assert!(matches!(
        sup.commit_live(prepared, None, String::new()).unwrap(),
        LiveCommit::Done(_)
    ));
    assert!(
        sup.send_live("s", "m", Action::new("move_down"), &snap)
            .is_err()
    );
    assert!(sup.send_live("s", "m", Action::new("hi"), &snap).is_ok());

    // LiveScope::review_with_free_keys leaves out free keys but keeps non-key reaches.
    let caps = CapabilitySummary::from_reaches([
        "keys:g x".to_owned(),
        "advice:before:delete_line".into(),
    ]);
    let review = LiveScope::Interface.review_with_free_keys(
        &caps,
        &BTreeSet::from(["keys:g x".to_owned(), "advice:before:delete_line".into()]),
    );
    assert!(!review.ask.contains(&CapabilityKind::BindKeys));
    assert!(review.ask.contains(&CapabilityKind::AdviseCommands));
}

#[test]
fn authoring_reports_declared_capabilities_and_unknown_or_sealed_advice() {
    let valid = check_source(ADVICE_SRC, true);
    assert!(valid.ok, "{valid:#?}");
    let cap_lines: Vec<&str> = valid
        .messages
        .iter()
        .filter(|m| m.text.starts_with("capability: "))
        .map(|m| m.text.as_str())
        .collect();
    assert!(
        cap_lines.iter().any(|l| l.contains("Change keys")),
        "{cap_lines:?}"
    );
    assert!(
        cap_lines
            .iter()
            .any(|l| l.contains("Change built-in commands")),
        "{cap_lines:?}"
    );

    // PreviewSession also includes declared reaches in its capabilities.
    let preview = PreviewSession::start(ADVICE_SRC).unwrap();
    assert!(preview.capabilities().reaches("keys:g a"));
    assert!(preview.capabilities().reaches("advice:instead:delete_line"));

    // Unknown command target is an error.
    let unknown = ADVICE_SRC.replace("delete_line", "totally_unknown_cmd");
    let report = check_source(&unknown, false);
    assert!(!report.ok, "{report:#?}");
    assert!(
        report.messages.iter().any(|m| m.error
            && m.text.contains("There is no command")
            && m.text.contains("totally_unknown_cmd")),
        "{report:#?}"
    );

    // So is one with an argument, although a key may run it.
    let argument = ADVICE_SRC.replace("delete_line", "open_plugin_buffer:files");
    let report = check_source(&argument, false);
    let told = |m: &AuthoringMessage| m.error && m.text.contains("open_plugin_buffer:files");
    assert!(
        !report.ok && report.messages.iter().any(told),
        "{report:#?}"
    );

    // Sealed command target is an error.
    for sealed_cmd in ["save", "undo", "quit", "normal_mode"] {
        let sealed = ADVICE_SRC.replace("delete_line", sealed_cmd);
        let report = check_source(&sealed, false);
        assert!(
            !report.ok,
            "expected sealed error for {sealed_cmd}: {report:#?}"
        );
        assert!(
            report
                .messages
                .iter()
                .any(|m| m.error && m.text.contains("sealed") && m.text.contains(sealed_cmd)),
            "{report:#?}"
        );
    }
}

#[test]
fn declared_actions_includes_advice_actions_for_send_live() {
    let snap = snapshot();
    let src = r#"
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(advice: [
        editor.Advice(command: "delete_line", kind: editor.AdviceKind::Before, action: "on_delete"),
    ])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "on_delete" {
            editor.StateEnvelope(version: state.version + 1, json: "advised")
        } else {
            state
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "a") }
"#;
    let mut sup = supervisor();
    let job = sup
        .live_job(
            "s",
            "adv",
            src.to_owned(),
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();
    let req = sup.pending_approval("live_adv").unwrap();
    let start_job = sup
        .approve_pending_job(
            "live_adv",
            &req.source_hash,
            &req.added_capabilities,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(start_job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();

    sup.send_live("s", "adv", Action::new("on_delete"), &snap)
        .unwrap();
    assert_eq!(sup.plugin("live_adv").unwrap().state.version, 2);
}

#[test]
fn advice_does_not_wait_for_in_flight_reload_and_triggers_remigrate() {
    let dir = TempDir::new("advice-reload-race");
    let path = dir.write("adv.mr", ADVICE_SRC);
    let snap = snapshot();
    let mut sup = supervisor();
    sup.load_from_file("adv", &path).unwrap();
    sup.approve_plugin("adv").unwrap();

    // Start preparing a reload on a background worker with changed source.
    let updated = ADVICE_SRC.replace("\"ran\"", "\"reloaded\"");
    std::fs::write(&path, &updated).unwrap();
    let job = sup.reload_job("adv").unwrap();
    let prepared = prepare(job).unwrap();

    // Meanwhile, an advice run executes synchronously on the UI thread and mutates state.
    let run = sup.dispatch_advice("adv", &Action::new("ok"), &snap, unhurried());
    assert_eq!(run.result.error, None);
    assert_eq!(sup.plugin("adv").unwrap().state.version, 2);

    // Committing the in-flight reload notices state_rev moved and asks to re-carry state
    // without losing the advice run's state update.
    let ReloadCommit::Again(retry) = sup.commit_reload(prepared).unwrap() else {
        panic!("expected ReloadCommit::Again after advice mutated state");
    };
    let prepared = prepare(*retry).unwrap();
    let ReloadCommit::Done(ReloadOutcome::Swapped { .. }) = sup.commit_reload(prepared).unwrap()
    else {
        panic!("expected Swapped after retry");
    };
    assert_eq!(sup.plugin("adv").unwrap().state.version, 2);
}

#[test]
fn live_advice_faults_are_counted_apart_from_live_rollback_failures() {
    let snap = snapshot();
    let mut sup = supervisor();
    let job = sup
        .live_job(
            "s",
            "m",
            ADVICE_SRC.to_owned(),
            None,
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();
    let req = sup.pending_approval("live_m").unwrap();
    let start_job = sup
        .approve_pending_job(
            "live_m",
            &req.source_hash,
            &req.added_capabilities,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(start_job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();

    // Three advice faults switch off advice WITHOUT rolling back or taking down the live module.
    let instead = AdviceLimits {
        allow_original: true,
        ..unhurried()
    };
    for _ in 0..ADVICE_FAULT_LIMIT {
        let run = sup.dispatch_advice("live_m", &Action::new("trap"), &snap, instead);
        assert!(run.result.error.is_some());
    }
    assert!(!sup.advice_enabled("live_m"));
    assert!(sup.take_live_rollbacks().is_empty());
    let plugin = sup.plugin("live_m").unwrap();
    assert!(plugin.is_runnable());
    assert_eq!(plugin.live_health(), LiveHealth::Running);

    // Re-putting the exact same source (e.g. different place) does not re-enable advice.
    let job = sup
        .live_job(
            "s",
            "m",
            ADVICE_SRC.to_owned(),
            Some(plugin.generation),
            true,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();
    assert!(!sup.advice_enabled("live_m"));

    // Changing the source re-enables advice.
    let fixed = ADVICE_SRC.replace("\"ran\"", "\"fixed\"");
    let gen_now = sup.plugin("live_m").unwrap().generation;
    let job = sup
        .live_job(
            "s",
            "m",
            fixed,
            Some(gen_now),
            false,
            LiveScope::Interface,
            snap.clone(),
        )
        .unwrap();
    let prepared = prepare(job).unwrap();
    sup.commit_live(prepared, None, String::new()).unwrap();
    assert!(sup.advice_enabled("live_m"));
}

#[test]
fn adding_one_more_advice_entry_asks_for_approval_and_shows_in_impact() {
    let dir = TempDir::new("advice-grow");
    let path = dir.write("adv.mr", ADVICE_SRC);
    let mut sup = supervisor();
    sup.load_from_file("adv", &path).unwrap();
    sup.approve_plugin("adv").unwrap();

    let grown = ADVICE_SRC.replace(
        r#"editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "replace"),"#,
        r#"editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "replace"),
            editor.Advice(command: "move_down", kind: editor.AdviceKind::Before, action: "ok"),"#,
    );
    let impact = sup.analyze_reload_impact("adv", &grown).unwrap();
    assert_eq!(impact.permission_status, "widened");
    assert!(
        impact
            .added_externs
            .contains(&"advice:before:move_down".to_owned()),
        "{impact:?}"
    );

    std::fs::write(&path, &grown).unwrap();
    let ReloadOutcome::PendingApproval(added) = sup.reload_plugin("adv").unwrap() else {
        panic!("expected PendingApproval after adding advice");
    };
    assert_eq!(
        added.externs,
        BTreeSet::from(["advice:before:move_down".to_owned()])
    );
}

#[test]
fn a_check_refuses_keys_that_the_editor_would_not_use() {
    let with = |key: &str, value: &str| {
        ADVICE_SRC.replace(r#""g a""#, &format!(r#"{key:?}: {value:?}, "g a""#))
    };
    assert_ne!(with("g x", "move_down"), ADVICE_SRC, "the source has keys");
    assert!(check_source(&with("g x", "move_down"), false).ok);
    for (key, value, hint) in [
        ("esc", "move_down", "Choose another key"),
        ("u", "move_down", "always works"),
        ("C-nonsense", "move_down", "Write keys as in"),
        ("g x", "nonsense", "api bind"),
    ] {
        let report = check_source(&with(key, value), false);
        assert!(!report.ok, "{key} {value}: {report:#?}");
        let errors: Vec<_> = report.messages.iter().filter(|m| m.error).collect();
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].text.contains(hint), "{}", errors[0].text);
        assert!(errors[0].text.contains(key), "{}", errors[0].text);
    }

    // Only some keymaps save with it: an error for who has one of those, or else a warning.
    let saves = with("insert:C-s", "move_down");
    let warned = |m: &AuthoringMessage| m.kind == MessageKind::Warning && m.text.contains("C-s");
    let report = check_source(&saves, false);
    assert!(
        report.ok && report.messages.iter().any(warned),
        "{report:#?}"
    );
    assert!(report.summary.contains("1 warning"), "{}", report.summary);
    for (home, ok) in [(KeymapPreset::Helix, true), (KeymapPreset::VsCode, false)] {
        let keymap = Keymap::for_preset(home);
        let keys = KeysOver::Person(&keymap);
        let report = check_source_over(&saves, false, &zeile_protocol::NoModules, keys);
        assert_eq!(report.ok, ok, "{home}: {report:#?}");
    }
}
