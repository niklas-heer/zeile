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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use zeile_core::{BufferId, DocumentText, LanguageId, Revision, TreeSitterEdit, Utf16Pos};

use crate::Waker;
use crate::agent_runner::{AgentRun, AgentRunRequest, AgentStreamEvent};
use crate::files::{DirEntryInfo, FilePreviewReply, FilePreviewWorker, list_workspace_dir};
use crate::forge::ReviewVerdict;
use crate::git::{
    GitDiffOutput, GitStatusItem, GutterChange, compute_gutter_diff, git_commit, git_diff_file,
    git_head_file, git_repo_root, git_stage, git_status, git_unstage,
};
use crate::git_workbench::{
    ForgeAction, ForgeReply, ForgeWorker, GitWorkbenchAction, GitWorkbenchReply, GitWorkbenchWorker,
};
use crate::lsp::{
    LspClient, LspEvent, LspRequestId, LspServerConfig, LspTextEdit, default_server_for_language,
};
use crate::org::{OrgAgendaItem, scan_org_agenda};
use crate::search::{FileIndex, PathScope, PickerCandidate, SearchHit, workspace_grep_in};
use crate::syntax::{
    CodeSnippet, ExtractedSymbol, SnippetSource, SyntaxEngine, SyntaxSpan, SyntaxTrees,
};
use crate::vault::{VaultGraph, build_vault_graph};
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
    /// A Markdown card, tied to the note revision and the exact source request.
    CodeEmbed {
        buffer_id: BufferId,
        revision: Revision,
        request_id: RequestId,
        line: usize,
        result: Result<CodeSnippet, &'static str>,
    },
    /// The workspace knowledge graph from [`ServiceHub::request_vault_graph`].
    VaultGraph {
        request_id: RequestId,
        graph: VaultGraph,
    },
    /// Workspace Org agenda items from [`ServiceHub::request_org_agenda`].
    OrgAgenda {
        request_id: RequestId,
        items: Vec<OrgAgendaItem>,
    },
    FileChanged(WatchEvent),
    /// An event from the language server for `language`. `server_gen`
    /// identifies the server instance (see [`ServiceHub::lsp_generation`]);
    /// it grows every time a server for any language starts, so replies from
    /// a replaced or restarted server can be told apart. After an
    /// [`LspEvent::Exited`] the hub forgets that server.
    Lsp {
        language: LanguageId,
        server_gen: u64,
        event: LspEvent,
    },
    /// An update from a project thread, through its terminal event.
    AgentStream {
        thread_id: String,
        event: AgentStreamEvent,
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
            | Self::CodeEmbed {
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
            | Self::GitOp { request_id, .. }
            | Self::CodeEmbed { request_id, .. }
            | Self::VaultGraph { request_id, .. }
            | Self::OrgAgenda { request_id, .. } => Some(*request_id),
            _ => None,
        }
    }
}

/// How to start a [`ServiceHub`].
#[derive(Clone)]
pub struct ServiceHubConfig {
    pub workspace_root: PathBuf,
    /// Whether the root is a project someone opened. Otherwise it is only where Zeile started,
    /// often the home folder: nothing lists, searches, or watches it. On a Mac, looking into
    /// Desktop or Documents there also asks the person for access.
    pub explore: bool,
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
            .field("explore", &self.explore)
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
            explore: true,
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
        grammar: Option<crate::syntax::LineGrammar>,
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

fn syntax_worker(rx: &Receiver<SyntaxJob>, sink: &ReplySink, trees: &SyntaxTrees) {
    let mut engine = SyntaxEngine::new();
    let mut docs: HashMap<BufferId, DocumentText> = HashMap::new();
    while let Some(batch) = recv_batch(rx) {
        let mut ready: Vec<BufferId> = Vec::new();
        let mut highlights: Vec<(BufferId, Range<usize>)> = Vec::new();
        let mut symbols: Vec<BufferId> = Vec::new();
        for job in batch {
            match job {
                SyntaxJob::Open {
                    grammar,
                    buffer_id,
                    revision,
                    language,
                    doc,
                } => {
                    engine.parse_with_grammar(buffer_id, language, revision, &doc, grammar);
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
                    trees.remove(buffer_id);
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
            // Pin the new tree for plugin syntax queries: a shared copy, never a reparse.
            match docs
                .get(&buffer_id)
                .and_then(|doc| engine.tree_snapshot(buffer_id, doc))
            {
                Some(snapshot) => trees.publish(snapshot),
                None => trees.remove(buffer_id),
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
        scope: PathScope,
    },
    Grep {
        request_id: RequestId,
        pattern: String,
        max_hits: usize,
        scope: PathScope,
    },
}

fn search_worker(root: Option<&Path>, rx: &Receiver<SearchJob>, sink: &ReplySink) {
    let mut index: Option<FileIndex> = None;
    while let Some(batch) = recv_batch(rx) {
        // Only the newest picker query in a batch is worth answering.
        let last_picker = batch
            .iter()
            .rposition(|j| matches!(j, SearchJob::Picker { .. }));
        for (i, job) in batch.into_iter().enumerate() {
            match job {
                SearchJob::Index(request_id) => {
                    let built = root.map_or_else(FileIndex::default, FileIndex::build);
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
                    scope,
                } => {
                    if Some(i) != last_picker {
                        continue;
                    }
                    let idx = index.get_or_insert_with(|| {
                        root.map_or_else(FileIndex::default, FileIndex::build)
                    });
                    let candidates = idx.fuzzy_filter_in(&query, limit, &scope);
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
                    scope,
                } => {
                    let result = root.map_or_else(
                        || Err("open a folder to search in it".to_owned()),
                        |root| workspace_grep_in(root, &pattern, max_hits, &scope),
                    );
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

fn git_worker(workspace_root: &Path, explore: bool, rx: &Receiver<GitJob>, sink: &ReplySink) {
    const NO_REPO: &str = "not a git repository";
    let repo = git_repo_root(workspace_root);
    let mut head_cache: HashMap<String, Option<String>> = HashMap::new();
    let status = |repo: Option<&Path>| match repo {
        Some(r) if explore => git_status(r),
        _ => Err(NO_REPO.to_owned()),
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

// ----- knowledge worker -----------------------------------------------------

enum KnowledgeJob {
    Vault(RequestId),
    CodeEmbed {
        request_id: RequestId,
        note: (BufferId, Revision),
        line: usize,
        path: String,
        symbol: String,
        source: Option<(BufferId, Revision, DocumentText)>,
    },
    OrgAgenda(RequestId),
}

/// Builds the vault graph and Org agenda. Requests queued together share one
/// scan; each still gets its own reply.
fn knowledge_worker(root: &Path, explore: bool, rx: &Receiver<KnowledgeJob>, sink: &ReplySink) {
    while let Some(batch) = recv_batch(rx) {
        let mut graph: Option<VaultGraph> = None;
        let mut agenda: Option<Vec<OrgAgendaItem>> = None;
        // Keep only the most recent request per directive. Group by immutable
        // source so one parse serves every visible card for the same file.
        let mut seen = HashSet::new();
        let mut groups = HashMap::new();
        let mut scans = Vec::new();
        for job in batch.into_iter().rev() {
            if let KnowledgeJob::CodeEmbed {
                request_id,
                note,
                line,
                path,
                symbol,
                source,
            } = job
            {
                if seen.insert((note.0, line)) {
                    let key = source.as_ref().map(|(id, rev, _)| (*id, *rev));
                    let (_, requests) = groups
                        .entry((path, key))
                        .or_insert_with(|| (source.map(|(_, _, doc)| doc), Vec::new()));
                    requests.push((request_id, note, line, symbol));
                }
            } else {
                scans.push(job);
            }
        }
        // Drop the tree after each group to bound memory even for many files.
        for ((path, _), (source, requests)) in groups {
            let parsed = source
                .map_or_else(|| crate::files::read_embed(root, &path), Ok)
                .and_then(|doc| SnippetSource::parse(doc, LanguageId::from_path(Path::new(&path))));
            for (request_id, (buffer_id, revision), line, symbol) in requests {
                let result = parsed
                    .as_ref()
                    .map_err(|e| *e)
                    .and_then(|src| src.snippet(&symbol));
                sink.send(ServiceReply::CodeEmbed {
                    request_id,
                    buffer_id,
                    revision,
                    line,
                    result,
                });
            }
        }
        for job in scans.into_iter().rev() {
            match job {
                KnowledgeJob::CodeEmbed { .. } => unreachable!("embeds handled above"),
                KnowledgeJob::Vault(request_id) => {
                    let scan = || match explore {
                        true => build_vault_graph(root),
                        false => VaultGraph::default(),
                    };
                    let graph = graph.get_or_insert_with(scan).clone();
                    sink.send(ServiceReply::VaultGraph { request_id, graph });
                }
                KnowledgeJob::OrgAgenda(request_id) => {
                    let scan = || match explore {
                        true => scan_org_agenda(root),
                        false => Vec::new(),
                    };
                    let items = agenda.get_or_insert_with(scan).clone();
                    sink.send(ServiceReply::OrgAgenda { request_id, items });
                }
            }
        }
    }
}

// ----- hub ------------------------------------------------------------------

struct LspEntry {
    server_gen: u64,
    client: LspClient,
}

/// Background services behind one reply queue. See the module docs.
pub struct ServiceHub {
    root: PathBuf,
    next_request: AtomicU64,
    sink: ReplySink,
    replies: Receiver<ServiceReply>,
    syntax: Option<Sender<SyntaxJob>>,
    /// The syntax worker's latest tree per buffer, for plugin syntax queries.
    syntax_trees: SyntaxTrees,
    search: Option<Sender<SearchJob>>,
    git: Option<Sender<GitJob>>,
    knowledge: Option<Sender<KnowledgeJob>>,
    watcher: Option<WorkspaceWatcher>,
    /// Started on the first preview request.
    preview: Option<FilePreviewWorker>,
    /// Started on the first Git workbench request.
    git_workbench: Option<GitWorkbenchWorker>,
    /// Started on the first forge (pull / merge request) request.
    forge: Option<ForgeWorker>,
    lsp: HashMap<LanguageId, LspEntry>,
    next_lsp_gen: u64,
    agents: HashMap<String, AgentRun>,
    agent_sink: ReplySink,
    agent_replies: Receiver<ServiceReply>,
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
        let syntax_trees = SyntaxTrees::default();
        let worker_trees = syntax_trees.clone();
        let syntax = spawn_worker("zeile-syntax", &mut threads, &sink, move |rx, s| {
            syntax_worker(rx, s, &worker_trees);
        });
        let explore = config.explore;
        let search_root = explore.then(|| root.clone());
        let search = spawn_worker("zeile-search", &mut threads, &sink, move |rx, s| {
            search_worker(search_root.as_deref(), rx, s);
        });
        let git_root = root.clone();
        let git = spawn_worker("zeile-git", &mut threads, &sink, move |rx, s| {
            git_worker(&git_root, explore, rx, s);
        });
        let knowledge_root = root.clone();
        let knowledge = spawn_worker("zeile-knowledge", &mut threads, &sink, move |rx, s| {
            knowledge_worker(&knowledge_root, explore, rx, s);
        });
        let watcher = if config.watch && explore {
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
        let (agent_tx, agent_replies) = mpsc::channel();
        let agent_sink = ReplySink {
            tx: agent_tx,
            waker: sink.waker.clone(),
        };
        Self {
            root,
            next_request: AtomicU64::new(1),
            sink,
            replies,
            syntax,
            syntax_trees,
            search,
            git,
            knowledge,
            watcher,
            preview: None,
            git_workbench: None,
            forge: None,
            lsp: HashMap::new(),
            next_lsp_gen: 1,
            agents: HashMap::new(),
            agent_sink,
            agent_replies,
            threads,
        }
    }

    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    fn next_id(&self) -> RequestId {
        RequestId(self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    fn send_knowledge(&self, job: impl FnOnce(RequestId) -> KnowledgeJob) -> RequestId {
        let id = self.next_id();
        if let Some(tx) = &self.knowledge {
            let _ = tx.send(job(id));
        }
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
        self.syntax_open_with_grammar(buffer_id, revision, language, doc, None);
    }
    pub fn syntax_open_with_grammar(
        &self,
        buffer_id: BufferId,
        revision: Revision,
        language: LanguageId,
        doc: &DocumentText,
        grammar: Option<crate::syntax::LineGrammar>,
    ) {
        self.send_syntax(SyntaxJob::Open {
            grammar,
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

    /// The syntax worker's latest Tree-sitter tree per buffer, published after every
    /// parse. Reading it never parses; compare the snapshot's revision with the buffer's
    /// before trusting its offsets.
    #[must_use]
    pub fn syntax_trees(&self) -> SyntaxTrees {
        self.syntax_trees.clone()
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
        self.request_picker_in(query, limit, PathScope::default())
    }
    pub fn request_picker_in(&mut self, query: &str, limit: usize, scope: PathScope) -> RequestId {
        let query = query.to_owned();
        self.send_search(move |request_id| SearchJob::Picker {
            request_id,
            query,
            limit,
            scope,
        })
    }

    pub fn request_grep(&mut self, pattern: &str, max_hits: usize) -> RequestId {
        self.request_grep_in(pattern, max_hits, PathScope::default())
    }
    pub fn request_grep_in(
        &mut self,
        pattern: &str,
        max_hits: usize,
        scope: PathScope,
    ) -> RequestId {
        let pattern = pattern.to_owned();
        self.send_search(move |request_id| SearchJob::Grep {
            request_id,
            pattern,
            max_hits,
            scope,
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
    /// Returns the new server generation.
    pub fn start_lsp(
        &mut self,
        language: LanguageId,
        config: LspServerConfig,
    ) -> Result<u64, String> {
        let client = LspClient::spawn_with_waker(config, self.sink.waker.clone())?;
        Ok(self.attach_lsp(language, client))
    }

    /// Starts an already connected client (e.g. over an in-process
    /// transport), replacing a running one. Returns the new server generation.
    pub fn attach_lsp(&mut self, language: LanguageId, client: LspClient) -> u64 {
        let server_gen = self.next_lsp_gen;
        self.next_lsp_gen += 1;
        if let Some(mut old) = self.lsp.insert(language, LspEntry { server_gen, client }) {
            old.client.shutdown();
        }
        server_gen
    }

    /// Starts the default server for `language` when one is on `PATH`.
    /// Returns `Ok(false)` when none is available or a live one already
    /// runs; a server whose process has exited is replaced.
    pub fn start_default_lsp(&mut self, language: LanguageId) -> Result<bool, String> {
        let root = self.root.clone();
        self.start_default_lsp_in(language, &root)
    }

    /// [`Self::start_default_lsp`] for a project other than the workspace root.
    pub fn start_default_lsp_in(
        &mut self,
        language: LanguageId,
        root: &Path,
    ) -> Result<bool, String> {
        if self
            .lsp
            .get(&language)
            .is_some_and(|e| !e.client.has_exited())
        {
            return Ok(false);
        }
        match default_server_for_language(language, root) {
            Some(config) => self.start_lsp(language, config).map(|_| true),
            None => Ok(false),
        }
    }

    /// The running client for `language`, for document sync and requests.
    /// Prefer the `lsp_*` wrappers, which also report the server generation.
    #[must_use]
    pub fn lsp(&self, language: LanguageId) -> Option<&LspClient> {
        self.lsp.get(&language).map(|e| &e.client)
    }

    /// The generation of the running server for `language`.
    #[must_use]
    pub fn lsp_generation(&self, language: LanguageId) -> Option<u64> {
        self.lsp.get(&language).map(|e| e.server_gen)
    }

    /// Stops the server for `language`. No [`LspEvent::Exited`] follows.
    pub fn stop_lsp(&mut self, language: LanguageId) {
        if let Some(mut entry) = self.lsp.remove(&language) {
            entry.client.shutdown();
        }
    }

    /// Runs `f` on the client for `language`, returning `(server_gen, f(..))`.
    fn with_lsp<T>(
        &self,
        language: LanguageId,
        f: impl FnOnce(&LspClient) -> T,
    ) -> Option<(u64, T)> {
        self.lsp
            .get(&language)
            .map(|e| (e.server_gen, f(&e.client)))
    }

    /// `textDocument/didOpen`. Returns the server generation, if one runs.
    pub fn lsp_did_open(
        &self,
        language: LanguageId,
        path: &Path,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Option<u64> {
        self.with_lsp(language, |c| c.did_open(path, language_id, version, text))
            .map(|(g, ())| g)
    }

    /// Full-text `textDocument/didChange`.
    pub fn lsp_did_change(
        &self,
        language: LanguageId,
        path: &Path,
        version: i32,
        text: &str,
    ) -> Option<u64> {
        self.with_lsp(language, |c| c.did_change(path, version, text))
            .map(|(g, ())| g)
    }

    /// Incremental `textDocument/didChange`.
    pub fn lsp_did_change_incremental(
        &self,
        language: LanguageId,
        path: &Path,
        version: i32,
        edits: &[LspTextEdit],
    ) -> Option<u64> {
        self.with_lsp(language, |c| c.did_change_incremental(path, version, edits))
            .map(|(g, ())| g)
    }

    /// `textDocument/didSave`.
    pub fn lsp_did_save(
        &self,
        language: LanguageId,
        path: &Path,
        text: Option<&str>,
    ) -> Option<u64> {
        self.with_lsp(language, |c| c.did_save(path, text))
            .map(|(g, ())| g)
    }

    /// `textDocument/didClose` to the running server for `language`.
    pub fn lsp_did_close(&self, language: LanguageId, path: &Path) -> Option<u64> {
        self.with_lsp(language, |c| c.did_close(path))
            .map(|(g, ())| g)
    }

    /// `textDocument/hover`; returns `(server_gen, request_id)`.
    pub fn lsp_request_hover(
        &self,
        language: LanguageId,
        path: &Path,
        pos: Utf16Pos,
    ) -> Option<(u64, LspRequestId)> {
        self.with_lsp(language, |c| c.request_hover(path, pos))
    }

    /// `textDocument/definition`; returns `(server_gen, request_id)`.
    pub fn lsp_request_definition(
        &self,
        language: LanguageId,
        path: &Path,
        pos: Utf16Pos,
    ) -> Option<(u64, LspRequestId)> {
        self.with_lsp(language, |c| c.request_definition(path, pos))
    }

    /// `textDocument/completion`; returns `(server_gen, request_id)`.
    pub fn lsp_request_completion(
        &self,
        language: LanguageId,
        path: &Path,
        pos: Utf16Pos,
    ) -> Option<(u64, LspRequestId)> {
        self.with_lsp(language, |c| c.request_completion(path, pos))
    }

    /// `textDocument/rename`; returns `(server_gen, request_id)`.
    pub fn lsp_request_rename(
        &self,
        language: LanguageId,
        path: &Path,
        pos: Utf16Pos,
        new_name: &str,
    ) -> Option<(u64, LspRequestId)> {
        self.with_lsp(language, |c| c.request_rename(path, pos, new_name))
    }

    /// `textDocument/formatting`; returns `(server_gen, request_id)`.
    pub fn lsp_request_formatting(
        &self,
        language: LanguageId,
        path: &Path,
        tab_size: u32,
        insert_spaces: bool,
    ) -> Option<(u64, LspRequestId)> {
        self.with_lsp(language, |c| {
            c.request_formatting(path, tab_size, insert_spaces)
        })
    }

    /// Cancels `request_id` when `server_gen` is still the running server
    /// for `language`; requests to an older server are already moot.
    pub fn lsp_cancel_request(
        &self,
        language: LanguageId,
        server_gen: u64,
        request_id: LspRequestId,
    ) {
        if let Some(e) = self.lsp.get(&language)
            && e.server_gen == server_gen
        {
            e.client.cancel_request(request_id);
        }
    }

    // --- knowledge ---

    /// Builds the workspace knowledge graph ([`build_vault_graph`]) on a
    /// background thread; the result arrives as [`ServiceReply::VaultGraph`].
    pub fn request_vault_graph(&self) -> RequestId {
        self.send_knowledge(KnowledgeJob::Vault)
    }

    /// Scans the workspace's `.org` files ([`scan_org_agenda`]) on a
    /// background thread; the result arrives as [`ServiceReply::OrgAgenda`].
    pub fn request_org_agenda(&self) -> RequestId {
        self.send_knowledge(KnowledgeJob::OrgAgenda)
    }

    /// Resolve a standalone code embed off the UI thread. A snapshot of an
    /// open buffer always wins over disk, including edits not yet saved.
    pub fn request_code_embed(
        &self,
        note: (BufferId, Revision),
        line: usize,
        path: String,
        symbol: String,
        source: Option<(BufferId, Revision, DocumentText)>,
    ) -> RequestId {
        self.send_knowledge(|request_id| KnowledgeJob::CodeEmbed {
            request_id,
            note,
            line,
            path,
            symbol,
            source,
        })
    }

    // --- files ---

    /// Lists one workspace directory (see [`list_workspace_dir`]). Fast
    /// enough to call from the UI thread for a single directory.
    ///
    /// # Errors
    ///
    /// When `rel_dir` leaves the workspace or is not a directory.
    pub fn list_dir(&self, rel_dir: &str) -> Result<Vec<DirEntryInfo>, String> {
        list_workspace_dir(&self.root, rel_dir)
    }

    /// Loads a syntax-highlighted preview of `rel_path` on a background
    /// thread, superseding earlier preview requests. Collect it with
    /// [`ServiceHub::poll_file_preview`]; the hub's waker runs when it is
    /// ready.
    pub fn request_file_preview(&mut self, rel_path: &str, max_lines: usize) -> RequestId {
        let root = &self.root;
        let waker = &self.sink.waker;
        self.preview
            .get_or_insert_with(|| FilePreviewWorker::new(root.clone(), waker.clone()))
            .request(rel_path, max_lines)
    }

    /// The preview for the newest [`ServiceHub::request_file_preview`] once
    /// it is ready; replies to superseded requests are dropped.
    #[must_use]
    pub fn poll_file_preview(&self) -> Option<FilePreviewReply> {
        self.preview.as_ref().and_then(FilePreviewWorker::poll)
    }

    // --- git workbench ---

    fn git_workbench(&mut self) -> &GitWorkbenchWorker {
        let root = &self.root;
        let waker = &self.sink.waker;
        self.git_workbench
            .get_or_insert_with(|| GitWorkbenchWorker::new(root.clone(), waker.clone()))
    }

    /// Loads a [`GitWorkbenchSnapshot`](crate::git::GitWorkbenchSnapshot)
    /// with the newest `log_limit` commits on the workbench thread. Collect
    /// it with [`ServiceHub::poll_git_workbench`]; the hub's waker runs when
    /// it is ready.
    pub fn request_git_workbench(&mut self, log_limit: usize) -> RequestId {
        self.git_workbench().request_snapshot(log_limit)
    }

    /// Runs a Git workbench action on the workbench thread, after every
    /// earlier workbench request. Its [`GitWorkbenchReply::Action`] is
    /// followed by a fresh snapshot with the same request id.
    pub fn request_git_workbench_action(&mut self, action: GitWorkbenchAction) -> RequestId {
        self.git_workbench().request_action(action)
    }

    /// Loads the parsed diff of `rel_path` (repository-relative) for the
    /// workbench; the result arrives as [`GitWorkbenchReply::FileDiff`].
    pub fn request_git_file_diff(&mut self, rel_path: &str, staged: bool) -> RequestId {
        self.git_workbench().request_file_diff(rel_path, staged)
    }

    /// Loads `git show` of one commit; the result arrives as
    /// [`GitWorkbenchReply::CommitDiff`].
    pub fn request_git_commit_diff(&mut self, rev: &str) -> RequestId {
        self.git_workbench().request_commit_diff(rev)
    }

    /// Every Git workbench reply available now, in order. Seeing a finished
    /// action also refreshes the gutter's cached `HEAD` contents.
    #[must_use]
    pub fn poll_git_workbench(&self) -> Vec<GitWorkbenchReply> {
        let replies = self
            .git_workbench
            .as_ref()
            .map(GitWorkbenchWorker::poll)
            .unwrap_or_default();
        if replies
            .iter()
            .any(|r| matches!(r, GitWorkbenchReply::Action { .. }))
        {
            self.git_refresh();
        }
        replies
    }

    // --- forge reviews ---

    fn forge(&mut self) -> &ForgeWorker {
        let root = &self.root;
        let waker = &self.sink.waker;
        self.forge
            .get_or_insert_with(|| ForgeWorker::new(root.clone(), waker.clone()))
    }

    /// Detects the repository's forge and lists up to `limit` open pull /
    /// merge requests on the forge thread; the result arrives as
    /// [`ForgeReply::List`] from [`ServiceHub::poll_forge`].
    pub fn request_forge_list(&mut self, limit: usize) -> RequestId {
        self.forge().request_list(limit)
    }

    /// Loads one review's description, checks, comments, and highlighted
    /// files; the result arrives as [`ForgeReply::Detail`].
    pub fn request_forge_detail(&mut self, number: u64) -> RequestId {
        self.forge().request_detail(number)
    }

    /// Opens a review of the current branch against `base` (the default
    /// branch when empty); the URL arrives as [`ForgeReply::Action`].
    pub fn request_forge_create(
        &mut self,
        title: &str,
        body: &str,
        base: &str,
        draft: bool,
    ) -> RequestId {
        self.forge().request_action(ForgeAction::Create {
            title: title.to_owned(),
            body: body.to_owned(),
            base: base.to_owned(),
            draft,
        })
    }

    /// Approves, requests changes on, or comments on review `number`.
    pub fn request_forge_review(
        &mut self,
        number: u64,
        verdict: ReviewVerdict,
        body: &str,
    ) -> RequestId {
        self.forge().request_action(ForgeAction::Review {
            number,
            verdict,
            body: body.to_owned(),
        })
    }

    /// Checks review `number`'s branch out locally.
    pub fn request_forge_checkout(&mut self, number: u64) -> RequestId {
        self.forge().request_action(ForgeAction::Checkout(number))
    }

    /// Merges review `number`, squashing when `squash`.
    pub fn request_forge_merge(&mut self, number: u64, squash: bool) -> RequestId {
        self.forge()
            .request_action(ForgeAction::Merge { number, squash })
    }

    /// Loads one commit as parsed, syntax-highlighted files with
    /// changed-word emphasis; the result arrives as
    /// [`ForgeReply::CommitDiff`] from [`ServiceHub::poll_forge`]. Runs on
    /// the forge thread so the workbench's [`GitWorkbenchReply`] stays
    /// unchanged; [`ServiceHub::request_git_commit_diff`] still returns the
    /// raw text.
    pub fn request_git_commit_diff_parsed(&mut self, rev: &str) -> RequestId {
        self.forge().request_commit_diff(rev)
    }

    /// Every forge reply available now, in order. A finished checkout or
    /// merge also refreshes the gutter's cached `HEAD` contents.
    #[must_use]
    pub fn poll_forge(&self) -> Vec<ForgeReply> {
        let replies = self
            .forge
            .as_ref()
            .map(ForgeWorker::poll)
            .unwrap_or_default();
        if replies.iter().any(|r| {
            matches!(r, ForgeReply::Action { action, result: Ok(_), .. } if action.changes_worktree())
        }) {
            self.git_refresh();
        }
        replies
    }

    /// Starts a background turn and sends events through [Self::poll_replies].
    /// Each thread may have one active turn through receipt of its terminal reply.
    /// The caller owns transcript updates and persistence.
    pub fn start_agent_turn(&mut self, req: AgentRunRequest) -> Result<(), String> {
        if req.thread_id.is_empty() {
            return Err("agent thread id cannot be empty".into());
        }
        let id = req.thread_id.clone();
        if self.agents.contains_key(&id) {
            return Err("agent thread already has a turn awaiting its terminal reply".into());
        }
        let thread_id = id.clone();
        let sink = self.agent_sink.clone();
        let run = AgentRun::start(req, move |event| {
            sink.send(ServiceReply::AgentStream {
                thread_id: thread_id.clone(),
                event,
            });
        })?;
        self.agents.insert(id, run);
        Ok(())
    }

    /// Requests cancellation without blocking. The terminal reply arrives
    /// after the provider process is reaped.
    pub fn cancel_agent_turn(&self, thread_id: &str) -> bool {
        self.agents.get(thread_id).is_some_and(AgentRun::cancel)
    }

    pub fn steer_agent_turn(&self, id: &str, text: String) -> bool {
        self.agents.get(id).is_some_and(|run| run.steer(text))
    }

    /// Sends a one-time decision for an ACP approval. The return value reports
    /// delivery to the worker. Stale or mismatched approval IDs are ignored.
    pub fn respond_agent_approval(&self, thread_id: &str, approval_id: &str, allow: bool) -> bool {
        self.agents
            .get(thread_id)
            .is_some_and(|run| run.respond(approval_id, allow))
    }

    // --- replies ---

    /// Every reply available now, without blocking: worker results, watcher
    /// events, and LSP events.
    #[must_use]
    pub fn poll_replies(&mut self) -> Vec<ServiceReply> {
        let mut out: Vec<ServiceReply> = self.replies.try_iter().collect();
        for reply in self.agent_replies.try_iter() {
            if let ServiceReply::AgentStream { thread_id, event } = &reply
                && event.is_terminal()
            {
                self.agents.remove(thread_id);
            }
            out.push(reply);
        }
        if let Some(w) = &self.watcher {
            out.extend(w.try_recv_all().into_iter().map(ServiceReply::FileChanged));
        }
        let mut exited = Vec::new();
        for (language, entry) in &self.lsp {
            for event in entry.client.try_recv_events() {
                if event == LspEvent::Exited {
                    exited.push(*language);
                }
                out.push(ServiceReply::Lsp {
                    language: *language,
                    server_gen: entry.server_gen,
                    event,
                });
            }
        }
        // A server whose output closed is gone: reap it so a later
        // `start_default_lsp` starts a fresh one.
        for language in exited {
            if let Some(mut entry) = self.lsp.remove(&language) {
                entry.client.shutdown();
            }
        }
        out
    }

    /// Stops every worker, the watcher, and all language servers. Idempotent.
    pub fn shutdown(&mut self) {
        for agent in self.agents.values() {
            agent.cancel();
        }
        for (_, agent) in self.agents.drain() {
            agent.join();
        }
        self.agent_replies.try_iter().for_each(drop);
        self.syntax = None;
        self.search = None;
        self.git = None;
        self.knowledge = None;
        self.watcher = None;
        if let Some(mut preview) = self.preview.take() {
            preview.shutdown();
        }
        if let Some(mut workbench) = self.git_workbench.take() {
            workbench.shutdown();
        }
        if let Some(mut forge) = self.forge.take() {
            forge.shutdown();
        }
        // Shut language servers down in parallel so quitting stays quick.
        let mut clients: Vec<LspClient> = self.lsp.drain().map(|(_, e)| e.client).collect();
        thread::scope(|scope| {
            for client in &mut clients {
                scope.spawn(move || client.shutdown());
            }
        });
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

    #[test]
    fn knowledge_requests_reply_and_wake() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::time::Instant;

        let dir = crate::test_support::TempDir::new("hub-knowledge");
        dir.write("a.md", "# Alpha\n[[b]] #tag\n");
        dir.write("b.org", "* TODO [#A] Bee\n  DEADLINE: <2026-12-12 Sat>\n");
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let mut config = ServiceHubConfig::new(dir.path());
        config.waker = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut hub = ServiceHub::new(config);
        let vault_id = hub.request_vault_graph();
        let agenda_id = hub.request_org_agenda();
        assert_ne!(vault_id, agenda_id);
        let mut graph = None;
        let mut items = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while (graph.is_none() || items.is_none()) && Instant::now() < deadline {
            for reply in hub.poll_replies() {
                match reply {
                    ServiceReply::VaultGraph {
                        request_id,
                        graph: g,
                    } => {
                        assert_eq!(request_id, vault_id);
                        graph = Some(g);
                    }
                    ServiceReply::OrgAgenda {
                        request_id,
                        items: i,
                    } => {
                        assert_eq!(request_id, agenda_id);
                        items = Some(i);
                    }
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        let graph = graph.expect("vault graph reply");
        assert_eq!(graph.nodes.len(), 2);
        assert_eq!(graph.backlinks_for("b.org")[0].source_title, "Alpha");
        let items = items.expect("org agenda reply");
        assert_eq!(items[0].deadline.as_deref(), Some("2026-12-12"));
        assert!(wakes.load(Ordering::SeqCst) >= 2);
        hub.shutdown();
    }

    #[test]
    fn git_workbench_requests_reply_in_order() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::time::Instant;

        use crate::git_workbench::{GitWorkbenchAction, GitWorkbenchReply};

        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = crate::test_support::TempDir::new("hub-workbench");
        let root = dir.path();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .expect("git")
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "--quiet", "--initial-branch=main"]);
        git(&["config", "user.name", "Zeile Test"]);
        git(&["config", "user.email", "zeile@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["config", "core.hooksPath", "/dev/null"]);
        dir.write("a.txt", "a\n");
        git(&["add", "--all"]);
        git(&["commit", "--quiet", "-m", "initial"]);
        dir.write("a.txt", "a\nb\n");
        dir.write("new.txt", "n\n");

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let mut config = ServiceHubConfig::new(root);
        config.waker = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut hub = ServiceHub::new(config);
        assert!(hub.poll_git_workbench().is_empty(), "no worker yet");

        let first = hub.request_git_workbench(20);
        let again = hub.request_git_workbench(20);
        let diff = hub.request_git_file_diff("a.txt", false);
        let stage = hub.request_git_workbench_action(GitWorkbenchAction::StageAll);
        let commit = hub.request_git_workbench_action(GitWorkbenchAction::Commit {
            subject: "Second".into(),
            body: String::new(),
            amend: false,
        });
        let show = hub.request_git_commit_diff("HEAD");
        let bad = hub.request_git_workbench_action(GitWorkbenchAction::CheckoutBranch("-f".into()));

        let mut replies = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !replies.iter().any(|r: &GitWorkbenchReply| {
            r.request_id() == bad && matches!(r, GitWorkbenchReply::Snapshot { .. })
        }) && Instant::now() < deadline
        {
            replies.extend(hub.poll_git_workbench());
            thread::sleep(Duration::from_millis(5));
        }
        let ids: Vec<RequestId> = replies.iter().map(GitWorkbenchReply::request_id).collect();
        for id in [first, again, diff, stage, commit, show, bad] {
            assert!(ids.contains(&id), "{id:?} answered: {ids:?}");
        }
        // Requests are answered in order, and every action is followed by
        // a snapshot with its id.
        let pos = |id: RequestId| ids.iter().position(|i| *i == id).expect("reply");
        assert!(pos(first) < pos(diff) && pos(diff) < pos(stage));
        assert!(pos(stage) < pos(commit) && pos(commit) < pos(show) && pos(show) < pos(bad));

        for reply in &replies {
            match reply {
                GitWorkbenchReply::Snapshot { request_id, result } if *request_id == first => {
                    let snap = result.as_ref().expect("snapshot");
                    assert_eq!(snap.branch, "main");
                    assert_eq!(snap.status.unstaged.len(), 1);
                    assert_eq!(snap.status.untracked.len(), 1);
                }
                GitWorkbenchReply::FileDiff {
                    request_id,
                    path,
                    result,
                    ..
                } => {
                    assert_eq!((*request_id, path.as_str()), (diff, "a.txt"));
                    assert_eq!(result.as_ref().expect("diff").hunks.len(), 1);
                }
                GitWorkbenchReply::Action {
                    request_id,
                    action,
                    result,
                } if *request_id == commit => {
                    assert_eq!(action.label(), "Commit");
                    assert_eq!(result.as_ref().expect("commit").len(), 40);
                }
                GitWorkbenchReply::Snapshot { request_id, result } if *request_id == commit => {
                    let snap = result.as_ref().expect("snapshot");
                    assert!(snap.status.is_clean(), "{:?}", snap.status);
                    assert_eq!(snap.head_subject, "Second");
                    assert_eq!(snap.log.len(), 2);
                }
                GitWorkbenchReply::CommitDiff { rev, result, .. } => {
                    assert_eq!(rev, "HEAD");
                    assert!(result.as_ref().expect("show").contains("+n"));
                }
                GitWorkbenchReply::Action {
                    request_id, result, ..
                } if *request_id == bad => {
                    assert!(result.is_err());
                }
                _ => {}
            }
        }
        assert!(wakes.load(Ordering::SeqCst) >= ids.len());
        hub.shutdown();
        hub.shutdown();
    }

    #[test]
    fn forge_requests_reply_in_order_without_a_forge() {
        use std::time::Instant;

        use crate::forge::ForgeKind;

        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = crate::test_support::TempDir::new("hub-forge");
        let root = dir.path();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(root)
                .args(args)
                .output()
                .expect("git")
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "--quiet", "--initial-branch=main"]);
        git(&["config", "user.name", "Zeile Test"]);
        git(&["config", "user.email", "zeile@example.invalid"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["config", "core.hooksPath", "/dev/null"]);
        dir.write("lib.rs", "fn one() -> u8 {\n    1\n}\n");
        git(&["add", "--all"]);
        git(&["commit", "--quiet", "-m", "initial"]);

        let mut hub = ServiceHub::new(ServiceHubConfig::new(root));
        assert!(hub.poll_forge().is_empty(), "no worker yet");
        let list = hub.request_forge_list(30);
        let list_again = hub.request_forge_list(10);
        let show = hub.request_git_commit_diff_parsed("HEAD");
        let create = hub.request_forge_create("Title", "", "-bad", false);
        let review = hub.request_forge_review(3, ReviewVerdict::Comment, "");
        let merge = hub.request_forge_merge(3, true);
        let detail = hub.request_forge_detail(1);

        let mut replies = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !replies
            .iter()
            .any(|r: &ForgeReply| r.request_id() == detail)
            && Instant::now() < deadline
        {
            replies.extend(hub.poll_forge());
            thread::sleep(Duration::from_millis(5));
        }
        let ids: Vec<RequestId> = replies.iter().map(ForgeReply::request_id).collect();
        assert_eq!(
            ids,
            vec![list, list_again, show, create, review, merge, detail],
            "one reply each, in request order"
        );
        for reply in &replies {
            match reply {
                ForgeReply::List { result, .. } => {
                    let (status, reviews) = result.as_ref().expect("list");
                    assert_eq!(status.kind, ForgeKind::Unknown);
                    assert!(!status.is_ready());
                    assert!(status.detail.contains("no Git remote"), "{}", status.detail);
                    assert!(reviews.is_empty());
                }
                ForgeReply::CommitDiff { rev, result, .. } => {
                    assert_eq!(rev, "HEAD");
                    let files = result.as_ref().expect("show");
                    assert_eq!(files.len(), 1);
                    assert_eq!(files[0].path, "lib.rs");
                    let fn_line = files[0].hunks[0]
                        .lines
                        .iter()
                        .find(|l| l.text.starts_with("fn one"))
                        .expect("added line");
                    assert!(!fn_line.spans.is_empty(), "highlighted: {fn_line:?}");
                }
                ForgeReply::Action { action, result, .. } => {
                    let error = result.as_ref().expect_err("no forge");
                    match action {
                        ForgeAction::Create { .. } => {
                            assert!(error.contains("must not start with '-'"), "{error}");
                        }
                        ForgeAction::Review { .. } => {
                            assert!(error.contains("needs a message"), "{error}");
                        }
                        _ => assert!(error.contains("no Git remote"), "{error}"),
                    }
                }
                ForgeReply::Detail { number, result, .. } => {
                    assert_eq!(*number, 1);
                    assert!(result.is_err());
                }
            }
        }
        hub.shutdown();
        hub.shutdown();
    }
}
