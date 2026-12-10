//! Deterministic plugin profiles for the Inspector, built on Morrow's profiler.
//!
//! A profile replays one recorded plugin run (`morrow::profile_transcript`) and attributes
//! every unit of fuel to the function and line that spent it, so the numbers are exact and
//! identical on every machine. [`PluginProfileSummary`] keeps the top hotspots by self
//! fuel, an optional self-contained HTML flame graph (`morrow::render_flamegraph_html`),
//! and, when an earlier profile of the same plugin exists, the change against it
//! (`morrow::diff_profiles`).

use morrow::{
    Percent, ProfileOptions, ProfileReport, ProfileThresholds, Program, Transcript, diff_profiles,
    profile_transcript, render_flamegraph_html,
};
use serde::{Deserialize, Serialize};

/// Hotspots kept in a [`PluginProfileSummary`].
pub const MAX_PROFILE_HOTSPOTS: usize = 12;

/// Total fuel may grow by this many percent between two profiles before the newer one
/// counts as a regression.
pub const PROFILE_FUEL_REGRESSION_PCT: i64 = 10;

/// One function's share of a profiled run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionHotspot {
    pub function: String,
    /// Fuel spent in the function's own instructions.
    pub self_fuel: u64,
    /// Fuel spent in the function and everything it called.
    pub total_fuel: u64,
    pub calls: u64,
    /// `self_fuel` as a whole percentage of the run's total fuel (`0..=100`).
    pub share_pct: u8,
}

/// How a profile changed against the previous profile of the same plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileBaseline {
    /// Both profiles ran the same export of the same program.
    pub same_program: bool,
    pub previous_fuel: u64,
    /// `total_fuel - previous_fuel`.
    pub fuel_delta: i64,
    /// Signed change in percent with two decimals (`"+12.50"`), `None` when the previous
    /// run used no fuel.
    pub fuel_pct: Option<String>,
    /// Total fuel grew by more than [`PROFILE_FUEL_REGRESSION_PCT`] percent.
    pub fuel_regressed: bool,
    /// Functions that got more expensive (or appeared), largest change first.
    pub regressed_functions: Vec<String>,
    /// Functions that got cheaper (or disappeared), largest change first.
    pub improved_functions: Vec<String>,
}

/// Inspector view of one deterministic plugin profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginProfileSummary {
    pub plugin: String,
    /// Export that was profiled, such as `"view"`.
    pub export: String,
    /// `"replay"` (an offline replay of a recorded run) or `"run"`.
    pub mode: String,
    /// One line: the returned value or the trap.
    pub outcome: String,
    pub total_fuel: u64,
    /// Calls across every profiled function.
    pub total_calls: u64,
    pub host_calls: u64,
    pub mem_peak: u64,
    /// Top functions by `self_fuel`, largest first (ties by name), at most
    /// [`MAX_PROFILE_HOTSPOTS`].
    pub hotspots: Vec<FunctionHotspot>,
    /// Self-contained HTML flame graph (no network access), when requested.
    pub flamegraph_html: Option<String>,
    /// Change against the previous profile of this plugin, if any.
    pub baseline: Option<ProfileBaseline>,
}

/// `part` as a whole percentage of `whole`, clamped to `0..=100`.
fn share_pct(part: u64, whole: u64) -> u8 {
    if whole == 0 {
        return 0;
    }
    let pct = u128::from(part) * 100 / u128::from(whole);
    u8::try_from(pct.min(100)).unwrap_or(100)
}

impl PluginProfileSummary {
    /// Summarize `report` for `plugin`, rendering the flame graph when `flamegraph` is set.
    pub fn from_report(plugin: &str, report: &ProfileReport, flamegraph: bool) -> Self {
        let mut hotspots: Vec<FunctionHotspot> = report
            .functions
            .iter()
            .map(|f| FunctionHotspot {
                function: f.name.clone(),
                self_fuel: f.self_fuel,
                total_fuel: f.inclusive_fuel,
                calls: f.calls,
                share_pct: share_pct(f.self_fuel, report.total_fuel),
            })
            .collect();
        hotspots.sort_by(|a, b| {
            b.self_fuel
                .cmp(&a.self_fuel)
                .then_with(|| a.function.cmp(&b.function))
        });
        let total_calls = hotspots.iter().map(|h| h.calls).sum();
        hotspots.truncate(MAX_PROFILE_HOTSPOTS);
        Self {
            plugin: plugin.to_owned(),
            export: report.export.clone(),
            mode: report.mode.as_str().to_owned(),
            outcome: report.outcome.describe(),
            total_fuel: report.total_fuel,
            total_calls,
            host_calls: report.host_calls,
            mem_peak: report.mem_peak,
            hotspots,
            flamegraph_html: flamegraph.then(|| render_flamegraph_html(report)),
            baseline: None,
        }
    }

    /// Fill [`Self::baseline`] by comparing `head` (this profile's report) with `base`.
    pub fn with_baseline(mut self, base: &ProfileReport, head: &ProfileReport) -> Self {
        let thresholds = ProfileThresholds {
            max_fuel_regression: Some(Percent::from_hundredths(PROFILE_FUEL_REGRESSION_PCT * 100)),
            max_memory_regression: None,
        };
        let diff = diff_profiles(base, head, thresholds);
        self.baseline = Some(ProfileBaseline {
            same_program: diff.same_program,
            previous_fuel: diff.fuel.old,
            fuel_delta: diff.fuel.delta,
            fuel_pct: diff.fuel.pct.map(Percent::signed_decimal),
            fuel_regressed: diff.fuel_regressed,
            regressed_functions: diff.regressions.into_iter().map(|d| d.name).collect(),
            improved_functions: diff.improvements.into_iter().map(|d| d.name).collect(),
        });
        self
    }

    /// The hottest function, if the run executed any code.
    pub fn top_hotspot(&self) -> Option<&FunctionHotspot> {
        self.hotspots.first()
    }
}

/// Profile the run recorded in `transcript_json` against `program` (an offline,
/// deterministic replay).
pub fn profile_recorded_run(
    program: &Program,
    transcript_json: &str,
) -> Result<ProfileReport, String> {
    let transcript = Transcript::from_json(transcript_json)
        .map_err(|e| format!("unreadable transcript: {e}"))?;
    profile_transcript(program, &transcript, ProfileOptions::default())
        .map_err(|e| format!("cannot profile: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_are_whole_clamped_percentages() {
        assert_eq!(share_pct(0, 0), 0);
        assert_eq!(share_pct(1, 3), 33);
        assert_eq!(share_pct(3, 3), 100);
        assert_eq!(share_pct(u64::MAX, 1), 100);
    }
}
