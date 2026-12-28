//! A small picture of the part in the card, for a look that is not on screen: a closed popup, or
//! a row under a pointer that is somewhere else.

use rune::tok::TextStyle;
use rune::{Color, El, Span, el, row, text};
use zeile_protocol::{Part, PartState, PartStyle, Shape};

use super::{colours, small};
use crate::state::UiState;
use crate::style::paint;
use crate::theme::Theme;

/// `part` in `state` on the background of the editor, with a word that says what it is.
pub(super) fn draw(s: &UiState, t: &Theme, part: Part, state: Option<PartState>) -> El {
    let theme = s.theme();
    let style = theme.styles.get(part, state);
    let ground = theme.part(Part::Editor).bg.map_or(theme.bg, paint);
    let drawn = if part == Part::Caret {
        caret(&theme, style, state)
    } else {
        boxed(s, &theme, style, part, state)
    };
    row()
        .key("inspect-style-sample")
        .w_full()
        .h(44.0)
        .px(10.0)
        .gap(10.0)
        .radius(7.0)
        .center_y()
        .shrink_by(0.0)
        .clip_rounded(7.0)
        .fill(ground)
        .border(1.0, t.hairline_strong)
        .label("Sample")
        .child(drawn)
}

/// The colour a part of the text has when no rule gives it one, by its own `$name`.
fn own_colour(part: Part) -> &'static str {
    match part {
        Part::Heading1 | Part::Heading2 | Part::Heading3 | Part::Heading4 => "heading",
        Part::InlineCode => "code_fg",
        Part::Link => "link",
        Part::MarkupDim | Part::Hint => "dim",
        Part::PopupMatch => "accent",
        Part::PopupDetail | Part::Gutter => "muted",
        _ => {
            let id = part.id();
            let name = id.strip_prefix("syntax.");
            name.or_else(|| id.strip_prefix("diagnostic."))
                .unwrap_or("text")
        }
    }
}

fn floats(part: Part) -> bool {
    part == Part::Popup || part.parent() == Some(Part::Popup)
}

fn boxed(
    s: &UiState,
    theme: &Theme,
    style: &PartStyle,
    part: Part,
    state: Option<PartState>,
) -> El {
    let colours = colours(s);
    let named = |name: &str| colours.get(name).map(paint);
    let points = |set: Option<u16>, most: f32| set.map(|n| f32::from(n).min(most));
    let ink = style.fg.map(paint).or_else(|| named(own_colour(part)));
    let ink = ink.unwrap_or(theme.text);
    let mut font = TextStyle::new(
        points(style.size, 26.0).unwrap_or(13.0),
        style.weight.map_or(500.0, f32::from),
    );
    font.italic = style.italic == Some(true);
    let word = "Sample";
    let mut face = text(word).font(font).color(ink).nowrap();
    if style.underline == Some(true) {
        face = face.spans(vec![Span::new(0, word.len()).underline(ink)]);
    }
    // About what the window draws where no rule says otherwise.
    let bare = match state {
        Some(PartState::Selected) => theme.accent_soft,
        Some(PartState::Hover | PartState::Pressed) => theme.raised,
        _ if floats(part) => theme.float,
        _ => Color::TRANSPARENT,
    };
    let line = style.border.map_or(theme.hairline_strong, paint);
    let width = match (style.border_width, style.border) {
        (Some(width), _) => f32::from(width),
        (None, Some(_)) => 1.0,
        (None, None) => 0.0,
    };
    el().px(points(style.pad_x, 48.0).unwrap_or(10.0))
        .h(points(style.height, 40.0).unwrap_or(28.0))
        .radius(points(style.radius, 20.0).unwrap_or(6.0))
        .center()
        .fill(style.bg.map_or(bare, paint))
        .border(width, line)
        .opacity(style.opacity.map_or(1.0, |n| f32::from(n) / 100.0))
        .child(face)
}

fn caret(theme: &Theme, style: &PartStyle, state: Option<PartState>) -> El {
    const TALL: f32 = 20.0;
    let color = style.bg.map_or(theme.caret, paint);
    let built = if state == Some(PartState::Insert) {
        Shape::Bar
    } else {
        Shape::Block
    };
    let shape = style.shape.unwrap_or(built);
    let set = style.width.map(|n| f32::from(n).min(24.0));
    let (w, h) = match shape {
        Shape::Block | Shape::Hollow => (set.unwrap_or(9.0), TALL),
        Shape::Bar => (set.unwrap_or(2.0), TALL),
        Shape::Underline => (9.0, set.unwrap_or(2.0).min(TALL)),
    };
    let caret = el()
        .size(w, h)
        .radius(style.radius.map_or(1.0, f32::from))
        .opacity(style.opacity.map_or(1.0, |n| f32::from(n) / 100.0));
    let caret = if shape == Shape::Hollow {
        caret.border(1.5, color)
    } else {
        caret.fill(color)
    };
    let word = |letters: &'static str| {
        text(letters)
            .font(small(14.0, 450.0).mono())
            .color(theme.text)
            .nowrap()
    };
    row()
        .h(TALL)
        .items_end()
        .child(word("let"))
        .child(caret)
        .child(word("answer"))
}

#[cfg(test)]
mod tests {
    use zeile_protocol::THEME_TOKENS;

    use super::*;

    #[test]
    fn every_part_has_a_colour_of_the_theme() {
        for part in Part::ALL {
            let name = own_colour(*part);
            assert!(THEME_TOKENS.contains(&name), "{}: {name}", part.id());
        }
        assert_eq!(own_colour(Part::SyntaxKeyword), "keyword");
        assert_eq!(own_colour(Part::Warning), "warning");
    }
}
