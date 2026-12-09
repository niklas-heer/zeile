//! [`ServiceHub`]: background workers behind one non-blocking reply queue.
//!
//! The hub owns a syntax worker, a search worker, a Git worker, an optional
//! file watcher, and any number of LSP clients. Requests return immediately;
//! results arrive through [`ServiceHub::poll_replies`]. Buffer-bound replies
//! carry the `(BufferId, Revision)` they were computed against so the caller
//! can drop stale results.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use zeile_core::{BufferId, DocumentText, LanguageId, Revision, TreeSitterEdit};

use crate::Waker;
use crate::git::{
    GitDiffOutput, GitStatusItem, GutterChange, compute_gutter_diff, git_commit, git_diff_file,
    git_head_file, git_repo_root, git_stage, git_status, git_unstage,
};
use crate::lsp::{LspClient, LspEvent, LspServerConfig, default_server_for_language};
use crate::search::{FileIndex, PickerCandidate, SearchHit, workspace_grep};
use crate::syntax::{ExtractedSymbol, SyntaxEngine, SyntaxSpan};
use crate::watcher::{DEFAULT_DEBOUNCE, WatchEvent, WorkspaceWatcher};

/// Identifies a non-buffer request made through the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct RequestId(pub u64);

/// A Git mutation performed by the hub.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GitOp {
    Stage(String),
    Unstage(String),
    Commit(String),
}

/// A result delivered by [`ServiceHub::poll_replies`].
#[derive(Debug, Clone, PartialEq)]
pub enum ServiceReply {
    /// The syntax tree for the buffer is up to date with `revision`.
    SyntaxReady {
        buffer_id: BufferId,
        revision: Revision,
        language: LanguageId,
    },
    Highlights {
        buffer_id: BufferId,
        revision: Revision,
        line_range: Range<usize>,
        spans: BTreeMap<usize, Vec<SyntaxSpan>>,
    },
    Symbols {
        buffer_id: BufferId,
        revision: Revision,
        symbols: Vec<ExtractedSymbol>,
    },
    GitGutter {
        buffer_id: BufferId,
        revision: Revision,
        changes: BTreeMap<usize, GutterChange>,
    },
    FileIndex {
        request_id: RequestId,
        file_count: usize,
        truncated: bool,
    },
    Picker {
        request_id: RequestId,
        query: String,
        candidates: Vec<PickerCandidate>,
    },
    Grep {
        request_id: RequestId,
        pattern: String,
        result: Result<Vec<SearchHit>, String>,
    },
    GitStatus {
        request_id: RequestId,
        result: Result<Vec<GitStatusItem>, String>,
    },
    GitDiff {
        request_id: RequestId,
        result: Result<GitDiffOutput, String>,
    },
    /// A stage/unstage/commit finished. `Ok` carries the new `HEAD` hash for
    /// commits and an empty string otherwise. A [`ServiceReply::GitStatus`]
    /// with the same request id follows.
    GitOp {
        request_id: RequestId,
        op: GitOp,
        result: Result<String, String>,
    },
    FileChanged(WatchEvent),
    Lsp {
        language: LanguageId,
        event: LspEvent,
    },
    /// A service failed to start or a worker reported a problem.
    Error(String),
}

impl ServiceReply {
    /// The buffer and revision a buffer-bound reply was computed against.
    #[must_use]
    pub fn buffer_tag(&self) -> Option<(BufferId, Revision)> {
        match self {
            Self::SyntaxReady {
                buffer_id,
                revision,
                ..
            }
            | Self::Highlights {
                buffer_id,
                revision,
                ..
            }
            | Self::Symbols {
                buffer_id,
                revision,
                ..
            }
            | Self::GitGutter {
                buffer_id,
                revision,
                ..
            } => Some((*buffer_id, *revision)),
            _ => None,
        }
    }

    /// The request id of a request-bound reply.
    #[must_use]
    pub fn request_id(&self) -> Option<RequestId> {
        match self {
            Self::FileIndex { request_id, .. }
            | Self::Picker { request_id, .. }
            | Self::Grep { request_id, .. }
            | Self::GitStatus { request_id, .. }
            | Self::GitDiff { request_id, .. }
            | Self::GitOp { request_id, .. } => Some(*request_id),
            _ => None,
        }
    }
}

/// How to start a [`ServiceHub`].
#[derive(Clone)]
pub struct ServiceHubConfig {
    pub workspace_root: PathBuf,
    /// Start a recursive file watcher on the workspace root.
    pub watch: bool,
    pub watch_debounce: Duration,
    /// Runs whenever a reply becomes available (e.g. to wake the UI loop).
    pub waker: Option<Waker>,
}

impl std::fmt::Debug for ServiceHubConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceHubConfig")
            .field("workspace_root", &self.workspace_root)
            .field("watch", &self.watch)
            .field("watch_debounce", &self.watch_debounce)
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl ServiceHubConfig {
    /// Defaults: no watcher, no waker.
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            watch: false,
            watch_debounce: DEFAULT_DEBOUNCE,
            waker: None,
        }
    }
}

#[derive(Clone)]
struct ReplySink {
    tx: Sender<ServiceReply>,
    waker: Option<Waker>,
}

impl ReplySink {
    fn send(&self, reply: ServiceReply) -> bool {
        let ok = self.tx.send(reply).is_ok();
        if let Some(w) = &self.waker {
            w();
        }
        ok
    }
}

/// Receives the first job blocking, then every job already queued.
fn recv_batch<T>(rx: &Receiver<T>) -> Option<Vec<T>> {
    let first = rx.recv().ok()?;
    let mut batch = vec![first];
    batch.extend(rx.try_iter());
    Some(batch)
}

// ----- syntax worker --------------------------------------------------------

enum SyntaxJob {
    Open {
        buffer_id: BufferId,
        revision: Revision,
        language: LanguageId,
        doc: DocumentText,
    },
    Edit {
        buffer_id: BufferId,
        revision: Revision,
        edits: Vec<TreeSitterEdit>,
        doc: DocumentText,
    },
    Close(BufferId),
    Highlight(BufferId, Range<usize>),
    Symbols(BufferId),
}

fn syntax_worker(rx: &Receiver<SyntaxJob>, sink: &ReplySink) {
    let mut engine = SyntaxEngine::new();
    let mut docs: HashMap<BufferId, DocumentText> = HashMap::new();
    while let Some(batch) = recv_batch(rx) {
        let mut ready: Vec<BufferId> = Vec::new();
        let mut highlights: Vec<(BufferId, Range<usize>)> = Vec::new();
        let mut symbols: Vec<BufferId> = Vec::new();
        for job in batch {
            match job {
                SyntaxJob::Open {
                    buffer_id,
                    revision,
                    language,
                    doc,
                } => {
                    engine.parse(buffer_id, language, revision, &doc);
                    docs.insert(buffer_id, doc);
                    ready.push(buffer_id);
                }
                SyntaxJob::Edit {
                    buffer_id,
                    revision,
                    edits,
                    doc,
                } => {
                    if engine.apply_edits(buffer_id, revision, &edits, &doc) {
                        docs.insert(buffer_id, doc);
                        ready.push(buffer_id);
                    }
                }
                SyntaxJob::Close(buffer_id) => {
                    engine.remove(buffer_id);
                    docs.remove(&buffer_id);
                }
                SyntaxJob::Highlight(buffer_id, lines) => {
                    // The latest viewport per buffer wins.
                    highlights.retain(|(b, _)| *b != buffer_id);
                    highlights.push((buffer_id, lines));
                }
                SyntaxJob::Symbols(buffer_id) => symbols.push(buffer_id),
            }
        }
        let mut seen = HashSet::new();
        for buffer_id in ready.into_iter().rev() {
            if !seen.insert(buffer_id) {
                continue;
            }
            if let (Some(revision), Some(language)) =
                (engine.revision(buffer_id), engine.language(buffer_id))
            {
                sink.send(ServiceReply::SyntaxReady {
                    buffer_id,
                    revision,
                    language,
                });
            }
        }
        for (buffer_id, lines) in highlights {
            let (Some(doc), Some(revision)) = (docs.get(&buffer_id), engine.revision(buffer_id))
            else {
                continue;
            };
            let spans = engine.highlight_range(buffer_id, doc, lines.clone());
            sink.send(ServiceReply::Highlights {
                buffer_id,
                revision,
                line_range: lines,
                spans,
            });
        }
        let mut seen = HashSet::new();
        for buffer_id in symbols {
            if !seen.insert(buffer_id) {
                continue;
            }
            let (Some(doc), Some(revision)) = (docs.get(&buffer_id), engine.revision(buffer_id))
            else {
                continue;
            };
            sink.send(ServiceReply::Symbols {
                buffer_id,
                revision,
                symbols: engine.extract_symbols(buffer_id, doc),
            });
        }
    }
}

// ----- search worker --------------------------------------------------------

enum SearchJob {
    Index(RequestId),
    Picker {
        request_id: RequestId,
        query: String,
        limit: usize,
    },
    Grep {
        request_id: RequestId,
        pattern: String,
        max_hits: usize,
    },
}

fn search_worker(root: &Path, rx: &Receiver<SearchJob>, sink: &ReplySink) {
    let mut index: Option<FileIndex> = None;
    while let Some(batch) = recv_batch(rx) {
        // Only the newest picker query in a batch is worth answering.
        let last_picker = batch
            .iter()
            .rposition(|j| matches!(j, SearchJob::Picker { .. }));
        for (i, job) in batch.into_iter().enumerate() {
            match job {
                SearchJob::Index(request_id) => {
                    let built = FileIndex::build(root);
                    sink.send(ServiceReply::FileIndex {
                        request_id,
                        file_count: built.len(),
                        truncated: built.truncated(),
                    });
                    index = Some(built);
                }
                SearchJob::Picker {
                    request_id,
                    query,
                    limit,
                } => {
                    if Some(i) != last_picker {
                        continue;
                    }
                    let idx = index.get_or_insert_with(|| FileIndex::build(root));
                    let candidates = idx.fuzzy_filter(&query, limit);
                    sink.send(ServiceReply::Picker {
                        request_id,
                        query,
                        candidates,
                    });
                }
                SearchJob::Grep {
                    request_id,
                    pattern,
                    max_hits,
                } => {
                    let result = workspace_grep(root, &pattern, max_hits);
                    sink.send(ServiceReply::Grep {
                        request_id,
                        pattern,
                        result,
                    });
                }
            }
        }
    }
}

// ----- git worker -----------------------------------------------------------

enum GitJob {
    Status(RequestId),
    Diff {
        request_id: RequestId,
        path: PathBuf,
        staged: bool,
    },
    Gutter {
        buffer_id: BufferId,
        revision: Revision,
        path: PathBuf,
        doc: DocumentText,
    },
    Op {
        request_id: RequestId,
        op: GitOpRequest,
    },
    Refresh,
}

enum GitOpRequest {
    Stage(PathBuf),
    Unstage(PathBuf),
    Commit(String),
}

/// `path` relative to `repo` with `/` separators. Relative inputs are taken
/// as already repository-relative.
fn repo_relative(repo: &Path, path: &Path) -> String {
    let rel = if path.is_absolute() {
        path.strip_prefix(repo)
            .map(Path::to_path_buf)
            .ok()
            .or_else(|| {
                let canon_repo = repo.canonicalize().ok()?;
                let canon = path.canonicalize().ok().or_else(|| {
                    Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
                })?;
                canon.strip_prefix(canon_repo).ok().map(Path::to_path_buf)
            })
            .unwrap_or_else(|| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn git_worker(workspace_root: &Path, rx: &Receiver<GitJob>, sink: &ReplySink) {
    const NO_REPO: &str = "not a git repository";
    let repo = git_repo_root(workspace_root);
    let mut head_cache: HashMap<String, Option<String>> = HashMap::new();
    let status = |repo: Option<&Path>| match repo {
        Some(r) => git_status(r),
        None => Err(NO_REPO.to_owned()),
    };
    while let Some(batch) = recv_batch(rx) {
        // Only the newest gutter request per buffer matters.
        let mut last_gutter: HashMap<BufferId, usize> = HashMap::new();
        for (i, job) in batch.iter().enumerate() {
            if let GitJob::Gutter { buffer_id, .. } = job {
                last_gutter.insert(*buffer_id, i);
            }
        }
        for (i, job) in batch.into_iter().enumerate() {
            match job {
                GitJob::Status(request_id) => {
                    sink.send(ServiceReply::GitStatus {
                        request_id,
                        result: status(repo.as_deref()),
                    });
                }
                GitJob::Diff {
                    request_id,
                    path,
                    staged,
                } => {
                    let result = match &repo {
                        Some(r) => git_diff_file(r, &repo_relative(r, &path), staged),
                        None => Err(NO_REPO.to_owned()),
                    };
                    sink.send(ServiceReply::GitDiff { request_id, result });
                }
                GitJob::Gutter {
                    buffer_id,
                    revision,
                    path,
                    doc,
                } => {
                    if last_gutter.get(&buffer_id) != Some(&i) {
                        continue;
                    }
                    let changes = repo
                        .as_deref()
                        .and_then(|r| {
                            let rel = repo_relative(r, &path);
                            head_cache
                                .entry(rel.clone())
                                .or_insert_with(|| git_head_file(r, &rel))
                                .clone()
                        })
                        .map(|base| compute_gutter_diff(&base, &doc.to_string()))
                        .unwrap_or_default();
                    sink.send(ServiceReply::GitGutter {
                        buffer_id,
                        revision,
                        changes,
                    });
                }
                GitJob::Op { request_id, op } => {
                    let (op, result) = match (&repo, op) {
                        (Some(r), GitOpRequest::Stage(p)) => {
                            let rel = repo_relative(r, &p);
                            (
                                GitOp::Stage(rel.clone()),
                                git_stage(r, &rel).map(|()| String::new()),
                            )
                        }
                        (Some(r), GitOpRequest::Unstage(p)) => {
                            let rel = repo_relative(r, &p);
                            (
                                GitOp::Unstage(rel.clone()),
                                git_unstage(r, &rel).map(|()| String::new()),
                            )
                        }
                        (Some(r), GitOpRequest::Commit(msg)) => {
                            head_cache.clear();
                            let result = git_commit(r, &msg);
                            (GitOp::Commit(msg), result)
                        }
                        (None, GitOpRequest::Stage(p)) => (
                            GitOp::Stage(p.to_string_lossy().into_owned()),
                            Err(NO_REPO.to_owned()),
                        ),
                        (None, GitOpRequest::Unstage(p)) => (
                            GitOp::Unstage(p.to_string_lossy().into_owned()),
                            Err(NO_REPO.to_owned()),
                        ),
                        (None, GitOpRequest::Commit(msg)) => {
                            (GitOp::Commit(msg), Err(NO_REPO.to_owned()))
                        }
                    };
                    sink.send(ServiceReply::GitOp {
                        request_id,
                        op,
                        result,
                    });
                    sink.send(ServiceReply::GitStatus {
                        request_id,
                        result: status(repo.as_deref()),
                    });
                }
                GitJob::Refresh => head_cache.clear(),
            }
        }
    }
}

// ----- hub ------------------------------------------------------------------

/// Background services behind one reply queue. See the module docs.
pub struct ServiceHub {
    root: PathBuf,
    next_request: u64,
    sink: ReplySink,
    replies: Receiver<ServiceReply>,
    syntax: Option<Sender<SyntaxJob>>,
    search: Option<Sender<SearchJob>>,
    git: Option<Sender<GitJob>>,
    watcher: Option<WorkspaceWatcher>,
    lsp: HashMap<LanguageId, LspClient>,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for ServiceHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceHub")
            .field("root", &self.root)
            .field("watching", &self.watcher.is_some())
            .field("lsp", &self.lsp.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

fn spawn_worker<J: Send + 'static>(
    name: &str,
    threads: &mut Vec<JoinHandle<()>>,
    sink: &ReplySink,
    body: impl FnOnce(&Receiver<J>, &ReplySink) + Send + 'static,
) -> Option<Sender<J>> {
    let (tx, rx) = mpsc::channel();
    let worker_sink = sink.clone();
    match thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || body(&rx, &worker_sink))
    {
        Ok(handle) => {
            threads.push(handle);
            Some(tx)
        }
        Err(e) => {
            sink.send(ServiceReply::Error(format!("cannot start {name}: {e}")));
            None
        }
    }
}

impl ServiceHub {
    /// Starts the syntax, search, and Git workers, and the watcher when
    /// requested. Start-up problems arrive as [`ServiceReply::Error`].
    #[must_use]
    pub fn new(config: ServiceHubConfig) -> Self {
        let (tx, replies) = mpsc::channel();
        let sink = ReplySink {
            tx,
            waker: config.waker.clone(),
        };
        let root = config.workspace_root.clone();
        let mut threads = Vec::new();
        let syntax = spawn_worker("zeile-syntax", &mut threads, &sink, syntax_worker);
        let search_root = root.clone();
        let search = spawn_worker("zeile-search", &mut threads, &sink, move |rx, s| {
            search_worker(&search_root, rx, s);
        });
        let git_root = root.clone();
        let git = spawn_worker("zeile-git", &mut threads, &sink, move |rx, s| {
            git_worker(&git_root, rx, s);
        });
        let watcher = if config.watch {
            match WorkspaceWatcher::with_options(&root, config.watch_debounce, config.waker.clone())
            {
                Ok(w) => Some(w),
                Err(e) => {
                    sink.send(ServiceReply::Error(e));
                    None
                }
            }
        } else {
            None
        };
        Self {
            root,
            next_request: 1,
            sink,
            replies,
            syntax,
            search,
            git,
            watcher,
            lsp: HashMap::new(),
            threads,
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    fn next_id(&mut self) -> RequestId {
        let id = RequestId(self.next_request);
        self.next_request += 1;
        id
    }

    fn send_syntax(&self, job: SyntaxJob) {
        if let Some(tx) = &self.syntax {
            let _ = tx.send(job);
        }
    }

    fn send_search(&mut self, job: impl FnOnce(RequestId) -> SearchJob) -> RequestId {
        let id = self.next_id();
        if let Some(tx) = &self.search {
            let _ = tx.send(job(id));
        }
        id
    }

    fn send_git(&mut self, job: impl FnOnce(RequestId) -> GitJob) -> RequestId {
        let id = self.next_id();
        if let Some(tx) = &self.git {
            let _ = tx.send(job(id));
        }
        id
    }

    // --- syntax ---

    /// Parses a buffer from scratch (on open, reload, or language change).
    /// `doc` is cloned cheaply (the rope is shared).
    pub fn syntax_open(
        &self,
        buffer_id: BufferId,
        revision: Revision,
        language: LanguageId,
        doc: &DocumentText,
    ) {
        self.send_syntax(SyntaxJob::Open {
            buffer_id,
            revision,
            language,
            doc: doc.clone(),
        });
    }

    /// Applies the Tree-sitter edits of one transaction incrementally. `doc`
    /// is the text after the edits. Send every transaction, in order.
    pub fn syntax_edit(
        &self,
        buffer_id: BufferId,
        revision: Revision,
        edits: Vec<TreeSitterEdit>,
        doc: &DocumentText,
    ) {
        self.send_syntax(SyntaxJob::Edit {
            buffer_id,
            revision,
            edits,
            doc: doc.clone(),
        });
    }

    pub fn syntax_close(&self, buffer_id: BufferId) {
        self.send_syntax(SyntaxJob::Close(buffer_id));
    }

    /// Requests highlights for zero-based `lines`; only the newest viewport
    /// per buffer is answered when requests pile up.
    pub fn request_highlights(&self, buffer_id: BufferId, lines: Range<usize>) {
        self.send_syntax(SyntaxJob::Highlight(buffer_id, lines));
    }

    pub fn request_symbols(&self, buffer_id: BufferId) {
        self.send_syntax(SyntaxJob::Symbols(buffer_id));
    }

    // --- search ---

    /// Rebuilds the workspace file index.
    pub fn index_files(&mut self) -> RequestId {
        self.send_search(SearchJob::Index)
    }

    /// Fuzzy-matches files (indexing first if needed). Superseded queries
    /// that are still queued get no reply.
    pub fn request_picker(&mut self, query: &str, limit: usize) -> RequestId {
        let query = query.to_owned();
        self.send_search(move |request_id| SearchJob::Picker {
            request_id,
            query,
            limit,
        })
    }

    pub fn request_grep(&mut self, pattern: &str, max_hits: usize) -> RequestId {
        let pattern = pattern.to_owned();
        self.send_search(move |request_id| SearchJob::Grep {
            request_id,
            pattern,
            max_hits,
        })
    }

    // --- git ---

    pub fn request_git_status(&mut self) -> RequestId {
        self.send_git(GitJob::Status)
    }

    /// `path` may be absolute or relative to the repository root.
    pub fn request_git_diff(&mut self, path: &Path, staged: bool) -> RequestId {
        let path = path.to_path_buf();
        self.send_git(move |request_id| GitJob::Diff {
            request_id,
            path,
            staged,
        })
    }

    /// Computes gutter markers of `doc` against `HEAD` (cached per file).
    pub fn request_git_gutter(
        &self,
        buffer_id: BufferId,
        revision: Revision,
        path: &Path,
        doc: &DocumentText,
    ) {
        if let Some(tx) = &self.git {
            let _ = tx.send(GitJob::Gutter {
                buffer_id,
                revision,
                path: path.to_path_buf(),
                doc: doc.clone(),
            });
        }
    }

    pub fn git_stage(&mut self, path: &Path) -> RequestId {
        let path = path.to_path_buf();
        self.send_git(move |request_id| GitJob::Op {
            request_id,
            op: GitOpRequest::Stage(path),
        })
    }

    pub fn git_unstage(&mut self, path: &Path) -> RequestId {
        let path = path.to_path_buf();
        self.send_git(move |request_id| GitJob::Op {
            request_id,
            op: GitOpRequest::Unstage(path),
        })
    }

    pub fn git_commit(&mut self, message: &str) -> RequestId {
        let message = message.to_owned();
        self.send_git(move |request_id| GitJob::Op {
            request_id,
            op: GitOpRequest::Commit(message),
        })
    }

    /// Forgets cached `HEAD` contents (e.g. after an external commit or checkout).
    pub fn git_refresh(&self) {
        if let Some(tx) = &self.git {
            let _ = tx.send(GitJob::Refresh);
        }
    }

    // --- lsp ---

    /// Starts a language server for `language`, replacing a running one.
    pub fn start_lsp(
        &mut self,
        language: LanguageId,
        config: LspServerConfig,
    ) -> Result<(), String> {
        let client = LspClient::spawn_with_waker(config, self.sink.waker.clone())?;
        if let Some(mut old) = self.lsp.insert(language, client) {
            old.shutdown();
        }
        Ok(())
    }

    /// Starts an already connected client (e.g. over an in-process transport).
    pub fn attach_lsp(&mut self, language: LanguageId, client: LspClient) {
        if let Some(mut old) = self.lsp.insert(language, client) {
            old.shutdown();
        }
    }

    /// Starts the default server for `language` when one is on `PATH`.
    /// Returns `Ok(false)` when none is available or one already runs.
    pub fn start_default_lsp(&mut self, language: LanguageId) -> Result<bool, String> {
        if self.lsp.contains_key(&language) {
            return Ok(false);
        }
        match default_server_for_language(language, &self.root) {
            Some(config) => self.start_lsp(language, config).map(|()| true),
            None => Ok(false),
        }
    }

    /// The running client for `language`, for document sync and requests.
    #[must_use]
    pub fn lsp(&self, language: LanguageId) -> Option<&LspClient> {
        self.lsp.get(&language)
    }

    pub fn stop_lsp(&mut self, language: LanguageId) {
        if let Some(mut client) = self.lsp.remove(&language) {
            client.shutdown();
        }
    }

    // --- replies ---

    /// Every reply available now, without blocking: worker results, watcher
    /// events, and LSP events.
    #[must_use]
    pub fn poll_replies(&mut self) -> Vec<ServiceReply> {
        let mut out: Vec<ServiceReply> = self.replies.try_iter().collect();
        if let Some(w) = &self.watcher {
            out.extend(w.try_recv_all().into_iter().map(ServiceReply::FileChanged));
        }
        for (language, client) in &self.lsp {
            out.extend(
                client
                    .try_recv_events()
                    .into_iter()
                    .map(|event| ServiceReply::Lsp {
                        language: *language,
                        event,
                    }),
            );
        }
        out
    }

    /// Stops every worker, the watcher, and all language servers. Idempotent.
    pub fn shutdown(&mut self) {
        self.syntax = None;
        self.search = None;
        self.git = None;
        self.watcher = None;
        for (_, mut client) in self.lsp.drain() {
            client.shutdown();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ServiceHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_relative_paths() {
        let repo = Path::new("/repo");
        assert_eq!(repo_relative(repo, Path::new("/repo/src/a.rs")), "src/a.rs");
        assert_eq!(repo_relative(repo, Path::new("src/a.rs")), "src/a.rs");
    }

    #[test]
    fn reply_tags() {
        let r = ServiceReply::Symbols {
            buffer_id: BufferId(3),
            revision: Revision(9),
            symbols: Vec::new(),
        };
        assert_eq!(r.buffer_tag(), Some((BufferId(3), Revision(9))));
        assert_eq!(r.request_id(), None);
        let g = ServiceReply::GitStatus {
            request_id: RequestId(4),
            result: Ok(Vec::new()),
        };
        assert_eq!(g.request_id(), Some(RequestId(4)));
        assert_eq!(g.buffer_tag(), None);
    }
}
