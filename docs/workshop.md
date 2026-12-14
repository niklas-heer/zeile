# Change the buffer switcher

On the Start Page, choose **Make Zeile yours**. Zeile opens a copy of the Morrow program that lists open files. The Inspector runs the copy against four sample files. Two have unsaved edits.

1. Choose **Try picker**. Type `main` to find the sample Rust file. Press Escape.
2. In `my_buffers.mr`, change `const ONLY_UNSAVED = false` to `const ONLY_UNSAVED = true`. The **Only unsaved files** button makes the same edit.
3. Choose **Try picker** again. You should see just `notes.md` and `week.pulse`. Pick one. The Inspector shows the requested navigation and leaves your real tabs alone.
4. Choose **Run tests**. The tests in the draft check both versions of the filter.

Try it with `zeile --scene workshop`. The scene runs in memory. To install your version, start Zeile normally and use the Start Page.

## Keep your version

Choose **Install a copy**. Accept the name `my_buffers` or choose an unused name. Review the permissions for reading workspace information and navigating the editor. After approval, choose **Choose Buffer switcher** and select your copy.

With the default Helix keys, press `Space b`. A clean workspace gives you an empty list. Edit a file and try again. To restore the original switcher, open the Inspector, choose **Config**, then **Buffer switcher** and **Use default**.

Zeile can update a settings file it generated. If you wrote your own `config.mr`, it shows the change for you to make. See [the configuration example](programming.md#make-the-buffer-switcher-yours).

## Find the code behind a control

Press `Ctrl+Shift+I` on Linux or `Cmd+Shift+I` on macOS, then click a control. [Inspect mode](inspect.md) opens a built-in plugin as a scratch copy. For an installed plugin it opens the source file, so saving can reload the plugin. Zeile looks for the node ID, including IDs built from strings such as `"buffer." + b.id.to_string()`. When it cannot find the ID, it looks for the view function.

A native screen can offer a starter for its replacement. Inspect the tabs, breadcrumb, toolbar or status line to [edit a working replacement](chrome.md). Choose **Try in place** to test a button on the bar. Right-click it to return to its source. Permission prompts and recovery controls stay with Zeile.

## Test an idea before installing

Open the Inspector’s **Morrow** tab and expand **Evaluate, inspect state & rewind**.

- Type `"Straße".to_uppercase()` and press Enter. The result includes the type. Try calling a pure helper from the draft or one of its [shared modules](modules.md).
- Select an expression in the draft and choose **Evaluate selection**. A single cursor evaluates its line. Any call that reaches an editor function such as `editor.buffer_path()` is refused.
- Search for `cursor_byte` to see its signature and permission. In a Morrow buffer, type `editor.cursor_by` and request completion to insert the name.
- Choose **Save checkpoint**, edit the draft or press a control, then choose **Restore draft**. Zeile keeps one in-memory checkpoint of the source and preview state. You can undo the source edit.
- Choose **Try panel**, **Try canvas** or **Try picker** to interact with the current draft. Escape returns to the Inspector. Proposed writes stay in the preview. If compilation fails, Zeile labels the previous working preview.

## Filter text as you type

Run `:input-filter editing` to turn curly quotes into straight quotes in the current document. The [editing plugin](../plugins/editing.mr) defines the conversion. Run `:input-filter off` to stop. Changing buffers or reloading the plugin ends the filter.

To write a filter, export a pure function from an approved plugin with the **Edit files** permission. For example, this one changes nonbreaking spaces into regular spaces.

```morrow
pub pure fn filter_insert(text: String) -> String {
    text.replace(" ", " ")
}
```

The filter receives printable Insert-mode input and committed input-method text. Shortcuts, prompts and paste keep their ordinary behavior. A filter cannot call the host. It gets 50,000 fuel per call and must return nonempty text without control characters, up to eight times the input size and at most 4 KiB. If it fails, Zeile inserts the original text and stops filtering.
