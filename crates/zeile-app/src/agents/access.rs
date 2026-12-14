//! Local names only. Discovery never starts an MCP server or opens skill text.
use super::*;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;

pub(super) struct Scan {
    thread: String,
    provider: String,
    rx: std::sync::mpsc::Receiver<String>,
}
fn valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && s.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c))
}
fn local(root: &Path) -> String {
    let mut skills = BTreeSet::new();
    let mut servers = BTreeSet::new();
    for dir in [
        ".agents/skills",
        ".claude/skills",
        ".codex/skills",
        ".pi/agent/skills",
        ".pi/skills",
        ".opencode/skills",
        ".config/opencode/skills",
    ] {
        let base = root.join(dir);
        if base.is_symlink() {
            continue;
        }
        let Ok(items) = fs::read_dir(base) else {
            continue;
        };
        for entry in items.take(256).flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid(&name)
                && !entry.path().is_symlink()
                && fs::symlink_metadata(entry.path().join("SKILL.md")).is_ok_and(|m| m.is_file())
            {
                skills.insert(name);
            }
        }
    }
    for file in [
        ".mcp.json",
        ".claude.json",
        ".codex/config.toml",
        ".claude/settings.json",
        ".config/opencode/opencode.json",
        "opencode.json",
    ] {
        let path = root.join(file);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 512 * 1024) {
            continue;
        }
        let mut raw = String::new();
        if fs::File::open(path)
            .and_then(|f| f.take(512 * 1024).read_to_string(&mut raw))
            .is_err()
        {
            continue;
        }
        if file.ends_with(".toml") {
            if let Ok(doc) = toml::from_str::<toml::Table>(&raw)
                && let Some(names) = doc.get("mcp_servers").and_then(|v| v.as_table())
            {
                servers.extend(names.keys().filter(|n| valid(n)).cloned());
            }
        } else if let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) {
            for field in ["mcpServers", "mcp"] {
                if let Some(names) = doc[field].as_object() {
                    servers.extend(names.keys().filter(|n| valid(n)).cloned());
                }
            }
        }
    }
    let show = |set: BTreeSet<String>| {
        if set.is_empty() {
            "none found".into()
        } else {
            set.into_iter().take(100).collect::<Vec<_>>().join(", ")
        }
    };
    format!("Skills · {}\nMCP · {}", show(skills), show(servers))
}
impl Controller {
    pub(super) fn access_report(&mut self) -> Result<String, String> {
        let a = &mut self.agents;
        let t = a.thread(&a.active);
        let path = t
            .map(|t| t.worktree_path.as_ref().unwrap_or(&t.project_path))
            .or(a.draft_project.as_ref())
            .unwrap_or(&self.root)
            .clone();
        let mut report = t
            .and_then(|t| t.turns.iter().rev().find(|t| t.role == "assistant"))
            .map(|turn| {
                let tools = turn
                    .tool_calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .filter(|n| valid(n))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .take(64)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Reported at startup · {}\nTools observed · {tools}",
                    if turn.inventory.is_empty() {
                        "No inventory provided"
                    } else {
                        &turn.inventory
                    }
                )
            })
            .unwrap_or_else(|| "No run selected".into());
        let home = self
            .opts
            .config_path
            .as_ref()
            .and_then(|_| dirs::home_dir());
        let (tx, rx) = std::sync::mpsc::channel();
        let waker = self.waker.clone();
        std::thread::Builder::new().name("zeile-studio-access".into()).spawn(move||{
        report+="\n\nLocal configuration across providers · availability depends on the selected agent and permissions";
        if let Some(home)=home{report+=&format!("\nHome\n{}",local(&home));}
        report+=&format!("\nProject\n{}",local(&path));
        if tx.send(report).is_ok()&&let Some(w)=waker.lock().ok().and_then(|w|w.clone()){w();}
    }).map_err(|e|e.to_string())?;
        a.access = Some(Scan {
            thread: a.active.clone(),
            provider: a.composer.provider_id.clone(),
            rx,
        });
        Ok("Checking skills and MCP…".into())
    }
    pub(crate) fn poll_access(&mut self) {
        let a = &mut self.agents;
        if let Some(scan) = a.access.as_ref() {
            if a.active != scan.thread
                || a.composer.provider_id != scan.provider
                || a.local_result != "Checking skills and MCP…"
            {
                a.access = None;
                return;
            }
            match scan.rx.try_recv() {
                Ok(s) => a.local_result = s,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => a.local_result = "Discovery stopped".into(),
            }
            a.access = None;
            self.refresh_agent_view();
            self.bump();
        }
    }
}
#[test]
fn discovery_lists_names_only() {
    let root = crate::test_dir("studio-inventory");
    let dir = root.join(".agents/skills/mytool");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), "private").unwrap();
    fs::write(
        root.join(".mcp.json"),
        r#"{"mcpServers":{"wiki":{"env":{"secret":"private"}}}}"#,
    )
    .unwrap();
    assert_eq!(local(&root), "Skills · mytool\nMCP · wiki");
    fs::remove_dir_all(root).unwrap();
}
