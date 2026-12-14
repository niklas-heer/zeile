# Arrange the editor layout

Move the toolbar, the status line and the tab strips, dock the sidebar to any window edge or let it float over your code, or open a plugin panel in the sidebar when Zeile starts. You set all of this in the `layout` field of your `config.mr`. The file stays pure Morrow, so a typo is a compile error, not a broken window.

The layout scene lets you try a different arrangement without editing your config.

```sh
zeile --scene layout
```

The sidebar sits on the left, the status line is on top, the toolbar is at the bottom and each pane shows its tabs under the text.

## Write a layout

`config.mr` lives in `~/.config/zeile/`. Add `layout` to the `editor.EditorConfig(...)` your `config()` returns. Name only the fields you change. The rest keep their defaults.

```morrow
import editor

pub pure fn config() -> editor.EditorConfig {
    editor.EditorConfig(
        layout: editor.EditorLayout(
            sidebar: editor.SidebarSide::Left,
            status: editor.BarPosition::Top,
            toolbar: editor.BarPosition::Bottom,
            tabs: editor.BarPosition::Bottom,
            sidebar_width: 280,
            sidebar_panel: "outline",
        ),
    )
}
```

Save the file. Zeile reloads it and rearranges the window at once.

## Fields

| Field | Values | Default | What it controls |
| --- | --- | --- | --- |
| `toolbar` | `Top`, `Bottom`, `Hidden` | `Top` | The command strip with the project selector, branch and quick actions. |
| `status` | `Top`, `Bottom`, `Hidden` | `Bottom` | The status line with the mode, the `:` prompt and messages. |
| `tabs` | `Top`, `Bottom`, `Hidden` | `Top` | Each pane's tab strip, above or below its text. |
| `breadcrumb` | `true`, `false` | `true` | The path and symbol row above the text. |
| `sidebar` | `Right`, `Left`, `Top`, `Bottom`, `Floating` | `Right` | Where the sidebar docks. See [Dock the sidebar](#dock-the-sidebar). |
| `sidebar_width` | 220 to 560 | 316 | The width in pixels of a left or right sidebar and of the floating panel. |
| `sidebar_height` | 120 to 720 | 260 | The height in pixels of a top or bottom sidebar and of the floating panel. |
| `rail_switcher` | `true`, `false` | `true` | The row of view icons at the top of the sidebar. |
| `sidebar_panel` | a plugin name or `""` | `""` | A plugin panel to open in the sidebar at startup. |

`toolbar`, `status` and `tabs` take an `editor.BarPosition`. `sidebar` takes an `editor.SidebarSide`.

When the toolbar and the status line share an edge, the toolbar is the outer bar. Your other settings can still hide parts of the layout.

- `minimal_chrome: true` hides the toolbar wherever the layout puts it.
- Zen mode (`space z` in the Helix keymap) hides all chrome until you leave it.
- Compact chrome folds the breadcrumb into the tab strip. With `tabs: Hidden` it shows no path.

## Dock the sidebar

`sidebar` decides where the sidebar goes. It shows the same views and panels in every place.

| Value | Where the sidebar goes | Size fields |
| --- | --- | --- |
| `Right` | A column on the right of the panes. This is the default. | `sidebar_width` |
| `Left` | A column on the left of the panes. | `sidebar_width` |
| `Top` | A strip across the window, between the top bars and the panes. | `sidebar_height` |
| `Bottom` | A strip across the window, between the panes and the terminal drawer. | `sidebar_height` |
| `Floating` | A card over the panes. The panes keep the full window width. | `sidebar_width` and `sidebar_height` |

This config floats an outline over the code when Zeile starts:

```morrow
layout: editor.EditorLayout(
    sidebar: editor.SidebarSide::Floating,
    sidebar_width: 300,
    sidebar_height: 420,
    sidebar_panel: "outline",
),
```

### Move and resize the sidebar

You can change the size and position with the mouse while Zeile runs.

- Drag the edge of a docked sidebar that faces the panes to make it wider or taller.
- Drag the floating panel's header to move it. Drag its lower-right corner to resize it.
- Double-click the header to send the floating panel back to the top-right corner. Double-click an edge or the corner to go back to the size in your config.
- Press `Esc` during a drag to cancel it.
- The `x` in the floating header closes the sidebar, like `toggle_sidebar`.

These changes last until Zeile quits and never rewrite `config.mr`. If you change `sidebar_width` or `sidebar_height` in your config, the new value replaces the size you dragged. Sizes stay inside the same limits as the config fields.

The floating panel always stays reachable. When you drag it past an edge, Zeile keeps its header and part of the card inside the window. In a small window it shrinks to fit.

## Open a plugin panel at startup

Set `sidebar_panel` to the name of a loaded plugin. Built-in panels such as `"outline"`, `"diagnostics"`, `"git_status"` and `"files"` work, and so does your own plugin when it is listed in `plugins`. The panel uses the plugin's `view`, the same one `:panel NAME` opens.

Zeile never closes a panel you opened yourself to make room for it. If you change `sidebar_panel` while Zeile runs, the old panel closes and the new one opens.

A plugin that hasn't been approved yet asks for its permissions first, as it does from `:panel`. A plugin that isn't loaded leaves the sidebar closed and shows a warning in the status line.

## Get back to a usable window

You can still use commands when the bars are hidden.

- A hidden status line comes back at the bottom while the `:` or `/` prompt is open, so you always see what you type.
- Errors still show as toasts when the status line is hidden.
- Hiding the tabs or the sidebar icons removes no commands. `space b` lists open files, and `:panel NAME` opens any panel.
- A floating sidebar never covers the whole window. Drag it aside, or close it with the `x` in its header.
- A `config.mr` that fails to compile, such as `sidebar_width: 9000`, `sidebar_height: 50` or `editor.BarPosition::Left`, leaves the previous layout active. The error names the field and its range.

To restore the classic arrangement, delete the `layout` field. You can also set it to `editor.EditorLayout()`.

## The Config Studio and your layout

You edit `layout` in `config.mr` itself. The Config Studio has no controls for it, but it keeps your layout. When you change another setting there, Zeile rewrites `config.mr` and writes `layout` back with the fields you changed. Before it replaces the file, it checks that the new file loads to the same settings. A hand-written `config.mr` is first copied to `config.mr.bak`.

## Keep several tools open

Add `panels` inside `editor.EditorLayout`. This example keeps the outline on the left and floats diagnostics over the document. The usual sidebar stays free for the Inspector.

```morrow
editor.EditorLayout(panels: [
    "outline": editor.SidebarSide::Left,
    "diagnostics": editor.SidebarSide::Floating,
])
```

Choose up to four enabled plugins. Each needs its usual approval. A plugin that already occupies the main sidebar appears there only once. Each panel starts at the configured sidebar dimensions and has its own resize grip.

Click the panel title to cycle through the four edges and floating placement. Drag the floating header to move it. Use the arrow beside the title to open a separate window on the same workspace. Close it to return the panel to its dock. Zeile pauses detached controls during prompts and closes detached windows when you switch projects. Moving a panel leaves `config.mr` untouched.
