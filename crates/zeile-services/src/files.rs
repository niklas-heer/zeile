//! Workspace-confined file browsing: one-level directory listings for the
//! file tree and syntax-highlighted previews for the picker and palette.
//!
//! Every path is relative to a workspace root. Absolute paths, `..`, and
//! symbolic links that resolve outside the canonical root are rejected, so a
//! listing or preview can never read outside the workspace.
//!
//! [`FilePreviewWorker`] loads previews on a background thread. Requests are
//! latest-wins: while the user moves through a list, only the newest preview
//! is loaded and delivered, so the UI thread never blocks on disk or parsing.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use ignore::{DirEntry, WalkBuilder};
use zeile_core::{BufferId, DocumentText, LanguageId, Revision};

use crate::Waker;
use crate::git::GitStatusItem;
use crate::hub::RequestId;
use crate::search::SKIPPED_DIRS;
use crate::syntax::{SyntaxEngine, SyntaxSpan};

/// Most entries [`list_workspace_dir`] returns.
pub const MAX_DIR_ENTRIES: usize = 500;

/// Most bytes [`load_file_preview`] reads.
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;

/// Directory entries read before sorting stops collecting more.
const MAX_DIR_SCAN: usize = 20_000;

/// One entry of a workspace directory listing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DirEntryInfo {
    pub name: String,
    /// The path relative to the workspace root, with `/` separators.
    pub rel_path: String,
    pub is_dir: bool,
    /// File size in bytes; zero for directories.
    pub size: u64,
    /// A [`GitStatusItem::status`] (`modified`, `untracked`, …) once
    /// [`apply_git_status`] has run; directories take the status of their
    /// first changed descendant.
    pub git_status: Option<String>,
}

/// A text preview of a workspace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreview {
    pub rel_path: String,
    pub language: LanguageId,
    /// The first lines of the file, without line breaks.
    pub lines: Vec<String>,
    /// Highlight spans keyed by zero-based line in `lines`.
    pub spans: BTreeMap<usize, Vec<SyntaxSpan>>,
    /// True when the file has more than `lines` shows.
    pub truncated: bool,
    /// The file's size on disk.
    pub file_size: u64,
}

/// Resolves `rel` inside `root`, returning the canonical root and target.
/// Rejects absolute paths, `..`, and anything that resolves outside `root`.
fn resolve_inside(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let rel = rel.trim();
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("path leaves the workspace: {rel}"));
    }
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot open the workspace root: {e}"))?;
    let target = root
        .join(rel_path)
        .canonicalize()
        .map_err(|e| format!("cannot open {rel}: {e}"))?;
    if !target.starts_with(&root) {
        return Err(format!("path leaves the workspace: {rel}"));
    }
    Ok((root, target))
}

/// `path` relative to `root` with `/` separators.
fn rel_string(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Lists one directory of the workspace: directories first, then files,
/// each sorted case-insensitively, at most [`MAX_DIR_ENTRIES`] entries.
/// `rel_dir` is relative to `root` (`""` or `"."` for the root itself).
///
/// Hidden files are shown; `.gitignore` rules apply (as in the file index),
/// and `.git`, `target`, and `node_modules` are skipped. Entries whose
/// symbolic links lead outside the workspace are left out.
///
/// # Errors
///
/// When `rel_dir` leaves the workspace, does not exist, or is not a
/// directory.
pub fn list_workspace_dir(root: &Path, rel_dir: &str) -> Result<Vec<DirEntryInfo>, String> {
    let (root, dir) = resolve_inside(root, rel_dir)?;
    if !dir.is_dir() {
        return Err(format!("not a directory: {rel_dir}"));
    }
    let walker = WalkBuilder::new(&dir)
        .max_depth(Some(1))
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .parents(true)
        .filter_entry(|e: &DirEntry| {
            !e.file_name()
                .to_str()
                .is_some_and(|n| SKIPPED_DIRS.contains(&n))
        })
        .build();
    let mut out = Vec::new();
    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        if out.len() >= MAX_DIR_SCAN {
            break;
        }
        let path = entry.path();
        let is_symlink = entry.path_is_symlink();
        if is_symlink {
            match path.canonicalize() {
                Ok(real) if real.starts_with(&root) => {}
                _ => continue,
            }
        }
        // `fs::metadata` follows a link that stays inside the workspace.
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        out.push(DirEntryInfo {
            name: entry.file_name().to_string_lossy().into_owned(),
            rel_path: rel_string(&root, path),
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            git_status: None,
        });
    }
    out.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            match a.name.to_lowercase().cmp(&b.name.to_lowercase()) {
                CmpOrdering::Equal => a.name.cmp(&b.name),
                other => other,
            }
        })
    });
    out.truncate(MAX_DIR_ENTRIES);
    Ok(out)
}

/// Fills [`DirEntryInfo::git_status`] from `git status` items whose paths
/// are relative to the same root as the entries.
pub fn apply_git_status(entries: &mut [DirEntryInfo], status: &[GitStatusItem]) {
    for entry in entries {
        entry.git_status = if entry.is_dir {
            let prefix = format!("{}/", entry.rel_path);
            status
                .iter()
                .find(|s| s.path.starts_with(&prefix))
                .map(|s| s.status.clone())
        } else {
            status
                .iter()
                .find(|s| s.path == entry.rel_path)
                .map(|s| s.status.clone())
        };
    }
}

/// A preview must see the whole file to detect ambiguous function names.
/// Refuse oversized input instead of parsing a possibly misleading prefix.
pub(crate) fn read_embed(root: &Path, rel: &str) -> Result<DocumentText, &'static str> {
    use crate::syntax::RUST_SNIPPET_MAX_DOC_BYTES as LIMIT;

    let (root, path) = resolve_inside(root, rel).map_err(|_| "Cannot find this workspace file")?;
    // One stable path per card, including when a symlink is retargeted.
    if path != root.join(rel)
        || zeile_core::document::code_embed_language(&path).is_none()
        || !path.is_file()
    {
        return Err("Use a direct path to a supported source file in this workspace");
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(LIMIT as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| "Cannot read the source file")?;
    if bytes.len() > LIMIT {
        return Err("Source is too large for a snippet");
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "Expected UTF-8 source")?;
    if text.contains('\0') {
        return Err("Expected UTF-8 source");
    }
    Ok(DocumentText::from(text))
}

/// Loads the first `max_lines` lines (and at most [`MAX_PREVIEW_BYTES`]) of
/// a workspace file with Tree-sitter (or built-in lexer) highlight spans.
///
/// # Errors
///
/// When `rel_path` leaves the workspace, is not a readable file, or looks
/// binary (contains a NUL byte).
pub fn load_file_preview(
    root: &Path,
    rel_path: &str,
    max_lines: usize,
) -> Result<FilePreview, String> {
    load_preview_with(&mut SyntaxEngine::new(), root, rel_path, max_lines)
}

fn load_preview_with(
    engine: &mut SyntaxEngine,
    root: &Path,
    rel_path: &str,
    max_lines: usize,
) -> Result<FilePreview, String> {
    let (root, path) = resolve_inside(root, rel_path)?;
    let meta = fs::metadata(&path).map_err(|e| format!("cannot read {rel_path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("not a file: {rel_path}"));
    }
    let mut bytes =
        Vec::with_capacity(MAX_PREVIEW_BYTES.min(usize::try_from(meta.len()).unwrap_or(0)));
    fs::File::open(&path)
        .and_then(|f| f.take(MAX_PREVIEW_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read {rel_path}: {e}"))?;
    if bytes.contains(&0) {
        return Err(format!("binary file: {rel_path}"));
    }
    let mut truncated = bytes.len() > MAX_PREVIEW_BYTES;
    bytes.truncate(MAX_PREVIEW_BYTES);
    let text = match std::str::from_utf8(&bytes) {
        Ok(s) => s.to_owned(),
        // A multi-byte character cut by the byte limit: drop its start.
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        truncated = true;
    }
    let language = LanguageId::from_path(&path);
    let mut shown = lines.join("\n");
    if !lines.is_empty() {
        shown.push('\n');
    }
    let doc = DocumentText::from(shown.as_str());
    let id = BufferId(0);
    engine.parse(id, language, Revision(0), &doc);
    let spans = engine.highlight_range(id, &doc, 0..lines.len());
    engine.remove(id);
    Ok(FilePreview {
        rel_path: rel_string(&root, &path),
        language,
        lines,
        spans,
        truncated,
        file_size: meta.len(),
    })
}

// ----- background previews ----------------------------------------------------

/// A preview requested from a [`FilePreviewWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePreviewReply {
    pub request_id: RequestId,
    /// The path as requested.
    pub rel_path: String,
    pub result: Result<FilePreview, String>,
}

struct PreviewJob {
    id: RequestId,
    rel_path: String,
    max_lines: usize,
}

/// Loads file previews on a background thread, latest request wins. See
/// the module docs.
pub struct FilePreviewWorker {
    tx: Option<Sender<PreviewJob>>,
    replies: Receiver<FilePreviewReply>,
    latest: Arc<AtomicU64>,
    next: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FilePreviewWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilePreviewWorker")
            .field("latest", &self.latest.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl FilePreviewWorker {
    /// Starts the worker for `root`. `waker` runs whenever a preview is
    /// ready.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, waker: Option<Waker>) -> Self {
        let root = root.into();
        let (tx, rx) = mpsc::channel::<PreviewJob>();
        let (reply_tx, replies) = mpsc::channel();
        let latest = Arc::new(AtomicU64::new(0));
        let worker_latest = Arc::clone(&latest);
        let thread = thread::Builder::new()
            .name("zeile-preview".to_owned())
            .spawn(move || {
                let mut engine = SyntaxEngine::new();
                while let Ok(first) = rx.recv() {
                    // Only the newest queued request is worth loading.
                    let job = rx.try_iter().last().unwrap_or(first);
                    if job.id.0 != worker_latest.load(Ordering::Acquire) {
                        continue;
                    }
                    let result =
                        load_preview_with(&mut engine, &root, &job.rel_path, job.max_lines);
                    if job.id.0 != worker_latest.load(Ordering::Acquire) {
                        continue;
                    }
                    let sent = reply_tx
                        .send(FilePreviewReply {
                            request_id: job.id,
                            rel_path: job.rel_path,
                            result,
                        })
                        .is_ok();
                    if let Some(w) = &waker {
                        w();
                    }
                    if !sent {
                        break;
                    }
                }
            })
            .ok();
        Self {
            tx: thread.as_ref().map(|_| tx),
            replies,
            latest,
            next: AtomicU64::new(1),
            thread,
        }
    }

    /// Requests a preview of `rel_path`, superseding every earlier request.
    pub fn request(&self, rel_path: &str, max_lines: usize) -> RequestId {
        let id = RequestId(self.next.fetch_add(1, Ordering::Relaxed));
        self.latest.store(id.0, Ordering::Release);
        if let Some(tx) = &self.tx {
            let _ = tx.send(PreviewJob {
                id,
                rel_path: rel_path.to_owned(),
                max_lines,
            });
        }
        id
    }

    /// The reply to the newest request once it is ready. Replies to older
    /// requests are dropped.
    #[must_use]
    pub fn poll(&self) -> Option<FilePreviewReply> {
        let latest = self.latest.load(Ordering::Acquire);
        self.replies
            .try_iter()
            .filter(|r| r.request_id.0 == latest)
            .last()
    }

    /// The id of the newest request, if any.
    #[must_use]
    pub fn latest_request(&self) -> Option<RequestId> {
        match self.latest.load(Ordering::Acquire) {
            0 => None,
            id => Some(RequestId(id)),
        }
    }

    /// Stops the worker thread. Idempotent.
    pub fn shutdown(&mut self) {
        self.tx = None;
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FilePreviewWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn embedded_source_is_confined_and_never_partially_decoded() {
        let dir = TempDir::new("embed");
        dir.write("src/lib.rs", "fn café() {}");
        dir.write("raw.txt", "fn secret() {}");
        dir.write("binary.rs", "fn invalid() {}\0");
        assert_eq!(
            read_embed(dir.path(), "src/lib.rs").unwrap().to_string(),
            "fn café() {}"
        );
        for bad in [
            "src/../raw.txt",
            "raw.txt",
            "binary.rs",
            "src",
            "/etc/passwd",
            "../lib.rs",
        ] {
            assert!(read_embed(dir.path(), bad).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            let other = TempDir::new("outside");
            other.write("private.rs", "fn secret() {}");
            std::os::unix::fs::symlink(other.path(), dir.path().join("link")).unwrap();
            assert!(read_embed(dir.path(), "link/private.rs").is_err());
        }
    }

    fn names(entries: &[DirEntryInfo]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn listing_puts_dirs_first_and_skips_noise() {
        let dir = TempDir::new("list");
        dir.write("b.txt", "bb");
        dir.write("A.md", "a");
        dir.write("zeta/one.rs", "fn one() {}\n");
        dir.write("Alpha/two.rs", "");
        dir.write(".hidden", "h");
        dir.write("target/debug/x", "");
        dir.write("node_modules/pkg/index.js", "");
        dir.write(".git/HEAD", "ref");
        dir.write(".gitignore", "ignored.log\n");
        dir.write("ignored.log", "noise");

        let root = list_workspace_dir(dir.path(), "").expect("lists root");
        assert_eq!(
            names(&root),
            ["Alpha", "zeta", ".gitignore", ".hidden", "A.md", "b.txt"]
        );
        let b = root.iter().find(|e| e.name == "b.txt").expect("b");
        assert_eq!((b.size, b.is_dir, b.rel_path.as_str()), (2, false, "b.txt"));
        assert!(root.iter().all(|e| e.git_status.is_none()));

        let sub = list_workspace_dir(dir.path(), "./zeta").expect("lists sub");
        assert_eq!(names(&sub), ["one.rs"]);
        assert_eq!(sub[0].rel_path, "zeta/one.rs");
        assert!(
            list_workspace_dir(dir.path(), "b.txt").is_err(),
            "not a dir"
        );
        assert!(list_workspace_dir(dir.path(), "missing").is_err());
    }

    #[test]
    fn listing_caps_entries() {
        let dir = TempDir::new("cap");
        for i in 0..(MAX_DIR_ENTRIES + 20) {
            dir.write(&format!("f{i:04}.txt"), "");
        }
        let entries = list_workspace_dir(dir.path(), ".").expect("lists");
        assert_eq!(entries.len(), MAX_DIR_ENTRIES);
        assert_eq!(entries[0].name, "f0000.txt");
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        let dir = TempDir::new("traverse");
        dir.write("inner/file.txt", "x");
        for bad in ["..", "inner/../..", "../etc", "/etc", "inner/../../x"] {
            assert!(list_workspace_dir(dir.path(), bad).is_err(), "{bad}");
            assert!(load_file_preview(dir.path(), bad, 10).is_err(), "{bad}");
        }
        // `..` that stays inside is still refused: paths must be plain.
        assert!(list_workspace_dir(dir.path(), "inner/..").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_escaping_the_root_are_rejected_and_hidden() {
        let outside = TempDir::new("outside");
        outside.write("secret.txt", "top secret");
        let dir = TempDir::new("links");
        dir.write("real/ok.txt", "fine");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("escape")).expect("dir link");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("secret.txt"),
        )
        .expect("file link");
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("inside"))
            .expect("inner link");

        let root = list_workspace_dir(dir.path(), "").expect("lists");
        assert_eq!(
            names(&root),
            ["inside", "real"],
            "escaping links are hidden"
        );
        assert!(root[0].is_dir, "inner links are followed");
        assert!(list_workspace_dir(dir.path(), "escape").is_err());
        assert!(load_file_preview(dir.path(), "escape/secret.txt", 5).is_err());
        assert!(load_file_preview(dir.path(), "secret.txt", 5).is_err());
        assert!(load_file_preview(dir.path(), "inside/ok.txt", 5).is_ok());
    }

    #[test]
    fn git_status_marks_files_and_parent_dirs() {
        let mut entries = vec![
            DirEntryInfo {
                name: "src".into(),
                rel_path: "src".into(),
                is_dir: true,
                size: 0,
                git_status: None,
            },
            DirEntryInfo {
                name: "a.rs".into(),
                rel_path: "a.rs".into(),
                is_dir: false,
                size: 1,
                git_status: None,
            },
            DirEntryInfo {
                name: "srcx".into(),
                rel_path: "srcx".into(),
                is_dir: true,
                size: 0,
                git_status: None,
            },
        ];
        let status = |path: &str, status: &str| GitStatusItem {
            path: path.into(),
            staged: false,
            unstaged: true,
            status: status.into(),
        };
        apply_git_status(
            &mut entries,
            &[
                status("src/lib.rs", "modified"),
                status("a.rs", "untracked"),
            ],
        );
        assert_eq!(entries[0].git_status.as_deref(), Some("modified"));
        assert_eq!(entries[1].git_status.as_deref(), Some("untracked"));
        assert_eq!(entries[2].git_status, None, "prefix must end at a slash");
    }

    #[test]
    fn text_previews_are_highlighted_and_bounded() {
        let dir = TempDir::new("preview");
        let src = "fn main() {\n    let x = 1;\n}\n// end\n";
        dir.write("src/main.rs", src);
        let p = load_file_preview(dir.path(), "src/main.rs", 3).expect("preview");
        assert_eq!(p.rel_path, "src/main.rs");
        assert_eq!(p.language, LanguageId::Rust);
        assert_eq!(p.lines, ["fn main() {", "    let x = 1;", "}"]);
        assert!(p.truncated);
        assert_eq!(p.file_size, src.len() as u64);
        assert!(
            p.spans[&0]
                .iter()
                .any(|s| s.kind == crate::syntax::SyntaxTokenKind::Keyword),
            "{:?}",
            p.spans
        );
        let all = load_file_preview(dir.path(), "src/main.rs", 100).expect("preview");
        assert_eq!(all.lines.len(), 4);
        assert!(!all.truncated);

        // Large files stop at the byte limit, on a char boundary.
        let big = "é".repeat(MAX_PREVIEW_BYTES);
        dir.write("big.txt", &big);
        let p = load_file_preview(dir.path(), "big.txt", 10).expect("preview");
        assert!(p.truncated);
        assert_eq!(p.lines[0].len(), MAX_PREVIEW_BYTES);
        assert!(p.lines[0].chars().all(|c| c == 'é'));

        dir.write("empty.md", "");
        let p = load_file_preview(dir.path(), "empty.md", 10).expect("preview");
        assert!(p.lines.is_empty() && !p.truncated);
        assert_eq!(p.language, LanguageId::Markdown);
    }

    #[test]
    fn binary_files_and_dirs_are_rejected() {
        let dir = TempDir::new("binary");
        fs::write(
            dir.path().join("blob.bin"),
            [0x89, b'P', b'N', b'G', 0, 1, 2],
        )
        .expect("write");
        let err = load_file_preview(dir.path(), "blob.bin", 10).expect_err("binary");
        assert!(err.contains("binary"), "{err}");
        dir.write("d/x.txt", "x");
        assert!(load_file_preview(dir.path(), "d", 10).is_err());
        assert!(load_file_preview(dir.path(), "nope.txt", 10).is_err());
    }

    fn wait_for(worker: &FilePreviewWorker) -> FilePreviewReply {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(r) = worker.poll() {
                return r;
            }
            assert!(Instant::now() < deadline, "preview timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn worker_delivers_only_the_latest_preview() {
        let dir = TempDir::new("worker");
        dir.write("a.rs", "fn a() {}\n");
        dir.write("b.py", "def b():\n    pass\n");
        let mut worker = FilePreviewWorker::new(dir.path(), None);
        assert_eq!(worker.latest_request(), None);
        let first = worker.request("a.rs", 10);
        let second = worker.request("b.py", 10);
        assert!(second > first);
        assert_eq!(worker.latest_request(), Some(second));
        let reply = wait_for(&worker);
        assert_eq!(reply.request_id, second);
        assert_eq!(reply.rel_path, "b.py");
        let preview = reply.result.expect("preview");
        assert_eq!(preview.language, LanguageId::Python);
        assert_eq!(preview.lines.len(), 2);

        let bad = worker.request("../x", 10);
        let reply = wait_for(&worker);
        assert_eq!(reply.request_id, bad);
        assert!(reply.result.is_err());
        assert!(worker.poll().is_none());
        worker.shutdown();
        worker.shutdown();
    }
}
