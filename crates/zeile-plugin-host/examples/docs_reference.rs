//! Build the web reference with the editor's compiler, permission table and keymaps.
use morrow::{CompileOptions, SymbolKind};
use serde_json::{Value, json};
use zeile_core::modal::{KeyAction, Keymap, KeymapPreset, Mode};
use zeile_protocol::{
    DEFAULT_CONFIG_MR, EDITOR_EXTERNS, EDITOR_INTERFACE_MR, INTERFACE_MODULE, ROOT_MODULE,
    capability_of, eval_config, source_set,
};

fn api() -> Vec<Value> {
    let sources = source_set("import editor\n").unwrap();
    let analysis = morrow::analyze(&sources, ROOT_MODULE, &CompileOptions::default());
    let module = analysis.module_named(INTERFACE_MODULE).unwrap();
    let mut entries = Vec::new();
    for symbol in &module.symbols {
        let kind = match symbol.kind {
            SymbolKind::Function if symbol.public => "functions",
            SymbolKind::ExternFn => "host",
            SymbolKind::Record if symbol.public => "records",
            SymbolKind::Enum if symbol.public => "enums",
            SymbolKind::TypeAlias | SymbolKind::Const if symbol.public => "values",
            _ => continue,
        };
        let name = format!("editor.{}", symbol.name);
        let calls = if kind == "host" {
            std::slice::from_ref(&name)
        } else {
            &symbol.may_call[..]
        };
        let access: Vec<_> = calls
            .iter()
            .map(|call| {
                let cap = capability_of(call).expect("every call needs a permission");
                json!({"call":call,"title":cap.kind.title(),"description":cap.description})
            })
            .collect();
        let start = symbol.full_span.start as usize;
        let decl = &EDITOR_INTERFACE_MR[start..symbol.full_span.end as usize];
        let signature = if kind == "functions" {
            decl.split_once('{').expect("function body").0.trim()
        } else {
            decl.trim()
        };
        entries.push(json!({
            "name":name, "kind":kind, "access":access, "signature":signature,
            "line":EDITOR_INTERFACE_MR[..start].lines().count()+1, "doc":symbol.doc
        }));
    }
    assert_eq!(
        entries.iter().filter(|e| e["kind"] == "host").count(),
        EDITOR_EXTERNS.len()
    );
    entries
}

fn keymaps() -> Vec<Value> {
    // Match Controller::set_keymap_preset on a clean profile. Only the modal
    // presets inherit the plugin group from the embedded default configuration.
    let defaults = eval_config(DEFAULT_CONFIG_MR).unwrap();
    let plugins = defaults
        .keybindings
        .iter()
        .filter(|(k, _)| k.starts_with("space i "))
        .map(|(key, value)| {
            (
                key.clone(),
                value.strip_prefix("plugin.").map_or_else(
                    || value.clone(),
                    |name| format!("open_plugin_buffer:{name}"),
                ),
            )
        })
        .collect();
    KeymapPreset::ALL
        .into_iter()
        .map(|preset| {
            let mut km = Keymap::for_preset(preset);
            if !preset.is_modeless() {
                km.apply_overrides(&plugins).unwrap();
            }
            let mut bindings = Vec::new();
            for mode in [Mode::Normal, Mode::Select, Mode::Insert, Mode::CommandLine] {
                for (keys, action) in km.bindings(mode) {
                    let mut chord = preset.format_keys(&keys);
                    let (command, description) = match action {
                        KeyAction::Command(c) => (c.name(), c.description()),
                        KeyAction::AwaitChar { inclusive } => {
                            chord.push_str(" ‹character›");
                            if inclusive {
                                ("find_char".into(), "Find a character".into())
                            } else {
                                ("till_char".into(), "Move up to a character".into())
                            }
                        }
                    };
                    bindings.push(json!([mode.name(), chord, description, command]));
                }
            }
            json!({"id":preset.id(),"label":preset.label(),"intro":preset.description(),
            "start":preset.default_mode().name(),"bindings":bindings})
        })
        .collect()
}

fn main() {
    println!(
        "{}",
        json!({"version":env!("CARGO_PKG_VERSION"),"api":api(),"keymaps":keymaps()})
    );
}
