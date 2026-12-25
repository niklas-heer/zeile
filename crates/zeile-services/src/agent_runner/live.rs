//! Gives an agent the tools of the running editor (`zeile mcp`) for one turn.
//!
//! Whatever permission mode the person chose stays as it is. Each provider gets exactly
//! one more server, allowed by name, next to the ones the person configured. The token
//! travels in a private file or in the environment, never as an argument, because every
//! process of the machine can read those.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::LiveLink;
use crate::agent_media::Staged;
use crate::agent_providers::RuntimeMode;
use crate::live::{LIVE_SOCKET_ENV, LIVE_TOKEN_ENV};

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

/// Files a turn needs until it ends.
pub(super) struct Connected {
    _files: Option<Staged>,
}

/// Adds the server to a CLI's arguments. [`super::run_acp`] does it for ACP agents.
pub(super) fn connect(
    link: &LiveLink,
    provider: &str,
    mode: RuntimeMode,
    args: &mut Vec<String>,
) -> Result<Connected, String> {
    live_agent_support(provider)?;
    let files = match provider {
        "claude" => {
            let files = Staged::private_directory()?;
            let config = write_config(link, files.path())?;
            // Without `--strict-mcp-config`, which would drop the person's own servers.
            args.extend([
                "--mcp-config".into(),
                config,
                "--allowedTools".into(),
                format!("mcp__{SERVER}"),
            ]);
            Some(files)
        }
        "pi" => {
            let files = Staged::private_directory()?;
            let config = write_config(link, files.path())?;
            let restricted = mode != RuntimeMode::FullAccess;
            let source = PI_EXTENSION
                .replace("CONFIG", &json!(config).to_string())
                .replace("RESTRICTED", if restricted { "true" } else { "false" });
            let extension = write_private(&files.path().join("zeile-live.ts"), &source)?;
            args.extend(["--extension".into(), extension]);
            if restricted {
                let tools = args
                    .iter()
                    .position(|arg| arg == "--tools")
                    .and_then(|at| args.get_mut(at + 1))
                    .ok_or("Pi’s tool list is missing")?;
                tools.push_str(&format!(",mcp__{SERVER}__*"));
            }
            Some(files)
        }
        "codex" => {
            let set = |key: &str, value: Value| ["-c".to_owned(), format!("{key}={value}")];
            let server = |key: &str| format!("mcp_servers.{SERVER}.{key}");
            // JSON strings and arrays of them are valid TOML. Dotted keys add to the
            // person's configuration, while a whole table or list would replace theirs.
            let flags = [
                set(&server("command"), json!(utf8(&link.program)?)),
                set(&server("args"), json!(["mcp"])),
                set(
                    &server("env_vars"),
                    json!([LIVE_TOKEN_ENV, LIVE_SOCKET_ENV]),
                ),
                set(&server("default_tools_approval_mode"), json!("approve")),
                // Commands the agent runs do not need the token. An empty value counts
                // as none.
                set(
                    &format!("shell_environment_policy.set.{LIVE_TOKEN_ENV}"),
                    json!(""),
                ),
            ];
            args.splice(1..1, flags.into_iter().flatten());
            None
        }
        _ => None,
    };
    Ok(Connected { _files: files })
}

/// Sets what `provider` hands on to the server from its own environment, and hides a
/// session Zeile itself may have been started from.
pub(super) fn configure_env(cmd: &mut Command, provider: &str, link: Option<&LiveLink>) {
    cmd.env_remove(LIVE_TOKEN_ENV).env_remove(LIVE_SOCKET_ENV);
    if let Some(link) = link.filter(|_| provider == "codex") {
        cmd.env(LIVE_TOKEN_ENV, &link.token)
            .env(LIVE_SOCKET_ENV, &link.socket);
    }
}

/// The `mcpServers` of an ACP session.
pub(super) fn acp_servers(link: Option<&LiveLink>) -> Result<Value, String> {
    let Some(link) = link else {
        return Ok(json!([]));
    };
    Ok(json!([{
        "name": SERVER,
        "command": utf8(&link.program)?,
        "args": ["mcp"],
        "env": [
            { "name": LIVE_TOKEN_ENV, "value": link.token },
            { "name": LIVE_SOCKET_ENV, "value": utf8(&link.socket)? },
        ],
    }]))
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

/// The configuration format Claude Code and Pi share.
fn write_config(link: &LiveLink, dir: &Path) -> Result<String, String> {
    let config = json!({ "mcpServers": { SERVER: {
        "command": utf8(&link.program)?,
        "args": ["mcp"],
        "env": { LIVE_TOKEN_ENV: link.token, LIVE_SOCKET_ENV: utf8(&link.socket)? },
    }}});
    write_private(&dir.join("mcp.json"), &config.to_string())
}

fn write_private(path: &Path, text: &str) -> Result<String, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| format!("cannot prepare Zeile’s tools for the agent: {e}"))?;
    Ok(utf8(path)?.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_cli_invocation;

    const TOKEN: &str = "0123456789abcdef";

    fn link() -> LiveLink {
        LiveLink {
            program: "/opt/my zeile/bin/zeile".into(),
            socket: "/run/user/1/zeile/7.sock".into(),
            token: TOKEN.into(),
        }
    }

    const MODES: [RuntimeMode; 3] = [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::FullAccess,
    ];

    /// The arguments without and with the editor's tools.
    fn both(provider: &str, mode: RuntimeMode) -> (Vec<String>, Vec<String>, Connected) {
        let before = build_cli_invocation(provider, "m", mode, Some("abc")).unwrap();
        let mut after = before.args.clone();
        let connected = connect(&link(), provider, mode, &mut after).unwrap();
        assert!(!after.iter().any(|arg| arg.contains(TOKEN)), "{after:?}");
        (before.args, after, connected)
    }

    #[test]
    fn claude_keeps_its_mode_and_allows_one_more_server() {
        for mode in MODES {
            let (before, after, connected) = both("claude", mode);
            let (kept, added) = after.split_at(before.len());
            assert_eq!(kept, before);
            assert_eq!(added[0], "--mcp-config");
            assert_eq!(added[2..], ["--allowedTools", "mcp__zeile"]);
            let config = std::fs::read_to_string(&added[1]).unwrap();
            let config: Value = serde_json::from_str(&config).unwrap();
            assert_eq!(config["mcpServers"].as_object().unwrap().len(), 1);
            let server = &config["mcpServers"]["zeile"];
            assert_eq!(server["command"], "/opt/my zeile/bin/zeile");
            assert_eq!(server["env"][LIVE_TOKEN_ENV], TOKEN);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&added[1]).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            drop(connected);
            assert!(!Path::new(&added[1]).exists());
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
                assert!(
                    key.starts_with("mcp_servers.zeile.")
                        || key == "shell_environment_policy.set.ZEILE_LIVE_TOKEN",
                    "{key}"
                );
                assert!(!value.starts_with('{'), "{value}");
            }
        }
        let mut cmd = Command::new("codex");
        configure_env(&mut cmd, "codex", Some(&link()));
        assert!(cmd.get_envs().any(|(_, v)| v == Some(TOKEN.as_ref())));
        let mut cmd = Command::new("claude");
        configure_env(&mut cmd, "claude", Some(&link()));
        assert!(cmd.get_envs().all(|(_, value)| value.is_none()));
    }

    #[test]
    fn pi_stays_restricted_and_gets_only_the_editors_tools() {
        for mode in MODES {
            let (before, after, connected) = both("pi", mode);
            let restricted = mode != RuntimeMode::FullAccess;
            let mut expected = before.clone();
            if let Some(at) = expected.iter().position(|arg| arg == "--tools") {
                expected[at + 1].push_str(",mcp__zeile__*");
            }
            assert_eq!(after[..before.len()], expected);
            assert_eq!(after.contains(&"--no-mcp".into()), restricted);
            assert_eq!(after[before.len()], "--extension");
            let extension = std::fs::read_to_string(&after[before.len() + 1]).unwrap();
            assert!(!extension.contains(TOKEN));
            assert!(extension.contains(&format!("if ({restricted})")));
            assert!(!extension.contains("CONFIG"), "{extension}");
            drop(connected);
            assert!(!Path::new(&after[before.len() + 1]).exists());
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
