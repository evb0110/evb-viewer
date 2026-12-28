//! The scan cleanup workspace (A22, `scan-cleanup`), after Electron's `ScanCleanupWorkspace.vue`: the
//! document's choices beside its pages, the selected page's original with its content boxes, and the
//! cleaned page as the engine previews it. The review it edits belongs to the shared document
//! (`scan::review`), so closing the workspace keeps the choices and a finished detection.
//!
//! Keyboard focus walks the visible controls directly via Tab, Space and Enter; Control or Command
//! with Z and Shift+Z undo and redo the review's edits, PageUp and PageDown step pages, and Escape
//! goes back to the reader. A content box can also be dragged by an edge, a corner or its inside.
//! Content boxes, the spread cutter, zones and the placement on the page are Tab stops too
//! (`handles`): arrows move the focused one, and Escape goes back to the workspace.
//!
//! A preview shows the choices it was rendered with; while a newer one renders the older stays,
//! marked as updating, and a preview of other choices, bytes or detection never replaces a newer one.
use super::Viewer;
use crate::{
    ocr::session::fill,
    scan::{
        job::Summary,
        settings::{
            Alignment, Half, LayoutMode, Options, OutputMode, PageLayout, PageOverride,
            PictureZoneLayer, ReadingOrder, Rect,
        },
    },
    shell::{settings::Settings, theme::Theme},
    ui::{self, Kept},
};
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, KeyDownEvent, KeyUpEvent, Pixels, Point,
    RenderImage, Role, SharedString, Window, div, prelude::*, px,
};
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc};

mod controls;
mod foot;
#[cfg(test)]
mod foot_tests;
mod handles;
mod overlays;
mod preview;
mod rail;

#[cfg(test)]
mod deactivation_tests;
#[cfg(test)]
mod shared_copy_tests;

use controls::NARROW_SETTINGS_HEIGHT;
use overlays::nudge_alignment;
use preview::{NARROW_PREVIEW_HEIGHT, PREVIEW_ZOOM_FIT, step_preview_zoom};
use rail::{PAGE_LIST_DEFAULT, PAGE_LIST_MAX, PAGE_LIST_MIN, ScanRail};

/// Selected 1-based page set with a monotonic revision counter so the top toolbar can detect
/// selection changes in O(1) without scanning the set on every frame.
mod selection {
    use std::{collections::BTreeSet, ops::Deref};

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub(super) struct SelectedPages {
        pages: BTreeSet<u32>,
        revision: u64,
    }

    impl SelectedPages {
        pub(super) fn from_page(page: u32) -> Self {
            Self {
                pages: BTreeSet::from([page]),
                revision: 1,
            }
        }

        pub(super) fn revision(&self) -> u64 {
            self.revision
        }

        pub(super) fn replace(&mut self, pages: BTreeSet<u32>) {
            if self.pages != pages {
                self.pages = pages;
                self.revision = self.revision.wrapping_add(1);
            }
        }

        pub(super) fn clear(&mut self) {
            if !self.pages.is_empty() {
                self.pages.clear();
                self.revision = self.revision.wrapping_add(1);
            }
        }

        pub(super) fn insert(&mut self, page: u32) -> bool {
            let changed = self.pages.insert(page);
            if changed {
                self.revision = self.revision.wrapping_add(1);
            }
            changed
        }

        pub(super) fn remove(&mut self, page: &u32) -> bool {
            let changed = self.pages.remove(page);
            if changed {
                self.revision = self.revision.wrapping_add(1);
            }
            changed
        }

        pub(super) fn retain(&mut self, f: impl FnMut(&u32) -> bool) {
            let before = self.pages.len();
            self.pages.retain(f);
            if self.pages.len() != before {
                self.revision = self.revision.wrapping_add(1);
            }
        }
    }

    impl Deref for SelectedPages {
        type Target = BTreeSet<u32>;

        fn deref(&self) -> &Self::Target {
            &self.pages
        }
    }

    impl PartialEq<BTreeSet<u32>> for SelectedPages {
        fn eq(&self, other: &BTreeSet<u32>) -> bool {
            self.pages == *other
        }
    }
}

use selection::SelectedPages;

/// Under Stable's 40rem the settings go below the preview, beside an 8rem page
/// column, and the two keep its 16rem and 12rem heights.
const NARROW_PANE: f32 = 640.;
const SETTINGS_WIDTH_DEFAULT: f32 = 320.;
const SETTINGS_WIDTH_MIN: f32 = 240.;
const SETTINGS_WIDTH_MAX: f32 = crate::shell::settings::PANEL_WIDTH_MAX as f32;
const PREVIEW_MIN_WIDTH: f32 = 360.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

impl Side {
    pub(super) fn margin_key(self) -> &'static str {
        match self {
            Self::Left => "scanCleanup.margins.left",
            Self::Top => "scanCleanup.margins.top",
            Self::Right => "scanCleanup.margins.right",
            Self::Bottom => "scanCleanup.margins.bottom",
        }
    }
}

/// Which pages the Page section's controls edit (PR-S06).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum EditScope {
    #[default]
    Page,
    Selected,
}

/// Active zone drawing tool on the Original view (PR-S08).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum ZoneToolMode {
    #[default]
    Off,
    Picture,
    Fill,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ZoneKind {
    Picture,
    Fill,
}

/// A rectangle in normalized coordinates of the turned page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Area {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

/// One cleaned output of the shown preview.
pub(super) struct Shown {
    pub(super) half: Half,
    /// Raw engine cleaned raster kept at its intrinsic pixels (never pre-shrunk onto canvas).
    pub(super) image: Arc<RenderImage>,
    /// Output page canvas size in canvas pixels (`canvasWidthPx` × `canvasHeightPx`).
    pub(super) canvas_size: (f32, f32),
    pub(super) mode: OutputMode,
    /// Where this output's source lies on the turned page.
    pub(super) region: Area,
    /// The box the engine measured or was given, relative to the page.
    pub(super) content: Option<Area>,
    /// Where the cleaned raster sits on the output canvas (`0..1`, `x`/`y` may be negative when
    /// intrinsic overflow extends past the canvas edge).
    pub(super) canvas_content: Area,
    /// `(left, right)` fractions of `canvas_content.w` excluded by spine fold clipping.
    pub(super) fold_clip: (f64, f64),
    pub(super) margin_geometry: Option<overlays::MarginGeometry>,
}

/// What a preview was rendered from: a newer key replaces it, an older never does.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Key {
    pub(super) edits: u64,
    pub(super) page: u32,
    pub(super) settings: String,
    /// The records it read, by identity: none while detection had none for these choices.
    pub(super) records: usize,
    pub(super) generation: u64,
}

/// Cache key for the unturned raw original raster (R2.4, R24.1): binds the cached image to the
/// real file `basis` (compared via `Basis::same_bytes` so a first-note private copy stays matched
/// with its opened file revision), page, page view (`alternate_view`), and effective sampling
/// policy (`high_dpi`) — every input `preview_raw` reads.
#[derive(Clone, Debug)]
pub(super) struct RawKey {
    pub(super) basis: crate::scan::job::Basis,
    pub(super) page: u32,
    pub(super) alternate_view: bool,
    pub(super) high_dpi: bool,
}

impl PartialEq for RawKey {
    fn eq(&self, other: &Self) -> bool {
        self.basis.same_bytes(&other.basis)
            && self.page == other.page
            && self.alternate_view == other.alternate_view
            && self.high_dpi == other.high_dpi
    }
}

impl Eq for RawKey {}

pub(super) type TurnedOriginals = Vec<(u16, Arc<RenderImage>)>;
pub(super) type RawCandidates = (Option<Arc<RenderImage>>, TurnedOriginals);

/// Identifies a high-DPI detail tile render over a retained base preview (PR-S12).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct DetailKey {
    pub(super) base: Key,
    /// Quantized visible viewport `(x64, y64, w64, h64)` in 0..=64 per eligible half.
    pub(super) viewports: Vec<(Half, (u16, u16, u16, u16))>,
}

/// A high-DPI detail tile painted over its retained base output (PR-S12).
pub(super) struct DetailTile {
    pub(super) half: Half,
    /// Region within the output's cleaned content area (`0..1`).
    pub(super) region: Area,
    pub(super) image: Arc<RenderImage>,
}

pub(super) struct Rendered {
    source: Option<RawKey>,
    pub(super) key: Key,
    pub(super) original: Arc<RenderImage>,
    /// The turned page's size in pixels of `original`.
    pub(super) turned: (u32, u32),
    pub(super) rotation: u16,
    pub(super) outputs: Vec<Shown>,
    pub(super) detected: bool,
    /// Its halves are final: from the records, chosen by hand, or clear from the page alone.
    /// Otherwise only the whole document can tell whether this sheet is a spread.
    pub(super) layout_known: bool,
    /// Layout choices that determined the regions of this picture.
    pub(super) layout: (LayoutMode, PageLayout, Option<crate::scan::settings::Split>),
}

/// Answer stored inside [`Workspace::preview`]: keeps the last rendered picture
/// painted even when a later key fails, alongside the error for the current key.
pub(super) struct ScanPreview {
    pub(super) rendered: Option<Arc<Rendered>>,
    pub(super) error: Option<(String, &'static str)>,
}

impl Rendered {
    /// Pixel bytes this preview keeps alive. An original shared with the raw
    /// cache counts in both, so the two limits together are never exceeded.
    fn bytes(&self) -> u64 {
        self.outputs
            .iter()
            .map(|output| preview::image_bytes(&output.image))
            .sum::<u64>()
            + preview::image_bytes(&self.original)
    }
}

/// LRU cache keyed by `K` and limited by the bytes of its values (most
/// recently used at the back, PR-S13).
pub(super) struct LruCache<K, V> {
    pub(super) entries: Vec<(K, V, u64)>,
}

impl<K: PartialEq, V: Clone> LruCache<K, V> {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(super) fn get(&mut self, key: &K) -> Option<V> {
        let idx = self.entries.iter().position(|(k, ..)| k == key)?;
        let entry = self.entries.remove(idx);
        let value = entry.1.clone();
        self.entries.push(entry);
        Some(value)
    }

    /// Keeps `value` and drops the oldest others until all fit in `limit` bytes.
    pub(super) fn insert(&mut self, key: K, value: V, bytes: u64, limit: u64) {
        self.entries.retain(|(k, ..)| k != &key);
        self.entries.push((key, value, bytes));
        let mut held: u64 = self.entries.iter().map(|(.., bytes)| bytes).sum();
        while held > limit && self.entries.len() > 1 {
            held -= self.entries.remove(0).2;
        }
    }

    pub(super) fn retain(&mut self, mut predicate: impl FnMut(&K) -> bool) {
        self.entries.retain(|(k, ..)| predicate(k));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Grip {
    Move,
    Side(Side),
    Corner(Side, Side),
}

pub(super) struct Drag {
    pub(super) source: Arc<Rendered>,
    pub(super) image: Bounds<Pixels>,
    pub(super) half: Half,
    pub(super) grip: Grip,
    pub(super) start: Point<Pixels>,
    pub(super) from: Area,
    pub(super) now: Area,
}

/// An in-progress placement drag on a cleaned output canvas (PR-S11).
pub(super) struct PlacementDrag {
    pub(super) half: Half,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) start: Point<Pixels>,
    pub(super) from: Option<Alignment>,
    pub(super) hover: Alignment,
    pub(super) moved: bool,
}

/// An in-progress spread cutter drag on the Original or Cleaned view (PR-S07).
pub(super) struct CutterDrag {
    pub(super) source: Option<Arc<Rendered>>,
    pub(super) original: bool,
    pub(super) split: Option<crate::scan::settings::Split>,
    /// Signed pixels per source width at the press, negative on a mirrored spread.
    pub(super) span: f32,
    pub(super) start_x: f64,
    pub(super) now_x: f64,
    pub(super) start_px: f32,
    pub(super) moved: bool,
    pub(super) rotation: u16,
}

/// Corner handle of a selected manual zone rectangle (`ZoneEditorOverlay.vue`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ZoneCorner {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
}

/// What an active manual zone pointer drag is doing on the Original view (R2.2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ZoneDragMode {
    Draw,
    Move {
        index: usize,
        original: Area,
    },
    Resize {
        index: usize,
        corner: ZoneCorner,
        original: Area,
    },
}

/// Identifies a zone across linked views, including a later load of the saved choices.
#[derive(Clone, PartialEq)]
pub(super) struct SelectedZone {
    page: u32,
    generation: u64,
    revision: u64,
    kind: ZoneKind,
    index: usize,
    polygon: crate::scan::settings::ZonePolygon,
    layer: Option<PictureZoneLayer>,
}

/// An in-progress manual zone rectangle drag on the Original view (PR-S08, R2.2).
pub(super) struct ZoneDrag {
    pub(super) kind: ZoneKind,
    pub(super) mode: ZoneDragMode,
    pub(super) start: (f64, f64),
    pub(super) now: (f64, f64),
    pub(super) rotation: u16,
}

/// Which preview stage view is active (`PreviewShell.vue` `viewMode`).
/// Opens on Original so the user sees the scan immediately without a placeholder or jump.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum PreviewViewMode {
    Cleaned,
    #[default]
    Original,
}

/// Active tab of the right-hand settings panel (`ScanCleanupSettingsPanel.vue`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum SettingsTab {
    #[default]
    Document,
    Page,
}

/// The scan workspace's position carried by a live tab transfer only.
#[derive(Clone)]
pub(super) struct Transfer {
    page: u32,
    selected: SelectedPages,
    anchor: Option<u32>,
    scope: EditScope,
    settings_tab: SettingsTab,
    preview_view_mode: PreviewViewMode,
    auto_switch_to_cleaned: bool,
}

pub(super) struct Workspace {
    open: bool,
    focus: Option<FocusHandle>,
    /// User-resized widths matching Stable (`useScanCleanupPanelWidths.ts`).
    page_list_width: f32,
    settings_width: f32,
    /// Output half highlighted for crop inspection ("Check crop").
    crop_focus: Option<Half>,
    page: u32,
    /// Active preview mode (`Cleaned` vs `Original`) and temporary Hold-C original peek.
    preview_view_mode: PreviewViewMode,
    /// One-shot auto-switch from Original to Cleaned once the opened page settles.
    auto_switch_to_cleaned: bool,
    compare_original_held: bool,
    /// Whether the manual zone editor bar/overlay is toggled on.
    zone_editing: bool,
    /// Whether the cleaned preview draws the dashed margin boundary guide.
    margin_boundary_visible: bool,
    /// Active Settings panel tab (`Document` vs `Page`).
    settings_tab: SettingsTab,
    settings_reset_shown: bool,
    /// Whether all four document/page margin inputs stay linked.
    margins_linked: bool,
    /// Whether the `Advanced` disclosure on the Document tab is expanded.
    advanced_open: bool,
    /// Whether the `Technical details` disclosure on the Page tab is expanded.
    technical_details_open: bool,
    /// Activity meter details popover owned by `mod.rs`.
    /// Preview-private UI state owned by `preview.rs`.
    preview_ui: preview::PreviewUiState,
    /// Settings-panel-private GPUI control entities owned by `controls.rs`.
    controls_ui: Option<controls::ScanControlsUi>,
    /// Selected 1-based page numbers for multi-page bulk editing (PR-S06).
    selected: SelectedPages,
    /// Anchor page for Shift+click range selection.
    anchor: Option<u32>,
    /// Active scope for per-page controls.
    scope: EditScope,
    /// Background-loaded scan preview keyed by `(Key, preview_retry)`.
    pub(in crate::viewport) preview: Kept<(Key, u64), ScanPreview>,
    /// Monotonic retry counter so clicking Retry asks `Kept` for a fresh render
    /// while keeping the previously rendered frame painted.
    preview_retry: u64,
    /// Per-page raw and turned original cache keyed by `(file edition + sampling policy, rotation degrees)`
    /// so every settings variant of a rotated page shares one turned `Arc<RenderImage>` (PR-S13, R2.4, R24.1, R24.2).
    raw_cache: LruCache<(RawKey, u16), Arc<RenderImage>>,
    /// Per-page rendered preview cache across page navigation & undo (PR-S13).
    preview_cache: LruCache<Key, Arc<Rendered>>,
    /// Preview zoom factor (`1.0` = Fit, up to `4.0`) and normalized pan offset (PR-S12).
    zoom: f32,
    pan: (f32, f32),
    pan_slack: crate::layout::Slack,
    /// Zoomed high-DPI detail tiles rendered over the retained base preview (PR-S12).
    /// `Some(tiles)` when detail tiles landed; `None` when settled with no tiles or failure.
    detail: Kept<DetailKey, Option<Vec<DetailTile>>>,
    drag: Option<Drag>,
    /// In-progress spread cutter drag on the Original view (PR-S07).
    cutter_drag: Option<CutterDrag>,
    /// Active manual zone tool mode, layer, selection and draft drag (PR-S08).
    zone_mode: ZoneToolMode,
    zone_layer: PictureZoneLayer,
    selected_zone: Option<SelectedZone>,
    zone_drag: Option<ZoneDrag>,
    /// In-progress drag on a cleaned output canvas to snap its placement anchor (PR-S11).
    placement_drag: Option<PlacementDrag>,
    /// Output half focused on the cleaned preview for arrow-key placement nudging (PR-S11).
    active_placement: Option<Half>,
    /// The keyboard's handles over the shown preview.
    handles: Vec<handles::Handle>,
    /// Painted bounds of each cleaned output canvas, for placement hit-testing and dragging.
    output_bounds: Vec<(Half, Bounds<Pixels>)>,
    /// Where the original was painted last.
    image: Option<Bounds<Pixels>>,
    /// The last `scan-layout` line written, so a frame that moved nothing writes none.
    logged: String,
    /// The shown page's measured boxes from the current detection records, and the turn they were
    /// measured at: the automatic box, whatever choices the shown preview was rendered with.
    measured: Option<(u16, crate::scan::settings::PerHalf<Rect>)>,
    /// Why the last Clean up was refused.
    refused: Option<&'static str>,
    /// Monotonic counter identifying each refusal so a stale Dismiss cannot clear a newer one.
    refused_serial: u64,
    /// Virtualized thumbnail page rail state (PR-S14).
    pub(in crate::viewport) rail: ScanRail,
    /// Per-width/language/font text shaping and page-walk summary caches for the single top row.
    toolbar_cache: foot::ToolbarCache,
    /// Focus handles owned by this pane's toolbar controls across wide <-> compact transitions.
    toolbar_focus: Option<foot::ToolbarFocus>,
    /// Narrow-toolbar popover for active errors (keeps Retry/Dismiss reachable at any width).
    toolbar_error_popover: Option<gpui::Entity<ui::Popover>>,
    /// Narrow-toolbar popover for Original / Cleaned view switching (never dropped by width).
    toolbar_view_popover: Option<gpui::Entity<ui::Popover>>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            open: false,
            focus: None,
            page_list_width: PAGE_LIST_DEFAULT,
            settings_width: SETTINGS_WIDTH_DEFAULT,
            crop_focus: None,
            page: 0,
            preview_view_mode: PreviewViewMode::Original,
            auto_switch_to_cleaned: true,
            compare_original_held: false,
            zone_editing: false,
            margin_boundary_visible: false,
            settings_tab: SettingsTab::Document,
            settings_reset_shown: false,
            margins_linked: true,
            advanced_open: false,
            technical_details_open: false,
            preview_ui: preview::PreviewUiState::default(),
            controls_ui: None,
            selected: SelectedPages::default(),
            anchor: None,
            scope: EditScope::Page,
            preview: Kept::new(),
            preview_retry: 0,
            raw_cache: LruCache::new(),
            preview_cache: LruCache::new(),
            zoom: PREVIEW_ZOOM_FIT,
            pan: (0.0, 0.0),
            pan_slack: Default::default(),
            detail: Kept::new(),
            drag: None,
            cutter_drag: None,
            zone_mode: ZoneToolMode::Off,
            zone_layer: PictureZoneLayer::Painter2,
            selected_zone: None,
            zone_drag: None,
            placement_drag: None,
            active_placement: None,
            handles: Vec::new(),
            output_bounds: Vec::new(),
            image: None,
            logged: String::new(),
            measured: None,
            refused: None,
            refused_serial: 0,
            rail: ScanRail::default(),
            toolbar_cache: foot::ToolbarCache::default(),
            toolbar_focus: None,
            toolbar_error_popover: None,
            toolbar_view_popover: None,
        }
    }
}

impl Workspace {
    pub(super) fn holds_loading_original(&self, image: &Arc<RenderImage>) -> bool {
        self.preview_ui
            .loading_original
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(&held.image, image))
    }

    pub(super) fn shown_rendered(&self) -> Option<&Arc<Rendered>> {
        self.drag
            .as_ref()
            .map(|drag| &drag.source)
            .or_else(|| {
                self.cutter_drag
                    .as_ref()
                    .and_then(|drag| drag.source.as_ref())
            })
            .or_else(|| self.preview.shown().and_then(|s| s.rendered.as_ref()))
    }

    pub(super) fn set_shown_rendered(&mut self, rendered: Arc<Rendered>) {
        let key = rendered.key.clone();
        self.preview.set_ready(
            (key, self.preview_retry),
            ScanPreview {
                rendered: Some(rendered),
                error: None,
            },
        );
    }

    pub(super) fn shown_error(
        &self,
        page: u32,
        generation: Option<u64>,
        edits: u64,
    ) -> Option<(String, &'static str)> {
        self.preview.shown_entry().and_then(|((k, _), s)| {
            (k.page == page && Some(k.generation) == generation && k.edits == edits)
                .then(|| s.error.clone())
                .flatten()
        })
    }

    /// Retires any in-flight preview render so its late completion or failure cannot replace a
    /// good shown/cached preview (§7 B6 Second review).
    pub(super) fn retire_pending(&mut self) {
        self.preview.cancel_pending();
    }

    pub(super) fn retire_detail(&mut self) {
        self.detail.cancel_pending();
    }

    pub(super) fn clear_detail(&mut self) {
        // Base preview changed or zoom returned to Fit: older detail tiles no longer apply.
        self.detail.forget();
    }

    /// Looks up cached raw (`0°`) and already-turned (`90°`/`180°`/`270°`) originals for `raw_key`
    /// without disturbing LRU order for angles not currently needed.
    pub(super) fn raw_candidates(&mut self, raw_key: &RawKey) -> RawCandidates {
        let unturned = self.raw_cache.get(&(raw_key.clone(), 0));
        let turned = self
            .raw_cache
            .entries
            .iter()
            .filter(|((k, deg), ..)| k == raw_key && *deg != 0)
            .map(|((_, deg), img, _)| (*deg, img.clone()))
            .collect();
        (unturned, turned)
    }

    /// Stores the unturned raw page (when present) and its turned variant (when rotated) under the
    /// shared `raw_cache` byte limit.
    pub(super) fn cache_original(
        &mut self,
        raw_key: RawKey,
        raw: Option<Arc<RenderImage>>,
        turned: &Arc<RenderImage>,
        rotation: u16,
        limit: u64,
    ) {
        if let Some(raw) = raw {
            let bytes = preview::image_bytes(&raw);
            self.raw_cache
                .insert((raw_key.clone(), 0), raw, bytes, limit);
        }
        if rotation != 0 {
            let bytes = preview::image_bytes(turned);
            self.raw_cache
                .insert((raw_key, rotation), turned.clone(), bytes, limit);
        }
    }

    /// Empties rebuildable scan preview, raw original, and zoomed detail tile caches while keeping
    /// the currently shown base preview intact. Returns the approximate unique pixel bytes freed.
    /// With `keep_visible_detail` the zoomed high-DPI tiles of an open workspace stay, so a
    /// pressured window keeps its sharp picture.
    pub(super) fn clear_caches(
        &mut self,
        keep_visible_detail: bool,
        registered: impl Fn(gpui::ImageId) -> bool,
    ) -> u64 {
        let retain_detail = keep_visible_detail && self.open;
        let mut retained = std::collections::HashSet::new();
        if let Some(shown) = self.shown_rendered() {
            retained.insert(Arc::as_ptr(&shown.original) as usize);
            for output in &shown.outputs {
                retained.insert(Arc::as_ptr(&output.image) as usize);
            }
        }
        if let Some(held) = &self.preview_ui.loading_original {
            retained.insert(Arc::as_ptr(&held.image) as usize);
        }
        if retain_detail && let Some(Some(tiles)) = self.detail.shown() {
            for tile in tiles {
                retained.insert(Arc::as_ptr(&tile.image) as usize);
            }
        }
        let mut seen = retained;
        let mut freed = 0u64;
        let mut count = |image: &Arc<RenderImage>| {
            if !registered(image.id) && seen.insert(Arc::as_ptr(image) as usize) {
                freed = freed.saturating_add(preview::image_bytes(image));
            }
        };
        for (_, image, _) in &self.raw_cache.entries {
            count(image);
        }
        for (_, rendered, _) in &self.preview_cache.entries {
            count(&rendered.original);
            for output in &rendered.outputs {
                count(&output.image);
            }
        }
        if !retain_detail && let Some(Some(tiles)) = self.detail.shown() {
            for tile in tiles {
                count(&tile.image);
            }
        }
        self.raw_cache.entries.clear();
        self.preview_cache.entries.clear();
        self.toolbar_cache.clear();
        if !retain_detail {
            self.clear_detail();
        }
        freed
    }

    /// Satisfies `key` from `preview` or `preview_cache` when possible, retiring any in-flight
    /// read so a late failure for an abandoned key never taints the good preview
    /// (PR-S13, §7 B6 Second review). Returns `true` when no new render needs to be scheduled.
    pub(super) fn satisfy_or_keep_preview(&mut self, key: &Key) -> bool {
        if self
            .preview
            .shown_entry()
            .is_some_and(|((k, _), s)| k == key && s.error.is_none())
        {
            self.retire_pending();
            return true;
        }
        if let Some(cached) = self.preview_cache.get(key) {
            self.clear_detail();
            self.set_shown_rendered(cached);
            return true;
        }
        self.preview.wanted_key().is_some_and(|(k, _)| k == key)
            || self.preview.shown_entry().is_some_and(|((k, r), s)| {
                k == key && *r == self.preview_retry && s.error.is_some()
            })
    }
}

pub(super) fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    pub(crate) fn scan_open(&self) -> bool {
        self.scan.open
    }

    pub(in crate::viewport) fn scan_init_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |viewer, _, cx| {
            viewer.scan_release_compare_original(cx);
        })
        .detach();
        self.scan.focus = Some(focus);
    }

    pub(in crate::viewport) fn scan_clear_compare_original(&mut self) -> bool {
        if self.scan.compare_original_held {
            self.scan.compare_original_held = false;
            true
        } else {
            false
        }
    }

    pub(in crate::viewport) fn scan_release_compare_original(&mut self, cx: &mut Context<Self>) {
        if self.scan_clear_compare_original() {
            cx.notify();
        }
    }

    pub(in crate::viewport) fn scan_key_up(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "c" {
            self.scan_release_compare_original(cx);
        }
    }

    pub(crate) fn toggle_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.open {
            self.close_scan(window, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        self.end_tool();
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        self.scan.rail.stretched.clear();
        self.retire_stretched();
        let page = self.page.max(1) as u32;
        self.scan = Workspace {
            open: true,
            focus: Some(focus.clone()),
            page,
            selected: SelectedPages::from_page(page),
            anchor: Some(page),
            ..Default::default()
        };
        self.scan_sync_loading_original(cx);
        self.scan_refresh_preview(cx);
        let pages = self.pages().len() as u32;
        let view = cx.weak_entity();
        shared.update(cx, |document, cx| {
            document.enter_scan(view, pages, cx);
        });
        window.focus(&focus, cx);
        self.record(json!({"event": "scan-cleanup", "open": true}));
        cx.notify();
    }

    fn close_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan_commit_active_numbers(cx);
        self.scan.retire_pending();
        self.scan.retire_detail();
        if let Some(shared) = self.shared().cloned() {
            let view = cx.weak_entity();
            shared.update(cx, |document, cx| {
                drop(document.flush_scan_preferences(cx));
                document.leave_scan(&view, cx);
            });
        }
        let focus = self.scan.focus.take();
        self.scan.rail.stretched.clear();
        self.retire_stretched();
        self.scan = Workspace {
            focus,
            ..Default::default()
        };
        window.focus(&self.focus, cx);
        self.record(json!({"event": "scan-cleanup", "open": false}));
        cx.notify();
    }

    /// Whether the workspace has the keyboard: its own focus, or the view's, which has nothing else
    /// to do while the workspace stands in for the pages (a restored or activated tab).
    pub(super) fn scan_focused(&self, window: &Window) -> bool {
        self.scan.open
            && (self.focus.is_focused(window)
                || self
                    .scan
                    .focus
                    .as_ref()
                    .is_some_and(|focus| focus.is_focused(window))
                || self.scan_focused_handle(window).is_some())
    }

    pub(super) fn scan_history_available(&self, cx: &App) -> (bool, bool) {
        self.shared().map_or((false, false), |shared| {
            let scan = &shared.read(cx).scan;
            (scan.can_undo(), scan.can_redo())
        })
    }

    pub(super) fn scan_transfer(&self) -> Option<Transfer> {
        self.scan.open.then(|| Transfer {
            page: self.scan.page,
            selected: self.scan.selected.clone(),
            anchor: self.scan.anchor,
            scope: self.scan.scope,
            settings_tab: self.scan.settings_tab,
            preview_view_mode: self.scan.preview_view_mode,
            auto_switch_to_cleaned: self.scan.auto_switch_to_cleaned,
        })
    }

    /// Opens the workspace a checkpoint or a moved view names, without taking the keyboard.
    pub(super) fn scan_restore(&mut self, transfer: Option<Transfer>, cx: &mut Context<Self>) {
        if self.scan.open {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        self.scan.rail.stretched.clear();
        self.retire_stretched();
        let page = self.page.max(1) as u32;
        self.scan = Workspace {
            open: true,
            focus: Some(focus),
            page,
            selected: SelectedPages::from_page(page),
            anchor: Some(page),
            ..Default::default()
        };
        if let Some(transfer) = transfer {
            self.scan.page = transfer.page;
            self.scan.selected = transfer.selected;
            self.scan.anchor = transfer.anchor;
            self.scan.scope = transfer.scope;
            self.scan.settings_tab = transfer.settings_tab;
            self.scan.preview_view_mode = transfer.preview_view_mode;
            self.scan.auto_switch_to_cleaned = transfer.auto_switch_to_cleaned;
        }
        self.scan_sync_loading_original(cx);
        self.scan_refresh_preview(cx);
        let pages = self.pages().len() as u32;
        let view = cx.weak_entity();
        shared.update(cx, |document, cx| {
            document.enter_scan(view, pages, cx);
        });
        self.record(json!({"event": "scan-cleanup", "open": true, "restored": true}));
        cx.notify();
    }

    /// Whether a cleanup runs or waits to. The reader may look around then, but not edit on the
    /// picture.
    fn scan_run_in_progress(&self, cx: &App) -> bool {
        self.shared().is_some_and(|shared| {
            let scan = &shared.read(cx).scan;
            scan.run.is_some() || scan.has_queued_run()
        })
    }

    fn scan_display_order(&self, choice: ReadingOrder, cx: &App) -> ReadingOrder {
        match choice {
            ReadingOrder::Auto => self
                .scan_preview_records(cx)
                .and_then(|r| r.book_order)
                .unwrap_or(ReadingOrder::Ltr),
            explicit => explicit,
        }
    }

    fn scan_options(&self, cx: &App) -> Options {
        self.shared()
            .map(|shared| shared.read(cx).scan.options.clone())
            .unwrap_or_default()
    }

    /// Records or clears this pane's refusal with a fresh serial so a stale Dismiss
    /// cannot clear a later refusal.
    pub(super) fn scan_set_refused(&mut self, key: Option<&'static str>) {
        self.scan.refused = key;
        self.scan.refused_serial = self.scan.refused_serial.wrapping_add(1);
    }

    /// Consumes the open-time Original -> Cleaned auto-switch once the reader takes any
    /// deliberate workspace action.
    pub(super) fn scan_consume_auto_switch(&mut self) {
        self.scan.auto_switch_to_cleaned = false;
    }

    /// Whether a pointer gesture, rail scrollbar or sash drag, open comparison popover,
    /// or temporary original hold is active in Scan Cleanup.
    pub(super) fn scan_gesture_active(&self, cx: &App) -> bool {
        self.scan.drag.is_some()
            || self.scan.cutter_drag.is_some()
            || self.scan.zone_drag.is_some()
            || self.scan.placement_drag.is_some()
            || self.scan.preview_ui.pan_drag.is_some()
            || self.scan.rail.thumb_drag.is_some()
            || ui::Sash::is_dragging(self.scan_page_list_sash_id(), cx)
            || ui::Sash::is_dragging(self.scan_settings_sash_id(), cx)
            || self
                .scan
                .toolbar_view_popover
                .as_ref()
                .is_some_and(|pop| pop.read(cx).is_open())
            || self.scan.compare_original_held
    }

    /// Switches the preview between Original and Cleaned, consuming open-time auto-switch.
    pub(super) fn scan_set_preview_view_mode(
        &mut self,
        mode: PreviewViewMode,
        cx: &mut Context<Self>,
    ) {
        self.scan_consume_auto_switch();
        self.scan_cancel_drag();
        self.scan.preview_view_mode = mode;
        self.scan.crop_focus = None;
        if mode == PreviewViewMode::Original {
            self.scan.compare_original_held = false;
        }
        cx.notify();
    }

    fn scan_edit(&mut self, edit: impl FnOnce(&mut Options), cx: &mut Context<Self>) -> bool {
        let Some(shared) = self.shared().cloned() else {
            return false;
        };
        self.scan_consume_auto_switch();
        let pages = self.pages().len() as u32;
        let edited = shared.update(cx, |document, cx| document.edit_scan(pages, edit, cx));
        if self.scan_options(cx).preserve_original_quality {
            self.scan.compare_original_held = false;
        }
        cx.notify();
        edited
    }

    fn scan_page_count(&self) -> u32 {
        self.pages().len().max(1) as u32
    }

    /// Cleanup waits for the choices saved for this document.
    pub(in crate::viewport) fn scan_loading(&self, cx: &App) -> bool {
        self.shared()
            .is_some_and(|shared| shared.read(cx).scan.loading())
    }

    /// The reason why turns, cuts, boxes and zones cannot be changed yet.
    fn scan_geometry_wait(&self, cx: &App) -> Option<SharedString> {
        self.shared()?.read(cx).scan_geometry_held(cx).then(|| {
            let strings = &cx.global::<Settings>().active.strings;
            strings
                .text("scanCleanup.runDisabled.loadingChoices")
                .to_owned()
                .into()
        })
    }

    /// Whether the picture is only to look at: its tools wait for a cleanup or the saved choices.
    fn scan_stage_held(&self, cx: &App) -> bool {
        self.scan_run_in_progress(cx) || self.scan_geometry_wait(cx).is_some()
    }

    fn scan_selected_pages(&self) -> Vec<u32> {
        let total = self.scan_page_count();
        let mut selected: Vec<u32> = self
            .scan
            .selected
            .iter()
            .copied()
            .filter(|&p| p >= 1 && p <= total)
            .collect();
        if selected.is_empty() {
            selected.push(self.scan.page.clamp(1, total));
        }
        selected
    }

    /// Explicit 1-based pages edited by the Page tab (`pageTabPageNumbers` in Stable).
    fn scan_scope_pages(&self) -> Vec<u32> {
        match self.scan.scope {
            EditScope::Selected => self.scan_selected_pages(),
            EditScope::Page => {
                let selected = self.scan_selected_pages();
                if selected.len() >= 2 {
                    selected
                } else {
                    vec![self.scan.page.clamp(1, self.scan_page_count())]
                }
            }
        }
    }

    /// Effective `PageOverride`s across the active scope for mixed-value display.
    fn scan_scope_overrides(&self, options: &Options) -> Vec<PageOverride> {
        self.scan_scope_pages()
            .into_iter()
            .map(|p| options.page(p))
            .collect()
    }

    fn scan_edit_scope(&mut self, mut edit: impl FnMut(&mut PageOverride), cx: &mut Context<Self>) {
        let pages = self.scan_scope_pages();
        self.scan_edit(
            |options| options.edit_pages(pages.iter().copied(), &mut edit),
            cx,
        );
    }

    /// Cancels in-progress scan workspace gestures and clears preview hit targets
    /// when the underlying document or shown page changes.
    pub(super) fn scan_drop_gestures(&mut self) {
        self.scan.drag = None;
        self.scan.cutter_drag = None;
        self.scan.zone_drag = None;
        self.scan.selected_zone = None;
        self.scan.placement_drag = None;
        self.scan.active_placement = None;
        self.scan.crop_focus = None;
        self.scan.output_bounds.clear();
        self.scan.image = None;
        self.scan.preview_ui.cleaned_cutter = None;
        self.scan.preview_ui.pan_drag = None;
        self.scan.measured = None;
    }

    /// Whether a Scan Cleanup drag that edits document options is under way.
    pub(super) fn scan_dragging(&self) -> bool {
        self.scan.drag.is_some()
            || self.scan.cutter_drag.is_some()
            || self.scan.zone_drag.is_some()
            || self.scan.placement_drag.is_some()
    }

    /// Ends every held gesture of the workspace: drags keep the last committed choice.
    pub(super) fn scan_cancel_pointer(&mut self) {
        self.scan_clear_compare_original();
        self.scan_cancel_drag();
        self.scan.rail.thumb_drag = None;
    }

    /// Escape during a drag on the preview ends only that drag: nothing is committed on
    /// release, and a dragged view returns to where it was.
    fn scan_cancel_drag(&mut self) -> bool {
        let pan = self.scan.preview_ui.pan_drag.take();
        if let Some(pan) = pan {
            self.scan.pan = pan.start_pan;
            self.scan.pan_slack = pan.start_slack;
        }
        pan.is_some()
            | self.scan.drag.take().is_some()
            | self.scan.cutter_drag.take().is_some()
            | self.scan.zone_drag.take().is_some()
            | self.scan.placement_drag.take().is_some()
    }

    /// Follows a page move or deletion for the open Scan Cleanup workspace using the
    /// same `PageMap` as the reader, dropping running gestures and clamping when the
    /// identity history was forgotten.
    pub(super) fn scan_follow_pages(
        &mut self,
        moved: &Result<
            Option<crate::history::pages::PageMap>,
            crate::workspace::document::Forgotten,
        >,
        new_pages: u32,
        cx: &mut Context<Self>,
    ) {
        if !self.scan.open {
            return;
        }
        let max_page = new_pages.max(1);
        match moved {
            Ok(Some(map)) => {
                let next_page =
                    (map.locate(self.scan.page.saturating_sub(1)) + 1).clamp(1, max_page);
                let mut next_selected: BTreeSet<u32> = self
                    .scan
                    .selected
                    .iter()
                    .filter_map(|&p| map.map(p.saturating_sub(1)).map(|i| i + 1))
                    .filter(|&p| p >= 1 && p <= max_page)
                    .collect();
                if next_selected.is_empty() {
                    next_selected.insert(next_page);
                }
                let next_anchor = self
                    .scan
                    .anchor
                    .and_then(|a| map.map(a.saturating_sub(1)).map(|i| i + 1))
                    .filter(|&p| p >= 1 && p <= max_page)
                    .or(Some(next_page));
                self.scan.page = next_page;
                self.scan.selected.replace(next_selected);
                self.scan.anchor = next_anchor;
                if self.scan.scope == EditScope::Selected && self.scan.selected.len() < 2 {
                    self.scan.scope = EditScope::Page;
                }
            }
            Ok(None) => {
                let next_page = self.scan.page.clamp(1, max_page);
                self.scan.page = next_page;
                self.scan.selected.retain(|&p| p >= 1 && p <= max_page);
                if self.scan.selected.is_empty() {
                    self.scan.selected.insert(next_page);
                }
                return;
            }
            Err(_) => {
                let next_page = self.scan.page.clamp(1, max_page);
                self.scan.page = next_page;
                self.scan.selected.replace(BTreeSet::from([next_page]));
                self.scan.anchor = Some(next_page);
                self.scan.scope = EditScope::Page;
            }
        }
        self.scan.retire_pending();
        self.scan.clear_detail();
        let _ = self.scan_clear_loading_original();
        self.scan_drop_gestures();
        self.record(json!({
            "event": "scan-pages-followed",
            "page": self.scan.page,
            "selected": self.scan.selected.iter().collect::<Vec<_>>(),
        }));
        cx.notify();
    }

    fn scan_page_to(&mut self, page: u32, cx: &mut Context<Self>) {
        let page = page.clamp(1, self.scan_page_count());
        if self.scan.rail.needs_review_only
            && self.scan_flagged_pages(cx).binary_search(&page).is_err()
        {
            self.scan_filter_pages(false, cx);
        }
        self.scan_select_page(page, gpui::Modifiers::none(), cx);
    }

    pub(super) fn scan_step(&mut self, redo: bool, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        if let Some(shared) = self.shared().cloned() {
            let pages = self.scan_page_count();
            let selected = self.scan_selected_zone(cx);
            let counts = |viewer: &Self, cx: &App| {
                let zones = viewer.scan_options(cx).page(viewer.scan.page).manual_zones;
                (zones.picture.len(), zones.fill.len())
            };
            let before = selected.map(|_| counts(self, cx));
            shared.update(cx, |document, cx| document.step_scan(pages, redo, cx));
            // An undo of this view's resize keeps its keyboard handle. An insertion
            // or deletion can change the meaning of every index.
            if let Some((kind, index)) = selected
                && before == Some(counts(self, cx))
            {
                self.scan_select_zone(kind, index, cx);
            }
            self.record(json!({"event": "scan-history", "redo": redo}));
        }
    }

    /// The workspace's keys. Returns whether it took the key.
    pub(super) fn scan_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.scan_focused(window) {
            return false;
        }
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let m = keystroke.modifiers;
        let command = !m.alt && m.control != m.platform && m.secondary(cx);
        if command && key == "z" {
            self.scan_step(m.shift, cx);
            return true;
        }
        if command && !m.shift && key == "y" && !cfg!(target_os = "macos") {
            self.scan_step(true, cx);
            return true;
        }
        if command && matches!(key, "=" | "+") {
            self.scan_set_zoom(step_preview_zoom(self.scan.zoom, 1), cx);
            return true;
        }
        if command && key == "-" {
            self.scan_set_zoom(step_preview_zoom(self.scan.zoom, -1), cx);
            return true;
        }
        if command && key == "0" {
            self.scan_set_zoom(PREVIEW_ZOOM_FIT, cx);
            return true;
        }
        if m.control || m.platform || m.alt {
            return false;
        }
        if key == "escape" && self.scan_cancel_drag() {
            cx.notify();
            return true;
        }
        if key == "c" && !m.shift && !self.scan_options(cx).preserve_original_quality {
            self.scan_consume_auto_switch();
            if !self.scan.compare_original_held {
                self.scan.compare_original_held = true;
                cx.notify();
            }
            return true;
        }
        if self.scan_handle_key(key, m.shift, window, cx) {
            self.scan_consume_auto_switch();
            return true;
        }
        if let Some(half) = self.scan.active_placement
            && !self.scan_run_in_progress(cx)
        {
            let page = self.scan.page;
            match key {
                "left" | "right" | "up" | "down" => {
                    let (dx, dy) = match key {
                        "left" => (-1, 0),
                        "right" => (1, 0),
                        "up" => (0, -1),
                        _ => (0, 1),
                    };
                    let options = self.scan_options(cx);
                    let current = options
                        .page(page)
                        .placement_overrides
                        .get(half)
                        .copied()
                        .unwrap_or(options.page_alignment);
                    let next = nudge_alignment(current, dx, dy);
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.placement_overrides.set(half, Some(next))),
                        cx,
                    );
                    self.record(json!({"event": "scan-placement-nudge", "page": page, "half": half.id(), "alignment": next}));
                    cx.notify();
                    return true;
                }
                "backspace" | "delete" => {
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.placement_overrides.set(half, None)),
                        cx,
                    );
                    self.record(
                        json!({"event": "scan-placement-reset", "page": page, "half": half.id()}),
                    );
                    cx.notify();
                    return true;
                }
                "escape" => {
                    self.scan.active_placement = None;
                    self.scan.placement_drag = None;
                    cx.notify();
                    return true;
                }
                _ => {}
            }
        }
        match key {
            "home" => self.scan_page_to(1, cx),
            "end" => self.scan_page_to(self.scan_page_count(), cx),
            "pagedown" => self.scan_page_to(self.scan.page + 1, cx),
            "pageup" => self.scan_page_to(self.scan.page.saturating_sub(1), cx),
            "escape" => self.close_scan(window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Single owner for the exact `(input_scans, output_pages)` count.
    /// Returns `None` whenever any included page's layout is not yet known or
    /// `skip_blank_pages` is on, so Scan Cleanup never displays a guessed number.
    #[cfg(test)]
    pub(super) fn scan_exact_output_counts(&self, cx: &App) -> Option<(u32, u32)> {
        let shared = self.shared()?;
        let document = shared.read(cx);
        let records = document.scan.current(document.generation);
        foot::exact_output_counts_for(
            self.scan_page_count(),
            &document.scan.options,
            records.map(Arc::as_ref),
        )
    }

    /// Whether the workspace has room for one column beside the page list only.
    fn scan_narrow(&self) -> bool {
        self.pane.width > px(0.0) && self.pane.width < px(NARROW_PANE)
    }

    pub(crate) fn scan_page_list_sash_id(&self) -> gpui::ElementId {
        ("scan-page-list-sash", self.tab.sash_key.0).into()
    }

    pub(crate) fn scan_settings_sash_id(&self) -> gpui::ElementId {
        ("scan-settings-sash", self.tab.sash_key.0).into()
    }

    pub(crate) fn scan_panel_limits(&self) -> (f32, f32) {
        let ws = f32::from(self.pane.width);
        if ws <= 0.0 {
            return (PAGE_LIST_MAX, SETTINGS_WIDTH_MAX);
        }
        let settings_max = (ws
            - (PAGE_LIST_MIN + ui::Sash::GAP + PREVIEW_MIN_WIDTH + ui::Sash::GAP))
            .clamp(SETTINGS_WIDTH_MIN, SETTINGS_WIDTH_MAX);
        let settings_w = self
            .scan
            .settings_width
            .clamp(SETTINGS_WIDTH_MIN, settings_max);
        let page_list_max = (ws - settings_w - ui::Sash::GAP - PREVIEW_MIN_WIDTH - ui::Sash::GAP)
            .clamp(PAGE_LIST_MIN, PAGE_LIST_MAX);
        (page_list_max, settings_max)
    }

    pub(crate) fn scan_effective_panel_widths(&self) -> (f32, f32) {
        let (page_list_max, settings_max) = self.scan_panel_limits();
        let settings_w = self
            .scan
            .settings_width
            .clamp(SETTINGS_WIDTH_MIN, settings_max);
        let page_list_w = self
            .scan
            .page_list_width
            .clamp(PAGE_LIST_MIN, page_list_max);
        (page_list_w, settings_w)
    }

    /// Hand the finished cleanup to one window, even with several views of the source.
    pub(super) fn scan_take_output(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        // Linked views observe the same completion. The initiating view gets first claim.
        // If it closed or left this document, another view keeps the result in the background.
        let here = cx.weak_entity();
        let Some(output) = shared.update(cx, |document, cx| {
            document.scan.output.take_if(|pending| {
                pending.source == here
                    || pending
                        .source
                        .upgrade()
                        .is_none_or(|source| source.read(cx).shared() != Some(&shared))
            })
        }) else {
            return;
        };
        self.record(json!({"event": "scan-output", "name": output.document.read(cx).name()}));
        cx.emit(super::TabEvent::ScanOutput {
            document: output.document,
            requested_here: output.source == here,
        });
    }

    /// The summary a cleanup's output shows until dismissed (persistent when
    /// source text or accessibility tags were lost, PR-S15).
    pub(super) fn scan_toast(
        &self,
        _tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &App,
    ) -> Option<crate::ui::ToastItem> {
        use crate::{
            shell::{
                catalog::Command,
                commands::{Action, Origin},
            },
            ui::{ToastAction, ToastItem, ToastLifetime, ToastTone},
        };
        let shared = self.shared()?.clone();
        let document = shared.read(cx);
        let summary = document.scan.made.as_ref()?;
        let partial = document.scan.made_partial;
        let strings = &cx.global::<Settings>().active.strings;
        let title = strings
            .text(if partial {
                "scanCleanup.completedPartialTitle"
            } else {
                "scanCleanup.completedTitle"
            })
            .to_owned();
        let unsaved = document.dirty();
        let line = summary_text(summary, unsaved, strings);
        let warning = summary.lost_source_content() || summary.flattening_skipped.is_some();
        let save_viewer = viewer.downgrade();
        let mut item = ToastItem::new(
            format!("scan-summary-{}", shared.entity_id()),
            if warning {
                ToastTone::Warning
            } else {
                ToastTone::Success
            },
            title,
        )
        .description(line)
        .lifetime(if warning || unsaved {
            ToastLifetime::Persistent
        } else {
            ToastLifetime::Default
        });
        // Neither button closes the notice: the picker or OCR can still be cancelled or fail.
        if document.offers_ocr() {
            let viewer = viewer.downgrade();
            item = item.action(ToastAction::new(
                "recognize-text",
                strings.text("ocr.runTitle").to_owned(),
                move |window, cx| {
                    let _ = viewer.update(cx, |viewer, cx| viewer.open_ocr(window, cx));
                },
            ));
        }
        item = item.action(ToastAction::new(
            "save-as",
            strings.text("scanCleanup.saveAs").to_owned(),
            move |window, cx| {
                let _ = save_viewer.update(cx, |viewer, cx| {
                    let target = viewer.document.as_ref().map(|doc| doc.id);
                    viewer.dispatch(
                        Action::Reader(Command::SaveAs),
                        Origin::Toolbar,
                        target,
                        window,
                        cx,
                    );
                });
            },
        ));
        let weak = shared.downgrade();
        let expire_weak = shared.downgrade();
        item = item
            .on_dismiss(move |_, cx| {
                let _ = weak.update(cx, |document, cx| {
                    document.scan.close_notice();
                    cx.notify();
                });
            })
            .on_expire(move |cx| {
                let _ = expire_weak.update(cx, |document, cx| {
                    document.scan.close_notice();
                    cx.notify();
                });
            });
        Some(item)
    }

    /// The view has read text on each of these pages, numbered from one.
    pub(crate) fn shows_text_on(&self, pages: &[u32]) -> bool {
        self.document.as_ref().is_some_and(|document| {
            !pages.is_empty()
                && pages
                    .iter()
                    .all(|&page| document.text.has_text_on(page as usize))
        })
    }

    /// The toolbar, drawn in the window's shared toolbar row.
    pub(super) fn scan_toolbar_element(
        &mut self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.scan_maybe_auto_switch_to_cleaned(cx);
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        self.scan_toolbar(width, &theme, window, cx)
    }

    pub(super) fn scan_element(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.scan.open {
            return None;
        }
        self.shared()?;
        self.scan_refresh_preview(cx);
        self.scan_sync_loading_original(cx);
        self.scan_maybe_auto_switch_to_cleaned(cx);
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        let (page_list_w, settings_w) = self.scan_effective_panel_widths();
        self.scan.page_list_width = page_list_w;
        self.scan.settings_width = settings_w;

        let crop_focus = self.scan.crop_focus;
        let rail = self.scan_rail(&theme, cx);
        let pages = self.scan_page_list(&theme, cx);
        self.scan_sync_handles(window, cx);
        let preview = self.scan_preview(&theme, crop_focus, window, cx);

        let (page_list_max, settings_max) = self.scan_panel_limits();
        let entity = cx.entity();
        let page_list_entity = entity.clone();
        let page_list_sash = ui::Sash::new(
            self.scan_page_list_sash_id(),
            SharedString::from(text(cx, "scanCleanup.pages.resize")),
            gpui::Axis::Horizontal,
            page_list_w,
            ui::SashPanel::Before,
            [ui::SashAdjacent::Scrollbar, ui::SashAdjacent::Panel],
            page_list_w,
            PAGE_LIST_MIN..=page_list_max,
            PAGE_LIST_DEFAULT.clamp(PAGE_LIST_MIN, page_list_max),
            move |next, _, _, cx| {
                page_list_entity.update(cx, |viewer, cx| {
                    viewer.scan_consume_auto_switch();
                    viewer.scan.page_list_width = next;
                    cx.notify();
                });
            },
        );
        let settings_sash = ui::Sash::new(
            self.scan_settings_sash_id(),
            SharedString::from(text(cx, "sidebar.resize")),
            gpui::Axis::Horizontal,
            f32::from(self.pane.width) - settings_w - ui::Sash::GAP,
            ui::SashPanel::After,
            [ui::SashAdjacent::Panel, ui::SashAdjacent::Panel],
            settings_w,
            SETTINGS_WIDTH_MIN..=settings_max,
            SETTINGS_WIDTH_DEFAULT.clamp(SETTINGS_WIDTH_MIN, settings_max),
            move |next, _, _, cx| {
                entity.update(cx, |viewer, cx| {
                    viewer.scan_consume_auto_switch();
                    viewer.scan.settings_width = next;
                    cx.notify();
                });
            },
        );

        let body = if self.scan_narrow() {
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h(px(NARROW_PREVIEW_HEIGHT + NARROW_SETTINGS_HEIGHT))
                .child(pages)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(preview)
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .flex_grow(3.0)
                                .min_h(px(NARROW_SETTINGS_HEIGHT))
                                .child(rail),
                        ),
                )
        } else {
            // Stable 3-column order: thumbnails | sash | preview | sash | settings.
            div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(pages)
                .child(ui::Sash::placeholder(gpui::Axis::Horizontal))
                .child(preview)
                .child(ui::Sash::placeholder(gpui::Axis::Horizontal))
                .child(rail)
                .child(page_list_sash)
                .child(settings_sash)
        };
        // A pane too short for the narrow arrangement scrolls as a whole.
        let content = div()
            .id("scan-cleanup")
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "scanCleanup.workspaceTitle")))
            .when_some(self.scan.focus.clone(), |s, focus| s.track_focus(&focus))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(body);
        Some(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(theme.chrome)
                .child(content)
                .children(self.scan_menu_layer(cx))
                .into_any_element(),
        )
    }
}

/// What a finished cleanup says (`scanCleanupRunCoordinator.ts` `handleTerminalState`): pages in and out,
/// what was split, discarded, skipped or left out, and the source pages whose text or annotations were
/// not kept.
fn summary_text(
    summary: &Summary,
    unsaved: bool,
    strings: &crate::shell::catalog::Strings,
) -> String {
    let mut lines = vec![fill(
        strings.text("scanCleanup.summary"),
        &[
            ("input", summary.input_pages.to_string()),
            ("output", summary.output_pages.to_string()),
        ],
    )];
    if unsaved {
        lines.push(strings.text("scanCleanup.notSavedYet").to_owned());
    }
    for (key, count) in [
        ("scanCleanup.summaryDetails.spreads", summary.spreads_split),
        (
            "scanCleanup.summaryDetails.offcuts",
            summary.offcuts_discarded,
        ),
        (
            "scanCleanup.summaryDetails.blank",
            summary.blank_pages_skipped,
        ),
        (
            "scanCleanup.summaryDetails.excluded",
            summary.excluded_pages,
        ),
    ] {
        if count > 0 {
            lines.push(strings.count(key, count as usize));
        }
    }
    for (key, omission) in [
        (
            "scanCleanup.sourceTextOmitted",
            &summary.source_text_omission,
        ),
        (
            "scanCleanup.annotationsOutsideCrop",
            &summary.annotations_outside_crop,
        ),
        ("scanCleanup.flatteningSkipped", &summary.flattening_skipped),
    ] {
        let Some(omission) = omission.as_ref().filter(|o| o.count > 0) else {
            continue;
        };
        let listed = omission
            .pages
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let pages = if omission.count as usize > omission.pages.len() {
            fill(
                strings.text("scanCleanup.sourceTextOmittedMorePages"),
                &[
                    ("pages", listed),
                    (
                        "remaining",
                        (omission.count as usize - omission.pages.len()).to_string(),
                    ),
                ],
            )
        } else {
            listed
        };
        lines.push(fill(
            strings.text(key),
            &[("count", omission.count.to_string()), ("pages", pages)],
        ));
    }
    if summary.signed_source == Some(true) {
        lines.push(strings.text("pageOps.rewrittenSignatures").to_owned());
    }
    if let Some(names) = &summary.omitted_attachments {
        lines.push(strings.text("pageOps.attachmentsDamaged").to_owned());
        lines.extend(names.iter().cloned());
    }
    if summary.accessibility_tags_removed == Some(true) {
        lines.push(
            strings
                .text("scanCleanup.accessibilityTagsRemoved")
                .to_owned(),
        );
    }
    if summary.source_layers_reconstructed == Some(true) {
        lines.push(
            strings
                .text("scanCleanup.sourceLayersReconstructed")
                .to_owned(),
        );
    }
    lines.join(" ")
}

#[cfg(test)]
mod tests {
    use super::{
        controls::{ScopeValue, resolve_mixed},
        overlays::{MIN_BOX, alignment_from_normalized, clamp_split_x, zone_bounds_from_drag},
        preview::{
            PREVIEW_ZOOM_FIT, PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, clamp_preview_pan,
            clamp_preview_zoom, detail_area, detail_request_payload, detail_tile_geometry,
            detail_viewports_needed, fit_with_shared_scale, image_of, placed, zoomed_bounds,
        },
        rail::{
            SCAN_RAIL_GAP, scan_rail_displayed_pages, scan_rail_exclude_targets,
            scan_rail_row_summary,
        },
        *,
    };
    use crate::ui::tokens;
    use crate::{
        ocr::{
            chooser::Pages,
            run::{Finish, Outline},
        },
        pilot_edit::Adopted,
        scan::{
            findings,
            job::{self, Layout},
            review::{OcrOffer, PageRunState},
        },
        workspace::document::SharedDocument,
    };
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, point, size};

    const PAGE: Area = Area {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    #[test]
    fn an_edge_stays_inside_its_region_and_apart_from_its_opposite() {
        let area = Area {
            x: 0.2,
            y: 0.2,
            w: 0.5,
            h: 0.5,
        };
        let left = area.with_side(Side::Left, -0.3, PAGE);
        assert_eq!(left.x, 0.0);
        assert!((left.w - 0.7).abs() < 1e-9);
        let squeezed = area.with_side(Side::Right, 0.0, PAGE);
        assert!((squeezed.w - MIN_BOX).abs() < 1e-9);
        let half = Area {
            x: 0.5,
            y: 0.0,
            w: 0.5,
            h: 1.0,
        };
        let moved = Area {
            x: 0.6,
            y: 0.1,
            w: 0.3,
            h: 0.3,
        }
        .moved(-0.5, 2.0, half);
        assert_eq!((moved.x, moved.y), (0.5, 0.7));
    }

    #[test]
    fn the_engine_box_lands_on_the_turned_page() {
        let metadata = json!({"inputWidthPx": 1000.0, "inputHeightPx": 2000.0,
            "sourceRegion": {"xPx": 1000.0, "yPx": 0.0, "widthPx": 1000.0, "heightPx": 1000.0},
            "contentBox": {"xPx": 100.0, "yPx": 50.0, "widthPx": 800.0, "heightPx": 900.0}});
        // Turned a quarter: the 1000 × 2000 input is a 2000 × 1000 page, this output its right half.
        let (region, content) = placed(&metadata, 90).unwrap();
        assert_eq!(
            region,
            Area {
                x: 0.5,
                y: 0.0,
                w: 0.5,
                h: 1.0
            }
        );
        let content = content.unwrap();
        assert!((content.x - 0.55).abs() < 1e-9 && (content.y - 0.05).abs() < 1e-9);
        assert!((content.w - 0.4).abs() < 1e-9 && (content.h - 0.9).abs() < 1e-9);
    }

    #[test]
    fn russian_scan_omission_names_the_affected_pages() {
        use crate::shell::catalog::{Strings, language};
        let strings = Strings::new(language("ru"));
        for count in [1, 11, 21] {
            let summary = Summary {
                input_pages: 24,
                output_pages: 24,
                source_text_omission: Some(crate::scan::job::Omission {
                    count,
                    pages: vec![2],
                }),
                ..Default::default()
            };
            let line = summary_text(&summary, false, &strings);
            assert!(
                line.contains(&format!("Затронутые исходные страницы ({count}): 2")),
                "{line}"
            );
        }
    }

    #[test]
    fn summary_names_missing_files_and_explains_original_signatures() {
        let strings = crate::shell::catalog::Strings::new(0);
        let summary = Summary {
            omitted_attachments: Some(vec!["missing.csv".into()]),
            signed_source: Some(true),
            ..Default::default()
        };
        let line = summary_text(&summary, false, &strings);
        assert!(line.contains("missing.csv"));
        assert!(line.contains(strings.text("pageOps.rewrittenSignatures")));
        assert!(summary.lost_source_content());
    }

    #[test]
    fn summary_text_reports_removed_accessibility_tags() {
        let strings = crate::shell::catalog::Strings::new(0);
        let summary = Summary {
            input_pages: 4,
            output_pages: 4,
            accessibility_tags_removed: Some(true),
            ..Default::default()
        };
        let line = summary_text(&summary, false, &strings);
        assert!(
            line.contains(strings.text("scanCleanup.accessibilityTagsRemoved")),
            "expected accessibility tags notice in: {line}"
        );
        assert!(summary.lost_source_content());
    }

    #[test]
    fn summary_names_pages_kept_flat_to_preserve_annotations() {
        let strings = crate::shell::catalog::Strings::new(0);
        let summary: Summary = serde_json::from_value(serde_json::json!({
            "inputPages":6,"outputPages":6,"spreadsSplit":0,"offcutsDiscarded":0,
            "excludedPages":0,"blankPagesSkipped":0,
            "flatteningSkipped":{"count":4,"pages":[2,3,4,5]}
        }))
        .unwrap();
        let line = summary_text(&summary, false, &strings);
        assert_eq!(line.matches("2, 3, 4, 5").count(), 1, "{line}");
        assert!(line.contains("annotations"), "{line}");
        assert!(!summary.lost_source_content());
    }

    #[test]
    fn summary_text_names_pages_with_annotations_outside_the_crop() {
        let strings = crate::shell::catalog::Strings::new(0);
        let summary = Summary {
            annotations_outside_crop: Some(crate::scan::job::Omission {
                count: 2,
                pages: vec![1, 3],
            }),
            ..Default::default()
        };
        let line = summary_text(&summary, false, &strings);
        assert!(line.contains("1, 3"), "{line}");
        assert!(summary.lost_source_content());
    }

    #[test]
    fn resolve_mixed_treats_none_as_a_real_value() {
        assert_eq!(resolve_mixed(std::iter::empty::<u16>()), ScopeValue::Empty);
        assert_eq!(
            resolve_mixed([None::<OutputMode>, None]),
            ScopeValue::Uniform(None)
        );
        assert_eq!(
            resolve_mixed([None, Some(OutputMode::Color)]),
            ScopeValue::Mixed
        );
        assert_eq!(
            resolve_mixed([Some(OutputMode::Bw), None]),
            ScopeValue::Mixed
        );
        assert_eq!(resolve_mixed([90u16, 90, 90]), ScopeValue::Uniform(90));
        assert_eq!(resolve_mixed([0u16, 90]), ScopeValue::Mixed);
    }

    #[test]
    fn placement_drag_and_arrow_nudge_snap_across_the_3x3_anchor_grid() {
        assert_eq!(alignment_from_normalized(0.1, 0.1), Alignment::TopLeft);
        assert_eq!(alignment_from_normalized(0.5, 0.1), Alignment::TopCenter);
        assert_eq!(alignment_from_normalized(0.9, 0.1), Alignment::TopRight);
        assert_eq!(alignment_from_normalized(0.5, 0.5), Alignment::Center);
        assert_eq!(alignment_from_normalized(0.9, 0.9), Alignment::BottomRight);

        assert_eq!(
            nudge_alignment(Alignment::Ink, -1, 0),
            Alignment::CenterLeft
        );
        assert_eq!(nudge_alignment(Alignment::Ink, 0, -1), Alignment::TopCenter);
        assert_eq!(
            nudge_alignment(Alignment::TopLeft, -1, -1),
            Alignment::TopLeft
        );
        assert_eq!(nudge_alignment(Alignment::TopLeft, 1, 1), Alignment::Center);
        assert_eq!(
            nudge_alignment(Alignment::BottomRight, 1, 1),
            Alignment::BottomRight
        );
    }

    #[test]
    fn cutter_and_zone_drag_helpers_clamp_to_valid_page_bounds() {
        assert_eq!(clamp_split_x(0.01), findings::MANUAL_SPLIT_MIN);
        assert_eq!(clamp_split_x(0.99), findings::MANUAL_SPLIT_MAX);
        assert_eq!(clamp_split_x(0.4876), 0.488);

        let area = zone_bounds_from_drag((0.7, 0.8), (0.2, 0.3));
        assert!((area.x - 0.2).abs() < 1e-9);
        assert!((area.y - 0.3).abs() < 1e-9);
        assert!((area.w - 0.5).abs() < 1e-9);
        assert!((area.h - 0.5).abs() < 1e-9);
    }

    #[gpui::test]
    fn returning_to_shown_or_cached_preview_retires_pending_and_ignores_late_failure(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-kept-retire", cx);
        let key_a = Key {
            edits: 0,
            page: 1,
            settings: "{\"a\":1}".into(),
            records: 1,
            generation: 1,
        };
        let key_b = Key {
            edits: 0,
            page: 1,
            settings: "{\"a\":2}".into(),
            records: 1,
            generation: 1,
        };
        let key_c = Key {
            edits: 0,
            page: 2,
            settings: "{\"a\":1}".into(),
            records: 1,
            generation: 1,
        };
        let dummy = |key: &Key| {
            Arc::new(Rendered {
                source: None,
                key: key.clone(),
                original: image_of(image::RgbaImage::new(4, 4), 0),
                turned: (4, 4),
                rotation: 0,
                outputs: Vec::new(),
                detected: true,
                layout_known: true,
                layout: Default::default(),
            })
        };

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let ws = &mut viewer.scan;
                ws.set_shown_rendered(dummy(&key_a));
                ws.preview_cache
                    .insert(key_a.clone(), dummy(&key_a), 64, 1024);

                // User edits to key_b -> key_b becomes pending.
                let stop_b = crate::jobs::Stop::default();
                let cancel_b = stop_b.clone();
                ws.preview.load_staged(
                    (key_b.clone(), ws.preview_retry),
                    Some(preview::SETTLE),
                    Some(Box::new(move || cancel_b.stop())),
                    cx,
                    |v| Some(&mut v.scan.preview),
                    |_, _, _| crate::ui::kept::Stage::Cancel,
                    |(): ()| (),
                    |_, _, _, _| None,
                );
                assert!(ws.satisfy_or_keep_preview(&key_b));
                assert!(!stop_b.stopped());

                // User undoes back to shown preview key_a -> pending key_b MUST be retired!
                assert!(ws.satisfy_or_keep_preview(&key_a));
                assert!(stop_b.stopped(), "pending preview must be stopped");
                assert!(!ws.preview.is_waiting(), "pending preview must be cleared");

                // Late failure from retired key_b MUST NOT land or replace good shown preview!
                assert!(!ws.preview.land(
                    (key_b.clone(), ws.preview_retry),
                    ScanPreview {
                        rendered: ws.shown_rendered().cloned(),
                        error: Some(("native".into(), "scanCleanup.errors.nativeFailure")),
                    },
                ));
                assert!(ws.shown_error(1, Some(1), 0).is_none());
                assert_eq!(ws.shown_rendered().map(|s| &s.key), Some(&key_a));

                // Now navigate to page 2 (pending) and return to cached page 1:
                let stop_c = crate::jobs::Stop::default();
                let cancel_c = stop_c.clone();
                ws.set_shown_rendered(dummy(&key_c));
                ws.preview.load_staged(
                    (key_b.clone(), ws.preview_retry),
                    Some(preview::SETTLE),
                    Some(Box::new(move || cancel_c.stop())),
                    cx,
                    |v| Some(&mut v.scan.preview),
                    |_, _, _| crate::ui::kept::Stage::Cancel,
                    |(): ()| (),
                    |_, _, _, _| None,
                );
                assert!(ws.satisfy_or_keep_preview(&key_a));
                assert!(stop_c.stopped(), "returning to cached page retires pending");
                assert_eq!(ws.shown_rendered().map(|s| &s.key), Some(&key_a));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lru_cache_evicts_oldest_and_drops_stale_generations() {
        let mut cache = LruCache::new();
        cache.insert((1u64, 1u32), "p1", 10, 20);
        cache.insert((1u64, 2u32), "p2", 10, 20);
        assert_eq!(cache.get(&(1, 1)), Some("p1")); // promotes (1, 1)
        cache.insert((1u64, 3u32), "p3", 10, 20); // evicts (1, 2)
        assert_eq!(cache.get(&(1, 2)), None);
        assert_eq!(cache.get(&(1, 1)), Some("p1"));
        // Asking for a page again counts it once.
        cache.insert((1u64, 3u32), "p3", 10, 20);
        assert_eq!(cache.get(&(1, 1)), Some("p1"));
        // A page over the limit replaces all others and still stays itself.
        cache.insert((1u64, 4u32), "p4", 30, 20);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.get(&(1, 4)), Some("p4"));
        cache.retain(|(gen_, _)| *gen_ == 2);
        assert_eq!(cache.get(&(1, 4)), None);
    }

    #[test]
    fn an_unturned_preview_shares_the_cached_original() {
        let key = Key {
            edits: 0,
            page: 1,
            settings: String::new(),
            records: 0,
            generation: 0,
        };
        let mut page = image::RgbaImage::new(3, 2);
        page.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        let raw = image_of(page.clone(), 0);
        let build = |degrees: u16| {
            let turned =
                preview::resolve_turned_original(&mut Vec::new(), Some(&raw), degrees).unwrap();
            Rendered::from_turned_parts(
                key.clone(),
                turned,
                degrees,
                &json!({"rotationDegrees": degrees}),
                Vec::new(),
                true,
            )
        };
        assert!(Arc::ptr_eq(&build(0).original, &raw));
        for degrees in [90, 180, 270] {
            let turned = build(degrees);
            let expected = image_of(page.clone(), degrees);
            assert_eq!(turned.original.size(0), expected.size(0));
            assert_eq!(turned.original.as_bytes(0), expected.as_bytes(0));
            assert_eq!(turned.bytes(), 3 * 2 * 4);
        }
    }

    #[gpui::test]
    fn a_hidden_scan_tab_keeps_only_the_shown_preview(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, _| {
            let key = Key {
                edits: 0,
                page: 1,
                settings: String::new(),
                records: 0,
                generation: 0,
            };
            let raw = image_of(image::RgbaImage::new(4, 4), 0);
            let shown = Arc::new(Rendered::from_turned_parts(
                key.clone(),
                raw.clone(),
                0,
                &json!({}),
                Vec::new(),
                true,
            ));
            viewer.scan.set_shown_rendered(shown.clone());
            viewer
                .scan
                .preview_cache
                .insert(key, shown.clone(), 64, 1024);

            viewer.set_pane_visible(false);

            assert!(viewer.scan.preview_cache.entries.is_empty());
            assert!(Arc::ptr_eq(viewer.scan.shown_rendered().unwrap(), &shown));
        });
    }

    #[test]
    fn preview_zoom_clamps_pan_and_requests_detail_by_device_pixels() {
        assert_eq!(clamp_preview_zoom(0.05), PREVIEW_ZOOM_MIN);
        assert_eq!(clamp_preview_zoom(0.75), 0.75);
        assert_eq!(clamp_preview_zoom(100.0), PREVIEW_ZOOM_MAX);
        assert_eq!(clamp_preview_pan(0.5, (1.0, -1.0)), (0.0, 0.0));
        assert_eq!(clamp_preview_pan(1.0, (1.0, -1.0)), (0.0, 0.0));
        assert_eq!(clamp_preview_pan(2.0, (2.0, -2.0)), (0.5, -0.5));

        let fitted = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(600.)));
        let half = zoomed_bounds(fitted, 0.5, (0.0, 0.0));
        assert_eq!(
            half,
            Bounds::new(point(px(200.), px(200.)), size(px(200.), px(300.)))
        );

        let shown = Shown {
            half: Half::Full,
            image: image_of(image::RgbaImage::new(600, 900), 0),
            canvas_size: (600.0, 900.0),
            mode: OutputMode::Bw,
            region: Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            content: None,
            canvas_content: Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            fold_clip: (0.0, 0.0),
            margin_geometry: None,
        };
        let stage = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(800.)));
        let sheet = Bounds::new(point(px(150.), px(25.)), size(px(500.), px(750.)));
        let outputs = [shown];
        let bounds = [(Half::Full, sheet)];

        // At scale 1, 500x750 device px fits inside 600x900 intrinsic px: no detail needed.
        assert!(detail_viewports_needed(stage, 1.0, &outputs, &bounds).is_empty());

        // At scale 2 (even at Fit!), 1000x1500 device px exceeds 600x900 intrinsic px: detail requested.
        let at_2x = detail_viewports_needed(stage, 2.0, &outputs, &bounds);
        assert_eq!(at_2x.len(), 1);
        assert_eq!(at_2x[0].0, Half::Full);
        assert_eq!(at_2x[0].1, (0, 0, 64, 64));

        // Zoomed in past the stage: requests only the visible clipped slice.
        let zoomed_sheet = Bounds::new(point(px(-200.), px(-200.)), size(px(1200.), px(1200.)));
        let zoomed = detail_viewports_needed(stage, 1.0, &outputs, &[(Half::Full, zoomed_sheet)]);
        assert_eq!(zoomed.len(), 1);
        let (x64, y64, w64, h64) = zoomed[0].1;
        assert!(x64 > 0 && y64 > 0 && w64 < 64 && h64 < 64);

        // R2.3: centered 400% two-half spread requests distinct per-half inner strips and skips
        // any half that is completely offscreen.
        let make_half = |half| Shown {
            half,
            image: image_of(image::RgbaImage::new(375, 500), 0),
            canvas_size: (375.0, 500.0),
            mode: OutputMode::Grayscale,
            region: Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            content: None,
            canvas_content: Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            fold_clip: (0.0, 0.0),
            margin_geometry: None,
        };
        let spread = [make_half(Half::Left), make_half(Half::Right)];
        let spread_stage = Bounds::new(point(px(0.), px(0.)), size(px(750.), px(500.)));
        let (_, _, zoomed_halves) = preview::fit_cleaned_spread(
            spread_stage,
            &[(375.0, 500.0), (375.0, 500.0)],
            4.0,
            (0.0, 0.0),
        );
        let spread_detail = detail_viewports_needed(
            spread_stage,
            1.0,
            &spread,
            &[
                (Half::Left, zoomed_halves[0]),
                (Half::Right, zoomed_halves[1]),
            ],
        );
        assert_eq!(spread_detail.len(), 2);
        let left_q = spread_detail.iter().find(|d| d.0 == Half::Left).unwrap().1;
        let right_q = spread_detail.iter().find(|d| d.0 == Half::Right).unwrap().1;
        assert!(
            left_q.0 >= 44 && left_q.0 + left_q.2 == 64,
            "left half must request its inner right strip, got {left_q:?}"
        );
        assert!(
            right_q.0 == 0 && right_q.2 <= 20,
            "right half must request its inner left strip, got {right_q:?}"
        );
        // Panned far left so right half is completely offscreen: only left half is requested.
        let offscreen = detail_viewports_needed(
            spread_stage,
            1.0,
            &spread,
            &[
                (
                    Half::Left,
                    Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(1000.))),
                ),
                (
                    Half::Right,
                    Bounds::new(point(px(1200.), px(0.)), size(px(1000.), px(1000.))),
                ),
            ],
        );
        assert_eq!(offscreen.len(), 1);
        assert_eq!(offscreen[0].0, Half::Left);
    }

    #[test]
    fn scan_rail_displayed_pages_shows_only_outstanding_findings() {
        assert_eq!(
            scan_rail_displayed_pages(5, &[2, 4], false),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(scan_rail_displayed_pages(5, &[2, 4], true), vec![2, 4]);
        // Out-of-range flagged pages are ignored.
        assert_eq!(scan_rail_displayed_pages(3, &[0, 2, 9], true), vec![2]);
    }

    #[test]
    fn scan_rail_exclude_targets_selected_pages() {
        let selected = BTreeSet::from([2u32, 4u32]);
        assert_eq!(scan_rail_exclude_targets(2, &selected), vec![2, 4]);
        assert_eq!(scan_rail_exclude_targets(3, &selected), vec![3]);
        assert_eq!(scan_rail_exclude_targets(2, &BTreeSet::from([2])), vec![2]);
    }

    #[test]
    fn scan_rail_row_summary_reflects_excluded_detecting_lossless_and_rotation() {
        let strings = crate::shell::catalog::Strings::default();
        let mut options = Options::default();
        let mut own = PageOverride::default();
        let record = job::PageRecord {
            page: 1,
            layout: Layout::Spread,
            confidence: 0.95,
            recommended: Some(OutputMode::Bw),
            reason: None,
            rotation: 0,
            content: Default::default(),
            cut: Some(0.5),
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
            alternate_view: false,
        };
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                Some(&record),
                PageRunState::Idle,
                false,
                &strings
            ),
            "Spread · B&W"
        );
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                Some(&record),
                PageRunState::Idle,
                true,
                &strings
            ),
            "Spread · B&W · Changed"
        );
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                None,
                PageRunState::Detecting,
                false,
                &strings
            ),
            "Checking…"
        );
        own.rotation_degrees = 90;
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                Some(&record),
                PageRunState::Idle,
                false,
                &strings
            ),
            "Spread · B&W · 90°"
        );
        options.preserve_original_quality = true;
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                Some(&record),
                PageRunState::Idle,
                false,
                &strings
            ),
            "Spread · 90°"
        );
        own.excluded = true;
        assert_eq!(
            scan_rail_row_summary(
                &options,
                &own,
                Some(&record),
                PageRunState::Idle,
                true,
                &strings
            ),
            "Excluded"
        );
    }

    #[test]
    fn scan_rail_label_height_fits_two_text_lines_without_clipping() {
        // Two text_xs lines (~18 px each with Noto Sans descenders) plus top padding need >= 40 px
        // so the summary line ("Einzelseite · S/W", "Page simple · N&B", "Одна · Ч/Б") is never clipped.
        for scale in [0.8_f32, 1.0, 1.25, 1.5] {
            let rail = ScanRail {
                label_height: ScanRail::label_height_at(184. * scale, scale),
                ..Default::default()
            };
            let label_allowance = rail.row_total_height(100.0) - 100.0;
            // German “Einzelseite · Grau” needs another line on the compact strip.
            assert!(ScanRail::label_height_at(88. * scale, scale) >= 60. * scale.max(1.));
            assert!(
                label_allowance >= 42.0 * f64::from(scale.max(1.0)),
                "scan rail label allowance={label_allowance} clips the second label line at {scale}"
            );
        }
        const {
            assert!(SCAN_RAIL_GAP >= 12.0);
        }
    }

    #[gpui::test]
    fn document_cleanup_requires_an_included_source_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-included", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                assert!(viewer.scan_scope(cx).pages > 0);
                let before = viewer.page;
                assert!(!viewer.agent_go_to_page(2, cx));
                assert_eq!(viewer.page, before);
                let total = viewer.scan_page_count();
                viewer.scan_edit(
                    |options| {
                        options.edit_pages(1..=total, |page| page.excluded = true);
                    },
                    cx,
                );
                assert_eq!(viewer.scan_scope(cx).pages, 0);
                viewer.scan_edit(
                    |options| {
                        options.page_overrides.clear();
                        options.page_override_defaults.excluded = true;
                        options.edit_page(total + 1, |page| page.excluded = false);
                    },
                    cx,
                );
                assert_eq!(viewer.scan_scope(cx).pages, 0);
                viewer.scan_toggle_excluded(1, cx);
                assert!(viewer.scan_scope(cx).pages > 0);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cleanup_waits_for_the_saved_choices_and_say_so(cx: &mut gpui::TestAppContext) {
        use crate::scan::review::LoadState;
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-loading", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(2400.)));
        cx.simulate_accessibility_activation();
        for tab in [SettingsTab::Document, SettingsTab::Page] {
            for (state, held) in [
                (LoadState::Loading, true),
                (LoadState::Loaded, false),
                (LoadState::Loading, true),
                (LoadState::Failed, false),
            ] {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.settings_tab = tab;
                        viewer.scan.refused = None;
                        viewer
                            .shared()
                            .unwrap()
                            .clone()
                            .update(cx, |document, _| document.scan.load_state = state);
                        cx.notify();
                    });
                });
                crate::viewport::NO_LOADING_INDICATORS.set(true);
                cx.refresh().unwrap();
                cx.run_until_parked();
                let says_so = |cx: &mut gpui::VisualTestContext| {
                    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
                    tree.contains("Loading settings")
                };
                assert!(!says_so(cx), "{state:?}: a quick load shows no words");
                let button = cx.debug_bounds("scan-cleanup").unwrap();
                cx.simulate_click(button.center(), gpui::Modifiers::none());
                let pressed = cx.read(|cx| view.read(cx).scan.refused.is_some());
                assert_eq!(pressed, !held, "{state:?}: the button waits from the start");
                crate::viewport::NO_LOADING_INDICATORS.set(false);
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.refused = None;
                        viewer
                            .scan_choices_loading
                            .force_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
                        cx.notify();
                    });
                });
                cx.refresh().unwrap();
                cx.run_until_parked();
                assert_eq!(says_so(cx), held, "{state:?}");
                let button = cx.debug_bounds("scan-cleanup").unwrap();
                cx.simulate_click(button.center(), gpui::Modifiers::none());
                // The sample cannot be cleaned, so a press that gets through is refused.
                let pressed = cx.read(|cx| view.read(cx).scan.refused.is_some());
                assert_eq!(pressed, !held, "{state:?}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn turns_cuts_and_boxes_wait_for_the_saved_choices_and_say_so(cx: &mut gpui::TestAppContext) {
        use crate::scan::review::LoadState;
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-held-tools", cx);
        // Only a session with a profile has saved choices to wait for.
        crate::viewport::tab::tests::install(cx, Some(dir.join("profile")), None);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(2400.)));
        cx.run_until_parked();
        for (state, held) in [
            (LoadState::Loading, true),
            (LoadState::Loaded, false),
            (LoadState::Loading, true),
            (LoadState::Failed, false),
        ] {
            for (tab, control) in [
                (SettingsTab::Document, "scan-doc-rotation-1"),
                (SettingsTab::Page, "scan-page-rotation-seg-1"),
            ] {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.settings_tab = tab;
                        viewer.scan.advanced_open = true;
                        viewer.scan.preview_view_mode = PreviewViewMode::Original;
                        viewer.shared().unwrap().clone().update(cx, |document, _| {
                            document.scan.options = Options::default();
                            document.scan.load_state = state;
                        });
                        cx.notify();
                    });
                });
                cx.refresh().unwrap();
                cx.run_until_parked();
                let wait = cx.read(|cx| view.read(cx).scan_geometry_wait(cx));
                assert_eq!(wait.as_deref(), held.then_some("Loading settings…"));

                let turn = cx.debug_bounds(control).unwrap();
                cx.simulate_click(turn.center(), gpui::Modifiers::none());
                let turned = cx.read(|cx| view.read(cx).scan_options(cx).page(1).rotation_degrees);
                assert_eq!(turned, if held { 0 } else { 90 }, "{control} {state:?}");
            }

            // A pull at the spread cutter of the original.
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.shared().unwrap().clone().update(cx, |document, _| {
                        document.scan.options = Options::default();
                        document
                            .scan
                            .options
                            .edit_page(1, |page| page.layout_override = PageLayout::Spread);
                        document.scan.load_state = state;
                    });
                    viewer.scan.image = Some(Bounds::new(
                        point(px(100.), px(50.)),
                        size(px(400.), px(300.)),
                    ));
                    viewer.scan.preview_ui.stage_bounds = None;
                    let press = gpui::MouseDownEvent {
                        position: point(px(300.), px(150.)),
                        button: MouseButton::Left,
                        ..Default::default()
                    };
                    assert_eq!(viewer.scan_press(&press, cx), !held, "{state:?}");
                    assert_eq!(viewer.scan.cutter_drag.take().is_some(), !held, "{state:?}");
                });
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn narrow_panes_keep_the_preview_and_every_command_on_screen(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase};
        // Detection runs on a real thread, which the test scheduler refuses.
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-narrow", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        for locale in ["de", "ru"] {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>().active.strings =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
                window.refresh();
            });
            for (width, height) in [(480., 320.), (600., 800.), (1024., 684.)] {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.settings_tab = SettingsTab::Document;
                        cx.notify();
                    });
                });
                cx.simulate_resize(size(px(width), px(height)));
                cx.run_until_parked();
                for id in [
                    "scan-back",
                    "scan-split-view",
                    "scan-zoomout",
                    "scan-zoomreset",
                    "scan-zoomin",
                    "scan-cleanup",
                    "scan-status",
                ] {
                    let Some(bounds) = cx.debug_bounds(id) else {
                        assert_eq!(id, "scan-status", "{id} is missing");
                        continue;
                    };
                    assert!(
                        bounds.left() >= px(0.) && bounds.right() <= px(width),
                        "{locale} {width}: {id} {bounds:?}"
                    );
                }
                let preview = cx.debug_bounds("scan-preview").unwrap();
                assert!(
                    preview.right() <= px(width) && preview.size.width >= px(300.),
                    "{locale} {width}: preview {preview:?}"
                );
                if width < NARROW_PANE {
                    let settings = cx.debug_bounds("scan-settings").unwrap();
                    let available = preview.size.height + settings.size.height;
                    let expected = (available * 0.4).max(px(NARROW_PREVIEW_HEIGHT));
                    assert_eq!(settings.top(), preview.bottom());
                    assert!(
                        (preview.size.height - expected).abs() <= px(1.0),
                        "{locale} {width}×{height}: preview {preview:?}, settings {settings:?}"
                    );
                }
                // The one button stays in sight in the single top row without scrolling.
                let toolbar = cx.debug_bounds("scan-toolbar").unwrap();
                let button = cx.debug_bounds("scan-cleanup").unwrap();
                assert!(
                    button.top() >= toolbar.top()
                        && button.bottom() <= toolbar.bottom()
                        && toolbar.bottom() <= px(height),
                    "{locale} {width}×{height}: button {button:?}, toolbar {toolbar:?}"
                );
                // The Page tab keeps its own cleanup command under Advanced.
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.settings_tab = SettingsTab::Page;
                        viewer.scan.advanced_open = true;
                        cx.notify();
                    });
                });
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let clean_page = cx
                    .debug_bounds("scan-cleanuppage")
                    .expect("scan-cleanuppage on Page tab");
                assert!(
                    clean_page.left() >= px(0.) && clean_page.right() <= px(width),
                    "{locale} {width}: scan-cleanuppage {clean_page:?}"
                );
            }
        }
        // The shortest window scrolls to the preview, and the button stays where it is.
        cx.simulate_resize(size(px(480.), px(320.)));
        cx.run_until_parked();
        let visible = |bounds: Bounds<Pixels>| bounds.top() < px(320.) && bounds.bottom() > px(0.);
        let button = cx.debug_bounds("scan-cleanup").unwrap();
        assert!(button.top() >= px(0.) && button.bottom() <= px(320.));
        let mut seen_preview = false;
        for _ in 0..8 {
            assert_eq!(cx.debug_bounds("scan-cleanup").unwrap(), button);
            seen_preview |= visible(cx.debug_bounds("scan-preview").unwrap());
            cx.simulate_event(ScrollEvent {
                position: point(px(300.), px(200.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
        }
        assert!(seen_preview);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn desktop_three_column_layout_and_all_nine_locales_stay_within_bounds(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-9locales", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();

        // Stable 3-column order: thumbnails (left) | preview (center) | settings (right).
        let pages = cx.debug_bounds("scan-pages-rail").expect("pages rail");
        let preview = cx.debug_bounds("scan-preview").expect("preview");
        let settings = cx.debug_bounds("scan-settings").expect("settings");
        assert!(
            pages.right() <= preview.left() && preview.right() <= settings.left(),
            "expected thumbnails | preview | settings, got pages={pages:?} preview={preview:?} settings={settings:?}"
        );

        // Verify all 9 locales keep toolbar and settings controls within window bounds.
        for locale in ["en", "de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"] {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>().active.strings =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
                window.refresh();
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            for id in [
                "scan-back",
                "scan-cleanup",
                "scan-zoomout",
                "scan-zoomreset",
                "scan-zoomin",
                "scan-pages-rail",
                "scan-preview",
                "scan-settings",
            ] {
                let bounds = cx
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("{locale}: {id} missing"));
                assert!(
                    bounds.left() >= px(0.) && bounds.right() <= px(1280.),
                    "{locale}: {id} overflowed {bounds:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn moved_scan_tab_keeps_its_selection_and_preview_mode(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::{PAGE, test_options, uneditable_tab};

        let (dir, view, cx) = uneditable_tab("scan-transfer-position", cx);
        let moved = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.page = 3;
                viewer.scan.selected.replace(BTreeSet::from([2, 3]));
                viewer.scan.anchor = Some(2);
                viewer.scan.scope = EditScope::Selected;
                viewer.scan.settings_tab = SettingsTab::Page;
                viewer.scan_set_preview_view_mode(PreviewViewMode::Cleaned, cx);
                assert_eq!(viewer.page, 1);
            });
            let mut seed = view.read(cx).snapshot(cx).expect("movable scan tab");
            // A real reader answers on its own thread, which this test does not wait for.
            let readers = cx
                .global::<crate::workspace::session::Session>()
                .readers
                .clone();
            seed.initial = Some(Ok(
                readers.inert_pdf_pages(dir.join("sample.pdf"), vec![PAGE; 4])
            ));
            cx.new(|cx| Viewer::tab(test_options(), seed, window, cx))
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = moved.read(cx);
            assert!(viewer.scan.open);
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.scan.page, 3);
            assert_eq!(viewer.scan.selected, BTreeSet::from([2, 3]));
            assert_eq!(viewer.scan.anchor, Some(2));
            assert_eq!(viewer.scan.scope, EditScope::Selected);
            assert_eq!(viewer.scan.settings_tab, SettingsTab::Page);
            assert_eq!(viewer.scan.preview_view_mode, PreviewViewMode::Cleaned);
            assert!(!viewer.scan.auto_switch_to_cleaned);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn interactive_tabs_compare_zoom_and_advanced_disclosure_work_without_shift(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-ui-interactions", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 1. Settings tab switching via click on SegmentedControl::tabs() without panel shift.
        let settings_before = cx.debug_bounds("scan-settings").unwrap();
        let page_tab = cx.debug_bounds("scan-settings-tabs-1").unwrap();
        let doc_tab = cx.debug_bounds("scan-settings-tabs-0").unwrap();
        cx.simulate_click(page_tab.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.scan.settings_tab),
            SettingsTab::Page
        );
        assert_eq!(cx.debug_bounds("scan-settings").unwrap(), settings_before);

        cx.simulate_click(doc_tab.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.scan.settings_tab),
            SettingsTab::Document
        );

        // 2. Preview compare toggle (Original | Cleaned) and zoom buttons without header shift.
        let zoom_in = cx.debug_bounds("scan-zoomin").unwrap();
        let zoom_reset = cx.debug_bounds("scan-zoomreset").unwrap();
        let orig_seg = cx.debug_bounds("scan-preview-view-mode-0").unwrap();
        cx.simulate_click(orig_seg.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.scan.preview_view_mode),
            PreviewViewMode::Original
        );

        cx.simulate_click(zoom_in.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!((view.read_with(cx, |v, _| v.scan.zoom) - 1.25).abs() < 0.01);
        assert_eq!(cx.debug_bounds("scan-zoomreset").unwrap(), zoom_reset);

        cx.simulate_click(zoom_reset.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!((view.read_with(cx, |v, _| v.scan.zoom) - 1.0).abs() < 0.01);
        assert_eq!(cx.debug_bounds("scan-zoomreset").unwrap(), zoom_reset);

        // 3. Scroll the settings panel until Advanced is visible, then expand without shifting it.
        for _ in 0..8 {
            let adv = cx.debug_bounds("scan-advanced-trigger").unwrap();
            if adv.bottom() < px(780.) {
                break;
            }
            cx.simulate_event(gpui::ScrollEvent {
                position: settings_before.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-120.))),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let adv_trigger = cx.debug_bounds("scan-advanced-trigger").unwrap();
        assert!(
            adv_trigger.bottom() < px(800.),
            "Advanced trigger did not scroll into view: {adv_trigger:?}"
        );
        cx.simulate_click(adv_trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(cx, |v, _| v.scan.advanced_open));
        assert_eq!(
            cx.debug_bounds("scan-advanced-trigger").unwrap(),
            adv_trigger
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_whole_page_detail_render_covers_the_page() {
        // What the engine returns for a page with a manual zone.
        let whole = json!({"outputWidthPx": 900, "outputHeightPx": 1200});
        assert_eq!(
            detail_area(&whole),
            Some(Area {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0
            })
        );
        let tile = json!({"outputWidthPx": 900, "outputHeightPx": 1200,
            "renderRegion": {"xPx": 225, "yPx": 300, "widthPx": 450, "heightPx": 600}});
        assert_eq!(
            detail_area(&tile),
            Some(Area {
                x: 0.25,
                y: 0.25,
                w: 0.5,
                h: 0.5
            })
        );
    }

    #[test]
    fn fit_with_shared_scale_aligns_spread_halves_to_one_scale() {
        let slot_left = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(800.)));
        let slot_right = Bounds::new(point(px(408.), px(0.)), size(px(400.), px(800.)));
        let canvases = [(900.0_f32, 1500.0_f32), (1000.0_f32, 1500.0_f32)];
        let left = fit_with_shared_scale(slot_left, canvases[0].0, canvases[0].1, &canvases);
        let right = fit_with_shared_scale(slot_right, canvases[1].0, canvases[1].1, &canvases);
        // Shared scale is min(400/900, 800/1500, 400/1000, 800/1500) = 0.4,
        // so both equal-height halves render at 600px tall and align vertically.
        assert!((f32::from(left.size.height) - 600.0).abs() < 0.01);
        assert!((f32::from(right.size.height) - 600.0).abs() < 0.01);
        assert!((f32::from(left.origin.y) - f32::from(right.origin.y)).abs() < 0.01);
        assert!((f32::from(left.size.width) - 360.0).abs() < 0.01);
        assert!((f32::from(right.size.width) - 400.0).abs() < 0.01);

        // Unequal canvas heights preserve their true ratio instead of stretching the shorter half.
        let unequal = [(800.0_f32, 1200.0_f32), (800.0_f32, 1500.0_f32)];
        let a = fit_with_shared_scale(slot_left, unequal[0].0, unequal[0].1, &unequal);
        let b = fit_with_shared_scale(slot_right, unequal[1].0, unequal[1].1, &unequal);
        let ratio = f32::from(a.size.height) / f32::from(b.size.height);
        assert!((ratio - 0.8).abs() < 0.001, "ratio={ratio}");
    }

    #[test]
    fn detail_tile_geometry_aligns_to_matched_canvas_and_clips_to_fold() {
        let metadata = json!({
            "half": "right",
            "outputMode": "bw",
            "inputWidthPx": 1600,
            "inputHeightPx": 1000,
            "sourceRegion": {"xPx": 800, "yPx": 0, "widthPx": 800, "heightPx": 1000},
            "outputWidthPx": 800,
            "outputHeightPx": 1000,
            "intrinsicRasterWidthPx": 800,
            "intrinsicRasterHeightPx": 1000,
            "canvasWidthPx": 600,
            "canvasHeightPx": 800,
            "matchedCanvasContentWidthPx": 500,
            "matchedCanvasContentHeightPx": 700,
            "placementOffsetXPx": 50,
            "placementOffsetYPx": 40,
            "matchedCanvasIntrinsicOverflowLeftPx": 20,
            "matchedCanvasIntrinsicOverflowTopPx": 10,
            "foldClipLeftPx": 25,
            "foldClipRightPx": 50,
        });
        let raw = image_of(image::RgbaImage::new(1600, 1000), 0);
        let out_img = image::RgbaImage::from_pixel(800, 1000, image::Rgba([255, 255, 255, 255]));
        let rendered = Rendered::from_turned_parts(
            Key {
                edits: 0,
                page: 1,
                settings: String::new(),
                records: 0,
                generation: 0,
            },
            raw.clone(),
            0,
            &json!({"rotationDegrees": 0}),
            vec![job::PreviewOutput {
                metadata,
                image: out_img,
            }],
            true,
        );
        let shown = &rendered.outputs[0];
        // Base image keeps the engine's intrinsic 800x1000 pixels (not pre-shrunk to 600x800 canvas).
        let raw_px = shown.image.size(0);
        assert_eq!((raw_px.width.0, raw_px.height.0), (800, 1000));
        assert_eq!(shown.canvas_size, (600.0, 800.0));
        // Left = 50 - 20 = 30 on 600 canvas (0.05); top = 40 - 10 = 30 on 800 canvas (0.0375).
        assert!((shown.canvas_content.x - 30.0 / 600.0).abs() < 1e-6);
        assert!((shown.canvas_content.y - 30.0 / 800.0).abs() < 1e-6);
        assert!((shown.canvas_content.w - 500.0 / 600.0).abs() < 1e-6);
        assert!((shown.canvas_content.h - 700.0 / 800.0).abs() < 1e-6);
        assert!((shown.fold_clip.0 - 25.0 / 500.0).abs() < 1e-6);
        assert!((shown.fold_clip.1 - 50.0 / 500.0).abs() < 1e-6);

        let fitted = Bounds::new(point(px(100.), px(50.)), size(px(600.), px(800.)));
        let region = Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
        let (tile, clip) =
            detail_tile_geometry(fitted, shown.canvas_content, shown.fold_clip, region);
        // Placed tile sits at (100 + 30, 50 + 30) with size (500, 700).
        assert!((f32::from(tile.origin.x) - 130.0).abs() < 0.01);
        assert!((f32::from(tile.origin.y) - 80.0).abs() < 0.01);
        assert!((f32::from(tile.size.width) - 500.0).abs() < 0.01);
        assert!((f32::from(tile.size.height) - 700.0).abs() < 0.01);
        // Fold clip trims 25px on left (130+25=155) and 50px on right (130+500-50=580 -> width 425).
        assert!((f32::from(clip.origin.x) - 155.0).abs() < 0.01);
        assert!((f32::from(clip.size.width) - 425.0).abs() < 0.01);
        assert!((f32::from(clip.origin.y) - 50.0).abs() < 0.01);
        assert!((f32::from(clip.size.height) - 800.0).abs() < 0.01);
    }

    #[gpui::test]
    fn manual_crop_intersected_with_narrowed_spread_half_drags_without_panicking(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-crop-clamp", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                // Manual crop drawn when the left spread half was 0.0..0.5, then cut line moved
                // left so the half narrowed to 0.0..0.3.
                let narrowed_left = Area {
                    x: 0.0,
                    y: 0.0,
                    w: 0.3,
                    h: 1.0,
                };
                let narrowed_right = Area {
                    x: 0.7,
                    y: 0.0,
                    w: 0.3,
                    h: 1.0,
                };
                let shown = Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation: 0,
                    },
                    original: image_of(image::RgbaImage::new(4, 4), 0),
                    turned: (4, 4),
                    rotation: 0,
                    outputs: vec![
                        Shown {
                            half: Half::Left,
                            image: image_of(image::RgbaImage::new(4, 4), 0),
                            canvas_size: (4.0, 4.0),
                            mode: OutputMode::Bw,
                            region: narrowed_left,
                            content: None,
                            canvas_content: Area {
                                x: 0.0,
                                y: 0.0,
                                w: 1.0,
                                h: 1.0,
                            },
                            fold_clip: (0.0, 0.0),
                            margin_geometry: None,
                        },
                        Shown {
                            half: Half::Right,
                            image: image_of(image::RgbaImage::new(4, 4), 0),
                            canvas_size: (4.0, 4.0),
                            mode: OutputMode::Bw,
                            region: narrowed_right,
                            content: None,
                            canvas_content: Area {
                                x: 0.0,
                                y: 0.0,
                                w: 1.0,
                                h: 1.0,
                            },
                            fold_clip: (0.0, 0.0),
                            margin_geometry: None,
                        },
                    ],
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                };
                let mut page_override = PageOverride::default();
                page_override.manual_content_boxes.set(
                    Half::Left,
                    Some(Rect {
                        rotation_degrees: 0,
                        x_normalized: 0.02,
                        y_normalized: 0.1,
                        width_normalized: 0.45,
                        height_normalized: 0.8,
                    }),
                );
                page_override.manual_content_boxes.set(
                    Half::Right,
                    Some(Rect {
                        rotation_degrees: 0,
                        x_normalized: 0.0,
                        y_normalized: 0.1,
                        width_normalized: 0.45,
                        height_normalized: 0.8,
                    }),
                );

                let left_box = viewer
                    .scan_box(&shown, &shown.outputs[0], &page_override)
                    .expect("left box");
                assert!(left_box.x >= narrowed_left.x);
                assert!(left_box.x + left_box.w <= narrowed_left.x + narrowed_left.w + 1e-9);
                assert!(left_box.w <= narrowed_left.w + 1e-9);
                let moved_left = left_box.moved(0.25, -0.05, narrowed_left);
                assert!(moved_left.x >= narrowed_left.x);
                assert!(moved_left.x + moved_left.w <= narrowed_left.x + narrowed_left.w + 1e-9);

                // Full-width clamped box on a non-zero-origin right half must also move without
                // floating-point clamp panics.
                let right_box = viewer
                    .scan_box(&shown, &shown.outputs[1], &page_override)
                    .expect("right box");
                assert!((right_box.w - narrowed_right.w).abs() < 1e-9);
                let moved_right = right_box.moved(-0.1, 0.05, narrowed_right);
                assert!(moved_right.x >= narrowed_right.x - 1e-9);
                assert!(
                    moved_right.x + moved_right.w <= narrowed_right.x + narrowed_right.w + 1e-9
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn shift_click_under_needs_review_uses_current_page_when_anchor_is_hidden(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-shift-filtered", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                // Flag pages 2 and 4 with a conflict so "Needs review" displays [2, 4].
                let page_record = |page: u32, conflict: bool| job::PageRecord {
                    page,
                    layout: Layout::Single,
                    confidence: if conflict { 0.4 } else { 0.95 },
                    recommended: Some(OutputMode::Bw),
                    reason: None,
                    rotation: 0,
                    content: Default::default(),
                    cut: None,
                    conflict,
                    cohort_conflict: None,
                    decision_basis: None,
                    text_axis_sideways: false,
                    suggested_keep_half: None,
                    alternate_view: false,
                };
                let pages = vec![
                    page_record(1, false),
                    page_record(2, true),
                    page_record(3, false),
                    page_record(4, true),
                ];
                let shared = viewer.shared().cloned().expect("shared document");
                shared.update(cx, |document, _| {
                    let basis = job::Basis {
                        input: dir.join("sample.pdf"),
                        generation: document.generation,
                        file_revision: None,
                        copy_of: None,
                    };
                    let detection = document.scan.options.detection_signature();
                    let serial = document.scan.begin(basis.clone(), 4).serial;
                    assert!(document.scan.settle(
                        serial,
                        Ok(job::Records::for_test(&dir, basis, detection, pages))
                    ));
                });

                // Anchor is on page 1 (hidden under Needs review), current page is 2.
                viewer.scan.rail.needs_review_only = true;
                viewer.scan.page = 2;
                viewer.scan.anchor = Some(1);
                viewer.scan.selected.replace(BTreeSet::from([2]));

                let (displayed, _) = viewer.scan_rail_displayed(cx);
                assert_eq!(displayed, vec![2, 4]);

                viewer.scan_select_page(
                    4,
                    Modifiers {
                        shift: true,
                        ..Modifiers::default()
                    },
                    cx,
                );
                assert_eq!(viewer.scan.selected, BTreeSet::from([2, 4]));
                assert_eq!(viewer.scan.anchor, Some(2));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn plain_click_on_cleaned_page_does_not_commit_placement_until_dragged(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-placement-click", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_output_painted(
                    Half::Full,
                    Bounds::new(point(px(100.), px(100.)), size(px(300.), px(400.))),
                );

                // Plain click at the top-left corner must not commit TopLeft.
                let press = MouseDownEvent {
                    position: point(px(110.), px(110.)),
                    button: MouseButton::Left,
                    ..Default::default()
                };
                viewer.scan_placement_press(Half::Full, &press, cx);
                viewer.scan_placement_release(&MouseUpEvent::default(), window, cx);
                assert_eq!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .placement_overrides
                        .get(Half::Full),
                    None
                );

                // Tiny sub-threshold jitter must also leave placement untouched.
                viewer.scan_placement_press(Half::Full, &press, cx);
                viewer.scan_placement_move(
                    &MouseMoveEvent {
                        position: point(px(112.), px(111.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                );
                viewer.scan_placement_release(&MouseUpEvent::default(), window, cx);
                assert_eq!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .placement_overrides
                        .get(Half::Full),
                    None
                );

                // A real drag past the threshold commits the target alignment on release.
                viewer.scan_placement_press(Half::Full, &press, cx);
                viewer.scan_placement_move(
                    &MouseMoveEvent {
                        position: point(px(380.), px(480.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                );
                viewer.scan_placement_release(&MouseUpEvent::default(), window, cx);
                assert_eq!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .placement_overrides
                        .get(Half::Full),
                    Some(&Alignment::BottomRight)
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn choosing_a_thumbnail_retires_the_previous_cutter_before_repaint(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-thumbnail-cutter", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_edit(
                    |o| {
                        for page in [1, 2] {
                            o.edit_page(page, |p| p.layout_override = PageLayout::Spread);
                        }
                    },
                    cx,
                );
                viewer.scan.image = Some(Bounds::new(
                    point(px(100.), px(50.)),
                    size(px(400.), px(300.)),
                ));
                let press = MouseDownEvent {
                    position: point(px(300.), px(150.)),
                    button: MouseButton::Left,
                    ..Default::default()
                };
                assert!(viewer.scan_press(&press, cx));
                viewer.scan_move(
                    &MouseMoveEvent {
                        position: point(px(320.), px(150.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                );
                viewer.scan_select_page(2, Modifiers::default(), cx);
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert_eq!(viewer.scan.page, 2);
                assert!(!viewer.scan_press(&press, cx));
                for page in [1, 2] {
                    assert_eq!(viewer.scan_options(cx).page(page).manual_split, None);
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cutter_press_under_4px_records_nothing_in_original_and_cleaned_views(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-cutter-threshold", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_edit(
                    |o| o.edit_page(1, |p| p.layout_override = PageLayout::Spread),
                    cx,
                );
                // Set up painted Original geometry (400px wide, cutter at x = 200).
                let orig_bounds = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(300.)));
                viewer.scan.image = Some(orig_bounds);

                // Original view: press 3px off-center + 2px jitter (< 4px) records nothing.
                let press_orig = MouseDownEvent {
                    position: point(px(303.), px(150.)),
                    button: MouseButton::Left,
                    ..Default::default()
                };
                assert!(viewer.scan_press(&press_orig, cx));
                viewer.scan_move(
                    &MouseMoveEvent {
                        position: point(px(305.), px(150.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                );
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert_eq!(viewer.scan_options(cx).page(1).manual_split, None);

                // Original view: >= 4px drag commits manual_split.
                assert!(viewer.scan_press(&press_orig, cx));
                viewer.scan_move(
                    &MouseMoveEvent {
                        position: point(px(323.), px(150.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                );
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                let split = viewer
                    .scan_options(cx)
                    .page(1)
                    .manual_split
                    .expect("drag >= 4px records manual_split in Original view");
                assert!((split.x_normalized - 0.55).abs() < 0.002);

                // Reset and test Cleaned view.
                viewer.scan_edit(|o| o.edit_page(1, |p| p.manual_split = None), cx);
                let left_sheet = Bounds::new(point(px(100.), px(50.)), size(px(190.), px(300.)));
                let right_sheet = Bounds::new(point(px(310.), px(50.)), size(px(190.), px(300.)));
                viewer.scan.preview_ui.stage_bounds = Some(orig_bounds);
                viewer.scan.preview_ui.cleaned_cutter =
                    overlays::CutterLine::for_cleaned_spread(left_sheet, right_sheet, None);

                let press_clean = MouseDownEvent {
                    position: point(px(301.), px(150.)),
                    button: MouseButton::Left,
                    ..Default::default()
                };
                assert!(viewer.scan_cleaned_cutter_press(&press_clean, cx));
                assert!(viewer.scan_cleaned_cutter_move(
                    &MouseMoveEvent {
                        position: point(px(304.), px(150.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                ));
                assert!(viewer.scan_cleaned_cutter_release(cx));
                assert_eq!(viewer.scan_options(cx).page(1).manual_split, None);

                assert!(viewer.scan_cleaned_cutter_press(&press_clean, cx));
                assert!(viewer.scan_cleaned_cutter_move(
                    &MouseMoveEvent {
                        position: point(px(281.), px(150.)),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    cx,
                ));
                assert!(viewer.scan_cleaned_cutter_release(cx));
                let split = viewer
                    .scan_options(cx)
                    .page(1)
                    .manual_split
                    .expect("drag >= 4px records manual_split in Cleaned view");
                assert!((split.x_normalized - 0.45).abs() < 0.002);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cleaned_spread_has_separate_sheets_and_divider_stays_within_sheet_and_stage() {
        let stage = Bounds::new(point(px(20.), px(40.)), size(px(800.), px(600.)));
        let sizes = [(500.0_f32, 700.0_f32), (500.0_f32, 700.0_f32)];
        let (_, union, halves) = preview::fit_cleaned_spread(stage, &sizes, 1.0, (0.0, 0.0));
        assert_eq!(halves.len(), 2);
        let (left, right) = (halves[0], halves[1]);
        assert!(
            right.left() - left.right() >= px(16.0),
            "spread halves must be separate sheets with a gap: left={left:?}, right={right:?}"
        );
        let line = overlays::CutterLine::for_cleaned_spread(left, right, None)
            .expect("divider line for 2-half spread");
        assert!(
            line.x > left.right() && line.x < right.left(),
            "divider must stand inside the gap: x={:?}, left.right={:?}, right.left={:?}",
            line.x,
            left.right(),
            right.left()
        );
        assert_eq!(line.top, union.top());
        assert_eq!(line.bottom, union.bottom());
        assert!(line.top >= stage.top() && line.bottom <= stage.bottom());

        // Zero overhang: hit_test rejects points just above or below the sheet edges.
        assert!(line.hit_test(stage, point(line.x, line.top + px(1.0))));
        assert!(!line.hit_test(stage, point(line.x, line.top - px(1.0))));
        assert!(!line.hit_test(stage, point(line.x, line.bottom + px(1.0))));

        // Zoomed in past stage edges: clipped_to keeps the divider strictly inside the stage.
        let (_, _, zoomed_halves) = preview::fit_cleaned_spread(stage, &sizes, 2.0, (0.0, 0.0));
        let zoomed_line =
            overlays::CutterLine::for_cleaned_spread(zoomed_halves[0], zoomed_halves[1], None)
                .unwrap();
        let (clipped_top, clipped_bottom) = zoomed_line.clipped_to(stage).unwrap();
        assert!(clipped_top >= stage.top() && clipped_bottom <= stage.bottom());
        assert!(!zoomed_line.hit_test(stage, point(zoomed_line.x, stage.bottom() + px(2.0))));

        // Original view uses the same CutterLine contract with zero overhang.
        let orig = Bounds::new(point(px(100.), px(60.)), size(px(500.), px(400.)));
        let orig_line = overlays::CutterLine::for_original(orig, 0.5).unwrap();
        assert_eq!(orig_line.top, orig.top());
        assert_eq!(orig_line.bottom, orig.bottom());
        assert!(!orig_line.hit_test(stage, point(orig_line.x, orig.bottom() + px(2.0))));
    }

    #[gpui::test]
    fn detail_request_does_not_repeat_for_the_same_view(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-detail-dedup", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let key = Key {
                    edits: 0,
                    page: 1,
                    settings: String::new(),
                    records: 0,
                    generation: 0,
                };
                let shown = Arc::new(Rendered {
                    source: None,
                    key: key.clone(),
                    original: image_of(image::RgbaImage::new(800, 1000), 0),
                    turned: (800, 1000),
                    rotation: 0,
                    outputs: vec![Shown {
                        half: Half::Full,
                        image: image_of(image::RgbaImage::new(600, 900), 0),
                        canvas_size: (600.0, 900.0),
                        mode: OutputMode::Bw,
                        region: Area {
                            x: 0.0,
                            y: 0.0,
                            w: 1.0,
                            h: 1.0,
                        },
                        content: None,
                        canvas_content: Area {
                            x: 0.0,
                            y: 0.0,
                            w: 1.0,
                            h: 1.0,
                        },
                        fold_clip: (0.0, 0.0),
                        margin_geometry: None,
                    }],
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                });
                viewer.scan.set_shown_rendered(shown);
                viewer.scan.preview_view_mode = PreviewViewMode::Cleaned;
                let stage = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(800.)));
                let sheet = Bounds::new(point(px(150.), px(25.)), size(px(500.), px(750.)));
                viewer.scan.preview_ui.stage_bounds = Some(stage);
                viewer.scan.preview_ui.stage_scale_factor = 2.0;
                viewer.scan.output_bounds = vec![(Half::Full, sheet)];

                // First call schedules one detail request at Fit on scale 2.
                viewer.scan_refresh_detail(cx);
                let first_key = viewer
                    .scan
                    .detail
                    .wanted_key()
                    .expect("detail request scheduled at scale 2")
                    .clone();
                assert_eq!(first_key.viewports, vec![(Half::Full, (0, 0, 64, 64))]);

                // Second call for the exact same view must not cancel or repeat it.
                viewer.scan_refresh_detail(cx);
                assert_eq!(viewer.scan.detail.wanted_key(), Some(&first_key));

                // Once shown for that key, refreshing again must not schedule another request.
                viewer
                    .scan
                    .detail
                    .set_ready(first_key.clone(), Some(Vec::new()));
                viewer.scan_refresh_detail(cx);
                assert!(!viewer.scan.detail.is_waiting());

                // At scale 1 (500x750 <= 600x900), detail tiles are no longer needed and clear.
                viewer.scan.preview_ui.stage_scale_factor = 1.0;
                viewer.scan_refresh_detail(cx);
                assert!(!viewer.scan.detail.is_waiting());
                assert!(viewer.scan.detail.shown().is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn minus_zooms_out_from_fit_down_to_25_percent_and_reset_returns_to_fit(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-zoom-below-fit", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!((view.read_with(cx, |v, _| v.scan.zoom) - PREVIEW_ZOOM_FIT).abs() < 0.001);
        let zoom_out = cx.debug_bounds("scan-zoomout").unwrap();
        let zoom_reset = cx.debug_bounds("scan-zoomreset").unwrap();

        let mut expected = PREVIEW_ZOOM_FIT;
        for _ in 0..12 {
            expected = step_preview_zoom(expected, -1);
            cx.simulate_click(zoom_out.center(), Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                (view.read_with(cx, |v, _| v.scan.zoom) - expected).abs() < 0.001,
                "expected zoom {expected}, got {}",
                view.read_with(cx, |v, _| v.scan.zoom)
            );
        }
        assert!((view.read_with(cx, |v, _| v.scan.zoom) - PREVIEW_ZOOM_MIN).abs() < 0.001);
        cx.simulate_click(zoom_reset.center(), Modifiers::none());
        cx.run_until_parked();
        assert!((view.read_with(cx, |v, _| v.scan.zoom) - PREVIEW_ZOOM_FIT).abs() < 0.001);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn detail_request_payload_includes_known_output_mode_for_mixed_pages() {
        let make_rendered = |mode: OutputMode| Rendered {
            source: None,
            key: Key {
                edits: 0,
                page: 1,
                settings: String::new(),
                records: 0,
                generation: 0,
            },
            original: image_of(image::RgbaImage::new(600, 600), 0),
            turned: (600, 600),
            rotation: 0,
            outputs: vec![Shown {
                half: Half::Full,
                image: image_of(image::RgbaImage::new(300, 300), 0),
                canvas_size: (300.0, 300.0),
                mode,
                region: Area {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                },
                content: None,
                canvas_content: Area {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                },
                fold_clip: (0.0, 0.0),
                margin_geometry: None,
            }],
            detected: true,
            layout_known: true,
            layout: Default::default(),
        };
        let needed = [(
            Half::Full,
            (24, 24, 16, 16),
            Area {
                x: 0.375,
                y: 0.375,
                w: 0.25,
                h: 0.25,
            },
        )];
        let mut mixed_opts = Options::default();
        mixed_opts.edit_page(1, |p| p.output_mode_override = Some(OutputMode::Mixed));
        let req_override = detail_request_payload(
            &make_rendered(OutputMode::Mixed),
            &mixed_opts,
            None,
            &needed,
        );
        assert_eq!(req_override["outputMode"], "mixed");
        assert!(req_override["viewports"]["full"].is_object());

        // Auto mode with a Mixed rendered output also sends outputMode = "mixed".
        let req_auto = detail_request_payload(
            &make_rendered(OutputMode::Mixed),
            &Options::default(),
            Some(OutputMode::Bw),
            &needed,
        );
        assert_eq!(req_auto["outputMode"], "mixed");

        // Regular B&W sends "bw".
        let req_bw = detail_request_payload(
            &make_rendered(OutputMode::Bw),
            &Options::default(),
            Some(OutputMode::Bw),
            &needed,
        );
        assert_eq!(req_bw["outputMode"], "bw");
    }

    #[gpui::test]
    fn trackpad_zoom_uses_real_delta_and_letterboxed_pan_tracks_pointer_1_to_1(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{ScrollDelta, ScrollEvent, TouchPhase};

        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-zoom-pan-ratio", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);

                // A2: twelve 1-pixel trackpad packets with platform modifier must zoom modestly
                // (~105%), never slamming straight to 400%.
                let packet = ScrollEvent {
                    position: point(px(300.), px(300.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(1.0))),
                    modifiers: Modifiers {
                        platform: true,
                        ..Default::default()
                    },
                    touch_phase: TouchPhase::Moved,
                    ..Default::default()
                };
                for _ in 0..12 {
                    viewer.scan_scroll(&packet, cx);
                }
                assert!(
                    viewer.scan.zoom > 1.03 && viewer.scan.zoom < 1.08,
                    "12x 1px packets should zoom gently, got {}",
                    viewer.scan.zoom
                );

                // A3 / R2.7: letterboxed 200x600 fitted sheet inside a 600x600 stage at 2x zoom:
                // dragging 50 px horizontally must shift the drawn sheet by 50 px (1:1).
                let stage = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
                let fitted = preview::fit(stage, 200.0, 600.0);
                assert!((f32::from(fitted.size.width) - 200.0).abs() < 0.01);
                viewer.scan_set_zoom(2.0, cx);
                viewer.scan.preview_ui.stage_bounds = Some(stage);
                viewer.scan.preview_ui.fitted = Some(fitted);

                let before = zoomed_bounds(fitted, viewer.scan.zoom, viewer.scan.pan);
                viewer.scan_start_pan(point(px(300.), px(300.)), cx);
                assert!(viewer.scan_move_pan(point(px(350.), px(300.)), cx));
                let after = zoomed_bounds(fitted, viewer.scan.zoom, viewer.scan.pan);
                let moved_x = f32::from(after.origin.x - before.origin.x);
                assert!(
                    (moved_x - 50.0).abs() < 0.5,
                    "expected 50px pointer drag to move sheet 50px, moved {moved_x}px"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_zoom_wheel_keeps_the_point_of_the_preview_under_the_pointer(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{ScrollDelta, ScrollEvent};
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-zoom-pointer", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let stage = Bounds::new(point(px(50.), px(20.)), size(px(900.), px(600.)));
                let fitted = preview::fit(stage, 400.0, 600.0);
                viewer.scan.preview_ui.stage_bounds = Some(stage);
                viewer.scan.preview_ui.fitted = Some(fitted);
                let sheet =
                    |viewer: &Viewer| zoomed_bounds(fitted, viewer.scan.zoom, viewer.scan.pan);
                // Smaller than fitted, where the normal place is always the middle.
                viewer.scan_set_zoom(0.3, cx);
                let small = sheet(viewer);
                let corner = |sheet: Bounds<gpui::Pixels>| {
                    sheet.origin + point(sheet.size.width * 0.9, sheet.size.height * 0.1)
                };
                let at = corner(small);
                let spin = |viewer: &mut Viewer, dy: f32, zoom: bool, cx: &mut Context<Viewer>| {
                    let event = ScrollEvent {
                        position: at,
                        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                        modifiers: Modifiers {
                            platform: zoom && cfg!(target_os = "macos"),
                            control: zoom && !cfg!(target_os = "macos"),
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    viewer.scan_scroll(&event, cx);
                };
                for dy in [40.; 10].into_iter().chain([-40.; 10]) {
                    spin(viewer, dy, true, cx);
                    let off = corner(sheet(viewer)) - at;
                    assert!(
                        f32::from(off.x).abs() < 0.5 && f32::from(off.y).abs() < 0.5,
                        "at {} the point moved {off:?}",
                        viewer.scan.zoom
                    );
                }
                let back = sheet(viewer).origin - small.origin;
                assert!(f32::from(back.x).abs() < 0.5 && f32::from(back.y).abs() < 0.5);

                // Panning uses the slack up, evenly.
                for _ in 0..4 {
                    spin(viewer, 40., true, cx);
                }
                assert!(viewer.scan.zoom < 1.0 && viewer.scan.pan.1 > 0.01);
                let mut last = viewer.scan.pan.1;
                for _ in 0..200 {
                    spin(viewer, -5., false, cx);
                    let step = (last - viewer.scan.pan.1) * f32::from(fitted.size.height);
                    assert!((-0.01..=5.01).contains(&step), "{step}");
                    last = viewer.scan.pan.1;
                }
                assert_eq!(last, 0.0);
                viewer.scan_set_zoom(PREVIEW_ZOOM_FIT, cx);
                assert_eq!(viewer.scan.pan, (0.0, 0.0));
                assert_eq!(sheet(viewer), fitted);

                // Unlike a double-click, zooming out with the wheel cannot add new slack.
                spin(viewer, -40., true, cx);
                assert!(viewer.scan.zoom < PREVIEW_ZOOM_FIT);
                let offset = sheet(viewer).center() - fitted.center();
                assert!(f32::from(offset.x).abs() < 0.01 && f32::from(offset.y).abs() < 0.01);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn widening_scan_page_rail_keeps_visible_pages_in_view(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-rail-width-anchor", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                // Give the document 20 portrait pages so the rail overflows.
                if let Some(doc) = viewer.document.as_mut() {
                    doc.pages = vec![
                        crate::layout::PageBox {
                            view_box: [0., 0., 595., 842.],
                            rotation: 0,
                            user_unit: 1.0,
                        };
                        20
                    ];
                }
                viewer.toggle_scan(window, cx);
                let narrow = Bounds::new(point(px(0.), px(0.)), size(px(180.), px(500.)));
                viewer.prepare_scan_rail(narrow, 1.0, cx);

                // Scroll to page 12 at the top of the rail (away from current page 1).
                let (_, page12_top, _) = viewer
                    .scan
                    .rail
                    .tops
                    .iter()
                    .copied()
                    .find(|&(p, _, _)| p == 12)
                    .unwrap();
                viewer.scan.rail.scroll = page12_top as f32;
                viewer.prepare_scan_rail(narrow, 1.0, cx);
                assert_eq!(
                    viewer
                        .scan
                        .rail
                        .items
                        .iter()
                        .find(|it| it.visible)
                        .map(|it| it.page),
                    Some(12)
                );

                // Widen the rail: page 12 must stay anchored at the top instead of jumping back.
                let wide = Bounds::new(point(px(0.), px(0.)), size(px(360.), px(500.)));
                viewer.prepare_scan_rail(wide, 1.0, cx);
                let first_visible = viewer
                    .scan
                    .rail
                    .items
                    .iter()
                    .find(|it| it.visible)
                    .map(|it| it.page);
                assert_eq!(
                    first_visible,
                    Some(12),
                    "widening rail jumped away from page 12 to {first_visible:?}"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn leaving_and_reopening_scan_cleanup_keeps_hand_changes_and_undo(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-reopen-undo", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan_edit(
                    |o| {
                        o.edit_page(1, |p| {
                            p.manual_split = Some(crate::scan::settings::Split {
                                x_normalized: 0.46,
                                rotation_degrees: 0,
                            });
                        })
                    },
                    cx,
                );
                assert!(viewer.scan_history_available(cx).0);

                // Leave Scan Cleanup and reopen it while the file stays open in its tab.
                viewer.close_scan(window, cx);
                assert!(!viewer.scan_open());
                viewer.toggle_scan(window, cx);
                assert!(viewer.scan_open());
                assert_eq!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .manual_split
                        .map(|s| s.x_normalized),
                    Some(0.46)
                );
                assert!(
                    viewer.scan_history_available(cx).0,
                    "Undo must keep working after leaving and reopening Scan Cleanup"
                );
                let key = |chord| gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse(chord).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                let undo = if cfg!(target_os = "macos") {
                    "cmd-z"
                } else {
                    "ctrl-z"
                };
                for other in ["ctrl-alt-z", "cmd-alt-z", "ctrl-cmd-z"] {
                    viewer.scan_key(&key(other), window, cx);
                    assert!(
                        viewer.scan_options(cx).page(1).manual_split.is_some(),
                        "{other}"
                    );
                }
                assert!(viewer.scan_key(&key(undo), window, cx));
                assert_eq!(viewer.scan_options(cx).page(1).manual_split, None);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_toolbar_and_both_page_filters_are_visible(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-header-align", cx);
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("scan-preview-header").is_none(),
            "second preview header row must be removed"
        );
        assert!(
            cx.debug_bounds("scan-foot").is_none(),
            "settings panel footer must be removed"
        );
        let toolbar = cx
            .debug_bounds("scan-toolbar")
            .expect("scan-toolbar bounds");
        assert!(
            (f32::from(toolbar.size.height) - crate::viewport::TOOLBAR).abs() < 1.0,
            "expected scan-toolbar height {}, got {}",
            crate::viewport::TOOLBAR,
            f32::from(toolbar.size.height)
        );
        assert!(
            cx.debug_bounds("scan-pages-header").is_some(),
            "scan-pages-header bounds"
        );
        assert!(
            cx.debug_bounds("scan-stage-controls").is_some(),
            "floating scan-stage-controls bounds"
        );

        assert!(cx.debug_bounds("scan-page-filter-0").is_some());
        assert!(cx.debug_bounds("scan-page-filter-1").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_crop_drag_on_the_original_writes_the_box_and_a_click_in_it_does_not(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-original-crop-drag", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let img = preview::image_of(image::RgbaImage::new(200, 300), 0);
                let fitted = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(600.)));
                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation: 0,
                    },
                    original: img.clone(),
                    turned: (200, 300),
                    rotation: 0,
                    outputs: vec![Shown {
                        half: Half::Full,
                        image: img,
                        canvas_size: (400.0, 600.0),
                        mode: OutputMode::Bw,
                        region: Area {
                            x: 0.0,
                            y: 0.0,
                            w: 1.0,
                            h: 1.0,
                        },
                        content: Some(Area {
                            x: 0.1,
                            y: 0.1,
                            w: 0.8,
                            h: 0.8,
                        }),
                        canvas_content: Area {
                            x: 0.1,
                            y: 0.1,
                            w: 0.8,
                            h: 0.8,
                        },
                        fold_clip: (0.0, 0.0),
                        margin_geometry: None,
                    }],
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                viewer.scan.image = Some(fitted);

                // The box is painted at x = 100 + 40 = 140..460, y = 50 + 60 = 110..590 in the
                // default output mode too. 32 px of the 400 px page are 0.08.
                let press = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(140.), px(350.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.scan_press(&press, cx));
                viewer.scan_move(
                    &gpui::MouseMoveEvent {
                        position: point(px(141.), px(350.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    cx,
                );
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .manual_content_boxes
                        .get(Half::Full)
                        .is_none()
                );
                assert!(viewer.scan_press(&press, cx));
                let move_ev = gpui::MouseMoveEvent {
                    position: point(px(172.), px(350.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: gpui::Modifiers::none(),
                };
                viewer.scan_move(&move_ev, cx);
                // Escape ends only the drag: Scan Cleanup stays open and nothing is written.
                let escape = gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(viewer.scan_key(&escape, window, cx));
                assert!(viewer.scan_open());
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .manual_content_boxes
                        .get(Half::Full)
                        .is_none()
                );

                assert!(viewer.scan_press(&press, cx));
                // A refit during the gesture must not change what 32 pixels meant at the press.
                viewer.scan.image = Some(Bounds::new(fitted.origin, size(px(800.), px(1200.))));
                let move_ev = gpui::MouseMoveEvent {
                    position: point(px(172.), px(350.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: gpui::Modifiers::none(),
                };
                viewer.scan_move(&move_ev, cx);
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                viewer.scan.image = Some(fitted);

                let page1 = viewer.scan_options(cx).page(1);
                let manual = page1
                    .manual_content_boxes
                    .get(Half::Full)
                    .expect("expected manual crop box after the edge drag");
                assert!(
                    (manual.x_normalized - 0.18).abs() < 1e-3,
                    "expected left edge ~0.18, got {}",
                    manual.x_normalized
                );
                assert!(
                    (manual.width_normalized - 0.72).abs() < 1e-3,
                    "expected width ~0.72, got {}",
                    manual.width_normalized
                );
                assert_eq!(
                    page1.placement_overrides.get(Half::Full),
                    None,
                    "dragging a crop edge must not alter placement"
                );

                // Inside the box a click changes nothing and a real drag moves the box whole.
                let interior = gpui::MouseDownEvent {
                    position: point(px(300.), px(350.)),
                    ..press.clone()
                };
                let to = |x| gpui::MouseMoveEvent {
                    position: point(px(x), px(350.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: gpui::Modifiers::none(),
                };
                let left = |viewer: &Viewer, cx: &App| {
                    let boxes = viewer.scan_options(cx).page(1).manual_content_boxes;
                    boxes.get(Half::Full).unwrap().x_normalized
                };
                assert!(viewer.scan_press(&interior, cx));
                viewer.scan_move(&to(302.), cx);
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert!((left(viewer, cx) - 0.18).abs() < 1e-3);
                assert!(viewer.scan_press(&interior, cx));
                viewer.scan_move(&to(280.), cx);
                viewer.scan_release(&MouseUpEvent::default(), window, cx);
                assert!((left(viewer, cx) - 0.13).abs() < 1e-3);

                // Double-click there zooms and a zoomed page pans. The box stays as it is.
                let second = gpui::MouseDownEvent {
                    click_count: 2,
                    ..interior.clone()
                };
                assert!(!viewer.scan_press(&second, cx));
                viewer.scan.zoom = 2.0;
                assert!(!viewer.scan_press(&interior, cx));
                viewer.scan.zoom = PREVIEW_ZOOM_FIT;

                // Without the crop, and while zones are drawn, no box is shown or grabbed.
                viewer.scan_edit(|options| options.crop = false, cx);
                assert!(!viewer.scan_press(&press, cx));
                viewer.scan_edit(|options| options.crop = true, cx);
                viewer.scan.zone_editing = true;
                assert!(!viewer.scan_press(&press, cx));
                assert!(viewer.scan.drag.is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Tabs until the control named `label` has the keyboard.
    #[track_caller]
    fn tab_to(label: &str, cx: &mut gpui::VisualTestContext) {
        tab_to_role(label, None, cx);
    }

    #[track_caller]
    fn tab_to_role(label: &str, role: Option<&str>, cx: &mut gpui::VisualTestContext) {
        let mut reached = BTreeSet::new();
        for _ in 0..200 {
            let name = cx.update(|window, cx| {
                window.focus_next(cx);
                window.draw(cx).clear(cx);
                let tree = window.debug_a11y_tree_json().unwrap();
                let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let focus = tree["gpui_focus"].as_str()?;
                let aria = &tree["nodes"][focus]["aria"];
                if role.is_some_and(|r| aria["role"] != r) {
                    return None;
                }
                Some(aria["label"].as_str()?.to_owned())
            });
            cx.run_until_parked();
            if name.as_deref() == Some(label) {
                return;
            }
            reached.extend(name);
        }
        panic!("Tab does not reach {label:?}, only {reached:?}");
    }

    #[gpui::test]
    fn scan_keyboard_selects_sparse_pages_and_extends_in_display_order(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-key-rail", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    crate::layout::PageBox {
                        view_box: [0., 0., 595., 842.],
                        rotation: 0,
                        user_unit: 1.
                    };
                    10
                ];
                viewer.toggle_scan(window, cx);
            });
        });
        cx.run_until_parked();
        let title = cx.read(|cx| text(cx, "scanCleanup.pages.title"));
        tab_to_role(&title, Some("List"), cx);
        cx.simulate_keystrokes("down space down down space down down down space");
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                assert_eq!(v.scan_scope_pages(), vec![2, 4, 7]);
                assert_eq!(v.scan.page, 7);
                assert!(!v.scan_options(cx).page(7).excluded);
                v.scan.rail.needs_review_only = true;
                assert_eq!(v.scan_rail_displayed(cx).0, vec![2, 4, 7]);
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("up shift-up");
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(v.scan.page, 2);
            assert_eq!(v.scan_scope_pages(), vec![2, 4]);
        });
        cx.simulate_keystrokes("space");
        cx.read(|cx| assert_eq!(view.read(cx).scan.selected, BTreeSet::from([4])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_keyboard_adds_and_cancels_zones_on_the_visible_page(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-key-zones", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |v, cx| {
                v.toggle_scan(window, cx);
                v.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation: 0,
                    },
                    original: image_of(image::RgbaImage::new(200, 300), 0),
                    turned: (200, 300),
                    rotation: 0,
                    outputs: vec![],
                    detected: true,
                    layout_known: true,
                    layout: (LayoutMode::Auto, PageLayout::Auto, None),
                }));
                v.scan.preview_view_mode = PreviewViewMode::Original;
                v.scan.zone_editing = true;
                v.scan.zone_mode = ZoneToolMode::Picture;
                cx.notify();
            });
        });
        cx.run_until_parked();
        let editor = cx.read(|cx| text(cx, "scanCleanup.zones.editorLabel"));
        let zones = |cx: &gpui::VisualTestContext| {
            cx.read(|cx| view.read(cx).scan_options(cx).page(1).manual_zones)
        };
        tab_to(&editor, cx);
        cx.simulate_keystrokes("enter");
        let (x, y, w, h) = zones(cx).picture[0].polygon.bounds().unwrap();
        for (actual, expected) in [(x, 0.375), (y, 0.375), (w, 0.25), (h, 0.25)] {
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
        cx.simulate_keystrokes("escape");
        assert!(zones(cx).picture.is_empty());
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                assert!(v.scan_open());
                v.scan_set_zoom(3., cx);
            })
        });
        cx.run_until_parked();
        let picture = cx.read(|cx| text(cx, "scanCleanup.zones.picture"));
        tab_to(&picture, cx);
        cx.simulate_keystrokes("right");
        tab_to(&editor, cx);
        cx.simulate_keystrokes("enter");
        let (x, y, w, h) = zones(cx).fill[0].bounds().unwrap();
        assert!((MIN_BOX..0.25).contains(&h) && w <= 0.25);
        cx.simulate_keystrokes("right escape");
        let moved = zones(cx).fill[0].bounds().unwrap();
        assert!((moved.0 - x - 0.01).abs() < 1e-6 && moved.1 == y);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zones_the_cut_the_content_box_and_the_placement_follow_the_arrow_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-keys", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1440.), px(900.)));
        let half = |half, x: f64| Shown {
            half,
            image: preview::image_of(image::RgbaImage::new(100, 300), 0),
            canvas_size: (100.0, 300.0),
            mode: OutputMode::Bw,
            region: Area {
                x,
                y: 0.0,
                w: 0.5,
                h: 1.0,
            },
            content: Some(Area {
                x: x + 0.05,
                y: 0.1,
                w: 0.4,
                h: 0.8,
            }),
            canvas_content: Area {
                x: 0.1,
                y: 0.1,
                w: 0.8,
                h: 0.8,
            },
            fold_clip: (0.0, 0.0),
            margin_geometry: None,
        };
        let show_spread = |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
            let split = viewer.scan_options(cx).page(1).manual_split;
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    edits: 0,
                    page: 1,
                    settings: String::new(),
                    records: 0,
                    generation: 0,
                },
                original: preview::image_of(image::RgbaImage::new(200, 300), 0),
                turned: (200, 300),
                rotation: 0,
                outputs: vec![half(Half::Left, 0.0), half(Half::Right, 0.5)],
                detected: true,
                layout_known: true,
                layout: (LayoutMode::Auto, PageLayout::Auto, split),
            }));
        };
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                show_spread(viewer, cx);
                viewer.scan.preview_view_mode = PreviewViewMode::Original;
                viewer.scan.zone_editing = true;
                viewer.scan.zone_mode = ZoneToolMode::Picture;
                viewer.scan_edit(
                    |o| {
                        o.crop = true;
                        o.edit_page(1, |p| {
                            p.manual_zones
                                .picture
                                .push(crate::scan::settings::PictureZone {
                                    polygon: crate::scan::settings::ZonePolygon::rectangle(
                                        0.2, 0.2, 0.4, 0.4, 0,
                                    ),
                                    layer: PictureZoneLayer::Painter2,
                                });
                        });
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let name = |key, values: &[(&str, &'static str)], cx: &gpui::VisualTestContext| {
            cx.read(|cx| {
                let values: Vec<_> = values
                    .iter()
                    .map(|(name, key)| (*name, text(cx, key)))
                    .collect();
                fill(&text(cx, key), &values)
            })
        };
        let page =
            |cx: &gpui::VisualTestContext| cx.read(|cx| view.read(cx).scan_options(cx).page(1));
        let near = |is: f64, want: f64| assert!((is - want).abs() < 1e-6, "{is} is not {want}");

        // A zone moves whole, then by a corner. Shift takes the longer step.
        let zone = name(
            "scanCleanup.zones.zoneLabel",
            &[("kind", "scanCleanup.zones.picture")],
            cx,
        )
        .replace("{number}", "1");
        tab_to(&zone, cx);
        cx.simulate_keystrokes("right shift-down");
        let corner = name(
            "scanCleanup.zones.resizeHandle",
            &[("direction", "scanCleanup.zones.corners.se")],
            cx,
        );
        tab_to(&corner, cx);
        cx.simulate_keystrokes("left");
        let bounds = page(cx).manual_zones.picture[0].polygon.bounds().unwrap();
        near(bounds.0, 0.21);
        near(bounds.1, 0.25);
        near(bounds.2, 0.39);
        near(bounds.3, 0.4);

        // Undo works from a handle; Delete removes the zone and leaves the keyboard here.
        cx.simulate_keystrokes("secondary-z");
        near(
            page(cx).manual_zones.picture[0].polygon.bounds().unwrap().2,
            0.4,
        );
        cx.simulate_keystrokes("delete");
        assert!(page(cx).manual_zones.picture.is_empty());
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.scan_open() && viewer.scan_focused(window));
        });

        let cutter = name("scanCleanup.preview.cutter", &[], cx);
        tab_to(&cutter, cx);
        cx.simulate_keystrokes("right shift-left");
        near(page(cx).manual_split.unwrap().x_normalized, 0.46);

        // Escape gives the keyboard back to the workspace and does not close it.
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.scan_open() && viewer.scan_focused(window));
        });

        // The content box belongs to the source page, in the default output mode too.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.zone_editing = false;
                show_spread(viewer, cx);
            })
        });
        cx.run_until_parked();
        let left = "scanCleanup.preview.outputHalf.left";
        // The right edge of the left page moves by 1% of that page's width.
        let edge = name(
            "scanCleanup.preview.resizeContent",
            &[
                ("half", left),
                ("direction", "scanCleanup.preview.resizeDirections.e"),
            ],
            cx,
        );
        tab_to(&edge, cx);
        cx.simulate_keystrokes("right down");
        let area = *page(cx).manual_content_boxes.get(Half::Left).unwrap();
        near(area.width_normalized, 0.405);
        near(area.height_normalized, 0.8);

        // On the cleaned pages the cut goes the way it moves on screen, also right to left.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.preview_view_mode = PreviewViewMode::Cleaned;
                viewer.scan_edit(
                    |o| o.reading_order = crate::scan::settings::ReadingOrder::Rtl,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        tab_to(&cutter, cx);
        cx.simulate_keystrokes("right");
        near(page(cx).manual_split.unwrap().x_normalized, 0.45);
        let offered = cx.read(|cx| {
            let handles = &view.read(cx).scan.handles;
            handles.iter().filter(|handle| handle.is_box()).count()
        });
        assert_eq!(offered, 0, "the result has no crop handles");

        let placement = name("scanCleanup.preview.placement", &[("half", left)], cx);
        tab_to(&placement, cx);
        cx.simulate_keystrokes("up");
        assert!(page(cx).placement_overrides.get(Half::Left).is_some());

        // A zoomed preview scrolls to the handle that gets the keyboard.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.preview_view_mode = PreviewViewMode::Original;
                show_spread(viewer, cx);
                viewer.scan_set_zoom(4.0, cx);
            });
        });
        cx.run_until_parked();
        let corner_in_view = |cx: &gpui::VisualTestContext| {
            cx.read(|cx| {
                let scan = &view.read(cx).scan;
                let sheet = scan.image?;
                let corner = point(
                    sheet.left() + sheet.size.width * 0.05,
                    sheet.top() + sheet.size.height * 0.1,
                );
                Some(scan.preview_ui.stage_bounds?.contains(&corner))
            })
        };
        assert_eq!(corner_in_view(cx), Some(false));
        let corner = name(
            "scanCleanup.preview.resizeContent",
            &[
                ("half", left),
                ("direction", "scanCleanup.preview.resizeDirections.nw"),
            ],
            cx,
        );
        tab_to(&corner, cx);
        assert_eq!(corner_in_view(cx), Some(true));

        // It also scrolls after a handle the arrow keys move.
        for _ in 0..8 {
            cx.simulate_keystrokes("shift-down");
            cx.run_until_parked();
            let area = *page(cx).manual_content_boxes.get(Half::Left).unwrap();
            cx.read(|cx| {
                let scan = &view.read(cx).scan;
                let sheet = scan.image.unwrap();
                let corner = point(
                    sheet.left() + sheet.size.width * area.x_normalized as f32,
                    sheet.top() + sheet.size.height * area.y_normalized as f32,
                );
                let stage = scan.preview_ui.stage_bounds.unwrap();
                assert!(stage.contains(&corner), "{corner:?} is outside {stage:?}");
            });
        }

        tab_to(&cutter, cx);
        for (key, presses) in [("shift-left", 6), ("shift-right", 12)] {
            for _ in 0..presses {
                cx.simulate_keystrokes(key);
                cx.run_until_parked();
                let split = page(cx).manual_split.unwrap().x_normalized as f32;
                cx.read(|cx| {
                    let scan = &view.read(cx).scan;
                    let (sheet, stage) =
                        (scan.image.unwrap(), scan.preview_ui.stage_bounds.unwrap());
                    let x = sheet.left() + sheet.size.width * split;
                    assert!(
                        stage.left() <= x && x <= stage.right(),
                        "{key}: the cut at {split} is at {x:?}, outside {stage:?}"
                    );
                });
            }
        }
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.preview_view_mode = PreviewViewMode::Cleaned;
                viewer.scan_set_zoom(PREVIEW_ZOOM_FIT, cx);
            });
        });
        cx.run_until_parked();

        // Pages keep their own size: there is no place to choose, by pointer or by key.
        let press = MouseDownEvent {
            button: MouseButton::Left,
            ..Default::default()
        };
        let placed = |cx: &gpui::VisualTestContext| {
            cx.read(|cx| {
                let scan = &view.read(cx).scan;
                let offered = |handle: &handles::Handle| handle.is_placement();
                (
                    scan.handles.iter().any(offered),
                    scan.active_placement.is_some(),
                    scan.placement_drag.is_some(),
                )
            })
        };
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_placement_press(Half::Left, &press, cx);
            });
        });
        assert_eq!(placed(cx), (true, true, true));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_edit(|o| o.match_page_size = false, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(placed(cx), (false, false, false));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_placement_press(Half::Left, &press, cx);
            });
        });
        assert_eq!(placed(cx), (false, false, false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn selected_zone_handles_move_and_resize_existing_zone_and_bare_click_only_selects(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-zone-move-resize", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.preview_view_mode = PreviewViewMode::Original;
                viewer.scan.zone_editing = true;
                viewer.scan.zone_mode = ZoneToolMode::Picture;
                // 400x400 painted original starting at (100, 100) so 100 px = 0.25 normalized.
                viewer.scan.image = Some(Bounds::new(
                    point(px(100.), px(100.)),
                    size(px(400.), px(400.)),
                ));
                viewer.scan_edit(
                    |o| {
                        o.edit_page(1, |p| {
                            p.manual_zones
                                .picture
                                .push(crate::scan::settings::PictureZone {
                                    polygon: crate::scan::settings::ZonePolygon::rectangle(
                                        0.2, 0.2, 0.4, 0.4, 0,
                                    ),
                                    layer: PictureZoneLayer::Painter2,
                                });
                        })
                    },
                    cx,
                );
                let undo_before = viewer.shared().unwrap().read(cx).scan.can_undo();
                assert!(undo_before);

                // 1. Bare click inside the zone selects it without recording an extra edit.
                let click_inside = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(260.), px(260.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.scan_press(&click_inside, cx));
                assert_eq!(viewer.scan_selected_zone(cx), Some((ZoneKind::Picture, 0)));
                let up = gpui::MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(260.), px(260.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                };
                viewer.scan_release(&up, window, cx);
                assert_eq!(
                    viewer.scan_options(cx).page(1).manual_zones.picture.len(),
                    1
                );
                let b0 = viewer.scan_options(cx).page(1).manual_zones.picture[0]
                    .polygon
                    .bounds()
                    .unwrap();
                assert!((b0.0 - 0.2).abs() < 1e-6 && (b0.2 - 0.4).abs() < 1e-6);

                // 2. Drag the bottom-right corner handle (0.6, 0.6 -> px 340, 340) inward to (300, 260)
                //    i.e. (-0.1, -0.2), resizing the existing zone in place to w=0.3, h=0.2.
                let corner_press = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(340.), px(340.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.scan_press(&corner_press, cx));
                viewer.scan_move(
                    &gpui::MouseMoveEvent {
                        position: point(px(300.), px(260.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    cx,
                );
                viewer.scan_release(&up, window, cx);
                let zones = viewer.scan_options(cx).page(1).manual_zones.picture;
                assert_eq!(zones.len(), 1, "resizing must update in place, not append");
                let b1 = zones[0].polygon.bounds().unwrap();
                assert!(
                    (b1.0 - 0.2).abs() < 1e-3
                        && (b1.1 - 0.2).abs() < 1e-3
                        && (b1.2 - 0.3).abs() < 1e-3
                        && (b1.3 - 0.2).abs() < 1e-3,
                    "unexpected resized bounds: {b1:?}"
                );

                // 3. Drag inside the zone by (+40, +80) px = (+0.1, +0.2) normalized to move it.
                let move_press = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(240.), px(220.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.scan_press(&move_press, cx));
                viewer.scan_move(
                    &gpui::MouseMoveEvent {
                        position: point(px(280.), px(300.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    cx,
                );
                viewer.scan_release(&up, window, cx);
                let zones = viewer.scan_options(cx).page(1).manual_zones.picture;
                assert_eq!(zones.len(), 1, "moving must update in place, not append");
                let b2 = zones[0].polygon.bounds().unwrap();
                assert!(
                    (b2.0 - 0.3).abs() < 1e-3
                        && (b2.1 - 0.4).abs() < 1e-3
                        && (b2.2 - 0.3).abs() < 1e-3
                        && (b2.3 - 0.2).abs() < 1e-3,
                    "unexpected moved bounds: {b2:?}"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn rotation_mismatch_blocks_zone_drawing_and_missing_source_settles_to_retryable_error(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-rot-missing-rawkey", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.preview_view_mode = PreviewViewMode::Original;
                viewer.scan.zone_editing = true;
                viewer.scan.zone_mode = ZoneToolMode::Picture;
                let img = preview::image_of(image::RgbaImage::new(200, 300), 0);
                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation: 0,
                    },
                    original: img,
                    turned: (200, 300),
                    rotation: 0,
                    outputs: Vec::new(),
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                viewer.scan.image = Some(Bounds::new(
                    point(px(100.), px(100.)),
                    size(px(400.), px(400.)),
                ));

                // R2.5: Rotate page to 90 degrees while retained Original is still 0 degrees.
                viewer.scan_edit(|o| o.edit_page(1, |p| p.rotation_degrees = 90), cx);
                let press = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(150.), px(150.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(
                    !viewer.scan_press(&press, cx),
                    "must not start drawing a zone on a retained Original with stale rotation"
                );
                assert!(viewer.scan.zone_drag.is_none());
                assert!(
                    viewer
                        .scan_options(cx)
                        .page(1)
                        .manual_zones
                        .picture
                        .is_empty()
                );

                // R2.4 + R24.1: RawKey separates file editions and Color/Grayscale vs B&W/Auto.
                let basis_v1 = crate::scan::job::Basis {
                    input: std::path::PathBuf::from("/tmp/book.pdf"),
                    file_revision: Some("rev-1".to_owned()),
                    copy_of: None,
                    generation: 1,
                };
                let basis_v2 = crate::scan::job::Basis {
                    file_revision: Some("rev-2".to_owned()),
                    ..basis_v1.clone()
                };
                let opts_color = Options {
                    output_mode: OutputMode::Color,
                    ..Default::default()
                };
                let opts_gray = Options {
                    output_mode: OutputMode::Grayscale,
                    ..Default::default()
                };
                let opts_bw = Options {
                    output_mode: OutputMode::Bw,
                    ..Default::default()
                };
                let opts_auto = Options {
                    output_mode: OutputMode::Auto,
                    ..Default::default()
                };

                let k_color_v1 = preview::raw_cache_key(&basis_v1, &opts_color, None, 1);
                let k_gray_v1 = preview::raw_cache_key(&basis_v1, &opts_gray, None, 1);
                let k_bw_v1 = preview::raw_cache_key(&basis_v1, &opts_bw, None, 1);
                let k_auto_v1 = preview::raw_cache_key(&basis_v1, &opts_auto, None, 1);
                let k_color_v2 = preview::raw_cache_key(&basis_v2, &opts_color, None, 1);

                assert_eq!(
                    k_color_v1, k_gray_v1,
                    "Color and Grayscale share display raw DPI"
                );
                assert_ne!(
                    k_color_v1, k_bw_v1,
                    "B&W must not reuse coarser Color raw image"
                );
                assert_ne!(
                    k_color_v1, k_auto_v1,
                    "Auto must not reuse coarser Color raw image"
                );
                assert_ne!(
                    k_color_v1, k_color_v2,
                    "External file replacement must not reuse stale raw image"
                );

                // R2.6: Missing source (`scan_basis() == None` on uneditable_tab) must settle
                // `pending` to a retryable `failed` state rather than staying stuck loading.
                // Test setup: clear preview before verifying missing-source fallback.
                viewer.scan.preview.forget();
                viewer.scan_refresh_preview(cx);
                assert!(viewer.scan.preview.is_waiting());
            });
        });
        cx.background_executor
            .advance_clock(preview::SETTLE + std::time::Duration::from_millis(20));
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                assert!(
                    !viewer.scan.preview.is_waiting(),
                    "missing source must clear pending instead of endless loading"
                );
                assert_eq!(
                    viewer
                        .scan
                        .shown_error(1, Some(0), 0)
                        .as_ref()
                        .map(|e| e.0.as_str()),
                    Some("missing-source"),
                    "missing source must settle as retryable failure"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn rtl_cleaned_view_shows_right_half_first_and_mirrors_cleaned_cutter_drag(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-rtl-cleaned-order", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let img = preview::image_of(image::RgbaImage::new(200, 300), 0);
                let make_half = |half: Half, rx: f64| Shown {
                    half,
                    image: img.clone(),
                    canvas_size: (200.0, 300.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: rx,
                        y: 0.0,
                        w: 0.5,
                        h: 1.0,
                    },
                    content: Some(Area {
                        x: rx + 0.05,
                        y: 0.1,
                        w: 0.4,
                        h: 0.8,
                    }),
                    canvas_content: Area {
                        x: 0.1,
                        y: 0.1,
                        w: 0.8,
                        h: 0.8,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                };
                let outputs = vec![make_half(Half::Left, 0.0), make_half(Half::Right, 0.5)];
                assert_eq!(
                    preview::ordered_cleaned_outputs(&outputs, crate::scan::settings::ReadingOrder::Ltr)
                        .iter()
                        .map(|o| o.half)
                        .collect::<Vec<_>>(),
                    vec![Half::Left, Half::Right]
                );
                assert_eq!(
                    preview::ordered_cleaned_outputs(&outputs, crate::scan::settings::ReadingOrder::Rtl)
                        .iter()
                        .map(|o| o.half)
                        .collect::<Vec<_>>(),
                    vec![Half::Right, Half::Left]
                );

                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation: 0,
                    },
                    original: img,
                    turned: (400, 300),
                    rotation: 0,
                    outputs,
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));

                // Switch to RTL reading order and verify Cleaned layout places Right left of Left.
                viewer.scan_edit(
                    |o| o.reading_order = crate::scan::settings::ReadingOrder::Rtl,
                    cx,
                );
                let stage = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(500.)));
                let (halves, sizes): (Vec<Half>, Vec<(f32, f32)>) = {
                    let ordered = preview::ordered_cleaned_outputs(
                        &viewer.scan.shown_rendered().unwrap().outputs,
                        viewer.scan_options(cx).reading_order,
                    );
                    (
                        ordered.iter().map(|o| o.half).collect(),
                        ordered.iter().map(|o| o.canvas_size).collect(),
                    )
                };
                let (_, _, rects) = preview::fit_cleaned_spread(stage, &sizes, 1.0, (0.0, 0.0));
                viewer.scan.output_bounds.clear();
                for (&half, &r) in halves.iter().zip(rects.iter()) {
                    viewer.scan_output_painted(half, r);
                }
                let right_rect = viewer
                    .scan
                    .output_bounds
                    .iter()
                    .find(|(h, _)| *h == Half::Right)
                    .unwrap()
                    .1;
                let left_rect = viewer
                    .scan
                    .output_bounds
                    .iter()
                    .find(|(h, _)| *h == Half::Left)
                    .unwrap()
                    .1;
                assert!(
                    right_rect.right() < left_rect.left(),
                    "RTL Cleaned view must place Right sheet left of Left sheet: right={right_rect:?} left={left_rect:?}"
                );
                assert_eq!(
                    viewer.scan_cleaned_half_at(right_rect.center()),
                    Some(Half::Right),
                    "hit testing left slot in RTL must still resolve Half::Right"
                );

                // Dragging the Cleaned divider rightward in RTL widens the Right sheet (on the
                // left side of screen), so physical `manual_split` must decrease below 0.5.
                let cutter = overlays::CutterLine::for_cleaned_spread(rects[0], rects[1], None).unwrap();
                viewer.scan.preview_ui.stage_bounds = Some(stage);
                viewer.scan.preview_ui.cleaned_cutter = Some(cutter);
                let press = gpui::MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(cutter.x, cutter.top + px(50.)),
                    modifiers: gpui::Modifiers::none(),
                    click_count: 1,
                    first_mouse: false,
                };
                assert!(viewer.scan_cleaned_cutter_press(&press, cx));
                let drag_px = f32::from(cutter.span_width) * 0.10;
                assert!(viewer.scan_cleaned_cutter_move(
                    &gpui::MouseMoveEvent {
                        position: point(cutter.x + px(drag_px), cutter.top + px(50.)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: gpui::Modifiers::none(),
                    },
                    cx,
                ));
                assert!(viewer.scan_cleaned_cutter_release(cx));
                let split = viewer
                    .scan_options(cx)
                    .page(1)
                    .manual_split
                    .expect("expected manual split after RTL Cleaned divider drag")
                    .x_normalized;
                assert!(
                    (split - 0.4).abs() < 1e-3,
                    "dragging Cleaned divider right by 10% in RTL should set split ~0.40, got {split}"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flagged_rail_card_uses_muted_caption_and_no_warning_outline() {
        for dark in [false, true] {
            let theme = Theme::new(dark);
            assert_eq!(rail::scan_rail_caption_color(&theme), theme.text);
            assert_eq!(rail::scan_rail_outline_color(&theme, false), None);
            assert_eq!(
                rail::scan_rail_outline_color(&theme, true),
                Some(theme.primary)
            );
        }
    }

    #[gpui::test]
    fn scan_rail_tracks_hover_and_reserves_primary_outline_for_leader(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-rail-hover-leader", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(doc) = viewer.document.as_mut() {
                    doc.pages = vec![
                        crate::layout::PageBox {
                            view_box: [0., 0., 595., 400.],
                            rotation: 0,
                            user_unit: 1.0,
                        };
                        3
                    ];
                }
                viewer.toggle_scan(window, cx);
                viewer.pane = size(px(900.), px(900.));
                viewer.scan.page_list_width = 128.0;
                viewer.scan.page = 1;
                viewer.scan.selected.replace(BTreeSet::from([1, 2]));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (item1, item2, item3, label_h) = cx.read(|cx| {
            let viewer = view.read(cx);
            let get = |p| {
                viewer
                    .scan
                    .rail
                    .items
                    .iter()
                    .find(|it| it.page == p && it.visible)
                    .expect("visible scan rail card")
                    .bounds
            };
            (get(1), get(2), get(3), viewer.scan.rail.label_height)
        });
        let card_bounds = |item: Bounds<Pixels>| {
            Bounds::new(
                item.origin - point(px(6.0), px(6.0)),
                size(
                    item.size.width + px(12.0),
                    item.size.height + px(label_h + 8.0),
                ),
            )
        };
        let approx_bounds = |a: Bounds<gpui::ScaledPixels>, b: Bounds<gpui::ScaledPixels>| {
            (a.origin.x.0 - b.origin.x.0).abs() <= 1.5
                && (a.origin.y.0 - b.origin.y.0).abs() <= 1.5
                && (a.size.width.0 - b.size.width.0).abs() <= 1.5
                && (a.size.height.0 - b.size.height.0).abs() <= 1.5
        };
        let theme = cx.read(|cx| Theme::new(cx.global::<Settings>().active.dark));

        // Hover unselected page 3: rail tracks hover and paints theme.bar.hover on the notified frame.
        cx.simulate_mouse_move(item3.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(view.read(cx).scan.rail.hovered, Some(3));
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let card3 = card_bounds(item3).scale(scale);
            assert!(
                quads.iter().any(|q| {
                    approx_bounds(q.bounds, card3)
                        && q.background.as_solid() == Some(theme.bar.hover)
                }),
                "hovering unselected scan rail card must paint theme.bar.hover"
            );
            // Leader page 1 carries the 2 px primary outline; multi-selected page 2 has
            // theme.bar.on fill without the leader outline.
            let outline1 = card_bounds(item1).scale(scale);
            let outline2 = card_bounds(item2).scale(scale);
            let card2 = card_bounds(item2).scale(scale);
            assert!(
                quads.iter().any(|q| {
                    approx_bounds(q.bounds, outline1)
                        && q.border_widths != gpui::Edges::default()
                        && q.border_color == theme.primary
                }),
                "leader scan rail page must paint primary outline"
            );
            assert!(
                !quads.iter().any(|q| {
                    approx_bounds(q.bounds, outline2)
                        && q.border_widths != gpui::Edges::default()
                        && q.border_color == theme.primary
                }),
                "secondary multi-selected scan rail page must not paint leader outline"
            );
            assert!(
                quads.iter().any(|q| {
                    approx_bounds(q.bounds, card2) && q.background.as_solid() == Some(theme.bar.on)
                }),
                "secondary multi-selected scan rail page must keep theme.bar.on fill"
            );
        });

        // Hover multi-selected non-leader page 2: card fill upgrades to theme.bar.on_hover.
        cx.simulate_mouse_move(item2.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(view.read(cx).scan.rail.hovered, Some(2));
            let scale = window.scale_factor();
            let card2 = card_bounds(item2).scale(scale);
            assert!(
                window.painted_quads().iter().any(|q| {
                    approx_bounds(q.bounds, card2)
                        && q.background.as_solid() == Some(theme.bar.on_hover)
                }),
                "hovering selected scan rail card must paint theme.bar.on_hover"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn narrow_header_keeps_page_filters_below_the_page_number(cx: &mut gpui::TestAppContext) {
        use crate::scan::job;
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-narrow-rail-hdr", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.pane = size(px(720.), px(800.));
                viewer.scan.page_list_width = 128.0;
                if let Some(shared) = viewer.shared().cloned() {
                    shared.update(cx, |doc, _| {
                        let basis = job::Basis {
                            input: dir.join("sample.pdf"),
                            generation: doc.generation,
                            file_revision: None,
                            copy_of: None,
                        };
                        let detection = doc.scan.options.detection_signature();
                        let serial = doc.scan.begin(basis.clone(), 1).serial;
                        assert!(doc.scan.settle(
                            serial,
                            Ok(job::Records::for_test(
                                &dir,
                                basis,
                                detection,
                                vec![job::PageRecord {
                                    page: 1,
                                    layout: Layout::Single,
                                    confidence: 0.4,
                                    recommended: Some(OutputMode::Grayscale),
                                    reason: None,
                                    rotation: 0,
                                    content: Default::default(),
                                    cut: None,
                                    conflict: true,
                                    cohort_conflict: None,
                                    decision_basis: None,
                                    text_axis_sideways: false,
                                    suggested_keep_half: None,
                                    alternate_view: false,
                                }],
                            ))
                        ));
                    });
                }
                viewer.scan_review_size_page(1, cx);
                assert!(viewer.scan.rail.needs_review_only);
                assert!(viewer.scan.advanced_open);
                assert_eq!(viewer.scan.settings_tab, SettingsTab::Page);
            });
        });
        cx.run_until_parked();
        let hdr = cx
            .debug_bounds("scan-pages-header")
            .expect("pages header bounds");
        assert!(f32::from(hdr.size.width) <= 130.0);
        for id in ["scan-page-filter-0", "scan-page-filter-1"] {
            let choice = cx.debug_bounds(id).unwrap();
            assert!(choice.top() >= hdr.bottom() && choice.right() <= hdr.right() + px(1.));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_large_interface_keeps_the_page_status_and_the_header_on_their_lines(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-large-interface", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.page_list_width = PAGE_LIST_MIN;
            });
        });
        cx.simulate_resize(size(px(1280.), px(800.)));
        let label = |scale: f32, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                view.update(cx, |_, cx| cx.notify());
                window.refresh();
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let header = cx.debug_bounds("scan-pages-header").unwrap();
            assert!(
                f32::from(header.size.height) <= tokens::SCAN_HEADER_HEIGHT * scale + 1.0,
                "the header wraps at {scale}: {header:?}"
            );
            f32::from(cx.debug_bounds("scan-row-label-1").unwrap().size.height)
        };
        let normal = label(1.0, cx);
        let large = label(1.5, cx);
        assert!(large >= normal * 1.5 - 1.0, "{normal} grows to {large}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn size_warning_banner_hides_on_sole_warned_page_without_shifting_stage(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::scan::job::{
            MatchedSizeEntry, MatchedSizeReview, SizeReviewAxes, SizeReviewRole,
        };
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-size-banner-hide", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.pane = size(px(1280.), px(800.));
                let shared = viewer.shared().cloned().unwrap();
                shared.update(cx, |doc, _| {
                    let sig = crate::scan::job::matched_size_signature(&doc.scan.options);
                    doc.scan.record_matched_size_review(
                        doc.generation,
                        sig,
                        MatchedSizeReview {
                            settled: true,
                            target_width_points: Some(400.0),
                            target_height_points: Some(600.0),
                            reference_width_points: Some(400.0),
                            reference_height_points: Some(600.0),
                            width_driver: None,
                            height_driver: None,
                            original_papers: Default::default(),
                            cropped_margin_scale: None,
                            total_count: 1,
                            entries: vec![MatchedSizeEntry {
                                page: 2,
                                half: Half::Full,
                                role: SizeReviewRole::FittedToCanvas,
                                axes: SizeReviewAxes::Both,
                                width_points: 500.0,
                                height_points: 750.0,
                            }],
                        },
                    );
                });
                let options = viewer.scan_options(cx);
                viewer.scan.page = 1;
                let (reserve_p1, jump_p1) = viewer.scan_size_review_banner_jump(&options, cx);
                assert!(reserve_p1);
                assert_eq!(jump_p1.as_ref().map(|j| j.page), Some(2));

                viewer.scan.page = 2;
                let (reserve_p2, jump_p2) = viewer.scan_size_review_banner_jump(&options, cx);
                assert!(
                    reserve_p2,
                    "top slot must stay reserved while stepping onto the sole warned page"
                );
                assert!(
                    jump_p2.is_none(),
                    "banner must hide when the sole warned page is already shown"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zone_editor_shows_mixed_note_for_resolved_auto_and_switches_in_one_undo(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::scan::job;
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-zone-mixed-auto", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let shared = viewer.shared().cloned().unwrap();
                shared.update(cx, |doc, _| {
                    let basis = job::Basis {
                        input: dir.join("sample.pdf"),
                        generation: doc.generation,
                        file_revision: None,
                        copy_of: None,
                    };
                    let detection = doc.scan.options.detection_signature();
                    let serial = doc.scan.begin(basis.clone(), 1).serial;
                    assert!(doc.scan.settle(
                        serial,
                        Ok(job::Records::for_test(
                            &dir,
                            basis,
                            detection,
                            vec![job::PageRecord {
                                page: 1,
                                layout: Layout::Single,
                                confidence: 0.95,
                                recommended: Some(OutputMode::Grayscale),
                                reason: None,
                                rotation: 0,
                                content: Default::default(),
                                cut: None,
                                conflict: false,
                                cohort_conflict: None,
                                decision_basis: None,
                                text_axis_sideways: false,
                                suggested_keep_half: None,
                                alternate_view: false,
                            }],
                        ))
                    ));
                });
                let options = viewer.scan_options(cx);
                assert_eq!(options.output_mode, OutputMode::Auto);
                let own = options.page(1);
                assert_eq!(
                    viewer.scan_preview_output_mode(&options, &own, cx),
                    Some(OutputMode::Grayscale)
                );

                viewer.scan_use_mixed_output(cx);
                let after = viewer.scan_options(cx);
                assert!(!after.preserve_original_quality);
                assert_eq!(after.page(1).output_mode_override, Some(OutputMode::Mixed));
                assert_eq!(
                    viewer.scan_preview_output_mode(&after, &after.page(1), cx),
                    Some(OutputMode::Mixed)
                );

                // One undo reverts the whole switch back to inherited Auto.
                viewer.scan_step(false, cx);
                assert_eq!(viewer.scan_options(cx).page(1).output_mode_override, None);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_unsaved_cleanup_says_so_and_its_notice_waits(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("scan-completion-unsaved", cx);
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().cloned().unwrap();
            shared.update(cx, |doc, _| {
                doc.scan.made = Some(Summary {
                    input_pages: 4,
                    output_pages: 8,
                    ..Summary::default()
                });
            });
            let toast = view.read(cx).scan_toast("tab-1", &view, cx).unwrap();
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Default);
            assert!(!toast.description.unwrap().contains("Not saved yet."));

            view.update(cx, |viewer, cx| {
                let (document, mut edits) = viewer.edit_snapshot().unwrap();
                let page = document.pages[0];
                edits
                    .highlight(0, page, &[[20., 180., 100., 180., 20., 166., 100., 166.]])
                    .unwrap();
                viewer.commit_edits(edits, cx);
            });
            let toast = view.read(cx).scan_toast("tab-1", &view, cx).unwrap();
            assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
            assert!(toast.description.unwrap().contains("Not saved yet."));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_output_estimate_counts_only_included_pages(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-estimate", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let total = viewer.scan_page_count();
                assert!(total > 1);
                // Auto without detection records never guesses.
                assert_eq!(viewer.scan_exact_output_counts(cx), None);
                viewer.scan_edit(
                    |options| {
                        options.layout_mode = LayoutMode::ForceTwoPage;
                        options.skip_blank_pages = false;
                        options.edit_page(1, |page| page.excluded = true);
                    },
                    cx,
                );
                assert_eq!(
                    viewer.scan_exact_output_counts(cx),
                    Some((total - 1, 2 * (total - 1)))
                );
                // Skip blank pages makes output count inexact -> say nothing.
                viewer.scan_edit(|options| options.skip_blank_pages = true, cx);
                assert_eq!(viewer.scan_exact_output_counts(cx), None);
            });
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_completion_toast_has_title_description_and_save_as_action(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-completion-toast", cx);
        // The OCR dialog reads the model states on its own thread.
        cx.executor().allow_parking();
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().cloned().unwrap();
            shared.update(cx, |doc, _| {
                doc.scan.made = Some(Summary {
                    input_pages: 4,
                    output_pages: 8,
                    spreads_split: 4,
                    ..Summary::default()
                });
                doc.scan.made_partial = false;
                doc.scan.ocr_offer = Some(OcrOffer::new(1));
            });
            let toast = view
                .read(cx)
                .scan_toast("tab-1", &view, cx)
                .expect("completion toast");
            assert_eq!(toast.title.as_ref(), "Scan cleanup complete");
            let desc = toast.description.as_deref().unwrap_or("");
            assert!(desc.contains("4") && desc.contains("8"), "desc={desc}");
            assert_eq!(toast.actions.len(), 2);
            assert_eq!(toast.actions[0].id.as_ref(), "recognize-text");
            assert_eq!(toast.actions[0].label.as_ref(), "Recognize text");
            assert_eq!(toast.actions[1].id.as_ref(), "save-as");
            assert_eq!(toast.actions[1].label.as_ref(), "Save as…");

            // Pages that had text and kept it need no OCR.
            shared.update(cx, |doc, _| doc.scan.ocr_offer = None);
            let toast = view.read(cx).scan_toast("tab-1", &view, cx).unwrap();
            assert_eq!(toast.actions.len(), 1);

            shared.update(cx, |doc, _| doc.scan.made_partial = true);
            let partial_toast = view
                .read(cx)
                .scan_toast("tab-1", &view, cx)
                .expect("partial toast");
            assert_eq!(partial_toast.title.as_ref(), "Selected pages cleaned");
            shared.update(cx, |doc, _| doc.scan.ocr_offer = Some(OcrOffer::new(1)));
        });

        // The button opens OCR for this file. The notice waits, because OCR can still be cancelled.
        cx.update(|window, cx| {
            let toast = view.read(cx).scan_toast("tab-1", &view, cx).unwrap();
            (toast.actions[0].on_click)(window, cx);
            assert_eq!(view.read(cx).controls.dialog_kind(), Some("ocr"));
            assert!(view.read(cx).scan_toast("tab-1", &view, cx).is_some());

            let shared = view.read(cx).shared().cloned().unwrap();
            shared.update(cx, |document, _| document.set_total_pages(8));
            let mut buttons = |end: &dyn Fn(&mut SharedDocument, &mut Context<SharedDocument>)| {
                shared.update(cx, end);
                let toast = view.read(cx).scan_toast("tab-1", &view, cx).unwrap();
                toast.actions.len()
            };
            assert_eq!(
                buttons(&|document, cx| {
                    let run = document.admit_ocr_for_test(Pages::All { count: 8 });
                    document.end_ocr(&run, Finish::Cancelled, 1, cx)
                }),
                2
            );
            let mut applied = |first, last, errors: &[&str]| {
                buttons(&|document, cx| {
                    let outline = Outline {
                        errors: errors.iter().map(ToString::to_string).collect(),
                        ..Outline::default()
                    };
                    let pages = Pages::Ranges(vec![(first, last)]);
                    let run = document.admit_ocr_for_test(pages);
                    document.ocr_committed(&run, Adopted { after: 2 }, outline, cx);
                })
            };
            assert_eq!(applied(1, 1, &[]), 2, "seven pages are left");
            assert_eq!(applied(1, 8, &["page 3 failed"]), 2);
            assert_eq!(applied(2, 5, &[]), 2, "three pages are left");
            assert_eq!(applied(6, 8, &[]), 1, "only Save as");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_notice_of_what_a_cleanup_lost_stays_until_its_result_is_saved(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{pilot_edit::Saved, workspace::document::FailedSave};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("scan-loss-notice", cx);
        let shared = cx.read(|cx| view.read(cx).shared().cloned().unwrap());
        let mut save = |saved: Option<fn() -> Saved>| {
            cx.update(|_, cx| {
                shared.update(cx, |document, _| {
                    document.scan.made = Some(Summary {
                        accessibility_tags_removed: Some(true),
                        ..Summary::default()
                    });
                    document.scan.ocr_offer = Some(OcrOffer::new(1));
                    if let Some(saved) = saved {
                        let edits = document.edits.as_mut().unwrap();
                        edits.fake_publish_as_for_test(saved);
                    }
                });
                let copy = FailedSave::SaveAs {
                    path: dir.join("copy.pdf"),
                    fact: None,
                };
                view.update(cx, |viewer, cx| viewer.publish_with_receipt(copy, None, cx));
            });
            cx.run_until_parked();
            cx.read(|cx| view.read(cx).scan_toast("tab-1", &view, cx))
        };
        // Without a store this Save As fails.
        let toast = save(None).expect("a failed Save As keeps the notice");
        assert_eq!(toast.lifetime, crate::ui::ToastLifetime::Persistent);
        assert!(
            save(Some(|| Saved::Unadopted)).is_some(),
            "the tab still holds the unsaved result"
        );
        assert!(save(Some(|| Saved::Done)).is_none());
        assert!(cx.read(|cx| shared.read(cx).scan.ocr_offer.is_none()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_cleanup_offers_ocr_unless_every_cleaned_page_was_seen_to_have_text(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-text-of-cleaned-pages", cx);
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let cleaned = dir.join("cleaned.pdf");
        std::fs::write(&cleaned, crate::whiteboard::build_blank_pdf(1)).unwrap();
        // The reader shows page 1, which has text. Page 2 has not been read.
        let mut offers_ocr =
            |pages: Vec<u32>, changed: bool, summary: Summary, layout: PageLayout| {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, _| {
                        viewer.document.as_mut().unwrap().text =
                            crate::selection::tests::linked_page(json!([]));
                    });
                    let shared = view.read(cx).shared().cloned().unwrap();
                    let name = dir.join("cleaned-output.pdf");
                    let made =
                        crate::pilot_edit::PilotEdit::generated_in(&store, name.clone(), &cleaned)
                            .unwrap();
                    shared.update(cx, |document, cx| {
                        let mut options = document.scan.options.clone();
                        options.edit_page(1, |page| page.layout_override = layout);
                        let serial = document.scan.begin_run(pages, options).serial;
                        let read = document.generation + u64::from(changed);
                        document.end_scan_run(
                            serial,
                            read,
                            Ok((made, summary, name)),
                            true,
                            view.downgrade(),
                            cx,
                        );
                        let output = document.scan.output.take().expect("the cleanup's output");
                        output.document.read(cx).offers_ocr()
                    })
                })
            };
        let whole = Summary::default;
        assert!(
            !offers_ocr(vec![1], false, whole(), PageLayout::Auto),
            "its only page has text"
        );
        assert!(
            offers_ocr(vec![2], false, whole(), PageLayout::Auto),
            "the text is on another page"
        );
        assert!(
            offers_ocr(vec![1, 2], false, whole(), PageLayout::Auto),
            "one page is unknown"
        );
        assert!(
            offers_ocr(vec![1], true, whole(), PageLayout::Auto),
            "the pages changed during the run"
        );
        let split = Summary {
            spreads_split: 1,
            ..whole()
        };
        assert!(
            offers_ocr(vec![1], false, split, PageLayout::Auto),
            "the text may be on the other half"
        );
        let cut = Summary {
            offcuts_discarded: 1,
            ..whole()
        };
        assert!(
            offers_ocr(vec![1], false, cut, PageLayout::Auto),
            "the text may be on the discarded part"
        );
        let lost = Summary {
            source_text_omission: Some(job::Omission {
                count: 1,
                pages: vec![1],
            }),
            ..whole()
        };
        assert!(
            offers_ocr(vec![1], false, lost, PageLayout::Auto),
            "a page lost its text"
        );
        assert!(
            offers_ocr(vec![1], false, whole(), PageLayout::KeepLeft),
            "the text may be on the half left out"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn narrow_settings_panel_stacks_rotation_row_and_hides_bw_zero(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-narrow-rotation-bw", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                // 720 px split pane clamps settings panel to 240 px (< 304 px stacked threshold).
                viewer.pane = size(px(720.), px(800.));
                let (rail_w, settings_w) = viewer.scan_effective_panel_widths();
                assert!(
                    settings_w < 304.0,
                    "720px split must trigger stacked settings rows, got {settings_w}"
                );
                assert!(rail_w >= rail::PAGE_LIST_MIN);
                viewer.scan.advanced_open = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_undecided_sheet_is_no_result_until_its_document_is_read(cx: &mut gpui::TestAppContext) {
        use crate::scan::review::Ended;

        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-undecided", cx);
        cx.simulate_resize(size(px(1440.), px(900.)));
        let whole = |page, settings: &str, generation, layout_known| {
            let img = preview::image_of(image::RgbaImage::new(300, 200), 0);
            Arc::new(Rendered {
                source: None,
                key: Key {
                    edits: 0,
                    page,
                    settings: settings.to_owned(),
                    records: 0,
                    generation,
                },
                original: img.clone(),
                turned: (300, 200),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image: img,
                    canvas_size: (300.0, 200.0),
                    mode: OutputMode::Bw,
                    region: Area::PAGE,
                    content: Some(Area::PAGE),
                    canvas_content: Area::PAGE,
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: false,
                layout_known,
                layout: Default::default(),
            })
        };
        let show = |layout_known, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let generation = viewer.shared().unwrap().read(cx).generation;
                    let settings = viewer.scan_options(cx).engine_settings().to_string();
                    let shown = whole(1, &settings, generation, layout_known);
                    viewer.scan.set_shown_rendered(shown);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
        };
        let stage = |cx: &mut gpui::VisualTestContext| {
            let detecting = cx.debug_bounds("scan-detecting").is_some();
            let cleaned = cx.debug_bounds("scan-cleaned").is_some();
            let handles = cx.read(|cx| view.read(cx).scan.handles.len());
            (detecting, cleaned, handles)
        };
        let serial = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.preview_view_mode = PreviewViewMode::Cleaned;
                viewer.scan.auto_switch_to_cleaned = false;
                let shared = viewer.shared().cloned().unwrap();
                shared.update(cx, |document, _| {
                    let basis = job::Basis {
                        input: "scan.pdf".into(),
                        generation: document.generation,
                        file_revision: None,
                        copy_of: None,
                    };
                    let serial = document.scan.begin(basis, 116).serial;
                    // The counter has long left page 1, which still has no record.
                    assert!(document.scan.progress(serial, 80, 116));
                    serial
                })
            })
        });

        // Nothing clear from the page alone: no sheet that looks done and nothing to edit.
        show(false, cx);
        assert_eq!(stage(cx), (true, false, 0));
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.preview_view_mode = PreviewViewMode::Original;
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            view.update(cx, |viewer, cx| {
                let image = viewer.scan.image.expect("the original is painted");
                assert!(viewer.scan.handles.is_empty());
                let press = MouseDownEvent {
                    button: MouseButton::Left,
                    position: image.origin,
                    click_count: 1,
                    ..Default::default()
                };
                assert!(!viewer.scan_press(&press, cx), "a hidden box was grabbed");
                viewer.scan.preview_view_mode = PreviewViewMode::Cleaned;
            });
        });

        // A page that is clear by itself is shown cleaned while the others are still read.
        show(true, cx);
        let (detecting, cleaned, _) = stage(cx);
        assert!(!detecting && cleaned);

        // Detection that ends without records leaves the page's own answer, not a wait for ever.
        show(false, cx);
        assert!(stage(cx).0);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let shared = viewer.shared().cloned().unwrap();
                shared.update(cx, |document, _| {
                    assert!(document.scan.settle(serial, Err(Ended::Stopped)));
                });
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let (detecting, cleaned, _) = stage(cx);
        assert!(!detecting && cleaned);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_handles_hide_when_shown_rotation_mismatches_after_undo(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-rot-undo-crop", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let generation = viewer.shared().map(|s| s.read(cx).generation).unwrap_or(0);
                let img = preview::image_of(image::RgbaImage::new(200, 300), 90);
                viewer.scan_edit(|o| o.edit_page(1, |p| p.rotate_to(90)), cx);
                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation,
                    },
                    original: img,
                    turned: (300, 200),
                    rotation: 90,
                    outputs: Vec::new(),
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                assert!(viewer.scan_geometry_matches(&viewer.scan_options(cx).page(1), cx));

                // Undo returns page to 0° while `shown` still carries the 90° render.
                viewer.scan_step(false, cx);
                let page_after_undo = viewer.scan_options(cx).page(1);
                assert_eq!(page_after_undo.rotation_degrees, 0);
                assert!(
                    !viewer.scan_geometry_matches(&page_after_undo, cx),
                    "stale 90° preview must suppress crop handles after undo back to 0°"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn nothing_is_drawn_on_the_picture_of_the_page_before(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-other-page", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let generation = viewer.shared().map(|s| s.read(cx).generation).unwrap_or(0);
                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings: String::new(),
                        records: 0,
                        generation,
                    },
                    original: preview::image_of(image::RgbaImage::new(200, 300), 0),
                    turned: (200, 300),
                    rotation: 0,
                    outputs: Vec::new(),
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(300.)));
                viewer.scan_edit(|o| o.match_page_size = true, cx);
                viewer.scan.output_bounds = vec![(Half::Full, bounds)];
                let press = MouseDownEvent {
                    position: point(px(100.), px(100.)),
                    click_count: 1,
                    ..Default::default()
                };
                let drags_on = |page: u32, viewer: &mut Viewer, cx: &mut Context<Viewer>| {
                    viewer.scan.page = page;
                    viewer.scan.placement_drag = None;
                    viewer.scan_placement_press(Half::Full, &press, cx);
                    let own = viewer.scan_options(cx).page(page);
                    let editable = viewer.scan_geometry_matches(&own, cx);
                    (editable, viewer.scan.placement_drag.take().is_some())
                };
                assert_eq!(drags_on(1, viewer, cx), (true, true));
                assert_eq!(drags_on(2, viewer, cx), (false, false));
                viewer.shared().unwrap().clone().update(cx, |document, _| {
                    let scan = &mut document.scan;
                    scan.begin_run(vec![1], scan.options.clone());
                });
                assert_eq!(drags_on(1, viewer, cx), (true, false));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_source_rail_withholds_wrong_turn_thumbnail_while_reply_is_pending(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-rail-wrong-turn", cx);
        let narrow = Bounds::new(point(px(0.), px(0.)), size(px(180.), px(500.)));
        let wide = Bounds::new(point(px(0.), px(0.)), size(px(340.), px(500.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    crate::layout::PageBox {
                        view_box: [0.0, 0.0, 500.0, 800.0],
                        rotation: 0,
                        user_unit: 1.0,
                    };
                    2
                ];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                doc.tiles.close(&mut viewer.ledger);
                doc.tiles.frame_painted(&mut viewer.ledger);
                doc.tiles.frame_painted(&mut viewer.ledger);
                viewer.toggle_scan(window, cx);
                viewer.prepare_scan_rail(narrow, 1.0, cx);
                let scan_key0 = viewer.scan.rail.items[0].key.clone().unwrap();
                assert_eq!(scan_key0.rotation, 0);
                {
                    let doc = viewer.document.as_mut().unwrap();
                    assert_eq!(
                        doc.tiles.next_rail_request(200, &viewer.ledger),
                        Some(scan_key0.clone())
                    );
                    assert_eq!(
                        doc.tiles.delivered(200, true, &mut viewer.ledger),
                        crate::tiles::Delivery::Ready(scan_key0.clone())
                    );
                    let img = crate::viewport::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                    doc.tiles.uploaded(&scan_key0, img, &mut viewer.ledger);
                    doc.tiles.painted(&scan_key0, &mut viewer.ledger);
                }

                // Same-turn resize still reuses the retained 0-degree image.
                viewer.prepare_scan_rail(wide, 1.0, cx);
                let picture = viewer.scan.rail.items[0].bounds;
                assert_eq!(picture.center().x, wide.center().x);
                let scan_key0_wide = viewer.scan.rail.items[0].key.clone().unwrap();
                assert_eq!(scan_key0_wide.rotation, 0);
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .tiles
                        .thumbnail_image(&scan_key0_wide)
                        .is_some(),
                    "same-turn resized scan-list row must reuse retained 0-degree image"
                );

                // Turning page 1 to 90 or 180 degrees withholds the 0-degree image until ready.
                for turn in [90u16, 180u16] {
                    viewer.scan_edit(|o| o.edit_page(1, |p| p.rotate_to(turn)), cx);
                    viewer.prepare_scan_rail(narrow, 1.0, cx);
                    let turned_key = viewer.scan.rail.items[0].key.clone().unwrap();
                    assert_eq!(turned_key.rotation, turn);
                    assert!(
                        viewer
                            .document
                            .as_ref()
                            .unwrap()
                            .tiles
                            .thumbnail_image(&turned_key)
                            .is_none(),
                        "scan source rail must withhold 0-degree image while {turn}-degree reply is pending"
                    );
                }

                // Delivering the fresh 180-degree reply displays it.
                let turned_180 = viewer.scan.rail.items[0].key.clone().unwrap();
                {
                    let doc = viewer.document.as_mut().unwrap();
                    let mut delivered_180 = false;
                    for seq in 210..220 {
                        let Some(k) = doc.tiles.next_rail_request(seq, &viewer.ledger) else {
                            break;
                        };
                        let _ = doc.tiles.delivered(seq, true, &mut viewer.ledger);
                        let img = crate::viewport::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                        doc.tiles.uploaded(&k, img, &mut viewer.ledger);
                        if k == turned_180 {
                            delivered_180 = true;
                        }
                    }
                    assert!(delivered_180);
                    assert!(doc.tiles.thumbnail_image(&turned_180).is_some());
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_preview_header_and_stage_stay_stable_across_every_frame_on_page_turn_and_setting_change(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-every-frame", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let generation = viewer.shared().map(|s| s.read(cx).generation).unwrap_or(0);
                let img = preview::image_of(image::RgbaImage::new(200, 300), 0);
                let settings = viewer.scan_options(cx).engine_settings().to_string();
                let key1 = Key {
                    edits: 0,
                    page: 1,
                    settings: settings.clone(),
                    records: 0,
                    generation,
                };
                let key2 = Key {
                    edits: 0,
                    page: 2,
                    settings,
                    records: 0,
                    generation,
                };
                let make = |key: Key| {
                    Arc::new(Rendered {
                        source: None,
                        key,
                        original: img.clone(),
                        turned: (200, 300),
                        rotation: 0,
                        outputs: vec![Shown {
                            half: Half::Full,
                            image: img.clone(),
                            canvas_size: (400.0, 600.0),
                            mode: OutputMode::Bw,
                            region: Area {
                                x: 0.0,
                                y: 0.0,
                                w: 1.0,
                                h: 1.0,
                            },
                            content: None,
                            canvas_content: Area {
                                x: 0.0,
                                y: 0.0,
                                w: 1.0,
                                h: 1.0,
                            },
                            fold_clip: (0.0, 0.0),
                            margin_geometry: None,
                        }],
                        detected: true,
                        layout_known: true,
                        layout: Default::default(),
                    })
                };
                let r1 = make(key1.clone());
                let r2 = make(key2.clone());
                viewer.scan.preview_cache.insert(key1, r1.clone(), 64, 1024);
                viewer.scan.preview_cache.insert(key2, r2, 64, 1024);
                viewer.scan.set_shown_rendered(r1);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let selectors = ["scan-toolbar", "scan-preview-stage", "scan-stage-controls"];
        // Page turn (uncached/pending -> settles via cache or error while keeping retained frame).
        let frames_page = crate::ui::kept::assert_stable_across_frames_with_clock(
            cx,
            &selectors,
            Some(preview::SETTLE + std::time::Duration::from_millis(40)),
            |cx| {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan_page_to(2, cx);
                    });
                });
            },
        );
        assert!(
            frames_page[0].iter().all(|&seen| seen)
                && frames_page.last().unwrap().iter().all(|&seen| seen),
            "expected scan preview header and stage across page turn: {frames_page:?}"
        );

        // Setting change (triggers debounced background read): retained frame stays painted on every frame.
        let frames_setting = crate::ui::kept::assert_stable_across_frames_with_clock(
            cx,
            &selectors,
            Some(preview::SETTLE + std::time::Duration::from_millis(40)),
            |cx| {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan_edit(|o| o.output_mode = OutputMode::Grayscale, cx);
                    });
                });
            },
        );
        assert!(
            frames_setting[0].iter().all(|&seen| seen)
                && frames_setting.last().unwrap().iter().all(|&seen| seen),
            "expected scan preview header and stage across setting change: {frames_setting:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scan_progress_throttles_repaints_skips_shared_reprojection_and_cancels_immediately(
        cx: &mut gpui::TestAppContext,
    ) {
        struct ResetSoftware;
        impl Drop for ResetSoftware {
            fn drop(&mut self) {
                crate::ui::motion::set_software_for_test(None);
            }
        }
        let _reset = ResetSoftware;

        let (dir, scan_view, hidden_scan_view, reader_view, shared, mut visual) = {
            let dir = crate::store::testing::scratch("scan-progress-repaints");
            let path = dir.join("sample.pdf");
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            let grant = crate::application::grant::Grant::acquire(path.clone()).unwrap();
            let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
            edits.import(vec![], "rev-1").unwrap();
            crate::viewport::tab::tests::install(cx, None, None);
            cx.update(crate::field::install);
            let shared = cx.new(|cx| {
                crate::workspace::document::SharedDocument::new(
                    path,
                    "rev-1".into(),
                    Some(edits),
                    cx,
                )
            });
            let scan_handle = cx.open_window(size(px(1440.), px(900.)), {
                let shared = shared.clone();
                let grant = grant.clone();
                move |window, cx| {
                    let viewer = cx.new(|cx| {
                        crate::viewport::tab::tests::test_tab(
                            "scan-tab", shared, &grant, window, cx,
                        )
                    });
                    crate::viewport::chrome::ChromeViewerHost::new(viewer, window, cx)
                }
            });
            let scan_view = scan_handle
                .entity(cx)
                .unwrap()
                .read_with(cx, |host, _| host.viewer());
            let hidden_scan_handle = cx.open_window(size(px(1440.), px(900.)), {
                let shared = shared.clone();
                let grant = grant.clone();
                move |window, cx| {
                    let mut viewer = crate::viewport::tab::tests::test_tab(
                        "hidden-scan",
                        shared,
                        &grant,
                        window,
                        cx,
                    );
                    viewer.toggle_scan(window, cx);
                    viewer.set_pane_visible(false);
                    viewer
                }
            });
            let hidden_scan_view = hidden_scan_handle.entity(cx).unwrap();
            let reader_handle = cx.open_window(size(px(1440.), px(900.)), {
                let shared = shared.clone();
                move |window, cx| {
                    crate::viewport::tab::tests::test_tab("reader-tab", shared, &grant, window, cx)
                }
            });
            let reader_view = reader_handle.entity(cx).unwrap();
            let mut visual = gpui::VisualTestContext::from_window(scan_handle.into(), cx);
            visual.refresh().unwrap();
            visual.run_until_parked();
            (
                dir,
                scan_view,
                hidden_scan_view,
                reader_view,
                shared,
                visual,
            )
        };

        // Prepare the visible Scan Cleanup workspace with a cached preview so renders exercise the
        // full scan workspace (page list, preview, settings rail, and footer progress bar).
        visual.update(|window, cx| {
            scan_view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let settings = viewer.scan_options(cx).engine_settings().to_string();
                let img = preview::image_of(image::RgbaImage::new(300, 200), 0);
                let shown = Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings,
                        records: 0,
                        generation,
                    },
                    original: img.clone(),
                    turned: (300, 200),
                    rotation: 0,
                    outputs: vec![Shown {
                        half: Half::Full,
                        image: img,
                        canvas_size: (300.0, 200.0),
                        mode: OutputMode::Bw,
                        region: Area::PAGE,
                        content: Some(Area::PAGE),
                        canvas_content: Area::PAGE,
                        fold_clip: (0.0, 0.0),
                        margin_geometry: None,
                    }],
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                });
                viewer.scan.set_shown_rendered(shown);
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        // Let one-shot startup timers (preview settle / 300 ms loading delay) finish before
        // counting renders caused by the progress stream.
        visual
            .background_executor
            .advance_clock(std::time::Duration::from_millis(500));
        visual.run_until_parked();

        // 1. Functional correctness: 100 progress ticks over 2 s (measuring -> converting),
        //    verifying exact state, 0 shared_changed re-projections, 0 hidden/reader renders,
        //    bounded scan renders, immediate first/phase/end updates, and immediate cancel.
        crate::ui::motion::set_software_for_test(Some(true));
        let pages: Vec<u32> = (1..=100).collect();
        let serial = visual.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                let serial = doc.scan.begin_run(pages.clone(), Options::default()).serial;
                cx.notify();
                serial
            })
        });
        visual.run_until_parked();
        // Let one-shot `tab_busy_loading` 300 ms reveal timers fire before measuring progress ticks.
        visual
            .background_executor
            .advance_clock(std::time::Duration::from_millis(350));
        visual.run_until_parked();

        let before_scan_renders = visual.read(|cx| scan_view.read(cx).render_count());
        let before_scan_shared = visual.read(|cx| scan_view.read(cx).shared_changed_count());
        let before_hidden_renders = visual.read(|cx| hidden_scan_view.read(cx).render_count());
        let before_hidden_notifies =
            visual.read(|cx| hidden_scan_view.read(cx).scan_progress_notify_count());
        let before_reader_renders = visual.read(|cx| reader_view.read(cx).render_count());
        let before_reader_shared = visual.read(|cx| reader_view.read(cx).shared_changed_count());
        let before_reader_notifies =
            visual.read(|cx| reader_view.read(cx).scan_progress_notify_count());

        let mut had_progress = false;
        let mut spring_frames = 0usize;
        for step in 1..=100u32 {
            let phase = if step < 50 { "measuring" } else { "converting" };
            let progress = crate::engine::Progress {
                completed: step,
                total: 100,
                phase: Some(phase.to_owned()),
                page: (step >= 50).then_some(step),
                input: None,
                pages: None,
            };
            visual.update(|_, cx| {
                shared.update(cx, |doc, cx| {
                    let (changed, urgent) =
                        doc.apply_scan_run_progress(serial, &progress, &mut had_progress);
                    if changed {
                        doc.notify_scan_progress_for_test(urgent, cx);
                    }
                });
            });
            visual.run_until_parked();

            // Page 1, the phase transition at page 50, and page 100 must notify immediately.
            if step == 1 {
                assert_eq!(
                    visual.read(|cx| scan_view.read(cx).render_count()) - before_scan_renders,
                    1,
                    "first progress tick must paint immediately"
                );
            }

            visual
                .background_executor
                .advance_clock(std::time::Duration::from_millis(20));
            if visual.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
                spring_frames += 1;
            }
            visual.run_until_parked();
        }

        let scan_renders =
            visual.read(|cx| scan_view.read(cx).render_count()) - before_scan_renders;
        let scan_shared =
            visual.read(|cx| scan_view.read(cx).shared_changed_count()) - before_scan_shared;
        let hidden_renders =
            visual.read(|cx| hidden_scan_view.read(cx).render_count()) - before_hidden_renders;
        let hidden_notifies = visual
            .read(|cx| hidden_scan_view.read(cx).scan_progress_notify_count())
            - before_hidden_notifies;
        let reader_renders =
            visual.read(|cx| reader_view.read(cx).render_count()) - before_reader_renders;
        let reader_shared =
            visual.read(|cx| reader_view.read(cx).shared_changed_count()) - before_reader_shared;
        let reader_notifies = visual.read(|cx| reader_view.read(cx).scan_progress_notify_count())
            - before_reader_notifies;

        assert_eq!(scan_shared, 0, "progress ticks must not run shared_changed");
        assert_eq!(reader_shared, 0, "other tabs must not run shared_changed");
        assert_eq!(hidden_notifies, 0, "hidden scan tab must ignore progress");
        assert_eq!(
            reader_notifies, 0,
            "non-scan reader tab must ignore progress"
        );
        assert_eq!(hidden_renders, 0, "hidden scan tab must not repaint");
        assert!(
            reader_renders <= 1,
            "non-scan reader tab must not repaint for progress ticks, got {reader_renders}"
        );
        assert_eq!(
            spring_frames, 0,
            "software mode must schedule 0 glide frames"
        );
        assert!(
            (9..=15).contains(&scan_renders),
            "2 s of 50 Hz progress must coalesce to ~10-12 repaints, got {scan_renders}"
        );
        visual.read(|cx| {
            let doc = shared.read(cx);
            let run = doc.scan.run.as_ref().expect("run still active");
            assert_eq!((run.done, run.total, run.converts()), (100, 100, true));
            for p in 50..=100 {
                assert!(
                    doc.scan.processed_pages.contains(&p),
                    "missing receipt for page {p}"
                );
            }
        });

        // Cancel must take effect immediately (0 ms delay) and cancel any pending flush timer.
        let before_stop_renders = visual.read(|cx| scan_view.read(cx).render_count());
        visual.update(|_, cx| {
            shared.update(cx, |doc, cx| doc.stop_scan_run(cx));
        });
        visual.run_until_parked();
        assert!(
            visual.read(|cx| scan_view.read(cx).render_count()) > before_stop_renders,
            "stop_scan_run must notify immediately"
        );
        let after_stop_renders = visual.read(|cx| scan_view.read(cx).render_count());
        visual
            .background_executor
            .advance_clock(std::time::Duration::from_millis(250));
        visual.run_until_parked();
        assert_eq!(
            visual.read(|cx| scan_view.read(cx).render_count()),
            after_stop_renders,
            "no stale progress timer may fire after cancel"
        );
        visual.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                doc.scan
                    .end_run(serial, crate::scan::review::RunEnd::Stopped);
                doc.clear_scan_progress_for_test();
                cx.notify();
            });
        });
        visual.run_until_parked();

        // 2. Alternating benchmark (7 pairs): before-style (unthrottled SharedDocument::cx.notify
        //    + hardware glide) vs after (throttled ScanProgressChanged + software no-glide) across
        //    a 100-page / 2-second cleanup stream.
        let mut measure = |optimized: bool| -> (usize, usize, usize, usize, f64) {
            crate::ui::motion::set_software_for_test(Some(optimized));
            let serial = visual.update(|_, cx| {
                shared.update(cx, |doc, cx| {
                    let serial = doc.scan.begin_run(pages.clone(), Options::default()).serial;
                    cx.notify();
                    serial
                })
            });
            visual.run_until_parked();
            visual
                .background_executor
                .advance_clock(std::time::Duration::from_millis(350));
            visual.run_until_parked();

            let s0 = visual.read(|cx| scan_view.read(cx).render_count());
            let sc0 = visual.read(|cx| scan_view.read(cx).shared_changed_count());
            let r0 = visual.read(|cx| reader_view.read(cx).render_count());
            let mut anim_frames = 0usize;
            let mut had = false;
            let start = std::time::Instant::now();
            for step in 1..=100u32 {
                let progress = crate::engine::Progress {
                    completed: step,
                    total: 100,
                    phase: Some("converting".to_owned()),
                    page: Some(step),
                    input: None,
                    pages: None,
                };
                visual.update(|_, cx| {
                    shared.update(cx, |doc, cx| {
                        if optimized {
                            let (changed, urgent) =
                                doc.apply_scan_run_progress(serial, &progress, &mut had);
                            if changed {
                                doc.notify_scan_progress_for_test(urgent, cx);
                            }
                        } else if doc.scan.run_progress(serial, &progress) {
                            cx.notify();
                        }
                    });
                });
                visual.run_until_parked();
                visual
                    .background_executor
                    .advance_clock(std::time::Duration::from_millis(20));
                if visual.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
                    anim_frames += 1;
                }
                visual.run_until_parked();
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            let result = (
                visual.read(|cx| scan_view.read(cx).render_count()) - s0,
                visual.read(|cx| scan_view.read(cx).shared_changed_count()) - sc0,
                visual.read(|cx| reader_view.read(cx).render_count()) - r0,
                anim_frames,
                elapsed_ms,
            );
            visual.update(|_, cx| {
                shared.update(cx, |doc, cx| {
                    doc.scan
                        .end_run(serial, crate::scan::review::RunEnd::Stopped);
                    doc.clear_scan_progress_for_test();
                    cx.notify();
                });
            });
            visual.run_until_parked();
            // Drain any pending next-frame callback queued by the previous hardware glide run
            // before the next alternating sample starts on the same window.
            while visual.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
                visual.run_until_parked();
            }
            result
        };

        let mut before_samples = Vec::new();
        let mut after_samples = Vec::new();
        for pair in 0..7 {
            let order = if pair % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            };
            for optimized in order {
                let sample = measure(optimized);
                if optimized {
                    after_samples.push(sample);
                } else {
                    before_samples.push(sample);
                }
            }
        }

        let summary = |samples: &[(usize, usize, usize, usize, f64)]| {
            let mut ms: Vec<f64> = samples.iter().map(|s| s.4).collect();
            ms.sort_by(f64::total_cmp);
            let median_ms = ms[ms.len() / 2];
            let min_ms = ms[0];
            let max_ms = *ms.last().unwrap();
            let mut renders: Vec<usize> = samples.iter().map(|s| s.0).collect();
            renders.sort_unstable();
            let mut shared_calls: Vec<usize> = samples.iter().map(|s| s.1).collect();
            shared_calls.sort_unstable();
            let mut other_renders: Vec<usize> = samples.iter().map(|s| s.2).collect();
            other_renders.sort_unstable();
            let mut anim: Vec<usize> = samples.iter().map(|s| s.3).collect();
            anim.sort_unstable();
            (
                renders[renders.len() / 2],
                shared_calls[shared_calls.len() / 2],
                other_renders[other_renders.len() / 2],
                anim[anim.len() / 2],
                median_ms,
                min_ms,
                max_ms,
            )
        };
        let b = summary(&before_samples);
        let a = summary(&after_samples);
        eprintln!(
            "PERF_SCAN_PROGRESS_BEFORE scan_renders={} shared_changed={} reader_renders={} glide_frames={} median_ms={:.2} spread_ms={:.2}..{:.2}",
            b.0, b.1, b.2, b.3, b.4, b.5, b.6
        );
        eprintln!(
            "PERF_SCAN_PROGRESS_AFTER  scan_renders={} shared_changed={} reader_renders={} glide_frames={} median_ms={:.2} spread_ms={:.2}..{:.2}",
            a.0, a.1, a.2, a.3, a.4, a.5, a.6
        );
        assert!(
            a.0 * 5 < b.0,
            "expected >=5x reduction in scan renders (before={}, after={})",
            b.0,
            a.0
        );
        assert_eq!(a.1, 0);
        assert!(
            a.2 <= 1 && b.2 >= 50,
            "expected non-scan reader renders to drop from ~100 to 0..1 (before={}, after={})",
            b.2,
            a.2
        );
        assert_eq!(a.3, 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rotated_previews_share_one_turned_original_across_settings_variants_and_stay_pixel_equal() {
        let mut page = image::RgbaImage::new(15, 10);
        for (x, y, pixel) in page.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x * 13) as u8, (y * 23) as u8, ((x + y) * 7) as u8, 255]);
        }
        let raw = preview::image_of(page.clone(), 0);
        let raw_key = RawKey {
            basis: crate::scan::job::Basis {
                generation: 1,
                input: std::path::PathBuf::from("synthetic.pdf"),
                file_revision: Some("rev-1".to_owned()),
                copy_of: None,
            },
            page: 1,
            alternate_view: false,
            high_dpi: true,
        };
        let limit = 1024 * 1024 * 64;

        for degrees in [0u16, 90, 180, 270] {
            let mut ws = Workspace::default();
            let expected = preview::image_of(page.clone(), degrees);
            let mut variants = Vec::new();
            for variant in 0..10 {
                let (cached_raw, mut cached_turned) = ws.raw_candidates(&raw_key);
                let (source_raw, turned) = match preview::resolve_turned_original(
                    &mut cached_turned,
                    cached_raw.as_ref(),
                    degrees,
                ) {
                    Some(turned) => (cached_raw, turned),
                    None => {
                        let turned =
                            preview::resolve_turned_original(&mut Vec::new(), Some(&raw), degrees)
                                .expect("rotated from raw");
                        (Some(raw.clone()), turned)
                    }
                };
                ws.cache_original(raw_key.clone(), source_raw, &turned, degrees, limit);
                let key = Key {
                    edits: 0,
                    page: 1,
                    settings: format!("variant-{variant}"),
                    records: 0,
                    generation: 1,
                };
                let built = Arc::new(Rendered::from_turned_parts(
                    key.clone(),
                    turned,
                    degrees,
                    &json!({"rotationDegrees": degrees}),
                    Vec::new(),
                    true,
                ));
                ws.preview_cache
                    .insert(key, built.clone(), built.bytes(), limit);
                variants.push(built);
            }
            let mut unique_ptrs = std::collections::HashSet::new();
            let mut unique_bytes = 0u64;
            for built in &variants {
                assert!(
                    Arc::ptr_eq(&built.original, &variants[0].original),
                    "settings variants at {degrees}° must share one turned original Arc"
                );
                assert_eq!(built.original.size(0), expected.size(0));
                assert_eq!(built.original.as_bytes(0), expected.as_bytes(0));
                if unique_ptrs.insert(Arc::as_ptr(&built.original) as usize) {
                    unique_bytes += preview::image_bytes(&built.original);
                }
            }
            assert_eq!(unique_ptrs.len(), 1);
            assert_eq!(unique_bytes, preview::image_bytes(&expected));
        }

        // Both frames of a cold request must fit one rotated image even
        // before the window can offer a cache hit to the next request.
        let mut turns = Vec::new();
        let mut frame =
            |degrees| preview::resolve_turned_original(&mut turns, Some(&raw), degrees).unwrap();
        let early = frame(90);
        let finished = frame(90);
        assert_eq!(early.id, finished.id);
        let corrected = frame(270);
        assert_ne!(early.id, corrected.id);
        assert_eq!(
            corrected.as_bytes(0),
            preview::image_of(page.clone(), 270).as_bytes(0)
        );

        // Bounded eviction: when a single page's turned original exceeds half the byte limit,
        // inserting the turned variant evicts the older unturned entry rather than growing past limit.
        let mut bounded = Workspace::default();
        let entry_bytes = preview::image_bytes(&raw);
        let turned90 = preview::resolve_turned_original(&mut Vec::new(), Some(&raw), 90).unwrap();
        bounded.cache_original(
            raw_key.clone(),
            Some(raw.clone()),
            &turned90,
            90,
            entry_bytes,
        );
        assert_eq!(bounded.raw_cache.entries.len(), 1);
        assert_eq!(bounded.raw_cache.entries[0].0.1, 90);
        // Next settings variant at 90° still hits the cached turned original without needing raw.
        let (cached_raw, mut cached_turned) = bounded.raw_candidates(&raw_key);
        assert!(cached_raw.is_none());
        let reused = preview::resolve_turned_original(&mut cached_turned, None, 90).unwrap();
        assert!(Arc::ptr_eq(&reused, &turned90));
    }

    #[gpui::test]
    fn free_rebuildable_caches_clears_scan_caches_and_detail_tiles(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
            let raw_shown = preview::image_of(image::RgbaImage::new(10, 10), 0);
            let raw_extra = preview::image_of(image::RgbaImage::new(20, 10), 0);
            let detail_img = preview::image_of(image::RgbaImage::new(30, 10), 0);
            let shown_key = Key {
                edits: 0,
                page: 1,
                settings: "shown".to_owned(),
                records: 0,
                generation: 1,
            };
            let extra_key = Key {
                edits: 0,
                page: 2,
                settings: "extra".to_owned(),
                records: 0,
                generation: 1,
            };
            let raw_key = |page| RawKey {
                basis: crate::scan::job::Basis {
                    generation: 1,
                    input: std::path::PathBuf::from("sample.pdf"),
                    file_revision: Some("rev-1".to_owned()),
                    copy_of: None,
                },
                page,
                alternate_view: false,
                high_dpi: false,
            };
            let shown = Arc::new(Rendered::from_turned_parts(
                shown_key.clone(),
                raw_shown.clone(),
                0,
                &json!({}),
                Vec::new(),
                true,
            ));
            let extra = Arc::new(Rendered::from_turned_parts(
                extra_key.clone(),
                raw_extra.clone(),
                0,
                &json!({}),
                Vec::new(),
                true,
            ));
            let detail_key = DetailKey {
                base: shown_key.clone(),
                viewports: vec![(Half::Full, (0, 0, 1000, 1000))],
            };
            let detail_tile = DetailTile {
                half: Half::Full,
                region: Area::PAGE,
                image: detail_img.clone(),
            };

            let limit = 1024 * 1024;
            // Clear any baseline page tiles planned during `editable_tab` setup so the returned
            // byte count isolates scan cache + detail tile eviction.
            let _ = viewer.free_rebuildable_caches(cx);
            viewer.scan.set_shown_rendered(shown.clone());
            viewer.scan.raw_cache.insert(
                (raw_key(1), 0),
                raw_shown.clone(),
                preview::image_bytes(&raw_shown),
                limit,
            );
            viewer.scan.raw_cache.insert(
                (raw_key(2), 0),
                raw_extra.clone(),
                preview::image_bytes(&raw_extra),
                limit,
            );
            viewer
                .scan
                .preview_cache
                .insert(shown_key, shown.clone(), shown.bytes(), limit);
            viewer
                .scan
                .preview_cache
                .insert(extra_key, extra.clone(), extra.bytes(), limit);
            viewer
                .scan
                .detail
                .set_ready(detail_key.clone(), Some(vec![detail_tile]));

            let freed = viewer.free_rebuildable_caches(cx).0;
            assert!(viewer.scan.raw_cache.entries.is_empty());
            assert!(viewer.scan.preview_cache.entries.is_empty());
            assert!(viewer.scan.detail.shown().is_none());
            assert!(Arc::ptr_eq(viewer.scan.shown_rendered().unwrap(), &shown));
            // Only unshared cached entries (raw_extra + detail_img) count as freed; raw_shown stays
            // live in shown_rendered.
            let expected_freed =
                preview::image_bytes(&raw_extra) + preview::image_bytes(&detail_img);
            assert_eq!(freed, expected_freed);

            // Hiding the tab also drops zoomed detail tiles alongside raw/preview caches.
            viewer.scan.detail.set_ready(
                detail_key,
                Some(vec![DetailTile {
                    half: Half::Full,
                    region: Area::PAGE,
                    image: detail_img,
                }]),
            );
            viewer.set_pane_visible(false);
            assert!(viewer.scan.detail.shown().is_none());
            assert!(Arc::ptr_eq(viewer.scan.shown_rendered().unwrap(), &shown));
        });
    }
}
