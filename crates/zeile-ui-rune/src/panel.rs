//! Plugin panels: a `zeile_protocol::UiDocument` flat node arena mapped to Rune elements.

use rune::tok::{TextStyle, motion};
use rune::{El, col, el, row, text};
use zeile_protocol::{MAX_UI_DEPTH, MAX_UI_NODES, NodeKind, UiDocument};

use crate::host::UiCommand;
use crate::state::UiState;
use crate::theme::Theme;

/// Renders every root of `doc`. Malformed indices and over-deep trees render nothing.
pub(crate) fn render_document(t: &Theme, plugin: &str, doc: &UiDocument) -> El {
    let mut out = col().w_full().min_w(0.0).gap(8.0);
    let mut budget = MAX_UI_NODES.min(doc.nodes.len() * 2 + 1);
    for &root in &doc.roots {
        out = out.child(node(t, plugin, doc, root, 0, &mut budget));
    }
    out
}

fn node_key(plugin: &str, id: &str, idx: usize) -> String {
    if id.is_empty() {
        format!("{plugin}:#{idx}")
    } else {
        format!("{plugin}:{id}")
    }
}

fn children(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
) -> Vec<El> {
    let Some(n) = doc.nodes.get(idx) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(n.children.len());
    for &c in &n.children {
        out.push(node(t, plugin, doc, c, depth + 1, budget));
    }
    out
}

/// Renders node `idx`. `budget` caps the nodes rendered, so a cyclic or shared-child
/// document stays bounded.
fn node(
    t: &Theme,
    plugin: &str,
    doc: &UiDocument,
    idx: usize,
    depth: usize,
    budget: &mut usize,
) -> El {
    let Some(n) = doc.nodes.get(idx) else {
        return el();
    };
    if depth > MAX_UI_DEPTH || *budget == 0 {
        return el();
    }
    *budget -= 1;
    let key = node_key(plugin, &n.id, idx);
    let tone = t.proto_face(n.face);
    let press = n.action.clone().map(|action| {
        let plugin = plugin.to_owned();
        move |s: &mut UiState| {
            s.host.command(UiCommand::PluginAction {
                plugin: plugin.clone(),
                action: action.clone(),
            });
        }
    });
    let built = match n.kind {
        NodeKind::Header => col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(n.text.clone())
                            .font(TextStyle::new(14.0, 700.0))
                            .color(tone)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(n.detail.clone())
                            .font(TextStyle::new(11.0, 500.0))
                            .color(t.muted)
                            .nowrap(),
                    ),
            )
            .child(el().w_full().h(1.0).fill(t.border))
            .children(children(t, plugin, doc, idx, depth, budget)),
        NodeKind::Section => col()
            .w_full()
            .pt(6.0)
            .gap(4.0)
            .child(
                text(n.text.to_uppercase())
                    .font(TextStyle::new(10.5, 700.0))
                    .color(t.muted)
                    .w_full()
                    .min_w(0.0)
                    .truncate(),
            )
            .children(children(t, plugin, doc, idx, depth, budget)),
        NodeKind::Row => row().w_full().gap(6.0).children(
            children(t, plugin, doc, idx, depth, budget)
                .into_iter()
                .map(|c| col().grow(1.0).min_w(0.0).child(c)),
        ),
        NodeKind::Col => col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .children(children(t, plugin, doc, idx, depth, budget)),
        NodeKind::Text => text(n.text.clone())
            .font(TextStyle::new(12.0, 400.0))
            .color(tone)
            .wrap(),
        NodeKind::Metric => col()
            .grow(1.0)
            .min_w(0.0)
            .px(9.0)
            .py(7.0)
            .gap(2.0)
            .radius(7.0)
            .fill(t.surface_alt)
            .child(
                text(n.detail.clone())
                    .font(TextStyle::new(16.0, 700.0))
                    .color(tone),
            )
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(10.5, 500.0))
                    .color(t.muted)
                    .truncate(),
            ),
        // Label truncates on the left; the detail (a count or line number) keeps its width
        // on the right, so long headings never overflow the sidebar or collide with it.
        NodeKind::Button => row()
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .clip_x()
            .fill(if n.active { t.accent } else { t.surface_alt })
            .border(1.0, if n.active { t.accent } else { t.border })
            .press_scale(0.97)
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(12.0, 550.0))
                    .color(if n.active { t.bg } else { t.text })
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .children((!n.detail.is_empty()).then(|| {
                text(n.detail.clone())
                    .font(TextStyle::new(10.5, 500.0).mono())
                    .color(if n.active { t.bg } else { t.muted })
                    .nowrap()
            })),
        NodeKind::Badge => el()
            .px(7.0)
            .py(2.0)
            .radius(9.0)
            .fill(tone.alpha(0.16))
            .child(
                text(if n.detail.is_empty() {
                    n.text.clone()
                } else {
                    format!("{} {}", n.text, n.detail)
                })
                .font(TextStyle::new(10.5, 650.0))
                .color(tone),
            ),
        NodeKind::Divider => el().w_full().h(1.0).fill(t.border),
    };
    let mut built = built.key(key).motion(motion::SNAPPY);
    if let Some(f) = press {
        built = built.press_scale(0.97).on_press(f);
    }
    built
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePalette;
    use zeile_protocol::UiNode;

    #[test]
    fn malformed_documents_render_without_panicking() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut header = UiNode::new("h", NodeKind::Header);
        header.children = vec![0, 7];
        let doc = UiDocument {
            roots: vec![0, 3],
            nodes: vec![header],
        };
        let _ = render_document(&t, "outline", &doc);
    }
}
