//! Opt-in persistent plugin storage behind `editor.storage_get`, `editor.storage_set`, and
//! `editor.storage_remove`.
//!
//! Each plugin keeps one small key-value store per workspace, as one JSON file:
//!
//! ```text
//! <user data>/zeile/plugin-storage/<workspace hash>/<plugin>-<name hash>.json
//! ```
//!
//! The file name is derived from the plugin name (sanitized and hashed), never taken from
//! plugin input, and keys only live inside the file, so no plugin argument reaches a path.
//! Every file records its plugin and canonical workspace and is ignored when either does
//! not match. A run's storage writes are committed together, after the run finished
//! cleanly, with a write-to-temporary-then-rename, and refused as a whole when the result
//! would break the limits in `zeile_plugin_host::bridge`. Preview drafts never get here:
//! their snapshots have no storage reader and their writes only become preview effects.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use zeile_core::Severity;
use zeile_plugin_host::QueuedWrite;
use zeile_plugin_host::bridge::{
    HostSnapshot, MAX_STORAGE_BYTES, MAX_STORAGE_KEYS, MAX_STORAGE_VALUE_BYTES,
    is_valid_storage_key,
};

use crate::controller::Controller;

/// Folder under the Zeile data directory that holds every plugin store.
const STORAGE_DIR: &str = "plugin-storage";
/// Version of the store file format.
const STORE_VERSION: u32 = 1;
/// Largest store file read from disk. JSON escaping can grow the 1 MiB payload, so allow
/// generous headroom while still bounding a read.
const MAX_STORE_FILE_BYTES: u64 = 8 * MAX_STORAGE_BYTES as u64;
/// Stores kept in the process-wide read cache.
const MAX_CACHED_STORES: usize = 64;

/// Every host call that needs a store.
const STORAGE_EXTERNS: [&str; 3] = [
    "editor.storage_get",
    "editor.storage_set",
    "editor.storage_remove",
];

/// Committed entries of one store.
pub(crate) type Entries = BTreeMap<String, String>;

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    plugin: String,
    workspace: String,
    entries: Entries,
}

/// One plugin's store in one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginStore {
    pub(crate) path: PathBuf,
    plugin: String,
    workspace: String,
}

/// `<data>/zeile/plugin-storage`, next to the session files. `None` when the controller
/// keeps no session (isolated controllers, scenes): such runs get no storage at all.
pub(crate) fn storage_root(session_path: Option<&Path>) -> Option<PathBuf> {
    session_path
        .and_then(Path::parent)
        .map(|dir| dir.join(STORAGE_DIR))
}

/// Stable 64-bit FNV-1a, so directory names survive Rust upgrades.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// A readable, traversal-free file stem for `plugin`: its letters, digits, `_`, and `-`
/// (others become `_`, at most 48), then a hash of the exact name so distinct plugins
/// never share a file.
fn plugin_file_name(plugin: &str) -> String {
    let readable: String = plugin
        .chars()
        .take(48)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{readable}-{:016x}.json", fnv1a(plugin.as_bytes()))
}

/// `entries` after `writes`, or why the result would break the limits.
fn apply_writes(entries: &Entries, writes: &[QueuedWrite]) -> Result<Entries, String> {
    let mut entries = entries.clone();
    for write in writes {
        match write {
            QueuedWrite::StorageSet { key, value } => {
                // The broker checked these; check again so the file never holds
                // anything the broker would refuse.
                if !is_valid_storage_key(key) || value.len() > MAX_STORAGE_VALUE_BYTES {
                    return Err(format!("invalid storage entry `{key}`"));
                }
                entries.insert(key.clone(), value.clone());
            }
            QueuedWrite::StorageRemove { key } => {
                entries.remove(key);
            }
            _ => {}
        }
    }
    if entries.len() > MAX_STORAGE_KEYS {
        return Err(format!(
            "storage would hold {} keys, limit is {MAX_STORAGE_KEYS}",
            entries.len()
        ));
    }
    let bytes: usize = entries.iter().map(|(k, v)| k.len() + v.len()).sum();
    if bytes > MAX_STORAGE_BYTES {
        return Err(format!(
            "storage would hold {bytes} bytes, limit is {MAX_STORAGE_BYTES}"
        ));
    }
    Ok(entries)
}

impl PluginStore {
    /// The store of `plugin` for the workspace at `root`, under `base`. `None` for an
    /// empty plugin name.
    pub(crate) fn new(base: &Path, root: &Path, plugin: &str) -> Option<Self> {
        if plugin.is_empty() {
            return None;
        }
        let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        // A lossy path could alias a different project with non-UTF-8 bytes.
        let workspace = canonical.to_str()?.to_owned();
        let dir = base.join(format!("{:016x}", fnv1a(workspace.as_bytes())));
        Some(Self {
            path: dir.join(plugin_file_name(plugin)),
            plugin: plugin.to_owned(),
            workspace,
        })
    }

    /// The committed entries. A missing store is empty; a store that is unreadable,
    /// oversized, malformed, or belongs to another plugin or workspace is an error.
    pub(crate) fn load(&self) -> Result<Arc<Entries>, String> {
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(meta) if !meta.is_file() => return Err("expected a regular plugin store".into()),
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Arc::new(Entries::new()));
            }
            Err(e) => return Err(format!("cannot read {}: {e}", self.path.display())),
        };
        let stamp = (meta.modified().ok(), meta.len());
        if let Some(entries) = cache_get(&self.path, stamp) {
            return Ok(entries);
        }
        if meta.len() > MAX_STORE_FILE_BYTES {
            return Err(format!("{} is too large", self.path.display()));
        }
        let mut text = String::new();
        std::fs::File::open(&self.path)
            .and_then(|f| f.take(MAX_STORE_FILE_BYTES).read_to_string(&mut text))
            .map_err(|e| format!("cannot read {}: {e}", self.path.display()))?;
        let file: StoreFile = serde_json::from_str(&text)
            .map_err(|e| format!("{} is malformed: {e}", self.path.display()))?;
        if file.version != STORE_VERSION
            || file.plugin != self.plugin
            || file.workspace != self.workspace
        {
            return Err(format!(
                "{} belongs to another plugin, workspace, or version",
                self.path.display()
            ));
        }
        if file.entries.len() > MAX_STORAGE_KEYS
            || file
                .entries
                .iter()
                .any(|(k, v)| !is_valid_storage_key(k) || v.len() > MAX_STORAGE_VALUE_BYTES)
            || file
                .entries
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
                > MAX_STORAGE_BYTES
        {
            return Err("invalid or oversized plugin store".into());
        }
        let entries = Arc::new(file.entries);
        cache_put(&self.path, stamp, entries.clone());
        Ok(entries)
    }

    /// Clear only this plugin's verified store. A missing store is already empty.
    pub(crate) fn clear(&self) -> Result<(), String> {
        self.load()?;
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot remove {}: {e}", self.path.display())),
        }
        cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.path);
        Ok(())
    }

    /// Apply `writes` (storage writes of one run, in call order) all or nothing and
    /// persist the result atomically. Returns the number of keys afterwards.
    pub(crate) fn commit(&self, writes: &[QueuedWrite]) -> Result<usize, String> {
        let entries = apply_writes(&*self.load()?, writes)?;
        let count = entries.len();
        let file = StoreFile {
            version: STORE_VERSION,
            plugin: self.plugin.clone(),
            workspace: self.workspace.clone(),
            entries,
        };
        let json = serde_json::to_vec_pretty(&file).map_err(|e| e.to_string())?;
        self.write_atomically(&json)
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))?;
        if let Ok(meta) = std::fs::metadata(&self.path) {
            cache_put(
                &self.path,
                (meta.modified().ok(), meta.len()),
                Arc::new(file.entries),
            );
        }
        Ok(count)
    }

    /// Write a private temporary file next to the store, flush it, then rename it over the
    /// store, so a crash leaves either the old or the new store, never half of one.
    fn write_atomically(&self, bytes: &[u8]) -> std::io::Result<()> {
        let dir = self
            .path
            .parent()
            .ok_or_else(|| std::io::Error::other("store has no folder"))?;
        create_private_dir(dir)?;
        let tmp = self
            .path
            .with_extension(format!("json.tmp-{}", std::process::id()));
        let mut f = private_file(&tmp)?;
        let result = (|| {
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

// Views re-render often; a stat per read keeps them from re-parsing an unchanged store.
type Stamp = (Option<SystemTime>, u64);
type Cache = HashMap<PathBuf, (Stamp, Arc<Entries>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn cache_get(path: &Path, stamp: Stamp) -> Option<Arc<Entries>> {
    let cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    cache
        .get(path)
        .filter(|(s, _)| *s == stamp && stamp.0.is_some())
        .map(|(_, entries)| entries.clone())
}

fn cache_put(path: &Path, stamp: Stamp, entries: Arc<Entries>) {
    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_CACHED_STORES && !cache.contains_key(path) {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp, entries));
}

impl Controller {
    /// The store of an approved, runnable plugin whose capabilities reach `extern_name`,
    /// or `None` (no session, unknown or unapproved plugin, capability not granted).
    fn plugin_store(&self, plugin: &str, extern_name: &str) -> Option<PluginStore> {
        self.plugin_store_in(&self.root, plugin, &[extern_name])
    }

    /// The store of installed `plugin` in the project at `root`, if it may use it in any way.
    pub(crate) fn installed_store(&self, root: &Path, plugin: &str) -> Option<PluginStore> {
        self.plugin_store_in(root, plugin, &STORAGE_EXTERNS)
    }

    fn plugin_store_in(&self, root: &Path, plugin: &str, any_of: &[&str]) -> Option<PluginStore> {
        let granted = self.plugins.plugin(plugin).is_some_and(|p| {
            (p.is_runnable() || self.plugins.rests(plugin))
                && any_of.iter().any(|e| p.capabilities.externs.contains(*e))
        });
        if !granted || self.offline {
            return None;
        }
        let base = storage_root(self.opts.session_path.as_deref())?;
        PluginStore::new(&base, root, plugin)
    }

    /// What installed `plugin` has saved in this project. `None` when nobody can tell, which
    /// does not mean that it is nothing.
    pub(crate) fn stored(&self, plugin: &str) -> Option<Arc<Entries>> {
        self.installed_store(&self.root, plugin)?.load().ok()
    }

    /// Whether `plugin`'s snapshots carry its private storage reader, so callers must not
    /// share them with other plugins.
    pub(crate) fn reads_storage(&self, plugin: &str) -> bool {
        self.live_storage_allowed(plugin, "editor.storage_get")
            || self.plugin_store(plugin, "editor.storage_get").is_some()
    }

    /// Whether `plugin` is a live module that reaches `extern_name`. What it saves stays in
    /// memory, so it never gets a [`PluginStore`].
    fn live_storage_allowed(&self, plugin: &str, extern_name: &str) -> bool {
        self.plugins.plugin(plugin).is_some_and(|p| {
            p.live().is_some() && p.is_runnable() && p.capabilities.externs.contains(extern_name)
        })
    }

    /// Give `snap` a reader over what live module `name` saved.
    pub(crate) fn fill_live_storage(&self, name: &str, snap: &mut HostSnapshot) {
        let entries = self.live.storage(name, &self.root);
        snap.storage_reader = Some(Arc::new(move |key| entries.get(key).cloned()));
    }

    /// Give `snap` a lazy reader over `plugin`'s committed storage. The first
    /// `storage_get` of a run loads the store; the run then sees that pinned copy.
    pub(crate) fn fill_storage_snapshot(&self, plugin: &str, snap: &mut HostSnapshot) {
        if self.is_live(plugin) {
            self.fill_live_storage(plugin, snap);
            return;
        }
        let Some(store) = self.plugin_store(plugin, "editor.storage_get") else {
            return;
        };
        let pinned: OnceLock<Arc<Entries>> = OnceLock::new();
        snap.storage_reader = Some(Arc::new(move |key| {
            pinned
                .get_or_init(|| store.load().unwrap_or_default())
                .get(key)
                .cloned()
        }));
    }

    /// Commit one run's storage writes together. Refusals become a status warning and
    /// leave the store unchanged.
    pub(crate) fn commit_plugin_storage(&mut self, plugin: &str, writes: Vec<QueuedWrite>) {
        if writes.is_empty() || self.offline {
            return;
        }
        if self.is_live(plugin) {
            let allowed = writes
                .iter()
                .all(|w| self.live_storage_allowed(plugin, w.extern_name()));
            let saved = if allowed {
                apply_writes(&self.live.storage(plugin, &self.root), &writes)
            } else {
                Err("not allowed".into())
            };
            match saved {
                Ok(entries) => {
                    let saved = self.live.saved.entry(plugin.to_owned()).or_default();
                    saved.write(&self.root, entries, &writes);
                    self.storage_saved(plugin);
                }
                Err(e) => self.status(
                    Severity::Warning,
                    format!("{plugin}: storage write refused: {e}"),
                ),
            }
            return;
        }
        // Every write must come from an extern this plugin was approved for.
        let store = writes
            .iter()
            .all(|w| self.plugin_store(plugin, w.extern_name()).is_some())
            .then(|| self.plugin_store(plugin, writes[0].extern_name()))
            .flatten();
        let Some(store) = store else {
            self.status(
                Severity::Warning,
                format!("plugin {plugin}: storage is not available here"),
            );
            return;
        };
        match store.commit(&writes) {
            Ok(_) => self.storage_saved(plugin),
            Err(e) => self.status(
                Severity::Warning,
                format!("plugin {plugin}: storage write refused: {e}"),
            ),
        }
    }

    /// Whether [`Self::commit_plugin_storage`] would take `writes`.
    pub(crate) fn storage_fits(&self, plugin: &str, writes: &[QueuedWrite]) -> Result<(), String> {
        if writes.is_empty() || self.offline {
            return Ok(());
        }
        let mut now = self.live.storage(plugin, &self.root);
        for write in writes {
            let name = write.extern_name();
            if !self.is_live(plugin) {
                let store = self.plugin_store(plugin, name);
                now = store.ok_or("storage is not available here")?.load()?;
            } else if !self.live_storage_allowed(plugin, name) {
                return Err("it may not save anything".into());
            }
        }
        apply_writes(&now, writes).map(|_| ())
    }

    pub(crate) fn storage_saved(&mut self, plugin: &str) {
        *self.storage_revs.entry(plugin.to_owned()).or_default() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::ControllerOptions;
    use zeile_plugin_host::bridge::HostDataProvider;

    fn scratch(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "zeile-plugin-storage-{label}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn set(key: &str, value: &str) -> QueuedWrite {
        QueuedWrite::StorageSet {
            key: key.into(),
            value: value.into(),
        }
    }

    #[test]
    fn plugin_names_never_escape_the_workspace_folder() {
        let base = scratch("names");
        let ws = scratch("names-ws");
        for name in [
            "../../etc/passwd",
            "/abs",
            "a/b",
            "..",
            "nul\0name",
            "ünïcode",
        ] {
            let store = PluginStore::new(&base, &ws, name).unwrap();
            let file = store
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            assert!(!file.contains('/') && !file.contains(".."), "{file}");
            assert_eq!(store.path.parent().unwrap().parent().unwrap(), base);
        }
        // Names that sanitize alike still get their own files.
        let a = PluginStore::new(&base, &ws, "a.b").unwrap();
        let b = PluginStore::new(&base, &ws, "a_b").unwrap();
        assert_ne!(a.path, b.path);
        assert!(PluginStore::new(&base, &ws, "").is_none());
    }

    #[test]
    fn commits_round_trip_and_stay_private_to_plugin_and_workspace() {
        let base = scratch("round");
        let (ws1, ws2) = (scratch("round-ws1"), scratch("round-ws2"));
        let store = PluginStore::new(&base, &ws1, "todo").unwrap();
        assert!(store.load().unwrap().is_empty());
        assert_eq!(
            store
                .commit(&[
                    set("a", "1"),
                    set("b", "2"),
                    QueuedWrite::StorageRemove { key: "a".into() }
                ])
                .unwrap(),
            1
        );
        assert_eq!(
            store.load().unwrap().get("b").map(String::as_str),
            Some("2")
        );
        assert!(
            PluginStore::new(&base, &ws2, "todo")
                .unwrap()
                .load()
                .unwrap()
                .is_empty()
        );
        assert!(
            PluginStore::new(&base, &ws1, "other")
                .unwrap()
                .load()
                .unwrap()
                .is_empty()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&store.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        // A file copied from another workspace is not trusted.
        let foreign = PluginStore::new(&base, &ws2, "todo").unwrap();
        std::fs::create_dir_all(foreign.path.parent().unwrap()).unwrap();
        std::fs::copy(&store.path, &foreign.path).unwrap();
        assert!(foreign.load().is_err());
        assert!(foreign.commit(&[set("x", "y")]).is_err());
    }

    #[test]
    fn a_run_that_breaks_a_limit_changes_nothing() {
        let base = scratch("limits");
        let ws = scratch("limits-ws");
        let store = PluginStore::new(&base, &ws, "big").unwrap();
        store.commit(&[set("keep", "me")]).unwrap();
        let too_many: Vec<_> = (0..=MAX_STORAGE_KEYS)
            .map(|i| set(&format!("k{i}"), "v"))
            .collect();
        assert!(store.commit(&too_many).unwrap_err().contains("keys"));
        let chunk = "x".repeat(MAX_STORAGE_VALUE_BYTES);
        let too_big: Vec<_> = (0..=MAX_STORAGE_BYTES / MAX_STORAGE_VALUE_BYTES)
            .map(|i| set(&format!("c{i}"), &chunk))
            .collect();
        assert!(store.commit(&too_big).unwrap_err().contains("bytes"));
        let entries = store.load().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries["keep"], "me");
        assert!(store.commit(&[set("bad key", "v")]).is_err());
    }

    const COUNTER: &str = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [editor.storage_get, editor.storage_set] {
    let seen = editor.storage_get("visits").unwrap_or("")
    let _ = editor.storage_set("visits", seen + "x")
    let _ = editor.storage_set("echo", editor.storage_get("visits").unwrap_or("?"))
    state
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.storage_get] {
    editor.PluginView(title: editor.storage_get("visits").unwrap_or("none"))
}
"#;

    fn controller(label: &str, data: &Path) -> Controller {
        let ws = scratch(label);
        let opts = ControllerOptions {
            session_path: Some(data.join("session.json")),
            ..ControllerOptions::isolated(&ws)
        };
        let mut c = Controller::new(opts);
        let path = ws.join("counter.mr");
        std::fs::write(&path, COUNTER).unwrap();
        c.plugins.load_from_file("counter", &path).unwrap();
        c.plugins.approve_plugin("counter").unwrap();
        c
    }

    #[test]
    fn approved_plugins_persist_values_across_runs_and_controllers() {
        let data = scratch("e2e-data");
        let mut c = controller("e2e-ws", &data);
        assert_eq!(c.render_view("counter").unwrap().title, "none");
        c.dispatch_plugin_action("counter", zeile_protocol::Action::new("go"));
        c.dispatch_plugin_action("counter", zeile_protocol::Action::new("go"));
        assert_eq!(c.render_view("counter").unwrap().title, "xx");
        // A run reads its own queued writes.
        assert_eq!(
            c.plugin_snapshot("counter").storage_get("echo").as_deref(),
            Some("xx")
        );
        let store = PluginStore::new(
            &storage_root(Some(&data.join("s"))).unwrap(),
            &c.root,
            "counter",
        )
        .unwrap();
        assert!(store.path.starts_with(data.join(STORAGE_DIR)));
        assert_eq!(store.load().unwrap()["visits"], "xx");

        // Looking ahead says the same as saving, and saves nothing.
        assert_eq!(c.storage_fits("counter", &[set("a", "b")]), Ok(()));
        let many: Vec<_> = (0..=MAX_STORAGE_KEYS)
            .map(|i| set(&format!("k{i}"), "v"))
            .collect();
        assert!(c.storage_fits("counter", &many).is_err());
        assert_eq!(store.load().unwrap().len(), 2);

        // Another workspace sees nothing; an isolated controller gets no storage.
        let other = controller("e2e-ws-other", &data);
        assert!(
            other
                .plugin_snapshot("counter")
                .storage_get("visits")
                .is_none()
        );
        let mut isolated = Controller::new(ControllerOptions::isolated(scratch("e2e-iso")));
        let path = isolated.root.join("counter.mr");
        std::fs::write(&path, COUNTER).unwrap();
        isolated.plugins.load_from_file("counter", &path).unwrap();
        isolated.plugins.approve_plugin("counter").unwrap();
        assert!(isolated.storage_fits("counter", &[set("a", "b")]).is_err());
        isolated.dispatch_plugin_action("counter", zeile_protocol::Action::new("go"));
        assert_eq!(isolated.render_view("counter").unwrap().title, "none");
    }
}
