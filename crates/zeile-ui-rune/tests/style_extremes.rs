//! Headless tests for the largest and smallest values a rule may have, in large and small
//! windows: the chosen row of a list, what a question says and the main controls stay on
//! screen.

use std::collections::BTreeMap;
use std::sync::Arc;

use rune::{ElementInfo, Env, Runtime};
use zeile_core::{KeyInput, Workspace};
use zeile_protocol::{Part, PartState, Prop, StyleRule, StyleSheet, UiNode};
use zeile_ui_rune::{
    CompletionOverlay, CompletionRow, EditorHost, GitSectionKind, GitStatusItem, GitWorkbenchView,
    HoverCard, KeymapPickerOverlay, KeymapRow, LaunchSpec, PickerKind, PickerOverlay, PickerRow,
    PromptOverlay, QuitConfirm, SearchOverlay, SearchRow, SettingsView, SimpleHost, StyleLayer,
    StyleOwner, SurfaceItem, ThemeFilter, ThemePickerOverlay, ThemeRow, UiOverlay, UiState,
};

type Size = (f32, f32);

fn host() -> SimpleHost {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_branch("main", false);
    host
}

fn sheet(rules: Vec<StyleRule>) -> Vec<StyleLayer> {
    if rules.is_empty() {
        return Vec::new();
    }
    let sheet = StyleSheet {
        tokens: BTreeMap::new(),
        rules,
    };
    sheet.validate().expect("the test's own sheet is valid");
    vec![StyleLayer {
        owner: StyleOwner::Config,
        sheet: Arc::new(sheet),
    }]
}

fn settle(rt: &mut Runtime<UiState>) {
    // One frame lays it out, the next scrolls to the chosen row.
    for _ in 0..2 {
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }
}

fn runtime(mut host: SimpleHost, rules: Vec<StyleRule>, size: Size) -> Runtime<UiState> {
    host.set_style(sheet(rules));
    let mut rt = zeile_ui_rune::build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 1.0));
    rt.frame(0.0);
    // The sheet of the next keys waits a moment.
    rt.frame(1.0);
    settle(&mut rt);
    rt
}

fn restyle(rt: &mut Runtime<UiState>, rules: Vec<StyleRule>) {
    rt.state
        .host_as_mut::<SimpleHost>()
        .expect("simple host")
        .set_style(sheet(rules));
    rt.invalidate();
    settle(rt);
}

fn rule(name: &str, set: impl FnOnce(&mut StyleRule)) -> StyleRule {
    let (part, state) = name.split_once(':').unwrap_or((name, ""));
    let mut rule = StyleRule {
        part: part.to_owned(),
        state: state.to_owned(),
        ..StyleRule::default()
    };
    set(&mut rule);
    rule
}

fn shown<'a>(all: &'a [ElementInfo], key: &str) -> Option<&'a ElementInfo> {
    all.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

/// Why nobody can see or reach `key` in a window of `size`, if so.
fn hidden(all: &[ElementInfo], key: &str, size: Size) -> Option<String> {
    let Some(e) = shown(all, key) else {
        return Some(format!("{key} is not there"));
    };
    let [x, y, w, h] = e.visible;
    let (left, top) = (x.max(0.0), y.max(0.0));
    let (right, bottom) = ((x + w).min(size.0), (y + h).min(size.1));
    // Half of it, or enough to read and to hit.
    let enough = |side: f32| (side * 0.5).min(14.0);
    (right - left < enough(e.rect[2]) || bottom - top < enough(e.rect[3]))
        .then(|| format!("{key} at {:?} shows only {:?}", e.rect, e.visible))
}

/// Why the first text of row `key` cannot be read, if so.
fn unread(all: &[ElementInfo], key: &str, size: Size) -> Option<String> {
    let Some(top) = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key) && !e.exiting)
    else {
        return Some(format!("{key} is not there"));
    };
    let within = |i: usize| std::iter::successors(Some(i), |&at| all[at].parent).any(|a| a == top);
    let text = (0..all.len()).find(|&i| all[i].text.is_some() && within(i));
    let Some(text) = text.map(|i| &all[i]) else {
        return Some(format!("{key} holds no text"));
    };
    let [x, y, w, h] = text.visible;
    let (left, right) = (x.max(0.0), (x + w).min(size.0));
    // The last point of a line of text is empty.
    let whole = y >= text.rect[1] - 1.1
        && h >= text.rect[3] - 1.1
        && y >= -0.6
        && y + h <= size.1 + 0.6
        && right - left >= text.rect[2].min(8.0);
    (!whole).then(|| {
        format!(
            "{:?} of {key} at {:?} shows only {:?}",
            text.text, text.rect, text.visible
        )
    })
}

fn picker(kind: PickerKind, selected: usize) -> UiOverlay {
    UiOverlay::Picker(PickerOverlay {
        kind,
        title: "Commands".into(),
        query: "co".into(),
        rows: (0..40)
            .map(|i| PickerRow {
                label: format!("Command {i}"),
                category: "Debug".into(),
                hint: "space h".into(),
                ..PickerRow::default()
            })
            .collect(),
        selected,
        status: "40".into(),
        preview: None,
    })
}

fn search(selected: usize) -> UiOverlay {
    UiOverlay::Search(SearchOverlay {
        query: "let".into(),
        rows: (0..40)
            .map(|i| SearchRow {
                path: "src/main.rs".into(),
                line: i + 1,
                snippet: "let x = 1;".into(),
                match_range: (0, 3),
            })
            .collect(),
        selected,
        status: "40 matches".into(),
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

fn themes(selected: usize) -> UiOverlay {
    UiOverlay::ThemePicker(ThemePickerOverlay {
        filter: ThemeFilter::All,
        sandbox: false,
        query: String::new(),
        rows: (0..12)
            .map(|i| ThemeRow {
                id: "zeile-dark".into(),
                name: format!("Theme {i}"),
                family: format!("Family {}", i / 2),
                ..ThemeRow::default()
            })
            .collect(),
        selected,
        status: "12 themes".into(),
    })
}

fn keymaps(selected: usize) -> UiOverlay {
    UiOverlay::KeymapPicker(KeymapPickerOverlay {
        sandbox: false,
        rows: (0..6)
            .map(|i| KeymapRow {
                label: format!("Home {i}"),
                badge: "HELIX".into(),
                description: "Selection first".into(),
                chords: vec!["space f".into(), "g d".into()],
                ..KeymapRow::default()
            })
            .collect(),
        selected,
    })
}

fn show(rt: &mut Runtime<UiState>, overlay: UiOverlay) {
    let host = rt.state.host_as_mut::<SimpleHost>().expect("simple host");
    host.set_overlay(Some(overlay));
}

fn with(overlay: UiOverlay) -> SimpleHost {
    let mut host = host();
    host.set_overlay(Some(overlay));
    host
}

/// Shows `overlay` with `rules` in a window of `size` and reads its row `key`.
fn read(rt: &mut Runtime<UiState>, overlay: UiOverlay, rules: &[StyleRule], size: Size, key: &str) {
    rt.set_viewport(size, 1.0);
    show(rt, overlay);
    restyle(rt, rules.to_vec());
    if let Some(why) = unread(&rt.elements(), key, size) {
        panic!("{size:?} {rules:?}: {why}");
    }
}

#[test]
fn the_chosen_command_stays_in_the_window_whatever_grows() {
    const LOW: Size = (1280.0, 640.0);
    let rules = [
        rule("palette", |r| r.size = 48),
        rule("palette.input", |r| r.height = 200),
        rule("palette.input", |r| r.height = 1200),
        rule("palette.row:selected", |r| r.height = 300),
        rule("palette.row", |r| r.height = 1200),
        rule("palette.row", |r| (r.size, r.border_width) = (48, 8)),
        rule("key", |r| (r.size, r.border_width) = (48, 8)),
    ];
    let mut rt = runtime(host(), Vec::new(), LOW);
    for rule in rules {
        for (at, size) in [(39, LOW), (0, LOW), (20, (640.0, 480.0))] {
            let key = format!("picker-row-{at}");
            let list = picker(PickerKind::Commands, at);
            read(&mut rt, list, std::slice::from_ref(&rule), size, &key);
        }
    }
}

#[test]
fn the_chosen_row_of_every_list_stays_in_the_window() {
    let grown = |part: &str| {
        vec![
            rule(part, |r| r.size = 40),
            rule(&format!("{part}.row"), |r| r.height = 90),
        ]
    };
    let mut rt = runtime(host(), Vec::new(), (1280.0, 640.0));
    for size in [(1280.0, 640.0), (640.0, 480.0)] {
        for rules in [Vec::new(), grown("palette")] {
            read(&mut rt, search(39), &rules, size, "search-row-39");
            read(&mut rt, themes(11), &rules, size, "theme-row-11");
            read(&mut rt, keymaps(5), &rules, size, "keymap-row-5");
        }
        for rules in [Vec::new(), grown("completion")] {
            read(&mut rt, completion(39), &rules, size, "completion-row-39");
        }
    }
}

#[test]
fn the_chosen_row_stays_in_sight_while_the_keys_move_it() {
    const LOW: Size = (1280.0, 480.0);
    let mut rt = runtime(
        with(picker(PickerKind::Commands, 0)),
        vec![rule("palette.row", |r| r.height = 80)],
        LOW,
    );
    for at in (0..18).chain([39, 38, 37]).chain((0..18).rev()) {
        show(&mut rt, picker(PickerKind::Commands, at));
        rt.invalidate();
        settle(&mut rt);
        let why = unread(&rt.elements(), &format!("picker-row-{at}"), LOW);
        assert_eq!(why, None);
    }
    // A smaller window and other sizes leave it in sight as well.
    rt.set_viewport((900.0, 360.0), 1.0);
    settle(&mut rt);
    assert_eq!(unread(&rt.elements(), "picker-row-0", (900.0, 360.0)), None);
    show(&mut rt, picker(PickerKind::Commands, 39));
    restyle(&mut rt, vec![rule("palette.row", |r| r.height = 130)]);
    assert_eq!(
        unread(&rt.elements(), "picker-row-39", (900.0, 360.0)),
        None
    );
}

/// Every keyed or written thing in bar `key` lies between its top and its bottom.
fn assert_holds(rt: &Runtime<UiState>, key: &str) {
    let all = rt.elements();
    let top = all
        .iter()
        .position(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} is laid out"));
    let bar = all[top].rect;
    for (i, e) in all.iter().enumerate() {
        let within = std::iter::successors(e.parent, |&at| all[at].parent).any(|at| at == top);
        if i != top && within && (e.key.is_some() || e.text.is_some()) {
            assert!(
                e.rect[1] >= bar[1] - 0.6 && e.rect[1] + e.rect[3] <= bar[1] + bar[3] + 0.6,
                "{:?} {:?} at {:?} sticks out of {key} {bar:?}",
                e.key,
                e.text,
                e.rect,
            );
        }
    }
}

#[test]
fn bars_hold_what_is_in_them_in_every_state() {
    let sheets = [
        vec![rule("status.mode:normal", |r| r.size = 42)],
        vec![rule("status.mode", |r| r.border_width = 8)],
        vec![rule("status.item", |r| (r.border_width, r.size) = (8, 30))],
        vec![rule("button", |r| r.border_width = 8)],
        vec![rule("button:selected", |r| r.border_width = 8)],
        vec![rule("input", |r| r.border_width = 8)],
        vec![rule("key", |r| (r.border_width, r.size) = (8, 20))],
        vec![
            rule("input", |r| r.border_width = 8),
            rule("key", |r| (r.border_width, r.size) = (8, 30)),
        ],
        vec![
            rule("toolbar", |r| (r.size, r.border_width) = (40, 8)),
            rule("button", |r| r.border_width = 8),
        ],
        vec![rule("status", |r| (r.size, r.border_width) = (40, 8))],
    ];
    for compact in [false, true] {
        let mut host = host();
        host.set_compact_chrome(compact);
        let pane = host.workspace().active_pane_id().0;
        let mut rt = runtime(host, Vec::new(), (1280.0, 800.0));
        for rules in &sheets {
            restyle(&mut rt, rules.clone());
            assert_holds(&rt, "top-bar");
            assert_holds(&rt, "status-bar");
            assert_holds(&rt, &format!("pane-header-{pane}"));
        }
    }
    // A tab in a window without the keyboard, and the line you type a command in.
    let mut host = host();
    host.handle_key(KeyInput::char(':'));
    host.handle_key(KeyInput::char('w'));
    let rules = vec![rule("command_line", |r| (r.height, r.size) = (60, 30))];
    assert_holds(&runtime(host, rules, (1280.0, 800.0)), "status-bar");
}

/// The buttons of the toolbar and the way to the palette.
const TOOLBAR: [&str; 11] = [
    "palette-launcher",
    "btn-shortcuts",
    "btn-inspect",
    "btn-split",
    "btn-terminal",
    "btn-git",
    "btn-agent",
    "btn-compact",
    "btn-zen",
    "btn-sidebar",
    "btn-settings",
];

#[test]
fn every_button_of_the_toolbar_stays_in_a_narrow_window() {
    let mut rt = runtime(host(), Vec::new(), (1280.0, 480.0));
    for set in [
        rule("button", |r| r.height = 60),
        rule("button", |r| r.border_width = 8),
        rule("button", |r| r.pad_x = 64),
        rule("toolbar", |r| (r.pad_x, r.gap) = (64, 64)),
    ] {
        for width in [1280.0, 900.0, 700.0, 640.0, 480.0] {
            let size = (width, 480.0);
            rt.set_viewport(size, 1.0);
            restyle(&mut rt, vec![set.clone()]);
            let all = rt.elements();
            for key in TOOLBAR {
                let e = shown(&all, key).unwrap_or_else(|| panic!("{key} is laid out"));
                let [x, y, w, h] = e.rect;
                assert!(
                    x >= -0.6 && y >= -0.6 && x + w <= width + 0.6 && y + h <= size.1,
                    "{} {set:?} at {width}: {key} {:?}",
                    set.part,
                    e.rect
                );
                assert_eq!(hidden(&all, key, size), None, "{set:?} at {width}");
            }
        }
    }
}

#[test]
fn a_menu_with_large_rows_stays_in_the_window_and_scrolls() {
    let mut host = host();
    host.set_surface_items(
        (0..12)
            .map(|i| SurfaceItem {
                plugin: "acme".into(),
                slot: SurfaceItem::CONTEXT.into(),
                node: UiNode::list_item(format!("item{i}"), format!("Item {i}"), "acme.run"),
                line: None,
            })
            .collect(),
    );
    let pane = host.workspace().active_pane_id().0;
    let size = (640.0, 480.0);
    let mut rt = runtime(host, Vec::new(), size);
    for set in [
        rule("context_menu.row", |r| r.size = 48),
        rule("context_menu.row", |r| r.height = 1200),
        rule("context_menu", |r| {
            (r.pad_y, r.gap, r.border_width) = (64, 64, 8)
        }),
    ] {
        restyle(&mut rt, vec![set.clone()]);
        for y in [90.0, 300.0, 440.0] {
            assert!(shown(&rt.elements(), &format!("pane-body-{pane}")).is_some());
            rt.secondary_down(600.0, y);
            rt.secondary_up(600.0, y);
            settle(&mut rt);
            let all = rt.elements();
            let menu = shown(&all, "surface-context-menu")
                .expect("the menu is open")
                .rect;
            assert!(
                menu[0] >= 0.0
                    && menu[0] + menu[2] <= size.0
                    && menu[1] >= 0.0
                    && menu[1] + menu[3] <= size.1,
                "{set:?} at {y}: {menu:?}"
            );
            assert_eq!(
                unread(&all, "surface-context-acme-item0", size),
                None,
                "{set:?} at {y}"
            );
            // The next press closes it.
            rt.secondary_down(600.0, y);
            rt.secondary_up(600.0, y);
            settle(&mut rt);
        }
    }
}

/// What has to stay on screen in one kind of window.
struct Scene {
    name: &'static str,
    host: fn() -> SimpleHost,
    /// The chosen row or the question, whose first text can be read.
    reads: &'static [&'static str],
    /// What one has to reach with the pointer.
    controls: &'static [&'static str],
    /// Styles of other parts change nothing here.
    parts: &'static [Part],
    /// How much is tried in a window of middling size.
    depth: Depth,
}

const LIST: &[Part] = &[
    Part::Popup,
    Part::PopupRow,
    Part::Palette,
    Part::PaletteRow,
    Part::Input,
    Part::PaletteInput,
    Part::Key,
    Part::Badge,
];

const SCENES: &[Scene] = &[
    Scene {
        name: "palette",
        host: || with(picker(PickerKind::Commands, 39)),
        reads: &["picker-row-39"],
        controls: &[],
        parts: LIST,
        depth: Depth::Closely,
    },
    Scene {
        name: "search",
        host: || with(search(20)),
        reads: &["search-row-20"],
        controls: &[],
        parts: LIST,
        depth: Depth::Parts,
    },
    Scene {
        name: "themes",
        host: || with(themes(11)),
        reads: &["theme-row-11"],
        controls: &["theme-sheet-close"],
        parts: LIST,
        depth: Depth::Parts,
    },
    Scene {
        name: "keymaps",
        host: || with(keymaps(5)),
        reads: &["keymap-row-5"],
        controls: &[],
        parts: LIST,
        depth: Depth::Parts,
    },
    Scene {
        name: "completion",
        host: || with(completion(39)),
        reads: &["completion-row-39"],
        controls: &[],
        parts: &[
            Part::Popup,
            Part::PopupRow,
            Part::Completion,
            Part::CompletionRow,
            Part::Gutter,
            Part::Text,
            Part::Breadcrumb,
            Part::Tabs,
        ],
        depth: Depth::Closely,
    },
    Scene {
        name: "hover",
        host: || {
            with(UiOverlay::Hover(HoverCard {
                title: "push".into(),
                markdown: "Adds an item.\n".repeat(40),
            }))
        },
        reads: &["overlay-hover"],
        controls: &[],
        parts: &[Part::Popup, Part::Hover, Part::Key],
        depth: Depth::Parts,
    },
    Scene {
        name: "keys",
        host: || {
            let mut host = host();
            host.handle_key(KeyInput::char(' '));
            host
        },
        reads: &["whichkey-crumb"],
        controls: &["pending-infobox"],
        parts: &[Part::Popup, Part::WhichKey, Part::WhichKeyRow, Part::Key],
        depth: Depth::Parts,
    },
    Scene {
        name: "prompt",
        host: || {
            with(UiOverlay::Prompt(PromptOverlay {
                title: "Rename".into(),
                label: "Name".into(),
                input: "parser".into(),
                ..PromptOverlay::default()
            }))
        },
        reads: &["prompt-card"],
        controls: &[],
        parts: &[Part::Popup, Part::Prompt, Part::Input, Part::PaletteInput],
        depth: Depth::Parts,
    },
    Scene {
        name: "editor",
        host,
        reads: &["mode-pill"],
        controls: &[
            "palette-launcher",
            "btn-shortcuts",
            "btn-inspect",
            "btn-split",
            "btn-terminal",
            "btn-git",
            "btn-agent",
            "btn-compact",
            "btn-zen",
            "btn-sidebar",
            "btn-settings",
            "keymap-badge",
            "theme-badge",
        ],
        parts: &[
            Part::Toolbar,
            Part::Tabs,
            Part::Tab,
            Part::Breadcrumb,
            Part::Status,
            Part::StatusItem,
            Part::StatusMode,
            Part::Button,
            Part::Input,
            Part::Key,
            Part::Pane,
            Part::Gutter,
        ],
        depth: Depth::Closely,
    },
    Scene {
        name: "git",
        host: || {
            let mut host = host();
            host.set_git_workbench(Some(GitWorkbenchView {
                branch: "feature".into(),
                upstream: Some("origin/feature".into()),
                ahead: 2,
                head_short: "1c75a8f".into(),
                status_items: (0..12)
                    .map(|i| GitStatusItem {
                        path: format!("src/file_{i}.rs"),
                        status: "M".into(),
                        section: GitSectionKind::Unstaged,
                        added: Some(3),
                        removed: Some(1),
                    })
                    .collect(),
                selected_index: 11,
                ..GitWorkbenchView::default()
            }));
            host
        },
        reads: &["git-file-11"],
        controls: &["git-commit", "git-close"],
        parts: &[
            Part::Toolbar,
            Part::Status,
            Part::Panel,
            Part::PanelRow,
            Part::PanelTitle,
            Part::Button,
            Part::Input,
            Part::Badge,
            Part::Key,
        ],
        depth: Depth::Closely,
    },
    Scene {
        name: "settings",
        host: || {
            let mut host = host();
            host.set_settings_view(Some(SettingsView::default()));
            host
        },
        reads: &[],
        controls: &["settings-close"],
        parts: &[
            Part::Toolbar,
            Part::Status,
            Part::Button,
            Part::Input,
            Part::Badge,
            Part::Key,
        ],
        depth: Depth::Closely,
    },
    Scene {
        name: "quit",
        host: || {
            let mut host = host();
            host.set_quit_confirm(Some(QuitConfirm {
                dirty: 1,
                live: Vec::new(),
            }));
            host
        },
        reads: &["quit-card", "quit-cancel", "quit-discard"],
        controls: &["quit-cancel", "quit-discard"],
        parts: &[Part::Popup, Part::Button],
        depth: Depth::Parts,
    },
];

/// A rule that sets each of `props` of `part` that is a number to its largest or least value.
fn extreme(part: Part, state: Option<PartState>, props: &[Prop], large: bool) -> StyleRule {
    let mut rule = StyleRule {
        part: part.id().into(),
        state: state.map_or("", PartState::id).into(),
        ..StyleRule::default()
    };
    for prop in props.iter().filter(|p| part.props().contains(p)) {
        if let Some((least, most)) = prop.range() {
            let value = if large { most } else { least };
            rule.set(*prop, Some(&value.to_string())).expect("in range");
        }
    }
    rule
}

/// How much is tried in a window.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Depth {
    /// All parts at once, as large and as small as they go.
    Together,
    /// And each part as large as it goes.
    Parts,
    /// And each state and each property of a part alone.
    Closely,
}

/// The styles to try in a scene.
fn walk(parts: &[Part], depth: Depth) -> Vec<Vec<StyleRule>> {
    let whole = |large| {
        let all = parts.iter();
        all.map(|p| extreme(*p, None, Prop::ALL, large)).collect()
    };
    let mut out = vec![Vec::new(), whole(true), whole(false)];
    for part in parts.iter().filter(|_| depth >= Depth::Parts) {
        out.push(vec![extreme(*part, None, Prop::ALL, true)]);
        if depth < Depth::Closely {
            continue;
        }
        // Nothing is pointed at.
        let resting = |s: &&PartState| !matches!(s, PartState::Hover | PartState::Pressed);
        for state in part.states().iter().filter(resting) {
            out.push(vec![extreme(*part, Some(*state), Prop::ALL, true)]);
        }
        for prop in part.props() {
            // The others only add room between things, which all of them together show.
            let layout = matches!(
                prop,
                Prop::Height | Prop::Size | Prop::BorderWidth | Prop::PadX | Prop::Width
            );
            if layout && prop.range().is_some() {
                out.push(vec![extreme(*part, None, &[*prop], true)]);
            }
        }
    }
    out
}

/// What `scene` loses in a window of `size`.
fn losses(scene: &Scene, size: Size, depth: Depth) -> Vec<String> {
    let mut lost = Vec::new();
    let mut rt = runtime((scene.host)(), Vec::new(), size);
    for rules in walk(scene.parts, depth) {
        let what: Vec<String> = rules.iter().map(short).collect();
        restyle(&mut rt, rules);
        let all = rt.elements();
        let unread = scene.reads.iter().filter_map(|key| unread(&all, key, size));
        let hidden = scene.controls.iter().filter_map(|k| hidden(&all, k, size));
        for why in unread.chain(hidden) {
            lost.push(format!("{} {size:?} with {what:?}: {why}", scene.name));
        }
    }
    lost
}

fn walk_scene(name: &str) {
    let scene = SCENES.iter().find(|s| s.name == name).expect("a scene");
    let windows = [
        ((1440.0, 900.0), Depth::Together),
        ((640.0, 480.0), scene.depth),
        ((320.0, 240.0), Depth::Parts),
    ];
    let lost: Vec<String> = std::thread::scope(|scope| {
        let walks = windows.map(|(size, depth)| scope.spawn(move || losses(scene, size, depth)));
        walks
            .into_iter()
            .flat_map(|walk| walk.join().expect("a walk ends"))
            .collect()
    });
    assert!(
        lost.is_empty(),
        "{} of them, such as\n{}",
        lost.len(),
        lost.join("\n")
    );
}

/// The part, the state and what the rule sets.
fn short(rule: &StyleRule) -> String {
    let set = |p: &Prop| Some(format!("{}={}", p.id(), rule.get(*p)?));
    let sets: Vec<String> = Prop::ALL.iter().filter_map(set).collect();
    format!("{}:{} {}", rule.part, rule.state, sets.join(" "))
}

macro_rules! walks {
    ($($test:ident: $scene:literal,)+) => {
        $(#[test] fn $test() { walk_scene($scene); })+

        #[test]
        fn every_scene_is_walked() {
            let names: Vec<_> = SCENES.iter().map(|s| s.name).collect();
            assert_eq!(names, [$($scene),+]);
        }
    };
}

walks! {
    the_palette_survives_every_size: "palette",
    the_search_survives_every_size: "search",
    the_theme_picker_survives_every_size: "themes",
    the_keymap_picker_survives_every_size: "keymaps",
    the_completion_survives_every_size: "completion",
    the_hover_card_survives_every_size: "hover",
    the_next_keys_survive_every_size: "keys",
    a_prompt_survives_every_size: "prompt",
    the_editor_survives_every_size: "editor",
    the_git_workbench_survives_every_size: "git",
    the_settings_survive_every_size: "settings",
    the_quit_question_survives_every_size: "quit",
}
