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
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollEvent, Task, Window,
    canvas, div, fill, hsla, point, prelude::*, px, rgb, rgba, size, svg,
};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

fn rail_inset(window: &Window) -> Pixels {
    window.rem_size() * 0.5
}

/// Rail content padding at top and bottom of the page list.
const RAIL_PADDING: f32 = 8.0;
/// Left inset inside the rail bounds before each page card.
const RAIL_INSET_LEFT: f32 = 5.0;
/// Width reserved on the right edge for the rail scrollbar when overflowing (SB-T8).
pub(super) const SCROLLBAR_WIDTH: f32 = 14.0;
/// Right inset inside the rail bounds, keeping cards clear of the scrollbar hit zone so
/// scrollbar visibility never shifts card sizes.
const RAIL_INSET_RIGHT: f32 = SCROLLBAR_WIDTH + 5.0;
/// Leave a gap between cards for the insertion bar.
pub(super) const ROW_GAP: f32 = 8.0;
/// Minimum card height (at 1x UI scale).
const ROW_MIN_HEIGHT: f32 = 84.0;
/// Width/height of the tick-box click target overlaid on the picture corner.
const CHECKBOX_TARGET_SIZE: f32 = 32.0;
/// Width/height of the visible tick-box square.
const CHECKBOX_BOX_SIZE: f32 = 16.0;
/// Thickness of the drop bar showing where dragged pages land.
const DROP_BAR_THICKNESS: f32 = 3.0;
const MIN_THUMB: f64 = 24.0;
/// The page list keeps room for its smallest row, at 1x interface scale, however tall the
/// footer below it wants to be.
const RAIL_MIN_HEIGHT: f32 = ROW_MIN_HEIGHT + 2.0 * RAIL_PADDING;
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

/// Row anchor kept across a rail resize: its index, spare-height share (or edge fraction),
/// and the `(scroll, page)` it was last applied for.
#[derive(Clone, Copy)]
pub(super) struct ResizeAnchor {
    pub(super) row: usize,
    offset: ResizeOffset,
    pub(super) at: (f32, usize),
}

#[derive(Clone, Copy)]
enum ResizeOffset {
    Above(f64),
    Spare(f64),
    Below(f64),
}

impl ResizeAnchor {
    pub(super) fn capture(row: usize, top: f64, row_h: f64, view_h: f64, page: usize) -> Self {
        let row_h = row_h.max(1.0);
        let spare = view_h - row_h;
        let offset = if top <= 0.0 {
            ResizeOffset::Above(top / row_h)
        } else if spare > 0.0 && top <= spare {
            ResizeOffset::Spare(top / spare)
        } else {
            ResizeOffset::Below((view_h - top) / row_h)
        };
        Self {
            row,
            offset,
            at: (f32::NAN, page),
        }
    }

    pub(super) fn scroll_for(&mut self, top: f64, row_h: f64, view_h: f64, content_h: f64) -> f32 {
        let rel = match self.offset {
            ResizeOffset::Above(f) => f * row_h,
            ResizeOffset::Spare(share) => share * (view_h - row_h).max(0.0),
            ResizeOffset::Below(vis) => (view_h - vis * row_h).max(0.0),
        };
        self.at.0 = (top - rel).clamp(0.0, (content_h - view_h).max(0.0)) as f32;
        self.at.0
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

/// Reserve the scrollbar even without overflow. Showing the footer must not reflow the list.
#[derive(Clone, Copy, Default)]
struct RowLayout {
    row_w: f64,
    row_h: f64,
    gap: f64,
    pad: f64,
    label_h: f64,
    slot_thumb_w: f64,
    slot_thumb_h: f64,
}

impl RowLayout {
    fn compute(rail_width: f64, rail_height: f64, aspect: f64, ui_scale: f32) -> Self {
        let scale = f64::from(ui_scale);
        let available = (rail_width - f64::from(RAIL_INSET_LEFT + RAIL_INSET_RIGHT)).max(1.);
        let gap = (f64::from(ROW_GAP) * scale).round();
        let pad = (6. * scale).round();
        let label_h = (18. * scale).ceil();
        let row_w = available.floor().max(1.);
        let chrome_y = 2. * pad + gap / 2. + label_h;
        let max_thumb_w = (row_w - 2. * pad).max(1.);
        let content_h =
            (rail_height - 2. * f64::from(RAIL_PADDING)).max(f64::from(ROW_MIN_HEIGHT) * scale);
        let max_thumb_h = (content_h - chrome_y).max(1.);
        let aspect = aspect.clamp(MIN_ASPECT_RATIO, DEFAULT_ASPECT_RATIO);
        let slot_thumb_w = max_thumb_w.min(max_thumb_h / aspect).max(1.);
        let slot_thumb_h = (slot_thumb_w * aspect).max(1.);
        let row_h = (chrome_y + slot_thumb_h)
            .ceil()
            .max(f64::from(ROW_MIN_HEIGHT) * scale);
        Self {
            row_w,
            row_h,
            gap,
            pad,
            label_h,
            slot_thumb_w,
            slot_thumb_h,
        }
    }
}

struct DropTarget {
    slot: u32,
    bar: Bounds<Pixels>,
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

impl StretchedPictures<TileKey> {
    pub(super) fn fade_rows<'a>(
        &mut self,
        document: Option<&'a super::Document>,
        items: impl Iterator<Item = (usize, Bounds<Pixels>, Option<&'a TileKey>)>,
        scale_factor: f32,
        cx: &gpui::App,
    ) -> Vec<(f32, StretchedImages)> {
        let Some(document) = document else {
            return Vec::new();
        };
        let rows = items.filter_map(|(page, bounds, key)| {
            let key = key?;
            let (shown, image) = document.tiles.thumbnail_image(key)?;
            let width = f32::from(bounds.size.width) * scale_factor;
            let enlarged = shown.raster != key.raster && width > shown.raster.0 as f32;
            let same = shown.same_picture(key) && !cx.reduce_motion();
            same.then_some((page, (bounds, shown, image, enlarged)))
        });
        self.fade_thumbnails(rows.collect(), cx.background_executor().now())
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
    row_w_quarter_px: u32,
    preview_quarter_px: u32,
    ui_scale_percent: u32,
}

#[derive(Default)]
pub(super) struct Rail {
    /// Scroll offset of the rail, logical pixels.
    scroll: f32,
    /// The page the rail last followed into view.
    followed: usize,
    /// Whether the last layout had the selection footer below the rail.
    bar_shown: bool,
    had_selection: bool,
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
    /// Uniform single-column row geometry (R07.5): one sampled aspect ratio sets the
    /// card size for every page in O(1).
    layout_key: Option<RailLayoutKey>,
    page_count: usize,
    layout: RowLayout,
    content_height: f64,
    resize_anchor: Option<ResizeAnchor>,
    /// A press on a thumbnail: its page and where it started, window logical.
    press: Option<(usize, Point<Pixels>)>,
    /// The card under the pointer.
    hovered: Option<usize>,
    /// Resolve both the bar and the insertion slot from this pointer and the live scroll offset.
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
        self.drag_pointer
            .map(|pointer| self.drop_target(pointer).slot)
    }

    #[cfg(test)]
    pub(super) fn set_thumb_drag_for_test(&mut self, grab: Option<f64>) {
        self.thumb_drag = grab;
    }

    #[cfg(test)]
    pub(super) fn thumb_drag_for_test(&self) -> Option<f64> {
        self.thumb_drag
    }

    pub(super) fn blank_rows(&self) -> usize {
        self.blank_rows
    }

    /// The rail is not shown: it wants no thumbnails.
    pub(super) fn hide(&mut self) {
        self.items.clear();
        self.shown = None;
        self.bar_shown = false;
        self.had_selection = false;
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
        self.auto_scroll_task = None;
        let press = self.press.take();
        let pointer = self.drag_pointer.take();
        let (page, _) = press?;
        let target = self.drop_target(pointer?);
        self.dragged = true;
        Some((page, target.slot))
    }

    /// Ends a held reorder or scrollbar drag; no page moves.
    pub(super) fn cancel_drag(&mut self) {
        self.thumb_drag = None;
        self.finish_reorder();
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

    /// Follows the selection footer in and out of the space below a rail now `height` tall.
    fn settle_footer(&mut self, height: f32, full_height: f64, previous: Option<f32>) {
        let bar = !self.selection.pages.is_empty();
        let ticked = self.ticked.take();
        if bar == self.bar_shown {
            if previous.is_some_and(|previous| previous != height) {
                self.held = 0.0;
            }
            return;
        }
        self.bar_shown = bar;
        self.had_selection |= bar;
        if !bar {
            self.held = self.scroll;
            return;
        }
        self.held = 0.0;
        let Some(index) = ticked
            .and_then(|page| page.checked_sub(1))
            .filter(|index| *index < self.page_count)
        else {
            return;
        };
        let top = self.row_top(index) - f64::from(self.scroll);
        // A page that was out of sight before stays where it is.
        if top >= full_height {
            return;
        }
        let covered = top + self.layout.row_h - f64::from(height);
        self.scroll += covered.min(top).max(0.0) as f32;
    }

    fn stride(&self) -> f64 {
        self.layout.row_h + self.layout.gap
    }

    fn row_top(&self, row: usize) -> f64 {
        f64::from(RAIL_PADDING) + (row as f64) * self.stride()
    }

    fn page_step(&self) -> usize {
        self.shown
            .filter(|_| self.stride() > 0.0)
            .map(|shown| (f64::from(f32::from(shown.size.height)) / self.stride()).floor() as usize)
            .unwrap_or(5)
            .max(1)
    }

    fn bar(&self) -> Option<RailBar> {
        let shown = self.shown?;
        RailBar::new(
            f64::from(f32::from(shown.size.height)),
            self.content_height,
            f64::from(self.scroll),
        )
    }

    /// Horizontal insertion bar between pages under `pointer` and the live scroll offset.
    fn drop_target(&self, pointer: Point<Pixels>) -> DropTarget {
        let layout = self.layout;
        let height = self
            .shown
            .map_or(0., |b| f64::from(f32::from(b.size.height)));
        let limit = (self.content_height - height).max(f64::from(self.held));
        let scroll = f64::from(self.scroll).clamp(0., limit);
        let local = pointer - self.origin;
        let y = f64::from(f32::from(local.y)) + scroll - f64::from(RAIL_PADDING);
        let thickness = f64::from(DROP_BAR_THICKNESS);
        let offset = (layout.gap + thickness) / 2.;
        let slot = (((y + layout.gap / 2.) / self.stride()).round() as usize).min(self.page_count);
        let bar_y = self.row_top(slot) - offset - scroll;
        DropTarget {
            slot: slot as u32,
            bar: Bounds::new(
                self.origin + point(px(RAIL_INSET_LEFT), px(bar_y as f32)),
                size(px(layout.row_w as f32), px(thickness as f32)),
            ),
        }
    }

    /// Half-open page-index range of rows intersecting `[min_y, max_y]` (O(1)).
    fn range_for_band(&self, min_y: f64, max_y: f64) -> std::ops::Range<usize> {
        if self.page_count == 0 || self.layout.row_h <= 0.0 || max_y < f64::from(RAIL_PADDING) {
            return 0..0;
        }
        let stride = self.stride();
        let pad = f64::from(RAIL_PADDING);
        let start = if min_y <= pad + self.layout.row_h {
            0
        } else {
            (((min_y - pad - self.layout.row_h) / stride).ceil().max(0.0) as usize)
                .min(self.page_count)
        };
        let end = ((((max_y - pad) / stride).floor().max(0.0) as usize) + 1).min(self.page_count);
        start..end.max(start)
    }
}

impl Viewer {
    /// Applies a wheel scroll delta to the PDF thumbnail rail using the shared
    /// reader wheel normalization (`wheel::pixel_delta`: 120 px/notch on Linux,
    /// 100 px/notch on Windows, pixel deltas unchanged).
    fn scroll_rail_wheel(&mut self, delta: gpui::ScrollDelta, cx: &gpui::App) {
        let delta = super::wheel::pixel_delta(delta);
        self.rail.scroll -= f32::from(delta.y);
        self.rail
            .note_manual_interaction(cx.background_executor().now());
        self.rested = false;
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

    fn ensure_rail_layout(&mut self, layout: RowLayout, ui_scale: f32) {
        let (doc_id, pages_gen) = self.layout_identity();
        let count = self.pages().len();
        let key = RailLayoutKey {
            document_id: doc_id,
            pages_generation: pages_gen,
            rotation: self.rotation,
            row_w_quarter_px: (layout.row_w * 4.0).round().max(1.0) as u32,
            preview_quarter_px: (layout.slot_thumb_w * 4.0).round().max(1.0) as u32,
            ui_scale_percent: (ui_scale * 100.0).round().max(1.0) as u32,
        };
        if self.rail.layout_key == Some(key) && self.rail.page_count == count {
            return;
        }
        // A width or height change keeps the current page in place, or the page at the top edge
        // when the current page is scrolled out of sight.
        let height = self
            .rail
            .shown
            .map_or(0.0, |shown| f64::from(f32::from(shown.size.height)));
        let old_height = self.rail.layout.row_h;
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
                let top = self.rail.row_top(current) - scroll;
                if top < height && top + old_height > 0.0 {
                    return (current, top);
                }
                let first = (((scroll - f64::from(RAIL_PADDING) + old_height * 0.5)
                    / self.rail.stride())
                .max(0.0) as usize)
                    .min(count - 1);
                (first, self.rail.row_top(first) - scroll)
            })
            .map(|(row, top)| {
                self.rail
                    .resize_anchor
                    .filter(|a| a.at == (self.rail.scroll, self.page))
                    .unwrap_or_else(|| {
                        ResizeAnchor::capture(row, top, old_height, height, self.page)
                    })
            });
        self.rail.page_count = count;
        self.rail.layout = layout;
        self.rail.content_height = if count == 0 {
            0.0
        } else {
            self.rail.row_top(count - 1) + layout.row_h + f64::from(RAIL_PADDING)
        };
        self.rail.resize_anchor = scroll_anchor.map(|mut a| {
            let top = self.rail.row_top(a.row);
            self.rail.scroll = a.scroll_for(top, layout.row_h, height, self.rail.content_height);
            a
        });
        self.rail.layout_key = Some(key);
    }

    pub(super) fn thumbnail_requests<T>(
        &self,
        scroll: f64,
        height: f64,
        bucket: u32,
        range: impl Fn(f64, f64) -> std::ops::Range<usize>,
        mut mount: impl FnMut(&mut Vec<T>, usize, Option<u32>) -> Option<(bool, u64, TileKey)>,
    ) -> (Vec<T>, Vec<TileKey>, Vec<TileKey>) {
        let policy = self.ledger.policy();
        let band = |px| range(scroll - f64::from(px), scroll + height + f64::from(px));
        let render = band(policy.thumbnail_render_overscan_px);
        let mut visible = Vec::new();
        let mut overscan = Vec::new();
        let rows = band(policy.thumbnail_virtual_overscan_px);
        let mut items = Vec::with_capacity(rows.len());
        for index in rows {
            if let Some((shown, priority, key)) =
                mount(&mut items, index, render.contains(&index).then_some(bucket))
            {
                let queue = if shown { &mut visible } else { &mut overscan };
                queue.push((priority, key));
            }
        }
        // Stable sorting preserves reading order for ties.
        let sorted = |mut queue: Vec<(u64, TileKey)>| {
            queue.sort_by_key(|(priority, _)| *priority);
            queue.into_iter().map(|(_, key)| key).collect()
        };
        (items, sorted(visible), sorted(overscan))
    }

    pub(super) fn thumbnail_key_for(&self, index: usize, bucket_w: u32) -> Option<TileKey> {
        self.rotated_thumbnail_key(index, bucket_w, self.rotation)
    }

    pub(super) fn rotated_thumbnail_key(
        &self,
        index: usize,
        bucket_w: u32,
        rotation: u16,
    ) -> Option<TileKey> {
        let page_box = self.pages().get(index)?;
        let (turned_w, turned_h) = page_box.turned_size(rotation);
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
            rotation: (page_box.rotation + rotation) % 360,
            part: None,
        };
        let full = [0, 0, i64::from(pixel_w), i64::from(pixel_h)];
        let single_tile = pixel_w.max(pixel_h).max(self.options.tile);
        tiles::grid(pixel_w, pixel_h, full, single_tile)
            .first()
            .and_then(|rect| self.key(&placed, *rect))
            .map(|key| TileKey {
                exact_placement: false,
                ..key
            })
    }

    /// A closed list asks for its first screen as ordinary, expendable overscan.
    pub(super) fn warm_closed_rail(&mut self, window: &Window, cx: &gpui::App) {
        self.rail.wanted_overscan.clear();
        if self.rested && self.warming_rail() && self.can_schedule_preview_warm(cx) {
            self.plan_first_screen(window, cx);
        }
    }

    fn plan_first_screen(&mut self, window: &Window, cx: &gpui::App) {
        if self
            .engine_asks(cx)
            .idle
            .is_none_or(|idle| idle < crate::preview_cache::SIDEBAR_PREWARM_DELAY)
        {
            return;
        }
        let width = f64::from(f32::from(
            self.sidebar_place(self.pane, 1, window, cx).width - rail_inset(window) * 2.,
        ));
        let height = f64::from(f32::from(self.pane.height));
        let scale = cx.global::<Settings>().active.scale();
        let layout = RowLayout::compute(width, height, self.sample_rail_aspect_ratio(), scale);
        let bucket = raster_width_bucket(layout.slot_thumb_w, f64::from(self.scale_factor));
        let rail = Rail {
            layout,
            page_count: self.pages().len(),
            ..Rail::default()
        };
        let mut top = f64::from(self.rail.scroll);
        if self.rail.followed != self.page {
            let content =
                rail.row_top(rail.page_count - 1) + layout.row_h + f64::from(RAIL_PADDING);
            top = resolve_reveal_scroll_top(
                top,
                height,
                content,
                rail.row_top(self.page - 1),
                layout.row_h,
            )
            .unwrap_or(top);
        }
        let mut keys: Vec<_> = rail
            .range_for_band(top, top + height)
            .filter_map(|index| self.thumbnail_key_for(index, bucket))
            .collect();
        keys.sort_by_key(|key| key.page as usize != self.page);
        self.rail.wanted_overscan = keys;
    }

    /// Lays out the virtualized single-column page list in `bounds` with tier-derived
    /// virtual and render overscan, reading-order demand, and SB-T6 auto-follow.
    /// Returns whether the mounted items changed since the last layout.
    #[cfg(test)]
    pub(super) fn prepare_rail(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        self.prepare_rail_in_slot(bounds, None, scale_factor, cx)
    }

    fn prepare_rail_in_slot(
        &mut self,
        bounds: Bounds<Pixels>,
        slot_height: Option<f64>,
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
        // The selection footer takes space from the rail without changing row height.
        let full_h = slot_height.unwrap_or(rail_h).max(rail_h);
        let ui_scale = cx.global::<Settings>().active.scale();
        let aspect = self.sample_rail_aspect_ratio();
        let layout = RowLayout::compute(rail_w, full_h, aspect, ui_scale);
        let prev_layout_key = self.rail.layout_key;
        self.ensure_rail_layout(layout, ui_scale);
        if prev_layout_key != self.rail.layout_key {
            self.rail.held = 0.0;
        }
        self.rail
            .settle_footer(f32::from(bounds.size.height), full_h, previous);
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
        let now = cx.background_executor().now();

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
            } else if !self.wheel.motion(now).moving {
                let page_idx = self.page.wrapping_sub(1);
                if page_idx < self.rail.page_count
                    && let Some(next_scroll) = resolve_reveal_scroll_top(
                        f64::from(self.rail.scroll),
                        visible,
                        content,
                        self.rail.row_top(page_idx),
                        layout.row_h,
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
        let total_h = layout.row_h;
        let slot_w = layout.slot_thumb_w;
        let slot_h = layout.slot_thumb_h;
        let left = f64::from(RAIL_INSET_LEFT);
        let (items, wanted_visible, wanted_overscan) = self.thumbnail_requests(
            scroll,
            visible,
            request_bucket_w,
            |lo, hi| self.rail.range_for_band(lo, hi),
            |items, index, bucket| {
                let page_box = self.pages().get(index)?;
                let (pw, ph) = page_box.turned_size(self.rotation);
                if pw <= 0.0 || ph <= 0.0 {
                    return None;
                }
                let top = self.rail.row_top(index);
                let is_visible = top + total_h >= scroll && top <= scroll + visible;
                let key = bucket.and_then(|w| self.thumbnail_key_for(index, w));
                let card_y = top - scroll;
                // Fit each page inside the uniform picture frame preserving aspect ratio,
                // centred horizontally within the full row.
                let contain = (slot_w / pw).min(slot_h / ph);
                let thumb_w = (pw * contain).max(1.0);
                let thumb_h = (ph * contain).max(1.0);
                let thumb_offset_x = ((layout.row_w - thumb_w) / 2.0).max(0.0);
                let thumb_offset_y = layout.pad + ((slot_h - thumb_h) / 2.0).max(0.0);
                let row_bounds = Bounds::new(
                    point(
                        bounds.origin.x + px(left as f32),
                        bounds.origin.y + px(card_y as f32),
                    ),
                    size(px(layout.row_w as f32), px(total_h as f32)),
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
                    key: key.clone(),
                });
                let priority = if is_visible {
                    u64::from(index + 1 != self.page)
                } else if resizing {
                    return None;
                } else {
                    let gap = (scroll - (top + total_h)).max(top - (scroll + visible));
                    (gap * 100.).round() as u64
                };
                Some((is_visible, priority, key?))
            },
        );

        // Hydrate visible thumbnails from the #2926 preview cache on Frame 1 so a
        // sidebar opened at rest paints the pre-warmed first screen immediately.
        let bare = items.iter().filter(|item| {
            item.visible
                && item.key.as_ref().is_some_and(|key| {
                    (self.document.as_ref())
                        .is_some_and(|doc| doc.tiles.thumbnail_image(key).is_none())
                })
        });
        let bare: Vec<usize> = bare.map(|item| item.page).collect();
        let hydrated = self.hydrate_previews(bare, cx);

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

    /// Brings the small pictures of `pages` from the preview cache into the tiles, for the page
    /// list and for a sheet that would be white. Returns whether one is there now.
    pub(super) fn hydrate_previews(&mut self, pages: Vec<usize>, cx: &mut Context<Self>) -> bool {
        let mut ram_decodes: Vec<(u32, TileKey, Arc<[u8]>)> = Vec::new();
        let mut disk_loads: Vec<(u64, u32, TileKey, Arc<crate::preview_cache::DocCache>)> =
            Vec::new();
        if let Some(document) = self.document.as_ref()
            && self.rotation == 0
        {
            for page in pages {
                let page_num = page as u32;
                if document.changed_pages.contains_key(&page_num) {
                    continue;
                }
                let Some(disk_key) =
                    self.thumbnail_key_for(page - 1, crate::preview_cache::PREVIEW_WIDTH_PX)
                else {
                    continue;
                };
                if let Some(jpeg) = document.preview_cached_jpegs.get(&page_num) {
                    ram_decodes.push((page_num, disk_key, Arc::clone(jpeg)));
                } else if let Some(cache) = document.preview_cache.as_ref()
                    && document.preview_cached_pages.contains(&page_num)
                {
                    let needed = document
                        .preview_refused_bytes
                        .get(&page_num)
                        .copied()
                        .or_else(|| {
                            document
                                .pages
                                .get(page - 1)
                                .copied()
                                .and_then(super::idle_preview_bytes)
                        })
                        .unwrap_or_else(|| disk_key.bytes());
                    if !document.tiles.has_exact_or_larger_thumbnail(&disk_key)
                        && self.ledger.can_reserve(needed)
                    {
                        disk_loads.push((document.id, page_num, disk_key, Arc::clone(cache)));
                    }
                }
            }
        }
        let mut hydrated = false;
        if !ram_decodes.is_empty()
            && let Some(document) = self.document.as_mut()
        {
            for (page_num, disk_key, jpeg) in ram_decodes {
                let Some((w, h)) = crate::preview_cache::jpeg_dimensions(&jpeg) else {
                    if let Some(removed) = document.preview_cached_jpegs.remove(&page_num) {
                        document.preview_cached_jpeg_bytes = document
                            .preview_cached_jpeg_bytes
                            .saturating_sub(removed.len());
                    }
                    continue;
                };
                let key = TileKey {
                    raster: (w, h),
                    rect: [0, 0, w, h],
                    ..disk_key
                };
                if document.tiles.has_exact_or_larger_thumbnail(&key)
                    || !self.ledger.can_reserve(key.bytes())
                {
                    continue;
                }
                #[cfg(test)]
                self.preview_ram_decodes
                    .set(self.preview_ram_decodes.get() + 1);
                let Some((dw, dh, bgra)) = crate::preview_cache::decode_jpeg_to_bgra(&jpeg) else {
                    if let Some(removed) = document.preview_cached_jpegs.remove(&page_num) {
                        document.preview_cached_jpeg_bytes = document
                            .preview_cached_jpeg_bytes
                            .saturating_sub(removed.len());
                    }
                    continue;
                };
                let key = TileKey {
                    raster: (dw, dh),
                    rect: [0, 0, dw, dh],
                    ..key
                };
                let Some(buffer) = image::RgbaImage::from_raw(dw, dh, bgra) else {
                    continue;
                };
                let Some(img) = super::page_picture(buffer) else {
                    continue;
                };
                if document
                    .tiles
                    .insert_cached_thumbnail(key, img, &mut self.ledger)
                {
                    document.preview_refused_bytes.remove(&page_num);
                    hydrated = true;
                }
            }
        }
        for (doc_id, page_num, disk_key, cache) in disk_loads {
            self.load_cached_disk_preview(doc_id, page_num, disk_key, cache, cx);
        }
        hydrated
    }

    /// The stretched pictures to paint over the sharp ones that replaced them, with opacity.
    fn fade_rail(&mut self, scale_factor: f32, cx: &gpui::App) -> Vec<(f32, StretchedImages)> {
        let rail = &mut self.rail;
        let items = rail
            .items
            .iter()
            .filter(|i| i.visible)
            .map(|i| (i.page, i.bounds, i.key.as_ref()));
        rail.stretched
            .fade_rows(self.document.as_ref(), items, scale_factor, cx)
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
            .drag_pointer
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
        let (Some(pointer), Some(shown)) = (self.rail.drag_pointer, self.rail.shown) else {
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
        self.rail
            .note_manual_interaction(cx.background_executor().now());
        self.rested = false;
        cx.notify();
        true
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
                .items
                .iter()
                .find(|item| item.page == page && item.visible)
                .and_then(|item| {
                    self.rail
                        .shown
                        .map(|bounds| item.row_bounds.intersect(&bounds).center())
                })
                .or_else(|| self.rail.shown.map(|bounds| bounds.center()))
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
            && (self.rail.drag_pointer.is_some() || !self.rail.selection.pages.is_empty())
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
        use super::pages::{RailKey::*, rail_key};
        let page = self.page.clamp(1, count);
        let target = match rail_key(key, m) {
            Some(Move(_)) if key == "pagedown" => (page + self.rail.page_step()).min(count),
            Some(Move(_)) if key == "pageup" => page.saturating_sub(self.rail.page_step()).max(1),
            Some(Move(delta)) => page.saturating_add_signed(delta).clamp(1, count),
            Some(First) => 1,
            Some(Last) => count,
            Some(Extend(forward)) => {
                let end = self.rail.selection.extend(page, forward, count);
                self.rail.ticked = Some(end);
                self.rested = false;
                self.sidebar_jump(end, cx);
                cx.stop_propagation();
                return;
            }
            Some(Toggle) => {
                self.rail.selection.toggle(page);
                self.rail.ticked = Some(page);
                self.rested = false;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            None => return,
        };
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

    fn selection_bar_element(
        &self,
        column: crate::ui::panel::Column,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let selected_count = self.rail.selection.pages.len();
        let active = &cx.global::<Settings>().active;
        let strings = &active.strings;
        let selected_label = strings.count("pageOps.pagesSelected", selected_count);
        if selected_count == 0 {
            return self.rail.had_selection.then(|| {
                div()
                    .id("page-selection-status")
                    .message(Voice::Status, selected_label)
                    .into_any_element()
            });
        }
        let dark = active.dark;
        let theme = Theme::new(dark);
        let scale = active.scale();
        let focus = self.visual_focus_state(window, cx);

        let deselect_label = strings.text("pageOps.deselect").to_owned();
        let rotate_ccw_label = strings.text("pageOps.rotateCcw").to_owned();
        let rotate_cw_label = strings.text("pageOps.rotateCw").to_owned();
        let extract_label = strings.text("pageOps.extractPages").to_owned();
        let export_label = strings.text("pageOps.exportPages").to_owned();
        let delete_label = strings.text("pageOps.deletePages").to_owned();

        let action_btn =
            |id: &'static str, label: String, icon: &'static str, danger: bool, action: Action| {
                let state = action.state(focus);
                let fg = if !state.enabled {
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
                    .disabled(!state.enabled)
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.dispatch(
                            action,
                            crate::shell::commands::Origin::Toolbar,
                            state.target,
                            window,
                            cx,
                        );
                    }))
            };

        Some(
            column
                .element()
                .max_w_full()
                .id("page-selection-bar")
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .gap(px(tokens::SPACE_3XS * scale))
                .pt(px(tokens::SPACE_SM * scale))
                .pb(px(tokens::SPACE_3XL * scale))
                .mb_2()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.bar.on)
                .text_size(ui::font_px(cx, tokens::FONT_SIZE_SM))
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
                                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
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

    #[cfg(test)]
    pub(crate) fn rail_followed_for_test(&self) -> usize {
        self.rail.followed
    }

    #[cfg(test)]
    pub(crate) fn current_card_visible_for_test(&self) -> bool {
        self.rail.shown.is_some_and(|panel| {
            self.rail.items.iter().any(|item| {
                item.page == self.page
                    && panel.contains(&item.row_bounds.origin)
                    && panel.contains(&item.row_bounds.bottom_right())
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn rail_scroll_for_test(&self) -> f32 {
        self.rail.scroll
    }

    /// The thumbnails of the open document, as the sidebar's page list.
    pub(super) fn rail_element(
        &mut self,
        column: crate::ui::panel::Column,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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
        let selection_bar = self.selection_bar_element(column, window, cx);
        // Only the mounted cards need a drag style, even with the entire book selected.
        let drag = self
            .rail
            .drag_pointer
            .and(self.rail.press)
            .map(|(page, _)| (page, self.rail.selection.pages.contains(&page)));
        let dragged = move |page, selected| {
            drag.is_some_and(|(source, group)| source == page || (group && selected))
        };

        let row_focus = focus.clone();
        let rows = move |viewer: &Viewer,
                         window: &Window,
                         cx: &mut Context<Viewer>|
              -> Vec<AnyElement> {
            let Some(document) = viewer.document.as_ref() else {
                return Vec::new();
            };
            let layout = viewer.rail.layout;
            let any_selected = !viewer.rail.selection.pages.is_empty();
            let rail_focused = row_focus.is_focused(window);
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
                    let number = if printed_label.is_some() {
                        format!("({page})")
                    } else {
                        page.to_string()
                    };
                    let printed_detail = printed_label
                        .as_deref()
                        .map(|printed| page_label_tpl.replace("{label}", printed));
                    let section_detail = viewer.rail_section_title(page);
                    let accessible_page = format!("{page_word} {page}");
                    let name = match &printed_detail {
                        Some(detail) => format!("{accessible_page}, {detail}"),
                        None => accessible_page,
                    };
                    let mut desc_parts: Vec<&str> = Vec::new();
                    if let Some(section) = section_detail {
                        desc_parts.push(section);
                    }
                    if is_opening {
                        desc_parts.push(opening_badge_label.as_str());
                    }
                    if is_selected {
                        desc_parts.push(selected_word.as_str());
                    }
                    let description = desc_parts.join(", ");
                    let label_tooltip = match (printed_detail, section_detail) {
                        (Some(printed), Some(section)) => Some(format!("{printed} - {section}")),
                        (Some(printed), None) => Some(printed),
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
                    let show_check = any_selected
                        || (is_current && rail_focused)
                        || (viewer.rail.hovered == Some(page) && drag.is_none());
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
                        .p(px(layout.pad as f32))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(layout.gap as f32 / 2.))
                        .map(crate::ui::navigation_cursor)
                        .when(dragged(page, is_selected), |row| {
                            row.opacity(DRAG_SOURCE_OPACITY)
                        })
                        .when(drag.is_none(), |row| {
                            // Drawn under the picture, with the rest of the card's fill; also
                            // gate hover and card tooltip so drags never flash tick boxes.
                            row.when_some(label_tooltip, |row, tip| row.app_tooltip(tip, ""))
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
                                        .when(!show_check, |el| el.opacity(0.0))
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
                                            .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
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
                        .child(
                            div()
                                .id(("thumb-label", page))
                                .debug_selector(move || format!("thumb-label-{page}"))
                                .w_full()
                                .h(px(layout.label_h as f32))
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(2.0 * ui_scale))
                                .text_size(px(tokens::TEXT_SIZE_META * ui_scale))
                                .line_height(px(layout.label_h as f32))
                                .font_weight(if is_current {
                                    gpui::FontWeight::BOLD
                                } else {
                                    gpui::FontWeight::MEDIUM
                                })
                                .text_color(if is_current {
                                    theme.bar.on_ink
                                } else {
                                    theme.text
                                })
                                .when_some(printed_label, |row, printed| {
                                    row.child(div().min_w_0().truncate().child(printed))
                                })
                                .child(div().flex_none().whitespace_nowrap().child(number)),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let slot_height = std::rc::Rc::new(std::cell::Cell::new(None::<f32>));
        let measure_slot = {
            let slot_height = slot_height.clone();
            canvas(
                move |bounds, _, _| {
                    slot_height.set(Some(f32::from(bounds.size.height)));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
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
            // ED-31 / SB-T9. The window behind opens dropped files as tabs, so none reach it from here.
            .on_drop(
                cx.listener(|viewer, paths: &gpui::ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    let slot = viewer.rail.drop_target(window.mouse_position()).slot;
                    viewer.insert_files_at(
                        slot,
                        paths.paths().to_vec(),
                        viewer.shown_generation(),
                        window,
                        cx,
                    );
                }),
            )
            .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                viewer.scroll_rail_wheel(event.delta, cx);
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
                    viewer
                        .rail
                        .note_manual_interaction(cx.background_executor().now());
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
                        viewer
                            .rail
                            .note_manual_interaction(cx.background_executor().now());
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
                if viewer.rail.drag_pointer.is_none()
                    && f32::from(moved.x).hypot(f32::from(moved.y)) < DRAG_START
                {
                    return;
                }
                viewer.rail.drag_pointer = Some(event.position);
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
                        let slot_height = slot_height.clone();
                        move |bounds, window, cx| {
                            let scale_factor = window.scale_factor();
                            let full_height = slot_height.get().map(f64::from);
                            let changed = entity.update(cx, |viewer, cx| {
                                let changed = viewer.prepare_rail_in_slot(
                                    bounds,
                                    full_height,
                                    scale_factor,
                                    cx,
                                );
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
                        let dropping = viewer.rail.drag_pointer;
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
                            if dragged(item.page, is_selected) {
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
                        let drop_bar = dropping.map(|pointer| viewer.rail.drop_target(pointer).bar);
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
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(measure_slot)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .px(rail_inset(window))
                        .child(rail),
                )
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
    fn row_layout_grows_with_width_and_caps_at_visible_height() {
        for (width, height, aspect, scale) in [
            (146., 600., 792. / 612., 1.),
            (256., 600., 792. / 612., 1.),
            (400., 600., 792. / 612., 1.),
            (800., 600., 792. / 612., 1.),
            (256., 600., 0.5, 1.),
            (800., 600., 0.5, 1.),
            (259., 600., 1.41, 1.25),
            (24., 600., 1.41, 1.25),
        ] {
            let layout = RowLayout::compute(width, height, aspect, scale);
            assert!(layout.slot_thumb_w <= layout.row_w, "{width} at {scale}");
            assert!(
                layout.row_h <= (height - 2. * f64::from(RAIL_PADDING)).ceil() + 1.,
                "{width}x{height} aspect {aspect}: row_h {} exceeds visible list",
                layout.row_h
            );
        }
        // Portrait A4 grows smoothly with width until capped by the visible list height.
        let mut prev_w = 0.0f64;
        for width in (146..=800).step_by(8) {
            let layout = RowLayout::compute(width as f64, 600., 842. / 595., 1.);
            assert!(
                layout.slot_thumb_w >= prev_w,
                "width {width} shrunk from {prev_w} to {}",
                layout.slot_thumb_w
            );
            prev_w = layout.slot_thumb_w;
        }
        let wide = RowLayout::compute(800., 600., 842. / 595., 1.);
        assert!(
            wide.slot_thumb_w < wide.row_w - 2. * wide.pad,
            "800 px portrait panel should hit the visible-height cap"
        );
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
        let (dir, view, cx) = super::super::tab::tests::editable_tab("rail-cooldown", cx);
        let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(600.)));
        view.update(cx, |viewer, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 21_601];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);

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
            viewer
                .rail
                .note_manual_interaction(cx.background_executor().now());
            viewer.page = 10;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert!(
                (viewer.rail.scroll - 50_000.0).abs() < 1.0,
                "manual cooldown must stop auto-follow from yanking rail back"
            );
        });
        // After cooldown expires, jumping to a distant page centres it.
        cx.executor().advance_clock(AUTO_FOLLOW_COOLDOWN);
        view.update(cx, |viewer, cx| {
            viewer.page = 500;
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            let top500 = viewer.rail.row_top(499);
            let h500 = viewer.rail.layout.row_h;
            let mid500 = top500 + h500 / 2.0;
            let rail_mid = f64::from(viewer.rail.scroll) + 300.0;
            assert!(
                (mid500 - rail_mid).abs() < 4.0,
                "distant page 500 should be centred in rail (page mid {mid500}, rail mid {rail_mid})"
            );

            let rail = &viewer.rail;
            let card = rail.items.iter().find(|i| i.page == 500).unwrap().row_bounds;
            let before = rail.drop_target(card.origin);
            let after = rail.drop_target(card.bottom_right());
            assert_eq!((before.slot, after.slot), (499, 500));
            assert!(before.bar.bottom() <= card.top() && after.bar.top() >= card.bottom());
        });
        let _ = std::fs::remove_dir_all(dir);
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

            let row_h = viewer.rail.layout.row_h;
            assert!(
                row_h < 500.0,
                "uniform row height must match ordinary pages, not 830px tall insert (got {row_h})"
            );
            let row0_top = viewer.rail.row_top(0);
            let row1_top = viewer.rail.row_top(1);
            let row2_top = viewer.rail.row_top(2);
            assert!((row2_top - row1_top - (row1_top - row0_top)).abs() < 1e-6);
            // Every visible card sits in one column with identical height, while page 3 fits in the slot.
            let left = viewer.rail.items[0].row_bounds.left();
            for pair in viewer.rail.items.windows(2) {
                assert_eq!(pair[0].row_bounds.left(), left);
                assert_eq!(pair[1].row_bounds.left(), left);
                assert!(pair[1].row_bounds.top() > pair[0].row_bounds.bottom());
            }
            for item in &viewer.rail.items {
                assert!((f64::from(f32::from(item.row_bounds.size.height)) - row_h).abs() < 1.0);
                assert!(
                    f64::from(f32::from(item.bounds.size.height))
                        <= viewer.rail.layout.slot_thumb_h + 1.0
                );
            }
            // Band covering 4 strides covers at least 4 pages, not collapsed by p3.
            let stride = viewer.rail.stride();
            let band = viewer.rail.range_for_band(stride, stride * 4.5);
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
    fn space_toggles_separate_pages_and_speaks_the_count(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = pages_tab("rail-space", cx);
        cx.simulate_accessibility_activation();
        for (keys, pages) in [
            ("down space", vec![2]),
            ("end space", vec![2, 5]),
            ("space", vec![2]),
            ("home down space", vec![]),
        ] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                assert!(
                    viewer
                        .rail
                        .selection
                        .pages
                        .iter()
                        .copied()
                        .eq(pages.iter().copied())
                );
                let label = cx
                    .global::<Settings>()
                    .active
                    .strings
                    .count("pageOps.pagesSelected", pages.len());
                assert!(
                    crate::ui::a11y_nodes(window)
                        .values()
                        .any(|node| node["aria"]["role"] == "Status"
                            && node["aria"]["value"] == label)
                );
            });
        }
        let _ = std::fs::remove_dir_all(dir);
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
        for (key, pages) in [
            ("shift-down", vec![3, 4]),
            ("shift-down", vec![3, 4, 5]),
            ("shift-up", vec![3, 4]),
            ("shift-up", vec![3]),
            ("shift-up", vec![2, 3]),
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

    /// The grip takes the free strip beside the page list up to its scrollbar, and not the bar.
    #[gpui::test]
    fn the_sidebar_edge_is_caught_up_to_the_scrollbar_of_the_page_list(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("rail-edge", cx);
        cx.simulate_resize(size(px(1200.0), px(700.0)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
            window.draw(cx).clear(cx);
        });
        let (id, rail) = cx.read(|cx| {
            let viewer = view.read(cx);
            (viewer.sidebar_sash_id(), viewer.rail.shown.expect("rail"))
        });
        let line = cx
            .read(|cx| crate::ui::sash::painted_sash(id.clone(), cx).unwrap())
            .line;
        for (x, caught) in [
            (rail.right() - px(0.5), false),
            (rail.right() + px(0.5), true),
            (line.left() - px(0.5), true),
            (line.right() + px(7.5), true),
            (line.right() + px(8.5), false),
        ] {
            let at = point(x, rail.center().y);
            cx.simulate_mouse_down(at, MouseButton::Left, gpui::Modifiers::none());
            let held = cx.read(|cx| crate::ui::Sash::is_dragging(id.clone(), cx));
            assert_eq!(
                held,
                caught,
                "{x:?}, list to {:?}, line {line:?}",
                rail.right()
            );
            cx.simulate_mouse_up(at, MouseButton::Left, gpui::Modifiers::none());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The moving sidebar edge keeps one column from 146 to 800 px and back, grows the picture
    /// smoothly until height-capped then centres it, asks for sharper pictures in a few steps
    /// ahead of the shown width, never requests overscan during drag, and keeps the current page
    /// in its place.
    #[gpui::test]
    fn a_sash_drag_keeps_visible_thumbnails_sharp_in_a_few_steps(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            viewer.set_pane(size(px(1200.), px(700.)));
            rail_of_300_at_page_40(viewer);
            let bounds_for = |w: f32| Bounds::new(point(px(0.), px(100.)), size(px(w), px(600.)));
            let current = |viewer: &Viewer| {
                let item = viewer.rail.items.iter().find(|item| item.page == 40);
                item.unwrap().clone()
            };
            viewer.prepare_rail(bounds_for(146.0), 2.0, cx);
            assert_eq!(viewer.rail.wanted_visible[0].page, 40);
            let initial_raster = viewer.rail.wanted_visible[0].raster.0;
            deliver_rail(viewer, usize::MAX);

            let sash_id = viewer.sidebar_sash_id();
            let win_id = window.window_handle().window_id();
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), Some(146.0), win_id, cx);
            viewer.prepare_rail(bounds_for(146.0), 2.0, cx);
            assert_eq!(
                viewer.rail.wanted_visible[0].raster.0, initial_raster,
                "only pressed"
            );

            let mut steps = Vec::new();
            let start_card = current(viewer);
            let start_top = start_card.row_bounds.top();
            let start_share = f32::from(start_top - px(100.0))
                / f32::from(px(600.0) - start_card.row_bounds.size.height).max(1.0);
            let mut prev_pic_w = f32::from(start_card.bounds.size.width);
            for width in (150..=800).step_by(4) {
                crate::ui::Sash::set_dragging_for_test(
                    sash_id.clone(),
                    Some(width as f32),
                    win_id,
                    cx,
                );
                viewer.prepare_rail(bounds_for(width as f32), 2.0, cx);
                assert!(viewer.rail.wanted_overscan.is_empty());
                // Always one column: identical left edge, strictly increasing top.
                let left = viewer.rail.items[0].row_bounds.left();
                for pair in viewer.rail.items.windows(2) {
                    assert_eq!(pair[0].row_bounds.left(), left, "width {width}");
                    assert_eq!(pair[1].row_bounds.left(), left, "width {width}");
                    assert!(
                        pair[1].row_bounds.top() > pair[0].row_bounds.bottom(),
                        "width {width}"
                    );
                }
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
                let card = current(viewer);
                let pic_w = f32::from(card.bounds.size.width);
                assert!(
                    pic_w + 0.01 >= prev_pic_w,
                    "picture width must never shrink while widening: {prev_pic_w} -> {pic_w} at {width}"
                );
                prev_pic_w = pic_w;
                assert!(
                    (card.bounds.center().x - card.row_bounds.center().x).abs() < px(1.0),
                    "picture stays centred at {width}"
                );
                let spare = (px(600.0) - card.row_bounds.size.height).max(px(0.0));
                assert!(
                    (card.row_bounds.top() - (px(100.0) + spare * start_share)).abs() < px(0.5)
                );
            }
            assert!(
                steps.len() <= 5 && steps.windows(2).all(|w| w[0] < w[1]),
                "widening 146->800 should take a few increasing raster steps, got {steps:?}"
            );
            let peak_raster = *steps.last().unwrap();

            // Narrowing back while dragging asks for nothing and keeps page 40 anchored.
            for width in (146..=796).rev().step_by(4) {
                crate::ui::Sash::set_dragging_for_test(
                    sash_id.clone(),
                    Some(width as f32),
                    win_id,
                    cx,
                );
                viewer.prepare_rail(bounds_for(width as f32), 2.0, cx);
                assert_eq!(viewer.rail.wanted_visible[0].raster.0, peak_raster);
                let card = current(viewer);
                let spare = (px(600.0) - card.row_bounds.size.height).max(px(0.0));
                assert!(
                    (card.row_bounds.top() - (px(100.0) + spare * start_share)).abs() < px(0.5)
                );
            }
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), Some(146.0), win_id, cx);
            viewer.prepare_rail(bounds_for(146.0), 2.0, cx);
            assert!((current(viewer).row_bounds.top() - start_top).abs() < px(0.5));
            // At rest a picture far too large gives way to one that fits.
            crate::ui::Sash::set_dragging_for_test(sash_id.clone(), None, win_id, cx);
            viewer.prepare_rail(bounds_for(146.0), 2.0, cx);
            deliver_rail(viewer, usize::MAX);
            for item in viewer.rail.items.iter().filter(|item| item.visible) {
                assert_eq!(raster_shown(viewer, item), initial_raster);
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
            assert!(super::super::tab::sidebar_is_overlay(500.0, 1));
            viewer.prepare_rail(bounds_for(392.0), 2.0, cx);
            let aspect = viewer.sample_rail_aspect_ratio();
            let expected = RowLayout::compute(392.0, 600.0, aspect, 1.0).slot_thumb_w as f32;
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
            viewer.prepare_rail(bounds_for(380.0), 2.0, cx);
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

            // Widen so every visible picture grows and needs a sharper raster.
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
            viewer.wheel.zoom(cx.background_executor().now());
            assert!(viewer.wheel.motion(cx.background_executor().now()).moving);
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
            assert!(!viewer.wheel.motion(cx.background_executor().now()).moving);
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
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let rail = &mut viewer.rail;
            rail.page_count = 10;
            rail.layout = RowLayout::compute(256.0, 300.0, DEFAULT_ASPECT_RATIO, 1.0);
            rail.content_height =
                rail.row_top(rail.page_count - 1) + rail.layout.row_h + f64::from(RAIL_PADDING);
            rail.shown = Some(Bounds::new(rail.origin, size(px(256.), px(300.))));
            let pointer = point(rail.origin.x + px(40.), rail.origin.y + px(50.));
            rail.drag_pointer = Some(pointer);
            viewer.scroll_rail_wheel(gpui::ScrollDelta::Pixels(point(px(0.), px(-5000.))), cx);
            assert_eq!(viewer.rail.dropping_slot(), Some(9));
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
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.rail.scroll = 0.0;
            viewer.scroll_rail_wheel(ScrollDelta::Lines(point(0.0, -3.0)), cx);
            assert!(
                (viewer.rail.scroll - expected_notch).abs() < 1e-4,
                "PDF rail one notch should scroll {expected_notch} px, got {}",
                viewer.rail.scroll
            );

            // Precise pixel deltas pass through unchanged.
            viewer.scroll_rail_wheel(ScrollDelta::Pixels(point(px(0.0), px(-37.5))), cx);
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

    /// Two A4 pages stack vertically in one column using the full panel width (minus insets),
    /// and report "2 pages" / "1 page" in the panel summary.
    #[gpui::test]
    fn two_page_list_stacks_in_one_column_and_keeps_header_page_count(
        cx: &mut gpui::TestAppContext,
    ) {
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
            assert_eq!(viewer.rail.items.len(), 2);
            let card1 = &viewer.rail.items[0];
            let card2 = &viewer.rail.items[1];
            assert!(card1.visible && card2.visible);
            assert_eq!(
                card1.row_bounds.left(),
                card2.row_bounds.left(),
                "pages 1 and 2 must sit in one column"
            );
            assert!(
                card2.row_bounds.top() > card1.row_bounds.bottom(),
                "page 2 must sit below page 1"
            );
            let expected_w =
                RowLayout::compute(255.0, 443.0, 842.0 / 595.0, 1.0).slot_thumb_w as f32;
            assert!(
                (f32::from(card1.bounds.size.width) - expected_w).abs() < 1.0,
                "picture must use full panel width minus insets"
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
    fn narrow_rail_keeps_full_accessible_name(cx: &mut gpui::TestAppContext) {
        use crate::{
            layout::PageBox,
            shell::settings::{PreferenceEdit, Settings},
            viewport::tab::tests::editable_tab,
        };

        let (dir, view, cx) = editable_tab("narrow-rail-prefix", cx);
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
        let _ = std::fs::remove_dir_all(dir);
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
            let rail_bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(1800.)));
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
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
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

            cx.global_mut::<Settings>().active.sidebar_width = 272.;
            viewer.set_pane(size(px(1400.), px(900.)));
            viewer.scale_factor = 2.;
            viewer.sides.start(false, false);
            viewer.rested = true;
            viewer.backdate_last_input_for_test(Duration::from_millis(400));
            viewer.plan_first_screen(window, cx);
            assert!(viewer.rail.wanted_overscan.is_empty());
            viewer.backdate_last_input_for_test(Duration::from_millis(600));
            viewer.plan_first_screen(window, cx);
            let sent = deliver_rail(viewer, 12);
            let rail_bounds = Bounds::new(point(px(8.), px(100.)), size(px(256.), px(900.)));
            viewer.prepare_rail(rail_bounds, 2.0, cx);
            assert_eq!(sent, viewer.rail.wanted_visible);
            assert!(
                viewer
                    .rail
                    .items
                    .iter()
                    .filter(|i| i.visible)
                    .all(|item| raster_shown(viewer, item) as f32
                        >= f32::from(item.bounds.size.width) * 2.)
            );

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
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(272.), px(1400.)));
            viewer.prepare_rail(bounds, 1.0, cx);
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
        cx.simulate_resize(size(px(1200.), px(900.)));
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
            view.update(cx, |viewer, cx| {
                viewer.sidebar_jump(10, cx);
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
        cx.simulate_resize(size(px(1200.), px(1200.)));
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
            assert_eq!(viewer.rail.items.len(), 5);
            let slot_w = viewer.rail.items[0].slot_width;
            let left = viewer.rail.items[0].row_bounds.left();
            for item in &viewer.rail.items {
                assert_eq!(item.slot_width, slot_w);
                assert_eq!(item.row_bounds.left(), left);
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
        let label_4 = cx.debug_bounds("thumb-label-4").expect("label 4 bounds");
        let label_5 = cx.debug_bounds("thumb-label-5").expect("label 5 bounds");
        // Every page shares the same column x and uniform label width.
        assert!(
            (label_1.origin.x - label_4.origin.x).abs() < px(0.5)
                && (label_1.origin.x - label_5.origin.x).abs() < px(0.5)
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
                label.origin.y >= item_bounds.bottom() + px(4.) - px(0.5),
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

    #[gpui::test]
    fn rail_full_ledger_does_not_redecode_ram_or_disk_previews_and_recovers_after_free(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;

        // 1. RAM previews: full ledger -> 0 decodes across 20 frames; partial room -> exact fit only;
        //    after releasing memory -> hydrates all visible thumbnails cleanly.
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 30];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            let raw = vec![235u8; 128 * 166 * 4];
            let jpeg: Arc<[u8]> =
                Arc::from(crate::preview_cache::encode_bgra_to_jpeg(&raw, 128, 166).unwrap());
            for p in 1..=12u32 {
                doc.preview_cached_pages.insert(p);
                doc.preview_cached_jpeg_bytes += jpeg.len();
                doc.preview_cached_jpegs.insert(p, Arc::clone(&jpeg));
            }
            let bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(900.)));

            let share = viewer.ledger.share();
            let held = viewer.ledger.reserve_required(share);
            viewer.preview_ram_decodes.set(0);
            for _ in 0..20 {
                viewer.prepare_rail(bounds, 2.0, cx);
            }
            assert_eq!(
                viewer.preview_ram_decodes.get(),
                0,
                "full ledger must not decode RAM preview JPEGs every frame"
            );
            viewer.ledger.release(held);

            // Partial headroom: room for exactly 2 thumbnails of size (128+2)*(166+2)*4.
            let one_bytes = super::super::idle_preview_bytes(page).unwrap();
            let available = share.saturating_sub(viewer.ledger.used());
            let partial = viewer
                .ledger
                .reserve_required(available.saturating_sub(one_bytes * 2));
            viewer.preview_ram_decodes.set(0);
            for _ in 0..20 {
                viewer.prepare_rail(bounds, 2.0, cx);
            }
            assert_eq!(
                viewer.preview_ram_decodes.get(),
                2,
                "partial ledger must decode only previews that fit"
            );
            viewer.ledger.release(partial);

            // Once headroom returns, remaining visible thumbnails hydrate cleanly.
            viewer.prepare_rail(bounds, 2.0, cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(
                viewer
                    .rail
                    .items
                    .iter()
                    .filter(|item| item.visible)
                    .all(|item| {
                        item.key
                            .as_ref()
                            .is_some_and(|key| doc.tiles.thumbnail_image(key).is_some())
                    }),
                "visible thumbnails must hydrate once ledger memory frees up"
            );
        });

        // 2. Corrupt RAM JPEG is pruned on first frame without repeated decode work.
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 8];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            let bad: Arc<[u8]> = Arc::from(vec![0xffu8, 0xd8, 0x00, 0x11, 0x22, 0x33]);
            for p in 1..=4u32 {
                doc.preview_cached_pages.insert(p);
                doc.preview_cached_jpeg_bytes += bad.len();
                doc.preview_cached_jpegs.insert(p, Arc::clone(&bad));
            }
            let bounds = Bounds::new(point(px(0.), px(100.)), size(px(272.), px(1400.)));
            viewer.preview_ram_decodes.set(0);
            for _ in 0..20 {
                viewer.prepare_rail(bounds, 2.0, cx);
            }
            assert_eq!(viewer.preview_ram_decodes.get(), 0);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.preview_cached_jpegs.is_empty());
            assert_eq!(doc.preview_cached_jpeg_bytes, 0);
        });

        // 3. Disk previews (not preloaded in RAM): full ledger -> 0 background decodes across 20
        //    frames; once room returns, disk previews hydrate normally.
        // The current view and its base fit, but a whole next view does not.
        let pool = crate::ledger::Pool::new(crate::ledger::Policy {
            cpu_bytes: 56 << 20,
            gpu_bytes: 56 << 20,
            ..crate::ledger::Policy::for_memory(Some(8 << 30))
        });
        cx.update(|cx| super::super::install_memory_pool_for_test(pool, cx));
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-full-disk", cx);
        let hash = format!("{:064x}", 9);
        let cache = Arc::new(
            crate::preview_cache::open_document_with_hash(&dir, &hash, 8, 1_000_000)
                .unwrap()
                .cache,
        );
        let bgra = vec![220u8; 128 * 166 * 4];
        let mut held_lease = None;
        view.update(cx, |viewer, _| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 8];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            doc.preview_cache = Some(cache.clone());
            for p in 1..=6u32 {
                let _ = cache.write_page_bgra(p, 128, 166, &bgra).unwrap();
                doc.preview_cached_pages.insert(p);
            }
            let share = viewer.ledger.share();
            held_lease = Some(viewer.ledger.reserve_required(share));
        });
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(272.), px(900.)));
        for _ in 0..20 {
            view.update(cx, |viewer, cx| {
                viewer.prepare_rail(bounds, 1.0, cx);
            });
            cx.run_until_parked();
        }
        assert_eq!(
            cache.disk_decode_count(),
            0,
            "full ledger must not spawn disk preview decodes every frame"
        );
        view.update(cx, |viewer, cx| {
            if let Some(lease) = held_lease.take() {
                viewer.ledger.release(lease);
            }
            viewer.prepare_rail(bounds, 1.0, cx);
        });
        // Check between tasks so an eviction and reload loop fails instead of hanging.
        while cx.cx.executor().tick() {
            assert!(cache.disk_decode_count() <= 6, "reloaded a cached preview");
        }
        assert!(cache.disk_decode_count() > 0);
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            let key = viewer.thumbnail_key_for(0, 128).unwrap();
            assert!(doc.tiles.has_exact_or_larger_thumbnail(&key));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn one_column_keeps_the_browsed_top_page_across_146_to_800_and_back(
        cx: &mut gpui::TestAppContext,
    ) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![
                crate::layout::PageBox {
                    view_box: [0., 0., 595., 842.],
                    rotation: 0,
                    user_unit: 1.,
                };
                1350
            ];
            doc.pages_generation += 1;
            let bounds = |width| Bounds::new(point(px(10.), px(20.)), size(px(width), px(600.)));
            viewer.prepare_rail(bounds(146.), 1., cx);
            viewer.rail.scroll = (viewer.rail.row_top(599) - 12.) as f32;
            let start_share = 12.0 / (600.0 - viewer.rail.layout.row_h as f32).max(1.0);
            let mut prev_pic_w = 0.0f32;
            for width in (146..=800).step_by(4) {
                viewer.prepare_rail(bounds(width as f32), 1., cx);
                let items = &viewer.rail.items;
                assert!(
                    items.len() < 30,
                    "only the visible band and overscan are mounted"
                );
                let left = items[0].row_bounds.left();
                for pair in items.windows(2) {
                    assert_eq!(pair[0].row_bounds.left(), left);
                    assert_eq!(pair[1].row_bounds.left(), left);
                    assert!(pair[1].row_bounds.top() > pair[0].row_bounds.bottom());
                }
                let browsed = items.iter().find(|i| i.page == 600).unwrap();
                let spare = (px(600.) - browsed.row_bounds.size.height).max(px(0.));
                let expected = px(20.) + spare * start_share;
                assert!(
                    (browsed.row_bounds.top() - expected).abs() < px(1.),
                    "width {width}: top drifted to {:?} (expected {expected:?})",
                    browsed.row_bounds.top()
                );
                let pic_w = f32::from(browsed.bounds.size.width);
                assert!(
                    pic_w + 0.01 >= prev_pic_w,
                    "width {width}: picture shrunk from {prev_pic_w} to {pic_w}"
                );
                prev_pic_w = pic_w;
                assert!(
                    (browsed.bounds.center().x - browsed.row_bounds.center().x).abs() < px(1.),
                    "width {width}: picture not centred"
                );
            }
            for width in (146..=796).rev().step_by(4) {
                viewer.prepare_rail(bounds(width as f32), 1., cx);
                let browsed = viewer.rail.items.iter().find(|i| i.page == 600).unwrap();
                let spare = (px(600.) - browsed.row_bounds.size.height).max(px(0.));
                let expected = px(20.) + spare * start_share;
                assert!(
                    (browsed.row_bounds.top() - expected).abs() < px(1.),
                    "narrowing width {width}: top drifted to {:?} (expected {expected:?})",
                    browsed.row_bounds.top()
                );
            }
        });
    }

    #[gpui::test]
    fn keyboard_range_starts_at_the_last_plain_move(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = pages_tab("pages-range", cx);
        for (key, page, selected) in [
            ("space", 1, vec![1]),
            ("down", 2, vec![1]),
            ("down", 3, vec![1]),
            ("shift-down", 4, vec![3, 4]),
            ("shift-down", 5, vec![3, 4, 5]),
            ("shift-up", 4, vec![3, 4]),
            ("escape", 4, vec![]),
            ("home", 1, vec![]),
            ("end", 5, vec![]),
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.page, page, "{key}");
                assert_eq!(
                    viewer
                        .rail
                        .selection
                        .pages
                        .iter()
                        .copied()
                        .collect::<Vec<_>>(),
                    selected,
                    "{key}"
                );
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn drag_of_a_page_shows_horizontal_bar_and_drops_at_new_place(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = pages_tab("pages-drop", cx);
        let (start, end) = cx.read(|cx| {
            let items = &view.read(cx).rail.items;
            let second = items[1].row_bounds;
            (
                items[0].row_bounds.center(),
                point(second.center().x, second.bottom() - px(4.)),
            )
        });
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), gpui::Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let rail = &view.read(cx).rail;
            assert_eq!(rail.dropping_slot(), Some(2));
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let second = rail.items[1].row_bounds;
            let third = rail.items[2].row_bounds;
            assert!(
                window.painted_quads().iter().any(|q| {
                    let scale = window.scale_factor();
                    let card2 = second.scale(scale);
                    let card3 = third.scale(scale);
                    let slop = px(1.5).scale(scale);
                    q.background == gpui::solid_background(theme.primary)
                        && q.bounds.size.width > q.bounds.size.height
                        && q.bounds.top() >= card2.bottom() - slop
                        && q.bounds.bottom() <= card3.top() + slop
                }),
                "horizontal insertion bar between page two and page three"
            );
            let before_first = rail.drop_target(rail.items[0].row_bounds.origin);
            assert_eq!(before_first.slot, 0);
            assert!(before_first.bar.bottom() <= rail.items[0].row_bounds.top());
        });
        cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(view.read(cx).rail.dropping_slot(), None));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn pages_tab<'a>(
        name: &str,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        std::path::PathBuf,
        gpui::Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab(name, cx);
        cx.simulate_resize(size(px(1200.), px(1200.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    crate::layout::PageBox {
                        view_box: [0., 0., 595., 842.],
                        rotation: 0,
                        user_unit: 1.,
                    };
                    5
                ];
                doc.pages_generation += 1;
                viewer.page = 1;
                viewer.toggle_sidebar(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (dir, view, cx)
    }

    #[gpui::test]
    fn captions_and_ticks_fit_at_large_size_in_both_themes(cx: &mut gpui::TestAppContext) {
        use crate::shell::settings::PreferenceEdit;
        let (dir, view, cx) = pages_tab("pages-themes", cx);
        let painted = |window: &Window, bounds: Bounds<Pixels>, color: Hsla| {
            let target = bounds.scale(window.scale_factor());
            window.painted_quads().iter().any(|q| {
                (q.bounds.origin.x - target.origin.x).0.abs() < 1.5
                    && (q.bounds.origin.y - target.origin.y).0.abs() < 1.5
                    && (q.bounds.size.width - target.size.width).0.abs() < 1.5
                    && (q.bounds.size.height - target.size.height).0.abs() < 1.5
                    && q.background == gpui::solid_background(color)
            })
        };
        for dark in [false, true] {
            cx.update(|_, cx| {
                Settings::set_preference(PreferenceEdit::Dark(dark), cx);
                Settings::set_preference(PreferenceEdit::UiScale(4), cx);
                Settings::set_preference(PreferenceEdit::SidebarWidth(240.), cx);
                view.update(cx, |_, cx| cx.notify());
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let label = cx.debug_bounds("thumb-label-1").unwrap();
            let tick = cx.debug_bounds("thumb-check-box-1").unwrap();
            let other = cx.debug_bounds("thumb-check-box-2").unwrap();
            let theme = Theme::new(dark);
            cx.update(|window, cx| {
                assert!(painted(window, tick, theme.elevated));
                assert!(!painted(window, other, theme.elevated));
                window.focus(&view.read(cx).focus.clone(), cx);
            });
            cx.simulate_mouse_move(other.center(), None, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                assert!(!painted(window, tick, theme.elevated));
                assert!(painted(window, other, theme.elevated));
            });
            cx.simulate_click(other.center(), gpui::Modifiers::none());
            cx.simulate_mouse_move(point(px(1100.), px(700.)), None, gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                assert_eq!(viewer.page, 1);
                assert!(viewer.rail.selection.pages.contains(&2));
                assert!(
                    viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .unwrap()
                        .focuses
                        .rail
                        .is_focused(window)
                );
                assert!(painted(window, tick, theme.elevated));
                assert!(painted(window, other, theme.primary));
                assert!(painted(
                    window,
                    viewer.rail.items[0].row_bounds,
                    theme.bar.on
                ));
                assert!(!painted(
                    window,
                    viewer.rail.items[1].row_bounds,
                    theme.bar.on
                ));
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            cx.read(|cx| {
                let first = &view.read(cx).rail.items[0];
                let second = &view.read(cx).rail.items[1];
                assert_eq!(cx.global::<Settings>().active.scale(), 1.25);
                assert_eq!(second.row_bounds.left(), first.row_bounds.left());
                assert!(second.row_bounds.top() > first.row_bounds.bottom());
                assert!(label.top() >= first.bounds.bottom());
                assert!(label.bottom() <= first.row_bounds.bottom());
                assert!(first.row_bounds.contains(&tick.center()));
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn real_sash_drag_keeps_one_column_monotonic_width_and_anchored_page(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("sash-drag-one-col", cx);
        cx.simulate_resize(size(px(1400.), px(800.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    crate::layout::PageBox {
                        view_box: [0., 0., 595., 842.],
                        rotation: 0,
                        user_unit: 1.,
                    };
                    80
                ];
                doc.pages_generation += 1;
                viewer.toggle_sidebar(window, cx);
                viewer.sidebar_jump(20, cx);
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Position the current page low in the panel before dragging the divider.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let shown_h = f64::from(f32::from(viewer.rail.shown.unwrap().size.height));
                let target_top = (shown_h - viewer.rail.layout.row_h - 18.0).max(0.0);
                viewer.rail.scroll = (viewer.rail.row_top(19) - target_top).max(0.0) as f32;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });

        let (sash_id, line_center, start_top, start_share) = cx.read(|cx| {
            let viewer = view.read(cx);
            let id = viewer.sidebar_sash_id();
            let line = crate::ui::sash::painted_sash(id.clone(), cx).unwrap().line;
            let shown = viewer.rail.shown.unwrap();
            let card = viewer.rail.items.iter().find(|i| i.page == 20).unwrap();
            let spare = f32::from(shown.size.height - card.row_bounds.size.height).max(1.0);
            let share = f32::from(card.row_bounds.top() - shown.top()) / spare;
            assert!(
                share > 0.8 && card.row_bounds.center().y > shown.center().y,
                "current page should start low in the panel: top={:?}, center={:?}, shown={:?}, share={share}",
                card.row_bounds.top(),
                card.row_bounds.center().y,
                shown
            );
            (id, line.center(), card.row_bounds.top(), share)
        });
        let start_x = f32::from(line_center.x);
        cx.simulate_mouse_down(line_center, MouseButton::Left, gpui::Modifiers::none());
        assert!(cx.read(|cx| crate::ui::Sash::is_dragging(sash_id.clone(), cx)));

        // Pull narrow first (past minimum to 146), then drag smoothly up to 800, then back to start.
        let mut prev_pic_w = 0.0f32;
        cx.simulate_mouse_move(
            point(px(146.), line_center.y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let assert_anchored = |cx: &mut gpui::TestAppContext, x: f32| {
            cx.read(|cx| {
                let rail = &view.read(cx).rail;
                let card = rail.items.iter().find(|i| i.page == 20).unwrap();
                let shown = rail.shown.unwrap();
                let spare = f32::from(shown.size.height - card.row_bounds.size.height).max(0.0);
                let expected = shown.top() + px(start_share * spare);
                assert!(
                    (card.row_bounds.top() - expected).abs() < px(1.5),
                    "sash x={x}: current page at {:?}, expected {expected:?} (start {start_top:?})",
                    card.row_bounds.top()
                );
            });
        };
        assert_anchored(cx, 146.);
        for x in (154..=800).step_by(12) {
            cx.simulate_mouse_move(
                point(px(x as f32), line_center.y),
                Some(MouseButton::Left),
                gpui::Modifiers::none(),
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| {
                let rail = &view.read(cx).rail;
                let left = rail.items[0].row_bounds.left();
                for pair in rail.items.windows(2) {
                    assert_eq!(pair[0].row_bounds.left(), left);
                    assert_eq!(pair[1].row_bounds.left(), left);
                    assert!(pair[1].row_bounds.top() > pair[0].row_bounds.bottom());
                }
                let card = rail.items.iter().find(|i| i.page == 20).unwrap();
                let pic_w = f32::from(card.bounds.size.width);
                assert!(
                    pic_w + 0.01 >= prev_pic_w,
                    "sash x={x}: picture width shrunk from {prev_pic_w} to {pic_w}"
                );
                prev_pic_w = pic_w;
                assert!((card.bounds.center().x - card.row_bounds.center().x).abs() < px(1.0));
            });
            assert_anchored(cx, x as f32);
        }
        for x in (start_x.ceil() as i32..=788).rev().step_by(12) {
            cx.simulate_mouse_move(
                point(px(x as f32), line_center.y),
                Some(MouseButton::Left),
                gpui::Modifiers::none(),
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_anchored(cx, x as f32);
        }
        cx.simulate_mouse_move(
            point(px(start_x), line_center.y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let card = view
                .read(cx)
                .rail
                .items
                .iter()
                .find(|i| i.page == 20)
                .unwrap();
            assert!(
                (card.row_bounds.top() - start_top).abs() < px(1.5),
                "current page did not return to start: {:?} vs {start_top:?}",
                card.row_bounds.top()
            );
        });
        cx.simulate_mouse_up(
            point(px(start_x), line_center.y),
            MouseButton::Left,
            gpui::Modifiers::none(),
        );

        // Scroll the list away by hand so the current page is off-screen, then drag wide and back.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let shown_h = f64::from(f32::from(viewer.rail.shown.unwrap().size.height));
                viewer.rail.scroll = (viewer.rail.row_top(49) - (shown_h * 0.55)).max(0.0) as f32;
                viewer
                    .rail
                    .note_manual_interaction(cx.background_executor().now());
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        let (manual_scroll, manual_top, manual_line_center) = cx.read(|cx| {
            let viewer = view.read(cx);
            let line = crate::ui::sash::painted_sash(sash_id.clone(), cx)
                .unwrap()
                .line;
            let card = viewer.rail.items.iter().find(|i| i.page == 50).unwrap();
            (viewer.rail.scroll, card.row_bounds.top(), line.center())
        });
        cx.simulate_mouse_down(
            manual_line_center,
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        for x in [600.0f32, 800.0, 500.0, f32::from(manual_line_center.x)] {
            cx.simulate_mouse_move(
                point(px(x), manual_line_center.y),
                Some(MouseButton::Left),
                gpui::Modifiers::none(),
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        cx.read(|cx| {
            let rail = &view.read(cx).rail;
            assert!(
                (rail.scroll - manual_scroll).abs() < 1.5,
                "manual scroll drifted from {manual_scroll} to {}",
                rail.scroll
            );
            let card = rail.items.iter().find(|i| i.page == 50).unwrap();
            assert!(
                (card.row_bounds.top() - manual_top).abs() < px(1.5),
                "manually scrolled page 50 drifted from {manual_top:?} to {:?}",
                card.row_bounds.top()
            );
        });
        cx.simulate_mouse_up(
            manual_line_center,
            MouseButton::Left,
            gpui::Modifiers::none(),
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn wide_double_pages_and_mixed_sizes_stay_one_column_from_146_to_800(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::PageBox;
        let spread = PageBox {
            view_box: [0., 0., 1200., 600.],
            rotation: 0,
            user_unit: 1.,
        };
        let portrait = PageBox {
            view_box: [0., 0., 595., 842.],
            rotation: 0,
            user_unit: 1.,
        };
        let landscape = PageBox {
            view_box: [0., 0., 842., 595.],
            rotation: 0,
            user_unit: 1.,
        };
        let tall = PageBox {
            view_box: [0., 0., 300., 1200.],
            rotation: 0,
            user_unit: 1.,
        };
        for (name, pages) in [
            ("wide-spreads", vec![spread; 12]),
            (
                "mixed-sizes",
                vec![
                    portrait, spread, landscape, tall, portrait, spread, landscape, portrait,
                ],
            ),
        ] {
            super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = pages.clone();
                doc.pages_generation += 1;
                viewer.page = 1;
                let mut prev_slot_w = 0.0f32;
                let mut widths: Vec<u32> = (146..=800).step_by(10).collect();
                if *widths.last().unwrap() != 800 {
                    widths.push(800);
                }
                for width in widths {
                    let bounds =
                        Bounds::new(point(px(0.), px(0.)), size(px(width as f32), px(600.)));
                    viewer.prepare_rail(bounds, 1.0, cx);
                    let items = &viewer.rail.items;
                    assert!(!items.is_empty(), "{name} at {width}");
                    let left = items[0].row_bounds.left();
                    for pair in items.windows(2) {
                        assert_eq!(pair[0].row_bounds.left(), left, "{name} at {width}");
                        assert_eq!(pair[1].row_bounds.left(), left, "{name} at {width}");
                        assert!(
                            pair[1].row_bounds.top() > pair[0].row_bounds.bottom(),
                            "{name} at {width}"
                        );
                    }
                    let slot_w = f32::from(items[0].slot_width);
                    assert!(
                        slot_w + 0.01 >= prev_slot_w,
                        "{name} at {width}: slot width shrunk {prev_slot_w} -> {slot_w}"
                    );
                    prev_slot_w = slot_w;
                    for item in items {
                        let page = pages[item.page - 1];
                        let (pw, ph) = page.turned_size(0);
                        let got_ratio = f64::from(f32::from(item.bounds.size.height))
                            / f64::from(f32::from(item.bounds.size.width));
                        let want_ratio = ph / pw;
                        assert!(
                            (got_ratio - want_ratio).abs() < 0.02,
                            "{name} page {} at {width}: aspect {got_ratio} != {want_ratio}",
                            item.page
                        );
                        assert!(
                            (item.bounds.center().x - item.row_bounds.center().x).abs() < px(1.0),
                            "{name} page {} at {width}: not centred",
                            item.page
                        );
                    }
                }
                // Wide double-page spreads (aspect 0.5) are not height-capped at 800x600 so they
                // fill the full available width.
                if name == "wide-spreads" {
                    let wide = &viewer.rail.items[0];
                    let expected = RowLayout::compute(800.0, 600.0, 0.5, 1.0).slot_thumb_w as f32;
                    assert!(
                        (f32::from(wide.bounds.size.width) - expected).abs() < 1.0,
                        "wide spreads at 800 px should reach {expected}, got {:?}",
                        wide.bounds.size.width
                    );
                    assert!(f32::from(wide.bounds.size.width) > 700.0);
                }
            });
        }
    }

    /// Resizing the panel across a selection-footer button-wrap boundary keeps row height
    /// equal to the live container height, unchanged when clearing the selection and identical
    /// to a list that never had a selection.
    #[gpui::test]
    fn selection_footer_rewrap_on_resize_keeps_row_height_stable_when_cleared(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{layout::PageBox, shell::settings::PreferenceEdit};

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-footer-rewrap", cx);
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

        // At 125% (5 buttons wrap from 2 rows to 1) and 200% (3 rows to 1).
        for (scale, sidebar_width, window_h, min_wrap_delta) in [
            (1.25f32, 480.0f64, 760.0f32, 30.0f32),
            (2.0, 400.0, 1050.0, 100.0),
        ] {
            // Never-selected baseline at the wide size.
            cx.simulate_resize(size(px(1400.), px(window_h)));
            cx.update(|_, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                Settings::set_preference(PreferenceEdit::SidebarWidth(sidebar_width), cx);
                view.update(cx, |viewer, cx| {
                    viewer.rail.selection.clear();
                    viewer.rail.had_selection = false;
                    viewer.rail.scroll = 0.0;
                    cx.notify();
                });
            });
            settle(cx);
            let never_selected_row_h = cx.read(|cx| {
                let rail = &view.read(cx).rail;
                assert!(!rail.had_selection);
                rail.items[0].row_bounds.size.height
            });

            // Narrow the pane so the docked sidebar clamps to 227 px and the footer wraps.
            cx.simulate_resize(size(px(548.), px(window_h)));
            settle(cx);
            let narrow_open_h = cx.read(|cx| view.read(cx).rail.shown.unwrap().size.height);

            // Select page 1 at the narrow width.
            let check = cx
                .debug_bounds("thumb-check-1")
                .expect("first page tick box bounds");
            cx.simulate_click(check.center(), gpui::Modifiers::none());
            settle(cx);
            let narrow_selected_h = cx.read(|cx| {
                let rail = &view.read(cx).rail;
                assert!(rail.selection.pages.contains(&1));
                rail.shown.unwrap().size.height
            });
            let narrow_footer_h = narrow_open_h - narrow_selected_h;

            // Widen back across the wrap boundary with the selection still open.
            cx.simulate_resize(size(px(1400.), px(window_h)));
            settle(cx);
            let (wide_selected_h, wide_selected_row_h) = cx.read(|cx| {
                let rail = &view.read(cx).rail;
                assert!(rail.selection.pages.contains(&1));
                (
                    rail.shown.unwrap().size.height,
                    rail.items[0].row_bounds.size.height,
                )
            });

            // Clear the selection and confirm row height does not change.
            cx.simulate_keystrokes("escape");
            settle(cx);
            let (wide_cleared_h, wide_cleared_row_h) = cx.read(|cx| {
                let rail = &view.read(cx).rail;
                assert!(rail.selection.pages.is_empty());
                (
                    rail.shown.unwrap().size.height,
                    rail.items[0].row_bounds.size.height,
                )
            });
            let wide_footer_h = wide_cleared_h - wide_selected_h;

            assert!(
                narrow_footer_h > wide_footer_h + px(min_wrap_delta),
                "scale {scale}: expected footer height to shrink across wrap (narrow {narrow_footer_h:?}, wide {wide_footer_h:?})"
            );
            assert_eq!(
                wide_selected_row_h, wide_cleared_row_h,
                "scale {scale}: row height changed when clearing selection"
            );
            assert_eq!(
                wide_selected_row_h, never_selected_row_h,
                "scale {scale}: selected row height differed from never-selected list"
            );
            assert_eq!(
                wide_cleared_row_h, never_selected_row_h,
                "scale {scale}: cleared row height differed from never-selected list"
            );
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
