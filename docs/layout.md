# Arrange the editor layout

Move the toolbar, the status line and the tab strips, dock the sidebar on the left, or open a plugin panel in the sidebar when Zeile starts. You set all of this in the `layout` field of your `config.mr`. The file stays pure Morrow, so a typo is a compile error, not a broken window.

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
| `sidebar` | `Right`, `Left` | `Right` | The window edge the sidebar docks to. |
| `sidebar_width` | 220 to 560 | 316 | The sidebar width in pixels. |
| `rail_switcher` | `true`, `false` | `true` | The row of view icons at the top of the sidebar. |
| `sidebar_panel` | a plugin name or `""` | `""` | A plugin panel to open in the sidebar at startup. |

`toolbar`, `status` and `tabs` take an `editor.BarPosition`. `sidebar` takes an `editor.SidebarSide`.

When the toolbar and the status line share an edge, the toolbar is the outer bar. Your other settings can still hide parts of the layout.

- `minimal_chrome: true` hides the toolbar wherever the layout puts it.
- Zen mode (`space z` in the Helix keymap) hides all chrome until you leave it.
- Compact chrome folds the breadcrumb into the tab strip. With `tabs: Hidden` it shows no path.

## Open a plugin panel at startup

Set `sidebar_panel` to the name of a loaded plugin. Built-in panels such as `"outline"`, `"diagnostics"`, `"git_status"` and `"files"` work, and so does your own plugin when it is listed in `plugins`. The panel uses the plugin's `view`, the same one `:panel NAME` opens.

Zeile never closes a panel you opened yourself to make room for it. If you change `sidebar_panel` while Zeile runs, the old panel closes and the new one opens.

A plugin that hasn't been approved yet asks for its permissions first, as it does from `:panel`. A plugin that isn't loaded leaves the sidebar closed and shows a warning in the status line.

## Get back to a usable window

You can still use commands when the bars are hidden.

- A hidden status line comes back at the bottom while the `:` or `/` prompt is open, so you always see what you type.
- Errors still show as toasts when the status line is hidden.
- Hiding the tabs or the sidebar icons removes no commands. `space b` lists open files, and `:panel NAME` opens any panel.
- A `config.mr` that fails to compile, such as `sidebar_width: 9000` or `editor.BarPosition::Left`, leaves the previous layout active. The error names the field and its range.

To restore the classic arrangement, delete the `layout` field. You can also set it to `editor.EditorLayout()`.

## The Config Studio and your layout

You edit `layout` in `config.mr` itself. The Config Studio has no controls for it, but it keeps your layout. When you change another setting there, Zeile rewrites `config.mr` and writes `layout` back with the fields you changed. Before it replaces the file, it checks that the new file loads to the same settings. A hand-written `config.mr` is first copied to `config.mr.bak`.
