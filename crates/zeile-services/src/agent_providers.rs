//! Official provider launch arguments and protocol decoding. Probes are local
//! and report configuration availability, without authenticating or querying models.

use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::diff_line_summary;
use crate::agent_runner::AgentStreamEvent;
use crate::agent_threads::{AgentFileChange, AgentToolCall};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLane {
    OfficialCli,
    OpenAcp,
    OfficialApiByok,
    Local,
}

impl ProviderLane {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OfficialCli => "Official CLI",
            Self::OpenAcp => "Open ACP",
            Self::OfficialApiByok => "Official API (BYOK)",
            Self::Local => "Local",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    #[default]
    ApprovalRequired,
    AutoAcceptEdits,
    FullAccess,
}

impl RuntimeMode {
    pub const fn id(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::FullAccess => "full-access",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "Approval Required",
            Self::AutoAcceptEdits => "Auto-Accept Edits",
            Self::FullAccess => "Full Access",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "approval-required" => Some(Self::ApprovalRequired),
            "auto-accept-edits" => Some(Self::AutoAcceptEdits),
            "full-access" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: String,
    pub name: String,
    pub lane: ProviderLane,
    pub lane_label: String,
    pub available: bool,
    pub detail: String,
    pub default_model: String,
    pub models: Vec<String>,
    pub compliance_note: String,
}

struct Provider {
    id: &'static str,
    name: &'static str,
    lane: ProviderLane,
    model: &'static str,
    models: &'static [&'static str],
    auth: &'static str,
    note: &'static str,
}

use ProviderLane::{Local, OfficialApiByok, OfficialCli, OpenAcp};

const PROVIDERS: &[Provider] = &[
    Provider {
        id: "claude",
        name: "Claude Code",
        lane: OfficialCli,
        model: "sonnet",
        models: &["sonnet", "opus", "haiku"],
        auth: "",
        note: "Uses the installed Claude Code CLI and its official sign-in or configured API credentials.",
    },
    Provider {
        id: "codex",
        name: "Codex CLI",
        lane: OfficialCli,
        model: "",
        models: &[],
        auth: "",
        note: "Uses the installed Codex CLI and its official sign-in or configured API credentials.",
    },
    Provider {
        id: "gemini",
        name: "Gemini CLI",
        lane: OfficialCli,
        model: "",
        models: &[],
        auth: "",
        note: "Uses the installed Gemini CLI and its configured Google authentication.",
    },
    Provider {
        id: "opencode",
        name: "OpenCode",
        lane: OpenAcp,
        model: "",
        models: &[],
        auth: "",
        note: "OpenCode runs its own ACP server and uses its configured provider.",
    },
    Provider {
        id: "pi",
        name: "Pi",
        lane: OfficialCli,
        model: "",
        models: &[],
        auth: "",
        note: "Uses Pi JSON mode. Sign in with pi /login. Restricted modes disable extensions and MCP.",
    },
    Provider {
        id: "acp",
        name: "Custom ACP",
        lane: OpenAcp,
        model: "",
        models: &[],
        auth: "",
        note: "Connect a local Agent Client Protocol executable over standard input and output.",
    },
    Provider {
        id: "anthropic-api",
        name: "Anthropic API",
        lane: OfficialApiByok,
        model: "claude-sonnet-5-5",
        models: &["claude-sonnet-5-5", "claude-sonnet-4-6"],
        auth: "ANTHROPIC_API_KEY",
        note: "Uses Anthropic's Messages API with your developer API key.",
    },
    Provider {
        id: "openai-api",
        name: "OpenAI API",
        lane: OfficialApiByok,
        model: "gpt-5.4",
        models: &["gpt-5.4", "gpt-5.4-mini"],
        auth: "OPENAI_API_KEY",
        note: "Uses OpenAI's Responses API with your platform API key.",
    },
    Provider {
        id: "gemini-api",
        name: "Gemini API",
        lane: OfficialApiByok,
        model: "gemini-flash-latest",
        models: &["gemini-flash-latest"],
        auth: "GEMINI_API_KEY",
        note: "Uses the Gemini Developer API with your Google AI Studio API key.",
    },
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        lane: OfficialApiByok,
        model: "openrouter/auto",
        models: &["openrouter/auto"],
        auth: "OPENROUTER_API_KEY",
        note: "Uses the OpenRouter Chat Completions API with your OpenRouter API key.",
    },
    Provider {
        id: "ollama",
        name: "Ollama (Local)",
        lane: Local,
        model: "gemma4",
        models: &["gemma4"],
        auth: "",
        note: "Uses the Ollama chat endpoint with no API credential. The default endpoint is loopback.",
    },
];

const OLLAMA_URL: &str = "http://127.0.0.1:11434/api/chat";

fn provider(id: &str) -> Result<&'static Provider, String> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| "unknown agent provider".into())
}

/// Reports local CLI/adapter and credential configuration. Empty model lists
/// defer model selection to the installed harness.
pub fn discover_providers() -> Vec<ProviderStatus> {
    discover_with_paths(&BTreeMap::new())
}

/// Resolve once at setup time, then save the absolute path. Relative paths
/// must never change meaning when a thread moves to another project.
pub fn resolve_agent_binary(input: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(input);
    let path = if path.is_absolute() {
        path
    } else if path.file_name() == Some(std::ffi::OsStr::new(input)) {
        find_program(input).ok_or("Agent not found. Paste its absolute path instead.")?
    } else {
        return Err("Enter a command name or an absolute executable path".into());
    };
    validate_agent_binary(&path)?;
    Ok(path)
}

/// A user-selected executable must run directly. Never interpret a command line.
pub fn validate_agent_binary(path: &std::path::Path) -> Result<(), String> {
    if !path.is_absolute() || !is_executable(path) {
        return Err("Choose an absolute path to an executable file".into());
    }
    if is_shell(path) || path.canonicalize().is_ok_and(|p| is_shell(&p)) {
        return Err("Choose the agent executable itself, not a shell".into());
    }
    Ok(())
}

/// Discovery never launches a provider or inspects its login files.
pub fn discover_with_paths(paths: &BTreeMap<String, PathBuf>) -> Vec<ProviderStatus> {
    let curl = find_program("curl").is_some();
    let mut result: Vec<_> = PROVIDERS
        .iter()
        .map(|p| {
            let (available, detail) = match p.lane {
                OfficialCli | OpenAcp if paths.contains_key(p.id) => binary_status(&paths[p.id]),
                OfficialCli | OpenAcp if p.id != "acp" => match find_program(p.id) {
                    Some(bin) => (true, bin.display().to_string()),
                    None => (false, format!("Install {} and add it to PATH", p.name)),
                },
                OfficialCli | OpenAcp => match configured_acp() {
                    Ok((bin, _)) => (true, bin.display().to_string()),
                    Err(detail) => (false, detail),
                },
                OfficialApiByok => {
                    if api_key(p.auth).is_none() {
                        (false, format!("Set {}", p.auth))
                    } else if !curl {
                        (false, "Install curl and add it to PATH".into())
                    } else {
                        (true, format!("{} is configured", p.auth))
                    }
                }
                Local => match (curl, ollama_url(), find_program("ollama")) {
                    (false, _, _) => (false, "Install curl and add it to PATH".into()),
                    (_, Err(detail), _) => (false, detail),
                    (_, Ok(_), _) if env::var_os("ZEILE_OLLAMA_URL").is_some() => {
                        (true, "ZEILE_OLLAMA_URL is configured".into())
                    }
                    (_, _, Some(bin)) => (true, bin.display().to_string()),
                    _ => (false, "Install Ollama or set ZEILE_OLLAMA_URL".into()),
                },
            };
            ProviderStatus {
                id: p.id.into(),
                name: p.name.into(),
                lane: p.lane,
                lane_label: p.lane.label().into(),
                available,
                detail: redact_api_keys(&detail),
                default_model: p.model.into(),
                models: p.models.iter().map(|m| (*m).into()).collect(),
                compliance_note: p.note.into(),
            }
        })
        .collect();
    for (id, path) in paths {
        let Some(name) = id.strip_prefix("acp:") else {
            continue;
        };
        let (available, detail) = binary_status(path);
        result.push(ProviderStatus {
            id: id.clone(),
            name: name.to_owned(),
            lane: OpenAcp,
            lane_label: OpenAcp.label().into(),
            available,
            detail,
            default_model: String::new(),
            models: Vec::new(),
            compliance_note: "Local ACP executable. Uses its own sign-in.".into(),
        });
    }
    result
}

fn binary_status(path: &std::path::Path) -> (bool, String) {
    match validate_agent_binary(path) {
        Ok(()) => (true, redact_api_keys(&path.display().to_string())),
        Err(e) => (false, e),
    }
}

// Finder and graphical launchers often supply only the system PATH. Keep existing
// absolute entries first, never source shell startup files or walk a workspace.
fn search_dirs(path: &std::ffi::OsStr, home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    if let Some(home) = home.filter(|p| p.is_absolute()) {
        for suffix in [
            ".local/bin",
            ".opencode/bin",
            ".bun/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".local/share/mise/shims",
            ".local/share/pnpm",
            "Library/pnpm",
            ".cargo/bin",
            "bin",
            ".local/state/omarchy/agent-accounts/bin",
            ".asdf/shims",
            ".npm/bin",
            ".nvm/current/bin",
            ".yarn/bin",
        ] {
            dirs.push(home.join(suffix));
        }
    }
    #[cfg(unix)]
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

fn program_dirs() -> Vec<PathBuf> {
    search_dirs(&env::var_os("PATH").unwrap_or_default(), dirs::home_dir())
}

pub(crate) fn agent_path() -> Option<std::ffi::OsString> {
    env::join_paths(program_dirs()).ok()
}

pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    program_dirs()
        .into_iter()
        .map(|dir| {
            let exe = dir.join(name);
            if cfg!(windows) && exe.extension().is_none() {
                exe.with_extension("exe")
            } else {
                exe
            }
        })
        .find(|p| is_executable(p))
}

pub(crate) fn is_executable(path: &std::path::Path) -> bool {
    if cfg!(windows)
        && !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com"))
    {
        // Command automatically routes batch files through cmd.exe on Windows.
        return false;
    }
    path.metadata().is_ok_and(|m| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            m.is_file() && m.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        m.is_file()
    })
}

/// ACP commands can be configured as a JSON argv array in ZEILE_ACP_ARGV.
/// Keep legacy ACP threads resumable without advertising OpenCode twice.
pub(crate) fn acp_command() -> Result<(PathBuf, Vec<String>), String> {
    let configured = configured_acp();
    if configured.is_err()
        && env::var_os("ZEILE_ACP_ARGV").is_none()
        && let Some(bin) = find_program("opencode")
    {
        return Ok((bin, vec!["acp".into()]));
    }
    configured
}

fn configured_acp() -> Result<(PathBuf, Vec<String>), String> {
    if let Some(raw) = env::var_os("ZEILE_ACP_ARGV") {
        let args = raw
            .to_str()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .ok_or("ZEILE_ACP_ARGV must be a JSON array of executable and arguments")?;
        let (program, args) = args.split_first().ok_or("ZEILE_ACP_ARGV is empty")?;
        let path = PathBuf::from(program);
        let bin = if path.is_absolute() && is_executable(&path) {
            Some(path)
        } else if path.components().count() == 1 && path.file_name().is_some() {
            find_program(program)
        } else {
            None
        };
        let bin = bin.ok_or("ZEILE_ACP_ARGV executable was not found")?;
        if is_shell(&bin) || bin.canonicalize().is_ok_and(|bin| is_shell(&bin)) {
            return Err("ZEILE_ACP_ARGV must launch an ACP executable directly".into());
        }
        return Ok((bin, args.to_vec()));
    }
    if let Some(bin) = find_program("pi-acp") {
        return Ok((bin, Vec::new()));
    }
    Err("Choose an ACP binary or set ZEILE_ACP_ARGV".into())
}

fn is_shell(path: &std::path::Path) -> bool {
    path.file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "sh" | "bash"
                    | "dash"
                    | "ash"
                    | "zsh"
                    | "fish"
                    | "ksh"
                    | "csh"
                    | "tcsh"
                    | "cmd"
                    | "pwsh"
                    | "powershell"
            )
        })
}

pub(crate) fn api_key_names() -> impl Iterator<Item = &'static str> {
    PROVIDERS
        .iter()
        .filter_map(|p| (p.lane == OfficialApiByok).then_some(p.auth))
}

fn api_key(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.trim().is_empty())
}

pub(crate) fn configured_api_keys() -> Vec<String> {
    let mut keys: Vec<String> = api_key_names().filter_map(api_key).collect();
    keys.sort_by_key(|key| std::cmp::Reverse(key.len()));
    keys
}

pub(crate) fn redact_api_keys(text: &str) -> String {
    redact_secrets(text, &configured_api_keys())
}

pub(crate) fn redact_secrets(text: &str, keys: &[String]) -> String {
    keys.iter()
        .fold(text.to_owned(), |text, key| text.replace(key, "[redacted]"))
}

pub(crate) fn contains_api_key(value: &Value) -> bool {
    fn contains(value: &Value, key: &str) -> bool {
        match value {
            Value::String(s) => s.contains(key),
            Value::Array(values) => values.iter().any(|value| contains(value, key)),
            Value::Object(values) => values.values().any(|value| contains(value, key)),
            _ => false,
        }
    }
    configured_api_keys().iter().any(|key| contains(value, key))
}

/// Arguments for an official CLI invocation. Resolve the executable separately
/// and launch with argv rather than a shell command string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCliInvocation {
    pub program: &'static str,
    pub args: Vec<String>,
}

/// Builds CLI arguments without consulting the environment. The runner must
/// supply the prompt on stdin, including for resumed conversations.
/// Headless CLIs apply their own permissions. In Codex exec, approval mode
/// selects a read-only sandbox because there is no editor approval channel.
pub fn build_cli_invocation(
    provider_id: &str,
    model: &str,
    runtime_mode: RuntimeMode,
    session_id: Option<&str>,
) -> Result<AgentCliInvocation, String> {
    let p = provider(provider_id)?;
    let session_id = session_id.filter(|id| !id.is_empty());
    if model.starts_with('-') || session_id.is_some_and(|id| id.starts_with('-')) {
        return Err("agent model and session IDs cannot begin with '-'".into());
    }
    let mut args: Vec<String> = Vec::new();
    let mut push = |values: &[&str]| args.extend(values.iter().map(|value| (*value).to_owned()));
    match p.id {
        "claude" => {
            let mode = match runtime_mode {
                RuntimeMode::ApprovalRequired => "default",
                RuntimeMode::AutoAcceptEdits => "acceptEdits",
                RuntimeMode::FullAccess => "bypassPermissions",
            };
            push(&[
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                mode,
            ]);
            if !model.is_empty() {
                push(&["--model", model]);
            }
            if let Some(session_id) = session_id {
                push(&["--resume", session_id]);
            }
        }
        "codex" => {
            let sandbox = match runtime_mode {
                RuntimeMode::ApprovalRequired => "read-only",
                RuntimeMode::AutoAcceptEdits => "workspace-write",
                RuntimeMode::FullAccess => "danger-full-access",
            };
            // The documented exec replacement for the removed --full-auto flag.
            push(&["exec", "--sandbox", sandbox]);
            if session_id.is_some() {
                push(&["resume"]);
            }
            push(&["--json"]);
            if !model.is_empty() {
                push(&["--model", model]);
            }
            push(&["--"]);
            if let Some(session_id) = session_id {
                push(&[session_id]);
            }
            push(&["-"]);
        }
        "pi" => {
            push(&["--mode", "json", "--print"]);
            // Pi print mode has no permission dialog. Restrict its tool set instead.
            if runtime_mode != RuntimeMode::FullAccess {
                let tools = if runtime_mode == RuntimeMode::AutoAcceptEdits {
                    "read,grep,find,ls,edit,write"
                } else {
                    "read,grep,find,ls"
                };
                push(&["--no-extensions", "--no-mcp", "--tools", tools]);
            }
            if !model.is_empty() {
                push(&["--model", model]);
            }
            if let Some(id) = session_id {
                if !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                {
                    return Err("Invalid Pi session ID".into());
                }
                push(&["--session", id]);
            }
            // The runner supplies the prompt on stdin. Pi treats @arguments as files.
        }
        "gemini" => {
            let mode = match runtime_mode {
                RuntimeMode::ApprovalRequired => "default",
                RuntimeMode::AutoAcceptEdits => "auto_edit",
                RuntimeMode::FullAccess => "yolo",
            };
            push(&["--output-format", "stream-json", "--approval-mode", mode]);
            if !model.is_empty() {
                push(&["--model", model]);
            }
            if let Some(session_id) = session_id {
                push(&["--resume", session_id]);
            }
        }
        _ => return Err("provider does not use a prompt CLI".into()),
    }
    Ok(AgentCliInvocation {
        program: p.id,
        args,
    })
}

/// Contains authentication material and intentionally has no Debug implementation.
pub(crate) struct HttpInvocation {
    pub(crate) args: Vec<String>,
    pub(crate) config: String,
    pub(crate) whole_response: bool,
}

pub(crate) fn http_invocation(
    id: &str,
    model: &str,
    session_id: Option<&str>,
    prompt: &str,
    files: &[crate::AgentAttachment],
) -> Result<HttpInvocation, String> {
    let p = provider(id)?;
    let key = if p.lane == OfficialApiByok {
        Some(api_key(p.auth).ok_or_else(|| format!("Set {}", p.auth))?)
    } else {
        None
    };
    let url = if id == "ollama" {
        ollama_url()?
    } else {
        String::new()
    };
    build_http_invocation(id, model, session_id, prompt, key.as_deref(), &url, files)
}

fn ollama_url() -> Result<String, String> {
    let url = env::var("ZEILE_OLLAMA_URL").unwrap_or_else(|_| OLLAMA_URL.into());
    let authority = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .and_then(|rest| rest.split('/').next());
    if !authority.is_some_and(|host| !host.is_empty() && !host.contains(['@', '?', '#', '\\']))
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("ZEILE_OLLAMA_URL must be an HTTP(S) URL without embedded credentials".into());
    }
    Ok(url)
}

fn http_headers(id: &str, key: Option<&str>) -> Result<String, String> {
    let mut config = "header = \"Content-Type: application/json\"\n".to_owned();
    if provider(id)?.lane == OfficialApiByok {
        let key = key
            .filter(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or("missing or invalid provider API key")?;
        let header = match id {
            "anthropic-api" => {
                config.push_str("header = \"anthropic-version: 2026-10-21\"\n");
                format!("x-api-key: {key}")
            }
            "gemini-api" => format!("x-goog-api-key: {key}"),
            _ => format!("Authorization: Bearer {key}"),
        };
        config.push_str(&format!("header = {}\n", curl_quote(&header)));
    }
    Ok(config)
}

pub(crate) fn catalog_config(id: &str, cursor: Option<&str>) -> Result<String, String> {
    let p = provider(id)?;
    let mut config = http_headers(id, api_key(p.auth).as_deref())?;
    let mut url = match id {
        "anthropic-api" => "https://api.anthropic.com/v1/models?limit=1000".into(),
        "openai-api" => "https://api.openai.com/v1/models".into(),
        "gemini-api" => {
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000".into()
        }
        "openrouter" => "https://openrouter.ai/api/v1/models".into(),
        "ollama" => format!(
            "{}/api/tags",
            ollama_url()?
                .strip_suffix("/api/chat")
                .ok_or("Expected an Ollama chat URL")?
        ),
        _ => return Err("Not an HTTP model catalog".into()),
    };
    if let Some(c) = cursor {
        if c.len() > 2048 {
            return Err("Invalid cursor".into());
        }
        url.push_str(if id == "gemini-api" {
            "&pageToken="
        } else {
            "&after_id="
        });
        for byte in c.bytes() {
            url.push_str(&format!("%{byte:02X}"))
        }
    }
    config.push_str(&format!("url = {}\n", curl_quote(&url)));
    Ok(config)
}

fn build_http_invocation(
    id: &str,
    model: &str,
    session_id: Option<&str>,
    prompt: &str,
    key: Option<&str>,
    ollama_url: &str,
    files: &[crate::AgentAttachment],
) -> Result<HttpInvocation, String> {
    let p = provider(id)?;
    let model = if model.is_empty() { p.model } else { model };
    let mut config = http_headers(id, key)?;
    let (url, mut body) = match id {
        "anthropic-api" => (
            "https://api.anthropic.com/v1/messages".into(),
            json!({"model": model, "stream": true, "max_tokens": 4096,
                "messages": [{"role": "user", "content": prompt}]}),
        ),
        "openai-api" => {
            let mut body = json!({"model": model, "stream": true, "input": prompt});
            if let Some(id) = session_id.filter(|id| !id.is_empty()) {
                body["previous_response_id"] = json!(id);
            }
            ("https://api.openai.com/v1/responses".into(), body)
        }
        "gemini-api" => {
            if !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return Err("invalid Gemini API model name".into());
            }
            (
                format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                ),
                json!({"contents": [{"role": "user", "parts": [{"text": prompt}]}]}),
            )
        }
        "openrouter" | "ollama" => (
            if id == "ollama" {
                ollama_url.into()
            } else {
                "https://openrouter.ai/api/v1/chat/completions".into()
            },
            json!({"model": model, "stream": true, "messages": [{"role": "user", "content": prompt}]}),
        ),
        _ => return Err("provider does not use the HTTP transport".into()),
    };
    if !files.is_empty() {
        let parts = crate::agent_media::content(id, prompt, files);
        match id {
            "gemini-api" => body["contents"][0]["parts"] = parts,
            "openai-api" => body["input"] = json!([{"role":"user","content":parts}]),
            "ollama" => body["messages"][0]["images"] = parts,
            _ => body["messages"][0]["content"] = parts,
        }
    }
    // Keep headers, URLs and request bodies out of the process list.
    config.push_str(&format!(
        "url = {}\ndata-raw = {}\n",
        curl_quote(&url),
        curl_quote(&body.to_string())
    ));
    let protocols = if id == "ollama" {
        "=http,https"
    } else {
        "=https"
    };
    // -q must be first to disable ~/.curlrc, which can enable tracing or redirects.
    let args = [
        "-q",
        "-K",
        "-",
        "--silent",
        "--fail",
        "--no-buffer",
        "--globoff",
        "--proto",
        protocols,
        "--connect-timeout",
        "15",
    ]
    .map(str::to_owned)
    .to_vec();
    Ok(HttpInvocation {
        args,
        config,
        whole_response: id == "gemini-api",
    })
}

fn curl_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A protocol frame may carry several events, such as a tool call and its files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentStreamChunk {
    pub events: Vec<AgentStreamEvent>,
    pub cost_usd: Option<f64>,
    pub(crate) text_frame: Option<TextFrame>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextFrame {
    Partial(String),
    Final(String),
}

/// Encodes a newline-framed ACP request. Embedded newlines in parameters are
/// escaped by JSON serialization.
pub fn build_acp_request(id: u64, method: &str, params: Value) -> String {
    acp_frame(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
}

/// Parses a single JSON-RPC 2.0 frame for ACP stdio.
pub fn parse_acp_line(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    (v["jsonrpc"].as_str()? == "2.0").then_some(v)
}

pub(crate) fn acp_frame(value: Value) -> String {
    format!("{value}\n")
}

/// Decodes a provider's NDJSON record, ACP notification, or SSE data line.
/// Gemini generateContent passes its whole JSON response as one frame.
pub fn parse_stream_line(provider_id: &str, line: &str) -> Option<AgentStreamChunk> {
    let mut chunk = AgentStreamChunk::default();
    let line = line.trim();
    let line = line.strip_prefix("data:").map_or(line, str::trim);
    if provider_id == "openrouter" && line == "[DONE]" {
        chunk.complete(0);
        return Some(chunk);
    }
    let v: Value = if provider_id == "acp" {
        parse_acp_line(line)?
    } else {
        serde_json::from_str(line).ok()?
    };
    match provider_id {
        "claude" => {
            if v["type"] == "system" && v["subtype"] == "init" {
                let mut report = Vec::new();
                for (field, label) in [
                    ("skills", "Skills"),
                    ("mcp_servers", "MCP"),
                    ("tools", "Tools"),
                ] {
                    if let Some(list) = v[field].as_array() {
                        let names = list
                            .iter()
                            .filter_map(|x| {
                                let name = x.as_str().or_else(|| x["name"].as_str())?;
                                if name.len() > 96
                                    || !name
                                        .chars()
                                        .all(|c| c.is_alphanumeric() || "._-".contains(c))
                                {
                                    return None;
                                }
                                Some(match x["status"].as_str() {
                                    Some(
                                        status @ ("connected" | "failed" | "pending" | "disabled"
                                        | "needs-auth"),
                                    ) => format!("{name} ({status})"),
                                    _ => name.into(),
                                })
                            })
                            .take(80)
                            .collect::<Vec<String>>();
                        report.push(format!("{label} · {}", names.join(", ")));
                    }
                }
                if !report.is_empty() {
                    chunk
                        .events
                        .push(AgentStreamEvent::Inventory(report.join("\n")));
                }
            }
            parse_claude(&v, &mut chunk);
            let parent = string(&v["parent_tool_use_id"]);
            chunk.text_frame = match string(&v["type"]) {
                "stream_event" | "content_block_delta" | "content_block_start"
                    if chunk
                        .events
                        .iter()
                        .any(|e| matches!(e, AgentStreamEvent::Delta(_))) =>
                {
                    Some(TextFrame::Partial(parent.into()))
                }
                "assistant" => Some(TextFrame::Final(parent.into())),
                _ => None,
            };
        }
        "codex" => parse_codex(&v, &mut chunk),
        "gemini" => parse_gemini(&v, &mut chunk),
        "pi" => parse_pi(&v, &mut chunk),
        "acp" | "opencode" => parse_acp_update(&v, &mut chunk),
        "anthropic-api" => {
            parse_claude(&v, &mut chunk);
            if v["type"] == "message_stop" {
                chunk.complete(0);
            }
        }
        "openai-api" => match string(&v["type"]) {
            "response.output_text.delta" | "response.refusal.delta" => chunk.delta(&v["delta"]),
            "response.completed" => {
                chunk.session(&v["response"]["id"]);
                chunk.complete(0);
            }
            "response.failed" | "response.incomplete" | "error" => {
                chunk.fail("OpenAI API did not complete the response");
            }
            _ => {}
        },
        "gemini-api" => {
            if let Some(first) = v["candidates"].get(0) {
                for part in array(&first["content"]["parts"]) {
                    if part["thought"] != true {
                        chunk.delta(&part["text"]);
                    }
                }
                if chunk.events.is_empty() {
                    chunk.fail("Gemini API returned no assistant text");
                } else {
                    chunk.complete(0);
                }
            } else {
                chunk.fail("Gemini API returned no response candidate");
            }
        }
        "openrouter" => {
            if !v["error"].is_null() {
                chunk.fail("OpenRouter returned an error");
            } else if let Some(first) = v["choices"].get(0) {
                chunk.delta(&first["delta"]["content"]);
                if first["finish_reason"] == "error" {
                    chunk.fail("OpenRouter did not complete the response");
                }
            }
        }
        "ollama" => {
            if !v["error"].is_null() {
                chunk.fail("Ollama returned an error");
            } else {
                chunk.delta(&v["message"]["content"]);
                if v["done"] == true {
                    chunk.complete(v["total_duration"].as_u64().unwrap_or_default() / 1_000_000);
                }
            }
        }
        _ => return None,
    }
    if let Some(usage) = provider_usage(provider_id, &v) {
        chunk.events.push(AgentStreamEvent::Usage(usage));
    }
    (!chunk.events.is_empty() || chunk.cost_usd.is_some()).then_some(chunk)
}

impl AgentStreamChunk {
    fn delta(&mut self, value: &Value) {
        if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
            self.events.push(AgentStreamEvent::Delta(s.into()));
        }
    }

    fn session(&mut self, value: &Value) {
        if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
            self.events.push(AgentStreamEvent::SessionId(s.into()));
        }
    }

    fn tool(&mut self, call: AgentToolCall) {
        self.events.push(AgentStreamEvent::ToolCall(call));
    }

    fn file(&mut self, path: &Value, summary: &Value) {
        if let Some(path) = path.as_str().filter(|p| !p.is_empty()) {
            self.events
                .push(AgentStreamEvent::FileChanged(AgentFileChange {
                    path: path.into(),
                    summary: string(summary).into(),
                    ..AgentFileChange::default()
                }));
        }
    }

    fn complete(&mut self, duration_ms: u64) {
        self.events
            .push(AgentStreamEvent::Completed { duration_ms });
    }

    fn fail(&mut self, note: &str) {
        self.events.push(AgentStreamEvent::Failed(note.into()));
    }
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

// Only token counts from structured provider frames. Context windows are
// capacities, never a proxy for tokens spent on a request.
fn provider_usage(provider: &str, v: &Value) -> Option<crate::AgentUsage> {
    let u = match provider {
        "ollama" => v,
        "gemini" => &v["stats"],
        "gemini-api" => &v["usageMetadata"],
        "openai-api" => &v["response"]["usage"],
        "pi" if v["type"] == "message_end" => &v["message"]["usage"],
        "anthropic-api" if v["type"] == "message_start" => &v["message"]["usage"],
        "opencode" | "acp" => &v["result"]["usage"],
        _ => &v["usage"],
    };
    let get = |names: &[&str]| names.iter().find_map(|k| u[*k].as_u64());
    let usage = crate::AgentUsage {
        input: get(&[
            "input_tokens",
            "prompt_tokens",
            "promptTokenCount",
            "input",
            "prompt_eval_count",
            "inputTokens",
        ]),
        output: get(&[
            "output_tokens",
            "completion_tokens",
            "candidatesTokenCount",
            "output",
            "eval_count",
            "outputTokens",
        ]),
        cached: get(&[
            "cached_input_tokens",
            "cache_read_input_tokens",
            "cachedContentTokenCount",
            "cacheRead",
            "cachedReadTokens",
            "cached",
        ])
        .or_else(|| u["input_tokens_details"]["cached_tokens"].as_u64())
        .or_else(|| u["prompt_tokens_details"]["cached_tokens"].as_u64()),
    };
    (usage != Default::default()).then_some(usage)
}

fn tool_output(v: &Value) -> String {
    let mut out = String::new();
    if let Some(code) = v["exit_code"].as_i64() {
        out = format!("Exit {code}\n");
    }
    let mut append = |s: &str| {
        if out.len() >= 16384 {
            return;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for c in s.chars() {
            if out.len() >= 16384 {
                out.push_str("\n… Output truncated");
                break;
            }
            if matches!(c, '\t' | '\n') || !c.is_control() {
                out.push(c);
            }
        }
    };
    for data in [
        &v["aggregated_output"],
        &v["output"],
        &v["result"]["content"],
        &v["content"],
        &v["rawOutput"],
    ] {
        if let Some(s) = data.as_str() {
            append(s);
            break;
        }
        for item in array(data) {
            if let Some(s) = item["text"]
                .as_str()
                .or_else(|| item["content"]["text"].as_str())
            {
                append(s);
            }
        }
    }
    out
}

fn tool_use(v: &Value, id: &Value, input: &Value) -> AgentToolCall {
    AgentToolCall {
        output: String::new(),
        id: string(id).into(),
        name: v["name"]
            .as_str()
            .or_else(|| v["tool_name"].as_str())
            .unwrap_or_default()
            .into(),
        summary: input["command"]
            .as_str()
            .or_else(|| input["description"].as_str())
            .unwrap_or_default()
            .into(),
        file_path: input["file_path"]
            .as_str()
            .or_else(|| input["path"].as_str())
            .map(str::to_owned),
        status: "running".into(),
        duration_ms: 0,
    }
}

/// Says what a call of the running editor's own tools is about. Their arguments hold whole
/// modules, so the history keeps only the agent's note or what the call names.
fn describe_live(call: &mut AgentToolCall, input: &Value) {
    let tool = call.name.rsplit("__").next().unwrap_or_default();
    if !tool.starts_with("zeile_") {
        return;
    }
    if let Some(text) = ["note", "name", "query", "expression"]
        .iter()
        .filter_map(|key| input[key].as_str())
        .find(|text| !text.is_empty())
    {
        call.summary = text
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect();
    }
}

fn tool_result(v: &Value, id: &Value) -> AgentToolCall {
    AgentToolCall {
        output: tool_output(v),
        id: string(id).into(),
        status: if v["is_error"] == true || matches!(string(&v["status"]), "error" | "failed") {
            "failed".into()
        } else {
            "completed".into()
        },
        duration_ms: v["duration_ms"].as_u64().unwrap_or_default(),
        ..AgentToolCall::default()
    }
}

fn parse_claude(v: &Value, chunk: &mut AgentStreamChunk) {
    match string(&v["type"]) {
        "system" if v["subtype"] == "init" => chunk.session(&v["session_id"]),
        "assistant" | "user" => {
            for block in array(&v["message"]["content"]) {
                match string(&block["type"]) {
                    "text" if v["type"] == "assistant" => chunk.delta(&block["text"]),
                    "tool_use" => {
                        let mut call = tool_use(block, &block["id"], &block["input"]);
                        describe_live(&mut call, &block["input"]);
                        chunk.tool(call);
                    }
                    "tool_result" => chunk.tool(tool_result(block, &block["tool_use_id"])),
                    _ => {}
                }
            }
        }
        "stream_event" => parse_claude(&v["event"], chunk),
        "content_block_start" if v["content_block"]["type"] == "text" => {
            chunk.delta(&v["content_block"]["text"]);
        }
        "content_block_delta"
            if v["delta"]["type"] == "text_delta" || v["delta"]["type"].is_null() =>
        {
            chunk.delta(&v["delta"]["text"]);
        }
        "tool_use" => chunk.tool(tool_use(v, &v["id"], &v["input"])),
        "tool_result" => chunk.tool(tool_result(v, &v["tool_use_id"])),
        "result" => {
            chunk.session(&v["session_id"]);
            chunk.cost_usd = v["total_cost_usd"]
                .as_f64()
                .or_else(|| v["cost_usd"].as_f64());
            if v["is_error"] == true || v["subtype"].as_str().is_some_and(|s| s != "success") {
                chunk.fail("Claude Code reported a failed turn");
            } else {
                chunk.complete(v["duration_ms"].as_u64().unwrap_or_default());
            }
        }
        "error" => chunk.fail("Claude provider reported an error"),
        _ => {}
    }
}

fn parse_codex(v: &Value, chunk: &mut AgentStreamChunk) {
    match string(&v["type"]) {
        "thread.started" => {
            chunk.session(v.get("thread_id").unwrap_or(&v["session_id"]));
        }
        "turn.completed" => chunk.complete(v["duration_ms"].as_u64().unwrap_or_default()),
        // Standalone error records can be followed by a successful retry.
        "turn.failed" => chunk.fail("Codex CLI reported a failed turn"),
        "item.started" | "item.completed" if v["item"].is_object() => {
            let item = &v["item"];
            let item_type = string(&item["type"]);
            let completed = v["type"] == "item.completed";
            match item_type {
                "agent_message" if completed => chunk.delta(&item["text"]),
                "command_execution" | "file_change" | "mcp_tool_call" | "web_search" => {
                    let failed = item["status"] == "failed"
                        || item["exit_code"].as_i64().is_some_and(|code| code != 0);
                    let status = match (completed, failed) {
                        (_, true) => "failed",
                        (true, false) => "completed",
                        _ => "running",
                    };
                    let file = array(&item["changes"])
                        .first()
                        .and_then(|f| f["path"].as_str());
                    let mut call = AgentToolCall {
                        output: tool_output(item),
                        id: string(&item["id"]).into(),
                        name: item["tool"].as_str().unwrap_or(item_type).into(),
                        summary: item["command"]
                            .as_str()
                            .or_else(|| item["query"].as_str())
                            .unwrap_or_default()
                            .into(),
                        file_path: file.map(str::to_owned),
                        status: status.into(),
                        duration_ms: item["duration_ms"].as_u64().unwrap_or_default(),
                    };
                    describe_live(&mut call, &item["arguments"]);
                    chunk.tool(call);
                    if completed && !failed && item_type == "file_change" {
                        for change in array(&item["changes"]) {
                            chunk.file(&change["path"], &change["kind"]);
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn parse_pi(v: &Value, chunk: &mut AgentStreamChunk) {
    let msg = &v["message"];
    match string(&v["type"]) {
        "session" => chunk.session(&v["id"]),
        "message_update" if v["assistantMessageEvent"]["type"] == "text_delta" => {
            chunk.delta(&v["assistantMessageEvent"]["delta"]);
            if !chunk.events.is_empty() {
                chunk.text_frame = Some(TextFrame::Partial(String::new()));
            }
        }
        "message_end" if msg["role"] == "assistant" => {
            for part in array(&msg["content"]) {
                if part["type"] == "text" {
                    chunk.delta(&part["text"]);
                }
            }
            chunk.text_frame = Some(TextFrame::Final(String::new()));
            if matches!(string(&msg["stopReason"]), "error" | "aborted") {
                let error = string(&msg["errorMessage"]).to_ascii_lowercase();
                chunk.fail(if msg["stopReason"] == "aborted" {
                    "Pi interrupted the turn."
                } else if ["quota", "429", "rate limit"]
                    .iter()
                    .any(|k| error.contains(k))
                {
                    "Pi reported a quota or rate limit. Retry later or switch models."
                } else if ["401", "unauthorized", "api key", "authentication"]
                    .iter()
                    .any(|k| error.contains(k))
                {
                    "Pi authentication failed. Run /login in Pi."
                } else if error.contains("context") {
                    "Pi reported a context error. Try a shorter prompt or a new thread."
                } else if error.contains("model") {
                    "Pi reported a model error. Refresh models or select another one."
                } else if error.contains("network") || error.contains("timeout") {
                    "Pi lost its connection. Check the network and retry."
                } else {
                    "Pi stopped with a provider error. Check the session in Pi."
                });
            }
        }
        "tool_execution_start" => {
            let mut call = tool_use(v, &v["toolCallId"], &v["args"]);
            call.name = string(&v["toolName"]).into();
            describe_live(&mut call, &v["args"]);
            chunk.tool(call);
        }
        "tool_execution_end" => {
            let mut call = tool_result(v, &v["toolCallId"]);
            call.name = string(&v["toolName"]).into();
            call.duration_ms = v["durationMs"].as_u64().unwrap_or_default();
            if v["isError"] == true {
                call.status = "failed".into();
            }
            chunk.tool(call);
        }
        "agent_settled" if v["aborted"] == true => chunk.fail("Pi aborted the turn"),
        "agent_end" if v["willRetry"] != true => chunk.complete(0),
        "agent_settled" => chunk.complete(0),
        _ => {}
    }
}

fn parse_gemini(v: &Value, chunk: &mut AgentStreamChunk) {
    match string(&v["type"]) {
        "init" => chunk.session(&v["session_id"]),
        "message" if v["role"] == "assistant" => chunk.delta(&v["content"]),
        "tool_use" => chunk.tool(tool_use(v, &v["tool_id"], &v["parameters"])),
        "tool_result" => chunk.tool(tool_result(v, &v["tool_id"])),
        "result" if v["status"] == "error" => chunk.fail("Gemini CLI reported a failed turn"),
        "result" => chunk.complete(v["stats"]["duration_ms"].as_u64().unwrap_or_default()),
        "error" if v["severity"] == "fatal" => chunk.fail("Gemini CLI reported an error"),
        _ => {}
    }
}

fn parse_acp_update(v: &Value, chunk: &mut AgentStreamChunk) {
    if v["method"] != "session/update" {
        return;
    }
    let update = &v["params"]["update"];
    match string(&update["sessionUpdate"]) {
        "agent_message_chunk" if update["content"]["type"] == "text" => {
            chunk.delta(&update["content"]["text"]);
        }
        "tool_call" | "tool_call_update" => {
            let call_id = string(&update["toolCallId"]);
            let path = array(&update["locations"])
                .first()
                .and_then(|loc| loc["path"].as_str());
            chunk.tool(AgentToolCall {
                output: tool_output(update),
                id: call_id.into(),
                name: string(&update["kind"]).into(),
                summary: string(&update["title"]).into(),
                file_path: path.map(str::to_owned),
                status: string(&update["status"]).into(),
                duration_ms: 0,
            });
            if update["status"] == "completed" {
                for content in array(&update["content"]) {
                    if content["type"] == "diff"
                        && let Some(path) = content["path"].as_str().filter(|path| !path.is_empty())
                    {
                        let (_, added, removed) = diff_line_summary(
                            string(&content["oldText"]),
                            string(&content["newText"]),
                        );
                        chunk
                            .events
                            .push(AgentStreamEvent::FileChanged(AgentFileChange {
                                path: path.into(),
                                added,
                                removed,
                                summary: string(&update["title"]).into(),
                            }));
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(provider: &str, value: Value) -> Vec<AgentStreamEvent> {
        parse_stream_line(provider, &value.to_string())
            .expect("recognized event")
            .events
    }

    #[test]
    #[cfg(unix)]
    fn finder_discovery_keeps_absolute_precedence_and_no_workspace_entries() {
        assert!(resolve_agent_binary("./agent").is_err());
        assert!(resolve_agent_binary("sh").is_err());
        assert!(resolve_agent_binary("echo").unwrap().is_absolute());
        let dirs = search_dirs(
            std::ffi::OsStr::new("/usr/bin:.:/usr/bin::bin"),
            Some("/Users/demo".into()),
        );
        assert!(dirs.iter().all(|p| p.is_absolute()));
        assert_eq!(dirs[0], std::path::Path::new("/usr/bin"));
        for dir in [
            "/usr/bin",
            "/opt/homebrew/bin",
            "/Users/demo/.local/bin",
            "/Users/demo/.opencode/bin",
            "/Users/demo/.local/share/mise/shims",
        ] {
            assert_eq!(
                dirs.iter()
                    .filter(|p| p.as_path() == std::path::Path::new(dir))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn pi_restricts_tools_and_session_arguments() {
        let args = build_cli_invocation("pi", "", RuntimeMode::ApprovalRequired, None)
            .unwrap()
            .args;
        assert!(args.contains(&"read,grep,find,ls".to_owned()));
        assert!(
            !args
                .iter()
                .any(|s| s.contains("bash") || s.contains("write"))
        );
        assert!(
            build_cli_invocation("pi", "", RuntimeMode::FullAccess, Some("../../session")).is_err()
        );
        let error = parse_stream_line(
            "pi",
            r#"{"type":"message_end","message":{"role":"assistant","stopReason":"error"}}"#,
        )
        .unwrap();
        assert!(matches!(
            error.events.last(),
            Some(AgentStreamEvent::Failed(_))
        ));
    }

    #[test]
    fn provider_registry_reports_each_auth_lane() {
        let providers = discover_providers();
        let registrations: Vec<_> = providers.iter().map(|p| (p.id.as_str(), p.lane)).collect();
        assert_eq!(
            registrations,
            [
                ("claude", OfficialCli),
                ("codex", OfficialCli),
                ("gemini", OfficialCli),
                ("opencode", OpenAcp),
                ("pi", OfficialCli),
                ("acp", OpenAcp),
                ("anthropic-api", OfficialApiByok),
                ("openai-api", OfficialApiByok),
                ("gemini-api", OfficialApiByok),
                ("openrouter", OfficialApiByok),
                ("ollama", Local),
            ]
        );
        assert_eq!(
            providers
                .iter()
                .map(|p| p.lane_label.as_str())
                .collect::<Vec<_>>(),
            [
                "Official CLI",
                "Official CLI",
                "Official CLI",
                "Open ACP",
                "Official CLI",
                "Open ACP",
                "Official API (BYOK)",
                "Official API (BYOK)",
                "Official API (BYOK)",
                "Official API (BYOK)",
                "Local"
            ]
        );
        assert!(
            providers
                .iter()
                .all(|p| !p.detail.is_empty() && !p.compliance_note.is_empty())
        );
        let json = serde_json::to_string(&providers).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<ProviderStatus>>(&json).unwrap(),
            providers
        );
        for mode in [
            RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::FullAccess,
        ] {
            assert_eq!(RuntimeMode::parse(mode.id()), Some(mode));
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(mode.id()));
        }
        assert_eq!(RuntimeMode::parse("unknown"), None);
    }

    #[test]
    fn cli_invocations_read_prompts_from_stdin() {
        let claude = build_cli_invocation(
            "claude",
            "sonnet",
            RuntimeMode::AutoAcceptEdits,
            Some("session"),
        )
        .unwrap();
        assert_eq!(claude.program, "claude");
        assert_eq!(
            claude.args,
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                "acceptEdits",
                "--model",
                "sonnet",
                "--resume",
                "session"
            ]
        );
        let codex =
            build_cli_invocation("codex", "", RuntimeMode::ApprovalRequired, Some("thread"))
                .unwrap();
        assert_eq!(
            codex.args,
            [
                "exec",
                "--sandbox",
                "read-only",
                "resume",
                "--json",
                "--",
                "thread",
                "-"
            ]
        );
        let codex =
            build_cli_invocation("codex", "gpt-5.4", RuntimeMode::AutoAcceptEdits, None).unwrap();
        assert_eq!(
            codex.args,
            [
                "exec",
                "--sandbox",
                "workspace-write",
                "--json",
                "--model",
                "gpt-5.4",
                "--",
                "-"
            ]
        );
        let gemini = build_cli_invocation("gemini", "", RuntimeMode::FullAccess, None).unwrap();
        assert_eq!(
            gemini.args,
            ["--output-format", "stream-json", "--approval-mode", "yolo",]
        );
        assert!(build_cli_invocation("anthropic-api", "", RuntimeMode::FullAccess, None).is_err());
    }

    #[test]
    fn gemini_usage_includes_cached_tokens() {
        let u = provider_usage(
            "gemini",
            &serde_json::json!({"stats":{"input_tokens":100,"output_tokens":20,"cached":40}}),
        )
        .unwrap();
        assert_eq!(
            (u.input, u.output, u.cached),
            (Some(100), Some(20), Some(40))
        );
    }

    #[test]
    fn claude_assistant_partial_tools_and_result_are_decoded() {
        let assistant = events(
            "claude",
            json!({"type":"assistant","message":{"content":[
                {"type":"text","text":"Hello "},
                {"type":"tool_use","id":"write1","name":"Write","input":{"file_path":"a.rs"}},
            ]}}),
        );
        assert_eq!(assistant[0], AgentStreamEvent::Delta("Hello ".into()));
        let AgentStreamEvent::ToolCall(call) = &assistant[1] else {
            panic!("expected tool call")
        };
        assert_eq!(
            (
                call.id.as_str(),
                call.name.as_str(),
                call.file_path.as_deref()
            ),
            ("write1", "Write", Some("a.rs"))
        );

        assert_eq!(
            events(
                "claude",
                json!({"type":"stream_event","event":{"type":"content_block_delta",
                "delta":{"type":"text_delta","text":"world"}}})
            ),
            [AgentStreamEvent::Delta("world".into())],
        );
        let result = events(
            "claude",
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"write1","is_error":true},
            ]}}),
        );
        assert!(
            matches!(&result[..], [AgentStreamEvent::ToolCall(call)] if call.id == "write1" && call.status == "failed")
        );

        let chunk = parse_stream_line(
            "claude",
            r#"{"type":"result","subtype":"success",
            "session_id":"abc","duration_ms":42,"total_cost_usd":0.1}"#,
        )
        .unwrap();
        assert_eq!(chunk.cost_usd, Some(0.1));
        assert_eq!(
            chunk.events,
            [
                AgentStreamEvent::SessionId("abc".into()),
                AgentStreamEvent::Completed { duration_ms: 42 }
            ]
        );
        assert!(parse_stream_line("claude", "{bad json}").is_none());
    }

    #[test]
    fn codex_jsonl_reports_commands_files_and_turn_status() {
        assert_eq!(
            events("codex", json!({"type":"thread.started","thread_id":"c"})),
            [AgentStreamEvent::SessionId("c".into())]
        );
        assert_eq!(
            events(
                "codex",
                json!({"type":"item.completed","item":{"type":"agent_message","text":"Done"}})
            ),
            [AgentStreamEvent::Delta("Done".into())]
        );
        let cmd = events(
            "codex",
            json!({"type":"item.completed","item":{
                "id":"item_1","type":"command_execution","command":"git status","exit_code":2
            }}),
        );
        assert!(
            matches!(&cmd[..], [AgentStreamEvent::ToolCall(call)] if call.summary == "git status" && call.status == "failed")
        );
        let changes = events(
            "codex",
            json!({"type":"item.completed","item":{
                "id":"item_2","type":"file_change","status":"completed","changes":[
                    {"path":"one.rs","kind":"add"}, {"path":"two.rs","kind":"update"}
                ]
            }}),
        );
        assert!(
            matches!(&changes[..], [AgentStreamEvent::ToolCall(_), AgentStreamEvent::FileChanged(first),
            AgentStreamEvent::FileChanged(second)] if first.path == "one.rs" && second.path == "two.rs")
        );
        assert_eq!(
            events(
                "codex",
                json!({"type":"turn.completed","usage":{"input_tokens":2}})
            ),
            [
                AgentStreamEvent::Completed { duration_ms: 0 },
                AgentStreamEvent::Usage(crate::AgentUsage {
                    input: Some(2),
                    ..Default::default()
                })
            ]
        );
    }

    #[test]
    fn calls_of_the_editors_tools_show_their_note() {
        let input = json!({"name":"timer","source":"import editor","note":"Bigger digits"});
        for (provider, value) in [
            (
                "claude",
                json!({"type":"assistant","message":{"content":[
                    {"type":"tool_use","id":"1","name":"mcp__zeile__zeile_put","input":input}]}}),
            ),
            (
                "codex",
                json!({"type":"item.started","item":{"id":"1","type":"mcp_tool_call",
                    "server":"zeile","tool":"zeile_put","arguments":input}}),
            ),
            (
                "pi",
                json!({"type":"tool_execution_start","toolCallId":"1",
                    "toolName":"mcp__zeile__zeile_put","args":input}),
            ),
        ] {
            let events = events(provider, value);
            let AgentStreamEvent::ToolCall(call) = &events[0] else {
                panic!("{provider}: {events:?}")
            };
            assert_eq!(call.summary, "Bigger digits", "{provider}");
        }
    }

    #[test]
    fn gemini_stream_filters_user_messages_and_decodes_results() {
        assert_eq!(
            events("gemini", json!({"type":"init","session_id":"g"})),
            [AgentStreamEvent::SessionId("g".into())]
        );
        assert!(
            parse_stream_line(
                "gemini",
                r#"{"type":"message","role":"user","content":"prompt"}"#
            )
            .is_none()
        );
        assert_eq!(
            events(
                "gemini",
                json!({"type":"message","role":"assistant","delta":true,"content":"Hi"})
            ),
            [AgentStreamEvent::Delta("Hi".into())]
        );
        let call = events(
            "gemini",
            json!({"type":"tool_use","tool_name":"write_file","tool_id":"g1",
            "parameters":{"file_path":"hi.txt"}}),
        );
        assert!(
            matches!(&call[..], [AgentStreamEvent::ToolCall(t)] if t.name == "write_file" && t.file_path.as_deref() == Some("hi.txt"))
        );
        assert_eq!(
            events(
                "gemini",
                json!({"type":"result","status":"success","stats":{"duration_ms":123}})
            ),
            [AgentStreamEvent::Completed { duration_ms: 123 }]
        );
        assert!(matches!(
            &events("gemini", json!({"type":"result","status":"error"}))[..],
            [AgentStreamEvent::Failed(_)]
        ));
    }

    #[test]
    fn acp_messages_are_json_rpc_2_lines() {
        let params = json!({"sessionId":"a","prompt":[{"type":"text","text":"one\ntwo"}]});
        let wire = build_acp_request(4, "session/prompt", params.clone());
        assert_eq!(wire.lines().count(), 1);
        assert!(wire.ends_with('\n'));
        assert_eq!(
            parse_acp_line(&wire),
            Some(json!({
                "jsonrpc":"2.0","id":4,"method":"session/prompt","params":params
            }))
        );
        assert!(parse_acp_line(r#"{"jsonrpc":"1.0","id":1}"#).is_none());
        assert_eq!(
            events(
                "acp",
                json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"a","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}
                }})
            ),
            [AgentStreamEvent::Delta("hi".into())]
        );
    }

    #[test]
    fn api_keys_and_post_bodies_are_exclusively_in_curl_stdin() {
        let key = "test-key-not-a-credential";
        let prompt = "@not-a-file\nheader = \"X-Injection: no\"\\";
        for (provider, url, header) in [
            (
                "anthropic-api",
                "https://api.anthropic.com/v1/messages",
                "x-api-key: ",
            ),
            (
                "openai-api",
                "https://api.openai.com/v1/responses",
                "Authorization: Bearer ",
            ),
            (
                "gemini-api",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-flash-latest:generateContent",
                "x-goog-api-key: ",
            ),
            (
                "openrouter",
                "https://openrouter.ai/api/v1/chat/completions",
                "Authorization: Bearer ",
            ),
        ] {
            let cmd = build_http_invocation(provider, "", Some("prev"), prompt, Some(key), "", &[])
                .unwrap();
            assert_eq!(&cmd.args[..3], ["-q", "-K", "-"]);
            assert!(
                !cmd.args
                    .iter()
                    .any(|arg| arg.contains(key) || arg.contains(prompt))
            );
            assert!(
                cmd.config
                    .contains(&format!("header = \"{header}{key}\"\n"))
            );
            assert!(cmd.config.contains(&format!("url = \"{url}\"\n")));
            assert_eq!(
                cmd.config
                    .lines()
                    .filter(|l| l.starts_with("data-raw = "))
                    .count(),
                1
            );
            assert!(!cmd.config.contains("\nheader = \"X-Injection"));
            assert!(
                build_http_invocation(provider, "", None, "test", Some("malformed\nkey"), "", &[])
                    .is_err()
            );
        }
        let openai =
            build_http_invocation("openai-api", "", Some("prev"), prompt, Some(key), "", &[])
                .unwrap();
        assert!(
            openai
                .config
                .contains(r#"\"previous_response_id\":\"prev\""#)
        );
        assert!(
            build_http_invocation("gemini-api", "one/../two", None, prompt, Some(key), "", &[])
                .is_err()
        );
    }

    #[test]
    fn http_provider_responses_decode() {
        for (id, line, text) in [
            (
                "anthropic-api",
                r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"a"}}"#,
                "a",
            ),
            (
                "openai-api",
                r#"data: {"type":"response.output_text.delta","delta":"b"}"#,
                "b",
            ),
            (
                "gemini-api",
                r#"{"candidates":[{"content":{"parts":[{"text":"ignore","thought":true},{"text":"c"}]}}]}"#,
                "c",
            ),
            (
                "openrouter",
                r#"data: {"choices":[{"delta":{"content":"d"}}]}"#,
                "d",
            ),
            (
                "ollama",
                r#"{"message":{"content":"e"},"done":true,"total_duration":12000000}"#,
                "e",
            ),
        ] {
            let chunk = parse_stream_line(id, line).unwrap();
            assert_eq!(chunk.events[0], AgentStreamEvent::Delta(text.into()));
        }
        assert!(parse_stream_line("openrouter", ": heartbeat").is_none());
        assert_eq!(
            parse_stream_line("openrouter", "data: [DONE]")
                .unwrap()
                .events,
            [AgentStreamEvent::Completed { duration_ms: 0 }]
        );
    }
}

#[cfg(test)]
mod transcript_tests {
    use super::*;
    #[test]
    fn output_and_usage_are_structured_and_bounded() {
        for (id, line) in [
            (
                "codex",
                json!({"type":"turn.completed","usage":{"input_tokens":123,"output_tokens":45}}),
            ),
            (
                "claude",
                json!({"type":"result","usage":{"input_tokens":123,"output_tokens":45}}),
            ),
            (
                "ollama",
                json!({"done":true,"prompt_eval_count":123,"eval_count":45}),
            ),
            (
                "gemini-api",
                json!({"usageMetadata":{"promptTokenCount":123,"candidatesTokenCount":45}}),
            ),
        ] {
            let chunk = parse_stream_line(id, &line.to_string()).unwrap();
            assert!(chunk.events.iter().any(
                |e| matches!(e,AgentStreamEvent::Usage(u) if u.input==Some(123)&&u.output==Some(45))
            ));
        }
        assert_eq!(
            tool_output(&json!({"aggregated_output":"ok","exit_code":0})),
            "Exit 0\nok"
        );
        assert_eq!(
            tool_output(&json!({"content":[{"type":"text","text":"done"}]})),
            "done"
        );
        assert!(tool_output(&json!({"output":"é".repeat(9000)})).ends_with("truncated"));
    }
}
