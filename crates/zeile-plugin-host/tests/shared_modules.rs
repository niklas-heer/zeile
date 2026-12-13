//! Shared Morrow modules: plugins reuse helpers and panel components from a user-owned
//! `modules/` directory, with capability truth and dependency-aware reloads.

mod common;

use common::{TempDir, snapshot, supervisor};
use zeile_plugin_host::{PluginStatus, ReloadOutcome, source_sha256};
use zeile_protocol::{NodeKind, UiNode};

/// Pure text helpers.
const TEXT_KIT: &str = r#"
import std.text as t

pub pure fn badge(label: String, count: Int) -> String {
    label + " " + t.pad_left(count.to_string(), 3, "·")
}
"#;

/// A reusable panel component that builds on `text_kit`.
const PANEL_KIT: &str = r#"
import editor
import shared.text_kit as text

pub fn header(title: String, count: Int) -> editor.UiNode {
    editor.UiNode(id: "header", kind: editor.NodeKind::Header, text: text.badge(title, count))
}

pub fn panel(title: String, count: Int) -> editor.PluginView {
    editor.PluginView(
        title: title,
        panel: editor.UiDocument(roots: [0], nodes: [header(title, count)]),
    )
}
"#;

fn plugin(title: &str, count: i64) -> String {
    format!(
        r#"import editor
import shared.panel_kit as kit

pub fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {{ kit.panel("{title}", {count}) }}
"#
    )
}

fn header(view: &zeile_protocol::PluginView) -> &UiNode {
    let node = &view.panel.nodes[0];
    assert_eq!(node.kind, NodeKind::Header);
    node
}

#[test]
fn two_plugins_share_a_panel_component_and_reload_when_it_changes() {
    let config = TempDir::new("shared-modules");
    std::fs::create_dir_all(config.0.join("modules")).unwrap();
    config.write("modules/text_kit.mr", TEXT_KIT);
    config.write("modules/panel_kit.mr", PANEL_KIT);
    let notes = config.write("notes.mr", &plugin("Notes", 7));
    let todos = config.write("todos.mr", &plugin("Todos", 12));

    let mut sup = supervisor();
    sup.set_shared_modules_dir(Some(config.0.join("modules")));
    let snap = snapshot();
    for (name, path) in [("notes", &notes), ("todos", &todos)] {
        // Pure helpers and a view-only component need no capabilities, but every new
        // user plugin is still approved once.
        assert!(matches!(
            sup.load_from_file(name, path).unwrap(),
            PluginStatus::PendingApproval(_)
        ));
        let request = sup.pending_approval(name).unwrap();
        assert_eq!(
            request.shared_modules,
            ["shared.panel_kit", "shared.text_kit"]
        );
        assert!(request.added_capabilities.is_empty());
        // The approval hash covers the dependencies, not only the plugin file.
        assert_ne!(
            request.source_hash,
            source_sha256(&std::fs::read_to_string(path).unwrap())
        );
        sup.approve_plugin(name).unwrap();
    }
    assert_eq!(
        header(sup.refresh_view("notes", &snap).unwrap()).text,
        "Notes ··7"
    );
    assert_eq!(
        header(sup.refresh_view("todos", &snap).unwrap()).text,
        "Todos ·12"
    );
    assert_eq!(sup.plugins_importing("text_kit"), ["notes", "todos"]);

    // A pure change in a transitive dependency swaps both plugins in without a prompt.
    config.write("modules/text_kit.mr", &TEXT_KIT.replace("\"·\"", "\"0\""));
    let outcomes = sup.reload_shared_dependents("text_kit");
    assert_eq!(outcomes.len(), 2);
    for (name, outcome) in &outcomes {
        assert!(
            matches!(outcome, Ok(ReloadOutcome::Swapped { .. })),
            "{name}: {outcome:?}"
        );
    }
    assert_eq!(
        header(sup.refresh_view("notes", &snap).unwrap()).text,
        "Notes 007"
    );

    // A dependency that starts reaching an extern asks again, and the approved version
    // keeps running until the user agrees.
    config.write(
        "modules/panel_kit.mr",
        &PANEL_KIT.replace(
            "text.badge(title, count))",
            "text.badge(title, count) + editor.buffer_path())",
        ),
    );
    let outcomes = sup.reload_shared_dependents("panel_kit");
    for (name, outcome) in &outcomes {
        let Ok(ReloadOutcome::PendingApproval(caps)) = outcome else {
            panic!("{name}: {outcome:?}");
        };
        assert!(caps.reaches("editor.buffer_path"), "{name}: {caps:?}");
    }
    assert!(sup.plugin("notes").unwrap().is_runnable());
    assert_eq!(
        header(sup.refresh_view("notes", &snap).unwrap()).text,
        "Notes 007"
    );
    let request = sup.pending_approval("notes").unwrap();
    assert!(request.expanded);
    assert!(request.added_capabilities.contains("editor.buffer_path"));
    sup.approve_pending_checked("notes", &request.source_hash, &request.added_capabilities)
        .unwrap();
    assert!(
        sup.plugin("notes")
            .unwrap()
            .capabilities
            .reaches("editor.buffer_path")
    );
}

#[test]
fn missing_modules_fail_cleanly_and_load_once_created() {
    let config = TempDir::new("shared-missing");
    std::fs::create_dir_all(config.0.join("modules")).unwrap();
    let path = config.write("notes.mr", &plugin("Notes", 1));

    // Without a shared directory, `shared.*` imports never resolve.
    let mut sup = supervisor();
    let err = sup.load_from_file("notes", &path).unwrap_err();
    assert!(err.contains("no shared module `shared.panel_kit`"), "{err}");

    sup.set_shared_modules_dir(Some(config.0.join("modules")));
    let err = sup.reload_plugin("notes").unwrap_err();
    assert!(err.contains("shared.panel_kit"), "{err}");
    assert_eq!(sup.plugins_importing("panel_kit"), ["notes"]);

    config.write("modules/text_kit.mr", TEXT_KIT);
    config.write("modules/panel_kit.mr", PANEL_KIT);
    let outcomes = sup.reload_shared_dependents("panel_kit");
    assert!(
        matches!(outcomes[..], [(_, Ok(ReloadOutcome::PendingApproval(_)))]),
        "{outcomes:?}"
    );
}

#[test]
fn imports_cannot_escape_the_shared_directory() {
    let config = TempDir::new("shared-escape");
    std::fs::create_dir_all(config.0.join("modules")).unwrap();
    config.write("secret.mr", "pub pure fn s() -> Int { 1 }\n");
    let mut sup = supervisor();
    sup.set_shared_modules_dir(Some(config.0.join("modules")));
    for import in [
        "shared..secret",
        "shared.../secret",
        "shared.Secret",
        "shared.a.b",
    ] {
        let source = format!("import editor\nimport {import} as s\n");
        let err = sup.load_from_source("escape", &source).unwrap_err();
        // Morrow diagnoses malformed paths at the import itself, before the
        // host can validate the names of syntactically valid modules.
        let reason = if import.contains("..") {
            "E0030"
        } else {
            "lowercase"
        };
        assert!(
            err.contains(reason) && err.contains("main:2:"),
            "{import}: {err}"
        );
    }
    // Built-ins never resolve user modules, so a user file cannot change them.
    let resolved = sup
        .resolve_source("import shared.text_kit\n", true)
        .unwrap();
    assert!(resolved.modules.is_empty());
}
