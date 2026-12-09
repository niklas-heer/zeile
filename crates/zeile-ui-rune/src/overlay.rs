//! Floating and modal overlays: pickers, global search, hover, completion, the pending-key
//! infobox, and the capability approval modal.

use rune::tok::{TextStyle, motion};
use rune::{Color, El, Span, Transition, col, el, row, text};

use crate::host::{
    CapabilityPrompt, CompletionOverlay, HoverCard, KeymapPickerOverlay, PickerKind, PickerOverlay,
    PromptOverlay, QuitConfirm, SearchOverlay, ThemePickerOverlay, UiCommand, UiOverlay,
};
use crate::state::UiState;
use crate::theme::{Theme, lin};

/// Rows shown at once in a list overlay.
const VISIBLE_ROWS: usize = 14;

fn scrim(t: &Theme, key: &str, dismiss: bool) -> El {
    let mut s = col()
        .key(key.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_center()
        .fill(t.scrim)
        .transition(Transition::opacity());
    if dismiss {
        s = s.on_background_press(|s: &mut UiState| s.host.command(UiCommand::OverlayClose));
    }
    s
}

fn panel_card(t: &Theme, key: &str, width: f32) -> El {
    col()
        .key(key.to_owned())
        .w(width)
        .padding(12.0)
        .gap(8.0)
        .radius(12.0)
        // Frosted glass: the editor shows through, blurred, under a mostly opaque tint.
        .fill(t.surface.alpha(0.88))
        .backdrop_blur(12.0)
        .border(1.0, t.accent.alpha(0.55))
        .shadow(18.0, 40.0, t.shadow)
        .shadow(2.0, 6.0, t.shadow)
        .animate_layout()
        .motion(motion::SNAPPY)
        .transition(Transition::opacity())
        // Presses inside the card must not reach the scrim.
        .on_background_press(|_: &mut UiState| {})
}

/// The window of `len` rows that keeps `selected` visible.
fn window(len: usize, selected: usize) -> std::ops::Range<usize> {
    let start = selected
        .saturating_sub(VISIBLE_ROWS / 2)
        .min(len.saturating_sub(VISIBLE_ROWS));
    start..(start + VISIBLE_ROWS).min(len)
}

fn query_line(t: &Theme, prompt: &str, query: &str, status: &str) -> El {
    row()
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .gap(8.0)
        .center_y()
        .fill(t.bg)
        .border(1.0, t.border)
        .child(
            text(prompt)
                .font(TextStyle::new(13.0, 700.0))
                .color(t.accent),
        )
        .child(
            text(format!("{query}▏"))
                .font(TextStyle::new(13.5, 450.0).mono())
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .nowrap(),
        )
        .child(
            text(status)
                .font(TextStyle::new(11.0, 500.0))
                .color(t.muted),
        )
}

fn list_row(t: &Theme, key: String, selected: bool, index: usize) -> El {
    row()
        .key(key)
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(7.0)
        .gap(10.0)
        .center_y()
        .fill(if selected {
            t.selection
        } else {
            Color::TRANSPARENT
        })
        .motion(motion::SNAPPY)
        .press_scale(0.99)
        .on_press(move |s: &mut UiState| s.host.command(UiCommand::OverlayPick(index)))
}

fn picker(t: &Theme, p: &PickerOverlay) -> El {
    let prompt = match p.kind {
        PickerKind::Files => "Files",
        PickerKind::Commands => ">",
        PickerKind::Buffers => "Buffers",
    };
    let mut card = panel_card(t, "picker-card", 640.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(p.title.clone())
                        .font(TextStyle::new(13.5, 700.0))
                        .color(t.text),
                )
                .child(
                    text("↑↓ select · ⏎ open · esc close")
                        .font(TextStyle::new(11.0, 400.0))
                        .color(t.dim),
                ),
        )
        .child(query_line(t, prompt, &p.query, &p.status));
    if p.rows.is_empty() {
        card = card.child(
            text("No matches")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.muted)
                .py(10.0),
        );
    }
    for i in window(p.rows.len(), p.selected) {
        let r = &p.rows[i];
        let sel = i == p.selected;
        let spans: Vec<Span> = r
            .matched
            .iter()
            .filter(|(s, e)| s < e && *e <= r.label.len())
            .map(|&(s, e)| Span::new(s, e).color(t.accent).weight(700.0))
            .collect();
        let mut line = list_row(t, format!("picker-row-{i}"), sel, i).child(
            text(r.label.clone())
                .font(TextStyle::new(13.0, if sel { 600.0 } else { 450.0 }))
                .color(t.text)
                .spans(spans)
                .nowrap(),
        );
        line = line.child(
            text(r.detail.clone())
                .font(TextStyle::new(11.5, 400.0))
                .color(t.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
        if !r.category.is_empty() {
            line = line.child(category_pill(t, &r.category));
        }
        if !r.hint.is_empty() {
            line = line.child(key_pill(t, &r.hint));
        }
        card = card.child(line);
    }
    scrim(t, "overlay-picker", true).pt(84.0).child(card)
}

fn search(t: &Theme, s: &SearchOverlay) -> El {
    let mut card = panel_card(t, "search-card", 760.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Global search")
                        .font(TextStyle::new(13.5, 700.0))
                        .color(t.text),
                )
                .child(
                    text("regex · ⏎ jump · esc close")
                        .font(TextStyle::new(11.0, 400.0))
                        .color(t.dim),
                ),
        )
        .child(query_line(t, "/", &s.query, &s.status));
    for i in window(s.rows.len(), s.selected) {
        let r = &s.rows[i];
        let sel = i == s.selected;
        let (ms, me) = r.match_range;
        let spans = if ms < me && me <= r.snippet.len() {
            vec![Span::new(ms, me).color(t.on_warning).bg(t.warning, 1.0)]
        } else {
            Vec::new()
        };
        card = card.child(
            list_row(t, format!("search-row-{i}"), sel, i)
                .child(
                    text(format!("{}:{}", r.path, r.line))
                        .font(TextStyle::new(11.5, 600.0).mono())
                        .color(t.accent)
                        .w(230.0)
                        .truncate(),
                )
                .child(
                    text(r.snippet.trim_end().to_owned())
                        .font(TextStyle::new(12.5, 400.0).mono())
                        .color(t.text)
                        .spans(spans)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    scrim(t, "overlay-search", true).pt(84.0).child(card)
}

fn hover(t: &Theme, h: &HoverCard) -> El {
    let mut card = panel_card(t, "hover-card", 520.0).child(
        row()
            .w_full()
            .justify_between()
            .child(
                text(h.title.clone())
                    .font(TextStyle::new(12.5, 700.0))
                    .color(t.accent),
            )
            .child(text("esc").font(TextStyle::new(10.5, 500.0)).color(t.dim)),
    );
    let mut in_code = false;
    for line in h.markdown.lines().take(40) {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        let style = if in_code {
            TextStyle::new(12.5, 400.0).mono()
        } else {
            TextStyle::new(13.0, 400.0)
        };
        card = card.child(
            text(if line.is_empty() { " " } else { line })
                .font(style)
                .color(if in_code { t.code_fg } else { t.text })
                .wrap(),
        );
    }
    el().key("overlay-hover")
        .absolute(0.0, 0.0)
        .pin(None, Some(84.0), Some(28.0), None)
        .child(card.gap(3.0))
}

fn completion(t: &Theme, c: &CompletionOverlay) -> El {
    let mut card = panel_card(t, "completion-card", 420.0)
        .gap(2.0)
        .padding(6.0);
    for i in window(c.rows.len(), c.selected) {
        let r = &c.rows[i];
        let sel = i == c.selected;
        card = card.child(
            list_row(t, format!("completion-row-{i}"), sel, i)
                .child(
                    el().px(5.0).radius(4.0).fill(t.keyword.alpha(0.18)).child(
                        text(r.kind.chars().take(2).collect::<String>())
                            .font(TextStyle::new(10.0, 700.0).mono())
                            .color(t.keyword),
                    ),
                )
                .child(
                    text(r.label.clone())
                        .font(TextStyle::new(12.5, 500.0).mono())
                        .color(t.text)
                        .nowrap(),
                )
                .child(
                    text(r.detail.clone())
                        .font(TextStyle::new(11.0, 400.0))
                        .color(t.muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    el().key("overlay-completion")
        .absolute(0.0, 0.0)
        .pin(None, Some(120.0), Some(28.0), None)
        .child(card)
}

fn prompt(t: &Theme, p: &PromptOverlay) -> El {
    let card = panel_card(t, "prompt-card", 560.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text(p.title.clone())
                        .font(TextStyle::new(13.5, 700.0))
                        .color(t.text),
                )
                .child(
                    text(p.hint.clone())
                        .font(TextStyle::new(11.0, 400.0))
                        .color(t.dim),
                ),
        )
        .child(query_line(t, &p.label, &p.input, ""));
    scrim(t, "overlay-prompt", true).pt(84.0).child(card)
}

/// The tone of a command-palette category pill.
fn category_tone(t: &Theme, category: &str) -> Color {
    match category {
        "Theme" => t.keyword,
        "Keymap" => t.warning,
        "Search" => t.info,
        "LSP" => t.function,
        "Debug" => t.error,
        "Window" | "View" => t.operator,
        "Editing" => t.success,
        "Plugin" => t.macro_,
        "File" => t.accent,
        _ => t.muted,
    }
}

/// A small tonal pill naming a command's category.
fn category_pill(t: &Theme, category: &str) -> El {
    let tone = category_tone(t, category);
    el().px(7.0)
        .py(1.5)
        .radius(8.0)
        .fill(tone.alpha(if t.dark { 0.14 } else { 0.12 }))
        .border(1.0, tone.alpha(0.3))
        .child(
            text(category.to_owned())
                .font(TextStyle::new(10.0, 650.0))
                .color(tone)
                .nowrap(),
        )
}

/// A keycap-style pill showing a live shortcut such as `space f f` or `C-x C-f`.
fn key_pill(t: &Theme, keys: &str) -> El {
    el().px(6.0)
        .py(1.5)
        .radius(5.0)
        .fill(t.bg)
        .border(1.0, t.border)
        .child(
            text(keys.to_owned())
                .font(TextStyle::new(10.5, 600.0).mono())
                .color(t.text)
                .nowrap(),
        )
}

/// A crisp color dot for theme swatches.
fn swatch(t: &Theme, color: u32, size: f32) -> El {
    el().size(size, size)
        .min_w(size)
        .radius(size / 2.0)
        .fill(lin(color))
        .border(1.0, t.text.alpha(0.18))
}

fn theme_picker(t: &Theme, p: &ThemePickerOverlay) -> El {
    let mut card = panel_card(t, "theme-picker-card", 660.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Theme")
                        .font(TextStyle::new(13.5, 700.0))
                        .color(t.text),
                )
                .child(
                    text("↑↓ live preview · ⏎ apply · esc revert")
                        .font(TextStyle::new(11.0, 400.0))
                        .color(t.dim),
                ),
        )
        .child(query_line(t, "◐", &p.query, &p.status));
    if p.rows.is_empty() {
        card = card.child(
            text("No matching themes")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.muted)
                .py(10.0),
        );
    }
    for i in window(p.rows.len(), p.selected) {
        let r = &p.rows[i];
        let sel = i == p.selected;
        let spans: Vec<Span> = r
            .matched
            .iter()
            .filter(|(s, e)| s < e && *e <= r.name.len())
            .map(|&(s, e)| Span::new(s, e).color(t.accent).weight(750.0))
            .collect();
        let dots = row()
            .gap(4.0)
            .center_y()
            .children(r.swatches.iter().map(|c| swatch(t, *c, 10.0)));
        let mode = if r.is_light { "Light" } else { "Dark" };
        let mut line = list_row(t, format!("theme-row-{i}"), sel, i)
            .child(
                el().px(6.0)
                    .py(4.0)
                    .radius(7.0)
                    .fill(t.bg)
                    .border(1.0, t.border)
                    .child(dots),
            )
            .child(
                text(r.name.clone())
                    .font(TextStyle::new(13.0, if sel { 650.0 } else { 500.0 }))
                    .color(t.text)
                    .spans(spans)
                    .nowrap(),
            )
            .child(
                text(if r.is_custom {
                    format!("Custom · {}", r.id)
                } else {
                    r.family.clone()
                })
                .font(TextStyle::new(11.0, 450.0))
                .color(t.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
            );
        if r.is_custom {
            line = line.child(category_pill(t, "Custom"));
        }
        line = line.child(
            el().px(7.0)
                .py(1.5)
                .radius(8.0)
                .fill(if r.is_light {
                    t.warning.alpha(0.14)
                } else {
                    t.keyword.alpha(0.14)
                })
                .child(
                    text(mode)
                        .font(TextStyle::new(10.0, 650.0))
                        .color(if r.is_light { t.warning } else { t.keyword })
                        .nowrap(),
                ),
        );
        line = line.child(
            text(if r.active { "●" } else { " " })
                .font(TextStyle::new(11.0, 700.0))
                .color(t.success)
                .w(12.0),
        );
        card = card.child(line);
    }
    scrim(t, "overlay-theme-picker", true).pt(84.0).child(card)
}

fn keymap_picker(t: &Theme, p: &KeymapPickerOverlay) -> El {
    let mut card = panel_card(t, "keymap-picker-card", 640.0).gap(6.0).child(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .pb(4.0)
            .child(
                text("Keymap home")
                    .font(TextStyle::new(13.5, 700.0))
                    .color(t.text),
            )
            .child(
                text("↑↓ select · ⏎ switch · esc close")
                    .font(TextStyle::new(11.0, 400.0))
                    .color(t.dim),
            ),
    );
    for (i, r) in p.rows.iter().enumerate() {
        let sel = i == p.selected;
        let badge = el()
            .w(64.0)
            .min_w(64.0)
            .py(3.0)
            .radius(6.0)
            .items_center()
            .fill(if r.active { t.accent } else { t.surface_alt })
            .border(1.0, if r.active { t.accent } else { t.border })
            .child(
                text(r.badge.clone())
                    .font(TextStyle::new(10.5, 800.0))
                    .color(if r.active { t.on_accent } else { t.text })
                    .nowrap(),
            );
        let chords = row()
            .gap(5.0)
            .center_y()
            .children(r.chords.iter().map(|c| key_pill(t, c)));
        let body = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(r.label.clone())
                            .font(TextStyle::new(13.5, 700.0))
                            .color(t.text)
                            .nowrap(),
                    )
                    .child(
                        text(if r.active { "● active" } else { "" })
                            .font(TextStyle::new(10.5, 650.0))
                            .color(t.success)
                            .nowrap(),
                    ),
            )
            .child(
                text(r.description.clone())
                    .font(TextStyle::new(11.5, 400.0))
                    .color(t.muted)
                    .w_full()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(chords);
        card = card.child(
            list_row(t, format!("keymap-row-{i}"), sel, i)
                .py(9.0)
                .gap(12.0)
                .border(
                    1.0,
                    if sel {
                        t.accent.alpha(0.5)
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .child(badge)
                .child(body),
        );
    }
    scrim(t, "overlay-keymap-picker", true)
        .pt(110.0)
        .child(card)
}

/// The open overlay.
pub(crate) fn render_overlay(t: &Theme, overlay: &UiOverlay) -> El {
    match overlay {
        UiOverlay::Picker(p) => picker(t, p),
        UiOverlay::Search(s) => search(t, s),
        UiOverlay::Hover(h) => hover(t, h),
        UiOverlay::Completion(c) => completion(t, c),
        UiOverlay::Prompt(p) => prompt(t, p),
        UiOverlay::ThemePicker(p) => theme_picker(t, p),
        UiOverlay::KeymapPicker(p) => keymap_picker(t, p),
    }
}

fn modal_button(t: &Theme, key: &str, label: &str, tone: Option<Color>, cmd: UiCommand) -> El {
    el().key(key.to_owned())
        .px(14.0)
        .py(7.0)
        .radius(8.0)
        .fill(tone.unwrap_or(t.surface_alt))
        .border(1.0, tone.unwrap_or(t.border))
        .press_scale(0.96)
        .on_press(move |s: &mut UiState| s.host.command(cmd.clone()))
        .child(
            text(label)
                .font(TextStyle::new(
                    12.5,
                    if tone.is_some() { 700.0 } else { 600.0 },
                ))
                .color(match tone {
                    Some(c) if c == t.success => t.on_success,
                    Some(_) => t.on_warning,
                    None => t.text,
                }),
        )
}

/// Confirmation after a vetoed window close while buffers have unsaved changes.
pub(crate) fn quit_modal(t: &Theme, q: &QuitConfirm) -> El {
    let card = panel_card(t, "quit-card", 520.0)
        .padding(18.0)
        .gap(10.0)
        .border(1.0, t.warning.alpha(0.7))
        .child(
            text("Quit with unsaved changes?")
                .font(TextStyle::new(16.0, 700.0))
                .color(t.text),
        )
        .child(
            text(q.message())
                .key("quit-message")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.muted)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .justify_end()
                .child(modal_button(
                    t,
                    "quit-cancel",
                    "Cancel  esc",
                    None,
                    UiCommand::QuitDecision { discard: false },
                ))
                .child(modal_button(
                    t,
                    "quit-discard",
                    "Discard & Quit  q",
                    Some(t.warning),
                    UiCommand::QuitDecision { discard: true },
                )),
        );
    scrim(t, "overlay-quit", false).justify_center().child(card)
}

/// Helix-style infobox listing the keys a pending sequence can continue with.
pub(crate) fn pending_infobox(t: &Theme, label: Option<String>, hints: &[(String, String)]) -> El {
    let mut card = col()
        .key("pending-infobox")
        .w(300.0)
        .padding(12.0)
        .gap(4.0)
        .radius(10.0)
        .fill(t.surface.alpha(0.9))
        .backdrop_blur(12.0)
        .border(1.0, t.border)
        .shadow(12.0, 30.0, t.shadow)
        .motion(motion::SNAPPY)
        .transition(Transition::opacity())
        .child(
            text(label.unwrap_or_else(|| "Pending".to_owned()))
                .font(TextStyle::new(12.5, 700.0))
                .color(t.accent)
                .pb(4.0),
        );
    for (key, desc) in hints.iter().take(18) {
        card = card.child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(key.clone())
                        .font(TextStyle::new(12.0, 700.0).mono())
                        .color(t.warning)
                        .w(54.0),
                )
                .child(
                    text(desc.clone())
                        .font(TextStyle::new(12.0, 400.0))
                        .color(t.text)
                        .truncate(),
                ),
        );
    }
    el().key("pending-anchor")
        .absolute(0.0, 0.0)
        .pin(None, None, Some(20.0), Some(44.0))
        .child(card)
}

/// Modal asking the user to approve a plugin's capabilities.
pub(crate) fn capability_modal(t: &Theme, p: &CapabilityPrompt) -> El {
    let plugin = p.plugin.clone();
    let deny_plugin = p.plugin.clone();
    let mut card = panel_card(t, "capability-card", 520.0)
        .padding(18.0)
        .gap(10.0)
        .child(
            text(if p.expanded {
                format!("“{}” wants more access", p.plugin)
            } else {
                format!("Allow plugin “{}”?", p.plugin)
            })
            .font(TextStyle::new(16.0, 700.0))
            .color(t.text),
        )
        .child(
            text("Morrow proves statically which editor functions this plugin can reach:")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.muted)
                .wrap(),
        );
    let mut list = col().w_full().gap(5.0).padding(10.0).radius(8.0).fill(t.bg);
    if p.lines.is_empty() {
        list = list.child(
            text("• nothing: the plugin is pure")
                .font(TextStyle::new(12.5, 400.0))
                .color(t.success),
        );
    }
    for line in &p.lines {
        list = list.child(
            text(format!("• {line}"))
                .font(TextStyle::new(12.5, 400.0))
                .color(t.text)
                .wrap(),
        );
    }
    let deny = UiCommand::CapabilityDecision {
        plugin: deny_plugin,
        approve: false,
    };
    let approve = UiCommand::CapabilityDecision {
        plugin,
        approve: true,
    };
    card = card
        .child(list)
        .child(
            text("[a] Approve   [Enter / Esc] Deny (keep previous)")
                .key("capability-keys")
                .font(TextStyle::new(11.5, 600.0).mono())
                .color(t.dim),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .justify_end()
                .child(modal_button(t, "capability-deny", "Deny", None, deny))
                .child(modal_button(
                    t,
                    "capability-approve",
                    "Approve",
                    Some(t.success),
                    approve,
                )),
        );
    scrim(t, "overlay-capability", false)
        .justify_center()
        .child(card)
}

#[cfg(test)]
mod tests {
    use super::window;

    #[test]
    fn list_window_keeps_selection_visible() {
        assert_eq!(window(5, 3), 0..5);
        assert_eq!(window(100, 0), 0..14);
        assert_eq!(window(100, 50), 43..57);
        assert_eq!(window(100, 99), 86..100);
    }
}
