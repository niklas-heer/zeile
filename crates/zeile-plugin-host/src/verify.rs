//! Symbolic branch exploration and differential comparison of pure exports.

use std::sync::Arc;

use morrow::{
    CompareOptions, CompileOptions, DebugSidecar, ExploreOptions, InputDomain, Limits, Program,
    RenderOptions, SourceSet, VerificationStatus, compare_exports, compile_with_debug_sidecar,
    explore_export,
};
use serde::{Deserialize, Serialize};
use zeile_protocol::{ROOT_MODULE, ResolvedSource, compile_module};

use crate::runner::PluginLimits;
use crate::supervisor::PluginSupervisor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExploreSummary {
    pub plugin: String,
    pub export: String,
    /// Morrow's verification status. Inspect `trap_witness` independently of coverage.
    pub status: String,
    /// Number of branch edges (two per conditional).
    pub branches_total: usize,
    pub branches_covered: usize,
    pub branches_unreachable: usize,
    pub branches_uncovered: usize,
    pub trap_witness: Option<String>,
    pub summary_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareSummary {
    pub export: String,
    pub status: String,
    /// Agreement was established over the entire input domain.
    pub equivalent: bool,
    pub witness: Option<String>,
    pub summary_line: String,
}

impl PluginSupervisor {
    /// Explore a pure export of the currently loaded plugin.
    pub fn explore_plugin(&self, name: &str, export: &str) -> Result<ExploreSummary, String> {
        let plugin = self
            .plugin(name)
            .ok_or_else(|| format!("no plugin named `{name}`"))?;
        let module = plugin
            .module
            .as_ref()
            .ok_or_else(|| format!("plugin `{name}` has no compiled module"))?;
        explore(name, &module.sources, export, self.limits().total_limits)
    }
}

/// Explore a standalone source file with Zeile's editor interface available for imports.
pub fn explore_source(
    plugin_name: &str,
    source: &str,
    export: &str,
) -> Result<ExploreSummary, String> {
    explore_resolved(plugin_name, &ResolvedSource::bare(source), export)
}

/// Explore the same resolved program that the supervisor will load.
pub fn explore_resolved(
    plugin_name: &str,
    resolved: &ResolvedSource,
    export: &str,
) -> Result<ExploreSummary, String> {
    let sources = resolved.source_set().map_err(|error| error.to_string())?;
    explore(
        plugin_name,
        &sources,
        export,
        PluginLimits::default().total_limits,
    )
}

fn explore(
    plugin: &str,
    sources: &SourceSet,
    export: &str,
    limits: Limits,
) -> Result<ExploreSummary, String> {
    let (program, _, sidecar) = compile_debug(sources)?;
    // Morrow's coverage search stops as soon as every edge is covered. For a
    // zero-argument export, enumerate the single input even if it has no edges.
    let domain = zero_arg_domain(&program, export);
    let options = ExploreOptions {
        symbolic: true,
        exhaustive: domain.is_some(),
        domain,
        limits,
        ..ExploreOptions::default()
    };
    let report = explore_export(&program, Some(&sidecar), export, &options)
        .map_err(|error| format!("`{plugin}.{export}`: {error}"))?;
    let status = report.status.as_str().to_owned();
    let covered = report.reached_edges;
    let unreachable = report.proven_unreachable_edges;
    let total = report.total_edges;
    let uncovered = total.saturating_sub(covered + unreachable);
    let trap_witness = report.traps_found.first().map(|trap| {
        format!(
            "{export}({}) trapped with {}: {}",
            trap.args_display.join(", "),
            trap.kind,
            trap.message
        )
    });
    let mut summary_line = format!(
        "{export} ({status}) · {covered}/{total} edges covered, {unreachable} unreachable, {uncovered} uncovered, {} traps",
        report.traps_found.len()
    );
    if let Some(note) = report.note {
        summary_line.push_str(" · ");
        summary_line.push_str(&note);
    }
    Ok(ExploreSummary {
        plugin: plugin.to_owned(),
        export: report.export,
        status,
        branches_total: total,
        branches_covered: covered,
        branches_unreachable: unreachable,
        branches_uncovered: uncovered,
        trap_witness,
        summary_line,
    })
}

/// Compare two pure exports. Zero-argument exports have a single input tuple,
/// so Morrow can check their entire domain. Parameterized exports use bounded search.
pub fn compare_plugin_exports(
    old_source: &str,
    new_source: &str,
    export: &str,
) -> Result<CompareSummary, String> {
    let old = compile_module(old_source, false).map_err(|error| format!("old source: {error}"))?;
    let new = compile_module(new_source, false).map_err(|error| format!("new source: {error}"))?;
    let domain = zero_arg_domain(&old.program, export);
    let options = CompareOptions {
        domain,
        limits: PluginLimits::default().total_limits,
        ..CompareOptions::default()
    };
    let report = compare_exports(&old.program, &new.program, export, &options)
        .map_err(|error| format!("`{export}`: {error}"))?;
    let equivalent = matches!(
        report.status,
        VerificationStatus::ExhaustiveWithinDomain | VerificationStatus::Proven
    );
    let status = report.status.as_str().to_owned();
    let summary_line = match report.note {
        Some(note) => format!(
            "{export} ({status}, {} inputs checked) · {note}",
            report.cases_run
        ),
        None => format!("{export} ({status}, {} inputs checked)", report.cases_run),
    };
    let witness = report.witness.map(|witness| {
        format!(
            "{export}({}) · old {} · new {}",
            witness.args_display.join(", "),
            witness.old_outcome,
            witness.new_outcome
        )
    });
    Ok(CompareSummary {
        export: report.export,
        status,
        equivalent,
        witness,
        summary_line,
    })
}

fn zero_arg_domain(program: &Program, export: &str) -> Option<InputDomain> {
    program
        .find_export(export)
        .filter(|(_, function)| function.sig.params.is_empty())
        .map(|_| InputDomain::new(Vec::new()))
}

pub(crate) fn compile_debug(
    sources: &SourceSet,
) -> Result<(Arc<Program>, SourceSet, DebugSidecar), String> {
    compile_with_debug_sidecar(sources, ROOT_MODULE, &CompileOptions::default())
        .map_err(|error| error.render(RenderOptions::plain()))
}
