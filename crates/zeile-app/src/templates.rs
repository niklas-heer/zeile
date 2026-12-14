//! Morrow sources that `zeile init plugin|theme` writes into a new project.
//!
//! `zeile_services` scaffolds the project (manifest, README, entry file); these templates
//! then replace the entry file with idiomatic Morrow: `pure` exports, `uses [...]`
//! capability lists, and `ensures` contracts. `zeile init config` writes the embedded
//! default config, which already exports `pub pure fn config() -> editor.EditorConfig`.

/// The plugin entry file; `{{name}}` and `{{title}}` are substituted.
const PLUGIN_TEMPLATE: &str = r#"import editor

/// {{title}} counts clicks and remembers the line count of the active file.
///
/// Try the button in the Morrow tab of the Inspector. Change the label in
/// `view`, then click again. The preview keeps the count across compatible edits.
/// The `uses` lists declare which editor functions each export can call.

record State {
    clicks: Int,
    /// The buffer's line count at the last click.
    lines_at_click: Int,
}

pure fn default_state() -> State {
    State(clicks: 0, lines_at_click: 0)
}

pure fn encode(st: State) -> editor.StateEnvelope ensures result.version == 1 {
    editor.StateEnvelope(version: 1, json: st.to_json())
}

pure fn decode(env: editor.StateEnvelope) -> State {
    let parsed: Result<State, String> = env.json.parse_json()
    match parsed {
        Ok(st) => if st.clicks >= 0 { st } else { default_state() },
        Err(_) => default_state(),
    }
}

pure fn click() -> editor.Action {
    editor.Action(name: "click")
}

/// The palette command, panel button and status item all send the same action.
pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(commands: ["click": "Record line count"], live: true)
}

pure fn styled(text: String, face: editor.Face) -> editor.GenLine {
    editor.GenLine(text: text, spans: [editor.Span(start: 0, end: text.byte_len(), face: face)])
}

pub pure fn init() -> editor.StateEnvelope ensures result.version == 1 {
    encode(default_state())
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.line_count,
]
    ensures result.version == 1
{
    let st = decode(state)
    match ev {
        editor.Event::Action(a) => if a.name == "click" {
            encode(State(clicks: st.clicks + 1, lines_at_click: editor.line_count()))
        } else {
            encode(st)
        },
        _ => encode(st),
    }
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [
    editor.buffer_path,
    editor.line_count,
]
    ensures !result.title.is_empty()
{
    let st = decode(state)
    let path = editor.buffer_path()
    let file = if path.is_empty() { "no file" } else { path }
    editor.PluginView(
        title: "{{title}}",
        mode_name: "{{name}}",
        lines: [
            styled("{{title}}", editor.Face::Heading),
            editor.GenLine(text: "  File: " + file),
            editor.GenLine(text: "  Lines: " + editor.line_count().to_string()),
            editor.GenLine(text: "  Clicks: " + st.clicks.to_string(), action: Some(click())),
        ],
        keys: ["c": click()],
        panel: editor.panel("sidebar", [
            editor.leaf(editor.UiNode(id: "title", kind: editor.NodeKind::Header,
                text: "{{title}}", detail: file)),
            editor.leaf(editor.UiNode(id: "last", kind: editor.NodeKind::Metric,
                text: "Lines at last click", detail: st.lines_at_click.to_string())),
            editor.button("record", "Record line count", click()),
        ]),
        surfaces: [editor.Surface(slot: "status", node: editor.UiNode(
            id: "count", kind: editor.NodeKind::Button,
            text: "Clicks " + st.clicks.to_string(), action: Some(click()),
        ))],
    )
}

test "init starts with zero clicks" {
    assert_eq(decode(init()).clicks, 0)
    assert_eq(init().version, 1)
}

test "a click counts and remembers the line count" {
    mock editor.line_count = || 42
    let once = update(init(), editor.Event::Action(click()))
    assert_eq(decode(once).clicks, 1)
    assert_eq(decode(once).lines_at_click, 42)
    assert_eq(update(once, editor.Event::Key("x")), once)
}

test "view shows the buffer path and line count" {
    mock editor.buffer_path = || "src/lib.rs"
    mock editor.line_count = || 42
    let v = view(init())
    assert_eq(v.title, "{{title}}")
    assert_eq(v.lines[1].text, "  File: src/lib.rs")
    assert_eq(v.lines[2].text, "  Lines: 42")
    assert_eq(v.keys.get("c"), Some(click()))
    assert_eq(v.panel.nodes[2].action, Some(click()))
    assert_eq(v.surfaces[0].node.action, Some(click()))
}
"#;

/// The entry file of a plugin that draws the status line or the toolbar in place;
/// `{{name}}`, `{{title}}`, `{{slot}}` and `{{where}}` are substituted.
const CHROME_TEMPLATE: &str = r#"import editor

/// {{title}} draws the {{where}} in place of the built-in one.
///
/// Every `editor.Surface` with slot "{{slot}}" in `view` becomes one item of the
/// {{where}}, and a click runs its action through `update`. Try it in the Inspector,
/// install it, and choose it for the {{where}}. Zeile always keeps the mode, the `:`
/// prompt and messages, and a Default button that restores the built-in {{where}}.

pub pure fn extensions() -> editor.Extensions {
    editor.Extensions(
        commands: ["top": "Go to the first line", "split": "Split the pane"],
        live: true,
    )
}

pub pure fn init() -> editor.StateEnvelope {
    editor.StateEnvelope()
}

pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.buffer_path,
    editor.jump_to,
    editor.set_status,
    editor.split_pane,
] {
    match ev {
        editor.Event::Action(a) => {
            let path = editor.buffer_path()
            let _ = if a.name == "top" {
                if path.is_empty() {
                    editor.set_status("Save the file to jump in it")
                } else {
                    editor.jump_to(path, 0)
                }
            } else {
                if a.name == "split" { editor.split_pane("vertical", -1) } else { false }
            }
            state
        },
        _ => state,
    }
}

pure fn item(id: String, icon: String, text: String, action: Option<editor.Action>) -> editor.Surface {
    editor.Surface(slot: "{{slot}}", node: editor.UiNode(
        id: id, kind: editor.NodeKind::Button, icon: icon, text: text, action: action,
    ))
}

pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [
    editor.buffer_path,
    editor.cursor_line,
    editor.line_count,
]
    ensures !result.title.is_empty()
{
    let path = editor.buffer_path()
    let file = if path.is_empty() { "untitled" } else { path }
    let line = (editor.cursor_line() + 1).to_string()
    let position = "Ln " + line + " of " + editor.line_count().to_string()
    editor.PluginView(
        title: "{{title}}",
        surfaces: [
            item("file", "file", file, None),
            item("position", "", position, Some(editor.Action(name: "top"))),
            item("split", "split", "Split", Some(editor.Action(name: "split"))),
        ],
    )
}

test "the view draws the {{where}} items" {
    mock editor.buffer_path = || "src/lib.rs"
    mock editor.cursor_line = || 4
    mock editor.line_count = || 42
    let v = view(init())
    assert_eq(v.surfaces[0].slot, "{{slot}}")
    assert_eq(v.surfaces[0].node.text, "src/lib.rs")
    assert_eq(v.surfaces[1].node.text, "Ln 5 of 42")
    assert_eq(v.surfaces[2].node.action, Some(editor.Action(name: "split")))
}

test "an unsaved buffer shows untitled" {
    mock editor.buffer_path = || ""
    mock editor.cursor_line = || 0
    mock editor.line_count = || 1
    assert_eq(view(init()).surfaces[0].node.text, "untitled")
}
"#;

/// The theme entry file; `{{name}}` and `{{title}}` are substituted.
const THEME_TEMPLATE: &str = r##"import editor

/// {{title}} is a Zeile theme. Set colors with `#RRGGBB` strings.
/// Omitted fields keep their defaults. The compiler checks that `theme()`
/// is pure, so it can build a theme without calling the editor.
/// Run `zeile plugin install .` from the theme directory to install it.

pub pure fn theme() -> editor.ThemeDef ensures !result.name.is_empty() {
    editor.ThemeDef(
        name: "{{name}}",
        is_light: false,
        bg: "#14161b",
        bg_elevated: "#1c1f26",
        bg_panel: "#171a20",
        bg_selection: "#2b3445",
        border: "#2a2f3a",
        fg: "#e4e7ee",
        fg_muted: "#8b93a3",
        accent: "#7cc4ff",
        caret: "#ffd479",
        green: "#9bd88f",
        yellow: "#ffd479",
        red: "#ff7a85",
        blue: "#7cc4ff",
        purple: "#c9a2ff",
        cyan: "#7fe0d6",
        orange: "#ffad66",
    )
}

/// Whether `color` is a `#RRGGBB` hex string.
pure fn is_hex_color(color: String) -> Bool {
    if !color.starts_with("#") || color.byte_len() != 7 {
        return false
    }
    let digits = "0123456789abcdefABCDEF"
    for i in [1, 2, 3, 4, 5, 6] {
        let ok = match color.slice(i, i + 1) {
            Some(c) => digits.contains(c),
            None => false,
        }
        if !ok {
            return false
        }
    }
    true
}

test "the theme is named {{name}}" {
    assert_eq(theme().name, "{{name}}")
}

test "every color is a hex color" {
    let t = theme()
    let colors = [
        t.bg, t.bg_elevated, t.bg_panel, t.bg_selection, t.border, t.fg, t.fg_muted,
        t.accent, t.caret, t.green, t.yellow, t.red, t.blue, t.purple, t.cyan, t.orange,
    ]
    for c in colors {
        assert(is_hex_color(c))
    }
}
"##;

/// `word_tally` → `Word Tally`.
fn title_case(name: &str) -> String {
    name.split(['_', '-'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The Morrow plugin entry source for `name`.
pub(crate) fn plugin_source(name: &str) -> String {
    PLUGIN_TEMPLATE
        .replace("{{name}}", name)
        .replace("{{title}}", &title_case(name))
}

/// The Morrow source of a plugin named `name` that fills the `slot` chrome (`status` or
/// `toolbar`) in place.
pub(crate) fn chrome_source(name: &str, slot: &str) -> String {
    let place = match slot {
        "status" => "status line",
        "tab" => "tab strip",
        other => other,
    };
    CHROME_TEMPLATE
        .replace("{{name}}", name)
        .replace("{{title}}", &title_case(name))
        .replace("{{slot}}", slot)
        .replace("{{where}}", place)
}

/// The Morrow theme entry source for `name`.
pub(crate) fn theme_source(name: &str) -> String {
    THEME_TEMPLATE
        .replace("{{name}}", name)
        .replace("{{title}}", &title_case(name))
}

#[cfg(test)]
mod tests {
    use super::{chrome_source, plugin_source, theme_source};

    /// Compiles `source` with its test blocks and runs them with `morrow::run_tests`.
    fn run_morrow_tests(source: &str) -> (usize, usize) {
        let module = zeile_protocol::compile_module(source, true)
            .unwrap_or_else(|e| panic!("the template compiles: {e}\n{source}"));
        let report = morrow::run_tests(&module.program, morrow::Limits::default());
        assert_eq!(report.failed, 0, "{report:#?}");
        (report.passed, report.failed)
    }

    #[test]
    fn the_plugin_template_is_morrow_v1_and_its_tests_pass() {
        let src = plugin_source("word_tally");
        for idiom in [
            "pub pure fn init() -> editor.StateEnvelope ensures result.version == 1",
            "pub fn view(state: editor.StateEnvelope) -> editor.PluginView uses [",
            "ensures !result.title.is_empty()",
            "pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [",
            "    ensures result.version == 1",
            "test \"",
            "title: \"Word Tally\"",
        ] {
            assert!(src.contains(idiom), "missing `{idiom}`");
        }
        zeile_protocol::compile_plugin(&src, false).expect("the plugin ABI is complete");
        assert_eq!(run_morrow_tests(&src), (3, 0));
    }

    #[test]
    fn the_chrome_templates_compile_and_their_tests_pass() {
        for slot in ["status", "toolbar", "tab", "breadcrumb"] {
            let src = chrome_source("my_bar", slot);
            assert!(src.contains(&format!("slot: \"{slot}\"")));
            zeile_protocol::compile_plugin(&src, false).expect("the plugin ABI is complete");
            assert_eq!(run_morrow_tests(&src), (2, 0));
        }
    }

    #[test]
    fn the_theme_template_is_pure_and_its_tests_pass() {
        let src = theme_source("amber-dusk");
        assert!(src.contains("pub pure fn theme() -> editor.ThemeDef"));
        assert!(src.contains("name: \"amber-dusk\""));
        assert_eq!(run_morrow_tests(&src), (2, 0));
        let theme = zeile_plugin_host::load_theme_source(&src).expect("loads as a theme");
        assert_eq!(theme.name, "amber-dusk");
    }

    #[test]
    fn the_default_config_is_a_pure_v1_export_and_its_tests_pass() {
        let src = zeile_protocol::DEFAULT_CONFIG_MR;
        assert!(src.contains("pub pure fn config() -> editor.EditorConfig"));
        run_morrow_tests(src);
    }
}
