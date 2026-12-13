mod common;

use common::{TempDir, builtin_supervisor, snapshot, supervisor};
use morrow::{HostValue, Limits, Transcript, run_tests};
use zeile_plugin_host::{
    PluginSupervisor, ReloadOutcome, analyze_source_impact, compare_plugin_exports, explore_source,
};
use zeile_protocol::{PluginEvent, compile_plugin};

const SOURCE: &str = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let count = editor.line_count()
    editor.PluginView(title: "Lines " + count.to_string(), lines: [editor.GenLine(text: "Before")])
}
"#;

fn recorded_view(sup: &mut PluginSupervisor) -> u64 {
    sup.approve_plugin("sample").unwrap();
    sup.set_record_all_runs(true);
    let view = sup.refresh_view("sample", &snapshot()).unwrap();
    assert_eq!(view.title, "Lines 6");
    sup.replay().latest("sample").unwrap().id
}

fn assert_morrow_test_passes(source: &str, generated: &str) {
    let program = compile_plugin(&format!("{source}\n{generated}"), true).unwrap();
    let report = run_tests(&program.program, Limits::default());
    assert_eq!(report.passed, 1, "{report:#?}\n{generated}");
    assert_eq!(report.failed, 0, "{report:#?}");
}

#[test]
fn reload_impact_reports_field_changes_and_pending_permissions() {
    let dir = TempDir::new("impact");
    let path = dir.write("sample.mr", SOURCE);
    let mut sup = supervisor();
    sup.load_from_file("sample", &path).unwrap();
    recorded_view(&mut sup);
    assert!(sup.analyze_pending_impact("sample").unwrap().is_none());
    assert!(
        sup.dispatch_event("sample", PluginEvent::Key("test".into()), &snapshot())
            .error
            .is_none()
    );
    sup.load_from_source("other", SOURCE).unwrap();
    sup.approve_plugin("other").unwrap();

    // Keep view's host calls the same so the candidate can reach its new return value.
    let changed = SOURCE
        .replace("Lines ", "Total ")
        .replace("Before", "After")
        .replace(
            "-> editor.StateEnvelope { state }",
            "-> editor.StateEnvelope { let _ = editor.cursor_line()\n    state }",
        );
    let report = sup.analyze_reload_impact("sample", &changed).unwrap();
    assert_eq!(report.transcripts_analyzed, 3, "{report:#?}");
    assert_eq!(report.changed_runs, 2, "{report:#?}");
    assert_eq!(report.unchanged_runs, 1, "{report:#?}");
    assert_eq!(report.trapped_runs, 0, "{report:#?}");
    assert_eq!(report.permission_status, "widened");
    assert_eq!(report.added_externs, ["editor.cursor_line"]);
    assert!(report.removed_externs.is_empty());
    assert!(
        report.groups.iter().any(|group| {
            group.change_kind == "outcome_changed"
                && group.count == 1
                && group
                    .field_changes
                    .iter()
                    .any(|diff| diff.ends_with("title: \"Lines 6\" → \"Total 6\""))
        }),
        "{report:#?}"
    );
    assert!(
        report
            .groups
            .iter()
            .flat_map(|group| &group.field_changes)
            .any(|diff| { diff.ends_with("text: \"Before\" → \"After\"") }),
        "{report:#?}"
    );
    assert!(
        report
            .groups
            .iter()
            .any(|group| { group.change_kind == "host_call_added" && group.site.is_some() }),
        "{report:#?}"
    );

    std::fs::write(&path, changed).unwrap();
    assert!(matches!(
        sup.reload_plugin("sample").unwrap(),
        ReloadOutcome::PendingApproval(_)
    ));
    std::fs::write(&path, SOURCE).unwrap();
    assert_eq!(sup.analyze_pending_impact("sample").unwrap(), Some(report));
    assert_eq!(sup.view("sample").unwrap().title, "Lines 6");
}

#[test]
fn source_impact_counts_completed_candidate_traps() {
    let mut sup = supervisor();
    sup.load_from_source("sample", SOURCE).unwrap();
    let id = recorded_view(&mut sup);
    let transcript =
        Transcript::from_json(&sup.replay().find(id).unwrap().transcript_json).unwrap();
    let trapped = SOURCE.replace("count.to_string()", "(count / (count - 6)).to_string()");
    let report = analyze_source_impact("sample", None, &trapped, &[("view", &transcript)]).unwrap();
    assert_eq!(report.permission_status, "unknown");
    assert_eq!(report.transcripts_analyzed, 1);
    assert_eq!(report.changed_runs, 1);
    assert_eq!(report.trapped_runs, 1);
    assert_eq!(report.groups[0].change_kind, "trap_changed");
}

#[test]
fn fork_reuses_matching_replies_and_simulates_new_calls() {
    let source = SOURCE.replace(
        "    editor.PluginView",
        r#"    let buffer = editor.buffer_id()
    if count > 10 {
        let line = editor.line_text(0)
        let accepted = editor.set_status("fork")
        match line {
            Some(_) => { return editor.PluginView(title: "unexpected line") },
            None => {
                if accepted {
                    return editor.PluginView(title: "unexpected write")
                }
                return editor.PluginView(title: "Fork " + buffer.to_string())
            },
        }
    }
    editor.PluginView"#,
    );
    let mut sup = supervisor();
    sup.load_from_source("sample", &source).unwrap();
    let id = recorded_view(&mut sup);
    let calls = sup.recorded_host_calls(id).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].index, 0);
    assert_eq!(calls[0].extern_name, "editor.line_count");
    assert_eq!(calls[0].args_preview, "()");
    assert_eq!(calls[0].reply_preview, "6");
    assert_eq!(calls[1].extern_name, "editor.buffer_id");
    assert_eq!(calls[1].reply_preview, "1");

    let original_runs = sup.recent_replays();
    let original_telemetry = sup.telemetry();
    let original_state = sup.plugin("sample").unwrap().state.clone();
    let original_replay = sup.replay().clone();
    let diff = sup
        .fork_and_replay(id, 0, HostValue::Int(12), true)
        .unwrap();

    assert!(diff.outcome_changed);
    assert_eq!(diff.fork_call_index, 0);
    assert_eq!(diff.fork_extern, "editor.line_count");
    assert!(diff.original_outcome.contains("Lines 6"), "{diff:#?}");
    assert!(diff.forked_outcome.contains("Fork 1"), "{diff:#?}");
    assert_eq!(diff.diverged_calls, 3);
    assert_eq!(diff.comparisons[0].status, "reply_changed");
    assert!(diff.comparisons[0].detail.contains("6 → 12"));
    assert_eq!(diff.comparisons[1].status, "same");
    for comparison in &diff.comparisons[2..] {
        assert_eq!(comparison.status, "only_in_b");
        assert!(comparison.detail.contains("Simulated default reply"));
    }
    assert_eq!(sup.recent_replays(), original_runs);
    assert_eq!(sup.telemetry(), original_telemetry);
    assert_eq!(sup.plugin("sample").unwrap().state, original_state);
    assert_eq!(sup.view("sample").unwrap().title, "Lines 6");
    assert_eq!(sup.replay(), &original_replay);
    assert_morrow_test_passes(&source, &diff.generated_test_mr.unwrap());

    let error = sup
        .fork_and_replay(id, 2, HostValue::Int(12), false)
        .unwrap_err();
    assert!(error.contains("no host call at index 2"));
    let error = sup
        .fork_and_replay(id, 0, HostValue::Bool(true), false)
        .unwrap_err();
    assert!(error.contains("Int"), "{error}");
}

#[test]
fn generate_regression_test_uses_the_recorded_program_after_reload() {
    let dir = TempDir::new("test-generation");
    let path = dir.write("sample.mr", SOURCE);
    let mut sup = supervisor();
    sup.load_from_file("sample", &path).unwrap();
    let id = recorded_view(&mut sup);
    std::fs::write(&path, SOURCE.replace("Lines ", "Total ")).unwrap();
    assert!(matches!(
        sup.reload_plugin("sample").unwrap(),
        ReloadOutcome::Swapped { .. }
    ));

    assert!(sup.verify_replay(id).unwrap_err().contains("reloaded"));
    let fork = sup
        .fork_and_replay(id, 0, HostValue::Int(3), false)
        .unwrap();
    assert!(fork.forked_outcome.contains("Lines 3"));
    assert!(fork.generated_test_mr.is_none());
    let generated = sup
        .generate_regression_test(id, "view with six lines")
        .unwrap();
    assert!(generated.starts_with("test \"view with six lines\""));
    assert_morrow_test_passes(SOURCE, &generated);
}

#[test]
fn explores_builtin_and_synthetic_pure_exports_with_morrow_statuses() {
    let mut sup = builtin_supervisor();
    sup.load_builtin("outline").unwrap();
    let builtin = sup.explore_plugin("outline", "init").unwrap();
    assert_eq!(builtin.plugin, "outline");
    assert_eq!(builtin.export, "init");
    assert_eq!(builtin.status, "exhaustive_within_domain", "{builtin:#?}");
    assert_eq!(builtin.branches_total, 0, "{builtin:#?}");
    assert!(builtin.trap_witness.is_none());
    assert!(
        sup.explore_plugin("outline", "view")
            .unwrap_err()
            .contains("extern")
    );

    let no_branches = explore_source(
        "standalone",
        "pub fn trap() -> Int { let n = 0\n 1 / n }",
        "trap",
    )
    .unwrap();
    assert_eq!(no_branches.branches_total, 0);
    assert_eq!(no_branches.status, "exhaustive_within_domain");
    assert!(
        no_branches
            .trap_witness
            .unwrap()
            .contains("division by zero")
    );

    let source = format!(
        r#"{SOURCE}
pub fn dead(x: Int) -> Int {{
    if x > 10 {{
        if x < 5 {{ return 3 }}
        return 2
    }}
    0
}}

pub fn trap(x: Int) -> Int {{
    if x == 0 {{ return 1 / x }}
    x
}}
"#
    );
    sup.load_from_source("sample", &source).unwrap();
    let dead = sup.explore_plugin("sample", "dead").unwrap();
    assert_eq!(dead.status, "proven", "{dead:#?}");
    assert_eq!(
        (
            dead.branches_total,
            dead.branches_covered,
            dead.branches_unreachable,
            dead.branches_uncovered
        ),
        (4, 3, 1, 0)
    );
    assert!(dead.trap_witness.is_none());

    let trap = explore_source("standalone", &source, "trap").unwrap();
    assert_eq!(trap.status, "searched", "{trap:#?}");
    assert_eq!(
        (
            trap.branches_total,
            trap.branches_covered,
            trap.branches_unreachable,
            trap.branches_uncovered
        ),
        (2, 2, 0, 0)
    );
    let witness = trap.trap_witness.unwrap();
    assert!(
        witness.contains("trap(0)") && witness.contains("division by zero"),
        "{witness}"
    );
}

#[test]
fn compares_pure_configs_and_exposes_a_counterexample() {
    let config = r#"
import editor
pub fn config() -> editor.EditorConfig { editor.EditorConfig(theme: "dark") }
"#;
    let same = compare_plugin_exports(config, config, "config").unwrap();
    assert!(same.equivalent);
    assert_eq!(same.status, "exhaustive_within_domain");
    assert!(same.witness.is_none());

    let changed =
        compare_plugin_exports(config, &config.replace("dark", "light"), "config").unwrap();
    assert!(!changed.equivalent);
    assert_eq!(changed.status, "counterexample");
    let witness = changed.witness.unwrap();
    assert!(
        witness.contains("config()") && witness.contains("dark") && witness.contains("light"),
        "{witness}"
    );

    let parameterized = "pub fn identity(n: Int) -> Int { n }";
    let searched = compare_plugin_exports(parameterized, parameterized, "identity").unwrap();
    assert_eq!(searched.status, "searched");
    assert!(!searched.equivalent && searched.witness.is_none());
}
