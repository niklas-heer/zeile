#![forbid(unsafe_code)]
//! The sole crate in Zeile that imports `rune::*`. Maps plain display scenes and protocol
//! views into Rune elements.
//!
//! The editor plugs in through [`EditorHost`], a trait over plain `zeile-core`,
//! `zeile-display`, and `zeile-protocol` data. [`run`] opens the window (or renders a
//! headless `--snap` / `--scene`), and [`build_app`] returns the configured Rune app so tests
//! can drive it with `App::headless_runtime`.

mod agent_studio;
mod asked;
mod chrome;
mod clipboard;
mod compose;
mod consent;
mod dock;
mod fit;
mod git_workbench;
mod graph;
mod host;
mod icons;
mod inspect;
mod keys;
mod live;
mod metrics;
mod motion;
mod option_key;
mod overlay;
mod pane;
mod panel;
mod parts;
mod pointer;
mod popup;
mod reader;
mod ruler;
mod settings;
mod shortcuts;
mod sight;
mod simple;
mod start;
mod state;
mod status;
mod style;
mod surface;
mod swell;
mod terminal;
mod theme;
mod toast;
mod view;

pub use agent_studio::{
    AgentApprovalView, AgentCompareChange, AgentCompareFile, AgentCompareSide, AgentCompareView,
    AgentComposer, AgentField, AgentFilePill, AgentLive, AgentProjectGroup, AgentProviderView,
    AgentRole, AgentRuntimeMode, AgentStudioCmd, AgentStudioView, AgentThreadDetail,
    AgentThreadRow, AgentThreadState, AgentToolCallView, AgentTurnView, ModelPicker, agent_key,
    agent_text,
};
pub use chrome::hint_keys;
pub use git_workbench::{git_key, git_text};
pub use host::{
    BUNDLED_UI_FAMILY, BufferTab, CapabilityAsk, CapabilityPrompt, ChromeInfo, CodeEmbedPreview,
    CompletionOverlay, CompletionRow, ConflictBanner, EditorHost, EnvironmentChooserOverlay,
    EnvironmentImportOverlay, EnvironmentPluginSummary, EnvironmentPreview, EnvironmentRow,
    FALLBACK_MONO_FAMILY, FALLBACK_UI_FAMILY, FontOption, GitBranchView, GitCheckOutcome,
    GitCommitComposer, GitCreateReviewComposer, GitDiffHunkView, GitDiffLine, GitDiffLineKind,
    GitLogView, GitPromptKind, GitPromptState, GitReviewCheckView, GitReviewCommentView,
    GitReviewDetailView, GitReviewFilter, GitReviewSummaryView, GitSectionKind, GitStashView,
    GitStatusItem, GitSubmitReviewComposer, GitWorkbenchCmd, GitWorkbenchFocus, GitWorkbenchTab,
    GitWorkbenchView, HoverCard, KeymapPickerOverlay, KeymapRow, LaunchSpec, OpenDialog,
    PalettePreview, PasteRequest, PickerKind, PickerOverlay, PickerRow, PreviewLine, PromptOverlay,
    QuitConfirm, RecentProject, SearchOverlay, SearchRow, SettingsCategoryTab, SettingsCmd,
    SettingsView, SidebarPanel, StartPage, StyleLayer, StyleOwner, StyleStack, SurfaceItem,
    ThemeFilter, ThemePickerOverlay, ThemeRow, ToastButton, UiCommand, UiOverlay, UiWaker,
    ViewPrefs, VmTelemetry,
};
pub use icons::{icon_exists, icon_names};
pub use keys::{key_inputs, mac_command_as_ctrl};
pub use live::{
    LIVE_ASK_KEYS, LIVE_KEYS, LiveAgent, LiveChangeState, LiveChangeView, LiveClientView, LiveCmd,
    LiveEvalView, LiveGrantPrompt, LiveLayoutRequest, LiveModuleLayout, LiveNeed, LiveNews,
    LivePermission, LivePulse, LivePulseTarget, LiveUi, Painter, Picture, PictureLook, StyleEdit,
};
pub use metrics::code_font_features;
pub use settings::{settings_key, settings_text, visible_settings};
pub use simple::{PopupFn, SimpleHost};
use state::Restored;
pub use state::UiState;
pub use terminal::{
    AgentFollowBanner, TERMINAL_DRAWER_H, TerminalDrawer, TerminalDrawerError, TerminalDrawerLine,
    TerminalDrawerSnapshot, TerminalSpan, terminal_key,
};
pub use theme::ThemePalette;

use rune::{App, AppSpec, CloseResponse, Ime, KeyEvent, QuitResponse, Tx};
use zeile_core::{KeyInput, Mode, PaneId, Workspace};

use crate::metrics::SCROLLOFF_ROWS;
use crate::option_key::OptionKey;
use crate::pane::{row_key, row_of_key, rows_key, scroll_key};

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
    16 => scene_16, 17 => scene_17, 18 => scene_18, 19 => scene_19,
    20 => scene_20, 21 => scene_21, 22 => scene_22, 23 => scene_23, 24 => scene_24,
    25 => scene_25, 26 => scene_26, 27 => scene_27, 28 => scene_28,
    29 => scene_29, 30 => scene_30, 31 => scene_31, 32 => scene_32, 33 => scene_33,
    34 => scene_34, 35 => scene_35, 36 => scene_36, 37 => scene_37, 38 => scene_38,
    39 => scene_39, 40 => scene_40, 41 => scene_41, 42 => scene_42, 43 => scene_43,
);

fn apply_scene_slot(s: &mut UiState, idx: usize) {
    if let Some(name) = s.scenes.get(idx).copied() {
        s.guide = Default::default();
        s.host.apply_scene(name);
        if s.host.take_shortcuts_request() {
            shortcuts::toggle(s);
        }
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
            if ws.has_bar_caret() {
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
    // Under a held mouse button the text stays put; the edges of the pane scroll it.
    if s.text_drag.is_some() {
        return;
    }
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

/// Connects each pane's Rune scroll with the pane's `scroll_top_line`, both ways.
///
/// The saved scroll is applied once when a pane is first laid out (a restored session) and
/// once whenever it shows another buffer, by landing the row of that line at the top. Rune
/// places that row from its real layout, mounting it first when it is a virtual row far from
/// the estimated top, so this holds for variable-height rich rows too. In between, the core's
/// value is never pushed, so caret reveals and the user's own scrolling stay in charge.
///
/// A jump into another buffer moves the caret as well. If it is out of the saved view, the
/// caret's reveal wins.
///
/// After that, every time the viewport reports a new offset, the source line of the row at
/// its top goes back to the host. Fixed-height rows map the offset to a row exactly. Rich
/// Markdown and Org rows have measured, varying heights, so their top row is read from the
/// row list's scroll anchor: the first laid-out row that reaches into the viewport.
fn sync_pane_scroll(s: &mut UiState, tx: &mut Tx) {
    let line_h = s.metrics().line_h;
    keep_place_at_new_size(s, line_h, tx);
    let panes: Vec<_> = s
        .host
        .workspace()
        .panes()
        .map(|p| (p.id, p.buffer_id, p.scroll_top_line, p.is_as_left()))
        .collect();
    let active = s.host.workspace().active_pane_id();
    let mut reports = Vec::new();
    for (pane, buffer, saved, as_left) in panes {
        // Not laid out yet: an offset now would be measured against nothing.
        if s.pane_height(pane).is_none() {
            continue;
        }
        let meta = s.pane_meta(pane);
        let restored = s.mark_scroll_restored(pane, buffer);
        if restored != Restored::Already {
            // A report from before the restore describes the default top or the buffer shown
            // before, not the user.
            s.take_scroll(pane);
            let switched = restored == Restored::Switched;
            let jumped = switched && !as_left && pane == active;
            if meta.row_count > 0
                && (saved > 0 || switched)
                && let Some(row) = s.row_of_line(pane, saved)
                && (!jumped || caret_in_view(s, pane, row, line_h))
            {
                // Drops a caret reveal queued this poll, so it can't nudge the view.
                tx.stop_scroll(scroll_key(pane));
                tx.scroll_key_to(row_key(pane, row), 0.0);
                if jumped {
                    // Rich rows are taller than a line, so look again once they are laid out.
                    s.followed.set(None);
                    tx.wake_after(std::time::Duration::from_millis(16));
                }
            }
            continue;
        }
        let Some(offset) = s.take_scroll(pane) else {
            continue;
        };
        if meta.row_count == 0 {
            continue;
        }
        if !meta.fixed_height {
            let epoch = s.host.workspace_epoch();
            tx.read_anchor(
                rows_key(pane),
                move |_: &mut UiState, anchor, tx: &mut Tx| {
                    let Some((key, start)) = anchor else {
                        return;
                    };
                    let Some(row) = row_of_key(pane, &key) else {
                        return;
                    };
                    // `start` is the row's top relative to the viewport's (negative when cut).
                    tx.read_layout(key, move |s: &mut UiState, rect, _: &mut Tx| {
                        if s.host.workspace_epoch() != epoch {
                            return;
                        }
                        let sliver = rect.is_some_and(|r| r[3] + start < TOP_ROW_SLACK);
                        report_top_row(s, pane, row, sliver);
                    });
                },
            );
            continue;
        }
        let row = top_row(offset, line_h, meta.row_count);
        if let Some(line) = s.row_spec(pane, row).map(|r| r.source_line)
            && line != saved
        {
            reports.push((pane, line));
        }
    }
    for (pane, line) in reports {
        s.host.pane_scrolled(pane, line);
    }
}

/// Lands every pane on the same top line again after the text size changed, since scroll
/// offsets are points. A caret that was in view is then followed.
fn keep_place_at_new_size(s: &UiState, line_h: f32, tx: &mut Tx) {
    let old = s.scrolled_line_h.replace(line_h);
    if old <= 0.0 || (old - line_h).abs() < f32::EPSILON {
        return;
    }
    let pane = s.host.workspace().active_pane();
    let top = s.row_of_line(pane.id, pane.scroll_top_line);
    let in_view = top.is_some_and(|top| caret_in_view(s, pane.id, top, old));
    s.restore_scroll_again();
    if in_view {
        s.followed.set(None);
        tx.wake_after(std::time::Duration::from_millis(16));
    }
}

/// True when the caret's row shows in a view of `pane` that starts with row `top`, counting
/// every row as `line_h` high.
fn caret_in_view(s: &UiState, pane: PaneId, top: usize, line_h: f32) -> bool {
    let rows = s.pane_height(pane).unwrap_or_default() / line_h;
    s.pane_meta(pane)
        .active_row
        .is_some_and(|caret| caret >= top && ((caret - top) as f32) < rows)
}

/// Points of a rich row that may still show at the viewport's top edge without it counting
/// as the top row: float error after landing the next row at the top leaves such slivers.
const TOP_ROW_SLACK: f32 = 0.5;

/// Reports the source line of rich `row` (the row list's laid-out top row, or the one after
/// it when only a `sliver` of it shows) when it differs from `pane`'s saved scroll.
fn report_top_row(s: &mut UiState, pane: PaneId, row: usize, sliver: bool) {
    let row = if sliver && row + 1 < s.pane_meta(pane).row_count {
        row + 1
    } else {
        row
    };
    let Some(line) = s.row_spec(pane, row).map(|r| r.source_line) else {
        return;
    };
    let saved = s.host.workspace().pane(pane).map(|p| p.scroll_top_line);
    if saved.is_some_and(|saved| saved != line) {
        s.host.pane_scrolled(pane, line);
    }
}

/// The fixed-height row at the top of a viewport scrolled `offset` points.
fn top_row(offset: f32, line_h: f32, row_count: usize) -> usize {
    if !offset.is_finite() || offset <= 0.0 || line_h <= 0.0 {
        return 0;
    }
    // A hair of slack so float error at an exact row top doesn't fall to the row above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let row = (offset / line_h + 1e-3).floor() as usize;
    row.min(row_count.saturating_sub(1))
}

/// The timers of [`poll`]. A new deadline takes the place of the one before.
const HOST: rune::WakeKey = rune::WakeKey::new(1);
const HINTS: rune::WakeKey = rune::WakeKey::new(2);
const BLINK: rune::WakeKey = rune::WakeKey::new(3);

fn poll(s: &mut UiState, now: f64, tx: &mut Tx) -> bool {
    let switched = s.sync_workspace_epoch();
    for (pane, lines) in s.take_visible() {
        s.host.visible_lines(pane, lines);
    }
    // About the frame the person saw, so before anything changes.
    agent_studio::poll_question(s, tx);
    consent::poll(s, tx);
    let looked = asked::poll(s, tx);
    let mut changed = s.host.poll(now) || switched || looked;
    agent_studio::wake_question(s, tx);
    consent::wake(s, tx);
    changed |= shortcuts::poll(s, tx);
    changed |= pointer::tick(s, now, tx);
    changed |= live::poll(s, now, tx);
    changed |= inspect::poll(s, tx);
    if s.host.agent_studio().is_some_and(|v| {
        v.working()
            && v.thread
                .as_ref()
                .is_some_and(|th| th.pending_approval.is_none())
    }) {
        let phase = (now * 4.) as usize % 3;
        changed |= phase != s.studio_ui.phase;
        s.studio_ui.phase = phase;
        tx.wake_after(std::time::Duration::from_millis(250));
    }
    if let Some(deadline) = s.host.next_plugin_tick() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        tx.wake_after_key(HOST, left);
    }
    changed |= s.sync_workspace_epoch();
    changed |= dock::sync_windows(s, changed);
    if changed {
        for (old, new) in dock::sync_docks(s) {
            // Whoever types in a panel goes on in the version that took it over.
            let focused = tx.focused().and_then(|key| dock::renamed(key, &old, &new));
            if let Some(key) = focused {
                tx.focus_when_shown(key, tx.focus_visible());
            }
        }
    }
    if let Some(plugin) = s.host.take_panel_request() {
        dock::sync_docks(s);
        dock::bring_up(s, &plugin);
        changed = true;
    }
    // A new code or interface font switches Rune's slots live: no restart, one relayout.
    changed |= s.sync_font_families(tx);
    // The focused terminal caret and the following agent's dot blink: repaint on each flip.
    let blinking = s.host.terminal_drawer().is_some_and(|d| d.focused)
        || s.host.agent_follow().is_some_and(|a| a.active);
    if blinking {
        changed |= state::blink_phase(now) != state::blink_phase(s.now.get());
        // Nothing else may move meanwhile, and a window at rest is not polled.
        let left = 0.5 - now.rem_euclid(0.5);
        tx.wake_after_key(BLINK, std::time::Duration::from_secs_f64(left));
    }
    // The which-key sheet waits a beat after a chord starts: repaint once that beat is over.
    if s.host.workspace().keymap().is_pending() {
        let delay = f64::from(s.host.view_prefs().whichkey_delay_ms) / 1000.0;
        // The view that follows this poll starts the wait.
        let since = s.pending_since.get().unwrap_or(now);
        let left = since + delay - now;
        if left > 0.0 {
            tx.wake_after_key(HINTS, std::time::Duration::from_secs_f64(left));
        } else {
            changed |= s.now.get() - since < delay;
        }
    }
    s.now.set(now);
    clipboard::sync(s, tx);
    show_open_dialog(s, tx);
    changed |= reader::poll(s, tx);
    popup::follow_row(s, tx);
    overlay::follow_choice(s, tx);
    follow_caret(s, tx);
    sync_pane_scroll(s, tx);
    follow_canvas_selection(s, tx);
    if s.host.quit_requested() {
        tx.quit();
    }
    changed
}

/// Keeps the Git Workbench's selected row and hunk, and the Config Studio's focused setting,
/// scrolled into view as the keyboard moves them.
fn follow_canvas_selection(s: &UiState, tx: &mut Tx) {
    if let Some(g) = s.host.git_workbench() {
        // Another style may give the rows another height.
        let key = (g.tab, g.selected_index, g.selected_hunk);
        let look = s.host.style().rev;
        let prev = s.followed_git.get();
        let prev = prev.filter(|(.., style)| *style == look);
        let prev = prev.map(|(tab, row, hunk, _)| (tab, row, hunk));
        if prev != Some(key) {
            s.followed_git.set(Some((key.0, key.1, key.2, look)));
            let len = g.list_len();
            if len > 0 && prev.is_none_or(|(tab, row, _)| tab != g.tab || row != g.selected_index) {
                tx.scroll_into_view_in(
                    git_workbench::LIST_SCROLL,
                    git_workbench::row_key(g.tab, g.selected_index.min(len - 1)),
                );
            }
            if prev.is_none_or(|(.., hunk)| hunk != g.selected_hunk)
                && g.diff_hunks.iter().any(|h| h.index == g.selected_hunk)
            {
                tx.scroll_into_view_in(
                    git_workbench::DIFF_SCROLL,
                    git_workbench::hunk_key(g.selected_hunk),
                );
            }
        }
    } else {
        s.followed_git.set(None);
    }
    let focused = s
        .host
        .settings_view()
        .and_then(|v| v.focused_setting_id.clone());
    if *s.followed_setting.borrow() != focused {
        if let Some(id) = &focused {
            tx.scroll_into_view_in(settings::CANVAS_SCROLL, settings::setting_key(id));
        }
        *s.followed_setting.borrow_mut() = focused;
    }
}

fn on_key_capture(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Before anything can hold the key back or take it.
    if live::way_out(s, ev, tx) {
        return true;
    }
    if clipboard::hold_key(s, ev) {
        return true;
    }
    let used = route_key(s, ev, tx);
    clipboard::sync(s, tx);
    used
}

fn route_key(s: &mut UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // On a Mac, Option is also held to type, in the Ask field too.
    if cfg!(target_os = "macos") {
        shortcuts::end_peek(s);
    }
    if let Some(used) = live::on_key(s, ev, tx) {
        return used;
    }
    if s.asked() {
        // A key still held from the document answers nothing.
        if tx.key_repeat() {
            return true;
        }
        // Nor does text that a key composed, whatever letters are in it.
        if let rune::Key::Text(text) = &ev.key
            && text.chars().nth(1).is_some()
        {
            s.host.ime_commit(text);
            return true;
        }
        if scroll_prompt(s, ev, tx) {
            return true;
        }
    }
    let preset = s.host.workspace().keymap().preset();
    let mac = cfg!(target_os = "macos");
    let option = OptionKey::read(ev, tx.key_base()).filter(|_| mac);
    let keys: Vec<_> = match option.and_then(|key| option_key(s, key)) {
        Some(key) => vec![key],
        None if ev.key == rune::Key::Insert => clipboard::insert_key(ev).into_iter().collect(),
        None => key_inputs(ev)
            .into_iter()
            .map(|k| mac_command_as_ctrl(k, preset, mac))
            .collect(),
    };
    if keys.is_empty() {
        return false;
    }
    // A question that has the keyboard gets every key, whatever is open or focused behind it.
    if s.asked() {
        if plugin_has_focus(s, tx) {
            tx.blur();
        }
        for k in keys {
            if let Some(kind) = consent::is_yes(s, k) {
                consent::yes(s, tx, kind, move |s, tx| {
                    s.host.handle_key(k);
                    if s.host.quit_requested() {
                        tx.quit();
                    }
                });
            } else {
                s.host.handle_key(k);
            }
        }
        if s.host.quit_requested() {
            tx.quit();
        }
        return true;
    }
    if clipboard::paste_into_field(s, &keys, tx) {
        return true;
    }
    // Inspect mode comes first: its toggle works everywhere, and while it is on it owns
    // plain keys (it never starts or stays on over a trusted prompt).
    if shortcuts::key(s, keys[0], tx) {
        return true;
    }
    if let Some(used) = inspect::on_keys(s, &keys, tx) {
        return used;
    }
    if s.surface_menu.is_some() {
        if ev.key == rune::Key::Escape {
            s.surface_menu = None;
            tx.blur();
            return true;
        }
        if tx.focus_within("surface-context-menu")
            && s.host.capability_prompt().is_none()
            && s.host.quit_confirm().is_none()
            && s.host.overlay().is_none()
        {
            if ev.key == rune::Key::Tab {
                return false;
            }
            if ev.key == rune::Key::Enter || ev.key == rune::Key::Text(" ".into()) {
                return false;
            }
        }
        s.surface_menu = None;
    }
    if fold_drawer(s, ev, tx) {
        return true;
    }
    if let Some(used) = focus_route(s, ev, &keys, tx) {
        if s.host.quit_requested() {
            tx.quit();
        }
        return used;
    }
    // The full-canvas Agent Studio, Git Workbench, and Config Studio own the keyboard while
    // they are open (an overlay above them, such as the theme picker, still gets keys
    // first): nothing typed there reaches the buffer underneath.
    if s.host.overlay().is_none() && s.host.capability_prompt().is_none() {
        let slider = s.panel_inputs.slider_focused(tx.focused())
            && matches!(
                ev.key,
                rune::Key::Left
                    | rune::Key::Right
                    | rune::Key::Up
                    | rune::Key::Down
                    | rune::Key::Home
                    | rune::Key::End
                    | rune::Key::PageUp
                    | rune::Key::PageDown
            );
        let studio_shortcut = s.host.agent_studio().is_some_and(|v| {
            // On a Mac, Option also moves by words and types characters in a text field.
            let alt = |k: &KeyInput| k.alt && !(mac && agent_key(v, *k).is_none());
            v.field.is_some() || v.model_menu || v.compare.is_some() || keys.iter().any(alt)
        });
        if (tx.text_focused() || slider) && !studio_shortcut && s.host.quit_confirm().is_none() {
            return false;
        }
        if s.host.agent_studio().is_some() {
            for k in keys {
                if (k.ctrl || k.super_key)
                    && matches!(k.key, zeile_core::LogicalKey::Char('v' | 'V'))
                {
                    let target = |v: &AgentStudioView| {
                        (
                            v.field.clone(),
                            v.thread.as_ref().map(|t| t.id.clone()),
                            v.draft_path.clone(),
                        )
                    };
                    let original = s.host.agent_studio().map(target);
                    tx.read_clipboard(move |s: &mut UiState, content, _| {
                        if let Some(v) = s.host.agent_studio()
                            && Some(target(v)) == original
                            && let Some(cmd) = if v.field.is_none() && !v.model_menu {
                                agent_studio::pasted(content)
                                    .map(UiCommand::Agent)
                                    .or_else(|| agent_text(v, content.text()))
                            } else {
                                agent_text(v, content.text())
                            }
                        {
                            s.host.command(cmd);
                        }
                    });
                    continue;
                }
                let routed = s.host.agent_studio().and_then(|v| agent_key(v, k));
                match routed {
                    Some(
                        cmd @ UiCommand::Agent(
                            AgentStudioCmd::ComposerEdit(_) | AgentStudioCmd::NewThread,
                        ),
                    ) => {
                        s.host.command(cmd);
                        tx.focus("agent-composer-text", true);
                    }
                    Some(UiCommand::Agent(AgentStudioCmd::Approve)) => agent_studio::approve(s, tx),
                    Some(cmd) => s.host.command(cmd),
                    // Unclaimed Ctrl or Super chords reach the editor, which runs only its
                    // global commands (the palette, pickers, quit) while the studio is open.
                    None if k.ctrl || k.super_key => {
                        s.host.handle_key(k);
                    }
                    None => {}
                }
            }
            if s.host.quit_requested() {
                tx.quit();
            }
            return true;
        }
        if s.host.git_workbench().is_some() {
            // A held key and a letter that belongs to composed text answer no question.
            let composed =
                matches!(&ev.key, rune::Key::Text(text) if text.chars().nth(1).is_some());
            let meant = !composed && !tx.key_repeat();
            for k in keys {
                let routed = s.host.git_workbench().and_then(|g| git_key(g, k));
                match routed {
                    Some(cmd) => git_workbench::run(s, tx, cmd, meant),
                    // Unclaimed chords with Ctrl or Super (the palette, quit) still reach
                    // the editor; plain keys stop here.
                    None if k.ctrl || k.super_key => {
                        s.host.handle_key(k);
                    }
                    None => {}
                }
            }
            if s.host.quit_requested() {
                tx.quit();
            }
            return true;
        }
        if s.host.settings_view().is_some() {
            for k in keys {
                let routed = s.host.settings_view().and_then(|v| settings_key(v, k));
                match routed {
                    Some(cmd) => s.host.command(cmd),
                    None if k.ctrl || k.super_key => {
                        s.host.handle_key(k);
                    }
                    None => {}
                }
            }
            if s.host.quit_requested() {
                tx.quit();
            }
            return true;
        }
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
        } else if clipboard::editor_shortcut(s, k, tx) {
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

/// Page Up and Page Down read on in a long question. One that opened on its own
/// leaves the keyboard to the editor.
fn scroll_prompt(s: &UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let ask = s.host.capability_prompt().and_then(|p| p.ask.as_ref());
    if ask.is_some_and(CapabilityAsk::is_uninvited) || ev.mods != rune::Mods::default() {
        return false;
    }
    let by = match ev.key {
        rune::Key::PageUp => -1,
        rune::Key::PageDown => 1,
        _ => return false,
    };
    let quit = s.host.capability_prompt().is_none();
    let place = [overlay::PROMPT_LINES, overlay::QUIT_LINES][usize::from(quit)];
    tx.scroll_page(place, by);
    true
}

/// What a key with Option means on a Mac: a character or an `Alt` shortcut, depending on what
/// has the keyboard. `None` when it is neither.
fn option_key(s: &UiState, key: OptionKey) -> Option<KeyInput> {
    let host = &s.host;
    let covered = host.overlay().is_some() || s.trusted_prompt();
    // Whether text goes in, and whether the shortcut does something there.
    let (typing, claimed): (bool, &dyn Fn(KeyInput) -> bool) = if s.guide.open || covered {
        (true, &|k| !s.guide.open && host.binds_key(k))
    } else if let Some(v) = host.agent_studio() {
        (v.compare.is_none(), &|k| agent_key(v, k).is_some())
    } else if let Some(g) = host.git_workbench() {
        (git_text(g, "x").is_some(), &|k| git_key(g, k).is_some())
    } else if host.settings_view().is_some()
        || host
            .terminal_drawer()
            .is_some_and(|d| d.visible && d.focused)
    {
        (true, &|_| false)
    } else {
        let ws = host.workspace();
        let typing = matches!(ws.mode(), Mode::Insert | Mode::CommandLine)
            || ws.resting_mode() == Mode::Insert
            || ws.keymap().is_pending();
        (typing, &|k| host.binds_key(k))
    };
    key.resolve(typing, key.shortcut.is_some_and(claimed))
}

/// The keyboard route between the editor and the sidebar (see `docs/accessibility.md`).
///
/// F6 moves focus forward through editor → plugin controls → resize grip → editor, and
/// Shift+F6 moves backward. Escape on a sidebar control returns to the editor. F6 is
/// unbound in every keymap preset, so modal keymaps keep all their keys.
///
/// While focus is on a sidebar control, plain keys stay with Rune (Tab, Enter, Space, and
/// arrows drive the control) and never reach the buffer. While a trusted prompt or an
/// overlay is open, focus leaves the sidebar and every key goes to the prompt, so a plugin
/// control behind it can never be activated from the keyboard.
fn focus_route(
    s: &mut UiState,
    ev: &KeyEvent,
    keys: &[zeile_core::KeyInput],
    tx: &mut Tx,
) -> Option<bool> {
    let zones = s.focus_zones.borrow();
    let current = zones.iter().rposition(|zone| tx.focus_within(zone));
    let in_plugin = current.is_some() || plugin_focus(tx);
    let blocked = s.trusted_prompt() || s.host.overlay().is_some();
    if blocked {
        drop(zones);
        if !in_plugin {
            return None;
        }
        tx.blur();
        for &k in keys {
            s.host.handle_key(k);
        }
        return Some(true);
    }
    let native = s.full_canvas();
    let m = ev.mods;
    if !native
        && ev.key == rune::Key::Function(10)
        && m.shift
        && !m.ctrl
        && !m.alt
        && !m.cmd
        && !m.logo
        && s.host.start_page().is_none()
        && !zones.iter().any(|k| k == "canvas")
    {
        drop(zones);
        return surface::keyboard_menu(s, tx).then_some(true);
    }
    if !native
        && ev.key == rune::Key::Function(6)
        && !m.ctrl
        && !m.alt
        && !m.cmd
        && !m.logo
        && !zones.is_empty()
    {
        if tx.focus_within("sidebar-scroll") {
            s.dock.remember_control(tx.focused());
        }
        let n = zones.len() + 1;
        let pos = current.map_or(0, |i| i + 1);
        let next = if m.shift {
            (pos + n - 1) % n
        } else {
            (pos + 1) % n
        };
        if next == 0 {
            tx.blur()
        } else {
            let target = &zones[next - 1];
            let remembered = (target == "sidebar-scroll")
                .then(|| s.dock.last_control())
                .flatten()
                .filter(|key| sidebar_has_control(s, key));
            tx.focus(remembered.unwrap_or(target), true);
        }
        return Some(true);
    }
    drop(zones);
    if !in_plugin || tx.text_focused() {
        return None;
    }
    if ev.key == rune::Key::Escape && m == rune::Mods::default() {
        if tx.focus_within("sidebar-scroll") {
            s.dock.remember_control(tx.focused());
        }
        tx.blur();
        return Some(true);
    }
    // Ctrl and Super chords still run the editor's global commands (the palette, quit), as
    // they do over the full canvases; plain keys belong to the focused control.
    let mut used = false;
    for &k in keys {
        if k.ctrl || k.super_key {
            used |= s.host.handle_key(k);
        }
    }
    Some(used)
}

/// A panel that lies over the code folds when someone goes back to the code: with Escape, or
/// by typing into it. Returns whether that used up the key.
fn fold_drawer(s: &UiState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let covered = s.full_canvas() || s.trusted_prompt() || s.host.overlay().is_some();
    if !dock::drawer_open(s) || covered {
        return false;
    }
    let m = ev.mods;
    let inside = plugin_focus(tx);
    if ev.key == rune::Key::Escape && m == rune::Mods::default() && !tx.text_focused() {
        if inside {
            tx.blur();
        }
        return dock::fold(s);
    }
    let types = !matches!(ev.key, rune::Key::Function(_)) && !(m.ctrl || m.cmd || m.logo);
    if types && !inside && !tx.text_focused() {
        dock::fold(s);
    }
    false
}

/// Whether `key` still names a control in a sidebar panel (`plugin:node` or a part of one).
fn sidebar_has_control(s: &UiState, key: &str) -> bool {
    s.host.sidebar().iter().any(|p| {
        key.strip_prefix(p.plugin.as_str())
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|rest| {
                p.document.nodes.iter().any(|n| {
                    rest == n.id
                        || rest
                            .strip_prefix(n.id.as_str())
                            .is_some_and(|tail| tail.starts_with(':'))
                })
            })
    })
}

/// Whether a control has the keyboard that a plugin drew, or that stands between them.
fn plugin_has_focus(s: &UiState, tx: &Tx) -> bool {
    plugin_focus(tx) || s.focus_zones.borrow().iter().any(|z| tx.focus_within(z))
}

fn plugin_focus(tx: &Tx) -> bool {
    tx.focus_within("sidebar")
        || tx.focus_within("canvas")
        || tx.focused().is_some_and(|k| {
            k.starts_with("surface-")
                || k.starts_with("restore-")
                || k.starts_with('@')
                || k.starts_with("dock-")
        })
}

fn on_ime(s: &mut UiState, ev: &Ime, tx: &mut Tx) -> bool {
    if clipboard::hold_ime(s, ev) {
        return true;
    }
    if let Some(used) = live::on_ime(s, ev, tx) {
        return used;
    }
    // A question that has the keyboard takes no text, and nothing behind it may.
    if s.asked() {
        if s.host.quit_confirm().is_none()
            && let Ime::Commit(text) = ev
        {
            s.host.ime_commit(text);
        }
        return matches!(ev, Ime::Commit(_) | Ime::Preedit(..));
    }
    // Compositions on a sidebar button or grip must not edit a document
    // left in Insert mode. A focused text field handles its own input.
    if plugin_has_focus(s, tx) && s.host.overlay().is_none() {
        return !tx.text_focused();
    }
    if s.guide.open {
        if let Ime::Commit(text) = ev
            && s.guide.query.len() + text.len() <= 100
        {
            s.guide.query.push_str(text);
        }
        return true;
    }
    // Text typed while inspecting goes nowhere but into the field of the style card.
    if s.inspect.active() && (tx.text_focused() || matches!(ev, Ime::Commit(_))) {
        return !tx.text_focused();
    }
    // The full canvases own text input too: committed text goes to their open field and
    // never into the buffer underneath; preedit stays with the input method.
    if s.host.overlay().is_none() && s.host.capability_prompt().is_none() {
        let routed = if let Some(v) = s.host.agent_studio() {
            if tx.text_focused() && v.field.is_none() && !v.model_menu {
                return false;
            }
            Some(match ev {
                Ime::Commit(text) => agent_text(v, text),
                _ => None,
            })
        } else if let Some(g) = s.host.git_workbench() {
            Some(match ev {
                Ime::Commit(text) => git_text(g, text),
                _ => None,
            })
        } else {
            s.host.settings_view().map(|v| match ev {
                Ime::Commit(text) => settings_text(v, text),
                _ => None,
            })
        };
        if let Some(cmd) = routed {
            if let Some(cmd) = cmd {
                if matches!(cmd, UiCommand::Agent(AgentStudioCmd::ComposerEdit(_))) {
                    tx.focus("agent-composer-text", true);
                }
                s.host.command(cmd);
            }
            return matches!(ev, Ime::Preedit(..) | Ime::Commit(_) | Ime::Disabled);
        }
    }
    match ev {
        Ime::Preedit(text, cursor, _) => {
            s.host.ime_preedit(text, *cursor);
            true
        }
        Ime::Commit(text) => {
            dock::fold(s);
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

/// Shows the system dialog the host asked for.
fn show_open_dialog(s: &mut UiState, tx: &mut Tx) {
    let Some((dialog, directory)) = s.host.take_open_dialog() else {
        return;
    };
    let options = rune::FileDialogOptions {
        directory: Some(directory),
        // Only a Mac's dialog can offer both at once.
        allow_directories: true,
        ..Default::default()
    };
    match dialog {
        OpenDialog::Files => tx.open_files(options, |s: &mut UiState, picked, _| match picked {
            Ok(Some(paths)) => s.host.open_files(&paths),
            Ok(None) => {}
            Err(e) => s.host.open_dialog_failed(&e.to_string()),
        }),
        OpenDialog::Folder => tx.open_folder(options, |s: &mut UiState, picked, _| match picked {
            Ok(Some(path)) => s.host.open_files(&[path]),
            Ok(None) => {}
            Err(e) => s.host.open_dialog_failed(&e.to_string()),
        }),
    }
}

/// The app is exiting (Rune may skip destructors): flush the session, stop services.
fn on_quit(s: &mut UiState, _tx: &mut Tx) {
    s.host.shutdown();
}

/// `family` with the `'static` lifetime `AppSpec::families` wants. The two launch defaults
/// are static already; anything else lives for the whole process like the app itself.
fn static_family(family: &str) -> &'static str {
    match family {
        host::BUNDLED_UI_FAMILY => host::BUNDLED_UI_FAMILY,
        host::FALLBACK_MONO_FAMILY => host::FALLBACK_MONO_FAMILY,
        other => Box::leak(other.to_owned().into_boxed_str()),
    }
}

/// A named scene hook as Rune's `AppSpec` stores it.
type Scene = (&'static str, fn(&mut UiState));

// AppKit owns the title bar. The toolbar can move or disappear, so a fixed
// leading spacer cannot protect every screen or detached plugin window.
const WINDOW_CHROME: rune::Chrome = rune::Chrome {
    full_size_content: false,
    ..rune::Chrome::DEFAULT
};

#[test]
fn mac_window_controls_stay_out_of_editor_content() {
    assert!(WINDOW_CHROME.traffic_light_rects().is_none());
}

/// The configured Rune app for `host`.
#[must_use]
pub fn build_app(mut host: Box<dyn EditorHost>, launch: LaunchSpec) -> App<UiState> {
    // Matches packaging/zeile.desktop, so desktops find the icon and window rules apply.
    rune::set_app_id("zeile");
    host.use_system_clipboard();
    let mut names = launch.scenes;
    names.truncate(SCENE_SLOTS.len());
    let scenes: Vec<Scene> = names
        .iter()
        .zip(SCENE_SLOTS)
        .map(|(name, slot)| (*name, *slot))
        .collect();
    // `AppSpec::scenes` wants a `'static` slice; the app lives for the whole process.
    let scenes: &'static [Scene] = Box::leak(scenes.into_boxed_slice());
    // The first frame (and a headless `--snap`) already draws in the configured fonts.
    let (sans, mono) = host.view_prefs().font_families();
    let spec = AppSpec {
        scenes,
        setup: Some(setup),
        poll: Some(poll),
        families: (static_family(&sans), static_family(&mono)),
        ..AppSpec::new(launch.title, launch.size, fallback_init, inspect::view)
    };
    let mut state = UiState::new(host);
    state.scenes = names;
    *state.applied_families.get_mut() = (sans, mono);
    let mut app = App::new(spec)
        .chrome(WINDOW_CHROME)
        .init(move || state)
        .on_key_capture(on_key_capture)
        .on_modifiers(shortcuts::modifiers)
        .on_ime(on_ime)
        .on_close_request(on_close_request)
        .on_open_files(|s, paths, _| s.host.open_files(paths))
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
