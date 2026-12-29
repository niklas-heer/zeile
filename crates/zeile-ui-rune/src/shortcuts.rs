//! A searchable guide and a non-modal hint while Alt is held (Option on a Mac).
use crate::{option_key, state::UiState, style::Wear};
use rune::{El, ScrollSpec, Tx, col, el, row, text, tok::TextStyle};
use std::time::{Duration, Instant};
use zeile_core::{KeyInput, LogicalKey, Mode};
use zeile_protocol::{Part, PartState};

#[derive(Default)]
pub(crate) struct Guide {
    pub open: bool,
    pub query: String,
    index: usize,
    count: std::cell::Cell<usize>,
    deadline: Option<Instant>,
    peek: bool,
}
fn blocked(s: &UiState) -> bool {
    s.trusted_prompt() || s.inspect.active()
}
pub fn toggle(s: &mut UiState) {
    if !blocked(s) {
        s.guide = Guide {
            open: !s.guide.open,
            ..Default::default()
        };
    }
}
pub fn modifiers(s: &mut UiState, m: rune::Mods, tx: &mut Tx) {
    let g = &mut s.guide;
    g.peek = false;
    g.deadline = None;
    if m.alt && !m.ctrl && !m.logo && !m.shift && !g.open {
        let delay = Duration::from_millis(450);
        g.deadline = Some(Instant::now() + delay);
        tx.wake_after(delay);
    }
}
/// A key pressed while the modifier is held: it is no longer held for a look.
pub fn end_peek(s: &mut UiState) {
    s.guide.deadline = None;
    s.guide.peek = false;
}
pub fn poll(s: &mut UiState, tx: &mut Tx) -> bool {
    let show = s.host.take_shortcuts_request();
    if blocked(s) {
        let old = std::mem::take(&mut s.guide);
        return old.open || old.peek;
    }
    if show {
        s.guide = Guide {
            open: true,
            ..Default::default()
        };
        return true;
    }
    if let Some(deadline) = s.guide.deadline {
        if let Some(left) = deadline.checked_duration_since(Instant::now()) {
            tx.wake_after(left);
        } else {
            s.guide.deadline = None;
            s.guide.peek = true;
            return true;
        }
    }
    false
}
pub fn key(s: &mut UiState, k: KeyInput, tx: &mut Tx) -> bool {
    if blocked(s) {
        s.guide = Guide::default();
        return false;
    }
    if k.key == LogicalKey::F(1) && k.shift && !k.ctrl && !k.alt && !k.super_key {
        toggle(s);
        return true;
    }
    end_peek(s);
    let g = &mut s.guide;
    if !g.open {
        return false;
    }
    match k.key {
        LogicalKey::Escape => g.open = false,
        LogicalKey::Backspace => {
            tx.scroll_into_view_in("guide-list", "guide-item-0");
            g.query.pop();
            g.index = 0;
        }
        LogicalKey::PageDown | LogicalKey::Down | LogicalKey::PageUp | LogicalKey::Up => {
            let down = matches!(k.key, LogicalKey::PageDown | LogicalKey::Down);
            let step = if matches!(k.key, LogicalKey::PageDown | LogicalKey::PageUp) {
                8
            } else {
                1
            };
            g.index = if down {
                (g.index + step).min(g.count.get().saturating_sub(1))
            } else {
                g.index.saturating_sub(step)
            };
            tx.scroll_into_view_in("guide-list", format!("guide-item-{}", g.index));
        }
        _ => {
            if let Some(c) = k.printable_char()
                && g.query.len() < 100
            {
                tx.scroll_into_view_in("guide-list", "guide-item-0");
                g.query.push(c);
                g.index = 0;
            }
        }
    }
    true
}

pub(crate) fn button(s: &UiState, room: &crate::chrome::StripRoom) -> El {
    let t = s.theme();
    let t = t.inside(t.part(Part::Toolbar));
    let (_, look) = room.button(t.look(Part::Button, None));
    // Its size may come from a rule, which counts the space around the sign too.
    let (px, py) = if look.now().width.is_some() {
        (0., 0.)
    } else {
        (7., 3.)
    };
    el().key("btn-shortcuts")
        .center()
        .px(px)
        .py(py)
        .radius(5.)
        .hover_fill(t.raised)
        .wear(&look)
        .cursor(rune::Cursor::Pointer)
        .label("Keyboard shortcuts")
        .help(format!(
            "Keyboard shortcuts   Shift+F1   ·   {} for a quick look",
            local("Hold Alt")
        ))
        .on_press(|s: &mut UiState| toggle(s))
        .child(
            text("?")
                .font(look.font(TextStyle::new(14., 700.)))
                .color(t.muted)
                .ink(&look),
        )
}

/// Keys as this platform names them.
fn local(keys: &str) -> String {
    if !cfg!(target_os = "macos") {
        return keys.to_owned();
    }
    match keys {
        "Alt+A / D" => format!("{} / {}", option_key::alt("A"), option_key::alt("D")),
        "Hold Alt" => "Hold ⌥".to_owned(),
        // macOS may use the second one to switch the input source.
        "Ctrl+Alt+Space" => "⌘I / ⌃⌥Space".to_owned(),
        "Ctrl+Alt+Esc" => "⌃⌥Esc".to_owned(),
        _ => keys
            .strip_prefix("Alt+")
            .map_or_else(|| keys.to_owned(), option_key::alt),
    }
}

const AGENT: &[(&str, &str)] = &[
    ("Alt+N", "New thread"),
    ("Alt+/", "Find a project or thread"),
    ("Alt+↑ / ↓", "Previous or next thread"),
    ("Alt+L", "Choose a model"),
    ("Alt+R", "Cycle reasoning level"),
    ("Alt+P", "Show providers"),
    ("Alt+C", "Compare threads"),
    ("Alt+F", "Follow the selected agent"),
    ("Alt+X", "Settle or reopen thread"),
    ("Alt+W", "New draft · toggle worktree"),
    ("Alt+M", "Change permission mode"),
    ("Enter", "Send or queue a follow-up"),
    ("Shift+Enter", "New line"),
    ("Alt+Enter", "Steer Pi or stop and send"),
    ("Alt+S", "Stop agent"),
    ("Alt+A / D", "Approve or deny"),
    ("/help", "List Studio commands"),
];
type Row = (String, String, String);
fn rows(s: &UiState) -> Vec<Row> {
    let mut list = Vec::new();
    let mut add = |group: &str, items: &[(&str, &str)]| {
        for (k, name) in items {
            list.push((group.to_owned(), (*name).into(), local(k)));
        }
    };
    if let Some(v) = s.host.agent_studio() {
        if v.compare.is_some() {
            add(
                "Compare",
                &[
                    ("↑ / ↓", "Choose another thread"),
                    ("x", "Swap sides"),
                    ("Enter / b", "Open second or first thread"),
                    ("Esc", "Return to thread"),
                ],
            );
        }
        if v.model_menu {
            add(
                "Models",
                &[
                    ("↑ / ↓", "Browse matches"),
                    ("Home / End", "First or last model"),
                    ("Enter", "Choose model"),
                    ("Esc", "Close picker"),
                ],
            );
        }
        add("Agent Studio", AGENT);
    } else if s.host.settings_view().is_some() {
        add(
            "Settings",
            &[
                ("↓ / ↑", "Move through settings"),
                ("Enter", "Choose or edit"),
                ("e", "Open config.mr from a row"),
                ("← / →", "Change the selected value"),
                ("Home / End", "First or last setting"),
                ("/", "Return to search"),
            ],
        );
    } else if s.host.git_workbench().is_some() {
        add(
            "Git",
            &[
                ("↓ / ↑", "Move between files or hunks"),
                ("Tab", "Switch between the file list and diff"),
                ("1 … 5", "Choose a Git tab"),
                ("?", "Git commands"),
                ("Esc", "Leave the workbench"),
            ],
        );
    }
    if s.host.overlay().is_some() {
        add(
            "Picker",
            &[
                ("↑ / ↓", "Move selection"),
                ("Enter", "Confirm selection"),
                ("Esc", "Dismiss"),
            ],
        );
    }
    add(
        "Zeile",
        &[
            ("Shift+F1", "Keyboard shortcuts"),
            ("Hold Alt", "Peek at shortcuts"),
            ("F6", "Focus plugin controls"),
            ("Shift+F6", "Previous focus area"),
        ],
    );
    if cfg!(target_os = "macos") {
        add(
            "Zeile",
            &[(
                "⌥⌘ + key",
                "Same as ⌥ and the key, also where that types a character",
            )],
        );
    }
    add(
        "Zeile",
        &[(
            "Ctrl+Alt+Esc",
            "Switch everything off that plugins and live sessions changed, or bring it back",
        )],
    );
    if s.host.live().is_some() {
        add(
            "Zeile",
            &[
                (
                    "Ctrl+Alt+Space",
                    "Change Zeile live: ask an agent to customize it",
                ),
                ("F6", "Answer a question of an agent with the keyboard"),
            ],
        );
    }
    let add_studio = s.host.agent_studio().is_none();
    let ws = s.host.workspace();
    let mut modes = vec![Mode::Normal, Mode::Insert, Mode::Select];
    modes.sort_by_key(|m| *m != ws.mode());
    for mode in modes {
        for b in ws.keymap().bindings_summary_for(mode) {
            let mut label = if b.description.is_empty() {
                b.command.name()
            } else {
                b.description
            };
            if let Some(owner) = b.owner {
                label = format!("{label} · {owner}");
            }
            list.push((format!("{mode:?} · {}", b.group), label, b.chord));
        }
    }
    if add_studio {
        list.extend(
            AGENT
                .iter()
                .map(|(key, name)| ("Agent Studio".to_owned(), name.to_string(), local(key))),
        );
    }
    list
}
pub fn draw(s: &UiState, root: El, (w, h): (f32, f32)) -> El {
    let g = &s.guide;
    if (!g.open && !g.peek) || blocked(s) {
        return root;
    }
    let t = s.theme();
    let q = g.query.to_lowercase();

    let mut rows = rows(s);
    if g.peek {
        if s.host.agent_studio().is_some() {
            rows.retain(|(group, _, _)| {
                matches!(group.as_str(), "Models" | "Compare" | "Agent Studio")
            });
        } else {
            rows.retain(|(group, _, _)| !matches!(group.as_str(), "Zeile" | "Agent Studio"));
        }
        rows.truncate(12);
    } else if !q.is_empty() {
        rows.retain(|(group, desc, keys)| {
            let line = format!("{group} {desc} {keys}").to_lowercase();
            q.split_whitespace().all(|word| line.contains(word))
        });
    }
    g.count.set(rows.len());
    let pw = (w - 32.).clamp(240., 740.);
    let ph = (h - 62.).clamp(160., if g.peek { 470. } else { 588. });
    let mut content = col()
        .key("guide-list")
        .scroll(ScrollSpec::default())
        .grow(1.)
        .min_h(0.)
        .w_full();
    if rows.is_empty() {
        content = content.child(text("No matching shortcuts").color(t.muted).py(14.));
    }
    let look = t.row_look(false);
    for (i, (category, label, chord)) in rows.into_iter().enumerate() {
        content = content.child(
            row()
                .key(format!("guide-item-{i}"))
                .w_full()
                .tall(32., &look)
                .shrink_by(0.)
                .px(8.)
                .gap(10.)
                .center_y()
                .radius(5.)
                .fill(if i % 2 == 0 { t.raised } else { t.surface })
                .wear(&look)
                .child(
                    text(category)
                        .w((pw * 0.25).min(165.))
                        .truncate()
                        .color(t.muted)
                        .ink(&look)
                        .font(TextStyle::new(11., 550.)),
                )
                .child(
                    text(label.clone())
                        .help(label)
                        .grow(1.)
                        .min_w(0.)
                        .truncate()
                        .color(t.text)
                        .ink(&look)
                        .font(look.font(TextStyle::new(13., 500.))),
                )
                .child(crate::chrome::keycaps(
                    &t,
                    &chord,
                    &format!("guide-keys-{i}"),
                )),
        );
    }
    let title = format!(
        "Keyboard shortcuts   ·   {}",
        s.host.workspace().keymap().preset().label()
    );
    let mut panel = col()
        .key("guide")
        .absolute((w - pw) * 0.5, (h - ph) * 0.46)
        .w(pw)
        .h(ph)
        .px(15.)
        .py(15.)
        .gap(9.)
        .radius(14.)
        .fill(t.surface)
        .border(1., t.hairline)
        .shadow(8., 30., t.shadow)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(title)
                        .color(t.text)
                        .grow(1.)
                        .truncate()
                        .font(TextStyle::new(17., 680.)),
                )
                .child(
                    text(match (g.peek, cfg!(target_os = "macos")) {
                        (true, false) => "Release Alt",
                        (true, true) => "Release ⌥",
                        (false, _) => "Close   Esc",
                    })
                    .key("guide-close")
                    .color(t.accent)
                    .cursor(rune::Cursor::Pointer)
                    .on_press(|s: &mut UiState| s.guide = Guide::default()),
                ),
        );
    if g.open {
        panel = panel.child(
            text(if g.query.is_empty() {
                "Type to find a key, mode or action…".into()
            } else {
                format!("{}▏", g.query)
            })
            .key("guide-search")
            .w_full()
            .truncate()
            .px(10.)
            .py(7.)
            .radius(6.)
            .fill(t.bg)
            .color(t.caret)
            .wear(&t.look(Part::Input, Some(PartState::Focused))),
        );
    }
    root.child(
        rune::el()
            .key("guide-backdrop")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(t.bg.alpha(0.65))
            .on_press(|s: &mut UiState| s.guide = Guide::default()),
    )
    .child(panel.child(content))
}
