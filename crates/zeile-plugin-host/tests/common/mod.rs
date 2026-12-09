#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use zeile_plugin_host::{CapabilityLockfile, HostSnapshot, PluginBrokerPolicy, PluginSupervisor};
use zeile_protocol::{
    DiagnosticInfo, DiagnosticSeverity, GitDiff, GitFileStatus, GitStatusEntry, SymbolInfo,
    json_payload,
};

pub const BUFFER: &[&str] = &[
    "pub struct Parser {",
    "    // TODO: track spans",
    "}",
    "impl Parser {",
    "    pub fn parse(&self) {}",
    "}",
];

/// A pinned snapshot matching the stub host in `zeile-protocol/tests/host_boundary.rs`.
pub fn snapshot() -> HostSnapshot {
    let mut snap = HostSnapshot::from_lines(BUFFER.iter().copied());
    snap.buffer_id = 1;
    snap.buffer_kind = "code".to_owned();
    snap.buffer_path = "src/parser.rs".to_owned();
    snap.cursor_line = 4;
    snap.symbols_json = json_payload(&[
        SymbolInfo {
            name: "Parser".to_owned(),
            kind: "struct".to_owned(),
            line: 0,
            depth: 0,
        },
        SymbolInfo {
            name: "parse".to_owned(),
            kind: "fn".to_owned(),
            line: 4,
            depth: 1,
        },
    ])
    .unwrap();
    snap.diagnostics_json = json_payload(&[DiagnosticInfo {
        path: "src/parser.rs".to_owned(),
        line: 4,
        col: 8,
        severity: DiagnosticSeverity::Warning,
        message: "unused `self`".to_owned(),
        source: "rustc".to_owned(),
    }])
    .unwrap();
    snap.git_status_json = json_payload(&[
        GitStatusEntry {
            path: "src/parser.rs".to_owned(),
            staged: false,
            unstaged: true,
            status: GitFileStatus::Modified,
        },
        GitStatusEntry {
            path: "notes.md".to_owned(),
            staged: false,
            unstaged: false,
            status: GitFileStatus::Untracked,
        },
    ])
    .unwrap();
    snap.git_diffs = BTreeMap::from([(
        "src/parser.rs".to_owned(),
        json_payload(&GitDiff {
            path: "src/parser.rs".to_owned(),
            lines: vec![
                "@@ -1 +1 @@".to_owned(),
                "-old".to_owned(),
                "+new".to_owned(),
            ],
        })
        .unwrap(),
    )]);
    snap
}

pub fn supervisor() -> PluginSupervisor {
    PluginSupervisor::new(
        CapabilityLockfile::new(),
        PluginBrokerPolicy::for_workspace("/work/repo"),
    )
}

pub fn builtin_supervisor() -> PluginSupervisor {
    let mut lock = CapabilityLockfile::new();
    lock.approve_builtins();
    PluginSupervisor::new(lock, PluginBrokerPolicy::for_workspace("/work/repo"))
}

/// A fresh, empty directory under the system temp dir.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zeile-plugin-host-{}-{label}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
