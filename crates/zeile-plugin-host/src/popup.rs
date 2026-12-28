//! Drawing a popup with a plugin's pure `popup` export.
//!
//! A popup is drawn inside a frame, so the run is short and can do nothing else: the export
//! reaches no host call, gets the shown rows as data, and stops after [`POPUP_FUEL`] or
//! [`POPUP_TIME`]. Whoever calls [`PopupRunner::draw`] shows the built-in popup when it fails.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use morrow::{Limits, Program, RenderOptions, Session, Step, export_reaches};
use zeile_protocol::live::LivePlace;
use zeile_protocol::{
    CapabilityKind, CapabilitySummary, HostCodec, NodeKind, POPUP_EXPORT, POPUP_SURFACES,
    PopupData, UiDocument, capability_of, popup_reach, validate_popup,
};

use crate::prepare::Compiled;
use crate::runner::DeferAll;
use crate::supervisor::LoadedPlugin;

/// Fuel one popup may use.
pub const POPUP_FUEL: u64 = 30_000;
/// Time one popup may take. An unoptimized interpreter is many times slower, so there the
/// fuel is what counts.
pub const POPUP_TIME: Duration =
    Duration::from_millis(if cfg!(debug_assertions) { 100 } else { 1 });
/// Fuel between two looks at the clock.
const SLICE_FUEL: u64 = 2_000;
const LIMITS: Limits = Limits {
    fuel: POPUP_FUEL,
    memory_bytes: 2 * 1024 * 1024,
    call_depth: 32,
};

/// Whether a plugin exports `popup`. Fails when the export could do more than draw. That
/// only counts once it is to draw something: older plugins may have a helper of that name.
pub(crate) fn check_export(program: &Program) -> Result<bool, String> {
    let Some(reaches) = export_reaches(program, POPUP_EXPORT) else {
        return Ok(false);
    };
    if reaches.is_empty() {
        return Ok(true);
    }
    Err(format!(
        "`{POPUP_EXPORT}` has to be pure, because it runs while a frame is drawn. Remove its \
         calls to {}. Everything it may show is in `data`.",
        reaches.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

/// Checks that `program` can draw popup `surface`.
fn check_draws(program: &Program, surface: &str) -> Result<(), String> {
    if check_export(program)? {
        return Ok(());
    }
    Err(format!(
        "To draw the {}, export `pub pure fn {POPUP_EXPORT}(data: editor.PopupData) -> \
         editor.UiDocument`.",
        surface.replace('_', " ")
    ))
}

/// Makes what `compiled` reaches fit `place`: drawing where the person types needs their yes,
/// and that depends on the place alone. Fails when the module cannot draw a popup it is for.
pub(crate) fn declare(compiled: &mut Compiled, place: &LivePlace) -> Result<(), String> {
    let surface = match place {
        LivePlace::Replace(id) if POPUP_SURFACES.contains(&id.as_str()) => Some(id.as_str()),
        _ => None,
    };
    if let Some(surface) = surface {
        check_draws(&compiled.module.program, surface)?;
    }
    let own = &compiled.capabilities;
    let kept = own.externs.iter().chain(&own.unknown).filter(|name| {
        capability_of(name).is_none_or(|c| c.kind != CapabilityKind::ReplaceInputChrome)
    });
    let drawn = surface.and_then(popup_reach);
    compiled.capabilities = CapabilitySummary::from_reaches(kept.chain(&drawn));
    Ok(())
}

/// The `popup` export of one version of a plugin, ready to run.
pub struct PopupRunner(Session);

impl PopupRunner {
    /// Fails with the reason why `plugin` cannot draw popup `surface`.
    pub fn new(plugin: &LoadedPlugin, surface: &str) -> Result<Self, String> {
        let module = plugin.module.as_ref().filter(|_| plugin.is_runnable());
        let program = &module.ok_or("The plugin does not run.")?.program;
        check_draws(program, surface)?;
        Ok(Self(Session::new(program.clone())))
    }

    /// What `plugin` draws for `data`. The error says why there is nothing to show.
    pub fn draw(&mut self, plugin: &LoadedPlugin, data: &PopupData) -> Result<UiDocument, String> {
        self.draw_within(plugin, data, POPUP_TIME)
    }

    /// [`Self::draw`] with another time limit.
    pub fn draw_within(
        &mut self,
        plugin: &LoadedPlugin,
        data: &PopupData,
        time: Duration,
    ) -> Result<UiDocument, String> {
        let module = plugin.module.as_ref().filter(|_| plugin.is_runnable());
        let module = module.ok_or("the plugin does not run")?;
        if !Arc::ptr_eq(self.0.program(), &module.program) {
            return Err("the plugin changed".into());
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let begun = Instant::now();
            let render = |e: morrow::Trap| e.render(Some(&module.sources), RenderOptions::plain());
            let args = [data.to_host_value()];
            let mut run = self
                .0
                .invoke(POPUP_EXPORT, &args, LIMITS)
                .map_err(|e| e.render(None, RenderOptions::plain()))?;
            let value = loop {
                let step = run.resume(&mut DeferAll, SLICE_FUEL).map_err(render)?;
                if begun.elapsed() > time {
                    return Err(format!(
                        "`{POPUP_EXPORT}` took longer than {} ms",
                        time.as_millis()
                    ));
                }
                match step {
                    Step::Done(outcome) => break outcome.value,
                    Step::Yielded => {}
                    Step::HostCall(_) => return Err("a popup may not call the editor".into()),
                }
            };
            let document = UiDocument::from_host_value(&value).map_err(|e| e.to_string())?;
            validate_popup(&document, data.items.len())?;
            check_nodes(&document)?;
            Ok(document)
        }));
        result.unwrap_or_else(|_| {
            // Whatever state the interpreter is in, it is not used again.
            self.0 = Session::new(module.program.clone());
            Err("the interpreter failed".into())
        })
    }
}

/// The editor keeps the keyboard while a popup is open, so nothing in one may take it.
fn check_nodes(document: &UiDocument) -> Result<(), String> {
    let takes_keys = |kind| {
        matches!(
            kind,
            NodeKind::TextInput | NodeKind::Slider | NodeKind::Split | NodeKind::Drawing
        )
    };
    match document.nodes.iter().find(|n| takes_keys(n.kind)) {
        Some(node) => Err(format!(
            "a popup cannot hold a {:?} (`{}`): the editor keeps the keyboard and the pointer",
            node.kind, node.id
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use zeile_protocol::{MAX_POPUP_ITEMS, PopupItem, compile_module};

    use super::*;
    use crate::supervisor::PluginSupervisor;

    const CALM: &str = include_str!("../../../examples/calm_popups/src/calm_popups.mr");

    /// The supervisor of one approved plugin named `p`.
    fn loaded(name: &str, source: &str) -> PluginSupervisor {
        let dir = std::env::temp_dir().join(format!("zeile-popup-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.mr");
        std::fs::write(&path, source).unwrap();
        let mut sup = PluginSupervisor::default();
        sup.load_from_file("p", &path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        if !sup.plugin("p").unwrap().is_runnable() {
            sup.approve_plugin("p").unwrap();
        }
        sup
    }

    fn data(surface: &str, rows: usize) -> PopupData {
        PopupData {
            surface: surface.into(),
            items: (0..rows)
                .map(|i| PopupItem {
                    label: format!("a_rather_long_name_{i}"),
                    detail: "fn(usize, &str) -> Option<Vec<u8>>".into(),
                    hint: "C-x".into(),
                    kind: if i % 2 == 0 { "group" } else { "command" }.into(),
                    matches: vec![0, 2, 4],
                })
                .collect(),
            selected: 3,
            first: 5,
            total: 200,
            ..PopupData::default()
        }
    }

    #[test]
    fn the_example_has_fuel_to_spare_for_a_full_popup() {
        let sup = loaded("calm", CALM);
        let plugin = sup.plugin("p").unwrap();
        let mut runner = PopupRunner::new(plugin, "completion").unwrap();
        for surface in ["completion", "which_key"] {
            let drawn = runner.draw(plugin, &data(surface, MAX_POPUP_ITEMS));
            assert_eq!(drawn.unwrap().nodes.len(), MAX_POPUP_ITEMS + 1, "{surface}");
        }
    }

    #[test]
    fn a_popup_that_takes_too_long_is_stopped_and_the_next_one_works() {
        let sup = loaded("slow", CALM);
        let plugin = sup.plugin("p").unwrap();
        let mut runner = PopupRunner::new(plugin, "completion").unwrap();
        let rows = data("completion", MAX_POPUP_ITEMS);
        let error = runner.draw_within(plugin, &rows, Duration::ZERO);
        assert!(error.unwrap_err().contains("took longer"));
        assert!(runner.draw(plugin, &rows).is_ok());
    }

    #[test]
    fn a_place_decides_what_a_module_asks_for() {
        let mut compiled = Compiled {
            module: compile_module(CALM, true).unwrap(),
            capabilities: CapabilitySummary::from_reaches(["editor.cursor_line"]),
            sha256: String::new(),
            shared_modules: Vec::new(),
        };
        let mut asks = |place: &LivePlace| {
            declare(&mut compiled, place).unwrap();
            compiled
                .capabilities
                .externs
                .clone()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let at = |surface: &str| LivePlace::Replace(surface.into());
        assert_eq!(asks(&at("completion")), ["editor.cursor_line"]);
        let typed = popup_reach("prompt").unwrap();
        assert_eq!(
            asks(&at("prompt")),
            ["editor.cursor_line".to_owned(), typed]
        );
        // A move takes back what the old place needed.
        assert_eq!(asks(&LivePlace::Right), ["editor.cursor_line"]);
    }
}
