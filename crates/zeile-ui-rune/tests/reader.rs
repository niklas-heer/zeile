//! What a screen reader finds in the window: the text, the caret, the selection, and the mode.

use rune::rune_a11y::{Action, ActionData, Node, NodeId, Role, TextPosition, TextSelection};
use rune::{AccessibilityLink, Env, Runtime};
use zeile_core::{
    KeyInput, Keymap, KeymapPreset, LanguageId, LogicalKey, Mode, ProjectionKind, TextDocument,
    Workspace,
};
use zeile_ui_rune::{
    EditorHost as _, LaunchSpec, PickerKind, PickerOverlay, PickerRow, SimpleHost, UiOverlay,
    UiState,
};

const TEXT: &str = "fn main() {\n    let größe = 1;\n}\n";

struct Window {
    rt: Runtime<UiState>,
    link: AccessibilityLink,
}

impl Window {
    fn new(preset: KeymapPreset, text: &str, rich: bool) -> Self {
        let mut ws = Workspace::new();
        ws.set_keymap(Keymap::for_preset(preset));
        let mut doc = TextDocument::new(text.into());
        if rich {
            doc.set_language(LanguageId::Markdown);
        }
        ws.open_document(doc);
        if rich {
            ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
        }
        let rt = zeile_ui_rune::build_app(Box::new(SimpleHost::new(ws)), LaunchSpec::default())
            .headless_runtime((1000.0, 500.0), Env::new(true, 2.0));
        let mut w = Self {
            rt,
            link: AccessibilityLink::new(),
        };
        w.frames(6);
        w
    }

    fn listen(mut self) -> Self {
        self.link.activate();
        self.frames(6);
        self
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.rt.frame(1.0 / 60.0);
            self.link.service(&mut self.rt, "Zeile");
        }
    }

    fn host(&mut self) -> &mut SimpleHost {
        self.rt.state.host_as_mut::<SimpleHost>().unwrap()
    }

    fn ws(&self) -> &Workspace {
        self.rt.state.host_as::<SimpleHost>().unwrap().workspace()
    }

    fn keys(&mut self, keys: &str) {
        for key in keys.chars() {
            let key = KeyInput::char(key);
            self.host().handle_key(key);
        }
        self.frames(4);
    }

    /// The node with the focus.
    fn focused(&self) -> Node {
        let tree = self.rt.accessibility_tree();
        let found = tree.nodes.iter().find(|(id, _)| *id == tree.focus);
        found.expect("something has the focus").1.clone()
    }

    fn lines(&self) -> Vec<(NodeId, String)> {
        let tree = self.rt.accessibility_tree();
        let field = self.focused();
        let run = |id: &NodeId| {
            let node = &tree.nodes.iter().find(|(i, _)| i == id).unwrap().1;
            (node.role() == Role::TextRun).then(|| (*id, node.value().unwrap_or("").to_owned()))
        };
        field.children().iter().filter_map(run).collect()
    }

    /// The caret or selection as (line, character) pairs, and the text of the lines.
    fn selection(&self) -> [(usize, usize); 2] {
        let lines = self.lines();
        let sel = self.focused().text_selection().copied().expect("a caret");
        [sel.anchor, sel.focus].map(|p: TextPosition| {
            let line = lines.iter().position(|(id, _)| *id == p.node);
            (line.expect("a line of the field"), p.character_index)
        })
    }
}

#[test]
fn a_reader_finds_the_text_and_the_caret() {
    let mut w = Window::new(KeymapPreset::Helix, TEXT, false).listen();
    let field = w.focused();
    assert_eq!(field.role(), Role::MultilineTextInput);
    assert!(!field.is_read_only());
    assert_eq!(field.value(), Some(TEXT));
    let lines: Vec<_> = w.lines().into_iter().map(|(_, l)| l).collect();
    assert_eq!(lines[1], "    let größe = 1;\n");
    // The block cursor is a caret, not a selected character.
    assert_eq!(w.selection(), [(0, 0), (0, 0)]);
    w.keys("jllllllllll");
    assert_eq!(w.selection(), [(1, 10), (1, 10)], "characters, not bytes");
    // Helix selects the word it moves over.
    w.keys("ggw");
    assert_eq!(w.selection(), [(0, 0), (0, 3)]);

    // Each line is read once: the drawn rows are silent.
    let tree = w.rt.accessibility_tree();
    let said = |n: &Node| {
        [n.value(), n.label()]
            .into_iter()
            .flatten()
            .any(|s| s.contains("let größe"))
    };
    let twice: Vec<_> = tree.nodes.iter().filter(|(_, n)| said(n)).collect();
    assert_eq!(twice.len(), 2, "the field and its line: {twice:#?}");
}

#[test]
fn without_a_reader_there_is_no_field() {
    let w = Window::new(KeymapPreset::Helix, TEXT, false);
    let keys: Vec<_> = w.rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(!keys.iter().any(|k| k.contains("reader")), "{keys:?}");
}

#[test]
fn the_caret_of_the_field_lies_on_the_drawn_one() {
    for rich in [false, true] {
        let text = "# One\n\nsome *words* here\n\nand more\n".repeat(30);
        let mut w = Window::new(KeymapPreset::Helix, &text, rich).listen();
        w.keys("jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjlll");
        w.frames(60);
        let [(line, col), _] = w.selection();
        let (id, _) = w.lines()[line].clone();
        let tree = w.rt.accessibility_tree();
        let run = &tree.nodes.iter().find(|(i, _)| *i == id).unwrap().1;
        let at = run.bounds().expect("on screen");
        // Bounds are relative to the ancestors that moved their content.
        let (mut dx, mut dy, mut inner) = (0.0, 0.0, id);
        while let Some((outer, node)) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.children().contains(&inner))
        {
            if let Some(t) = node.transform() {
                let c = t.as_coeffs();
                (dx, dy) = (dx + c[4], dy + c[5]);
            }
            inner = *outer;
        }
        let x = dx + at.x0 + f64::from(run.character_positions().unwrap()[col]);
        let lines = dy + at.y0..=dy + at.y1;
        let [cx, cy, _, ch] = w.rt.state.caret_drawn().map(f64::from);
        assert!((x - cx).abs() < 2.0, "{x} is not {cx}, rich {rich}");
        assert!(
            lines.contains(&(cy + ch / 2.0)),
            "{cy} is not in {lines:?}, rich {rich}"
        );
    }
}

#[test]
fn a_reader_moves_the_caret_and_types() {
    let mut w = Window::new(KeymapPreset::Neovim, TEXT, false).listen();
    let key = format!("reader-text-{}", w.ws().active_pane_id().0);
    let place = |w: &Window, line: usize, character_index: usize| TextPosition {
        node: w.lines()[line].0,
        character_index,
    };
    let caret = place(&w, 1, 10);
    let select = |anchor, focus| {
        Some(ActionData::SetTextSelection(TextSelection {
            anchor,
            focus,
        }))
    };
    assert!(w.rt.accessibility_action(&key, Action::SetTextSelection, select(caret, caret)));
    w.frames(3);
    assert_eq!(w.selection(), [(1, 10), (1, 10)]);
    assert_eq!(w.ws().mode(), Mode::Normal);

    // "größe" becomes "size".
    let (from, to) = (place(&w, 1, 8), place(&w, 1, 13));
    assert!(w.rt.accessibility_action(&key, Action::SetTextSelection, select(from, to)));
    w.frames(3);
    assert_eq!(w.selection(), [(1, 8), (1, 13)]);
    let text = Some(ActionData::Value("size".into()));
    assert!(w.rt.accessibility_action(&key, Action::ReplaceSelectedText, text));
    w.frames(3);
    let now = w.ws().active_text().unwrap().to_string();
    assert_eq!(now, TEXT.replace("größe", "size"));
    assert_eq!(w.selection(), [(1, 12), (1, 12)]);
    // One step to undo.
    w.keys("u");
    assert_eq!(w.ws().active_text().unwrap().to_string(), TEXT);
}

#[test]
fn an_overlay_takes_the_focus_and_names_the_chosen_row() {
    let mut w = Window::new(KeymapPreset::Helix, TEXT, false).listen();
    let row = |label: &str| PickerRow {
        label: label.into(),
        ..Default::default()
    };
    w.host().set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Files,
        title: "Open file".into(),
        query: "ma".into(),
        rows: vec![row("main.rs"), row("map.rs")],
        selected: 1,
        status: String::new(),
        preview: None,
    })));
    w.frames(4);
    let field = w.focused();
    assert_eq!(
        (field.label(), field.value()),
        (Some("Open file"), Some("ma"))
    );
    let tree = w.rt.accessibility_tree();
    let chosen = field.active_descendant().expect("the chosen row");
    let row = &tree.nodes.iter().find(|(id, _)| *id == chosen).unwrap().1;
    assert_eq!(row.role(), Role::ListBoxOption);
    assert_eq!(row.is_selected(), Some(true));
    assert!(row.label().is_some_and(|l| l.contains("map.rs")), "{row:?}");
    w.host().set_overlay(None);
    w.frames(4);
    assert_eq!(w.focused().value(), Some(TEXT));

    // The `:` line is a field too.
    w.keys(":wq");
    let field = w.focused();
    assert_eq!(
        (field.label(), field.value()),
        (Some("Command"), Some("wq"))
    );
}

#[test]
fn a_new_mode_is_said_aloud() {
    let mut w = Window::new(KeymapPreset::Helix, TEXT, false).listen();
    let said = |w: &mut Window, key: KeyInput| {
        w.rt.take_announcements();
        w.host().handle_key(key);
        // Without the link, which would pass the words on.
        for _ in 0..3 {
            w.rt.frame(1.0 / 60.0);
        }
        let said = w.rt.take_announcements();
        said.into_iter().map(|(text, _)| text).collect::<Vec<_>>()
    };
    let escape = KeyInput::new(LogicalKey::Escape);
    assert_eq!(said(&mut w, KeyInput::char('i')), ["Insert mode"]);
    assert_eq!(said(&mut w, KeyInput::char('x')), [""; 0]);
    assert_eq!(said(&mut w, escape), ["Normal mode"]);
    assert_eq!(said(&mut w, KeyInput::char('v')), ["Select mode"]);
    w.host().handle_key(escape);
    w.frames(3);
    // The `:` line is a field of its own, and coming back from it is no news.
    assert_eq!(said(&mut w, KeyInput::char(':')), [""; 0]);
    assert_eq!(said(&mut w, escape), [""; 0]);
}
