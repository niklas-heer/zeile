//! Plugin panels: a `zeile_protocol::UiDocument` flat node arena mapped to Rune elements.

use rune::tok::{TextStyle, motion};
use rune::{Color, El, ScrollSpec, col, el, row, text};
use zeile_core::CommandId;
use zeile_protocol::{MAX_UI_DEPTH, MAX_UI_NODES, NodeKind, UiDocument, UiNode};

use crate::host::UiCommand;
use crate::icons;
use crate::state::UiState;
use crate::theme::Theme;

/// Indent of one nesting level of a list item.
const LIST_INDENT: f32 = 14.0;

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
        // Panel titles are neutral text, never the accent: the accent belongs to focus.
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
                            .font(TextStyle::new(13.0, 600.0))
                            .color(t.text)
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
            .child(el().w_full().h(1.0).fill(t.hairline))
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
        NodeKind::ListItem => list_item(t, n, press.is_some()),
        NodeKind::StatLine => row()
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .radius(6.0)
            .fill(t.raised)
            .child(
                text(n.text.clone())
                    .font(TextStyle::new(11.5, 500.0))
                    .color(t.muted)
                    .min_w(0.0)
                    .truncate(),
            ),
        NodeKind::Empty => empty_state(t, n, press.is_some()),
    };
    let mut built = built.key(key).motion(motion::SNAPPY);
    if let Some(f) = press {
        // List rows answer with a fill, not a squeeze: they sit flush in a column.
        if n.kind != NodeKind::ListItem {
            built = built.press_scale(0.97);
        }
        built = built.on_press(f);
    }
    built
}

/// One row of a list or tree: nesting, icon, truncated label, the whole detail on the
/// right. The active row carries a soft accent wash and a 2pt bar at its left edge.
fn list_item(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let indent = n.indent_level() as f32 * LIST_INDENT;
    let icon_name = if n.icon_is_valid() {
        n.icon.as_str()
    } else {
        ""
    };
    let tint = if n.active {
        t.accent
    } else if n.face == zeile_protocol::Face::Default {
        icons::file_tone(t, icon_name)
    } else {
        t.proto_face(n.face)
    };
    let mut r = row()
        .w_full()
        .min_w(0.0)
        .h(26.0)
        .pl(8.0 + indent)
        .pr(8.0)
        .gap(7.0)
        .radius(6.0)
        .center_y()
        .clip_x();
    if n.active {
        r = r.fill(t.accent_soft).child(
            el().absolute(0.0, 5.0)
                .w(2.0)
                .h(16.0)
                .radius(1.0)
                .fill(t.accent),
        );
    }
    if pressable {
        r = r.hover_fill(if n.active {
            t.accent_soft
        } else {
            t.active_row
        });
    }
    if !icon_name.is_empty() {
        r = r.child(icons::glyph(icon_name, 14.0, tint));
    }
    r.child(
        text(n.text.clone())
            .font(TextStyle::new(12.5, if n.active { 600.0 } else { 450.0 }))
            .color(if n.active || n.face == zeile_protocol::Face::Default {
                t.text
            } else {
                t.proto_face(n.face)
            })
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate(),
    )
    .children((!n.detail.is_empty()).then(|| {
        text(n.detail.clone())
            .font(TextStyle::new(11.0, 500.0).mono())
            .color(t.dim)
            .shrink_by(0.0)
            .nowrap()
    }))
}

/// A calm placeholder: a large quiet icon, the headline, a hint, and a button when the
/// plugin gave it an action.
fn empty_state(t: &Theme, n: &UiNode, pressable: bool) -> El {
    let icon_name = if n.icon_is_valid() {
        n.icon.as_str()
    } else {
        ""
    };
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .py(22.0)
        .px(12.0)
        .gap(8.0)
        .items_center();
    if !icon_name.is_empty() {
        c = c.child(
            el().size(44.0, 44.0)
                .radius(22.0)
                .fill(t.raised)
                .center()
                .child(icons::glyph(icon_name, 20.0, t.dim)),
        );
    }
    c = c.child(
        text(n.text.clone())
            .font(TextStyle::new(13.0, 600.0))
            .color(t.text)
            .align(rune::Align::Center)
            .min_w(0.0)
            .wrap(),
    );
    if !n.detail.is_empty() {
        c = c.child(
            text(n.detail.clone())
                .font(TextStyle::new(11.5, 450.0))
                .color(t.muted)
                .align(rune::Align::Center)
                .min_w(0.0)
                .wrap(),
        );
    }
    if pressable {
        let label = n
            .action
            .as_ref()
            .map(|a| humanize(&a.name))
            .unwrap_or_default();
        c = c.child(
            el().mt(4.0)
                .px(12.0)
                .py(5.0)
                .radius(7.0)
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .hover_fill(t.float)
                .child(
                    text(if label.is_empty() {
                        "Open".to_owned()
                    } else {
                        label
                    })
                    .font(TextStyle::new(11.5, 600.0))
                    .color(t.text),
                ),
        );
    }
    c
}

/// `open_file` -> `Open file`: an action name made readable for a button.
fn humanize(name: &str) -> String {
    let last = name.rsplit([':', '.']).next().unwrap_or(name);
    let words = last.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().chain(chars).collect::<String>()
    })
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

/// A plugin view that asked for the whole canvas ([`zeile_protocol::PanelLayout::Canvas`]):
/// Wrapped's showcase. The same nodes as the sidebar, laid out as a page: a spotlit hero, KPI
/// cards, a day-labeled sparkline, language bars, and the top badges, with Export and Close.
pub(crate) fn render_canvas(t: &Theme, plugin: &str, doc: &UiDocument) -> El {
    let mut page = col()
        .key(format!("canvas-{plugin}"))
        .w_full()
        .max_w(880.0)
        .min_w(0.0)
        .px(40.0)
        .py(36.0)
        .gap(22.0);
    let mut budget = MAX_UI_NODES.min(doc.nodes.len() * 2 + 1);
    let mut titled = false;
    for &root in &doc.roots {
        let Some(n) = doc.nodes.get(root) else {
            continue;
        };
        let kinds: Vec<NodeKind> = n
            .children
            .iter()
            .filter_map(|&c| doc.nodes.get(c).map(|k| k.kind))
            .collect();
        let built = match n.kind {
            NodeKind::Header if !titled => {
                titled = true;
                canvas_title(t, n)
            }
            NodeKind::HeroCard => canvas_hero(t, n),
            NodeKind::Sparkline => canvas_sparkline(t, n),
            NodeKind::Row if !kinds.is_empty() && kinds.iter().all(|k| *k == NodeKind::Metric) => {
                kpi_row(t, doc, n)
            }
            NodeKind::Row if !kinds.is_empty() && kinds.iter().all(|k| *k == NodeKind::Badge) => {
                badge_shelf(t, doc, n)
            }
            NodeKind::Section if kinds.contains(&NodeKind::Meter) => language_bars(t, doc, n),
            _ => node(t, plugin, doc, root, 0, &mut budget),
        };
        page = page.child(built);
    }
    if !titled {
        page = col()
            .w_full()
            .max_w(880.0)
            .px(40.0)
            .pt(20.0)
            .child(canvas_actions(t))
            .child(page);
    }
    row()
        .key("canvas")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg)
        .radial_gradient(
            [0.5, 0.0],
            [720.0, 420.0],
            [
                (0.0, t.accent_glow.alpha(if t.dark { 0.22 } else { 0.14 })),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .scroll(ScrollSpec::default())
        .justify_center()
        .child(page)
}

/// Export PNG and Close.
fn canvas_actions(t: &Theme) -> El {
    let button = |key: &str, icon_name: &str, label: &str, primary: bool, cmd: CommandId| {
        let cmd = UiCommand::RunCommand(cmd);
        row()
            .key(key.to_owned())
            .px(11.0)
            .py(6.0)
            .gap(6.0)
            .radius(8.0)
            .center_y()
            .fill(if primary { t.accent } else { t.raised })
            .border(1.0, if primary { t.accent } else { t.hairline_strong })
            .hover_brightness(1.06)
            .press_scale(0.97)
            .label(label.to_owned())
            .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
            .child(icons::glyph(
                icon_name,
                14.0,
                if primary { t.on_accent } else { t.muted },
            ))
            .child(
                text(label.to_owned())
                    .font(TextStyle::new(12.0, 600.0))
                    .color(if primary { t.on_accent } else { t.text }),
            )
    };
    row()
        .gap(8.0)
        .center_y()
        .child(button(
            "canvas-export",
            "download",
            "Export PNG",
            true,
            CommandId::ExportWrappedPng,
        ))
        .child(button(
            "canvas-close",
            "x",
            "Close",
            false,
            CommandId::ToggleWrappedCanvas,
        ))
}

fn canvas_title(t: &Theme, n: &UiNode) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(30.0, 760.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                )
                .children((!n.detail.is_empty()).then(|| {
                    text(n.detail.clone())
                        .font(TextStyle::new(13.0, 500.0))
                        .color(t.muted)
                })),
        )
        .child(canvas_actions(t))
}

/// The hero under a radial spotlight.
fn canvas_hero(t: &Theme, n: &UiNode) -> El {
    let tone = accent_tone(t, n.face);
    col()
        .key("canvas-hero")
        .w_full()
        .min_w(0.0)
        .px(32.0)
        .py(30.0)
        .gap(8.0)
        .radius(18.0)
        .fill(t.raised)
        .radial_gradient(
            [0.22, 0.0],
            [520.0, 260.0],
            [
                (0.0, tone.alpha(if t.dark { 0.34 } else { 0.22 })),
                (0.55, tone.alpha(0.08)),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .border(1.0, t.hairline_strong)
        .shadow(18.0, 40.0, t.shadow)
        .child(
            text(n.text.clone())
                .font(TextStyle::new(40.0, 800.0))
                .color(t.text)
                .min_w(0.0)
                .wrap(),
        )
        .children((!n.detail.is_empty()).then(|| {
            text(n.detail.clone())
                .font(TextStyle::new(14.0, 500.0))
                .color(t.muted)
                .min_w(0.0)
                .wrap()
        }))
}

/// Metric tiles as KPI cards (the canvas is the only place they appear).
fn kpi_row(t: &Theme, doc: &UiDocument, n: &UiNode) -> El {
    let mut r = row().w_full().min_w(0.0).gap(12.0);
    for (i, &c) in n.children.iter().enumerate() {
        let Some(m) = doc.nodes.get(c) else { continue };
        let tone = accent_tone(t, m.face);
        r = r.child(
            col()
                .key(format!("kpi-{i}"))
                .grow(1.0)
                .min_w(0.0)
                .px(16.0)
                .py(14.0)
                .gap(4.0)
                .radius(12.0)
                .fill(t.raised)
                .border(1.0, t.hairline)
                .child(el().w(18.0).h(3.0).radius(1.5).fill(tone))
                .child(
                    text(m.detail.clone())
                        .font(TextStyle::new(26.0, 760.0))
                        .color(t.text)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(m.text.to_uppercase())
                        .font(TextStyle::new(10.5, 650.0))
                        .color(t.muted)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    r
}

/// Height of the canvas sparkline's plot area (bars reserve 22pt above for the peak label).
const CANVAS_SPARK_H: f32 = 126.0;
const CANVAS_SPARK_BAR_MAX_H: f32 = 102.0;

/// A day-labeled sparkline: gradient bars, the peak lit and labeled, `Today` at the end.
fn canvas_sparkline(t: &Theme, n: &UiNode) -> El {
    let tone = accent_tone(t, n.face);
    let fractions = n.sparkline_fractions();
    let peak = fractions
        .iter()
        .enumerate()
        .filter(|(_, f)| f.is_finite() && **f > 0.0)
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i);
    let count = fractions.len();
    let mut bars = row().w_full().h(CANVAS_SPARK_H).gap(5.0).min_w(0.0);
    let mut labels = row().w_full().gap(5.0).min_w(0.0);
    for (i, f) in fractions.iter().enumerate() {
        let f = if f.is_finite() {
            f.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let is_peak = Some(i) == peak;
        let bar = if f <= 0.0 {
            el().w_full().h(3.0).radius(1.5).fill(t.ruler_track)
        } else {
            let b = el()
                .w_full()
                .h((f * CANVAS_SPARK_BAR_MAX_H).max(4.0))
                .radius(4.0)
                .gradient(
                    if is_peak { tone } else { tone.alpha(0.78) },
                    tone.alpha(if is_peak { 0.55 } else { 0.22 }),
                );
            if is_peak {
                b.key("spark-peak").shadow(0.0, 14.0, tone.alpha(0.55))
            } else {
                b
            }
        };
        let mut cell = col()
            .grow(1.0)
            .min_w(0.0)
            .h(CANVAS_SPARK_H)
            .justify_end()
            .items_center()
            .gap(4.0);
        if is_peak && !n.values.is_empty() {
            let v = n.values.get(i).copied().unwrap_or_default();
            cell = cell.child(
                text(v.to_string())
                    .font(TextStyle::new(10.5, 700.0).mono())
                    .color(tone)
                    .nowrap(),
            );
        }
        bars = bars.child(cell.child(bar));
        let back = count - 1 - i;
        let label = match back {
            0 => "Today".to_owned(),
            _ if back.is_multiple_of(7) => format!("-{back}d"),
            _ => String::new(),
        };
        labels = labels.child(
            el().grow(1.0).min_w(0.0).items_center().child(
                text(label)
                    .font(TextStyle::new(10.0, 500.0))
                    .color(t.dim)
                    .nowrap(),
            ),
        );
    }
    col()
        .key("canvas-spark")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(10.0)
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .center_y()
                .child(
                    text(n.text.clone())
                        .font(TextStyle::new(13.0, 650.0))
                        .color(t.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    text(n.detail.clone())
                        .font(TextStyle::new(12.0, 650.0).mono())
                        .color(tone),
                ),
        )
        .child(bars)
        .child(labels)
}

/// A section of meters as language progress bars.
fn language_bars(t: &Theme, doc: &UiDocument, n: &UiNode) -> El {
    let mut c = col()
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.raised)
        .border(1.0, t.hairline)
        .child(
            text(n.text.clone())
                .font(TextStyle::new(13.0, 650.0))
                .color(t.text),
        );
    for &ci in &n.children {
        let Some(m) = doc.nodes.get(ci) else { continue };
        if m.kind != NodeKind::Meter {
            continue;
        }
        let frac = m.meter_fraction().clamp(0.0, 1.0);
        let tone = accent_tone(t, m.face);
        let mut track = el()
            .w_full()
            .h(8.0)
            .radius(4.0)
            .fill(t.ruler_track)
            .clip_rounded(4.0);
        if frac > 0.0 {
            track = track.child(
                el().w_frac(frac.max(0.02))
                    .h(8.0)
                    .radius(4.0)
                    .linear_gradient(
                        std::f32::consts::FRAC_PI_2,
                        [(0.0, tone.alpha(0.65)), (1.0, tone)],
                    ),
            );
        }
        c = c.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .center_y()
                .child(
                    text(m.text.clone())
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.text)
                        .w(110.0)
                        .truncate(),
                )
                .child(col().grow(1.0).min_w(0.0).child(track))
                .child(
                    text(m.detail.clone())
                        .font(TextStyle::new(11.0, 500.0).mono())
                        .color(t.muted)
                        .w(72.0)
                        .align(rune::Align::End)
                        .nowrap(),
                ),
        );
    }
    c
}

/// The closing badges (top theme, top keymap, peak hour) as large chips.
fn badge_shelf(t: &Theme, doc: &UiDocument, n: &UiNode) -> El {
    let mut r = row().w_full().min_w(0.0).flex_wrap().gaps(8.0, 8.0);
    for &ci in &n.children {
        let Some(b) = doc.nodes.get(ci) else { continue };
        let lower = b.text.to_ascii_lowercase();
        let icon_name = if lower.contains("theme") {
            "palette"
        } else if lower.contains("keymap") {
            "keyboard"
        } else if lower.contains("hour") {
            "clock"
        } else {
            "sparkles"
        };
        let tone = accent_tone(t, b.face);
        r = r.child(
            row()
                .px(12.0)
                .py(7.0)
                .gap(7.0)
                .radius(16.0)
                .center_y()
                .fill(t.raised)
                .border(1.0, t.hairline_strong)
                .child(icons::glyph(icon_name, 14.0, tone))
                .child(
                    text(b.text.clone())
                        .font(TextStyle::new(12.0, 600.0))
                        .color(t.text)
                        .nowrap(),
                ),
        );
    }
    r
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

    #[test]
    fn list_items_stat_lines_and_empty_states_render_for_any_input() {
        let t = Theme::from_palette(&ThemePalette::dark());
        let mut col = UiNode::new("c", NodeKind::Col);
        col.children = vec![1, 2, 3, 4, 5];
        let mut active = UiNode::list_item("a", "main.rs", "12").with_icon("file-rust");
        active.active = true;
        let doc = UiDocument {
            roots: vec![0],
            nodes: vec![
                col,
                active,
                UiNode::list_item("deep", "x", "")
                    .with_indent(i64::MAX)
                    .with_icon("../../evil"),
                UiNode::list_item("neg", "y", "").with_indent(-4),
                UiNode::stat_line("s", "9 notes · 21 links"),
                UiNode::empty_state("e", "search", "Nothing here", "Try another query")
                    .with_action(zeile_protocol::Action::new("vault:open_file")),
            ],
            ..UiDocument::default()
        };
        let _ = render_document(&t, "outline", &doc);
        let _ = render_canvas(&t, "wrapped", &doc);
        assert_eq!(humanize("vault:open_file"), "Open file");
        assert_eq!(humanize(""), "");
    }
}
