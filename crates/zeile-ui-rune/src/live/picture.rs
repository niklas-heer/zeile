//! A picture of one module, drawn without a window by the code that draws it in one.
//!
//! This runs in the program that asked for the picture, never in the editor. It gets the
//! module's own view and nothing else, so the person's text, other panels and prompts
//! cannot be in it.

use std::collections::BTreeSet;
use std::sync::Arc;

use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::tok::TextStyle;
use rune::{App, AppSpec, Cx, El, ElementInfo, Env, Runtime, ScrollSpec, col, el, row, text};
use serde::{Deserialize, Serialize};
use zeile_core::Workspace;
use zeile_protocol::live::{LivePicture, LivePlace};
use zeile_protocol::{EditorLayout, PanelLayout, SidebarSide, StyleSheet, UiDocument};

use super::{LiveChangeView, LiveUi};
use crate::host::{SidebarPanel, StyleLayer, StyleOwner, SurfaceItem, ViewPrefs};
use crate::metrics::{Bars, FOLD_W};
use crate::simple::SimpleHost;
use crate::state::UiState;
use crate::theme::{Theme, ThemePalette};
use crate::{dock, panel, surface};

/// Width a picture aims for in pixels, and the most it gets.
const WIDTH: f32 = 800.0;
const MAX_WIDTH: f32 = 1280.0;
/// Most pixels a picture is high.
const MAX_HEIGHT: f32 = 1200.0;
/// Pixels per point. Small text is hard to read below the first; more than the second
/// costs an agent tokens and shows nothing new.
const SCALES: [f32; 2] = [0.75, 2.0];
/// A long panel is cut rather than drawn smaller than this.
const LONG_SCALE: f32 = 1.25;
/// Room around a floating panel, for its shadow. A slot moves it by less than this.
const FLOAT_ROOM: f32 = 80.0;
/// Narrowest strip that shows items in bars without cutting them.
const STRIP_W: f32 = 400.0;
/// The same for items that fill a whole bar.
const BAR_W: f32 = 640.0;
/// Height of the first layout, which finds out how much is needed.
const FIRST_HEIGHT: f32 = 2000.0;
const MARGIN: f32 = 12.0;
/// Source lines drawn for gutter and inline items.
const MAX_LINES: usize = 4;

/// How the window looks, as [`LivePicture::look`] carries it.
/// Fields may be missing, so that the window and `zeile live` can be of different versions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PictureLook {
    pub palette: ThemePalette,
    pub prefs: ViewPrefs,
    /// The style sheets that count in the window, weakest first.
    pub styles: Vec<StyleSheet>,
    /// The size of the window, which limits the sizes a style may set.
    pub window: Option<[f32; 2]>,
}

/// A drawn module.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Pixels per point.
    pub scale: f32,
    /// Points of the panel's height the person sees without scrolling, when it is longer.
    pub fold: Option<f32>,
    /// The panel is longer than the picture.
    pub goes_on: bool,
}

/// Draws pictures. Starting one takes a moment and memory, so keep it for the next.
pub struct Painter {
    gpu: Gpu,
    renderer: Renderer,
}

impl Painter {
    /// # Errors
    /// With the reason when this computer has no usable graphics adapter.
    pub fn new() -> Result<Self, String> {
        let gpu = Gpu::try_new(Gpu::instance(), None)?;
        let renderer = Renderer::try_new(&gpu.device, OFFSCREEN_FORMAT)?;
        Ok(Self { gpu, renderer })
    }

    /// Draws the panel and the surface items of `plugin` the way the window shows them.
    ///
    /// # Errors
    /// When there is nothing to draw, or with the reason drawing failed.
    pub fn paint(
        &mut self,
        plugin: &str,
        place: &LivePlace,
        picture: &LivePicture,
        look: &PictureLook,
    ) -> Result<Picture, String> {
        let scene = Scene::new(plugin, place, picture)?;
        let mut rt = scene.runtime(picture, look);
        let mut window = scene.window(scene.size[1]);
        let mut fold = None;
        settle(&mut rt);
        if let Some(needed) = scene.needed(&rt.elements()) {
            if needed > scene.size[1] + 1.0 {
                fold = Some(scene.size[1]);
            }
            window = scene.window(if scene.grows() { needed } else { scene.size[1] });
        }
        // What stands around the panel: the strip and the names.
        let elements = rt.elements();
        let around = match find(&elements, "picture-body") {
            Some(body) => FIRST_HEIGHT - body.rect[3],
            None => find(&elements, "picture-strip").map_or(0.0, |e| e.rect[3]),
        };
        window.1 += around;
        let scale = (WIDTH / window.0)
            .clamp(SCALES[0], SCALES[1])
            .min(MAX_WIDTH / window.0)
            .min((MAX_HEIGHT / window.1).max(LONG_SCALE));
        window.1 = window.1.min(MAX_HEIGHT / scale);
        rt.set_viewport(window, scale);
        settle(&mut rt);
        let goes_on = scene.needed(&rt.elements()).is_some_and(|needed| {
            let seen = if scene.grows() {
                window.1 - around
            } else {
                scene.size[1]
            };
            needed > seen + 1.0
        });

        let pixels = |points: f32| (points * scale).round().max(1.0) as u32;
        let (width, height) = (pixels(window.0), pixels(window.1));
        let target = Offscreen::new(&self.gpu.device, width, height);
        self.renderer.render_runtime_to_offscreen(
            &self.gpu.device,
            &self.gpu.queue,
            &target,
            &mut rt,
        );
        let png = encode(width, height, &target.read(&self.gpu.device))
            .map_err(|e| format!("the picture could not be packed: {e}"))?;
        Ok(Picture {
            png,
            width,
            height,
            scale,
            fold,
            goes_on,
        })
    }
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let (pixels, _) = rgba.as_chunks::<4>();
    let opaque: Vec<u8> = pixels.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&opaque)?;
    Ok(out)
}

/// What the view below draws, worked out once.
struct Scene {
    plugin: String,
    side: Option<SidebarSide>,
    document: Option<UiDocument>,
    /// Of the panel in points.
    size: [f32; 2],
    items: Vec<SurfaceItem>,
    /// The slot whose bar the items fill.
    replaced: Option<&'static str>,
}

impl Scene {
    fn new(plugin: &str, place: &LivePlace, picture: &LivePicture) -> Result<Self, String> {
        let items: Vec<_> = picture
            .surfaces
            .iter()
            .filter(|s| s.slot != SurfaceItem::CONTEXT)
            .map(|s| SurfaceItem {
                plugin: plugin.to_owned(),
                slot: s.slot.clone(),
                node: s.node.clone(),
                line: usize::try_from(s.line).ok(),
            })
            .collect();
        if picture.panel.is_none() && items.is_empty() {
            return Err("it shows nothing outside of menus".into());
        }
        let side = match place {
            LivePlace::Left => Some(SidebarSide::Left),
            LivePlace::Right => Some(SidebarSide::Right),
            LivePlace::Top => Some(SidebarSide::Top),
            LivePlace::Bottom => Some(SidebarSide::Bottom),
            LivePlace::Floating => Some(SidebarSide::Floating),
            LivePlace::Surfaces | LivePlace::Replace(_) => None,
        };
        let replaced = match place {
            LivePlace::Replace(id) => match id.as_str() {
                "status_line" => Some(SurfaceItem::STATUS),
                "toolbar" => Some(SurfaceItem::TOOLBAR),
                "tabs" => Some(SurfaceItem::TAB),
                "breadcrumb" => Some(SurfaceItem::BREADCRUMB),
                _ => None,
            },
            _ => None,
        };
        let within = |v: f32, low: f32, high: f32| {
            if v.is_finite() {
                v.clamp(low, high)
            } else {
                low
            }
        };
        let [w, h] = picture.size;
        Ok(Self {
            plugin: plugin.to_owned(),
            side,
            document: picture.panel.clone(),
            size: [within(w, 84.0, 2400.0), within(h, 50.0, 1600.0)],
            items,
            replaced,
        })
    }

    /// The panel takes the height it needs. Others have the height they have.
    fn grows(&self) -> bool {
        match self.side {
            Some(side) => side.is_vertical() && !side.is_floating(),
            None => !self.canvas(),
        }
    }

    fn canvas(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|d| d.panel_layout() == PanelLayout::Canvas)
    }

    /// The window for a panel of height `h`, without the strip.
    fn window(&self, h: f32) -> (f32, f32) {
        let strip = match (self.items.is_empty(), self.replaced) {
            (true, _) => 0.0,
            (false, None) => STRIP_W,
            (false, Some(_)) => BAR_W,
        };
        if self.document.is_none() {
            return (strip, 0.0);
        }
        let room = if self.side.is_some_and(SidebarSide::is_floating) {
            FLOAT_ROOM
        } else {
            0.0
        };
        let margin = if self.items.is_empty() {
            0.0
        } else {
            2.0 * MARGIN
        };
        ((self.size[0] + room + margin).max(strip), h + room)
    }

    /// The panel height at which nothing has to scroll.
    fn needed(&self, elements: &[ElementInfo]) -> Option<f32> {
        self.document.as_ref()?;
        let scroll = elements.iter().position(|e| e.scroll_axes[1])?;
        let bottom = elements
            .iter()
            .filter(|e| e.parent == Some(scroll) && !e.exiting)
            .map(|e| e.rect[1] + e.rect[3])
            .fold(0.0, f32::max);
        let view = &elements[scroll];
        let [top, padding] = [view.rect[1], view.inset[3]];
        let frame = find(elements, "dock-0-sidebar").or_else(|| find(elements, "picture-body"))?;
        Some(
            (bottom + padding - frame.rect[1])
                .max(top - frame.rect[1])
                .ceil(),
        )
    }

    fn runtime(&self, picture: &LivePicture, look: &PictureLook) -> Runtime<UiState> {
        let mut host = SimpleHost::new(Workspace::new());
        host.set_theme(look.palette, "");
        host.set_view_prefs(look.prefs.clone());
        let layers = look.styles.iter().map(|sheet| StyleLayer {
            owner: StyleOwner::Config,
            sheet: Arc::new(sheet.clone()),
        });
        host.set_style(layers.collect());
        host.set_surface_items(self.items.clone());
        // The line above the panel says who made it.
        host.set_live(Some(LiveUi {
            changes: vec![LiveChangeView {
                module: self.plugin.clone(),
                client: picture.author.clone(),
                ..LiveChangeView::default()
            }],
            ..LiveUi::default()
        }));
        let panel = self.document.iter().map(|document| SidebarPanel {
            plugin: self.plugin.clone(),
            title: picture.title.clone(),
            document: document.clone(),
        });
        if let Some(side) = self.side {
            host.set_docks(panel.collect());
            let mut layout = EditorLayout {
                sidebar_width: self.size[0].round() as u32,
                sidebar_height: self.size[1].round() as u32,
                ..EditorLayout::default()
            };
            layout.panels.insert(self.plugin.clone(), side);
            host.set_layout(layout);
        } else {
            host.set_sidebar(panel.collect());
        }
        let mut state = UiState::new(Box::new(host));
        if let Some([w, h]) = look.window {
            state.window.set((w, h));
        }
        state.live.picture = self.replaced;
        state.live.picture_width = self.size[0];
        dock::sync_docks(&mut state);
        let spec = AppSpec {
            poll: Some(crate::poll),
            ..AppSpec::new("Zeile", (1.0, 1.0), crate::fallback_init, view)
        };
        let window = self.window(self.size[1]);
        App::new(spec).init(move || state).headless_runtime(
            (window.0, FIRST_HEIGHT),
            Env::new(look.palette.dark, SCALES[1]),
        )
    }
}

/// Runs frames until layout and entrances are over.
fn settle(rt: &mut Runtime<UiState>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.settle_all();
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
}

fn find<'a>(elements: &'a [ElementInfo], key: &str) -> Option<&'a ElementInfo> {
    elements.iter().find(|e| e.key.as_deref() == Some(key))
}

fn view(s: &UiState, cx: &mut Cx<UiState>) -> El {
    s.panel_inputs.begin_frame();
    s.refresh_metrics();
    let t = s.theme();
    let strip = strip(s, &t);
    let named = strip.is_some();
    let panel = panel_part(s, &t, cx).map(|panel| {
        let panel = panel.key("picture-body").grow(1.0).min_h(0.0);
        if named {
            // Beside a wider strip the panel keeps its own width.
            let panel = panel.w(s.live.picture_width);
            let name = name(&t, "Panel").mb(4.0);
            let part = col().w_full().grow(1.0).min_h(0.0);
            part.px(MARGIN).pb(MARGIN).child(name).child(panel)
        } else {
            panel.w_full()
        }
    });
    let root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .children(strip)
        .children(panel);
    s.panel_inputs.end_frame();
    root
}

fn panel_part(s: &UiState, t: &Theme, cx: &Cx<UiState>) -> Option<El> {
    let layout = s.host.chrome().layout;
    if !layout.panels.is_empty() {
        let (w, h) = cx.window_size();
        let [w, h] = cx.layout_size("body").unwrap_or([w, h]);
        let docks = dock::plan(s, &layout, [w, h], false);
        let body = dock::body(s, t, &docks, el(), &|| (None, el()));
        return Some(col().child(body));
    }
    let p = s.host.sidebar().first()?;
    let frame = col();
    if p.document.panel_layout() == PanelLayout::Canvas {
        let canvas = panel::render_canvas_with_inputs(t, &p.plugin, &p.document, &s.panel_inputs);
        return Some(
            frame
                .children(super::byline(s, t, &p.plugin).map(|line| line.px(18.0).mt(8.0)))
                .child(canvas),
        );
    }
    let document = panel::render_document_with_inputs(t, &p.plugin, &p.document, &s.panel_inputs);
    Some(
        frame.fill(t.chrome).child(
            col()
                .key("picture-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(14.0)
                .scroll(ScrollSpec::default())
                .child(super::attributed(s, t, &p.plugin, document)),
        ),
    )
}

/// The items in bars and lines, each group under the name of its place.
fn strip(s: &UiState, t: &Theme) -> Option<El> {
    let items = s.host.surface_items();
    let first = items.first()?;
    let bar = |slot: &str, name: &str, size: f32, h: f32, bar_h: f32| {
        let chips = if s.live.picture == Some(slot) {
            surface::replacement_items(s, t, slot, &first.plugin, size, h)
        } else {
            surface::slot_group(s, t, slot, size, h)
        }?;
        let bar = row().w_full().h(bar_h).px(10.0).center_y();
        Some(part(t, name, bar.child(chips)))
    };
    let lines: BTreeSet<usize> = items.iter().filter_map(|i| i.line).collect();
    let code_h = s.metrics().line_h;
    let lines = lines.into_iter().take(MAX_LINES).map(|line| {
        let mark = surface::gutter_item(s, line).map_or_else(
            || el().size(FOLD_W, code_h),
            |i| surface::gutter_mark(t, i, FOLD_W, code_h),
        );
        row()
            .w_full()
            .h(code_h)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .child(mark)
            .child(
                el().size(130.0, 6.0)
                    .radius(3.0)
                    .fill(t.hairline_strong)
                    .shrink_by(0.0),
            )
            .children(surface::inline_chips(s, t, line))
    });
    let mut code = col().w_full().py(4.0);
    let mut any = false;
    for line in lines {
        code = code.child(line);
        any = true;
    }
    Some(
        col()
            .key("picture-strip")
            .w_full()
            .padding(MARGIN)
            .gap(10.0)
            .shrink_by(0.0)
            .children(bar(
                SurfaceItem::STATUS,
                "Status line",
                11.0,
                18.0,
                Bars::of(t, false).status,
            ))
            .children(bar(
                SurfaceItem::TOOLBAR,
                "Toolbar",
                12.0,
                26.0,
                Bars::of(t, false).strip,
            ))
            .children(bar(SurfaceItem::TAB, "Tabs", 11.0, 20.0, 30.0))
            .children(bar(SurfaceItem::BREADCRUMB, "Breadcrumb", 11.0, 18.0, 24.0))
            .children(any.then(|| part(t, "Beside your code", code))),
    )
}

fn part(t: &Theme, name: &str, inner: El) -> El {
    col()
        .w_full()
        .gap(4.0)
        .child(self::name(t, name))
        .child(inner.fill(t.chrome).border(1.0, t.hairline).radius(6.0))
}

fn name(t: &Theme, name: &str) -> El {
    text(name.to_owned())
        .font(TextStyle::new(10.5, 500.0))
        .color(t.dim)
        .shrink_by(0.0)
}
