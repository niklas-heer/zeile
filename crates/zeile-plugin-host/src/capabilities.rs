//! Capability lockfile: which plugins the user approved, and with which `editor.*` externs.
//!
//! Capabilities come from `morrow::export_reaches`, so they reflect what the code can
//! actually call. A plugin runs only when its reachable externs are a subset of what the
//! lockfile approved; a source change that keeps within that set needs no new prompt.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeile_protocol::{BUILTIN_PLUGINS, CapabilitySummary, PLUGIN_EXPORTS, compile_builtin_plugin};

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
}

impl ApprovedPlugin {
    /// The approved externs as a summary.
    pub fn summary(&self) -> CapabilitySummary {
        CapabilitySummary::from_reaches(&self.externs)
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
        let Some(entry) = self.plugins.get(name) else {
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

    pub fn revoke(&mut self, name: &str) -> Option<ApprovedPlugin> {
        self.plugins.remove(name)
    }

    /// First-run seeding: approve each embedded first-party plugin
    /// ([`zeile_protocol::BUILTIN_PLUGINS`]: `outline`, `diagnostics`, `git_status`,
    /// `org_mode`, `vault_graph`, `agent_studio`, `projects`, `terminal_panel`, `wrapped`,
    /// `plugin_manager`) that has no lockfile entry yet, with exactly the externs its current
    /// source reaches. Returns the names that were seeded.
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
                let summary = CapabilitySummary::for_exports(&module.program, PLUGIN_EXPORTS);
                if self.approve_if_missing(name, &source_sha256(source), &summary) {
                    seeded.push((*name).to_owned());
                }
            }
        }
        seeded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
