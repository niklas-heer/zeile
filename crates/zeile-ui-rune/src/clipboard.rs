//! The system clipboard behind the editor's yank and paste, and behind the fields Zeile draws
//! itself (the pickers, the `:` line, the terminal prompt, Settings, Git).
//!
//! Reading the clipboard takes a moment on Linux, where another app hands the text over. Keys
//! pressed in that moment wait, so `p` followed by `u` still undoes the paste.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use rune::{Ime, Key, KeyEvent, Mods, Tx};
use zeile_core::{CommandId, KeyInput, Mode};

use crate::git_workbench::git_text;
use crate::host::{PasteRequest, UiCommand};
use crate::settings::settings_text;
use crate::state::UiState;

/// How long keys wait for the clipboard before they run anyway.
const PATIENCE: Duration = Duration::from_secs(2);

enum Input {
    Key(KeyEvent),
    Ime(Ime),
}

#[derive(Default)]
pub(crate) struct Clipboard {
    /// The paste in progress, and when it asked for the clipboard.
    asked: Option<(u64, Instant)>,
    /// Pastes so far. An answer that took too long may come after the next paste began.
    pastes: u64,
    waiting: VecDeque<Input>,
    /// Texts copied so far, and whether the last one has yet to arrive.
    copies: u64,
    copying: bool,
}

impl Clipboard {
    fn busy(&self) -> bool {
        self.asked.is_some_and(|(_, at)| at.elapsed() < PATIENCE)
    }
}

/// Keeps `ev` for later when a paste is still waiting for its text.
pub(crate) fn hold_key(s: &mut UiState, ev: &KeyEvent) -> bool {
    let busy = s.clipboard.busy();
    if busy {
        s.clipboard.waiting.push_back(Input::Key(ev.clone()));
    }
    busy
}

/// [`hold_key`] for text from the input method.
pub(crate) fn hold_ime(s: &mut UiState, ev: &Ime) -> bool {
    let busy = s.clipboard.busy();
    if busy {
        s.clipboard.waiting.push_back(Input::Ime(ev.clone()));
    }
    busy
}

/// Runs the keys that waited, until one of them pastes again.
fn release(s: &mut UiState, tx: &mut Tx) {
    while !s.clipboard.busy()
        && let Some(input) = s.clipboard.waiting.pop_front()
    {
        match input {
            Input::Key(ev) => {
                crate::on_key_capture(s, &ev, tx);
            }
            Input::Ime(ev) => {
                crate::on_ime(s, &ev, tx);
            }
        }
    }
}

/// Copies what the editor yanked, and starts the paste it asked for. Runs after every key and
/// on every poll, which covers commands from the palette, menus, and plugins.
pub(crate) fn sync(s: &mut UiState, tx: &mut Tx) {
    if s.clipboard.asked.is_some() && !s.clipboard.busy() {
        s.clipboard.asked = None;
        release(s, tx);
    }
    if let Some(text) = s.host.take_clipboard_copy() {
        s.clipboard.copies += 1;
        s.clipboard.copying = true;
        let copy = s.clipboard.copies;
        tx.copy_then(text, move |s: &mut UiState, _, _| {
            if s.clipboard.copies == copy {
                s.clipboard.copying = false;
            }
        });
    }
    if let Some(request) = s.host.take_paste_request() {
        paste(s, tx, Some(request));
    }
}

/// Does what the host asked for with `request`, or pastes the way the desktop's shortcut does.
fn paste(s: &mut UiState, tx: &mut Tx, request: Option<PasteRequest>) {
    // The clipboard is about to hold the register, which has the text already.
    if s.clipboard.copying {
        s.clipboard.pastes += 1;
        s.host.paste(request, None);
        return;
    }
    let this = s.clipboard.pastes + 1;
    read(s, tx, move |s, text, _| {
        let latest = s.clipboard.pastes == this;
        let request = request.map(|r| if latest { r } else { r.overtaken() });
        s.host.paste(request, text);
    });
}

fn read(
    s: &mut UiState,
    tx: &mut Tx,
    done: impl FnOnce(&mut UiState, Option<&str>, &mut Tx) + 'static,
) {
    s.clipboard.pastes += 1;
    let this = s.clipboard.pastes;
    s.clipboard.asked = Some((this, Instant::now()));
    tx.wake_after(PATIENCE);
    tx.read_clipboard(move |s: &mut UiState, content, tx| {
        // Keys go on waiting when they wait for a later one.
        if s.clipboard.asked.is_some_and(|(asked, _)| asked == this) {
            s.clipboard.asked = None;
        }
        done(s, Some(content.text()).filter(|t| !t.is_empty()), tx);
        crate::follow_caret(s, tx);
        release(s, tx);
    });
}

/// Shift+Insert and Ctrl+Insert, the older shortcuts Linux desktops also send for
/// their own copy and paste keys.
pub(crate) fn insert_key(ev: &KeyEvent) -> Option<KeyInput> {
    let letter = match ev.mods {
        Mods {
            shift: true,
            ctrl: false,
            alt: false,
            ..
        } => 'v',
        Mods {
            shift: false,
            ctrl: true,
            alt: false,
            ..
        } => 'c',
        _ => return None,
    };
    (ev.key == Key::Insert).then(|| KeyInput {
        super_key: true,
        ..KeyInput::char(letter)
    })
}

/// A field Zeile draws itself. Rune's own text inputs handle the clipboard without help.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Guide,
    Git,
    Settings,
    Host,
}

fn field(s: &UiState, tx: &Tx) -> Option<Field> {
    let host = &s.host;
    if tx.text_focused() || s.trusted_prompt() {
        return None;
    }
    if s.guide.open {
        return Some(Field::Guide);
    }
    if host.overlay().is_none() {
        if host.agent_studio().is_some() {
            return None;
        }
        if let Some(g) = host.git_workbench() {
            return git_text(g, "x").map(|_| Field::Git);
        }
        if let Some(v) = host.settings_view() {
            return settings_text(v, "x").map(|_| Field::Settings);
        }
    }
    host.field_takes_text().then_some(Field::Host)
}

/// Pastes into the field that has the keyboard. False when `keys` is no paste, or no such
/// field is open.
pub(crate) fn paste_into_field(s: &mut UiState, keys: &[KeyInput], tx: &mut Tx) -> bool {
    let &[key] = keys else { return false };
    if key.clipboard_letter() != Some('v') {
        return false;
    }
    let Some(target) = field(s, tx) else {
        return false;
    };
    read(s, tx, move |s, text, tx| {
        // The field may have closed while the clipboard was on its way.
        if let Some(text) = text
            && field(s, tx) == Some(target)
        {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let text = if target == Field::Git {
                text
            } else {
                let lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
                lines.join(" ")
            };
            crate::on_ime(s, &Ime::Commit(text), tx);
        }
    });
    true
}

/// `Cmd+C`, `Cmd+X`, and `Cmd+V` in the editor, in every keymap home that leaves them free.
pub(crate) fn editor_shortcut(s: &mut UiState, key: KeyInput, tx: &mut Tx) -> bool {
    let Some(letter) = key.clipboard_letter() else {
        return false;
    };
    let ws = s.host.workspace();
    if ws.keymap().is_pending()
        || ws.mode() == Mode::CommandLine
        || s.host.binds_key(key)
        || s.host.overlay().is_some()
        || s.host.start_page().is_some()
        || s.focus_zones.borrow().iter().any(|zone| zone == "canvas")
        || s.trusted_prompt()
    {
        return false;
    }
    match letter {
        'c' => s.host.command(UiCommand::RunCommand(CommandId::Yank)),
        'x' => s
            .host
            .command(UiCommand::RunCommand(CommandId::DeleteSelection)),
        _ => paste(s, tx, None),
    }
    true
}
