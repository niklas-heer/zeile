//! Offline behavioral and permission impact of a candidate plugin reload.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use morrow::{
    CauseKind, ExecutionStatus, ImpactBaseline, ImpactChangeKind, ImpactGroup, ImpactOptions,
    ImpactReport, NamedTranscript, PermissionStatus, Program, RecordedOutcome, SourceSet,
    Transcript, analyze_impact, describe_group,
};
use serde::{Deserialize, Serialize};
use zeile_protocol::source_set;
use zeile_protocol::sources::plugin_extensions;

use crate::supervisor::PluginSupervisor;
use crate::verify::compile_debug;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactGroupSummary {
    pub summary: String,
    pub count: usize,
    pub change_kind: String,
    pub cause_kind: String,
    pub field_changes: Vec<String>,
    pub site: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginImpactSummary {
    pub plugin: String,
    pub transcripts_analyzed: usize,
    pub unchanged_runs: usize,
    /// Runs with an observed change, including runs that stopped at an unmatched call.
    pub changed_runs: usize,
    /// Candidate replays that completed with a trap. Can overlap with `changed_runs`.
    pub trapped_runs: usize,
    /// Static reachability delta: `unknown`, `unchanged`, `widened`, or `narrowed`.
    pub permission_status: String,
    /// Sorted, distinct extern names from added reachability edges.
    pub added_externs: Vec<String>,
    /// Sorted, distinct extern names from removed reachability edges.
    pub removed_externs: Vec<String>,
    pub groups: Vec<ImpactGroupSummary>,
}

impl PluginSupervisor {
    /// Analyze the candidate source against all the plugin's retained transcripts.
    pub fn analyze_reload_impact(
        &self,
        name: &str,
        new_source: &str,
    ) -> Result<PluginImpactSummary, String> {
        let builtin = self.plugin(name).is_some_and(|p| p.builtin);
        let sources = self
            .resolve_source(new_source, builtin)?
            .source_set()
            .map_err(|e| e.to_string())?;
        self.analyze_loaded_impact(name, &sources)
    }

    /// Analyze the exact compiled source waiting for reload approval, when present.
    pub fn analyze_pending_impact(
        &self,
        name: &str,
    ) -> Result<Option<PluginImpactSummary>, String> {
        self.pending_module(name)
            .map(|module| self.analyze_loaded_impact(name, &module.sources))
            .transpose()
    }

    fn analyze_loaded_impact(
        &self,
        name: &str,
        sources: &SourceSet,
    ) -> Result<PluginImpactSummary, String> {
        let plugin = self
            .plugin(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let old = plugin.module.as_ref().map(|module| module.program.as_ref());
        let mut current = Vec::new();
        let mut historical: BTreeMap<String, (&Program, Vec<NamedTranscript>)> = BTreeMap::new();
        for entry in self.replay().entries(name) {
            let transcript = Transcript::from_json(&entry.transcript_json)
                .map_err(|error| format!("run #{}: unreadable transcript: {error}", entry.id))?;
            let trace = NamedTranscript {
                name: format!("run #{}", entry.id),
                transcript,
            };
            // Morrow uses one baseline type table per analysis. A retained run with a
            // different table needs its own baseline to interpret record field names.
            match self.replay().recorded_program(entry.id) {
                Some(program) if old.is_none_or(|old| program.types != old.types) => {
                    let key = trace.transcript.program_sha256.clone();
                    let batch = historical
                        .entry(key)
                        .or_insert_with(|| (program, Vec::new()));
                    batch.1.push(trace);
                }
                _ => current.push(trace),
            }
        }
        let batches = historical.into_values();
        analyze_sources(name, sources, old, &current, batches)
    }
}

/// Compile and analyze a candidate against named transcripts and an optional baseline.
pub fn analyze_source_impact(
    plugin_name: &str,
    old_program: Option<&Program>,
    new_source: &str,
    transcripts: &[(&str, &Transcript)],
) -> Result<PluginImpactSummary, String> {
    let sources = source_set(new_source).map_err(|error| error.to_string())?;
    let traces: Vec<_> = transcripts
        .iter()
        .map(|&(name, transcript)| NamedTranscript {
            name: name.to_owned(),
            transcript: transcript.clone(),
        })
        .collect();
    analyze_sources(
        plugin_name,
        &sources,
        old_program,
        &traces,
        std::iter::empty(),
    )
}

fn analyze_sources<'a>(
    plugin: &str,
    sources: &SourceSet,
    old: Option<&Program>,
    traces: &[NamedTranscript],
    historical: impl Iterator<Item = (&'a Program, Vec<NamedTranscript>)>,
) -> Result<PluginImpactSummary, String> {
    let (candidate, sources, sidecar) = compile_debug(sources)?;
    let options = ImpactOptions {
        sources: Some(Arc::new(sources)),
        ..ImpactOptions::default()
    };
    let analyze = |baseline: ImpactBaseline<'_>, traces: &[NamedTranscript]| {
        analyze_impact(&candidate, Some(&sidecar), baseline, traces, &options)
    };
    let report = analyze(
        old.map_or(ImpactBaseline::None, ImpactBaseline::Program),
        traces,
    );
    let (permission_status, added_externs, removed_externs) =
        summarize_permissions(&report.permissions, old, &candidate);
    let mut result = PluginImpactSummary {
        plugin: plugin.to_owned(),
        transcripts_analyzed: 0,
        unchanged_runs: 0,
        changed_runs: 0,
        trapped_runs: 0,
        permission_status: permission_status.to_owned(),
        added_externs,
        removed_externs,
        groups: Vec::new(),
    };
    let mut groups = BTreeMap::new();
    add_report(&mut result, &mut groups, report, traces);
    for (program, traces) in historical {
        let report = analyze(ImpactBaseline::Program(program), &traces);
        add_report(&mut result, &mut groups, report, &traces);
    }
    result.groups = groups.into_values().collect();
    result.groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.summary.cmp(&b.summary))
    });
    Ok(result)
}

fn add_report(
    result: &mut PluginImpactSummary,
    groups: &mut BTreeMap<String, ImpactGroupSummary>,
    report: ImpactReport,
    traces: &[NamedTranscript],
) {
    result.transcripts_analyzed += report.summary.total;
    result.unchanged_runs += report.summary.unchanged;
    result.changed_runs += report.summary.changed;
    result.trapped_runs += report
        .executions
        .iter()
        .zip(traces)
        .filter(|(execution, trace)| {
            if matches!(
                execution.status,
                ExecutionStatus::Invalid | ExecutionStatus::Incomplete
            ) {
                return false;
            }
            let change = execution
                .groups
                .iter()
                .filter_map(|id| report.group(id))
                .find(|group| group.kind == ImpactChangeKind::TrapChanged);
            change.map_or_else(
                || matches!(trace.transcript.outcome, RecordedOutcome::Trap { .. }),
                |group| group.after_value.is_none(),
            )
        })
        .count();

    for group in report.groups {
        let summary = summarize_group(&group);
        groups
            .entry(group.fingerprint)
            .and_modify(|existing| {
                existing.count += summary.count;
                for change in &summary.field_changes {
                    if !existing.field_changes.contains(change) {
                        existing.field_changes.push(change.clone());
                    }
                }
            })
            .or_insert(summary);
    }
}

fn declared_reaches_of(program: &Program) -> BTreeSet<String> {
    if program.find_export("extensions").is_none() {
        return BTreeSet::new();
    }
    plugin_extensions(&Arc::new(program.clone()))
        .map(|ext| ext.declared_reaches().collect())
        .unwrap_or_default()
}

fn summarize_permissions(
    permissions: &PermissionStatus,
    old: Option<&Program>,
    candidate: &Program,
) -> (&'static str, Vec<String>, Vec<String>) {
    let PermissionStatus::Known(diff) = permissions else {
        return ("unknown", Vec::new(), Vec::new());
    };
    let mut added: BTreeSet<String> = diff
        .added_edges
        .iter()
        .map(|edge| edge.extern_name.clone())
        .collect();
    let mut removed: BTreeSet<String> = diff
        .removed_edges
        .iter()
        .map(|edge| edge.extern_name.clone())
        .collect();
    let old_declared = old.map(declared_reaches_of).unwrap_or_default();
    let new_declared = declared_reaches_of(candidate);
    added.extend(new_declared.difference(&old_declared).cloned());
    removed.extend(old_declared.difference(&new_declared).cloned());
    let widens = diff.widens() || !added.is_empty();
    let status = if widens {
        "widened"
    } else if removed.is_empty() {
        "unchanged"
    } else {
        "narrowed"
    };
    (
        status,
        added.into_iter().collect(),
        removed.into_iter().collect(),
    )
}

fn summarize_group(group: &ImpactGroup) -> ImpactGroupSummary {
    let (cause, constructor_site) = match &group.cause {
        Some(CauseKind::OmittedDefault {
            constructor_site, ..
        }) => ("omitted_default", constructor_site.as_ref()),
        None => ("unknown", None),
    };
    let path = if group.path.is_empty() {
        "value"
    } else {
        group.path_text.as_str()
    };
    let field_changes = match group.kind {
        ImpactChangeKind::HostArgumentChanged | ImpactChangeKind::OutcomeChanged => vec![format!(
            "{path}: {} → {}",
            group.before_display, group.after_display
        )],
        _ => Vec::new(),
    };
    let site = group
        .call_site
        .as_ref()
        .or(constructor_site)
        .map(|site| format!("{}:{}:{}", site.source, site.line, site.col));
    ImpactGroupSummary {
        summary: describe_group(group),
        count: group.affected_executions,
        change_kind: group.kind.as_str().to_owned(),
        cause_kind: cause.to_owned(),
        field_changes,
        site,
    }
}
