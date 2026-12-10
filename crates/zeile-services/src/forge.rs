//! Pull requests and merge requests through the forge CLIs: GitHub (`gh`),
//! GitLab (`glab`), and Gitea or Forgejo (`tea`).
//!
//! [`detect_forge`] reads the repository's remote (the `gh repo set-default`
//! remote, else `origin`, else the first one), works out the forge from its
//! host, and checks that the matching CLI is installed and signed in.
//! [`list_reviews`], [`get_review_detail`], [`create_review`],
//! [`submit_review`], [`checkout_review`], and [`merge_review`] drive that CLI.
//! Review details carry every changed file as a [`ParsedFileDiff`] with
//! fragment syntax highlighting and changed-word emphasis
//! ([`parse_multi_file_diff`]).
//!
//! Hardening rules:
//!
//! - CLIs run with an argument vector only, never through a shell, and are
//!   resolved to absolute paths on `PATH` (never from the repository).
//! - User text reaches a CLI as one `--flag=value` argument, so a title or
//!   body starting with `-` can never be read as an option; positional text
//!   follows `--`. Branch names may not start with `-`.
//! - Nothing may prompt: `GH_PROMPT_DISABLED=1`, `GIT_TERMINAL_PROMPT=0`,
//!   stdin is null, and update checks, colour, and pagers are off.
//! - Every command has a deadline ([`FORGE_QUERY_TIMEOUT`],
//!   [`FORGE_ACTION_TIMEOUT`]).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::diff_highlight::parse_multi_file_diff;
use crate::git::{GIT_NETWORK_TIMEOUT, ParsedFileDiff, git_network, git_read};
use crate::proc;
use crate::terminal::strip_ansi;

/// How long a read (`pr list`, `pr view`, `pr diff`) may run.
pub const FORGE_QUERY_TIMEOUT: Duration = Duration::from_secs(45);

/// How long a mutation (`pr create`, `pr review`, `pr merge`) may run.
pub const FORGE_ACTION_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the quick auth and identity checks may run.
const FORGE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// The most reviews one [`list_reviews`] call asks for.
pub const MAX_REVIEW_LIMIT: usize = 200;

/// Pull request fields read from `gh pr list` and `gh pr view`.
const GH_FIELDS: &str = "number,title,author,state,isDraft,headRefName,baseRefName,\
reviewDecision,statusCheckRollup,comments,additions,deletions,updatedAt,url,reviewRequests";

/// Pull request fields read from `tea pulls list`.
const TEA_FIELDS: &str = "index,title,state,author,url,head,base,updated,comments,body";

// ----- types ------------------------------------------------------------------------

/// The code forge hosting a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ForgeKind {
    /// GitHub or GitHub Enterprise, through `gh`.
    GitHub,
    /// GitLab (SaaS or self-managed), through `glab`.
    GitLab,
    /// Gitea, Forgejo, or Codeberg, through `tea`.
    Gitea,
    /// No remote, or a host no installed CLI is signed in to.
    #[default]
    Unknown,
}

impl ForgeKind {
    /// The forge's name: `GitHub`, `GitLab`, `Gitea`, or `Unknown forge`.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Unknown => "Unknown forge",
        }
    }

    /// The CLI that talks to this forge.
    #[must_use]
    pub const fn cli(&self) -> Option<&'static str> {
        match self {
            Self::GitHub => Some("gh"),
            Self::GitLab => Some("glab"),
            Self::Gitea => Some("tea"),
            Self::Unknown => None,
        }
    }

    /// What the forge calls its reviews, for titles: `Pull Requests` on
    /// GitHub, Gitea, and Forgejo, `Merge Requests` on GitLab, `Reviews`
    /// otherwise.
    #[must_use]
    pub const fn review_noun(&self) -> &'static str {
        match self {
            Self::GitHub | Self::Gitea => "Pull Requests",
            Self::GitLab => "Merge Requests",
            Self::Unknown => "Reviews",
        }
    }

    /// The short name of one review: `PR`, `MR` (GitLab), or `Review`.
    #[must_use]
    pub const fn review_singular(&self) -> &'static str {
        match self {
            Self::GitHub | Self::Gitea => "PR",
            Self::GitLab => "MR",
            Self::Unknown => "Review",
        }
    }

    /// Where to get the CLI.
    #[must_use]
    pub const fn install_hint(&self) -> &'static str {
        match self {
            Self::GitHub => "install the GitHub CLI from https://cli.github.com",
            Self::GitLab => "install glab from https://gitlab.com/gitlab-org/cli",
            Self::Gitea => "install tea from https://gitea.com/gitea/tea",
            Self::Unknown => "install gh, glab, or tea",
        }
    }

    /// The command that signs the CLI in.
    #[must_use]
    pub const fn login_hint(&self) -> &'static str {
        match self {
            Self::GitHub => "gh auth login",
            Self::GitLab => "glab auth login",
            Self::Gitea => "tea login add",
            Self::Unknown => "",
        }
    }
}

/// The forge of a repository and whether its CLI can be used.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ForgeStatus {
    pub kind: ForgeKind,
    /// `gh`, `glab`, `tea`, or empty for an unknown forge.
    pub cli_name: String,
    /// The CLI is on `PATH`.
    pub cli_available: bool,
    /// The CLI is signed in to `host`.
    pub authenticated: bool,
    /// The remote's lowercase host (`github.com`), without user or port.
    pub host: String,
    /// `owner/repo`, or `group/subgroup/repo` on GitLab.
    pub repo_slug: String,
    /// One line for the UI: what is missing and how to fix it, or who is
    /// signed in.
    pub detail: String,
}

impl ForgeStatus {
    /// True when reviews can be listed: a known forge with its CLI installed
    /// and signed in.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.kind != ForgeKind::Unknown && self.cli_available && self.authenticated
    }
}

/// A review verdict for [`submit_review`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewVerdict {
    /// A short human label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Approve => "Approve",
            Self::RequestChanges => "Request changes",
            Self::Comment => "Comment",
        }
    }
}

/// The combined state of a review's CI checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChecksRollup {
    /// Every check passed (or was skipped or neutral).
    Pass,
    /// At least one check failed, errored, or was cancelled.
    Fail,
    /// No failure yet, but at least one check is queued or running.
    Pending,
    /// No checks.
    #[default]
    None,
}

/// One pull request or merge request in a list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewSummary {
    /// The PR number (GitHub, Gitea) or MR IID (GitLab).
    pub number: u64,
    pub title: String,
    /// The author's login.
    pub author: String,
    /// `open`, `closed`, `merged`, or `locked`.
    pub state: String,
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    /// `approved`, `changes_requested`, `review_required`, or empty.
    pub review_decision: String,
    pub checks: ChecksRollup,
    pub comments_count: usize,
    /// Added and deleted lines; 0 where the forge's list does not say.
    pub additions: usize,
    pub deletions: usize,
    /// ISO 8601 timestamp of the last update.
    pub updated_at: String,
    /// The review's web page.
    pub url: String,
    /// Opened by the signed-in user.
    pub is_mine: bool,
    /// The signed-in user is asked to review it.
    pub review_requested: bool,
}

/// One CI check of a review.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewCheck {
    pub name: String,
    /// Lowercase run state: `queued`, `in_progress`, `completed`, `pending`, …
    pub status: String,
    /// Lowercase outcome: `success`, `failure`, `skipped`, …, or empty while
    /// running.
    pub conclusion: String,
}

/// A conversation or inline review comment.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewComment {
    pub author: String,
    pub body: String,
    /// ISO 8601 timestamp.
    pub created_at: String,
    /// The file an inline comment is on.
    pub path: Option<String>,
    /// The 1-based line an inline comment is on (new side when known).
    pub line: Option<u32>,
}

/// A review with its description, checks, comments, and changed files.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReviewDetail {
    pub summary: ReviewSummary,
    /// The description, as Markdown.
    pub body: String,
    pub checks: Vec<ReviewCheck>,
    /// Conversation and inline comments, oldest first.
    pub comments: Vec<ReviewComment>,
    /// Every changed file, with syntax spans and changed-word emphasis.
    pub files: Vec<ParsedFileDiff>,
}

// ----- remotes and detection --------------------------------------------------------

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with(['-', '.'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn valid_slug_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.starts_with('-')
        && !segment
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\'))
}

/// The `(host, slug)` of a Git remote URL: `git@host:owner/repo.git`,
/// `ssh://git@host:2222/owner/repo`, `https://user:token@host/owner/repo.git`,
/// and the `git://`/`http://` forms. The host is lowercase, without user,
/// credentials, or port; the slug keeps every path segment (GitLab groups
/// nest: `group/subgroup/repo`) without `.git`. Local paths and `file://`
/// URLs are `None`.
#[must_use]
pub fn parse_remote_url(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git" | "git+https"
        ) {
            return None;
        }
        rest.split_once('/')?
    } else {
        // scp-like `[user@]host:path`: no slash before the colon.
        let (authority, path) = url.split_once(':')?;
        // `C:/code/repo` is a Windows drive path, not host `c`.
        let drive = authority.len() == 1 && authority.chars().all(|c| c.is_ascii_alphabetic());
        if drive || authority.contains(['/', '\\']) || path.starts_with("//") {
            return None;
        }
        (authority, path)
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    let host = host.to_ascii_lowercase();
    if !valid_host(&host) {
        return None;
    }
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2 || !segments.iter().all(|s| valid_slug_segment(s)) {
        return None;
    }
    Some((host, segments.join("/")))
}

/// The forge a host belongs to by name: `github` → GitHub (including
/// Enterprise hosts), `gitlab` → GitLab, `gitea`, `forgejo`, or Codeberg →
/// Gitea; anything else is [`ForgeKind::Unknown`].
#[must_use]
pub fn forge_kind_for_host(host: &str) -> ForgeKind {
    let host = host.to_ascii_lowercase();
    if host.contains("github") {
        ForgeKind::GitHub
    } else if host.contains("gitlab") {
        ForgeKind::GitLab
    } else if host.contains("gitea") || host.contains("forgejo") || host.contains("codeberg") {
        ForgeKind::Gitea
    } else {
        ForgeKind::Unknown
    }
}

/// The API host for an SSH alias host: `ssh.github.com` (SSH over 443) is
/// `github.com`, `altssh.gitlab.com` is `gitlab.com`.
fn api_host(host: &str) -> String {
    match host {
        "ssh.github.com" => "github.com".to_owned(),
        "altssh.gitlab.com" => "gitlab.com".to_owned(),
        other => other.to_owned(),
    }
}

/// An absolute path to `name` on `PATH`. Relative `PATH` entries are skipped,
/// so a program in the repository can never be picked up.
fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) {
        vec![
            format!("{name}.exe"),
            format!("{name}.cmd"),
            name.to_owned(),
        ]
    } else {
        vec![name.to_owned()]
    };
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Everything an operation needs to run the forge CLI.
#[derive(Debug, Clone)]
struct ForgeContext {
    kind: ForgeKind,
    /// The CLI's absolute path, when installed.
    cli: Option<PathBuf>,
    host: String,
    slug: String,
    /// The Git remote the forge was read from.
    remote: String,
}

impl ForgeContext {
    /// The `--repo` value: `[host/]owner/repo` for `gh`, the slug (or the
    /// repository URL off gitlab.com) for `glab`.
    fn repo_arg(&self) -> String {
        match self.kind {
            ForgeKind::GitHub if self.host != "github.com" => {
                format!("{}/{}", self.host, self.slug)
            }
            ForgeKind::GitLab if self.host != "gitlab.com" => {
                format!("https://{}/{}", self.host, self.slug)
            }
            _ => self.slug.clone(),
        }
    }

    fn cli_name(&self) -> &'static str {
        self.kind.cli().unwrap_or("forge CLI")
    }
}

/// The remote to read the forge from: the one `gh repo set-default` chose,
/// else `origin`, else the first; with its URL.
fn pick_remote(root: &Path) -> Result<(String, String), String> {
    let names: Vec<String> = git_read(root, &["remote"])?
        .lines()
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.starts_with('-'))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Err("this repository has no Git remote; add one with `git remote add`".to_owned());
    }
    let gh_default = git_read(
        root,
        &["config", "--get-regexp", r"^remote\..*\.gh-resolved$"],
    )
    .ok()
    .and_then(|out| {
        out.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".gh-resolved")?;
            (value.trim() == "base" && names.iter().any(|n| n == name)).then(|| name.to_owned())
        })
    });
    let name = gh_default
        .or_else(|| names.iter().find(|n| *n == "origin").cloned())
        .unwrap_or_else(|| names[0].clone());
    let url = git_read(root, &["remote", "get-url", &name])?;
    Ok((name, url.trim().to_owned()))
}

/// The repository's forge, without checking sign-in. A host no name rule
/// recognizes is matched to the first installed CLI that is signed in to it.
fn forge_context(root: &Path) -> Result<ForgeContext, String> {
    let (remote, url) = pick_remote(root)?;
    let (host, slug) = parse_remote_url(&url)
        .ok_or_else(|| format!("remote {remote:?} is not a forge URL: {url}"))?;
    let host = api_host(&host);
    let mut kind = forge_kind_for_host(&host);
    if kind == ForgeKind::Unknown {
        kind = [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Gitea]
            .into_iter()
            .find(|k| {
                let probe = ForgeContext {
                    kind: *k,
                    cli: k.cli().and_then(find_program),
                    host: host.clone(),
                    slug: slug.clone(),
                    remote: remote.clone(),
                };
                probe.cli.is_some() && check_auth(&probe, root).0
            })
            .unwrap_or(ForgeKind::Unknown);
    }
    // GitHub and Gitea repositories are always `owner/repo`; anything in
    // front is a sub-path install prefix.
    let slug = match kind {
        ForgeKind::GitHub | ForgeKind::Gitea => {
            let parts: Vec<&str> = slug.split('/').collect();
            parts[parts.len() - 2..].join("/")
        }
        _ => slug,
    };
    Ok(ForgeContext {
        kind,
        cli: kind.cli().and_then(find_program),
        host,
        slug,
        remote,
    })
}

/// Whether the CLI is signed in to the context's host, and a status line.
fn check_auth(ctx: &ForgeContext, root: &Path) -> (bool, String) {
    let host = &ctx.host;
    let args: Vec<String> = match ctx.kind {
        ForgeKind::GitHub | ForgeKind::GitLab => {
            vec!["auth".into(), "status".into(), format!("--hostname={host}")]
        }
        ForgeKind::Gitea => vec![
            "login".into(),
            "list".into(),
            "--output".into(),
            "simple".into(),
        ],
        ForgeKind::Unknown => return (false, String::new()),
    };
    let cli = ctx.cli_name();
    match run_cli(ctx, root, &args, FORGE_PROBE_TIMEOUT) {
        Ok(out) if ctx.kind != ForgeKind::Gitea || out.stdout.contains(host.as_str()) => {
            (true, format!("{cli} is signed in to {host}"))
        }
        _ => (
            false,
            format!(
                "{cli} is not signed in to {host}; run `{}`",
                ctx.kind.login_hint()
            ),
        ),
    }
}

/// The status and, when the forge is known, its context.
fn detect(root: &Path) -> (ForgeStatus, Option<ForgeContext>) {
    let ctx = match forge_context(root) {
        Ok(ctx) => ctx,
        Err(detail) => {
            return (
                ForgeStatus {
                    detail,
                    ..ForgeStatus::default()
                },
                None,
            );
        }
    };
    let mut status = ForgeStatus {
        kind: ctx.kind,
        cli_name: ctx.kind.cli().unwrap_or_default().to_owned(),
        cli_available: ctx.cli.is_some(),
        authenticated: false,
        host: ctx.host.clone(),
        repo_slug: ctx.slug.clone(),
        detail: String::new(),
    };
    if ctx.kind == ForgeKind::Unknown {
        status.detail = format!(
            "{} is not a known forge; sign gh, glab, or tea in to it",
            ctx.host
        );
        return (status, None);
    }
    if ctx.cli.is_none() {
        status.detail = format!(
            "{} is not installed; {}",
            status.cli_name,
            ctx.kind.install_hint()
        );
        return (status, Some(ctx));
    }
    let (authenticated, detail) = check_auth(&ctx, root);
    status.authenticated = authenticated;
    status.detail = detail;
    (status, Some(ctx))
}

/// The forge of the repository at `root`: kind, host, slug, and whether its
/// CLI is installed and signed in. Never prompts; the sign-in check is
/// bounded by a short deadline. Problems (no remote, an unknown host, a
/// missing CLI) are described in [`ForgeStatus::detail`].
#[must_use]
pub fn detect_forge(root: &Path) -> ForgeStatus {
    detect(root).0
}

/// The context for an operation, failing when the CLI cannot run.
fn ready_context(root: &Path) -> Result<ForgeContext, String> {
    let ctx = forge_context(root)?;
    if ctx.kind == ForgeKind::Unknown {
        return Err(format!(
            "{} is not a known forge; sign gh, glab, or tea in to it",
            ctx.host
        ));
    }
    if ctx.cli.is_none() {
        return Err(format!(
            "{} is not installed; {}",
            ctx.cli_name(),
            ctx.kind.install_hint()
        ));
    }
    Ok(ctx)
}

// ----- running the CLIs -------------------------------------------------------------

struct CliOutput {
    stdout: String,
    stderr: String,
}

impl CliOutput {
    /// Everything the CLI told the user (stdout, then stderr), trimmed.
    fn message(&self) -> String {
        [self.stdout.trim(), self.stderr.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn cli_command(program: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(root)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("GLAB_NO_UPDATE_CHECK", "1")
        .env("GLAB_CHECK_UPDATE", "false")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("GH_PAGER", "cat")
        .env("PAGER", "cat")
        .env("GIT_EDITOR", "true");
    cmd
}

/// Runs the context's CLI with `args` in `root`, killed after `timeout`.
fn run_cli(
    ctx: &ForgeContext,
    root: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<CliOutput, String> {
    let name = ctx.cli_name();
    let program = ctx
        .cli
        .as_ref()
        .ok_or_else(|| format!("{name} is not installed; {}", ctx.kind.install_hint()))?;
    let mut cmd = cli_command(program, root);
    cmd.args(args);
    let what = args.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
    let out = proc::run(cmd, None, Some(timeout)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            format!("{name} {what} {e}")
        } else {
            format!("failed to run {name}: {e}")
        }
    })?;
    let output = CliOutput {
        stdout: strip_ansi(&String::from_utf8_lossy(&out.stdout)),
        stderr: strip_ansi(&String::from_utf8_lossy(&out.stderr)),
    };
    if out.status.success() {
        return Ok(output);
    }
    Err(match (output.stderr.trim(), output.stdout.trim()) {
        ("", "") => format!("{name} {what} failed with {}", out.status),
        ("", msg) | (msg, _) => msg.to_owned(),
    })
}

/// The signed-in user's login, for [`ReviewSummary::is_mine`] and
/// [`ReviewSummary::review_requested`]. `None` when it cannot be read.
fn viewer_login(ctx: &ForgeContext, root: &Path) -> Option<String> {
    let host = format!("--hostname={}", ctx.host);
    let login = match ctx.kind {
        ForgeKind::GitHub => run_cli(
            ctx,
            root,
            &[
                "api".into(),
                host,
                "user".into(),
                "--jq".into(),
                ".login".into(),
            ],
            FORGE_PROBE_TIMEOUT,
        )
        .ok()?
        .stdout
        .trim()
        .to_owned(),
        ForgeKind::GitLab => {
            let out = run_cli(
                ctx,
                root,
                &["api".into(), host, "user".into()],
                FORGE_PROBE_TIMEOUT,
            )
            .ok()?;
            let user: Value = serde_json::from_str(&out.stdout).ok()?;
            text(&user, "username")
        }
        ForgeKind::Gitea | ForgeKind::Unknown => return None,
    };
    (!login.is_empty()).then_some(login)
}

// ----- JSON helpers -----------------------------------------------------------------

/// `v[key]` as text: a string, or a number or boolean written out.
fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// `v[key]` as a count: a number or a numeric string; 0 otherwise.
fn count(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn usize_count(v: &Value, key: &str) -> usize {
    usize::try_from(count(v, key)).unwrap_or(usize::MAX)
}

fn flag(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// A user as a login: a plain string, or an object with `login`,
/// `username`, or `name`.
fn login_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => ["login", "username", "name", "slug"]
            .iter()
            .map(|k| text(v, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// A branch as a name: a plain string, or an object with `ref`, `name`, or
/// `label`.
fn branch_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => ["ref", "name", "label"]
            .iter()
            .map(|k| text(v, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn same_user(viewer: Option<&str>, login: &str) -> bool {
    viewer.is_some_and(|v| !v.is_empty() && v.eq_ignore_ascii_case(login))
}

/// The first non-empty text among `keys`.
fn first_text(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| text(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn parse_json(json: &str, cli: &str) -> Result<Value, String> {
    serde_json::from_str(json.trim()).map_err(|e| format!("cannot read {cli} output: {e}"))
}

fn parse_array(json: &str, cli: &str) -> Result<Vec<Value>, String> {
    match parse_json(json, cli)? {
        Value::Array(items) => Ok(items),
        Value::Null => Ok(Vec::new()),
        _ => Err(format!("{cli} did not return a list")),
    }
}

/// `open`, `closed`, `merged`, or `locked` from any forge's state word.
fn normalize_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "opened" | "open" => "open".to_owned(),
        other => other.to_owned(),
    }
}

/// `approved`, `changes_requested`, `review_required`, or empty.
fn normalize_decision(decision: &str) -> String {
    match decision.to_ascii_lowercase().as_str() {
        "approved" => "approved".to_owned(),
        "changes_requested" | "requested_changes" => "changes_requested".to_owned(),
        "review_required" | "not_approved" => "review_required".to_owned(),
        _ => String::new(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pass,
    Fail,
    Pending,
}

fn check_outcome(status: &str, conclusion: &str) -> Outcome {
    match conclusion {
        "failure" | "failed" | "error" | "timed_out" | "cancelled" | "canceled"
        | "action_required" | "startup_failure" => return Outcome::Fail,
        "success" | "passed" | "neutral" | "skipped" | "stale" => return Outcome::Pass,
        _ => {}
    }
    match status {
        "completed" | "success" => Outcome::Pass,
        "failed" | "failure" | "error" | "canceled" | "cancelled" => Outcome::Fail,
        "skipped" | "manual" => Outcome::Pass,
        _ => Outcome::Pending,
    }
}

fn rollup(checks: &[ReviewCheck]) -> ChecksRollup {
    let outcomes: Vec<Outcome> = checks
        .iter()
        .map(|c| check_outcome(&c.status, &c.conclusion))
        .collect();
    if outcomes.is_empty() {
        ChecksRollup::None
    } else if outcomes.contains(&Outcome::Fail) {
        ChecksRollup::Fail
    } else if outcomes.contains(&Outcome::Pending) {
        ChecksRollup::Pending
    } else {
        ChecksRollup::Pass
    }
}

/// The checks of a `gh` `statusCheckRollup`: check runs (`name`, `status`,
/// `conclusion`) and commit statuses (`context`, `state`).
fn gh_checks(rollup: &Value) -> Vec<ReviewCheck> {
    rollup
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let is_status = text(item, "__typename") == "StatusContext"
                        || (item.get("context").is_some() && item.get("name").is_none());
                    if is_status {
                        let state = text(item, "state").to_ascii_lowercase();
                        let pending = matches!(state.as_str(), "pending" | "expected");
                        ReviewCheck {
                            name: text(item, "context"),
                            status: if pending { "pending" } else { "completed" }.to_owned(),
                            conclusion: if pending { String::new() } else { state },
                        }
                    } else {
                        let name = text(item, "name");
                        let workflow = text(item, "workflowName");
                        ReviewCheck {
                            name: if workflow.is_empty() || workflow == name {
                                name
                            } else {
                                format!("{workflow} / {name}")
                            },
                            status: text(item, "status").to_ascii_lowercase(),
                            conclusion: text(item, "conclusion").to_ascii_lowercase(),
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The checks of a GitLab merge request: its head pipeline.
fn glab_checks(mr: &Value) -> Vec<ReviewCheck> {
    let pipeline = ["head_pipeline", "pipeline"]
        .iter()
        .filter_map(|k| mr.get(*k))
        .find(|p| p.is_object());
    let Some(pipeline) = pipeline else {
        return Vec::new();
    };
    let status = text(pipeline, "status").to_ascii_lowercase();
    if status.is_empty() {
        return Vec::new();
    }
    let id = text(pipeline, "id");
    let done = matches!(
        status.as_str(),
        "success" | "failed" | "canceled" | "skipped" | "manual"
    );
    vec![ReviewCheck {
        name: if id.is_empty() {
            "pipeline".to_owned()
        } else {
            format!("pipeline #{id}")
        },
        status: if done {
            "completed".to_owned()
        } else {
            status.clone()
        },
        conclusion: if done { status } else { String::new() },
    }]
}

// ----- parsers ----------------------------------------------------------------------

fn gh_summary(pr: &Value, viewer: Option<&str>) -> ReviewSummary {
    let author = login_of(&pr["author"]);
    let comments_count = match &pr["comments"] {
        Value::Array(items) => items.len(),
        other => usize_count(other, "totalCount"),
    };
    let requested = pr["reviewRequests"]
        .as_array()
        .is_some_and(|r| r.iter().any(|u| same_user(viewer, &login_of(u))));
    ReviewSummary {
        number: count(pr, "number"),
        title: text(pr, "title"),
        is_mine: same_user(viewer, &author),
        author,
        state: normalize_state(&text(pr, "state")),
        draft: flag(pr, "isDraft"),
        head_branch: text(pr, "headRefName"),
        base_branch: text(pr, "baseRefName"),
        review_decision: normalize_decision(&text(pr, "reviewDecision")),
        checks: rollup(&gh_checks(&pr["statusCheckRollup"])),
        comments_count,
        additions: usize_count(pr, "additions"),
        deletions: usize_count(pr, "deletions"),
        updated_at: text(pr, "updatedAt"),
        url: text(pr, "url"),
        review_requested: requested,
    }
}

/// Parses `gh pr list --json …` output (see the `GH_FIELDS` list).
/// `viewer` is the signed-in login, for `is_mine` and `review_requested`.
///
/// # Errors
///
/// The output is not a JSON list.
pub fn parse_gh_pr_list(json: &str, viewer: Option<&str>) -> Result<Vec<ReviewSummary>, String> {
    Ok(parse_array(json, "gh")?
        .iter()
        .map(|pr| gh_summary(pr, viewer))
        .collect())
}

/// Parses `gh pr view --json …,body,reviews`: the summary, description,
/// checks, and conversation comments plus non-empty review bodies (files are
/// left empty).
///
/// # Errors
///
/// The output is not a JSON object.
pub fn parse_gh_pr_view(json: &str, viewer: Option<&str>) -> Result<ReviewDetail, String> {
    let pr = parse_json(json, "gh")?;
    if !pr.is_object() {
        return Err("gh did not return a pull request".to_owned());
    }
    let mut comments: Vec<ReviewComment> = pr["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| ReviewComment {
            author: login_of(&c["author"]),
            body: text(c, "body"),
            created_at: text(c, "createdAt"),
            path: None,
            line: None,
        })
        .collect();
    comments.extend(
        pr["reviews"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| !text(r, "body").trim().is_empty())
            .map(|r| ReviewComment {
                author: login_of(&r["author"]),
                body: text(r, "body"),
                created_at: first_text(r, &["submittedAt", "createdAt"]),
                path: None,
                line: None,
            }),
    );
    comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(ReviewDetail {
        summary: gh_summary(&pr, viewer),
        body: text(&pr, "body"),
        checks: gh_checks(&pr["statusCheckRollup"]),
        comments,
        files: Vec::new(),
    })
}

fn line_number(v: &Value, keys: &[&str]) -> Option<u32> {
    keys.iter()
        .map(|k| count(v, k))
        .find(|n| *n > 0)
        .and_then(|n| u32::try_from(n).ok())
}

/// Parses inline review comments from the GitHub REST API
/// (`repos/{owner}/{repo}/pulls/{n}/comments`).
///
/// # Errors
///
/// The output is not a JSON list.
pub fn parse_gh_review_comments(json: &str) -> Result<Vec<ReviewComment>, String> {
    Ok(parse_array(json, "gh")?
        .iter()
        .map(|c| ReviewComment {
            author: login_of(&c["user"]),
            body: text(c, "body"),
            created_at: text(c, "created_at"),
            path: Some(text(c, "path")).filter(|p| !p.is_empty()),
            line: line_number(c, &["line", "original_line"]),
        })
        .collect())
}

fn glab_summary(mr: &Value, viewer: Option<&str>) -> ReviewSummary {
    let author = login_of(&mr["author"]);
    let requested = mr["reviewers"]
        .as_array()
        .is_some_and(|r| r.iter().any(|u| same_user(viewer, &login_of(u))));
    let checks = rollup(&glab_checks(mr));
    let decision = if flag(mr, "approved") {
        "approved".to_owned()
    } else {
        normalize_decision(&first_text(mr, &["detailed_merge_status", "merge_status"]))
    };
    ReviewSummary {
        number: count(mr, "iid"),
        title: text(mr, "title"),
        is_mine: same_user(viewer, &author),
        author,
        state: normalize_state(&text(mr, "state")),
        draft: flag(mr, "draft") || flag(mr, "work_in_progress"),
        head_branch: text(mr, "source_branch"),
        base_branch: text(mr, "target_branch"),
        review_decision: decision,
        checks,
        comments_count: usize_count(mr, "user_notes_count"),
        additions: 0,
        deletions: 0,
        updated_at: text(mr, "updated_at"),
        url: text(mr, "web_url"),
        review_requested: requested,
    }
}

/// Parses `glab mr list -F json` output (GitLab merge request objects).
/// `viewer` is the signed-in username.
///
/// # Errors
///
/// The output is not a JSON list.
pub fn parse_glab_mr_list(json: &str, viewer: Option<&str>) -> Result<Vec<ReviewSummary>, String> {
    Ok(parse_array(json, "glab")?
        .iter()
        .map(|mr| glab_summary(mr, viewer))
        .collect())
}

/// Parses `glab mr view -F json`: the summary, description, and pipeline
/// check (comments and files are left empty).
///
/// # Errors
///
/// The output is not a JSON object.
pub fn parse_glab_mr_view(json: &str, viewer: Option<&str>) -> Result<ReviewDetail, String> {
    let mr = parse_json(json, "glab")?;
    if !mr.is_object() {
        return Err("glab did not return a merge request".to_owned());
    }
    Ok(ReviewDetail {
        summary: glab_summary(&mr, viewer),
        body: text(&mr, "description"),
        checks: glab_checks(&mr),
        comments: Vec::new(),
        files: Vec::new(),
    })
}

/// Parses merge request notes from the GitLab API
/// (`projects/:id/merge_requests/:iid/notes`), skipping system notes. Diff
/// notes carry their file and line.
///
/// # Errors
///
/// The output is not a JSON list.
pub fn parse_glab_mr_notes(json: &str) -> Result<Vec<ReviewComment>, String> {
    let mut notes: Vec<ReviewComment> = parse_array(json, "glab")?
        .iter()
        .filter(|n| !flag(n, "system"))
        .map(|n| {
            let position = &n["position"];
            ReviewComment {
                author: login_of(&n["author"]),
                body: text(n, "body"),
                created_at: text(n, "created_at"),
                path: Some(first_text(position, &["new_path", "old_path"]))
                    .filter(|p| !p.is_empty()),
                line: line_number(position, &["new_line", "old_line"]),
            }
        })
        .collect();
    notes.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(notes)
}

fn tea_summary(pr: &Value, viewer: Option<&str>) -> ReviewSummary {
    let author = [&pr["author"], &pr["user"], &pr["poster"]]
        .into_iter()
        .map(login_of)
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let title = text(pr, "title");
    let draft = flag(pr, "draft")
        || ["WIP:", "[WIP]", "Draft:", "[Draft]"]
            .iter()
            .any(|p| title.starts_with(p));
    let number = [count(pr, "index"), count(pr, "number")]
        .into_iter()
        .find(|n| *n > 0)
        .unwrap_or(0);
    let merged = flag(pr, "merged") || !text(pr, "merged_at").is_empty();
    let state = normalize_state(&text(pr, "state"));
    let comments_count = match pr.get("comments") {
        Some(Value::Array(items)) => items.len(),
        _ => usize_count(pr, "comments"),
    };
    ReviewSummary {
        number,
        title,
        is_mine: same_user(viewer, &author),
        author,
        state: if merged { "merged".to_owned() } else { state },
        draft,
        head_branch: branch_of(&pr["head"]),
        base_branch: branch_of(&pr["base"]),
        review_decision: String::new(),
        checks: ChecksRollup::None,
        comments_count,
        additions: usize_count(pr, "additions"),
        deletions: usize_count(pr, "deletions"),
        updated_at: first_text(pr, &["updated", "updated_at"]),
        url: first_text(pr, &["url", "html_url"]),
        review_requested: pr["requested_reviewers"]
            .as_array()
            .is_some_and(|r| r.iter().any(|u| same_user(viewer, &login_of(u)))),
    }
}

/// Parses `tea pulls list --output json` output (string-valued field rows,
/// see the `TEA_FIELDS` list) or Gitea API pull request objects.
///
/// # Errors
///
/// The output is not a JSON list.
pub fn parse_tea_pr_list(json: &str, viewer: Option<&str>) -> Result<Vec<ReviewSummary>, String> {
    Ok(parse_array(json, "tea")?
        .iter()
        .map(|pr| tea_summary(pr, viewer))
        .collect())
}

// ----- argument builders ------------------------------------------------------------

/// Rejects text with NUL bytes, which no argument can carry.
fn check_text(what: &str, value: &str) -> Result<(), String> {
    if value.contains('\0') {
        return Err(format!("{what} contains a NUL byte"));
    }
    Ok(())
}

/// A branch name a CLI cannot read as an option or a range.
fn validate_branch(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("branch name is empty".to_owned());
    }
    if name.starts_with('-') {
        return Err(format!("branch name {name:?} must not start with '-'"));
    }
    if name.contains("..")
        || name
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '~' | '^' | ':' | '\\'))
    {
        return Err(format!("invalid branch name {name:?}"));
    }
    Ok(())
}

fn validate_number(number: u64) -> Result<String, String> {
    if number == 0 {
        return Err("review number must be positive".to_owned());
    }
    Ok(number.to_string())
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// The CLI arguments that open a review of the current branch.
fn create_review_args(
    kind: ForgeKind,
    repo: &str,
    title: &str,
    body: &str,
    base: &str,
    draft: bool,
) -> Result<Vec<String>, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("title is empty".to_owned());
    }
    check_text("title", title)?;
    check_text("description", body)?;
    let base = base.trim();
    if !base.is_empty() {
        validate_branch(base)?;
    }
    let mut out = match kind {
        ForgeKind::GitHub => {
            let mut a = args(&["pr", "create"]);
            a.extend([
                format!("--repo={repo}"),
                format!("--title={title}"),
                format!("--body={body}"),
            ]);
            if !base.is_empty() {
                a.push(format!("--base={base}"));
            }
            if draft {
                a.push("--draft".to_owned());
            }
            a
        }
        ForgeKind::GitLab => {
            let mut a = args(&["mr", "create"]);
            a.extend([
                format!("--repo={repo}"),
                format!("--title={title}"),
                format!("--description={body}"),
            ]);
            if !base.is_empty() {
                a.push(format!("--target-branch={base}"));
            }
            if draft {
                a.push("--draft".to_owned());
            }
            a.push("--yes".to_owned());
            a
        }
        ForgeKind::Gitea => {
            // Gitea marks drafts with a `WIP:` title prefix.
            let title = if draft && !title.starts_with("WIP:") {
                format!("WIP: {title}")
            } else {
                title.to_owned()
            };
            let mut a = args(&["pulls", "create"]);
            a.extend([format!("--title={title}"), format!("--description={body}")]);
            if !base.is_empty() {
                a.push(format!("--base={base}"));
            }
            a
        }
        ForgeKind::Unknown => return Err("no supported forge".to_owned()),
    };
    out.shrink_to_fit();
    Ok(out)
}

/// The CLI runs, in order, that submit a review verdict.
fn submit_review_args(
    kind: ForgeKind,
    repo: &str,
    number: u64,
    verdict: ReviewVerdict,
    body: &str,
) -> Result<Vec<Vec<String>>, String> {
    let n = validate_number(number)?;
    check_text("review body", body)?;
    let body = body.trim();
    if body.is_empty() && verdict != ReviewVerdict::Approve {
        return Err(format!("{} needs a message", verdict.label()));
    }
    let repo_flag = format!("--repo={repo}");
    Ok(match kind {
        ForgeKind::GitHub => {
            let mut a = vec!["pr".to_owned(), "review".to_owned(), n, repo_flag];
            a.push(
                match verdict {
                    ReviewVerdict::Approve => "--approve",
                    ReviewVerdict::RequestChanges => "--request-changes",
                    ReviewVerdict::Comment => "--comment",
                }
                .to_owned(),
            );
            if !body.is_empty() {
                a.push(format!("--body={body}"));
            }
            vec![a]
        }
        ForgeKind::GitLab => {
            // GitLab has no "request changes" verdict in glab: it is a note.
            let note = vec![
                "mr".to_owned(),
                "note".to_owned(),
                n.clone(),
                repo_flag.clone(),
                format!("--message={body}"),
            ];
            match verdict {
                ReviewVerdict::Approve => {
                    let mut runs = vec![vec!["mr".to_owned(), "approve".to_owned(), n, repo_flag]];
                    if !body.is_empty() {
                        runs.push(note);
                    }
                    runs
                }
                ReviewVerdict::RequestChanges | ReviewVerdict::Comment => vec![note],
            }
        }
        ForgeKind::Gitea => {
            let mut a = match verdict {
                ReviewVerdict::Approve => args(&["pulls", "approve"]),
                ReviewVerdict::RequestChanges => args(&["pulls", "reject"]),
                ReviewVerdict::Comment => args(&["comment"]),
            };
            a.push("--".to_owned());
            a.push(n);
            if !body.is_empty() {
                a.push(body.to_owned());
            }
            vec![a]
        }
        ForgeKind::Unknown => return Err("no supported forge".to_owned()),
    })
}

fn checkout_review_args(kind: ForgeKind, repo: &str, number: u64) -> Result<Vec<String>, String> {
    let n = validate_number(number)?;
    Ok(match kind {
        ForgeKind::GitHub => vec!["pr".into(), "checkout".into(), n, format!("--repo={repo}")],
        ForgeKind::GitLab => vec!["mr".into(), "checkout".into(), n, format!("--repo={repo}")],
        ForgeKind::Gitea => vec!["pulls".into(), "checkout".into(), "--".into(), n],
        ForgeKind::Unknown => return Err("no supported forge".to_owned()),
    })
}

fn merge_review_args(
    kind: ForgeKind,
    repo: &str,
    number: u64,
    squash: bool,
) -> Result<Vec<String>, String> {
    let n = validate_number(number)?;
    Ok(match kind {
        ForgeKind::GitHub => vec![
            "pr".into(),
            "merge".into(),
            n,
            format!("--repo={repo}"),
            if squash { "--squash" } else { "--merge" }.into(),
        ],
        ForgeKind::GitLab => {
            let mut a = vec!["mr".into(), "merge".into(), n, format!("--repo={repo}")];
            if squash {
                a.push("--squash".into());
            }
            a.push("--yes".into());
            a
        }
        ForgeKind::Gitea => vec![
            "pulls".into(),
            "merge".into(),
            format!("--style={}", if squash { "squash" } else { "merge" }),
            "--".into(),
            n,
        ],
        ForgeKind::Unknown => return Err("no supported forge".to_owned()),
    })
}

/// `owner/group/repo` percent-encoded as one GitLab API path segment.
fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The first `http(s)://` URL in `text`, else `text` trimmed.
fn url_or_message(text: &str) -> String {
    text.split_whitespace()
        .find(|w| w.starts_with("https://") || w.starts_with("http://"))
        .map_or_else(|| text.trim().to_owned(), str::to_owned)
}

// ----- operations -------------------------------------------------------------------

/// The open reviews of the repository at `root`, newest first as the forge
/// orders them, at most `limit` (clamped to 1..=[`MAX_REVIEW_LIMIT`]).
/// When the forge is unknown or its CLI is missing or signed out, the list
/// is empty and the status says why; check [`ForgeStatus::is_ready`].
///
/// # Errors
///
/// The CLI failed or printed something unreadable.
pub fn list_reviews(
    root: &Path,
    limit: usize,
) -> Result<(ForgeStatus, Vec<ReviewSummary>), String> {
    let (status, ctx) = detect(root);
    let Some(ctx) = ctx.filter(|_| status.is_ready()) else {
        return Ok((status, Vec::new()));
    };
    let n = limit.clamp(1, MAX_REVIEW_LIMIT).to_string();
    let viewer = viewer_login(&ctx, root);
    let viewer = viewer.as_deref();
    let repo = format!("--repo={}", ctx.repo_arg());
    let reviews = match ctx.kind {
        ForgeKind::GitHub => {
            let a = vec![
                "pr".into(),
                "list".into(),
                repo,
                "--state".into(),
                "open".into(),
                format!("--limit={n}"),
                format!("--json={GH_FIELDS}"),
            ];
            parse_gh_pr_list(
                &run_cli(&ctx, root, &a, FORGE_QUERY_TIMEOUT)?.stdout,
                viewer,
            )?
        }
        ForgeKind::GitLab => {
            let a = vec![
                "mr".into(),
                "list".into(),
                repo,
                format!("--per-page={n}"),
                "-F".into(),
                "json".into(),
            ];
            parse_glab_mr_list(
                &run_cli(&ctx, root, &a, FORGE_QUERY_TIMEOUT)?.stdout,
                viewer,
            )?
        }
        ForgeKind::Gitea => {
            let a = vec![
                "pulls".into(),
                "list".into(),
                "--output".into(),
                "json".into(),
                "--state".into(),
                "open".into(),
                format!("--limit={n}"),
                format!("--fields={TEA_FIELDS}"),
            ];
            parse_tea_pr_list(
                &run_cli(&ctx, root, &a, FORGE_QUERY_TIMEOUT)?.stdout,
                viewer,
            )?
        }
        ForgeKind::Unknown => Vec::new(),
    };
    Ok((status, reviews))
}

/// One review with its description, checks, comments, and every changed
/// file parsed from the forge's unified diff (`gh pr diff`, `glab mr diff`;
/// for Gitea, `refs/pull/<n>/head` fetched and diffed locally), each with
/// fragment syntax highlighting and changed-word emphasis.
///
/// # Errors
///
/// No usable forge, an unknown number, or a failing CLI. Comments and the
/// diff are best effort: a failure there leaves them empty.
pub fn get_review_detail(root: &Path, number: u64) -> Result<ReviewDetail, String> {
    let n = validate_number(number)?;
    let ctx = ready_context(root)?;
    let viewer = viewer_login(&ctx, root);
    let viewer = viewer.as_deref();
    let repo = format!("--repo={}", ctx.repo_arg());
    let host = format!("--hostname={}", ctx.host);
    match ctx.kind {
        ForgeKind::GitHub => {
            let fields = format!("--json={GH_FIELDS},body,reviews");
            let view = vec!["pr".into(), "view".into(), n.clone(), repo.clone(), fields];
            let mut detail = parse_gh_pr_view(
                &run_cli(&ctx, root, &view, FORGE_QUERY_TIMEOUT)?.stdout,
                viewer,
            )?;
            let inline = vec![
                "api".into(),
                host,
                format!("repos/{}/pulls/{n}/comments?per_page=100", ctx.slug),
            ];
            if let Ok(out) = run_cli(&ctx, root, &inline, FORGE_QUERY_TIMEOUT)
                && let Ok(comments) = parse_gh_review_comments(&out.stdout)
            {
                detail.comments.extend(comments);
                detail
                    .comments
                    .sort_by(|a, b| a.created_at.cmp(&b.created_at));
            }
            let diff = vec!["pr".into(), "diff".into(), n, repo, "--color=never".into()];
            detail.files = run_cli(&ctx, root, &diff, FORGE_QUERY_TIMEOUT)
                .map(|out| parse_multi_file_diff(&out.stdout))
                .unwrap_or_default();
            Ok(detail)
        }
        ForgeKind::GitLab => {
            let view = vec![
                "mr".into(),
                "view".into(),
                n.clone(),
                repo.clone(),
                "-F".into(),
                "json".into(),
            ];
            let mut detail = parse_glab_mr_view(
                &run_cli(&ctx, root, &view, FORGE_QUERY_TIMEOUT)?.stdout,
                viewer,
            )?;
            let notes = vec![
                "api".into(),
                host,
                format!(
                    "projects/{}/merge_requests/{n}/notes?per_page=100&sort=asc",
                    url_encode(&ctx.slug)
                ),
            ];
            if let Ok(out) = run_cli(&ctx, root, &notes, FORGE_QUERY_TIMEOUT)
                && let Ok(comments) = parse_glab_mr_notes(&out.stdout)
            {
                detail.comments = comments;
            }
            let diff = vec!["mr".into(), "diff".into(), n, repo];
            detail.files = run_cli(&ctx, root, &diff, FORGE_QUERY_TIMEOUT)
                .map(|out| parse_multi_file_diff(&out.stdout))
                .unwrap_or_default();
            Ok(detail)
        }
        ForgeKind::Gitea => {
            let list = vec![
                "pulls".into(),
                "list".into(),
                "--output".into(),
                "json".into(),
                "--state".into(),
                "all".into(),
                format!("--limit={MAX_REVIEW_LIMIT}"),
                format!("--fields={TEA_FIELDS}"),
            ];
            let out = run_cli(&ctx, root, &list, FORGE_QUERY_TIMEOUT)?;
            let pr = parse_array(&out.stdout, "tea")?
                .into_iter()
                .find(|pr| tea_summary(pr, None).number == number)
                .ok_or_else(|| format!("pull request #{number} not found"))?;
            let summary = tea_summary(&pr, viewer);
            let files = gitea_files(root, &ctx, number, &summary.base_branch);
            Ok(ReviewDetail {
                body: text(&pr, "body"),
                summary,
                checks: Vec::new(),
                comments: Vec::new(),
                files,
            })
        }
        ForgeKind::Unknown => Err("no supported forge".to_owned()),
    }
}

/// A Gitea pull request's files: `refs/pull/<n>/head` is fetched (into
/// `FETCH_HEAD` only) and diffed against its merge base with the remote's
/// base branch. Empty when any step fails.
fn gitea_files(root: &Path, ctx: &ForgeContext, number: u64, base: &str) -> Vec<ParsedFileDiff> {
    if validate_branch(base).is_err() || ctx.remote.starts_with('-') {
        return Vec::new();
    }
    let refspec = format!("refs/pull/{number}/head");
    if git_network(
        root,
        &["fetch", "--no-tags", "--quiet", &ctx.remote, &refspec],
    )
    .is_err()
    {
        return Vec::new();
    }
    let Ok(head) = git_read(
        root,
        &["rev-parse", "--verify", "--quiet", "FETCH_HEAD^{commit}"],
    ) else {
        return Vec::new();
    };
    let head = head.trim().to_owned();
    let base_ref = format!("refs/remotes/{}/{base}", ctx.remote);
    let Ok(merge_base) = git_read(root, &["merge-base", &base_ref, &head]) else {
        return Vec::new();
    };
    let merge_base = merge_base.trim().to_owned();
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
    if !hex(&head) || !hex(&merge_base) {
        return Vec::new();
    }
    git_read(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &merge_base,
            &head,
            "--",
        ],
    )
    .map(|raw| parse_multi_file_diff(&raw))
    .unwrap_or_default()
}

/// Opens a review of the current branch against `base` (the forge's default
/// branch when empty), as a draft when `draft` (a `WIP:` title on Gitea).
/// Returns the new review's URL, or the CLI's message.
///
/// # Errors
///
/// An empty title, a `base` starting with `-`, no usable forge, or the
/// CLI's error (for example a branch that is not pushed yet).
pub fn create_review(
    root: &Path,
    title: &str,
    body: &str,
    base: &str,
    draft: bool,
) -> Result<String, String> {
    // Validate before touching the repository.
    create_review_args(ForgeKind::GitHub, "o/r", title, body, base, draft)?;
    let ctx = ready_context(root)?;
    let a = create_review_args(ctx.kind, &ctx.repo_arg(), title, body, base, draft)?;
    let out = run_cli(&ctx, root, &a, FORGE_ACTION_TIMEOUT)?;
    Ok(url_or_message(&out.message()))
}

/// Submits a verdict on review `number`: approve, request changes, or
/// comment. `body` is required except to approve. GitLab has no
/// request-changes verdict in `glab`, so that posts `body` as a note.
///
/// # Errors
///
/// A missing body, no usable forge, or the CLI's error.
pub fn submit_review(
    root: &Path,
    number: u64,
    verdict: ReviewVerdict,
    body: &str,
) -> Result<String, String> {
    submit_review_args(ForgeKind::GitHub, "o/r", number, verdict, body)?;
    let ctx = ready_context(root)?;
    let runs = submit_review_args(ctx.kind, &ctx.repo_arg(), number, verdict, body)?;
    let mut messages = Vec::new();
    for a in &runs {
        messages.push(run_cli(&ctx, root, a, FORGE_ACTION_TIMEOUT)?.message());
    }
    let message = messages.join("\n").trim().to_owned();
    Ok(if message.is_empty() {
        format!("{} on #{number}", verdict.label())
    } else {
        message
    })
}

/// Checks out review `number`'s branch locally (`gh pr checkout`,
/// `glab mr checkout`, `tea pulls checkout`).
///
/// # Errors
///
/// No usable forge or the CLI's error (for example local changes in the
/// way).
pub fn checkout_review(root: &Path, number: u64) -> Result<String, String> {
    validate_number(number)?;
    let ctx = ready_context(root)?;
    let a = checkout_review_args(ctx.kind, &ctx.repo_arg(), number)?;
    let out = run_cli(&ctx, root, &a, GIT_NETWORK_TIMEOUT)?;
    let message = out.message();
    Ok(if message.is_empty() {
        format!("Checked out #{number}")
    } else {
        message
    })
}

/// Merges review `number`, squashing its commits when `squash`.
///
/// # Errors
///
/// No usable forge or the CLI's error (for example failing required
/// checks).
pub fn merge_review(root: &Path, number: u64, squash: bool) -> Result<String, String> {
    validate_number(number)?;
    let ctx = ready_context(root)?;
    let a = merge_review_args(ctx.kind, &ctx.repo_arg(), number, squash)?;
    let out = run_cli(&ctx, root, &a, FORGE_ACTION_TIMEOUT)?;
    let message = out.message();
    Ok(if message.is_empty() {
        format!("Merged #{number}")
    } else {
        message
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_parse_to_host_and_slug() {
        let ok = |url: &str, host: &str, slug: &str| {
            assert_eq!(
                parse_remote_url(url),
                Some((host.to_owned(), slug.to_owned())),
                "{url}"
            );
        };
        ok("git@github.com:owner/repo.git", "github.com", "owner/repo");
        ok("git@github.com:owner/repo", "github.com", "owner/repo");
        ok(
            "https://github.com/owner/repo.git",
            "github.com",
            "owner/repo",
        );
        ok("https://github.com/owner/repo/", "github.com", "owner/repo");
        ok(
            "https://user:s3cret-token@GitHub.com/Owner/Repo.git",
            "github.com",
            "Owner/Repo",
        );
        ok(
            "ssh://git@gitlab.example.com:2222/group/sub/deeper/repo.git",
            "gitlab.example.com",
            "group/sub/deeper/repo",
        );
        ok(
            "git@gitlab.com:group/subgroup/repo.git",
            "gitlab.com",
            "group/subgroup/repo",
        );
        ok(
            "https://codeberg.org/forgejo/forgejo",
            "codeberg.org",
            "forgejo/forgejo",
        );
        ok("git://git.example.org/a/b", "git.example.org", "a/b");
        ok(
            "ssh://git@ssh.github.com:443/owner/repo.git",
            "ssh.github.com",
            "owner/repo",
        );
        for bad in [
            "",
            "/home/me/repo",
            "../repo",
            "C:\\code\\repo",
            "C:/code/repo",
            "file:///srv/repo.git",
            "https://github.com/onlyowner",
            "git@github.com:",
            "https://-evil.com/a/b",
            "https://github.com/a/../b",
            "https://github.com/a/-b",
            "ftp://host/a/b",
            "git@host:a b/c",
        ] {
            assert_eq!(parse_remote_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn forge_kinds_come_from_hosts() {
        assert_eq!(forge_kind_for_host("github.com"), ForgeKind::GitHub);
        assert_eq!(
            forge_kind_for_host("github.corp.example"),
            ForgeKind::GitHub
        );
        assert_eq!(forge_kind_for_host("gitlab.com"), ForgeKind::GitLab);
        assert_eq!(forge_kind_for_host("gitlab.gnome.org"), ForgeKind::GitLab);
        assert_eq!(forge_kind_for_host("codeberg.org"), ForgeKind::Gitea);
        assert_eq!(forge_kind_for_host("gitea.example.com"), ForgeKind::Gitea);
        assert_eq!(forge_kind_for_host("forgejo.example.com"), ForgeKind::Gitea);
        assert_eq!(forge_kind_for_host("git.example.org"), ForgeKind::Unknown);
        assert_eq!(api_host("ssh.github.com"), "github.com");
        assert_eq!(api_host("altssh.gitlab.com"), "gitlab.com");
        assert_eq!(ForgeKind::GitHub.review_noun(), "Pull Requests");
        assert_eq!(ForgeKind::GitLab.review_noun(), "Merge Requests");
        assert_eq!(ForgeKind::Gitea.review_noun(), "Pull Requests");
        assert_eq!(ForgeKind::Unknown.review_noun(), "Reviews");
        assert_eq!(ForgeKind::GitHub.review_singular(), "PR");
        assert_eq!(ForgeKind::GitLab.review_singular(), "MR");
        assert_eq!(ForgeKind::Gitea.cli(), Some("tea"));
        assert_eq!(ForgeKind::Unknown.cli(), None);
        assert_eq!(ForgeKind::default(), ForgeKind::Unknown);
    }

    fn ctx(kind: ForgeKind, host: &str, slug: &str) -> ForgeContext {
        ForgeContext {
            kind,
            cli: None,
            host: host.to_owned(),
            slug: slug.to_owned(),
            remote: "origin".to_owned(),
        }
    }

    #[test]
    fn repo_arguments_name_the_host_off_the_default_sites() {
        assert_eq!(
            ctx(ForgeKind::GitHub, "github.com", "o/r").repo_arg(),
            "o/r"
        );
        assert_eq!(
            ctx(ForgeKind::GitHub, "github.corp.example", "o/r").repo_arg(),
            "github.corp.example/o/r"
        );
        assert_eq!(
            ctx(ForgeKind::GitLab, "gitlab.com", "g/s/r").repo_arg(),
            "g/s/r"
        );
        assert_eq!(
            ctx(ForgeKind::GitLab, "gitlab.example.com", "g/s/r").repo_arg(),
            "https://gitlab.example.com/g/s/r"
        );
        assert_eq!(url_encode("group/sub.x/re po"), "group%2Fsub.x%2Fre%20po");
    }

    const GH_LIST: &str = r#"[
      {
        "number": 42,
        "title": "Add diff highlighting",
        "author": {"login": "octocat", "name": "Mona"},
        "state": "OPEN",
        "isDraft": false,
        "headRefName": "feature/diffs",
        "baseRefName": "main",
        "reviewDecision": "REVIEW_REQUIRED",
        "statusCheckRollup": [
          {"__typename": "CheckRun", "name": "test", "workflowName": "CI",
           "status": "COMPLETED", "conclusion": "SUCCESS"},
          {"__typename": "CheckRun", "name": "lint", "workflowName": "CI",
           "status": "IN_PROGRESS", "conclusion": ""},
          {"__typename": "StatusContext", "context": "ci/legacy", "state": "SUCCESS"}
        ],
        "comments": [{"author": {"login": "a"}, "body": "hi"}, {"author": {"login": "b"}, "body": "yo"}],
        "additions": 120,
        "deletions": 7,
        "updatedAt": "2026-12-09T10:00:00Z",
        "url": "https://github.com/o/r/pull/42",
        "reviewRequests": [{"__typename": "User", "login": "Reviewer"}, {"__typename": "Team", "name": "core"}]
      },
      {
        "number": 41,
        "title": "Fix crash",
        "author": {"login": "reviewer"},
        "state": "OPEN",
        "isDraft": true,
        "headRefName": "fix",
        "baseRefName": "main",
        "reviewDecision": "CHANGES_REQUESTED",
        "statusCheckRollup": [
          {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE"},
          {"__typename": "StatusContext", "context": "deploy", "state": "PENDING"}
        ],
        "comments": [],
        "additions": 1,
        "deletions": 1,
        "updatedAt": "2026-12-08T10:00:00Z",
        "url": "https://github.com/o/r/pull/41",
        "reviewRequests": []
      },
      {"number": 40, "title": "Docs", "author": {"login": "x"}, "state": "OPEN",
       "statusCheckRollup": null, "comments": [], "reviewRequests": []}
    ]"#;

    #[test]
    fn gh_pull_request_lists_parse() {
        let list = parse_gh_pr_list(GH_LIST, Some("reviewer")).expect("parse");
        assert_eq!(list.len(), 3);
        let first = &list[0];
        assert_eq!(first.number, 42);
        assert_eq!(first.title, "Add diff highlighting");
        assert_eq!(first.author, "octocat");
        assert_eq!(first.state, "open");
        assert!(!first.draft);
        assert_eq!(
            (first.head_branch.as_str(), first.base_branch.as_str()),
            ("feature/diffs", "main")
        );
        assert_eq!(first.review_decision, "review_required");
        assert_eq!(first.checks, ChecksRollup::Pending);
        assert_eq!(first.comments_count, 2);
        assert_eq!((first.additions, first.deletions), (120, 7));
        assert_eq!(first.updated_at, "2026-12-09T10:00:00Z");
        assert_eq!(first.url, "https://github.com/o/r/pull/42");
        assert!(!first.is_mine);
        assert!(first.review_requested, "logins compare case-insensitively");
        let second = &list[1];
        assert!(second.draft && second.is_mine && !second.review_requested);
        assert_eq!(second.review_decision, "changes_requested");
        assert_eq!(second.checks, ChecksRollup::Fail);
        assert_eq!(list[2].checks, ChecksRollup::None);
        assert_eq!(list[2].review_decision, "");

        let anonymous = parse_gh_pr_list(GH_LIST, None).expect("parse");
        assert!(anonymous.iter().all(|r| !r.is_mine && !r.review_requested));
        assert!(parse_gh_pr_list("[]", None).expect("empty").is_empty());
        assert!(parse_gh_pr_list("not json", None).is_err());
        assert!(parse_gh_pr_list("{}", None).is_err());
    }

    #[test]
    fn gh_pull_request_views_and_inline_comments_parse() {
        let view = r#"{
          "number": 7, "title": "T", "author": {"login": "me"}, "state": "MERGED",
          "isDraft": false, "headRefName": "h", "baseRefName": "main",
          "reviewDecision": "APPROVED",
          "statusCheckRollup": [{"__typename": "CheckRun", "name": "build",
            "status": "COMPLETED", "conclusion": "SKIPPED"}],
          "comments": [{"author": {"login": "b"}, "body": "second", "createdAt": "2026-01-02T00:00:00Z"}],
          "reviews": [
            {"author": {"login": "c"}, "body": "first", "state": "APPROVED", "submittedAt": "2026-01-01T00:00:00Z"},
            {"author": {"login": "d"}, "body": "", "state": "APPROVED", "submittedAt": "2026-01-03T00:00:00Z"}
          ],
          "body": "Description **here**", "additions": 3, "deletions": 4,
          "updatedAt": "2026-01-03T00:00:00Z", "url": "https://github.com/o/r/pull/7",
          "reviewRequests": []
        }"#;
        let detail = parse_gh_pr_view(view, Some("me")).expect("view");
        assert_eq!(detail.summary.number, 7);
        assert_eq!(detail.summary.state, "merged");
        assert_eq!(detail.summary.review_decision, "approved");
        assert_eq!(detail.summary.checks, ChecksRollup::Pass);
        assert!(detail.summary.is_mine);
        assert_eq!(detail.body, "Description **here**");
        assert_eq!(
            detail.checks,
            vec![ReviewCheck {
                name: "build".into(),
                status: "completed".into(),
                conclusion: "skipped".into()
            }]
        );
        let bodies: Vec<&str> = detail.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(
            bodies,
            vec!["first", "second"],
            "oldest first, empty reviews dropped"
        );
        assert!(detail.files.is_empty());
        assert!(parse_gh_pr_view("[]", None).is_err());

        let inline = r#"[
          {"user": {"login": "rev"}, "body": "nit", "created_at": "2026-01-01T00:00:00Z",
           "path": "src/a.rs", "line": 12, "original_line": 10},
          {"user": {"login": "rev"}, "body": "outdated", "created_at": "2026-01-02T00:00:00Z",
           "path": "src/b.rs", "line": null, "original_line": 4}
        ]"#;
        let comments = parse_gh_review_comments(inline).expect("inline");
        assert_eq!(
            comments[0],
            ReviewComment {
                author: "rev".into(),
                body: "nit".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                path: Some("src/a.rs".into()),
                line: Some(12),
            }
        );
        assert_eq!(comments[1].line, Some(4));
    }

    const GLAB_LIST: &str = r#"[
      {
        "id": 9001, "iid": 15, "title": "Draft: Nested groups", "state": "opened",
        "draft": true, "work_in_progress": true,
        "author": {"id": 1, "username": "alice", "name": "Alice"},
        "source_branch": "feature", "target_branch": "main",
        "user_notes_count": 4, "updated_at": "2026-12-01T12:00:00.000Z",
        "web_url": "https://gitlab.example.com/group/sub/repo/-/merge_requests/15",
        "detailed_merge_status": "not_approved",
        "head_pipeline": {"id": 77, "status": "running"},
        "reviewers": [{"username": "bob"}]
      },
      {
        "iid": 14, "title": "Ship it", "state": "merged",
        "author": {"username": "bob"},
        "source_branch": "ship", "target_branch": "main",
        "user_notes_count": 0, "web_url": "https://gitlab.example.com/x/-/merge_requests/14",
        "pipeline": {"id": 70, "status": "failed"},
        "reviewers": []
      },
      {"iid": 13, "title": "No pipeline", "state": "closed", "author": {"username": "c"},
       "head_pipeline": null, "approved": true}
    ]"#;

    #[test]
    fn glab_merge_request_lists_and_views_parse() {
        let list = parse_glab_mr_list(GLAB_LIST, Some("bob")).expect("parse");
        assert_eq!(list.len(), 3);
        let first = &list[0];
        assert_eq!(first.number, 15);
        assert_eq!(first.state, "open");
        assert!(first.draft);
        assert_eq!(first.author, "alice");
        assert_eq!(
            (first.head_branch.as_str(), first.base_branch.as_str()),
            ("feature", "main")
        );
        assert_eq!(first.comments_count, 4);
        assert_eq!(first.checks, ChecksRollup::Pending);
        assert_eq!(first.review_decision, "review_required");
        assert!(first.review_requested && !first.is_mine);
        assert_eq!(list[1].checks, ChecksRollup::Fail);
        assert!(list[1].is_mine);
        assert_eq!(list[1].state, "merged");
        assert_eq!(list[2].checks, ChecksRollup::None);
        assert_eq!(list[2].review_decision, "approved");

        let view = r#"{"iid": 15, "title": "T", "state": "opened", "author": {"username": "alice"},
          "description": "Body", "head_pipeline": {"id": 77, "status": "success"}}"#;
        let detail = parse_glab_mr_view(view, None).expect("view");
        assert_eq!(detail.body, "Body");
        assert_eq!(detail.summary.checks, ChecksRollup::Pass);
        assert_eq!(
            detail.checks,
            vec![ReviewCheck {
                name: "pipeline #77".into(),
                status: "completed".into(),
                conclusion: "success".into()
            }]
        );

        let notes = r#"[
          {"body": "approved this merge request", "system": true, "author": {"username": "bob"},
           "created_at": "2026-12-01T00:00:00Z"},
          {"body": "Why?", "system": false, "author": {"username": "bob"},
           "created_at": "2026-12-03T00:00:00Z",
           "position": {"new_path": "src/a.rs", "old_path": "src/a.rs", "new_line": 9, "old_line": null}},
          {"body": "Looks good", "system": false, "author": {"username": "carol"},
           "created_at": "2026-12-02T00:00:00Z"}
        ]"#;
        let comments = parse_glab_mr_notes(notes).expect("notes");
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].body, "Looks good");
        assert_eq!(comments[1].path.as_deref(), Some("src/a.rs"));
        assert_eq!(comments[1].line, Some(9));
        assert!(parse_glab_mr_list("oops", None).is_err());
    }

    #[test]
    fn tea_pull_request_lists_parse() {
        // `tea --output json` prints every field as a string.
        let rows = r#"[
          {"index": "3", "title": "WIP: Port the parser", "state": "open", "author": "dana",
           "url": "https://codeberg.org/o/r/pulls/3", "head": "port", "base": "main",
           "updated": "2026-12-05T08:00:00Z", "comments": "2", "body": "Text"},
          {"index": "2", "title": "Old", "state": "closed", "author": "erin",
           "url": "https://codeberg.org/o/r/pulls/2", "head": "old", "base": "main",
           "updated": "2026-11-05T08:00:00Z", "comments": "0"}
        ]"#;
        let list = parse_tea_pr_list(rows, Some("dana")).expect("rows");
        assert_eq!(list[0].number, 3);
        assert!(list[0].draft && list[0].is_mine);
        assert_eq!(list[0].comments_count, 2);
        assert_eq!(list[0].head_branch, "port");
        assert_eq!(list[1].state, "closed");
        // Gitea API objects read too.
        let api = r#"[{"number": 5, "title": "API", "state": "closed", "merged": true,
          "user": {"login": "fay"}, "head": {"ref": "f"}, "base": {"ref": "main"},
          "html_url": "https://gitea.example.com/o/r/pulls/5", "updated_at": "2026-01-01T00:00:00Z",
          "comments": 1, "additions": 5, "deletions": 2,
          "requested_reviewers": [{"login": "dana"}]}]"#;
        let list = parse_tea_pr_list(api, Some("dana")).expect("api");
        assert_eq!(list[0].number, 5);
        assert_eq!(list[0].state, "merged");
        assert_eq!(list[0].author, "fay");
        assert_eq!(
            (list[0].head_branch.as_str(), list[0].base_branch.as_str()),
            ("f", "main")
        );
        assert_eq!(list[0].url, "https://gitea.example.com/o/r/pulls/5");
        assert!(list[0].review_requested);
        assert_eq!((list[0].additions, list[0].deletions), (5, 2));
        assert!(parse_tea_pr_list("null", None).expect("null").is_empty());
    }

    #[test]
    fn create_arguments_validate_and_never_split_values() {
        let gh = create_review_args(
            ForgeKind::GitHub,
            "o/r",
            "  --title-like  ",
            "-body",
            "main",
            true,
        )
        .expect("args");
        assert_eq!(
            gh,
            vec![
                "pr",
                "create",
                "--repo=o/r",
                "--title=--title-like",
                "--body=-body",
                "--base=main",
                "--draft"
            ]
        );
        let glab =
            create_review_args(ForgeKind::GitLab, "g/s/r", "T", "", "", false).expect("args");
        assert_eq!(
            glab,
            vec![
                "mr",
                "create",
                "--repo=g/s/r",
                "--title=T",
                "--description=",
                "--yes"
            ]
        );
        let tea = create_review_args(ForgeKind::Gitea, "o/r", "T", "B", "dev", true).expect("args");
        assert_eq!(
            tea,
            vec![
                "pulls",
                "create",
                "--title=WIP: T",
                "--description=B",
                "--base=dev"
            ]
        );
        for (title, base) in [
            ("", "main"),
            ("   ", "main"),
            ("T", "-f"),
            ("T", "--delete"),
            ("T", "a b"),
            ("T", "a..b"),
            ("nul\0", "main"),
        ] {
            assert!(
                create_review_args(ForgeKind::GitHub, "o/r", title, "", base, false).is_err(),
                "{title:?} {base:?}"
            );
        }
        assert!(create_review_args(ForgeKind::Unknown, "o/r", "T", "", "", false).is_err());
    }

    #[test]
    fn review_checkout_and_merge_arguments() {
        let approve = submit_review_args(ForgeKind::GitHub, "o/r", 4, ReviewVerdict::Approve, "")
            .expect("approve");
        assert_eq!(
            approve,
            vec![vec!["pr", "review", "4", "--repo=o/r", "--approve"]]
        );
        let changes = submit_review_args(
            ForgeKind::GitHub,
            "o/r",
            4,
            ReviewVerdict::RequestChanges,
            "--please fix",
        )
        .expect("changes");
        assert_eq!(
            changes[0].last().map(String::as_str),
            Some("--body=--please fix")
        );
        assert!(
            submit_review_args(ForgeKind::GitHub, "o/r", 4, ReviewVerdict::Comment, "  ").is_err()
        );
        assert!(
            submit_review_args(ForgeKind::GitHub, "o/r", 0, ReviewVerdict::Approve, "").is_err()
        );

        let glab = submit_review_args(ForgeKind::GitLab, "g/r", 9, ReviewVerdict::Approve, "LGTM")
            .expect("glab");
        assert_eq!(
            glab,
            vec![
                vec!["mr", "approve", "9", "--repo=g/r"],
                vec!["mr", "note", "9", "--repo=g/r", "--message=LGTM"],
            ]
        );
        let tea = submit_review_args(ForgeKind::Gitea, "o/r", 2, ReviewVerdict::Comment, "-x")
            .expect("tea");
        assert_eq!(tea, vec![vec!["comment", "--", "2", "-x"]]);

        assert_eq!(
            checkout_review_args(ForgeKind::GitHub, "o/r", 8).expect("checkout"),
            vec!["pr", "checkout", "8", "--repo=o/r"]
        );
        assert_eq!(
            checkout_review_args(ForgeKind::Gitea, "o/r", 8).expect("checkout"),
            vec!["pulls", "checkout", "--", "8"]
        );
        assert!(checkout_review_args(ForgeKind::GitLab, "g/r", 0).is_err());
        assert_eq!(
            merge_review_args(ForgeKind::GitHub, "o/r", 8, true).expect("merge"),
            vec!["pr", "merge", "8", "--repo=o/r", "--squash"]
        );
        assert_eq!(
            merge_review_args(ForgeKind::GitLab, "g/r", 8, false).expect("merge"),
            vec!["mr", "merge", "8", "--repo=g/r", "--yes"]
        );
        assert_eq!(
            merge_review_args(ForgeKind::Gitea, "o/r", 8, true).expect("merge"),
            vec!["pulls", "merge", "--style=squash", "--", "8"]
        );
        assert!(merge_review_args(ForgeKind::Unknown, "o/r", 8, true).is_err());
        assert_eq!(
            url_or_message("Creating pull request\nhttps://github.com/o/r/pull/9\n"),
            "https://github.com/o/r/pull/9"
        );
        assert_eq!(url_or_message("  done  "), "done");
    }

    #[test]
    fn check_outcomes_roll_up() {
        let check = |status: &str, conclusion: &str| ReviewCheck {
            name: "c".into(),
            status: status.into(),
            conclusion: conclusion.into(),
        };
        assert_eq!(rollup(&[]), ChecksRollup::None);
        assert_eq!(
            rollup(&[check("completed", "success"), check("completed", "neutral")]),
            ChecksRollup::Pass
        );
        assert_eq!(
            rollup(&[check("completed", "success"), check("queued", "")]),
            ChecksRollup::Pending
        );
        assert_eq!(
            rollup(&[check("queued", ""), check("completed", "timed_out")]),
            ChecksRollup::Fail
        );
        assert_eq!(
            rollup(&[check("completed", "cancelled")]),
            ChecksRollup::Fail
        );
    }

    #[test]
    fn detection_reports_missing_remotes_and_unknown_hosts() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = crate::test_support::TempDir::new("forge-detect");
        let root = dir.path();
        let git = |a: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(root)
                    .args(a)
                    .output()
                    .expect("git")
                    .status
                    .success(),
                "git {a:?}"
            );
        };
        git(&["init", "--quiet"]);
        let status = detect_forge(root);
        assert_eq!(status.kind, ForgeKind::Unknown);
        assert!(!status.is_ready());
        assert!(status.detail.contains("no Git remote"), "{}", status.detail);
        let (listed, reviews) = list_reviews(root, 10).expect("list");
        assert_eq!(listed, status);
        assert!(reviews.is_empty());
        assert!(create_review(root, "T", "", "", false).is_err());
        assert!(
            create_review(root, "", "", "", false)
                .expect_err("empty title")
                .contains("title")
        );
        assert!(submit_review(root, 1, ReviewVerdict::Comment, "").is_err());
        assert!(merge_review(root, 0, false).is_err());

        git(&[
            "remote",
            "add",
            "upstream",
            "https://git.zeile-test.invalid/o/r.git",
        ]);
        git(&["remote", "add", "origin", "git@github.com:octo/zeile.git"]);
        let ctx = forge_context(root).expect("context");
        assert_eq!(ctx.remote, "origin", "origin wins without a gh default");
        assert_eq!(ctx.kind, ForgeKind::GitHub);
        assert_eq!(
            (ctx.host.as_str(), ctx.slug.as_str()),
            ("github.com", "octo/zeile")
        );
        git(&["config", "remote.upstream.gh-resolved", "base"]);
        let (name, url) = pick_remote(root).expect("remote");
        assert_eq!(name, "upstream", "the gh default wins");
        assert_eq!(url, "https://git.zeile-test.invalid/o/r.git");
    }
}
