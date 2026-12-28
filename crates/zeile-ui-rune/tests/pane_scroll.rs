//! Headless tests for the link between a pane's `scroll_top_line` and its Rune viewport:
//! a saved scroll is applied once, and the real scroll is reported back to the host.

use std::path::PathBuf;

use rune::{Env, Runtime};
use zeile_core::{
    BufferId, DocumentText, KeyInput, LineIdx, PaneId, ProjectionKind, SelectionSet, TextDocument,
    Workspace,
};
use zeile_display::BufferDecorations;
use zeile_protocol::{EditorLayout, SidebarSide, UiDocument};
use zeile_ui_rune::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, LaunchSpec, SidebarPanel, SimpleHost,
    UiCommand, UiOverlay, UiState, UiWaker, ViewPrefs,
};

const SIZE: (f32, f32) = (1280.0, 800.0);
const SCROLL: &str = "pane-scroll-1";

/// [`SimpleHost`] that also keeps and records the scroll the UI reports.
struct ScrollHost {
    inner: SimpleHost,
    epoch: u64,
    reported: Vec<(PaneId, usize)>,
}

impl EditorHost for ScrollHost {
    fn workspace_epoch(&self) -> u64 {
        self.epoch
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
    fn view_prefs(&self) -> ViewPrefs {
        self.inner.view_prefs()
    }
    fn dock_panel(&self, plugin: &str) -> Option<SidebarPanel> {
        self.inner.dock_panel(plugin)
    }
    fn stands_in_for(&self, live: &str) -> Option<&str> {
        self.inner.stands_in_for(live)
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
    fn setup(&mut self, waker: UiWaker) {
        self.inner.setup(waker);
    }
    fn poll(&mut self, now_secs: f64) -> bool {
        self.inner.poll(now_secs)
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
    fn pane_scrolled(&mut self, pane: PaneId, top_line: usize) {
        self.reported.push((pane, top_line));
        if let Some(p) = self.inner.workspace_mut().pane_mut(pane) {
            p.scroll_top_line = top_line;
        }
    }
}

fn workspace(lines: usize, name: &str, projection: ProjectionKind, top: usize) -> Workspace {
    let text: String = (0..lines).map(|i| format!("line number {i}\n")).collect();
    let mut t = DocumentText::from(text.as_str());
    t.set_path(Some(PathBuf::from(name)));
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(t));
    let pane = ws.active_pane_mut();
    pane.projection = projection;
    pane.scroll_top_line = top;
    ws
}

fn runtime(ws: Workspace) -> Runtime<UiState> {
    let host = ScrollHost {
        inner: SimpleHost::new(ws),
        epoch: 0,
        reported: Vec::new(),
    };
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(SIZE, Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
}

fn host(rt: &Runtime<UiState>) -> &ScrollHost {
    rt.state.host_as::<ScrollHost>().expect("scroll host")
}

fn rect(rt: &Runtime<UiState>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn offset(rt: &Runtime<UiState>) -> f32 {
    #[allow(clippy::cast_possible_truncation)]
    rt.scroll_offset_f64(SCROLL).map_or(0.0, |(_, y)| y as f32)
}

#[test]
fn saved_scroll_lands_its_line_at_the_top_and_wheel_scroll_is_reported() {
    let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 150));
    let view = rect(&rt, SCROLL).expect("viewport is laid out");
    let row = rect(&rt, "p1r150").expect("the saved top line is mounted");
    assert!(
        (row[1] - view[1]).abs() < 0.5,
        "line 150 sits at the viewport top: row {row:?}, viewport {view:?}"
    );
    // The caret on line 0 is off screen now; its first reveal must not undo the restore.
    assert!(rect(&rt, "p1r0").is_none_or(|r| r[1] + r[3] <= view[1]));
    assert!(
        host(&rt).reported.iter().all(|&(_, line)| line == 150),
        "nothing but the restored line is reported: {:?}",
        host(&rt).reported
    );

    // The user scrolls further down with the wheel (negative `dy` is down, as on a window).
    let line_h = row[3];
    let before = offset(&rt);
    rt.wheel(
        view[0] + view[2] * 0.5,
        view[1] + view[3] * 0.5,
        -40.0 * line_h,
    );
    settle(&mut rt);
    let after = offset(&rt);
    assert!(
        after > before + line_h,
        "the wheel scrolled: {before} -> {after}"
    );
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let expected = (after / line_h + 1e-3).floor() as usize;
    let &(pane, top) = host(&rt).reported.last().expect("the scroll was reported");
    assert_eq!((pane, top), (PaneId(1), expected));
    assert_eq!(
        host(&rt).workspace().active_pane().scroll_top_line,
        expected
    );

    // The new value is never pushed back: the view stays where the user left it.
    settle(&mut rt);
    assert!((offset(&rt) - after).abs() < 0.5);
}

/// A pane on `text` named `name` (its extension picks the language), showing `projection`
/// with `top` as its saved scroll.
fn document(text: &str, name: &str, projection: ProjectionKind, top: usize) -> Workspace {
    let mut t = DocumentText::from(text);
    t.set_path(Some(PathBuf::from(name)));
    let mut ws = Workspace::new();
    ws.open_document(TextDocument::new(t));
    let pane = ws.active_pane_mut();
    pane.projection = projection;
    pane.scroll_top_line = top;
    ws
}

/// Lines of a table that rich Markdown collapses into one island row, after line 1.
const TABLE_LINES: usize = 4;

/// Rich Markdown whose rows differ in height (headings, compact blank lines, a table card)
/// and, past the table, sit `TABLE_LINES - 1` rows above their source line.
fn rich_markdown() -> String {
    let mut text = String::from("# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n");
    for i in text.lines().count()..400 {
        let line = match i % 12 {
            0 => format!("## Section {i}\n"),
            5 | 11 => "\n".to_owned(),
            _ => format!("Paragraph line {i} with a few words of prose.\n"),
        };
        text.push_str(&line);
    }
    text
}

/// The rich Markdown row showing source `line` (past the table).
fn md_row(line: usize) -> usize {
    line - (TABLE_LINES - 1)
}

/// Asserts the row keyed `key` starts at the viewport's top edge.
fn assert_at_top(rt: &Runtime<UiState>, key: &str) {
    let view = rect(rt, SCROLL).expect("viewport is laid out");
    let row = rect(rt, key).unwrap_or_else(|| panic!("{key} is mounted"));
    assert!(
        (row[1] - view[1]).abs() < 0.5,
        "{key} sits at the viewport top: row {row:?}, viewport {view:?}"
    );
}

/// Scrolls the pane `dy` points down with the wheel and returns the reported top line.
fn wheel_down(rt: &mut Runtime<UiState>, dy: f32) -> usize {
    let view = rect(rt, SCROLL).expect("viewport is laid out");
    let before = offset(rt);
    rt.wheel(view[0] + view[2] * 0.5, view[1] + view[3] * 0.5, -dy);
    settle(rt);
    assert!(offset(rt) > before + 1.0, "the wheel scrolled");
    let &(pane, top) = host(rt).reported.last().expect("the scroll was reported");
    assert_eq!(pane, PaneId(1));
    assert_eq!(host(rt).workspace().active_pane().scroll_top_line, top);
    top
}

/// Asserts the row keyed `key` is the one laid out across the viewport's top edge: it starts
/// at or above the edge and reaches more than half a point below it (a thinner sliver left
/// above the edge belongs to the row before, which does not count as the top).
fn assert_crosses_top(rt: &Runtime<UiState>, key: &str) {
    let view = rect(rt, SCROLL).expect("viewport is laid out");
    let row = rect(rt, key).unwrap_or_else(|| panic!("{key} is mounted"));
    let slack = 0.5;
    assert!(
        row[1] <= view[1] + slack && row[1] + row[3] > view[1] + slack,
        "{key} reaches the viewport top: row {row:?}, viewport {view:?}"
    );
}

#[test]
fn rich_markdown_restores_and_reports_its_real_top_row() {
    let text = rich_markdown();
    let mut rt = runtime(document(
        &text,
        "notes.md",
        ProjectionKind::MarkdownRich,
        150,
    ));
    // Lines 150..=161 hold paragraphs, a blank line, and a `##` heading.
    let heights: Vec<f32> = (150..162)
        .filter_map(|line| rect(&rt, &format!("p1r{}", md_row(line))).map(|r| r[3]))
        .collect();
    assert_eq!(
        heights.len(),
        12,
        "the rows below the restored top are mounted"
    );
    let (lo, hi) = heights
        .iter()
        .fold((f32::MAX, 0.0f32), |(lo, hi), &h| (lo.min(h), hi.max(h)));
    assert!(hi - lo > 4.0, "rows vary in height: {heights:?}");
    // Line 150 is row 147: the table above folds four lines into one card.
    assert_at_top(&rt, &format!("p1r{}", md_row(150)));
    assert!(
        rect(&rt, "p1r0").is_none_or(|r| r[1] + r[3] <= rect(&rt, SCROLL).unwrap()[1] + 0.5),
        "the caret's first reveal must not undo the restore"
    );
    assert!(
        host(&rt).reported.iter().all(|&(_, line)| line == 150),
        "measuring the real rows does not drift the saved line: {:?}",
        host(&rt).reported
    );

    let top = wheel_down(&mut rt, 1500.0);
    assert!(top > 160, "the wheel moved the top line down: {top}");
    assert_crosses_top(&rt, &format!("p1r{}", md_row(top)));
    // The new value is never pushed back.
    let at = offset(&rt);
    settle(&mut rt);
    assert!((offset(&rt) - at).abs() < 0.5);

    // A session saved now reopens with that line at the top.
    let rt = runtime(document(
        &text,
        "notes.md",
        ProjectionKind::MarkdownRich,
        top,
    ));
    assert_at_top(&rt, &format!("p1r{}", md_row(top)));
    assert!(
        host(&rt).reported.iter().all(|&(_, line)| line == top),
        "reopening reports nothing new: top {top}, reported {:?}, offset {}",
        host(&rt).reported,
        offset(&rt)
    );
}

#[test]
fn rich_org_restores_and_reports_its_real_top_row() {
    let mut text = String::new();
    for i in 0..300 {
        text.push_str(&match i % 10 {
            0 => format!("* Heading {i}\n"),
            4 => format!("** Sub heading {i}\n"),
            9 => "\n".to_owned(),
            _ => format!("Body line {i} of the outline.\n"),
        });
    }
    let mut rt = runtime(document(&text, "plan.org", ProjectionKind::OrgRich, 120));
    assert_at_top(&rt, "p1r120");
    assert!(host(&rt).reported.iter().all(|&(_, line)| line == 120));

    let top = wheel_down(&mut rt, 900.0);
    assert!(top > 125, "the wheel moved the top line down: {top}");
    assert_crosses_top(&rt, &format!("p1r{top}"));

    let rt = runtime(document(&text, "plan.org", ProjectionKind::OrgRich, top));
    assert_at_top(&rt, &format!("p1r{top}"));
}

#[test]
fn a_rich_pane_at_the_top_reports_nothing() {
    let rt = runtime(document(
        &rich_markdown(),
        "notes.md",
        ProjectionKind::MarkdownRich,
        0,
    ));
    assert!(offset(&rt) < 0.5);
    assert!(
        host(&rt).reported.is_empty(),
        "re-measuring rows at the top is not a scroll: {:?}",
        host(&rt).reported
    );
}

#[test]
fn switching_projects_reapplies_the_saved_scroll_with_reused_ids() {
    let mut rt = runtime(workspace(400, "old.rs", ProjectionKind::RawSource, 150));
    for top in [75, 0, 210] {
        let next = rt.state.host_as_mut::<ScrollHost>().unwrap();
        next.epoch += 1;
        *next.inner.workspace_mut() = workspace(400, "new.md", ProjectionKind::MarkdownRich, top);
        settle(&mut rt);
        let view = rect(&rt, SCROLL).unwrap();
        let row = rect(&rt, &format!("p1r{top}")).expect("new project's saved top row");
        assert!(
            (row[1] - view[1]).abs() < 0.5,
            "row {row:?} viewport {view:?} top {top}"
        );
        assert_eq!(host(&rt).workspace().active_pane().scroll_top_line, top);
    }
}

/// Runs `change` on the workspace, as a command would, and lets the window follow.
fn with_workspace(rt: &mut Runtime<UiState>, change: impl FnOnce(&mut Workspace)) {
    let host = rt.state.host_as_mut::<ScrollHost>().unwrap();
    change(host.inner.workspace_mut());
    settle(rt);
}

/// Opens another file of `lines` lines in the pane and returns the buffer shown before.
fn open_other(rt: &mut Runtime<UiState>, name: &str, lines: usize) -> BufferId {
    let before = host(rt).workspace().active_buffer_id();
    let text: String = (0..lines).map(|i| format!("other {i}\n")).collect();
    let mut t = DocumentText::from(text.as_str());
    t.set_path(Some(PathBuf::from(name)));
    with_workspace(rt, |ws| {
        ws.open_document(TextDocument::new(t));
    });
    before
}

/// Asserts the row keyed `key` is in sight.
fn assert_in_view(rt: &Runtime<UiState>, key: &str) {
    let view = rect(rt, SCROLL).unwrap();
    let row = rect(rt, key).unwrap_or_else(|| panic!("{key} is mounted"));
    assert!(
        row[1] >= view[1] - 0.5 && row[1] + row[3] <= view[1] + view[3] + 0.5,
        "{key} is in sight: row {row:?}, viewport {view:?}"
    );
}

#[test]
fn a_file_comes_back_with_the_view_it_was_left_with() {
    // The cursor near the top edge, near the bottom edge, and where scrolling left it behind.
    for (up, wheel, other) in [(18, 0.0, 400), (0, 0.0, 3), (0, 2000.0, 400)] {
        let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 0));
        with_workspace(&mut rt, |ws| keys(ws, &"j".repeat(120)));
        with_workspace(&mut rt, |ws| keys(ws, &"k".repeat(up)));
        if wheel > 0.0 {
            wheel_down(&mut rt, wheel);
        }
        let (left, line) = (offset(&rt), 120 - up);
        assert!(left > 100.0, "the file is scrolled");
        let top = host(&rt).workspace().active_pane().scroll_top_line;

        let first = open_other(&mut rt, "other.rs", other);
        assert!(offset(&rt) < 1.0, "a new file starts at its top");
        with_workspace(&mut rt, |ws| keys(ws, "jj"));
        with_workspace(&mut rt, |ws| assert!(ws.show_buffer(first)));
        assert_eq!(
            host(&rt).workspace().active_pane().scroll_top_line,
            top,
            "up {up}, wheel {wheel}, other {other}"
        );
        assert_at_top(&rt, &format!("p1r{top}"));
        // It stays there, and the next step of the cursor brings it into sight again.
        settle(&mut rt);
        assert_at_top(&rt, &format!("p1r{top}"));
        with_workspace(&mut rt, |ws| keys(ws, "k"));
        assert_in_view(&rt, &format!("p1r{}", line - 1));
    }
}

#[test]
fn a_rich_file_comes_back_with_the_view_it_was_left_with() {
    let mut rt = runtime(document(
        &rich_markdown(),
        "notes.md",
        ProjectionKind::MarkdownRich,
        0,
    ));
    wheel_down(&mut rt, 2500.0);
    // Scrolling can stop inside a row, and a file comes back with that row whole.
    let top = host(&rt).workspace().active_pane().scroll_top_line;
    let first = open_other(&mut rt, "other.rs", 400);
    with_workspace(&mut rt, |ws| assert!(ws.show_buffer(first)));
    assert_eq!(host(&rt).workspace().active_pane().scroll_top_line, top);
    assert_at_top(&rt, &format!("p1r{}", md_row(top)));
}

#[test]
fn a_jump_into_another_file_shows_its_target() {
    let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 0));
    with_workspace(&mut rt, |ws| keys(ws, &"j".repeat(120)));
    let jump = |ws: &mut Workspace, line: usize| {
        let at = ws
            .active_document()
            .unwrap()
            .text()
            .line_start_byte(LineIdx(line));
        ws.active_pane_mut().selections = SelectionSet::single(at);
    };
    // Into a file that opens for it, far down and near its top.
    let first = open_other(&mut rt, "other.rs", 400);
    let other = host(&rt).workspace().active_buffer_id();
    for (buffer, line) in [(first, 300), (other, 250), (first, 4), (other, 249)] {
        with_workspace(&mut rt, |ws| {
            assert!(ws.show_buffer(buffer));
            jump(ws, line);
        });
        assert_in_view(&rt, &format!("p1r{line}"));
    }
}

#[test]
fn a_dock_that_comes_and_goes_leaves_the_text_and_the_other_docks_alone() {
    let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 150));
    let docks = |rt: &mut Runtime<UiState>, all: &[(&str, SidebarSide)]| {
        let inner = &mut rt.state.host_as_mut::<ScrollHost>().unwrap().inner;
        inner.set_layout(EditorLayout {
            panels: all.iter().map(|&(n, side)| (n.into(), side)).collect(),
            ..EditorLayout::default()
        });
        inner.set_docks(
            all.iter()
                .map(|&(n, _)| SidebarPanel {
                    plugin: n.into(),
                    title: n.into(),
                    document: UiDocument::default(),
                })
                .collect(),
        );
        settle(rt);
    };
    let before = offset(&rt);
    docks(&mut rt, &[("logs", SidebarSide::Left)]);
    assert!((offset(&rt) - before).abs() < 0.5, "the text stays put");

    let [x, y, w, h] = rect(&rt, "dock-0-sidebar-resize").expect("a grip");
    let (x, y) = (x + w / 2.0, y + h / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x + 60.0, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + 60.0, y);
    settle(&mut rt);
    let logs = rect(&rt, "dock-0-sidebar").unwrap();

    // Its name sorts first, and it still takes the next free slot.
    docks(
        &mut rt,
        &[("live_a", SidebarSide::Right), ("logs", SidebarSide::Left)],
    );
    let new = rect(&rt, "dock-1-sidebar").expect("the new panel");
    assert!(new[0] > SIZE.0 / 2.0);
    assert_eq!(rect(&rt, "dock-0-sidebar").unwrap()[2], logs[2]);
    assert!((offset(&rt) - before).abs() < 0.5);

    docks(&mut rt, &[("logs", SidebarSide::Left)]);
    assert!(rect(&rt, "dock-1-sidebar").is_none());
    assert_eq!(rect(&rt, "dock-0-sidebar").unwrap(), logs);
    assert!((offset(&rt) - before).abs() < 0.5);

    // A live change of it takes its place and its size, and gives them back.
    let inner = &mut rt.state.host_as_mut::<ScrollHost>().unwrap().inner;
    inner.set_stand_in("live_logs", "logs");
    for name in ["live_logs", "logs"] {
        docks(&mut rt, &[(name, SidebarSide::Left)]);
        assert_eq!(rect(&rt, "dock-0-sidebar").unwrap(), logs, "{name}");
    }
}

fn keys(ws: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        ws.handle_key(KeyInput::char(key));
    }
}

#[test]
fn a_new_text_size_keeps_the_line_at_the_top_and_the_caret_in_view() {
    let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 0));
    let resize = |rt: &mut Runtime<UiState>, size: f32| {
        let inner = &mut rt.state.host_as_mut::<ScrollHost>().unwrap().inner;
        let mut prefs = inner.view_prefs();
        prefs.font_size = size;
        inner.set_view_prefs(prefs);
        settle(rt);
    };
    // Reading somewhere else: the same line stays at the top.
    let top = wheel_down(&mut rt, 3000.0);
    resize(&mut rt, 20.0);
    assert_eq!(host(&rt).workspace().active_pane().scroll_top_line, top);
    assert_crosses_top(&rt, &format!("p1r{top}"));

    // Editing near the bottom: larger rows must not push the caret out.
    let mut rt = runtime(workspace(400, "long.rs", ProjectionKind::RawSource, 0));
    let line = 28;
    let ws = rt
        .state
        .host_as_mut::<ScrollHost>()
        .unwrap()
        .inner
        .workspace_mut();
    keys(ws, &"j".repeat(line));
    settle(&mut rt);
    resize(&mut rt, 24.0);
    let row = rect(&rt, &format!("p1r{line}")).expect("the caret's row is mounted");
    let view = rect(&rt, SCROLL).unwrap();
    assert!(
        row[1] >= view[1] && row[1] + row[3] <= view[1] + view[3],
        "{row:?} in {view:?}"
    );
}

#[test]
fn the_caret_stays_on_its_letter_in_a_line_scrolled_sideways() {
    let text = format!("short\n{}\n", "word ".repeat(80));
    let mut rt = runtime(document(&text, "long.rs", ProjectionKind::RawSource, 0));
    let ws = rt
        .state
        .host_as_mut::<ScrollHost>()
        .unwrap()
        .inner
        .workspace_mut();
    keys(ws, "jgl");
    settle(&mut rt);
    let caret = rect(&rt, "caret-1").expect("a caret");
    let words = rect(&rt, "row-txt-1-1").expect("its text");
    let end = words[0] + words[2];
    assert!(words[0] < 0.0, "the line is scrolled: {words:?}");
    assert!(
        (caret[0] + caret[2] - end).abs() < 2.0 * caret[2],
        "{caret:?} {words:?}"
    );
}

#[test]
fn a_line_scrolled_sideways_comes_back_when_its_pane_gets_room() {
    let text = "word ".repeat(12);
    let mut rt = runtime(document(&text, "long.rs", ProjectionKind::RawSource, 0));
    let start = rect(&rt, "row-txt-1-0").expect("its text")[0];
    let ws = rt
        .state
        .host_as_mut::<ScrollHost>()
        .unwrap()
        .inner
        .workspace_mut();
    keys(ws, "gl");
    settle(&mut rt);
    // As narrow as a docked panel leaves it just before the panel folds.
    rt.set_viewport((420.0, SIZE.1), 1.0);
    settle(&mut rt);
    let narrow = rect(&rt, "row-txt-1-0").unwrap()[0];
    assert!(narrow < start, "scrolled to the caret: {narrow} < {start}");
    rt.set_viewport(SIZE, 1.0);
    settle(&mut rt);
    assert_eq!(rect(&rt, "row-txt-1-0").unwrap()[0], start);
}
