# Zeile presets

Keymap homes and themes are plain [Morrow](https://github.com/morrow-lang/morrow)
modules, like the plugins in [`../plugins`](../plugins/README.md). A preset only builds
a value. It cannot call any `editor.*` function, so Zeile can load it at any time
without side effects.

## Keymap homes

A keymap home is a full set of key bindings in the style of one editor. Each file
exports `pub pure fn keybindings() -> Map<String, String>`, which maps a key sequence to a
command name or to `plugin.NAME`.

| Home | `keymap` value | Style |
| --- | --- | --- |
| [Helix](keymap_helix.mr) | `"helix"` (default) | Selection first, `space` leader |
| [Neovim](keymap_neovim.mr) | `"neovim"` | Verb first, `space` leader |
| [Emacs](keymap_emacs.mr) | `"emacs"` | Direct typing with chords such as `C-x C-f` |
| [Doom Emacs](keymap_doom.mr) | `"doom"` | Vim motions with mnemonic `space` sequences |
| [VS Code](keymap_vscode.mr) | `"vscode"` | Direct typing, Quick Open, terminal on Ctrl+Backtick |
| [Zed](keymap_zed.mr) | `"zed"` | Direct typing, Quick Open, terminal on Ctrl+J |

Pick one with `keymap: "neovim"` in `~/.config/zeile/config.mr`, with `:keymap neovim`,
or in the Keymap Picker. Open the picker with `space t k` in Helix, Neovim, or
Doom Emacs, `C-h k` in Emacs, or `C-k C-s` in VS Code or Zed. Zeile applies your
own `keybindings` from `config.mr` on top of the home you picked.

VS Code and Zed start in Insert mode. Press Escape to clear a selection, Ctrl+P
to open a file, or Ctrl+Shift+P to open the command palette. Both use `C-k C-t`
for the Theme Picker. To jump to a line, press Ctrl+G, type its number, and press
Enter. To enter Normal mode, choose **Normal mode** in the command palette.
Press `i` to return to typing.

A binding looks like this:

```morrow
"space g": "plugin.git_status",
"insert:C-s": "save",
```

Keys are separated by spaces. `C-`, `A-`, and `S-` stand for Ctrl, Alt, and Shift. An
optional prefix such as `insert:` limits a binding to one mode.

## Themes

A theme file exports `pub pure fn theme() -> editor.ThemeDef`: a name, a light or dark flag,
and 16 colors as `#RRGGBB` strings. A color you leave out keeps Zeile's default.

| File | Theme name | What it shows |
| --- | --- | --- |
| [`theme_example.mr`](theme_example.mr) | `amber-studio` | The shortest form: every color written out |
| [`theme_amber_slate.mr`](theme_amber_slate.mr) | `amber-slate` | Colors computed in Morrow: three anchor colors, a `mix` function for the surfaces, and tests that keep text readable |

To use one, copy it to `~/.config/zeile/themes/amber-slate.mr` and set
`theme: "amber-slate"` in `config.mr`. To start your own:

```sh
zeile init theme my-palette
```

Zeile evaluates a theme with 100,000 fuel and 2 MiB of memory, far more than building
one record needs. It rejects a theme that calls an `editor.*` function, has a name
outside `a-z`, `0-9`, `-`, `_`, or contains a color that is not `#RRGGBB`.

## Tests

Every preset carries its own `test` blocks. The Rust test suite compiles each file in
this folder, runs those tests, and checks that no preset can reach an editor function:

```sh
cargo test -p zeile-protocol
```

To run one file with the Morrow command-line tool:

```sh
morrow test --lib editor=plugins/editor.mr presets/theme_amber_slate.mr
```
