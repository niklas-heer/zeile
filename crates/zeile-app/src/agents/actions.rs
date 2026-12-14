//! Local actions never dispatch a provider turn. The user reviews each result
//! and explicitly inserts it into a draft before anything can leave Zeile.
use super::*;
use zeile_protocol::{ModuleProvider, SharedModuleDir};

// Give every provider an example that compiles against the same interface as
// the preview. No machine paths, user sources or previous turns enter it.
const VIEW_EXAMPLE: &str = r#"import editor

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope(version: 1, json: "false")
}

pub pure fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope {
    if let editor.Event::Action(a) = ev {
        if a.name == "done" { return editor.StateEnvelope(version: 1, json: "true") }
    }
    state
}

pub pure fn view(state: editor.StateEnvelope) -> editor.PluginView {
    let label = if state.json == "true" { "Reviewed" } else { "Mark reviewed" }
    editor.PluginView(title: "Review", mode_name: "review", panel: editor.panel("sidebar", [
        editor.button("review", label, editor.Action(name: "done")),
    ]))
}"#;

const HELP: &str = "/access     Reported tools, skills and configured MCP servers
/fork PROVIDER/MODEL     Review a copy in a new draft
/race P/M P/M     Next line is sent to 2–4 agents
/judge P/M     Send the task and answers to judges
/results     Compare the last trial
/note NAME TEXT     Save a thread note
/notes [ID]     Read notes on a thread
/save-fn NAME SOURCE     Save a new pure Morrow function
/effort LEVEL     Reasoning for this model, or auto
/rate IN OUT     USD per million tokens, or reset
/system     Zeile, operating system and installed providers
/threads     List local thread IDs and projects
/read ID     Last assistant reply in that thread
/message ID TEXT     Prepare a message in another thread
/functions     List saved Morrow functions
/run NAME INPUT     Run a pure Morrow function locally
/brief     Teach this agent how to propose actions and views
/new     New thread in this project";

impl Controller {
    fn agent_functions(&self) -> Option<SharedModuleDir> {
        Some(SharedModuleDir::new(
            self.opts.config_path.as_ref()?.parent()?.join("studio"),
        ))
    }
    fn function_names(&self) -> String {
        let mut names = self.agent_functions().map_or_else(Vec::new, |d| d.list());
        names.truncate(80);
        if names.is_empty() {
            "No saved functions".into()
        } else {
            names.join(", ")
        }
    }
    pub(super) fn insert_agent_text(&mut self, text: &str) {
        let draft = &mut self.agents.composer.text;
        if !draft.is_empty() {
            draft.push_str("\n\n");
        }
        draft.push_str(text);
    }
    pub(super) fn local_action(&mut self, raw: &str, typed: bool) -> bool {
        let (cmd, args) = split(raw);
        if !matches!(
            cmd,
            "/fork"
                | "/race"
                | "/judge"
                | "/results"
                | "/note"
                | "/notes"
                | "/save-fn"
                | "/access"
                | "/system"
                | "/rate"
                | "/effort"
                | "/help"
                | "/new"
                | "/threads"
                | "/read"
                | "/message"
                | "/brief"
                | "/run"
                | "/functions"
        ) {
            return false;
        }
        if !typed
            && matches!(
                cmd,
                "/race" | "/judge" | "/fork" | "/save-fn" | "/note" | "/rate" | "/effort"
            )
        {
            return false;
        }
        if typed {
            self.agents.composer.text.clear();
        }
        self.agents.local_result.clear();
        match self.run_local(cmd, args) {
            Ok(result) => self.agents.local_result = result,
            Err(e) => {
                if !typed
                    && matches!(
                        cmd,
                        "/race" | "/judge" | "/fork" | "/save-fn" | "/note" | "/rate" | "/effort"
                    )
                {
                    return false;
                }
                if typed {
                    self.agents.composer.text = raw.into();
                }
                self.agents.notice = e;
            }
        }
        true
    }
    fn run_local(&mut self, cmd: &str, args: &str) -> Result<String, String> {
        let a = &self.agents;
        let current = a.thread(&a.active);
        match cmd {
            "/access" => self.access_report(),
            "/fork" | "/race" | "/judge" | "/results" => self.trial_action(cmd, args),
            "/note" | "/notes" | "/save-fn" => self.saved_action(cmd, args),
            "/rate" => self.model_rate(args),
            "/effort" => self.set_effort(&a.composer.model.clone(), args.trim()),
            "/new" => {
                self.new_studio_draft();
                Ok(String::new())
            }
            "/threads" => Ok(if a.threads.is_empty() {
                "No local threads yet".into()
            } else {
                a.threads
                    .iter()
                    .take(100)
                    .map(|t| {
                        format!(
                            "{}  ·  {}  ·  {:?}  ·  {}",
                            t.id, t.project_name, t.status, t.title
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            "/system" => Ok(format!(
                "Zeile {} · {} {}\n{} logical CPUs\nProject: {}\nAvailable: {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                std::thread::available_parallelism().map_or(1, usize::from),
                current
                    .map(|t| &t.project_path)
                    .or(a.draft_project.as_ref())
                    .unwrap_or(&self.root)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                a.providers
                    .iter()
                    .filter(|p| p.available)
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            "/read" => {
                let t = a.thread(args).ok_or("Use /threads to find the thread ID")?;
                let answer = t
                    .turns
                    .iter()
                    .rev()
                    .find(|t| t.role == "assistant" && !t.text.trim().is_empty())
                    .ok_or("No assistant reply yet")?;
                let end = answer
                    .text
                    .floor_char_boundary(16384.min(answer.text.len()));
                Ok(format!(
                    "From {} · {}\n{}{}",
                    t.project_name,
                    t.id,
                    &answer.text[..end],
                    if end < answer.text.len() {
                        "\n[truncated]"
                    } else {
                        ""
                    }
                ))
            }
            "/message" => {
                let (id, body) = split(args);
                let target = a.thread(id).ok_or("Use /threads to find the thread ID")?;
                if target.settled || id == a.active || body.is_empty() {
                    return Err("Use /message ID TEXT with another open thread".into());
                }
                let from = current
                    .map(|t| format!("{} · {}", t.project_name, t.id))
                    .unwrap_or_else(|| "Studio".into());
                let message = format!("Message from {from}\n{body}");
                self.select_agent_thread(id);
                self.insert_agent_text(&message);
                self.agents.notice = "Review the destination and draft before sending.".into();
                Ok(String::new())
            }
            "/functions" => Ok(format!(
                "{}\nSave NAME.mr in the studio folder beside config.mr.\npub pure fn run(input: String) -> String {{ input.to_uppercase() }}",
                self.function_names()
            )),
            "/run" => {
                let (name, input) = split(args);
                let dir = self
                    .agent_functions()
                    .ok_or("No user configuration directory")?;
                let source = dir
                    .read_module(name)
                    .map_err(|e| e.to_string())?
                    .ok_or("Unknown function. Use /functions")?;
                zeile_plugin_host::playground::studio_transform(&source, input, &dir)
            }
            "/brief" => Ok(format!(
                "You are in Zeile Agent Studio. To suggest a local action, put a single /system, /threads, /read ID, /message ID TEXT /notes ID, /note NAME TEXT, /save-fn NAME SOURCE or /run NAME INPUT in a fenced zeile block. I review actions and share results manually. Available pure Morrow functions: {}. For an interactive view, return a complete Zeile plugin in a fenced morrow block with import editor and init, update and view exports. I can preview it in a sandbox. Never assume a command ran. Here is a working example to adapt.\n\n```morrow\n{VIEW_EXAMPLE}\n```",
                self.function_names()
            )),
            _ => Ok(HELP.into()),
        }
    }
    pub(crate) fn start_studio_draft(&mut self) {
        self.open_agent_studio();
        self.agent_command(AgentStudioCmd::NewThread);
    }
    pub(crate) fn new_studio_draft(&mut self) {
        let project = self
            .agents
            .thread(&self.agents.active)
            .map(|t| t.project_path.clone())
            .or_else(|| self.agents.draft_project.clone());
        self.agent_draft(project);
    }
    pub(super) fn add_files(&mut self, paths: Vec<PathBuf>) -> Result<(), String> {
        if self.agents.media.len() + paths.len() > 4 {
            return Err("Attach up to four files".into());
        }
        let mut next = self.agents.media.clone();
        for path in paths {
            next.push(zeile_services::AgentAttachment::file(&path)?);
            zeile_services::AgentAttachment::check(&next, &self.agents.composer.provider_id)?;
        }
        self.agents.media = next;
        Ok(())
    }
}
fn split(s: &str) -> (&str, &str) {
    s.split_once(char::is_whitespace)
        .map(|(k, v)| (k, v.trim_start()))
        .unwrap_or((s, ""))
}

#[test]
fn shared_brief_example_is_a_working_plugin() {
    let result = zeile_plugin_host::authoring::check_source(VIEW_EXAMPLE, false);
    assert!(result.ok, "{:?}", result.messages);
}
