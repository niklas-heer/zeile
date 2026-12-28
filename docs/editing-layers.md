# Build an editing layer in Morrow

A plugin can give Zeile a new way to edit. It declares a key layer, also called a plugin mode, and the keys in that layer run the plugin's own commands. A layer can bind single keys, named keys such as `ret` and multi-key chords such as `m s`. It can also capture every key it does not bind, so typing reaches the plugin as data instead of editing the buffer.

The [Seek & Surround example](../examples/modal_layer/) is a complete layer built this way. Read the [programming guide](programming.md) first if you have not written a plugin yet, and the [motions guide](motions.md) for the functions that read and change selections.

## Declare the layer

A plugin declares its layer in the pure `extensions()` export. Every field below belongs to `editor.Extensions`.

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["seek": "Seek to a typed character", "wrap": "Surround with a typed pair"],
        mode: "Seek",
        mode_keys: ["f": "seek", "m s": "wrap", "ret": "collapse"],
        mode_typing: "key.typed",
        mode_exit: "layer.exit",
    )
}
```

| Field | What it does |
| --- | --- |
| `mode` | The layer's name. The status line shows it while the layer is on. |
| `mode_keys` | Bindings from keys to actions. Up to 128. |
| `mode_typing` | Optional. The action that receives every key the layer does not bind. |
| `mode_exit` | Optional. The action Zeile runs when the user leaves the layer. |

The user turns the layer on with `:plugin-mode NAME`, the palette entry `NAME · Toggle MODE mode`, or a binding such as `"space i s": "plugin_mode:NAME"` in `config.mr`. The layer belongs to the buffer it started in. It applies only in the resting mode (Normal in the Helix and Neovim presets), so Insert mode keeps typing into the buffer.

## Keys and chords

Keys use Helix notation: `a`, `A`, `A-j`, `S-tab`, `ret`, `tab`, `backspace`, `del`, arrows, `home`, `end`, `pageup` and `pagedown`. Separate keys with spaces to bind a chord. `"m s"` runs when the user presses `m` and then `s`.

- After the first key of a chord, the status line shows the keys typed so far, for example `Seek · m …`.
- A key that does not continue the chord ends it. That key does nothing else, so it cannot reach the buffer by accident.
- `Escape` cancels a chord that is waiting. Pressed again, it leaves the layer.
- A Ctrl or Super key cancels a waiting chord and goes to the editor as usual.

Zeile refuses to start a layer whose bindings break these rules, and says why in the status line:

- `Escape` and every Ctrl or Super key are reserved for the editor.
- No chord may be a prefix of another. `"g"` and `"g g"` cannot both be bound, because Zeile could not tell when `g` is finished.
- A chord has at most four keys.

## Capture typing

Without `mode_typing`, keys the layer does not bind keep their normal meaning. With it, the layer captures them, so every key goes either to a binding or to the typing action. This is what lets a plugin build commands that take a character, such as "seek to the next `)`".

The typing action gets an `editor.Action` with these arguments:

| Argument | Typed text | Named key |
| --- | --- | --- |
| `text_arg` | The character, for example `"x"` or `" "` | The Helix name, for example `"backspace"` or `"tab"` |
| `int_arg` | `0` | `1` |

Some keys are never captured, so the user can always reach the editor:

- Keys with Ctrl, Alt or Super. Alt keys can still be bound explicitly, such as `"A-j"`.
- `Escape` and the function keys.
- `:`, which opens the command line, unless the layer binds it.

Keep the waiting command in the plugin state. When `f` runs, store `pending: "seek"`. When the typing action arrives, read `pending`, act on the character and clear it. Treat a named key such as `backspace` as "cancel".

## Leave the layer

The user leaves with `Escape` or by toggling the layer off. Zeile first turns the layer off and then runs `mode_exit`, so the exit action cannot capture another key. Its `text_arg` is `"escape"` or `"toggle"`. Use it to clear `pending` and similar state, so the next session starts clean.

Zeile also turns the layer off without running `mode_exit` when:

- the user switches to another buffer,
- the plugin is reloaded, updated, disabled or uninstalled,
- the user presses `Ctrl+Alt+Escape` to [switch plugins off](overrides.md#what-cannot-be-taken). No layer starts until they are back,
- the typing action fails. Zeile shows the error and gives the keyboard back to the editor instead of sending more keys to a plugin that just failed.

If your plugin keeps state across these cases, reset it in the `enter` hook as well.

## Prompts, approvals and dialogs

A layer never sees keys meant for something else. While a plugin text prompt, a permission approval, the palette, a picker or any other dialog is open, keys go to that dialog first. The layer gets keys again once it closes.

`mode_typing` and `mode_exit` cannot name an action that has a prompt in `Extensions.prompts`. Zeile rejects such a plugin when it compiles it, because a captured key or `Escape` must never open a dialog the user did not ask for. A binding in `mode_keys` may still open a prompt, since the user pressed that key on purpose.

## Edit from the layer

Layer actions run like any other plugin command. They can read `selections_json`, change the selections with `set_selections` and change text with `apply_edits`. Each `apply_edits` call is one undo step. The capabilities a layer needs come from the `uses` list of `update`, and the user approves them when installing the plugin. The [motions guide](motions.md) shows how to plan one batch of edits for every selection.

## Test the layer

Test the plugin logic with `zeile plugin test`. Feed `update` the same actions Zeile sends:

```morrow
pure fn key(text: String) -> editor.Event {
    editor.Event::Action(editor.Action(name: "key.typed", text_arg: text))
}

test "f then ) waits, then seeks" {
    mock editor.set_status = |msg| true
    let waiting = update(init(), editor.Event::Action(editor.Action(name: "seek")))
    // ...
}
```

The example's tests cover each command, a cancelled command, the exit action and the largest command that fits the plugin budget.
