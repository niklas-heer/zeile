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
                            .min_w(0.0)
                            .truncate(),
                    ),
            )
            .child(el().w_full().h(1.0).fill(t.border))
            .children(children(t, plugin, doc, idx, depth, budget)),
        // A heading-faced section (an inspector plugin card) keeps its own casing and reads
        // as a title; others are small uppercase group labels.
        NodeKind::Section if n.face == zeile_protocol::Face::Heading => col()
            .w_full()
            .pt(8.0)
            .gap(6.0)
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(13.0, 700.0))
                    .color(t.text)
                    .w_full()
                    .min_w(0.0)
                    .truncate(),
            )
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
        // Badges keep their natural width; everything else shares the rest. A row of only
        // badges wraps, so capability lists never overflow the sidebar.
        NodeKind::Row => {
            let kinds: Vec<Option<NodeKind>> = n
                .children
                .iter()
                .map(|&c| doc.nodes.get(c).map(|k| k.kind))
                .collect();
            let all_badges = !kinds.is_empty() && kinds.iter().all(|k| *k == Some(NodeKind::Badge));
            let all_buttons =
                !kinds.is_empty() && kinds.iter().all(|k| *k == Some(NodeKind::Button));
            let has_metric = kinds.contains(&Some(NodeKind::Metric));
            let built = children(t, plugin, doc, idx, depth, budget);
            let mut r = row()
                .w_full()
                .min_w(0.0)
                .gap(if all_buttons { 4.0 } else { 6.0 });
            if !has_metric {
                r = r.center_y();
            }
            if all_badges {
                r = r.flex_wrap().gaps(5.0, 5.0);
            }
            r.children(built.into_iter().zip(kinds).map(|(c, kind)| {
                if kind == Some(NodeKind::Badge) {
                    el().min_w(0.0).shrink().child(c)
                } else {
                    col().grow(1.0).min_w(0.0).child(c)
                }
            }))
        }
        NodeKind::Col => col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .children(children(t, plugin, doc, idx, depth, budget)),
        NodeKind::Text => text(n.text.clone())
            .font(TextStyle::new(12.0, 400.0))
            .color(tone)
            .min_w(0.0)
            .wrap(),
        NodeKind::Metric => col()
            .grow(1.0)
            .min_w(0.0)
            .px(8.0)
            .py(7.0)
            .gap(2.0)
            .radius(7.0)
            .fill(t.surface_alt)
            .child(
                // Long values (`412h 5m`) step down a size so a row of four still fits.
                text(n.detail.clone())
                    .font(TextStyle::new(
                        if n.detail.chars().count() > 6 {
                            13.5
                        } else {
                            16.0
                        },
                        700.0,
                    ))
                    .color(tone)
                    .min_w(0.0)
                    .truncate(),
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
            .px(7.0)
            .py(6.0)
            .gap(6.0)
            .radius(7.0)
            .center_y()
            .clip_x()
            .fill(if n.active { t.accent } else { t.surface_alt })
            .border(1.0, if n.active { t.accent } else { t.border })
            .press_scale(0.97)
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(12.0, 550.0))
                    .color(if n.active { t.on_accent } else { t.text })
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .children((!n.detail.is_empty()).then(|| {
                text(n.detail.clone())
                    .font(TextStyle::new(10.5, 500.0).mono())
                    .color(if n.active { t.on_accent } else { t.muted })
                    .min_w(0.0)
                    .truncate()
            })),
        // A crisp tonal pill: tinted fill, a hairline of the same tone, never wider than
        // its row.
        NodeKind::Badge => el()
            .min_w(0.0)
            .px(7.0)
            .py(2.0)
            .radius(9.0)
            .fill(tone.alpha(if t.dark { 0.16 } else { 0.13 }))
            .border(1.0, tone.alpha(0.32))
            .clip_x()
            .child(
                text(if n.detail.is_empty() {
                    n.text.clone()
                } else {
                    format!("{} {}", n.text, n.detail)
                })
                .font(TextStyle::new(10.5, 650.0))
                .color(tone)
                .min_w(0.0)
                .truncate(),
            ),
        NodeKind::Divider => el().w_full().h(1.0).my(2.0).fill(t.border.alpha(0.8)),
        // Label left, detail right, then a rounded track with a tonal fill.
        NodeKind::Meter => {
            let frac = n.meter_fraction().clamp(0.0, 1.0);
            let fill_tone = if n.face == zeile_protocol::Face::Default {
                t.accent
            } else {
                tone
            };
            let mut track = el()
                .w_full()
                .h(6.0)
                .radius(3.0)
                .fill(t.border.alpha(if t.dark { 0.7 } else { 0.55 }))
                .clip_rounded(3.0);
            if frac > 0.0 {
                track = track.child(
                    el().w_frac(frac.max(0.02))
                        .h(6.0)
                        .radius(3.0)
                        .fill(fill_tone),
                );
            }
            col()
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(n.text.clone())
                                .font(TextStyle::new(11.5, 600.0))
                                .color(t.text)
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .truncate(),
                        )
                        .children((!n.detail.is_empty()).then(|| {
                            text(n.detail.clone())
                                .font(TextStyle::new(10.5, 500.0).mono())
                                .color(t.muted)
                                .min_w(0.0)
                                .truncate()
                        })),
                )
                .child(track)
        }
        NodeKind::Sparkline => sparkline(t, n),
        NodeKind::HeroCard => hero_card(t, n, press.is_some()),
    };
    let mut built = built.key(key).motion(motion::SNAPPY);
    if let Some(f) = press {
        built = built.press_scale(0.97).on_press(f);
    }
    built
}

/// The tone of a node that defaults to the accent when its face is `Default`.
fn accent_tone(t: &Theme, face: zeile_protocol::Face) -> rune::Color {
    if face == zeile_protocol::Face::Default {
        t.accent
    } else {
        t.proto_face(face)
    }
}

/// Height of the bar area of a sparkline card.
const SPARK_H: f32 = 44.0;

/// A labeled bar chart: label left, summary right, then rounded tonal bars that rise from a
/// common baseline. The newest bar is drawn at full strength, older ones softer.
fn sparkline(t: &Theme, n: &zeile_protocol::UiNode) -> El {
    let tone = accent_tone(t, n.face);
    let fractions = n.sparkline_fractions();
    let last = fractions.len().saturating_sub(1);
    let mut bars = row().w_full().h(SPARK_H).gap(3.0).min_w(0.0);
    for (i, f) in fractions.iter().enumerate() {
        let f = if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar = if f <= 0.0 {
            el().w_full().h(2.0).radius(1.0).fill(t.border.alpha(0.9))
        } else {
            el().w_full()
                .h((f * SPARK_H).max(3.0))
                .radius(2.5)
                .fill(if i == last { tone } else { tone.alpha(0.55) })
        };
        bars = bars.child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .h(SPARK_H)
                .justify_end()
                .child(bar),
        );
    }
    if fractions.is_empty() {
        bars = bars.child(el().w_full().h(2.0).radius(1.0).fill(t.border));
    }
    col()
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(9.0)
        .gap(8.0)
        .radius(9.0)
        .fill(t.surface_alt)
        .border(1.0, t.border.alpha(0.8))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(11.5, 650.0))
                        .color(t.text)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(10.5, 600.0).mono())
                        .color(tone)
                        .min_w(0.0)
                        .truncate()
                })),
        )
        .child(bars)
}

/// A standout card: a tinted, softly lit surface turned a hair away from the viewer, with
/// an accent rule, a bold headline, and a quiet subtitle. Lifts slightly under the pointer
/// when it is pressable.
fn hero_card(t: &Theme, n: &zeile_protocol::UiNode, pressable: bool) -> El {
    let tone = accent_tone(t, n.face);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(13.0)
        .gap(5.0)
        .radius(12.0)
        .fill(tone.alpha(if t.dark { 0.17 } else { 0.11 }))
        .border(1.0, tone.alpha(0.5))
        .shadow(10.0, 26.0, t.shadow)
        .shadow(1.0, 2.0, tone.alpha(0.18))
        .perspective(900.0)
        .rotate_y(-0.045)
        .child(el().w(30.0).h(3.0).radius(1.5).fill(tone))
        .child(
            text(n.text.clone())
                .font(TextStyle::new(18.0, 800.0))
                .color(t.text)
                .w_full()
                .min_w(0.0)
                .wrap(),
        )
        .children((!n.detail.is_empty()).then(|| {
            text(n.detail.clone())
                .font(TextStyle::new(11.5, 500.0))
                .color(t.muted)
                .w_full()
                .min_w(0.0)
                .wrap()
        }));
    if pressable {
        card = card
            .hover_scale(1.012)
            .hover_border(tone.alpha(0.85))
            .hover_motion(motion::SNAPPY, motion::SNAPPY);
    }
    card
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
            ..UiDocument::default()
        };
        let _ = render_document(&t, "outline", &doc);
    }

    #[test]
    fn meters_badges_and_dividers_render_for_any_numbers() {
        let t = Theme::from_palette(&ThemePalette::light());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4];
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                UiNode::meter(
                    "m",
                    "fuel",
                    3_700,
                    1_000_000,
                    "163µs",
                    zeile_protocol::Face::Accent,
                ),
                UiNode::meter("over", "over", 9, 3, "", zeile_protocol::Face::Error),
                UiNode::badge("b", "Running", zeile_protocol::Face::Success),
                UiNode::divider("d"),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "inspector", &doc);
    }

    #[test]
    fn sparklines_and_hero_cards_render_for_any_numbers() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4];
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                UiNode::sparkline(
                    "s",
                    "Last 14 days",
                    vec![0, 3, -4, 9, i64::MAX],
                    "2h 14m",
                    zeile_protocol::Face::Accent,
                ),
                UiNode::sparkline("empty", "", Vec::new(), "", zeile_protocol::Face::Default),
                UiNode::hero_card(
                    "h",
                    "128 hours",
                    "Your year in Zeile",
                    zeile_protocol::Face::Accent,
                )
                .with_action(zeile_protocol::Action::new("open")),
                UiNode::hero_card("h2", "", "", zeile_protocol::Face::Default),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "wrapped", &doc);
    }
}
