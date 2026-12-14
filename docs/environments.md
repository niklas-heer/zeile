# Try and share Zeile environments

An environment is a complete Zeile setup you can try, keep, or send to someone: your `config.mr` (theme, keymap, key bindings, layout and enabled plugins), plus the plugin files, theme files and shared modules it uses. Zeile ships five example environments, and you can open any of them next to your own setup without changing it.

```sh
zeile env list
zeile env launch writer
```

The second command opens a new Zeile window that uses the Writer environment. Your own config, plugins, sessions and stats stay as they are.

## Choose an environment in Zeile

You can also browse and launch environments from inside Zeile:

- Click **Environments** on the Start Page, or
- Open the command palette and run **Choose environment** (or run `:env` on the command line).

The chooser lists the five built-in presets followed by your saved profiles. Moving through the list previews each environment's theme, keymap, layout and statically proved plugin permissions without running any plugin code. Press `Enter` or click **Launch in isolated window** to open the selected environment in a separate window while leaving your own config untouched.

## Install a gallery profile

Open `:env` and press `g` or click **Gallery**. Select **Review desk** to see a layout with two panels. **Field notes** includes a line counter. Check the permissions beside its name, then click **Install profile**. If the name is taken, choose a new one. Open `:env` again to launch your saved copy in its own window. Zeile asks before a new plugin can use its permissions.

Zeile contacts GitHub only when you open the gallery. It checks the profiles from [the project catalog](../presets/gallery.json) in the background. **Bundled copy** means the network request or validation failed, or you are offline. In both cases Zeile installs the exact copy you reviewed. Installing a profile leaves your default setup alone.

To contribute, export your profile with `zeile env export` and add the resulting object to `presets/gallery.json` in a pull request. Pick a unique name. The catalog holds up to 16 profiles and 2 MiB of JSON. All sources must fit the same rules as local imports.

## Example environments

| Name | Keymap | Theme | What it is for |
| --- | --- | --- | --- |
| `writer` | VS Code | Paper Ink (bundled) | Long-form prose. Large type, no line numbers, the outline on the left, and the `pulse` plugin for a daily writing habit. |
| `engineer` | Helix | Tokyo Night | Dense code work. Relative line numbers, every built-in tool, diagnostics on the right, and `structural_editing` for syntax-aware motions. |
| `research` | Emacs | Flexoki Light | Notes and reading. A `C-c` key prefix from a shared module, the knowledge graph, the Org agenda, and `task_board` for Markdown checklists. |
| `studio` | Zed | Studio Neon (bundled) | Creative coding. A gliding caret, ligatures, and the `drawing` canvas in a strip under the panes. |
| `minimal` | Neovim | Nord | Just the text. No toolbar, tabs or breadcrumb, and three plugins. |

Names are not case-sensitive, so `zeile env launch Writer` works too.

## Look before you try

`preview` shows what an environment sets and what each of its plugins can do. It writes nothing.

```sh
zeile env preview research
```

```text
Research (research, example)
  theme     flexoki-light
  keymap    emacs with 7 extra binding(s)
  layout    sidebar Left showing files · toolbar Top · status Bottom · tabs Top
  plugins   outline, files, projects, vault_graph, org_mode, ...

Bundled plugins and what they can do:
  task_board (asks on first launch)
    Read the open file: ...
    Edit files: can change the text of open files (editor.propose_edit)
```

The plugin lines are the same text the permission prompt shows when Zeile asks you to approve a plugin.

## Try an environment

```sh
zeile env launch engineer
zeile env launch engineer src/main.rs     # open files in it
```

The first launch creates a profile, a folder in `~/.config/zeile/environments/engineer/`:

- `config/` holds `config.mr`, `plugins/`, `themes/` and `modules/`. Edit these files like your own config. Zeile reloads them while the window is open.
- `data/` holds the profile's own sessions, stats, agent threads and plugin storage.

Later launches reuse the profile and keep your edits. The window title shows the environment name, such as `Zeile · engineer`.

Only Zeile's own folders move. Git, your shell, language servers and the Omarchy theme still read your normal home folder.

## Keep an environment

When you like an environment, make it your own setup:

```sh
zeile env switch engineer
```

Zeile first moves your current `config.mr`, `plugins/`, `themes/` and `modules/` into a backup in `~/.config/zeile/environments/.backups/`, together with a copy of your plugin approvals. Then it writes the environment's files in their place. A running Zeile picks up the new config on its own.

If you switch to a profile you have edited, Zeile uses your edited files.

## Undo a switch

```sh
zeile env rollback
```

This puts back the files from the newest backup, including your plugin approvals as they were before the switch. The setup it replaces is backed up too, so running `rollback` a second time returns to the environment.

Your sessions, stats and plugin data are never part of a switch or a rollback.

## Share your setup

Export your own setup as one file:

```sh
zeile env export my-setup
zeile env export my-setup --out ~/Desktop/my-setup.zeile-env.json --force
```

The bundle `my-setup.zeile-env.json` contains:

- `config.mr`, or Zeile's default config if you have none,
- each user plugin that `config.mr` enables, as `plugins/<name>.mr`,
- every theme file in `themes/` and every shared module in `modules/`.

It never contains plugin approvals, sessions, stats, plugin storage or symbolic links. Export refuses files that look like credentials, with the same checks as `zeile plugin pack` (see [sharing.md](sharing.md)). Review the files before you share them anyway.

To share a profile instead of your own setup, name it: `zeile env export engineer`.

## Use a shared environment

```sh
zeile env preview ./my-setup.zeile-env.json
zeile env import ./my-setup.zeile-env.json
zeile env launch my-setup
```

`import` adds the bundle as a profile. It runs nothing. It checks that:

- every file is `config.mr`, `plugins/<name>.mr`, `themes/<name>.mr` or `modules/<name>.mr`, with no other folders, so a bundle cannot write outside the profile,
- no plugin uses the name of a built-in plugin,
- files stay within 64 files, 512 KiB each and 4 MiB in total,
- no file looks like a credential,
- every file compiles, and `config()` and every `theme()` stay pure, so they cannot call the editor.

Pass a second name to import under a different name (`zeile env import FILE work`), or `--force` to replace an existing profile's files. Replacing keeps the profile's sessions and stats.

You can also open a local `.zeile-env.json` file directly in Zeile: pass its path on the command line (`zeile ./my-setup.zeile-env.json`), pick it from the file picker, or drop it onto the window.

Zeile validates the bundle statically without running any bundled code and shows a confirmation screen with:

- the profile name (editable so you can pick a new name if a profile with that name already exists),
- the theme, keymap, layout, bundled themes and shared modules,
- the static Morrow permission summary for each bundled plugin.

From that screen you can **Launch isolated** (saves the new profile and opens it in an isolated window without touching your own config), **Import profile** (saves it without launching), **Cancel**, or **Open raw JSON** to open the file as an ordinary text buffer.

From the CLI, you can also launch or switch to a bundle file directly: `zeile env launch ./my-setup.zeile-env.json`.

## Plugin permissions

Environments use Zeile's normal approval prompt. A bundled plugin does not run until you approve what it can do.

- A new profile starts with no approvals of its own. When a plugin's code is identical to code you already approved in your own setup, the profile keeps that approval, so you are not asked twice.
- `switch` keeps your existing approvals. If the environment brings different code under the name of a plugin you approved, Zeile removes that approval, so it asks again before running the new code.
- `preview` shows for each plugin whether it is approved or will ask on first launch.

## Remove a profile

```sh
zeile env remove engineer --force
```

This deletes the profile folder with its sessions and stats. Your own setup is untouched. Export the profile first if you want to keep a copy.

## Commands

| Command | What it does |
| --- | --- |
| `zeile env list` | The example environments, your profiles, and which one your setup is switched to. |
| `zeile env preview NAME\|FILE` | Shows the theme, keymap, layout, plugins and plugin permissions. Writes nothing. |
| `zeile env launch NAME\|FILE [PATH]...` | Opens Zeile in an isolated profile, creating it on first use. |
| `zeile env switch NAME\|FILE` | Makes the environment your setup, after a backup. |
| `zeile env rollback` | Restores the newest backup. |
| `zeile env export [NAME] [--out FILE] [--force]` | Writes your setup, or profile `NAME`, as a `.zeile-env.json` bundle. |
| `zeile env import FILE [NAME] [--force]` | Checks a bundle and adds it as a profile without running it. |
| `zeile env remove NAME --force` | Deletes a profile with its data. |

Every command takes `--json` for scripts.

## Bundle format

A bundle is a JSON file. Zeile refuses fields it does not know, so a bundle cannot carry approvals or other state.

```json
{
  "format": "zeile-environment",
  "version": 1,
  "name": "my-setup",
  "title": "My setup",
  "description": "",
  "files": {
    "config.mr": "import editor\n\npub pure fn config() -> editor.EditorConfig { ... }\n",
    "themes/paper-ink.mr": "..."
  }
}
```

`name` uses 1 to 40 lowercase letters, digits, `-` or `_`. Files are sorted by path, so exporting the same setup twice gives the same bytes.
