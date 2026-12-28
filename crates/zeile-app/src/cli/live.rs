//! `zeile live` and `zeile mcp`: change the running editor from a terminal or a coding
//! agent.
//!
//! Both are clients of the editor's local socket and send the same requests. This file has
//! what they share (finding an editor, introducing themselves, showing answers) and the
//! one-shot commands. [`prompt`] is the interactive prompt and [`mcp`] the MCP server.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use zeile_protocol::live::{
    LIVE_PROTOCOL, LiveAnswer, LiveDiagnostic, LiveError, LiveErrorCode, LiveHealth, LiveModule,
    LiveOutcome, LivePlace, LiveRequest, LiveScope, LiveStatus, MAX_LIVE_SOURCE_BYTES,
    live_plugin_name,
};
use zeile_protocol::{Action, Part, StyleSheet, no_such_part, setting_descriptor};
use zeile_services::live::{
    LIVE_KEY_ENV, LIVE_SOCKET_ENV, LiveClient, LiveClientError, LiveInstance, live_instances,
    live_key, live_runtime_dir, live_secret,
};

use crate::live::{check_look_setting, guide};
use crate::styles::{rule_from, sheet_words};

mod mcp;
mod picture;
mod prompt;
#[cfg(all(test, unix))]
mod tests;

/// How long the editor may take for one request.
const ANSWER_WAIT: Duration = Duration::from_secs(45);
/// How long `zeile live` waits for the person to answer the prompt in the window.
const CONSENT_WAIT: Duration = Duration::from_secs(300);
/// How long an answer that needs no person may take, such as one while an earlier no still
/// holds. After that the window asks, and the person has to hear the code.
const FIRST_WAIT: Duration = Duration::from_millis(300);

const OK: i32 = 0;
/// The editor refused the request, or a change did not work.
const FAILED: i32 = 1;
const USAGE: i32 = 2;
/// There is no session: no editor found, it went away, or the person said no.
const NO_SESSION: i32 = 3;

const HELP: &str = "\
usage: zeile live [--instance PID] [COMMAND] [--json]

Without a command, opens a prompt. Zeile asks you in its window to allow the session.

Commands:
  eval EXPRESSION [--module NAME]    evaluate Morrow in the running editor
  put FILE.mr [--at PLACE] [--name NAME] [--note TEXT] [--base N] [--reset] [--dry-run] [--watch]
                                     show or update a module; --watch does so on every save
  look [NAME] [--image FILE.png]     what a module, or the window, shows now; --image saves
                                     a picture of the module
  send NAME ACTION [INT] [TEXT]      press a control of a module
  undo [NAME]                        go back one change
  remove NAME                        take a module away
  style SETTING VALUE                change a setting for this session, `null` restores it
  style PART[:STATE] PROPERTY=VALUE...
                                     restyle a part: style editor.caret:insert shape=bar width=3;
                                     `width=null` takes one property back, `null` alone all
  style '$NAME' COLOUR               change a colour everywhere: style '$accent' '#ff8800'
  bind KEY COMMAND                   give a key another meaning for this session, such as
                                     bind insert:C-j move_down; `null` gives it back
  api [WORDS]                        search the plugin interface; without words, the guide
  api style [WORD]                   parts, states and properties that `style` knows
  api bind [WORD]                    commands that a key can run and a plugin can change
  source NAME                        source of a live module or a built-in tool
  status                             modules, scope and overrides
  list                               running editors

PLACE is left, right, top, bottom, floating, surfaces or replace:SURFACE.
Exit status: 0 done, 1 refused or failed, 2 wrong usage, 3 no editor or not allowed.
";

const MCP_HELP: &str = "\
usage: zeile mcp [--instance PID]

An MCP server on standard input and output. It gives a coding agent tools to add panels,
status items and marks to the running Zeile window, and to change its look. Agents that you
start in Agent Studio have them once you turn Live on. To add them to others:

  claude mcp add zeile -- zeile mcp
  codex mcp add zeile -- zeile mcp

Zeile asks you in its window before an agent can use them.

--instance PID chooses a window. `zeile live list` shows them.
";

/// Where to find the editor and how to introduce this process to it.
pub(crate) struct LiveEnv {
    /// From [`LIVE_SOCKET_ENV`].
    socket: Option<PathBuf>,
    /// From the socket [`LIVE_KEY_ENV`] names. Never shown.
    token: Option<String>,
    /// Where running editors publish their sockets.
    dir: Option<PathBuf>,
    cwd: PathBuf,
}

impl LiveEnv {
    fn from_system() -> Self {
        Self::from_vars(|name| std::env::var_os(name))
    }

    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name| var(name).filter(|v| !v.is_empty());
        Self {
            socket: var(LIVE_SOCKET_ENV).map(PathBuf::from),
            // Without its key the turn is over. An empty token makes the editor say so,
            // while none would ask the person about an agent they never let in.
            token: var(LIVE_KEY_ENV).map(|path| live_key(path.as_ref()).unwrap_or_default()),
            dir: live_runtime_dir().ok(),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }

    fn instances(&self) -> Vec<LiveInstance> {
        self.dir.as_deref().map(live_instances).unwrap_or_default()
    }

    /// The editor to talk to: the chosen one, the one that started this process, the only
    /// one, or the one that has the current directory open.
    fn socket(&self, instance: Option<u32>) -> Result<PathBuf, LiveClientError> {
        let none = |message: String| Err(LiveClientError::NoEditor(message));
        if instance.is_none()
            && let Some(socket) = &self.socket
        {
            return Ok(socket.clone());
        }
        let mut running = self.instances();
        if let Some(pid) = instance {
            return match running.into_iter().find(|i| i.pid == pid) {
                Some(found) => Ok(found.socket),
                None => none(format!(
                    "no running Zeile has the process id {pid}. `zeile live list` shows them"
                )),
            };
        }
        if running.len() > 1 {
            // The deepest root wins, for a project inside another one.
            let here = std::fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
            let depth = |i: &LiveInstance| i.root.components().count();
            let around: Vec<_> = running
                .iter()
                .filter(|i| here.starts_with(&i.root))
                .collect();
            let deepest = around.iter().map(|i| depth(i)).max().unwrap_or(0);
            let mut best = around.into_iter().filter(|i| depth(i) == deepest);
            if let (Some(one), None) = (best.next(), best.next()) {
                return Ok(one.socket.clone());
            }
            return none(format!(
                "several Zeile windows are open. Choose one with --instance PID:\n{}",
                instance_lines(&running)
            ));
        }
        match running.pop() {
            Some(one) => Ok(one.socket),
            None if cfg!(unix) => {
                none("no running Zeile accepts live sessions. Start Zeile first".into())
            }
            None => none("live sessions are not supported on this system yet".into()),
        }
    }
}

fn instance_lines(instances: &[LiveInstance]) -> String {
    let mut text = String::new();
    for i in instances {
        let _ = writeln!(text, "  {:<8} {:<8} {}", i.pid, i.zeile, i.root.display());
    }
    text
}

/// A connection that has said hello and may still wait for the person.
struct Knock {
    client: LiveClient,
    hello: u64,
    /// What the prompt in the window shows. `None` with a token, where nobody is asked.
    code: Option<String>,
}

/// What `Welcome` said.
struct Welcome {
    scope: LiveScope,
    zeile: String,
}

impl Knock {
    fn new(env: &LiveEnv, instance: Option<u32>, name: &str) -> Result<Self, LiveClientError> {
        let mut client = LiveClient::connect(&env.socket(instance)?)?;
        let code = match env.token {
            Some(_) => None,
            None => Some(pairing_code()?),
        };
        let hello = client.send(LiveRequest::Hello {
            protocol: LIVE_PROTOCOL,
            client: name.to_owned(),
            token: env.token.clone(),
            code: code.clone(),
        })?;
        Ok(Self {
            client,
            hello,
            code,
        })
    }

    fn wait(&mut self, timeout: Duration) -> Result<Welcome, LiveClientError> {
        match self.client.wait(self.hello, timeout)? {
            LiveAnswer::Welcome { scope, zeile, .. } => Ok(Welcome { scope, zeile }),
            _ => Err(LiveClientError::Invalid(
                "Zeile answered the greeting with something else".into(),
            )),
        }
    }
}

/// Four characters that cannot be mistaken for each other.
fn pairing_code() -> Result<String, LiveClientError> {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let secret = live_secret().map_err(|e| LiveClientError::Invalid(e.to_string()))?;
    Ok((0..4)
        .filter_map(|i| u8::from_str_radix(secret.get(i * 2..i * 2 + 2)?, 16).ok())
        .map(|byte| char::from(LETTERS[usize::from(byte) % LETTERS.len()]))
        .collect())
}

/// An open session that remembers which generation of each module it has seen.
struct Session {
    client: LiveClient,
    generations: BTreeMap<String, u64>,
    /// Kept, so that the next picture does not start the graphics driver again.
    studio: picture::Studio,
}

impl Session {
    fn new(client: LiveClient) -> Self {
        Self {
            client,
            generations: BTreeMap::new(),
            studio: picture::Studio::default(),
        }
    }

    fn call(&mut self, request: LiveRequest) -> Result<LiveAnswer, LiveClientError> {
        // Whose generation the answer tells, `None` if it can be any module's.
        let changed = match &request {
            LiveRequest::Put { name, dry_run, .. } => (!dry_run).then(|| Some(name.clone())),
            LiveRequest::Undo { name } => Some(name.clone()),
            LiveRequest::Remove { name } => Some(Some(name.clone())),
            _ => None,
        };
        let result = self.client.call(request, ANSWER_WAIT);
        let gone = match &result {
            Ok(LiveAnswer::Module(module)) if changed.is_some() => {
                self.generations
                    .insert(module.name.clone(), module.generation);
                false
            }
            // Undone to before its first version, or removed, here or by the person.
            Ok(LiveAnswer::Text { .. }) => true,
            Err(LiveClientError::Refused(error)) => error.code == LiveErrorCode::NotFound,
            _ => false,
        };
        if let Some(name) = changed.filter(|_| gone) {
            match name {
                Some(name) => {
                    self.generations
                        .remove(&live_plugin_name(&name).unwrap_or(name));
                }
                None => self.generations.clear(),
            }
        }
        result
    }

    /// Puts a file. A person who puts a file wants it on screen, so without an explicit
    /// base this builds on whatever runs. If somebody changed the module since this session
    /// last did, it refuses once and the next try goes through. What they wrote in the window
    /// has to be read first, with `source`.
    fn put_file(&mut self, put: &PutFile) -> Result<LiveAnswer, LiveClientError> {
        let source = put.read().map_err(LiveClientError::Invalid)?;
        let known = self.generations.get(&put.name).copied();
        let base = match put.base.or(known) {
            Some(base) => Some(base),
            None => match self.call(LiveRequest::Status)? {
                LiveAnswer::Status(status) => status
                    .modules
                    .iter()
                    .find(|m| m.name == put.name)
                    .map(|m| m.generation),
                _ => None,
            },
        };
        let mut result = self.call(LiveRequest::Put {
            name: put.name.clone(),
            source,
            base,
            place: put.place.clone(),
            reset: put.reset,
            dry_run: put.dry_run,
            note: put.note.clone(),
        });
        if let Err(LiveClientError::Refused(error)) = &result
            && error.code == LiveErrorCode::Stale
        {
            match error.current {
                Some(current) => self.generations.insert(put.name.clone(), current),
                None => self.generations.remove(&put.name),
            };
        }
        // The editor's own words are about a `base`, which this person never gave.
        if let Err(LiveClientError::Refused(error)) = &mut result
            && error.code == LiveErrorCode::NotFound
            && put.base.is_none()
        {
            error.message = format!(
                "`{}` was undone, removed or not allowed in the window. Send it again to start it anew.",
                put.name.strip_prefix("live_").unwrap_or(&put.name)
            );
        }
        result
    }
}

/// `put FILE` with its options.
#[derive(Debug, Clone, PartialEq)]
struct PutFile {
    /// `-` reads standard input.
    path: PathBuf,
    /// With the live prefix.
    name: String,
    place: Option<LivePlace>,
    base: Option<u64>,
    reset: bool,
    dry_run: bool,
    note: String,
}

impl PutFile {
    fn read(&self) -> Result<String, String> {
        let shown = self.path.display();
        let fail = |e: std::io::Error| format!("{shown}: {e}");
        let mut text = String::new();
        // One byte over the limit is enough to know, whatever the file is.
        let limit = MAX_LIVE_SOURCE_BYTES as u64 + 1;
        if self.path == Path::new("-") {
            std::io::stdin().take(limit).read_to_string(&mut text)
        } else {
            std::fs::File::open(&self.path)
                .map_err(fail)?
                .take(limit)
                .read_to_string(&mut text)
        }
        .map_err(fail)?;
        if text.len() > MAX_LIVE_SOURCE_BYTES {
            return Err(format!(
                "{shown} is larger than the limit of {} KiB",
                MAX_LIVE_SOURCE_BYTES / 1024
            ));
        }
        Ok(text)
    }
}

/// `style` with what follows it: `editor.caret:insert shape=bar`, `$accent #ff8800` or a
/// setting and its value. `null` takes any of them back, and one property as in `radius=null`.
/// Names are checked here, so that nobody is asked about a typing mistake.
fn style_request(target: &str, rest: &[&str]) -> Result<LiveRequest, String> {
    let mut sheet = StyleSheet::default();
    let mut settings = BTreeMap::new();
    let (part, state) = target.split_once(':').unwrap_or((target, ""));
    let taken_back = matches!(rest, ["null"]);
    if let Some(name) = target.strip_prefix('$') {
        let [value] = rest else {
            return Err(format!("`{target}` takes one colour, such as #ff8800"));
        };
        let value = if taken_back { "" } else { value };
        sheet.tokens.insert(name.to_owned(), value.to_owned());
    } else if Part::from_id(part).is_some()
        || (setting_descriptor(target).is_none() && (target.contains(':') || rest[0].contains('=')))
    {
        let mut props = Vec::new();
        for word in rest.iter().filter(|_| !taken_back) {
            let (name, value) = word
                .split_once('=')
                .ok_or_else(|| format!("write `{word}` as PROPERTY=VALUE, such as radius=6"))?;
            props.push((name, value.to_owned()));
        }
        sheet.rules.push(rule_from(part, state, props)?);
    } else if let Err(why) = check_look_setting(target) {
        return Err(match setting_descriptor(target) {
            Some(_) => why,
            None => format!("{}. {why}", no_such_part(target)),
        });
    } else {
        let text = rest.join(" ");
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        settings.insert(target.to_owned(), value);
    }
    sheet.validate_patch().map_err(|e| e.to_string())?;
    Ok(LiveRequest::Style { settings, sheet })
}

/// `right`, `replace:status_line` and so on.
fn parse_place(text: &str) -> Result<LivePlace, String> {
    Ok(match text {
        "surfaces" => LivePlace::Surfaces,
        "left" => LivePlace::Left,
        "right" => LivePlace::Right,
        "top" => LivePlace::Top,
        "bottom" => LivePlace::Bottom,
        "floating" => LivePlace::Floating,
        _ => match text.strip_prefix("replace:") {
            Some(surface) => {
                let known = [
                    zeile_protocol::REPLACEABLE_SURFACES,
                    zeile_protocol::POPUP_SURFACES,
                ]
                .concat();
                if !known.contains(&surface) {
                    return Err(format!(
                        "`{surface}` cannot be replaced. Choose one of: {}",
                        known.join(", ")
                    ));
                }
                LivePlace::Replace(surface.to_owned())
            }
            None => {
                return Err(format!(
                    "unknown place `{text}`. Use left, right, top, bottom, floating, surfaces \
                     or replace:SURFACE"
                ));
            }
        },
    })
}

fn place_name(place: &LivePlace) -> String {
    match place {
        LivePlace::Surfaces => "surfaces".into(),
        LivePlace::Left => "left".into(),
        LivePlace::Right => "right".into(),
        LivePlace::Top => "top".into(),
        LivePlace::Bottom => "bottom".into(),
        LivePlace::Floating => "floating".into(),
        LivePlace::Replace(surface) => format!("replace:{surface}"),
    }
}

/// The options of `zeile live` and of the commands at its prompt.
#[derive(Debug, Default, PartialEq)]
struct Options {
    words: Vec<String>,
    instance: Option<u32>,
    json: bool,
    at: Option<String>,
    name: Option<String>,
    module: Option<String>,
    note: String,
    base: Option<u64>,
    reset: bool,
    dry_run: bool,
    watch: bool,
    image: Option<PathBuf>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut o = Self::default();
        // Only as the first word: later it can be an expression.
        if args.first().is_some_and(|arg| arg == "-h") {
            o.words.push("help".into());
            return Ok(o);
        }
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            // A single dash starts an expression such as `-1`.
            let Some(flag) = arg.strip_prefix("--") else {
                o.words.push(arg.clone());
                continue;
            };
            let (flag, inline) = match flag.split_once('=') {
                Some((flag, value)) => (flag, Some(value.to_owned())),
                None => (flag, None),
            };
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| args.next().cloned())
                    .ok_or_else(|| format!("--{flag} needs a value"))
            };
            let number = |text: String| {
                text.parse::<u64>()
                    .map_err(|_| format!("--{flag} needs a number, got `{text}`"))
            };
            match flag {
                "" => {
                    o.words.extend(args.cloned());
                    break;
                }
                "help" => {
                    o.words = vec!["help".into()];
                    return Ok(o);
                }
                "json" => o.json = true,
                "reset" => o.reset = true,
                "dry-run" => o.dry_run = true,
                "watch" => o.watch = true,
                "at" => o.at = Some(value()?),
                "name" => o.name = Some(value()?),
                "module" => o.module = Some(value()?),
                "note" => o.note = value()?,
                "image" => o.image = Some(value()?.into()),
                "base" => o.base = Some(number(value()?)?),
                "instance" => {
                    let pid = number(value()?)?;
                    o.instance = Some(u32::try_from(pid).map_err(|e| e.to_string())?);
                }
                _ => return Err(format!("unknown option `--{flag}`")),
            }
        }
        Ok(o)
    }
}

/// What a command line asks for.
#[derive(Debug, PartialEq)]
enum Ask {
    Request(LiveRequest),
    Put(PutFile),
    /// Look at a module and save a picture of it.
    Picture {
        name: String,
        file: PathBuf,
    },
}

impl Ask {
    /// Reads a command with its options, for the shell and the prompt alike.
    fn parse(o: &Options) -> Result<Self, String> {
        let words: Vec<&str> = o.words.iter().map(String::as_str).collect();
        let module = |name: &str| {
            live_plugin_name(name).ok_or_else(|| {
                format!("`{name}` is not a module name. Use lowercase letters, digits and `_`")
            })
        };
        let named = |name: Option<&&str>| name.map(|n| module(n)).transpose();
        let request = match words.as_slice() {
            ["eval", rest @ ..] if !rest.is_empty() => LiveRequest::Eval {
                expression: rest.join(" "),
                module: o.module.as_deref().map(module).transpose()?,
            },
            ["put", file] => {
                let path = PathBuf::from(file);
                let name = match &o.name {
                    Some(name) => module(name)?,
                    None => module(&module_name_of(&path)).map_err(|_| {
                        format!("`{file}` does not make a module name. Add --name NAME")
                    })?,
                };
                return Ok(Self::Put(PutFile {
                    path,
                    name,
                    place: o.at.as_deref().map(parse_place).transpose()?,
                    base: o.base,
                    reset: o.reset,
                    dry_run: o.dry_run,
                    note: o.note.clone(),
                }));
            }
            ["look", name] if o.image.is_some() => {
                let file = o.image.clone().unwrap_or_default();
                if !file
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                {
                    return Err("--image needs a file name that ends in .png".into());
                }
                let name = module(name)?;
                return Ok(Self::Picture { name, file });
            }
            _ if o.image.is_some() => return Err("--image belongs to `look NAME`".into()),
            ["look"] | ["look", _] => LiveRequest::Look {
                name: named(words.get(1))?,
            },
            ["send", name, action, rest @ ..] if rest.len() <= 2 => LiveRequest::Send {
                name: module(name)?,
                action: action_from(action, rest)?,
            },
            ["undo"] | ["undo", _] => LiveRequest::Undo {
                name: named(words.get(1))?,
            },
            ["remove", name] => LiveRequest::Remove {
                name: module(name)?,
            },
            ["style", setting, rest @ ..] if !rest.is_empty() => style_request(setting, rest)?,
            // A sequence such as `g k` needs no quotes.
            ["bind", keys @ .., command] if !keys.is_empty() => LiveRequest::Bind {
                keys: BTreeMap::from([(
                    keys.join(" "),
                    (*command != "null").then(|| (*command).to_owned()),
                )]),
            },
            ["api", rest @ ..] => LiveRequest::Api {
                query: rest.join(" "),
            },
            // Not checked as a module name: it can also name a built-in tool.
            ["source", name] => LiveRequest::Source {
                name: (*name).to_owned(),
            },
            ["status"] => LiveRequest::Status,
            [] => return Err("say what to do".into()),
            [command, ..] => return Err(usage_of(command)),
        };
        Ok(Self::Request(request))
    }

    fn run(self, session: &mut Session) -> Result<LiveAnswer, LiveClientError> {
        match self {
            Self::Request(request) => session.call(request),
            Self::Put(put) => session.put_file(&put),
            Self::Picture { name, file } => {
                let mut answer = session.call(LiveRequest::Picture { name })?;
                if let LiveAnswer::Module(module) = &mut answer {
                    save_picture(&mut session.studio, module, &file)
                        .map_err(LiveClientError::Invalid)?;
                }
                Ok(answer)
            }
        }
    }
}

/// Draws `module` into `file` and notes that in place of what it was drawn from.
fn save_picture(
    studio: &mut picture::Studio,
    module: &mut LiveModule,
    file: &Path,
) -> Result<(), String> {
    let drawn = studio
        .draw(module)
        .map_err(|why| format!("There is no picture: {why}"))?;
    std::fs::write(file, &drawn.png).map_err(|e| format!("{}: {e}", file.display()))?;
    let caption = module.picture.take().map(|p| picture::caption(&drawn, &p));
    module.diagnostics.push(LiveDiagnostic {
        severity: "note".into(),
        message: format!(
            "Saved the picture to {}, {} × {} pixels. {}",
            file.display(),
            drawn.width,
            drawn.height,
            caption.unwrap_or_default()
        ),
        ..LiveDiagnostic::default()
    });
    Ok(())
}

/// What is wrong with a command that did not fit: its line of the help, if it has one.
fn usage_of(command: &str) -> String {
    let line = HELP.lines().find_map(|line| {
        let line = line.strip_prefix("  ")?;
        (line.split(' ').next() == Some(command)).then(|| line.split("  ").next())?
    });
    match line {
        Some(line) => format!("usage: {line}"),
        None => format!("unknown command `{command}`"),
    }
}

/// `INT`, `TEXT` or both after the action.
fn action_from(name: &str, rest: &[&str]) -> Result<Action, String> {
    let mut action = Action::new(name);
    match rest {
        [] => {}
        [one] => match one.parse() {
            Ok(number) => action.int_arg = number,
            Err(_) => action.text_arg = (*one).to_owned(),
        },
        [number, text, ..] => {
            action.int_arg = number
                .parse()
                .map_err(|_| format!("the first argument must be a number, got `{number}`"))?;
            action.text_arg = (*text).to_owned();
        }
    }
    Ok(action)
}

/// `my-Timer.mr` becomes `my_timer`.
fn module_name_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| {
            stem.to_string_lossy()
                .to_lowercase()
                .replace(['-', ' ', '.'], "_")
        })
        .unwrap_or_default()
}

/// Colors for a terminal, or none.
#[derive(Debug, Clone, Copy, Default)]
struct Paint(bool);

impl Paint {
    fn wrap(self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn dim(self, text: &str) -> String {
        self.wrap("2", text)
    }

    fn bold(self, text: &str) -> String {
        self.wrap("1", text)
    }

    fn red(self, text: &str) -> String {
        self.wrap("31", text)
    }
}

/// Text from the editor can contain text from any file, so control characters must not
/// reach the terminal.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Cuts long text at a character boundary and says so.
fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(max);
    format!("{}\n… {} more bytes", &text[..end], text.len() - end)
}

fn indent(text: &str) -> String {
    text.lines().fold(String::new(), |mut out, line| {
        let _ = writeln!(out, "  {line}");
        out
    })
}

/// An answer as text for a person or an agent. Ends without a line break.
fn answer_text(answer: &LiveAnswer, paint: Paint) -> String {
    let text = match answer {
        LiveAnswer::Welcome { zeile, .. } => format!("connected to Zeile {zeile}"),
        LiveAnswer::Status(status) => status_text(status, paint),
        LiveAnswer::Module(module) => module_text(module, paint),
        LiveAnswer::Text { text } => plain(text),
    };
    text.trim_end().to_owned()
}

fn scope_text(scope: LiveScope) -> &'static str {
    match scope {
        LiveScope::Interface => "build UI, read files, change the look",
        LiveScope::Edit => "build UI, read files, change the look, edit text on a press",
    }
}

fn status_text(status: &LiveStatus, paint: Paint) -> String {
    let mut out = format!("scope: {}\n", scope_text(status.scope));
    if status.paused {
        out.push_str("paused by the person: changes are refused until they resume\n");
    }
    if status.modules.is_empty() {
        out.push_str("no live modules\n");
    }
    for m in &status.modules {
        let _ = writeln!(
            out,
            "{} · generation {} · {} · {}",
            paint.bold(&plain(&m.name)),
            m.generation,
            place_name(&m.place),
            health_text(&m.health)
        );
    }
    for k in &status.kept {
        let _ = writeln!(
            out,
            "{} · generation {} · the person kept it as a plugin; you can change it",
            paint.bold(&plain(&k.name)),
            k.generation
        );
    }
    for (id, value) in &status.style {
        let _ = writeln!(out, "style {} = {value}", plain(id));
    }
    for line in sheet_words(&status.sheet) {
        let _ = writeln!(out, "style {}", plain(&line));
    }
    for (key, command) in &status.keys {
        let _ = writeln!(out, "key {} = {}", plain(key), plain(command));
    }
    for (key, command) in &status.keys_waiting {
        let _ = writeln!(
            out,
            "key {} = {} · waits until the person allows it",
            plain(key),
            plain(command)
        );
    }
    out
}

fn health_text(health: &LiveHealth) -> String {
    match health {
        LiveHealth::Running => "running".into(),
        LiveHealth::Checked => "checked, not shown".into(),
        LiveHealth::NeedsApproval {
            permissions,
            previous,
        } => {
            let mut text = format!(
                "waits until the person allows: {}",
                plain(&permissions.join(", "))
            );
            if let Some(previous) = previous {
                let _ = write!(text, ". Generation {previous} keeps running");
            }
            text
        }
        LiveHealth::RolledBack { reason, restored } => {
            let now = match restored {
                Some(generation) => format!("back to generation {generation}"),
                None => "taken down".into(),
            };
            format!("kept failing, {now}: {}", plain(reason))
        }
    }
}

fn module_text(m: &LiveModule, paint: Paint) -> String {
    let mut out = String::new();
    // A press that was only a test. What did not happen comes before what would have.
    let tested = !m.effects.is_empty();
    let mut diagnostics = &m.diagnostics[..];
    if tested && let [told, rest @ ..] = diagnostics {
        let _ = writeln!(out, "{}", paint.bold(&plain(&told.message)));
        diagnostics = rest;
    }
    let after = if tested { " after a real press" } else { "" };
    let _ = writeln!(
        out,
        "{} · generation {} · {} · {}",
        paint.bold(&plain(&m.name)),
        m.generation,
        place_name(&m.place),
        health_text(&m.health)
    );
    out.push_str(&diagnostics_text(diagnostics, paint));
    if !m.view.is_empty() {
        out.push_str(&paint.dim(&format!("view{after}\n")));
        out.push_str(&indent(&plain(&shorten(&m.view, 16 * 1024))));
    }
    if !m.layout.is_empty() {
        out.push_str(&paint.dim("on screen (x, y, width × height)\n"));
        for r in m.layout.iter().take(60) {
            let _ = writeln!(
                out,
                "  {} {:.0}, {:.0}, {:.0} × {:.0}{}",
                plain(&r.node),
                r.x,
                r.y,
                r.w,
                r.h,
                if r.clipped { " (cut off)" } else { "" }
            );
        }
    }
    if !m.state.is_empty() {
        out.push_str(&paint.dim(&format!("state{after}\n")));
        out.push_str(&indent(&plain(&shorten(&m.state, 4 * 1024))));
    }
    if !m.effects.is_empty() {
        out.push_str(&paint.dim("a real press would also\n"));
        for effect in &m.effects {
            let _ = writeln!(out, "  {}", plain(effect));
        }
    }
    let ms = |us: u64| us as f64 / 1000.0;
    let t = &m.timing;
    if t.compile_us + t.swap_us + t.view_us > 0 {
        let _ = writeln!(
            out,
            "{}",
            paint.dim(&format!(
                "compiled in {:.1} ms, swapped in {:.2} ms, drawn in {:.2} ms with {} fuel",
                ms(t.compile_us),
                ms(t.swap_us),
                ms(t.view_us),
                t.fuel
            ))
        );
    }
    out
}

fn diagnostics_text(diagnostics: &[LiveDiagnostic], paint: Paint) -> String {
    let mut out = String::new();
    for d in diagnostics {
        let label = match d.severity.as_str() {
            "error" | "test_failed" => paint.red(&d.severity.replace('_', " ")),
            other => plain(&other.replace('_', " ")),
        };
        let at = if d.line > 0 {
            format!(" {}:{}", d.line, d.column)
        } else {
            String::new()
        };
        let _ = writeln!(out, "{label}{at}: {}", plain(d.message.trim_end()));
    }
    out
}

/// A refusal as text, with everything needed to fix it.
fn error_text(error: &LiveError, paint: Paint) -> String {
    let mut out = format!("{}\n", plain(&error.message));
    if let Some(current) = error.current {
        let _ = writeln!(out, "generation {current} runs now");
    }
    out.push_str(&diagnostics_text(&error.diagnostics, paint));
    out.trim_end().to_owned()
}

fn client_error_text(error: &LiveClientError, paint: Paint) -> String {
    match error {
        LiveClientError::Refused(error) => error_text(error, paint),
        other => other.to_string(),
    }
}

fn error_json(error: &LiveClientError) -> Value {
    match error {
        LiveClientError::Refused(error) => {
            serde_json::to_value(LiveOutcome::Error((**error).clone())).unwrap_or_default()
        }
        other => {
            let code = match other {
                LiveClientError::NoEditor(_) => "no_editor",
                LiveClientError::Closed => "closed",
                LiveClientError::TimedOut => "timed_out",
                LiveClientError::Refused(_) | LiveClientError::Invalid(_) => "invalid",
            };
            json!({ "error": { "code": code, "message": other.to_string() } })
        }
    }
}

fn exit_code(error: &LiveClientError) -> i32 {
    match error {
        LiveClientError::NoEditor(_) | LiveClientError::Closed => NO_SESSION,
        LiveClientError::TimedOut | LiveClientError::Refused(_) | LiveClientError::Invalid(_) => {
            FAILED
        }
    }
}

/// Runs `zeile live ...` or `zeile mcp ...`.
pub(super) fn run(args: &[String]) -> i32 {
    let env = LiveEnv::from_system();
    let (command, rest) = args.split_first().map_or(("live", args), |(c, r)| (c, r));
    if command == "mcp" {
        let message = match Options::parse(rest) {
            Ok(o) if o.words.is_empty() => {
                mcp::serve(std::io::stdin(), std::io::stdout(), env, o.instance);
                return OK;
            }
            Ok(o) if o.words == ["help"] => {
                print!("{MCP_HELP}");
                return OK;
            }
            Ok(_) => "`zeile mcp` takes only --instance PID".to_owned(),
            Err(e) => e,
        };
        eprint!("zeile: {message}\n\n{MCP_HELP}");
        return USAGE;
    }
    live(&env, rest, &mut std::io::stdout(), &mut std::io::stderr())
}

fn usage(err: &mut dyn Write, message: &str) -> i32 {
    let _ = writeln!(err, "zeile: {message}\n\n{HELP}");
    USAGE
}

/// `zeile live` with its arguments. The prompt needs the real terminal, everything else
/// writes to `out` and `err`.
fn live(env: &LiveEnv, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(e) => return usage(err, &e),
    };
    match options.words.first().map(String::as_str) {
        Some("help") => {
            let _ = write!(out, "{HELP}");
            return OK;
        }
        Some("list") => return list(env, options.json, out, err),
        _ => {}
    }
    // Check the command first: a typing mistake should not bother the person.
    let ask = match options.words.is_empty() {
        true => None,
        false => match Ask::parse(&options) {
            Ok(ask) => Some(ask),
            Err(e) => return usage(err, &e),
        },
    };
    if options.watch && !matches!(ask, Some(Ask::Put(_))) {
        return usage(err, "--watch belongs to `put`");
    }
    let fail = |error: &LiveClientError, code, out: &mut dyn Write, err: &mut dyn Write| {
        if options.json {
            let _ = writeln!(out, "{}", error_json(error));
        } else {
            let _ = writeln!(err, "zeile: {}", client_error_text(error, Paint(false)));
        }
        code
    };
    // Reading the manual needs no window, and nobody's permission.
    if let Some(Ask::Request(LiveRequest::Api { query })) = &ask {
        let text = guide::api(query);
        let _ = if options.json {
            writeln!(out, "{}", json!({ "ok": LiveAnswer::Text { text } }))
        } else {
            writeln!(out, "{text}")
        };
        return OK;
    }
    let (session, welcome) = match open(env, options.instance, err) {
        Ok(opened) => opened,
        Err(e) => return fail(&e, NO_SESSION, out, err),
    };
    let Some(ask) = ask else {
        return prompt::run(session, &welcome);
    };
    let mut session = session;
    if options.watch
        && let Ask::Put(put) = ask
    {
        return watch(&mut session, &put, options.json, out);
    }
    match ask.run(&mut session) {
        Ok(answer) => {
            let _ = if options.json {
                writeln!(out, "{}", json!({ "ok": answer }))
            } else {
                writeln!(out, "{}", answer_text(&answer, Paint(false)))
            };
            OK
        }
        Err(e) => fail(&e, exit_code(&e), out, err),
    }
}

/// Opens a session, telling the person where to allow it.
fn open(
    env: &LiveEnv,
    instance: Option<u32>,
    err: &mut dyn Write,
) -> Result<(Session, Welcome), LiveClientError> {
    let mut knock = Knock::new(env, instance, "Terminal")?;
    let mut answer = knock.wait(FIRST_WAIT);
    if matches!(answer, Err(LiveClientError::TimedOut)) {
        if let Some(code) = &knock.code {
            let _ = writeln!(
                err,
                "Zeile asks for your permission. Allow the request with the code {code} there."
            );
        }
        answer = knock.wait(CONSENT_WAIT);
    }
    let welcome = answer?;
    Ok((Session::new(knock.client), welcome))
}

fn list(env: &LiveEnv, as_json: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let running = env.instances();
    if as_json {
        let _ = writeln!(out, "{}", json!({ "instances": running }));
    } else if running.is_empty() {
        let _ = writeln!(err, "zeile: no running Zeile accepts live sessions");
    } else {
        let _ = write!(out, "{}", instance_lines(&running));
    }
    if running.is_empty() { NO_SESSION } else { OK }
}

/// Puts the file now and after every save, until the editor goes away.
fn watch(session: &mut Session, put: &PutFile, as_json: bool, out: &mut dyn Write) -> i32 {
    let mut saves = Saves::new(&put.path);
    loop {
        let result = session.put_file(put);
        let _ = match (&result, as_json) {
            (Ok(answer), true) => writeln!(out, "{}", json!({ "ok": answer })),
            (Err(e), true) => writeln!(out, "{}", error_json(e)),
            (Ok(answer), false) => writeln!(out, "{}", put_line(answer)),
            (Err(e), false) => writeln!(out, "{}", client_error_text(e, Paint(false))),
        };
        let _ = out.flush();
        if let Err(e) = result
            && exit_code(&e) == NO_SESSION
        {
            return NO_SESSION;
        }
        while !saves.changed() {
            std::thread::sleep(Saves::PAUSE);
        }
    }
}

/// One line about a put, for a terminal that shows many.
fn put_line(answer: &LiveAnswer) -> String {
    let LiveAnswer::Module(m) = answer else {
        return answer_text(answer, Paint(false));
    };
    let mut line = format!(
        "{} · generation {} · {} · {:.1} ms",
        plain(&m.name),
        m.generation,
        health_text(&m.health),
        (m.timing.compile_us + m.timing.swap_us) as f64 / 1000.0
    );
    let notes = diagnostics_text(&m.diagnostics, Paint(false));
    if !notes.is_empty() {
        let _ = write!(line, "\n{}", notes.trim_end());
    }
    line
}

/// Notices when a file was saved, by asking for its time and size. Editors replace files,
/// which file watchers lose track of.
struct Saves {
    path: PathBuf,
    /// What the last report was about.
    reported: Stamp,
    /// What the last look saw.
    seen: Stamp,
}

type Stamp = Option<(std::time::SystemTime, u64)>;

impl Saves {
    const PAUSE: Duration = Duration::from_millis(50);

    fn new(path: &Path) -> Self {
        let now = Self::stamp(path);
        Self {
            path: path.to_path_buf(),
            reported: now,
            seen: now,
        }
    }

    fn stamp(path: &Path) -> Stamp {
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Whether the file changed and then held still for one look, so a half-written file
    /// is not sent.
    fn changed(&mut self) -> bool {
        let now = Self::stamp(&self.path);
        let settled = now.is_some() && now == self.seen && now != self.reported;
        self.seen = now;
        if settled {
            self.reported = now;
        }
        settled
    }
}
