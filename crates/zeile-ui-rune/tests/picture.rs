//! Pictures of a live module, drawn without a window. Needs a graphics adapter, also a
//! software one. `ZEILE_PICTURES=<folder>` keeps the pictures to look at.

use zeile_protocol::live::{LivePicture, LivePlace};
use zeile_protocol::{Action, Face, NodeKind, StyleRule, StyleSheet, Surface, UiDocument, UiNode};
use zeile_ui_rune::{Painter, Picture, PictureLook, ThemePalette};

const PLUGIN: &str = "live_timer";

fn painter() -> Option<Painter> {
    match Painter::new() {
        Ok(painter) => Some(painter),
        Err(e) => {
            eprintln!("no picture tests here: {e}");
            None
        }
    }
}

fn keep(name: &str, picture: &Picture) {
    if let Some(folder) = std::env::var_os("ZEILE_PICTURES") {
        let path = std::path::Path::new(&folder).join(format!("{name}.png"));
        std::fs::write(path, &picture.png).expect("the folder exists");
    }
}

fn light() -> PictureLook {
    PictureLook {
        palette: ThemePalette::light(),
        ..PictureLook::default()
    }
}

/// A panel with `rows` list rows under a heading, a button and a small drawing.
fn panel(rows: usize) -> UiDocument {
    let press = || Action::new("start");
    let mut nodes = vec![
        UiNode {
            text: "Focus timer".into(),
            detail: "25 minutes, then a break".into(),
            ..UiNode::new("title", NodeKind::Header)
        },
        UiNode {
            text: "24:59".into(),
            detail: "left".into(),
            ..UiNode::new("left", NodeKind::Metric)
        },
        UiNode {
            text: "Start".into(),
            ..UiNode::new("start", NodeKind::Button)
        }
        .with_action(press()),
        UiNode::draw_circle("ring", 100, 50, 40, Face::Heading),
        UiNode::drawing("chart", 200, 100, "Time left", vec![3]),
    ];
    let mut roots = vec![0, 1, 2, 4];
    for i in 0..rows {
        roots.push(nodes.len());
        nodes.push(UiNode::list_item(
            format!("row-{i}"),
            format!("Session {i}"),
            "25 min",
        ));
    }
    UiDocument {
        nodes,
        roots,
        ..UiDocument::default()
    }
}

fn picture(panel: Option<UiDocument>, size: [f32; 2]) -> LivePicture {
    LivePicture {
        title: "Focus timer".into(),
        author: "Claude Code".into(),
        panel,
        size,
        on_screen: true,
        ..LivePicture::default()
    }
}

fn item(slot: &str, line: i64, text: &str, icon: &str) -> Surface {
    Surface {
        slot: slot.into(),
        line,
        node: UiNode::stat_line(format!("{slot}{line}"), text).with_icon(icon),
    }
}

#[test]
fn a_panel_is_drawn_at_the_size_it_has() {
    let Some(mut painter) = painter() else { return };
    for (name, place, size) in [
        ("right", LivePlace::Right, [316.0, 700.0]),
        ("narrow", LivePlace::Right, [90.0, 700.0]),
        ("top", LivePlace::Top, [1440.0, 260.0]),
        ("floating", LivePlace::Floating, [340.0, 300.0]),
        (
            "replace",
            LivePlace::Replace("file_tree".into()),
            [316.0, 700.0],
        ),
    ] {
        let view = picture(Some(panel(3)), size);
        let drawn = painter
            .paint(PLUGIN, &place, &view, &PictureLook::default())
            .unwrap();
        keep(name, &drawn);
        let drawn_light = painter.paint(PLUGIN, &place, &view, &light()).unwrap();
        keep(&format!("{name}-light"), &drawn_light);
        assert!(drawn.png.starts_with(b"\x89PNG"), "{name}");
        assert!(
            drawn.width <= 1280 && drawn.height <= 1200,
            "{name}: {drawn:?}"
        );
        assert_ne!(drawn.png, drawn_light.png, "{name} follows the theme");
    }
}

#[test]
fn a_picture_follows_the_styles_of_the_window() {
    let Some(mut painter) = painter() else { return };
    let mut paint = |place, sheets: &[&str]| {
        let sheet = |bg: &&str| StyleSheet {
            tokens: [("clay".to_owned(), (*bg).to_owned())].into(),
            rules: vec![StyleRule {
                part: "panel".into(),
                bg: "$clay".into(),
                ..StyleRule::default()
            }],
        };
        let look = PictureLook {
            styles: sheets.iter().map(sheet).collect(),
            ..light()
        };
        let view = picture(Some(panel(3)), [316.0, 700.0]);
        painter.paint(PLUGIN, &place, &view, &look).unwrap()
    };
    for place in [LivePlace::Right, LivePlace::Replace("file_tree".into())] {
        let plain = paint(place.clone(), &[]);
        let peach = paint(place.clone(), &["#ffe8d2"]);
        keep("styled", &peach);
        assert_ne!(plain.png, peach.png, "{place:?}");
        // The later sheet wins.
        assert_eq!(paint(place, &["#112233", "#ffe8d2"]).png, peach.png);
    }
}

/// A style may ask for more than the window has, and gets as much as there.
#[test]
fn a_picture_keeps_to_the_limits_of_the_window() {
    let Some(mut painter) = painter() else { return };
    let mut paint = |height, window| {
        let look = PictureLook {
            styles: vec![StyleSheet {
                rules: vec![StyleRule {
                    part: "button".into(),
                    height,
                    ..StyleRule::default()
                }],
                ..StyleSheet::default()
            }],
            window,
            ..PictureLook::default()
        };
        let view = picture(Some(panel(3)), [316.0, 700.0]);
        painter
            .paint(PLUGIN, &LivePlace::Right, &view, &look)
            .unwrap()
    };
    let low = paint(300, Some([1280.0, 400.0]));
    assert_ne!(low.png, paint(300, Some([1280.0, 1400.0])).png);
    assert_eq!(low.png, paint(400, Some([1280.0, 400.0])).png);
}

#[test]
fn a_page_and_odd_sizes_are_drawn_too() {
    let Some(mut painter) = painter() else { return };
    let place = LivePlace::Replace("start".into());
    let mut page = panel(3);
    page.layout = "canvas".into();
    for (name, size) in [
        ("page", [1100.0, 700.0]),
        ("huge", [1e9, f32::INFINITY]),
        ("nothing", [0.0, f32::NAN]),
    ] {
        let view = picture(Some(page.clone()), size);
        let drawn = painter
            .paint(PLUGIN, &place, &view, &PictureLook::default())
            .unwrap();
        keep(name, &drawn);
        assert!((1..=1280).contains(&drawn.width), "{name}");
        assert!((1..=1200).contains(&drawn.height), "{name}");
    }
}

#[test]
fn items_in_bars_and_lines_are_drawn_in_a_strip() {
    let Some(mut painter) = painter() else { return };
    let look = PictureLook::default();
    let mut view = picture(None, [0.0, 0.0]);
    view.surfaces = vec![
        item("status", -1, "24:59 left", "timer"),
        item("toolbar", -1, "Start", "clock"),
        item("gutter", 4, "x", "timer"),
        item("inline", 4, "slow, 12 ms", ""),
        item("context", -1, "Start the timer", ""),
    ];
    let drawn = painter
        .paint(PLUGIN, &LivePlace::Surfaces, &view, &look)
        .unwrap();
    keep("items", &drawn);
    view.panel = Some(panel(1));
    view.size = [316.0, 600.0];
    let both = painter
        .paint(PLUGIN, &LivePlace::Right, &view, &look)
        .unwrap();
    keep("items-and-panel", &both);
    assert!(both.height > drawn.height);
    view.panel = None;
    let place = LivePlace::Replace("status_line".into());
    keep(
        "bar",
        &painter.paint(PLUGIN, &place, &view, &light()).unwrap(),
    );

    view.surfaces.retain(|s| s.slot == "context");
    let nothing = painter.paint(PLUGIN, &LivePlace::Surfaces, &view, &look);
    assert_eq!(nothing.unwrap_err(), "it shows nothing outside of menus");
}

#[test]
fn a_long_panel_says_where_the_person_has_to_scroll() {
    let Some(mut painter) = painter() else { return };
    let look = PictureLook::default();
    let mut paint = |rows, height| {
        let view = picture(Some(panel(rows)), [316.0, height]);
        painter
            .paint(PLUGIN, &LivePlace::Right, &view, &look)
            .unwrap()
    };
    let short = paint(1, 700.0);
    assert_eq!((short.fold, short.goes_on), (None, false));
    let long = paint(12, 400.0);
    keep("long", &long);
    assert_eq!((long.fold, long.goes_on), (Some(400.0), false));
    let endless = paint(200, 400.0);
    keep("endless", &endless);
    assert_eq!((endless.fold, endless.goes_on), (Some(400.0), true));
    assert!(endless.height <= 1200);
}
