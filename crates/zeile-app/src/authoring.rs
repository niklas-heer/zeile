//! Compile the active Morrow draft without installing or reloading it. Keep
//! at most one worker and one pending test request per workspace. A pending
//! test always refers to the exact snapshot the user asked to run.
//!
//! Every check also starts a sandboxed preview of the draft
//! ([`zeile_plugin_host::authoring::PreviewSession`]). The worker compiles it and runs
//! `init`; the UI thread renders it and runs its actions against the editor snapshot.
//! The preview reads only the draft and never changes it: its writes come back as a list.
//! While the draft does not compile, the last preview that ran stays on screen, marked
//! as an older version. Scenes (`offline`) start no worker and do the same work inline.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Duration;

use zeile_core::{BufferId, DocumentText, Keymap, LanguageId, LineIdx, Revision, Severity};
use zeile_display::{DiagSeverity, InlineDiagnostic};
use zeile_plugin_host::authoring::{
    AuthoringReport, KeysOver, MAX_AUTHORING_SOURCE_BYTES, PreviewSession, PreviewStep,
    check_source_over,
};
use zeile_plugin_host::bridge::{OpenBufferInfo, PaneInfo, WorkspaceLayout};
use zeile_plugin_host::{HostSnapshot, PluginBrokerPolicy};
use zeile_protocol::{Action, PluginEvent};

use crate::{controller::Controller, inspector::InspectorTab};

type Snapshot = (BufferId, Revision);

mod workshop;

#[derive(Default)]
pub(crate) struct Authoring {
    pub(crate) workshop: workshop::Workshop,
    worker: Option<Worker>,
    running: Option<(Snapshot, bool)>,
    queued: Option<(Snapshot, bool)>,
    last: Option<(Snapshot, AuthoringReport)>,
    preview: Option<Preview>,
    /// Why the draft at this snapshot started no preview.
    preview_error: Option<(Snapshot, String)>,
}

/// The draft plugin running in its sandbox.
pub(crate) struct Preview {
    /// The draft snapshot the running session was compiled from.
    pub(crate) key: Snapshot,
    pub(crate) session: PreviewSession,
    /// Why the last render failed; the view of the render before it stays shown.
    pub(crate) render_error: Option<String>,
    /// What happened to the state when the draft changed.
    pub(crate) note: Option<&'static str>,
    /// The last action and what it did inside the sandbox.
    pub(crate) last: Option<(String, PreviewStep)>,
    pub(crate) pending_input: Option<Action>,
}

type Started = Result<PreviewSession, String>;

/// Check `source` and start its preview: the whole job of the worker, also run inline
/// by scenes.
fn check_and_start(
    source: &DocumentText,
    tests: bool,
    modules: Option<&std::path::Path>,
    keymap: &Keymap,
) -> (AuthoringReport, Started) {
    if source.len_bytes() > MAX_AUTHORING_SOURCE_BYTES {
        let reason = "Plugin checks accept files up to 1 MiB";
        return (failed(reason), Err(reason.to_owned()));
    }
    let source = source.to_string();
    let dir = modules.map(zeile_protocol::SharedModuleDir::new);
    let provider: &dyn zeile_protocol::ModuleProvider = match dir.as_ref() {
        Some(dir) => dir,
        None => &zeile_protocol::NoModules,
    };
    (
        check_source_over(&source, tests, provider, KeysOver::Person(keymap)),
        PreviewSession::start_with_modules(&source, provider),
    )
}

struct Request {
    modules: Option<std::path::PathBuf>,
    /// The person's own, which the keys of the plugin would lie on.
    keymap: Keymap,
    key: Snapshot,
    source: DocumentText,
    tests: bool,
    automatic: bool,
}

struct Worker {
    tx: Option<SyncSender<Request>>,
    rx: Receiver<(Snapshot, bool, AuthoringReport, Started)>,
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
                    let (report, preview) = check_and_start(
                        &job.source,
                        job.tests,
                        job.modules.as_deref(),
                        &job.keymap,
                    );
                    if done.send((job.key, job.tests, report, preview)).is_err() {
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

    /// Whether errors of the draft in `buffer` are marked in its text.
    pub(crate) fn marks(&self, buffer: BufferId) -> bool {
        let last = self.last.as_ref();
        last.is_some_and(|((id, _), report)| *id == buffer && !report.ok)
    }

    pub(crate) fn testing(&self, key: Snapshot) -> bool {
        self.queued == Some((key, true))
            || self
                .running
                .as_ref()
                .is_some_and(|(k, tests)| *k == key && *tests)
    }

    /// The running preview. It belongs to the draft buffer of `key` and is older than
    /// the draft when its own key differs.
    pub(crate) fn preview(&self, key: Snapshot) -> Option<&Preview> {
        self.preview.as_ref().filter(|p| p.key.0 == key.0)
    }

    /// Why the draft at `key` started no preview.
    pub(crate) fn preview_error(&self, key: Snapshot) -> Option<&str> {
        self.preview_error
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, e)| e.as_str())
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
                    || self
                        .plugins
                        .shared_modules_dir()
                        .is_some_and(|d| p.starts_with(d))
            })
        {
            return None;
        }
        Some((self.ws.active_buffer_id(), doc.revision()))
    }

    /// Installing a copy is a separate host gesture. A preview action cannot
    /// start it, and confirmation is valid only for the draft the user checked.
    pub(crate) fn prompt_install_copy(&mut self) {
        use crate::overlay::{OverlayState, PromptAction};
        let Some(key) = self.plugin_draft() else {
            return;
        };
        if !self.authoring.report(key).is_some_and(|r| r.ok) {
            self.status(
                Severity::Warning,
                "Check the current draft before installing",
            );
            return;
        }
        let title = self.ws.active_document().unwrap().title();
        let base = title.trim_end_matches(" (live)");
        let base = base.strip_suffix(".mr").unwrap_or(base);
        let suggestion = if zeile_protocol::is_valid_plugin_name(base) && base.len() <= 60 {
            if self.plugins.plugin(base).is_some() {
                format!("my_{base}")
            } else {
                base.to_owned()
            }
        } else {
            "my_plugin".into()
        };
        self.set_overlay(OverlayState::prompt(
            PromptAction::InstallCopy(key.0, key.1),
            "Install a new local plugin",
            "Name",
            suggestion,
        ));
    }

    pub(crate) fn install_copy(&mut self, key: Snapshot, name: &str) -> Result<(), String> {
        use std::{fs, io::Write};
        if self.plugin_draft() != Some(key) || !self.authoring.report(key).is_some_and(|r| r.ok) {
            return Err("Draft changed. Check it again before installing.".into());
        }
        if name.len() > 64 || !zeile_protocol::is_valid_plugin_name(name) {
            return Err("Use 1 to 64 lowercase letters, digits or underscores".into());
        }
        let dir = self
            .opts
            .plugin_dir
            .clone()
            .ok_or("No plugin directory in this session")?;
        let path = dir.join(format!("{name}.mr"));
        // A new name must not inherit permissions left by a removed plugin.
        if matches!(name, "config" | "editor" | "theme" | "inspector")
            || self.plugins.is_reserved_builtin(name)
            || self.plugins.lockfile().get(name).is_some()
            || self.plugins.plugin(name).is_some()
            || dir.join(name).symlink_metadata().is_ok()
            || self.buffer_for_path(&path).is_some()
        {
            return Err(format!(
                "Choose a new plugin name. {name} is already in use."
            ));
        }
        let source = self.ws.active_document().unwrap().text().to_string();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut file =
            fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if let Err(e) = file
            .write_all(source.as_bytes())
            .and_then(|_| file.sync_all())
        {
            let _ = fs::remove_file(&path);
            return Err(e.to_string());
        }
        drop(file);
        self.load_plugin_named(name)?;
        self.studio_changed();
        let installed = self.open_path(&path)?;
        self.authoring.workshop.follow_copy(key.0, installed);
        self.request_plugin_check(false);
        self.toast(
            "info",
            format!("Installed {name}"),
            &format!(
                "Review permissions. Add \"{name}\" to plugins in config.mr to load it at startup."
            ),
        );
        Ok(())
    }

    /// A handwritten config remains code. Only update an unchanged, generated
    /// settings file or create one when the user explicitly requests it.
    pub(crate) fn enable_draft_on_startup(&mut self) {
        let Some(name) = self.installed_draft() else {
            return;
        };
        let mut next = self.config.config().clone();
        if next.plugins.contains(&name) {
            return;
        }
        if !self.can_update_generated_config() {
            self.toast(
                "info",
                "Kept your config.mr",
                &format!("Add \"{name}\" to plugins to load it at startup."),
            );
            return;
        }
        next.plugins.push(name.clone());
        if self.commit_config(&next) {
            self.status(Severity::Info, format!("Zeile will load {name} at startup"));
        }
    }

    pub(crate) fn installed_draft(&self) -> Option<String> {
        let path = self.ws.active_document()?.path()?;
        let name = path.file_stem()?.to_str()?;
        let p = self.plugins.plugin(name)?;
        (p.is_runnable() && !p.builtin && p.source_path.as_deref() == Some(path))
            .then(|| name.to_owned())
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

    pub(crate) fn invalidate_module_preview(&mut self) {
        if let Some(key) = self.plugin_draft()
            && (self.authoring.report(key).is_some()
                || self.authoring.running.is_some()
                || (self.inspector_open() && self.inspector.tab == InspectorTab::Morrow))
        {
            self.authoring.queued.get_or_insert((key, false));
        }
    }

    pub(crate) fn clear_authoring_result(&mut self) {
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
        self.poll_workshop();
        let live = self.live_recheck(self.ws.active_buffer_id());
        if self.authoring.worker.is_none()
            && self.authoring.queued.is_none()
            && self.authoring.last.is_none()
            && self.authoring.preview.is_none()
            && live.is_none()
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
        // A preview follows its draft buffer through edits, and ends with it.
        if self
            .authoring
            .preview
            .as_ref()
            .is_some_and(|p| current.is_none_or(|k| k.0 != p.key.0))
        {
            self.authoring.preview = None;
            self.bump();
        }
        while let Some(worker) = &self.authoring.worker {
            match worker.rx.try_recv() {
                Ok((key, tests, report, preview)) => {
                    if self.authoring.running == Some((key, tests)) {
                        self.authoring.running = None;
                        // A reply for an older revision is dropped whole: its report and
                        // its preview describe text the user has already changed.
                        if current == Some(key) {
                            if !report.messages.iter().any(|m| m.error) {
                                self.drop_live_complaint(key.0);
                            }
                            self.show_authoring_report(report);
                            self.adopt_preview(key, preview);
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
            None if (live.is_some()
                || (self.inspector_open() && self.inspector.tab == InspectorTab::Morrow))
                && self.authoring.running.is_none_or(|(k, _)| k != key)
                && self.authoring.report(key).is_none() =>
            {
                live.unwrap_or(false)
            }
            None => return,
        };
        self.clear_authoring_result();
        let Some(doc) = self.text_doc(key.0) else {
            return;
        };
        let source = doc.text().clone();
        let keymap = self.own_keymap(self.ws.keymap().preset()).0;
        if self.offline {
            // Scenes freeze background work: do the job here, with nothing to go stale.
            let (report, preview) =
                check_and_start(&source, tests, self.plugins.shared_modules_dir(), &keymap);
            self.show_authoring_report(report);
            self.adopt_preview(key, preview);
            return;
        }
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
            modules: self.plugins.shared_modules_dir().map(ToOwned::to_owned),
            keymap,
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
        // A scene shows a report it computed itself; give it the matching preview.
        if self.offline && self.authoring.preview.as_ref().is_none_or(|p| p.key != key) {
            let preview = match self.plugins.shared_modules_dir() {
                Some(dir) => PreviewSession::start_with_modules(
                    &text.to_string(),
                    &zeile_protocol::SharedModuleDir::new(dir),
                ),
                None => PreviewSession::start(&text.to_string()),
            };
            self.adopt_preview(key, preview);
        }
        self.bump();
    }

    /// Draft code has no approval. Build its own input from the source it
    /// already has, never from the workspace, terminal, agents or disk.
    fn preview_snapshot(
        &self,
        session: &zeile_plugin_host::authoring::PreviewSession,
    ) -> HostSnapshot {
        let Some((id, _)) = self.plugin_draft() else {
            return HostSnapshot::default();
        };
        let Some(doc) = self.text_doc(id) else {
            return HostSnapshot::default();
        };
        let mut snap = HostSnapshot::new(std::sync::Arc::new(doc.text().clone()));
        snap.buffer_id = 1;
        snap.buffer_path = "draft.mr".into();
        if session.capabilities().externs.contains("editor.appearance") {
            crate::appearance::fill(
                &mut snap,
                crate::appearance::sample_themes(),
                "zeile-dark",
                zeile_core::KeymapPreset::Helix,
            );
        }
        snap.cursor_line = self.cursor_line(id) as i64;
        snap.buffer_revision = doc.revision().0 as i64;
        // A picker can preview its real rows without learning any filenames or
        // IDs from the user's workspace. The draft always occupies pane 1.
        snap.workspace_json = WorkspaceLayout {
            active_pane: 1,
            source_buffer: 1,
            panes: vec![PaneInfo {
                id: 1,
                buffer_id: 1,
                projection: "code".into(),
                focused: true,
            }],
            buffers: vec![OpenBufferInfo {
                id: 1,
                kind: "text".into(),
                title: snap.buffer_path.clone(),
                path: snap.buffer_path.clone(),
                modified: false,
                visible: true,
            }],
        }
        .to_json();
        if self.authoring.workshop.is_tour(id) {
            snap.workspace_json = workshop::sample_workspace().to_json();
        }
        if let Some(pane) = self.pane_showing(id).and_then(|p| self.ws.pane(p)) {
            let info = crate::plugin_editing::selections_info(
                BufferId(1),
                doc.revision(),
                Some(zeile_core::PaneId(1)),
                &pane.selections,
                doc.text(),
            );
            snap.cursor_byte = info.ranges[pane.selections.primary_index()].cursor;
            snap.selections_json = serde_json::to_string(&info).unwrap_or_default();
        }
        snap
    }

    /// Replaces the running preview with the one started from the draft at `key`. The
    /// user's place carries over like a hot reload would carry it. A draft that started
    /// none leaves the running preview alone.
    fn adopt_preview(&mut self, key: Snapshot, started: Started) {
        let mut session = match started {
            Ok(session) => session,
            Err(error) => {
                self.authoring.preview_error = Some((key, error));
                self.bump();
                return;
            }
        };
        self.authoring.preview_error = None;
        let previous = self.authoring.preview.take().filter(|p| p.key.0 == key.0);
        let mut note = None;
        let mut carried = false;
        if self.authoring.workshop.rewind.take() == Some(key) {
            session.rewind(self.authoring.workshop.state.as_ref());
            carried = session.is_modified();
        } else if let Some(previous) = previous.filter(|p| p.session.is_modified()) {
            match session.carry_state(previous.session.state()) {
                Ok(()) => carried = true,
                Err(_) => note = Some("State reset: migrate failed on the previous state."),
            }
        }
        let snap = self.preview_snapshot(&session);
        let policy = self.plugins.policy();
        let mut render_error = session.render(&snap, policy).err();
        if render_error.is_some() && carried {
            // The new code cannot draw the old state. Start over instead of showing a trap
            // the user did not write.
            session.reset();
            render_error = session.render(&snap, policy).err();
            note = Some("State reset: the new version could not show the previous state.");
        }
        self.authoring.preview = Some(Preview {
            key,
            session,
            render_error,
            note,
            last: None,
            pending_input: None,
        });
        self.bump();
    }

    /// Runs `step` on the running preview, then renders it against the draft as it is
    /// now. Preview code runs on the UI thread only here, with the budget of any plugin
    /// run, and is handed nothing it could change.
    fn step_preview(
        &mut self,
        step: impl FnOnce(&mut Preview, &HostSnapshot, &PluginBrokerPolicy),
    ) {
        let Some(mut preview) = self.authoring.preview.take() else {
            self.status(Severity::Info, "No plugin preview is running");
            return;
        };
        let snap = self.preview_snapshot(&preview.session);
        let policy = self.plugins.policy();
        step(&mut preview, &snap, policy);
        preview.render_error = preview.session.render(&snap, policy).err();
        self.authoring.preview = Some(preview);
        self.refresh_inspector();
        self.bump();
    }

    /// A button, line, or key of the previewed plugin: runs its `update` in the sandbox.
    pub(crate) fn preview_action(&mut self, action: Action) {
        self.step_preview(|preview, snap, policy| {
            let mut action = action;
            let pending = preview.pending_input.take();
            if let Some(spec) = preview.session.extensions().prompts.get(&action.name) {
                if action.text_arg.trim().is_empty() {
                    preview.pending_input = Some(action);
                    return;
                }
                if pending.is_some_and(|p| p.name == action.name && p.int_arg == action.int_arg) {
                    action.text_arg = action.text_arg.trim().to_owned();
                    action = spec.submission(action);
                }
            }
            let name = action.name.clone();
            let step = preview
                .session
                .dispatch(PluginEvent::Action(action), snap, policy);
            preview.last = Some((name, step));
        });
    }

    /// Puts the preview back to the state its `init` returned.
    pub(crate) fn reset_plugin_preview(&mut self) {
        self.step_preview(|preview, _, _| {
            preview.session.reset();
            preview.note = None;
            preview.last = None;
            preview.pending_input = None;
        });
    }

    /// Renders the preview again against the draft as it is now.
    pub(crate) fn refresh_plugin_preview(&mut self) {
        self.step_preview(|_, _, _| {});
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
