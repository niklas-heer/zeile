# Languages and language servers

Zeile reads an optional `languages.toml` file for these settings.

- A custom line grammar for highlighting and the outline
- Which built-in parser a file extension opens with, and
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

## Write a grammar

This grammar gives `jobs.plan` colored keywords, numbers and comments. Each task also appears in the outline and symbol picker.

```toml
[grammars.plan]
tokens = '(?<comment>#.*)|(?<keyword>\btask\b)|(?<number>[0-9]+)'
symbol = '^task\s+(?<name>\w+)'
```

Use Rust regular expressions. The first matching alternative wins. Name each token group `keyword`, `type`, `function`, `string`, `comment`, `number`, `macro`, `attribute` or `operator`. The optional `symbol` pattern captures one `name` per line.

The syntax worker applies these rules in place of the usual colors and outline for that extension. A linked parser still supplies its syntax tree. A new line grammar alone supplies no Tree-sitter nodes or multiline context. Rules are data and cannot run programs.

Zeile accepts up to 16 grammars. It skips lines over 16 KiB and highlights up to 512 matches per line. The outline stops after 4 MiB, 50,000 lines or 4,096 symbols.

## Language names

Both sections name a built-in language: `rust`, `markdown`, `org`, `morrow`, `json`, `toml`, `python`, `javascript`, `bash`, `c`, `go`, `sql`, or `plain` (also written `plaintext`). Case does not matter.

Zeile has no parser for other languages, so a name like `typescript` is reported as unknown. Map `.ts` or `.tsx` to `javascript` to get close highlighting.

## SQL

Zeile colors `.sql`, `.ddl`, `.psql` and `.pgsql` files. The outline and the symbol picker list the tables, views, indexes, functions and other things the file creates.

SQL differs from one database to the next, so Zeile only looks at words, strings and comments. It works for PostgreSQL, SQLite and MySQL alike, and it does not point out mistakes. It starts no language server for SQL. You can [set one](#serverslanguage) as `[servers.sql]`.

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

The Morrow server does not know Zeile's `editor` module. When it reports that this import is missing, Zeile hides what the server says about that file, because most of it would be wrong. When you save an installed plugin, Zeile checks it itself and shows mistakes in the status line.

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
