//! Style layers applied to the theme, once per change.
//!
//! [`themed`] folds the tokens of every layer into the palette and resolves the rules into a
//! [`StyleTable`] that [`Theme`] carries. A view draws its built-in look first and then calls
//! [`Dress::dress`] with the part's style, which only touches what a rule sets.

use std::borrow::Cow;
use std::rc::Rc;

use rune::tok::TextStyle;
use rune::{Color, El};
use zeile_protocol::{
    Face, Part, PartState, PartStyle, Rgba, StyleSheet, StyleTable, THEME_BASE_TOKENS,
    THEME_TOKENS, TokenTable,
};

use crate::host::StyleStack;
use crate::parts::{PartMark, PartTag};
use crate::theme::{Theme, ThemePalette, lin, mix};

/// `color` for Rune.
pub(crate) fn paint(color: Rgba) -> Color {
    lin(color.rgb()).alpha(f32::from(color.a) / 255.0)
}

/// The theme with every style layer applied, where the window has room for all of it.
#[cfg(test)]
pub(crate) fn themed(base: &ThemePalette, stack: StyleStack<'_>) -> Theme {
    themed_for(base, stack, (f32::INFINITY, f32::INFINITY))
}

/// The theme with every style layer applied, for a `window` of that size.
pub(crate) fn themed_for(base: &ThemePalette, stack: StyleStack<'_>, window: (f32, f32)) -> Theme {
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
    let (mut styles, _) = StyleTable::resolve(&layers, &color);
    let sized = crate::fit::into_window(&mut styles, window);
    let mut theme = Theme::from_palette(&palette);
    theme.base_caret = lin(base.caret);
    theme.caret_tokens_touched = ["caret", "bg", "active_row", "accent_soft"]
        .iter()
        .any(|name| tokens.get(name).is_some());
    theme.styles = Rc::new(styles);
    theme.sized = sized;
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

/// Every colour a rule can name, with what the layers make of it. For the inspector: it is
/// worked out anew each time, while drawing reads the finished [`Theme`].
pub(crate) struct Colours {
    tokens: TokenTable,
    palette: ThemePalette,
}

impl Colours {
    pub(crate) fn of(base: &ThemePalette, stack: StyleStack<'_>) -> Self {
        let layers: Vec<&StyleSheet> = stack.layers.iter().map(|l| &*l.sheet).collect();
        let original = |name: &str| base.token(name).map(Rgba::from_rgb);
        let (tokens, _) = TokenTable::resolve(&layers, &original);
        let palette = recolored(base, &tokens);
        Self { tokens, palette }
    }

    /// The colour a rule gets for `$name`.
    pub(crate) fn get(&self, name: &str) -> Option<Rgba> {
        let held = self.tokens.get(name);
        held.or_else(|| self.palette.token(name).map(Rgba::from_rgb))
    }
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

    /// Everything a control needs to wear the style of `part`, in `state` or at rest.
    pub(crate) fn look(&self, part: Part, state: Option<PartState>) -> Look {
        let mark = Some(PartMark { part, state });
        if !self.styles.touches(part) {
            return Look {
                mark,
                ..Look::PLAIN
            };
        }
        Look {
            mark,
            ..self.look_as(part, *self.styles.get(part, state))
        }
    }

    /// [`Self::look`] of something that is chosen while `on`.
    pub(crate) fn look_on(&self, part: Part, on: bool) -> Look {
        self.look(part, on.then_some(PartState::Selected))
    }

    /// The look of a row in a panel or in one of Zeile's own views. A `panel.row` that only
    /// sets a background is written for a panel, so it takes the panel's text colour along.
    pub(crate) fn row_look(&self, on: bool) -> Look {
        let mut look = self.look_on(self.row_part, on);
        let ink = self.part(Part::Panel).fg;
        for state in [&mut look.now, &mut look.hover, &mut look.press] {
            if state.bg.is_some() {
                state.fg = state.fg.or(ink);
            }
        }
        look
    }

    /// This theme for what a plugin draws in the popup `surface`. The card has the background,
    /// the border and the text colour already, and a row is a row of that popup.
    pub(crate) fn in_popup(&self, surface: &str) -> Self {
        let mut t = self.clone();
        t.row_part = match surface {
            "completion" => Part::CompletionRow,
            "which_key" => Part::WhichKeyRow,
            "command_palette" => Part::PaletteRow,
            "context_menu" => Part::ContextMenuRow,
            _ => Part::PopupRow,
        };
        if t.styles.touches(Part::Panel) {
            Rc::make_mut(&mut t.styles).clear(Part::Panel);
        }
        t
    }

    /// The look of the chosen `part` in a window without the keyboard: what its `inactive`
    /// rules say, over its `selected` look.
    pub(crate) fn look_away(&self, part: Part) -> Look {
        let state = Some(PartState::Inactive);
        let mark = Some(PartMark { part, state });
        if !self.styles.touches(part) {
            return Look {
                mark,
                ..Look::PLAIN
            };
        }
        let selected = self.part_in(part, PartState::Selected);
        let away = self.part_in(part, PartState::Inactive);
        Look {
            mark,
            ..self.look_as(part, over(selected, self.part(part), away))
        }
    }

    fn look_as(&self, part: Part, now: PartStyle) -> Look {
        let rest = self.part(part);
        // What the state it is in says stays under the pointer.
        let hover = over(self.part_in(part, PartState::Hover), rest, &now);
        Look {
            touched: true,
            mark: None,
            now,
            hover,
            press: over(&hover, rest, self.part_in(part, PartState::Pressed)),
            line: self.hairline_strong,
        }
    }

    /// This theme for what sits inside `style`. Neutral text and icons take its text colour.
    /// With a background of its own too, the quiet fills become a tint of that text, so they
    /// stay readable on it. Colours with a meaning keep it. With only a background, the text
    /// keeps its colour as far as it can be read there.
    pub(crate) fn inside(&self, style: &PartStyle) -> Cow<'_, Self> {
        // What the text lies on, with whatever a translucent background lets through.
        let solid = style.bg.filter(|bg| bg.a > 0).map(|bg| {
            let bg = paint(bg);
            let through = |top: f32, under: f32| under + (top - under) * bg.a;
            Color {
                r: through(bg.r, self.ground.r),
                g: through(bg.g, self.ground.g),
                b: through(bg.b, self.ground.b),
                a: 1.0,
            }
        });
        if style.fg.is_none() && solid.is_none() {
            return Cow::Borrowed(self);
        }
        let mut t = self.clone();
        let ink = style.fg.map_or(self.text, paint);
        t.ground = solid.unwrap_or(self.ground);
        if style.fg.is_some() {
            (t.text, t.muted, t.text_inactive) = (ink, ink, ink);
            t.dim = ink.alpha(ink.a * 0.7);
            if style.bg.is_some() {
                let tint = |strength: f32| ink.alpha(ink.a * strength);
                (t.bg, t.surface_alt, t.active_row) = (tint(0.07), tint(0.1), tint(0.1));
                (t.raised, t.float) = (tint(0.13), tint(0.19));
            }
        } else if let Some(bg) = solid {
            for tone in [&mut t.text, &mut t.muted, &mut t.text_inactive, &mut t.dim] {
                *tone = legible(*tone, bg, ink);
            }
        }
        if let Some(bg) = solid {
            for tone in [
                &mut t.success,
                &mut t.warning,
                &mut t.error,
                &mut t.info,
                &mut t.accent,
                &mut t.number,
                &mut t.function,
                &mut t.string,
                &mut t.type_,
                &mut t.keyword,
            ] {
                *tone = legible(*tone, bg, ink);
            }
        }
        Cow::Owned(t)
    }
}

/// `tone`, moved toward the text colour `ink` until a sign in it can be told from `bg`, or
/// toward white or black when the text itself is hard to read there.
fn legible(tone: Color, bg: Color, ink: Color) -> Color {
    const ENOUGH: f32 = 3.0;
    let light = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
    let apart = |c: Color| {
        let (a, b) = (light(c), light(bg));
        a.max(b) / a.min(b)
    };
    if apart(tone) >= ENOUGH {
        return tone;
    }
    let end = if apart(ink) >= ENOUGH {
        [ink.r, ink.g, ink.b]
    } else if light(bg) < 0.18 {
        [1.0; 3]
    } else {
        [0.0; 3]
    };
    let toward = |by: f32| Color {
        r: tone.r + (end[0] - tone.r) * by,
        g: tone.g + (end[1] - tone.g) * by,
        b: tone.b + (end[2] - tone.b) * by,
        a: tone.a,
    };
    (1..=10)
        .map(|step| toward(step as f32 / 10.0))
        .find(|c| apart(*c) >= ENOUGH)
        .unwrap_or_else(|| toward(1.0))
}

/// `top` wherever it differs from `rest`, and `under` everywhere else.
fn over(under: &PartStyle, rest: &PartStyle, top: &PartStyle) -> PartStyle {
    macro_rules! pick {
        ($($field:ident),+ $(,)?) => {
            PartStyle {
                $($field: if top.$field == rest.$field { under.$field } else { top.$field },)+
            }
        };
    }
    pick!(
        fg,
        bg,
        border,
        border_width,
        radius,
        pad_x,
        pad_y,
        gap,
        width,
        height,
        size,
        weight,
        italic,
        underline,
        opacity,
        spacing,
        shape,
        motion_ms,
    )
}

/// The finished style of one control: how it looks now, under the pointer and pressed.
///
/// Rune paints hover and press without a new layout, so those two change colours, the border
/// colour and the radius. The sizes of a hover rule go through [`crate::swell`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Look {
    touched: bool,
    /// What wears it, for the inspector.
    mark: Option<PartMark>,
    now: PartStyle,
    hover: PartStyle,
    press: PartStyle,
    /// The border colour of a rule that only sets a width.
    line: Color,
}

impl Look {
    const PLAIN: Self = Self {
        touched: false,
        mark: None,
        now: PartStyle::PLAIN,
        hover: PartStyle::PLAIN,
        press: PartStyle::PLAIN,
        line: Color::TRANSPARENT,
    };

    pub(crate) const fn now(&self) -> &PartStyle {
        &self.now
    }

    /// `tone` where text in it lies on the background a rule paints. `t` is the theme inside
    /// this control ([`Theme::inside`]). It is for the colours that one leaves alone because
    /// they also fill marks, such as the caret's.
    pub(crate) fn sign(&self, t: &Theme, tone: Color) -> Color {
        if self.now.bg.is_none() {
            return tone;
        }
        legible(tone, t.ground, t.text)
    }

    /// `font` with the size, weight and slant a rule sets.
    pub(crate) fn font(&self, mut font: TextStyle) -> TextStyle {
        font.size = self.now.size.map_or(font.size, f32::from);
        font.weight = self.now.weight.map_or(font.weight, f32::from);
        font.italic = self.now.italic.unwrap_or(font.italic);
        font
    }

    /// `height`, or more when a rule makes the text too large for it.
    pub(crate) fn fit(&self, height: f32) -> f32 {
        let text = self.now.size.map_or(0.0, |s| (f32::from(s) * 1.4).ceil());
        height.max(text)
    }

    /// For a button that only holds an icon: it stays square and its icon centred.
    pub(crate) const fn square(mut self) -> Self {
        (self.now.width, self.now.pad_x) = (self.now.height, None);
        (self.hover.width, self.hover.pad_x) = (self.hover.height, None);
        self
    }

    /// Whether this control grows under the pointer.
    pub(crate) fn swells(&self) -> bool {
        self.touched && crate::swell::larger(&self.now, &self.hover).is_some()
    }

    /// How wide and tall a square button around an icon of `icon` points is, `built` points
    /// without a rule. A thick border lies beside the icon.
    pub(crate) fn side(&self, built: f32, icon: f32) -> f32 {
        let border = self.now.border_width.map_or(0.0, f32::from);
        let height = self.now.height.map_or(built, f32::from);
        height.max(icon + 2.0 + 2.0 * border)
    }

    /// For a button that only holds an icon of `icon` points: `side` points wide and tall, with
    /// a border that leaves the icon its place.
    pub(crate) fn tile(mut self, side: f32, icon: f32) -> Self {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = |points: f32| points.max(0.0) as u16;
        self.now.width = Some(whole(side));
        self.now.height = self.now.width;
        self.now.pad_x = None;
        let border = whole((side - icon) / 2.0);
        self.now.border_width = self.now.border_width.map(|w| w.min(border));
        self
    }

    /// Whether no rule changes this control.
    pub(crate) fn is_plain(&self) -> bool {
        !self.touched && self.now == PartStyle::PLAIN
    }

    /// The least height of a bar that holds this control with a little air around it, or 0
    /// when no rule can make it taller than built. What the control holds is `content` points
    /// tall as built.
    /// It counts the size under the pointer, so the bar stays as it is when the pointer comes.
    pub(crate) fn room(&self, content: f32) -> f32 {
        const AIR: f32 = 4.0;
        let largest = crate::swell::larger(&self.now, &self.hover).unwrap_or(self.now);
        let border = largest.border_width.unwrap_or(0);
        if border == 0 && largest.size.is_none() && largest.height.is_none() {
            return 0.0;
        }
        let around = self.fit(content) + 2.0 * f32::from(border);
        around.max(largest.height.map_or(0.0, f32::from)) + AIR
    }

    /// How much wider than built a rule makes a control with `chars` letters of `size` points,
    /// `pad` points of padding at each side and `gaps` gaps of `gap` points.
    pub(crate) fn wider(&self, chars: usize, size: f32, pad: f32, gaps: usize, gap: f32) -> f32 {
        let grown = |set: Option<u16>, built: f32| set.map_or(0.0, |v| f32::from(v) - built);
        let letters = grown(self.now.size, size) * 0.56 * chars as f32;
        let around = 2.0 * (grown(self.now.pad_x, pad) + grown(self.now.border_width, 0.0));
        (letters + around + grown(self.now.gap, gap) * gaps as f32).max(0.0)
    }

    /// Only the frame of this look and its colours, for a card that keeps its own size.
    pub(crate) const fn frame(mut self) -> Self {
        (self.now.width, self.now.gap) = (None, None);
        (self.now.pad_x, self.now.pad_y) = (None, None);
        (self.hover.width, self.hover.gap) = (None, None);
        (self.hover.pad_x, self.hover.pad_y) = (None, None);
        self
    }

    /// Only the shape of this look, for a control whose colours show something themselves.
    pub(crate) const fn shape_only(mut self) -> Self {
        (self.now.fg, self.now.bg) = (None, None);
        (self.hover.fg, self.hover.bg) = (None, None);
        (self.press.fg, self.press.bg) = (None, None);
        self
    }

    /// Only what this look says about text: the box stays as built.
    pub(crate) fn text_only(self) -> Self {
        let text = PartStyle {
            size: self.now.size,
            weight: self.now.weight,
            italic: self.now.italic,
            ..PartStyle::PLAIN
        };
        Self {
            now: text,
            ..Self::PLAIN
        }
    }

    /// This look in a bar or panel whose own text has another size, weight or slant.
    pub(crate) fn within(mut self, bar: &PartStyle) -> Self {
        self.now.size = self.now.size.or(bar.size);
        self.now.weight = self.now.weight.or(bar.weight);
        self.now.italic = self.now.italic.or(bar.italic);
        self
    }
}

/// Puts a [`Look`] on a control and on what it holds.
pub(crate) trait Wear: Sized {
    /// The box, with its hover and press looks.
    fn wear(self, look: &Look) -> Self;
    /// Text or an icon inside that box.
    fn ink(self, look: &Look) -> Self;
    /// [`Wear::ink`], unless a plugin chose `face` to say good, bad, added or removed. On a
    /// background of the rule's own that colour could vanish, so there the rule's text wins.
    fn ink_face(self, look: &Look, face: Face) -> Self {
        match face {
            Face::Success | Face::Warning | Face::Error | Face::DiffAdd | Face::DiffDel
                if look.now.bg.is_none() =>
            {
                self
            }
            _ => self.ink(look),
        }
    }
    /// `height` points tall as built. With a rule for `look` that is only the least it takes,
    /// so larger text, padding and borders make the control grow instead of being cut.
    fn tall(self, height: f32, look: &Look) -> Self;
    /// Lets a row of controls that wear `look` use more lines when they no longer fit in one.
    fn wrap_for(self, look: &Look) -> Self;
    /// Another border over the one of a look, for a chosen card that keeps its sign.
    fn worn_border(self, border: Option<(f32, Color)>) -> Self;
    /// A bar whose border is one line on `sides`.
    fn wear_bar(self, style: &PartStyle, sides: [f32; 4], line: Color) -> Self;
}

impl Wear for El {
    fn wear(mut self, look: &Look) -> Self {
        if let Some(mark) = look.mark {
            self = self.part_tag(mark.part, mark.state);
        }
        if !look.touched {
            return self;
        }
        let Look { hover, press, .. } = look;
        let (this, now) = crate::swell::swollen(self, &look.now, hover);
        // A height is the least a control takes: what it holds is never cut off.
        let free = PartStyle {
            height: None,
            ..now
        };
        let mut e = this.dress(&free);
        if let Some(height) = now.height {
            e = e.h_fit().min_h(f32::from(height));
        }
        if let Some(width @ 1..) = now.border_width {
            if now.border.is_none() {
                e = e.border(f32::from(width), look.line);
            }
            // The text starts inside a thick border, not under it.
            e = e.border_layout();
        }
        if hover.fg != now.fg {
            e = e.hover_group_pointer();
        }
        if let Some(color) = hover.bg {
            e = e.hover_fill(paint(color));
        }
        if let Some(color) = hover.border {
            // A border that only shows under the pointer needs its width at rest.
            if let (Some(width), None, None) = (hover.border_width, now.border_width, now.border) {
                e = e.border(f32::from(width), Color::TRANSPARENT);
            }
            e = e.hover_border(paint(color));
        }
        if let Some(radius) = hover.radius {
            e = e.hover_radius(f32::from(radius));
        }
        if let Some(color) = press.bg {
            e = e.press_fill(paint(color));
        }
        if let Some(color) = press.border {
            e = e.press_border(paint(color));
        }
        if let Some(color) = press.fg.filter(|_| press.fg != hover.fg) {
            e = e.press_color(paint(color));
        }
        e
    }

    fn ink(mut self, look: &Look) -> Self {
        if let Some(color) = look.now.fg {
            self = self.color(paint(color));
        }
        if let Some(color) = look.hover.fg.filter(|_| look.hover.fg != look.now.fg) {
            self = self.group_color(paint(color));
        }
        self
    }

    fn tall(self, height: f32, look: &Look) -> Self {
        if look.is_plain() {
            self.h(height)
        } else {
            self.h_fit().min_h(height)
        }
    }

    fn wrap_for(self, look: &Look) -> Self {
        if look.is_plain() {
            self
        } else {
            self.flex_wrap()
        }
    }

    fn worn_border(self, border: Option<(f32, Color)>) -> Self {
        match border {
            Some((width, color)) => self.border(width, color),
            None => self,
        }
    }

    fn wear_bar(self, style: &PartStyle, sides: [f32; 4], line: Color) -> Self {
        let width = style.border_width.map_or(1.0, f32::from);
        let line = style.border.map_or(line, paint);
        let frame = PartStyle {
            border: None,
            border_width: None,
            // [`crate::metrics::Bars`] counts it with what the bar holds.
            height: None,
            ..*style
        };
        let bar = self
            .border_sides(sides.map(|side| side * width), line)
            .dress(&frame);
        // What a bar holds lies beside a thick line, not on it.
        if style.border_width.is_some() {
            bar.border_layout()
        } else {
            bar
        }
    }
}

/// Puts a style over an element's built-in look.
pub(crate) trait Dress: Sized {
    /// Apply everything `style` sets for a box. What it leaves alone stays as built. Size,
    /// weight, slant, letter spacing, shape and motion belong to the text or the caret inside.
    fn dress(self, style: &PartStyle) -> Self;
    /// [`Self::dress`] with the height as the least it takes: larger text and borders make it
    /// grow.
    fn least(self, style: &PartStyle) -> Self;
}

impl Dress for El {
    fn least(self, style: &PartStyle) -> Self {
        let e = self.dress(&PartStyle {
            height: None,
            ..*style
        });
        match style.height {
            Some(height) => e.min_h(f32::from(height)),
            None => e,
        }
    }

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
    fn signs_stay_legible_on_any_painted_bar() {
        let light = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
        for palette in [ThemePalette::dark(), ThemePalette::light()] {
            let t = Theme::from_palette(&palette);
            for bg in [
                "#1d7874", "#ffffff", "#000000", "#e4572e", "#808080", "#ffd9b8",
            ] {
                let bar = PartStyle {
                    bg: Rgba::parse(bg),
                    fg: Rgba::parse("#ffffff"),
                    ..PartStyle::PLAIN
                };
                let inside = t.inside(&bar);
                let under = light(paint(bar.bg.unwrap()));
                for tone in [inside.success, inside.warning, inside.error, inside.number] {
                    let (a, b) = (light(tone).max(under), light(tone).min(under));
                    assert!(a / b >= 3.0, "{bg}: {tone:?}");
                }
            }
            // Without a background of its own a bar keeps every colour with a meaning.
            let text_only = PartStyle {
                fg: Rgba::parse("#ffffff"),
                ..PartStyle::PLAIN
            };
            assert_eq!(t.inside(&text_only).success, t.success);
        }
    }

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
