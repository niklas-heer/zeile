//! `examples/split_app` compiles, stays pure, passes its Morrow tests, and every view it
//! renders is a valid panel of nested `NodeKind::Split` layouts.

use std::path::PathBuf;

use morrow::{HostValue, Limits, eval_pure_value, export_reaches, run_tests};
use zeile_protocol::{
    Action, HostCodec, NodeKind, PluginEvent, StateEnvelope, UiNode, compile_module, decode_view,
    from_host_value,
};

#[test]
fn split_app_example_is_pure_tested_and_renders_valid_nested_splits() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/split_app/src/split_app.mr");
    let source =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let module = compile_module(&source, true).expect("examples/split_app compiles");
    for export in ["init", "update", "view"] {
        let reaches = export_reaches(&module.program, export).expect("export exists");
        assert!(
            reaches.is_empty(),
            "`{export}` must stay pure, got {reaches:?}"
        );
    }
    let report = run_tests(&module.program, Limits::default());
    assert!(
        report.passed >= 4 && report.failed == 0,
        "Morrow tests failed: {report:?}"
    );

    let eval = |export: &str, args: &[HostValue]| -> HostValue {
        eval_pure_value(&module.program, export, args, Limits::default())
            .unwrap_or_else(|e| panic!("{export}: {e}"))
            .value
    };
    let step = |state: &StateEnvelope, action: Action| -> StateEnvelope {
        from_host_value(&eval(
            "update",
            &[
                state.to_host_value(),
                PluginEvent::Action(action).to_host_value(),
            ],
        ))
        .unwrap()
    };
    let splits = |state: &StateEnvelope| -> Vec<UiNode> {
        // decode_view validates the whole panel.
        let view = decode_view(&eval("view", &[state.to_host_value()])).expect("valid view");
        view.panel
            .nodes
            .into_iter()
            .filter(|n| n.kind == NodeKind::Split)
            .collect()
    };

    let state: StateEnvelope = from_host_value(&eval("init", &[])).unwrap();
    let found = splits(&state);
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].id.as_str(), found[0].value), ("desk", 0));
    assert_eq!((found[1].id.as_str(), found[1].value), ("work", 1));

    // A host resize report (the host's own encoding) round-trips into `values`.
    let weights = UiNode::split_weights_text(&[0.4, 0.6]);
    let resized = step(
        &state,
        Action::new("desk.resize").with_int(0).with_text(weights),
    );
    assert_eq!(splits(&resized)[0].values, [400, 600]);

    // Three panes with the activity pane open, still valid.
    let wide = step(&resized, Action::new("activity"));
    let found = splits(&wide);
    assert_eq!(found[0].children.len(), 3);
    assert_eq!(found[0].values, [240, 500, 260]);
}

#[test]
fn split_apps_doc_example_compiles_and_stores_a_resize() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/split-apps.md");
    let doc = std::fs::read_to_string(&path).unwrap();
    let start = doc.find("```morrow\n").expect("morrow block") + "```morrow\n".len();
    let source = &doc[start..start + doc[start..].find("```").unwrap()];
    let module = compile_module(source, false).expect("docs/split-apps.md example compiles");
    let eval = |export: &str, args: &[HostValue]| -> HostValue {
        eval_pure_value(&module.program, export, args, Limits::default())
            .unwrap_or_else(|e| panic!("{export}: {e}"))
            .value
    };
    let state: StateEnvelope = from_host_value(&eval("init", &[])).unwrap();
    let resize = Action::new("inner.resize").with_text("200,800");
    let state: StateEnvelope = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(resize).to_host_value(),
        ],
    ))
    .unwrap();
    let view = decode_view(&eval("view", &[state.to_host_value()])).expect("valid view");
    let (_, inner) = view.panel.node_by_id("right").unwrap();
    assert_eq!((inner.kind, inner.value), (NodeKind::Split, 1));
    assert_eq!(inner.values, [200, 800]);
    let (_, outer) = view.panel.node_by_id("outer").unwrap();
    assert_eq!(outer.values, [300, 700]);
}
