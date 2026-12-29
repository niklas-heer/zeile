# Upgrading to Zeile 1.8

Keep your configuration and installed plugins when you replace the app or CLI. Save your documents before closing Zeile. A session remembers where you were working and has no copy of unsaved text.

If you maintain a plugin, run these checks with the new binary before you install an update.

```sh
zeile plugin check examples/task_board/src/task_board.mr
zeile plugin test examples/task_board/src/task_board.mr
```

Substitute your own entry file for the example. Read the capability list. Zeile asks for approval when a plugin reaches a new host function, including through a shared module.

## What stays compatible in 1.x

The public interface is the Morrow source in [editor.mr](../plugins/editor.mr). Zeile compiles your source with the interface it ships. Distribute source with your plugin. Compiled programs, Rust internals and rendered element keys are private to each build.

- Keep using the documented host calls and existing record fields. New optional record fields have defaults. Give matches over editor enums a fallback arm so they can handle new variants.
- Zeile 1.8 reads version 1 [plugin bundles](sharing.md), [environment bundles](environments.md) and sessions. Older builds can lack the functions a newer bundle uses. Tell recipients which version you tested.
- Permission checks and resource limits still apply. A change to a limit or a validation rule can require an update to your plugin. Zeile keeps approval prompts and recovery controls under native control. A plugin may draw the command palette, but Zeile keeps its keyboard, its search and what a choice does.

## Moving from 1.8

You can now [restyle every part of the window](styling.md), and plugins can [change keys, commands and popups](overrides.md). Your configuration, themes and plugins work as before, and nothing looks different until you set a style.

`Ctrl+Alt+Escape` now also switches off the styles, keys, command changes and popups of installed plugins. It also ends a plugin mode and a typing filter. A second press brings everything back except those two. Before, it only paused live changes, and a second press did nothing.

Programs that talk to a live session as in 1.8 need no change. For the new style rules, `null` for one property takes back that property. A rule with only a part and a state takes back everything the session set there.

`zeile plugin check` now also refuses `keys` and `advice` that the editor would not use.

## Moving from 1.7

Copying, cutting and deleting now put the text on the clipboard you share with your other apps, in every keymap. `y`, `d` and `x` in Helix and Neovim do this too, and `p` pastes what another app copied. So if you delete text in Zeile, it replaces what you copied before.

If you start Zeile without a file from the Dock or in your home folder, no folder is open. The file picker and the text search are then empty until you choose **Open Folder** on the start page or run `zeile` with a folder. Run `zeile ~` to work in your home folder as before.

## Moving from 1.6

You can now [change an open window](live.md) with a coding agent or your own Morrow code. Nothing can connect until you allow it, so you have nothing to set up or turn off. Press `Ctrl+Alt+Space` (`Cmd+I` on a Mac) to try it. Zeile takes these keys before your plugins do. If a plugin of yours uses one of them, give it another key.

On a Mac, Option shortcuts now follow the letter on your keyboard. Where Option types a character that you need, such as `@` on a German keyboard, use `Option+Cmd` with the key for the shortcut. Press `Shift+F1` to see them.

## Moving from 1.5

Press `Shift+F1` or choose **?** on the toolbar. Search by action, key or mode. Hold Alt (Option on Mac) for a quick look. The editor rows follow the active keymap. On a Mac, Option can also type a character such as `@`. Where it does, [hold Command as well](agent-studio.md#shortcuts-on-a-mac) to use the shortcut. Try `zeile --scene shortcuts` to see the guide.

On macOS, choose **Zeile → Check for Updates…**, open **Updates…** in Settings or search for “check for updates” in the command palette. The direct app opens Sparkle. A Homebrew installation offers to copy `brew upgrade --cask zeile`. If Sparkle is unavailable, the menu offers the release link.

## Moving from 1.4

Your saved threads and provider choices carry over. Open **Providers → Find models** in [Agent Studio](agent-studio.md) to refresh the list. If an older agent session cannot confirm the selected model, start a new thread with that model. Finish queued messages before you quit.

## Update your installation

Use the same channel you used to install Zeile. Run `zeile --version` in Terminal to check which command your shell found.

| Installation | Upgrade |
| --- | --- |
| Mac app from GitHub | Choose **Zeile → Check for Updates…**. If the item is missing, download 1.8 and replace Zeile in Applications. |
| Homebrew app and CLI | `brew upgrade --cask zeile` |
| Homebrew CLI only | `brew upgrade --formula zeile` |
| Arch Linux and Omarchy with the nheer repository | `sudo pacman -Syu nheer/zeile` |
| Standalone archive | Replace the extracted directory, including its examples and guides. |

The downloaded Mac app can also install the CLI. Choose **Zeile → Install zeile Command in PATH…** to create a link in `~/.local/bin`. If your shell cannot find it, add `export PATH="$HOME/.local/bin:$PATH"` to `~/.zshrc` and open a new terminal. To remove the link, check its destination with `ls -l ~/.local/bin/zeile` first. Remove only the link you created.

Homebrew provides its own command. Choose either the cask or the formula. When switching installations, use `type -a zeile` to check for an older command earlier in your PATH.

## Moving from 1.2

Open [Agent Studio](agent-studio.md) and choose **Providers** to check which tools Zeile found. Choose **Set path** for a CLI installed outside the usual folders. You can keep using your existing CLI sign-in. If you have an ACP adapter in `ZEILE_ACP_ARGV`, choose **Custom ACP**.

On macOS, the window controls now sit above the editor toolbar. If you set a font explicitly, Zeile keeps your choice.

## Moving from 1.1

The `Split` widget, key capture and timers need Zeile 1.2. Keep a fallback arm in matches on `NodeKind`. Before enabling a plugin that reads workspace files or uses HTTPS, review its [data access](data-services.md). Each destination needs a local grant, even if you have already approved the plugin.

## Morrow 1.3 compatibility

Zeile 1.8 embeds Morrow 1.5.0. Restart Zeile to rebuild its in-memory plugin cache from source. Keep your approval file. Zeile checks the host functions each plugin reaches when it loads.

Use the matching [editor interface](../plugins/editor.mr) when you check plugins outside Zeile. Older Morrow compilers reject its recursive `UiTree` record. To support Zeile 1.0.0 too, test your plugin with that binary and its own interface before sharing it.

## Recover a setup

If you replaced the toolbar or status line, choose **Default** on the bar. For other replacements, open **Customize tools** and choose the built-in version. After a `zeile env switch`, close Zeile and run `zeile env rollback` to restore the previous setup. A profile launched in a separate window leaves the default setup alone.

## Check older plugins from a source checkout

With the release tags available locally, run `scripts/check-upgrades /path/to/zeile`. It extracts the bundled plugins and example projects from 0.9.0 through 1.6.0 into a temporary directory. It compiles each original entry file and runs its inline tests against the new editor. It also previews and imports the gallery environments from 0.14.0, 1.0.0, 1.1.0, 1.2.0, 1.3.0, 1.4.0 and 1.5.0 into a temporary profile directory. Test your own integrations and saved state separately.
