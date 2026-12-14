//! Persistent agent threads and Git worktrees scoped to a project.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::agent_providers::{ProviderStatus, RuntimeMode, contains_api_key, find_program};
use crate::proc;
use crate::stats::{create_private_file, restrict_permissions};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    #[default]
    Idle,
    Working,
    WaitingApproval,
    Done,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentToolCall {
    pub output: String,
    pub id: String,
    pub name: String,
    pub summary: String,
    pub file_path: Option<String>,
    pub status: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentFileChange {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentApproval {
    pub id: String,
    pub summary: String,
    pub command_or_path: String,
    pub created_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTurn {
    pub inventory: String,
    pub effort: String,
    /// Model requested when the turn began. The next-turn selection can change.
    pub model: String,
    pub usage: AgentUsage,
    pub first_text_ms: Option<u64>,
    pub id: String,
    pub role: String,
    pub text: String,
    pub tool_calls: Vec<AgentToolCall>,
    pub ts_ms: u64,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Local preferences only. Executable choices never come from the project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentPreferences {
    pub efforts: std::collections::BTreeMap<String, String>,
    /// USD per million input and output tokens, stored as decimal text.
    pub rates: std::collections::BTreeMap<String, (String, String)>,
    pub paths: std::collections::BTreeMap<String, PathBuf>,
    pub recent_first: bool,
    pub focus_only: bool,
    pub hide_repot: bool,
    pub preferred_provider: String,
    pub models: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentThread {
    pub notes: std::collections::BTreeMap<String, String>,
    pub id: String,
    pub project_name: String,
    pub project_path: PathBuf,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
    pub title: String,
    pub provider_id: String,
    pub model: String,
    pub runtime_mode: RuntimeMode,
    pub status: ThreadStatus,
    /// Filing a conversation never changes the run outcome or removes a worktree.
    pub settled: bool,
    pub session_id: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub turns: Vec<AgentTurn>,
    pub pending_approval: Option<AgentApproval>,
    pub touched_files: Vec<AgentFileChange>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentThreadsSnapshot {
    pub active_thread_id: String,
    pub threads: Vec<AgentThread>,
    pub providers: Vec<ProviderStatus>,
}

impl AgentThreadsSnapshot {
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// Each upsert writes one complete thread, including its turns, atomically.
pub struct AgentThreadStore {
    conn: Connection,
}

impl AgentThreadStore {
    pub fn open_default() -> Result<Self, String> {
        let path = dirs::data_local_dir().ok_or("no local data directory on this platform")?;
        Self::open(&path.join("zeile/threads.db"))
    }

    /// The caller supplies a dedicated store directory, which is made private.
    pub fn open(path: &Path) -> Result<Self, String> {
        let parent = path
            .parent()
            .filter(|p| p.file_name().is_some())
            .ok_or("threads database needs a dedicated parent directory")?;
        check_entry(parent, fs::Metadata::is_dir)?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent).map_err(|e| e.to_string())?;
        restrict_permissions(parent, 0o700)?;

        // The default rollback journal inherits the database's permission bits.
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut entry = path.as_os_str().to_owned();
            entry.push(suffix);
            let entry = Path::new(&entry);
            if check_entry(entry, fs::Metadata::is_file)? {
                restrict_permissions(entry, 0o600)?;
            }
        }
        create_private_file(path)?;
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.busy_timeout(Duration::from_secs(2))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_threads (
                id TEXT PRIMARY KEY NOT NULL,
                updated_ms INTEGER NOT NULL,
                thread_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS agent_preferences (id INTEGER PRIMARY KEY, prefs TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS agent_threads_updated ON agent_threads(updated_ms DESC, id);",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    /// Doctor must not create a database or run a migration.
    pub fn read_preferences(path: &Path) -> Result<AgentPreferences, String> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
        Self { conn }.preferences()
    }

    pub fn preferences(&self) -> Result<AgentPreferences, String> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT prefs FROM agent_preferences WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        json.map(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub fn save_preferences(&self, prefs: &AgentPreferences) -> Result<(), String> {
        let settings = serde_json::to_value(prefs).map_err(|e| e.to_string())?;
        if contains_api_key(&settings) {
            return Err("Agent settings contain a configured provider API key".into());
        }
        let json = settings.to_string();
        self.conn
            .execute(
                "INSERT OR REPLACE INTO agent_preferences VALUES(1, ?1)",
                [json],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Read a snapshot for local statistics without creating or migrating a store.
    pub fn read_threads(path: &Path) -> Result<Vec<AgentThread>, String> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
        Self { conn }.list_threads()
    }

    pub fn list_threads(&self) -> Result<Vec<AgentThread>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT thread_json FROM agent_threads ORDER BY updated_ms DESC, id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.map(|row| decode_thread(&row.map_err(|e| e.to_string())?))
            .collect()
    }

    pub fn upsert_thread(&self, thread: &AgentThread) -> Result<(), String> {
        if thread.id.is_empty() {
            return Err("agent thread id cannot be empty".into());
        }
        let value = serde_json::to_value(thread).map_err(|_| "cannot encode agent thread")?;
        if contains_api_key(&value) {
            return Err("agent thread contains a configured provider API key".into());
        }
        let updated_ms = i64::try_from(thread.updated_ms).unwrap_or(i64::MAX);
        self.conn
            .execute(
                "INSERT INTO agent_threads (id, updated_ms, thread_json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                    updated_ms = excluded.updated_ms, thread_json = excluded.thread_json",
                params![thread.id, updated_ms, value.to_string()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_thread(&self, id: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM agent_threads WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_thread(&self, id: &str) -> Result<Option<AgentThread>, String> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT thread_json FROM agent_threads WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        json.as_deref().map(decode_thread).transpose()
    }
}

fn decode_thread(json: &str) -> Result<AgentThread, String> {
    serde_json::from_str(json).map_err(|_| "cannot decode saved agent thread".into())
}

/// Checks the entry itself so a symlink is never treated as a file or directory.
fn check_entry(path: &Path, valid: fn(&fs::Metadata) -> bool) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(info) if valid(&info) => Ok(true),
        Ok(_) => Err(format!("invalid filesystem entry at {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot inspect {}: {e}", path.display())),
    }
}

const WORKTREES_DIR: &str = ".zeile-worktrees";

fn validate_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty()
        || slug.len() > 128
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("worktree slug must contain 1–128 lowercase letters, digits or hyphens".into());
    }
    Ok(())
}

fn worktree_root(repo: &Path, create: bool) -> Result<PathBuf, String> {
    let root = repo.join(WORKTREES_DIR);
    if create && !check_entry(&root, fs::Metadata::is_dir)? {
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("cannot create the worktrees directory: {e}")),
        }
    }
    if !check_entry(&root, fs::Metadata::is_dir)? {
        return Err("project has no Zeile worktrees directory".into());
    }
    Ok(root)
}

/// Creates a branch from HEAD and checks it out under the project's worktree directory.
/// Invalid slugs are rejected to keep branch names and paths unambiguous.
pub fn create_thread_worktree(repo_root: &Path, slug: &str) -> Result<(PathBuf, String), String> {
    validate_slug(slug)?;
    let repo = fs::canonicalize(repo_root).map_err(|e| e.to_string())?;
    let root = worktree_root(&repo, true)?;
    let dest = root.join(slug);
    match fs::symlink_metadata(&dest) {
        Ok(_) => return Err("worktree destination already exists".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot inspect the worktree destination: {e}")),
    }
    let branch = format!("zeile/{slug}");
    let mut cmd = git_command(&repo)?;
    cmd.args(["worktree", "add", "-b", &branch])
        .arg(&dest)
        .arg("HEAD");
    run_worktree_git(cmd)?;
    Ok((dest, branch))
}

/// Removes a registered Zeile worktree, including local changes. Its branch is retained.
pub fn remove_thread_worktree(repo_root: &Path, worktree_path: &Path) -> Result<(), String> {
    let repo = fs::canonicalize(repo_root).map_err(|e| e.to_string())?;
    let root = worktree_root(&repo, false)?;
    let path = if worktree_path.is_absolute() {
        worktree_path.to_path_buf()
    } else {
        repo.join(worktree_path)
    };
    let slug = path
        .strip_prefix(&root)
        .ok()
        .and_then(|rel| rel.to_str())
        .ok_or("worktree must be a direct child of the project's .zeile-worktrees directory")?;
    validate_slug(slug)?;
    if !check_entry(&path, fs::Metadata::is_dir)? {
        return Err("worktree directory does not exist".into());
    }
    let mut cmd = git_command(&repo)?;
    cmd.args(["worktree", "remove", "--force"]).arg(&path);
    run_worktree_git(cmd)
}

fn git_command(repo: &Path) -> Result<Command, String> {
    let mut cmd = Command::new(find_program("git").ok_or("git is not on PATH")?);
    cmd.arg("-C").arg(repo);
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        cmd.env_remove(var);
    }
    Ok(cmd)
}

fn run_worktree_git(cmd: Command) -> Result<(), String> {
    let out = proc::run(cmd, None, None).map_err(|e| format!("cannot run Git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git worktree failed: {}",
            crate::agent_providers::redact_api_keys(String::from_utf8_lossy(&out.stderr).trim())
        ))
    }
}
