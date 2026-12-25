//! What a client that has never seen Zeile gets to read: the guide, and a search over the
//! plugin interface.

use std::sync::LazyLock;

use zeile_protocol::{EDITOR_INTERFACE_MR, SETTINGS_CATALOG, SettingControl};

/// The whole guide. The editor sends it with `Welcome`, and `api` without words shows it.
pub(crate) const GUIDE: &str = include_str!("guide.md");

/// The instructions of `zeile mcp`. Some agents cut them off after 2 KB, so this is only
/// what they need to find the rest.
pub(crate) const INSTRUCTIONS: &str = "\
These tools change the Zeile text editor in front of the person while they keep using it. \
Use them when asked to add, change or restyle something in Zeile: a panel, a status item, \
a timer, marks in the text, the theme.

You send modules written in Morrow, a small typed language you probably do not know. Before \
your first module call zeile_api without a query: it returns a short guide with complete \
modules to start from. Do not guess at names. Search with zeile_api and a few words.

Then loop: zeile_put the whole source, read the outline, state and diagnostics in the \
answer, fix, put again. A put that fails changes nothing on screen. Press your own buttons \
with zeile_send to check that they work.

Start with something small that shows, then improve it step by step. The person watches the \
window, so tell them briefly what to look at. If a tool says that the person has to allow \
the session, ask them to do so in the Zeile window and call the tool again.";

/// Most bytes of declarations in one answer of [`api`].
const MAX_ANSWER: usize = 12 * 1024;

/// Something to look up: a declaration of the `editor` module, one case of a documented
/// enum, or a setting.
struct Item {
    name: String,
    text: String,
}

static ITEMS: LazyLock<Vec<Item>> = LazyLock::new(|| {
    let mut items = interface_items(EDITOR_INTERFACE_MR);
    items.extend(setting_items());
    items
});

/// The public declarations of the interface with their comments, without function bodies.
fn interface_items(source: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut comment = Vec::new();
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("///") {
            comment.push(line);
            continue;
        }
        let Some((kind, name)) = declared(line) else {
            comment.clear();
            continue;
        };
        let mut text = std::mem::take(&mut comment);
        if matches!(kind, "record " | "enum ") {
            let mut body = vec![line];
            for line in lines.by_ref() {
                body.push(line);
                if line.starts_with('}') {
                    break;
                }
            }
            if kind == "enum " {
                let cases = case_items(name, &body);
                if !cases.is_empty() {
                    // `NodeKind` alone fills pages. Its cases can be found one by one.
                    body.retain(|line| !line.trim_start().starts_with("///"));
                }
                items.extend(cases);
            }
            text.extend(body);
        } else {
            let mut line = line;
            loop {
                let open = line.trim_end().strip_suffix('{');
                if let Some(head) = open.or_else(|| Some(line.split_once(" { ")?.0)) {
                    text.extend(Some(head.trim_end()).filter(|head| !head.is_empty()));
                    break;
                }
                text.push(line);
                match lines.next_if(|next| next.starts_with([' ', ')', ']', '{'])) {
                    Some(next) => line = next,
                    None => break,
                }
            }
        }
        items.push(Item {
            name: name.to_owned(),
            text: text.join("\n"),
        });
    }
    items
}

/// Kind and name of a top-level `pub` line.
fn declared(line: &str) -> Option<(&'static str, &str)> {
    let rest = line.strip_prefix("pub ")?;
    let (kind, name) = [
        "record ",
        "enum ",
        "const ",
        "type ",
        "extern fn ",
        "pure fn ",
        "fn ",
    ]
    .into_iter()
    .find_map(|kind| Some((kind, rest.strip_prefix(kind)?)))?;
    let end = name.find(|c: char| !c.is_alphanumeric() && c != '_')?;
    Some((kind, &name[..end]))
}

/// The commented cases of an enum.
fn case_items(name: &str, body: &[&str]) -> Vec<Item> {
    let mut items = Vec::new();
    let mut comment = Vec::new();
    for line in body.iter().map(|line| line.trim()) {
        if line.starts_with("///") {
            comment.push(line);
        } else if !comment.is_empty() {
            let case = line.trim_end_matches(',');
            comment.push(case);
            let bare = case.split('(').next().unwrap_or(case);
            items.push(Item {
                name: format!("{name}::{bare}"),
                text: format!("{}\n(a case of editor.{name})", comment.join("\n")),
            });
            comment.clear();
        }
    }
    items
}

/// The settings `zeile_style` can change.
fn setting_items() -> impl Iterator<Item = Item> {
    SETTINGS_CATALOG
        .iter()
        // A command line is not a matter of style, and Zeile would run it.
        .filter(|s| s.control != SettingControl::Text)
        .map(|s| {
            let values = match s.control {
                SettingControl::Toggle => "true or false".to_owned(),
                SettingControl::Stepper { min, max, unit, .. } => format!("{min} to {max} {unit}"),
                SettingControl::Choice(names) => names.join(", "),
                SettingControl::ThemePicker => "a theme name, such as \"tokyo-night\"".to_owned(),
                SettingControl::FontPicker => "a font family, or \"auto\"".to_owned(),
                SettingControl::Text => String::new(),
            };
            Item {
                name: s.id.to_owned(),
                text: format!(
                    "Setting `{}`: {}\nValues: {}",
                    s.id,
                    s.description,
                    values.trim_end()
                ),
            }
        })
}

/// Answers `LiveRequest::Api`: the guide without a query, otherwise the declarations that
/// fit the words best.
///
/// The Inspector's completion looks up names. An agent does not know the names yet, so this
/// also searches the comments and shows whole declarations.
pub(crate) fn api(query: &str) -> String {
    let query = query.to_lowercase();
    let words: Vec<&str> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty() && *w != "editor")
        .collect();
    if words.is_empty() {
        return GUIDE.to_owned();
    }
    let mut hits: Vec<(usize, &Item)> = ITEMS
        .iter()
        .map(|item| (score(item, &words), item))
        .filter(|(score, _)| *score > 0)
        .collect();
    // Stable, so equal hits stay in the order of the interface.
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    if hits.is_empty() {
        let names: Vec<&str> = ITEMS.iter().map(|item| item.name.as_str()).collect();
        return format!("Nothing fits. These names exist:\n{}", names.join(", "));
    }
    let mut text = String::new();
    let mut rest = Vec::new();
    for (_, item) in hits {
        if text.is_empty() || (rest.is_empty() && text.len() + item.text.len() < MAX_ANSWER) {
            text.push_str(&item.text);
            text.push_str("\n\n");
        } else if rest.len() < 40 {
            rest.push(item.name.as_str());
        }
    }
    if !rest.is_empty() {
        text.push_str("Also: ");
        text.push_str(&rest.join(", "));
    }
    text.trim_end().to_owned()
}

/// How well an item fits. A word in the name counts far more than one in a comment, and
/// covering more of the words beats covering one of them well.
fn score(item: &Item, words: &[&str]) -> usize {
    let name = item.name.to_lowercase();
    let case = name.rsplit("::").next().unwrap_or(&name);
    let text = item.text.to_lowercase();
    words
        .iter()
        .map(|word| {
            // "timers" should find `timer`.
            let word = word
                .strip_suffix('s')
                .filter(|w| w.len() > 2)
                .unwrap_or(word);
            if case == word || case.strip_suffix('s') == Some(word) {
                1000
            } else if name.contains(word) {
                300
            } else if text.contains(word) {
                100
            } else {
                0
            }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeile_plugin_host::{HostSnapshot, PluginBrokerPolicy, PluginSupervisor};

    /// The fenced blocks of the guide.
    fn snippets() -> Vec<&'static str> {
        GUIDE
            .split("```morrow\n")
            .skip(1)
            .map(|rest| rest.split("```").next().unwrap())
            .collect()
    }

    #[test]
    fn every_module_in_the_guide_compiles_passes_its_tests_and_draws() {
        let snippets = snippets();
        assert_eq!(snippets.len(), 3);
        for (n, source) in snippets.into_iter().enumerate() {
            let module = zeile_protocol::compile_plugin(source, true)
                .unwrap_or_else(|e| panic!("{e}\n{source}"));
            let report = morrow::run_tests(&module.program, morrow::Limits::default());
            assert_eq!((report.passed, report.failed), (1, 0), "{report:#?}");

            let name = format!("live_{n}");
            let mut host = PluginSupervisor::new(
                zeile_plugin_host::CapabilityLockfile::default(),
                PluginBrokerPolicy::default(),
            );
            host.load_from_source(&name, source).unwrap();
            let _ = host.approve_plugin(&name);
            let view = host
                .refresh_view(&name, &HostSnapshot::default())
                .unwrap_or_else(|e| panic!("{e}\n{source}"));
            assert!(!view.panel.nodes.is_empty() || !view.surfaces.is_empty());
        }
    }

    /// The short claims under "Morrow in a minute" and "Ticking".
    #[test]
    fn the_syntax_the_guide_mentions_is_real() {
        let source = r##"
import editor
record Tally { count: Int, name: String = "" }
pure fn half(o: Option<Int>) -> Option<Int> {
    let x = o?
    Some(x / 2)
}
pub fn init() -> editor.StateEnvelope { editor.StateEnvelope() }
pub fn update(state: editor.StateEnvelope, ev: editor.Event) -> editor.StateEnvelope uses [
    editor.request_work, editor.set_status,
] {
    match ev {
        editor.Event::Action(a) => {
            let _ = editor.request_work(editor.timer("clock", 1000, 60))
            let _ = editor.set_status("started " + a.name)
            state
        },
        editor.Event::WorkDone(id, tick) => if id == "clock" { editor.StateEnvelope(json: tick) } else { state },
        _ => state,
    }
}
pub fn view(state: editor.StateEnvelope) -> editor.PluginView { editor.PluginView() }
test "syntax" {
    let mut xs: List<Int> = []
    xs.push(3)
    for i in 0..2 { xs.push(i) }
    for x in xs { assert(x < 4) }
    let t = Tally(count: 1, name: "a")
    assert_eq(Tally(..t, count: 2).name, "a")
    assert_eq(xs.map(|x| x + 1).filter(|x| x > 1).fold(0, |a, b| a + b), 6)
    assert(xs.any(|x| x == 3) && xs.all(|x| x >= 0))
    assert_eq(xs.sort_by_key(|x| x).slice(0, 2).map(|x| x.to_string()).join(", "), "0, 1")
    assert_eq(half(Some(4)), Some(2))
    if let Some(x) = half(None) { assert(x < 0) }
    assert_eq(" a,b ".trim().split(",").len(), 2)
    assert_eq("a\nb".lines().len(), 2)
    assert("abc".starts_with("a") && "abc".contains("b"))
    assert_eq("abc".replace("a", "").slice(0, 1), Some("b"))
    assert_eq("12".parse_int().unwrap_or(0), 12)
}
"##;
        let module = zeile_protocol::compile_plugin(source, true).unwrap_or_else(|e| panic!("{e}"));
        let report = morrow::run_tests(&module.program, morrow::Limits::default());
        assert_eq!((report.passed, report.failed), (1, 0), "{report:#?}");
    }

    #[test]
    fn a_search_finds_what_its_words_name() {
        let first = |query: &str| api(query).split("\n\n").next().unwrap().to_owned();
        assert!(
            first("jump_to").contains("pub extern fn jump_to(path: String, line: Int) -> Bool")
        );
        // Contract lines belong to the declaration, bodies do not.
        assert!(first("jump_to").contains("requires line >= 0"));
        assert!(first("slider").ends_with("Slider\n(a case of editor.NodeKind)"));
        assert!(first("editor.UiNode").contains("indent: Int = 0"));
        let timer = first("timers");
        assert!(timer.ends_with("-> WorkRequest"), "{timer}");
        assert!(
            first("draw circle").contains("raw_circle")
                || first("draw circle").contains("DrawCircle")
        );
        assert!(api("font size").contains("Setting `font_size`"));
        assert!(api("draw").contains("\n\nAlso: "));
        assert!(api("zzzz").contains("jump_to"));
        assert_eq!(api("  "), GUIDE);
        assert!(!api("agent command setting").contains("Setting `agent_command`"));
        for query in ["a", "e", "node", "editor list string"] {
            assert!(api(query).len() < MAX_ANSWER + 4096, "{query}");
        }
    }

    #[test]
    fn every_public_name_can_be_found() {
        for line in EDITOR_INTERFACE_MR.lines() {
            if let Some((_, name)) = declared(line) {
                assert!(ITEMS.iter().any(|item| item.name == name), "{name}");
            } else {
                assert!(!line.starts_with("pub "), "{line}");
            }
        }
        assert!(ITEMS.iter().all(|item| !item.text.contains("let mut")));
    }

    #[test]
    fn instructions_fit_where_agents_cut_them_off() {
        assert!(INSTRUCTIONS.len() < 2048);
    }
}
