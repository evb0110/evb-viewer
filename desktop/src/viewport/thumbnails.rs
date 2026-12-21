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
//!
//! Page operations (M18) act on the rail's selection: the platform's primary modifier toggles a page,
//! Shift takes a range, a drag moves the selection (or the page dragged) to the slot it is dropped in,
//! Delete removes the targets and Alt+Up or Alt+Down moves them one place. A right-click opens the
//! command list on that page, or on the selection when it holds the page.
use super::{Placed, Viewer, pages::Selection};
use crate::{
    layout::pixel_grid,
    shell::{settings::Settings, theme::Theme},
    tiles::{self, TileKey},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollEvent, Window, canvas, div, fill,
    point, prelude::*, px, rgb, size,
};

/// Margin around and between thumbnails, logical pixels.
const MARGIN: f32 = 10.0;
const GAP: f32 = 12.0;
/// How far a press moves before it is a drag, logical pixels.
const DRAG_START: f32 = 6.0;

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
    /// The pages page operations act on (M18).
    pub(super) selection: Selection,
    /// Every thumbnail's top and height in rail content pixels, for a drop.
    tops: Vec<(f64, f64)>,
    /// A press on a thumbnail: its page and where it started, window logical.
    press: Option<(usize, Point<Pixels>)>,
    /// A drag in progress: the zero-based slot it would drop into.
    dropping: Option<u32>,
    /// The press that ended a drag also ends in a click: that click does nothing.
    dragged: bool,
    /// Where the rail shows, window logical: the lanes clip a thumbnail to it.
    shown: Option<Bounds<Pixels>>,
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

    /// The rail's own window logical bounds, for the lanes.
    pub(super) fn logged_bounds(&self) -> Option<[f32; 4]> {
        let b = self.shown?;
        Some([b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from))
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

    /// The slot before which a drop at rail content height `y` lands, zero-based.
    fn slot_at(&self, y: f64) -> u32 {
        self.tops
            .iter()
            .position(|(top, height)| y < top + height / 2.0)
            .unwrap_or(self.tops.len()) as u32
    }
}

impl Viewer {
    /// Lays out the rail in `bounds` and decides which thumbnails it wants.
    /// Returns whether the visible thumbnails changed since the last layout.
    fn prepare_rail(&mut self, bounds: Bounds<Pixels>, scale_factor: f32) -> bool {
        self.rail.shown = Some(bounds);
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
        self.rail.tops = tops
            .iter()
            .map(|(top, height, _)| (*top, *height))
            .collect();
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

    fn rail_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shell::commands::{Action, Origin};
        let count = self.pages().len();
        let m = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let target = self.document.as_ref().map(|doc| doc.id);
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
        if count == 0 || m.modified() {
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
        let selected_word = active.strings.text("pageOps.selectPageTooltip").to_owned();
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
                    .aria_description(if self.rail.selection.pages.contains(&page) {
                        selected_word.clone()
                    } else {
                        String::new()
                    })
                    // The rail takes the keys after a click.
                    .on_mouse_down(MouseButton::Left, {
                        let focus = focus.clone();
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.focus(&focus, cx);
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
                            viewer.page_menu(Some(page), event.position, window, cx);
                        }),
                    )
                    .on_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                        if std::mem::take(&mut viewer.rail.dragged) {
                            return;
                        }
                        let modifiers = event.modifiers();
                        viewer.rail.selection.click(page, modifiers);
                        // The selection shows: the next settled frame is a new rest.
                        viewer.rested = false;
                        if !(modifiers.shift || modifiers.control || modifiers.platform) {
                            viewer.sidebar_jump(page, cx)
                        }
                        cx.notify();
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
                .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                    let Some((_, start)) = viewer.rail.press else {
                        return;
                    };
                    if !event.dragging() {
                        viewer.rail.press = None;
                        viewer.rail.dropping = None;
                        return;
                    }
                    let moved = event.position - start;
                    if viewer.rail.dropping.is_none()
                        && f32::from(moved.x).hypot(f32::from(moved.y)) < DRAG_START
                    {
                        return;
                    }
                    let y = f64::from(f32::from(event.position.y - viewer.rail.origin.y))
                        + f64::from(viewer.rail.scroll);
                    viewer.rail.dropping = Some(viewer.rail.slot_at(y));
                    cx.notify();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                        let press = viewer.rail.press.take();
                        let Some(slot) = viewer.rail.dropping.take() else {
                            return;
                        };
                        viewer.rail.dragged = true;
                        let Some((page, _)) = press else {
                            return;
                        };
                        // A drag of a selected page moves the selection, any other only itself.
                        let targets = viewer.page_targets_at(page);
                        viewer.drop_pages(targets, slot, cx);
                        cx.notify();
                    }),
                )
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
                            let dropping = viewer.rail.dropping;
                            for item in &viewer.rail.items {
                                if viewer.rail.selection.pages.contains(&item.page) {
                                    let ring = Bounds::new(
                                        item.bounds.origin - point(px(5.0), px(5.0)),
                                        item.bounds.size + size(px(10.0), px(10.0)),
                                    );
                                    window.paint_quad(fill(ring, theme.selected));
                                }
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
                                // The slot a drop lands in: a bar above its page, or below the last.
                                let bar = |y: Pixels| {
                                    Bounds::new(
                                        point(item.bounds.origin.x, y - px(2.0)),
                                        size(item.bounds.size.width, px(4.0)),
                                    )
                                };
                                if dropping == Some(item.page as u32 - 1) {
                                    window.paint_quad(fill(
                                        bar(item.bounds.origin.y - px(GAP / 2.0)),
                                        theme.primary,
                                    ));
                                } else if dropping == Some(item.page as u32)
                                    && item.page == viewer.rail.tops.len()
                                {
                                    window.paint_quad(fill(
                                        bar(item.bounds.bottom() + px(GAP / 2.0)),
                                        theme.primary,
                                    ));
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
