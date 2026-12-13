//! Compile the active Morrow draft without installing or reloading it. Keep
//! at most one worker and one pending test request per workspace. A pending
//! test always refers to the exact snapshot the user asked to run.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Duration;

use zeile_core::{BufferId, DocumentText, LanguageId, LineIdx, Revision, Severity};
use zeile_display::{DiagSeverity, InlineDiagnostic};
use zeile_plugin_host::authoring::{AuthoringReport, MAX_AUTHORING_SOURCE_BYTES, check_source};

use crate::{controller::Controller, inspector::InspectorTab};

type Snapshot = (BufferId, Revision);

#[derive(Default)]
pub(crate) struct Authoring {
    worker: Option<Worker>,
    running: Option<(Snapshot, bool)>,
    queued: Option<(Snapshot, bool)>,
    last: Option<(Snapshot, AuthoringReport)>,
}

struct Request {
    key: Snapshot,
    source: DocumentText,
    tests: bool,
    automatic: bool,
}

struct Worker {
    tx: Option<SyncSender<Request>>,
    rx: Receiver<(Snapshot, bool, AuthoringReport)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn start(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (tx, jobs) = mpsc::sync_channel::<Request>(1);
        let (done, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("zeile-morrow-check".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                while let Ok(mut job) = jobs.recv() {
                    // Coalesce typing before invoking the compiler. Explicit requests
                    // bypass the delay, even when they arrive during it.
                    while job.automatic {
                        match jobs.recv_timeout(Duration::from_millis(180)) {
                            Ok(next) => job = next,
                            Err(RecvTimeoutError::Disconnected) => return,
                            Err(RecvTimeoutError::Timeout) => break,
                        }
                    }
                    let report = if job.source.len_bytes() > MAX_AUTHORING_SOURCE_BYTES {
                        failed("Plugin checks accept files up to 1 MiB")
                    } else {
                        check_source(&job.source.to_string(), job.tests)
                    };
                    if done.send((job.key, job.tests, report)).is_err() {
                        break;
                    }
                    wake();
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            rx,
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

impl Authoring {
    pub(crate) fn report(&self, key: Snapshot) -> Option<&AuthoringReport> {
        self.last
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, r)| r)
    }

    pub(crate) fn testing(&self, key: Snapshot) -> bool {
        self.queued == Some((key, true))
            || self
                .running
                .as_ref()
                .is_some_and(|(k, tests)| *k == key && *tests)
    }
}

fn failed(reason: impl Into<String>) -> AuthoringReport {
    AuthoringReport {
        ok: false,
        summary: reason.into(),
        ..Default::default()
    }
}

impl Controller {
    pub(crate) fn plugin_draft(&self) -> Option<Snapshot> {
        let doc = self.ws.active_document()?;
        if doc.language() != LanguageId::Morrow
            || matches!(doc.title().as_str(), "config.mr" | "theme.mr")
            || doc.path().is_some_and(|p| {
                self.opts
                    .themes_dir
                    .as_ref()
                    .is_some_and(|d| p.starts_with(d))
                    || self.config.path() == Some(p)
            })
        {
            return None;
        }
        Some((self.ws.active_buffer_id(), doc.revision()))
    }

    pub(crate) fn new_plugin_example(&mut self) {
        let body = crate::templates::plugin_source("my_plugin");
        self.open_scratch("my_plugin.mr", &body, LanguageId::Morrow);
        self.drop_empty_scratch();
        self.request_plugin_check(false);
    }

    pub(crate) fn request_plugin_check(&mut self, tests: bool) {
        self.open_inspector(Some(InspectorTab::Morrow));
        let Some(key) = self.plugin_draft() else {
            self.status(Severity::Info, "Open a Morrow plugin or choose New plugin");
            return;
        };
        if !self.authoring.testing(key) {
            self.authoring.queued = Some((key, tests));
        }
        self.poll_authoring();
        self.refresh_inspector();
    }

    fn clear_authoring_result(&mut self) {
        if let Some(((id, _), _)) = self.authoring.last.take() {
            if let Some(d) = self.decorations.get_mut(&id) {
                d.diagnostics_by_line.retain(|_, items| {
                    items.retain(|item| !item.message.starts_with("Morrow · "));
                    !items.is_empty()
                });
            }
            self.bump();
        }
    }

    pub(crate) fn poll_authoring(&mut self) {
        if self.authoring.worker.is_none()
            && self.authoring.queued.is_none()
            && self.authoring.last.is_none()
            && !(self.inspector_open() && self.inspector.tab == InspectorTab::Morrow)
        {
            return;
        }
        let current = self.plugin_draft();
        if self
            .authoring
            .last
            .as_ref()
            .is_some_and(|(k, _)| Some(*k) != current)
        {
            self.clear_authoring_result();
        }
        while let Some(worker) = &self.authoring.worker {
            match worker.rx.try_recv() {
                Ok((key, tests, report)) => {
                    if self.authoring.running == Some((key, tests)) {
                        self.authoring.running = None;
                        if current == Some(key) {
                            self.show_authoring_report(report);
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.authoring.worker = None;
                    self.authoring.running = None;
                    self.show_authoring_report(failed("Plugin check stopped unexpectedly"));
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        let request = self
            .authoring
            .queued
            .take()
            .filter(|(k, _)| Some(*k) == current);
        let Some(key) = current else {
            return;
        };
        let tests = match request {
            Some((_, tests)) => tests,
            None if self.inspector_open()
                && self.inspector.tab == InspectorTab::Morrow
                && self.authoring.running.is_none_or(|(k, _)| k != key)
                && self.authoring.report(key).is_none() =>
            {
                false
            }
            None => return,
        };
        self.clear_authoring_result();
        let Some(doc) = self.text_doc(key.0) else {
            return;
        };
        let source = doc.text().clone();
        if self.authoring.worker.is_none() {
            let slot = self.waker.clone();
            match Worker::start(move || {
                if let Some(wake) = slot.lock().ok().and_then(|w| w.clone()) {
                    wake();
                }
            }) {
                Ok(worker) => self.authoring.worker = Some(worker),
                Err(e) => {
                    self.show_authoring_report(failed(format!(
                        "Could not start plugin check: {e}"
                    )));
                    return;
                }
            }
        }
        let worker = self.authoring.worker.as_ref().unwrap();
        let job = Request {
            key,
            source,
            tests,
            automatic: request.is_none(),
        };
        match worker.tx.as_ref().unwrap().try_send(job) {
            Ok(()) => self.authoring.running = Some((key, tests)),
            Err(TrySendError::Full(_)) => {
                self.authoring.queued = request;
                return;
            }
            Err(TrySendError::Disconnected(_)) => {
                self.authoring.worker = None;
                self.authoring.running = None;
                self.show_authoring_report(failed("Plugin check stopped unexpectedly"));
            }
        }
        self.bump();
    }

    pub(crate) fn show_authoring_report(&mut self, report: AuthoringReport) {
        let Some(key) = self.plugin_draft() else {
            return;
        };
        self.clear_authoring_result();
        let Some(doc) = self.text_doc(key.0) else {
            return;
        };
        let text = doc.text().clone();
        for m in report.messages.iter().filter(|m| m.error).take(100) {
            let Some(line) = m.line.filter(|&line| line < text.line_count()) else {
                continue;
            };
            let row = text.line_text_without_newline(LineIdx(line));
            let start = row.floor_char_boundary(m.column.unwrap_or(0));
            let end = row.ceil_char_boundary(start + 1);
            self.decorations
                .entry(key.0)
                .or_default()
                .diagnostics_by_line
                .entry(line)
                .or_default()
                .push(InlineDiagnostic {
                    start,
                    end,
                    severity: DiagSeverity::Error,
                    message: format!("Morrow · {}", m.text),
                });
        }
        self.authoring.last = Some((key, report));
        self.bump();
    }

    pub(crate) fn goto_plugin_message(&mut self, index: usize) {
        let Some(key) = self.plugin_draft() else {
            return;
        };
        let Some(message) = self
            .authoring
            .report(key)
            .and_then(|r| r.messages.get(index))
        else {
            return;
        };
        if let Some(line) = message.line
            && let Some(doc) = self.text_doc(key.0)
            && line < doc.text().line_count()
        {
            let row = doc.text().line_text_without_newline(LineIdx(line));
            let column = row.floor_char_boundary(message.column.unwrap_or(0));
            self.goto(line, column);
        }
    }
}
