//! Plugin actions around built-in commands: before one, after one, or instead of it.
//!
//! Every way to run a command comes through [`Controller::perform`]: keys, the palette, the
//! `:` line, menus, buttons and toasts. So a command is advised once however it was asked
//! for, and never when it runs inside another one.
//!
//! An action runs in the middle of a key press, so it gets little fuel and little time, and
//! its writes count only when it succeeds. When one that stands in for a command fails, the
//! command itself runs as if nobody had stepped in.

use std::collections::HashMap;
use std::rc::Rc;

use zeile_core::{BufferId, ByteOffset, CommandId, Edit, KeyRun, Revision, Severity, StepMark};
use zeile_plugin_host::{AdviceLimits, DispatchResult, QueuedWrite};
use zeile_protocol::{Action, Advice as Declared, AdviceKind};
use zeile_ui_rune::UiCommand;

use crate::controller::Controller;
use crate::plugins::edit_batch;

/// One action of a plugin around one command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    plugin: String,
    command: CommandId,
    kind: AdviceKind,
    action: String,
}

/// Which commands have advice, in load order.
#[derive(Default)]
pub(crate) struct AdviceTable(HashMap<CommandId, Rc<[Entry]>>);

impl AdviceTable {
    /// Adds what `plugin` declares, all of it or nothing.
    pub(crate) fn add(&mut self, plugin: &str, declared: &[Declared]) -> Result<(), String> {
        let mut entries = Vec::with_capacity(declared.len());
        for advice in declared {
            // Commands with an argument belong to a plugin or stand for typed text.
            let known = CommandId::from_name(&advice.command)
                .filter(|command| !advice.command.contains(':') && !command.name().contains(':'));
            let Some(command) = known else {
                return Err(format!("There is no command `{}`.", advice.command));
            };
            if command.is_sealed() {
                return Err(format!("`{}` always works as it is.", advice.command));
            }
            entries.push(Entry {
                plugin: plugin.to_owned(),
                command,
                kind: advice.kind,
                action: advice.action.clone(),
            });
        }
        for entry in entries {
            let slot = self.0.entry(entry.command.clone()).or_default();
            *slot = slot.iter().cloned().chain([entry]).collect();
        }
        Ok(())
    }
}

/// Advice in force.
#[derive(Default)]
pub(crate) struct Advice {
    table: AdviceTable,
    /// A command runs with its advice now. Whatever that starts is not advised again.
    running: bool,
    /// A paste that waits for the system clipboard, and what comes after it.
    waiting: Option<Rest>,
    /// What one run may use.
    pub(crate) limits: AdviceLimits,
}

impl Advice {
    pub(crate) fn replace(&mut self, table: AdviceTable) {
        self.table = table;
    }

    fn of(&self, command: &CommandId) -> Option<Rc<[Entry]>> {
        if self.table.0.is_empty() || self.running {
            return None;
        }
        self.table.0.get(command).cloned()
    }
}

/// The end of an advised command.
struct Rest {
    after: Vec<Entry>,
    step: StepMark,
    /// Buffer ids start again with the next project.
    epoch: u64,
}

/// How a command was asked for, and so how it runs. It can run once.
pub(crate) enum Original {
    Key(KeyRun),
    Command(CommandId),
    /// A `:` line that only the app knows.
    Line(String),
    /// A button or a menu of the window.
    Ui(UiCommand),
    #[cfg(target_os = "macos")]
    Menu(fn(&mut Controller)),
}

/// The command behind a control that stands for one.
fn command_of(cmd: &UiCommand) -> Option<CommandId> {
    Some(match cmd {
        UiCommand::OpenFilePicker => CommandId::OpenFilePicker,
        UiCommand::OpenGlobalSearch => CommandId::OpenGlobalSearch,
        UiCommand::OpenBufferPicker => CommandId::OpenBufferPicker,
        UiCommand::OpenThemePicker => CommandId::OpenThemePicker,
        UiCommand::OpenKeymapPicker => CommandId::OpenKeymapPicker,
        UiCommand::OpenInspector => CommandId::OpenInspector,
        UiCommand::OpenVaultGraph => CommandId::OpenVaultGraph,
        UiCommand::OpenOrgAgenda => CommandId::OpenOrgAgenda,
        UiCommand::ToggleZen => CommandId::ToggleZenMode,
        UiCommand::ToggleMinimal => CommandId::ToggleMinimalMode,
        UiCommand::ToggleCompactChrome => CommandId::ToggleCompactChrome,
        UiCommand::ToggleProjection => CommandId::ToggleMarkdownProjection,
        UiCommand::ToggleTerminal => CommandId::ToggleTerminal,
        UiCommand::ToggleAgentFollow => CommandId::ToggleAgentFollow,
        UiCommand::ToggleAgentMode => CommandId::ToggleAgentMode,
        UiCommand::OpenProjects => CommandId::OpenProjects,
        UiCommand::OpenWrapped => CommandId::OpenWrapped,
        _ => return None,
    })
}

/// The command a `:` line of the app stands for, when keys can run it too.
fn command_of_line(line: &str) -> Option<CommandId> {
    Some(match line.trim() {
        "inspect" | "inspector" => CommandId::OpenInspector,
        "theme" | "themes" => CommandId::OpenThemePicker,
        "keymap" => CommandId::OpenKeymapPicker,
        "terminal" | "term" => CommandId::ToggleTerminal,
        "projects" | "project" => CommandId::OpenProjects,
        "agent follow" => CommandId::ToggleAgentFollow,
        "wrapped" | "stats" => CommandId::OpenWrapped,
        _ => return None,
    })
}

impl Controller {
    /// Runs `command` the way it was asked for, with whatever plugins put around it.
    /// Returns whether it did something.
    pub(crate) fn perform(&mut self, command: &CommandId, original: Original) -> bool {
        match self.extensions.advice.of(command) {
            None => self.run_original(original),
            Some(entries) => self.run_advised(command, &entries, original),
        }
    }

    /// A control of the window. Only one that stands for a command can have advice.
    pub(crate) fn perform_ui(&mut self, cmd: UiCommand) {
        let command = match &cmd {
            UiCommand::CloseBuffer(id) if *id == self.ws.active_buffer_id() => {
                Some(CommandId::CloseBuffer)
            }
            cmd => command_of(cmd),
        };
        match command {
            Some(command) => {
                self.perform(&command, Original::Ui(cmd));
            }
            None => self.ui_command(cmd),
        }
    }

    /// Commands typed on the `:` line that only the app understands. Returns true when
    /// `line` was one of them.
    pub(crate) fn app_command(&mut self, line: &str) -> bool {
        match command_of_line(line) {
            Some(command) => self.perform(&command, Original::Line(line.to_owned())),
            None => self.run_app_line(line),
        }
    }

    fn run_original(&mut self, original: Original) -> bool {
        match original {
            Original::Key(run) => {
                let out = self.ws.run_key(run);
                self.handle_outcome(out)
            }
            Original::Command(command) => {
                let out = self.ws.execute_command(command);
                self.handle_outcome(out)
            }
            Original::Line(line) => self.run_app_line(&line),
            Original::Ui(cmd) => {
                self.ui_command(cmd);
                true
            }
            #[cfg(target_os = "macos")]
            Original::Menu(run) => {
                run(self);
                true
            }
        }
    }

    fn run_advised(&mut self, command: &CommandId, entries: &[Entry], original: Original) -> bool {
        let of_kind = |kind| entries.iter().filter(move |e| e.kind == kind);
        let epoch = self.workspace_epoch;
        // One undo takes all of it back.
        let step = self.ws.begin_step();
        self.extensions.advice.running = true;
        self.extensions.advice.waiting = None;
        for entry in of_kind(AdviceKind::Before) {
            self.run_entry(entry);
        }
        // One that is switched off leaves the command to the one before it.
        let instead = of_kind(AdviceKind::Instead)
            .rfind(|e| self.plugins.advice_enabled(&e.plugin))
            .filter(|entry| !self.run_entry(entry));
        let used = match instead {
            Some(entry) => {
                if let Original::Key(run) = &original {
                    self.ws
                        .skip_key(run, &format!("handled by {}", entry.plugin));
                }
                true
            }
            None => self.run_original(original),
        };
        let rest = Rest {
            after: of_kind(AdviceKind::After).cloned().collect(),
            step,
            epoch,
        };
        let pastes = matches!(command, CommandId::PasteAfter | CommandId::PasteBefore);
        if pastes && self.waits_for_paste() {
            self.extensions.advice.waiting = Some(rest);
        } else {
            self.finish_advised(rest);
        }
        self.extensions.advice.running = false;
        used
    }

    /// The text of a paste arrived and is in the buffer.
    pub(crate) fn finish_advised_paste(&mut self) {
        if let Some(rest) = self.extensions.advice.waiting.take() {
            self.extensions.advice.running = true;
            self.finish_advised(rest);
            self.extensions.advice.running = false;
        }
    }

    fn finish_advised(&mut self, rest: Rest) {
        if rest.epoch != self.workspace_epoch {
            // The command opened another project, and nothing here is about that one.
            return;
        }
        for entry in &rest.after {
            // They see what the command left behind.
            self.note_focus();
            self.sync();
            self.run_entry(entry);
        }
        if rest.epoch == self.workspace_epoch {
            self.ws.end_step(rest.step);
        }
    }

    /// Runs one action and commits its writes, all or none. Returns whether the command has
    /// to run where the action would stand in for it.
    fn run_entry(&mut self, entry: &Entry) -> bool {
        let action = Action::new(&entry.action)
            .with_text(entry.command.name())
            .with_int(1);
        let limits = AdviceLimits {
            allow_original: entry.kind == AdviceKind::Instead,
            ..self.extensions.advice.limits
        };
        let plugin = &entry.plugin;
        let seen = self.source_revision();
        // In the middle of a key press nothing is serialized again that did not change.
        let snapshot = self.view_snapshot(plugin);
        let mut run = self
            .plugins
            .dispatch_advice(plugin, &action, &snapshot, limits);
        let mut failed = run.result.error.take();
        if failed.is_none()
            && let Err(why) = self.advice_writes_fit(&run.result, seen)
        {
            run.result.writes.clear();
            run.result.toasts = self.plugins.advice_failed(plugin, &why);
            run.call_original = limits.allow_original;
            failed = Some(why);
        }
        self.apply_dispatch(plugin, run.result, seen);
        if let Some(why) = failed {
            let why = why.lines().next().unwrap_or_default();
            let text = format!("{plugin} failed at `{}`: {why}", entry.command.name());
            self.status(Severity::Warning, text);
        }
        run.call_original
    }

    /// Whether everything an action wants to write can be written. Half of it would be worse
    /// than the command it surrounds.
    fn advice_writes_fit(
        &self,
        result: &DispatchResult,
        seen: Option<(BufferId, Revision)>,
    ) -> Result<(), String> {
        let mut batches: HashMap<BufferId, Vec<Edit>> = HashMap::new();
        for write in &result.writes {
            match write {
                QueuedWrite::ProposeEdit {
                    buffer_id,
                    start_byte,
                    end_byte,
                    insert,
                } => {
                    let id = BufferId(u64::try_from(*buffer_id).unwrap_or(u64::MAX));
                    batches.entry(id).or_default().push(Edit::new(
                        ByteOffset(*start_byte),
                        ByteOffset(*end_byte),
                        insert.clone(),
                    ));
                }
                // The plugin would run again and again, all inside this key press.
                QueuedWrite::RequestWork(req)
                    if !matches!(
                        req.kind.as_str(),
                        "zeile.timer" | "zeile.compute" | "git.status"
                    ) =>
                {
                    return Err("it asked for work, which takes a timer or compute here".into());
                }
                _ => {}
            }
        }
        for (id, edits) in batches {
            let doc = self
                .text_doc(id)
                .ok_or_else(|| format!("there is no text buffer {}", id.0))?;
            if seen.is_some_and(|(b, rev)| b == id && rev != doc.revision()) {
                return Err("the text changed meanwhile".into());
            }
            edit_batch(doc.text(), edits)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
