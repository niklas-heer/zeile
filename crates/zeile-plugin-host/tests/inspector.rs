//! Live telemetry, the run log, interactive replay verification, and config diagnostics
//! that power the Plugin & Config Inspector.

mod common;

use common::{TempDir, builtin_supervisor, snapshot, supervisor};
use zeile_plugin_host::{ConfigManager, PluginStatus, PluginSupervisor};
use zeile_protocol::{PluginEvent, eval_keymap_preset};

const FLAKY: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.set_status("line " + editor.line_count().to_string())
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

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "flaky " + editor.line_count().to_string())
}
"#;

fn flaky() -> PluginSupervisor {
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
fn telemetry_tracks_runs_fuel_errors_and_grants() {
    let mut sup = flaky();
    let snap = snapshot();
    sup.refresh_view("flaky", &snap).unwrap();
    sup.dispatch_event("flaky", key("ok"), &snap);
    let error = sup
        .dispatch_event("flaky", key("trap"), &snap)
        .error
        .unwrap();

    let all = sup.telemetry();
    assert_eq!(all.len(), 1);
    let t = &all[0];
    assert_eq!(t.name, "flaky");
    assert!(!t.builtin);
    assert_eq!(t.status, PluginStatus::Active);
    // init, view, update, update
    assert_eq!(t.run_count, 4);
    assert_eq!(t.failed_runs, 1);
    assert_eq!(t.last_export.as_deref(), Some("update"));
    assert!(t.last_fuel > 0);
    assert_eq!(t.fuel_budget, sup.limits().total_limits.fuel);
    assert_eq!(t.last_host_calls, 2);
    assert_eq!(t.last_error.as_deref(), Some(error.as_str()));
    assert_eq!(
        t.granted_capabilities,
        ["editor.line_count", "editor.set_status"]
    );
    assert_eq!(t.requested_capabilities, t.granted_capabilities);
    // init, both updates (views are not recorded by default)
    assert_eq!(t.recorded_replays, 3);
}

#[test]
fn builtins_report_their_granted_capabilities() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("diagnostics").unwrap();
    sup.refresh_view("diagnostics", &snapshot()).unwrap();
    let t = sup.telemetry().pop().unwrap();
    assert!(t.builtin);
    assert_eq!(t.run_count, 2);
    assert_eq!(
        t.granted_capabilities,
        ["editor.diagnostics_json", "editor.jump_to"]
    );
}

#[test]
fn recent_replays_list_every_run_newest_first_with_increasing_ids() {
    let mut sup = flaky();
    let snap = snapshot();
    sup.refresh_view("flaky", &snap).unwrap();
    sup.dispatch_event("flaky", key("trap"), &snap);

    let runs = sup.recent_replays();
    let exports: Vec<&str> = runs.iter().map(|r| r.export.as_str()).collect();
    assert_eq!(exports, ["update", "view", "init"]);
    assert!(runs.windows(2).all(|w| w[0].id > w[1].id), "{runs:?}");

    let (trap, view, init) = (&runs[0], &runs[1], &runs[2]);
    assert!(!trap.succeeded);
    assert!(trap.error.as_deref().unwrap().contains("division by zero"));
    assert!(trap.has_transcript);
    assert!(trap.fuel_used > 0);
    assert!(view.succeeded && view.error.is_none());
    assert!(!view.has_transcript, "healthy views are not recorded");
    assert!(init.succeeded && init.has_transcript);
    assert!(runs.iter().all(|r| r.plugin == "flaky"));
}

#[test]
fn verify_replay_reproduces_a_trapped_run() {
    let mut sup = flaky();
    sup.dispatch_event("flaky", key("trap"), &snapshot());
    let trap = sup.recent_replays()[0].clone();
    assert!(!trap.succeeded);

    let verdict = sup.verify_replay(trap.id).expect("replays");
    assert!(
        verdict.starts_with("Replay verified bit-for-bit (2 host calls, "),
        "{verdict}"
    );
    assert!(
        verdict.ends_with("; reproduced trap: DivisionByZero)"),
        "{verdict}"
    );
}

#[test]
fn verify_replay_reproduces_a_recorded_healthy_run() {
    let mut sup = flaky();
    let snap = snapshot();
    sup.dispatch_event("flaky", key("ok"), &snap);
    let update = sup.recent_replays()[0].clone();
    let verdict = sup.verify_replay(update.id).unwrap();
    assert!(
        verdict.starts_with("Replay verified bit-for-bit (2 host calls, "),
        "{verdict}"
    );
    assert!(!verdict.contains("trap"), "{verdict}");

    // A healthy view is only checkable once "Record all replays" is on.
    sup.refresh_view("flaky", &snap).unwrap();
    let unrecorded = sup.recent_replays()[0].id;
    let why = sup.verify_replay(unrecorded).unwrap_err();
    assert!(why.contains("no transcript was recorded"), "{why}");
    assert!(why.contains("Record all replays"), "{why}");

    assert!(!sup.record_all_runs());
    sup.set_record_all_runs(true);
    assert!(sup.record_all_runs());
    sup.refresh_view("flaky", &snap).unwrap();
    let recorded = &sup.recent_replays()[0];
    assert_eq!(recorded.export, "view");
    assert!(recorded.has_transcript);
    let verdict = sup.verify_replay(recorded.id).unwrap();
    assert!(verdict.contains("1 host call,"), "{verdict}");
}

#[test]
fn verify_replay_explains_unknown_evicted_and_stale_runs() {
    let mut sup = flaky();
    let snap = snapshot();
    let why = sup.verify_replay(9_999).unwrap_err();
    assert_eq!(why, "no run #9999 in the replay log");

    let init = sup.recent_replays()[0].id;
    for _ in 0..zeile_plugin_host::REPLAY_RING_CAPACITY {
        sup.dispatch_event("flaky", key("ok"), &snap);
    }
    let evicted = sup
        .recent_replays()
        .into_iter()
        .find(|r| r.id == init)
        .unwrap();
    assert!(!evicted.has_transcript);
    let why = sup.verify_replay(init).unwrap_err();
    assert!(why.contains("has been evicted"), "{why}");

    // After a reload the old transcripts target a different program.
    let latest = sup.recent_replays()[0].id;
    let dir = TempDir::new("inspector-reload");
    let path = dir.write("flaky.mr", FLAKY);
    let mut sup2 = supervisor();
    sup2.load_from_file("flaky", &path).unwrap();
    sup2.approve_plugin("flaky").unwrap();
    sup2.dispatch_event("flaky", key("ok"), &snap);
    let old = sup2.recent_replays()[0].id;
    std::fs::write(&path, FLAKY.replace("\"flaky \"", "\"flaky v2 \"")).unwrap();
    sup2.reload_plugin("flaky").unwrap();
    let why = sup2.verify_replay(old).unwrap_err();
    assert!(why.contains("was reloaded since this run"), "{why}");
    // Profiling describes the recorded execution, even when verification
    // against the newly installed program reports a mismatch.
    sup2.profile_recorded(old)
        .expect("profile the original program");
    assert_eq!(
        sup2.refresh_view("flaky", &snap).unwrap().title,
        format!("flaky v2 {}", common::BUFFER.len())
    );
    assert!(sup.verify_replay(latest).is_ok());

    // Unloading drops the plugin's runs from the log.
    sup.unload("flaky");
    assert!(sup.recent_replays().is_empty());
}

#[test]
fn config_diagnostics_describe_the_active_config() {
    let manager = ConfigManager::load_default();
    let d = manager.diagnostics();
    assert_eq!(d.path, None);
    assert!(d.loaded_ok && d.last_error.is_none());
    assert_eq!(d.reload_count, 0);
    assert_eq!(d.generation, 1);
    assert_eq!(d.active_keymap, "helix");
    assert_eq!(d.active_theme, "dark");
    assert_eq!(d.keybinding_overrides, manager.config().keybindings.len());
    assert_eq!(d.custom_theme_count, 0);
    assert_eq!(
        d.preset_bindings,
        eval_keymap_preset("helix").unwrap().len()
    );

    let dir = TempDir::new("config-diagnostics");
    let path = dir.write(
        "config.mr",
        r##"
import editor
pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "midnight",
        keymap: "neovim",
        keybindings: ["C-s": "save"],
        custom_themes: [
            editor.ThemeDef(name: "midnight", bg: "#0b0d12"),
            editor.ThemeDef(name: "dawn", is_light: true, bg: "#faf4ed"),
        ],
    )
}
"##,
    );
    let mut manager = ConfigManager::load_or_default(&path);
    let d = manager.diagnostics();
    assert_eq!(d.path.as_deref(), Some(path.as_path()));
    assert!(d.loaded_ok, "{:?}", d.last_error);
    assert_eq!(d.reload_count, 1);
    assert_eq!(d.generation, 2);
    assert_eq!(d.active_keymap, "neovim");
    assert_eq!(d.active_theme, "midnight");
    assert_eq!(d.keybinding_overrides, 1);
    assert_eq!(d.custom_theme_count, 2);
    assert_eq!(
        manager.preset_keybindings().get("C-r").map(String::as_str),
        Some("redo")
    );

    std::fs::write(&path, "import editor\npub fn config( {").unwrap();
    assert!(manager.reload().is_err());
    let d = manager.diagnostics();
    assert!(!d.loaded_ok);
    assert!(d.last_error.as_deref().unwrap().contains("compile error"));
    assert_eq!(d.reload_count, 2);
    assert_eq!(d.generation, 2, "a failed reload keeps the active config");
    assert_eq!(d.active_keymap, "neovim");
}

#[test]
fn every_keymap_preset_binds_real_keys_and_commands() {
    for name in zeile_protocol::KEYMAP_PRESETS {
        let bindings = eval_keymap_preset(name).unwrap();
        // The app's `plugin.NAME` shorthand (see `zeile-app`'s `apply_config`).
        let bindings = bindings
            .into_iter()
            .map(|(k, v)| {
                let v = v
                    .strip_prefix("plugin.")
                    .map_or_else(|| v.clone(), |p| format!("open_plugin_buffer:{p}"));
                (k, v)
            })
            .collect();
        let mut keymap = zeile_core::Keymap::helix_default();
        if let Err(errors) = keymap.apply_overrides(&bindings) {
            panic!("{name}: {errors:?}");
        }
    }
}
