//! A plugin view as text: the indented outline a client reads instead of a screenshot.

use std::fmt::Write as _;

use zeile_protocol::{Action, Face, PluginView, UiDocument, UiNode};

/// Longest outline, in bytes.
pub const MAX_OUTLINE_BYTES: usize = 16 * 1024;
/// Most panel nodes one outline lists.
pub const MAX_OUTLINE_NODES: usize = 400;
/// Most generated lines, surfaces or keys one outline lists of each.
const MAX_OUTLINE_ITEMS: usize = 60;
/// Longest text shown for one node.
const MAX_OUTLINE_TEXT: usize = 160;
const MAX_OUTLINE_DEPTH: usize = 32;

/// `text` cut to at most `max` bytes, ending in `…` when something was dropped.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Text in quotes on one line. `escape_debug` keeps control and direction-changing
/// characters from disguising the outline.
fn quoted(text: &str) -> String {
    format!("\"{}\"", clip(text, MAX_OUTLINE_TEXT).escape_debug())
}

fn action(action: &Action) -> String {
    let mut out = format!("-> {}", clip(&action.name, MAX_OUTLINE_TEXT).escape_debug());
    match (action.int_arg != 0, action.text_arg.is_empty()) {
        (false, true) => {}
        (true, true) => _ = write!(out, "({})", action.int_arg),
        (false, false) => _ = write!(out, "({})", quoted(&action.text_arg)),
        (true, false) => _ = write!(out, "({}, {})", action.int_arg, quoted(&action.text_arg)),
    }
    out
}

/// `Button #start "Start" icon=play active -> toggle`.
fn node(node: &UiNode) -> String {
    let mut out = format!("{:?}", node.kind);
    if !node.id.is_empty() {
        let _ = write!(out, " #{}", clip(&node.id, MAX_OUTLINE_TEXT).escape_debug());
    }
    if !node.text.is_empty() {
        let _ = write!(out, " {}", quoted(&node.text));
    }
    if !node.detail.is_empty() {
        let _ = write!(out, " detail={}", quoted(&node.detail));
    }
    if node.value != 0 || node.max != 0 {
        let _ = write!(out, " value={}", node.value);
        if node.max != 0 {
            let _ = write!(out, "/{}", node.max);
        }
    }
    if !node.values.is_empty() {
        let shown: Vec<String> = node.values.iter().take(8).map(i64::to_string).collect();
        let more = if node.values.len() > 8 { ",…" } else { "" };
        let _ = write!(out, " values=[{}{more}]", shown.join(","));
    }
    if !node.icon.is_empty() {
        let _ = write!(out, " icon={}", clip(&node.icon, 48).escape_debug());
    }
    if node.face != Face::Default {
        let _ = write!(out, " face={:?}", node.face);
    }
    if node.active {
        out.push_str(" active");
    }
    if let Some(a) = &node.action {
        let _ = write!(out, " {}", action(a));
    }
    out
}

struct Outline {
    out: String,
    /// Nodes left to list. Also ends a document whose children form a loop.
    nodes: usize,
    cut: bool,
}

impl Outline {
    fn line(&mut self, depth: usize, text: &str) {
        let indent = 2 * depth;
        if self.cut || self.out.len() + indent + text.len() + 1 > MAX_OUTLINE_BYTES {
            self.cut = true;
            return;
        }
        let _ = writeln!(self.out, "{:indent$}{text}", "");
    }

    fn panel(&mut self, panel: &UiDocument, index: usize, depth: usize) {
        let Some(item) = panel.nodes.get(index) else {
            return;
        };
        if self.cut || self.nodes == 0 || depth > MAX_OUTLINE_DEPTH {
            self.cut = true;
            return;
        }
        self.nodes -= 1;
        self.line(depth, &node(item));
        for child in &item.children {
            self.panel(panel, *child, depth + 1);
        }
    }

    fn list<T>(
        &mut self,
        title: &str,
        items: impl ExactSizeIterator<Item = T>,
        each: impl Fn(T) -> String,
    ) {
        let total = items.len();
        if total == 0 {
            return;
        }
        self.line(0, title);
        for item in items.take(MAX_OUTLINE_ITEMS) {
            self.line(1, &each(item));
        }
        if total > MAX_OUTLINE_ITEMS {
            self.line(1, &format!("… {} more", total - MAX_OUTLINE_ITEMS));
        }
    }
}

/// The view as an indented outline: each panel node with its kind, id, text, value and
/// action, each surface with its slot and line, then generated lines and keys. At most
/// [`MAX_OUTLINE_BYTES`] and [`MAX_OUTLINE_NODES`]; a cut outline says so at the end.
///
/// ```text
/// title "Timer"
/// panel
///   Col #root
///     Text #digits "25:00" face=Heading
///     Button #start "Start" icon=play -> toggle
/// surfaces
///   status Text #chip "25:00" -> toggle
///   gutter line 12 Badge #mark "!"
/// ```
pub fn outline_view(view: &PluginView) -> String {
    let mut o = Outline {
        out: String::new(),
        nodes: MAX_OUTLINE_NODES,
        cut: false,
    };
    if !view.title.is_empty() {
        o.line(0, &format!("title {}", quoted(&view.title)));
    }
    let panel = &view.panel;
    if !panel.roots.is_empty() {
        o.line(0, "panel");
        for root in &panel.roots {
            o.panel(panel, *root, 1);
        }
    }
    if !panel.graph_nodes.is_empty() {
        o.line(
            0,
            &format!(
                "graph {} nodes, {} links",
                panel.graph_nodes.len(),
                panel.graph_edges.len()
            ),
        );
    }
    o.list("surfaces", view.surfaces.iter(), |surface| {
        let slot = clip(&surface.slot, MAX_OUTLINE_TEXT);
        let slot = slot.escape_debug();
        if surface.line >= 0 {
            format!("{slot} line {} {}", surface.line, node(&surface.node))
        } else {
            format!("{slot} {}", node(&surface.node))
        }
    });
    o.list("lines", view.lines.iter(), |line| {
        let mut out = format!(
            "{:indent$}{}",
            "",
            quoted(&line.text),
            indent = { 2 * line.depth.min(MAX_OUTLINE_DEPTH) }
        );
        if let Some(a) = &line.action {
            let _ = write!(out, " {}", action(a));
        }
        out
    });
    o.list("keys", view.keys.iter(), |(key, a)| {
        format!("{} {}", clip(key, 48).escape_debug(), action(a))
    });
    if let Some(source) = &view.source {
        o.line(
            0,
            &format!(
                "source view: {} highlights, {} blocks",
                source.highlights.len(),
                source.blocks.len()
            ),
        );
    }
    if let Some(tools) = &view.language_tools {
        o.line(
            0,
            &format!(
                "language tools: {} completions, {} diagnostics, {} symbols",
                tools.completions.len(),
                tools.diagnostics.len(),
                tools.symbols.len()
            ),
        );
    }
    if o.cut {
        o.out.push_str("… the rest is not shown\n");
    }
    if o.out.is_empty() {
        o.out.push_str("(empty view)\n");
    }
    o.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_protocol::{NodeKind, Surface};

    fn view(nodes: Vec<UiNode>, roots: Vec<usize>) -> PluginView {
        PluginView {
            title: "Timer".into(),
            panel: UiDocument {
                roots,
                nodes,
                ..UiDocument::default()
            },
            ..PluginView::default()
        }
    }

    #[test]
    fn an_outline_shows_ids_texts_values_actions_and_slots() {
        let mut root = UiNode::new("root", NodeKind::Col);
        root.children = vec![1, 2];
        let mut meter = UiNode::new("left", NodeKind::Meter);
        (meter.text, meter.value, meter.max) = ("Left".into(), 5, 25);
        let mut button = UiNode::new("start", NodeKind::Button);
        button.text = "Start\u{202E}\n".into();
        button.action = Some(Action::new("go").with_int(3).with_text("x"));
        let mut chip = UiNode::new("chip", NodeKind::Badge);
        chip.text = "25:00".into();
        let mut view = view(vec![root, meter, button], vec![0]);
        for (slot, line) in [("status", -1), ("gutter", 12)] {
            view.surfaces.push(Surface {
                slot: slot.into(),
                node: chip.clone(),
                line,
            });
        }
        view.keys.insert("s".into(), Action::new("go"));
        assert_eq!(
            outline_view(&view),
            r#"title "Timer"
panel
  Col #root
    Meter #left "Left" value=5/25
    Button #start "Start\u{202e}\n" -> go(3, "x")
surfaces
  status Badge #chip "25:00"
  gutter line 12 Badge #chip "25:00"
keys
  s -> go
"#
        );
        assert_eq!(outline_view(&PluginView::default()), "(empty view)\n");
    }

    #[test]
    fn an_outline_is_bounded_even_for_a_loop_or_huge_text() {
        let mut looped = UiNode::new("loop", NodeKind::Col);
        looped.children = vec![0, 0, 7];
        let text = outline_view(&view(vec![looped], vec![0]));
        assert!(text.ends_with("… the rest is not shown\n"), "{text}");
        assert!(text.lines().count() <= MAX_OUTLINE_NODES + 3);

        let nodes: Vec<UiNode> = (0..4000)
            .map(|i| {
                let mut n = UiNode::new(format!("n{i}"), NodeKind::Text);
                n.text = "ü".repeat(10_000);
                n
            })
            .collect();
        let text = outline_view(&view(nodes, (0..4000).collect()));
        assert!(text.len() <= MAX_OUTLINE_BYTES + 64, "{}", text.len());
        assert!(text.contains("not shown"));
    }
}
