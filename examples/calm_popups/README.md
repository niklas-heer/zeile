# Calm Popups

A [Zeile](https://zeile.nheer.io/) plugin that draws two popups its own way. It is written in Morrow, Zeile's plugin language, and is a small starting point for popups of your own.

- **The completion list** shows the detail of the chosen suggestion only, and says where you are, such as `16 of 40`.
- **The key hints** put the keys that open more keys first, in three columns.

Zeile keeps the keyboard, the filter and what a choice does. If the plugin fails or takes too long, you see the built-in popup.

## Install

Run this from the extracted archive or the repository root.

```sh
zeile plugin install ./examples/calm_popups
```

Then name it in `~/.config/zeile/config.mr`:

```morrow
plugins: ["calm_popups"],
replacements: [
    "completion": "calm_popups",
    "which_key": "calm_popups",
],
```

It needs no permissions, because it only sees what the popup shows. Zeile still asks you once whether it may run, and lists "No access".

## Make your own

Export one pure function. `data.surface` says which popup it is, and `data.items` holds the visible rows.

```morrow
pub pure fn popup(data: editor.PopupData) -> editor.UiDocument
```

A row that can be clicked has the action `editor.popup_pick(index)`. The popups are `completion`, `hover`, `which_key`, `command_palette`, `command_line`, `prompt`, `context_menu` and `toasts`.

## Limits

- `popup` may not call the editor, and has 30,000 fuel and one millisecond for each popup.
- It gets at most 32 rows at a time. Zeile says how many keys are left out below the hints.
- A popup cannot hold a text field, a slider, a split or a drawing.

## Develop

Run both checks from this directory.

```sh
zeile plugin check src/calm_popups.mr
zeile plugin test src/calm_popups.mr
```
