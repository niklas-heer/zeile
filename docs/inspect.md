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
| `Escape`, secondary click, or the toggle | Leaves inspect mode without sending anything. |
| Scroll wheel | Still scrolls the pane, list, or panel under the pointer. |

A click in inspect mode never reaches the element underneath. Clicking the Git button inspects it but does not open the Git Workbench, and clicking a plugin button does not run its action. Plain keys stay with inspect mode too, so typing cannot edit the buffer. `Ctrl` and `Cmd` chords other than the toggle still reach the editor.

Keyboard stepping moves between whole regions: an open picker, the toolbar, each pane's tabs, breadcrumb, and text, the sidebar panels, and the status line. Use the pointer to reach a single button or plugin node.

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
| `status_line`, `toolbar` | Not reported as targets. The host treats the `status` and `toolbar` layout regions as these surfaces, so inspecting either offers a working replacement template. See [Replace the status line and the toolbar](chrome.md). |

`vault_graph` also covers the knowledge graph card in the sidebar and the graph view (`mini-graph*`, `graph-*`).

### Plugin controls

`plugin:<name>` is the target for anything a third-party (non-built-in) plugin draws. That covers its sidebar and canvas panel nodes and its chips in the toolbar, status line, and tab strip. It also covers its gutter and inline items, its context menu rows, and its blocks inside a source pane. A plugin that replaces a built-in surface also reports `plugin:<name>`, because the user pointed at the plugin's own view.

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
