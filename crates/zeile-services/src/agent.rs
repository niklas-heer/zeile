//! Agent activity across projects, and the data behind "follow the agent".
//!
//! External agents edit files on disk; the file watcher reports the change and
//! [`AgentEdit::from_texts`] (built on [`diff_line_summary`]) turns the old and new text
//! into an edit event that Zeile can jump to.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};

/// Most edits kept per task in [`AgentTask::recent_edits`].
pub const MAX_RECENT_EDITS: usize = 50;

/// Most log lines kept per task in [`AgentTask::log`].
pub const MAX_LOG_LINES: usize = 200;

/// What an agent needs to reach the running editor with `zeile mcp`. The person grants it
/// per thread, and the editor revokes the token when that grant ends.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveLink {
    /// Absolute path of the `zeile` that belongs to the running editor.
    pub program: PathBuf,
    pub socket: PathBuf,
    /// Lets the holder in without a prompt. Never an argument, a log line or a stored value.
    pub token: String,
}

impl fmt::Debug for LiveLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveLink")
            .field("program", &self.program)
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

/// One change an agent made to a file.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentEdit {
    /// Path as the agent or watcher reported it (absolute or workspace-relative).
    pub path: String,
    /// Zero-based first changed line in the new text.
    pub line: usize,
    pub added: usize,
    pub removed: usize,
    pub summary: String,
    /// Unix milliseconds.
    pub ts_ms: u64,
}

impl AgentEdit {
    /// The edit that turns `old` into `new`, or `None` when nothing changed.
    #[must_use]
    pub fn from_texts(path: &str, old: &str, new: &str, ts_ms: u64) -> Option<Self> {
        let (line, added, removed) = diff_line_summary(old, new);
        if added == 0 && removed == 0 {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            line,
            added,
            removed,
            summary: format!("+{added} -{removed} at line {}", line + 1),
            ts_ms,
        })
    }
}

/// One agent task.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentTask {
    pub id: String,
    pub project: String,
    pub project_path: String,
    pub title: String,
    /// Agent or model name.
    pub agent: String,
    /// `"running"`, `"review"`, `"done"`, or `"failed"`.
    pub status: String,
    pub active_file: String,
    /// Zero-based.
    pub active_line: usize,
    /// Oldest first, at most [`MAX_RECENT_EDITS`].
    pub recent_edits: Vec<AgentEdit>,
    /// Oldest first, at most [`MAX_LOG_LINES`].
    pub log: Vec<String>,
}

impl AgentTask {
    /// Appends `edit`, moves the active location to it, and drops the oldest edits
    /// beyond [`MAX_RECENT_EDITS`].
    pub fn push_edit(&mut self, edit: AgentEdit) {
        self.active_file.clone_from(&edit.path);
        self.active_line = edit.line;
        self.recent_edits.push(edit);
        let excess = self.recent_edits.len().saturating_sub(MAX_RECENT_EDITS);
        self.recent_edits.drain(..excess);
    }

    /// Appends a log line, dropping the oldest beyond [`MAX_LOG_LINES`].
    pub fn push_log(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        let excess = self.log.len().saturating_sub(MAX_LOG_LINES);
        self.log.drain(..excess);
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }
}

/// All known agent tasks and whether the editor follows the active one.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentActivitySnapshot {
    pub follow_enabled: bool,
    /// Id of the followed task, or `""`.
    pub active_task_id: String,
    pub tasks: Vec<AgentTask>,
}

impl AgentActivitySnapshot {
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn from_json(src: &str) -> Result<Self, String> {
        serde_json::from_str(src).map_err(|e| e.to_string())
    }

    #[must_use]
    pub fn active_task(&self) -> Option<&AgentTask> {
        self.tasks.iter().find(|t| t.id == self.active_task_id)
    }

    pub fn task_mut(&mut self, id: &str) -> Option<&mut AgentTask> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// Records `edit` on task `id`. Returns `false` when no such task exists.
    pub fn record_edit(&mut self, id: &str, edit: AgentEdit) -> bool {
        self.task_mut(id).map(|t| t.push_edit(edit)).is_some()
    }

    /// The `(file, zero-based line)` the editor should show while following, if any.
    #[must_use]
    pub fn follow_target(&self) -> Option<(&str, usize)> {
        if !self.follow_enabled {
            return None;
        }
        self.active_task()
            .filter(|t| !t.active_file.is_empty())
            .map(|t| (t.active_file.as_str(), t.active_line))
    }
}

/// `(first_changed_line, lines_added, lines_removed)` between `old` and `new`, by line.
/// The line is zero-based in `new`; all three are zero when the texts are equal.
#[must_use]
pub fn diff_line_summary(old: &str, new: &str) -> (usize, usize, usize) {
    if old == new {
        return (0, 0, 0);
    }
    let diff = TextDiff::from_lines(old, new);
    let mut first: Option<usize> = None;
    let mut added = 0;
    let mut removed = 0;
    // Index in `new` of the next line, so a deletion reports where it happened.
    let mut next_new = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {}
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
        }
        if change.tag() != ChangeTag::Equal && first.is_none() {
            first = Some(change.new_index().unwrap_or(next_new));
        }
        if let Some(i) = change.new_index() {
            next_new = i + 1;
        }
    }
    (first.unwrap_or(0), added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_link_never_prints_its_token() {
        let link = LiveLink {
            program: "/opt/zeile".into(),
            socket: "/run/zeile/1.sock".into(),
            token: "s3cret-token".into(),
        };
        let text = format!("{link:?}");
        assert!(
            text.contains("/opt/zeile") && !text.contains("s3cret"),
            "{text}"
        );
    }

    #[test]
    fn diff_summary_counts_lines() {
        assert_eq!(diff_line_summary("a\nb\n", "a\nb\n"), (0, 0, 0));
        assert_eq!(diff_line_summary("a\nb\nc\n", "a\nB\nc\n"), (1, 1, 1));
        assert_eq!(diff_line_summary("a\nb\n", "a\nb\nc\nd\n"), (2, 2, 0));
        assert_eq!(diff_line_summary("a\nb\nc\nd\n", "a\nd\n"), (1, 0, 2));
        assert_eq!(diff_line_summary("", "x\n"), (0, 1, 0));
    }

    #[test]
    fn edits_from_texts_and_follow_target() {
        assert!(AgentEdit::from_texts("a.rs", "x\n", "x\n", 1).is_none());
        let edit = AgentEdit::from_texts("src/lib.rs", "a\nb\n", "a\nb\nc\n", 42).unwrap();
        assert_eq!(edit.line, 2);
        assert_eq!(edit.summary, "+1 -0 at line 3");

        let mut snap = AgentActivitySnapshot {
            follow_enabled: true,
            active_task_id: "t1".into(),
            tasks: vec![AgentTask {
                id: "t1".into(),
                project: "zeile".into(),
                status: "running".into(),
                ..AgentTask::default()
            }],
        };
        assert_eq!(snap.follow_target(), None);
        assert!(snap.record_edit("t1", edit));
        assert!(!snap.record_edit("nope", AgentEdit::default()));
        assert_eq!(snap.follow_target(), Some(("src/lib.rs", 2)));
        snap.follow_enabled = false;
        assert_eq!(snap.follow_target(), None);
    }

    #[test]
    fn history_is_capped() {
        let mut task = AgentTask::default();
        for i in 0..MAX_RECENT_EDITS + 5 {
            task.push_edit(AgentEdit {
                line: i,
                ..AgentEdit::default()
            });
            task.push_log(format!("step {i}"));
        }
        assert_eq!(task.recent_edits.len(), MAX_RECENT_EDITS);
        assert_eq!(task.recent_edits[0].line, 5);
        assert_eq!(task.active_line, MAX_RECENT_EDITS + 4);
        assert_eq!(task.log.len(), MAX_RECENT_EDITS + 5);
    }

    #[test]
    fn snapshot_json_round_trips() {
        let snap = AgentActivitySnapshot {
            follow_enabled: true,
            active_task_id: "a".into(),
            tasks: vec![AgentTask {
                id: "a".into(),
                project: "zeile".into(),
                project_path: "/p/zeile".into(),
                title: "Wire stats".into(),
                agent: "claude".into(),
                status: "review".into(),
                active_file: "src/stats.rs".into(),
                active_line: 10,
                recent_edits: vec![AgentEdit {
                    path: "src/stats.rs".into(),
                    line: 10,
                    added: 3,
                    removed: 1,
                    summary: "+3 -1".into(),
                    ts_ms: 99,
                }],
                log: vec!["started".into()],
            }],
        };
        let back = AgentActivitySnapshot::from_json(&snap.to_json()).unwrap();
        assert_eq!(back, snap);
        assert!(AgentActivitySnapshot::from_json("nope").is_err());
    }
}
