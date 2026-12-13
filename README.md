<p align="center">
  <img src="assets/header.png" alt="Zeile: Modal editing, rich Markdown, Org-mode, Agent Studio, Terminal, and typed Morrow plugins" width="100%">
</p>

# Zeile

Zeile is a native, GPU-rendered editor for code, Markdown notes and Org plans. It runs on [Rune](https://github.com/anomalyco/rune) and uses [Morrow](https://github.com/morrow-lang/morrow) for [plugins](plugins/), [keymaps and themes](presets/).

## Try live notes

On the Start Page, choose **Try live notes**. You can reopen the page with `space h s` in Helix. Change the retry limit from `3` to `5` in the Rust pane. The Markdown note shows your edit before you save. Both files live in memory, so you can try this offline without opening a project.

![Zeile showing the retry function in a Markdown note beside its Rust source](assets/screenshots/live_notes.png)

To use this in your own notes, put a link on its own line in Markdown. Give the path from the workspace root and the function name, as in `![[src/lib.rs#parse]]`. If two types have a method called `new`, use `![[src/lib.rs#Client::new]]`.

Open this README from the Zeile repository root to try the link below. It shows the function that chooses which files to open at launch.

![[crates/zeile-app/src/main.rs#resolve_launch_target]]

Choose **Open** on the card or press `g f` on the link in Helix. Zeile opens the source beside your note. The card shows the first ten lines and marks unsaved edits. Use the pencil to edit the link. If you rename the function, update the link too.

You can link to functions in Rust, Python, JavaScript, Go, C, Bash and Morrow. For configuration files or a few specific lines, give a line number or an inclusive range. Line numbers start at 1.

| What to show | Markdown |
| --- | --- |
| A Python method | `![[client.py#Client.retry]]` |
| A JavaScript method | `![[src/view.js#View.render]]` |
| A Go method | `![[server.go#(*Server).Serve]]` |
| A plugin’s view | `![[plugins/outline.mr#view]]` |
| One line of JSON | `![[package.json#L2]]` |
| Lines 10 through 25 of TOML | `![[Cargo.toml#L10-L25]]` |

Zeile reads UTF-8 files up to 8 MiB inside the workspace. Use direct paths. Zeile skips symbolic links and reports missing or ambiguous names on the card. Line references stay at their numbers when the file changes.

## Compare two agent results

In Agent Studio, select a thread and press `Alt+C` or choose **Compare**. Pick a second thread to see both replies, any errors, tool activity and the files each thread changed. Matching line counts can represent different edits. Open a thread to review its changes or respond to a pending approval.

![Two attempts at the same parser task in Agent Studio](assets/screenshots/compare.png)

Press `j` or `k` to try another thread, `x` to swap sides and `Esc` to leave the comparison.

## Try a Morrow plugin

Choose **New Morrow plugin from template** in the command palette. Zeile opens a scratch plugin and checks it as you edit. In the Inspector, choose **Run tests**. Select **Go to line** on a result to jump to the test or compiler error.

![Morrow plugin with three passing tests and a preview of the editor calls it uses](assets/screenshots/morrow.png)

In Helix, `space h m` checks the current plugin and `space h M` runs its tests. The tests use mocks for editor calls. Checking a draft leaves installed plugins and permissions alone.

## Make room for code

Choose **Compact chrome** beside the Zen button or press `space t d` in Helix. The path moves into the tab strip, freeing 36 points of height in a single pane. The setting follows the project.

![Compact layout with tabs and the current symbol on one row](assets/screenshots/compact.png)

Reopen a project to return to your splits, focused pane, selections, view modes and top source lines. Markdown and Org panes also restore folds whose headings still match. A partially visible table or diagram reopens at the top of its row. Save edits before quitting. Sessions leave out buffer contents.

## More features

- **T3 Code-style Multi-Project AI Agent Studio (`space A`, `Ctrl/Cmd+Shift+A`).** Orchestrate parallel coding-agent threads across all your `repot` projects with optional isolated `git worktree` checkouts, streaming turns, tool-call cards, inline approvals, and Live Edit Follow (`space F`). Integrates **9 TOS-safe official provider lanes** with zero OAuth spoofing or private web scraping: official first-party CLIs (`claude`, `codex`, `gemini`), open ACP harnesses (`pi`, `opencode`, or custom `ZEILE_ACP_ARGV`), official BYOK APIs (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY` passed via stdin-only curl config), and local `Ollama`. Threads persist privately in `~/.local/share/zeile/threads.db` (`0600` permissions).
- **Six built-in keymap homes including VS Code and Zed (`space t k`, `Ctrl/Cmd+K Ctrl/Cmd+S`).** Choose **Helix**, **Neovim**, **Emacs**, **Doom Emacs**, **VS Code**, or **Zed** from the Start Page or Config Studio. VS Code and Zed homes start in modeless editing (typing inserts immediately, `Esc` clears selections without trapping you in Normal mode, and native `Cmd`/`Ctrl` shortcuts work out of the box).

- **Keyboard-driven Git Workbench with Syntax-Highlighted Diffs (`space G`, `C-x M-g`).** Eliminate the need for Magit or lazygit: stage or unstage whole files or individual diff hunks (`s`/`u`) with full-file and partial-fragment Tree-sitter syntax highlighting, word-level intraline emphasis, and OpenType ligatures; discard with confirmation (`x`); compose commits with `--amend` and live 50/72 counters (`c`); browse commit logs with graph rails (`2`), branches (`3`), and stashes (`4`); fetch/pull/push non-interactively (`f`/`F`/`P`); and discover every binding from the bottom keycap bar or `?` transient sheet.
- **Merge Requests & Pull Requests in Morrow (`space R`, `space g r`, `[5] Reviews`).** Powered by [`plugins/forge_reviews.mr`](plugins/forge_reviews.mr) over GitHub CLI (`gh`), GitLab CLI (`glab`), and Gitea (`tea`). List open PRs/MRs, filter by `All` / `Mine` / `To Review` / `CI Failed`, inspect CI checks, inline comments, and syntax-highlighted multi-file diffs, create new PRs/MRs (`n`), submit reviews or approve (`r`/`a`), check out locally (`o`), and merge (`M`).
- **Searchable Config Studio synced live with `config.mr` (`space ,`, `space h c`, `,` in palette).** Search and toggle settings from the full-canvas Config Studio or directly in the Command Palette. Every change applies immediately and compiles into verified, idiomatic pure Morrow in `~/.config/zeile/config.mr` (backing up hand-written configs first). Press `e` at any time to edit `config.mr` directly and watch changes live-reload back into the UI.
- **Nerd Fonts & OpenType programming ligatures (`space t l`, `space t n`, `C-+`/`C--`/`C-0`).** Auto-detects installed Nerd Fonts (`JetBrainsMono Nerd Font`, `FiraCode Nerd Font`, `CaskaydiaCove Nerd Font`, etc.), switches fonts live with zero restart, and shapes real OpenType `calt`/`liga` programming ligatures (`->`, `=>`, `!=`, `>=`, `::`) with a live typography preview card.
- **"One Line" GPU workbench.** Flush edge-to-edge panes with draggable hairline splits, per-pane buffer tabs, breadcrumbs, a slim command strip with a central palette launcher, a collapsible sidebar rail with an icon switcher, a living amber caret with indent guides, bracket-pair matching, and an overview ruler.
- **Unified Command Palette, Live Preview, and Which-Key (`space p`, `space`).** Jump across files, commands (`>`), symbols (`@`), workspace text (`#`), lines (`:`), and active keybindings (`?`) with syntax-highlighted live preview, plus a multi-column keycap Which-Key bottom sheet and a first-run Start Page.
- **Agent Studio and Live Edit Follow (`space A`, `space F`).** Track coding-agent tasks per project, launch configured agent commands safely without shell injection (`agent_command` in `config.mr`), and follow external agent edits in real time with violet provenance highlights and a compact bottom-center Follow HUD.
- **Built-in interactive PTY terminal (`C-\`` or `space T`).** Run commands in a real login shell drawer with ANSI colors, clickable `file:line` error pills, and a Morrow terminal companion panel.
- **Multi-project switcher powered by `repot` (`space P`).** Discover Git repositories across your machine via `repot` and jump between projects with clean session and terminal handoff.
- **Native Org-mode in Morrow (`space a`, `space n`).** Scaled `.org` headings, `TODO` / `IN-PROGRESS` / `NEXT` / `WAITING` / `DONE` pills, `[#A]` priorities, clean tag chips, local-timezone relative date badges, fold-safe `TAB` / `S-TAB` outline folding, checkboxes with `[n/m]` cookies, Org tables, single-frame Mermaid cards, and a live Org Agenda.
- **Obsidian-style Wiki-links, Backlinks, and Interactive GPU Knowledge Graph (`space v g`, `space v b`).** Link notes with `[[note]]`, `[[note|alias]]`, or `[[note#heading]]`, tag with `#tags`, follow links safely with `g f`, and explore your vault with pan, zoom, hover neighborhood spotlight, and a color legend.
- **Distraction-free Zen mode and Minimal mode (`space z`, `space Z`).** Hide toolbars, sidebars, and gutters to write in a calm centered column while keeping disk-conflict controls visible.
- **Morrow v1.0.0 Inspector, Time-Travel Forks, Impact Analysis, and Symbolic Explore (`space h d`).** Inspect per-function fuel hotspots and export HTML flame graphs, run offline behavioral impact analysis (`zeile plugin impact`) with field-level diffs before reloading, rewind and fork any recorded plugin run locally with zero side effects (`Fork what-if`), generate permanent `.mr` regression tests with one click (`Save .mr test`), explore branch reachability symbolically (`zeile plugin explore`), and verify MRSE v1 HMAC-SHA256 sealed plugin checkpoints. Refined `where` types and `else "..."` host policies in `editor.mr` catch invalid configs and out-of-range calls at compile time.
- **42 themes, Omarchy live sync, and pure Morrow themes (`space t t`).** Preview 42 WCAG-checked dark and light themes live in a scrim-free side sheet with mini code-chip previews, sync automatically with your active Omarchy desktop theme (`theme: "omarchy"`), or drop pure `.mr` theme files into `~/.config/zeile/themes/`.
- **Local SQLite stats and Full-Canvas Zeile Wrapped (`space W`).** Private, local-only coding analytics stored in `~/.local/share/zeile/stats.db` (`0600` permissions) rendered as a full-canvas Wrapped showcase with radial spotlight lighting, 14-day gradient sparklines, language breakdowns, and one-click PNG export.
- **Plugin Manager and AI-friendly CLI (`space h p`, `zeile init`).** Install plugin and theme Git repositories with capability review prompts, inspect live fuel meters, frosted replay toasts, and bit-for-bit replay proofs in the Inspector (`space h d`), and scaffold plugins or themes from the CLI.

## Screenshots

### Keyboard-driven Git Workbench, Pull/Merge Request Reviews, and Live Config Studio

![Zeile Git Workbench with syntax-highlighted diffs, intraline emphasis, hunk staging, and discoverable keybar](assets/screenshots/git_workbench.png)

![Zeile Pull and Merge Request Reviews powered by Morrow forge_reviews.mr with CI checks, comments, and multi-file syntax-highlighted diffs](assets/screenshots/reviews.png)

![Zeile Config Studio with live Nerd Font & ligature preview synced side-by-side with config.mr](assets/screenshots/settings.png)

### First-run Start Page and Code editing (Zeile Dark & Zeile Light)

![Zeile first-run Start Page with six keymap homes, themes, and recent projects](assets/screenshots/start.png)

![Zeile Code view editing Rust with buffer tabs, breadcrumbs, indent guides, overview ruler, and Outline tree](assets/screenshots/code.png)

![Zeile Light theme editing Rust with warm amber caret, indent guides, and Outline tree](assets/screenshots/light.png)

### Unified Command Palette with live preview, Which-Key sheet, and Scrim-free Theme Picker

![Zeile unified Command Palette with fuzzy highlights and live syntax-highlighted preview](assets/screenshots/palette.png)

![Zeile multi-column keycap Which-Key bottom sheet](assets/screenshots/whichkey.png)

![Zeile scrim-free right-side Theme Picker with mini code-chip previews](assets/screenshots/themes.png)

### Full-canvas Zeile Wrapped and Agent Studio Live Follow

![Zeile Wrapped full-canvas summary with radial spotlight, 14-day sparkline, and Export PNG](assets/screenshots/wrapped.png)

![Zeile Agent Studio with bottom-center Follow HUD, violet provenance highlights, and edit timeline](assets/screenshots/agent.png)

### Interactive PTY Terminal, Native Org-mode, and Interactive Knowledge Graph

![Zeile interactive PTY terminal drawer and Morrow terminal companion](assets/screenshots/terminal.png)

![Zeile Org-mode view with folding, TODO states, clean tag chips, table, Mermaid card, and Org Agenda](assets/screenshots/org.png)

![Zeile split view with Rich Markdown wikilinks, interactive GPU Knowledge Graph, and Backlinks sidebar](assets/screenshots/graph.png)

### Distraction-free Zen mode, Git diff splits, and Plugin Inspector

![Zeile Zen mode centered writing column with live checkboxes, wikilink, and single-frame Mermaid card](assets/screenshots/zen.png)

![Zeile split view showing Rust code beside the Morrow Git status and diff buffer](assets/screenshots/git.png)

![Zeile Inspector sidebar showing Morrow plugin fuel meters, capabilities, and frosted Replay verified toast](assets/screenshots/inspector.png)

## Install

### Arch Linux and Omarchy (`[nheer]` repo)

```sh
sudo pacman -S nheer/zeile
# or on Omarchy:
omarchy pkg add zeile
```

See [niklas-heer/arch-repo](https://github.com/niklas-heer/arch-repo) for one-time setup of the signed `[nheer]` repository.

### macOS (Homebrew Cask)

Installs `/Applications/Zeile.app` (signed and notarized for Apple Silicon) and links the `zeile` CLI into your `PATH`:

```sh
brew install --cask niklas-heer/tap/zeile
```

### Linux (Homebrew)

```sh
brew install niklas-heer/tap/zeile
```

### Build from source

Requires Rust `1.100.1` (pinned in [rust-toolchain.toml](rust-toolchain.toml)):

```sh
git clone https://github.com/niklas-heer/zeile.git
cd zeile
cargo build --release -p zeile-app
```

## Quick start and CLI

Open a file or try one of the 24 demo scenes. Run `zeile --help` for the full list.

```sh
zeile path/to/file.rs
zeile --scene live_notes --snap live-notes.png --size 1280x800
zeile --scene compare
zeile --scene morrow
zeile --scene compact
zeile --scene wrapped
zeile --scene graph --snap preview.png --size 1280x800
```

Headless CLI subcommands support `--json` for scripts and AI workflows:

```sh
zeile doctor --json                # Check config, Omarchy theme, repot, SQLite DB, and plugins
zeile init plugin my_tool          # Scaffold a Morrow plugin repo with tests
zeile plugin check my_tool/src/my_tool.mr
zeile plugin test my_tool/src/my_tool.mr --json
zeile init theme my-palette        # Scaffold a pure Morrow theme repo
zeile init config                  # Write a starter ~/.config/zeile/config.mr
zeile plugin install owner/repo    # Install a plugin or theme from GitHub or a local folder
zeile plugin list --json           # List installed and built-in plugins
zeile theme list --json            # List all 42 built-in, Omarchy, and custom themes
zeile stats year --json            # Query your local SQLite Wrapped stats
zeile projects --json              # List projects discovered via repot
```

## Keymap homes

Switch homes at any time with `:keymap <name>`, the Keymap Picker (`space t k` or `C-h k`), or `keymap` in `config.mr`:

| Home | Style | Signature bindings |
| --- | --- | --- |
| **Helix** (default) | Selection-first modal | `space f` files, `space A` agent, `C-\`` terminal, `space P` projects, `space W` wrapped, `space z` Zen |
| **Neovim** | Verb-first modal | `dd` / `yy`, `C-p` files, `space g g` Git, `space A` agent, `C-\`` terminal, `space z` Zen |
| **Emacs** | Chorded, Insert-first | `C-x C-f` files, `M-x` palette, `C-x p` projects, `C-c A` agent, `C-\`` terminal, `C-c z` Zen |
| **Doom Emacs** | Evil motions + mnemonic `SPC` | `SPC f f` files, `SPC p p` projects, `SPC g g` Git, `SPC A` agent, `SPC W` wrapped, `SPC z` Zen |
| **VS Code** | Modeless | `Ctrl+P` files, `Ctrl+Shift+P` palette, `Ctrl+Shift+G` Git |
| **Zed** | Modeless | `Ctrl+P` files, `Ctrl+Shift+P` palette, `Ctrl+J` terminal |

## Configuration, themes, and plugins

Configuration lives at `~/.config/zeile/config.mr` on Linux (`~/Library/Application Support/zeile/config.mr` on macOS). Because `config()` must be pure with no host extern calls, Zeile evaluates it without side effects and reloads changes live:

```morrow
import editor

pub fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        keymap: "doom",
        theme: "omarchy",
        agent_command: ["claude", "-p"],
        minimal_chrome: false,
        zen_width: 780,
        font_size: 14,
        tab_width: 4,
        markdown_live_conceal: true,
    )
}
```

User plugins live in `~/.config/zeile/plugins/` and pure themes live in `~/.config/zeile/themes/`. Whenever a plugin is new or requests extra host capabilities, Zeile shows the exact capability diff and waits for explicit approval (`a` to approve, `Enter` or `Esc` to deny while keeping the previous version running).

## Architecture

Zeile uses a seven-crate Rust workspace with `#![forbid(unsafe_code)]` and zero `tokio`. All [Rune](https://github.com/anomalyco/rune) GPU rendering stays isolated inside `zeile-ui-rune`:

| Crate | Responsibility |
| --- | --- |
| `crates/zeile-core` | Rope document model, fold-safe editing, transactions, 6 keymap homes, key trace, splits |
| `crates/zeile-display` | Line display maps, cached Markdown and Org projections, wikilinks, 42-theme catalog |
| `crates/zeile-services` | Tree-sitter, vault graph, Org agenda, PTY terminal, SQLite stats, Omarchy, `repot`, LSP |
| `crates/zeile-protocol` | Public Morrow ABI (`editor.mr`), 12 built-in plugins, presets, graph and panel validator |
| `crates/zeile-plugin-host` | Stepped Morrow VM runner, fuel budgets, pure theme loader, lockfile, replay verifier |
| `crates/zeile-ui-rune` | GPU UI, 3D HeroCards, frosted overlays, Knowledge Graph, PTY drawer, Zen mode, IME |
| `crates/zeile-app` | Binary entry point, headless CLI, controller, pickers, Inspector, session restore |

Architectural decisions are recorded in [decisions/](decisions/).

## Development

Run the workspace checks and the [release benchmarks](docs/benchmarks.md) from the repository root.

```sh
mise run check
mise run bench
```

## License

MIT. See [LICENSE](LICENSE).
