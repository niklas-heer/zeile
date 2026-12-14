//! Run with cargo run --release -p zeile-plugin-host --example bench_sessions.
//! Measures the supervisor, broker, view decoder and replay ring with no UI or disk I/O.
use std::time::Instant;
use zeile_plugin_host::{CapabilityLockfile, HostSnapshot, PluginBrokerPolicy, PluginSupervisor};
use zeile_protocol::{Action, AppearanceChoice, PluginEvent};

fn measure(label: &str, mut call: impl FnMut()) {
    const RUNS: u32 = 200;
    for _ in 0..20 {
        call();
    }
    let mut samples = [0; 7];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..RUNS {
            call();
        }
        *sample = (start.elapsed() / RUNS).as_nanos();
    }
    samples.sort_unstable();
    println!(
        "{label}: {} ns/call (median of 7 batches of {RUNS})",
        samples[3]
    );
}
fn main() {
    let mut lock = CapabilityLockfile::new();
    lock.approve_builtins();
    let mut host = PluginSupervisor::new(lock, PluginBrokerPolicy::for_workspace("/work/repo"));
    let name = "zeile_themes";
    host.load_builtin(name).unwrap();
    let mut snap = HostSnapshot::default();
    for i in 0..42 {
        snap.themes.push(AppearanceChoice {
            id: format!("theme-{i}"),
            label: format!("Theme {i}"),
            detail: "Built in".into(),
            active: i == 0,
            light: i % 2 == 0,
            custom: false,
        });
    }
    measure("Theme picker, failure capture", || {
        let view = host.refresh_view(name, &snap).unwrap();
        assert_eq!(view.panel.roots.len(), 42);
    });
    assert!(!host.recent_replays()[0].has_transcript);
    measure("Buffer change, full capture", || {
        let result = host.dispatch_event(name, PluginEvent::BufferChanged(1), &snap);
        assert!(result.error.is_none() && result.telemetry.is_some() && result.writes.is_empty());
    });
    let recorded = &host.recent_replays()[0];
    assert!(recorded.has_transcript);
    host.verify_replay(recorded.id).unwrap();
    host.load_builtin("editing").unwrap();
    let plugin = host.plugin("editing").unwrap();
    let mut filter = zeile_plugin_host::playground::TypingFilter::new(plugin).unwrap();
    measure("Typing filter, curly quote", || {
        assert_eq!(filter.apply(plugin, "“").as_deref(), Some("\""));
    });

    let snap = HostSnapshot::from_lines(std::iter::repeat_n("fn test() { let x = 1; }", 100_000));
    let names: Vec<_> = (0..32).map(|i| format!("observer_{i}")).collect();
    for name in &names {
        host.load_from_source(name, OBSERVER).unwrap();
        host.approve_plugin(name).unwrap();
    }
    measure(
        "32 active plugins, one change and panel refresh each on 100k lines",
        || {
            for name in &names {
                let result = host.dispatch_hook(name, Action::new("changed"), &snap);
                assert!(result.error.is_none() && result.writes.is_empty());
                let panel = &host.refresh_view(name, &snap).unwrap().panel;
                assert_eq!(panel.nodes[0].text, "100000");
            }
        },
    );
}

const OBSERVER: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(hooks: ["change": "changed"], live: true)
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, event: editor.Event) -> editor.StateEnvelope uses [editor.line_count] {
    editor.StateEnvelope(json: editor.line_count().to_string())
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "Line count", panel: editor.UiDocument(roots: [0],
        nodes: [editor.UiNode(id: "count", kind: editor.NodeKind::Text, text: state.json)]))
}
"#;
