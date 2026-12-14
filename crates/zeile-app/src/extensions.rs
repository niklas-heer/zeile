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

use std::collections::{BTreeMap, VecDeque};

use zeile_core::{
    BufferId, CommandId, KeyInput, LanguageId, LogicalKey, Mode, PaneId, Revision, SelectionSet,
    Severity,
};
use zeile_protocol::{Action, Extensions, UiNode};
use zeile_ui_rune::SurfaceItem;

use crate::controller::Controller;

/// Most plugins one signal is delivered to, in plugin-name order.
const MAX_SIGNAL_RECEIVERS: usize = 8;
/// Most signals one dispatch chain may leave queued for delivery; later ones are dropped
/// with a status warning.
const MAX_PENDING_SIGNALS: usize = 16;

/// One committed `editor.emit_signal` write, waiting for delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginSignal {
    pub(crate) from: String,
    pub(crate) topic: String,
    pub(crate) payload_json: String,
}

#[derive(Default)]
pub(crate) struct ExtensionState {
    pub(crate) compute: Option<crate::plugins::compute::Worker>,
    filter: Option<filters::InputFilter>,
    pub(crate) items: Vec<SurfaceItem>,
    pub(crate) projected: Option<BufferId>,
    pub(crate) tools: crate::projections::ToolProjection,
    last: Option<EditorInput>,
    inputs_rev: u64,
    // Captures module swaps and manual actions even if they did not edit a file.
    rendered: BTreeMap<String, (u64, u64)>,
    layer: Option<KeyLayer>,
    /// Signals committed runs emitted, delivered after their dispatch chain finished.
    pending_signals: VecDeque<PluginSignal>,
}

struct KeyLayer {
    owner: String,
    generation: u64,
    buffer: BufferId,
    name: String,
    keys: Vec<(KeyInput, String)>,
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
                    CommandId::OpenPluginPanel(name.clone()),
                    format!("{name} · Open panel"),
                ));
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
            self.exit_plugin_mode();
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
        let mut keys = Vec::new();
        for (binding, action) in &spec.mode_keys {
            let Ok(key) = KeyInput::parse(binding) else {
                self.status(
                    Severity::Error,
                    format!("Invalid {plugin} mode key: {binding}"),
                );
                return;
            };
            let key = key.normalized();
            if key.key == LogicalKey::Escape || keys.iter().any(|(k, _)| *k == key) {
                self.status(
                    Severity::Error,
                    format!("Reserved or duplicate mode key: {binding}"),
                );
                return;
            }
            keys.push((key, action.clone()));
        }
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
        });
        self.ws.keymap_mut().reset_pending();
        self.status(Severity::Info, format!("{name} mode · Esc to leave"));
        self.publish_surfaces();
    }

    fn exit_plugin_mode(&mut self) {
        self.extensions.layer = None;
        self.ws.keymap_mut().reset_pending();
        self.publish_surfaces();
        self.status(Severity::Info, "Left plugin mode");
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

    pub(crate) fn plugin_mode_key(&mut self, key: KeyInput) -> bool {
        let Some(layer) = self.current_layer() else {
            return false;
        };
        if self.ws.mode() != self.ws.resting_mode() || self.ws.keymap().is_pending() {
            return false;
        }
        if key.key == LogicalKey::Escape {
            self.exit_plugin_mode();
            return true;
        }
        let Some((_, action)) = layer.keys.iter().find(|(k, _)| *k == key.normalized()) else {
            return false;
        };
        self.send_extension_action(&layer.owner.clone(), &action.clone());
        true
    }

    /// Show the exact source behind an installed UI. Embedded sources open in
    /// editable scratch buffers, so exploring one cannot modify the installation.
    pub(crate) fn inspect_plugin_source(&mut self, name: &str, node: &str) {
        let Some(plugin) = self.plugins.plugin(name).filter(|p| p.is_runnable()) else {
            self.status(Severity::Error, format!("No active plugin {name}"));
            return;
        };
        let path = plugin.source_path.clone();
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
        let changed =
            current != self.extensions.last || self.extensions.inputs_rev != self.inputs_rev;
        self.extensions.inputs_rev = self.inputs_rev;
        let mut names = Vec::new();
        let mut count = 0;
        for plugin in subscribers {
            count += 1;
            let previous = self.extensions.rendered.get(&plugin.name);
            if changed || previous != Some(&(plugin.generation, plugin.run_count)) {
                let fresh = previous.is_none_or(|(generation, _)| *generation != plugin.generation);
                names.push((plugin.name.clone(), fresh));
            }
        }
        if !changed && names.is_empty() && count == self.extensions.rendered.len() {
            return;
        }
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
        let mut snapshot = None;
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
                let mut local = None;
                // Per-plugin readers (directories, private storage) must never be shared.
                let shared = if self.reads_directories(&name)
                    || self.reads_storage(&name)
                    || self.reads_appearance(&name)
                {
                    &mut local
                } else {
                    &mut snapshot
                };
                for action in actions {
                    let snapshot = shared.get_or_insert_with(|| self.plugin_snapshot(&name));
                    let result = self.plugins.dispatch_hook(&name, action, snapshot);
                    if let Some(message) = result.error {
                        self.status(Severity::Error, format!("{name} hook: {message}"));
                        break;
                    }
                    dispatched = true;
                }
            }
            if (live && (fresh || changed))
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

    /// Queue a committed `editor.emit_signal` write for delivery. The queue is bounded;
    /// a full queue drops the signal and says so once per overflowing signal.
    pub(crate) fn queue_signal(&mut self, from: &str, topic: String, payload_json: String) {
        if self.extensions.pending_signals.len() >= MAX_PENDING_SIGNALS {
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
            let receivers: Vec<String> = self
                .plugins
                .active_plugins()
                .filter(|p| p.name != signal.from)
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
                    self.status(
                        Severity::Error,
                        format!("{name} signal {}: {message}", signal.topic),
                    );
                    continue;
                }
                self.refresh_plugin_now(&name);
            }
        }
    }

    fn publish_surfaces(&mut self) {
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
            }) || p.last_error.is_some()
                || p.view_dirty
            {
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
        let before = c.plugins.plugin("proof").unwrap().run_count;
        c.set_diagnostics(path, Vec::new());
        c.poll_extensions();
        assert_eq!(c.plugins.plugin("proof").unwrap().run_count, before + 1);
        assert_eq!(label(&c), "enter");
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
