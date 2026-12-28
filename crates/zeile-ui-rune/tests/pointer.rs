//! Clicks, double and triple clicks, and drags in the text, with the real layout.

use rune::{Env, Key, KeyEvent, Mods, PhysicalInput, Runtime};
use zeile_core::{Keymap, KeymapPreset, LanguageId, Mode, ProjectionKind, TextDocument, Workspace};
use zeile_ui_rune::{EditorHost as _, LaunchSpec, SimpleHost, UiState};

fn runtime(preset: KeymapPreset, text: &str, rich: bool) -> Runtime<UiState> {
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
    let mut rt = zeile_ui_rune::build_app(Box::new(SimpleHost::new(ws)), LaunchSpec::default())
        .headless_runtime((1000.0, 500.0), Env::new(true, 2.0));
    frames(&mut rt, 12);
    rt
}

fn frames(rt: &mut Runtime<UiState>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn ws(rt: &Runtime<UiState>) -> &Workspace {
    rt.state.host_as::<SimpleHost>().unwrap().workspace()
}

fn selected(rt: &Runtime<UiState>) -> String {
    let ws = ws(rt);
    let r = ws.selections().primary();
    let text = ws.active_text().unwrap();
    text.slice_str(r.start(), r.end()).into_owned()
}

fn row_rect(rt: &Runtime<UiState>, row: usize) -> [f32; 4] {
    let key = format!("row-txt-{}-{row}", ws(rt).active_pane_id().0);
    let e = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(&key));
    e.unwrap_or_else(|| panic!("no {key}")).rect
}

/// The middle of character `col` in the text of `row`, for monospace rows.
fn cell(rt: &Runtime<UiState>, row: usize, col: usize) -> (f32, f32) {
    let [x, y, _, h] = row_rect(rt, row);
    (x + (col as f32 + 0.5) * column(rt), y + h / 2.0)
}

/// The width of a column: the tenth gap is the nearest one from 9.5 columns on.
fn column(rt: &Runtime<UiState>) -> f32 {
    let key = format!("row-txt-{}-0", ws(rt).active_pane_id().0);
    let [x, y, _, h] = row_rect(rt, 0);
    let at = |dx: f32| rt.text_offset_at(&key, x + dx, y + h / 2.0);
    let past = (0..2000).map(|n| n as f32 * 0.1);
    let nine = past.into_iter().find(|&dx| at(dx).is_some_and(|o| o >= 10));
    nine.expect("ten columns") / 9.5
}

fn press(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    frames(rt, 1);
}

fn drag_to(rt: &mut Runtime<UiState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    frames(rt, 2);
}

fn click(rt: &mut Runtime<UiState>, at: (f32, f32)) {
    press(rt, at);
    rt.pointer_up(at.0, at.1);
    frames(rt, 1);
}

const TEXT: &str = "let alpha = 1;\nlet beta = 2;\n\nend\n";

#[test]
fn a_drag_selects_across_rows_in_both_directions() {
    let mut rt = runtime(KeymapPreset::Helix, TEXT, false);
    let (from, to) = (cell(&rt, 0, 4), cell(&rt, 1, 7));
    press(&mut rt, from);
    assert_eq!(ws(&rt).mode(), Mode::Normal, "a click selects nothing yet");
    drag_to(&mut rt, to);
    assert_eq!(selected(&rt), "alpha = 1;\nlet beta");
    let back = cell(&rt, 0, 6);
    drag_to(&mut rt, back);
    assert_eq!(selected(&rt), "alp");
    rt.pointer_up(to.0, to.1);
    frames(&mut rt, 2);
    assert_eq!(ws(&rt).mode(), Mode::Select);

    let (from, to) = (cell(&rt, 1, 7), cell(&rt, 0, 4));
    press(&mut rt, from);
    drag_to(&mut rt, to);
    rt.pointer_up(to.0, to.1);
    assert_eq!(selected(&rt), "alpha = 1;\nlet beta");
}

#[test]
fn editors_with_a_bar_caret_select_up_to_the_nearest_gap() {
    let mut rt = runtime(KeymapPreset::VsCode, TEXT, false);
    let (w, (x, y)) = (column(&rt), cell(&rt, 0, 4));
    press(&mut rt, (x - w * 0.4, y));
    drag_to(&mut rt, (x + w * 4.4, y));
    assert_eq!(selected(&rt), "alpha");
    // The caret stands behind the word, and the status bar names that column.
    let texts: Vec<_> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == "Ln 1:10"), "{texts:?}");
}

#[test]
fn a_shaky_click_stays_a_click() {
    let mut rt = runtime(KeymapPreset::Neovim, TEXT, false);
    let (x, y) = cell(&rt, 0, 5);
    press(&mut rt, (x, y));
    drag_to(&mut rt, (x + 2.0, y + 2.0));
    rt.pointer_up(x + 2.0, y + 2.0);
    frames(&mut rt, 2);
    assert_eq!(ws(&rt).mode(), Mode::Normal);
    assert_eq!(selected(&rt), "l");
}

#[test]
fn two_clicks_select_a_word_and_three_a_line() {
    let mut rt = runtime(KeymapPreset::Neovim, TEXT, false);
    let at = cell(&rt, 1, 5);
    click(&mut rt, at);
    click(&mut rt, at);
    assert_eq!(selected(&rt), "beta");
    click(&mut rt, at);
    assert_eq!(selected(&rt), "let beta = 2;\n");
}

#[test]
fn shift_extends_from_the_caret() {
    let mut rt = runtime(KeymapPreset::Helix, TEXT, false);
    let at = cell(&rt, 0, 4);
    click(&mut rt, at);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    rt.physical_input(PhysicalInput::Modifiers(shift));
    let at = cell(&rt, 0, 8);
    click(&mut rt, at);
    assert_eq!(selected(&rt), "alpha");
}

#[test]
fn a_drag_past_the_edge_scrolls_and_keeps_selecting() {
    let text: String = (0..200).map(|n| format!("a longer line {n}\n")).collect();
    let mut rt = runtime(KeymapPreset::Helix, &text, false);
    let from = cell(&rt, 2, 0);
    press(&mut rt, from);
    drag_to(&mut rt, (from.0, 560.0));
    let first = selected(&rt).lines().count();
    frames(&mut rt, 60);
    let later = selected(&rt).lines().count();
    assert!(later > first + 10, "{first} then {later} lines");
    assert!(selected(&rt).starts_with("a longer line 2\n"));
    rt.pointer_up(from.0, 560.0);
    frames(&mut rt, 2);
    let later = selected(&rt).lines().count();
    frames(&mut rt, 30);
    assert_eq!(
        selected(&rt).lines().count(),
        later,
        "it stops with the button"
    );
}

#[test]
fn rich_markdown_selects_its_source_text() {
    let text = "# Title\n\nSome *plain* words here.\n\n- [ ] a task\n\n\n\nThe end.\n";
    let mut rt = runtime(KeymapPreset::VsCode, text, true);
    let [x, y, _, h] = row_rect(&rt, 0);
    press(&mut rt, (x + 1.0, y + h / 2.0));
    let [x, y, w, h] = row_rect(&rt, 2);
    drag_to(&mut rt, (x + w - 2.0, y + h / 2.0));
    rt.pointer_up(x + w - 2.0, y + h / 2.0);
    assert!(
        selected(&rt).ends_with("words here."),
        "{:?}",
        selected(&rt)
    );
    assert!(
        selected(&rt).contains("Title\n\nSome *plain*"),
        "{:?}",
        selected(&rt)
    );
    // Typing replaces what the mouse selected.
    rt.key(KeyEvent {
        key: Key::Text("X".into()),
        mods: Mods::default(),
    });
    frames(&mut rt, 2);
    assert_eq!(
        ws(&rt).active_text().unwrap().to_string(),
        "X\n\n- [ ] a task\n\n\n\nThe end.\n"
    );
}

fn type_text(rt: &mut Runtime<UiState>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.into()),
        mods: Mods::default(),
    });
    frames(rt, 2);
}

#[test]
fn a_click_ends_the_selection_and_typing_replaces_nothing() {
    let mut rt = runtime(KeymapPreset::VsCode, TEXT, false);
    let word = cell(&rt, 0, 5);
    click(&mut rt, word);
    click(&mut rt, word);
    assert_eq!(selected(&rt), "alpha");
    let (x, y) = cell(&rt, 0, 6);
    let before_p = (x - column(&rt) * 0.4, y);
    frames(&mut rt, 60);
    click(&mut rt, before_p);
    assert_eq!(ws(&rt).mode(), Mode::Insert);
    type_text(&mut rt, "Q");
    let text = ws(&rt).active_text().unwrap().to_string();
    assert!(text.starts_with("let alQpha = 1;\n"), "{text:?}");
}

#[test]
fn a_click_ends_the_selection_where_keys_are_commands() {
    for preset in [KeymapPreset::Helix, KeymapPreset::Neovim] {
        let mut rt = runtime(preset, TEXT, false);
        let word = cell(&rt, 0, 5);
        click(&mut rt, word);
        click(&mut rt, word);
        frames(&mut rt, 60);
        let p = cell(&rt, 0, 6);
        click(&mut rt, p);
        assert_eq!(ws(&rt).mode(), Mode::Normal);
        type_text(&mut rt, "l");
        type_text(&mut rt, "l");
        assert_eq!(selected(&rt), "a", "{preset:?}");
    }
}

#[test]
fn a_drag_from_insert_mode_takes_the_characters_it_covers() {
    // One jump, and the small steps of a real mouse, which stay below the drag's start at first.
    for (preset, steps) in [
        (KeymapPreset::Helix, 1),
        (KeymapPreset::Helix, 25),
        (KeymapPreset::Neovim, 25),
    ] {
        for (from, to) in [(4, 7), (7, 4)] {
            for half in [-0.4, 0.4] {
                let mut rt = runtime(preset, TEXT, false);
                type_text(&mut rt, "i");
                assert_eq!(ws(&rt).mode(), Mode::Insert);
                let ((x, y), (end, _)) = (cell(&rt, 1, from), cell(&rt, 1, to));
                let start = x + column(&rt) * half;
                press(&mut rt, (start, y));
                for step in 1..=steps {
                    let part = step as f32 / steps as f32;
                    drag_to(&mut rt, (start + (end - start) * part, y));
                }
                assert_eq!(selected(&rt), "beta", "{preset:?} {steps} {from} {half}");
            }
        }
    }
}
