//! Git gutter diffs, `git` subprocess helpers, and the Git workbench backend.
//!
//! Every helper runs `git` with an explicit `current_dir(repo_root)`; paths
//! are relative to the repository top level with `/` separators, matching
//! `git status --porcelain` output. Every command runs with
//! `--literal-pathspecs`, so a file named `foo*.txt` or `:(glob)x` is only
//! ever that file, never a wildcard or pathspec magic.
//!
//! The workbench half (Magit/Lazygit style) adds a structured diff and hunk
//! parser ([`parse_unified_diff`], [`file_diff_parsed`]), a repository
//! snapshot ([`load_workbench_snapshot`]: status sections, branches, log,
//! stashes), and write operations down to single hunks ([`stage_hunk`],
//! [`unstage_hunk`], [`discard_hunk`]). Its hardening rules:
//!
//! - `git` runs with an argument vector only, never through a shell.
//! - `GIT_TERMINAL_PROMPT=0` on every invocation, and no editor can open.
//! - Every pathspec follows `--`; paths must be repository-relative and may
//!   not leave the repository or enter `.git`.
//! - Branch names and revisions may not start with `-`.
//! - Network commands are killed after [`GIT_NETWORK_TIMEOUT`].

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use similar::{DiffTag, TextDiff};
use zeile_core::LanguageId;

use crate::diff_highlight::{
    MAX_HIGHLIGHT_SOURCE_BYTES, compute_intraline_emphasis, highlight_with_engine,
    language_highlights, split_diff_sections,
};
use crate::proc;
use crate::syntax::{SyntaxEngine, SyntaxSpan};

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

/// A `git` command for `repo_root` with literal pathspecs, no terminal
/// prompts, and no optional locks.
fn git_command(repo_root: &Path) -> Command {
    let mut cmd = git_command_with_magic(repo_root);
    cmd.arg("--literal-pathspecs");
    cmd
}

/// Like [`git_command`] but keeps git's internal pathspec magic, for
/// commands that take no pathspec from us. `git stash push -u` needs it:
/// under `--literal-pathspecs` its internal `:/` clean never removes the
/// stashed untracked files.
fn git_command_with_magic(repo_root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn run_git(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_command(repo_root)
        .args(args)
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

/// `(index code, worktree code, path)` for each entry of
/// `git status --porcelain=v1 -z` output.
fn porcelain_entries(out: &str) -> Vec<(char, char, String)> {
    let mut entries = Vec::new();
    let mut fields = out.split('\0');
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let mut chars = entry.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        let Some(path) = entry.get(3..) else {
            continue;
        };
        if matches!(x, 'R' | 'C') {
            // The original path follows as its own field.
            fields.next();
        }
        entries.push((x, y, path.to_owned()));
    }
    entries
}

fn status_item(x: char, y: char, path: String) -> GitStatusItem {
    let untracked = x == '?';
    GitStatusItem {
        path,
        staged: !untracked && x != ' ' && x != '!',
        unstaged: untracked || (y != ' ' && y != '!'),
        status: status_name(x, y).to_owned(),
    }
}

/// `git status --porcelain=v1 -uall`, parsed.
pub fn git_status(repo_root: &Path) -> Result<Vec<GitStatusItem>, String> {
    let out = run_git(repo_root, &["status", "--porcelain=v1", "-uall", "-z"])?;
    Ok(porcelain_entries(&out)
        .into_iter()
        .map(|(x, y, path)| status_item(x, y, path))
        .collect())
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

// ----- workbench plumbing -----------------------------------------------------

/// How long a network command (`fetch`, `pull`, `push`) may run before it is
/// killed, so a stalled remote cannot wedge the workbench worker.
pub const GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(180);

const NOT_A_REPO: &str = "not a git repository";

/// Options for one workbench `git` run.
#[derive(Debug, Clone, Copy, Default)]
struct GitRun<'a> {
    /// Fed to the child's stdin; stdin is null otherwise.
    stdin: Option<&'a [u8]>,
    timeout: Option<Duration>,
    /// Exit codes besides 0 that mean success (`diff --no-index` exits 1
    /// when the files differ).
    ok_codes: &'a [i32],
    /// Run with `LC_ALL=C` because the output is parsed.
    c_locale: bool,
    /// Leave out `--literal-pathspecs`; only for commands given no
    /// pathspec (see [`git_command_with_magic`]).
    pathspec_magic: bool,
}

struct GitOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl GitOutput {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Everything git told the user (stdout, then stderr), trimmed.
    fn message(&self) -> String {
        let out = String::from_utf8_lossy(&self.stdout);
        let err = String::from_utf8_lossy(&self.stderr);
        [out.trim(), err.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn git_run(repo_root: &Path, args: &[&str], opts: GitRun<'_>) -> Result<GitOutput, String> {
    let mut cmd = if opts.pathspec_magic {
        git_command_with_magic(repo_root)
    } else {
        git_command(repo_root)
    };
    cmd.args(args)
        // Nothing the workbench runs may wait for an editor.
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no");
    if opts.c_locale {
        cmd.env("LC_ALL", "C");
    }
    let what = args.first().copied().unwrap_or_default();
    let out = proc::run(cmd, opts.stdin, opts.timeout).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            format!("git {what} {e}")
        } else {
            format!("failed to run git: {e}")
        }
    })?;
    let ok = out.status.success()
        || out
            .status
            .code()
            .is_some_and(|c| opts.ok_codes.contains(&c));
    let output = GitOutput {
        stdout: out.stdout,
        stderr: out.stderr,
    };
    if ok {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    // "nothing to commit" and friends arrive on stdout.
    Err(match (stderr.trim(), stdout.trim()) {
        ("", "") => format!("git {what} failed with {}", out.status),
        ("", msg) | (msg, _) => msg.to_owned(),
    })
}

/// A read-only command's stdout.
pub(crate) fn git_read(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    git_run(repo_root, args, GitRun::default()).map(|o| o.text())
}

/// A mutating command; returns what git reported.
fn git_write(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    git_run(repo_root, args, GitRun::default()).map(|o| o.message())
}

/// A `git stash` command. None of them gets a pathspec from us, so git's
/// own pathspec magic stays on (see [`git_command_with_magic`]).
fn git_stash(repo_root: &Path, args: &[&str]) -> Result<GitOutput, String> {
    debug_assert_eq!(args.first(), Some(&"stash"));
    git_run(
        repo_root,
        args,
        GitRun {
            pathspec_magic: true,
            ..GitRun::default()
        },
    )
}

pub(crate) fn git_network(repo_root: &Path, args: &[&str]) -> Result<String, String> {
    git_run(
        repo_root,
        args,
        GitRun {
            timeout: Some(GIT_NETWORK_TIMEOUT),
            ..GitRun::default()
        },
    )
    .map(|o| o.message())
}

/// Checks that `rel_path` names one repository-relative path: not empty,
/// not absolute, only normal components (no `.`, `..`, or trailing `/`), no
/// NUL, and never inside `.git`.
fn validate_rel_path(rel_path: &str) -> Result<(), String> {
    if rel_path.is_empty() {
        return Err("empty path".to_owned());
    }
    if rel_path.contains('\0') || rel_path.ends_with('/') || rel_path.ends_with('\\') {
        return Err(format!("invalid path {rel_path:?}"));
    }
    let mut parts = 0;
    for component in Path::new(rel_path).components() {
        match component {
            Component::Normal(name) => {
                if name.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err(format!("refusing to touch {rel_path:?} inside .git"));
                }
                parts += 1;
            }
            _ => {
                return Err(format!(
                    "path {rel_path:?} must be relative and stay inside the repository"
                ));
            }
        }
    }
    if parts == 0 {
        return Err(format!("invalid path {rel_path:?}"));
    }
    Ok(())
}

/// `repo_root/rel_path` after checking that it stays inside the canonical
/// repository root, also through symlinked directories.
fn resolve_inside_root(repo_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    validate_rel_path(rel_path)?;
    let root = repo_root
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", repo_root.display()))?;
    let full = root.join(rel_path);
    // The parent may be gone (a deleted directory): check the nearest
    // existing ancestor, since only existing directories can be symlinks.
    let mut probe = full
        .parent()
        .map_or_else(|| root.clone(), Path::to_path_buf);
    while !probe.exists() && probe.pop() {}
    let canon = probe
        .canonicalize()
        .map_err(|e| format!("cannot resolve {rel_path:?}: {e}"))?;
    if !canon.starts_with(&root) {
        return Err(format!("path {rel_path:?} leaves the repository"));
    }
    Ok(full)
}

/// Rejects names git could read as options, and whitespace or control
/// characters.
fn validate_ref_arg(kind: &str, name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("{kind} name is empty"));
    }
    if name.starts_with('-') {
        return Err(format!("{kind} name {name:?} must not start with '-'"));
    }
    if name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("invalid {kind} name {name:?}"));
    }
    Ok(())
}

/// A revision for [`commit_diff`]: a hash or a plain ref expression
/// (`main`, `HEAD~2`, `v1.0^`), never an option or a range.
fn validate_revision(rev: &str) -> Result<(), String> {
    validate_ref_arg("revision", rev)?;
    let allowed = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '.' | '_' | '/' | '-' | '~' | '^' | '@' | '{' | '}')
    };
    if rev.len() > 256 || !rev.chars().all(allowed) || rev.contains("..") {
        return Err(format!("invalid revision {rev:?}"));
    }
    Ok(())
}

fn has_head(repo_root: &Path) -> bool {
    git_read(repo_root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok()
}

fn ref_exists(repo_root: &Path, full_ref: &str) -> bool {
    git_read(repo_root, &["show-ref", "--verify", "--quiet", full_ref]).is_ok()
}

/// Whether `rel_path` is an untracked (possibly ignored) file.
fn is_untracked_path(repo_root: &Path, rel_path: &str) -> Result<bool, String> {
    let out = git_run(
        repo_root,
        &["ls-files", "--others", "-z", "--", rel_path],
        GitRun::default(),
    )?;
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .any(|p| p == rel_path.as_bytes()))
}

/// `text` on one line: line breaks become single spaces, ends trimmed.
fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn current_branch(repo_root: &Path) -> Option<String> {
    git_read(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

// ----- structured diffs ---------------------------------------------------------

/// What a line of a [`DiffHunk`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiffLineKind {
    /// Unchanged context.
    Context,
    Added,
    Removed,
    /// The `@@ … @@` hunk header, or a `\ No newline at end of file` marker.
    Header,
}

/// One line of a [`DiffHunk`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// 1-based line in the old file, for context and removed lines.
    pub old_line: Option<u32>,
    /// 1-based line in the new file, for context and added lines.
    pub new_line: Option<u32>,
    /// The line without its `+`/`-`/space prefix or line break. Header
    /// lines keep their full text.
    pub text: String,
    /// Syntax highlight spans; UTF-8 byte ranges relative to `text`, sorted
    /// and non-overlapping. Empty until a highlighter runs (see
    /// [`crate::diff_highlight`]) and always empty for header lines.
    #[serde(default)]
    pub spans: Vec<SyntaxSpan>,
    /// Changed words of a removed line paired with an added line (or the
    /// reverse): UTF-8 byte ranges relative to `text`, on char boundaries,
    /// sorted and disjoint. Empty for lines without a similar partner (see
    /// [`compute_intraline_emphasis`]).
    #[serde(default)]
    pub emphasis: Vec<Range<usize>>,
}

impl DiffLine {
    /// A line without highlight spans or emphasis.
    #[must_use]
    pub fn new(
        kind: DiffLineKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            old_line,
            new_line,
            text: text.into(),
            spans: Vec::new(),
            emphasis: Vec::new(),
        }
    }
}

/// One hunk of a file diff.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct DiffHunk {
    /// Position among the file's hunks, from 0.
    pub index: usize,
    /// The `@@ -a,b +c,d @@ context` line.
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// The header line first, then the body in order.
    pub lines: Vec<DiffLine>,
    /// A complete patch holding only this hunk: the `diff --git`, file-mode
    /// (new or deleted file only), `---`, and `+++` lines, then the hunk
    /// exactly as git printed it. Feed it to [`stage_hunk`],
    /// [`unstage_hunk`], or [`discard_hunk`]. Mode changes and the `index`
    /// line are left out, so applying a hunk changes only content.
    pub raw_patch: String,
}

impl DiffHunk {
    /// The number of added lines.
    #[must_use]
    pub fn added(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Added)
            .count()
    }

    /// The number of removed lines.
    #[must_use]
    pub fn removed(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Removed)
            .count()
    }
}

/// The parsed diff of one file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ParsedFileDiff {
    pub path: String,
    /// True for index vs `HEAD`, false for working tree vs index.
    pub staged: bool,
    /// A binary file (or text that is not UTF-8); it has no hunks.
    pub binary: bool,
    pub hunks: Vec<DiffHunk>,
}

/// `line` without its line break (`\n` or `\r\n`).
fn strip_eol(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn push_line(buf: &mut String, line: &str) {
    buf.push_str(line);
    if !line.ends_with('\n') {
        buf.push('\n');
    }
}

/// `(old_start, old_count, new_start, new_count)` of a `@@ -a,b +c,d @@`
/// header; an omitted count is 1.
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((old_start, old_count, new_start, new_count))
}

/// Parses the unified diff of one file (`git diff` output) into hunks with
/// line numbers and a self-contained `raw_patch` per hunk. Only the first
/// file of a multi-file diff is read. Hunk bodies are consumed by their
/// header counts, so content lines such as `--- x` are never mistaken for
/// headers. Blank lines inside a hunk count as context
/// (`diff.suppressBlankEmpty`).
#[must_use]
pub fn parse_unified_diff(path: &str, staged: bool, raw: &str) -> ParsedFileDiff {
    let mut out = ParsedFileDiff {
        path: path.to_owned(),
        staged,
        ..ParsedFileDiff::default()
    };
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let mut file_header = String::new();
    let mut seen_diff_git = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let bare = strip_eol(line);
        if bare.starts_with("@@ ") {
            break;
        }
        if bare.starts_with("diff --git ") {
            if seen_diff_git {
                return out;
            }
            seen_diff_git = true;
            push_line(&mut file_header, line);
        } else if bare.starts_with("Binary files ") || bare == "GIT binary patch" {
            out.binary = true;
        } else if bare.starts_with("new file mode ")
            || bare.starts_with("deleted file mode ")
            || bare.starts_with("--- ")
            || bare.starts_with("+++ ")
        {
            push_line(&mut file_header, line);
        }
        i += 1;
    }
    while i < lines.len() {
        let bare = strip_eol(lines[i]);
        if bare.starts_with("diff --git ") {
            break;
        }
        let Some((old_start, old_count, new_start, new_count)) = bare
            .starts_with("@@ ")
            .then(|| parse_hunk_header(bare))
            .flatten()
        else {
            i += 1;
            continue;
        };
        let mut hunk = DiffHunk {
            index: out.hunks.len(),
            header: bare.to_owned(),
            old_start,
            old_count,
            new_start,
            new_count,
            lines: vec![DiffLine::new(DiffLineKind::Header, None, None, bare)],
            raw_patch: String::new(),
        };
        let mut body = String::new();
        push_line(&mut body, lines[i]);
        i += 1;
        let (mut old_left, mut new_left) = (old_count, new_count);
        let (mut old_no, mut new_no) = (old_start, new_start);
        while i < lines.len() {
            let line = lines[i];
            let bare = strip_eol(line);
            if bare.starts_with('\\') {
                // `\ No newline at end of file` belongs to the line before.
                hunk.lines
                    .push(DiffLine::new(DiffLineKind::Header, None, None, bare));
                push_line(&mut body, line);
                i += 1;
                continue;
            }
            if old_left == 0 && new_left == 0 {
                break;
            }
            let (kind, text) = match bare.as_bytes().first() {
                Some(b'+') if new_left > 0 => (DiffLineKind::Added, &bare[1..]),
                Some(b'-') if old_left > 0 => (DiffLineKind::Removed, &bare[1..]),
                Some(b' ') if old_left > 0 && new_left > 0 => (DiffLineKind::Context, &bare[1..]),
                None if old_left > 0 && new_left > 0 => (DiffLineKind::Context, ""),
                // A line the counts do not allow: the hunk is malformed.
                _ => break,
            };
            let (old_line, new_line) = match kind {
                DiffLineKind::Added => {
                    new_left -= 1;
                    new_no += 1;
                    (None, Some(new_no - 1))
                }
                DiffLineKind::Removed => {
                    old_left -= 1;
                    old_no += 1;
                    (Some(old_no - 1), None)
                }
                _ => {
                    old_left -= 1;
                    new_left -= 1;
                    old_no += 1;
                    new_no += 1;
                    (Some(old_no - 1), Some(new_no - 1))
                }
            };
            hunk.lines
                .push(DiffLine::new(kind, old_line, new_line, text));
            push_line(&mut body, line);
            i += 1;
        }
        hunk.raw_patch = format!("{file_header}{body}");
        out.hunks.push(hunk);
    }
    out
}

const DIFF_ARGS: &[&str] = &[
    "diff",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--unified=3",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// The parsed diff of `rel_path`: working tree vs index, or index vs `HEAD`
/// when `staged`. An untracked file reads as one all-added hunk whose patch
/// creates the file, so [`stage_hunk`] adds it. Text that is not UTF-8
/// cannot round-trip through a patch string and reads as binary.
///
/// Every line carries syntax [`DiffLine::spans`] and changed-word
/// [`DiffLine::emphasis`]. Spans come from highlighting both whole files
/// once (`HEAD` and index blobs, the working tree file; each at most
/// [`MAX_HIGHLIGHT_SOURCE_BYTES`]), so multi-line strings and comments are
/// exact; hunks whose file text is unavailable or does not match fall back
/// to fragment highlighting (see [`crate::diff_highlight`]).
pub fn file_diff_parsed(
    repo_root: &Path,
    rel_path: &str,
    staged: bool,
) -> Result<ParsedFileDiff, String> {
    validate_rel_path(rel_path)?;
    let mut args = DIFF_ARGS.to_vec();
    if staged {
        args.push("--cached");
    }
    args.extend(["--", rel_path]);
    let mut raw = git_run(repo_root, &args, GitRun::default())?.stdout;
    let mut untracked = false;
    if raw.is_empty() && !staged && is_untracked_path(repo_root, rel_path)? {
        untracked = true;
        resolve_inside_root(repo_root, rel_path)?;
        let mut args: Vec<&str> = DIFF_ARGS
            .iter()
            .copied()
            .filter(|a| *a != "--no-renames")
            .collect();
        args.extend(["--no-index", "--", "/dev/null", rel_path]);
        raw = git_run(
            repo_root,
            &args,
            GitRun {
                ok_codes: &[1],
                ..GitRun::default()
            },
        )?
        .stdout;
    }
    let mut parsed = match String::from_utf8(raw) {
        Ok(text) => parse_unified_diff(rel_path, staged, &text),
        Err(_) => ParsedFileDiff {
            path: rel_path.to_owned(),
            staged,
            binary: true,
            hunks: Vec::new(),
        },
    };
    if !parsed.binary && !parsed.hunks.is_empty() {
        let (old, new) = if language_highlights(LanguageId::from_path(Path::new(rel_path))) {
            diff_sources(repo_root, rel_path, staged, untracked)
        } else {
            (None, None)
        };
        highlight_with_engine(
            &mut SyntaxEngine::new(),
            &mut parsed,
            old.as_deref(),
            new.as_deref(),
        );
        compute_intraline_emphasis(&mut parsed);
    }
    Ok(parsed)
}

/// The old and new full text of a [`file_diff_parsed`] diff, where available:
/// `HEAD` and index blobs for a staged diff, the index blob and the working
/// tree file otherwise.
fn diff_sources(
    repo_root: &Path,
    rel_path: &str,
    staged: bool,
    untracked: bool,
) -> (Option<String>, Option<String>) {
    // `:0:` names stage 0 explicitly, so a path such as `0:x` stays a path.
    let index = format!(":0:{rel_path}");
    if staged {
        let mut blobs = read_blob_texts(
            repo_root,
            &[format!("HEAD:{rel_path}"), index],
            MAX_HIGHLIGHT_SOURCE_BYTES,
        )
        .into_iter();
        let old = blobs.next().flatten();
        return (old, blobs.next().flatten());
    }
    let old = if untracked {
        None
    } else {
        read_blob_texts(repo_root, &[index], MAX_HIGHLIGHT_SOURCE_BYTES)
            .pop()
            .flatten()
    };
    (
        old,
        read_worktree_text(repo_root, rel_path, MAX_HIGHLIGHT_SOURCE_BYTES),
    )
}

/// The working tree text of `rel_path` when it is a regular UTF-8 file of at
/// most `max_bytes` without NUL bytes.
fn read_worktree_text(repo_root: &Path, rel_path: &str, max_bytes: usize) -> Option<String> {
    let path = resolve_inside_root(repo_root, rel_path).ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let text = String::from_utf8(std::fs::read(&path).ok()?).ok()?;
    (text.len() <= max_bytes && !text.contains('\0')).then_some(text)
}

fn is_object_name(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.chars().all(|c| c.is_ascii_hexdigit())
}

/// The text of each blob named by `specs` (`HEAD:path`, `:0:path`,
/// `<sha>^:path`), or `None` when it is missing, not a blob, larger than
/// `max_bytes`, not UTF-8, or contains NUL. Two `git cat-file` runs in
/// total: sizes first, then only the blobs within the limit. Specs reach git
/// on stdin, never as arguments.
pub(crate) fn read_blob_texts(
    repo_root: &Path,
    specs: &[String],
    max_bytes: usize,
) -> Vec<Option<String>> {
    let mut out = vec![None; specs.len()];
    let valid: Vec<usize> = (0..specs.len())
        .filter(|&i| !specs[i].is_empty() && !specs[i].contains(['\n', '\r', '\0']))
        .collect();
    if valid.is_empty() {
        return out;
    }
    let input: String = valid.iter().map(|&i| format!("{}\n", specs[i])).collect();
    let Ok(check) = git_run(
        repo_root,
        &[
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ],
        GitRun {
            stdin: Some(input.as_bytes()),
            ..GitRun::default()
        },
    ) else {
        return out;
    };
    let mut wanted: Vec<(usize, String)> = Vec::new();
    for (line, &slot) in check.text().lines().zip(&valid) {
        let mut parts = line.split(' ');
        if let (Some(name), Some("blob"), Some(size), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
            && is_object_name(name)
            && size.parse::<usize>().is_ok_and(|n| n <= max_bytes)
        {
            wanted.push((slot, name.to_owned()));
        }
    }
    if wanted.is_empty() {
        return out;
    }
    let input: String = wanted.iter().map(|(_, name)| format!("{name}\n")).collect();
    let Ok(batch) = git_run(
        repo_root,
        &["cat-file", "--batch"],
        GitRun {
            stdin: Some(input.as_bytes()),
            ..GitRun::default()
        },
    ) else {
        return out;
    };
    let data = batch.stdout;
    let mut pos = 0;
    for (slot, _) in &wanted {
        let Some(nl) = data[pos..].iter().position(|b| *b == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&data[pos..pos + nl]).into_owned();
        pos += nl + 1;
        let mut parts = header.split(' ');
        let (Some(_), Some(kind), Some(size)) = (parts.next(), parts.next(), parts.next()) else {
            // `<name> missing`: no content follows.
            continue;
        };
        let Ok(size) = size.parse::<usize>() else {
            break;
        };
        let Some(content) = data.get(pos..pos + size) else {
            break;
        };
        pos += size + 1;
        if kind == "blob" {
            out[*slot] = String::from_utf8(content.to_vec())
                .ok()
                .filter(|t| !t.contains('\0'));
        }
    }
    out
}

/// The full hash of the commit `rev` names. `rev` is a hash or a plain ref
/// expression; it may not start with `-` or name a range.
fn resolve_commit(repo_root: &Path, rev: &str) -> Result<String, String> {
    validate_revision(rev)?;
    let commit = format!("{rev}^{{commit}}");
    let sha = git_read(repo_root, &["rev-parse", "--verify", "--quiet", &commit])
        .map_err(|_| format!("unknown commit {rev:?}"))?;
    let sha = sha.trim();
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("unknown commit {rev:?}"));
    }
    Ok(sha.to_owned())
}

/// `git show` of one commit: the header, a diffstat, and the patch. `rev` is
/// a hash or a plain ref expression; it may not start with `-` or name a
/// range.
pub fn commit_diff(repo_root: &Path, rev: &str) -> Result<String, String> {
    let sha = resolve_commit(repo_root, rev)?;
    git_read(
        repo_root,
        &[
            "show",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--format=fuller",
            "--stat",
            "--patch",
            &sha,
            "--",
        ],
    )
}

/// The patch of one commit split into one [`ParsedFileDiff`] per file, with
/// syntax [`DiffLine::spans`] and changed-word [`DiffLine::emphasis`]. A
/// merge commit is shown against its first parent. Each file is highlighted
/// from its full old (`<rev>^:<path>`) and new (`<rev>:<path>`) blobs when
/// they are at most [`MAX_HIGHLIGHT_SOURCE_BYTES`], with per-hunk fragment
/// highlighting as the fallback (a root commit's files, oversized blobs).
/// `rev` follows the rules of [`commit_diff`].
pub fn commit_diff_parsed(repo_root: &Path, rev: &str) -> Result<Vec<ParsedFileDiff>, String> {
    let sha = resolve_commit(repo_root, rev)?;
    let raw = git_run(
        repo_root,
        &[
            "-c",
            "core.quotePath=false",
            "show",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--format=",
            "--patch",
            "-m",
            "--first-parent",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &sha,
            "--",
        ],
        GitRun::default(),
    )?
    .text();
    let sections: Vec<_> = split_diff_sections(&raw)
        .into_iter()
        .filter(|s| !s.combined)
        .collect();
    let mut parsed: Vec<ParsedFileDiff> = sections
        .iter()
        .map(|s| parse_unified_diff(&s.path(), false, &s.text))
        .collect();
    // One blob request for every highlightable file: (file, old side?) slots.
    let mut specs = Vec::new();
    let mut slots: Vec<(usize, bool)> = Vec::new();
    for (i, (section, diff)) in sections.iter().zip(&parsed).enumerate() {
        if diff.binary
            || diff.hunks.is_empty()
            || !language_highlights(LanguageId::from_path(Path::new(&diff.path)))
        {
            continue;
        }
        if let Some(old) = &section.old_path {
            specs.push(format!("{sha}^:{old}"));
            slots.push((i, true));
        }
        if let Some(new) = &section.new_path {
            specs.push(format!("{sha}:{new}"));
            slots.push((i, false));
        }
    }
    let blobs = read_blob_texts(repo_root, &specs, MAX_HIGHLIGHT_SOURCE_BYTES);
    let mut sources: Vec<(Option<String>, Option<String>)> = vec![(None, None); parsed.len()];
    for ((file, old_side), blob) in slots.into_iter().zip(blobs) {
        if old_side {
            sources[file].0 = blob;
        } else {
            sources[file].1 = blob;
        }
    }
    let mut engine = SyntaxEngine::new();
    for (diff, (old, new)) in parsed.iter_mut().zip(&sources) {
        highlight_with_engine(&mut engine, diff, old.as_deref(), new.as_deref());
        compute_intraline_emphasis(diff);
    }
    Ok(parsed)
}

// ----- workbench snapshot -------------------------------------------------------

/// The working tree state in Magit's sections. A file with staged and
/// unstaged changes appears in both `staged` and `unstaged`, each with that
/// side's status.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitStatus {
    /// Changes in the index; `status` is the index side.
    pub staged: Vec<GitStatusItem>,
    /// Tracked files with working tree changes; `status` is the worktree
    /// side.
    pub unstaged: Vec<GitStatusItem>,
    pub untracked: Vec<GitStatusItem>,
    /// Unmerged paths.
    pub conflicted: Vec<GitStatusItem>,
}

/// The status name of one side (`X` or `Y`) of a porcelain entry.
fn side_status(code: char) -> &'static str {
    match code {
        'A' | 'C' => "added",
        'D' => "deleted",
        'R' => "renamed",
        _ => "modified",
    }
}

impl GitStatus {
    fn from_entries(entries: Vec<(char, char, String)>) -> Self {
        let mut status = Self::default();
        for (x, y, path) in entries {
            if x == '!' {
                continue;
            }
            let name = status_name(x, y);
            if name == "untracked" || name == "conflicted" {
                let item = status_item(x, y, path);
                if name == "untracked" {
                    status.untracked.push(item);
                } else {
                    status.conflicted.push(item);
                }
                continue;
            }
            if x != ' ' {
                status.staged.push(GitStatusItem {
                    path: path.clone(),
                    staged: true,
                    unstaged: y != ' ',
                    status: side_status(x).to_owned(),
                });
            }
            if y != ' ' {
                status.unstaged.push(GitStatusItem {
                    path,
                    staged: x != ' ',
                    unstaged: true,
                    status: side_status(y).to_owned(),
                });
            }
        }
        status
    }

    /// True when nothing is staged, changed, untracked, or conflicted.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty()
            && self.unstaged.is_empty()
            && self.untracked.is_empty()
            && self.conflicted.is_empty()
    }
}

/// `git status`, grouped into [`GitStatus`] sections.
pub fn git_workbench_status(repo_root: &Path) -> Result<GitStatus, String> {
    let out = run_git(repo_root, &["status", "--porcelain=v1", "-uall", "-z"])?;
    Ok(GitStatus::from_entries(porcelain_entries(&out)))
}

/// A local or remote-tracking branch.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitBranch {
    /// `main`, `feature/x`, or `origin/main` for remote-tracking branches.
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    /// The upstream, such as `origin/main`, for local branches.
    pub upstream: Option<String>,
    /// Commits ahead of the upstream.
    pub ahead: u32,
    /// Commits behind the upstream.
    pub behind: u32,
    /// The subject of the branch's tip commit.
    pub subject: String,
}

/// One commit of [`git_log`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitLogEntry {
    pub sha: String,
    pub short_sha: String,
    /// The `git log --graph` lane art left of this commit (`*`, `| *`).
    /// Connector-only graph rows between commits are left out.
    pub graph: String,
    pub author: String,
    /// `2 hours ago`, in the user's locale.
    pub relative_time: String,
    /// Decorations: `HEAD -> main`, `origin/main`, `tag: v1.0`.
    pub refs: Vec<String>,
    pub subject: String,
}

/// One stash entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitStash {
    /// Position in `git stash list`, from 0.
    pub index: usize,
    /// `stash@{N}`.
    pub selector: String,
    /// The branch the stash was made on, when recorded.
    pub branch: String,
    pub message: String,
}

/// Everything the workbench shows, loaded at once.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GitWorkbenchSnapshot {
    /// The repository top level.
    pub root: PathBuf,
    /// The current branch, or `(HEAD detached at abc1234)`.
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Empty before the first commit.
    pub head_short: String,
    pub head_subject: String,
    pub status: GitStatus,
    /// The current branch first, then local branches, then remote-tracking
    /// ones; each group by most recent commit.
    pub branches: Vec<GitBranch>,
    pub log: Vec<GitLogEntry>,
    pub stashes: Vec<GitStash>,
}

/// `ahead N, behind M` (any part optional) as `(N, M)`.
fn parse_track(track: &str) -> (u32, u32) {
    let (mut ahead, mut behind) = (0, 0);
    for part in track.split(',').map(str::trim) {
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

/// Local and remote-tracking branches with upstream and ahead/behind counts.
pub fn list_branches(repo_root: &Path) -> Result<Vec<GitBranch>, String> {
    let out = git_run(
        repo_root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(HEAD)%00%(refname)%00%(refname:lstrip=2)%00%(upstream:lstrip=2)%00%(upstream:track,nobracket)%00%(contents:subject)%1e",
            "refs/heads",
            "refs/remotes",
        ],
        GitRun {
            c_locale: true,
            ..GitRun::default()
        },
    )?
    .text();
    let mut branches: Vec<GitBranch> = out
        .split('\u{1e}')
        .filter_map(|record| {
            let fields: Vec<&str> = record.trim_start_matches('\n').split('\0').collect();
            let [head, refname, name, upstream, track, subject] = fields.as_slice() else {
                return None;
            };
            let is_remote = refname.starts_with("refs/remotes/");
            if is_remote && refname.ends_with("/HEAD") {
                return None;
            }
            let (ahead, behind) = parse_track(track);
            Some(GitBranch {
                name: (*name).to_owned(),
                is_current: *head == "*",
                is_remote,
                upstream: (!upstream.is_empty()).then(|| (*upstream).to_owned()),
                ahead,
                behind,
                subject: subject.trim_end().to_owned(),
            })
        })
        .collect();
    branches.sort_by_key(|b| (!b.is_current, b.is_remote));
    Ok(branches)
}

/// The newest `limit` commits of `HEAD` with `--graph` lane art. Empty
/// before the first commit.
pub fn git_log(repo_root: &Path, limit: usize) -> Result<Vec<GitLogEntry>, String> {
    if limit == 0 || !has_head(repo_root) {
        return Ok(Vec::new());
    }
    let max = format!("--max-count={limit}");
    let out = git_read(
        repo_root,
        &[
            "log",
            "--graph",
            "--no-color",
            "--no-show-signature",
            &max,
            "--format=%x1e%H%x1f%h%x1f%an%x1f%ar%x1f%D%x1f%s",
            "HEAD",
            "--",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let (graph, rest) = line.split_once('\u{1e}')?;
            let fields: Vec<&str> = rest.splitn(6, '\u{1f}').collect();
            let [sha, short_sha, author, relative_time, refs, subject] = fields.as_slice() else {
                return None;
            };
            Some(GitLogEntry {
                sha: (*sha).to_owned(),
                short_sha: (*short_sha).to_owned(),
                graph: graph.trim_end().to_owned(),
                author: (*author).to_owned(),
                relative_time: (*relative_time).to_owned(),
                refs: refs
                    .split(", ")
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned)
                    .collect(),
                subject: (*subject).to_owned(),
            })
        })
        .collect())
}

/// `git stash list`, newest first.
pub fn list_stashes(repo_root: &Path) -> Result<Vec<GitStash>, String> {
    let out = git_stash(repo_root, &["stash", "list", "--format=%gs"])?.text();
    Ok(out
        .lines()
        .enumerate()
        .map(|(index, subject)| {
            // `On main: message` or `WIP on main: abc1234 subject`.
            let parsed = subject
                .strip_prefix("WIP on ")
                .or_else(|| subject.strip_prefix("On "))
                .and_then(|rest| rest.split_once(": "));
            let (branch, message) = parsed.unwrap_or(("", subject));
            GitStash {
                index,
                selector: format!("stash@{{{index}}}"),
                branch: branch.to_owned(),
                message: message.to_owned(),
            }
        })
        .collect())
}

/// Loads the whole workbench: status sections, branch and upstream state,
/// the newest `log_limit` commits, branches, and stashes. `root` may be any
/// path inside the repository.
pub fn load_workbench_snapshot(
    root: &Path,
    log_limit: usize,
) -> Result<GitWorkbenchSnapshot, String> {
    let top = git_repo_root(root).ok_or_else(|| NOT_A_REPO.to_owned())?;
    let status = git_workbench_status(&top)?;
    let (head_short, head_subject) = if has_head(&top) {
        let out = git_read(
            &top,
            &[
                "log",
                "-1",
                "--no-show-signature",
                "--format=%h%x1f%s",
                "HEAD",
                "--",
            ],
        )?;
        let line = out.trim_end_matches(['\n', '\r']);
        let (short, subject) = line.split_once('\u{1f}').unwrap_or((line, ""));
        (short.to_owned(), subject.to_owned())
    } else {
        (String::new(), String::new())
    };
    let branch = current_branch(&top).unwrap_or_else(|| format!("(HEAD detached at {head_short})"));
    let branches = list_branches(&top).unwrap_or_default();
    let current = branches.iter().find(|b| b.is_current && !b.is_remote);
    let upstream = current.and_then(|b| b.upstream.clone());
    let (ahead, behind) = current.map_or((0, 0), |b| (b.ahead, b.behind));
    let log = git_log(&top, log_limit)?;
    let stashes = list_stashes(&top).unwrap_or_default();
    Ok(GitWorkbenchSnapshot {
        root: top,
        branch,
        upstream,
        ahead,
        behind,
        head_short,
        head_subject,
        status,
        branches,
        log,
        stashes,
    })
}

// ----- workbench writes ---------------------------------------------------------

/// Pipes `raw_patch` (from [`DiffHunk::raw_patch`]) into `git apply`.
fn apply_patch(repo_root: &Path, raw_patch: &str, mode: &[&str]) -> Result<(), String> {
    if raw_patch.contains('\0') {
        return Err("patch contains a NUL byte".to_owned());
    }
    if !raw_patch.lines().any(|l| l.starts_with("@@ ")) {
        return Err("patch has no hunk".to_owned());
    }
    if !raw_patch.lines().any(|l| l.starts_with("+++ ")) {
        return Err("patch has no file header".to_owned());
    }
    let mut patch = raw_patch.to_owned();
    if !patch.ends_with('\n') {
        patch.push('\n');
    }
    let mut args = vec!["apply"];
    args.extend(mode);
    args.extend(["--unidiff-zero", "--whitespace=nowarn", "-"]);
    git_run(
        repo_root,
        &args,
        GitRun {
            stdin: Some(patch.as_bytes()),
            ..GitRun::default()
        },
    )
    .map(drop)
}

/// Stages one hunk of an unstaged diff (`git apply --cached`).
pub fn stage_hunk(repo_root: &Path, raw_patch: &str) -> Result<(), String> {
    apply_patch(repo_root, raw_patch, &["--cached"])
}

/// Unstages one hunk of a staged diff (`git apply --cached -R`).
pub fn unstage_hunk(repo_root: &Path, raw_patch: &str) -> Result<(), String> {
    apply_patch(repo_root, raw_patch, &["--cached", "-R"])
}

/// Reverts one hunk of an unstaged diff in the working tree
/// (`git apply -R`).
pub fn discard_hunk(repo_root: &Path, raw_patch: &str) -> Result<(), String> {
    apply_patch(repo_root, raw_patch, &["-R"])
}

/// Stages every change, including untracked files and deletions
/// (`git add -A`).
pub fn stage_all(repo_root: &Path) -> Result<(), String> {
    git_write(repo_root, &["add", "--all"]).map(drop)
}

/// Unstages everything (`git reset HEAD --`); before the first commit, the
/// index is emptied instead.
pub fn unstage_all(repo_root: &Path) -> Result<(), String> {
    if has_head(repo_root) {
        git_write(repo_root, &["reset", "--quiet", "HEAD", "--"]).map(drop)
    } else {
        git_write(repo_root, &["read-tree", "--empty"]).map(drop)
    }
}

/// Throws away the working tree changes of one file. A tracked file is
/// restored from the index (`git checkout -- <path>`); an untracked file is
/// deleted after checking that git lists it as untracked and that it lies
/// inside the repository. Directories are refused.
pub fn discard_file(repo_root: &Path, rel_path: &str, is_untracked: bool) -> Result<(), String> {
    let full = resolve_inside_root(repo_root, rel_path)?;
    let meta = std::fs::symlink_metadata(&full);
    if meta.as_ref().is_ok_and(std::fs::Metadata::is_dir) {
        return Err(format!("{rel_path} is a directory"));
    }
    if is_untracked {
        if !is_untracked_path(repo_root, rel_path)? {
            return Err(format!("{rel_path} is not an untracked file"));
        }
        std::fs::remove_file(&full).map_err(|e| format!("cannot remove {rel_path}: {e}"))
    } else {
        git_write(repo_root, &["checkout", "--", rel_path]).map(drop)
    }
}

/// Commits the index with `subject` and an optional `body`, or amends
/// `HEAD`. An amend with an empty subject keeps the old message. Returns
/// the new `HEAD` hash. Hooks run as usual.
pub fn commit_with_options(
    repo_root: &Path,
    subject: &str,
    body: &str,
    amend: bool,
) -> Result<String, String> {
    let subject = one_line(subject);
    let body = body.trim_matches(['\n', '\r']).trim_end();
    if subject.is_empty() {
        if !amend {
            return Err("commit message is empty".to_owned());
        }
        if !body.trim().is_empty() {
            return Err("commit subject is empty".to_owned());
        }
        git_write(repo_root, &["commit", "--quiet", "--amend", "--no-edit"])?;
    } else {
        let mut message = subject;
        if !body.trim().is_empty() {
            message.push_str("\n\n");
            message.push_str(body);
        }
        message.push('\n');
        let mut args = vec!["commit", "--quiet", "--file=-"];
        if amend {
            args.push("--amend");
        }
        git_run(
            repo_root,
            &args,
            GitRun {
                stdin: Some(message.as_bytes()),
                ..GitRun::default()
            },
        )?;
    }
    Ok(git_read(repo_root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned())
}

/// Switches to branch `name` (`git switch`). A remote-tracking name such as
/// `origin/feature` switches to the local branch of the same name, creating
/// it to track the remote one when needed.
pub fn checkout_branch(repo_root: &Path, name: &str) -> Result<String, String> {
    validate_ref_arg("branch", name)?;
    if !ref_exists(repo_root, &format!("refs/heads/{name}"))
        && ref_exists(repo_root, &format!("refs/remotes/{name}"))
    {
        let local = name.split_once('/').map_or(name, |(_, b)| b);
        validate_ref_arg("branch", local)?;
        if ref_exists(repo_root, &format!("refs/heads/{local}")) {
            return git_write(repo_root, &["switch", local]);
        }
        return git_write(repo_root, &["switch", "--track", name]);
    }
    git_write(repo_root, &["switch", name])
}

/// Creates branch `name` at `HEAD` and switches to it. The name must pass
/// `git check-ref-format --branch` unchanged.
pub fn create_branch(repo_root: &Path, name: &str) -> Result<String, String> {
    validate_ref_arg("branch", name)?;
    let checked = git_read(repo_root, &["check-ref-format", "--branch", name])
        .map_err(|_| format!("invalid branch name {name:?}"))?;
    if checked.trim() != name {
        return Err(format!("invalid branch name {name:?}"));
    }
    git_write(repo_root, &["switch", "--create", name])
}

/// Deletes local branch `name`; `force` also deletes unmerged work.
pub fn delete_branch(repo_root: &Path, name: &str, force: bool) -> Result<String, String> {
    validate_ref_arg("branch", name)?;
    let flag = if force { "-D" } else { "-d" };
    git_write(repo_root, &["branch", flag, "--", name])
}

/// Fetches every remote.
pub fn git_fetch(repo_root: &Path) -> Result<String, String> {
    git_network(repo_root, &["fetch", "--all"])
}

/// Pulls the upstream, fast-forward only, so it never creates a merge.
pub fn git_pull(repo_root: &Path) -> Result<String, String> {
    git_network(repo_root, &["pull", "--ff-only"])
}

/// The remote a branch without an upstream is pushed to: `origin`, or the
/// only remote.
fn default_remote(repo_root: &Path) -> Result<String, String> {
    let remotes: Vec<String> = git_read(repo_root, &["remote"])?
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .collect();
    if remotes.iter().any(|r| r == "origin") {
        return Ok("origin".to_owned());
    }
    match remotes.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("no remote to push to".to_owned()),
        _ => Err("several remotes and no upstream; set an upstream first".to_owned()),
    }
}

/// Pushes the current branch. A branch without an upstream is pushed to
/// `origin` (or the only remote) under its own name and starts tracking it.
pub fn git_push(repo_root: &Path, force_with_lease: bool) -> Result<String, String> {
    let has_upstream = git_read(
        repo_root,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    )
    .is_ok();
    let remote = if has_upstream {
        None
    } else {
        current_branch(repo_root).ok_or_else(|| "not on a branch".to_owned())?;
        let remote = default_remote(repo_root)?;
        validate_ref_arg("remote", &remote)?;
        Some(remote)
    };
    let mut args = vec!["push"];
    if force_with_lease {
        args.push("--force-with-lease");
    }
    if let Some(remote) = &remote {
        args.extend(["--set-upstream", remote.as_str(), "HEAD"]);
    }
    git_network(repo_root, &args)
}

/// Stashes tracked changes (`git stash push`) with an optional message.
pub fn stash_push(repo_root: &Path, message: &str) -> Result<String, String> {
    stash_push_with_options(repo_root, message, false)
}

/// Like [`stash_push`]; `include_untracked` also stashes untracked files.
pub fn stash_push_with_options(
    repo_root: &Path,
    message: &str,
    include_untracked: bool,
) -> Result<String, String> {
    let message = one_line(message);
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("--include-untracked");
    }
    if !message.is_empty() {
        args.extend(["--message", message.as_str()]);
    }
    git_stash(repo_root, &args).map(|o| o.message())
}

fn stash_command(repo_root: &Path, verb: &str, index: usize) -> Result<String, String> {
    let selector = format!("stash@{{{index}}}");
    git_stash(repo_root, &["stash", verb, "--quiet", &selector])?;
    Ok(match verb {
        "apply" => format!("Applied {selector}"),
        "pop" => format!("Applied and dropped {selector}"),
        _ => format!("Dropped {selector}"),
    })
}

/// Applies `stash@{index}` and keeps it.
pub fn stash_apply(repo_root: &Path, index: usize) -> Result<String, String> {
    stash_command(repo_root, "apply", index)
}

/// Applies `stash@{index}` and drops it.
pub fn stash_pop(repo_root: &Path, index: usize) -> Result<String, String> {
    stash_command(repo_root, "pop", index)
}

/// Drops `stash@{index}`.
pub fn stash_drop(repo_root: &Path, index: usize) -> Result<String, String> {
    stash_command(repo_root, "drop", index)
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

    // ----- workbench ------------------------------------------------------------

    /// A fresh repository on branch `main` with a local identity and no
    /// hooks or signing.
    fn workbench_repo(tag: &str) -> TempDir {
        let dir = TempDir::new(tag);
        let root = dir.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Zeile Test"),
            ("user.email", "zeile@example.invalid"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.autocrlf", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        dir
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    fn read(dir: &TempDir, rel: &str) -> String {
        std::fs::read_to_string(dir.path().join(rel)).expect("read")
    }

    fn head_message(root: &Path) -> String {
        run_git(root, &["log", "-1", "--format=%B"])
            .expect("log")
            .trim_end()
            .to_owned()
    }

    #[test]
    fn parses_hunks_with_line_numbers_and_exact_patches() {
        let raw = "\
diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,5 @@ fn main()
 one
-two
+TWO
+extra
 three
 four
@@ -10,3 +11,2 @@
 ten
--- a dash line
-
\\ No newline at end of file
";
        let d = parse_unified_diff("src/a.rs", false, raw);
        assert_eq!(d.path, "src/a.rs");
        assert!(!d.staged && !d.binary);
        assert_eq!(d.hunks.len(), 2);
        let h = &d.hunks[0];
        assert_eq!(
            (h.index, h.old_start, h.old_count, h.new_start, h.new_count),
            (0, 1, 4, 1, 5)
        );
        assert_eq!(h.header, "@@ -1,4 +1,5 @@ fn main()");
        assert_eq!((h.added(), h.removed()), (2, 1));
        let kinds: Vec<_> = h
            .lines
            .iter()
            .map(|l| (l.kind, l.old_line, l.new_line))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (DiffLineKind::Header, None, None),
                (DiffLineKind::Context, Some(1), Some(1)),
                (DiffLineKind::Removed, Some(2), None),
                (DiffLineKind::Added, None, Some(2)),
                (DiffLineKind::Added, None, Some(3)),
                (DiffLineKind::Context, Some(3), Some(4)),
                (DiffLineKind::Context, Some(4), Some(5)),
            ]
        );
        assert_eq!(h.lines[2].text, "two");
        assert_eq!(
            h.raw_patch,
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
             @@ -1,4 +1,5 @@ fn main()\n one\n-two\n+TWO\n+extra\n three\n four\n"
        );
        let h = &d.hunks[1];
        assert_eq!(h.index, 1);
        // `--- a dash line` is a removed line, not a file header.
        assert_eq!(h.lines[2].kind, DiffLineKind::Removed);
        assert_eq!(h.lines[2].text, "-- a dash line");
        // A blank line inside a hunk is context (`diff.suppressBlankEmpty`).
        assert_eq!(h.lines[3].kind, DiffLineKind::Removed);
        assert_eq!(h.lines[4].kind, DiffLineKind::Header);
        assert!(h.raw_patch.ends_with("-\n\\ No newline at end of file\n"));
        assert!(
            h.raw_patch
                .starts_with("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n")
        );

        let blank_context = "@@ -1,3 +1,3 @@\n a\n\n-b\n+c\n";
        let d = parse_unified_diff("x", true, blank_context);
        assert!(d.staged);
        assert_eq!(d.hunks[0].lines[2].kind, DiffLineKind::Context);
        assert_eq!(d.hunks[0].lines[2].old_line, Some(2));

        let binary = "diff --git a/i.png b/i.png\nindex 1..2 100644\nBinary files a/i.png and b/i.png differ\n";
        let d = parse_unified_diff("i.png", false, binary);
        assert!(d.binary && d.hunks.is_empty());

        let new_file = "diff --git a/n b/n\nnew file mode 100644\nindex 0000000..1\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n";
        let d = parse_unified_diff("n", false, new_file);
        assert_eq!(
            d.hunks[0].raw_patch,
            "diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n"
        );
        assert_eq!(d.hunks[0].lines[1].new_line, Some(1));

        let two_files =
            format!("{new_file}diff --git a/m b/m\n--- a/m\n+++ b/m\n@@ -1 +1 @@\n-a\n+b\n");
        assert_eq!(parse_unified_diff("n", false, &two_files).hunks.len(), 1);
        assert!(parse_unified_diff("x", false, "").hunks.is_empty());
        assert_eq!(parse_hunk_header("@@ -3 +4,0 @@"), Some((3, 1, 4, 0)));
        assert_eq!(parse_hunk_header("@@ -a +1 @@"), None);
    }

    #[test]
    fn validates_paths_refs_and_revisions() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            ".",
            "./a",
            "a/",
            ".git/config",
            "sub/.GIT/x",
            "a\0b",
        ] {
            assert!(validate_rel_path(bad).is_err(), "{bad:?}");
        }
        for ok in ["a", "src/lib.rs", "-weird", "a b/c d.txt", "foo*.txt"] {
            assert!(validate_rel_path(ok).is_ok(), "{ok:?}");
        }
        for bad in ["", "-D", "--force", "a b", "a\tb", "x\n"] {
            assert!(validate_ref_arg("branch", bad).is_err(), "{bad:?}");
        }
        for bad in ["-p", "a..b", "a...b", "HEAD:secret", "x;rm", "a b"] {
            assert!(validate_revision(bad).is_err(), "{bad:?}");
        }
        for ok in [
            "abc123",
            "HEAD~2",
            "v1.0^",
            "main",
            "origin/main",
            "HEAD@{1}",
        ] {
            assert!(validate_revision(ok).is_ok(), "{ok:?}");
        }
        assert_eq!(parse_track("ahead 2, behind 13"), (2, 13));
        assert_eq!(parse_track("behind 1"), (0, 1));
        assert_eq!(parse_track("gone"), (0, 0));
        assert_eq!(one_line("  fix:\n  the bug \n"), "fix: the bug");
    }

    #[test]
    fn hunk_staging_unstaging_and_discarding() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-hunks");
        let root = dir.path();
        dir.write("f.txt", &numbered(30));
        git(root, &["add", "--all"]);
        git_commit(root, "initial").expect("commit");

        // Two separate hunks; the first one also adds a line.
        let edited = numbered(30)
            .replace("line 2\n", "line 2 changed\nline 2b\n")
            .replace("line 28\n", "line 28 changed\n");
        dir.write("f.txt", &edited);
        let unstaged = file_diff_parsed(root, "f.txt", false).expect("diff");
        assert_eq!(unstaged.hunks.len(), 2, "{unstaged:#?}");
        assert!(
            file_diff_parsed(root, "f.txt", true)
                .expect("diff")
                .hunks
                .is_empty()
        );

        // Stage the second hunk only.
        stage_hunk(root, &unstaged.hunks[1].raw_patch).expect("stage hunk 1");
        let staged = file_diff_parsed(root, "f.txt", true).expect("diff");
        assert_eq!(staged.hunks.len(), 1);
        assert!(
            staged.hunks[0]
                .lines
                .iter()
                .any(|l| l.text == "line 28 changed")
        );
        let rest = file_diff_parsed(root, "f.txt", false).expect("diff");
        assert_eq!(rest.hunks.len(), 1);
        assert!(rest.hunks[0].lines.iter().any(|l| l.text == "line 2b"));
        let status = git_workbench_status(root).expect("status");
        assert_eq!(status.staged.len(), 1);
        assert_eq!(status.unstaged.len(), 1);
        assert!(status.staged[0].staged && status.staged[0].unstaged);

        // The first hunk's patch from the original diff still applies.
        stage_hunk(root, &unstaged.hunks[0].raw_patch).expect("stage hunk 0");
        assert!(
            file_diff_parsed(root, "f.txt", false)
                .expect("diff")
                .hunks
                .is_empty()
        );
        assert_eq!(
            file_diff_parsed(root, "f.txt", true)
                .expect("diff")
                .hunks
                .len(),
            2
        );
        assert!(
            stage_hunk(root, &unstaged.hunks[0].raw_patch).is_err(),
            "already staged"
        );

        // Unstage the first staged hunk again.
        let staged = file_diff_parsed(root, "f.txt", true).expect("diff");
        unstage_hunk(root, &staged.hunks[0].raw_patch).expect("unstage");
        let staged = file_diff_parsed(root, "f.txt", true).expect("diff");
        assert_eq!(staged.hunks.len(), 1);
        assert!(
            staged.hunks[0]
                .lines
                .iter()
                .any(|l| l.text == "line 28 changed")
        );
        assert_eq!(read(&dir, "f.txt"), edited, "the working tree is untouched");

        // Discard the remaining unstaged hunk from the working tree.
        let unstaged = file_diff_parsed(root, "f.txt", false).expect("diff");
        assert_eq!(unstaged.hunks.len(), 1);
        discard_hunk(root, &unstaged.hunks[0].raw_patch).expect("discard");
        assert_eq!(
            read(&dir, "f.txt"),
            numbered(30).replace("line 28\n", "line 28 changed\n")
        );
        assert!(
            file_diff_parsed(root, "f.txt", false)
                .expect("diff")
                .hunks
                .is_empty()
        );

        assert!(stage_hunk(root, "garbage").is_err());
        assert!(stage_hunk(root, "--- a/x\n+++ b/x\n").is_err(), "no hunk");
        assert!(file_diff_parsed(root, "../outside", false).is_err());
    }

    #[test]
    fn untracked_and_deleted_files_as_hunks() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-untracked");
        let root = dir.path();
        dir.write("keep.txt", "keep\n");
        dir.write("gone.txt", "a\nb\n");
        git(root, &["add", "--all"]);
        git_commit(root, "initial").expect("commit");

        dir.write("new file.txt", "fresh\nlines");
        let d = file_diff_parsed(root, "new file.txt", false).expect("diff");
        assert_eq!(d.hunks.len(), 1, "{d:#?}");
        let h = &d.hunks[0];
        assert_eq!(
            (h.old_start, h.old_count, h.new_start, h.new_count),
            (0, 0, 1, 2)
        );
        assert_eq!(h.added(), 2);
        assert!(h.raw_patch.contains("new file mode"));
        stage_hunk(root, &h.raw_patch).expect("stage new file");
        let status = git_workbench_status(root).expect("status");
        assert!(status.untracked.is_empty(), "{status:?}");
        assert_eq!(status.staged[0].path, "new file.txt");
        assert_eq!(status.staged[0].status, "added");
        let staged = file_diff_parsed(root, "new file.txt", true).expect("diff");
        unstage_hunk(root, &staged.hunks[0].raw_patch).expect("unstage new file");
        assert_eq!(
            git_workbench_status(root).expect("status").untracked[0].path,
            "new file.txt"
        );

        std::fs::remove_file(root.join("gone.txt")).expect("rm");
        let d = file_diff_parsed(root, "gone.txt", false).expect("diff");
        assert_eq!(d.hunks.len(), 1);
        assert_eq!(d.hunks[0].removed(), 2);
        stage_hunk(root, &d.hunks[0].raw_patch).expect("stage deletion");
        let status = git_workbench_status(root).expect("status");
        assert!(
            status
                .staged
                .iter()
                .any(|i| i.path == "gone.txt" && i.status == "deleted")
        );

        dir.write("bin.dat", "a\0b");
        git(root, &["add", "bin.dat"]);
        dir.write("bin.dat", "a\0c");
        let d = file_diff_parsed(root, "bin.dat", false).expect("diff");
        assert!(d.binary && d.hunks.is_empty());
    }

    #[test]
    fn whole_file_and_tree_operations() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-files");
        let root = dir.path();
        dir.write("a.txt", "a\n");
        dir.write("b.txt", "b\n");
        git(root, &["add", "--all"]);
        git_commit(root, "initial").expect("commit");

        dir.write("a.txt", "A\n");
        dir.write("c.txt", "c\n");
        std::fs::remove_file(root.join("b.txt")).expect("rm");
        stage_all(root).expect("stage all");
        let status = git_workbench_status(root).expect("status");
        assert_eq!(status.staged.len(), 3, "{status:?}");
        assert!(status.unstaged.is_empty() && status.untracked.is_empty());
        unstage_all(root).expect("unstage all");
        let status = git_workbench_status(root).expect("status");
        assert!(status.staged.is_empty(), "{status:?}");
        assert_eq!(status.unstaged.len(), 2);
        assert_eq!(status.untracked.len(), 1);

        discard_file(root, "a.txt", false).expect("discard tracked");
        assert_eq!(read(&dir, "a.txt"), "a\n");
        discard_file(root, "b.txt", false).expect("restore deleted");
        assert_eq!(read(&dir, "b.txt"), "b\n");
        assert!(
            discard_file(root, "a.txt", true).is_err(),
            "tracked is not untracked"
        );
        assert!(root.join("a.txt").exists());
        discard_file(root, "c.txt", true).expect("delete untracked");
        assert!(!root.join("c.txt").exists());
        assert!(git_workbench_status(root).expect("status").is_clean());

        for bad in ["../escape.txt", ".git/HEAD", "", "."] {
            assert!(discard_file(root, bad, true).is_err(), "{bad:?}");
        }
        std::fs::create_dir_all(root.join("dir")).expect("mkdir");
        dir.write("dir/x.txt", "x\n");
        assert!(
            discard_file(root, "dir", true).is_err(),
            "directories are refused"
        );
        assert!(root.join("dir/x.txt").exists());

        #[cfg(unix)]
        {
            let outside = TempDir::new("git-outside");
            outside.write("victim.txt", "keep me\n");
            std::os::unix::fs::symlink(outside.path(), root.join("link")).expect("symlink");
            assert!(discard_file(root, "link/victim.txt", true).is_err());
            assert_eq!(read(&outside, "victim.txt"), "keep me\n");
        }

        // Before the first commit, unstage_all empties the index.
        let fresh = workbench_repo("git-unborn");
        fresh.write("x.txt", "x\n");
        stage_all(fresh.path()).expect("stage");
        assert_eq!(
            git_workbench_status(fresh.path())
                .expect("status")
                .staged
                .len(),
            1
        );
        unstage_all(fresh.path()).expect("unstage");
        let status = git_workbench_status(fresh.path()).expect("status");
        assert!(status.staged.is_empty());
        assert_eq!(status.untracked.len(), 1);
    }

    #[test]
    fn commit_amend_log_and_commit_diff() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-commit");
        let root = dir.path();
        assert!(commit_with_options(root, "  ", "", false).is_err());
        dir.write("a.txt", "a\n");
        stage_all(root).expect("stage");
        let first =
            commit_with_options(root, "Add a", "Why:\n\n- because\n", false).expect("commit");
        assert_eq!(first.len(), 40);
        assert_eq!(head_message(root), "Add a\n\nWhy:\n\n- because");

        dir.write("b.txt", "b\n");
        stage_all(root).expect("stage");
        let amended = commit_with_options(root, "", "", true).expect("amend keeps message");
        assert_ne!(amended, first);
        assert_eq!(head_message(root), "Add a\n\nWhy:\n\n- because");
        assert!(
            git_head_file(root, "b.txt").is_some(),
            "amend took the staged file"
        );
        assert!(commit_with_options(root, "", "body only", true).is_err());
        commit_with_options(root, "Add a and b\nsecond line", "", true).expect("reword");
        assert_eq!(head_message(root), "Add a and b second line");

        dir.write("a.txt", "a\nmore\n");
        stage_all(root).expect("stage");
        let second = commit_with_options(root, "Grow a", "", false).expect("commit");
        let log = git_log(root, 10).expect("log");
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].sha, second);
        assert!(log[0].short_sha.len() >= 7);
        assert_eq!(log[0].graph, "*");
        assert_eq!(log[0].subject, "Grow a");
        assert_eq!(log[0].author, "Zeile Test");
        assert!(!log[0].relative_time.is_empty());
        assert!(
            log[0].refs.iter().any(|r| r == "HEAD -> main"),
            "{:?}",
            log[0].refs
        );
        assert_eq!(git_log(root, 1).expect("log").len(), 1);
        assert!(git_log(root, 0).expect("log").is_empty());

        let shown = commit_diff(root, &second).expect("show");
        assert!(shown.contains("Grow a"), "{shown}");
        assert!(shown.contains("+more"), "{shown}");
        assert!(shown.contains("a.txt | 1 +"), "{shown}");
        assert!(
            commit_diff(root, "HEAD~1")
                .expect("show")
                .contains("Add a and b")
        );
        assert!(commit_diff(root, &log[1].short_sha).is_ok());
        for bad in [
            "-p",
            "--output=/tmp/x",
            "HEAD..HEAD~1",
            "deadbeefdeadbeef",
            "nope",
        ] {
            assert!(commit_diff(root, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn branch_create_checkout_and_delete() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-branches");
        let root = dir.path();
        dir.write("a.txt", "a\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "initial", "", false).expect("commit");

        create_branch(root, "feature/x").expect("create");
        assert_eq!(current_branch(root).as_deref(), Some("feature/x"));
        for bad in ["-x", "bad name", "a..b", "@{-1}", "x.lock", ""] {
            assert!(create_branch(root, bad).is_err(), "{bad:?}");
        }
        assert!(create_branch(root, "feature/x").is_err(), "exists");
        dir.write("a.txt", "a\nfeature\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "feature work", "", false).expect("commit");

        checkout_branch(root, "main").expect("checkout");
        assert_eq!(current_branch(root).as_deref(), Some("main"));
        assert_eq!(read(&dir, "a.txt"), "a\n");
        assert!(checkout_branch(root, "-f").is_err());
        assert!(checkout_branch(root, "missing").is_err());

        let branches = list_branches(root).expect("branches");
        assert_eq!(branches[0].name, "main");
        assert!(branches[0].is_current && !branches[0].is_remote);
        let feature = branches
            .iter()
            .find(|b| b.name == "feature/x")
            .expect("feature");
        assert!(!feature.is_current);
        assert_eq!(feature.subject, "feature work");
        assert_eq!(feature.upstream, None);

        assert!(delete_branch(root, "feature/x", false).is_err(), "unmerged");
        delete_branch(root, "feature/x", true).expect("force delete");
        assert!(
            list_branches(root)
                .expect("branches")
                .iter()
                .all(|b| b.name != "feature/x")
        );
        assert!(delete_branch(root, "main", true).is_err(), "current branch");
        assert!(delete_branch(root, "--all", true).is_err());

        create_branch(root, "merged").expect("create");
        checkout_branch(root, "main").expect("checkout");
        delete_branch(root, "merged", false).expect("delete merged");
    }

    #[test]
    fn remotes_push_fetch_pull_and_tracking() {
        if !has_git() {
            return;
        }
        let remote = TempDir::new("git-remote");
        git(
            remote.path(),
            &["init", "--quiet", "--bare", "--initial-branch=main"],
        );
        let dir = workbench_repo("git-local");
        let root = dir.path();
        dir.write("a.txt", "a\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "initial", "", false).expect("commit");
        assert!(git_push(root, false).is_err(), "no remote yet");
        let url = remote.path().to_string_lossy().into_owned();
        git(root, &["remote", "add", "origin", &url]);

        git_push(root, false).expect("first push sets the upstream");
        let snap = load_workbench_snapshot(root, 10).expect("snapshot");
        assert_eq!(snap.upstream.as_deref(), Some("origin/main"));
        assert_eq!((snap.ahead, snap.behind), (0, 0));
        assert!(
            snap.branches
                .iter()
                .any(|b| b.is_remote && b.name == "origin/main")
        );
        assert!(!snap.branches.iter().any(|b| b.name.ends_with("/HEAD")));

        dir.write("a.txt", "a\nlocal\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "local work", "", false).expect("commit");
        let snap = load_workbench_snapshot(root, 10).expect("snapshot");
        assert_eq!((snap.ahead, snap.behind), (1, 0));
        git_push(root, false).expect("push");

        // A second clone moves the remote ahead; fetch and pull catch up.
        let other = TempDir::new("git-other");
        git(other.path(), &["clone", "--quiet", &url, "."]);
        for (key, value) in [
            ("user.name", "Other"),
            ("user.email", "other@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git(other.path(), &["config", key, value]);
        }
        other.write("b.txt", "b\n");
        stage_all(other.path()).expect("stage");
        commit_with_options(other.path(), "from other", "", false).expect("commit");
        git_push(other.path(), false).expect("push");

        git_fetch(root).expect("fetch");
        let snap = load_workbench_snapshot(root, 10).expect("snapshot");
        assert_eq!((snap.ahead, snap.behind), (0, 1));
        git_pull(root).expect("pull");
        assert_eq!(read(&dir, "b.txt"), "b\n");
        let snap = load_workbench_snapshot(root, 10).expect("snapshot");
        assert_eq!((snap.ahead, snap.behind), (0, 0));
        assert_eq!(snap.head_subject, "from other");

        // Rewriting history needs a forced push; the lease keeps it safe.
        commit_with_options(root, "rewritten", "", true).expect("amend");
        assert!(git_push(root, false).is_err(), "non-fast-forward");
        git_push(root, true).expect("force with lease");

        checkout_branch(root, "origin/main").expect("remote name maps to local");
        assert_eq!(current_branch(root).as_deref(), Some("main"));
        git(
            other.path(),
            &["push", "--quiet", "origin", "HEAD:refs/heads/topic"],
        );
        git_fetch(root).expect("fetch");
        checkout_branch(root, "origin/topic").expect("track remote branch");
        assert_eq!(current_branch(root).as_deref(), Some("topic"));
        let topic = list_branches(root)
            .expect("branches")
            .into_iter()
            .find(|b| b.is_current)
            .expect("current");
        assert_eq!(topic.upstream.as_deref(), Some("origin/topic"));
    }

    #[test]
    fn stash_push_apply_pop_and_drop() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-stash");
        let root = dir.path();
        dir.write("a.txt", "a\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "initial", "", false).expect("commit");
        assert!(list_stashes(root).expect("stashes").is_empty());

        dir.write("a.txt", "one\n");
        stash_push(root, "first change").expect("stash");
        assert_eq!(read(&dir, "a.txt"), "a\n");
        dir.write("a.txt", "two\n");
        dir.write("new.txt", "untracked\n");
        stash_push_with_options(root, "", true).expect("stash with untracked");
        assert!(!root.join("new.txt").exists());

        let stashes = list_stashes(root).expect("stashes");
        assert_eq!(stashes.len(), 2);
        assert_eq!(stashes[0].selector, "stash@{0}");
        assert_eq!(stashes[0].branch, "main");
        assert!(stashes[0].message.ends_with("initial"), "{stashes:?}");
        assert_eq!(stashes[1].index, 1);
        assert_eq!(stashes[1].message, "first change");
        assert_eq!(stashes[1].branch, "main");

        stash_apply(root, 1).expect("apply");
        assert_eq!(read(&dir, "a.txt"), "one\n");
        assert_eq!(
            list_stashes(root).expect("stashes").len(),
            2,
            "apply keeps it"
        );
        discard_file(root, "a.txt", false).expect("discard");

        stash_pop(root, 0).expect("pop");
        assert_eq!(read(&dir, "a.txt"), "two\n");
        assert_eq!(read(&dir, "new.txt"), "untracked\n");
        let stashes = list_stashes(root).expect("stashes");
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].message, "first change");

        stash_drop(root, 0).expect("drop");
        assert!(list_stashes(root).expect("stashes").is_empty());
        assert!(stash_drop(root, 0).is_err());
        assert!(stash_apply(root, 7).is_err());
        let snap = load_workbench_snapshot(root, 5).expect("snapshot");
        assert!(snap.stashes.is_empty());
    }

    #[test]
    fn workbench_snapshot_sections() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-snapshot");
        let root = dir.path();

        let unborn = load_workbench_snapshot(root, 10).expect("unborn snapshot");
        assert_eq!(unborn.branch, "main");
        assert!(unborn.head_short.is_empty() && unborn.log.is_empty());
        assert!(unborn.status.is_clean());

        dir.write("a.txt", "a\n");
        dir.write("b.txt", "b\n");
        stage_all(root).expect("stage");
        commit_with_options(root, "initial", "", false).expect("commit");
        dir.write("a.txt", "A\n");
        git_stage(root, "a.txt").expect("stage");
        dir.write("a.txt", "AA\n");
        std::fs::remove_file(root.join("b.txt")).expect("rm");
        dir.write("sub/new.txt", "n\n");

        let snap = load_workbench_snapshot(&root.join("sub"), 10).expect("snapshot");
        assert_eq!(
            snap.root.canonicalize().ok(),
            root.canonicalize().ok(),
            "any path inside the repository works"
        );
        assert_eq!(snap.branch, "main");
        assert_eq!(snap.head_subject, "initial");
        assert!(!snap.head_short.is_empty());
        assert_eq!(snap.upstream, None);
        assert_eq!(snap.log.len(), 1);
        let s = &snap.status;
        assert_eq!(s.staged.len(), 1);
        assert_eq!(
            (s.staged[0].path.as_str(), s.staged[0].status.as_str()),
            ("a.txt", "modified")
        );
        let unstaged: Vec<(&str, &str)> = s
            .unstaged
            .iter()
            .map(|i| (i.path.as_str(), i.status.as_str()))
            .collect();
        assert_eq!(unstaged, vec![("a.txt", "modified"), ("b.txt", "deleted")]);
        assert_eq!(s.untracked[0].path, "sub/new.txt");
        assert!(s.conflicted.is_empty());
        assert!(!s.is_clean());

        let sha = snap.log[0].sha.clone();
        git(root, &["checkout", "--quiet", "--detach", &sha]);
        let detached = load_workbench_snapshot(root, 10).expect("snapshot");
        assert!(
            detached.branch.starts_with("(HEAD detached at "),
            "{}",
            detached.branch
        );
        assert!(
            load_workbench_snapshot(&std::env::temp_dir().join("zeile-not-a-repo-xyz"), 1).is_err()
        );
    }
    /// The syntax kinds of `line`'s spans, as `(token, kind)`.
    fn span_tokens(line: &DiffLine) -> Vec<(&str, crate::syntax::SyntaxTokenKind)> {
        line.spans
            .iter()
            .map(|s| (&line.text[s.start_byte..s.end_byte], s.kind))
            .collect()
    }

    fn find_line<'a>(diff: &'a ParsedFileDiff, text: &str) -> &'a DiffLine {
        diff.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .find(|l| l.text == text)
            .unwrap_or_else(|| panic!("no line {text:?} in {diff:#?}"))
    }

    #[test]
    fn file_diffs_are_highlighted_from_whole_files() {
        use crate::syntax::SyntaxTokenKind as K;
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-highlight");
        let root = dir.path();
        let base =
            "/* Header comment\n   still a comment\n   and more */\nfn a() -> u8 {\n    1\n}\n";
        dir.write("src/lib.rs", base);
        dir.write("notes.txt", "plain words here\n");
        git(root, &["add", "--all"]);
        git_commit(root, "initial").expect("commit");

        // Staged: HEAD vs index.
        let staged_text = base.replace("   still a comment\n", "   still a comment, edited\n");
        dir.write("src/lib.rs", &staged_text);
        git(root, &["add", "src/lib.rs"]);
        // Unstaged: index vs working tree.
        let work_text = staged_text.replace("    1\n", "    let two: u8 = 2;\n    two\n");
        dir.write("src/lib.rs", &work_text);

        let staged = file_diff_parsed(root, "src/lib.rs", true).expect("staged diff");
        let removed = find_line(&staged, "   still a comment");
        assert_eq!(removed.kind, DiffLineKind::Removed);
        // The middle of a block comment is a comment only with the whole file.
        assert_eq!(
            span_tokens(removed),
            vec![("   still a comment", K::Comment)]
        );
        let added = find_line(&staged, "   still a comment, edited");
        assert_eq!(
            span_tokens(added),
            vec![("   still a comment, edited", K::Comment)]
        );
        assert_eq!(
            added
                .emphasis
                .iter()
                .map(|r| &added.text[r.clone()])
                .collect::<Vec<_>>(),
            vec![", edited"]
        );

        let unstaged = file_diff_parsed(root, "src/lib.rs", false).expect("diff");
        let let_line = find_line(&unstaged, "    let two: u8 = 2;");
        assert!(span_tokens(let_line).contains(&("let", K::Keyword)));
        assert!(span_tokens(let_line).contains(&("u8", K::Type)));
        let sig = find_line(&unstaged, "fn a() -> u8 {");
        assert!(span_tokens(sig).contains(&("a", K::Function)), "{sig:?}");

        // Untracked files highlight from the working tree alone.
        dir.write("src/new.rs", "// fresh\nconst N: u32 = 3;\n");
        let untracked = file_diff_parsed(root, "src/new.rs", false).expect("diff");
        let line = find_line(&untracked, "const N: u32 = 3;");
        assert!(span_tokens(line).contains(&("const", K::Keyword)));

        // Plain text gets emphasis but no spans.
        dir.write("notes.txt", "plain words there\n");
        let notes = file_diff_parsed(root, "notes.txt", false).expect("diff");
        let changed = find_line(&notes, "plain words there");
        assert!(changed.spans.is_empty());
        assert_eq!(&changed.text[changed.emphasis[0].clone()], "there");
    }

    #[test]
    fn blob_texts_are_read_in_one_batch_with_limits() {
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-blobs");
        let root = dir.path();
        dir.write("a b.txt", "spaced\n");
        dir.write("big.txt", &"x".repeat(100));
        dir.write("0:odd.txt", "odd\n");
        git(root, &["add", "--all"]);
        git_commit(root, "initial").expect("commit");
        let specs: Vec<String> = [
            "HEAD:a b.txt",
            "HEAD:missing.txt",
            ":0:big.txt",
            "HEAD",
            ":0:0:odd.txt",
            "HEAD:bad\nname",
            "",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let blobs = read_blob_texts(root, &specs, 50);
        assert_eq!(
            blobs,
            vec![
                Some("spaced\n".to_owned()),
                None,
                None, // larger than the limit
                None, // a commit, not a blob
                Some("odd\n".to_owned()),
                None,
                None,
            ]
        );
        assert!(read_blob_texts(root, &[], 50).is_empty());
    }

    #[test]
    fn commit_diffs_parse_per_file_with_highlighting() {
        use crate::syntax::SyntaxTokenKind as K;
        if !has_git() {
            return;
        }
        let dir = workbench_repo("git-commit-parsed");
        let root = dir.path();
        dir.write(
            "src/main.rs",
            "/* multi\n   line */\nfn main() {\n    run(1);\n}\n",
        );
        dir.write("old name.py", "def f():\n    return 1\n");
        git(root, &["add", "--all"]);
        let root_commit = git_commit(root, "initial").expect("commit");

        // The root commit has no parent: fragment highlighting only.
        let first = commit_diff_parsed(root, &root_commit).expect("root commit");
        assert_eq!(
            first.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["old name.py", "src/main.rs"]
        );
        let main = &first[1];
        assert!(span_tokens(find_line(main, "fn main() {")).contains(&("fn", K::Keyword)));

        dir.write(
            "src/main.rs",
            "/* multi\n   line, edited */\nfn main() {\n    run(2);\n}\n",
        );
        git(root, &["mv", "old name.py", "new name.py"]);
        dir.write("new name.py", "def f():\n    return 2\n");
        git(root, &["add", "--all"]);
        git_commit(root, "second").expect("commit");
        let second = commit_diff_parsed(root, "HEAD").expect("parsed");
        let names: Vec<&str> = second.iter().map(|f| f.path.as_str()).collect();
        assert!(names.contains(&"new name.py"), "{names:?}");
        let main = second
            .iter()
            .find(|f| f.path == "src/main.rs")
            .expect("main.rs");
        // Whole blobs make the comment's second line a comment.
        assert_eq!(
            span_tokens(find_line(main, "   line, edited */")),
            vec![("   line, edited */", K::Comment)]
        );
        let run = find_line(main, "    run(2);");
        assert!(span_tokens(run).contains(&("run", K::Function)));
        assert_eq!(&run.text[run.emphasis[0].clone()], "2");
        let py = second.iter().find(|f| f.path == "new name.py").expect("py");
        assert!(span_tokens(find_line(py, "    return 2")).contains(&("return", K::Keyword)));

        // A merge is shown against its first parent.
        git(root, &["checkout", "--quiet", "-b", "side"]);
        dir.write("side.rs", "fn side() {}\n");
        git(root, &["add", "--all"]);
        git_commit(root, "side").expect("commit");
        git(root, &["checkout", "--quiet", "main"]);
        git(
            root,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "--no-edit",
                "-m",
                "merge",
                "side",
            ],
        );
        let merge = commit_diff_parsed(root, "HEAD").expect("merge");
        assert_eq!(
            merge.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["side.rs"]
        );

        assert!(commit_diff_parsed(root, "-p").is_err());
        assert!(commit_diff_parsed(root, "HEAD..HEAD~1").is_err());
        assert!(commit_diff_parsed(root, "nope").is_err());
        // The string helper still works.
        assert!(
            commit_diff(root, "HEAD~1")
                .expect("show")
                .contains("Author")
        );
    }
}
