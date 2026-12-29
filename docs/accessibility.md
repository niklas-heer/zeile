# Accessibility: keyboard and screen readers

Press F6 to reach plugin controls without a mouse.
The route uses F6, which no keymap preset binds, so Vim, Helix, VS Code and Zed keys all keep
working in the editor.

## The route

| Key | Where focus goes |
| --- | --- |
| F6 | Cycle through the visible plugin groups, dock grips and editor |
| Shift+F6 | The same cycle, backward |
| Escape (on a control or the grip) | Back to the editor |

When you return to the editor, the caret and selection are exactly where you left them.
When you go back to the plugin controls, focus lands on the control you last left with F6 or
Escape. If that control is gone, focus lands on the first control in the sidebar.

Focused controls and the grip draw a focus ring.

## Using controls

| Key | Action |
| --- | --- |
| Tab / Shift+Tab | Next or previous control |
| Enter | Press a button or flip a switch |
| Space | Flip a switch |
| Arrows | Move a focused slider |

Letters, digits and editor keys such as `j`, `dd` or `i` stay with the focused control. They
never move the caret or change the buffer. Ctrl and Super chords still run the editor's global
commands, such as the command palette.

A focused text field keeps all typing. Escape or F6 leaves it. In the Ask field, Tab lists the agents that can get your request. The arrow keys choose one, and Enter takes it.

## Changing the look

You can restyle everything without a mouse. Press Ctrl+Shift+I (Cmd+Shift+I on macOS), then S.

| Key | Action |
| --- | --- |
| Tab / Shift+Tab, then Enter | Choose a region of the window |
| / | Find any part by name |
| C | Find a named colour |
| Up / Down, Page Up / Page Down | Move through the list. The text field keeps the focus, and a screen reader follows the chosen row |
| Enter | Open the chosen part or colour |
| Tab / Shift+Tab | Next or previous control in the card. The card scrolls to it |
| Arrows | Change a focused number or colour slider |
| Escape | Go back one step |

The card always uses the plain theme, so you can read it whatever you change.

## Resizing the sidebar

Focus the grip with F6 from the controls, or with Shift+F6 from the editor. Then:

| Key | Action |
| --- | --- |
| Arrow toward the editor | Grow the sidebar by 16 px |
| Arrow away from the editor | Shrink it by 16 px |
| Shift+arrow | Resize by 64 px |
| Home | Go back to the configured size |

A floating sidebar resizes from its corner: Left and Right change its width, Up and Down its
height. Like dragging, keyboard resizing lasts for this session and never rewrites
`config.mr`. The size stays between the `layout.sidebar_width` and `layout.sidebar_height`
limits.

## Trusted prompts

While a capability approval or quit confirmation is open, focus leaves the sidebar and every
key goes to the prompt. F6 cannot move focus behind the prompt, so no plugin control can be
pressed until you have answered it. The same holds while the command palette or another
overlay is open.

Questions of an agent are different: whether a client may connect, or a live module may do more.
They open on their own, so they take no key at first. Any key goes where it went before, and the
question waits in the live bar. Press F6 while the window is open to answer with the keyboard, or
press F6 until you reach **Review** in the bar. Deny is chosen first. Tab and the arrow keys
choose, Enter answers after half a second, and Escape leaves the question for later.

## More places to use the keyboard

F6 reaches canvas panels, source panes with interactive blocks, panel buffers, toolbar and status actions, tab actions and extra docks. Use Tab within a group. Shift+F10 opens the plugin context menu in a source pane. Enter runs the focused action.

On a floating grip, Alt+arrow moves the panel. Focus an extra panel title and press Enter to change its edge. Tab to **Detach** and press Enter for a separate window. F6 focuses its controls. Close the window to dock it again. Tab to **Close** and press Enter to close the panel.

Panels that share a column can become tabs. F6 stops at the tabs. Choose one with Tab and press Enter to show it.

In a small window the panels fold into a bar above the status line. F6 stops at this bar too. Choose a name with Tab and press Enter. The panel opens over your code and takes the focus. Escape folds it and returns to the editor. If you are in a text field of the panel, the first Escape leaves the field.

Agent Studio, Git Workbench and Config Studio keep their own shortcuts while they fill the window.

## Screen readers

While a screen reader or another assistive tool is running, Zeile gives it each text pane as one text field. The field has the name of the file, the source text, the caret and the selection. A reader can follow the caret by character, word and line, move it, select text and type into the file. Rich Markdown is read as its source.

- Zeile says the new mode when you switch between Normal, Insert and Select.
- In Normal mode the block cursor counts as a caret. A selection is longer than one character.
- In the command palette, the pickers and the `:` line, the reader follows the text you type and the chosen row.
- In files over 64 KB, the field holds about 32 KB around the caret. It moves along with the caret.

Zeile adds the field only while something reads the window. The suggestions while you type, Agent Studio, Git Workbench and Config Studio do not report a cursor position yet.
