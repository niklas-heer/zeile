//! Plugin lifecycle: loading, capability approval, transactional hot reload, and event,
//! key, and work dispatch.
//!
//! The supervisor never applies writes itself. Every dispatch returns the
//! [`QueuedWrite`]s of a run that finished cleanly; the app applies them in order.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use morrow::{
    HostValue, ProfileReport, ReplayError, Transcript, program_sha256, replay_transcript,
};
use zeile_protocol::{
    Action, BUILTIN_PLUGINS, CapabilitySummary, CompiledModule, HostCodec, NoModules,
    PLUGIN_EXPORTS, PluginEvent, PluginView, ResolvedSource, SharedModuleDir, StateEnvelope,
    UiToast, WorkReply, WorkRequest, builtin_plugin_source, decode_view, is_valid_plugin_name,
    read_plugin_source, resolve_shared, shared_imports,
};

use crate::bridge::{
    HostDataProvider, HostSnapshot, PluginBrokerPolicy, PolicyViolation, QueuedWrite, WriteAccess,
};
use crate::capabilities::{
    ApprovalStatus, CapabilityDiffSummary, CapabilityLockfile, diff_plugin_programs, source_sha256,
};
use crate::profiling::{PluginProfileSummary, profile_recorded_run};
use crate::regression::{RegressionSummary, regression_check};
use crate::runner::{
    ExecutionSession, PluginLimits, REPLAY_RING_CAPACITY, ReplayEntry, ReplayEntrySummary,
    ReplayRing, RunOutput, RunTelemetry, TranscriptCapture, now_ms, run_export_with,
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

/// A compiled reload waiting for capability approval.
#[derive(Debug, Clone)]
struct PendingReload {
    module: CompiledModule,
    sha256: String,
    capabilities: CapabilitySummary,
    shared_modules: Vec<String>,
}

/// One plugin and everything the host keeps for it.
#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub name: String,
    /// Embedded first-party plugin (reloads from the built-in dir when one is set).
    pub builtin: bool,
    /// Source file for disk hot reload.
    pub source_path: Option<PathBuf>,
    /// The running module; `None` only when the first compile failed.
    pub module: Option<CompiledModule>,
    session: ExecutionSession,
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
    pending: Option<PendingReload>,
    /// Source hash of a reload the user denied; reloading the same source again keeps the
    /// running version instead of prompting again.
    denied_sha256: Option<String>,
}

impl LoadedPlugin {
    fn new(name: &str, builtin: bool, source_path: Option<PathBuf>, sha256: String) -> Self {
        Self {
            name: name.to_owned(),
            builtin,
            source_path,
            module: None,
            session: ExecutionSession::default(),
            sha256,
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
            denied_sha256: None,
        }
    }

    /// An approved version is loaded and may run (possibly while a reload awaits approval).
    pub fn is_runnable(&self) -> bool {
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

/// Result of one dispatch. `writes` and `toasts` are empty whenever `error` is set.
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
    policy: PluginBrokerPolicy,
    limits: PluginLimits,
    plugins: BTreeMap<String, LoadedPlugin>,
    replay: ReplayRing,
    builtin_dir: Option<PathBuf>,
    /// User-owned directory of shared modules user plugins may `import shared.<name>` from.
    shared_modules: Option<SharedModuleDir>,
    /// Names only [`PluginSupervisor::load_builtin`] may install.
    reserved_builtins: BTreeSet<String>,
    /// Debug recording: also keep transcripts of successful `view` runs.
    record_all_runs: bool,
    /// The latest deterministic profile of each plugin, the baseline for the next one.
    profiles: BTreeMap<String, ProfileReport>,
}

/// Run an export, log it in the replay ring's run log, and keep its transcript when it
/// failed, or when it succeeded and `record_success` is set. Successful runs that are not
/// recorded are never serialized. Returns the output and the run's id.
#[allow(clippy::too_many_arguments)]
fn run_recorded(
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
    let capture = if record_success {
        morrow::TranscriptCapture::Always
    } else {
        morrow::TranscriptCapture::OnFailure
    };
    let out = session.run(module, export, args, snap, policy, limits, access, capture);
    let keep = record_success || out.result.is_err();
    let summary = ReplayEntrySummary {
        id: 0,
        timestamp_ms: now_ms(),
        plugin: plugin.to_owned(),
        export: export.to_owned(),
        succeeded: out.result.is_ok(),
        fuel_used: out.telemetry.fuel_used,
        duration_us: u64::try_from(out.telemetry.duration_us).unwrap_or(u64::MAX),
        error: out.result.as_ref().err().map(|e| e.rendered.clone()),
        has_transcript: false,
    };
    let transcript = if keep {
        out.transcript_json.clone()
    } else {
        None
    };
    let program = transcript.as_ref().map(|_| module.program.clone());
    let id = replay.record_run_with_program(summary, transcript, program);
    (out, id)
}

/// Update a plugin's counters and telemetry after run `id`.
fn note_run(plugin: &mut LoadedPlugin, export: &str, out: &RunOutput, id: u64) {
    plugin.telemetry = out.telemetry;
    plugin.run_count += 1;
    plugin.last_export = Some(export.to_owned());
    plugin.last_run_id = Some(id);
}

/// Count a failed run (trap or decode error) and record the final error in the run log.
fn note_failure(replay: &mut ReplayRing, plugin: &mut LoadedPlugin, id: u64, msg: &str) {
    plugin.failed_runs += 1;
    replay.mark_failed(id, msg);
}

fn summarize(module: &CompiledModule) -> CapabilitySummary {
    CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS)
}

fn unknown_error(caps: &CapabilitySummary) -> Option<String> {
    (!caps.unknown.is_empty()).then(|| {
        let names: Vec<&str> = caps.unknown.iter().map(String::as_str).collect();
        format!("plugin calls unknown host functions: {}", names.join(", "))
    })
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
                        .is_some_and(|pending| pending.shared_modules.contains(&full))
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

    pub(crate) fn pending_module(&self, name: &str) -> Option<&CompiledModule> {
        self.plugin(name)?
            .pending
            .as_ref()
            .map(|pending| &pending.module)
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
        let source = match &self.builtin_dir {
            Some(dir) => read_plugin_source(dir, name).map_err(|e| e.to_string())?,
            None => builtin_plugin_source(name)
                .ok_or_else(|| format!("no built-in plugin named `{name}`"))?
                .to_owned(),
        };
        self.install(name, &source, true, None)
    }

    /// Load a user plugin from a `.mr` file; [`Self::reload_plugin`] re-reads it. Names
    /// reserved for built-ins are refused.
    pub fn load_from_file(&mut self, name: &str, path: &Path) -> Result<PluginStatus, String> {
        if !is_valid_plugin_name(name) {
            return Err(format!("invalid plugin name `{name}`"));
        }
        let source =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.install(name, &source, false, Some(path.to_owned()))
    }

    /// Load a user plugin from source text (no hot reload). Names reserved for built-ins
    /// are refused.
    pub fn load_from_source(&mut self, name: &str, source: &str) -> Result<PluginStatus, String> {
        self.install(name, source, false, None)
    }

    /// Remove a plugin. Its lockfile entry is kept.
    pub fn unload(&mut self, name: &str) -> bool {
        self.replay.clear(name);
        self.plugins.remove(name).is_some()
    }

    /// Compile, check capabilities, and (when approved) initialize a plugin, replacing any
    /// plugin of the same name. Returns `Err` when the final status is `Error`. A user
    /// plugin (`builtin == false`) can never take a reserved built-in name.
    fn install(
        &mut self,
        name: &str,
        source: &str,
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
        let resolved = self.resolve_source(source, builtin);
        let sha = match &resolved {
            Ok(resolved) => resolved.sha256(),
            Err(_) => source_sha256(source),
        };
        let mut plugin = LoadedPlugin::new(name, builtin, source_path, sha.clone());
        let result = match resolved {
            Ok(resolved) => {
                plugin.shared_modules = resolved.module_names();
                self.prepare(&mut plugin, &resolved, &sha)
            }
            Err(msg) => {
                plugin.shared_modules = direct_shared_modules(source);
                Err(msg)
            }
        };
        if let Err(msg) = &result {
            plugin.status = PluginStatus::Error(msg.clone());
            plugin.last_error = Some(msg.clone());
        }
        self.plugins.insert(name.to_owned(), plugin);
        result
    }

    fn prepare(
        &mut self,
        plugin: &mut LoadedPlugin,
        source: &ResolvedSource,
        sha: &str,
    ) -> Result<PluginStatus, String> {
        let module = if plugin.builtin && self.builtin_dir.is_none() {
            zeile_protocol::compile_builtin_plugin(&plugin.name, false)
        } else {
            source.compile_plugin(false)
        }
        .map_err(|e| e.to_string())?;
        let caps = summarize(&module);
        plugin.capabilities = caps.clone();
        plugin.module = Some(module);
        if let Some(msg) = unknown_error(&caps) {
            return Err(msg);
        }
        match self.lockfile.check(&plugin.name, sha, &caps) {
            ApprovalStatus::Approved => {
                self.lockfile.refresh_sha(&plugin.name, sha);
                self.initialize(plugin)?;
            }
            other => {
                let need = other.needs_approval().cloned().unwrap_or_default();
                plugin.status = PluginStatus::PendingApproval(need);
            }
        }
        Ok(plugin.status.clone())
    }

    /// Run `init` (no writes) and mark the plugin active.
    fn initialize(&mut self, plugin: &mut LoadedPlugin) -> Result<(), String> {
        let module = plugin.module.as_ref().ok_or("plugin is not compiled")?;
        let (out, id) = run_recorded(
            &mut plugin.session,
            &mut self.replay,
            &self.policy,
            &self.limits,
            &plugin.name,
            module,
            "init",
            &[],
            &HostSnapshot::default(),
            WriteAccess::Denied,
            true,
        );
        note_run(plugin, "init", &out, id);
        let decoded = out.result.map_err(|e| e.rendered).and_then(|value| {
            StateEnvelope::from_host_value(&value).map_err(|e| format!("init: {e}"))
        });
        if let Err(msg) = &decoded {
            note_failure(&mut self.replay, plugin, id, msg);
        }
        plugin.state = decoded?;
        plugin.status = PluginStatus::Active;
        plugin.view_dirty = true;
        plugin.last_error = None;
        Ok(())
    }

    /// Run `migrate(old_state)` when the new module exports it, then swap the module in.
    /// Leaves `plugin` untouched on failure.
    fn swap_in(
        replay: &mut ReplayRing,
        policy: &PluginBrokerPolicy,
        limits: &PluginLimits,
        plugin: &mut LoadedPlugin,
        next: PendingReload,
    ) -> Result<u64, String> {
        let mut candidate = ExecutionSession::default();
        let state = if next.module.program.find_export("migrate").is_some() {
            let (out, id) = run_recorded(
                &mut candidate,
                replay,
                policy,
                limits,
                &plugin.name,
                &next.module,
                "migrate",
                &[plugin.state.to_host_value()],
                &HostSnapshot::default(),
                WriteAccess::Denied,
                true,
            );
            note_run(plugin, "migrate", &out, id);
            let decoded = out.result.map_err(|e| e.rendered).and_then(|value| {
                StateEnvelope::from_host_value(&value).map_err(|e| format!("migrate: {e}"))
            });
            if let Err(msg) = &decoded {
                note_failure(replay, plugin, id, msg);
            }
            decoded?
        } else {
            plugin.state.clone()
        };
        plugin.session = candidate;
        plugin.module = Some(next.module);
        plugin.sha256 = next.sha256;
        plugin.shared_modules = next.shared_modules;
        plugin.capabilities = next.capabilities;
        plugin.state = state;
        plugin.generation += 1;
        plugin.reload_count += 1;
        plugin.view_dirty = true;
        plugin.status = PluginStatus::Active;
        plugin.last_error = None;
        plugin.pending = None;
        plugin.denied_sha256 = None;
        Ok(plugin.generation)
    }

    /// The approval `name` waits for, computed against the current lockfile.
    pub fn pending_approval(&self, name: &str) -> Option<ApprovalRequest> {
        let plugin = self.plugins.get(name)?;
        let (sha, caps, expanded, shared) = match &plugin.pending {
            Some(pending) => (
                &pending.sha256,
                &pending.capabilities,
                true,
                &pending.shared_modules,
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
            name: name.to_owned(),
            builtin: plugin.builtin,
            source_hash: sha.clone(),
            added_capabilities: added
                .externs
                .iter()
                .chain(&added.unknown)
                .cloned()
                .collect(),
            added,
            capabilities: caps.clone(),
            expanded,
            shared_modules: shared.clone(),
        })
    }

    /// Every pending approval, in name order.
    pub fn pending_approvals(&self) -> Vec<ApprovalRequest> {
        self.plugins
            .keys()
            .filter_map(|name| self.pending_approval(name))
            .collect()
    }

    /// Approve exactly what the user saw: the pending source `expected_hash` needing at
    /// most `expected_caps` (the prompt's [`ApprovalRequest::added_capabilities`]).
    ///
    /// When a hot reload changed the waiting source, or it now needs a capability outside
    /// `expected_caps`, nothing is granted and [`ApproveError::Stale`] carries the current
    /// request to show instead. On success the lockfile records the approval; save it
    /// afterwards with `lockfile().save(path)`.
    pub fn approve_pending_checked(
        &mut self,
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
        self.approve_plugin(name).map_err(ApproveError::Failed)
    }

    /// Deny the approval `name` waits for.
    ///
    /// A pending update of an approved plugin is dropped and the previously approved
    /// version keeps running; reloading the same denied source does not prompt again. A
    /// plugin with nothing approved running is unloaded. The lockfile is never changed.
    pub fn deny_pending(&mut self, name: &str) -> Result<DenyOutcome, String> {
        let plugin = self
            .plugins
            .get_mut(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        if let Some(pending) = plugin.pending.take() {
            plugin.denied_sha256 = Some(pending.sha256);
            plugin.status = PluginStatus::Active;
            plugin.last_error = None;
            return Ok(DenyOutcome::KeptPrevious {
                generation: plugin.generation,
            });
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
        let Self {
            plugins,
            lockfile,
            replay,
            policy,
            limits,
            ..
        } = self;
        let plugin = plugins
            .get_mut(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        if let Some(pending) = plugin.pending.clone() {
            let (sha, caps) = (pending.sha256.clone(), pending.capabilities.clone());
            match Self::swap_in(replay, policy, limits, plugin, pending) {
                Ok(_) => {
                    lockfile.approve(name, &sha, &caps);
                    return Ok(());
                }
                Err(msg) => {
                    plugin.last_error = Some(msg.clone());
                    return Err(msg);
                }
            }
        }
        match &plugin.status {
            PluginStatus::Active => {
                lockfile.approve(name, &plugin.sha256, &plugin.capabilities);
                Ok(())
            }
            PluginStatus::Error(msg) => Err(msg.clone()),
            PluginStatus::PendingApproval(_) => {
                let (sha, caps) = (plugin.sha256.clone(), plugin.capabilities.clone());
                let mut taken = plugins.remove(name).ok_or("plugin vanished")?;
                let result = self.initialize(&mut taken);
                if let Err(msg) = &result {
                    taken.status = PluginStatus::Error(msg.clone());
                    taken.last_error = Some(msg.clone());
                } else {
                    self.lockfile.approve(name, &sha, &caps);
                }
                self.plugins.insert(name.to_owned(), taken);
                result
            }
        }
    }

    fn read_source(&self, plugin: &LoadedPlugin) -> Result<String, String> {
        if let Some(path) = &plugin.source_path {
            return std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()));
        }
        if plugin.builtin {
            return match &self.builtin_dir {
                Some(dir) => read_plugin_source(dir, &plugin.name).map_err(|e| e.to_string()),
                None => builtin_plugin_source(&plugin.name)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("no built-in plugin named `{}`", plugin.name)),
            };
        }
        Err(format!("plugin `{}` has no source to reload", plugin.name))
    }

    /// Re-read, compile, and capability-check a plugin's source, then swap it in only if
    /// everything succeeds. On any error the previous module, state, and view stay live and
    /// the error is stored in `last_error`.
    pub fn reload_plugin(&mut self, name: &str) -> Result<ReloadOutcome, String> {
        let plugin = self
            .plugins
            .get(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let source = match self.read_source(plugin) {
            Ok(source) => source,
            Err(msg) => return Err(self.record_error(name, msg)),
        };
        let resolved = match self.resolve_source(&source, plugin.builtin) {
            Ok(resolved) => resolved,
            Err(msg) => {
                // The running version (if any) stays live. Remember what the new source
                // imports so creating the missing module reloads it.
                if let Some(plugin) = self.plugins.get_mut(name)
                    && !plugin.is_runnable()
                {
                    plugin.shared_modules = direct_shared_modules(&source);
                }
                return Err(self.record_error(name, msg));
            }
        };
        let sha = resolved.sha256();
        let serving = plugin.module.is_some()
            && (plugin.status == PluginStatus::Active || plugin.pending.is_some());

        if !serving {
            // Nothing approved is running: reload is a fresh install that keeps counters.
            let (builtin, path) = (plugin.builtin, plugin.source_path.clone());
            let (generation, reloads) = (plugin.generation, plugin.reload_count);
            let status = self.install(name, &source, builtin, path)?;
            let plugin = self.plugins.get_mut(name).ok_or("plugin vanished")?;
            plugin.generation = generation + 1;
            plugin.reload_count = reloads + 1;
            return Ok(match status {
                PluginStatus::PendingApproval(caps) => ReloadOutcome::PendingApproval(caps),
                _ => ReloadOutcome::Swapped {
                    generation: plugin.generation,
                },
            });
        }

        let denied = plugin.denied_sha256.as_deref() == Some(sha.as_str());
        if (plugin.sha256 == sha || denied) && plugin.pending.is_none() {
            // Unchanged, or the user already denied exactly this source.
            if let Some(p) = self.plugins.get_mut(name) {
                p.last_error = None;
            }
            return Ok(ReloadOutcome::Unchanged);
        }

        let module = match resolved.compile_plugin(false) {
            Ok(module) => module,
            Err(e) => return Err(self.record_error(name, e.to_string())),
        };
        let caps = summarize(&module);
        if let Some(msg) = unknown_error(&caps) {
            return Err(self.record_error(name, msg));
        }
        let next = PendingReload {
            module,
            sha256: sha.clone(),
            capabilities: caps.clone(),
            shared_modules: resolved.module_names(),
        };
        let Self {
            plugins,
            lockfile,
            replay,
            policy,
            limits,
            ..
        } = self;
        let plugin = plugins.get_mut(name).ok_or("plugin vanished")?;
        match lockfile.check(name, &sha, &caps) {
            ApprovalStatus::Approved => match Self::swap_in(replay, policy, limits, plugin, next) {
                Ok(generation) => {
                    lockfile.refresh_sha(name, &sha);
                    Ok(ReloadOutcome::Swapped { generation })
                }
                Err(msg) => {
                    plugin.last_error = Some(msg.clone());
                    Err(msg)
                }
            },
            other => {
                let need = other.needs_approval().cloned().unwrap_or_default();
                plugin.pending = Some(next);
                plugin.status = PluginStatus::PendingApproval(need.clone());
                Ok(ReloadOutcome::PendingApproval(need))
            }
        }
    }

    fn record_error(&mut self, name: &str, msg: String) -> String {
        if let Some(plugin) = self.plugins.get_mut(name) {
            plugin.last_error = Some(msg.clone());
        }
        msg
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
                plugin.state = state;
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
                note_failure(replay, plugin, id, &msg);
                plugin.last_error = Some(msg.clone());
                DispatchResult {
                    writes: Vec::new(),
                    toasts: Vec::new(),
                    rejected: out.rejected,
                    view_dirty: false,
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
        let p = self
            .plugin(name)
            .filter(|p| p.is_runnable() && !p.has_pending_reload())?;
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
                note_failure(replay, plugin, id, &msg);
                plugin.last_error = Some(msg.clone());
                WorkDispatch {
                    reply: None,
                    result: DispatchResult {
                        rejected: out.rejected,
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
                note_failure(replay, plugin, id, &msg);
                plugin.last_error = Some(msg.clone());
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
                granted_capabilities: self
                    .lockfile
                    .get(&p.name)
                    .map(|a| a.externs.iter().cloned().collect())
                    .unwrap_or_default(),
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
            .chain(plugin.pending.as_ref().map(|p| &p.module));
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
            .chain(plugin.pending.as_ref().map(|p| &p.module));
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
            (Some(pending), _) => Some(("pending", &pending.module)),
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
        plugin.state = state;
        plugin.view_dirty = true;
        Ok(status)
    }
}

/// `1234567` as `1,234,567`.
/// `shared.<name>` modules `source` imports directly, for plugins that failed to resolve.
fn direct_shared_modules(source: &str) -> Vec<String> {
    let mut names: Vec<String> = shared_imports(source)
        .into_iter()
        .map(|name| format!("{}.{name}", zeile_protocol::SHARED_NAMESPACE))
        .collect();
    names.sort();
    names.dedup();
    names
}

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
