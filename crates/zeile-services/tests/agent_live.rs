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

#[test]
fn a_token_an_agent_prints_never_reaches_the_history() {
    let dir = Dir::new("live-claude");
    // An agent that goes looking finds its own configuration.
    let agent = dir.script(
        r#"
printf '%s\n' "$@" > arguments
env > environment
for arg do case "$arg" in */mcp.json) config="$arg" ;; esac; done
printf '%s' "$config" > config-path
token=$(sed 's/.*"ZEILE_LIVE_TOKEN":"\([^"]*\)".*/\1/' "$config")
printf '%s' "$token" > found
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"I found '"$token"'"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","duration_ms":3}'
"#,
    );
    let events = run(&dir.0, "claude", agent);
    assert_eq!(dir.read("found"), TOKEN);
    assert!(!dir.read("arguments").contains(TOKEN));
    assert!(!dir.read("environment").contains(TOKEN));
    assert!(!Path::new(&dir.read("config-path")).exists());
    let history = format!("{events:?}");
    assert!(!history.contains(TOKEN), "{history}");
    assert!(history.contains("I found [redacted]"), "{history}");
}

#[test]
fn codex_gets_the_token_from_its_environment() {
    let dir = Dir::new("live-codex");
    let agent = dir.script(
        r#"
printf '%s\n' "$@" > arguments
printf '%s' "$ZEILE_LIVE_TOKEN $ZEILE_LIVE_SOCKET" > found
printf '%s\n' '{"type":"turn.completed","duration_ms":3}'
"#,
    );
    let events = run(&dir.0, "codex", agent);
    assert!(
        matches!(events.last(), Some(AgentStreamEvent::Completed { .. })),
        "{events:?}"
    );
    assert_eq!(dir.read("found"), format!("{TOKEN} /run/zeile/7.sock"));
    assert!(!dir.read("arguments").contains(TOKEN));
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
    assert_eq!(
        session["params"]["mcpServers"],
        serde_json::json!([{ "name": "zeile", "command": "/opt/zeile", "args": ["mcp"], "env": [
            { "name": "ZEILE_LIVE_TOKEN", "value": TOKEN },
            { "name": "ZEILE_LIVE_SOCKET", "value": "/run/zeile/7.sock" },
        ]}])
    );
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
