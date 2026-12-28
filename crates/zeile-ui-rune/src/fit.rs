//! What a style may ask for in a window of a certain size.
//!
//! A rule is written once and meets every window. Its large values are welcome where there is
//! room; in a small window they end where the chosen row, the buttons and the text would no
//! longer fit beside them.

use zeile_protocol::{Part, PartStyle, StyleTable};

/// The least width a card keeps, whatever a rule says.
const CARD_MIN_W: f32 = 160.0;
/// What stays free beside a card, both sides together.
const CARD_ROOM: f32 = 24.0;

/// `width` for a card in a window `window_w` points wide.
pub(crate) fn card_w(width: f32, window_w: f32) -> f32 {
    width.min((window_w - CARD_ROOM).max(0.0))
}

/// Lowers what `styles` ask for to what a `window` can hold. Returns whether another window
/// could give another result.
pub(crate) fn into_window(styles: &mut StyleTable, window: (f32, f32)) -> bool {
    let mut sized = false;
    styles.adjust(|part, style| {
        sized |= [
            style.width,
            style.height,
            style.size,
            style.border_width,
            style.pad_x,
            style.pad_y,
            style.gap,
        ]
        .iter()
        .any(Option::is_some);
        limit(part, style, window);
    });
    sized
}

fn limit(part: Part, style: &mut PartStyle, (w, h): (f32, f32)) {
    let most = |value: &mut Option<u16>, room: f32| {
        // A window without a size yet has endless room, which ends at the largest number.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let room = room.max(1.0) as u16;
        *value = value.map(|v| v.min(room));
    };
    most(&mut style.pad_x, w / 12.0);
    most(&mut style.pad_y, h / 10.0);
    most(&mut style.gap, w.min(h) / 10.0);
    most(&mut style.size, h / 16.0);
    most(&mut style.border_width, w.min(h) / 60.0);
    let row = matches!(
        part,
        Part::PopupRow | Part::CompletionRow | Part::PaletteRow
    );
    // A list has a field above it, and a window shows several bars and rows of buttons.
    let share = match part {
        _ if row => 0.4,
        Part::Button | Part::PanelRow | Part::WhichKeyRow | Part::ContextMenuRow => 0.1,
        Part::Toolbar | Part::Status | Part::StatusItem | Part::StatusMode | Part::Input => 0.125,
        _ => 0.2,
    };
    most(&mut style.height, h * share);
    match part {
        Part::Popup
        | Part::Completion
        | Part::Hover
        | Part::WhichKey
        | Part::Palette
        | Part::Prompt
        | Part::ContextMenu
        | Part::Toast => {
            most(&mut style.width, w - CARD_ROOM);
            let least = card_w(CARD_MIN_W, w).min(CARD_MIN_W);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let least = least as u16;
            style.width = style.width.map(|v| v.max(least));
        }
        Part::Gutter => most(&mut style.width, w / 5.0),
        Part::Divider | Part::Ruler => most(&mut style.width, w / 10.0),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use zeile_protocol::{PartState, StyleRule, StyleSheet};

    use super::*;

    fn table(rule: StyleRule) -> StyleTable {
        let sheet = StyleSheet {
            rules: vec![rule],
            ..StyleSheet::default()
        };
        StyleTable::resolve(&[&sheet], &|_| None).0
    }

    #[test]
    fn a_small_window_lowers_what_a_large_one_grants() {
        let rule = StyleRule {
            part: "palette.row".into(),
            state: "selected".into(),
            height: 300,
            size: 40,
            ..StyleRule::default()
        };
        let chosen = Some(PartState::Selected);
        for (window, height, size) in [
            ((f32::INFINITY, f32::INFINITY), 300, 40),
            ((1280.0, 800.0), 300, 40),
            ((320.0, 240.0), 96, 15),
        ] {
            let mut styles = table(rule.clone());
            assert!(into_window(&mut styles, window));
            let row = styles.get(Part::PaletteRow, chosen);
            assert_eq!((row.height, row.size), (Some(height), Some(size)));
            assert_eq!(*styles.get(Part::PaletteRow, None), PartStyle::PLAIN);
        }
    }

    #[test]
    fn a_card_is_neither_wider_than_the_window_nor_a_line() {
        let width = |width, window| {
            let mut styles = table(StyleRule {
                part: "popup".into(),
                width,
                ..StyleRule::default()
            });
            into_window(&mut styles, window);
            styles.get(Part::Completion, None).width
        };
        assert_eq!(width(1200, (640.0, 480.0)), Some(616));
        assert_eq!(width(1, (640.0, 480.0)), Some(160));
        assert_eq!(width(500, (640.0, 480.0)), Some(500));
        assert_eq!(width(500, (100.0, 100.0)), Some(76));
    }

    #[test]
    fn colours_alone_do_not_depend_on_the_window() {
        let mut styles = table(StyleRule {
            part: "button".into(),
            bg: "#ff0000".into(),
            ..StyleRule::default()
        });
        assert!(!into_window(&mut styles, (320.0, 240.0)));
    }
}
