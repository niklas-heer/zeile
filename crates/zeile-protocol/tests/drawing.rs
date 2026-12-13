//! Protocol validation, helper clamping, Morrow VM execution, and built-in test verification
//! for `NodeKind::Drawing` and `examples/drawing/src/drawing.mr`.

use std::path::PathBuf;

use morrow::{HostValue, Limits, eval_pure_value, export_reaches, run_tests};
use zeile_protocol::{
    Action, Face, HostCodec, NodeKind, PluginEvent, StateEnvelope, UiDocument, UiDocumentError,
    UiNode, compile_module, decode_view, from_host_value,
};

fn doc(roots: &[usize], nodes: Vec<UiNode>) -> UiDocument {
    UiDocument {
        roots: roots.to_vec(),
        nodes,
        ..UiDocument::default()
    }
}

#[test]
fn drawing_container_and_all_primitives_validate_and_clamp() {
    let mut rect = UiNode::draw_rect("r", 10, 20, 80, 40, 6, Face::Accent);
    rect.value = 2;
    rect.max = 35;
    rect.indent = 4;

    let mut circle = UiNode::draw_circle("c", 160, 90, 24, Face::Success);
    circle.action = Some(Action::new("pick").with_int(1));
    circle.text = "Healthy node".into();

    let ellipse = UiNode::draw_ellipse("e", 240, 90, 30, 18, Face::Warning);

    let mut line = UiNode::draw_line("l", vec![10, 140, 120, 110, 280, 140], Face::Keyword, 2);
    line.indent = 6;

    let mut poly = UiNode::draw_line("poly", vec![10, 10, 40, 10, 25, 35], Face::Heading, 1);
    poly.max = 50;

    let mut path = UiNode::draw_path(
        "p",
        "M 10 10 C 30 0 60 40 90 10 A 12 12 0 0 1 114 10 Z",
        "Arc curve",
        Face::Code,
    );
    path.values = vec![1, 0, 1];
    path.value = 2;
    path.max = 25;

    let mut txt = UiNode::draw_text("t", 160, 20, "Latency", Face::Default);
    txt.values = vec![160, 20, 1];
    txt.value = 12;
    txt.max = 700;
    txt.indent = 1;

    let drawing = UiNode::drawing("d", 320, 180, "Overview", vec![1, 2, 3, 4, 5, 6, 7]);
    let valid = doc(
        &[0],
        vec![drawing, rect, circle, ellipse, line, poly, path, txt],
    );
    assert_eq!(valid.validate(), Ok(()));

    // Kind classification.
    assert!(NodeKind::Drawing.is_container());
    assert!(!NodeKind::Drawing.is_drawing_primitive());
    for kind in [
        NodeKind::DrawRect,
        NodeKind::DrawCircle,
        NodeKind::DrawLine,
        NodeKind::DrawPath,
        NodeKind::DrawText,
    ] {
        assert!(!kind.is_container(), "{kind:?}");
        assert!(kind.is_drawing_primitive(), "{kind:?}");
        assert_eq!(NodeKind::from_name(kind.name()), Some(kind));
    }

    // ViewBox, height, stroke, fill, dash, and font helpers clamp extreme plugin values.
    let mut extreme = UiNode::drawing("ext", i64::MAX, -5, "", vec![]);
    assert_eq!(
        extreme.drawing_view_box(),
        (
            UiNode::MAX_DRAWING_VIEWBOX as f32,
            UiNode::DEFAULT_DRAWING_HEIGHT as f32
        )
    );
    assert_eq!(extreme.drawing_height(), 180.0);
    extreme.indent = 99_999;
    assert_eq!(extreme.drawing_height(), UiNode::MAX_DRAWING_HEIGHT as f32);
    extreme.indent = 4;
    assert_eq!(extreme.drawing_height(), UiNode::MIN_DRAWING_HEIGHT as f32);

    let mut solid_rect = UiNode::draw_rect("sr", 0, 0, 10, 10, 0, Face::Accent);
    assert_eq!(solid_rect.drawing_fill_alpha(), Some(1.0));
    assert_eq!(solid_rect.drawing_stroke_width(), 0.0);
    solid_rect.value = 2;
    assert_eq!(solid_rect.drawing_fill_alpha(), None);
    assert_eq!(solid_rect.drawing_stroke_width(), 2.0);
    solid_rect.max = 40;
    assert_eq!(solid_rect.drawing_fill_alpha(), Some(0.4));
    solid_rect.max = -1;
    assert_eq!(solid_rect.drawing_fill_alpha(), None);
    solid_rect.value = 999;
    assert_eq!(
        solid_rect.drawing_stroke_width(),
        UiNode::MAX_DRAW_STROKE as f32
    );
    solid_rect.indent = 500;
    assert_eq!(
        solid_rect.drawing_dash(),
        Some(UiNode::MAX_DRAW_DASH as f32)
    );

    let open_line = UiNode::draw_line("ol", vec![0, 0, 10, 10], Face::Accent, 0);
    assert_eq!(open_line.drawing_stroke_width(), 2.0);
    assert_eq!(open_line.drawing_fill_alpha(), None);

    assert_eq!(
        UiNode::clamp_draw_coord(i64::MAX),
        UiNode::MAX_DRAW_COORD as f32
    );
    assert_eq!(
        UiNode::clamp_draw_coord(i64::MIN),
        -(UiNode::MAX_DRAW_COORD as f32)
    );
}

#[test]
fn drawing_validation_rejects_structural_and_primitive_violations() {
    // Non-primitive child inside Drawing.
    let bad_child = doc(
        &[0],
        vec![
            UiNode::drawing("d", 100, 100, "Bad", vec![1]),
            UiNode::divider("div"),
        ],
    );
    assert_eq!(
        bad_child.validate(),
        Err(UiDocumentError::InvalidDrawingChild {
            parent: 0,
            index: 1,
            kind: NodeKind::Divider,
        })
    );

    // Drawing primitive as root.
    let root_prim = doc(
        &[0],
        vec![UiNode::draw_rect("r", 0, 0, 10, 10, 0, Face::Accent)],
    );
    assert_eq!(
        root_prim.validate(),
        Err(UiDocumentError::DrawingPrimitiveOutsideDrawing {
            index: 0,
            kind: NodeKind::DrawRect,
        })
    );

    // Drawing primitive inside Row.
    let row_prim = doc(
        &[0],
        vec![
            UiNode {
                children: vec![1],
                ..UiNode::new("row", NodeKind::Row)
            },
            UiNode::draw_circle("c", 10, 10, 5, Face::Accent),
        ],
    );
    assert_eq!(
        row_prim.validate(),
        Err(UiDocumentError::DrawingPrimitiveOutsideDrawing {
            index: 1,
            kind: NodeKind::DrawCircle,
        })
    );

    // Too many primitives in one Drawing.
    let mut nodes = vec![UiNode::drawing(
        "d",
        100,
        100,
        "Full",
        (1..=UiNode::MAX_DRAWING_PRIMITIVES + 1).collect(),
    )];
    for i in 0..=UiNode::MAX_DRAWING_PRIMITIVES {
        nodes.push(UiNode::draw_circle(format!("c{i}"), 10, 10, 2, Face::Muted));
    }
    assert_eq!(
        doc(&[0], nodes).validate(),
        Err(UiDocumentError::TooManyDrawingPrimitives {
            index: 0,
            count: UiNode::MAX_DRAWING_PRIMITIVES + 1,
            max: UiNode::MAX_DRAWING_PRIMITIVES,
        })
    );

    // Malformed DrawRect.
    let bad_rect = doc(
        &[0],
        vec![
            UiNode::drawing("d", 100, 100, "", vec![1]),
            UiNode::draw_rect("r", 0, 0, 0, 10, 0, Face::Accent),
        ],
    );
    assert!(matches!(
        bad_rect.validate(),
        Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
    ));

    // Malformed DrawCircle.
    let bad_circle = doc(
        &[0],
        vec![
            UiNode::drawing("d", 100, 100, "", vec![1]),
            UiNode::draw_circle("c", 10, 10, -2, Face::Accent),
        ],
    );
    assert!(matches!(
        bad_circle.validate(),
        Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
    ));

    // Odd DrawLine coordinates.
    let bad_line = doc(
        &[0],
        vec![
            UiNode::drawing("d", 100, 100, "", vec![1]),
            UiNode::draw_line("l", vec![0, 0, 10], Face::Accent, 2),
        ],
    );
    assert!(matches!(
        bad_line.validate(),
        Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
    ));

    // Filled DrawLine with fewer than 3 points.
    let mut short_poly = UiNode::draw_line("p", vec![0, 0, 10, 10], Face::Accent, 1);
    short_poly.max = 50;
    assert!(matches!(
        doc(
            &[0],
            vec![UiNode::drawing("d", 100, 100, "", vec![1]), short_poly]
        )
        .validate(),
        Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
    ));

    // Malformed DrawPath: unsupported char, missing leading M, over command limit, over byte limit.
    for bad_d in [
        "",
        "L 10 10",
        "M 0 0 <script>",
        &"M 0 0 ".repeat(UiNode::MAX_DRAW_PATH_COMMANDS + 1),
        &format!("M 0 0 {}", "L 1 1 ".repeat(800)),
    ] {
        let p = UiNode::draw_path("p", bad_d, "bad", Face::Accent);
        assert!(
            matches!(
                doc(&[0], vec![UiNode::drawing("d", 100, 100, "", vec![1]), p]).validate(),
                Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
            ),
            "expected rejection for path len={}",
            bad_d.len()
        );
    }

    // Malformed DrawText: empty, multiline, over 256 bytes.
    for bad_text in ["", "a\nb", &"x".repeat(UiNode::MAX_DRAW_TEXT_BYTES + 1)] {
        let t = UiNode::draw_text("t", 10, 10, bad_text, Face::Default);
        assert!(matches!(
            doc(&[0], vec![UiNode::drawing("d", 100, 100, "", vec![1]), t]).validate(),
            Err(UiDocumentError::InvalidDrawingPrimitive { index: 1, .. })
        ));
    }
}

#[test]
fn examples_drawing_plugin_compiles_passes_morrow_tests_and_validates_every_scene() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let plugin_path = manifest_dir
        .join("../..")
        .join("examples/drawing/src/drawing.mr");
    let source = std::fs::read_to_string(&plugin_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", plugin_path.display()));

    // Compile with tests enabled and run every Morrow `test "..."` block.
    let module = compile_module(&source, true).expect("examples/drawing compiles cleanly");
    for export in ["init", "update", "view", "extensions"] {
        let reaches = export_reaches(&module.program, export).expect("export exists");
        assert!(
            reaches.is_empty(),
            "examples/drawing `{export}` must remain pure (zero externs), got {reaches:?}"
        );
    }
    let report = run_tests(&module.program, Limits::default());
    assert!(
        report.passed >= 3 && report.failed == 0,
        "Morrow tests in examples/drawing failed: {report:?}"
    );

    let eval = |export: &str, args: &[HostValue]| -> HostValue {
        eval_pure_value(&module.program, export, args, Limits::default())
            .unwrap_or_else(|e| panic!("{export}: {e}"))
            .value
    };

    let mut state: StateEnvelope = from_host_value(&eval("init", &[])).unwrap();

    // Scene 1: chart
    let chart_view =
        decode_view(&eval("view", &[state.to_host_value()])).expect("valid chart view");
    assert!(
        chart_view
            .panel
            .nodes
            .iter()
            .any(|n| n.kind == NodeKind::Drawing && n.id == "chart-drawing")
    );
    assert!(
        chart_view
            .panel
            .nodes
            .iter()
            .any(|n| n.kind == NodeKind::DrawPath && n.id == "trend")
    );

    // Click bar 2 -> active highlight moves to bar-2.
    state = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("select").with_int(2)).to_host_value(),
        ],
    ))
    .unwrap();
    let selected_view =
        decode_view(&eval("view", &[state.to_host_value()])).expect("valid selected chart view");
    assert!(
        selected_view
            .panel
            .nodes
            .iter()
            .any(|n| n.id == "bar-2" && n.active)
    );

    // Scene 2: diagram (polygon + ellipse + SVG Bezier edges)
    state = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("scene").with_text("diagram")).to_host_value(),
        ],
    ))
    .unwrap();
    let diagram_view =
        decode_view(&eval("view", &[state.to_host_value()])).expect("valid diagram view");
    assert!(
        diagram_view
            .panel
            .nodes
            .iter()
            .any(|n| n.id == "node-val" && n.kind == NodeKind::DrawLine && n.max > 0)
    );
    assert!(
        diagram_view
            .panel
            .nodes
            .iter()
            .any(|n| n.id == "node-gpu" && n.kind == NodeKind::DrawCircle && n.values.len() == 4)
    );

    // Scene 3: sketch pad (click-to-plot coordinates + EvenOdd SVG ring + undo/clear)
    state = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("scene").with_text("sketch")).to_host_value(),
        ],
    ))
    .unwrap();
    state = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("plot").with_text("215,62")).to_host_value(),
        ],
    ))
    .unwrap();
    let sketch_view =
        decode_view(&eval("view", &[state.to_host_value()])).expect("valid sketch view");
    let pin3 = sketch_view
        .panel
        .nodes
        .iter()
        .find(|n| n.id == "pin-3")
        .expect("plotted pin 3");
    assert_eq!(pin3.kind, NodeKind::DrawCircle);
    assert_eq!(&pin3.values[..2], &[215, 62]);
    assert!(
        sketch_view
            .panel
            .nodes
            .iter()
            .any(|n| n.id == "origin-ring" && n.kind == NodeKind::DrawPath && n.values == [1])
    );

    // Clear removes all pins and shows hint text.
    state = from_host_value(&eval(
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("sketch.clear")).to_host_value(),
        ],
    ))
    .unwrap();
    let cleared_view =
        decode_view(&eval("view", &[state.to_host_value()])).expect("valid cleared sketch view");
    assert!(
        cleared_view
            .panel
            .nodes
            .iter()
            .any(|n| n.id == "sketch-hint" && n.kind == NodeKind::DrawText)
    );
}
