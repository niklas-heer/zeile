#![forbid(unsafe_code)]
//! The sole crate in Zeile that imports `rune::*`. Maps plain display scenes and protocol
//! views into Rune elements.
//!
//! The editor plugs in through [`EditorHost`], a trait over plain `zeile-core`,
//! `zeile-display`, and `zeile-protocol` data. [`run`] opens the window (or renders a
//! headless `--snap` / `--scene`), and [`build_app`] returns the configured Rune app so tests
//! can drive it with `App::headless_runtime`.

mod chrome;
mod compose;
mod graph;
mod host;
mod icons;
mod keys;
mod metrics;
mod motion;
mod overlay;
mod pane;
mod panel;
mod ruler;
mod simple;
mod start;
mod state;
mod status;
mod terminal;
mod theme;
mod toast;
mod view;

pub use host::{
    BufferTab, CapabilityPrompt, ChromeInfo, CompletionOverlay, CompletionRow, ConflictBanner,
    EditorHost, HoverCard, KeymapPickerOverlay, KeymapRow, LaunchSpec, PalettePreview, PickerKind,
    PickerOverlay, PickerRow, PreviewLine, PromptOverlay, QuitConfirm, RecentProject,
    SearchOverlay, SearchRow, SidebarPanel, StartPage, ThemePickerOverlay, ThemeRow, UiCommand,
    UiOverlay, UiWaker, ViewPrefs, VmTelemetry,
};
pub use keys::key_inputs;
pub use simple::SimpleHost;
pub use state::UiState;
pub use terminal::{
    AgentFollowBanner, TERMINAL_DRAWER_H, TerminalDrawer, TerminalDrawerError, TerminalDrawerLine,
    TerminalDrawerSnapshot, TerminalSpan, terminal_key,
};
pub use theme::ThemePalette;

use rune::{App, AppSpec, CloseResponse, Ime, KeyEvent, QuitResponse, Tx};
use zeile_core::{Mode, Workspace};

use crate::metrics::SCROLLOFF_ROWS;
use crate::pane::{row_key, scroll_key};

/// Scene slots: `AppSpec::scenes` takes plain function pointers, so each slot applies the
/// host scene registered at its index.
macro_rules! scene_slots {
    ($($idx:literal => $name:ident),* $(,)?) => {
        $(fn $name(s: &mut UiState) { apply_scene_slot(s, $idx); })*
        const SCENE_SLOTS: &[fn(&mut UiState)] = &[$($name),*];
    };
}

scene_slots!(
    0 => scene_0, 1 => scene_1, 2 => scene_2, 3 => scene_3,
    4 => scene_4, 5 => scene_5, 6 => scene_6, 7 => scene_7,
    8 => scene_8, 9 => scene_9, 10 => scene_10, 11 => scene_11,
    12 => scene_12, 13 => scene_13, 14 => scene_14, 15 => scene_15,
);

fn apply_scene_slot(s: &mut UiState, idx: usize) {
    if let Some(name) = s.scenes.get(idx).copied() {
        s.host.apply_scene(name);
    }
}

fn fallback_init() -> UiState {
    UiState::new(Box::new(SimpleHost::new(Workspace::new())))
}

fn setup(s: &mut UiState, waker: rune::Waker) {
    s.host.setup(waker);
}

/// Scrolls the focused pane so its primary caret stays visible with [`SCROLLOFF_ROWS`] rows
/// of context in the direction it moved. Keyed on the caret itself (pane, buffer, row, byte),
/// so switching buffers or moving within a row is noticed too.
fn follow_caret(s: &UiState, tx: &mut Tx) {
    let ws = s.host.workspace();
    let pane = ws.active_pane_id();
    let meta = s.pane_meta(pane);
    let Some(row) = meta.active_row else {
        return;
    };
    let active = ws.active_pane();
    let caret = ws
        .buffer(active.buffer_id)
        .and_then(|b| b.text())
        .map_or(0, |t| {
            let sel = active.selections.primary();
            if ws.mode() == Mode::Insert {
                sel.head.0
            } else {
                sel.cursor(t).0
            }
        });
    let key = (pane, active.buffer_id, row, caret);
    let prev = s.followed.get();
    if prev == Some(key) {
        return;
    }
    s.followed.set(Some(key));
    let last = meta.row_count.saturating_sub(1);
    let above = row.saturating_sub(SCROLLOFF_ROWS);
    let below = (row + SCROLLOFF_ROWS).min(last);
    let targets: &[usize] = match prev {
        Some((p, b, prev_row, _)) if p == pane && b == active.buffer_id && row > prev_row => {
            &[below]
        }
        Some((p, b, prev_row, _)) if p == pane && b == active.buffer_id && row < prev_row => {
            &[above]
        }
        Some((p, b, prev_row, _)) if p == pane && b == active.buffer_id && row == prev_row => {
            &[row]
        }
        // A jump from an unknown position: reveals apply in order, so the second one only
        // scrolls when the first left the caret near the bottom edge.
        _ => &[above, below],
    };
    for &target in targets {
        tx.scroll_into_view_in(scroll_key(pane), row_key(pane, target));
    }
}

fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    for (pane, lines) in s.take_visible() {
        s.host.visible_lines(pane, lines);
    }
    let mut changed = s.host.poll(now);
    // The focused terminal caret and the following agent's dot blink: repaint on each flip.
    let blinking = s.host.terminal_drawer().is_some_and(|d| d.focused)
        || s.host.agent_follow().is_some_and(|a| a.active);
    if blinking && state::blink_phase(now) != state::blink_phase(s.now.get()) {
        changed = true;
    }
    // The which-key sheet waits a beat after a chord starts: repaint once that beat is over.
    if let Some(since) = s.pending_since.get() {
        let delay = f64::from(s.host.view_prefs().whichkey_delay_ms) / 1000.0;
        let due = |t: f64| t - since >= delay;
        if s.host.workspace().keymap().is_pending() && due(now) && !due(s.now.get()) {
            changed = true;
        }
    }
    s.now.set(now);
    follow_caret(s, tx);
    if s.host.quit_requested() {
        tx.quit();
    }
    changed
}

fn on_key_capture(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let keys = key_inputs(ev);
    if keys.is_empty() {
        return false;
    }
    // A key that cancels a chord is unbound, yet it still closes the which-key sheet.
    let was_pending = s.host.workspace().keymap().is_pending();
    let mut used = false;
    for k in keys {
        // While the terminal prompt has focus it owns typing; chords it does not claim
        // (such as the drawer toggle) still reach the editor.
        let routed = s.host.terminal_drawer().and_then(|d| terminal_key(d, k));
        if let Some(cmd) = routed {
            s.host.command(cmd);
            used = true;
        } else {
            used |= s.host.handle_key(k);
        }
    }
    if was_pending && !s.host.workspace().keymap().is_pending() {
        used = true;
    }
    follow_caret(s, tx);
    if s.host.quit_requested() {
        tx.quit();
    }
    used
}

fn on_ime(s: &mut UiState, ev: &Ime, _tx: &mut Tx) -> bool {
    match ev {
        Ime::Preedit(text, cursor, _) => {
            s.host.ime_preedit(text, *cursor);
            true
        }
        Ime::Commit(text) => {
            s.host.ime_commit(text);
            true
        }
        Ime::Disabled => {
            s.host.on_ime_cancel();
            true
        }
        _ => false,
    }
}

/// The window's close button: the host may veto to confirm unsaved changes first.
fn on_close_request(s: &mut UiState, _tx: &mut Tx) -> CloseResponse {
    if s.host.on_close_request() {
        CloseResponse::Close
    } else {
        CloseResponse::Defer
    }
}

/// An application quit (Cmd-Q, the Dock, logout): the same check as closing the window.
fn on_quit_request(s: &mut UiState, _tx: &mut Tx) -> QuitResponse {
    if s.host.on_close_request() {
        QuitResponse::Quit
    } else {
        QuitResponse::Defer
    }
}

/// The app is exiting (Rune may skip destructors): flush the session, stop services.
fn on_quit(s: &mut UiState, _tx: &mut Tx) {
    s.host.shutdown();
}

/// A named scene hook as Rune's `AppSpec` stores it.
type Scene = (&'static str, fn(&mut UiState));

/// The configured Rune app for `host`.
#[must_use]
pub fn build_app(host: Box<dyn EditorHost>, launch: LaunchSpec) -> App<UiState> {
    let mut names = launch.scenes;
    names.truncate(SCENE_SLOTS.len());
    let scenes: Vec<Scene> = names
        .iter()
        .zip(SCENE_SLOTS)
        .map(|(name, slot)| (*name, *slot))
        .collect();
    // `AppSpec::scenes` wants a `'static` slice; the app lives for the whole process.
    let scenes: &'static [Scene] = Box::leak(scenes.into_boxed_slice());
    let spec = AppSpec {
        scenes,
        setup: Some(setup),
        poll: Some(poll),
        ..AppSpec::new(launch.title, launch.size, fallback_init, view::view)
    };
    let mut state = UiState::new(host);
    state.scenes = names;
    let mut app = App::new(spec)
        .init(move || state)
        .on_key_capture(on_key_capture)
        .on_ime(on_ime)
        .on_close_request(on_close_request)
        .on_quit_request(on_quit_request)
        .on_quit(on_quit)
        .on_close(on_quit);
    if let Some(args) = launch.rune_args {
        app = app.args(args);
    }
    app
}

/// Opens the editor window, or renders headlessly for Rune's `--snap` / `--scene` flags.
/// Returns when the app quits.
pub fn run(host: Box<dyn EditorHost>, launch: LaunchSpec) {
    build_app(host, launch).run();
}

/// [`run`], returning start-up errors instead of exiting.
///
/// # Errors
/// When the window or a headless render can't start.
pub fn try_run(host: Box<dyn EditorHost>, launch: LaunchSpec) -> Result<(), String> {
    build_app(host, launch).try_run()
}

/// Command-line arguments Rune did not recognise (file paths, app flags), in order.
#[must_use]
pub fn cli_extra_args() -> Vec<String> {
    rune::extra_args().to_vec()
}

/// True when the process renders headlessly (`--snap`, `--tree`, ...).
#[must_use]
pub fn is_headless() -> bool {
    rune::is_headless()
}
