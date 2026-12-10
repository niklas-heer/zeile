//! Versioned Morrow plugin and config ABI for Zeile.
//!
//! - [`EDITOR_INTERFACE_MR`]: the `editor` interface module (records, enums, externs).
//! - [`BUILTIN_PLUGINS`] and [`DEFAULT_CONFIG_MR`]: first-party Morrow sources, embedded
//!   from `plugins/` at the repository root.
//! - [`BUILTIN_KEYMAP_PRESETS`] and [`EXAMPLE_THEMES`]: pure keymap presets and sample
//!   standalone theme files, embedded from `presets/` at the repository root.
//! - [`abi`]: Rust mirrors of every interface type, with strict [`HostCodec`] conversion.
//! - [`validate`]: limits and structural checks for plugin output.
//! - [`capability`]: plain-English meaning of every `editor.*` extern.
//! - [`settings`]: the shared catalog of user-facing settings ([`SETTINGS_CATALOG`]).
//! - [`config_codegen`]: an [`EditorConfig`] rendered back into verified `config.mr` source.
//!
//! This crate never depends on `rune`; it compiles Morrow sources and evaluates pure
//! config, while `zeile-plugin-host` owns running plugin VMs.

#![forbid(unsafe_code)]

pub mod abi;
pub mod capability;
pub mod codec;
pub mod config_codegen;
pub mod settings;
pub mod sources;
pub mod validate;

pub use abi::{
    Action, AgentActivity, AgentEdit, AgentTask, DiagnosticInfo, DiagnosticSeverity, DirEntry,
    EditorConfig, FONT_FAMILY_AUTO, FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, FORGE_REVIEW_VERDICTS,
    Face, ForgeCheckInfo, ForgeCommentInfo, ForgeDetailInfo, ForgeDetailRequest, ForgeListInfo,
    ForgeReviewInfo, GenLine, GitDiff, GitFileStatus, GitStatusEntry, GraphEdge, GraphNode,
    KEYMAP_PRESETS, LAYOUT_CANVAS, LAYOUT_SIDEBAR, MAX_DIR_ENTRIES, MAX_FONT_SIZE,
    MAX_FORGE_BODY_BYTES, MAX_FORGE_CHECKS, MAX_FORGE_COMMENTS, MAX_FORGE_REVIEWS, MAX_ICON_BYTES,
    MAX_LINE_HEIGHT_PCT, MAX_LIST_INDENT, MIN_FONT_SIZE, MIN_LINE_HEIGHT_PCT, NodeKind,
    OrgTaskInfo, PanelLayout, PluginEvent, PluginRegistryEntry, PluginView, ProjectInfo, ProtoSpan,
    STATS_PERIODS, StatAmount, StateEnvelope, StatsInfo, SymbolInfo, TOAST_SEVERITIES,
    TerminalError, TerminalLine, TerminalSnapshot, ThemeDef, UiDocument, UiNode, UiToast,
    VaultGraphInfo, VaultLinkInfo, VaultNoteInfo, WorkReply, WorkRequest, json_payload, type_names,
};
pub use capability::{
    CapabilityKind, CapabilitySummary, EDITOR_EXTERNS, ExternCapability, capability_of,
};
pub use codec::{DecodeError, HostCodec, from_host_value, to_host_value};
pub use config_codegen::{
    is_rendered_config_mr, render_and_verify_config_mr, render_config_mr, write_config_mr_atomic,
};
pub use settings::{
    MAX_FONT_FAMILY_CHARS, MAX_THEME_NAME_CHARS, SETTINGS_CATALOG, SOURCE_ONLY_FIELDS,
    SettingCategory, SettingControl, SettingDescriptor, SettingValue, setting_descriptor,
};
pub use sources::{
    ABI_VERSION, AGENT_STUDIO_MR, BUILTIN_KEYMAP_PRESETS, BUILTIN_PLUGINS, CONFIG_EXPORT,
    CompiledModule, DEFAULT_CONFIG_MR, DIAGNOSTICS_MR, EDITOR_INTERFACE_MR, EXAMPLE_THEME_SOURCE,
    EXAMPLE_THEMES, FILES_MR, FORGE_REVIEWS_MR, GIT_STATUS_MR, INTERFACE_MODULE, KEYMAP_DOOM_MR,
    KEYMAP_EMACS_MR, KEYMAP_EXPORT, KEYMAP_HELIX_MR, KEYMAP_NEOVIM_MR, ORG_MODE_MR, OUTLINE_MR,
    PLUGIN_EXPORTS, PLUGIN_MANAGER_MR, PLUGIN_MAX_SLICES, PLUGIN_SLICE_FUEL, PLUGIN_TOTAL_FUEL,
    PROJECTS_MR, ProtocolError, REQUIRED_PLUGIN_EXPORTS, ROOT_MODULE, TERMINAL_PANEL_MR,
    THEME_AMBER_SLATE_MR, THEME_EXPORT, VAULT_GRAPH_MR, WRAPPED_MR, builtin_keymap_preset_source,
    builtin_plugin_source, builtin_plugins_dir, builtin_presets_dir, compile_builtin_plugin,
    compile_module, compile_plugin, decode_view, eval_config, eval_keymap_preset, eval_pure_export,
    eval_theme, is_valid_plugin_name, read_plugin_source, source_set, validate_config,
};
pub use validate::{
    GenLineError, MAX_GEN_LINES, MAX_GRAPH_EDGES, MAX_GRAPH_NODES, MAX_LINE_DEPTH,
    MAX_SPARKLINE_VALUES, MAX_UI_DEPTH, MAX_UI_NODES, ThemeError, UiDocumentError, ViewError,
};
