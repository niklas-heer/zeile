//! Stepped, budgeted plugin execution with transactional writes and a replay ring.
//!
//! Each invocation drives a plugin-local session through `resume(slice_fuel) -> Step::HostCall ->
//! provide -> ... -> Step::Done`, answering every host call from a [`HostDataProvider`] and
//! queueing writes. A completed trap has a `morrow::Transcript` so it can be
//! replayed offline with `morrow replay`. A trap or slice-budget cancellation discards
//! every queued write.
//!
//! Serializing a transcript to JSON is the expensive part of recording, so
//! [`run_export_with`] only does it when the run failed or the caller asked for it with
//! [`TranscriptCapture::Always`].

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use morrow::{
    HostCtx, HostError, HostReply, HostValue, Limits, Program, RenderOptions, Session, Step, Trap,
    TrapKind,
};
use serde::{Deserialize, Serialize};
use zeile_protocol::{
    CompiledModule, PLUGIN_MAX_SLICES, PLUGIN_SLICE_FUEL, PLUGIN_TOTAL_FUEL, UiToast,
};

use crate::bridge::{
    Broker, HostDataProvider, PluginBrokerPolicy, PolicyViolation, QueuedWrite, WriteAccess,
};

/// Default fuel budget for one advice run.
pub const ADVICE_FUEL: u64 = 50_000;
/// Default wall-clock budget for one advice run.
pub const ADVICE_WALL: Duration = Duration::from_millis(2);
/// Fuel per slice during advice runs, small enough to check the wall clock frequently
/// without adding yield overhead to short advice runs.
pub const ADVICE_SLICE_FUEL: u64 = 1_000;

/// Budget and rules for one command advice run ([`crate::PluginSupervisor::dispatch_advice`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdviceLimits {
    /// Whole-run fuel limit.
    pub fuel: u64,
    /// Wall-clock limit checked between fuel slices and host calls.
    pub wall: Duration,
    /// Whether `editor.call_original` is allowed (`true` for `instead` advice only).
    pub allow_original: bool,
}

impl Default for AdviceLimits {
    fn default() -> Self {
        Self {
            fuel: ADVICE_FUEL,
            wall: ADVICE_WALL,
            allow_original: false,
        }
    }
}

/// Extra per-run rules enforced by [`ExecutionSession::run_controlled`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunControl {
    pub(crate) wall_limit: Option<Duration>,
    pub(crate) allow_original: bool,
}

/// Execution budget for one plugin run.
///
/// Keep `slice_fuel * max_slices >= total_limits.fuel` (see
/// [`Self::slices_cover_total_fuel`]); otherwise the slice count cancels runs that are
/// still well within their fuel budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginLimits {
    /// Fuel per `resume` slice before the VM yields back to the host.
    pub slice_fuel: u64,
    /// Whole-run fuel, memory, and call-depth limits.
    pub total_limits: Limits,
    /// Fuel slices (yields) allowed before the run is cancelled.
    pub max_slices: usize,
}

impl Default for PluginLimits {
    /// 20,000 fuel per slice, 100 slices, 2,000,000 total fuel
    /// (`zeile_protocol::PLUGIN_*`), 32 MiB of memory, and call depth 128.
    fn default() -> Self {
        Self {
            slice_fuel: PLUGIN_SLICE_FUEL,
            total_limits: Limits {
                fuel: PLUGIN_TOTAL_FUEL,
                memory_bytes: 32 * 1024 * 1024,
                call_depth: 128,
            },
            max_slices: PLUGIN_MAX_SLICES,
        }
    }
}

impl PluginLimits {
    /// Whether the slices together grant at least the whole-run fuel, so only the total
    /// fuel limit (never the slice count) stops a run that keeps computing.
    pub fn slices_cover_total_fuel(&self) -> bool {
        let slices = u64::try_from(self.max_slices).unwrap_or(u64::MAX);
        self.slice_fuel.saturating_mul(slices) >= self.total_limits.fuel
    }
}

/// When a run serializes its `morrow::Transcript` to JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranscriptCapture {
    /// Only when the invocation trapped (the default).
    #[default]
    OnFailure,
    /// After every run, including successful ones (debugging, recording).
    Always,
}

/// Cost of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunTelemetry {
    pub duration_us: u128,
    pub fuel_used: u64,
    pub mem_peak: u64,
    /// Fuel slices the run used (1 + the number of yields).
    pub slices: usize,
    /// Host calls answered.
    pub host_calls: usize,
}

/// Why a run produced no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunErrorKind {
    /// The VM trapped (including `OutOfFuel` and host errors).
    Trap(TrapKind),
    /// The run used `max_slices` fuel slices and was cancelled.
    SliceBudgetExhausted,
    /// The run exceeded its wall-clock budget and was cancelled.
    WallTimeout,
    /// The export does not exist or the run could not start.
    Call,
}

/// A failed run, with a rendered Morrow diagnostic (source snippet and stack trace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub kind: RunErrorKind,
    pub rendered: String,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.rendered)
    }
}

impl std::error::Error for RunError {}

/// Everything one run produced.
#[derive(Debug, Clone)]
pub struct RunOutput {
    pub result: Result<HostValue, RunError>,
    /// Policy-approved writes, in call order. Always empty when `result` is an error.
    pub writes: Vec<QueuedWrite>,
    /// Toasts the run emitted through `editor.notify`, in call order. Always empty when
    /// `result` is an error.
    pub toasts: Vec<UiToast>,
    /// Writes the broker refused (the plugin saw `false`). Kept even on failure.
    pub rejected: Vec<PolicyViolation>,
    pub telemetry: RunTelemetry,
    /// Canonical `morrow::Transcript` JSON. Present on traps, absent on cancellation,
    /// and after a successful run only with [`TranscriptCapture::Always`].
    pub transcript_json: Option<String>,
}

/// Host that defers every call, so each one surfaces as `Step::HostCall`.
pub(crate) struct DeferAll;

impl morrow::Host for DeferAll {
    fn call(
        &mut self,
        extern_idx: u32,
        _args: &[HostValue],
        _ctx: &mut HostCtx<'_>,
    ) -> Result<HostValue, HostError> {
        Err(HostError::new(format!(
            "extern {extern_idx} must be answered through Step::HostCall"
        )))
    }

    fn call_step(
        &mut self,
        _extern_idx: u32,
        _args: &[HostValue],
        _ctx: &mut HostCtx<'_>,
    ) -> Result<HostReply, HostError> {
        Ok(HostReply::Pending)
    }
}

fn extern_name(program: &Program, extern_idx: u32) -> String {
    usize::try_from(extern_idx)
        .ok()
        .and_then(|i| program.externs.get(i))
        .map_or_else(
            || format!("<extern {extern_idx}>"),
            |e| e.qualified_name.clone(),
        )
}

/// Run `export` of `module` with `args` against `snap`, serializing the transcript only
/// when the run fails ([`TranscriptCapture::OnFailure`]).
///
/// With [`WriteAccess::Transactional`], write externs are checked against `policy` and
/// queued; with [`WriteAccess::Denied`] they return `false`. Writes and toasts are
/// returned only when the export returns a value.
pub fn run_export(
    module: &CompiledModule,
    export: &str,
    args: &[HostValue],
    snap: &dyn HostDataProvider,
    policy: &PluginBrokerPolicy,
    limits: &PluginLimits,
    access: WriteAccess,
) -> RunOutput {
    run_export_with(
        module,
        export,
        args,
        snap,
        policy,
        limits,
        access,
        TranscriptCapture::OnFailure,
    )
}

/// [`run_export`] with an explicit [`TranscriptCapture`] mode.
#[allow(clippy::too_many_arguments)]
pub fn run_export_with(
    module: &CompiledModule,
    export: &str,
    args: &[HostValue],
    snap: &dyn HostDataProvider,
    policy: &PluginBrokerPolicy,
    limits: &PluginLimits,
    access: WriteAccess,
    capture: TranscriptCapture,
) -> RunOutput {
    let mode = match capture {
        TranscriptCapture::Always => morrow::TranscriptCapture::Always,
        TranscriptCapture::OnFailure => morrow::TranscriptCapture::OnFailure,
    };
    ExecutionSession::default().run(module, export, args, snap, policy, limits, access, mode)
}

/// One plugin generation owns the VM capacity. Snapshots, grants, pending writes
/// and limits are scoped to a single invocation. A clone starts cold.
#[derive(Debug, Default)]
pub(crate) struct ExecutionSession(Option<Session>);

impl Clone for ExecutionSession {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ExecutionSession {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        &mut self,
        module: &CompiledModule,
        export: &str,
        args: &[HostValue],
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        limits: &PluginLimits,
        access: WriteAccess,
        capture: morrow::TranscriptCapture,
    ) -> RunOutput {
        self.run_controlled(
            module,
            export,
            args,
            snap,
            policy,
            limits,
            access,
            capture,
            RunControl::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_controlled(
        &mut self,
        module: &CompiledModule,
        export: &str,
        args: &[HostValue],
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        limits: &PluginLimits,
        access: WriteAccess,
        capture: morrow::TranscriptCapture,
        control: RunControl,
    ) -> RunOutput {
        let started = Instant::now();
        let program: &Program = &module.program;
        let render = |trap: &Trap| trap.render(Some(&module.sources), RenderOptions::plain());
        let mut broker = Broker::new(snap, policy, access).allow_original(control.allow_original);
        let mut telemetry = RunTelemetry {
            slices: 1,
            ..RunTelemetry::default()
        };

        if self
            .0
            .as_ref()
            .is_some_and(|s| !Arc::ptr_eq(s.program(), &module.program))
        {
            self.0 = None;
        }
        let session = self
            .0
            .get_or_insert_with(|| Session::new(module.program.clone()));
        let mut run = match session.invoke(export, args, limits.total_limits) {
            Ok(run) => run.capture(capture),
            Err(e) => {
                return RunOutput {
                    result: Err(RunError {
                        kind: RunErrorKind::Call,
                        rendered: e.render(Some(&module.sources), RenderOptions::plain()),
                    }),
                    writes: Vec::new(),
                    toasts: Vec::new(),
                    rejected: Vec::new(),
                    telemetry,
                    transcript_json: None,
                };
            }
        };

        let as_error = |trap: Trap| RunError {
            kind: RunErrorKind::Trap(trap.kind),
            rendered: render(&trap),
        };
        let late = || {
            let wall = control.wall_limit?;
            let took = started.elapsed();
            (took >= wall).then(|| RunError {
                kind: RunErrorKind::WallTimeout,
                rendered: format!(
                    "error: `{export}` cancelled after {took:?} (wall limit {wall:?}); \
                     queued writes were discarded"
                ),
            })
        };
        let result = loop {
            if let Some(error) = late() {
                break Err(error);
            }
            let step = run.resume(&mut DeferAll, limits.slice_fuel);
            // The last slice may begin in time and end too late.
            if step.is_ok()
                && let Some(error) = late()
            {
                break Err(error);
            }
            match step {
                Ok(Step::Done(outcome)) => break Ok(outcome.value),
                Ok(Step::Yielded) => {
                    if telemetry.slices >= limits.max_slices {
                        break Err(RunError {
                            kind: RunErrorKind::SliceBudgetExhausted,
                            rendered: format!(
                                "error: `{export}` cancelled after {} fuel slices of {} fuel; \
                                 queued writes were discarded",
                                telemetry.slices, limits.slice_fuel
                            ),
                        });
                    }
                    telemetry.slices += 1;
                }
                Ok(Step::HostCall(call)) => {
                    telemetry.host_calls += 1;
                    let name = extern_name(program, call.extern_idx);
                    let reply = broker.answer(&name, &call.args);
                    if let Err(trap) = run.provide(reply, 0) {
                        break Err(as_error(trap));
                    }
                }
                Err(trap) => break Err(as_error(trap)),
            }
        };
        let stats = run.stats();
        telemetry.fuel_used = stats.fuel_used;
        telemetry.mem_peak = stats.mem_peak;
        telemetry.duration_us = started.elapsed().as_micros();
        // Consume the invocation even after a trap. An unfinished invocation
        // cancels on drop and cannot produce a partial replay.
        let transcript_json = run.into_transcript().map(|t| t.to_json());
        let Broker {
            writes,
            toasts,
            rejected,
            ..
        } = broker;
        let committed = result.is_ok();
        RunOutput {
            result,
            writes: if committed { writes } else { Vec::new() },
            toasts: if committed { toasts } else { Vec::new() },
            rejected,
            telemetry,
            transcript_json,
        }
    }
}

/// A finished run as the replay ring keeps it. Runs of a prepared change happen on a worker
/// and are logged when the change is committed.
#[derive(Debug, Clone)]
pub(crate) struct LoggedRun {
    summary: ReplayEntrySummary,
    transcript: Option<String>,
    program: Option<Arc<Program>>,
    pub(crate) telemetry: RunTelemetry,
}

impl LoggedRun {
    pub(crate) fn export(&self) -> &str {
        &self.summary.export
    }

    pub(crate) const fn succeeded(&self) -> bool {
        self.summary.succeeded
    }

    /// The run returned a value that did not decode.
    pub(crate) fn fail(&mut self, error: &str) {
        self.summary.succeeded = false;
        self.summary.error = Some(error.to_owned());
    }
}

impl ExecutionSession {
    /// [`Self::run`], plus the run's record. The transcript is kept when the run failed, or
    /// when it succeeded and `record_success` is set.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_logged(
        &mut self,
        plugin: &str,
        module: &CompiledModule,
        export: &str,
        args: &[HostValue],
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        limits: &PluginLimits,
        access: WriteAccess,
        record_success: bool,
    ) -> (RunOutput, LoggedRun) {
        self.run_logged_controlled(
            plugin,
            module,
            export,
            args,
            snap,
            policy,
            limits,
            access,
            record_success,
            RunControl::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_logged_controlled(
        &mut self,
        plugin: &str,
        module: &CompiledModule,
        export: &str,
        args: &[HostValue],
        snap: &dyn HostDataProvider,
        policy: &PluginBrokerPolicy,
        limits: &PluginLimits,
        access: WriteAccess,
        record_success: bool,
        control: RunControl,
    ) -> (RunOutput, LoggedRun) {
        let capture = if record_success {
            morrow::TranscriptCapture::Always
        } else {
            morrow::TranscriptCapture::OnFailure
        };
        let out = self.run_controlled(
            module, export, args, snap, policy, limits, access, capture, control,
        );
        let keep = record_success || out.result.is_err();
        let transcript = out.transcript_json.clone().filter(|_| keep);
        let logged = LoggedRun {
            summary: ReplayEntrySummary {
                id: 0,
                timestamp_ms: now_ms(),
                plugin: plugin.to_owned(),
                export: export.to_owned(),
                succeeded: out.result.is_ok(),
                fuel_used: out.telemetry.fuel_used,
                duration_us: u64::try_from(out.telemetry.duration_us).unwrap_or(u64::MAX),
                error: out.result.as_ref().err().map(|e| e.rendered.clone()),
                has_transcript: false,
            },
            program: transcript.as_ref().map(|_| module.program.clone()),
            transcript,
            telemetry: out.telemetry,
        };
        (out, logged)
    }
}

/// A recorded run kept for debugging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEntry {
    /// Run id shared with the [`ReplayEntrySummary`] of the same run; assigned by
    /// [`ReplayRing::push`] and [`ReplayRing::record_run`].
    #[serde(default)]
    pub id: u64,
    pub timestamp_ms: u64,
    pub plugin: String,
    pub export: String,
    /// Canonical `morrow::Transcript` JSON (`morrow replay` input).
    pub transcript_json: String,
}

/// One plugin run as listed by the Inspector, recorded whether or not its transcript was
/// kept. Ids increase monotonically per supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayEntrySummary {
    pub id: u64,
    pub timestamp_ms: u64,
    pub plugin: String,
    pub export: String,
    /// The export returned a value and its result decoded cleanly.
    pub succeeded: bool,
    pub fuel_used: u64,
    pub duration_us: u64,
    /// Rendered trap or decode error when the run failed.
    pub error: Option<String>,
    /// A transcript for this run is in the ring, so `verify_replay` can check it.
    pub has_transcript: bool,
}

/// Per-plugin ring of the most recent recorded runs, plus a bounded log of every run
/// (recorded or not) for the Inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayRing {
    capacity: usize,
    entries: BTreeMap<String, VecDeque<RecordedRun>>,
    /// Last id handed out; ids start at 1.
    last_id: u64,
    runs: VecDeque<ReplayEntrySummary>,
    run_capacity: usize,
}

#[derive(Debug, Clone)]
struct RecordedRun {
    entry: ReplayEntry,
    program: Option<Arc<Program>>,
}

// The transcript already carries the program's identity. The optional compiled
// program makes that recording usable offline after the plugin is reloaded.
impl PartialEq for RecordedRun {
    fn eq(&self, other: &Self) -> bool {
        self.entry == other.entry
    }
}

impl Eq for RecordedRun {}

/// Recorded runs kept per plugin.
pub const REPLAY_RING_CAPACITY: usize = 16;

/// Run summaries kept across all plugins (oldest dropped first).
pub const RUN_LOG_CAPACITY: usize = 256;

impl Default for ReplayRing {
    fn default() -> Self {
        Self::new(REPLAY_RING_CAPACITY)
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl ReplayRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: BTreeMap::new(),
            last_id: 0,
            runs: VecDeque::new(),
            run_capacity: RUN_LOG_CAPACITY,
        }
    }

    const fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Keep `entry`'s transcript under a fresh id (overwriting `entry.id`) and return it.
    pub fn push(&mut self, mut entry: ReplayEntry) -> u64 {
        let id = self.next_id();
        entry.id = id;
        self.store(entry, None);
        id
    }

    fn store(&mut self, entry: ReplayEntry, program: Option<Arc<Program>>) {
        let ring = self.entries.entry(entry.plugin.clone()).or_default();
        if ring.len() >= self.capacity {
            ring.pop_front();
        }
        ring.push_back(RecordedRun { entry, program });
    }

    /// Log a run under a fresh id (overwriting `summary.id`), keeping `transcript_json`
    /// in the ring when present. Returns the id.
    pub fn record_run(
        &mut self,
        summary: ReplayEntrySummary,
        transcript_json: Option<String>,
    ) -> u64 {
        self.record_run_with_program(summary, transcript_json, None)
    }

    pub(crate) fn record_run_with_program(
        &mut self,
        mut summary: ReplayEntrySummary,
        transcript_json: Option<String>,
        program: Option<Arc<Program>>,
    ) -> u64 {
        let id = self.next_id();
        summary.id = id;
        summary.has_transcript = transcript_json.is_some();
        if let Some(transcript_json) = transcript_json {
            self.store(
                ReplayEntry {
                    id,
                    timestamp_ms: summary.timestamp_ms,
                    plugin: summary.plugin.clone(),
                    export: summary.export.clone(),
                    transcript_json,
                },
                program,
            );
        }
        if self.runs.len() >= self.run_capacity {
            self.runs.pop_front();
        }
        self.runs.push_back(summary);
        id
    }

    pub(crate) fn log(&mut self, run: LoggedRun) -> u64 {
        self.record_run_with_program(run.summary, run.transcript, run.program)
    }

    /// Mark run `id` as failed after the fact (its value did not decode).
    pub fn mark_failed(&mut self, id: u64, error: &str) {
        if let Some(run) = self.runs.iter_mut().rev().find(|r| r.id == id) {
            run.succeeded = false;
            run.error = Some(error.to_owned());
        }
    }

    /// Oldest first.
    pub fn entries(&self, plugin: &str) -> impl Iterator<Item = &ReplayEntry> {
        self.entries
            .get(plugin)
            .into_iter()
            .flatten()
            .map(|run| &run.entry)
    }

    pub fn latest(&self, plugin: &str) -> Option<&ReplayEntry> {
        self.entries
            .get(plugin)
            .and_then(VecDeque::back)
            .map(|run| &run.entry)
    }

    /// The recorded transcript of run `id`, if it is still in the ring.
    pub fn find(&self, id: u64) -> Option<&ReplayEntry> {
        self.recorded_run(id).map(|run| &run.entry)
    }

    pub(crate) fn recorded_program(&self, id: u64) -> Option<&Arc<Program>> {
        self.recorded_run(id)?.program.as_ref()
    }

    fn recorded_run(&self, id: u64) -> Option<&RecordedRun> {
        self.entries
            .values()
            .flatten()
            .find(|run| run.entry.id == id)
    }

    /// Every logged run, oldest first, with `has_transcript` as recorded at run time.
    pub fn runs(&self) -> impl DoubleEndedIterator<Item = &ReplayEntrySummary> {
        self.runs.iter()
    }

    /// The logged summary of run `id`, if it is still in the log.
    pub fn run(&self, id: u64) -> Option<&ReplayEntrySummary> {
        self.runs.iter().rev().find(|r| r.id == id)
    }

    /// Recorded transcripts kept for `plugin`.
    pub fn len(&self, plugin: &str) -> usize {
        self.entries.get(plugin).map_or(0, VecDeque::len)
    }

    /// No transcripts are recorded (the run log may still hold summaries).
    pub fn is_empty(&self) -> bool {
        self.entries.values().all(VecDeque::is_empty)
    }

    /// Drop `plugin`'s transcripts and run summaries.
    pub fn clear(&mut self, plugin: &str) {
        self.entries.remove(plugin);
        self.runs.retain(|r| r.plugin != plugin);
    }
}

#[cfg(test)]
mod tests {
    use zeile_protocol::compile_module;

    use super::*;
    use crate::bridge::HostSnapshot;

    #[test]
    fn a_run_that_finishes_after_its_deadline_timed_out() {
        // One slice does all of it, so no pause between slices can end the run early.
        let source = r#"import editor
pub fn count(to: Int) -> Int {
    let _ = editor.set_status("counted")
    let mut i = 0
    while i < to { i = i + 1 }
    i
}"#;
        let module = compile_module(source, false).unwrap();
        let limits = PluginLimits {
            slice_fuel: u64::MAX,
            total_limits: Limits {
                fuel: u64::MAX,
                ..PluginLimits::default().total_limits
            },
            max_slices: 1,
        };
        let run = |to, wall| {
            ExecutionSession::default().run_controlled(
                &module,
                "count",
                &[HostValue::Int(to)],
                &HostSnapshot::default(),
                &PluginBrokerPolicy::default(),
                &limits,
                WriteAccess::Transactional,
                morrow::TranscriptCapture::OnFailure,
                RunControl {
                    wall_limit: Some(wall),
                    allow_original: false,
                },
            )
        };
        // Two million rounds take longer than this on any machine.
        let late = run(2_000_000, Duration::from_millis(1));
        assert_eq!(late.result.unwrap_err().kind, RunErrorKind::WallTimeout);
        assert!(late.writes.is_empty());
        let early = run(3, Duration::from_secs(3600));
        assert_eq!(early.result, Ok(HostValue::Int(3)));
        assert_eq!(early.writes.len(), 1);
    }
}
