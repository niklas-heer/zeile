# Share code between Morrow plugins

Put a helper or panel component in `~/.config/zeile/modules/<name>.mr`. Any of your plugins can then `import shared.<name>` and call it. Zeile compiles the shared module into each plugin that imports it, so permission prompts still show everything the plugin can do.

## Example

Two plugins show a header with a count. The header lives in one shared module.

Save this pure helper in `~/.config/zeile/modules/text_kit.mr`.

```morrow
import std.text as t

pub pure fn badge(label: String, count: Int) -> String {
    label + " " + t.pad_left(count.to_string(), 3, "·")
}
```

`~/.config/zeile/modules/panel_kit.mr` holds a panel component. It can import `editor`, `std.*` and other shared modules.

```morrow
import editor
import shared.text_kit as text

pub fn header(title: String, count: Int) -> editor.UiNode {
    editor.UiNode(id: "header", kind: editor.NodeKind::Header, text: text.badge(title, count))
}

pub fn panel(title: String, count: Int) -> editor.PluginView {
    editor.PluginView(
        title: title,
        panel: editor.UiDocument(roots: [0], nodes: [header(title, count)]),
    )
}
```

Use the component in `~/.config/zeile/plugins/notes.mr`.

```morrow
import editor
import shared.panel_kit as kit

pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope { state }
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { kit.panel("Notes", 7) }
```

A second plugin, `todos.mr`, can call `kit.panel("Todos", 12)` the same way. The test `crates/zeile-plugin-host/tests/shared_modules.rs` runs this exact setup.

## How it works

- Morrow parses the imports before Zeile reads any helpers. An import inside a comment or a quoted code sample cannot load a file.
- `import shared.panel_kit` reads `panel_kit.mr` from the shared modules directory. Zeile also reads the modules that file imports.
- The plugin and its shared modules become one Morrow program. A plugin's `init`, `update` and `view` must still be defined in the plugin file. A shared module can't supply them.
- Zeile reads only the shared modules a plugin imports. Other files in the directory are ignored.
- Built-in plugins never import shared modules, so a file you add can't change them.

## Permissions

Capability checks see through shared modules. When a plugin calls a shared helper that calls `editor.buffer_path()`, the plugin asks for permission to read the buffer path. A plugin that only calls pure helpers asks for nothing extra.

The approval hash covers the plugin file and the name and text of every shared module it uses. A plugin without shared imports keeps the same hash as before, so existing approvals stay valid.

When you edit a shared module, Zeile checks every plugin that imports it before reloading.

- If the edit adds no new capability, the new version replaces the old one without a prompt.
- If the edit adds a capability, Zeile asks again. The approved version keeps running until you agree. The prompt lists the shared modules involved.

## Rules and limits

- Module names use lowercase letters, digits and `_`, like plugin names. `shared.text_kit` is valid. `shared.Text`, `shared.a.b` and anything with `/` or `..` are refused before Zeile reads a file.
- Zeile reads regular files only. A symlink in the shared directory is refused, so a link can't pull in a file from elsewhere.
- The directory comes from the host, not from a plugin. Plugin projects you download can import shared modules by name, but they can't point Zeile at another directory.
- One plugin can use at most 32 shared modules, counting indirect imports. Each module can be at most 256 KiB, and all of a plugin's shared modules together at most 1 MiB.
- `editor`, `main` and `std.*` are reserved. Shared modules always live under `shared.`.
- Zeile never fetches modules from the network.

## Config

`config.mr` can import shared modules too, through `zeile_protocol::eval_config_with_modules`. `config()` must stay pure through every helper it calls. A config that reaches an `editor.*` function through a shared module is rejected like any impure config.

## API for hosts

Use `zeile_protocol` to resolve modules and compile source sets.

| Item | Purpose |
| --- | --- |
| `SharedModuleDir::new(dir)` | Read `shared.<name>` from `<dir>/<name>.mr`. `list()` names the modules there. |
| `InMemoryModules`, `NoModules` | Module providers for tests, editor buffers, or no shared modules. |
| `resolve_shared(source, &provider)` | Read a source and every shared module it imports. Returns a `ResolvedSource`. |
| `ResolvedSource::compile_plugin` / `compile` | Compile with the shared modules. |
| `ResolvedSource::sha256()` | Approval hash that covers the dependencies. |
| `eval_config_with_modules(source, &provider)` | Evaluate `config.mr` with shared modules. |

Use `zeile_plugin_host` to load and reload plugins.

| Item | Purpose |
| --- | --- |
| `PluginSupervisor::set_shared_modules_dir(Some(dir))` | Let user plugins import from `dir`. Without it every `shared.*` import fails. |
| `PluginSupervisor::plugins_importing(name)` | User plugins that import `shared.<name>`. |
| `PluginSupervisor::reload_shared_dependents(name)` | Reload those plugins after the module changed. |
| `ApprovalRequest::shared_modules`, `LoadedPlugin::shared_modules` | Shared modules in a pending approval or a running plugin. |
| `authoring::check_source_with_modules` | Check a draft that imports shared modules. |
| `authoring::PreviewSession::start_with_modules` | Preview such a draft in the sandbox. |
