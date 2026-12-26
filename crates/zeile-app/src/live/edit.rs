//! The person edits a live module themselves, in an ordinary tab.
//!
//! Saving the tab sends its text the way an agent's change goes: the worker compiles, tests
//! and starts it, and a version that fails changes nothing. The tab always knows which
//! version its text was written against. While it has no unsaved edits it follows the
//! module, and with unsaved edits nothing replaces its text but the person.

use zeile_core::{
    BufferId, BufferKind, ByteOffset, ChangeSet, Edit as TextEdit, KeyInput, LanguageId,
    LogicalKey, Revision, Severity,
};
use zeile_plugin_host::PluginVersion;
use zeile_plugin_host::authoring::{AuthoringMessage, AuthoringReport, MessageKind};
use zeile_protocol::live::{LiveDiagnostic, LiveError, LiveErrorCode, live_plugin_name};
use zeile_ui_rune::{ConflictBanner, LiveChangeState};

use super::Change;
use super::work::bare;
use crate::controller::Controller;

/// A tab with the source of a live module.
pub(super) struct Tab {
    module: String,
    /// Tells the module from a later one with the same name.
    plugin: PluginVersion,
    /// The generation the text was written against, and its source.
    base: u64,
    from: String,
    /// The person wrote that generation, so no other place has their text.
    mine: bool,
    /// The text on its way to the worker.
    saving: Option<Revision>,
    /// The latest save failed, and whether a test did. The text is checked as it changes
    /// until one works.
    broken: Option<bool>,
    /// The generation whose arrival under unsaved edits the person has heard about.
    told: u64,
    /// Who made that one, when it was somebody else.
    told_by: Option<String>,
    /// The latest version came from going back, so nobody wrote it.
    undone: bool,
}

/// A version of the person on its way in.
pub(super) struct Edit {
    pub(super) tab: BufferId,
    revision: Revision,
    pub(super) source: String,
}

fn tab_name(module: &str) -> String {
    format!("{}.mr (live)", bare(module))
}

/// `live_my_todos` in a sentence.
fn spoken(module: &str) -> String {
    bare(module).replace('_', " ")
}

impl Controller {
    /// Opens the source of live module `name`, or of the one that changed last, and gives
    /// it the keyboard. Returns whether it did.
    pub(crate) fn edit_live(&mut self, name: Option<&str>) -> bool {
        let found = match name {
            Some(name) => live_plugin_name(name).filter(|name| self.is_live(name)),
            None => {
                let changed = self.live.changes.iter().rev().map(|c| &c.module);
                changed.into_iter().find(|m| self.is_live(m)).cloned()
            }
        };
        let Some(module) = found else {
            let text = match name {
                Some(name) => format!("There is no live module named {name}"),
                None => "There is no live module to edit yet".into(),
            };
            self.status(Severity::Info, text);
            return false;
        };
        let open = self.live.tabs.iter().find(|(_, tab)| tab.module == module);
        let open = open.map(|(id, _)| *id);
        let head = self.plugins.live_source(&module);
        let head = head.map(|(base, source)| (base, source.to_owned()));
        let version = self.plugins.plugin(&module).map(|p| p.version());
        if open.is_none() && head.is_none() {
            let text = format!("{} stopped, so it has no code to edit", spoken(&module));
            self.status(Severity::Info, text);
            return false;
        }
        if !self.leave_for_workshop() {
            return false;
        }
        if let Some(id) = open {
            self.show_text_buffer(id);
            return true;
        }
        let (Some((base, from)), Some(plugin)) = (head, version) else {
            return false;
        };
        let id = self.open_scratch(&tab_name(&module), &from, LanguageId::Morrow);
        self.drop_empty_scratch();
        if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
            doc.set_host_saves(true);
        }
        let mine = self.head_is_yours(&module);
        self.live.tabs.insert(
            id,
            Tab {
                module,
                plugin,
                base,
                from,
                mine,
                saving: None,
                broken: None,
                told: base,
                told_by: None,
                undone: false,
            },
        );
        self.bump();
        true
    }

    /// The change that led to the newest version of `module`.
    fn newest_change(&self, module: &str) -> Option<&Change> {
        let mut changes = self.live.changes.iter().rev();
        changes.find(|c| c.module == module && !matches!(c.state, LiveChangeState::RolledBack(_)))
    }

    /// Whether the person wrote the newest version of `module`.
    pub(super) fn head_is_yours(&self, module: &str) -> bool {
        self.newest_change(module).is_some_and(|c| c.yours)
    }

    /// The generation the text of tab `id` was written against.
    pub(super) fn live_tab_base(&self, id: BufferId) -> Option<u64> {
        self.live.tabs.get(&id).map(|tab| tab.base)
    }

    // ----- following the module --------------------------------------------------------

    /// Brings every tab up to date with its module.
    pub(super) fn follow_live_modules(&mut self) {
        if self.live.tabs.is_empty() {
            return;
        }
        // A version of the person that went back on its own must not take their text along.
        self.show_rollbacks();
        let ids: Vec<BufferId> = self.live.tabs.keys().copied().collect();
        for id in ids {
            if self.text_doc(id).is_none_or(|doc| !doc.host_saves()) {
                // Closed, or saved under a path of the person's own.
                self.live.tabs.remove(&id);
            } else {
                self.follow_live_module(id);
            }
        }
    }

    fn follow_live_module(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.get(&id) else {
            return;
        };
        let module = tab.module.clone();
        let same = |p: &zeile_plugin_host::LoadedPlugin| p.version().is_of_same_plugin(tab.plugin);
        if !self.is_live(&module) || !self.plugins.plugin(&module).is_some_and(same) {
            self.leave_live_tab(id);
            return;
        }
        let Some((head, source)) = self.plugins.live_source(&module) else {
            // It is down. A fix is written against the version that failed.
            return;
        };
        if head == tab.base || head == tab.told {
            return;
        }
        let Some(doc) = self.text_doc(id) else {
            return;
        };
        let (modified, revision) = (doc.is_modified(), doc.revision());
        let same_text = doc.text().to_string() == source;
        let moved = source != tab.from;
        let source = source.to_owned();
        if modified && moved && !same_text {
            let by = self.last_author(&module).filter(|_| !tab.undone);
            let name = spoken(&module);
            let what = match &by {
                Some(by) => format!("{by} changed {name}"),
                None => format!("{name} changed"),
            };
            if let Some(tab) = self.live.tabs.get_mut(&id) {
                (tab.told, tab.told_by, tab.undone) = (head, by, false);
            }
            let text = format!("{what} while you edit it. Your text stays.");
            self.status(Severity::Info, text);
            return;
        }
        let mine = self.head_is_yours(&module);
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            (tab.base, tab.told, tab.mine, tab.undone) = (head, head, mine, false);
            tab.from.clone_from(&source);
        }
        if same_text {
            if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
                doc.mark_saved(revision);
            }
        } else if !modified {
            self.replace_tab_text(id, &source);
        }
        self.forget_conflict(id);
        self.bump();
    }

    /// Who made the newest version of `module`, unless it was the person.
    fn last_author(&self, module: &str) -> Option<String> {
        let change = self.newest_change(module)?;
        (!change.yours && !change.client.is_empty()).then(|| change.client.clone())
    }

    /// Replaces the lines that differ, so the caret and the view stay where they are.
    fn replace_tab_text(&mut self, id: BufferId, source: &str) {
        let Some(old) = self.text_doc(id).map(|doc| doc.text().to_string()) else {
            return;
        };
        let edits = zeile_display::line_edits(&old, source)
            .into_iter()
            .map(|(at, text)| TextEdit::new(ByteOffset(at.start), ByteOffset(at.end), text))
            .collect();
        let changed = ChangeSet::new(edits)
            .map_err(|e| e.to_string())
            .and_then(|c| self.ws.follow_change(id, c).map_err(|e| e.to_string()));
        if let Err(e) = changed {
            self.status(Severity::Error, format!("Could not update the tab: {e}"));
            return;
        }
        if let Some(lines) = self.text_doc(id).map(|doc| doc.text().line_count()) {
            // The person did not type it.
            self.studio.set_line_baseline(id, lines);
        }
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            tab.broken = None;
        }
        self.sync();
    }

    /// The module of tab `id` is gone. The text stays, and what the person wrote counts as
    /// unsaved, because nothing else has it now.
    fn leave_live_tab(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.remove(&id) else {
            return;
        };
        let name = bare(&tab.module);
        let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
            return;
        };
        doc.set_host_saves(false);
        doc.set_display_name(Some(format!("{name}.mr")));
        let theirs = tab.mine || doc.is_modified();
        if theirs {
            doc.mark_unsaved();
            self.status(
                Severity::Info,
                format!(
                    "{} is gone. Your code stays in its tab: save it with :w PATH.",
                    spoken(&tab.module)
                ),
            );
        }
        self.forget_conflict(id);
        self.bump();
    }

    fn forget_conflict(&mut self, id: BufferId) {
        self.conflict.take_if(|(of, _)| *of == id);
    }

    /// A change of `module` was taken back, and its tab goes along.
    pub(super) fn live_undone(&mut self, module: &str) {
        for tab in self.live.tabs.values_mut().filter(|t| t.module == module) {
            (tab.mine, tab.undone) = (false, true);
        }
    }

    /// The version the person wrote does not run: it failed or was not allowed. Their text
    /// stays as unsaved edits on what runs now.
    pub(super) fn live_edit_refused(&mut self, module: &str, generation: Option<u64>) {
        let head = self.plugins.live_source(module);
        let head = head.map(|(head, source)| (head, source.to_owned()));
        let mut unsaved = Vec::new();
        for (id, tab) in &mut self.live.tabs {
            if tab.module != module || !tab.mine || generation.is_some_and(|g| g != tab.base) {
                continue;
            }
            if let Some((head, source)) = &head {
                (tab.base, tab.told) = (*head, *head);
                tab.from.clone_from(source);
                tab.mine = false;
            }
            unsaved.push(*id);
        }
        for id in unsaved {
            if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) {
                doc.mark_unsaved();
            }
        }
    }

    /// `module` lives on as the plugin in `path`, and its tab with it.
    pub(super) fn live_tab_kept(&mut self, module: &str, path: &std::path::Path) {
        self.follow_live_modules();
        let head = self.plugins.live_source(module).map(|(head, _)| head);
        let of = self.live.tabs.iter();
        let tabs = of.filter(|(_, tab)| tab.module == module && Some(tab.base) == head);
        for id in tabs.map(|(id, _)| *id).collect::<Vec<_>>() {
            let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(id) else {
                continue;
            };
            if doc.continue_in_file(path).is_ok() {
                self.live.tabs.remove(&id);
                self.forget_conflict(id);
            }
        }
    }

    // ----- saving ----------------------------------------------------------------------

    /// `:w!` and `:reload` when the tab of a live module has the keyboard. Returns whether
    /// it was one of them.
    pub(crate) fn live_tab_line(&mut self, line: &str) -> bool {
        let id = self.ws.active_buffer_id();
        let over = match line.trim() {
            "w!" | "write!" => true,
            "reload" => false,
            _ => return false,
        };
        if !self.live.tabs.contains_key(&id) {
            return false;
        }
        self.ws.handle_key(KeyInput::new(LogicalKey::Escape));
        if over {
            self.save_live_tab(id, true);
        } else {
            self.take_live_version(id);
        }
        true
    }

    pub(crate) fn save_live_tabs(&mut self) {
        let modified = |id: &&BufferId| self.ws.is_buffer_modified(**id);
        let ids: Vec<BufferId> = self.live.tabs.keys().filter(modified).copied().collect();
        for id in ids {
            self.save_live_tab(id, false);
        }
    }

    /// Sends the text of tab `id` as the next version of its module. When the module has
    /// changed since, the person is asked which version they want, unless `over` says so.
    pub(crate) fn save_live_tab(&mut self, id: BufferId, over: bool) {
        self.follow_live_modules();
        let Some((tab, doc)) = self.live.tabs.get(&id).zip(self.text_doc(id)) else {
            return;
        };
        let (module, revision) = (tab.module.clone(), doc.revision());
        let name = spoken(&module);
        if self.live.paused {
            let text = format!("Live changes are paused. Resume them to save {name}.");
            self.status(Severity::Warning, text);
            return;
        }
        if tab.saving == Some(revision) {
            return;
        }
        if !doc.is_modified() {
            let waits = self.plugins.pending_approval(&module).is_some();
            let text = if waits {
                // They want it, so an earlier no does not keep the question away.
                self.live.denied_at = None;
                format!("{name} waits for your permission")
            } else {
                format!("{name} runs this version")
            };
            self.status(Severity::Info, text);
            return;
        }
        let source = doc.text().to_string();
        if let Some((head, running)) = self.plugins.live_source(&module)
            && head != tab.base
        {
            if !over {
                self.ask_which_version(id);
                return;
            }
            let running = running.to_owned();
            if let Some(tab) = self.live.tabs.get_mut(&id) {
                (tab.base, tab.told, tab.from) = (head, head, running);
            }
        }
        self.forget_conflict(id);
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            tab.saving = Some(revision);
        }
        self.status(Severity::Info, format!("Checking {name}"));
        let edit = Edit {
            tab: id,
            revision,
            source,
        };
        self.queue_edit(module, edit);
    }

    fn ask_which_version(&mut self, id: BufferId) {
        let Some(tab) = self.live.tabs.get(&id) else {
            return;
        };
        let banner = ConflictBanner {
            path: spoken(&tab.module),
            live: Some(tab.told_by.clone().unwrap_or_default()),
        };
        self.conflict = Some((id, banner));
        self.bump();
    }

    /// The person's answer to [`Self::ask_which_version`]. Returns whether it was one.
    pub(crate) fn decide_live_conflict(&mut self, id: BufferId, theirs: bool) -> bool {
        if !self.live.tabs.contains_key(&id) {
            return false;
        }
        if theirs {
            self.take_live_version(id);
        } else {
            self.save_live_tab(id, true);
        }
        true
    }

    /// Shows what the module runs, or waits to run, in place of the text of the tab.
    fn take_live_version(&mut self, id: BufferId) {
        let Some(module) = self.live.tabs.get(&id).map(|tab| tab.module.clone()) else {
            return;
        };
        let head = self.plugins.live_source(&module);
        let Some((head, source)) = head.map(|(head, source)| (head, source.to_owned())) else {
            return;
        };
        let mine = self.head_is_yours(&module);
        self.replace_tab_text(id, &source);
        if let Some(tab) = self.live.tabs.get_mut(&id) {
            (tab.base, tab.told, tab.from, tab.mine) = (head, head, source, mine);
        }
        self.forget_conflict(id);
        self.clear_live_marks(id);
        self.status(
            Severity::Info,
            format!(
                "This is what {} runs. Undo brings your text back.",
                spoken(&module)
            ),
        );
    }

    /// The version the person sent is in: it runs, or waits for their permission.
    pub(super) fn live_edit_done(&mut self, name: &str, edit: &Edit, waits: bool) {
        let mine = self.head_is_yours(name);
        if let Some(tab) = self.live.tabs.get_mut(&edit.tab)
            && let Some((head, source)) = self.plugins.live_source(name)
        {
            (tab.base, tab.told) = (head, head);
            source.clone_into(&mut tab.from);
            (tab.mine, tab.broken) = (mine, None);
            tab.saving.take_if(|sent| *sent == edit.revision);
        }
        if let Some(BufferKind::Text(doc)) = self.ws.buffer_mut(edit.tab) {
            doc.mark_saved(edit.revision);
        }
        self.clear_live_marks(edit.tab);
        let name = spoken(name);
        let text = if waits {
            self.live.denied_at = None;
            format!("{name} waits for your permission")
        } else {
            format!("{name} runs your version. Keep it to have it next time.")
        };
        self.status(Severity::Info, text);
    }

    /// The version the person sent changed nothing. Their text stays unsaved.
    pub(super) fn live_edit_failed(&mut self, name: &str, edit: &Edit, e: &LiveError) {
        self.follow_live_modules();
        let shown = self.plugin_draft() == Some((edit.tab, edit.revision));
        let Some(tab) = self.live.tabs.get_mut(&edit.tab) else {
            // Its module went meanwhile, and the tab has said so.
            return;
        };
        tab.saving.take_if(|sent| *sent == edit.revision);
        if e.code == LiveErrorCode::Stale && tab.told != tab.base {
            self.ask_which_version(edit.tab);
            return;
        }
        let failed = |d: &&LiveDiagnostic| matches!(&*d.severity, "error" | "test_failed");
        let mut errors = e.diagnostics.iter().filter(failed);
        let first = errors.clone().find(|d| d.line > 0).or(errors.next());
        if let Some(d) = first {
            tab.broken = Some(d.severity == "test_failed");
        }
        let why = first.map_or_else(
            || e.message.lines().next().unwrap_or_default().to_owned(),
            |d| match (short(&d.message), d.line) {
                (what, 0) => what.to_owned(),
                (what, line) => format!("Line {line}: {what}"),
            },
        );
        let name = spoken(name);
        self.status(Severity::Error, format!("{name} was not changed: {why}"));
        if shown && first.is_some() {
            self.show_authoring_report(report(e));
        }
    }

    /// Whether the draft at `key` is a tab whose latest save failed, and whether to run its
    /// tests again.
    pub(crate) fn live_recheck(&self, id: BufferId) -> Option<bool> {
        self.live.tabs.get(&id)?.broken
    }

    /// Takes the marks of a failed save away.
    fn clear_live_marks(&mut self, id: BufferId) {
        if self.authoring.marks(id) {
            self.clear_authoring_result();
        }
    }
}

/// The problem alone. Its code and the hint stand at the line it is about.
fn short(message: &str) -> &str {
    let line = message.lines().next().unwrap_or_default();
    let what = line.split("; hint: ").next().unwrap_or(line);
    match what.split_once(": ") {
        Some((code, rest)) if code.starts_with('E') && code[1..].parse::<u32>().is_ok() => rest,
        _ => what,
    }
}

/// What the worker said about the text, as the check of a plugin draft reports it.
fn report(e: &LiveError) -> AuthoringReport {
    let zero_based = |n: u32| usize::try_from(n).ok()?.checked_sub(1);
    let messages: Vec<_> = e
        .diagnostics
        .iter()
        .map(|d| AuthoringMessage {
            kind: match &*d.severity {
                "error" => MessageKind::Error,
                "test_failed" => MessageKind::TestFailed,
                "test_passed" => MessageKind::TestPassed,
                _ => MessageKind::Warning,
            },
            error: matches!(&*d.severity, "error" | "test_failed"),
            line: zero_based(d.line),
            column: zero_based(d.column),
            text: d.message.clone(),
        })
        .collect();
    let count = |kind| messages.iter().filter(|m| m.kind == kind).count();
    AuthoringReport {
        ok: false,
        summary: e.message.clone(),
        tests_passed: count(MessageKind::TestPassed),
        tests_failed: count(MessageKind::TestFailed),
        messages,
        ..AuthoringReport::default()
    }
}
