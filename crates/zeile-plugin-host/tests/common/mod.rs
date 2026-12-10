#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use zeile_plugin_host::{CapabilityLockfile, HostSnapshot, PluginBrokerPolicy, PluginSupervisor};
use zeile_protocol::{
    AgentActivity, AgentEdit, AgentTask, DiagnosticInfo, DiagnosticSeverity, DirEntry,
    ForgeCheckInfo, ForgeCommentInfo, ForgeDetailInfo, ForgeListInfo, ForgeReviewInfo, GitDiff,
    GitFileStatus, GitStatusEntry, PluginRegistryEntry, ProjectInfo, StatAmount, StatsInfo,
    SymbolInfo, TerminalError, TerminalLine, TerminalSnapshot, json_payload,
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
    let entry = |name: &str, path: &str, is_dir: bool, git_status: &str| DirEntry {
        name: name.to_owned(),
        path: path.to_owned(),
        is_dir,
        git_status: git_status.to_owned(),
    };
    snap.dir_listings = BTreeMap::from([
        (
            String::new(),
            json_payload(&[
                entry("src", "src", true, ""),
                entry("notes.md", "notes.md", false, "untracked"),
                entry("Cargo.toml", "Cargo.toml", false, ""),
            ])
            .unwrap(),
        ),
        (
            "src".to_owned(),
            json_payload(&[entry("parser.rs", "src/parser.rs", false, "modified")]).unwrap(),
        ),
    ]);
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

/// Four open pull requests on GitHub, as a host builds them from `gh pr list`: #42 is
/// approved and green, #41 is mine with a failed check, #40 is a draft that waits for my
/// review, and nobody has touched #39.
pub fn forge_list() -> ForgeListInfo {
    let review = |number: i64, title: &str, author: &str, branch: &str| ForgeReviewInfo {
        number,
        title: title.to_owned(),
        author: author.to_owned(),
        state: "open".to_owned(),
        source_branch: branch.to_owned(),
        target_branch: "main".to_owned(),
        url: format!("https://github.com/acme/repo/pull/{number}"),
        updated: "2026-12-09T10:00:00Z".to_owned(),
        ..ForgeReviewInfo::default()
    };
    ForgeListInfo {
        forge: "github".to_owned(),
        review_noun: "Pull Request".to_owned(),
        cli_name: "gh".to_owned(),
        cli_available: true,
        authenticated: true,
        detail: String::new(),
        reviews: vec![
            ForgeReviewInfo {
                additions: 128,
                deletions: 34,
                review_decision: "approved".to_owned(),
                ci_status: "passing".to_owned(),
                ..review(42, "Add syntax-highlighted diffs", "alice", "feat/diffs")
            },
            ForgeReviewInfo {
                additions: 12,
                deletions: 3,
                review_decision: "approved".to_owned(),
                ci_status: "failing".to_owned(),
                mine: true,
                ..review(
                    41,
                    "Fix caret glide on wrapped lines",
                    "niklas",
                    "fix/caret",
                )
            },
            ForgeReviewInfo {
                additions: 310,
                deletions: 45,
                draft: true,
                ci_status: "pending".to_owned(),
                review_requested: true,
                ..review(40, "Rework the plugin inspector", "bob", "inspector")
            },
            review(39, "Document the forge externs", "carol", "docs/forge"),
        ],
    }
}

/// The loaded detail of #42 from [`forge_list`].
pub fn forge_detail() -> ForgeDetailInfo {
    let check = |name: &str, status: &str| ForgeCheckInfo {
        name: name.to_owned(),
        status: status.to_owned(),
        url: String::new(),
    };
    ForgeDetailInfo {
        summary: forge_list().reviews.remove(0),
        body: "## Why\n\nDiffs were plain text. This colors them with the theme.\n".to_owned(),
        checks: vec![
            check("test", "passing"),
            check("clippy", "passing"),
            check("docs", "skipped"),
        ],
        comments: vec![ForgeCommentInfo {
            author: "bob".to_owned(),
            body: "Nice.".to_owned(),
            path: "src/diff.rs".to_owned(),
            line: 41,
        }],
        file_count: 4,
    }
}

/// [`snapshot`] plus the reviews of [`forge_list`] and the loaded detail of #42.
pub fn forge_snapshot() -> HostSnapshot {
    let mut snap = snapshot();
    snap.forge_list_json = json_payload(&forge_list()).unwrap();
    snap.forge_details
        .insert(42, json_payload(&forge_detail()).unwrap());
    snap
}

/// [`snapshot`] plus workbench data for the terminal, projects, agent, stats, plugin
/// manager, and forge externs, serialized from the Rust ABI mirrors.
pub fn workbench_snapshot() -> HostSnapshot {
    let mut snap = forge_snapshot();
    snap.terminal_snapshot_json = json_payload(&TerminalSnapshot {
        cwd: "/work/repo".to_owned(),
        shell: "zsh".to_owned(),
        running: false,
        exit_code: Some(101),
        lines: [
            "   Compiling parser",
            "error[E0599]: no method `parse`",
            "  --> src/parser.rs:5:9",
        ]
        .map(|text| TerminalLine {
            text: text.to_owned(),
        })
        .to_vec(),
        detected_errors: vec![TerminalError {
            path: "src/parser.rs".to_owned(),
            line: 4,
            col: 8,
            text: "error[E0599]: no method `parse`".to_owned(),
        }],
    })
    .unwrap();
    snap.projects_json = json_payload(&[
        ProjectInfo {
            name: "repo".to_owned(),
            path: "/work/repo".to_owned(),
            branch: "main".to_owned(),
            dirty: true,
            active: true,
            source: "repot".to_owned(),
        },
        ProjectInfo {
            name: "hub".to_owned(),
            path: "/work/hub".to_owned(),
            branch: "main".to_owned(),
            dirty: false,
            active: false,
            source: "repot".to_owned(),
        },
    ])
    .unwrap();
    snap.agent_activity_json = json_payload(&AgentActivity {
        follow_enabled: false,
        active_task_id: "t-parse".to_owned(),
        tasks: vec![
            AgentTask {
                id: "t-parse".to_owned(),
                project: "repo".to_owned(),
                project_path: "/work/repo".to_owned(),
                title: "Teach the parser spans".to_owned(),
                agent: "claude".to_owned(),
                status: "running".to_owned(),
                active_file: "src/parser.rs".to_owned(),
                active_line: 4,
                recent_edits: vec![AgentEdit {
                    path: "src/parser.rs".to_owned(),
                    line: 1,
                    added: 12,
                    removed: 3,
                    summary: "Track spans".to_owned(),
                }],
                log: vec!["reading src/parser.rs".to_owned()],
            },
            AgentTask {
                id: "t-docs".to_owned(),
                project: "hub".to_owned(),
                project_path: "/work/hub".to_owned(),
                title: "Document sync".to_owned(),
                agent: "codex".to_owned(),
                status: "done".to_owned(),
                ..AgentTask::default()
            },
        ],
    })
    .unwrap();
    snap.stats = BTreeMap::from([(
        "week".to_owned(),
        json_payload(&StatsInfo {
            period: "week".to_owned(),
            minutes: 2535,
            lines: 18_400,
            saves: 310,
            streak_days: 12,
            daily_minutes: (0..14).map(|d| d * 10).collect(),
            languages: vec![StatAmount {
                name: "Rust".to_owned(),
                minutes: 2000,
            }],
            projects: vec![StatAmount {
                name: "repo".to_owned(),
                minutes: 2535,
            }],
            peak_hour: 10,
            favorite_theme: "dark".to_owned(),
            favorite_keymap: "helix".to_owned(),
            plugin_runs: 42,
        })
        .unwrap(),
    )]);
    snap.plugins_registry_json = json_payload(&[
        PluginRegistryEntry {
            name: "outline".to_owned(),
            kind: "plugin".to_owned(),
            version: "0.4.0".to_owned(),
            source: "builtin".to_owned(),
            builtin: true,
            enabled: true,
            ..PluginRegistryEntry::default()
        },
        PluginRegistryEntry {
            name: "todo_board".to_owned(),
            kind: "plugin".to_owned(),
            version: "1.0.0".to_owned(),
            author: "ada".to_owned(),
            source: "github:ada/todo_board".to_owned(),
            builtin: false,
            enabled: true,
            ..PluginRegistryEntry::default()
        },
    ])
    .unwrap();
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
