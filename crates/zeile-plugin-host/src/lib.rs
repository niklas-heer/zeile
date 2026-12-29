//! Morrow VM supervisor: stepped execution, capability lockfile, transactional hot reload, config evaluation, and replay ring.
//!
//! - [`authoring`]: compile, capability, and inline-test checks of unsaved plugin source.
//! - [`bridge`]: the pinned read view ([`HostDataProvider`], [`HostSnapshot`]), captured
//!   writes ([`QueuedWrite`]), and the runtime scope guard ([`PluginBrokerPolicy`]).
//! - [`capabilities`]: the user's approvals ([`CapabilityLockfile`]).
//! - [`runner`]: budgeted stepped runs with transactional writes and recorded transcripts.
//! - [`supervisor`]: plugin lifecycle, hot reload, and event/key/work dispatch.
//! - [`prepare`](mod@prepare): compiling, starting and first rendering of a change on a worker.
//! - [`live`]: modules a live session creates and changes while the editor runs.
//! - [`outline`]: a plugin view as bounded text.
//! - [`overrides`]: the keys and commands a plugin takes over.
//! - [`config`]: pure `config.mr` evaluation with last-known-good fallback.
//! - [`themes`]: pure standalone theme files (`~/.config/zeile/themes/*.mr`).
//! - [`playground`]: pure expression evaluation, `editor` API discovery, and node-id jumps.
//! - [`profiling`]: deterministic profiles, hotspots, and flame graphs of plugin runs.
//! - [`regression`]: regression replays of recorded runs against changed programs.
//! - [`impact`]: behavioral and permission impact of candidate reloads.
//! - [`time_travel`]: offline replay forks and generated regression tests.
//! - [`verify`]: symbolic coverage and differential comparison of pure exports.
//! - [`sealed_state`]: tamper-evident plugin state in Morrow `MRSE` v1 envelopes.
//!
//! This crate never depends on `rune` or an async runtime.
#![forbid(unsafe_code)]

pub mod authoring;
pub mod bridge;
pub mod capabilities;
pub mod config;
pub mod impact;
mod kept;
pub mod live;
pub mod outline;
pub mod overrides;
pub mod playground;
pub mod popup;
pub mod prepare;
pub mod profiling;
pub mod regression;
pub mod runner;
pub mod sealed_state;
pub mod supervisor;
pub mod themes;
pub mod time_travel;
pub mod verify;

pub use bridge::SyntaxReader;
pub use bridge::{
    AGENT_CONTROL_ACTIONS, BufferReadView, EMPTY_AGENT_ACTIVITY_JSON, EMPTY_AGENT_PROVIDERS_JSON,
    EMPTY_AGENT_THREADS_JSON, EMPTY_DIR_LISTING_JSON, EMPTY_FORGE_LIST_JSON,
    EMPTY_TERMINAL_SNAPSHOT_JSON, EMPTY_VAULT_GRAPH_JSON, HostDataProvider, HostSnapshot,
    PLUGIN_MANAGE_ACTIONS, PROJECTIONS, PluginBrokerPolicy, PolicyViolation, QueuedWrite,
    ResolvedPath, WriteAccess, empty_stats_json, stats_period,
};
pub use capabilities::{
    ApprovalStatus, ApprovedPlugin, CapabilityDiffSummary, CapabilityEdge, CapabilityLockfile,
    LOCKFILE_VERSION, diff_plugin_capabilities, diff_plugin_programs, source_sha256,
};
pub use config::{
    ConfigDiagnostics, ConfigManager, default_config_path, keymap_preset_bindings,
    normalize_keymap_name,
};
pub use impact::{ImpactGroupSummary, PluginImpactSummary, analyze_source_impact};
pub use live::{
    EvalJob, LiveCommit, LiveOrigin, LivePress, LiveRollback, LiveUndo, ROLLBACK_FAILURES,
    ROLLBACK_WINDOW, eval_live,
};
pub use outline::{MAX_OUTLINE_BYTES, MAX_OUTLINE_NODES, outline_view};
pub use overrides::{advised_command, binding_command, binding_target, plugin_layer};
pub use popup::{POPUP_FUEL, POPUP_TIME, PopupRunner};
pub use prepare::{PrepareError, PrepareJob, Prepared, prepare};
pub use profiling::{
    FunctionHotspot, MAX_PROFILE_HOTSPOTS, PROFILE_FUEL_REGRESSION_PCT, PluginProfileSummary,
    ProfileBaseline, profile_recorded_run,
};
pub use regression::{REGRESSION_FUEL_TOLERANCE_PCT, RegressionSummary, regression_check};
pub use runner::{
    ADVICE_FUEL, ADVICE_SLICE_FUEL, ADVICE_WALL, AdviceLimits, PluginLimits, REPLAY_RING_CAPACITY,
    RUN_LOG_CAPACITY, ReplayEntry, ReplayEntrySummary, ReplayRing, RunError, RunErrorKind,
    RunOutput, RunTelemetry, TranscriptCapture, run_export, run_export_with,
};
pub use sealed_state::{
    MAX_SEAL_KEY_ID_BYTES, SEAL_KEY_LEN, SEALED_STATE_WORKFLOW_PREFIX, SealKey, SealStateError,
    SealStatus, inspect_sealed_state, open_state, open_state_with_keys, seal_state,
};
pub use supervisor::{
    ADVICE_FAULT_LIMIT, ADVICE_FAULT_WINDOW, AdviceRun, ApprovalRequest, ApproveError, DenyOutcome,
    DispatchResult, LoadedPlugin, PluginOrigin, PluginStatus, PluginSummary, PluginSupervisor,
    PluginTelemetry, PluginVersion, ReloadCommit, ReloadOutcome, WorkDispatch,
};
pub use themes::{
    LoadedTheme, MAX_THEME_DIR_ENTRIES, MAX_THEME_FILE_BYTES, MAX_THEME_FILES,
    MAX_THEME_NAME_CHARS, THEME_FUEL, THEME_MEMORY_BYTES, ThemeLoadError, ThemeLoadReport,
    default_themes_dir, load_default_themes, load_theme_file, load_theme_source, load_themes_dir,
    theme_limits,
};
pub use time_travel::{ForkCallComparison, RecordedHostCall, TimeTravelDiff};
pub use verify::{
    CompareSummary, ExploreSummary, compare_plugin_exports, explore_resolved, explore_source,
};
