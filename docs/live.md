# Change Zeile while it runs

You can add a panel, a status item or a command to an open Zeile window, or change how the window looks, without a restart. Describe what you want to a coding agent, or send your own Morrow code from a terminal. Your files, cursor and undo history stay as they are.

This helps when you need a small tool for the work in front of you. It can list the open tasks in this file, map its long functions or count words in the status line. Try it, change it, and keep it if it is useful.

Run `zeile --scene live` to see an example with sample data. A coding agent has added a panel and a status item there.

A *live module* is one such addition: a small Morrow program with the same interface as a [plugin](programming.md). A *client* is whoever sends it, such as Claude Code or your terminal. Zeile asks you before a client can change anything.

## Choose where to start

| Start from | Use it when | How |
| --- | --- | --- |
| Ask field | You want an agent to build something without leaving your file | Press `Ctrl+Alt+Space`, or `Cmd+I` on a Mac, or click **Ask for a change** on the Start Page |
| Agent Studio | You already talk to an agent there | Click **Live off** below the message field, or press `Alt+E` (`Option+Cmd+E` on a Mac) |
| Terminal | You want to write Morrow yourself | Run `zeile live` |
| Claude Code, Codex or another agent outside Zeile | You work with that agent in its own window | Add `zeile mcp` to it |

### Ask field

Press `Ctrl+Alt+Space`, or `Cmd+I` on a Mac. Type what you want and press Enter. You can also find it in the command palette: search for “change” or “ask”. A longer request wraps, and `Shift+Enter` starts a new line. The field shows which agent gets your request. The first one starts a new thread with your default provider. That thread may change the window but not your text.

To ask another agent, press `Tab`, choose it with `Up` and `Down`, and press Enter. You can also click the name of the agent in the field. The list has the installed agents that can change the window. Your choice is for the next request, and later requests go to the agent you asked last. If you choose a new default provider in Agent Studio, it gets the next request too.

What an agent made belongs to its thread, and no other agent can change it. When you ask another one, Zeile starts a new thread for it and hands over the panels and the list of changes. It does not hand over the [keys](#try-a-key) or what you allowed: a panel that may edit your text or run commands stops, and Zeile asks you again. A panel may also know something it read with such a permission, for example text from your terminal. The new agent then sees the code of the panel, but not what it shows or stored. To change that panel it has to ask you for the same permission first. It can also remove the panel or build another one. The new agent also has to read code you wrote yourself before it can replace it. **Live** then goes off in the first thread. Zeile does this only when you ask, and never while the first agent works. Let it finish or choose **Stop** first.

An empty field has a few ideas that fit the open file. Choose one with `Down` and Enter, or click it. It goes into the field, so you can change it first. Press Enter again to send it. `Up` brings back what you asked before in this window, and `Down` returns to what you were writing.

The agent works in the background. The bar at the bottom shows what it does, and **Stop** ends its work. What it changed until then stays. If another request of yours was waiting, a message offers it again. When it is done, a message says what is new, or that nothing changed. If you undo that change, the message goes too. **Show** takes you to the new panel, and **Ask for more** opens the field again. If the agent asks you something, choose **Answer**. The question then stands above the field. If the change still needs your permission, the message says so instead, and shows the result after your answer.

You need Claude Code, Codex or Pi for this. OpenCode and other agents that you [added to Agent Studio](agent-studio.md#let-an-agent-change-the-window) are in the list too. If none is installed, the field says so and looks again each time you open it.

To talk about something you see, press `Ctrl+Shift+I` in the field and click it. Your request then names that control. On a Mac, `Cmd+Shift+I` works too.

`Ctrl+Option+Space` opens the field on a Mac too, unless macOS uses it to choose the next input source. `Cmd+I` always works.

Start with `=` to evaluate Morrow instead. `= 65 / 7 - 2` shows `7 : Int`.

### Agent Studio

Agent Studio has the same feature for each thread, with the choices **Off**, **Window** and **Window and text**. The [Agent Studio guide](agent-studio.md#let-an-agent-change-the-window) lists the agents that can use it.

### Terminal

Open a project in Zeile. Then run this in a terminal in the same folder:

```sh
zeile live
```

Zeile shows who asks and a code. Check that the terminal shows the same code and choose what to allow. The [walk-through](#build-a-panel-in-five-minutes) continues from here.

If several windows are open, Zeile picks the one whose folder contains your current folder. `zeile live list` shows them all, and `--instance PID` chooses one.

### Claude Code

Add Zeile's tools once, for all your projects:

```sh
claude mcp add --scope user zeile -- zeile mcp
```

### Codex

```sh
codex mcp add zeile -- zeile mcp
```

Start the agent in your project's folder and ask it for something, such as “Show the open tasks of this file in a panel in Zeile”. When it first uses one of the tools, Zeile asks you in its window, and the agent tells you the code to compare. The agent may also ask you to allow the tool itself. That is its own setting.

Other agents work too if they support MCP, the protocol that gives agents tools. Use `zeile` as the command and `mcp` as its only argument.

## Build a panel in five minutes

This panel lists the lines with `TODO` in the open file. Click one to go there.

1. Save this as `todos.mr` in your project's folder:

   ```morrow
   import editor

   pub pure fn init() -> editor.StateEnvelope { editor.StateEnvelope() }

   pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
       editor.buffer_path, editor.jump_to,
   ] {
       if let editor.Event::Action(a) = ev {
           let _ = editor.jump_to(editor.buffer_path(), a.int_arg)
       }
       state
   }

   pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [
       editor.line_count, editor.line_text,
   ] {
       let mut rows: List<editor.UiNode> = []
       for line in 0..editor.line_count().min(2000) {
           let text = editor.line_text(line).unwrap_or("")
           if text.contains("TODO") {
               rows.push(editor.UiNode(
                   id: "todo." + line.to_string(), kind: editor.NodeKind::ListItem,
                   text: text.trim(), detail: (line + 1).to_string(),
                   action: Some(editor.Action(name: "open", int_arg: line)),
               ))
           }
       }
       editor.PluginView(title: "To do", panel: editor.list_panel("sidebar", rows))
   }
   ```

2. Open a file with a few `TODO` comments in Zeile. Run `zeile live` in a terminal in the same folder. Compare the code and choose **Allow the interface only**.

3. Evaluate something at the prompt. The answer comes from the open window:

   ```text
   zeile> editor.line_count()
   21 : Int
   ```

4. Show the panel, and update it each time you save `todos.mr`:

   ```text
   zeile> :watch todos.mr --at right
   live_todos · generation 1 · running · 11.3 ms
   ```

   The panel appears on the right. In a narrow window it folds into a bar above the status line, and a click on its name opens it. Click a line in it. The cursor goes there.

5. Type a new `TODO` comment in your file. The panel does not show it yet, because a module draws again only when you use it. Add this line below `import editor` in `todos.mr` and save:

   ```morrow
   pub pure fn extensions() -> editor.Extensions { editor.Extensions(live: true) }
   ```

   The prompt reports `generation 2`, the second version. The panel now follows your typing.

6. Make a mistake. Write `pannel:` instead of `panel:` in the last line of `view` and save:

   ```text
   The source did not compile, so nothing changed. Fix this and send it again: E0206: record `PluginView` has no field `pannel`; hint: did you mean `panel`?
   error 30:39: E0206: record `PluginView` has no field `pannel`; hint: did you mean `panel`?
   ```

   The panel in the window keeps working. Correct the word and save again.

7. Try another look and take it back:

   ```text
   zeile> :style theme zeile-light
   zeile> :undo
   ```

8. Click **Keep** in the bar at the bottom of the window. Zeile lists what the plugin may do and asks you to allow it. Once you do, `todos` is an ordinary plugin, and it is still on the right after a restart.

Type `:quit` to leave the prompt. To remove the plugin later, run `zeile plugin remove todos` and delete `todos` from `config.mr`.

Type `:help` at the prompt for all commands. `:api` followed by a word searches the plugin interface, such as `:api Meter`. `:look todos` prints what the panel shows, and `:send todos open 13` tries the button of line 14. This is only a test press: Zeile reports what a real one would do, such as moving the cursor, and does not do it.

`:look todos --image todos.png` also saves a picture of the panel. A coding agent gets the same picture when it looks at its module, so it can fix the layout before it says it is done. The picture shows the module and what it draws, never the rest of your window. Your agent's program draws it, not Zeile, so your window stays as fast as before.

## Use it in scripts

Each command also works on its own:

```sh
zeile live eval 'editor.buffer_path()'
zeile live put todos.mr --at right --note "List open work"
zeile live look todos --image todos.png
zeile live api timer
```

Zeile asks you again for every command, except for `api` and `list`, which change nothing and need no permission. Use the prompt or `zeile live put todos.mr --watch` if you want to answer once. Add `--json` for output that a program can read.

The exit status is 0 when it worked, 1 when Zeile refused the change or it failed, 2 for wrong usage and 3 when there is no window or you said no.

`--at` takes `left`, `right`, `top`, `bottom`, `floating`, `surfaces` or `replace:` with the name of a [part of the window](chrome.md). Use `surfaces` for a module without a panel, such as a status item. This is also the default.

`zeile live look` only works for modules that the same client made. From a terminal you cannot look at a panel that an agent made: Zeile answers that it “belongs to another session”.

## Undo, pause, keep or end

While a client is connected or a live module runs, a bar at the bottom of the window shows the last changes. Press `F6` until you reach it with the keyboard. On most Mac keyboards that is `Fn+F6`.

| Action | What it does | Command line |
| --- | --- | --- |
| **Undo** | Takes back the last change: code, saved state and place. To go back further, click an older change in the bar and choose the button that undoes the newer ones. | `:live undo` |
| **Edit code** | Opens the code of a module in a tab, so that you can [change it yourself](#edit-the-code-yourself). | `:live edit todos` |
| **Pause** | Hides and stops all live modules, look changes and keys, and refuses new ones. Your files are not affected. | `:live pause` |
| **Resume** | Brings them back. | `:live resume` |
| **Keep** | Turns live modules into plugins after you approve them. Nothing is written to your plugins folder before that. If only the look changed, it writes that to `config.mr`, and if only keys changed, it writes those. If the look changed too, it asks about the modules first and then offers **Keep the look**. | `:live keep` |
| **Keep the look** | Writes look changes to `config.mr`. Click a look change in the bar to find this button. | `:live keep look` |
| **Keep the keys** | Writes the keys a client bound to `keybindings` in `config.mr`. A key that does not work now, or would not do the same from there, is left out, and Zeile names it. Click a change of keys in the bar to find this button. | `:live keep keys` |
| **End** | Stops the agents, disconnects the clients and removes everything you did not keep. The button asks for a second click if there is something to lose. | `:live end` |

`Ctrl+Alt+Escape` (`Ctrl+Option+Escape` on a Mac) works at any time and in every window, also while Zeile asks you something. It switches off the styles, keys, command changes and popups of every plugin and pauses live changes. What you set in `config.mr` stays. While plugins are off, nothing they show takes your keys, so you can always edit your text. A panel in the sidebar still works when you go to it yourself, with a click or `F6`. Use it when something gets in your way. It also ends a [plugin mode](editing-layers.md) and a typing filter, which you start again yourself. Press it again to bring everything else back. If live changes were paused before, they stay paused. If a client is just asking to connect, this also denies it.

**Resume**, `:live resume`, or Enter in the Ask field once you typed a wish also bring everything back.

`:live end` ends at once, without a second question.

If you wrote `config.mr` yourself, Zeile does not edit it. **Keep** then shows you the line to add.

To put a panel aside without removing it, [close it](layout.md#close-a-panel-and-open-it-again) with the `x` in its header or with “Close panel” in the command palette. The module keeps running, and its changes stay in the bar. Search for “Open panel” to get it back. New versions of the module do not open it. Zeile tells the agent that you closed it.

A live module stays when its client disconnects. You can still undo, keep or end it.

## Try a key

A client can bind keys for as long as its session lasts. Type this at the `zeile live` prompt, or ask an agent for it:

```text
zeile> :bind C-y toggle_zen_mode
zeile> :bind insert:C-j move_down
zeile> :bind g k move_up
zeile> :bind C-y null
```

A key counts in normal mode unless you put `insert:` or `select:` in front. The command is one you could write in `keybindings`, or `MODULE:COMMAND` for a command of a live module. `null` gives the key back. `:api bind` followed by a word searches the commands and says which ones are sealed.

A key that did nothing before works at once. If a key already does something, Zeile asks you first and shows the key, what it does now and what it would do. The shortcuts for copy, cut and paste count too.

Zeile also asks about a free key when its command matters more than the key. That is a command that [cannot be taken](overrides.md#what-cannot-be-taken), such as undo or quit, one that throws unsaved changes away, and a command that can run something of a plugin the client did not make. `plugin_mode` and `plugin_key_action` can do that as well. The question names the command.

Your yes holds until you undo the change or end the session. If you hand the work to another agent, the keys go.

When a module goes, the keys that ran its commands do again what they did before. They are not kept either. If the client adds the module again, they work again.

Your yes is only about what you were shown. If you later bind the same key in `config.mr`, choose another keymap or add a plugin that uses it, the key does what you set up. Zeile then asks whether the client may take it again. The other keys of the client go on. This is the same for the keys of a live module.

A client cannot take `Escape`, or a key that saves, undoes, deletes a character, quits, opens the command palette or gives you back a working Zeile. If one key of a request is wrong, none of them changes.

## Change something you kept

Ask an agent for the change as before, such as “make the timer 15 minutes”. The new version takes the place and the size of the one you kept and goes on with its state. A panel you closed stays closed. Your plugin rests meanwhile. **Undo**, **Pause** and **End** bring it back, and so does a version that keeps failing.

Choose **Keep** to have the new version next time too. Zeile asks before it replaces the file of the plugin.

What the new version stored is only added to your plugin when you choose **Keep**, in the project where it was stored. If your plugin stored something else there meanwhile, for example during a pause, your plugin's value stays and Zeile tells you.

This works for plugins that you kept from a live session, in this version of Zeile or a later one, as long as nobody changed their file. If you edited the file yourself, a client cannot take the place of the plugin. The agent then has to change the file. If you edit it while a change runs or waits for your answer, your plugin comes back with your edit, next to the change. **Keep** then installs the change under another name. Clients cannot change any other plugin.

A plugin may know something that an earlier version read with more permissions, such as text from a terminal. A client that may not read that itself cannot see the state of the plugin or what it stored. The same goes for what the plugin stores after you changed its file. Its new version then starts from `init`.

To change it yourself, type `:live edit todos`, or search for “Edit kept module” in the command palette. That opens the file of the plugin.

## Edit the code yourself

You do not need an agent for a small change to a module. Click its change in the bar and choose **Edit code**. You can also type `:live edit todos`, or search for “Edit live module” in the command palette. `:live edit` without a name opens the module that changed last.

The code opens in a tab such as `todos.mr (live)`. Save it as you save a file, and Zeile checks it, runs its tests and replaces the running version. The state stays. The timeline lists the change as yours, and **Undo** takes it back.

If the code has an error or a test fails, the running version stays. Zeile marks the line and checks again while you type. If your code needs another permission, Zeile asks you, as it does for an agent. Your text counts as unsaved until you say yes.

An agent may change the same module while you edit it:

- Without unsaved edits, the tab shows the new code at once.
- With unsaved edits, your text stays. When you save, choose **Use Mine** to replace the agent's version, or **Use Theirs** to show it in the tab. You can undo both.
- An agent that has not seen your version cannot replace it. It has to read your code first. It cannot undo your version or remove the module while your version runs.

Your edits last as long as the module. To have them next time, choose **Keep**. The tab then becomes the file of the plugin. Edits you have not saved are not part of the kept version: they stay in the tab until you save it. If the module goes away, your code stays in the tab as unsaved text. Zeile asks before it closes while a module runs your version and you have not kept it.

## What a client may do

You choose one of two answers when a client connects.

- **Allow the interface only.** The client can add panels, items, marks and commands. It can change the look, [bind most keys that did nothing before](#try-a-key), move the cursor, and read the open file. It also sees the file names, Git status and problems of your project and your usage statistics. It can store data of its own. It cannot change your text.
- **Allow the interface and text edits.** The same, and its buttons may edit open files when you press them.

You can allow a client less when it connects again, or switch a thread in Agent Studio to **Window**. That also counts for what it made before. A module that edits text then stops, and Zeile asks you whether it may go on. Until you say yes, the client does not see what the module shows either. If you say no, the version before it comes back. Your no counts for one version, even when the one before has the same code. If that one needs your permission too, Zeile asks you about it next. The module goes when there is no earlier version.

Your answer is always about the version you were shown. If a new version of the module waits as well, a no to it leaves the one before in place, and Zeile asks about that one separately.

If you choose **Deny**, Zeile refuses that client for 20 seconds without asking you again. An agent that you started outside Zeile has to be restarted before it can ask once more.

Some things need another answer from you for each module:

- edit an open file, if you allowed the interface only
- change what a key or a built-in command does
- read other files, fetch a web page, or read a terminal, a pull request or an agent's conversation
- run something in a terminal, change Git or a pull request, or switch the project
- send a signal to an installed plugin

Zeile asks you in a window. This window opens on its own once, after you have not typed for three seconds. It never takes the keyboard. Every key does what it did before, also Enter and Escape: the window goes away, and the question waits in the live bar. There it says who needs your permission.

You can answer in three ways:

- Click **Deny** or **Allow** in the window.
- Press `F6` while the window is open. Now it has the keyboard.
- Choose **Review** in the live bar. This opens the window with the keyboard in it.

The window names every key, command and popup it is about. If the list is long, scroll it, or press `Page Up` and `Page Down`.

With the keyboard in the window, **Deny** is selected first. Choose with `Tab` or the arrow keys, wait half a second and press Enter. If you press Enter too early, your choice stays and the half second starts again. `Escape` closes the window without an answer, and the question waits in the bar. Letters do nothing there.

The window that asks whether a client may connect works the same way.

If you deny this, the agent cannot send the same code again on its own. Ask the agent for it again if you change your mind, and Zeile shows the question once more.

A client can never answer such a question, save your files, keep its own changes, control agents, or change a module that belongs to someone else. The only plugins it can change are [those you kept](#change-something-you-kept). It cannot replace Agent Studio either.

It can change the theme, the fonts and their size, the line numbers and indent guides, and where the bars and the sidebar sit. These changes apply until the session ends. If you change the same setting yourself, yours wins.

The settings for `:style` are `theme`, `minimal_chrome`, `zen_width`, `caret_glide`, `font_family`, `ui_font_family`, `font_size`, `line_height_pct`, `ligatures`, `nerd_font`, `line_numbers`, `relative_numbers`, `indent_guides`, `markdown_live_conceal`, `layout.toolbar`, `layout.status`, `layout.tabs`, `layout.breadcrumb`, `layout.sidebar`, `layout.sidebar_width`, `layout.sidebar_height` and `layout.rail_switcher`. The value `null` restores your own.

A client can also restyle one part of the window, such as the caret or the status line, and change a colour everywhere at once:

```sh
zeile live style editor.caret:insert shape=bar width=3
zeile live style status height=30 'bg=$accent/20'
zeile live style '$accent' '#ff8800'
```

The part comes first, with a state behind the colon if you want only that one. `$accent` is the accent colour of your theme, and `$accent/20` is the same at 20 % opacity. `null` takes something back: one property with `zeile live style status height=null`, everything you set for a part with `zeile live style status null`, or a colour with `zeile live style '$accent' null`. What you take back looks as it did without your change. `zeile live api style` lists every part with its states and what you can change, and `zeile live look` shows what this client restyled. If one part of a request is wrong, nothing changes and the answer says what to fix.

Styles stack. The theme comes first, then `config.mr`, then plugins as `config.mr` lists them, then live sessions in the order they changed the look, then what you change yourself in the [Style view](inspect.md#change-how-a-part-looks). The later one wins. A rule for a state, such as `editor.caret:insert`, wins over one for the part in general.

Clients connect through a socket in a private folder that only your user account can open. It is not reachable over the network. A program that already runs as you can still ask, so check the name and the code before you allow a client. If a new client uses the name of an earlier one, the window says which modules it would take over. It also names everything you allowed them before, with the modules in brackets, such as “Already allowed: change your text (mark, notes), read your terminal (log).” Keys are all listed, such as “change what these keys do: `C-y`, `C-j` in insert mode (2 keys)”. A yes leaves that allowed. Code you wrote yourself stays safe: the new client has to read it before it can replace it.

## When something goes wrong

- **The code has an error or one of its tests fails.** Nothing changes. The client gets the message with the line and column, and an agent usually fixes it on its own.
- **A module fails while it runs.** After three failures in five seconds, Zeile goes back to the last version that worked and shows a message. If that version may no longer run, Zeile asks you first.
- **Two changes overlap.** Your unsaved edits stay, and Zeile asks which version you want. A client that started from an older version is refused, so it cannot overwrite a newer one.
- **“no running Zeile accepts live sessions”.** Open a Zeile window first. `zeile live list` shows it when it is ready. The terminal must belong to the same user account.

## Limits

- Live changes are lost when you quit Zeile, unless you keep them.
- After **Keep**, the plugin goes on where the live module was, under the same title. It takes over the state, running timers and what the module stored with `editor.storage_set`. The state itself is not saved, so after a restart the plugin starts from `init` with what it stored. It also starts from `init` if the module changed before you approved the plugin.
- A client can run 16 modules at a time, each with up to 256 KiB of source. Up to four panels can sit at the edges of the window, your own included. Panels at the same edge [share a column](layout.md#keep-several-tools-open), and in a small window they fold into a bar.
- Undo goes back up to 20 versions of a module.
- It works on Linux and macOS. On Windows, Zeile says that live sessions are not supported.
