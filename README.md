# Zeile

**Zeile is a native Rust editor you can program in [Morrow](https://github.com/morrow-lang/morrow).** Start with a shortcut. Build a panel when you need more room. Give it a command, a mode and a place in the editor.

[Design a plugin in your browser](https://zeile.nheer.io/#studio) · [What’s new in 1.8.0](docs/releases/v1.8.0.md) · [Downloads](https://github.com/niklas-heer/zeile/releases) · [Read the docs](https://zeile.nheer.io/docs/)

<a href="https://youtu.be/-THCfU3mV8U"><img src="site/public/assets/film-v1/watch.webp" width="560" alt="Watch Why I built Zeile, a 4 minute 35 second film by Niklas Heer"></a>

[Watch on YouTube](https://youtu.be/-THCfU3mV8U) · [Watch with the transcript](https://zeile.nheer.io/watch/) · Jump to [changing the file switcher](https://zeile.nheer.io/watch/?t=40) and [editing Markdown by dragging a chart](https://zeile.nheer.io/watch/?t=160).

<a href="https://youtu.be/7AA0tN7sp44"><img src="site/public/assets/v17/watch.webp" width="560" alt="Watch I asked my text editor for a schema diagram, a 1 minute 26 second video about Zeile 1.7"></a>

[See Zeile 1.7 on YouTube](https://youtu.be/7AA0tN7sp44): an agent builds a diagram of an SQL schema inside the editor. Drag a line between two tables, and Zeile writes the foreign key into the file.

Upgrading? Keep your settings and plugins. The [compatibility guide](docs/compatibility.md) explains how to check your code against Zeile 1.7.

## Install

| Platform | How to get Zeile |
| --- | --- |
| Linux x86-64, glibc 2.39+ | [Download the archive](https://github.com/niklas-heer/zeile/releases/download/v1.8.0/zeile-v1.8.0-x86_64-unknown-linux-gnu.tar.gz) and [SHA256SUMS](https://github.com/niklas-heer/zeile/releases/download/v1.8.0/SHA256SUMS). Run `sha256sum --ignore-missing -c SHA256SUMS` before extracting. |
| Arch Linux and Omarchy | Enable the signed [nheer repository](https://github.com/niklas-heer/arch-repo#quick-start), then run `sudo pacman -Syu nheer/zeile`. Use the same command to upgrade. |
| macOS 14+ on Apple Silicon | [Download the signed and notarized app](https://github.com/niklas-heer/zeile/releases/download/v1.8.0/Zeile-1.8.0-1.zip) or [the command-line archive](https://github.com/niklas-heer/zeile/releases/download/v1.8.0/zeile-v1.8.0-aarch64-apple-darwin.tar.gz). [Verify the checksum](docs/releases/v1.8.0.md#install-or-upgrade) before opening it. |
| Homebrew on Apple Silicon | Run `brew install --cask niklas-heer/tap/zeile` for the app and CLI, or `brew install --formula niklas-heer/tap/zeile` for the CLI alone. |

**Downloaded the Mac app?** Move it to Applications and choose **Zeile → Install zeile Command in PATH…**. The command in `~/.local/bin` points to the app and follows its updates. Choose **Check for Updates…** or turn on automatic checks in the Zeile menu. If the menu item is missing in an older version, download 1.8 and replace the app in Applications.

**Installed with Homebrew?** Use `brew upgrade --cask zeile` or `brew upgrade --formula zeile` to match your installation. [See the upgrade guide](docs/compatibility.md#update-your-installation).

To build the current source, install Git, rustup and a C/C++ toolchain. The repository pins Rust 1.100.1. See the [build guide](https://zeile.nheer.io/docs/#source) for platform dependencies.

```sh
git clone https://github.com/niklas-heer/zeile.git
cd zeile
cargo build --locked --release -p zeile-app
./target/release/zeile README.md
```

## Learn Zeile

- [Build your first plugin](https://zeile.nheer.io/docs/v1.8.0/learn/). Choose a step size, download a working counter and run its test in Zeile.
- [Find a shortcut](https://zeile.nheer.io/docs/v1.8.0/keys/) in any of the six presets.
- [Search the Morrow API](https://zeile.nheer.io/docs/v1.8.0/api/) for a function, record field or permission.
- [Troubleshoot a plugin](https://zeile.nheer.io/docs/v1.8.0/help/) or choose an earlier version in the [documentation](https://zeile.nheer.io/docs/).

## Ask for a change

Press `Ctrl+Alt+Space` (`Cmd+I` on a Mac) and write what you need, such as “Add a focus timer”. A coding agent builds it into the window you have open. You keep typing, and nothing restarts.

[![A panel that an agent added to an open Zeile window, with the bar to undo or keep it](site/public/assets/v17/live.webp)](docs/live.md)

Undo the change, edit its code yourself or keep it as a plugin. Zeile asks before an agent connects or gets a new permission. You need Claude Code, Codex or Pi. To send your own Morrow code instead, run `zeile live` in your project's folder. Try `zeile --scene live` with sample data, then read the [guide](docs/live.md).

## Change the buffer switcher

Make the buffer switcher show only unsaved files. You can try the change against four sample files before you install anything. Choose **Make Zeile yours** on the Start Page or run this command from the extracted archive.

```sh
./zeile --scene workshop
```

[![Zeile showing the Morrow source for the buffer switcher and its live preview](site/public/assets/v11/workshop.webp)](docs/workshop.md)

Choose **Only unsaved files**, then **Try picker**. The list shrinks to `notes.md` and `week.pulse`. The [workshop guide](docs/workshop.md) shows how to keep your version or go back to the original.

You can also [restyle any part of the window](docs/styling.md), [change what keys, commands and popups do](docs/overrides.md), [rewrite the toolbar](docs/chrome.md), [edit a CSV through a dashboard](docs/documents.md), [select code by its syntax](docs/syntax-queries.md) or [try a writing environment](docs/environments.md). [Browse the gallery](https://zeile.nheer.io/gallery/) to try four interactive demos.

## Build a tool with several panes

Run `zeile --scene split_app` to open a triage desk. Choose a ticket, add a note and drag the divider to give it more room. The desk runs entirely in [Morrow](examples/split_app/src/split_app.mr). It uses sample data and needs no access to your files.

[![Zeile’s triage desk with a ticket list, details and notes in resizable panes](site/public/assets/v12/split.webp)](docs/split-apps.md)

Try `zeile plugin registry` to browse versioned examples. [Seek & Surround](examples/modal_layer/) shows how to write an [editing layer](docs/editing-layers.md) that waits for the next key. For live data, a plugin can [schedule a refresh](docs/events.md#timers) or [request access to a file or web address](docs/data-services.md).

## Try a complete setup

Choose **Environments** on the Start Page or run `:env`. Pick Writer to put an outline beside your prose or Studio to open a drawing canvas below the text. Review the plugins and launch a separate window. Your regular workspace stays open.

[Download a setup](https://zeile.nheer.io/gallery/?category=environments) and open the file in Zeile to inspect it. Use [`zeile env export`](docs/environments.md) to share your own. The export leaves out your sessions, approvals and local server commands.

### Keep your review tools open

Press `g` in `:env` to [browse the gallery](docs/environments.md#install-a-gallery-profile). Install **Review desk**, then launch it from `:env`. Drag a grip to resize one panel or [detach it](docs/layout.md#keep-several-tools-open) into its own window. Press F6 to reach the controls.

## Put a switch in your plugin

Press `Ctrl+Shift+I` on Linux or `Cmd+Shift+I` on macOS and click the Start Page. Turn on **Open File first** in the Inspector. Watch `false` change to `true` in the Morrow source. Choose **Try Start Page** to see the new order. Undo the edit to put it back.

To [add your own switch](docs/workshop.md#add-a-switch-to-your-draft), give a Boolean constant a label.

```morrow
/// @toggle Show file path
const SHOW_PATH = true
```

Inspect a tab or breadcrumb to [try your own navigation in place](docs/chrome.md). You can also [write a grammar](docs/languages.md#write-a-grammar) or [edit a timeline](examples/worklog/) with `zeile --scene worklog`.

## Give a file its own interface

[![Three weekly trackers drawn from plain text with the Pulse plugin](site/public/assets/v010/pulse.webp)](examples/pulse/)

Run `zeile --scene pulse`. Click Monday, then choose **Show source**. One digit changed in the file. Press `u` in the Helix keymap to undo it. [Pulse](examples/pulse/) defines the file type, highlights the text and renders the controls in Morrow.

Try `zeile --scene structural` to [change how selections move](docs/motions.md), `zeile --scene drawing` to build [interactive charts](docs/drawing.md), or `zeile --scene layout` to [rearrange the window](docs/layout.md). Use [shared modules](docs/modules.md) across your tools and [package a plugin](docs/sharing.md) for someone else.

Run `zeile --scene charts` and drag a bar in the quarterly report. Zeile previews the change, then rewrites one number in the Markdown table when you release. [See how the plugin does it](examples/table_charts/).

## One Markdown file, two ways to work

[![A three-column task board built in Morrow from a Markdown checklist](site/public/assets/v09/board.webp)](examples/task_board/)

This board is a [Morrow plugin](examples/task_board/src/task_board.mr). Click **Mark done** and it changes `- [ ]` to `- [x]` in the note. Close the board, undo the edit and the task reopens. The same plugin adds gutter marks, a status count and keys for moving between open tasks.

Run the board in memory with Zeile 1.8.0. No project or plugin installation is needed.

```sh
zeile --scene board
```

## Replace the file switcher

Press `Space b` in the Helix keymap to switch files. Run `:plugin-source buffers` to see the [Morrow code](plugins/buffers.mr) that decides which files appear first. Change a label, preview it and choose **Install a copy**. Open **Customize tools** in the Inspector and choose your copy under **Buffer switcher**. You can also [set the default in `config.mr`](docs/programming.md#make-the-buffer-switcher-yours).

Select text and run `:plugin-mode editing`. Press `p` to wrap each selection in parentheses or `s` to sort selected lines and remove duplicates. Press `Esc` and undo with `u`. All [ten editing commands](plugins/editing.mr) use the same public interface available to your plugins.

The [programming guide](docs/programming.md) covers native controls, plugin commands and tool replacements. You can replace 25 tools in Zeile 1.8.0. You can [edit the Start Page and pickers](docs/workshop.md#change-the-start-page-and-pickers) in Morrow. Or [design a panel in the browser](https://zeile.nheer.io/#studio), choose **Save .mr** and open the file in Zeile.

[Press F6 to reach the sidebar](docs/accessibility.md). Tab through the controls, press Enter to run one, then press F6 again to resize the panel with the arrow keys. Escape returns to your selection.

## Keep code examples up to date

[![A function in a Markdown note beside its editable Rust source](site/public/assets/v08/live_notes.webp)](https://zeile.nheer.io/docs/#live-notes)

Choose **Live Notes** on the Start Page. Change the retry limit from `3` to `5` in the Rust pane. Watch the example in the note change, then find the test that needs updating. Both files stay in memory. You can try it offline, without opening a project or setting up an account.

In your own Markdown, put a link like `![[src/retry.rs#should_retry]]` on a line by itself. Use a path from the project root. In **Rich** view, move the cursor off the link to see the function. Choose **Open** to edit it in a split. The Markdown file keeps just the link.

**This README is a working example.** Run `zeile README.md` from the repository root. The line below shows the function that decides which files Zeile opens at launch.

![[crates/zeile-app/src/main.rs#resolve_launch_target]]

Link functions in Rust, Python, JavaScript, Go, C, Bash and Morrow. For methods with the same name, use a qualified name like `Client::new`. For configuration files, use a range like `![[Cargo.toml#L10-L25]]`. The [live notes guide](https://zeile.nheer.io/docs/#live-notes) covers syntax, limits and missing symbols.

## Bring your shortcuts

Pick a keymap on the Start Page. Helix is the default. Choose VS Code or Zed to type immediately. You can switch any time in Settings.

| Keymap | Find a file | Open the command palette |
| --- | --- | --- |
| Helix | `Space f` | `Space p` |
| Neovim | `Ctrl+P` | `Space p` |
| Emacs | `Ctrl+X Ctrl+F` | `Alt+X` |
| Doom Emacs | `Space f f` | `Space :` |
| VS Code | `Ctrl+P` | `Ctrl+Shift+P` |
| Zed | `Ctrl+P` | `Ctrl+Shift+P` |

In Helix, press `Space ?` for shortcuts and `Space h s` to reopen the Start Page. In the palette, type `@` to find a symbol or `#` to search the project.

## Work through a change

- **Write the plan.** Link notes with `[[design#Retries]]`, explore backlinks in the graph and open the [Org agenda](https://zeile.nheer.io/docs/#planning) with `Space a`.
- **Edit and test.** Toggle compact tabs with `Space t d`. Open the terminal with `Space T`, run your tests and click a failure to jump to the line.
- **Review the patch.** Open the [Git workbench](https://zeile.nheer.io/docs/#git) with `Space G` to stage individual hunks. Press `Space R` to inspect pull requests, comments and CI results on GitHub, GitLab or Gitea.
- **Come back tomorrow.** Save your edits and reopen the project. Zeile restores splits, focus, selections, view modes, scroll positions and matching outline folds. Sessions leave out unsaved text.

[![Zeile’s Git workbench with individual hunks and word-level changes](site/public/assets/v08/git_workbench.webp)](https://zeile.nheer.io/docs/#git)

## Work across projects

Open [Agent Studio](docs/agent-studio.md) with `Space A` and choose **Providers**. Zeile finds installed agents, including OpenCode and Pi. Choose **Set path** if you installed yours somewhere else. Run `zeile --scene providers` to try the controls with sample data.

Press `Alt+L` to see the model list. Choose **Details** to see suggested tasks, local speed and any pricing the provider reports. Use `Alt+R` to change reasoning where supported. Choose **+ Compare** on two models to try the same task with both. Each run can incur charges.

Press `Shift+F1` for the searchable shortcut guide, or hold Alt (Option on Mac) for a quick look. On a Mac, use `Option+Cmd` with a key where Option alone types a character.

Choose **Find models** to see what your providers offer. Set a default for new threads or switch models for the next turn. Type a follow-up while the agent works and press Enter to queue it. If the run fails, Zeile keeps your message for review.

[![The Agent Studio model picker with reasoning and comparison controls](site/public/assets/v16/models.webp)](docs/agent-studio.md)

Paste a screenshot or attach a file if your model accepts it. Expand a command to read its output. **Usage** shows token counts and the time you waited for the first words. Try `zeile --scene agent` for an offline demo.

Click **+** beside a project to start a thread there. Zeile can find repositories through `repot`. Choose **Recent** to see tasks across projects. Press `Alt+X` to settle a finished thread. Reopen it from **Settled** when you need the conversation again.

### Compare two approaches

Give two threads the same task and choose separate Git worktrees if both will edit files. Select one thread, press `Alt+C` and pick the other.

[![Two attempts at the same parser task with their replies, errors and changed files](site/public/assets/v08/compare.webp)](https://zeile.nheer.io/docs/#agents)

Press `x` to swap sides. Compare replies, errors, tool calls and line counts, then open a thread to review the actual changes or answer an approval request. To explore the comparison with sample data, run `zeile --scene compare`.

## Write a plugin

Zeile uses [Morrow](https://github.com/morrow-lang/morrow) for [plugins](plugins/), [keymaps and themes](presets/). Try the starter plugin and its three tests.

```sh
zeile init plugin my_tool
cd my_tool
zeile plugin check src/my_tool.mr
zeile plugin test src/my_tool.mr --json
```

In Zeile, open the plugin and press `Space h m` to check unsaved edits or `Space h M` to run tests. The Inspector shows compiler messages and requested permissions. Tests use mocks for editor calls. See the [plugin guide](https://zeile.nheer.io/docs/#plugins) for installation and the [settings guide](https://zeile.nheer.io/docs/#configuration) for `config.mr`.

## Develop Zeile

The [editing core](crates/zeile-core/) and [display layer](crates/zeile-display/) share one document. [Rune](https://github.com/anomalyco/rune) renders the UI. [Background services](crates/zeile-services/) tag results with document revisions so late replies can’t replace newer edits.

Run `mise run check` for the workspace checks and `mise run bench-quick` for a short performance run. See the [benchmarks](docs/benchmarks.md), [architecture decisions](decisions/) and [publishing guide](site/README.md).

[MIT license](LICENSE) · [Report an issue](https://github.com/niklas-heer/zeile/issues)
