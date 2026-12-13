//! `editor.LanguageTools` crosses the real interface with its defaults and stays bounded.
use morrow::Limits;
use zeile_protocol::{
    CompletionItem, LanguageTools, MAX_COMPLETIONS, PluginView, SourceDiagnostic, SymbolInfo,
    eval_pure_export,
};

const PLUGIN: &str = r#"
import editor
pub pure fn tools() -> editor.PluginView {
    editor.PluginView(title: "Tools", language_tools: Some(editor.LanguageTools(
        buffer_id: 3, revision: 7,
        completions: [editor.CompletionItem(label: "track"),
            editor.CompletionItem(label: "week", insert: "week 1", detail: "Start a week", kind: "keyword")],
        diagnostics: [editor.SourceDiagnostic(line: 2, message: "Expected seven digits")],
        symbols: [editor.SymbolInfo(name: "week 1", kind: "heading", line: 0, depth: 0)],
    )))
}
"#;

#[test]
fn language_tools_decode_with_their_morrow_defaults() {
    let view: PluginView = eval_pure_export(PLUGIN, "tools", Limits::default()).unwrap();
    view.validate().unwrap();
    let tools = view.language_tools.unwrap();
    assert_eq!((tools.buffer_id, tools.revision), (3, 7));
    assert_eq!(tools.completions[0].insert_text(), "track");
    assert_eq!(tools.completions[1].insert_text(), "week 1");
    assert_eq!(
        tools.diagnostics,
        vec![SourceDiagnostic {
            line: 2,
            message: "Expected seven digits".into(),
            severity: "error".into(),
            start: 0,
            end: -1,
        }]
    );
    assert_eq!(tools.symbols[0].kind, "heading");
    // Older plugins that never mention the field still decode.
    let plain: PluginView = eval_pure_export(
        "import editor\npub pure fn tools() -> editor.PluginView { editor.PluginView() }",
        "tools",
        Limits::default(),
    )
    .unwrap();
    assert_eq!(plain.language_tools, None);
}

#[test]
fn language_tools_reject_unbounded_or_malformed_entries() {
    let tools = LanguageTools {
        buffer_id: 1,
        revision: 1,
        completions: vec![CompletionItem {
            label: "track".into(),
            kind: "keyword".into(),
            ..Default::default()
        }],
        diagnostics: vec![SourceDiagnostic {
            line: 0,
            message: "Bad row".into(),
            severity: "warning".into(),
            start: 2,
            end: 4,
        }],
        symbols: vec![SymbolInfo {
            name: "week".into(),
            kind: "heading".into(),
            line: 0,
            depth: 0,
        }],
    };
    let check = |t: LanguageTools| {
        PluginView {
            language_tools: Some(t),
            ..Default::default()
        }
        .validate()
    };
    check(tools.clone()).unwrap();
    let mut bad = tools.clone();
    bad.completions[0].label = " ".into();
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.completions[0].kind = "Key Word".into();
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.completions = vec![bad.completions[0].clone(); MAX_COMPLETIONS + 1];
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.diagnostics[0].severity = "fatal".into();
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.diagnostics[0].end = 1;
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.diagnostics[0].end = -2;
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.diagnostics[0].message = String::new();
    assert!(check(bad).is_err());
    let mut bad = tools.clone();
    bad.symbols[0].depth = 33;
    assert!(check(bad).is_err());
    let mut bad = tools;
    bad.symbols[0].name = String::new();
    assert!(check(bad).is_err());
}

#[test]
fn example_language_plugin_compiles_and_passes_its_morrow_tests() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/language_tools/src/language_tools.mr");
    let source = std::fs::read_to_string(&path).unwrap();
    let module = zeile_protocol::compile_module(&source, true).unwrap();
    let report = morrow::run_tests(&module.program, Limits::default());
    assert!(
        report.passed >= 2 && report.failed == 0,
        "Morrow tests in examples/language_tools failed: {report:?}"
    );
    let extensions = zeile_protocol::compile_plugin(&source, false)
        .unwrap()
        .extensions;
    assert_eq!(extensions.language.unwrap().extensions, ["pack"]);
}
