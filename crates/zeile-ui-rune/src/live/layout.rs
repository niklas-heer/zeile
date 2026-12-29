//! Where a module's nodes are painted, for a client that cannot see the window.
//!
//! Plugin elements are keyed by plugin and node (see `panel::node_key` and
//! `surface::item_key`), so the presented frame already holds every answer. It is read only
//! when the host asks, never per frame.

use std::collections::{BTreeMap, HashSet};

use rune::{ElementInfo, Tx};
use zeile_protocol::PanelLayout;
use zeile_protocol::live::LiveRect;

use super::{LiveLayoutRequest, LiveModuleLayout};
use crate::state::UiState;

/// Rectangles reported per module.
const MAX_RECTS: usize = 400;
/// Longest wait for a panel that is still gliding into place.
const SETTLE_SECS: f64 = 0.6;

#[derive(Default)]
pub(super) struct Layout {
    /// The request the last built frame already reflects.
    drawn: std::cell::Cell<Option<u64>>,
    since: f64,
    answered: Option<u64>,
}

impl Layout {
    pub(super) fn note_drawn(&self, request: Option<&LiveLayoutRequest>) {
        self.drawn.set(request.map(|r| r.id));
    }
}

/// Answers an open request from the first settled frame drawn after it.
pub(super) fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let Some(request) = s
        .host
        .live()
        .and_then(|l| l.layout_request.clone())
        .filter(|r| s.live.layout.answered != Some(r.id))
    else {
        return false;
    };
    tx.wake_after(std::time::Duration::from_millis(16));
    if s.live.layout.drawn.get() != Some(request.id) {
        s.live.layout.since = now;
        return true;
    }
    let late = now - s.live.layout.since > SETTLE_SECS;
    tx.read_elements(move |s: &mut UiState, elements, _| {
        if s.live.layout.answered == Some(request.id) {
            return;
        }
        let (found, moving) = if request.modules.is_empty() {
            (regions(s, elements), false)
        } else {
            modules(s, &request.modules, elements)
        };
        if moving && !late {
            return;
        }
        s.live.layout.answered = Some(request.id);
        s.host.live_layout(request.id, found);
    });
    false
}

/// The plugin and node an element key names.
fn node_of(key: &str) -> Option<(&str, &str)> {
    if let Some(rest) = key.strip_prefix("surface-") {
        // Slots and plugin names have no dash; node ids may.
        let (slot, rest) = rest.split_once('-')?;
        let (plugin, node) = rest.split_once('-')?;
        let node = match slot {
            "gutter" | "inline" => node.rsplit_once('-')?.0,
            _ => node,
        };
        return Some((plugin, node));
    }
    if let Some(scope) = key.strip_prefix('@') {
        // A source block: `buffer:revision:plugin:len:id:node`.
        let mut parts = scope.splitn(5, ':');
        let plugin = parts.nth(2)?;
        let len: usize = parts.next()?.parse().ok()?;
        return Some((plugin, parts.next()?.get(len..)?.strip_prefix(':')?));
    }
    key.split_once(':')
}

/// The node ids of `module`, to tell a node from a part of one (`search:input`).
fn node_ids<'a>(s: &'a UiState, module: &str, out: &mut HashSet<&'a str>) {
    let ws = s.host.workspace();
    let panes = ws
        .panes()
        .filter_map(|p| s.host.panel_document(p.buffer_id));
    let rail = s.host.sidebar().iter().filter(|p| p.plugin == module);
    for doc in panes.chain(rail.map(|p| &p.document)) {
        out.extend(doc.nodes.iter().map(|n| n.id.as_str()));
    }
}

fn modules(
    s: &UiState,
    names: &[String],
    elements: &[ElementInfo],
) -> (Vec<LiveModuleLayout>, bool) {
    let mut found: BTreeMap<&str, Vec<LiveRect>> = BTreeMap::new();
    let mut moving = false;
    let docks: Vec<_> = names.iter().filter_map(|n| s.host.dock_panel(n)).collect();
    let mut ids: HashSet<&str> = docks
        .iter()
        .flat_map(|p| p.document.nodes.iter().map(|n| n.id.as_str()))
        .collect();
    for name in names {
        found.insert(name, Vec::new());
        node_ids(s, name, &mut ids);
    }
    for e in elements.iter().filter(|e| !e.exiting) {
        let Some((plugin, node)) = e.key.as_deref().and_then(node_of) else {
            continue;
        };
        if node.contains(':') && !ids.contains(node) {
            continue;
        }
        let Some(rects) = found.get_mut(plugin).filter(|r| r.len() < MAX_RECTS) else {
            continue;
        };
        moving |= e.moving;
        rects.push(rect(node, e.rect, e.visible));
    }
    let found = found
        .into_iter()
        .map(|(module, rects)| LiveModuleLayout {
            module: module.to_owned(),
            rects,
            size: panel_size(s, module, elements),
            window: s.window.get().into(),
        })
        .collect();
    (found, moving)
}

/// The size of the frame around the module's panel.
fn panel_size(s: &UiState, module: &str, elements: &[ElementInfo]) -> Option<[f32; 2]> {
    let layout = s.host.chrome().layout;
    let slot = crate::dock::slots(s, &layout)
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|(name, _)| name == module));
    let key = match (slot, s.host.sidebar().iter().find(|p| p.plugin == module)) {
        (Some(i), _) => format!("dock-{i}-sidebar"),
        (None, Some(p)) if p.document.panel_layout() == PanelLayout::Canvas => "panes".into(),
        (None, Some(_)) => "sidebar-scroll".into(),
        (None, None) => return None,
    };
    let frame = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_ref() == Some(&key))?;
    let [_, _, w, h] = frame.rect;
    (w > 0.0 && h > 0.0).then_some([w, h])
}

/// The window's regions, named as inspect mode names them.
fn regions(s: &UiState, elements: &[ElementInfo]) -> Vec<LiveModuleLayout> {
    let rects = crate::inspect::region_keys(s)
        .into_iter()
        .filter_map(|(key, region)| {
            let e = elements
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))?;
            (e.rect[2] > 0.0 && e.rect[3] > 0.0).then(|| rect(&region, e.rect, e.visible))
        })
        .collect();
    vec![LiveModuleLayout {
        module: String::new(),
        rects,
        size: None,
        window: s.window.get().into(),
    }]
}

fn rect(node: &str, [x, y, w, h]: [f32; 4], visible: [f32; 4]) -> LiveRect {
    LiveRect {
        node: node.to_owned(),
        x,
        y,
        w,
        h,
        clipped: visible[2] + 0.5 < w || visible[3] + 0.5 < h,
    }
}

#[cfg(test)]
mod tests {
    use super::node_of;

    #[test]
    fn element_keys_name_their_plugin_and_node() {
        assert_eq!(node_of("live_timer:start"), Some(("live_timer", "start")));
        assert_eq!(node_of("live_timer:#3"), Some(("live_timer", "#3")));
        assert_eq!(
            node_of("surface-status-live_timer-time-left"),
            Some(("live_timer", "time-left"))
        );
        assert_eq!(
            node_of("surface-gutter-live_timer-mark-41"),
            Some(("live_timer", "mark"))
        );
        assert_eq!(
            node_of("@3:17:live_timer:6:my:car:start"),
            Some(("live_timer", "start"))
        );
        assert_eq!(node_of("status-bar"), None);
    }
}
