//! The Rune app state: the boxed host plus per-pane row caches.
//!
//! Rune builds virtual rows lazily through `Fn(&UiState, usize)` callbacks, so a row can't
//! borrow a [`Projection`] across frames. Instead each pane keeps the row specs it built for
//! the current host version; a cache miss projects a window of rows around the request so a
//! viewport costs one projection, not one per row.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use zeile_core::{BufferKind, Mode, PaneId};
use zeile_display::{BufferDecorations, Projection, ProjectionOptions, RowSpec};

use crate::host::EditorHost;
use crate::metrics::{CHAR_W, LINE_H, MD_LINE_H};
use crate::theme::{Theme, ThemePalette};

/// Rows projected around a cache miss.
const WINDOW_BEFORE: usize = 24;
const WINDOW_AFTER: usize = 72;

/// What the view needs to know about a pane before building rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneMeta {
    pub row_count: usize,
    pub fixed_height: bool,
    pub active_row: Option<usize>,
}

#[derive(Debug, Default)]
struct PaneCache {
    version: u64,
    meta: Option<PaneMeta>,
    estimates: Rc<Vec<f32>>,
    rows: HashMap<usize, RowSpec>,
}

/// The state Rune owns: the editor host and render caches.
pub struct UiState {
    pub(crate) host: Box<dyn EditorHost>,
    pub(crate) scenes: Vec<&'static str>,
    cache: RefCell<HashMap<PaneId, PaneCache>>,
    empty: BufferDecorations,
    /// Last pointer x inside an editor row, in row-local points.
    pub(crate) pointer_x: Cell<f32>,
    /// The caret row last scrolled into view, per pane, with the version that moved it.
    pub(crate) followed: Cell<Option<(PaneId, usize)>>,
    theme: Cell<Option<(ThemePalette, Theme)>>,
    /// Source lines of the rows built since the last poll, per pane.
    visible: RefCell<HashMap<PaneId, (usize, usize)>>,
}

impl UiState {
    /// Wraps a host.
    #[must_use]
    pub fn new(host: Box<dyn EditorHost>) -> Self {
        Self {
            host,
            scenes: Vec::new(),
            cache: RefCell::new(HashMap::new()),
            empty: BufferDecorations::default(),
            pointer_x: Cell::new(-1.0),
            followed: Cell::new(None),
            theme: Cell::new(None),
            visible: RefCell::new(HashMap::new()),
        }
    }

    /// Resolved colors for the host's current palette.
    pub(crate) fn theme(&self) -> Theme {
        let palette = self.host.theme();
        match self.theme.get() {
            Some((p, t)) if p == palette => t,
            _ => {
                let t = Theme::from_palette(&palette);
                self.theme.set(Some((palette, t)));
                t
            }
        }
    }

    /// The editor host.
    #[must_use]
    pub fn host(&self) -> &dyn EditorHost {
        self.host.as_ref()
    }

    /// The editor host, mutably.
    pub fn host_mut(&mut self) -> &mut dyn EditorHost {
        self.host.as_mut()
    }

    /// The host as its concrete type (for tests and embedders).
    #[must_use]
    pub fn host_as<T: EditorHost>(&self) -> Option<&T> {
        let any: &dyn Any = self.host.as_ref();
        any.downcast_ref::<T>()
    }

    /// The host as its concrete type, mutably.
    pub fn host_as_mut<T: EditorHost>(&mut self) -> Option<&mut T> {
        let any: &mut dyn Any = self.host.as_mut();
        any.downcast_mut::<T>()
    }

    /// Records that the row showing `source_line` of `pane` was built (it is on screen).
    pub(crate) fn note_visible(&self, pane: PaneId, source_line: usize) {
        let mut visible = self.visible.borrow_mut();
        let entry = visible.entry(pane).or_insert((source_line, source_line));
        entry.0 = entry.0.min(source_line);
        entry.1 = entry.1.max(source_line);
    }

    /// Source line ranges built since the last call.
    pub(crate) fn take_visible(&self) -> Vec<(PaneId, std::ops::Range<usize>)> {
        self.visible
            .borrow_mut()
            .drain()
            .map(|(pane, (a, b))| (pane, a..b + 1))
            .collect()
    }

    /// Builds a projection of `pane` and runs `f` on it.
    pub(crate) fn with_projection<R>(
        &self,
        pane_id: PaneId,
        f: impl FnOnce(&Projection<'_>) -> R,
    ) -> Option<R> {
        let ws = self.host.workspace();
        let pane = ws.pane(pane_id)?;
        let buffer = ws.buffer(pane.buffer_id)?;
        if matches!(buffer, BufferKind::Panel(_)) {
            return None;
        }
        let decorations = self.host.decorations(pane.buffer_id).unwrap_or(&self.empty);
        let active = pane_id == ws.active_pane_id();
        let ime = if active { ws.ime_preedit() } else { None };
        let options = ProjectionOptions {
            insert_mode: active && ws.mode() == Mode::Insert,
            char_width_px: CHAR_W,
            markdown: None,
        };
        let projection = Projection::with_options(
            buffer,
            pane.projection,
            &pane.selections,
            &pane.folds,
            decorations,
            ime,
            options,
        );
        Some(f(&projection))
    }

    fn refresh(&self, pane: PaneId) {
        let version = self.host.version();
        let mut cache = self.cache.borrow_mut();
        let entry = cache.entry(pane).or_default();
        if entry.meta.is_some() && entry.version == version {
            return;
        }
        entry.version = version;
        entry.rows.clear();
        let computed = self.with_projection(pane, |p| {
            let ws = self.host.workspace();
            let active_row = ws.pane(pane).and_then(|pn| {
                let text = ws.buffer(pn.buffer_id)?.text()?;
                Some(p.row_for_byte(pn.selections.primary().cursor(text)))
            });
            let meta = PaneMeta {
                row_count: p.row_count(),
                fixed_height: p.is_fixed_height(),
                active_row,
            };
            let estimates = if meta.fixed_height {
                Vec::new()
            } else {
                (0..p.row_count())
                    .map(|r| p.estimated_row_height(r, MD_LINE_H))
                    .collect()
            };
            (meta, estimates)
        });
        let (meta, estimates) = computed.unwrap_or((
            PaneMeta {
                row_count: 0,
                fixed_height: true,
                active_row: None,
            },
            Vec::new(),
        ));
        entry.meta = Some(meta);
        entry.estimates = Rc::new(estimates);
    }

    /// Row count, height mode, and caret row of a pane at the host's current version.
    pub(crate) fn pane_meta(&self, pane: PaneId) -> PaneMeta {
        self.refresh(pane);
        self.cache
            .borrow()
            .get(&pane)
            .and_then(|c| c.meta)
            .unwrap_or(PaneMeta {
                row_count: 0,
                fixed_height: true,
                active_row: None,
            })
    }

    /// The estimated height of a rich Markdown row.
    pub(crate) fn row_estimate(&self, pane: PaneId, row: usize) -> f32 {
        self.refresh(pane);
        self.cache
            .borrow()
            .get(&pane)
            .and_then(|c| c.estimates.get(row).copied())
            .unwrap_or(LINE_H)
    }

    /// The spec of one row, projecting a window of rows on a miss.
    pub(crate) fn row_spec(&self, pane: PaneId, row: usize) -> Option<RowSpec> {
        self.refresh(pane);
        if let Some(spec) = self
            .cache
            .borrow()
            .get(&pane)
            .and_then(|c| c.rows.get(&row))
        {
            return Some(spec.clone());
        }
        let count = self.pane_meta(pane).row_count;
        if row >= count {
            return None;
        }
        let start = row.saturating_sub(WINDOW_BEFORE);
        let end = (row + WINDOW_AFTER).min(count);
        let built: Vec<RowSpec> = self.with_projection(pane, |p| p.rows(start..end).collect())?;
        let mut cache = self.cache.borrow_mut();
        let entry = cache.entry(pane).or_default();
        let mut found = None;
        for spec in built {
            if spec.row_idx == row {
                found = Some(spec.clone());
            }
            entry.rows.insert(spec.row_idx, spec);
        }
        found
    }

    /// Drops caches of panes that no longer exist.
    pub(crate) fn prune(&self) {
        let ws = self.host.workspace();
        self.cache
            .borrow_mut()
            .retain(|pane, _| ws.pane(*pane).is_some());
    }
}
