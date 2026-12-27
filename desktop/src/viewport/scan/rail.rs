//! Scan cleanup thumbnail rail: virtualization, filtering, badges, and page selection.

use super::super::{Placed, StretchedImages, Viewer, stretched::StretchedPictures, thumbnails};
use super::{EditScope, SettingsTab, controls::short_mode_key};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    ocr::session::fill,
    scan::{
        findings,
        job::{self, Layout},
        review::PageRunState,
        settings::{Options, OutputMode, PageLayout, PageOverride},
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    tiles::{self, TileKey},
    ui::{self, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollEvent, SharedString, canvas, div,
    fill as fill_quad, font, point, prelude::*, px, rgb, rgba, size, svg,
};
use serde_json::json;
use std::collections::BTreeSet;

pub(super) const PAGE_LIST_DEFAULT: f32 = 224.;
pub(super) const PAGE_LIST_MIN: f32 = 128.;
pub(super) const PAGE_LIST_MAX: f32 = crate::shell::settings::PANEL_WIDTH_MAX as f32;
pub(super) const NARROW_PAGE_LIST: f32 = 128.;
/// Virtualized thumbnail rail geometry constants (PR-S14).
const SCAN_RAIL_INSET: f32 = 26.0;
const SCAN_RAIL_TOP: f32 = 25.0;
pub(super) const SCAN_RAIL_GAP: f32 = 14.0;
const SCAN_RAIL_LABEL_HEIGHT: f32 = 42.0;
pub(super) const SCAN_RAIL_SCROLLBAR: f32 = 8.0;

/// One mounted virtualized row in the scan-cleanup thumbnail rail (PR-S14).
#[derive(Clone)]
pub(in crate::viewport) struct ScanRailItem {
    pub(super) page: u32,
    pub(super) position: usize,
    pub(super) bounds: Bounds<Pixels>,
    pub(in crate::viewport) visible: bool,
    pub(in crate::viewport) key: Option<TileKey>,
}

/// Neutral inactive / soft-accent active colours for the "Needs review" filter button,
/// matching Stable's `ScanCleanupThumbnailRail.vue`.
pub(super) fn needs_review_button_colors(
    theme: &Theme,
    filtered: bool,
) -> (gpui::Hsla, gpui::Hsla) {
    if filtered {
        (theme.bar.on, theme.primary)
    } else {
        (gpui::transparent_black(), theme.muted)
    }
}

/// Splits a localized `"Needs review · N"` label around the final count token so a narrow
/// rail truncates the words while keeping the count whole (`needsReviewParts` in Stable).
pub(super) fn needs_review_parts(label: &str, count: usize) -> (String, String, String) {
    let count_str = count.to_string();
    match label.rfind(&count_str) {
        Some(idx) => (
            label[..idx].to_owned(),
            count_str,
            label[idx + count.to_string().len()..].to_owned(),
        ),
        None => (label.to_owned(), String::new(), String::new()),
    }
}

/// Card outline colour in the scan thumbnail rail: only the active leader page carries the
/// primary border; secondary multi-selected cards use the selected card fill alone, and flagged
/// pages are marked solely by the warning icon.
pub(super) fn scan_rail_outline_color(theme: &Theme, is_leader: bool) -> Option<gpui::Hsla> {
    is_leader.then_some(theme.primary)
}

/// Caption colour under a scan thumbnail card: always muted, matching Stable's
/// `.scan-thumbnail-status`.
pub(super) fn scan_rail_caption_color(theme: &Theme) -> gpui::Hsla {
    theme.muted
}

/// Virtualized scan-cleanup thumbnail rail state (PR-S14).
#[derive(Default)]
pub(in crate::viewport) struct ScanRail {
    pub(super) scroll: f32,
    pub(super) followed_page: u32,
    pub(super) needs_review_only: bool,
    pub(super) hovered: Option<u32>,
    pub(super) origin: Point<Pixels>,
    /// Room under a thumbnail for its number and status, at the interface size of the last layout.
    pub(super) label_height: f32,
    pub(super) shown: Option<Bounds<Pixels>>,
    pub(in crate::viewport) items: Vec<ScanRailItem>,
    pub(super) wanted_visible: Vec<TileKey>,
    pub(super) wanted_overscan: Vec<TileKey>,
    /// `(page, row_top, thumb_height)` for each currently displayed page.
    pub(super) tops: Vec<(u32, f64, f64)>,
    pub(super) content_height: f64,
    pub(super) thumb_drag: Option<f64>,
    /// Last laid-out inner width in quarter-pixels, for width-only scroll anchoring (A4/Q97).
    pub(super) inner_quarter_px: u32,
    /// Stepped raster width bucket held across sash drags so widening never thrashes.
    pub(super) raster_w: Option<u32>,
    /// Stretched stand-in thumbnails kept across width increases until sharp ones cross-fade in.
    pub(in crate::viewport) stretched: StretchedPictures<TileKey>,
    /// Displayed page sequence for the last layout, so width-only anchoring only runs when unchanged.
    pub(super) displayed_pages: Vec<u32>,
}

impl ScanRail {
    pub(super) fn label_height_at(scale: f32) -> f32 {
        (SCAN_RAIL_LABEL_HEIGHT * scale.max(1.0)).ceil()
    }

    pub(super) fn row_total_height(&self, thumb_height: f64) -> f64 {
        thumb_height + f64::from(self.label_height)
    }

    pub(super) fn range_for_band(&self, min_y: f64, max_y: f64) -> std::ops::Range<usize> {
        let start = self
            .tops
            .partition_point(|&(_, top, height)| top + self.row_total_height(height) < min_y);
        let end = self.tops.partition_point(|&(_, top, _)| top <= max_y);
        start..end.max(start)
    }

    pub(super) fn bar(&self) -> Option<thumbnails::RailBar> {
        let shown = self.shown?;
        thumbnails::RailBar::new(
            f64::from(f32::from(shown.size.height)),
            self.content_height,
            f64::from(self.scroll),
        )
    }
}

/// Computes the ordered 1-based pages shown in the scan-cleanup rail (PR-S14).
/// When `needs_review_only` is active, keeps `leader` visible so answering its finding
/// does not pull the row out from under the user until another page leads.
pub(super) fn scan_rail_displayed_pages(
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
pub(super) fn scan_rail_exclude_targets(page: u32, selected: &BTreeSet<u32>) -> Vec<u32> {
    if selected.len() >= 2 && selected.contains(&page) {
        selected.iter().copied().collect()
    } else {
        vec![page]
    }
}

/// Resolves the effective output mode displayed for a thumbnail row (`displayedOutputMode`).
pub(super) fn scan_rail_effective_mode(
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
pub(super) fn scan_rail_row_summary(
    options: &Options,
    own: &PageOverride,
    record: Option<&job::PageRecord>,
    run_state: PageRunState,
    customized: bool,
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
    if customized {
        parts.push(strings.text("scanCleanup.pages.changed").to_owned());
    }
    parts.join(" · ")
}

/// Honest header count badge and accessible label for the scan-cleanup page rail (PR-S14).
pub(super) fn scan_rail_count_badge(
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

impl Viewer {
    /// Applies a wheel scroll delta to the scan-cleanup thumbnail rail using the
    /// shared reader wheel normalization (`wheel::pixel_delta`).
    pub(in crate::viewport) fn scroll_scan_rail_wheel(&mut self, delta: gpui::ScrollDelta) -> f32 {
        self.scan_consume_auto_switch();
        let delta = super::super::wheel::pixel_delta(delta);
        self.scan.rail.scroll -= f32::from(delta.y);
        self.scan.rail.scroll
    }

    /// Whether the scan-cleanup thumbnail rail wants `key` right now (PR-S14).
    pub(in crate::viewport) fn scan_rail_wants(&self, key: &TileKey) -> bool {
        self.scan.open && self.scan.rail.wanted_visible.contains(key)
    }

    pub(super) fn scan_rail_displayed(&mut self, cx: &App) -> (Vec<u32>, std::sync::Arc<Vec<u32>>) {
        let total = self.scan_page_count();
        let flagged = self.scan_flagged_pages(cx);
        let detecting = self
            .shared()
            .is_some_and(|shared| shared.read(cx).scan.detecting.is_some());
        let filtered = self.scan.rail.needs_review_only && (!flagged.is_empty() || detecting);
        let displayed = scan_rail_displayed_pages(total, &flagged, filtered, self.scan.page);
        (displayed, flagged)
    }

    pub(super) fn scan_toggle_excluded(&mut self, page: u32, cx: &mut Context<Self>) {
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

    pub(super) fn scan_thumbnail_key_for(
        &self,
        page: u32,
        extra_rotation: u16,
        bucket_w: u32,
    ) -> Option<TileKey> {
        let index = page.checked_sub(1)? as usize;
        let page_box = self.pages().get(index)?;
        let (turned_w, turned_h) = page_box.turned_size(extra_rotation);
        if turned_w <= 0.0 || turned_h <= 0.0 {
            return None;
        }
        let max_w = thumbnails::MAX_THUMBNAIL_RASTER_PX.max(self.options.tile);
        let max_h = thumbnails::MAX_THUMBNAIL_RASTER_HEIGHT_PX.max(self.options.tile);
        let bucket_w = bucket_w.clamp(thumbnails::RASTER_WIDTH_BUCKET, max_w);
        let mut scale = f64::from(bucket_w) / turned_w;
        let mut pixel_w = bucket_w;
        let mut pixel_h = (turned_h * scale).round().max(1.0) as u32;
        if pixel_h > max_h {
            scale = f64::from(max_h) / turned_h;
            pixel_h = max_h;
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
        let single_tile = pixel_w.max(pixel_h).max(self.options.tile);
        tiles::grid(pixel_w, pixel_h, full, single_tile)
            .first()
            .and_then(|rect| self.key(&placed, *rect))
    }

    /// Stretched scan-rail thumbnails to cross-fade over sharp replacements.
    pub(in crate::viewport) fn fade_scan_rail(
        &mut self,
        scale_factor: f32,
        cx: &App,
    ) -> Vec<(f32, StretchedImages)> {
        let Some(document) = &self.document else {
            return Vec::new();
        };
        let rows: std::collections::HashMap<_, _> = self
            .scan
            .rail
            .items
            .iter()
            .filter_map(|item| {
                let key = item.key.as_ref().filter(|_| item.visible)?;
                let (shown, image) = document.tiles.thumbnail_image(key)?;
                let width = f32::from(item.bounds.size.width) * scale_factor;
                let enlarged = shown.raster != key.raster && width > shown.raster.0 as f32;
                let same = shown.same_picture(key) && !cx.reduce_motion();
                same.then_some((item.page as usize, (item.bounds, shown, image, enlarged)))
            })
            .collect();
        let now = cx.background_executor().now();
        self.scan.rail.stretched.fade_thumbnails(rows, now)
    }

    /// Virtualizes the scan-cleanup thumbnail rail and plans its thumbnails onto B4's
    /// dedicated thumbnail render lane (PR-S14).
    pub(in crate::viewport) fn prepare_scan_rail(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        self.scan.rail.shown = Some(bounds);
        self.scan.rail.label_height =
            ScanRail::label_height_at(cx.global::<Settings>().active.scale());
        let inner = f64::from(f32::from(bounds.size.width) - 2.0 * SCAN_RAIL_INSET).max(1.0);
        let (displayed, flagged) = self.scan_rail_displayed(cx);
        let detecting = self
            .shared()
            .is_some_and(|shared| shared.read(cx).scan.detecting.is_some());
        if self.scan.rail.needs_review_only && flagged.is_empty() && !detecting {
            self.scan.rail.needs_review_only = false;
        }

        let visible = f64::from(f32::from(bounds.size.height));
        let inner_quarter_px = (inner * 4.0).round().max(1.0) as u32;
        // Width-only relayout keeps the current page in view, or the first visible row without it
        // (same anchor rule as the reader's Page List in Q97).
        let scroll_anchor = (self.scan.rail.inner_quarter_px != 0
            && self.scan.rail.inner_quarter_px != inner_quarter_px
            && self.scan.rail.displayed_pages == displayed
            && !self.scan.rail.tops.is_empty()
            && self.scan.rail.followed_page == self.scan.page)
            .then(|| {
                let scroll = f64::from(self.scan.rail.scroll);
                if let Some(&(page, top, thumb_h)) = self
                    .scan
                    .rail
                    .tops
                    .iter()
                    .find(|&&(p, _, _)| p == self.scan.page)
                {
                    let row_h = self.scan.rail.row_total_height(thumb_h);
                    let rel_top = top - scroll;
                    if rel_top < visible && rel_top + row_h > 0.0 {
                        return Some((page, rel_top, row_h));
                    }
                }
                self.scan
                    .rail
                    .tops
                    .iter()
                    .find(|&&(_, top, thumb_h)| {
                        top + self.scan.rail.row_total_height(thumb_h) > scroll
                    })
                    .or_else(|| self.scan.rail.tops.last())
                    .map(|&(page, top, thumb_h)| {
                        (page, top - scroll, self.scan.rail.row_total_height(thumb_h))
                    })
            })
            .flatten();

        let mut y = f64::from(SCAN_RAIL_TOP);
        let mut tops = Vec::with_capacity(displayed.len());
        let shared = self.shared().cloned();
        for &page in &displayed {
            let extra_rot = shared.as_ref().map_or(0, |s| {
                s.read(cx).scan.options.page_ref(page).rotation_degrees
            });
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
            y += self.scan.rail.row_total_height(thumb_h) + f64::from(SCAN_RAIL_GAP);
        }
        self.scan.rail.content_height = tops.last().map_or(0.0, |&(_, top, height)| {
            top + self.scan.rail.row_total_height(height) + f64::from(SCAN_RAIL_TOP)
        });
        let prev_quarter_px = self.scan.rail.inner_quarter_px;
        let max_w = thumbnails::MAX_THUMBNAIL_RASTER_PX.max(self.options.tile);
        let live_bucket_w =
            thumbnails::raster_width_bucket(inner, f64::from(scale_factor)).min(max_w);
        let resizing = ui::Sash::is_dragging(self.scan_page_list_sash_id(), cx);
        let widening = prev_quarter_px != 0 && prev_quarter_px < inner_quarter_px;
        let request_bucket_w = thumbnails::next_rail_raster_width(
            self.scan.rail.raster_w,
            live_bucket_w,
            max_w,
            resizing,
            widening,
        );
        self.scan.rail.raster_w = Some(request_bucket_w);

        self.scan.rail.tops = tops;
        self.scan.rail.inner_quarter_px = inner_quarter_px;
        self.scan.rail.displayed_pages = displayed;
        if self
            .scan
            .rail
            .hovered
            .is_some_and(|page| !self.scan.rail.displayed_pages.contains(&page))
        {
            self.scan.rail.hovered = None;
        }

        if let Some((anchor_page, rel_top, old_row_h)) = scroll_anchor
            && let Some(&(_, new_top, new_thumb_h)) = self
                .scan
                .rail
                .tops
                .iter()
                .find(|&&(p, _, _)| p == anchor_page)
        {
            let new_row_h = self.scan.rail.row_total_height(new_thumb_h);
            let adjusted_top =
                thumbnails::adjust_resize_anchor_top(rel_top, old_row_h, new_row_h, visible);
            self.scan.rail.scroll = (new_top - adjusted_top) as f32;
        }

        let content = self.scan.rail.content_height;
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
                    self.scan.rail.row_total_height(height),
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

        let centre_y = scroll + visible / 2.0;
        let mut items = Vec::with_capacity(virtual_range.len());
        let mut visible_demand: Vec<(u64, usize, TileKey)> = Vec::new();
        let mut overscan_demand: Vec<(u64, usize, TileKey)> = Vec::new();

        for position in virtual_range {
            let (page, top, height) = self.scan.rail.tops[position];
            let total_h = self.scan.rail.row_total_height(height);
            let is_visible = top + total_h >= scroll && top <= scroll + visible;
            let in_render_band = render_range.contains(&position);
            let extra_rot = shared.as_ref().map_or(0, |s| {
                s.read(cx).scan.options.page_ref(page).rotation_degrees
            });
            let key = if in_render_band {
                self.scan_thumbnail_key_for(page, extra_rot, request_bucket_w)
            } else {
                None
            };
            if let Some(tile_key) = &key {
                let mid = top + total_h / 2.0;
                let dist = ((mid - centre_y).abs() * 100.0).round() as u64;
                if is_visible {
                    visible_demand.push((dist, position, tile_key.clone()));
                } else {
                    overscan_demand.push((dist, position, tile_key.clone()));
                }
            }
            items.push(ScanRailItem {
                page,
                position,
                bounds: Bounds::new(
                    point(
                        bounds.origin.x + px(SCAN_RAIL_INSET),
                        bounds.origin.y + px((top - scroll) as f32),
                    ),
                    size(px(inner as f32), px(height as f32)),
                ),
                visible: is_visible,
                key,
            });
        }

        visible_demand.sort_by_key(|(dist, pos, _)| (*dist, *pos));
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

    // Use the reader's cancellable, budgeted read-ahead lane. The rail's sorted
    // sequence includes the current page even when only flagged pages are listed.
    fn scan_nearby_originals(&self, cx: &App) -> Vec<TileKey> {
        let ui = &self.scan.preview_ui;
        let (Some(stage), Some(shared)) = (ui.stage_bounds, self.shared()) else {
            return Vec::new();
        };
        let doc = shared.read(cx);
        let pages = &self.scan.rail.displayed_pages;
        let page = self.scan.page;
        let index = pages.partition_point(|p| *p < page);
        let mut ahead = Vec::new();
        for next in [
            pages.get(index + 1).copied(),
            index.checked_sub(1).map(|i| pages[i]),
            page.checked_add(1),
            page.checked_sub(1),
        ]
        .into_iter()
        .flatten()
        {
            let Some(sheet) = next
                .checked_sub(1)
                .and_then(|i| self.pages().get(i as usize))
            else {
                continue;
            };
            if next == page
                || ahead.iter().any(|key: &TileKey| key.page == next)
                || doc
                    .scan
                    .current(doc.generation)
                    .and_then(|r| r.page(next))
                    .is_some_and(|r| r.alternate_view)
            {
                continue;
            }
            let turn = doc.scan.options.page_ref(next).rotation_degrees;
            let (w, h) = sheet.turned_size(turn);
            let scale = (f64::from(f32::from(stage.size.width)) / w)
                .min(f64::from(f32::from(stage.size.height)) / h)
                * f64::from(ui.stage_scale_factor);
            if !scale.is_finite() || scale <= 0. || w <= 0. || h <= 0. {
                continue;
            }
            let raster = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
            let placed = Placed {
                page: next as usize,
                origin: (0, 0),
                raster,
                scale,
                rotation: (sheet.rotation + turn) % 360,
            };
            if let Some(key) = self.key(&placed, [0, 0, raster.0, raster.1]) {
                ahead.push(key);
            }
        }
        ahead
    }

    pub(super) fn plan_scan_thumbnails(&mut self, cx: &mut Context<Self>) {
        let visible = self.scan.rail.wanted_visible.clone();
        let overscan = self.scan.rail.wanted_overscan.clone();
        let ahead = self.scan_nearby_originals(cx);
        let changed = visible != self.planned;
        if changed {
            self.generation += 1;
            self.planned = visible.clone();
        }
        let retry = self.document.as_ref().is_some_and(|document| {
            document.tiles.needs_plan() || document.tiles.missing() > 0 || self.ledger.over_share()
        });
        if changed || retry || overscan != self.rail_overscan || ahead != self.ahead {
            self.ahead = ahead.clone();
            self.rail_overscan = overscan.clone();
            if let Some(document) = self.document.as_mut() {
                let mut keep = Vec::with_capacity(visible.len() + overscan.len() + ahead.len());
                keep.extend(visible.iter().cloned());
                keep.extend(overscan.iter().cloned());
                keep.extend(ahead.iter().cloned());
                document.session.plan(&keep);
                document.tiles.set_two_neighbour_ahead(false);
                document.tiles.plan_with_rail(
                    Vec::new(),
                    visible,
                    overscan,
                    ahead,
                    &mut self.ledger,
                );
            }
        }
        self.send_requests(cx);
    }

    pub(super) fn scan_select_page(
        &mut self,
        page: u32,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.scan_consume_auto_switch();
        self.scan_commit_active_numbers(cx);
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
                self.scan.settings_tab = SettingsTab::Page;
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
                self.scan.settings_tab = SettingsTab::Page;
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
            let _ = self.scan_clear_loading_original();
            self.scan_drop_gestures();
            self.scan_rest_pan();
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

    pub(super) fn scan_page_list(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let settings = &cx.global::<Settings>().active;
        let strings = settings.strings.clone();
        let scale = settings.scale();
        let palette = crate::ui::contrast::palette(settings.dark);
        let s = move |v: f32| px(v * scale);

        let (records, _, _) = self.scan_preview_plan(cx);
        let flagged = self.scan_flagged_pages(cx);
        let (size_warnings, detecting, running) = self
            .shared()
            .map(|shared| {
                let document = shared.read(cx);
                (
                    document.scan.size_warnings(document.generation),
                    document.scan.detecting.is_some(),
                    document.scan.run.is_some() || document.scan.has_queued_run(),
                )
            })
            .unwrap_or_default();
        let total = self.scan_page_count();
        let flagged_count = flagged.len();
        let filtered = self.scan.rail.needs_review_only && (!flagged.is_empty() || detecting);
        let displayed_len = if filtered {
            if self.scan.page >= 1 && self.scan.page <= total && !flagged.contains(&self.scan.page)
            {
                flagged_count + 1
            } else {
                flagged_count
            }
        } else {
            total as usize
        };
        let (count_text, count_aria) =
            scan_rail_count_badge(displayed_len, total, filtered, &strings);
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
        let warning_color: gpui::Hsla = rgba(palette.warning_ink).into();

        let redetect_entity = entity.clone();
        let redetect_btn = ui::IconButton::new(
            "scan-pages-redetect",
            "ph:arrows-clockwise",
            SharedString::from(redetect_label),
        )
        .size(s(tokens::CONTROL_HEIGHT_XS))
        .icon_size(s(tokens::ICON_SIZE_XS))
        .disabled(!can_redetect)
        .on_click(move |_, _, cx| {
            redetect_entity.update(cx, |viewer, cx| {
                viewer.scan_toggle_detection(cx);
            });
        });

        let mut header_actions = div()
            .flex()
            .items_center()
            .justify_end()
            .min_w_0()
            .max_w_full()
            .when(!show_needs_review, |el| el.flex_none())
            .gap(s(tokens::SPACE_SM));
        if show_needs_review {
            let (nr_bg, nr_fg) = needs_review_button_colors(theme, filtered);
            let (nr_lead, nr_count, nr_trail) =
                needs_review_parts(&needs_review_label, flagged_count);
            let mut nr_btn = div()
                .id("scan-needs-review-toggle")
                .role(Role::Button)
                .aria_label(SharedString::from(needs_review_label.clone()))
                .aria_toggled(if filtered {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                })
                .app_tooltip(needs_review_label, "")
                .flex()
                .items_center()
                .min_w_0()
                .max_w_full()
                .overflow_hidden()
                .h(s(tokens::CONTROL_HEIGHT_XS))
                .px(s(tokens::SPACE_LG))
                .rounded(s(tokens::CONTROL_RADIUS))
                .bg(nr_bg)
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(nr_fg)
                .cursor_default()
                .when(!busy, |el| {
                    el.keyboard_control(*theme)
                        .control_states(theme.bar.lifting(theme.text), filtered)
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                            window.prevent_default()
                        })
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.scan_consume_auto_switch();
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
                .when(busy, |el| el.opacity(tokens::OPACITY_DISABLED))
                .child(div().min_w_0().truncate().child(nr_lead));
            if !nr_count.is_empty() {
                nr_btn = nr_btn.child(div().flex_none().whitespace_nowrap().child(nr_count));
            }
            if !nr_trail.is_empty() {
                nr_btn = nr_btn.child(div().min_w_0().truncate().child(nr_trail));
            }
            header_actions = header_actions.child(nr_btn);
        }
        header_actions = header_actions.child(div().flex_none().child(redetect_btn));

        let narrow_rail = self.scan_narrow() || self.scan.page_list_width <= 160.0;
        let mut header = div()
            .id("scan-pages-header")
            .debug_selector(|| "scan-pages-header".into())
            .flex()
            .flex_col()
            .justify_center()
            .min_h(s(tokens::CONTROL_HEIGHT_SM + tokens::SPACE_7XL))
            .gap(s(tokens::SPACE_XS))
            .px(s(if narrow_rail {
                tokens::SPACE_LG
            } else {
                tokens::SPACE_5XL
            }))
            .py(s(tokens::SPACE_SM))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .child(
                div()
                    .flex()
                    .when(show_needs_review, |row| row.flex_wrap())
                    .items_center()
                    .justify_between()
                    .gap_x(s(tokens::SPACE_SM))
                    .gap_y(s(tokens::SPACE_3XS))
                    .min_h(s(tokens::CONTROL_HEIGHT_XS))
                    .child(
                        div()
                            .id("scan-pages-count")
                            .message(Voice::Quiet, count_aria)
                            .flex()
                            .items_center()
                            .map(|row| {
                                if show_needs_review {
                                    row.flex_none()
                                } else {
                                    row.min_w_0()
                                }
                            })
                            .gap(s(tokens::SPACE_SM))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.strong)
                                    .child(strings.text("sidebar.pages").to_owned()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font(font(tokens::FONT_MONO[0]))
                                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                                    .text_color(theme.muted)
                                    .whitespace_nowrap()
                                    .child(count_text),
                            ),
                    )
                    .child(header_actions),
            );

        if selected_count >= 2 {
            let selected_label = strings.count("pageOps.pagesSelected", selected_count);
            header = header.child(
                div()
                    .id("scan-pages-selected")
                    .message(Voice::Status, selected_label.clone())
                    .text_size(s(tokens::TEXT_SIZE_CAPTION))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.primary)
                    .child(selected_label),
            );
        }

        let title = strings.text("scanCleanup.pages.title").to_owned();
        let row_entity = entity.clone();
        // Built once the list has its bounds, so the rows are in the frame it changes in.
        let rows = move |viewer: &Viewer, cx: &mut Context<Viewer>| -> Vec<AnyElement> {
            let (theme, entity) = (&theme_copy, &row_entity);
            let label_height = px(viewer.scan.rail.label_height);
            let shared_doc = viewer.shared().map(|shared| shared.read(cx));
            let default_options = Options::default();
            let options = shared_doc.map_or(&default_options, |doc| &doc.scan.options);
            viewer
                .scan
                .rail
                .items
                .iter()
                .map(|item| {
                    let page = item.page;
                    let record = records.as_ref().and_then(|r| r.page(page));
                    let size_review = size_warnings.entry_for(page);
                    let own = options.page_ref(page);
                    let mut run_state = shared_doc
                        .map(|doc| doc.scan.page_run_state(page, own.excluded))
                        .unwrap_or(PageRunState::Idle);
                    // The rail and the preview say the same of the shown page.
                    if run_state == PageRunState::Idle
                        && record.is_none()
                        && page == viewer.scan.page
                        && viewer.scan_awaits_detection(cx)
                    {
                        run_state = PageRunState::Detecting;
                    }
                    let page_findings = findings::page_findings(record, own, size_review);
                    let customized = options.page_overrides.contains_key(&page);
                    let is_leader = page == viewer.scan.page;
                    let is_selected = is_leader || viewer.scan.selected.contains(&page);
                    let summary = scan_rail_row_summary(
                        options, own, record, run_state, customized, &strings,
                    );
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

                    let eye_targets_sel =
                        selected_count >= 2 && viewer.scan.selected.contains(&page);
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
                        viewer
                            .document
                            .as_ref()
                            .is_some_and(|doc| doc.tiles.thumbnail_failed(key))
                    });
                    let at = item.bounds.origin - viewer.scan.rail.origin;

                    let mut markers = div().flex().items_center().gap(s(tokens::SPACE_SM));
                    match run_state {
                        PageRunState::Detecting | PageRunState::Processing => {
                            if let Some(active_label) = run_label.clone() {
                                markers = markers.child(
                                    div()
                                        .id(("scan-page-active", page as usize))
                                        .aria_label(SharedString::from(active_label))
                                        .flex()
                                        .items_center()
                                        .child(crate::ui::motion::icon(
                                            "ph:circle-notch",
                                            s(tokens::ICON_SIZE_XS),
                                            theme.primary,
                                        )),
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
                                    .flex()
                                    .items_center()
                                    .child(
                                        svg()
                                            .path("ph:check-circle")
                                            .size(s(tokens::ICON_SIZE_XS))
                                            .text_color(theme.success)
                                            .flex_none(),
                                    ),
                            );
                        }
                        PageRunState::Idle => {
                            if let Some(attention) = attention_text.clone() {
                                let inspect_entity = entity.clone();
                                markers =
                                    markers.child(
                                        div()
                                            .id(("scan-page-attention-wrap", page as usize))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                |_: &MouseDownEvent, _, cx| cx.stop_propagation(),
                                            )
                                            .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation())
                                            .child(
                                                ui::IconButton::new(
                                                    ("scan-page-attention", page as usize),
                                                    "ph:warning",
                                                    SharedString::from(attention),
                                                )
                                                .size(s(20.0))
                                                .icon_size(s(tokens::ICON_SIZE_XS))
                                                .icon_color(warning_color)
                                                .states(theme.row)
                                                .disabled(busy)
                                                .on_click(move |_, _, cx| {
                                                    inspect_entity.update(cx, |viewer, cx| {
                                                        viewer.scan_select_page(
                                                            page,
                                                            Modifiers::default(),
                                                            cx,
                                                        );
                                                        viewer.scan.settings_tab =
                                                            SettingsTab::Page;
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    );
                            }
                        }
                    }

                    let row_group = SharedString::from(format!("scan-page-{page}"));
                    let exclude_entity = entity.clone();
                    let exclude_ink = if own.excluded {
                        warning_color
                    } else {
                        theme.strong
                    };
                    let exclude_btn = div()
                        .id(("scan-page-exclude", page as usize))
                        .role(Role::Switch)
                        .aria_label(SharedString::from(exclude_label.clone()))
                        .aria_toggled(if own.excluded {
                            gpui::Toggled::False
                        } else {
                            gpui::Toggled::True
                        })
                        .app_tooltip(exclude_label, "")
                        .absolute()
                        .top(px(4.0))
                        .right(px(4.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(s(24.0))
                        .rounded(s(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(if own.excluded {
                            warning_color.opacity(0.6)
                        } else {
                            theme.border
                        })
                        .bg(theme.chrome.opacity(0.92))
                        .when(!is_selected && !own.excluded, |el| {
                            el.opacity(0.0)
                                .group_hover(row_group.clone(), |st| st.opacity(1.0))
                        })
                        .when(busy, |el| {
                            el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .when(!busy, |el| {
                            el.focusable()
                                .tab_stop(true)
                                .focus_visible(move |st| {
                                    st.opacity(1.0).border_color(theme_copy.primary)
                                })
                                .cursor_default()
                                .control_states(theme_copy.row, false)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    |_: &MouseDownEvent, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    },
                                )
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    exclude_entity.update(cx, |viewer, cx| {
                                        viewer.scan_toggle_excluded(page, cx);
                                    });
                                })
                        })
                        .child(
                            svg()
                                .path(if own.excluded {
                                    "ph:eye-slash"
                                } else {
                                    "ph:eye"
                                })
                                .size(s(tokens::ICON_SIZE_XS))
                                .text_color(exclude_ink),
                        );

                    div()
                        .id(("scan-page", page as usize))
                        .role(Role::ListItem)
                        .group(row_group)
                        .aria_label(SharedString::from(aria_parts.join(" · ")))
                        .aria_selected(is_selected)
                        .aria_position_in_set(item.position)
                        .when(is_leader, |el| el.aria_active_descendant())
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .w(item.bounds.size.width)
                        .h(item.bounds.size.height + label_height)
                        .flex()
                        .flex_col()
                        .map(crate::ui::navigation_cursor)
                        .on_hover(cx.listener(move |viewer, entered: &bool, _, cx| {
                            let hovered = &mut viewer.scan.rail.hovered;
                            if *entered {
                                *hovered = Some(page);
                            } else if *hovered == Some(page) {
                                *hovered = None;
                            }
                            cx.notify();
                        }))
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
                                .child(exclude_btn)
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
                                            .keyboard_control(theme_copy)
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
                                .h(label_height)
                                .debug_selector(move || format!("scan-row-label-{page}"))
                                .pt_1()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_start()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .font(font(tokens::FONT_MONO[0]))
                                                .text_size(s(tokens::TEXT_SIZE_KICKER))
                                                .text_color(if own.excluded {
                                                    theme.muted
                                                } else if is_leader {
                                                    theme.strong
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
                                        .id(("scan-row-summary", page as usize))
                                        .w_full()
                                        .text_center()
                                        .text_size(s(tokens::TEXT_SIZE_CAPTION))
                                        .text_color(scan_rail_caption_color(theme))
                                        .truncate()
                                        .when(!summary.is_empty(), |el| {
                                            el.app_tooltip(summary.clone(), "")
                                        })
                                        .child(summary),
                                ),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let list = div()
            .id("scan-pages")
            .role(Role::List)
            .aria_label(SharedString::from(title))
            .aria_size_of_set(displayed_len)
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
                    viewer.scan_consume_auto_switch();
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
                            let fading = entity
                                .update(cx, |viewer, cx| viewer.fade_scan_rail(scale_factor, cx))
                                .into_iter()
                                .map(|(opacity, images)| {
                                    super::super::fading_picture(
                                        opacity, images, bounds, window, cx,
                                    )
                                })
                                .collect::<Vec<_>>();
                            if !fading.is_empty() {
                                window.request_animation_frame();
                            }
                            let rows = entity.update(cx, |viewer, cx| rows(viewer, cx));
                            (thumbnails::rows_layer(rows, bounds, window, cx), fading)
                        }
                    },
                    move |bounds, (mut rows, fading), window, cx| {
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
                                    let hovered = viewer.scan.rail.hovered == Some(item.page);
                                    {
                                        let card = Bounds::new(
                                            item.bounds.origin - point(px(6.0), px(6.0)),
                                            size(
                                                item.bounds.size.width + px(12.0),
                                                item.bounds.size.height
                                                    + px(viewer.scan.rail.label_height + 8.0),
                                            ),
                                        );
                                        theme_copy.bar.paint(
                                            card,
                                            gpui::Corners::all(px(tokens::RADIUS_MD)),
                                            is_selected.into(),
                                            hovered,
                                            window,
                                        );
                                    }
                                    window.paint_quad(gpui::PaintQuad {
                                        bounds: item.bounds,
                                        corner_radii: gpui::Corners::all(px(2.0)),
                                        background: rgb(0xffffff).into(),
                                        border_widths: gpui::Edges::all(px(1.0)),
                                        border_color: theme_copy.border,
                                        border_style: Default::default(),
                                    });
                                    if let Some(key) = &item.key
                                        && let Some((painted_key, image)) =
                                            document.tiles.thumbnail_image(key)
                                        && super::super::paint_page_picture(
                                            window,
                                            item.bounds,
                                            Default::default(),
                                            image.clone(),
                                        )
                                        .is_ok()
                                    {
                                        painted.push(painted_key.clone());
                                    }
                                    if let Some(outline) =
                                        scan_rail_outline_color(&theme_copy, is_leader)
                                    {
                                        window.paint_quad(gpui::PaintQuad {
                                            bounds: item.bounds.dilate(px(2.0)),
                                            corner_radii: gpui::Corners::all(px(tokens::RADIUS_XS)),
                                            background: gpui::transparent_black().into(),
                                            border_widths: gpui::Edges::all(px(2.0)),
                                            border_color: outline,
                                            border_style: Default::default(),
                                        });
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
                        for mut picture in fading {
                            picture.paint(window, cx);
                        }
                        let needs_retire = !painted.is_empty() || {
                            let viewer = entity.read(cx);
                            !viewer.closing.is_empty() || !viewer.retired_stand_ins.is_empty()
                        };
                        if needs_retire {
                            let dropped = entity
                                .update(cx, |viewer, cx| viewer.retire_painted_tiles(&painted, cx));
                            #[cfg(test)]
                            let dropped_ptrs: Vec<usize> = dropped
                                .iter()
                                .map(|img| std::sync::Arc::as_ptr(img) as usize)
                                .collect();
                            for image in dropped {
                                let _ = window.drop_image(image);
                            }
                            #[cfg(test)]
                            if !dropped_ptrs.is_empty() {
                                entity.update(cx, |viewer, _| {
                                    viewer
                                        .scan
                                        .preview_ui
                                        .dropped_loading_ptrs
                                        .extend(dropped_ptrs);
                                });
                            }
                        }
                        rows.paint(window, cx);
                    },
                )
                .size_full(),
            );

        div()
            .id("scan-pages-rail")
            .debug_selector(|| "scan-pages-rail".into())
            .flex()
            .flex_col()
            .flex_none()
            .w(px(if self.scan_narrow() {
                NARROW_PAGE_LIST
            } else {
                self.scan.page_list_width
            }))
            .h_full()
            .min_h_0()
            .bg(theme.chrome)
            .when(self.scan_narrow(), |el| {
                el.border_r_1().border_color(theme.border)
            })
            .child(header)
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn read_ahead_tracks_the_review_list_and_drops_distant_pages(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-rail-ahead", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                viewer.scan.preview_ui.stage_bounds =
                    Some(Bounds::new(point(px(0.), px(0.)), size(px(600.), px(800.))));
                viewer.scan.preview_ui.stage_scale_factor = 2.;
                viewer.scan.rail.displayed_pages = vec![1, 4];
                let ahead = viewer.scan_nearby_originals(cx);
                assert_eq!(ahead.iter().map(|key| key.page).collect::<Vec<_>>(), [4, 2]);
                for key in ahead {
                    assert_eq!(key.rect, [0, 0, key.raster.0, key.raster.1]);
                    assert!(key.raster.0 >= 1200 || key.raster.1 >= 1600);
                }
                viewer.scan_page_to(4, cx);
                viewer.scan.rail.displayed_pages = vec![3, 4];
                let ahead = viewer.scan_nearby_originals(cx);
                assert_eq!(ahead.iter().map(|key| key.page).collect::<Vec<_>>(), [3]);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
