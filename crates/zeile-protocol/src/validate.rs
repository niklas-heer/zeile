//! Structural validation for plugin output before the host renders it.

use std::collections::HashMap;
use std::fmt;

use crate::abi::{
    EditorLayout, GenLine, MAX_SIDEBAR_HEIGHT, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_HEIGHT,
    MIN_SIDEBAR_WIDTH, NodeKind, PluginView, ThemeDef, UiDocument,
};

/// Most nodes a [`UiDocument`] may contain.
pub const MAX_UI_NODES: usize = 4096;
/// Deepest root-to-leaf path in a [`UiDocument`], counting the root as depth 1.
pub const MAX_UI_DEPTH: usize = 32;
/// Most lines a generated buffer may contain.
pub const MAX_GEN_LINES: usize = 100_000;
/// Largest [`GenLine::depth`].
pub const MAX_LINE_DEPTH: usize = 32;
/// Most knowledge-graph nodes a [`UiDocument`] may carry.
pub const MAX_GRAPH_NODES: usize = 256;
/// Most knowledge-graph edges a [`UiDocument`] may carry.
pub const MAX_GRAPH_EDGES: usize = 1024;
/// Most [`crate::UiNode::values`] a node may carry (a [`NodeKind::Sparkline`] of 90 days).
pub const MAX_SPARKLINE_VALUES: usize = 90;

/// Why a [`UiDocument`] was rejected. Indices refer to [`UiDocument::nodes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiDocumentError {
    TooManyNodes {
        count: usize,
        max: usize,
    },
    EmptyId {
        index: usize,
    },
    DuplicateId {
        id: String,
        first: usize,
        second: usize,
    },
    InvalidRoot {
        position: usize,
        index: usize,
    },
    InvalidChild {
        parent: usize,
        index: usize,
    },
    Cycle {
        index: usize,
    },
    /// A node is listed twice as a root, or has more than one parent, or is both a root
    /// and a child.
    SharedNode {
        index: usize,
    },
    /// A node is not reachable from any root.
    Orphan {
        index: usize,
    },
    TooDeep {
        index: usize,
        depth: usize,
        max: usize,
    },
    /// A leaf kind (`Text`, `Metric`, `Button`, `Badge`, `Divider`, `Meter`, `Sparkline`,
    /// `HeroCard`, `ListItem`, `StatLine`, `Empty`, `Toggle`, `TextInput`, `Progress`,
    /// `Slider`, `DrawRect`, `DrawCircle`, `DrawLine`, `DrawPath`, `DrawText`) lists
    /// children; only `Header`, `Section`, `Row`, `Col`, `Tabs`, `Tab`, `Table`, `TableRow`,
    /// `Grid`, `Drawing`, and `Split` may have them.
    LeafWithChildren {
        index: usize,
        kind: NodeKind,
    },
    /// A [`NodeKind::Drawing`] holds more than [`crate::UiNode::MAX_DRAWING_PRIMITIVES`]
    /// primitive children.
    TooManyDrawingPrimitives {
        index: usize,
        count: usize,
        max: usize,
    },
    /// A [`NodeKind::Drawing`] lists a child that is not a drawing primitive
    /// ([`NodeKind::is_drawing_primitive`]).
    InvalidDrawingChild {
        parent: usize,
        index: usize,
        kind: NodeKind,
    },
    /// A drawing primitive (`DrawRect`, `DrawCircle`, `DrawLine`, `DrawPath`, `DrawText`)
    /// appears outside a [`NodeKind::Drawing`] container.
    DrawingPrimitiveOutsideDrawing {
        index: usize,
        kind: NodeKind,
    },
    /// A drawing primitive carries malformed or out-of-bounds geometry or path data.
    InvalidDrawingPrimitive {
        index: usize,
        reason: &'static str,
    },
    /// A [`NodeKind::Split`] has the wrong number of panes, an unknown axis, or pane
    /// weights that do not match its panes.
    InvalidSplit {
        index: usize,
        reason: &'static str,
    },
    /// A node's `icon` is not empty and not a lowercase kebab-case name of at most
    /// [`crate::MAX_ICON_BYTES`] bytes (see [`crate::UiNode::icon_is_valid`]).
    InvalidIcon {
        index: usize,
        icon: String,
    },
    /// A node carries more than [`MAX_SPARKLINE_VALUES`] `values`.
    TooManyValues {
        index: usize,
        count: usize,
        max: usize,
    },
    TooManyGraphNodes {
        count: usize,
        max: usize,
    },
    TooManyGraphEdges {
        count: usize,
        max: usize,
    },
    /// Indices refer to [`UiDocument::graph_nodes`].
    EmptyGraphNodeId {
        index: usize,
    },
    DuplicateGraphNodeId {
        id: String,
        first: usize,
        second: usize,
    },
    /// Edge `index` of [`UiDocument::graph_edges`] names `endpoint`, which is no graph
    /// node id.
    DanglingGraphEdge {
        index: usize,
        endpoint: String,
    },
}

impl fmt::Display for UiDocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyNodes { count, max } => {
                write!(f, "panel has {count} nodes; the limit is {max}")
            }
            Self::EmptyId { index } => write!(f, "node {index} has an empty id"),
            Self::DuplicateId { id, first, second } => {
                write!(f, "nodes {first} and {second} share the id `{id}`")
            }
            Self::InvalidRoot { position, index } => {
                write!(
                    f,
                    "root {position} points at node {index}, which does not exist"
                )
            }
            Self::InvalidChild { parent, index } => {
                write!(f, "node {parent} lists child {index}, which does not exist")
            }
            Self::Cycle { index } => write!(f, "node {index} is part of a cycle"),
            Self::SharedNode { index } => write!(f, "node {index} has more than one parent"),
            Self::Orphan { index } => write!(f, "node {index} is not reachable from any root"),
            Self::TooDeep { index, depth, max } => {
                write!(f, "node {index} sits at depth {depth}; the limit is {max}")
            }
            Self::LeafWithChildren { index, kind } => write!(
                f,
                "node {index} is a {} and cannot have children",
                kind.name()
            ),
            Self::TooManyDrawingPrimitives { index, count, max } => write!(
                f,
                "drawing {index} has {count} primitives; the limit is {max}"
            ),
            Self::InvalidDrawingChild {
                parent,
                index,
                kind,
            } => write!(
                f,
                "drawing {parent} lists child {index} of kind {}, which is not a drawing primitive",
                kind.name()
            ),
            Self::DrawingPrimitiveOutsideDrawing { index, kind } => write!(
                f,
                "node {index} is a {} and must be a direct child of a Drawing",
                kind.name()
            ),
            Self::InvalidDrawingPrimitive { index, reason } => {
                write!(f, "drawing primitive {index} is invalid: {reason}")
            }
            Self::InvalidSplit { index, reason } => {
                write!(f, "split {index} is invalid: {reason}")
            }
            Self::InvalidIcon { index, icon } => write!(
                f,
                "node {index} has the icon `{}`; use a lowercase kebab-case name of at most {} bytes",
                icon.escape_debug(),
                crate::abi::MAX_ICON_BYTES
            ),
            Self::TooManyValues { index, count, max } => {
                write!(f, "node {index} has {count} values; the limit is {max}")
            }
            Self::TooManyGraphNodes { count, max } => {
                write!(f, "graph has {count} nodes; the limit is {max}")
            }
            Self::TooManyGraphEdges { count, max } => {
                write!(f, "graph has {count} edges; the limit is {max}")
            }
            Self::EmptyGraphNodeId { index } => {
                write!(f, "graph node {index} has an empty id")
            }
            Self::DuplicateGraphNodeId { id, first, second } => {
                write!(f, "graph nodes {first} and {second} share the id `{id}`")
            }
            Self::DanglingGraphEdge { index, endpoint } => write!(
                f,
                "graph edge {index} points at `{endpoint}`, which is no graph node"
            ),
        }
    }
}

impl std::error::Error for UiDocumentError {}

impl UiDocument {
    /// Check that the arena forms a bounded forest: unique non-empty ids, valid indices,
    /// no cycles, every node reachable from exactly one parent or root, depth at most
    /// [`MAX_UI_DEPTH`], at most [`MAX_UI_NODES`] nodes, children only on container kinds,
    /// at most [`MAX_SPARKLINE_VALUES`] values per node, and only well-formed icon names.
    /// The knowledge graph is checked by [`Self::validate_graph`].
    ///
    /// Numbers a host must clamp anyway (`indent`, `value`, `max`) and an unknown `layout`
    /// are not errors: read them through [`crate::UiNode::indent_level`],
    /// [`crate::UiNode::meter_fraction`], and [`Self::panel_layout`].
    pub fn validate(&self) -> Result<(), UiDocumentError> {
        self.validate_graph()?;
        self.validate_tree()
    }

    /// Check the knowledge graph: at most [`MAX_GRAPH_NODES`] nodes and
    /// [`MAX_GRAPH_EDGES`] edges, unique non-empty node ids, and every edge endpoint
    /// naming a node.
    pub fn validate_graph(&self) -> Result<(), UiDocumentError> {
        if self.graph_nodes.len() > MAX_GRAPH_NODES {
            return Err(UiDocumentError::TooManyGraphNodes {
                count: self.graph_nodes.len(),
                max: MAX_GRAPH_NODES,
            });
        }
        if self.graph_edges.len() > MAX_GRAPH_EDGES {
            return Err(UiDocumentError::TooManyGraphEdges {
                count: self.graph_edges.len(),
                max: MAX_GRAPH_EDGES,
            });
        }
        let mut ids: HashMap<&str, usize> = HashMap::with_capacity(self.graph_nodes.len());
        for (index, node) in self.graph_nodes.iter().enumerate() {
            if node.id.is_empty() {
                return Err(UiDocumentError::EmptyGraphNodeId { index });
            }
            if let Some(&first) = ids.get(node.id.as_str()) {
                return Err(UiDocumentError::DuplicateGraphNodeId {
                    id: node.id.clone(),
                    first,
                    second: index,
                });
            }
            ids.insert(&node.id, index);
        }
        for (index, edge) in self.graph_edges.iter().enumerate() {
            for endpoint in [&edge.from, &edge.to] {
                if !ids.contains_key(endpoint.as_str()) {
                    return Err(UiDocumentError::DanglingGraphEdge {
                        index,
                        endpoint: endpoint.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    fn validate_tree(&self) -> Result<(), UiDocumentError> {
        let n = self.nodes.len();
        if n > MAX_UI_NODES {
            return Err(UiDocumentError::TooManyNodes {
                count: n,
                max: MAX_UI_NODES,
            });
        }

        let mut ids: HashMap<&str, usize> = HashMap::with_capacity(n);
        for (index, node) in self.nodes.iter().enumerate() {
            if node.id.is_empty() {
                return Err(UiDocumentError::EmptyId { index });
            }
            if let Some(&first) = ids.get(node.id.as_str()) {
                return Err(UiDocumentError::DuplicateId {
                    id: node.id.clone(),
                    first,
                    second: index,
                });
            }
            ids.insert(&node.id, index);
        }

        for (position, &index) in self.roots.iter().enumerate() {
            if index >= n {
                return Err(UiDocumentError::InvalidRoot { position, index });
            }
            if self.nodes[index].kind.is_drawing_primitive() {
                return Err(UiDocumentError::DrawingPrimitiveOutsideDrawing {
                    index,
                    kind: self.nodes[index].kind,
                });
            }
        }
        for (parent, node) in self.nodes.iter().enumerate() {
            if let Some(&index) = node.children.iter().find(|&&c| c >= n) {
                return Err(UiDocumentError::InvalidChild { parent, index });
            }
            if !node.children.is_empty() && !node.kind.is_container() {
                return Err(UiDocumentError::LeafWithChildren {
                    index: parent,
                    kind: node.kind,
                });
            }
            if node.kind == NodeKind::Drawing {
                if node.children.len() > crate::abi::UiNode::MAX_DRAWING_PRIMITIVES {
                    return Err(UiDocumentError::TooManyDrawingPrimitives {
                        index: parent,
                        count: node.children.len(),
                        max: crate::abi::UiNode::MAX_DRAWING_PRIMITIVES,
                    });
                }
                for &child in &node.children {
                    let child_kind = self.nodes[child].kind;
                    if !child_kind.is_drawing_primitive() {
                        return Err(UiDocumentError::InvalidDrawingChild {
                            parent,
                            index: child,
                            kind: child_kind,
                        });
                    }
                }
            } else {
                for &child in &node.children {
                    let child_kind = self.nodes[child].kind;
                    if child_kind.is_drawing_primitive() {
                        return Err(UiDocumentError::DrawingPrimitiveOutsideDrawing {
                            index: child,
                            kind: child_kind,
                        });
                    }
                }
            }
            if node.kind.is_drawing_primitive() {
                validate_drawing_primitive(parent, node)?;
            }
            if node.kind == NodeKind::Split {
                validate_split(parent, node)?;
            }
            if node.values.len() > MAX_SPARKLINE_VALUES {
                return Err(UiDocumentError::TooManyValues {
                    index: parent,
                    count: node.values.len(),
                    max: MAX_SPARKLINE_VALUES,
                });
            }
            if !node.icon_is_valid() {
                return Err(UiDocumentError::InvalidIcon {
                    index: parent,
                    // Bound the echoed name: it is plugin-controlled.
                    icon: node.icon.chars().take(crate::abi::MAX_ICON_BYTES).collect(),
                });
            }
        }

        self.check_acyclic()?;

        let mut parents = vec![0_usize; n];
        for &root in &self.roots {
            parents[root] += 1;
        }
        for node in &self.nodes {
            for &child in &node.children {
                parents[child] += 1;
            }
        }
        if let Some(index) = parents.iter().position(|&p| p > 1) {
            return Err(UiDocumentError::SharedNode { index });
        }

        // The graph is now a forest, so a depth-first walk from the roots visits each
        // reachable node exactly once.
        let mut depth = vec![0_usize; n];
        let mut stack: Vec<usize> = self.roots.clone();
        for &root in &self.roots {
            depth[root] = 1;
        }
        while let Some(index) = stack.pop() {
            if depth[index] > MAX_UI_DEPTH {
                return Err(UiDocumentError::TooDeep {
                    index,
                    depth: depth[index],
                    max: MAX_UI_DEPTH,
                });
            }
            for &child in &self.nodes[index].children {
                depth[child] = depth[index] + 1;
                stack.push(child);
            }
        }
        if let Some(index) = depth.iter().position(|&d| d == 0) {
            return Err(UiDocumentError::Orphan { index });
        }
        Ok(())
    }

    /// Iterative three-color depth-first search over every node (reachable or not).
    fn check_acyclic(&self) -> Result<(), UiDocumentError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Mark {
            New,
            Active,
            Done,
        }
        let mut mark = vec![Mark::New; self.nodes.len()];
        for start in 0..self.nodes.len() {
            if mark[start] != Mark::New {
                continue;
            }
            // (node, next child position)
            let mut stack = vec![(start, 0_usize)];
            mark[start] = Mark::Active;
            while let Some(top) = stack.last_mut() {
                let (index, pos) = *top;
                if let Some(&child) = self.nodes[index].children.get(pos) {
                    top.1 += 1;
                    match mark[child] {
                        Mark::Active => return Err(UiDocumentError::Cycle { index: child }),
                        Mark::New => {
                            mark[child] = Mark::Active;
                            stack.push((child, 0));
                        }
                        Mark::Done => {}
                    }
                } else {
                    mark[index] = Mark::Done;
                    stack.pop();
                }
            }
        }
        Ok(())
    }

    /// Find a node by id.
    pub fn node_by_id(&self, id: &str) -> Option<(usize, &crate::abi::UiNode)> {
        self.nodes.iter().enumerate().find(|(_, n)| n.id == id)
    }
}

fn validate_split(index: usize, node: &crate::abi::UiNode) -> Result<(), UiDocumentError> {
    use crate::abi::UiNode;
    let bad = |reason: &'static str| UiDocumentError::InvalidSplit { index, reason };
    let panes = node.children.len();
    if !(UiNode::MIN_SPLIT_PANES..=UiNode::MAX_SPLIT_PANES).contains(&panes) {
        return Err(bad("a Split needs 2 to 8 pane children"));
    }
    if node.value != 0 && node.value != 1 {
        return Err(bad(
            "a Split's `value` must be 0 (side by side) or 1 (stacked)",
        ));
    }
    if !node.values.is_empty()
        && (node.values.len() != panes
            || node
                .values
                .iter()
                .any(|w| !(1..=UiNode::MAX_SPLIT_WEIGHT).contains(w)))
    {
        return Err(bad(
            "a Split's `values` must be empty or hold one weight in 1..=10000 per pane",
        ));
    }
    Ok(())
}

fn validate_drawing_primitive(
    index: usize,
    node: &crate::abi::UiNode,
) -> Result<(), UiDocumentError> {
    let bad = |reason: &'static str| UiDocumentError::InvalidDrawingPrimitive { index, reason };
    match node.kind {
        NodeKind::DrawRect => {
            if !matches!(node.values.len(), 4 | 5) {
                return Err(bad(
                    "DrawRect requires 4 or 5 values: [x, y, w, h] or [x, y, w, h, radius]",
                ));
            }
            if node.values[2] <= 0 || node.values[3] <= 0 {
                return Err(bad("DrawRect width and height must be positive"));
            }
            if node.values.get(4).is_some_and(|&r| r < 0) {
                return Err(bad("DrawRect corner radius cannot be negative"));
            }
        }
        NodeKind::DrawCircle => {
            if !matches!(node.values.len(), 3 | 4) {
                return Err(bad(
                    "DrawCircle requires 3 or 4 values: [cx, cy, r] or [cx, cy, rx, ry]",
                ));
            }
            if node.values[2] <= 0 || node.values.get(3).is_some_and(|&ry| ry <= 0) {
                return Err(bad("DrawCircle radii must be positive"));
            }
        }
        NodeKind::DrawLine => {
            if node.values.len() < 4 || !node.values.len().is_multiple_of(2) {
                return Err(bad(
                    "DrawLine requires an even list of at least 4 coordinates [x1, y1, x2, y2, ...]",
                ));
            }
            if node.max > 0 && node.values.len() < 6 {
                return Err(bad(
                    "filled DrawLine polygon requires at least 3 points (6 coordinates)",
                ));
            }
        }
        NodeKind::DrawPath => {
            if node.values.len() > 3 {
                return Err(bad(
                    "DrawPath accepts at most 3 style flags in `values`: [fill_rule, line_cap, line_join]",
                ));
            }
            crate::abi::UiNode::validate_draw_path(&node.detail).map_err(bad)?;
        }
        NodeKind::DrawText => {
            if !matches!(node.values.len(), 2 | 3) {
                return Err(bad(
                    "DrawText requires 2 or 3 values: [x, y] or [x, y, align]",
                ));
            }
            if node.text.is_empty()
                || node.text.len() > crate::abi::UiNode::MAX_DRAW_TEXT_BYTES
                || node.text.contains(['\n', '\r'])
            {
                return Err(bad(
                    "DrawText requires a non-empty single-line `text` of at most 256 bytes",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Why a [`ThemeDef`] was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    /// `name` is empty or contains characters outside `[a-z0-9_-]`.
    InvalidName(String),
    /// A color field is not a `#RRGGBB` hex string.
    InvalidColor { field: &'static str, value: String },
    /// `style` names something that does not exist or is out of range.
    Style(crate::StyleError),
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(
                f,
                "invalid theme name `{name}`: use lowercase letters, digits, `-`, and `_`"
            ),
            Self::InvalidColor { field, value } => {
                write!(f, "`{field}` is `{value}`; expected a `#RRGGBB` hex color")
            }
            Self::Style(error) => write!(f, "style: {error}"),
        }
    }
}

impl std::error::Error for ThemeError {}

impl ThemeDef {
    /// Check that the name is a non-empty `[a-z0-9_-]+` and every color is `#RRGGBB`.
    pub fn validate(&self) -> Result<(), ThemeError> {
        let name_ok = !self.name.is_empty()
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !name_ok {
            return Err(ThemeError::InvalidName(self.name.clone()));
        }
        for (field, value) in self.colors() {
            if Self::parse_hex(value).is_none() {
                return Err(ThemeError::InvalidColor {
                    field,
                    value: value.to_owned(),
                });
            }
        }
        self.style.validate().map_err(ThemeError::Style)
    }
}

/// Why an [`EditorLayout`] was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// `sidebar_width` is outside [`MIN_SIDEBAR_WIDTH`]`..=`[`MAX_SIDEBAR_WIDTH`].
    SidebarWidth(u32),
    /// `sidebar_height` is outside [`MIN_SIDEBAR_HEIGHT`]`..=`[`MAX_SIDEBAR_HEIGHT`].
    SidebarHeight(u32),
    /// `sidebar_panel` is not empty and not a plugin name (`[a-z0-9_]+`).
    SidebarPanel(String),
    Panels,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SidebarWidth(width) => write!(
                f,
                "sidebar_width is {width}; it must be between {MIN_SIDEBAR_WIDTH} and \
                 {MAX_SIDEBAR_WIDTH} px"
            ),
            Self::SidebarHeight(height) => write!(
                f,
                "sidebar_height is {height}; it must be between {MIN_SIDEBAR_HEIGHT} and \
                 {MAX_SIDEBAR_HEIGHT} px"
            ),
            Self::Panels => f.write_str(
                "panels accepts up to four plugin names, distinct from sidebar_panel and inspector",
            ),
            Self::SidebarPanel(name) => write!(
                f,
                "sidebar_panel `{name}` is not a plugin name; use lowercase letters, digits, \
                 and `_`, or \"\" for none"
            ),
        }
    }
}

impl std::error::Error for LayoutError {}

impl EditorLayout {
    /// Check the values the Morrow types cannot: the rail width and height (a config built outside
    /// Morrow skips its refined type) and the mounted plugin name. Bar positions are enums,
    /// so every combination is valid; the host keeps the `:` prompt reachable on its own.
    pub fn validate(&self) -> Result<(), LayoutError> {
        if !(MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH).contains(&self.sidebar_width) {
            return Err(LayoutError::SidebarWidth(self.sidebar_width));
        }
        if !(MIN_SIDEBAR_HEIGHT..=MAX_SIDEBAR_HEIGHT).contains(&self.sidebar_height) {
            return Err(LayoutError::SidebarHeight(self.sidebar_height));
        }
        if self.panels.len() > 4
            || self.panels.keys().any(|name| {
                !crate::is_valid_plugin_name(name)
                    || name == "inspector"
                    || name == &self.sidebar_panel
            })
        {
            return Err(LayoutError::Panels);
        }
        if !self.sidebar_panel.is_empty() && !crate::is_valid_plugin_name(&self.sidebar_panel) {
            return Err(LayoutError::SidebarPanel(self.sidebar_panel.clone()));
        }
        Ok(())
    }
}

/// Why a [`GenLine`] was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenLineError {
    /// `text` contains a line break; generated lines are single lines.
    LineBreak,
    TooDeep {
        depth: usize,
        max: usize,
    },
    /// Span `span` is reversed, ends past the text, or splits a UTF-8 character.
    BadSpan {
        span: usize,
        start: usize,
        end: usize,
        len: usize,
    },
}

impl fmt::Display for GenLineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineBreak => f.write_str("text contains a line break"),
            Self::TooDeep { depth, max } => write!(f, "depth {depth} exceeds the limit {max}"),
            Self::BadSpan {
                span,
                start,
                end,
                len,
            } => write!(
                f,
                "span {span} [{start}, {end}) is not a valid UTF-8 byte range of a {len}-byte line"
            ),
        }
    }
}

impl std::error::Error for GenLineError {}

impl GenLine {
    /// Check that the text is one line, the depth is bounded, and every span is an
    /// ordered byte range on UTF-8 character boundaries within `text`.
    pub fn validate(&self) -> Result<(), GenLineError> {
        if self.text.contains(['\n', '\r']) {
            return Err(GenLineError::LineBreak);
        }
        if self.depth > MAX_LINE_DEPTH {
            return Err(GenLineError::TooDeep {
                depth: self.depth,
                max: MAX_LINE_DEPTH,
            });
        }
        let len = self.text.len();
        for (span, s) in self.spans.iter().enumerate() {
            let ok = s.start <= s.end
                && s.end <= len
                && self.text.is_char_boundary(s.start)
                && self.text.is_char_boundary(s.end);
            if !ok {
                return Err(GenLineError::BadSpan {
                    span,
                    start: s.start,
                    end: s.end,
                    len,
                });
            }
        }
        Ok(())
    }
}

/// Why a [`PluginView`] was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewError {
    TooManyLines { count: usize, max: usize },
    Line { index: usize, error: GenLineError },
    Panel(UiDocumentError),
    EmptyKey,
    InvalidSurface(&'static str),
    LanguageTools(&'static str),
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyLines { count, max } => {
                write!(f, "view has {count} lines; the limit is {max}")
            }
            Self::Line { index, error } => write!(f, "line {index}: {error}"),
            Self::Panel(error) => write!(f, "panel: {error}"),
            Self::InvalidSurface(msg) => write!(f, "surface: {msg}"),
            Self::LanguageTools(msg) => write!(f, "language tools: {msg}"),
            Self::EmptyKey => f.write_str("key map contains an empty key"),
        }
    }
}

impl std::error::Error for ViewError {}

fn short_label(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// Whether `id` can name an action.
pub(crate) fn action_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

impl crate::Extensions {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_registrations()?;
        self.validate_overrides()
    }

    fn validate_registrations(&self) -> Result<(), &'static str> {
        let action = action_id;
        if self.commands.len() > 128
            || self
                .commands
                .iter()
                .any(|(id, label)| !action(id) || !short_label(label, 160))
        {
            return Err("expected up to 128 named commands with single-line labels");
        }
        if let Some(lang) = &self.language
            && (!short_label(&lang.name, 32)
                || lang.extensions.is_empty()
                || lang.extensions.len() > 32
                || lang.extensions.iter().any(|s| {
                    s.is_empty()
                        || s.len() > 32
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                })
                || (!lang.formatter.is_empty() && !self.commands.contains_key(&lang.formatter)))
        {
            return Err(
                "expected a language name, file extensions without dots and a registered formatter command",
            );
        }
        if self.prompts.len() > 32
            || self.prompts.iter().any(|(id, p)| {
                !action(id)
                    || !short_label(&p.title, 96)
                    || !short_label(&p.label, 32)
                    || (!p.submit.is_empty() && !action(&p.submit))
            })
        {
            return Err(
                "expected up to 32 prompts with valid actions and single-line titles and labels",
            );
        }
        if self.hooks.iter().any(|(event, id)| {
            !matches!(
                event.as_str(),
                "enter" | "change" | "selection" | "save" | "pane" | "mode"
            ) || !action(id)
        }) {
            return Err("unknown hook or invalid hook action");
        }
        if self.mode_keys.len() > 128
            || self.mode.is_empty() != self.mode_keys.is_empty()
            || (!self.mode.is_empty() && !short_label(&self.mode, 48))
            || self
                .mode_keys
                .iter()
                .any(|(k, id)| !short_label(k, 32) || !action(id))
        {
            return Err("a mode needs a name and up to 128 key bindings");
        }
        // Typing and exit actions belong to a mode and never open a prompt: a captured key
        // or Escape must not start a dialog the user did not ask for.
        for id in [&self.mode_typing, &self.mode_exit] {
            if !id.is_empty()
                && (self.mode.is_empty() || !action(id) || self.prompts.contains_key(id))
            {
                return Err(
                    "mode_typing and mode_exit need a mode and a valid action without a prompt",
                );
            }
        }
        if self.signals.len() > crate::MAX_SIGNAL_SUBSCRIPTIONS
            || self
                .signals
                .iter()
                .any(|(topic, id)| !crate::is_valid_signal_topic(topic) || !action(id))
        {
            return Err(
                "expected up to 16 signal subscriptions with short plain topics and valid actions",
            );
        }
        Ok(())
    }
}

impl crate::LanguageTools {
    /// Bounded, well-formed completions, diagnostics and symbols.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.completions.len() > crate::MAX_COMPLETIONS
            || self.diagnostics.len() > crate::MAX_SOURCE_DIAGNOSTICS
            || self.symbols.len() > crate::MAX_SOURCE_SYMBOLS
        {
            return Err("exceeds the completion, diagnostic or symbol budget");
        }
        let kind = |k: &str| {
            k.len() <= 32
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        };
        if self.completions.iter().any(|c| {
            !short_label(&c.label, 128)
                || c.insert.len() > 1024
                || c.detail.len() > 256
                || !kind(&c.kind)
        }) {
            return Err("expected completions with a short label and lowercase kind");
        }
        if self.diagnostics.iter().any(|d| {
            !matches!(d.severity.as_str(), "error" | "warning" | "info" | "hint")
                || d.message.trim().is_empty()
                || d.message.len() > 1024
                || d.line > i32::MAX as usize
                || (d.end != -1 && usize::try_from(d.end).map_or(true, |end| end < d.start))
        }) {
            return Err("expected diagnostics with a message, a known severity and a valid range");
        }
        if self.symbols.iter().any(|s| {
            !short_label(&s.name, 256)
                || !kind(&s.kind)
                || s.depth > 32
                || s.line > i32::MAX as usize
        }) {
            return Err("expected symbols with a short name, lowercase kind and depth up to 32");
        }
        Ok(())
    }
}

impl PluginView {
    /// Validate every generated line, the panel, and the key map.
    pub fn validate(&self) -> Result<(), ViewError> {
        if self.lines.len() > MAX_GEN_LINES {
            return Err(ViewError::TooManyLines {
                count: self.lines.len(),
                max: MAX_GEN_LINES,
            });
        }
        for (index, line) in self.lines.iter().enumerate() {
            line.validate()
                .map_err(|error| ViewError::Line { index, error })?;
        }
        self.panel.validate().map_err(ViewError::Panel)?;
        if let Some(source) = &self.source {
            if source.blocks.len() > 128
                || source.highlights.len() > 4096
                || source
                    .highlights
                    .iter()
                    .map(|h| h.spans.len())
                    .sum::<usize>()
                    > 16384
                || source
                    .blocks
                    .iter()
                    .map(|b| b.panel.nodes.len())
                    .sum::<usize>()
                    > MAX_UI_NODES
            {
                return Err(ViewError::InvalidSurface(
                    "source view exceeds the block, widget or highlight budget",
                ));
            }
            let mut ids = std::collections::HashSet::new();
            let mut previous = None;
            for block in &source.blocks {
                if !short_label(&block.id, 64)
                    || !ids.insert(&block.id)
                    || block.first > block.last
                    || previous.is_some_and(|last| block.first <= last)
                    || block.panel.roots.is_empty()
                    || block.panel.has_graph()
                    || block.panel.layout != crate::LAYOUT_SIDEBAR
                {
                    return Err(ViewError::InvalidSurface(
                        "expected ordered, non-overlapping source blocks with unique ids and sidebar widgets",
                    ));
                }
                block.panel.validate().map_err(ViewError::Panel)?;
                previous = Some(block.last);
            }
            for h in &source.highlights {
                if h.spans.len() > 256
                    || h.spans.iter().any(|s| s.end <= s.start)
                    || h.spans.windows(2).any(|p| p[0].end > p[1].start)
                {
                    return Err(ViewError::InvalidSurface(
                        "expected up to 256 ordered non-overlapping spans per highlight",
                    ));
                }
            }
        }
        if let Some(tools) = &self.language_tools {
            tools.validate().map_err(ViewError::LanguageTools)?;
        }
        if self.surfaces.len() > 128 {
            return Err(ViewError::InvalidSurface("at most 128 items per plugin"));
        }
        let mut ids = std::collections::HashSet::new();
        for item in &self.surfaces {
            let node = &item.node;
            let position = match item.slot.as_str() {
                "inline" | "gutter" => (0..=i32::MAX as i64).contains(&item.line),
                "status" | "toolbar" | "tab" | "breadcrumb" | "context" => item.line == -1,
                _ => false,
            };
            if !position {
                return Err(ViewError::InvalidSurface("invalid slot or source line"));
            }
            if node.kind == NodeKind::Drawing
                || node.kind.is_drawing_primitive()
                || !short_label(&node.id, 96)
                || !ids.insert(&node.id)
                || !node.children.is_empty()
                || !node.icon_is_valid()
                || !node.values.is_empty()
                || !short_label(&node.text, 256)
                || node.detail.len() > 512
            {
                return Err(ViewError::InvalidSurface(
                    "expected a short labeled leaf with a unique id",
                ));
            }
        }
        if self.keys.contains_key("") {
            return Err(ViewError::EmptyKey);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_accept_every_bar_arrangement_and_reject_bad_rails() {
        use crate::abi::{BarPosition, SidebarSide};
        for toolbar in BarPosition::ALL {
            for status in BarPosition::ALL {
                for tabs in BarPosition::ALL {
                    let layout = EditorLayout {
                        toolbar: *toolbar,
                        status: *status,
                        tabs: *tabs,
                        sidebar: SidebarSide::Left,
                        ..EditorLayout::default()
                    };
                    assert_eq!(layout.validate(), Ok(()));
                }
            }
        }
        for side in SidebarSide::ALL {
            let docked = EditorLayout {
                sidebar: *side,
                ..EditorLayout::default()
            };
            assert_eq!(docked.validate(), Ok(()), "{side:?}");
        }
        let tall = EditorLayout {
            sidebar_height: 9000,
            ..EditorLayout::default()
        };
        assert_eq!(tall.validate(), Err(LayoutError::SidebarHeight(9000)));
        assert_eq!(tall.clamped_sidebar_height(), 720.0);
        let low = EditorLayout {
            sidebar_height: 40,
            ..EditorLayout::default()
        };
        assert!(
            low.validate()
                .unwrap_err()
                .to_string()
                .contains("sidebar_height")
        );
        let wide = EditorLayout {
            sidebar_width: 900,
            ..EditorLayout::default()
        };
        assert_eq!(wide.validate(), Err(LayoutError::SidebarWidth(900)));
        assert_eq!(wide.clamped_sidebar_width(), 560.0);
        let bad = EditorLayout {
            sidebar_panel: "../etc".to_owned(),
            ..EditorLayout::default()
        };
        assert!(matches!(bad.validate(), Err(LayoutError::SidebarPanel(_))));
        let mounted = EditorLayout {
            sidebar_panel: "outline".to_owned(),
            ..EditorLayout::default()
        };
        assert_eq!(mounted.validate(), Ok(()));
    }
    use crate::abi::{Face, GraphEdge, GraphNode, ProtoSpan, UiNode};

    fn node(id: &str, children: &[usize]) -> UiNode {
        UiNode {
            children: children.to_vec(),
            ..UiNode::new(id, NodeKind::Row)
        }
    }

    fn doc(roots: &[usize], nodes: Vec<UiNode>) -> UiDocument {
        UiDocument {
            roots: roots.to_vec(),
            nodes,
            ..UiDocument::default()
        }
    }

    fn graph(nodes: &[&str], edges: &[(&str, &str)]) -> UiDocument {
        UiDocument {
            graph_nodes: nodes.iter().map(|id| GraphNode::new(*id, *id)).collect(),
            graph_edges: edges.iter().map(|(a, b)| GraphEdge::new(*a, *b)).collect(),
            ..UiDocument::default()
        }
    }

    #[test]
    fn accepts_a_valid_graph() {
        let g = graph(
            &["a", "b", "c"],
            &[("a", "b"), ("b", "c"), ("c", "a"), ("a", "a")],
        );
        assert_eq!(g.validate(), Ok(()));
        assert!(g.has_graph());
        assert!(!UiDocument::default().has_graph());
    }

    #[test]
    fn rejects_bad_graph_ids_and_dangling_edges() {
        assert_eq!(
            graph(&["a", ""], &[]).validate(),
            Err(UiDocumentError::EmptyGraphNodeId { index: 1 })
        );
        assert_eq!(
            graph(&["a", "b", "a"], &[]).validate(),
            Err(UiDocumentError::DuplicateGraphNodeId {
                id: "a".to_owned(),
                first: 0,
                second: 2
            })
        );
        let err = graph(&["a", "b"], &[("a", "b"), ("b", "ghost")])
            .validate()
            .unwrap_err();
        assert_eq!(
            err,
            UiDocumentError::DanglingGraphEdge {
                index: 1,
                endpoint: "ghost".to_owned()
            }
        );
        assert!(err.to_string().contains("`ghost`"), "{err}");
        assert!(matches!(
            graph(&["a"], &[("nope", "a")]).validate(),
            Err(UiDocumentError::DanglingGraphEdge { index: 0, .. })
        ));
    }

    #[test]
    fn enforces_the_graph_limits() {
        let ids: Vec<String> = (0..=MAX_GRAPH_NODES).map(|i| format!("n{i}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            graph(&refs, &[]).validate(),
            Err(UiDocumentError::TooManyGraphNodes {
                count: MAX_GRAPH_NODES + 1,
                max: MAX_GRAPH_NODES
            })
        );
        assert_eq!(graph(&refs[..MAX_GRAPH_NODES], &[]).validate(), Ok(()));
        let edges = vec![("a", "a"); MAX_GRAPH_EDGES + 1];
        assert_eq!(
            graph(&["a"], &edges).validate(),
            Err(UiDocumentError::TooManyGraphEdges {
                count: MAX_GRAPH_EDGES + 1,
                max: MAX_GRAPH_EDGES
            })
        );
        assert_eq!(graph(&["a"], &edges[..MAX_GRAPH_EDGES]).validate(), Ok(()));
    }

    #[test]
    fn accepts_a_valid_forest() {
        let d = doc(
            &[0, 3],
            vec![
                node("a", &[1, 2]),
                node("b", &[]),
                node("c", &[]),
                node("d", &[]),
            ],
        );
        assert_eq!(d.validate(), Ok(()));
        assert_eq!(UiDocument::default().validate(), Ok(()));
    }

    #[test]
    fn leaf_kinds_cannot_have_children() {
        let mut d = doc(
            &[0],
            vec![
                node("col", &[1, 2, 3]),
                UiNode::divider("rule"),
                UiNode::badge("ok", "ok", Face::Success),
                UiNode::meter("fuel", "Fuel", 5, 10, "5 / 10", Face::Accent),
            ],
        );
        assert_eq!(d.validate(), Ok(()));
        d.nodes[3].children.push(1);
        d.nodes[0].children.retain(|&c| c != 1);
        assert_eq!(
            d.validate(),
            Err(UiDocumentError::LeafWithChildren {
                index: 3,
                kind: NodeKind::Meter
            })
        );
    }

    #[test]
    fn sparklines_and_hero_cards_are_bounded_leaves() {
        let spark = UiNode::sparkline("s", "Activity", vec![1, 2, 3], "6 min", Face::Accent);
        let hero = UiNode::hero_card("h", "42h", "12-day streak", Face::Accent)
            .with_action(crate::abi::Action::new("open"));
        assert!(!NodeKind::Sparkline.is_container() && !NodeKind::HeroCard.is_container());
        assert_eq!(hero.action.as_ref().map(|a| a.name.as_str()), Some("open"));
        let mut d = doc(&[0], vec![node("col", &[1, 2]), spark, hero]);
        assert_eq!(d.validate(), Ok(()));

        d.nodes[1].values = vec![5; MAX_SPARKLINE_VALUES];
        assert_eq!(d.validate(), Ok(()));
        d.nodes[1].values.push(5);
        assert_eq!(
            d.validate(),
            Err(UiDocumentError::TooManyValues {
                index: 1,
                count: MAX_SPARKLINE_VALUES + 1,
                max: MAX_SPARKLINE_VALUES
            })
        );
        d.nodes[1].values.clear();

        d.nodes[0].children = vec![2];
        d.nodes[2].children = vec![1];
        assert_eq!(
            d.validate(),
            Err(UiDocumentError::LeafWithChildren {
                index: 2,
                kind: NodeKind::HeroCard
            })
        );
    }

    #[test]
    fn list_items_stat_lines_and_empty_states_are_leaves() {
        let item = UiNode::list_item("row", "parse", "L32")
            .with_icon("function")
            .with_indent(2)
            .with_action(crate::abi::Action::new("jump").with_int(31));
        let stat = UiNode::stat_line("stat", "7 symbols · Rust");
        let empty = UiNode::empty_state("none", "file", "No symbols", "Open a source file");
        assert_eq!(item.kind, NodeKind::ListItem);
        assert_eq!((item.text.as_str(), item.detail.as_str()), ("parse", "L32"));
        assert_eq!(stat.face, Face::Muted);
        assert_eq!(empty.icon, "file");
        for kind in [NodeKind::ListItem, NodeKind::StatLine, NodeKind::Empty] {
            assert!(!kind.is_container(), "{kind:?}");
            assert_eq!(NodeKind::from_name(kind.name()), Some(kind));
        }
        let mut d = doc(&[0], vec![node("col", &[1, 2, 3]), item, stat, empty]);
        assert_eq!(d.validate(), Ok(()));
        for leaf in 1..=3 {
            let kind = d.nodes[leaf].kind;
            d.nodes[0].children = vec![leaf];
            d.nodes[leaf].children = (1..=3).filter(|c| *c != leaf).collect();
            assert_eq!(
                d.validate(),
                Err(UiDocumentError::LeafWithChildren { index: leaf, kind })
            );
            d.nodes[leaf].children.clear();
        }
    }

    #[test]
    fn list_indent_clamps_any_plugin_number() {
        let at = |indent| UiNode::list_item("r", "", "").with_indent(indent);
        assert_eq!(at(0).indent_level(), 0);
        assert_eq!(at(3).indent_level(), 3);
        assert_eq!(at(8).indent_level(), crate::abi::MAX_LIST_INDENT);
        assert_eq!(at(9).indent_level(), crate::abi::MAX_LIST_INDENT);
        assert_eq!(at(i64::MAX).indent_level(), crate::abi::MAX_LIST_INDENT);
        assert_eq!(at(-1).indent_level(), 0);
        assert_eq!(at(i64::MIN).indent_level(), 0);
        // An out-of-range indent degrades; it never fails validation.
        assert_eq!(doc(&[0], vec![at(-40)]).validate(), Ok(()));
        assert_eq!(doc(&[0], vec![at(4000)]).validate(), Ok(()));
    }

    #[test]
    fn icons_must_be_short_kebab_case_names() {
        let with = |icon: &str| doc(&[0], vec![UiNode::list_item("r", "x", "").with_icon(icon)]);
        for ok in ["", "file", "folder-open", "file-rust", "heading-2", "x"] {
            assert_eq!(with(ok).validate(), Ok(()), "{ok}");
        }
        let longest = "a".repeat(crate::abi::MAX_ICON_BYTES);
        assert_eq!(with(&longest).validate(), Ok(()));
        for bad in [
            "Folder",
            "file_rust",
            "../../etc/passwd",
            "a/b",
            "-file",
            "file-",
            "a--b",
            "file rust",
            "ordner-öffnen",
            "x\0",
            &"a".repeat(crate::abi::MAX_ICON_BYTES + 1),
        ] {
            assert!(
                matches!(
                    with(bad).validate(),
                    Err(UiDocumentError::InvalidIcon { index: 0, .. })
                ),
                "{bad}"
            );
        }
        let err = with("../secret").validate().unwrap_err();
        assert!(err.to_string().contains("`../secret`"), "{err}");
        // The echoed name is bounded even for a huge icon string.
        let Err(UiDocumentError::InvalidIcon { icon, .. }) = with(&"é".repeat(10_000)).validate()
        else {
            panic!("expected an invalid icon");
        };
        assert_eq!(icon.chars().count(), crate::abi::MAX_ICON_BYTES);
    }

    #[test]
    fn unknown_layouts_fall_back_to_the_sidebar() {
        use crate::abi::{LAYOUT_CANVAS, LAYOUT_SIDEBAR, PanelLayout};
        let with = |layout: &str| UiDocument {
            layout: layout.to_owned(),
            ..UiDocument::default()
        };
        assert_eq!(UiDocument::default().layout, LAYOUT_SIDEBAR);
        assert_eq!(UiDocument::default().panel_layout(), PanelLayout::Sidebar);
        assert_eq!(with(LAYOUT_CANVAS).panel_layout(), PanelLayout::Canvas);
        for other in ["", "Canvas", "floating", "canvas "] {
            assert_eq!(with(other).panel_layout(), PanelLayout::Sidebar, "{other}");
            assert_eq!(with(other).validate(), Ok(()), "{other}");
        }
    }

    #[test]
    fn sparkline_fractions_clamp_any_plugin_numbers() {
        let s = |values: Vec<i64>, max| UiNode {
            max,
            ..UiNode::sparkline("s", "", values, "", Face::Default)
        };
        assert_eq!(s(vec![0, 5, 10], 0).sparkline_fractions(), [0.0, 0.5, 1.0]);
        assert_eq!(
            s(vec![-4, 20, 5], 10).sparkline_fractions(),
            [0.0, 1.0, 0.5]
        );
        assert_eq!(s(vec![0, -1], 0).sparkline_fractions(), [0.0, 0.0]);
        assert!(s(Vec::new(), 0).sparkline_fractions().is_empty());
        let huge = s(vec![i64::MAX, i64::MIN, 1], 0).sparkline_fractions();
        assert!((huge[0] - 1.0).abs() < f32::EPSILON);
        assert!(huge[1].abs() < f32::EPSILON);
    }

    #[test]
    fn meters_clamp_any_plugin_numbers() {
        let m = |value, max| UiNode::meter("m", "", value, max, "", Face::Default);
        assert!((m(5, 10).meter_fraction() - 0.5).abs() < f32::EPSILON);
        assert!((m(50, 10).meter_fraction() - 1.0).abs() < f32::EPSILON);
        assert_eq!(m(50, 10).meter_value(), 10);
        assert!(m(-3, 10).meter_fraction().abs() < f32::EPSILON);
        assert!(m(3, 0).meter_fraction().abs() < f32::EPSILON);
        assert!(m(3, -7).meter_fraction().abs() < f32::EPSILON);
        assert_eq!(m(i64::MAX, i64::MAX).meter_value(), i64::MAX);
        assert!((m(i64::MAX, i64::MAX).meter_fraction() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn interactive_widget_containers_and_leaves_validate() {
        let toggle = UiNode::toggle("t", "Auto-save", true)
            .with_icon("check")
            .with_action(crate::abi::Action::new("toggle_autosave"));
        let input = UiNode::text_input("q", "hello", "Search...")
            .with_icon("search")
            .with_action(crate::abi::Action::new("search"));
        let progress = UiNode::progress("p", "Indexing", 3, 10, Face::Accent);
        let slider = UiNode::slider("s", "Opacity", 50, 100, Face::Accent)
            .with_action(crate::abi::Action::new("set_opacity"));
        let tab1 = UiNode {
            children: vec![5],
            ..UiNode::tab("tab1", "General", true).with_action(crate::abi::Action::new("tab"))
        };
        let tab2 = UiNode::tab("tab2", "Advanced", false);
        let tabs = UiNode::tabs("tabs", vec![1, 2]);
        let cell_a = UiNode {
            text: "Name".to_owned(),
            ..UiNode::new("c1", NodeKind::Text)
        };
        let cell_b = UiNode {
            text: "Status".to_owned(),
            ..UiNode::new("c2", NodeKind::Text)
        };
        let hdr_row = UiNode {
            face: Face::Heading,
            ..UiNode::table_row("r0", vec![9, 10])
        };
        let table = UiNode::table("tbl", vec![8]);
        let grid = UiNode::grid("g", 2, vec![3, 4, 6]);

        let valid = doc(
            &[0, 7, 11],
            vec![
                tabs,     // 0
                tab1,     // 1 -> [5]
                tab2,     // 2
                toggle,   // 3
                input,    // 4
                progress, // 5
                slider,   // 6
                table,    // 7 -> [8]
                hdr_row,  // 8 -> [9, 10]
                cell_a,   // 9
                cell_b,   // 10
                grid,     // 11 -> [3, 4, 6]
            ],
        );
        assert_eq!(valid.validate(), Ok(()));

        for kind in [
            NodeKind::Tabs,
            NodeKind::Tab,
            NodeKind::Table,
            NodeKind::TableRow,
            NodeKind::Grid,
        ] {
            assert!(kind.is_container(), "{kind:?} must be a container");
            assert_eq!(NodeKind::from_name(kind.name()), Some(kind));
        }

        for kind in [
            NodeKind::Toggle,
            NodeKind::TextInput,
            NodeKind::Progress,
            NodeKind::Slider,
        ] {
            assert!(!kind.is_container(), "{kind:?} must be a leaf");
            assert_eq!(NodeKind::from_name(kind.name()), Some(kind));
            let leaf_with_child = doc(
                &[0],
                vec![
                    UiNode {
                        children: vec![1],
                        ..UiNode::new("bad", kind)
                    },
                    UiNode::divider("child"),
                ],
            );
            assert_eq!(
                leaf_with_child.validate(),
                Err(UiDocumentError::LeafWithChildren { index: 0, kind })
            );
        }
    }

    #[test]
    fn slider_grid_progress_and_table_helpers_clamp_any_plugin_numbers() {
        let mut s = UiNode::slider("s", "Zoom", 15, 28, Face::Accent);
        s.values = vec![10, 2];
        assert_eq!(s.slider_bounds(), (10, 28, 2));
        assert_eq!(s.slider_value(), 15);
        assert_eq!(s.slider_step(1), 17);
        assert_eq!(s.slider_step(-10), 10);
        assert_eq!(s.slider_step(100), 28);
        assert_eq!(s.slider_snap(15.2), 16);
        assert_eq!(s.slider_snap(f64::NAN), 15);
        assert_eq!(s.slider_snap(f64::INFINITY), 15);
        assert_eq!(s.slider_from_fraction(0.0), 10);
        assert_eq!(s.slider_from_fraction(1.0), 28);
        assert_eq!(s.slider_from_fraction(0.5), 20);
        assert_eq!(s.slider_from_fraction(f32::NAN), 15);

        // Extreme i64 ranges never overflow.
        let mut extreme = UiNode::slider("x", "", 0, i64::MAX, Face::Default);
        extreme.values = vec![i64::MIN, -5];
        assert_eq!(extreme.slider_bounds(), (i64::MIN, i64::MAX, 1));
        assert!((extreme.slider_fraction() - 0.5).abs() < 1e-4);
        assert_eq!(extreme.slider_step(i32::MAX), i64::from(i32::MAX));

        // Inverted bounds collapse cleanly to min..=min.
        let mut inv = UiNode::slider("inv", "", 50, 5, Face::Default);
        inv.values = vec![20];
        assert_eq!(inv.slider_bounds(), (20, 20, 1));
        assert_eq!(inv.slider_value(), 20);
        assert!(inv.slider_fraction().abs() < f32::EPSILON);

        // Grid clamping.
        assert_eq!(UiNode::grid("g", 0, vec![]).grid_columns(), None);
        assert_eq!(UiNode::grid("g", -3, vec![]).grid_columns(), None);
        assert_eq!(UiNode::grid("g", 3, vec![]).grid_columns(), Some(3));
        assert_eq!(
            UiNode::grid("g", i64::MAX, vec![]).grid_columns(),
            Some(UiNode::MAX_GRID_COLUMNS)
        );
        let mut auto_grid = UiNode::grid("g", 0, vec![]);
        assert!((auto_grid.grid_min_width(140.0) - 140.0).abs() < f32::EPSILON);
        auto_grid.max = 10;
        assert!(
            (auto_grid.grid_min_width(140.0) - UiNode::MIN_GRID_COL_WIDTH as f32).abs()
                < f32::EPSILON
        );
        auto_grid.max = 9999;
        assert!(
            (auto_grid.grid_min_width(140.0) - UiNode::MAX_GRID_COL_WIDTH as f32).abs()
                < f32::EPSILON
        );

        // Progress determinate vs indeterminate.
        assert_eq!(
            UiNode::progress("p", "", 5, 0, Face::Default).progress_fraction(),
            None
        );
        assert_eq!(
            UiNode::progress("p", "", 5, -1, Face::Default).progress_fraction(),
            None
        );
        assert!(
            (UiNode::progress("p", "", 3, 4, Face::Default)
                .progress_fraction()
                .unwrap()
                - 0.75)
                .abs()
                < f32::EPSILON
        );

        // TextInput max_len.
        let mut inp = UiNode::text_input("q", "", "");
        assert_eq!(inp.text_input_max_len(), None);
        inp.max = 128;
        assert_eq!(inp.text_input_max_len(), Some(128));
        inp.max = -5;
        assert_eq!(inp.text_input_max_len(), None);

        // Table column weights.
        let mut tbl = UiNode::table("t", vec![]);
        tbl.values = vec![2, 0, -4, 500];
        assert_eq!(
            tbl.table_column_weights(5),
            vec![2.0, 1.0, 1.0, UiNode::MAX_TABLE_COL_WEIGHT as f32, 1.0]
        );
    }

    #[test]
    fn themes_need_a_name_and_hex_colors() {
        let theme = ThemeDef {
            name: "amber-studio".to_owned(),
            ..ThemeDef::default()
        };
        assert_eq!(theme.validate(), Ok(()));
        assert_eq!(ThemeDef::parse_hex("#7aA2f7"), Some([0x7a, 0xa2, 0xf7]));
        assert_eq!(
            ThemeDef::default().validate(),
            Err(ThemeError::InvalidName(String::new()))
        );
        let bad = ThemeDef {
            red: "#ff00".to_owned(),
            ..theme
        };
        assert_eq!(
            bad.validate(),
            Err(ThemeError::InvalidColor {
                field: "red",
                value: "#ff00".to_owned()
            })
        );
    }

    #[test]
    fn rejects_a_cycle() {
        let d = doc(
            &[0],
            vec![node("a", &[1]), node("b", &[2]), node("c", &[1])],
        );
        assert_eq!(d.validate(), Err(UiDocumentError::Cycle { index: 1 }));
    }

    #[test]
    fn rejects_a_self_loop_and_an_unreachable_cycle() {
        let self_loop = doc(&[0], vec![node("a", &[0])]);
        assert_eq!(
            self_loop.validate(),
            Err(UiDocumentError::Cycle { index: 0 })
        );
        let detached = doc(&[0], vec![node("a", &[]), node("b", &[2]), node("c", &[1])]);
        assert_eq!(
            detached.validate(),
            Err(UiDocumentError::Cycle { index: 1 })
        );
    }

    #[test]
    fn rejects_invalid_indices() {
        let bad_child = doc(&[0], vec![node("a", &[5])]);
        assert_eq!(
            bad_child.validate(),
            Err(UiDocumentError::InvalidChild {
                parent: 0,
                index: 5
            })
        );
        let bad_root = doc(&[0, 2], vec![node("a", &[]), node("b", &[])]);
        assert_eq!(
            bad_root.validate(),
            Err(UiDocumentError::InvalidRoot {
                position: 1,
                index: 2
            })
        );
    }

    #[test]
    fn rejects_duplicate_and_empty_ids() {
        let dup = doc(&[0, 1], vec![node("x", &[]), node("x", &[])]);
        assert_eq!(
            dup.validate(),
            Err(UiDocumentError::DuplicateId {
                id: "x".to_owned(),
                first: 0,
                second: 1
            })
        );
        let empty = doc(&[0], vec![node("", &[])]);
        assert_eq!(empty.validate(), Err(UiDocumentError::EmptyId { index: 0 }));
    }

    #[test]
    fn rejects_shared_and_orphaned_nodes() {
        let shared = doc(
            &[0, 1],
            vec![node("a", &[2]), node("b", &[2]), node("c", &[])],
        );
        assert_eq!(
            shared.validate(),
            Err(UiDocumentError::SharedNode { index: 2 })
        );
        let root_and_child = doc(&[0, 1], vec![node("a", &[1]), node("b", &[])]);
        assert_eq!(
            root_and_child.validate(),
            Err(UiDocumentError::SharedNode { index: 1 })
        );
        let orphan = doc(&[0], vec![node("a", &[]), node("b", &[])]);
        assert_eq!(orphan.validate(), Err(UiDocumentError::Orphan { index: 1 }));
    }

    fn chain(len: usize) -> UiDocument {
        let nodes = (0..len)
            .map(|i| {
                let children = if i + 1 < len { vec![i + 1] } else { Vec::new() };
                node(&format!("n{i}"), &children)
            })
            .collect();
        doc(&[0], nodes)
    }

    #[test]
    fn enforces_the_depth_limit() {
        assert_eq!(chain(MAX_UI_DEPTH).validate(), Ok(()));
        assert_eq!(
            chain(MAX_UI_DEPTH + 1).validate(),
            Err(UiDocumentError::TooDeep {
                index: MAX_UI_DEPTH,
                depth: MAX_UI_DEPTH + 1,
                max: MAX_UI_DEPTH
            })
        );
    }

    #[test]
    fn enforces_the_node_limit() {
        let nodes: Vec<UiNode> = (0..=MAX_UI_NODES)
            .map(|i| node(&format!("n{i}"), &[]))
            .collect();
        let roots: Vec<usize> = (0..nodes.len()).collect();
        assert_eq!(
            doc(&roots, nodes).validate(),
            Err(UiDocumentError::TooManyNodes {
                count: MAX_UI_NODES + 1,
                max: MAX_UI_NODES
            })
        );
    }

    #[test]
    fn checks_gen_line_spans_and_text() {
        let mut line = GenLine {
            text: "fn grüße".to_owned(),
            spans: vec![ProtoSpan {
                start: 0,
                end: 2,
                face: Face::Keyword,
            }],
            ..GenLine::default()
        };
        assert_eq!(line.validate(), Ok(()));
        // `ü` is two bytes starting at offset 5; ending at 6 splits it.
        line.spans.push(ProtoSpan {
            start: 3,
            end: 6,
            face: Face::Default,
        });
        assert!(matches!(
            line.validate(),
            Err(GenLineError::BadSpan { span: 1, .. })
        ));
        line.spans.truncate(1);
        line.spans.push(ProtoSpan {
            start: 4,
            end: 3,
            face: Face::Default,
        });
        assert!(matches!(
            line.validate(),
            Err(GenLineError::BadSpan { span: 1, .. })
        ));
        line.spans.truncate(1);
        line.text.push('\n');
        assert_eq!(line.validate(), Err(GenLineError::LineBreak));
    }

    #[test]
    fn view_validation_reports_the_failing_line() {
        let view = PluginView {
            lines: vec![
                GenLine::default(),
                GenLine {
                    depth: MAX_LINE_DEPTH + 1,
                    ..GenLine::default()
                },
            ],
            ..PluginView::default()
        };
        assert_eq!(
            view.validate(),
            Err(ViewError::Line {
                index: 1,
                error: GenLineError::TooDeep {
                    depth: MAX_LINE_DEPTH + 1,
                    max: MAX_LINE_DEPTH
                }
            })
        );
    }

    #[test]
    fn splits_nest_and_reject_bad_panes_axes_and_weights() {
        use crate::abi::SplitAxis;
        let text = |id: &str| UiNode::new(id, NodeKind::Text);
        // Row split [left, Column split [top, bottom]].
        let mut outer = UiNode::split("outer", SplitAxis::Row, vec![1, 2]);
        outer.values = vec![1, 3];
        let inner = UiNode::split("inner", SplitAxis::Column, vec![3, 4]);
        let nested = doc(
            &[0],
            vec![outer, text("left"), inner, text("top"), text("bottom")],
        );
        assert_eq!(nested.validate(), Ok(()));
        assert!(NodeKind::Split.is_container());
        assert_eq!(NodeKind::from_name("Split"), Some(NodeKind::Split));
        assert_eq!(nested.nodes[0].split_axis(), SplitAxis::Row);
        assert_eq!(nested.nodes[2].split_axis(), SplitAxis::Column);
        assert_eq!(nested.nodes[0].split_fractions(2), vec![0.25, 0.75]);
        assert_eq!(nested.nodes[2].split_fractions(2), vec![0.5, 0.5]);

        let invalid = |mut split: UiNode, panes: usize| {
            split.children = (1..=panes).collect();
            let mut nodes = vec![split];
            nodes.extend((0..panes).map(|i| text(&format!("p{i}"))));
            match doc(&[0], nodes).validate() {
                Err(UiDocumentError::InvalidSplit { index: 0, reason }) => reason,
                other => panic!("expected InvalidSplit, got {other:?}"),
            }
        };
        let base = UiNode::split("s", SplitAxis::Row, Vec::new());
        assert!(invalid(base.clone(), 1).contains("2 to 8"));
        assert!(invalid(base.clone(), 9).contains("2 to 8"));
        assert!(
            invalid(
                UiNode {
                    value: 2,
                    ..base.clone()
                },
                2
            )
            .contains("value")
        );
        let short = UiNode {
            values: vec![1],
            ..base.clone()
        };
        assert!(invalid(short, 2).contains("values"));
        let zero = UiNode {
            values: vec![0, 5],
            ..base.clone()
        };
        assert!(invalid(zero, 2).contains("values"));
        let huge = UiNode {
            values: vec![1, 10_001],
            ..base
        };
        assert!(invalid(huge, 2).contains("values"));
        // A drawing primitive cannot be a pane.
        let prim = doc(
            &[0],
            vec![
                UiNode::split("s", SplitAxis::Row, vec![1, 2]),
                text("a"),
                UiNode::draw_text("t", 1, 1, "x", Face::Default),
            ],
        );
        assert!(matches!(
            prim.validate(),
            Err(UiDocumentError::DrawingPrimitiveOutsideDrawing { index: 2, .. })
        ));
    }

    #[test]
    fn split_helpers_clamp_and_encode_weights() {
        let mut n = UiNode::new("s", NodeKind::Split);
        assert_eq!(n.split_min_pane(), UiNode::DEFAULT_SPLIT_PANE);
        assert_eq!(n.split_height(), None);
        n.max = 4;
        n.indent = 9000;
        assert_eq!(n.split_min_pane(), 16.0);
        assert_eq!(n.split_height(), Some(2000.0));
        n.values = vec![1, 2, 3];
        // A weight list that does not match the pane count falls back to equal shares.
        assert_eq!(n.split_fractions(2), vec![0.5, 0.5]);
        assert_eq!(UiNode::split_weights_text(&[0.3, 0.7]), "300,700");
        assert_eq!(
            UiNode::split_weights_text(&[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]),
            "333,333,334"
        );
    }
}
