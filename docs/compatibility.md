# Upgrading to Zeile 1.3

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
- Zeile 1.3 reads version 1 [plugin bundles](sharing.md), [environment bundles](environments.md) and sessions. Older builds can lack the functions a newer bundle uses. Tell recipients which version you tested.
- Permission checks and resource limits still apply. A change to a limit or a validation rule can require an update to your plugin. Zeile keeps approval prompts, the command palette and recovery controls under native control.

## Moving from 1.2

Open [Agent Studio](agent-studio.md) and choose **Providers** to check which tools Zeile found. Choose **Set path** for a CLI installed outside the usual folders. You can keep using your existing CLI sign-in. If you have an ACP adapter in `ZEILE_ACP_ARGV`, choose **Custom ACP**.

On macOS, the window controls now sit above the editor toolbar. If you set a font explicitly, Zeile keeps your choice.

## Moving from 1.1

The `Split` widget, key capture and timers need Zeile 1.2. Keep a fallback arm in matches on `NodeKind`. Before enabling a plugin that reads workspace files or uses HTTPS, review its [data access](data-services.md). Each destination needs a local grant, even if you have already approved the plugin.

## Morrow 1.3 compatibility

Zeile 1.3 embeds Morrow 1.3.0. Restart Zeile to rebuild its in-memory plugin cache from source. Keep your approval file. Zeile checks the host functions each plugin reaches when it loads.

Use the matching [editor interface](../plugins/editor.mr) when you check plugins outside Zeile. Older Morrow compilers reject its recursive `UiTree` record. To support Zeile 1.0.0 too, test your plugin with that binary and its own interface before sharing it.

## Recover a setup

If you replaced the toolbar or status line, choose **Default** on the bar. For other replacements, open **Customize tools** and choose the built-in version. After a `zeile env switch`, close Zeile and run `zeile env rollback` to restore the previous setup. A profile launched in a separate window leaves the default setup alone.

## Check older plugins from a source checkout

With the release tags available locally, run `scripts/check-upgrades /path/to/zeile`. It extracts the bundled plugins and example projects from 0.9.0 through 1.2.0 into a temporary directory. It compiles each original entry file and runs its inline tests against the new editor. It also previews and imports the gallery environments from 0.14.0, 1.0.0, 1.1.0 and 1.2.0 into a temporary profile directory. Test your own integrations and saved state separately.
