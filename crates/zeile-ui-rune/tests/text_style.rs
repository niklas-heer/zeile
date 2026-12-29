//! Headless tests for styling the text area: geometry (`CodeMetrics`), caret shapes and
//! contrast, styled faces, prose, ruler, terminal, unchanged unstyled output, and cache
//! invalidation on `style().rev` changes.

use std::path::PathBuf;
use std::sync::Arc;

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use zeile_core::{
    BufferId, CommandId, DocumentText, KeyInput, Keymap, KeymapPreset, LanguageId, Mode, PaneId,
    ProjectionKind, TextDocument, Workspace,
};
use zeile_display::{BufferDecorations, DisplayFace};
use zeile_protocol::{StyleRule, StyleSheet, UiDocument};
use zeile_ui_rune::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, LaunchSpec, SidebarPanel, SimpleHost,
    StyleLayer, StyleOwner, StyleStack, TerminalDrawer, TerminalDrawerLine, TerminalDrawerSnapshot,
    ThemePalette, UiCommand, UiOverlay, UiState, UiWaker, ViewPrefs,
};

struct StyledHost {
    inner: SimpleHost,
    layers: Vec<StyleLayer>,
    style_rev: u64,
    polled_style_rev: u64,
}

impl StyledHost {
    fn new(ws: Workspace) -> Self {
        Self {
            inner: SimpleHost::new(ws),
            layers: Vec::new(),
            style_rev: 0,
            polled_style_rev: 0,
        }
    }

    fn set_sheet(&mut self, sheet: StyleSheet) {
        self.layers = vec![StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        self.style_rev += 1;
    }

    fn clear_styles(&mut self) {
        self.layers.clear();
        self.style_rev += 1;
    }
}

impl EditorHost for StyledHost {
    fn style(&self) -> StyleStack<'_> {
        StyleStack {
            rev: self.style_rev,
            layers: &self.layers,
        }
    }
    fn workspace(&self) -> &Workspace {
        self.inner.workspace()
    }
    fn decorations(&self, buffer: BufferId) -> Option<&BufferDecorations> {
        self.inner.decorations(buffer)
    }
    fn version(&self) -> u64 {
        self.inner.version()
    }
    fn chrome(&self) -> ChromeInfo {
        self.inner.chrome()
    }
    fn overlay(&self) -> Option<&UiOverlay> {
        self.inner.overlay()
    }
    fn sidebar(&self) -> &[SidebarPanel] {
        self.inner.sidebar()
    }
    fn panel_document(&self, buffer: BufferId) -> Option<&UiDocument> {
        self.inner.panel_document(buffer)
    }
    fn capability_prompt(&self) -> Option<&CapabilityPrompt> {
        self.inner.capability_prompt()
    }
    fn conflict(&self) -> Option<&ConflictBanner> {
        self.inner.conflict()
    }
    fn terminal_drawer(&self) -> Option<&TerminalDrawer> {
        self.inner.terminal_drawer()
    }
    fn view_prefs(&self) -> ViewPrefs {
        self.inner.view_prefs()
    }
    fn theme(&self) -> ThemePalette {
        self.inner.theme()
    }
    fn setup(&mut self, waker: UiWaker) {
        self.inner.setup(waker);
    }
    fn poll(&mut self, now_secs: f64) -> bool {
        let style_changed = self.polled_style_rev != self.style_rev;
        self.polled_style_rev = self.style_rev;
        self.inner.poll(now_secs) || style_changed
    }
    fn handle_key(&mut self, key: KeyInput) -> bool {
        self.inner.handle_key(key)
    }
    fn ime_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) {
        self.inner.ime_preedit(text, cursor);
    }
    fn ime_commit(&mut self, text: &str) {
        self.inner.ime_commit(text);
    }
    fn command(&mut self, command: UiCommand) {
        self.inner.command(command);
    }
    fn apply_scene(&mut self, name: &str) {
        self.inner.apply_scene(name);
    }
}

const SIZE: (f32, f32) = (1000.0, 600.0);
const CODE: &str = "let alpha = 1;\nlet beta = 2;\nfn gamma() {}\n";

fn rule(part: &str, state: &str) -> StyleRule {
    StyleRule {
        part: part.to_owned(),
        state: state.to_owned(),
        ..StyleRule::default()
    }
}

fn runtime_with(
    preset: KeymapPreset,
    text: &str,
    rich: bool,
    sheet: Option<StyleSheet>,
) -> Runtime<UiState> {
    let mut ws = Workspace::new();
    ws.set_keymap(Keymap::for_preset(preset));
    let mut doc = TextDocument::new(DocumentText::from(text));
    if rich {
        doc.set_language(LanguageId::Markdown);
    } else {
        let mut dt = DocumentText::from(text);
        dt.set_path(Some(PathBuf::from("main.rs")));
        doc = TextDocument::new(dt);
    }
    ws.open_document(doc);
    if rich {
        ws.active_pane_mut().projection = ProjectionKind::MarkdownRich;
    }
    let mut host = StyledHost::new(ws);
    if let Some(s) = sheet {
        host.set_sheet(s);
    }
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    frames(&mut rt, 10);
    rt
}

fn frames(rt: &mut Runtime<UiState>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn ws(rt: &Runtime<UiState>) -> &Workspace {
    rt.state.host_as::<StyledHost>().unwrap().workspace()
}

fn selected(rt: &Runtime<UiState>) -> String {
    let ws = ws(rt);
    let r = ws.selections().primary();
    let text = ws.active_text().unwrap();
    text.slice_str(r.start(), r.end()).into_owned()
}

fn rect_of(rt: &Runtime<UiState>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn column(rt: &Runtime<UiState>) -> f32 {
    let key = format!("row-txt-{}-0", ws(rt).active_pane_id().0);
    let [x, y, _, h] = rect_of(rt, &key);
    let at = |dx: f32| rt.text_offset_at(&key, x + dx, y + h / 2.0);
    let nine = (0..3000)
        .map(|n| n as f32 * 0.1)
        .find(|&dx| at(dx).is_some_and(|o| o >= 10));
    nine.expect("ten columns") / 9.5
}

fn click(rt: &mut Runtime<UiState>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    frames(rt, 1);
    rt.pointer_up(x, y);
    frames(rt, 2);
}

fn type_key(rt: &mut Runtime<UiState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    frames(rt, 3);
}

#[test]
fn hit_testing_and_caret_agree_with_wide_gutter_inset_and_letter_spacing() {
    let plain = runtime_with(KeymapPreset::Helix, CODE, false, None);
    let plain_txt = rect_of(&plain, "row-txt-1-0");
    let plain_col = column(&plain);

    let sheet = StyleSheet {
        rules: vec![
            StyleRule {
                width: 110,
                pad_x: 14,
                ..rule("editor.gutter", "")
            },
            StyleRule {
                pad_x: 20,
                spacing: 25, // +2.5pt per character
                ..rule("editor.text", "")
            },
            StyleRule {
                motion_ms: 0,
                ..rule("editor.caret", "")
            },
        ],
        ..StyleSheet::default()
    };
    assert_eq!(sheet.validate(), Ok(()));

    let mut styled = runtime_with(KeymapPreset::Helix, CODE, false, Some(sheet));
    let styled_txt = rect_of(&styled, "row-txt-1-0");
    let styled_col = column(&styled);

    // Wide gutter + gutter pad_x + text pad_x shift the text well to the right.
    assert!(
        styled_txt[0] > plain_txt[0] + 90.0,
        "text shifted right: plain={} styled={}",
        plain_txt[0],
        styled_txt[0]
    );
    // Letter spacing widens each monospace column by ~2.5pt.
    assert!(
        (styled_col - (plain_col + 2.5)).abs() < 0.35,
        "column widened by ~2.5pt: plain={plain_col} styled={styled_col}"
    );

    // Clicking on the wide gutter clamps to column 0 (never hits line numbers).
    click(
        &mut styled,
        styled_txt[0] - 40.0,
        styled_txt[1] + styled_txt[3] / 2.0,
    );
    assert_eq!(selected(&styled), "l");

    // Clicking column 4 ('a' in "let alpha = 1;") places the caret on byte 4.
    let col4_x = styled_txt[0] + 4.5 * styled_col;
    let row0_y = styled_txt[1] + styled_txt[3] / 2.0;
    click(&mut styled, col4_x, row0_y);
    assert_eq!(selected(&styled), "a");
    assert_eq!(ws(&styled).selections().primary().start().0, 4);

    // Drawn caret rect aligns with column 4 and has the widened cell width.
    let caret4 = rect_of(&styled, "caret-1");
    let expected_x = styled_txt[0] + 4.0 * styled_col;
    assert!(
        (caret4[0] - expected_x).abs() < 1.5,
        "caret x {} vs expected {} (col={})",
        caret4[0],
        expected_x,
        styled_col
    );
    assert!(
        (caret4[2] - styled_col.ceil()).abs() < 1.0,
        "caret width {} vs col {}",
        caret4[2],
        styled_col
    );

    // Drag across rows from col 4 on row 0 to col 7 on row 1.
    let row1 = rect_of(&styled, "row-txt-1-1");
    let col7_x = row1[0] + 7.5 * styled_col;
    let row1_y = row1[1] + row1[3] / 2.0;
    styled.pointer_move(col4_x, row0_y);
    styled.pointer_down(col4_x, row0_y);
    frames(&mut styled, 1);
    styled.pointer_move(col7_x, row1_y);
    frames(&mut styled, 2);
    styled.pointer_up(col7_x, row1_y);
    frames(&mut styled, 2);
    assert_eq!(selected(&styled), "alpha = 1;\nlet beta");
}

#[test]
fn each_caret_shape_applies_per_mode() {
    let sheet = StyleSheet {
        rules: vec![
            StyleRule {
                motion_ms: 0,
                ..rule("editor.caret", "")
            },
            StyleRule {
                shape: "hollow".into(),
                width: 2,
                bg: "#00ff88".into(),
                ..rule("editor.caret", "normal")
            },
            StyleRule {
                shape: "bar".into(),
                width: 4,
                bg: "#ff4488".into(),
                ..rule("editor.caret", "insert")
            },
            StyleRule {
                shape: "underline".into(),
                width: 3,
                bg: "#44ccff".into(),
                ..rule("editor.caret", "select")
            },
            StyleRule {
                shape: "block".into(),
                width: 14,
                bg: "#ffee00".into(),
                ..rule("editor.caret", "inactive")
            },
        ],
        ..StyleSheet::default()
    };
    assert_eq!(sheet.validate(), Ok(()));

    let mut rt = runtime_with(KeymapPreset::Helix, CODE, false, Some(sheet));
    let col_w = column(&rt);

    // Normal mode: hollow cell sized to char_w.ceil() x (line_h - 4).
    assert_eq!(ws(&rt).mode(), Mode::Normal);
    let normal_caret = rect_of(&rt, "caret-1");
    assert!(
        (normal_caret[2] - col_w.ceil()).abs() < 1.0,
        "normal hollow width: {normal_caret:?}"
    );
    assert!(
        normal_caret[3] > 10.0,
        "normal hollow height: {normal_caret:?}"
    );

    // Insert mode: 4pt bar.
    type_key(&mut rt, Key::Text("i".into()));
    assert_eq!(ws(&rt).mode(), Mode::Insert);
    let insert_caret = rect_of(&rt, "caret-1");
    assert!(
        (insert_caret[2] - 4.0).abs() < 0.5,
        "insert bar width 4pt: {insert_caret:?}"
    );
    assert!(
        insert_caret[3] > 10.0,
        "insert bar height: {insert_caret:?}"
    );

    // Select mode: 3pt tall underline near the bottom of the row.
    type_key(&mut rt, Key::Escape);
    type_key(&mut rt, Key::Text("v".into()));
    assert_eq!(ws(&rt).mode(), Mode::Select);
    let select_caret = rect_of(&rt, "caret-1");
    assert!(
        (select_caret[2] - col_w.ceil()).abs() < 1.0,
        "select underline width: {select_caret:?}"
    );
    assert!(
        (select_caret[3] - 3.0).abs() < 0.5,
        "select underline height 3pt: {select_caret:?}"
    );
    assert!(
        select_caret[1] > normal_caret[1] + 8.0,
        "underline sits near the bottom: {select_caret:?} vs {normal_caret:?}"
    );

    // Split pane: pane 1 becomes inactive and uses the inactive 14pt block caret.
    rt.state
        .host_as_mut::<StyledHost>()
        .unwrap()
        .inner
        .workspace_mut()
        .execute_command(CommandId::SplitVertical);
    frames(&mut rt, 6);
    assert_ne!(ws(&rt).active_pane_id(), PaneId(1));
    let inactive_caret = rect_of(&rt, "caret-1");
    assert!(
        (inactive_caret[2] - 14.0).abs() < 0.5,
        "inactive block width 14pt: {inactive_caret:?}"
    );
    assert!(
        inactive_caret[3] > 10.0,
        "inactive block height: {inactive_caret:?}"
    );
}

#[test]
fn styled_ruler_prose_and_terminal_apply_dimensions() {
    let md = "# Heading\n\nSome prose with `code` and #tag.\n";
    let sheet = StyleSheet {
        rules: vec![
            StyleRule {
                width: 18,
                bg: "#101820".into(),
                ..rule("editor.ruler", "")
            },
            StyleRule {
                pad_x: 60,
                width: 500,
                size: 18,
                fg: "#ddeeff".into(),
                ..rule("editor.prose", "")
            },
            StyleRule {
                fg: "#ff6600".into(),
                italic: 1,
                weight: 700,
                ..rule("syntax.keyword", "")
            },
            StyleRule {
                fg: "#aabbcc".into(),
                bg: "#111620".into(),
                pad_x: 24,
                pad_y: 12,
                ..rule("terminal", "")
            },
        ],
        ..StyleSheet::default()
    };
    assert_eq!(sheet.validate(), Ok(()));

    let mut rt = runtime_with(KeymapPreset::Helix, md, true, Some(sheet));
    let ruler = rect_of(&rt, "ruler-1");
    assert!(
        (ruler[2] - 18.0).abs() < 0.5,
        "styled ruler is 18pt wide: {ruler:?}"
    );
    let prose_txt = rect_of(&rt, "row-txt-1-2");
    assert!(
        (prose_txt[0] - 60.0).abs() < 1.5,
        "prose pad_x shifts text to 60pt: {prose_txt:?}"
    );

    // Open terminal drawer and verify it lays out cleanly with styled padding.
    rt.state
        .host_as_mut::<StyledHost>()
        .unwrap()
        .inner
        .set_terminal(Some(TerminalDrawer {
            visible: true,
            focused: true,
            input: "cargo test".into(),
            snapshot: TerminalDrawerSnapshot {
                shell: "zsh".into(),
                cwd: "~/zeile".into(),
                running: false,
                exit_code: Some(0),
                lines: vec![TerminalDrawerLine {
                    text: "ok".into(),
                    spans: Vec::new(),
                }],
                detected_errors: Vec::new(),
            },
        }));
    frames(&mut rt, 4);
    assert!(rt.find("terminal-drawer").is_some());
    let scroll = rect_of(&rt, "term-scrollback");
    let line = rect_of(&rt, "term-line-0");
    assert!(
        (line[0] - (scroll[0] + 24.0)).abs() < 1.5,
        "terminal pad_x shifts output: line={line:?} scroll={scroll:?}"
    );
}

#[test]
fn output_is_unchanged_without_style_layers() {
    let mut ws1 = Workspace::new();
    let mut dt1 = DocumentText::from(CODE);
    dt1.set_path(Some(PathBuf::from("main.rs")));
    ws1.open_document(TextDocument::new(dt1));
    let mut plain_host = SimpleHost::new(ws1);
    let buf = plain_host.workspace().active_buffer_id();
    let mut dec = BufferDecorations::default();
    dec.syntax_runs_by_line
        .insert(0, vec![(0, 3, DisplayFace::Keyword)]);
    plain_host.set_decorations(buf, dec.clone());

    let mut ws2 = Workspace::new();
    let mut dt2 = DocumentText::from(CODE);
    dt2.set_path(Some(PathBuf::from("main.rs")));
    ws2.open_document(TextDocument::new(dt2));
    let mut styled_host = StyledHost::new(ws2);
    styled_host.inner.set_decorations(buf, dec);

    let mut rt_plain = zeile_ui_rune::build_app(Box::new(plain_host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    let mut rt_empty = zeile_ui_rune::build_app(Box::new(styled_host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    frames(&mut rt_plain, 8);
    frames(&mut rt_empty, 8);

    let snap = |rt: &Runtime<UiState>| -> Vec<(Option<String>, [f32; 4], Option<String>)> {
        rt.elements()
            .into_iter()
            .map(|e| (e.key, e.rect, e.text))
            .collect()
    };
    assert_eq!(snap(&rt_plain), snap(&rt_empty));
}

#[test]
fn changing_style_rev_updates_layout_without_bumping_host_version() {
    let mut rt = runtime_with(KeymapPreset::Helix, CODE, false, None);
    let before = rect_of(&rt, "row-txt-1-0")[0];
    let version_before = rt.state.host().version();

    let sheet = StyleSheet {
        rules: vec![StyleRule {
            width: 120,
            ..rule("editor.gutter", "")
        }],
        ..StyleSheet::default()
    };
    rt.state
        .host_as_mut::<StyledHost>()
        .unwrap()
        .set_sheet(sheet);
    assert_eq!(rt.state.host().version(), version_before);
    frames(&mut rt, 4);

    let after = rect_of(&rt, "row-txt-1-0")[0];
    assert!(
        after > before + 50.0,
        "style rev change moved text from {before} to {after}"
    );

    // Clearing the style layer returns to the exact original layout.
    rt.state.host_as_mut::<StyledHost>().unwrap().clear_styles();
    frames(&mut rt, 4);
    let restored = rect_of(&rt, "row-txt-1-0")[0];
    assert!(
        (restored - before).abs() < 0.5,
        "cleared style restored {restored} to {before}"
    );
}

#[test]
fn styled_code_faces_gutter_guides_brackets_and_caret_contrast_render_cleanly() {
    let sheet = StyleSheet {
        tokens: [("brand", "#66ccff")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into(),
        rules: vec![
            StyleRule {
                bg: "#0f1117".into(),
                fg: "#e8ecf4".into(),
                ..rule("editor", "focused")
            },
            StyleRule {
                bg: "#0b0d12".into(),
                fg: "#8890a4".into(),
                ..rule("editor", "inactive")
            },
            StyleRule {
                bg: "#182030".into(),
                border: "$brand".into(),
                border_width: 1,
                radius: 3,
                ..rule("editor.current_line", "focused")
            },
            StyleRule {
                bg: "#121620".into(),
                ..rule("editor.current_line", "inactive")
            },
            StyleRule {
                bg: "#264066".into(),
                radius: 2,
                ..rule("editor.selection", "focused")
            },
            StyleRule {
                bg: "#1a2840".into(),
                ..rule("editor.selection", "inactive")
            },
            StyleRule {
                bg: "#334455".into(),
                border: "$brand".into(),
                radius: 2,
                ..rule("editor.bracket", "")
            },
            StyleRule {
                fg: "#778899".into(),
                bg: "#10131c".into(),
                border: "#22293a".into(),
                border_width: 1,
                size: 12,
                weight: 500,
                ..rule("editor.gutter", "")
            },
            StyleRule {
                fg: "$brand".into(),
                weight: 700,
                ..rule("editor.gutter", "selected")
            },
            StyleRule {
                fg: "#445066".into(),
                ..rule("editor.gutter", "inactive")
            },
            StyleRule {
                bg: "#202838".into(),
                width: 1,
                ..rule("editor.indent_guide", "")
            },
            StyleRule {
                bg: "$brand".into(),
                width: 2,
                ..rule("editor.indent_guide", "selected")
            },
            StyleRule {
                // Intentionally matches the canvas bg so the 1.5:1 contrast floor engages.
                bg: "#0f1117".into(),
                motion_ms: 80,
                ..rule("editor.caret", "normal")
            },
            StyleRule {
                fg: "#ff88aa".into(),
                weight: 700,
                italic: 1,
                ..rule("syntax.keyword", "")
            },
        ],
    };
    assert_eq!(sheet.validate(), Ok(()));

    let code = "fn outer() {\n    if true {\n        let x = (1 + 2);\n    }\n}\n";
    let mut rt = runtime_with(KeymapPreset::Helix, code, false, Some(sheet));
    assert!(rt.find("p1r0").is_some());
    assert!(rt.find("p1r2").is_some());
    assert!(rt.find("caret-1").is_some());

    // Split vertically so both focused and inactive states render simultaneously.
    rt.state
        .host_as_mut::<StyledHost>()
        .unwrap()
        .inner
        .workspace_mut()
        .execute_command(CommandId::SplitVertical);
    frames(&mut rt, 4);
    assert!(rt.find("caret-1").is_some());
    assert!(rt.find("caret-2").is_some());
}
