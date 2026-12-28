# Change keys, commands and popups

A plugin or a [live module](live.md) can change how Zeile works, not only add to it. It can bind keys that work everywhere, run its own code around a built-in command, and draw popups such as the completion list. Read the [programming guide](programming.md) first if you have not written a plugin yet.

You agree to each key and command by name before it counts. If a plugin wants one more later, Zeile asks again.

## Bind keys

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["stamp": "Insert the date"],
        keys: ["insert:A-d": "stamp", "g x": "next_diagnostic"],
    )
}
```

A key starts with its mode: `normal`, `insert` or `select`. Without one it counts in Normal mode. The value is one of the plugin's own `commands`, or a built-in command as in `keybindings` of `config.mr`.

The permission question names each key. For a command that is not the plugin's own it names the command too, and says when that command throws unsaved changes away. If an update binds the key to another command, Zeile asks again.

For a try in the open window, use your terminal:

```sh
zeile live bind insert:A-j move_down
zeile live bind insert:A-j null
```

The second line gives the key back. If the key did something before, Zeile asks you first and names both commands. It also asks before a free key gets a command such as `undo` or `close_buffer_force`. It [asks again](live.md#try-a-key) when the key would take away something else later.

If one key of a plugin is wrong, Zeile uses none of its keys. `zeile plugin check` finds such keys before you install the plugin, and says what to do. It tries them on the keymap in your `config.mr`. If another keymap does not take them, you get a warning.

The later layer wins: the keymap, `config.mr`, plugins as `config.mr` lists them, live sessions. The key hints and the shortcut guide (`Shift+F1`) show what counts now.

## Change a built-in command

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(advice: [
        editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "careful_delete"),
    ])
}
```

| Kind | What happens |
| --- | --- |
| `Before` | Your action runs, then the command. |
| `After` | The command runs, then your action. |
| `Instead` | Only your action runs. Call `editor.call_original()` in it to run the command as well. |

`update` gets the action. Its `text_arg` is the name of the command. Its `int_arg` is always 1, because Zeile has no repeat counts.

`zeile live api bind WORD` searches the commands. The list says which ones are sealed. You cannot change those or take their keys.

`editor.call_original()` does not run the command at that point. Zeile runs it once your function has returned. So the rest of your function still sees the text as it was. Put work that comes after the command into an `After` action:

```morrow
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(advice: [
        editor.Advice(command: "delete_line", kind: editor.AdviceKind::Instead, action: "delete"),
        editor.Advice(command: "delete_line", kind: editor.AdviceKind::After, action: "deleted"),
    ])
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.call_original, editor.line_count, editor.set_status,
] {
    let lines = editor.line_count().to_string()
    match ev {
        editor.Event::Action(a) => if a.name == "delete" {
            // The line is still there, also after this call.
            let _ = editor.call_original()
            editor.StateEnvelope(json: lines)
        } else if a.name == "deleted" {
            // Now it is gone.
            let _ = editor.set_status(state.json + " lines before, " + lines + " after")
            state
        } else {
            state
        },
        _ => state,
    }
}
```

An `After` action also runs when an `Instead` action did not run the command.

It makes no difference how the command was started: by a key, from the palette, from a menu or with `:`. Together with your changes it is one undo step.

A paste may wait for the text from another app. If you edit the text meanwhile, your edit stays its own undo step. An `After` action then runs when the text arrives. It does not run if its plugin was changed, reloaded or switched off meanwhile, or if you pasted again.

If a key of a plugin or a live session started the paste, `Ctrl+Alt+Escape` drops it. The text does not arrive, also after you bring the plugins back. A paste you started with your own key still arrives.

Your action has 2 ms. If it fails or takes longer, Zeile drops what it changed and runs the built-in command, so a key press always does something. The same happens if one of its changes is not possible, such as an edit outside the text or a file that does not exist. Then Zeile makes none of them. After three failures within five seconds, Zeile switches the overrides of that plugin off and tells you. They come back when its code changes.

## Draw a popup

```morrow
pub pure fn popup(data: editor.PopupData) -> editor.UiDocument {
    let mut rows: List<editor.UiNode> = []
    let mut index = 0
    for item in data.items {
        rows.push(editor.UiNode(
            id: "row." + index.to_string(), kind: editor.NodeKind::ListItem,
            text: item.label, detail: item.hint,
            face: if index == data.selected { editor.Face::Accent } else { editor.Face::Default },
            action: Some(editor.popup_pick(index)),
        ))
        index = index + 1
    }
    editor.list_panel("sidebar", rows)
}
```

Choose the plugin in `config.mr`:

```morrow
editor.EditorConfig(replacements: ["completion": "my_popups", "which_key": "my_popups"])
```

You can replace `completion`, `hover`, `which_key`, `command_palette`, `command_line`, `prompt`, `context_menu` and `toasts`.

The function is `pure`: it gets the visible rows and nothing else about your editor. Zeile keeps the keyboard, the text field, the filter and what a choice does. In the command palette it also shows the real name and shortcut of the selected command.

A row you draw may say anything, so the first click on it runs nothing, even if the keyboard had already selected it. This holds for the palette, the context menu and the button of a notice. Zeile then shows what the row really does, on top of everything else and inside the window. On a notice it also names the plugin whose action runs.

Click the same row again after half a second to run it. The two clicks must be about the same action. If the action behind the row changed, or if the real name was covered or gone in between, the click counts as a first one again. A click on the name counts like one on the row.

`Enter` in the palette runs the selected command at once, because Zeile shows its real name there. A row of the completion list needs only one click, because it only inserts text.

If the function fails or takes longer than 1 ms, you see the built-in popup.

Zeile draws some notices itself, in the plain theme: those with a button that can lose work, such as **Discard changes to notes.md**, and those with a button for a command that [cannot be taken](#what-cannot-be-taken).

If you only want other colours or sizes, a [style](styling.md) is enough.

## What cannot be taken

These commands, and the keys that run them, always do what Zeile says: save, undo, redo, quit, close without saving, going back to Normal mode, plain typing, Backspace and Delete, the command palette, reloading the config and plugins, the plugin manager and the Ask field. Only `config.mr` can bind those keys to something else.

Nothing can step in when you press `Escape`. No plugin or live session can bind this key. If `Escape` runs a command that a plugin changed, you get the built-in command.

`Ctrl+Alt+Escape` (`Ctrl+Option+Escape` on a Mac) suspends the keys, overrides, popups and styles of all plugins and live sessions. It works in every window and at any time. Press it again to bring them back.

While plugins are off, nothing they show takes your keys. A panel in the sidebar still works when you go to it yourself, with a click or `F6`. A plugin that fills the window moves beside your text, and its buffer is like any other text you can read. If a plugin stands in for a built-in tool, such as the file picker, the built-in one opens. The second press puts everything back.

It also ends a [plugin mode](editing-layers.md), a [typing filter](workshop.md) and a half-typed key sequence. These do not come back with the second press. Start them again if you still want them.
