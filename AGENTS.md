# Working on Zeile

Zeile is a native, GPU-rendered, batteries-included modal editor in Rust built on Anomaly's Rune and Morrow.

## Architecture boundaries

- **Strict Rune isolation:** Only `zeile-ui-rune` (and `zeile-app` wiring) may import `rune::*`. All other crates (`zeile-core`, `zeile-display`, `zeile-services`, `zeile-protocol`, `zeile-plugin-host`) must stay free of `rune`. `mise run seam-check` enforces this.
- **Synchronous core, revision-tagged workers:** `zeile-core` is synchronous and UI-agnostic. Background workers in `zeile-services` tag every reply with `(buffer_id, revision)` so stale work is dropped cleanly.
- **UTF-8 byte offsets everywhere:** Internal positions use UTF-8 byte offsets wrapped in newtypes. Convert explicitly to UTF-16 only at the LSP boundary.
- **Source text is truth:** Code and rich Markdown are projections over the same `TextDocument`. Never make rendered Markdown the editable source of truth.
- **Morrow capability truth:** Buffer mutations and slow I/O pass through explicit `extern fn` calls so `morrow::export_reaches` reflects real plugin capabilities. User `config.mr` must remain pure (`export_reaches` empty).

## Toolchain and verification

Zeile targets Rust `1.100.1` (pinned in `rust-toolchain.toml` and `mise.toml`). On Linux, `libxkbcommon0` and `libwayland-client0` are loaded at runtime via `dlopen`.

Run before finishing changes:

```sh
mise run check
```

GitHub Actions runs the same gate on Linux and macOS for every pull request. `mise run ci` runs the Linux part locally in Dagger and needs a container engine.

To render headless UI snapshots for visual verification:

```sh
cargo run --release -p zeile-app -- --snap scratch/check.png --scene code
```

## Decision records

Lasting architecture choices live in `decisions/` in [vrdx](https://github.com/niklas-heer/vrdx) format. Install `vrdx` with `brew install niklas-heer/tap/vrdx` and run `vrdx guide` for conventions. Record new accepted choices with `vrdx new "<title>" --from-json -` and verify with `vrdx validate --json`.
