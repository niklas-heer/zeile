//! The 24pt status line. Left: the mode, the branch with its diff summary, and clickable
//! diagnostics. Center: only the transient `:` prompt or a message. Right: the caret
//! position, the language, the keymap badge, the theme swatch, and Morrow timings when
//! developer stats are on.

use rune::tok::TextStyle;
use rune::{Color, El, el, row, text};
use zeile_core::{BufferId, BufferKind, KeymapPreset, Mode, Severity};
use zeile_display::{DiagSeverity, GutterMark};
use zeile_protocol::{Part, PartState};

use crate::host::{ChromeInfo, UiCommand};
use crate::icons;
use crate::metrics::Bars;
use crate::motion;
use crate::parts::PartTag as _;
use crate::state::UiState;
use crate::style::{Look, Wear};
use crate::theme::Theme;

/// The status line.
pub(crate) fn status_line(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let bar = *t.part(Part::Status);
    let line = t.hairline;
    let t = &*t.inside(&bar);
    row()
        .key("status-bar")
        .w_full()
        .h(Bars::of(t, chrome.compact_chrome).status)
        .shrink_by(0.0)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .fill(t.chrome)
        // The hairline faces the panes: above the bar at the bottom, below it on top.
        .wear_bar(
            &bar,
            if chrome.layout.status.is_top() {
                [0.0, 0.0, 1.0, 0.0]
            } else {
                [1.0, 0.0, 0.0, 0.0]
            },
            line,
        )
        .children(status_sections(s, t, chrome))
}

/// The line's sections. A replacement plugin fills the place of the left and right
/// sections; the mode pill and the center (the `:` prompt and messages) always stay, and
/// a host-owned button restores the default.
fn status_sections(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> Vec<El> {
    let replacement = chrome.status_replacement.as_deref().and_then(|plugin| {
        crate::surface::replacement_items(
            s,
            t,
            crate::host::SurfaceItem::STATUS,
            plugin,
            11.0,
            18.0,
        )
        .map(|items| (plugin, items))
    });
    match replacement {
        Some((plugin, items)) => {
            let ws = s.host.workspace();
            let mut out = vec![mode_pill(
                t,
                ws.mode(),
                terminal_focused(s),
                ws.keymap().preset(),
            )];
            out.push(status_center(s, t));
            out.push(items);
            out.extend(crate::surface::status_items(s, t, Some(plugin)));
            out.push(crate::surface::restore_default(
                t,
                "status_line",
                18.0,
                plugin,
            ));
            out
        }
        None => {
            let mut out = vec![status_left(s, t, chrome), status_center(s, t)];
            out.extend(crate::surface::status_items(s, t, None));
            out.push(status_right(s, t, chrome));
            out
        }
    }
}

/// The look of one item in the line, whose text starts from the line's own.
pub(crate) fn item_look(t: &Theme, on: bool) -> Look {
    t.look_on(Part::StatusItem, on).within(t.part(Part::Status))
}

/// The space between the sections and between the items in them.
fn item_gap(t: &Theme) -> f32 {
    t.part(Part::Status).gap.map_or(10.0, f32::from)
}

/// Whether keys go to the terminal drawer's prompt rather than the editor.
pub(crate) fn terminal_focused(s: &UiState) -> bool {
    s.host
        .terminal_drawer()
        .is_some_and(|d| d.visible && d.focused)
}

/// The calm label a modeless VS Code or Zed home shows while it rests in Insert mode:
/// people coming from those editors never think in modes, so `INSERT` would only confuse.
pub(crate) fn modeless_badge(preset: KeymapPreset) -> Option<&'static str> {
    match preset {
        KeymapPreset::VsCode => Some("VS CODE"),
        KeymapPreset::Zed => Some("ZED"),
        KeymapPreset::Helix | KeymapPreset::Neovim | KeymapPreset::Emacs | KeymapPreset::Doom => {
            None
        }
    }
}

/// The mode pill: NORMAL rests in a neutral raised fill; the other modes wear their
/// semantic colours so a mode you did not expect is impossible to miss. The VS Code and
/// Zed homes rest in Insert mode and show their own name there, in the same calm fill.
pub(crate) fn mode_pill(t: &Theme, mode: Mode, terminal: bool, preset: KeymapPreset) -> El {
    let resting = modeless_badge(preset).filter(|_| mode == Mode::Insert);
    let (label, fill, fg) = match mode {
        _ if terminal => ("TERMINAL", t.success, t.on_success),
        _ if resting.is_some() => (resting.unwrap_or("INSERT"), t.raised, t.muted),
        Mode::Normal => ("NORMAL", t.raised, t.muted),
        Mode::Insert => ("INSERT", t.success, t.on_success),
        Mode::Select => ("SELECT", t.warning, t.on_warning),
        Mode::CommandLine => ("COMMAND", t.keyword, t.on_keyword),
    };
    // While the terminal has the keyboard, the editor waits in the mode it was in.
    let state = match mode {
        _ if terminal => Some(PartState::Inactive),
        Mode::Normal => Some(PartState::Normal),
        Mode::Insert => Some(PartState::Insert),
        Mode::Select => Some(PartState::Select),
        Mode::CommandLine => None,
    };
    let look = t.look(Part::StatusMode, state);
    motion::quick(
        el().key("mode-pill")
            .part_tag(Part::StatusMode, state)
            .tall(17.0, &look)
            .px(7.0)
            .radius(4.0)
            .center()
            .shrink_by(0.0)
            .fill(fill)
            .wear(&look)
            .child(
                text(label)
                    .font(look.font(TextStyle::new(10.0, 750.0)))
                    .color(fg)
                    .ink(&look)
                    .nowrap(),
            ),
    )
}

/// Git gutter totals of a buffer: added, modified, deleted lines.
fn gutter_counts(s: &UiState, buffer: BufferId) -> (usize, usize, usize) {
    let Some(deco) = s.host.decorations(buffer) else {
        return (0, 0, 0);
    };
    deco.gutter_by_line
        .values()
        .fold((0, 0, 0), |(a, m, d), mark| match mark {
            GutterMark::Added => (a + 1, m, d),
            GutterMark::Modified => (a, m + 1, d),
            GutterMark::Deleted => (a, m, d + 1),
            GutterMark::None => (a, m, d),
        })
}

/// Diagnostic totals of a buffer: errors and warnings.
fn diagnostic_counts(s: &UiState, buffer: BufferId) -> (usize, usize) {
    let Some(deco) = s.host.decorations(buffer) else {
        return (0, 0);
    };
    deco.diagnostics_by_line
        .values()
        .flatten()
        .fold((0, 0), |(e, w), d| match d.severity {
            DiagSeverity::Error => (e + 1, w),
            DiagSeverity::Warning => (e, w + 1),
            _ => (e, w),
        })
}

fn small(look: &Look, label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(look.font(TextStyle::new(11.0, 500.0)))
        .color(color)
        .nowrap()
}

fn small_mono(look: &Look, label: impl Into<String>, color: Color) -> El {
    text(label.into())
        .font(look.font(TextStyle::new(11.0, 550.0).mono()))
        .color(color)
        .nowrap()
}

fn status_left(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let pane = ws.active_pane();
    let look = item_look(t, false);
    let mut left = row()
        .key("status-left")
        .gap(item_gap(t))
        .center_y()
        // Without room for both sides, each keeps its outer end: the mode and the badges.
        .shrink_by(1.0)
        .min_w(0.0)
        .clip_x()
        .child(mode_pill(
            t,
            ws.mode(),
            terminal_focused(s),
            ws.keymap().preset(),
        ));
    let (added, modified, deleted) = gutter_counts(s, pane.buffer_id);
    if !chrome.branch.is_empty() || added + modified + deleted > 0 {
        let mut git = row().key("status-git").gap(5.0).center_y().wear(&look);
        if !chrome.branch.is_empty() {
            git = git
                .child(icons::glyph("git-branch", 12.0, t.muted).ink(&look))
                .child(small(&look, chrome.branch.clone(), t.muted).ink(&look));
        }
        if added > 0 {
            git = git.child(small_mono(&look, format!("+{added}"), t.success));
        }
        if modified > 0 {
            git = git.child(small_mono(&look, format!("~{modified}"), t.warning));
        }
        if deleted > 0 {
            git = git.child(small_mono(&look, format!("-{deleted}"), t.error));
        }
        left = left.child(git);
    }
    let (errors, warnings) = diagnostic_counts(s, pane.buffer_id);
    if errors + warnings > 0 {
        left = left.child(
            row()
                .key("status-diagnostics")
                .tall(18.0, &look)
                .px(5.0)
                .gap(4.0)
                .radius(4.0)
                .center_y()
                .hover_fill(t.raised)
                .wear(&look)
                .label(format!("{errors} errors, {warnings} warnings"))
                .help("Open diagnostics")
                .on_press(|s: &mut UiState| {
                    s.host
                        .command(UiCommand::OpenPluginBuffer("diagnostics".into()));
                })
                .child(icons::glyph(
                    "circle-x",
                    12.0,
                    if errors > 0 { t.error } else { t.dim },
                ))
                .child(small_mono(
                    &look,
                    errors.to_string(),
                    if errors > 0 { t.error } else { t.dim },
                ))
                .child(icons::glyph(
                    "alert",
                    12.0,
                    if warnings > 0 { t.warning } else { t.dim },
                ))
                .child(small_mono(
                    &look,
                    warnings.to_string(),
                    if warnings > 0 { t.warning } else { t.dim },
                )),
        );
    }
    left
}

/// The middle: the `:` or `/` prompt while it is open, else the latest message. Nothing
/// at rest.
fn status_center(s: &UiState, t: &Theme) -> El {
    let ws = s.host.workspace();
    let center = row()
        .key("status-center")
        .grow(1.0)
        .min_w(0.0)
        .justify_center()
        .center_y();
    if ws.command_line().is_some() {
        // What you type stays in sight, however wide the rest is.
        let center = center.min_w((s.window.get().0 * 0.4).min(240.0));
        // A plugin that draws the line shows it in a card over this one.
        let field = crate::popup::drawn_command_line(s)
            .is_none()
            .then(|| crate::popup::command_field(s, t, 12.0, t.caret, true))
            .flatten();
        return center.children(field.map(|field| field.key("command-line")));
    }
    if let Some(msg) = ws.status() {
        let color = match msg.severity {
            Severity::Info => t.muted,
            Severity::Warning => t.warning,
            Severity::Error => t.error,
        };
        return center.child(
            text(msg.text.clone())
                .key("status-message")
                .font(item_look(t, false).font(TextStyle::new(11.5, 500.0)))
                .color(color)
                .min_w(0.0)
                .truncate()
                .transition(rune::Transition::opacity()),
        );
    }
    center
}

/// The keymap badge: `HX`, `NV`, `EM`, `DM`, `VS`, or `ZD`.
pub(crate) fn keymap_short(preset: KeymapPreset) -> &'static str {
    match preset {
        KeymapPreset::Helix => "HX",
        KeymapPreset::Neovim => "NV",
        KeymapPreset::Emacs => "EM",
        KeymapPreset::Doom => "DM",
        KeymapPreset::VsCode => "VS",
        KeymapPreset::Zed => "ZD",
    }
}

fn status_right(s: &UiState, t: &Theme, chrome: &ChromeInfo) -> El {
    let ws = s.host.workspace();
    let prefs = s.host.view_prefs();
    let look = item_look(t, false);
    let mut right = row()
        .key("status-right")
        .gap(item_gap(t))
        .center_y()
        .justify_end()
        .shrink_by(1.0)
        .min_w(0.0)
        .clip_x();
    if prefs.dev_stats
        && let Some(tel) = &chrome.telemetry
    {
        right = right.child(
            row()
                .key("status-telemetry")
                .gap(4.0)
                .center_y()
                .wear(&look)
                .child(el().size(5.0, 5.0).radius(2.5).fill(t.success))
                .child(
                    small_mono(
                        &look,
                        format!(
                            "{} {}µs · {}",
                            tel.plugin,
                            tel.duration_us,
                            compact(tel.fuel)
                        ),
                        t.dim,
                    )
                    .ink(&look),
                ),
        );
    }
    let pane = ws.active_pane();
    if let Some(BufferKind::Text(doc)) = ws.buffer(pane.buffer_id) {
        let txt = doc.text();
        let sel = pane.selections.primary();
        let cursor = if ws.has_bar_caret() {
            sel.head
        } else {
            sel.cursor(txt)
        };
        let (line, col) = txt.line_col_bytes(cursor);
        let sels = pane.selections.len();
        let mut pos = row()
            .key("status-position")
            .gap(4.0)
            .center_y()
            .wear(&look)
            .child(small_mono(&look, format!("Ln {}:{}", line.0 + 1, col + 1), t.text).ink(&look));
        if sels > 1 {
            pos = pos.child(small(&look, format!("· {sels} carets"), t.muted).ink(&look));
        }
        right = right.child(pos);
        let icon = icons::language_icon(doc.language());
        let mut lang = row()
            .key("status-language")
            .gap(5.0)
            .center_y()
            .wear(&look)
            .child(icons::glyph(icon, 12.0, icons::file_tone(t, icon)).ink(&look))
            .child(
                small(
                    &look,
                    s.host
                        .language_name(pane.buffer_id)
                        .unwrap_or_else(|| doc.language().display_name()),
                    t.muted,
                )
                .ink(&look),
            );
        if let Some(lsp) = &chrome.lsp_status {
            lang = lang.help(lsp.clone());
        }
        right = right.child(lang);
    }
    let preset = ws.keymap().preset();
    right = right
        .child(motion::quick(
            el().key("keymap-badge")
                .tall(16.0, &look)
                .px(5.0)
                .radius(4.0)
                .center()
                .border(1.0, t.hairline_strong)
                .hover_fill(t.raised)
                .wear(&look)
                .label(format!("Keymap {}", preset.badge()))
                .help("Choose keymap")
                .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenKeymapPicker))
                .child(
                    text(keymap_short(preset))
                        .font(look.font(TextStyle::new(9.5, 750.0).mono()))
                        .color(t.muted)
                        .ink(&look),
                ),
        ))
        .child(motion::quick(
            row()
                .key("theme-badge")
                .size(16.0, 16.0)
                .radius(8.0)
                .center()
                .hover_fill(t.raised)
                .label(if chrome.theme_name.is_empty() {
                    "Theme".to_owned()
                } else {
                    format!("Theme {}", chrome.theme_name)
                })
                .help(if chrome.theme_name.is_empty() {
                    "Theme".to_owned()
                } else {
                    chrome.theme_name.clone()
                })
                .on_press(|s: &mut UiState| s.host.command(UiCommand::OpenThemePicker))
                .child(
                    el().size(9.0, 9.0)
                        .radius(4.5)
                        .fill(t.caret)
                        .border(1.0, t.hairline_strong),
                ),
        ));
    right
}

pub(crate) fn compact(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use zeile_core::KeymapPreset;

    #[test]
    fn compact_numbers() {
        assert_eq!(super::compact(950), "950");
        assert_eq!(super::compact(41_250), "41.2k");
        assert_eq!(super::compact(3_400_000), "3.4M");
    }

    #[test]
    fn keymap_badges_are_two_letters() {
        for p in KeymapPreset::ALL {
            assert_eq!(super::keymap_short(p).len(), 2);
        }
    }

    #[test]
    fn only_vscode_and_zed_rename_their_resting_mode() {
        assert_eq!(super::modeless_badge(KeymapPreset::VsCode), Some("VS CODE"));
        assert_eq!(super::modeless_badge(KeymapPreset::Zed), Some("ZED"));
        for p in [
            KeymapPreset::Helix,
            KeymapPreset::Neovim,
            KeymapPreset::Emacs,
            KeymapPreset::Doom,
        ] {
            assert_eq!(super::modeless_badge(p), None);
        }
    }
}
