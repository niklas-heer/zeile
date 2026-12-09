# Zeile

A native, GPU-rendered modal editor in Rust combining Helix-style selection-first editing, Focal-style live rich Markdown, and sandboxed Morrow plugins.

## Key ideas

- **Beyond the terminal grid:** Built on Anomaly's [Rune](https://github.com/anomalyco/rune) with Parley rich text, mixed font sizes, live Markdown syntax concealment, inline Mermaid diagrams, and analytic spring motion.
- **Batteries included:** Rope-backed buffers, multi-cursor Helix editing, incremental Tree-sitter highlighting, fuzzy file picking, workspace search, Git gutter and staging, and LSP support.
- **Sandboxed programmability:** Extend and configure Zeile in [Morrow](https://github.com/morrow-lang/morrow) with static capability inspection (`export_reaches`), stepped execution limits, hot reload, and deterministic replay.

## Build and run

Requires Rust `1.100.1` (pinned in `rust-toolchain.toml`).

```sh
cargo build --release -p zeile-app
./target/release/zeile path/to/file.rs
```

Headless snapshot rendering (no display server required):

```sh
./target/release/zeile --snap preview.png --scene markdown
```

## Verification

```sh
mise run check
```

## License

MIT. See [LICENSE](LICENSE).
