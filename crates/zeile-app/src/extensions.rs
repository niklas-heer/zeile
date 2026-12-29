//! An extension contributes commands and a key layer through a pure declaration.
//! Only a user gesture can dispatch a transactional update. Automatic hooks run
//! once per observed change with a read-only broker and cannot enqueue more work.
//!
//! Plugin signals (`editor.emit_signal`) follow the same rule: a committed run of an
//! approved sender queues them, and after the whole dispatch chain committed, the host
//! delivers each one to the few plugins that subscribed to its topic through
//! `Extensions.signals`. Receivers run like hooks, with every write refused, so a signal
//! can never borrow a receiver's capabilities, emit further signals, or queue work.
mod filters;
mod layers;

use std::collections::{BTreeMap, VecDeque};

use zeile_core::{
    BufferId, CommandId, KeyInput, LanguageId, LogicalKey, Mode, PaneId, Revision, SelectionSet,
    Severity,
};
use zeile_protocol::{Action, Extensions, PluginEvent, UiNode};
use zeile_ui_rune::SurfaceItem;

use crate::controller::Controller;
use crate::plugins::Reads;

pub(crate) use layers::{Suspension, live_binding, person_keymap};

/// Most plugins one signal is delivered to, in plugin-name order.
const MAX_SIGNAL_RECEIVERS: usize = 8;
/// Most signals one dispatch chain may leave queued for delivery; later ones are dropped
/// with a status warning.
const MAX_PENDING_SIGNALS: usize = 16;
/// Longest key chord a plugin mode may bind.
const MAX_CHORD_KEYS: usize = 4;

/// One committed `editor.emit_signal` write, waiting for delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginSignal {
    pub(crate) from: String,
    pub(crate) topic: String,
    pub(crate) payload_json: String,
}

#[derive(Default)]
pub(crate) struct ExtensionState {
    pub(crate) timers: Vec<crate::plugins::compute::Timer>,
    /// Those of plugins that wait for the end of a pause or for the person.
    pub(crate) parked_timers: Vec<crate::plugins::compute::Timer>,
    /// The timers each earlier version of a live module had when the next one took over, and
    /// those a kept plugin had when it came to rest.
    pub(crate) earlier_timers:
        std::collections::BTreeMap<String, Vec<(u64, Vec<crate::plugins::compute::Timer>)>>,
    pub(crate) compute: Option<crate::plugins::compute::Worker>,
    pub(crate) data: Option<crate::plugins::data::Worker>,
    filter: Option<filters::InputFilter>,
    pub(crate) items: Vec<SurfaceItem>,
    pub(crate) projected: Option<BufferId>,
    pub(crate) tools: crate::projections::ToolProjection,
    last: Option<EditorInput>,
    inputs_rev: u64,
    /// State of the parts subscribers read that nothing announces.
    unannounced: u64,
    // Captures module swaps and manual actions even if they did not edit a file.
    rendered: BTreeMap<String, (u64, u64)>,
    layer: Option<KeyLayer>,
    pub(crate) layers: layers::Layers,
    pub(crate) advice: crate::advice::Advice,
    /// Signals committed runs emitted, delivered after their dispatch chain finished.
    pending_signals: VecDeque<PluginSignal>,
}

struct KeyLayer {
    owner: String,
    generation: u64,
    buffer: BufferId,
    name: String,
    /// Each binding is a chord of one or more keys. No chord is a prefix of another.
    keys: Vec<(Vec<KeyInput>, String)>,
    /// Receives every key no chord binds (exclusive typing capture).
    typing: Option<String>,
    /// Runs when the user leaves the mode.
    exit: Option<String>,
    /// Keys of a chord typed so far.
    pending: Vec<KeyInput>,
}

/// A key the typing action may receive: the character for typed text (`int_arg` 0), or
/// the Helix name of a named editing key (`int_arg` 1). Ctrl, Alt, Super and function
/// keys stay with the editor, and so does `:` so the command line is always reachable.
fn typed_key(key: KeyInput) -> Option<(String, i64)> {
    if key.ctrl || key.alt || key.super_key {
        return None;
    }
    match key.key {
        LogicalKey::Char(':') => None,
        LogicalKey::Char(c) => Some((c.to_string(), 0)),
        LogicalKey::Escape | LogicalKey::F(_) => None,
        _ => Some((key.to_string(), 1)),
    }
}

/// Parse a plugin's mode bindings into chords, or say why the layer cannot start.
fn parse_mode_keys(spec: &Extensions) -> Result<Vec<(Vec<KeyInput>, String)>, String> {
    let mut keys: Vec<(Vec<KeyInput>, String)> = Vec::new();
    for (binding, action) in &spec.mode_keys {
        let chord = KeyInput::parse_sequence(binding)
            .map_err(|_| format!("Invalid mode key: {binding}"))?
            .into_iter()
            .map(KeyInput::normalized)
            .collect::<Vec<_>>();
        if chord.len() > MAX_CHORD_KEYS {
            return Err(format!(
                "Mode chord longer than {MAX_CHORD_KEYS} keys: {binding}"
            ));
        }
        if chord
            .iter()
            .any(|k| k.key == LogicalKey::Escape || k.ctrl || k.super_key)
        {
            return Err(format!("Reserved mode key: {binding}"));
        }
        if let Some((other, _)) = keys
            .iter()
            .find(|(k, _)| k.starts_with(&chord) || chord.starts_with(k))
        {
            let other = other.iter().map(ToString::to_string).collect::<Vec<_>>();
            return Err(format!(
                "Duplicate or overlapping mode keys: {binding} and {}",
                other.join(" ")
            ));
        }
        keys.push((chord, action.clone()));
    }
    Ok(keys)
}

#[derive(PartialEq, Eq)]
struct EditorInput {
    buffer: BufferId,
    revision: Revision,
    saves: u64,
    selections: SelectionSet,
    pane: PaneId,
    mode: Mode,
}

impl EditorInput {
    fn events(&self, before: Option<&Self>) -> Vec<&'static str> {
        let Some(old) = before.filter(|old| old.buffer == self.buffer) else {
            return vec!["enter"];
        };
        let mut events = Vec::new();
        if self.pane != old.pane {
            events.push("pane");
        }
        if self.revision != old.revision {
            events.push("change");
        }
        if self.selections != old.selections {
            events.push("selection");
        }
        if self.saves != old.saves {
            events.push("save");
        }
        if self.mode != old.mode {
            events.push("mode");
        }
        events
    }
}

impl Controller {
    pub(crate) fn extension(&self, name: &str) -> Option<&Extensions> {
        let plugin = self.plugins.plugin(name).filter(|p| p.is_runnable())?;
        let spec = &plugin.module.as_ref()?.extensions;
        if spec.language.is_some()
            && self
                .language_provider(self.ws.active_buffer_id())
                .map(|(owner, _)| owner)
                != Some(name)
        {
            return None;
        }
        Some(spec)
    }

    pub(crate) fn extend_palette(&self, entries: &mut Vec<(CommandId, String)>) {
        for p in self.plugins.active_plugins() {
            let name = &p.name;
            let Some(spec) = self.extension(name) else {
                continue;
            };
            if !p.builtin {
                entries.push((
                    CommandId::OpenPluginBuffer(name.clone()),
                    format!("{name} · Open buffer"),
                ));
            }
            entries.push((
                CommandId::InspectPlugin(name.clone()),
                format!("Inspect plugin source · {name}"),
            ));
            for (action, label) in &spec.commands {
                entries.push((
                    CommandId::PluginCommand {
                        plugin: name.clone(),
                        action: action.clone(),
                    },
                    format!("{name} · {label}"),
                ));
            }
            if !spec.mode_keys.is_empty() {
                entries.push((
                    CommandId::PluginMode(name.clone()),
                    format!("{name} · Toggle {} mode", spec.mode),
                ));
            }
        }
    }

    pub(crate) fn run_plugin_command(&mut self, plugin: &str, action: &str) {
        if self
            .extension(plugin)
            .is_some_and(|e| e.commands.contains_key(action))
        {
            self.send_extension_action(plugin, action);
        } else {
            self.status(
                Severity::Error,
                format!("Unknown or inactive command {plugin}:{action}"),
            );
        }
    }

    fn send_extension_action(&mut self, plugin: &str, action: &str) {
        let action = Action::new(action);
        if !self.prompt_for_action(plugin, &action) {
            self.dispatch_plugin_action(plugin, action);
        }
    }

    pub(crate) fn toggle_plugin_mode(&mut self, plugin: &str) {
        if self
            .extensions
            .layer
            .as_ref()
            .is_some_and(|layer| layer.owner == plugin)
        {
            self.leave_plugin_mode("toggle");
            return;
        }
        if !self.may_take_typing() {
            return;
        }
        let Some(spec) = self.extension(plugin).filter(|s| !s.mode_keys.is_empty()) else {
            self.status(Severity::Error, format!("No active mode for {plugin}"));
            return;
        };
        if self.ws.active_document().is_none() {
            self.status(
                Severity::Info,
                "Choose a text buffer to enter a plugin mode",
            );
            return;
        }
        let keys = match parse_mode_keys(spec) {
            Ok(keys) => keys,
            Err(message) => {
                self.status(Severity::Error, format!("{plugin}: {message}"));
                return;
            }
        };
        let optional = |id: &str| (!id.is_empty()).then(|| id.to_owned());
        let (typing, exit) = (optional(&spec.mode_typing), optional(&spec.mode_exit));
        let name = spec.mode.clone();
        let generation = self
            .plugins
            .plugin(plugin)
            .expect("active plugin")
            .generation;
        self.extensions.layer = Some(KeyLayer {
            owner: plugin.to_owned(),
            generation,
            buffer: self.ws.active_buffer_id(),
            name: name.clone(),
            keys,
            typing,
            exit,
            pending: Vec::new(),
        });
        self.ws.keymap_mut().reset_pending();
        self.status(Severity::Info, format!("{name} mode · Esc to leave"));
        self.publish_surfaces();
    }

    /// Leave the mode the user is in. The layer is gone before the plugin's exit action
    /// runs, so that action can never capture another key.
    fn leave_plugin_mode(&mut self, reason: &str) {
        let exit = self
            .current_layer()
            .and_then(|l| Some((l.owner.clone(), l.exit.clone()?)));
        self.extensions.layer = None;
        self.ws.keymap_mut().reset_pending();
        self.publish_surfaces();
        self.status(Severity::Info, "Left plugin mode");
        if let Some((owner, action)) = exit {
            self.dispatch_plugin_action(&owner, Action::new(&action).with_text(reason));
        }
    }

    /// Ends the mode of a plugin, its typing filter and every chord, without a word to the
    /// plugin.
    fn drop_plugin_typing(&mut self) {
        self.extensions.layer = None;
        self.extensions.filter = None;
        self.ws.keymap_mut().reset_pending();
    }

    /// Whether plugins may take what the person types. Says so when they may not.
    fn may_take_typing(&mut self) -> bool {
        if self.suspended() {
            self.say_plugins_off();
        }
        !self.suspended()
    }

    pub(crate) fn say_plugins_off(&mut self) {
        let text = format!("Plugins are off. {} brings them back.", layers::WAY_OUT);
        self.status(Severity::Info, text);
    }

    fn current_layer(&self) -> Option<&KeyLayer> {
        let layer = self.extensions.layer.as_ref()?;
        let plugin = self.plugins.plugin(&layer.owner)?;
        (layer.buffer == self.ws.active_buffer_id()
            && self.extension(&layer.owner).is_some()
            && plugin.generation == layer.generation)
            .then_some(layer)
    }

    pub(crate) fn canvas_owner(&self) -> Option<&str> {
        self.sidebar
            .iter()
            .find(|p| p.document.panel_layout() == zeile_protocol::PanelLayout::Canvas)
            .map(|p| p.plugin.as_str())
    }

    /// Keep typing and composition off the hidden document. The generated buffer's
    /// line actions only make sense with a visible cursor in that buffer.
    pub(crate) fn canvas_key(&mut self, key: KeyInput) -> bool {
        let Some(name) = self.canvas_owner() else {
            return false;
        };
        let name = name.to_owned();
        if key.key == LogicalKey::Escape {
            if name == crate::inspector::INSPECTOR && self.authoring.workshop.full.is_some() {
                self.workshop_action("back", "");
                self.refresh_inspector();
            } else {
                self.toggle_sidebar_plugin(&name);
            }
        } else if key.ctrl || key.super_key || key.alt {
            self.global_studio_key(key);
        } else if let Some(ch) = key.printable_char()
            && let Some(action) = self
                .plugins
                .view(&name)
                .and_then(|v| v.keys.get(&ch.to_string()))
                .cloned()
        {
            self.plugin_action(&name, action);
        }
        true
    }

    /// Whether the plugin mode in front has a binding for `key`, or for a chord that goes on
    /// with it.
    pub(crate) fn plugin_mode_binds(&self, key: KeyInput) -> bool {
        self.ws.mode() == self.ws.resting_mode()
            && self.current_layer().is_some_and(|layer| {
                let mut chord = layer.pending.clone();
                chord.push(key.normalized());
                layer.keys.iter().any(|(k, _)| k.starts_with(&chord))
            })
    }

    pub(crate) fn plugin_mode_key(&mut self, key: KeyInput) -> bool {
        let Some(layer) = self.current_layer() else {
            return false;
        };
        if self.ws.mode() != self.ws.resting_mode() || self.ws.keymap().is_pending() {
            return false;
        }
        let owner = layer.owner.clone();
        let name = layer.name.clone();
        let chording = !layer.pending.is_empty();
        if key.key == LogicalKey::Escape {
            if chording {
                self.set_chord(Vec::new());
                self.status(Severity::Info, format!("{name} · chord cancelled"));
            } else {
                self.leave_plugin_mode("escape");
            }
            return true;
        }
        // Editor shortcuts are never captured; they also abandon a half-typed chord.
        if key.ctrl || key.super_key {
            self.set_chord(Vec::new());
            return false;
        }
        let mut chord = layer.pending.clone();
        chord.push(key.normalized());
        if let Some((_, action)) = layer.keys.iter().find(|(k, _)| *k == chord) {
            let action = action.clone();
            self.set_chord(Vec::new());
            self.send_extension_action(&owner, &action);
            return true;
        }
        if layer.keys.iter().any(|(k, _)| k.starts_with(&chord)) {
            let typed = chord.iter().map(ToString::to_string).collect::<Vec<_>>();
            self.status(Severity::Info, format!("{name} · {} …", typed.join(" ")));
            self.set_chord(chord);
            return true;
        }
        if chording {
            // A wrong second key ends the chord and does nothing else, so it can never
            // reach the buffer as a stray edit.
            let typed = chord.iter().map(ToString::to_string).collect::<Vec<_>>();
            self.set_chord(Vec::new());
            self.status(
                Severity::Warning,
                format!("{name} · no binding for {}", typed.join(" ")),
            );
            return true;
        }
        let Some(typing) = layer.typing.clone() else {
            return false;
        };
        let Some((text, named)) = typed_key(key) else {
            return false;
        };
        // Typed keys skip prompts (validation forbids one on this action) and go to
        // this plugin only. A handler that fails gives the keyboard back to the editor
        // instead of swallowing every following key.
        let action = Action::new(&typing).with_text(text).with_int(named);
        let snap_rev = self.source_revision();
        let snap = self.plugin_snapshot(&owner);
        let result = self
            .plugins
            .dispatch_event(&owner, PluginEvent::Action(action), &snap);
        let failure = result.error.clone();
        self.apply_dispatch(&owner, result, snap_rev);
        if let Some(message) = failure {
            self.extensions.layer = None;
            self.ws.keymap_mut().reset_pending();
            self.publish_surfaces();
            self.status(
                Severity::Error,
                format!("Left {name} mode, {owner} failed: {message}"),
            );
        }
        true
    }

    fn set_chord(&mut self, chord: Vec<KeyInput>) {
        if let Some(layer) = self.extensions.layer.as_mut() {
            layer.pending = chord;
        }
    }

    /// Show the exact source behind an installed UI. Embedded sources open in
    /// editable scratch buffers, so exploring one cannot modify the installation.
    pub(crate) fn inspect_plugin_source(&mut self, name: &str, node: &str) {
        let Some(plugin) = self.plugins.plugin(name).filter(|p| p.is_runnable()) else {
            self.status(Severity::Error, format!("No active plugin {name}"));
            return;
        };
        let path = plugin.source_path.clone();
        let live = plugin.live().is_some();
        let Some(source) = plugin
            .module
            .as_ref()
            .and_then(|m| m.sources.get_by_name("main"))
        else {
            return;
        };
        let body = source.text.clone();
        let generation = plugin.generation;
        self.close_overlay();
        if let Some(path) = path {
            if let Err(message) = self.open_path(&path) {
                self.status(Severity::Error, message);
                return;
            }
        } else if live {
            if !self.edit_live(Some(name)) {
                return;
            }
        } else {
            self.open_scratch(&format!("{name}.mr"), &body, LanguageId::Morrow);
        }
        let text = self
            .ws
            .active_document()
            .map(|d| d.text().to_string())
            .unwrap_or_default();
        let line = zeile_plugin_host::playground::node_line(&text, node)
            .or_else(|| text.lines().position(|l| l.contains("fn view(")))
            .unwrap_or(0);
        self.goto(line, 0);
        self.request_plugin_check(false);
        let location = if node.is_empty() {
            name.to_owned()
        } else {
            format!("{name} · {node}")
        };
        self.status(
            Severity::Info,
            format!("{location} · generation {generation}"),
        );
    }

    /// Give the keyboard back when the mode's plugin may no longer have it.
    pub(crate) fn drop_stale_layer(&mut self) {
        if self.extensions.layer.is_some() && self.current_layer().is_none() {
            self.extensions.layer = None;
            self.ws.keymap_mut().reset_pending();
            self.publish_surfaces();
        }
    }

    /// Coalesce keys, edits and focus changes between frames. Never call Morrow
    /// from paint or a text transaction. Unchanged frames execute no plugins.
    pub(crate) fn poll_extensions(&mut self) {
        if self.extensions.layer.is_some() && self.current_layer().is_none() {
            self.extensions.layer = None;
            self.publish_surfaces();
        }
        let owner = self
            .source
            .and_then(|id| self.language_provider(id))
            .map(|(name, _)| name.to_owned());
        let subscribed = |p: &zeile_plugin_host::LoadedPlugin| {
            p.module.as_ref().is_some_and(|m| {
                let spec = &m.extensions;
                if spec.language.is_some() {
                    owner.as_deref() == Some(p.name.as_str())
                } else {
                    spec.live || !spec.hooks.is_empty()
                }
            })
        };
        let mut subscribers = self
            .plugins
            .active_plugins()
            .filter(|p| subscribed(p))
            .peekable();
        if subscribers.peek().is_none() {
            drop(subscribers);
            if !self.extensions.rendered.is_empty() {
                self.extensions.rendered.clear();
                self.extensions.last = None;
                self.publish_surfaces();
            }
            return;
        }
        let current = self.source.and_then(|id| {
            let doc = self.text_doc(id)?;
            let pane = self.ws.pane(self.pane_showing(id)?)?;
            Some(EditorInput {
                buffer: id,
                revision: doc.revision(),
                saves: doc.successful_saves(),
                selections: pane.selections.clone(),
                pane: pane.id,
                mode: self.ws.mode(),
            })
        });
        // Worker replies can change the view (e.g. diagnostic counts) without
        // a text edit. Updating a view must not manufacture a change hook.
        let subscribers: Vec<_> = subscribers.collect();
        let count = subscribers.len();
        let unannounced = self.reads_state(
            "",
            subscribers
                .iter()
                .map(|p| self.reads(&p.name))
                .fold(Reads::NONE, Reads::or)
                .and(Reads::UNANNOUNCED),
        );
        let changed = current != self.extensions.last
            || self.extensions.inputs_rev != self.inputs_rev
            || self.extensions.unannounced != unannounced;
        let mut names = Vec::new();
        for plugin in subscribers {
            let previous = self.extensions.rendered.get(&plugin.name);
            if changed || previous != Some(&(plugin.generation, plugin.run_count)) {
                let fresh = previous.is_none_or(|(generation, _)| *generation != plugin.generation);
                names.push((plugin.name.clone(), fresh));
            }
        }
        if !changed && names.is_empty() && count == self.extensions.rendered.len() {
            return;
        }
        self.extensions.inputs_rev = self.inputs_rev;
        self.extensions.unannounced = unannounced;
        self.extensions.rendered.retain(|name, _| {
            self.plugins
                .plugin(name)
                .is_some_and(|p| p.is_runnable() && subscribed(p))
        });
        let events = current
            .as_ref()
            .map(|i| i.events(self.extensions.last.as_ref()))
            .unwrap_or_default();
        self.extensions.last = current;
        let buffer = self.extensions.last.as_ref().map(|i| i.buffer.0 as i64);
        for (name, fresh) in names {
            let Some(spec) = self.extension(&name) else {
                continue;
            };
            let live = spec.live || spec.language.is_some();
            let mut dispatched = false;
            if let Some(buffer) = buffer {
                let events: &[&str] = if fresh { &["enter"] } else { &events };
                let actions = events
                    .iter()
                    .filter_map(|&event| {
                        spec.hooks
                            .get(event)
                            .map(|action| Action::new(action).with_int(buffer).with_text(event))
                    })
                    .collect::<Vec<_>>();
                // One snapshot serves all events of this plugin. Other plugins read
                // other parts, and serialized payloads are shared underneath.
                let mut snapshot = None;
                for action in actions {
                    let snapshot = snapshot.get_or_insert_with(|| self.view_snapshot(&name));
                    let result = self.plugins.dispatch_hook(&name, action, snapshot);
                    if let Some(message) = result.error {
                        self.plugin_failed(&name, &format!("{name} hook: {message}"));
                        break;
                    }
                    dispatched = true;
                }
            }
            // A change to something this plugin cannot read is not its business.
            if (live && (fresh || changed) && !self.view_is_current(&name))
                || dispatched
                || self.plugins.plugin(&name).is_some_and(|p| p.view_dirty)
            {
                self.refresh_plugin_now(&name);
            }
            if let Some(p) = self.plugins.plugin(&name) {
                self.extensions
                    .rendered
                    .insert(name, (p.generation, p.run_count));
            }
        }
        self.publish_surfaces();
    }

    /// How many more signals the queue takes.
    pub(crate) fn signals_left(&self) -> usize {
        MAX_PENDING_SIGNALS.saturating_sub(self.extensions.pending_signals.len())
    }

    /// Queue a committed `editor.emit_signal` write for delivery. The queue is bounded;
    /// a full queue drops the signal and says so once per overflowing signal.
    pub(crate) fn queue_signal(&mut self, from: &str, topic: String, payload_json: String) {
        if self.signals_left() == 0 {
            self.status(
                Severity::Warning,
                format!("plugin {from}: signal `{topic}` dropped (queue is full)"),
            );
            return;
        }
        self.extensions.pending_signals.push_back(PluginSignal {
            from: from.to_owned(),
            topic,
            payload_json,
        });
    }

    /// Deliver every queued signal to the plugins that subscribed to its topic through
    /// `Extensions.signals`, at most [`MAX_SIGNAL_RECEIVERS`] per signal, in plugin-name
    /// order. Each receiver runs read-only, like a hook: its state may change, every
    /// write is refused, so delivery can never cascade into more signals or work.
    pub(crate) fn deliver_signals(&mut self) {
        while let Some(signal) = self.extensions.pending_signals.pop_front() {
            // `active_plugins` iterates the name-ordered map, so delivery order is
            // deterministic. The sender never receives its own signal.
            let from_live = self
                .plugins
                .plugin(&signal.from)
                .and_then(|p| p.live())
                .map(|live| live.session.clone());
            let receivers: Vec<String> = self
                .plugins
                .active_plugins()
                .filter(|p| p.name != signal.from)
                // Another plugin's signal may carry what a session may not read.
                .filter(|p| {
                    p.live()
                        .is_none_or(|to| from_live.as_ref() == Some(&to.session))
                })
                .filter(|p| {
                    p.module
                        .as_ref()
                        .is_some_and(|m| m.extensions.signals.contains_key(&signal.topic))
                })
                .map(|p| p.name.clone())
                .take(MAX_SIGNAL_RECEIVERS)
                .collect();
            for name in receivers {
                // Re-check through `extension`: it applies the same runnable and
                // language gating hooks get, and a receiver may have been unloaded by
                // an earlier delivery's refresh.
                let Some(action) = self
                    .extension(&name)
                    .and_then(|spec| spec.signals.get(&signal.topic))
                    .cloned()
                else {
                    continue;
                };
                let action = Action::new(action).with_text(signal.payload_json.clone());
                let snap = self.plugin_snapshot(&name);
                let result = self.plugins.dispatch_hook(&name, action, &snap);
                if let Some(message) = result.error {
                    self.plugin_failed(
                        &name,
                        &format!("{name} signal {}: {message}", signal.topic),
                    );
                    continue;
                }
                self.refresh_plugin_now(&name);
            }
        }
    }

    pub(crate) fn publish_surfaces(&mut self) {
        self.publish_source_views();
        let owner = self
            .source
            .and_then(|id| self.language_provider(id))
            .map(|(name, _)| name);
        let mut items = Vec::new();
        if let Some(filter) = &self.extensions.filter {
            items.push(SurfaceItem {
                plugin: filter.owner.clone(),
                slot: "status".into(),
                node: UiNode::stat_line("input-filter", format!("Filter · {}", filter.owner)),
                line: None,
            });
        }
        if let Some(layer) = self.current_layer() {
            items.push(SurfaceItem {
                plugin: layer.owner.clone(),
                slot: "status".into(),
                node: UiNode::stat_line("mode", format!("{} · Esc", layer.name)),
                line: None,
            });
        }
        for p in self.plugins.active_plugins() {
            if !p.module.as_ref().is_some_and(|m| {
                if m.extensions.language.is_some() {
                    owner == Some(p.name.as_str())
                } else {
                    m.extensions.live
                }
            }) {
                continue;
            }
            // A live module that fails keeps its last view until it recovers or goes back.
            if p.live().is_none() && (p.last_error.is_some() || p.view_dirty) {
                continue;
            }
            let Some(view) = &p.view else { continue };
            for entry in &view.surfaces {
                let line = usize::try_from(entry.line).ok();
                if line.is_some() && self.source != Some(self.ws.active_buffer_id()) {
                    continue;
                }
                items.push(SurfaceItem {
                    plugin: p.name.clone(),
                    slot: entry.slot.clone(),
                    line,
                    node: entry.node.clone(),
                });
            }
        }
        if items != self.extensions.items {
            self.extensions.items = items;
            self.bump();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_ui_rune::{EditorHost, UiCommand};

    // No Rust registry entry or reserved name. The declaration, actions and
    // contributed items come from a file installed outside the repository.
    const SOURCE: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["mark": "Mark paragraph"],
        mode: "Proof", mode_keys: ["m": "mark"], live: true,
        hooks: ["enter": "note", "selection": "note", "change": "note", "save": "note", "pane": "note", "mode": "note"],
    )
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "initial") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            let wrote = editor.propose_edit(editor.buffer_id(), 0, 0, "!")
            if wrote { editor.StateEnvelope(json: "marked") }
            else { editor.StateEnvelope(json: a.text_arg) }
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(surfaces: [
        editor.Surface(slot: "status", node: editor.UiNode(
            id: "proof", kind: editor.NodeKind::Button, text: state.json,
            action: Some(editor.Action(name: "mark")),
        )),
    ])
}
"#;

    fn start(name: &str) -> (Controller, std::path::PathBuf) {
        let root = test_dir(name);
        let path = root.join("proof.mr");
        std::fs::write(&path, SOURCE).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.open_text(&root.join("paper.md"), "A short note", LanguageId::Markdown);
        c.plugins.load_from_file("proof", &path).unwrap();
        assert!(!c.plugins.plugin("proof").unwrap().is_runnable());
        assert!(c.palette_rows("Mark paragraph").is_empty());
        c.poll_extensions();
        assert!(c.surface_items().is_empty());
        c.plugins.approve_plugin("proof").unwrap();
        c.poll_extensions();
        (c, path)
    }

    fn label(c: &Controller) -> &str {
        &c.surface_items()
            .iter()
            .find(|i| i.node.id == "proof")
            .unwrap()
            .node
            .text
    }
    fn text(c: &Controller) -> String {
        c.ws.active_document().unwrap().text().to_string()
    }

    #[test]
    fn published_diagnostics_update_live_views_without_firing_edit_hooks() {
        let (mut c, path) = start("live-diagnostics");
        let source = SOURCE.replace("pub pure fn view(", "pub fn view(").replace(
            "text: state.json,",
            "text: state.json + editor.diagnostics_json(),",
        );
        std::fs::write(&path, source).unwrap();
        c.plugins.reload_plugin("proof").unwrap();
        c.plugins.approve_plugin("proof").unwrap();
        c.poll_extensions();
        let before = c.plugins.plugin("proof").unwrap().run_count;
        assert_eq!(label(&c), "enter[]");
        let item = zeile_services::LspDiagnosticItem {
            path: path.display().to_string(),
            line: 0,
            col: 0,
            end_line: 0,
            end_col: 1,
            severity: "error".into(),
            message: "broken".into(),
            source: "test".into(),
        };
        c.set_diagnostics(path, vec![item]);
        c.poll_extensions();
        assert_eq!(c.plugins.plugin("proof").unwrap().run_count, before + 1);
        let shown = label(&c);
        assert!(
            shown.starts_with("enter[{") && shown.contains("broken"),
            "{shown}"
        );
        c.poll_extensions();
        assert_eq!(c.plugins.plugin("proof").unwrap().run_count, before + 1);
    }

    #[test]
    fn user_commands_modes_and_hooks_follow_the_current_buffer() {
        let (mut c, path) = start("extensions-editor");
        assert_eq!(label(&c), "enter");
        assert_eq!(text(&c), "A short note", "hook writes must be refused");
        let count = c.plugins.plugin("proof").unwrap().run_count;
        for _ in 0..5 {
            c.poll_extensions();
        }
        assert_eq!(count, c.plugins.plugin("proof").unwrap().run_count);
        let (_, cmd) = c
            .palette_rows("Mark paragraph")
            .into_iter()
            .find(|(_, cmd)| cmd.name() == "plugin_command:proof:mark")
            .unwrap();
        c.run_command(cmd);
        assert_eq!(text(&c), "!A short note");
        c.run_command(CommandId::Undo);
        assert_eq!(text(&c), "A short note");
        c.poll_extensions();
        c.goto(0, 4);
        c.poll_extensions();
        assert_eq!(label(&c), "selection");
        c.run_command(CommandId::Save);
        c.poll_extensions();
        assert_eq!(label(&c), "save");
        assert_eq!(text(&c), "A short note");
        c.run_command(CommandId::PluginMode("proof".into()));
        assert!(c.handle_key(KeyInput::char('m')));
        assert_eq!(text(&c), "!A short note");
        assert!(c.handle_key(KeyInput::new(LogicalKey::Escape)));
        assert!(c.current_layer().is_none());
        c.command(UiCommand::InspectPlugin {
            plugin: "proof".into(),
            node: "proof".into(),
        });
        assert_eq!(c.ws.active_document().unwrap().path(), Some(path.as_path()));
        assert_eq!(
            c.cursor_line(c.ws.active_buffer_id()),
            SOURCE
                .lines()
                .position(|l| l.contains("id: \"proof\""))
                .unwrap()
        );
        drop(c);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn config_keybindings_and_removal_follow_the_installed_plugin() {
        let root = test_dir("extension-config");
        let path = root.join("config.mr");
        std::fs::write(root.join("proof.mr"), SOURCE).unwrap();
        std::fs::write(
            &path,
            r#"import editor
pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(plugins: ["proof"],keybindings: [
        "space i b": "open_plugin_panel:proof",
        "space i k": "plugin_mode:proof",
        "space i x": "plugin_command:proof:mark",
    ])
}
"#,
        )
        .unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(path.clone()),
            plugin_dir: Some(root.clone()),
            ..ControllerOptions::isolated(&root)
        });
        c.plugins.approve_plugin("proof").unwrap();
        c.prompt = None;
        c.open_scratch("paper.md", "Draft", LanguageId::Markdown);
        c.poll_extensions();
        for ch in " ix ik".chars() {
            c.handle_key(KeyInput::char(ch));
        }
        assert_eq!(text(&c), "!Draft");
        assert!(c.current_layer().is_some());
        assert_eq!(label(&c), "marked");
        std::fs::write(&path, "import editor\npub pure fn config() -> editor.EditorConfig { editor.EditorConfig() }\n").unwrap();
        c.reload_config();
        assert!(c.plugins.plugin("proof").is_none());
        assert!(c.surface_items().is_empty());
        assert!(c.current_layer().is_none());
        drop(c);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reload_publishes_only_the_approved_generation_and_unload_clears_surfaces() {
        let (mut c, path) = start("extensions-reload");
        c.toggle_plugin_mode("proof");
        let new = SOURCE.replace("Mark paragraph", "Mark sentence");
        std::fs::write(
            &path,
            new.replace(
                "let wrote =",
                "let _ = editor.git_stage(\"file\")\n            let wrote =",
            ),
        )
        .unwrap();
        c.plugins.reload_plugin("proof").unwrap();
        assert!(c.plugins.pending_approval("proof").is_some());
        assert!(c.palette_rows("Mark sentence").is_empty());
        assert!(c.current_layer().is_some());
        c.plugins.deny_pending("proof").unwrap();
        std::fs::write(&path, new).unwrap();
        c.plugins.reload_plugin("proof").unwrap();
        c.poll_extensions();
        assert_eq!(c.palette_rows("Mark sentence").len(), 1);
        assert!(c.current_layer().is_none());
        c.plugins.unload("proof");
        c.poll_extensions();
        assert!(c.surface_items().is_empty());
        assert!(c.palette_rows("Mark sentence").is_empty());
        drop(c);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[cfg(test)]
mod layer_tests {
    use super::*;
    use crate::{controller::ControllerOptions, test_dir};
    use zeile_ui_rune::EditorHost;

    // Records every action it gets as "name:text_arg:int_arg". `mark` edits the buffer and
    // `crash` traps, so a failing typing handler can be observed.
    const SEEK: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        mode: "Seek",
        mode_keys: ["g g": "top", "m": "mark", "ret": "enter", "A-x": "alt"],
        mode_typing: "typed",
        mode_exit: "bye",
    )
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope(json: "") }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            if a.name == "mark" {
                let _ = editor.propose_edit(editor.buffer_id(), 0, 0, "!")
            }
            if a.text_arg == "q" {
                let crash: List<Int> = []
                let _ = crash[1]
            }
            editor.StateEnvelope(json: a.name + ":" + a.text_arg + ":" + a.int_arg.to_string())
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
"#;

    fn start(name: &str, source: &str) -> (Controller, std::path::PathBuf) {
        let root = test_dir(name);
        let path = root.join("seek.mr");
        std::fs::write(&path, source).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.open_text(&root.join("notes.md"), "Some text", LanguageId::Markdown);
        c.plugins.load_from_file("seek", &path).unwrap();
        c.plugins.approve_plugin("seek").unwrap();
        c.poll_extensions();
        (c, root)
    }

    fn last(c: &Controller) -> String {
        c.plugins.plugin("seek").unwrap().state.json.clone()
    }

    fn text(c: &Controller) -> String {
        c.ws.active_document().unwrap().text().to_string()
    }

    fn status(c: &Controller) -> String {
        c.ws.status().map(|s| s.text.clone()).unwrap_or_default()
    }

    fn named(key: LogicalKey) -> KeyInput {
        KeyInput::new(key)
    }

    #[test]
    fn exclusive_typing_chords_named_keys_and_escape() {
        let (mut c, root) = start("layer-typing", SEEK);
        c.run_command(CommandId::PluginMode("seek".into()));
        assert!(c.current_layer().is_some());
        // Unbound printable keys go to the typing action and never reach the buffer.
        for ch in "xi d".chars() {
            assert!(c.handle_key(KeyInput::char(ch)));
        }
        assert_eq!(last(&c), "typed:d:0");
        assert_eq!(text(&c), "Some text");
        assert_eq!(c.ws.mode(), c.ws.resting_mode());
        // Unbound named keys arrive by their Helix name with int_arg 1.
        assert!(c.handle_key(named(LogicalKey::Tab)));
        assert_eq!(last(&c), "typed:tab:1");
        assert!(c.handle_key(named(LogicalKey::Enter)));
        assert_eq!(last(&c), "enter::0");
        let mut alt = KeyInput::char('x');
        alt.alt = true;
        assert!(c.handle_key(alt));
        assert_eq!(last(&c), "alt::0");
        // A chord waits for its second key.
        assert!(c.handle_key(KeyInput::char('g')));
        assert_eq!(last(&c), "alt::0");
        assert!(status(&c).contains("g …"), "{}", status(&c));
        assert!(c.handle_key(KeyInput::char('g')));
        assert_eq!(last(&c), "top::0");
        // A wrong second key ends the chord without typing or editing.
        c.handle_key(KeyInput::char('g'));
        assert!(c.handle_key(KeyInput::char('z')));
        assert_eq!(last(&c), "top::0");
        assert!(status(&c).contains("no binding for g z"));
        // Escape first cancels a pending chord, then leaves and runs the exit action.
        c.handle_key(KeyInput::char('g'));
        assert!(c.handle_key(named(LogicalKey::Escape)));
        assert!(c.current_layer().is_some());
        assert_eq!(last(&c), "top::0");
        assert!(c.handle_key(KeyInput::char('m')));
        assert_eq!(text(&c), "!Some text");
        assert!(c.handle_key(named(LogicalKey::Escape)));
        assert!(c.current_layer().is_none());
        assert_eq!(last(&c), "bye:escape:0");
        // Toggling off also runs it; the next key belongs to the editor again.
        c.toggle_plugin_mode("seek");
        c.toggle_plugin_mode("seek");
        assert_eq!(last(&c), "bye:toggle:0");
        c.handle_key(KeyInput::char('x'));
        assert_eq!(last(&c), "bye:toggle:0");
        drop(c);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reserved_keys_dialogs_and_failures_stay_with_the_editor() {
        let (mut c, root) = start("layer-reserved", SEEK);
        c.toggle_plugin_mode("seek");
        // Ctrl and Super chords, `:` and function keys are never captured.
        let mut ctrl = KeyInput::char('p');
        ctrl.ctrl = true;
        assert!(!c.plugin_mode_key(ctrl));
        let mut sup = KeyInput::char('s');
        sup.super_key = true;
        assert!(!c.plugin_mode_key(sup));
        assert!(!c.plugin_mode_key(KeyInput::char(':')));
        assert!(!c.plugin_mode_key(named(LogicalKey::F(2))));
        assert_eq!(last(&c), "");
        // A Ctrl key also drops a half-typed chord.
        c.handle_key(KeyInput::char('g'));
        assert!(!c.plugin_mode_key(ctrl));
        c.handle_key(KeyInput::char('x'));
        assert_eq!(last(&c), "typed:x:0");
        // An open dialog gets its keys first; the layer never sees them.
        c.run_command(CommandId::OpenCommandPalette);
        assert!(c.overlay.is_some());
        c.handle_key(KeyInput::char('w'));
        assert_eq!(last(&c), "typed:x:0");
        c.handle_key(named(LogicalKey::Escape));
        assert!(c.overlay.is_none());
        assert!(c.current_layer().is_some());
        // A typing handler that fails gives the keyboard back.
        c.handle_key(KeyInput::char('q'));
        assert!(c.current_layer().is_none());
        assert!(status(&c).starts_with("Left Seek mode"), "{}", status(&c));
        drop(c);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reserved_or_ambiguous_bindings_refuse_to_start() {
        for (dir, keys) in [
            ("layer-ctrl", r#"["C-s": "top"]"#),
            ("layer-escape", r#"["esc": "top"]"#),
            ("layer-prefix", r#"["g": "top", "g g": "mark"]"#),
            ("layer-long", r#"["a b c d e": "top"]"#),
        ] {
            let source = SEEK.replace(
                r#"["g g": "top", "m": "mark", "ret": "enter", "A-x": "alt"]"#,
                keys,
            );
            let (mut c, root) = start(dir, &source);
            c.toggle_plugin_mode("seek");
            assert!(c.current_layer().is_none(), "{keys}");
            assert!(status(&c).starts_with("seek: "), "{keys}: {}", status(&c));
            drop(c);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[cfg(test)]
mod signal_tests {
    use crate::{
        controller::{Controller, ControllerOptions},
        test_dir,
    };
    use zeile_core::LanguageId;

    // The sender needs the user-approved SignalPlugins capability. It also subscribes to
    // the topic it emits, which must never echo back to it.
    const SENDER: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["ping": "Ping listeners"], signals: ["demo.ping": "on_ping"])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            if a.name == "ping" {
                let sent = editor.emit_signal("demo.ping", "41")
                let silent = editor.emit_signal("demo.unheard", "99")
                editor.StateEnvelope(json: if sent && silent { "sent" } else { "refused" })
            } else if a.name == "on_ping" {
                editor.StateEnvelope(json: "echoed")
            } else { state }
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: "sender")
}
"#;

    // The receiver consents to one topic. During delivery it tries to escalate: edit the
    // buffer and chain a signal of its own. Both must be refused.
    const RECEIVER: &str = r#"
import editor
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(signals: ["demo.ping": "on_ping"])
}
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    match ev {
        editor.Event::Action(a) => {
            if a.name == "on_ping" {
                let edited = editor.propose_edit(editor.buffer_id(), 0, 0, "!")
                let chained = editor.emit_signal("demo.ping", "42")
                if edited || chained { editor.StateEnvelope(json: "escalated") }
                else { editor.StateEnvelope(json: a.text_arg) }
            } else { state }
        },
        _ => state,
    }
}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    editor.PluginView(title: state.json)
}
"#;

    #[test]
    fn signals_deliver_read_only_to_subscribers_without_echo_or_recursion() {
        let root = test_dir("plugin-signals");
        std::fs::write(root.join("sender.mr"), SENDER).unwrap();
        std::fs::write(root.join("recv.mr"), RECEIVER).unwrap();
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.open_scratch("note.md", "A note", LanguageId::Markdown);
        c.plugins
            .load_from_file("sender", &root.join("sender.mr"))
            .unwrap();
        c.plugins
            .load_from_file("recv", &root.join("recv.mr"))
            .unwrap();
        c.plugins.approve_plugin("sender").unwrap();
        c.plugins.approve_plugin("recv").unwrap();

        // Before any emit, the receiver has only its initial state.
        assert_eq!(c.plugins.plugin("recv").unwrap().state.json, "{}");

        c.run_plugin_command("sender", "ping");
        // The sender's run queued both signals; the unheard topic simply had no receiver.
        assert_eq!(c.plugins.plugin("sender").unwrap().state.json, "sent");
        // Delivery carried the payload as data; the receiver could neither edit the
        // buffer nor chain another signal, and the sender got no echo of its own topic.
        assert_eq!(c.plugins.plugin("recv").unwrap().state.json, "41");
        assert_eq!(c.ws.active_document().unwrap().text().to_string(), "A note");

        drop(c);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod board_tests {
    use crate::{
        controller::{Controller, ControllerOptions},
        test_dir,
    };
    use zeile_core::{CommandId, KeyInput, LogicalKey};
    use zeile_protocol::PanelLayout;
    use zeile_ui_rune::EditorHost;
    #[test]
    fn board_edits_the_markdown_source_and_undo_restores_it() {
        let root = test_dir("board-markdown");
        let mut c = Controller::new(ControllerOptions::isolated(&root));
        c.apply_scene("board");
        let panel = c.sidebar().first().expect("board is visible");
        assert_eq!(panel.document.panel_layout(), PanelLayout::Canvas);
        assert!(
            panel
                .document
                .nodes
                .iter()
                .any(|n| n.text.contains("Record the walkthrough")),
            "{:?}",
            panel.document.nodes
        );
        assert!(c.surface_items().iter().any(|i| i.slot == "gutter"));
        let note = c.ws.active_document().unwrap().text().to_string();
        c.handle_key(KeyInput::char('i'));
        c.handle_key(KeyInput::char('!'));
        c.ime_commit("hidden");
        assert_eq!(c.ws.active_document().unwrap().text().to_string(), note);
        c.handle_key(KeyInput::new(LogicalKey::Escape));
        assert!(c.sidebar().is_empty());
        let before = c.ws.active_document().unwrap().text().to_string();
        c.run_command(CommandId::PluginMode("task_board".into()));
        c.handle_key(KeyInput::char('x'));
        assert_eq!(
            c.ws.active_document().unwrap().text().to_string(),
            before.replacen("- [ ]", "- [x]", 1)
        );
        c.run_command(CommandId::Undo);
        assert_eq!(c.ws.active_document().unwrap().text().to_string(), before);
        drop(c);
        std::fs::remove_dir_all(root).unwrap();
    }
}
