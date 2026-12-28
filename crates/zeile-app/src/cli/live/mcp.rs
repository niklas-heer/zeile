//! `zeile mcp`: the live session as tools for a coding agent, over standard input and
//! output (Model Context Protocol, JSON-RPC 2.0, one message per line).
//!
//! The main thread reads and answers what needs no editor. A second thread works through
//! the tool calls in order, so a slow one never keeps the agent from getting a `ping`
//! back. It connects on the first call: an agent that has these tools and does not use
//! them never bothers the person.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zeile_protocol::live::{
    LiveAnswer, LiveErrorCode, LiveHealth, LiveModule, LivePlace, LiveRequest, MAX_LIVE_LINE_BYTES,
    live_plugin_name,
};
use zeile_protocol::{Action, StyleSheet};
use zeile_services::live::{Line, LineReader, LiveClientError, MAX_LIVE_CLIENT_NAME};

use crate::live::check_look_setting;
use crate::styles::{TAKE_BACK, rule_from};

use super::picture::{self, Studio};
use super::{
    FIRST_WAIT, Knock, LiveEnv, Paint, Session, answer_text, client_error_text, guide, parse_place,
};

/// Versions this server can speak, newest first. They do not differ in what it uses.
/// Agents that know the version of 2026 first try `server/discover`, get "method not
/// found" and go on with `initialize`.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// How long one call waits for the person to let the agent in. Shorter than the time
/// after which agents give up on a tool, so the agent gets to explain what is going on.
const CONSENT_WAIT: Duration = Duration::from_secs(25);
/// Time to finish the calls in progress after the agent hung up.
const GOODBYE_WAIT: Duration = Duration::from_secs(5);
const MAX_WAITING_CALLS: usize = 32;

/// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const BUSY: i64 = -32000;

struct ToolCall {
    id: Value,
    name: String,
    arguments: Value,
}

/// Serves until `input` ends.
pub(super) fn serve<R, W>(input: R, output: W, env: LiveEnv, instance: Option<u32>)
where
    R: Read,
    W: Write + Send + 'static,
{
    let output = Arc::new(Mutex::new(output));
    let client = Arc::new(Mutex::new("A coding agent".to_owned()));
    let (calls, waiting) = mpsc::sync_channel::<ToolCall>(MAX_WAITING_CALLS);
    let (done, finished) = mpsc::channel::<()>();
    let worker = {
        let (output, client) = (Arc::clone(&output), Arc::clone(&client));
        std::thread::Builder::new()
            .name("mcp-calls".into())
            .spawn(move || {
                let _done = done;
                let mut editor = Editor::new(env, instance);
                while let Ok(call) = waiting.recv() {
                    let name = client
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    let (reply, failed) = match editor.call(&name, &call.name, call.arguments) {
                        Ok(reply) => (reply, false),
                        Err(text) => (Reply::from(text), true),
                    };
                    let mut content = vec![json!({ "type": "text", "text": reply.text })];
                    content.extend(reply.png.map(|png| {
                        let data = BASE64_STANDARD.encode(png);
                        json!({ "type": "image", "data": data, "mimeType": "image/png" })
                    }));
                    send(
                        &output,
                        &json!({ "jsonrpc": "2.0", "id": call.id, "result": {
                            "content": content,
                            "isError": failed,
                        }}),
                    );
                }
            })
    };
    if worker.is_err() {
        return;
    }

    // Sources arrive with JSON escapes on top of the escapes of the socket's messages.
    let mut lines = LineReader::new(input, MAX_LIVE_LINE_BYTES * 2);
    loop {
        let line = match lines.next_line() {
            Ok(Line::Text(line)) => line,
            Ok(Line::TooLong) => {
                send(
                    &output,
                    &failure(Value::Null, INVALID_REQUEST, "message too long"),
                );
                continue;
            }
            Ok(Line::End) | Err(_) => break,
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let answer = match serde_json::from_slice::<Value>(&line) {
            Ok(message) => handle(&message, &client, &calls),
            Err(e) => Some(failure(Value::Null, PARSE_ERROR, &e.to_string())),
        };
        if let Some(answer) = answer {
            send(&output, &answer);
        }
    }
    drop(calls);
    let _ = finished.recv_timeout(GOODBYE_WAIT);
}

fn send<W: Write>(output: &Mutex<W>, message: &Value) {
    let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = writeln!(output, "{message}");
    let _ = output.flush();
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers a message, or queues it when it needs the editor.
fn handle(
    message: &Value,
    client: &Mutex<String>,
    calls: &mpsc::SyncSender<ToolCall>,
) -> Option<Value> {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // An answer to a request this server never made is nothing to complain about.
        let is_answer = message.get("result").is_some() || message.get("error").is_some();
        return (!is_answer).then(|| failure(Value::Null, INVALID_REQUEST, "no method"));
    };
    // Notifications get no answer, not even when they are unknown.
    let id = message.get("id").filter(|id| !id.is_null())?.clone();
    let params = message.get("params").unwrap_or(&Value::Null);
    let result = match method {
        "initialize" => {
            if let Some(info) = params.get("clientInfo") {
                *client.lock().unwrap_or_else(PoisonError::into_inner) = client_name(info);
            }
            let wanted = params.get("protocolVersion").and_then(Value::as_str);
            let version = VERSIONS
                .into_iter()
                .find(|v| Some(*v) == wanted)
                .unwrap_or(VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "zeile",
                    "title": "Zeile",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "instructions": guide::INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !tools().iter().any(|tool| tool["name"] == name) {
                return Some(failure(id, INVALID_PARAMS, "unknown tool"));
            }
            let call = ToolCall {
                id: id.clone(),
                name: name.to_owned(),
                arguments: params.get("arguments").cloned().unwrap_or(json!({})),
            };
            return match calls.try_send(call) {
                Ok(()) => None,
                Err(TrySendError::Full(_)) => Some(failure(
                    id,
                    BUSY,
                    "too many calls at once, wait for an answer",
                )),
                Err(TrySendError::Disconnected(_)) => Some(failure(id, BUSY, "shutting down")),
            };
        }
        _ => return Some(failure(id, METHOD_NOT_FOUND, "method not found")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// What to call the agent in the window.
fn client_name(info: &Value) -> String {
    let field = |key| info.get(key).and_then(Value::as_str).unwrap_or("");
    let name = match field("name") {
        "claude-code" => "Claude Code",
        "codex-mcp-client" => "Codex",
        name if field("title").is_empty() => name,
        _ => field("title"),
    };
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || " -_.()/".contains(*c))
        .take(MAX_LIVE_CLIENT_NAME)
        .collect();
    if name.trim().is_empty() {
        "A coding agent".into()
    } else {
        name
    }
}

/// The connection to the editor, as far as it got.
enum Link {
    None,
    /// The person has not answered yet.
    Asked(Knock),
    Open(Session),
    /// The person said no. Asking again on the next call would wear them down.
    Denied(String),
}

/// What the agent gets back.
#[derive(Debug, Default)]
pub(super) struct Reply {
    pub(super) text: String,
    png: Option<Vec<u8>>,
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self { text, png: None }
    }
}

pub(super) struct Editor {
    env: LiveEnv,
    instance: Option<u32>,
    link: Link,
    studio: Studio,
    pub(super) consent_wait: Duration,
}

impl Editor {
    pub(super) fn new(env: LiveEnv, instance: Option<u32>) -> Self {
        Self {
            env,
            instance,
            link: Link::None,
            studio: Studio::default(),
            consent_wait: CONSENT_WAIT,
        }
    }

    /// Runs one tool. Both results are for the agent to read.
    pub(super) fn call(
        &mut self,
        client: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<Reply, String> {
        let mut request = request(tool, arguments)?;
        let session = self.session(client)?;
        // An agent that goes on from its own last put need not repeat the generation. If
        // someone else changed the module since, the editor still refuses.
        if let LiveRequest::Put { name, base, .. } = &mut request
            && base.is_none()
        {
            *base = live_plugin_name(name).and_then(|n| session.generations.get(&n).copied());
        }
        let first = match &request {
            LiveRequest::Put { name, dry_run, .. } => {
                let name = live_plugin_name(name).unwrap_or_default();
                !dry_run && !session.generations.contains_key(&name)
            }
            _ => false,
        };
        let looks = matches!(request, LiveRequest::Picture { .. });
        match session.call(request) {
            Ok(answer) => {
                let mut reply = Reply::from(answer_text(&answer, Paint(false)));
                if let LiveAnswer::Module(module) = &answer {
                    if looks {
                        self.add_picture(module, &mut reply);
                    } else if first
                        && module.health == LiveHealth::Running
                        && module.place != LivePlace::Surfaces
                    {
                        reply.text.push_str(
                            "\nIt is on screen. You have not seen it yet: zeile_look with its \
                             name shows you a picture.",
                        );
                    }
                }
                Ok(reply)
            }
            Err(LiveClientError::Closed) => {
                self.link = Link::None;
                Err(
                    "Zeile closed the connection: the person quit it or ended the session. Its live \
                     modules may still be there. Ask before you call another tool, which \
                     would have to connect again. zeile_status then shows what is left."
                        .into(),
                )
            }
            Err(LiveClientError::Refused(error)) => {
                if error.code == LiveErrorCode::Stale {
                    // Its source is out of date, so the next put has to name its base.
                    session.generations.clear();
                }
                Err(client_error_text(
                    &LiveClientError::Refused(error),
                    Paint(false),
                ))
            }
            Err(LiveClientError::TimedOut) => Err(
                "Zeile has not answered in time. The change may still arrive, so check with \
                 zeile_status before you repeat it."
                    .into(),
            ),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Adds the picture, or the reason why there is none.
    fn add_picture(&mut self, module: &LiveModule, reply: &mut Reply) {
        let text = match (self.studio.draw(module), &module.picture) {
            (Ok(drawn), Some(picture)) => {
                let caption = picture::caption(&drawn, picture);
                reply.png = Some(drawn.png);
                caption
            }
            (Err(why), _) => format!("There is no picture: {why}"),
            (Ok(_), None) => return,
        };
        reply.text.push('\n');
        reply.text.push_str(&text);
    }

    /// The open session, after connecting and waiting for the person if need be.
    fn session(&mut self, client: &str) -> Result<&mut Session, String> {
        let mut wait = self.consent_wait;
        if matches!(self.link, Link::None) {
            let knock = Knock::new(&self.env, self.instance, client).map_err(|e| e.to_string())?;
            if knock.code.is_some() {
                wait = wait.min(FIRST_WAIT);
            }
            self.link = Link::Asked(knock);
        }
        if let Link::Asked(knock) = &mut self.link {
            match knock.wait(wait) {
                Ok(_) => {
                    if let Link::Asked(knock) = std::mem::replace(&mut self.link, Link::None) {
                        self.link = Link::Open(Session::new(knock.client));
                    }
                }
                Err(LiveClientError::TimedOut) => {
                    let code = knock.code.as_deref().unwrap_or("none");
                    return Err(format!(
                        "Not done yet: the person has to allow this session first. Tell them \
                         now: \"Zeile asks in its window whether I may change it. Allow it if \
                         the code there is {code}.\" Then call this tool again right away. \
                         That call waits for their answer, so do not give up or end your turn."
                    ));
                }
                Err(LiveClientError::Refused(error)) if error.code == LiveErrorCode::Denied => {
                    self.link = Link::Denied(format!(
                        "The person did not allow this session ({}). Do not try again. They can \
                         restart you if they change their mind.",
                        error.message
                    ));
                }
                Err(e) => {
                    self.link = Link::None;
                    return Err(client_error_text(&e, Paint(false)));
                }
            }
        }
        match &mut self.link {
            Link::Open(session) => Ok(session),
            Link::Denied(why) => Err(why.clone()),
            Link::None | Link::Asked(_) => Err("no session".into()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiArguments {
    #[serde(default)]
    query: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameArguments {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaybeNameArguments {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookArguments {
    name: Option<String>,
    picture: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutArguments {
    name: String,
    source: String,
    base: Option<u64>,
    place: Option<String>,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalArguments {
    expression: String,
    module: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArguments {
    name: String,
    action: String,
    #[serde(default)]
    int_arg: i64,
    #[serde(default)]
    text_arg: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleArguments {
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    tokens: BTreeMap<String, Option<String>>,
    #[serde(default)]
    rules: Vec<BTreeMap<String, Value>>,
}

impl StyleArguments {
    fn sheet(&self) -> Result<StyleSheet, String> {
        // `null` takes a property back, as at the prompt.
        let word = |value: &Value| match value {
            Value::Null => TAKE_BACK.to_owned(),
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let tokens = self.tokens.iter().map(|(name, color)| {
            let name = name.strip_prefix('$').unwrap_or(name);
            (name.to_owned(), color.clone().unwrap_or_default())
        });
        let rules = self.rules.iter().map(|rule| {
            let text = |name: &str| {
                let value = rule.get(name).filter(|value| !value.is_null());
                value.map(word).unwrap_or_default()
            };
            let props = rule
                .iter()
                .filter(|(name, _)| !matches!(name.as_str(), "part" | "state"))
                .map(|(name, value)| (name.as_str(), word(value)));
            rule_from(&text("part"), &text("state"), props)
        });
        let sheet = StyleSheet {
            tokens: tokens.collect(),
            rules: rules.collect::<Result<_, _>>()?,
        };
        sheet.validate_patch().map_err(|e| e.to_string())?;
        Ok(sheet)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindArguments {
    keys: BTreeMap<String, Option<String>>,
}

/// Turns a tool call into the request for the editor.
fn request(tool: &str, arguments: Value) -> Result<LiveRequest, String> {
    fn read<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
        // Some agents send null for "no arguments".
        let arguments = if arguments.is_null() {
            json!({})
        } else {
            arguments
        };
        serde_json::from_value(arguments).map_err(|e| format!("wrong arguments: {e}"))
    }
    Ok(match tool {
        "zeile_status" => {
            let NoArguments {} = read(arguments)?;
            LiveRequest::Status
        }
        "zeile_api" => {
            let ApiArguments { query } = read(arguments)?;
            LiveRequest::Api { query }
        }
        "zeile_source" => {
            let NameArguments { name } = read(arguments)?;
            LiveRequest::Source { name }
        }
        "zeile_put" => {
            let put: PutArguments = read(arguments)?;
            LiveRequest::Put {
                name: put.name,
                source: put.source,
                base: put.base,
                place: put.place.as_deref().map(parse_place).transpose()?,
                reset: put.reset,
                dry_run: put.dry_run,
                note: put.note,
            }
        }
        "zeile_eval" => {
            let EvalArguments { expression, module } = read(arguments)?;
            LiveRequest::Eval { expression, module }
        }
        "zeile_look" => {
            let LookArguments { name, picture } = read(arguments)?;
            match name {
                Some(name) if picture != Some(false) => LiveRequest::Picture { name },
                name => LiveRequest::Look { name },
            }
        }
        "zeile_send" => {
            let send: SendArguments = read(arguments)?;
            LiveRequest::Send {
                name: send.name,
                action: Action {
                    name: send.action,
                    int_arg: send.int_arg,
                    text_arg: send.text_arg,
                },
            }
        }
        "zeile_undo" => {
            let MaybeNameArguments { name } = read(arguments)?;
            LiveRequest::Undo { name }
        }
        "zeile_remove" => {
            let NameArguments { name } = read(arguments)?;
            LiveRequest::Remove { name }
        }
        "zeile_style" => {
            let style: StyleArguments = read(arguments)?;
            let sheet = style.sheet()?;
            for id in style.settings.keys() {
                check_look_setting(id)?;
            }
            if style.settings.is_empty() && sheet.is_empty() {
                return Err("wrong arguments: give settings, tokens or rules".into());
            }
            LiveRequest::Style {
                settings: style.settings,
                sheet,
            }
        }
        "zeile_bind" => {
            let BindArguments { keys } = read(arguments)?;
            LiveRequest::Bind { keys }
        }
        _ => return Err(format!("unknown tool `{tool}`")),
    })
}

/// One tool as `tools/list` describes it. `reads` marks tools that change nothing. The hints
/// matter: `codex exec` cannot ask anyone and turns down tools it would have to ask about.
/// Nothing here destroys work, since the person can undo every change.
fn tool(name: &str, title: &str, reads: bool, description: &str, input: (Value, &[&str])) -> Value {
    let (properties, required) = input;
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "title": title,
            "readOnlyHint": reads,
            "destructiveHint": false,
            "openWorldHint": false,
        },
    })
}

fn tools() -> Vec<Value> {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let module = || text("Module name: lowercase letters, digits and `_`, such as `timer`.");
    vec![
        tool(
            "zeile_status",
            "Zeile: status",
            true,
            "Your scope, all live modules with their generations and health, the ones the \
             person kept as plugins, the settings you changed, and whether the person paused changes.",
            (json!({}), &[]),
        ),
        tool(
            "zeile_api",
            "Zeile: look up the plugin interface",
            true,
            "Without a query: the guide to writing modules, with complete working modules. Read \
             it once before your first zeile_put. With a query: the types, functions, widgets \
             and settings that fit, with their documentation. Search instead of guessing.",
            (
                json!({ "query": text("A few words or an exact name, such as `slider`, `git diff` or `UiNode`.") }),
                &[],
            ),
        ),
        tool(
            "zeile_source",
            "Zeile: read a module's source",
            true,
            "The Morrow source of a live module, of one the person kept, or of a tool that \
             ships with Zeile as an example to learn from: outline, diagnostics, git_status, files, buffers, projects, \
             wrapped, terminal_panel.",
            (
                json!({ "name": text("Name of the module or built-in tool.") }),
                &["name"],
            ),
        ),
        tool(
            "zeile_put",
            "Zeile: create or change a module",
            false,
            "Send the complete source of a module. Zeile compiles it, runs its `test` blocks and \
             draws it, then swaps it in without disturbing the person. State carries over. The \
             answer has the new generation, the view as an outline, the state and warnings: \
             check them. If anything fails, the running version stays and you get the errors \
             with line and column. Fix them and put again. To change a module the person \
             kept, read its source and put the next version under the same name.",
            (
                json!({
                    "name": module(),
                    "source": text("The whole Morrow source, starting with `import editor`."),
                    "place": text(
                        "Where the panel goes: right, left, top, bottom, floating, or surfaces \
                         for modules that only add bar items, marks or commands. \
                         `replace:SURFACE` stands in for a part of the window, such as \
                         `replace:status_line`, or draws a popup with its pure `popup` export, \
                         such as `replace:completion`. Leave out to keep the current place."),
                    "note": text("One line about this change for the person, such as `Bigger timer digits`."),
                    "base": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "The generation your source is based on. Only needed for a \
                                        module the person kept, or after someone else changed \
                                        yours; the error tells you.",
                    },
                    "reset": { "type": "boolean", "description": "Start from `init` instead of carrying the state over." },
                    "dry_run": { "type": "boolean", "description": "Compile, test and draw without showing it." },
                }),
                &["name", "source", "note"],
            ),
        ),
        tool(
            "zeile_eval",
            "Zeile: evaluate Morrow",
            true,
            "Evaluate one Morrow expression in the running editor and get its value. It can read \
             but not change anything. Examples: `editor.buffer_path()`, \
             `editor.diagnostics().unwrap_or([]).len()`. With `module`, its functions are in \
             scope and `state` is its current state: `view(state).panel.nodes.len()`.",
            (
                json!({ "expression": text("The expression."), "module": text("A live module to evaluate in.") }),
                &["expression"],
            ),
        ),
        tool(
            "zeile_look",
            "Zeile: see what is on screen",
            true,
            "See what a module shows right now: a picture of it as the person sees it, its view \
             as an outline, the rectangles of its nodes on screen, and its state. Look once \
             after the first version of a panel and fix what is cut off, crowded or hard to \
             read. Without a name, the layout of the whole window in words.",
            (
                json!({
                    "name": module(),
                    "picture": { "type": "boolean", "description": "`false` leaves the picture out, which saves tokens when words are enough. Default true." },
                }),
                &[],
            ),
        ),
        tool(
            "zeile_send",
            "Zeile: press a control",
            false,
            "Press a control of one of your modules and get the module after it. A press that \
             would do more than change the state, such as start or stop a timer or open a file, \
             is only a test: the answer starts with \"Test only\" and the window stays as it was. \
             Do not tell the person that it happened.",
            (
                json!({
                    "name": module(),
                    "action": text("The `name` of the editor.Action of that control."),
                    "int_arg": { "type": "integer", "description": "Its `int_arg`, 0 by default." },
                    "text_arg": text("Its `text_arg`, empty by default. For a TextInput, the text entered."),
                }),
                &["name", "action"],
            ),
        ),
        tool(
            "zeile_undo",
            "Zeile: undo a change",
            false,
            "Go back one generation, source and state together. Without a name, undoes your \
             latest change.",
            (json!({ "name": module() }), &[]),
        ),
        tool(
            "zeile_remove",
            "Zeile: remove a module",
            false,
            "Stop one of your modules and take it off the screen.",
            (json!({ "name": module() }), &["name"]),
        ),
        tool(
            "zeile_style",
            "Zeile: change the look",
            false,
            "Change how the window looks for this session. `settings` such as \
             {\"theme\": \"tokyo-night\", \"font_size\": 16}, where zeile_api with `setting` and \
             a word lists them. `tokens` change a colour everywhere. `rules` restyle one part, \
             like CSS; zeile_api with `style` lists parts, states and properties. `null` for a \
             setting, a token or one property restores what the person has. A rule with only \
             its part and state does so for all of its properties. One mistake refuses the \
             whole call. zeile_look without a name lists your style.",
            (
                json!({
                    "settings": {
                        "type": "object",
                        "description": "Setting names and their new values.",
                        "additionalProperties": true,
                    },
                    "tokens": {
                        "type": "object",
                        "description": "Colour names and colours: {\"accent\": \"#ff8800\"}. A \
                                        new name works in rules as \"$name\" or \"$name/40\".",
                        "additionalProperties": { "type": ["string", "null"] },
                    },
                    "rules": {
                        "type": "array",
                        "description": "For example {\"part\": \"editor.caret\", \"state\": \
                                        \"insert\", \"shape\": \"bar\", \"width\": 3}. A \
                                        property with null is taken back.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "part": { "type": "string" },
                                "state": { "type": "string" },
                            },
                            "required": ["part"],
                            "additionalProperties": true,
                        },
                    },
                }),
                &[],
            ),
        ),
        tool(
            "zeile_bind",
            "Zeile: bind keys",
            false,
            "Give keys another meaning for this session, such as \
             {\"insert:C-j\": \"move_down\", \"g t\": \"todos:add\"}. The mode is normal, insert \
             or select. The value is a command of Zeile, or MODULE:COMMAND for one that a \
             module lists in `commands`. `null` gives the key back. All keys count or none. A \
             free key works at once. When a key does something already, or shall run a sealed \
             command or one of somebody else's module, the person is asked, and the answer \
             lists it under `keys_waiting`. zeile_api with `bind` and a word \
             lists commands.",
            (
                json!({ "keys": {
                    "type": "object",
                    "description": "Keys, with the mode in front, and the command of each.",
                    "additionalProperties": { "type": ["string", "null"] },
                } }),
                &["keys"],
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_are_described_for_agents_that_cut_long_texts() {
        let tools = tools();
        assert_eq!(tools.len(), 11);
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            let text = tool["description"].as_str().unwrap();
            assert!((40..1024).contains(&text.len()), "{name}");
            for required in tool["inputSchema"]["required"].as_array().unwrap() {
                let known = &tool["inputSchema"]["properties"][required.as_str().unwrap()];
                assert!(known.is_object(), "{name}");
            }
        }
    }

    #[test]
    fn what_the_descriptions_mention_exists() {
        let tools = tools();
        let text = |name: &str| {
            tools.iter().find(|t| t["name"] == name).unwrap()["description"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let source = text("zeile_source");
        let names = source.split("from: ").nth(1).unwrap().trim_end_matches('.');
        for name in names.split(", ") {
            assert!(
                zeile_protocol::builtin_plugin_source(name).is_some(),
                "{name}"
            );
        }
        let eval = text("zeile_eval");
        for (expression, ty) in [
            ("editor.buffer_path()", "String"),
            ("editor.diagnostics().unwrap_or([]).len()", "Int"),
            ("view(state).panel.nodes.len()", "Int"),
        ] {
            assert!(eval.contains(&format!("`{expression}`")));
            let module = format!(
                "import editor\npub fn view(state: editor.StateEnvelope) -> editor.PluginView {{ \
                 editor.PluginView() }}\npub fn it(state: editor.StateEnvelope) -> {ty} {{ {expression} }}\n"
            );
            if let Err(e) = zeile_protocol::compile_module(&module, false) {
                panic!("{e}");
            }
        }
        let style = text("zeile_style");
        let object = &style[style.find('{').unwrap()..=style.find('}').unwrap()];
        let mut config = zeile_protocol::EditorConfig::default();
        for (id, value) in serde_json::from_str::<BTreeMap<String, Value>>(object).unwrap() {
            let value = match value {
                Value::Number(n) => zeile_protocol::SettingValue::Int(n.as_i64().unwrap()),
                Value::String(s) => zeile_protocol::SettingValue::Str(s),
                other => panic!("{other}"),
            };
            config.apply_setting(&id, &value).unwrap();
        }
    }

    #[test]
    fn a_style_call_takes_settings_tokens_and_rules() {
        let style = |arguments| request("zeile_style", arguments);
        let Ok(LiveRequest::Style { settings, sheet }) = style(json!({
            "settings": {"font_size": 16},
            "tokens": {"$accent": "#ff8800", "brand": null},
            "rules": [
                {"part": "editor.caret", "state": "insert", "shape": "bar", "width": 3, "bg": null},
                {"part": "status"},
                {"part": "status", "state": null, "bg": "#112233", "height": null},
                {"part": "tabs", "height": null},
            ],
        })) else {
            panic!("refused");
        };
        assert_eq!(settings["font_size"], 16);
        assert_eq!(sheet.tokens["accent"], "#ff8800");
        assert_eq!(sheet.tokens["brand"], "", "taken back");
        assert_eq!(
            (sheet.rules[0].width, sheet.rules[0].shape.as_str()),
            (3, "bar")
        );
        assert_eq!(sheet.rules[0].clear, ["bg"]);
        assert!(sheet.rules[1].is_empty(), "taken back");
        assert_eq!(
            (sheet.rules[2].bg.as_str(), &sheet.rules[2].clear[..]),
            ("#112233", &["height".to_owned()][..])
        );
        assert!(
            !sheet.rules[3].is_empty(),
            "one property is not the whole part"
        );
        for (arguments, hint) in [
            (json!({}), "settings, tokens or rules"),
            (
                json!({"rules": [{"part": "nowhere", "bg": "#000000"}]}),
                "no part `nowhere`",
            ),
            (
                json!({"rules": [{"part": "status", "colour": "red"}]}),
                "has: fg, bg",
            ),
            (
                json!({"rules": [{"part": "status", "height": "tall"}]}),
                "whole number",
            ),
            (
                json!({"rules": [{"part": "status", "colour": null}]}),
                "has: fg, bg",
            ),
            (json!({"tokens": {"bad-name": null}}), "no token name"),
            (json!({"settings": {"font_sise": 16}}), "`font_size`"),
            (json!({"sheet": {}}), "unknown field"),
        ] {
            let e = style(arguments).unwrap_err();
            assert!(e.contains(hint), "{e}");
        }
    }

    #[test]
    fn arguments_become_requests_and_mistakes_are_named() {
        let put = request(
            "zeile_put",
            json!({"name":"bar","source":"x","place":"replace:status_line","note":"n","base":3}),
        );
        let Ok(LiveRequest::Put { base, place, .. }) = put else {
            panic!("{put:?}");
        };
        assert_eq!(base, Some(3));
        assert_eq!(
            place,
            Some(zeile_protocol::live::LivePlace::Replace(
                "status_line".into()
            ))
        );
        for (tool, arguments, hint) in [
            ("zeile_put", json!({"name":"x"}), "source"),
            (
                "zeile_put",
                json!({"name":"x","source":"","position":"left"}),
                "position",
            ),
            (
                "zeile_put",
                json!({"name":"x","source":"","place":"middle"}),
                "floating",
            ),
            (
                "zeile_put",
                json!({"name":"x","source":"","place":"replace:palette"}),
                "status_line",
            ),
            (
                "zeile_send",
                json!({"name":"x","action":"a","int_arg":"1"}),
                "expected i64",
            ),
        ] {
            let error = request(tool, arguments).unwrap_err();
            assert!(error.contains(hint), "{error}");
        }
        assert_eq!(
            request("zeile_status", Value::Null),
            Ok(LiveRequest::Status)
        );
    }

    #[test]
    fn agents_get_a_name_people_know() {
        for (info, name) in [
            (json!({"name":"claude-code","version":"2"}), "Claude Code"),
            (json!({"name":"codex-mcp-client","title":"Codex"}), "Codex"),
            (json!({"name":"x","title":"My\u{202e} Agent\n"}), "My Agent"),
            (json!({"name":"\u{1b}[31m"}), "31m"),
            (json!({}), "A coding agent"),
        ] {
            assert_eq!(client_name(&info), name);
        }
    }
}
