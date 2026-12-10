//! Morrow VM supervisor: stepped execution, capability lockfile, transactional hot reload, config evaluation, and replay ring.
//!
//! - [`bridge`]: the pinned read view ([`HostDataProvider`], [`HostSnapshot`]), captured
//!   writes ([`QueuedWrite`]), and the runtime scope guard ([`PluginBrokerPolicy`]).
//! - [`capabilities`]: the user's approvals ([`CapabilityLockfile`]).
//! - [`runner`]: budgeted stepped runs with transactional writes and recorded transcripts.
//! - [`supervisor`]: plugin lifecycle, hot reload, and event/key/work dispatch.
//! - [`config`]: pure `config.mr` evaluation with last-known-good fallback.
//! - [`themes`]: pure standalone theme files (`~/.config/zeile/themes/*.mr`).
//!
//! This crate never depends on `rune` or an async runtime.
#![forbid(unsafe_code)]

pub mod bridge;
pub mod capabilities;
pub mod config;
pub mod runner;
pub mod supervisor;
pub mod themes;

pub use bridge::{
    AGENT_CONTROL_ACTIONS, BufferReadView, EMPTY_AGENT_ACTIVITY_JSON, EMPTY_DIR_LISTING_JSON,
    EMPTY_FORGE_LIST_JSON, EMPTY_TERMINAL_SNAPSHOT_JSON, EMPTY_VAULT_GRAPH_JSON, HostDataProvider,
    HostSnapshot, PLUGIN_MANAGE_ACTIONS, PROJECTIONS, PluginBrokerPolicy, PolicyViolation,
    QueuedWrite, ResolvedPath, WriteAccess, empty_stats_json, stats_period,
};
pub use capabilities::{
    ApprovalStatus, ApprovedPlugin, CapabilityLockfile, LOCKFILE_VERSION, source_sha256,
};
pub use config::{ConfigDiagnostics, ConfigManager, default_config_path};
pub use runner::{
    PluginLimits, REPLAY_RING_CAPACITY, RUN_LOG_CAPACITY, ReplayEntry, ReplayEntrySummary,
    ReplayRing, RunError, RunErrorKind, RunOutput, RunTelemetry, TranscriptCapture, run_export,
    run_export_with,
};
pub use supervisor::{
    ApprovalRequest, ApproveError, DenyOutcome, DispatchResult, LoadedPlugin, PluginStatus,
    PluginSummary, PluginSupervisor, PluginTelemetry, ReloadOutcome, WorkDispatch,
};
pub use themes::{
    LoadedTheme, MAX_THEME_DIR_ENTRIES, MAX_THEME_FILE_BYTES, MAX_THEME_FILES,
    MAX_THEME_NAME_CHARS, THEME_FUEL, THEME_MEMORY_BYTES, ThemeLoadError, ThemeLoadReport,
    default_themes_dir, load_default_themes, load_theme_file, load_theme_source, load_themes_dir,
    theme_limits,
};
