//! Morrow VM supervisor: stepped execution, capability lockfile, transactional hot reload, config evaluation, and replay ring.
//!
//! - [`bridge`]: the pinned read view ([`HostDataProvider`], [`HostSnapshot`]), captured
//!   writes ([`QueuedWrite`]), and the runtime scope guard ([`PluginBrokerPolicy`]).
//! - [`capabilities`]: the user's approvals ([`CapabilityLockfile`]).
//! - [`runner`]: budgeted stepped runs with transactional writes and recorded transcripts.
//! - [`supervisor`]: plugin lifecycle, hot reload, and event/key/work dispatch.
//! - [`config`]: pure `config.mr` evaluation with last-known-good fallback.
//!
//! This crate never depends on `rune` or an async runtime.
#![forbid(unsafe_code)]

pub mod bridge;
pub mod capabilities;
pub mod config;
pub mod runner;
pub mod supervisor;

pub use bridge::{
    BufferReadView, HostDataProvider, HostSnapshot, PROJECTIONS, PluginBrokerPolicy,
    PolicyViolation, QueuedWrite, ResolvedPath, WriteAccess,
};
pub use capabilities::{
    ApprovalStatus, ApprovedPlugin, CapabilityLockfile, LOCKFILE_VERSION, source_sha256,
};
pub use config::{ConfigManager, default_config_path};
pub use runner::{
    PluginLimits, REPLAY_RING_CAPACITY, ReplayEntry, ReplayRing, RunError, RunErrorKind, RunOutput,
    RunTelemetry, TranscriptCapture, run_export, run_export_with,
};
pub use supervisor::{
    ApprovalRequest, ApproveError, DenyOutcome, DispatchResult, LoadedPlugin, PluginStatus,
    PluginSummary, PluginSupervisor, ReloadOutcome, WorkDispatch,
};
