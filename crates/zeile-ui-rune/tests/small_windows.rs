//! Headless tests for windows down to 420x400, the smallest a Mac allows, without any style:
//! cards end inside the window and nothing lies over something else.

use rune::{ElementInfo, Env, Runtime};
use zeile_core::{KeyInput, Workspace};
use zeile_protocol::{Action, NodeKind, PopupData, UiDocument, UiNode};
use zeile_ui_rune::{
    AgentStudioView, CompletionOverlay, CompletionRow, EditorHost, LaunchSpec, PickerKind,
    PickerOverlay, PickerRow, SettingsView, SimpleHost, UiOverlay, UiState,
};

type Size = (f32, f32);

const SMALLEST: Size = (420.0, 400.0);

fn host() -> SimpleHost {
    let mut host = SimpleHost::new(Workspace::with_text(&"let x = 1;\n".repeat(60)));
    host.set_branch("main", false);
    host
}

fn runtime(host: SimpleHost, size: Size) -> Runtime<UiState> {
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    rt.frame(0.0);
    // The sheet of the next keys waits a moment.
    rt.frame(1.0);
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..4 {
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }
}

fn resize(rt: &mut Runtime<UiState>, size: Size) {
    rt.set_viewport(size, 2.0);
    settle(rt);
}

fn el(all: &[ElementInfo], key: &str) -> ElementInfo {
    let mut found = all.iter();
    found
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("{key} is laid out"))
        .clone()
}

fn text(all: &[ElementInfo], text: &str) -> ElementInfo {
    let mut found = all.iter();
    found
        .find(|e| e.text.as_deref() == Some(text))
        .unwrap_or_else(|| panic!("`{text}` is laid out"))
        .clone()
}

/// The whole of `e` can be seen.
#[track_caller]
fn assert_seen(e: &ElementInfo, size: Size) {
    let ([x, y, w, h], [vx, vy, vw, vh]) = (e.rect, e.visible);
    let what = e.key.as_ref().or(e.text.as_ref());
    assert!(
        (x - vx).abs() < 0.6 && (y - vy).abs() < 0.6 && w - vw < 0.6 && h - vh < 0.6,
        "{what:?} {:?} is cut to {:?}",
        e.rect,
        e.visible
    );
    assert!(
        x >= -0.6 && y >= -0.6 && x + w <= size.0 + 0.6 && y + h <= size.1 + 0.6,
        "{what:?} {:?} leaves {size:?}",
        e.rect
    );
}

/// No two of `parts` lie over each other.
#[track_caller]
fn assert_apart(parts: &[ElementInfo], size: Size) {
    for (i, a) in parts.iter().enumerate() {
        for b in &parts[i + 1..] {
            let ([ax, ay, aw, ah], [bx, by, bw, bh]) = (a.rect, b.rect);
            let over = ax + 0.6 < bx + bw
                && bx + 0.6 < ax + aw
                && ay + 0.6 < by + bh
                && by + 0.6 < ay + ah;
            let name = |e: &ElementInfo| e.key.clone().or_else(|| e.text.clone());
            assert!(
                !over,
                "{:?} {:?} lies over {:?} {:?} at {size:?}",
                name(a),
                a.rect,
                name(b),
                b.rect
            );
        }
    }
}

/// The completion list as `examples/calm_popups` draws it: a row each and a last line.
fn calm(data: &PopupData) -> Option<UiDocument> {
    let mut nodes: Vec<UiNode> = data
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let chosen = i64::try_from(i).unwrap() == data.selected;
            UiNode {
                active: chosen,
                action: Some(Action::new("pick")),
                ..UiNode::list_item(
                    format!("row{i}"),
                    &*item.label,
                    if chosen { &*item.detail } else { "" },
                )
            }
            .with_icon("symbol")
        })
        .collect();
    nodes.push(UiNode {
        kind: NodeKind::StatLine,
        ..UiNode::list_item(
            "place",
            format!(
                "{} of {}",
                data.first as i64 + data.selected + 1,
                data.total
            ),
            "",
        )
    });
    Some(UiDocument {
        roots: (0..nodes.len()).collect(),
        nodes,
        ..UiDocument::default()
    })
}

fn completion(selected: usize) -> UiOverlay {
    UiOverlay::Completion(CompletionOverlay {
        rows: (0..40)
            .map(|i| CompletionRow {
                label: format!("item_{i}"),
                detail: "fn()".into(),
                kind: "Function".into(),
            })
            .collect(),
        selected,
    })
}

#[test]
fn a_plugins_completion_list_takes_the_height_the_window_has() {
    const LARGE: Size = (1280.0, 800.0);
    let mut host = host();
    host.set_popup("completion", Box::new(calm));
    host.set_overlay(Some(completion(15)));
    let mut rt = runtime(host, LARGE);
    let all = rt.elements();
    for i in 9..22 {
        assert_seen(&text(&all, &format!("item_{i}")), LARGE);
    }
    assert_seen(&text(&all, "16 of 40"), LARGE);
    // Neither a low window nor a caret near its bottom pushes the card out.
    for size in [LARGE, (900.0, 600.0), (640.0, 480.0), SMALLEST] {
        for lines in [0, 12, 40] {
            let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
            host.set_overlay(None);
            for _ in 0..60 {
                host.handle_key(KeyInput::char('k'));
            }
            for _ in 0..lines {
                host.handle_key(KeyInput::char('j'));
            }
            resize(&mut rt, size);
            let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
            host.set_overlay(Some(completion(15)));
            rt.invalidate();
            settle(&mut rt);
            let all = rt.elements();
            assert_seen(&el(&all, "overlay-completion"), size);
            assert_seen(&text(&all, "item_15"), size);
        }
    }
}

fn picker(kind: PickerKind) -> UiOverlay {
    let row = |label: &str, detail: &str, category: &str, hint: &str| PickerRow {
        label: label.into(),
        detail: detail.into(),
        category: category.into(),
        hint: hint.into(),
        ..PickerRow::default()
    };
    UiOverlay::Picker(PickerOverlay {
        kind,
        title: "Commands".into(),
        query: "a query that is longer than its field can be".into(),
        rows: vec![
            row(
                "Toggle live follow of agent edits",
                "follow_agent_edits",
                "Agent",
                "space F",
            ),
            row(
                "Open the pull and merge requests of this project",
                "",
                "Git",
                "space R",
            ),
            row(
                "crates/zeile-ui-rune/src/a_file_with_a_rather_long_name.rs",
                "crates/zeile-ui-rune/src",
                "",
                "",
            ),
        ],
        selected: 0,
        status: "1 open · 3 files · 4 commands".into(),
        preview: None,
    })
}

/// Symbols can have the same name, and then the line tells them apart.
#[test]
fn a_symbol_keeps_its_line_in_a_narrow_window() {
    let row = |line: u32| PickerRow {
        label: "a_function_with_a_name_that_is_longer_than_a_narrow_window_is_wide".into(),
        detail: format!("line {line} · crates/zeile-ui-rune/src/overlay.rs"),
        ..PickerRow::default()
    };
    let mut host = host();
    host.set_overlay(Some(UiOverlay::Picker(PickerOverlay {
        kind: PickerKind::Choices,
        title: "Symbols".into(),
        query: String::new(),
        rows: vec![row(12), row(3456)],
        selected: 0,
        status: String::new(),
        preview: None,
    })));
    let mut rt = runtime(host, SMALLEST);
    for size in [SMALLEST, (420.0, 700.0)] {
        resize(&mut rt, size);
        let all = rt.elements();
        for (i, place) in ["line 12", "line 3456"].into_iter().enumerate() {
            let place = text(&all, place);
            assert_seen(&place, size);
            let row = el(&all, &format!("picker-row-{i}")).rect;
            assert!(place.rect[0] + place.rect[2] <= row[0] + row[2] + 0.6);
        }
    }
}

#[test]
fn the_palette_and_the_file_picker_fit_the_narrowest_window() {
    let mut rt = runtime(host(), SMALLEST);
    for kind in [PickerKind::Commands, PickerKind::Files] {
        let host = rt.state.host_as_mut::<SimpleHost>().unwrap();
        host.set_overlay(Some(picker(kind)));
        rt.invalidate();
        for size in [SMALLEST, (420.0, 700.0), (720.0, 700.0)] {
            resize(&mut rt, size);
            let all = rt.elements();
            assert_seen(&el(&all, "picker-card"), size);
            assert_seen(&text(&all, "1 open · 3 files · 4 commands"), size);
            for i in 0..3 {
                let row = el(&all, &format!("picker-row-{i}"));
                assert_seen(&row, size);
                let at = all.iter().position(|e| e.key == row.key).unwrap();
                let inside = |i: usize| {
                    std::iter::successors(all[i].parent, |&p| all[p].parent).any(|p| p == at)
                };
                let texts: Vec<_> = (0..all.len())
                    .filter(|&i| all[i].text.is_some() && inside(i))
                    .map(|i| all[i].clone())
                    .collect();
                for t in &texts {
                    assert!(
                        t.rect[0] + t.rect[2] <= row.rect[0] + row.rect[2] + 0.6,
                        "{:?} {:?} leaves its row {:?} at {size:?}",
                        t.text,
                        t.rect,
                        row.rect
                    );
                }
                assert_apart(&texts, size);
            }
        }
    }
}

/// What a setting is about and its control never cover each other, and both can be used.
#[test]
fn settings_and_their_controls_keep_apart() {
    let mut host = host();
    host.set_settings_view(Some(SettingsView::default()));
    let mut rt = runtime(host, SMALLEST);
    let controls = [
        ("theme", "setting-theme-browse"),
        ("zen_width", "setting-stepper-zen_width"),
        ("font_family", "setting-fontpicker-font_family"),
        ("keymap", "setting-choice-keymap"),
    ];
    for width in [420.0, 520.0, 599.0, 600.0, 700.0, 799.0, 800.0, 1200.0] {
        // Tall enough for every setting, so nothing is scrolled away.
        let size = (width, 6000.0);
        resize(&mut rt, size);
        let all = rt.elements();
        for (id, control) in controls {
            let about = zeile_protocol::SETTINGS_CATALOG.iter().find(|d| d.id == id);
            let about = text(&all, about.unwrap().description);
            let control = el(&all, control);
            let name = text(&all, id);
            assert_apart(&[name, about.clone(), control.clone()], size);
            let card = el(&all, &format!("setting-{id}"));
            for part in [&about, &control] {
                assert!(
                    part.rect[0] + part.rect[2] <= card.rect[0] + card.rect[2] + 0.6,
                    "{id} leaves its card at {size:?}: {:?}",
                    part.rect
                );
            }
            assert!(about.rect[2] >= 100.0, "{id} at {size:?}: {:?}", about.rect);
        }
    }
}

/// No name in Settings runs over its control or is cut to a letter, in any width.
#[test]
fn every_setting_has_room_for_its_names() {
    let family = "Menlo";
    let mut host = host();
    host.set_settings_view(Some(SettingsView {
        resolved_mono: family.into(),
        nerd_font_active: true,
        config: zeile_protocol::EditorConfig {
            nerd_font: true,
            ..Default::default()
        },
        ..SettingsView::default()
    }));
    let mut rt = runtime(host, SMALLEST);
    for width in [420.0, 520.0, 599.0, 600.0, 700.0, 799.0, 800.0, 1200.0] {
        let size = (width, 6000.0);
        resize(&mut rt, size);
        let all = rt.elements();
        for d in zeile_protocol::SETTINGS_CATALOG {
            let card = el(&all, &format!("setting-{}", d.id)).rect;
            let toggle = format!("setting-toggle-{}", d.id);
            let end = all
                .iter()
                .find(|e| e.key.as_deref() == Some(&toggle))
                .map_or(card[0] + card[2], |e| e.rect[0]);
            for word in [d.title, d.mr_field] {
                let part = all.iter().find(|e| {
                    e.text.as_deref() == Some(word) && e.path.contains(&format!("setting-{}", d.id))
                });
                let [x, _, w, _] = part.expect(word).rect;
                assert!(x + w <= end + 0.6, "{word} at {width}: {x} {w} {end}");
            }
            // The frame of a stepper holds its buttons and nothing else.
            let stepper = format!("setting-stepper-{}", d.id);
            if let Some(e) = all.iter().find(|e| e.key.as_deref() == Some(&stepper)) {
                assert!(e.rect[2] < 140.0, "{stepper} at {width}: {:?}", e.rect);
            }
        }
        let column = el(&all, "settings-column").rect;
        for e in all
            .iter()
            .filter(|e| e.path.contains("settings-nerd-glyphs"))
        {
            assert!(e.rect[0] + e.rect[2] <= column[0] + column[2] + 0.6);
        }
        let badge = el(&all, "settings-font-badge").rect;
        for word in [family, "Ligatures ON"] {
            let of = |e: &&rune::ElementInfo| {
                e.text.as_deref() == Some(word) && e.path.contains("settings-font-badge")
            };
            let part = all.iter().find(of).expect(word);
            assert!(part.rect[2] >= 30.0, "{word} at {width}: {:?}", part.rect);
            assert!(part.rect[0] + part.rect[2] <= badge[0] + badge[2] + 0.6);
        }
    }
}

/// The first change does not move the settings away from the pointer.
#[test]
fn settings_stay_in_place_when_the_file_is_no_longer_by_hand() {
    let view = |still: bool| SettingsView {
        is_handwritten_source: still,
        was_handwritten: !still,
        ..SettingsView::default()
    };
    for width in [420.0, 520.0, 700.0, 900.0, 1200.0] {
        let place = |still| {
            let mut host = host();
            host.set_settings_view(Some(view(still)));
            let mut rt = runtime(host, (width, 900.0));
            resize(&mut rt, (width, 900.0));
            el(&rt.elements(), "setting-theme").rect
        };
        assert_eq!(place(true), place(false), "{width}");
    }
}

#[test]
fn the_header_of_settings_never_overlaps_itself() {
    let mut host = host();
    host.set_settings_view(Some(SettingsView {
        config_path: "~/.config/zeile/config.mr".into(),
        ..SettingsView::default()
    }));
    let mut rt = runtime(host, SMALLEST);
    for width in [
        420.0, 480.0, 560.0, 640.0, 720.0, 800.0, 900.0, 1000.0, 1200.0, 1440.0,
    ] {
        let size = (width, 700.0);
        resize(&mut rt, size);
        let all = rt.elements();
        let parts = [
            "settings-title",
            "settings-search",
            "settings-edit-source",
            "settings-reset",
            "settings-close",
        ]
        .map(|key| el(&all, key));
        assert_apart(&parts, size);
        for part in &parts[1..] {
            assert_seen(part, size);
        }
        assert!(
            parts[1].rect[2] >= 140.0,
            "room to search at {size:?}: {:?}",
            parts[1].rect
        );
        // What the title holds stays in its place.
        let title = el(&all, "settings-title").rect;
        let name = all.iter().find(|e| e.text.as_deref() == Some("Settings"));
        if let Some(name) = name {
            assert_seen(name, size);
            assert!(
                name.rect[0] + name.rect[2] <= title[0] + title[2] + 0.6,
                "{:?}",
                name.rect
            );
        }
    }
}

#[test]
fn an_empty_agent_studio_keeps_its_parts_apart() {
    let mut host = host();
    host.set_agent_studio(Some(AgentStudioView {
        draft_path: "~/Projects/github.com/niklas-heer/zeile".into(),
        ..studio()
    }));
    let mut rt = runtime(host, SMALLEST);
    for size in [
        SMALLEST,
        (420.0, 460.0),
        (420.0, 700.0),
        (720.0, 400.0),
        (1280.0, 800.0),
    ] {
        resize(&mut rt, size);
        let all = rt.elements();
        let button = el(&all, "agent-empty-action");
        assert_seen(&button, size);
        let place = el(&all, "agent-empty");
        assert_apart(
            &[
                place,
                el(&all, "agent-choose-project"),
                el(&all, "agent-draft-path"),
            ],
            size,
        );
        assert_apart(
            &[
                button,
                text(&all, "Start a thread"),
                el(&all, "agent-choose-project"),
                el(&all, "agent-draft-path"),
            ],
            size,
        );
    }
}

fn studio() -> AgentStudioView {
    AgentStudioView {
        providers: vec![zeile_ui_rune::AgentProviderView {
            available: true,
            ..zeile_ui_rune::AgentProviderView::default()
        }],
        ..AgentStudioView::default()
    }
}

#[test]
fn the_next_keys_stay_in_the_smallest_window_and_scroll() {
    for plugin in [false, true] {
        let mut host = host();
        if plugin {
            host.set_popup("which_key", Box::new(calm));
        }
        host.handle_key(KeyInput::char(' '));
        let mut rt = runtime(host, SMALLEST);
        for size in [SMALLEST, (420.0, 700.0), (720.0, 400.0)] {
            resize(&mut rt, size);
            let all = rt.elements();
            assert_seen(&el(&all, "pending-infobox"), size);
            assert_seen(&el(&all, "whichkey-crumb"), size);
        }
    }
}
