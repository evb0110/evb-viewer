//! One calm picture while pages pass faster than they can be drawn: an unbroken
//! paper strip in place of the page column, and one page number that stands still.
use super::{Frame, Placed, SHARPEN_FADE, TileKey, Viewer, stretched::StretchedPictures};
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    AnyElement, App, Bounds, FontFeatures, IntoElement, ParentElement, Pixels, SharedString,
    Styled, Window, div, px, rgb,
};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

/// Views a second, over `SPEED_WINDOW`. Above the first value no page can be
/// read. Below the second the eye can follow one.
const FAST: f64 = 6.0;
const SLOW: f64 = 4.0;
const SPEED_WINDOW: Duration = Duration::from_millis(100);
/// Without a move for this long, and in this many frames, the view no longer runs.
/// One slow frame can come before the moves it held up.
const STILL: Duration = Duration::from_millis(40);
const STILL_FRAMES: usize = 3;
/// Views a second. A page asked for now would be gone before it is drawn.
const PASSING: f64 = 15.0;
/// How long the strip waits for late pages: those coming next after the fast
/// motion, and those in view after the view stops.
const LATE: Duration = Duration::from_millis(400);
const NUMBER_EVERY: Duration = Duration::from_millis(100);
const EDGE_LIMIT: Duration = Duration::from_millis(33);
const REVEAL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(PartialEq, Eq)]
pub(super) enum Missing {
    Edge,
    Page,
}

impl Frame {
    /// Only a single, entirely absent row touching the entering edge can
    /// temporarily show paper. Never expose a patchwork or a substitute.
    pub(super) fn missing_rows(
        &mut self,
        page: &Placed,
        keys: &[TileKey],
        shown: &[(TileKey, Arc<gpui::RenderImage>)],
        height: i64,
        direction: i8,
    ) {
        let previous = self.waiting.replace(Missing::Page);
        if previous.is_some() || direction == 0 {
            return;
        }
        let absent = |key: &&TileKey| !shown.iter().any(|(ready, _)| ready == *key);
        let Some(key) = keys.iter().find(absent) else {
            return;
        };
        let row = key.rect[1];
        let top = page.origin.1 + i64::from(row);
        let bottom = top + i64::from(key.rect[3]);
        let at_edge = if direction > 0 {
            bottom >= height && top * 10 >= height * 7
        } else {
            top <= 0 && bottom * 10 <= height * 3
        };
        if at_edge
            && keys.iter().filter(|k| k.rect[1] == row).count() + shown.len() == keys.len()
            && shown.iter().all(|(k, _)| k.rect[1] != row)
        {
            self.waiting = Some(Missing::Edge);
        }
    }
}

#[derive(Default)]
pub(super) struct Quiet {
    moves: VecDeque<(Instant, f64)>,
    /// Scroll position and content height of the last frame.
    last: (f64, f64),
    moved: Option<Instant>,
    /// The last frame of a fast motion.
    hurried: Option<Instant>,
    still_frames: usize,
    pub(super) fast: bool,
    speed: f64,
    /// First frame with an exposed edge, and how many frames have used it.
    edge: Option<(Instant, u8)>,
    complete_since: Option<Instant>,
    revealed: Option<Instant>,
    pub(super) passing: bool,
    /// The strip covers the pages, or fades in to do so.
    pub(super) on: bool,
    /// Opacity of the strip. It runs both ways and evenly, as a curve would jump at its start.
    level: f32,
    stepped: Option<Instant>,
    /// Left and right edge of the widest row since the strip came.
    edges: Option<(Pixels, Pixels)>,
    number: Option<(Instant, SharedString)>,
    /// What the last frame showed: the strip fades in over it. One entry.
    pub(super) shown: StretchedPictures<Frame>,
}

/// What a frame paints of the state.
pub(super) struct Strip {
    opacity: f32,
    edges: (Pixels, Pixels),
    number: SharedString,
    widest: SharedString,
}

impl Quiet {
    /// Notes where the view is in this frame. `driven`: a wheel, trackpad or drag moves it.
    pub(super) fn observe(&mut self, now: Instant, top: f64, height: f64, view: f64, driven: bool) {
        let step = (top - self.last.0).abs();
        if !driven || height != self.last.1 {
            // A jump, a zoom or a new layout is no motion.
            self.moves.clear();
        } else if step > 0.5 {
            self.moves.push_back((now, step));
            self.moved = Some(now);
        }
        self.last = (top, height);
        while (self.moves.front()).is_some_and(|(at, _)| now.duration_since(*at) >= SPEED_WINDOW) {
            self.moves.pop_front();
        }
        let travelled: f64 = self.moves.iter().map(|(_, step)| step).sum();
        self.speed = travelled / view / SPEED_WINDOW.as_secs_f64();
        self.still_frames = if step > 0.5 { 0 } else { self.still_frames + 1 };
        let still = self.still_frames >= STILL_FRAMES
            && (self.moved).is_none_or(|at| now.duration_since(at) >= STILL);
        self.fast = !still && self.speed >= if self.fast { SLOW } else { FAST };
        if self.fast {
            self.hurried = Some(now);
        }
        self.passing = self.on && step > 0.5 && self.speed >= PASSING;
    }

    pub(super) fn waiting_for_edge(&self) -> bool {
        self.edge.is_some()
    }

    fn follow(&mut self, frame: &mut Frame, now: Instant, continuous: bool) {
        let sharp = continuous
            && self.fast
            && self.speed < PASSING
            && !frame.images.is_empty()
            && frame.fading.is_empty()
            && frame.refused.is_empty()
            && frame.damaged.is_empty();
        if sharp && !self.on && frame.waiting == Some(Missing::Edge) {
            let (since, frames) = self.edge.get_or_insert((now, 0));
            if *frames < 2 && now.duration_since(*since) < EDGE_LIMIT {
                *frames += 1;
                frame.shell_labels.clear();
                return;
            }
        }
        self.edge = None;
        // Require a full speed window of complete pages and several movements,
        // not repeated paints of a single view. Limit mid-scroll reveals to one a second.
        if sharp && self.on && frame.waiting.is_none() {
            let since = *self.complete_since.get_or_insert(now);
            if now.duration_since(since) >= SPEED_WINDOW
                && self.moves.len() >= 3
                && self
                    .revealed
                    .is_none_or(|t| now.duration_since(t) >= REVEAL_INTERVAL)
            {
                self.on = false;
                self.revealed = Some(now);
            }
        } else {
            self.complete_since = None;
        }
        if self.fast && frame.waiting.is_some() {
            self.on = true;
        }
    }
}

impl Viewer {
    pub(super) fn clear_quiet(&mut self) {
        self.quiet.shown.clear();
        let shown = std::mem::take(&mut self.quiet.shown);
        self.quiet = Quiet {
            shown,
            ..Quiet::default()
        };
        self.retire_stretched();
    }

    fn next_pages_ready(&self) -> bool {
        self.ahead.iter().take(self.near_ahead).all(|key| {
            self.document
                .as_ref()
                .is_some_and(|doc| doc.tiles.image(key).is_some())
        })
    }

    /// Decides whether the strip covers the pages, and turns `frame` into what is seen of them.
    pub(super) fn quieten(&mut self, frame: &mut Frame, now: Instant, cx: &App) {
        let late = |at: Option<Instant>| at.is_none_or(|at| now.duration_since(at) >= LATE);
        let settled = if frame.waiting.is_some() {
            late(self.quiet.moved)
        } else {
            // While the view runs out, the next page is there too, so that no empty
            // sheet follows the text.
            self.quiet.hurried >= self.quiet.moved
                || self.quiet.moves.is_empty()
                || self.next_pages_ready()
                || late(self.quiet.hurried)
        };
        if self.page_turn_hold.is_none() {
            self.quiet.follow(frame, now, self.continuous);
        }
        if !self.quiet.fast && settled {
            self.quiet.on = false;
        }
        // A slow frame lengthens a fade. It does not make it jump.
        let elapsed = (self.quiet.stepped.replace(now))
            .map_or(Duration::ZERO, |at| now.duration_since(at))
            .clamp(Duration::from_millis(8), SHARPEN_FADE / 4);
        let step = if cx.reduce_motion() {
            1.0
        } else {
            elapsed.div_duration_f32(SHARPEN_FADE)
        };
        self.quiet.level = if self.quiet.on {
            (self.quiet.level + step).min(1.0)
        } else {
            (self.quiet.level - step).max(0.0)
        };

        if self.quiet.on || self.quiet.level > 0.0 {
            for page in &frame.pages {
                let (left, right) = self.quiet.edges.unwrap_or((page.left(), page.right()));
                self.quiet.edges = Some((left.min(page.left()), right.max(page.right())));
            }
        } else {
            self.quiet.edges = None;
            self.quiet.number = None;
        }
        if self.quiet.on {
            // The new pages are not seen, so nothing may come back to them.
            self.last_complete_frame = None;
            let area = frame.area.take();
            *frame = Frame::default();
            if self.quiet.level < 1.0
                && let Some(shown) = self.quiet.shown.get_mut(0)
            {
                *frame = shown.place.sheets();
                let images = shown.images.iter().cloned();
                frame.images = images.map(|(at, image)| (at, image, None)).collect();
            }
            frame.area = area;
            frame.held = true;
        }
        if !self.quiet.on || self.quiet.level >= 1.0 {
            let images = frame.images.iter();
            let images = images.map(|(at, image, _)| (*at, Arc::clone(image)));
            self.quiet.shown.keep(0, frame.sheets(), images.collect());
        }
        if let Some(edges) = self.quiet.edges {
            let total = self.pages().len();
            let due = |(at, _): &(Instant, _)| now.duration_since(*at) >= NUMBER_EVERY;
            let text = format!("{} / {total}", self.page_text());
            if self.quiet.number.as_ref().is_none_or(due) {
                self.quiet.number = Some((now, text.into()));
            }
            let Some((_, number)) = self.quiet.number.clone() else {
                return;
            };
            let digits = "0".repeat(total.to_string().len());
            frame.strip = Some(Strip {
                opacity: self.quiet.level,
                edges,
                number,
                widest: format!("{digits} / {total}").into(),
            });
        }
    }
}

impl Frame {
    /// The page sheets of this frame, without their pictures.
    fn sheets(&self) -> Self {
        Self {
            zoom: self.zoom,
            pages: self.pages.clone(),
            shell_labels: self.shell_labels.clone(),
            ..Self::default()
        }
    }
}

impl Strip {
    pub(super) fn element(
        self,
        area: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let (theme, scale) = (Theme::new(active.dark), active.scale());
        let tabular = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
        // The number stands in the middle of what is seen of a wide page.
        let left = self.edges.0.max(area.left());
        let right = self.edges.1.min(area.right());
        let mut strip = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .opacity(self.opacity)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(left - area.left())
                    .w(right - left)
                    .bg(rgb(0xffffff))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .relative()
                            .px(px(14.0 * scale))
                            .py(px(6.0 * scale))
                            .rounded_full()
                            .bg(theme.overlay)
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(tokens::FONT_SIZE_SM * scale))
                            .text_color(theme.text)
                            .font_features(tabular)
                            .whitespace_nowrap()
                            // Room for the longest number: the pill never changes its width.
                            .child(div().opacity(0.0).child(self.widest))
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .px(px(14.0 * scale))
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .child(self.number),
                            ),
                    ),
            )
            .into_any_element();
        strip.prepaint_as_root(area.origin, area.size.into(), window, cx);
        strip
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Drag, scrollbar, tab::tests::editable_tab, tests::deliver_tiles};
    use super::*;
    use crate::layout::PageBox;
    use gpui::{
        Context, Entity, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext,
        point,
    };

    const TICK: Duration = Duration::from_millis(16);

    fn next(viewer: &mut Viewer, cx: &mut Context<Viewer>) -> Frame {
        let area = viewer.page_hitbox.as_ref().unwrap().bounds;
        viewer.prepare(area, viewer.scale_factor, false, cx)
    }

    /// A document whose first view is drawn.
    fn book(viewer: &mut Viewer, pages: usize, generation: &mut u64, cx: &mut Context<Viewer>) {
        let page = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let document = viewer.document.as_mut().unwrap();
        document.pages = vec![page; pages];
        document.pages_generation += 1;
        viewer.continuous = true;
        viewer.zoom = super::super::Zoom::Manual(1.0);
        next(viewer, cx);
        deliver_tiles(viewer, generation);
        let first = next(viewer, cx);
        assert!(!first.images.is_empty() && first.waiting.is_none());
    }

    fn wheel(viewer: &mut Viewer, dy: f32, cx: &mut Context<Viewer>) {
        let event = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(0.0), px(-dy))),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        };
        viewer.on_wheel(&event, cx);
    }

    /// The next frame, after the view moved by `dy`.
    fn tick(view: &Entity<Viewer>, dy: f32, cx: &mut VisualTestContext) -> Frame {
        cx.executor().advance_clock(TICK);
        view.update(cx, |viewer, cx| {
            if dy != 0.0 {
                wheel(viewer, dy, cx);
            }
            next(viewer, cx)
        })
    }

    /// A hard fling: a rise over a few frames, then momentum that runs out.
    fn fling() -> Vec<f32> {
        let mut speeds = vec![60.0, 240.0, 700.0, 1500.0, 3000.0];
        while *speeds.last().unwrap() > 1.0 {
            speeds.push(speeds.last().unwrap() * 0.92);
        }
        speeds.extend([0.0; 30]);
        speeds
    }

    #[gpui::test]
    fn a_repaint_in_a_wheel_pause_leaves_the_reader_free_for_zoom(cx: &mut TestAppContext) {
        // Mid-document and at the bottom, where there is nothing left to prefetch.
        for (distance, more) in [(120., true), (10_000., false)] {
            let (dir, view, cx) = editable_tab("scroll-zoom", cx);
            let area = Bounds::new(point(px(0.), px(0.)), gpui::size(px(1250.), px(750.)));
            view.update(cx, |viewer, cx| {
                viewer.continuous = true;
                viewer.zoom = super::super::Zoom::Manual(2.);
                viewer.jump(1);
                viewer.prepare(area, 2., false, cx);
                wheel(viewer, distance, cx);
                viewer.prepare(area, 2., false, cx);
            });
            // Pressing the zoom modifier repaints the old scale before the
            // shortcut arrives, after the speed samples have expired.
            cx.executor().advance_clock(Duration::from_millis(150));
            view.update(cx, |viewer, cx| {
                viewer.prepare(area, 2., false, cx);
                deliver_tiles(viewer, &mut 1000);
                let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                assert!(tiles.next_base_request(2000).is_none());
                if more {
                    assert!(tiles.next_ahead_request(2001, &viewer.ledger).is_some());
                    viewer.zoom_to(super::super::Zoom::Manual(1.8), viewer.centre());
                    viewer.prepare(area, 2., false, cx);
                    let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                    assert!(tiles.next_visible_request(2002, &viewer.ledger).is_some());
                }
            });
            if !more {
                // At the bottom, no read-ahead can mask an eligible underlay.
                cx.executor().advance_clock(Duration::from_millis(51));
                view.update(cx, |viewer, cx| {
                    viewer.prepare(area, 2., false, cx);
                    deliver_tiles(viewer, &mut 3000);
                    let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                    assert!(tiles.next_base_request(4000).is_some());
                });
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn slowing_down_reveals_a_sharp_scan_before_the_second_screen_arrives(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("scroll-near", cx);
        let area = Bounds::new(point(px(0.), px(0.)), gpui::size(px(1250.), px(750.)));
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.pages.truncate(1);
            doc.pages[0].view_box[3] = 2400.;
            doc.pages_generation += 1;
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(2.);
            viewer.jump(1);
            viewer.prepare(area, 2., false, cx);
            wheel(viewer, 2640., cx);
            assert!(viewer.prepare(area, 2., false, cx).strip.is_some());
        });
        cx.executor().advance_clock(Duration::from_millis(110));
        view.update(cx, |viewer, cx| {
            wheel(viewer, 20., cx);
            viewer.prepare(area, 2., false, cx);
            let mut id = 1000;
            deliver_tiles(viewer, &mut id);
            assert!(viewer.prepare(area, 2., false, cx).held);
            // Answer only rows intersecting the next 1500 device pixels.
            let page = &viewer.place(viewer.geometry.as_ref().unwrap(), 2.)[0];
            let end = 3000 - page.origin.1;
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            loop {
                let key = tiles.next_ahead_request(id, &viewer.ledger).unwrap();
                if i64::from(key.rect[1]) >= end {
                    break;
                }
                tiles.delivered(id, true, &mut viewer.ledger);
                let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                tiles.uploaded(&key, image, &mut viewer.ledger);
                id += 1;
            }
            let revealed = viewer.prepare(area, 2., false, cx);
            assert!(!revealed.held && !revealed.images.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_screen_and_a_half_of_wheel_travel_can_cross_into_a_sharp_page(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("scroll-ahead", cx);
        view.update(cx, |viewer, cx| {
            let area = Bounds::new(point(px(0.), px(0.)), gpui::size(px(1250.), px(750.)));
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(2.);
            viewer.jump(1);
            viewer.prepare(area, 2., false, cx);
            wheel(viewer, 120., cx);
            viewer.prepare(area, 2., false, cx);

            // Finish everything the reader could draw before a long decode.
            let mut id = 1000;
            deliver_tiles(viewer, &mut id);
            let tiles = &mut viewer.document.as_mut().unwrap().tiles;
            while let Some(key) = tiles
                .next_base_request(id)
                .or_else(|| tiles.next_ahead_request(id, &viewer.ledger))
            {
                tiles.delivered(id, true, &mut viewer.ledger);
                let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                tiles.uploaded(&key, image, &mut viewer.ledger);
                id += 1;
            }

            // No further replies during the burst. The full visible rows of
            // both the outgoing and the incoming page must already be sharp.
            wheel(viewer, 1125., cx);
            let frame = viewer.prepare(area, 2., false, cx);
            assert!(frame.strip.is_none() && frame.waiting.is_none());
            assert_eq!(frame.pages.len(), 2);
            assert!(!frame.images.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_late_edge_keeps_sharp_rows_for_two_frames_only(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-edge", cx);
        let area = Bounds::new(point(px(0.), px(0.)), gpui::size(px(1250.), px(750.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.continuous = true;
                viewer.zoom = super::super::Zoom::Manual(2.);
                viewer.jump(1);
                viewer.prepare(area, 2., false, cx);
                wheel(viewer, 240., cx);
                viewer.prepare(area, 2., false, cx);
                deliver_tiles(viewer, &mut 1000);
                let frame = viewer.prepare(area, 2., false, cx);
                let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                viewer.painted(keys, false, window, cx);
                // Three refreshes during continuous travel, with no new replies.
                for dy in [225., 5.] {
                    wheel(viewer, dy, cx);
                    let frame = viewer.prepare(area, 2., false, cx);
                    assert!(frame.strip.is_none(), "only the entering edge is late");
                    assert!(!frame.images.is_empty() && frame.fading.is_empty());
                    assert!(frame.shell_labels.is_empty());
                    let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                    viewer.painted(keys, false, window, cx);
                }
                wheel(viewer, 5., cx);
                let frame = viewer.prepare(area, 2., false, cx);
                assert!(frame.strip.is_some(), "a persistent gap needs the strip");
            })
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sharp_pages_return_during_a_continuing_fast_scroll(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-recover", cx);
        let mut id = 1000;
        view.update(cx, |viewer, cx| book(viewer, 100, &mut id, cx));
        let height = view.read_with(cx, |viewer, _| viewer.viewport.1 as f32);
        assert!(tick(&view, height * 0.75, cx).strip.is_some());
        let mut visible = false;
        for _ in 0..40 {
            view.update(cx, |viewer, cx| {
                deliver_tiles(viewer, &mut id);
                let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                while let Some(key) = tiles.next_ahead_request(id, &viewer.ledger) {
                    tiles.delivered(id, true, &mut viewer.ledger);
                    let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                    tiles.uploaded(&key, image, &mut viewer.ledger);
                    id += 1;
                }
                cx.notify();
            });
            let frame = tick(&view, height * 0.11, cx);
            if frame.strip.is_none() {
                assert!(!frame.images.is_empty());
                visible = true;
                break;
            }
        }
        assert!(visible, "the wheel need not stop to see complete pages");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_fling_over_late_pages_turns_quiet_once_and_shows_text_once(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-fling", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| book(viewer, 600, &mut generation, cx));
        let mut before = tick(&view, 0.0, cx);
        let (mut levels, mut numbers) = (Vec::new(), Vec::new());
        for (n, dy) in fling().into_iter().enumerate() {
            let frame = tick(&view, dy, cx);
            let level = frame.strip.as_ref().map_or(0.0, |strip| strip.opacity);
            view.update(cx, |viewer, _| {
                if viewer.quiet.on {
                    let centre = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                    let text = &viewer.document.as_ref().unwrap().text;
                    assert!(text.pdf_point(centre).is_none());
                    assert!(frame.held);
                    if level < 1.0 {
                        assert_eq!(frame.pages, before.pages, "what was shown stands still");
                        assert!(Arc::ptr_eq(&frame.images[0].1, &before.images[0].1));
                    } else {
                        assert!(frame.pages.is_empty() && frame.images.is_empty());
                        assert!(frame.shell_labels.is_empty());
                    }
                    let number = frame.strip.as_ref().unwrap().number.clone();
                    assert!(number.ends_with(" / 600"), "{number}");
                    numbers.push(number);
                } else {
                    assert!(level == 0.0 || frame.waiting.is_none() && !frame.images.is_empty());
                    before = frame;
                }
                // The engine draws every third view in time.
                if n % 3 == 0 {
                    deliver_tiles(viewer, &mut generation);
                }
            });
            levels.push(level);
        }
        let changes =
            |from: fn(f32, f32) -> bool| levels.windows(2).filter(|at| from(at[0], at[1])).count();
        assert_eq!(changes(|a, b| a == 0.0 && b > 0.0), 1, "{levels:?}");
        assert_eq!(changes(|a, b| a == 1.0 && b < 1.0), 1, "{levels:?}");
        assert_eq!(changes(|a, b| (a - b).abs() > 0.26), 0, "{levels:?}");
        assert_eq!(levels.last(), Some(&0.0));
        let frames = numbers.len();
        numbers.dedup();
        assert!(
            numbers.len() > 3 && numbers.len() <= frames / 6,
            "{numbers:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With a second clock a slow computer would end a gesture that its frames still follow.
    #[gpui::test]
    fn a_gesture_and_its_frames_share_one_clock(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-clock", cx);
        view.update(cx, |viewer, cx| {
            book(viewer, 600, &mut 1000, cx);
            wheel(viewer, 20.0, cx);
            assert!(viewer.wheel.motion(cx.background_executor().now()).moving);
            let pinch = gpui::PinchEvent {
                delta: 0.1,
                ..Default::default()
            };
            viewer.on_pinch(&pinch, cx);
            next(viewer, cx);
            assert!(viewer.zoom_settles.is_some(), "the fingers may go on");
        });
        cx.executor().advance_clock(Duration::from_millis(250));
        view.update(cx, |viewer, cx| {
            assert!(
                !viewer.wheel.motion(cx.background_executor().now()).moving,
                "the gesture has ended"
            );
            next(viewer, cx);
            assert!(viewer.zoom_settles.is_none(), "the zoom has ended");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn ready_pages_jumps_and_a_late_page_at_reading_speed_stay_as_they_are(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-never", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| book(viewer, 600, &mut generation, cx));
        let mut late = 0;
        for _ in 0..60 {
            // 1,250 pixels a second, and an engine that never answers.
            let frame = tick(&view, 20.0, cx);
            assert!(frame.strip.is_none());
            late += frame.shell_labels.len();
        }
        assert!(late > 0, "a late page shows its number");
        for page in [300, 400, 500] {
            view.update(cx, |viewer, _| viewer.jump(page));
            assert!(tick(&view, 0.0, cx).strip.is_none(), "a jump is no motion");
        }

        view.update(cx, |viewer, cx| book(viewer, 3, &mut generation, cx));
        for page in [1, 2, 3, 1] {
            view.update(cx, |viewer, _| viewer.jump(page));
            tick(&view, 0.0, cx);
            view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
            assert!(tick(&view, 0.0, cx).waiting.is_none());
        }
        // A jump ends the wheel's motion. This is a new one.
        view.update(cx, |viewer, _| viewer.wheel = Default::default());
        let mut fast = 0;
        for dy in [300.0, 500.0, 400.0, 200.0, -300.0, -500.0, -600.0] {
            let frame = tick(&view, dy, cx);
            view.update(cx, |viewer, _| fast += usize::from(viewer.quiet.fast));
            assert!(frame.strip.is_none() && !frame.images.is_empty());
        }
        assert!(fast > 3, "{fast}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_thumb_drag_is_quiet_and_late_pages_show_their_numbers_after_it(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-drag", cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        view.update(cx, |viewer, cx| {
            book(viewer, 600, &mut 1000, cx);
            viewer.drag = Some(Drag::Thumb(scrollbar::Axis::Vertical, 5.0));
        });
        for n in 0..12 {
            cx.executor().advance_clock(TICK);
            let (strip, asks) = view.update(cx, |viewer, cx| {
                viewer.scroll_by(0.0, 4000.0);
                (next(viewer, cx).strip.unwrap(), viewer.engine_asks(cx))
            });
            assert_eq!(strip.opacity, 1.0, "reduced motion has no fade");
            assert_eq!(
                asks.pages,
                n == 0,
                "these pages are gone before they are drawn"
            );
            view.update(cx, |viewer, cx| {
                assert!(
                    viewer.scrollbar_bubble(cx).is_none(),
                    "one number is enough"
                );
            });
        }
        // Let go, and the engine does not answer.
        view.update(cx, |viewer, _| viewer.drag = None);
        let mut waited = TICK;
        let frame = loop {
            let frame = tick(&view, 0.0, cx);
            if frame.strip.is_none() {
                break frame;
            }
            waited += TICK;
        };
        assert!(!frame.shell_labels.is_empty());
        assert!(waited >= LATE && waited < LATE + TICK * 2, "{waited:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_toolbar_shows_the_page_of_its_own_frame_in_a_fling(cx: &mut TestAppContext) {
        use super::super::layout::ViewMode;
        let (dir, view, cx) = editable_tab("quiet-toolbar", cx);
        for (mode, rotation) in [
            (ViewMode::Single, 0),
            (ViewMode::Facing, 0),
            (ViewMode::Facing, 90),
        ] {
            view.update(cx, |viewer, cx| {
                viewer.view_mode = mode;
                viewer.rotation = rotation;
                book(viewer, 600, &mut 1000, cx);
                viewer.zoom = super::super::Zoom::Manual(0.4);
                viewer.jump(1);
                // A jump ends the wheel's motion. This is a new one.
                viewer.wheel = Default::default();
            });
            let mut pages = Vec::new();
            let mut saw_strip = false;
            for dy in [0.0, 300.0, 900.0, 1500.0, 1500.0, 900.0] {
                cx.executor().advance_clock(TICK);
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        wheel(viewer, dy, cx);
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                let (shown, page, quiet) = cx.read(|cx| {
                    let viewer = view.read(cx);
                    (viewer.drawn_place().0, viewer.page, viewer.quiet.on)
                });
                saw_strip |= quiet;
                assert!(
                    shown.ends_with(&format!(" page {page}")),
                    "{mode:?} {rotation}: the toolbar shows {shown}, the pages are at {page}"
                );
                pages.push(page);
            }
            assert!(
                saw_strip,
                "{mode:?} {rotation}: fling never showed the strip"
            );
            assert!(pages.last().unwrap() > &(pages[0] + 4), "{pages:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_strip_is_as_wide_as_the_row_of_a_turned_two_page_view(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-row", cx);
        view.update(cx, |viewer, cx| {
            viewer.view_mode = super::super::layout::ViewMode::Facing;
            viewer.rotation = 90;
            book(viewer, 600, &mut 1000, cx);
            viewer.zoom = super::super::Zoom::Manual(0.4);
        });
        let row = tick(&view, 0.0, cx).pages;
        let left = row
            .iter()
            .map(|page| page.left())
            .fold(px(f32::MAX), Pixels::min);
        let right = row
            .iter()
            .map(|page| page.right())
            .fold(px(0.0), Pixels::max);
        assert!(right - left > row[0].size.width * 2.0);
        for _ in 0..12 {
            let frame = tick(&view, 3000.0, cx);
            assert_eq!(frame.strip.unwrap().edges, (left, right));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_picture_a_fling_fades_from_leaves_the_window_once(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-images", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| book(viewer, 600, &mut generation, cx));
        let first = {
            let image = &tick(&view, 0.0, cx).images[0].1;
            (image.id, Arc::downgrade(image))
        };
        let mut dropped = 0;
        for dy in fling() {
            let frame = tick(&view, dy, cx);
            let keys = (frame.images.into_iter())
                .filter_map(|(_, _, key)| key)
                .collect();
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let gone = viewer.painted(keys, false, window, cx);
                    dropped += gone.iter().filter(|image| image.id == first.0).count();
                    deliver_tiles(viewer, &mut generation);
                });
            });
        }
        // The page cache may still keep it. Nothing else does.
        assert_eq!(dropped, usize::from(first.1.upgrade().is_none()));
        view.update(cx, |viewer, _| {
            let shown = viewer.quiet.shown.get_mut(0).unwrap();
            assert!(!shown.images.is_empty());
            assert!((shown.images.iter()).all(|(_, image)| Arc::strong_count(image) > 1));
            viewer.clear_quiet();
            assert!(viewer.quiet.shown.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn quiet_strip_does_not_exit_on_same_key_disk_preview(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-disk-preview", cx);
        let mut generation = 1000;
        let small = PageBox {
            view_box: [0.0, 0.0, 128.0, 192.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![small; 20];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.scale_factor = 1.0;
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
            // Put the quiet strip up as if after a fast fling, then stop on a cold page.
            viewer.quiet.on = true;
            viewer.quiet.fast = false;
            viewer.quiet.moved = Some(cx.background_executor().now());
            viewer.jump(10);
            let area = viewer.page_hitbox.as_ref().unwrap().bounds;
            viewer.prepare(area, 1.0, false, cx);
            let same_keys: Vec<_> = viewer
                .planned
                .iter()
                .chain(&viewer.ahead)
                .cloned()
                .collect();
            assert!(!same_keys.is_empty());
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            for key in same_keys {
                let disk_img =
                    crate::viewport::page_picture(image::RgbaImage::new(key.rect[2], key.rect[3]))
                        .unwrap();
                assert!(
                    doc.tiles
                        .insert_cached_thumbnail(key, disk_img, &mut viewer.ledger)
                );
            }
            viewer.planned.clear();
            viewer.ahead.clear();
            let frame = viewer.prepare(area, 1.0, false, cx);
            assert!(
                viewer.quiet.on && frame.held,
                "quiet strip must not drop onto a same-key disk preview"
            );
            // Deliver all sharp visible tiles (loop since in_flight limit may batch).
            for _ in 0..32 {
                deliver_tiles(viewer, &mut generation);
                if viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .tiles
                    .all_ready(&viewer.planned)
                {
                    break;
                }
            }
            let sharp = viewer.prepare(area, 1.0, false, cx);
            assert!(
                !viewer.quiet.on && sharp.waiting.is_none() && !sharp.images.is_empty(),
                "quiet strip must exit once sharp engine pixels arrive"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
