//! Run with `cargo run --release -p zeile-plugin-host --example bench_advice`.
//! Measures p50/p95 of a trivial advice run, an advice run with one edit, the wall-clock
//! overrun of an endless loop, and the cost of a single fuel slice.

use std::time::{Duration, Instant};

use morrow::Limits;
use zeile_plugin_host::{
    ADVICE_SLICE_FUEL, AdviceLimits, CapabilityLockfile, HostSnapshot, PluginBrokerPolicy,
    PluginLimits, PluginSupervisor, QueuedWrite, WriteAccess, run_export,
};
use zeile_protocol::{Action, HostCodec, PluginEvent, StateEnvelope, compile_plugin};

const ADVICE_PLUGIN: &str = r#"
import editor

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(advice: [
        editor.Advice(command: "move_down", kind: editor.AdviceKind::Instead, action: "trivial"),
        editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "edit_one"),
        editor.Advice(command: "open_below", kind: editor.AdviceKind::Instead, action: "spin"),
    ])
}

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => if a.name == "trivial" {
            let _ = editor.call_original()
            state
        } else if a.name == "edit_one" {
            let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "// ")
            let _ = editor.call_original()
            editor.StateEnvelope(version: state.version + 1, json: state.json)
        } else if a.name == "spin" {
            let mut i = 0
            while i >= 0 {
                i = i + 1
            }
            state
        } else {
            state
        },
        _ => state,
    }
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "advice")
}
"#;

fn percentile(sorted: &[Duration], num: usize, den: usize) -> Duration {
    let idx = (sorted.len().saturating_sub(1)) * num / den;
    sorted[idx]
}

fn measure_samples(label: &str, warmup: usize, iters: usize, mut f: impl FnMut() -> Duration) {
    for _ in 0..warmup {
        let _ = f();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        samples.push(f());
    }
    samples.sort_unstable();
    println!(
        "{label}: p50 {:?}, p95 {:?}, max {:?} (n={iters})",
        percentile(&samples, 50, 100),
        percentile(&samples, 95, 100),
        samples[samples.len() - 1],
    );
}

fn measure_slice_cost(slice_fuel: u64) {
    let module = compile_plugin(ADVICE_PLUGIN, false).unwrap();
    let snap = HostSnapshot::from_lines(["fn main() {}"]);
    let policy = PluginBrokerPolicy::default();
    let args = [
        StateEnvelope::default().to_host_value(),
        PluginEvent::Action(Action::new("spin")).to_host_value(),
    ];
    let limits = PluginLimits {
        slice_fuel,
        total_limits: Limits {
            fuel: slice_fuel.saturating_mul(2),
            memory_bytes: 32 * 1024 * 1024,
            call_depth: 128,
        },
        max_slices: 1,
    };
    measure_samples(&format!("1 slice ({slice_fuel} fuel)"), 20, 200, || {
        let start = Instant::now();
        let out = run_export(
            &module,
            "update",
            &args,
            &snap,
            &policy,
            &limits,
            WriteAccess::Transactional,
        );
        assert!(out.result.is_err());
        start.elapsed()
    });
}

fn main() {
    let mut snap = HostSnapshot::from_lines(["pub fn main() {", "    println!(\"hi\");", "}"]);
    snap.buffer_id = 1;

    let mut sup = PluginSupervisor::new(
        CapabilityLockfile::new(),
        PluginBrokerPolicy::for_workspace("/work/repo"),
    );
    sup.load_from_source("adv", ADVICE_PLUGIN).unwrap();
    sup.approve_plugin("adv").unwrap();

    let limits = AdviceLimits {
        allow_original: true,
        ..AdviceLimits::default()
    };

    let trivial_action = Action::new("trivial").with_text("move_down");
    let mut trivial_timeouts = 0usize;
    measure_samples("Trivial advice run (call_original)", 100, 1000, || {
        let run = sup.dispatch_advice("adv", &trivial_action, &snap, limits);
        if let Some(err) = &run.result.error {
            assert!(err.contains("wall limit"), "unexpected error: {err}");
            trivial_timeouts += 1;
        } else {
            assert!(run.call_original);
            assert!(run.result.writes.is_empty());
        }
        run.took
    });
    if trivial_timeouts > 0 {
        println!("  (note: {trivial_timeouts} trivial runs hit 2ms wall due to OS preemption)");
    }

    let edit_action = Action::new("edit_one").with_text("delete_line");
    let mut edit_timeouts = 0usize;
    measure_samples("Advice run with 1 edit + call_original", 100, 1000, || {
        let run = sup.dispatch_advice("adv", &edit_action, &snap, limits);
        if let Some(err) = &run.result.error {
            assert!(err.contains("wall limit"), "unexpected error: {err}");
            edit_timeouts += 1;
        } else {
            assert!(run.call_original);
            assert!(matches!(
                run.result.writes.as_slice(),
                [QueuedWrite::ProposeEdit { .. }]
            ));
        }
        run.took
    });
    if edit_timeouts > 0 {
        println!("  (note: {edit_timeouts} edit runs hit 2ms wall due to OS preemption)");
    }

    println!("\nSingle-slice cost (ADVICE_SLICE_FUEL = {ADVICE_SLICE_FUEL}):");
    for slice in [500, 1_000, 2_000, 5_000] {
        measure_slice_cost(slice);
    }

    println!("\nEndless loop overrun (wall = 2ms, high fuel so wall clock is binding):");
    let spin_action = Action::new("spin").with_text("open_below");
    let wall = Duration::from_millis(2);
    let wall_limits = AdviceLimits {
        fuel: 50_000_000,
        wall,
        allow_original: true,
    };
    let mut overruns = Vec::new();
    let mut totals = Vec::new();
    for i in 0..40 {
        // Fresh supervisor per 2 iterations so the 3-fault breaker does not trip.
        if i % 2 == 0 {
            sup = PluginSupervisor::new(
                CapabilityLockfile::new(),
                PluginBrokerPolicy::for_workspace("/work/repo"),
            );
            sup.load_from_source("adv", ADVICE_PLUGIN).unwrap();
            sup.approve_plugin("adv").unwrap();
        }
        let run = sup.dispatch_advice("adv", &spin_action, &snap, wall_limits);
        assert!(run.result.error.is_some());
        assert!(run.call_original);
        totals.push(run.took);
        overruns.push(run.took.saturating_sub(wall));
    }
    totals.sort_unstable();
    overruns.sort_unstable();
    println!(
        "Endless loop total:   p50 {:?}, p95 {:?}, max {:?} (n={})",
        percentile(&totals, 50, 100),
        percentile(&totals, 95, 100),
        totals[totals.len() - 1],
        totals.len(),
    );
    println!(
        "Endless loop overrun: p50 {:?}, p95 {:?}, max {:?} (n={})",
        percentile(&overruns, 50, 100),
        percentile(&overruns, 95, 100),
        overruns[overruns.len() - 1],
        overruns.len(),
    );
}
