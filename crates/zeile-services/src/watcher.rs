//! Debounced recursive file watching on top of `notify`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::Waker;
use crate::search::SKIPPED_DIRS;

/// The default debounce window.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(75);

/// What happened to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchEventKind {
    Modified,
    Created,
    Removed,
}

/// One debounced file-system change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchEvent {
    pub path: PathBuf,
    pub kind: WatchEventKind,
}

/// Watches a directory tree and delivers debounced [`WatchEvent`]s. Changes
/// inside [`SKIPPED_DIRS`] are ignored. Dropping the watcher stops it.
pub struct WorkspaceWatcher {
    // Dropped first: dropping it disconnects the debounce thread's input.
    _watcher: RecommendedWatcher,
    events: Receiver<WatchEvent>,
    root: PathBuf,
}

impl std::fmt::Debug for WorkspaceWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceWatcher")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

fn is_skipped(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(n) => n.to_str().is_some_and(|n| SKIPPED_DIRS.contains(&n)),
        _ => false,
    })
}

fn merge(old: WatchEventKind, new: WatchEventKind) -> WatchEventKind {
    use WatchEventKind::{Created, Modified, Removed};
    match (old, new) {
        (Created, Modified) => Created,
        (Removed, Created) => Modified,
        (_, n) => n,
    }
}

fn translate(event: notify::Event) -> Vec<WatchEvent> {
    let kinds: Vec<WatchEventKind> = match event.kind {
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            vec![WatchEventKind::Created]
        }
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
            vec![WatchEventKind::Removed]
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
            vec![WatchEventKind::Removed, WatchEventKind::Created]
        }
        EventKind::Modify(_) | EventKind::Any => vec![WatchEventKind::Modified],
        EventKind::Access(_) | EventKind::Other => return Vec::new(),
    };
    event
        .paths
        .into_iter()
        .enumerate()
        .filter(|(_, p)| !is_skipped(p))
        .map(|(i, path)| WatchEvent {
            path,
            kind: kinds.get(i).copied().unwrap_or(kinds[kinds.len() - 1]),
        })
        .collect()
}

fn debounce_loop(
    raw: &Receiver<WatchEvent>,
    out: &Sender<WatchEvent>,
    window: Duration,
    waker: Option<&Waker>,
) {
    while let Ok(first) = raw.recv() {
        let mut pending: BTreeMap<PathBuf, WatchEventKind> = BTreeMap::new();
        pending.insert(first.path, first.kind);
        let deadline = Instant::now() + window;
        let mut disconnected = false;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match raw.recv_timeout(deadline - now) {
                Ok(e) => {
                    let kind = match pending.get(&e.path) {
                        Some(old) => merge(*old, e.kind),
                        None => e.kind,
                    };
                    pending.insert(e.path, kind);
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        for (path, kind) in pending {
            if out.send(WatchEvent { path, kind }).is_err() {
                return;
            }
        }
        if let Some(w) = waker {
            w();
        }
        if disconnected {
            return;
        }
    }
}

impl WorkspaceWatcher {
    /// Watches `root` recursively with the [`DEFAULT_DEBOUNCE`] window.
    pub fn new(root: &Path) -> Result<Self, String> {
        Self::with_options(root, DEFAULT_DEBOUNCE, None)
    }

    /// Watches `root` recursively. `waker` runs after each debounced batch.
    pub fn with_options(
        root: &Path,
        debounce: Duration,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let (raw_tx, raw_rx) = mpsc::channel::<WatchEvent>();
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                for e in translate(event) {
                    let _ = raw_tx.send(e);
                }
            }
        })
        .map_err(|e| format!("cannot create file watcher: {e}"))?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| format!("cannot watch {}: {e}", root.display()))?;
        thread::Builder::new()
            .name("zeile-watch-debounce".into())
            .spawn(move || debounce_loop(&raw_rx, &tx, debounce, waker.as_ref()))
            .map_err(|e| format!("cannot spawn watcher thread: {e}"))?;
        Ok(Self {
            _watcher: watcher,
            events: rx,
            root: root.to_path_buf(),
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The receiver delivering debounced events.
    #[must_use]
    pub fn receiver(&self) -> &Receiver<WatchEvent> {
        &self.events
    }

    /// Every event delivered so far, without blocking.
    #[must_use]
    pub fn try_recv_all(&self) -> Vec<WatchEvent> {
        self.events.try_iter().collect()
    }

    /// Waits up to `timeout` for the next event.
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<WatchEvent> {
        self.events.recv_timeout(timeout).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn merges_event_kinds() {
        use WatchEventKind::{Created, Modified, Removed};
        assert_eq!(merge(Created, Modified), Created);
        assert_eq!(merge(Removed, Created), Modified);
        assert_eq!(merge(Created, Removed), Removed);
        assert!(is_skipped(Path::new("/w/target/debug/x")));
        assert!(!is_skipped(Path::new("/w/src/targets.rs")));
    }

    #[test]
    fn reports_created_and_debounces_writes() {
        let dir = TempDir::new("watch");
        let root = dir.path().canonicalize().expect("canon");
        let watcher =
            WorkspaceWatcher::with_options(&root, Duration::from_millis(50), None).expect("watch");
        let file = root.join("a.txt");
        std::fs::write(&file, "1").expect("write");
        std::fs::write(&file, "2").expect("write");
        std::fs::create_dir_all(root.join("target")).expect("mkdir");
        std::fs::write(root.join("target/x"), "skip").expect("write");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            if let Some(e) = watcher.recv_timeout(Duration::from_millis(200)) {
                seen.push(e);
            } else if !seen.is_empty() {
                break;
            }
        }
        let for_file: Vec<_> = seen.iter().filter(|e| e.path == file).collect();
        assert!(!for_file.is_empty(), "no event for file: {seen:?}");
        assert_eq!(for_file[0].kind, WatchEventKind::Created);
        assert!(
            !seen.iter().any(|e| e.path.starts_with(root.join("target"))),
            "{seen:?}"
        );
    }
}
