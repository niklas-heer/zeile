# Languages and language servers

Zeile reads an optional `languages.toml` file to change two things:

- which built-in parser a file extension opens with, and
- which language server (LSP) Zeile starts for a built-in language, or whether it starts one at all.

Without the file, Zeile keeps its defaults: it picks the parser from the extension and starts a known server when it finds one on `PATH`.

## Where the file lives

Put `languages.toml` next to your `config.mr`:

- `$XDG_CONFIG_HOME/zeile/languages.toml`, or
- `~/.config/zeile/languages.toml` when `XDG_CONFIG_HOME` is unset.

Inside an isolated environment started with `zeile env launch`, Zeile reads the environment's own `config/languages.toml` instead.

Zeile reads this one file only. A `languages.toml` inside a project, a plugin, or any other folder has no effect. Language servers are programs Zeile runs on your machine, so only your own config can choose them.

Zeile reads the file once at startup. Restart Zeile after you change it.

## Example

```toml
[extensions]
tsx = "javascript"
jsonl = "json"
conf = "plain"

[servers.python]
command = "/home/me/.local/bin/basedpyright-langserver"
args = ["--stdio"]

[servers.rust]
command = "/home/me/.cargo/bin/rust-analyzer"

[servers.c]
enabled = false
```

## Language names

Both sections name a built-in language: `rust`, `markdown`, `org`, `morrow`, `json`, `toml`, `python`, `javascript`, `bash`, `c`, `go`, or `plain` (also written `plaintext`). Case does not matter.

Zeile has no parser for other languages, so a name like `typescript` is reported as unknown. Map `.ts` or `.tsx` to `javascript` to get close highlighting.

## `[extensions]`

Each entry maps a file extension to a built-in parser. Write the extension without the dot. Extensions match in any case, so `tsx` also covers `App.TSX`. An extension can be 1 to 32 letters, digits, `_`, `-`, or `+`.

You can also override a built-in mapping. For example, `md = "plain"` opens Markdown files as plain text.

Zeile checks the extension when you open a file or save a scratch buffer under a new name. The mapping also decides which language server that file uses. When you open a buffer with an explicit language, Zeile keeps that choice.

## `[servers.<language>]`

Each table replaces the default server for one language. A language without a table keeps the default.

| Key       | Meaning                                                                  |
| --------- | ------------------------------------------------------------------------ |
| `command` | Absolute path to the server executable. Required unless disabled.        |
| `args`    | List of string arguments. Optional, at most 32.                          |
| `enabled` | `false` turns the server off for this language. Takes no other keys.     |

Zeile starts `command` directly with `args`. It never runs a shell, so `~`, `$HOME`, globs, pipes, and quotes inside an argument stay literal text. It also never searches `PATH` for a configured command.

Before every start, Zeile checks that `command`:

- is an absolute path without `..`,
- points to a regular file (symlinks are followed), and
- is executable and not writable by group or others.

If a check fails, the status line shows `LSP failed:` with the reason, and Zeile starts no server for that language. It does not fall back to the default server, so a typo never runs a different program than the one you named.

The server runs in the workspace root, the same as a default server. Plain text has no server.

## Safety rules for the file

Zeile ignores the whole file when it is writable by group or others, or larger than 64 KiB. It reports this in the status line.

Invalid entries are skipped one by one and the rest still apply. The status line shows the first problem and how many more there were, for example:

```text
languages.toml: servers.python: `command` must be an absolute path (+1 more)
```

## When servers do not start

Zeile never starts language servers in these cases, whatever `languages.toml` says:

- scenes and other offline views, and
- isolated runs, such as tests, that turn language servers off.

Headless renders (`--snap`) do not read `languages.toml` at all, so their output does not depend on your setup.
