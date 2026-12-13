# Config Form

A [Zeile](https://zeile.nheer.com/) plugin that shows the INI file you are editing as a native settings form. The file stays the only store: every switch, slider, choice, and text field replaces exactly the value bytes of its `key = value` line, as an edit you can see, undo, and commit.

```ini
[editor]
# How large the code font is, in points.
# range: 10..28
font_size = 14
ligatures = true
# one of: dark, light, auto
theme = dark
```

Comments above an entry shape its control:

| Value | Comment above | Control |
| --- | --- | --- |
| `true` / `false` | | Switch |
| A whole number | `# range: 10..28` | Slider |
| A whole number | | Text field that only accepts numbers |
| Anything | `# one of: a, b, c` | A row of choices |
| Anything else | | Text field |

Any other comment above an entry becomes the control's hint. A quoted value stays quoted when the form writes it back.

## Try it

From the repository root, with Zeile 0.10.0 or later:

```sh
zeile plugin install ./examples/config_form
```

Add `"config_form"` to `plugins` in `~/.config/zeile/config.mr` and review the permissions when Zeile prompts you. Then open the sample file and the panel:

```sh
zeile examples/config_form/app.ini
```

Run `:panel config_form`. Drag the font-size slider and watch line 7 change; edit line 7 by hand and watch the slider follow.

## Safety and limits

- Opening the form never changes the file. `view` only reads.
- Every write re-parses its line first. A line that stopped being a setting, changed type, or belongs to another file is refused with a message.
- Quotes and line breaks in new values are refused, so the form cannot produce a line it could not read back.
- Inline comments after a value are not recognized; the rest of the line is the value.
- One run reads the first 400 lines and keeps 64 settings. The form says when it stopped early.

## Develop

```sh
zeile plugin check src/config_form.mr
zeile plugin test src/config_form.mr
```

The tests replace every editor call with a mock. They cover parsing down to the value byte spans, each control's write, every refusal, and the limits on a 20,000-line file.
