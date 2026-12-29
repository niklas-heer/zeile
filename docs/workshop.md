# Change the buffer switcher

[Change the file switcher in the film (0:40)](https://zeile.nheer.io/watch/?t=40)

On the Start Page, choose **Make Zeile yours**. Zeile opens a copy of the Morrow program that lists open files. The Inspector runs the copy against four sample files. Two have unsaved edits.

1. Choose **Try picker**. Type `main` to find the sample Rust file. Press Escape.
2. In `my_buffers.mr`, change `const ONLY_UNSAVED = false` to `const ONLY_UNSAVED = true`. The **Only unsaved files** switch makes the same edit.
3. Choose **Try picker** again. You should see just `notes.md` and `week.pulse`. Pick one. The Inspector shows the requested navigation and leaves your real tabs alone.
4. Choose **Run tests**. The tests in the draft check both versions of the filter.

Try it with `zeile --scene workshop`. The scene runs in memory. To install your version, start Zeile normally and use the Start Page.

## Keep your version

Choose **Install a copy**. Accept the name `my_buffers` or choose an unused name. Review the permissions for reading workspace information and navigating the editor. After approval, choose **Choose Buffer switcher** and select your copy.

With the default Helix keys, press `Space b`. A clean workspace gives you an empty list. Edit a file and try again. To restore the original switcher, open the Inspector, choose **Config**, then **Buffer switcher** and **Use default**.

Zeile can update a settings file it generated. If you wrote your own `config.mr`, it shows the change for you to make. See [the configuration example](programming.md#make-the-buffer-switcher-yours).

## Add a switch to your draft

Put a `/// @toggle` comment directly above a Boolean constant in your plugin. Use the constant in `view` to decide what to show.

```morrow
/// @toggle Show file path
const SHOW_PATH = true
```

For example, set a header’s `detail` to `if SHOW_PATH { editor.buffer_path() } else { "" }`. Press `Space h m` in Helix and turn off **Show file path**. The Inspector changes `true` to `false` in your draft and refreshes the preview. Undo restores the previous value. Save the file or install a copy to keep your change.

Zeile shows up to eight switches in source order. Give each a label of up to 48 characters. Use a literal `true` or `false` in the open plugin file. A switch only edits that literal. Your plugin still needs permission for any host functions it calls.

## Find the code behind a control

Press `Ctrl+Shift+I` on Linux or `Cmd+Shift+I` on macOS, then click a control. [Inspect mode](inspect.md) opens a built-in plugin as a scratch copy. For an installed plugin it opens the source file, so saving can reload the plugin. Zeile looks for the node ID, including IDs built from strings such as `"buffer." + b.id.to_string()`. When it cannot find the ID, it looks for the view function.

A native screen can offer a starter for its replacement. Inspect the tabs, breadcrumb, toolbar or status line to [edit a working replacement](chrome.md). Choose **Try in place** to test a button on the bar. Right-click it to return to its source. Permission prompts and recovery controls stay with Zeile.

## Change the Start Page and pickers

Inspect one of these screens to open the Morrow source that made it. The shortcuts below use Helix.

| Screen | Shortcut | Try this edit |
| --- | --- | --- |
| [Start Page](../plugins/zeile_start.mr) | `Space h s` | Turn on **Open File first**, then choose **Try Start Page**. |
| [Theme picker](../plugins/zeile_themes.mr) | `Space t t` | Turn on **Dark themes only**. |
| [Keymap picker](../plugins/zeile_keymaps.mr) | `Space t k` | Turn on **Hide current keymap**. |

For example, open the theme picker and press `Ctrl+Shift+I` or `Cmd+Shift+I` on macOS. Click a theme. Turn on **Dark themes only** and choose **Try picker**. Search for `mocha`. The sandbox shows the built-in choices with Zeile Dark and Helix active. It keeps your theme, keymap and recent projects private. Picking a row leaves your settings alone. Use **Try Start Page** for the home screen.

Choose **Install a copy** and name it `night_only`. Review its permission to read workspace information. Under **Customize tools**, choose **Theme picker** and select `night_only`. Press `Space t t` again. You can now preview dark themes with the arrow keys, apply one with Enter or cancel with Escape. Reopen the picker after editing its source.

If you maintain `config.mr` by hand, add `night_only` to your plugin list and set the `theme_picker` replacement. This example keeps all default plugins.

```morrow
import editor

pub pure fn config() -> editor.EditorConfig {
    let base = editor.EditorConfig()
    editor.EditorConfig(..base,
        plugins: base.plugins.concat(["night_only"]),
        replacements: ["theme_picker": "night_only"],
    )
}
```

To share the result, [export your environment](environments.md) with `zeile env export night-only`. Review the files in the export before sharing. Your approvals stay local.

### How these screens work

`editor.appearance("theme")` returns up to 256 themes. `editor.appearance("keymap")` returns the keymap presets. Each `AppearanceChoice` has a stable `id`, a `label`, a `detail` and three flags called `active`, `light` and `custom`. Unknown catalogs return an empty list.

- Set `PluginView.mode_name` to `"zeile.theme_picker"` or `"zeile.keymap_picker"`. Return a `picker` panel with one `ListItem` root per choice. Set its action name to `"theme"` or `"keymap"` and its `text_arg` to the choice ID. The list needs at least one row and each ID may appear once.
- Use `"zeile.start"` with a `canvas` panel. Order or omit the `welcome` header and the `keymaps`, `themes` and `recent` sections. The first button in `welcome` gets the accent color. Available button actions are `workshop`, `tour`, `open`, `note`, `environments`, `themes`, `keymaps` and `buffers`. Leave `recent` empty so Zeile can fill it locally.
- Zeile asks for the rows once when the screen opens. It handles search, keyboard navigation and gestures. These screen actions never run arbitrary commands or call the plugin’s `update`. A missing plugin or invalid replacement falls back to the original screen. Choose **Use default** to restore it.

## Test an idea before installing

Open the Inspector’s **Morrow** tab and expand **Evaluate, inspect state & rewind**.

- Type `"Straße".to_uppercase()` and press Enter. The result includes the type. Try calling a pure helper from the draft or one of its [shared modules](modules.md).
- Select an expression in the draft and choose **Evaluate selection**. A single cursor evaluates its line. Any call that reaches an editor function such as `editor.buffer_path()` is refused.
- Search for `cursor_byte` to see its signature and permission. In a Morrow buffer, type `editor.cursor_by` and request completion to insert the name.
- Choose **Save checkpoint**, edit the draft or press a control, then choose **Restore draft**. Zeile keeps one in-memory checkpoint of the source and preview state. You can undo the source edit.
- Choose **Try panel**, **Try canvas** or **Try picker** to interact with the current draft. Escape returns to the Inspector. Proposed writes stay in the preview. If compilation fails, Zeile labels the previous working preview.

## Filter text as you type

Run `:input-filter editing` to turn curly quotes into straight quotes in the current document. The [editing plugin](../plugins/editing.mr) defines the conversion. Run `:input-filter off` to stop. Changing buffers, reloading the plugin or pressing `Ctrl+Alt+Escape` ends the filter.

To write a filter, export a pure function from an approved plugin with the **Edit files** permission. For example, this one changes nonbreaking spaces into regular spaces.

```morrow
pub pure fn filter_insert(text: String) -> String {
    text.replace(" ", " ")
}
```

The filter receives printable Insert-mode input and committed input-method text. Shortcuts, prompts and paste keep their ordinary behavior. A filter cannot call the host. Each call gets 50,000 fuel. Return nonempty text without control characters. Keep the result within eight times the input size and at most 4 KiB. If it fails, Zeile inserts the original text and stops filtering.

## Change which files Zeile searches

Open the file picker or global search. Turn on Inspect with `Ctrl+Shift+I` on Linux or `Cmd+Shift+I` on macOS and pick the search window. Try **Only Rust and Morrow** or **Skip test folders** in the draft. The preview uses sample paths. Install your copy and choose it in **Customize tools** to use it on your project.

The [file picker](../plugins/zeile_files.mr) and [global search](../plugins/zeile_search.mr) return rules through `editor.search_design`. Suffixes match the ends of paths. Exclusions match anywhere in a path. Both filters are case sensitive. Keep the total to 16 rules, each up to 128 bytes. Zeile applies the rules before limiting results. The design receives neither your query nor the matching paths.

To write in your own files instead of the Inspector, [send a module to the open window](live.md) each time you save it.

Inspect Git or Agent Studio to start from a working Morrow panel. Inspect Settings for a compact theme and keymap chooser. These templates cover a subset of the native tools. You can restore the built-in version from **Customize tools**.
