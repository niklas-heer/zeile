//! Live modules that draw a popup.

use zeile_protocol::{PopupData, PopupItem};

use super::*;

/// A module whose popup is one button named `label`.
fn drawing(label: &str) -> String {
    format!(
        r#"import editor
pub pure fn init() -> editor.StateEnvelope {{ editor.StateEnvelope() }}
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {{ state }}
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {{ editor.PluginView(title: "List") }}
pub pure fn popup(data: editor.PopupData) -> editor.UiDocument {{
    editor.panel("sidebar", [editor.button("b", "{label}", editor.popup_pick(0))])
}}
"#
    )
}

fn at(surface: &str) -> LivePlace {
    LivePlace::Replace(surface.into())
}

impl Window {
    /// What a plugin draws for `surface` now.
    fn drawn(&self, surface: &str) -> Option<String> {
        let data = PopupData {
            surface: surface.into(),
            items: vec![PopupItem::default()],
            total: 1,
            ..PopupData::default()
        };
        let document = self.c.draw_popup(&data)?;
        assert!(self.c.draws_popup(surface));
        Some(document.nodes[0].text.clone())
    }
}

#[test]
fn a_module_draws_the_completion_list_until_it_goes_or_pauses() {
    let mut w = Window::open("live-popup");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let made = w.module(
        &mut agent,
        put("list", &drawing("one"), None, at("completion")),
    );
    assert_eq!(made.health, LiveHealth::Running, "it asks for nothing");
    assert_eq!(w.drawn("completion").as_deref(), Some("one"));
    assert_eq!(w.drawn("hover"), None);
    w.module(&mut agent, change("list", &drawing("two"), made.generation));
    assert_eq!(w.drawn("completion").as_deref(), Some("two"));

    w.press(LiveCmd::Pause);
    assert_eq!(w.drawn("completion"), None);
    w.press(LiveCmd::Resume);
    assert_eq!(w.drawn("completion").as_deref(), Some("two"));
    let name = "list".into();
    w.call(&mut agent, LiveRequest::Remove { name }).unwrap();
    assert_eq!(w.drawn("completion"), None);
}

#[test]
fn drawing_where_the_person_types_needs_their_yes() {
    for surface in zeile_protocol::INPUT_POPUPS {
        let mut w = Window::open(&format!("live-popup-{surface}"));
        let mut agent = w.granted("Agent", LiveScope::Interface);
        let source = drawing("mine");
        // A dry run says so already.
        let mut dry = put("list", &source, None, at(surface));
        if let LiveRequest::Put { dry_run, .. } = &mut dry {
            *dry_run = true;
        }
        let checked = w.module(&mut agent, dry);
        let LiveHealth::NeedsApproval { permissions, .. } = checked.health else {
            panic!("{surface}: {checked:?}");
        };
        assert_eq!(permissions.len(), 1, "{permissions:?}");

        let made = w.module(&mut agent, put("list", &source, None, at(surface)));
        assert!(
            matches!(made.health, LiveHealth::NeedsApproval { .. }),
            "{surface}: {made:?}"
        );
        assert_eq!(w.drawn(surface), None);
        w.until("the prompt", |w| w.c.capability_prompt().is_some());
        w.say_yes();
        w.until("the popup", |w| w.drawn(surface).is_some());

        // The next version is no new question.
        let next = drawing("next");
        let made = w.module(&mut agent, change("list", &next, made.generation));
        assert_eq!(made.health, LiveHealth::Running);
        assert_eq!(w.drawn(surface).as_deref(), Some("next"));
    }
}

#[test]
fn moving_a_running_module_to_the_palette_asks() {
    let mut w = Window::open("live-popup-moves");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = drawing("mine");
    let made = w.module(&mut agent, put("list", &source, None, at("completion")));
    let base = Some(made.generation);
    let moved = w.module(
        &mut agent,
        put("list", &source, base, at("command_palette")),
    );
    assert!(matches!(moved.health, LiveHealth::NeedsApproval { .. }));
    assert_eq!(w.drawn("command_palette"), None);
}

#[test]
fn a_module_that_draws_no_popup_cannot_replace_one() {
    let mut w = Window::open("live-popup-missing");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let error = w.refused(
        &mut agent,
        put("list", &tally("One", 1), None, at("completion")),
    );
    assert!(error.message.contains("popup(data"), "{error:?}");
    let error = w.refused(&mut agent, put("list", &drawing("x"), None, at("palette")));
    assert!(error.message.contains("command_palette"), "{error:?}");
}
