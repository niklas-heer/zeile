# Inspect any part of the editor

Turn on inspect mode and click a control to find the code behind it. Zeile opens a scratch copy for a built-in Morrow plugin or the source file for an installed one. A native screen offers a replacement template or its settings. See [Change the buffer switcher](workshop.md) to try an edit and restore the default.

## Turn it on and off

- Press `Ctrl+Shift+I` (`Cmd+Shift+I` on macOS). The same chord turns it off.
- Or click the magnifier button in the toolbar. Click it again to turn the mode off.

While the mode is on, a hint at the bottom of the window says how to use it, and the pointer becomes a crosshair.

## Pick an element

| Input | What happens |
| --- | --- |
| Move the pointer | The element under it gets an outline and a label with its target and node. |
| Primary click | Zeile sends `InspectElement` for that element and leaves inspect mode. |
| `Tab`, `Down`, `Right` | Highlights the next region of the window. |
| `Shift+Tab`, `Up`, `Left` | Highlights the previous region. |
| `Enter` or `Space` | Sends `InspectElement` for the highlighted element and leaves inspect mode. |
| `S` | Switches to the [Style view](#change-how-a-part-looks) and back. |
| `/` | In the Style view, opens the [list of all parts](#find-a-part-by-name). |
| `C` | In the Style view, opens the [colours](#change-a-colour-everywhere). |
| `Escape`, secondary click, or the toggle | Leaves inspect mode without sending anything. |
| Scroll wheel | Still scrolls the pane, list, or panel under the pointer. |

A click in inspect mode never reaches the element underneath. Clicking the Git button inspects it but does not open the Git Workbench, and clicking a plugin button does not run its action. Plain keys stay with inspect mode too, so typing cannot edit the buffer. `Ctrl` and `Cmd` chords other than the toggle still reach the editor.

It does not matter whether Shift is still down when you press a letter.

If a plugin's context menu or the card with the next keys is open when you turn the mode on, it stays open, so you can pick it too.

Keyboard stepping moves between whole regions: an open picker, the toolbar, each pane's tabs, breadcrumb, and text, the sidebar panels, and the status line. Use the pointer to reach a single button or plugin node.

## Change how a part looks

Press `S` in inspect mode, or click **Style** in the hint at the bottom. Now a click opens a card for the part under the pointer: the status line, a tab, the caret, a keyword in the text.

You can also point at parts that are only text or a mark on it: a word of your code in its syntax colour, the selection, a bracket pair, an underlined error and its message, a line number, the mark of a changed line. In a popup these are the letters that match what you typed, and the quiet text beside a row. If several parts lie on one letter, the card opens for the one in front. Click a name at the top of the card for the others.

The card lists everything you can change about that part. Under each value stands where it comes from: the theme, `config.mr`, a plugin, a live session, or you. Values that it covers are crossed out. "Built in" means that nobody changed it.

- Click one of the names at the top to go from a part to the one around it, for example from the mode name to the whole status line.
- Choose a state, such as `insert` or `selected`, to change the part only in that state. `always` is for all states.
- Drag a number sideways, or use the `-` and `+` buttons. With the keyboard, `Tab` goes into the card and the arrow keys change the number.
- Click a colour to type one (`#ff8800`, `$accent`, `$accent/40`), to take a named one, or to mix one with the sliders for hue, saturation, lightness and opacity. The arrow keys move a slider too.
- Some parts start from another part. A completion row starts from `popup.row`, for example. Click the name after "starts from" to change all of them at once.
- The `x` beside a value takes back what you set.
- **Remove** beside `config.mr` takes that value out of your config. **Remove this rule from config.mr** takes out everything your config says about the part in this state.

You see each change at once. While you drag or type it is a preview, and `Escape` takes it back. When you let go or press `Enter`, it becomes one change that you can undo. `Escape` always goes back one step: from the preview to the open colour, the list, the card and out of inspect mode.

### Find a part by name

You cannot click a closed popup, a row that the pointer has already left, or a colour that is not in the window right now, such as `syntax.macro` in a file without macros. Press `/`, or click **All parts**, and type a name or a word that describes the part.

- `Down`, `Up`, `Page Down` and `Page Up` move through the list. `Enter` or a click opens the card for that part.
- Type a colon to find a state. `button:` lists all states of a button, and `button:h` finds `button:hover`.
- If the part is on screen, it gets an outline. The word at the end of a row says who restyles the part.

When the window does not show the part in the state you chose, the card shows a small sample of it. The sample is simplified. It has the colours, the border and the text of the part.

### Change a colour everywhere

The theme and most rules use colours by name, such as `$accent`. Press `C`, or click **Colours**, to see all of them. Change one, and everything that uses it follows.

- Type to find a colour by its name or its value. Choose one with the arrow keys and `Enter`, or click it.
- Each row says who set the colour: the theme, `config.mr`, a plugin, a live session, or you. "Derived" means that Zeile works it out from the other colours of the theme. Values that are covered are crossed out.
- To make a colour of your own, type a new name and choose **New colour**. You can then use it in every part.
- The `x` takes back what you set.
- If `config.mr` sets the colour, click it and choose **Remove from config.mr** to take it out. Zeile refuses while something still uses a colour you named yourself.

### Remove something from config.mr

The **Remove** buttons change the file at once, and **Undo** does not bring the value back. A message names what was removed, so that you can set it again. If you write `config.mr` by hand, Zeile leaves it alone and says what to delete.

### Keep or take back your changes

| Button | What it does |
| --- | --- |
| **Undo** | Takes back your latest change. It is off when an agent made the latest change. You can undo that one in the live bar. |
| **Keep** | Writes your changes, and those of live sessions, to `config.mr`. If you write that file by hand, Zeile shows the lines to add instead. |
| **Reset** | Takes back everything you changed for this part in this state. |
| **Copy as Morrow** | Copies the values in the card as a rule for `config.mr` or a plugin. |

Your changes lie over those of every plugin and live session. They last until you quit Zeile or choose **End**, unless you keep them. While live changes are paused, the card only shows values.

## Trusted prompts

The plugin capability approval and the unsaved-changes quit confirmation are never covered:

- Inspect mode does not start while one of them is on screen.
- If one appears while inspect mode is on, inspect mode ends at once, so its buttons work normally.

## What the command contains

`InspectElement` has two strings:

- `target` names the part of the editor. It is a replaceable surface id where one fits (the ids `EditorConfig.replacements` accepts), `plugin:<name>` for a control a third-party plugin built, or a layout region name for editor chrome.
- `node` names the element inside that target. For a plugin control it is the plugin's node id (`#<index>` when the node has no id). For editor chrome it is the layout key of the innermost keyed element under the pointer, such as `btn-git`, `tab-1-3`, or `picker-row-0`.

### Replaceable surfaces

These targets match `zeile_protocol::REPLACEABLE_SURFACES`, so the host can offer to replace the surface the user pointed at.

| Target | Where it comes from |
| --- | --- |
| `start` | The Start Page (keys starting with `start`). |
| `git` | The Git Workbench (`git-*`). |
| `agent` | The Agent Studio (`agent-*`). |
| `settings` | The Config Studio (`settings-*`, `setting-*`). |
| `file_picker` | The picker overlay showing files. |
| `buffer_picker` | The picker overlay showing buffers, or the `buffers` panel. |
| `project_picker` | The `projects` panel. |
| `global_search` | The workspace search overlay. |
| `theme_picker` | The theme picker overlay. |
| `keymap_picker` | The keymap picker overlay. |
| `outline`, `diagnostics`, `wrapped`, `git_status`, `org_mode`, `vault_graph`, `agent_studio`, `terminal_panel`, `forge_reviews`, `editing` | The built-in plugin panel of the same name, in the sidebar, as a canvas, or in a pane. Its nodes report their node id. |
| `file_tree` | The built-in `files` panel. |
| `status_line`, `toolbar`, `tabs`, `breadcrumb` | Inspect the corresponding region to open the current plugin or a [working replacement template](chrome.md). The status line reports `status`. |

`vault_graph` also covers the knowledge graph card in the sidebar and the graph view (`mini-graph*`, `graph-*`).

### Plugin controls

`plugin:<name>` is the target for anything a third-party (non-built-in) plugin draws. That covers its sidebar and canvas panel nodes and its chips in the toolbar, status line, tab strip and breadcrumb. It also covers its gutter and inline items, its context menu rows, and its blocks inside a source pane. A plugin that replaces a built-in surface also reports `plugin:<name>`, because the user pointed at the plugin's own view.

The built-in `inspector` and `plugin_manager` panels report their plain names.

### Layout regions

Editor chrome that no plugin owns and no replacement covers reports one of these region names.

| Target | Element keys |
| --- | --- |
| `toolbar` | `top-bar`, `strip-*`, `btn-*`, `brand-mark`, `project-*`, `palette-launcher` |
| `status` | `status-bar`, `status-*`, `mode-pill`, `keymap-badge`, `theme-badge`, `command-line` |
| `tabs` | `tabs-<pane>`, `tab-<pane>-<buffer>` and its close and dirty marks |
| `breadcrumb` | `crumb-<pane>`, `compact-crumb-<pane>` |
| `pane-header` | `pane-header-<pane>`, `proj-switch-<pane>` |
| `editor` | `pane-<pane>`, `pane-body-*`, `pane-scroll-*`, `fold-*`, `source-*`, `mermaid-card` |
| `ruler` | `ruler-<pane>`, `ruler-thumb-<pane>` |
| `split` | `divider-*`, `split-*` |
| `sidebar` | `sidebar`, `sidebar-tabs`, `sidebar-scroll`, `rail-*` |
| `terminal` | `terminal-drawer`, `term-*` |
| `agent-hud` | `agent-hud*` (the floating follow banner) |
| `toasts` | `toasts`, `toast-*` |
| `conflict-banner` | `conflict-*` |
| `whichkey` | `whichkey-*`, `pending-*` |
| `context-menu` | `surface-context-*` (the menu frame, not a plugin row) |
| `zen` | `zen*` (zen mode's column, pill, and hint) |
| `command_palette` | The picker overlay showing commands. |
| `picker` | Any other picker overlay. |
| `hover`, `completion`, `prompt` | The LSP hover card, the completion list, and the one-line prompt overlays. |
| `overlay` | Any other `overlay-*` element. |
| `window` | Nothing more specific was found. `node` is then `root`. |

A sidebar or canvas panel frame (`sidebar-<plugin>`, `canvas-<plugin>`) reports the plugin's target from the earlier tables, with the frame key as `node`.

## How a pick is classified

Inspect mode asks Rune for every element drawn at the pointer, topmost first, and skips its own outline and label.

1. If the topmost element belongs to a plugin node, the node's owner and id decide the target and node. Plugin panels and surface items mark their elements for this. Source-block panels report the plugin that owns the block.
2. Otherwise the element's layout path is read from the innermost key outward. The first key that names a region gives the target, and the innermost key gives the node.

The outline is drawn around the element `node` names.

## Handling it in the host

The `zeile-ui-rune` crate only reports the pick. The host (`zeile-app`) handles `UiCommand::InspectElement` like any other command. A host that does not know a target should show a short message instead of failing, because new region names can appear as the UI grows.

## Tests

`crates/zeile-ui-rune/tests/inspect.rs` drives a headless window through the toggle, hover, click routing, keyboard stepping, cancellation, and the trusted prompts.
