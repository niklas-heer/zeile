//! Background agent turns and child process lifecycle.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent_providers::{
    RuntimeMode, TextFrame, acp_command, acp_frame, api_key_names, build_acp_request,
    build_cli_invocation, configured_api_keys, find_program, http_invocation, parse_acp_line,
    parse_stream_line, redact_secrets, validate_agent_binary,
};
use crate::agent_threads::{AgentApproval, AgentFileChange, AgentToolCall};

const POLL: Duration = Duration::from_millis(20);
const TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_FRAME: u64 = 16 * 1024 * 1024;

/// Selects a project and an existing working directory inside it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AgentRunRequest {
    pub interactive_pi: bool,
    pub effort: String,
    pub thread_id: String,
    pub project_path: PathBuf,
    pub working_dir: PathBuf,
    pub provider_id: String,
    pub model: String,
    /// Last confirmed model for a restored session, if known.
    pub session_model: Option<String>,
    pub runtime_mode: RuntimeMode,
    pub session_id: Option<String>,
    pub prompt: String,
    pub attachments: Vec<crate::AgentAttachment>,
    /// An explicit executable path, primarily for testing against a local stub.
    pub binary_override: Option<PathBuf>,
    /// Lets the agent change the running editor during this turn.
    pub live: Option<crate::LiveLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStreamEvent {
    Delta(String),
    SteerAccepted,
    Inventory(String),
    Usage(crate::AgentUsage),
    ToolCall(AgentToolCall),
    FileChanged(AgentFileChange),
    SessionId(String),
    ApprovalRequested(AgentApproval),
    Completed { duration_ms: u64 },
    Failed(String),
}

impl AgentStreamEvent {
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed { .. } | Self::Failed(_))
    }
}

struct ApprovalDecision {
    id: String,
    allow: bool,
}

pub(crate) struct AgentRun {
    cancel: Arc<AtomicBool>,
    decisions: Sender<ApprovalDecision>,
    steering: Option<mpsc::SyncSender<String>>,
    handle: JoinHandle<()>,
}

impl AgentRun {
    pub(crate) fn start(
        req: AgentRunRequest,
        send: impl Fn(AgentStreamEvent) + Send + 'static,
    ) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let (decisions, responses) = mpsc::channel();
        let (sender, steer) = mpsc::sync_channel(1);
        let steering =
            (req.provider_id == "pi" && req.interactive_pi && req.attachments.is_empty())
                .then_some(sender);
        let handle = thread::Builder::new()
            .name("zeile-agent-turn".into())
            .spawn(move || {
                let started = Instant::now();
                let mut secrets = configured_api_keys();
                // An agent that looks for the token must not leave it in the history.
                secrets.extend(req.live.as_ref().map(|link| link.token.clone()));
                secrets.retain(|secret| !secret.is_empty());
                let text = RefCell::new(TextRedactor::new(&secrets));
                let emit = |mut event| {
                    if let AgentStreamEvent::Delta(delta) = event {
                        let delta = text.borrow_mut().push(delta);
                        if !delta.is_empty() {
                            send(AgentStreamEvent::Delta(delta));
                        }
                        return;
                    }
                    let held = text.borrow_mut().flush();
                    if !held.is_empty() {
                        send(AgentStreamEvent::Delta(held));
                    }
                    redact_event(&mut event, &secrets);
                    send(event);
                };
                let result = run_turn(&req, &cancelled, &responses, &secrets, &emit, &steer);
                let terminal = if cancelled.load(Ordering::Acquire) {
                    AgentStreamEvent::Failed("Agent turn cancelled".into())
                } else {
                    match result {
                        Ok(duration_ms) => AgentStreamEvent::Completed {
                            duration_ms: duration_ms
                                .filter(|ms| *ms != 0)
                                .unwrap_or_else(|| millis(started.elapsed())),
                        },
                        Err(error) => AgentStreamEvent::Failed(error),
                    }
                };
                emit(terminal);
            })
            .map_err(|e| format!("cannot start agent worker: {e}"))?;
        Ok(Self {
            cancel,
            decisions,
            steering,
            handle,
        })
    }

    pub(crate) fn steer(&self, text: String) -> bool {
        !text.trim().is_empty()
            && text.len() <= 16384
            && !configured_api_keys().iter().any(|k| text.contains(k))
            && self
                .steering
                .as_ref()
                .is_some_and(|s| s.try_send(text).is_ok())
    }
    pub(crate) fn cancel(&self) -> bool {
        !self.cancel.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn respond(&self, id: &str, allow: bool) -> bool {
        self.decisions
            .send(ApprovalDecision {
                id: id.into(),
                allow,
            })
            .is_ok()
    }

    pub(crate) fn join(self) {
        let _ = self.handle.join();
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn redact_event(event: &mut AgentStreamEvent, keys: &[String]) {
    let redact = |value: &mut String| {
        if keys.iter().any(|key| value.contains(key)) {
            *value = redact_secrets(value, keys);
        }
    };
    match event {
        AgentStreamEvent::Inventory(text)
        | AgentStreamEvent::Failed(text)
        | AgentStreamEvent::SessionId(text) => redact(text),
        AgentStreamEvent::ToolCall(call) => {
            redact(&mut call.id);
            redact(&mut call.name);
            redact(&mut call.summary);
            redact(&mut call.output);
            redact(&mut call.status);
            if let Some(path) = &mut call.file_path {
                redact(path);
            }
        }
        AgentStreamEvent::FileChanged(file) => {
            redact(&mut file.path);
            redact(&mut file.summary);
        }
        AgentStreamEvent::ApprovalRequested(approval) => {
            redact(&mut approval.summary);
            redact(&mut approval.command_or_path);
        }
        // Deltas continue each other, which is what [`TextRedactor`] is for.
        AgentStreamEvent::Delta(_)
        | AgentStreamEvent::SteerAccepted
        | AgentStreamEvent::Completed { .. }
        | AgentStreamEvent::Usage(_) => {}
    }
}

/// So few bytes of a secret give nothing away. Text that merely ends like the start of one
/// is never held back for them, or a word would miss its last letter while an agent thinks.
const HARMLESS_START: usize = 3;

/// Redacts text that arrives in pieces and is joined later: a secret may be split anywhere.
/// The answer is the only such text. Everything else arrives whole, each time.
struct TextRedactor<'a> {
    secrets: &'a [String],
    /// The end of the text so far, if a secret may start there.
    open: String,
    /// The bytes of `open` that are sent already.
    sent: usize,
}

impl<'a> TextRedactor<'a> {
    const fn new(secrets: &'a [String]) -> Self {
        Self {
            secrets,
            open: String::new(),
            sent: 0,
        }
    }

    /// Returns what may be sent now that `delta` arrived.
    fn push(&mut self, delta: String) -> String {
        let text = if self.open.is_empty() {
            delta
        } else {
            std::mem::take(&mut self.open) + &delta
        };
        let mut out = String::new();
        let mut from = 0;
        loop {
            let rest = &text[from..];
            let open = text.len() - self.start_at_end(rest);
            let found = self
                .secrets
                .iter()
                .filter_map(|secret| rest.find(secret.as_str()).map(|at| (at, secret.len())))
                .min_by_key(|&(at, len)| (at, std::cmp::Reverse(len)))
                // It may yet grow into a longer one.
                .filter(|(at, _)| from + at < open);
            let until = found.map_or(open, |(at, _)| from + at);
            out.push_str(text.get(from.max(self.sent)..until).unwrap_or_default());
            if let Some((_, len)) = found {
                out.push_str("[redacted]");
                from = until + len;
                continue;
            }
            self.sent = self.sent.saturating_sub(open);
            text[open..].clone_into(&mut self.open);
            if self.open.len() <= HARMLESS_START {
                out.push_str(&self.open[self.sent..]);
                self.sent = self.open.len();
            }
            return out;
        }
    }

    /// The length of the longest end of `text` that starts a secret without completing it.
    fn start_at_end(&self, text: &str) -> usize {
        let text = text.as_bytes();
        self.secrets
            .iter()
            .filter_map(|secret| {
                let secret = secret.as_bytes();
                (1..secret.len().min(text.len() + 1))
                    .rev()
                    .find(|&len| text.ends_with(&secret[..len]))
            })
            .max()
            .unwrap_or(0)
    }

    /// Returns what was held back, before something else happens. A secret that goes on
    /// after it still loses its rest.
    fn flush(&mut self) -> String {
        if self.secrets.iter().any(|secret| self.open.contains(secret)) {
            self.open.clear();
            self.sent = 0;
            return "[redacted]".into();
        }
        let held = self.open[self.sent..].to_owned();
        self.sent = self.open.len();
        held
    }
}

fn working_dir(req: &AgentRunRequest) -> Result<PathBuf, String> {
    let project = req
        .project_path
        .canonicalize()
        .map_err(|_| "cannot open agent project directory")?;
    let cwd = project
        .join(&req.working_dir)
        .canonicalize()
        .map_err(|_| "cannot open agent working directory")?;
    if !cwd.starts_with(&project) || !cwd.is_dir() {
        return Err("agent working directory must be inside the project".into());
    }
    Ok(cwd)
}

fn resolve_program(override_path: Option<&Path>, name: &str) -> Result<PathBuf, String> {
    if let Some(path) = override_path {
        validate_agent_binary(path)?;
        return Ok(path.to_owned());
    }
    find_program(name).ok_or_else(|| format!("{name} is not on PATH"))
}

mod live;
pub mod models;
pub use live::live_agent_support;

fn configure_agent_env(cmd: &mut Command, id: &str) {
    // Only the corresponding official CLI may use its API key from the
    // environment. BYOK transports authenticate through curl's stdin.
    for name in api_key_names() {
        if !matches!(
            (id, name),
            ("claude", "ANTHROPIC_API_KEY")
                | ("codex", "OPENAI_API_KEY")
                | ("gemini", "GEMINI_API_KEY")
        ) {
            cmd.env_remove(name);
        }
    }
    if let Some(path) = crate::agent_providers::agent_path() {
        cmd.env("PATH", path);
    }
}

pub fn reasoning_levels(provider: &str) -> &'static [&'static str] {
    match provider {
        "opencode" => &["low", "medium", "high", "xhigh"],
        "codex" => &["minimal", "low", "medium", "high", "xhigh"],
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "pi" => &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    }
}
fn configure_effort(req: &AgentRunRequest, args: &mut Vec<String>) -> Result<(), String> {
    let effort = req.effort.as_str();
    if effort.is_empty() {
        return Ok(());
    }
    if !reasoning_levels(&req.provider_id).contains(&effort) {
        return Err("Unsupported reasoning level".into());
    }
    match req.provider_id.as_str() {
        "codex" => {
            args.splice(
                1..1,
                ["-c".into(), format!("model_reasoning_effort=\"{effort}\"")],
            );
        }
        "claude" => args.extend(["--effort".into(), effort.into()]),
        "pi" => args.extend(["--thinking".into(), effort.into()]),
        _ => return Err("Unsupported provider".into()),
    }
    Ok(())
}

fn run_turn(
    req: &AgentRunRequest,
    cancelled: &AtomicBool,
    decisions: &Receiver<ApprovalDecision>,
    secrets: &[String],
    emit: &impl Fn(AgentStreamEvent),
    steer: &Receiver<String>,
) -> Result<Option<u64>, String> {
    let cwd = working_dir(req)?;
    if secrets.iter().any(|key| req.prompt.contains(key)) {
        return Err("The prompt contains a configured provider API key".into());
    }
    if req.live.is_some() {
        live_agent_support(&req.provider_id)?;
    }
    crate::AgentAttachment::check(&req.attachments, &req.provider_id)?;
    let _staged;
    let connection = req.live.as_ref().map(live::Connection::open).transpose()?;
    let override_path = req.binary_override.as_deref();
    let rpc = req.provider_id == "pi" && req.interactive_pi && req.attachments.is_empty();
    let mut whole_response = false;
    let mut body = None;
    let acp = matches!(req.provider_id.as_str(), "opencode" | "acp")
        || req.provider_id.starts_with("acp:");
    let mut cmd = match req.provider_id.as_str() {
        "claude" | "codex" | "gemini" | "pi" => {
            let mut invocation = build_cli_invocation(
                &req.provider_id,
                &req.model,
                req.runtime_mode,
                req.session_id.as_deref(),
            )?;
            if !req.attachments.is_empty() {
                match req.provider_id.as_str() {
                    "codex" | "pi" => {
                        _staged = crate::agent_media::Staged::stage(
                            &req.attachments,
                            &req.provider_id,
                            &mut invocation.args,
                        )?
                    }
                    "claude" => {
                        invocation
                            .args
                            .extend(["--input-format".into(), "stream-json".into()]);
                        body = Some(format!(
                            "{}\n",
                            json!({"type":"user","message":{"role":"user","content":crate::agent_media::content("claude",&req.prompt,&req.attachments)}})
                        ));
                    }
                    _ => return Err("Unsupported attachment".into()),
                }
            }
            if rpc {
                invocation
                    .args
                    .splice(0..3, ["--mode".into(), "rpc".into()]);
            }
            configure_effort(req, &mut invocation.args)?;
            if let Some(connection) = &connection {
                connection.connect(&req.provider_id, req.runtime_mode, &mut invocation.args)?;
            }
            let mut cmd = Command::new(resolve_program(override_path, invocation.program)?);
            if req.provider_id == "codex"
                && req.session_id.as_ref().is_some_and(|id| !id.is_empty())
            {
                // Codex otherwise reuses the saved session's working directory.
                cmd.arg(&invocation.args[0])
                    .arg("-C")
                    .arg(&cwd)
                    .args(&invocation.args[1..]);
            } else {
                cmd.args(invocation.args);
            }
            if body.is_none() {
                body = Some(req.prompt.clone());
            }
            cmd
        }
        _ if acp => {
            let (program, args) = if req.provider_id == "opencode" {
                (
                    resolve_program(override_path, "opencode")?,
                    vec!["acp".into()],
                )
            } else if override_path.is_some() {
                (resolve_program(override_path, "acp")?, Vec::new())
            } else {
                if req.provider_id != "acp" {
                    return Err("Choose the ACP executable in Providers".into());
                }
                acp_command()?
            };
            let mut cmd = Command::new(program);
            cmd.args(args);
            cmd
        }
        "anthropic-api" | "openai-api" | "gemini-api" | "openrouter" | "ollama" => {
            let invocation = http_invocation(
                &req.provider_id,
                &req.model,
                req.session_id.as_deref(),
                &req.prompt,
                &req.attachments,
            )?;
            let mut cmd = Command::new(resolve_program(override_path, "curl")?);
            cmd.args(invocation.args);
            body = Some(invocation.config);
            whole_response = invocation.whole_response;
            cmd
        }
        _ => return Err("unknown agent provider".into()),
    };
    if std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .any(|arg| {
            secrets
                .iter()
                .any(|key| arg.to_string_lossy().contains(key))
        })
    {
        return Err("agent command arguments contain a configured provider API key".into());
    }

    configure_agent_env(&mut cmd, &req.provider_id);
    live::configure_env(&mut cmd);
    cmd.current_dir(&cwd);
    if cancelled.load(Ordering::Acquire) {
        return Err("Agent turn cancelled".into());
    }
    let mut process = AgentProcess::spawn(cmd, true, whole_response)?;
    if rpc {
        return run_pi(&mut process, &req.prompt, cancelled, steer, emit);
    }
    if let Some(input) = body {
        process.send(input)?;
        process.input = None;
    }
    if acp {
        run_acp(
            &mut process,
            req,
            &live::acp_servers(connection.as_ref()),
            &cwd,
            cancelled,
            decisions,
            emit,
        )?;
        return Ok(None);
    }

    let deadline = Instant::now() + TURN_TIMEOUT;
    let mut progress = TurnProgress::default();
    while let Some(line) = process.next_frame(deadline, cancelled)? {
        progress.accept(&req.provider_id, &line, emit)?;
    }
    let status = process
        .exit
        .ok_or("agent process exit status was unavailable")?;
    if !status.success() {
        return Err(format!("Agent provider exited with {status}"));
    }
    progress
        .duration_ms
        .map(Some)
        .ok_or_else(|| "Agent stream closed before turn completion".into())
}

#[derive(Default)]
struct TurnProgress {
    duration_ms: Option<u64>,
    session: Option<String>,
    tools: HashMap<String, AgentToolCall>,
    partial_text: HashSet<String>,
    /// There is an answer already, so another message needs a gap before it.
    answered: bool,
    /// The next text starts another message.
    new_message: bool,
}

impl TurnProgress {
    fn accept(
        &mut self,
        provider: &str,
        line: &str,
        emit: &impl Fn(AgentStreamEvent),
    ) -> Result<(), String> {
        let Some(chunk) = parse_stream_line(provider, line) else {
            return Ok(());
        };
        let already_streamed = match chunk.text_frame {
            Some(TextFrame::Partial(parent)) => {
                self.partial_text.insert(parent);
                false
            }
            Some(TextFrame::Final(parent)) => self.partial_text.remove(&parent),
            None => false,
        };
        for event in chunk.events {
            match event {
                AgentStreamEvent::Delta(_) if already_streamed => {}
                AgentStreamEvent::Delta(text) if !text.is_empty() => {
                    let gap = self.answered && self.new_message;
                    self.answered = true;
                    // Codex sends messages whole.
                    self.new_message = provider == "codex";
                    emit(AgentStreamEvent::Delta(if gap {
                        format!("\n\n{text}")
                    } else {
                        text
                    }));
                }
                AgentStreamEvent::Completed { duration_ms } => self.duration_ms = Some(duration_ms),
                AgentStreamEvent::Failed(error) => return Err(error),
                AgentStreamEvent::SessionId(id) if self.session.as_ref() == Some(&id) => {}
                AgentStreamEvent::SessionId(id) => {
                    self.session = Some(id.clone());
                    emit(AgentStreamEvent::SessionId(id));
                }
                AgentStreamEvent::ToolCall(call) if !call.id.is_empty() => {
                    // News of a tool that runs already can come in the middle of a message.
                    self.new_message |= !self.tools.contains_key(&call.id);
                    let call = self.merge_tool(call);
                    let file = if call.status == "completed"
                        && matches!(
                            (provider, call.name.as_str()),
                            ("claude", "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
                                | ("gemini", "replace" | "write_file")
                                | ("pi", "edit" | "write")
                        ) {
                        call.file_path.as_ref().map(|path| AgentFileChange {
                            path: path.clone(),
                            summary: call.name.clone(),
                            ..AgentFileChange::default()
                        })
                    } else {
                        None
                    };
                    emit(AgentStreamEvent::ToolCall(call));
                    if let Some(file) = file {
                        emit(AgentStreamEvent::FileChanged(file));
                    }
                }
                event => emit(event),
            }
        }
        Ok(())
    }

    fn merge_tool(&mut self, mut call: AgentToolCall) -> AgentToolCall {
        if let Some(previous) = self.tools.remove(&call.id) {
            if call.name.is_empty() {
                call.name = previous.name;
            }
            if call.output.is_empty() {
                call.output = previous.output;
            }
            if call.summary.is_empty() {
                call.summary = previous.summary;
            }
            if call.file_path.is_none() {
                call.file_path = previous.file_path;
            }
            if call.status.is_empty() {
                call.status = previous.status;
            }
        }
        if !matches!(call.status.as_str(), "failed" | "completed") {
            self.tools.insert(call.id.clone(), call.clone());
        }
        call
    }
}

struct AgentProcess {
    child: Child,
    input: Option<Sender<String>>,
    frames: Receiver<Result<String, String>>,
    reader_done: bool,
    exit: Option<ExitStatus>,
}

impl AgentProcess {
    fn spawn(mut cmd: Command, pipe_input: bool, whole_response: bool) -> Result<Self, String> {
        cmd.stdin(if pipe_input {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        // Provider stderr may contain credentials, request data, or tool output.
        .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("cannot launch agent provider: {e}"))?;
        let (tx, frames) = mpsc::sync_channel(32);
        let mut process = Self {
            input: None,
            frames,
            reader_done: false,
            exit: None,
            child,
        };
        if let Some(mut stdin) = process.child.stdin.take() {
            let (input, writes) = mpsc::channel::<String>();
            thread::Builder::new()
                .name("zeile-agent-stdin".into())
                .spawn(move || {
                    for text in writes {
                        if stdin.write_all(text.as_bytes()).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| format!("cannot start agent stdin worker: {e}"))?;
            process.input = Some(input);
        }
        let stdout = process
            .child
            .stdout
            .take()
            .ok_or("agent stdout is unavailable")?;
        thread::Builder::new()
            .name("zeile-agent-stdout".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    let mut bounded = (&mut stdout).take(MAX_FRAME + 1);
                    let size = if whole_response {
                        bounded.read_to_end(&mut line)
                    } else {
                        bounded.read_until(b'\n', &mut line)
                    };
                    let frame = match size {
                        Ok(0) => break,
                        Ok(size) if size as u64 <= MAX_FRAME => {
                            String::from_utf8(line).map_err(|_| "agent stream is not UTF-8".into())
                        }
                        Ok(_) => Err("agent response exceeded the frame size limit".into()),
                        Err(_) => Err("cannot read agent stream".into()),
                    };
                    let done = whole_response || frame.is_err();
                    if tx.send(frame).is_err() || done {
                        break;
                    }
                }
            })
            .map_err(|e| format!("cannot start agent stdout worker: {e}"))?;
        Ok(process)
    }

    fn send(&self, frame: String) -> Result<(), String> {
        self.input
            .as_ref()
            .ok_or("agent stdin is closed")?
            .send(frame)
            .map_err(|_| "agent stdin exited".into())
    }

    fn check(&mut self) -> Result<(), String> {
        if self.exit.is_none() {
            self.exit = self
                .child
                .try_wait()
                .map_err(|_| "cannot check agent process status")?;
            if self.exit.is_some() {
                // A descendant can inherit the pipes after the provider exits.
                signal_process_group(&self.child);
            }
        }
        Ok(())
    }

    fn poll_frame(&mut self, deadline: Instant, cancelled: &AtomicBool) -> Result<Frame, String> {
        self.check()?;
        check_turn(deadline, cancelled)?;
        if self.reader_done {
            if self.exit.is_some() {
                return Ok(Frame::End);
            }
            thread::sleep(POLL);
        } else {
            match self.frames.recv_timeout(POLL) {
                Ok(frame) => return frame.map(Frame::Data),
                Err(RecvTimeoutError::Disconnected) => self.reader_done = true,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        Ok(Frame::Pending)
    }

    fn next_frame(
        &mut self,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Option<String>, String> {
        loop {
            match self.poll_frame(deadline, cancelled)? {
                Frame::Data(line) => return Ok(Some(line)),
                Frame::End => return Ok(None),
                Frame::Pending => {}
            }
        }
    }
}

enum Frame {
    Data(String),
    Pending,
    End,
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        if self.exit.is_none() {
            signal_process_group(&self.child);
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(unix)]
fn signal_process_group(child: &Child) {
    // The provider is its own process-group leader. Use the OS kill utility
    // with an explicit negative group id to cover ordinary tool subprocesses.
    let _ = Command::new("/bin/kill")
        .env_clear()
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn signal_process_group(_child: &Child) {}

fn check_turn(deadline: Instant, cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("Agent turn cancelled".into())
    } else if Instant::now() >= deadline {
        Err("Agent turn timed out".into())
    } else {
        Ok(())
    }
}

const ACP_INITIALIZE: u64 = 1;
const ACP_SESSION: u64 = 2;
const ACP_MODEL: u64 = 3;
const ACP_PROMPT: u64 = 4;
const ACP_EFFORT: u64 = 5;
static NEXT_APPROVAL: AtomicU64 = AtomicU64::new(1);

fn run_acp(
    process: &mut AgentProcess,
    req: &AgentRunRequest,
    servers: &Value,
    cwd: &Path,
    cancelled: &AtomicBool,
    decisions: &Receiver<ApprovalDecision>,
    emit: &impl Fn(AgentStreamEvent),
) -> Result<(), String> {
    let deadline = Instant::now() + TURN_TIMEOUT;
    let cwd = cwd
        .to_str()
        .ok_or("ACP requires a UTF-8 working directory")?;
    process.send(build_acp_request(
        ACP_INITIALIZE,
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {},
            "clientInfo": {"name": "zeile", "version": env!("CARGO_PKG_VERSION")}}),
    ))?;
    let mut expected = ACP_INITIALIZE;
    let mut config = Value::Null;
    let mut session = req.session_id.clone().filter(|id| !id.is_empty());
    let mut progress = TurnProgress::default();
    let mut pending = VecDeque::<AcpApproval>::new();
    loop {
        while let Ok(decision) = decisions.try_recv() {
            if let Some(approval) =
                pending.pop_front_if(|approval| approval.public_id == decision.id)
            {
                approval.respond(process, decision.allow)?;
                if let Some(next) = pending.front() {
                    emit(next.event());
                }
            }
        }
        if cancelled.load(Ordering::Acquire) {
            for approval in pending {
                let _ = send_permission(process, &approval.rpc_id, None);
            }
            if let Some(session_id) = &session {
                let _ = process.send(acp_frame(
                    json!({"jsonrpc": "2.0", "method": "session/cancel",
                    "params": {"sessionId": session_id}}),
                ));
            }
            // Give the stdio writer a bounded chance to deliver cancellation.
            let grace = Instant::now() + Duration::from_millis(100);
            let grace_cancel = AtomicBool::new(false);
            while let Ok(frame) = process.poll_frame(grace, &grace_cancel) {
                match frame {
                    Frame::End => break,
                    Frame::Data(line)
                        if parse_acp_line(&line)
                            .is_some_and(|v| v["id"] == ACP_PROMPT && v["method"].is_null()) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
            return Err("Agent turn cancelled".into());
        }
        let line = match process.poll_frame(deadline, cancelled) {
            Ok(Frame::Data(line)) => line,
            Ok(Frame::Pending) => continue,
            Ok(Frame::End) => return Err("ACP agent exited before finishing the turn".into()),
            Err(_) if cancelled.load(Ordering::Acquire) => continue,
            Err(error) => return Err(error),
        };
        let Some(v) = parse_acp_line(&line) else {
            continue;
        };
        if let Some(method) = v["method"].as_str() {
            let params = &v["params"];
            if method == "session/update"
                && expected == ACP_PROMPT
                && params["sessionId"].as_str() == session.as_deref()
            {
                progress.accept("acp", &line, emit)?;
            } else if let Some(id) = v.get("id").filter(|id| id.is_string() || id.is_number()) {
                if method == "session/request_permission"
                    && expected == ACP_PROMPT
                    && params["sessionId"].as_str() == session.as_deref()
                {
                    let approval = AcpApproval::new(id.clone(), params);
                    if approval.allow.is_none() {
                        approval.respond(process, false)?;
                    } else if req.runtime_mode == RuntimeMode::FullAccess
                        || (req.runtime_mode == RuntimeMode::AutoAcceptEdits
                            && params["toolCall"]["kind"] == "edit")
                        || (req.live.is_some() && live::is_live_call(&params["toolCall"]))
                    {
                        approval.respond(process, true)?;
                    } else {
                        if pending.is_empty() {
                            emit(approval.event());
                        }
                        pending.push_back(approval);
                    }
                } else {
                    process.send(acp_frame(json!({"jsonrpc": "2.0", "id": id, "error":
                        {"code": -32601, "message": "Client method unavailable"}})))?;
                }
            }
            continue;
        }
        if v["id"].as_u64() != Some(expected) {
            continue;
        }
        if !v["error"].is_null() {
            return Err(match expected {
                ACP_INITIALIZE => "ACP initialization failed",
                ACP_SESSION => {
                    "ACP could not open a session. Check the harness login and session ID"
                }
                ACP_MODEL => "ACP could not select the requested model",
                _ => "ACP agent reported a failed turn",
            }
            .into());
        }
        let result = &v["result"];
        match expected {
            ACP_INITIALIZE => {
                if !req.attachments.is_empty()
                    && result["agentCapabilities"]["promptCapabilities"]["image"] != true
                {
                    return Err("This ACP adapter does not accept images".into());
                }
                if result["protocolVersion"] != 1 {
                    return Err("ACP agent did not negotiate protocol version 1".into());
                }
                let mut params = json!({"cwd": cwd, "mcpServers": servers});
                let method = if let Some(id) = &session {
                    if result["agentCapabilities"]["loadSession"] != true {
                        return Err("ACP agent cannot restore this session".into());
                    }
                    params["sessionId"] = json!(id);
                    "session/load"
                } else {
                    "session/new"
                };
                expected = ACP_SESSION;
                process.send(build_acp_request(expected, method, params))?;
            }
            ACP_SESSION => {
                config = result["configOptions"].clone();
                if session.is_none() {
                    session = result["sessionId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                }
                let id = session
                    .as_deref()
                    .ok_or("ACP agent did not return a session ID")?;
                emit(AgentStreamEvent::SessionId(id.into()));
                // Some adapters return an empty result from session/load. Trust
                // the restored choice only when the last successful turn used it.
                let restored = req.session_id.is_some()
                    && req.session_model.as_deref() == Some(req.model.as_str())
                    && models::model_option(result).is_none()
                    && !result["models"]["availableModels"].is_array();
                if req.model.is_empty() || restored {
                    expected = configure_acp(process, id, req, &config)?;
                } else {
                    expected = ACP_MODEL;
                    let (method, params) = if let Some(config_id) =
                        models::model_option(result).and_then(|o| o["id"].as_str())
                    {
                        (
                            "session/set_config_option",
                            json!({"sessionId":id,"configId":config_id,"value":req.model}),
                        )
                    } else if result["models"]["availableModels"].is_array() {
                        (
                            "session/set_model",
                            json!({"sessionId":id,"modelId":req.model}),
                        )
                    } else {
                        return Err("ACP agent does not expose a model selector".into());
                    };
                    process.send(build_acp_request(expected, method, params))?;
                }
            }
            ACP_MODEL => {
                if result["configOptions"].is_array() {
                    config = result["configOptions"].clone();
                }
                expected = configure_acp(
                    process,
                    session.as_deref().ok_or("Missing session")?,
                    req,
                    &config,
                )?;
            }
            ACP_EFFORT => {
                expected = ACP_PROMPT;
                send_acp_prompt(
                    process,
                    session.as_deref().ok_or("ACP session ID is missing")?,
                    req,
                )?;
            }
            ACP_PROMPT => {
                progress.accept("acp", &line, emit)?;
                match result["stopReason"].as_str() {
                    Some("end_turn" | "stop") => return Ok(()),
                    Some("max_tokens") => return Err("ACP agent reached its token limit".into()),
                    Some("max_turn_requests") => {
                        return Err("ACP agent reached its request limit".into());
                    }
                    Some("refusal") => return Err("ACP agent refused the request".into()),
                    Some("cancelled") => return Err("Agent turn cancelled".into()),
                    _ => return Err("ACP agent returned no recognized stop reason".into()),
                }
            }
            _ => unreachable!("all sent ACP requests have known ids"),
        }
    }
}

fn configure_acp(
    process: &AgentProcess,
    session: &str,
    req: &AgentRunRequest,
    config: &Value,
) -> Result<u64, String> {
    if req.effort.is_empty() {
        send_acp_prompt(process, session, req)?;
        return Ok(ACP_PROMPT);
    }
    let option = config
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| {
            (row["category"] == "thought_level"
                || matches!(
                    row["id"].as_str(),
                    Some("reasoning_effort" | "thinking" | "variant" | "thought_level")
                ))
                && row["options"]
                    .as_array()
                    .is_some_and(|options| options.iter().any(|o| o["value"] == req.effort))
        })
        .ok_or("This adapter does not offer that reasoning level. Choose Auto or another model.")?;
    process.send(build_acp_request(
        ACP_EFFORT,
        "session/set_config_option",
        json!({"sessionId":session,"configId":option["id"],"value":req.effort}),
    ))?;
    Ok(ACP_EFFORT)
}
fn send_acp_prompt(
    process: &AgentProcess,
    session: &str,
    req: &AgentRunRequest,
) -> Result<(), String> {
    process.send(build_acp_request(
        ACP_PROMPT,
        "session/prompt",
        json!({
            "sessionId": session, "prompt": crate::agent_media::content("acp",&req.prompt,&req.attachments),
        }),
    ))
}

struct AcpApproval {
    rpc_id: Value,
    public_id: String,
    allow: Option<String>,
    reject: Option<String>,
    call: Value,
    created_ms: u64,
}

impl AcpApproval {
    fn new(rpc_id: Value, params: &Value) -> Self {
        let options = params["options"].as_array();
        let find = |kind: &str| {
            options?.iter().find(|o| o["kind"] == kind)?["optionId"]
                .as_str()
                .map(str::to_owned)
        };
        Self {
            rpc_id,
            public_id: format!("approval-{}", NEXT_APPROVAL.fetch_add(1, Ordering::Relaxed)),
            allow: find("allow_once"),
            reject: find("reject_once"),
            call: params["toolCall"].clone(),
            created_ms: millis(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
        }
    }

    fn event(&self) -> AgentStreamEvent {
        let command = &self.call["rawInput"]["command"];
        let path = &self.call["locations"][0]["path"];
        AgentStreamEvent::ApprovalRequested(AgentApproval {
            id: self.public_id.clone(),
            summary: self.call["title"]
                .as_str()
                .unwrap_or("ACP tool permission")
                .into(),
            command_or_path: command
                .as_str()
                .or_else(|| path.as_str())
                .unwrap_or_default()
                .into(),
            created_ms: self.created_ms,
        })
    }

    fn respond(&self, process: &AgentProcess, allow: bool) -> Result<(), String> {
        let option = if allow { &self.allow } else { &self.reject };
        send_permission(process, &self.rpc_id, option.as_deref())
    }
}

fn send_permission(process: &AgentProcess, id: &Value, option: Option<&str>) -> Result<(), String> {
    let outcome = match option {
        Some(id) => json!({"outcome": "selected", "optionId": id}),
        None => json!({"outcome": "cancelled"}),
    };
    process.send(acp_frame(
        json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}),
    ))
}

// A Pi RPC process lives for one Studio turn, including provider retries.
// Its session ID, rather than a resident process, connects subsequent turns.
fn run_pi(
    process: &mut AgentProcess,
    prompt: &str,
    cancelled: &AtomicBool,
    steer: &Receiver<String>,
    emit: &impl Fn(AgentStreamEvent),
) -> Result<Option<u64>, String> {
    let deadline = Instant::now() + TURN_TIMEOUT;
    process.send(acp_frame(json!({"type":"get_state","id":"state"})))?;
    process.send(acp_frame(json!({"type":"get_commands","id":"commands"})))?;
    process.send(acp_frame(
        json!({"type":"prompt","id":"start","message":prompt}),
    ))?;
    let mut progress = TurnProgress::default();
    let mut waiting = false;
    let mut failure = None;
    loop {
        if !waiting && let Ok(text) = steer.try_recv() {
            process.send(acp_frame(
                json!({"type":"steer","id":"instruction","message":text}),
            ))?;
            waiting = true;
        }
        let line = match process.poll_frame(deadline, cancelled)? {
            Frame::Data(s) => s,
            Frame::Pending => continue,
            Frame::End => {
                return Err(failure.unwrap_or_else(|| "Pi closed before the turn settled".into()));
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("response") => match v["id"].as_str() {
                Some("commands") if v["success"] == true => {
                    let skills = v["data"]["commands"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|item| item["source"] == "skill")
                        .filter_map(|item| item["name"].as_str())
                        .filter(|s| {
                            s.len() <= 96
                                && s.chars().all(|c| c.is_alphanumeric() || "_.-:".contains(c))
                        })
                        .take(80)
                        .collect::<Vec<_>>();
                    emit(AgentStreamEvent::Inventory(format!(
                        "Pi skills · {}",
                        skills.join(", ")
                    )));
                }
                Some("state") => {
                    if let Some(id) = v["data"]["sessionId"].as_str() {
                        emit(AgentStreamEvent::SessionId(id.into()));
                    }
                }
                Some("start") if v["success"] != true => {
                    return Err("Pi refused the prompt. Check the selected model.".into());
                }
                Some("start") if v["data"]["disposition"] == "handled" => return Ok(None),
                Some("instruction") if waiting && v["success"] == true => {
                    waiting = false;
                    emit(AgentStreamEvent::SteerAccepted);
                }
                _ => {}
            },
            Some("agent_settled") => {
                if let Some(e) = failure {
                    return Err(e);
                }
                progress.accept("pi", &line, emit)?;
                return Ok(None);
            }
            Some("extension_ui_request") => {
                process.send(acp_frame(
                    json!({"type":"extension_ui_response","id":v["id"],"cancelled":true}),
                ))?;
            }
            _ => {
                if v["type"] == "message_end" && v["message"]["role"] == "assistant" {
                    failure = None;
                }
                if let Err(e) = progress.accept("pi", &line, emit) {
                    failure = Some(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_of_one_turn_do_not_run_together() {
        let events = RefCell::new(String::new());
        let emit = |event| {
            if let AgentStreamEvent::Delta(text) = event {
                events.borrow_mut().push_str(&text);
            }
        };
        let turn = |provider: &str, lines: &[Value]| {
            let mut progress = TurnProgress::default();
            for line in lines {
                progress.accept(provider, &line.to_string(), &emit).unwrap();
            }
            events.take()
        };
        let say = |text: &str| json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}});
        let tool = json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"t","name":"Read","input":{}}]}});
        let done = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t","content":"ok"}]}});
        assert_eq!(
            turn(
                "claude",
                &[
                    tool.clone(),
                    say("Writ"),
                    done,
                    say("ing."),
                    tool,
                    say("Done.")
                ]
            ),
            "Writing.\n\nDone."
        );
        let say = |text: &str| json!({"type":"item.completed","item":{"type":"agent_message","text":text}});
        assert_eq!(turn("codex", &[say("One."), say("Two.")]), "One.\n\nTwo.");
    }

    const TOKEN: &str = "5ecre7-5ecre8-0f-0ne-turn";

    /// What the history joins together. `None` is an event of another kind.
    fn joined(secrets: &[&str], deltas: &[Option<&str>]) -> String {
        let secrets: Vec<String> = secrets.iter().map(|s| (*s).into()).collect();
        let mut redactor = TextRedactor::new(&secrets);
        let mut out = String::new();
        for delta in deltas {
            out += &match delta {
                Some(delta) => redactor.push((*delta).into()),
                None => redactor.flush(),
            };
        }
        out + &redactor.flush()
    }

    #[test]
    fn a_secret_split_anywhere_is_redacted() {
        let text = format!("I found {TOKEN}, é.");
        for at in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
            let (a, b) = text.split_at(at);
            let inside = at.saturating_sub("I found ".len());
            for between in [&[Some(a), Some(b)][..], &[Some(a), None, Some(b)]] {
                let out = joined(&[TOKEN], between);
                assert!(!out.contains(TOKEN), "{at}: {out}");
                // Nothing of the secret remains but a start too short to matter, unless
                // something else happened in its middle.
                if between.len() == 2 {
                    let start = if inside <= HARMLESS_START { inside } else { 0 };
                    let expected = format!("I found {}[redacted], é.", &TOKEN[..start]);
                    assert_eq!(out, expected, "{at}");
                } else {
                    assert!(out.ends_with("[redacted], é."), "{at}: {out}");
                }
            }
        }
        let letters: Vec<String> = text.chars().map(String::from).collect();
        let letters: Vec<_> = letters.iter().map(|s| Some(s.as_str())).collect();
        assert_eq!(joined(&[TOKEN], &letters), "I found 5ec[redacted], é.");
    }

    #[test]
    fn text_that_only_looks_like_a_secret_arrives_whole() {
        let text = "5ecre7-5ecre7-5ecre8-0f-0nE 5ecre7-5ecre8-0f-0ne-tur";
        for at in 0..=text.len() {
            for end in at..=text.len() {
                let parts = [&text[..at], &text[at..end], &text[end..]].map(Some);
                assert_eq!(joined(&[TOKEN], &parts), text);
            }
        }
        // Ordinary text does not wait, not even for one letter.
        let secrets = [TOKEN.to_owned()];
        let mut redactor = TextRedactor::new(&secrets);
        for word in ["Look at 5", "e", "c", "tion 5e"] {
            assert_eq!(redactor.push(word.into()), word);
        }
    }

    #[test]
    fn secrets_that_start_alike_are_all_redacted() {
        let secrets = ["key-12", "key-12-longer"];
        for (text, expected) in [
            ("a key-12-longer b", "a [redacted] b"),
            ("a key-12-lost b", "a [redacted]-lost b"),
            ("a key-12", "a [redacted]"),
            ("key-12key-12", "[redacted][redacted]"),
        ] {
            assert_eq!(joined(&secrets, &[Some(text)]), expected);
            for at in 0..=text.len() {
                let (a, b) = text.split_at(at);
                let out = joined(&secrets, &[Some(a), Some(b)]);
                assert!(!out.contains("key-12"), "{at}: {out}");
                let out = joined(&secrets, &[Some(a), None, Some(b)]);
                assert!(!out.contains("key-12"), "{at}: {out}");
            }
        }
    }
}
