//! Host-owned controls around a draft. Only the prefixed preview actions below
//! are routed to Morrow. A draft can never make a button that installs itself.
use super::{
    Controller, Doc, InspectorTab, button, clip, embed_preview_panel, heading_section, section,
    text,
};
use zeile_core::{BufferId, Revision};
use zeile_protocol::{Action, Face, MAX_UI_NODES, UiDocument, UiNode};

type Key = (BufferId, Revision);

fn control(id: &str, title: &str, active: bool) -> UiNode {
    button(
        format!("workshop-{id}"),
        title,
        &format!("inspector:workshop:{id}"),
        active,
    )
}
fn input(id: &str, key: Key, placeholder: &str) -> UiNode {
    UiNode {
        action: Some(Action::new(format!("inspector:workshop:{id}"))),
        max: if id == "api" { 96 } else { 2048 },
        ..UiNode::text_input(format!("workshop-{id}-{}", key.0.0), "", placeholder)
    }
}
impl Controller {
    pub(crate) fn preview_chrome(&self, slot: &str) -> Option<&zeile_protocol::PluginView> {
        let id = self.authoring.workshop.in_place?;
        if !self.inspector_open()
            || self.inspector.tab != InspectorTab::Morrow
            || self.prompt.is_some()
            || self.quit_confirm.is_some()
            || self.authoring.workshop.target(id)?.chrome_slot()? != slot
        {
            return None;
        }
        let key = self.plugin_draft()?;
        if key.0 != id {
            return None;
        }
        let v = self
            .authoring
            .preview(key)
            .filter(|p| p.key == key && p.render_error.is_none())?
            .session
            .view()?;
        v.surfaces.iter().any(|i| i.slot == slot).then_some(v)
    }
    pub(crate) fn preview_chips(&self, slot: &str) -> Vec<zeile_ui_rune::SurfaceItem> {
        let Some(view) = self.preview_chrome(slot) else {
            return vec![];
        };
        view.surfaces
            .iter()
            .filter(|i| i.slot == slot)
            .take(12)
            .map(|i| {
                let mut node = i.node.clone();
                node.id = format!("sandbox:{}", node.id);
                node.action = node.action.as_ref().map(super::preview_action);
                zeile_ui_rune::SurfaceItem {
                    plugin: super::INSPECTOR.into(),
                    slot: slot.into(),
                    node,
                    line: None,
                }
            })
            .collect()
    }
    pub(super) fn workshop_header(&self, d: &mut Doc, key: Key) {
        let lab = &self.authoring.workshop;
        let tour = lab.is_tour(key.0);
        let mut children = vec![];
        if tour {
            let rows = self
                .authoring
                .preview(key)
                .filter(|p| p.key == key)
                .and_then(|p| p.session.view())
                .map(|v| v.panel.roots.len());
            let hint = if rows == Some(2) {
                "Two sample files have unsaved edits. Try the picker or keep your version."
            } else {
                "Four sample files. Change false to true on the highlighted line, or use the switch below."
            };
            children.push(d.add(text("workshop-hint", hint, Face::Default)));
        }
        if let Some(report) = self.authoring.report(key) {
            for (index, option) in report.toggles.iter().enumerate() {
                let action = Action::new(format!(
                    "inspector:workshop:toggle:{}:{}:{index}",
                    key.0.0, key.1.0
                ));
                children.push(
                    d.add(
                        UiNode::toggle(
                            format!("draft-option-{index}"),
                            &option.label,
                            option.value,
                        )
                        .with_action(action),
                    ),
                );
            }
        }
        if let Some(preview) = self
            .authoring
            .preview(key)
            .filter(|p| p.key == key && p.render_error.is_none())
            && let Some(view) = preview.session.view()
            && (!view.panel.roots.is_empty() || view.panel.layout == "picker")
            && view.panel.nodes.len() <= MAX_UI_NODES - 4
        {
            let label = match view.panel.layout.as_str() {
                "canvas" if view.mode_name == "zeile.settings" => "Try quick settings",
                "canvas" if view.mode_name == "zeile.start" => "Try Start Page",
                "picker" => "Try picker",
                "canvas" => "Try canvas",
                _ => "Try panel",
            };
            children.push(d.add(control("try", label, !tour)));
        }
        if let Some(surface) = lab.target(key.0) {
            let label = surface.label();
            if let Some(slot) = surface.chrome_slot() {
                if lab.in_place == Some(key.0) {
                    children.push(d.add(control("back", "Stop in-place preview", true)));
                } else if self
                    .authoring
                    .preview(key)
                    .filter(|p| p.key == key && p.render_error.is_none())
                    .and_then(|p| p.session.view())
                    .is_some_and(|v| v.surfaces.iter().any(|i| i.slot == slot))
                {
                    children.push(d.add(control("place", &format!("Try {label} in place"), true)));
                }
            }
            if self.config.path().is_some() && self.installed_draft().is_some() {
                children.push(d.add(button(
                    "workshop-tool",
                    format!("Choose {label}…"),
                    "inspector:workshop:tools",
                    false,
                )));
            }
        }
        if !children.is_empty() {
            let label = if tour {
                "Make Zeile yours"
            } else {
                "Try in a sandbox"
            };
            let card = d.parent(heading_section("workshop-guide", label), children);
            d.root(card);
        }
    }

    pub(super) fn workshop_panel(&self) -> Option<UiDocument> {
        let key = self.plugin_draft()?;
        if self.inspector.tab != InspectorTab::Morrow || self.authoring.workshop.full != Some(key) {
            return None;
        }
        let preview = self.authoring.preview(key).filter(|p| p.key == key)?;
        let view = preview.session.view()?;
        if view.panel.nodes.len() > MAX_UI_NODES - 4 {
            return None;
        }
        let mut d = Doc::default();
        let back = d.add(control("back", "Back to source", true));
        let note = d.add(text(
            "workshop-sandbox",
            "Sandbox · Changes stay here",
            Face::Warning,
        ));
        let header = d.parent(
            section("workshop-name", clip(&view.title, 64)),
            vec![note, back],
        );
        d.root(header);
        embed_preview_panel(&mut d, &view.panel, "sandbox:");
        let mut document = d.finish();
        document.layout = view.panel.layout.clone();
        Some(document)
    }

    pub(super) fn workshop_console(&self, d: &mut Doc, key: Key) {
        let lab = &self.authoring.workshop;
        let toggle = d.add(control(
            "console",
            if lab.expanded {
                "Hide workbench"
            } else {
                "Evaluate, inspect state & rewind"
            },
            false,
        ));
        d.root(toggle);
        if !lab.expanded {
            return;
        }
        let mut children=vec![d.add(text("workshop-explain","Enter a pure Morrow expression or evaluate a selection. A single cursor evaluates its line.",Face::Muted))];
        children.push(d.add(input("eval", key, "e.g. 6 * 7   ↵")));
        children.push(d.add(control("selection", "Evaluate selection", false)));
        if lab.running() {
            children.push(d.add(text("workshop-busy", "Evaluating…", Face::Muted)));
        } else if let Some((_, result)) = lab.result.as_ref().filter(|(k, _)| *k == key) {
            let (result, face) = match result {
                Ok(s) => (s, Face::Success),
                Err(s) => (s, Face::Error),
            };
            children.push(d.add(text("workshop-value", clip(result, 1024), face)));
        }
        if let Some(preview) = self.authoring.preview(key) {
            let state = preview.session.state();
            children.push(d.add(text(
                "workshop-state",
                format!("State v{}  {}", state.version, clip(&state.json, 768)),
                Face::Accent,
            )));
        }
        if self.plugin_draft() == Some(key) {
            children.push(d.add(control("checkpoint", "Save checkpoint", false)));
            if lab.checkpoint.as_ref().is_some_and(|(id, _)| *id == key.0) {
                children.push(d.add(control("restore", "Restore draft", false)));
            }
        }
        let card = d.parent(
            heading_section("workshop-console", "Morrow workbench"),
            children,
        );
        d.root(card);
        let mut api = vec![d.add(input("api", key, "Search editor API   ↵"))];
        for (i, (name, detail)) in lab.matches.iter().enumerate() {
            api.push(d.add(text(format!("api-name-{i}"), name, Face::Accent)));
            api.push(d.add(text(
                format!("api-doc-{i}"),
                clip(detail, 320),
                Face::Default,
            )));
        }
        let card = d.parent(section("workshop-api", "Editor API"), api);
        d.root(card);
    }
}
