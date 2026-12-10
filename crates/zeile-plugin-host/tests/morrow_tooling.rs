//! Morrow v0.9 tooling behind the Plugin & Config Inspector: deterministic profiles and
//! flame graphs, regression replays, static capability previews, and sealed plugin state.

mod common;

use common::{builtin_supervisor, snapshot, supervisor, workbench_snapshot};
use zeile_plugin_host::{
    PluginStatus, PluginSupervisor, SEAL_KEY_LEN, SealKey, inspect_sealed_state,
};
use zeile_protocol::{Action, PluginEvent};

const V1: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Key(k) => {
            if k == "trap" {
                let zero = state.json.byte_len() - 2
                return editor.StateEnvelope(version: 10 / zero, json: state.json)
            }
            editor.StateEnvelope(version: state.version + 1, json: state.json)
        },
        _ => state,
    }
}

fn label(n: Int) -> String { "lines " + n.to_string() }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: label(editor.line_count()))
}
"#;

/// Same capabilities, one extra host call in `view`.
const V2_EXTRA_CALL: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let a = editor.line_count()
    let b = editor.line_count()
    editor.PluginView(title: "lines " + (a + b).to_string())
}
"#;

/// Same host calls, much more work.
const V3_SLOWER: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

fn spin(n: Int) -> Int {
    let mut acc = 0
    for i in 0..n {
        acc = acc + i % 7
    }
    acc
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let n = editor.line_count()
    let _ = spin(2000)
    editor.PluginView(title: "lines " + n.to_string())
}
"#;

fn approved(name: &str, source: &str) -> PluginSupervisor {
    let mut sup = supervisor();
    let status = sup.load_from_source(name, source).unwrap();
    assert!(matches!(status, PluginStatus::PendingApproval(_)));
    sup.approve_plugin(name).unwrap();
    sup
}

fn seal_key(id: &str, fill: u8) -> SealKey {
    let mut bytes = [fill; SEAL_KEY_LEN];
    bytes[SEAL_KEY_LEN - 1] = 0x5A;
    SealKey::new(id, bytes).unwrap()
}

#[test]
fn profiles_are_deterministic_with_hotspots_flame_graphs_and_baselines() {
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("agent_studio").unwrap();
    let runs_before = sup.telemetry()[0].run_count;

    let first = sup.profile_plugin("agent_studio", &snap).unwrap();
    assert_eq!(first.plugin, "agent_studio");
    assert_eq!(first.export, "view");
    assert_eq!(first.mode, "replay");
    assert!(first.total_fuel > 0 && first.total_calls > 0 && first.host_calls > 0);
    assert!(!first.hotspots.is_empty());
    assert!(first.hotspots.len() <= zeile_plugin_host::MAX_PROFILE_HOTSPOTS);
    assert!(
        first
            .hotspots
            .windows(2)
            .all(|w| w[0].self_fuel >= w[1].self_fuel),
        "{:?}",
        first.hotspots
    );
    assert!(first.hotspots.iter().all(|h| h.share_pct <= 100));
    assert!(first.hotspots.iter().all(|h| h.total_fuel >= h.self_fuel));
    let html = first.flamegraph_html.as_deref().unwrap();
    assert!(
        html.to_ascii_lowercase().contains("<html"),
        "{}",
        &html[..80]
    );
    assert_eq!(first.baseline, None);
    // Profiling never counts as a plugin run.
    assert_eq!(sup.telemetry()[0].run_count, runs_before);

    // A second profile of the same view is bit-for-bit identical and compares with the first.
    let second = sup.profile_plugin("agent_studio", &snap).unwrap();
    assert_eq!(second.total_fuel, first.total_fuel);
    assert_eq!(second.hotspots, first.hotspots);
    let baseline = second.baseline.unwrap();
    assert!(baseline.same_program);
    assert_eq!(baseline.previous_fuel, first.total_fuel);
    assert_eq!(baseline.fuel_delta, 0);
    assert!(!baseline.fuel_regressed);
    assert!(baseline.regressed_functions.is_empty());

    // The summary serializes for the Inspector.
    let json = serde_json::to_string(&second.hotspots[0]).unwrap();
    assert!(json.contains("\"self_fuel\"") && json.contains("\"share_pct\""));

    assert!(sup.profile_plugin("nope", &snap).is_err());
}

#[test]
fn a_heavier_view_shows_up_as_a_profile_regression() {
    let mut sup = approved("p", V1);
    let snap = snapshot();
    let base = sup.profile_plugin("p", &snap).unwrap();
    assert!(base.hotspots.iter().any(|h| h.function.contains("label")));
    // Same capabilities, so the new version loads without a prompt.
    sup.load_from_source("p", V3_SLOWER).unwrap();
    let head = sup.profile_plugin("p", &snap).unwrap();
    let delta = head.baseline.clone().unwrap();
    assert!(!delta.same_program);
    assert!(delta.fuel_delta > 0 && delta.fuel_regressed, "{delta:?}");
    assert!(
        delta.regressed_functions.iter().any(|f| f.contains("spin")),
        "{delta:?}"
    );
    assert!(delta.fuel_pct.unwrap().starts_with('+'));
    assert!(head.top_hotspot().unwrap().function.contains("spin"));
}

#[test]
fn recorded_runs_profile_offline_including_traps() {
    let mut sup = approved("p", V1);
    let snap = snapshot();
    let result = sup.dispatch_event("p", PluginEvent::Key("trap".to_owned()), &snap);
    assert!(result.error.is_some());
    let run = sup.recent_replays()[0].clone();
    assert!(run.has_transcript && !run.succeeded);
    let profile = sup.profile_recorded(run.id).unwrap();
    assert_eq!(profile.export, "update");
    assert!(profile.outcome.starts_with("trap"), "{}", profile.outcome);
    assert_eq!(profile.flamegraph_html, None);
    assert!(sup.profile_recorded(999_999).is_err());
}

#[test]
fn regression_replays_count_matched_and_diverged_calls() {
    let mut sup = approved("p", V1);
    sup.set_record_all_runs(true);
    let snap = snapshot();
    sup.refresh_view("p", &snap).unwrap();

    // Against the program that recorded it, the run passes.
    let same = sup.regression_replay("p").unwrap();
    assert_eq!(same.export, "view");
    assert_eq!(same.target, "running");
    assert_eq!(same.status, "pass");
    assert!(same.ok && !same.program_changed && !same.outcome_changed);
    assert_eq!((same.recorded_calls, same.matched_calls), (1, 1));
    assert_eq!(same.diverged_calls, 0);
    assert_eq!(same.divergence, None);
    assert_eq!(same.fuel_delta, 0);
    assert_eq!(same.fuel_old, same.fuel_new);

    // A new version that makes an extra host call diverges at call #1.
    sup.set_record_all_runs(false);
    sup.load_from_source("p", V2_EXTRA_CALL).unwrap();
    let changed = sup.regression_replay("p").unwrap();
    assert!(changed.program_changed);
    assert_eq!(changed.status, "mismatch");
    assert!(!changed.ok);
    assert_eq!(changed.recorded_calls, 1);
    assert_eq!(changed.matched_calls, 1);
    assert_eq!(changed.first_divergent_call, Some(1));
    assert_eq!(changed.first_divergence_kind.as_deref(), Some("extra_call"));
    let divergence = changed.divergence.unwrap();
    assert!(divergence.contains("editor.line_count"), "{divergence}");

    // Same calls but far more fuel: a cost regression.
    let mut sup = approved("q", V1);
    sup.set_record_all_runs(true);
    sup.refresh_view("q", &snap).unwrap();
    sup.set_record_all_runs(false);
    sup.load_from_source("q", V3_SLOWER).unwrap();
    let slower = sup.regression_replay("q").unwrap();
    assert_eq!(slower.matched_calls, slower.recorded_calls);
    assert_eq!(slower.diverged_calls, 0);
    assert!(slower.fuel_regressed && slower.fuel_delta > 0, "{slower:?}");
    assert_eq!(slower.status, "changed");
    assert!(slower.fuel_pct.unwrap().starts_with('+'));

    // A specific run can be replayed too; `init` of the first version still passes
    // against the slower program because it never changed.
    let init_run = sup
        .recent_replays()
        .into_iter()
        .rev()
        .find(|r| r.plugin == "q" && r.export == "init")
        .unwrap();
    let init = sup.regression_replay_run(init_run.id).unwrap();
    assert_eq!(init.export, "init");
    assert_eq!(init.recorded_calls, 0);
    assert!(sup.regression_replay_run(999_999).is_err());

    let mut fresh = supervisor();
    fresh.load_from_source("r", V1).unwrap();
    let none = fresh.regression_replay("r").unwrap_err();
    assert!(none.contains("no recorded run"), "{none}");
}

#[test]
fn capability_previews_diff_the_running_program_against_an_update() {
    let sup = approved("p", V1);
    let update = V1.replace(
        "editor.PluginView(title: label(editor.line_count()))",
        "editor.PluginView(title: label(editor.line_count()) + editor.git_status_json())",
    );
    let diff = sup.preview_capability_diff("p", &update).unwrap();
    assert_eq!(diff.added_externs, ["editor.git_status_json"]);
    assert!(diff.needs_approval() && diff.contract_errors.is_empty());
    let same = sup.preview_capability_diff("p", V1).unwrap();
    assert!(same.is_unchanged());
    // An unknown plugin is compared against nothing.
    let fresh = sup.preview_capability_diff("fresh", V1).unwrap();
    assert_eq!(fresh.added_externs, ["editor.line_count"]);
    assert!(sup.preview_capability_diff("p", "not morrow").is_err());
}

#[test]
fn sealed_plugin_state_round_trips_and_rejects_tampering() {
    let key = seal_key("inspector-2026", 0x11);
    let mut sup = builtin_supervisor();
    let snap = workbench_snapshot();
    sup.load_builtin("agent_studio").unwrap();
    sup.dispatch_event(
        "agent_studio",
        PluginEvent::Action(Action::new("agent:tab:providers")),
        &snap,
    );
    let state = sup.plugin("agent_studio").unwrap().state.clone();
    assert!(state.json.contains("providers"), "{}", state.json);

    let sealed = sup
        .seal_plugin_state("agent_studio", &key, 1_765_000_000_000)
        .unwrap();
    let header = inspect_sealed_state(&sealed);
    assert!(header.sealed && !header.verified);
    assert_eq!(header.key_id, "inspector-2026");
    assert_eq!(header.plugin, "agent_studio");

    // A fresh editor restores the sealed state and renders the providers tab.
    let mut fresh = builtin_supervisor();
    fresh.load_builtin("agent_studio").unwrap();
    let status = fresh
        .restore_sealed_plugin_state("agent_studio", &sealed, &key)
        .unwrap();
    assert!(status.verified && status.sealed);
    assert_eq!(status.version, 1);
    assert_eq!(fresh.plugin("agent_studio").unwrap().state, state);
    let view = fresh.refresh_view("agent_studio", &snap).unwrap();
    assert!(
        view.panel
            .node_by_id("agent.tab.providers")
            .unwrap()
            .1
            .active
    );

    // Tampered bytes, a wrong key, or another plugin's name change nothing.
    let mut other = builtin_supervisor();
    other.load_builtin("agent_studio").unwrap();
    other.load_builtin("projects").unwrap();
    let before = other.plugin("agent_studio").unwrap().state.clone();
    let mut tampered = sealed.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x20;
    let err = other
        .restore_sealed_plugin_state("agent_studio", &tampered, &key)
        .unwrap_err();
    assert!(err.contains("sealed state"), "{err}");
    assert!(
        other
            .restore_sealed_plugin_state("agent_studio", &sealed, &seal_key("inspector-2026", 0x12))
            .unwrap_err()
            .contains("authentication failed")
    );
    assert!(
        other
            .restore_sealed_plugin_state("projects", &sealed, &key)
            .unwrap_err()
            .contains("belongs to plugin `agent_studio`")
    );
    assert_eq!(other.plugin("agent_studio").unwrap().state, before);
    // Error messages never carry key material.
    assert!(!err.contains("0x11") && !err.contains("17, 17"));
}
