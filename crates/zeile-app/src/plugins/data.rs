//! External data requests (`editor.read_workspace_file`, `editor.fetch_https`).
//!
//! A request is checked against the user's `data-access.toml` when it is queued and the
//! I/O runs on a small, bounded worker pool, never on the input thread. Each reply is
//! pinned to the plugin build, the source revision, and the plugin's grant at request
//! time, and is delivered as `WorkDone(id, DataReply)` through the read-only path that
//! compute replies use, so a delivered reply cannot start more I/O or write anything.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, mpsc};

use zeile_plugin_host::{PluginVersion, QueuedWrite};
use zeile_protocol::{
    DATA_KIND_FILE, DATA_KIND_HTTPS, DataReply, HttpsUrl, MAX_DATA_BODY_BYTES, WorkReply,
};
use zeile_services::external_data::{https_get, read_workspace_text};
use zeile_ui_rune::UiWaker;

use super::{BufferId, Controller, Revision, Severity};
use crate::data_access::{DATA_ACCESS_FILE, DataAccess};

/// Requests doing I/O at once, across plugins.
const CAPACITY: usize = 8;
/// Requests one plugin may have in flight.
const PER_PLUGIN: usize = 4;
const THREADS: usize = 2;

type Job = Box<dyn FnOnce() -> DataReply + Send>;

struct Target {
    plugin: String,
    id: String,
    kind: &'static str,
    version: PluginVersion,
    source: Option<(BufferId, Revision)>,
    grant: u64,
    /// Counted against the in-flight limits (a refusal does no I/O).
    io: bool,
}

pub(crate) struct Worker {
    tx: mpsc::SyncSender<(Target, Job)>,
    results: mpsc::Sender<(Target, DataReply)>,
    rx: mpsc::Receiver<(Target, DataReply)>,
    in_flight: BTreeMap<String, usize>,
    waker: Arc<Mutex<Option<UiWaker>>>,
}

impl Worker {
    fn start(waker: Arc<Mutex<Option<UiWaker>>>) -> std::io::Result<Self> {
        let (tx, jobs) = mpsc::sync_channel::<(Target, Job)>(CAPACITY);
        let (results, rx) = mpsc::channel();
        let jobs = Arc::new(Mutex::new(jobs));
        for n in 0..THREADS {
            let jobs = jobs.clone();
            let results = results.clone();
            let waker = waker.clone();
            // Detached: dropping the worker closes the queue, and a fetch in progress
            // finishes within its timeout without holding up shutdown.
            std::thread::Builder::new()
                .name(format!("zeile-data-{n}"))
                .spawn(move || {
                    loop {
                        let next = jobs.lock().ok().and_then(|rx| rx.recv().ok());
                        let Some((target, job)) = next else { break };
                        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                            .unwrap_or_else(|_| {
                                DataReply::failed(&target.id, target.kind, "", "stopped")
                            });
                        if results.send((target, reply)).is_err() {
                            break;
                        }
                        wake(&waker);
                    }
                })?;
        }
        Ok(Self {
            tx,
            results,
            rx,
            in_flight: BTreeMap::new(),
            waker,
        })
    }

    fn total(&self) -> usize {
        self.in_flight.values().sum()
    }
}

fn wake(waker: &Mutex<Option<UiWaker>>) {
    if let Some(wake) = waker.lock().ok().and_then(|w| w.clone()) {
        wake();
    }
}

impl Controller {
    /// Queue one data request from a committed transactional run. Requests the user's
    /// grant does not cover answer `ok: false` without any I/O.
    pub(super) fn queue_data(&mut self, plugin: &str, write: QueuedWrite) {
        let (id, kind, target) = match &write {
            QueuedWrite::ReadWorkspaceFile { id, path } => (id, DATA_KIND_FILE, path),
            QueuedWrite::FetchHttps { id, url } => (id, DATA_KIND_HTTPS, url),
            _ => return,
        };
        let Some(p) = self.plugins.plugin(plugin).filter(|p| p.is_runnable()) else {
            return;
        };
        let access = DataAccess::load_beside(self.config.path());
        let mut t = Target {
            plugin: plugin.to_owned(),
            id: id.clone(),
            kind,
            version: p.version(),
            source: self.source_revision(),
            grant: access.fingerprint(plugin),
            io: false,
        };
        if let Some(w) = access.warnings.first() {
            self.status(Severity::Warning, w.clone());
        }
        if self.extensions.data.is_none() {
            match Worker::start(self.waker.clone()) {
                Ok(worker) => self.extensions.data = Some(worker),
                Err(e) => {
                    self.status(Severity::Error, e.to_string());
                    return;
                }
            }
        }
        let allowed = match kind {
            DATA_KIND_FILE => access.allows_file(plugin, target),
            _ => HttpsUrl::parse(target).is_ok_and(|u| access.allows_url(plugin, &u)),
        };
        let worker = self.extensions.data.as_mut().unwrap();
        let refuse = |worker: &Worker, t: Target, why: String| {
            let _ = worker
                .results
                .send((t, DataReply::failed(id, kind, target, why)));
            wake(&worker.waker);
        };
        if !allowed {
            let why = format!("not allowed for {plugin} in {DATA_ACCESS_FILE}");
            refuse(worker, t, why);
            return;
        }
        let mine = worker.in_flight.get(plugin).copied().unwrap_or(0);
        if mine >= PER_PLUGIN || worker.total() >= CAPACITY {
            refuse(worker, t, "too many data requests in flight".into());
            return;
        }
        let (id, target) = (id.clone(), target.clone());
        let job: Job = match kind {
            DATA_KIND_FILE => {
                let root = self.root.clone();
                Box::new(
                    move || match read_workspace_text(&root, &target, MAX_DATA_BODY_BYTES) {
                        Ok(body) => DataReply {
                            ok: true,
                            body,
                            ..DataReply::failed(&id, DATA_KIND_FILE, &target, "")
                        },
                        Err(e) => DataReply::failed(&id, DATA_KIND_FILE, &target, e),
                    },
                )
            }
            _ => Box::new(move || fetch_reply(&id, &target)),
        };
        t.io = true;
        if worker.tx.try_send((t, job)).is_ok() {
            *worker.in_flight.entry(plugin.to_owned()).or_default() += 1;
        } else {
            self.status(Severity::Warning, "Plugin data queue full");
        }
    }

    /// Deliver finished data replies that still match the plugin version that asked, the
    /// source revision, and the grant.
    pub(crate) fn poll_data(&mut self) {
        let mut access: Option<DataAccess> = None;
        while let Some(worker) = &mut self.extensions.data {
            let Ok((target, reply)) = worker.rx.try_recv() else {
                break;
            };
            if target.io
                && let Some(n) = worker.in_flight.get_mut(&target.plugin)
            {
                *n = n.saturating_sub(1);
            }
            let name = &target.plugin;
            let access = access.get_or_insert_with(|| DataAccess::load_beside(self.config.path()));
            if target.source != self.source_revision()
                || access.fingerprint(name) != target.grant
                || !self
                    .plugins
                    .plugin(name)
                    .is_some_and(|p| p.is_runnable() && p.version() == target.version)
            {
                continue;
            }
            let reply = WorkReply {
                id: reply.id.clone(),
                ok: true,
                payload_json: reply.to_json(),
            };
            let snap = self.plugin_snapshot(name);
            let run = self.plugins.deliver_compute(name, reply, &snap);
            self.apply_dispatch(name, run, target.source);
        }
    }
}

fn fetch_reply(id: &str, url: &str) -> DataReply {
    match https_get(url, MAX_DATA_BODY_BYTES) {
        Ok(r) => {
            let ok = (200..300).contains(&r.status);
            let redirect = (300..400).contains(&r.status);
            DataReply {
                ok,
                status: r.status,
                content_type: r.content_type,
                body: if redirect { String::new() } else { r.body },
                error: match () {
                    () if ok => String::new(),
                    () if redirect => "redirects are not followed".into(),
                    () => format!("HTTP {}", r.status),
                },
                ..DataReply::failed(id, DATA_KIND_HTTPS, url, "")
            }
        }
        Err(e) => DataReply::failed(id, DATA_KIND_HTTPS, url, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_core::LanguageId;
    use zeile_protocol::Action;

    // Every reply asks for another read: a delivered event must not start I/O.
    const PLUGIN: &str = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, event: editor.Event) -> editor.StateEnvelope uses [editor.read_workspace_file] {
    if let editor.Event::Action(a) = event {
        let _ = editor.read_workspace_file(a.name, "data/x.json")
    }
    if let editor.Event::WorkDone(id, payload) = event {
        let _ = editor.read_workspace_file("again", "data/x.json")
        return editor.StateEnvelope(json: payload)
    }
    state
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "Data") }
"#;

    fn grant(dir: &std::path::Path, toml: &str) {
        let path = dir.join(DATA_ACCESS_FILE);
        std::fs::write(&path, toml).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn settle(c: &mut Controller) {
        let start = std::time::Instant::now();
        while c.extensions.data.as_ref().is_some_and(|w| w.total() != 0) {
            c.poll_data();
            assert!(start.elapsed().as_secs() < 5);
            std::thread::yield_now();
        }
        // Refusals do no I/O and are not counted in flight.
        c.poll_data();
    }

    fn reply(c: &Controller) -> Option<DataReply> {
        serde_json::from_str(&c.plugins.plugin("proof").unwrap().state.json).ok()
    }

    #[test]
    fn workspace_reads_need_a_grant_and_replies_are_pinned_to_it() {
        let dir = test_dir("data-read");
        let (config, root) = (dir.join("config"), dir.join("work"));
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/x.json"), "{\"v\":1}").unwrap();
        let config_path = config.join("config.mr");
        std::fs::write(
            &config_path,
            "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig() }",
        )
        .unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config_path),
            ..ControllerOptions::isolated(&root)
        });
        c.offline = true;
        c.open_scratch("first", "a", LanguageId::Plain);
        c.plugins.load_from_source("proof", PLUGIN).unwrap();
        c.plugins.approve_plugin("proof").unwrap();

        // Approval alone grants nothing.
        c.dispatch_plugin_action("proof", Action::new("one"));
        settle(&mut c);
        let r = reply(&c).expect("a refusal is delivered");
        assert!(
            !r.ok && r.id == "one" && r.error.contains("not allowed"),
            "{r:?}"
        );

        grant(&config, "[plugins.proof]\nfiles = [\"data/\"]\n");
        c.dispatch_plugin_action("proof", Action::new("two"));
        settle(&mut c);
        let r = reply(&c).unwrap();
        assert_eq!(
            (r.ok, r.id.as_str(), r.body.as_str()),
            (true, "two", "{\"v\":1}")
        );
        assert_eq!(r.target, "data/x.json");
        // The reply's own request for more data was refused, not queued.
        assert_eq!(c.extensions.data.as_ref().unwrap().total(), 0);
        assert!(c.ws.status().unwrap().text.contains("write refused"));

        // Changing the grant while a read is in flight drops its reply.
        c.dispatch_plugin_action("proof", Action::new("three"));
        grant(&config, "[plugins.proof]\nfiles = [\"data/x.json\"]\n");
        settle(&mut c);
        assert_eq!(reply(&c).unwrap().id, "two");

        // So does editing the source file the request was made against.
        c.dispatch_plugin_action("proof", Action::new("four"));
        c.open_scratch("other", "b", LanguageId::Plain);
        settle(&mut c);
        assert_eq!(reply(&c).unwrap().id, "two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_reaches_the_running_version_while_an_update_waits_and_never_the_update() {
        let dir = test_dir("data-waiting");
        let config = dir.join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(dir.join("work/data")).unwrap();
        std::fs::write(dir.join("work/data/x.json"), "1").unwrap();
        let config_path = config.join("config.mr");
        std::fs::write(
            &config_path,
            "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig() }",
        )
        .unwrap();
        grant(&config, "[plugins.proof]\nfiles = [\"data/\"]\n");
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config_path),
            ..ControllerOptions::isolated(dir.join("work"))
        });
        c.offline = true;
        c.open_scratch("first", "a", LanguageId::Plain);
        let path = dir.join("proof.mr");
        std::fs::write(&path, PLUGIN).unwrap();
        c.plugins.load_from_file("proof", &path).unwrap();
        c.plugins.approve_plugin("proof").unwrap();

        c.dispatch_plugin_action("proof", Action::new("before"));
        let update = PLUGIN
            .replace("uses [", "uses [editor.git_commit, ")
            .replace(
                "    state\n}",
                "    let _ = editor.git_commit(\"x\")\n    state\n}",
            );
        std::fs::write(&path, update).unwrap();
        c.plugins.reload_plugin("proof").unwrap();
        assert!(c.plugins.plugin("proof").unwrap().has_pending_reload());
        settle(&mut c);
        assert_eq!(reply(&c).unwrap().id, "before");
        c.dispatch_plugin_action("proof", Action::new("meanwhile"));
        settle(&mut c);
        assert_eq!(reply(&c).unwrap().id, "meanwhile");

        c.dispatch_plugin_action("proof", Action::new("late"));
        c.plugins.approve_plugin("proof").unwrap();
        settle(&mut c);
        assert_eq!(reply(&c).unwrap().id, "meanwhile");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
