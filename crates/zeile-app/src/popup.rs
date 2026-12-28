//! Popups a plugin draws in place of the built-in ones.
//!
//! `replacements: ["completion": "my_list"]` in `config.mr`, or a live module put at
//! `replace:completion`, hands the rows of a popup to the plugin's pure `popup` export. This
//! runs while a frame is built, so every answer is kept until the rows or the plugin change,
//! and whatever goes wrong shows the built-in popup in the same frame. A plugin that keeps
//! failing is left out until it changes.

use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use zeile_plugin_host::supervisor::PluginVersion;
use zeile_plugin_host::{LoadedPlugin, PopupRunner};
use zeile_protocol::{POPUP_SURFACES, PopupData, UiDocument};

use crate::controller::Controller;

/// Answers kept per popup. Four notices can be up at once, and going back a row is common.
const KEPT: usize = 8;
/// This many failures within [`FAULT_WINDOW`] turn a plugin's popup off.
const MAX_FAULTS: usize = 3;
const FAULT_WINDOW: Duration = Duration::from_secs(5);

/// One popup and the plugin version that draws it.
struct Slot {
    plugin: String,
    version: PluginVersion,
    /// `None` when the plugin has no `popup` export, or its popup was turned off.
    runner: Option<PopupRunner>,
    /// The latest answer first. `None` is one that failed.
    kept: VecDeque<(PopupData, Option<Rc<UiDocument>>)>,
    faults: VecDeque<Instant>,
}

/// Every popup a plugin draws in this window.
#[derive(Default)]
pub(crate) struct Popups {
    slots: BTreeMap<String, Slot>,
    /// What to tell the person, as title and detail. Drawing a frame cannot say it.
    notices: Vec<(String, String)>,
    /// Runs so far.
    #[cfg(test)]
    pub(crate) runs: usize,
}

impl Popups {
    /// Whether `plugin` was found unable to draw `surface`.
    fn is_out(&self, surface: &str, plugin: &LoadedPlugin) -> bool {
        self.slots
            .get(surface)
            .is_some_and(|slot| slot.is_of(plugin) && slot.runner.is_none())
    }

    fn draw(
        &mut self,
        plugin: &LoadedPlugin,
        data: &PopupData,
        now: Instant,
    ) -> Option<Rc<UiDocument>> {
        let name = data.surface.replace('_', " ");
        if !self
            .slots
            .get(&data.surface)
            .is_some_and(|s| s.is_of(plugin))
        {
            let runner = PopupRunner::new(plugin, &data.surface).map_err(|why| {
                let title = format!("{} cannot draw the {name}", plugin.name);
                self.notices.push((title, why));
            });
            let slot = Slot::new(plugin, runner.ok());
            self.slots.insert(data.surface.clone(), slot);
        }
        let slot = self.slots.get_mut(&data.surface)?;
        if let Some(at) = slot.kept.iter().position(|(seen, _)| seen == data) {
            let found = slot.kept.remove(at)?;
            let answer = found.1.clone();
            slot.kept.push_front(found);
            return answer;
        }
        #[cfg(test)]
        {
            self.runs += 1;
        }
        let answer = match slot.runner.as_mut()?.draw(plugin, data) {
            Ok(document) => Some(Rc::new(document)),
            Err(why) => {
                if slot.failed(now) {
                    slot.runner = None;
                    self.notices.push((
                        format!("{} no longer draws the {name}", plugin.name),
                        format!("It failed {MAX_FAULTS} times: {}", why.trim()),
                    ));
                }
                None
            }
        };
        slot.kept.truncate(KEPT - 1);
        slot.kept.push_front((data.clone(), answer.clone()));
        answer
    }
}

impl Slot {
    fn new(plugin: &LoadedPlugin, runner: Option<PopupRunner>) -> Self {
        Self {
            plugin: plugin.name.clone(),
            version: plugin.version(),
            runner,
            kept: VecDeque::new(),
            faults: VecDeque::new(),
        }
    }

    fn is_of(&self, plugin: &LoadedPlugin) -> bool {
        self.version == plugin.version() && self.plugin == plugin.name
    }

    /// Counts a failure. True when it was one too many.
    fn failed(&mut self, now: Instant) -> bool {
        self.faults.push_back(now);
        self.faults
            .retain(|then| now.saturating_duration_since(*then) <= FAULT_WINDOW);
        self.faults.len() >= MAX_FAULTS
    }
}

impl Controller {
    /// The plugin that draws popup `surface` now: the live module put there last, else the
    /// configured one. Nobody does while a question of the editor is up, so that nothing can
    /// pose as part of it.
    fn popup_plugin(&self, surface: &str) -> Option<&LoadedPlugin> {
        if self.suspended()
            || self.prompt.is_some()
            || self.quit_confirm.is_some()
            || self.asks_to_connect()
        {
            return None;
        }
        if !POPUP_SURFACES.contains(&surface) {
            return None;
        }
        let name = self.placed_at(surface).or_else(|| {
            let configured = self.config.config().replacements.get(surface)?;
            (!self.plugins.rests(configured)).then_some(configured)
        })?;
        self.plugins
            .plugin(name)
            .filter(|p| p.is_runnable() && !self.live_held(name))
    }

    /// See [`zeile_ui_rune::EditorHost::draws_popup`].
    pub(crate) fn popup_is_drawn(&self, surface: &str) -> bool {
        self.popup_plugin(surface)
            .is_some_and(|plugin| !self.popups.borrow().is_out(surface, plugin))
    }

    /// See [`zeile_ui_rune::EditorHost::draw_popup`].
    pub(crate) fn popup_document(&self, data: &PopupData) -> Option<Rc<UiDocument>> {
        let plugin = self.popup_plugin(&data.surface)?;
        let mut popups = self.popups.borrow_mut();
        let before = popups.notices.len();
        let answer = popups.draw(plugin, data, Instant::now());
        if popups.notices.len() > before
            && let Some(wake) = self.waker.lock().ok().and_then(|w| w.clone())
        {
            wake();
        }
        answer
    }

    /// Says what went wrong while popups were drawn.
    pub(crate) fn poll_popups(&mut self) {
        for (title, detail) in std::mem::take(&mut self.popups.get_mut().notices) {
            self.toast("warning", title, &detail);
        }
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::KeyInput;
    use zeile_protocol::PopupItem;
    use zeile_ui_rune::{EditorHost, LaunchSpec, UiCommand, UiState};

    use super::*;
    use crate::controller::ControllerOptions;
    use crate::overlay::OverlayState;

    const CALM: &str = include_str!("../../../examples/calm_popups/src/calm_popups.mr");

    /// A plugin whose `popup` is `body`.
    fn plugin(body: &str) -> String {
        format!(
            "import editor\n\
             pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}\n\
             pub pure fn update(s: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ s }}\n\
             pub pure fn view(s: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView(title: \"P\") }}\n\
             {body}\n"
        )
    }

    fn popup(body: &str) -> String {
        plugin(&format!(
            "pub pure fn popup(data: editor.PopupData) -> editor.UiDocument {{\n{body}\n}}"
        ))
    }

    /// One button that chooses `index`.
    fn button(index: &str) -> String {
        popup(&format!(
            "editor.panel(\"sidebar\", [editor.button(\"b\", \"mine\", editor.popup_pick({index}))])"
        ))
    }

    /// A window whose config hands `surfaces` to the plugin `mine`.
    fn window(name: &str, surfaces: &[&str], source: &str) -> Controller {
        let dir = crate::test_dir(name);
        let config = dir.join("config.mr");
        let replaced: Vec<_> = surfaces
            .iter()
            .map(|s| format!("\"{s}\": \"mine\""))
            .collect();
        let source_of_config = format!(
            "import editor\n\npub pure fn config() -> editor.EditorConfig {{\n    \
             editor.EditorConfig(replacements: [{}])\n}}\n",
            replaced.join(", ")
        );
        std::fs::write(&config, source_of_config).unwrap();
        let mut c = Controller::new(ControllerOptions {
            config_path: Some(config),
            ..ControllerOptions::isolated(&dir)
        });
        assert_eq!(c.config.last_error(), None);
        load(&mut c, source).unwrap();
        c
    }

    fn load(c: &mut Controller, source: &str) -> Result<(), String> {
        let path = c.root.join("mine.mr");
        std::fs::write(&path, source).unwrap();
        c.plugins
            .load_from_file("mine", &path)
            .map_err(|e| e.to_string())?;
        if !c
            .plugins
            .plugin("mine")
            .is_some_and(LoadedPlugin::is_runnable)
        {
            c.plugins
                .approve_plugin("mine")
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn data(surface: &str, label: &str) -> PopupData {
        PopupData {
            surface: surface.into(),
            items: vec![PopupItem {
                label: label.into(),
                ..PopupItem::default()
            }],
            total: 1,
            ..PopupData::default()
        }
    }

    fn runs(c: &Controller) -> usize {
        c.popups.borrow().runs
    }

    fn warnings(c: &mut Controller) -> Vec<String> {
        c.poll_popups();
        let warnings = c.toasts().iter().filter(|t| t.severity == "warning");
        warnings
            .map(|t| format!("{}: {}", t.title, t.detail))
            .collect()
    }

    #[test]
    fn the_pause_key_brings_back_the_popups_of_the_editor() {
        let mut c = window("popup-paused", &["completion"], &button("0"));
        assert!(c.draws_popup("completion"));
        c.command(UiCommand::PauseOverrides);
        assert!(!c.draws_popup("completion"));
        assert!(c.draw_popup(&data("completion", "a")).is_none());
        c.command(UiCommand::PauseOverrides);
        assert!(c.draws_popup("completion"));
    }

    #[test]
    fn an_answer_is_kept_until_the_rows_or_the_plugin_change() {
        let mut c = window("popup-kept", &["completion"], &button("0"));
        assert!(c.draws_popup("completion") && !c.draws_popup("hover"));
        let first = c.draw_popup(&data("completion", "a")).unwrap();
        assert!(Rc::ptr_eq(
            &first,
            &c.draw_popup(&data("completion", "a")).unwrap()
        ));
        assert_eq!(runs(&c), 1);
        c.draw_popup(&data("completion", "b")).unwrap();
        c.draw_popup(&data("completion", "a")).unwrap();
        assert_eq!(runs(&c), 2, "going back a row runs nothing");
        load(&mut c, &button("0").replace("mine", "newer")).unwrap();
        let drawn = c.draw_popup(&data("completion", "a")).unwrap();
        assert_eq!((drawn.nodes[0].text.as_str(), runs(&c)), ("newer", 3));
    }

    #[test]
    fn what_goes_wrong_draws_the_native_popup_and_three_times_is_enough() {
        let endless = popup("let mut n = 0\nwhile true { n = n + 1 }\neditor.UiDocument()");
        let field = popup(
            "editor.list_panel(\"sidebar\", [editor.UiNode(id: \"f\", kind: editor.NodeKind::TextInput)])",
        );
        let command = popup(
            "editor.panel(\"sidebar\", [editor.button(\"b\", \"x\", editor.Action(name: \"quit\"))])",
        );
        for (name, source, why) in [
            ("endless", endless, "fuel"),
            (
                "trap",
                popup(
                    "editor.list_panel(\"sidebar\", [[editor.UiNode(id: \"x\", kind: editor.NodeKind::Text)][7]])",
                ),
                "index",
            ),
            ("beyond", button("1"), "pick"),
            ("field", field, "TextInput"),
            ("command", command, "pick"),
        ] {
            let mut c = window(&format!("popup-{name}"), &["completion"], &source);
            for (n, label) in ["a", "b", "c"].into_iter().enumerate() {
                assert!(c.draws_popup("completion"), "{name} gets chance {n}");
                assert_eq!(c.draw_popup(&data("completion", label)), None, "{name}");
                // A second look at the same rows is not a second failure.
                assert_eq!(c.draw_popup(&data("completion", label)), None);
            }
            assert!(!c.draws_popup("completion"), "{name} is out");
            let said = warnings(&mut c);
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains(why), "{name}: {said:?}");
            assert_eq!(runs(&c), 3);
            // A new version starts afresh.
            load(&mut c, &button("0")).unwrap();
            assert!(c.draw_popup(&data("completion", "a")).is_some(), "{name}");
        }
    }

    #[test]
    fn failures_far_apart_do_not_turn_a_popup_off() {
        let c = window("popup-apart", &["completion"], &button("1"));
        let plugin = c.plugins.plugin("mine").unwrap();
        let mut popups = Popups::default();
        let start = Instant::now();
        for (n, label) in ["a", "b", "c", "d"].into_iter().enumerate() {
            let now = start + Duration::from_secs(3 * n as u64);
            assert_eq!(popups.draw(plugin, &data("completion", label), now), None);
        }
        assert!(!popups.is_out("completion", plugin) && popups.notices.is_empty());
    }

    #[test]
    fn a_plugin_that_cannot_draw_is_named_with_the_reason() {
        let mut c = window("popup-missing", &["completion"], &plugin(""));
        assert_eq!(c.draw_popup(&data("completion", "a")), None);
        assert!(!c.draws_popup("completion"));
        let said = warnings(&mut c);
        assert!(
            said.len() == 1 && said[0].contains("export `pub pure fn popup"),
            "{said:?}"
        );

        let impure = plugin(
            "pub fn popup(data: editor.PopupData) -> editor.UiDocument uses [editor.line_count] {\n\
             editor.list_panel(\"sidebar\", [editor.UiNode(id: \"n\", kind: editor.NodeKind::Text, \
             text: editor.line_count().to_string())])\n}",
        );
        load(&mut c, &impure).unwrap();
        assert_eq!(c.draw_popup(&data("completion", "a")), None);
        assert!(!c.draws_popup("completion"));
        let said = warnings(&mut c);
        assert!(
            said.iter()
                .any(|s| s.contains("has to be pure") && s.contains("line_count")),
            "{said:?}"
        );
    }

    #[test]
    fn an_older_plugin_with_a_helper_named_popup_still_loads() {
        let helper = plugin("pub fn popup() -> Int { editor.buffer_id() }");
        let mut c = window("popup-legacy", &["hover"], &helper);
        assert!(c.plugins.plugin("mine").unwrap().is_runnable());
        assert!(!c.draws_popup("completion") && warnings(&mut c).is_empty());
    }

    #[test]
    fn a_question_of_the_editor_makes_every_popup_native() {
        let mut c = window("popup-asked", &["completion", "toasts"], &button("0"));
        assert!(c.draws_popup("toasts"));
        c.quit_confirm = Some(zeile_ui_rune::QuitConfirm::default());
        assert!(!c.draws_popup("toasts"));
        assert_eq!(c.draw_popup(&data("completion", "a")), None);
        assert_eq!(runs(&c), 0);
    }

    fn completing(c: &mut Controller, rows: usize) {
        let items = (0..rows).map(|i| zeile_services::LspCompletionItem {
            label: format!("item_{i}"),
            detail: Some(format!("detail {i}")),
            kind: "Function".into(),
            insert_text: format!("item_{i}"),
            text_edit: None,
            additional_text_edits: Vec::new(),
        });
        let buffer = c.ws.active_buffer_id();
        let revision = c.ws.active_document().unwrap().revision();
        c.set_overlay(OverlayState::completion(items.collect(), buffer, revision));
    }

    fn on_screen(c: Controller) -> rune::Runtime<UiState> {
        let mut rt = zeile_ui_rune::build_app(Box::new(c), LaunchSpec::default())
            .headless_runtime((1200.0, 800.0), rune::Env::new(true, 1.0));
        frames(&mut rt, 20);
        rt
    }

    fn frames(rt: &mut rune::Runtime<UiState>, count: usize) {
        for _ in 0..count {
            rt.frame(1.0 / 60.0);
        }
    }

    fn host(rt: &mut rune::Runtime<UiState>) -> &mut Controller {
        rt.state.host_as_mut::<Controller>().unwrap()
    }

    fn press(rt: &mut rune::Runtime<UiState>, key: rune::Key) {
        rt.key(rune::KeyEvent {
            key,
            mods: rune::Mods::default(),
        });
    }

    fn texts(rt: &rune::Runtime<UiState>) -> Vec<String> {
        rt.elements().into_iter().filter_map(|e| e.text).collect()
    }

    #[test]
    fn the_example_draws_the_list_and_idle_frames_run_nothing() {
        let mut c = window("popup-idle", &["completion"], CALM);
        completing(&mut c, 40);
        let mut rt = on_screen(c);
        assert!(
            texts(&rt).iter().any(|t| t == "1 of 40"),
            "{:?}",
            texts(&rt)
        );
        assert_eq!(runs(host(&mut rt)), 1);
        // Two seconds, so the caret blinks and the polls come by.
        frames(&mut rt, 120);
        assert_eq!(runs(host(&mut rt)), 1);
        press(&mut rt, rune::Key::Down);
        frames(&mut rt, 20);
        assert!(texts(&rt).iter().any(|t| t == "2 of 40"));
        assert_eq!(runs(host(&mut rt)), 2);
    }

    #[test]
    fn the_example_draws_the_key_hints() {
        let c = window("popup-hints", &["which_key"], CALM);
        let mut rt = on_screen(c);
        press(&mut rt, rune::Key::Text(" ".into()));
        frames(&mut rt, 120);
        let drawn = rt.elements().into_iter();
        let keys = drawn.filter(|e| {
            let key = e.key.as_deref().unwrap_or_default();
            key.starts_with("@popup:0:which_key:key.")
        });
        assert!(keys.count() > 5);
        assert_eq!(runs(host(&mut rt)), 1);
    }

    #[test]
    fn a_palette_a_plugin_draws_runs_the_command_that_was_clicked() {
        let mut c = window(
            "popup-palette",
            &["command_palette"],
            &popup(
                "let mut rows: List<editor.UiNode> = []\n\
             for i in 0..data.items.len() {\n\
             rows.push(editor.UiNode(id: \"r\" + i.to_string(), kind: editor.NodeKind::ListItem, \
             text: \"other name\", action: Some(editor.popup_pick(i))))\n}\n\
             editor.list_panel(\"sidebar\", rows)",
            ),
        );
        c.command(UiCommand::RunCommand(
            zeile_core::CommandId::OpenCommandPalette,
        ));
        for c_ in "zen".chars() {
            c.handle_key(KeyInput::char(c_));
        }
        let mut rt = on_screen(c);
        let shown = texts(&rt);
        assert!(shown.iter().any(|t| t == "other name"), "{shown:?}");
        // The plugin cannot hide what Enter runs.
        assert!(
            shown.iter().any(|t| t.to_lowercase().contains("zen mode")),
            "{shown:?}"
        );
        assert!(!host(&mut rt).zen_mode);
        let row = "@popup:0:command_palette:r0";
        // Its real name was there to read, but nobody has clicked on it yet.
        std::thread::sleep(std::time::Duration::from_millis(550));
        rt.click(row);
        frames(&mut rt, 5);
        assert!(!host(&mut rt).zen_mode, "the first click runs nothing");
        std::thread::sleep(std::time::Duration::from_millis(550));
        rt.click(row);
        frames(&mut rt, 5);
        assert!(host(&mut rt).zen_mode, "the first row is the zen command");
    }
}
