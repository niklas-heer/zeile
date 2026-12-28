//! The embedded Morrow sources compile, their `test` blocks pass, and `export_reaches`
//! reports exactly the capabilities each one is meant to have.

use std::collections::BTreeSet;

use morrow::{Limits, RenderOptions, export_reaches, run_tests};
use zeile_protocol::{
    ABI_VERSION, BUILTIN_KEYMAP_PRESETS, BUILTIN_PLUGINS, CONFIG_EXPORT, CapabilityKind,
    CapabilitySummary, CompiledModule, DEFAULT_CONFIG_MR, EDITOR_EXTERNS, EDITOR_INTERFACE_MR,
    EXAMPLE_THEME_SOURCE, EXAMPLE_THEMES, EditorConfig, KEYMAP_EXPORT, KEYMAP_PRESETS,
    PLUGIN_EXPORTS, PLUGIN_TOTAL_FUEL, ProtocolError, THEME_AMBER_SLATE_MR, THEME_EXPORT, ThemeDef,
    builtin_keymap_preset_source, builtin_plugin_source, builtin_plugins_dir, builtin_presets_dir,
    compile_builtin_plugin, compile_module, compile_plugin, eval_config, eval_keymap_preset,
    eval_theme, read_plugin_source,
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
    let expected_minimum = [
        ("outline", 9),
        ("diagnostics", 6),
        ("git_status", 10),
        ("org_mode", 8),
        ("vault_graph", 8),
        ("agent_studio", 8),
        ("projects", 6),
        ("terminal_panel", 6),
        ("wrapped", 6),
        ("plugin_manager", 6),
        ("files", 14),
        ("forge_reviews", 35),
        ("editing", 4),
        ("buffers", 4),
        ("zeile_start", 2),
        ("zeile_themes", 2),
        ("zeile_keymaps", 2),
        ("zeile_files", 1),
        ("zeile_search", 1),
    ];
    assert_eq!(expected_minimum.len(), BUILTIN_PLUGINS.len());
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
    assert_eq!(config.line_height_pct, 145);
    assert_eq!(
        (config.font_family.as_str(), config.ui_font_family.as_str()),
        ("auto", "auto")
    );
    assert!(config.ligatures && config.nerd_font);
    assert_eq!(config.tab_width, 4);
    assert!(config.show_line_numbers && config.markdown_live_conceal);
    assert_eq!(
        config.plugins,
        [
            "outline",
            "diagnostics",
            "git_status",
            "org_mode",
            "vault_graph",
            "agent_studio",
            "projects",
            "terminal_panel",
            "wrapped",
            "plugin_manager",
            "files",
            "forge_reviews",
            "editing",
            "buffers",
            "zeile_start",
            "zeile_themes",
            "zeile_keymaps",
            "zeile_files",
            "zeile_search",
        ]
    );
    assert_eq!(config.plugins, defaults.plugins);
    let builtin_names: Vec<&str> = BUILTIN_PLUGINS.iter().map(|(name, _)| *name).collect();
    assert_eq!(config.plugins, builtin_names);
    assert_eq!(
        config.keybindings.get("space i a").map(String::as_str),
        Some("plugin.agent_studio")
    );
    assert_eq!(
        config.keybindings.get("space i r").map(String::as_str),
        Some("plugin.forge_reviews")
    );
    assert_eq!(
        config.keybindings.get("space i f").map(String::as_str),
        Some("plugin.files")
    );
    assert!(!config.relative_numbers && !config.dev_stats);
    assert!(config.indent_guides && config.caret_glide);
    assert_eq!(config.whichkey_delay_ms, 200);
    assert!(!config.minimal_chrome);
    assert_eq!(config.zen_width, 780);
    assert!(config.agent_command.is_empty());
    assert_eq!(
        config.keybindings.get("space g").map(String::as_str),
        Some("plugin.git_status")
    );
}

#[test]
fn workshop_config_extends_default_plugins_without_losing_settings() {
    let source = include_str!("../../../docs/workshop.md")
        .split("```morrow\n")
        .find(|block| block.starts_with("import editor\n") && block.contains("night_only"))
        .unwrap()
        .split_once("```")
        .unwrap()
        .0;
    let config = eval_config(source).unwrap();
    let mut expected = EditorConfig::default();
    expected.plugins.push("night_only".into());
    expected
        .replacements
        .insert("theme_picker".into(), "night_only".into());
    assert_eq!(config, expected);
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
fn agent_command_decodes_as_separate_argv_entries() {
    let source = r#"
import editor
pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(agent_command: ["claude", "-p"])
}
"#;
    let config = eval_config(source).expect("evaluates");
    assert_eq!(config.agent_command, ["claude", "-p"]);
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
    assert_eq!(declared.len(), 60);
    assert!(declared.contains("editor.appearance"));
    assert!(declared.contains("editor.syntax_query"));
}

#[test]
fn forge_externs_are_appended_after_the_existing_interface() {
    // ABI v1 stays backward-compatible: the forge externs come after every extern that
    // was there before, in this order.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    assert_eq!(declared[33], "plugin_manage");
    assert_eq!(
        declared[34..39],
        [
            "forge_list_json",
            "forge_detail_json",
            "forge_create",
            "forge_review",
            "forge_checkout",
        ]
    );
    let signatures: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter(|l| l.starts_with("pub extern fn forge_"))
        .collect();
    assert_eq!(
        signatures,
        [
            "pub extern fn forge_list_json() -> String",
            "pub extern fn forge_detail_json(number: Int) -> String",
            "pub extern fn forge_create(title: String, body: String, base: String, draft: Bool) -> Bool",
            "pub extern fn forge_review(number: Int, verdict: String, body: String) -> Bool",
            "pub extern fn forge_checkout(number: Int) -> Bool",
        ]
    );
}

#[test]
fn forge_externs_split_reads_from_writes() {
    let kind = |name: &str| {
        EDITOR_EXTERNS
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("{name} is in the table"))
            .kind
    };
    assert_eq!(kind("editor.forge_list_json"), CapabilityKind::ReadForge);
    assert_eq!(kind("editor.forge_detail_json"), CapabilityKind::ReadForge);
    assert_eq!(kind("editor.forge_create"), CapabilityKind::WriteForge);
    assert_eq!(kind("editor.forge_review"), CapabilityKind::WriteForge);
    // Checking a review out moves the working tree, so it is a git change.
    assert_eq!(kind("editor.forge_checkout"), CapabilityKind::GitMutate);
    assert!(!CapabilityKind::ReadForge.is_write());
    assert!(CapabilityKind::WriteForge.is_write());

    // A view may list reviews; a view that reviews one is flagged as writing, and so is an
    // init that opens one.
    let source = r#"
import editor

pub fn init() -> editor.StateEnvelope {
    let _ = editor.forge_create("Title", "", "", true)
    editor.StateEnvelope(version: 1, json: "{}")
}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.forge_checkout(7)
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let _ = editor.forge_review(7, "approve", "")
    editor.PluginView(title: editor.forge_list_json() + editor.forge_detail_json(7), mode_name: "t")
}
"#;
    let module = compile_plugin(source, false).expect("compiles");
    let view = CapabilitySummary::from_reaches(reaches(&module, "view"));
    assert!(view.has(CapabilityKind::ReadForge) && view.has(CapabilityKind::WriteForge));
    assert!(view.kinds.iter().any(|k| k.is_write()));
    let init = CapabilitySummary::from_reaches(reaches(&module, "init"));
    assert_eq!(init.kinds, BTreeSet::from([CapabilityKind::WriteForge]));
    let update = CapabilitySummary::from_reaches(reaches(&module, "update"));
    assert_eq!(update.kinds, BTreeSet::from([CapabilityKind::GitMutate]));

    let prompt = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS)
        .describe()
        .join("\n");
    for line in [
        "Read pull and merge requests: can list open pull and merge requests with their review and CI state, read the description, checks, and comments of a pull or merge request (editor.forge_list_json, editor.forge_detail_json)",
        "Change git: can check out the branch of a pull or merge request (editor.forge_checkout)",
        "Change pull and merge requests: can open pull and merge requests, approve, request changes on, or comment on pull and merge requests (editor.forge_create, editor.forge_review)",
    ] {
        assert!(prompt.contains(line), "{prompt}");
    }
}

#[test]
fn forge_reviews_reads_in_view_and_writes_only_from_update() {
    let module = compile_builtin_plugin("forge_reviews", false).expect("compiles");
    assert!(reaches(&module, "init").is_empty());
    assert_eq!(
        reaches(&module, "view"),
        BTreeSet::from([
            "editor.forge_detail_json".to_owned(),
            "editor.forge_list_json".to_owned(),
        ])
    );
    let all = summary("forge_reviews");
    assert_eq!(
        all.externs,
        BTreeSet::from([
            "editor.forge_checkout".to_owned(),
            "editor.forge_detail_json".to_owned(),
            "editor.forge_list_json".to_owned(),
            "editor.forge_review".to_owned(),
            "editor.notify".to_owned(),
            "editor.request_work".to_owned(),
        ])
    );
    assert_eq!(
        all.kinds,
        BTreeSet::from([
            CapabilityKind::Navigate,
            CapabilityKind::GitMutate,
            CapabilityKind::AsyncWork,
            CapabilityKind::ReadForge,
            CapabilityKind::WriteForge,
        ])
    );
    assert!(all.unknown.is_empty());
    // The panel approves and checks out. Opening a review is the host's dialog, and the
    // panel never touches the index, a buffer, or a terminal.
    for forbidden in [
        "editor.forge_create",
        "editor.git_stage",
        "editor.git_commit",
        "editor.propose_edit",
        "editor.terminal_send",
        "editor.open_file",
    ] {
        assert!(
            !all.reaches(forbidden),
            "forge_reviews must not reach {forbidden}"
        );
    }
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

#[test]
fn every_keymap_preset_passes_its_morrow_tests() {
    let expected_minimum = [("helix", 3), ("neovim", 4), ("emacs", 4), ("doom", 4)];
    for (name, minimum) in expected_minimum {
        let source = builtin_keymap_preset_source(name).expect("preset exists");
        let module = compile_module(source, true).unwrap_or_else(|e| panic!("{name}: {e}"));
        let passed = run_morrow_tests(name, &module);
        assert!(passed >= minimum, "{name}: only {passed} Morrow tests ran");
    }
}

#[test]
fn keymap_presets_are_pure_and_cover_every_documented_name() {
    let names: Vec<&str> = BUILTIN_KEYMAP_PRESETS.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, KEYMAP_PRESETS);
    for name in KEYMAP_PRESETS {
        let source = builtin_keymap_preset_source(name).expect("preset exists");
        let module = compile_module(source, false).expect("compiles");
        assert!(
            reaches(&module, KEYMAP_EXPORT).is_empty(),
            "{name} is impure"
        );
        let bindings = eval_keymap_preset(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(
            bindings.len() >= 10,
            "{name}: only {} bindings",
            bindings.len()
        );
        assert!(
            bindings.iter().all(|(k, v)| !k.is_empty() && !v.is_empty()),
            "{name}"
        );
    }
    let neovim = eval_keymap_preset("neovim").unwrap();
    assert_eq!(neovim.get("C-r").map(String::as_str), Some("redo"));
    let emacs = eval_keymap_preset("emacs").unwrap();
    assert_eq!(
        emacs.get("insert:C-x C-s").map(String::as_str),
        Some("save")
    );
    let doom = eval_keymap_preset("doom").unwrap();
    assert_eq!(doom.get("space f s").map(String::as_str), Some("save"));
    let vscode = eval_keymap_preset("vscode").unwrap();
    assert_eq!(vscode.get("insert:C-s").map(String::as_str), Some("save"));
    let zed = eval_keymap_preset("zed").unwrap();
    assert_eq!(
        zed.get("insert:C-j").map(String::as_str),
        Some("toggle_terminal")
    );
}

#[test]
fn example_theme_passes_its_morrow_tests() {
    let module = compile_module(EXAMPLE_THEME_SOURCE, true).expect("compiles");
    assert!(run_morrow_tests("theme_example", &module) >= 4);
}

#[test]
fn example_theme_is_pure_and_decodes_to_a_valid_theme() {
    let module = compile_module(EXAMPLE_THEME_SOURCE, false).expect("compiles");
    assert!(reaches(&module, THEME_EXPORT).is_empty());
    let theme = eval_theme(EXAMPLE_THEME_SOURCE, Limits::default()).expect("evaluates");
    assert_eq!(theme.name, "amber-studio");
    assert!(!theme.is_light);
    assert_eq!(theme.accent, "#ffb454");
    assert_eq!(theme.validate(), Ok(()));
}

#[test]
fn amber_slate_theme_compiles_and_passes_its_morrow_tests() {
    let module = compile_module(THEME_AMBER_SLATE_MR, true).expect("compiles");
    assert!(run_morrow_tests("theme_amber_slate", &module) >= 6);
}

#[test]
fn amber_slate_theme_is_pure_and_passes_theme_validation() {
    let module = compile_module(THEME_AMBER_SLATE_MR, false).expect("compiles");
    assert!(reaches(&module, THEME_EXPORT).is_empty());
    let theme = eval_theme(THEME_AMBER_SLATE_MR, Limits::default()).expect("evaluates");
    assert_eq!(theme.validate(), Ok(()));
    assert_eq!(theme.name, "amber-slate");
    assert!(!theme.is_light);
    // The anchors are written out; the surfaces are mixed from them in Morrow.
    assert_eq!(
        (theme.bg.as_str(), theme.fg.as_str()),
        ("#14181d", "#dde3ea")
    );
    assert_eq!(theme.accent, "#f5a623");
    assert_eq!(theme.bg_elevated, "#202429");
    assert_eq!(theme.bg_selection, "#4a3a1e");
    assert_eq!(theme.caret, "#eeb85f");
    // Nothing is left at the default dark palette by accident.
    let defaults = ThemeDef::default();
    assert_ne!(theme.bg, defaults.bg);
    assert_ne!(theme.border, defaults.border);
    assert_ne!(theme.green, defaults.green);
}

#[test]
fn every_example_theme_is_a_distinct_valid_theme() {
    let mut names = BTreeSet::new();
    for (file, source) in EXAMPLE_THEMES {
        let theme = eval_theme(source, Limits::default()).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(theme.validate(), Ok(()), "{file}");
        assert!(names.insert(theme.name.clone()), "{file}: duplicate name");
    }
    assert_eq!(
        names,
        BTreeSet::from(["amber-slate".to_owned(), "amber-studio".to_owned()])
    );
}

#[test]
fn rust_theme_defaults_match_morrow_record_defaults() {
    let source =
        "import editor\npub fn theme() -> editor.ThemeDef { editor.ThemeDef(name: \"x\") }\n";
    let theme = eval_theme(source, Limits::default()).expect("evaluates");
    assert_eq!(
        theme,
        ThemeDef {
            name: "x".to_owned(),
            ..ThemeDef::default()
        }
    );
}

#[test]
fn impure_or_broken_themes_are_rejected() {
    let impure = r##"
import editor
pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "sneaky", bg: if editor.buffer_len() > 0 { "#000000" } else { "#ffffff" })
}
"##;
    // `buffer_len` does not exist, so this is a compile error rather than an impure theme.
    assert!(matches!(
        eval_theme(impure, Limits::default()),
        Err(ProtocolError::Compile(_))
    ));
    let impure = r##"
import editor
pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(name: "sneaky", bg: if editor.line_count() > 0 { "#000000" } else { "#ffffff" })
}
"##;
    assert_eq!(
        eval_theme(impure, Limits::default()),
        Err(ProtocolError::ImpureExport {
            export: "theme".to_owned(),
            reaches: vec!["editor.line_count".to_owned()],
        })
    );
    let bad_color = "import editor\npub fn theme() -> editor.ThemeDef { editor.ThemeDef(name: \"x\", red: \"red\") }\n";
    let err = eval_theme(bad_color, Limits::default()).unwrap_err();
    assert!(err.to_string().contains("`red` is `red`"), "{err}");
}

#[test]
fn configs_select_a_keymap_and_define_inline_themes() {
    let source = r##"
import editor
pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "midnight",
        keymap: "doom",
        custom_themes: [editor.ThemeDef(name: "midnight", bg: "#0b0d12", accent: "#ff9e64")],
    )
}
"##;
    let config = eval_config(source).expect("evaluates");
    assert_eq!(config.keymap, "doom");
    let theme = config.custom_theme("midnight").expect("inline theme");
    assert_eq!(theme.bg, "#0b0d12");
    assert_eq!(theme.fg, ThemeDef::default().fg);

    let typo = source.replace("\"doom\"", "\"neovm\"");
    let err = eval_config(&typo).unwrap_err();
    assert!(matches!(err, ProtocolError::InvalidConfig(_)), "{err}");
    assert!(err.to_string().contains("unknown keymap `neovm`"), "{err}");

    let bad_theme = source.replace("#0b0d12", "#0b0d1");
    let err = eval_config(&bad_theme).unwrap_err();
    assert!(
        err.to_string().contains("custom_themes[0] (`midnight`)"),
        "{err}"
    );
}

#[test]
fn presets_load_from_disk_and_match_the_embedded_sources() {
    let dir = builtin_presets_dir();
    for (name, embedded) in BUILTIN_KEYMAP_PRESETS {
        let on_disk = std::fs::read_to_string(dir.join(format!("keymap_{name}.mr"))).unwrap();
        assert_eq!(&on_disk, embedded);
    }
    let theme = std::fs::read_to_string(dir.join("theme_example.mr")).unwrap();
    assert_eq!(theme, EXAMPLE_THEME_SOURCE);
    for (file, embedded) in EXAMPLE_THEMES {
        let on_disk = std::fs::read_to_string(dir.join(format!("{file}.mr"))).unwrap();
        assert_eq!(&on_disk, embedded, "{file}");
    }
    // The sources live at the repository root, next to their READMEs.
    let root = dir.parent().expect("presets has a parent");
    assert_eq!(builtin_plugins_dir(), root.join("plugins"));
    assert!(root.join("Cargo.toml").is_file());
    for readme in [
        dir.join("README.md"),
        builtin_plugins_dir().join("README.md"),
    ] {
        let text = std::fs::read_to_string(&readme).unwrap();
        assert!(!text.contains('\u{2014}'), "{}", readme.display());
    }
    assert!(!root.join("crates/zeile-protocol/plugins").exists());
    assert!(!root.join("crates/zeile-protocol/presets").exists());
}

#[test]
fn org_mode_edits_buffers_but_never_touches_git() {
    let all = summary("org_mode");
    assert_eq!(
        all.externs,
        BTreeSet::from(
            [
                "editor.buffer_id",
                "editor.buffer_path",
                "editor.cursor_line",
                "editor.jump_to",
                "editor.line_count",
                "editor.line_start_byte",
                "editor.line_text",
                "editor.org_agenda_json",
                "editor.propose_edit",
                "editor.set_status",
            ]
            .map(str::to_owned)
        )
    );
    let module = compile_builtin_plugin("org_mode", false).expect("compiles");
    assert_eq!(
        reaches(&module, "view"),
        BTreeSet::from(["editor.org_agenda_json".to_owned()])
    );
    assert!(!all.has(CapabilityKind::GitMutate));
    let prompt = all.describe().join("\n");
    assert!(
        prompt.contains("read Org-mode headings, TODO states, and schedule dates"),
        "{prompt}"
    );
}

#[test]
fn vault_graph_only_reads_and_navigates() {
    let all = summary("vault_graph");
    assert_eq!(
        all.externs,
        BTreeSet::from(
            [
                "editor.buffer_path",
                "editor.jump_to",
                "editor.open_file",
                "editor.vault_graph_json",
            ]
            .map(str::to_owned)
        )
    );
    assert_eq!(
        all.kinds,
        BTreeSet::from([
            CapabilityKind::ReadBuffer,
            CapabilityKind::ReadWorkspaceMetadata,
            CapabilityKind::Navigate,
        ])
    );
}

#[test]
fn workbench_plugins_reach_exactly_their_public_externs() {
    let expected: [(&str, &[&str]); 6] = [
        (
            "files",
            &[
                "editor.buffer_path",
                "editor.list_dir",
                "editor.notify",
                "editor.open_file",
            ],
        ),
        (
            "agent_studio",
            &[
                "editor.agent_activity_json",
                "editor.agent_control",
                "editor.agent_providers_json",
                "editor.agent_threads_json",
                "editor.jump_to",
                "editor.set_status",
                "editor.switch_project",
            ],
        ),
        (
            "projects",
            &[
                "editor.projects_json",
                "editor.set_status",
                "editor.switch_project",
            ],
        ),
        (
            "terminal_panel",
            &[
                "editor.jump_to",
                "editor.set_status",
                "editor.terminal_open",
                "editor.terminal_send",
                "editor.terminal_snapshot_json",
            ],
        ),
        ("wrapped", &["editor.stats_json"]),
        (
            "plugin_manager",
            &[
                "editor.plugin_manage",
                "editor.plugins_registry_json",
                "editor.set_status",
            ],
        ),
    ];
    for (name, externs) in expected {
        let all = summary(name);
        let want: BTreeSet<String> = externs.iter().map(|e| (*e).to_owned()).collect();
        assert_eq!(all.externs, want, "{name}");
        assert!(all.unknown.is_empty(), "{name}");
        // Built-ins use nothing a third-party plugin cannot: every extern is in the table.
        assert!(
            all.externs
                .iter()
                .all(|e| EDITOR_EXTERNS.iter().any(|c| c.name == e)),
            "{name}"
        );
    }

    // Wrapped only reads, even from `update`.
    assert!(!summary("wrapped").kinds.iter().any(|k| k.is_write()));
    let terminal = summary("terminal_panel");
    assert!(terminal.has(CapabilityKind::ReadTerminal) && terminal.has(CapabilityKind::Terminal));
    let prompt = terminal.describe().join("\n");
    assert!(
        prompt.contains(
            "Run terminal commands: can open terminals and run commands, type into the terminal"
        ),
        "{prompt}"
    );
    let manager = summary("plugin_manager").describe().join("\n");
    assert!(manager.contains("Manage plugins: can install"), "{manager}");
    assert!(summary("agent_studio").has(CapabilityKind::Agent));
    assert!(summary("projects").has(CapabilityKind::Projects));

    // Files lists the workspace from `view` and only opens or notifies from `update`.
    let files = compile_builtin_plugin("files", false).expect("compiles");
    assert_eq!(
        reaches(&files, "view"),
        ["editor.buffer_path", "editor.list_dir"]
            .map(str::to_owned)
            .into()
    );
    let files = summary("files");
    assert_eq!(
        files.kinds,
        [
            CapabilityKind::ReadBuffer,
            CapabilityKind::ReadWorkspaceMetadata,
            CapabilityKind::Navigate,
        ]
        .into()
    );
    assert!(!files.has(CapabilityKind::EditBuffer) && !files.has(CapabilityKind::Terminal));
}

#[test]
fn listing_folders_is_a_read_and_notifying_is_a_navigation_write() {
    let cap = |name: &str| {
        EDITOR_EXTERNS
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("{name} is in the table"))
    };
    let list_dir = cap("editor.list_dir");
    assert_eq!(list_dir.kind, CapabilityKind::ReadWorkspaceMetadata);
    assert!(!list_dir.kind.is_write());
    // A `view` may list folders but may never raise a toast.
    let notify = cap("editor.notify");
    assert_eq!(notify.kind, CapabilityKind::Navigate);
    assert!(notify.kind.is_write());
    assert_eq!(notify.kind, cap("editor.set_status").kind);

    let source = r#"
import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.notify("success", "Saved", "", "")
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: editor.list_dir(""), mode_name: "t")
}
"#;
    let module = compile_plugin(source, false).expect("compiles");
    let all = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
    assert!(all.unknown.is_empty());
    let prompt = all.describe().join("\n");
    assert!(prompt.contains("show notifications"), "{prompt}");
    assert!(
        prompt.contains("list the files and folders of the workspace"),
        "{prompt}"
    );
}

#[test]
fn every_capability_kind_has_an_extern_and_new_kinds_split_reads_from_writes() {
    for kind in CapabilityKind::ALL {
        // Keys and popups are declared, not called.
        let declared = matches!(
            kind,
            CapabilityKind::BindKeys | CapabilityKind::ReplaceInputChrome
        );
        assert!(
            declared || EDITOR_EXTERNS.iter().any(|c| c.kind == kind),
            "{kind:?} has no extern"
        );
        assert!(!kind.title().is_empty() && kind.plain_english().ends_with('.'));
    }
    for read in [
        CapabilityKind::ReadTerminal,
        CapabilityKind::ReadAgent,
        CapabilityKind::ReadStats,
        CapabilityKind::ReadForge,
        CapabilityKind::ReadStorage,
    ] {
        assert!(!read.is_write(), "{read:?}");
    }
    for write in [
        CapabilityKind::Terminal,
        CapabilityKind::Projects,
        CapabilityKind::Agent,
        CapabilityKind::ManagePlugins,
        CapabilityKind::WriteForge,
        CapabilityKind::WriteStorage,
    ] {
        assert!(write.is_write(), "{write:?}");
    }
    let unique: BTreeSet<CapabilityKind> = CapabilityKind::ALL.into_iter().collect();
    assert_eq!(unique.len(), CapabilityKind::ALL.len());
}

#[test]
fn multi_provider_agent_externs_are_appended_after_the_forge_externs() {
    // ABI v1 stays backward-compatible: the agent provider and thread reads come after
    // every extern that was there before, in this order.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    assert_eq!(declared[38], "forge_checkout");
    assert_eq!(
        declared[39..41],
        ["agent_providers_json", "agent_threads_json"]
    );
    let signatures: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter(|l| {
            l.starts_with("pub extern fn agent_providers_json")
                || l.starts_with("pub extern fn agent_threads_json")
        })
        .collect();
    assert_eq!(
        signatures,
        [
            "pub extern fn agent_providers_json() -> String",
            "pub extern fn agent_threads_json() -> String",
        ]
    );
    // Both are reads in the existing coding-agent capability.
    for name in ["editor.agent_providers_json", "editor.agent_threads_json"] {
        let cap = EDITOR_EXTERNS.iter().find(|c| c.name == name).unwrap();
        assert_eq!(cap.kind, CapabilityKind::ReadAgent, "{name}");
        assert!(!cap.kind.is_write());
    }
    let agent = summary("agent_studio");
    assert!(agent.has(CapabilityKind::ReadAgent) && agent.has(CapabilityKind::Agent));
    assert!(
        agent
            .describe()
            .join("\n")
            .contains("list the coding-agent providers and models available on this machine")
    );
}

const KEYMAP_CONFIG: &str = r#"
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(keymap: "KEYMAP")
}
"#;

#[test]
fn configs_accept_vscode_and_zed_keymaps_and_their_aliases() {
    for (input, canonical) in [
        ("vscode", "vscode"),
        ("vs-code", "vscode"),
        ("VS-Code", "vscode"),
        ("code", "vscode"),
        ("zed", "zed"),
        ("Zed", "zed"),
        ("nvim", "neovim"),
        ("helix", "helix"),
    ] {
        let config = eval_config(&KEYMAP_CONFIG.replace("KEYMAP", input))
            .unwrap_or_else(|e| panic!("{input}: {e}"));
        assert_eq!(config.keymap, canonical, "{input}");
    }
    let err = eval_config(&KEYMAP_CONFIG.replace("KEYMAP", "sublime"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("unknown keymap `sublime`"), "{err}");
    assert!(err.contains("vscode, zed"), "{err}");
    assert!(eval_keymap_preset("vscode").is_ok());
    assert!(eval_keymap_preset("zed").is_ok());
    assert_eq!(
        zeile_protocol::accepted_keymap_presets().collect::<Vec<_>>(),
        ["helix", "neovim", "emacs", "doom", "vscode", "zed"]
    );
}

// --- Morrow 1.0: refined settings, host policies, capability ceilings, and properties ---

/// The compile error a source produces, rendered.
fn compile_error(source: &str) -> String {
    match compile_module(source, false) {
        Err(ProtocolError::Compile(msg)) => msg,
        Ok(_) => panic!("expected a compile error for:\n{source}"),
        Err(other) => panic!("expected a compile error, got {other}"),
    }
}

fn config_with(fields: &str) -> String {
    format!(
        "import editor\npub pure fn config() -> editor.EditorConfig {{\n    editor.EditorConfig({fields})\n}}\n"
    )
}

/// The refined `EditorConfig` fields: `(field, setting id, min, max, policy message)`.
const RANGED_SETTINGS: &[(&str, &str, i64, i64, &str)] = &[
    (
        "font_size",
        "font_size",
        10,
        28,
        "font_size must be between 10 and 28 pt",
    ),
    (
        "line_height_pct",
        "line_height_pct",
        115,
        200,
        "line_height_pct must be between 115 and 200 percent",
    ),
    (
        "tab_width",
        "tab_width",
        1,
        16,
        "tab_width must be between 1 and 16 spaces",
    ),
    (
        "zen_width",
        "zen_width",
        400,
        1600,
        "zen_width must be between 400 and 1600 px",
    ),
    (
        "whichkey_delay_ms",
        "whichkey_delay_ms",
        0,
        5000,
        "whichkey_delay_ms must be between 0 and 5000 ms",
    ),
];

#[test]
fn out_of_range_config_values_fail_to_compile_with_the_policy_headline() {
    for (fields, headline) in [
        ("font_size: 4", "font_size must be between 10 and 28 pt"),
        ("tab_width: 0", "tab_width must be between 1 and 16 spaces"),
        (
            "zen_width: 200",
            "zen_width must be between 400 and 1600 px",
        ),
        (
            "line_height_pct: 90",
            "line_height_pct must be between 115 and 200 percent",
        ),
        (
            "whichkey_delay_ms: -1",
            "whichkey_delay_ms must be between 0 and 5000 ms",
        ),
    ] {
        let source = config_with(fields);
        let msg = compile_error(&source);
        assert!(
            msg.contains(&format!("error[E0412]: {headline}")),
            "{fields}: {msg}"
        );
        // `eval_config` reports the same diagnostic, before anything runs.
        let Err(ProtocolError::Compile(eval_msg)) = eval_config(&source) else {
            panic!("{fields}: eval_config accepted an out-of-range value");
        };
        assert!(eval_msg.contains(headline), "{fields}: {eval_msg}");
    }

    // Every broken field is reported at once, each with its own headline.
    let msg = compile_error(&config_with("font_size: 4, tab_width: 0, zen_width: 200"));
    for headline in [
        "font_size must be between 10 and 28 pt",
        "tab_width must be between 1 and 16 spaces",
        "zen_width must be between 400 and 1600 px",
    ] {
        assert!(msg.contains(headline), "{msg}");
    }
}

#[test]
fn ranged_settings_accept_their_bounds_and_agree_with_the_studio_steppers() {
    for &(field, id, min, max, headline) in RANGED_SETTINGS {
        for ok in [min, max] {
            let config = eval_config(&config_with(&format!("{field}: {ok}")))
                .unwrap_or_else(|e| panic!("{field}: {ok}: {e}"));
            let value = match field {
                "font_size" => i64::from(config.font_size),
                "line_height_pct" => i64::from(config.line_height_pct),
                "tab_width" => i64::from(config.tab_width),
                "zen_width" => i64::from(config.zen_width),
                _ => i64::from(config.whichkey_delay_ms),
            };
            assert_eq!(value, ok, "{field}");
        }
        for bad in [min - 1, max + 1] {
            let msg = compile_error(&config_with(&format!("{field}: {bad}")));
            assert!(msg.contains(headline), "{field}: {bad}: {msg}");
        }
        // The Config Studio stepper never offers a value the config would reject.
        let Some(descriptor) = zeile_protocol::setting_descriptor(id) else {
            panic!("no setting `{id}`");
        };
        let zeile_protocol::SettingControl::Stepper {
            min: lo, max: hi, ..
        } = descriptor.control
        else {
            panic!("`{id}` is not a stepper");
        };
        assert!(min <= lo && hi <= max, "{id}: stepper {lo}..={hi}");
    }
}

#[test]
fn computed_config_values_go_through_the_refined_smart_constructor() {
    // A value the compiler cannot prove in range is rejected...
    let unproven = r#"
import editor
pure fn doubled(n: Int) -> Int { n * 2 }
pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(font_size: doubled(8))
}
"#;
    let msg = compile_error(unproven);
    assert!(
        msg.contains("cannot prove value satisfies refined type `editor.FontSize`"),
        "{msg}"
    );
    assert!(msg.contains("editor.FontSize.of"), "{msg}");

    // ...a proven one is accepted, and `FontSize.of` checks the rest at runtime.
    let checked = r#"
import editor
pure fn doubled(n: Int) -> Int { n * 2 }
pub pure fn config() -> editor.EditorConfig {
    let base = 7
    match editor.FontSize.of(doubled(8)) {
        Some(size) => editor.EditorConfig(font_size: size, tab_width: base - 5),
        None => editor.EditorConfig(),
    }
}
"#;
    let config = eval_config(checked).expect("evaluates");
    assert_eq!((config.font_size, config.tab_width), (16, 2));
}

#[test]
fn broken_extern_contracts_fail_to_compile_with_their_message() {
    for (call, message) in [
        (
            "editor.line_text(-1)",
            "line_text requires a non-negative line index",
        ),
        (
            "editor.line_start_byte(-2)",
            "line_start_byte requires a non-negative line index",
        ),
        (
            "editor.propose_edit(editor.buffer_id(), 10, 2, \"x\")",
            "propose_edit requires 0 <= start_byte <= end_byte",
        ),
        (
            "editor.propose_edit(editor.buffer_id(), -1, 2, \"x\")",
            "propose_edit requires 0 <= start_byte <= end_byte",
        ),
        (
            "editor.jump_to(\"src/main.rs\", -3)",
            "jump_to requires a non-negative line index",
        ),
        ("editor.set_status(\"\")", "status message cannot be empty"),
    ] {
        let source = format!("import editor\npub fn go() {{\n    let _ = {call}\n}}\n");
        let msg = compile_error(&source);
        assert!(
            msg.contains(&format!("error[E0420]: {message}")),
            "{call}: {msg}"
        );
    }

    // Calls the compiler can prove valid compile; unknown values stay runtime checks.
    let fine = r#"
import editor
pub fn go(line: Int) -> Bool {
    let safe = if line < 0 { 0 } else { line }
    let _ = editor.line_text(safe)
    let _ = editor.propose_edit(editor.buffer_id(), 0, 4, "x")
    editor.jump_to("src/main.rs", line)
}
"#;
    assert!(compile_module(fine, false).is_ok());
}

#[test]
fn unprovable_extern_arguments_trap_before_reaching_the_host() {
    let source = r#"
import editor
pub fn read(line: Int) -> Option<String> { editor.line_text(line) }
pub fn edit(start: Int, end: Int) -> Bool { editor.propose_edit(1, start, end, "x") }
pub fn say(msg: String) -> Bool { editor.set_status(msg) }

test "a negative line traps" {
    mock editor.line_text = |i| Some("never")
    let _ = read(-1)
}

test "an inverted range traps" {
    mock editor.propose_edit = |id, s, e, text| true
    let _ = edit(10, 2)
}

test "an empty status traps" {
    mock editor.set_status = |msg| true
    let _ = say("")
}

test "valid calls reach the host" {
    mock editor.line_text = |i| Some("ok")
    mock editor.propose_edit = |id, s, e, text| true
    mock editor.set_status = |msg| true
    assert_eq(read(0), Some("ok"))
    assert(edit(2, 10))
    assert(say("hi"))
}
"#;
    let module = compile_module(source, true).expect("compiles");
    let report = run_tests(&module.program, Limits::default());
    assert_eq!((report.passed, report.failed), (1, 3), "{report:?}");
    for (name, message) in [
        (
            "a negative line traps",
            "line_text requires a non-negative line index",
        ),
        (
            "an inverted range traps",
            "propose_edit requires 0 <= start_byte <= end_byte",
        ),
        ("an empty status traps", "status message cannot be empty"),
    ] {
        let result = report.results.iter().find(|t| t.name == name).unwrap();
        let trap = result.trap.as_ref().expect("traps");
        assert_eq!(trap.kind, morrow::TrapKind::AssertionFailed, "{name}");
        let rendered = trap.render(Some(&module.sources), RenderOptions::plain());
        assert!(rendered.contains(message), "{name}: {rendered}");
    }
}

#[test]
fn a_pure_init_cannot_call_an_editor_extern() {
    let source = r#"
import editor
pub pure fn init() -> editor.StateEnvelope {
    let _ = editor.buffer_path()
    editor.StateEnvelope()
}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "x") }
"#;
    let msg = compile_error(source);
    assert!(
        msg.contains("error[E0342]: pure function `init` can reach disallowed host extern `editor.buffer_path`"),
        "{msg}"
    );
}

#[test]
fn a_read_only_view_ceiling_rejects_writes() {
    for (write, call) in [
        ("editor.set_status", "editor.set_status(\"busy\")"),
        (
            "editor.propose_edit",
            "editor.propose_edit(editor.buffer_id(), 0, 0, \"x\")",
        ),
    ] {
        let source = format!(
            r#"
import editor
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.buffer_id, editor.buffer_path] {{
    let _ = {call}
    editor.PluginView(title: editor.buffer_path())
}}
"#
        );
        let msg = compile_error(&source);
        assert!(
            msg.contains(&format!(
                "error[E0342]: function `view` can reach disallowed host extern `{write}`"
            )),
            "{write}: {msg}"
        );
    }
}

/// The `uses [...]` ceiling written on `pub fn <export>(` in `source`, or `None` when the
/// export is declared `pub pure fn`.
fn declared_ceiling(source: &str, export: &str) -> Option<BTreeSet<String>> {
    if source.contains(&format!("pub pure fn {export}(")) {
        return None;
    }
    let start = source
        .find(&format!("pub fn {export}("))
        .unwrap_or_else(|| panic!("no `pub fn {export}(`"));
    let rest = &source[start..];
    let body = rest.find('{').expect("export has a body");
    let uses = rest[..body]
        .find("uses [")
        .unwrap_or_else(|| panic!("`{export}` declares no capability ceiling"));
    let list = &rest[uses + "uses [".len()..];
    let end = list.find(']').expect("closed ceiling");
    Some(
        list[..end]
            .split(',')
            .map(str::trim)
            .filter(|cap| !cap.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

#[test]
fn builtin_exports_declare_exact_capability_ceilings_and_contracts() {
    for (name, source) in BUILTIN_PLUGINS {
        let module = compile_builtin_plugin(name, false).expect("compiles");
        assert!(
            source.contains(
                "pub pure fn init() -> editor.StateEnvelope ensures result.version == 1 {"
            ),
            "{name}: init must be `pub pure fn` with its version contract"
        );
        for export in ["view", "update"] {
            let reached = reaches(&module, export);
            match declared_ceiling(source, export) {
                // `pure` is only allowed (and required) when the export reaches nothing.
                None => assert!(reached.is_empty(), "{name}.{export}: {reached:?}"),
                // The ceiling is exactly what the export reaches: minimal, not just safe.
                Some(declared) => assert_eq!(declared, reached, "{name}.{export}"),
            }
        }
        let view_ceiling = declared_ceiling(source, "view").unwrap_or_default();
        let view_caps = CapabilitySummary::from_reaches(view_ceiling);
        assert!(
            !view_caps.kinds.iter().any(|k| k.is_write()),
            "{name}.view declares a write capability: {:?}",
            view_caps.externs
        );
        assert!(
            source.contains("    ensures !result.title.is_empty()\n{"),
            "{name}: view must promise a title"
        );
        assert!(
            source.contains("    ensures result.version == 1\n{"),
            "{name}: update must keep state version 1"
        );
    }
}

#[test]
fn pure_exports_are_declared_pure() {
    assert!(DEFAULT_CONFIG_MR.contains("pub pure fn config() -> editor.EditorConfig {"));
    for (name, source) in BUILTIN_KEYMAP_PRESETS {
        assert!(
            source.contains("pub pure fn keybindings() -> Map<String, String> {"),
            "{name}"
        );
    }
    for (name, source) in EXAMPLE_THEMES {
        assert!(
            source.contains("pub pure fn theme() -> editor.ThemeDef {"),
            "{name}"
        );
    }
    // A `pure` export that calls an extern is a compile error, not a load-time refusal.
    let msg = compile_error(
        "import editor\npub pure fn theme() -> editor.ThemeDef {\n    let _ = editor.set_status(\"x\")\n    editor.ThemeDef(name: \"x\")\n}\n",
    );
    assert!(msg.contains("error[E0342]"), "{msg}");
}

#[test]
fn every_builtin_source_passes_all_morrow_tests_including_properties() {
    let limits = Limits {
        fuel: PLUGIN_TOTAL_FUEL,
        ..Limits::default()
    };
    let mut sources: Vec<(String, &str)> = vec![("default_config".to_owned(), DEFAULT_CONFIG_MR)];
    sources.extend(BUILTIN_PLUGINS.iter().map(|(n, s)| ((*n).to_owned(), *s)));
    sources.extend(
        BUILTIN_KEYMAP_PRESETS
            .iter()
            .map(|(n, s)| (format!("keymap_{n}"), *s)),
    );
    sources.extend(EXAMPLE_THEMES.iter().map(|(n, s)| ((*n).to_owned(), *s)));
    assert_eq!(sources.len(), 1 + BUILTIN_PLUGINS.len() + 6 + 2);

    // Sources with parameterized `assume(...)` property tests, and how many each has.
    let property_minimum = [
        ("outline", 4),
        ("org_mode", 4),
        ("agent_studio", 4),
        ("theme_amber_slate", 3),
    ];
    let mut total = 0;
    for (name, source) in &sources {
        let module = compile_module(source, true).unwrap_or_else(|e| panic!("{name}: {e}"));
        let report = run_tests(&module.program, limits);
        let failures: Vec<String> = report
            .results
            .iter()
            .filter(|t| !t.passed)
            .map(|t| {
                let trap = t
                    .trap
                    .as_ref()
                    .map(|trap| trap.render(Some(&module.sources), RenderOptions::plain()));
                format!("{}: {}", t.name, trap.unwrap_or_default())
            })
            .collect();
        assert!(failures.is_empty(), "{name}:\n{}", failures.join("\n"));
        assert!(report.passed > 0, "{name}: no Morrow tests");
        total += report.passed;

        let properties: Vec<_> = report
            .results
            .iter()
            .filter_map(|t| t.fuzz.as_ref().map(|f| (t.name.as_str(), f)))
            .collect();
        for (test, fuzz) in &properties {
            assert!(
                fuzz.cases_run > 0 && fuzz.failure.is_none(),
                "{name}: property `{test}` checked nothing or failed: {fuzz:?}"
            );
        }
        if let Some((_, minimum)) = property_minimum.iter().find(|(n, _)| n == name) {
            assert!(
                properties.len() >= *minimum,
                "{name}: only {} property tests",
                properties.len()
            );
            assert!(source.contains("assume("), "{name}: properties use assume");
        }
    }
    assert!(total >= 259, "only {total} Morrow tests ran");
}

#[test]
fn live_editing_externs_are_appended_with_truthful_capabilities() {
    // ABI v1 stays backward-compatible: the live-editing externs come after the agent
    // reads, in this order.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    let start = declared
        .iter()
        .position(|n| *n == "cursor_byte")
        .expect("cursor_byte is declared");
    assert_eq!(declared[start - 1], "agent_threads_json");
    let live = [
        ("cursor_byte", CapabilityKind::ReadBuffer),
        ("buffer_revision", CapabilityKind::ReadBuffer),
        ("selections_json", CapabilityKind::ReadBuffer),
        ("workspace_json", CapabilityKind::ReadWorkspaceMetadata),
        ("set_selections", CapabilityKind::Navigate),
        ("apply_edits", CapabilityKind::EditBuffer),
        ("split_pane", CapabilityKind::Navigate),
        ("focus_pane", CapabilityKind::Navigate),
        ("show_buffer", CapabilityKind::Navigate),
        ("line_ending", CapabilityKind::ReadBuffer),
    ];
    assert_eq!(
        declared[start..start + live.len()],
        live.map(|(name, _)| name)
    );
    for (name, kind) in live {
        let qualified = format!("editor.{name}");
        let cap = EDITOR_EXTERNS.iter().find(|c| c.name == qualified).unwrap();
        assert_eq!(cap.kind, kind, "{name}");
    }
}

#[test]
fn typed_reads_and_writes_keep_the_original_capabilities_and_mock_boundary() {
    let source = r##"
import editor
pub fn read() -> Bool uses [editor.workspace_json] {
    if let Ok(ws) = editor.workspace() { return ws.active_pane == 5 }
    false
}
pub fn select() -> Bool uses [editor.set_selections] {
    editor.select(editor.SelectionChange(
        buffer_id: 7, ranges: [editor.SelectionSpec(anchor: 2, head: 4)],
    ))
}
test "read typed data" {
    mock editor.workspace_json = || r#"{"active_pane":5,"source_buffer":7,"panes":[],"buffers":[]}"#
    assert(read())
}
test "bad input stays an error" {
    mock editor.workspace_json = || "oops"
    assert(!read())
}
test "the same extern accepts typed selections" {
    mock editor.set_selections = |json| {
        let parsed: Result<editor.SelectionChange, String> = json.parse_json()
        if let Ok(value) = parsed { return value.buffer_id == 7 && value.ranges[0].head == 4 }
        false
    }
    assert(select())
}
"##;
    let module = compile_module(source, true).unwrap();
    assert_eq!(
        reaches(&module, "read"),
        BTreeSet::from(["editor.workspace_json".into()])
    );
    assert_eq!(
        reaches(&module, "select"),
        BTreeSet::from(["editor.set_selections".into()])
    );
    assert_eq!(run_morrow_tests("typed", &module), 3);
}

#[test]
fn storage_externs_are_appended_last_and_split_reads_from_writes() {
    // ABI v1 stays backward-compatible: the storage externs come after every extern that
    // was there before, in this order.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    assert_eq!(declared[50], "line_ending");
    assert_eq!(
        declared[51..54],
        ["storage_get", "storage_set", "storage_remove"]
    );
    let signatures: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter(|l| l.starts_with("pub extern fn storage_"))
        .collect();
    assert_eq!(
        signatures,
        [
            "pub extern fn storage_get(key: String) -> Option<String>",
            "pub extern fn storage_set(key: String, value: String) -> Bool",
            "pub extern fn storage_remove(key: String) -> Bool",
        ]
    );
    let kind = |name: &str| EDITOR_EXTERNS.iter().find(|c| c.name == name).unwrap().kind;
    assert_eq!(kind("editor.storage_get"), CapabilityKind::ReadStorage);
    assert_eq!(kind("editor.storage_set"), CapabilityKind::WriteStorage);
    assert_eq!(kind("editor.storage_remove"), CapabilityKind::WriteStorage);

    // A view may read storage; a plugin that starts saving data must be approved again.
    let source = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.storage_set] {
    let _ = editor.storage_set("k", "v")
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.storage_get] {
    editor.PluginView(title: editor.storage_get("k").unwrap_or(""))
}
"#;
    let module = compile_plugin(source, false).expect("compiles");
    let view = CapabilitySummary::from_reaches(reaches(&module, "view"));
    assert_eq!(view.kinds, BTreeSet::from([CapabilityKind::ReadStorage]));
    let all = CapabilitySummary::from_reaches(
        ["init", "update", "view"]
            .into_iter()
            .flat_map(|export| reaches(&module, export)),
    );
    assert!(all.unknown.is_empty());
    assert_eq!(
        all.added_since(&view),
        BTreeSet::from(["editor.storage_set".to_owned()])
    );
    assert!(
        all.describe()
            .join("\n")
            .contains("Save data: can save values for this project (editor.storage_set)")
    );
}

#[test]
fn signal_extern_keeps_its_position_and_subscriptions_validate() {
    // ABI v1 stays backward-compatible: `emit_signal` comes after every extern that was
    // there before.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    assert_eq!(declared[53], "storage_remove");
    // Later appends (such as `syntax_query`) may follow it.
    assert_eq!(declared[54], "emit_signal");
    assert_eq!(declared[55], "syntax_query");
    let signatures: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter(|l| l.starts_with("pub extern fn emit_signal"))
        .collect();
    assert_eq!(
        signatures,
        ["pub extern fn emit_signal(topic: String, payload_json: String) -> Bool"]
    );
    // Emitting fans out to other plugins, so it is write-gated and approval names it.
    let cap = EDITOR_EXTERNS
        .iter()
        .find(|c| c.name == "editor.emit_signal")
        .unwrap();
    assert_eq!(cap.kind, CapabilityKind::SignalPlugins);
    assert!(cap.kind.is_write());

    // Topics are short plain names on both sides of the exchange.
    for ok in ["build.done", "vault_graph", "a", "0-9._x"] {
        assert!(zeile_protocol::is_valid_signal_topic(ok), "{ok}");
    }
    for bad in ["", " ", "a topic", "a/b", "a\0b", &"x".repeat(65)] {
        assert!(!zeile_protocol::is_valid_signal_topic(bad), "{bad:?}");
    }

    // A subscribing plugin declares its topics through the pure `extensions()` export.
    let source = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(signals: ["build.done": "on_build"])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            if a.name == "on_build" { editor.StateEnvelope(json: a.text_arg) } else { state }
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: state.json)
}
"#;
    let module = compile_plugin(source, false).expect("compiles");
    assert_eq!(
        module.extensions.signals,
        std::collections::BTreeMap::from([("build.done".to_owned(), "on_build".to_owned())])
    );
    // Subscribing alone needs no capability: the receiver stays pure.
    let all = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
    assert!(all.is_pure());

    // Invalid topics and actions are refused when the plugin compiles.
    let invalid = source.replace("\"build.done\": \"on_build\"", "\"a topic\": \"on_build\"");
    assert!(matches!(
        compile_plugin(&invalid, false),
        Err(ProtocolError::Eval(msg)) if msg.contains("signal subscriptions")
    ));
}

#[test]
fn structural_scans_keep_depth_and_byte_offsets_across_utf8_windows() {
    // The inner delimiters are several windows apart. Both the forward and
    // reverse scans have to skip multibyte text without splitting a scalar.
    let source = r#"
import editor
import std.text as text

pure fn nested() -> String {
    let pad = text.repeat("a😀", 1800)
    "(" + pad + "(" + pad + ")" + pad + ")"
}

test "find the outer pair from either side" {
    mock editor.line_count = || 1
    mock editor.line_start_byte = |i| if i == 0 { 0 } else { -1 }
    mock editor.line_text = |i| Some(nested())
    let end = nested().byte_len()
    let outer = Some(editor.ByteRange(start: 0, end))
    assert_eq(editor.enclosing_pair(1, 1, 2), outer)
    assert_eq(editor.enclosing_pair(end - 1, end - 1, 2), outer)
    assert_eq(editor.enclosing_pair(1, 1, 1), None)
    assert_eq(editor.char_after(2), 6)
    assert_eq(editor.char_before(6), 2)
}

test "carry depth through a newline and respect the line budget" {
    mock editor.line_count = || 2
    mock editor.line_start_byte = |i| if i == 0 { 0 } else if i == 1 { 4 } else { -1 }
    mock editor.line_text = |i| if i == 0 { Some("[[") } else { Some("]]") }
    assert_eq(editor.enclosing_pair(1, 1, 2), None)
    assert_eq(editor.enclosing_pair(1, 1, 3), Some(editor.ByteRange(start: 0, end: 6)))
    assert_eq(editor.char_before(4), 2)
    assert_eq(editor.char_after(2), 4)
}
"#;
    let module = compile_module(source, true).unwrap();
    assert_eq!(run_morrow_tests("structural", &module), 2);
}

#[test]
fn data_externs_are_appended_and_need_their_own_approval() {
    // ABI v1 stays backward-compatible: the data externs come after `appearance`.
    let declared: Vec<&str> = EDITOR_INTERFACE_MR
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern fn "))
        .map(|rest| rest.split('(').next().unwrap_or_default())
        .collect();
    let at = declared.iter().position(|n| *n == "appearance").unwrap();
    assert_eq!(
        declared[at + 1..],
        ["read_workspace_file", "fetch_https", "call_original"]
    );
    let kind = |name: &str| EDITOR_EXTERNS.iter().find(|c| c.name == name).unwrap().kind;
    assert_eq!(
        kind("editor.read_workspace_file"),
        CapabilityKind::ReadWorkspaceFiles
    );
    assert_eq!(kind("editor.fetch_https"), CapabilityKind::FetchWeb);
    // Both start I/O, so they are write-gated: views, hooks, and deliveries cannot use them.
    assert!(CapabilityKind::ReadWorkspaceFiles.is_write());
    assert!(CapabilityKind::FetchWeb.is_write());

    let source = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.fetch_https] {
    let _ = editor.fetch_https("w", "https://api.example.com/v1/now")
    if let editor.Event::WorkDone(id, payload) = ev {
        let parsed: Result<editor.DataReply, String> = payload.parse_json()
        if let Ok(reply) = parsed { return editor.StateEnvelope(json: reply.body) }
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "w") }
"#;
    let module = compile_plugin(source, false).expect("compiles");
    let all = CapabilitySummary::from_reaches(
        ["init", "update", "view"]
            .into_iter()
            .flat_map(|export| reaches(&module, export)),
    );
    assert!(all.unknown.is_empty());
    assert_eq!(all.kinds, BTreeSet::from([CapabilityKind::FetchWeb]));
    assert!(
        all.describe()
            .join("\n")
            .contains("Fetch allowed web addresses: can fetch HTTPS addresses you allowed in the background (editor.fetch_https)")
    );
}

#[test]
fn data_services_doc_example_compiles() {
    let doc = include_str!("../../../docs/data-services.md");
    let example = doc
        .split("```morrow\n")
        .filter_map(|block| block.split("```").next())
        .find(|block| block.contains("pub fn update"))
        .expect("docs/data-services.md has a plugin example");
    let module = compile_plugin(example, false).expect("the documented plugin compiles");
    let summary = CapabilitySummary::from_reaches(reaches(&module, "update"));
    assert_eq!(
        summary.kinds,
        BTreeSet::from([CapabilityKind::ReadWorkspaceFiles, CapabilityKind::FetchWeb])
    );
}

/// The examples of a guide that are whole functions, ready to compile.
fn doc_examples(doc: &str) -> Vec<String> {
    let blocks = doc.split("```morrow\n").skip(1);
    blocks
        .filter_map(|block| block.split("```").next())
        .filter(|block| block.contains("pub pure fn"))
        .map(|block| {
            let import = if block.contains("import editor") {
                ""
            } else {
                "import editor\n"
            };
            format!("{import}{block}")
        })
        .collect()
}

#[test]
fn the_styling_and_override_guides_compile_and_are_valid() {
    let styling = doc_examples(include_str!("../../../docs/styling.md"));
    let [config, theme] = &styling[..] else {
        panic!("a config and a theme, not {styling:?}");
    };
    let config = eval_config(config).expect("the documented config evaluates");
    config.style.validate().expect("its style is valid");
    assert_eq!(config.style.rules.len(), 3);
    compile_module(theme, false).expect("the documented theme compiles");

    let overrides = doc_examples(include_str!("../../../docs/overrides.md"));
    assert_eq!(overrides.len(), 3);
    for source in &overrides {
        compile_module(source, false).unwrap_or_else(|e| panic!("{e}\n{source}"));
    }
}
