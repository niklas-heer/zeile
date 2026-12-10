//! End-to-end tests: LSP over in-process pipes and a real subprocess, and the
//! `ServiceHub` driving every worker.

use std::io::{BufReader, PipeReader, PipeWriter};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zeile_core::{
    BufferId, ByteOffset, ChangeSet, DocumentText, Edit, LanguageId, Revision, Utf16Pos,
};
use zeile_services::{
    GitOp, GutterChange, LspClient, LspEvent, LspServerConfig, LspTextEdit, ServiceHub,
    ServiceHubConfig, ServiceReply, SyntaxTokenKind, path_to_uri, read_rpc_message,
    write_rpc_message,
};

// ----- helpers --------------------------------------------------------------

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "zeile-services-it-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("mkdir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, contents: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, contents).expect("write");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn have(cmd: &str) -> bool {
    Command::new(cmd).arg("--version").output().is_ok()
}

fn wait_event(client: &LspClient, mut pred: impl FnMut(&LspEvent) -> bool) -> LspEvent {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(e) = client.recv_event_timeout(Duration::from_millis(100))
            && pred(&e)
        {
            return e;
        }
    }
    panic!("timed out waiting for LSP event");
}

// ----- in-process mock server -----------------------------------------------

/// A scripted LSP server. Returns the methods it received, in order.
fn mock_server(input: PipeReader, mut output: PipeWriter) -> Vec<String> {
    let mut reader = BufReader::new(input);
    let mut seen = Vec::new();
    let mut held_hover: Option<Value> = None;
    let send = |w: &mut PipeWriter, mut v: Value| {
        v["jsonrpc"] = json!("2.0");
        write_rpc_message(w, &v).expect("server write");
    };
    while let Ok(Some(msg)) = read_rpc_message(&mut reader) {
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("<response>")
            .to_owned();
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        seen.push(method.clone());
        match method.as_str() {
            "initialize" => {
                send(
                    &mut output,
                    json!({"id": id, "result": {"capabilities": {
                        "hoverProvider": true, "definitionProvider": true, "textDocumentSync": 1
                    }}}),
                );
            }
            "initialized" => {
                // Exercise a server→client request.
                send(
                    &mut output,
                    json!({"id": "cfg-1", "method": "workspace/configuration",
                    "params": {"items": [{"section": "mock"}]}}),
                );
            }
            "<response>" => {
                assert_eq!(msg["id"], json!("cfg-1"));
                assert_eq!(msg["result"], json!([null]));
            }
            "textDocument/didOpen" => {
                let uri = params["textDocument"]["uri"].clone();
                send(
                    &mut output,
                    json!({"method": "textDocument/publishDiagnostics", "params": {
                        "uri": uri, "diagnostics": [{
                            "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}},
                            "severity": 1, "message": "unused thing", "source": "mock"
                        }]
                    }}),
                );
            }
            "textDocument/hover" => {
                let line = params["position"]["line"].as_u64().unwrap_or(0);
                let ch = params["position"]["character"].as_u64().unwrap_or(0);
                let reply = json!({"id": id, "result": {"contents": {
                    "kind": "markdown", "value": format!("**hover** {line}:{ch}")
                }}});
                if line == 99 {
                    held_hover = Some(reply); // answered only after cancellation
                } else {
                    send(&mut output, reply);
                }
            }
            "$/cancelRequest" => {
                if let Some(reply) = held_hover.take() {
                    send(&mut output, reply);
                }
            }
            "textDocument/definition" => {
                let uri = params["textDocument"]["uri"].clone();
                send(
                    &mut output,
                    json!({"id": id, "result": {"uri": uri, "range": {
                        "start": {"line": 5, "character": 2}, "end": {"line": 5, "character": 6}
                    }}}),
                );
            }
            "textDocument/completion" => {
                send(
                    &mut output,
                    json!({"id": id, "result": [
                        {"label": "push", "kind": 2, "detail": "fn push(&mut self)",
                         "textEdit": {
                            "range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 3}},
                            "newText": "push(item)"
                         },
                         "additionalTextEdits": [{
                            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                            "newText": "use std::vec::Vec;\n"
                         }]}
                    ]}),
                );
            }
            "textDocument/rename" => {
                let uri = params["textDocument"]["uri"].clone();
                let mut changes = serde_json::Map::new();
                changes.insert(uri.as_str().unwrap_or_default().to_owned(), json!([{
                    "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}},
                    "newText": params["newName"].clone()
                }]));
                send(
                    &mut output,
                    json!({"id": id, "result": {"changes": changes}}),
                );
            }
            "textDocument/formatting" => {
                send(
                    &mut output,
                    json!({"id": id, "result": [{
                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}},
                        "newText": "fn"
                    }]}),
                );
            }
            "textDocument/didClose" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                if uri.ends_with("/zeile-test-die") {
                    // Simulate a crash: close the output.
                    seen.push("crash".into());
                    break;
                }
                seen.push(format!("didClose {uri}"));
            }
            "shutdown" => send(&mut output, json!({"id": id, "result": null})),
            "exit" => break,
            _ => {}
        }
    }
    seen
}

fn connect_mock(root: &Path) -> (LspClient, thread::JoinHandle<Vec<String>>) {
    let (client_read, server_write) = std::io::pipe().expect("pipe");
    let (server_read, client_write) = std::io::pipe().expect("pipe");
    let server = thread::spawn(move || mock_server(server_read, server_write));
    let config = LspServerConfig {
        command: "mock".into(),
        args: Vec::new(),
        root_uri: path_to_uri(root),
    };
    let client = LspClient::connect(client_read, client_write, config, None).expect("connect");
    (client, server)
}

#[test]
fn lsp_round_trip_over_in_process_pipes() {
    let root = Path::new("/ws");
    let file = Path::new("/ws/src/main.rs");
    let (mut client, server) = connect_mock(root);

    // Sent before the handshake completes: held back, then flushed in order.
    client.did_open(file, "rust", 1, "fn main() {}\n");
    assert_eq!(wait_event(&client, |_| true), LspEvent::Initialized);
    assert!(client.is_initialized());

    let diag = wait_event(&client, |e| matches!(e, LspEvent::Diagnostics { .. }));
    let LspEvent::Diagnostics { path, items } = diag else {
        unreachable!()
    };
    assert_eq!(path, "/ws/src/main.rs");
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].line, items[0].col, items[0].end_col), (0, 3, 7));
    assert_eq!(items[0].severity, "error");
    assert_eq!(items[0].message, "unused thing");
    assert_eq!(items[0].source, "mock");

    // A cancelled request's late reply is dropped.
    let cancelled = client.request_hover(
        file,
        Utf16Pos {
            line: 99,
            character: 0,
        },
    );
    client.cancel_request(cancelled);

    let hover_id = client.request_hover(
        file,
        Utf16Pos {
            line: 0,
            character: 4,
        },
    );
    assert_ne!(hover_id, cancelled);
    let hover = wait_event(&client, |e| matches!(e, LspEvent::Hover { .. }));
    assert_eq!(
        hover,
        LspEvent::Hover {
            request_id: hover_id,
            markdown: "**hover** 0:4".into()
        }
    );

    let def_id = client.request_definition(
        file,
        Utf16Pos {
            line: 0,
            character: 4,
        },
    );
    let def = wait_event(&client, |e| matches!(e, LspEvent::Definition { .. }));
    let LspEvent::Definition {
        request_id,
        locations,
    } = def
    else {
        unreachable!()
    };
    assert_eq!(request_id, def_id);
    assert_eq!(locations.len(), 1);
    assert_eq!(
        (
            locations[0].path.as_str(),
            locations[0].line,
            locations[0].col
        ),
        ("/ws/src/main.rs", 5, 2)
    );

    let comp_id = client.request_completion(
        file,
        Utf16Pos {
            line: 0,
            character: 1,
        },
    );
    let LspEvent::Completion { request_id, items } =
        wait_event(&client, |e| matches!(e, LspEvent::Completion { .. }))
    else {
        unreachable!()
    };
    assert_eq!(request_id, comp_id);
    assert_eq!(
        (items[0].label.as_str(), items[0].kind.as_str()),
        ("push", "method")
    );
    assert_eq!(items[0].insert_text, "push(item)");
    assert_eq!(
        items[0].text_edit,
        Some(LspTextEdit {
            start_line: 0,
            start_char: 1,
            end_line: 0,
            end_char: 3,
            new_text: "push(item)".into()
        })
    );
    assert_eq!(
        items[0].additional_text_edits,
        vec![LspTextEdit {
            start_line: 0,
            start_char: 0,
            end_line: 0,
            end_char: 0,
            new_text: "use std::vec::Vec;\n".into()
        }]
    );

    let ren_id = client.request_rename(
        file,
        Utf16Pos {
            line: 0,
            character: 4,
        },
        "start",
    );
    let LspEvent::Rename {
        request_id,
        edits_by_path,
    } = wait_event(&client, |e| matches!(e, LspEvent::Rename { .. }))
    else {
        unreachable!()
    };
    assert_eq!(request_id, ren_id);
    assert_eq!(edits_by_path["/ws/src/main.rs"][0].new_text, "start");

    let fmt_id = client.request_formatting(file, 4, true);
    let LspEvent::Formatting {
        request_id,
        path,
        edits,
    } = wait_event(&client, |e| matches!(e, LspEvent::Formatting { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        (request_id, path.as_str(), edits.len()),
        (fmt_id, "/ws/src/main.rs", 1)
    );

    client.did_change(file, 2, "fn start() {}\n");
    client.did_save(file, None);
    client.shutdown();
    let seen = server.join().expect("server");
    assert_eq!(
        &seen[..4],
        [
            "initialize",
            "initialized",
            "textDocument/didOpen",
            "<response>"
        ]
    );
    for m in [
        "$/cancelRequest",
        "textDocument/didChange",
        "textDocument/didSave",
        "shutdown",
    ] {
        assert!(
            seen.iter().any(|s| s == m),
            "server never saw {m}: {seen:?}"
        );
    }
    assert_eq!(seen.last().map(String::as_str), Some("exit"));
    // The cancelled hover's late reply never surfaced.
    assert!(
        client
            .try_recv_events()
            .iter()
            .all(|e| !matches!(e, LspEvent::Hover { .. }))
    );
}

const PY_SERVER: &str = r#"
import sys, json
inp, out = sys.stdin.buffer, sys.stdout.buffer
def read():
    headers = {}
    while True:
        line = inp.readline()
        if not line:
            return None
        line = line.decode().strip()
        if not line:
            break
        k, v = line.split(':', 1)
        headers[k.strip().lower()] = v.strip()
    return json.loads(inp.read(int(headers['content-length'])))
def send(msg):
    msg['jsonrpc'] = '2.0'
    body = json.dumps(msg).encode()
    out.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    out.flush()
while True:
    m = read()
    if m is None:
        break
    meth, mid = m.get('method'), m.get('id')
    if meth == 'initialize':
        send({'id': mid, 'result': {'capabilities': {'hoverProvider': True, 'definitionProvider': True}}})
    elif meth == 'textDocument/didOpen':
        send({'method': 'textDocument/publishDiagnostics', 'params': {
            'uri': m['params']['textDocument']['uri'],
            'diagnostics': [{'range': {'start': {'line': 1, 'character': 4}, 'end': {'line': 1, 'character': 9}},
                             'severity': 2, 'message': 'py warning', 'source': 'mockpy'}]}})
    elif meth == 'textDocument/hover':
        p = m['params']['position']
        send({'id': mid, 'result': {'contents': {'kind': 'markdown', 'value': 'py hover %d:%d' % (p['line'], p['character'])}}})
    elif meth == 'textDocument/definition':
        send({'id': mid, 'result': [{'uri': m['params']['textDocument']['uri'],
              'range': {'start': {'line': 7, 'character': 1}, 'end': {'line': 7, 'character': 2}}}]})
    elif meth == 'shutdown':
        send({'id': mid, 'result': None})
    elif meth == 'exit':
        break
    elif mid is not None:
        send({'id': mid, 'result': None})
"#;

#[test]
fn lsp_round_trip_with_real_stdio_subprocess() {
    if !have("python3") {
        eprintln!("skipping: python3 not installed");
        return;
    }
    let dir = TempDir::new("pylsp");
    dir.write("server.py", PY_SERVER);
    let file = dir.path().join("a b.py");
    let mut client = LspClient::spawn(LspServerConfig {
        command: "python3".into(),
        args: vec![
            "-I".into(),
            "-u".into(),
            dir.path().join("server.py").to_string_lossy().into_owned(),
        ],
        root_uri: path_to_uri(dir.path()),
    })
    .expect("spawn");
    client.did_open(&file, "python", 1, "x = 1\nprint(x)\n");
    assert_eq!(wait_event(&client, |_| true), LspEvent::Initialized);
    let LspEvent::Diagnostics { path, items } =
        wait_event(&client, |e| matches!(e, LspEvent::Diagnostics { .. }))
    else {
        unreachable!()
    };
    assert_eq!(PathBuf::from(path), file);
    assert_eq!(
        (items[0].severity.as_str(), items[0].message.as_str()),
        ("warning", "py warning")
    );

    let id = client.request_hover(
        &file,
        Utf16Pos {
            line: 1,
            character: 2,
        },
    );
    assert_eq!(
        wait_event(&client, |e| matches!(e, LspEvent::Hover { .. })),
        LspEvent::Hover {
            request_id: id,
            markdown: "py hover 1:2".into()
        }
    );
    let id = client.request_definition(
        &file,
        Utf16Pos {
            line: 1,
            character: 6,
        },
    );
    let LspEvent::Definition {
        request_id,
        locations,
    } = wait_event(&client, |e| matches!(e, LspEvent::Definition { .. }))
    else {
        unreachable!()
    };
    assert_eq!(request_id, id);
    assert_eq!(PathBuf::from(&locations[0].path), file);
    assert_eq!((locations[0].line, locations[0].col), (7, 1));

    let start = Instant::now();
    client.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "graceful shutdown took {:?}",
        start.elapsed()
    );
    assert!(wait_event(&client, |e| matches!(e, LspEvent::Exited)) == LspEvent::Exited);
    assert!(client.has_exited());
}

#[test]
fn lsp_spawn_failure_is_an_error() {
    let err = LspClient::spawn(LspServerConfig {
        command: "zeile-no-such-language-server".into(),
        args: Vec::new(),
        root_uri: "file:///".into(),
    })
    .expect_err("must fail");
    assert!(err.contains("zeile-no-such-language-server"), "{err}");
}

// ----- service hub ----------------------------------------------------------

fn collect_until(
    hub: &mut ServiceHub,
    all: &mut Vec<ServiceReply>,
    mut done: impl FnMut(&[ServiceReply]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        all.extend(hub.poll_replies());
        if done(all) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out; replies so far: {all:#?}");
}

#[test]
fn service_hub_end_to_end() {
    let dir = TempDir::new("hub");
    let root = dir.path().to_path_buf();
    let src = "fn main() {\n    let x = 1;\n}\n";
    dir.write("src/main.rs", src);
    dir.write("README.md", "# Demo\n- [ ] ship it\n");
    let git_ok = have("git");
    if git_ok {
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.name", "Zeile Test"]);
        git(&root, &["config", "user.email", "zeile@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.hooksPath", "/dev/null"]);
        git(&root, &["add", "--all"]);
        git(&root, &["commit", "--quiet", "-m", "init"]);
    }

    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let mut config = ServiceHubConfig::new(&root);
    config.waker = Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let mut hub = ServiceHub::new(config);
    let mut replies = Vec::new();

    // Syntax: open, edit incrementally, then query at the new revision.
    let buf = BufferId(1);
    let mut doc = DocumentText::from(src);
    hub.syntax_open(buf, Revision(1), LanguageId::Rust, &doc);
    let changes = ChangeSet::new(vec![Edit::insert(
        ByteOffset(src.len()),
        "\nfn helper() -> u8 { 7 }\n",
    )])
    .expect("cs");
    let ts_edits = changes.apply(&mut doc).expect("apply");
    hub.syntax_edit(buf, Revision(2), ts_edits, &doc);
    hub.request_highlights(buf, 0..doc.line_count());
    hub.request_symbols(buf);
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| matches!(x, ServiceReply::Symbols { .. }))
            && r.iter()
                .any(|x| matches!(x, ServiceReply::Highlights { .. }))
    });
    let symbols = replies.iter().find_map(|r| match r {
        ServiceReply::Symbols {
            buffer_id,
            revision,
            symbols,
        } if *buffer_id == buf => Some((*revision, symbols.clone())),
        _ => None,
    });
    let (rev, symbols) = symbols.expect("symbols");
    assert_eq!(rev, Revision(2));
    let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["main", "helper"]);
    let hl = replies.iter().find_map(|r| match r {
        ServiceReply::Highlights {
            revision, spans, ..
        } => Some((*revision, spans.clone())),
        _ => None,
    });
    let (rev, spans) = hl.expect("highlights");
    assert_eq!(rev, Revision(2));
    assert!(
        spans[&4]
            .iter()
            .any(|s| s.kind == SyntaxTokenKind::Function)
    );
    assert!(
        replies
            .iter()
            .all(|r| r.buffer_tag().is_none_or(|(b, _)| b == buf))
    );

    // Search: index, fuzzy picker, grep.
    let index_id = hub.index_files();
    let picker_id = hub.request_picker("main", 5);
    let grep_id = hub.request_grep(r"fn \w+", 10);
    collect_until(&mut hub, &mut replies, |r| {
        [index_id, picker_id, grep_id]
            .iter()
            .all(|id| r.iter().any(|x| x.request_id() == Some(*id)))
    });
    for r in &replies {
        match r {
            ServiceReply::FileIndex {
                request_id,
                file_count,
                truncated,
            } if *request_id == index_id => {
                assert_eq!(*file_count, 2, "src/main.rs and README.md (.git skipped)");
                assert!(!truncated);
            }
            ServiceReply::Picker {
                request_id,
                candidates,
                ..
            } if *request_id == picker_id => {
                assert_eq!(candidates[0].rel_path, "src/main.rs");
            }
            ServiceReply::Grep {
                request_id, result, ..
            } if *request_id == grep_id => {
                let hits = result.as_ref().expect("grep ok");
                assert_eq!(hits.len(), 1);
                assert_eq!(
                    (hits[0].rel_path.as_str(), hits[0].line),
                    ("src/main.rs", 0)
                );
            }
            _ => {}
        }
    }

    // Symbols for a Markdown buffer go through the line scanner.
    let md = DocumentText::from("# Demo\n- [ ] ship it\n");
    hub.syntax_open(BufferId(2), Revision(1), LanguageId::Markdown, &md);
    hub.request_symbols(BufferId(2));
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| {
            matches!(
                x,
                ServiceReply::Symbols {
                    buffer_id: BufferId(2),
                    ..
                }
            )
        })
    });

    // Git: gutter, status, stage, commit.
    if git_ok {
        let path = root.join("src/main.rs");
        std::fs::write(&path, doc.to_string()).expect("write");
        hub.request_git_gutter(buf, Revision(2), &path, &doc);
        let status_id = hub.request_git_status();
        let diff_id = hub.request_git_diff(Path::new("src/main.rs"), false);
        collect_until(&mut hub, &mut replies, |r| {
            r.iter()
                .any(|x| matches!(x, ServiceReply::GitGutter { .. }))
                && r.iter().any(|x| x.request_id() == Some(status_id))
                && r.iter().any(|x| x.request_id() == Some(diff_id))
        });
        let gutter = replies.iter().find_map(|r| match r {
            ServiceReply::GitGutter {
                buffer_id,
                revision,
                changes,
            } => Some((*buffer_id, *revision, changes.clone())),
            _ => None,
        });
        let (b, rev, changes) = gutter.expect("gutter");
        assert_eq!((b, rev), (buf, Revision(2)));
        assert_eq!(
            changes.into_iter().collect::<Vec<_>>(),
            vec![(3, GutterChange::Added), (4, GutterChange::Added)]
        );
        let status = replies.iter().find_map(|r| match r {
            ServiceReply::GitStatus { request_id, result } if *request_id == status_id => {
                Some(result.clone())
            }
            _ => None,
        });
        let status = status.expect("status").expect("status ok");
        assert_eq!(status.len(), 1);
        assert_eq!(
            (status[0].path.as_str(), status[0].status.as_str()),
            ("src/main.rs", "modified")
        );

        let stage_id = hub.git_stage(&path);
        let commit_id = hub.git_commit("add helper");
        collect_until(&mut hub, &mut replies, |r| {
            r.iter().filter(|x| matches!(x, ServiceReply::GitStatus { request_id, .. } if *request_id == commit_id)).count() == 1
        });
        let ops: Vec<(GitOp, bool)> = replies
            .iter()
            .filter_map(|r| match r {
                ServiceReply::GitOp {
                    request_id,
                    op,
                    result,
                } if [stage_id, commit_id].contains(request_id) => {
                    Some((op.clone(), result.is_ok()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            ops,
            vec![
                (GitOp::Stage("src/main.rs".into()), true),
                (GitOp::Commit("add helper".into()), true)
            ]
        );
        let after = replies.iter().rev().find_map(|r| match r {
            ServiceReply::GitStatus { request_id, result } if *request_id == commit_id => {
                Some(result.clone())
            }
            _ => None,
        });
        assert!(after.expect("status").expect("ok").is_empty());
    }

    // LSP events are funnelled through the same poll.
    let (client, server) = connect_mock(&root);
    let rust_gen = hub.attach_lsp(LanguageId::Rust, client);
    assert_eq!(hub.lsp_generation(LanguageId::Rust), Some(rust_gen));
    assert_eq!(
        hub.lsp_did_open(LanguageId::Rust, &root.join("src/main.rs"), "rust", 1, src),
        Some(rust_gen)
    );
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| {
            matches!(
                x,
                ServiceReply::Lsp {
                    language: LanguageId::Rust,
                    server_gen,
                    event: LspEvent::Diagnostics { .. }
                } if *server_gen == rust_gen
            )
        })
    });
    assert!(replies.iter().any(|x| matches!(
        x,
        ServiceReply::Lsp {
            event: LspEvent::Initialized,
            ..
        }
    )));
    let (comp_gen, comp_id) = hub
        .lsp_request_completion(
            LanguageId::Rust,
            &root.join("src/main.rs"),
            Utf16Pos {
                line: 0,
                character: 1,
            },
        )
        .expect("running");
    assert_eq!(comp_gen, rust_gen);
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| {
            matches!(
                x,
                ServiceReply::Lsp { server_gen, event: LspEvent::Completion { request_id, .. }, .. }
                    if *server_gen == comp_gen && *request_id == comp_id
            )
        })
    });
    assert_eq!(
        hub.lsp_did_close(LanguageId::Rust, &root.join("src/main.rs")),
        Some(rust_gen)
    );
    assert_eq!(hub.lsp_did_close(LanguageId::Go, &root.join("x.go")), None);
    assert_eq!(
        hub.lsp_request_hover(
            LanguageId::Go,
            &root,
            Utf16Pos {
                line: 0,
                character: 0
            }
        ),
        None
    );

    assert!(wakes.load(Ordering::SeqCst) > 0, "waker should run");
    hub.shutdown();
    let seen = server.join().expect("server");
    assert_eq!(seen.last().map(String::as_str), Some("exit"));
    let close = format!("didClose {}", path_to_uri(&root.join("src/main.rs")));
    assert!(seen.contains(&close), "{seen:?}");
}

#[test]
fn service_hub_reports_language_and_generation_on_exit() {
    let dir = TempDir::new("hub-exit");
    let root = dir.path().to_path_buf();
    let mut hub = ServiceHub::new(ServiceHubConfig::new(&root));
    let mut replies = Vec::new();

    let (rust, rust_server) = connect_mock(&root);
    let rust_gen = hub.attach_lsp(LanguageId::Rust, rust);
    let (go, go_server) = connect_mock(&root);
    let go_gen = hub.attach_lsp(LanguageId::Go, go);
    assert!(go_gen > rust_gen);
    collect_until(&mut hub, &mut replies, |r| {
        r.iter()
            .filter(|x| {
                matches!(
                    x,
                    ServiceReply::Lsp {
                        event: LspEvent::Initialized,
                        ..
                    }
                )
            })
            .count()
            == 2
    });
    assert!(replies.iter().any(|x| matches!(
        x,
        ServiceReply::Lsp { language: LanguageId::Go, server_gen, event: LspEvent::Initialized }
            if *server_gen == go_gen
    )));

    // The Go server dies; only Go reports an exit, with its generation.
    hub.lsp_did_close(LanguageId::Go, &root.join("zeile-test-die"));
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| {
            matches!(
                x,
                ServiceReply::Lsp {
                    event: LspEvent::Exited,
                    ..
                }
            )
        })
    });
    let exits: Vec<(LanguageId, u64)> = replies
        .iter()
        .filter_map(|x| match x {
            ServiceReply::Lsp {
                language,
                server_gen,
                event: LspEvent::Exited,
            } => Some((*language, *server_gen)),
            _ => None,
        })
        .collect();
    assert_eq!(exits, vec![(LanguageId::Go, go_gen)]);
    // The exited server is forgotten; Rust keeps running.
    assert_eq!(hub.lsp_generation(LanguageId::Go), None);
    assert_eq!(hub.lsp_generation(LanguageId::Rust), Some(rust_gen));
    let go_seen = go_server.join().expect("go server");
    assert_eq!(go_seen.last().map(String::as_str), Some("crash"));

    // A replacement gets a fresh generation.
    let (rust2, rust2_server) = connect_mock(&root);
    let rust2_gen = hub.attach_lsp(LanguageId::Rust, rust2);
    assert!(rust2_gen > go_gen);
    assert_eq!(hub.lsp_generation(LanguageId::Rust), Some(rust2_gen));
    let old = rust_server.join().expect("old rust server");
    assert_eq!(old.last().map(String::as_str), Some("exit"));
    // Only an initialized server gets the graceful shutdown/exit handshake.
    collect_until(&mut hub, &mut replies, |r| {
        r.iter().any(|x| {
            matches!(
                x,
                ServiceReply::Lsp { server_gen, event: LspEvent::Initialized, .. }
                    if *server_gen == rust2_gen
            )
        })
    });

    let started = Instant::now();
    hub.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(
        rust2_server
            .join()
            .expect("server")
            .last()
            .map(String::as_str),
        Some("exit")
    );
}

#[test]
fn service_hub_watcher_and_no_repo_errors() {
    let dir = TempDir::new("hub-watch");
    let root = dir.path().canonicalize().expect("canon");
    let mut config = ServiceHubConfig::new(&root);
    config.watch = true;
    config.watch_debounce = Duration::from_millis(30);
    let mut hub = ServiceHub::new(config);
    let mut replies = Vec::new();
    // Give the watcher a moment to register before writing.
    thread::sleep(Duration::from_millis(50));
    std::fs::write(root.join("new.txt"), "hi").expect("write");
    let status_id = hub.request_git_status();
    collect_until(&mut hub, &mut replies, |r| {
        r.iter()
            .any(|x| matches!(x, ServiceReply::FileChanged(e) if e.path == root.join("new.txt")))
            && r.iter().any(|x| x.request_id() == Some(status_id))
    });
    let status = replies.iter().find_map(|r| match r {
        ServiceReply::GitStatus { result, .. } => Some(result.clone()),
        _ => None,
    });
    // The temp dir may sit inside some repository on unusual setups; only
    // assert the error text when it is not one.
    if let Some(Err(e)) = status {
        assert!(e.contains("not a git repository"), "{e}");
    }
}
