//! What a client needs to draw a picture of a module.
//!
//! The window hands over the module's own view and how it looks, and draws nothing itself.
//! Whoever asked draws, so a picture costs the person no frame.

use zeile_protocol::live::{LiveModule, LivePicture, LivePlace};
use zeile_ui_rune::{EditorHost as _, LiveModuleLayout, PictureLook};

use crate::controller::Controller;
use crate::plugins::sidebar_document;
use crate::replacements::Surface;

/// Items in bars and lines sent along. A picture has room for fewer.
const MAX_ITEMS: usize = 40;
/// Size of a panel that is not on screen, where the settings do not say it.
const USUAL_WIDTH: f32 = 1200.0;
const USUAL_HEIGHT: f32 = 640.0;

impl Controller {
    /// `module` as data to draw. `None` while it has no view, or shows nothing.
    pub(super) fn picture_of(&self, module: &LiveModule) -> Option<Box<LivePicture>> {
        let name = &module.name;
        let plugin = self.plugins.plugin(name)?;
        let view = plugin.view.as_ref()?;
        // As `publish_surfaces` decides it.
        let items = plugin
            .module
            .as_ref()
            .is_some_and(|m| m.extensions.live || m.extensions.language.is_some());
        let surfaces: Vec<_> = view
            .surfaces
            .iter()
            .filter(|_| items)
            .take(MAX_ITEMS)
            .cloned()
            .collect();
        let bar = matches!(&module.place, LivePlace::Replace(id) if Surface::ALL
            .into_iter()
            .any(|s| s.id() == id && s.chrome_slot().is_some()));
        let panel = sidebar_document(name, view, view.panel.nodes.is_empty());
        let shown = module.place != LivePlace::Surfaces && !bar && !panel.nodes.is_empty();
        if !shown && surfaces.is_empty() {
            return None;
        }
        let look = PictureLook {
            palette: self.theme(),
            prefs: self.view_prefs(),
            styles: self
                .style()
                .layers
                .iter()
                .map(|layer| (*layer.sheet).clone())
                .collect(),
            window: None,
        };
        let ui = self.live.ui.as_ref();
        Some(Box::new(LivePicture {
            title: view.title.clone(),
            author: ui.and_then(|ui| ui.author(name)).unwrap_or_default().into(),
            panel: shown.then_some(panel),
            size: self.usual_size(&module.place),
            on_screen: false,
            surfaces,
            look: serde_json::to_value(look).ok()?,
        }))
    }

    /// The size the settings give a panel at `place`.
    fn usual_size(&self, place: &LivePlace) -> [f32; 2] {
        let layout = &self.config.config().layout;
        let (w, h) = (
            layout.clamped_sidebar_width(),
            layout.clamped_sidebar_height(),
        );
        match place {
            LivePlace::Top | LivePlace::Bottom => [USUAL_WIDTH, h],
            LivePlace::Floating => [w, h],
            _ => [w, USUAL_HEIGHT],
        }
    }
}

/// Adds the size of the window, and puts the size it measured in place of the usual one.
pub(super) fn measured(module: &mut LiveModule, found: &LiveModuleLayout) {
    let look = module.picture.as_mut().map(|picture| &mut picture.look);
    let sized = found.window.iter().all(|side| side.is_finite());
    if let Some(look) = look.and_then(|look| look.as_object_mut()).filter(|_| sized) {
        look.insert("window".into(), serde_json::json!(found.window));
    }
    if let (Some(picture), Some(size)) = (&mut module.picture, found.size) {
        picture.size = size;
        picture.on_screen = true;
    }
}
