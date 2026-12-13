//! One bounded queue per workspace. Keep VM activity off the input thread and
//! deliver replies only to their original document revision and plugin build.
use super::{BufferId, Controller, Revision, Severity, WorkRequest};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use zeile_protocol::WorkReply;
use zeile_ui_rune::UiWaker;

const CAPACITY: usize = 8;
type Output = Result<WorkReply, String>;
type Job = Box<dyn FnOnce() -> Output + Send>;
struct Target {
    plugin: String,
    generation: u64,
    hash: String,
    source: Option<(BufferId, Revision)>,
}

pub(crate) struct Worker {
    tx: Option<mpsc::SyncSender<(Target, Job)>>,
    rx: mpsc::Receiver<(Target, Output)>,
    pending: usize,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(waker: Arc<Mutex<Option<UiWaker>>>) -> std::io::Result<Self> {
        let (tx, jobs) = mpsc::sync_channel::<(Target, Job)>(CAPACITY);
        let (results, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("zeile-compute".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                while let Ok((target, job)) = jobs.recv() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .unwrap_or_else(|_| Err("Computation stopped".into()));
                    if results.send((target, result)).is_err() {
                        break;
                    }
                    if let Some(wake) = waker.lock().ok().and_then(|w| w.clone()) {
                        wake();
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            rx,
            pending: 0,
            handle: Some(handle),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Controller {
    pub(super) fn queue_compute(
        &mut self,
        plugin: &str,
        request: WorkRequest,
        source: Option<(BufferId, Revision)>,
    ) {
        if source != self.source_revision() {
            return;
        }
        let Some(job) = self.plugins.prepare_compute(plugin, request) else {
            return;
        };
        let Some(p) = self.plugins.plugin(plugin) else {
            return;
        };
        let target = Target {
            plugin: plugin.into(),
            generation: p.generation,
            hash: p.sha256.clone(),
            source,
        };
        if self.extensions.compute.is_none() {
            match Worker::start(self.waker.clone()) {
                Ok(worker) => self.extensions.compute = Some(worker),
                Err(e) => {
                    self.status(Severity::Error, e.to_string());
                    return;
                }
            }
        }
        let worker = self.extensions.compute.as_mut().unwrap();
        if worker.pending < CAPACITY
            && worker
                .tx
                .as_ref()
                .is_some_and(|tx| tx.try_send((target, Box::new(job))).is_ok())
        {
            worker.pending += 1;
        } else {
            self.status(Severity::Warning, "Plugin compute queue full");
        }
    }

    pub(crate) fn poll_compute(&mut self) {
        while let Some(worker) = &mut self.extensions.compute {
            let Ok((target, result)) = worker.rx.try_recv() else {
                break;
            };
            worker.pending -= 1;
            let name = &target.plugin;
            if target.source != self.source_revision()
                || !self.plugins.plugin(name).is_some_and(|p| {
                    p.is_runnable()
                        && !p.has_pending_reload()
                        && p.generation == target.generation
                        && p.sha256 == target.hash
                })
            {
                continue;
            }
            match result {
                Ok(reply) => {
                    let snap = self.plugin_snapshot(name);
                    let run = self.plugins.deliver_compute(name, reply, &snap);
                    self.apply_dispatch(name, run, target.source);
                }
                Err(e) => self.status(
                    Severity::Warning,
                    format!(
                        "{name} compute failed · {}",
                        e.chars().take(200).collect::<String>()
                    ),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_core::LanguageId;
    use zeile_protocol::Action;

    const PLUGIN: &str = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, event: editor.Event) -> editor.StateEnvelope uses [editor.request_work, editor.set_status] {
    if let editor.Event::Action(a) = event {
        let _ = editor.request_work(editor.WorkRequest(id: a.name, kind: "zeile.compute"))
    }
    if let editor.Event::WorkDone(id, payload) = event {
        let _ = editor.set_status("forbidden")
        return editor.StateEnvelope(json: payload)
    }
    state
}
pub pure fn work(req: editor.WorkRequest) -> editor.WorkReply {
    editor.WorkReply(id: req.id, payload_json: "42")
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView(title: "Worker") }
"#;

    #[test]
    fn background_compute_is_read_only_and_discards_stale_results() {
        let mut c = Controller::new(ControllerOptions::isolated(test_dir("background")));
        c.open_scratch("first", "a", LanguageId::Plain);
        c.plugins.load_from_source("proof", PLUGIN).unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        let wait = |c: &mut Controller| {
            let start = std::time::Instant::now();
            while c.extensions.compute.as_ref().unwrap().pending != 0 {
                c.poll_compute();
                assert!(start.elapsed().as_secs() < 5);
                std::thread::yield_now();
            }
        };
        c.dispatch_plugin_action("proof", Action::new("one"));
        c.open_scratch("other", "b", LanguageId::Plain);
        wait(&mut c);
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "{}");
        c.dispatch_plugin_action("proof", Action::new("two"));
        wait(&mut c);
        assert_eq!(c.plugins.plugin("proof").unwrap().state.json, "42");
        assert!(c.ws.status().unwrap().text.contains("write refused"));
    }
}
