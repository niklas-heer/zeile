//! Metadata probes only. Run off the editor thread, outside any project. Never
//! send a prompt, read a vendor's credential store or report process output.
use super::*;
use std::collections::BTreeSet;

const MAX_MODELS: usize = 8192;
const NO_MODELS: &str = "No models returned. Check sign-in or enter an ID.";
pub fn valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || "._:/@+-~".contains(c))
}

fn options(value: &Value, out: &mut Vec<String>) {
    for item in value.as_array().into_iter().flatten() {
        if let Some(id) = item["value"].as_str() {
            out.push(id.into());
        } else {
            options(&item["options"], out);
        }
    }
}

fn collect_models(provider: &str, v: &Value) -> Vec<String> {
    let mut out = vec![];
    if let Some(config) = model_option(v) {
        options(&config["options"], &mut out);
    }
    let (items, field) = match provider {
        "codex" => (&v["data"], "model"),
        "claude" => (&v["models"], "value"),
        "pi" => (&v["models"], "id"),
        "ollama" => (&v["models"], "name"),
        "gemini-api" => (&v["models"], "name"),
        "acp" | "gemini" | "opencode" => (&v["models"]["availableModels"], "modelId"),
        id if id.starts_with("acp:") => (&v["models"]["availableModels"], "modelId"),
        _ => (&v["data"], "id"),
    };
    for row in items.as_array().into_iter().flatten() {
        let Some(id) = row[field].as_str().or_else(|| row["id"].as_str()) else {
            continue;
        };
        if provider == "gemini-api"
            && row["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|methods| !methods.iter().any(|m| m == "generateContent"))
        {
            continue;
        }
        if provider == "pi"
            && let Some(prefix) = row["provider"].as_str()
        {
            out.push(format!("{prefix}/{id}"));
        } else if provider == "gemini-api" {
            out.push(id.trim_start_matches("models/").into());
        } else {
            out.push(id.into());
        }
    }
    out
}

pub(super) fn model_option(result: &Value) -> Option<&Value> {
    result["configOptions"]
        .as_array()?
        .iter()
        .find(|o| (o["category"] == "model" || o["id"] == "model") && o["type"] == "select")
}

fn response(
    p: &mut AgentProcess,
    deadline: Instant,
    mut matches: impl FnMut(&Value) -> bool,
) -> Result<Value, String> {
    let mut bytes = 0;
    while let Some(line) = p.next_frame(deadline, &AtomicBool::new(false))? {
        bytes += line.len();
        if bytes > MAX_FRAME as usize {
            return Err("Model list too large".into());
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if matches(&value) {
            return Ok(value);
        }
    }
    Err(NO_MODELS.into())
}

use std::collections::BTreeMap;
#[derive(Clone, Debug, Default)]
pub struct ModelInfo {
    pub window: Option<u64>,
    pub rates: Option<(f64, f64)>,
    pub levels: Option<Vec<String>>,
}
#[derive(Default)]
pub struct AgentCatalog {
    pub models: Vec<String>,
    pub details: BTreeMap<String, ModelInfo>,
}
fn metadata(provider: &str, v: &Value, details: &mut BTreeMap<String, ModelInfo>) {
    let rows = if v["models"].is_array() {
        &v["models"]
    } else {
        &v["data"]
    };
    for row in rows.as_array().into_iter().flatten().take(MAX_MODELS) {
        let Some(id) = row[match provider {
            "codex" => "model",
            "claude" => "value",
            "gemini-api" => "name",
            _ => "id",
        }]
        .as_str()
        .or_else(|| row["id"].as_str()) else {
            continue;
        };
        let id = match provider {
            "pi" => row["provider"]
                .as_str()
                .map_or_else(|| id.to_owned(), |p| format!("{p}/{id}")),
            "gemini-api" => id.trim_start_matches("models/").into(),
            _ => id.into(),
        };
        if !valid_model_id(&id) {
            continue;
        }
        let price = |v: &Value, m: f64| {
            v.as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .map(|x| x * m)
                .filter(|x| x.is_finite() && *x >= 0.)
        };
        let rates = match provider {
            "pi" => price(&row["cost"]["input"], 1.).zip(price(&row["cost"]["output"], 1.)),
            "openrouter" => {
                price(&row["pricing"]["prompt"], 1e6).zip(price(&row["pricing"]["completion"], 1e6))
            }
            _ => None,
        };
        let levels = if row["supportsEffort"] == false || row["reasoning"] == false {
            Some(vec![])
        } else {
            row["supportedReasoningEfforts"]
                .as_array()
                .or_else(|| row["supportedEffortLevels"].as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|x| x["reasoningEffort"].as_str().or_else(|| x.as_str()))
                        .filter(|x| super::reasoning_levels(provider).contains(x))
                        .take(8)
                        .map(String::from)
                        .collect()
                })
        };
        let window = [
            "contextWindow",
            "context_length",
            "inputTokenLimit",
            "contextWindowSize",
        ]
        .iter()
        .find_map(|k| row[*k].as_u64());
        details.insert(
            id,
            ModelInfo {
                rates,
                levels,
                window,
            },
        );
    }
}
fn catalog(
    id: &str,
    path: Option<&Path>,
    deadline: Instant,
    details: &mut BTreeMap<String, ModelInfo>,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cursor = None;
    let directory = crate::agent_media::Staged::private_directory()?;
    let mut codex = None;
    for _ in 0..32 {
        let api = matches!(
            id,
            "anthropic-api" | "openai-api" | "gemini-api" | "openrouter" | "ollama"
        );
        let v = if api {
            let config = crate::agent_providers::catalog_config(id, cursor.as_deref())?;
            let mut cmd = Command::new(resolve_program(None, "curl")?);
            cmd.args([
                "-q",
                "-K",
                "-",
                "--fail",
                "--silent",
                "--globoff",
                "--proto",
                if id == "ollama" {
                    "=http,https"
                } else {
                    "=https"
                },
                "--max-time",
                "12",
            ]);
            configure_agent_env(&mut cmd, id);
            let mut p = AgentProcess::spawn(cmd, true, true)?;
            p.send(config)?;
            p.input = None;
            let v = response(&mut p, deadline, |_| true)?;
            if p.next_frame(deadline, &AtomicBool::new(false))?.is_some()
                || !p.exit.is_some_and(|s| s.success())
            {
                return Err(NO_MODELS.into());
            }
            v
        } else if let Some(p) = codex.as_mut() {
            request_codex(p, deadline, cursor.as_deref())?
        } else {
            let (program, args) = match id {
                "acp" if path.is_none() => acp_command()?,
                _ => (resolve_program(path, id)?, Vec::new()),
            };
            let mut cmd = Command::new(program);
            cmd.args(args).current_dir(directory.path());
            configure_agent_env(&mut cmd, id);
            cmd.args(match id {
                "claude" => &[
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--no-session-persistence",
                    "--strict-mcp-config",
                    "--tools",
                    "",
                ][..],
                "pi" => &[
                    "--mode",
                    "rpc",
                    "--no-session",
                    "--no-extensions",
                    "--no-skills",
                    "--no-prompt-templates",
                ],
                "codex" => &["app-server"],
                "opencode" => &["models"],
                "gemini" => &["--acp"],
                "acp" => &[],
                custom if custom.starts_with("acp:") && path.is_some() => &[],
                _ => return Err("Unknown model provider".into()),
            });
            let mut p = AgentProcess::spawn(cmd, id != "opencode", false)?;
            match id {
                "opencode" => {
                    while let Some(line) = p.next_frame(deadline, &AtomicBool::new(false))? {
                        let m = line.trim();
                        if m.contains('/') && valid_model_id(m) {
                            out.push(m.into());
                        }
                        if out.len() > MAX_MODELS {
                            return Err("Too many models".into());
                        }
                    }
                    if !p.exit.is_some_and(|s| s.success()) {
                        return Err(NO_MODELS.into());
                    }
                    break;
                }
                "codex" => {
                    p.send(acp_frame(json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"zeile","title":"Zeile","version":env!("CARGO_PKG_VERSION")}}})))?;
                    response(&mut p, deadline, |v| v["id"] == 1)?;
                    p.send(acp_frame(json!({"method":"initialized"})))?;
                    let v = request_codex(&mut p, deadline, None)?;
                    codex = Some(p);
                    v
                }
                "claude" => {
                    p.send(acp_frame(json!({"type":"control_request","request_id":"zeile","request":{"subtype":"initialize"}})))?;
                    response(&mut p, deadline, |v| {
                        v["response"]["request_id"] == "zeile"
                            || v["response"]["response"]["models"].is_array()
                    })?["response"]["response"]
                        .take()
                }
                "pi" => {
                    p.send(acp_frame(json!({"type":"get_available_models"})))?;
                    response(&mut p, deadline, |v| v["command"] == "get_available_models")?["data"]
                        .take()
                }
                _ => {
                    p.send(build_acp_request(
                        1,
                        "initialize",
                        json!({"protocolVersion":1,"clientCapabilities":{}}),
                    ))?;
                    let init = response(&mut p, deadline, |v| v["id"] == 1)?;
                    if init["result"]["protocolVersion"] != 1 {
                        return Err(NO_MODELS.into());
                    }
                    p.send(build_acp_request(
                        2,
                        "session/new",
                        json!({"cwd":directory.path(),"mcpServers":[]}),
                    ))?;
                    response(&mut p, deadline, |v| v["id"] == 2)?["result"].take()
                }
            }
        };
        metadata(id, &v, details);
        out.extend(collect_models(id, &v));
        if out.len() > MAX_MODELS {
            return Err("Too many models".into());
        }
        let next = match id {
            "codex" => v["nextCursor"].as_str(),
            "anthropic-api" if v["has_more"] == true => v["last_id"].as_str(),
            "gemini-api" => v["nextPageToken"].as_str(),
            _ => None,
        };
        let Some(token) = next.filter(|t| !t.is_empty()) else {
            return Ok(out);
        };
        if Some(token) == cursor.as_deref() {
            return Err("Model pagination stalled".into());
        }
        cursor = Some(token.to_string());
    }
    if id != "opencode" {
        return Err("Model page limit exceeded".into());
    }
    Ok(out)
}

fn request_codex(
    p: &mut AgentProcess,
    deadline: Instant,
    cursor: Option<&str>,
) -> Result<Value, String> {
    p.send(acp_frame(
        json!({"id":2,"method":"model/list","params":{"limit":100,"cursor":cursor}}),
    ))?;
    Ok(response(p, deadline, |v| v["id"] == 2)?["result"].take())
}

/// Probes exactly one user-selected provider without sending any conversation.
pub fn discover_agent_models(id: &str, path: Option<&Path>) -> Result<Vec<String>, String> {
    Ok(discover_agent_catalog(id, path)?.models)
}
pub fn discover_agent_catalog(id: &str, path: Option<&Path>) -> Result<AgentCatalog, String> {
    let mut details = BTreeMap::new();
    let secrets = configured_api_keys();
    let result = catalog(
        id,
        path,
        Instant::now() + Duration::from_secs(18),
        &mut details,
    )
    .map_err(|_| format!("Model discovery failed. {NO_MODELS}"))?;
    let ids: BTreeSet<_> = result
        .into_iter()
        .filter(|s| valid_model_id(s) && !secrets.iter().any(|key| s.contains(key)))
        .collect();
    if ids.is_empty() {
        return Err(NO_MODELS.into());
    }
    details.retain(|k, _| ids.contains(k));
    Ok(AgentCatalog {
        models: ids.into_iter().collect(),
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_records_keep_exact_invocation_ids() {
        for (id, v, expected) in [
            ("codex", json!({"data":[{"model":"m","id":"other"}]}), "m"),
            ("pi", json!({"models":[{"provider":"x","id":"m"}]}), "x/m"),
            ("claude", json!({"models":[{"value":"opus"}]}), "opus"),
            (
                "acp",
                json!({"configOptions":[{"type":"select","category":"model","options":[{"options":[{"value":"x/m"}]}]}]}),
                "x/m",
            ),
            (
                "gemini",
                json!({"models":{"availableModels":[{"modelId":"fast"}]}}),
                "fast",
            ),
            (
                "gemini-api",
                json!({"models":[{"name":"models/test"},{"name":"skip","supportedGenerationMethods":["embedContent"]}]}),
                "test",
            ),
            ("ollama", json!({"models":[{"name":"a:8b"}]}), "a:8b"),
            (
                "openrouter",
                json!({"data":[{"id":"a/b:free"}]}),
                "a/b:free",
            ),
        ] {
            assert_eq!(collect_models(id, &v), [expected]);
        }
        assert!(!valid_model_id("--help"));
        assert!(!valid_model_id("a\nb"));
    }
}

#[test]
#[cfg(unix)]
fn paginated_codex_catalog_only_sends_metadata_requests() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!(
        "zeile-model-stub-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut stub = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    stub.write_all(
        br#"#!/bin/sh
set -eu
[ "$1" = app-server ]
read -r init
case "$init" in *initialize*) ;; *) exit 1 ;; esac
echo '{"id":1,"result":{}}'
read -r ready
read -r one
case "$one" in *model/list*) ;; *) exit 2 ;; esac
echo '{"id":2,"result":{"nextCursor":"page2","data":[{"model":"alpha"}]}}'
read -r two
case "$two" in *page2*) ;; *) exit 3 ;; esac
echo '{"id":2,"result":{"data":[{"model":"beta"},{"model":"alpha"},{"model":"--flag"}]}}'
"#,
    )
    .unwrap();
    stub.set_permissions(std::fs::Permissions::from_mode(0o700))
        .unwrap();
    drop(stub);
    let result = discover_agent_models("codex", Some(&path));
    std::fs::remove_file(path).unwrap();
    assert_eq!(result.unwrap(), ["alpha", "beta"]);
}

#[test]
fn metadata_keeps_only_supported_levels_and_converts_rates() {
    let mut d = BTreeMap::new();
    metadata(
        "codex",
        &json!({"data":[{"model":"test","supportedReasoningEfforts":[{"reasoningEffort":"high"},{"reasoningEffort":"--untrusted"}]}]}),
        &mut d,
    );
    assert_eq!(d["test"].levels.as_ref().unwrap(), &["high"]);
    metadata(
        "openrouter",
        &json!({"data":[{"id":"test","pricing":{"prompt":"0.000003","completion":"0.000012"}}]}),
        &mut d,
    );
    assert_eq!(d["test"].rates, Some((3., 12.)));
    metadata(
        "pi",
        &json!({"models":[{"provider":"custom","id":"demo","contextWindow":128000,"reasoning":false}]}),
        &mut d,
    );
    assert_eq!(d["custom/demo"].window, Some(128000));
    assert_eq!(d["custom/demo"].levels, Some(vec![]));
}
