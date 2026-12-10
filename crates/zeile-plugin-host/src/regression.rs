//! Regression replay of recorded plugin runs against a (possibly changed) program.
//!
//! `morrow::replay_regression` re-runs a recorded transcript against a new program and
//! answers each host call from the recording while it still matches; the first call that
//! departs stops the run. [`regression_check`] wraps it, adds the structured transcript
//! diff (`morrow::diff_transcripts`), and condenses both into a [`RegressionSummary`]: exact
//! call-level match and divergence counts, outcome change, and the fuel and memory delta.

use morrow::{
    HostValue, Percent, Program, RecordedOutcome, RegressionOptions, Transcript, replay_regression,
};
use serde::{Deserialize, Serialize};

/// Fuel may grow by this many percent before a replay counts as a regression.
pub const REGRESSION_FUEL_TOLERANCE_PCT: i64 = 10;

/// Result of replaying one recorded run against a program.
#[allow(clippy::struct_excessive_bools)] // one flag per independent finding
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionSummary {
    pub plugin: String,
    /// Replay-log id of the recorded run.
    pub run_id: u64,
    pub export: String,
    /// `"running"` (the active module) or `"pending"` (a reload awaiting approval).
    pub target: String,
    /// The program differs from the one that was recorded.
    pub program_changed: bool,
    /// `"pass"`, `"changed"`, or `"mismatch"`.
    pub status: String,
    /// No divergence, no fuel regression, and the same outcome.
    pub ok: bool,
    /// Host calls in the recording.
    pub recorded_calls: usize,
    /// Host calls the program made that matched the recording, in order.
    pub matched_calls: usize,
    /// Recorded calls that were not matched (`recorded_calls - matched_calls`).
    pub diverged_calls: usize,
    /// One line describing the first divergent host call, if any.
    pub divergence: Option<String>,
    /// Index of the first host call where the two runs differ, if any.
    pub first_divergent_call: Option<usize>,
    /// Kind of that difference (`"extra_call"`, `"args_changed"`, ...), if any.
    pub first_divergence_kind: Option<String>,
    /// The returned value or trap changed.
    pub outcome_changed: bool,
    pub old_outcome: String,
    pub new_outcome: String,
    pub fuel_old: u64,
    pub fuel_new: u64,
    pub fuel_delta: i64,
    /// Signed change in percent (`"+12.50"`), `None` when the recording used no fuel.
    pub fuel_pct: Option<String>,
    /// Fuel grew by more than [`REGRESSION_FUEL_TOLERANCE_PCT`] percent.
    pub fuel_regressed: bool,
    pub mem_old: u64,
    pub mem_new: u64,
    pub mem_delta: i64,
}

fn describe_outcome(outcome: &RecordedOutcome) -> String {
    match outcome {
        RecordedOutcome::Value(value) => describe_value(value),
        RecordedOutcome::Trap { kind, message } => format!("trap {kind}: {message}"),
    }
}

/// A short rendering of a returned value: views are large, so only scalars are spelled out.
fn describe_value(value: &HostValue) -> String {
    let text = value.format_canonical();
    if text.chars().count() <= 80 {
        text
    } else {
        let head: String = text.chars().take(77).collect();
        format!("{head}...")
    }
}

/// Replay the recorded `transcript` of run `run_id` against `program` (`target` labels
/// it) and summarize the result.
pub fn regression_check(
    plugin: &str,
    run_id: u64,
    target: &str,
    program: &Program,
    transcript: &Transcript,
) -> Result<RegressionSummary, String> {
    let options = RegressionOptions {
        max_fuel_regression: Some(Percent::from_hundredths(
            REGRESSION_FUEL_TOLERANCE_PCT * 100,
        )),
        ..RegressionOptions::default()
    };
    let report = replay_regression(program, transcript, &options)
        .map_err(|e| format!("run #{run_id} cannot be replayed: {e}"))?;
    let diff = report.diff(transcript);
    let first = diff.first_divergence.as_ref();
    Ok(RegressionSummary {
        plugin: plugin.to_owned(),
        run_id,
        export: report.export.clone(),
        target: target.to_owned(),
        program_changed: report.program_changed,
        status: report.status.as_str().to_owned(),
        ok: report.ok,
        recorded_calls: report.calls.recorded,
        matched_calls: report.calls.matched,
        diverged_calls: report.calls.recorded.saturating_sub(report.calls.matched),
        divergence: report.calls.divergence.as_ref().map(ToString::to_string),
        first_divergent_call: first.map(|d| d.index),
        first_divergence_kind: first.map(|d| d.kind.as_str().to_owned()),
        outcome_changed: report.outcome_changed,
        old_outcome: describe_outcome(&report.original.outcome),
        new_outcome: describe_outcome(&report.new.outcome),
        fuel_old: report.fuel.old,
        fuel_new: report.fuel.new,
        fuel_delta: report.fuel.delta,
        fuel_pct: report.fuel.pct.map(Percent::signed_decimal),
        fuel_regressed: report.fuel_regressed,
        mem_old: report.memory.old,
        mem_new: report.memory.new,
        mem_delta: report.memory.delta,
    })
}
