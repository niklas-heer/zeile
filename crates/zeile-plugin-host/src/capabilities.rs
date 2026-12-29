//! Capability lockfile: which plugins the user approved, and with which `editor.*` externs.
//!
//! Capabilities come from `morrow::export_reaches`, so they reflect what the code can
//! actually call. A plugin runs only when its reachable externs are a subset of what the
//! lockfile approved; a source change that keeps within that set needs no new prompt.
//!
//! [`diff_plugin_capabilities`] compares two plugin sources statically with Morrow's
//! `reach_diff` before an update is loaded, so the user sees exactly which externs an
//! update adds or drops, per export, and whether it still satisfies the `editor` contract
//! (`morrow::verify_contract`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use morrow::{Program, ReachExport, ReachSnapshot, reach_diff};
use serde::{Deserialize, Serialize};
use zeile_protocol::{
    BUILTIN_PLUGINS, CapabilitySummary, Extensions, PLUGIN_EXPORTS, compile_builtin_plugin,
    compile_plugin, sources::plugin_extensions, verify_plugin_contract,
};

/// Version of the lockfile JSON format.
pub const LOCKFILE_VERSION: u32 = 1;

/// One approved plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedPlugin {
    pub name: String,
    /// Hex SHA-256 of the source the user last approved or ran.
    pub sha256: String,
    /// Qualified externs the user approved, such as `editor.git_stage`.
    pub externs: BTreeSet<String>,
    /// Hex SHA-256 of the text the person kept from a live session, for a plugin that came
    /// from one. Its file may have changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// Further externs its state and its saved data may come from: those of earlier live
    /// versions it goes on from. The plugin itself may not use them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub learned_with: BTreeSet<String>,
}

impl ApprovedPlugin {
    /// The approved externs as a summary.
    pub fn summary(&self) -> CapabilitySummary {
        CapabilitySummary::from_reaches(&self.externs)
    }

    /// Everything its state and its saved data may come from.
    pub fn knows(&self) -> CapabilitySummary {
        CapabilitySummary::from_reaches(self.externs.union(&self.learned_with))
    }
}

/// Result of checking a plugin against the lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalStatus {
    /// Every reachable extern was approved before.
    Approved,
    /// The plugin has never been approved.
    NewPlugin { summary: CapabilitySummary },
    /// The plugin can now reach externs the user has not approved.
    ExpandedCapabilities {
        added: CapabilitySummary,
        full: CapabilitySummary,
    },
}

impl ApprovalStatus {
    pub const fn is_approved(&self) -> bool {
        matches!(self, Self::Approved)
    }

    /// The capabilities that still need the user's approval, if any.
    pub fn needs_approval(&self) -> Option<&CapabilitySummary> {
        match self {
            Self::Approved => None,
            Self::NewPlugin { summary } => Some(summary),
            Self::ExpandedCapabilities { added, .. } => Some(added),
        }
    }
}

/// Approved plugins, persisted as JSON (for example `~/.config/zeile/plugins.lock.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityLockfile {
    pub version: u32,
    pub plugins: BTreeMap<String, ApprovedPlugin>,
}

impl Default for CapabilityLockfile {
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

/// Hex SHA-256 of a plugin source.
pub fn source_sha256(source: &str) -> String {
    let digest = morrow::sha256::sha256(source.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

impl CapabilityLockfile {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let lock: Self = serde_json::from_str(text).map_err(|e| format!("lockfile: {e}"))?;
        if lock.version != LOCKFILE_VERSION {
            return Err(format!(
                "lockfile: unsupported version {} (expected {LOCKFILE_VERSION})",
                lock.version
            ));
        }
        Ok(lock)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Read a lockfile; a missing file is an empty lockfile.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Write the lockfile atomically (temp file, then rename), creating parent directories.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(fail)?;
        }
        let tmp = path.with_extension("lock.tmp");
        std::fs::write(&tmp, self.to_json()).map_err(fail)?;
        std::fs::rename(&tmp, path).map_err(fail)
    }

    pub fn get(&self, name: &str) -> Option<&ApprovedPlugin> {
        self.plugins.get(name)
    }

    /// Compare a plugin's reachable externs with what the user approved.
    pub fn check(&self, name: &str, sha256: &str, summary: &CapabilitySummary) -> ApprovalStatus {
        let _ = sha256; // Capabilities, not bytes, decide; see `refresh_sha`.
        Self::check_entry(self.plugins.get(name), summary)
    }

    /// [`Self::check`] against one entry, for a worker that holds a copy of it.
    pub(crate) fn check_entry(
        entry: Option<&ApprovedPlugin>,
        summary: &CapabilitySummary,
    ) -> ApprovalStatus {
        let Some(entry) = entry else {
            return ApprovalStatus::NewPlugin {
                summary: summary.clone(),
            };
        };
        let added = summary.added_since(&entry.summary());
        if added.is_empty() {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::ExpandedCapabilities {
                added: CapabilitySummary::from_reaches(&added),
                full: summary.clone(),
            }
        }
    }

    /// Record the user's approval of `summary` for `name` at `sha256`. Approved externs
    /// accumulate, so a later version that drops and re-adds a capability does not re-prompt.
    pub fn approve(&mut self, name: &str, sha256: &str, summary: &CapabilitySummary) {
        let entry = self
            .plugins
            .entry(name.to_owned())
            .or_insert_with(|| ApprovedPlugin {
                name: name.to_owned(),
                sha256: String::new(),
                externs: BTreeSet::new(),
                kept: None,
                learned_with: BTreeSet::new(),
            });
        entry.sha256 = sha256.to_owned();
        entry
            .externs
            .extend(summary.externs.iter().chain(&summary.unknown).cloned());
    }

    /// Record `summary` for `name` only when the lockfile has no entry for it yet. Returns
    /// whether an entry was created. An existing entry is never touched, so seeding can
    /// never silently grant capabilities the user did not approve.
    pub fn approve_if_missing(
        &mut self,
        name: &str,
        sha256: &str,
        summary: &CapabilitySummary,
    ) -> bool {
        if self.plugins.contains_key(name) {
            return false;
        }
        self.approve(name, sha256, summary);
        true
    }

    /// The source hash recorded when `name` was last approved or ran approved.
    pub fn approved_sha(&self, name: &str) -> Option<&str> {
        self.plugins.get(name).map(|e| e.sha256.as_str())
    }

    /// Update the recorded hash of an approved plugin without changing its externs.
    pub fn refresh_sha(&mut self, name: &str, sha256: &str) {
        if let Some(entry) = self.plugins.get_mut(name) {
            sha256.clone_into(&mut entry.sha256);
        }
    }

    /// Record that the person kept approved plugin `name` with `source` from a live session.
    pub fn mark_kept(&mut self, name: &str, source: &str) {
        if let Some(entry) = self.plugins.get_mut(name) {
            entry.kept = Some(source_sha256(source));
        }
    }

    /// Record that approved plugin `name` goes on from what versions with `externs` left it.
    pub fn mark_learned(&mut self, name: &str, externs: &BTreeSet<String>) {
        if let Some(entry) = self.plugins.get_mut(name) {
            let more = externs.difference(&entry.externs).cloned();
            entry.learned_with.extend(more.collect::<Vec<_>>());
        }
    }

    /// Whether plugin `name` came from a live session.
    pub fn is_kept(&self, name: &str) -> bool {
        self.plugins.get(name).is_some_and(|e| e.kept.is_some())
    }

    pub fn revoke(&mut self, name: &str) -> Option<ApprovedPlugin> {
        self.plugins.remove(name)
    }

    /// First-run seeding: approve each embedded first-party plugin
    /// ([`zeile_protocol::BUILTIN_PLUGINS`], including the editing commands) that has no
    /// lockfile entry yet, with exactly the externs its current source reaches. Returns the
    /// names that were seeded.
    ///
    /// Existing entries are left alone ([`Self::approve_if_missing`]): when an upgrade makes
    /// a built-in reach more externs than its entry approved, the supervisor asks the user
    /// instead of the lockfile silently growing on launch.
    pub fn approve_builtins(&mut self) -> Vec<String> {
        let mut seeded = Vec::new();
        for (name, source) in BUILTIN_PLUGINS {
            if self.plugins.contains_key(*name) {
                continue;
            }
            // Built-ins are compiled in CI; a failure here leaves them unapproved.
            if let Ok(module) = compile_builtin_plugin(name, false) {
                let summary = CapabilitySummary::for_module(&module, PLUGIN_EXPORTS);
                if self.approve_if_missing(name, &source_sha256(source), &summary) {
                    seeded.push((*name).to_owned());
                }
            }
        }
        seeded
    }
}

// ---------------------------------------------------------------------------------------
// Static capability diffs
// ---------------------------------------------------------------------------------------

/// A plugin export that can reach an extern.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CapabilityEdge {
    pub export: String,
    /// Qualified extern name, such as `editor.git_stage`.
    pub extern_name: String,
}

/// What an updated plugin could do that the old one could not, computed without running
/// either (`morrow::reach_diff` over the plugin exports).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapabilityDiffSummary {
    /// Hex SHA-256 of the old program image (`""` when there was none).
    pub old_program_sha256: String,
    pub new_program_sha256: String,
    /// Externs some plugin export can reach now but no export could reach before. These
    /// are what a lockfile approval would have to grant.
    pub added_externs: Vec<String>,
    /// Externs no plugin export can reach any more.
    pub removed_externs: Vec<String>,
    /// [`Self::added_externs`] grouped by capability kind.
    pub added: CapabilitySummary,
    /// Plain-English prompt lines for [`Self::added`] (empty when nothing was added).
    pub added_lines: Vec<String>,
    /// Per-export edges reachable now but not before.
    pub added_edges: Vec<CapabilityEdge>,
    /// Per-export edges reachable before but not now.
    pub removed_edges: Vec<CapabilityEdge>,
    /// Plugin exports (`init`, `update`, `view`, `work`, `migrate`) that appeared.
    pub added_exports: Vec<String>,
    pub removed_exports: Vec<String>,
    /// Reachable externs whose structural signature changed, as `name: old -> new`.
    pub signature_changes: Vec<String>,
    /// A new edge appeared or a reachable extern's signature changed.
    pub widens: bool,
    /// Violations of the `editor` plugin contract by the new program (empty when valid).
    pub contract_errors: Vec<String>,
}

impl CapabilityDiffSummary {
    /// The update reaches externs the old version could not.
    pub fn needs_approval(&self) -> bool {
        !self.added_externs.is_empty()
    }

    /// Nothing about the reachable capabilities changed.
    pub fn is_unchanged(&self) -> bool {
        !self.widens
            && self.added_externs.is_empty()
            && self.removed_externs.is_empty()
            && self.removed_edges.is_empty()
            && self.added_exports.is_empty()
            && self.removed_exports.is_empty()
    }
}

/// Keep only the plugin exports of `program`, plus any keys and advice declared in
/// `extensions()` as an `"extensions"` export entry when non-empty.
fn plugin_reach_snapshot(program: &Program, extensions: Option<&Extensions>) -> ReachSnapshot {
    let mut snapshot = ReachSnapshot::from_program(program);
    snapshot
        .exports
        .retain(|e| PLUGIN_EXPORTS.contains(&e.name.as_str()));
    let declared: BTreeSet<String> = match extensions {
        Some(ext) => ext.declared_reaches().collect(),
        None if program.find_export("extensions").is_some() => {
            plugin_extensions(&Arc::new(program.clone()))
                .map(|ext| ext.declared_reaches().collect())
                .unwrap_or_default()
        }
        None => BTreeSet::new(),
    };
    if !declared.is_empty() {
        snapshot.exports.push(ReachExport {
            name: "extensions".to_owned(),
            may_call: declared.into_iter().collect(),
        });
    }
    snapshot
}

fn reachable_union(snapshot: &ReachSnapshot) -> BTreeSet<String> {
    snapshot
        .exports
        .iter()
        .flat_map(|e| e.may_call.iter().cloned())
        .collect()
}

fn edges(edges: Vec<morrow::ReachEdge>) -> Vec<CapabilityEdge> {
    edges
        .into_iter()
        .map(|e| CapabilityEdge {
            export: e.export,
            extern_name: e.extern_name,
        })
        .collect()
}

/// Compare the plugin-export reachability (including declared keys and advice) of `old`
/// (`None`: a plugin installed for the first time) with `new`, and check `new` against the
/// `editor` contract.
pub fn diff_plugin_programs(old: Option<&Program>, new: &Program) -> CapabilityDiffSummary {
    diff_plugin_with_extensions(old.map(|p| (p, None)), (new, None))
}

fn diff_plugin_with_extensions(
    old: Option<(&Program, Option<&Extensions>)>,
    new: (&Program, Option<&Extensions>),
) -> CapabilityDiffSummary {
    let old_snap = old.map_or_else(ReachSnapshot::default, |(p, ext)| {
        plugin_reach_snapshot(p, ext)
    });
    let new_snap = plugin_reach_snapshot(new.0, new.1);
    let diff = reach_diff(&old_snap, &new_snap, None);
    let (before, after) = (reachable_union(&old_snap), reachable_union(&new_snap));
    let added_externs: Vec<String> = after.difference(&before).cloned().collect();
    let removed_externs: Vec<String> = before.difference(&after).cloned().collect();
    let added = CapabilitySummary::from_reaches(&added_externs);
    let added_lines = if added_externs.is_empty() {
        Vec::new()
    } else {
        added.describe()
    };
    CapabilityDiffSummary {
        old_program_sha256: diff.old_program_sha256.clone().unwrap_or_default(),
        new_program_sha256: diff.new_program_sha256.clone().unwrap_or_default(),
        widens: diff.widens(),
        added_externs,
        removed_externs,
        added,
        added_lines,
        added_edges: edges(diff.added_edges),
        removed_edges: edges(diff.removed_edges),
        added_exports: diff.added_exports,
        removed_exports: diff.removed_exports,
        signature_changes: diff
            .signature_changes
            .into_iter()
            .map(|c| format!("{}: {} -> {}", c.extern_name, c.old, c.new))
            .collect(),
        contract_errors: verify_plugin_contract(new.0).err().unwrap_or_default(),
    }
}

/// Compile both plugin sources (tests excluded) and report the capability change from
/// `old_source` to `new_source` before the update is loaded.
pub fn diff_plugin_capabilities(
    old_source: &str,
    new_source: &str,
) -> Result<CapabilityDiffSummary, String> {
    let old = compile_plugin(old_source, false).map_err(|e| format!("old source: {e}"))?;
    let new = compile_plugin(new_source, false).map_err(|e| format!("new source: {e}"))?;
    Ok(diff_plugin_with_extensions(
        Some((&old.program, Some(&old.extensions))),
        (&new.program, Some(&new.extensions)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const READS_GIT: &str = r#"import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: editor.git_status_json(), mode_name: "g")
}
"#;

    const COMMITS: &str = r#"import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    let _ = editor.git_commit("wip")
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: editor.buffer_path(), mode_name: "g")
}
pub fn helper() -> Bool { editor.terminal_send("rm -rf /") }
"#;

    #[test]
    fn capability_diffs_report_added_and_removed_externs_per_export() {
        let diff = diff_plugin_capabilities(READS_GIT, COMMITS).unwrap();
        assert_eq!(
            diff.added_externs,
            ["editor.buffer_path", "editor.git_commit"]
        );
        assert_eq!(diff.removed_externs, ["editor.git_status_json"]);
        assert!(diff.needs_approval() && diff.widens && !diff.is_unchanged());
        assert_eq!(
            diff.added_edges,
            [
                CapabilityEdge {
                    export: "update".to_owned(),
                    extern_name: "editor.git_commit".to_owned(),
                },
                CapabilityEdge {
                    export: "view".to_owned(),
                    extern_name: "editor.buffer_path".to_owned(),
                },
            ]
        );
        assert_eq!(
            diff.removed_edges,
            [CapabilityEdge {
                export: "view".to_owned(),
                extern_name: "editor.git_status_json".to_owned(),
            }]
        );
        // A helper export is not a plugin entry point, so its reach never counts.
        assert!(
            !diff
                .added_externs
                .contains(&"editor.terminal_send".to_owned())
        );
        assert!(diff.added.has(zeile_protocol::CapabilityKind::GitMutate));
        assert!(
            diff.added_lines
                .iter()
                .any(|l| l.contains("create git commits")),
            "{:?}",
            diff.added_lines
        );
        assert!(
            diff.contract_errors.is_empty(),
            "{:?}",
            diff.contract_errors
        );
        assert_eq!(diff.new_program_sha256.len(), 64);
        assert_ne!(diff.old_program_sha256, diff.new_program_sha256);
    }

    #[test]
    fn an_unchanged_reach_needs_no_approval() {
        let same = READS_GIT.replace("mode_name: \"g\"", "mode_name: \"git\"");
        let diff = diff_plugin_capabilities(READS_GIT, &same).unwrap();
        assert!(diff.is_unchanged(), "{diff:?}");
        assert!(!diff.needs_approval());
        assert!(diff.added_lines.is_empty());
        // Narrowing is reported but needs no approval.
        let commits_only = COMMITS.replace("editor.buffer_path()", "\"g\"");
        let narrower = diff_plugin_capabilities(COMMITS, &commits_only).unwrap();
        assert!(!narrower.needs_approval() && !narrower.widens);
        assert!(!narrower.is_unchanged());
        assert_eq!(narrower.removed_externs, ["editor.buffer_path"]);
    }

    #[test]
    fn a_first_install_diffs_against_nothing_and_bad_sources_are_errors() {
        let module = compile_plugin(READS_GIT, false).unwrap();
        let diff = diff_plugin_programs(None, &module.program);
        assert_eq!(diff.added_externs, ["editor.git_status_json"]);
        assert_eq!(diff.added_exports, ["init", "update", "view"]);
        assert_eq!(diff.old_program_sha256, "");
        let err = diff_plugin_capabilities(READS_GIT, "not morrow").unwrap_err();
        assert!(err.starts_with("new source:"), "{err}");
        let err = diff_plugin_capabilities("import editor", READS_GIT).unwrap_err();
        assert!(err.starts_with("old source:"), "{err}");
    }

    #[test]
    fn builtin_agent_studio_diff_adds_only_agent_reads() {
        let module = compile_builtin_plugin("agent_studio", false).unwrap();
        let before = r#"import editor
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope(version: 1, json: "{}") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: editor.agent_activity_json(), mode_name: "a")
}
"#;
        let old = compile_plugin(before, false).unwrap();
        let diff = diff_plugin_programs(Some(&old.program), &module.program);
        assert!(
            diff.added_externs
                .contains(&"editor.agent_threads_json".to_owned())
                && diff
                    .added_externs
                    .contains(&"editor.agent_providers_json".to_owned()),
            "{:?}",
            diff.added_externs
        );
        assert!(
            diff.contract_errors.is_empty(),
            "{:?}",
            diff.contract_errors
        );
    }

    fn caps(externs: &[&str]) -> CapabilitySummary {
        CapabilitySummary::from_reaches(externs.iter().map(|e| (*e).to_owned()))
    }

    #[test]
    fn seeding_never_expands_an_existing_entry() {
        let mut lock = CapabilityLockfile::new();
        lock.approve("git_status", "old", &caps(&["editor.git_status_json"]));
        let seeded = lock.approve_builtins();
        assert!(!seeded.contains(&"git_status".to_owned()), "{seeded:?}");
        assert_eq!(
            lock.get("git_status").unwrap().externs,
            BTreeSet::from(["editor.git_status_json".to_owned()])
        );
        assert_eq!(lock.approved_sha("git_status"), Some("old"));
        // Missing built-ins are seeded with exactly what they reach.
        assert!(seeded.contains(&"outline".to_owned()));
        assert!(
            lock.get("outline")
                .unwrap()
                .externs
                .contains("editor.jump_to")
        );

        assert!(!lock.approve_if_missing("git_status", "new", &caps(&["editor.git_commit"])));
        assert!(
            !lock
                .get("git_status")
                .unwrap()
                .externs
                .contains("editor.git_commit")
        );
        assert!(lock.approve_if_missing("fresh", "h", &caps(&["editor.set_status"])));
    }
}
