//! Turns of agents that may change the running editor, against stand-in programs.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zeile_services::{
    AgentRunRequest, AgentStreamEvent, LiveLink, ServiceHub, ServiceHubConfig, ServiceReply,
};

const TOKEN: &str = "5ecre7-0f-0ne-turn";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zeile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn script(&self, body: &str) -> PathBuf {
        let path = self.0.join("agent");
        std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(dir: &Path, provider: &str, binary: PathBuf) -> Vec<AgentStreamEvent> {
    let mut hub = ServiceHub::new(ServiceHubConfig::new(dir));
    hub.start_agent_turn(AgentRunRequest {
        thread_id: "live".into(),
        project_path: dir.into(),
        provider_id: provider.into(),
        prompt: "Add a timer".into(),
        binary_override: Some(binary),
        live: Some(LiveLink {
            program: "/opt/zeile".into(),
            socket: "/run/zeile/7.sock".into(),
            token: TOKEN.into(),
        }),
        ..AgentRunRequest::default()
    })
    .unwrap();
    let started = Instant::now();
    let mut events = Vec::new();
    while started.elapsed() < Duration::from_secs(20) {
        for reply in hub.poll_replies() {
            if let ServiceReply::AgentStream { event, .. } = reply {
                let last = matches!(
                    event,
                    AgentStreamEvent::Completed { .. } | AgentStreamEvent::Failed(_)
                );
                events.push(event);
                if last {
                    return events;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the turn never ended: {events:?}");
}

/// How `zeile mcp` gets the token, for a stand-in that is a shell script.
fn serve_key(dir: &Path) -> std::thread::JoinHandle<()> {
    let (asked, answer) = (dir.join("key-path"), dir.join("token"));
    std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            let path = std::fs::read_to_string(&asked).unwrap_or_default();
            if let Some(path) = path.strip_suffix('\n') {
                let token = zeile_services::live::live_key(Path::new(path)).unwrap();
                std::fs::write(answer.with_extension("new"), token).unwrap();
                std::fs::rename(answer.with_extension("new"), answer).unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

#[test]
fn a_token_an_agent_finds_and_prints_never_reaches_the_history() {
    let dir = Dir::new("live-claude");
    // An agent that goes looking finds its own configuration, and there the way to the token.
    let agent = dir.script(
        r#"
printf '%s\n' "$@" > arguments
env > environment
for arg do case "$arg" in */mcp.json) config="$arg" ;; esac; done
cat "$config" > config
printf '%s' "$config" > config-path
sed 's/.*"ZEILE_LIVE_KEY":"\([^"]*\)".*/\1/' "$config" > key-new
echo >> key-new
mv key-new key-path
while [ ! -f token ]; do sleep 0.01; done
token=$(cat token)
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"I found '"$token"'"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","duration_ms":3}'
"#,
    );
    let key = serve_key(&dir.0);
    let events = run(&dir.0, "claude", agent);
    key.join().unwrap();
    assert_eq!(dir.read("token"), TOKEN);
    for given in ["arguments", "environment", "config"] {
        assert!(!dir.read(given).contains(TOKEN), "{given}");
    }
    assert!(!Path::new(&dir.read("config-path")).exists());
    let history = format!("{events:?}");
    assert!(!history.contains(TOKEN), "{history}");
    assert!(history.contains("I found [redacted]"), "{history}");
}

#[test]
fn a_token_split_over_messages_is_redacted_however_the_turn_ends() {
    let dir = Dir::new("live-split");
    let (start, rest) = TOKEN.split_at(9);
    for (end, goes_on) in [("exit 0", true), ("exit 3", true), ("exit 3", false)] {
        let rest = if goes_on { rest } else { "" };
        let agent = dir.script(&format!(
            r#"
say() {{ printf '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"%s"}}}}}}\n' "$1"; }}
say 'I found {start}'
say '{rest}'
printf '%s\n' '{{"type":"result","subtype":"success","duration_ms":3}}'
{end}
"#
        ));
        let events = run(&dir.0, "claude", agent);
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                AgentStreamEvent::Delta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let expected = if goes_on { "[redacted]" } else { start };
        assert_eq!(text, format!("I found {expected}"), "{events:?}");
    }
}

#[test]
fn codex_learns_where_the_token_is_but_not_what_it_is() {
    let dir = Dir::new("live-codex");
    let agent = dir.script(
        r#"
printf '%s\n' "$@" > arguments
env > environment
printf '%s\n' '{"type":"turn.completed","duration_ms":3}'
"#,
    );
    let events = run(&dir.0, "codex", agent);
    assert!(
        matches!(events.last(), Some(AgentStreamEvent::Completed { .. })),
        "{events:?}"
    );
    let arguments = dir.read("arguments");
    assert!(arguments.contains(r#"mcp_servers.zeile.env.ZEILE_LIVE_SOCKET="/run/zeile/7.sock""#));
    assert!(arguments.contains(r#"mcp_servers.zeile.env.ZEILE_LIVE_KEY="/"#));
    assert!(!arguments.contains(TOKEN));
    assert!(!dir.read("environment").contains("ZEILE_LIVE"));
}

#[test]
fn acp_agents_ask_about_everything_except_the_editors_tools() {
    let dir = Dir::new("live-acp");
    let agent = dir.script(
        r#"
printf '%s\n' "$@" > arguments
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
read -r request
printf '%s' "$request" > session
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}'
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":"a","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"1","title":"zeile_zeile_put","kind":"other"},"options":[{"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}]}}'
read -r answer
printf '%s' "$answer" > answer
printf '%s\n' '{"jsonrpc":"2.0","id":"b","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"2","title":"bash","kind":"execute"},"options":[{"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}]}}'
printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}'
"#,
    );
    let events = run(&dir.0, "acp:mine", agent);
    let session: serde_json::Value = serde_json::from_str(&dir.read("session")).unwrap();
    let servers = &session["params"]["mcpServers"];
    let key = &servers[0]["env"][1]["value"];
    assert!(key.as_str().is_some_and(|path| path.starts_with('/')));
    assert_eq!(
        *servers,
        serde_json::json!([{ "name": "zeile", "command": "/opt/zeile", "args": ["mcp"], "env": [
            { "name": "ZEILE_LIVE_SOCKET", "value": "/run/zeile/7.sock" },
            { "name": "ZEILE_LIVE_KEY", "value": key },
        ]}])
    );
    assert!(!dir.read("session").contains(TOKEN));
    assert!(dir.read("answer").contains(r#""optionId":"yes""#));
    assert!(!dir.read("arguments").contains(TOKEN));
    let asked = events
        .iter()
        .filter(|e| matches!(e, AgentStreamEvent::ApprovalRequested(_)))
        .count();
    assert_eq!(asked, 1, "{events:?}");
}

#[test]
fn a_provider_without_tools_refuses_instead_of_ignoring_the_switch() {
    let dir = Dir::new("live-gemini");
    let agent = dir.script("touch started\n");
    let events = run(&dir.0, "gemini", agent);
    assert!(
        matches!(&events[..], [AgentStreamEvent::Failed(why)] if why.contains("Gemini CLI")),
        "{events:?}"
    );
    assert!(!dir.0.join("started").exists());
}
