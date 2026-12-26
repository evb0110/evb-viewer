//! The thumbnail rail (M15, B4): virtualized page thumbnails with a separate
//! tier-scheduled render lane (1/2/4 concurrent renders, 700/420 px normal and
//! 320/120 px low-tier overscan, 32 px raster width buckets), non-blanking
//! adopted stand-ins across Save/page-op reopens and edits (SB-T7), auto-follow
//! with 700 ms manual cooldown / 160 ms programmatic guard / comfort inset /
//! centring (SB-T6), rail scrollbar and 40 px / 6 px per 16 ms drag auto-scroll
//! (SB-T8, ED-30), Select All / Invert / selection bar / checkboxes / visible
//! page labels (SB-T9, SB-T10), and external file drop insertion at the target
//! slot (ED-31).
use super::{
    Placed, Source, StretchedImages, Viewer, controls::Choice, pages::Selection,
    stretched::StretchedPictures,
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    application::update,
    shell::{commands::Action, settings::Settings, theme::Theme},
    tiles::{self, TileKey},
    ui::{self, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, Bounds, BoxShadow, ClickEvent, Context, Corners, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollEvent, SharedString,
    Task, Window, canvas, div, fill, hsla, point, prelude::*, px, rgb, rgba, size, svg,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Rail content padding at top and bottom of the page grid.
const RAIL_PADDING: f32 = 8.0;
/// Left inset inside the rail bounds before column 0 (keeps room for a leading vertical drop bar).
const GRID_INSET_LEFT: f32 = 5.0;
/// Width reserved on the right edge for the rail scrollbar when overflowing (SB-T8).
const SCROLLBAR_WIDTH: f32 = 10.0;
/// Right inset inside the rail bounds, keeping cards and trailing drop bars clear of the
/// scrollbar hit zone so scrollbar visibility never shifts column count or card sizes.
const GRID_INSET_RIGHT: f32 = SCROLLBAR_WIDTH + 5.0;
/// Horizontal gap between side-by-side page cards (also holds the vertical drop bar).
const CELL_GAP_X: f32 = 8.0;
/// Vertical gap between grid rows (also holds the horizontal drop bar in 1-column mode).
const ROW_GAP: f32 = 8.0;
/// Horizontal padding inside each page card around its picture frame.
const CELL_PAD_X: f32 = 6.0;
/// Top padding inside each page card above its picture frame.
const CELL_PAD_TOP: f32 = 6.0;
/// Bottom padding inside each page card below the page number.
const CELL_PAD_BOTTOM: f32 = 5.0;
/// Vertical gap between the picture frame and the page number below it.
const CELL_LABEL_GAP: f32 = 4.0;
/// Height reserved for the centered page number line below each picture (at 1x UI scale).
const CELL_LABEL_HEIGHT: f32 = 18.0;
/// Minimum picture width to place pages side by side in multiple columns (at 1x UI scale).
const MIN_GRID_THUMB_WIDTH: f64 = 96.0;
/// Minimum picture height to place pages side by side in multiple columns (at 1x UI scale).
const MIN_GRID_THUMB_HEIGHT: f64 = 72.0;
/// Minimum card height (at 1x UI scale).
const CELL_MIN_HEIGHT: f32 = 84.0;
/// Width/height of the tick-box click target overlaid on the picture corner.
const CHECKBOX_TARGET_SIZE: f32 = 24.0;
/// Width/height of the visible tick-box square.
const CHECKBOX_BOX_SIZE: f32 = 16.0;
/// Thickness of the drop bar showing where dragged pages land.
const DROP_BAR_THICKNESS: f32 = 3.0;
const MIN_THUMB: f64 = 24.0;
/// The page list keeps room for its smallest row, at 1x interface scale, however tall the
/// footer below it wants to be.
const RAIL_MIN_HEIGHT: f32 = CELL_MIN_HEIGHT + 2.0 * RAIL_PADDING;
/// Default A4 portrait aspect ratio cap (`DEFAULT_DOCUMENT_THUMBNAIL_ASPECT_RATIO`).
const DEFAULT_ASPECT_RATIO: f64 = 297.0 / 210.0;
/// Widest spread aspect ratio floor (`MIN_DOCUMENT_THUMBNAIL_ASPECT_RATIO`).
const MIN_ASPECT_RATIO: f64 = 0.5;
/// How far a press moves before it is a drag, logical pixels.
const DRAG_START: f32 = 6.0;
const DRAG_SOURCE_OPACITY: f32 = 0.35;
/// Raster width quantization bucket (`DEFAULT_THUMBNAIL_RASTER_WIDTH_BUCKET`, SB-T4).
pub(super) const RASTER_WIDTH_BUCKET: u32 = 32;
/// Maximum single-tile thumbnail raster width (covers wide sidebars up to `PANEL_WIDTH_MAX` at 2x DPR).
pub(super) const MAX_THUMBNAIL_RASTER_PX: u32 = 2048;
/// Maximum single-tile thumbnail raster height for tall aspect ratios.
pub(super) const MAX_THUMBNAIL_RASTER_HEIGHT_PX: u32 = 3072;
/// Auto-follow timing constants (`documentThumbnailViewport.ts`, SB-T6).
pub(super) const AUTO_FOLLOW_COOLDOWN: Duration = Duration::from_millis(700);
pub(super) const PROGRAMMATIC_SCROLL_GUARD: Duration = Duration::from_millis(160);
const COMFORT_PADDING_MIN_PX: f64 = 16.0;
const COMFORT_PADDING_MAX_PX: f64 = 48.0;
/// Edge auto-scroll constants during thumbnail reorder drag (`usePageDragDrop.ts:82-85`, ED-30).
pub(super) const AUTO_SCROLL_ZONE_PX: f32 = 40.0;
pub(super) const AUTO_SCROLL_STEP_PX: f32 = 6.0;
const AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(16);
/// Poll interval while waiting for A1 wheel motion to quiet so auto-follow wakes after a fast fling.
const AUTO_FOLLOW_SETTLE_POLL: Duration = Duration::from_millis(50);
/// Maximum hold window when opening a thumbnail rail so a fast-finishing screen
/// of thumbnails reveals together in one calm step instead of popping in one by one.
pub(super) const THUMBNAIL_BATCH_REVEAL_WINDOW: Duration = Duration::from_millis(120);

/// Calm reveal coordinator for the PDF Pages sidebar:
/// - If every visible thumbnail is ready (including within the 120 ms open window),
///   reveals all of them together in one step.
/// - Otherwise waits up to 120 ms on initial open, then reveals strictly the
///   longest contiguous top-to-bottom ready prefix so thumbnails never pop in
///   middle-outward or random order.
/// - Never hides a thumbnail that has already been revealed in this rail session.
#[derive(Default)]
pub(super) struct ThumbnailReveal {
    batch_started: Option<Instant>,
    revealed_pages: HashSet<usize>,
    last_revealed_visible: Vec<usize>,
    visible_reveal_steps: usize,
    pub(super) deadline_task: Option<Task<()>>,
}

impl ThumbnailReveal {
    pub(super) fn reset(&mut self) {
        self.batch_started = None;
        self.revealed_pages.clear();
        self.last_revealed_visible.clear();
        self.visible_reveal_steps = 0;
        self.deadline_task = None;
    }

    #[cfg(test)]
    pub(super) fn visible_reveal_steps(&self) -> usize {
        self.visible_reveal_steps
    }

    /// Resolves which visible pages (given in top-to-bottom reading order as
    /// `(page, ready)`) should paint on this frame, plus an optional remaining
    /// hold delay to schedule a wake-up notification when the batch window ends.
    pub(super) fn resolve(
        &mut self,
        visible_ready: &[(usize, bool)],
        now: Instant,
    ) -> (HashSet<usize>, Option<Duration>) {
        let mut show = HashSet::new();
        if visible_ready.is_empty() {
            return (show, None);
        }

        let all_ready = visible_ready.iter().all(|&(_, ready)| ready);
        let any_previously_revealed = visible_ready
            .iter()
            .any(|&(page, _)| self.revealed_pages.contains(&page));

        // Always keep any visible thumbnail already shown on a previous frame.
        for &(page, ready) in visible_ready {
            if ready && self.revealed_pages.contains(&page) {
                show.insert(page);
            }
        }

        let wait = if all_ready {
            for &(page, _) in visible_ready {
                show.insert(page);
                self.revealed_pages.insert(page);
            }
            self.batch_started = None;
            None
        } else if !any_previously_revealed {
            let started = *self.batch_started.get_or_insert(now);
            let elapsed = now.saturating_duration_since(started);
            if elapsed < THUMBNAIL_BATCH_REVEAL_WINDOW {
                Some(THUMBNAIL_BATCH_REVEAL_WINDOW - elapsed)
            } else {
                for &(page, ready) in visible_ready {
                    if ready {
                        show.insert(page);
                        self.revealed_pages.insert(page);
                    } else {
                        break;
                    }
                }
                None
            }
        } else {
            // Advance strictly top-to-bottom for newly entering unrevealed rows.
            for &(page, ready) in visible_ready {
                if ready {
                    show.insert(page);
                    self.revealed_pages.insert(page);
                } else {
                    break;
                }
            }
            None
        };

        let shown_vec: Vec<usize> = visible_ready
            .iter()
            .filter_map(|&(page, _)| show.contains(&page).then_some(page))
            .collect();
        if !shown_vec.is_empty()
            && shown_vec
                .iter()
                .any(|p| !self.last_revealed_visible.contains(p))
        {
            self.visible_reveal_steps += 1;
        }
        if !shown_vec.is_empty() || self.last_revealed_visible.is_empty() {
            self.last_revealed_visible = shown_vec;
        }

        (show, wait)
    }
}

/// Stable's muted thumbnail loading placeholder (`DocumentThumbnailList.vue`:
/// `.document-thumbnail-list__placeholder { background: var(--app-bg-accented); }`).
pub(super) fn thumbnail_placeholder_color(dark: bool) -> Hsla {
    rgba(crate::ui::contrast::palette(dark).bg_accented).into()
}

/// Quantizes CSS width × device pixel ratio up to a 32 px bucket (`resolveThumbnailRasterWidth`).
pub(super) fn raster_width_bucket(css_width: f64, scale_factor: f64) -> u32 {
    let raw = (css_width * scale_factor).max(1.0);
    let bucket = f64::from(RASTER_WIDTH_BUCKET);
    ((raw / bucket).ceil() as u32).max(1) * RASTER_WIDTH_BUCKET
}

/// Shared stepped thumbnail raster width selection for resizable thumbnail rails:
/// asks in 1.4× steps ahead of a widening sash and holds an adequate raster across small moves.
pub(super) fn next_rail_raster_width(
    held: Option<u32>,
    live_bucket_w: u32,
    max_w: u32,
    resizing: bool,
    widening: bool,
) -> u32 {
    match held {
        Some(held) if resizing && (held < live_bucket_w || held == live_bucket_w && widening) => {
            (live_bucket_w * 7 / 5 / RASTER_WIDTH_BUCKET * RASTER_WIDTH_BUCKET)
                .clamp(live_bucket_w, max_w)
        }
        Some(held) if resizing || tiles::thumbnail_fits(held, live_bucket_w) => held,
        _ => live_bucket_w,
    }
}

/// Comfort padding inside the thumbnail viewport (`getDocumentThumbnailComfortPadding`, SB-T6).
pub(super) fn comfort_padding(viewport_height: f64) -> f64 {
    (viewport_height * 0.12)
        .round()
        .clamp(COMFORT_PADDING_MIN_PX, COMFORT_PADDING_MAX_PX)
}

/// Adjusts an anchored row's viewport-relative top offset when a thumbnail rail resizes,
/// scaling a partially clipped top row and clamping a previously fully visible row.
pub(super) fn adjust_resize_anchor_top(
    top: f64,
    old_row_height: f64,
    new_row_height: f64,
    viewport_height: f64,
) -> f64 {
    if top < 0.0 {
        top * new_row_height / old_row_height.max(1.0)
    } else if top + old_row_height <= viewport_height {
        top.min((viewport_height - new_row_height).max(0.0))
    } else {
        top
    }
}

/// Shared current-page reveal policy (`resolveDocumentThumbnailRevealScrollTop`, SB-T6).
/// Returns `None` when the page already lies within the comfort viewport; centres
/// distant pages and shifts nearby pages just enough to restore the comfort inset.
pub(super) fn resolve_reveal_scroll_top(
    scroll_top: f64,
    viewport_height: f64,
    content_height: f64,
    page_top: f64,
    page_height: f64,
) -> Option<f64> {
    if viewport_height <= 0.0 {
        return None;
    }
    let padding = comfort_padding(viewport_height);
    let viewport_bottom = scroll_top + viewport_height;
    let max_scroll = (content_height - viewport_height).max(0.0);
    let page_bottom = page_top + page_height.max(1.0);
    if page_top >= scroll_top + padding && page_bottom <= viewport_bottom - padding {
        return None;
    }
    let target = if page_bottom <= scroll_top || page_top >= viewport_bottom {
        page_top - ((viewport_height - page_height) / 2.0).max(0.0)
    } else if page_top < scroll_top + padding {
        page_top - padding
    } else {
        page_bottom + padding - viewport_height
    };
    Some(target.clamp(0.0, max_scroll))
}

pub(super) fn drag_content_y(pointer_y: f32, top: f32, scroll: f32, limit: f32) -> f32 {
    pointer_y - top + scroll.clamp(0.0, limit)
}

/// Edge auto-scroll delta per 16 ms tick during thumbnail reorder drag (ED-30, SB-T8).
pub(super) fn drag_edge_delta(pointer_y: f32, rail_top: f32, rail_height: f32) -> f32 {
    if rail_height <= 0.0 {
        return 0.0;
    }
    if pointer_y < rail_top + AUTO_SCROLL_ZONE_PX {
        -AUTO_SCROLL_STEP_PX
    } else if pointer_y > rail_top + rail_height - AUTO_SCROLL_ZONE_PX {
        AUTO_SCROLL_STEP_PX
    } else {
        0.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct RailBar {
    viewport: f64,
    pub(super) range: f64,
    pub(super) top: f64,
    pub(super) length: f64,
}

impl RailBar {
    pub(super) fn new(viewport: f64, content: f64, scroll: f64) -> Option<Self> {
        if content <= viewport || viewport <= MIN_THUMB {
            return None;
        }
        let range = content - viewport;
        let length = (viewport * viewport / content).max(MIN_THUMB);
        let top = (viewport - length) * (scroll / range).clamp(0.0, 1.0);
        Some(Self {
            viewport,
            range,
            top,
            length,
        })
    }

    pub(super) fn scroll_at(&self, y: f64, grab: f64) -> f64 {
        ((y - grab) / (self.viewport - self.length).max(1.0)).clamp(0.0, 1.0) * self.range
    }

    pub(super) fn page_delta(&self, y: f64) -> f64 {
        if y < self.top {
            -self.viewport
        } else if y >= self.top + self.length {
            self.viewport
        } else {
            0.0
        }
    }
}

/// Responsive multi-column page-grid geometry computed purely from rail width,
/// sampled document aspect ratio, and UI scale (independent of rail height or
/// scrollbar presence so footers and overflow never shift columns or card sizes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GridLayout {
    pub(super) columns: usize,
    pub(super) origin_x: f64,
    pub(super) cell_w: f64,
    pub(super) cell_h: f64,
    pub(super) gap_x: f64,
    pub(super) gap_y: f64,
    pub(super) pad_x: f64,
    pub(super) pad_top: f64,
    pub(super) pad_bottom: f64,
    pub(super) label_gap: f64,
    pub(super) label_h: f64,
    pub(super) slot_thumb_w: f64,
    pub(super) slot_thumb_h: f64,
}

impl Default for GridLayout {
    fn default() -> Self {
        Self {
            columns: 1,
            origin_x: f64::from(GRID_INSET_LEFT),
            cell_w: 0.0,
            cell_h: 0.0,
            gap_x: f64::from(CELL_GAP_X),
            gap_y: f64::from(ROW_GAP),
            pad_x: f64::from(CELL_PAD_X),
            pad_top: f64::from(CELL_PAD_TOP),
            pad_bottom: f64::from(CELL_PAD_BOTTOM),
            label_gap: f64::from(CELL_LABEL_GAP),
            label_h: f64::from(CELL_LABEL_HEIGHT),
            slot_thumb_w: 0.0,
            slot_thumb_h: 0.0,
        }
    }
}

impl GridLayout {
    /// Picks the widest column count whose page pictures stay at least
    /// `96 × 72` logical px (scaled by `ui_scale`), falling back to 1 column on
    /// narrow panels or wide open-book spreads.
    pub(super) fn compute(rail_width: f64, aspect_ratio: f64, ui_scale: f32) -> Self {
        let s = f64::from(ui_scale.max(0.5));
        let avail_w = (rail_width - f64::from(GRID_INSET_LEFT + GRID_INSET_RIGHT)).max(1.0);
        let gap_x = (f64::from(CELL_GAP_X) * s).round();
        let gap_y = (f64::from(ROW_GAP) * s).round();
        let pad_x = (f64::from(CELL_PAD_X) * s).round();
        let pad_top = (f64::from(CELL_PAD_TOP) * s).round();
        let pad_bottom = (f64::from(CELL_PAD_BOTTOM) * s).round();
        let label_gap = (f64::from(CELL_LABEL_GAP) * s).round();
        let label_h = (f64::from(CELL_LABEL_HEIGHT) * s).ceil();
        let aspect = aspect_ratio.clamp(MIN_ASPECT_RATIO, DEFAULT_ASPECT_RATIO);
        let min_thumb_w = MIN_GRID_THUMB_WIDTH * s;
        let min_thumb_h = MIN_GRID_THUMB_HEIGHT * s;
        let min_required_thumb_w = min_thumb_w.max(min_thumb_h / aspect);
        let min_cell_w = min_required_thumb_w + 2.0 * pad_x;

        let mut columns = (((avail_w + gap_x) / (min_cell_w + gap_x)).floor() as usize).max(1);
        while columns > 1 {
            let cw = ((avail_w - (columns - 1) as f64 * gap_x) / columns as f64).floor();
            let tw = cw - 2.0 * pad_x;
            let th = tw * aspect;
            if tw >= min_thumb_w && th >= min_thumb_h {
                break;
            }
            columns -= 1;
        }

        let cell_w = ((avail_w - (columns - 1) as f64 * gap_x) / columns as f64)
            .floor()
            .max(1.0);
        let slot_thumb_w = (cell_w - 2.0 * pad_x).max(1.0).min(cell_w);
        let slot_thumb_h = (slot_thumb_w * aspect).max(1.0);
        let cell_h = (pad_top + slot_thumb_h + label_gap + label_h + pad_bottom)
            .ceil()
            .max(f64::from(CELL_MIN_HEIGHT) * s);
        let grid_w = columns as f64 * cell_w + (columns - 1) as f64 * gap_x;
        let origin_x = f64::from(GRID_INSET_LEFT) + ((avail_w - grid_w) / 2.0).floor().max(0.0);

        Self {
            columns,
            origin_x,
            cell_w,
            cell_h,
            gap_x,
            gap_y,
            pad_x,
            pad_top,
            pad_bottom,
            label_gap,
            label_h,
            slot_thumb_w,
            slot_thumb_h,
        }
    }
}

/// Target slot of a page drag in the Pages grid, plus which side of a wrapped
/// row boundary holds the drop bar so the bar tracks the cursor's row cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DropTarget {
    pub(super) slot: u32,
    pub(super) trailing: bool,
}

/// Resolves arrow navigation in a `cols`-column page grid (`1..=count`).
pub(super) fn grid_arrow_target(page: usize, key: &str, cols: usize, count: usize) -> usize {
    let cols = cols.max(1);
    let count = count.max(1);
    let page = page.clamp(1, count);
    let row = (page - 1) / cols;
    let last_row = (count - 1) / cols;
    match key {
        "right" => (page + 1).min(count),
        "left" => page.saturating_sub(1).max(1),
        "down" => {
            if row >= last_row {
                page
            } else {
                (page + cols).min(count)
            }
        }
        "up" => {
            if row == 0 {
                page
            } else {
                page - cols
            }
        }
        _ => page,
    }
}

/// Whether a page card's tick box is visible without hovering the card directly:
/// always shown on selected pages, on every page once at least one page is ticked,
/// on the current page when the Pages list has keyboard focus, or on hover.
pub(super) fn tick_box_shown(
    is_current: bool,
    is_selected: bool,
    any_selected: bool,
    rail_focused: bool,
    is_hovered: bool,
) -> bool {
    is_selected || any_selected || (is_current && rail_focused) || is_hovered
}

/// Cached page-to-section lookup matching Stable's `createDocumentSectionLookup`.
/// As in the outline tree, the last bookmark in document order wins ties at a page,
/// and pages before the first bookmark destination have no section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SectionIndex {
    entries: Vec<(usize, String)>,
}

impl SectionIndex {
    pub(super) fn from_outline(items: &[serde_json::Value]) -> Self {
        use std::collections::BTreeMap;

        fn walk(items: &[serde_json::Value], titles: &mut BTreeMap<usize, String>) {
            for item in items {
                if let Some(page_index) = item["pageIndex"].as_u64() {
                    let page = page_index as usize + 1;
                    if let Some(raw) = item["title"].as_str() {
                        let title = raw.trim();
                        if !title.is_empty() {
                            titles.insert(page, title.to_owned());
                        }
                    }
                }
                if let Some(children) = item["items"].as_array() {
                    walk(children, titles);
                }
            }
        }

        let mut titles = BTreeMap::new();
        walk(items, &mut titles);
        Self {
            entries: titles.into_iter().collect(),
        }
    }

    pub(super) fn title_for_page(&self, page: usize) -> Option<&str> {
        let pos = self.entries.partition_point(|(start, _)| *start <= page);
        pos.checked_sub(1)
            .and_then(|idx| self.entries.get(idx))
            .map(|(_, title)| title.as_str())
    }
}

#[derive(Clone)]
struct Item {
    page: usize,
    /// Full page-card bounds in window logical pixels.
    row_bounds: Bounds<Pixels>,
    /// Thumbnail image bounds inside the card's picture frame, window logical pixels.
    bounds: Bounds<Pixels>,
    /// Common picture-frame width shared across every card in the grid.
    slot_width: Pixels,
    /// Common picture-frame height shared across every card in the grid.
    slot_height: Pixels,
    /// Whether the item intersects the visible rail viewport (vs virtual overscan).
    visible: bool,
    key: Option<TileKey>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RailLayoutKey {
    document_id: u64,
    pages_generation: u64,
    rotation: u16,
    columns: usize,
    cell_w_quarter_px: u32,
    preview_quarter_px: u32,
    ui_scale_percent: u32,
}

#[derive(Default)]
pub(super) struct Rail {
    /// Scroll offset of the rail, logical pixels.
    scroll: f32,
    /// The page the rail last followed into view.
    followed: usize,
    /// Height the selection footer took from the rail when it appeared; zero without it.
    bar_height: f32,
    /// Whether the last layout had the selection footer below the rail.
    bar_shown: bool,
    /// The page just ticked, kept in view if the appearing footer would cover it.
    ticked: Option<usize>,
    /// How far past its end the list may stay scrolled, so that a leaving footer moves no row.
    held: f32,
    /// Manual rail interaction cooldown deadline (700 ms, SB-T6).
    manual_cooldown_until: Option<Instant>,
    /// Programmatic auto-follow scroll guard deadline (160 ms, SB-T6).
    programmatic_guard_until: Option<Instant>,
    origin: Point<Pixels>,
    items: Vec<Item>,
    /// Visible thumbnails ordered by current page first, then reading order (SB-T4).
    wanted_visible: Vec<TileKey>,
    /// Render-overscan thumbnails ordered by distance from rail viewport, then page (SB-T5).
    wanted_overscan: Vec<TileKey>,
    painted: Vec<TileKey>,
    /// The pages page operations act on (M18).
    pub(super) selection: Selection,
    /// Uniform grid geometry (R07.5): one sampled aspect ratio sets the card size
    /// and column count for every page in O(1).
    layout_key: Option<RailLayoutKey>,
    page_count: usize,
    layout: GridLayout,
    content_height: f64,
    /// A press on a thumbnail: its page and where it started, window logical.
    press: Option<(usize, Point<Pixels>)>,
    /// The card under the pointer.
    hovered: Option<usize>,
    /// A drag in progress: the zero-based slot and visual side where it would land.
    dropping: Option<DropTarget>,
    /// Last pointer position during reorder drag, for 2D slot updates, wheel, and edge auto-scroll.
    drag_pointer: Option<Point<Pixels>>,
    /// 16 ms timer driving edge auto-scroll during reorder drag (ED-30).
    auto_scroll_task: Option<Task<()>>,
    /// One-shot timer waking the rail once A1 wheel motion quiets after a fast viewport fling.
    follow_settle_task: Option<Task<()>>,
    /// Active drag on the rail scrollbar thumb (grab offset inside thumb, SB-T8).
    thumb_drag: Option<f64>,
    /// The press that ended a drag also ends in a click: that click does nothing.
    dragged: bool,
    /// Where the rail shows, window logical: the lanes clip a thumbnail to it.
    shown: Option<Bounds<Pixels>>,
    /// The raster width asked for now, for every card.
    raster_w: Option<u32>,
    /// Pictures shown larger than they were drawn, by page, until a sharp one has faded in.
    pub(super) stretched: StretchedPictures<TileKey>,
    /// Visible cards that painted without any thumbnail or stand-in bitmap on the last frame.
    blank_rows: usize,
    /// Calm reveal coordinator preventing piecemeal/random pop-in on sidebar open.
    reveal: ThumbnailReveal,
    /// Cached `(document_id, edits_generation)` and section index for thumbnail cards.
    section_cache: Option<((u64, u64), SectionIndex)>,
}

impl Rail {
    /// Visible thumbnail tiles wanted now (rank 0, distance-ordered).
    pub(super) fn wanted(&self) -> &[TileKey] {
        &self.wanted_visible
    }

    /// Render-overscan thumbnail tiles wanted behind the visible set (rank 1).
    pub(super) fn wanted_overscan(&self) -> &[TileKey] {
        &self.wanted_overscan
    }

    /// Keys the rail painted this frame, for the frame's residency pass.
    pub(super) fn take_painted(&mut self) -> Vec<TileKey> {
        std::mem::take(&mut self.painted)
    }

    /// The rail's own window logical bounds, for the lanes.
    pub(super) fn logged_bounds(&self) -> Option<[f32; 4]> {
        let b = self.shown?;
        Some([b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from))
    }

    /// Page and window logical bounds of each visible thumbnail, for the lanes.
    pub(super) fn logged(&self) -> Vec<(usize, [f32; 4])> {
        self.items
            .iter()
            .filter(|item| item.visible)
            .map(|item| {
                let b = item.bounds;
                let rect = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                (item.page, rect)
            })
            .collect()
    }

    pub(super) fn scroll_top(&self) -> f32 {
        self.scroll
    }

    pub(super) fn dropping_slot(&self) -> Option<u32> {
        self.dropping.map(|target| target.slot)
    }

    pub(super) fn blank_rows(&self) -> usize {
        self.blank_rows
    }

    /// The rail is not shown: it wants no thumbnails.
    pub(super) fn hide(&mut self) {
        self.items.clear();
        self.shown = None;
        self.bar_shown = false;
        self.bar_height = 0.0;
        self.ticked = None;
        self.held = 0.0;
        self.wanted_visible.clear();
        self.wanted_overscan.clear();
        self.finish_reorder();
        self.follow_settle_task = None;
        self.thumb_drag = None;
        self.reveal.reset();
        self.stretched.clear();
    }

    fn finish_reorder(&mut self) -> Option<(usize, u32)> {
        self.drag_pointer = None;
        self.auto_scroll_task = None;
        let (page, _) = self.press.take()?;
        let target = self.dropping.take()?;
        self.dragged = true;
        Some((page, target.slot))
    }

    pub(super) fn clear(&mut self) {
        // The next painted frame releases these.
        let mut stretched = std::mem::take(&mut self.stretched);
        stretched.clear();
        *self = Self {
            stretched,
            ..Self::default()
        };
    }

    fn note_manual_interaction(&mut self, now: Instant) {
        self.programmatic_guard_until = None;
        self.manual_cooldown_until = Some(now + AUTO_FOLLOW_COOLDOWN);
    }

    pub(super) fn columns(&self) -> usize {
        self.layout.columns.max(1)
    }

    fn row_count(&self) -> usize {
        self.page_count.div_ceil(self.columns())
    }

    fn row_of(&self, index: usize) -> usize {
        index / self.columns()
    }

    fn col_of(&self, index: usize) -> usize {
        index % self.columns()
    }

    /// Follows the selection footer in and out of the space below a rail now `height` tall.
    fn settle_footer(&mut self, height: f32, previous: Option<f32>) {
        let bar = !self.selection.pages.is_empty();
        let ticked = self.ticked.take();
        if bar == self.bar_shown {
            if previous.is_some_and(|previous| previous != height) {
                self.held = 0.0;
            }
            return;
        }
        self.bar_shown = bar;
        if !bar {
            self.bar_height = 0.0;
            self.held = self.scroll;
            return;
        }
        self.held = 0.0;
        self.bar_height = previous.map_or(0.0, |previous| (previous - height).max(0.0));
        let Some(index) = ticked
            .and_then(|page| page.checked_sub(1))
            .filter(|index| *index < self.page_count)
        else {
            return;
        };
        let top = self.page_top(index) - f64::from(self.scroll);
        // A page that was out of sight before stays where it is.
        if top >= f64::from(height + self.bar_height) {
            return;
        }
        let covered = top + self.layout.cell_h - f64::from(height);
        self.scroll += covered.min(top).max(0.0) as f32;
    }

    fn stride(&self) -> f64 {
        self.layout.cell_h + self.layout.gap_y
    }

    fn row_top(&self, row: usize) -> f64 {
        f64::from(RAIL_PADDING) + (row as f64) * self.stride()
    }

    fn page_top(&self, index: usize) -> f64 {
        self.row_top(self.row_of(index))
    }

    fn cell_left(&self, col: usize) -> f64 {
        self.layout.origin_x + (col as f64) * (self.layout.cell_w + self.layout.gap_x)
    }

    fn page_left(&self, index: usize) -> f64 {
        self.cell_left(self.col_of(index))
    }

    fn page_step(&self) -> usize {
        let cols = self.columns();
        let rows = self
            .shown
            .filter(|_| self.stride() > 0.0)
            .map(|shown| (f64::from(f32::from(shown.size.height)) / self.stride()).floor() as usize)
            .unwrap_or(5)
            .max(1);
        rows * cols
    }

    fn bar(&self) -> Option<RailBar> {
        let shown = self.shown?;
        RailBar::new(
            f64::from(f32::from(shown.size.height)),
            self.content_height,
            f64::from(self.scroll),
        )
    }

    /// Resolves the drop slot and visual bar side for rail-local coordinates
    /// `(content_x, content_y)` in O(1).
    pub(super) fn drop_target_at(&self, content_x: f64, content_y: f64) -> DropTarget {
        if self.page_count == 0 || self.layout.cell_h <= 0.0 {
            return DropTarget {
                slot: 0,
                trailing: false,
            };
        }
        let cols = self.columns();
        if cols == 1 {
            let rel = content_y - f64::from(RAIL_PADDING) - self.layout.cell_h / 2.0;
            let slot = if rel < 0.0 {
                0
            } else {
                (((rel / self.stride()).floor() as usize) + 1).min(self.page_count) as u32
            };
            return DropTarget {
                slot,
                trailing: slot as usize == self.page_count,
            };
        }
        let pad = f64::from(RAIL_PADDING);
        if content_y < pad {
            return DropTarget {
                slot: 0,
                trailing: false,
            };
        }
        let row_count = self.row_count();
        let row = ((content_y - pad) / self.stride()).floor() as usize;
        if row >= row_count {
            return DropTarget {
                slot: self.page_count as u32,
                trailing: true,
            };
        }
        let row_start = row * cols;
        let row_end = (row_start + cols).min(self.page_count);
        let in_row = row_end - row_start;
        let col_stride = (self.layout.cell_w + self.layout.gap_x).max(1.0);
        let rel_x = content_x - self.layout.origin_x - self.layout.cell_w / 2.0;
        let col_slot = if rel_x < 0.0 {
            0
        } else {
            (((rel_x / col_stride).floor() as usize) + 1).min(in_row)
        };
        let slot = (row_start + col_slot) as u32;
        DropTarget {
            slot,
            trailing: col_slot == in_row,
        }
    }

    /// Window-logical rectangle of the active drop bar, or `None` when not dragging
    /// or outside the visible rail bounds.
    pub(super) fn drop_bar_bounds(&self, bounds: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
        let target = self.dropping?;
        if self.page_count == 0 || self.layout.cell_h <= 0.0 {
            return None;
        }
        let cols = self.columns();
        let thickness = f64::from(DROP_BAR_THICKNESS);
        let scroll = f64::from(self.scroll);
        let rail_h = f64::from(f32::from(bounds.size.height));
        if cols == 1 {
            let slot = (target.slot as usize).min(self.page_count);
            let y_content = if slot == 0 {
                (f64::from(RAIL_PADDING) - thickness - 1.0).max(1.0)
            } else if slot >= self.page_count {
                self.row_top(self.page_count - 1) + self.layout.cell_h + 1.0
            } else {
                self.row_top(slot) - (self.layout.gap_y + thickness) / 2.0
            };
            let y_rel = y_content - scroll;
            if y_rel + thickness < 0.0 || y_rel > rail_h {
                return None;
            }
            return Some(Bounds::new(
                point(
                    bounds.origin.x + px(self.layout.origin_x as f32),
                    bounds.origin.y + px(y_rel as f32),
                ),
                size(px(self.layout.cell_w as f32), px(DROP_BAR_THICKNESS)),
            ));
        }

        let (anchor_index, on_right) = if target.trailing && target.slot > 0 {
            ((target.slot as usize - 1).min(self.page_count - 1), true)
        } else if (target.slot as usize) >= self.page_count {
            (self.page_count - 1, true)
        } else {
            (target.slot as usize, false)
        };
        let row = self.row_of(anchor_index);
        let col = self.col_of(anchor_index);
        let tile_top = self.row_top(row) - scroll;
        let tile_left = self.cell_left(col);
        let y_rel = tile_top + 2.0;
        let bar_h = (self.layout.cell_h - 4.0).max(1.0);
        if y_rel + bar_h < 0.0 || y_rel > rail_h {
            return None;
        }
        let x_rel = if on_right {
            if col + 1 < cols {
                tile_left + self.layout.cell_w + (self.layout.gap_x - thickness) / 2.0
            } else {
                let max_x = (f64::from(f32::from(bounds.size.width))
                    - f64::from(SCROLLBAR_WIDTH)
                    - thickness
                    - 1.0)
                    .max(1.0);
                (tile_left + self.layout.cell_w + 1.0).min(max_x)
            }
        } else if col == 0 {
            (tile_left - thickness - 1.0).max(1.0)
        } else {
            tile_left - (self.layout.gap_x + thickness) / 2.0
        };
        Some(Bounds::new(
            point(
                bounds.origin.x + px(x_rel as f32),
                bounds.origin.y + px(y_rel as f32),
            ),
            size(px(DROP_BAR_THICKNESS), px(bar_h as f32)),
        ))
    }

    /// Half-open page-index range of cards in rows intersecting `[min_y, max_y]` (O(1)).
    fn range_for_band(&self, min_y: f64, max_y: f64) -> std::ops::Range<usize> {
        let row_count = self.row_count();
        if row_count == 0 || self.layout.cell_h <= 0.0 || max_y < f64::from(RAIL_PADDING) {
            return 0..0;
        }
        let stride = self.stride();
        let pad = f64::from(RAIL_PADDING);
        let start_row = if min_y <= pad + self.layout.cell_h {
            0
        } else {
            (((min_y - pad - self.layout.cell_h) / stride)
                .ceil()
                .max(0.0) as usize)
                .min(row_count)
        };
        let end_row = ((((max_y - pad) / stride).floor().max(0.0) as usize) + 1).min(row_count);
        let cols = self.columns();
        let start = (start_row * cols).min(self.page_count);
        let end = (end_row * cols).min(self.page_count);
        start..end.max(start)
    }
}

impl Viewer {
    /// Applies a wheel scroll delta to the PDF thumbnail rail using the shared
    /// reader wheel normalization (`wheel::pixel_delta`: 120 px/notch on Linux,
    /// 100 px/notch on Windows, pixel deltas unchanged).
    fn scroll_rail_wheel(&mut self, delta: gpui::ScrollDelta) {
        let delta = super::wheel::pixel_delta(delta);
        self.rail.scroll -= f32::from(delta.y);
        self.rail.note_manual_interaction(Instant::now());
        self.rested = false;
        // ED-30: wheel scrolling during a reorder drag updates the drop slot immediately.
        if self.rail.dropping.is_some()
            && let (Some(pointer), Some(shown)) = (self.rail.drag_pointer, self.rail.shown)
        {
            let limit = (self.rail.content_height - f64::from(f32::from(shown.size.height)))
                .max(f64::from(self.rail.held)) as f32;
            let content_x = f64::from(f32::from(pointer.x - self.rail.origin.x));
            let content_y = f64::from(drag_content_y(
                pointer.y.into(),
                self.rail.origin.y.into(),
                self.rail.scroll,
                limit,
            ));
            self.rail.dropping = Some(self.rail.drop_target_at(content_x, content_y));
        }
    }
    fn sample_rail_aspect_ratio(&self) -> f64 {
        let pages = self.pages();
        let count = pages.len();
        if count == 0 {
            return DEFAULT_ASPECT_RATIO;
        }
        let mut indices = [
            0,
            1.min(count - 1),
            count / 2,
            count.saturating_sub(2),
            count - 1,
        ];
        indices.sort_unstable();
        let mut ratios: Vec<f64> = Vec::with_capacity(5);
        let mut prev = usize::MAX;
        for idx in indices {
            if idx == prev {
                continue;
            }
            prev = idx;
            let (w, h) = pages[idx].turned_size(self.rotation);
            if w > 0.0 && h > 0.0 {
                ratios.push(h / w);
            }
        }
        if ratios.is_empty() {
            return DEFAULT_ASPECT_RATIO;
        }
        ratios.sort_by(|a, b| a.total_cmp(b));
        ratios[ratios.len() / 2].clamp(MIN_ASPECT_RATIO, DEFAULT_ASPECT_RATIO)
    }

    fn ensure_rail_layout(&mut self, layout: GridLayout, ui_scale: f32) {
        let (doc_id, pages_gen) = self.layout_identity();
        let count = self.pages().len();
        let key = RailLayoutKey {
            document_id: doc_id,
            pages_generation: pages_gen,
            rotation: self.rotation,
            columns: layout.columns,
            cell_w_quarter_px: (layout.cell_w * 4.0).round().max(1.0) as u32,
            preview_quarter_px: (layout.slot_thumb_w * 4.0).round().max(1.0) as u32,
            ui_scale_percent: (ui_scale * 100.0).round().max(1.0) as u32,
        };
        if self.rail.layout_key == Some(key) && self.rail.page_count == count {
            self.rail.layout.origin_x = layout.origin_x;
            return;
        }
        // A width or column-count change keeps the current page in place, or the first visible
        // page in the top visible row when the current page is scrolled out of sight.
        let height = self
            .rail
            .shown
            .map_or(0.0, |shown| f64::from(f32::from(shown.size.height)));
        let old_height = self.rail.layout.cell_h;
        let old_cols = self.rail.columns();
        let scroll_anchor = self
            .rail
            .layout_key
            .filter(|prev| {
                prev.document_id == doc_id
                    && prev.pages_generation == pages_gen
                    && prev.rotation == self.rotation
                    && self.rail.page_count == count
                    && count > 0
                    && old_height > 0.0
            })
            .map(|_| {
                let scroll = f64::from(self.rail.scroll);
                let current = self.page.saturating_sub(1).min(count - 1);
                let top = self.rail.page_top(current) - scroll;
                if top < height && top + old_height > 0.0 {
                    return (current, top);
                }
                let first_row = (((scroll - f64::from(RAIL_PADDING) + old_height * 0.5)
                    / self.rail.stride())
                .max(0.0) as usize)
                    .min(self.rail.row_count().saturating_sub(1));
                let anchor_page = (first_row * old_cols + (old_cols - 1) / 2).min(count - 1);
                (anchor_page, self.rail.row_top(first_row) - scroll)
            });
        self.rail.page_count = count;
        self.rail.layout = layout;
        self.rail.content_height = if count == 0 {
            0.0
        } else {
            self.rail.row_top(self.rail.row_count() - 1) + layout.cell_h + f64::from(RAIL_PADDING)
        };
        if let Some((index, top)) = scroll_anchor {
            let top = adjust_resize_anchor_top(top, old_height, layout.cell_h, height);
            self.rail.scroll = (self.rail.page_top(index) - top) as f32;
        }
        self.rail.layout_key = Some(key);
    }

    pub(super) fn thumbnail_key_for(&self, index: usize, bucket_w: u32) -> Option<TileKey> {
        let page_box = self.pages().get(index)?;
        let (turned_w, turned_h) = page_box.turned_size(self.rotation);
        if turned_w <= 0.0 || turned_h <= 0.0 {
            return None;
        }
        let max_w = MAX_THUMBNAIL_RASTER_PX.max(self.options.tile);
        let max_h = MAX_THUMBNAIL_RASTER_HEIGHT_PX.max(self.options.tile);
        let bucket_w = bucket_w.clamp(RASTER_WIDTH_BUCKET, max_w);
        let mut scale = f64::from(bucket_w) / turned_w;
        let mut pixel_w = bucket_w;
        let mut pixel_h = (turned_h * scale).round().max(1.0) as u32;
        if pixel_h > max_h {
            scale = f64::from(max_h) / turned_h;
            pixel_h = max_h;
            pixel_w = (turned_w * scale).round().max(1.0) as u32;
        }
        let placed = Placed {
            page: index + 1,
            origin: (0, 0),
            raster: (pixel_w, pixel_h),
            scale,
            rotation: (page_box.rotation + self.rotation) % 360,
        };
        let full = [0, 0, i64::from(pixel_w), i64::from(pixel_h)];
        let single_tile = pixel_w.max(pixel_h).max(self.options.tile);
        tiles::grid(pixel_w, pixel_h, full, single_tile)
            .first()
            .and_then(|rect| self.key(&placed, *rect))
    }

    /// Lays out the virtualized multi-column page grid in `bounds` with tier-derived
    /// virtual and render overscan, reading-order demand, and SB-T6 auto-follow.
    /// Returns whether the mounted items changed since the last layout.
    pub(super) fn prepare_rail(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let previous = self
            .rail
            .shown
            .replace(bounds)
            .map(|shown| f32::from(shown.size.height));
        let rail_w = f64::from(f32::from(bounds.size.width));
        let rail_h = f64::from(f32::from(bounds.size.height));
        let ui_scale = cx.global::<Settings>().active.scale();
        let aspect = self.sample_rail_aspect_ratio();
        let layout = GridLayout::compute(rail_w, aspect, ui_scale);
        let prev_layout_key = self.rail.layout_key;
        self.ensure_rail_layout(layout, ui_scale);
        if prev_layout_key != self.rail.layout_key {
            self.rail.held = 0.0;
        }
        self.rail
            .settle_footer(f32::from(bounds.size.height), previous);
        let max_w = MAX_THUMBNAIL_RASTER_PX.max(self.options.tile);
        let live_bucket_w =
            raster_width_bucket(layout.slot_thumb_w, f64::from(scale_factor)).min(max_w);
        let resizing = self.sidebar_dragging(cx);
        let widening = prev_layout_key
            .zip(self.rail.layout_key)
            .is_some_and(|(before, now)| before.preview_quarter_px < now.preview_quarter_px);
        let request_bucket_w =
            next_rail_raster_width(self.rail.raster_w, live_bucket_w, max_w, resizing, widening);
        let resized = self.rail.raster_w.replace(request_bucket_w) != Some(request_bucket_w);
        if resized || !resizing && prev_layout_key != self.rail.layout_key {
            self.rested = false;
        }
        let content = self.rail.content_height;
        let visible = rail_h;
        let now = Instant::now();

        // SB-T6: follow the current page with 700 ms manual cooldown, 160 ms
        // programmatic guard, comfort inset, centring for distant pages, and A1 Motion.
        if self.rail.followed != self.page {
            let cooldown_active = self
                .rail
                .manual_cooldown_until
                .is_some_and(|until| now < until);
            if cooldown_active {
                // Respect manual rail scrolling without yanking back once the cooldown ends.
                self.rail.followed = self.page;
                self.rail.follow_settle_task = None;
            } else if !self.motion().moving {
                let page_idx = self.page.wrapping_sub(1);
                if page_idx < self.rail.page_count
                    && let Some(next_scroll) = resolve_reveal_scroll_top(
                        f64::from(self.rail.scroll),
                        visible,
                        content,
                        self.rail.page_top(page_idx),
                        layout.cell_h,
                    )
                    && (next_scroll as f32 - self.rail.scroll).abs() > 0.5
                {
                    self.rail.scroll = next_scroll as f32;
                    self.rail.programmatic_guard_until = Some(now + PROGRAMMATIC_SCROLL_GUARD);
                    self.rested = false;
                }
                self.rail.followed = self.page;
                self.rail.follow_settle_task = None;
            } else {
                // C10: schedule a settle wake-up so fast viewport flings whose tiles
                // finish before A1's 200 ms quiet window still auto-follow the rail.
                self.schedule_rail_follow_settle(cx);
            }
        } else {
            self.rail.follow_settle_task = None;
        }

        let max_scroll = (content - visible).max(0.0) as f32;
        self.rail.scroll = self.rail.scroll.clamp(0.0, max_scroll.max(self.rail.held));
        self.rail.held = if self.rail.scroll > max_scroll {
            self.rail.scroll
        } else {
            0.0
        };
        let scroll = f64::from(self.rail.scroll);
        let policy = self.ledger.policy();
        let virtual_overscan = f64::from(policy.thumbnail_virtual_overscan_px);
        let render_overscan = f64::from(policy.thumbnail_render_overscan_px);

        let virtual_range = self.rail.range_for_band(
            scroll - virtual_overscan,
            scroll + visible + virtual_overscan,
        );
        let render_range = self
            .rail
            .range_for_band(scroll - render_overscan, scroll + visible + render_overscan);

        let mut items = Vec::with_capacity(virtual_range.len());
        // Visible demand: current page first, then visible pages in reading order.
        let mut visible_demand: Vec<(bool, usize, TileKey)> = Vec::new();
        // Overscan demand: closest offscreen pages to the visible band first, strictly after visible.
        let mut overscan_demand: Vec<(u64, usize, TileKey)> = Vec::new();

        let total_h = layout.cell_h;
        let slot_w = layout.slot_thumb_w;
        let slot_h = layout.slot_thumb_h;
        for index in virtual_range {
            let Some(page_box) = self.pages().get(index) else {
                continue;
            };
            let (pw, ph) = page_box.turned_size(self.rotation);
            if pw <= 0.0 || ph <= 0.0 {
                continue;
            }
            let top = self.rail.page_top(index);
            let left = self.rail.page_left(index);
            let is_visible = top + total_h >= scroll && top <= scroll + visible;
            let in_render_band = render_range.contains(&index);
            let key = if in_render_band {
                self.thumbnail_key_for(index, request_bucket_w)
            } else {
                None
            };
            if let Some(tile_key) = &key {
                if is_visible {
                    visible_demand.push((index + 1 != self.page, index, tile_key.clone()));
                } else if !resizing {
                    let dist_px = if top + total_h < scroll {
                        scroll - (top + total_h)
                    } else {
                        (top - (scroll + visible)).max(0.0)
                    };
                    let dist = (dist_px * 100.0).round() as u64;
                    overscan_demand.push((dist, index, tile_key.clone()));
                }
            }
            let card_y = top - scroll;
            // Fit each page inside the uniform picture frame preserving aspect ratio.
            let contain = (slot_w / pw).min(slot_h / ph);
            let thumb_w = (pw * contain).max(1.0);
            let thumb_h = (ph * contain).max(1.0);
            let thumb_offset_x = layout.pad_x + ((slot_w - thumb_w) / 2.0).max(0.0);
            let thumb_offset_y = layout.pad_top + ((slot_h - thumb_h) / 2.0).max(0.0);
            let row_bounds = Bounds::new(
                point(
                    bounds.origin.x + px(left as f32),
                    bounds.origin.y + px(card_y as f32),
                ),
                size(px(layout.cell_w as f32), px(total_h as f32)),
            );
            let thumb_bounds = Bounds::new(
                point(
                    row_bounds.origin.x + px(thumb_offset_x as f32),
                    row_bounds.origin.y + px(thumb_offset_y as f32),
                ),
                size(px(thumb_w as f32), px(thumb_h as f32)),
            );
            items.push(Item {
                page: index + 1,
                row_bounds,
                bounds: thumb_bounds,
                slot_width: px(slot_w as f32),
                slot_height: px(slot_h as f32),
                visible: is_visible,
                key,
            });
        }

        visible_demand.sort_by_key(|(not_current, idx, _)| (*not_current, *idx));
        overscan_demand.sort_by_key(|(dist, idx, _)| (*dist, *idx));
        let wanted_visible: Vec<TileKey> = visible_demand.into_iter().map(|(_, _, k)| k).collect();
        let wanted_overscan: Vec<TileKey> =
            overscan_demand.into_iter().map(|(_, _, k)| k).collect();

        // Hydrate visible thumbnails from the #2926 preview cache on Frame 1 so a
        // sidebar opened at rest paints the pre-warmed first screen immediately.
        let mut ram_decodes: Vec<(TileKey, Arc<[u8]>)> = Vec::new();
        let mut disk_loads: Vec<(u64, u32, TileKey, Arc<crate::preview_cache::DocCache>)> =
            Vec::new();
        if let Some(document) = self.document.as_ref()
            && self.rotation == 0
        {
            for item in &items {
                if !item.visible {
                    continue;
                }
                let Some(key) = item.key.as_ref() else {
                    continue;
                };
                if document.tiles.thumbnail_image(key).is_some() {
                    continue;
                }
                let page_num = item.page as u32;
                if document.changed_pages.contains_key(&page_num) {
                    continue;
                }
                let Some(disk_key) =
                    self.thumbnail_key_for(item.page - 1, crate::preview_cache::PREVIEW_WIDTH_PX)
                else {
                    continue;
                };
                if let Some(jpeg) = document.preview_cached_jpegs.get(&page_num) {
                    ram_decodes.push((disk_key, Arc::clone(jpeg)));
                } else if let Some(cache) = document.preview_cache.as_ref()
                    && document.preview_cached_pages.contains(&page_num)
                {
                    disk_loads.push((document.id, page_num, disk_key, Arc::clone(cache)));
                }
            }
        }
        let mut hydrated = false;
        if !ram_decodes.is_empty()
            && let Some(document) = self.document.as_mut()
        {
            for (disk_key, jpeg) in ram_decodes {
                if let Some((w, h, bgra)) = crate::preview_cache::decode_jpeg_to_bgra(&jpeg)
                    && let Some(buffer) = image::RgbaImage::from_raw(w, h, bgra)
                {
                    let key = TileKey {
                        raster: (w, h),
                        rect: [0, 0, w, h],
                        ..disk_key
                    };
                    let Some(img) = super::page_picture(buffer) else {
                        continue;
                    };
                    if document
                        .tiles
                        .insert_cached_thumbnail(key, img, &mut self.ledger)
                    {
                        hydrated = true;
                    }
                }
            }
        }
        for (doc_id, page_num, disk_key, cache) in disk_loads {
            self.load_cached_disk_preview(doc_id, page_num, disk_key, cache, cx);
        }

        let changed = hydrated
            || self.rail.origin != bounds.origin
            || self.rail.items.len() != items.len()
            || self.rail.wanted_visible != wanted_visible
            || self.rail.wanted_overscan != wanted_overscan
            || self.rail.items.iter().zip(&items).any(|(a, b)| {
                a.page != b.page
                    || a.row_bounds != b.row_bounds
                    || a.bounds != b.bounds
                    || a.visible != b.visible
            });
        self.rail.origin = bounds.origin;
        self.rail.items = items;
        self.rail.wanted_visible = wanted_visible;
        self.rail.wanted_overscan = wanted_overscan;
        changed
    }

    /// The stretched pictures to paint over the sharp ones that replaced them, with opacity.
    fn fade_rail(&mut self, scale_factor: f32, cx: &gpui::App) -> Vec<(f32, StretchedImages)> {
        let Some(document) = &self.document else {
            return Vec::new();
        };
        let rows = self.rail.items.iter().filter_map(|item| {
            let key = item.key.as_ref().filter(|_| item.visible)?;
            let (shown, image) = document.tiles.thumbnail_image(key)?;
            let width = f32::from(item.bounds.size.width) * scale_factor;
            let enlarged = shown.raster != key.raster && width > shown.raster.0 as f32;
            let same = shown.same_picture(key) && !cx.reduce_motion();
            same.then_some((item.page, (item.bounds, shown, image, enlarged)))
        });
        let rows: HashMap<_, _> = rows.collect();
        let now = cx.background_executor().now();
        self.rail.stretched.fade_thumbnails(rows, now)
    }

    fn schedule_rail_follow_settle(&mut self, cx: &mut Context<Self>) {
        if self.rail.follow_settle_task.is_some() {
            return;
        }
        self.rail.follow_settle_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(AUTO_FOLLOW_SETTLE_POLL)
                .await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.rail.follow_settle_task = None;
                cx.notify();
            });
        }));
    }

    fn sync_rail_auto_scroll(&mut self, cx: &mut Context<Self>) {
        let active_step = self
            .rail
            .dropping
            .and(self.rail.drag_pointer)
            .zip(self.rail.shown)
            .map(|(pointer, shown)| {
                drag_edge_delta(
                    f32::from(pointer.y),
                    f32::from(shown.origin.y),
                    f32::from(shown.size.height),
                )
            })
            .unwrap_or(0.0);
        if active_step == 0.0 {
            self.rail.auto_scroll_task = None;
            return;
        }
        if self.rail.auto_scroll_task.is_some() {
            return;
        }
        self.rail.auto_scroll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTO_SCROLL_INTERVAL).await;
                let keep = this
                    .update(cx, |viewer, cx| viewer.tick_rail_auto_scroll(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    fn tick_rail_auto_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(_), Some(pointer), Some(shown)) =
            (self.rail.dropping, self.rail.drag_pointer, self.rail.shown)
        else {
            self.rail.auto_scroll_task = None;
            return false;
        };
        let step = drag_edge_delta(
            f32::from(pointer.y),
            f32::from(shown.origin.y),
            f32::from(shown.size.height),
        );
        if step == 0.0 {
            self.rail.auto_scroll_task = None;
            return false;
        }
        let visible = f64::from(f32::from(shown.size.height));
        let max_scroll = (self.rail.content_height - visible).max(0.0) as f32;
        self.rail.scroll = (self.rail.scroll + step).clamp(0.0, max_scroll);
        self.rail.note_manual_interaction(Instant::now());
        self.rested = false;
        let content_x = f64::from(f32::from(pointer.x - self.rail.origin.x));
        let content_y =
            f64::from(f32::from(pointer.y - self.rail.origin.y)) + f64::from(self.rail.scroll);
        self.rail.dropping = Some(self.rail.drop_target_at(content_x, content_y));
        cx.notify();
        true
    }

    /// External file drop over the thumbnail rail at window logical `position` inserts
    /// combinable files directly at the hovered page slot (ED-31, SB-T9).
    pub(super) fn drop_external_files_at(
        &mut self,
        position: Point<Pixels>,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let content_x = f64::from(f32::from(position.x - self.rail.origin.x));
        let content_y =
            f64::from(f32::from(position.y - self.rail.origin.y)) + f64::from(self.rail.scroll);
        let slot = self.rail.drop_target_at(content_x, content_y).slot;
        let generation = self.shown_generation();
        self.insert_files_at(slot, paths, generation, window, cx)
    }

    fn rail_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shell::commands::{Action, Origin};
        let count = self.pages().len();
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let target = self.document.as_ref().map(|doc| doc.id);
        let primary = if cfg!(target_os = "macos") {
            m.platform && !m.control && !m.alt
        } else {
            m.control && !m.platform && !m.alt
        };
        // C3: Shift+F10 or Menu key opens the page context menu anchored on the current page card.
        if super::context_menu::is_context_menu_key(event) && count > 0 {
            let page = self.page.clamp(1, count);
            let anchor = self
                .rail
                .shown
                .map(|bounds| {
                    if page <= self.rail.page_count {
                        let index = page - 1;
                        let x = (self.rail.page_left(index) + self.rail.layout.cell_w * 0.5) as f32;
                        let y = self.rail.page_top(index) as f32 - self.rail.scroll
                            + self.rail.layout.cell_h as f32 * 0.5;
                        let clamped_x =
                            x.clamp(16.0, (f32::from(bounds.size.width) - 16.0).max(16.0));
                        let clamped_y =
                            y.clamp(24.0, (f32::from(bounds.size.height) - 24.0).max(24.0));
                        gpui::point(
                            bounds.origin.x + px(clamped_x),
                            bounds.origin.y + px(clamped_y),
                        )
                    } else {
                        bounds.center()
                    }
                })
                .unwrap_or_else(|| window.mouse_position());
            self.thumbnail_menu(page, anchor, window, cx);
            cx.stop_propagation();
            return;
        }
        // SB-T9: Ctrl/Cmd+A selects all pages; Escape clears page selection.
        if primary && key.eq_ignore_ascii_case("a") && !m.shift && count > 0 {
            self.rail.selection.select_all(count);
            self.rail.ticked = Some(self.page);
            self.rested = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key == "escape"
            && !m.modified()
            && (self.rail.dropping.is_some() || !self.rail.selection.pages.is_empty())
        {
            if self.rail.finish_reorder().is_none() {
                self.rail.selection.clear();
            }
            self.rested = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        // M18: the page list's own page operations.
        let action = match key {
            "up" if m.alt && !m.control && !m.platform && !m.shift => Some(Action::MovePagesUp),
            "down" if m.alt && !m.control && !m.platform && !m.shift => Some(Action::MovePagesDown),
            "delete" if !m.modified() => Some(Action::DeletePages),
            _ => None,
        };
        if let Some(action) = action {
            self.dispatch(action, Origin::Keyboard, target, window, cx);
            cx.stop_propagation();
            return;
        }
        if count == 0 {
            return;
        }
        let cols = self.rail.columns();
        if m.shift
            && !(m.control || m.platform || m.alt)
            && matches!(key, "up" | "left" | "down" | "right")
        {
            let page = self
                .rail
                .selection
                .extend_with(self.page.clamp(1, count), count, |end| {
                    grid_arrow_target(end, key, cols, count)
                });
            self.rail.ticked = Some(page);
            self.rested = false;
            self.sidebar_jump(page, cx);
            cx.stop_propagation();
            return;
        }
        if m.modified() {
            return;
        }
        if key == "space" {
            let page = self.page.clamp(1, count);
            self.rail.selection.toggle(page);
            self.rail.ticked = Some(page);
            self.rested = false;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let page = self.page.clamp(1, count);
        let page_step = self.rail.page_step();
        let target = match key {
            "up" | "down" | "left" | "right" => grid_arrow_target(page, key, cols, count),
            "pagedown" => (page + page_step).min(count),
            "pageup" => page.saturating_sub(page_step).max(1),
            "home" => 1,
            "end" => count,
            _ => return,
        };
        let target = target.clamp(1, count);
        self.rail.selection.move_cursor(target);
        self.sidebar_jump(target, cx);
        cx.stop_propagation();
    }

    fn thumbnail_menu(
        &mut self,
        page: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_input() || !update::accepting(cx) {
            return;
        }
        let strings = &cx.global::<Settings>().active.strings;
        let mut entries =
            self.page_menu_entries(self.page_targets_at(page), self.focus_state(window, cx), cx);
        entries.extend([
            ui::MenuEntry::Separator,
            ui::MenuItem::new(Choice::SelectAllPages, strings.text("pageOps.selectAll")).into(),
            ui::MenuItem::new(
                Choice::InvertPageSelection,
                strings.text("pageOps.invertSelection"),
            )
            .into(),
        ]);
        self.open_menu(
            strings.text("contextMenu.pageMenu").to_owned(),
            entries,
            ui::MenuAnchor::Point(position),
            tokens::CONTEXT_MENU_PREFERRED_WIDTH,
            window,
            cx,
        );
    }

    fn selection_bar_element(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selected_count = self.rail.selection.pages.len();
        if selected_count == 0 {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let theme = Theme::new(dark);
        let strings = &active.strings;
        let scale = active.scale();
        let is_djvu = self
            .document
            .as_ref()
            .is_some_and(|doc| matches!(doc.source, Source::Djvu(_)));
        let busy = self.visual_busy_shown(cx);
        let ops_disabled = is_djvu || busy;
        let target = self.document.as_ref().map(|doc| doc.id);

        let selected_label = strings.count("pageOps.pagesSelected", selected_count);
        let deselect_label = strings.text("pageOps.deselect").to_owned();
        let rotate_ccw_label = strings.text("pageOps.rotateCcw").to_owned();
        let rotate_cw_label = strings.text("pageOps.rotateCw").to_owned();
        let extract_label = strings.text("pageOps.extractPages").to_owned();
        let export_label = strings.text("pageOps.exportPages").to_owned();
        let delete_label = strings.text("pageOps.deletePages").to_owned();

        let action_btn =
            |id: &'static str, label: String, icon: &'static str, danger: bool, action: Action| {
                let fg = if ops_disabled {
                    theme.muted.opacity(crate::ui::tokens::OPACITY_DISABLED)
                } else if danger {
                    theme.error
                } else {
                    theme.text
                };
                crate::ui::IconButton::new(id, icon, label)
                    .size(px(32.0 * scale))
                    .icon_size(px(16.0 * scale))
                    .radius(px(tokens::CONTROL_RADIUS))
                    .icon_color(fg)
                    .hover_fg(fg)
                    .states(theme.row)
                    .disabled(ops_disabled)
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.dispatch(
                            action,
                            crate::shell::commands::Origin::Toolbar,
                            target,
                            window,
                            cx,
                        );
                    }))
            };

        Some(
            div()
                .id("page-selection-bar")
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .gap(px(tokens::SPACE_3XS * scale))
                .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .pt(px(tokens::SPACE_SM * scale))
                .pb(px(tokens::SPACE_3XL * scale))
                .mb_2()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.bar.on)
                .text_sm()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .id("page-selection-status")
                                .message(Voice::Status, selected_label.clone())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child(selected_label),
                        )
                        .child(
                            div()
                                .id("page-selection-deselect")
                                .role(Role::Button)
                                .aria_label(deselect_label.clone())
                                .flex()
                                .items_center()
                                .min_h(px(32.0 * scale))
                                .text_xs()
                                .text_color(theme.primary)
                                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                    viewer.rail.selection.clear();
                                    viewer.rested = false;
                                    cx.notify();
                                }))
                                .child(deselect_label),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(tokens::SPACE_3XS * scale))
                        .child(action_btn(
                            "page-selection-rotate-ccw",
                            rotate_ccw_label,
                            "ph:arrow-counter-clockwise",
                            false,
                            Action::RotatePagesCounterclockwise,
                        ))
                        .child(action_btn(
                            "page-selection-rotate-cw",
                            rotate_cw_label,
                            "ph:arrow-clockwise",
                            false,
                            Action::RotatePagesClockwise,
                        ))
                        .child(action_btn(
                            "page-selection-extract",
                            extract_label,
                            "ph:file-arrow-down",
                            false,
                            Action::ExtractPages,
                        ))
                        .child(action_btn(
                            "page-selection-export",
                            export_label,
                            "ph:images",
                            false,
                            Action::ExportImages,
                        ))
                        .child(div().ml_auto().child(action_btn(
                            "page-selection-delete",
                            delete_label,
                            "ph:trash",
                            true,
                            Action::DeletePages,
                        ))),
                )
                .into_any_element(),
        )
    }

    /// Synchronizes the cached section-name index against the active document's outline.
    pub(super) fn sync_rail_sections(&mut self) {
        let Some(document) = &self.document else {
            self.rail.section_cache = None;
            return;
        };
        let (key, items): ((u64, u64), Option<&[serde_json::Value]>) = match &document.source {
            Source::Djvu(view) => ((document.id, 0), view.outline.as_deref().map(Vec::as_slice)),
            Source::Pdf(_) => {
                let Some(edits) = document.edits.as_ref() else {
                    self.rail.section_cache = None;
                    return;
                };
                (
                    (document.id, edits.generation()),
                    edits.metadata().bookmarks.as_deref(),
                )
            }
        };
        let Some(items) = items else {
            self.rail.section_cache = None;
            return;
        };
        if self
            .rail
            .section_cache
            .as_ref()
            .is_some_and(|(cached_key, _)| *cached_key == key)
        {
            return;
        }
        self.rail.section_cache = Some((key, SectionIndex::from_outline(items)));
    }

    /// The nearest preceding outline section name for a 1-based page number.
    pub(super) fn rail_section_title(&self, page: usize) -> Option<&str> {
        self.rail
            .section_cache
            .as_ref()
            .and_then(|(_, index)| index.title_for_page(page))
    }

    /// The 1-based configured opening page of the open PDF document, if any.
    pub(super) fn rail_opening_page(&self) -> Option<usize> {
        let document = self.document.as_ref()?;
        let count = document.pages.len();
        document
            .edits
            .as_ref()
            .and_then(|edits| edits.metadata().opening.as_ref().and_then(|o| o.0))
            .map(|zero_based| zero_based as usize + 1)
            .filter(|page| *page >= 1 && *page <= count)
    }

    /// The thumbnails of the open document, as the sidebar's page list.
    pub(super) fn rail_element(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.sync_rail_sections();
        self.document.as_ref()?;
        let focus = self.tab.sidebar.as_ref()?.focuses.rail.clone();
        let count = self.pages().len();
        let entity = cx.entity();
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let theme = Theme::new(dark);
        let placeholder_bg = thumbnail_placeholder_color(dark);
        let ui_scale = active.scale();
        let primary_fg: Hsla = rgba(crate::ui::contrast::palette(active.dark).primary_fg).into();
        let page_word = active.strings.text("annotations.page").to_owned();
        let page_label_tpl = active.strings.text("sidebar.pageLabel").to_owned();
        let selected_word = active.strings.text("pageOps.selectPageTooltip").to_owned();
        let deselect_word = active
            .strings
            .text("pageOps.deselectPageTooltip")
            .to_owned();
        let opening_badge_label = active
            .strings
            .text("pageNumbering.openingPageBadge")
            .to_owned();
        let retry_word = active.strings.text("common.retry").to_owned();
        let label = active.strings.text("sidebar.pages").to_owned();
        let opening_page = self.rail_opening_page();
        let selection_bar = self.selection_bar_element(cx);
        let drag_targets = self
            .rail
            .dropping
            .zip(self.rail.press)
            .map(|(_, (page, _))| self.page_targets_at(page).pages);

        // One accessible, clickable page card per virtualized page: picture frame on top,
        // centered page number below, and an opaque tick box on hover, focus, or selection.
        let row_drag_targets = drag_targets.clone();
        let row_focus = focus.clone();
        let rows = move |viewer: &Viewer,
                         window: &Window,
                         cx: &mut Context<Viewer>|
              -> Vec<AnyElement> {
            let Some(document) = viewer.document.as_ref() else {
                return Vec::new();
            };
            let drag_targets = &row_drag_targets;
            let layout = viewer.rail.layout;
            let any_selected = !viewer.rail.selection.pages.is_empty();
            let rail_focused = row_focus.is_focused(window);
            let check_shadow = vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.16),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(2.0),
                spread_radius: px(0.0),
                inset: false,
            }];
            viewer
                .rail
                .items
                .iter()
                .map(|item| {
                    let page = item.page;
                    let is_selected = viewer.rail.selection.pages.contains(&page);
                    let is_current = page == viewer.page;
                    let is_opening = opening_page == Some(page);
                    let printed_label = document
                        .labels
                        .label(page)
                        .filter(|printed| *printed != page.to_string());
                    let printed_detail = printed_label
                        .as_deref()
                        .map(|printed| page_label_tpl.replace("{label}", printed));
                    let section_detail = viewer.rail_section_title(page).map(str::to_owned);
                    let accessible_page = format!("{page_word} {page}");
                    let name = match &printed_detail {
                        Some(detail) => format!("{accessible_page}, {detail}"),
                        None => accessible_page.clone(),
                    };
                    let mut desc_parts: Vec<&str> = Vec::new();
                    if let Some(section) = section_detail.as_deref() {
                        desc_parts.push(section);
                    }
                    if is_opening {
                        desc_parts.push(opening_badge_label.as_str());
                    }
                    if is_selected {
                        desc_parts.push(selected_word.as_str());
                    }
                    let description = desc_parts.join(", ");
                    let label_tooltip = match (printed_detail.as_deref(), section_detail.as_deref())
                    {
                        (Some(printed), Some(section)) => Some(format!("{printed} - {section}")),
                        (Some(printed), None) => Some(printed.to_owned()),
                        (None, Some(section)) => Some(section.to_owned()),
                        (None, None) => None,
                    };
                    let at = item.row_bounds.origin - viewer.rail.origin;
                    let failed = item
                        .key
                        .as_ref()
                        .is_some_and(|key| document.tiles.thumbnail_failed(key));
                    let check_label = if is_selected {
                        deselect_word.clone()
                    } else {
                        selected_word.clone()
                    };
                    let row_group = SharedString::from(format!("thumb-row-{page}"));
                    let is_hovered = viewer.rail.hovered == Some(page) && drag_targets.is_none();
                    let show_check = tick_box_shown(
                        is_current,
                        is_selected,
                        any_selected,
                        rail_focused,
                        is_hovered,
                    );
                    let check_target = CHECKBOX_TARGET_SIZE * ui_scale;
                    let check_box = CHECKBOX_BOX_SIZE * ui_scale;
                    div()
                        .id(("thumbnail", page))
                        .role(Role::ListItem)
                        .aria_label(name)
                        .aria_selected(is_current)
                        // AccessKit counts positions from 0 and reads the
                        // size from the list.
                        .aria_position_in_set(page - 1)
                        .when(is_current, |item| item.aria_active_descendant())
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .w(item.row_bounds.size.width)
                        .h(item.row_bounds.size.height)
                        .px(px(layout.pad_x as f32))
                        .pt(px(layout.pad_top as f32))
                        .pb(px(layout.pad_bottom as f32))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(layout.label_gap as f32))
                        .map(crate::ui::navigation_cursor)
                        .when(
                            drag_targets
                                .as_ref()
                                .is_some_and(|targets| targets.contains(&(page as u32 - 1))),
                            |row| row.opacity(DRAG_SOURCE_OPACITY),
                        )
                        .when(drag_targets.is_none(), |row| {
                            // Drawn under the picture, with the rest of the card's fill; also
                            // gate hover group and card tooltip so drags never flash tick boxes.
                            row.group(row_group.clone())
                                .when_some(label_tooltip, |row, tip| row.app_tooltip(tip, ""))
                                .on_hover(cx.listener(move |viewer, entered: &bool, _, cx| {
                                    let hovered = &mut viewer.rail.hovered;
                                    if *entered {
                                        *hovered = Some(page);
                                    } else if *hovered == Some(page) {
                                        *hovered = None;
                                    }
                                    cx.notify();
                                }))
                        })
                        .aria_description(description)
                        // The rail takes the keys after a click.
                        .on_mouse_down(MouseButton::Left, {
                            let row_focus = row_focus.clone();
                            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                window.focus(&row_focus, cx);
                                viewer.rail.press = Some((page, event.position));
                                viewer.rail.dragged = false;
                            })
                        })
                        // T1: the command list, its page commands on this page or the selection holding it.
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                viewer.thumbnail_menu(page, event.position, window, cx);
                            }),
                        )
                        .on_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                            if std::mem::take(&mut viewer.rail.dragged) {
                                return;
                            }
                            let modifiers = event.modifiers();
                            viewer.rail.selection.click(page, modifiers);
                            viewer.rail.ticked = Some(page);
                            // The selection shows: the next settled frame is a new rest.
                            viewer.rested = false;
                            if !(modifiers.shift || modifiers.control || modifiers.platform) {
                                viewer.sidebar_jump(page, cx)
                            }
                            cx.notify();
                        }))
                        // Top: uniform picture frame where the canvas paints the page sheet and thumbnail.
                        .child(
                            div()
                                .relative()
                                .flex_none()
                                .w(item.slot_width)
                                .h(item.slot_height)
                                // Opening-page badge on the top-left of the picture frame.
                                .when(is_opening, |el| {
                                    el.child(
                                        div()
                                            .id(("thumb-opening", page))
                                            .role(Role::Image)
                                            .aria_label(opening_badge_label.clone())
                                            .app_tooltip(opening_badge_label.clone(), "")
                                            .absolute()
                                            .top(px(tokens::SPACE_SM))
                                            .left(px(tokens::SPACE_SM))
                                            .size(px(tokens::CONTROL_HEIGHT_XS * ui_scale))
                                            .rounded(px(tokens::RADIUS_XS))
                                            .border_1()
                                            .border_color(theme.primary)
                                            .bg(theme.primary)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                svg()
                                                    .path("ph:book-open")
                                                    .size(px(tokens::ICON_SIZE_SM * ui_scale))
                                                    .text_color(primary_fg),
                                            ),
                                    )
                                })
                                // Opaque tick box overlaid in the top-right corner of the picture frame.
                                .child(
                                    div()
                                        .id(("thumb-check", page))
                                        .debug_selector(move || format!("thumb-check-{page}"))
                                        .role(Role::CheckBox)
                                        .aria_label(check_label)
                                        .aria_selected(is_selected)
                                        .aria_toggled(if is_selected {
                                            accesskit::Toggled::True
                                        } else {
                                            accesskit::Toggled::False
                                        })
                                        .absolute()
                                        .top(px(2.0 * ui_scale))
                                        .right(px(2.0 * ui_scale))
                                        .size(px(check_target))
                                        .rounded(px(tokens::CONTROL_RADIUS))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_default()
                                        .when(!show_check, |el| {
                                            el.opacity(0.0).when(drag_targets.is_none(), |el| {
                                                el.group_hover(row_group.clone(), |s| {
                                                    s.opacity(1.0)
                                                })
                                            })
                                        })
                                        .control_states(theme.row, false)
                                        .on_mouse_down(MouseButton::Left, {
                                            let check_focus = row_focus.clone();
                                            cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                                                window.focus(&check_focus, cx);
                                                cx.stop_propagation();
                                            })
                                        })
                                        .on_click(cx.listener(
                                            move |viewer, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                viewer.rail.selection.toggle(page);
                                                viewer.rail.ticked = Some(page);
                                                viewer.rested = false;
                                                cx.notify();
                                            },
                                        ))
                                        .child(
                                            div()
                                                .debug_selector(move || {
                                                    format!("thumb-check-box-{page}")
                                                })
                                                .size(px(check_box))
                                                .rounded(px(tokens::RADIUS_XS))
                                                .border_1()
                                                .border_color(if is_selected {
                                                    theme.primary
                                                } else {
                                                    theme.muted
                                                })
                                                .bg(if is_selected {
                                                    theme.primary
                                                } else {
                                                    theme.elevated
                                                })
                                                .shadow(check_shadow.clone())
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(is_selected, |el| {
                                                    el.child(
                                                        svg()
                                                            .path("ph:check")
                                                            .size(px(12.0 * ui_scale))
                                                            .text_color(primary_fg),
                                                    )
                                                }),
                                        ),
                                )
                                // SB-T4: surface retry control inside the picture's offset after 3 consecutive failures.
                                .when(failed, |el| {
                                    let retry_right = ((f32::from(item.slot_width)
                                        - f32::from(item.bounds.size.width))
                                        / 2.0)
                                        .max(0.0)
                                        + 2.0;
                                    let retry_bottom = ((f32::from(item.slot_height)
                                        - f32::from(item.bounds.size.height))
                                        / 2.0)
                                        .max(0.0)
                                        + 2.0;
                                    el.child(
                                        div()
                                            .id(("thumb-retry", page))
                                            .debug_selector(move || format!("thumb-retry-{page}"))
                                            .role(Role::Button)
                                            .aria_label(retry_word.clone())
                                            .absolute()
                                            .bottom(px(retry_bottom))
                                            .right(px(retry_right))
                                            .px_1()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(theme.elevated)
                                            .border_1()
                                            .border_color(theme.error)
                                            .text_xs()
                                            .text_color(theme.error)
                                            .cursor_default()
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
                                                        doc.tiles
                                                            .retry_failed_thumbnail(page as u32);
                                                    }
                                                    viewer.rested = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(retry_word.clone()),
                                    )
                                }),
                        )
                        // Bottom: centered page number below the picture. Long printed labels
                        // truncate while keeping the physical `({page})` suffix visible.
                        .child({
                            let label_weight = if is_current {
                                gpui::FontWeight::BOLD
                            } else {
                                gpui::FontWeight::MEDIUM
                            };
                            let label_color = if is_current {
                                theme.bar.on_ink
                            } else {
                                theme.text
                            };
                            let inner = match printed_label {
                                Some(printed) => div()
                                    .max_w_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(2.0 * ui_scale))
                                    .text_size(px(tokens::TEXT_SIZE_META * ui_scale))
                                    .line_height(px(layout.label_h as f32))
                                    .font_weight(label_weight)
                                    .text_color(label_color)
                                    .child(
                                        div()
                                            .debug_selector(move || {
                                                format!("thumb-label-printed-{page}")
                                            })
                                            .min_w_0()
                                            .truncate()
                                            .child(printed),
                                    )
                                    .child(
                                        div()
                                            .debug_selector(move || {
                                                format!("thumb-label-page-{page}")
                                            })
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .child(format!("({page})")),
                                    ),
                                None => div()
                                    .max_w_full()
                                    .text_size(px(tokens::TEXT_SIZE_META * ui_scale))
                                    .line_height(px(layout.label_h as f32))
                                    .font_weight(label_weight)
                                    .text_color(label_color)
                                    .truncate()
                                    .child(page.to_string()),
                            };
                            div()
                                .id(("thumb-label", page))
                                .debug_selector(move || format!("thumb-label-{page}"))
                                .w_full()
                                .h(px(layout.label_h as f32))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(inner)
                        })
                        .into_any_element()
                })
                .collect()
        };

        let rail = div()
            .id("thumbnails")
            .role(Role::List)
            .aria_label(label)
            .aria_size_of_set(count)
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::rail_key))
            .relative()
            .flex_1()
            .min_h(px(RAIL_MIN_HEIGHT * ui_scale))
            .w_full()
            .overflow_hidden()
            // ED-31 / SB-T9: dropping combinable files onto the rail inserts at that 2D slot.
            .on_drop(
                cx.listener(|viewer, paths: &gpui::ExternalPaths, window, cx| {
                    if viewer.drop_external_files_at(
                        window.mouse_position(),
                        paths.paths().to_vec(),
                        window,
                        cx,
                    ) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                viewer.scroll_rail_wheel(event.delta);
                cx.notify();
            }))
            // Right-clicking empty rail background opens the ui::Menu page menu at the pointer.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    viewer.page_menu(None, event.position, window, cx);
                }),
            )
            // SB-T8: rail scrollbar track click and thumb drag.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                    let Some(shown) = viewer.rail.shown else {
                        return;
                    };
                    if f32::from(event.position.x)
                        < f32::from(shown.right()) - SCROLLBAR_WIDTH - 2.0
                    {
                        return;
                    }
                    let Some(bar) = viewer.rail.bar() else {
                        return;
                    };
                    let y = f64::from(f32::from(event.position.y - shown.origin.y));
                    let delta = bar.page_delta(y);
                    viewer.rail.note_manual_interaction(Instant::now());
                    if delta == 0.0 {
                        viewer.rail.thumb_drag = Some(y - bar.top);
                    } else {
                        viewer.rail.scroll =
                            (f64::from(viewer.rail.scroll) + delta).clamp(0.0, bar.range) as f32;
                        viewer.rested = false;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                if let Some(grab) = viewer.rail.thumb_drag {
                    if !event.dragging() {
                        viewer.rail.thumb_drag = None;
                        return;
                    }
                    if let (Some(shown), Some(bar)) = (viewer.rail.shown, viewer.rail.bar()) {
                        let y = f64::from(f32::from(event.position.y - shown.origin.y));
                        viewer.rail.scroll = bar.scroll_at(y, grab) as f32;
                        viewer.rail.note_manual_interaction(Instant::now());
                        viewer.rested = false;
                        cx.notify();
                    }
                    return;
                }
                let Some((_, start)) = viewer.rail.press else {
                    return;
                };
                if !event.dragging() {
                    if viewer.rail.finish_reorder().is_some() {
                        cx.notify();
                    }
                    return;
                }
                let moved = event.position - start;
                if viewer.rail.dropping.is_none()
                    && f32::from(moved.x).hypot(f32::from(moved.y)) < DRAG_START
                {
                    return;
                }
                viewer.rail.drag_pointer = Some(event.position);
                let content_x = f64::from(f32::from(event.position.x - viewer.rail.origin.x));
                let content_y = f64::from(f32::from(event.position.y - viewer.rail.origin.y))
                    + f64::from(viewer.rail.scroll);
                viewer.rail.dropping = Some(viewer.rail.drop_target_at(content_x, content_y));
                viewer.sync_rail_auto_scroll(cx);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseUpEvent, window, cx| {
                    if viewer.rail.thumb_drag.take().is_some() {
                        return;
                    }
                    let Some((page, slot)) = viewer.rail.finish_reorder() else {
                        return;
                    };
                    // A drag of a selected page moves the selection, any other only itself.
                    let targets = viewer.page_targets_at(page);
                    viewer.drop_pages(targets, slot, window, cx);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                    if viewer.rail.finish_reorder().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let scale_factor = window.scale_factor();
                            let changed = entity.update(cx, |viewer, cx| {
                                let changed = viewer.prepare_rail(bounds, scale_factor, cx);
                                if changed {
                                    // The tile plan follows the new layout.
                                    cx.notify();
                                }
                                changed
                            });
                            if changed {
                                // `cx.notify()` during prepaint can be ignored until the next
                                // event; request an animation frame so thumbnail requests plan
                                // and dispatch on the very next frame even when viewport tiles
                                // are already settled.
                                window.request_animation_frame();
                            }
                            let fading = entity
                                .update(cx, |viewer, cx| viewer.fade_rail(scale_factor, cx))
                                .into_iter()
                                .map(|(opacity, images)| {
                                    super::fading_picture(opacity, images, bounds, window, cx)
                                })
                                .collect::<Vec<_>>();
                            if !fading.is_empty() {
                                window.request_animation_frame();
                            }
                            let rows = entity.update(cx, |viewer, cx| rows(viewer, window, cx));
                            (rows_layer(rows, bounds, window, cx), fading)
                        }
                    },
                    move |bounds, (mut rows, fading), window, cx| {
                        let now = Instant::now();
                        let (show_set, reveal_wait) = entity.update(cx, |viewer, _| {
                            let Some(document) = &viewer.document else {
                                return (HashSet::new(), None);
                            };
                            let visible_ready: Vec<(usize, bool)> = viewer
                                .rail
                                .items
                                .iter()
                                .filter(|item| item.visible)
                                .map(|item| {
                                    let ready = item.key.as_ref().is_some_and(|key| {
                                        document.tiles.thumbnail_image(key).is_some()
                                            || document.tiles.thumbnail_failed(key)
                                    });
                                    (item.page, ready)
                                })
                                .collect();
                            viewer.rail.reveal.resolve(&visible_ready, now)
                        });
                        if let Some(delay) = reveal_wait {
                            entity.update(cx, |viewer, cx| {
                                if viewer.rail.reveal.deadline_task.is_none() {
                                    viewer.rail.reveal.deadline_task =
                                        Some(cx.spawn(async move |this, cx| {
                                            cx.background_executor().timer(delay).await;
                                            let _ = this.update(cx, |viewer, cx| {
                                                viewer.rail.reveal.deadline_task = None;
                                                cx.notify();
                                            });
                                        }));
                                }
                            });
                        } else {
                            entity.update(cx, |viewer, _| {
                                viewer.rail.reveal.deadline_task = None;
                            });
                        }

                        let mut painted = Vec::new();
                        let mut blank_rows = 0usize;
                        let viewer = entity.read(cx);
                        let Some(document) = &viewer.document else {
                            return;
                        };
                        let dropping = viewer.rail.dropping;
                        let page_shadow = [BoxShadow {
                            color: hsla(0.0, 0.0, 0.0, 0.14),
                            offset: point(px(0.0), px(1.0)),
                            blur_radius: px(3.0),
                            spread_radius: px(0.0),
                            inset: false,
                        }];
                        let row_radius = Corners::all(px(crate::ui::tokens::CONTROL_RADIUS));
                        let thumb_radius = Corners::all(px(2.0));
                        for item in &viewer.rail.items {
                            if !item.visible {
                                continue;
                            }
                            let is_current = item.page == viewer.page;
                            let is_selected = viewer.rail.selection.pages.contains(&item.page);
                            let hovered =
                                viewer.rail.hovered == Some(item.page) && dropping.is_none();
                            // Current page carries the soft "on" fill; selected pages carry a
                            // crisp primary outline + checked box so both states stay distinct.
                            theme.bar.paint(
                                item.row_bounds,
                                row_radius,
                                is_current.into(),
                                hovered,
                                window,
                            );
                            if is_selected {
                                // In high-contrast themes `theme.bar.paint` draws a 1 px solid
                                // primary border on `row_bounds` for the current page, so selected
                                // pages draw an inset 2 px dashed outline that stays distinct even
                                // when a page is both current and selected.
                                let (outline_bounds, outline_radius, border_style) =
                                    if crate::ui::contrast::active() {
                                        (
                                            item.row_bounds.inset(px(2.0)),
                                            Corners::all(px((crate::ui::tokens::CONTROL_RADIUS
                                                - 2.0)
                                                .max(0.0))),
                                            gpui::BorderStyle::Dashed,
                                        )
                                    } else {
                                        (item.row_bounds, row_radius, gpui::BorderStyle::Solid)
                                    };
                                window.paint_quad(gpui::quad(
                                    outline_bounds,
                                    outline_radius,
                                    gpui::transparent_black(),
                                    px(2.0),
                                    theme.primary,
                                    border_style,
                                ));
                            }
                            // SB-T7 / calm reveal: only draw paper + shadow + bitmap once
                            // revealed; while loading, draw Stable's muted accented placeholder.
                            if show_set.contains(&item.page)
                                && let Some(key) = &item.key
                                && let Some((painted_key, image)) =
                                    document.tiles.thumbnail_image(key)
                            {
                                window.paint_drop_shadows(item.bounds, thumb_radius, &page_shadow);
                                window.paint_quad(
                                    fill(item.bounds, rgb(0xffffff)).corner_radii(thumb_radius),
                                );
                                if super::paint_page_picture(
                                    window,
                                    item.bounds,
                                    thumb_radius,
                                    image.clone(),
                                )
                                .is_ok()
                                {
                                    painted.push(painted_key.clone());
                                } else {
                                    blank_rows += 1;
                                }
                            } else {
                                window.paint_quad(
                                    fill(item.bounds, placeholder_bg).corner_radii(thumb_radius),
                                );
                                blank_rows += 1;
                            }
                            // The raster and its card fill are painted on the rail canvas.
                            if drag_targets
                                .as_ref()
                                .is_some_and(|targets| targets.contains(&(item.page as u32 - 1)))
                            {
                                window.paint_quad(fill(
                                    item.row_bounds,
                                    theme.chrome.opacity(1.0 - DRAG_SOURCE_OPACITY),
                                ));
                            }
                        }
                        // SB-T8: paint the rail vertical scrollbar on the right edge.
                        if let Some(bar) = viewer.rail.bar() {
                            let origin = point(bounds.right() - px(SCROLLBAR_WIDTH), bounds.top());
                            let track =
                                Bounds::new(origin, size(px(SCROLLBAR_WIDTH), bounds.size.height));
                            let thumb = Bounds::new(
                                origin + point(px(2.0), px(bar.top as f32)),
                                size(px(SCROLLBAR_WIDTH - 4.0), px(bar.length as f32)),
                            );
                            let color = if viewer.rail.thumb_drag.is_some() {
                                theme.primary
                            } else {
                                theme.muted.opacity(0.65)
                            };
                            window.paint_quad(fill(track, theme.chrome.opacity(0.68)));
                            window.paint_quad(fill(thumb, color).corner_radii(px(3.0)));
                        }
                        let drop_bar = viewer.rail.drop_bar_bounds(bounds);
                        for mut picture in fading {
                            picture.paint(window, cx);
                        }
                        entity.update(cx, |viewer, _| {
                            viewer.rail.painted = painted;
                            viewer.rail.blank_rows = blank_rows;
                        });
                        rows.paint(window, cx);
                        if let Some(bar) = drop_bar {
                            window.paint_quad(
                                fill(bar, theme.primary).corner_radii(px(DROP_BAR_THICKNESS / 2.0)),
                            );
                        }
                    },
                )
                .absolute()
                .size_full(),
            );

        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .child(div().flex().flex_col().flex_1().px_2().child(rail))
                .children(selection_bar)
                .into_any_element(),
        )
    }
}

/// Lays out the rows of a page list over its canvas, in the frame the canvas gets its bounds in.
pub(super) fn rows_layer(
    rows: Vec<AnyElement>,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> AnyElement {
    let mut layer = div()
        .relative()
        .w(bounds.size.width)
        .h(bounds.size.height)
        .children(rows)
        .into_any_element();
    layer.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
    layer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_thumb_drag_and_page_clicks_keep_their_geometry() {
        let bar = RailBar::new(100., 400., 150.).unwrap();
        assert_eq!(
            (
                bar.top,
                bar.length,
                bar.scroll_at(0., 5.),
                bar.scroll_at(100., 5.),
                bar.page_delta(0.),
                bar.page_delta(50.),
                bar.page_delta(100.)
            ),
            (37.5, 25., 0., 300., -100., 0., 100.),
        );
        assert!(RailBar::new(24., 99., 0.).is_none());
    }

    #[test]
    fn grid_layout_places_portrait_pages_side_by_side_and_falls_back_to_one_column() {
        let letter = 792.0 / 612.0;
        let a4 = 842.0 / 595.0;
        let spread = 0.5;

        // Default 272 px sidebar (256 px rail inside px_2): 2 columns for portrait pages.
        let default_grid = GridLayout::compute(256.0, a4, 1.0);
        assert_eq!(default_grid.columns, 2);
        assert!(default_grid.slot_thumb_w >= MIN_GRID_THUMB_WIDTH);
        assert!(default_grid.slot_thumb_h >= MIN_GRID_THUMB_HEIGHT);
        assert!(default_grid.slot_thumb_w > 96.0);

        let letter_grid = GridLayout::compute(255.0, letter, 1.0);
        assert_eq!(letter_grid.columns, 2);
        assert!(letter_grid.slot_thumb_w >= MIN_GRID_THUMB_WIDTH);
        assert!(letter_grid.slot_thumb_h >= MIN_GRID_THUMB_HEIGHT);

        // Narrow 220 px sidebar (204 px rail): 2 columns would drop below 96 px -> 1 column.
        let narrow = GridLayout::compute(204.0, a4, 1.0);
        assert_eq!(narrow.columns, 1);

        // Wide open-book spread at default width: 2 columns would drop below 72 px tall -> 1 column.
        let spread_default = GridLayout::compute(256.0, spread, 1.0);
        assert_eq!(spread_default.columns, 1);
        // Once the panel is wide enough for 2 spreads >= 72 px tall, it uses 2 columns.
        let spread_wide = GridLayout::compute(364.0, spread, 1.0);
        assert_eq!(spread_wide.columns, 2);
        assert!(spread_wide.slot_thumb_h >= MIN_GRID_THUMB_HEIGHT);

        // Wider panels add more columns.
        let three_col = GridLayout::compute(364.0, a4, 1.0);
        let four_col = GridLayout::compute(484.0, a4, 1.0);
        assert_eq!(three_col.columns, 3);
        assert_eq!(four_col.columns, 4);

        // 1.25x UI scale keeps the same column counts at scaled minimum/default widths.
        assert_eq!(GridLayout::compute(259.0, a4, 1.25).columns, 1);
        assert_eq!(GridLayout::compute(324.0, a4, 1.25).columns, 2);

        // Tiny transient rail widths must never let slot_thumb_w overflow cell_w.
        for (rail_w, scale) in [(36.0, 2.0), (24.0, 1.0), (10.0, 2.0)] {
            let tiny = GridLayout::compute(rail_w, a4, scale);
            assert_eq!(tiny.columns, 1);
            assert!(tiny.slot_thumb_w >= 1.0);
            assert!(
                tiny.slot_thumb_w <= tiny.cell_w,
                "tiny rail ({rail_w} @ {scale}x): slot_thumb_w {} > cell_w {}",
                tiny.slot_thumb_w,
                tiny.cell_w
            );
        }
    }

    /// SB-T4 / §7 Second review: thumbnail raster width rounds up to 32 px buckets.
    #[test]
    fn raster_width_quantizes_up_to_32_px_buckets() {
        assert_eq!(raster_width_bucket(160.0, 1.0), 160);
        assert_eq!(raster_width_bucket(161.0, 1.0), 192);
        assert_eq!(raster_width_bucket(170.0, 2.0), 352);
        assert_eq!(raster_width_bucket(1.0, 1.0), 32);
    }

    /// SB-T6: auto-follow keeps pages inside comfort inset still, centres distant
    /// pages, and shifts nearby pages just enough to restore comfort padding.
    #[test]
    fn auto_follow_centres_distant_pages_and_keeps_comfort_inset() {
        // Viewport height 500 -> comfort padding = round(60) clamped to 48 px.
        assert_eq!(comfort_padding(500.0), 48.0);
        assert_eq!(comfort_padding(100.0), 16.0);

        // Already inside [100 + 48, 600 - 48] = [148, 552] -> None.
        assert_eq!(
            resolve_reveal_scroll_top(100.0, 500.0, 5000.0, 200.0, 200.0),
            None
        );
        // Distant page at top = 2000, height = 200 -> centred at 2000 - (500 - 200)/2 = 1850.
        assert_eq!(
            resolve_reveal_scroll_top(100.0, 500.0, 5000.0, 2000.0, 200.0),
            Some(1850.0)
        );
        // Partially above comfort inset (top = 120 < 148, bottom = 320 > 100) -> 120 - 48 = 72.
        assert_eq!(
            resolve_reveal_scroll_top(100.0, 500.0, 5000.0, 120.0, 200.0),
            Some(72.0)
        );
        // Partially below comfort inset (top = 420 < 600, bottom = 620 > 552) -> 620 + 48 - 500 = 168.
        assert_eq!(
            resolve_reveal_scroll_top(100.0, 500.0, 5000.0, 420.0, 200.0),
            Some(168.0)
        );
    }

    /// ED-30 / SB-T8: drag auto-scroll activates in the 40 px top/bottom edge zone
    /// at a constant 6 px per tick and stays 0 in the interior.
    #[test]
    fn drag_edge_auto_scroll_uses_40_px_zone_and_6_px_step() {
        assert_eq!(drag_edge_delta(110.0, 100.0, 500.0), -6.0);
        assert_eq!(drag_edge_delta(139.5, 100.0, 500.0), -6.0);
        assert_eq!(drag_edge_delta(140.0, 100.0, 500.0), 0.0);
        assert_eq!(drag_edge_delta(350.0, 100.0, 500.0), 0.0);
        assert_eq!(drag_edge_delta(560.0, 100.0, 500.0), 0.0);
        assert_eq!(drag_edge_delta(560.5, 100.0, 500.0), 6.0);
        assert_eq!(drag_edge_delta(599.0, 100.0, 500.0), 6.0);
    }

    /// SB-T4 / SB-T5 / SB-T6: on a 21,601-page document, `prepare_rail` mounts only a
    /// bounded virtualized window, emits 32 px bucketed keys with visible rows before
    /// render overscan, and respects the 700 ms manual auto-follow cooldown.
    #[gpui::test]
    fn rail_virtualizes_21601_pages_with_32px_buckets_and_manual_cooldown(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 21_601];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(600.)));
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert!(
                viewer.rail.items.len() < 30,
                "virtualized rail should mount <30 rows on 21,601 pages, got {}",
                viewer.rail.items.len()
            );
            assert!(!viewer.rail.wanted_visible.is_empty());
            assert!(!viewer.rail.wanted_overscan.is_empty());
            for key in viewer
                .rail
                .wanted_visible
                .iter()
                .chain(&viewer.rail.wanted_overscan)
            {
                assert_eq!(
                    key.raster.0 % RASTER_WIDTH_BUCKET,
                    0,
                    "thumbnail width {} must be a multiple of 32 px",
                    key.raster.0
                );
            }

            // Manual rail scroll suppresses auto-follow during the 700 ms cooldown.
            viewer.rail.scroll = 50_000.0;
            viewer.rail.note_manual_interaction(Instant::now());
            viewer.page = 10;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert!(
                (viewer.rail.scroll - 50_000.0).abs() < 1.0,
                "manual cooldown must stop auto-follow from yanking rail back"
            );

            // After cooldown expires, jumping to a distant page centres it.
            viewer.rail.manual_cooldown_until = None;
            viewer.page = 500;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            let top500 = viewer.rail.page_top(499);
            let left500 = viewer.rail.page_left(499);
            let h500 = viewer.rail.layout.cell_h;
            let mid500 = top500 + h500 / 2.0;
            let rail_mid = f64::from(viewer.rail.scroll) + 300.0;
            assert!(
                (mid500 - rail_mid).abs() < 4.0,
                "distant page 500 should be centred in rail (page mid {mid500}, rail mid {rail_mid})"
            );

            // ED-31: drop_target_at maps pointer (X, Y + scroll) to exact insertion slot across scrolled rail.
            assert_eq!(
                viewer
                    .rail
                    .drop_target_at(left500 + 10.0, top500 + 2.0)
                    .slot,
                499
            );
            assert_eq!(
                viewer
                    .rail
                    .drop_target_at(left500 + 10.0, top500 + h500 - 2.0)
                    .slot,
                500
            );
        });
    }

    /// R07.5: uniform slot geometry keeps a tall foldout insert the same height as
    /// ordinary rows so it never shifts downstream scroll geometry in the grid.
    #[gpui::test]
    fn uniform_rail_slot_keeps_tall_insert_same_height_as_ordinary_rows(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let normal = PageBox {
                view_box: [0.0, 0.0, 600.0, 800.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let tall = PageBox {
                view_box: [0.0, 0.0, 400.0, 3200.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![normal, normal, tall, normal, normal, normal, normal];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let rail_bounds = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(500.)));
            viewer.prepare_rail(rail_bounds, 1.0, cx);

            assert_eq!(viewer.rail.columns(), 2);
            let row_h = viewer.rail.layout.cell_h;
            assert!(
                row_h < 220.0,
                "uniform row height must match ordinary pages, not 830px tall insert (got {row_h})"
            );
            let row0_top = viewer.rail.row_top(0);
            let row1_top = viewer.rail.row_top(1);
            let row2_top = viewer.rail.row_top(2);
            assert!((row2_top - row1_top - (row1_top - row0_top)).abs() < 1e-6);
            assert_eq!(viewer.rail.page_top(2), viewer.rail.page_top(3));
            // Every visible card has identical height, while page 3's image fits inside the slot.
            for item in &viewer.rail.items {
                assert!((f64::from(f32::from(item.row_bounds.size.height)) - row_h).abs() < 1.0);
                assert!(
                    f64::from(f32::from(item.bounds.size.height))
                        <= viewer.rail.layout.slot_thumb_h + 1.0
                );
            }
            // Band covering rows 1..=3 includes pages 3..=7 (0-based 2..7), not collapsed by p3.
            let band = viewer.rail.range_for_band(320.0, 820.0);
            assert!(band.len() >= 4, "band should cover >=4 pages, got {band:?}");
        });
    }

    /// SB-T9: platform SelectAll (`Ctrl/Cmd+A`) selects all pages when the thumbnail rail has focus.
    #[gpui::test]
    fn select_all_command_selects_all_pages_when_rail_focused(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::Action;
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            let rail_focus = viewer.tab.sidebar.as_ref().unwrap().focuses.rail.clone();
            window.focus(&rail_focus, cx);
            let count = viewer.pages().len();
            assert!(count > 0);
            viewer.platform(Action::SelectAll, window, cx);
            assert_eq!(viewer.rail.selection.pages.len(), count);
        });
    }

    #[gpui::test]
    fn shift_with_an_arrow_selects_a_range_of_pages(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-shift-arrows", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                let page = crate::layout::PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                doc.pages = vec![page; 6];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                cx.notify();
            });
        });
        settle(cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.sidebar_jump(3, cx);
            });
        });
        settle(cx);
        cx.update(|window, cx| {
            let focus = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .focuses
                .rail
                .clone();
            window.focus(&focus, cx);
        });
        settle(cx);
        // Default 272 px sidebar lays out 6 A4 pages in 2 columns: [1,2], [3,4], [5,6].
        assert_eq!(cx.update(|_, cx| view.read(cx).rail.columns()), 2);
        for (key, pages) in [
            ("shift-right", vec![3, 4]),
            ("shift-down", vec![3, 4, 5, 6]),
            ("shift-up", vec![3, 4]),
            ("shift-left", vec![3]),
            ("shift-up", vec![1, 2, 3]),
        ] {
            cx.simulate_keystrokes(key);
            settle(cx);
            let shown: Vec<usize> =
                cx.update(|_, cx| view.read(cx).rail.selection.pages.iter().copied().collect());
            assert_eq!(shown, pages, "{key}");
        }
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page),
            1,
            "the list goes along"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Plans the rail's demand and answers up to `limit` requests, each with its own picture.
    fn deliver_rail(viewer: &mut Viewer, limit: usize) -> Vec<TileKey> {
        let doc = viewer.document.as_mut().unwrap();
        doc.tiles.plan_with_rail(
            Vec::new(),
            viewer.rail.wanted_visible.clone(),
            viewer.rail.wanted_overscan.clone(),
            Vec::new(),
            &mut viewer.ledger,
        );
        let mut sent = Vec::new();
        while sent.len() < limit
            && let Some(key) = doc.tiles.next_rail_request(1, &viewer.ledger)
        {
            let _ = doc.tiles.delivered(1, true, &mut viewer.ledger);
            let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
            doc.tiles.uploaded(&key, image, &mut viewer.ledger);
            sent.push(key);
        }
        sent
    }

    fn raster_shown(viewer: &Viewer, item: &Item) -> u32 {
        let tiles = &viewer.document.as_ref().unwrap().tiles;
        let (key, _) = tiles
            .thumbnail_image(item.key.as_ref().unwrap())
            .expect("no visible row is blank");
        key.raster.0
    }

    fn rail_of_300_at_page_40(viewer: &mut Viewer) {
        let doc = viewer.document.as_mut().unwrap();
        doc.pages = vec![
            crate::layout::PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            300
        ];
        doc.pages_generation = doc.pages_generation.wrapping_add(1);
        viewer.page = 40;
    }

    /// The moving sidebar edge asks for sharper pictures in a few steps ahead of the shown
    /// width, never for cards out of sight, and keeps the current page in its place across
    /// width and column-count changes.
    #[gpui::test]
    fn a_sash_drag_keeps_visible_thumbnails_sharp_in_a_few_steps(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            viewer.set_pane(size(px(1200.), px(700.)));
            rail_of_300_at_page_40(viewer);
            let bounds_for = |w: f32| Bounds::new(point(px(0.), px(100.)), size(px(w), px(600.)));
            let current = |viewer: &Viewer| {
                let item = viewer.rail.items.iter().find(|item| item.page == 40);
                item.unwrap().row_bounds
            };
            viewer.prepare_rail(bounds_for(272.0), 2.0, cx);
            assert_eq!(viewer.rail.columns(), 2);
            assert_eq!(viewer.rail.wanted_visible[0].raster.0, 224);
            assert_eq!(viewer.rail.wanted_visible[0].page, 40);
            deliver_rail(viewer, usize::MAX);

            let sash_id = viewer.sidebar_sash_id();
            let win_id = window.window_handle().window_id();
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), Some(272.0), win_id, cx);
            viewer.prepare_rail(bounds_for(272.0), 2.0, cx);
            assert_eq!(viewer.rail.wanted_visible[0].raster.0, 224, "only pressed");

            let mut steps = Vec::new();
            let mut max_cols = viewer.rail.columns();
            let mut top = current(viewer).top();
            for width in (276..=552).step_by(4) {
                crate::ui::Sash::set_dragging_for_test(
                    sash_id.clone(),
                    Some(width as f32),
                    win_id,
                    cx,
                );
                viewer.prepare_rail(bounds_for(width as f32), 2.0, cx);
                assert!(viewer.rail.wanted_overscan.is_empty());
                max_cols = max_cols.max(viewer.rail.columns());
                let sent = deliver_rail(viewer, usize::MAX);
                if sent.iter().any(|key| key.page == 40) {
                    let first = &sent[0];
                    assert_eq!(first.page, 40, "the current page comes first");
                    steps.push(first.raster.0);
                }
                for item in viewer.rail.items.iter().filter(|item| item.visible) {
                    let shown = raster_shown(viewer, item) as f32;
                    assert!(shown >= f32::from(item.bounds.size.width) * 2.0);
                }
                let row = current(viewer);
                let lowest = px(700.0) - row.size.height;
                assert!((row.top() - top.min(lowest)).abs() < px(0.5));
                top = row.top();
            }
            assert_eq!(max_cols, 4, "widening to 552 px reaches 4 columns");
            assert_eq!(steps, [288, 384]);

            // Narrowing back while dragging asks for nothing and keeps page 40 anchored.
            for width in (272..=548).rev().step_by(4) {
                crate::ui::Sash::set_dragging_for_test(
                    sash_id.clone(),
                    Some(width as f32),
                    win_id,
                    cx,
                );
                viewer.prepare_rail(bounds_for(width as f32), 2.0, cx);
                assert_eq!(viewer.rail.wanted_visible[0].raster.0, 384);
                let row = current(viewer);
                let lowest = px(700.0) - row.size.height;
                assert!((row.top() - top.min(lowest)).abs() < px(0.5));
                top = row.top();
            }
            // At rest a picture far too large gives way to one that fits.
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), None, win_id, cx);
            viewer.prepare_rail(bounds_for(272.0), 2.0, cx);
            deliver_rail(viewer, usize::MAX);
            for item in viewer.rail.items.iter().filter(|item| item.visible) {
                assert_eq!(raster_shown(viewer, item), 224);
            }

            // Letting go while the held raster still fits changes nothing on screen.
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), Some(272.0), win_id, cx);
            viewer.prepare_rail(bounds_for(352.0), 2.0, cx);
            deliver_rail(viewer, usize::MAX);
            let held = viewer.rail.wanted_visible[0].raster.0;
            crate::ui::Sash::set_dragging_for_test(sash_id, None, win_id, cx);
            viewer.prepare_rail(bounds_for(352.0), 2.0, cx);
            assert_eq!(viewer.rail.wanted_visible[0].raster.0, held);

            // Below the dock threshold the overlay fits thumbnails the same way.
            viewer.set_pane(size(px(500.), px(700.)));
            assert!(super::super::tab::sidebar_is_overlay(500.0));
            viewer.prepare_rail(bounds_for(392.0), 2.0, cx);
            let aspect = viewer.sample_rail_aspect_ratio();
            let expected = GridLayout::compute(392.0, aspect, 1.0).slot_thumb_w as f32;
            let width = f32::from(viewer.rail.items[0].bounds.size.width);
            assert!((width - expected).abs() < 1.0);
        });
    }

    #[gpui::test]
    fn a_wider_step_drops_the_one_still_waiting(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            rail_of_300_at_page_40(viewer);
            let bounds_for = |w: f32| Bounds::new(point(px(0.), px(100.)), size(px(w), px(600.)));
            viewer.prepare_rail(bounds_for(248.0), 2.0, cx);
            deliver_rail(viewer, usize::MAX);
            let sash_id = viewer.sidebar_sash_id();
            let win_id = window.window_handle().window_id();
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), Some(248.0), win_id, cx);
            viewer.prepare_rail(bounds_for(264.0), 2.0, cx);
            let first_step = deliver_rail(viewer, 1)[0].raster.0;
            viewer.prepare_rail(bounds_for(348.0), 2.0, cx);
            let sent = deliver_rail(viewer, usize::MAX);
            assert_eq!(sent.len(), viewer.rail.wanted_visible.len());
            assert!(sent.iter().all(|key| key.raster.0 > first_step));
            crate::ui::Sash::set_dragging_for_test(sash_id, None, win_id, cx);
        });
    }

    #[gpui::test]
    fn a_stretched_thumbnail_fades_into_the_sharp_one_and_is_released_once(
        cx: &mut gpui::TestAppContext,
    ) {
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            rail_of_300_at_page_40(viewer);
            let bounds_for = |w: f32| Bounds::new(point(px(0.), px(100.)), size(px(w), px(600.)));
            let fade = |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
                let fading = viewer.fade_rail(2.0, cx);
                viewer.retire_stretched();
                fading.iter().map(|(at, _)| *at).collect::<Vec<_>>()
            };
            let widen = |viewer: &mut Viewer, width: f32, cx: &mut Context<Viewer>| {
                viewer.prepare_rail(bounds_for(width), 2.0, cx);
            };
            widen(viewer, 248.0, cx);
            deliver_rail(viewer, usize::MAX);
            assert!(fade(viewer, cx).is_empty());
            assert!(
                viewer.rail.stretched.is_empty(),
                "a sharp picture is not held"
            );

            // Widen within 2 columns so every visible picture grows and needs a sharper raster.
            widen(viewer, 316.0, cx);
            assert!(fade(viewer, cx).is_empty(), "nothing sharp to fade to yet");
            let rows = viewer.rail.items.iter().filter(|item| item.visible).count();
            let old = &viewer.rail.stretched.get_mut(40).unwrap().images[0].1;
            let old = Arc::downgrade(old);
            deliver_rail(viewer, usize::MAX);
            assert_eq!(fade(viewer, cx), vec![1.0; rows]);
            cx.background_executor()
                .advance_clock(super::super::SHARPEN_FADE / 2);
            let half = fade(viewer, cx);
            assert_eq!(half.len(), rows);
            assert!(half.iter().all(|at| *at > 0.0 && *at < 0.5), "{half:?}");

            // Memory runs out during the fade: only the fade still holds the old pictures.
            let doc = viewer.document.as_mut().unwrap();
            let mut evicted = doc.tiles.release_hidden(&mut viewer.ledger);
            evicted.retain(|image| !viewer.holds_picture(image));
            assert!(
                evicted
                    .iter()
                    .all(|image| Arc::as_ptr(image) != old.as_ptr())
            );
            deliver_rail(viewer, usize::MAX);
            assert!(viewer.retired_stand_ins.is_empty());
            cx.background_executor()
                .advance_clock(super::super::SHARPEN_FADE / 2);
            assert!(fade(viewer, cx).is_empty());
            let released = |viewer: &Viewer| {
                let images = viewer.retired_stand_ins.iter();
                images
                    .filter(|image| Arc::as_ptr(image) == old.as_ptr())
                    .count()
            };
            assert_eq!(released(viewer), 1);
            assert!(fade(viewer, cx).is_empty());
            assert_eq!(released(viewer), 1);

            // A hidden list gives back what it still holds.
            widen(viewer, 352.0, cx);
            fade(viewer, cx);
            assert!(!viewer.rail.stretched.is_empty());
            viewer.rail.hide();
            assert!(!viewer.rail.stretched.left.is_empty());
            assert!(viewer.rail.stretched.is_empty());

            // Reduced motion swaps at once and holds nothing.
            cx.set_reduce_motion(true);
            widen(viewer, 352.0, cx);
            assert!(fade(viewer, cx).is_empty());
            assert!(viewer.rail.stretched.is_empty());
        });
    }

    /// C10 fast-scroll sweep: when a fast viewport fling lands while A1 wheel motion is
    /// still active, the rail must schedule a settle wake-up timer and clear `rested`
    /// once auto-follow scrolls to the landed page after motion ends.
    #[gpui::test]
    fn auto_follow_schedules_settle_wakeup_during_motion_and_clears_rested(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 30];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(600.)));
            viewer.page = 1;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert_eq!(viewer.rail.followed, 1);
            assert!(viewer.rail.follow_settle_task.is_none());

            // Simulate active wheel motion during a fast viewport fling to page 20.
            viewer.wheel.zoom(Instant::now());
            assert!(viewer.motion().moving);
            viewer.page = 20;
            viewer.rested = true;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert_eq!(
                viewer.rail.followed, 1,
                "auto-follow defers while wheel motion is active"
            );
            assert!(
                viewer.rail.follow_settle_task.is_some(),
                "deferred auto-follow must schedule a settle wake-up timer"
            );

            // Once wheel motion ends, the next prepare scrolls to page 20 and clears `rested`.
            viewer.wheel.fence();
            assert!(!viewer.motion().moving);
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert_eq!(viewer.rail.followed, 20);
            assert!(viewer.rail.follow_settle_task.is_none());
            assert!(viewer.rail.scroll > 1000.0);
            assert!(
                !viewer.rested,
                "auto-follow scroll must mark viewport un-rested so new thumbnails settle"
            );
        });
    }

    #[gpui::test]
    fn rail_wheel_drop_slot_uses_scroll_limit(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, _| {
            let rail = &mut viewer.rail;
            rail.page_count = 10;
            rail.layout = GridLayout::compute(256.0, 1.414, 1.0);
            rail.content_height =
                rail.row_top(rail.row_count() - 1) + rail.layout.cell_h + f64::from(RAIL_PADDING);
            rail.shown = Some(Bounds::new(rail.origin, size(px(256.), px(300.))));
            let pointer = point(rail.origin.x + px(40.), rail.origin.y + px(50.));
            rail.drag_pointer = Some(pointer);
            rail.dropping = Some(DropTarget {
                slot: 0,
                trailing: false,
            });
            let expected = rail.drop_target_at(40.0, rail.content_height - 250.0);
            viewer.scroll_rail_wheel(gpui::ScrollDelta::Pixels(point(px(0.), px(-5000.))));
            assert_eq!(viewer.rail.dropping, Some(expected));
        });
    }

    #[gpui::test]
    fn rail_wheel_uses_shared_pixel_delta_matching_stable_notch_distance(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::ScrollDelta;
        let expected_notch: f32 = if cfg!(target_os = "linux") {
            120.0
        } else if cfg!(windows) {
            100.0
        } else {
            super::super::LINE * 3.0
        };
        super::super::tab::tests::with_reader(cx, |viewer, _, _| {
            viewer.rail.scroll = 0.0;
            viewer.scroll_rail_wheel(ScrollDelta::Lines(point(0.0, -3.0)));
            assert!(
                (viewer.rail.scroll - expected_notch).abs() < 1e-4,
                "PDF rail one notch should scroll {expected_notch} px, got {}",
                viewer.rail.scroll
            );

            // Precise pixel deltas pass through unchanged.
            viewer.scroll_rail_wheel(ScrollDelta::Pixels(point(px(0.0), px(-37.5))));
            assert!(
                (viewer.rail.scroll - (expected_notch + 37.5)).abs() < 1e-4,
                "pixel deltas should pass through unchanged"
            );

            // Scan rail uses the exact same shared converter.
            let scan_scroll = viewer.scroll_scan_rail_wheel(ScrollDelta::Lines(point(0.0, -3.0)));
            assert!(
                (scan_scroll - expected_notch).abs() < 1e-4,
                "scan rail one notch should scroll {expected_notch} px, got {scan_scroll}"
            );
            let scan_after_px =
                viewer.scroll_scan_rail_wheel(ScrollDelta::Pixels(point(px(0.0), px(-37.5))));
            assert!(
                (scan_after_px - (expected_notch + 37.5)).abs() < 1e-4,
                "scan rail pixel deltas should pass through unchanged"
            );
        });
    }

    /// Two A4 pages sit side by side in the default rail width with large clear pictures,
    /// fit without a scrollbar, and report "2 pages" / "1 page" in the panel summary.
    #[gpui::test]
    fn inline_rail_rows_match_stable_density_and_header_page_count(cx: &mut gpui::TestAppContext) {
        use crate::{layout::PageBox, shell::catalog::Strings, viewport::tab::Panel};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let a4 = PageBox {
                view_box: [0.0, 0.0, 595.0, 842.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![a4, a4];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let rail_bounds = Bounds::new(point(px(8.), px(163.)), size(px(255.), px(443.)));
            viewer.prepare_rail(rail_bounds, 1.0, cx);
            assert_eq!(viewer.rail.columns(), 2);
            assert_eq!(viewer.rail.items.len(), 2);
            let card1 = &viewer.rail.items[0];
            let card2 = &viewer.rail.items[1];
            assert!(card1.visible && card2.visible);
            assert!(
                f64::from(f32::from(card1.bounds.size.width)) >= MIN_GRID_THUMB_WIDTH,
                "grid picture width should be at least {MIN_GRID_THUMB_WIDTH} px, got {}",
                f32::from(card1.bounds.size.width)
            );
            assert_eq!(
                card1.row_bounds.origin.y, card2.row_bounds.origin.y,
                "pages 1 and 2 must sit side by side on the first row"
            );
            assert!(
                card2.row_bounds.origin.x > card1.row_bounds.right(),
                "page 2 must sit to the right of page 1"
            );
            assert!(
                card2.row_bounds.bottom() <= rail_bounds.bottom(),
                "both pages of a 2-page A4 PDF must fit completely inside a 443 px rail"
            );
            assert!(
                viewer.rail.bar().is_none(),
                "2-page A4 rail should not overflow or paint a scrollbar"
            );
            assert_eq!(viewer.rail.wanted_visible.len(), 2);

            let strings = Strings::default();
            assert_eq!(
                viewer.sidebar_summary(Panel::Pages, &strings).as_deref(),
                Some("2 pages")
            );
            viewer.document.as_mut().unwrap().pages.truncate(1);
            assert_eq!(
                viewer.sidebar_summary(Panel::Pages, &strings).as_deref(),
                Some("1 page")
            );
        });
    }

    /// On narrow Pages rails (220 px), the grid falls back to 1 column while preserving
    /// the full `"Page N"` accessible name for multi-digit ordinals.
    #[gpui::test]
    fn narrow_rail_drops_page_prefix_while_keeping_full_accessible_name(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            layout::PageBox,
            shell::settings::{PreferenceEdit, Settings},
            viewport::tab::tests::editable_tab,
        };

        let (_dir, view, cx) = editable_tab("narrow-rail-prefix", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::SidebarWidth(220.0), cx);
            view.update(cx, |viewer, cx| {
                let page = PageBox {
                    view_box: [0.0, 0.0, 612.0, 792.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 130];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            view.update(cx, |viewer, cx| {
                viewer.sidebar_jump(127, cx);
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            let viewer = view.read(cx);
            assert_eq!(
                viewer.rail.columns(),
                1,
                "220 px narrow sidebar must fall back to 1 column"
            );
            assert!(
                viewer.rail.items.iter().any(|item| item.page == 127),
                "page 127 should be mounted after auto-follow"
            );
            let nodes = crate::ui::a11y_nodes(window);
            let has_page_127 = nodes
                .values()
                .any(|n| n["aria"]["role"] == "ListItem" && n["aria"]["label"] == "Page 127");
            assert!(
                has_page_127,
                "narrow rail must keep full 'Page 127' accessible name: {nodes:#?}"
            );
        });
    }

    /// R19.3: `SectionIndex` matches Stable's `createDocumentSectionLookup` rules.
    #[test]
    fn section_index_matches_stable_create_document_section_lookup() {
        use serde_json::json;

        let items = vec![
            json!({
                "title": "   ",
                "pageIndex": 0,
                "items": [
                    {"title": "Preface", "pageIndex": 0, "items": []}
                ]
            }),
            json!({
                "title": "Unresolved",
                "pageIndex": null,
                "items": [
                    {"title": "Appendix", "pageIndex": 1, "items": []}
                ]
            }),
        ];
        let index = SectionIndex::from_outline(&items);
        assert_eq!(index.title_for_page(1), Some("Preface"));
        assert_eq!(index.title_for_page(2), Some("Appendix"));
        assert_eq!(index.title_for_page(3), Some("Appendix"));

        // Tie-breaking at the same page: last bookmark in document order wins,
        // and pages before the first bookmark have no section.
        let tied = vec![json!({
            "title": "Chapter 1",
            "pageIndex": 2,
            "items": [
                {"title": "1.1 Intro", "pageIndex": 2, "items": []}
            ]
        })];
        let tied_index = SectionIndex::from_outline(&tied);
        assert_eq!(tied_index.title_for_page(1), None);
        assert_eq!(tied_index.title_for_page(2), None);
        assert_eq!(tied_index.title_for_page(3), Some("1.1 Intro"));
        assert_eq!(tied_index.title_for_page(5), Some("1.1 Intro"));
    }

    /// R19.3: compact thumbnail rows show the opening-page badge independently of the
    /// active page, resolve outline section names per page, and mount the selection bar
    /// below the rail so checking page 1 does not shift thumbnails under the pointer.
    #[gpui::test]
    fn opening_page_badge_section_names_and_footer_selection_bar(cx: &mut gpui::TestAppContext) {
        use crate::{
            history::metadata::{Metadata, Opening},
            layout::PageBox,
            viewport::tab::tests::editable_tab,
        };
        use serde_json::json;

        let (_dir, view, cx) = editable_tab("rail-opening-section-footer", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared
                    .edits
                    .as_mut()
                    .expect("edits")
                    .import_metadata(Metadata {
                        bookmarks: Some(vec![
                            json!({"title": "Preface", "pageIndex": 0, "items": []}),
                            json!({"title": "Appendix", "pageIndex": 1, "items": []}),
                        ]),
                        opening: Some(Opening(Some(1))),
                        ..Default::default()
                    });
                cx.notify();
            });
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4, a4, a4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                // Active page is 1 while configured opening page is 2.
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        let row1_top_before = cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.rail_opening_page(), Some(2));
            assert_eq!(viewer.rail_section_title(1), Some("Preface"));
            assert_eq!(viewer.rail_section_title(2), Some("Appendix"));
            assert_eq!(viewer.rail_section_title(3), Some("Appendix"));

            let nodes = crate::ui::a11y_nodes(window);
            let opening_badges = nodes
                .values()
                .filter(|n| {
                    n["aria"]["role"] == "Image" && n["aria"]["label"] == "Opens on this page"
                })
                .count();
            assert_eq!(
                opening_badges, 1,
                "exactly one opening-page badge should render (on page 2): {nodes:#?}"
            );
            let row_desc = |label: &str| {
                nodes
                    .values()
                    .find(|n| n["aria"]["role"] == "ListItem" && n["aria"]["label"] == label)
                    .and_then(|n| n["aria"]["description"].as_str())
                    .unwrap_or("")
                    .to_owned()
            };
            assert!(row_desc("Page 1").contains("Preface"));
            assert!(!row_desc("Page 1").contains("Opens on this page"));
            assert!(row_desc("Page 2").contains("Appendix"));
            assert!(row_desc("Page 2").contains("Opens on this page"));
            assert!(row_desc("Page 3").contains("Appendix"));
            assert!(!row_desc("Page 3").contains("Opens on this page"));

            viewer.rail.items[0].row_bounds.origin.y
        });

        // Checking page 1 mounts the selection bar in the footer, below the rail,
        // so page 1's top coordinate must not shift downward.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(1);
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
            let viewer = view.read(cx);
            assert_eq!(
                viewer.rail.items[0].row_bounds.origin.y, row1_top_before,
                "footer selection bar must not shift page 1 row downward"
            );
            // The "1 selected" line is plain text; the bar's buttons are what the tree names.
            let nodes = crate::ui::a11y_nodes(window);
            assert!(
                nodes.values().any(|n| {
                    n["aria"]["role"] == "Button" && n["aria"]["label"] == "Deselect All"
                }),
                "selection bar should mount in footer when a page is selected: {nodes:#?}"
            );
        });
    }

    #[gpui::test]
    fn rail_orders_current_page_first_then_visible_reading_order_before_overscan(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 158];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            // Start on page 1 at top of rail: current page 1 first, then strictly ascending
            // reading order (never middle-outward 5, 4, 6, 3, 7...).
            viewer.page = 1;
            let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(900.)));
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            let visible_pages: Vec<u32> =
                viewer.rail.wanted_visible.iter().map(|k| k.page).collect();
            assert!(
                visible_pages.len() >= 5,
                "expected at least 5 visible rows, got {visible_pages:?}"
            );
            let expected: Vec<u32> = (1..=visible_pages.len() as u32).collect();
            assert_eq!(
                visible_pages, expected,
                "current page 1 must be first followed by visible pages in strict reading order"
            );
            assert!(
                viewer
                    .rail
                    .wanted_overscan
                    .iter()
                    .all(|k| !visible_pages.contains(&k.page)),
                "overscan demand must stay separate from visible demand"
            );

            // Jump to page 40 (centred in the rail): page 40 must come FIRST, followed by all
            // remaining visible rows in strictly ascending reading order.
            viewer.page = 40;
            viewer.rail.manual_cooldown_until = None;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            let visible_40: Vec<u32> = viewer.rail.wanted_visible.iter().map(|k| k.page).collect();
            assert_eq!(
                visible_40.first().copied(),
                Some(40),
                "current page 40 must be requested first, got {visible_40:?}"
            );
            let rest = &visible_40[1..];
            assert!(
                rest.windows(2).all(|w| w[0] < w[1]),
                "remaining visible thumbnails must be in strict reading order, got {visible_40:?}"
            );
        });
    }

    #[test]
    fn thumbnail_reveal_batches_within_window_and_falls_back_to_top_to_bottom_prefix() {
        let t0 = Instant::now();

        // Case 1: thumbnails finish out of order within 120 ms -> held and revealed together in 1 step.
        let mut reveal = ThumbnailReveal::default();
        let (show0, wait0) = reveal.resolve(&[(1, false), (2, false), (3, true), (4, false)], t0);
        assert!(
            show0.is_empty(),
            "must hold partial set during 120 ms batch window"
        );
        assert!(wait0.is_some());
        assert_eq!(reveal.visible_reveal_steps(), 0);

        let (show1, wait1) = reveal.resolve(
            &[(1, true), (2, true), (3, true), (4, true)],
            t0 + Duration::from_millis(80),
        );
        assert_eq!(
            show1.len(),
            4,
            "all visible rows reveal together once complete"
        );
        assert!(wait1.is_none());
        assert_eq!(
            reveal.visible_reveal_steps(),
            1,
            "completing within 120 ms must take 1 visible step"
        );

        // Case 2: slow cold load arriving middle-outward (5, 4 & 6, 3 & 7, 2, 1 & 8)
        // after 120 ms reveals strictly top-to-bottom prefix, never middle-outward.
        let mut slow = ThumbnailReveal::default();
        let _ = slow.resolve(
            &[
                (1, false),
                (2, false),
                (3, false),
                (4, true),
                (5, true),
                (6, true),
            ],
            t0,
        );
        // After 120 ms, page 1 is still missing -> nothing from middle pops in yet.
        let (after_deadline, wait_after) = slow.resolve(
            &[
                (1, false),
                (2, false),
                (3, false),
                (4, true),
                (5, true),
                (6, true),
            ],
            t0 + THUMBNAIL_BATCH_REVEAL_WINDOW + Duration::from_millis(5),
        );
        assert!(
            after_deadline.is_empty(),
            "middle pages 4..=6 must not pop in before top page 1"
        );
        assert!(wait_after.is_none());

        // Page 1 and 2 finish -> only contiguous top-to-bottom prefix [1, 2] reveals.
        let (prefix_12, _) = slow.resolve(
            &[
                (1, true),
                (2, true),
                (3, false),
                (4, true),
                (5, true),
                (6, true),
            ],
            t0 + Duration::from_millis(160),
        );
        assert_eq!(prefix_12, HashSet::from([1, 2]));

        // Page 3 finishes -> pages 3, 4, 5, 6 reveal together in one step (total <= 2 steps!).
        let (all_6, _) = slow.resolve(
            &[
                (1, true),
                (2, true),
                (3, true),
                (4, true),
                (5, true),
                (6, true),
            ],
            t0 + Duration::from_millis(200),
        );
        assert_eq!(all_6, HashSet::from([1, 2, 3, 4, 5, 6]));
        assert_eq!(slow.visible_reveal_steps(), 2);
    }

    #[gpui::test]
    fn rail_opening_at_rest_with_preview_cache_reveals_in_one_step(cx: &mut gpui::TestAppContext) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 158];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            // Simulate pre-warmed #2926 preview cache for the first screen around page 1.
            let raw = vec![235u8; 128 * 166 * 4];
            let jpeg: Arc<[u8]> =
                Arc::from(crate::preview_cache::encode_bgra_to_jpeg(&raw, 128, 166).unwrap());
            for p in 1..=12u32 {
                doc.preview_cached_pages.insert(p);
                doc.preview_cached_jpeg_bytes += jpeg.len();
                doc.preview_cached_jpegs.insert(p, Arc::clone(&jpeg));
            }

            let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(900.)));
            viewer.prepare_rail(rail_bounds, 2.0, cx);

            let doc = viewer.document.as_ref().unwrap();
            let visible_ready: Vec<(usize, bool)> = viewer
                .rail
                .items
                .iter()
                .filter(|item| item.visible)
                .map(|item| {
                    let ready = item
                        .key
                        .as_ref()
                        .is_some_and(|key| doc.tiles.thumbnail_image(key).is_some());
                    (item.page, ready)
                })
                .collect();
            assert!(!visible_ready.is_empty());
            assert!(
                visible_ready.iter().all(|&(_, ready)| ready),
                "all visible thumbnails on the first screen must hydrate immediately from preview cache: {visible_ready:?}"
            );

            let (shown, wait) = viewer.rail.reveal.resolve(&visible_ready, Instant::now());
            assert_eq!(shown.len(), visible_ready.len());
            assert!(wait.is_none());
            assert!(
                viewer.rail.reveal.visible_reveal_steps() <= 2,
                "opening sidebar at rest must take <= 2 visible steps, got {}",
                viewer.rail.reveal.visible_reveal_steps()
            );
            assert_eq!(viewer.rail.reveal.visible_reveal_steps(), 1);
        });
    }

    #[gpui::test]
    fn rail_preview_cache_skips_edited_pages_in_memory_and_on_disk(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-edited-cache", cx);
        let hash = format!("{:064x}", 1);
        let cache = Arc::new(
            crate::preview_cache::open_document_with_hash(&dir, &hash, 4, 1_000_000)
                .unwrap()
                .cache,
        );
        let bgra = vec![235; 128 * 166 * 4];
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.preview_cache = Some(cache.clone());
                for page in 1..=4 {
                    let jpeg = cache.write_page_bgra(page, 128, 166, &bgra).unwrap();
                    doc.preview_cached_pages.insert(page);
                    if page <= 2 {
                        doc.preview_cached_jpeg_bytes += jpeg.len();
                        doc.preview_cached_jpegs.insert(page, jpeg);
                    }
                }
                for page in [2, 3] {
                    doc.changed_pages
                        .insert(page, (serde_json::Value::Null, u64::from(page)));
                }
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(272.), px(900.)));
                viewer.prepare_rail(bounds, 1.0, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let tiles = &viewer.document.as_ref().unwrap().tiles;
            for (page, cached) in [(1, true), (2, false), (3, false), (4, true)] {
                let key = viewer.thumbnail_key_for(page - 1, 128).unwrap();
                assert_eq!(
                    tiles.has_exact_or_larger_thumbnail(&key),
                    cached,
                    "page {page}"
                );
            }
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Ticking the last page opens the footer under the grid. The grid scrolls only as far as
    /// that row needs, and keeps its place when the footer leaves.
    #[gpui::test]
    fn the_selection_footer_covers_no_ticked_page_and_moves_nothing_on_leaving(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{layout::PageBox, shell::settings::PreferenceEdit};

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-footer-reveal", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 10];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        // Window bounds of the last page's card and of the grid.
        let last = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let rail = &view.read(cx).rail;
                let item = rail.items.iter().find(|item| item.page == 10).unwrap();
                (item.row_bounds, rail.shown.unwrap())
            })
        };
        for scale in [1.0, 1.25] {
            let index = (0..8)
                .find(|index| {
                    cx.update(|_, cx| {
                        Settings::set_preference(PreferenceEdit::UiScale(*index), cx);
                        cx.global::<Settings>().active.scale() == scale
                    })
                })
                .unwrap();
            cx.update(|_, cx| {
                Settings::set_preference(PreferenceEdit::UiScale(index), cx);
                view.update(cx, |viewer, _| {
                    viewer.rail.selection.clear();
                    viewer.rail.held = 0.0;
                    viewer.rail.scroll = f32::MAX;
                });
            });
            settle(cx);
            let (row, list) = last(cx);
            let check = cx
                .debug_bounds("thumb-check-10")
                .expect("last page tick box bounds");
            cx.simulate_click(check.center(), gpui::Modifiers::none());
            settle(cx);
            let (ticked, shorter) = last(cx);
            assert!(
                shorter.size.height < list.size.height,
                "{scale}: the footer"
            );
            assert!(
                (ticked.bottom() - shorter.bottom()).abs() < px(1.),
                "{scale}: the ticked page ends where the list does: {ticked:?} {shorter:?}"
            );
            assert_eq!(ticked.size, row.size, "{scale}: the card keeps its size");

            let check_after = cx
                .debug_bounds("thumb-check-10")
                .expect("ticked page tick box bounds");
            cx.simulate_click(check_after.center(), gpui::Modifiers::none());
            settle(cx);
            let (unticked, whole) = last(cx);
            assert!(cx.update(|_, cx| view.read(cx).rail.selection.pages.is_empty()));
            assert_eq!(whole.size.height, list.size.height, "{scale}");
            assert_eq!(
                unticked.origin, ticked.origin,
                "{scale}: the list must not jump"
            );

            // Select All and Escape from the keyboard, with the last page current.
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.sidebar_jump(10, cx);
                });
            });
            settle(cx);
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let focus = viewer.tab.sidebar.as_ref().unwrap().focuses.rail.clone();
                    window.focus(&focus, cx);
                    assert_eq!(viewer.page, 10);
                    viewer.rail.held = 0.0;
                    viewer.rail.scroll = f32::MAX;
                    cx.notify();
                });
            });
            settle(cx);
            let (row, _) = last(cx);
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            });
            settle(cx);
            let (selected, shorter) = last(cx);
            assert!(
                selected.bottom() <= shorter.bottom() + px(1.),
                "{scale}: keyboard"
            );
            assert!(cx.update(|_, cx| view.read(cx).rail.selection.pages.len() == 10));
            assert!(selected.origin.y < row.origin.y, "{scale}: keyboard");
            cx.simulate_keystrokes("escape");
            settle(cx);
            assert_eq!(last(cx).0.origin, selected.origin, "{scale}: Escape");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mixed_shape_pages_keep_thumbnail_labels_aligned_and_clear_of_pictures(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{layout::PageBox, shell::settings::PreferenceEdit};

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("rail-mixed-shape-labels", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::SidebarWidth(280.0), cx);
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    PageBox {
                        view_box: [0.0, 0.0, 800.0, 600.0],
                        rotation: 0,
                        user_unit: 1.0,
                    },
                    PageBox {
                        view_box: [0.0, 0.0, 800.0, 600.0],
                        rotation: 0,
                        user_unit: 1.0,
                    },
                    PageBox {
                        view_box: [0.0, 0.0, 800.0, 600.0],
                        rotation: 0,
                        user_unit: 1.0,
                    },
                    PageBox {
                        view_box: [0.0, 0.0, 600.0, 800.0],
                        rotation: 0,
                        user_unit: 1.0,
                    },
                    PageBox {
                        view_box: [0.0, 0.0, 200.0, 800.0],
                        rotation: 0,
                        user_unit: 1.0,
                    },
                ];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        for _ in 0..4 {
            cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
        }
        let (slot_w, wide_bounds, portrait_bounds, narrow_bounds) = cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.rail.columns(), 2);
            assert_eq!(viewer.rail.items.len(), 5);
            let slot_w = viewer.rail.items[0].slot_width;
            for item in &viewer.rail.items {
                assert_eq!(item.slot_width, slot_w);
            }
            let wide = &viewer.rail.items[0];
            let portrait = &viewer.rail.items[3];
            let narrow = &viewer.rail.items[4];
            assert!(
                portrait.bounds.size.width < slot_w - px(5.0),
                "portrait page should be narrower than landscape slot: {:?} vs {:?}",
                portrait.bounds.size.width,
                slot_w
            );
            assert!(
                narrow.bounds.size.width < portrait.bounds.size.width - px(5.0),
                "narrow page should be narrower than portrait page"
            );
            (slot_w, wide.bounds, portrait.bounds, narrow.bounds)
        });
        let label_1 = cx.debug_bounds("thumb-label-1").expect("label 1 bounds");
        let label_3 = cx.debug_bounds("thumb-label-3").expect("label 3 bounds");
        let label_4 = cx.debug_bounds("thumb-label-4").expect("label 4 bounds");
        let label_5 = cx.debug_bounds("thumb-label-5").expect("label 5 bounds");
        // Pages 3 (landscape) and 4 (portrait) share row 1: their numbers sit on the same baseline.
        assert!(
            (label_3.origin.y - label_4.origin.y).abs() < px(0.5),
            "portrait label y ({:?}) must align with landscape label y ({:?}) on the same row",
            label_4.origin.y,
            label_3.origin.y
        );
        // Pages 1 (col 0) and 5 (col 0) share the same column x and label width.
        assert!(
            (label_1.origin.x - label_5.origin.x).abs() < px(0.5)
                && (label_1.size.width - label_4.size.width).abs() < px(0.5)
                && (label_1.size.width - label_5.size.width).abs() < px(0.5),
            "cards must share uniform label width and column alignment: {label_1:?} {label_4:?} {label_5:?}"
        );
        assert!(
            (wide_bounds.size.width - slot_w).abs() < px(0.5),
            "wide page should fill slot width {slot_w:?}, got {:?}",
            wide_bounds.size.width
        );
        for (page, item_bounds, label) in [
            (1usize, wide_bounds, label_1),
            (4usize, portrait_bounds, label_4),
            (5usize, narrow_bounds, label_5),
        ] {
            assert!(
                label.origin.y >= item_bounds.bottom() + px(CELL_LABEL_GAP) - px(0.5),
                "page {page} label ({:?}) overlaps picture bottom edge ({:?})",
                label.origin.y,
                item_bounds.bottom()
            );
        }
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let doc = viewer.document.as_mut().unwrap();
                doc.tiles.lost_in_flight(&mut viewer.ledger);
                doc.tiles.release_hidden(&mut viewer.ledger);
                for item in viewer.rail.items.iter().filter(|item| item.page != 4) {
                    let key = item.key.clone().unwrap();
                    let image = super::super::page_picture(image::RgbaImage::from_pixel(
                        2,
                        2,
                        image::Rgba([235, 235, 235, 255]),
                    ))
                    .unwrap();
                    assert!(
                        doc.tiles
                            .insert_cached_thumbnail(key, image, &mut viewer.ledger)
                    );
                }
            });
            window.refresh();
            let _ = window.draw(cx);
            assert!(!view.read(cx).rail.reveal.last_revealed_visible.contains(&5));
        });
        // Fail the portrait thumbnail 3 times so its retry control renders inside the picture's offset.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let key = viewer.rail.items[3]
                    .key
                    .clone()
                    .expect("portrait thumbnail key");
                let visible: Vec<_> = viewer
                    .rail
                    .items
                    .iter()
                    .filter_map(|item| item.key.clone())
                    .collect();
                let ledger = &mut viewer.ledger;
                let doc = viewer.document.as_mut().unwrap();
                for attempt in 1..=3u64 {
                    doc.tiles.plan_with_rail(
                        Vec::new(),
                        visible.clone(),
                        Vec::new(),
                        Vec::new(),
                        ledger,
                    );
                    assert_eq!(
                        doc.tiles.next_rail_request(500 + attempt, ledger),
                        Some(key.clone())
                    );
                    let _ = doc.tiles.delivered(500 + attempt, false, ledger);
                }
                assert!(doc.tiles.thumbnail_failed(&key));
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let rail = &view.read(cx).rail;
            assert_eq!(rail.reveal.last_revealed_visible, [1, 2, 3, 4, 5]);
            assert_eq!(rail.blank_rows(), 1);
        });
        let retry_4 = cx.debug_bounds("thumb-retry-4").expect("retry 4 bounds");
        assert!(
            retry_4.right() <= portrait_bounds.right() - px(1.5),
            "retry button right ({:?}) must stay inside portrait picture right ({:?})",
            retry_4.right(),
            portrait_bounds.right()
        );
        assert!(
            retry_4.bottom() < label_4.origin.y,
            "retry button ({:?}) must not overlap label below ({:?})",
            retry_4.bottom(),
            label_4.origin.y
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_list_withholds_wrong_turn_thumbnail_and_shows_placeholder(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-wrong-turn", cx);
        let page = PageBox {
            view_box: [0.0, 0.0, 500.0, 800.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let narrow = Bounds::new(point(px(0.), px(0.)), size(px(220.), px(600.)));
        let wide = Bounds::new(point(px(0.), px(0.)), size(px(340.), px(600.)));

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 2];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                doc.tiles.close(&mut viewer.ledger);
                doc.tiles.frame_painted(&mut viewer.ledger);
                doc.tiles.frame_painted(&mut viewer.ledger);
                viewer.rotation = 0;
                viewer.prepare_rail(narrow, 1.0, cx);
                let sent = deliver_rail(viewer, 4);
                assert!(!sent.is_empty());
                let key0 = viewer.rail.items[0].key.clone().unwrap();
                assert_eq!(key0.rotation, 0);
                let doc = viewer.document.as_ref().unwrap();
                assert!(doc.tiles.thumbnail_image(&key0).is_some());

                // Rotate to 90 degrees and hold the reply: must withhold 0-degree image.
                viewer.rotation = 90;
                viewer.prepare_rail(narrow, 1.0, cx);
                let key90 = viewer.rail.items[0].key.clone().unwrap();
                assert_eq!(key90.rotation, 90);
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .tiles
                        .thumbnail_image(&key90)
                        .is_none(),
                    "page list must withhold 0-degree image while 90-degree reply is pending"
                );

                // Rotate to same-size 180 degrees and hold the reply: must also withhold 0-degree image.
                viewer.rotation = 180;
                viewer.prepare_rail(narrow, 1.0, cx);
                let key180 = viewer.rail.items[0].key.clone().unwrap();
                assert_eq!(key180.rotation, 180);
                assert_eq!(key180.raster, key0.raster);
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .tiles
                        .thumbnail_image(&key180)
                        .is_none(),
                    "page list must withhold 0-degree image while same-size 180-degree reply is pending"
                );
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.update(|_, cx| {
            assert!(
                view.read(cx).rail.blank_rows() > 0,
                "page list must draw placeholders while turned replies are pending"
            );
            view.update(cx, |viewer, cx| {
                // Same-turn resize still reuses the retained 0-degree image while waiting.
                viewer.rotation = 0;
                viewer.prepare_rail(wide, 1.0, cx);
                let key0_wide = viewer.rail.items[0].key.clone().unwrap();
                assert_eq!(key0_wide.rotation, 0);
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .tiles
                        .thumbnail_image(&key0_wide)
                        .is_some(),
                    "same-turn resized page-list row must reuse retained 0-degree image"
                );

                // Turning to 180 degrees and delivering the fresh reply displays it.
                viewer.rotation = 180;
                viewer.prepare_rail(narrow, 1.0, cx);
                let key180 = viewer.rail.items[0].key.clone().unwrap();
                let delivered = deliver_rail(viewer, 4);
                assert!(delivered.contains(&key180));
                assert!(
                    viewer
                        .document
                        .as_ref()
                        .unwrap()
                        .tiles
                        .thumbnail_image(&key180)
                        .is_some()
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Multi-column 2D drop targeting resolves left/right halves of each card across rows,
    /// places a vertical drop bar in the gap between tiles without overlapping cards or the
    /// scrollbar, and switches to a horizontal bar in 1-column mode.
    #[gpui::test]
    fn multi_column_drag_drop_targets_and_drop_bar_follow_the_grid(cx: &mut gpui::TestAppContext) {
        use crate::layout::PageBox;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let a4 = PageBox {
                view_box: [0.0, 0.0, 595.0, 842.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![a4; 5];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

            let bounds = Bounds::new(point(px(10.), px(20.)), size(px(256.), px(600.)));
            viewer.prepare_rail(bounds, 1.0, cx);
            assert_eq!(viewer.rail.columns(), 2);
            let layout = viewer.rail.layout;

            let col0_left = viewer.rail.cell_left(0) + 10.0;
            let col0_right = viewer.rail.cell_left(0) + layout.cell_w - 10.0;
            let col1_left = viewer.rail.cell_left(1) + 10.0;
            let col1_right = viewer.rail.cell_left(1) + layout.cell_w - 10.0;
            let row0_mid = viewer.rail.row_top(0) + layout.cell_h / 2.0;
            let row1_mid = viewer.rail.row_top(1) + layout.cell_h / 2.0;
            let row2_mid = viewer.rail.row_top(2) + layout.cell_h / 2.0;

            assert_eq!(
                viewer.rail.drop_target_at(col0_left, row0_mid),
                DropTarget {
                    slot: 0,
                    trailing: false
                }
            );
            assert_eq!(
                viewer.rail.drop_target_at(col0_right, row0_mid),
                DropTarget {
                    slot: 1,
                    trailing: false
                }
            );
            assert_eq!(
                viewer.rail.drop_target_at(col1_left, row0_mid),
                DropTarget {
                    slot: 1,
                    trailing: false
                }
            );
            assert_eq!(
                viewer.rail.drop_target_at(col1_right, row0_mid),
                DropTarget {
                    slot: 2,
                    trailing: true
                }
            );
            assert_eq!(
                viewer.rail.drop_target_at(col0_left, row1_mid),
                DropTarget {
                    slot: 2,
                    trailing: false
                }
            );
            assert_eq!(
                viewer.rail.drop_target_at(col1_left, row2_mid),
                DropTarget {
                    slot: 5,
                    trailing: true
                }
            );

            // Vertical drop bar between columns 0 and 1 sits cleanly in the gap.
            viewer.rail.dropping = Some(DropTarget {
                slot: 1,
                trailing: false,
            });
            let between = viewer.rail.drop_bar_bounds(bounds).expect("between bar");
            assert!(
                between.size.height > between.size.width * 10.0,
                "multi-column drop bar must be vertical: {between:?}"
            );
            assert!(
                between.left() >= viewer.rail.items[0].row_bounds.right()
                    && between.right() <= viewer.rail.items[1].row_bounds.left(),
                "slot 1 bar {between:?} must sit between card 1 ({:?}) and card 2 ({:?})",
                viewer.rail.items[0].row_bounds,
                viewer.rail.items[1].row_bounds
            );

            // Trailing slot 2 sits on row 0 right edge (clear of scrollbar); leading slot 2 sits on row 1 left edge.
            viewer.rail.dropping = Some(DropTarget {
                slot: 2,
                trailing: true,
            });
            let trail = viewer.rail.drop_bar_bounds(bounds).expect("trailing bar");
            assert!(
                trail.left() >= viewer.rail.items[1].row_bounds.right()
                    && trail.right() <= bounds.right() - px(SCROLLBAR_WIDTH),
                "trailing bar {trail:?} must sit right of card 2 and left of scrollbar"
            );
            assert!(
                (trail.top() - viewer.rail.items[1].row_bounds.top()).abs() < px(4.0),
                "trailing slot 2 bar must stay on row 0"
            );

            viewer.rail.dropping = Some(DropTarget {
                slot: 2,
                trailing: false,
            });
            let lead = viewer.rail.drop_bar_bounds(bounds).expect("leading bar");
            assert!(
                lead.right() <= viewer.rail.items[2].row_bounds.left(),
                "leading slot 2 bar {lead:?} must sit left of card 3 ({:?})",
                viewer.rail.items[2].row_bounds
            );
            assert!(
                (lead.top() - viewer.rail.items[2].row_bounds.top()).abs() < px(4.0),
                "leading slot 2 bar must sit on row 1"
            );

            // Narrow panel drops to 1 column and uses a horizontal drop bar.
            let narrow = Bounds::new(point(px(10.), px(20.)), size(px(204.), px(600.)));
            viewer.prepare_rail(narrow, 1.0, cx);
            assert_eq!(viewer.rail.columns(), 1);
            viewer.rail.dropping = Some(DropTarget {
                slot: 1,
                trailing: false,
            });
            let horiz = viewer.rail.drop_bar_bounds(narrow).expect("horizontal bar");
            assert!(
                horiz.size.width > horiz.size.height * 10.0,
                "single-column drop bar must be horizontal: {horiz:?}"
            );
        });
    }

    /// Tick boxes stay hidden at rest when unfocused and nothing is ticked, appear on hover,
    /// keyboard focus, and across all cards once any page is ticked, paint an opaque box, and
    /// keep selected pages visually distinct from the current page.
    #[gpui::test]
    fn tick_boxes_are_opaque_appear_when_needed_and_selected_pages_differ_from_current(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        // Unit truth table for tick-box visibility.
        assert!(!tick_box_shown(true, false, false, false, false));
        assert!(!tick_box_shown(false, false, false, false, false));
        assert!(tick_box_shown(false, false, false, false, true));
        assert!(tick_box_shown(true, false, false, true, false));
        assert!(!tick_box_shown(false, false, false, true, false));
        assert!(tick_box_shown(false, false, true, false, false));
        assert!(tick_box_shown(false, true, true, false, false));

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("rail-tick-and-state-look", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);

        // Opening the Pages panel focuses the rail: keyboard focus reveals the current
        // card's tick box even with the pointer away, while non-current cards stay clean.
        cx.simulate_mouse_move(point(px(1100.), px(700.)), None, gpui::Modifiers::none());
        settle(cx);
        let box1 = cx.debug_bounds("thumb-check-box-1").expect("box 1");
        let box2 = cx.debug_bounds("thumb-check-box-2").expect("box 2");
        let has_box_quad = |window: &Window, target: Bounds<Pixels>, bg: Hsla| {
            let s = target.scale(window.scale_factor());
            window.painted_quads().iter().any(|q| {
                (q.bounds.origin.x - s.origin.x).0.abs() < 1.5
                    && (q.bounds.origin.y - s.origin.y).0.abs() < 1.5
                    && (q.bounds.size.width - s.size.width).0.abs() < 1.5
                    && (q.bounds.size.height - s.size.height).0.abs() < 1.5
                    && q.background == gpui::solid_background(bg)
            })
        };
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            assert!(
                has_box_quad(window, box1, theme.elevated),
                "keyboard focus must reveal the current page's tick box"
            );
            assert!(
                !has_box_quad(window, box2, theme.elevated),
                "non-current unfocused cards stay clean when nothing is ticked"
            );
            window.blur(cx);
        });
        settle(cx);

        // At rest (unfocused, nothing ticked, pointer away), all tick boxes stay hidden.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            assert!(
                !has_box_quad(window, box1, theme.elevated),
                "tick box must stay hidden at rest when unfocused and nothing is ticked"
            );
            assert!(
                !has_box_quad(window, box2, theme.elevated),
                "other tick boxes must also stay hidden at rest"
            );
        });

        // Hovering card 1 reveals its opaque tick box.
        let card1_center = cx.update(|_, cx| view.read(cx).rail.items[0].row_bounds.center());
        cx.simulate_mouse_move(card1_center, None, gpui::Modifiers::none());
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            assert!(
                has_box_quad(window, box1, theme.elevated),
                "hovering a page card must reveal its opaque tick box"
            );
        });

        // Tick page 2 via its tick box (page 1 stays current, page 2 is selected-only).
        let check2 = cx
            .debug_bounds("thumb-check-2")
            .expect("page 2 tick box bounds");
        cx.simulate_click(check2.center(), gpui::Modifiers::none());
        cx.simulate_mouse_move(point(px(1100.), px(700.)), None, gpui::Modifiers::none());
        settle(cx);

        let box1 = cx.debug_bounds("thumb-check-box-1").expect("box 1");
        let box2 = cx.debug_bounds("thumb-check-box-2").expect("box 2");
        let box3 = cx.debug_bounds("thumb-check-box-3").expect("box 3");
        let card1 = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 1);
            assert_eq!(
                viewer
                    .rail
                    .selection
                    .pages
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
                vec![2]
            );
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let scale = window.scale_factor();
            let card1 = viewer.rail.items[0].row_bounds;
            let card2 = viewer.rail.items[1].row_bounds;
            let card3 = viewer.rail.items[2].row_bounds;
            let quads = window.painted_quads();
            let approx = |a: Bounds<gpui::ScaledPixels>, b: Bounds<Pixels>| {
                let s = b.scale(scale);
                (a.origin.x - s.origin.x).0.abs() < 1.5
                    && (a.origin.y - s.origin.y).0.abs() < 1.5
                    && (a.size.width - s.size.width).0.abs() < 1.5
                    && (a.size.height - s.size.height).0.abs() < 1.5
            };
            let card1_has_on_fill = quads.iter().any(|q| {
                approx(q.bounds, card1) && q.background == gpui::solid_background(theme.bar.on)
            });
            let card2_has_on_fill = quads.iter().any(|q| {
                approx(q.bounds, card2) && q.background == gpui::solid_background(theme.bar.on)
            });
            let card2_has_selected_outline = quads.iter().any(|q| {
                approx(q.bounds, card2)
                    && q.border_color == theme.primary
                    && q.border_widths.top >= gpui::ScaledPixels(1.5 * scale)
            });
            let card1_has_selected_outline = quads.iter().any(|q| {
                approx(q.bounds, card1)
                    && q.border_color == theme.primary
                    && q.border_widths.top >= gpui::ScaledPixels(1.5 * scale)
            });
            let card3_has_on_fill = quads.iter().any(|q| {
                approx(q.bounds, card3) && q.background == gpui::solid_background(theme.bar.on)
            });
            assert!(card1_has_on_fill, "current page 1 must carry the 'on' fill");
            assert!(
                !card1_has_selected_outline,
                "unselected current page 1 must not carry the selected outline"
            );
            assert!(
                !card2_has_on_fill,
                "selected-only page 2 must not reuse the current page fill"
            );
            assert!(
                card2_has_selected_outline,
                "selected page 2 must carry the crisp primary outline"
            );
            assert!(!card3_has_on_fill, "plain page 3 must have no 'on' fill");

            // All visible tick boxes (checked and unchecked) must have opaque backgrounds.
            for (page, box_bounds, expected_bg) in [
                (1usize, box1, theme.elevated),
                (2usize, box2, theme.primary),
                (3usize, box3, theme.elevated),
            ] {
                let painted_bg = quads.iter().find(|q| {
                    approx(q.bounds, box_bounds)
                        && q.background == gpui::solid_background(expected_bg)
                });
                assert!(
                    painted_bg.is_some(),
                    "page {page} tick box must paint an opaque background over the page picture"
                );
                assert!(
                    (expected_bg.a - 1.0).abs() < 1e-4,
                    "page {page} tick box fill must be fully opaque"
                );
            }
            card1
        });

        // Pressing Space on the focused Pages grid toggles ticking the current page (now both current & selected).
        cx.update(|window, cx| {
            let focus = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .focuses
                .rail
                .clone();
            window.focus(&focus, cx);
        });
        settle(cx);
        cx.simulate_keystrokes("space");
        settle(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                view.read(cx)
                    .rail
                    .selection
                    .pages
                    .iter()
                    .copied()
                    .collect::<Vec<_>>(),
                vec![1, 2]
            );
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let approx = |a: Bounds<gpui::ScaledPixels>, b: Bounds<Pixels>| {
                let s = b.scale(scale);
                (a.origin.x - s.origin.x).0.abs() < 1.5
                    && (a.origin.y - s.origin.y).0.abs() < 1.5
                    && (a.size.width - s.size.width).0.abs() < 1.5
                    && (a.size.height - s.size.height).0.abs() < 1.5
            };
            assert!(
                quads
                    .iter()
                    .any(|q| approx(q.bounds, card1) && q.background == gpui::solid_background(theme.bar.on))
                    && quads.iter().any(|q| {
                        approx(q.bounds, card1)
                            && q.border_color == theme.primary
                            && q.border_widths.top >= gpui::ScaledPixels(1.5 * scale)
                    }),
                "a page that is both current and selected must show both the 'on' fill and the selected outline"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Multi-column keyboard navigation moves by 1 left/right and by column count up/down,
    /// anchors Shift+F10 on the current card, and keeps the viewed page anchored across
    /// width and column-count changes (both when current is visible and when manually scrolled).
    #[gpui::test]
    fn multi_column_keyboard_navigation_and_scroll_anchor_across_column_changes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        // Pure grid navigation truth table on a 2-column 5-page grid: [1,2], [3,4], [5].
        assert_eq!(grid_arrow_target(1, "right", 2, 5), 2);
        assert_eq!(grid_arrow_target(2, "right", 2, 5), 3);
        assert_eq!(grid_arrow_target(3, "left", 2, 5), 2);
        assert_eq!(grid_arrow_target(1, "down", 2, 5), 3);
        assert_eq!(grid_arrow_target(2, "down", 2, 5), 4);
        assert_eq!(grid_arrow_target(4, "down", 2, 5), 5);
        assert_eq!(grid_arrow_target(5, "down", 2, 5), 5);
        assert_eq!(grid_arrow_target(2, "up", 2, 5), 2);
        assert_eq!(grid_arrow_target(4, "up", 2, 5), 2);
        assert_eq!(grid_arrow_target(5, "up", 2, 5), 3);

        // Live GPUI keyboard test in 2-column mode.
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-grid-keys", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 5];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);
        cx.update(|window, cx| {
            let focus = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .focuses
                .rail
                .clone();
            window.focus(&focus, cx);
        });
        settle(cx);
        assert_eq!(cx.update(|_, cx| view.read(cx).rail.columns()), 2);

        for (key, expected) in [
            ("right", 2usize),
            ("up", 2),
            ("down", 4),
            ("down", 5),
            ("up", 3),
            ("left", 2),
            ("end", 5),
            ("home", 1),
        ] {
            cx.simulate_keystrokes(key);
            settle(cx);
            assert_eq!(
                cx.update(|_, cx| view.read(cx).page),
                expected,
                "key {key} in 2-column grid"
            );
        }

        // Real drag of page 1 onto the right half of page 2 reorders page 1 after page 2.
        let (card1_center, card2_right) = cx.update(|_, cx| {
            let rail = &view.read(cx).rail;
            let c1 = rail.items[0].row_bounds;
            let c2 = rail.items[1].row_bounds;
            (c1.center(), point(c2.right() - px(10.0), c2.center().y))
        });
        cx.simulate_mouse_down(card1_center, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(
            card2_right,
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        settle(cx);
        assert_eq!(
            cx.update(|_, cx| view.read(cx).rail.dropping_slot()),
            Some(2),
            "dragging page 1 to right half of page 2 targets slot 2"
        );
        // Verify the vertical drop bar is actually painted while dragging in 2-column mode.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let scale = window.scale_factor();
            let viewer = view.read(cx);
            let bar = viewer
                .rail
                .drop_bar_bounds(viewer.rail.shown.expect("rail bounds"))
                .expect("drop bar while dragging");
            assert!(
                bar.size.height > bar.size.width * 10.0,
                "live drag drop bar must be vertical in 2-column grid"
            );
            let s = bar.scale(scale);
            let painted = window.painted_quads().iter().any(|q| {
                q.background == gpui::solid_background(theme.primary)
                    && (q.bounds.origin.x - s.origin.x).0.abs() < 1.5
                    && (q.bounds.origin.y - s.origin.y).0.abs() < 1.5
                    && (q.bounds.size.width - s.size.width).0.abs() < 1.5
                    && (q.bounds.size.height - s.size.height).0.abs() < 1.5
            });
            assert!(painted, "vertical drop bar must be painted during drag");
        });
        cx.simulate_mouse_up(card2_right, MouseButton::Left, gpui::Modifiers::none());
        settle(cx);
        assert_eq!(
            cx.update(|_, cx| view.read(cx).rail.dropping_slot()),
            None,
            "releasing finishes the drag"
        );

        // Scroll anchoring across column count transitions (1 -> 2 -> 3 -> 2 -> 1) when manually
        // scrolled away from current page 1.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 100];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.rail.followed = 1;
                let w1 = Bounds::new(point(px(0.), px(0.)), size(px(204.), px(600.)));
                viewer.prepare_rail(w1, 1.0, cx);
                assert_eq!(viewer.rail.columns(), 1);
                // Scroll manually so page 41 (index 40) sits near the top of the panel.
                viewer.rail.scroll = (viewer.rail.page_top(40) - 12.0) as f32;
                viewer.prepare_rail(w1, 1.0, cx);
                let top_before = viewer.rail.page_top(40) - f64::from(viewer.rail.scroll);
                assert!((top_before - 12.0).abs() < 1.0);

                for (width, expected_cols) in [(256.0, 2), (364.0, 3), (256.0, 2), (204.0, 1)] {
                    let b = Bounds::new(point(px(0.), px(0.)), size(px(width), px(600.)));
                    viewer.prepare_rail(b, 1.0, cx);
                    assert_eq!(viewer.rail.columns(), expected_cols);
                    let visible: Vec<usize> = viewer
                        .rail
                        .items
                        .iter()
                        .filter(|item| item.visible)
                        .map(|item| item.page)
                        .collect();
                    assert!(
                        visible.contains(&41),
                        "page 41 must stay visible after switching to {expected_cols} columns (visible: {visible:?})"
                    );
                }
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Hovering anywhere on a page card (not only the 18 px caption strip) reveals its
    /// printed label and bookmark section tooltip, and long printed labels truncate without
    /// clipping off the physical `({page})` suffix.
    #[gpui::test]
    fn whole_card_tooltip_and_non_clipping_printed_page_label(cx: &mut gpui::TestAppContext) {
        use crate::{
            history::metadata::{LabelRange, Metadata},
            layout::PageBox,
            page_labels::PageLabels,
            ui::tooltip::TOOLTIP_DELAY,
        };
        use gpui_component::ActiveTheme as _;
        use serde_json::json;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-card-tooltip", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        cx.update(|_, cx| cx.set_reduce_motion(true));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared
                    .edits
                    .as_mut()
                    .expect("edits")
                    .import_metadata(Metadata {
                        bookmarks: Some(vec![json!({
                            "title": "Chapter 3",
                            "pageIndex": 0,
                            "items": []
                        })]),
                        ..Default::default()
                    });
                cx.notify();
            });
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                doc.labels = PageLabels::from_ranges(
                    &[LabelRange {
                        start_page: 1,
                        style: Some("D".into()),
                        prefix: "Appendix-Section-Long-".into(),
                        start_number: 12,
                    }],
                    4,
                );
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);

        // Printed label truncates while the physical `(1)` suffix keeps its width inside the card.
        let label_b = cx.debug_bounds("thumb-label-1").expect("label 1 bounds");
        let printed_b = cx
            .debug_bounds("thumb-label-printed-1")
            .expect("printed prefix bounds");
        let page_b = cx
            .debug_bounds("thumb-label-page-1")
            .expect("physical page suffix bounds");
        assert!(
            page_b.size.width > px(8.0),
            "physical page suffix must keep visible width: {page_b:?}"
        );
        assert!(
            page_b.right() <= label_b.right() + px(1.0),
            "physical page suffix {page_b:?} must stay inside label {label_b:?}"
        );
        assert!(
            printed_b.right() <= page_b.left() + px(1.0),
            "printed prefix {printed_b:?} must truncate before suffix {page_b:?}"
        );

        let popover_quads = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let popover: gpui::Background = cx.theme().tokens.popover.into();
                window
                    .painted_quads()
                    .iter()
                    .filter(|q| q.background == popover)
                    .count()
            })
        };
        // Pointer away: no tooltip open yet.
        cx.simulate_mouse_move(point(px(1100.), px(700.)), None, gpui::Modifiers::none());
        settle(cx);
        let baseline = popover_quads(cx);

        // Hover the upper picture area of card 1 (well above the 18 px caption strip).
        let picture_point = cx.update(|_, cx| {
            let item = &view.read(cx).rail.items[0];
            let p = item.bounds.center();
            assert!(
                p.y < label_b.top() - px(10.0),
                "probe point {p:?} must lie over the picture above {label_b:?}"
            );
            p
        });
        cx.simulate_mouse_move(picture_point, None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(TOOLTIP_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert!(
            popover_quads(cx) > baseline,
            "hovering the page picture must show the card tooltip"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Dragging a page across other cards must not flash unchecked tick boxes via `group_hover`,
    /// and clicking a tick box while the document viewport has focus must focus the Pages list.
    #[gpui::test]
    fn drag_suppresses_tick_box_hover_and_tick_click_focuses_rail(cx: &mut gpui::TestAppContext) {
        use crate::layout::PageBox;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("rail-drag-hover-focus", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);

        // Start dragging page 1 over card 2: card 2's tick box must stay hidden while dragging.
        let (card1_center, card2_center) = cx.update(|_, cx| {
            let rail = &view.read(cx).rail;
            (
                rail.items[0].row_bounds.center(),
                rail.items[1].row_bounds.center(),
            )
        });
        let box2 = cx.debug_bounds("thumb-check-box-2").expect("box 2");
        cx.simulate_mouse_down(card1_center, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(
            card2_center,
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        settle(cx);
        assert!(
            cx.update(|_, cx| view.read(cx).rail.dropping_slot().is_some()),
            "drag must be active over card 2"
        );
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let s2 = box2.scale(window.scale_factor());
            let flashed = window.painted_quads().iter().any(|q| {
                (q.bounds.origin.x - s2.origin.x).0.abs() < 1.5
                    && (q.bounds.origin.y - s2.origin.y).0.abs() < 1.5
                    && (q.bounds.size.width - s2.size.width).0.abs() < 1.5
                    && (q.bounds.size.height - s2.size.height).0.abs() < 1.5
                    && q.background == gpui::solid_background(theme.elevated)
            });
            assert!(
                !flashed,
                "dragging across card 2 must not flash its unchecked tick box"
            );
        });
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(card2_center, MouseButton::Left, gpui::Modifiers::none());
        settle(cx);

        // Move focus back to the document viewport, then click page 2's tick box:
        // focus must transfer to the Pages rail so Space acts on it immediately.
        cx.update(|window, cx| {
            let doc_focus = view.read(cx).focus.clone();
            window.focus(&doc_focus, cx);
        });
        settle(cx);
        assert!(
            !cx.update(|window, cx| {
                view.read(cx)
                    .tab
                    .sidebar
                    .as_ref()
                    .unwrap()
                    .focuses
                    .rail
                    .is_focused(window)
            }),
            "document viewport should hold focus before clicking tick box"
        );
        let check2 = cx.debug_bounds("thumb-check-2").expect("check 2");
        cx.simulate_click(check2.center(), gpui::Modifiers::none());
        settle(cx);
        assert!(
            cx.update(|window, cx| {
                view.read(cx)
                    .tab
                    .sidebar
                    .as_ref()
                    .unwrap()
                    .focuses
                    .rail
                    .is_focused(window)
            }),
            "clicking a tick box must focus the Pages list"
        );
        cx.simulate_keystrokes("space");
        settle(cx);
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .rail
                    .selection
                    .pages
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
            }),
            vec![1, 2],
            "Space right after clicking a tick box must toggle the current page"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Unchecked tick-box borders meet 3:1 contrast against white paper and elevated fill,
    /// and Windows contrast themes draw current (1 px solid outer) and selected (2 px dashed
    /// inset) outlines distinctly both separately and when combined on the same page.
    #[gpui::test]
    fn high_contrast_distinguishes_current_and_selected_cards_and_tick_border_meets_contrast(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        let contrast_ratio = |a: u32, b: u32| -> f32 {
            let lum = |hex: u32| {
                let [r, g, b, _] = hex.to_be_bytes().map(|c| {
                    let s = f32::from(c) / 255.0;
                    if s <= 0.04045 {
                        s / 12.92
                    } else {
                        ((s + 0.055) / 1.055).powf(2.4)
                    }
                });
                0.2126 * r + 0.7152 * g + 0.0722 * b
            };
            let (la, lb) = (lum(a) + 0.05, lum(b) + 0.05);
            la.max(lb) / la.min(lb)
        };
        assert!(
            contrast_ratio(tokens::LIGHT.text_muted, 0xffffffff) >= 3.0,
            "light unchecked tick-box border must reach 3:1 on white page paper"
        );
        assert!(
            contrast_ratio(tokens::LIGHT.text_muted, tokens::LIGHT.bg_elevated) >= 3.0,
            "light unchecked tick-box border must reach 3:1 against its opaque fill"
        );
        assert!(
            contrast_ratio(tokens::DARK.text_muted, tokens::DARK.bg_elevated) >= 3.0,
            "dark unchecked tick-box border must reach 3:1 against its opaque fill"
        );

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-contrast-states", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 4];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);

        // Tick page 2 so unchecked box 1 is visible; verify its border uses high-contrast `theme.muted`.
        let check2 = cx.debug_bounds("thumb-check-2").expect("check 2");
        cx.simulate_click(check2.center(), gpui::Modifiers::none());
        cx.simulate_mouse_move(point(px(1100.), px(700.)), None, gpui::Modifiers::none());
        settle(cx);
        let box1 = cx.debug_bounds("thumb-check-box-1").expect("box 1");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let s1 = box1.scale(window.scale_factor());
            let has_muted_border = window.painted_quads().iter().any(|q| {
                (q.bounds.origin.x - s1.origin.x).0.abs() < 1.5
                    && (q.bounds.origin.y - s1.origin.y).0.abs() < 1.5
                    && (q.bounds.size.width - s1.size.width).0.abs() < 1.5
                    && (q.bounds.size.height - s1.size.height).0.abs() < 1.5
                    && q.border_color == theme.muted
            });
            assert!(
                has_muted_border,
                "unchecked tick box must draw with high-contrast muted border"
            );
        });

        // Switch to Windows High Contrast (Aquatic) and verify outer solid current frame vs
        // inset dashed selected frame both separately and combined on page 1.
        cx.update(|_, cx| {
            crate::ui::contrast::set(Some(crate::ui::contrast::tests::AQUATIC), cx);
        });
        settle(cx);

        let inspect = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let theme = Theme::new(cx.global::<Settings>().active.dark);
                let scale = window.scale_factor();
                let viewer = view.read(cx);
                let card1 = viewer.rail.items[0].row_bounds;
                let card2 = viewer.rail.items[1].row_bounds;
                let approx = |a: Bounds<gpui::ScaledPixels>, b: Bounds<Pixels>| {
                    let s = b.scale(scale);
                    (a.origin.x - s.origin.x).0.abs() < 1.5
                        && (a.origin.y - s.origin.y).0.abs() < 1.5
                        && (a.size.width - s.size.width).0.abs() < 1.5
                        && (a.size.height - s.size.height).0.abs() < 1.5
                };
                let quads = window.painted_quads();
                let has_outer_solid = |card: Bounds<Pixels>| {
                    quads.iter().any(|q| {
                        approx(q.bounds, card)
                            && q.border_color == theme.primary
                            && q.border_style == gpui::BorderStyle::Solid
                            && q.border_widths.top > gpui::ScaledPixels(0.5 * scale)
                    })
                };
                let has_inset_dashed = |card: Bounds<Pixels>| {
                    quads.iter().any(|q| {
                        approx(q.bounds, card.inset(px(2.0)))
                            && q.border_color == theme.primary
                            && q.border_style == gpui::BorderStyle::Dashed
                            && q.border_widths.top >= gpui::ScaledPixels(1.5 * scale)
                    })
                };
                (
                    has_outer_solid(card1),
                    has_inset_dashed(card1),
                    has_outer_solid(card2),
                    has_inset_dashed(card2),
                )
            })
        };
        let before = inspect(cx);
        cx.simulate_keystrokes("space");
        settle(cx);
        let after = inspect(cx);

        // Restore normal theme before assertions so the thread-local state never leaks on failure.
        cx.update(|_, cx| crate::ui::contrast::set(None, cx));

        assert_eq!(
            before,
            (true, false, false, true),
            "high contrast: current-only card 1 gets outer solid frame, selected-only card 2 gets inset dashed frame"
        );
        assert_eq!(
            after,
            (true, true, false, true),
            "high contrast: current+selected card 1 must keep both outer solid and inner dashed frames"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Pressing Space to tick a page, arrowing to another page, and pressing Shift+Arrow
    /// extends from the page the user moved to instead of jumping backward to the older tick.
    #[gpui::test]
    fn shift_arrow_after_space_and_plain_arrows_extends_from_current_page(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("rail-space-arrow-shift", cx);
        cx.simulate_resize(size(px(1200.), px(760.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..4 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let a4 = PageBox {
                    view_box: [0.0, 0.0, 595.0, 842.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 6];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        settle(cx);
        assert_eq!(cx.update(|_, cx| view.read(cx).rail.columns()), 2);

        cx.simulate_keystrokes("space");
        for _ in 0..3 {
            cx.simulate_keystrokes("right");
        }
        settle(cx);
        assert_eq!(cx.update(|_, cx| view.read(cx).page), 4);
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .rail
                    .selection
                    .pages
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
            }),
            vec![1],
            "plain arrows after Space keep the ticked page while moving the cursor"
        );

        cx.simulate_keystrokes("shift-down");
        settle(cx);
        assert_eq!(
            cx.update(|_, cx| view.read(cx).page),
            6,
            "Shift+Down at page 4 must extend forward to page 6, not jump back to page 3"
        );
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .rail
                    .selection
                    .pages
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
            }),
            vec![4, 5, 6]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
