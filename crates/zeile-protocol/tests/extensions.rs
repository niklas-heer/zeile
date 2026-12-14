//! Exercise the real interface, declaration evaluator, and codec.
use zeile_protocol::{Action, Face, NodeKind, PluginView, Surface, UiNode, compile_plugin};

const BASE: &str = r#"
import editor
pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
"#;

#[test]
fn metadata_is_optional_pure_bounded_and_validated_at_compile_time() {
    assert_eq!(
        compile_plugin(BASE, false).unwrap().extensions,
        Default::default()
    );
    let with = |decl: &str| compile_plugin(&format!("{BASE}\n{decl}"), false);
    let valid = with(
        r#"pub pure fn extensions() -> editor.Extensions {
        editor.Extensions(commands: ["log:add": "Add entry"], hooks: ["enter": "reset"],
            prompts: ["log:add": editor.TextPrompt(title: "Add entry", label: "Text")],
            mode: "Log", mode_keys: ["a": "log:add"], live: true)
    }"#,
    )
    .unwrap();
    assert_eq!(valid.extensions.commands["log:add"], "Add entry");
    assert_eq!(valid.extensions.hooks["enter"], "reset");
    assert!(valid.extensions.live);
    assert_eq!(valid.extensions.prompts["log:add"].label, "Text");
    let typing = with(
        r#"pub pure fn extensions() -> editor.Extensions {
        editor.Extensions(mode: "Seek", mode_keys: ["g g": "top", "f": "find"],
            mode_typing: "typed", mode_exit: "reset")
    }"#,
    )
    .unwrap();
    assert_eq!(typing.extensions.mode_typing, "typed");
    assert_eq!(typing.extensions.mode_exit, "reset");
    assert_eq!(typing.extensions.mode_keys["g g"], "top");
    for declaration in [
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(prompts: ["ask": editor.TextPrompt(title: "", label: "Label")]) }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(prompts: ["ask": editor.TextPrompt(title: "Name", label: "Label", submit: "bad id")]) }"#,
        r#"pub fn extensions() -> editor.Extensions { editor.Extensions(mode: editor.buffer_path()) }"#,
        r#"pub pure fn extensions() -> String { "wrong shape" }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(hooks: ["on-fire": "run"]) }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(mode: "Missing keys") }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(commands: ["bad id": "Bad"]) }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(mode_typing: "typed") }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(mode: "M", mode_keys: ["a": "x"], mode_exit: "bad id") }"#,
        r#"pub pure fn extensions() -> editor.Extensions { editor.Extensions(mode: "M", mode_keys: ["a": "x"], mode_typing: "ask", prompts: ["ask": editor.TextPrompt(title: "Ask", label: "Text")]) }"#,
    ] {
        assert!(with(declaration).is_err(), "{declaration}");
    }
}

#[test]
fn surface_leaves_require_unique_ids_and_slot_appropriate_positions() {
    let mut node = UiNode::new("one", NodeKind::Button);
    node.face = Face::Accent;
    node.action = Some(Action::new("open"));
    node.text = "Review".into();
    let mut view = PluginView {
        surfaces: vec![Surface {
            slot: "inline".into(),
            node,
            line: 0,
        }],
        ..Default::default()
    };
    assert!(view.validate().is_ok());
    view.surfaces.push(view.surfaces[0].clone());
    assert!(view.validate().is_err());
    view.surfaces.pop();
    view.surfaces[0].slot = "status".into();
    assert!(view.validate().is_err());
    view.surfaces[0].line = -1;
    assert!(view.validate().is_ok());
    view.surfaces[0].node.children.push(0);
    assert!(view.validate().is_err());
    view.surfaces[0].node.children.clear();
    view.surfaces[0].slot = "approval".into();
    assert!(view.validate().is_err());
}
