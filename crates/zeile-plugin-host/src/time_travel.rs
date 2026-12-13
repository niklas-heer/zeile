//! Offline what-if replay and regression tests from recorded plugin runs.

use std::fmt::Write as _;

use morrow::{
    CallCompareStatus, DebugOptions, ForkError, ForkPoint, HostValue, PendingHostCall, Program,
    ReplaySession, ReplyProvenance, TestGenOptions, TimelineCallComparison, TimelineId,
    TimelineStatus, TypeRef, test_from_transcript,
    testgen::{TestGenError, display_value},
};
use serde::{Deserialize, Serialize};

use crate::supervisor::PluginSupervisor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkCallComparison {
    pub index: usize,
    pub extern_name: String,
    /// Morrow's call comparison status, such as `reply_changed`.
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeTravelDiff {
    pub entry_id: u64,
    pub plugin: String,
    pub export: String,
    /// Zero-based index in the recorded host-call list.
    pub fork_call_index: usize,
    pub fork_extern: String,
    pub original_outcome: String,
    pub forked_outcome: String,
    pub outcome_changed: bool,
    pub diverged_calls: usize,
    pub comparisons: Vec<ForkCallComparison>,
    /// A Morrow test block for a completed fork that returned a value, when requested.
    pub generated_test_mr: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedHostCall {
    pub index: usize,
    pub extern_name: String,
    pub args_preview: String,
    pub reply_preview: String,
}

impl PluginSupervisor {
    /// List the recorded host calls in execution order, with zero-based indices.
    pub fn recorded_host_calls(&self, entry_id: u64) -> Result<Vec<RecordedHostCall>, String> {
        let (_, transcript) = self.recorded_transcript(entry_id)?;
        let program = self.replay().recorded_program(entry_id);
        let display = |value: &HostValue| {
            program.map_or_else(
                || value.format_canonical(),
                |program| display_value(value, &program.types),
            )
        };
        Ok(transcript
            .calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                let args: Vec<_> = call.args.iter().map(display).collect();
                let reply = match &call.reply {
                    Ok(value) => display(value),
                    Err(message) => format!("host error: {message}"),
                };
                RecordedHostCall {
                    index,
                    extern_name: call.extern_name.clone(),
                    args_preview: preview(format!("({})", args.join(", "))),
                    reply_preview: preview(reply),
                }
            })
            .collect())
    }

    /// Replace one recorded reply and finish the fork offline. Morrow reuses later
    /// replies at matching call indices. New or changed calls get neutral replies.
    pub fn fork_and_replay(
        &self,
        entry_id: u64,
        host_call_index: usize,
        override_reply: HostValue,
        generate_test: bool,
    ) -> Result<TimeTravelDiff, String> {
        let (entry, transcript) = self.recorded_transcript(entry_id)?;
        let fork_call = transcript.calls.get(host_call_index).ok_or_else(|| {
            format!(
                "run #{entry_id}: no host call at index {host_call_index} ({} recorded)",
                transcript.calls.len()
            )
        })?;
        let program = self
            .replay()
            .recorded_program(entry_id)
            .ok_or_else(|| format!("run #{entry_id}: the recorded program is unavailable"))?;
        let fail = |error: ForkError| format!("run #{entry_id}: {error}");
        let mut session =
            ReplaySession::open(program.clone(), &transcript, None, DebugOptions::default())
                .map_err(|error| format!("run #{entry_id}: {error}"))?;
        let original = TimelineId(0);
        let (fork, mut status) = session
            .fork(
                original,
                "what-if",
                ForkPoint::Reply {
                    call_index: host_call_index,
                    reply: Ok(override_reply),
                    host_fuel: None,
                },
            )
            .map_err(fail)?;
        while let TimelineStatus::AwaitingReply(pending) = status {
            status = session
                .provide(fork, default_reply(program, &pending), 0)
                .map_err(fail)?;
        }
        let diff = session.compare(original, fork).map_err(fail)?;
        let provenance = session.meta(fork).map(|meta| &meta.reply_provenance);
        let diverged_calls = diff
            .call_comparisons
            .iter()
            .filter(|call| call.status != CallCompareStatus::Same)
            .count();
        let comparisons: Vec<_> = diff
            .call_comparisons
            .into_iter()
            .map(|call| {
                let simulated = provenance.and_then(|replies| replies.get(call.call_index))
                    == Some(&ReplyProvenance::Simulated);
                summarize_call(call, simulated)
            })
            .collect();
        let generated_test_mr = if generate_test {
            let options = TestGenOptions {
                test_name: format!(
                    "{} run {entry_id} fork at call {host_call_index}",
                    entry.export
                ),
                max_calls: comparisons.len(),
                ..TestGenOptions::default()
            };
            match session.generate_test(fork, &options) {
                Ok(test) => Some(test.source),
                Err(ForkError::TestGen(TestGenError::TrapOutcome { .. })) => None,
                Err(error) => return Err(fail(error)),
            }
        } else {
            None
        };
        Ok(TimeTravelDiff {
            entry_id,
            plugin: entry.plugin.clone(),
            export: entry.export.clone(),
            fork_call_index: host_call_index,
            fork_extern: fork_call.extern_name.clone(),
            original_outcome: diff.outcome_a,
            forked_outcome: diff.outcome_b,
            outcome_changed: diff.outcome_changed,
            diverged_calls,
            comparisons,
            generated_test_mr,
        })
    }

    /// Generate a test block to append to the source version that produced this
    /// recording. Morrow requires a successful return and successful host replies.
    pub fn generate_regression_test(
        &self,
        entry_id: u64,
        test_name: &str,
    ) -> Result<String, String> {
        let (_, transcript) = self.recorded_transcript(entry_id)?;
        let program = self
            .replay()
            .recorded_program(entry_id)
            .ok_or_else(|| format!("run #{entry_id}: the recorded program is unavailable"))?;
        let options = TestGenOptions {
            test_name: test_name.to_owned(),
            max_calls: transcript.calls.len(),
            ..TestGenOptions::default()
        };
        test_from_transcript(program, &transcript, &options)
            .map(|test| test.source)
            .map_err(|error| format!("run #{entry_id}: {error}"))
    }
}

fn preview(mut text: String) -> String {
    if let Some((cut, _)) = text.char_indices().nth(160) {
        text.truncate(cut);
        text.push_str("...");
    }
    text
}

/// Neutral values for the editor ABI. A simulated write receives `false`.
fn default_reply(program: &Program, call: &PendingHostCall) -> Result<HostValue, String> {
    let name = &call.extern_name;
    let ret = program
        .externs
        .iter()
        .find(|ext| ext.qualified_name == *name)
        .map(|ext| &ext.sig.ret)
        .ok_or_else(|| format!("no declaration for `{name}`"))?;
    Ok(match ret {
        TypeRef::Bool => HostValue::Bool(false),
        TypeRef::Int => HostValue::Int(0),
        TypeRef::String => HostValue::String(String::new()),
        TypeRef::Option(_) => HostValue::Variant {
            type_name: "Option".to_owned(),
            variant_name: "None".to_owned(),
            fields: Vec::new(),
        },
        _ => {
            return Err(format!(
                "no simulated reply for `{name}` returning {}",
                ret.display_with(&program.types)
            ));
        }
    })
}

fn summarize_call(call: TimelineCallComparison, simulated: bool) -> ForkCallComparison {
    let mut detail = match call.status {
        CallCompareStatus::Same => String::from("Same arguments and reply"),
        CallCompareStatus::ArgumentChanged => String::from("Arguments changed"),
        CallCompareStatus::ReplyChanged => String::from("Reply changed"),
        CallCompareStatus::BothChanged => String::from("Arguments and reply changed"),
        CallCompareStatus::OnlyInA => String::from("Only in the original run"),
        CallCompareStatus::OnlyInB => String::from("Only in the fork"),
        CallCompareStatus::ExternChanged => format!(
            "{} → {}",
            call.extern_a.as_deref().unwrap_or_default(),
            call.extern_b.as_deref().unwrap_or_default()
        ),
    };
    for (label, diff) in [("arguments", call.arg_diff), ("reply", call.reply_diff)] {
        if let Some(diff) = diff {
            for change in diff.changes {
                let _ = write!(
                    detail,
                    " | {label} {}: {} → {}",
                    change.path_string(),
                    change.before_display,
                    change.after_display,
                );
            }
            if diff.truncated {
                detail.push_str(" | Further changes omitted");
            }
        }
    }
    if simulated {
        detail.push_str(" | Simulated default reply");
    }
    ForkCallComparison {
        index: call.call_index,
        extern_name: call.extern_b.or(call.extern_a).unwrap_or_default(),
        status: call.status.as_str().to_owned(),
        detail,
    }
}
