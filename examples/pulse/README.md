# Pulse

Pulse turns lines in a weekly tracker into buttons you can click. The seven digits after `track` stand for Monday through Sunday. A `1` means done.

Run `zeile --scene pulse` with a build from `main`. Click **Mon** on the first card. Choose **Edit source** to rename the habit. Move the cursor off that line and the card returns. Choose **Show source** to see every line.

## Use it in your project

From the Zeile checkout, build a portable copy and install it.

```sh
zeile plugin pack examples/pulse --out pulse.zeile-bundle.json
zeile plugin install ./pulse.zeile-bundle.json
```

Add `"pulse"` to the `plugins` list in your `config.mr`. Review the permissions and open [week.pulse](week.pulse). The plugin reads the open file, edits text, shows status messages and remembers a goal for this workspace. The demo runs in memory.

Use **Goal** in the toolbar to set a target from one to seven days. The goal stays out of the file. **Format buffer** normalizes the spacing of valid rows in one undo step. Other lines, including comments and incomplete rows, keep their text.

Pulse looks at the first 128 lines and shows up to 64 cards for rows shorter than 512 bytes. The formatter refuses files over 128 lines and edits that would change more than 64 rows. Larger documents remain editable as plain text.

Read [the Morrow source](src/pulse.mr) or [write a source view](../../docs/projections.md).
