//! Git gutter diffs and `git` subprocess helpers.
//!
//! Every helper runs `git` with an explicit `current_dir(repo_root)`; paths
//! are relative to the repository top level with `/` separators, matching
//! `git status --porcelain` output. Every command runs with
//! `--literal-pathspecs`, so a file named `foo*.txt` or `:(glob)x` is only
//! ever that file, never a wildcard or pathspec magic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use similar::{DiffTag, TextDiff};

/// How a line differs from the Git base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GutterChange {
    Added,
    Modified,
    /// Lines were removed just before this line (or at the end of the file).
    Deleted,
}

/// One entry of `git status`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GitStatusItem {
    pub path: String,
    pub staged: bool,
    pub unstaged: bool,
    /// `modified`, `added`, `deleted`, `renamed`, `untracked`, or `conflicted`.
    pub status: String,
}

/// A unified diff for one file, split into lines.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitDiffOutput {
    pub path: String,
    /// True for index vs `HEAD` (`--cached`), false for working tree vs index.
    pub staged: bool,
    pub lines: Vec<String>,
}

/// Per-line gutter markers for `current_text` relative to `base_text`, keyed
/// by zero-based line in `current_text`.
#[must_use]
pub fn compute_gutter_diff(base_text: &str, current_text: &str) -> BTreeMap<usize, GutterChange> {
    let mut out = BTreeMap::new();
    let diff = TextDiff::from_lines(base_text, current_text);
    let current_lines = current_text.lines().count();
    let last_line = current_lines.saturating_sub(1);
    for op in diff.ops() {
        let (tag, _old, new) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => {}
            DiffTag::Insert => {
                for line in new {
                    out.insert(line, GutterChange::Added);
                }
            }
            DiffTag::Replace => {
                for line in new {
                    out.insert(line, GutterChange::Modified);
                }
            }
            DiffTag::Delete => {
                let line = new.start.min(last_line);
                out.entry(line).or_insert(GutterChange::Deleted);
            }
        }
    }
    out
}

fn run_git(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .arg("--literal-pathspecs")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        Err(if msg.is_empty() {
            format!("git {} failed with {}", args.join(" "), output.status)
        } else {
            msg.to_owned()
        })
    }
}

/// The repository top level containing `path`, if any.
#[must_use]
pub fn git_repo_root(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_dir() { path } else { path.parent()? };
    run_git(dir, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(|s| PathBuf::from(s.trim_end_matches(['\n', '\r'])))
}

/// The file's content at `HEAD`, or `None` when it is not tracked there.
#[must_use]
pub fn git_head_file(repo_root: &Path, rel_path: &str) -> Option<String> {
    run_git(repo_root, &["show", &format!("HEAD:{rel_path}")]).ok()
}

fn status_name(x: char, y: char) -> &'static str {
    if x == '?' && y == '?' {
        return "untracked";
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return "conflicted";
    }
    let code = if x == ' ' { y } else { x };
    match code {
        'R' => "renamed",
        'A' | 'C' => "added",
        'D' => "deleted",
        _ => "modified",
    }
}

/// `git status --porcelain=v1 -uall`, parsed.
pub fn git_status(repo_root: &Path) -> Result<Vec<GitStatusItem>, String> {
    let out = run_git(repo_root, &["status", "--porcelain=v1", "-uall", "-z"])?;
    let mut items = Vec::new();
    let mut fields = out.split('\0');
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let mut chars = entry.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        let path = entry[3..].to_owned();
        if matches!(x, 'R' | 'C') {
            // The original path follows as its own field.
            fields.next();
        }
        let untracked = x == '?';
        items.push(GitStatusItem {
            path,
            staged: !untracked && x != ' ' && x != '!',
            unstaged: untracked || (y != ' ' && y != '!'),
            status: status_name(x, y).to_owned(),
        });
    }
    Ok(items)
}

/// The unified diff of `rel_path`: working tree vs index, or index vs `HEAD`
/// when `staged`.
pub fn git_diff_file(
    repo_root: &Path,
    rel_path: &str,
    staged: bool,
) -> Result<GitDiffOutput, String> {
    let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", rel_path]);
    let out = run_git(repo_root, &args)?;
    Ok(GitDiffOutput {
        path: rel_path.to_owned(),
        staged,
        lines: out.lines().map(str::to_owned).collect(),
    })
}

/// Stages `rel_path` (including deletions).
pub fn git_stage(repo_root: &Path, rel_path: &str) -> Result<(), String> {
    run_git(repo_root, &["add", "--all", "--", rel_path]).map(drop)
}

/// Unstages `rel_path`, also before the first commit.
pub fn git_unstage(repo_root: &Path, rel_path: &str) -> Result<(), String> {
    match run_git(repo_root, &["restore", "--staged", "--", rel_path]) {
        Ok(_) => Ok(()),
        Err(first) => run_git(repo_root, &["rm", "--cached", "--quiet", "--", rel_path])
            .map(drop)
            .map_err(|_| first),
    }
}

/// Commits the index with `message` and returns the new `HEAD` hash.
pub fn git_commit(repo_root: &Path, message: &str) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("commit message is empty".to_owned());
    }
    run_git(repo_root, &["commit", "--quiet", "-m", message])?;
    Ok(run_git(repo_root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn gutter_diff_marks_changes() {
        let base = "a\nb\nc\nd\ne\n";
        let cur = "a\nB\nc\nnew\nd\n";
        let g = compute_gutter_diff(base, cur);
        assert_eq!(
            g.into_iter().collect::<Vec<_>>(),
            vec![
                (1, GutterChange::Modified),
                (3, GutterChange::Added),
                (4, GutterChange::Deleted),
            ]
        );
        assert!(compute_gutter_diff(base, base).is_empty());
        assert_eq!(
            compute_gutter_diff("a\nb\n", "b\n")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![(0, GutterChange::Deleted)]
        );
        assert_eq!(
            compute_gutter_diff("", "x\ny\n")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![(0, GutterChange::Added), (1, GutterChange::Added)]
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        run_git(dir, args).expect("git");
    }

    fn has_git() -> bool {
        Command::new("git").arg("--version").output().is_ok()
    }

    #[test]
    fn real_git_repository_flow() {
        if !has_git() {
            eprintln!("skipping: git not installed");
            return;
        }
        let dir = TempDir::new("git");
        let root = dir.path();
        git(root, &["init", "--quiet"]);
        git(root, &["config", "user.name", "Zeile Test"]);
        git(root, &["config", "user.email", "zeile@example.invalid"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        git(root, &["config", "core.hooksPath", "/dev/null"]);
        dir.write("src/lib.rs", "one\ntwo\nthree\n");
        dir.write("gone.txt", "bye\n");
        git(root, &["add", "--all"]);
        let first = git_commit(root, "initial").expect("commit");
        assert_eq!(first.len(), 40);
        assert_eq!(
            git_repo_root(&root.join("src")).map(|p| p.canonicalize().ok()),
            Some(root.canonicalize().ok())
        );

        assert_eq!(
            git_head_file(root, "src/lib.rs").as_deref(),
            Some("one\ntwo\nthree\n")
        );
        assert_eq!(git_head_file(root, "missing.rs"), None);
        assert!(git_status(root).expect("status").is_empty());

        dir.write("src/lib.rs", "one\nTWO\nthree\nfour\n");
        dir.write("new file.txt", "fresh\n");
        std::fs::remove_file(root.join("gone.txt")).expect("rm");

        let status = git_status(root).expect("status");
        let find = |p: &str| status.iter().find(|i| i.path == p).cloned().expect(p);
        assert_eq!(
            find("src/lib.rs"),
            GitStatusItem {
                path: "src/lib.rs".into(),
                staged: false,
                unstaged: true,
                status: "modified".into()
            }
        );
        assert_eq!(find("new file.txt").status, "untracked");
        assert!(find("new file.txt").unstaged && !find("new file.txt").staged);
        assert_eq!(find("gone.txt").status, "deleted");

        let head = git_head_file(root, "src/lib.rs").expect("head");
        let current = std::fs::read_to_string(root.join("src/lib.rs")).expect("read");
        assert_eq!(
            compute_gutter_diff(&head, &current)
                .into_iter()
                .collect::<Vec<_>>(),
            vec![(1, GutterChange::Modified), (3, GutterChange::Added)]
        );

        let diff = git_diff_file(root, "src/lib.rs", false).expect("diff");
        assert!(diff.lines.iter().any(|l| l == "-two"), "{:?}", diff.lines);
        assert!(diff.lines.iter().any(|l| l == "+TWO"));
        assert!(diff.lines.iter().any(|l| l == "+four"));
        assert!(
            git_diff_file(root, "src/lib.rs", true)
                .expect("diff")
                .lines
                .is_empty()
        );

        git_stage(root, "src/lib.rs").expect("stage");
        git_stage(root, "gone.txt").expect("stage deletion");
        let status = git_status(root).expect("status");
        let lib = status.iter().find(|i| i.path == "src/lib.rs").expect("lib");
        assert!(lib.staged && !lib.unstaged);
        assert!(
            status
                .iter()
                .any(|i| i.path == "gone.txt" && i.staged && i.status == "deleted")
        );
        assert!(
            git_diff_file(root, "src/lib.rs", true)
                .expect("diff")
                .lines
                .iter()
                .any(|l| l == "+four")
        );

        git_unstage(root, "gone.txt").expect("unstage");
        let status = git_status(root).expect("status");
        let gone = status.iter().find(|i| i.path == "gone.txt").expect("gone");
        assert!(!gone.staged && gone.unstaged);

        let second = git_commit(root, "update lib").expect("commit");
        assert_ne!(first, second);
        assert_eq!(
            git_head_file(root, "src/lib.rs").as_deref(),
            Some("one\nTWO\nthree\nfour\n")
        );
        let status = git_status(root).expect("status");
        assert!(!status.iter().any(|i| i.path == "src/lib.rs"));
        assert!(status.iter().any(|i| i.path == "gone.txt"));
        assert!(git_commit(root, "  ").is_err());

        git(root, &["mv", "src/lib.rs", "src/renamed.rs"]);
        let status = git_status(root).expect("status");
        assert!(
            status
                .iter()
                .any(|i| i.path == "src/renamed.rs" && i.status == "renamed" && i.staged)
        );
        assert!(!status.iter().any(|i| i.path == "src/lib.rs"));
    }

    #[test]
    fn pathspecs_are_literal() {
        if !has_git() {
            return;
        }
        let dir = TempDir::new("git-literal");
        let root = dir.path();
        git(root, &["init", "--quiet"]);
        git(root, &["config", "user.name", "Zeile Test"]);
        git(root, &["config", "user.email", "zeile@example.invalid"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        git(root, &["config", "core.hooksPath", "/dev/null"]);
        for f in [
            "foo*.txt",
            "foo1.txt",
            "a[1].txt",
            "a1.txt",
            ":(glob)b.txt",
            "b.txt",
        ] {
            dir.write(f, "x\n");
        }
        let staged = |root: &Path| -> Vec<String> {
            let mut v: Vec<String> = git_status(root)
                .expect("status")
                .into_iter()
                .filter(|i| i.staged)
                .map(|i| i.path)
                .collect();
            v.sort();
            v
        };
        git_stage(root, "foo*.txt").expect("stage");
        assert_eq!(staged(root), vec!["foo*.txt".to_owned()]);
        git_stage(root, "a[1].txt").expect("stage");
        git_stage(root, ":(glob)b.txt").expect("stage");
        assert_eq!(
            staged(root),
            vec![
                ":(glob)b.txt".to_owned(),
                "a[1].txt".to_owned(),
                "foo*.txt".to_owned()
            ]
        );
        git_unstage(root, "foo*.txt").expect("unstage");
        assert_eq!(
            staged(root),
            vec![":(glob)b.txt".to_owned(), "a[1].txt".to_owned()]
        );

        git(root, &["add", "--all"]);
        git_commit(root, "all").expect("commit");
        dir.write("foo*.txt", "changed\n");
        dir.write("foo1.txt", "changed too\n");
        let diff = git_diff_file(root, "foo*.txt", false).expect("diff");
        assert!(!diff.staged);
        assert!(
            diff.lines.iter().any(|l| l == "+changed"),
            "{:?}",
            diff.lines
        );
        assert!(
            !diff.lines.iter().any(|l| l.contains("foo1.txt")),
            "{:?}",
            diff.lines
        );
        git_stage(root, "foo*.txt").expect("stage");
        dir.write("foo*.txt", "changed again\n");
        let cached = git_diff_file(root, "foo*.txt", true).expect("diff");
        assert!(cached.staged);
        assert!(
            cached.lines.iter().any(|l| l == "+changed"),
            "{:?}",
            cached.lines
        );
        let unstaged = git_diff_file(root, "foo*.txt", false).expect("diff");
        assert!(unstaged.lines.iter().any(|l| l == "+changed again"));
        assert_eq!(staged(root), vec!["foo*.txt".to_owned()]);
    }

    #[test]
    fn unstage_before_first_commit() {
        if !has_git() {
            return;
        }
        let dir = TempDir::new("git-empty");
        git(dir.path(), &["init", "--quiet"]);
        dir.write("a.txt", "a\n");
        git_stage(dir.path(), "a.txt").expect("stage");
        assert!(git_status(dir.path()).expect("status")[0].staged);
        git_unstage(dir.path(), "a.txt").expect("unstage");
        assert_eq!(
            git_status(dir.path()).expect("status")[0].status,
            "untracked"
        );
        assert!(git_status(&std::env::temp_dir().join("zeile-definitely-not-a-repo-xyz")).is_err());
    }
}
