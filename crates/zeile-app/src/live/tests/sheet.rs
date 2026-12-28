//! Tokens and rules from a session, and what the person restyles in the inspector.

use zeile_protocol::StyleRule;
use zeile_ui_rune::{StyleEdit, StyleOwner};

use super::*;
use crate::styles::{rule_from, sheet_words};

/// `("status", "", "height=30 gap=4")` as a rule.
fn rule(part: &str, state: &str, props: &str) -> StyleRule {
    let props = props.split_whitespace().filter_map(|p| p.split_once('='));
    rule_from(part, state, props.map(|(k, v)| (k, v.to_owned()))).unwrap()
}

fn restyle(tokens: &[(&str, &str)], rules: &[StyleRule]) -> LiveRequest {
    LiveRequest::Style {
        settings: BTreeMap::new(),
        sheet: StyleSheet {
            tokens: tokens
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            rules: rules.to_vec(),
        },
    }
}

fn edit(edit: StyleEdit) -> LiveCmd {
    LiveCmd::Style(Box::new(edit))
}

fn keep_look() -> LiveCmd {
    LiveCmd::Keep {
        module: Some(String::new()),
    }
}

impl Window {
    /// Every layer in words, weakest first.
    fn layers(&self) -> Vec<(StyleOwner, Vec<String>)> {
        let layers = self.c.style().layers.iter();
        layers
            .map(|l| (l.owner.clone(), sheet_words(&l.sheet).collect()))
            .collect()
    }

    /// What the top layer sets.
    fn top(&self) -> Vec<String> {
        self.layers()
            .pop()
            .map(|(_, words)| words)
            .unwrap_or_default()
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.dir.join("config/config.mr")).unwrap_or_default()
    }
}

#[test]
fn a_session_patches_its_sheet_undoes_it_and_ends_with_it() {
    let mut w = Window::open("live-sheet");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let before = w.files();
    w.call(
        &mut agent,
        restyle(&[("accent", "#ff8800")], &[rule("status", "", "height=30")]),
    )
    .unwrap();
    assert_eq!(w.top(), ["$accent #ff8800", "status height=30"]);
    assert_eq!(w.ui().changes.len(), 1);
    assert_eq!(w.ui().changes[0].note, "$accent, status");
    w.call(&mut agent, restyle(&[], &[rule("status", "", "gap=4")]))
        .unwrap();
    assert_eq!(w.top(), ["$accent #ff8800", "status gap=4 height=30"]);
    let look = w
        .call(&mut agent, LiveRequest::Look { name: None })
        .unwrap();
    let LiveAnswer::Text { text } = look else {
        panic!("{look:?}");
    };
    assert!(text.contains("\n  status gap=4 height=30"), "{text}");

    // The same again is no change, and a colour can be taken back alone.
    let rev = w.c.style().rev;
    w.call(&mut agent, restyle(&[], &[rule("status", "", "gap=4")]))
        .unwrap();
    assert_eq!((w.c.style().rev, w.ui().changes.len()), (rev, 2));
    w.call(&mut agent, restyle(&[("accent", "")], &[])).unwrap();
    assert_eq!(w.top(), ["status gap=4 height=30"]);
    assert_eq!(w.ui().changes[2].note, "$accent as before");

    for left in [
        &["$accent #ff8800", "status gap=4 height=30"][..],
        &["$accent #ff8800", "status height=30"],
        &[],
    ] {
        w.call(&mut agent, LiveRequest::Undo { name: None })
            .unwrap();
        assert_eq!(w.top(), left);
    }
    assert!(w.ui().changes.is_empty());

    w.call(&mut agent, restyle(&[], &[rule("status", "", "height=30")]))
        .unwrap();
    w.press(LiveCmd::Pause);
    assert!(w.layers().is_empty());
    w.press(LiveCmd::Resume);
    assert_eq!(w.top(), ["status height=30"]);
    w.press(LiveCmd::End { session: None });
    assert!(w.layers().is_empty());
    assert_eq!(w.files(), before, "nothing was written");
}

#[test]
fn a_mistake_refuses_the_whole_request() {
    let mut w = Window::open("live-sheet-refused");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let size = w.c.view_prefs().font_size;
    let nowhere = StyleRule {
        part: "nowhere".into(),
        height: 3,
        ..StyleRule::default()
    };
    let good = rule("status", "", "height=30");
    for (sheet, hint) in [
        (restyle(&[], &[good.clone(), nowhere]), "nowhere"),
        (
            restyle(&[], &[good.clone(), rule("status", "", "bg=$brand")]),
            "$brand",
        ),
        (
            restyle(&[("accent", "orange")], std::slice::from_ref(&good)),
            "orange",
        ),
    ] {
        let LiveRequest::Style { sheet, .. } = sheet else {
            unreachable!()
        };
        let request = LiveRequest::Style {
            settings: BTreeMap::from([("font_size".into(), json!(22))]),
            sheet,
        };
        let e = w.refused(&mut agent, request);
        assert_eq!(e.code, LiveErrorCode::Invalid);
        assert!(e.message.contains(hint), "{}", e.message);
    }
    // And a wrong setting takes the good rule down with it.
    let request = LiveRequest::Style {
        settings: BTreeMap::from([("font_size".into(), json!(200))]),
        sheet: StyleSheet {
            rules: vec![good],
            ..StyleSheet::default()
        },
    };
    w.refused(&mut agent, request);
    assert!(w.layers().is_empty() && w.ui().changes.is_empty());
    assert_eq!((w.c.style().rev, w.c.view_prefs().font_size), (0, size));
}

#[test]
fn sessions_lie_in_the_order_they_styled_with_the_person_on_top() {
    let mut w = Window::open("live-sheet-order");
    let mut one = w.granted("One", LiveScope::Interface);
    let mut two = w.granted("Two", LiveScope::Interface);
    let height = |n: u32| restyle(&[], &[rule("status", "", &format!("height={n}"))]);
    w.press(edit(StyleEdit::Set(rule("status", "", "height=50"))));
    w.call(&mut one, height(31)).unwrap();
    w.call(&mut two, height(32)).unwrap();
    let words = |w: &Window| -> Vec<String> {
        w.layers()
            .into_iter()
            .flat_map(|(_, words)| words)
            .collect()
    };
    assert_eq!(
        words(&w),
        ["status height=31", "status height=32", "status height=50"]
    );
    w.call(&mut one, height(33)).unwrap();
    assert_eq!(
        words(&w),
        ["status height=32", "status height=33", "status height=50"]
    );
    assert!(w.layers()[2].0.is_person());
}

#[test]
fn the_person_previews_commits_once_and_takes_it_back() {
    let mut w = Window::open("live-sheet-person");
    let height = |n: u32| rule("status", "", &format!("height={n}"));
    for n in 30..34 {
        w.press(edit(StyleEdit::Preview(Some(height(n)))));
        assert_eq!(w.top(), [format!("status height={n}")]);
    }
    assert!(w.ui().changes.is_empty(), "a drag is no change yet");
    w.press(edit(StyleEdit::Preview(None)));
    assert!(w.layers().is_empty());

    w.press(edit(StyleEdit::Preview(Some(height(40)))));
    w.press(edit(StyleEdit::Set(height(41))));
    assert_eq!(w.top(), ["status height=41"]);
    assert_eq!(w.ui().changes.len(), 1);
    assert!(w.ui().changes[0].yours);
    // The same value is no change, and an empty rule takes it away.
    w.press(edit(StyleEdit::Set(height(41))));
    assert_eq!(w.ui().changes.len(), 1);
    w.press(edit(StyleEdit::Set(rule("status", "", ""))));
    assert!(w.layers().is_empty());
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.top(), ["status height=41"]);

    // An agent cannot undo it, and Keep writes it.
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.refused(&mut agent, LiveRequest::Undo { name: None });
    w.press(edit(StyleEdit::Preview(Some(height(60)))));
    w.press(keep_look());
    assert_eq!(
        w.layers(),
        [(StyleOwner::Config, vec!["status height=41".to_owned()])]
    );
    assert!(w.ui().changes.is_empty());
    assert!(w.config_text().contains("height: 41"));
}

#[test]
fn a_kept_sheet_comes_back_from_the_config() {
    let mut w = Window::open("live-sheet-keep");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let caret = || rule("editor.caret", "insert", "width=3 shape=bar bg=$brand/60");
    let sheet = restyle(
        &[("brand", "#ff8800")],
        &[caret(), rule("status", "", "height=30")],
    );
    let words = [
        "$brand #ff8800",
        &crate::styles::rule_words(&caret()),
        "status height=30",
    ]
    .map(str::to_owned)
    .to_vec();
    w.call(&mut agent, sheet.clone()).unwrap();
    w.press(keep_look());
    assert_eq!(w.layers(), [(StyleOwner::Config, words.clone())]);
    assert!(w.status(&mut agent).sheet.is_empty());
    let rev = w.c.style().rev;
    w.c.reload_config();
    w.frame();
    assert_eq!(
        (w.layers(), w.c.style().rev),
        (vec![(StyleOwner::Config, words)], rev)
    );

    // What is sent right after a keep stays, and the person's own later edit wins.
    w.call(
        &mut agent,
        restyle(&[], &[rule("status", "", "height=36 gap=9")]),
    )
    .unwrap();
    w.frame();
    assert_eq!(w.top(), ["status gap=9 height=36"]);
    let mut cfg = w.c.config.config().clone();
    cfg.style.rules.last_mut().unwrap().height = 38;
    assert!(w.c.use_config(&cfg));
    w.frame();
    assert_eq!(w.top(), ["status gap=9"]);
    w.call(&mut agent, LiveRequest::Undo { name: None })
        .unwrap();
    assert_eq!(w.layers().len(), 1);
}

#[test]
fn a_handwritten_config_stays_and_the_lines_do_what_they_say() {
    let mut w = Window::open("live-sheet-hand");
    let config = w.dir.join("config/config.mr");
    let hand = |field: &str| {
        format!(
            "// mine\nimport editor\npub pure fn config() -> editor.EditorConfig {{\n    \
             editor.EditorConfig(\n{field}\n)\n}}\n"
        )
    };
    std::fs::write(&config, hand("font_size: 15,")).unwrap();
    w.c.config_file_changed();
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let mut request = restyle(
        &[("brand", "#ff8800")],
        &[rule(
            "editor.caret",
            "insert",
            "width=3 shape=bar bg=$brand",
        )],
    );
    if let LiveRequest::Style { settings, .. } = &mut request {
        settings.insert("font_size".into(), json!(21));
    }
    w.call(&mut agent, request).unwrap();
    let shown = w.top();
    w.press(keep_look());
    assert_eq!(w.config_text(), hand("font_size: 15,"));
    let lines = w.c.toasts().last().unwrap().detail.clone();
    assert!(lines.contains("editor.StyleRule("), "{lines}");
    std::fs::write(&config, hand(&lines)).unwrap();
    w.press(LiveCmd::End { session: None });
    w.c.config_file_changed();
    w.frame();
    assert_eq!(w.layers(), [(StyleOwner::Config, shown)]);
    assert!((w.c.view_prefs().font_size - 21.0).abs() < f32::EPSILON);
}

#[test]
fn a_live_module_brings_its_rules_and_takes_them_along() {
    let mut w = Window::open("live-sheet-module");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let source = |height: u32| {
        format!(
            "{}\npub pure fn extensions() -> editor.Extensions {{\n    editor.Extensions(style: \
             editor.StyleSheet(rules: [editor.StyleRule(part: \"status\", height: {height})]))\n}}\n",
            tally("Look", 1)
        )
    };
    w.module(
        &mut agent,
        put("tally", &source(30), None, LivePlace::Right),
    );
    w.frame();
    let owner = || StyleOwner::Plugin("live_tally".into());
    assert_eq!(w.layers(), [(owner(), vec!["status height=30".to_owned()])]);
    w.module(&mut agent, change("tally", &source(31), 1));
    w.frame();
    assert_eq!(w.layers(), [(owner(), vec!["status height=31".to_owned()])]);
    w.press(LiveCmd::Pause);
    assert!(w.layers().is_empty());
    w.press(LiveCmd::Resume);
    assert_eq!(w.top(), ["status height=31"]);
    w.call(
        &mut agent,
        LiveRequest::Remove {
            name: "tally".into(),
        },
    )
    .unwrap();
    w.frame();
    assert!(w.layers().is_empty());
}

#[test]
fn one_property_is_taken_back_alone_and_an_undo_restores_it() {
    let mut w = Window::open("live-sheet-property");
    let mut cfg = w.c.config.config().clone();
    cfg.style.rules = vec![rule("status", "", "height=28")];
    assert!(w.c.use_config(&cfg));
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.call(
        &mut agent,
        restyle(&[], &[rule("status", "", "height=30 gap=4")]),
    )
    .unwrap();
    let back = |props: &str| restyle(&[], &[rule("status", "", props)]);
    w.call(&mut agent, back("height=null bg=#112233")).unwrap();
    assert_eq!(w.top(), ["status bg=#112233 gap=4"]);
    // What the person has counts again, and no rule remembers what went.
    let height = |w: &Window| {
        let layers = w.c.style().layers;
        let sheets: Vec<_> = layers.iter().map(|l| &*l.sheet).collect();
        let (table, _) = zeile_protocol::StyleTable::resolve(&sheets, &|_| None);
        table.get(zeile_protocol::Part::Status, None).height
    };
    assert_eq!(height(&w), Some(28));
    assert_eq!(
        w.status(&mut agent).sheet.rules,
        [rule("status", "", "bg=#112233 gap=4")]
    );
    w.call(&mut agent, back("bg=null gap=null")).unwrap();
    assert_eq!(w.top(), ["status height=28"], "only the config is left");
    let notes: Vec<_> = w.ui().changes.iter().map(|c| c.note.clone()).collect();
    assert_eq!(
        notes[1..],
        ["status bg=#112233 height=null", "status bg, gap as before",]
    );
    // What is not there cannot go, and that is no change.
    w.call(&mut agent, back("gap=null")).unwrap();
    assert_eq!(w.ui().changes.len(), 3);

    for (left, tall) in [
        ("status bg=#112233 gap=4", Some(28)),
        ("status gap=4 height=30", Some(30)),
    ] {
        w.call(&mut agent, LiveRequest::Undo { name: None })
            .unwrap();
        assert_eq!((w.top(), height(&w)), (vec![left.to_owned()], tall));
    }
    w.call(&mut agent, restyle(&[], &[rule("status", "", "")]))
        .unwrap();
    assert_eq!(w.top(), ["status height=28"], "the whole rule still goes");
}

#[test]
fn what_cannot_be_taken_back_is_refused() {
    let mut w = Window::open("live-sheet-no-property");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    let mut wrong = rule("status", "", "height=30");
    wrong.clear = vec!["shape".into()];
    for (request, hint) in [
        (restyle(&[], &[wrong]), "`shape`"),
        (restyle(&[("bad-name", "")], &[]), "no token name"),
    ] {
        let e = w.refused(&mut agent, request);
        assert!(e.message.contains(hint), "{}", e.message);
    }
    assert!(w.layers().is_empty());
    let e = w.style(&mut agent, json!({"font_sise": 20})).unwrap_err();
    assert!(e.message.contains("`font_size`"), "{}", e.message);
}

#[test]
fn the_person_changes_a_colour_undoes_it_and_keeps_it() {
    let mut w = Window::open("live-sheet-token");
    let set = |name: &str, value: &str| {
        edit(StyleEdit::SetToken {
            name: name.into(),
            value: value.into(),
        })
    };
    let preview = |value: &str| {
        edit(StyleEdit::PreviewToken {
            name: "accent".into(),
            value: value.into(),
        })
    };
    for value in ["#110000", "#220000"] {
        w.press(preview(value));
        assert_eq!(w.top(), [format!("$accent {value}")]);
    }
    assert!(w.ui().changes.is_empty(), "a drag is no change yet");
    w.press(edit(StyleEdit::Preview(None)));
    assert!(w.layers().is_empty());

    // Colours and rules share one timeline.
    w.press(set("accent", "#ff8800"));
    w.press(edit(StyleEdit::Set(rule("status", "", "bg=$accent"))));
    w.press(set("brand", "$accent/40"));
    let notes: Vec<String> = w.ui().changes.iter().map(|c| c.note.clone()).collect();
    assert_eq!(
        notes,
        ["$accent #ff8800", "status bg=$accent", "$brand $accent/40"]
    );
    assert!(w.ui().changes.iter().all(|c| c.yours));
    w.press(set("accent", ""));
    assert_eq!(w.top(), ["$brand $accent/40", "status bg=$accent"]);
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(
        w.top(),
        ["$accent #ff8800", "$brand $accent/40", "status bg=$accent"]
    );
    // One that leads back to itself, or that a rule still needs, is refused as a whole.
    let shown = w.top();
    w.press(set("brand", "$brand/40"));
    w.press(edit(StyleEdit::Set(rule("toolbar", "", "bg=$brand"))));
    w.press(set("brand", ""));
    assert_eq!(w.ui().changes.len(), 4);
    w.press(LiveCmd::Undo { to: None });
    assert_eq!(w.top(), shown);

    w.press(preview("#330000"));
    w.press(keep_look());
    assert_eq!(w.layers(), [(StyleOwner::Config, shown.clone())]);
    assert!(w.config_text().contains(r##""accent": "#ff8800""##));
    w.c.reload_config();
    w.frame();
    assert_eq!(w.layers(), [(StyleOwner::Config, shown)]);
}

#[test]
fn a_kept_colour_replaces_the_one_in_the_config() {
    let mut w = Window::open("live-sheet-token-again");
    let set = |value: &str| {
        edit(StyleEdit::SetToken {
            name: "accent".into(),
            value: value.into(),
        })
    };
    for value in ["#ff8800", "#0088ff"] {
        w.press(set(value));
        w.press(keep_look());
        assert_eq!(
            w.layers(),
            [(StyleOwner::Config, vec![format!("$accent {value}")])]
        );
    }
    assert!(!w.config_text().contains("ff8800"));
}

/// A look that was only tried out is gone with the pause, and Keep never writes it.
#[test]
fn a_preview_does_not_outlive_a_pause() {
    let mut w = Window::open("live-sheet-preview-pause");
    let preview = || edit(StyleEdit::Preview(Some(rule("status", "", "fg=#ff8800"))));
    for cancel in [false, true] {
        w.press(preview());
        assert_eq!(w.top(), ["status fg=#ff8800"]);
        w.press(LiveCmd::Pause);
        if cancel {
            w.press(edit(StyleEdit::Preview(None)));
        }
        w.press(LiveCmd::Resume);
        assert!(w.layers().is_empty());
    }
    w.press(preview());
    w.press(LiveCmd::Pause);
    w.press(LiveCmd::Resume);
    w.press(edit(StyleEdit::Set(rule("status", "", "height=25"))));
    w.press(keep_look());
    assert!(!w.config_text().contains("ff8800"));
}

#[test]
fn what_keep_leaves_out_names_colours_and_parts_too() {
    let mut w = Window::open("live-sheet-left-out");
    let mut agent = w.granted("Agent", LiveScope::Interface);
    assert_eq!(w.c.changed_look(), None);
    let rules = [
        rule("tabs.tab", "", "height=30"),
        rule("tabs.tab", "hover", "bg=#112233"),
        rule("toolbar", "", "height=40"),
    ];
    w.call(&mut agent, restyle(&[("accent", "#ff8800")], &rules))
        .unwrap();
    let look = w.c.changed_look();
    assert_eq!(look.as_deref(), Some("$accent, tabs.tab, toolbar"));
}

fn unset(tokens: &[&str], rules: &[StyleRule]) -> LiveCmd {
    LiveCmd::Unset(Box::new(StyleSheet {
        tokens: tokens
            .iter()
            .map(|name| ((*name).to_owned(), String::new()))
            .collect(),
        rules: rules.to_vec(),
    }))
}

#[test]
fn the_person_takes_values_of_their_own_config_back() {
    let mut w = Window::open("live-sheet-unset");
    for (name, value) in [("quiet", "#808080"), ("accent", "#ff8800")] {
        w.press(edit(StyleEdit::SetToken {
            name: name.into(),
            value: value.into(),
        }));
    }
    for set in [
        rule("status", "", "gap=4 height=30"),
        rule("editor.caret", "insert", "width=3"),
        rule("syntax.comment", "", "fg=$quiet"),
    ] {
        w.press(edit(StyleEdit::Set(set)));
    }
    w.press(keep_look());
    assert_eq!(w.layers().len(), 1);
    w.press(edit(StyleEdit::Set(rule("status", "", "height=50"))));

    // One property. What the person has on screen over it stays.
    let height = rule_from("status", "", [("height", "null".to_owned())]).unwrap();
    w.press(unset(&[], &[height]));
    w.frame();
    let text = w.config_text();
    assert!(text.contains("gap: 4") && !text.contains("height: 30"));
    assert_eq!(w.top(), ["status height=50"]);
    let toast = w.c.toasts().last().unwrap();
    assert_eq!(toast.title, "Removed from config.mr");
    assert_eq!(toast.detail, "status height=30");
    // One rule.
    w.press(unset(&[], &[rule("editor.caret", "insert", "")]));
    assert!(!w.config_text().contains("editor.caret"));

    // A colour goes when nothing uses it any more. One of the theme always can.
    let before = w.config_text();
    w.press(unset(&["quiet"], &[]));
    assert_eq!(w.config_text(), before);
    let toast = w.c.toasts().last().unwrap();
    assert!(toast.detail.contains("syntax.comment"), "{}", toast.detail);
    // Also not while a session has one of that name, because sessions end.
    let mut agent = w.granted("Agent", LiveScope::Interface);
    w.call(&mut agent, restyle(&[("quiet", "#ffffff")], &[]))
        .unwrap();
    w.press(unset(&["quiet"], &[]));
    assert_eq!(w.config_text(), before);
    w.call(&mut agent, LiveRequest::Undo { name: None })
        .unwrap();
    w.press(unset(&["accent"], &[rule("syntax.comment", "", "")]));
    w.press(unset(&["quiet"], &[]));
    let text = w.config_text();
    assert!(!text.contains("quiet") && !text.contains("#ff8800"));
    assert_eq!(
        w.layers()[0],
        (StyleOwner::Config, vec!["status gap=4".to_owned()])
    );
}

#[test]
fn values_of_a_handwritten_config_are_only_named() {
    let mut w = Window::open("live-sheet-unset-hand");
    let config = w.dir.join("config/config.mr");
    let hand = "// mine\nimport editor\npub pure fn config() -> editor.EditorConfig {\n    \
                editor.EditorConfig(style: editor.StyleSheet(rules: [\n        \
                editor.StyleRule(part: \"status\", height: 30),\n    ]))\n}\n";
    std::fs::write(&config, hand).unwrap();
    w.c.config_file_changed();
    w.frame();
    assert_eq!(w.top(), ["status height=30"]);
    w.press(unset(&[], &[rule("status", "", "")]));
    assert_eq!(w.config_text(), hand);
    assert_eq!(w.top(), ["status height=30"]);
    let toast = w.c.toasts().last().unwrap();
    assert!(toast.detail.contains("status height=30"));
    assert_eq!(toast.action_cmd, "edit_config");
}
