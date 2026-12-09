//! The built-in plugins stay inside the default VM budget on large inputs, and healthy
//! runs that are not recorded never serialize a transcript.

mod common;

use common::builtin_supervisor;
use zeile_plugin_host::{
    HostSnapshot, PluginBrokerPolicy, PluginLimits, PluginSupervisor, QueuedWrite, RunTelemetry,
    TranscriptCapture, WriteAccess, run_export, run_export_with,
};
use zeile_protocol::{
    Action, DiagnosticInfo, DiagnosticSeverity, GitFileStatus, GitStatusEntry, HostCodec,
    OrgTaskInfo, PluginEvent, StateEnvelope, VaultGraphInfo, VaultLinkInfo, VaultNoteInfo,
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

/// 300 Org tasks across 12 files: a mix of states, priorities, tags, and dates.
fn org_agenda() -> HostSnapshot {
    let states = ["TODO", "IN-PROGRESS", "DONE", "", "WAITING"];
    let priorities = ["A", "B", "C", ""];
    let tasks: Vec<OrgTaskInfo> = (0..300)
        .map(|i| OrgTaskInfo {
            path: format!("org/project_{}.org", i % 12),
            line: i * 3,
            level: 1 + i % 3,
            state: states[i % states.len()].to_owned(),
            priority: priorities[i % priorities.len()].to_owned(),
            title: format!(
                "Task {i}: follow up on the ünïcödé ✓ thread {}",
                "x".repeat(i % 90)
            ),
            tags: vec!["work".to_owned(), format!("t{}", i % 5)],
            scheduled: if i % 4 == 0 {
                format!("2026-12-{:02}", 1 + i % 28)
            } else {
                String::new()
            },
            deadline: if i % 7 == 0 {
                format!("2027-01-{:02}", 1 + i % 28)
            } else {
                String::new()
            },
        })
        .collect();
    HostSnapshot {
        org_agenda_json: json_payload(&tasks).unwrap(),
        ..HostSnapshot::default()
    }
}

/// A 120-note vault with about 400 links, some broken, and seven tags.
fn vault() -> HostSnapshot {
    let n = 120;
    let mut edges = Vec::new();
    for i in 0..n {
        for k in 1..=3 {
            edges.push(VaultLinkInfo {
                from: format!("notes/n{i}"),
                to: format!("notes/n{}", (i + k * 17) % n),
                label: format!("n{}", (i + k * 17) % n),
                line: k * 4,
                snippet: format!(
                    "As discussed in [[n{}]], the ünïcödé plan holds.",
                    (i + k) % n
                ),
                broken: false,
            });
        }
        if i % 9 == 0 {
            edges.push(VaultLinkInfo {
                from: format!("notes/n{i}"),
                to: format!("missing/{i}"),
                label: format!("missing {i}"),
                line: 20,
                snippet: "a dangling [[link]]".to_owned(),
                broken: true,
            });
        }
    }
    let nodes = (0..n)
        .map(|i| VaultNoteInfo {
            id: format!("notes/n{i}"),
            rel_path: format!("notes/n{i}.md"),
            title: format!("Note number {i}"),
            kind: if i % 5 == 0 { "org" } else { "markdown" }.to_owned(),
            tags: vec![format!("t{}", i % 7), "vault".to_owned()],
            todo_open: i % 4,
            todo_done: i % 3,
            in_degree: 3,
            out_degree: 3,
        })
        .collect();
    let mut snap = HostSnapshot::from_lines(["# Note number 5"]);
    snap.buffer_path = "notes/n5.md".to_owned();
    snap.vault_graph_json = json_payload(&VaultGraphInfo { nodes, edges }).unwrap();
    snap
}

fn assert_under_quarter(name: &str, telemetry: RunTelemetry, limits: &PluginLimits) {
    assert!(
        telemetry.fuel_used < limits.total_limits.fuel / 4,
        "{name} used {} of {} fuel",
        telemetry.fuel_used,
        limits.total_limits.fuel
    );
}

#[test]
fn org_mode_renders_300_tasks_well_under_budget() {
    let mut sup = builtin_supervisor();
    let snap = org_agenda();
    for tab in ["agenda", "todo", "done", "all"] {
        sup.load_builtin("org_mode").unwrap();
        let event = PluginEvent::Action(Action::new(format!("org:tab:{tab}")));
        assert_eq!(sup.dispatch_event("org_mode", event, &snap).error, None);
        let view = sup.refresh_view("org_mode", &snap).unwrap().clone();
        let telemetry = sup.plugin("org_mode").unwrap().telemetry;
        assert_under_quarter(&format!("org_mode/{tab}"), telemetry, sup.limits());
        assert_eq!(view.panel.validate(), Ok(()));
        let items = view.lines.iter().filter(|l| l.action.is_some()).count();
        assert!(items <= 120, "{tab}: {items} items");
        assert!(view.lines.iter().all(|l| l.text.chars().count() < 160));
    }
    // The `all` tab: 261 tasks (stateless, undated headings are not tasks), 120 shown.
    let view = sup.view("org_mode").unwrap();
    assert_eq!(
        view.lines.last().map(|l| l.text.as_str()),
        Some("  … 141 more tasks")
    );
}

#[test]
fn org_mode_edits_deep_in_a_large_file_within_budget() {
    let lines: Vec<String> = (0..6_000)
        .map(|i| {
            if i % 10 == 0 {
                format!("* TODO Heading {i}")
            } else {
                format!("- [ ] item {i} with ünïcödé text")
            }
        })
        .collect();
    let mut snap = HostSnapshot::from_lines(lines.clone());
    snap.buffer_id = 9;
    snap.cursor_line = 5_990;
    let mut sup = builtin_supervisor();
    sup.load_builtin("org_mode").unwrap();
    let event = PluginEvent::Action(Action::new("org:cycle_todo"));
    let result = sup.dispatch_event("org_mode", event, &snap);
    assert_eq!(result.error, None);
    let start: usize = lines[..5_990].iter().map(|l| l.len() + 1).sum();
    assert_eq!(
        result.writes,
        [QueuedWrite::ProposeEdit {
            buffer_id: 9,
            start_byte: start,
            end_byte: start + lines[5_990].len(),
            insert: "* IN-PROGRESS Heading 5990".to_owned(),
        }]
    );
    let telemetry = result.telemetry.expect("telemetry");
    assert_under_quarter("org_mode/cycle_todo", telemetry, sup.limits());
}

#[test]
fn vault_graph_renders_120_notes_well_under_budget() {
    let mut sup = builtin_supervisor();
    let snap = vault();
    for (tab, tag) in [
        ("backlinks", ""),
        ("outgoing", ""),
        ("tags", ""),
        ("orphans", "t3"),
    ] {
        sup.load_builtin("vault_graph").unwrap();
        let event = PluginEvent::Action(Action::new(format!("vault:tab:{tab}")));
        assert_eq!(sup.dispatch_event("vault_graph", event, &snap).error, None);
        if !tag.is_empty() {
            let event = PluginEvent::Action(Action::new(format!("vault:tag:{tag}")));
            sup.dispatch_event("vault_graph", event, &snap);
        }
        let view = sup.refresh_view("vault_graph", &snap).unwrap().clone();
        let telemetry = sup.plugin("vault_graph").unwrap().telemetry;
        assert_under_quarter(&format!("vault_graph/{tab}"), telemetry, sup.limits());
        let panel = &view.panel;
        assert_eq!(panel.validate(), Ok(()));
        assert!(panel.graph_nodes.len() <= 80);
        assert!(panel.graph_edges.len() <= 240);
        assert_eq!(panel.graph_nodes[0].id, "notes/n5");
        assert!(panel.graph_nodes[0].active);
        if tag.is_empty() {
            assert_eq!(panel.graph_nodes.len(), 80);
        } else {
            let tagged = panel
                .graph_nodes
                .iter()
                .filter(|n| !n.active && !n.broken)
                .all(|n| n.group == tag);
            assert!(tagged, "{:?}", panel.graph_nodes);
        }
    }
}
