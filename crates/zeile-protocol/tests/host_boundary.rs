//! Rust values cross the Morrow VM boundary intact, decoding is strict, and real plugin
//! output decodes and validates when driven by a stub host.

use std::collections::BTreeMap;

use morrow::{HostValue, Limits, Linker, Step, Vm, eval_pure_value};
use zeile_protocol::{
    AGENT_PROVIDER_LANES, Action, AgentApproval, AgentProvider, AgentThread, AgentThreads,
    AgentToolCall, AgentTurn, CompiledModule, DiagnosticInfo, DiagnosticSeverity, DirEntry,
    EDITOR_EXTERNS, EditorConfig, FORGE_DETAIL_WORK, FORGE_REFRESH_WORK, Face, ForgeCheckInfo,
    ForgeCommentInfo, ForgeDetailInfo, ForgeDetailRequest, ForgeListInfo, ForgeReviewInfo, GenLine,
    GitDiff, GitFileStatus, GitStatusEntry, GraphEdge, GraphNode, HostCodec, LAYOUT_CANVAS,
    MAX_AGENT_APPROVALS, MAX_AGENT_THREADS, MAX_AGENT_TOOL_CALLS, MAX_AGENT_TURNS, NodeKind,
    PLUGIN_TOTAL_FUEL, PanelLayout, PluginEvent, PluginView, ProtoSpan, StateEnvelope, SymbolInfo,
    TOAST_SEVERITIES, ThemeDef, UiDocument, UiNode, UiToast, WorkReply, WorkRequest,
    compile_builtin_plugin, compile_module, decode_view, from_host_value, json_payload,
    to_host_value, tos_safe_providers,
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
        editor.NodeKind::ListItem, editor.NodeKind::StatLine, editor.NodeKind::Empty,
        editor.NodeKind::Toggle, editor.NodeKind::TextInput, editor.NodeKind::Tabs,
        editor.NodeKind::Tab, editor.NodeKind::Table, editor.NodeKind::TableRow,
        editor.NodeKind::Grid, editor.NodeKind::Progress, editor.NodeKind::Slider,
        editor.NodeKind::Drawing, editor.NodeKind::DrawRect, editor.NodeKind::DrawCircle,
        editor.NodeKind::DrawLine, editor.NodeKind::DrawPath, editor.NodeKind::DrawText,
        editor.NodeKind::Split,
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

#[test]
fn recursive_panels_flatten_before_the_host_boundary() {
    let source = r#"
import editor

pub pure fn nested() -> editor.PluginView {
    let mut branch = editor.UiTree(node: editor.UiNode(id: "deep", kind: editor.NodeKind::Text))
    for i in 0..22 {
        branch = editor.UiTree(node: editor.UiNode(id: "group" + i.to_string(),
            kind: editor.NodeKind::Col, children: [999]), children: [branch])
    }
    let close = editor.UiTree(node: editor.UiNode(id: "close", kind: editor.NodeKind::Button))
    let body = editor.UiTree(node: editor.UiNode(id: "body", kind: editor.NodeKind::Section),
        children: [branch, close])
    let help = editor.UiTree(node: editor.UiNode(id: "help", kind: editor.NodeKind::Text))
    editor.PluginView(title: "Tree", panel: editor.tree_panel("canvas", [body, help]))
}
"#;
    let module = compile_module(source, false).unwrap();
    let panel = decode_view(&call(&module, "nested", &[])).unwrap().panel;
    assert_eq!(panel.nodes.len(), 26);
    assert_eq!(panel.roots, [0, 1]);
    assert_eq!(panel.nodes[1].id, "help");
    assert_eq!(panel.nodes[0].children, [2, 3]);
    assert_eq!(panel.nodes[3].id, "close");
    let mut i = 2;
    for depth in (0..22).rev() {
        assert_eq!(panel.nodes[i].id, format!("group{depth}"));
        i = panel.nodes[i].children[0];
    }
    assert_eq!(panel.nodes[i].id, "deep");
    assert!(panel.nodes[i].children.is_empty());
}

fn sample_view() -> PluginView {
    let header = UiNode {
        text: "Git".to_owned(),
        face: Face::Accent,
        children: vec![1, 2, 3, 4, 5, 6, 7, 8, 9],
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
    let item = UiNode {
        active: true,
        ..UiNode::list_item("row", "grüße.rs", "L32")
            .with_icon("file-rust")
            .with_indent(3)
            .with_action(Action::new("open").with_text("src/grüße.rs"))
    };
    let stat = UiNode::stat_line("stat", "7 symbols · Rust");
    let empty = UiNode::empty_state("none", "folder", "No files", "This folder is empty");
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
            nodes: vec![
                header, button, rule, badge, meter, spark, hero, item, stat, empty,
            ],
            layout: LAYOUT_CANVAS.to_owned(),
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
        source: None,
        language_tools: None,
        surfaces: Vec::new(),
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
    // The fields appended to `UiNode` and `UiDocument` survive the trip.
    assert_eq!(back.panel.panel_layout(), PanelLayout::Canvas);
    let row = &back.panel.nodes[7];
    assert_eq!(
        (row.kind, row.icon.as_str(), row.indent_level(), row.active),
        (NodeKind::ListItem, "file-rust", 3, true)
    );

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
        relative_numbers: true,
        indent_guides: false,
        caret_glide: false,
        whichkey_delay_ms: 450,
        dev_stats: true,
        font_family: "JetBrainsMono Nerd Font".to_owned(),
        ui_font_family: "Inter".to_owned(),
        ligatures: false,
        nerd_font: false,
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
fn data_written_before_the_appended_fields_still_loads() {
    // JSON saved by a host that knew neither `icon`/`indent`, `layout`, nor the new
    // settings decodes to the documented defaults.
    let without = |value: serde_json::Value, keys: &[&str]| {
        let serde_json::Value::Object(mut map) = value else {
            panic!("expected a JSON object");
        };
        for key in keys {
            assert!(map.remove(*key).is_some(), "{key} is serialized");
        }
        serde_json::Value::Object(map)
    };
    let old_node = without(
        serde_json::to_value(UiNode::new("a", NodeKind::Button)).unwrap(),
        &["icon", "indent"],
    );
    let node: UiNode = serde_json::from_value(old_node).expect("old node");
    assert_eq!(node, UiNode::new("a", NodeKind::Button));
    assert_eq!((node.icon.as_str(), node.indent), ("", 0));
    let old_doc = without(
        serde_json::to_value(UiDocument::default()).unwrap(),
        &["layout"],
    );
    let doc: UiDocument = serde_json::from_value(old_doc).expect("old doc");
    assert_eq!(doc.layout, "sidebar");
    assert_eq!(doc, UiDocument::default());
    let old_config = without(
        serde_json::to_value(EditorConfig {
            font_size: 15,
            ..EditorConfig::default()
        })
        .unwrap(),
        &[
            "relative_numbers",
            "indent_guides",
            "caret_glide",
            "whichkey_delay_ms",
            "dev_stats",
            "font_family",
            "ui_font_family",
            "ligatures",
            "nerd_font",
        ],
    );
    let config: EditorConfig = serde_json::from_value(old_config).expect("old config");
    assert_eq!(
        (
            config.font_family.as_str(),
            config.ui_font_family.as_str(),
            config.ligatures,
            config.nerd_font,
        ),
        ("auto", "auto", true, true)
    );
    assert_eq!(
        (
            config.relative_numbers,
            config.indent_guides,
            config.caret_glide,
            config.whichkey_delay_ms,
            config.dev_stats,
        ),
        (false, true, true, 200, false)
    );
    assert_eq!(config.font_size, 15);

    // Toasts and directory listings are plain JSON a host can produce and store.
    let toast = UiToast {
        severity: "warning".to_owned(),
        title: "Could not open file".to_owned(),
        detail: "src/main.rs".to_owned(),
        action_cmd: "plugin.files".to_owned(),
    };
    let json = json_payload(&toast).unwrap();
    assert_eq!(serde_json::from_str::<UiToast>(&json).unwrap(), toast);
    assert!(TOAST_SEVERITIES.contains(&toast.severity.as_str()));
    let entries: Vec<DirEntry> =
        serde_json::from_str(r#"[{"name":"src","path":"src","is_dir":true}]"#).unwrap();
    assert_eq!(entries[0].git_status, "");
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

/// The reviews of the stub repository, as a host builds them from `gh pr list`.
fn forge_list() -> ForgeListInfo {
    ForgeListInfo {
        forge: "github".to_owned(),
        review_noun: "Pull Request".to_owned(),
        cli_name: "gh".to_owned(),
        cli_available: true,
        authenticated: true,
        detail: String::new(),
        reviews: vec![
            ForgeReviewInfo {
                number: 42,
                title: "Add syntax-highlighted diffs".to_owned(),
                author: "alice".to_owned(),
                state: "open".to_owned(),
                source_branch: "feat/diffs".to_owned(),
                target_branch: "main".to_owned(),
                additions: 128,
                deletions: 34,
                review_decision: "approved".to_owned(),
                ci_status: "passing".to_owned(),
                ..ForgeReviewInfo::default()
            },
            ForgeReviewInfo {
                number: 41,
                title: "Fix caret glide on wrapped lines".to_owned(),
                author: "niklas".to_owned(),
                state: "open".to_owned(),
                source_branch: "fix/caret".to_owned(),
                target_branch: "main".to_owned(),
                additions: 12,
                deletions: 3,
                ci_status: "failing".to_owned(),
                mine: true,
                ..ForgeReviewInfo::default()
            },
        ],
    }
}

fn forge_detail() -> ForgeDetailInfo {
    ForgeDetailInfo {
        summary: forge_list().reviews.remove(0),
        body: "Diffs were plain text.\n".to_owned(),
        checks: vec![
            ForgeCheckInfo {
                name: "test".to_owned(),
                status: "passing".to_owned(),
                url: String::new(),
            },
            ForgeCheckInfo {
                name: "clippy".to_owned(),
                status: "failing".to_owned(),
                url: String::new(),
            },
        ],
        comments: vec![ForgeCommentInfo {
            author: "bob".to_owned(),
            body: "Nice.".to_owned(),
            path: "src/diff.rs".to_owned(),
            line: 41,
        }],
        file_count: 4,
    }
}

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
            "editor.list_dir" => match args.first() {
                Some(HostValue::String(path)) if path.is_empty() => text(
                    json_payload(&[
                        DirEntry {
                            name: "src".to_owned(),
                            path: "src".to_owned(),
                            is_dir: true,
                            git_status: String::new(),
                        },
                        DirEntry {
                            name: "notes.md".to_owned(),
                            path: "notes.md".to_owned(),
                            is_dir: false,
                            git_status: "untracked".to_owned(),
                        },
                    ])
                    .unwrap(),
                ),
                Some(HostValue::String(path)) if path == "src" => text(
                    json_payload(&[DirEntry {
                        name: "parser.rs".to_owned(),
                        path: "src/parser.rs".to_owned(),
                        is_dir: false,
                        git_status: "modified".to_owned(),
                    }])
                    .unwrap(),
                ),
                _ => text("[]".to_owned()),
            },
            "editor.forge_list_json" => text(json_payload(&forge_list()).unwrap()),
            "editor.forge_detail_json" => match args.first() {
                Some(HostValue::Int(42)) => text(json_payload(&forge_detail()).unwrap()),
                _ => text(String::new()),
            },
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

    // The panel carries the same tree as clickable rows, not just a count.
    let rows: Vec<&UiNode> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::ListItem)
        .collect();
    let seen: Vec<(&str, &str, &str, usize, bool)> = rows
        .iter()
        .map(|n| {
            (
                n.text.as_str(),
                n.icon.as_str(),
                n.detail.as_str(),
                n.indent_level(),
                n.active,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("Parser", "struct", "L1", 0, false),
            // The cursor (line 4) is on `parse`.
            ("parse", "function", "L5", 1, true),
            ("// TODO: track spans", "circle", "L2", 0, false),
        ]
    );
    assert_eq!(rows[1].action, Some(Action::new("jump").with_int(4)));
    let stat = view
        .panel
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::StatLine)
        .expect("summary line");
    assert_eq!(stat.text, "2 symbols · 1 task · Rust");
    assert!(view.panel.nodes.iter().all(|n| n.kind != NodeKind::Metric));
    assert_eq!(view.panel.panel_layout(), PanelLayout::Sidebar);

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
fn files_view_decodes_validates_and_opens_files() {
    let module = compile_builtin_plugin("files", false).unwrap();
    let state = init_state(&module);

    // Expanding a folder is pure state: no host call.
    let mut host = StubHost::default();
    let toggled = run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(Action::new("files:toggle:src")).to_host_value(),
        ],
    );
    assert!(host.calls.is_empty());

    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[toggled])).expect("valid view");
    let listed: Vec<&HostValue> = host
        .calls
        .iter()
        .filter(|(name, _)| name == "editor.list_dir")
        .map(|(_, args)| &args[0])
        .collect();
    assert_eq!(
        listed,
        [
            &HostValue::String(String::new()),
            &HostValue::String("src".to_owned())
        ]
    );
    let rows: Vec<(&str, &str, &str, usize, bool)> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::ListItem)
        .map(|n| {
            (
                n.text.as_str(),
                n.icon.as_str(),
                n.detail.as_str(),
                n.indent_level(),
                n.active,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("src", "folder-open", "", 0, false),
            // The stub's open buffer is `src/parser.rs`.
            ("parser.rs", "file-rust", "M", 1, true),
            ("notes.md", "file-md", "?", 0, false),
        ]
    );
    let stat = view
        .panel
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::StatLine)
        .expect("summary line");
    assert_eq!(stat.text, "3 entries · 2 changed");

    // Clicking a file row opens exactly that file.
    let open = view
        .panel
        .nodes
        .iter()
        .find(|n| n.text == "parser.rs")
        .and_then(|n| n.action.clone())
        .expect("open action");
    let mut host = StubHost::default();
    let _ = run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(open).to_host_value(),
        ],
    );
    assert_eq!(
        host.calls,
        [(
            "editor.open_file".to_owned(),
            vec![HostValue::String("src/parser.rs".to_owned())]
        )]
    );
}

#[test]
fn forge_reviews_view_decodes_validates_and_reviews() {
    let module = compile_builtin_plugin("forge_reviews", false).unwrap();
    let state = init_state(&module);

    // The Rust mirrors serialize into exactly what the Morrow records decode.
    let mut host = StubHost::default();
    let view = decode_view(&run(&module, &mut host, "view", &[state.to_host_value()]))
        .expect("valid view");
    let asked: Vec<&str> = host.calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(asked, ["editor.forge_list_json"]);
    assert_eq!(view.title, "Pull Requests");
    let rows: Vec<(&str, &str, &str, bool)> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::ListItem)
        .map(|n| {
            (
                n.text.as_str(),
                n.icon.as_str(),
                n.detail.as_str(),
                n.active,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "#42 Add syntax-highlighted diffs",
                "check",
                "@alice \u{b7} +128 -34 \u{b7} \u{2713}",
                false
            ),
            (
                "#41 Fix caret glide on wrapped lines",
                "alert",
                "@niklas \u{b7} +12 -3 \u{b7} CI \u{2717}",
                false
            ),
        ]
    );
    let stat = view
        .panel
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::StatLine)
        .expect("stat line");
    assert_eq!(stat.text, "2 open \u{b7} 1 approved \u{b7} GitHub (gh)");

    // `Enter` is unbound, so the host runs the action of the line under the cursor: on a
    // row it selects that review and asks for its detail.
    let line = view
        .lines
        .iter()
        .find(|l| l.section == "reviews")
        .expect("review line");
    assert!(!view.keys.contains_key("Enter"));
    let select = line.action.clone().expect("review lines are actions");
    assert_eq!(select, Action::new("forge:select").with_int(42));
    let mut host = StubHost::default();
    let selected = run(
        &module,
        &mut host,
        "update",
        &[
            state.to_host_value(),
            PluginEvent::Action(select).to_host_value(),
        ],
    );
    let names: Vec<&str> = host.calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["editor.request_work"]);
    let request: WorkRequest = from_host_value(&host.calls[0].1[0]).unwrap();
    assert_eq!(request.kind, FORGE_DETAIL_WORK);
    assert_eq!(
        serde_json::from_str::<ForgeDetailRequest>(&request.payload_json).unwrap(),
        ForgeDetailRequest { number: 42 }
    );

    // The detail section reads the loaded review and offers the quick actions.
    let mut host = StubHost::default();
    let view = decode_view(&run(
        &module,
        &mut host,
        "view",
        std::slice::from_ref(&selected),
    ))
    .expect("valid view");
    assert_eq!(
        host.calls.last().unwrap(),
        &(
            "editor.forge_detail_json".to_owned(),
            vec![HostValue::Int(42)]
        )
    );
    let (_, branch) = view
        .panel
        .node_by_id("forge.detail.branch")
        .expect("branch row");
    assert_eq!(branch.text, "feat/diffs \u{2192} main");
    let badges: Vec<&str> = view
        .panel
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Badge)
        .map(|n| n.text.as_str())
        .collect();
    assert_eq!(badges, ["Approved", "1 failed", "1 passed"]);
    let actions: Vec<Action> = ["checkout", "approve", "workbench"]
        .iter()
        .map(|id| {
            let (_, node) = view
                .panel
                .node_by_id(&format!("forge.detail.{id}"))
                .expect("detail button");
            assert_eq!(node.kind, NodeKind::Button);
            node.action.clone().expect("button action")
        })
        .collect();
    assert_eq!(
        actions,
        [
            Action::new("forge:checkout:42"),
            Action::new("forge:approve:42"),
            Action::new("forge:open_workbench").with_int(42),
        ]
    );

    // Approving sends the verdict, then a toast.
    let mut host = StubHost::default();
    let after = run(
        &module,
        &mut host,
        "update",
        &[
            selected.clone(),
            PluginEvent::Action(actions[1].clone()).to_host_value(),
        ],
    );
    assert_eq!(after, selected);
    let names: Vec<&str> = host.calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "editor.forge_review",
            "editor.forge_list_json",
            "editor.notify"
        ]
    );
    assert_eq!(
        host.calls[0].1,
        [
            HostValue::Int(42),
            HostValue::String("approve".to_owned()),
            HostValue::String(String::new()),
        ]
    );
    assert_eq!(
        host.calls[2].1[..2],
        [
            HostValue::String("info".to_owned()),
            HostValue::String("Approving #42\u{2026}".to_owned()),
        ]
    );

    // `c` on the second row checks that review out; `r` asks for a fresh list.
    let second = view
        .lines
        .iter()
        .filter(|l| l.section == "reviews")
        .nth(1)
        .expect("second review line");
    let checkout = Action::resolve_key_binding(&view.keys["c"], second.action.as_ref());
    let mut host = StubHost::default();
    run(
        &module,
        &mut host,
        "update",
        &[
            selected.clone(),
            PluginEvent::Action(checkout).to_host_value(),
        ],
    );
    assert_eq!(
        host.calls[0],
        ("editor.forge_checkout".to_owned(), vec![HostValue::Int(41)])
    );
    let mut host = StubHost::default();
    run(
        &module,
        &mut host,
        "update",
        &[
            selected,
            PluginEvent::Action(view.keys["r"].clone()).to_host_value(),
        ],
    );
    let request: WorkRequest = from_host_value(&host.calls[0].1[0]).unwrap();
    assert_eq!(request.kind, FORGE_REFRESH_WORK);
}

#[test]
fn a_host_without_a_forge_tool_sends_a_list_the_panel_reads() {
    // `ForgeListInfo::default()` is what a host answers before it has detected anything.
    // Morrow rejects a payload that lacks a field, so the default must carry them all.
    let source = r#"
import editor

pub fn probe(list_json: String, detail_json: String) -> String {
    let list: Result<editor.ForgeList, String> = list_json.parse_json()
    let detail: Result<editor.ForgeDetail, String> = detail_json.parse_json()
    match list {
        Ok(l) => match detail {
            Ok(d) => "ok:" + l.reviews.len().to_string() + ":" + l.cli_available.to_string() + ":" + d.summary.number.to_string(),
            Err(e) => "detail: " + e,
        },
        Err(e) => "list: " + e,
    }
}
"#;
    let module = compile_module(source, false).expect("compiles");
    let probe = |list: String, detail: String| {
        call(
            &module,
            "probe",
            &[HostValue::String(list), HostValue::String(detail)],
        )
    };
    assert_eq!(
        probe(
            json_payload(&ForgeListInfo::default()).unwrap(),
            json_payload(&ForgeDetailInfo::default()).unwrap(),
        ),
        HostValue::String("ok:0:false:0".to_owned())
    );
    assert_eq!(
        probe(
            json_payload(&forge_list()).unwrap(),
            json_payload(&forge_detail()).unwrap(),
        ),
        HostValue::String("ok:2:true:42".to_owned())
    );
    // A host that drops a field gets an error it can see, not a silently empty panel.
    let HostValue::String(error) = probe(
        r#"{"forge":"github","reviews":[]}"#.to_owned(),
        json_payload(&ForgeDetailInfo::default()).unwrap(),
    ) else {
        panic!("probe returns a string");
    };
    assert!(error.starts_with("list: "), "{error}");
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

#[test]
fn agent_threads_and_providers_from_the_host_decode_in_plugins() {
    // Morrow rejects a payload that lacks a field, so every Rust default must carry them all.
    let source = r#"
import editor

pub fn probe(threads_json: String, providers_json: String) -> String {
    let threads: Result<editor.AgentThreads, String> = threads_json.parse_json()
    let providers: Result<List<editor.AgentProvider>, String> = providers_json.parse_json()
    match threads {
        Ok(t) => match providers {
            Ok(p) => {
                let approvals = t.threads.fold(0, |acc, x| acc + x.pending_approvals.len())
                let tools = t.threads.fold(0, |acc, x| acc + x.turns.fold(0, |n, turn| n + turn.tool_calls.len()))
                "ok:" + t.threads.len().to_string() + ":" + approvals.to_string() + ":" + tools.to_string() + ":" + p.len().to_string()
            },
            Err(e) => "providers: " + e,
        },
        Err(e) => "threads: " + e,
    }
}
"#;
    let module = compile_module(source, false).expect("compiles");
    // Decoding the largest payload a host may send fits the plugin fuel budget.
    let limits = Limits {
        fuel: PLUGIN_TOTAL_FUEL,
        ..Limits::default()
    };
    let probe = |threads: String, providers: String| {
        eval_pure_value(
            &module.program,
            "probe",
            &[HostValue::String(threads), HostValue::String(providers)],
            limits,
        )
        .unwrap_or_else(|e| panic!("probe: {e}"))
        .value
    };
    assert_eq!(
        probe(
            json_payload(&AgentThreads::default()).unwrap(),
            json_payload(&Vec::<AgentProvider>::new()).unwrap(),
        ),
        HostValue::String("ok:0:0:0:0".to_owned())
    );

    let turn = AgentTurn {
        tool_calls: vec![AgentToolCall::default(); 9],
        ..AgentTurn::default()
    };
    let thread = AgentThread {
        id: "th".to_owned(),
        turns: vec![turn; 30],
        pending_approvals: vec![AgentApproval::default(); 12],
        ..AgentThread::default()
    };
    let big = AgentThreads {
        active_thread_id: "th".to_owned(),
        threads: vec![thread; 60],
    };
    let capped = big.capped();
    assert_eq!(capped.threads.len(), MAX_AGENT_THREADS);
    assert!(capped.threads.iter().all(|t| {
        t.turns.len() == MAX_AGENT_TURNS
            && t.pending_approvals.len() == MAX_AGENT_APPROVALS
            && t.turns
                .iter()
                .all(|turn| turn.tool_calls.len() == MAX_AGENT_TOOL_CALLS)
    }));
    let providers = tos_safe_providers(
        [
            "Official CLI",
            "Open ACP",
            "Official API",
            "Local",
            "Browser session",
            "official cli",
        ]
        .into_iter()
        .map(|lane| AgentProvider {
            id: lane.to_lowercase(),
            lane: lane.to_owned(),
            ..AgentProvider::default()
        }),
    );
    assert_eq!(
        providers
            .iter()
            .map(|p| p.lane.as_str())
            .collect::<Vec<_>>(),
        AGENT_PROVIDER_LANES
    );
    assert!(providers.iter().all(AgentProvider::is_tos_safe_lane));
    let expected = format!(
        "ok:{MAX_AGENT_THREADS}:{}:{}:4",
        MAX_AGENT_THREADS * MAX_AGENT_APPROVALS,
        MAX_AGENT_THREADS * MAX_AGENT_TURNS * MAX_AGENT_TOOL_CALLS
    );
    assert_eq!(
        probe(
            json_payload(&capped).unwrap(),
            json_payload(&providers).unwrap()
        ),
        HostValue::String(expected)
    );
    // A host that drops a field gets an error it can see, not a silently empty panel.
    let HostValue::String(error) = probe(r#"{"threads":[]}"#.to_owned(), "[]".to_owned()) else {
        panic!("probe returns a string");
    };
    assert!(error.starts_with("threads: "), "{error}");
}

#[test]
fn nested_morrow_components_rebase_local_indices_without_changing_actions() {
    let source = r#"
import editor
pub pure fn build() -> editor.PluginView {
    let tools = editor.section("section", "Review", [
        editor.row("actions", [
            editor.button("accept", "Accept", editor.Action(name: "pick", int_arg: 3)),
            editor.button("skip", "Skip", editor.Action(name: "skip")),
        ]),
        editor.group(editor.UiNode(id: "details", kind: editor.NodeKind::Grid, value: 2), [
            editor.leaf(editor.UiNode(id: "status", kind: editor.NodeKind::Badge, text: "Ready")),
        ]),
    ])
    editor.PluginView(title: "Review", panel: editor.panel("canvas", [
        editor.leaf(editor.UiNode(id: "header", kind: editor.NodeKind::Header, text: "Notes")),
        tools,
        editor.button("close", "Finish", editor.Action(name: "done")),
    ]))
}
pub pure fn invalid() -> editor.PluginView {
    let b = editor.button("repeated", "Test", editor.Action(name: "test"))
    editor.PluginView(title: "Oops", panel: editor.panel("sidebar", [b, b]))
}
"#;
    let module = compile_module(source, false).unwrap();
    let panel = decode_view(&call(&module, "build", &[])).unwrap().panel;
    assert_eq!(panel.layout, "canvas");
    assert_eq!(panel.roots, [0, 1, 7]);
    assert_eq!(panel.nodes[1].children, [2, 5]);
    assert_eq!(panel.nodes[2].children, [3, 4]);
    assert_eq!(panel.nodes[3].action, Some(Action::new("pick").with_int(3)));
    assert_eq!(panel.nodes[5].children, [6]);
    assert_eq!(panel.nodes[5].value, 2);
    assert!(decode_view(&call(&module, "invalid", &[])).is_err());
}

#[test]
fn nested_split_helpers_cross_the_boundary_and_parse_resize_weights() {
    let source = r#"
import editor
pub pure fn build() -> editor.PluginView {
    let side = editor.split_column("side", [
        editor.leaf(editor.UiNode(id: "files", kind: editor.NodeKind::Text, text: "Files")),
        editor.leaf(editor.UiNode(id: "outline", kind: editor.NodeKind::Text, text: "Outline")),
    ])
    let main = editor.split_row("main", [
        side,
        editor.leaf(editor.UiNode(id: "body", kind: editor.NodeKind::Text, text: "Body")),
    ])
    let sized = editor.split_size(editor.split_weights(main, [250, 750]), 420, 64)
    let wired = editor.split_on_resize(sized, editor.Action(name: "resize"))
    editor.PluginView(title: "Split", panel: editor.panel("canvas", [wired]))
}
pub pure fn weights(raw: String) -> List<Int> { editor.parse_split_weights(raw) }
"#;
    let module = compile_module(source, false).unwrap();
    let panel = decode_view(&call(&module, "build", &[])).unwrap().panel;
    assert_eq!(panel.validate(), Ok(()));
    let (_, main) = panel.node_by_id("main").unwrap();
    assert_eq!(main.kind, NodeKind::Split);
    assert_eq!(main.value, 0);
    assert_eq!(main.values, [250, 750]);
    assert_eq!(main.indent, 420);
    assert_eq!(main.max, 64);
    assert_eq!(main.action, Some(Action::new("resize")));
    assert_eq!(main.children.len(), 2);
    let side = &panel.nodes[main.children[0]];
    assert_eq!(
        (side.id.as_str(), side.kind, side.value),
        ("side", NodeKind::Split, 1)
    );
    assert_eq!(side.children.len(), 2);

    let parse = |raw: &str| {
        let value = call(&module, "weights", &[HostValue::String(raw.to_owned())]);
        <Vec<i64>>::from_host_value(&value).unwrap()
    };
    assert_eq!(parse("300,700"), [300, 700]);
    assert_eq!(parse(" 200, 300 ,500"), [200, 300, 500]);
    for bad in ["", "500", "0,1000", "a,b", "1,2,3,4,5,6,7,8,9", "10001,1"] {
        assert!(parse(bad).is_empty(), "{bad:?}");
    }
    // The host's encoding of a resize parses back unchanged.
    let encoded = UiNode::split_weights_text(&[0.25, 0.75]);
    assert_eq!(parse(&encoded), [250, 750]);
}
