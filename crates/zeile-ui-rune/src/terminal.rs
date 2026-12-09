//! The bottom terminal drawer and the live agent-follow HUD.
//!
//! Both are plain data the host fills (the controller maps `zeile-services` terminals and
//! agent tasks into them), so this crate stays independent of the services.

use rune::tok::{TextStyle, motion};
use rune::{Color, El, Span, Transition, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};

use crate::host::UiCommand;
use crate::state::UiState;
use crate::theme::{Theme, lin};

/// Height of the open drawer, header and prompt included.
pub const TERMINAL_DRAWER_H: f32 = 230.0;

/// Scrollback lines the drawer draws (the newest ones).
const VISIBLE_LINES: usize = 9;

/// Error pills shown at once.
const MAX_ERROR_PILLS: usize = 4;

/// A colored run of a terminal line: byte range `start..end`, an ANSI color name
/// (`"red"`, `"bright_blue"`, ...), `#rrggbb`, or `""` for the default color.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSpan {
    pub start: usize,
    pub end: usize,
    pub fg: String,
    pub bold: bool,
}

/// One line of terminal output, escape sequences removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalDrawerLine {
    pub text: String,
    pub spans: Vec<TerminalSpan>,
}

/// A `path:line[:col]` location found in the output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalDrawerError {
    pub path: String,
    /// One-based.
    pub line: usize,
    /// One-based, or 0 when not printed.
    pub col: usize,
    /// The whole output line.
    pub text: String,
}

/// What the terminal shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalDrawerSnapshot {
    /// Shell or command name, e.g. `zsh`.
    pub shell: String,
    /// Working directory as shown, e.g. `~/Projects/zeile`.
    pub cwd: String,
    pub running: bool,
    pub exit_code: Option<i64>,
    /// Scrollback, oldest first.
    pub lines: Vec<TerminalDrawerLine>,
    pub detected_errors: Vec<TerminalDrawerError>,
}

/// The bottom terminal drawer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalDrawer {
    pub visible: bool,
    /// Keys go to the prompt instead of the editor.
    pub focused: bool,
    /// The line typed at the prompt so far.
    pub input: String,
    pub snapshot: TerminalDrawerSnapshot,
}

/// The live "follow the agent" HUD and the lines it highlights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentFollowBanner {
    pub active: bool,
    pub task_title: String,
    pub agent_name: String,
    pub project: String,
    /// e.g. `+24 -6 · Following live`.
    pub summary: String,
    /// Zero-based lines of the followed buffer the agent just edited.
    pub highlighted_lines: Vec<usize>,
    /// The buffer the highlighted lines belong to; `None` highlights the active buffer.
    pub buffer: Option<zeile_core::BufferId>,
}

impl AgentFollowBanner {
    /// True when `line` of `buffer` carries the live-edit highlight.
    #[must_use]
    pub fn highlights(&self, buffer: zeile_core::BufferId, line: usize) -> bool {
        self.active
            && self.buffer.is_none_or(|b| b == buffer)
            && self.highlighted_lines.contains(&line)
    }
}

/// What a key does while the drawer's prompt has focus: `None` lets it through to the
/// editor (only chords the drawer does not own, such as `C-``).
#[must_use]
pub fn terminal_key(drawer: &TerminalDrawer, key: KeyInput) -> Option<UiCommand> {
    if !drawer.visible || !drawer.focused {
        return None;
    }
    if key.ctrl && !key.alt {
        return match key.key {
            LogicalKey::Char('c' | 'C') => Some(UiCommand::TerminalInterrupt),
            LogicalKey::Char('l' | 'L') => Some(UiCommand::TerminalClear),
            LogicalKey::Char('u' | 'U') => Some(UiCommand::TerminalEdit(String::new())),
            LogicalKey::Char('d' | 'D') if drawer.input.is_empty() => {
                Some(UiCommand::TerminalInput("exit".to_owned()))
            }
            // `C-`` and other chords still toggle and navigate the editor.
            _ => None,
        };
    }
    match key.key {
        LogicalKey::Escape => Some(UiCommand::BlurTerminal),
        LogicalKey::Enter => Some(UiCommand::TerminalInput(drawer.input.clone())),
        LogicalKey::Backspace => {
            let mut input = drawer.input.clone();
            input.pop();
            Some(UiCommand::TerminalEdit(input))
        }
        LogicalKey::Tab => Some(UiCommand::TerminalEdit(format!("{}    ", drawer.input))),
        _ => key
            .printable_char()
            .map(|c| UiCommand::TerminalEdit(format!("{}{c}", drawer.input)))
            // Arrows and other named keys stay in the drawer rather than moving the caret
            // of a buffer the user is not looking at.
            .or(Some(UiCommand::TerminalEdit(drawer.input.clone()))),
    }
}

/// An ANSI color name or `#rrggbb` mapped onto the active theme.
pub(crate) fn ansi_color(t: &Theme, name: &str) -> Option<Color> {
    let base = name.strip_prefix("bright_").unwrap_or(name);
    let c = match base {
        "" => return None,
        "red" => t.error,
        "green" => t.success,
        "yellow" => t.warning,
        "blue" => t.info,
        "magenta" => t.keyword,
        "cyan" => t.type_,
        "white" => t.text,
        "black" => t.dim,
        hex => {
            let digits = hex.strip_prefix('#')?;
            if digits.len() != 6 {
                return None;
            }
            return u32::from_str_radix(digits, 16).ok().map(lin);
        }
    };
    Some(c)
}

fn floor_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn terminal_line(t: &Theme, idx: usize, line: &TerminalDrawerLine) -> El {
    let spans: Vec<Span> = line
        .spans
        .iter()
        .filter_map(|s| {
            let start = floor_boundary(&line.text, s.start);
            let end = floor_boundary(&line.text, s.end);
            if start >= end {
                return None;
            }
            let mut span = Span::new(start, end);
            if let Some(c) = ansi_color(t, &s.fg) {
                span = span.color(c);
            }
            if s.bold {
                span = span.weight(700.0);
            }
            Some(span)
        })
        .collect();
    text(if line.text.is_empty() {
        " ".to_owned()
    } else {
        line.text.clone()
    })
    .key(format!("term-line-{idx}"))
    .font(TextStyle::new(12.0, 400.0).mono())
    .color(t.text)
    .spans(spans)
    .w_full()
    .min_w(0.0)
    .nowrap()
    .truncate()
}

fn header_button(t: &Theme, key: &str, label: &str, cmd: UiCommand) -> El {
    el().key(key.to_owned())
        .px(8.0)
        .py(2.5)
        .radius(5.0)
        .border(1.0, t.border)
        .hover_fill(t.surface_alt)
        .press_scale(0.95)
        .motion(motion::SNAPPY)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(11.0, 600.0))
                .color(t.text)
                .nowrap(),
        )
}

fn error_pill(t: &Theme, idx: usize, e: &TerminalDrawerError) -> El {
    let cmd = UiCommand::OpenTerminalError {
        path: e.path.clone(),
        line: e.line,
        col: e.col,
    };
    row()
        .key(format!("term-error-{idx}"))
        .px(8.0)
        .py(2.5)
        .gap(5.0)
        .radius(9.0)
        .center_y()
        .fill(t.error.alpha(if t.dark { 0.16 } else { 0.12 }))
        .border(1.0, t.error.alpha(0.45))
        .hover_border(t.error)
        .press_scale(0.96)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(text("↗").font(TextStyle::new(10.5, 700.0)).color(t.error))
        .child(
            text(if e.col > 0 {
                format!("{}:{}:{}", e.path, e.line, e.col)
            } else {
                format!("{}:{}", e.path, e.line)
            })
            .font(TextStyle::new(10.5, 650.0).mono())
            .color(t.error)
            .nowrap(),
        )
}

/// The collapsible drawer above the status bar: header, colored scrollback, error pills,
/// and the prompt line.
pub(crate) fn terminal_drawer(t: &Theme, d: &TerminalDrawer, now_blink: bool) -> El {
    let snap = &d.snapshot;
    let (dot, status) = if snap.running {
        (t.success, "running".to_owned())
    } else {
        match snap.exit_code {
            Some(0) => (t.muted, "exit 0".to_owned()),
            Some(code) => (t.error, format!("exit {code}")),
            None => (t.muted, "idle".to_owned()),
        }
    };
    let title = match (snap.shell.is_empty(), snap.cwd.is_empty()) {
        (false, false) => format!("Terminal · {} · {}", snap.shell, snap.cwd),
        (false, true) => format!("Terminal · {}", snap.shell),
        (true, false) => format!("Terminal · {}", snap.cwd),
        (true, true) => "Terminal".to_owned(),
    };
    let header = row()
        .key("term-header")
        .w_full()
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(t.surface)
        .child(
            text("❯")
                .font(TextStyle::new(12.0, 800.0).mono())
                .color(t.accent),
        )
        .child(
            text(title)
                .key("term-title")
                .font(TextStyle::new(12.0, 650.0))
                .color(t.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            row()
                .key("term-status")
                .gap(5.0)
                .center_y()
                .px(7.0)
                .py(2.0)
                .radius(8.0)
                .fill(dot.alpha(0.12))
                .child(el().size(7.0, 7.0).radius(3.5).fill(dot))
                .child(
                    text(status)
                        .font(TextStyle::new(10.5, 650.0).mono())
                        .color(dot)
                        .nowrap(),
                ),
        )
        .child(header_button(
            t,
            "term-clear",
            "Clear",
            UiCommand::TerminalClear,
        ))
        .child(header_button(
            t,
            "term-kill",
            "Kill",
            UiCommand::TerminalKill,
        ))
        .child(header_button(
            t,
            "term-close",
            "Close",
            UiCommand::ToggleTerminal,
        ));
    let start = snap.lines.len().saturating_sub(VISIBLE_LINES);
    let mut scroll = col()
        .key("term-scrollback")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(14.0)
        .pt(6.0)
        .gap(1.0)
        .clip_x()
        .justify_end();
    if snap.lines.is_empty() {
        scroll = scroll.child(
            text("No output yet. Type a command below and press Enter.")
                .font(TextStyle::new(12.0, 400.0))
                .color(t.dim),
        );
    }
    for (i, line) in snap.lines.iter().enumerate().skip(start) {
        scroll = scroll.child(terminal_line(t, i, line));
    }
    let errors = &snap.detected_errors;
    let pills = (!errors.is_empty()).then(|| {
        let mut r = row()
            .key("term-errors")
            .w_full()
            .px(12.0)
            .gap(6.0)
            .center_y()
            .clip_x()
            .child(
                text(format!(
                    "{} location{}",
                    errors.len(),
                    if errors.len() == 1 { "" } else { "s" }
                ))
                .font(TextStyle::new(10.5, 600.0))
                .color(t.muted)
                .nowrap(),
            );
        for (i, e) in errors.iter().enumerate().take(MAX_ERROR_PILLS) {
            r = r.child(error_pill(t, i, e));
        }
        r
    });
    let caret = if d.focused && now_blink {
        "▏"
    } else if d.focused {
        " "
    } else {
        ""
    };
    let prompt = row()
        .key("term-prompt")
        .w_full()
        .h(30.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .fill(if d.focused {
            t.accent.alpha(0.07)
        } else {
            Color::TRANSPARENT
        })
        .child(
            text("$")
                .font(TextStyle::new(12.5, 800.0).mono())
                .color(if d.focused { t.accent } else { t.dim }),
        )
        .child(
            text(if d.input.is_empty() && !d.focused {
                "click to type a command".to_owned()
            } else {
                format!("{}{caret}", d.input)
            })
            .key("term-input")
            .font(TextStyle::new(12.5, 500.0).mono())
            .color(if d.input.is_empty() && !d.focused {
                t.dim
            } else {
                t.text
            })
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        )
        .children(d.focused.then(|| {
            text("Enter run · C-c interrupt · Esc editor")
                .font(TextStyle::new(10.5, 500.0))
                .color(t.dim)
                .nowrap()
        }));
    col()
        .key("terminal-drawer")
        .w_full()
        .h(TERMINAL_DRAWER_H)
        .min_h(TERMINAL_DRAWER_H)
        .radius(8.0)
        .fill(t.code_bg)
        .border(
            if d.focused { 1.5 } else { 1.0 },
            if d.focused { t.accent } else { t.border },
        )
        .clip_rounded(8.0)
        .shadow(6.0, 18.0, t.shadow)
        .animate_layout()
        .motion(motion::SNAPPY)
        .transition(Transition::opacity())
        .on_background_press(|s: &mut UiState| s.host.command(UiCommand::FocusTerminal))
        .child(header)
        .child(el().w_full().h(1.0).fill(t.border))
        .child(scroll)
        .children(pills)
        .child(el().w_full().h(1.0).fill(t.border.alpha(0.7)))
        .child(prompt)
}

/// The floating frosted pill in the top-right of the editor canvas while following an
/// agent.
pub(crate) fn agent_follow_hud(t: &Theme, b: &AgentFollowBanner, pulse: bool) -> El {
    let dot_tone = t.success;
    let mut pill = row()
        .key("agent-hud")
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .radius(16.0)
        .center_y()
        .fill(t.surface.alpha(if t.dark { 0.72 } else { 0.78 }))
        .backdrop_blur(10.0)
        .border(1.0, t.accent.alpha(0.55))
        .shadow(10.0, 28.0, t.shadow)
        .motion(motion::SNAPPY)
        .transition(Transition::opacity())
        .child(
            el().key("agent-hud-dot")
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(if pulse { dot_tone } else { dot_tone.alpha(0.6) })
                .shadow(0.0, 8.0, dot_tone.alpha(0.6)),
        )
        .child(
            text("Agent")
                .font(TextStyle::new(11.5, 800.0))
                .color(t.text)
                .nowrap(),
        );
    let dot = || text("·").font(TextStyle::new(11.5, 700.0)).color(t.dim);
    if !b.task_title.is_empty() {
        pill = pill.child(dot()).child(
            text(b.task_title.clone())
                .key("agent-hud-task")
                .font(TextStyle::new(11.5, 600.0))
                .color(t.accent)
                .max_w(260.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    if !b.summary.is_empty() {
        pill = pill.child(dot()).child(
            text(b.summary.clone())
                .key("agent-hud-summary")
                .font(TextStyle::new(11.0, 550.0).mono())
                .color(t.muted)
                .max_w(220.0)
                .min_w(0.0)
                .truncate(),
        );
    }
    pill = pill.child(
        el().key("agent-hud-pause")
            .px(8.0)
            .py(2.5)
            .radius(9.0)
            .fill(t.accent.alpha(0.14))
            .border(1.0, t.accent.alpha(0.5))
            .hover_fill(t.accent.alpha(0.24))
            .press_scale(0.95)
            .on_press(|s: &mut UiState| s.host.command(UiCommand::ToggleAgentFollow))
            .child(
                text("Pause Follow")
                    .font(TextStyle::new(10.5, 700.0))
                    .color(t.accent)
                    .nowrap(),
            ),
    );
    row()
        .key("agent-hud-anchor")
        .pin(None, Some(52.0), Some(22.0), None)
        .child(pill)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePalette;

    fn drawer(input: &str) -> TerminalDrawer {
        TerminalDrawer {
            visible: true,
            focused: true,
            input: input.to_owned(),
            snapshot: TerminalDrawerSnapshot::default(),
        }
    }

    #[test]
    fn prompt_keys_edit_run_and_interrupt() {
        let d = drawer("cargo t");
        assert_eq!(
            terminal_key(&d, KeyInput::char('x')),
            Some(UiCommand::TerminalEdit("cargo tx".into()))
        );
        assert_eq!(
            terminal_key(&d, KeyInput::new(LogicalKey::Backspace)),
            Some(UiCommand::TerminalEdit("cargo ".into()))
        );
        assert_eq!(
            terminal_key(&d, KeyInput::new(LogicalKey::Enter)),
            Some(UiCommand::TerminalInput("cargo t".into()))
        );
        assert_eq!(
            terminal_key(&d, KeyInput::new(LogicalKey::Escape)),
            Some(UiCommand::BlurTerminal)
        );
        let mut ctrl_c = KeyInput::char('c');
        ctrl_c.ctrl = true;
        assert_eq!(terminal_key(&d, ctrl_c), Some(UiCommand::TerminalInterrupt));
        let mut toggle = KeyInput::char('`');
        toggle.ctrl = true;
        assert_eq!(terminal_key(&d, toggle), None, "C-` still toggles");
        let unfocused = TerminalDrawer {
            focused: false,
            ..d
        };
        assert_eq!(terminal_key(&unfocused, KeyInput::char('x')), None);
    }

    #[test]
    fn ansi_names_map_to_the_theme() {
        let t = Theme::from_palette(&ThemePalette::dark());
        assert_eq!(ansi_color(&t, "red"), Some(t.error));
        assert_eq!(ansi_color(&t, "bright_green"), Some(t.success));
        assert_eq!(ansi_color(&t, ""), None);
        assert_eq!(ansi_color(&t, "#zzzzzz"), None);
        assert!(ansi_color(&t, "#ff8800").is_some());
    }

    #[test]
    fn drawer_and_hud_render_with_odd_spans() {
        let t = Theme::from_palette(&ThemePalette::light());
        let d = TerminalDrawer {
            visible: true,
            focused: true,
            input: "ls".into(),
            snapshot: TerminalDrawerSnapshot {
                shell: "zsh".into(),
                cwd: "~/zeile".into(),
                running: false,
                exit_code: Some(101),
                lines: vec![TerminalDrawerLine {
                    text: "héllo".into(),
                    spans: vec![
                        TerminalSpan {
                            start: 0,
                            end: 2,
                            fg: "red".into(),
                            bold: true,
                        },
                        TerminalSpan {
                            start: 9,
                            end: 40,
                            fg: "blue".into(),
                            bold: false,
                        },
                    ],
                }],
                detected_errors: vec![TerminalDrawerError {
                    path: "src/main.rs".into(),
                    line: 4,
                    col: 2,
                    text: "error".into(),
                }],
            },
        };
        let _ = terminal_drawer(&t, &d, true);
        let b = AgentFollowBanner {
            active: true,
            task_title: "Refactor".into(),
            highlighted_lines: vec![3],
            ..AgentFollowBanner::default()
        };
        assert!(b.highlights(zeile_core::BufferId(1), 3));
        assert!(!b.highlights(zeile_core::BufferId(1), 4));
        let _ = agent_follow_hud(&t, &b, false);
    }
}
