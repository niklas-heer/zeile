//! The full-canvas Git Workbench: snapshots, diffs, and actions from the services' workbench
//! worker, mapped into the view the canvas draws.
//!
//! Git never runs on the UI thread. Every command here either changes the view at once
//! (selection, focus, the composer) or queues a request; the answers arrive in
//! [`Controller::poll_git_workbench`]. The worker runs requests in order and follows every
//! action with a fresh snapshot, so the lists always show what Git reports.

use std::path::PathBuf;

use zeile_core::Severity;
use zeile_services::{
    DiffHunk, DiffLineKind, GitStatus, GitWorkbenchAction, GitWorkbenchReply, GitWorkbenchSnapshot,
    ParsedFileDiff, RequestId, parse_unified_diff,
};
use zeile_ui_rune::{
    GitBranchView, GitCommitComposer, GitDiffHunkView, GitDiffLine, GitDiffLineKind, GitLogView,
    GitPromptKind, GitPromptState, GitSectionKind, GitStashView, GitStatusItem, GitWorkbenchCmd,
    GitWorkbenchFocus, GitWorkbenchTab, GitWorkbenchView,
};

use crate::controller::Controller;

/// Commits the Log tab loads.
pub(crate) const GIT_LOG_LIMIT: usize = 60;

/// What the diff pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DiffTarget {
    /// A changed file: working tree vs index, or index vs `HEAD` when `staged`.
    File { path: String, staged: bool },
    /// A commit of the log.
    Commit { sha: String, title: String },
}

/// The Git Workbench while it is open, and what its answers belong to.
#[derive(Debug, Default)]
pub(crate) struct GitWorkbench {
    /// The workbench while it is open.
    pub(crate) view: Option<GitWorkbenchView>,
    /// The repository top level of the last snapshot; status paths are relative to it.
    root: Option<PathBuf>,
    /// The file diff on screen. The view shows its hunks; this keeps each hunk's
    /// `raw_patch`, which staging, unstaging, and discarding a hunk hand back to Git.
    diff: Option<ParsedFileDiff>,
    /// What the diff pane shows (or is loading).
    target: Option<DiffTarget>,
    /// The newest diff request; an answer to an older one is stale.
    diff_request: Option<RequestId>,
    /// The newest request that ends in a snapshot (a refresh or an action).
    snapshot_request: Option<RequestId>,
    /// What the open confirm prompt discards.
    pending_discard: Option<GitWorkbenchAction>,
}

/// The one-letter badge of a changed file.
fn status_code(status: &str, section: GitSectionKind) -> &'static str {
    match section {
        GitSectionKind::Untracked => "?",
        GitSectionKind::Conflicted => "U",
        GitSectionKind::Staged | GitSectionKind::Unstaged => match status {
            "added" => "A",
            "deleted" => "D",
            "renamed" => "R",
            "untracked" => "?",
            "conflicted" => "U",
            _ => "M",
        },
    }
}

/// The changed files in display order: conflicts, staged, unstaged, untracked.
fn status_items(status: &GitStatus) -> Vec<GitStatusItem> {
    let sections = [
        (GitSectionKind::Conflicted, &status.conflicted),
        (GitSectionKind::Staged, &status.staged),
        (GitSectionKind::Unstaged, &status.unstaged),
        (GitSectionKind::Untracked, &status.untracked),
    ];
    sections
        .into_iter()
        .flat_map(|(section, items)| {
            items.iter().map(move |item| GitStatusItem {
                path: item.path.clone(),
                status: status_code(&item.status, section).to_owned(),
                section,
                added: None,
                removed: None,
            })
        })
        .collect()
}

/// Where the selection lands in `new`: on the same file, else on the nearest file after
/// (or before) it that is still listed, so staging a file moves on to the next one.
fn keep_status_selection(old: &[GitStatusItem], selected: usize, new: &[GitStatusItem]) -> usize {
    let find = |item: &GitStatusItem| {
        new.iter()
            .position(|n| n.section == item.section && n.path == item.path)
    };
    let (before, from) = old.split_at(selected.min(old.len()));
    from.iter()
        .find_map(find)
        .or_else(|| before.iter().rev().find_map(find))
        .unwrap_or_else(|| selected.min(new.len().saturating_sub(1)))
}

fn line_kind(kind: DiffLineKind) -> GitDiffLineKind {
    match kind {
        DiffLineKind::Context => GitDiffLineKind::Context,
        DiffLineKind::Added => GitDiffLineKind::Added,
        DiffLineKind::Removed => GitDiffLineKind::Removed,
        DiffLineKind::Header => GitDiffLineKind::Header,
    }
}

/// A parsed hunk as the canvas draws it. The `@@` line is the card's header, so the body
/// starts after it.
fn hunk_view(hunk: &DiffHunk) -> GitDiffHunkView {
    let body =
        hunk.lines.iter().enumerate().filter(|(i, l)| {
            !(*i == 0 && l.kind == DiffLineKind::Header && l.text.starts_with("@@"))
        });
    GitDiffHunkView {
        index: hunk.index,
        header: hunk.header.clone(),
        added: hunk.added(),
        removed: hunk.removed(),
        lines: body
            .map(|(_, l)| GitDiffLine {
                kind: line_kind(l.kind),
                old_line: l.old_line,
                new_line: l.new_line,
                text: l.text.clone(),
            })
            .collect(),
    }
}

/// The path a file section of `git show` is about, from its header lines.
fn section_path(section: &str) -> String {
    let unquote = |s: &str| s.trim().trim_matches('"').to_owned();
    let mut git_line = None;
    let mut old = None;
    for line in section.lines() {
        if line.starts_with("@@") {
            break;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let rest = unquote(rest);
            if let Some(path) = rest.strip_prefix("b/") {
                return path.to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("--- ") {
            old = unquote(rest).strip_prefix("a/").map(str::to_owned);
        } else if let Some(rest) = line.strip_prefix("diff --git ") {
            git_line = rest.rsplit_once(" b/").map(|(_, path)| unquote(path));
        }
    }
    old.or(git_line).unwrap_or_default()
}

/// `@@ -1,3 +1,4 @@ fn main()` with the file it belongs to: `@@ -1,3 +1,4 @@ src/a.rs · fn main()`.
fn header_with_path(header: &str, path: &str) -> String {
    let Some((at, _)) = header.match_indices("@@").nth(1) else {
        return format!("{header} {path}");
    };
    let (range, context) = header.split_at(at + 2);
    let context = context.trim();
    if context.is_empty() {
        format!("{range} {path}")
    } else {
        format!("{range} {path} · {context}")
    }
}

/// The hunks of every file in a `git show` patch, numbered across files, each header
/// naming its file.
fn commit_hunks(show: &str) -> Vec<GitDiffHunkView> {
    let mut sections: Vec<String> = Vec::new();
    for line in show.split_inclusive('\n') {
        // Message lines are indented and hunk lines start with `+`, `-`, or a space, so a
        // `diff --git` in the first column always starts a file.
        if line.starts_with("diff --git ") {
            sections.push(String::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push_str(line);
        }
    }
    let mut hunks = Vec::new();
    for section in &sections {
        let path = section_path(section);
        for hunk in &parse_unified_diff(&path, false, section).hunks {
            let mut view = hunk_view(hunk);
            view.index = hunks.len();
            view.header = header_with_path(&hunk.header, &path);
            hunks.push(view);
        }
    }
    hunks
}

/// What the top strip shows while `action` runs.
fn busy_label(action: &GitWorkbenchAction) -> String {
    match action {
        GitWorkbenchAction::Fetch => "Fetching…".to_owned(),
        GitWorkbenchAction::Pull => "Pulling…".to_owned(),
        GitWorkbenchAction::Push { .. } => "Pushing…".to_owned(),
        GitWorkbenchAction::Commit { amend: true, .. } => "Amending…".to_owned(),
        GitWorkbenchAction::Commit { .. } => "Committing…".to_owned(),
        other => format!("{}…", other.label()),
    }
}

/// The toast for a finished action: its title and detail.
fn success_toast(action: &GitWorkbenchAction, message: &str) -> (String, String) {
    let first = message.lines().next().unwrap_or_default().trim().to_owned();
    match action {
        GitWorkbenchAction::Commit { subject, amend, .. } => {
            let verb = if *amend { "Amended" } else { "Committed" };
            let short: String = first.chars().take(7).collect();
            (format!("{verb} {short}").trim().to_owned(), subject.clone())
        }
        GitWorkbenchAction::CreateBranch(name) => (format!("On new branch {name}"), first),
        GitWorkbenchAction::CheckoutBranch(name) => (format!("Switched to {name}"), first),
        other => (other.label(), first),
    }
}

impl Controller {
    /// The repository top level the workbench works in.
    fn git_root(&self) -> PathBuf {
        self.git.root.clone().unwrap_or_else(|| self.root.clone())
    }

    // ----- opening and closing --------------------------------------------------------

    /// Opens the Git Workbench, or closes it when it is open (the rail button toggles).
    pub(crate) fn toggle_git_workbench(&mut self) {
        if self.git.view.is_some() {
            self.close_git_workbench();
        } else {
            self.open_git_workbench();
        }
    }

    /// Opens the Git Workbench and asks for the repository's state.
    pub(crate) fn open_git_workbench(&mut self) {
        self.close_overlay();
        self.close_settings();
        self.ws.keymap_mut().reset_pending();
        self.git = GitWorkbench {
            view: Some(GitWorkbenchView {
                branch: self.branch.clone(),
                busy: (!self.offline).then(|| "Loading…".to_owned()),
                ..GitWorkbenchView::default()
            }),
            ..GitWorkbench::default()
        };
        self.request_git_snapshot();
        self.bump();
    }

    pub(crate) fn close_git_workbench(&mut self) {
        if self.git.view.take().is_some() {
            self.git.diff = None;
            self.git.target = None;
            self.git.diff_request = None;
            self.git.pending_discard = None;
            self.bump();
        }
    }

    fn request_git_snapshot(&mut self) {
        if self.offline {
            return;
        }
        self.git.snapshot_request = Some(self.hub.request_git_workbench(GIT_LOG_LIMIT));
    }

    /// Queues `action`; its result and a fresh snapshot arrive in
    /// [`Self::poll_git_workbench`].
    fn run_git_action(&mut self, action: GitWorkbenchAction) {
        if self.offline {
            return;
        }
        if let Some(view) = &mut self.git.view {
            view.busy = Some(busy_label(&action));
        }
        self.git.snapshot_request = Some(self.hub.request_git_workbench_action(action));
        self.bump();
    }

    // ----- the diff pane ---------------------------------------------------------------

    /// Loads the diff of the selected file (Status) or commit (Log). A new target empties
    /// the pane; the same target again keeps its hunks on screen until the answer comes.
    fn request_selected_diff(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let target = match view.tab {
            GitWorkbenchTab::Status => view.selected_status().map(|item| DiffTarget::File {
                path: item.path.clone(),
                staged: item.section == GitSectionKind::Staged,
            }),
            GitWorkbenchTab::Log => view
                .log
                .get(view.selected_index)
                .map(|c| DiffTarget::Commit {
                    sha: c.sha.clone(),
                    title: format!("{} {}", c.short_sha, c.subject),
                }),
            GitWorkbenchTab::Branches | GitWorkbenchTab::Stashes => None,
        };
        if target != self.git.target {
            self.git.diff = None;
            view.diff_hunks.clear();
            view.diff_binary = false;
            view.selected_hunk = 0;
            match &target {
                Some(DiffTarget::File { path, staged }) => {
                    view.diff_title.clone_from(path);
                    view.diff_staged = *staged;
                }
                Some(DiffTarget::Commit { title, .. }) => {
                    view.diff_title.clone_from(title);
                    view.diff_staged = false;
                }
                None => {
                    view.diff_title.clear();
                    view.diff_staged = false;
                    view.focus = GitWorkbenchFocus::List;
                }
            }
        }
        self.git.target.clone_from(&target);
        self.git.diff_request = None;
        if self.offline {
            return;
        }
        self.git.diff_request = match &target {
            Some(DiffTarget::File { path, staged }) => {
                Some(self.hub.request_git_file_diff(path, *staged))
            }
            Some(DiffTarget::Commit { sha, .. }) => Some(self.hub.request_git_commit_diff(sha)),
            None => None,
        };
    }

    /// Keeps the selected hunk on a hunk that exists, and the focus off an empty diff.
    fn settle_hunk_selection(view: &mut GitWorkbenchView) {
        if !view
            .diff_hunks
            .iter()
            .any(|h| h.index == view.selected_hunk)
        {
            view.selected_hunk = view
                .diff_hunks
                .iter()
                .map(|h| h.index)
                .rfind(|i| *i <= view.selected_hunk)
                .or_else(|| view.diff_hunks.first().map(|h| h.index))
                .unwrap_or(0);
        }
        if view.diff_hunks.is_empty() {
            view.focus = GitWorkbenchFocus::List;
        }
    }

    // ----- answers ----------------------------------------------------------------------

    /// Applies every Git Workbench answer that has arrived.
    pub(crate) fn poll_git_workbench(&mut self) {
        let replies = self.hub.poll_git_workbench();
        if replies.is_empty() || self.offline {
            return;
        }
        for reply in replies {
            match reply {
                GitWorkbenchReply::Snapshot { request_id, result } => {
                    self.on_git_snapshot(request_id, result.map(|s| *s));
                }
                GitWorkbenchReply::FileDiff {
                    request_id,
                    path,
                    result,
                    ..
                } => self.on_git_file_diff(request_id, &path, result),
                GitWorkbenchReply::CommitDiff {
                    request_id, result, ..
                } => self.on_git_commit_diff(request_id, result),
                GitWorkbenchReply::Action { action, result, .. } => {
                    self.on_git_action(&action, result);
                }
            }
        }
        self.bump();
    }

    fn on_git_snapshot(
        &mut self,
        request_id: RequestId,
        result: Result<GitWorkbenchSnapshot, String>,
    ) {
        // A newer refresh or action is on its way with fresher lists.
        if self.git.snapshot_request.is_some_and(|r| r > request_id) {
            return;
        }
        let Some(view) = &mut self.git.view else {
            return;
        };
        view.busy = None;
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(e) => {
                *view = GitWorkbenchView {
                    tab: view.tab,
                    show_help: view.show_help,
                    ..GitWorkbenchView::default()
                };
                self.git.root = None;
                self.git.diff = None;
                self.git.target = None;
                self.toast("warning", "Git Workbench", &e);
                return;
            }
        };
        let items = status_items(&snapshot.status);
        let selected_sha = view.log.get(view.selected_index).map(|c| c.sha.clone());
        let selected = match view.tab {
            GitWorkbenchTab::Status => {
                keep_status_selection(&view.status_items, view.selected_index, &items)
            }
            GitWorkbenchTab::Log => selected_sha
                .and_then(|sha| snapshot.log.iter().position(|c| c.sha == sha))
                .unwrap_or(view.selected_index),
            GitWorkbenchTab::Branches | GitWorkbenchTab::Stashes => view.selected_index,
        };
        view.branch = snapshot.branch;
        view.upstream = snapshot.upstream;
        view.ahead = snapshot.ahead;
        view.behind = snapshot.behind;
        view.head_short = snapshot.head_short;
        view.head_subject = snapshot.head_subject;
        view.status_items = items;
        view.branches = snapshot
            .branches
            .into_iter()
            .map(|b| GitBranchView {
                name: b.name,
                is_current: b.is_current,
                is_remote: b.is_remote,
                ahead: b.ahead,
                behind: b.behind,
                subject: b.subject,
            })
            .collect();
        view.log = snapshot
            .log
            .into_iter()
            .map(|c| GitLogView {
                sha: c.sha,
                short_sha: c.short_sha,
                graph: c.graph,
                author: c.author,
                relative_time: c.relative_time,
                refs: c.refs,
                subject: c.subject,
            })
            .collect();
        view.stashes = snapshot
            .stashes
            .into_iter()
            .map(|s| GitStashView {
                index: s.index,
                selector: s.selector,
                branch: s.branch,
                message: s.message,
            })
            .collect();
        view.selected_index = selected.min(view.list_len().saturating_sub(1));
        if let Some(composer) = &mut view.composer {
            composer.staged_count = view
                .status_items
                .iter()
                .filter(|i| i.section == GitSectionKind::Staged)
                .count();
        }
        self.git.root = Some(snapshot.root);
        self.request_selected_diff();
    }

    fn on_git_file_diff(
        &mut self,
        request_id: RequestId,
        path: &str,
        result: Result<ParsedFileDiff, String>,
    ) {
        if self.git.diff_request != Some(request_id) {
            return;
        }
        self.git.diff_request = None;
        let Some(view) = &mut self.git.view else {
            return;
        };
        match result {
            Ok(diff) => {
                view.diff_title.clone_from(&diff.path);
                view.diff_staged = diff.staged;
                view.diff_binary = diff.binary;
                view.diff_hunks = diff.hunks.iter().map(hunk_view).collect();
                let section_staged = |s: GitSectionKind| s == GitSectionKind::Staged;
                if let Some(item) = view
                    .status_items
                    .iter_mut()
                    .find(|i| i.path == diff.path && section_staged(i.section) == diff.staged)
                    && !diff.binary
                {
                    item.added = Some(diff.hunks.iter().map(DiffHunk::added).sum());
                    item.removed = Some(diff.hunks.iter().map(DiffHunk::removed).sum());
                }
                Self::settle_hunk_selection(view);
                self.git.diff = Some(diff);
            }
            Err(e) => {
                view.diff_hunks.clear();
                view.diff_binary = false;
                Self::settle_hunk_selection(view);
                self.git.diff = None;
                self.ws
                    .set_status(Severity::Warning, format!("git diff {path}: {e}"));
            }
        }
    }

    fn on_git_commit_diff(&mut self, request_id: RequestId, result: Result<String, String>) {
        if self.git.diff_request != Some(request_id) {
            return;
        }
        self.git.diff_request = None;
        let Some(view) = &mut self.git.view else {
            return;
        };
        self.git.diff = None;
        view.diff_staged = false;
        view.diff_binary = false;
        match result {
            Ok(show) => view.diff_hunks = commit_hunks(&show),
            Err(e) => {
                view.diff_hunks.clear();
                self.ws
                    .set_status(Severity::Warning, format!("git show: {e}"));
            }
        }
        Self::settle_hunk_selection(view);
    }

    /// An action finished: says how it went and brings the rest of the editor along, so
    /// the sidebar's status, the gutter bars, and the status-bar branch show the result.
    fn on_git_action(&mut self, action: &GitWorkbenchAction, result: Result<String, String>) {
        match result {
            Ok(message) => {
                let (title, detail) = success_toast(action, &message);
                self.toast("success", title, &detail);
            }
            Err(e) => self.toast("error", format!("{} failed", action.label()), e.trim()),
        }
        self.refresh_git_status();
        self.refresh_branch();
        self.refresh_git_gutters();
    }

    /// Asks for the gutter of every open file again: `HEAD` or the index moved.
    fn refresh_git_gutters(&mut self) {
        let open: Vec<_> = self
            .ws
            .buffers()
            .filter_map(|(id, b)| {
                let doc = b.as_text_document()?;
                Some((
                    id,
                    doc.revision(),
                    doc.path()?.to_path_buf(),
                    doc.text().clone(),
                ))
            })
            .collect();
        for (id, revision, path, text) in open {
            self.hub.request_git_gutter(id, revision, &path, &text);
        }
    }

    // ----- commands ---------------------------------------------------------------------

    /// The raw patch of hunk `index` of the diff on screen, when that diff is of the
    /// `staged` side asked for.
    fn hunk_patch(&self, index: usize, staged: bool) -> Option<String> {
        let diff = self.git.diff.as_ref().filter(|d| d.staged == staged)?;
        diff.hunks
            .iter()
            .find(|h| h.index == index)
            .map(|h| h.raw_patch.clone())
    }

    fn select_git_row(&mut self, index: usize) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let index = index.min(view.list_len().saturating_sub(1));
        if view.selected_index != index {
            view.selected_index = index;
            view.selected_hunk = 0;
        }
        self.request_selected_diff();
    }

    /// Opens the selected changed file in the editor, on the selected hunk when the diff
    /// has the keyboard. The workbench closes once the file is open.
    fn open_selected_git_file(&mut self) {
        let Some(view) = &self.git.view else {
            return;
        };
        let Some(item) = view.selected_status() else {
            return;
        };
        let path = self.git_root().join(&item.path);
        let line = (view.focus == GitWorkbenchFocus::Diff)
            .then(|| {
                let diff = self.git.diff.as_ref()?;
                let hunk = diff.hunks.iter().find(|h| h.index == view.selected_hunk)?;
                let changed = hunk
                    .lines
                    .iter()
                    .find(|l| l.kind == DiffLineKind::Added)
                    .and_then(|l| l.new_line);
                Some(changed.unwrap_or(hunk.new_start))
            })
            .flatten();
        match self.open_path(&path) {
            Ok(_) => {
                self.close_git_workbench();
                if let Some(line) = line {
                    self.goto(line.saturating_sub(1) as usize, 0);
                }
            }
            Err(e) => self.toast("warning", "Could not open file", &e),
        }
    }

    fn submit_git_prompt(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let Some(prompt) = view.prompt.take() else {
            return;
        };
        let input = prompt.input.trim().to_owned();
        match prompt.kind {
            GitPromptKind::NewBranch if input.is_empty() => {
                // An empty name keeps the prompt open.
                view.prompt = Some(prompt);
            }
            GitPromptKind::NewBranch => {
                self.run_git_action(GitWorkbenchAction::CreateBranch(input))
            }
            GitPromptKind::StashMessage => self.run_git_action(GitWorkbenchAction::StashPush {
                message: input,
                include_untracked: true,
            }),
            GitPromptKind::ConfirmDiscard { .. } => {
                if let Some(action) = self.git.pending_discard.take() {
                    self.run_git_action(action);
                }
            }
        }
    }

    fn submit_git_commit(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let Some(composer) = &view.composer else {
            return;
        };
        if !composer.can_submit() {
            self.toast("warning", "Commit needs a subject", "");
            return;
        }
        if !composer.amend && composer.staged_count == 0 {
            self.toast(
                "warning",
                "Nothing staged",
                "Stage changes with s or S first",
            );
            return;
        }
        let action = GitWorkbenchAction::Commit {
            subject: composer.subject.trim().to_owned(),
            body: composer.body.trim().to_owned(),
            amend: composer.amend,
        };
        view.composer = None;
        self.run_git_action(action);
    }

    /// Runs one Git Workbench action.
    pub(crate) fn git_command(&mut self, cmd: GitWorkbenchCmd) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        match cmd {
            GitWorkbenchCmd::Close => self.close_git_workbench(),
            GitWorkbenchCmd::SwitchTab(tab) => {
                if view.tab != tab {
                    view.tab = tab;
                    view.selected_index = 0;
                    view.selected_hunk = 0;
                    view.focus = GitWorkbenchFocus::List;
                }
                self.request_selected_diff();
            }
            GitWorkbenchCmd::SetFocus(focus) => view.focus = focus,
            GitWorkbenchCmd::SelectIndex(index) => self.select_git_row(index),
            GitWorkbenchCmd::SelectHunk(index) => {
                if view.diff_hunks.iter().any(|h| h.index == index) {
                    view.selected_hunk = index;
                }
            }
            GitWorkbenchCmd::Move(delta) => {
                let step = |at: usize, len: usize| {
                    let moved = i64::try_from(at).unwrap_or(i64::MAX) + i64::from(delta);
                    usize::try_from(moved.max(0))
                        .unwrap_or(0)
                        .min(len.saturating_sub(1))
                };
                if view.focus == GitWorkbenchFocus::Diff && !view.diff_hunks.is_empty() {
                    let at = view
                        .diff_hunks
                        .iter()
                        .position(|h| h.index == view.selected_hunk)
                        .unwrap_or(0);
                    view.selected_hunk = view.diff_hunks[step(at, view.diff_hunks.len())].index;
                } else {
                    let index = step(view.selected_index, view.list_len());
                    self.select_git_row(index);
                }
            }
            GitWorkbenchCmd::StageSelected => {
                if let Some(item) = view.selected_status()
                    && item.section != GitSectionKind::Staged
                {
                    let path = item.path.clone();
                    self.run_git_action(GitWorkbenchAction::StageFile(path));
                }
            }
            GitWorkbenchCmd::UnstageSelected => {
                if let Some(item) = view.selected_status()
                    && item.section == GitSectionKind::Staged
                {
                    let path = item.path.clone();
                    self.run_git_action(GitWorkbenchAction::UnstageFile(path));
                }
            }
            GitWorkbenchCmd::StageAll => self.run_git_action(GitWorkbenchAction::StageAll),
            GitWorkbenchCmd::UnstageAll => self.run_git_action(GitWorkbenchAction::UnstageAll),
            GitWorkbenchCmd::StageHunk(index) => {
                if let Some(patch) = self.hunk_patch(index, false) {
                    self.run_git_action(GitWorkbenchAction::StageHunk(patch));
                }
            }
            GitWorkbenchCmd::UnstageHunk(index) => {
                if let Some(patch) = self.hunk_patch(index, true) {
                    self.run_git_action(GitWorkbenchAction::UnstageHunk(patch));
                }
            }
            GitWorkbenchCmd::RequestDiscard => {
                // A staged change has nothing to discard in the working tree: unstage it.
                if let Some(item) = view.selected_status()
                    && item.section != GitSectionKind::Staged
                {
                    self.git.pending_discard = Some(GitWorkbenchAction::DiscardFile {
                        path: item.path.clone(),
                        untracked: item.section == GitSectionKind::Untracked,
                    });
                    view.prompt = Some(GitPromptState {
                        kind: GitPromptKind::ConfirmDiscard {
                            label: item.path.clone(),
                            is_hunk: false,
                        },
                        input: String::new(),
                    });
                }
            }
            GitWorkbenchCmd::RequestDiscardHunk(index) => {
                let label = view
                    .diff_hunks
                    .iter()
                    .find(|h| h.index == index)
                    .map(|h| format!("{} {}", view.diff_title, h.header));
                if let (Some(label), Some(patch)) = (label, self.hunk_patch(index, false)) {
                    self.git.pending_discard = Some(GitWorkbenchAction::DiscardHunk(patch));
                    if let Some(view) = &mut self.git.view {
                        view.prompt = Some(GitPromptState {
                            kind: GitPromptKind::ConfirmDiscard {
                                label,
                                is_hunk: true,
                            },
                            input: String::new(),
                        });
                    }
                }
            }
            GitWorkbenchCmd::ConfirmDiscard => {
                if matches!(
                    view.prompt.as_ref().map(|p| &p.kind),
                    Some(GitPromptKind::ConfirmDiscard { .. })
                ) {
                    self.submit_git_prompt();
                }
            }
            GitWorkbenchCmd::OpenSelectedInEditor => self.open_selected_git_file(),
            GitWorkbenchCmd::OpenCommitComposer => {
                view.prompt = None;
                view.composer = Some(GitCommitComposer {
                    staged_count: view.staged_count(),
                    ..GitCommitComposer::default()
                });
            }
            GitWorkbenchCmd::ToggleAmend => {
                if let Some(composer) = &mut view.composer {
                    composer.amend = !composer.amend;
                    // Amending starts from the message it replaces.
                    if composer.amend && composer.subject.is_empty() {
                        composer.subject.clone_from(&view.head_subject);
                    }
                }
            }
            GitWorkbenchCmd::ComposerFocusBody(body) => {
                if let Some(composer) = &mut view.composer {
                    composer.focus_body = body;
                }
            }
            GitWorkbenchCmd::ComposerSubject(text) => {
                if let Some(composer) = &mut view.composer {
                    composer.subject = text.replace(['\n', '\r'], " ");
                }
            }
            GitWorkbenchCmd::ComposerBody(text) => {
                if let Some(composer) = &mut view.composer {
                    composer.body = text;
                }
            }
            GitWorkbenchCmd::CommitSubmit => self.submit_git_commit(),
            GitWorkbenchCmd::CommitCancel => view.composer = None,
            GitWorkbenchCmd::Fetch => self.run_git_action(GitWorkbenchAction::Fetch),
            GitWorkbenchCmd::Pull => self.run_git_action(GitWorkbenchAction::Pull),
            GitWorkbenchCmd::Push => self.run_git_action(GitWorkbenchAction::Push {
                force_with_lease: false,
            }),
            GitWorkbenchCmd::OpenNewBranch => {
                view.composer = None;
                view.prompt = Some(GitPromptState {
                    kind: GitPromptKind::NewBranch,
                    input: String::new(),
                });
            }
            GitWorkbenchCmd::CheckoutBranch(name) => {
                self.run_git_action(GitWorkbenchAction::CheckoutBranch(name));
            }
            GitWorkbenchCmd::DeleteBranch(name) => {
                self.run_git_action(GitWorkbenchAction::DeleteBranch { name, force: false });
            }
            GitWorkbenchCmd::OpenStashPush => {
                view.composer = None;
                view.prompt = Some(GitPromptState {
                    kind: GitPromptKind::StashMessage,
                    input: String::new(),
                });
            }
            GitWorkbenchCmd::StashApply(index) => {
                self.run_git_action(GitWorkbenchAction::StashApply(index));
            }
            GitWorkbenchCmd::StashPop(index) => {
                self.run_git_action(GitWorkbenchAction::StashPop(index));
            }
            GitWorkbenchCmd::StashDrop(index) => {
                self.run_git_action(GitWorkbenchAction::StashDrop(index));
            }
            GitWorkbenchCmd::PromptInput(text) => {
                if let Some(prompt) = &mut view.prompt {
                    prompt.input = text;
                }
            }
            GitWorkbenchCmd::PromptSubmit => self.submit_git_prompt(),
            GitWorkbenchCmd::PromptCancel => {
                view.prompt = None;
                self.git.pending_discard = None;
            }
            GitWorkbenchCmd::ToggleHelp => view.show_help = !view.show_help,
            GitWorkbenchCmd::Refresh => {
                if !self.offline {
                    view.busy = Some("Refreshing…".to_owned());
                }
                self.request_git_snapshot();
            }
        }
        self.bump();
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    fn item(path: &str, section: GitSectionKind) -> GitStatusItem {
        GitStatusItem {
            path: path.to_owned(),
            status: "M".to_owned(),
            section,
            added: None,
            removed: None,
        }
    }

    #[test]
    fn staging_the_selected_file_moves_on_to_the_next_one() {
        use GitSectionKind::{Staged, Unstaged, Untracked};
        let old = [item("a", Staged), item("b", Unstaged), item("c", Unstaged)];
        // `b` was staged: the selection moves to `c`, the next file still to stage.
        let new = [item("a", Staged), item("b", Staged), item("c", Unstaged)];
        assert_eq!(keep_status_selection(&old, 1, &new), 2);
        // The same file stays selected when it is still listed.
        assert_eq!(keep_status_selection(&old, 2, &new), 2);
        // The last file went away: the one before it takes the selection.
        let new = [item("a", Staged), item("b", Unstaged)];
        assert_eq!(keep_status_selection(&old, 2, &new), 1);
        // Nothing in common: the index is clamped.
        let new = [item("z", Untracked)];
        assert_eq!(keep_status_selection(&old, 2, &new), 0);
        assert_eq!(keep_status_selection(&old, 1, &[]), 0);
    }

    #[test]
    fn commit_patches_become_hunks_that_name_their_file() {
        let show = "\
commit 1c75a8f
Author: Ada <ada@example.com>

    Rework the parser

    diff --git is only a file boundary in the first column.
---
 src/a.rs | 2 +-
 b.txt    | 1 +

diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,2 @@ fn main()
 keep
-old
+new
diff --git a/b.txt b/b.txt
new file mode 100644
index 000..333
--- /dev/null
+++ b/b.txt
@@ -0,0 +1 @@
+hello
";
        let hunks = commit_hunks(show);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].index, 0);
        assert_eq!(hunks[0].header, "@@ -1,2 +1,2 @@ src/a.rs · fn main()");
        assert_eq!((hunks[0].added, hunks[0].removed), (1, 1));
        assert_eq!(hunks[0].lines.len(), 3, "the @@ line is the card header");
        assert_eq!(hunks[1].index, 1);
        assert_eq!(hunks[1].header, "@@ -0,0 +1 @@ b.txt");
        assert_eq!(hunks[1].lines[0].text, "hello");
    }
}
