//! Multi-project discovery: `repot list --json`, recent roots, and the active root,
//! with Git branch and dirty state.
//!
//! Branches come from reading `.git/HEAD` directly, so listing many repositories starts
//! no processes. Only the active and recent projects get a `git status` call for the
//! dirty flag.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Most projects [`discover_projects`] returns.
pub const MAX_PROJECTS: usize = 100;

/// How long `repot list --json` may run before it is killed.
pub const REPOT_TIMEOUT: Duration = Duration::from_secs(3);

/// One known project.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    /// Directory name.
    pub name: String,
    /// Canonical absolute path.
    pub path: String,
    /// Branch name, a 7-character commit id when detached, or `""` outside Git.
    pub branch: String,
    /// Uncommitted changes. Only checked for active and recent projects; `false` for
    /// the rest.
    pub dirty: bool,
    /// The workspace currently open.
    pub active: bool,
    /// `"current"`, `"recent"`, or `"repot"`.
    pub source: String,
}

/// Discovers projects from `repot`, `recent_roots`, and `active_root`.
///
/// Duplicates (by canonical path) keep the strongest source: current, then recent,
/// then repot. The result lists the active project first, then recent ones, then the
/// rest, each group by name, and holds at most [`MAX_PROJECTS`].
#[must_use]
pub fn discover_projects(active_root: &Path, recent_roots: &[PathBuf]) -> Vec<ProjectInfo> {
    discover_projects_with(active_root, recent_roots, &repot_paths())
}

/// [`discover_projects`] with an explicit `repot` list, for tests and callers that
/// cache it.
#[must_use]
pub fn discover_projects_with(
    active_root: &Path,
    recent_roots: &[PathBuf],
    repot: &[PathBuf],
) -> Vec<ProjectInfo> {
    // Rank: 0 current, 1 recent, 2 repot.
    let mut by_path: HashMap<PathBuf, u8> = HashMap::new();
    let mut add = |path: &Path, rank: u8| {
        let key = normalize(path);
        let slot = by_path.entry(key).or_insert(rank);
        *slot = (*slot).min(rank);
    };
    add(active_root, 0);
    for p in recent_roots {
        add(p, 1);
    }
    for p in repot {
        add(p, 2);
    }

    let mut entries: Vec<(u8, String, PathBuf)> = by_path
        .into_iter()
        .filter(|(path, rank)| *rank == 0 || path.is_dir())
        .map(|(path, rank)| (rank, display_name(&path), path))
        .collect();
    entries.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            .then_with(|| a.2.cmp(&b.2))
    });
    entries.truncate(MAX_PROJECTS);

    entries
        .into_iter()
        .map(|(rank, name, path)| {
            let git_dir = find_git_dir(&path);
            let branch = git_dir.as_deref().map(read_branch).unwrap_or_default();
            let dirty = rank < 2 && git_dir.is_some() && is_dirty(&path);
            ProjectInfo {
                name,
                path: path.display().to_string(),
                branch,
                dirty,
                active: rank == 0,
                source: match rank {
                    0 => "current",
                    1 => "recent",
                    _ => "repot",
                }
                .to_owned(),
            }
        })
        .collect()
}

#[must_use]
pub fn projects_to_json(projects: &[ProjectInfo]) -> String {
    serde_json::to_string(projects).unwrap_or_else(|_| "[]".to_owned())
}

/// Paths from a `repot list --json` document: `[{"path": "..."}, ...]`. Entries without
/// a string `path` are skipped; invalid JSON yields an empty list.
#[must_use]
pub fn parse_repot_json(src: &str) -> Vec<PathBuf> {
    #[derive(Deserialize)]
    struct Entry {
        path: Option<String>,
    }
    serde_json::from_str::<Vec<serde_json::Value>>(src)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Entry>(v).ok()?.path)
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Runs `repot list --json`; empty when `repot` is missing, fails, or exceeds
/// [`REPOT_TIMEOUT`].
#[must_use]
pub fn repot_paths() -> Vec<PathBuf> {
    let Some(program) = crate::agent_providers::find_program("repot") else {
        return Vec::new();
    };
    let mut command = Command::new(program);
    if let Some(path) = crate::agent_providers::agent_path() {
        command.env("PATH", path);
    }
    let Ok(mut child) = command
        .args(["list", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    // Drain stdout on a thread so a large listing cannot block the child.
    let reader = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = out.read_to_string(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + REPOT_TIMEOUT;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    if ok {
        parse_repot_json(&out)
    } else {
        Vec::new()
    }
}

fn normalize(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map_or_else(|_| path.to_path_buf(), |d| d.join(path))
        }
    })
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The Git directory of `root`: `.git` itself, or the target of a `.git` file
/// (`gitdir: ...`, used by worktrees and submodules).
#[must_use]
pub fn find_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    if meta.is_file() && meta.len() < 4096 {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let target = text.trim().strip_prefix("gitdir:")?.trim();
        let target = Path::new(target);
        let dir = if target.is_absolute() {
            target.to_path_buf()
        } else {
            root.join(target)
        };
        return dir.is_dir().then_some(dir);
    }
    None
}

/// The branch named by `<git_dir>/HEAD`, or a short commit id when detached.
#[must_use]
pub fn read_branch(git_dir: &Path) -> String {
    let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return String::new();
    };
    parse_head(&head)
}

fn parse_head(head: &str) -> String {
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref:") {
        let r = r.trim();
        return r.strip_prefix("refs/heads/").unwrap_or(r).to_owned();
    }
    if head.len() >= 7 && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return head[..7].to_owned();
    }
    String::new()
}

fn is_dirty(root: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--ignore-submodules"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn repot_json_parsing_is_lenient() {
        let paths = parse_repot_json(
            r#"[{"path": "/a/one"}, {"name": "no-path"}, {"path": 3}, {"path": "/b/two", "x": 1}]"#,
        );
        assert_eq!(paths, [PathBuf::from("/a/one"), PathBuf::from("/b/two")]);
        assert!(parse_repot_json("not json").is_empty());
        assert!(parse_repot_json("{}").is_empty());
    }

    #[test]
    fn head_parsing() {
        assert_eq!(parse_head("ref: refs/heads/main\n"), "main");
        assert_eq!(parse_head("ref: refs/heads/feat/x"), "feat/x");
        assert_eq!(
            parse_head("0123456789abcdef0123456789abcdef01234567\n"),
            "0123456"
        );
        assert_eq!(parse_head("garbage"), "");
    }

    #[test]
    fn reads_branches_from_git_files_and_worktree_links() {
        let dir = TempDir::new("projects-head");
        dir.write("repo/.git/HEAD", "ref: refs/heads/trunk\n");
        dir.write("wt/.git", "gitdir: ../repo/.git\n");
        let git = find_git_dir(&dir.path().join("repo")).unwrap();
        assert_eq!(read_branch(&git), "trunk");
        let linked = find_git_dir(&dir.path().join("wt")).unwrap();
        assert_eq!(read_branch(&linked), "trunk");
        assert!(find_git_dir(dir.path()).is_none());
    }

    #[test]
    fn merges_dedupes_sorts_and_flags_sources() {
        let dir = TempDir::new("projects-merge");
        for name in ["zeta", "alpha", "beta", "current"] {
            dir.write(&format!("{name}/.git/HEAD"), "ref: refs/heads/main\n");
        }
        dir.write("plain/README.md", "no git");
        let p = |n: &str| dir.path().join(n);
        let repot = [p("zeta"), p("alpha"), p("beta"), p("current"), p("missing")];
        // A non-normalized duplicate of the recent project.
        let recent = [p("zeta"), dir.path().join("beta/../plain")];
        let list = discover_projects_with(&p("current"), &recent, &repot);
        let names: Vec<(&str, &str)> = list
            .iter()
            .map(|i| (i.name.as_str(), i.source.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("current", "current"),
                ("plain", "recent"),
                ("zeta", "recent"),
                ("alpha", "repot"),
                ("beta", "repot"),
            ]
        );
        assert!(list[0].active);
        assert!(list[1..].iter().all(|i| !i.active));
        assert_eq!(list[0].branch, "main");
        assert_eq!(list[1].branch, "", "not a git repository");
        assert!(!list[3].dirty, "repot-only projects are never checked");
        let json = projects_to_json(&list);
        let back: Vec<ProjectInfo> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, list);
    }

    #[test]
    fn caps_the_project_count() {
        let dir = TempDir::new("projects-cap");
        let repot: Vec<PathBuf> = (0..MAX_PROJECTS + 20)
            .map(|i| {
                let p = dir.path().join(format!("p{i:03}"));
                std::fs::create_dir_all(&p).unwrap();
                p
            })
            .collect();
        let list = discover_projects_with(&dir.path().join("p119"), &[], &repot);
        assert_eq!(list.len(), MAX_PROJECTS);
        assert_eq!(list[0].name, "p119", "the active project survives the cap");
    }

    #[test]
    fn dirty_state_comes_from_git_status() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = TempDir::new("projects-dirty");
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q", "-b", "dev"]);
        let clean = discover_projects_with(&root, &[], &[]);
        assert_eq!(clean[0].branch, "dev");
        assert!(!clean[0].dirty);
        std::fs::write(root.join("new.txt"), "x").unwrap();
        let dirty = discover_projects_with(&root, &[], &[]);
        assert!(dirty[0].dirty);
    }
}
