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

#[test]
fn service_hub_leaves_a_folder_nobody_opened_alone() {
    let dir = TempDir::new("hub-start-folder");
    let root = dir.path().canonicalize().expect("canon");
    dir.write("letter.md", "# Letter\n\n[[other]] needle\n");
    dir.write("todo.org", "* TODO Call\n  DEADLINE: <2026-01-02 Fri>\n");
    git(&root, &["init", "-q"]);
    let mut hub = ServiceHub::new(ServiceHubConfig {
        explore: false,
        watch: true,
        watch_debounce: Duration::from_millis(30),
        ..ServiceHubConfig::new(&root)
    });
    thread::sleep(Duration::from_millis(50));
    dir.write("new.txt", "hi");
    let ids = [
        hub.index_files(),
        hub.request_picker("letter", 10),
        hub.request_grep("needle", 10),
        hub.request_git_status(),
        hub.request_vault_graph(),
        hub.request_org_agenda(),
    ];
    let mut replies = Vec::new();
    collect_until(&mut hub, &mut replies, |r| {
        ids.iter()
            .all(|id| r.iter().any(|x| x.request_id() == Some(*id)))
    });
    // Long enough for a watcher to have told of the new file.
    thread::sleep(Duration::from_millis(200));
    replies.extend(hub.poll_replies());
    for reply in &replies {
        match reply {
            ServiceReply::FileIndex { file_count, .. } => assert_eq!(*file_count, 0),
            ServiceReply::Picker { candidates, .. } => assert!(candidates.is_empty()),
            ServiceReply::Grep { result, .. } => {
                assert!(result.as_ref().is_err_and(|e| e.contains("open a folder")));
            }
            ServiceReply::GitStatus { result, .. } => assert!(result.is_err()),
            ServiceReply::VaultGraph { graph, .. } => assert!(graph.nodes.is_empty()),
            ServiceReply::OrgAgenda { items, .. } => assert!(items.is_empty()),
            other => panic!("nobody asked for {other:?}"),
        }
    }
}

#[test]
fn agent_thread_store_round_trips_updates_and_orders_projects() {
    use zeile_services::{
        AgentThread, AgentThreadStore, AgentThreadsSnapshot, AgentTurn, ThreadStatus,
    };

    let dir = TempDir::new("agent-store");
    let path = dir.path().join("private/threads.db");
    let mut thread = AgentThread {
        id: "thread-a".into(),
        project_name: "project-a".into(),
        project_path: dir.path().join("project-a"),
        worktree_path: Some(dir.path().join("project-a/.zeile-worktrees/thread-a")),
        branch: Some("zeile/thread-a".into()),
        provider_id: "claude".into(),
        model: "sonnet".into(),
        turns: vec![AgentTurn {
            role: "user".into(),
            text: "hello".into(),
            ..AgentTurn::default()
        }],
        updated_ms: 10,
        ..AgentThread::default()
    };
    let other = AgentThread {
        id: "thread-b".into(),
        project_name: "project-b".into(),
        project_path: dir.path().join("project-b"),
        updated_ms: 20,
        ..AgentThread::default()
    };
    {
        let store = AgentThreadStore::open(&path).unwrap();
        store.upsert_thread(&thread).unwrap();
        store.upsert_thread(&other).unwrap();
        thread.status = ThreadStatus::Done;
        thread.session_id = Some("session-a".into());
        thread.updated_ms = 25;
        store.upsert_thread(&thread).unwrap();
    }
    let store = AgentThreadStore::open(&path).unwrap();
    assert_eq!(store.get_thread(&thread.id).unwrap(), Some(thread.clone()));
    assert_eq!(
        store.list_threads().unwrap(),
        [thread.clone(), other.clone()]
    );
    let snapshot = AgentThreadsSnapshot {
        active_thread_id: thread.id.clone(),
        threads: vec![thread.clone(), other.clone()],
        providers: zeile_services::discover_providers(),
    };
    assert_eq!(
        AgentThreadsSnapshot::from_json(&snapshot.to_json().unwrap()).unwrap(),
        snapshot
    );
    store.delete_thread(&thread.id).unwrap();
    assert_eq!(store.get_thread(&thread.id).unwrap(), None);
    assert_eq!(store.list_threads().unwrap(), [other]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);
    }
}

#[test]
fn agent_worktree_uses_head_and_rejects_traversal() {
    use zeile_services::{create_thread_worktree, remove_thread_worktree};

    if !have("git") {
        return;
    }
    let dir = TempDir::new("agent-worktree");
    let repo = dir.path();
    git(repo, &["init", "--quiet"]);
    git(repo, &["config", "user.name", "Zeile Test"]);
    git(repo, &["config", "user.email", "zeile@example.invalid"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    git(repo, &["config", "core.hooksPath", "/dev/null"]);
    dir.write("a.txt", "from HEAD");
    git(repo, &["add", "a.txt"]);
    git(repo, &["commit", "--quiet", "-m", "initial"]);
    dir.write("a.txt", "dirty primary working tree");

    for invalid in ["", "../../elsewhere", "a/b", "A", "two words", "a\\b"] {
        assert!(create_thread_worktree(repo, invalid).is_err());
    }
    let (path, branch) = create_thread_worktree(repo, "thread-7").unwrap();
    assert_eq!(
        path,
        repo.canonicalize()
            .unwrap()
            .join(".zeile-worktrees/thread-7")
    );
    assert_eq!(branch, "zeile/thread-7");
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "from HEAD"
    );
    git(
        &path,
        &["rev-parse", "--verify", "refs/heads/zeile/thread-7"],
    );
    assert!(create_thread_worktree(repo, "thread-7").is_err());
    assert!(remove_thread_worktree(repo, &path.join("../thread-7")).is_err());
    assert!(remove_thread_worktree(repo, repo).is_err());
    std::fs::write(path.join("scratch.txt"), "untracked").unwrap();
    remove_thread_worktree(repo, &path).unwrap();
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "dirty primary working tree"
    );
    git(
        repo,
        &["rev-parse", "--verify", "refs/heads/zeile/thread-7"],
    );
}

#[cfg(unix)]
#[test]
fn agent_worktree_rejects_symlinked_directory_and_destination() {
    use std::os::unix::fs::symlink;
    use zeile_services::{create_thread_worktree, remove_thread_worktree};

    let project = TempDir::new("agent-worktree-project");
    let outside = TempDir::new("agent-worktree-outside");
    let base = project.path().join(".zeile-worktrees");
    symlink(outside.path(), &base).unwrap();
    assert!(create_thread_worktree(project.path(), "unsafe").is_err());
    assert!(remove_thread_worktree(project.path(), &base.join("unsafe")).is_err());
    std::fs::remove_file(&base).unwrap();
    std::fs::create_dir(&base).unwrap();
    symlink(outside.path(), base.join("unsafe")).unwrap();
    assert!(create_thread_worktree(project.path(), "unsafe").is_err());
    assert!(remove_thread_worktree(project.path(), &base.join("unsafe")).is_err());
    assert_eq!(outside.path().read_dir().unwrap().count(), 0);
}

#[cfg(unix)]
fn agent_script(dir: &TempDir, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    dir.write(name, &format!("#!/bin/sh\nset -eu\n{body}"));
    let path = dir.path().join(name);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(unix)]
fn wait_agent_events(
    hub: &mut ServiceHub,
    mut predicate: impl FnMut(&[(String, zeile_services::AgentStreamEvent)]) -> bool,
) -> Vec<(String, zeile_services::AgentStreamEvent)> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut events = Vec::new();
    loop {
        events.extend(
            hub.poll_replies()
                .into_iter()
                .filter_map(|reply| match reply {
                    ServiceReply::AgentStream { thread_id, event } => Some((thread_id, event)),
                    _ => None,
                }),
        );
        if predicate(&events) {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for events: {events:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
fn terminal_event(event: &zeile_services::AgentStreamEvent) -> bool {
    use zeile_services::AgentStreamEvent::{Completed, Failed};
    matches!(event, Completed { .. } | Failed(_))
}

#[cfg(unix)]
#[test]
fn service_hub_streams_mock_clis_in_distinct_projects() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent};

    let a = TempDir::new("agent-runner-a");
    let b = TempDir::new("agent-runner-b");
    a.write(".zeile-worktrees/a/worktree-marker", "");
    b.write(".zeile-worktrees/a/worktree-marker", "");
    let bin = agent_script(
        &a,
        "fake-claude",
        r#"
[ -f worktree-marker ]
prompt=$(cat)
[ "$prompt" = 'literal $(touch unexpected)' ]
printf '%s\n' '{"type":"system","subtype":"init","session_id":"mock-session"}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"running"}}}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"running"},{"type":"tool_use","id":"write1","name":"Write","input":{"file_path":"a.txt"}}]}}'
while [ ! -f continue ]; do sleep 0.02; done
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"write1"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","session_id":"mock-session","duration_ms":42}'
"#,
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut config = ServiceHubConfig::new(a.path());
    config.waker = Some(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));
    let mut hub = ServiceHub::new(config);

    for (id, dir) in [("a", &a), ("b", &b)] {
        let request = AgentRunRequest {
            attachments: vec![],
            thread_id: id.into(),
            project_path: dir.path().to_path_buf(),
            working_dir: ".zeile-worktrees/a".into(),
            provider_id: "claude".into(),
            prompt: "literal $(touch unexpected)".into(),
            binary_override: Some(bin.clone()),
            ..AgentRunRequest::default()
        };
        hub.start_agent_turn(request.clone()).unwrap();
        assert!(hub.start_agent_turn(request).is_err());
    }

    let initial = wait_agent_events(&mut hub, |events| {
        events
            .iter()
            .filter(
                |(_, event)| matches!(event, AgentStreamEvent::Delta(text) if text == "running"),
            )
            .count()
            == 2
            || events.iter().any(|(_, event)| terminal_event(event))
    });
    assert!(
        initial.iter().all(|(_, event)| !terminal_event(event)),
        "{initial:?}"
    );
    assert_eq!(initial.iter().filter(|(_, event)| matches!(event, AgentStreamEvent::SessionId(id) if id == "mock-session")).count(), 2);

    a.write(".zeile-worktrees/a/continue", "");
    b.write(".zeile-worktrees/a/continue", "");
    let finished = wait_agent_events(&mut hub, |events| {
        events.iter().filter(|(_, e)| terminal_event(e)).count() == 2
    });
    for id in ["a", "b"] {
        assert!(finished.iter().any(|(t, event)| t == id
            && matches!(event, AgentStreamEvent::FileChanged(file) if file.path == "a.txt")));
        assert!(finished.contains(&(id.into(), AgentStreamEvent::Completed { duration_ms: 42 })));
        assert!(!hub.cancel_agent_turn(id));
    }
    for id in ["a", "b"] {
        assert_eq!(
            initial
                .iter()
                .chain(&finished)
                .filter(|(t, event)| t == id
                    && matches!(event, AgentStreamEvent::Delta(text) if text == "running"))
                .count(),
            1
        );
    }
    assert!(wakes.load(Ordering::SeqCst) >= 2);
    assert!(!a.path().join(".zeile-worktrees/a/unexpected").exists());
    assert!(!b.path().join(".zeile-worktrees/a/unexpected").exists());
}

#[cfg(unix)]
#[test]
fn service_hub_cancels_and_reaps_agent_child() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent};

    let dir = TempDir::new("agent-cancel");
    let bin = agent_script(
        &dir,
        "fake-claude",
        r#"
printf '%s' "$$" > child-pid
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"started"}]}}'
exec sleep 60
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    let request = AgentRunRequest {
        attachments: vec![],
        thread_id: "cancel".into(),
        project_path: dir.path().to_path_buf(),
        provider_id: "claude".into(),
        binary_override: Some(bin),
        ..AgentRunRequest::default()
    };
    hub.start_agent_turn(request.clone()).unwrap();
    let events = wait_agent_events(&mut hub, |events| !events.is_empty());
    assert_eq!(events[0].1, AgentStreamEvent::Delta("started".into()));
    assert!(hub.cancel_agent_turn("cancel"));
    assert!(!hub.cancel_agent_turn("cancel"));
    let events = wait_agent_events(&mut hub, |events| {
        events.iter().any(|(_, e)| terminal_event(e))
    });
    assert_eq!(
        events.last().unwrap().1,
        AgentStreamEvent::Failed("Agent turn cancelled".into())
    );
    let pid = std::fs::read_to_string(dir.path().join("child-pid")).unwrap();
    assert!(
        !Command::new("/bin/kill")
            .arg("-0")
            .arg(pid)
            .output()
            .unwrap()
            .status
            .success()
    );
    hub.start_agent_turn(request).unwrap();
    hub.shutdown();
    assert!(hub.poll_replies().is_empty());
}

#[cfg(unix)]
#[test]
fn service_hub_runs_acp_handshake_and_waits_for_permission() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent};

    let dir = TempDir::new("agent-acp");
    let bin = agent_script(
        &dir,
        "fake-acp",
        r#"
read -r request
case "$request" in *'"method":"initialize"'*) ;; *) exit 11 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}'
read -r request
case "$request" in *'"method":"session/load"'*'"sessionId":"already-saved"'*) ;; *) exit 12 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"configOptions":[{"type":"select","category":"model","id":"model","options":[{"value":"chosen"}]}]}}'
read -r request
case "$request" in *'"method":"session/set_config_option"'*'"value":"chosen"'*) ;; *) exit 13 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"configOptions":[]}}'
read -r request
case "$request" in *'"method":"session/prompt"'*'"text":"hello"'*) ;; *) exit 14 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":"permission-1","method":"session/request_permission","params":{"sessionId":"already-saved","toolCall":{"toolCallId":"call-id","title":"Run Git","kind":"execute","rawInput":{"command":"git status"}},"options":[{"kind":"allow_once","optionId":"allow"},{"kind":"reject_once","optionId":"deny"}]}}'
read -r response
case "$response" in *'"id":"permission-1"'*'"optionId":"allow"'*) ;; *) exit 15 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"already-saved","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ACP output"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    hub.start_agent_turn(AgentRunRequest {
        attachments: vec![],
        thread_id: "acp-thread".into(),
        project_path: dir.path().to_path_buf(),
        provider_id: "acp".into(),
        session_id: Some("already-saved".into()),
        model: "chosen".into(),
        prompt: "hello".into(),
        binary_override: Some(bin),
        ..AgentRunRequest::default()
    })
    .unwrap();
    let events = wait_agent_events(&mut hub, |events| {
        events.iter().any(|(_, event)| {
            matches!(
                event,
                AgentStreamEvent::ApprovalRequested(_) | AgentStreamEvent::Failed(_)
            )
        })
    });
    assert_eq!(
        events[0].1,
        AgentStreamEvent::SessionId("already-saved".into())
    );
    let AgentStreamEvent::ApprovalRequested(approval) = &events[1].1 else {
        panic!("{events:?}")
    };
    assert_eq!(approval.command_or_path, "git status");
    assert!(hub.respond_agent_approval("acp-thread", "stale-id", false));
    assert!(hub.respond_agent_approval("acp-thread", &approval.id, true));
    let events = wait_agent_events(&mut hub, |events| {
        events.iter().any(|(_, e)| terminal_event(e))
    });
    assert_eq!(events[0].1, AgentStreamEvent::Delta("ACP output".into()));
    assert!(matches!(events[1].1, AgentStreamEvent::Completed { .. }));
}

#[cfg(unix)]
#[test]
fn service_hub_byok_credentials_use_only_curl_stdin() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent, AgentThread, AgentThreadStore};

    const KEY: &str = "zeile-test-key-not-a-real-credential";
    const CHILD: &str = "ZEILE_BYOK_INTEGRATION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Isolate the fixture environment from all other tests.
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service_hub_byok_credentials_use_only_curl_stdin",
            ])
            .env(CHILD, "1")
            .env("OPENAI_API_KEY", KEY)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(KEY));
        return;
    }
    let dir = TempDir::new("agent-curl");
    let bin = agent_script(
        &dir,
        "fake-curl",
        r#"
[ "$1" = -q ]
[ "$2" = -K ]
[ "$3" = - ]
[ -z "${OPENAI_API_KEY-}" ]
for arg do
    case "$arg" in *zeile-test-key*) exit 61 ;; esac
done
found_key=no
found_target=no
while IFS= read -r line; do
    case "$line" in
      'header = "Authorization: Bearer zeile-test-key-not-a-real-credential"') found_key=yes ;;
      'url = "https://api.openai.com/v1/responses"') found_target=yes ;;
    esac
done
[ "$found_key" = yes ]
[ "$found_target" = yes ]
printf '%s\n' 'debug output zeile-test-key-not-a-real-credential' >&2
printf '%s\n' 'data: {"type":"response.output_text.delta","delta":"echo zeile-test-key-not-a-real-credential"}' ''
printf '%s\n' 'data: {"type":"response.completed","response":{"id":"safe-id"}}' ''
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    hub.start_agent_turn(AgentRunRequest {
        attachments: vec![],
        thread_id: "http".into(),
        project_path: dir.path().to_path_buf(),
        provider_id: "openai-api".into(),
        prompt: "hello".into(),
        binary_override: Some(bin),
        ..AgentRunRequest::default()
    })
    .unwrap();
    let events = wait_agent_events(&mut hub, |events| {
        events.iter().any(|(_, e)| terminal_event(e))
    });
    assert!(
        matches!(&events[..], [(_, AgentStreamEvent::Delta(text)), (_, AgentStreamEvent::SessionId(id)),
        (_, AgentStreamEvent::Completed { .. })] if text == "echo [redacted]" && id == "safe-id")
    );
    assert!(
        !serde_json::to_string(&zeile_services::discover_providers())
            .unwrap()
            .contains(KEY)
    );

    let db = dir.path().join("store/threads.db");
    let store = AgentThreadStore::open(&db).unwrap();
    let result = store.upsert_thread(&AgentThread {
        id: "attempt".into(),
        title: KEY.into(),
        ..AgentThread::default()
    });
    assert!(result.is_err_and(|error| !error.contains(KEY)));
    assert!(store.list_threads().unwrap().is_empty());
    assert!(!String::from_utf8_lossy(&std::fs::read(db).unwrap()).contains(KEY));
}

#[cfg(unix)]
#[test]
fn agent_pi_resumes_via_stdin_and_streams_each_text_once() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent, RuntimeMode};
    let dir = TempDir::new("agent-pi");
    let bin = agent_script(
        &dir,
        "my pi",
        r#"
[ "$*" = "--mode json --print --no-extensions --no-mcp --tools read,grep,find,ls,edit,write --model local/test --session saved-id" ]
[ "$(cat)" = "@file" ]
cat <<'JSON'
{"type":"session","id":"saved-id"}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Hi"}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Hi"}]}}
{"type":"tool_execution_start","toolName":"write","toolCallId":"a","args":{"path":"src/lib.rs"}}
{"type":"tool_execution_end","toolName":"write","toolCallId":"a","isError":false}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Done"}]}}
{"type":"agent_end"}
{"type":"agent_settled"}
JSON
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    hub.start_agent_turn(AgentRunRequest {
        attachments: vec![],
        thread_id: "pi".into(),
        project_path: dir.path().to_owned(),
        provider_id: "pi".into(),
        model: "local/test".into(),
        runtime_mode: RuntimeMode::AutoAcceptEdits,
        session_id: Some("saved-id".into()),
        prompt: "@file".into(),
        binary_override: Some(bin),
        ..Default::default()
    })
    .unwrap();
    let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
    assert!(
        matches!(events.last().unwrap().1, AgentStreamEvent::Completed { .. }),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter_map(|(_, e)| if let AgentStreamEvent::Delta(text) = e {
                Some(text.as_str())
            } else {
                None
            })
            .collect::<Vec<_>>(),
        ["Hi", "\n\nDone"]
    );
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e,AgentStreamEvent::FileChanged(f) if f.path=="src/lib.rs"))
    );
}

#[cfg(unix)]
#[test]
fn agent_opencode_and_custom_adapter_get_distinct_arguments() {
    use zeile_services::{
        AgentRunRequest, AgentStreamEvent, discover_with_paths, validate_agent_binary,
    };
    let dir = TempDir::new("agent-adapters");
    for (id, args) in [("opencode", "acp"), ("acp:custom", "")] {
        let bin = agent_script(
            &dir,
            "my-adapter",
            &format!(
                "[ \"$*\" = \"{args}\" ]\n{}",
                r#"
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"new-session"}}'
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#
            ),
        );
        let providers = discover_with_paths(&[(id.to_owned(), bin.clone())].into());
        assert!(
            providers
                .iter()
                .any(|p| p.id == id && p.available && p.detail == bin.display().to_string())
        );
        let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
        hub.start_agent_turn(AgentRunRequest {
            attachments: vec![],
            thread_id: "thread".into(),
            provider_id: id.into(),
            project_path: dir.path().to_owned(),
            binary_override: Some(bin),
            prompt: "Hi".into(),
            ..Default::default()
        })
        .unwrap();
        let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
        assert!(
            matches!(events.last().unwrap().1, AgentStreamEvent::Completed { .. }),
            "{events:?}"
        );
    }
    assert!(validate_agent_binary(std::path::Path::new("/bin/sh")).is_err());
    assert!(validate_agent_binary(std::path::Path::new("./my-adapter")).is_err());
}

#[cfg(unix)]
#[test]
fn studio_images_reach_cli_transports_and_temporary_files_expire() {
    use zeile_services::{AgentAttachment, AgentRunRequest, AgentStreamEvent};
    let dir = TempDir::new("agent-images");
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    for (provider, script) in [
        (
            "claude",
            r#"
case "$*" in *"--input-format stream-json"*) ;; *) exit 1 ;; esac
case "$*" in *"my prompt"*|*iVBOR*) exit 2 ;; esac
body=$(cat)
case "$body" in *'image/png'*) ;; *) exit 3 ;; esac
case "$body" in *'my prompt'*) ;; *) exit 4 ;; esac
echo '{"type":"result","subtype":"success","usage":{"input_tokens":88,"output_tokens":5}}'
"#,
        ),
        (
            "codex",
            r#"
while [ "$1" != --image ]; do shift; done
[ -s "$2" ] && [ "$3" = -- ] && [ "$4" = "-" ] && [ "$(cat)" = "my prompt" ] || exit 1
echo "$2" > staged-path
echo '{"type":"item.completed","item":{"id":"a","type":"command_execution","command":"pwd","exit_code":0,"aggregated_output":"test output"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":88,"output_tokens":5}}'
"#,
        ),
        (
            "pi",
            r#"
for arg do
    case "$arg" in @*) image=${arg#@} ;; esac
done
[ -s "$image" ]
echo "$image" > staged-path
[ "$(cat)" = "my prompt" ]
echo '{"type":"message_end","message":{"role":"assistant","usage":{"input":88,"output":5}}}'
echo '{"type":"agent_end"}'
"#,
        ),
    ] {
        let bin = agent_script(&dir, provider, script);
        let image =
            AgentAttachment::new("shot.png", b"\x89PNG\r\n\x1a\n".as_slice().into()).unwrap();
        hub.start_agent_turn(AgentRunRequest {
            thread_id: provider.into(),
            provider_id: provider.into(),
            project_path: dir.path().to_owned(),
            prompt: "my prompt".into(),
            binary_override: Some(bin),
            attachments: vec![image],
            ..Default::default()
        })
        .unwrap();
        let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
        assert!(
            matches!(events.last().unwrap().1, AgentStreamEvent::Completed { .. }),
            "{provider}: {events:?}"
        );
        assert!(events.iter().any(|(_,e)|matches!(e,AgentStreamEvent::Usage(u) if u.input==Some(88) && u.output==Some(5))),"{provider}: {events:?}");
        if provider == "codex" {
            assert!(events.iter().any(|(_,e)|matches!(e,AgentStreamEvent::ToolCall(c) if c.output.contains("test output"))));
        }
        if provider != "claude" {
            let path = std::fs::read_to_string(dir.path().join("staged-path")).unwrap();
            assert!(!std::path::Path::new(path.trim()).exists());
        }
    }
    hub.shutdown();
}

#[cfg(unix)]
#[test]
fn agent_large_text_attachments_stay_off_the_command_line() {
    use zeile_services::{AgentAttachment, AgentRunRequest, AgentStreamEvent};
    let dir = TempDir::new("agent-stdin");
    let file = AgentAttachment::new("private.txt", vec![b'x'; 32768].into()).unwrap();
    let mut prompt = "private-marker".to_owned();
    let attachments = AgentAttachment::prepare(
        &[file.clone(), file.clone(), file.clone(), file],
        &mut prompt,
    );
    assert!(prompt.len() > 131072 && attachments.is_empty());
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    for (provider, response) in [
        ("claude", r#"{"type":"result","subtype":"success"}"#),
        ("codex", r#"{"type":"turn.completed"}"#),
        ("pi", r#"{"type":"agent_end"}"#),
        ("gemini", r#"{"type":"result","status":"success"}"#),
    ] {
        let bin = agent_script(
            &dir,
            provider,
            &format!(
                r#"
case "$*" in *private-marker*|*private.txt*) exit 7 ;; esac
cat > received
echo '{response}'
"#
            ),
        );
        hub.start_agent_turn(AgentRunRequest {
            thread_id: provider.into(),
            provider_id: provider.into(),
            project_path: dir.path().to_owned(),
            prompt: prompt.clone(),
            binary_override: Some(bin),
            ..Default::default()
        })
        .unwrap();
        let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
        assert!(
            matches!(events.last().unwrap().1, AgentStreamEvent::Completed { .. }),
            "{events:?}"
        );
        assert!(
            std::fs::read_to_string(dir.path().join("received")).unwrap() == prompt,
            "{provider}"
        );
    }
}

#[cfg(unix)]
#[test]
fn agent_resumed_acp_without_selectors_requires_the_last_confirmed_model() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent};
    let dir = TempDir::new("agent-resume-model");
    let bin = agent_script(
        &dir,
        "adapter",
        r#"
read -r request
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}'
read -r request
case "$request" in *session/load*) ;; *) exit 2 ;; esac
echo '{"jsonrpc":"2.0","id":2,"result":{}}'
read -r request
case "$request" in *session/prompt*) ;; *) exit 3 ;; esac
echo '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    for model in ["previous", "different"] {
        hub.start_agent_turn(AgentRunRequest {
            thread_id: "t".into(),
            provider_id: "acp".into(),
            project_path: dir.path().to_owned(),
            model: model.into(),
            session_id: Some("saved".into()),
            session_model: Some("previous".into()),
            prompt: "next".into(),
            binary_override: Some(bin.clone()),
            ..Default::default()
        })
        .unwrap();
        let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
        assert_eq!(
            matches!(events.last().unwrap().1, AgentStreamEvent::Completed { .. }),
            model == "previous",
            "{events:?}"
        );
    }
}

#[test]
fn studio_pi_steers_before_settle_and_respects_effort() {
    use zeile_services::{AgentRunRequest, AgentStreamEvent};
    let dir = TempDir::new("pi-steering");
    let bin = agent_script(
        &dir,
        "pi",
        r#"
case "$*" in *"--mode rpc"*"--thinking high"*) ;; *) exit 1 ;; esac
read -r state
read -r commands
read -r prompt
echo '{"type":"response","id":"state","success":true,"data":{"sessionId":"saved-pi"}}'
echo '{"type":"response","id":"start","success":true}'
read -r steer
case "$steer" in *"change plans"*"steer"*) ;; *) exit 1 ;; esac
echo '{"id":"instruction","type":"response","success":true}'
echo '{"type":"agent_end","willRetry":true}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Changed"}]}}'
echo '{"type":"agent_settled"}'
"#,
    );
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir.path()));
    hub.start_agent_turn(AgentRunRequest {
        interactive_pi: true,
        thread_id: "steer".into(),
        project_path: dir.path().to_owned(),
        provider_id: "pi".into(),
        effort: "high".into(),
        model: "local/test".into(),
        prompt: "test".into(),
        binary_override: Some(bin),
        ..Default::default()
    })
    .unwrap();
    assert!(hub.steer_agent_turn("steer", "change plans".into()));
    let events = wait_agent_events(&mut hub, |e| e.iter().any(|(_, e)| terminal_event(e)));
    assert!(
        matches!(events.as_slice(),[(_,AgentStreamEvent::SessionId(id)),(_,AgentStreamEvent::SteerAccepted),(_,AgentStreamEvent::Delta(text)),(_,AgentStreamEvent::Completed{..})] if id=="saved-pi" && text=="Changed"),
        "{events:?}"
    );
}
