//! Virtualized scan thumbnails and page selection.

use super::super::{Placed, StretchedImages, Viewer, stretched::StretchedPictures, thumbnails};
use super::{EditScope, SettingsTab};
use crate::{
    shell::{
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    tiles::{self, TileKey},
    ui::{self, tokens},
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollEvent, SharedString, canvas, div,
    fill as fill_quad, point, prelude::*, px, rgb, size,
};
use serde_json::json;

pub(super) const PAGE_LIST_DEFAULT: f32 = 224.;
pub(super) const PAGE_LIST_MIN: f32 = 128.;
pub(super) const PAGE_LIST_MAX: f32 = crate::shell::settings::PANEL_WIDTH_MAX as f32;
pub(super) const NARROW_PAGE_LIST: f32 = 128.;
/// Virtualized thumbnail rail geometry constants (PR-S14).
const SCAN_RAIL_INSET: f32 = thumbnails::SCROLLBAR_WIDTH + 6.;
const SCAN_RAIL_TOP: f32 = 25.0;
pub(super) const SCAN_RAIL_GAP: f32 = thumbnails::ROW_GAP + 8.;
pub(super) const SCAN_RAIL_SCROLLBAR: f32 = thumbnails::SCROLLBAR_WIDTH;

/// One mounted virtualized row in the scan-cleanup thumbnail rail (PR-S14).
#[derive(Clone)]
pub(in crate::viewport) struct ScanRailItem {
    pub(super) page: u32,
    pub(super) bounds: Bounds<Pixels>,
    pub(in crate::viewport) visible: bool,
    pub(in crate::viewport) key: Option<TileKey>,
}

pub(super) fn scan_rail_outline_color(theme: &Theme, is_leader: bool) -> Option<gpui::Hsla> {
    is_leader.then_some(theme.primary)
}

/// Virtualized scan-cleanup thumbnail rail state (PR-S14).
#[derive(Default)]
pub(in crate::viewport) struct ScanRail {
    // A Space selection survives navigation even when only one page is checked.
    pub(super) checked_revision: Option<u64>,
    pub(super) focus: Option<gpui::FocusHandle>,
    pub(super) scroll: f32,
    pub(super) followed_page: u32,
    pub(super) origin: Point<Pixels>,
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
}

impl ScanRail {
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

impl Viewer {
    /// Applies a wheel scroll delta to the scan-cleanup thumbnail rail using the
    /// shared reader wheel normalization (`wheel::pixel_delta`).
    pub(in crate::viewport) fn scroll_scan_rail_wheel(&mut self, delta: gpui::ScrollDelta) -> f32 {
        let delta = super::super::wheel::pixel_delta(delta);
        self.scan.rail.scroll -= f32::from(delta.y);
        self.scan.rail.scroll
    }

    /// Whether the scan-cleanup thumbnail rail wants `key` right now (PR-S14).
    pub(in crate::viewport) fn scan_rail_wants(&self, key: &TileKey) -> bool {
        self.scan.open && self.scan.rail.wanted_visible.contains(key)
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
        let inner =
            f64::from(f32::from(bounds.size.width) - 2.0 * SCAN_RAIL_INSET).clamp(1.0, 240.0);
        self.scan.rail.label_height = 26. * cx.global::<Settings>().active.scale();
        let total = self.scan_page_count();

        let visible = f64::from(f32::from(bounds.size.height));
        let inner_quarter_px = (inner * 4.0).round().max(1.0) as u32;
        // Width-only relayout keeps the current page in view, or the first visible row without it
        // (same anchor rule as the reader's Page List in Q97).
        let scroll_anchor = (self.scan.rail.inner_quarter_px != 0
            && self.scan.rail.inner_quarter_px != inner_quarter_px
            && self.scan.rail.tops.len() == total as usize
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
        let mut tops = Vec::with_capacity(total as usize);
        let shared = self.shared().cloned();
        for page in 1..=total {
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
                bounds: Bounds::new(
                    point(
                        bounds.origin.x + (bounds.size.width - px(inner as f32)) / 2.,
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

        let changed =
            self.scan.rail.origin != bounds.origin
                || self.scan.rail.items.len() != items.len()
                || self.scan.rail.wanted_visible != wanted_visible
                || self.scan.rail.wanted_overscan != wanted_overscan
                || self.scan.rail.items.iter().zip(&items).any(|(a, b)| {
                    a.page != b.page || a.bounds != b.bounds || a.visible != b.visible
                });
        self.scan.rail.origin = bounds.origin;
        self.scan.rail.items = items;
        self.scan.rail.wanted_visible = wanted_visible;
        self.scan.rail.wanted_overscan = wanted_overscan;
        self.plan_scan_thumbnails(cx);
        changed
    }

    pub(super) fn plan_scan_thumbnails(&mut self, cx: &mut Context<Self>) {
        let visible = self.scan.rail.wanted_visible.clone();
        let overscan = self.scan.rail.wanted_overscan.clone();
        let mut planned = self.scan.demand.clone();
        planned.extend(visible.iter().cloned());
        let changed = planned != self.planned;
        if changed {
            self.generation += 1;
            self.planned = planned;
        }
        let retry = self.document.as_ref().is_some_and(|document| {
            document.tiles.needs_plan() || document.tiles.missing() > 0 || self.ledger.over_share()
        });
        if changed || retry || overscan != self.rail_overscan {
            self.rail_overscan = overscan.clone();
            if let Some(document) = self.document.as_mut() {
                let mut keep = self.scan.demand.clone();
                if let Some(result) = &self.scan.result {
                    result.session.plan(&keep, None);
                }
                keep.extend(visible.iter().cloned());
                keep.extend(overscan.iter().cloned());
                document.session.plan(&keep, None);
                document.tiles.plan_with_rail(
                    self.scan.demand.clone(),
                    visible,
                    overscan,
                    Vec::new(),
                    &mut self.ledger,
                );
            }
        }
        self.send_requests(cx);
    }

    fn scan_list_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        use super::super::pages::{RailKey::*, rail_key};
        let Some(key) = rail_key(&event.keystroke.key, event.keystroke.modifiers) else {
            return;
        };
        cx.stop_propagation();
        let page = self.scan.page;
        let total = self.scan_page_count();
        let at = |delta: isize| {
            (page as usize)
                .saturating_add_signed(delta)
                .clamp(1, total as usize) as u32
        };
        let next = match key {
            Move(delta) => at(delta),
            First => 1,
            Last => total,
            Toggle => page,
            Extend(forward) => {
                let end = at(if forward { 1 } else { -1 });
                return self.scan_select_page(end, event.keystroke.modifiers, cx);
            }
        };
        self.scan_commit_active_numbers(cx);
        if self.scan.selected.len() == 1
            && self.scan.rail.checked_revision != Some(self.scan.selected.revision())
        {
            self.scan.selected.clear();
        }
        if let Toggle = key {
            if !self.scan.selected.remove(&page) {
                self.scan.selected.insert(page);
            }
            self.scan.rail.checked_revision = Some(self.scan.selected.revision());
        }
        self.scan.anchor = Some(next);
        self.scan_finish_selection(next, cx);
    }

    pub(super) fn scan_select_page(
        &mut self,
        page: u32,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.scan_commit_active_numbers(cx);
        let total = self.scan_page_count();
        let mut page = page.clamp(1, total);
        self.scan.rail.checked_revision = None;
        let toggle = modifiers.control || modifiers.platform;
        if modifiers.shift {
            let anchor = self.scan.anchor.unwrap_or(self.scan.page).clamp(1, total);
            if !toggle {
                self.scan.selected.clear();
            }
            for p in anchor.min(page)..=anchor.max(page) {
                self.scan.selected.insert(p);
            }
            self.scan.anchor = Some(anchor);
        } else if toggle {
            if self.scan.selected.is_empty() {
                self.scan.selected.insert(self.scan.page.clamp(1, total));
            }
            if self.scan.selected.len() > 1 && self.scan.selected.remove(&page) {
                page = if self.scan.selected.contains(&self.scan.page) {
                    self.scan.page
                } else {
                    *self.scan.selected.first().expect("a selected page remains")
                };
            } else {
                self.scan.selected.insert(page);
            }
            self.scan.anchor = Some(page);
        } else {
            self.scan.selected.clear();
            self.scan.selected.insert(page);
            self.scan.anchor = Some(page);
        }
        self.scan_finish_selection(page, cx);
    }

    fn scan_finish_selection(&mut self, page: u32, cx: &mut Context<Self>) {
        if self.scan.selected.len() >= 2 {
            self.scan.scope = EditScope::Selected;
            self.scan.settings_tab = SettingsTab::Page;
        } else if self.scan.scope == EditScope::Selected {
            self.scan.scope = EditScope::Page;
        }
        if page != self.scan.page {
            self.scan.page = page;
            self.scan.demand.clear();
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
        let s = move |v: f32| px(v * scale);

        let total = self.scan_page_count();
        let retry_word = strings.text("common.retry").to_owned();
        let theme_copy = *theme;
        let title = strings.text("scanCleanup.pages.title").to_owned();
        // Built once the list has its bounds, so the rows are in the frame it changes in.
        let rows = move |viewer: &Viewer, cx: &mut Context<Viewer>| -> Vec<AnyElement> {
            let theme = &theme_copy;
            let options = viewer.shared().map(|doc| &doc.read(cx).scan.options);
            let label_height = px(viewer.scan.rail.label_height);
            viewer
                .scan
                .rail
                .items
                .iter()
                .map(|item| {
                    let page = item.page;
                    let (number, spoken) = match options {
                        Some(o) if o.page_ref(page).excluded => (
                            format!("{page} ×"),
                            format!(
                                "{page}, {}",
                                strings.text("scanCleanup.pages.excludedBadge")
                            ),
                        ),
                        Some(o) if o.page_overrides.contains_key(&page) => (
                            format!("{page} •"),
                            format!("{page}, {}", strings.text("scanCleanup.pages.changed")),
                        ),
                        _ => (page.to_string(), page.to_string()),
                    };
                    let is_leader = page == viewer.scan.page;
                    let is_selected = viewer.scan.selected.contains(&page);
                    let failed = item.key.as_ref().is_some_and(|key| {
                        viewer
                            .document
                            .as_ref()
                            .is_some_and(|doc| doc.tiles.thumbnail_failed(key))
                    });
                    let at = item.bounds.origin - viewer.scan.rail.origin;

                    div()
                        .id(("scan-page", page as usize))
                        .role(Role::ListItem)
                        .aria_label(SharedString::from(spoken))
                        .aria_selected(is_selected)
                        .aria_position_in_set(page as usize - 1)
                        .when(is_leader, |el| el.aria_active_descendant())
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .w(item.bounds.size.width)
                        .h(item.bounds.size.height + label_height)
                        .flex()
                        .flex_col()
                        .map(crate::ui::navigation_cursor)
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
                                .text_size(s(tokens::TEXT_SIZE_SECONDARY))
                                .text_color(if is_leader { theme.strong } else { theme.text })
                                .child(number),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let focus = self
            .scan
            .rail
            .focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone();
        let list = div()
            .id("scan-pages")
            .track_focus(&focus)
            .focus_visible(move |s| s.border_2().border_color(theme_copy.primary))
            .on_key_down(cx.listener(move |viewer, event, window, cx| {
                if focus.is_focused(window) {
                    viewer.scan_list_key(event, cx);
                }
            }))
            .role(Role::List)
            .aria_label(SharedString::from(title))
            .aria_size_of_set(total as usize)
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
                                    let is_selected = viewer.scan.selected.contains(&item.page);
                                    let card = Bounds::new(
                                        item.bounds.origin - point(px(6.0), px(6.0)),
                                        size(
                                            item.bounds.size.width + px(12.0),
                                            item.bounds.size.height
                                                + px(viewer.scan.rail.label_height + 8.0),
                                        ),
                                    );
                                    {
                                        theme_copy.bar.paint(
                                            card,
                                            gpui::Corners::all(px(tokens::RADIUS_MD)),
                                            is_selected.into(),
                                            false,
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
                                            bounds: card,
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
                                    viewer.dropped_image_ptrs.extend(dropped_ptrs);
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
            .items_center()
            .child(list)
            .into_any_element()
    }
}
