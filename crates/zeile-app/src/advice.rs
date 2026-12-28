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

use zeile_core::{CommandId, KeyRun, PausedStep, Severity, StepMark};
use zeile_plugin_host::{AdviceLimits, PluginVersion};
use zeile_protocol::{Action, Advice as Declared, AdviceKind};
use zeile_ui_rune::UiCommand;

use crate::controller::Controller;

mod preflight;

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

    fn holds(&self, entry: &Entry) -> bool {
        self.0
            .get(&entry.command)
            .is_some_and(|all| all.contains(entry))
    }
}

/// Advice in force.
#[derive(Default)]
pub(crate) struct Advice {
    table: AdviceTable,
    /// A command runs with its advice now. Whatever that starts is not advised again.
    running: bool,
    /// The latest paste, while it waits for the system clipboard.
    waiting: Option<Waiting>,
    /// What one run may use.
    pub(crate) limits: AdviceLimits,
}

impl Advice {
    /// Puts `table` in force. What waits for the clipboard and is not in it never runs, also
    /// when it comes back before the clipboard answers.
    pub(crate) fn replace(&mut self, table: AdviceTable) {
        if let Some(waiting) = &mut self.waiting {
            waiting.after.retain(|(entry, _)| table.holds(entry));
        }
        self.table = table;
    }

    /// Another paste takes the place of the one that waits.
    pub(crate) fn forget_paste(&mut self) {
        self.waiting = None;
    }

    /// Whether commands run without advice from now on. Returns what it was.
    pub(crate) const fn quiet(&mut self, quiet: bool) -> bool {
        std::mem::replace(&mut self.running, quiet)
    }

    fn of(&self, command: &CommandId) -> Option<Rc<[Entry]>> {
        if self.table.0.is_empty() || self.running {
            return None;
        }
        self.table.0.get(command).cloned()
    }
}

/// The end of an advised command.
pub(crate) struct Rest {
    after: Vec<Entry>,
    step: StepMark,
    /// Buffer ids start again with the next project.
    epoch: u64,
}

/// The [`Rest`] of a paste whose text is still on its way. The person goes on meanwhile, so
/// plugins and texts may be others when it arrives.
struct Waiting {
    /// The [`zeile_ui_rune::PasteRequest`] it belongs to.
    request: u64,
    after: Vec<(Entry, PluginVersion)>,
    step: PausedStep,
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
            Some(entries) => self.run_advised(&entries, original),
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

    fn run_advised(&mut self, entries: &[Entry], original: Original) -> bool {
        let of_kind = |kind| entries.iter().filter(move |e| e.kind == kind);
        let epoch = self.workspace_epoch;
        // One undo takes all of it back.
        let step = self.ws.begin_step();
        self.extensions.advice.running = true;
        for entry in of_kind(AdviceKind::Before) {
            self.run_entry(entry);
        }
        // One that is switched off leaves the command to the one before it.
        let instead = of_kind(AdviceKind::Instead)
            .rfind(|e| self.plugins.advice_enabled(&e.plugin))
            .filter(|entry| !self.run_entry(entry));
        let pastes = self.pastes;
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
        let after = of_kind(AdviceKind::After).cloned();
        if self.pastes == pastes {
            self.finish_advised(Rest {
                after: after.collect(),
                step,
                epoch,
            });
        } else {
            let version = |e: &Entry| Some(self.plugins.plugin(&e.plugin)?.version());
            self.extensions.advice.waiting = Some(Waiting {
                request: self.pastes,
                after: after
                    .filter_map(|e| Some((version(&e)?, e)))
                    .map(|(v, e)| (e, v))
                    .collect(),
                step: self.ws.pause_step(step),
                epoch,
            });
        }
        self.extensions.advice.running = false;
        used
    }

    /// The text for paste `request` arrived and goes into the buffer next. Returns what comes
    /// after it, for [`Self::finish_advised`]. Only the versions of plugins that were asked
    /// then, and whose advice still counts, have a part in it.
    pub(crate) fn resume_advised(&mut self, request: u64) -> Option<Rest> {
        let waiting = self.extensions.advice.waiting.as_ref()?;
        if waiting.request != request || waiting.epoch != self.workspace_epoch {
            return None;
        }
        // Plugins may have come and gone since the last look at them.
        self.settle_layers();
        let waiting = self.extensions.advice.waiting.take()?;
        let runs = |(entry, version): (Entry, PluginVersion)| {
            let plugin = self.plugins.plugin(&entry.plugin)?;
            (plugin.version() == version).then_some(entry)
        };
        Some(Rest {
            after: waiting.after.into_iter().filter_map(runs).collect(),
            step: self.ws.resume_step(&waiting.step),
            epoch: waiting.epoch,
        })
    }

    /// Runs what comes after a command, and makes all of it one step of undo.
    pub(crate) fn finish_advised(&mut self, rest: Rest) {
        let running = self.extensions.advice.quiet(true);
        if rest.epoch != self.workspace_epoch {
            // The command opened another project, and nothing here is about that one.
            self.extensions.advice.quiet(running);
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
        self.extensions.advice.quiet(running);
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
            && let Err(why) = self.check_writes(plugin, &run.result.writes, seen)
        {
            run.result.writes.clear();
            run.result.toasts = self.plugins.advice_refused(plugin, run.before.take(), &why);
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
}

#[cfg(test)]
pub(crate) mod tests;
