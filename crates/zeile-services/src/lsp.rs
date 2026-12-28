//! A small Language Server Protocol client over stdio.
//!
//! The client runs one writer and one reader thread per server and speaks
//! `Content-Length` framed JSON-RPC. Positions are LSP UTF-16 positions; the
//! caller converts with [`zeile_core::DocumentText::byte_to_utf16`] and
//! [`zeile_core::DocumentText::utf16_to_byte`].

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use lsp_types::{
    CompletionResponse, CompletionTextEdit, DiagnosticSeverity, DocumentChangeOperation,
    DocumentChanges, GotoDefinitionResponse, Hover, HoverContents, MarkedString, OneOf,
    PublishDiagnosticsParams, TextEdit, WorkspaceEdit,
};
use serde_json::{Value, json};
use zeile_core::{LanguageId, Utf16Pos};

use crate::Waker;

/// Identifies a request sent with [`LspClient`].
pub type LspRequestId = u64;

/// How long [`LspClient::shutdown`] waits for the `shutdown` reply.
pub const SHUTDOWN_REPLY_TIMEOUT: Duration = Duration::from_millis(400);

/// How long [`LspClient::shutdown`] waits for the process to exit after
/// `exit` before killing it.
pub const SHUTDOWN_EXIT_GRACE: Duration = Duration::from_millis(200);

/// How to start a language server.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LspServerConfig {
    pub command: String,
    pub args: Vec<String>,
    /// The workspace root as a `file://` URI.
    pub root_uri: String,
}

/// A diagnostic in LSP UTF-16 coordinates (zero-based).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LspDiagnosticItem {
    pub path: String,
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// `error`, `warning`, `info`, or `hint`.
    pub severity: String,
    pub message: String,
    pub source: String,
}

/// A location in LSP UTF-16 coordinates (zero-based).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LspLocation {
    pub path: String,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LspCompletionItem {
    pub label: String,
    pub detail: Option<String>,
    /// The text to insert: the item's text edit, `insertText`, or the label.
    pub insert_text: String,
    /// The lowercase completion kind (`function`, `method`, `variable`, ...),
    /// or empty when the server sent none.
    pub kind: String,
    /// The edit replacing the completed range, when the server sent one.
    /// For an insert-and-replace edit this is the `replace` range.
    pub text_edit: Option<LspTextEdit>,
    /// Further edits applied with the completion (e.g. an auto-import).
    pub additional_text_edits: Vec<LspTextEdit>,
}

/// A text edit in LSP UTF-16 coordinates (zero-based).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LspTextEdit {
    pub start_line: u32,
    pub start_char: u32,
    pub end_line: u32,
    pub end_char: u32,
    pub new_text: String,
}

/// Something the server reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspEvent {
    /// The `initialize` handshake finished.
    Initialized,
    Diagnostics {
        path: String,
        items: Vec<LspDiagnosticItem>,
    },
    Hover {
        request_id: LspRequestId,
        markdown: String,
    },
    Definition {
        request_id: LspRequestId,
        locations: Vec<LspLocation>,
    },
    Completion {
        request_id: LspRequestId,
        items: Vec<LspCompletionItem>,
    },
    Rename {
        request_id: LspRequestId,
        edits_by_path: BTreeMap<String, Vec<LspTextEdit>>,
    },
    Formatting {
        request_id: LspRequestId,
        path: String,
        edits: Vec<LspTextEdit>,
    },
    Error(String),
    /// The server's output closed.
    Exited,
}

// ----- framing --------------------------------------------------------------

/// Writes one `Content-Length` framed JSON-RPC message and flushes.
pub fn write_rpc_message<W: Write + ?Sized>(w: &mut W, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    write!(w, "Content-Length: {}\r\n\r\n", body.len())?;
    w.write_all(&body)?;
    w.flush()
}

/// Reads one framed JSON-RPC message. Returns `Ok(None)` at a clean end of
/// stream before a new header.
pub fn read_rpc_message<R: BufRead + ?Sized>(r: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    let mut saw_header = false;
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            if saw_header {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "eof inside header",
                ));
            }
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_header {
                break;
            }
            continue;
        }
        saw_header = true;
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length =
                Some(value.trim().parse().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "bad Content-Length")
                })?);
        }
    }
    let len = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length"))?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

// ----- URIs -----------------------------------------------------------------

/// `path` made absolute against the current directory, with `.` removed and
/// `..` resolved lexically (symlinks are not followed).
fn absolute_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(c);
                }
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().replace('\\', "/").into_bytes()
}

#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    let mut s = String::from_utf8(bytes).ok()?;
    // `/C:/x` → `C:/x` on Windows-style URIs.
    if s.len() > 2 && s.as_bytes()[0] == b'/' && s.as_bytes()[2] == b':' {
        s.remove(0);
    }
    Some(PathBuf::from(s))
}

/// An absolute `file://` URI for `path`. Relative paths are resolved
/// against [`std::env::current_dir`] first, so `src/main.rs` never turns
/// into `file:///src/main.rs`. Every byte except unreserved characters, `/`,
/// and `:` is percent-encoded (spaces, `#`, `?`, `%`, non-ASCII, ...).
#[must_use]
pub fn path_to_uri(path: &Path) -> String {
    let raw = path_bytes(&absolute_path(path));
    let mut out = String::from("file://");
    if raw.first() != Some(&b'/') {
        out.push('/');
    }
    for b in raw {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Alias of [`path_to_uri`].
#[must_use]
pub fn path_to_file_uri(path: &Path) -> String {
    path_to_uri(path)
}

/// The path of a `file://` URI, percent-decoded. Accepts an empty or
/// `localhost` authority; any query or fragment is ignored. Returns `None`
/// for other schemes, remote hosts, and malformed escapes.
#[must_use]
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = rest.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    path_from_bytes(out)
}

fn uri_display(uri: &str) -> String {
    uri_to_path(uri).map_or_else(|| uri.to_owned(), |p| p.to_string_lossy().into_owned())
}

/// Finds an executable named `name` on `PATH`.
#[must_use]
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The most arguments a user-configured language server may take.
pub const MAX_SERVER_ARGS: usize = 32;

/// The longest single argument a user-configured language server may take, in bytes.
pub const MAX_SERVER_ARG_LEN: usize = 4096;

/// Checks that `path` names an executable Zeile may start directly as a language
/// server: an absolute path (no `PATH` lookup, no shell) to a regular file that is
/// executable and, on Unix, not writable by group or others. Symlinks are followed,
/// so the check applies to the file that would actually run.
pub fn verify_server_executable(path: &Path) -> Result<(), String> {
    let shown = path.display();
    if !path.is_absolute() {
        return Err(format!("{shown}: command must be an absolute path"));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{shown}: command must not contain `..`"));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown}: not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(format!("{shown}: not executable"));
        }
        if mode & 0o022 != 0 {
            return Err(format!("{shown}: writable by group or others"));
        }
    }
    Ok(())
}

impl LspServerConfig {
    /// A user-configured server: `command` is started directly with `args`, never
    /// through a shell or a `PATH` lookup. Fails unless [`verify_server_executable`]
    /// accepts `command` and the arguments stay within [`MAX_SERVER_ARGS`] and
    /// [`MAX_SERVER_ARG_LEN`] without NUL bytes.
    pub fn custom(command: &Path, args: &[String], root: &Path) -> Result<Self, String> {
        verify_server_executable(command)?;
        if args.len() > MAX_SERVER_ARGS {
            return Err(format!("more than {MAX_SERVER_ARGS} arguments"));
        }
        if let Some(bad) = args
            .iter()
            .find(|a| a.len() > MAX_SERVER_ARG_LEN || a.contains('\0'))
        {
            let head: String = bad.chars().take(24).collect();
            return Err(format!("argument `{head}` is too long or contains NUL"));
        }
        let command = command
            .to_str()
            .ok_or_else(|| format!("{}: command is not UTF-8", command.display()))?;
        Ok(Self {
            command: command.to_owned(),
            args: args.to_vec(),
            root_uri: path_to_uri(root),
        })
    }
}

/// The default language server for `language`, when its executable is on
/// `PATH`. `root` is the workspace root.
#[must_use]
pub fn default_server_for_language(language: LanguageId, root: &Path) -> Option<LspServerConfig> {
    let (cmd, args): (&str, &[&str]) = match language {
        LanguageId::Rust => ("rust-analyzer", &[]),
        LanguageId::Morrow => ("morrow", &["lsp"]),
        LanguageId::Go => ("gopls", &[]),
        LanguageId::C => ("clangd", &[]),
        LanguageId::Python => ("pyright-langserver", &["--stdio"]),
        LanguageId::JavaScript => ("typescript-language-server", &["--stdio"]),
        LanguageId::Bash => ("bash-language-server", &["start"]),
        LanguageId::Toml => ("taplo", &["lsp", "stdio"]),
        LanguageId::Json => ("vscode-json-language-server", &["--stdio"]),
        LanguageId::Markdown => ("marksman", &["server"]),
        LanguageId::Org | LanguageId::Sql | LanguageId::Plain => return None,
    };
    let exe = find_on_path(cmd)?;
    Some(LspServerConfig {
        command: exe.to_string_lossy().into_owned(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        root_uri: path_to_uri(root),
    })
}

// ----- response parsing -----------------------------------------------------

fn marked_string(m: MarkedString) -> String {
    match m {
        MarkedString::String(s) => s,
        MarkedString::LanguageString(ls) => format!("```{}\n{}\n```", ls.language, ls.value),
    }
}

/// Hover contents as Markdown; empty for a `null` result.
#[must_use]
pub fn parse_hover(result: Value) -> String {
    let Ok(Some(hover)) = serde_json::from_value::<Option<Hover>>(result) else {
        return String::new();
    };
    match hover.contents {
        HoverContents::Scalar(m) => marked_string(m),
        HoverContents::Array(v) => v
            .into_iter()
            .map(marked_string)
            .collect::<Vec<_>>()
            .join("\n\n"),
        HoverContents::Markup(m) => m.value,
    }
}

/// Locations from a definition-style response.
#[must_use]
pub fn parse_locations(result: Value) -> Vec<LspLocation> {
    let Ok(Some(resp)) = serde_json::from_value::<Option<GotoDefinitionResponse>>(result) else {
        return Vec::new();
    };
    let loc = |uri: &lsp_types::Uri, pos: lsp_types::Position| LspLocation {
        path: uri_display(uri.as_str()),
        line: pos.line as usize,
        col: pos.character as usize,
    };
    match resp {
        GotoDefinitionResponse::Scalar(l) => vec![loc(&l.uri, l.range.start)],
        GotoDefinitionResponse::Array(v) => v.iter().map(|l| loc(&l.uri, l.range.start)).collect(),
        GotoDefinitionResponse::Link(v) => v
            .iter()
            .map(|l| loc(&l.target_uri, l.target_selection_range.start))
            .collect(),
    }
}

/// Completion items from a completion response.
#[must_use]
pub fn parse_completion(result: Value) -> Vec<LspCompletionItem> {
    let Ok(Some(resp)) = serde_json::from_value::<Option<CompletionResponse>>(result) else {
        return Vec::new();
    };
    let items = match resp {
        CompletionResponse::Array(v) => v,
        CompletionResponse::List(l) => l.items,
    };
    items
        .into_iter()
        .map(|item| {
            let edit = item.text_edit.map(|te| match te {
                CompletionTextEdit::Edit(e) => text_edit(e),
                CompletionTextEdit::InsertAndReplace(ir) => text_edit(TextEdit {
                    range: ir.replace,
                    new_text: ir.new_text,
                }),
            });
            let insert_text = match &edit {
                Some(e) => e.new_text.clone(),
                None => item.insert_text.unwrap_or_else(|| item.label.clone()),
            };
            LspCompletionItem {
                kind: item
                    .kind
                    .map(|k| format!("{k:?}").to_ascii_lowercase())
                    .unwrap_or_default(),
                label: item.label,
                detail: item.detail,
                insert_text,
                text_edit: edit,
                additional_text_edits: item
                    .additional_text_edits
                    .unwrap_or_default()
                    .into_iter()
                    .map(text_edit)
                    .collect(),
            }
        })
        .collect()
}

fn text_edit(e: TextEdit) -> LspTextEdit {
    LspTextEdit {
        start_line: e.range.start.line,
        start_char: e.range.start.character,
        end_line: e.range.end.line,
        end_char: e.range.end.character,
        new_text: e.new_text,
    }
}

/// Text edits from a formatting response.
#[must_use]
pub fn parse_text_edits(result: Value) -> Vec<LspTextEdit> {
    serde_json::from_value::<Option<Vec<TextEdit>>>(result)
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .map(text_edit)
        .collect()
}

/// Edits per file path from a `WorkspaceEdit` (rename response).
#[must_use]
pub fn parse_workspace_edit(result: Value) -> BTreeMap<String, Vec<LspTextEdit>> {
    let mut out: BTreeMap<String, Vec<LspTextEdit>> = BTreeMap::new();
    let Ok(Some(edit)) = serde_json::from_value::<Option<WorkspaceEdit>>(result) else {
        return out;
    };
    if let Some(changes) = edit.changes {
        for (uri, edits) in changes {
            out.entry(uri_display(uri.as_str()))
                .or_default()
                .extend(edits.into_iter().map(text_edit));
        }
    }
    let doc_edits = match edit.document_changes {
        Some(DocumentChanges::Edits(v)) => v,
        Some(DocumentChanges::Operations(ops)) => ops
            .into_iter()
            .filter_map(|op| match op {
                DocumentChangeOperation::Edit(e) => Some(e),
                DocumentChangeOperation::Op(_) => None,
            })
            .collect(),
        None => Vec::new(),
    };
    for de in doc_edits {
        let entry = out
            .entry(uri_display(de.text_document.uri.as_str()))
            .or_default();
        for e in de.edits {
            entry.push(text_edit(match e {
                OneOf::Left(e) => e,
                OneOf::Right(a) => a.text_edit,
            }));
        }
    }
    out
}

/// The path and items of a `textDocument/publishDiagnostics` notification.
#[must_use]
pub fn parse_diagnostics(params: Value) -> Option<(String, Vec<LspDiagnosticItem>)> {
    let p: PublishDiagnosticsParams = serde_json::from_value(params).ok()?;
    let path = uri_display(p.uri.as_str());
    let items = p
        .diagnostics
        .into_iter()
        .map(|d| LspDiagnosticItem {
            path: path.clone(),
            line: d.range.start.line as usize,
            col: d.range.start.character as usize,
            end_line: d.range.end.line as usize,
            end_col: d.range.end.character as usize,
            severity: match d.severity {
                Some(DiagnosticSeverity::WARNING) => "warning",
                Some(DiagnosticSeverity::INFORMATION) => "info",
                Some(DiagnosticSeverity::HINT) => "hint",
                _ => "error",
            }
            .to_owned(),
            message: d.message,
            source: d.source.unwrap_or_default(),
        })
        .collect();
    Some((path, items))
}

// ----- client ---------------------------------------------------------------

enum PendingKind {
    Initialize,
    Hover,
    Definition,
    Completion,
    Rename,
    Formatting { path: String },
    Shutdown(Sender<()>),
}

enum WriterMsg {
    /// Write immediately, even before initialization finished.
    Now(Value),
    /// Write once initialized; held back until then.
    Queued(Value),
    /// Initialization finished: flush held-back messages.
    Ready,
    Close,
}

struct Shared {
    pending: Mutex<HashMap<LspRequestId, PendingKind>>,
    initialized: AtomicBool,
    exited: AtomicBool,
    events: Sender<LspEvent>,
    waker: Option<Waker>,
}

impl Shared {
    fn emit(&self, event: LspEvent) {
        let _ = self.events.send(event);
        if let Some(w) = &self.waker {
            w();
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<LspRequestId, PendingKind>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running language server connection.
pub struct LspClient {
    config: LspServerConfig,
    next_id: AtomicU64,
    outgoing: Sender<WriterMsg>,
    events: Receiver<LspEvent>,
    shared: Arc<Shared>,
    child: Option<Child>,
    shut_down: bool,
}

impl std::fmt::Debug for LspClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspClient")
            .field("config", &self.config)
            .field("initialized", &self.is_initialized())
            .finish_non_exhaustive()
    }
}

fn writer_loop(mut w: impl Write, rx: &Receiver<WriterMsg>) {
    let mut ready = false;
    let mut held: Vec<Value> = Vec::new();
    for msg in rx {
        let result = match msg {
            WriterMsg::Now(v) => write_rpc_message(&mut w, &v),
            WriterMsg::Queued(v) if ready => write_rpc_message(&mut w, &v),
            WriterMsg::Queued(v) => {
                held.push(v);
                Ok(())
            }
            WriterMsg::Ready => {
                ready = true;
                held.drain(..)
                    .try_for_each(|v| write_rpc_message(&mut w, &v))
            }
            WriterMsg::Close => break,
        };
        if result.is_err() {
            break;
        }
    }
}

fn server_request_reply(method: &str, params: &Value) -> Value {
    match method {
        "workspace/configuration" => {
            let n = params
                .get("items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            json!({ "result": vec![Value::Null; n] })
        }
        "window/workDoneProgress/create"
        | "client/registerCapability"
        | "client/unregisterCapability"
        | "window/showMessageRequest"
        | "workspace/diagnostic/refresh"
        | "workspace/semanticTokens/refresh"
        | "workspace/inlayHint/refresh"
        | "workspace/codeLens/refresh" => json!({ "result": null }),
        "workspace/applyEdit" => json!({ "result": { "applied": false } }),
        _ => json!({ "error": { "code": -32601, "message": format!("unsupported: {method}") } }),
    }
}

fn reader_loop(r: impl Read, shared: &Shared, out: &Sender<WriterMsg>) {
    let mut reader = BufReader::new(r);
    loop {
        let msg = match read_rpc_message(&mut reader) {
            Ok(Some(m)) => m,
            Ok(None) => break,
            Err(e) => {
                shared.emit(LspEvent::Error(format!("lsp read error: {e}")));
                break;
            }
        };
        let method = msg.get("method").and_then(Value::as_str);
        let id = msg.get("id").cloned();
        match (method, id) {
            (Some(method), Some(id)) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let mut reply = server_request_reply(method, &params);
                reply["jsonrpc"] = json!("2.0");
                reply["id"] = id;
                let _ = out.send(WriterMsg::Now(reply));
            }
            (Some(method), None) => {
                if method == "textDocument/publishDiagnostics" {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    if let Some((path, items)) = parse_diagnostics(params) {
                        shared.emit(LspEvent::Diagnostics { path, items });
                    }
                }
            }
            (None, Some(id)) => handle_response(&msg, id.as_u64(), shared, out),
            (None, None) => {}
        }
    }
    shared.exited.store(true, Ordering::SeqCst);
    shared.emit(LspEvent::Exited);
}

fn handle_response(msg: &Value, id: Option<u64>, shared: &Shared, out: &Sender<WriterMsg>) {
    let Some(id) = id else { return };
    let Some(kind) = shared.pending().remove(&id) else {
        return; // cancelled or unknown
    };
    if let Some(err) = msg.get("error") {
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        let what = match &kind {
            PendingKind::Initialize => "initialize",
            PendingKind::Hover => "hover",
            PendingKind::Definition => "definition",
            PendingKind::Completion => "completion",
            PendingKind::Rename => "rename",
            PendingKind::Formatting { .. } => "formatting",
            PendingKind::Shutdown(tx) => {
                let _ = tx.send(());
                return;
            }
        };
        // -32800 is RequestCancelled: not worth surfacing.
        if err.get("code").and_then(Value::as_i64) != Some(-32800) {
            shared.emit(LspEvent::Error(format!("{what} failed: {message}")));
        }
        return;
    }
    let result = msg.get("result").cloned().unwrap_or(Value::Null);
    let event = match kind {
        PendingKind::Initialize => {
            let _ = out.send(WriterMsg::Now(json!({
                "jsonrpc": "2.0", "method": "initialized", "params": {}
            })));
            let _ = out.send(WriterMsg::Ready);
            shared.initialized.store(true, Ordering::SeqCst);
            LspEvent::Initialized
        }
        PendingKind::Hover => LspEvent::Hover {
            request_id: id,
            markdown: parse_hover(result),
        },
        PendingKind::Definition => LspEvent::Definition {
            request_id: id,
            locations: parse_locations(result),
        },
        PendingKind::Completion => LspEvent::Completion {
            request_id: id,
            items: parse_completion(result),
        },
        PendingKind::Rename => LspEvent::Rename {
            request_id: id,
            edits_by_path: parse_workspace_edit(result),
        },
        PendingKind::Formatting { path } => LspEvent::Formatting {
            request_id: id,
            path,
            edits: parse_text_edits(result),
        },
        PendingKind::Shutdown(tx) => {
            let _ = tx.send(());
            return;
        }
    };
    shared.emit(event);
}

fn initialize_params(root_uri: &str) -> Value {
    let name = uri_to_path(root_uri)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "workspace".to_owned());
    json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "zeile", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": root_uri,
        "workspaceFolders": [{ "uri": root_uri, "name": name }],
        "capabilities": {
            "general": { "positionEncodings": ["utf-16"] },
            "window": { "workDoneProgress": true },
            "workspace": {
                "configuration": true,
                "workspaceFolders": true,
                "applyEdit": false,
                "workspaceEdit": { "documentChanges": true }
            },
            "textDocument": {
                "synchronization": { "didSave": true, "dynamicRegistration": false },
                "hover": { "contentFormat": ["markdown", "plaintext"] },
                "definition": { "linkSupport": true },
                "completion": {
                    "completionItem": { "snippetSupport": false, "documentationFormat": ["markdown", "plaintext"] }
                },
                "rename": { "prepareSupport": false },
                "formatting": {},
                "publishDiagnostics": { "relatedInformation": false, "versionSupport": true }
            }
        }
    })
}

fn text_document_position(path: &Path, pos: Utf16Pos) -> Value {
    json!({
        "textDocument": { "uri": path_to_uri(path) },
        "position": { "line": pos.line, "character": pos.character }
    })
}

impl LspClient {
    /// Starts the server process and begins the `initialize` handshake.
    /// [`LspEvent::Initialized`] arrives once it completes; messages sent
    /// before then are held back and flushed afterwards.
    pub fn spawn(config: LspServerConfig) -> Result<Self, String> {
        Self::spawn_with_waker(config, None)
    }

    /// Like [`LspClient::spawn`]; `waker` runs after every event.
    pub fn spawn_with_waker(config: LspServerConfig, waker: Option<Waker>) -> Result<Self, String> {
        let mut child = Command::new(&config.command)
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", config.command))?;
        let stdin = child.stdin.take().ok_or("no stdin pipe")?;
        let stdout = child.stdout.take().ok_or("no stdout pipe")?;
        let mut client = Self::connect(stdout, stdin, config, waker)?;
        client.child = Some(child);
        Ok(client)
    }

    /// Runs the client over arbitrary streams, e.g. an in-process pipe to a
    /// mock server. `reader` is the server's output, `writer` its input.
    pub fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        config: LspServerConfig,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let (out_tx, out_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            initialized: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            events: ev_tx,
            waker,
        });
        thread::Builder::new()
            .name("zeile-lsp-writer".into())
            .spawn(move || writer_loop(writer, &out_rx))
            .map_err(|e| e.to_string())?;
        let reader_shared = Arc::clone(&shared);
        let reader_out = out_tx.clone();
        thread::Builder::new()
            .name("zeile-lsp-reader".into())
            .spawn(move || reader_loop(reader, &reader_shared, &reader_out))
            .map_err(|e| e.to_string())?;
        let client = Self {
            next_id: AtomicU64::new(1),
            outgoing: out_tx,
            events: ev_rx,
            shared,
            child: None,
            shut_down: false,
            config,
        };
        let id = client.alloc(PendingKind::Initialize);
        client.send(WriterMsg::Now(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": initialize_params(&client.config.root_uri),
        })));
        Ok(client)
    }

    #[must_use]
    pub fn config(&self) -> &LspServerConfig {
        &self.config
    }

    /// True once the `initialize` handshake completed.
    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.shared.initialized.load(Ordering::SeqCst)
    }

    /// True once the server's output closed.
    #[must_use]
    pub fn has_exited(&self) -> bool {
        self.shared.exited.load(Ordering::SeqCst)
    }

    fn send(&self, msg: WriterMsg) {
        let _ = self.outgoing.send(msg);
    }

    fn alloc(&self, kind: PendingKind) -> LspRequestId {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.shared.pending().insert(id, kind);
        id
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(WriterMsg::Queued(json!({
            "jsonrpc": "2.0", "method": method, "params": params
        })));
    }

    fn request(&self, kind: PendingKind, method: &str, params: Value) -> LspRequestId {
        let id = self.alloc(kind);
        self.send(WriterMsg::Queued(json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        })));
        id
    }

    pub fn did_open(&self, path: &Path, language_id: &str, version: i32, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": path_to_uri(path), "languageId": language_id, "version": version, "text": text
            }}),
        );
    }

    /// Sends the full new text of the document.
    pub fn did_change(&self, path: &Path, version: i32, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": path_to_uri(path), "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    /// Sends ranged changes, applied in order (for servers using incremental sync).
    pub fn did_change_incremental(&self, path: &Path, version: i32, edits: &[LspTextEdit]) {
        let changes: Vec<Value> = edits
            .iter()
            .map(|e| {
                json!({
                    "range": {
                        "start": { "line": e.start_line, "character": e.start_char },
                        "end": { "line": e.end_line, "character": e.end_char }
                    },
                    "text": e.new_text
                })
            })
            .collect();
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": path_to_uri(path), "version": version },
                "contentChanges": changes
            }),
        );
    }

    pub fn did_save(&self, path: &Path, text: Option<&str>) {
        let mut params = json!({ "textDocument": { "uri": path_to_uri(path) } });
        if let Some(text) = text {
            params["text"] = json!(text);
        }
        self.notify("textDocument/didSave", params);
    }

    pub fn did_close(&self, path: &Path) {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
        );
    }

    pub fn request_hover(&self, path: &Path, pos: Utf16Pos) -> LspRequestId {
        self.request(
            PendingKind::Hover,
            "textDocument/hover",
            text_document_position(path, pos),
        )
    }

    pub fn request_definition(&self, path: &Path, pos: Utf16Pos) -> LspRequestId {
        self.request(
            PendingKind::Definition,
            "textDocument/definition",
            text_document_position(path, pos),
        )
    }

    pub fn request_completion(&self, path: &Path, pos: Utf16Pos) -> LspRequestId {
        self.request(
            PendingKind::Completion,
            "textDocument/completion",
            text_document_position(path, pos),
        )
    }

    pub fn request_rename(&self, path: &Path, pos: Utf16Pos, new_name: &str) -> LspRequestId {
        let mut params = text_document_position(path, pos);
        params["newName"] = json!(new_name);
        self.request(PendingKind::Rename, "textDocument/rename", params)
    }

    pub fn request_formatting(
        &self,
        path: &Path,
        tab_size: u32,
        insert_spaces: bool,
    ) -> LspRequestId {
        self.request(
            PendingKind::Formatting {
                path: path.to_string_lossy().into_owned(),
            },
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "options": { "tabSize": tab_size, "insertSpaces": insert_spaces }
            }),
        )
    }

    /// Cancels a request; a late response is dropped silently.
    pub fn cancel_request(&self, id: LspRequestId) {
        if self.shared.pending().remove(&id).is_some() {
            self.notify("$/cancelRequest", json!({ "id": id }));
        }
    }

    /// Every event received so far, without blocking.
    #[must_use]
    pub fn try_recv_events(&self) -> Vec<LspEvent> {
        self.events.try_iter().collect()
    }

    /// Waits up to `timeout` for the next event.
    #[must_use]
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<LspEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// Sends `shutdown` and `exit`, closes the connection, and reaps the
    /// process. A well-behaved server gets up to [`SHUTDOWN_REPLY_TIMEOUT`]
    /// to answer `shutdown` and [`SHUTDOWN_EXIT_GRACE`] to exit afterwards;
    /// then it is killed. Idempotent.
    pub fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        if self.is_initialized() && !self.has_exited() {
            let (tx, rx) = mpsc::channel();
            let id = self.alloc(PendingKind::Shutdown(tx));
            self.send(WriterMsg::Queued(json!({
                "jsonrpc": "2.0", "id": id, "method": "shutdown", "params": null
            })));
            let _ = rx.recv_timeout(SHUTDOWN_REPLY_TIMEOUT);
            self.send(WriterMsg::Queued(
                json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
            ));
        }
        self.send(WriterMsg::Close);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + SHUTDOWN_EXIT_GRACE;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if self.shut_down {
            return;
        }
        self.send(WriterMsg::Queued(
            json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
        ));
        self.send(WriterMsg::Close);
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[cfg(unix)]
    fn write_exe(dir: &Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    #[cfg(unix)]
    #[test]
    fn custom_server_requires_a_safe_absolute_executable() {
        let dir = crate::test_support::TempDir::new("lsp-custom");
        let good = write_exe(dir.path(), "good-ls", 0o755);
        let config =
            LspServerConfig::custom(&good, &["--stdio".to_owned()], dir.path()).expect("accepted");
        assert_eq!(config.command, good.to_str().unwrap());
        assert_eq!(config.args, ["--stdio"]);
        assert!(config.root_uri.starts_with("file://"));

        let err = |p: &Path| LspServerConfig::custom(p, &[], dir.path()).unwrap_err();
        assert!(err(Path::new("good-ls")).contains("absolute"));
        assert!(err(&dir.path().join("sub/../good-ls")).contains(".."));
        assert!(err(&dir.path().join("missing")).contains("missing"));
        assert!(err(dir.path()).contains("regular file"));
        assert!(err(&write_exe(dir.path(), "plain", 0o644)).contains("not executable"));
        assert!(err(&write_exe(dir.path(), "shared", 0o777)).contains("writable"));

        let many = vec![String::new(); MAX_SERVER_ARGS + 1];
        assert!(LspServerConfig::custom(&good, &many, dir.path()).is_err());
        let nul = vec!["a\0b".to_owned()];
        assert!(LspServerConfig::custom(&good, &nul, dir.path()).is_err());
    }

    #[test]
    fn framing_round_trip() {
        let mut buf = Vec::new();
        let a = json!({"jsonrpc": "2.0", "id": 1, "method": "x", "params": {"s": "ä€"}});
        let b = json!({"jsonrpc": "2.0", "method": "y"});
        write_rpc_message(&mut buf, &a).expect("write");
        write_rpc_message(&mut buf, &b).expect("write");
        let text = String::from_utf8(buf.clone()).expect("utf8");
        assert!(text.starts_with("Content-Length: "));
        let mut r = BufReader::new(Cursor::new(buf));
        assert_eq!(read_rpc_message(&mut r).expect("read"), Some(a));
        assert_eq!(read_rpc_message(&mut r).expect("read"), Some(b));
        assert_eq!(read_rpc_message(&mut r).expect("read"), None);

        let raw = b"content-length: 2\r\nContent-Type: x\r\n\r\n{}".to_vec();
        let mut r = BufReader::new(Cursor::new(raw));
        assert_eq!(read_rpc_message(&mut r).expect("read"), Some(json!({})));
        let mut bad = BufReader::new(Cursor::new(b"X: 1\r\n\r\n{}".to_vec()));
        assert!(read_rpc_message(&mut bad).is_err());
    }

    #[test]
    fn uri_round_trip() {
        let p = Path::new("/home/user/my project/ä.rs");
        let uri = path_to_uri(p);
        assert_eq!(uri, "file:///home/user/my%20project/%C3%A4.rs");
        assert_eq!(uri_to_path(&uri).as_deref(), Some(p));
        assert!(uri.parse::<lsp_types::Uri>().is_ok());
        assert_eq!(uri_to_path("http://x"), None);
        assert_eq!(uri_to_path("file://remote-host/x"), None);
        assert_eq!(
            uri_to_path("file://localhost/a%20b").as_deref(),
            Some(Path::new("/a b"))
        );
        assert_eq!(uri_to_path("file:///a%2"), None);
    }

    #[test]
    fn special_characters_round_trip() {
        let p = Path::new("/ws/we ird/#hash?q=1&x%41;[1]+ü€😀.rs");
        let uri = path_to_uri(p);
        assert_eq!(
            uri,
            "file:///ws/we%20ird/%23hash%3Fq%3D1%26x%2541%3B%5B1%5D%2B%C3%BC%E2%82%AC%F0%9F%98%80.rs"
        );
        for forbidden in [' ', '#', '?', '[', ']'] {
            assert!(!uri.contains(forbidden), "{uri}");
        }
        assert!(uri.parse::<lsp_types::Uri>().is_ok());
        assert_eq!(uri_to_path(&uri).as_deref(), Some(p));
        // An unescaped query or fragment is not part of the path.
        assert_eq!(
            uri_to_path("file:///a/b.rs#L3").as_deref(),
            Some(Path::new("/a/b.rs"))
        );
    }

    #[test]
    fn relative_paths_become_absolute_uris() {
        let cwd = std::env::current_dir().expect("cwd");
        let uri = path_to_uri(Path::new("src/main.rs"));
        assert_ne!(uri, "file:///src/main.rs");
        assert_eq!(uri, path_to_uri(&cwd.join("src/main.rs")));
        assert_eq!(uri_to_path(&uri), Some(cwd.join("src/main.rs")));
        assert!(uri.parse::<lsp_types::Uri>().is_ok());
        // `.` and `..` are resolved lexically.
        assert_eq!(
            path_to_uri(Path::new("./a/../src/./main.rs")),
            path_to_uri(&cwd.join("src/main.rs"))
        );
        assert_eq!(path_to_uri(Path::new("/ws/a/../b.rs")), "file:///ws/b.rs");
        assert_eq!(path_to_file_uri(Path::new("/x")), "file:///x");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_round_trip() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(std::ffi::OsStr::from_bytes(b"/ws/bad\xFFname.rs"));
        let uri = path_to_uri(p);
        assert_eq!(uri, "file:///ws/bad%FFname.rs");
        assert_eq!(uri_to_path(&uri).as_deref(), Some(p));
    }

    #[test]
    fn completion_keeps_text_edits() {
        let range = |l: u32, a: u32, b: u32| json!({"start": {"line": l, "character": a}, "end": {"line": l, "character": b}});
        let items = parse_completion(json!([
            {"label": "push", "textEdit": {"range": range(3, 4, 6), "newText": "push()"},
             "additionalTextEdits": [{"range": range(0, 0, 0), "newText": "use std::vec::Vec;\n"}]},
            {"label": "len", "textEdit": {"newText": "len()", "insert": range(1, 2, 4), "replace": range(1, 2, 9)}},
            {"label": "plain"}
        ]));
        assert_eq!(
            items[0].text_edit,
            Some(LspTextEdit {
                start_line: 3,
                start_char: 4,
                end_line: 3,
                end_char: 6,
                new_text: "push()".into()
            })
        );
        assert_eq!(items[0].insert_text, "push()");
        assert_eq!(items[0].additional_text_edits.len(), 1);
        assert_eq!(
            items[0].additional_text_edits[0].new_text,
            "use std::vec::Vec;\n"
        );
        let len = items[1].text_edit.as_ref().expect("insert-and-replace");
        assert_eq!(
            (len.start_char, len.end_char),
            (2, 9),
            "uses the replace range"
        );
        assert_eq!(len.new_text, "len()");
        assert_eq!(items[2].text_edit, None);
        assert!(items[2].additional_text_edits.is_empty());
        assert_eq!(items[2].insert_text, "plain");
    }

    #[test]
    fn did_close_is_sent_with_absolute_uri() {
        let (client_read, mut server_write) = std::io::pipe().expect("pipe");
        let (server_read, client_write) = std::io::pipe().expect("pipe");
        let config = LspServerConfig {
            command: "mock".into(),
            args: Vec::new(),
            root_uri: "file:///ws".into(),
        };
        let client = LspClient::connect(client_read, client_write, config, None).expect("connect");
        client.did_close(Path::new("/ws/my file.rs"));
        let mut r = BufReader::new(server_read);
        let init = read_rpc_message(&mut r).expect("read").expect("initialize");
        assert_eq!(init["method"], "initialize");
        write_rpc_message(
            &mut server_write,
            &json!({"jsonrpc": "2.0", "id": init["id"], "result": {"capabilities": {}}}),
        )
        .expect("write");
        let initialized = read_rpc_message(&mut r)
            .expect("read")
            .expect("initialized");
        assert_eq!(initialized["method"], "initialized");
        let close = read_rpc_message(&mut r).expect("read").expect("didClose");
        assert_eq!(close["method"], "textDocument/didClose");
        assert_eq!(
            close["params"]["textDocument"]["uri"],
            "file:///ws/my%20file.rs"
        );
    }

    #[test]
    fn parses_response_shapes() {
        assert_eq!(parse_hover(Value::Null), "");
        assert_eq!(
            parse_hover(json!({"contents": {"kind": "markdown", "value": "**x**"}})),
            "**x**"
        );
        assert_eq!(
            parse_hover(json!({"contents": [{"language": "rust", "value": "fn f()"}, "doc"]})),
            "```rust\nfn f()\n```\n\ndoc"
        );
        let link = json!([{
            "targetUri": "file:///a.rs",
            "targetRange": {"start": {"line": 1, "character": 0}, "end": {"line": 3, "character": 1}},
            "targetSelectionRange": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 4}}
        }]);
        assert_eq!(
            parse_locations(link),
            vec![LspLocation {
                path: "/a.rs".into(),
                line: 1,
                col: 3
            }]
        );
        let items = parse_completion(json!({"isIncomplete": false, "items": [
            {"label": "foo", "kind": 3, "detail": "fn()"},
            {"label": "bar", "insertText": "bar()", "kind": 2},
            {"label": "baz", "textEdit": {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "newText": "baz!"}}
        ]}));
        assert_eq!(items[0].kind, "function");
        assert_eq!(items[0].insert_text, "foo");
        assert_eq!(items[1].kind, "method");
        assert_eq!(items[1].insert_text, "bar()");
        assert_eq!(items[2].insert_text, "baz!");
        assert_eq!(items[2].kind, "");
        assert_eq!(items[2].text_edit.as_ref().map(|e| e.end_char), Some(1));
        let edit = |l: u32, t: &str| json!({"range": {"start": {"line": l, "character": 0}, "end": {"line": l, "character": 2}}, "newText": t});
        let ws = parse_workspace_edit(json!({
            "changes": {"file:///a.rs": [edit(0, "x")]},
            "documentChanges": [{"textDocument": {"uri": "file:///b.rs", "version": 1}, "edits": [edit(2, "y")]}]
        }));
        assert_eq!(
            ws.keys().cloned().collect::<Vec<_>>(),
            vec!["/a.rs".to_owned(), "/b.rs".to_owned()]
        );
        assert_eq!(ws["/b.rs"][0].start_line, 2);
        assert_eq!(parse_text_edits(json!([edit(4, "z")]))[0].new_text, "z");
        assert!(parse_text_edits(Value::Null).is_empty());
    }
}
