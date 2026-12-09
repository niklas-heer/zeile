//! The built-in plugins stay inside the default VM budget on large inputs, and healthy
//! runs that are not recorded never serialize a transcript.

mod common;

use common::builtin_supervisor;
use zeile_plugin_host::{
    HostSnapshot, PluginBrokerPolicy, PluginLimits, PluginSupervisor, RunTelemetry,
    TranscriptCapture, WriteAccess, run_export, run_export_with,
};
use zeile_protocol::{
    DiagnosticInfo, DiagnosticSeverity, GitFileStatus, GitStatusEntry, HostCodec, StateEnvelope,
    compile_builtin_plugin, json_payload,
};

/// A 2,500-line Rust-like buffer with symbols and TODOs and no host symbol index.
fn large_buffer() -> HostSnapshot {
    let lines = (0..2_500).map(|i| match i % 5 {
        0 => format!("pub fn handler_{i}(ctx: &Ctx) -> Result<(), Error> {{"),
        1 => format!(
            "    // TODO: handle case {i} with ünïcödé ✓ and a long tail {}",
            "x".repeat(200)
        ),
        2 => "    let value = compute(ctx);".to_owned(),
        3 => "}".to_owned(),
        _ => format!("struct Record{i} {{ field: u32 }}"),
    });
    let mut snap = HostSnapshot::from_lines(lines);
    snap.buffer_id = 1;
    snap.buffer_path = "src/big.rs".to_owned();
    snap.symbols_json = String::new();
    snap
}

fn many_diagnostics() -> HostSnapshot {
    let diagnostics: Vec<DiagnosticInfo> = (0..500)
        .map(|i| DiagnosticInfo {
            path: format!("src/module_{}.rs", i % 40),
            line: i,
            col: i % 17,
            severity: if i % 3 == 0 {
                DiagnosticSeverity::Error
            } else {
                DiagnosticSeverity::Warning
            },
            message: format!("diagnostic number {i}: something is not quite right"),
            source: "rustc".to_owned(),
        })
        .collect();
    HostSnapshot {
        diagnostics_json: json_payload(&diagnostics).unwrap(),
        ..HostSnapshot::default()
    }
}

fn many_untracked() -> HostSnapshot {
    let mut entries: Vec<GitStatusEntry> = (0..3_500)
        .map(|i| GitStatusEntry {
            path: format!("generated/output/file_{i:05}.json"),
            staged: false,
            unstaged: false,
            status: GitFileStatus::Untracked,
        })
        .collect();
    entries.push(GitStatusEntry {
        path: "src/main.rs".to_owned(),
        staged: true,
        unstaged: true,
        status: GitFileStatus::Modified,
    });
    HostSnapshot {
        git_status_json: json_payload(&entries).unwrap(),
        ..HostSnapshot::default()
    }
}

fn assert_within_budget(name: &str, telemetry: RunTelemetry, limits: &PluginLimits) {
    assert!(
        telemetry.fuel_used < limits.total_limits.fuel / 2,
        "{name} used {} of {} fuel",
        telemetry.fuel_used,
        limits.total_limits.fuel
    );
    assert!(
        telemetry.slices < limits.max_slices,
        "{name} used {} of {} slices",
        telemetry.slices,
        limits.max_slices
    );
}

fn render(sup: &mut PluginSupervisor, name: &str, snap: &HostSnapshot) -> Vec<String> {
    sup.load_builtin(name).unwrap();
    let view = sup
        .refresh_view(name, snap)
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .clone();
    let telemetry = sup.plugin(name).unwrap().telemetry;
    assert_within_budget(name, telemetry, sup.limits());
    view.lines.into_iter().map(|l| l.text).collect()
}

#[test]
fn builtins_render_large_inputs_within_the_default_budget() {
    let mut sup = builtin_supervisor();
    assert!(sup.limits().slices_cover_total_fuel());

    let outline = render(&mut sup, "outline", &large_buffer());
    assert!(outline.contains(&"Symbols (400)".to_owned()), "{outline:?}");
    assert!(outline.contains(&"  … 250 more".to_owned()), "{outline:?}");
    assert_eq!(
        outline.last().map(String::as_str),
        Some("  Scanned the first 1000 lines")
    );
    assert!(outline.iter().all(|l| l.chars().count() < 120));

    let diagnostics = render(&mut sup, "diagnostics", &many_diagnostics());
    assert_eq!(diagnostics[0], "Diagnostics: 167 errors, 333 warnings");
    assert_eq!(
        diagnostics.last().map(String::as_str),
        Some("… 380 more diagnostics")
    );

    let git = render(&mut sup, "git_status", &many_untracked());
    assert!(git.contains(&"Untracked (3500)".to_owned()), "{git:?}");
    assert!(git.contains(&"  … 3352 more files".to_owned()), "{git:?}");
    assert!(git.contains(&"[Commit staged changes]".to_owned()));

    // Healthy views are not recorded: only each plugin's `init` is in the ring.
    for name in ["outline", "diagnostics", "git_status"] {
        assert_eq!(sup.replay().len(name), 1, "{name}");
    }
}

#[test]
fn successful_runs_serialize_transcripts_only_on_request() {
    let module = compile_builtin_plugin("diagnostics", false).unwrap();
    let snap = many_diagnostics();
    let policy = PluginBrokerPolicy::default();
    let limits = PluginLimits::default();
    let state = [StateEnvelope {
        version: 1,
        json: r#"{"filter":"all"}"#.to_owned(),
    }
    .to_host_value()];

    let lazy = run_export(
        &module,
        "view",
        &state,
        &snap,
        &policy,
        &limits,
        WriteAccess::Denied,
    );
    assert!(lazy.result.is_ok());
    assert_eq!(lazy.transcript_json, None);

    let recorded = run_export_with(
        &module,
        "view",
        &state,
        &snap,
        &policy,
        &limits,
        WriteAccess::Denied,
        TranscriptCapture::Always,
    );
    let json = recorded.transcript_json.expect("recorded on request");
    let transcript = morrow::Transcript::from_json(&json).unwrap();
    morrow::replay_transcript(&module.program, &transcript).expect("replays exactly");

    let starved = PluginLimits {
        total_limits: morrow::Limits {
            fuel: 500,
            ..limits.total_limits
        },
        ..limits
    };
    let failed = run_export(
        &module,
        "view",
        &state,
        &snap,
        &policy,
        &starved,
        WriteAccess::Denied,
    );
    assert!(failed.result.is_err());
    let json = failed
        .transcript_json
        .expect("failures are always recorded");
    assert!(morrow::Transcript::from_json(&json).is_ok());
}

#[test]
fn debug_recording_keeps_successful_views() {
    let mut sup = builtin_supervisor();
    sup.set_record_all_runs(true);
    sup.load_builtin("diagnostics").unwrap();
    sup.refresh_view("diagnostics", &many_diagnostics())
        .unwrap();
    assert_eq!(sup.replay().len("diagnostics"), 2);
    assert_eq!(sup.replay().latest("diagnostics").unwrap().export, "view");
}
