//! The root view: top bar, split panes, sidebar, banners, status bar, overlays.

use rune::tok::{TextStyle, motion};
use rune::{Cx, El, ScrollSpec, Transition, col, el, row, text};
use zeile_core::{BufferKind, Mode, PromptKind, Severity, SplitAxis, SplitNode};

use crate::host::UiCommand;
use crate::metrics::SIDEBAR_W;
use crate::overlay::{capability_modal, pending_infobox, quit_modal, render_overlay};
use crate::pane::{render_pane, scroll_key};
use crate::panel::render_document;
use crate::state::UiState;
use crate::theme::Theme;

/// Rune's `view` callback.
pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    s.prune();
    let t = s.theme();
    let ws = s.host.workspace();
    // Row surfaces size their content (horizontal scroll, Mermaid width) from the last layout.
    for pane in ws.panes() {
        if let Some([w, _]) = cx.layout_size(&scroll_key(pane.id)) {
            s.set_pane_width(pane.id, w);
        }
    }
    let panes = row()
        .key("panes")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(split(s, &t, ws.layout().root()));
    let mut body = row()
        .key("body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .gap(8.0)
        .child(panes);
    if !s.host.sidebar().is_empty() {
        body = body.child(sidebar(s, &t));
    }
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(top_bar(s, &t));
    if let Some(c) = s.host.conflict() {
        root = root.child(conflict_banner(&t, &c.path));
    }
    root = root.child(body).child(status_bar(s, &t));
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

fn mode_pill(t: &Theme, mode: Mode) -> El {
    let (label, color) = match mode {
        Mode::Normal => ("NORMAL", t.accent),
        Mode::Insert => ("INSERT", t.success),
        Mode::Select => ("SELECT", t.warning),
        Mode::CommandLine => ("CMD", t.keyword),
    };
    el().key("mode-pill")
        .px(9.0)
        .py(3.0)
        .radius(6.0)
        .fill(color)
        .motion(motion::SNAPPY)
        .child(text(label).font(TextStyle::new(11.0, 800.0)).color(t.bg))
}

fn bar_button(t: &Theme, key: &str, label: &str, active: bool, cmd: UiCommand) -> El {
    el().key(key.to_owned())
        .px(9.0)
        .py(4.0)
        .radius(6.0)
        .fill(if active {
            t.accent.alpha(0.18)
        } else {
            t.surface_alt
        })
        .border(1.0, if active { t.accent } else { t.border })
        .motion(motion::SNAPPY)
        .press_scale(0.96)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(11.5, 550.0))
                .color(if active { t.accent } else { t.text }),
        )
}

fn top_bar(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let chrome = s.host.chrome();
    let open = |name: &str| chrome.open_plugins.iter().any(|p| p == name);
    let rich = ws.active_pane().projection != zeile_core::ProjectionKind::Code;
    let left = row()
        .center_y()
        .gap(10.0)
        .child(mode_pill(t, ws.mode()))
        .child(
            text("Zeile")
                .font(TextStyle::new(14.0, 750.0))
                .color(t.text),
        )
        .child(
            text(chrome.project.clone())
                .font(TextStyle::new(12.5, 450.0))
                .color(t.muted),
        );
    let right = row()
        .center_y()
        .gap(6.0)
        .child(bar_button(
            t,
            "btn-projection",
            if rich { "Rich MD" } else { "Code" },
            rich,
            UiCommand::ToggleProjection,
        ))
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
        .child(bar_button(
            t,
            "btn-files",
            "Files",
            false,
            UiCommand::OpenFilePicker,
        ))
        .child(bar_button(
            t,
            "btn-search",
            "Search",
            false,
            UiCommand::OpenGlobalSearch,
        ))
        .child(bar_button(
            t,
            "btn-palette",
            "Palette",
            false,
            UiCommand::OpenCommandPalette,
        ))
        .child(bar_button(
            t,
            "btn-reload",
            "Reload",
            false,
            UiCommand::ReloadPlugins,
        ));
    col()
        .key("top-bar-wrap")
        .w_full()
        .child(
            row()
                .key("top-bar")
                .w_full()
                .h(44.0)
                .px(14.0)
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
                    .color(if primary { t.bg } else { t.text }),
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
    let mut panels = col().w_full().gap(18.0);
    for p in s.host.sidebar() {
        panels = panels.child(
            col()
                .key(format!("sidebar-{}", p.plugin))
                .w_full()
                .gap(8.0)
                .child(render_document(t, &p.plugin, &p.document)),
        );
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
        .transition(Transition::opacity())
        .child(panels)
}

fn status_bar(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let chrome = s.host.chrome();
    let left: El = if let Some(cl) = ws.command_line() {
        let prefix = match cl.kind {
            PromptKind::Command => ":",
            PromptKind::Search => "/",
        };
        row()
            .key("command-line")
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
                    .color(t.text),
            )
    } else if let Some(msg) = ws.status() {
        let color = match msg.severity {
            Severity::Info => t.text,
            Severity::Warning => t.warning,
            Severity::Error => t.error,
        };
        text(msg.text.clone())
            .key("status-message")
            .font(TextStyle::new(12.0, 500.0))
            .color(color)
            .truncate()
    } else {
        text("space f files · space / search · space p palette · : command")
            .font(TextStyle::new(11.5, 400.0))
            .color(t.dim)
    };
    let mut right = row().center_y().gap(14.0);
    if let Some(tel) = &chrome.telemetry {
        right = right.child(
            row()
                .gap(5.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(
                    text(format!(
                        "morrow {} {}µs · {} fuel",
                        tel.plugin,
                        tel.duration_us,
                        compact(tel.fuel)
                    ))
                    .font(TextStyle::new(11.0, 500.0).mono())
                    .color(t.muted),
                ),
        );
    }
    if let Some(lsp) = &chrome.lsp_status {
        right = right.child(
            text(lsp.clone())
                .font(TextStyle::new(11.0, 500.0))
                .color(t.muted),
        );
    }
    let pane = ws.active_pane();
    if let Some(txt) = ws.buffer(pane.buffer_id).and_then(BufferKind::text) {
        // In Insert mode the caret is the head (the insertion point), not the block cursor.
        let sel = pane.selections.primary();
        let cursor = if ws.mode() == Mode::Insert {
            sel.head
        } else {
            sel.cursor(txt)
        };
        let (line, col) = txt.line_col_bytes(cursor);
        let sels = pane.selections.len();
        right = right.child(
            text(format!(
                "Ln {}, Col {} / {} lines{}",
                line.0 + 1,
                col + 1,
                txt.line_count(),
                if sels > 1 {
                    format!(" · {sels} cursors")
                } else {
                    String::new()
                }
            ))
            .font(TextStyle::new(11.5, 500.0).mono())
            .color(t.text),
        );
    }
    col()
        .key("status-wrap")
        .w_full()
        .child(el().w_full().h(1.0).fill(t.border))
        .child(
            row()
                .key("status-bar")
                .w_full()
                .h(30.0)
                .px(14.0)
                .gap(12.0)
                .center_y()
                .justify_between()
                .fill(t.surface)
                .child(row().grow(1.0).min_w(0.0).child(left))
                .child(right),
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
    #[test]
    fn compact_numbers() {
        assert_eq!(super::compact(950), "950");
        assert_eq!(super::compact(41_250), "41.2k");
        assert_eq!(super::compact(3_400_000), "3.4M");
    }
}
