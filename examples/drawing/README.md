# Draw a chart in Morrow

Run `zeile --scene drawing` to try the example without installing it. The plugin draws three panels in Morrow.

- **Chart** lets you select a bar or the peak of a curve.
- **Diagram** lets you select services and follow their connections.
- **Sketch** connects the points you place. Click inside the ring to add a point in its hollow center.

The shapes follow your theme. You can also use the keyboard to activate controls or open the text version of the panel.

## Install

From the repository root or the extracted command-line package, install the example with the CLI.

```sh
zeile plugin install ./examples/drawing
```

Add `"drawing"` to `plugins` in `~/.config/zeile/config.mr`. Review it when Zeile asks for approval. It calls no host functions. Open the panel with `:panel drawing`.

## Develop and test

```sh
zeile plugin check examples/drawing/src/drawing.mr
zeile plugin test examples/drawing/src/drawing.mr
```

See [docs/drawing.md](../../docs/drawing.md) for the `NodeKind::Drawing` API reference, validation bounds, accessibility rules, and testing guide.
