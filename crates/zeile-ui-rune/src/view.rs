//! The root view: top bar, split panes, sidebar, banners, status bar, overlays.

use rune::tok::{TextStyle, motion};
use rune::{Color, Cx, El, ScrollSpec, Transition, col, el, row, text};
use zeile_core::{
    BufferId, BufferKind, CommandId, KeyAction, KeymapPreset, LanguageId, LineEnding, Mode,
    PromptKind, Severity, SplitAxis, SplitNode, Workspace,
};
use zeile_display::{DiagSeverity, GutterMark};

use crate::graph::{GRAPH_PLUGIN, mini_graph_card};
use crate::host::{ChromeInfo, UiCommand, UiOverlay};
use crate::metrics::{SIDEBAR_W, ZEN_MAX_W, ZEN_MIN_W};
use crate::overlay::{capability_modal, pending_infobox, quit_modal, render_overlay};
use crate::pane::{body_key, render_pane, scroll_key};
use crate::panel::render_document;
use crate::state::UiState;
use crate::terminal::{TERMINAL_DRAWER_H, agent_follow_hud, terminal_drawer};
use crate::theme::Theme;

/// Rune's `view` callback.
pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    s.prune();
    let t = s.theme();
    let chrome = s.host.chrome();
    s.zen.set(chrome.zen_mode);
    let ws = s.host.workspace();
    // Row surfaces size their content (horizontal scroll, Mermaid width) from the last layout.
    for pane in ws.panes() {
        if let Some([w, _]) = cx.layout_size(&scroll_key(pane.id)) {
            s.set_pane_width(pane.id, w);
        }
        if let Some([w, h]) = cx.layout_size(&body_key(pane.id)) {
            s.set_pane_height(pane.id, h);
            s.set_pane_body(pane.id, [w, h]);
        }
    }
    // Before the first layout (and in one-frame headless snapshots), estimate each pane's
    // body from the window size and the split ratios.
    if ws.panes().any(|p| s.pane_body(p.id).is_none()) {
        let (win_w, win_h) = cx.window_size();
        let sidebar = !chrome.zen_mode && !s.host.sidebar().is_empty();
        let top = if chrome.zen_mode || chrome.minimal_mode {
            0.0
        } else {
            43.0
        };
        let status = if chrome.zen_mode { 64.0 } else { 33.0 };
        let drawer = if !chrome.zen_mode && s.host.terminal_drawer().is_some() {
            TERMINAL_DRAWER_H + 8.0
        } else {
            0.0
        };
        let w = win_w - 16.0 - if sidebar { SIDEBAR_W + 8.0 } else { 0.0 };
        let h = win_h - top - status - drawer - 16.0 - if chrome.zen_mode { 0.0 } else { 33.0 };
        let mut sizes = Vec::new();
        estimate_panes(ws.layout().root(), w, h, &mut sizes);
        for (pane, size) in sizes {
            if s.pane_body(pane).is_none() {
                s.set_pane_body(pane, size);
                if s.pane_width(pane).is_none() {
                    s.set_pane_width(pane, size[0]);
                }
            }
        }
    }
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .animate_layout();
    if chrome.zen_mode {
        root = root.child(zen_body(s, &t, &chrome));
    } else {
        // The agent HUD floats over the top-right of the editor canvas, frosted so the
        // code under it stays legible.
        let hud = s
            .host
            .agent_follow()
            .filter(|b| b.active)
            .map(|b| agent_follow_hud(&t, b, s.blink_on()));
        let panes = row()
            .key("panes")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .animate_layout()
            .child(split(s, &t, ws.layout().root()))
            .children(hud);
        let drawer = s.host.terminal_drawer().filter(|d| d.visible);
        let mut body = row()
            .key("body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(8.0)
            .gap(8.0)
            .animate_layout()
            .child(panes);
        if !s.host.sidebar().is_empty() {
            body = body.child(sidebar(s, &t));
        }
        if !chrome.minimal_mode {
            root = root.child(top_bar(s, &t, &chrome));
        }
        if let Some(c) = s.host.conflict() {
            root = root.child(conflict_banner(&t, &c.path));
        }
        root = root.child(body);
        if let Some(d) = drawer {
            root = root.child(
                col()
                    .key("terminal-dock")
                    .w_full()
                    .px(8.0)
                    .pb(8.0)
                    .animate_layout()
                    .child(terminal_drawer(&t, d, s.blink_on())),
            );
        }
        root = root.child(status_bar(s, &t));
    }
    let overlay = s.host.overlay();
    if let Some(o) = overlay {
        root = root.child(render_overlay(&t, o));
    }
    let modal = s.host.capability_prompt().is_some() || s.host.quit_confirm().is_some();
    // The pending-key infobox belongs to the editor; any overlay or modal hides it.
    let hints = ws.pending_hints();
    if !hints.is_empty() && overlay.is_none() && !modal {
        root = root.child(pending_infobox(&t, ws.keymap().pending_label(), &hints));
    }
    if let Some(p) = s.host.capability_prompt() {
        root = root.child(capability_modal(&t, p));
    } else if let Some(q) = s.host.quit_confirm() {
        root = root.child(quit_modal(&t, q));
    }
    root
}

/// Zen mode: only the active pane, centered in a quiet column, with a whisper of chrome.
fn zen_body(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let width = if chrome.zen_width.is_finite() && chrome.zen_width > 0.0 {
        chrome.zen_width
    } else {
        780.0
    }
    .clamp(ZEN_MIN_W, ZEN_MAX_W);
    let mut body = col()
        .key("zen")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .animate_layout();
    // A dirty buffer changed on disk: never hide that decision behind the quiet page.
    if let Some(c) = s.host.conflict() {
        body = body.child(conflict_banner(t, &c.path));
    }
    body = body.child(
        row()
            .key("zen-row")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .justify_center()
            .pt(32.0)
            .pb(32.0)
            .child(
                col()
                    .key("zen-column")
                    .w_full()
                    .max_w(width)
                    .h_full()
                    .min_w(0.0)
                    .min_h(0.0)
                    .child(render_pane(s, t, ws.active_pane_id())),
            ),
    );
    // A floating pill only when there is something to say: the `:` line, or a status toast.
    let message: Option<El> = if let Some(cl) = ws.command_line() {
        let prefix = match cl.kind {
            PromptKind::Command => ":",
            PromptKind::Search => "/",
        };
        Some(
            row()
                .gap(2.0)
                .center_y()
                .child(
                    text(prefix)
                        .font(TextStyle::new(12.5, 800.0).mono())
                        .color(t.accent),
                )
                .child(
                    text(format!("{}▏", cl.input))
                        .font(TextStyle::new(12.5, 500.0).mono())
                        .color(t.text)
                        .nowrap(),
                ),
        )
    } else {
        ws.status().map(|msg| {
            let color = match msg.severity {
                Severity::Info => t.muted,
                Severity::Warning => t.warning,
                Severity::Error => t.error,
            };
            text(msg.text.clone())
                .font(TextStyle::new(11.5, 500.0))
                .color(color)
                .nowrap()
        })
    };
    if let Some(m) = message {
        body = body.child(
            row()
                .pin(Some(0.0), None, Some(0.0), Some(14.0))
                .justify_center()
                .child(
                    row()
                        .key("zen-pill")
                        .px(14.0)
                        .py(6.0)
                        .gap(8.0)
                        .radius(14.0)
                        .center_y()
                        .fill(t.surface.alpha(0.94))
                        .border(1.0, t.border)
                        .transition(Transition::opacity())
                        .child(mode_pill(t, ws.mode(), terminal_focused(s)))
                        .child(m),
                ),
        );
    }
    let mode = match ws.mode() {
        Mode::Normal => "NORMAL",
        Mode::Insert => "INSERT",
        Mode::Select => "SELECT",
        Mode::CommandLine => "COMMAND",
    };
    let hint = if chrome.zen_hint.is_empty() {
        format!("{mode} · Zen")
    } else {
        format!("{mode} · Zen · {}", chrome.zen_hint)
    };
    body.child(
        text(hint)
            .key("zen-hint")
            .pin(None, None, Some(16.0), Some(10.0))
            .font(TextStyle::new(10.5, 500.0))
            .color(t.dim.alpha(0.55))
            .nowrap(),
    )
}

/// Body sizes of the panes under `node` laid out in `w` × `h`, as `split` lays them out.
fn estimate_panes(node: &SplitNode, w: f32, h: f32, out: &mut Vec<(zeile_core::PaneId, [f32; 2])>) {
    match node {
        SplitNode::Leaf(pane) => out.push((*pane, [w.max(1.0), h.max(1.0)])),
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let r = ratio.clamp(0.1, 0.9);
            match axis {
                SplitAxis::Vertical => {
                    let inner = (w - 8.0).max(2.0);
                    estimate_panes(first, inner * r, h, out);
                    estimate_panes(second, inner * (1.0 - r), h, out);
                }
                SplitAxis::Horizontal => {
                    let inner = (h - 8.0).max(2.0);
                    estimate_panes(first, w, inner * r, out);
                    estimate_panes(second, w, inner * (1.0 - r), out);
                }
            }
        }
    }
}

fn split(s: &UiState, t: &Theme, node: &SplitNode) -> El {
    match node {
        SplitNode::Leaf(pane) => render_pane(s, t, *pane),
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let ratio = ratio.clamp(0.1, 0.9);
            let a = split(s, t, first);
            let b = split(s, t, second);
            match axis {
                SplitAxis::Vertical => row()
                    .w_full()
                    .h_full()
                    .gap(8.0)
                    .child(row().grow(ratio).min_w(0.0).h_full().child(a))
                    .child(row().grow(1.0 - ratio).min_w(0.0).h_full().child(b)),
                SplitAxis::Horizontal => col()
                    .w_full()
                    .h_full()
                    .gap(8.0)
                    .child(col().grow(ratio).min_h(0.0).w_full().child(a))
                    .child(col().grow(1.0 - ratio).min_h(0.0).w_full().child(b)),
            }
        }
    }
}

/// Whether keys go to the terminal drawer's prompt rather than the editor.
fn terminal_focused(s: &UiState) -> bool {
    s.host
        .terminal_drawer()
        .is_some_and(|d| d.visible && d.focused)
}

/// The bottom-left mode pill; `TERMINAL` while the drawer has the keyboard.
fn mode_pill(t: &Theme, mode: Mode, terminal: bool) -> El {
    let (label, color, on) = match mode {
        _ if terminal => ("TERMINAL", t.success, t.on_success),
        Mode::Normal => ("NORMAL", t.accent, t.on_accent),
        Mode::Insert => ("INSERT", t.success, t.on_success),
        Mode::Select => ("SELECT", t.warning, t.on_warning),
        Mode::CommandLine => ("COMMAND", t.keyword, t.on_keyword),
    };
    el().key("mode-pill")
        .px(10.0)
        .py(3.0)
        .radius(6.0)
        .fill(color)
        .motion(motion::SNAPPY)
        .child(
            text(label)
                .font(TextStyle::new(11.0, 800.0))
                .color(on)
                .nowrap(),
        )
}

fn bar_button(t: &Theme, key: &str, label: &str, active: bool, cmd: UiCommand) -> El {
    el().key(key.to_owned())
        .px(9.0)
        .py(4.0)
        .radius(6.0)
        .fill(if active {
            t.accent.alpha(0.16)
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if active {
                t.accent.alpha(0.7)
            } else {
                t.border
            },
        )
        .hover_fill(t.surface_alt)
        .motion(motion::SNAPPY)
        .press_scale(0.96)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(11.5, 550.0))
                .color(if active { t.accent } else { t.text })
                .nowrap(),
        )
}

fn top_bar(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let open = |name: &str| chrome.open_plugins.iter().any(|p| p == name);
    let projection = ws.active_pane().projection;
    let rich = projection != zeile_core::ProjectionKind::Code;
    let org = ws
        .active_document()
        .is_some_and(|d| d.language() == LanguageId::Org);
    let graph_open = ws.panes().any(|p| {
        matches!(ws.buffer(p.buffer_id), Some(BufferKind::Panel(panel)) if panel.plugin_id == GRAPH_PLUGIN)
    });
    let left = row()
        .center_y()
        .gap(10.0)
        .min_w(0.0)
        .child(
            el().key("brand-mark")
                .size(18.0, 18.0)
                .radius(5.0)
                .fill(t.accent)
                .items_center()
                .justify_center()
                .child(
                    text("z")
                        .font(TextStyle::new(12.0, 850.0))
                        .color(t.on_accent),
                ),
        )
        .child(
            text("zeile")
                .font(TextStyle::new(14.0, 750.0))
                .color(t.text),
        )
        .children(project_label(&chrome.project).map(|p| {
            text(p.to_owned())
                .font(TextStyle::new(12.5, 450.0))
                .color(t.muted)
                .min_w(0.0)
                .truncate()
        }));
    let right = row()
        .center_y()
        .gap(5.0)
        .child(bar_button(
            t,
            "btn-projection",
            match (rich, org) {
                (false, _) => "Code",
                (true, true) => "Rich Org",
                (true, false) => "Rich MD",
            },
            rich,
            UiCommand::ToggleProjection,
        ))
        .child(el().w(1.0).h(16.0).mx(3.0).fill(t.border))
        .child(bar_button(
            t,
            "btn-outline",
            "Outline",
            open("outline"),
            UiCommand::OpenPluginBuffer("outline".into()),
        ))
        .child(bar_button(
            t,
            "btn-diagnostics",
            "Diagnostics",
            open("diagnostics"),
            UiCommand::OpenPluginBuffer("diagnostics".into()),
        ))
        .child(bar_button(
            t,
            "btn-git",
            "Git",
            open("git_status"),
            UiCommand::OpenPluginBuffer("git_status".into()),
        ))
        .child(el().w(1.0).h(16.0).mx(3.0).fill(t.border))
        .child(bar_button(
            t,
            "btn-agenda",
            "Agenda",
            open("org_mode"),
            UiCommand::OpenOrgAgenda,
        ))
        .child(bar_button(
            t,
            "btn-graph",
            "Graph",
            graph_open,
            UiCommand::OpenVaultGraph,
        ))
        .child(el().w(1.0).h(16.0).mx(3.0).fill(t.border))
        // The workbench: terminal, agents, and projects. Wrapped and the plugin manager
        // live one keystroke away in the palette.
        .child(bar_button(
            t,
            "btn-terminal",
            "Terminal",
            chrome.terminal_visible,
            UiCommand::ToggleTerminal,
        ))
        .child(bar_button(
            t,
            "btn-agent",
            if chrome.agent_following {
                "● Agent"
            } else {
                "Agent"
            },
            open("agent_studio") || chrome.agent_following,
            UiCommand::ToggleAgentMode,
        ))
        .child(bar_button(
            t,
            "btn-projects",
            "Projects",
            open("projects"),
            UiCommand::OpenProjects,
        ))
        .child(el().w(1.0).h(16.0).mx(3.0).fill(t.border))
        .child(bar_button(
            t,
            "btn-zen",
            "Zen",
            chrome.zen_mode,
            UiCommand::ToggleZen,
        ))
        .child(bar_button(
            t,
            "btn-inspect",
            "Inspect",
            open("inspector"),
            UiCommand::OpenInspector,
        ))
        .child(bar_button(
            t,
            "btn-palette",
            "Palette",
            matches!(s.host.overlay(), Some(UiOverlay::Picker(_))),
            UiCommand::OpenCommandPalette,
        ));
    col()
        .key("top-bar-wrap")
        .w_full()
        .child(
            row()
                .key("top-bar")
                .w_full()
                .h(42.0)
                .px(14.0)
                .gap(12.0)
                .center_y()
                .justify_between()
                .fill(t.surface)
                .child(left)
                .child(right),
        )
        .child(el().w_full().h(1.0).fill(t.border))
}

fn conflict_banner(t: &Theme, path: &str) -> El {
    let button = |key: &str, label: &str, primary: bool, reload: bool| {
        el().key(key.to_owned())
            .px(10.0)
            .py(4.0)
            .radius(6.0)
            .fill(if primary { t.warning } else { t.surface_alt })
            .border(1.0, if primary { t.warning } else { t.border })
            .press_scale(0.96)
            .on_press(move |s: &mut UiState| {
                s.host.command(UiCommand::ConflictDecision {
                    reload_from_disk: reload,
                });
            })
            .child(
                text(label)
                    .font(TextStyle::new(11.5, 650.0))
                    .color(if primary { t.on_warning } else { t.text }),
            )
    };
    row()
        .key("conflict-banner")
        .w_full()
        .px(14.0)
        .py(7.0)
        .gap(10.0)
        .center_y()
        .fill(t.warning.alpha(0.14))
        .transition(Transition::opacity())
        .child(
            text(format!(
                "⚠  {path} changed on disk while you have unsaved edits"
            ))
            .font(TextStyle::new(12.5, 550.0))
            .color(t.warning)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        )
        .child(button("conflict-reload", "Reload from Disk", true, true))
        .child(button("conflict-keep", "Keep Mine", false, false))
}

fn sidebar(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let graph_open = ws.panes().any(|p| {
        matches!(ws.buffer(p.buffer_id), Some(BufferKind::Panel(panel)) if panel.plugin_id == GRAPH_PLUGIN)
    });
    let mut panels = col().w_full().gap(18.0);
    for p in s.host.sidebar() {
        let mut panel = col().key(format!("sidebar-{}", p.plugin)).w_full().gap(8.0);
        if p.plugin == GRAPH_PLUGIN && p.document.has_graph() && !graph_open {
            panel = panel.child(mini_graph_card(s, t, &p.document, SIDEBAR_W - 28.0));
        }
        panels = panels.child(panel.child(render_document(t, &p.plugin, &p.document)));
    }
    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .min_w(SIDEBAR_W)
        .h_full()
        .padding(14.0)
        .radius(8.0)
        .fill(t.surface)
        .border(1.0, t.border)
        .clip_rounded(8.0)
        .scroll(ScrollSpec::default())
        .animate_layout()
        .transition(Transition::opacity())
        .child(panels)
}

/// A small rounded pill for the status bar.
fn status_pill(t: &Theme, key: &str) -> El {
    row()
        .key(key.to_owned())
        .px(8.0)
        .py(2.0)
        .gap(5.0)
        .radius(6.0)
        .center_y()
        .fill(t.surface_alt)
        .border(1.0, t.border)
}

fn pill_text(t: &Theme, label: impl Into<String>, color: rune::Color) -> El {
    let _ = t;
    text(label.into())
        .font(TextStyle::new(11.0, 600.0).mono())
        .color(color)
        .nowrap()
}

/// The display name of a language for the status bar.
fn language_name(lang: LanguageId) -> &'static str {
    lang.display_name()
}

/// Git gutter totals of a buffer: added, modified, deleted lines.
fn gutter_counts(s: &UiState, buffer: BufferId) -> (usize, usize, usize) {
    let Some(deco) = s.host.decorations(buffer) else {
        return (0, 0, 0);
    };
    deco.gutter_by_line
        .values()
        .fold((0, 0, 0), |(a, m, d), mark| match mark {
            GutterMark::Added => (a + 1, m, d),
            GutterMark::Modified => (a, m + 1, d),
            GutterMark::Deleted => (a, m, d + 1),
            GutterMark::None => (a, m, d),
        })
}

/// Diagnostic totals of a buffer: errors and warnings.
fn diagnostic_counts(s: &UiState, buffer: BufferId) -> (usize, usize) {
    let Some(deco) = s.host.decorations(buffer) else {
        return (0, 0);
    };
    deco.diagnostics_by_line
        .values()
        .flatten()
        .fold((0, 0), |(e, w), d| match d.severity {
            DiagSeverity::Error => (e + 1, w),
            DiagSeverity::Warning => (e, w + 1),
            _ => (e, w),
        })
}

fn status_left(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let preset = ws.keymap().preset();
    let pane = ws.active_pane();
    let buffer = ws.buffer(pane.buffer_id);
    let mut left = row()
        .key("status-left")
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(mode_pill(t, ws.mode(), terminal_focused(s)))
        .child(
            el().key("keymap-badge")
                .px(7.0)
                .py(2.5)
                .radius(6.0)
                .border(1.0, t.accent.alpha(0.55))
                .fill(t.accent.alpha(0.1))
                .hover_fill(t.accent.alpha(0.2))
                .press_scale(0.95)
                .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenKeymapPicker))
                .child(
                    text(preset.badge())
                        .font(TextStyle::new(10.5, 800.0))
                        .color(t.accent)
                        .nowrap(),
                ),
        );
    if let Some(b) = buffer {
        let dirty = b.as_text_document().is_some_and(|d| d.is_modified());
        left = left.child(
            row()
                .key("status-file")
                .gap(4.0)
                .center_y()
                .min_w(0.0)
                .shrink()
                .child(
                    text(b.title())
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                )
                .children(dirty.then(|| {
                    text("●")
                        .key("status-dirty")
                        .font(TextStyle::new(10.0, 700.0))
                        .color(t.warning)
                })),
        );
    }
    let (added, modified, deleted) = gutter_counts(s, pane.buffer_id);
    if added + modified + deleted > 0 {
        let mut pill = status_pill(t, "status-git");
        if added > 0 {
            pill = pill.child(pill_text(t, format!("+{added}"), t.success));
        }
        if modified > 0 {
            pill = pill.child(pill_text(t, format!("~{modified}"), t.warning));
        }
        if deleted > 0 {
            pill = pill.child(pill_text(t, format!("-{deleted}"), t.error));
        }
        left = left.child(pill);
    }
    let (errors, warnings) = diagnostic_counts(s, pane.buffer_id);
    if errors + warnings > 0 {
        left = left.child(
            status_pill(t, "status-diagnostics")
                .child(pill_text(
                    t,
                    format!("● {errors}"),
                    if errors > 0 { t.error } else { t.muted },
                ))
                .child(pill_text(
                    t,
                    format!("▲ {warnings}"),
                    if warnings > 0 { t.warning } else { t.muted },
                )),
        );
    }
    let message: El = if let Some(cl) = ws.command_line() {
        let prefix = match cl.kind {
            PromptKind::Command => ":",
            PromptKind::Search => "/",
        };
        row()
            .key("command-line")
            .gap(2.0)
            .center_y()
            .min_w(0.0)
            .child(
                text(prefix)
                    .font(TextStyle::new(12.5, 800.0).mono())
                    .color(t.accent),
            )
            .child(
                text(format!("{}▏", cl.input))
                    .font(TextStyle::new(12.5, 500.0).mono())
                    .color(t.text)
                    .min_w(0.0)
                    .truncate(),
            )
    } else if let Some(msg) = ws.status() {
        let color = match msg.severity {
            Severity::Info => t.muted,
            Severity::Warning => t.warning,
            Severity::Error => t.error,
        };
        text(msg.text.clone())
            .key("status-message")
            .font(TextStyle::new(11.5, 500.0))
            .color(color)
            .min_w(0.0)
            .truncate()
    } else {
        text(idle_hint(ws))
            .font(TextStyle::new(11.0, 400.0))
            .color(t.dim)
            .min_w(0.0)
            .truncate()
    };
    left.child(row().grow(1.0).min_w(0.0).pl(4.0).child(message))
}

/// The live chord for `cmd` in the active keymap home's resting mode, as the home writes
/// it (`space f`, `C-x C-f`, `SPC f f`). Doom prefers its leader tree over `M-x` shortcuts,
/// and plain letter chords win over punctuation or shifted ones.
pub(crate) fn hint_keys(ws: &Workspace, cmd: CommandId) -> Option<String> {
    let km = ws.keymap();
    let preset = km.preset();
    let action = KeyAction::Command(cmd);
    let prefer_leader = preset == KeymapPreset::Doom;
    let keys = km
        .bindings(ws.resting_mode())
        .into_iter()
        .filter(|(_, a)| *a == action)
        .map(|(keys, _)| {
            let text = km.format_keys(&keys);
            let leader = text == "space" || text.starts_with("space ");
            // `SPC f f` teaches more than `SPC .`: prefer chords of letters and digits.
            let mnemonic = text.split(' ').enumerate().all(|(i, k)| {
                if k == "space" {
                    i == 0
                } else {
                    // Shifted chords (`C-S-p`) are harder to read and type than a leader.
                    !k.contains("S-") && k.chars().last().is_some_and(char::is_alphanumeric)
                }
            });
            (
                prefer_leader && !leader,
                !mnemonic,
                keys.len(),
                text.len(),
                text,
            )
        })
        .min()
        .map(|(.., text)| text)?;
    Some(if preset.uses_meta_notation() {
        keys.split(' ')
            .map(|k| if k == "space" { "SPC" } else { k })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        keys
    })
}

/// The status bar's idle hint, built from the live bindings so every keymap home (and any
/// `config.mr` override) shows chords that really work.
pub(crate) fn idle_hint(ws: &Workspace) -> String {
    [
        (CommandId::OpenFilePicker, "files"),
        (CommandId::OpenCommandPalette, "palette"),
        (CommandId::OpenThemePicker, "themes"),
    ]
    .into_iter()
    .filter_map(|(cmd, what)| hint_keys(ws, cmd).map(|keys| format!("{keys} {what}")))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// The project label beside the `zeile` wordmark, unless it would only repeat it.
pub(crate) fn project_label(project: &str) -> Option<&str> {
    let p = project.trim();
    (!p.is_empty() && !p.eq_ignore_ascii_case("zeile")).then_some(p)
}

fn status_right(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let chrome = s.host.chrome();
    let mut right = row().key("status-right").center_y().gap(10.0);
    right = right.child(
        row()
            .key("theme-badge")
            .px(8.0)
            .py(2.5)
            .gap(6.0)
            .radius(6.0)
            .center_y()
            .fill(t.surface_alt)
            .border(1.0, t.border)
            .hover_fill(t.selection_secondary)
            .press_scale(0.95)
            .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenThemePicker))
            .child(el().size(8.0, 8.0).radius(4.0).fill(t.accent))
            .child(
                text(if chrome.theme_name.is_empty() {
                    "Theme".to_owned()
                } else {
                    chrome.theme_name.clone()
                })
                .font(TextStyle::new(11.0, 600.0))
                .color(t.text)
                .nowrap(),
            ),
    );
    if let Some(tel) = &chrome.telemetry {
        right = right.child(
            row()
                .key("status-telemetry")
                .gap(5.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(
                    text(format!(
                        "morrow {} {}µs · {}",
                        tel.plugin,
                        tel.duration_us,
                        compact(tel.fuel)
                    ))
                    .font(TextStyle::new(11.0, 500.0).mono())
                    .color(t.muted)
                    .nowrap(),
                ),
        );
    }
    if let Some(lsp) = &chrome.lsp_status {
        right = right.child(
            text(lsp.clone())
                .font(TextStyle::new(11.0, 500.0))
                .color(t.muted)
                .nowrap(),
        );
    }
    let pane = ws.active_pane();
    match ws.buffer(pane.buffer_id) {
        Some(BufferKind::Text(doc)) => {
            let txt = doc.text();
            let eol = match txt.line_ending() {
                LineEnding::Lf => "LF",
                LineEnding::CrLf => "CRLF",
                LineEnding::Cr => "CR",
            };
            right = right.child(
                text(format!("{} · UTF-8 {eol}", language_name(doc.language())))
                    .key("status-language")
                    .font(TextStyle::new(11.0, 500.0))
                    .color(t.muted)
                    .nowrap(),
            );
            // In Insert mode the caret is the head (the insertion point), not the block cursor.
            let sel = pane.selections.primary();
            let cursor = if ws.mode() == Mode::Insert {
                sel.head
            } else {
                sel.cursor(txt)
            };
            let (line, col) = txt.line_col_bytes(cursor);
            let lines = txt.line_count().max(1);
            let pct = ((line.0 + 1) * 100 / lines).min(100);
            let sels = pane.selections.len();
            right = right.child(
                text(format!(
                    "Ln {}, Col {} · {pct}%{}",
                    line.0 + 1,
                    col + 1,
                    if sels > 1 {
                        format!(" · {sels} cursors")
                    } else {
                        String::new()
                    }
                ))
                .key("status-position")
                .font(TextStyle::new(11.5, 550.0).mono())
                .color(t.text)
                .nowrap(),
            );
        }
        // The pane header already names the plugin; only add it when the telemetry next
        // to it is about a different plugin.
        Some(BufferKind::Generated(g))
            if chrome
                .telemetry
                .as_ref()
                .is_none_or(|tel| tel.plugin != g.plugin_id()) =>
        {
            right = right.child(
                text(format!("morrow · {}", g.plugin_id()))
                    .font(TextStyle::new(11.0, 500.0))
                    .color(t.muted)
                    .nowrap(),
            );
        }
        _ => {}
    }
    right
}

fn status_bar(s: &UiState, t: &Theme) -> El {
    col()
        .key("status-wrap")
        .w_full()
        .child(el().w_full().h(1.0).fill(t.border))
        .child(
            row()
                .key("status-bar")
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(12.0)
                .center_y()
                .justify_between()
                .fill(t.surface)
                .child(status_left(s, t))
                .child(status_right(s, t)),
        )
}

fn compact(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::{CommandId, Keymap, KeymapPreset, Workspace};

    fn ws_with(preset: KeymapPreset) -> Workspace {
        let mut ws = Workspace::new();
        ws.set_keymap(Keymap::for_preset(preset));
        ws
    }

    #[test]
    fn idle_hints_follow_the_keymap_home() {
        assert_eq!(
            super::idle_hint(&ws_with(KeymapPreset::Emacs)),
            "C-x C-f files · M-x palette · C-h t themes"
        );
        assert_eq!(
            super::idle_hint(&ws_with(KeymapPreset::Doom)),
            "SPC f f files · SPC : palette · SPC h t themes"
        );
        assert_eq!(
            super::hint_keys(&ws_with(KeymapPreset::Neovim), CommandId::OpenFilePicker).as_deref(),
            Some("C-p")
        );
        assert_eq!(
            super::idle_hint(&ws_with(KeymapPreset::Helix)),
            "space f files · space p palette · space t t themes"
        );
        assert_eq!(
            super::idle_hint(&ws_with(KeymapPreset::Neovim)),
            "C-p files · space p palette · space t t themes"
        );
    }

    #[test]
    fn the_project_label_never_repeats_the_wordmark() {
        assert_eq!(super::project_label("zeile"), None);
        assert_eq!(super::project_label("Zeile"), None);
        assert_eq!(super::project_label(""), None);
        assert_eq!(super::project_label("hub"), Some("hub"));
    }

    #[test]
    fn compact_numbers() {
        assert_eq!(super::compact(950), "950");
        assert_eq!(super::compact(41_250), "41.2k");
        assert_eq!(super::compact(3_400_000), "3.4M");
    }
}
