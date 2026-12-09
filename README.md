<p align="center">
  <img src="assets/header.png" alt="Zeile: Modal editing, rich Markdown, Org-mode, Knowledge Graph, and typed plugins" width="100%">
</p>

# Zeile

Zeile is a native, GPU-rendered modal editor written in Rust for people who write code, Markdown notes, and Org-mode plans every day.

If you use Neovim, Helix, or Emacs, you know the tradeoff. Terminal grids make code fast, then flatten Markdown, Org outlines, tables, and diagrams into plain monospace text. You end up juggling a terminal editor for code, Obsidian for linked notes, and another tool for planning.

Zeile brings those workflows into one native app that you can shape in Morrow:

- **Native Org-mode built in Morrow.** Open any `.org` file for scaled headings, `TODO` / `IN-PROGRESS` / `DONE` pills, `[#A]` priorities, `:tags:`, and `SCHEDULED` / `DEADLINE` dates. Press `TAB` to fold subtrees, toggle checkboxes with `[1/2]` progress cookies, view tables and Mermaid blocks, and open the Org Agenda (`space a`). Every Org edit runs through the built-in `org_mode.mr` plugin as one undoable transaction.
- **Obsidian-style Wiki-links, Backlinks, and GPU Knowledge Graph.** Link Markdown and Org notes with `[[note]]`, `[[note|alias]]`, or `[[note#heading]]`, and tag them with `#tags`. Press `g f` to follow links, or open the interactive GPU Knowledge Graph (`space v g`) and Backlinks sidebar (`space v b`) powered by `vault_graph.mr`.
- **Distraction-free Zen mode and Minimal mode.** Press `space z` (`C-c z` in Emacs) to hide every toolbar, sidebar, and gutter and write in a calm centered column. Press `space Z` for minimal chrome without the top bar.
- **Four built-in keymap homes.** Slip right into **Helix**, **Neovim**, **Emacs**, or **Doom Emacs** (`space t k` or `keymap: "doom"` in `config.mr`). Every home updates the Command Palette, Which-Key infobox, and status bar hints automatically.
- **42 built-in themes plus pure Morrow themes.** Browse 42 WCAG-checked dark and light themes with 5-dot color swatches and live preview (`space t t`), or drop a pure `.mr` theme file into `~/.config/zeile/themes/`.
- **Sandboxed Morrow plugins with a live Inspector.** Before a plugin runs, Zeile inspects which host capabilities it can reach and asks for your approval. Open the Inspector (`space h d`) to watch live fuel meters, config errors, keystroke traces, and one-click bit-for-bit replay verification.

## Screenshots

### Native Org-mode with live folding, TODO pills, tables, Mermaid, and Morrow Org Agenda

![Zeile Org-mode view with folding, TODO states, table, Mermaid flowchart, and Org Agenda](assets/screenshots/org.png)

### Obsidian-style Markdown vault with Wiki-links, interactive GPU Knowledge Graph, and Backlinks

![Zeile split view with Rich Markdown wikilinks, GPU Knowledge Graph, and Backlinks sidebar](assets/screenshots/graph.png)

### Distraction-free Zen mode with centered typography and native Mermaid diagrams

![Zeile Zen mode centered writing column with live checkboxes, wikilink, and Mermaid flowchart](assets/screenshots/zen.png)

### Live Theme Picker with 42 built-in palettes and instant split-pane preview

![Zeile live Theme Picker previewing Catppuccin Mocha across split panes](assets/screenshots/themes.png)

### Built-in Plugin and Config Inspector with fuel meters and replay verification

![Zeile Inspector sidebar showing Morrow plugin fuel meters, capabilities, and verified replay](assets/screenshots/inspector.png)

### Code editing with Tree-sitter highlighting, Git gutter, diagnostics, and Git diff splits

![Zeile Code view editing Rust with Tree-sitter, Git gutter, diagnostics, and Outline](assets/screenshots/code.png)

![Zeile split view showing Rust code beside the Morrow Git status and diff buffer](assets/screenshots/git.png)

## Keymap homes

Switch homes at any time with `:keymap <name>`, the Keymap Picker (`space t k` or `C-h k`), or `keymap` in `config.mr`:

| Home | Style | Signature bindings |
| --- | --- | --- |
| **Helix** (default) | Selection-first modal | `space f` files, `space p` palette, `space g` Git, `space v g` graph, `space a` agenda, `space z` Zen |
| **Neovim** | Verb-first modal | `dd` / `yy`, `C-p` / `space f f` files, `space g g` Git, `space v g` graph, `space z` Zen, `C-w` splits |
| **Emacs** | Chorded, Insert-first | `C-x C-f` files, `M-x` palette, `C-k` / `C-y` kill ring, `C-c a` agenda, `C-c g` graph, `C-c z` Zen |
| **Doom Emacs** | Evil motions + mnemonic `SPC` | `SPC f f` files, `SPC g g` Git, `SPC v g` graph, `SPC a` agenda, `SPC z` Zen, `SPC :` palette |

Every home supports custom overrides in `config.mr` and live Which-Key hints when a prefix chord is pending.

## What works today

Zeile `0.3.0` targets Linux (Wayland and X11) first, with macOS support.

- **Editing engine:** Rope-backed buffers, atomic saves that preserve permissions, disk-conflict controls (including in Zen mode), and unsaved-change close guards. Includes 256-step undo/redo, fold-safe movement with transaction fold remapping, and Wayland/macOS IME.
- **Rich Markdown and Org-mode:** Live syntax reveal under the cursor, mixed typography, inline code pills, `[[wikilinks]]`, and `#tags`. Supports interactive checkboxes with cookie updates, styled tables, native Mermaid flowcharts, and `TAB` / `S-TAB` outline folding.
- **Knowledge Graph and Backlinks:** Workspace indexer scanning `.md` and `.org` folders with workspace-confined `g f` link following (including `#heading` jumps and percent decoding). Ships with a Backlinks/Outgoing/Tags/Orphans sidebar and a cached GPU Knowledge Graph view.
- **Syntax, LSP, and Git:** Incremental Tree-sitter for Rust, Go, C, Python, JavaScript, Bash, JSON, and TOML, plus Morrow, Markdown, and Org lexers. Built-in stdio LSP handles diagnostics, hover, definition, completion, rename, and formatting. Git gutter and Morrow `git_status` support staging, unstaging, inline diffs, and commits.
- **Themes and Inspector:** 42 dark and light themes with WCAG contrast checks, pure Morrow custom themes, and a 4-tab Inspector (`Plugins`, `Config`, `Replays`, `Keys`) with live deterministic replay checks.

## Quick start

Zeile requires Rust `1.100.1` (pinned in [rust-toolchain.toml](rust-toolchain.toml)).

```sh
git clone https://github.com/niklas-heer/zeile.git
cd zeile
cargo build --release -p zeile-app
```

Open a file or try any of the built-in demo scenes (`code`, `markdown`, `git`, `palette`, `stress`, `themes`, `inspector`, `org`, `graph`, `zen`):

```sh
./target/release/zeile path/to/file.rs
./target/release/zeile --scene org
./target/release/zeile --scene graph
./target/release/zeile --scene zen
./target/release/zeile --scene themes
```

Render any built-in scene to a PNG without a display server:

```sh
./target/release/zeile --scene graph --snap preview.png --size 1280x800
```

## Configuration, themes, and plugins

Configuration lives at `~/.config/zeile/config.mr` on Linux (`~/Library/Application Support/zeile/config.mr` on macOS). Because `config()` must be pure with no host extern calls, Zeile evaluates it without side effects and reloads changes live:

```morrow
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        keymap: "doom",
        theme: "catppuccin-mocha",
        minimal_chrome: false,
        zen_width: 780,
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

User plugins live in `~/.config/zeile/plugins/<name>.mr` and implement the typed `editor.mr` interface (`init`, `update`, `view`). Outline, Diagnostics, Git Status, Org Mode, and Vault Graph all ship as built-in Morrow plugins using this exact API. Whenever a plugin is new or requests extra host capabilities, Zeile shows the exact capability diff and waits for approval (`a` to approve, `Enter` or `Esc` to deny while keeping the previous version running).

## Architecture

Zeile uses a seven-crate Rust workspace with `#![forbid(unsafe_code)]` and zero `tokio`. All [Rune](https://github.com/anomalyco/rune) GPU rendering stays isolated inside `zeile-ui-rune`:

| Crate | Responsibility |
| --- | --- |
| `crates/zeile-core` | Rope document model, fold-safe editing, transactions, 4 keymap homes, key trace, splits |
| `crates/zeile-display` | Line display maps, cached rich Markdown and Org projections, wikilinks, 42-theme catalog |
| `crates/zeile-services` | Tree-sitter, workspace vault graph, Org agenda scanner, search, Git helpers, watcher, LSP |
| `crates/zeile-protocol` | Morrow plugin ABI (`editor.mr`), 5 built-in plugins, presets, graph and panel validator |
| `crates/zeile-plugin-host` | Stepped Morrow VM runner, fuel budgets, pure theme loader, lockfile, replay verifier |
| `crates/zeile-ui-rune` | GPU UI, interactive Knowledge Graph, Zen mode, Mermaid cards, caret/IME, overlays |
| `crates/zeile-app` | Binary entry point, controller, pickers, Inspector, Org/Vault wiring, session restore |

Architectural decisions are recorded in [decisions/](decisions/).

## Development

Run the full check suite (formatting, Clippy with warnings denied, all workspace tests, UI seam check, and decision record validation):

```sh
mise run check
```

## License

MIT. See [LICENSE](LICENSE).
