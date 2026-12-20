//! The thumbnail rail (M15): one small raster per page, requested through
//! the document's tile cache after every visible page tile (section 5.5,
//! demand-first thumbnails), so it shares the view's ledger share and its
//! tiles retire with the rest. `rail_element` is the one mount point: the
//! per-tab sidebar (M14) shows it as its page list while no query narrows it.
//!
//! The rail takes the keyboard (M16, AT03): Up and Down, Page Up and Page
//! Down, Home and End go to another page as a click does, the rail follows
//! the page, and the current thumbnail is the focused rail's active
//! descendant with its page number and the page count.
use super::{Placed, Viewer};
use crate::{
    layout::pixel_grid,
    shell::{settings::Settings, theme::Theme},
    tiles::{self, TileKey},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, KeyDownEvent, MouseButton, Pixels, Point, Role,
    ScrollEvent, Window, canvas, div, fill, point, prelude::*, px, rgb, size,
};

/// Margin around and between thumbnails, logical pixels.
const MARGIN: f32 = 10.0;
const GAP: f32 = 12.0;

#[derive(Clone)]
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
    origin: Point<Pixels>,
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

    /// The rail is not shown: it wants no thumbnails.
    pub(super) fn hide(&mut self) {
        self.items.clear();
        self.wanted.clear();
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Viewer {
    /// Lays out the rail in `bounds` and decides which thumbnails it wants.
    /// Returns whether the visible thumbnails changed since the last layout.
    fn prepare_rail(&mut self, bounds: Bounds<Pixels>, scale_factor: f32) -> bool {
        let sf = f64::from(scale_factor);
        let inner = f64::from(f32::from(bounds.size.width) - 2.0 * MARGIN).max(1.0);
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
            // A thumbnail is one tile: the sidebar is narrower than any tile size.
            let key = tiles::grid(grid.pixel_width, grid.pixel_height, full, self.options.tile)
                .first()
                .and_then(|rect| self.key(&placed, *rect));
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
        let changed = self.rail.origin != bounds.origin
            || self.rail.items.len() != items.len()
            || self
                .rail
                .items
                .iter()
                .zip(&items)
                .any(|(a, b)| a.page != b.page || a.bounds != b.bounds);
        self.rail.origin = bounds.origin;
        self.rail.items = items;
        self.rail.wanted = wanted;
        changed
    }

    fn rail_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.pages().len();
        if count == 0 || event.keystroke.modifiers.modified() {
            return;
        }
        let page = self.page;
        let target = match event.keystroke.key.as_str() {
            "down" | "right" => page + 1,
            "up" | "left" => page.saturating_sub(1),
            "pagedown" => page + 5,
            "pageup" => page.saturating_sub(5),
            "home" => 1,
            "end" => count,
            _ => return,
        };
        self.sidebar_jump(target.clamp(1, count), cx);
        cx.stop_propagation();
    }

    /// The thumbnails of the open document, as the sidebar's page list.
    pub(super) fn rail_element(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let document = self.document.as_ref()?;
        let focus = self.tab.sidebar.as_ref()?.focuses.rail.clone();
        let count = self.pages().len();
        let entity = cx.entity();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let page_word = active.strings.text("annotations.page").to_owned();
        let label = active.strings.text("sidebar.pages").to_owned();
        // One accessible, clickable item per thumbnail of the last layout.
        let items: Vec<_> = self
            .rail
            .items
            .iter()
            .map(|item| {
                let page = item.page;
                let name = match document.labels.label(page) {
                    Some(printed) if printed != page.to_string() => {
                        format!("{page_word} {printed} ({page})")
                    }
                    _ => format!("{page_word} {page}"),
                };
                let at = item.bounds.origin - self.rail.origin;
                div()
                    .id(("thumbnail", page))
                    .role(Role::ListItem)
                    .aria_label(name)
                    .aria_selected(page == self.page)
                    // AccessKit counts positions from 0 and reads the
                    // size from the list.
                    .aria_position_in_set(page - 1)
                    .when(page == self.page, |item| item.aria_active_descendant())
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .w(item.bounds.size.width)
                    .h(item.bounds.size.height)
                    .cursor_pointer()
                    // The rail takes the keys after a click.
                    .on_mouse_down(MouseButton::Left, {
                        let focus = focus.clone();
                        move |_, window, cx| window.focus(&focus, cx)
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        viewer.sidebar_jump(page, cx)
                    }))
            })
            .collect();
        Some(
            div()
                .id("thumbnails")
                .role(Role::List)
                .aria_label(label)
                .aria_size_of_set(count)
                .track_focus(&focus)
                .on_key_down(cx.listener(Self::rail_key))
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(super::LINE));
                    viewer.rail.scroll -= f32::from(delta.y);
                    cx.notify();
                }))
                .child(
                    canvas(
                        {
                            let entity = entity.clone();
                            move |bounds, window, cx| {
                                let scale_factor = window.scale_factor();
                                entity.update(cx, |viewer, cx| {
                                    if viewer.prepare_rail(bounds, scale_factor) {
                                        // The accessible items follow the new layout.
                                        cx.notify();
                                    }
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
                    .absolute()
                    .size_full(),
                )
                .children(items)
                .into_any_element(),
        )
    }
}
