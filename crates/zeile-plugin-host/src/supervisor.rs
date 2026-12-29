//! Plugin lifecycle: loading, capability approval, transactional hot reload, and event,
//! key, and work dispatch.
//!
//! The supervisor never applies writes itself. Every dispatch returns the
//! [`QueuedWrite`]s of a run that finished cleanly; the app applies them in order.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use morrow::{
    HostValue, Limits, ProfileReport, ReplayError, Transcript, program_sha256, replay_transcript,
};
use zeile_protocol::live::LiveError;
use zeile_protocol::{
    Action, BUILTIN_PLUGINS, CapabilitySummary, CompiledModule, Extensions, HostCodec, NoModules,
    PluginEvent, PluginView, ResolvedSource, SharedModuleDir, StateEnvelope, UiToast, WorkReply,
    WorkRequest, decode_view, is_valid_plugin_name, resolve_shared,
};

use crate::bridge::{
    HostDataProvider, HostSnapshot, PluginBrokerPolicy, PolicyViolation, QueuedWrite, WriteAccess,
};
use crate::capabilities::{
    ApprovalStatus, CapabilityDiffSummary, CapabilityLockfile, diff_plugin_programs,
};
use crate::kept::Offer;
use crate::live::{LiveOrigin, PendingLive};
use crate::prepare::{
    Approval, Basis, Compiled, JobKind, JobSource, PrepareError, PrepareJob, Prepared, Ready,
    Stage, Start, Started, prepare,
};
use crate::profiling::{PluginProfileSummary, profile_recorded_run};
use crate::regression::{RegressionSummary, regression_check};
use crate::runner::{
    ADVICE_SLICE_FUEL, AdviceLimits, ExecutionSession, LoggedRun, PluginLimits,
    REPLAY_RING_CAPACITY, ReplayEntry, ReplayEntrySummary, ReplayRing, RunControl, RunOutput,
    RunTelemetry, TranscriptCapture, run_export_with,
};
use crate::sealed_state::{SealKey, SealStatus, open_state, seal_state};

/// Whether a plugin may run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginStatus {
    Active,
    /// Waiting for the user to approve these capabilities. When a reload expanded the
    /// capabilities of an approved plugin, the previous version keeps running meanwhile.
    PendingApproval(CapabilitySummary),
    /// Cannot run: compile error, unknown host calls, or a failed `init`.
    Error(String),
}

/// A compiled change waiting for capability approval.
#[derive(Debug, Clone)]
pub(crate) struct PendingChange {
    pub(crate) compiled: Compiled,
    /// What a live change becomes once it is approved.
    pub(crate) live: Option<PendingLive>,
    /// Set for what the person keeps from a live module over the plugin it stands in for.
    pub(crate) offer: Option<Offer>,
}

/// Where a loaded plugin came from.
#[derive(Debug, Clone, Default)]
pub enum PluginOrigin {
    /// A built-in, or a plugin the person installed. The capability lockfile decides.
    #[default]
    Installed,
    /// Part of a live session. Its scope decides, the lockfile is never consulted, and it
    /// is gone when the editor closes.
    Live(Box<LiveOrigin>),
}

/// Tells one running version of a plugin from every other, also from an earlier plugin of
/// the same name. Whatever answers later goes only to the version that asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginVersion {
    instance: u64,
    generation: u64,
}

impl PluginVersion {
    /// Whether both are versions of one plugin that was never unloaded in between.
    pub const fn is_of_same_plugin(self, other: Self) -> bool {
        self.instance == other.instance
    }

    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Grows with every plugin that is loaded. A reload keeps it.
    pub const fn loaded(self) -> u64 {
        self.instance
    }
}

/// One plugin and everything the host keeps for it.
#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub name: String,
    pub origin: PluginOrigin,
    /// Embedded first-party plugin (reloads from the built-in dir when one is set).
    pub builtin: bool,
    /// Source file for disk hot reload.
    pub source_path: Option<PathBuf>,
    /// The running module; `None` only when the first compile failed.
    pub module: Option<CompiledModule>,
    pub(crate) session: ExecutionSession,
    /// Source hash for approval. Covers the shared modules the plugin imports
    /// ([`ResolvedSource::sha256`]); equals the plain source hash without them.
    pub sha256: String,
    /// Shared modules (`shared.<name>`) the running version was compiled with. When the
    /// source failed to resolve, the modules it imports directly.
    pub shared_modules: Vec<String>,
    pub capabilities: CapabilitySummary,
    pub state: StateEnvelope,
    /// Last successfully rendered view.
    pub view: Option<PluginView>,
    /// State or host data changed since `view` was rendered.
    pub view_dirty: bool,
    pub telemetry: RunTelemetry,
    pub status: PluginStatus,
    /// Starts at 1; incremented by every successful module swap.
    pub generation: u64,
    pub reload_count: usize,
    pub last_error: Option<String>,
    /// Export runs since the plugin was installed (`init`, `migrate`, `update`, `view`,
    /// `work`), successful or not.
    pub run_count: u64,
    /// Runs that trapped, were cancelled, or returned a value that failed to decode.
    pub failed_runs: u64,
    /// Export of the most recent run.
    pub last_export: Option<String>,
    /// Replay-log id of the most recent run ([`PluginSupervisor::recent_replays`]).
    pub last_run_id: Option<u64>,
    pub(crate) pending: Option<PendingChange>,
    /// What prepared changes were based on; see [`Basis`].
    pub(crate) basis: Basis,
    /// Source hash of a reload the user denied; reloading the same source again keeps the
    /// running version instead of prompting again.
    denied_sha256: Option<String>,
    /// Nothing of this plugin runs or shows: the person paused live modules, or one of them
    /// stands in for it.
    pub(crate) suspended: bool,
    /// Live sessions that know the text of the running version.
    pub(crate) read_by: BTreeSet<String>,
    /// Slow work (background view render, reload, compute) is under way for this plugin.
    /// Advice skips immediately while this is set so key presses never wait.
    pub(crate) busy: bool,
    /// Timestamps of recent advice failures, counted apart from other plugin faults.
    advice_faults: VecDeque<Instant>,
    /// Switched on after [`ADVICE_FAULT_LIMIT`] advice faults within
    /// [`ADVICE_FAULT_WINDOW`]; cleared when the plugin's source changes.
    advice_disabled: bool,
}

impl LoadedPlugin {
    pub(crate) fn new(
        name: &str,
        origin: PluginOrigin,
        builtin: bool,
        source_path: Option<PathBuf>,
        instance: u64,
    ) -> Self {
        Self {
            name: name.to_owned(),
            origin,
            builtin,
            source_path,
            module: None,
            session: ExecutionSession::default(),
            sha256: String::new(),
            shared_modules: Vec::new(),
            capabilities: CapabilitySummary::default(),
            state: StateEnvelope::default(),
            view: None,
            view_dirty: true,
            telemetry: RunTelemetry::default(),
            status: PluginStatus::Error("not loaded".to_owned()),
            generation: 1,
            reload_count: 0,
            last_error: None,
            run_count: 0,
            failed_runs: 0,
            last_export: None,
            last_run_id: None,
            pending: None,
            basis: Basis {
                instance,
                edits: 0,
                state_rev: 0,
            },
            denied_sha256: None,
            suspended: false,
            read_by: BTreeSet::new(),
            busy: false,
            advice_faults: VecDeque::new(),
            advice_disabled: false,
        }
    }

    /// The running version, which a change waiting for approval does not touch.
    pub const fn version(&self) -> PluginVersion {
        PluginVersion {
            instance: self.basis.instance,
            generation: self.generation,
        }
    }

    /// The live session's bookkeeping, for a live module.
    pub fn live(&self) -> Option<&LiveOrigin> {
        match &self.origin {
            PluginOrigin::Live(live) => Some(live),
            PluginOrigin::Installed => None,
        }
    }

    pub(crate) fn live_mut(&mut self) -> Option<&mut LiveOrigin> {
        match &mut self.origin {
            PluginOrigin::Live(live) => Some(live),
            PluginOrigin::Installed => None,
        }
    }

    pub(crate) fn set_state(&mut self, state: StateEnvelope) {
        if self.state != state {
            self.basis.state_rev += 1;
            self.state = state;
        }
    }

    /// Replace the running version. The caller numbers the generation.
    pub(crate) fn adopt(
        &mut self,
        next: Compiled,
        session: ExecutionSession,
        state: StateEnvelope,
        view: Option<PluginView>,
    ) {
        let source_changed = next.sha256 != self.sha256;
        self.session = session;
        self.set_compiled(next);
        self.set_state(state);
        self.view_dirty = view.is_none();
        if view.is_some() {
            self.view = view;
        }
        self.reload_count += 1;
        self.status = PluginStatus::Active;
        self.last_error = None;
        self.pending = None;
        self.denied_sha256 = None;
        self.read_by.clear();
        if source_changed {
            self.advice_faults.clear();
            self.advice_disabled = false;
        }
        self.basis.edits += 1;
    }

    fn set_compiled(&mut self, compiled: Compiled) {
        self.module = Some(compiled.module);
        self.sha256 = compiled.sha256;
        self.shared_modules = compiled.shared_modules;
        self.capabilities = compiled.capabilities;
    }

    /// The compiled version in `module`, which may still wait for its first approval.
    pub(crate) fn compiled(&self) -> Option<Compiled> {
        Some(Compiled {
            module: self.module.clone()?,
            sha256: self.sha256.clone(),
            capabilities: self.capabilities.clone(),
            shared_modules: self.shared_modules.clone(),
        })
    }

    pub(crate) fn take_compiled(&mut self) -> Option<Compiled> {
        Some(Compiled {
            module: self.module.take()?,
            sha256: self.sha256.clone(),
            capabilities: std::mem::take(&mut self.capabilities),
            shared_modules: std::mem::take(&mut self.shared_modules),
        })
    }

    /// Count one advice fault at `now`. Returns `true` on the fault that trips the breaker
    /// and switches advice off for this plugin until its source changes.
    pub(crate) fn record_advice_fault(&mut self, now: Instant) -> bool {
        if self.advice_disabled {
            return false;
        }
        self.advice_faults
            .retain(|at| now.saturating_duration_since(*at) < ADVICE_FAULT_WINDOW);
        self.advice_faults.push_back(now);
        if self.advice_faults.len() >= ADVICE_FAULT_LIMIT {
            self.advice_disabled = true;
            self.advice_faults.clear();
            return true;
        }
        false
    }

    /// Whether slow work is marked in flight for this plugin.
    pub const fn is_busy(&self) -> bool {
        self.busy
    }

    /// Whether command advice was switched off after repeated faults.
    pub const fn advice_disabled(&self) -> bool {
        self.advice_disabled
    }

    /// Continue from the running state, or start fresh when nothing approved runs.
    pub(crate) fn carry(&self) -> Start {
        if self.has_approved_version() {
            Start::Carry {
                state: self.state.clone(),
                sha256: self.sha256.clone(),
            }
        } else {
            Start::Init
        }
    }

    /// An approved version is loaded and may run (possibly while a reload awaits approval).
    pub fn is_runnable(&self) -> bool {
        !self.suspended && self.has_approved_version() && !self.is_held()
    }

    pub(crate) fn has_approved_version(&self) -> bool {
        self.module.is_some() && (self.status == PluginStatus::Active || self.pending.is_some())
    }

    /// A reload with expanded capabilities is waiting for approval.
    pub const fn has_pending_reload(&self) -> bool {
        self.pending.is_some()
    }
}

/// Listing row for a plugin manager UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSummary {
    pub name: String,
    pub builtin: bool,
    pub source_path: Option<PathBuf>,
    pub status: PluginStatus,
    pub capabilities: CapabilitySummary,
    /// Plain-English capability lines (`CapabilitySummary::describe`).
    pub capability_lines: Vec<String>,
    pub generation: u64,
    pub reload_count: usize,
    pub telemetry: RunTelemetry,
    pub last_error: Option<String>,
    pub pending_reload: bool,
    /// The approval the user is being asked for, when the plugin waits for one.
    pub approval: Option<ApprovalRequest>,
}

/// A capability approval waiting for the user: what to show in the prompt and what to
/// pass back to [`PluginSupervisor::approve_pending_checked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub name: String,
    pub builtin: bool,
    /// Hex SHA-256 of the source waiting for approval (the pending reload's source when an
    /// approved version keeps running).
    pub source_hash: String,
    /// The version that asks. A live module may ask about the same source twice, for two of
    /// them.
    pub generation: u64,
    /// Qualified externs that the lockfile has not approved yet (the prompt's subject).
    pub added_capabilities: BTreeSet<String>,
    /// The same as a summary; `added.describe()` gives the plain-English prompt lines.
    pub added: CapabilitySummary,
    /// Everything the waiting source can reach.
    pub capabilities: CapabilitySummary,
    /// `true` when an approved version keeps running while this update waits.
    pub expanded: bool,
    /// Shared modules (`shared.<name>`) compiled into the waiting source. Their text is
    /// part of `source_hash`, and their reachable externs are part of `capabilities`.
    pub shared_modules: Vec<String>,
}

impl ApprovalRequest {
    pub(crate) fn new(
        name: &str,
        sha256: &str,
        capabilities: &CapabilitySummary,
        added: CapabilitySummary,
        expanded: bool,
        shared_modules: &[String],
    ) -> Self {
        Self {
            name: name.to_owned(),
            builtin: false,
            source_hash: sha256.to_owned(),
            generation: 0,
            added_capabilities: added
                .externs
                .iter()
                .chain(&added.unknown)
                .cloned()
                .collect(),
            added,
            capabilities: capabilities.clone(),
            expanded,
            shared_modules: shared_modules.to_vec(),
        }
    }
}

/// Why [`PluginSupervisor::approve_pending_checked`] refused an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApproveError {
    NoSuchPlugin(String),
    /// The plugin no longer waits for approval (for example a reload went back to an
    /// approved source). Nothing was granted; close the prompt.
    NotPending(String),
    /// The source or capabilities changed after the prompt was shown (a background hot
    /// reload). Nothing was granted; show `current` instead.
    Stale {
        expected_hash: String,
        current: Box<ApprovalRequest>,
    },
    /// The approved plugin failed to start (`init` or `migrate`); the error is rendered.
    Failed(String),
}

impl fmt::Display for ApproveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchPlugin(name) => write!(f, "no plugin named `{name}`"),
            Self::NotPending(name) => write!(f, "plugin `{name}` is not waiting for approval"),
            Self::Stale { current, .. } => write!(
                f,
                "plugin `{}` changed while waiting for approval; review it again",
                current.name
            ),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ApproveError {}

/// Result of [`PluginSupervisor::deny_pending`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyOutcome {
    /// The pending update was dropped; the previously approved version keeps running.
    KeptPrevious { generation: u64 },
    /// The running version of a live module is what was denied. It stopped when its session
    /// lost a permission, and stays that way until the caller takes it back.
    Held,
    /// Nothing approved was running, so the plugin was unloaded (its lockfile entry, if
    /// any, is unchanged).
    Unloaded,
    /// The plugin was not waiting for approval; nothing changed.
    NothingPending,
}

/// Result of [`PluginSupervisor::reload_plugin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// The new module is running.
    Swapped { generation: u64 },
    /// The source did not change.
    Unchanged,
    /// The new module needs approval for these capabilities; the previous version (if
    /// any) keeps running until [`PluginSupervisor::approve_pending_checked`] or
    /// [`PluginSupervisor::deny_pending`].
    PendingApproval(CapabilitySummary),
}

/// Result of [`PluginSupervisor::commit_reload`].
#[derive(Debug)]
pub enum ReloadCommit {
    Done(ReloadOutcome),
    /// The plugin, its files or its state changed while the worker was busy. Nothing
    /// happened; prepare this job and commit again. When only the state moved on, it does
    /// not compile again.
    Again(Box<PrepareJob>),
}

/// This many advice faults within [`ADVICE_FAULT_WINDOW`] switch off a plugin's advice
/// until its source changes.
pub const ADVICE_FAULT_LIMIT: usize = 3;
/// Sliding window for counting advice faults.
pub const ADVICE_FAULT_WINDOW: Duration = Duration::from_secs(5);

/// Result of one dispatch. `writes` is empty whenever `error` is set; `toasts` is also
/// empty on error except for a host notice when an advice fault trips the breaker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchResult {
    pub writes: Vec<QueuedWrite>,
    /// Toasts the run emitted through `editor.notify`, for the app to show.
    pub toasts: Vec<UiToast>,
    /// Writes the broker refused; the plugin saw `false`.
    pub rejected: Vec<PolicyViolation>,
    /// The plugin's state changed, so its view should be refreshed.
    pub view_dirty: bool,
    pub telemetry: Option<RunTelemetry>,
    pub error: Option<String>,
}

/// Result of [`PluginSupervisor::dispatch_advice`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdviceRun {
    /// Writes (with `QueuedWrite::CallOriginal` removed), toasts, telemetry, and any error.
    pub result: DispatchResult,
    /// For `instead` advice (`allow_original: true`): whether the host should run the
    /// built-in command. Set when the advice called `editor.call_original()`, when the run
    /// failed (trap, fuel, wall clock, decode), or when it was skipped (busy, held,
    /// unapproved, or disabled). Always `false` when `allow_original` is `false`.
    pub call_original: bool,
    /// The state before a run that succeeded and changed it, for [`PluginSupervisor::advice_refused`].
    pub before: Option<StateEnvelope>,
    /// Wall-clock time spent inside `dispatch_advice`.
    pub took: Duration,
}

impl DispatchResult {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::default()
        }
    }
}

/// Result of [`PluginSupervisor::dispatch_work`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkDispatch {
    pub reply: Option<WorkReply>,
    pub result: DispatchResult,
}

/// Live per-plugin metrics for the Plugin & Config Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginTelemetry {
    pub name: String,
    pub builtin: bool,
    pub status: PluginStatus,
    pub generation: u64,
    pub reload_count: usize,
    /// Export runs since install, successful or not.
    pub run_count: u64,
    /// Runs that trapped, were cancelled, or failed to decode.
    pub failed_runs: u64,
    /// Export of the most recent run.
    pub last_export: Option<String>,
    /// Wall-clock duration of the most recent run.
    pub last_run_us: u64,
    /// Fuel the most recent run used.
    pub last_fuel: u64,
    /// Whole-run fuel limit (`PluginLimits::total_limits.fuel`).
    pub fuel_budget: u64,
    pub last_mem_peak: u64,
    pub last_host_calls: usize,
    /// Fuel slices the most recent run used.
    pub last_slices: usize,
    pub last_error: Option<String>,
    /// Qualified externs the capability lockfile approves for this plugin.
    pub granted_capabilities: Vec<String>,
    /// Qualified externs the running source can reach (`export_reaches`).
    pub requested_capabilities: Vec<String>,
    /// Transcripts currently kept in the replay ring for this plugin.
    pub recorded_replays: usize,
    pub pending_reload: bool,
}

/// Owns every plugin, the capability lockfile, the broker policy, and the replay ring.
#[derive(Debug)]
pub struct PluginSupervisor {
    lockfile: CapabilityLockfile,
    pub(crate) policy: PluginBrokerPolicy,
    pub(crate) limits: PluginLimits,
    pub(crate) plugins: BTreeMap<String, LoadedPlugin>,
    pub(crate) replay: ReplayRing,
    builtin_dir: Option<PathBuf>,
    /// User-owned directory of shared modules user plugins may `import shared.<name>` from.
    pub(crate) shared_modules: Option<SharedModuleDir>,
    /// Names only [`PluginSupervisor::load_builtin`] may install.
    reserved_builtins: BTreeSet<String>,
    /// Debug recording: also keep transcripts of successful `view` runs.
    pub(crate) record_all_runs: bool,
    /// Tells a plugin apart from an earlier one of the same name.
    last_instance: u64,
    /// Counts live changes, so undo finds the latest one across modules.
    pub(crate) live_changes: u64,
    /// Source hashes the person denied, by live session.
    pub(crate) live_denied: BTreeMap<String, BTreeSet<String>>,
    /// Key reaches (such as `"keys:g x"`) that currently have no binding in the editor and
    /// therefore need no prompt when a live module claims them.
    pub(crate) live_free_keys: BTreeSet<String>,
    /// The latest deterministic profile of each plugin, the baseline for the next one.
    profiles: BTreeMap<String, ProfileReport>,
}

/// Run an export, log it in the replay ring's run log, and keep its transcript when it
/// failed, or when it succeeded and `record_success` is set. Successful runs that are not
/// recorded are never serialized. Returns the output and the run's id.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_recorded(
    session: &mut ExecutionSession,
    replay: &mut ReplayRing,
    policy: &PluginBrokerPolicy,
    limits: &PluginLimits,
    plugin: &str,
    module: &CompiledModule,
    export: &str,
    args: &[HostValue],
    snap: &dyn HostDataProvider,
    access: WriteAccess,
    record_success: bool,
) -> (RunOutput, u64) {
    run_recorded_controlled(
        session,
        replay,
        policy,
        limits,
        plugin,
        module,
        export,
        args,
        snap,
        access,
        record_success,
        RunControl::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_recorded_controlled(
    session: &mut ExecutionSession,
    replay: &mut ReplayRing,
    policy: &PluginBrokerPolicy,
    limits: &PluginLimits,
    plugin: &str,
    module: &CompiledModule,
    export: &str,
    args: &[HostValue],
    snap: &dyn HostDataProvider,
    access: WriteAccess,
    record_success: bool,
    control: RunControl,
) -> (RunOutput, u64) {
    let (out, logged) = session.run_logged_controlled(
        plugin,
        module,
        export,
        args,
        snap,
        policy,
        limits,
        access,
        record_success,
        control,
    );
    (out, replay.log(logged))
}

/// Update a plugin's counters and telemetry after run `id`.
fn note_run(plugin: &mut LoadedPlugin, export: &str, out: &RunOutput, id: u64) {
    plugin.telemetry = out.telemetry;
    plugin.run_count += 1;
    plugin.last_export = Some(export.to_owned());
    plugin.last_run_id = Some(id);
}

/// Count a failed run (trap or decode error) and record the final error in the run log.
/// A live generation that keeps failing is replaced here; returns whether it was.
fn note_failure(replay: &mut ReplayRing, plugin: &mut LoadedPlugin, id: u64, msg: &str) -> bool {
    plugin.failed_runs += 1;
    replay.mark_failed(id, msg);
    let rolled_back = plugin.live_failure(msg, Instant::now());
    if !rolled_back {
        plugin.last_error = Some(msg.to_owned());
    }
    rolled_back
}

/// Log the runs a worker made for `plugin`.
pub(crate) fn log_prepared_runs(
    replay: &mut ReplayRing,
    plugin: &mut LoadedPlugin,
    runs: Vec<LoggedRun>,
) {
    for run in runs {
        plugin.telemetry = run.telemetry;
        plugin.run_count += 1;
        plugin.failed_runs += u64::from(!run.succeeded());
        plugin.last_export = Some(run.export().to_owned());
        plugin.last_run_id = Some(replay.log(run));
    }
}

impl Default for PluginSupervisor {
    /// No plugins, no approvals, and the default policy.
    fn default() -> Self {
        Self::new(CapabilityLockfile::new(), PluginBrokerPolicy::default())
    }
}

impl PluginSupervisor {
    pub fn new(lockfile: CapabilityLockfile, policy: PluginBrokerPolicy) -> Self {
        Self {
            lockfile,
            policy,
            limits: PluginLimits::default(),
            plugins: BTreeMap::new(),
            replay: ReplayRing::default(),
            builtin_dir: None,
            shared_modules: None,
            reserved_builtins: BUILTIN_PLUGINS
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            record_all_runs: false,
            last_instance: 0,
            live_changes: 0,
            live_denied: BTreeMap::new(),
            live_free_keys: BTreeSet::new(),
            profiles: BTreeMap::new(),
        }
    }

    /// Names reserved for built-in plugins: user plugins cannot be installed under them.
    pub const fn reserved_builtins(&self) -> &BTreeSet<String> {
        &self.reserved_builtins
    }

    pub fn is_reserved_builtin(&self, name: &str) -> bool {
        self.reserved_builtins.contains(name)
    }

    /// Debug recording: with `true`, successful `view` runs are serialized into the
    /// replay ring too. Off by default, so healthy view refreshes never pay for it.
    pub const fn set_record_all_runs(&mut self, on: bool) {
        self.record_all_runs = on;
    }

    pub const fn record_all_runs(&self) -> bool {
        self.record_all_runs
    }

    pub const fn lockfile(&self) -> &CapabilityLockfile {
        &self.lockfile
    }

    pub const fn lockfile_mut(&mut self) -> &mut CapabilityLockfile {
        &mut self.lockfile
    }

    pub const fn policy(&self) -> &PluginBrokerPolicy {
        &self.policy
    }

    pub fn set_policy(&mut self, policy: PluginBrokerPolicy) {
        self.policy = policy;
    }

    pub const fn limits(&self) -> &PluginLimits {
        &self.limits
    }

    pub const fn set_limits(&mut self, limits: PluginLimits) {
        self.limits = limits;
    }

    /// Reload built-in plugins from `<dir>/<name>.mr` instead of the embedded sources
    /// (for example `zeile_protocol::builtin_plugins_dir()` during development).
    pub fn set_builtin_dir(&mut self, dir: Option<PathBuf>) {
        self.builtin_dir = dir;
    }

    /// Let user plugins `import shared.<name>` from `<dir>/<name>.mr` (normally
    /// `~/.config/zeile/modules`). `None` (the default) makes every `shared.*` import fail.
    /// Built-in plugins never see shared modules. Takes effect on the next load or reload;
    /// see [`Self::reload_shared_dependents`].
    pub fn set_shared_modules_dir(&mut self, dir: Option<PathBuf>) {
        self.shared_modules = dir.map(SharedModuleDir::new);
    }

    pub fn shared_modules_dir(&self) -> Option<&Path> {
        self.shared_modules.as_ref().map(SharedModuleDir::path)
    }

    /// Resolve the shared modules `source` imports. Built-ins resolve none.
    pub fn resolve_source(&self, source: &str, builtin: bool) -> Result<ResolvedSource, String> {
        if builtin {
            return Ok(ResolvedSource::bare(source));
        }
        match &self.shared_modules {
            Some(dir) => resolve_shared(source, dir),
            None => resolve_shared(source, &NoModules),
        }
        .map_err(|e| e.to_string())
    }

    /// User plugins whose running, pending, or failed source imports `shared.<module>`
    /// (`module` without the prefix), in name order.
    pub fn plugins_importing(&self, module: &str) -> Vec<String> {
        let full = format!("{}.{module}", zeile_protocol::SHARED_NAMESPACE);
        self.plugins
            .values()
            .filter(|p| {
                p.shared_modules.contains(&full)
                    || p.pending
                        .as_ref()
                        .is_some_and(|pending| pending.compiled.shared_modules.contains(&full))
            })
            .map(|p| p.name.clone())
            .collect()
    }

    /// Reload every plugin that imports `shared.<module>`, after that file changed on disk.
    /// Each reload is transactional like [`Self::reload_plugin`]: a dependency change that
    /// adds capabilities waits for approval while the approved version keeps running.
    pub fn reload_shared_dependents(
        &mut self,
        module: &str,
    ) -> Vec<(String, Result<ReloadOutcome, String>)> {
        self.plugins_importing(module)
            .into_iter()
            .map(|name| {
                let outcome = self.reload_plugin(&name);
                (name, outcome)
            })
            .collect()
    }

    /// Only approved modules. A pending upgrade keeps its previous registrations.
    pub fn active_plugins(&self) -> impl Iterator<Item = &LoadedPlugin> {
        self.plugins.values().filter(|plugin| plugin.is_runnable())
    }

    pub fn plugin(&self, name: &str) -> Option<&LoadedPlugin> {
        self.plugins.get(name)
    }

    /// Stop every live module where it is, or let all of them continue. A suspended module
    /// is not runnable, so nothing calls it and it contributes nothing to the window. Its
    /// state, view and history stay.
    pub fn suspend_live(&mut self, suspended: bool) {
        for plugin in self.plugins.values_mut().filter(|p| p.live().is_some()) {
            plugin.suspended = suspended;
        }
    }

    pub(crate) fn pending_module(&self, name: &str) -> Option<&CompiledModule> {
        self.plugin(name)?
            .pending
            .as_ref()
            .map(|pending| &pending.compiled.module)
    }

    /// The last successfully rendered view.
    pub fn view(&self, name: &str) -> Option<&PluginView> {
        self.plugins.get(name).and_then(|p| p.view.as_ref())
    }

    pub const fn replay(&self) -> &ReplayRing {
        &self.replay
    }

    /// Load an embedded first-party plugin. Only names in
    /// [`Self::reserved_builtins`] are built-ins.
    pub fn load_builtin(&mut self, name: &str) -> Result<PluginStatus, String> {
        if !self.is_reserved_builtin(name) {
            return Err(format!("no built-in plugin named `{name}`"));
        }
        self.install(name, self.builtin_source(name), true, None)
    }

    /// Load a user plugin from a `.mr` file; [`Self::reload_plugin`] re-reads it. Names
    /// reserved for built-ins are refused.
    pub fn load_from_file(&mut self, name: &str, path: &Path) -> Result<PluginStatus, String> {
        if !is_valid_plugin_name(name) {
            return Err(format!("invalid plugin name `{name}`"));
        }
        let source =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.install(name, JobSource::Text(source), false, Some(path.to_owned()))
    }

    /// [`Self::load_from_file`] without reading or compiling here: the plugin is listed as
    /// not loaded, and the job loads it on a worker. Commit it with [`Self::commit_reload`].
    pub fn load_job(&mut self, name: &str, path: &Path) -> Result<PrepareJob, String> {
        self.add_job(name, Some(path), JobSource::File(path.to_owned()))
    }

    /// [`Self::load_job`] for a plugin that has no file yet. Once it runs and its file is
    /// written, [`Self::set_source_path`] says where.
    pub fn load_text_job(&mut self, name: &str, source: String) -> Result<PrepareJob, String> {
        self.add_job(name, None, JobSource::Text(source))
    }

    /// Where the text of `name` is from now on, for [`Self::reload_plugin`].
    pub fn set_source_path(&mut self, name: &str, path: &Path) {
        if let Some(plugin) = self.plugins.get_mut(name) {
            plugin.source_path = Some(path.to_owned());
        }
    }

    fn add_job(
        &mut self,
        name: &str,
        path: Option<&Path>,
        source: JobSource,
    ) -> Result<PrepareJob, String> {
        if !is_valid_plugin_name(name) {
            return Err(format!("invalid plugin name `{name}`"));
        }
        if self.is_reserved_builtin(name) || self.plugins.contains_key(name) {
            return Err(format!("`{name}` is already in use"));
        }
        let instance = self.next_instance();
        let plugin = LoadedPlugin::new(
            name,
            PluginOrigin::Installed,
            false,
            path.map(Path::to_owned),
            instance,
        );
        let job = self.installed_job(name, false, source, Some(&plugin));
        self.plugins.insert(name.to_owned(), plugin);
        Ok(job)
    }

    /// Load a user plugin from source text (no hot reload). Names reserved for built-ins
    /// are refused.
    pub fn load_from_source(&mut self, name: &str, source: &str) -> Result<PluginStatus, String> {
        self.install(name, JobSource::Text(source.to_owned()), false, None)
    }

    /// Remove a plugin. Its lockfile entry is kept.
    pub fn unload(&mut self, name: &str) -> bool {
        self.replay.clear(name);
        self.plugins.remove(name).is_some()
    }

    fn builtin_source(&self, name: &str) -> JobSource {
        match &self.builtin_dir {
            Some(dir) => JobSource::File(dir.join(format!("{name}.mr"))),
            None => JobSource::Embedded(name.to_owned()),
        }
    }

    pub(crate) const fn next_instance(&mut self) -> u64 {
        self.last_instance += 1;
        self.last_instance
    }

    /// A job for an installed plugin, decided by the lockfile. `running` is what it changes;
    /// without one it is a fresh start.
    fn installed_job(
        &self,
        name: &str,
        builtin: bool,
        source: JobSource,
        running: Option<&LoadedPlugin>,
    ) -> PrepareJob {
        let serving = running.filter(|p| p.has_approved_version());
        PrepareJob {
            name: name.to_owned(),
            kind: JobKind::Installed {
                builtin,
                // With an update waiting, going back to the running source must drop it. What
                // the person keeps did not come from the file.
                settled: serving
                    .filter(|p| p.pending.as_ref().is_none_or(|w| w.offer.is_some()))
                    .map(|p| {
                        std::iter::once(&p.sha256)
                            .chain(&p.denied_sha256)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            source,
            shared: self.shared_modules.clone().filter(|_| !builtin),
            approval: Approval::Lockfile(self.lockfile.get(name).cloned()),
            start: serving.map_or(Start::Init, LoadedPlugin::carry),
            basis: running.map(|p| p.basis),
            snapshot: None,
            policy: self.policy.clone(),
            limits: self.limits,
            record_all_runs: self.record_all_runs,
        }
    }

    /// Compile, check capabilities, and (when approved) initialize a plugin, replacing any
    /// plugin of the same name. Returns `Err` when the final status is `Error`. A user
    /// plugin (`builtin == false`) can never take a reserved built-in name.
    fn install(
        &mut self,
        name: &str,
        source: JobSource,
        builtin: bool,
        source_path: Option<PathBuf>,
    ) -> Result<PluginStatus, String> {
        if !is_valid_plugin_name(name) {
            return Err(format!("invalid plugin name `{name}`"));
        }
        if !builtin && (self.is_reserved_builtin(name) || name == "inspector") {
            return Err(format!(
                "plugin name `{name}` is reserved for the built-in plugin"
            ));
        }
        if self.plugins.get(name).is_some_and(|p| p.live().is_some()) {
            return Err(format!(
                "a live module named `{name}` is running; end it or rename the plugin"
            ));
        }
        let result = prepare(self.installed_job(name, builtin, source, None));
        if let Err(error) = &result
            && error.stage == Stage::Read
        {
            return Err(error.message.clone());
        }
        self.finish_install(name, builtin, source_path, result)
    }

    /// Register a freshly started plugin, running, waiting for approval, or failed.
    fn finish_install(
        &mut self,
        name: &str,
        builtin: bool,
        source_path: Option<PathBuf>,
        result: Result<Prepared, Box<PrepareError>>,
    ) -> Result<PluginStatus, String> {
        let instance = self.next_instance();
        let mut plugin = LoadedPlugin::new(
            name,
            PluginOrigin::Installed,
            builtin,
            source_path,
            instance,
        );
        let outcome = match result {
            Ok(Prepared { ready, started, .. }) => {
                let Ready { compiled, .. } = ready.ok_or("nothing to install")?;
                // The worker decided with a copy of the lockfile; this one is current.
                match self
                    .lockfile
                    .check(name, &compiled.sha256, &compiled.capabilities)
                {
                    ApprovalStatus::Approved => {
                        self.lockfile.refresh_sha(name, &compiled.sha256);
                        plugin.set_compiled(compiled);
                        match started {
                            Some(started) => {
                                Self::activate(&mut self.replay, &mut plugin, started);
                            }
                            None => return Err(format!("approval of `{name}` changed; reload it")),
                        }
                    }
                    other => {
                        let need = other.needs_approval().cloned().unwrap_or_default();
                        plugin.set_compiled(compiled);
                        plugin.status = PluginStatus::PendingApproval(need);
                    }
                }
                Ok(plugin.status.clone())
            }
            Err(error) => {
                let error = *error;
                plugin.sha256 = error.sha256;
                plugin.shared_modules = error.shared_modules;
                if let Some(compiled) = error.compiled {
                    plugin.set_compiled(compiled);
                }
                log_prepared_runs(&mut self.replay, &mut plugin, error.runs);
                plugin.status = PluginStatus::Error(error.message.clone());
                plugin.last_error = Some(error.message.clone());
                Err(error.message)
            }
        };
        self.plugins.insert(name.to_owned(), plugin);
        outcome
    }

    /// Start the version already in `plugin.module`.
    fn activate(replay: &mut ReplayRing, plugin: &mut LoadedPlugin, started: Started) {
        log_prepared_runs(replay, plugin, started.runs);
        plugin.session = started.session;
        plugin.set_state(started.state);
        plugin.view_dirty = started.view.is_none();
        plugin.view = started.view;
        plugin.status = PluginStatus::Active;
        plugin.last_error = None;
        plugin.basis.edits += 1;
    }

    /// What the version of `name` declares that waits for approval, or else the running one.
    pub fn asked_extensions(&self, name: &str) -> Option<&Extensions> {
        let plugin = self.plugins.get(name)?;
        let module = match &plugin.pending {
            Some(pending) => Some(&pending.compiled.module),
            None => plugin.module.as_ref(),
        };
        Some(&module?.extensions)
    }

    /// The approval `name` waits for, computed against the current lockfile.
    pub fn pending_approval(&self, name: &str) -> Option<ApprovalRequest> {
        let plugin = self.plugins.get(name)?;
        if plugin.live().is_some() {
            return plugin.live_approval();
        }
        let (sha, caps, expanded, shared) = match &plugin.pending {
            Some(PendingChange { compiled, .. }) => (
                &compiled.sha256,
                &compiled.capabilities,
                true,
                &compiled.shared_modules,
            ),
            None if matches!(plugin.status, PluginStatus::PendingApproval(_)) => (
                &plugin.sha256,
                &plugin.capabilities,
                false,
                &plugin.shared_modules,
            ),
            None => return None,
        };
        let added = self
            .lockfile
            .check(name, sha, caps)
            .needs_approval()
            .cloned()
            .unwrap_or_default();
        Some(ApprovalRequest {
            builtin: plugin.builtin,
            generation: plugin.generation,
            ..ApprovalRequest::new(name, sha, caps, added, expanded, shared)
        })
    }

    /// Every pending approval, in name order.
    pub fn pending_approvals(&self) -> Vec<ApprovalRequest> {
        self.plugins
            .keys()
            .filter_map(|name| self.pending_approval(name))
            .collect()
    }

    /// The other modules of the same live session where a change waits with the same source
    /// as what `name` asks about.
    #[must_use]
    pub fn live_copies(&self, name: &str) -> Vec<String> {
        let waiting = |name: &str| {
            let live = self.plugins.get(name)?.live()?;
            Some((&live.session, self.pending_approval(name)?.source_hash))
        };
        let Some(source) = waiting(name) else {
            return Vec::new();
        };
        // One that ran before and stopped is a question of its own.
        let changes = self.plugins.values().filter(|p| p.pending.is_some());
        changes
            .map(|p| &p.name)
            .filter(|other| *other != name && waiting(other).as_ref() == Some(&source))
            .cloned()
            .collect()
    }

    /// Approve exactly what the user saw: the pending source `expected_hash` needing at
    /// most `expected_caps` (the prompt's [`ApprovalRequest::added_capabilities`]).
    ///
    /// When a hot reload changed the waiting source, or it now needs a capability outside
    /// `expected_caps`, nothing is granted and [`ApproveError::Stale`] carries the current
    /// request to show instead. On success the lockfile records the approval; save it
    /// afterwards with `lockfile().save(path)`.
    ///
    /// For an installed plugin this runs `init` or `migrate` right here; use
    /// [`Self::approve_pending_job`] to keep that off the calling thread. A live module is
    /// never started here and never reaches the lockfile: the approval is remembered for
    /// the session, and [`Self::live_start_job`] gives the job that starts it.
    pub fn approve_pending_checked(
        &mut self,
        name: &str,
        expected_hash: &str,
        expected_caps: &BTreeSet<String>,
    ) -> Result<(), ApproveError> {
        self.check_prompt(name, expected_hash, expected_caps)?;
        self.approve_plugin(name).map_err(ApproveError::Failed)
    }

    /// [`Self::approve_pending_checked`] without running anything here: the job starts the
    /// approved version on a worker. Commit it with [`Self::commit_reload`], or with
    /// [`Self::commit_live`] when [`PrepareJob::is_live`]. An installed plugin is recorded
    /// in the lockfile by that commit, a live module in no file at all.
    ///
    /// `snapshot` is what a live module's first view reads.
    pub fn approve_pending_job(
        &mut self,
        name: &str,
        expected_hash: &str,
        expected_caps: &BTreeSet<String>,
        snapshot: HostSnapshot,
    ) -> Result<PrepareJob, ApproveError> {
        self.check_prompt(name, expected_hash, expected_caps)?;
        let not_pending = || ApproveError::NotPending(name.to_owned());
        if self.plugins.get(name).is_some_and(|p| p.live().is_some()) {
            self.grant_live(name);
            return self.live_start_job(name, snapshot).ok_or_else(not_pending);
        }
        self.approved_job(name).ok_or_else(not_pending)
    }

    /// Whether an approval for what the prompt showed still counts. See
    /// [`Self::approve_pending_checked`].
    pub fn check_prompt(
        &self,
        name: &str,
        expected_hash: &str,
        expected_caps: &BTreeSet<String>,
    ) -> Result<(), ApproveError> {
        if !self.plugins.contains_key(name) {
            return Err(ApproveError::NoSuchPlugin(name.to_owned()));
        }
        let current = self
            .pending_approval(name)
            .ok_or_else(|| ApproveError::NotPending(name.to_owned()))?;
        if current.source_hash != expected_hash
            || !current.added_capabilities.is_subset(expected_caps)
        {
            return Err(ApproveError::Stale {
                expected_hash: expected_hash.to_owned(),
                current: Box::new(current),
            });
        }
        Ok(())
    }

    /// Start the waiting version of an installed plugin because the person said so.
    fn approved_job(&self, name: &str) -> Option<PrepareJob> {
        let plugin = self.plugins.get(name)?;
        let compiled = match &plugin.pending {
            Some(pending) => pending.compiled.clone(),
            None if matches!(plugin.status, PluginStatus::PendingApproval(_)) => {
                plugin.compiled()?
            }
            None => return None,
        };
        let source = JobSource::Ready(Box::new(Ready {
            compiled,
            files: Vec::new(),
            kept: None,
            diagnostics: Vec::new(),
            compile_us: 0,
        }));
        Some(PrepareJob {
            approval: Approval::Person,
            ..self.installed_job(name, plugin.builtin, source, Some(plugin))
        })
    }

    /// Deny the approval `name` waits for.
    ///
    /// A pending update of an approved plugin is dropped and the previously approved
    /// version keeps running; reloading the same denied source does not prompt again. A
    /// plugin with nothing approved running is unloaded. The lockfile is never changed.
    /// A live session cannot ask for the same denied source again.
    pub fn deny_pending(&mut self, name: &str) -> Result<DenyOutcome, String> {
        let plugin = self
            .plugins
            .get_mut(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let waits = plugin.pending.as_ref().map(|p| &p.compiled.sha256);
        let waits = waits.or_else(|| plugin.is_held().then_some(&plugin.sha256));
        if let (Some(live), Some(denied)) = (plugin.live(), waits) {
            let denied = denied.clone();
            let session = live.session.clone();
            self.live_denied.entry(session).or_default().insert(denied);
        }
        let running = plugin.module.is_some();
        if let Some(pending) = plugin.pending.take_if(|_| running) {
            plugin.denied_sha256 = Some(pending.compiled.sha256);
            plugin.status = PluginStatus::Active;
            plugin.last_error = None;
            plugin.basis.edits += 1;
            return Ok(DenyOutcome::KeptPrevious {
                generation: plugin.generation,
            });
        }
        if plugin.is_held() {
            return Ok(DenyOutcome::Held);
        }
        if matches!(plugin.status, PluginStatus::PendingApproval(_)) {
            self.unload(name);
            return Ok(DenyOutcome::Unloaded);
        }
        Ok(DenyOutcome::NothingPending)
    }

    /// Approve a plugin's current (or pending) capabilities, record them in the lockfile,
    /// and activate it, without checking what the user saw. Prefer
    /// [`Self::approve_pending_checked`] for prompts. Save the lockfile afterwards with
    /// `lockfile().save(path)`.
    pub fn approve_plugin(&mut self, name: &str) -> Result<(), String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        if plugin.live().is_some() {
            self.grant_live(name);
            return Ok(());
        }
        let Some(job) = self.approved_job(name) else {
            return match &plugin.status {
                PluginStatus::Error(msg) => Err(msg.clone()),
                _ => {
                    let (sha, caps) = (plugin.sha256.clone(), plugin.capabilities.clone());
                    self.lockfile.approve(name, &sha, &caps);
                    Ok(())
                }
            };
        };
        self.reload_here(job).map(|_| ())
    }

    /// The job that re-reads and restarts `plugin`, or why there is none.
    fn file_job(&self, plugin: &LoadedPlugin) -> Result<PrepareJob, String> {
        let source = match &plugin.source_path {
            Some(path) => JobSource::File(path.clone()),
            None if plugin.builtin => self.builtin_source(&plugin.name),
            None => return Err(format!("plugin `{}` has no source to reload", plugin.name)),
        };
        Ok(self.installed_job(&plugin.name, plugin.builtin, source, Some(plugin)))
    }

    /// The job that reloads `name` from its file on a worker: read, compile, capability
    /// check, then `migrate`. Nothing is read here. `None` for live modules, plugins loaded
    /// from text, and embedded built-ins that already run.
    ///
    /// Add [`PrepareJob::with_snapshot`] to have the worker render the first view too.
    /// Commit the result with [`Self::commit_reload`]; hand a failure to
    /// [`Self::prepare_failed`].
    pub fn reload_job(&self, name: &str) -> Option<PrepareJob> {
        let plugin = self.plugins.get(name).filter(|p| p.live().is_none())?;
        let job = self.file_job(plugin).ok()?;
        let settled = plugin.has_approved_version() && plugin.pending.is_none();
        (!settled || !matches!(job.source, JobSource::Embedded(_))).then_some(job)
    }

    /// Re-read, compile, and capability-check a plugin's source, then swap it in only if
    /// everything succeeds. On any error the previous module, state, and view stay live and
    /// the error is stored in `last_error`.
    ///
    /// This is [`Self::reload_job`], [`prepare`] and [`Self::commit_reload`] in one call on
    /// the calling thread. A live module has no file, so it is always unchanged.
    pub fn reload_plugin(&mut self, name: &str) -> Result<ReloadOutcome, String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        if plugin.live().is_some() {
            return Ok(ReloadOutcome::Unchanged);
        }
        match self.file_job(plugin) {
            Ok(job) => self.reload_here(job),
            Err(msg) => Err(self.record_error(name, msg)),
        }
    }

    fn reload_here(&mut self, mut job: PrepareJob) -> Result<ReloadOutcome, String> {
        // Nothing else runs meanwhile, so only a file that is being written repeats this.
        for _ in 0..4 {
            match prepare(job) {
                Ok(prepared) => match self.commit_reload(prepared)? {
                    ReloadCommit::Done(outcome) => return Ok(outcome),
                    ReloadCommit::Again(next) => job = *next,
                },
                Err(error) => return Err(self.prepare_failed(error).message),
            }
        }
        Err("the plugin's files keep changing; reload it again".to_owned())
    }

    /// Put a prepared installed plugin into service: from [`Self::reload_job`] or
    /// [`Self::approve_pending_job`].
    ///
    /// Compiles and runs nothing. When the plugin, its files, its approval or its state
    /// changed since the job was made, nothing happens and [`ReloadCommit::Again`] carries
    /// the job to run instead. `Err` means the plugin is gone or the approval is void.
    pub fn commit_reload(&mut self, prepared: Prepared) -> Result<ReloadCommit, String> {
        let name = prepared.job.name.clone();
        let plugin = self
            .plugins
            .get(&name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let JobKind::Installed { builtin, .. } = prepared.job.kind else {
            return Err(format!("`{name}` is a live module; use commit_live"));
        };
        let by_person = matches!(prepared.job.approval, Approval::Person);
        let same_plugin = prepared.job.basis.is_some_and(|basis| {
            basis.instance == plugin.basis.instance && basis.edits == plugin.basis.edits
        });
        if by_person && !same_plugin {
            // The person approved something that no longer waits.
            return Err(format!(
                "plugin `{name}` changed while it was starting; review it again"
            ));
        }
        // An approval covers exactly the text that was shown, whatever the file says now.
        let same_files = by_person
            || prepared
                .ready
                .as_ref()
                .is_none_or(|ready| ready.files.iter().all(|file| file.is_current()));
        if !same_plugin || !same_files {
            return Ok(ReloadCommit::Again(Box::new(self.file_job(plugin)?)));
        }
        let Some(ready) = &prepared.ready else {
            return Ok(ReloadCommit::Done(self.settle(&name)));
        };

        let (sha, caps) = (
            ready.compiled.sha256.clone(),
            ready.compiled.capabilities.clone(),
        );
        let approval = self.lockfile.check(&name, &sha, &caps);
        let approved = by_person || approval.is_approved();
        let serving = plugin.has_approved_version();
        let state_moved = serving
            && prepared
                .job
                .basis
                .is_some_and(|basis| basis.state_rev != plugin.basis.state_rev);
        if approved && (prepared.started.is_none() || state_moved) {
            let approval = if by_person {
                Approval::Person
            } else {
                Approval::Lockfile(self.lockfile.get(&name).cloned())
            };
            let (start, basis) = (plugin.carry(), Some(plugin.basis));
            return Ok(ReloadCommit::Again(Box::new(
                prepared.into_job(start, basis, approval),
            )));
        }
        if by_person {
            self.lockfile.approve(&name, &sha, &caps);
        }
        if !serving {
            // Nothing approved is running: a fresh install that keeps the counters.
            let (path, generation, reloads) = (
                plugin.source_path.clone(),
                plugin.generation,
                plugin.reload_count,
            );
            let status = self.finish_install(&name, builtin, path, Ok(prepared))?;
            let plugin = self.plugins.get_mut(&name).ok_or("plugin vanished")?;
            // Approving a first install starts its generation, it does not replace one.
            let step = u64::from(!by_person);
            plugin.generation = generation + step;
            plugin.reload_count = reloads + usize::from(!by_person);
            return Ok(ReloadCommit::Done(match status {
                PluginStatus::PendingApproval(caps) => ReloadOutcome::PendingApproval(caps),
                _ => ReloadOutcome::Swapped {
                    generation: plugin.generation,
                },
            }));
        }

        let Prepared { ready, started, .. } = prepared;
        let Self {
            plugins,
            lockfile,
            replay,
            ..
        } = self;
        let plugin = plugins.get_mut(&name).ok_or("plugin vanished")?;
        let Some(Ready { compiled, .. }) = ready else {
            return Ok(ReloadCommit::Done(ReloadOutcome::Unchanged));
        };
        let Some(started) = started.filter(|_| approved) else {
            let need = approval.needs_approval().cloned().unwrap_or_default();
            plugin.pending = Some(PendingChange {
                compiled,
                live: None,
                offer: None,
            });
            plugin.status = PluginStatus::PendingApproval(need.clone());
            plugin.basis.edits += 1;
            return Ok(ReloadCommit::Done(ReloadOutcome::PendingApproval(need)));
        };
        log_prepared_runs(replay, plugin, started.runs);
        plugin.adopt(compiled, started.session, started.state, started.view);
        plugin.generation += 1;
        lockfile.refresh_sha(&name, &sha);
        Ok(ReloadCommit::Done(ReloadOutcome::Swapped {
            generation: plugin.generation,
        }))
    }

    /// The source is the running one, or one the person already denied.
    fn settle(&mut self, name: &str) -> ReloadOutcome {
        if let Some(plugin) = self.plugins.get_mut(name) {
            plugin.last_error = None;
        }
        ReloadOutcome::Unchanged
    }

    /// Account for a change that could not be prepared and get the error to report.
    ///
    /// The running version of any plugin keeps its module, state and view. An installed
    /// plugin records the error in `last_error` as [`Self::reload_plugin`] does; a failed
    /// live `put` leaves no trace; an approved live module that failed to start stops
    /// waiting and says why in its health.
    pub fn prepare_failed(&mut self, error: Box<PrepareError>) -> LiveError {
        let report = error.to_live_error();
        let same_plugin = self.plugins.get(&error.name).is_some_and(|plugin| {
            error.basis.is_some_and(|basis| {
                basis.instance == plugin.basis.instance && basis.edits == plugin.basis.edits
            })
        });
        if !same_plugin {
            // It failed for a version that is history.
            return report;
        }
        if error.is_live() {
            self.live_start_failed(*error);
            return report;
        }
        let Some(plugin) = self.plugins.get_mut(&error.name) else {
            return report;
        };
        // The report is clipped for a client; the app always showed the whole error.
        let report = LiveError {
            message: error.message.clone(),
            ..report
        };
        if plugin.has_approved_version() || error.stage == Stage::Read {
            log_prepared_runs(&mut self.replay, plugin, error.runs);
            plugin.last_error = Some(error.message);
            return report;
        }
        if error.stage == Stage::Resolve {
            // Remember what the new source imports so creating the missing module reloads it.
            plugin.shared_modules = error.shared_modules;
            plugin.last_error = Some(error.message);
            return report;
        }
        let (name, builtin) = (error.name.clone(), plugin.builtin);
        let (path, generation, reloads) = (
            plugin.source_path.clone(),
            plugin.generation,
            plugin.reload_count,
        );
        let _ = self.finish_install(&name, builtin, path, Err(error));
        if let Some(plugin) = self.plugins.get_mut(&name) {
            (plugin.generation, plugin.reload_count) = (generation, reloads);
        }
        report
    }

    fn record_error(&mut self, name: &str, msg: String) -> String {
        if let Some(plugin) = self.plugins.get_mut(name) {
            plugin.last_error = Some(msg.clone());
        }
        msg
    }

    /// Mark `name` as busy (or idle) while slow work such as a background view render or
    /// reload runs for it. While busy, [`Self::dispatch_advice`] skips immediately without
    /// waiting.
    pub fn set_busy(&mut self, name: &str, busy: bool) {
        if let Some(plugin) = self.plugins.get_mut(name) {
            plugin.busy = busy;
        }
    }

    /// Whether slow work is currently marked in flight for `name`.
    pub fn is_busy(&self, name: &str) -> bool {
        self.plugins.get(name).is_some_and(LoadedPlugin::is_busy)
    }

    /// Whether command advice from `plugin` is currently enabled: the plugin is runnable
    /// and has not been switched off by repeated advice faults.
    pub fn advice_enabled(&self, plugin: &str) -> bool {
        self.plugins
            .get(plugin)
            .is_some_and(|p| p.is_runnable() && !p.advice_disabled)
    }

    /// Run a command-advice action transactionally with tight fuel and wall-clock limits.
    ///
    /// Never waits for background work: reloads and live builds run off-thread on cloned
    /// jobs and check [`Basis::state_rev`] on commit, so an advice state update simply
    /// causes an in-flight reload to re-migrate without blocking the key press. If the
    /// plugin is marked busy (`set_busy`), held, suspended, unapproved, missing, or has
    /// advice switched off after repeated faults, this skips immediately and returns
    /// `call_original: limits.allow_original` with no error.
    ///
    /// On success, `QueuedWrite::CallOriginal` is removed from `result.writes` and reported
    /// in `call_original`. On failure (trap, fuel end, wall-clock timeout, or decode error),
    /// state and all queued writes are left as before, `call_original` is
    /// `limits.allow_original`, and an advice fault is counted separately from other faults.
    /// Three advice faults within [`ADVICE_FAULT_WINDOW`] switch off advice for `plugin`
    /// until its source changes and emit one warning toast in `result.toasts`.
    pub fn dispatch_advice(
        &mut self,
        plugin: &str,
        action: &Action,
        snapshot: &dyn HostDataProvider,
        limits: AdviceLimits,
    ) -> AdviceRun {
        let started = Instant::now();
        let skip = || AdviceRun {
            result: DispatchResult::default(),
            call_original: limits.allow_original,
            before: None,
            took: started.elapsed(),
        };
        let Self {
            plugins,
            replay,
            policy,
            limits: host_limits,
            record_all_runs,
            ..
        } = self;
        let Some(loaded) = plugins.get_mut(plugin) else {
            return skip();
        };
        if !loaded.is_runnable() || loaded.busy || loaded.advice_disabled {
            return skip();
        }
        let Some(module) = loaded.module.as_ref() else {
            return skip();
        };
        let slice_fuel = ADVICE_SLICE_FUEL.min(limits.fuel.max(1));
        let max_slices = usize::try_from(limits.fuel.div_ceil(slice_fuel))
            .unwrap_or(usize::MAX)
            .max(1);
        let run_limits = PluginLimits {
            slice_fuel,
            total_limits: Limits {
                fuel: limits.fuel,
                memory_bytes: host_limits.total_limits.memory_bytes,
                call_depth: host_limits.total_limits.call_depth,
            },
            max_slices,
        };
        let args = [
            loaded.state.to_host_value(),
            PluginEvent::Action(action.clone()).to_host_value(),
        ];
        let (mut out, id) = run_recorded_controlled(
            &mut loaded.session,
            replay,
            policy,
            &run_limits,
            plugin,
            module,
            "update",
            &args,
            snapshot,
            WriteAccess::Transactional,
            *record_all_runs,
            RunControl {
                wall_limit: Some(limits.wall),
                allow_original: limits.allow_original,
            },
        );
        note_run(loaded, "update", &out, id);
        let decoded = out.result.map_err(|e| e.rendered).and_then(|value| {
            StateEnvelope::from_host_value(&value).map_err(|e| format!("update: {e}"))
        });
        match decoded {
            Ok(state) => {
                let mut call_original = false;
                out.writes.retain(|write| {
                    if matches!(write, QueuedWrite::CallOriginal) {
                        call_original = true;
                        false
                    } else {
                        true
                    }
                });
                let before = (loaded.state != state).then(|| loaded.state.clone());
                loaded.set_state(state);
                loaded.view_dirty = true;
                loaded.last_error = None;
                AdviceRun {
                    result: DispatchResult {
                        writes: out.writes,
                        toasts: out.toasts,
                        rejected: out.rejected,
                        view_dirty: true,
                        telemetry: Some(out.telemetry),
                        error: None,
                    },
                    call_original,
                    before,
                    took: started.elapsed(),
                }
            }
            Err(msg) => {
                loaded.failed_runs += 1;
                replay.mark_failed(id, &msg);
                AdviceRun {
                    result: DispatchResult {
                        writes: Vec::new(),
                        toasts: self.advice_failed(plugin, &msg),
                        rejected: out.rejected,
                        view_dirty: false,
                        telemetry: Some(out.telemetry),
                        error: Some(msg),
                    },
                    call_original: limits.allow_original,
                    before: None,
                    took: started.elapsed(),
                }
            }
        }
    }

    /// The app cannot apply what a run of [`Self::dispatch_advice`] wants to write, so it counts
    /// as failed and `plugin` goes back to the state `before`.
    pub fn advice_refused(
        &mut self,
        plugin: &str,
        before: Option<StateEnvelope>,
        why: &str,
    ) -> Vec<UiToast> {
        if let Some((loaded, before)) = self.plugins.get_mut(plugin).zip(before) {
            loaded.set_state(before);
        }
        self.advice_failed(plugin, why)
    }

    /// Count a failed advice run of `plugin`. The third within [`ADVICE_FAULT_WINDOW`]
    /// switches advice off and answers with the notice about it.
    fn advice_failed(&mut self, plugin: &str, why: &str) -> Vec<UiToast> {
        let Some(loaded) = self.plugins.get_mut(plugin) else {
            return Vec::new();
        };
        loaded.last_error = Some(why.to_owned());
        if !loaded.record_advice_fault(Instant::now()) {
            return Vec::new();
        }
        vec![UiToast {
            severity: "warning".to_owned(),
            title: format!("Switched off advice for {plugin}"),
            detail: format!(
                "Command advice from `{plugin}` failed {ADVICE_FAULT_LIMIT} times in \
                 {} seconds. Built-in commands run normally until the plugin changes.",
                ADVICE_FAULT_WINDOW.as_secs()
            ),
            action_cmd: String::new(),
        }]
    }

    /// Run `update(state, event)`. On success the new state is kept and the run's writes
    /// are returned; on failure state is unchanged and no writes are returned.
    pub fn dispatch_event(
        &mut self,
        name: &str,
        event: PluginEvent,
        snap: &dyn HostDataProvider,
    ) -> DispatchResult {
        self.dispatch_update(name, event, snap, WriteAccess::Transactional)
    }

    /// Automatic notifications can only change private plugin state. The broker
    /// refuses all effects, including work requests, even for an approved writer.
    pub fn dispatch_hook(
        &mut self,
        name: &str,
        action: Action,
        snap: &dyn HostDataProvider,
    ) -> DispatchResult {
        self.dispatch_update(name, PluginEvent::Action(action), snap, WriteAccess::Denied)
    }

    fn dispatch_update(
        &mut self,
        name: &str,
        event: PluginEvent,
        snap: &dyn HostDataProvider,
        access: WriteAccess,
    ) -> DispatchResult {
        let Self {
            plugins,
            replay,
            policy,
            limits,
            ..
        } = self;
        let Some(plugin) = plugins.get_mut(name) else {
            return DispatchResult::failed(format!("no plugin named `{name}`"));
        };
        let Some(module) = plugin.module.as_ref().filter(|_| plugin.is_runnable()) else {
            return DispatchResult::failed(format!("plugin `{name}` is not active"));
        };
        let args = [plugin.state.to_host_value(), event.to_host_value()];
        let (out, id) = run_recorded(
            &mut plugin.session,
            replay,
            policy,
            limits,
            name,
            module,
            "update",
            &args,
            snap,
            access,
            true,
        );
        note_run(plugin, "update", &out, id);
        let decoded = out.result.map_err(|e| e.rendered).and_then(|value| {
            StateEnvelope::from_host_value(&value).map_err(|e| format!("update: {e}"))
        });
        match decoded {
            Ok(state) => {
                plugin.set_state(state);
                plugin.view_dirty = true;
                plugin.last_error = None;
                DispatchResult {
                    writes: out.writes,
                    toasts: out.toasts,
                    rejected: out.rejected,
                    view_dirty: true,
                    telemetry: Some(out.telemetry),
                    error: None,
                }
            }
            Err(msg) => {
                let rolled_back = note_failure(replay, plugin, id, &msg);
                DispatchResult {
                    writes: Vec::new(),
                    toasts: Vec::new(),
                    rejected: out.rejected,
                    view_dirty: rolled_back,
                    telemetry: Some(out.telemetry),
                    error: Some(msg),
                }
            }
        }
    }

    /// Dispatch a key pressed while the plugin's generated buffer has focus, with the
    /// cursor on `cursor_line` of the current view.
    ///
    /// A key bound in `PluginView.keys` dispatches its action, filled from the cursor
    /// line's action by `Action::resolve_key_binding` (so `s` in `git_status` stages the
    /// file under the cursor). An unbound `Enter` activates the cursor line's action.
    /// Any other key dispatches `Event::Key`.
    pub fn dispatch_key(
        &mut self,
        name: &str,
        key: &str,
        cursor_line: usize,
        snap: &dyn HostDataProvider,
    ) -> DispatchResult {
        if self.plugins.get(name).is_some_and(|p| p.view.is_none()) {
            // Errors are reported by the dispatch below or kept in `last_error`.
            let _ = self.refresh_view(name, snap);
        }
        let Some(plugin) = self.plugins.get(name) else {
            return DispatchResult::failed(format!("no plugin named `{name}`"));
        };
        let view = plugin.view.as_ref();
        let line_action = view
            .and_then(|v| v.lines.get(cursor_line))
            .and_then(|l| l.action.as_ref());
        let event = match (view.and_then(|v| v.keys.get(key)), line_action) {
            (Some(binding), _) => {
                PluginEvent::Action(Action::resolve_key_binding(binding, line_action))
            }
            (None, Some(action)) if key == "Enter" => PluginEvent::Action(action.clone()),
            (None, _) => PluginEvent::Key(key.to_owned()),
        };
        self.dispatch_event(name, event, snap)
    }

    /// Prepare a CPU-only job. The worker receives bytecode and the request,
    /// never a snapshot or a broker. No UI or filesystem state is shared.
    pub fn prepare_compute(
        &self,
        name: &str,
        request: WorkRequest,
    ) -> Option<impl FnOnce() -> Result<WorkReply, String> + Send + 'static + use<>> {
        let p = self.plugin(name).filter(|p| p.is_runnable())?;
        let program = p.module.as_ref()?.program.clone();
        let limits = self.limits.total_limits;
        Some(move || {
            let output =
                morrow::eval_pure_value(&program, "work", &[request.to_host_value()], limits)
                    .map_err(|e| e.to_string())?;
            let reply = WorkReply::from_host_value(&output.value).map_err(|e| e.to_string())?;
            if !reply.ok || reply.id != request.id || reply.payload_json.len() > 64 * 1024 {
                return Err(
                    "Expected a successful reply with the same id and at most 64 KiB".to_owned(),
                );
            }
            Ok(reply)
        })
    }

    /// A delayed reply may update private state but cannot issue editor writes
    /// or queue another job after the initiating gesture has ended.
    pub fn deliver_compute(
        &mut self,
        name: &str,
        reply: WorkReply,
        snap: &dyn HostDataProvider,
    ) -> DispatchResult {
        self.dispatch_update(
            name,
            PluginEvent::WorkDone {
                id: reply.id,
                payload_json: reply.payload_json,
            },
            snap,
            WriteAccess::Denied,
        )
    }

    /// Run the plugin's optional `work(request)` export. Writes are transactional like
    /// `update`. Deliver the reply back with `dispatch_event(PluginEvent::WorkDone { .. })`.
    pub fn dispatch_work(
        &mut self,
        name: &str,
        request: &WorkRequest,
        snap: &dyn HostDataProvider,
    ) -> WorkDispatch {
        let Self {
            plugins,
            replay,
            policy,
            limits,
            ..
        } = self;
        let Some(plugin) = plugins.get_mut(name) else {
            return WorkDispatch {
                reply: None,
                result: DispatchResult::failed(format!("no plugin named `{name}`")),
            };
        };
        let Some(module) = plugin.module.as_ref().filter(|_| plugin.is_runnable()) else {
            return WorkDispatch {
                reply: None,
                result: DispatchResult::failed(format!("plugin `{name}` is not active")),
            };
        };
        if module.program.find_export("work").is_none() {
            return WorkDispatch {
                reply: None,
                result: DispatchResult::failed(format!("plugin `{name}` has no `work` export")),
            };
        }
        let (out, id) = run_recorded(
            &mut plugin.session,
            replay,
            policy,
            limits,
            name,
            module,
            "work",
            &[request.to_host_value()],
            snap,
            WriteAccess::Transactional,
            true,
        );
        note_run(plugin, "work", &out, id);
        let decoded = out
            .result
            .map_err(|e| e.rendered)
            .and_then(|value| WorkReply::from_host_value(&value).map_err(|e| format!("work: {e}")));
        match decoded {
            Ok(reply) => WorkDispatch {
                reply: Some(reply),
                result: DispatchResult {
                    writes: out.writes,
                    toasts: out.toasts,
                    rejected: out.rejected,
                    view_dirty: false,
                    telemetry: Some(out.telemetry),
                    error: None,
                },
            },
            Err(msg) => {
                let rolled_back = note_failure(replay, plugin, id, &msg);
                WorkDispatch {
                    reply: None,
                    result: DispatchResult {
                        rejected: out.rejected,
                        view_dirty: rolled_back,
                        telemetry: Some(out.telemetry),
                        error: Some(msg),
                        ..DispatchResult::default()
                    },
                }
            }
        }
    }

    /// Render `view(state)` (writes refused) and cache it. On failure the previous view
    /// stays cached (see [`Self::view`]) and the error is returned and kept in `last_error`.
    pub fn refresh_view(
        &mut self,
        name: &str,
        snap: &dyn HostDataProvider,
    ) -> Result<&PluginView, String> {
        self.draw_view(name, snap, true)
    }

    /// [`Self::refresh_view`], where a failure `counts` against the plugin or does not.
    pub(crate) fn draw_view(
        &mut self,
        name: &str,
        snap: &dyn HostDataProvider,
        counts: bool,
    ) -> Result<&PluginView, String> {
        let Self {
            plugins,
            replay,
            policy,
            limits,
            record_all_runs,
            ..
        } = self;
        let plugin = plugins
            .get_mut(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let Some(module) = plugin.module.as_ref().filter(|_| plugin.is_runnable()) else {
            return Err(format!("plugin `{name}` is not active"));
        };
        let (out, id) = run_recorded(
            &mut plugin.session,
            replay,
            policy,
            limits,
            name,
            module,
            "view",
            &[plugin.state.to_host_value()],
            snap,
            WriteAccess::Denied,
            *record_all_runs,
        );
        note_run(plugin, "view", &out, id);
        let decoded = out
            .result
            .map_err(|e| e.rendered)
            .and_then(|value| decode_view(&value).map_err(|e| format!("view: {e}")));
        match decoded {
            Ok(view) => {
                plugin.view_dirty = false;
                plugin.last_error = None;
                Ok(plugin.view.insert(view))
            }
            Err(msg) => {
                if counts {
                    note_failure(replay, plugin, id, &msg);
                } else {
                    replay.mark_failed(id, &msg);
                }
                Err(msg)
            }
        }
    }

    /// The most recent recorded run of `name` as canonical `morrow::Transcript` JSON.
    pub fn export_replay_trace(&self, name: &str) -> Option<String> {
        self.replay
            .latest(name)
            .map(|entry| entry.transcript_json.clone())
    }

    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        self.plugins
            .values()
            .map(|p| PluginSummary {
                approval: self.pending_approval(&p.name),
                name: p.name.clone(),
                builtin: p.builtin,
                source_path: p.source_path.clone(),
                status: p.status.clone(),
                capabilities: p.capabilities.clone(),
                capability_lines: p.capabilities.describe(),
                generation: p.generation,
                reload_count: p.reload_count,
                telemetry: p.telemetry,
                last_error: p.last_error.clone(),
                pending_reload: p.pending.is_some(),
            })
            .collect()
    }

    /// Live metrics for every plugin, in name order.
    pub fn telemetry(&self) -> Vec<PluginTelemetry> {
        self.plugins
            .values()
            .map(|p| PluginTelemetry {
                name: p.name.clone(),
                builtin: p.builtin,
                status: p.status.clone(),
                generation: p.generation,
                reload_count: p.reload_count,
                run_count: p.run_count,
                failed_runs: p.failed_runs,
                last_export: p.last_export.clone(),
                last_run_us: u64::try_from(p.telemetry.duration_us).unwrap_or(u64::MAX),
                last_fuel: p.telemetry.fuel_used,
                fuel_budget: self.limits.total_limits.fuel,
                last_mem_peak: p.telemetry.mem_peak,
                last_host_calls: p.telemetry.host_calls,
                last_slices: p.telemetry.slices,
                last_error: p.last_error.clone(),
                granted_capabilities: match p.live() {
                    Some(live) => live.granted_capabilities(&p.capabilities),
                    None => self
                        .lockfile
                        .get(&p.name)
                        .map(|a| a.externs.iter().cloned().collect())
                        .unwrap_or_default(),
                },
                requested_capabilities: p
                    .capabilities
                    .externs
                    .iter()
                    .chain(&p.capabilities.unknown)
                    .cloned()
                    .collect(),
                recorded_replays: self.replay.len(&p.name),
                pending_reload: p.pending.is_some(),
            })
            .collect()
    }

    /// Recent runs of every plugin, newest first. `has_transcript` tells whether
    /// [`Self::verify_replay`] can still check the run (transcripts of healthy `view` runs
    /// are only kept with [`Self::set_record_all_runs`], and the ring keeps the last
    /// [`REPLAY_RING_CAPACITY`] per plugin).
    pub fn recent_replays(&self) -> Vec<ReplayEntrySummary> {
        self.replay
            .runs()
            .rev()
            .map(|run| ReplayEntrySummary {
                has_transcript: run.has_transcript && self.replay.find(run.id).is_some(),
                ..run.clone()
            })
            .collect()
    }

    pub(crate) fn recorded_transcript(
        &self,
        entry_id: u64,
    ) -> Result<(&ReplayEntry, Transcript), String> {
        let entry = match (self.replay.find(entry_id), self.replay.run(entry_id)) {
            (Some(entry), _) => entry,
            (None, Some(run)) if run.has_transcript => {
                return Err(format!(
                    "run #{entry_id} ({}.{}) was recorded, but its transcript has been evicted; \
                     the ring keeps the last {REPLAY_RING_CAPACITY} transcripts per plugin",
                    run.plugin, run.export
                ));
            }
            (None, Some(run)) if !run.succeeded => {
                return Err(format!(
                    "run #{entry_id} ({}.{}) has no complete transcript. {}",
                    run.plugin,
                    run.export,
                    run.error.as_deref().unwrap_or("The run failed.")
                ));
            }
            (None, Some(run)) => {
                return Err(format!(
                    "run #{entry_id} ({}.{}) finished cleanly and no transcript was recorded; \
                     turn on \"Record all replays\" to capture healthy view runs",
                    run.plugin, run.export
                ));
            }
            (None, None) => return Err(format!("no run #{entry_id} in the replay log")),
        };
        let transcript = Transcript::from_json(&entry.transcript_json)
            .map_err(|e| format!("run #{entry_id}: unreadable transcript: {e}"))?;
        Ok((entry, transcript))
    }

    /// Re-run the recorded transcript of run `entry_id` offline against the plugin's
    /// program with `morrow::replay_transcript` and check that every host call, the result
    /// or trap, and the fuel and memory counters reproduce exactly.
    ///
    /// Returns a one-line verdict such as `Replay verified bit-for-bit (3 host calls,
    /// 1,204 fuel)`, or an explanation when the run cannot be checked (no transcript was
    /// recorded, it was evicted, or the plugin was reloaded or unloaded since).
    pub fn verify_replay(&self, entry_id: u64) -> Result<String, String> {
        let (entry, transcript) = self.recorded_transcript(entry_id)?;
        let plugin = self.plugins.get(&entry.plugin).ok_or_else(|| {
            format!(
                "run #{entry_id}: plugin `{}` is no longer loaded",
                entry.plugin
            )
        })?;
        // The transcript may belong to the running module or to a reload waiting for
        // approval (its `migrate` run).
        let candidates = plugin
            .module
            .iter()
            .chain(plugin.pending.as_ref().map(|p| &p.compiled.module));
        let mut last = None;
        for module in candidates {
            match replay_transcript(&module.program, &transcript) {
                Ok(report) => {
                    let calls = report.calls_replayed;
                    let plural = if calls == 1 { "" } else { "s" };
                    let fuel = group_digits(report.stats.fuel_used);
                    let trap = match &report.outcome {
                        Ok(_) => String::new(),
                        Err(trap) => format!("; reproduced trap: {}", trap.kind),
                    };
                    return Ok(format!(
                        "Replay verified bit-for-bit ({calls} host call{plural}, {fuel} fuel{trap})"
                    ));
                }
                Err(err @ ReplayError::ProgramMismatch { .. }) => last = Some(err),
                Err(err) => {
                    return Err(format!(
                        "run #{entry_id} ({}.{}) did not replay exactly: {err}",
                        entry.plugin, entry.export
                    ));
                }
            }
        }
        Err(match last {
            Some(_) => format!(
                "run #{entry_id}: plugin `{}` was reloaded since this run; the transcript \
                 targets a different program",
                entry.plugin
            ),
            None => format!(
                "run #{entry_id}: plugin `{}` has no compiled module",
                entry.plugin
            ),
        })
    }
}

// ---------------------------------------------------------------------------------------
// Inspector tooling: profiles, regression replays, capability previews, sealed state
// ---------------------------------------------------------------------------------------

impl PluginSupervisor {
    /// Profile `name`'s `view` export deterministically against `snap`.
    ///
    /// The view runs once with writes refused and its transcript captured (outside the
    /// replay ring, so telemetry and counters are untouched), then `morrow::profile_transcript`
    /// replays it offline and attributes every unit of fuel. The summary carries the top
    /// hotspots by self fuel, an HTML flame graph, and the change against the previous
    /// profile of this plugin, which this profile then replaces as the baseline.
    pub fn profile_plugin(
        &mut self,
        name: &str,
        snap: &dyn HostDataProvider,
    ) -> Result<PluginProfileSummary, String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let Some(module) = plugin.module.as_ref().filter(|_| plugin.is_runnable()) else {
            return Err(format!("plugin `{name}` is not active"));
        };
        let out = run_export_with(
            module,
            "view",
            &[plugin.state.to_host_value()],
            snap,
            &self.policy,
            &self.limits,
            WriteAccess::Denied,
            TranscriptCapture::Always,
        );
        let transcript = out
            .transcript_json
            .ok_or_else(|| format!("plugin `{name}`: the view run recorded no transcript"))?;
        let report = profile_recorded_run(&module.program, &transcript)
            .map_err(|e| format!("plugin `{name}`: {e}"))?;
        let mut summary = PluginProfileSummary::from_report(name, &report, true);
        if let Some(previous) = self.profiles.get(name) {
            summary = summary.with_baseline(previous, &report);
        }
        self.profiles.insert(name.to_owned(), report);
        Ok(summary)
    }

    /// Profile recorded run `entry_id` from the replay ring (for example a run that
    /// trapped), without a flame graph or baseline.
    pub fn profile_recorded(&self, entry_id: u64) -> Result<PluginProfileSummary, String> {
        let entry = self
            .replay
            .find(entry_id)
            .ok_or_else(|| format!("no recorded transcript for run #{entry_id}"))?;
        if let Some(program) = self.replay.recorded_program(entry_id) {
            let report = profile_recorded_run(program, &entry.transcript_json)?;
            return Ok(PluginProfileSummary::from_report(
                &entry.plugin,
                &report,
                false,
            ));
        }
        let plugin = self.plugins.get(&entry.plugin).ok_or_else(|| {
            format!(
                "run #{entry_id}: plugin `{}` is no longer loaded",
                entry.plugin
            )
        })?;
        let mut last = None;
        let candidates = plugin
            .module
            .iter()
            .chain(plugin.pending.as_ref().map(|p| &p.compiled.module));
        for module in candidates {
            match profile_recorded_run(&module.program, &entry.transcript_json) {
                Ok(report) => {
                    return Ok(PluginProfileSummary::from_report(
                        &entry.plugin,
                        &report,
                        false,
                    ));
                }
                Err(e) => last = Some(e),
            }
        }
        Err(format!(
            "run #{entry_id}: {}",
            last.unwrap_or_else(|| "plugin has no compiled module".to_owned())
        ))
    }

    /// The program a regression replay of `plugin` runs against: its pending reload (when
    /// one awaits approval), else its running module.
    fn regression_target(plugin: &LoadedPlugin) -> Option<(&'static str, &CompiledModule)> {
        match (&plugin.pending, &plugin.module) {
            (Some(pending), _) => Some(("pending", &pending.compiled.module)),
            (None, Some(module)) => Some(("running", module)),
            (None, None) => None,
        }
    }

    /// Replay a recorded run of `name` against its pending reload (when one awaits
    /// approval) or else its running module with `morrow::replay_regression`, and report
    /// exact host-call match and divergence counts and the fuel and memory delta.
    ///
    /// The baseline is the newest recorded run of a *different* program (the version
    /// before the latest reload), so the check answers "does the new code behave like the
    /// old?"; without one it is the newest recorded run. Complements
    /// [`Self::verify_replay`], which demands a bit-for-bit match against the recorded
    /// program.
    pub fn regression_replay(&self, name: &str) -> Result<RegressionSummary, String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let (target, module) = Self::regression_target(plugin)
            .ok_or_else(|| format!("plugin `{name}` has no compiled module"))?;
        let target_sha = program_sha256(&module.program);
        let recorded: Vec<(u64, Transcript)> = self
            .replay
            .entries(name)
            .filter_map(|e| {
                Transcript::from_json(&e.transcript_json)
                    .ok()
                    .map(|t| (e.id, t))
            })
            .collect();
        let chosen = recorded
            .iter()
            .rev()
            .find(|(_, t)| t.program_sha256 != target_sha)
            .or_else(|| recorded.last())
            .ok_or_else(|| {
                format!(
                    "plugin `{name}` has no recorded run; turn on \"Record all replays\" to \
                     capture healthy view runs"
                )
            })?;
        regression_check(name, chosen.0, target, &module.program, &chosen.1)
    }

    /// [`Self::regression_replay`] of one specific recorded run `entry_id`.
    pub fn regression_replay_run(&self, entry_id: u64) -> Result<RegressionSummary, String> {
        let entry = self
            .replay
            .find(entry_id)
            .ok_or_else(|| format!("no recorded transcript for run #{entry_id}"))?;
        let plugin = self.plugins.get(&entry.plugin).ok_or_else(|| {
            format!(
                "run #{entry_id}: plugin `{}` is no longer loaded",
                entry.plugin
            )
        })?;
        let (target, module) = Self::regression_target(plugin)
            .ok_or_else(|| format!("plugin `{}` has no compiled module", entry.plugin))?;
        let transcript = Transcript::from_json(&entry.transcript_json)
            .map_err(|e| format!("run #{entry_id}: unreadable transcript: {e}"))?;
        regression_check(
            &entry.plugin,
            entry_id,
            target,
            &module.program,
            &transcript,
        )
    }

    /// Statically compare the capabilities of `name`'s running program with `new_source`
    /// before loading it (`morrow::reach_diff`), including `editor` contract violations.
    /// An unknown or never-compiled plugin is compared against nothing.
    pub fn preview_capability_diff(
        &self,
        name: &str,
        new_source: &str,
    ) -> Result<CapabilityDiffSummary, String> {
        let builtin = self.plugins.get(name).is_some_and(|p| p.builtin);
        let new = self
            .resolve_source(new_source, builtin)?
            .compile_plugin(false)
            .map_err(|e| e.to_string())?;
        let old = self
            .plugins
            .get(name)
            .and_then(|p| p.module.as_ref())
            .map(|m| m.program.as_ref());
        Ok(diff_plugin_programs(old, &new.program))
    }

    /// Seal `name`'s current state with `key` (`MRSE` v1, HMAC-SHA256), stamped with the
    /// caller's `created_at_ms`.
    pub fn seal_plugin_state(
        &self,
        name: &str,
        key: &SealKey,
        created_at_ms: u64,
    ) -> Result<Vec<u8>, String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        seal_state(name, &plugin.state, key, created_at_ms).map_err(|e| e.to_string())
    }

    /// Verify `sealed` with `key` and make the state it holds `name`'s current state. On
    /// any failure (tampering, wrong key, another plugin's state) nothing changes.
    pub fn restore_sealed_plugin_state(
        &mut self,
        name: &str,
        sealed: &[u8],
        key: &SealKey,
    ) -> Result<SealStatus, String> {
        let plugin = self
            .plugins
            .get_mut(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let (state, status) = open_state(name, sealed, key).map_err(|e| e.to_string())?;
        plugin.set_state(state);
        plugin.view_dirty = true;
        Ok(status)
    }
}

/// `1234567` as `1,234,567`.
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_fault_window_only_trips_on_three_faults_within_five_seconds() {
        let mut plugin = LoadedPlugin::new("adv", PluginOrigin::Installed, false, None, 1);
        let start = Instant::now();
        // One fault every 2.5 s never puts 3 inside the 5 s window.
        for n in 0..8 {
            let at = start + ADVICE_FAULT_WINDOW / 2 * n;
            assert!(!plugin.record_advice_fault(at), "fault {n}");
            assert!(!plugin.advice_disabled());
        }
        // Faults 6 (15.0s) and 7 (17.5s) are still inside the 5s window at 18.5s, so
        // one more fault at 18.5s makes three within 3.5s and trips the breaker once.
        let base = start + ADVICE_FAULT_WINDOW / 2 * 7;
        assert!(plugin.record_advice_fault(base + Duration::from_secs(1)));
        assert!(plugin.advice_disabled());
        // Already disabled: further faults do not re-trigger the notice.
        assert!(!plugin.record_advice_fault(base + Duration::from_secs(2)));
    }
}
