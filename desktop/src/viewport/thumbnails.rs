//! The thumbnail rail (M15): one small raster per page, requested through
//! the document's tile cache after every visible page tile (section 5.5,
//! demand-first thumbnails), so it shares the window's ledger share and
//! its tiles retire with the rest. `rail_element` is the one mount point:
//! the workspace sidebar of M14 hosts it as its thumbnails panel.
use super::{Placed, Viewer};
use crate::{
    layout::pixel_grid,
    shell::{settings::Settings, theme::Theme},
    tiles::{self, TileKey},
};
use gpui::{
    AnyElement, Bounds, Context, MouseButton, MouseDownEvent, Pixels, Role, ScrollEvent, canvas,
    div, fill, point, prelude::*, px, rgb, size,
};

/// Rail width and the margin around each thumbnail, logical pixels.
const WIDTH: f32 = 148.0;
const MARGIN: f32 = 14.0;
const GAP: f32 = 12.0;

struct Item {
    page: usize,
    bounds: Bounds<Pixels>,
    key: Option<TileKey>,
}

#[derive(Default)]
pub(super) struct Rail {
    /// Scroll offset of the rail, logical pixels.
    scroll: f32,
    /// The page the rail last scrolled into view.
    followed: usize,
    items: Vec<Item>,
    wanted: Vec<TileKey>,
    painted: Vec<TileKey>,
}

impl Rail {
    /// The thumbnail tiles the rail shows now, lowest priority.
    pub(super) fn wanted(&self) -> &[TileKey] {
        &self.wanted
    }

    /// Keys the rail painted this frame, for the frame's residency pass.
    pub(super) fn take_painted(&mut self) -> Vec<TileKey> {
        std::mem::take(&mut self.painted)
    }

    /// Page and window logical bounds of each thumbnail, for the lanes.
    pub(super) fn logged(&self) -> Vec<(usize, [f32; 4])> {
        self.items
            .iter()
            .map(|item| {
                let b = item.bounds;
                let rect = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                (item.page, rect)
            })
            .collect()
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Viewer {
    /// Lays out the rail in `bounds` and decides which thumbnails it wants.
    fn prepare_rail(&mut self, bounds: Bounds<Pixels>, scale_factor: f32) {
        let sf = f64::from(scale_factor);
        let inner = f64::from(WIDTH - 2.0 * MARGIN);
        let tops: Vec<(f64, f64, f64)> = {
            let mut y = f64::from(MARGIN);
            self.pages()
                .iter()
                .map(|page| {
                    let (width, height) = page.turned_size(self.rotation);
                    let scale = if width > 0.0 { inner / width } else { 0.0 };
                    let top = y;
                    y += height * scale + f64::from(GAP);
                    (top, height * scale, scale)
                })
                .collect()
        };
        let content = tops
            .last()
            .map_or(0.0, |(top, height, _)| top + height + f64::from(MARGIN));
        let visible = f64::from(f32::from(bounds.size.height));
        // Follow the current page once each time it changes.
        if self.rail.followed != self.page
            && let Some((top, height, _)) = tops.get(self.page.wrapping_sub(1))
        {
            let scroll = f64::from(self.rail.scroll);
            if *top < scroll || top + height > scroll + visible {
                self.rail.scroll = (top - f64::from(MARGIN)) as f32;
            }
            self.rail.followed = self.page;
        }
        self.rail.scroll = self
            .rail
            .scroll
            .clamp(0.0, (content - visible).max(0.0) as f32);
        let scroll = f64::from(self.rail.scroll);
        let mut items = Vec::new();
        let mut wanted = Vec::new();
        for (index, (top, height, scale)) in tops.iter().enumerate() {
            if top + height < scroll || *top > scroll + visible || *scale <= 0.0 {
                continue;
            }
            let page = index + 1;
            let grid = pixel_grid(inner, *height, sf);
            let placed = Placed {
                page,
                origin: (0, 0),
                raster: (grid.pixel_width, grid.pixel_height),
                scale: scale * sf,
                rotation: (self.pages()[index].rotation + self.rotation) % 360,
            };
            let full = [
                0,
                0,
                i64::from(grid.pixel_width),
                i64::from(grid.pixel_height),
            ];
            let rects = tiles::grid(grid.pixel_width, grid.pixel_height, full, self.options.tile);
            // A thumbnail is one tile: the rail is narrower than any tile size.
            let key = rects.first().and_then(|rect| self.key(&placed, *rect));
            wanted.extend(key.clone());
            items.push(Item {
                page,
                bounds: Bounds::new(
                    point(
                        bounds.origin.x + px(MARGIN),
                        bounds.origin.y + px((top - scroll) as f32),
                    ),
                    size(
                        px(grid.pixel_width as f32 / scale_factor),
                        px(grid.pixel_height as f32 / scale_factor),
                    ),
                ),
                key,
            });
        }
        self.rail.items = items;
        self.rail.wanted = wanted;
    }

    fn rail_page_at(&self, position: gpui::Point<Pixels>) -> Option<usize> {
        self.rail
            .items
            .iter()
            .find(|item| item.bounds.contains(&position))
            .map(|item| item.page)
    }

    /// The rail, when this window mounts it and a document is open.
    pub(super) fn rail_element(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.options.thumbnails || self.document.is_none() {
            return None;
        }
        let entity = cx.entity();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let label = active.strings.text("sidebar.pages").to_owned();
        Some(
            div()
                .id("thumbnails")
                .role(Role::List)
                .aria_label(label)
                .flex_none()
                .w(px(WIDTH))
                .h_full()
                .overflow_hidden()
                .bg(theme.chrome)
                .border_r_1()
                .border_color(theme.border)
                .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(super::LINE));
                    viewer.rail.scroll -= f32::from(delta.y);
                    cx.notify();
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                        if let Some(page) = viewer.rail_page_at(event.position) {
                            viewer.input("thumbnail", serde_json::json!({"page": page}));
                            viewer.jump(page);
                            window.focus(&viewer.focus, cx);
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
                                entity.update(cx, |viewer, _| {
                                    viewer.prepare_rail(bounds, scale_factor)
                                })
                            }
                        },
                        move |_, (), window, cx| {
                            let mut painted = Vec::new();
                            let viewer = entity.read(cx);
                            let Some(document) = &viewer.document else {
                                return;
                            };
                            for item in &viewer.rail.items {
                                if item.page == viewer.page {
                                    let ring = Bounds::new(
                                        item.bounds.origin - point(px(3.0), px(3.0)),
                                        item.bounds.size + size(px(6.0), px(6.0)),
                                    );
                                    window.paint_quad(fill(ring, theme.primary));
                                }
                                window.paint_quad(fill(item.bounds, rgb(0xffffff)));
                                if let Some(key) = &item.key
                                    && let Some(image) = document.tiles.image(key)
                                    && window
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
                                    painted.push(key.clone());
                                }
                            }
                            entity.update(cx, |viewer, _| viewer.rail.painted = painted);
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        )
    }
}
