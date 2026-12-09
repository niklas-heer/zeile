//! Rust values cross the Morrow VM boundary intact, decoding is strict, and real plugin
//! output decodes and validates when driven by a stub host.

use std::collections::BTreeMap;

use morrow::{HostValue, Limits, Linker, Step, Vm, eval_pure_value};
use zeile_protocol::{
    Action, CompiledModule, DiagnosticInfo, DiagnosticSeverity, EDITOR_EXTERNS, EditorConfig, Face,
    GenLine, GitDiff, GitFileStatus, GitStatusEntry, GraphEdge, GraphNode, HostCodec, NodeKind,
    PluginEvent, PluginView, ProtoSpan, StateEnvelope, SymbolInfo, ThemeDef, UiDocument, UiNode,
    WorkReply, WorkRequest, compile_builtin_plugin, compile_module, decode_view, from_host_value,
    json_payload, to_host_value,
};

const ECHO: &str = r#"
import editor

pub fn echo_event(e: editor.Event) -> editor.Event { e }

pub fn describe(e: editor.Event) -> String {
    match e {
        editor.Event::Action(a) => "action:" + a.name + ":" + a.int_arg.to_string() + ":" + a.text_arg,
        editor.Event::Key(k) => "key:" + k,
        editor.Event::BufferChanged(id) => "changed:" + id.to_string(),
        editor.Event::WorkDone(id, payload) => "done:" + id + ":" + payload,
    }
}

pub fn echo_view(v: editor.PluginView) -> editor.PluginView { v }

pub fn echo_config(c: editor.EditorConfig) -> editor.EditorConfig { c }

pub fn echo_state(s: editor.StateEnvelope) -> editor.StateEnvelope { s }

pub fn reply(r: editor.WorkRequest) -> editor.WorkReply {
    editor.WorkReply(id: r.id, ok: r.kind == "git.status", payload_json: r.payload_json)
}

pub fn every_face() -> List<editor.Face> {
    [
        editor.Face::Default, editor.Face::Muted, editor.Face::Accent, editor.Face::Success,
        editor.Face::Warning, editor.Face::Error, editor.Face::Keyword, editor.Face::Heading,
        editor.Face::DiffAdd, editor.Face::DiffDel, editor.Face::Code,
    ]
}

pub fn every_kind() -> List<editor.NodeKind> {
    [
        editor.NodeKind::Header, editor.NodeKind::Section, editor.NodeKind::Row,
        editor.NodeKind::Col, editor.NodeKind::Text, editor.NodeKind::Metric,
        editor.NodeKind::Button, editor.NodeKind::Badge, editor.NodeKind::Divider,
        editor.NodeKind::Meter, editor.NodeKind::Sparkline, editor.NodeKind::HeroCard,
    ]
}

pub fn defaults() -> editor.PluginView { editor.PluginView() }
"#;

fn echo() -> CompiledModule {
    compile_module(ECHO, false).expect("echo module compiles")
}

fn call(module: &CompiledModule, export: &str, args: &[HostValue]) -> HostValue {
    eval_pure_value(&module.program, export, args, Limits::default())
        .unwrap_or_else(|e| panic!("{export}: {e}"))
        .value
}

fn sample_view() -> PluginView {
    let header = UiNode {
        text: "Git".to_owned(),
        face: Face::Accent,
        children: vec![1, 2, 3, 4, 5, 6],
        ..UiNode::new("hdr", NodeKind::Header)
    };
    let spark = UiNode::sparkline(
        "activity",
        "Last 14 days",
        vec![0, 3, -1, 40, i64::MAX],
        "avg 3m/day",
        Face::Accent,
    );
    let hero = UiNode::hero_card("hero", "42h 15m", "12-day streak", Face::Success)
        .with_action(Action::new("open").with_text("wrap"));
    let rule = UiNode::divider("rule");
    let badge = UiNode::badge("dirty", "3 dirty", Face::Warning);
    let meter = UiNode::meter(
        "fuel",
        "Fuel",
        1_200_000,
        2_000_000,
        "1.2M / 2M",
        Face::Success,
    );
    let button = UiNode {
        text: "Refresh".to_owned(),
        detail: "r".to_owned(),
        active: true,
        action: Some(Action::new("refresh")),
        ..UiNode::new("btn", NodeKind::Button)
    };
    PluginView {
        title: "Git".to_owned(),
        mode_name: "git-status".to_owned(),
        lines: vec![
            GenLine {
                text: "Staged changes (1)".to_owned(),
                spans: vec![ProtoSpan {
                    start: 0,
                    end: 18,
                    face: Face::Heading,
                }],
                section: "staged".to_owned(),
                ..GenLine::default()
            },
            GenLine {
                text: "  added  grüße.rs".to_owned(),
                depth: 1,
                section: "staged".to_owned(),
                action: Some(Action::new("visit").with_text("grüße.rs").with_int(-3)),
                ..GenLine::default()
            },
        ],
        panel: UiDocument {
            roots: vec![0],
            nodes: vec![header, button, rule, badge, meter, spark, hero],
            graph_nodes: vec![
                GraphNode {
                    group: "rust".to_owned(),
                    degree: 2,
                    active: true,
                    todo_open: 1,
                    ..GraphNode::new("notes/a", "Note A")
                },
                GraphNode {
                    broken: true,
                    group: "broken".to_owned(),
                    ..GraphNode::new("missing", "missing")
                },
            ],
            graph_edges: vec![GraphEdge {
                broken: true,
                ..GraphEdge::new("notes/a", "missing")
            }],
        },
        keys: BTreeMap::from([
            ("s".to_owned(), Action::new("stage")),
            ("Enter".to_owned(), Action::new("visit")),
        ]),
    }
}

#[test]
fn events_round_trip_through_the_vm() {
    let module = echo();
    let events = [
        (
            PluginEvent::Action(Action::new("jump").with_int(42).with_text("src/lib.rs")),
            "action:jump:42:src/lib.rs",
        ),
        (PluginEvent::Key("ctrl-x".to_owned()), "key:ctrl-x"),
        (PluginEvent::BufferChanged(7), "changed:7"),
        (
            PluginEvent::WorkDone {
                id: "w1".to_owned(),
                payload_json: "{\"ok\":true}".to_owned(),
            },
            "done:w1:{\"ok\":true}",
        ),
    ];
    for (event, expected) in events {
        let back: PluginEvent =
            from_host_value(&call(&module, "echo_event", &[to_host_value(&event)])).unwrap();
        assert_eq!(back, event);
        let described = call(&module, "describe", &[event.to_host_value()]);
        assert_eq!(described, HostValue::String(expected.to_owned()));
    }
}

#[test]
fn views_configs_and_state_round_trip_through_the_vm() {
    let module = echo();
    let view = sample_view();
    let back =
        decode_view(&call(&module, "echo_view", &[view.to_host_value()])).expect("valid view");
    assert_eq!(back, view);

    let mut config = EditorConfig {
        theme: "midnight".to_owned(),
        keymap: "emacs".to_owned(),
        custom_themes: vec![ThemeDef {
            name: "midnight".to_owned(),
            is_light: true,
            bg: "#0b0d12".to_owned(),
            ..ThemeDef::default()
        }],
        agent_command: vec!["codex".to_owned(), "exec".to_owned()],
        ..EditorConfig::default()
    };
    config
        .keybindings
        .insert("space g".to_owned(), "plugin.git_status".to_owned());
    let back: EditorConfig =
        from_host_value(&call(&module, "echo_config", &[config.to_host_value()])).unwrap();
    assert_eq!(back, config);

    let state = StateEnvelope {
        version: 3,
        json: "{\"filter\":\"tasks\"}".to_owned(),
    };
    let back: StateEnvelope =
        from_host_value(&call(&module, "echo_state", &[state.to_host_value()])).unwrap();
    assert_eq!(back, state);

    let request = WorkRequest {
        id: "git_status.refresh".to_owned(),
        kind: "git.status".to_owned(),
        payload_json: "{}".to_owned(),
    };
    let reply: WorkReply =
        from_host_value(&call(&module, "reply", &[request.to_host_value()])).unwrap();
    assert_eq!(
        reply,
        WorkReply {
            id: "git_status.refresh".to_owned(),
            ok: true,
            payload_json: "{}".to_owned(),
        }
    );
}

#[test]
fn enum_variants_and_record_defaults_agree_with_the_interface() {
    let module = echo();
    let faces: Vec<Face> = from_host_value(&call(&module, "every_face", &[])).unwrap();
    assert_eq!(faces, Face::ALL);
    let kinds: Vec<NodeKind> = from_host_value(&call(&module, "every_kind", &[])).unwrap();
    assert_eq!(kinds, NodeKind::ALL);
    let defaults: PluginView = from_host_value(&call(&module, "defaults", &[])).unwrap();
    assert_eq!(defaults, PluginView::default());
}

#[test]
fn decoding_is_strict_and_reports_paths() {
    let mut value = sample_view().to_host_value();
    // Corrupt `lines[0].spans[0].start` to a negative offset.
    if let HostValue::Record { fields, .. } = &mut value
        && let HostValue::List(lines) = &mut fields[2]
        && let HostValue::Record { fields: line, .. } = &mut lines[0]
        && let HostValue::List(spans) = &mut line[1]
        && let HostValue::Record { fields: span, .. } = &mut spans[0]
    {
        span[0] = HostValue::Int(-1);
    }
    let err = PluginView::from_host_value(&value).unwrap_err();
    assert_eq!(err.path, "lines[0].spans[0].start");

    let wrong_type = HostValue::Record {
        type_name: "other.Action".to_owned(),
        fields: Action::new("x").to_host_value().clone_fields(),
    };
    assert!(Action::from_host_value(&wrong_type).is_err());

    let short = HostValue::Record {
        type_name: "editor.Action".to_owned(),
        fields: vec![HostValue::String("x".to_owned())],
    };
    assert!(
        Action::from_host_value(&short)
            .unwrap_err()
            .message
            .contains("expects 3 fields")
    );

    let unknown_face = HostValue::Variant {
        type_name: "editor.Face".to_owned(),
        variant_name: "Blink".to_owned(),
        fields: Vec::new(),
    };
    assert!(Face::from_host_value(&unknown_face).is_err());
}

trait CloneFields {
    fn clone_fields(&self) -> Vec<HostValue>;
}

impl CloneFields for HostValue {
    fn clone_fields(&self) -> Vec<HostValue> {
        match self {
            HostValue::Record { fields, .. } => fields.clone(),
            _ => Vec::new(),
        }
    }
}

#[test]
fn key_bindings_follow_the_cursor_target_rule() {
    let line = Action::new("visit").with_text("src/main.rs");
    let stage = Action::resolve_key_binding(&Action::new("stage"), Some(&line));
    assert_eq!(stage, Action::new("stage").with_text("src/main.rs"));
    let explicit = Action::new("filter").with_text("tasks");
    assert_eq!(
        Action::resolve_key_binding(&explicit, Some(&line)),
        explicit
    );
    assert_eq!(
        Action::resolve_key_binding(&Action::new("refresh"), None),
        Action::new("refresh")
    );
}

// --- Stub host --------------------------------------------------------------------------

#[derive(Default)]
struct StubHost {
    calls: Vec<(String, Vec<HostValue>)>,
}

fn some(s: &str) -> HostValue {
    HostValue::Variant {
        type_name: "Option".to_owned(),
        variant_name: "Some".to_owned(),
        fields: vec![HostValue::String(s.to_owned())],
    }
}

fn none() -> HostValue {
    HostValue::Variant {
        type_name: "Option".to_owned(),
        variant_name: "None".to_owned(),
        fields: Vec::new(),
    }
}

const BUFFER: &[&str] = &[
    "pub struct Parser {",
    "    // TODO: track spans",
    "}",
    "impl Parser {",
    "    pub fn parse(&self) {}",
    "}",
];

impl StubHost {
    fn answer(&mut self, name: &str, args: &[HostValue]) -> HostValue {
        self.calls.push((name.to_owned(), args.to_vec()));
        let text = |s: String| HostValue::String(s);
        match name {
            "editor.buffer_id" => HostValue::Int(1),
            "editor.buffer_kind" => text("code".to_owned()),
            "editor.buffer_path" => text("src/parser.rs".to_owned()),
            "editor.line_count" => HostValue::Int(i64::try_from(BUFFER.len()).unwrap()),
            "editor.cursor_line" => HostValue::Int(4),
            "editor.line_text" => match args.first() {
                Some(HostValue::Int(i)) => usize::try_from(*i)
                    .ok()
                    .and_then(|i| BUFFER.get(i))
                    .map_or_else(none, |l| some(l)),
                _ => none(),
            },
            "editor.symbols_json" => text(
                json_payload(&[
                    SymbolInfo {
                        name: "Parser".to_owned(),
                        kind: "struct".to_owned(),
                        line: 0,
                        depth: 0,
                    },
                    SymbolInfo {
                        name: "parse".to_owned(),
                        kind: "fn".to_owned(),
                        line: 4,
                        depth: 1,
                    },
                ])
                .unwrap(),
            ),
            "editor.diagnostics_json" => text(
                json_payload(&[DiagnosticInfo {
                    path: "src/parser.rs".to_owned(),
                    line: 4,
                    col: 8,
                    severity: DiagnosticSeverity::Warning,
                    message: "unused `self`".to_owned(),
                    source: "rustc".to_owned(),
                }])
                .unwrap(),
            ),
            "editor.git_status_json" => text(
                json_payload(&[
                    GitStatusEntry {
                        path: "src/parser.rs".to_owned(),
                        staged: false,
                        unstaged: true,
                        status: GitFileStatus::Modified,
                    },
                    GitStatusEntry {
                        path: "notes.md".to_owned(),
                        staged: false,
                        unstaged: false,
                        status: GitFileStatus::Untracked,
                    },
                ])
                .unwrap(),
            ),
            "editor.git_diff_json" => text(
                json_payload(&GitDiff {
                    path: "src/parser.rs".to_owned(),
                    lines: vec![
                        "@@ -1 +1 @@".to_owned(),
                        "-old".to_owned(),
                        "+new".to_owned(),
                    ],
                })
                .unwrap(),
            ),
            // Every write succeeds.
            _ => HostValue::Bool(true),
        }
    }
}

fn run(
    module: &CompiledModule,
    host: &mut StubHost,
    export: &str,
    args: &[HostValue],
) -> HostValue {
    let mut linker: Linker<()> = Linker::new();
    for ext in EDITOR_EXTERNS {
        linker.defer(ext.name).expect("defer");
    }
    let inst = linker.instantiate(&module.program).expect("instantiate");
    let mut vm = Vm::new();
    inst.start(&mut vm, export, args, Limits::default())
        .expect("start");
    loop {
        match inst.resume(&mut vm, &mut (), 500).expect("resume") {
            Step::Done(outcome) => return outcome.value,
            Step::Yielded => {}
            Step::HostCall(call) => {
                let name = inst
                    .extern_name(call.extern_idx)
                    .expect("known extern")
                    .to_owned();
                let reply = host.answer(&name, &call.args);
                inst.provide(&mut vm, Ok(reply), 0).expect("provide");
            }
        }
    }
}

fn init_state(module: &CompiledModule) -> StateEnvelope {
    let mut host = StubHost::default();
    let state: StateEnvelope = from_host_value(&run(module, &mut host, "init", &[])).unwrap();
    assert!(host.calls.is_empty(), "init must not call the host");
    state
}

#[test]
fn outline_view_decodes_validates_and_jumps() {
    let module = compile_builtin_plugin("outline", false).unwrap();
    let state = init_state(&module);
    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[state.to_host_value()]))
        .expect("valid view");
    let texts: Vec<&str> = view.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "Outline: src/parser.rs",
            "Symbols (2)",
            "  struct Parser  L1",
            "    fn parse  L5",
            "Tasks (1)",
            "  TODO // TODO: track spans  L2",
        ]
    );
    assert_eq!(view.lines[3].spans[1].face, Face::Accent);
    assert_eq!(view.panel.nodes.len(), 6);

    let jump = view.lines[3].action.clone().expect("jump action");
    let mut host = StubHost::default();
    let next = run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(jump).to_host_value(),
        ],
    );
    assert_eq!(from_host_value::<StateEnvelope>(&next).unwrap(), state);
    let names: Vec<&str> = host.calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["editor.buffer_path", "editor.jump_to"]);
    assert_eq!(
        host.calls[1].1,
        [
            HostValue::String("src/parser.rs".to_owned()),
            HostValue::Int(4)
        ]
    );
}

#[test]
fn diagnostics_view_decodes_and_validates() {
    let module = compile_builtin_plugin("diagnostics", false).unwrap();
    let state = init_state(&module);
    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[state.to_host_value()]))
        .expect("valid view");
    assert_eq!(view.lines[0].text, "Diagnostics: 0 errors, 1 warning");
    assert_eq!(
        view.lines[2].action,
        Some(Action::new("jump").with_int(4).with_text("src/parser.rs"))
    );
    assert_eq!(view.lines[2].spans[0].face, Face::Warning);
}

#[test]
fn git_status_stages_the_line_under_the_cursor() {
    let module = compile_builtin_plugin("git_status", false).unwrap();
    let state = init_state(&module);
    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[state.to_host_value()]))
        .expect("valid view");
    let line = view
        .lines
        .iter()
        .find(|l| l.section == "unstaged" && l.action.is_some())
        .expect("unstaged entry");
    assert_eq!(line.text, "  modified   src/parser.rs");

    // The host resolves `s` against the cursor line, then dispatches the event.
    let action = Action::resolve_key_binding(&view.keys["s"], line.action.as_ref());
    let mut host = StubHost::default();
    run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(action).to_host_value(),
        ],
    );
    let names: Vec<&str> = host.calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "editor.git_stage",
            "editor.set_status",
            "editor.request_work"
        ]
    );
    let request: WorkRequest = from_host_value(&host.calls[2].1[0]).unwrap();
    assert_eq!(request.kind, "git.status");

    // `d` opens the diff preview for the same file.
    let toggle = Action::resolve_key_binding(&view.keys["d"], line.action.as_ref());
    let mut host = StubHost::default();
    let with_diff = run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(toggle).to_host_value(),
        ],
    );
    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[with_diff])).expect("valid view");
    let faces: Vec<Face> = view
        .lines
        .iter()
        .filter(|l| l.section == "diff")
        .map(|l| l.spans[0].face)
        .collect();
    assert_eq!(
        faces,
        [Face::Heading, Face::Accent, Face::DiffDel, Face::DiffAdd]
    );
}
