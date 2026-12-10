//! The `editor` plugin contract as a canonical Morrow [`ContractManifest`].
//!
//! The contract is derived from a minimal reference plugin compiled against
//! [`crate::EDITOR_INTERFACE_MR`]: it names the required exports (`init`, `update`, `view`)
//! with their exact structural signatures and every `editor.*` extern a plugin may import.
//! [`verify_plugin_contract`] checks a compiled plugin against it with
//! `morrow::verify_contract`, so a plugin built against an older or edited interface is
//! rejected with precise messages before it ever runs.

use std::sync::OnceLock;

use morrow::{ContractManifest, Program, verify_contract};

use crate::sources::{INTERFACE_MODULE, compile_module};

/// The reference plugin the contract is derived from: the required exports and nothing
/// else. Every interface extern is part of any program that imports `editor`.
const REFERENCE_PLUGIN_MR: &str = r#"import editor

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }

pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
"#;

fn contract_cell() -> &'static Result<ContractManifest, String> {
    static CONTRACT: OnceLock<Result<ContractManifest, String>> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        compile_module(REFERENCE_PLUGIN_MR, false)
            .map(|module| ContractManifest::from_program(&module.program, Some(INTERFACE_MODULE)))
            .map_err(|e| format!("editor contract: {e}"))
    })
}

/// The canonical `editor` plugin contract (computed once).
pub fn editor_plugin_contract() -> Result<&'static ContractManifest, String> {
    contract_cell().as_ref().map_err(Clone::clone)
}

/// Canonical JSON of [`editor_plugin_contract`], with its `contract_sha256`. Equal
/// interfaces always produce byte-identical output, so the digest pins the ABI.
pub fn editor_plugin_contract_json() -> Result<String, String> {
    editor_plugin_contract().map(ContractManifest::to_json)
}

/// Check `program` against the `editor` plugin contract: the required exports exist with
/// the contract's signatures and every imported `editor.*` extern matches the interface.
/// Returns every violation.
pub fn verify_plugin_contract(program: &Program) -> Result<(), Vec<String>> {
    let json = editor_plugin_contract_json().map_err(|e| vec![e])?;
    verify_contract(program, &json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BUILTIN_PLUGINS, compile_builtin_plugin};

    #[test]
    fn the_contract_names_the_required_exports_and_every_extern() {
        let contract = editor_plugin_contract().unwrap();
        let exports: Vec<&str> = contract.exports.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(exports, ["init", "update", "view"]);
        assert_eq!(contract.interface.as_deref(), Some("editor"));
        assert_eq!(contract.externs.len(), crate::EDITOR_EXTERNS.len());
        let json = editor_plugin_contract_json().unwrap();
        assert!(json.contains("\"contract_sha256\""), "{json}");
        assert_eq!(json, editor_plugin_contract_json().unwrap());
    }

    #[test]
    fn every_builtin_plugin_satisfies_the_contract() {
        for (name, _) in BUILTIN_PLUGINS {
            let module = compile_builtin_plugin(name, false).unwrap();
            assert_eq!(verify_plugin_contract(&module.program), Ok(()), "{name}");
        }
    }

    #[test]
    fn a_wrongly_typed_export_violates_the_contract() {
        let source = r#"import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope, extra: Int) -> editor.PluginView { editor.PluginView() }
"#;
        let module = compile_module(source, false).unwrap();
        let errors = verify_plugin_contract(&module.program).unwrap_err();
        assert!(errors.iter().any(|e| e.contains("view")), "{errors:?}");
    }
}
