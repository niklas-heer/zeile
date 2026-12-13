# Plugin storage

A Morrow plugin can save small text values and read them back the next time Zeile opens the same project. Use it for things like a remembered filter, a collapsed section or a short list of pinned items. Zeile asks for permission before a plugin can read or write saved data.

## The functions

Import `editor` to use these three storage functions.

```morrow
pub extern fn storage_get(key: String) -> Option<String>
pub extern fn storage_set(key: String, value: String) -> Bool
pub extern fn storage_remove(key: String) -> Bool
```

- `storage_get` answers the saved value, or `None` when nothing is saved under that key.
- `storage_set` saves a value and replaces any earlier one.
- `storage_remove` deletes a value. It answers `true` even when nothing was saved.

The writes answer `false` when Zeile refuses them, for example in `view` or for an invalid key.

This plugin counts button presses across restarts.

```morrow
import editor

pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope
    uses [editor.storage_get, editor.storage_set] {
    if let editor.Event::Action(a) = ev {
        if a.name == "visit" {
            let count = editor.storage_get("visits").unwrap_or("0").parse_int().unwrap_or(0)
            let _ = editor.storage_set("visits", (count + 1).to_string())
        }
    }
    state
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [editor.storage_get] {
    let count = editor.storage_get("visits").unwrap_or("0")
    let button = editor.button("visit", "Visits " + count, editor.Action(name: "visit"))
    editor.PluginView(title: "Visits", panel: editor.panel("sidebar", [button]))
}
```

Values are plain text. Save structured data as JSON with `to_json()` and read it back with `parse_json()`.

## Permissions

You can review read and write access separately when Zeile asks you to approve a plugin.

- **Read its saved data** (`storage_get`). A plugin may use it in `view`.
- **Save data** (`storage_set`, `storage_remove`). Only `update` and `work` may save.

An update that starts using either function shows the permission prompt again. Until you approve it, the previous version keeps its existing permissions.

## Rules and limits

| Limit | Value |
| --- | --- |
| Key length | 1 to 128 bytes |
| Key characters | ASCII letters, digits, `.`, `_`, `-`, `:` and `/` |
| Value size | 64 KiB |
| Keys per store | 256 |
| Store size (keys plus values) | 1 MiB |
| Storage writes in one run | 32 |

- **Each plugin has its own store per project.** A plugin can't read another plugin's values. The same plugin in another project starts with an empty store.
- **Writes are all or nothing.** Zeile keeps a run's writes until the run finishes. A run that fails discards them. When the run finishes, Zeile saves them together. If the result would break a limit, Zeile saves none of them and shows a warning in the status line.
- **A run reads its own writes.** After `storage_set("k", "v")`, a later `storage_get("k")` in the same run answers `"v"`, even though nothing is on disk yet.
- **Drafts never touch storage.** The Inspector preview has no store. Its `storage_get` answers `None`, and its writes appear as proposed effects only.

## Where Zeile keeps the data

Look for one JSON file per store under your Zeile data folder.

```text
$XDG_DATA_HOME/zeile/plugin-storage/<project hash>/<plugin>-<name hash>.json
```

On Linux this is usually `~/.local/share/zeile/plugin-storage/`. The project hash comes from the project's full path. The file name comes from the plugin name. Keys never become file names, so a key can't point Zeile at another file. Each file also records its plugin and project. Zeile ignores a file whose plugin or project doesn't match, and refuses to overwrite it.

On Unix the folders are readable only by you (mode `700`) and the files too (mode `600`). Zeile writes a new file next to the old one and then renames it. A crash leaves the old store or the new one, never a mix.

## Inspect or clear a store

From the project directory, run `zeile plugin storage pulse` to list Pulse's keys and their sizes in bytes. Values stay private. Run `zeile plugin storage pulse clear` to remove only Pulse's data for this project. Close any windows that might write it back first.

## Known limits

- Two Zeile windows on the same project don't share writes live. Each one reads the file when a plugin asks, and the last save wins.
- Removing a plugin keeps its store, so reinstalling it brings the data back.
- Headless scenes and test controllers keep no session, so they have no storage either.
