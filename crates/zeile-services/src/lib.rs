//! Revision-tagged background services: incremental Tree-sitter, LSP client, fuzzy picker, workspace search, Git, and file watching.
//!
//! - [`syntax`]: incremental Tree-sitter parsing, viewport highlighting, symbols.
//! - [`search`]: workspace file index with `nucleo` fuzzy matching, regex grep.
//! - [`git`]: gutter diffs and `git` subprocess helpers.
//! - [`watcher`]: debounced recursive file watching.
//! - [`lsp`]: a stdio Language Server Protocol client.
//! - [`hub`]: [`ServiceHub`], which runs everything on background threads and
//!   tags buffer-bound replies with `(BufferId, Revision)`.
#![forbid(unsafe_code)]

use std::sync::Arc;

pub mod git;
pub mod hub;
pub mod lsp;
pub mod search;
pub mod syntax;
pub mod watcher;

#[cfg(test)]
mod test_support;

/// A callback run from background threads when new results are available,
/// e.g. to wake the UI event loop.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub use git::{
    GitDiffOutput, GitStatusItem, GutterChange, compute_gutter_diff, git_commit, git_diff_file,
    git_head_file, git_repo_root, git_stage, git_status, git_unstage,
};
pub use hub::{GitOp, RequestId, ServiceHub, ServiceHubConfig, ServiceReply};
pub use lsp::{
    LspClient, LspCompletionItem, LspDiagnosticItem, LspEvent, LspLocation, LspRequestId,
    LspServerConfig, LspTextEdit, SHUTDOWN_EXIT_GRACE, SHUTDOWN_REPLY_TIMEOUT,
    default_server_for_language, path_to_file_uri, path_to_uri, read_rpc_message, uri_to_path,
    write_rpc_message,
};
pub use search::{
    FileIndex, MIN_QUALITY_WORD_CHARS, MIN_SCORE_PER_CHAR, PickerCandidate, SearchHit,
    fuzzy_match_with_indices, workspace_grep,
};
pub use syntax::{ExtractedSymbol, SyntaxEngine, SyntaxSpan, SyntaxTokenKind};
pub use watcher::{WatchEvent, WatchEventKind, WorkspaceWatcher};
