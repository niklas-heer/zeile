<p align="center">
  <img src="assets/header.png" alt="Zeile: Modal editing, rich Markdown, and typed plugins" width="100%">
</p>

# Zeile

Zeile is a native, GPU-rendered modal editor written in Rust for people who write both code and Markdown every day.

If you like Neovim, Helix, or Emacs, you know the tradeoff. Terminal grids make code fast, then flatten Markdown docs, tables, and diagrams into raw text. You end up bouncing between your editor for code and another app for writing. Programmable editors carry a different cost: hours spent wiring untyped plugins just to get file picking, Git staging, and diagnostics.

Zeile brings those workflows into one native app that you can make your own:

- **Slip right into your favorite keymap home.** Zeile ships with four built-in homes: **Helix**, **Neovim**, **Emacs**, and **Doom Emacs**. Switch live from the Keymap Picker (`space t k`) or set `keymap: "doom"` in `config.mr`. The Command Palette and bottom status bar update their shortcuts automatically.
- **Read and edit Markdown in the same buffer.** Open any `.md` file to see scaled headings, inline code pills, interactive checkboxes, formatted tables, and rendered Mermaid diagrams. Move your cursor onto a line or diagram and the raw Markdown reveals right where you edit. No split preview pane, and your file on disk stays plain Markdown.
- **42 built-in themes plus pure Morrow themes.** Pick from 42 dark and light palettes, including Catppuccin, Tokyo Night, Kanagawa, Gruvbox, Rosé Pine, Nord, Dracula, Everforest, Solarized, GitHub, Ayu, Flexoki, and Nightfox. Browse with 5-dot swatches and live preview (`space t t`), or drop a pure `.mr` theme file in `~/.config/zeile/themes/`.
- **Plugins you can inspect and debug live.** Configure and extend Zeile in [Morrow](https://github.com/morrow-lang/morrow), a statically typed scripting language. Before a plugin runs, Zeile inspects which host capabilities it can reach and asks for your approval. Open the built-in Inspector (`space h d`) to watch live fuel meters, config diagnostics, keystroke traces, and bit-for-bit replay verification.
- **Native GPU speed.** Zeile is written in Rust with GPU text and layout rendering, with no Electron or browser engine. Smooth spring scrolling, native IME input, and virtualized buffers handle 100,000-line files cleanly.

## Screenshots

### Rich Markdown with live syntax reveal, native Mermaid diagrams, and Outline

![Zeile Rich Markdown view with native Mermaid flowchart and Outline sidebar](assets/screenshots/markdown.png)

### Live Theme Picker with 42 built-in palettes and instant split-pane preview

![Zeile live Theme Picker previewing Catppuccin Mocha across split panes](assets/screenshots/themes.png)

### Built-in Plugin and Config Inspector with fuel meters and replay verification

![Zeile Inspector sidebar showing Morrow plugin fuel meters, capabilities, and verified replay](assets/screenshots/inspector.png)

### Code editing with Tree-sitter highlighting, Git gutter, inline diagnostics, and Symbols

![Zeile Code view editing Rust with Tree-sitter, Git gutter, diagnostics, and Outline](assets/screenshots/code.png)

### Split panes with a Morrow-powered Git status and inline diff buffer

![Zeile split view showing Rust code beside the Morrow Git status and diff buffer](assets/screenshots/git.png)

## Keymap homes

Switch homes at any time with `:keymap <name>`, the Keymap Picker (`space t k` or `C-h k`), or `keymap` in `config.mr`:

| Home | Style | Signature bindings |
| --- | --- | --- |
| **Helix** (default) | Selection-first modal | `space f` files, `space p` palette, `space g` Git, `space t t` themes, `space h d` Inspector |
| **Neovim** | Verb-first modal | `dd` / `yy`, `C-p` / `space f f` files, `space f g` grep, `space g g` Git, `C-w` splits |
| **Emacs** | Chorded, Insert-first | `C-x C-f` files, `C-x C-s` save, `M-x` palette, `C-k` / `C-y` kill ring, `C-x g` Git, `C-h d` Inspector |
| **Doom Emacs** | Evil motions + mnemonic `SPC` | `SPC f f` files, `SPC b b` buffers, `SPC g g` Git, `SPC s p` grep, `SPC :` palette, `SPC h t` themes |

Every home supports custom overrides in `config.mr` and live Which-Key hints when a prefix chord is pending.

## What works today

Zeile `0.2.0` targets Linux (Wayland and X11) first, with macOS support.

- **Editing engine:** Rope-backed buffers, atomic saves that preserve file permissions, disk-conflict detection, and unsaved-change close guards. Includes 256-step undo/redo history, multi-cursor motions, Emacs kill-ring append and charwise yank, and Wayland/macOS IME preedit.
- **Rich Markdown:** Live syntax concealment and reveal on the active line, mixed typography, inline code pills, checkboxes, styled tables, and native Mermaid flowcharts. Press `space m` to cycle Rich Markdown, Raw, and Code views.
- **Syntax and LSP:** Incremental Tree-sitter highlighting for Rust, Go, C, Python, JavaScript, Bash, JSON, and TOML, plus Morrow and Markdown lexers. Built-in stdio LSP handles diagnostics, hover, go-to-definition, completion, rename, and formatting. Zeile auto-detects servers like `rust-analyzer`, `morrow lsp`, `gopls`, `pyright`, and `clangd` on `PATH`.
- **Themes:** 42 dark and light built-in themes with WCAG contrast checks across syntax, carets, selections, and muted text. Includes live preview and pure Morrow custom themes.
- **Built-in Morrow plugins and Inspector:** Outline (`space o`), Diagnostics (`space d`), and Git status (`space g`) ship in Morrow using the public plugin API. The Git buffer supports staging, unstaging, inline diffs, and commit prompts. The Inspector (`space h d`) displays fuel meters, capability grants, config errors, key traces, and deterministic replay checks.

## Quick start

Zeile requires Rust `1.100.1` (pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
git clone https://github.com/niklas-heer/zeile.git
cd zeile
cargo build --release -p zeile-app
```

Open a file or try one of the built-in demo scenes (`code`, `markdown`, `git`, `palette`, `stress`, `themes`, `inspector`):

```sh
./target/release/zeile path/to/file.rs
./target/release/zeile --scene markdown
./target/release/zeile --scene themes
./target/release/zeile --scene inspector
```

Render any built-in scene to a PNG without a display server:

```sh
./target/release/zeile --scene themes --snap preview.png --size 1280x800
```

## Configuration, themes, and plugins

Configuration lives at `~/.config/zeile/config.mr` on Linux (`~/Library/Application Support/zeile/config.mr` on macOS). Because `config()` must be pure with no host extern calls, Zeile evaluates it without side effects and reloads changes live:

```morrow
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        keymap: "doom",
        theme: "catppuccin-mocha",
        font_size: 14,
        tab_width: 4,
        markdown_live_conceal: true,
        keybindings: [
            "space f": "file_picker",
        ],
    )
}
```

### Adding a custom theme

Drop any pure `.mr` file into `~/.config/zeile/themes/` (or declare `custom_themes` inline in `config.mr`). Custom themes must keep `theme()` pure and appear automatically in the Theme Picker:

```morrow
import editor

pub fn theme() -> editor.ThemeDef {
    editor.ThemeDef(
        name: "amber-studio",
        is_light: false,
        bg: "#121110",
        bg_elevated: "#1b1917",
        bg_panel: "#161513",
        bg_selection: "#3b2f1e",
        border: "#2e2a25",
        fg: "#efe7dc",
        fg_muted: "#9b9184",
        accent: "#e5a93c",
        caret: "#f0b94d",
    )
}
```

### Writing plugins

User plugins live in `~/.config/zeile/plugins/<name>.mr` and implement the typed `editor.mr` interface (`init`, `update`, `view`). Whenever a plugin is new or requests extra host capabilities, Zeile shows the exact capability diff and waits for approval. Press `a` to approve, or `Enter` or `Esc` to deny while keeping the previous version running.

## Architecture

Zeile uses a seven-crate Rust workspace with `#![forbid(unsafe_code)]` and zero `tokio`. All [Rune](https://github.com/anomalyco/rune) GPU rendering stays isolated inside `zeile-ui-rune`:

| Crate | Responsibility |
| --- | --- |
| `crates/zeile-core` | Rope document model, atomic saves, transactions, 4 keymap homes, key trace, split tree |
| `crates/zeile-display` | Line display maps, Fenwick heights, cached rich Markdown, word diffs, 42-theme catalog |
| `crates/zeile-services` | Incremental Tree-sitter, fuzzy index, workspace grep, Git helpers, file watcher, stdio LSP |
| `crates/zeile-protocol` | Morrow plugin ABI (`editor.mr`), built-in plugins, keymap/theme presets, panel validator |
| `crates/zeile-plugin-host` | Stepped Morrow VM runner, fuel budgets, pure theme loader, capability lockfile, replay verifier |
| `crates/zeile-ui-rune` | GPU UI, caret and selection rendering, mouse hit-testing, IME, Mermaid cards, overlays |
| `crates/zeile-app` | Binary entry point, controller loop, Theme/Keymap pickers, Inspector, session restore |

Architectural decisions are recorded in [decisions/](decisions/).

## Development

Run the full check suite (formatting, Clippy with warnings denied, all workspace tests, UI seam check, and decision record validation):

```sh
mise run check
```

## License

MIT. See [LICENSE](LICENSE).
