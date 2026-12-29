//! The root view: command strip, flush split panes, sidebar rail, drawer, status line,
//! overlays, toasts.

use rune::tok::TextStyle;
use rune::{Color, Cursor, Cx, Drag, El, Phase, ScrollSpec, Transition, Tx, col, el, row, text};
use zeile_core::{BufferKind, CommandId, Mode, Severity, SplitAxis, SplitNode};
use zeile_protocol::{BarPosition, PanelLayout, Part, PartState};

use crate::agent_studio::{agent_studio, question_sheet, watch_question};
use crate::chrome::command_strip;
use crate::consent::{Kind, has_more};
use crate::git_workbench::{discard_question, git_workbench};
use crate::graph::{GRAPH_PLUGIN, mini_graph_card};
use crate::host::{ChromeInfo, ConflictBanner, UiCommand};
use crate::icons;
use crate::live;
use crate::metrics::{Bars, RULER_W, ZEN_MAX_W, ZEN_MIN_W, pane_chrome_h, pane_inset, strip_h};
use crate::motion;
use crate::overlay::{capability_modal, quit_modal, render_overlay, whichkey_sheet};
use crate::pane::{body_key, render_pane, scroll_key};
use crate::panel::{CanvasChrome, render_canvas_with_chrome, render_document_with_inputs};
use crate::settings::settings_studio;
use crate::start::start_page;
use crate::state::UiState;
use crate::status::{mode_pill, status_line, terminal_focused};
use crate::style::{Dress, Wear, paint};
use crate::terminal::{agent_follow_hud, terminal_drawer};
use crate::theme::Theme;
use crate::toast::toast_stack;

/// Rune's `view` callback.
pub(crate) fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    s.prune();
    crate::swell::begin(s, cx);
    s.window.set(cx.window_size());
    s.panel_inputs.begin_frame();
    s.popup_row.replace(None);
    crate::asked::begin_frame(s);
    s.focus_zones.borrow_mut().clear();
    s.refresh_metrics();
    crate::live::keep_focus(s, cx);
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
    let canvas_panel = s
        .host
        .sidebar()
        .iter()
        .find(|p| p.document.panel_layout() == PanelLayout::Canvas);
    // What docks shares the body with the panes: the window without its bars. The layout of
    // the last frame has another size while someone resizes the window.
    let (win_w, win_h) = cx.window_size();
    let heights = Bars::of(&t, chrome.compact_chrome);
    let body = {
        let bars = ChromeBars::of(&chrome, ws.command_line().is_some());
        let top = if chrome.zen_mode || bars.toolbar.is_none() {
            0.0
        } else {
            heights.strip
        };
        let status = if chrome.zen_mode {
            64.0
        } else if bars.status.is_some() {
            heights.status
        } else {
            0.0
        };
        let terminal = s.host.terminal_drawer().filter(|d| d.visible);
        let terminal = terminal.filter(|_| !chrome.zen_mode);
        // One line of text, so its height does not follow the window.
        let conflict = s.host.conflict().filter(|_| !chrome.zen_mode);
        let conflict = conflict.and_then(|_| cx.layout_size("conflict-banner"));
        let rest = top + status + terminal.map_or(0.0, |_| s.drawer_h);
        [
            win_w,
            (win_h - rest - conflict.map_or(0.0, |[_, h]| h)).max(0.0),
        ]
    };
    // A style can make the bars so high that nothing below them is left.
    let conflict_first = win_h - body[1] > win_h * 0.6;
    let canvas_open = s.full_canvas();
    let docks = (!chrome.zen_mode && !canvas_open)
        .then(|| crate::dock::plan(s, &chrome.layout, body, has_rail(s)));
    // The same for each pane's body, from the split ratios.
    if !canvas_open && ws.panes().any(|p| s.pane_body(p.id).is_none()) {
        let pane_chrome = pane_chrome_h(
            &heights,
            chrome.zen_mode,
            chrome.minimal_mode,
            chrome.compact_chrome,
            !chrome.layout.tabs.is_hidden(),
            chrome.layout.breadcrumb,
        );
        let ruler = if chrome.zen_mode { 0.0 } else { RULER_W };
        let [dock_w, dock_h] = docks.as_ref().map_or([0.0; 2], |d| d.reserved());
        let [w, h] = [body[0] - dock_w, body[1] - dock_h];
        let mut sizes = Vec::new();
        estimate_panes(ws.layout().root(), w, h, heights.divider, &mut sizes);
        for (pane, [pw, ph]) in sizes {
            if s.pane_body(pane).is_none() {
                let frame = if chrome.zen_mode {
                    0.0
                } else {
                    2.0 * pane_inset(crate::pane::pane_style(&t, pane == ws.active_pane_id()))
                };
                let size = [
                    (pw - ruler - frame).max(1.0),
                    (ph - pane_chrome - frame).max(1.0),
                ];
                s.set_pane_body(pane, size);
                if s.pane_width(pane).is_none() {
                    s.set_pane_width(pane, size[0]);
                }
            }
        }
    }
    watch_question(s, cx);
    // The Agent Studio, the Git Workbench, and the Config Studio replace the panes and the
    // sidebar while open.
    let mut full_canvas: Option<El> = if let Some(a) = s.host.agent_studio() {
        s.studio_ui.bar_room.set(crate::live::bar_room(s));
        Some(agent_studio(
            &t,
            &s.plain_theme(),
            a,
            &s.studio_ui,
            cx.window_size(),
        ))
    } else if let Some(g) = s.host.git_workbench() {
        Some(git_workbench(s, &t, g, cx.window_size()))
    } else {
        s.host
            .settings_view()
            .map(|v| settings_studio(s, &t, v, cx.window_size().0))
    };
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .animate_layout()
        .on_drop_files(
            |s: &mut UiState, paths: &[std::path::PathBuf], _tx: &mut Tx| {
                if !paths.is_empty() {
                    s.host.command(UiCommand::DropFiles(paths.to_vec()));
                }
            },
        );
    if chrome.zen_mode {
        root = root.child(match full_canvas.take() {
            Some(c) => c,
            None => zen_body(s, &t, &chrome, win_w),
        });
    } else {
        // The layout docks the toolbar and the status line to either edge. On a shared
        // edge the toolbar is the outer bar.
        let bars = ChromeBars::of(&chrome, ws.command_line().is_some());
        let conflict = s.host.conflict().map(|c| conflict_banner(s, c, win_w));
        let (above, below) = if conflict_first {
            (conflict, None)
        } else {
            (None, conflict)
        };
        root = root.children(above);
        if bars.toolbar == Some(BarPosition::Top) {
            root = root.child(command_strip(s, &t, &chrome, cx.window_size().0));
        }
        if bars.status == Some(BarPosition::Top) {
            root = root.child(status_line(s, &t, &chrome));
        }
        root = root.children(below);
        if let Some(c) = full_canvas.take() {
            root = root.child(
                row()
                    .key("body")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .animate_layout()
                    .child(c),
            );
            if let Some(d) = s.host.terminal_drawer().filter(|d| d.visible) {
                root = root.child(terminal_drawer(&t, d, s.blink_on(), s.drawer_h));
            }
        } else {
            let center: El = if let Some(page) = s.host.start_page() {
                start_page(&t, page, s.host.live().is_some())
            } else if let Some(p) = canvas_panel {
                let actions = CanvasChrome {
                    export: s.host.canvas_export(&p.plugin),
                    close: Some(UiCommand::RunCommand(CommandId::ToggleSidebar)),
                };
                s.focus_zones.borrow_mut().push("canvas".into());
                let canvas = render_canvas_with_chrome(
                    &t,
                    &p.plugin,
                    &p.document,
                    &s.panel_inputs,
                    &actions,
                );
                match crate::live::byline(s, &t, &p.plugin) {
                    Some(line) => col()
                        .w_full()
                        .h_full()
                        .min_w(0.0)
                        .min_h(0.0)
                        .child(line.px(18.0).mt(8.0))
                        .child(canvas),
                    None => canvas,
                }
            } else {
                let root_node = match ws.maximized_pane() {
                    Some(p) if ws.layout().panes().contains(&p) => SplitNode::Leaf(p),
                    _ => ws.layout().root().clone(),
                };
                split(s, &t, &root_node, cx)
            };
            // The agent HUD floats over the bottom of the canvas, frosted so the code under it
            // stays legible. The live bar takes it in when both are up.
            let follow = s.host.agent_follow().filter(|b| b.active);
            let hud = follow.filter(|_| !crate::live::bar_shown(s)).map(|b| {
                row()
                    .key("agent-hud-dock")
                    .pin(Some(0.0), None, Some(0.0), Some(18.0))
                    .justify_center()
                    .child(agent_follow_hud(&t, b, s.blink_on()))
            });
            // The dock sizes the panes along whichever axis the rail takes from them.
            let panes = row()
                .key("panes")
                .animate_layout()
                .child(center)
                .children(hud);
            if let Some(docks) = &docks {
                let rail = || sidebar(s, &t, &chrome);
                root = root.child(crate::dock::body(s, &t, docks, panes, &rail));
            }
            if let Some(d) = s.host.terminal_drawer().filter(|d| d.visible) {
                root = root.child(terminal_drawer(&t, d, s.blink_on(), s.drawer_h));
            }
        }
        if bars.status == Some(BarPosition::Bottom) {
            root = root.child(status_line(s, &t, &chrome));
        }
        if bars.toolbar == Some(BarPosition::Bottom) {
            root = root.child(command_strip(s, &t, &chrome, cx.window_size().0));
        }
    }
    let hud = s
        .host
        .agent_follow()
        .filter(|b| b.active && !chrome.zen_mode && !canvas_open)
        .map(|b| agent_follow_hud(&t, b, s.blink_on()));
    root = root.children(crate::live::bar_layer(s, &t, cx, hud));
    let overlay = s.host.overlay();
    let modal = s.trusted_prompt();
    // What the person opened lies over such a question, and nothing else does.
    let mut question = question_sheet(s, cx.window_size()).or_else(|| {
        let room = cx.window_layout("git-workbench");
        discard_question(s, room, cx.window_size())
    });
    if overlay.is_some() || modal {
        root = root.children(question.take());
    }
    if let Some(o) = overlay {
        root = root.child(render_overlay(s, &t, o, cx));
    }
    root = root.children(crate::popup::command_card(s, &t, cx.window_size()));
    // The which-key sheet belongs to the editor; any overlay or modal hides it.
    let pending = ws.keymap().is_pending() && overlay.is_none() && !modal && !canvas_open;
    if s.whichkey_due(pending, s.host.view_prefs().whichkey_delay_ms) {
        root = root.child(whichkey_sheet(s, &t, cx.window_size()));
    }
    // The plugin context menu yields to overlays, modals, and the full-canvas studios.
    if overlay.is_none()
        && !modal
        && !canvas_open
        && canvas_panel.is_none()
        && let Some(menu) = crate::surface::context_menu(s, &t, cx.window_size())
    {
        root = root.child(menu);
    }
    let lift = crate::live::toast_lift(s, cx, crate::toast::width(s, &t) + 16.0);
    let news = crate::live::news(s, &t, cx, &chrome.layout);
    if let Some(toasts) = toast_stack(s, &t, lift, news) {
        root = root.child(toasts);
    }
    root = root.children(crate::live::top_layer(s, &t, cx));
    // Nothing of a plugin or a style comes after these.
    root = root.children(crate::popup::real_names(s, &t, cx));
    root = root.children(question);
    let window = cx.window_size();
    let mut question = None;
    if let Some(p) = s.host.capability_prompt() {
        let modal = capability_modal(&s.plain_theme(), p, window, has_more(s, Kind::Permission));
        if p.ask.as_ref().is_some_and(|ask| ask.can_wait) {
            question = Some(modal);
        } else {
            root = root.child(modal);
        }
    } else if let Some(q) = s.host.quit_confirm() {
        root = root.child(quit_modal(
            &s.plain_theme(),
            q,
            window,
            has_more(s, Kind::Quit),
        ));
    } else {
        question = crate::live::prompt(s, &s.plain_theme(), window);
    }
    root = root.children(crate::live::question(s, cx, question));
    crate::consent::watch(s);
    s.panel_inputs.end_frame();
    crate::swell::end(s);
    root
}

/// Where the toolbar and the status line are drawn this frame, after the layout, minimal
/// chrome, and the prompt guard; `None` means not drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChromeBars {
    toolbar: Option<BarPosition>,
    status: Option<BarPosition>,
}

impl ChromeBars {
    /// Minimal chrome hides the toolbar wherever the layout puts it. A hidden status line
    /// comes back at the bottom while the `:` or `/` prompt is open (`prompt_open`), so
    /// what is typed there is never invisible.
    fn of(chrome: &ChromeInfo, prompt_open: bool) -> Self {
        let shown = |p: BarPosition| (!p.is_hidden()).then_some(p);
        let toolbar = if chrome.minimal_mode {
            None
        } else {
            shown(chrome.layout.toolbar)
        };
        let status = match chrome.layout.status {
            BarPosition::Hidden if prompt_open => Some(BarPosition::Bottom),
            p => shown(p),
        };
        Self { toolbar, status }
    }
}

/// Whether the sidebar rail is open: plugin panels to show, other than a canvas showcase.
pub(crate) fn has_rail(s: &UiState) -> bool {
    s.host
        .sidebar()
        .iter()
        .any(|p| p.document.panel_layout() != PanelLayout::Canvas)
}

/// Zen mode: only the active pane, centered in a quiet column, with a whisper of chrome.
fn zen_body(s: &UiState, t: &Theme, chrome: &ChromeInfo, win_w: f32) -> El {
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
        body = body.child(conflict_banner(s, c, win_w));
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
    let message: Option<El> = if ws.command_line().is_some() {
        crate::popup::drawn_command_line(s)
            .is_none()
            .then(|| crate::popup::command_field(s, t, 12.5, t.accent, false))
            .flatten()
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
                        .fill(t.float.alpha(0.9))
                        .backdrop_blur(18.0)
                        .border(1.0, t.hairline_strong)
                        .transition(Transition::opacity())
                        .child(mode_pill(
                            t,
                            ws.mode(),
                            terminal_focused(s),
                            ws.keymap().preset(),
                        ))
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
fn estimate_panes(
    node: &SplitNode,
    w: f32,
    h: f32,
    divider: f32,
    out: &mut Vec<(zeile_core::PaneId, [f32; 2])>,
) {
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
                    let inner = (w - divider).max(2.0);
                    estimate_panes(first, inner * r, h, divider, out);
                    estimate_panes(second, inner * (1.0 - r), h, divider, out);
                }
                SplitAxis::Horizontal => {
                    let inner = (h - divider).max(2.0);
                    estimate_panes(first, w, inner * r, divider, out);
                    estimate_panes(second, w, inner * (1.0 - r), divider, out);
                }
            }
        }
    }
}

/// The first leaf of a split subtree, which names the split's container.
fn first_leaf(node: &SplitNode) -> zeile_core::PaneId {
    match node {
        SplitNode::Leaf(p) => *p,
        SplitNode::Split { first, .. } => first_leaf(first),
    }
}

/// The layout key of the split container whose first leaf is `pane`.
fn split_key(pane: zeile_core::PaneId, axis: SplitAxis) -> String {
    let a = match axis {
        SplitAxis::Vertical => "v",
        SplitAxis::Horizontal => "h",
    };
    format!("split-{a}-{}", pane.0)
}

fn split(s: &UiState, t: &Theme, node: &SplitNode, cx: &mut Cx<UiState>) -> El {
    match node {
        SplitNode::Leaf(pane) => render_pane(s, t, *pane),
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let ratio = ratio.clamp(0.1, 0.9);
            let key = split_key(first_leaf(first), *axis);
            // The panes share what the divider leaves.
            let room = Bars::of(t, false).divider;
            let extent = cx.layout_size(&key).map(|[w, h]| match axis {
                SplitAxis::Vertical => w - room,
                SplitAxis::Horizontal => h - room,
            });
            // Dragging grows the first side, resized through any of its panes along this
            // split's axis.
            let target = first_leaf(first);
            let a = split(s, t, first, cx);
            let b = split(s, t, second, cx);
            let handle = divider(t, *axis, target, extent);
            match axis {
                SplitAxis::Vertical => row()
                    .key(key)
                    .w_full()
                    .h_full()
                    .child(row().grow(ratio).min_w(0.0).h_full().child(a))
                    .child(handle)
                    .child(row().grow(1.0 - ratio).min_w(0.0).h_full().child(b)),
                SplitAxis::Horizontal => col()
                    .key(key)
                    .w_full()
                    .h_full()
                    .child(col().grow(ratio).min_h(0.0).w_full().child(a))
                    .child(handle)
                    .child(col().grow(1.0 - ratio).min_h(0.0).w_full().child(b)),
            }
        }
    }
}

/// A 1pt hairline in a 6pt grab area: drag to resize, double-click to equalize.
fn divider(t: &Theme, axis: SplitAxis, pane: zeile_core::PaneId, extent: Option<f32>) -> El {
    let vertical = axis == SplitAxis::Vertical;
    let rest = t.part(Part::Divider);
    let width = rest.width.map_or(1.0, f32::from);
    let mut line = if vertical {
        el().w(width).h_full()
    } else {
        el().h(width).w_full()
    }
    .fill(rest.bg.map_or(t.hairline, paint));
    let room = Bars::of(t, false).divider;
    let mut hit = if vertical {
        row().w(room).h_full().justify_center()
    } else {
        col().h(room).w_full().justify_center()
    };
    // The line answers the pointer anywhere in the grab area.
    let state = |state| t.part_in(Part::Divider, state).bg;
    let (hover, pressed) = (state(PartState::Hover), state(PartState::Pressed));
    if let Some(color) = hover.filter(|_| hover != rest.bg) {
        hit = hit.hover_group_pointer();
        line = line.group_fill(paint(color));
    }
    if let Some(color) = pressed.filter(|_| pressed != rest.bg) {
        hit = hit.press_group();
        line = line.group_press().press_fill(paint(color));
    }
    hit.key(format!(
        "divider-{}-{}",
        if vertical { "v" } else { "h" },
        pane.0
    ))
    .shrink_by(0.0)
    .fill(t.bg)
    .hover_fill(t.accent_soft)
    .cursor(if vertical {
        Cursor::ResizeColumn
    } else {
        Cursor::ResizeRow
    })
    .label("Resize split")
    .on_drag(move |s: &mut UiState, d: &mut Drag, _tx: &mut Tx| {
        if d.phase == Phase::Down {
            d.data = 0.0;
            if d.clicks >= 2 {
                s.host
                    .command(UiCommand::RunCommand(CommandId::EqualizeSplits));
            }
            return;
        }
        if d.cancelled() {
            return;
        }
        let travel = if vertical { d.dx } else { d.dy };
        let Some(extent) = extent.filter(|e| *e > 1.0) else {
            return;
        };
        let delta = (travel - d.data) / extent;
        if delta.abs() > f32::EPSILON {
            d.data = travel;
            s.host.command(UiCommand::ResizeSplit { pane, axis, delta });
        }
    })
    .child(line)
}

/// A window narrower than this shows the choices of the banner under its words.
const CONFLICT_MIN_W: f32 = 560.0;

/// Which of two versions stays. The other one is lost, so no style changes this.
fn conflict_banner(s: &UiState, c: &ConflictBanner, win_w: f32) -> El {
    let t = &s.plain_theme();
    let narrow = win_w < CONFLICT_MIN_W;
    s.focus_zones.borrow_mut().push("conflict-banner".into());
    let button = |key: &str, label: &str, primary: bool, reload: bool| {
        live::pressable(el().key(key.to_owned()), t)
            .px(10.0)
            .py(4.0)
            .radius(6.0)
            .fill(if primary { t.warning } else { t.surface_alt })
            .border(1.0, if primary { t.warning } else { t.border })
            .label(label.to_owned())
            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                let focused = tx.focus_within("conflict-banner");
                let decide = move |s: &mut UiState, tx: &mut Tx| {
                    if focused {
                        tx.blur();
                    }
                    s.host.command(UiCommand::ConflictDecision {
                        reload_from_disk: reload,
                    });
                };
                crate::consent::click(s, tx, Kind::Conflict, decide);
            })
            .child(
                text(label)
                    .font(TextStyle::new(11.5, 650.0))
                    .color(if primary { t.on_warning } else { t.text })
                    .nowrap(),
            )
    };
    let path = crate::consent::spelled_name(&c.path);
    let (what, theirs, mine) = match &c.live {
        None => (
            format!("{path} changed on disk while you have unsaved edits"),
            button("conflict-reload", "Reload from Disk", true, true),
            button("conflict-keep", "Keep Mine", false, false),
        ),
        Some(by) => {
            let by = live::plain(by, 32);
            let what = if by.is_empty() {
                format!("{path} changed while you edited it")
            } else {
                format!("{by} changed {path} while you edited it")
            };
            (
                what,
                button("conflict-reload", "Use Theirs", false, true),
                button("conflict-keep", "Use Mine", true, false),
            )
        }
    };
    let words = text(format!("⚠  {what}"))
        .font(TextStyle::new(12.5, 550.0))
        .color(t.warning)
        .min_w(0.0);
    let banner = if narrow { col() } else { row().center_y() };
    let banner = banner
        .key("conflict-banner")
        .w_full()
        .shrink_by(0.0)
        .px(14.0)
        .py(7.0)
        .gap(10.0)
        .fill(t.warning.alpha(0.14))
        .transition(Transition::opacity())
        .role("group")
        .label(what);
    let banner = if narrow {
        let choices = row().w_full().gap(10.0).flex_wrap();
        banner
            .child(words.w_full().wrap_anywhere())
            .child(choices.child(theirs).child(mine))
    } else {
        banner
            .child(words.w(0.0).grow(1.0).wrap_anywhere())
            .child(theirs)
            .child(mine)
    };
    s.on_plain_ground(banner).w_full()
}

/// One view of the sidebar rail's switcher: icon, label, the command that opens it, and
/// the plugin whose panel means it is showing.
struct RailView {
    key: &'static str,
    icon: &'static str,
    label: &'static str,
    plugin: &'static str,
    cmd: UiCommand,
    /// The keycaps the tooltip shows, e.g. `["space", "R"]`.
    keys: &'static [&'static str],
}

fn rail_views() -> [RailView; 10] {
    let v = |key, icon, label, plugin, cmd| RailView {
        key,
        icon,
        label,
        plugin,
        cmd,
        keys: &[],
    };
    [
        v(
            "rail-files",
            "folder",
            "Files",
            "file_tree",
            UiCommand::RunCommand(CommandId::ToggleFileTree),
        ),
        v(
            "rail-outline",
            "list-tree",
            "Outline",
            "outline",
            UiCommand::OpenPluginBuffer("outline".into()),
        ),
        v(
            "rail-git",
            "git-branch",
            "Git",
            "git_status",
            UiCommand::OpenPluginBuffer("git_status".into()),
        ),
        RailView {
            keys: &["space", "R"],
            ..v(
                "rail-reviews",
                "git-pull-request",
                "Pull / Merge Requests",
                "forge_reviews",
                UiCommand::RunCommand(CommandId::OpenReviews),
            )
        },
        v(
            "rail-diagnostics",
            "alert",
            "Diagnostics",
            "diagnostics",
            UiCommand::OpenPluginBuffer("diagnostics".into()),
        ),
        v(
            "rail-agenda",
            "calendar",
            "Agenda",
            "org_mode",
            UiCommand::OpenOrgAgenda,
        ),
        v(
            "rail-graph",
            "network",
            "Graph",
            GRAPH_PLUGIN,
            UiCommand::OpenVaultGraph,
        ),
        v(
            "rail-agent",
            "bot",
            "Agent",
            "agent_studio",
            UiCommand::ToggleAgentMode,
        ),
        v(
            "rail-inspector",
            "sliders",
            "Inspector",
            "inspector",
            UiCommand::OpenInspector,
        ),
        v(
            "rail-wrapped",
            "sparkles",
            "Wrapped",
            "wrapped",
            UiCommand::OpenWrapped,
        ),
    ]
}

/// The sidebar rail: an icon view switcher on top and the plugin panels under it, for the
/// shell `layout.sidebar` docks (a column, a strip, or a floating card; see `dock`).
fn sidebar(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> crate::dock::Rail {
    let line = t.hairline;
    let t = &*t.inside(t.part(Part::Sidebar));
    let room = crate::dock::rail_room(t);
    let ws = s.host.workspace();
    let graph_open = ws.panes().any(|p| {
        matches!(ws.buffer(p.buffer_id), Some(BufferKind::Panel(panel)) if panel.plugin_id == GRAPH_PLUGIN)
    });
    let showing = |plugin: &str| {
        s.host.sidebar().iter().any(|p| p.plugin == plugin)
            || chrome.open_plugins.iter().any(|p| p == plugin)
    };
    let compact = chrome.compact_chrome;
    let rail_w = crate::dock::rail_width(s, &chrome.layout);
    let press = t.look(Part::Button, None);
    let mut switcher = row()
        .key("sidebar-tabs")
        .w_full()
        // Large buttons make the strip taller and take more lines.
        .min_h(strip_h(compact))
        .py(2.0)
        .wrap_for(&press)
        .px(6.0)
        .gap(1.0)
        .center_y()
        .shrink_by(0.0)
        .clip_x()
        .border_sides([0.0, 0.0, 1.0, 0.0], line);
    if press.is_plain() {
        // A narrow `layout.sidebar_width` fades the icons that do not fit.
        switcher = switcher.clip_fade_x_edges(0.0, 18.0);
    }
    for v in rail_views() {
        let on = showing(v.plugin);
        let look = t.look_on(Part::Button, on).square();
        let cmd = v.cmd.clone();
        let mut button = el()
            .key(v.key)
            .size(28.0, if compact { 22.0 } else { 26.0 })
            .radius(if compact { 5.0 } else { 6.0 })
            .center()
            .fill(if on { t.raised } else { Color::TRANSPARENT })
            .hover_fill(t.raised)
            .wear(&look)
            .label(v.label)
            .help(v.label)
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(
                icons::glyph(
                    v.icon,
                    if compact { 13.5 } else { 15.0 },
                    if on { t.text } else { t.dim },
                )
                .ink(&look),
            );
        if !v.keys.is_empty() {
            button = button.help_keys(v.keys.iter().copied());
        }
        switcher = switcher.child(motion::quick(button));
    }
    let mut panels = col().w_full().gap(room.gap.map_or(18.0, f32::from));
    for p in s.host.sidebar() {
        if p.document.panel_layout() == PanelLayout::Canvas {
            continue;
        }
        let mut panel = col().key(format!("sidebar-{}", p.plugin)).w_full().gap(8.0);
        if p.plugin == GRAPH_PLUGIN && p.document.has_graph() && !graph_open {
            panel = panel.child(mini_graph_card(s, t, &p.document, rail_w - 28.0));
        }
        let document = render_document_with_inputs(t, &p.plugin, &p.document, &s.panel_inputs);
        panels = panels.child(panel.child(crate::live::attributed(s, t, &p.plugin, document)));
    }
    let scroll = col()
        .key("sidebar-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(if compact { 10.0 } else { 14.0 })
        .dress(&room)
        .scroll(ScrollSpec::default())
        .child(panels);
    (chrome.layout.rail_switcher.then_some(switcher), scroll)
}

/// The project label beside the `zeile` wordmark, unless it would only repeat it.
pub(crate) fn project_label(project: &str) -> Option<&str> {
    let p = project.trim();
    (!p.is_empty() && !p.eq_ignore_ascii_case("zeile")).then_some(p)
}

#[cfg(test)]
mod tests {
    use zeile_protocol::{BarPosition, EditorLayout};

    use super::ChromeBars;
    use crate::host::ChromeInfo;
    use crate::theme::{Theme, ThemePalette};

    fn chrome(toolbar: BarPosition, status: BarPosition, minimal: bool) -> ChromeInfo {
        ChromeInfo {
            minimal_mode: minimal,
            layout: EditorLayout {
                toolbar,
                status,
                ..EditorLayout::default()
            },
            ..ChromeInfo::default()
        }
    }

    #[test]
    fn the_layout_docks_bars_and_a_hidden_status_line_returns_for_the_prompt() {
        use BarPosition::{Bottom, Hidden, Top};
        let bars = ChromeBars::of(&chrome(Bottom, Top, false), false);
        assert_eq!((bars.toolbar, bars.status), (Some(Bottom), Some(Top)));
        let quiet = chrome(Hidden, Hidden, false);
        let bars = ChromeBars::of(&quiet, false);
        assert_eq!((bars.toolbar, bars.status), (None, None));
        // The `:` prompt is typed into the status line, so it must never be invisible.
        assert_eq!(ChromeBars::of(&quiet, true).status, Some(Bottom));
        // Minimal chrome hides the toolbar wherever the layout docks it.
        assert_eq!(
            ChromeBars::of(&chrome(Bottom, Top, true), false).toolbar,
            None
        );
        // The default layout is the classic arrangement.
        let classic = ChromeBars::of(&ChromeInfo::default(), false);
        assert_eq!((classic.toolbar, classic.status), (Some(Top), Some(Bottom)));
    }

    #[test]
    fn pane_chrome_height_follows_the_tab_and_breadcrumb_layout() {
        use crate::metrics::{Bars, CRUMB_H, TAB_H};
        let bars = Bars::of(&Theme::from_palette(&ThemePalette::dark()), false);
        let pane_chrome_h = |zen, minimal, compact, tabs, breadcrumb| {
            crate::metrics::pane_chrome_h(&bars, zen, minimal, compact, tabs, breadcrumb)
        };
        assert!((pane_chrome_h(false, false, false, true, true) - (TAB_H + CRUMB_H)).abs() < 0.01);
        assert!((pane_chrome_h(false, false, false, false, true) - CRUMB_H).abs() < 0.01);
        assert!((pane_chrome_h(false, false, false, true, false) - TAB_H).abs() < 0.01);
        assert!(pane_chrome_h(false, false, false, false, false).abs() < 0.01);
        assert!(pane_chrome_h(true, false, false, true, true).abs() < 0.01);
    }

    #[test]
    fn the_project_label_never_repeats_the_wordmark() {
        assert_eq!(super::project_label("zeile"), None);
        assert_eq!(super::project_label("Zeile"), None);
        assert_eq!(super::project_label(""), None);
        assert_eq!(super::project_label("hub"), Some("hub"));
    }
}
