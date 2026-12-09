//! Versioned Morrow plugin and config ABI for Zeile.
//!
//! - [`EDITOR_INTERFACE_MR`]: the `editor` interface module (records, enums, externs).
//! - [`BUILTIN_PLUGINS`] and [`DEFAULT_CONFIG_MR`]: first-party Morrow sources.
//! - [`abi`]: Rust mirrors of every interface type, with strict [`HostCodec`] conversion.
//! - [`validate`]: limits and structural checks for plugin output.
//! - [`capability`]: plain-English meaning of every `editor.*` extern.
//!
//! This crate never depends on `rune`; it compiles Morrow sources and evaluates pure
//! config, while `zeile-plugin-host` owns running plugin VMs.

pub mod abi;
pub mod capability;
pub mod codec;
pub mod sources;
pub mod validate;

pub use abi::{
    Action, DiagnosticInfo, DiagnosticSeverity, EditorConfig, Face, GenLine, GitDiff,
    GitFileStatus, GitStatusEntry, NodeKind, PluginEvent, PluginView, ProtoSpan, StateEnvelope,
    SymbolInfo, UiDocument, UiNode, WorkReply, WorkRequest, json_payload, type_names,
};
pub use capability::{
    CapabilityKind, CapabilitySummary, EDITOR_EXTERNS, ExternCapability, capability_of,
};
pub use codec::{DecodeError, HostCodec, from_host_value, to_host_value};
pub use sources::{
    ABI_VERSION, BUILTIN_PLUGINS, CONFIG_EXPORT, CompiledModule, DEFAULT_CONFIG_MR, DIAGNOSTICS_MR,
    EDITOR_INTERFACE_MR, GIT_STATUS_MR, INTERFACE_MODULE, OUTLINE_MR, PLUGIN_EXPORTS,
    PLUGIN_MAX_SLICES, PLUGIN_SLICE_FUEL, PLUGIN_TOTAL_FUEL, ProtocolError,
    REQUIRED_PLUGIN_EXPORTS, ROOT_MODULE, builtin_plugin_source, builtin_plugins_dir,
    compile_builtin_plugin, compile_module, compile_plugin, decode_view, eval_config,
    is_valid_plugin_name, read_plugin_source, source_set,
};
pub use validate::{
    GenLineError, MAX_GEN_LINES, MAX_LINE_DEPTH, MAX_UI_DEPTH, MAX_UI_NODES, UiDocumentError,
    ViewError,
};
