//! The embedded Morrow sources compile, their `test` blocks pass, and `export_reaches`
//! reports exactly the capabilities each one is meant to have.

use std::collections::BTreeSet;

use morrow::{Limits, RenderOptions, export_reaches, run_tests};
use zeile_protocol::{
    ABI_VERSION, BUILTIN_PLUGINS, CONFIG_EXPORT, CapabilityKind, CapabilitySummary, CompiledModule,
    DEFAULT_CONFIG_MR, EDITOR_EXTERNS, EDITOR_INTERFACE_MR, EditorConfig, PLUGIN_EXPORTS,
    PLUGIN_TOTAL_FUEL, ProtocolError, builtin_plugin_source, builtin_plugins_dir,
    compile_builtin_plugin, compile_module, compile_plugin, eval_config, read_plugin_source,
};

/// Run every Morrow `test` block under the plugin fuel budget and fail with rendered traps
/// if any fails.
fn run_morrow_tests(name: &str, module: &CompiledModule) -> usize {
    let limits = Limits {
        fuel: PLUGIN_TOTAL_FUEL,
        ..Limits::default()
    };
    let report = run_tests(&module.program, limits);
    let failures: Vec<String> = report
        .results
        .iter()
        .filter(|t| !t.passed)
        .map(|t| {
            let trap = t
                .trap
                .as_ref()
                .map(|trap| trap.render(Some(&module.sources), RenderOptions::plain()))
                .unwrap_or_default();
            format!("{}: {trap}", t.name)
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{name}: Morrow tests failed:\n{}",
        failures.join("\n")
    );
    assert_eq!(report.failed, 0);
    report.passed
}

fn reaches(module: &CompiledModule, export: &str) -> BTreeSet<String> {
    export_reaches(&module.program, export)
        .unwrap_or_else(|| panic!("missing export `{export}`"))
        .into_iter()
        .collect()
}

fn summary(name: &str) -> CapabilitySummary {
    let module = compile_builtin_plugin(name, false).expect("compiles");
    CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS)
}

#[test]
fn every_builtin_plugin_passes_its_morrow_tests() {
    let expected_minimum = [("outline", 9), ("diagnostics", 6), ("git_status", 10)];
    for (name, minimum) in expected_minimum {
        let module = compile_builtin_plugin(name, true).unwrap_or_else(|e| panic!("{name}: {e}"));
        let passed = run_morrow_tests(name, &module);
        assert!(passed >= minimum, "{name}: only {passed} Morrow tests ran");
    }
}

#[test]
fn default_config_passes_its_morrow_tests() {
    let module = compile_module(DEFAULT_CONFIG_MR, true).expect("compiles");
    assert!(run_morrow_tests("default_config", &module) >= 2);
}

#[test]
fn the_morrow_test_runner_reports_failures() {
    // Guards against a vacuous pass: a failing assertion inside a mock must fail the test.
    let source = r#"
import editor

pub fn go() -> Bool { editor.set_status("hello") }

test "mock assertion fails" {
    mock editor.set_status = |msg| {
        assert_eq(msg, "goodbye")
        true
    }
    assert(go())
}
"#;
    let module = compile_module(source, true).expect("compiles");
    let report = run_tests(&module.program, Limits::default());
    assert_eq!((report.passed, report.failed), (0, 1));
}

#[test]
fn default_config_is_pure_and_evaluates_to_editor_config() {
    let module = compile_module(DEFAULT_CONFIG_MR, false).expect("compiles");
    assert_eq!(
        export_reaches(&module.program, CONFIG_EXPORT),
        Some(Vec::new())
    );
    assert!(CapabilitySummary::for_exports(&module.program, &[CONFIG_EXPORT]).is_pure());

    let config = eval_config(DEFAULT_CONFIG_MR).expect("evaluates");
    let defaults = EditorConfig::default();
    assert_eq!(config.theme, defaults.theme);
    assert_eq!(config.font_size, 14);
    assert_eq!(config.line_height_pct, 140);
    assert_eq!(config.tab_width, 4);
    assert!(config.show_line_numbers && config.markdown_live_conceal);
    assert_eq!(config.plugins, ["outline", "diagnostics", "git_status"]);
    assert_eq!(
        config.keybindings.get("space g").map(String::as_str),
        Some("plugin.git_status")
    );
}

#[test]
fn rust_defaults_match_morrow_record_defaults() {
    let source =
        "import editor\npub fn config() -> editor.EditorConfig { editor.EditorConfig() }\n";
    assert_eq!(
        eval_config(source).expect("evaluates"),
        EditorConfig::default()
    );
}

#[test]
fn impure_config_is_rejected_before_running() {
    let source = r#"
import editor
pub fn config() -> editor.EditorConfig {
    let _ = editor.set_status("side effect")
    editor.EditorConfig()
}
"#;
    assert_eq!(
        eval_config(source),
        Err(ProtocolError::ImpureConfig(vec![
            "editor.set_status".to_owned()
        ]))
    );
    assert!(matches!(
        eval_config("import editor\npub fn other() -> Int { 1 }\n"),
        Err(ProtocolError::MissingExport(name)) if name == "config"
    ));
}

#[test]
fn outline_reaches_navigation_but_never_edits_or_git() {
    let module = compile_builtin_plugin("outline", false).expect("compiles");
    let update = reaches(&module, "update");
    assert!(update.contains("editor.jump_to"), "{update:?}");

    let all = summary("outline");
    for forbidden in [
        "editor.propose_edit",
        "editor.git_stage",
        "editor.git_unstage",
        "editor.git_commit",
        "editor.request_work",
    ] {
        assert!(
            !all.reaches(forbidden),
            "outline must not reach {forbidden}"
        );
    }
    assert_eq!(
        all.kinds,
        BTreeSet::from([
            CapabilityKind::ReadBuffer,
            CapabilityKind::ReadWorkspaceMetadata,
            CapabilityKind::Navigate,
        ])
    );
    assert!(all.unknown.is_empty());
}

#[test]
fn diagnostics_reaches_only_reads_and_jump() {
    let all = summary("diagnostics");
    assert_eq!(
        all.externs,
        BTreeSet::from([
            "editor.diagnostics_json".to_owned(),
            "editor.jump_to".to_owned()
        ])
    );
}

#[test]
fn git_status_truthfully_reports_git_writes() {
    let module = compile_builtin_plugin("git_status", false).expect("compiles");
    let update = reaches(&module, "update");
    for needed in [
        "editor.git_stage",
        "editor.git_unstage",
        "editor.git_commit",
        "editor.open_file",
        "editor.set_status",
        "editor.request_work",
    ] {
        assert!(
            update.contains(needed),
            "update must reach {needed}: {update:?}"
        );
    }
    let all = summary("git_status");
    assert!(all.has(CapabilityKind::GitMutate));
    assert!(all.has(CapabilityKind::AsyncWork));
    assert!(!all.reaches("editor.propose_edit"));
    let prompt = all.describe().join("\n");
    assert!(
        prompt.contains("Change git: can stage files in git, unstage files in git"),
        "{prompt}"
    );
}

#[test]
fn views_and_init_are_read_only_for_every_builtin() {
    for (name, _) in BUILTIN_PLUGINS {
        let module = compile_builtin_plugin(name, false).expect("compiles");
        for export in ["init", "view"] {
            let s = CapabilitySummary::from_reaches(reaches(&module, export));
            assert!(
                !s.kinds.iter().any(|k| k.is_write()),
                "{name}.{export} reaches a write capability: {:?}",
                s.externs
            );
        }
        assert!(
            reaches(&module, "init").is_empty(),
            "{name}.init must be pure"
        );
    }
}

#[test]
fn capability_table_covers_every_interface_extern() {
    let declared: BTreeSet<String> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| format!("editor.{}", rest.split('(').next().unwrap_or_default()))
        .collect();
    let described: BTreeSet<String> = EDITOR_EXTERNS.iter().map(|c| c.name.to_owned()).collect();
    assert_eq!(declared, described);
    assert_eq!(declared.len(), 19);
}

#[test]
fn interface_abi_version_matches_the_rust_constant() {
    let line = EDITOR_INTERFACE_MR
        .lines()
        .find(|l| l.starts_with("pub const ABI_VERSION"))
        .expect("interface declares ABI_VERSION");
    assert_eq!(line, format!("pub const ABI_VERSION = {ABI_VERSION}"));
}

#[test]
fn plugins_load_from_disk_and_match_the_embedded_sources() {
    let dir = builtin_plugins_dir();
    for (name, embedded) in BUILTIN_PLUGINS {
        let on_disk = read_plugin_source(&dir, name).expect("reads");
        assert_eq!(&on_disk, embedded);
        assert_eq!(builtin_plugin_source(name), Some(*embedded));
        compile_plugin(&on_disk, false).expect("compiles from disk");
    }
    assert!(matches!(
        read_plugin_source(&dir, "../editor"),
        Err(ProtocolError::InvalidPluginName(_))
    ));
    assert!(matches!(
        read_plugin_source(&dir, "missing"),
        Err(ProtocolError::Io { .. })
    ));
    assert!(matches!(
        compile_builtin_plugin("nope", false),
        Err(ProtocolError::UnknownPlugin(_))
    ));
}

#[test]
fn a_config_is_not_a_plugin() {
    assert!(matches!(
        compile_plugin(DEFAULT_CONFIG_MR, false),
        Err(ProtocolError::MissingExport(name)) if name == "init"
    ));
}

#[test]
fn compile_errors_are_rendered() {
    let Err(ProtocolError::Compile(msg)) =
        compile_module("import editor\npub fn f() -> Int { \"x\" }\n", false)
    else {
        panic!("expected a compile error");
    };
    assert!(msg.contains("error"), "{msg}");
}
