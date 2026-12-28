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
//! - [`external_data`]: request checks and the reply shape of the external data externs.
//! - [`live`]: messages that change the running editor (`zeile live`, `zeile mcp`).
//! - [`contract`]: the canonical `editor` plugin contract (`morrow::verify_contract`).
//! - [`settings`]: the shared catalog of user-facing settings ([`SETTINGS_CATALOG`]).
//! - [`modules`]: shared user modules (`import shared.<name>`) resolved from a user-owned
//!   directory, with limits and a dependency-aware source hash.
//! - [`style`]: rules that restyle the editor, and how layers of them resolve.
//! - [`overrides`]: keys, commands and popups a plugin takes over.
//! - [`config_codegen`]: an [`EditorConfig`] rendered back into verified `config.mr` source.
//!
//! This crate never depends on `rune`; it compiles Morrow sources and evaluates pure
//! config, while `zeile-plugin-host` owns running plugin VMs.

#![forbid(unsafe_code)]

#[macro_use]
pub mod abi;
pub mod capability;
pub mod codec;
pub mod config_codegen;
pub mod contract;
pub mod environment;
pub mod external_data;
pub mod live;
pub mod modules;
pub mod overrides;
pub mod settings;
pub mod sources;
pub mod style;
pub mod syntax_query;
pub mod validate;

pub use abi::{
    AGENT_PROVIDER_LANES, AGENT_PROVIDER_STATUSES, Action, AgentActivity, AgentApproval, AgentEdit,
    AgentProvider, AgentTask, AgentThread, AgentThreads, AgentToolCall, AgentTurn,
    AppearanceChoice, BarPosition, DEFAULT_SIDEBAR_HEIGHT, DEFAULT_SIDEBAR_WIDTH, DiagnosticInfo,
    DiagnosticSeverity, DirEntry, EditorConfig, EditorLayout, Extensions, FONT_FAMILY_AUTO,
    FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, FORGE_REVIEW_VERDICTS, Face, ForgeCheckInfo,
    ForgeCommentInfo, ForgeDetailInfo, ForgeDetailRequest, ForgeListInfo, ForgeReviewInfo, GenLine,
    GitDiff, GitFileStatus, GitStatusEntry, GraphEdge, GraphNode, HOST_KEYMAP_PRESETS, Highlight,
    KEYMAP_PRESET_ALIASES, KEYMAP_PRESETS, LAYOUT_CANVAS, LAYOUT_SIDEBAR, Language,
    MAX_AGENT_APPROVALS, MAX_AGENT_PROVIDERS, MAX_AGENT_THREADS, MAX_AGENT_TOOL_CALLS,
    MAX_AGENT_TURNS, MAX_DIR_ENTRIES, MAX_FONT_SIZE, MAX_FORGE_BODY_BYTES, MAX_FORGE_CHECKS,
    MAX_FORGE_COMMENTS, MAX_FORGE_REVIEWS, MAX_ICON_BYTES, MAX_LINE_HEIGHT_PCT, MAX_LIST_INDENT,
    MAX_SIDEBAR_HEIGHT, MAX_SIDEBAR_WIDTH, MIN_FONT_SIZE, MIN_LINE_HEIGHT_PCT, MIN_SIDEBAR_HEIGHT,
    MIN_SIDEBAR_WIDTH, NodeKind, OrgTaskInfo, PanelLayout, PluginEvent, PluginRegistryEntry,
    PluginView, ProjectInfo, ProtoSpan, REPLACEABLE_SURFACES, STATS_PERIODS, SidebarSide,
    SourceBlock, SourceView, StatAmount, StateEnvelope, StatsInfo, Surface, SymbolInfo,
    TOAST_SEVERITIES, TerminalError, TerminalLine, TerminalSnapshot, TextPrompt, ThemeDef,
    UiDocument, UiNode, UiToast, VaultGraphInfo, VaultLinkInfo, VaultNoteInfo, WorkReply,
    WorkRequest, accepted_keymap_presets, canonical_keymap_preset, json_payload,
    tos_safe_providers, type_names,
};
pub use abi::{
    CompletionItem, LanguageTools, MAX_COMPLETIONS, MAX_SOURCE_DIAGNOSTICS, MAX_SOURCE_SYMBOLS,
    SourceDiagnostic,
};
pub use abi::{MAX_SIGNAL_SUBSCRIPTIONS, MAX_SIGNAL_TOPIC_BYTES, is_valid_signal_topic};
pub use capability::{
    CapabilityKind, CapabilitySummary, EDITOR_EXTERNS, ExternCapability, capability_of,
};
pub use codec::{DecodeError, HostCodec, from_host_value, to_host_value};
pub use config_codegen::{
    is_rendered_config_mr, render_and_verify_config_mr, render_config_mr, rule_literal,
    write_config_mr_atomic, write_file_atomic,
};
pub use contract::{editor_plugin_contract, editor_plugin_contract_json, verify_plugin_contract};
pub use environment::{
    ENVIRONMENT_HOME_ENV, ENVIRONMENT_NAME_ENV, environment_config_dir, environment_data_dir,
    environment_home,
};
pub use external_data::{
    DATA_KIND_FILE, DATA_KIND_HTTPS, DataReply, HttpsUrl, MAX_DATA_BODY_BYTES,
    MAX_DATA_REQUESTS_PER_RUN, check_request_id,
};
pub use modules::{
    InMemoryModules, MAX_SHARED_MODULE_BYTES, MAX_SHARED_MODULES, MAX_SHARED_TOTAL_BYTES,
    ModuleProvider, NoModules, ResolvedSource, SHARED_NAMESPACE, SharedModuleDir, imported_modules,
    resolve_shared, shared_imports,
};
pub use overrides::{
    Advice, AdviceKind, FRONT_COMMAND, INPUT_POPUPS, LOSES_WORK, LOSING_COMMANDS, MAX_POPUP_ITEMS,
    POPUP_DISMISS, POPUP_EXPORT, POPUP_PICK, POPUP_SURFACES, PopupData, PopupItem, RUNS_FORMATTER,
    RUNS_FRONT, describe_declared, popup_reach, reach_key, split_layer_key, validate_popup,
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
    compile_module, compile_plugin, decode_view, eval_config, eval_config_with_modules,
    eval_keymap_preset, eval_pure_export, eval_pure_resolved, eval_theme, is_valid_plugin_name,
    read_plugin_source, source_set, validate_config,
};
pub use style::{
    Part, PartState, PartStyle, Prop, Rgba, Shape, StyleError, StyleRule, StyleSheet, StyleSource,
    StyleTable, THEME_BASE_TOKENS, THEME_TOKENS, TokenTable, closest_names, no_such_part,
    style_reference,
};
pub use syntax_query::{
    CheckedSyntaxQuery, DEFAULT_SYNTAX_QUERY_NODES, MAX_SYNTAX_KIND_BYTES,
    MAX_SYNTAX_NODE_TEXT_BYTES, MAX_SYNTAX_QUERIES_PER_RUN, MAX_SYNTAX_QUERY_BYTES,
    MAX_SYNTAX_QUERY_KINDS, MAX_SYNTAX_QUERY_NODES, MAX_SYNTAX_QUERY_VISITS, SyntaxNodeInfo,
    SyntaxQuery, SyntaxQueryResult, SyntaxQueryStatus, SyntaxRelation,
};
pub use validate::{
    GenLineError, LayoutError, MAX_GEN_LINES, MAX_GRAPH_EDGES, MAX_GRAPH_NODES, MAX_LINE_DEPTH,
    MAX_SPARKLINE_VALUES, MAX_UI_DEPTH, MAX_UI_NODES, ThemeError, UiDocumentError, ViewError,
};
