//! Headless tests for the link between a pane's `scroll_top_line` and its Rune viewport:
//! a saved scroll is applied once, and the real scroll is reported back to the host.

use std::path::PathBuf;

use rune::{Env, Runtime};
use zeile_core::{
    BufferId, DocumentText, KeyInput, PaneId, ProjectionKind, TextDocument, Workspace,
};
use zeile_display::BufferDecorations;
use zeile_protocol::UiDocument;
use zeile_ui_rune::{
    CapabilityPrompt, ChromeInfo, ConflictBanner, EditorHost, LaunchSpec, SidebarPanel, SimpleHost,
    UiCommand, UiOverlay, UiState, UiWaker,
};

const SIZE: (f32, f32) = (1280.0, 800.0);
const SCROLL: &str = "pane-scroll-1";

/// [`SimpleHost`] that also keeps and records the scroll the UI reports.
struct ScrollHost {
    inner: SimpleHost,
    reported: Vec<(PaneId, usize)>,
}

impl EditorHost for ScrollHost {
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

#[test]
fn rich_markdown_keeps_its_saved_scroll_untouched() {
    let rt = runtime(workspace(
        400,
        "notes.md",
        ProjectionKind::MarkdownRich,
        150,
    ));
    assert!(
        offset(&rt) < 0.5,
        "estimated rows are not guessed into an offset"
    );
    assert!(host(&rt).reported.is_empty());
    assert_eq!(host(&rt).workspace().active_pane().scroll_top_line, 150);
}
