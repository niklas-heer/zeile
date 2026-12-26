//! What a live module saves, in memory until the person keeps it.
//!
//! It has one store per project, as an installed plugin has. Each remembers which keys the
//! module wrote or removed itself, and what the plugin it stands in for had there. Keeping
//! the module applies those and nothing else.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeile_plugin_host::QueuedWrite;

use crate::plugin_storage::Entries;

#[derive(Clone, Default)]
pub(crate) struct Saved {
    projects: BTreeMap<PathBuf, Store>,
    /// Whether it may see what the plugin it stands in for has saved.
    sees_kept: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Store {
    /// What the module reads.
    entries: Arc<Entries>,
    /// The keys it wrote or removed itself, each with what was there before, as far as the
    /// module could see.
    own: BTreeMap<String, Option<String>>,
}

/// What Keep does to the store of the installed plugin.
#[derive(Default)]
pub(crate) struct Kept {
    pub(crate) writes: Vec<QueuedWrite>,
    /// Values that somebody else changed meanwhile. They stay as they are.
    pub(crate) stay: usize,
}

impl Saved {
    /// The store of a module that goes on from the kept plugin with `entries` in `root`.
    pub(super) fn over(root: &Path, entries: Arc<Entries>) -> Self {
        let store = Store {
            entries,
            own: BTreeMap::new(),
        };
        Self {
            projects: BTreeMap::from([(root.to_owned(), store)]),
            sees_kept: true,
        }
    }

    pub(super) const fn sees_kept(&self) -> bool {
        self.sees_kept
    }

    pub(super) fn entries(&self, root: &Path) -> Arc<Entries> {
        let store = self.projects.get(root);
        store.map(|s| s.entries.clone()).unwrap_or_default()
    }

    pub(super) fn projects(&self) -> impl Iterator<Item = (&PathBuf, &Store)> {
        self.projects.iter()
    }

    /// The module's own `writes` led to `entries`.
    pub(crate) fn write(&mut self, root: &Path, entries: Entries, writes: &[QueuedWrite]) {
        let store = self.projects.entry(root.to_owned()).or_default();
        for write in writes {
            if let QueuedWrite::StorageSet { key, .. } | QueuedWrite::StorageRemove { key } = write
            {
                let before = || store.entries.get(key).cloned();
                store.own.entry(key.clone()).or_insert_with(before);
            }
        }
        store.entries = Arc::new(entries);
    }

    /// What the module saved, for a plugin of its own instead of the one it stands in for.
    pub(super) fn for_new_plugin(mut self) -> Self {
        self.projects.values_mut().for_each(Store::for_new_plugin);
        self
    }

    /// The kept plugin has `installed` in `root` now. What the module wrote stays on top.
    pub(super) fn see(&mut self, root: &Path, installed: &Entries) {
        let store = self.projects.entry(root.to_owned()).or_default();
        let mut entries = installed.clone();
        for key in store.own.keys() {
            match store.entries.get(key) {
                Some(value) => entries.insert(key.clone(), value.clone()),
                None => entries.remove(key),
            };
        }
        store.entries = Arc::new(entries);
    }

    /// The installed plugin took over what `kept` says of `root`, so that is what later
    /// writes of the module change.
    pub(super) fn applied(&mut self, root: &Path, kept: &Kept) {
        let Some(store) = self.projects.get_mut(root) else {
            return;
        };
        for write in &kept.writes {
            let (key, value) = match write {
                QueuedWrite::StorageSet { key, value } => (key, Some(value.clone())),
                QueuedWrite::StorageRemove { key } => (key, None),
                _ => continue,
            };
            store.own.insert(key.clone(), value);
        }
    }
}

impl Store {
    pub(super) fn is_unchanged(&self) -> bool {
        self.own.is_empty()
    }

    /// The same store for a plugin that never had one, so everything in it is new there.
    fn for_new_plugin(&mut self) {
        self.own = self.entries.keys().map(|key| (key.clone(), None)).collect();
    }

    /// What the module changed, against what is `installed` now.
    pub(super) fn keep(&self, installed: &Entries) -> Kept {
        let mut kept = Kept::default();
        for (key, before) in &self.own {
            let (mine, now) = (self.entries.get(key), installed.get(key));
            if mine == now {
                continue;
            }
            if now != before.as_ref() {
                kept.stay += 1;
                continue;
            }
            let key = key.clone();
            kept.writes.push(match mine.cloned() {
                Some(value) => QueuedWrite::StorageSet { key, value },
                None => QueuedWrite::StorageRemove { key },
            });
        }
        kept
    }
}
