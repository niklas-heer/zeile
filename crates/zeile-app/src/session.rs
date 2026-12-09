//! Session persistence and the capability lockfile location.
//!
//! A session remembers the open files, the active file, and each file's cursor line in
//! `$XDG_DATA_HOME/zeile/session-<hash>.json`, one file per workspace root. Headless renders (`--snap`, `--scene`) never read or
//! write it.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeile_core::{BufferKind, ByteOffset, LineIdx, SelectionRange, SelectionSet, Workspace};
use zeile_plugin_host::CapabilityLockfile;

/// Bumped when the session format changes incompatibly.
const SESSION_VERSION: u32 = 1;

/// One open file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFile {
    pub path: PathBuf,
    /// Zero-based line of the primary cursor.
    pub cursor_line: usize,
}

/// What `zeile` restores when started without arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    /// The workspace root the files belong to.
    pub root: PathBuf,
    pub files: Vec<SessionFile>,
    /// The file shown in the focused pane.
    pub active: Option<PathBuf>,
    /// The theme picked interactively (theme picker or `:theme`); a `config.mr` reload
    /// clears it so the config wins again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The keymap home picked interactively (keymap picker, palette, or `:keymap`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap: Option<String>,
}

impl Session {
    /// The open text files of `ws`, with their cursor lines.
    #[must_use]
    pub fn capture(ws: &Workspace, root: &Path, active: Option<&Path>) -> Self {
        let mut files = Vec::new();
        for (id, buffer) in ws.buffers() {
            let BufferKind::Text(doc) = buffer else {
                continue;
            };
            let Some(path) = doc.path() else {
                continue;
            };
            let text = doc.text();
            let cursor = ws
                .panes()
                .find(|p| p.buffer_id == id)
                .map_or(ByteOffset(0), |p| p.selections.primary().cursor(text));
            files.push(SessionFile {
                path: absolute(path),
                cursor_line: text.byte_to_line(cursor).0,
            });
        }
        Self {
            version: SESSION_VERSION,
            root: absolute(root),
            files,
            active: active.map(absolute),
            theme: None,
            keymap: None,
        }
    }

    /// Reads a session; `None` when missing, unreadable, or from another format version.
    #[must_use]
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let session: Self = serde_json::from_str(&text).ok()?;
        (session.version == SESSION_VERSION).then_some(session)
    }

    /// Writes the session atomically (temp file, then rename).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// The files that still exist, in order.
    #[must_use]
    pub fn existing_files(&self) -> Vec<&SessionFile> {
        self.files.iter().filter(|f| f.path.is_file()).collect()
    }
}

/// Moves the active pane's cursor to the start of `line`, clamped to the buffer.
pub fn set_cursor_line(ws: &mut Workspace, line: usize) {
    let Some(text) = ws.active_document().map(|d| d.text().clone()) else {
        return;
    };
    let line = line.min(text.line_count().saturating_sub(1));
    let start = text.line_start_byte(LineIdx(line));
    ws.set_selections(SelectionSet::from_range(
        SelectionRange::point(start).min_width_1(&text),
    ));
}

/// `$XDG_DATA_HOME/zeile/session-<hash>.json` (or the platform equivalent), keyed by the
/// canonical workspace root so each project keeps its own session.
#[must_use]
pub fn default_session_path(root: &Path) -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("zeile").join(session_file_name(root)))
}

/// `session-<16 hex digits>.json`: a stable FNV-1a hash of the canonical root path.
#[must_use]
pub fn session_file_name(root: &Path) -> String {
    let canonical = absolute(root);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("session-{hash:016x}.json")
}

/// `$XDG_CONFIG_HOME/zeile/capabilities.json` (or the platform equivalent).
#[must_use]
pub fn default_lockfile_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("zeile").join("capabilities.json"))
}

/// `$XDG_CONFIG_HOME/zeile/plugins`, where user plugins named in `config.mr` live.
#[must_use]
pub fn user_plugin_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("zeile").join("plugins"))
}

/// Loads the capability lockfile at `path` (a fresh one when missing or unreadable) and
/// approves the embedded first-party plugins. Returns the lockfile and whether it was
/// created now, so the caller can persist it on first launch.
#[must_use]
pub fn load_lockfile(path: Option<&Path>) -> (CapabilityLockfile, bool) {
    let existing = path
        .filter(|p| p.is_file())
        .and_then(|p| CapabilityLockfile::load(p).ok());
    let created = existing.is_none();
    let mut lockfile = existing.unwrap_or_default();
    // Built-ins ship inside the binary; approving them on every launch keeps their entry
    // current when an upgrade changes their source hash.
    lockfile.approve_builtins();
    (lockfile, created)
}

fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|d| d.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_foreign_sessions_load_as_none() {
        let dir = crate::test_dir("session-missing");
        assert!(Session::load(&dir.join("nope.json")).is_none());
        let path = dir.join("old.json");
        std::fs::write(
            &path,
            r#"{"version":99,"root":"/","files":[],"active":null}"#,
        )
        .unwrap();
        assert!(Session::load(&path).is_none());
    }

    #[test]
    fn sessions_without_theme_or_keymap_still_load() {
        let dir = crate::test_dir("session-compat");
        let path = dir.join("v1.json");
        std::fs::write(
            &path,
            r#"{"version":1,"root":"/","files":[],"active":null}"#,
        )
        .unwrap();
        let session = Session::load(&path).expect("a v1 session without preferences loads");
        assert_eq!(session.theme, None);
        assert_eq!(session.keymap, None);
    }
}
