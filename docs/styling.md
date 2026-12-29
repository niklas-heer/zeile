# Restyle any part of Zeile

You can change the look of almost everything in the window: the caret, the line numbers, one kind of word in your code, a tab, the completion list. You write small rules, and the change shows at once. The same rule works in a live session, in `config.mr`, in a theme and in a plugin.

## Try it in an open window

Press `Ctrl+Shift+I` (`Cmd+Shift+I` on a Mac), then `S`, and click something. A card shows what you can change about that part. Drag a number or pick a colour. Press `/` to find a part that is not on screen, and `C` to change a colour like `$accent` everywhere. The [inspector guide](inspect.md#change-how-a-part-looks) describes the card.

From a terminal in your project's folder:

```sh
zeile live style editor.caret:insert shape=bar width=3
zeile live style '$accent' '#ff8800'
```

Zeile asks you before the first change. Take back one property with `null`, as in `zeile live style editor.caret:insert width=null`. Undo a change with **Undo** in the bar at the bottom. **Keep** writes your changes to `config.mr`.

## Write it in config.mr

```morrow
import editor

pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        style: editor.StyleSheet(
            tokens: ["accent": "#ff8800", "quiet": "$text/50"],
            rules: [
                editor.StyleRule(part: "editor.caret", state: "insert", shape: "bar", width: 3),
                editor.StyleRule(part: "syntax.comment", fg: "$quiet", italic: 0),
                editor.StyleRule(part: "completion.row", state: "selected", bg: "$accent/30", radius: 8),
            ],
        ),
    )
}
```

Run `zeile --scene clay` to see a [whole window restyled](../examples/clay/config.mr) this way.

A rule names a part and only what changes. Everything else stays as it is.

## Parts and states

`zeile live api style` lists all parts, what you can change about each, and its states. You need no open window and no permission for it. A few examples:

| Part | What it is | States |
| --- | --- | --- |
| `editor.caret` | The caret | `normal`, `insert`, `select`, `inactive` |
| `editor.gutter` | The line numbers | `selected` for the current line, `inactive` |
| `editor.text` | Space beside the code and between letters | |
| `syntax.keyword`, `syntax.comment`, … | Words in your code | |
| `status`, `status.mode` | The status line and the mode name in it | The modes, for `status.mode` |
| `tabs.tab` | One tab | `hover`, `pressed`, `selected`, `inactive` |
| `popup`, `popup.row` | Every floating card and its rows | `hover`, `pressed`, `selected` |
| `completion`, `palette`, `hover`, `which_key` | One kind of card. It starts from `popup`. | |

`inactive` means that another window in the split has the keyboard.

If you name a part, a state or a property that does not exist, Zeile refuses the change and says which names fit. For a part it names the closest ones.

### Sizes

- A `height` is the least a part takes. Larger text, wide padding and thick borders make it grow, so nothing in it is cut.
- A thick `border_width` takes room of its own. The text starts beside it.
- Bars, headers and rows of buttons grow with what they hold. If the buttons no longer fit side by side, they use more lines. The toolbar stays on one line: it leaves out names first and then makes its buttons smaller.
- A list scrolls when its rows are taller than the window allows. The chosen row stays in sight.
- A small window lowers large values, so there is still room for the rest. Text gets at most 1/16 of the height of the window, a button 1/10 and a row of the palette 4/10. A card is never wider than the window.
- The columns of key hints grow with their text. Set `width` on `which_key.row` if you want them wider or narrower.

### Sizes under the pointer

A `hover` rule can make a button, a tab, a row or a text field larger while the pointer is on it:

```morrow
editor.StyleRule(part: "button", state: "hover", height: 34, pad_x: 14)
```

- You can set `height`, `width`, `pad_x`, `gap` and `border_width`, as far as the part has them. `size`, `weight` and `italic` stay as they are at rest, so the text does not move under the pointer.
- A part only grows. A smaller value than at rest changes nothing, because the part would slip away from the pointer.
- The toolbar, the tab strip and the status line keep room for the larger size all the time, so the text below them never jumps. In a panel or a list, what comes after the part moves.
- If a button grows so much that it has to move to the next line, away from the pointer, it goes back and stays small until you point at it again.
- The chosen row of a list, the rows in a long list of Agent Studio and the line between two splits keep their size.
- A `pressed` rule changes colours, the border colour and the radius. A size in it does nothing, so your click always lands on what you pressed.

## Colours

Write a colour as `#RRGGBB`, or `#RRGGBBAA` with its opacity. `$accent` is a colour of the active theme, and `$accent/40` is the same colour at 40 % opacity. Rules with `$` names fit any theme.

Under `tokens` you can do two things:

- Give a theme colour another value. `"accent": "#ff8800"` recolours everything that uses the accent.
- Name a colour of your own and use it in several rules.

You can do both in the inspector as well. **Keep** writes the colours to `tokens` in `config.mr`. The inspector can also [remove](inspect.md#remove-something-from-configmr) a colour, a rule or one property from there.

## Which rule wins

1. A rule for a state wins over one for the part at rest. A rule for `completion.row` wins over one for `popup.row`.
2. After that, the later layer wins: the theme, `config.mr`, plugins as `config.mr` lists them, live sessions, and last what you change in the inspector.
3. Within one sheet, the later rule wins.

The inspector shows the winner for each value and crosses out the rest.

## In a theme or a plugin

A theme can carry a style beside its colours:

```morrow
pub pure fn theme() -> editor.ThemeDef {
    editor.ThemeDef(
        name: "paper",
        is_light: true,
        bg: "#fbf7ee",
        fg: "#2b2a27",
        style: editor.StyleSheet(rules: [editor.StyleRule(part: "editor.caret", shape: "underline")]),
    )
}
```

A plugin puts its sheet into `style` of its [`extensions()`](programming.md). It counts while the plugin runs. Zeile does not ask you about styles, because they cannot read or change anything.

## Limits

- One sheet holds up to 256 rules and 128 named colours.
- The caret always stays visible. If its colour is too close to the background, Zeile uses the caret colour of the theme.
- On a bar or panel you paint, Zeile adjusts the colours of warnings, errors and change counts if they would be hard to see.
- Questions about permissions, unsaved changes and live sessions always use the plain theme, so no style can hide them. The same goes for what an agent asks in Agent Studio, a file that changed on disk, changes you are about to discard in Git, the **End** button of the live bar when it asks, and notices with a button that can lose work.
- These questions also stay inside the window. When a style or a small window leaves no room for what an agent asks, or for the question before a discard, it opens over the window instead. An agent gets your approval only after all of its command or path was in sight, and while nothing covers it.
- `Ctrl+Alt+Escape` takes back the styles of all plugins and live sessions. Press it again to bring them back. The style in `config.mr` stays.
