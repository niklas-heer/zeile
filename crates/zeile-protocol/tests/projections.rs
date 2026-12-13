use zeile_protocol::{
    Extensions, Face, Highlight, Language, PluginView, ProtoSpan, SourceBlock, SourceView,
    UiDocument, UiNode,
};

#[test]
fn language_declarations_require_safe_suffixes_and_an_explicit_command() {
    let mut e = Extensions {
        language: Some(Language {
            name: "Pulse".into(),
            extensions: vec!["pulse".into()],
            formatter: "format".into(),
        }),
        ..Default::default()
    };
    assert!(e.validate().is_err());
    e.commands.insert("format".into(), "Format week".into());
    e.validate().unwrap();
    for suffix in ["", "*.rs", "../config", "my file", ".pulse"] {
        e.language.as_mut().unwrap().extensions = vec![suffix.into()];
        assert!(e.validate().is_err(), "{suffix}");
    }
}

#[test]
fn source_blocks_and_highlights_are_bounded_and_unambiguous() {
    let block = SourceBlock {
        id: "one".into(),
        first: 1,
        last: 2,
        panel: UiDocument {
            roots: vec![0],
            nodes: vec![UiNode::stat_line("n", "Hello")],
            ..Default::default()
        },
    };
    let view = SourceView {
        buffer_id: 1,
        revision: 1,
        blocks: vec![
            block.clone(),
            SourceBlock {
                id: "two".into(),
                first: 3,
                last: 3,
                ..block
            },
        ],
        highlights: vec![Highlight {
            line: 2,
            spans: vec![ProtoSpan {
                start: 0,
                end: 4,
                face: Face::Keyword,
            }],
        }],
    };
    let validate = |s: SourceView| {
        PluginView {
            source: Some(s),
            ..Default::default()
        }
        .validate()
    };
    validate(view.clone()).unwrap();
    let mut bad = view.clone();
    bad.blocks[1].first = 2;
    assert!(validate(bad).is_err());
    let mut bad = view.clone();
    bad.blocks[1].id = "one".into();
    assert!(validate(bad).is_err());
    let mut bad = view.clone();
    bad.blocks[1].panel.layout = "canvas".into();
    assert!(validate(bad).is_err());
    let mut bad = view.clone();
    bad.blocks[1].panel.roots = vec![999];
    assert!(validate(bad).is_err());
    let mut bad = view.clone();
    bad.highlights[0].spans.push(ProtoSpan {
        start: 3,
        end: 7,
        face: Face::Keyword,
    });
    assert!(validate(bad).is_err());
    let mut bad = view;
    bad.highlights.resize(
        4097,
        Highlight {
            line: 3,
            spans: vec![],
        },
    );
    assert!(validate(bad).is_err());
}
