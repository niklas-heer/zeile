//! The bottom terminal drawer and the live agent-follow HUD.
//!
//! Both are plain data the host fills (the controller maps `zeile-services` terminals and
//! agent tasks into them), so this crate stays independent of the services.

use rune::tok::TextStyle;
use rune::{Color, Cursor, Drag, El, Phase, Span, Transition, Tx, col, el, row, text};
use zeile_core::{KeyInput, LogicalKey};
use zeile_protocol::Part;

use crate::host::UiCommand;
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::style::paint;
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

fn terminal_line(t: &Theme, fg: Color, idx: usize, line: &TerminalDrawerLine) -> El {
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
    .color(fg)
    .spans(spans)
    .w_full()
    .min_w(0.0)
    .nowrap()
    .truncate()
}

/// A quiet icon control in the drawer header, labeled and with a tooltip.
fn header_button(t: &Theme, key: &str, icon_name: &str, label: &str, cmd: UiCommand) -> El {
    motion::quick(
        el().key(key.to_owned())
            .size(24.0, 22.0)
            .radius(5.0)
            .center()
            .hover_fill(t.raised)
            .press_scale(0.94)
            .label(label.to_owned())
            .help(label.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(icon_name, 13.0, t.muted)),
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
pub(crate) fn terminal_drawer(t: &Theme, d: &TerminalDrawer, now_blink: bool, height: f32) -> El {
    let style = t.part(Part::Terminal);
    let term_fg = style.fg.map(paint).unwrap_or(t.text);
    let term_bg = style.bg.map(paint).unwrap_or(t.code_bg);
    let scroll_px = style.pad_x.map_or(14.0, f32::from);
    let scroll_py = style.pad_y.map(f32::from);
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
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .child(icons::glyph("terminal", 13.0, t.muted))
        .child(
            text(title)
                .key("term-title")
                .font(TextStyle::new(12.0, 600.0))
                .color(t.muted)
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
            "rotate-ccw",
            "Clear",
            UiCommand::TerminalClear,
        ))
        .child(header_button(
            t,
            "term-kill",
            "circle-x",
            "Kill",
            UiCommand::TerminalKill,
        ))
        .child(header_button(
            t,
            "term-close",
            "chevron-down",
            "Close",
            UiCommand::ToggleTerminal,
        ));
    let start = snap.lines.len().saturating_sub(VISIBLE_LINES);
    let mut scroll = col()
        .key("term-scrollback")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(scroll_px)
        .pt(scroll_py.unwrap_or(6.0))
        .gap(1.0)
        .clip_x()
        .justify_end();
    if let Some(pb) = scroll_py {
        scroll = scroll.pb(pb);
    }
    if snap.lines.is_empty() {
        scroll = scroll.child(
            text("No output yet. Type a command below and press Enter.")
                .font(TextStyle::new(12.0, 400.0))
                .color(t.dim),
        );
    }
    for (i, line) in snap.lines.iter().enumerate().skip(start) {
        scroll = scroll.child(terminal_line(t, term_fg, i, line));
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
        .px(style.pad_x.map_or(12.0, f32::from))
        .gap(8.0)
        .center_y()
        .fill(if d.focused {
            t.accent_soft
        } else {
            Color::TRANSPARENT
        })
        .child(
            text("$")
                .font(TextStyle::new(12.5, 800.0).mono())
                .color(if d.focused { t.caret } else { t.dim }),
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
                term_fg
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
    // A grab strip on the drawer's top edge resizes it.
    let handle = row()
        .key("term-resize")
        .w_full()
        .h(6.0)
        .justify_center()
        .center_y()
        .cursor(Cursor::ResizeRow)
        .hover_fill(t.accent_soft)
        .label("Resize terminal")
        .on_drag(|s: &mut UiState, g: &mut Drag, _tx: &mut Tx| {
            if g.phase == Phase::Down {
                g.data = s.drawer_h;
                return;
            }
            if g.cancelled() {
                s.set_drawer_h(g.data);
                return;
            }
            s.set_drawer_h(g.data - g.dy);
        })
        .child(el().w(36.0).h(3.0).radius(1.5).fill(t.hairline_strong));
    motion::reflow(
        col()
            .key("terminal-drawer")
            .w_full()
            .h(height)
            .min_h(height)
            .fill(term_bg)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
            .animate_layout()
            .transition(Transition::opacity().combined(Transition::offset(0.0, 12.0)))
            .on_background_press(|s: &mut UiState| s.host.command(UiCommand::FocusTerminal))
            .child(handle)
            .child(header)
            .child(scroll)
            .children(pills)
            .child(el().w_full().h(1.0).fill(t.hairline))
            .child(prompt),
    )
}

/// The frosted capsule at the bottom center of the editor canvas while following an agent,
/// lit with the agent's violet.
pub(crate) fn agent_follow_hud(t: &Theme, b: &AgentFollowBanner, pulse: bool) -> El {
    let violet = t.agent;
    let mut pill = row()
        .key("agent-hud")
        .h(34.0)
        .pl(12.0)
        .pr(5.0)
        .gap(8.0)
        .radius(17.0)
        .center_y()
        .fill(t.float.alpha(if t.dark { 0.8 } else { 0.86 }))
        .backdrop_blur(20.0)
        .border(1.0, violet.alpha(0.45))
        .shadow(12.0, 30.0, t.shadow)
        .shadow(0.0, 18.0, violet.alpha(0.18));
    pill = motion::pop_in(pill)
        .child(
            el().key("agent-hud-dot")
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(if pulse { violet } else { violet.alpha(0.6) })
                .shadow(0.0, 8.0, violet.alpha(0.6)),
        )
        .child(
            el().size(20.0, 20.0)
                .radius(10.0)
                .center()
                .fill(violet)
                .child(icons::glyph("bot", 12.0, t.on_agent)),
        )
        .child(
            text(if b.agent_name.is_empty() {
                "Agent".to_owned()
            } else {
                b.agent_name.clone()
            })
            .font(TextStyle::new(11.5, 700.0))
            .color(t.text)
            .nowrap(),
        );
    let dot = || text("·").font(TextStyle::new(11.5, 700.0)).color(t.dim);
    if !b.task_title.is_empty() {
        pill = pill.child(dot()).child(
            text(b.task_title.clone())
                .key("agent-hud-task")
                .font(TextStyle::new(11.5, 550.0))
                .color(t.text)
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
    pill.child(
        row()
            .key("agent-hud-pause")
            .h(24.0)
            .px(9.0)
            .gap(5.0)
            .radius(12.0)
            .center_y()
            .fill(t.raised)
            .border(1.0, t.hairline_strong)
            .hover_fill(t.float)
            .press_scale(0.95)
            .label("Pause follow")
            .on_press(|s: &mut UiState| s.host.command(UiCommand::ToggleAgentFollow))
            .child(icons::glyph("pause", 11.0, t.muted))
            .child(
                text("Pause")
                    .font(TextStyle::new(10.5, 650.0))
                    .color(t.text)
                    .nowrap(),
            ),
    )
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
        let _ = terminal_drawer(&t, &d, true, TERMINAL_DRAWER_H);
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
