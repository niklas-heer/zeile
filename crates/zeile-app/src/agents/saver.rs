//! Saves threads while they stream without making the window wait for the disk.
//!
//! A turn reports dozens of tool calls, and each one used to encode the whole thread and
//! commit it before the next frame. Here a worker writes the newest copy of each thread, so
//! a slow disk costs older copies, never the last one. Everything still goes through one
//! [`AgentThreadStore`]: whoever holds its lock is the only writer, so a save the user is
//! waiting on can run right away and an older copy can never land after it.

use super::*;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

#[derive(Default)]
struct Queue {
    /// Oldest first, at most one copy per thread.
    waiting: VecDeque<AgentThread>,
    /// Threads the store refused, tried again with the next save and on [`Saver::flush`].
    failed: Vec<AgentThread>,
    error: Option<String>,
    closed: bool,
}

impl Queue {
    fn push(&mut self, thread: AgentThread) {
        self.failed.retain(|t| t.id != thread.id);
        self.waiting.extend(self.failed.drain(..));
        match self.waiting.iter_mut().find(|t| t.id == thread.id) {
            Some(older) => *older = thread,
            None => self.waiting.push_back(thread),
        }
    }

    fn forget(&mut self, id: &str) {
        self.waiting.retain(|t| t.id != id);
        self.failed.retain(|t| t.id != id);
    }
}

struct Shared {
    /// Taken before `queue` wherever both are held.
    store: Mutex<AgentThreadStore>,
    queue: Mutex<Queue>,
    wake: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // SQLite rolls back a write that did not finish, and the queue holds whole threads.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Writes the thread that waited longest. False when none is left.
    fn write_next(&self, store: &AgentThreadStore) -> bool {
        let Some(thread) = lock(&self.queue).waiting.pop_front() else {
            return false;
        };
        if let Err(e) = store.upsert_thread(&thread) {
            let mut queue = lock(&self.queue);
            queue.error = Some(e);
            // A newer copy may have arrived meanwhile.
            if !queue.waiting.iter().any(|t| t.id == thread.id) {
                queue.failed.push(thread);
            }
        }
        true
    }

    fn work(&self) {
        loop {
            let idle = |q: &mut Queue| q.waiting.is_empty() && !q.closed;
            let queue = self.wake.wait_while(lock(&self.queue), idle);
            let closed = queue.unwrap_or_else(PoisonError::into_inner).closed;
            if closed {
                return;
            }
            self.write_next(&lock(&self.store));
        }
    }
}

pub(super) struct Saver {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Saver {
    pub(super) fn new(store: AgentThreadStore) -> Self {
        let shared = Arc::new(Shared {
            store: Mutex::new(store),
            queue: Mutex::default(),
            wake: Condvar::new(),
        });
        let work = shared.clone();
        let worker = std::thread::Builder::new()
            .name("zeile-threads".into())
            .spawn(move || work.work())
            .ok();
        Self { shared, worker }
    }

    /// Queues `thread` and returns at once. A copy of it still waiting is dropped.
    pub(super) fn save_later(&self, thread: AgentThread) {
        lock(&self.shared.queue).push(thread);
        if self.worker.is_some() {
            self.shared.wake.notify_one();
        } else {
            self.flush();
        }
    }

    /// Writes `thread` before returning, for changes that are undone when they cannot be saved.
    pub(super) fn save(&self, thread: &AgentThread) -> Result<(), String> {
        let store = lock(&self.shared.store);
        store.upsert_thread(thread)?;
        lock(&self.shared.queue).forget(&thread.id);
        Ok(())
    }

    pub(super) fn delete(&self, id: &str) -> Result<(), String> {
        let store = lock(&self.shared.store);
        lock(&self.shared.queue).forget(id);
        store.delete_thread(id)
    }

    pub(super) fn save_preferences(
        &self,
        prefs: &zeile_services::AgentPreferences,
    ) -> Result<(), String> {
        lock(&self.shared.store).save_preferences(prefs)
    }

    /// Writes everything still waiting before returning.
    pub(super) fn flush(&self) {
        let store = lock(&self.shared.store);
        {
            let mut queue = lock(&self.shared.queue);
            let failed = std::mem::take(&mut queue.failed);
            queue.waiting.extend(failed);
        }
        while self.shared.write_next(&store) {}
    }

    /// The last failure nobody has been told about yet.
    pub(super) fn take_error(&self) -> Option<String> {
        lock(&self.shared.queue).error.take()
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        lock(&self.shared.queue).closed = true;
        self.shared.wake.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, text: &str) -> AgentThread {
        AgentThread {
            id: id.into(),
            title: text.into(),
            ..Default::default()
        }
    }

    fn titles(db: &Path) -> Vec<(String, String)> {
        let mut out: Vec<_> = AgentThreadStore::read_threads(db)
            .unwrap()
            .into_iter()
            .map(|t| (t.id, t.title))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn the_newest_copy_is_saved_and_a_deleted_thread_stays_deleted() {
        let dir = crate::test_dir("agent-saver");
        let db = dir.join("private/threads.db");
        let saver = Saver::new(AgentThreadStore::open(&db).unwrap());
        for n in 0..200 {
            for id in ["a", "b", "gone"] {
                saver.save_later(thread(id, &n.to_string()));
            }
        }
        saver.delete("gone").unwrap();
        // A save that waits must not be overtaken by the copies queued before it.
        saver.save(&thread("b", "settled")).unwrap();
        saver.flush();
        let want = |a: &str, b: &str| {
            vec![
                ("a".to_owned(), a.to_owned()),
                ("b".to_owned(), b.to_owned()),
            ]
        };
        assert_eq!(titles(&db), want("199", "settled"));
        saver.save_later(thread("a", "last"));
        drop(saver);
        assert_eq!(titles(&db), want("last", "settled"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_refused_write_is_reported_once_and_tried_again() {
        let dir = crate::test_dir("agent-saver-retry");
        let db = dir.join("private/threads.db");
        let saver = Saver::new(AgentThreadStore::open(&db).unwrap());
        // The store refuses a thread without an id every time.
        saver.save_later(thread("", "bad"));
        saver.flush();
        assert!(saver.take_error().is_some());
        assert!(saver.take_error().is_none());
        saver.save_later(thread("good", "kept"));
        saver.flush();
        assert_eq!(titles(&db), [("good".into(), "kept".into())]);
        assert!(saver.take_error().is_some());
        drop(saver);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
