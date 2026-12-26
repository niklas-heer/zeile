//! A brief outline around what a client just changed. It shows once, says who did it, and
//! lets every press through.

use std::cell::Cell;

use rune::tok::TextStyle;
use rune::{Cx, El, Transition, Tx, el, row, text};
use zeile_core::BufferKind;

use super::{LivePulse, LivePulseTarget, mark, plain};
use crate::state::UiState;
use crate::surface::item_key;
use crate::theme::Theme;

const SHOW_SECS: f64 = 1.2;
/// How long to look for something that is not drawn yet.
const LOOK_SECS: f64 = 2.0;
/// Outlines per pulse. A module may mark hundreds of lines.
const MAX_RECTS: usize = 8;

struct Active {
    pulse: LivePulse,
    since: f64,
    /// It was on screen, so its time runs.
    seen: Cell<bool>,
}

#[derive(Default)]
pub(super) struct Pulses {
    last: Option<u64>,
    active: Vec<Active>,
}

pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let last = s.live.pulses.last;
    let fresh: Vec<LivePulse> = s.host.live().map_or_else(Vec::new, |l| {
        l.pulses
            .iter()
            .filter(|p| last.is_none_or(|last| p.id > last))
            .cloned()
            .collect()
    });
    let pulses = &mut s.live.pulses;
    let mut changed = !fresh.is_empty();
    for pulse in fresh {
        pulses.last = Some(pulses.last.map_or(pulse.id, |l| l.max(pulse.id)));
        pulses.active.retain(|a| a.pulse.target != pulse.target);
        pulses.active.push(Active {
            pulse,
            since: now,
            seen: Cell::new(false),
        });
    }
    let before = pulses.active.len();
    pulses.active.retain(|a| {
        let end = if a.seen.get() { SHOW_SECS } else { LOOK_SECS };
        now - a.since < end
    });
    changed |= pulses.active.len() != before;
    if !pulses.active.is_empty() {
        tx.wake_after(std::time::Duration::from_millis(100));
        // Look again for what was not on screen yet.
        changed |= pulses.active.iter().any(|a| !a.seen.get());
    }
    changed
}

/// Outlines `plugin` once more, for a person who went there.
pub(super) fn point_out(s: &mut UiState, plugin: &str, client: &str, tx: &mut Tx) {
    let pulses = &mut s.live.pulses;
    let target = LivePulseTarget::Module(plugin.to_owned());
    pulses.active.retain(|a| a.pulse.target != target);
    pulses.active.push(Active {
        pulse: LivePulse {
            // The host counts up from zero and never gets here.
            id: u64::MAX,
            target,
            client: client.to_owned(),
        },
        since: tx.clock(),
        seen: Cell::new(false),
    });
    tx.wake_after(std::time::Duration::from_millis(100));
}

/// The layout keys that make up `target`.
fn keys(s: &UiState, target: &LivePulseTarget) -> Vec<String> {
    let ws = s.host.workspace();
    let pane = ws.active_pane_id().0;
    match target {
        LivePulseTarget::Window => vec!["root".to_owned()],
        LivePulseTarget::Surface(surface) => match surface.as_str() {
            "status_line" | "status" => vec!["status-bar".to_owned()],
            "toolbar" => vec!["top-bar".to_owned()],
            "tabs" => vec![format!("tabs-{pane}")],
            "breadcrumb" => vec![format!("crumb-{pane}"), format!("compact-crumb-{pane}")],
            _ => Vec::new(),
        },
        LivePulseTarget::Module(plugin) => {
            let mut out = vec![format!("canvas-{plugin}"), format!("sidebar-{plugin}")];
            let chrome = s.host.chrome();
            if let Some(i) = crate::dock::slots(s, &chrome.layout)
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|(name, _)| name == plugin))
            {
                out.push(format!("dock-{i}-sidebar"));
            }
            for (by, slot) in [
                (&chrome.status_replacement, "status"),
                (&chrome.toolbar_replacement, "toolbar"),
                (&chrome.tabs_replacement, "tab"),
                (&chrome.breadcrumb_replacement, "breadcrumb"),
            ] {
                if by.as_deref() == Some(plugin) {
                    out.push(format!("replacement-{slot}"));
                }
            }
            for p in ws.panes() {
                if matches!(ws.buffer(p.buffer_id), Some(BufferKind::Panel(b)) if b.plugin_id == *plugin)
                {
                    out.push(format!("pane-{}", p.id.0));
                }
            }
            let items = s.host.surface_items().iter();
            out.extend(
                items
                    .filter(|i| i.plugin == *plugin)
                    .map(|i| item_key(&i.slot, i)),
            );
            out
        }
    }
}

pub(super) fn outlines(s: &UiState, t: &Theme, cx: &Cx<UiState>) -> Vec<El> {
    // Inspect mode draws its own outlines, and an overlay hides what these would point at.
    if s.inspect.active() || s.host.overlay().is_some() {
        return Vec::new();
    }
    let (win_w, win_h) = cx.window_size();
    let mut out = Vec::new();
    for a in &s.live.pulses.active {
        let rects: Vec<[f32; 4]> = keys(s, &a.pulse.target)
            .iter()
            .filter_map(|k| {
                let rect = cx.window_layout(k)?;
                // A long panel runs on past the rail that scrolls it.
                match cx.window_layout("sidebar-scroll") {
                    Some(rail) if k.starts_with("sidebar-") => Some(overlap(rect, rail)),
                    _ => Some(rect),
                }
            })
            .filter(|r| r[2] > 1.0 && r[3] > 1.0 && r[0] < win_w && r[1] < win_h)
            .take(MAX_RECTS)
            .collect();
        let Some(&first) = rects.first() else {
            continue;
        };
        a.seen.set(true);
        let id = a.pulse.id;
        for (i, [x, y, w, h]) in rects.into_iter().enumerate() {
            // Just outside the thing, but never outside the window. A panel gets more air.
            let out_by = if h > 60.0 { 6.0 } else { 2.0 };
            let (x0, y0) = ((x - out_by).max(1.0), (y - out_by).max(1.0));
            let (x1, y1) = (
                (x + w + out_by).min(win_w - 1.0),
                (y + h + out_by).min(win_h - 1.0),
            );
            let outline = el()
                .key(format!("live-pulse-{id}-{i}"))
                .absolute(x0, y0)
                .size((x1 - x0).max(1.0), (y1 - y0).max(1.0))
                .radius(6.0)
                .fill(t.agent.alpha(0.05))
                .border(1.5, t.agent)
                .inert();
            out.push(fade(cx, outline));
        }
        out.push(fade(cx, tag(t, id, &a.pulse.client, first, (win_w, win_h))));
    }
    out
}

fn overlap(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    let w = (a[0] + a[2]).min(b[0] + b[2]) - x;
    let h = (a[1] + a[3]).min(b[1] + b[3]) - y;
    [x, y, w, h]
}

fn fade(cx: &Cx<UiState>, e: El) -> El {
    if cx.is_reduced_motion() {
        e
    } else {
        e.transition(Transition::opacity())
    }
}

/// The client's name: in the top right corner, which is mostly empty, or beside a thing too
/// small to hold it.
fn tag(t: &Theme, id: u64, client: &str, at: [f32; 4], (win_w, win_h): (f32, f32)) -> El {
    const H: f32 = 18.0;
    const MAX_W: f32 = 180.0;
    let [x, y, w, h] = at;
    let inside = w >= 240.0 && h >= H + 2.0;
    let top = if inside {
        y + ((h - H) * 0.5).min(2.0)
    } else if y >= H + 6.0 {
        y - H - 5.0
    } else if y + h + H + 6.0 <= win_h {
        y + h + 5.0
    } else {
        y
    };
    let right = (x + w - if inside { 4.0 } else { 0.0 }).clamp(MAX_W, win_w.max(MAX_W));
    let name = plain(client, 24);
    row()
        .key(format!("live-pulse-{id}-tag"))
        .pin(None, Some(top), Some(win_w - right), None)
        .h(H)
        .max_w(MAX_W)
        .px(7.0)
        .gap(4.0)
        .radius(9.0)
        .center_y()
        .fill(t.agent)
        .shadow(4.0, 12.0, t.shadow)
        .inert()
        .child(mark::bolt(9.0, t.on_agent))
        .child(
            text(if name.is_empty() {
                "Changed".to_owned()
            } else {
                name
            })
            .font(TextStyle::new(10.5, 700.0))
            .color(t.on_agent)
            .min_w(0.0)
            .truncate(),
        )
}
