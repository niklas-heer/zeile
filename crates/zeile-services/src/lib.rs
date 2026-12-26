//! Revision-tagged background services: incremental Tree-sitter, LSP client, fuzzy picker, workspace search, Git, and file watching.
//!
//! - [`syntax`]: incremental Tree-sitter parsing, viewport highlighting, symbols.
//! - [`search`]: workspace file index with `nucleo` fuzzy matching, regex grep.
//! - [`git`]: gutter diffs, `git` subprocess helpers, and the Magit/Lazygit
//!   style workbench backend (structured diffs, hunk staging, branches,
//!   log, stashes).
//! - [`git_workbench`]: the background workers behind the Git workbench and
//!   the pull / merge request view.
//! - [`diff_highlight`]: full-file and fragment syntax highlighting plus
//!   changed-word emphasis for parsed diffs, and a multi-file patch splitter.
//! - [`forge`]: pull requests and merge requests through `gh` (GitHub),
//!   `glab` (GitLab), and `tea` (Gitea, Forgejo).
//! - [`fonts`]: system font discovery and Nerd Font / ligature-aware font
//!   resolution.
//! - [`files`]: workspace-confined directory listings and latest-wins,
//!   syntax-highlighted file previews.
//! - [`watcher`]: debounced recursive file watching.
//! - [`live`]: the local socket through which people and agents change the running editor.
//! - [`lsp`]: a stdio Language Server Protocol client.
//! - [`vault`]: an Obsidian-style knowledge graph over Markdown and Org notes.
//! - [`org`]: an Org-mode agenda scanner.
//! - [`hub`]: [`ServiceHub`], which runs everything on background threads and
//!   tags buffer-bound replies with `(BufferId, Revision)`.
//! - [`stats`]: a local, privacy-first SQLite activity store and the Wrapped report.
//! - [`omarchy`]: the live Omarchy system theme.
//! - [`projects`]: multi-project discovery through `repot` and Git.
//! - [`terminal`]: an interactive PTY terminal with ANSI parsing and error links.
//! - [`agent`]: agent activity across projects and the follow model.
//! - [`agent_providers`]: official agent provider discovery and stream parsing.
//! - [`agent_threads`]: project threads, private storage, and Git worktrees.
//! - [`plugin_manager`]: Git-repository plugin and theme installs and scaffolding.
#![forbid(unsafe_code)]

use std::sync::Arc;

pub mod agent;
mod agent_media;
pub mod agent_providers;
mod agent_runner;
pub use agent_media::AgentAttachment;
pub mod agent_threads;
pub mod diff_highlight;
pub mod external_data;
pub mod files;
pub mod fonts;
pub mod forge;
pub mod git;
pub mod git_workbench;
pub mod hub;
pub mod live;
pub mod lsp;
pub mod omarchy;
pub mod org;
pub mod plugin_manager;
mod proc;
pub mod projects;
pub mod search;
pub mod stats;
pub mod syntax;
pub mod terminal;
pub mod vault;
pub mod watcher;

#[cfg(test)]
mod test_support;

/// A callback run from background threads when new results are available,
/// e.g. to wake the UI event loop.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub use agent::{
    AgentActivitySnapshot, AgentEdit, AgentTask, LiveLink, MAX_LOG_LINES, MAX_RECENT_EDITS,
    diff_line_summary,
};
pub use agent_providers::{
    AgentCliInvocation, AgentStreamChunk, ProviderLane, ProviderStatus, RuntimeMode,
    build_acp_request, build_cli_invocation, discover_providers, discover_with_paths,
    parse_acp_line, parse_stream_line, resolve_agent_binary, validate_agent_binary,
};
pub use agent_runner::models::{
    AgentCatalog, ModelInfo, discover_agent_catalog, discover_agent_models, valid_model_id,
};
pub use agent_runner::reasoning_levels;
pub use agent_runner::{AgentRunRequest, AgentStreamEvent, live_agent_support};
pub use agent_threads::{
    AgentApproval, AgentFileChange, AgentPreferences, AgentThread, AgentThreadStore,
    AgentThreadsSnapshot, AgentToolCall, AgentTurn, AgentUsage, ThreadStatus,
    create_thread_worktree, remove_thread_worktree,
};
pub use diff_highlight::{
    MAX_HIGHLIGHT_SOURCE_BYTES, MAX_INTRALINE_BYTES, compute_intraline_emphasis,
    highlight_parsed_diff_partial, highlight_parsed_diff_with_files, language_highlights,
    parse_multi_file_diff,
};
pub use files::{
    DirEntryInfo, FilePreview, FilePreviewReply, FilePreviewWorker, MAX_DIR_ENTRIES,
    MAX_PREVIEW_BYTES, apply_git_status, list_workspace_dir, load_file_preview,
};
pub use fonts::{
    FALLBACK_MONO_FAMILY, FALLBACK_UI_FAMILY, FontChoice, SystemFonts, classify_font,
    discover_system_fonts, discover_system_fonts_async, family_from_font_file,
    has_coding_ligatures, is_nerd_font_family, parse_fc_list, resolve_mono_family,
    resolve_ui_family,
};
pub use forge::{
    ChecksRollup, FORGE_ACTION_TIMEOUT, FORGE_QUERY_TIMEOUT, ForgeKind, ForgeStatus,
    MAX_REVIEW_LIMIT, ReviewCheck, ReviewComment, ReviewDetail, ReviewSummary, ReviewVerdict,
    checkout_review, create_review, detect_forge, forge_kind_for_host, get_review_detail,
    list_reviews, merge_review, parse_gh_pr_list, parse_gh_pr_view, parse_gh_review_comments,
    parse_glab_mr_list, parse_glab_mr_notes, parse_glab_mr_view, parse_remote_url,
    parse_tea_pr_list, submit_review,
};
pub use git::{
    DiffHunk, DiffLine, DiffLineKind, GIT_NETWORK_TIMEOUT, GitBranch, GitDiffOutput, GitLogEntry,
    GitStash, GitStatus, GitStatusItem, GitWorkbenchSnapshot, GutterChange, ParsedFileDiff,
    checkout_branch, commit_diff, commit_diff_parsed, commit_with_options, compute_gutter_diff,
    create_branch, delete_branch, discard_file, discard_hunk, file_diff_parsed, git_commit,
    git_diff_file, git_fetch, git_head_file, git_log, git_pull, git_push, git_repo_root, git_stage,
    git_status, git_unstage, git_workbench_status, list_branches, list_stashes,
    load_workbench_snapshot, parse_unified_diff, stage_all, stage_hunk, stash_apply, stash_drop,
    stash_pop, stash_push, stash_push_with_options, unstage_all, unstage_hunk,
};
pub use git_workbench::{
    DEFAULT_WORKBENCH_LOG_LIMIT, ForgeAction, ForgeReply, ForgeWorker, GitWorkbenchAction,
    GitWorkbenchReply, GitWorkbenchWorker,
};
pub use hub::{GitOp, RequestId, ServiceHub, ServiceHubConfig, ServiceReply};
pub use lsp::{
    LspClient, LspCompletionItem, LspDiagnosticItem, LspEvent, LspLocation, LspRequestId,
    LspServerConfig, LspTextEdit, SHUTDOWN_EXIT_GRACE, SHUTDOWN_REPLY_TIMEOUT,
    default_server_for_language, path_to_file_uri, path_to_uri, read_rpc_message, uri_to_path,
    write_rpc_message,
};
pub use omarchy::{
    OmarchyTheme, load_omarchy_theme, load_omarchy_theme_from, normalize_hex, omarchy_state_dir,
    omarchy_theme_generation, parse_omarchy_colors_toml,
};
pub use org::{
    MAX_ORG_FILE_BYTES, MAX_ORG_FILES, ORG_CLOSED_STATES, ORG_OPEN_STATES, OrgAgendaItem,
    org_agenda_to_json, scan_org_agenda, scan_org_text,
};
pub use plugin_manager::{
    BUNDLE_EXTENSION, BUNDLE_FORMAT, BUNDLE_FORMAT_VERSION, BundleFile, CatalogEntry,
    CatalogEntryFormat, CatalogScanResult, CatalogWarning, InstalledExtension, MANIFEST_FILE,
    PLUGIN_TEMPLATE, PackOptions, PackedBundle, PluginBundle, PluginManifest,
    RESERVED_BUILTIN_NAMES, THEME_TEMPLATE, check_shareable_text, default_bundle_filename,
    discover_local_catalog, inspect_project_source, install_extension_from_git,
    installed_plugin_entry, is_bundle_file_name, is_reserved_builtin_name,
    list_installed_extensions, normalize_repo_spec, pack_extension, parse_and_verify_bundle,
    parse_plugin_manifest, read_and_verify_bundle, remove_extension, scaffold_plugin_project,
    scaffold_theme_project, sha256_hex, update_extension_from_git, validate_name,
};
pub use projects::{
    MAX_PROJECTS, ProjectInfo, discover_projects, discover_projects_with, find_git_dir,
    parse_repot_json, projects_to_json, read_branch, repot_paths,
};
pub use search::{
    FileIndex, MIN_QUALITY_WORD_CHARS, MIN_SCORE_PER_CHAR, PickerCandidate, SearchHit,
    fuzzy_match_with_indices, workspace_grep,
};
pub use stats::{
    ActivityEvent, DAILY_ACTIVITY_DAYS, DailyActivity, StatBucket, StatsPeriod, StatsStore,
    TOP_BUCKETS, WrappedReport, civil_day, default_stats_path,
};
pub use syntax::{
    ExtractedSymbol, SyntaxEngine, SyntaxSpan, SyntaxTokenKind, lex_markdown_line, lex_morrow_line,
    lex_org_line, org_outline, org_symbols,
};
pub use syntax::{
    SyntaxNodeFacts, SyntaxSelect, SyntaxSelection, SyntaxTreeSnapshot, SyntaxTrees, SyntaxWalk,
};
pub use terminal::{
    AnsiSpan, KILL_HUP_GRACE, KILL_TERM_GRACE, MAX_TERM_COLS, MAX_TERM_LINE_CHARS,
    MAX_TERM_RETAINED_CELLS, MAX_TERM_ROWS, MIN_TERM_COLS, SCROLLBACK_LINES, TerminalBuffer,
    TerminalErrorLink, TerminalLine, TerminalSession, TerminalSnapshot, default_shell,
    detect_error_links, interactive_shell_args, strip_ansi,
};
pub use vault::{
    BacklinkHit, MAX_NOTE_BYTES, MAX_SNIPPET_CHARS, MAX_VAULT_NOTES, VaultEdge, VaultGraph,
    VaultNode, build_vault_graph, build_vault_graph_from_docs, normalize_rel_path,
};
pub use watcher::{WatchEvent, WatchEventKind, WorkspaceWatcher};
