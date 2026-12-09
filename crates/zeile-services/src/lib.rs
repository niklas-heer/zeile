//! Revision-tagged background services: incremental Tree-sitter, LSP client, fuzzy picker, workspace search, Git, and file watching.
//!
//! - [`syntax`]: incremental Tree-sitter parsing, viewport highlighting, symbols.
//! - [`search`]: workspace file index with `nucleo` fuzzy matching, regex grep.
//! - [`git`]: gutter diffs and `git` subprocess helpers.
//! - [`watcher`]: debounced recursive file watching.
//! - [`lsp`]: a stdio Language Server Protocol client.
//! - [`vault`]: an Obsidian-style knowledge graph over Markdown and Org notes.
//! - [`org`]: an Org-mode agenda scanner.
//! - [`hub`]: [`ServiceHub`], which runs everything on background threads and
//!   tags buffer-bound replies with `(BufferId, Revision)`.
#![forbid(unsafe_code)]

use std::sync::Arc;

pub mod git;
pub mod hub;
pub mod lsp;
pub mod org;
pub mod search;
pub mod syntax;
pub mod vault;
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
pub use org::{
    MAX_ORG_FILE_BYTES, MAX_ORG_FILES, ORG_CLOSED_STATES, ORG_OPEN_STATES, OrgAgendaItem,
    org_agenda_to_json, scan_org_agenda, scan_org_text,
};
pub use search::{
    FileIndex, MIN_QUALITY_WORD_CHARS, MIN_SCORE_PER_CHAR, PickerCandidate, SearchHit,
    fuzzy_match_with_indices, workspace_grep,
};
pub use syntax::{
    ExtractedSymbol, SyntaxEngine, SyntaxSpan, SyntaxTokenKind, lex_markdown_line, lex_morrow_line,
    lex_org_line, org_outline, org_symbols,
};
pub use vault::{
    BacklinkHit, MAX_NOTE_BYTES, MAX_SNIPPET_CHARS, MAX_VAULT_NOTES, VaultEdge, VaultGraph,
    VaultNode, build_vault_graph, build_vault_graph_from_docs, normalize_rel_path,
};
pub use watcher::{WatchEvent, WatchEventKind, WorkspaceWatcher};
