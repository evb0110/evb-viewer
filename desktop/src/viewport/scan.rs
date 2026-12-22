//! The scan cleanup workspace (A22, `scan-cleanup`), after Electron's `ScanCleanupWorkspace.vue`: the
//! document's choices beside its pages, the selected page's original with its content boxes, and the
//! cleaned page as the engine previews it. The review it edits belongs to the shared document
//! (`scan::review`), so closing the workspace keeps the choices and the detection.
//!
//! Every control is one row of a list the keyboard walks with Up and Down: Left and Right change a
//! row's value (a choice, a number, an edge of a content box), Enter or Space toggles or activates it,
//! Control or Command with Z and Shift+Z undo and redo the review's edits, and Escape goes back to
//! the reader. A content box can also be dragged by an edge, a corner or its inside.
//!
//! A preview shows the choices it was rendered with; while a newer one renders the older stays,
//! marked as updating, and a preview of other choices, bytes or detection never replaces a newer one.
use super::{Placed, Viewer, thumbnails};
use crate::{
    jobs::{self, Stop},
    ocr::session::fill,
    scan::{
        findings::{self, FindingAnswer},
        job::{self, Layout, Summary},
        review::{Ended, PageRunState, RunEnd},
        settings::{
            AUTO_DEWARP_DEPTH_MAX, AUTO_DEWARP_DEPTH_MIN, Alignment, Binarization, CopyScope,
            Despeckle, Half, LayoutMode, MANUAL_SKEW_MAX_DEGREES, MANUAL_SKEW_MIN_DEGREES,
            MARGIN_MAX_MM, Margins, Options, OutputMode, PageLayout, PageOverride, PictureZone,
            PictureZoneLayer, ReadingOrder, Rect, Split, ZonePolygon,
        },
    },
    shell::{settings::Settings, theme::Theme},
    tiles::{self, TileKey},
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, FocusHandle, KeyDownEvent, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Role,
    ScrollDelta, ScrollEvent, SharedString, Task, Window, canvas, div, fill as fill_quad, point,
    prelude::*, px, rgb, size,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

const RAIL: f32 = 320.;
const PAGE_LIST: f32 = 176.;
/// Under Stable's 40rem the settings go below the preview, beside an 8rem page
/// column, and the two keep its 16rem and 12rem heights.
const NARROW_PANE: f32 = 640.;
const NARROW_PAGE_LIST: f32 = 128.;
const NARROW_PREVIEW_HEIGHT: f32 = 256.;
const NARROW_SETTINGS_HEIGHT: f32 = 192.;
/// Scan-cleanup thumbnail rail geometry (PR-S14, reuses B4 thumbnail lane & policies).
const SCAN_RAIL_MARGIN: f32 = 8.0;
const SCAN_RAIL_GAP: f32 = 12.0;
const SCAN_RAIL_LABEL_HEIGHT: f32 = 42.0;
const SCAN_RAIL_SCROLLBAR: f32 = 8.0;
const SCAN_RAIL_MIN_THUMB: f64 = 24.0;
/// A preview starts once the choices rest this long, so a run of steps renders once.
const SETTLE: Duration = Duration::from_millis(200);
/// Zoomed high-DPI detail tile debounce over the retained base preview (PR-S12).
const DETAIL_SETTLE: Duration = Duration::from_millis(250);
/// Bounded preview cache capacities (PR-S13).
const RAW_CACHE_LIMIT: usize = 32;
const PREVIEW_CACHE_LIMIT: usize = 24;
/// Preview zoom bounds and step (PR-S12: 1.0 = Fit, up to 4.0 = 400%).
const PREVIEW_ZOOM_MIN: f32 = 1.0;
const PREVIEW_ZOOM_MAX: f32 = 4.0;
const PREVIEW_ZOOM_STEP: f32 = 0.25;
/// One keyboard step of a content box edge, as a share of the page.
const NUDGE: f64 = 0.005;
/// How near an edge or corner a press grips it.
const GRIP: f32 = 8.;
/// The smallest content box a drag leaves, as a share of the page.
const MIN_BOX: f64 = 0.02;
/// Minimum pointer travel before a press on the cleaned page becomes a placement drag.
const PLACEMENT_DRAG_THRESHOLD: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

impl Side {
    const ALL: [Self; 4] = [Self::Left, Self::Top, Self::Right, Self::Bottom];

    fn direction_key(self) -> &'static str {
        match self {
            Self::Left => "scanCleanup.preview.resizeDirections.w",
            Self::Top => "scanCleanup.preview.resizeDirections.n",
            Self::Right => "scanCleanup.preview.resizeDirections.e",
            Self::Bottom => "scanCleanup.preview.resizeDirections.s",
        }
    }

    fn margin_key(self) -> &'static str {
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
enum EditScope {
    #[default]
    Page,
    Selected,
    All,
}

impl EditScope {
    const ALL: &[Self] = &[Self::Page, Self::Selected, Self::All];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScopeValue<T> {
    Empty,
    Uniform(T),
    Mixed,
}

fn resolve_mixed<T: PartialEq>(values: impl IntoIterator<Item = T>) -> ScopeValue<T> {
    let mut iter = values.into_iter();
    let Some(first) = iter.next() else {
        return ScopeValue::Empty;
    };
    if iter.all(|v| v == first) {
        ScopeValue::Uniform(first)
    } else {
        ScopeValue::Mixed
    }
}

/// Keyboard step for manual deskew angle (`Act::PageSkew`, PR-S10).
const SKEW_STEP_DEGREES: f64 = 0.5;
/// Keyboard step for auto-dewarp depth (`Act::DewarpDepth`, PR-S09).
const DEWARP_DEPTH_STEP: f64 = 0.5;

fn round_tenth(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

fn step_dewarp_depth(current: Option<f64>, delta: i32) -> f64 {
    let base = current.unwrap_or(1.0);
    round_tenth(
        (base + f64::from(delta) * DEWARP_DEPTH_STEP)
            .clamp(AUTO_DEWARP_DEPTH_MIN, AUTO_DEWARP_DEPTH_MAX),
    )
}

fn step_manual_skew(current: Option<f64>, delta: i32) -> f64 {
    round_tenth(
        (current.unwrap_or(0.0) + f64::from(delta) * SKEW_STEP_DEGREES)
            .clamp(MANUAL_SKEW_MIN_DEGREES, MANUAL_SKEW_MAX_DEGREES),
    )
}

const FIXED_ALIGNMENTS: [Alignment; 9] = [
    Alignment::TopLeft,
    Alignment::TopCenter,
    Alignment::TopRight,
    Alignment::CenterLeft,
    Alignment::Center,
    Alignment::CenterRight,
    Alignment::BottomLeft,
    Alignment::BottomCenter,
    Alignment::BottomRight,
];

fn alignment_grid_pos(alignment: Alignment) -> (i32, i32) {
    match alignment {
        Alignment::TopLeft => (0, 0),
        Alignment::TopCenter => (1, 0),
        Alignment::TopRight => (2, 0),
        Alignment::CenterLeft => (0, 1),
        Alignment::Center | Alignment::Ink => (1, 1),
        Alignment::CenterRight => (2, 1),
        Alignment::BottomLeft => (0, 2),
        Alignment::BottomCenter => (1, 2),
        Alignment::BottomRight => (2, 2),
    }
}

fn alignment_at_grid(col: i32, row: i32) -> Alignment {
    let idx = (row.clamp(0, 2) * 3 + col.clamp(0, 2)) as usize;
    FIXED_ALIGNMENTS[idx]
}

fn alignment_from_normalized(nx: f64, ny: f64) -> Alignment {
    let col = if nx < 1.0 / 3.0 {
        0
    } else if nx < 2.0 / 3.0 {
        1
    } else {
        2
    };
    let row = if ny < 1.0 / 3.0 {
        0
    } else if ny < 2.0 / 3.0 {
        1
    } else {
        2
    };
    alignment_at_grid(col, row)
}

fn nudge_alignment(current: Alignment, dx: i32, dy: i32) -> Alignment {
    let (col, row) = alignment_grid_pos(current);
    alignment_at_grid(col + dx, row + dy)
}

fn alignment_anchor_point(alignment: Alignment) -> Option<(f32, f32)> {
    if alignment == Alignment::Ink {
        return None;
    }
    let (col, row) = alignment_grid_pos(alignment);
    let coords = [0.15_f32, 0.5_f32, 0.85_f32];
    Some((coords[col as usize], coords[row as usize]))
}

/// Active zone drawing tool on the Original view (PR-S08).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum ZoneToolMode {
    #[default]
    Off,
    Picture,
    Fill,
}

impl ZoneToolMode {
    const ALL: &[Self] = &[Self::Off, Self::Picture, Self::Fill];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ZoneKind {
    Picture,
    Fill,
}

fn clamp_split_x(x: f64) -> f64 {
    ((x.clamp(findings::MANUAL_SPLIT_MIN, findings::MANUAL_SPLIT_MAX)) * 1000.0).round() / 1000.0
}

fn zone_layer_key(layer: PictureZoneLayer) -> &'static str {
    match layer {
        PictureZoneLayer::Painter2 => "scanCleanup.zones.advanced.layers.painter2",
        PictureZoneLayer::Eraser1 => "scanCleanup.zones.advanced.layers.eraser1",
        PictureZoneLayer::Eraser3 => "scanCleanup.zones.advanced.layers.eraser3",
    }
}

fn zone_bounds_from_drag(start: (f64, f64), now: (f64, f64)) -> Area {
    let x0 = start.0.min(now.0).clamp(0.0, 1.0);
    let y0 = start.1.min(now.1).clamp(0.0, 1.0);
    let x1 = start.0.max(now.0).clamp(0.0, 1.0);
    let y1 = start.1.max(now.1).clamp(0.0, 1.0);
    Area {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Back,
    Undo,
    Redo,
    ZoomOut,
    ZoomReset,
    ZoomIn,
    Detection,
    CleanUp,
    CleanUpPage,
    StopRun,
    Output,
    Binarization,
    Layout,
    ReadingOrder,
    Crop,
    SkipBlank,
    MatchSize,
    Alignment,
    Margin(Side),
    Lossless,
    Illumination,
    Dewarp,
    DewarpDepth,
    Despeckle,
    Thickness,
    ResetDocument,
    Page,
    PrevFlagged,
    NextFlagged,
    FindingAction(FindingAnswer),
    PageScope,
    CopyToScope,
    Rotation,
    PageSkew,
    PageLayout,
    ManualSplit,
    PageOutput,
    Include,
    PageMargin(Side),
    ResetPageMargins,
    PagePlacement(Half),
    ZoneMode,
    ZoneLayer,
    AddZone,
    ZoneItem(ZoneKind, usize),
    DeleteZone,
    ContentBox(Half),
    Edge(Half, Side),
    ResetPage,
}

impl Act {
    fn id(self) -> SharedString {
        SharedString::from(
            format!("scan-{self:?}")
                .to_lowercase()
                .replace([' ', '(', ')', ','], "-"),
        )
    }
}

struct Row {
    act: Act,
    label: String,
    value: String,
    toggled: Option<accesskit::Toggled>,
    enabled: bool,
    /// A heading shown above the row.
    section: Option<String>,
    /// An explanatory notice shown above the row (such as a page finding hint).
    notice: Option<String>,
}

/// A rectangle in normalized coordinates of the turned page.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Area {
    fn side(&self, side: Side) -> f64 {
        match side {
            Side::Left => self.x,
            Side::Top => self.y,
            Side::Right => self.x + self.w,
            Side::Bottom => self.y + self.h,
        }
    }

    /// Intersects `self` with `within`, clamping to a valid box inside `within` that is never wider
    /// or taller than `within`.
    fn clamped_to(self, within: Area) -> Area {
        let right_max = within.x + within.w;
        let bottom_max = within.y + within.h;
        let x0 = self.x.clamp(within.x, right_max);
        let y0 = self.y.clamp(within.y, bottom_max);
        let x1 = (self.x + self.w).clamp(within.x, right_max);
        let y1 = (self.y + self.h).clamp(within.y, bottom_max);
        let min_w = MIN_BOX.min(within.w.max(0.0));
        let min_h = MIN_BOX.min(within.h.max(0.0));
        let (x, w) = if x1 - x0 >= min_w {
            (x0, x1 - x0)
        } else {
            let x = x0.min((right_max - min_w).max(within.x));
            (x, min_w)
        };
        let (y, h) = if y1 - y0 >= min_h {
            (y0, y1 - y0)
        } else {
            let y = y0.min((bottom_max - min_h).max(within.y));
            (y, min_h)
        };
        Area { x, y, w, h }
    }

    /// Moves one side to `to`, kept inside `within` and at least `MIN_BOX` from the opposite side.
    fn with_side(self, side: Side, to: f64, within: Area) -> Area {
        let area = self.clamped_to(within);
        let (mut l, mut t, mut r, mut b) = (area.x, area.y, area.x + area.w, area.y + area.h);
        match side {
            Side::Left => l = to.clamp(within.x, (r - MIN_BOX).max(within.x)),
            Side::Top => t = to.clamp(within.y, (b - MIN_BOX).max(within.y)),
            Side::Right => {
                r = to.clamp((l + MIN_BOX).min(within.x + within.w), within.x + within.w)
            }
            Side::Bottom => {
                b = to.clamp((t + MIN_BOX).min(within.y + within.h), within.y + within.h)
            }
        }
        Area {
            x: l,
            y: t,
            w: (r - l).max(0.0),
            h: (b - t).max(0.0),
        }
    }

    fn moved(self, dx: f64, dy: f64, within: Area) -> Area {
        let area = self.clamped_to(within);
        let max_x = (within.x + within.w - area.w).max(within.x);
        let max_y = (within.y + within.h - area.h).max(within.y);
        Area {
            x: (area.x + dx).clamp(within.x, max_x),
            y: (area.y + dy).clamp(within.y, max_y),
            ..area
        }
    }
}

/// One cleaned output of the shown preview.
struct Shown {
    half: Half,
    image: Arc<RenderImage>,
    mode: OutputMode,
    /// Where this output's source lies on the turned page.
    region: Area,
    /// The box the engine measured or was given, relative to the page.
    content: Option<Area>,
    /// Where the cleaned raster sits on the output canvas (`0..1`, `x`/`y` may be negative when
    /// intrinsic overflow extends past the canvas edge), for detail tile alignment (PR-S12).
    canvas_content: Area,
    /// `(left, right)` fractions of `canvas_content.w` excluded by spine fold clipping.
    fold_clip: (f64, f64),
}

/// What a preview was rendered from: a newer key replaces it, an older never does.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Key {
    page: u32,
    settings: String,
    /// The records it read, by identity: none while detection had none for these choices.
    records: usize,
    generation: u64,
}

/// Identifies a zoomed detail tile render over a retained base preview (PR-S12).
#[derive(Clone, PartialEq, Eq, Debug)]
struct DetailKey {
    base: Key,
    /// Quantized visible viewport `(x%, y%, w%, h%)` in 0..=100.
    viewport_pct: (u16, u16, u16, u16),
}

/// A high-DPI detail tile painted over its retained base output (PR-S12).
struct DetailTile {
    half: Half,
    /// Region within the output's cleaned content area (`0..1`).
    region: Area,
    image: Arc<RenderImage>,
}

struct Rendered {
    key: Key,
    original: Arc<RenderImage>,
    /// The turned page's size in pixels of `original`.
    turned: (u32, u32),
    rotation: u16,
    outputs: Vec<Shown>,
    detected: bool,
}

/// Bounded LRU cache keyed by `K` (most recently used at the back, PR-S13).
struct LruCache<K, V> {
    limit: usize,
    entries: Vec<(K, V)>,
}

impl<K: PartialEq, V: Clone> LruCache<K, V> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            entries: Vec::new(),
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let idx = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(idx);
        let value = entry.1.clone();
        self.entries.push(entry);
        Some(value)
    }

    fn insert(&mut self, key: K, value: V) {
        if let Some(idx) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(idx);
        }
        self.entries.push((key, value));
        while self.entries.len() > self.limit {
            self.entries.remove(0);
        }
    }

    fn retain(&mut self, mut predicate: impl FnMut(&K) -> bool) {
        self.entries.retain(|(k, _)| predicate(k));
    }
}

fn clamp_preview_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return PREVIEW_ZOOM_MIN;
    }
    ((zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX)) * 100.0).round() / 100.0
}

fn preview_pan_limit(zoom: f32) -> f32 {
    ((zoom - 1.0) / 2.0).max(0.0)
}

fn clamp_preview_pan(zoom: f32, pan: (f32, f32)) -> (f32, f32) {
    let limit = preview_pan_limit(zoom);
    (pan.0.clamp(-limit, limit), pan.1.clamp(-limit, limit))
}

fn zoomed_bounds(fitted: Bounds<Pixels>, zoom: f32, pan: (f32, f32)) -> Bounds<Pixels> {
    if zoom <= 1.001 {
        return fitted;
    }
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    let (zw, zh) = (fw * zoom, fh * zoom);
    let (px_off, py_off) = clamp_preview_pan(zoom, pan);
    let ox = f32::from(fitted.origin.x) + (fw - zw) * 0.5 + px_off * fw;
    let oy = f32::from(fitted.origin.y) + (fh - zh) * 0.5 + py_off * fh;
    Bounds::new(point(px(ox), px(oy)), size(px(zw), px(zh)))
}

/// Normalized visible sub-region of a zoomed preview at `(zoom, pan)` (PR-S12).
fn visible_detail_viewport(zoom: f32, pan: (f32, f32)) -> Area {
    let z = clamp_preview_zoom(zoom);
    if z <= 1.001 {
        return Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
    }
    let (px_off, py_off) = clamp_preview_pan(z, pan);
    let span = f64::from(1.0 / z);
    let x = (0.5 - span * 0.5 - f64::from(px_off / z)).clamp(0.0, 1.0 - span);
    let y = (0.5 - span * 0.5 - f64::from(py_off / z)).clamp(0.0, 1.0 - span);
    Area {
        x,
        y,
        w: span.min(1.0 - x),
        h: span.min(1.0 - y),
    }
}

fn quantize_viewport(area: Area) -> (u16, u16, u16, u16) {
    let q = |v: f64| (v.clamp(0.0, 1.0) * 100.0).round() as u16;
    let x = q(area.x).min(99);
    let y = q(area.y).min(99);
    let w = q(area.w).clamp(1, 100 - x);
    let h = q(area.h).clamp(1, 100 - y);
    (x, y, w, h)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grip {
    Move,
    Side(Side),
    Corner(Side, Side),
}

struct Drag {
    half: Half,
    grip: Grip,
    start: Point<Pixels>,
    from: Area,
    now: Area,
}

/// An in-progress placement drag on a cleaned output canvas (PR-S11).
struct PlacementDrag {
    half: Half,
    bounds: Bounds<Pixels>,
    start: Point<Pixels>,
    from: Option<Alignment>,
    hover: Alignment,
    moved: bool,
}

/// An in-progress spread cutter drag on the Original view (PR-S07).
struct CutterDrag {
    start_x: f64,
    now_x: f64,
    rotation: u16,
}

/// An in-progress manual zone rectangle drag on the Original view (PR-S08).
struct ZoneDrag {
    kind: ZoneKind,
    start: (f64, f64),
    now: (f64, f64),
    rotation: u16,
}

/// One mounted virtualized row in the scan-cleanup thumbnail rail (PR-S14).
#[derive(Clone)]
struct ScanRailItem {
    page: u32,
    position: usize,
    bounds: Bounds<Pixels>,
    visible: bool,
    key: Option<TileKey>,
}

#[derive(Clone, Copy)]
struct ScanRailBar {
    viewport: f64,
    range: f64,
    top: f64,
    length: f64,
}

impl ScanRailBar {
    fn new(viewport: f64, content: f64, scroll: f64) -> Option<Self> {
        if content <= viewport || viewport <= SCAN_RAIL_MIN_THUMB {
            return None;
        }
        let range = content - viewport;
        let length = (viewport * viewport / content).max(SCAN_RAIL_MIN_THUMB);
        let top = (viewport - length) * (scroll / range).clamp(0.0, 1.0);
        Some(Self {
            viewport,
            range,
            top,
            length,
        })
    }

    fn scroll_at(&self, y: f64, grab: f64) -> f64 {
        ((y - grab) / (self.viewport - self.length).max(1.0)).clamp(0.0, 1.0) * self.range
    }

    fn page_delta(&self, y: f64) -> f64 {
        if y < self.top {
            -self.viewport
        } else if y >= self.top + self.length {
            self.viewport
        } else {
            0.0
        }
    }
}

/// Virtualized scan-cleanup thumbnail rail state (PR-S14).
#[derive(Default)]
struct ScanRail {
    scroll: f32,
    followed_page: u32,
    needs_review_only: bool,
    origin: Point<Pixels>,
    shown: Option<Bounds<Pixels>>,
    items: Vec<ScanRailItem>,
    wanted_visible: Vec<TileKey>,
    wanted_overscan: Vec<TileKey>,
    /// `(page, row_top, thumb_height)` for each currently displayed page.
    tops: Vec<(u32, f64, f64)>,
    content_height: f64,
    thumb_drag: Option<f64>,
    reveal: super::thumbnails::ThumbnailReveal,
}

impl ScanRail {
    fn row_total_height(thumb_height: f64) -> f64 {
        thumb_height + f64::from(SCAN_RAIL_LABEL_HEIGHT)
    }

    fn range_for_band(&self, min_y: f64, max_y: f64) -> std::ops::Range<usize> {
        let start = self
            .tops
            .partition_point(|&(_, top, height)| top + Self::row_total_height(height) < min_y);
        let end = self.tops.partition_point(|&(_, top, _)| top <= max_y);
        start..end.max(start)
    }

    fn bar(&self) -> Option<ScanRailBar> {
        let shown = self.shown?;
        ScanRailBar::new(
            f64::from(f32::from(shown.size.height)),
            self.content_height,
            f64::from(self.scroll),
        )
    }
}

/// Computes the ordered 1-based pages shown in the scan-cleanup rail (PR-S14).
/// When `needs_review_only` is active, keeps `leader` visible so answering its finding
/// does not pull the row out from under the user until another page leads.
fn scan_rail_displayed_pages(
    total: u32,
    flagged: &[u32],
    needs_review_only: bool,
    leader: u32,
) -> Vec<u32> {
    if !needs_review_only {
        return (1..=total).collect();
    }
    let mut set = BTreeSet::new();
    for &page in flagged {
        if page >= 1 && page <= total {
            set.insert(page);
        }
    }
    if leader >= 1 && leader <= total {
        set.insert(leader);
    }
    set.into_iter().collect()
}

/// The pages toggled by a row's quick Exclude/Include eye button: acts on the full multi-page
/// selection when the clicked page is part of it, otherwise only on that page (`eyeTargetsSelection`).
fn scan_rail_exclude_targets(page: u32, selected: &BTreeSet<u32>) -> Vec<u32> {
    if selected.len() >= 2 && selected.contains(&page) {
        selected.iter().copied().collect()
    } else {
        vec![page]
    }
}

/// Resolves the effective output mode displayed for a thumbnail row (`displayedOutputMode`).
fn scan_rail_effective_mode(
    options: &Options,
    own: &PageOverride,
    record: Option<&job::PageRecord>,
) -> OutputMode {
    if let Some(mode) = own.output_mode_override {
        return mode;
    }
    if options.output_mode != OutputMode::Auto {
        return options.output_mode;
    }
    record
        .and_then(|r| r.recommended)
        .unwrap_or(OutputMode::Auto)
}

/// Concise status line under one scan-cleanup thumbnail (`statusSummary` in `ScanCleanupThumbnailRail.vue`).
fn scan_rail_row_summary(
    options: &Options,
    own: &PageOverride,
    record: Option<&job::PageRecord>,
    run_state: PageRunState,
    strings: &crate::shell::catalog::Strings,
) -> String {
    if own.excluded {
        return strings.text("scanCleanup.pages.excludedBadge").to_owned();
    }
    if run_state == PageRunState::Detecting && record.is_none() {
        return strings.text("scanCleanup.pages.detecting").to_owned();
    }
    let mut parts = Vec::new();
    let layout_key = match own.layout_override {
        PageLayout::Single => Some("scanCleanup.pages.override.single"),
        PageLayout::Spread => Some("scanCleanup.pages.override.spread"),
        PageLayout::KeepLeft => Some("scanCleanup.pages.override.keepLeft"),
        PageLayout::KeepRight => Some("scanCleanup.pages.override.keepRight"),
        PageLayout::Auto => record.map(|r| match r.layout {
            Layout::Single => "scanCleanup.pages.classification.single",
            Layout::Spread => "scanCleanup.pages.classification.spread",
            Layout::Offcut => "scanCleanup.pages.classification.offcut",
        }),
    };
    if let Some(key) = layout_key {
        parts.push(strings.text(key).to_owned());
    }
    if !options.preserve_original_quality {
        let mode = scan_rail_effective_mode(options, own, record);
        if mode != OutputMode::Auto {
            parts.push(strings.text(short_mode_key(mode)).to_owned());
        }
    }
    if own.rotation_degrees != 0 {
        parts.push(format!("{}°", own.rotation_degrees));
    }
    parts.join(" · ")
}

/// Honest header count badge and accessible label for the scan-cleanup page rail (PR-S14).
fn scan_rail_count_badge(
    displayed: usize,
    total: u32,
    filtered: bool,
    strings: &crate::shell::catalog::Strings,
) -> (String, String) {
    let total_label = strings.count("scanCleanup.pages.count", total as usize);
    if filtered && displayed != total as usize {
        (
            format!("{displayed}/{total}"),
            format!("{displayed} / {total_label}"),
        )
    } else {
        (total.to_string(), total_label)
    }
}

pub(super) struct Workspace {
    open: bool,
    focus: Option<FocusHandle>,
    /// Whether the pane is under `NARROW_PANE`, as measured at the last frame.
    narrow: bool,
    row: usize,
    page: u32,
    /// Selected 1-based page numbers for multi-page bulk editing (PR-S06).
    selected: BTreeSet<u32>,
    /// Anchor page for Shift+click range selection.
    anchor: Option<u32>,
    /// Active scope for per-page controls.
    scope: EditScope,
    /// Target scope for "Copy this page's settings to…".
    copy_scope: CopyScope,
    /// Shown preview (`Arc` shared with `preview_cache` for zero-copy reuse, PR-S13).
    shown: Option<Arc<Rendered>>,
    /// Per-page raw original cache keyed by `(generation, page)` across setting changes (PR-S13).
    raw_cache: LruCache<(u64, u32), Arc<image::RgbaImage>>,
    /// Per-page rendered preview cache across page navigation & undo (PR-S13).
    preview_cache: LruCache<Key, Arc<Rendered>>,
    /// The preview asked for and its stop, while it is waited for or renders.
    pending: Option<(Key, Stop)>,
    failed: Option<(Key, String)>,
    /// Preview zoom factor (`1.0` = Fit, up to `4.0`) and normalized pan offset (PR-S12).
    zoom: f32,
    pan: (f32, f32),
    /// Zoomed high-DPI detail tiles rendered over the retained base preview (PR-S12).
    detail_shown: Option<(DetailKey, Vec<DetailTile>)>,
    detail_pending: Option<(DetailKey, Stop)>,
    detail_failed: Option<DetailKey>,
    _detail: Option<Task<()>>,
    drag: Option<Drag>,
    /// In-progress spread cutter drag on the Original view (PR-S07).
    cutter_drag: Option<CutterDrag>,
    /// Active manual zone tool mode, layer, selection and draft drag (PR-S08).
    zone_mode: ZoneToolMode,
    zone_layer: PictureZoneLayer,
    selected_zone: Option<(ZoneKind, usize)>,
    zone_drag: Option<ZoneDrag>,
    /// In-progress drag on a cleaned output canvas to snap its placement anchor (PR-S11).
    placement_drag: Option<PlacementDrag>,
    /// Output half focused on the cleaned preview for arrow-key placement nudging (PR-S11).
    active_placement: Option<Half>,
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
    /// Virtualized thumbnail page rail state (PR-S14).
    rail: ScanRail,
    _preview: Option<Task<()>>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            open: false,
            focus: None,
            narrow: false,
            row: 0,
            page: 0,
            selected: BTreeSet::new(),
            anchor: None,
            scope: EditScope::Page,
            copy_scope: CopyScope::All,
            shown: None,
            raw_cache: LruCache::new(RAW_CACHE_LIMIT),
            preview_cache: LruCache::new(PREVIEW_CACHE_LIMIT),
            pending: None,
            failed: None,
            zoom: PREVIEW_ZOOM_MIN,
            pan: (0.0, 0.0),
            detail_shown: None,
            detail_pending: None,
            detail_failed: None,
            _detail: None,
            drag: None,
            cutter_drag: None,
            zone_mode: ZoneToolMode::Off,
            zone_layer: PictureZoneLayer::Painter2,
            selected_zone: None,
            zone_drag: None,
            placement_drag: None,
            active_placement: None,
            output_bounds: Vec::new(),
            image: None,
            logged: String::new(),
            measured: None,
            refused: None,
            rail: ScanRail::default(),
            _preview: None,
        }
    }
}

impl Workspace {
    /// Retires any in-flight preview render so its late completion or failure cannot replace a
    /// good shown/cached preview (§7 B6 Second review).
    fn retire_pending(&mut self) {
        if let Some((_, stop)) = self.pending.take() {
            stop.stop();
        }
        self._preview = None;
    }

    fn retire_detail(&mut self) {
        if let Some((_, stop)) = self.detail_pending.take() {
            stop.stop();
        }
        self._detail = None;
    }

    fn clear_detail(&mut self) {
        self.retire_detail();
        self.detail_shown = None;
        self.detail_failed = None;
    }

    /// Satisfies `key` from `shown` or `preview_cache` when possible, retiring any in-flight
    /// `pending` preview so a late failure for an abandoned key never taints the good preview
    /// (PR-S13, §7 B6 Second review). Returns `true` when no new render needs to be scheduled.
    fn satisfy_or_keep_preview(&mut self, key: &Key) -> bool {
        if self.shown.as_ref().is_some_and(|s| s.key == *key) {
            self.retire_pending();
            self.failed = None;
            return true;
        }
        if let Some(cached) = self.preview_cache.get(key) {
            self.retire_pending();
            self.clear_detail();
            self.shown = Some(cached);
            self.failed = None;
            return true;
        }
        self.pending.as_ref().is_some_and(|(k, _)| *k == *key)
            || self.failed.as_ref().is_some_and(|(k, _)| *k == *key)
    }

    /// Applies a finished preview render only if `key` is still the active `pending` request.
    fn settle_preview_result(
        &mut self,
        key: &Key,
        result: Result<Arc<Rendered>, Option<String>>,
    ) -> bool {
        if self.pending.as_ref().map(|(k, _)| k) != Some(key) {
            return false;
        }
        self.pending = None;
        match result {
            Ok(rendered) => {
                self.preview_cache.insert(key.clone(), rendered.clone());
                self.clear_detail();
                self.shown = Some(rendered);
                self.failed = None;
            }
            Err(None) => {}
            Err(Some(code)) => {
                self.failed = Some((key.clone(), code));
            }
        }
        true
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn output_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoDescription",
        OutputMode::Bw => "scanCleanup.output.bw",
        OutputMode::Mixed => "scanCleanup.output.mixed",
        OutputMode::Grayscale => "scanCleanup.output.grayscale",
        OutputMode::Color => "scanCleanup.output.color",
    }
}

fn short_mode_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoShort",
        OutputMode::Bw => "scanCleanup.output.bwShort",
        OutputMode::Mixed => "scanCleanup.output.mixedShort",
        OutputMode::Grayscale => "scanCleanup.output.grayscaleShort",
        OutputMode::Color => "scanCleanup.output.colorShort",
    }
}

fn binarization_key(method: Binarization) -> &'static str {
    match method {
        Binarization::Auto => "scanCleanup.advanced.binarization.auto",
        Binarization::Otsu => "scanCleanup.advanced.binarization.otsu",
        Binarization::Sauvola => "scanCleanup.advanced.binarization.sauvola",
        Binarization::Wolf => "scanCleanup.advanced.binarization.wolf",
    }
}

fn layout_key(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Auto => "scanCleanup.layout.auto",
        LayoutMode::ForceSingle => "scanCleanup.layout.single",
        LayoutMode::ForceTwoPage => "scanCleanup.layout.twoPage",
    }
}

fn alignment_key(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Ink => "scanCleanup.pageSize.ink",
        Alignment::TopLeft => "scanCleanup.pageSize.topLeft",
        Alignment::TopCenter => "scanCleanup.pageSize.topCenter",
        Alignment::TopRight => "scanCleanup.pageSize.topRight",
        Alignment::CenterLeft => "scanCleanup.pageSize.centerLeft",
        Alignment::Center => "scanCleanup.pageSize.center",
        Alignment::CenterRight => "scanCleanup.pageSize.centerRight",
        Alignment::BottomLeft => "scanCleanup.pageSize.bottomLeft",
        Alignment::BottomCenter => "scanCleanup.pageSize.bottomCenter",
        Alignment::BottomRight => "scanCleanup.pageSize.bottomRight",
    }
}

fn despeckle_key(level: Despeckle) -> &'static str {
    match level {
        Despeckle::Off => "scanCleanup.advanced.despeckle.off",
        Despeckle::Cautious => "scanCleanup.advanced.despeckle.cautious",
        Despeckle::Normal => "scanCleanup.advanced.despeckle.normal",
        Despeckle::Aggressive => "scanCleanup.advanced.despeckle.aggressive",
    }
}

fn copy_scope_key(scope: CopyScope) -> &'static str {
    match scope {
        CopyScope::All => "scanCleanup.settings.applyScopes.allPages",
        CopyScope::Selected => "scanCleanup.settings.applyScopes.selectedPages",
        CopyScope::FromHere => "scanCleanup.settings.applyScopes.fromHere",
        CopyScope::EveryOther => "scanCleanup.settings.applyScopes.everyOther",
    }
}

fn page_layout_key(layout: PageLayout) -> &'static str {
    match layout {
        PageLayout::Auto => "scanCleanup.pages.override.auto",
        PageLayout::Single => "scanCleanup.pages.override.single",
        PageLayout::Spread => "scanCleanup.pages.override.spread",
        PageLayout::KeepLeft => "scanCleanup.pages.override.keepLeft",
        PageLayout::KeepRight => "scanCleanup.pages.override.keepRight",
    }
}

fn half_key(half: Half) -> &'static str {
    match half {
        Half::Full => "scanCleanup.preview.outputHalf.full",
        Half::Left => "scanCleanup.preview.outputHalf.left",
        Half::Right => "scanCleanup.preview.outputHalf.right",
    }
}

/// The value after `current` in `all`, `delta` steps on, wrapping.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, delta: i32) -> T {
    let index = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    let len = all.len() as i32;
    all[(index + delta).rem_euclid(len) as usize]
}

fn number(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

/// Where a detail render lies on its output (`0..1`). The engine renders the
/// whole page, with no region, where it cannot crop (manual zones, mixed mode).
fn detail_area(metadata: &Value) -> Option<Area> {
    let region = &metadata["renderRegion"];
    let out_w = metadata["outputWidthPx"].as_f64()?;
    let out_h = metadata["outputHeightPx"].as_f64()?;
    if out_w <= 0.0 || out_h <= 0.0 {
        return None;
    }
    if !region.is_object() {
        return Some(Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        });
    }
    Some(Area {
        x: (number(region, "xPx") / out_w).clamp(0.0, 1.0),
        y: (number(region, "yPx") / out_h).clamp(0.0, 1.0),
        w: (number(region, "widthPx") / out_w).clamp(0.0, 1.0),
        h: (number(region, "heightPx") / out_h).clamp(0.0, 1.0),
    })
}

/// The engine's description of one output, on the turned page: its source region and its box.
fn placed(metadata: &Value, rotation: u16) -> Option<(Area, Option<Area>)> {
    let (mut w, mut h) = (
        number(metadata, "inputWidthPx"),
        number(metadata, "inputHeightPx"),
    );
    if rotation % 180 == 90 {
        std::mem::swap(&mut w, &mut h);
    }
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let region = &metadata["sourceRegion"];
    let region = Area {
        x: number(region, "xPx") / w,
        y: number(region, "yPx") / h,
        w: number(region, "widthPx") / w,
        h: number(region, "heightPx") / h,
    };
    // Relative to the region's origin, in the whole page's units (`resolveNormalizedContentBox`).
    let content = metadata["contentBox"].as_object().map(|_| {
        let content = &metadata["contentBox"];
        Area {
            x: region.x + number(content, "xPx") / w,
            y: region.y + number(content, "yPx") / h,
            w: number(content, "widthPx") / w,
            h: number(content, "heightPx") / h,
        }
    });
    Some((region, content))
}

fn image_of(mut rgba: image::RgbaImage, rotation: u16) -> Arc<RenderImage> {
    rgba = match rotation {
        90 => image::imageops::rotate90(&rgba),
        180 => image::imageops::rotate180(&rgba),
        270 => image::imageops::rotate270(&rgba),
        _ => rgba,
    };
    super::rgba_to_bgra(&mut rgba);
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

impl Rendered {
    fn from_parts(
        key: Key,
        original: &image::RgbaImage,
        page_metadata: &Value,
        outputs: Vec<job::PreviewOutput>,
        detected: bool,
    ) -> Self {
        let rotation = page_metadata["rotationDegrees"].as_u64().unwrap_or(0) as u16 % 360;
        let turned = if rotation % 180 == 90 {
            (original.height(), original.width())
        } else {
            (original.width(), original.height())
        };
        let outputs = outputs
            .into_iter()
            .filter_map(|output| {
                let half = output.half();
                let (region, content) = placed(&output.metadata, rotation)?;
                let mode = serde_json::from_value(output.metadata["outputMode"].clone()).ok()?;
                let placement = output.placement();
                let (cx, cy, cw, ch) = placement.normalized_content_rect();
                let canvas_content = Area {
                    x: cx,
                    y: cy,
                    w: cw,
                    h: ch,
                };
                let fold_clip = placement.fold_clip_fractions();
                Some(Shown {
                    half,
                    image: image_of(output.composed(), 0),
                    mode,
                    region,
                    content,
                    canvas_content,
                    fold_clip,
                })
            })
            .collect();
        Self {
            key,
            original: image_of(original.clone(), rotation),
            turned,
            rotation,
            outputs,
            detected,
        }
    }
}

impl Viewer {
    /// Applies a wheel scroll delta to the scan-cleanup thumbnail rail using the
    /// shared reader wheel normalization (`wheel::pixel_delta`).
    pub(super) fn scroll_scan_rail_wheel(&mut self, delta: gpui::ScrollDelta) -> f32 {
        let delta = super::wheel::pixel_delta(delta);
        self.scan.rail.scroll -= f32::from(delta.y);
        self.scan.rail.scroll
    }
    pub(super) fn scan_open(&self) -> bool {
        self.scan.open
    }

    pub(super) fn toggle_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.open {
            self.close_scan(window, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        let page = self.page.max(1) as u32;
        self.scan = Workspace {
            open: true,
            focus: Some(focus.clone()),
            page,
            selected: BTreeSet::from([page]),
            anchor: Some(page),
            ..Default::default()
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.open_scan(pages, cx));
        window.focus(&focus, cx);
        self.record(json!({"event": "scan-cleanup", "open": true}));
        cx.notify();
    }

    fn close_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan.retire_pending();
        self.scan.retire_detail();
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |document, cx| {
                document.scan.forget_history();
                drop(document.flush_scan_preferences(cx));
            });
        }
        let focus = self.scan.focus.take();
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
                    .is_some_and(|focus| focus.is_focused(window)))
    }

    pub(super) fn scan_history_available(&self, cx: &App) -> (bool, bool) {
        self.shared().map_or((false, false), |shared| {
            let scan = &shared.read(cx).scan;
            (scan.can_undo(), scan.can_redo())
        })
    }

    /// Opens the workspace a checkpoint or a moved view names, without taking the keyboard.
    pub(super) fn scan_restore(&mut self, cx: &mut Context<Self>) {
        if self.scan.open {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        let page = self.page.max(1) as u32;
        self.scan = Workspace {
            open: true,
            focus: Some(focus),
            page,
            selected: BTreeSet::from([page]),
            anchor: Some(page),
            ..Default::default()
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.open_scan(pages, cx));
        self.record(json!({"event": "scan-cleanup", "open": true, "restored": true}));
        cx.notify();
    }

    fn scan_options(&self, cx: &App) -> Options {
        self.shared()
            .map(|shared| shared.read(cx).scan.options.clone())
            .unwrap_or_default()
    }

    fn scan_edit(&mut self, edit: impl FnOnce(&mut Options), cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.edit_scan(pages, edit, cx));
        cx.notify();
    }

    fn scan_page_count(&self) -> u32 {
        self.pages().len().max(1) as u32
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

    /// `None` means All pages (`page_override_defaults` + existing overrides); `Some(pages)` means
    /// those explicit 1-based pages.
    fn scan_scope_pages(&self) -> Option<Vec<u32>> {
        match self.scan.scope {
            EditScope::All => None,
            EditScope::Selected => Some(self.scan_selected_pages()),
            EditScope::Page => {
                let selected = self.scan_selected_pages();
                if selected.len() >= 2 {
                    Some(selected)
                } else {
                    Some(vec![self.scan.page.clamp(1, self.scan_page_count())])
                }
            }
        }
    }

    /// Effective `PageOverride`s across the active scope for mixed-value display.
    fn scan_scope_overrides(&self, options: &Options) -> Vec<PageOverride> {
        match self.scan_scope_pages() {
            Some(pages) => pages.into_iter().map(|p| options.page(p)).collect(),
            None => {
                let mut overrides = vec![options.page_override_defaults.clone()];
                overrides.extend(options.page_overrides.values().cloned());
                overrides
            }
        }
    }

    fn scan_edit_scope(&mut self, mut edit: impl FnMut(&mut PageOverride), cx: &mut Context<Self>) {
        let target = self.scan_scope_pages();
        self.scan_edit(
            |options| match &target {
                None => options.edit_all_pages(&mut edit),
                Some(pages) => options.edit_pages(pages.iter().copied(), &mut edit),
            },
            cx,
        );
    }

    /// Whether the scan-cleanup thumbnail rail wants `key` right now (PR-S14).
    pub(super) fn scan_rail_wants(&self, key: &TileKey) -> bool {
        self.scan.open && self.scan.rail.wanted_visible.contains(key)
    }

    fn scan_rail_displayed(&self, cx: &App) -> (Vec<u32>, Vec<u32>) {
        let total = self.scan_page_count();
        let (records, options, acknowledged_sizes, detecting) = self
            .shared()
            .map(|shared| {
                let document = shared.read(cx);
                (
                    document.scan.current(document.generation).cloned(),
                    document.scan.options.clone(),
                    document.scan.acknowledged_size_pages.clone(),
                    document.scan.detecting.is_some(),
                )
            })
            .unwrap_or_default();
        let flagged =
            findings::flagged_pages(total, records.as_deref(), &options, &acknowledged_sizes);
        let filtered = self.scan.rail.needs_review_only && (!flagged.is_empty() || detecting);
        let displayed = scan_rail_displayed_pages(total, &flagged, filtered, self.scan.page);
        (displayed, flagged)
    }

    fn scan_toggle_excluded(&mut self, page: u32, cx: &mut Context<Self>) {
        let options = self.scan_options(cx);
        let next_excluded = !options.page(page).excluded;
        let targets = scan_rail_exclude_targets(page, &self.scan.selected);
        self.scan_edit(
            |o| {
                o.edit_pages(targets.iter().copied(), |p| {
                    p.excluded = next_excluded;
                })
            },
            cx,
        );
        self.record(json!({
            "event": "scan-rail-exclude",
            "pages": targets,
            "excluded": next_excluded
        }));
    }

    fn scan_thumbnail_key_for(
        &self,
        page: u32,
        extra_rotation: u16,
        inner: f64,
        scale_factor: f32,
    ) -> Option<TileKey> {
        let index = page.checked_sub(1)? as usize;
        let page_box = self.pages().get(index)?;
        let (turned_w, turned_h) = page_box.turned_size(extra_rotation);
        if turned_w <= 0.0 || turned_h <= 0.0 {
            return None;
        }
        let sf = f64::from(scale_factor);
        let tile_cap = self.options.tile.max(thumbnails::RASTER_WIDTH_BUCKET);
        let bucket_w = thumbnails::raster_width_bucket(inner, sf).min(tile_cap);
        let mut scale = f64::from(bucket_w) / turned_w;
        let mut pixel_w = bucket_w;
        let mut pixel_h = (turned_h * scale).round().max(1.0) as u32;
        if pixel_h > tile_cap {
            scale = f64::from(tile_cap) / turned_h;
            pixel_h = tile_cap;
            pixel_w = (turned_w * scale).round().max(1.0) as u32;
        }
        let placed = Placed {
            page: page as usize,
            origin: (0, 0),
            raster: (pixel_w, pixel_h),
            scale,
            rotation: (page_box.rotation + extra_rotation) % 360,
        };
        let full = [0, 0, i64::from(pixel_w), i64::from(pixel_h)];
        tiles::grid(pixel_w, pixel_h, full, tile_cap)
            .first()
            .and_then(|rect| self.key(&placed, *rect))
    }

    /// Virtualizes the scan-cleanup thumbnail rail and plans its thumbnails onto B4's
    /// dedicated thumbnail render lane (PR-S14).
    fn prepare_scan_rail(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        self.scan.rail.shown = Some(bounds);
        let inner =
            f64::from(f32::from(bounds.size.width) - 2.0 * SCAN_RAIL_MARGIN - SCAN_RAIL_SCROLLBAR)
                .max(1.0);
        let options = self.scan_options(cx);
        let (displayed, flagged) = self.scan_rail_displayed(cx);
        let detecting = self
            .shared()
            .is_some_and(|shared| shared.read(cx).scan.detecting.is_some());
        if self.scan.rail.needs_review_only && flagged.is_empty() && !detecting {
            self.scan.rail.needs_review_only = false;
        }

        let mut y = f64::from(SCAN_RAIL_MARGIN);
        let mut tops = Vec::with_capacity(displayed.len());
        for &page in &displayed {
            let extra_rot = options.page(page).rotation_degrees;
            let thumb_h = self
                .pages()
                .get(page.saturating_sub(1) as usize)
                .map(|page_box| {
                    let (w, h) = page_box.turned_size(extra_rot);
                    if w > 0.0 {
                        (h * (inner / w)).max(1.0)
                    } else {
                        inner
                    }
                })
                .unwrap_or(inner);
            tops.push((page, y, thumb_h));
            y += ScanRail::row_total_height(thumb_h) + f64::from(SCAN_RAIL_GAP);
        }
        self.scan.rail.content_height = tops.last().map_or(0.0, |&(_, top, height)| {
            top + ScanRail::row_total_height(height) + f64::from(SCAN_RAIL_MARGIN)
        });
        self.scan.rail.tops = tops;

        let content = self.scan.rail.content_height;
        let visible = f64::from(f32::from(bounds.size.height));
        if self.scan.rail.followed_page != self.scan.page {
            if let Some(&(_, top, height)) = self
                .scan
                .rail
                .tops
                .iter()
                .find(|&&(p, _, _)| p == self.scan.page)
                && let Some(next_scroll) = thumbnails::resolve_reveal_scroll_top(
                    f64::from(self.scan.rail.scroll),
                    visible,
                    content,
                    top,
                    ScanRail::row_total_height(height),
                )
            {
                self.scan.rail.scroll = next_scroll as f32;
            }
            self.scan.rail.followed_page = self.scan.page;
        }

        let max_scroll = (content - visible).max(0.0) as f32;
        self.scan.rail.scroll = self.scan.rail.scroll.clamp(0.0, max_scroll);
        let scroll = f64::from(self.scan.rail.scroll);
        let policy = self.ledger.policy();
        let virtual_overscan = f64::from(policy.thumbnail_virtual_overscan_px);
        let render_overscan = f64::from(policy.thumbnail_render_overscan_px);

        let virtual_range = self.scan.rail.range_for_band(
            scroll - virtual_overscan,
            scroll + visible + virtual_overscan,
        );
        let render_range = self
            .scan
            .rail
            .range_for_band(scroll - render_overscan, scroll + visible + render_overscan);

        let mut items = Vec::with_capacity(virtual_range.len());
        // Current page first, then visible rows in reading order; overscan stays strictly after visible.
        let mut visible_demand: Vec<(bool, usize, TileKey)> = Vec::new();
        let mut overscan_demand: Vec<(u64, usize, TileKey)> = Vec::new();

        for position in virtual_range {
            let (page, top, height) = self.scan.rail.tops[position];
            let total_h = ScanRail::row_total_height(height);
            let is_visible = top + total_h >= scroll && top <= scroll + visible;
            let in_render_band = render_range.contains(&position);
            let extra_rot = options.page(page).rotation_degrees;
            let key = if in_render_band {
                self.scan_thumbnail_key_for(page, extra_rot, inner, scale_factor)
            } else {
                None
            };
            if let Some(tile_key) = &key {
                if is_visible {
                    visible_demand.push((page != self.scan.page, position, tile_key.clone()));
                } else {
                    let dist_px = if top + total_h < scroll {
                        scroll - (top + total_h)
                    } else {
                        (top - (scroll + visible)).max(0.0)
                    };
                    let dist = (dist_px * 100.0).round() as u64;
                    overscan_demand.push((dist, position, tile_key.clone()));
                }
            }
            items.push(ScanRailItem {
                page,
                position,
                bounds: Bounds::new(
                    point(
                        bounds.origin.x + px(SCAN_RAIL_MARGIN),
                        bounds.origin.y + px((top - scroll) as f32),
                    ),
                    size(px(inner as f32), px(height as f32)),
                ),
                visible: is_visible,
                key,
            });
        }

        visible_demand.sort_by_key(|(not_current, pos, _)| (*not_current, *pos));
        overscan_demand.sort_by_key(|(dist, pos, _)| (*dist, *pos));
        let wanted_visible: Vec<TileKey> = visible_demand.into_iter().map(|(_, _, k)| k).collect();
        let wanted_overscan: Vec<TileKey> =
            overscan_demand.into_iter().map(|(_, _, k)| k).collect();

        let changed = self.scan.rail.origin != bounds.origin
            || self.scan.rail.items.len() != items.len()
            || self.scan.rail.wanted_visible != wanted_visible
            || self.scan.rail.wanted_overscan != wanted_overscan
            || self.scan.rail.items.iter().zip(&items).any(|(a, b)| {
                a.page != b.page
                    || a.position != b.position
                    || a.bounds != b.bounds
                    || a.visible != b.visible
            });
        self.scan.rail.origin = bounds.origin;
        self.scan.rail.items = items;
        self.scan.rail.wanted_visible = wanted_visible;
        self.scan.rail.wanted_overscan = wanted_overscan;
        self.plan_scan_thumbnails(cx);
        changed
    }

    fn plan_scan_thumbnails(&mut self, cx: &mut Context<Self>) {
        let visible = self.scan.rail.wanted_visible.clone();
        let overscan = self.scan.rail.wanted_overscan.clone();
        let changed = visible != self.planned;
        if changed {
            self.generation += 1;
            self.planned = visible.clone();
        }
        let retry = self.document.as_ref().is_some_and(|document| {
            document.tiles.needs_plan() || document.tiles.missing() > 0 || self.ledger.over_share()
        });
        if changed || retry || overscan != self.rail_overscan {
            self.rail_overscan = overscan.clone();
            if let Some(document) = self.document.as_mut() {
                let mut keep = Vec::with_capacity(visible.len() + overscan.len());
                keep.extend(visible.iter().cloned());
                keep.extend(overscan.iter().cloned());
                document.session.plan(&keep);
                document.tiles.plan_with_rail(
                    Vec::new(),
                    visible,
                    overscan,
                    Vec::new(),
                    &mut self.ledger,
                );
            }
        }
        self.send_requests(cx);
    }

    fn scan_select_page(&mut self, page: u32, modifiers: Modifiers, cx: &mut Context<Self>) {
        let total = self.scan_page_count();
        let page = page.clamp(1, total);
        let toggle = modifiers.control || modifiers.platform;
        if modifiers.shift {
            let (displayed, _) = self.scan_rail_displayed(cx);
            let raw_anchor = self.scan.anchor.unwrap_or(self.scan.page).clamp(1, total);
            let anchor = if displayed.contains(&raw_anchor) {
                raw_anchor
            } else {
                self.scan.page.clamp(1, total)
            };
            if !toggle {
                self.scan.selected.clear();
            }
            if let (Some(a), Some(b)) = (
                displayed.iter().position(|&p| p == anchor),
                displayed.iter().position(|&p| p == page),
            ) {
                let (lo, hi) = (a.min(b), a.max(b));
                for &p in &displayed[lo..=hi] {
                    self.scan.selected.insert(p);
                }
                self.scan.anchor = Some(anchor);
            } else {
                self.scan.selected.insert(page);
                self.scan.anchor = Some(page);
            }
            if self.scan.selected.len() >= 2 {
                self.scan.scope = EditScope::Selected;
            } else if self.scan.scope == EditScope::Selected {
                self.scan.scope = EditScope::Page;
            }
        } else if toggle {
            if self.scan.selected.is_empty() {
                self.scan.selected.insert(self.scan.page.clamp(1, total));
            }
            if !self.scan.selected.remove(&page) || self.scan.selected.is_empty() {
                self.scan.selected.insert(page);
            }
            self.scan.anchor = Some(page);
            if self.scan.selected.len() >= 2 {
                self.scan.scope = EditScope::Selected;
            } else if self.scan.scope == EditScope::Selected {
                self.scan.scope = EditScope::Page;
            }
        } else {
            self.scan.selected.clear();
            self.scan.selected.insert(page);
            self.scan.anchor = Some(page);
            if self.scan.scope == EditScope::Selected {
                self.scan.scope = EditScope::Page;
            }
        }
        if page != self.scan.page {
            self.scan.page = page;
            self.scan.drag = None;
            self.scan.cutter_drag = None;
            self.scan.zone_drag = None;
            self.scan.selected_zone = None;
            self.scan.placement_drag = None;
            self.scan.active_placement = None;
            self.scan.output_bounds.clear();
            self.record(
                json!({"event": "scan-page", "page": page, "selected": self.scan.selected.len()}),
            );
        } else {
            self.record(
                json!({"event": "scan-select", "page": page, "selected": self.scan.selected.len()}),
            );
        }
        cx.notify();
    }

    /// The control rows, in keyboard order.
    fn scan_rows(&self, cx: &App) -> Vec<Row> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };
        let document = shared.read(cx);
        let review = &document.scan;
        let options = &review.options;
        let strings = &cx.global::<Settings>().active.strings;
        let t = |key: &'static str| strings.text(key).to_owned();
        let on_off = |on: bool| {
            t(if on {
                "scanCleanup.settingsBadges.values.enabled"
            } else {
                "scanCleanup.settingsBadges.values.disabled"
            })
        };
        let page = self.scan.page;
        let page_override = options.page(page);
        let selected_pages = self.scan_selected_pages();
        let scope_overrides = self.scan_scope_overrides(options);
        let mixed_label = t("scanCleanup.settings.mixed");
        let row = |act, label: String, value: String| Row {
            act,
            label,
            value,
            toggled: None,
            enabled: true,
            section: None,
            notice: None,
        };
        let toggle = |act, label: String, on: bool| Row {
            toggled: Some(if on {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            }),
            value: on_off(on),
            ..row(act, label, String::new())
        };
        let mut rows = vec![
            row(Act::Back, t("common.back"), String::new()),
            Row {
                enabled: review.can_undo(),
                ..row(Act::Undo, t("toolbar.undo"), String::new())
            },
            Row {
                enabled: review.can_redo(),
                ..row(Act::Redo, t("toolbar.redo"), String::new())
            },
            Row {
                enabled: self.scan.zoom > PREVIEW_ZOOM_MIN + 0.001,
                ..row(
                    Act::ZoomOut,
                    t("scanCleanup.preview.zoomOut"),
                    String::new(),
                )
            },
            row(
                Act::ZoomReset,
                if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                    t("scanCleanup.preview.zoomFit")
                } else {
                    fill(
                        strings.text("scanCleanup.preview.zoomValue"),
                        &[("zoom", (self.scan.zoom * 100.0).round().to_string())],
                    )
                },
                String::new(),
            ),
            Row {
                enabled: self.scan.zoom < PREVIEW_ZOOM_MAX - 0.001,
                ..row(Act::ZoomIn, t("scanCleanup.preview.zoomIn"), String::new())
            },
        ];
        let generation = document.generation;
        let detecting = review.detecting.is_some();
        if review.run.is_some() || review.has_queued_run() {
            rows.push(row(Act::StopRun, t("common.cancel"), String::new()));
        } else {
            rows.push(row(Act::CleanUp, t("scanCleanup.cleanUp"), String::new()));
            let clean_pages_label = if selected_pages.len() >= 2 {
                fill(
                    strings.text("scanCleanup.cleanUpPages"),
                    &[("count", selected_pages.len().to_string())],
                )
            } else {
                let target_page = selected_pages.first().copied().unwrap_or(self.scan.page);
                fill(
                    strings.text("scanCleanup.cleanUpPage"),
                    &[("page", target_page.to_string())],
                )
            };
            rows.push(row(Act::CleanUpPage, clean_pages_label, String::new()));
        }
        if detecting || review.ended(generation).is_some() {
            rows.push(row(
                Act::Detection,
                t(if detecting {
                    "scanCleanup.detectAll.cancelDetection"
                } else {
                    "scanCleanup.detectAll.action"
                }),
                String::new(),
            ));
        }
        rows.extend([
            Row {
                section: Some(t("scanCleanup.settings.tabs.document")),
                ..row(
                    Act::Output,
                    t("scanCleanup.output.label"),
                    t(output_key(options.output_mode)),
                )
            },
            row(
                Act::Binarization,
                t("scanCleanup.advanced.binarization.label"),
                t(binarization_key(options.binarization)),
            ),
            row(
                Act::Layout,
                t("scanCleanup.layout.label"),
                t(layout_key(options.layout_mode)),
            ),
            row(
                Act::ReadingOrder,
                t("scanCleanup.layout.readingOrder"),
                t(match options.reading_order {
                    ReadingOrder::Ltr => "scanCleanup.layout.leftToRight",
                    ReadingOrder::Rtl => "scanCleanup.layout.rightToLeft",
                }),
            ),
            toggle(Act::Crop, t("scanCleanup.crop.label"), options.crop),
            toggle(
                Act::SkipBlank,
                t("scanCleanup.crop.skipBlank"),
                options.skip_blank_pages,
            ),
            toggle(
                Act::MatchSize,
                t("scanCleanup.pageSize.match"),
                options.match_page_size,
            ),
            row(
                Act::Alignment,
                t("scanCleanup.settings.contentPlacement"),
                t(alignment_key(options.page_alignment)),
            ),
        ]);
        let margins = options.margins_mm;
        for side in Side::ALL {
            let mm = match side {
                Side::Left => margins.left_mm,
                Side::Top => margins.top_mm,
                Side::Right => margins.right_mm,
                Side::Bottom => margins.bottom_mm,
            };
            rows.push(row(
                Act::Margin(side),
                t(side.margin_key()),
                format!("{mm}"),
            ));
        }
        rows.extend([
            toggle(
                Act::Lossless,
                t("scanCleanup.output.preserveOriginalQuality"),
                options.preserve_original_quality,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Illumination,
                    t("scanCleanup.advanced.normalizeIllumination"),
                    options.normalize_illumination,
                )
            },
            Row {
                enabled: !options.preserve_original_quality,
                ..toggle(
                    Act::Dewarp,
                    t("scanCleanup.advanced.autoDewarp"),
                    options.auto_dewarp,
                )
            },
        ]);
        if options.auto_dewarp && !options.preserve_original_quality {
            let depth_val = options.auto_dewarp_depth.map_or_else(
                || t("scanCleanup.advanced.autoDewarpDepthAutomatic"),
                |depth| format!("{depth:.1}"),
            );
            rows.push(Row {
                notice: (options.page_alignment == Alignment::Ink)
                    .then(|| t("scanCleanup.settings.inkNeedsContentBoxes")),
                ..row(
                    Act::DewarpDepth,
                    t("scanCleanup.advanced.autoDewarpDepth"),
                    depth_val,
                )
            });
        }
        rows.extend([
            row(
                Act::Despeckle,
                t("scanCleanup.advanced.despeckle.label"),
                t(despeckle_key(options.despeckle_level)),
            ),
            row(
                Act::Thickness,
                t("scanCleanup.advanced.bwThreshold.label"),
                options.thickness.to_string(),
            ),
            Row {
                enabled: *options != Options::default(),
                ..row(
                    Act::ResetDocument,
                    t("scanCleanup.settingsBadges.reset"),
                    String::new(),
                )
            },
        ]);

        let page_section_heading = match self.scan.scope {
            EditScope::All => t("scanCleanup.settings.applyScopes.allPages"),
            EditScope::Selected => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::Page if selected_pages.len() >= 2 => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::Page => fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            ),
        };
        rows.push(Row {
            section: Some(page_section_heading),
            ..row(
                Act::Page,
                t("scanCleanup.pages.title"),
                fill(
                    strings.text("scanCleanup.preview.page"),
                    &[
                        ("page", page.to_string()),
                        ("total", self.scan_page_count().to_string()),
                    ],
                ),
            )
        });

        let records = review.current(generation);
        let flagged = findings::flagged_pages(
            self.scan_page_count(),
            records.map(Arc::as_ref),
            options,
            &review.acknowledged_size_pages,
        );
        if !flagged.is_empty() {
            let needs_review = fill(
                strings.text("scanCleanup.pages.needsReview"),
                &[("count", flagged.len().to_string())],
            );
            rows.push(row(
                Act::PrevFlagged,
                format!("← {needs_review}"),
                String::new(),
            ));
            rows.push(row(
                Act::NextFlagged,
                format!("→ {needs_review}"),
                String::new(),
            ));
        }

        let current_record = records.and_then(|r| r.page(page));
        let current_size = options
            .match_page_size
            .then(|| records.and_then(|r| r.size_review(page)))
            .flatten();
        let current_findings = findings::page_findings(
            current_record,
            &page_override,
            current_size,
            review.acknowledged_size_pages.contains(&page),
        );
        for finding in current_findings {
            let hint = findings::hint_text(finding, current_record, current_size, strings);
            let mut notice = Some(format!(
                "{} — {hint}",
                t(findings::summary_key(finding, current_size))
            ));
            for answer in findings::answers(finding, current_record, current_size) {
                rows.push(Row {
                    notice: notice.take(),
                    ..row(
                        Act::FindingAction(answer),
                        t(findings::answer_label_key(
                            answer,
                            current_record,
                            current_size,
                        )),
                        String::new(),
                    )
                });
            }
        }

        let scope_value = match self.scan.scope {
            EditScope::Page => fill(
                strings.text("scanCleanup.settings.tabs.page"),
                &[("page", page.to_string())],
            ),
            EditScope::Selected => fill(
                strings.text("scanCleanup.settings.tabs.pages"),
                &[("count", selected_pages.len().to_string())],
            ),
            EditScope::All => t("scanCleanup.settings.applyScopes.allPages"),
        };
        rows.push(row(
            Act::PageScope,
            t("scanCleanup.settings.override"),
            scope_value,
        ));
        rows.push(row(
            Act::CopyToScope,
            t("scanCleanup.settings.applyThisPageTo"),
            t(copy_scope_key(self.scan.copy_scope)),
        ));

        let rotation_val = match resolve_mixed(scope_overrides.iter().map(|p| p.rotation_degrees)) {
            ScopeValue::Uniform(deg) => fill(
                strings.text("scanCleanup.settings.rotationDegrees"),
                &[("value", deg.to_string())],
            ),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let layout_val = match resolve_mixed(scope_overrides.iter().map(|p| p.layout_override)) {
            ScopeValue::Uniform(layout) => t(page_layout_key(layout)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let output_val = match resolve_mixed(scope_overrides.iter().map(|p| p.output_mode_override))
        {
            ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
            ScopeValue::Uniform(Some(mode)) => t(output_key(mode)),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };
        let (include_toggled, include_val) =
            match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded)) {
                ScopeValue::Uniform(included) => (
                    if included {
                        accesskit::Toggled::True
                    } else {
                        accesskit::Toggled::False
                    },
                    on_off(included),
                ),
                ScopeValue::Mixed | ScopeValue::Empty => {
                    (accesskit::Toggled::Mixed, mixed_label.clone())
                }
            };

        let skew_val = match resolve_mixed(scope_overrides.iter().map(|p| p.manual_skew_degrees)) {
            ScopeValue::Uniform(None) => t("scanCleanup.settings.automatic"),
            ScopeValue::Uniform(Some(deg)) => format!("{deg:+.1}°"),
            ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
        };

        rows.extend([
            row(
                Act::Rotation,
                t("scanCleanup.settings.rotation"),
                rotation_val,
            ),
            Row {
                enabled: !options.preserve_original_quality,
                ..row(
                    Act::PageSkew,
                    t("scanCleanup.settings.manualSkew"),
                    skew_val,
                )
            },
            row(Act::PageLayout, t("scanCleanup.layout.label"), layout_val),
        ]);
        let cutter_x =
            self.scan_cutter_x(self.scan_current_preview(), &page_override, current_record);
        if let Some(x) = cutter_x {
            let mode_label = t(if page_override.manual_split.is_some() {
                "scanCleanup.settings.manual"
            } else {
                "scanCleanup.settings.automatic"
            });
            rows.push(row(
                Act::ManualSplit,
                t("scanCleanup.settings.manualSplit"),
                format!("{:.1}% · {mode_label}", x * 100.0),
            ));
        }
        rows.extend([
            row(
                Act::PageOutput,
                t("scanCleanup.output.pageLabel"),
                output_val,
            ),
            Row {
                toggled: Some(include_toggled),
                ..row(
                    Act::Include,
                    t("scanCleanup.pages.includeInOutput"),
                    include_val,
                )
            },
        ]);
        for side in Side::ALL {
            let side_val = match resolve_mixed(scope_overrides.iter().map(|p| {
                let m = p.margins_mm.unwrap_or(options.margins_mm);
                match side {
                    Side::Left => m.left_mm,
                    Side::Top => m.top_mm,
                    Side::Right => m.right_mm,
                    Side::Bottom => m.bottom_mm,
                }
            })) {
                ScopeValue::Uniform(mm) => format!("{mm}"),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(Act::PageMargin(side), t(side.margin_key()), side_val));
        }
        let has_page_margins = scope_overrides.iter().any(|p| p.margins_mm.is_some());
        if has_page_margins {
            rows.push(row(
                Act::ResetPageMargins,
                t("scanCleanup.settings.resetToDocument"),
                String::new(),
            ));
        }
        let placement_halves: Vec<Half> = self
            .scan_current_preview()
            .filter(|shown| !shown.outputs.is_empty())
            .map(|shown| shown.outputs.iter().map(|o| o.half).collect())
            .unwrap_or_else(|| vec![Half::Full]);
        for half in placement_halves {
            let placement_val = match resolve_mixed(
                scope_overrides
                    .iter()
                    .map(|p| p.placement_overrides.get(half).copied()),
            ) {
                ScopeValue::Uniform(None) => t("scanCleanup.pages.outputModeFollowDocument"),
                ScopeValue::Uniform(Some(alignment)) => t(alignment_key(alignment)),
                ScopeValue::Mixed | ScopeValue::Empty => mixed_label.clone(),
            };
            rows.push(row(
                Act::PagePlacement(half),
                format!(
                    "{} · {}",
                    t("scanCleanup.settings.contentPlacement"),
                    t(half_key(half))
                ),
                placement_val,
            ));
        }
        let effective_output = page_override
            .output_mode_override
            .unwrap_or(options.output_mode);
        let zone_mode_val = match self.scan.zone_mode {
            ZoneToolMode::Off => t("scanCleanup.settingsBadges.values.disabled"),
            ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
            ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
        };
        let zone_notice = if !page_override.manual_zones.picture.is_empty()
            && !matches!(effective_output, OutputMode::Mixed | OutputMode::Auto)
        {
            Some(t("scanCleanup.zones.mixedNote"))
        } else if self.scan.zone_mode != ZoneToolMode::Off && page_override.manual_zones.is_empty()
        {
            Some(t("scanCleanup.zones.emptyHint"))
        } else {
            None
        };
        rows.push(Row {
            enabled: !options.preserve_original_quality,
            notice: zone_notice,
            ..row(Act::ZoneMode, t("scanCleanup.zones.toggle"), zone_mode_val)
        });
        if !options.preserve_original_quality
            && (self.scan.zone_mode == ZoneToolMode::Picture
                || !page_override.manual_zones.picture.is_empty())
        {
            let active_layer = match self.scan.selected_zone {
                Some((ZoneKind::Picture, idx)) => page_override
                    .manual_zones
                    .picture
                    .get(idx)
                    .map_or(self.scan.zone_layer, |z| z.layer),
                _ => self.scan.zone_layer,
            };
            rows.push(row(
                Act::ZoneLayer,
                t("scanCleanup.zones.advanced.layerLabel"),
                t(zone_layer_key(active_layer)),
            ));
        }
        if !options.preserve_original_quality && self.scan.zone_mode != ZoneToolMode::Off {
            let kind_label = match self.scan.zone_mode {
                ZoneToolMode::Picture => t("scanCleanup.zones.picture"),
                ZoneToolMode::Fill => t("scanCleanup.zones.fill"),
                ZoneToolMode::Off => String::new(),
            };
            rows.push(row(
                Act::AddZone,
                format!("+ {} · {kind_label}", t("scanCleanup.zones.kindLabel")),
                String::new(),
            ));
        }
        for (idx, zone) in page_override.manual_zones.picture.iter().enumerate() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.picture")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Picture, idx),
                label,
                t(zone_layer_key(zone.layer)),
            ));
        }
        let pic_count = page_override.manual_zones.picture.len();
        for idx in 0..page_override.manual_zones.fill.len() {
            let label = fill(
                strings.text("scanCleanup.zones.zoneLabel"),
                &[
                    ("number", (pic_count + idx + 1).to_string()),
                    ("kind", t("scanCleanup.zones.fill")),
                ],
            );
            rows.push(row(
                Act::ZoneItem(ZoneKind::Fill, idx),
                label,
                String::new(),
            ));
        }
        if !page_override.manual_zones.is_empty() {
            rows.push(row(
                Act::DeleteZone,
                t("scanCleanup.zones.delete"),
                String::new(),
            ));
        }
        if let Some(shown) = self.scan_current_preview() {
            for output in &shown.outputs {
                if output.content.is_none() {
                    continue;
                }
                let half = output.half;
                let half_text = t(half_key(half));
                let manual = page_override.manual_content_boxes.get(half).is_some();
                rows.push(row(
                    Act::ContentBox(half),
                    format!("{} · {half_text}", t("scanCleanup.settings.contentBox")),
                    t(if manual {
                        "scanCleanup.settings.manual"
                    } else {
                        "scanCleanup.settings.automatic"
                    }),
                ));
                let area = self.scan_box(shown, output, &page_override);
                for side in Side::ALL {
                    let label = fill(
                        strings.text("scanCleanup.preview.resizeContent"),
                        &[
                            ("half", half_text.clone()),
                            ("direction", t(side.direction_key())),
                        ],
                    );
                    let value = area.map_or_else(String::new, |area| {
                        format!("{:.1}%", area.side(side) * 100.0)
                    });
                    rows.push(Row {
                        enabled: area.is_some(),
                        ..row(Act::Edge(half, side), label, value)
                    });
                }
            }
        }
        let (reset_label, reset_enabled) = match self.scan_scope_pages() {
            None => (
                t("scanCleanup.settings.resetPage"),
                !options.page_override_defaults.is_default() || !options.page_overrides.is_empty(),
            ),
            Some(pages) if pages.len() >= 2 => (
                fill(
                    strings.text("scanCleanup.settings.resetPages"),
                    &[("count", pages.len().to_string())],
                ),
                pages.iter().any(|p| options.page_overrides.contains_key(p)),
            ),
            Some(_) => (
                t("scanCleanup.settings.resetPage"),
                options.page_overrides.contains_key(&page),
            ),
        };
        rows.push(Row {
            enabled: reset_enabled,
            ..row(Act::ResetPage, reset_label, String::new())
        });
        rows
    }

    /// The shown preview when it is of the page and turn the workspace shows.
    fn scan_current_preview(&self) -> Option<&Rendered> {
        self.scan
            .shown
            .as_deref()
            .filter(|shown| shown.key.page == self.scan.page)
    }

    fn scan_set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let next = clamp_preview_zoom(zoom);
        let next_pan = if next <= PREVIEW_ZOOM_MIN + 0.001 {
            (0.0, 0.0)
        } else {
            clamp_preview_pan(next, self.scan.pan)
        };
        if (next - self.scan.zoom).abs() < 0.001 && next_pan == self.scan.pan {
            return;
        }
        self.scan.zoom = next;
        self.scan.pan = next_pan;
        if next <= PREVIEW_ZOOM_MIN + 0.001 {
            self.scan.clear_detail();
        }
        self.record(json!({"event": "scan-zoom", "zoom": next}));
        cx.notify();
    }

    fn scan_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            ScrollDelta::Lines(l) => (l.x * 24.0, l.y * 24.0),
        };
        if event.modifiers.control || event.modifiers.platform {
            if delta.1.abs() > 0.01 {
                let dir = if delta.1 > 0.0 { 1.0 } else { -1.0 };
                self.scan_set_zoom(self.scan.zoom + dir * PREVIEW_ZOOM_STEP, cx);
            }
            return;
        }
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
            return;
        }
        let scale = 1.0 / 320.0;
        let next_pan = clamp_preview_pan(
            self.scan.zoom,
            (
                self.scan.pan.0 + delta.0 * scale,
                self.scan.pan.1 + delta.1 * scale,
            ),
        );
        if next_pan != self.scan.pan {
            self.scan.pan = next_pan;
            cx.notify();
        }
    }

    /// Normalized X position of the spread cutter on the turned page, if this page has a cut (PR-S07).
    fn scan_cutter_x(
        &self,
        shown: Option<&Rendered>,
        own: &PageOverride,
        record: Option<&job::PageRecord>,
    ) -> Option<f64> {
        if let Some(drag) = &self.scan.cutter_drag {
            return Some(drag.now_x);
        }
        if let Some(split) = own
            .manual_split
            .filter(|s| shown.is_none_or(|sh| s.rotation_degrees == sh.rotation))
        {
            return Some(clamp_split_x(split.x_normalized));
        }
        let spread_like = matches!(
            own.layout_override,
            PageLayout::Spread | PageLayout::KeepLeft | PageLayout::KeepRight
        ) || shown.is_some_and(|sh| sh.outputs.len() >= 2)
            || record.is_some_and(|r| r.layout == Layout::Spread || r.cut.is_some());
        if !spread_like {
            return None;
        }
        record
            .filter(|r| shown.is_none_or(|sh| r.rotation == sh.rotation))
            .and_then(|r| r.cut)
            .or_else(|| {
                shown.and_then(|sh| {
                    sh.outputs
                        .iter()
                        .find(|o| o.half == Half::Right)
                        .map(|o| o.region.x)
                })
            })
            .or(Some(0.5))
            .map(clamp_split_x)
    }

    /// The content box of `output` as the reader sees it: the one being dragged, the manual one, or the
    /// measured one. None while the preview shows the page on another turn.
    fn scan_box(
        &self,
        shown: &Rendered,
        output: &Shown,
        page: &crate::scan::settings::PageOverride,
    ) -> Option<Area> {
        if page.rotation_degrees != shown.rotation {
            return None;
        }
        if let Some(drag) = &self.scan.drag
            && drag.half == output.half
        {
            return Some(drag.now);
        }
        let placed = |rect: &Rect| {
            Area {
                x: output.region.x + rect.x_normalized,
                y: output.region.y + rect.y_normalized,
                w: rect.width_normalized,
                h: rect.height_normalized,
            }
            .clamped_to(output.region)
        };
        let measured = self
            .scan
            .measured
            .as_ref()
            .filter(|(rotation, _)| *rotation == shown.rotation)
            .and_then(|(_, boxes)| boxes.get(output.half));
        match page.manual_content_boxes.get(output.half) {
            Some(rect) if rect.rotation_degrees == shown.rotation => Some(placed(rect)),
            // A preview rendered with a manual box reports that box; the records keep the measured one.
            _ => measured
                .map(placed)
                .or_else(|| output.content.map(|area| area.clamped_to(output.region))),
        }
    }

    /// Writes `area` as the manual box of `half` on the shown page.
    fn scan_commit_box(&mut self, half: Half, area: Area, cx: &mut Context<Self>) {
        let Some(shown) = self.scan_current_preview() else {
            return;
        };
        let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
            return;
        };
        let rect = Rect {
            rotation_degrees: shown.rotation,
            x_normalized: area.x - output.region.x,
            y_normalized: area.y - output.region.y,
            width_normalized: area.w,
            height_normalized: area.h,
        }
        .clamped();
        let page = self.scan.page;
        self.record(json!({"event": "scan-crop", "page": page, "half": half.id(),
            "box": [rect.x_normalized, rect.y_normalized, rect.width_normalized, rect.height_normalized]}));
        self.scan_edit(
            |options| options.edit_page(page, |p| p.manual_content_boxes.set(half, Some(rect))),
            cx,
        );
    }

    fn scan_page_to(&mut self, page: u32, cx: &mut Context<Self>) {
        let page = page.clamp(1, self.scan_page_count());
        self.scan.selected.clear();
        self.scan.selected.insert(page);
        self.scan.anchor = Some(page);
        if self.scan.scope == EditScope::Selected {
            self.scan.scope = EditScope::Page;
        }
        if page != self.scan.page {
            self.scan.page = page;
            self.scan.drag = None;
            self.scan.cutter_drag = None;
            self.scan.zone_drag = None;
            self.scan.selected_zone = None;
            self.scan.placement_drag = None;
            self.scan.active_placement = None;
            self.scan.output_bounds.clear();
            self.record(json!({"event": "scan-page", "page": page}));
            cx.notify();
        }
    }

    /// Applies a row: `delta` is -1 or 1 for Left and Right, 0 for Enter, Space or a click.
    fn scan_apply(&mut self, act: Act, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let forward = if delta == 0 { 1 } else { delta };
        let page = self.scan.page;
        match act {
            Act::Back => {
                if delta == 0 {
                    self.close_scan(window, cx)
                }
            }
            Act::Undo | Act::Redo => {
                if delta == 0 {
                    self.scan_step(act == Act::Redo, cx)
                }
            }
            Act::ZoomOut => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom - PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::ZoomReset => {
                if delta == 0 {
                    let target = if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
                        2.0
                    } else {
                        PREVIEW_ZOOM_MIN
                    };
                    self.scan_set_zoom(target, cx);
                }
            }
            Act::ZoomIn => {
                if delta == 0 {
                    self.scan_set_zoom(self.scan.zoom + PREVIEW_ZOOM_STEP, cx);
                }
            }
            Act::Detection => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let pages = self.scan_page_count();
                    shared.update(cx, |document, cx| {
                        if document.scan.detecting.is_some() {
                            document.stop_scan_detection(cx);
                        } else {
                            document.scan.retry();
                            document.ensure_scan_detection(pages, cx);
                        }
                    });
                }
            }
            Act::CleanUp | Act::CleanUpPage => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let total = self.scan_page_count();
                    let pages = (act == Act::CleanUpPage).then(|| self.scan_selected_pages());
                    let source = cx.weak_entity();
                    let started = shared.update(cx, |document, cx| {
                        document.start_scan_run(pages.clone(), total, source, cx)
                    });
                    self.record(json!({"event": "scan-run", "pages": pages,
                        "refused": started.err()}));
                    self.scan.refused = started.err();
                }
            }
            Act::StopRun => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    shared.update(cx, |document, cx| document.stop_scan_run(cx));
                }
            }
            Act::Output => self.scan_edit(
                |o| o.output_mode = cycle(OutputMode::ALL, o.output_mode, forward),
                cx,
            ),
            Act::Binarization => self.scan_edit(
                |o| o.binarization = cycle(Binarization::ALL, o.binarization, forward),
                cx,
            ),
            Act::Layout => self.scan_edit(
                |o| o.layout_mode = cycle(LayoutMode::ALL, o.layout_mode, forward),
                cx,
            ),
            Act::ReadingOrder => self.scan_edit(
                |o| o.reading_order = cycle(ReadingOrder::ALL, o.reading_order, forward),
                cx,
            ),
            Act::Crop => self.scan_edit(|o| o.crop = !o.crop, cx),
            Act::SkipBlank => self.scan_edit(|o| o.skip_blank_pages = !o.skip_blank_pages, cx),
            Act::MatchSize => self.scan_edit(|o| o.match_page_size = !o.match_page_size, cx),
            Act::Alignment => self.scan_edit(
                |o| o.page_alignment = cycle(Alignment::ALL, o.page_alignment, forward),
                cx,
            ),
            Act::Margin(side) => {
                if delta != 0 {
                    self.scan_edit(
                        |o| {
                            let m = &mut o.margins_mm;
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            *m = Margins::clamped(*m);
                        },
                        cx,
                    )
                }
            }
            Act::Lossless => self.scan_edit(
                |o| o.preserve_original_quality = !o.preserve_original_quality,
                cx,
            ),
            Act::Illumination => {
                self.scan_edit(|o| o.normalize_illumination = !o.normalize_illumination, cx)
            }
            Act::Dewarp => self.scan_edit(|o| o.auto_dewarp = !o.auto_dewarp, cx),
            Act::DewarpDepth => {
                if delta == 0 {
                    self.scan_edit(|o| o.auto_dewarp_depth = None, cx);
                } else {
                    self.scan_edit(
                        |o| {
                            o.auto_dewarp_depth =
                                Some(step_dewarp_depth(o.auto_dewarp_depth, delta))
                        },
                        cx,
                    );
                }
            }
            Act::Despeckle => self.scan_edit(
                |o| o.despeckle_level = cycle(Despeckle::ALL, o.despeckle_level, forward),
                cx,
            ),
            Act::Thickness => {
                if delta != 0 {
                    self.scan_edit(
                        |o| o.thickness = (o.thickness + delta as i8).clamp(-5, 5),
                        cx,
                    )
                }
            }
            Act::ResetDocument => {
                if delta == 0 {
                    self.scan_edit(|o| *o = Options::default(), cx)
                }
            }
            Act::Page => self.scan_page_to(page.saturating_add_signed(forward), cx),
            Act::PrevFlagged | Act::NextFlagged => {
                if delta == 0
                    && let Some(shared) = self.shared()
                {
                    let document = shared.read(cx);
                    let flagged = findings::flagged_pages(
                        self.scan_page_count(),
                        document.scan.current(document.generation).map(Arc::as_ref),
                        &document.scan.options,
                        &document.scan.acknowledged_size_pages,
                    );
                    if let Some(target) =
                        findings::step_flagged_page(page, &flagged, act == Act::NextFlagged)
                    {
                        self.scan_page_to(target, cx);
                    }
                }
            }
            Act::FindingAction(answer) => {
                if delta == 0 {
                    match answer {
                        FindingAnswer::CheckCrop(half) => {
                            let rows = self.scan_rows(cx);
                            if let Some(target_row) = rows
                                .iter()
                                .position(|r| r.act == Act::ContentBox(half))
                                .or_else(|| {
                                    rows.iter()
                                        .position(|r| r.act == Act::Edge(half, Side::Left))
                                })
                            {
                                self.scan.row = target_row;
                                self.record(json!({"event": "scan-finding-check-crop", "page": page, "half": half.id()}));
                            }
                        }
                        FindingAnswer::KeepThisSize => {
                            if let Some(shared) = self.shared().cloned() {
                                shared.update(cx, |document, cx| {
                                    if document.scan.acknowledge_size_page(page) {
                                        cx.notify();
                                    }
                                });
                                self.record(
                                    json!({"event": "scan-finding-keep-size", "page": page}),
                                );
                            }
                        }
                        other => {
                            let record = self.shared().and_then(|shared| {
                                let doc = shared.read(cx);
                                doc.scan
                                    .current(doc.generation)
                                    .and_then(|r| r.page(page))
                                    .cloned()
                            });
                            self.scan_edit(
                                |options| {
                                    options.edit_page(page, |p| {
                                        findings::apply_override_answer(other, record.as_ref(), p);
                                    })
                                },
                                cx,
                            );
                            self.record(json!({"event": "scan-finding-answer", "page": page, "answer": format!("{other:?}")}));
                        }
                    }
                }
            }
            Act::PageScope => {
                self.scan.scope = cycle(EditScope::ALL, self.scan.scope, forward);
                self.record(
                    json!({"event": "scan-scope", "scope": format!("{:?}", self.scan.scope)}),
                );
            }
            Act::CopyToScope => {
                if delta != 0 {
                    self.scan.copy_scope = cycle(CopyScope::ALL, self.scan.copy_scope, delta);
                } else {
                    let total = self.scan_page_count();
                    let selected = self.scan_selected_pages();
                    let copy_scope = self.scan.copy_scope;
                    self.scan_edit(
                        |o| o.copy_page_to_scope(page, total, &selected, copy_scope),
                        cx,
                    );
                    self.record(json!({"event": "scan-copy-scope", "page": page, "scope": format!("{copy_scope:?}")}));
                }
            }
            Act::Rotation => {
                let options = self.scan_options(cx);
                let current = options.page(page).rotation_degrees;
                let turn = (i32::from(current) + 90 * forward).rem_euclid(360) as u16;
                self.scan_edit_scope(|p| p.rotate_to(turn), cx);
            }
            Act::PageSkew => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.manual_skew_degrees = None, cx);
                } else {
                    let options = self.scan_options(cx);
                    let next = step_manual_skew(options.page(page).manual_skew_degrees, delta);
                    self.scan_edit_scope(|p| p.manual_skew_degrees = Some(next), cx);
                }
            }
            Act::PageLayout => {
                let options = self.scan_options(cx);
                let next = cycle(PageLayout::ALL, options.page(page).layout_override, forward);
                self.scan_edit_scope(|p| p.layout_override = next, cx);
            }
            Act::ManualSplit => {
                if delta == 0 {
                    self.scan_edit(|o| o.edit_page(page, |p| p.manual_split = None), cx);
                    self.record(json!({"event": "scan-cutter-reset", "page": page}));
                } else {
                    let options = self.scan_options(cx);
                    let own = options.page(page);
                    let record = self.shared().and_then(|shared| {
                        let doc = shared.read(cx);
                        doc.scan
                            .current(doc.generation)
                            .and_then(|r| r.page(page))
                            .cloned()
                    });
                    let base = self
                        .scan_cutter_x(self.scan_current_preview(), &own, record.as_ref())
                        .unwrap_or(0.5);
                    let next_x = clamp_split_x(base + NUDGE * f64::from(delta));
                    let rotation = own.rotation_degrees;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                p.manual_split = Some(Split {
                                    x_normalized: next_x,
                                    rotation_degrees: rotation,
                                });
                            })
                        },
                        cx,
                    );
                    self.record(json!({"event": "scan-cutter", "page": page, "x": next_x}));
                }
            }
            Act::PageOutput => {
                let options = self.scan_options(cx);
                let all: Vec<Option<OutputMode>> = std::iter::once(None)
                    .chain(OutputMode::ALL[1..].iter().copied().map(Some))
                    .collect();
                let next = cycle(&all, options.page(page).output_mode_override, forward);
                self.scan_edit_scope(|p| p.output_mode_override = next, cx);
            }
            Act::Include => {
                let options = self.scan_options(cx);
                let scope_overrides = self.scan_scope_overrides(&options);
                let next_excluded = match resolve_mixed(scope_overrides.iter().map(|p| !p.excluded))
                {
                    ScopeValue::Uniform(included) => included,
                    ScopeValue::Mixed | ScopeValue::Empty => false,
                };
                self.scan_edit_scope(|p| p.excluded = next_excluded, cx);
            }
            Act::PageMargin(side) => {
                if delta != 0 {
                    let doc_margins = self.scan_options(cx).margins_mm;
                    self.scan_edit_scope(
                        |p| {
                            let mut m = p.margins_mm.unwrap_or(doc_margins);
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            p.margins_mm = Some(m.clamped());
                        },
                        cx,
                    );
                }
            }
            Act::ResetPageMargins => {
                if delta == 0 {
                    self.scan_edit_scope(|p| p.margins_mm = None, cx);
                }
            }
            Act::PagePlacement(half) => {
                let options = self.scan_options(cx);
                let all: Vec<Option<Alignment>> = std::iter::once(None)
                    .chain(Alignment::ALL.iter().copied().map(Some))
                    .collect();
                let current = options.page(page).placement_overrides.get(half).copied();
                let next = cycle(&all, current, forward);
                self.scan_edit_scope(|p| p.placement_overrides.set(half, next), cx);
            }
            Act::ZoneMode => {
                self.scan.zone_mode = cycle(ZoneToolMode::ALL, self.scan.zone_mode, forward);
                self.scan.zone_drag = None;
                self.record(
                    json!({"event": "scan-zone-mode", "mode": format!("{:?}", self.scan.zone_mode)}),
                );
            }
            Act::ZoneLayer => {
                let next = cycle(PictureZoneLayer::ALL, self.scan.zone_layer, forward);
                self.scan.zone_layer = next;
                if let Some((ZoneKind::Picture, idx)) = self.scan.selected_zone {
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| {
                                if let Some(zone) = p.manual_zones.picture.get_mut(idx) {
                                    zone.layer = next;
                                }
                            })
                        },
                        cx,
                    );
                }
            }
            Act::AddZone => {
                if delta == 0 && self.scan.zone_mode != ZoneToolMode::Off {
                    let options = self.scan_options(cx);
                    let rotation = options.page(page).rotation_degrees;
                    let poly = ZonePolygon::rectangle(0.25, 0.25, 0.5, 0.5, rotation);
                    let mode = self.scan.zone_mode;
                    let layer = self.scan.zone_layer;
                    let mut new_sel = None;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match mode {
                                ZoneToolMode::Picture => {
                                    p.manual_zones.picture.push(PictureZone {
                                        polygon: poly.clone(),
                                        layer,
                                    });
                                    new_sel =
                                        Some((ZoneKind::Picture, p.manual_zones.picture.len() - 1));
                                }
                                ZoneToolMode::Fill => {
                                    p.manual_zones.fill.push(poly.clone());
                                    new_sel = Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                                }
                                ZoneToolMode::Off => {}
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = new_sel;
                    self.record(json!({"event": "scan-zone-added", "page": page, "mode": format!("{mode:?}")}));
                }
            }
            Act::ZoneItem(kind, idx) => {
                if delta == 0 {
                    self.scan.selected_zone = Some((kind, idx));
                    if kind == ZoneKind::Picture
                        && let Some(layer) = self
                            .scan_options(cx)
                            .page(page)
                            .manual_zones
                            .picture
                            .get(idx)
                            .map(|z| z.layer)
                    {
                        self.scan.zone_layer = layer;
                    }
                }
            }
            Act::DeleteZone => {
                if delta == 0 {
                    let selected = self.scan.selected_zone;
                    self.scan_edit(
                        |o| {
                            o.edit_page(page, |p| match selected {
                                Some((ZoneKind::Picture, idx))
                                    if idx < p.manual_zones.picture.len() =>
                                {
                                    p.manual_zones.picture.remove(idx);
                                }
                                Some((ZoneKind::Fill, idx)) if idx < p.manual_zones.fill.len() => {
                                    p.manual_zones.fill.remove(idx);
                                }
                                _ => {
                                    if !p.manual_zones.fill.is_empty() {
                                        p.manual_zones.fill.pop();
                                    } else {
                                        p.manual_zones.picture.pop();
                                    }
                                }
                            })
                        },
                        cx,
                    );
                    self.scan.selected_zone = None;
                    self.record(json!({"event": "scan-zone-deleted", "page": page}));
                }
            }
            Act::ContentBox(half) => {
                if delta == 0 {
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.manual_content_boxes.set(half, None)),
                        cx,
                    )
                }
            }
            Act::Edge(half, side) => {
                if delta == 0 {
                    return;
                }
                let Some(shown) = self.scan_current_preview() else {
                    return;
                };
                let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
                    return;
                };
                let options = self.scan_options(cx);
                let Some(area) = self.scan_box(shown, output, &options.page(page)) else {
                    return;
                };
                let moved = area.with_side(
                    side,
                    area.side(side) + NUDGE * f64::from(delta),
                    output.region,
                );
                self.scan_commit_box(half, moved, cx);
            }
            Act::ResetPage => {
                if delta == 0 {
                    let target = self.scan_scope_pages();
                    self.scan_edit(
                        |o| match &target {
                            None => {
                                o.page_override_defaults = PageOverride::default();
                                o.page_overrides.clear();
                            }
                            Some(pages) => o.reset_pages(pages.iter().copied()),
                        },
                        cx,
                    )
                }
            }
        }
        cx.notify();
    }

    pub(super) fn scan_step(&mut self, redo: bool, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared().cloned() {
            let pages = self.scan_page_count();
            shared.update(cx, |document, cx| document.step_scan(pages, redo, cx));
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
        let command = m.control != m.platform;
        if command && key == "z" {
            self.scan_step(m.shift, cx);
            return true;
        }
        if command && key == "y" && !cfg!(target_os = "macos") {
            self.scan_step(true, cx);
            return true;
        }
        if command && matches!(key, "=" | "+") {
            self.scan_set_zoom(self.scan.zoom + PREVIEW_ZOOM_STEP, cx);
            return true;
        }
        if command && key == "-" {
            self.scan_set_zoom(self.scan.zoom - PREVIEW_ZOOM_STEP, cx);
            return true;
        }
        if command && key == "0" {
            self.scan_set_zoom(PREVIEW_ZOOM_MIN, cx);
            return true;
        }
        if m.control || m.platform || m.alt {
            return false;
        }
        if let Some(half) = self.scan.active_placement {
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
        let rows = self.scan_rows(cx);
        if rows.is_empty() {
            return false;
        }
        let selected = self.scan.row.min(rows.len() - 1);
        let moved = |row: usize| {
            json!({"event": "scan-row", "act": format!("{:?}", rows[row].act), "enabled": rows[row].enabled,
                "value": rows[row].value})
        };
        match key {
            "down" | "up" | "home" | "end" => {
                self.scan.row = match key {
                    "down" => (selected + 1) % rows.len(),
                    "up" => (selected + rows.len() - 1) % rows.len(),
                    "home" => 0,
                    _ => rows.len() - 1,
                };
                self.record(moved(self.scan.row));
            }
            "pagedown" => self.scan_page_to(self.scan.page + 1, cx),
            "pageup" => self.scan_page_to(self.scan.page.saturating_sub(1), cx),
            "left" | "right" if rows[selected].enabled => {
                let delta = if key == "left" { -1 } else { 1 };
                self.scan_apply(rows[selected].act, delta, window, cx);
            }
            "enter" | "space" if !event.is_held && rows[selected].enabled => {
                self.scan_apply(rows[selected].act, 0, window, cx);
            }
            "escape" => self.close_scan(window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Asks for the preview the workspace needs now: reuses cached previews and raw originals
    /// (PR-S13), retires any pending preview when returning to a shown/cached one (§7 B6), and
    /// schedules zoomed high-DPI detail tiles over the retained base (PR-S12).
    fn scan_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (key, records, generation) = {
            let document = shared.read(cx);
            let records = document.scan.current(document.generation).cloned();
            self.scan.measured = records
                .as_ref()
                .and_then(|records| records.page(self.scan.page))
                .map(|record| (record.rotation, record.content.clone()));
            (
                Key {
                    page: self.scan.page,
                    settings: document.scan.options.engine_settings().to_string(),
                    records: records.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
                    generation: document.generation,
                },
                records,
                document.generation,
            )
        };
        self.scan.raw_cache.retain(|(gen_, _)| *gen_ == generation);
        self.scan
            .preview_cache
            .retain(|k| k.generation == generation);

        if self.scan.satisfy_or_keep_preview(&key) {
            self.scan_refresh_detail(cx);
            return;
        }
        self.scan.retire_pending();
        let stop = Stop::default();
        self.scan.pending = Some((key.clone(), stop.clone()));
        let options = shared.read(cx).scan.options.clone();
        let owner = shared.read(cx).key;
        let cached_raw = self.scan.raw_cache.get(&(generation, key.page));
        let reused_raw = cached_raw.is_some();
        self.scan._preview = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(SETTLE).await;
            if stop.stopped() {
                return;
            }
            let Some((basis, lease)) = shared.update(cx, |document, _| document.scan_basis())
            else {
                return;
            };
            let page = key.page;
            let run = stop.clone();
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let supervisor = jobs::app().map_err(|error| {
                        Some(crate::engine::Error::new("start", error.to_string()))
                    })?;
                    let request = job::PreviewRequest {
                        basis: &basis,
                        options: &options,
                        records: records.as_deref(),
                        page,
                        detail: None,
                    };
                    let raw = match cached_raw {
                        Some(raw) => raw,
                        None => Arc::new(job::preview_raw(&supervisor, owner, &request, &run)?),
                    };
                    let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run)?;
                    drop(lease);
                    Ok::<_, Option<crate::engine::Error>>((raw, cleaned))
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                // Only the preview asked for last may land.
                if viewer.scan.pending.as_ref().map(|(k, _)| k) != Some(&key) {
                    return;
                }
                match rendered {
                    Ok((raw, cleaned)) => {
                        viewer
                            .scan
                            .raw_cache
                            .insert((generation, page), raw.clone());
                        let outputs: Vec<Value> = cleaned
                            .outputs
                            .iter()
                            .map(|o| {
                                json!({"half": o.half().id(), "mode": o.metadata["outputMode"],
                                "binarization": o.metadata["binarizationMode"],
                                "size": [o.image.width(), o.image.height()]})
                            })
                            .collect();
                        viewer.record(json!({"event": "scan-preview", "page": page,
                            "outputs": outputs, "detected": cleaned.detected,
                            "reusedRaw": reused_raw}));
                        let built = Arc::new(Rendered::from_parts(
                            key.clone(),
                            raw.as_ref(),
                            &cleaned.page_metadata,
                            cleaned.outputs,
                            cleaned.detected,
                        ));
                        viewer.scan.settle_preview_result(&key, Ok(built));
                    }
                    Err(None) => {
                        viewer.scan.settle_preview_result(&key, Err(None));
                    }
                    Err(Some(error)) => {
                        viewer.record(json!({"event": "scan-preview-failed", "page": page,
                            "code": error.code}));
                        viewer
                            .scan
                            .settle_preview_result(&key, Err(Some(error.code)));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Requests sharper zoomed detail tiles over the retained base preview when zoomed in (PR-S12).
    fn scan_refresh_detail(&mut self, cx: &mut Context<Self>) {
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.05 {
            if self.scan.detail_pending.is_some() || self.scan.detail_shown.is_some() {
                self.scan.clear_detail();
            }
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let options = shared.read(cx).scan.options.clone();
        if options.preserve_original_quality {
            self.scan.clear_detail();
            return;
        }
        let Some(shown) = self.scan_current_preview() else {
            self.scan.clear_detail();
            return;
        };
        if shown.outputs.is_empty() {
            return;
        }
        let viewport = visible_detail_viewport(self.scan.zoom, self.scan.pan);
        let detail_key = DetailKey {
            base: shown.key.clone(),
            viewport_pct: quantize_viewport(viewport),
        };
        if self
            .scan
            .detail_shown
            .as_ref()
            .is_some_and(|(k, _)| *k == detail_key)
        {
            self.scan.retire_detail();
            return;
        }
        if self
            .scan
            .detail_pending
            .as_ref()
            .is_some_and(|(k, _)| *k == detail_key)
            || self.scan.detail_failed.as_ref() == Some(&detail_key)
        {
            return;
        }
        let mut viewports = serde_json::Map::new();
        for output in &shown.outputs {
            viewports.insert(
                output.half.id().to_owned(),
                json!({
                    "xNormalized": viewport.x,
                    "yNormalized": viewport.y,
                    "widthNormalized": viewport.w,
                    "heightNormalized": viewport.h,
                    "rotationDegrees": shown.rotation,
                }),
            );
        }
        let detail_req = json!({"viewports": viewports});
        let records = {
            let doc = shared.read(cx);
            doc.scan.current(doc.generation).cloned()
        };
        let owner = shared.read(cx).key;
        let page = shown.key.page;
        self.scan.retire_detail();
        let stop = Stop::default();
        self.scan.detail_pending = Some((detail_key.clone(), stop.clone()));
        self.scan._detail = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(DETAIL_SETTLE).await;
            if stop.stopped() {
                return;
            }
            let Some((basis, lease)) = shared.update(cx, |document, _| document.scan_basis())
            else {
                return;
            };
            let run = stop.clone();
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let supervisor = jobs::app().map_err(|error| {
                        Some(crate::engine::Error::new("start", error.to_string()))
                    })?;
                    let request = job::PreviewRequest {
                        basis: &basis,
                        options: &options,
                        records: records.as_deref(),
                        page,
                        detail: Some(&detail_req),
                    };
                    let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run);
                    drop(lease);
                    cleaned
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.scan.detail_pending.as_ref().map(|(k, _)| k) != Some(&detail_key) {
                    return;
                }
                viewer.scan.detail_pending = None;
                match rendered {
                    Ok(cleaned) => {
                        let tiles: Vec<DetailTile> = cleaned
                            .outputs
                            .into_iter()
                            .filter_map(|output| {
                                let area = detail_area(&output.metadata)?;
                                Some(DetailTile {
                                    half: output.half(),
                                    region: area,
                                    image: image_of(output.image, 0),
                                })
                            })
                            .collect();
                        if tiles.is_empty() {
                            // Settled: the same view does not ask again.
                            viewer.scan.detail_failed = Some(detail_key);
                        } else {
                            viewer.record(json!({"event": "scan-detail-tile", "page": page, "tiles": tiles.len()}));
                            viewer.scan.detail_shown = Some((detail_key, tiles));
                            viewer.scan.detail_failed = None;
                        }
                    }
                    Err(None) => {}
                    Err(Some(_)) => {
                        viewer.scan.detail_failed = Some(detail_key);
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn scan_preview_pending(&self) -> bool {
        self.scan.pending.is_some()
    }

    fn scan_status(&self, cx: &App) -> Option<(String, bool)> {
        let shared = self.shared()?;
        let document = shared.read(cx);
        let strings = &cx.global::<Settings>().active.strings;
        if let Some(run) = &document.scan.run {
            return Some((
                format!(
                    "{} · {}/{}",
                    strings.text("scanCleanup.cleanUp"),
                    run.done,
                    run.total
                ),
                false,
            ));
        }
        if document.scan.has_queued_run() {
            let status = if let Some(detecting) = &document.scan.detecting {
                format!(
                    "{} · {} · {}/{}",
                    strings.text("scanCleanup.cleanUp"),
                    strings.text("scanCleanup.pages.detecting"),
                    detecting.done,
                    detecting.total
                )
            } else {
                format!(
                    "{} · {}",
                    strings.text("scanCleanup.cleanUp"),
                    strings.text("scanCleanup.pages.detecting")
                )
            };
            return Some((status, false));
        }
        if let Some(key) = self.scan.refused {
            return Some((strings.text(key).to_owned(), true));
        }
        match &document.scan.ran {
            Some(RunEnd::Failed(key)) => return Some((strings.text(key).to_owned(), true)),
            Some(RunEnd::Stopped) => {
                return Some((
                    strings.text("scanCleanup.errors.canceled").to_owned(),
                    false,
                ));
            }
            Some(RunEnd::Opened(summary)) => {
                return Some((
                    summary_text(summary, strings),
                    summary.lost_source_content(),
                ));
            }
            None => {}
        }
        if let Some(detecting) = &document.scan.detecting {
            return Some((
                format!(
                    "{} · {}/{}",
                    strings.text("scanCleanup.pages.detecting"),
                    detecting.done,
                    detecting.total
                ),
                false,
            ));
        }
        match document.scan.ended(document.generation) {
            Some(Ended::Failed(_)) => {
                return Some((
                    strings.text("scanCleanup.detectAll.failed").to_owned(),
                    true,
                ));
            }
            Some(Ended::Stopped) => {
                return Some((
                    strings
                        .text("scanCleanup.detectAll.cancelDetection")
                        .to_owned(),
                    false,
                ));
            }
            None => {}
        }
        if self.scan.failed.is_some() {
            return Some((
                strings.text("scanCleanup.preview.unavailable").to_owned(),
                true,
            ));
        }
        if self.scan.pending.is_some() && self.scan_loading.is_shown() {
            return Some((
                strings
                    .text(if self.scan.shown.is_some() {
                        "scanCleanup.preview.refreshing"
                    } else {
                        "scanCleanup.preview.loading"
                    })
                    .to_owned(),
                false,
            ));
        }
        None
    }

    /// Screen bounds of `area` on the painted original.
    fn scan_screen(&self, area: Area) -> Option<Bounds<Pixels>> {
        let image = self.scan.image?;
        let (x, y) = (f32::from(image.origin.x), f32::from(image.origin.y));
        let (w, h) = (f32::from(image.size.width), f32::from(image.size.height));
        Some(Bounds::new(
            point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
            size(px(area.w as f32 * w), px(area.h as f32 * h)),
        ))
    }

    /// Notes where the original and its boxes were painted, for the pointer and for the log.
    fn scan_painted(&mut self, image: Option<Bounds<Pixels>>, scale: f32, cx: &mut Context<Self>) {
        self.scan.image = image;
        let rect = |b: Bounds<Pixels>| {
            [b.origin.x, b.origin.y, b.size.width, b.size.height].map(|v| f64::from(f32::from(v)))
        };
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let boxes: Vec<Value> = self
            .scan_current_preview()
            .map(|shown| {
                shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let area = self.scan_box(shown, output, &page)?;
                        Some(json!({"half": output.half.id(),
                            "manual": page.manual_content_boxes.get(output.half).is_some(),
                            "rect": rect(self.scan_screen(area)?),
                            "normalized": [area.x, area.y, area.w, area.h]}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let line = json!({"event": "scan-layout", "page": self.scan.page,
            "image": image.map(rect), "boxes": boxes, "scaleFactor": scale,
            "dragging": self.scan.drag.is_some()});
        let text = line.to_string();
        if text != self.scan.logged {
            self.scan.logged = text;
            self.record(line);
        }
    }

    fn scan_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let p = event.position;
        if let Some(image) = self.scan.image {
            let (ix, iy) = (f32::from(image.origin.x), f32::from(image.origin.y));
            let (iw, ih) = (
                f32::from(image.size.width).max(1.0),
                f32::from(image.size.height).max(1.0),
            );
            let inside_image = p.x >= image.origin.x
                && p.x <= image.origin.x + image.size.width
                && p.y >= image.origin.y
                && p.y <= image.origin.y + image.size.height;
            // PR-S08: draw a new manual picture or fill zone when zone-edit mode is active.
            if !options.preserve_original_quality
                && self.scan.zone_mode != ZoneToolMode::Off
                && inside_image
            {
                let nx = f64::from(((f32::from(p.x) - ix) / iw).clamp(0.0, 1.0));
                let ny = f64::from(((f32::from(p.y) - iy) / ih).clamp(0.0, 1.0));
                let kind = match self.scan.zone_mode {
                    ZoneToolMode::Picture => ZoneKind::Picture,
                    ZoneToolMode::Fill => ZoneKind::Fill,
                    ZoneToolMode::Off => unreachable!(),
                };
                self.scan.zone_drag = Some(ZoneDrag {
                    kind,
                    start: (nx, ny),
                    now: (nx, ny),
                    rotation: page.rotation_degrees,
                });
                self.record(json!({"event": "scan-zone-start", "kind": format!("{kind:?}")}));
                cx.notify();
                return;
            }
            // PR-S07: grip the spread cutter line before content boxes.
            let record = self.shared().and_then(|shared| {
                let doc = shared.read(cx);
                doc.scan
                    .current(doc.generation)
                    .and_then(|r| r.page(self.scan.page))
                    .cloned()
            });
            if let Some(cut_x) =
                self.scan_cutter_x(self.scan_current_preview(), &page, record.as_ref())
            {
                let cut_screen_x = px(ix + cut_x as f32 * iw);
                if (f32::from(p.x) - f32::from(cut_screen_x)).abs() <= GRIP
                    && p.y >= image.origin.y - px(GRIP)
                    && p.y <= image.origin.y + image.size.height + px(GRIP)
                {
                    let rotation = self
                        .scan_current_preview()
                        .map_or(page.rotation_degrees, |sh| sh.rotation);
                    self.scan.cutter_drag = Some(CutterDrag {
                        start_x: cut_x,
                        now_x: cut_x,
                        rotation,
                    });
                    self.record(json!({"event": "scan-cutter-start", "x": cut_x}));
                    cx.notify();
                    return;
                }
            }
        }
        let mut hit = None;
        for output in self
            .scan_current_preview()
            .map_or(&[][..], |s| &s.outputs[..])
        {
            let shown = self.scan_current_preview().expect("iterating its outputs");
            let Some(area) = self.scan_box(shown, output, &page) else {
                continue;
            };
            let Some(b) = self.scan_screen(area) else {
                continue;
            };
            let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= GRIP;
            let (l, t, r, bt) = (
                b.origin.x,
                b.origin.y,
                b.origin.x + b.size.width,
                b.origin.y + b.size.height,
            );
            let inside_x = p.x >= l - px(GRIP) && p.x <= r + px(GRIP);
            let inside_y = p.y >= t - px(GRIP) && p.y <= bt + px(GRIP);
            if !inside_x || !inside_y {
                continue;
            }
            let horizontal = if near(p.x, l) {
                Some(Side::Left)
            } else if near(p.x, r) {
                Some(Side::Right)
            } else {
                None
            };
            let vertical = if near(p.y, t) {
                Some(Side::Top)
            } else if near(p.y, bt) {
                Some(Side::Bottom)
            } else {
                None
            };
            let grip = match (horizontal, vertical) {
                (Some(h), Some(v)) => Grip::Corner(h, v),
                (Some(side), None) | (None, Some(side)) => Grip::Side(side),
                (None, None) => Grip::Move,
            };
            hit = Some((output.half, grip, area));
            break;
        }
        let Some((half, grip, area)) = hit else {
            return;
        };
        self.scan.drag = Some(Drag {
            half,
            grip,
            start: p,
            from: area,
            now: area,
        });
        self.record(json!({"event": "scan-crop-start", "half": half.id(),
            "grip": format!("{grip:?}")}));
        cx.notify();
    }

    fn scan_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(image) = self.scan.image else {
            return;
        };
        let (ix, iy) = (f32::from(image.origin.x), f32::from(image.origin.y));
        let (iw, ih) = (
            f32::from(image.size.width).max(1.0),
            f32::from(image.size.height).max(1.0),
        );
        if let Some(zone_drag) = &mut self.scan.zone_drag {
            zone_drag.now = (
                f64::from(((f32::from(event.position.x) - ix) / iw).clamp(0.0, 1.0)),
                f64::from(((f32::from(event.position.y) - iy) / ih).clamp(0.0, 1.0)),
            );
            cx.notify();
            return;
        }
        if let Some(cutter) = &mut self.scan.cutter_drag {
            let nx = f64::from((f32::from(event.position.x) - ix) / iw);
            cutter.now_x = clamp_split_x(nx);
            cx.notify();
            return;
        }
        let Some(drag) = &self.scan.drag else {
            return;
        };
        let Some(region) = self.scan_current_preview().and_then(|shown| {
            shown
                .outputs
                .iter()
                .find(|o| o.half == drag.half)
                .map(|o| o.region)
        }) else {
            return;
        };
        let dx =
            f64::from(f32::from(event.position.x - drag.start.x) / f32::from(image.size.width));
        let dy =
            f64::from(f32::from(event.position.y - drag.start.y) / f32::from(image.size.height));
        let from = drag.from;
        let now = match drag.grip {
            Grip::Move => from.moved(dx, dy, region),
            Grip::Side(side) => {
                let d = if matches!(side, Side::Left | Side::Right) {
                    dx
                } else {
                    dy
                };
                from.with_side(side, from.side(side) + d, region)
            }
            Grip::Corner(h, v) => {
                from.with_side(h, from.side(h) + dx, region)
                    .with_side(v, from.side(v) + dy, region)
            }
        };
        if let Some(drag) = &mut self.scan.drag {
            drag.now = now;
        }
        cx.notify();
    }

    fn scan_release(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(zone_drag) = self.scan.zone_drag.take() {
            let area = zone_bounds_from_drag(zone_drag.start, zone_drag.now);
            if area.w >= MIN_BOX && area.h >= MIN_BOX {
                let poly =
                    ZonePolygon::rectangle(area.x, area.y, area.w, area.h, zone_drag.rotation);
                let page = self.scan.page;
                let layer = self.scan.zone_layer;
                let mut new_sel = None;
                self.scan_edit(
                    |o| {
                        o.edit_page(page, |p| match zone_drag.kind {
                            ZoneKind::Picture => {
                                p.manual_zones.picture.push(PictureZone {
                                    polygon: poly.clone(),
                                    layer,
                                });
                                new_sel =
                                    Some((ZoneKind::Picture, p.manual_zones.picture.len() - 1));
                            }
                            ZoneKind::Fill => {
                                p.manual_zones.fill.push(poly.clone());
                                new_sel = Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                            }
                        })
                    },
                    cx,
                );
                self.scan.selected_zone = new_sel;
                self.record(json!({"event": "scan-zone-added", "page": page, "kind": format!("{:?}", zone_drag.kind)}));
            }
            cx.notify();
            return;
        }
        if let Some(cutter) = self.scan.cutter_drag.take() {
            if (cutter.now_x - cutter.start_x).abs() > 1e-6 {
                let page = self.scan.page;
                self.scan_edit(
                    |o| {
                        o.edit_page(page, |p| {
                            p.manual_split = Some(Split {
                                x_normalized: cutter.now_x,
                                rotation_degrees: cutter.rotation,
                            });
                        })
                    },
                    cx,
                );
                self.record(json!({"event": "scan-cutter", "page": page, "x": cutter.now_x}));
            }
            cx.notify();
            return;
        }
        let Some(drag) = self.scan.drag.take() else {
            return;
        };
        if drag.now != drag.from {
            self.scan_commit_box(drag.half, drag.now, cx);
        }
        cx.notify();
    }

    fn scan_output_painted(&mut self, half: Half, bounds: Bounds<Pixels>) {
        if let Some(entry) = self.scan.output_bounds.iter_mut().find(|(h, _)| *h == half) {
            entry.1 = bounds;
        } else {
            self.scan.output_bounds.push((half, bounds));
        }
    }

    fn scan_placement_press(&mut self, half: Half, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.scan.active_placement = Some(half);
        let Some((_, bounds)) = self
            .scan
            .output_bounds
            .iter()
            .copied()
            .find(|(h, _)| *h == half)
        else {
            cx.notify();
            return;
        };
        let options = self.scan_options(cx);
        let from = options
            .page(self.scan.page)
            .placement_overrides
            .get(half)
            .copied();
        let hover = from.unwrap_or(options.page_alignment);
        self.scan.placement_drag = Some(PlacementDrag {
            half,
            bounds,
            start: event.position,
            from,
            hover,
            moved: false,
        });
        self.record(
            json!({"event": "scan-placement-start", "page": self.scan.page, "half": half.id()}),
        );
        cx.notify();
    }

    fn scan_placement_at(&self, bounds: Bounds<Pixels>, pos: Point<Pixels>) -> Alignment {
        let w = f32::from(bounds.size.width).max(1.0);
        let h = f32::from(bounds.size.height).max(1.0);
        let nx = f64::from((f32::from(pos.x - bounds.origin.x) / w).clamp(0.0, 1.0));
        let ny = f64::from((f32::from(pos.y - bounds.origin.y) / h).clamp(0.0, 1.0));
        alignment_from_normalized(nx, ny)
    }

    fn scan_placement_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((bounds, start, already_moved)) = self
            .scan
            .placement_drag
            .as_ref()
            .map(|d| (d.bounds, d.start, d.moved))
        else {
            return;
        };
        let moved = already_moved
            || f32::from(event.position.x - start.x).hypot(f32::from(event.position.y - start.y))
                >= PLACEMENT_DRAG_THRESHOLD;
        if !moved {
            return;
        }
        let hover = self.scan_placement_at(bounds, event.position);
        if let Some(drag) = &mut self.scan.placement_drag
            && (!drag.moved || drag.hover != hover)
        {
            drag.moved = true;
            drag.hover = hover;
            cx.notify();
        }
    }

    fn scan_placement_release(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.scan.placement_drag.take() else {
            return;
        };
        if drag.moved && drag.from != Some(drag.hover) {
            let page = self.scan.page;
            self.scan_edit(
                |o| {
                    o.edit_page(page, |p| {
                        p.placement_overrides.set(drag.half, Some(drag.hover))
                    })
                },
                cx,
            );
            self.record(json!({"event": "scan-placement", "page": page, "half": drag.half.id(), "alignment": drag.hover}));
        }
        cx.notify();
    }

    fn scan_page_list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let strings = cx.global::<Settings>().active.strings.clone();
        let (records, options, acknowledged_sizes, detecting, running) = self
            .shared()
            .map(|shared| {
                let document = shared.read(cx);
                (
                    document.scan.current(document.generation).cloned(),
                    document.scan.options.clone(),
                    document.scan.acknowledged_size_pages.clone(),
                    document.scan.detecting.is_some(),
                    document.scan.run.is_some() || document.scan.has_queued_run(),
                )
            })
            .unwrap_or_default();
        let total = self.scan_page_count();
        let (displayed, flagged) = self.scan_rail_displayed(cx);
        let flagged_count = flagged.len();
        let filtered = self.scan.rail.needs_review_only && (!flagged.is_empty() || detecting);
        let (count_text, count_aria) =
            scan_rail_count_badge(displayed.len(), total, filtered, &strings);
        let show_needs_review = flagged_count > 0 || self.scan.rail.needs_review_only;
        let needs_review_label = fill(
            strings.text("scanCleanup.pages.needsReview"),
            &[("count", flagged_count.to_string())],
        );
        let can_redetect = !detecting && !running;
        let redetect_label = strings.text("scanCleanup.detectAll.action").to_owned();
        let retry_word = strings.text("common.retry").to_owned();
        let selected_count = self.scan.selected.len();
        let busy = running;
        let theme_copy = *theme;
        let scan_placeholder_bg = super::thumbnails::thumbnail_placeholder_color(
            cx.global::<crate::shell::settings::Settings>().active.dark,
        );

        let mut header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .id("scan-pages-count")
                            .role(Role::Status)
                            .aria_label(SharedString::from(count_aria))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(strings.text("sidebar.pages").to_owned()),
                            )
                            .child(div().text_color(theme.muted).child(count_text)),
                    )
                    .child(
                        div()
                            .id("scan-pages-redetect")
                            .role(Role::Button)
                            .aria_label(SharedString::from(redetect_label))
                            .px_1()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(if can_redetect {
                                theme.text
                            } else {
                                theme.muted.opacity(0.5)
                            })
                            .when(can_redetect, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(theme_copy.selected))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        |_: &MouseDownEvent, window, _| window.prevent_default(),
                                    )
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                        viewer.scan_apply(Act::Detection, 0, window, cx);
                                    }))
                            })
                            .child("↻"),
                    ),
            );

        if show_needs_review {
            header = header.child(
                div()
                    .id("scan-needs-review-toggle")
                    .role(Role::Button)
                    .aria_label(SharedString::from(needs_review_label.clone()))
                    .aria_toggled(if filtered {
                        accesskit::Toggled::True
                    } else {
                        accesskit::Toggled::False
                    })
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(if filtered {
                        theme.warning
                    } else {
                        theme.border
                    })
                    .bg(if filtered {
                        theme.selected
                    } else {
                        theme.chrome
                    })
                    .text_xs()
                    .text_color(theme.warning)
                    .when(!busy, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(theme_copy.selected))
                            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                viewer.scan.rail.needs_review_only =
                                    !viewer.scan.rail.needs_review_only;
                                viewer.scan.rail.followed_page = 0;
                                viewer.record(json!({
                                    "event": "scan-rail-filter",
                                    "needsReviewOnly": viewer.scan.rail.needs_review_only
                                }));
                                cx.notify();
                            }))
                    })
                    .when(busy, |el| el.opacity(0.45))
                    .child(needs_review_label),
            );
        }

        if selected_count >= 2 {
            let selected_label = strings.count("pageOps.pagesSelected", selected_count);
            header = header.child(
                div()
                    .id("scan-pages-selected")
                    .role(Role::Status)
                    .aria_label(SharedString::from(selected_label.clone()))
                    .text_xs()
                    .text_color(theme.primary)
                    .child(selected_label),
            );
        }

        let rows: Vec<_> = self
            .scan
            .rail
            .items
            .iter()
            .map(|item| {
                let page = item.page;
                let record = records.as_ref().and_then(|r| r.page(page));
                let size_review = options
                    .match_page_size
                    .then(|| records.as_ref().and_then(|r| r.size_review(page)))
                    .flatten();
                let own = options.page(page);
                let run_state = self
                    .shared()
                    .map(|shared| shared.read(cx).scan.page_run_state(page, own.excluded))
                    .unwrap_or(PageRunState::Idle);
                let page_findings = findings::page_findings(
                    record,
                    &own,
                    size_review,
                    acknowledged_sizes.contains(&page),
                );
                let flagged = !page_findings.is_empty();
                let customized = options.page_overrides.contains_key(&page);
                let is_leader = page == self.scan.page;
                let is_selected = is_leader || self.scan.selected.contains(&page);
                let summary = scan_rail_row_summary(&options, &own, record, run_state, &strings);
                let attention_text = page_findings.first().map(|&f| {
                    strings
                        .text(findings::summary_key(f, size_review))
                        .to_owned()
                });
                let run_label = match run_state {
                    PageRunState::Detecting => Some(fill(
                        strings.text("scanCleanup.pages.detectionPending"),
                        &[("page", page.to_string())],
                    )),
                    PageRunState::Processing => Some(fill(
                        strings.text("scanCleanup.pages.processing"),
                        &[("page", page.to_string())],
                    )),
                    PageRunState::Processed => {
                        Some(strings.text("scanCleanup.pages.processed").to_owned())
                    }
                    PageRunState::Idle => None,
                };
                let mut aria_parts = vec![page.to_string()];
                if !summary.is_empty() {
                    aria_parts.push(summary.clone());
                }
                if let Some(status) = &run_label {
                    aria_parts.push(status.clone());
                }
                if let Some(attention) = &attention_text {
                    aria_parts.push(attention.clone());
                }
                if customized {
                    aria_parts.push(
                        strings
                            .text("scanCleanup.settings.scope.pageCustomized")
                            .to_owned(),
                    );
                }

                let eye_targets_sel = selected_count >= 2 && self.scan.selected.contains(&page);
                let exclude_label = if eye_targets_sel {
                    fill(
                        strings.text(if own.excluded {
                            "scanCleanup.pages.includeSelectedInOutput"
                        } else {
                            "scanCleanup.pages.excludeSelectedInOutput"
                        }),
                        &[("count", selected_count.to_string())],
                    )
                } else {
                    strings
                        .text(if own.excluded {
                            "scanCleanup.pages.excludedFromOutput"
                        } else {
                            "scanCleanup.pages.includeInOutput"
                        })
                        .to_owned()
                };
                let failed = item.key.as_ref().is_some_and(|key| {
                    self.document
                        .as_ref()
                        .is_some_and(|doc| doc.tiles.thumbnail_failed(key))
                });
                let at = item.bounds.origin - self.scan.rail.origin;

                let mut markers = div().flex().items_center().gap_1();
                if customized {
                    markers = markers.child(
                        div()
                            .id(("scan-page-customized", page as usize))
                            .aria_label(SharedString::from(
                                strings
                                    .text("scanCleanup.settings.scope.pageCustomized")
                                    .to_owned(),
                            ))
                            .text_xs()
                            .text_color(theme.primary)
                            .child("●"),
                    );
                }
                match run_state {
                    PageRunState::Detecting | PageRunState::Processing => {
                        if let Some(active_label) = run_label.clone() {
                            markers = markers.child(
                                div()
                                    .id(("scan-page-active", page as usize))
                                    .aria_label(SharedString::from(active_label))
                                    .text_xs()
                                    .text_color(theme.primary)
                                    .child("⟳"),
                            );
                        }
                    }
                    PageRunState::Processed => {
                        markers = markers.child(
                            div()
                                .id(("scan-page-processed", page as usize))
                                .aria_label(SharedString::from(
                                    strings.text("scanCleanup.pages.processed").to_owned(),
                                ))
                                .text_xs()
                                .text_color(theme.primary)
                                .child("✓"),
                        );
                    }
                    PageRunState::Idle => {
                        if let Some(attention) = attention_text.clone() {
                            markers = markers.child(
                                div()
                                    .id(("scan-page-attention", page as usize))
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(attention))
                                    .px_0p5()
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        viewer.scan_select_page(page, Modifiers::default(), cx);
                                    }))
                                    .child("⚠"),
                            );
                        }
                    }
                }

                div()
                    .id(("scan-page", page as usize))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(aria_parts.join(" · ")))
                    .aria_selected(is_selected)
                    .aria_position_in_set(item.position)
                    .when(is_leader, |el| el.aria_active_descendant())
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .w(item.bounds.size.width)
                    .h(item.bounds.size.height + px(SCAN_RAIL_LABEL_HEIGHT))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                        viewer.scan_select_page(page, event.modifiers(), cx)
                    }))
                    .child(
                        div()
                            .relative()
                            .w(item.bounds.size.width)
                            .h(item.bounds.size.height)
                            .when(own.excluded, |el| el.bg(theme.chrome.opacity(0.55)))
                            .child(
                                div()
                                    .id(("scan-page-exclude", page as usize))
                                    .role(Role::Switch)
                                    .aria_label(SharedString::from(exclude_label))
                                    .aria_toggled(if !own.excluded {
                                        accesskit::Toggled::True
                                    } else {
                                        accesskit::Toggled::False
                                    })
                                    .absolute()
                                    .top(px(4.0))
                                    .right(px(4.0))
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if own.excluded {
                                        theme.warning
                                    } else {
                                        theme.border
                                    })
                                    .bg(theme.chrome.opacity(0.92))
                                    .text_xs()
                                    .text_color(if own.excluded {
                                        theme.warning
                                    } else {
                                        theme.text
                                    })
                                    .when(!busy, |el| {
                                        el.cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|_, _: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                }),
                                            )
                                            .on_click(cx.listener(
                                                move |viewer, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    viewer.scan_toggle_excluded(page, cx);
                                                },
                                            ))
                                    })
                                    .child(if own.excluded { "✕" } else { "◉" }),
                            )
                            .when(failed, |el| {
                                el.child(
                                    div()
                                        .id(("scan-thumb-retry", page as usize))
                                        .role(Role::Button)
                                        .aria_label(SharedString::from(retry_word.clone()))
                                        .absolute()
                                        .bottom(px(4.0))
                                        .right(px(4.0))
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.elevated)
                                        .border_1()
                                        .border_color(theme.error)
                                        .text_xs()
                                        .text_color(theme.error)
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|_, _: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .on_click(cx.listener(
                                            move |viewer, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(doc) = viewer.document.as_mut() {
                                                    doc.tiles.retry_failed_thumbnail(page);
                                                }
                                                cx.notify();
                                            },
                                        ))
                                        .child(retry_word.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(SCAN_RAIL_LABEL_HEIGHT))
                            .pt_1()
                            .flex()
                            .flex_col()
                            .justify_start()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if own.excluded {
                                                theme.muted
                                            } else if is_leader {
                                                theme.primary
                                            } else {
                                                theme.text
                                            })
                                            .when(is_leader, |el| {
                                                el.font_weight(gpui::FontWeight::SEMIBOLD)
                                            })
                                            .child(page.to_string()),
                                    )
                                    .child(markers),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(
                                        if own.excluded || run_state == PageRunState::Detecting {
                                            theme.muted
                                        } else if flagged {
                                            theme.warning
                                        } else {
                                            theme.muted
                                        },
                                    )
                                    .truncate()
                                    .child(summary),
                            ),
                    )
            })
            .collect();

        let flagged_set: BTreeSet<u32> = flagged.into_iter().collect();
        let list = div()
            .id("scan-pages")
            .role(Role::List)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.pages.title").to_owned(),
            ))
            .aria_size_of_set(displayed.len())
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                viewer.scroll_scan_rail_wheel(event.delta);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                    let Some(shown) = viewer.scan.rail.shown else {
                        return;
                    };
                    if f32::from(event.position.x)
                        < f32::from(shown.right()) - SCAN_RAIL_SCROLLBAR - 2.0
                    {
                        return;
                    }
                    let Some(bar) = viewer.scan.rail.bar() else {
                        return;
                    };
                    let y = f64::from(f32::from(event.position.y - shown.origin.y));
                    let delta = bar.page_delta(y);
                    if delta == 0.0 {
                        viewer.scan.rail.thumb_drag = Some(y - bar.top);
                    } else {
                        viewer.scan.rail.scroll = (f64::from(viewer.scan.rail.scroll) + delta)
                            .clamp(0.0, bar.range)
                            as f32;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                let Some(grab) = viewer.scan.rail.thumb_drag else {
                    return;
                };
                if !event.dragging() {
                    viewer.scan.rail.thumb_drag = None;
                    return;
                }
                if let (Some(shown), Some(bar)) = (viewer.scan.rail.shown, viewer.scan.rail.bar()) {
                    let y = f64::from(f32::from(event.position.y - shown.origin.y));
                    viewer.scan.rail.scroll = bar.scroll_at(y, grab) as f32;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseUpEvent, _, _| {
                    viewer.scan.rail.thumb_drag = None;
                }),
            )
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let scale_factor = window.scale_factor();
                            entity.update(cx, |viewer, cx| {
                                if viewer.prepare_scan_rail(bounds, scale_factor, cx) {
                                    cx.notify();
                                }
                            });
                        }
                    },
                    move |bounds, (), window, cx| {
                        let now = std::time::Instant::now();
                        let (show_set, reveal_wait) = entity.update(cx, |viewer, _| {
                            let Some(document) = &viewer.document else {
                                return (std::collections::HashSet::new(), None);
                            };
                            let visible_ready: Vec<(usize, bool)> = viewer
                                .scan
                                .rail
                                .items
                                .iter()
                                .filter(|item| item.visible)
                                .map(|item| {
                                    let ready = item.key.as_ref().is_some_and(|key| {
                                        document.tiles.thumbnail_image(key).is_some()
                                    });
                                    (item.page as usize, ready)
                                })
                                .collect();
                            viewer.scan.rail.reveal.resolve(&visible_ready, now)
                        });
                        if let Some(delay) = reveal_wait {
                            entity.update(cx, |viewer, cx| {
                                if viewer.scan.rail.reveal.deadline_task.is_none() {
                                    viewer.scan.rail.reveal.deadline_task =
                                        Some(cx.spawn(async move |this, cx| {
                                            cx.background_executor().timer(delay).await;
                                            let _ = this.update(cx, |viewer, cx| {
                                                viewer.scan.rail.reveal.deadline_task = None;
                                                cx.notify();
                                            });
                                        }));
                                }
                            });
                        } else {
                            entity.update(cx, |viewer, _| {
                                viewer.scan.rail.reveal.deadline_task = None;
                            });
                        }

                        let mut painted = Vec::new();
                        {
                            let viewer = entity.read(cx);
                            if let Some(document) = &viewer.document {
                                for item in &viewer.scan.rail.items {
                                    if !item.visible {
                                        continue;
                                    }
                                    let is_leader = item.page == viewer.scan.page;
                                    let is_selected =
                                        is_leader || viewer.scan.selected.contains(&item.page);
                                    let is_flagged = flagged_set.contains(&item.page);
                                    if is_selected {
                                        let ring = Bounds::new(
                                            item.bounds.origin - point(px(4.0), px(4.0)),
                                            item.bounds.size + size(px(8.0), px(8.0)),
                                        );
                                        window.paint_quad(fill_quad(ring, theme_copy.selected));
                                    }
                                    if is_leader {
                                        let ring = Bounds::new(
                                            item.bounds.origin - point(px(2.0), px(2.0)),
                                            item.bounds.size + size(px(4.0), px(4.0)),
                                        );
                                        window.paint_quad(fill_quad(ring, theme_copy.primary));
                                    } else if is_flagged {
                                        let ring = Bounds::new(
                                            item.bounds.origin - point(px(2.0), px(2.0)),
                                            item.bounds.size + size(px(4.0), px(4.0)),
                                        );
                                        window.paint_quad(fill_quad(ring, theme_copy.warning));
                                    }
                                    if show_set.contains(&(item.page as usize))
                                        && let Some(key) = &item.key
                                        && let Some((painted_key, image)) =
                                            document.tiles.thumbnail_image(key)
                                    {
                                        window.paint_quad(fill_quad(item.bounds, rgb(0xffffff)));
                                        if window
                                            .paint_image(
                                                item.bounds,
                                                item.bounds,
                                                Default::default(),
                                                image.clone(),
                                                0,
                                                false,
                                            )
                                            .is_ok()
                                        {
                                            painted.push(painted_key.clone());
                                        }
                                    } else {
                                        window.paint_quad(fill_quad(
                                            item.bounds,
                                            scan_placeholder_bg,
                                        ));
                                    }
                                }
                                if let Some(bar) = viewer.scan.rail.bar() {
                                    let track = Bounds::new(
                                        point(
                                            bounds.right() - px(SCAN_RAIL_SCROLLBAR),
                                            bounds.origin.y,
                                        ),
                                        size(px(SCAN_RAIL_SCROLLBAR), bounds.size.height),
                                    );
                                    window.paint_quad(fill_quad(
                                        track,
                                        theme_copy.border.opacity(0.25),
                                    ));
                                    let thumb = Bounds::new(
                                        point(
                                            bounds.right() - px(SCAN_RAIL_SCROLLBAR - 1.0),
                                            bounds.origin.y + px(bar.top as f32),
                                        ),
                                        size(px(SCAN_RAIL_SCROLLBAR - 2.0), px(bar.length as f32)),
                                    );
                                    window.paint_quad(fill_quad(
                                        thumb,
                                        theme_copy.muted.opacity(0.7),
                                    ));
                                }
                            }
                        }
                        if !painted.is_empty() {
                            let dropped = entity.update(cx, |viewer, _| {
                                let mut dropped = Vec::new();
                                if let Some(document) = viewer.document.as_mut() {
                                    for key in &painted {
                                        document.tiles.painted(key, &mut viewer.ledger);
                                    }
                                    dropped
                                        .extend(document.tiles.frame_painted(&mut viewer.ledger));
                                }
                                dropped
                            });
                            for image in dropped {
                                let _ = window.drop_image(image);
                            }
                        }
                    },
                )
                .size_full(),
            )
            .children(rows);

        div()
            .id("scan-pages-rail")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(if self.scan.narrow {
                NARROW_PAGE_LIST
            } else {
                PAGE_LIST
            }))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(theme.border)
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn scan_rail(
        &self,
        rows: Vec<Row>,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.scan.row.min(rows.len().saturating_sub(1));
        let mut rail = div()
            .id("scan-settings")
            .role(Role::List)
            .aria_label(SharedString::from(text(cx, "scanCleanup.settings.title")))
            .flex()
            .flex_col()
            .map(|s| {
                if self.scan.narrow {
                    s.flex_1().min_h(px(NARROW_SETTINGS_HEIGHT)).border_t_1()
                } else {
                    s.flex_none().w(px(RAIL)).h_full().min_h_0().border_r_1()
                }
            })
            .gap_1()
            .p_2()
            .border_color(theme.border)
            .overflow_y_scroll();
        for (index, row) in rows.into_iter().enumerate() {
            if matches!(
                row.act,
                Act::Back
                    | Act::Undo
                    | Act::Redo
                    | Act::ZoomOut
                    | Act::ZoomReset
                    | Act::ZoomIn
                    | Act::Detection
                    | Act::CleanUp
                    | Act::CleanUpPage
                    | Act::StopRun
            ) {
                continue;
            }
            if let Some(section) = row.section.clone() {
                rail = rail.child(
                    div()
                        .id(("scan-section", index))
                        .role(Role::Heading)
                        .pt_2()
                        .text_sm()
                        .text_color(theme.muted)
                        .child(section),
                );
            }
            if let Some(notice) = row.notice.clone() {
                rail = rail.child(
                    div()
                        .id(("scan-finding-notice", index))
                        .role(Role::Status)
                        .aria_label(SharedString::from(notice.clone()))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.warning)
                        .text_xs()
                        .text_color(theme.warning)
                        .whitespace_normal()
                        .child(notice),
                );
            }
            rail = rail.child(self.scan_row(index, row, focused && index == selected, theme, cx));
        }
        rail.into_any_element()
    }

    fn scan_row(
        &self,
        index: usize,
        row: Row,
        current: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let act = row.act;
        let steps = !matches!(
            act,
            Act::Back
                | Act::Undo
                | Act::Redo
                | Act::ZoomOut
                | Act::ZoomReset
                | Act::ZoomIn
                | Act::Detection
                | Act::CleanUp
                | Act::CleanUpPage
                | Act::StopRun
                | Act::ResetDocument
                | Act::ResetPage
                | Act::ResetPageMargins
                | Act::PrevFlagged
                | Act::NextFlagged
                | Act::FindingAction(_)
                | Act::AddZone
                | Act::ZoneItem(_, _)
                | Act::DeleteZone
                | Act::ContentBox(_)
        ) && row.toggled.is_none();
        let aria = if row.value.is_empty() {
            row.label.clone()
        } else {
            format!("{} {}", row.label, row.value)
        };
        let role = if row.toggled.is_some() {
            Role::CheckBox
        } else if steps {
            Role::SpinButton
        } else {
            Role::Button
        };
        let arrow = |id: &'static str, glyph: &'static str, delta: i32| {
            div()
                .id(SharedString::from(format!("{}-{id}", act.id())))
                .role(Role::Button)
                .aria_label(SharedString::from(text(
                    cx,
                    if delta < 0 {
                        "common.decrement"
                    } else {
                        "common.increment"
                    },
                )))
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .child(glyph)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.scan.row = index;
                    viewer.scan_apply(act, delta, window, cx);
                    cx.stop_propagation();
                }))
        };
        let mut value = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .ml_auto()
            .max_w_full()
            .text_color(theme.primary);
        if steps && row.enabled {
            value = value.child(arrow("less", "‹", -1));
        }
        value = value.child(div().min_w_0().whitespace_normal().child(row.value));
        if steps && row.enabled {
            value = value.child(arrow("more", "›", 1));
        }
        div()
            .id(act.id())
            .role(role)
            .aria_label(SharedString::from(aria))
            .aria_selected(current)
            .when_some(row.toggled, |s, toggled| s.aria_toggled(toggled))
            .when(current, |s| s.bg(theme.selected).aria_active_descendant())
            .flex()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_x_2()
            .gap_y_0p5()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .when(!row.enabled, |s| s.opacity(0.45))
            .child(div().max_w_full().whitespace_normal().child(row.label))
            .child(value)
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .when(row.enabled, |s| {
                s.cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.scan.active_placement = None;
                        viewer.scan.row = index;
                        if !steps
                            || matches!(
                                act,
                                Act::Output
                                    | Act::Binarization
                                    | Act::Layout
                                    | Act::ReadingOrder
                                    | Act::Alignment
                                    | Act::Despeckle
                                    | Act::DewarpDepth
                                    | Act::PageScope
                                    | Act::CopyToScope
                                    | Act::Rotation
                                    | Act::PageSkew
                                    | Act::PageLayout
                                    | Act::ManualSplit
                                    | Act::PageOutput
                                    | Act::PagePlacement(_)
                                    | Act::ZoneMode
                                    | Act::ZoneLayer
                            )
                        {
                            viewer.scan_apply(act, 0, window, cx);
                        }
                    }))
            })
            .into_any_element()
    }

    fn scan_toolbar(
        &self,
        rows: &[Row],
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.scan.row.min(rows.len().saturating_sub(1));
        let mut bar = div()
            .id("scan-toolbar")
            .role(Role::Toolbar)
            .aria_label(SharedString::from(text(cx, "scanCleanup.workspaceTitle")))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_lg()
                    .child(text(cx, "scanCleanup.workspaceTitle")),
            );
        for (index, row) in rows.iter().enumerate() {
            if !matches!(
                row.act,
                Act::Back
                    | Act::Undo
                    | Act::Redo
                    | Act::ZoomOut
                    | Act::ZoomReset
                    | Act::ZoomIn
                    | Act::Detection
                    | Act::CleanUp
                    | Act::CleanUpPage
                    | Act::StopRun
            ) {
                continue;
            }
            let act = row.act;
            let current = focused && index == selected;
            let mut button = div()
                .id(act.id())
                .debug_selector(move || act.id().to_string())
                .role(Role::Button)
                .aria_label(SharedString::from(row.label.clone()))
                .aria_selected(current)
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .text_sm()
                .when(current, |s| s.bg(theme.selected).aria_active_descendant())
                .child(row.label.clone())
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                });
            button = if row.enabled {
                button
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.scan.row = index;
                        viewer.scan_apply(act, 0, window, cx)
                    }))
            } else {
                button.opacity(0.45)
            };
            bar = bar.child(button);
        }
        if let Some((message, error)) = self.scan_status(cx) {
            bar = bar.child(
                div()
                    .id("scan-status")
                    .debug_selector(|| "scan-status".into())
                    .role(if error { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(message.clone()))
                    .min_w_0()
                    .whitespace_normal()
                    .text_sm()
                    .text_color(if error { theme.warning } else { theme.muted })
                    .child(message),
            );
        }
        bar.into_any_element()
    }

    fn scan_preview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let strings = cx.global::<Settings>().active.strings.clone();
        let page = self.scan.page;
        let shown = self.scan_current_preview();
        let options = self.scan_options(cx);
        let own = options.page(page);
        let stale = self.scan.pending.is_some();
        let original_label = fill(
            strings.text("scanCleanup.preview.originalAlt"),
            &[("page", page.to_string())],
        );
        let mut cleaned = div()
            .id("scan-cleaned")
            .flex()
            .flex_row()
            .gap_2()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(stale, |s| s.opacity(0.6));
        let mut notes = Vec::new();
        if own.excluded {
            notes.push(strings.text("scanCleanup.preview.excluded").to_owned());
        } else if options.skip_blank_pages
            && self.shared().is_some_and(|shared| {
                let document = shared.read(cx);
                document
                    .scan
                    .current(document.generation)
                    .and_then(|records| records.page(page))
                    .is_some_and(|record| record.blank())
            })
        {
            notes.push(strings.text("scanCleanup.preview.blankSkipped").to_owned());
        }
        if let Some(shown) = shown {
            if !shown.detected {
                notes.push(
                    strings
                        .text("scanCleanup.preview.matchedCanvasProvisional")
                        .to_owned(),
                );
            }
            let shared_canvas_sizes: Vec<(f32, f32)> = shown
                .outputs
                .iter()
                .map(|output| {
                    let s = output.image.size(0);
                    (s.width.0 as f32, s.height.0 as f32)
                })
                .collect();
            for (index, output) in shown.outputs.iter().enumerate() {
                let half = output.half;
                let image = output.image.clone();
                let half_label = strings.text(half_key(half)).to_owned();
                let label = format!(
                    "{} · {} · {}",
                    fill(
                        strings.text("scanCleanup.preview.cleanedAlt"),
                        &[("page", page.to_string()), ("half", half_label.clone())],
                    ),
                    strings.text(short_mode_key(output.mode)),
                    fill(
                        strings.text("scanCleanup.preview.placement"),
                        &[("half", half_label)],
                    ),
                );
                let (w, h) = shared_canvas_sizes[index];
                let all_canvas_sizes = shared_canvas_sizes.clone();
                let is_active = self.scan.active_placement == Some(half)
                    || self
                        .scan
                        .placement_drag
                        .as_ref()
                        .is_some_and(|d| d.half == half);
                let active_alignment = self
                    .scan
                    .placement_drag
                    .as_ref()
                    .filter(|d| d.half == half && d.moved)
                    .map(|d| d.hover)
                    .or_else(|| own.placement_overrides.get(half).copied())
                    .unwrap_or(options.page_alignment);
                let primary_color = theme.primary;
                let muted_color = theme.muted;
                let entity_out = entity.clone();
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let canvas_content = output.canvas_content;
                let fold_clip = output.fold_clip;
                let detail_tile = self
                    .scan
                    .detail_shown
                    .as_ref()
                    .filter(|(k, _)| k.base == shown.key)
                    .and_then(|(_, tiles)| tiles.iter().find(|t| t.half == half))
                    .map(|t| (t.region, t.image.clone()));
                cleaned = cleaned.child(
                    div()
                        .id(("scan-output", index))
                        .role(Role::Image)
                        .aria_label(SharedString::from(label))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .cursor_pointer()
                        .when(is_active, |s| s.border_1().border_color(primary_color))
                        .child(
                            canvas(
                                move |bounds, _, cx| {
                                    let fitted = zoomed_bounds(
                                        fit_with_shared_scale(bounds, w, h, &all_canvas_sizes),
                                        zoom,
                                        pan,
                                    );
                                    entity_out.update(cx, |viewer, _| {
                                        viewer.scan_output_painted(half, fitted)
                                    });
                                    fitted
                                },
                                move |_, fitted, window, _| {
                                    window.paint_quad(fill_quad(fitted, rgb(0xffffff)));
                                    let _ = window.paint_image(
                                        fitted,
                                        fitted,
                                        Default::default(),
                                        image.clone(),
                                        0,
                                        false,
                                    );
                                    // PR-S12: paint sharper detail tile over the retained base,
                                    // aligned to matched-canvas content bounds and fold-clipped.
                                    if let Some((region, tile_image)) = detail_tile.clone() {
                                        let (tile_bounds, clip_bounds) = detail_tile_geometry(
                                            fitted,
                                            canvas_content,
                                            fold_clip,
                                            region,
                                        );
                                        let mask =
                                            clip_bounds.intersect(&window.content_mask().bounds);
                                        if mask.size.width > px(0.0) && mask.size.height > px(0.0) {
                                            window.with_content_mask(
                                                Some(gpui::ContentMask { bounds: mask }),
                                                |window| {
                                                    let _ = window.paint_image(
                                                        tile_bounds,
                                                        tile_bounds,
                                                        Default::default(),
                                                        tile_image,
                                                        0,
                                                        false,
                                                    );
                                                },
                                            );
                                        }
                                    }
                                    if is_active {
                                        let (ox, oy) = (
                                            f32::from(fitted.origin.x),
                                            f32::from(fitted.origin.y),
                                        );
                                        let (fw, fh) = (
                                            f32::from(fitted.size.width),
                                            f32::from(fitted.size.height),
                                        );
                                        for anchor in FIXED_ALIGNMENTS {
                                            if let Some((ax, ay)) = alignment_anchor_point(anchor) {
                                                let nearest = anchor == active_alignment;
                                                let radius =
                                                    if nearest { 5.0_f32 } else { 3.0_f32 };
                                                let color = if nearest {
                                                    primary_color
                                                } else {
                                                    muted_color
                                                };
                                                window.paint_quad(fill_quad(
                                                    Bounds::new(
                                                        point(
                                                            px(ox + ax * fw - radius),
                                                            px(oy + ay * fh - radius),
                                                        ),
                                                        size(px(radius * 2.0), px(radius * 2.0)),
                                                    ),
                                                    color,
                                                ));
                                            }
                                        }
                                    }
                                },
                            )
                            .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                if let Some(focus) = viewer.scan.focus.clone() {
                                    window.focus(&focus, cx);
                                }
                                viewer.scan_placement_press(half, event, cx);
                            }),
                        )
                        .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                            if event.dragging() {
                                viewer.scan_placement_move(event, cx);
                            }
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::scan_placement_release))
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(Self::scan_placement_release),
                        ),
                );
            }
        }
        let boxes: Vec<(Area, bool)> = shown
            .map(|shown| {
                shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let manual = own.manual_content_boxes.get(output.half).is_some()
                            || self
                                .scan
                                .drag
                                .as_ref()
                                .is_some_and(|d| d.half == output.half);
                        Some((self.scan_box(shown, output, &own)?, manual))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let original = shown.map(|shown| (shown.original.clone(), shown.turned));
        let current_record = self.shared().and_then(|shared| {
            let doc = shared.read(cx);
            doc.scan
                .current(doc.generation)
                .and_then(|r| r.page(page))
                .cloned()
        });
        let cutter_paint = self
            .scan_cutter_x(shown, &own, current_record.as_ref())
            .map(|x| {
                (
                    x,
                    own.manual_split.is_some() || self.scan.cutter_drag.is_some(),
                )
            });
        let mut zones_paint: Vec<(Area, bool, bool)> = Vec::new();
        for (idx, zone) in own.manual_zones.picture.iter().enumerate() {
            if let Some((zx, zy, zw, zh)) = zone.polygon.bounds() {
                let is_eraser = zone.layer != PictureZoneLayer::Painter2;
                let selected = self.scan.selected_zone == Some((ZoneKind::Picture, idx));
                zones_paint.push((
                    Area {
                        x: zx,
                        y: zy,
                        w: zw,
                        h: zh,
                    },
                    is_eraser,
                    selected,
                ));
            }
        }
        for (idx, poly) in own.manual_zones.fill.iter().enumerate() {
            if let Some((zx, zy, zw, zh)) = poly.bounds() {
                let selected = self.scan.selected_zone == Some((ZoneKind::Fill, idx));
                zones_paint.push((
                    Area {
                        x: zx,
                        y: zy,
                        w: zw,
                        h: zh,
                    },
                    true,
                    selected,
                ));
            }
        }
        if let Some(drag) = &self.scan.zone_drag {
            let area = zone_bounds_from_drag(drag.start, drag.now);
            zones_paint.push((area, drag.kind == ZoneKind::Fill, true));
        }
        let primary = theme.primary;
        let warning = theme.warning;
        let muted = theme.muted;
        let zoom = self.scan.zoom;
        let pan = self.scan.pan;
        let original_view = div()
            .id("scan-original")
            .role(Role::Image)
            .aria_label(SharedString::from(original_label))
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .relative()
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let fitted = original.as_ref().map(|(_, (w, h))| {
                                zoomed_bounds(fit(bounds, *w as f32, *h as f32), zoom, pan)
                            });
                            let scale = window.scale_factor();
                            entity.update(cx, |viewer, cx| viewer.scan_painted(fitted, scale, cx));
                            (fitted, original)
                        }
                    },
                    move |_, (fitted, original), window, _| {
                        let (Some(fitted), Some((image, _))) = (fitted, original) else {
                            return;
                        };
                        window.paint_quad(fill_quad(fitted, rgb(0xffffff)));
                        let _ =
                            window.paint_image(fitted, fitted, Default::default(), image, 0, false);
                        let (x, y) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
                        let (w, h) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
                        for (area, manual) in &boxes {
                            let color = if *manual { primary } else { muted };
                            let b = Bounds::new(
                                point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
                                size(px(area.w as f32 * w), px(area.h as f32 * h)),
                            );
                            let line = 2.;
                            for edge in [
                                Bounds::new(b.origin, size(b.size.width, px(line))),
                                Bounds::new(
                                    point(b.origin.x, b.origin.y + b.size.height - px(line)),
                                    size(b.size.width, px(line)),
                                ),
                                Bounds::new(b.origin, size(px(line), b.size.height)),
                                Bounds::new(
                                    point(b.origin.x + b.size.width - px(line), b.origin.y),
                                    size(px(line), b.size.height),
                                ),
                            ] {
                                window.paint_quad(fill_quad(edge, color));
                            }
                            for (cx_, cy) in [
                                (b.origin.x, b.origin.y),
                                (b.origin.x + b.size.width, b.origin.y),
                                (b.origin.x, b.origin.y + b.size.height),
                                (b.origin.x + b.size.width, b.origin.y + b.size.height),
                            ] {
                                window.paint_quad(fill_quad(
                                    Bounds::new(
                                        point(cx_ - px(4.), cy - px(4.)),
                                        size(px(8.), px(8.)),
                                    ),
                                    color,
                                ));
                            }
                        }
                        // PR-S07: paint the spread cutter line and grab handle.
                        if let Some((cut_x, manual)) = cutter_paint {
                            let color = if manual { primary } else { warning };
                            let cx_ = px(x + cut_x as f32 * w);
                            window.paint_quad(fill_quad(
                                Bounds::new(point(cx_ - px(1.5), px(y)), size(px(3.), px(h))),
                                color,
                            ));
                            window.paint_quad(fill_quad(
                                Bounds::new(
                                    point(cx_ - px(6.), px(y + h * 0.5 - 12.)),
                                    size(px(12.), px(24.)),
                                ),
                                color,
                            ));
                        }
                        // PR-S08: paint manual picture and fill zone overlays.
                        for (area, is_fill_or_eraser, selected) in &zones_paint {
                            let color = if *is_fill_or_eraser { warning } else { primary };
                            let b = Bounds::new(
                                point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
                                size(px(area.w as f32 * w), px(area.h as f32 * h)),
                            );
                            let line = if *selected { 3. } else { 2. };
                            for edge in [
                                Bounds::new(b.origin, size(b.size.width, px(line))),
                                Bounds::new(
                                    point(b.origin.x, b.origin.y + b.size.height - px(line)),
                                    size(b.size.width, px(line)),
                                ),
                                Bounds::new(b.origin, size(px(line), b.size.height)),
                                Bounds::new(
                                    point(b.origin.x + b.size.width - px(line), b.origin.y),
                                    size(px(line), b.size.height),
                                ),
                            ] {
                                window.paint_quad(fill_quad(edge, color));
                            }
                        }
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    // The keyboard stays with the workspace: its undo follows a drag.
                    window.prevent_default();
                    viewer.scan.active_placement = None;
                    if let Some(focus) = viewer.scan.focus.clone() {
                        window.focus(&focus, cx);
                    }
                    viewer.scan_press(event, cx)
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                if event.dragging() {
                    viewer.scan_move(event, cx)
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::scan_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::scan_release));
        let heading = |key: &'static str| {
            div()
                .text_sm()
                .text_color(theme.muted)
                .child(strings.text(key).to_owned())
        };
        div()
            .id("scan-preview")
            .debug_selector(|| "scan-preview".into())
            .role(Role::Region)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.title").to_owned(),
            ))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .map(|s| {
                if self.scan.narrow {
                    s.min_h(px(NARROW_PREVIEW_HEIGHT))
                } else {
                    s.min_h_0()
                }
            })
            .p_2()
            .gap_1()
            .children(notes.into_iter().enumerate().map(|(index, note)| {
                div()
                    .id(("scan-note", index))
                    .role(Role::Status)
                    .text_sm()
                    .text_color(theme.muted)
                    .child(note)
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(heading("scanCleanup.preview.original")),
                    )
                    .child(div().flex_1().child(heading("scanCleanup.preview.cleaned"))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                        viewer.scan_scroll(event, cx)
                    }))
                    .child(original_view)
                    .child(cleaned),
            )
            .into_any_element()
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
    pub(super) fn scan_toast(&self, tab_id: &str, cx: &App) -> Option<crate::ui::ToastItem> {
        use crate::ui::{ToastItem, ToastLifetime, ToastTone};
        let shared = self.shared()?.clone();
        let document = shared.read(cx);
        let summary = document.scan.made.as_ref()?;
        let strings = &cx.global::<Settings>().active.strings;
        let line = summary_text(summary, strings);
        let warning = summary.lost_source_content();
        let mut item = ToastItem::new(
            format!("scan-summary-{tab_id}"),
            if warning {
                ToastTone::Warning
            } else {
                ToastTone::Success
            },
            line.clone(),
        )
        .lifetime(if warning {
            ToastLifetime::Persistent
        } else {
            ToastLifetime::Default
        });
        let weak = shared.downgrade();
        item = item.on_dismiss(move |_, cx| {
            let _ = weak.update(cx, |document, cx| {
                document.scan.made = None;
                cx.notify();
            });
        });
        Some(item)
    }

    pub(super) fn scan_element(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.scan.open {
            return None;
        }
        self.shared()?;
        self.scan_refresh_preview(cx);
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        let rows = self.scan_rows(cx);
        if self.scan.row >= rows.len() {
            self.scan.row = rows.len().saturating_sub(1);
        }
        let focused = self.scan_focused(window);
        let toolbar = self.scan_toolbar(&rows, focused, &theme, cx);
        let rail = self.scan_rail(rows, focused, &theme, cx);
        let pages = self.scan_page_list(&theme, cx);
        let preview = self.scan_preview(&theme, cx);
        let body = if self.scan.narrow {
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
                        .child(rail),
                )
        } else {
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .child(rail)
                .child(pages)
                .child(preview)
        };
        let entity = cx.entity();
        let measure = canvas(
            move |bounds, _, cx| {
                let narrow = bounds.size.width < px(NARROW_PANE);
                if entity.read(cx).scan.narrow != narrow {
                    let entity = entity.clone();
                    // A notification made while the frame is drawn is dropped.
                    cx.defer(move |cx| {
                        entity.update(cx, |viewer, cx| {
                            viewer.scan.narrow = narrow;
                            cx.notify();
                        })
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        // A pane too short for the narrow arrangement scrolls as a whole.
        let content = div()
            .id("scan-cleanup")
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "scanCleanup.workspaceTitle")))
            .when_some(self.scan.focus.clone(), |s, focus| s.track_focus(&focus))
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .child(toolbar)
            .child(body);
        Some(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(theme.chrome)
                .child(measure)
                .child(content)
                .into_any_element(),
        )
    }
}

/// What a finished cleanup says (`scanCleanupRunCoordinator.ts` `handleTerminalState`): pages in and out,
/// what was split, discarded, skipped or left out, and the source pages whose text was not kept.
fn summary_text(summary: &Summary, strings: &crate::shell::catalog::Strings) -> String {
    let mut lines = vec![fill(
        strings.text("scanCleanup.summary"),
        &[
            ("input", summary.input_pages.to_string()),
            ("output", summary.output_pages.to_string()),
        ],
    )];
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
    if let Some(omission) = summary
        .source_text_omission
        .as_ref()
        .filter(|o| o.count > 0)
    {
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
            strings.text("scanCleanup.sourceTextOmitted"),
            &[("count", omission.count.to_string()), ("pages", pages)],
        ));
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

/// `width` × `height` fitted and centred in `bounds`.
fn fit(bounds: Bounds<Pixels>, width: f32, height: f32) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if width <= 0.0 || height <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return Bounds::new(bounds.origin, size(px(0.), px(0.)));
    }
    let scale = (bw / width).min(bh / height);
    let (w, h) = (width * scale, height * scale);
    Bounds::new(
        point(
            bounds.origin.x + px((bw - w) / 2.0),
            bounds.origin.y + px((bh - h) / 2.0),
        ),
        size(px(w), px(h)),
    )
}

/// Fits `width` × `height` inside `slot` using the single scale that fits every canvas in
/// `all_canvases` into an equal-sized slot (`resolvePreviewOutputFitSizes`), so spread halves
/// keep their true relative proportions and align vertically.
fn fit_with_shared_scale(
    slot: Bounds<Pixels>,
    width: f32,
    height: f32,
    all_canvases: &[(f32, f32)],
) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(slot.size.width), f32::from(slot.size.height));
    if width <= 0.0 || height <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return Bounds::new(slot.origin, size(px(0.), px(0.)));
    }
    let scale = all_canvases
        .iter()
        .filter(|&&(cw, ch)| cw > 0.0 && ch > 0.0)
        .map(|&(cw, ch)| (bw / cw).min(bh / ch))
        .fold(f32::INFINITY, f32::min);
    let scale = if scale.is_finite() {
        scale
    } else {
        (bw / width).min(bh / height)
    };
    let (w, h) = (width * scale, height * scale);
    Bounds::new(
        point(
            slot.origin.x + px((bw - w) / 2.0),
            slot.origin.y + px((bh - h) / 2.0),
        ),
        size(px(w), px(h)),
    )
}

/// Computes the screen bounds and canvas+fold clip mask for a high-DPI detail tile over `fitted`.
fn detail_tile_geometry(
    fitted: Bounds<Pixels>,
    canvas_content: Area,
    fold_clip: (f64, f64),
    region: Area,
) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let (ox, oy) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    let cx0 = ox + canvas_content.x as f32 * fw;
    let cy0 = oy + canvas_content.y as f32 * fh;
    let cw = canvas_content.w as f32 * fw;
    let ch = canvas_content.h as f32 * fh;
    let tile_bounds = Bounds::new(
        point(
            px(cx0 + region.x as f32 * cw),
            px(cy0 + region.y as f32 * ch),
        ),
        size(px(region.w as f32 * cw), px(region.h as f32 * ch)),
    );
    let clip_l = cx0 + fold_clip.0 as f32 * cw;
    let clip_r = cx0 + (1.0 - fold_clip.1 as f32) * cw;
    let fold_bounds = Bounds::new(
        point(px(clip_l), fitted.origin.y),
        size(px((clip_r - clip_l).max(0.0)), fitted.size.height),
    );
    let clip_bounds = fitted.intersect(&fold_bounds);
    (tile_bounds, clip_bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn choices_cycle_both_ways() {
        assert_eq!(
            cycle(OutputMode::ALL, OutputMode::Auto, -1),
            OutputMode::Color
        );
        assert_eq!(
            cycle(OutputMode::ALL, OutputMode::Color, 1),
            OutputMode::Auto
        );
        assert_eq!(
            cycle(Binarization::ALL, Binarization::Auto, 3),
            Binarization::Wolf
        );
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
        let line = summary_text(&summary, &strings);
        assert!(
            line.contains(strings.text("scanCleanup.accessibilityTagsRemoved")),
            "expected accessibility tags notice in: {line}"
        );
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
    fn dewarp_depth_and_manual_skew_step_within_contract_bounds() {
        assert_eq!(step_dewarp_depth(None, 1), 1.5);
        assert_eq!(step_dewarp_depth(None, -1), 0.5);
        assert_eq!(step_dewarp_depth(Some(0.5), -1), AUTO_DEWARP_DEPTH_MIN);
        assert_eq!(step_dewarp_depth(Some(4.0), 1), AUTO_DEWARP_DEPTH_MAX);

        assert_eq!(step_manual_skew(None, 1), 0.5);
        assert_eq!(step_manual_skew(None, -1), -0.5);
        assert_eq!(step_manual_skew(Some(-0.5), 1), 0.0);
        assert_eq!(step_manual_skew(Some(15.0), 1), MANUAL_SKEW_MAX_DEGREES);
        assert_eq!(step_manual_skew(Some(-15.0), -1), MANUAL_SKEW_MIN_DEGREES);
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

    #[test]
    fn returning_to_shown_or_cached_preview_retires_pending_and_ignores_late_failure() {
        let key_a = Key {
            page: 1,
            settings: "{\"a\":1}".into(),
            records: 1,
            generation: 1,
        };
        let key_b = Key {
            page: 1,
            settings: "{\"a\":2}".into(),
            records: 1,
            generation: 1,
        };
        let dummy = || {
            Arc::new(Rendered {
                key: key_a.clone(),
                original: image_of(image::RgbaImage::new(4, 4), 0),
                turned: (4, 4),
                rotation: 0,
                outputs: Vec::new(),
                detected: true,
            })
        };

        let mut ws = Workspace {
            shown: Some(dummy()),
            ..Default::default()
        };
        ws.preview_cache.insert(key_a.clone(), dummy());

        // User edits to key_b -> key_b becomes pending (already in flight, keep it).
        let stop_b = Stop::default();
        ws.pending = Some((key_b.clone(), stop_b.clone()));
        assert!(ws.satisfy_or_keep_preview(&key_b));
        assert!(!stop_b.stopped());

        // User undoes back to shown preview key_a -> pending key_b MUST be retired!
        assert!(ws.satisfy_or_keep_preview(&key_a));
        assert!(stop_b.stopped(), "pending preview must be stopped");
        assert!(ws.pending.is_none(), "pending preview must be cleared");

        // Late failure from retired key_b MUST NOT set failed or replace good shown preview!
        assert!(!ws.settle_preview_result(&key_b, Err(Some("native".into()))));
        assert!(ws.failed.is_none());
        assert_eq!(ws.shown.as_ref().map(|s| &s.key), Some(&key_a));

        // Now navigate to page 2 (pending) and return to cached page 1:
        let key_c = Key {
            page: 2,
            settings: "{\"a\":1}".into(),
            records: 1,
            generation: 1,
        };
        let stop_c = Stop::default();
        ws.shown = Some(Arc::new(Rendered {
            key: key_c.clone(),
            original: image_of(image::RgbaImage::new(4, 4), 0),
            turned: (4, 4),
            rotation: 0,
            outputs: Vec::new(),
            detected: true,
        }));
        ws.pending = Some((key_b.clone(), stop_c.clone()));
        assert!(ws.satisfy_or_keep_preview(&key_a));
        assert!(stop_c.stopped(), "returning to cached page retires pending");
        assert_eq!(ws.shown.as_ref().map(|s| &s.key), Some(&key_a));
    }

    #[test]
    fn lru_cache_evicts_oldest_and_drops_stale_generations() {
        let mut cache = LruCache::new(2);
        cache.insert((1u64, 1u32), "p1");
        cache.insert((1u64, 2u32), "p2");
        assert_eq!(cache.get(&(1, 1)), Some("p1")); // promotes (1, 1)
        cache.insert((1u64, 3u32), "p3"); // evicts (1, 2)
        assert_eq!(cache.get(&(1, 2)), None);
        assert_eq!(cache.get(&(1, 1)), Some("p1"));
        cache.retain(|(gen_, _)| *gen_ == 2);
        assert_eq!(cache.get(&(1, 1)), None);
    }

    #[test]
    fn preview_zoom_clamps_pan_and_computes_visible_detail_viewport() {
        assert_eq!(clamp_preview_zoom(0.5), PREVIEW_ZOOM_MIN);
        assert_eq!(clamp_preview_zoom(9.0), PREVIEW_ZOOM_MAX);
        assert_eq!(clamp_preview_pan(1.0, (1.0, -1.0)), (0.0, 0.0));
        assert_eq!(clamp_preview_pan(2.0, (2.0, -2.0)), (0.5, -0.5));

        let center_2x = visible_detail_viewport(2.0, (0.0, 0.0));
        assert!((center_2x.x - 0.25).abs() < 1e-6);
        assert!((center_2x.y - 0.25).abs() < 1e-6);
        assert!((center_2x.w - 0.5).abs() < 1e-6);
        assert!((center_2x.h - 0.5).abs() < 1e-6);
        assert_eq!(quantize_viewport(center_2x), (25, 25, 50, 50));
    }

    #[test]
    fn scan_rail_displayed_pages_filters_flagged_and_keeps_leader() {
        assert_eq!(
            scan_rail_displayed_pages(5, &[2, 4], false, 3),
            vec![1, 2, 3, 4, 5]
        );
        // Filtered rail keeps current leader page 3 even after its finding is resolved.
        assert_eq!(
            scan_rail_displayed_pages(5, &[2, 4], true, 3),
            vec![2, 3, 4]
        );
        // Out-of-range flagged pages are ignored.
        assert_eq!(scan_rail_displayed_pages(3, &[0, 2, 9], true, 2), vec![2]);
    }

    #[test]
    fn scan_rail_exclude_targets_and_honest_counts_match_stable() {
        let selected = BTreeSet::from([2u32, 4u32]);
        assert_eq!(scan_rail_exclude_targets(2, &selected), vec![2, 4]);
        assert_eq!(scan_rail_exclude_targets(3, &selected), vec![3]);
        assert_eq!(scan_rail_exclude_targets(2, &BTreeSet::from([2])), vec![2]);

        let strings = crate::shell::catalog::Strings::default();
        assert_eq!(
            scan_rail_count_badge(200, 200, false, &strings),
            ("200".into(), "200 source pages".into())
        );
        assert_eq!(
            scan_rail_count_badge(3, 200, true, &strings),
            ("3/200".into(), "3 / 200 source pages".into())
        );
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
        };
        assert_eq!(
            scan_rail_row_summary(&options, &own, Some(&record), PageRunState::Idle, &strings),
            "Spread · B&W"
        );
        assert_eq!(
            scan_rail_row_summary(&options, &own, None, PageRunState::Detecting, &strings),
            "Detecting…"
        );
        own.rotation_degrees = 90;
        assert_eq!(
            scan_rail_row_summary(&options, &own, Some(&record), PageRunState::Idle, &strings),
            "Spread · B&W · 90°"
        );
        options.preserve_original_quality = true;
        assert_eq!(
            scan_rail_row_summary(&options, &own, Some(&record), PageRunState::Idle, &strings),
            "Spread · 90°"
        );
        own.excluded = true;
        assert_eq!(
            scan_rail_row_summary(&options, &own, Some(&record), PageRunState::Idle, &strings),
            "Excluded"
        );
    }

    #[test]
    fn scan_rail_label_height_fits_two_text_lines_without_clipping() {
        // Two text_xs lines (~18 px each with Noto Sans descenders) plus top padding need >= 40 px
        // so the summary line ("Einzelseite · S/W", "Page simple · N&B", "Одна · Ч/Б") is never clipped.
        let label_allowance = ScanRail::row_total_height(100.0) - 100.0;
        assert!(
            label_allowance >= 42.0,
            "scan rail label allowance={label_allowance} clips the second label line"
        );
        const {
            assert!(SCAN_RAIL_GAP >= 12.0);
        }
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
                cx.simulate_resize(size(px(width), px(height)));
                cx.run_until_parked();
                for id in [
                    "scan-zoomout",
                    "scan-zoomreset",
                    "scan-zoomin",
                    "scan-cleanup",
                    "scan-cleanuppage",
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
            }
        }
        // The shortest window scrolls down to the commands and then the preview.
        cx.simulate_resize(size(px(480.), px(320.)));
        cx.run_until_parked();
        let visible = |bounds: Bounds<Pixels>| bounds.top() < px(320.) && bounds.bottom() > px(0.);
        let mut seen_cleanup = false;
        let mut seen_preview = false;
        for _ in 0..8 {
            seen_cleanup |= visible(cx.debug_bounds("scan-cleanup").unwrap());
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
        assert!(seen_cleanup && seen_preview);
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
        let raw = image::RgbaImage::from_pixel(1600, 1000, image::Rgba([255, 255, 255, 255]));
        let out_img = image::RgbaImage::from_pixel(800, 1000, image::Rgba([255, 255, 255, 255]));
        let rendered = Rendered::from_parts(
            Key {
                page: 1,
                settings: String::new(),
                records: 0,
                generation: 0,
            },
            &raw,
            &json!({"rotationDegrees": 0}),
            vec![job::PreviewOutput {
                metadata,
                image: out_img,
            }],
            true,
        );
        let shown = &rendered.outputs[0];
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
                    key: Key {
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
                        },
                        Shown {
                            half: Half::Right,
                            image: image_of(image::RgbaImage::new(4, 4), 0),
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
                        },
                    ],
                    detected: true,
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
    fn clean_up_page_label_matches_selected_pages_after_toggling_page_twice(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-cleanup-label", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let toggle = Modifiers {
                    control: true,
                    ..Modifiers::default()
                };
                // Start on page 1, Ctrl-click page 2 twice: page 2 becomes current, but only page 1
                // remains in the selection that Act::CleanUpPage executes.
                viewer.scan_select_page(2, toggle, cx);
                viewer.scan_select_page(2, toggle, cx);
                assert_eq!(viewer.scan.page, 2);
                assert_eq!(viewer.scan_selected_pages(), vec![1]);

                let rows = viewer.scan_rows(cx);
                let clean_page_row = rows
                    .iter()
                    .find(|row| row.act == Act::CleanUpPage)
                    .expect("CleanUpPage row");
                assert_eq!(clean_page_row.label, "Clean up page 1");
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
                viewer.scan.selected = BTreeSet::from([2]);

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
    fn scan_rail_orders_current_page_first_then_visible_reading_order_before_overscan(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("scan-rail-order", cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let page = crate::layout::PageBox {
                    view_box: [0.0, 0.0, 612.0, 792.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 30];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.scan.page = 1;
                let bounds = Bounds::new(point(px(0.), px(100.)), size(px(190.), px(900.)));
                viewer.prepare_scan_rail(bounds, 2.0, cx);
                let visible: Vec<u32> = viewer
                    .scan
                    .rail
                    .wanted_visible
                    .iter()
                    .map(|k| k.page)
                    .collect();
                assert!(visible.len() >= 3, "expected >=3 visible scan rows");
                assert_eq!(
                    visible,
                    (1..=visible.len() as u32).collect::<Vec<_>>(),
                    "scan rail must request current page first then visible rows in reading order"
                );
                assert!(
                    viewer
                        .scan
                        .rail
                        .wanted_overscan
                        .iter()
                        .all(|k| !visible.contains(&k.page)),
                    "scan rail overscan must stay behind visible demand"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
