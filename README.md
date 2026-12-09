<p align="center">
  <img src="assets/header.png" alt="Zeile: Modal editing, rich Markdown, and typed plugins" width="100%">
</p>

# Zeile

Zeile is a native, GPU-rendered modal editor written in Rust for people who write both code and Markdown every day.

If you like Neovim or Helix, you know the tradeoff. Terminal grids make code fast, then flatten Markdown docs, tables, and diagrams into raw text. You end up bouncing between your editor for code and another app for writing. Programmable editors carry a different cost: hours spent wiring untyped plugins just to get file picking, Git staging, and diagnostics.

Zeile brings those workflows into one native app:

- **Read and edit Markdown in the same buffer.** Open any `.md` file to see scaled headings, inline code pills, interactive checkboxes, formatted tables, and rendered Mermaid diagrams. Move your cursor onto a line or diagram and the raw Markdown syntax reveals right where you edit. No split preview pane, and your file on disk stays plain Markdown.
- **Modal editing that works on day one.** Selection-first Helix keybindings, multi-cursor editing, and incremental Tree-sitter highlighting ship built in. Fuzzy file picking, workspace search, Git staging with inline diffs, and LSP support work out of the box.
- **Plugins you can inspect before they run.** Configure and extend Zeile in [Morrow](https://github.com/morrow-lang/morrow), a statically typed scripting language. Before a plugin runs, Zeile checks which host capabilities it can reach and asks for your approval. Plugins run under strict execution limits, apply edits as one undoable transaction, and hot-reload without restarting.
- **Native GPU speed.** Zeile is written in Rust with GPU text and layout rendering, with no Electron or browser engine. Smooth spring scrolling, native IME input, and virtualized buffers handle 100,000-line files cleanly.

## Screenshots

### Rich Markdown with live syntax reveal, native Mermaid diagrams, and Outline

![Zeile Rich Markdown view with native Mermaid flowchart and Outline sidebar](assets/screenshots/markdown.png)

### Code editing with Tree-sitter highlighting, Git gutter, inline diagnostics, and Symbols

![Zeile Code view editing Rust with Tree-sitter, Git gutter, diagnostics, and Outline](assets/screenshots/code.png)

### Split panes with a Morrow-powered Git status and inline diff buffer

![Zeile split view showing Rust code beside the Morrow Git status and diff buffer](assets/screenshots/git.png)

## What works today

Zeile `0.1.0` targets Linux (Wayland and X11) first, with macOS support.

- **Editing engine:** Rope-backed buffers, atomic saves that preserve file permissions, disk-conflict detection, and unsaved-change close guards. Includes 256-step undo/redo history, multi-cursor Helix motions, and Wayland/macOS IME preedit.
- **Rich Markdown:** Live syntax concealment and reveal on the active line, mixed typography, inline code pills, checkboxes, styled tables, and native Mermaid flowcharts. Press `space m` to cycle Rich Markdown, Raw, and Code views.
- **Syntax and LSP:** Incremental Tree-sitter highlighting for Rust, Go, C, Python, JavaScript, Bash, JSON, and TOML, plus Morrow and Markdown lexers. Built-in stdio LSP handles diagnostics, hover, go-to-definition, completion, rename, and formatting. Zeile auto-detects servers like `rust-analyzer`, `morrow lsp`, `gopls`, `pyright`, and `clangd` on `PATH`.
- **Navigation and search:** Fuzzy file picker honoring `.gitignore`, workspace regex grep, buffer picker, command palette, and split panes.
- **Built-in Morrow plugins:** Outline (`space o`), Diagnostics (`space d`), and Git status (`space g`) ship in Morrow using the public plugin API. The Git buffer supports staging, unstaging, inline diffs, and commit prompts.

## Quick start

Zeile requires Rust `1.100.1` (pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
git clone https://github.com/niklas-heer/zeile.git
cd zeile
cargo build --release -p zeile-app
```

Open a file or start with the built-in scratch workspace:

```sh
./target/release/zeile path/to/file.rs
./target/release/zeile --scene markdown
```

You can also render any built-in scene (`code`, `markdown`, `git`, `palette`, `stress`) to a PNG without a display server:

```sh
./target/release/zeile --scene markdown --snap preview.png --size 1280x800
```

## Keybindings

Zeile uses Helix-style selection-first modal editing (`Normal`, `Insert`, and `Select` modes). Press `Space` and pause to view the leader menu.

| Keys | Action |
| --- | --- |
| `space f` | Open fuzzy file picker |
| `space /` | Search across the workspace |
| `space b` | Switch open buffers |
| `space p` | Open command palette |
| `space m` | Toggle Rich Markdown, Raw, and Code views |
| `space o` | Toggle Outline sidebar |
| `space d` | Toggle Diagnostics panel |
| `space g` | Open Git status and diff buffer |
| `space e` | Toggle sidebar visibility |
| `space k` | Show LSP hover |
| `space r` | Rename symbol via LSP |
| `space w v` / `space w s` | Split pane vertically or horizontally |
| `:w` / `:w <path>` | Save buffer (rejects overwriting another file unless `:w!`) |
| `:bc` / `:bc!` | Close buffer (guards unsaved changes unless forced) |
| `:q` / `:qa!` | Quit (guards unsaved changes unless forced) |

## Configuration and plugins

Configuration lives at `~/.config/zeile/config.mr` on Linux (`~/Library/Application Support/zeile/config.mr` on macOS). Because `config()` must be pure with no host extern calls, Zeile evaluates it without side effects and reloads changes live:

```morrow
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        theme: "dark",
        font_size: 14,
        tab_width: 4,
        markdown_live_conceal: true,
        keybindings: [
            "space f": "file_picker",
            "space /": "global_search",
            "space o": "plugin.outline",
            "space d": "plugin.diagnostics",
            "space g": "plugin.git_status",
            "space p": "command_palette",
        ],
    )
}
```

User plugins live in `~/.config/zeile/plugins/<name>.mr` and implement the typed `editor.mr` interface (`init`, `update`, `view`). Whenever a plugin is new or requests extra host capabilities, Zeile shows the exact capability diff and waits for approval. Press `a` to approve, or `Enter` or `Esc` to deny while keeping the previous version running.

## Architecture

Zeile uses a seven-crate Rust workspace with `#![forbid(unsafe_code)]` and zero `tokio`. All [Rune](https://github.com/anomalyco/rune) GPU rendering stays isolated inside `zeile-ui-rune`:

| Crate | Responsibility |
| --- | --- |
| `crates/zeile-core` | Rope document model, atomic saves, transactions, undo/redo, Helix modal keymap, split tree |
| `crates/zeile-display` | Line display maps, Fenwick row-height index, cached rich Markdown projections, word diffs |
| `crates/zeile-services` | Incremental Tree-sitter, fuzzy index, workspace grep, Git helpers, file watcher, stdio LSP |
| `crates/zeile-protocol` | Morrow plugin ABI (`editor.mr`), built-in plugins, typed codec, panel validator |
| `crates/zeile-plugin-host` | Stepped Morrow VM runner, fuel budgets, symlink-safe path broker, capability lockfile, hot reload |
| `crates/zeile-ui-rune` | GPU UI, caret and selection rendering, mouse hit-testing, IME, virtualized rows, Mermaid cards |
| `crates/zeile-app` | Binary entry point, controller loop, overlays, built-in scenes, per-workspace session restore |

Architectural decisions are recorded in [decisions/](decisions/).

## Development

Run the full check suite (formatting, Clippy with warnings denied, all workspace tests, UI seam check, and decision record validation):

```sh
mise run check
```

## License

MIT. See [LICENSE](LICENSE).
