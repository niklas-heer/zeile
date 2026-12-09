//! An interactive terminal on a pseudo-terminal (`portable-pty`), with a line-oriented
//! ANSI parser, a scrollback buffer, and clickable `file:line:col` detection.
//!
//! The parser keeps text, foreground color, and bold per cell and understands what
//! shells and build tools print: SGR colors (16, 256, and truecolor), carriage return,
//! backspace, tabs, erase-in-line, erase-display, and horizontal cursor moves. Cursor
//! addressing for full-screen programs and the alternate screen are not emulated.
//!
//! Output is untrusted, so every allocation is bounded: cursor moves stop at
//! [`MAX_TERM_COLS`], a line wraps after [`MAX_TERM_LINE_CHARS`] cells, and the whole
//! scrollback keeps at most [`MAX_TERM_RETAINED_CELLS`] cells.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::Waker;

/// Lines kept in the scrollback buffer.
pub const SCROLLBACK_LINES: usize = 500;

/// Widest terminal: the PTY width and every horizontal cursor move stop here.
pub const MAX_TERM_COLS: usize = 1024;

/// Narrowest PTY width a session asks for.
pub const MIN_TERM_COLS: u16 = 20;

/// Tallest PTY a session asks for.
pub const MAX_TERM_ROWS: u16 = 1024;

/// Cells in one line; longer output wraps onto a new line.
pub const MAX_TERM_LINE_CHARS: usize = 4096;

/// Cells kept across the whole scrollback (roughly 3 MiB); the oldest lines go first.
pub const MAX_TERM_RETAINED_CELLS: usize = 256 * 1024;

/// Most recent lines scanned for error links.
pub const ERROR_SCAN_LINES: usize = 200;

/// Most error links reported.
pub const MAX_ERROR_LINKS: usize = 50;

/// A colored or bold run of a [`TerminalLine`], in UTF-8 byte offsets.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct AnsiSpan {
    pub start: usize,
    pub end: usize,
    /// ANSI color name (`"red"`, `"bright_blue"`, ...) so the UI can map it to the theme,
    /// `#rrggbb` for 256-color and truecolor, or `""` for the default color.
    pub fg: String,
    pub bold: bool,
}

/// One line of output with escape sequences removed.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalLine {
    pub text: String,
    /// Non-default runs only, in order.
    pub spans: Vec<AnsiSpan>,
}

/// A `path:line[:col]` location found in recent output.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct TerminalErrorLink {
    /// As printed; relative paths are relative to the terminal's working directory.
    pub path: String,
    /// One-based.
    pub line: usize,
    /// One-based, or 0 when not printed.
    pub col: usize,
    /// The whole output line, trimmed.
    pub text: String,
}

/// Everything the UI needs to draw a terminal.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cwd: String,
    pub shell: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub cols: u16,
    pub rows: u16,
    /// Scrollback, oldest first, at most [`SCROLLBACK_LINES`]. The last entry may be
    /// the unfinished cursor line.
    pub lines: Vec<TerminalLine>,
    pub detected_errors: Vec<TerminalErrorLink>,
    /// Lines finished (by a newline or a wrap) since the session started. Never
    /// capped or reset, so a streaming reader can tell new lines from old ones even
    /// after the scrollback is full or cleared.
    #[serde(default)]
    pub total_lines_emitted: u64,
    /// Absolute line number of `lines[0]`: `lines[i]` is line `first_line_index + i`,
    /// and it is finished when that number is below `total_lines_emitted`.
    #[serde(default)]
    pub first_line_index: u64,
}

// --- ANSI parsing --------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Color {
    #[default]
    Default,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Style {
    fg: Color,
    bold: bool,
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    ch: char,
    style: Style,
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi(String),
    Osc,
    OscEscape,
    /// `ESC (`, `ESC )`, and similar: swallow one more byte.
    Charset,
}

/// A scrollback buffer fed with raw terminal output.
#[derive(Debug)]
pub struct TerminalBuffer {
    /// Finished lines, then the cursor line (always present).
    lines: VecDeque<Vec<Cell>>,
    col: usize,
    style: Style,
    state: State,
    utf8: Vec<u8>,
    max_lines: usize,
    max_cells: usize,
    /// Cells in all lines except the cursor line.
    finished_cells: usize,
    total_lines_emitted: u64,
}

impl Default for TerminalBuffer {
    fn default() -> Self {
        Self::new(SCROLLBACK_LINES)
    }
}

impl TerminalBuffer {
    /// A buffer keeping at most `max_lines` lines and [`MAX_TERM_RETAINED_CELLS`] cells.
    #[must_use]
    pub fn new(max_lines: usize) -> Self {
        Self::with_limits(max_lines, MAX_TERM_RETAINED_CELLS)
    }

    fn with_limits(max_lines: usize, max_cells: usize) -> Self {
        Self {
            lines: VecDeque::from([Vec::new()]),
            col: 0,
            style: Style::default(),
            state: State::Ground,
            utf8: Vec::new(),
            max_lines: max_lines.max(1),
            max_cells: max_cells.max(MAX_TERM_LINE_CHARS),
            finished_cells: 0,
            total_lines_emitted: 0,
        }
    }

    /// Lines finished since the buffer was created; see
    /// [`TerminalSnapshot::total_lines_emitted`].
    #[must_use]
    pub const fn total_lines_emitted(&self) -> u64 {
        self.total_lines_emitted
    }

    /// Absolute line number of the first retained line; see
    /// [`TerminalSnapshot::first_line_index`].
    #[must_use]
    pub fn first_line_index(&self) -> u64 {
        let finished = u64::try_from(self.lines.len().saturating_sub(1)).unwrap_or(u64::MAX);
        self.total_lines_emitted.saturating_sub(finished)
    }

    /// Cells currently held, including the cursor line.
    #[must_use]
    pub fn retained_cells(&self) -> usize {
        self.finished_cells + self.lines.back().map_or(0, Vec::len)
    }

    /// Feeds raw bytes. Escape sequences and UTF-8 characters may span calls.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    /// Drops the scrollback and the cursor line. [`Self::total_lines_emitted`] keeps
    /// counting.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.lines.push_back(Vec::new());
        self.finished_cells = 0;
        self.col = 0;
    }

    /// The buffer as lines; a trailing empty line (the cursor line) is dropped.
    #[must_use]
    pub fn lines(&self) -> Vec<TerminalLine> {
        let mut out: Vec<TerminalLine> = self.lines.iter().map(|l| render(l)).collect();
        if out.last().is_some_and(|l| l.text.is_empty()) {
            out.pop();
        }
        out
    }

    fn byte(&mut self, b: u8) {
        match std::mem::take(&mut self.state) {
            State::Ground => self.ground(b),
            State::Escape => {
                self.state = match b {
                    b'[' => State::Csi(String::new()),
                    b']' => State::Osc,
                    b'(' | b')' | b'*' | b'+' | b'#' | b'%' => State::Charset,
                    _ => State::Ground,
                };
            }
            State::Csi(mut params) => {
                if (0x40..=0x7e).contains(&b) {
                    self.csi(&params, b);
                } else if params.len() < 64 {
                    params.push(char::from(b));
                    self.state = State::Csi(params);
                } else {
                    self.state = State::Csi(params);
                }
            }
            State::Osc => {
                self.state = match b {
                    0x07 => State::Ground,
                    0x1b => State::OscEscape,
                    _ => State::Osc,
                };
            }
            State::OscEscape => {
                self.state = if b == b'\\' {
                    State::Ground
                } else {
                    State::Osc
                };
            }
            State::Charset => {}
        }
    }

    fn ground(&mut self, b: u8) {
        if !self.utf8.is_empty() || b >= 0x80 {
            self.utf8.push(b);
            match std::str::from_utf8(&self.utf8) {
                Ok(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    self.utf8.clear();
                    for c in chars {
                        self.put(c);
                    }
                }
                Err(e) if e.error_len().is_some() || self.utf8.len() >= 4 => {
                    self.utf8.clear();
                    self.put(char::REPLACEMENT_CHARACTER);
                }
                Err(_) => {}
            }
            return;
        }
        match b {
            0x1b => self.state = State::Escape,
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            0x08 => self.col = self.col.saturating_sub(1),
            b'\t' => {
                // Stays below the line cap, so `put` never wraps mid-tab.
                let next = ((self.col / 8 + 1) * 8).min(MAX_TERM_LINE_CHARS);
                while self.col < next {
                    self.put(' ');
                }
            }
            0x20..=0x7e => self.put(char::from(b)),
            _ => {}
        }
    }

    fn current(&mut self) -> &mut Vec<Cell> {
        if self.lines.is_empty() {
            self.lines.push_back(Vec::new());
        }
        let last = self.lines.len() - 1;
        &mut self.lines[last]
    }

    fn put(&mut self, ch: char) {
        if self.col >= MAX_TERM_LINE_CHARS {
            self.newline();
        }
        let (col, style) = (self.col, self.style);
        let line = self.current();
        while line.len() < col {
            line.push(Cell {
                ch: ' ',
                style: Style::default(),
            });
        }
        let cell = Cell { ch, style };
        if col < line.len() {
            line[col] = cell;
        } else {
            line.push(cell);
        }
        self.col += 1;
    }

    fn newline(&mut self) {
        self.finished_cells += self.lines.back().map_or(0, Vec::len);
        self.lines.push_back(Vec::new());
        self.total_lines_emitted += 1;
        self.col = 0;
        while self.lines.len() > 1
            && (self.lines.len() > self.max_lines || self.finished_cells > self.max_cells)
        {
            if let Some(old) = self.lines.pop_front() {
                self.finished_cells -= old.len();
            }
        }
    }

    fn csi(&mut self, params: &str, fin: u8) {
        // Private sequences (`?2004h`, `>c`, ...) carry no text effects we model.
        if params.starts_with(['?', '>', '<', '=']) {
            return;
        }
        let nums: Vec<u32> = params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        let n = || nums.first().copied().unwrap_or(0).max(1) as usize;
        match fin {
            b'm' => self.sgr(&nums),
            b'K' => {
                let col = self.col;
                let mode = nums.first().copied().unwrap_or(0);
                let line = self.current();
                match mode {
                    0 => line.truncate(col),
                    1 => line.iter_mut().take(col + 1).for_each(|c| {
                        *c = Cell {
                            ch: ' ',
                            style: Style::default(),
                        };
                    }),
                    _ => line.clear(),
                }
            }
            b'J' => {
                if matches!(nums.first(), Some(2 | 3)) {
                    self.clear();
                } else if nums.first().copied().unwrap_or(0) == 0 {
                    let col = self.col;
                    self.current().truncate(col);
                }
            }
            b'C' => {
                let target = self.col.saturating_add(n().min(MAX_TERM_COLS));
                self.col = target.min(self.col.max(MAX_TERM_COLS - 1));
            }
            b'D' => self.col = self.col.saturating_sub(n()),
            b'G' => self.col = (n() - 1).min(MAX_TERM_COLS - 1),
            // Cursor home on a cleared screen is common (`clear`): treat `H` without
            // a row as a carriage return.
            b'H' | b'f' if nums.len() <= 1 && nums.first().copied().unwrap_or(0) <= 1 => {
                self.col = 0;
            }
            _ => {}
        }
    }

    fn sgr(&mut self, nums: &[u32]) {
        if nums.is_empty() {
            self.style = Style::default();
            return;
        }
        let mut i = 0;
        while i < nums.len() {
            match nums[i] {
                0 => self.style = Style::default(),
                1 => self.style.bold = true,
                22 => self.style.bold = false,
                39 => self.style.fg = Color::Default,
                // Bounded by the range patterns.
                #[allow(clippy::cast_possible_truncation)]
                n @ 30..=37 => self.style.fg = Color::Ansi((n - 30) as u8),
                #[allow(clippy::cast_possible_truncation)]
                n @ 90..=97 => self.style.fg = Color::Ansi((n - 90 + 8) as u8),
                38 => match nums.get(i + 1) {
                    Some(5) => {
                        if let Some(&c) = nums.get(i + 2) {
                            self.style.fg = Color::Ansi(u8::try_from(c).unwrap_or(7));
                        }
                        i += 2;
                    }
                    Some(2) => {
                        let ch = |k: usize| {
                            nums.get(i + k)
                                .and_then(|v| u8::try_from(*v).ok())
                                .unwrap_or(0)
                        };
                        self.style.fg = Color::Rgb(ch(2), ch(3), ch(4));
                        i += 4;
                    }
                    _ => {}
                },
                48 => match nums.get(i + 1) {
                    Some(5) => i += 2,
                    Some(2) => i += 4,
                    _ => {}
                },
                _ => {}
            }
            i += 1;
        }
    }
}

const ANSI_NAMES: [&str; 16] = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "bright_black",
    "bright_red",
    "bright_green",
    "bright_yellow",
    "bright_blue",
    "bright_magenta",
    "bright_cyan",
    "bright_white",
];

fn color_name(c: Color) -> String {
    match c {
        Color::Default => String::new(),
        Color::Ansi(n) if n < 16 => ANSI_NAMES[usize::from(n)].to_owned(),
        Color::Ansi(n) if n >= 232 => {
            let v = 8 + 10 * (n - 232);
            format!("#{v:02x}{v:02x}{v:02x}")
        }
        Color::Ansi(n) => {
            let i = n - 16;
            let level = |x: u8| if x == 0 { 0 } else { 55 + 40 * x };
            format!(
                "#{:02x}{:02x}{:02x}",
                level(i / 36),
                level((i / 6) % 6),
                level(i % 6)
            )
        }
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

fn render(cells: &[Cell]) -> TerminalLine {
    let mut text = String::new();
    let mut spans: Vec<AnsiSpan> = Vec::new();
    let mut run: Option<(usize, Style)> = None;
    let close = |spans: &mut Vec<AnsiSpan>, run: Option<(usize, Style)>, end: usize| {
        if let Some((start, style)) = run
            && style != Style::default()
            && end > start
        {
            spans.push(AnsiSpan {
                start,
                end,
                fg: color_name(style.fg),
                bold: style.bold,
            });
        }
    };
    for cell in cells {
        if run.is_none_or(|(_, s)| s != cell.style) {
            close(&mut spans, run, text.len());
            run = Some((text.len(), cell.style));
        }
        text.push(cell.ch);
    }
    // Trailing blanks (from padding or erased cells) carry no information.
    let trimmed = text.trim_end_matches(' ').len();
    close(&mut spans, run, trimmed);
    text.truncate(trimmed);
    for s in &mut spans {
        s.end = s.end.min(trimmed);
    }
    spans.retain(|s| s.end > s.start);
    TerminalLine { text, spans }
}

/// `s` with escape sequences removed (carriage returns and backspaces applied).
#[must_use]
pub fn strip_ansi(s: &str) -> String {
    let mut buf = TerminalBuffer::with_limits(usize::MAX, usize::MAX);
    buf.feed(s.as_bytes());
    let lines = buf.lines();
    let mut out: Vec<String> = lines.into_iter().map(|l| l.text).collect();
    if s.ends_with('\n') {
        out.push(String::new());
    }
    out.join("\n")
}

// --- Error links ---------------------------------------------------------------------

static LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[\s(\[<'\x22`=])((?:[A-Za-z]:[\\/])?[\w.@+~\-/\\]*[\w\-]\.[A-Za-z][A-Za-z0-9]{0,9}):(\d{1,7})(?::(\d{1,5}))?",
    )
    .expect("valid regex")
});

/// `path:line[:col]` locations in `lines`, deduplicated, in output order. URLs like
/// `http://host.com:8080` are ignored.
#[must_use]
pub fn detect_error_links(lines: &[TerminalLine]) -> Vec<TerminalErrorLink> {
    let mut out: Vec<TerminalErrorLink> = Vec::new();
    let start = lines.len().saturating_sub(ERROR_SCAN_LINES);
    for line in &lines[start..] {
        for caps in LINK_RE.captures_iter(&line.text) {
            let Some(m) = caps.get(1) else { continue };
            if line.text[..m.start()].ends_with("//") || m.as_str().contains("://") {
                continue;
            }
            let path = m.as_str().trim_start_matches("./").to_owned();
            let num = |i: usize| caps.get(i).and_then(|c| c.as_str().parse().ok());
            let Some(line_no) = num(2).filter(|n: &usize| *n > 0) else {
                continue;
            };
            let col = num(3).unwrap_or(0);
            if out
                .iter()
                .any(|l| l.path == path && l.line == line_no && l.col == col)
            {
                continue;
            }
            out.push(TerminalErrorLink {
                path,
                line: line_no,
                col,
                text: line.text.trim().to_owned(),
            });
        }
    }
    let excess = out.len().saturating_sub(MAX_ERROR_LINKS);
    out.drain(..excess);
    out
}

// --- PTY session ---------------------------------------------------------------------

/// How long [`TerminalSession::kill`] waits after SIGHUP before sending SIGTERM to the
/// process group.
pub const KILL_HUP_GRACE: Duration = Duration::from_millis(50);

/// How long [`TerminalSession::kill`] waits after SIGTERM before sending SIGKILL.
pub const KILL_TERM_GRACE: Duration = Duration::from_millis(120);

/// How long the waiter thread lets the reader drain output after the process exits,
/// so `running == false` implies the final output is in the snapshot.
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(250);

/// How long the reader must go without new output after the process exits before the
/// waiter closes its slave handle.
const EXIT_QUIET: Duration = Duration::from_millis(30);

/// Waits until the reader has read nothing new for [`EXIT_QUIET`], or until `deadline`.
fn wait_for_quiet_reader(shared: &Mutex<Shared>, deadline: Instant) {
    let mut last = lock(shared).reads;
    let mut quiet_since = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        let reads = lock(shared).reads;
        if reads != last {
            last = reads;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= EXIT_QUIET {
            return;
        }
    }
}

#[derive(Debug)]
struct Shared {
    buffer: TerminalBuffer,
    /// The spawned process has not been reaped yet.
    running: bool,
    exit_code: Option<i32>,
    /// The reader saw EOF: nothing holds the PTY open any more.
    reader_done: bool,
    /// How many reads returned output, so the waiter can tell when the reader is idle.
    reads: u64,
    cols: u16,
    rows: u16,
}

/// A process on a pseudo-terminal, read by a background thread and reaped by another.
pub struct TerminalSession {
    shared: Arc<Mutex<Shared>>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// The child's OS process id, which is also its process-group id (the PTY child
    /// is a session leader).
    pid: Option<u32>,
    cwd: PathBuf,
    shell: String,
}

impl std::fmt::Debug for TerminalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalSession")
            .field("cwd", &self.cwd)
            .field("shell", &self.shell)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `$SHELL`, else `sh` (Unix) or `%COMSPEC%`, else `cmd.exe` (Windows).
#[must_use]
pub fn default_shell() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_owned())
    } else {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "sh".to_owned())
    }
}

/// Arguments for an interactive `shell`: `-l` for zsh, bash, and fish on Unix, so a
/// login profile (`.zprofile` with the Homebrew `PATH` on macOS) loads even when the
/// editor was started from a desktop launcher rather than a terminal.
#[must_use]
pub fn interactive_shell_args(shell: &str) -> Vec<String> {
    if cfg!(windows) {
        return Vec::new();
    }
    let name = Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(shell);
    if matches!(name, "zsh" | "bash" | "fish") {
        vec!["-l".to_owned()]
    } else {
        Vec::new()
    }
}

/// `(cols, rows)` clamped to what a session asks the PTY for.
fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    let max_cols = u16::try_from(MAX_TERM_COLS).unwrap_or(u16::MAX);
    (
        cols.clamp(MIN_TERM_COLS, max_cols),
        rows.clamp(1, MAX_TERM_ROWS),
    )
}

impl TerminalSession {
    /// Starts `command` through the platform shell (`sh -c`, `cmd /C`), or an
    /// interactive [`default_shell`] (a login shell, see [`interactive_shell_args`])
    /// when `command` is `None`, in `cwd` on a `cols`×`rows` terminal. `waker` runs
    /// after each chunk of output and on exit.
    ///
    /// `command` is shell source. To run a program with arguments that must not be
    /// parsed by a shell, use [`Self::spawn_argv`].
    pub fn spawn(
        cwd: &Path,
        command: Option<&str>,
        cols: u16,
        rows: u16,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let (program, args): (String, Vec<String>) = match command {
            Some(c) if cfg!(windows) => ("cmd.exe".to_owned(), vec!["/C".to_owned(), c.to_owned()]),
            Some(c) => ("sh".to_owned(), vec!["-c".to_owned(), c.to_owned()]),
            None => {
                let shell = default_shell();
                let args = interactive_shell_args(&shell);
                (shell, args)
            }
        };
        Self::spawn_argv(cwd, &program, &args, cols, rows, waker)
    }

    /// Runs `program` with `args` directly (no shell parses them), in `cwd` on a
    /// `cols`×`rows` terminal. `program` is looked up on `PATH` when it has no
    /// directory part. The snapshot's `shell` is `program`.
    pub fn spawn_argv(
        cwd: &Path,
        program: &str,
        args: &[String],
        cols: u16,
        rows: u16,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        if program.is_empty() {
            return Err("spawn: empty program".to_owned());
        }
        let (cols, rows) = clamp_size(cols, rows);
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("open pty: {e}"))?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("ZEILE_TERMINAL", "1");
        // Nothing here can drive a pager; `git log` must print and return.
        cmd.env("PAGER", "cat");
        cmd.env("GIT_PAGER", "cat");

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn {program}: {e}"))?;
        // Keep our copy of the slave until the child is reaped and its output read:
        // macOS discards unread PTY output when the last slave handle closes, so a
        // command that prints and exits at once could otherwise lose its output.
        let slave = pair.slave;
        let killer = child.clone_killer();
        let pid = child.process_id();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("pty writer: {e}"))?;

        let shared = Arc::new(Mutex::new(Shared {
            buffer: TerminalBuffer::new(SCROLLBACK_LINES),
            running: true,
            exit_code: None,
            reader_done: false,
            reads: 0,
            cols,
            rows,
        }));

        let reader_shared = Arc::clone(&shared);
        let reader_waker = waker.clone();
        let reader_thread = std::thread::Builder::new()
            .name("zeile-pty-reader".to_owned())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut s = lock(&reader_shared);
                            s.buffer.feed(&buf[..n]);
                            s.reads += 1;
                            drop(s);
                            if let Some(w) = &reader_waker {
                                w();
                            }
                        }
                    }
                }
                lock(&reader_shared).reader_done = true;
            });
        if let Err(e) = reader_thread {
            let mut killer = killer;
            let _ = killer.kill();
            return Err(format!("reader thread: {e}"));
        }

        // Reaping does not wait for the reader: a background job that keeps the PTY
        // open (`sleep 600 & exit`) must not keep the session "running".
        let waiter_shared = Arc::clone(&shared);
        let waiter = std::thread::Builder::new()
            .name("zeile-pty-waiter".to_owned())
            .spawn(move || {
                let code = child
                    .wait()
                    .ok()
                    .map(|s| i32::try_from(s.exit_code()).unwrap_or(i32::MAX));
                // Give the reader a moment to drain the final output, then close our
                // slave so it sees EOF once nothing else holds the PTY.
                let deadline = Instant::now() + EXIT_DRAIN_GRACE;
                wait_for_quiet_reader(&waiter_shared, deadline);
                drop(slave);
                while !lock(&waiter_shared).reader_done && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                {
                    let mut s = lock(&waiter_shared);
                    s.running = false;
                    s.exit_code = code;
                }
                if let Some(w) = &waker {
                    w();
                }
            });

        let session = Self {
            shared,
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            pid,
            cwd: cwd.to_path_buf(),
            shell: program.to_owned(),
        };
        // Dropping `session` kills the child.
        waiter.map_err(|e| format!("waiter thread: {e}"))?;
        Ok(session)
    }

    /// Writes `data` to the terminal as typed input (use `"\r"` for Enter).
    pub fn send_input(&self, data: &str) -> Result<(), String> {
        let mut w = lock(&self.writer);
        w.write_all(data.as_bytes())
            .and_then(|()| w.flush())
            .map_err(|e| format!("terminal input: {e}"))
    }

    /// Resizes the PTY; `cols` is clamped to `MIN_TERM_COLS..=MAX_TERM_COLS` and `rows`
    /// to `1..=MAX_TERM_ROWS`.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let (cols, rows) = clamp_size(cols, rows);
        lock(&self.master)
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("terminal resize: {e}"))?;
        let mut s = lock(&self.shared);
        s.cols = cols;
        s.rows = rows;
        Ok(())
    }

    /// Whether the spawned process has not exited yet.
    #[must_use]
    pub fn is_running(&self) -> bool {
        lock(&self.shared).running
    }

    /// The spawned process's OS id (also its process-group id on Unix).
    #[must_use]
    pub const fn process_id(&self) -> Option<u32> {
        self.pid
    }

    /// Clears the scrollback. Line counting continues.
    pub fn clear(&self) {
        lock(&self.shared).buffer.clear();
    }

    #[must_use]
    pub fn snapshot(&self) -> TerminalSnapshot {
        let (lines, running, exit_code, cols, rows, total, first) = {
            let s = lock(&self.shared);
            (
                s.buffer.lines(),
                s.running,
                s.exit_code,
                s.cols,
                s.rows,
                s.buffer.total_lines_emitted(),
                s.buffer.first_line_index(),
            )
        };
        let detected_errors = detect_error_links(&lines);
        TerminalSnapshot {
            cwd: self.cwd.display().to_string(),
            shell: self.shell.clone(),
            running,
            exit_code,
            cols,
            rows,
            lines,
            detected_errors,
            total_lines_emitted: total,
            first_line_index: first,
        }
    }

    /// Terminates the process and everything in its process group. Output already
    /// read stays in the snapshot.
    ///
    /// Sends SIGHUP first; on Unix, if the process or its group is still around after
    /// [`KILL_HUP_GRACE`], sends SIGTERM to the group, then SIGKILL after
    /// [`KILL_TERM_GRACE`]. Blocks at most for those two graces.
    pub fn kill(&self) {
        if self.is_running() {
            let _ = lock(&self.killer).kill();
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            self.escalate(pid);
        }
    }

    /// Whether the process is unreaped, and whether something in its group is still
    /// around: a descendant holding the PTY open or, once the reader saw EOF, a live
    /// group member. macOS revokes the PTY when the session leader exits, so a job that
    /// outlives its shell no longer keeps the reader open there.
    #[cfg(unix)]
    fn lingering(&self) -> (bool, bool) {
        let (running, pty_open) = {
            let s = lock(&self.shared);
            (s.running, !s.reader_done)
        };
        let group_alive = pty_open || (!running && self.pid.is_some_and(group_exists));
        (running, group_alive)
    }

    #[cfg(unix)]
    fn wait_settled(&self, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            if self.lingering() == (false, false) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    fn escalate(&self, pid: u32) {
        for (signal, grace) in [("-TERM", KILL_HUP_GRACE), ("-KILL", KILL_TERM_GRACE)] {
            if self.wait_settled(grace) {
                return;
            }
            let (running, group_alive) = self.lingering();
            // Once the leader is reaped its pid may be reused, so only signal it
            // while unreaped; the group id stays reserved while members exist, and
            // an open PTY or a successful group probe means they do.
            if running || group_alive {
                send_signal(signal, &format!("-{pid}"));
            }
            if running {
                send_signal(signal, &pid.to_string());
            }
        }
        let _ = self.wait_settled(KILL_TERM_GRACE);
    }
}

/// Whether any process is left in the process group `pgid` (`kill -0 -- -<pgid>`).
#[cfg(unix)]
fn group_exists(pgid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `kill <signal> -- <target>` (a negative target names a process group).
#[cfg(unix)]
fn send_signal(signal: &str, target: &str) {
    let _ = std::process::Command::new("kill")
        .args([signal, "--", target])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn feed(s: &str) -> Vec<TerminalLine> {
        let mut b = TerminalBuffer::default();
        b.feed(s.as_bytes());
        b.lines()
    }

    #[test]
    fn sgr_colors_become_spans() {
        let lines = feed("\x1b[1;31merror\x1b[0m: oops \x1b[32mok\x1b[39m done\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "error: oops ok done");
        assert_eq!(
            lines[0].spans,
            [
                AnsiSpan {
                    start: 0,
                    end: 5,
                    fg: "red".into(),
                    bold: true
                },
                AnsiSpan {
                    start: 12,
                    end: 14,
                    fg: "green".into(),
                    bold: false
                },
            ]
        );
    }

    #[test]
    fn extended_colors_and_utf8_offsets() {
        let lines = feed("ä\x1b[38;5;196mX\x1b[38;2;1;2;3mY\x1b[94mZ\x1b[m");
        let spans = &lines[0].spans;
        assert_eq!(lines[0].text, "äXYZ");
        assert_eq!((spans[0].start, spans[0].end), (2, 3));
        assert_eq!(spans[0].fg, "#ff0000");
        assert_eq!(spans[1].fg, "#010203");
        assert_eq!(spans[2].fg, "bright_blue");
    }

    #[test]
    fn split_escapes_and_utf8_across_chunks() {
        let mut b = TerminalBuffer::default();
        let bytes = "\x1b[31mé\x1b[0m!".as_bytes();
        for chunk in bytes.chunks(1) {
            b.feed(chunk);
        }
        let lines = b.lines();
        assert_eq!(lines[0].text, "é!");
        assert_eq!(lines[0].spans[0].fg, "red");
        assert_eq!(lines[0].spans[0].end, 2);
    }

    #[test]
    fn control_characters_edit_the_line() {
        assert_eq!(strip_ansi("50%\r100%"), "100%");
        assert_eq!(strip_ansi("abc\x08\x08X"), "aXc");
        assert_eq!(strip_ansi("long line\rshort\x1b[K"), "short");
        assert_eq!(strip_ansi("a\tb"), "a       b");
        assert_eq!(strip_ansi("\x1b]0;title\x07prompt$ "), "prompt$");
        assert_eq!(strip_ansi("\x1b[?2004hx\x1b(By"), "xy");
        assert_eq!(strip_ansi("old\n\x1b[2J\x1b[Hnew"), "new");
        assert_eq!(strip_ansi("one\ntwo\n"), "one\ntwo\n");
    }

    #[test]
    fn scrollback_is_bounded() {
        let mut b = TerminalBuffer::new(3);
        b.feed(b"1\n2\n3\n4\n5");
        let texts: Vec<String> = b.lines().into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["3", "4", "5"]);
    }

    #[test]
    fn hostile_cursor_moves_and_long_lines_stay_bounded() {
        let started = Instant::now();
        let mut b = TerminalBuffer::default();
        b.feed(b"\x1b[4294967295GX\x1b[4294967295C\x1b[99999999999CY\n");
        let lines = b.lines();
        assert_eq!(lines[0].text.chars().count(), MAX_TERM_COLS + 1);
        assert!(lines[0].text.ends_with("XY"));

        let text = "a".repeat(50 * 1024);
        b.feed(text.as_bytes());
        b.feed("\t".repeat(10_000).as_bytes());
        let lines = b.lines();
        assert!(
            lines
                .iter()
                .all(|l| l.text.chars().count() <= MAX_TERM_LINE_CHARS)
        );
        assert_eq!(
            lines.iter().map(|l| l.text.len()).sum::<usize>() - lines[0].text.len(),
            50 * 1024,
            "long output wraps instead of being dropped"
        );
        assert!(b.retained_cells() <= MAX_TERM_RETAINED_CELLS + MAX_TERM_LINE_CHARS);

        // A flood of full-width lines is capped by cells, not just by line count.
        let mut flood = TerminalBuffer::new(usize::MAX);
        let line = format!("{}\n", "z".repeat(MAX_TERM_LINE_CHARS));
        for _ in 0..200 {
            flood.feed(line.as_bytes());
        }
        assert!(flood.retained_cells() <= MAX_TERM_RETAINED_CELLS + MAX_TERM_LINE_CHARS);
        assert_eq!(flood.total_lines_emitted(), 200);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "parsing stays linear"
        );
    }

    #[test]
    fn line_counter_is_monotonic_past_the_scrollback() {
        let mut b = TerminalBuffer::new(3);
        assert_eq!((b.total_lines_emitted(), b.first_line_index()), (0, 0));
        for i in 0..1000 {
            b.feed(format!("line {i}\n").as_bytes());
        }
        assert_eq!(b.total_lines_emitted(), 1000);
        // Lines 998 and 999 are finished and kept, plus the empty cursor line.
        assert_eq!(b.first_line_index(), 998);
        let texts: Vec<String> = b.lines().into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["line 998", "line 999"]);
        b.feed(b"partial");
        assert_eq!(b.total_lines_emitted(), 1000);
        b.clear();
        assert_eq!(
            (b.total_lines_emitted(), b.first_line_index()),
            (1000, 1000)
        );
        b.feed(b"after\n");
        assert_eq!(
            (b.total_lines_emitted(), b.first_line_index()),
            (1001, 1000)
        );
    }

    #[test]
    fn login_flag_for_known_shells() {
        if cfg!(windows) {
            return;
        }
        assert_eq!(interactive_shell_args("/bin/zsh"), ["-l"]);
        assert_eq!(interactive_shell_args("/opt/homebrew/bin/fish"), ["-l"]);
        assert_eq!(interactive_shell_args("bash"), ["-l"]);
        assert!(interactive_shell_args("/bin/sh").is_empty());
        assert!(interactive_shell_args("/usr/bin/nu").is_empty());
    }

    #[test]
    fn detects_file_line_col_links() {
        let lines = feed(concat!(
            "error[E0308]: mismatched types\n",
            "  --> src/foo.rs:42:10\n",
            "plugins/x.mr:12: unknown name\n",
            "see https://example.com:8080/a and 12:30:45\n",
            "  --> src/foo.rs:42:10\n",
            "at ./lib/a.test.ts:7:3)\n",
        ));
        let links = detect_error_links(&lines);
        let got: Vec<(&str, usize, usize)> = links
            .iter()
            .map(|l| (l.path.as_str(), l.line, l.col))
            .collect();
        assert_eq!(
            got,
            [
                ("src/foo.rs", 42, 10),
                ("plugins/x.mr", 12, 0),
                ("lib/a.test.ts", 7, 3)
            ]
        );
        assert_eq!(links[0].text, "--> src/foo.rs:42:10");
    }

    fn wait_for(session: &TerminalSession, pred: impl Fn(&TerminalSnapshot) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if pred(&session.snapshot()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_runs_a_command() {
        let dir = std::env::temp_dir();
        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = Arc::clone(&woke);
        let waker: Waker = Arc::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let session = TerminalSession::spawn(
            &dir,
            Some("printf '\\033[32mhello_zeile_pty\\033[0m\\n'; exit 3"),
            80,
            24,
            Some(waker),
        )
        .unwrap();
        assert!(wait_for(&session, |s| !s.running), "process exits");
        let snap = session.snapshot();
        let line = snap
            .lines
            .iter()
            .find(|l| l.text.contains("hello_zeile_pty"))
            .expect("output arrives");
        assert_eq!(line.spans[0].fg, "green");
        assert_eq!(snap.exit_code, Some(3));
        assert_eq!(snap.shell, "sh");
        assert_eq!((snap.cols, snap.rows), (80, 24));
        assert!(woke.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_takes_input_resizes_and_kills() {
        let session =
            TerminalSession::spawn(&std::env::temp_dir(), Some("cat"), 40, 10, None).unwrap();
        session.send_input("typed_through_pty\r").unwrap();
        assert!(wait_for(&session, |s| s
            .lines
            .iter()
            .any(|l| l.text.contains("typed_through_pty"))));
        session.resize(100, 30).unwrap();
        assert_eq!(session.snapshot().cols, 100);
        session.kill();
        assert!(wait_for(&session, |s| !s.running), "killed process exits");
    }

    #[cfg(unix)]
    #[test]
    fn argv_spawn_skips_the_shell_and_disables_pagers() {
        let args: Vec<String> = ["%s|%s|%s|%s\n", "a b", "$(echo hi)", "$PAGER", "`id`"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let session =
            TerminalSession::spawn_argv(&std::env::temp_dir(), "printf", &args, 80, 24, None)
                .unwrap();
        assert!(wait_for(&session, |s| !s.running), "process exits");
        let snap = session.snapshot();
        assert!(
            snap.lines
                .iter()
                .any(|l| l.text == "a b|$(echo hi)|$PAGER|`id`"),
            "{:?}",
            snap.lines
        );
        assert_eq!(snap.shell, "printf");
        assert_eq!(snap.exit_code, Some(0));
        assert!(snap.total_lines_emitted >= 1);

        let session = TerminalSession::spawn(
            &std::env::temp_dir(),
            Some("printf 'pagers=%s:%s\\n' \"$PAGER\" \"$GIT_PAGER\""),
            5,
            5000,
            None,
        )
        .unwrap();
        assert!(wait_for(&session, |s| !s.running));
        let snap = session.snapshot();
        assert!(snap.lines.iter().any(|l| l.text == "pagers=cat:cat"));
        assert_eq!(
            (snap.cols, snap.rows),
            (MIN_TERM_COLS, MAX_TERM_ROWS),
            "size is clamped"
        );
        assert!(TerminalSession::spawn_argv(&std::env::temp_dir(), "", &[], 80, 24, None).is_err());
    }

    #[cfg(unix)]
    fn pid_alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[cfg(unix)]
    #[test]
    fn exit_is_seen_with_a_background_job_and_drop_kills_the_group() {
        // The job ignores SIGHUP, so only the process-group kill can stop it. The shell
        // ignores SIGHUP before forking, so the job never races its own `trap` against
        // the hangup the shell's exit sends.
        let session = TerminalSession::spawn(
            &std::env::temp_dir(),
            Some("trap '' HUP; sleep 600 & echo bgpid=$!; exit 4"),
            80,
            24,
            None,
        )
        .unwrap();
        assert!(
            wait_for(&session, |s| !s.running),
            "exit is reaped while the job holds the pty"
        );
        let snap = session.snapshot();
        assert_eq!(snap.exit_code, Some(4));
        let pid = snap
            .lines
            .iter()
            .find_map(|l| l.text.strip_prefix("bgpid=").map(str::to_owned))
            .expect("background pid printed");
        assert!(pid_alive(&pid), "job survives its shell");
        drop(session);
        let deadline = Instant::now() + Duration::from_secs(5);
        while pid_alive(&pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!pid_alive(&pid), "dropping the session kills the job");
    }

    #[cfg(unix)]
    #[test]
    fn kill_escalates_past_ignored_hangup_and_term() {
        let args: Vec<String> = [
            "-c",
            "trap '' HUP TERM; echo armed; while :; do sleep 0.05; done",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let session =
            TerminalSession::spawn_argv(&std::env::temp_dir(), "sh", &args, 80, 24, None).unwrap();
        assert!(session.process_id().is_some());
        assert!(wait_for(&session, |s| s
            .lines
            .iter()
            .any(|l| l.text == "armed")));
        let started = Instant::now();
        session.kill();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "kill is bounded"
        );
        assert!(wait_for(&session, |s| !s.running), "SIGKILL ends it");
    }
}
