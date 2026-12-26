//! Gives an agent the tools of the running editor (`zeile mcp`) for one turn.
//!
//! Whatever permission mode the person chose stays as it is. Each provider gets exactly
//! one more server, allowed by name, next to the ones the person configured.
//!
//! No provider gets the token. Agents keep records of their own on disk: Claude Code saves
//! what `env` prints, and adapters pass a server's environment on as an argument. So their
//! configuration only names a socket, where `zeile mcp` fetches the token from this process
//! while the turn runs. What remains: a program of the same user that looks for that socket
//! can fetch the token too, or read it from the memory of `zeile mcp`. An agent's own
//! commands are such programs. The token then opens this one thread's session, which the
//! agent has anyway, and ends with the turn.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::LiveLink;
use crate::agent_media::Staged;
use crate::agent_providers::RuntimeMode;
use crate::live::{KeySocket, LIVE_KEY_ENV, LIVE_SOCKET_ENV};

/// The server's name, which every provider puts in front of its tools.
const SERVER: &str = "zeile";

/// Loads the server in Pi. Its MCP support is an extension itself, so the restricted modes
/// start a second one that knows this server only and leaves the person's servers off.
/// The configuration stays outside: Pi may keep a compiled copy of an extension.
const PI_EXTENSION: &str = r#"import { readFileSync } from "node:fs";
import * as pi from "@earendil-works/pi-coding-agent";

const config = { ...JSON.parse(readFileSync(CONFIG, "utf8")).mcpServers.zeile, exposure: "direct" };

export default function (api) {
  if (RESTRICTED) {
    pi.createMcpExtension({
      loadConfig: () => ({
        servers: [{ name: "zeile", config, source: "Zeile", scope: "extension" }],
        errors: [],
      }),
    })(api);
  } else {
    api.registerMcpServer("zeile", config);
  }
}
"#;

/// Whether an agent of `provider` can change the running editor, or why not.
pub fn live_agent_support(provider: &str) -> Result<(), &'static str> {
    match provider {
        "claude" | "codex" | "pi" | "opencode" | "acp" => Ok(()),
        id if id.starts_with("acp:") => Ok(()),
        "gemini" => Err("Gemini CLI cannot load Zeile’s tools for one conversation"),
        _ => Err("This provider only answers with text and has no tools"),
    }
}

/// The server as one turn may start it, until this is dropped.
pub(super) struct Connection {
    program: String,
    /// Not secret, unlike what the second one hands out.
    env: [(&'static str, String); 2],
    // Fields drop in order: no more tokens first, then the directory of the socket.
    _key: KeySocket,
    files: Staged,
}

impl Connection {
    pub(super) fn open(link: &LiveLink) -> Result<Self, String> {
        let files = Staged::socket_directory()?;
        let key = files.path().join("key");
        Ok(Self {
            program: utf8(&link.program)?.into(),
            env: [
                (LIVE_SOCKET_ENV, utf8(&link.socket)?.into()),
                (LIVE_KEY_ENV, utf8(&key)?.into()),
            ],
            _key: KeySocket::open(&key, link.token.clone()).map_err(|e| unprepared(&e))?,
            files,
        })
    }

    /// Adds the server to a CLI's arguments. [`super::run_acp`] does it for ACP agents.
    pub(super) fn connect(
        &self,
        provider: &str,
        mode: RuntimeMode,
        args: &mut Vec<String>,
    ) -> Result<(), String> {
        live_agent_support(provider)?;
        match provider {
            // Without `--strict-mcp-config`, which would drop the person's own servers.
            "claude" => args.extend([
                "--mcp-config".into(),
                self.write_config()?,
                "--allowedTools".into(),
                format!("mcp__{SERVER}"),
            ]),
            "pi" => {
                let config = self.write_config()?;
                let restricted = mode != RuntimeMode::FullAccess;
                let source = PI_EXTENSION
                    .replace("CONFIG", &json!(config).to_string())
                    .replace("RESTRICTED", if restricted { "true" } else { "false" });
                let extension = self.write("zeile-live.ts", &source)?;
                args.extend(["--extension".into(), extension]);
                if restricted {
                    let tools = args
                        .iter()
                        .position(|arg| arg == "--tools")
                        .and_then(|at| args.get_mut(at + 1))
                        .ok_or("Pi’s tool list is missing")?;
                    tools.push_str(&format!(",mcp__{SERVER}__*"));
                }
            }
            "codex" => {
                // JSON strings and arrays of them are valid TOML. Dotted keys add to the
                // person's configuration, while a whole table or list would replace theirs.
                let mut set = |key: &str, value: Value| {
                    let flag = format!("mcp_servers.{SERVER}.{key}={value}");
                    args.splice(1..1, ["-c".to_owned(), flag]);
                };
                set("command", json!(self.program));
                set("args", json!(["mcp"]));
                for (name, value) in &self.env {
                    set(&format!("env.{name}"), json!(value));
                }
                set("default_tools_approval_mode", json!("approve"));
            }
            _ => {}
        }
        Ok(())
    }

    /// The configuration format Claude Code and Pi share.
    fn write_config(&self) -> Result<String, String> {
        let env: Value = self.env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let config = json!({ "mcpServers": { SERVER: {
            "command": self.program,
            "args": ["mcp"],
            "env": env,
        }}});
        self.write("mcp.json", &config.to_string())
    }

    fn write(&self, name: &str, text: &str) -> Result<String, String> {
        let path = self.files.path().join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|e| unprepared(&e))?;
        Ok(utf8(&path)?.to_owned())
    }
}

fn unprepared(e: &std::io::Error) -> String {
    format!("cannot prepare Zeile’s tools for the agent: {e}")
}

/// Hides a session Zeile itself may have been started from.
pub(super) fn configure_env(cmd: &mut Command) {
    cmd.env_remove(LIVE_KEY_ENV).env_remove(LIVE_SOCKET_ENV);
}

/// The `mcpServers` of an ACP session.
pub(super) fn acp_servers(connection: Option<&Connection>) -> Value {
    connection.map_or_else(
        || json!([]),
        |c| {
            let env = c.env.iter().map(|(k, v)| json!({"name": k, "value": v}));
            json!([{
                "name": SERVER,
                "command": c.program,
                "args": ["mcp"],
                "env": env.collect::<Vec<_>>(),
            }])
        },
    )
}

/// Whether an ACP permission request is for one of the editor's own tools, which the person
/// already allowed. Only an exact tool name counts, on a call that names no command, file
/// or other kind of work: titles can contain text the model wrote.
pub(super) fn is_live_call(call: &Value) -> bool {
    let named = call["title"].as_str().is_some_and(|title| {
        [
            format!("mcp__{SERVER}__"),
            format!("{SERVER}_"),
            format!("{SERVER}/"),
            String::new(),
        ]
        .iter()
        .filter_map(|prefix| title.strip_prefix(prefix.as_str()))
        .any(|tool| TOOLS.contains(&tool))
    });
    let plain = call["kind"].is_null() || call["kind"] == "other";
    let input = &call["rawInput"];
    let places = call["locations"].as_array().map_or(0, Vec::len);
    named
        && plain
        && places == 0
        && ["command", "cmd", "file_path", "filePath", "path"]
            .iter()
            .all(|key| input[key].is_null())
}

/// What `zeile mcp` offers.
const TOOLS: [&str; 10] = [
    "zeile_status",
    "zeile_api",
    "zeile_source",
    "zeile_put",
    "zeile_eval",
    "zeile_look",
    "zeile_send",
    "zeile_undo",
    "zeile_remove",
    "zeile_style",
];

fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "Zeile’s path is not UTF-8, so agents cannot start its tools".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_cli_invocation;

    const TOKEN: &str = "0123456789abcdef";

    fn open() -> Connection {
        Connection::open(&LiveLink {
            program: "/opt/my zeile/bin/zeile".into(),
            socket: "/run/user/1/zeile/7.sock".into(),
            token: TOKEN.into(),
        })
        .unwrap()
    }

    const MODES: [RuntimeMode; 3] = [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::FullAccess,
    ];

    /// The arguments without and with the editor's tools.
    fn both(provider: &str, mode: RuntimeMode) -> (Vec<String>, Vec<String>, Connection) {
        let before = build_cli_invocation(provider, "m", mode, Some("abc")).unwrap();
        let mut after = before.args.clone();
        let connection = open();
        connection.connect(provider, mode, &mut after).unwrap();
        (before.args, after, connection)
    }

    #[cfg(unix)]
    #[test]
    fn no_provider_is_handed_the_token() {
        use std::os::unix::fs::PermissionsExt;
        for provider in ["claude", "codex", "pi"] {
            for mode in MODES {
                let (_, args, connection) = both(provider, mode);
                assert!(!format!("{args:?}").contains(TOKEN), "{provider}: {args:?}");
                let mut sockets = 0;
                for entry in std::fs::read_dir(connection.files.path()).unwrap() {
                    let path = entry.unwrap().path();
                    let meta = path.metadata().unwrap();
                    if !meta.is_file() {
                        sockets += 1;
                        continue;
                    }
                    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(!text.contains(TOKEN), "{provider}: {text}");
                }
                assert_eq!(sockets, 1);
            }
        }
        let connection = open();
        let servers = acp_servers(Some(&connection)).to_string();
        assert!(!servers.contains(TOKEN), "{servers}");
    }

    #[cfg(unix)]
    #[test]
    fn the_token_waits_for_the_editors_tools_until_the_turn_ends() {
        let connection = open();
        let key = Path::new(&connection.env[1].1).to_owned();
        for _ in 0..2 {
            assert_eq!(crate::live::live_key(&key).unwrap(), TOKEN);
        }
        // One that connects and says nothing keeps nobody else out.
        let _idle = std::os::unix::net::UnixStream::connect(&key).unwrap();
        assert_eq!(crate::live::live_key(&key).unwrap(), TOKEN);
        drop(connection);
        assert!(crate::live::live_key(&key).is_err());
        assert!(!key.parent().unwrap().exists());
    }

    /// Runs itself once more with a `TMPDIR` that no socket fits into.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_long_tmpdir_leaves_room_for_the_token_socket() {
        use std::os::unix::fs::PermissionsExt;
        const NAME: &str = "a_long_tmpdir_leaves_room_for_the_token_socket";
        if std::env::var_os("ZEILE_TEST_LONG_TMPDIR").is_some() {
            let connection = open();
            let key = Path::new(&connection.env[1].1);
            assert_eq!(crate::live::live_key(key).unwrap(), TOKEN);
            let dir = key.parent().unwrap();
            assert_eq!(
                dir.parent().unwrap(),
                crate::live::live_runtime_dir().unwrap()
            );
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            println!("<the token arrived>");
            return;
        }
        let base = crate::test_support::TempDir::new("live-key");
        let long = base.path().join("x".repeat(100));
        std::fs::create_dir(&long).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("agent_runner::live::tests::{NAME}")])
            .arg("--nocapture")
            .env("ZEILE_TEST_LONG_TMPDIR", "1")
            .env("TMPDIR", &long)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("<the token arrived>"), "{said}");
    }

    #[test]
    fn claude_keeps_its_mode_and_allows_one_more_server() {
        for mode in MODES {
            let (before, after, connection) = both("claude", mode);
            let (kept, added) = after.split_at(before.len());
            assert_eq!(kept, before);
            assert_eq!(added[0], "--mcp-config");
            assert_eq!(added[2..], ["--allowedTools", "mcp__zeile"]);
            let config = std::fs::read_to_string(&added[1]).unwrap();
            let config: Value = serde_json::from_str(&config).unwrap();
            assert_eq!(config["mcpServers"].as_object().unwrap().len(), 1);
            let server = &config["mcpServers"]["zeile"];
            assert_eq!(server["command"], "/opt/my zeile/bin/zeile");
            assert_eq!(server["env"][LIVE_KEY_ENV], connection.env[1].1);
            assert_eq!(server["env"][LIVE_SOCKET_ENV], "/run/user/1/zeile/7.sock");
        }
    }

    #[test]
    fn codex_adds_keys_and_replaces_none_of_the_persons_tables() {
        for mode in MODES {
            let (before, after, _) = both("codex", mode);
            assert_eq!(after[0], "exec");
            let added = &after[1..=after.len() - before.len()];
            assert_eq!(after[added.len() + 1..], before[1..]);
            for pair in added.chunks(2) {
                assert_eq!(pair[0], "-c");
                let (key, value) = pair[1].split_once('=').unwrap();
                assert!(key.starts_with("mcp_servers.zeile."), "{key}");
                assert!(!value.starts_with('{'), "{value}");
            }
        }
    }

    #[test]
    fn pi_stays_restricted_and_gets_only_the_editors_tools() {
        for mode in MODES {
            let (before, after, _connection) = both("pi", mode);
            let restricted = mode != RuntimeMode::FullAccess;
            let mut expected = before.clone();
            if let Some(at) = expected.iter().position(|arg| arg == "--tools") {
                expected[at + 1].push_str(",mcp__zeile__*");
            }
            assert_eq!(after[..before.len()], expected);
            assert_eq!(after.contains(&"--no-mcp".into()), restricted);
            assert_eq!(after[before.len()], "--extension");
            let extension = std::fs::read_to_string(&after[before.len() + 1]).unwrap();
            assert!(extension.contains(&format!("if ({restricted})")));
            assert!(!extension.contains("CONFIG"), "{extension}");
        }
    }

    #[test]
    fn providers_without_tools_say_so() {
        for provider in ["claude", "codex", "pi", "opencode", "acp", "acp:mine"] {
            assert!(live_agent_support(provider).is_ok(), "{provider}");
        }
        for provider in ["gemini", "anthropic-api", "ollama", "someone-new"] {
            assert!(live_agent_support(provider).is_err(), "{provider}");
        }
    }

    #[test]
    fn only_exact_editor_calls_count_as_already_allowed() {
        for title in ["mcp__zeile__zeile_put", "zeile_zeile_look", "zeile_status"] {
            assert!(is_live_call(&json!({"title": title, "kind": "other",
                "rawInput": {"name": "timer"}})));
        }
        for call in [
            json!({"title": "zeile_put the file", "kind": "other"}),
            json!({"title": "mcp__other__zeile_put", "kind": "other"}),
            json!({"title": "zeile_format_disk"}),
            json!({"title": "zeile_put", "kind": "execute"}),
            json!({"title": "zeile_put", "rawInput": {"command": "rm -rf ."}}),
            json!({"title": "zeile_put", "kind": "other", "locations": [{"path": "/etc/passwd"}]}),
            json!({"kind": "other"}),
        ] {
            assert!(!is_live_call(&call), "{call}");
        }
    }
}
