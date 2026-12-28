//! What the person agrees to with a second click.
//!
//! A row that a plugin draws may say anything. So the first click on one never runs it, whoever
//! chose the row before. It makes Zeile say what the row does, and only another click on the
//! same thing, once that could be read, runs it. It could be read when it was in the window and
//! on top all the time, which [`poll`] looks at from frame to frame. The palette, the context
//! menu and the notices share this.

use std::cell::Cell;
use std::time::{Duration, Instant};

use rune::Tx;
use zeile_core::BufferId;
use zeile_protocol::Action;

use crate::host::{UiCommand, UiOverlay};
use crate::sight::{self, Seen, Spot};
use crate::state::UiState;

/// How long a name has to stand there before a click counts. The second half of a double
/// click comes sooner.
const READ: Duration = Duration::from_millis(500);

pub(crate) const PALETTE: &str = "command_palette";
pub(crate) const MENU: &str = "context_menu";
pub(crate) const NOTICES: &str = "toasts";

/// What a click on a row would do, with everything it depends on. Two rows with the same words
/// are still two deeds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Deed {
    pub surface: &'static str,
    act: Act,
    /// What Zeile calls it.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Act {
    /// A row of the palette. Many commands work on the text in `front`.
    Row { runs: String, front: BufferId },
    /// An entry of the context menu.
    Entry {
        plugin: String,
        action: Action,
        front: BufferId,
    },
    /// The button of the notice `id`. The notice knows which text it is about.
    Notice { id: u64, runs: String },
}

/// The deed the person clicked on once.
#[derive(Debug)]
pub(crate) struct Asked {
    deed: Deed,
    /// When the name began to stand there without a break. `None` until a frame shows it.
    since: Cell<Option<Instant>>,
    /// Whether the last frame showed the name. True until there is one.
    shown: Cell<bool>,
    /// Where it showed it, when that is inside the window.
    spot: Cell<Option<Spot>>,
    /// The row of another click, which counts if the name is in sight.
    again: Option<usize>,
}

/// What a click on row `index` of `surface` would do now, or `None` when that is nothing.
pub(crate) fn deed(s: &UiState, surface: &'static str, index: usize) -> Option<Deed> {
    let front = s.host.workspace().active_buffer_id();
    let (act, name) = match surface {
        PALETTE => {
            let Some(UiOverlay::Picker(p)) = s.host.overlay() else {
                return None;
            };
            let name = p.rows.get(index)?.label.clone();
            let runs = s.host.row_action(index);
            (Act::Row { runs, front }, name)
        }
        MENU => {
            let (plugin, action) = crate::surface::menu_action(s, index)?;
            let act = Act::Entry {
                plugin,
                action,
                front,
            };
            (act, crate::surface::menu_name(s, index)?)
        }
        _ => {
            let runs = s.host.toasts().get(index)?.action_cmd.clone();
            let id = s.host.toast_button(index).id;
            let name = crate::toast::full_name(s, index)?;
            (Act::Notice { id, runs }, name)
        }
    };
    Some(Deed { surface, act, name })
}

/// A click on row `index` of `surface`, or on its name.
pub(crate) fn click(s: &mut UiState, surface: &'static str, index: usize) {
    let Some(deed) = deed(s, surface, index) else {
        return;
    };
    if let Some(asked) = s.asked.as_mut().filter(|asked| asked.deed == deed)
        && asked.shown.get()
        && asked.since.get().is_some_and(|at| at.elapsed() >= READ)
    {
        asked.again = Some(index);
        return;
    }
    // Clicks in quick succession are one that takes long, so each of them starts again.
    s.asked = Some(Asked {
        deed,
        since: Cell::new(None),
        shown: Cell::new(true),
        spot: Cell::new(None),
        again: None,
    });
}

fn run(s: &mut UiState, deed: &Deed, index: usize) {
    match deed.act {
        Act::Row { .. } => s.host.command(UiCommand::OverlayPick(index)),
        Act::Entry { .. } => crate::surface::pick_menu(s, index),
        Act::Notice { id, .. } => s.host.command(UiCommand::ToastAction(id)),
    }
}

/// Whether the person clicked once on what `deed` does.
pub(crate) fn is_asked(s: &UiState, deed: &Deed) -> bool {
    s.asked.as_ref().is_some_and(|asked| asked.deed == *deed)
}

/// The view starts. A name counts as shown when it says so with [`shown`].
pub(crate) fn begin_frame(s: &UiState) {
    s.palette_drawn.set(false);
    s.menu_drawn.set(false);
    if let Some(asked) = &s.asked {
        asked.shown.set(false);
    }
}

/// This frame shows the name of `deed`, at `spot` if that is inside the window.
pub(crate) fn shown(s: &UiState, deed: &Deed, spot: Option<Spot>) {
    if let Some(asked) = s.asked.as_ref().filter(|asked| asked.deed == *deed) {
        asked.shown.set(true);
        asked.spot.set(spot);
        if asked.since.get().is_none() {
            asked.since.set(Some(Instant::now()));
        }
    }
}

/// Looks whether the name was in sight in the last frame. If it was not, it has to be read
/// again. If it was, another click on the row counts. Returns whether there was one.
pub(crate) fn poll(s: &mut UiState, tx: &mut Tx) -> bool {
    let Some(asked) = &mut s.asked else {
        return false;
    };
    if !asked.shown.get() {
        s.asked = None;
        return false;
    }
    if asked.since.get().is_none() {
        // The frame that shows it comes after this.
        return false;
    }
    let again = asked.again.take();
    let Some(spot) = asked.spot.get() else {
        asked.since.set(Some(Instant::now()));
        return again.is_some();
    };
    let of = asked.deed.clone();
    sight::look(tx, &[spot], move |s, seen, tx| {
        let same = s.asked.as_ref().filter(|asked| asked.deed == of);
        if let Some(asked) = same.filter(|_| seen != Seen::Clear) {
            asked.since.set(Some(Instant::now()));
        } else if same.is_some()
            && let Some(index) = again
            && deed(s, of.surface, index).is_some_and(|now| now == of)
        {
            s.asked = None;
            return run(s, &of, index);
        }
        // Nothing the window shows is different.
        tx.live_only();
    });
    again.is_some()
}
