//! What an agent said when it was done with a wish, and what a person most likely does
//! next: look at the result, or ask for more.
//!
//! It stands with the toasts and never takes focus. F6 reaches it.

use rune::tok::TextStyle;
use rune::{Cx, El, Tx, col, el, row, text};
use zeile_core::BufferKind;
use zeile_protocol::{EditorLayout, PanelLayout, SidebarSide};

use super::{LiveCmd, LiveNews, ask, bar, mark, plain, pulse, send};
use crate::host::UiCommand;
use crate::icons;
use crate::motion;
use crate::state::UiState;
use crate::theme::Theme;

pub(super) const CARD: &str = "live-news";

type Slots = [Option<(String, SidebarSide)>; 4];

/// Where the module `plugin` draws a panel, by its layout key.
fn panel_key(s: &UiState, slots: &Slots, plugin: &str) -> Option<String> {
    if let Some(p) = s.host.sidebar().iter().find(|p| p.plugin == plugin) {
        return Some(if p.document.panel_layout() == PanelLayout::Canvas {
            "canvas".to_owned()
        } else {
            format!("sidebar-{plugin}")
        });
    }
    // It can also be behind a tab, folded or closed, and comes up when they ask for it.
    if let Some(i) = slots
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|(name, _)| name == plugin))
    {
        return Some(format!("dock-{i}-sidebar"));
    }
    pane_of(s, plugin).map(|pane| format!("pane-{}", pane.0))
}

fn pane_of(s: &UiState, plugin: &str) -> Option<zeile_core::PaneId> {
    let ws = s.host.workspace();
    ws.panes()
        .find(|p| {
            matches!(ws.buffer(p.buffer_id), Some(BufferKind::Panel(b)) if b.plugin_id == plugin)
        })
        .map(|p| p.id)
}

/// Goes to the panel of `plugin`, because the person asked to.
fn show(s: &mut UiState, plugin: &str, client: &str, tx: &mut Tx) {
    if s.host.panel_closed(plugin) {
        s.host.command(UiCommand::OpenPanel(plugin.to_owned()));
        pulse::point_out(s, plugin, client, tx);
        return;
    }
    let slots = crate::dock::slots(s, &s.host.chrome().layout);
    let Some(key) = panel_key(s, &slots, plugin) else {
        return;
    };
    crate::dock::bring_up(s, plugin);
    if let Some(pane) = pane_of(s, plugin) {
        s.host.command(UiCommand::FocusPane(pane));
        tx.blur();
    } else {
        tx.scroll_into_view(key.clone());
        tx.focus_when_shown(key, true);
    }
    pulse::point_out(s, plugin, client, tx);
}

pub(super) fn shown(s: &UiState) -> bool {
    s.host.live().is_some_and(|live| live.news.is_some())
}

pub(super) fn card(s: &UiState, t: &Theme, cx: &Cx<UiState>, layout: &EditorLayout) -> Option<El> {
    let news = s.host.live()?.news.as_ref()?;
    s.focus_zones.borrow_mut().push(CARD.to_owned());
    let id = news.id;
    let client = plain(&news.client, 24);
    let client = if client.is_empty() {
        "The agent".to_owned()
    } else {
        client
    };
    let head = match news {
        LiveNews { needs: Some(_), .. } => format!("{client} needs your permission"),
        LiveNews { failed: true, .. } => format!("{client} could not finish"),
        LiveNews { stopped: true, .. } => format!("{client} stopped"),
        LiveNews { asks: true, .. } => format!("{client} asks"),
        LiveNews {
            unchanged: true, ..
        } => format!("{client} changed nothing"),
        _ => format!("{client} is done"),
    };
    let said = match (&news.needs, &news.answered) {
        (Some(needs), _) => plain(&needs.question, 320),
        (None, Some(answered)) => plain(&format!("{answered} {}", news.text), 400),
        (None, None) => plain(&news.text, 320),
    };
    // Only what has a place in the window can be shown.
    let slots = crate::dock::slots(s, layout);
    let there = news.modules.iter().find(|plugin| {
        s.host.panel_closed(plugin)
            || crate::dock::holds(s, plugin)
            || panel_key(s, &slots, plugin)
                .and_then(|key| cx.window_layout(&key))
                .is_some_and(|[_, _, w, h]| w > 1.0 && h > 1.0)
    });
    let mut next = row().gap(6.0).mt(5.0).flex_wrap();
    if let Some(plugin) = there {
        let (plugin, by) = (plugin.clone(), news.client.clone());
        let label = format!("Show {}", plain(&mark::module_name(&plugin), 22));
        next = next.child(button(t, "live-news-show", &label, move |s, tx| {
            show(s, &plugin, &by, tx);
        }));
    }
    let (label, again) = match news {
        LiveNews { failed: true, .. } | LiveNews { stopped: true, .. } => {
            ("Ask again", news.wish.clone())
        }
        LiveNews { asks: true, .. } => ("Answer", String::new()),
        _ => ("Ask for more", String::new()),
    };
    let to = ask::Recipient {
        thread: news.thread.clone(),
        name: client.clone(),
        question: news.asks.then(|| news.text.clone()),
    };
    next = next.child(if let Some(needs) = &news.needs {
        let module = needs.module.clone();
        button(t, "live-news-review", "Review", move |s, _| {
            let module = module.clone();
            send(s, LiveCmd::Review { module });
        })
    } else {
        button(t, "live-news-ask", label, move |s, tx| {
            ask::open_again(s, &again, to.clone(), tx);
        })
    });
    let (icon, tone) = if news.failed {
        (icons::glyph("alert", 12.0, t.on_warning), t.warning)
    } else if news.needs.is_some() {
        (icons::glyph("bell", 11.0, t.on_warning), t.warning)
    } else {
        (mark::bolt(11.0, t.on_agent), t.agent)
    };
    Some(motion::pop_in(
        row()
            .key(CARD)
            .w_full()
            .px(12.0)
            .py(10.0)
            .gap(10.0)
            .items_start()
            .radius(10.0)
            .fill(t.float.alpha(0.94))
            .backdrop_blur(20.0)
            .border(1.0, tone.alpha(0.55))
            .shadow(10.0, 28.0, t.shadow)
            .role("group")
            .label(head.clone())
            .on_background_press(|_: &mut UiState| {})
            .child(
                el().size(20.0, 20.0)
                    .radius(10.0)
                    .center()
                    .shrink_by(0.0)
                    .fill(tone)
                    .child(icon),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(3.0)
                    .child(
                        text(head)
                            .font(TextStyle::new(12.5, 600.0))
                            .color(t.text)
                            .min_w(0.0)
                            .wrap(),
                    )
                    .children((!said.is_empty()).then(|| {
                        text(said)
                            .key("live-news-text")
                            .font(TextStyle::new(12.0, 450.0))
                            .color(t.muted)
                            .min_w(0.0)
                            .wrap()
                            .live_region(rune::LiveRegion::Polite)
                    }))
                    .child(next),
            )
            .child(
                bar::pressable(el().key("live-news-close"), t)
                    .size(18.0, 18.0)
                    .radius(5.0)
                    .center()
                    .shrink_by(0.0)
                    .hover_fill(t.raised)
                    .label("Dismiss")
                    .help("Dismiss")
                    .on_press(move |s: &mut UiState| send(s, LiveCmd::DismissNews { id }))
                    .child(icons::glyph("x", 12.0, t.dim)),
            ),
    ))
}

fn button(
    t: &Theme,
    key: &'static str,
    label: &str,
    press: impl Fn(&mut UiState, &mut Tx) + 'static,
) -> El {
    motion::quick(
        bar::pressable(el().key(key), t)
            .h(24.0)
            .px(9.0)
            .radius(6.0)
            .center()
            .shrink_by(0.0)
            .fill(t.raised)
            .border(1.0, t.hairline_strong)
            .hover_fill(t.agent.alpha(0.16))
            .label(label)
            .on_press(press)
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(11.5, 600.0))
                    .color(t.text)
                    .nowrap(),
            ),
    )
}
