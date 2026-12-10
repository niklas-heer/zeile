//! [`GitWorkbenchWorker`]: Git workbench queries and actions on a background
//! thread.
//!
//! Jobs run one at a time and are answered in request order, so a stage
//! followed by a commit can never race. Every action reply is followed by a
//! fresh [`GitWorkbenchSnapshot`] with the same request id. Consecutive
//! snapshot requests that pile up while the worker is busy share one load.
//!
//! The worker thread is never joined on shutdown while it is busy: a slow
//! `git push` must not delay quitting. It exits once its queue closes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::Waker;
use crate::git::{
    GitWorkbenchSnapshot, ParsedFileDiff, checkout_branch, commit_diff, commit_with_options,
    create_branch, delete_branch, discard_file, discard_hunk, file_diff_parsed, git_fetch,
    git_pull, git_push, git_repo_root, git_stage, git_unstage, load_workbench_snapshot, stage_all,
    stage_hunk, stash_apply, stash_drop, stash_pop, stash_push_with_options, unstage_all,
    unstage_hunk,
};
use crate::hub::RequestId;

/// How many log entries a snapshot loads until a request says otherwise.
pub const DEFAULT_WORKBENCH_LOG_LIMIT: usize = 200;

const NOT_A_REPO: &str = "not a git repository";

/// A Git workbench mutation. Paths are relative to the repository top level.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GitWorkbenchAction {
    /// Stages a whole file, including deletions.
    StageFile(String),
    /// Unstages a whole file.
    UnstageFile(String),
    /// Stages a [`crate::git::DiffHunk::raw_patch`] of an unstaged diff.
    StageHunk(String),
    /// Unstages a [`crate::git::DiffHunk::raw_patch`] of a staged diff.
    UnstageHunk(String),
    /// Reverts a [`crate::git::DiffHunk::raw_patch`] of an unstaged diff in
    /// the working tree.
    DiscardHunk(String),
    StageAll,
    UnstageAll,
    DiscardFile {
        path: String,
        untracked: bool,
    },
    Commit {
        subject: String,
        body: String,
        amend: bool,
    },
    CheckoutBranch(String),
    CreateBranch(String),
    DeleteBranch {
        name: String,
        force: bool,
    },
    Fetch,
    Pull,
    Push {
        force_with_lease: bool,
    },
    StashPush {
        message: String,
        include_untracked: bool,
    },
    StashApply(usize),
    StashPop(usize),
    StashDrop(usize),
}

impl GitWorkbenchAction {
    /// A short human label, such as `Stage hunk` or `Push`.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::StageFile(p) => format!("Stage {p}"),
            Self::UnstageFile(p) => format!("Unstage {p}"),
            Self::StageHunk(_) => "Stage hunk".to_owned(),
            Self::UnstageHunk(_) => "Unstage hunk".to_owned(),
            Self::DiscardHunk(_) => "Discard hunk".to_owned(),
            Self::StageAll => "Stage all".to_owned(),
            Self::UnstageAll => "Unstage all".to_owned(),
            Self::DiscardFile { path, .. } => format!("Discard {path}"),
            Self::Commit { amend: true, .. } => "Amend".to_owned(),
            Self::Commit { .. } => "Commit".to_owned(),
            Self::CheckoutBranch(b) => format!("Checkout {b}"),
            Self::CreateBranch(b) => format!("Create branch {b}"),
            Self::DeleteBranch { name, .. } => format!("Delete branch {name}"),
            Self::Fetch => "Fetch".to_owned(),
            Self::Pull => "Pull".to_owned(),
            Self::Push {
                force_with_lease: true,
            } => "Force push (with lease)".to_owned(),
            Self::Push { .. } => "Push".to_owned(),
            Self::StashPush { .. } => "Stash".to_owned(),
            Self::StashApply(i) => format!("Apply stash@{{{i}}}"),
            Self::StashPop(i) => format!("Pop stash@{{{i}}}"),
            Self::StashDrop(i) => format!("Drop stash@{{{i}}}"),
        }
    }

    /// True for actions that talk to a remote and may take a while.
    #[must_use]
    pub const fn is_network(&self) -> bool {
        matches!(self, Self::Fetch | Self::Pull | Self::Push { .. })
    }

    /// Runs the action in `repo`. `Ok` carries git's message, the new `HEAD`
    /// hash for commits, or a short summary.
    ///
    /// # Errors
    ///
    /// Git's error message, or a validation error.
    pub fn run(&self, repo: &Path) -> Result<String, String> {
        let done = |what: &'static str| move |()| what.to_owned();
        match self {
            Self::StageFile(p) => git_stage(repo, p).map(done("Staged")),
            Self::UnstageFile(p) => git_unstage(repo, p).map(done("Unstaged")),
            Self::StageHunk(patch) => stage_hunk(repo, patch).map(done("Staged hunk")),
            Self::UnstageHunk(patch) => unstage_hunk(repo, patch).map(done("Unstaged hunk")),
            Self::DiscardHunk(patch) => discard_hunk(repo, patch).map(done("Discarded hunk")),
            Self::StageAll => stage_all(repo).map(done("Staged all changes")),
            Self::UnstageAll => unstage_all(repo).map(done("Unstaged all changes")),
            Self::DiscardFile { path, untracked } => {
                discard_file(repo, path, *untracked).map(done("Discarded changes"))
            }
            Self::Commit {
                subject,
                body,
                amend,
            } => commit_with_options(repo, subject, body, *amend),
            Self::CheckoutBranch(b) => checkout_branch(repo, b),
            Self::CreateBranch(b) => create_branch(repo, b),
            Self::DeleteBranch { name, force } => delete_branch(repo, name, *force),
            Self::Fetch => git_fetch(repo),
            Self::Pull => git_pull(repo),
            Self::Push { force_with_lease } => git_push(repo, *force_with_lease),
            Self::StashPush {
                message,
                include_untracked,
            } => stash_push_with_options(repo, message, *include_untracked),
            Self::StashApply(i) => stash_apply(repo, *i),
            Self::StashPop(i) => stash_pop(repo, *i),
            Self::StashDrop(i) => stash_drop(repo, *i),
        }
    }
}

/// A result from a [`GitWorkbenchWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitWorkbenchReply {
    /// A workbench snapshot, for a snapshot request or after an action.
    /// Boxed, as snapshots are much larger than the other replies.
    Snapshot {
        request_id: RequestId,
        result: Result<Box<GitWorkbenchSnapshot>, String>,
    },
    FileDiff {
        request_id: RequestId,
        path: String,
        staged: bool,
        result: Result<ParsedFileDiff, String>,
    },
    CommitDiff {
        request_id: RequestId,
        rev: String,
        result: Result<String, String>,
    },
    /// An action finished; a [`GitWorkbenchReply::Snapshot`] with the same
    /// request id follows.
    Action {
        request_id: RequestId,
        action: GitWorkbenchAction,
        result: Result<String, String>,
    },
}

impl GitWorkbenchReply {
    /// The request this reply answers.
    #[must_use]
    pub const fn request_id(&self) -> RequestId {
        match self {
            Self::Snapshot { request_id, .. }
            | Self::FileDiff { request_id, .. }
            | Self::CommitDiff { request_id, .. }
            | Self::Action { request_id, .. } => *request_id,
        }
    }
}

enum Job {
    Snapshot {
        id: RequestId,
        log_limit: usize,
    },
    FileDiff {
        id: RequestId,
        path: String,
        staged: bool,
    },
    CommitDiff {
        id: RequestId,
        rev: String,
    },
    Action {
        id: RequestId,
        action: GitWorkbenchAction,
        log_limit: usize,
    },
}

/// Runs Git workbench jobs on one background thread. See the module docs.
pub struct GitWorkbenchWorker {
    tx: Option<Sender<Job>>,
    replies: Receiver<GitWorkbenchReply>,
    next: AtomicU64,
    log_limit: AtomicUsize,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for GitWorkbenchWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitWorkbenchWorker")
            .field("running", &self.tx.is_some())
            .finish_non_exhaustive()
    }
}

struct WorkerState {
    workspace_root: PathBuf,
    repo: Option<PathBuf>,
    reply_tx: Sender<GitWorkbenchReply>,
    waker: Option<Waker>,
    /// Snapshot requests waiting for the next load.
    pending: Vec<RequestId>,
}

impl WorkerState {
    fn send(&self, reply: GitWorkbenchReply) -> bool {
        let ok = self.reply_tx.send(reply).is_ok();
        if let Some(w) = &self.waker {
            w();
        }
        ok
    }

    /// The repository, found again while the workspace is not one yet (a
    /// later `git init` is picked up).
    fn repo(&mut self) -> Option<PathBuf> {
        if self.repo.is_none() {
            self.repo = git_repo_root(&self.workspace_root);
        }
        self.repo.clone()
    }

    /// Loads one snapshot and answers every pending snapshot request.
    fn flush_snapshot(&mut self, log_limit: usize) -> bool {
        let result = match self.repo() {
            Some(repo) => load_workbench_snapshot(&repo, log_limit).map(Box::new),
            None => Err(NOT_A_REPO.to_owned()),
        };
        let mut alive = true;
        for request_id in std::mem::take(&mut self.pending) {
            alive &= self.send(GitWorkbenchReply::Snapshot {
                request_id,
                result: result.clone(),
            });
        }
        alive
    }

    fn run_batch(&mut self, batch: Vec<Job>) -> bool {
        let mut alive = true;
        // Consecutive snapshot requests share one load; any other job
        // answers them first, so replies keep request order.
        let mut pending_limit = None;
        for job in batch {
            if !matches!(job, Job::Snapshot { .. })
                && let Some(limit) = pending_limit.take()
            {
                alive &= self.flush_snapshot(limit);
            }
            match job {
                Job::Snapshot { id, log_limit } => {
                    self.pending.push(id);
                    pending_limit = Some(log_limit);
                }
                Job::FileDiff { id, path, staged } => {
                    let result = match self.repo() {
                        Some(repo) => file_diff_parsed(&repo, &path, staged),
                        None => Err(NOT_A_REPO.to_owned()),
                    };
                    alive &= self.send(GitWorkbenchReply::FileDiff {
                        request_id: id,
                        path,
                        staged,
                        result,
                    });
                }
                Job::CommitDiff { id, rev } => {
                    let result = match self.repo() {
                        Some(repo) => commit_diff(&repo, &rev),
                        None => Err(NOT_A_REPO.to_owned()),
                    };
                    alive &= self.send(GitWorkbenchReply::CommitDiff {
                        request_id: id,
                        rev,
                        result,
                    });
                }
                Job::Action {
                    id,
                    action,
                    log_limit,
                } => {
                    let result = match self.repo() {
                        Some(repo) => action.run(&repo),
                        None => Err(NOT_A_REPO.to_owned()),
                    };
                    alive &= self.send(GitWorkbenchReply::Action {
                        request_id: id,
                        action,
                        result,
                    });
                    self.pending.push(id);
                    alive &= self.flush_snapshot(log_limit);
                }
            }
        }
        if let Some(limit) = pending_limit {
            alive &= self.flush_snapshot(limit);
        }
        alive
    }
}

impl GitWorkbenchWorker {
    /// Starts the worker for the repository containing `workspace_root`.
    /// `waker` runs whenever a reply is ready.
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>, waker: Option<Waker>) -> Self {
        let workspace_root = workspace_root.into();
        let (tx, rx) = mpsc::channel::<Job>();
        let (reply_tx, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("zeile-git-workbench".to_owned())
            .spawn(move || {
                let mut state = WorkerState {
                    workspace_root,
                    repo: None,
                    reply_tx,
                    waker,
                    pending: Vec::new(),
                };
                while let Ok(first) = rx.recv() {
                    let mut batch = vec![first];
                    batch.extend(rx.try_iter());
                    if !state.run_batch(batch) {
                        break;
                    }
                }
            })
            .ok();
        Self {
            tx: thread.as_ref().map(|_| tx),
            replies,
            next: AtomicU64::new(1),
            log_limit: AtomicUsize::new(DEFAULT_WORKBENCH_LOG_LIMIT),
            thread,
        }
    }

    fn submit(&self, job: impl FnOnce(RequestId) -> Job) -> RequestId {
        let id = RequestId(self.next.fetch_add(1, Ordering::Relaxed));
        if let Some(tx) = &self.tx {
            let _ = tx.send(job(id));
        }
        id
    }

    /// Requests a snapshot with the newest `log_limit` commits. Later action
    /// snapshots use the same limit.
    pub fn request_snapshot(&self, log_limit: usize) -> RequestId {
        self.log_limit.store(log_limit, Ordering::Relaxed);
        self.submit(|id| Job::Snapshot { id, log_limit })
    }

    /// Requests the parsed diff of `rel_path` (see
    /// [`file_diff_parsed`](crate::git::file_diff_parsed)).
    pub fn request_file_diff(&self, rel_path: &str, staged: bool) -> RequestId {
        self.submit(|id| Job::FileDiff {
            id,
            path: rel_path.to_owned(),
            staged,
        })
    }

    /// Requests `git show` of one commit (see
    /// [`commit_diff`](crate::git::commit_diff)).
    pub fn request_commit_diff(&self, rev: &str) -> RequestId {
        self.submit(|id| Job::CommitDiff {
            id,
            rev: rev.to_owned(),
        })
    }

    /// Queues `action`; its reply is followed by a snapshot.
    pub fn request_action(&self, action: GitWorkbenchAction) -> RequestId {
        let log_limit = self.log_limit.load(Ordering::Relaxed);
        self.submit(|id| Job::Action {
            id,
            action,
            log_limit,
        })
    }

    /// Every reply available now, in order, without blocking.
    #[must_use]
    pub fn poll(&self) -> Vec<GitWorkbenchReply> {
        self.replies.try_iter().collect()
    }

    /// Stops accepting work. The thread is joined only when it is already
    /// idle; a busy thread finishes its current job and exits on its own.
    /// Idempotent.
    pub fn shutdown(&mut self) {
        self.tx = None;
        if let Some(handle) = self.thread.take()
            && handle.is_finished()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for GitWorkbenchWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
