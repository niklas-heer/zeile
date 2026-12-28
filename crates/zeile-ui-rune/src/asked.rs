//! What the person agrees to with a second click.
//!
//! A row that a plugin draws may say anything. So the first click on one never runs it, whoever
//! chose the row before. It makes Zeile say what the row does, and only another click on the
//! same thing, once that could be read, runs it. The palette, the context menu and the notices
//! share this.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::host::{UiCommand, UiOverlay};
use crate::state::UiState;

/// How long a name has to stand there before a click counts. The second half of a double
/// click comes sooner.
const READ: Duration = Duration::from_millis(500);

pub(crate) const PALETTE: &str = "command_palette";
pub(crate) const MENU: &str = "context_menu";
pub(crate) const NOTICES: &str = "toasts";

/// What a click on a row would do.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Deed {
    pub surface: &'static str,
    row: u64,
    /// What Zeile calls it.
    pub name: String,
}

/// The deed the person clicked on once.
#[derive(Debug)]
pub(crate) struct Asked {
    deed: Deed,
    /// When the name began to stand there without a break. `None` until a frame shows it.
    since: Cell<Option<Instant>>,
    /// Whether the last frame showed the name. True until there is one.
    shown: Cell<bool>,
}

/// What a click on row `index` of `surface` would do now, or `None` when that is nothing.
pub(crate) fn deed(s: &UiState, surface: &'static str, index: usize) -> Option<Deed> {
    let (row, name) = match surface {
        PALETTE => match s.host.overlay()? {
            UiOverlay::Picker(p) => (index as u64, p.rows.get(index)?.label.clone()),
            _ => return None,
        },
        MENU => (index as u64, crate::surface::menu_name(s, index)?),
        _ => {
            let id = s.host.toast_button(index).id;
            (id, crate::toast::action_name(s, index)?)
        }
    };
    Some(Deed { surface, row, name })
}

/// A click on row `index` of `surface`, or on its name.
pub(crate) fn click(s: &mut UiState, surface: &'static str, index: usize) {
    let Some(deed) = deed(s, surface, index) else {
        return;
    };
    let sure = s.asked.as_ref().is_some_and(|asked| {
        let read = asked.since.get().is_some_and(|at| at.elapsed() >= READ);
        asked.deed == deed && asked.shown.get() && read
    });
    if sure {
        s.asked = None;
        run(s, &deed, index);
    } else {
        // Clicks in quick succession are one that takes long, so each of them starts again.
        s.asked = Some(Asked {
            deed,
            since: Cell::new(None),
            shown: Cell::new(true),
        });
    }
}

fn run(s: &mut UiState, deed: &Deed, index: usize) {
    match deed.surface {
        PALETTE => s.host.command(UiCommand::OverlayPick(index)),
        MENU => crate::surface::pick_menu(s, index),
        _ => s.host.command(UiCommand::ToastAction(deed.row)),
    }
}

/// Whether the person clicked once on what `deed` does.
pub(crate) fn is_asked(s: &UiState, deed: &Deed) -> bool {
    s.asked.as_ref().is_some_and(|asked| asked.deed == *deed)
}

/// The view starts. A name counts as shown when it says so with [`shown`].
pub(crate) fn begin_frame(s: &UiState) {
    if let Some(asked) = &s.asked {
        asked.shown.set(false);
    }
}

/// This frame shows the name of `deed`.
pub(crate) fn shown(s: &UiState, deed: &Deed) {
    if let Some(asked) = s.asked.as_ref().filter(|asked| asked.deed == *deed) {
        asked.shown.set(true);
        if asked.since.get().is_none() {
            asked.since.set(Some(Instant::now()));
        }
    }
}

/// Forgets a click whose name went away in between.
pub(crate) fn poll(s: &mut UiState) {
    if s.asked.as_ref().is_some_and(|asked| !asked.shown.get()) {
        s.asked = None;
    }
}
