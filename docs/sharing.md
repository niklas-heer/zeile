# Find and share Zeile plugins

You can package a plugin or theme as a single file and share it offline. Anyone with Zeile can inspect it, install it, and review its permissions.

Start with a build of Zeile that includes `plugin catalog` and `plugin pack`. If you extracted a release archive, run `./zeile` inside that folder wherever this guide says `zeile`.

## Install from the registry

Zeile 1.2 includes a curated catalog of versioned plugins. Browse the latest releases, install one version and check for a newer one with these commands.

```sh
zeile plugin registry -q triage
zeile plugin install @split_app@0.1.0
zeile plugin update split_app
```

Omit the final `@0.1.0` to install the newest version. Add `--json` to the registry command to see all available versions, required plugins and the latest bundle hash. Enable the plugin in `config.mr` and review its permissions in Zeile.

The commands fetch one [registry file](https://zeile.nheer.com/registry/v1.json) with the system curl. To use a trusted offline copy, save it as `v1.json` and pass `--dir /path/to/its/folder` to each command. A hash checks integrity. It cannot establish who published the file. Only install from a source you trust.

Zeile verifies bundle contents, compiles each plugin and runs its tests before installing the group. It leaves local edits alone and refuses downgrades. Update a companion plugin separately if its installed version differs from the required one. Installation never grants a permission.

To contribute, submit a project under `examples/` for review. The registry builder reads optional companion plugins from a `[requires]` table in `zeile-plugin.toml`, with entries like `helper = "0.1.0"`. Use exact versions. Cycles, conflicting versions and plans above 16 plugins fail. Each companion has its own enablement and permissions. This dependency list applies to registry installs only.

## Supported project format

Put `zeile-plugin.toml` at the root of your project. Set `entry` to the Morrow file that defines the plugin or theme.

```toml
name = "task_board"
kind = "plugin"
version = "0.1.0"
entry = "src/task_board.mr"
description = "A project board for the checkbox tasks of the open Markdown document"
author = "Niklas Heer"
repository = "https://github.com/niklas-heer/zeile"
```

- **Plugins** use `kind = "plugin"` (the default) and a name matching `[a-z0-9_]{1,64}`. Their entry file (default `src/<name>.mr`) exports `init`, `update`, and `view`.
- **Themes** use `kind = "theme"` and a name matching `[a-z0-9_-]{1,64}`. Their entry file (default `<name>.mr`) exports a pure `theme() -> editor.ThemeDef` whose `name` matches `zeile-plugin.toml`.
- Built-in plugin names (such as `outline`, `diagnostics`, or `editing`) are reserved and cannot be used by user plugins or themes.

Create a new project in this layout with `zeile init plugin <name>` or `zeile init theme <name>`.

## Discover local projects and bundles

The catalog finds projects with a manifest and files ending in `.zeile-bundle.json`.

```sh
zeile plugin catalog
```

By default, Zeile scans the current directory and the bundled examples. Look for `task_board`, `drawing`, `pulse`, and `structural_editing`.

Pass a path to narrow the scan, or filter by metadata and kind. Use JSON in scripts.

```sh
zeile plugin catalog ./examples
zeile plugin catalog --query "markdown checkbox"
zeile plugin catalog --kind plugin --json
zeile plugin catalog ./dist --query task_board
```

- `--query TEXT` (`-q TEXT`) matches every whitespace-separated term case-insensitively. It searches name, kind, version, description, author, repository, format, path, and bundle capabilities.
- `--kind plugin|theme` restricts output to plugins or themes.
- `--json` outputs `install_spec`, `entry_sha256`, `bundle_sha256`, `capabilities`, and `installed`. It also includes non-fatal `warnings` for broken manifests or bundles.

Discovery skips hidden directories, `.git`, `target`, `node_modules`, `build`, and `scratch`, never follows symbolic links, and stops at bounded depth and entry limits.

## Pack a portable bundle

Keep the entry file self-contained. Zeile refuses to pack plugins that import `shared.*` because those modules live in your private configuration folder. Move the helpers you want to share into the entry file first.

```sh
zeile plugin pack ./examples/task_board
zeile plugin pack ./examples/task_board --dir ./dist
zeile plugin pack ./examples/task_board --out ./dist/task_board.zeile-bundle.json --force
zeile plugin pack ./examples/task_board --json
```

By default, `zeile plugin pack` writes `<name>-<version>.zeile-bundle.json` into the current directory and refuses to overwrite an existing file unless you pass `--force` (`-f`).

Review every file you plan to share. Zeile checks for common mistakes but cannot detect every secret.

1. **Manifest and layout.** `zeile-plugin.toml` must parse cleanly, avoid reserved built-in names, and point to a real entry file. Total project size must stay within 2,000 files and 16 MiB.
2. **Morrow validation.** For plugins, Zeile compiles the entry source, checks the contract, runs inline Morrow `test` blocks with mocked host calls, and previews reachable `editor.*` capabilities. For themes, Zeile evaluates `theme()` as a pure export, checks every `#RRGGBB` color, and verifies the theme name matches `zeile-plugin.toml`.
3. **No symbolic links or build junk.** Packing skips `.git`, `.hg`, `.svn`, `target`, `node_modules`, `.DS_Store`, `Thumbs.db`, `.zeile-source`, and existing `*.zeile-bundle.json` files. Any other symbolic link or special file fails the pack step.
4. **Common credentials.** Packing refuses credential files (`.env`, `.env.local`, `*.pem`, `*.key`, `id_rsa`, `credentials.json`, `.npmrc`, `.ssh/`) and private key blocks. It also refuses known API token prefixes (GitHub, Anthropic, OpenAI, Stripe, AWS, Slack, GitLab, Google) and credentialed URLs in files or `manifest.repository`. Template files named `.env.example`, `.env.sample`, or `.env.template` remain allowed. Errors report the file path and secret type without printing the secret value.

Packing is deterministic. Files are sorted by POSIX relative path with no timestamps or host paths, so repeated runs produce identical bytes and the same `bundle_sha256`.

## Install and verify a shared bundle

Send the bundle to a collaborator. They can install it from a local path.

```sh
zeile plugin install ./task_board-0.1.0.zeile-bundle.json
```

Zeile verifies the contents before installing. The checksums cannot tell you who created the bundle.

- Bundle schema (`format: "zeile-plugin-bundle"`, `format_version: 1`) and size limits.
- Every file path is a safe relative path with no traversal, duplicates, or reserved metadata paths.
- Every file decodes cleanly and matches its declared `size` and `sha256`.
- The embedded `zeile-plugin.toml` parses to the exact manifest declared in the bundle header.
- The entry `.mr` file is valid UTF-8 and matches `entry_sha256`.
- The overall `bundle_sha256` matches the recomputed digest over the manifest, capability preview, and file table.
- Files pass the same credential checks as during packing.

If any check fails, Zeile aborts and deletes its temporary staging directory without touching existing installs.

### Capability approval still applies

A bundle's `capabilities` and `capability_summary` fields are informational previews so people can inspect what a plugin expects before installing it. Zeile never trusts those fields for permission decisions and never writes to `plugins.lock.json` during `plugin install`.

After installing a plugin bundle, add its name to `plugins` in `~/.config/zeile/config.mr`. When Zeile loads it, the host compiles the installed `.mr` source, computes its reachable `editor.*` calls, and asks for your approval before running it.

## Bundle format (`zeile-plugin-bundle` v1)

Open the bundle in a text editor to review its JSON. This abbreviated example shows the main fields.

```json
{
  "format": "zeile-plugin-bundle",
  "format_version": 1,
  "zeile_version": "0.10.0",
  "manifest": {
    "name": "task_board",
    "kind": "plugin",
    "version": "0.1.0",
    "entry": "src/task_board.mr",
    "description": "A project board for the checkbox tasks of the open Markdown document",
    "author": "Niklas Heer",
    "repository": "https://github.com/niklas-heer/zeile"
  },
  "entry_sha256": "<64-char hex sha256 of entry file>",
  "bundle_sha256": "<64-char hex sha256 of manifest, capabilities, and file table>",
  "capabilities": ["editor.buffer_id", "editor.buffer_path"],
  "capability_summary": ["Read the open file"],
  "files": [
    {
      "path": "README.md",
      "size": 3342,
      "sha256": "<64-char hex sha256>",
      "encoding": "utf8",
      "content": "..."
    }
  ]
}
```

Text files use `"encoding": "utf8"`. Binary assets use `"encoding": "base64"` with `size` and `sha256` computed over the raw unencoded bytes.
