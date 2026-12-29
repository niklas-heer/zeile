//! The interactive prompt of `zeile live`.
//!
//! A line is a Morrow expression, a line that starts with `:` is a command. Watched files
//! are put again on every save while the person goes on typing here.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::MemHistory;
use rustyline::validate::{
    MatchingBracketValidator, ValidationContext, ValidationResult, Validator,
};
use rustyline::{Config, Context, Editor, ExternalPrinter, Helper};
use zeile_protocol::live::{LiveRequest, live_plugin_name};
use zeile_services::live::LiveClientError;

use super::{
    Ask, FAILED, NO_SESSION, OK, Options, Paint, PutFile, Saves, Session, Welcome, answer_text,
    client_error_text, exit_code, plain, put_line, scope_text,
};

const HELP: &str = "\
Type a Morrow expression to evaluate it in the editor, for example
  editor.buffer_path()
Commands:
  :put FILE.mr [--at PLACE] [--note TEXT] [--reset]   show or update a module
  :watch FILE.mr [--at PLACE]    put it now and on every save
  :unwatch [FILE.mr]             stop watching
  :in [NAME]                     evaluate inside a module, where `state` is its state
  :look [NAME] [--image FILE.png]   what a module, or the window, shows now, and a picture
                                 of the module
  :send NAME ACTION [INT] [TEXT] press a control of a module
  :undo [NAME]                   go back one change
  :remove NAME                   take a module away
  :style SETTING VALUE           change a setting for this session, `null` restores it
  :style PART[:STATE] PROPERTY=VALUE...   restyle a part, such as
                                 :style editor.caret:insert shape=bar width=3;
                                 `width=null` takes one property back, `null` alone all
  :style $NAME COLOUR            change a colour everywhere, such as :style $accent #ff8800
  :bind KEY COMMAND              give a key another meaning, `null` gives it back
  :api [WORDS]                   search the plugin interface; without words, the guide
  :api style [WORD]              parts, states and properties that :style knows
  :api bind [WORD]               commands that a key can run and a plugin can change
  :source NAME                   source of a live module or a built-in tool
  :status                        modules, scope and overrides
  :quit                          leave (or Ctrl+D)
PLACE is left, right, top, bottom, floating, surfaces or replace:SURFACE.";

const COMMANDS: [&str; 15] = [
    "api", "bind", "help", "in", "look", "put", "quit", "remove", "send", "source", "status",
    "style", "undo", "unwatch", "watch",
];

/// Prints from any thread without breaking the line being typed.
pub(super) type Printer = Arc<Mutex<dyn FnMut(String) + Send>>;

/// Opens the prompt on the terminal, or reads commands from a pipe.
pub(super) fn run(session: Session, welcome: &Welcome) -> i32 {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        let printer: Printer = Arc::new(Mutex::new(|text: String| println!("{text}")));
        return Prompt::new(session, printer, Paint(false)).read_all(std::io::stdin().lock());
    }
    let paint = Paint(std::env::var_os("NO_COLOR").is_none());
    let config = Config::builder().auto_add_history(true).build();
    let editor = Editor::<Assist, MemHistory>::with_history(config, MemHistory::new());
    let (mut editor, mut external) = match editor.and_then(|mut editor| {
        let printer = editor.create_external_printer()?;
        Ok((editor, printer))
    }) {
        Ok(ready) => ready,
        Err(e) => {
            eprintln!("zeile: this terminal does not work for a prompt ({e})");
            return FAILED;
        }
    };
    editor.set_helper(Some(Assist {
        files: FilenameCompleter::new(),
        brackets: MatchingBracketValidator::new(),
        paint,
    }));
    let printer: Printer = Arc::new(Mutex::new(move |text: String| {
        let _ = external.print(format!("{text}\n"));
    }));
    println!(
        "{} You may {}. {}",
        paint.bold(&format!("Connected to Zeile {}.", plain(&welcome.zeile))),
        scope_text(welcome.scope),
        paint.dim("Type :help to see what works here.")
    );
    let mut prompt = Prompt::new(session, printer, paint);
    loop {
        let module = prompt.module.as_deref().unwrap_or("zeile");
        match editor.readline(&format!("{module}> ")) {
            Ok(line) => {
                if let Some(code) = prompt.line(&line) {
                    return code;
                }
            }
            // Ctrl+C drops the line, as in a shell.
            Err(ReadlineError::Interrupted) => {}
            Err(_) => return OK,
        }
    }
}

/// The state behind the prompt, without the terminal.
pub(super) struct Prompt {
    session: Arc<Mutex<Session>>,
    /// The module that expressions are evaluated in.
    module: Option<String>,
    /// Watched files, with a flag that ends each watch.
    watched: BTreeMap<PathBuf, Arc<AtomicBool>>,
    printer: Printer,
    paint: Paint,
    /// The last line did not work.
    failed: bool,
}

impl Prompt {
    pub(super) fn new(session: Session, printer: Printer, paint: Paint) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            module: None,
            watched: BTreeMap::new(),
            printer,
            paint,
            failed: false,
        }
    }

    /// Runs lines from a pipe. Stops at the first one that fails, as a script should.
    pub(super) fn read_all(mut self, input: impl BufRead) -> i32 {
        for line in input.lines().map_while(Result::ok) {
            match self.line(&line) {
                Some(code) => return code,
                None if self.failed => return FAILED,
                None => {}
            }
        }
        OK
    }

    /// Runs one line. A number ends the prompt with that exit code.
    pub(super) fn line(&mut self, line: &str) -> Option<i32> {
        self.failed = false;
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let Some(command) = line.strip_prefix(':') else {
            return self.ask(Ask::Request(LiveRequest::Eval {
                expression: line.to_owned(),
                module: self.module.clone(),
            }));
        };
        match self.command(command) {
            Ok(ended) => ended,
            Err(e) => {
                self.failed = true;
                let hint = self.paint.dim("(:help lists the commands)");
                self.print(format!("{} {hint}", self.paint.red(&e)));
                None
            }
        }
    }

    fn command(&mut self, command: &str) -> Result<Option<i32>, String> {
        let mut o = Options::parse(&split_words(command)?)?;
        let words: Vec<&str> = o.words.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["q" | "quit" | "exit"] => return Ok(Some(OK)),
            [] | ["h" | "help" | "?"] => self.print(HELP.to_owned()),
            ["in"] => self.module = None,
            ["in", name] => {
                self.module = Some(
                    live_plugin_name(name)
                        .ok_or_else(|| format!("`{name}` is not a module name"))?,
                );
            }
            ["unwatch"] => {
                for stop in std::mem::take(&mut self.watched).into_values() {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            ["unwatch", file] => {
                let stop = self.watched.remove(Path::new(file));
                stop.ok_or_else(|| format!("{file} is not being watched"))?
                    .store(true, Ordering::Relaxed);
            }
            ["watch", _] => {
                o.words[0] = "put".into();
                if let Ask::Put(put) = Ask::parse(&o)? {
                    return Ok(self.watch(put));
                }
            }
            _ => return Ok(self.ask(Ask::parse(&o)?)),
        }
        Ok(None)
    }

    fn ask(&mut self, ask: Ask) -> Option<i32> {
        let result = ask.run(&mut lock(&self.session));
        self.show(result.map(|answer| answer_text(&answer, self.paint)))
    }

    fn show(&mut self, result: Result<String, LiveClientError>) -> Option<i32> {
        match result {
            Ok(text) => {
                self.print(text);
                None
            }
            Err(e) => {
                self.failed = true;
                self.print(self.paint.red(&client_error_text(&e, Paint(false))));
                (exit_code(&e) == NO_SESSION).then_some(NO_SESSION)
            }
        }
    }

    fn print(&self, text: String) {
        print(&self.printer, text);
    }

    /// Puts the file now and then from a thread after every save.
    fn watch(&mut self, put: PutFile) -> Option<i32> {
        let mut saves = Saves::new(&put.path);
        let first = lock(&self.session).put_file(&put);
        if let Some(code) = self.show(first.map(|answer| put_line(&answer))) {
            return Some(code);
        }
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(old) = self.watched.insert(put.path.clone(), Arc::clone(&stop)) {
            old.store(true, Ordering::Relaxed);
        }
        let (session, printer, paint) = (
            Arc::clone(&self.session),
            Arc::clone(&self.printer),
            self.paint,
        );
        let watching = std::thread::Builder::new()
            .name("live-watch".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Saves::PAUSE);
                    if !saves.changed() || stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    let result = lock(&session).put_file(&put);
                    match result {
                        Ok(answer) => print(&printer, put_line(&answer)),
                        Err(e) => {
                            print(&printer, paint.red(&client_error_text(&e, Paint(false))));
                            if exit_code(&e) == NO_SESSION {
                                return;
                            }
                        }
                    }
                }
            });
        if watching.is_err() {
            self.print("this file cannot be watched".into());
        }
        None
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        for stop in self.watched.values() {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

fn lock(session: &Mutex<Session>) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

fn print(printer: &Printer, text: String) {
    let mut printer = printer.lock().unwrap_or_else(PoisonError::into_inner);
    (*printer)(text);
}

/// Splits a command at spaces. Quotes keep words together, without escapes in them.
fn split_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    words.extend(word);
    Ok(words)
}

/// Completes commands and file names, and waits for closing brackets.
struct Assist {
    files: FilenameCompleter,
    brackets: MatchingBracketValidator,
    paint: Paint,
}

impl Completer for Assist {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let typed = &line[..pos];
        if let Some(start) = typed.strip_prefix(':')
            && !start.contains(' ')
        {
            let found = COMMANDS.iter().filter(|c| c.starts_with(start));
            let pairs = found.map(|c| Pair {
                display: (*c).to_owned(),
                replacement: format!("{c} "),
            });
            return Ok((1, pairs.collect()));
        }
        if typed.starts_with(":put ") || typed.starts_with(":watch ") {
            return self.files.complete(line, pos, ctx);
        }
        Ok((pos, Vec::new()))
    }
}

impl Validator for Assist {
    fn validate(&self, ctx: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        if ctx.input().trim_start().starts_with(':') {
            return Ok(ValidationResult::Valid(None));
        }
        match self.brackets.validate(ctx)? {
            // Brackets inside of text do not have to match. Let the compiler judge.
            ValidationResult::Invalid(_) => Ok(ValidationResult::Valid(None)),
            other => Ok(other),
        }
    }
}

impl Highlighter for Assist {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _default: bool,
    ) -> Cow<'b, str> {
        Cow::Owned(self.paint.wrap("36", prompt))
    }
}

impl Hinter for Assist {
    type Hint = String;
}

impl Helper for Assist {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_like_in_a_shell() {
        assert_eq!(
            split_words(r#"style font "Fira Code" '' a"b c"d"#).unwrap(),
            ["style", "font", "Fira Code", "", "ab cd"]
        );
        assert!(split_words("put \"x").is_err());
    }

    #[test]
    fn the_help_covers_every_command() {
        assert!(HELP.contains(":api bind [WORD]") && HELP.contains(":api style [WORD]"));
        for command in COMMANDS {
            assert!(
                command == "help" || HELP.contains(&format!(":{command}")),
                "{command}"
            );
        }
    }
}
