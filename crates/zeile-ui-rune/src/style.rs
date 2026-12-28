//! Style layers applied to the theme, once per change.
//!
//! [`themed`] folds the tokens of every layer into the palette and resolves the rules into a
//! [`StyleTable`] that [`Theme`] carries. A view draws its built-in look first and then calls
//! [`Dress::dress`] with the part's style, which only touches what a rule sets.

// Views take this up one by one.
#![allow(dead_code)]

use std::rc::Rc;

use rune::{Color, El};
use zeile_protocol::{
    Part, PartState, PartStyle, Rgba, StyleSheet, StyleTable, THEME_BASE_TOKENS, THEME_TOKENS,
    TokenTable,
};

use crate::host::StyleStack;
use crate::theme::{Theme, ThemePalette, lin, mix};

/// `color` for Rune.
pub(crate) fn paint(color: Rgba) -> Color {
    lin(color.rgb()).alpha(f32::from(color.a) / 255.0)
}

/// The theme with every style layer applied.
pub(crate) fn themed(base: &ThemePalette, stack: StyleStack<'_>) -> Theme {
    if stack.layers.is_empty() {
        return Theme::from_palette(base);
    }
    let layers: Vec<&StyleSheet> = stack.layers.iter().map(|l| &*l.sheet).collect();
    let original = |name: &str| base.token(name).map(Rgba::from_rgb);
    let (tokens, _) = TokenTable::resolve(&layers, &original);
    let palette = recolored(base, &tokens);
    let color = |name: &str| {
        tokens
            .get(name)
            .or_else(|| palette.token(name).map(Rgba::from_rgb))
    };
    let (styles, _) = StyleTable::resolve(&layers, &color);
    let mut theme = Theme::from_palette(&palette);
    theme.base_caret = lin(base.caret);
    theme.caret_tokens_touched = ["caret", "bg", "active_row", "accent_soft"]
        .iter()
        .any(|name| tokens.get(name).is_some());
    theme.styles = Rc::new(styles);
    theme.bake_styles();
    theme
}

/// `base` with the tokens a sheet names. Changing one of a theme's own colours derives the
/// others again; the ones a sheet names win over that.
fn recolored(base: &ThemePalette, tokens: &TokenTable) -> ThemePalette {
    let mut palette = *base;
    // A palette has no alpha, so a translucent colour is laid over the canvas.
    let set = |palette: &mut ThemePalette, name: &str| {
        let Some(color) = tokens.get(name) else {
            return false;
        };
        let solid = mix(palette.bg, color.rgb(), f32::from(color.a) / 255.0);
        palette.token_mut(name).is_some_and(|slot| {
            let changed = *slot != solid;
            *slot = solid;
            changed
        })
    };
    let (own, derived) = THEME_TOKENS.split_at(THEME_BASE_TOKENS);
    let mut changed = false;
    for name in own {
        changed |= set(&mut palette, name);
    }
    if changed {
        palette.derive_aids();
    }
    for name in derived {
        set(&mut palette, name);
    }
    palette
}

impl Theme {
    /// The style of `part` at rest.
    pub(crate) fn part(&self, part: Part) -> &PartStyle {
        self.styles.get(part, None)
    }

    /// The style of `part` in `state`.
    pub(crate) fn part_in(&self, part: Part, state: PartState) -> &PartStyle {
        self.styles.get(part, Some(state))
    }

    /// The style of `part`, in `state` while `on`.
    pub(crate) fn part_when(&self, part: Part, state: PartState, on: bool) -> &PartStyle {
        self.styles.get(part, on.then_some(state))
    }
}

/// Puts a style over an element's built-in look.
pub(crate) trait Dress: Sized {
    /// Apply everything `style` sets for a box. What it leaves alone stays as built. Size,
    /// weight, slant, letter spacing, shape and motion belong to the text or the caret inside.
    fn dress(self, style: &PartStyle) -> Self;
}

impl Dress for El {
    fn dress(mut self, style: &PartStyle) -> Self {
        // The common case, tested first: nobody restyled this part.
        if *style == PartStyle::PLAIN {
            return self;
        }
        let points = f32::from;
        if let Some(color) = style.fg {
            self = self.color(paint(color));
        }
        if let Some(color) = style.bg {
            self = self.fill(paint(color));
        }
        // A width without a colour keeps the text's own colour, so the border still shows.
        match (style.border_width.map(points), style.border.map(paint)) {
            (Some(width), Some(color)) => self = self.border(width, color),
            (None, Some(color)) => self = self.border(1.0, color),
            (Some(0.0), None) => self = self.border(0.0, Color::BLACK.alpha(0.0)),
            _ => {}
        }
        if let Some(radius) = style.radius {
            self = self.radius(points(radius));
        }
        if let Some(pad) = style.pad_x {
            self = self.px(points(pad));
        }
        if let Some(pad) = style.pad_y {
            self = self.py(points(pad));
        }
        if let Some(gap) = style.gap {
            self = self.gap(points(gap));
        }
        if let Some(width) = style.width {
            self = self.w(points(width));
        }
        if let Some(height) = style.height {
            self = self.h(points(height));
        }
        if let Some(percent) = style.opacity {
            self = self.opacity(f32::from(percent) / 100.0);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::host::{StyleLayer, StyleOwner};
    use zeile_protocol::StyleRule;

    #[test]
    fn a_token_recolours_what_derives_from_it_and_the_rest_stays() {
        let base = ThemePalette::dark();
        let sheet = StyleSheet {
            tokens: [("accent", "#ff0000"), ("guide", "$accent")]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
            rules: vec![StyleRule {
                part: "completion.row".into(),
                state: "selected".into(),
                bg: "$accent".into(),
                ..StyleRule::default()
            }],
        };
        let layers = [StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet),
        }];
        let theme = themed(
            &base,
            StyleStack {
                rev: 1,
                layers: &layers,
            },
        );
        let plain = themed(&base, StyleStack::default());
        assert_eq!(theme.accent, lin(0x00ff_0000));
        assert_eq!(theme.guide, theme.accent);
        assert_ne!(theme.accent_soft, plain.accent_soft);
        assert_eq!(theme.text, plain.text);
        let row = theme.part_in(Part::CompletionRow, PartState::Selected);
        assert_eq!(row.bg.map(paint), Some(theme.accent));
        assert_eq!(*plain.part(Part::CompletionRow), PartStyle::PLAIN);
    }

    #[test]
    fn every_theme_token_is_a_palette_colour() {
        let mut palette = ThemePalette::dark();
        for name in THEME_TOKENS {
            assert!(palette.token_mut(name).is_some(), "{name}");
        }
    }
}
