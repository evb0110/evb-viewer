//! Calm navigation while pages pass faster than they can be drawn: missing
//! pages show neutral sheets page by page, complete sharp pages always paint,
//! and one page-number overlay stands still independently.
use super::{Frame, SHARPEN_FADE, Viewer};
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    AnyElement, App, Bounds, FontFeatures, IntoElement, ParentElement, Pixels, SharedString,
    Styled, Window, div, px,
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
    pub(super) passing: bool,
    /// Missing pages show bare sheets and the page-number overlay stays up.
    pub(super) on: bool,
    /// Opacity of the page-number overlay. It runs both ways and evenly, as a curve would jump at its start.
    level: f32,
    stepped: Option<Instant>,
    /// Left and right edge of the widest row since the overlay came.
    edges: Option<(Pixels, Pixels)>,
    number: Option<(Instant, SharedString)>,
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
        let speed = travelled / view / SPEED_WINDOW.as_secs_f64();
        self.still_frames = if step > 0.5 { 0 } else { self.still_frames + 1 };
        let still = self.still_frames >= STILL_FRAMES
            && (self.moved).is_none_or(|at| now.duration_since(at) >= STILL);
        self.fast = !still && speed >= if self.fast { SLOW } else { FAST };
        if self.fast {
            self.hurried = Some(now);
        }
        self.passing = self.on && step > 0.5 && speed >= PASSING;
    }
}

impl Viewer {
    pub(super) fn clear_quiet(&mut self) {
        self.quiet = Quiet::default();
    }

    fn next_pages_ready(&self) -> bool {
        self.ahead.iter().take(self.near_ahead).all(|key| {
            self.document
                .as_ref()
                .is_some_and(|doc| doc.tiles.image(key).is_some())
        })
    }

    /// Updates whether missing pages show neutral sheets and the page-number
    /// overlay stays up. Complete sharp pages are always painted regardless.
    pub(super) fn update_quiet(&mut self, waiting: bool, holding: bool, now: Instant) -> bool {
        let late = |at: Option<Instant>| at.is_none_or(|at| now.duration_since(at) >= LATE);
        let settled = if waiting {
            late(self.quiet.moved)
        } else {
            // While the view runs out, keep the overlay steady until the next
            // pages are ready or motion settles.
            self.quiet.hurried >= self.quiet.moved
                || self.quiet.moves.is_empty()
                || self.next_pages_ready()
                || late(self.quiet.hurried)
        };
        if self.quiet.fast {
            self.quiet.on |= waiting && !holding;
        } else if settled {
            self.quiet.on = false;
        }
        self.quiet.on
    }

    /// Updates the independent page-number overlay without touching painted pages.
    pub(super) fn quieten(&mut self, frame: &mut Frame, now: Instant, cx: &App) {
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
    use crate::tiles::TileKey;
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
        assert!(!first.images.is_empty() && !first.waiting);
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
            let sharp_now = viewer.prepare(area, 2., false, cx);
            assert!(
                !sharp_now.held && !sharp_now.images.is_empty() && viewer.quiet.on,
                "complete sharp scan paints at once while the overlay waits for near-ahead"
            );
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
            assert!(!viewer.quiet.on && !revealed.held && !revealed.images.is_empty());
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
            assert!(frame.strip.is_none() && !frame.waiting);
            assert_eq!(frame.pages.len(), 2);
            assert!(!frame.images.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_fling_over_late_pages_turns_quiet_once_and_shows_text_once(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-fling", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| book(viewer, 600, &mut generation, cx));
        let _ = tick(&view, 0.0, cx);
        let (mut levels, mut numbers) = (Vec::new(), Vec::new());
        for (n, dy) in fling().into_iter().enumerate() {
            let frame = tick(&view, dy, cx);
            let level = frame.strip.as_ref().map_or(0.0, |strip| strip.opacity);
            view.update(cx, |viewer, _| {
                if viewer.quiet.on {
                    assert!(!frame.held);
                    assert!(!frame.pages.is_empty());
                    assert!(frame.shell_labels.is_empty());
                    if frame.images.is_empty() {
                        let centre = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                        let text = &viewer.document.as_ref().unwrap().text;
                        assert!(text.pdf_point(centre).is_none());
                    }
                    let number = frame.strip.as_ref().unwrap().number.clone();
                    assert!(number.ends_with(" / 600"), "{number}");
                    numbers.push(number);
                } else {
                    assert!(level == 0.0 || !frame.waiting && !frame.images.is_empty());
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
            assert!(!tick(&view, 0.0, cx).waiting);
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
                !viewer.quiet.on && !sharp.waiting && !sharp.images.is_empty(),
                "quiet strip must exit once sharp engine pixels arrive"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Pre-renders exact sharp tiles for `pages` and returns to `return_page`
    /// with a fresh wheel so a subsequent fast scroll crosses ready pages.
    fn warm_pages(
        view: &Entity<Viewer>,
        pages: &[usize],
        return_page: usize,
        generation: &mut u64,
        cx: &mut VisualTestContext,
    ) {
        let was_continuous = cx.read(|cx| view.read(cx).continuous);
        // Warm each requested page in single-page mode so taller test
        // viewports never spill partial tiles onto the next unrequested page.
        view.update(cx, |viewer, _| {
            viewer.continuous = false;
        });
        for &page in pages {
            let mut scroll_top = 0.0;
            loop {
                let max_top = view.update(cx, |viewer, cx| {
                    if scroll_top == 0.0 {
                        viewer.jump(page);
                    } else {
                        viewer.scroll.top = scroll_top;
                    }
                    next(viewer, cx);
                    for _ in 0..32 {
                        deliver_tiles(viewer, generation);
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
                    viewer
                        .geometry
                        .as_ref()
                        .map_or(0.0, |g| (g.content_height - g.viewport_height).max(0.0))
                });
                let frame = tick(view, 0.0, cx);
                assert!(!frame.waiting && !frame.images.is_empty(), "page {page}");
                let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        let _ = viewer.painted(keys, false, window, cx);
                    });
                });
                if scroll_top >= max_top - 0.5 {
                    break;
                }
                let step = cx.read(|cx| (view.read(cx).viewport.1 * 0.8).max(1.0));
                scroll_top = (scroll_top + step).min(max_top);
            }
        }
        view.update(cx, |viewer, cx| {
            viewer.continuous = was_continuous;
            viewer.jump(return_page);
            viewer.clear_page_turn_hold();
            viewer.wheel = Default::default();
            viewer.clear_quiet();
            next(viewer, cx);
        });
    }

    #[gpui::test]
    fn fast_scroll_over_ready_pages_paints_sharp_even_after_quiet_starts(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-ready-pages", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(0.75);
        });
        // Warm pages 8..=10 at 0.75x (fits well inside the 64 MiB retained cap at 2x HiDPI),
        // leaving pages 2..=7 cold so fast scroll turns quiet on first.
        warm_pages(&view, &[8, 9, 10], 1, &mut generation, cx);
        // Trigger fast scroll over cold pages 2..=7 so quiet.on latches true.
        for dy in [500.0, 900.0, 1100.0, 1100.0] {
            tick(&view, dy, cx);
        }
        assert!(
            cx.read(|cx| view.read(cx).quiet.on),
            "quiet overlay must be active after fast scroll over missing pages"
        );
        // Continue scrolling fast right across the pre-rendered sharp pages 8..=10.
        let mut saw_ready_while_quiet = 0usize;
        for _ in 0..8 {
            let frame = tick(&view, 500.0, cx);
            let (quiet_on, fast) = cx.read(|cx| {
                let viewer = view.read(cx);
                (viewer.quiet.on, viewer.quiet.fast)
            });
            assert!(fast, "still scrolling fast");
            let painted_pages: Vec<u32> = frame
                .images
                .iter()
                .filter_map(|(_, _, key)| key.as_ref().map(|k| k.page))
                .collect();
            if painted_pages.iter().any(|p| (8..=10).contains(p)) {
                saw_ready_while_quiet += 1;
                assert!(quiet_on, "overlay stays independent of ready pages");
                assert!(!frame.held);
                assert!(
                    frame.images.iter().all(|(_, _, key)| key.is_some()),
                    "every painted tile is an exact sharp key"
                );
                assert!(
                    frame.counts.ready_rows > 0
                        && frame.counts.painted_rows == frame.counts.ready_rows,
                    "ready rows must be painted, not suppressed: {:?}",
                    frame.counts
                );
                assert!(frame.counts.layout_plan_secs >= 0.0);
            }
        }
        assert!(
            saw_ready_while_quiet >= 2,
            "must paint ready sharp pages while scrolling fast: {saw_ready_while_quiet}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fast_scroll_over_missing_pages_shows_neutral_sheets_without_blur(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-missing-no-blur", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            book(viewer, 40, &mut generation, cx);
            // Warm lower-resolution whole-page rasters on pages 8..=14 so they would
            // produce blurred StandIns at 1.0x if quiet suppression did not hide them.
            viewer.zoom = super::super::Zoom::Manual(0.4);
        });
        warm_pages(&view, &[8, 9, 10, 11, 12, 13, 14], 1, &mut generation, cx);
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.jump(1);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
            viewer.wheel = Default::default();
            viewer.clear_quiet();
        });
        let mut saw_suppressed = 0usize;
        for dy in [600.0, 1200.0, 1500.0, 1500.0, 1500.0, 1500.0] {
            let frame = tick(&view, dy, cx);
            let quiet_on = cx.read(|cx| view.read(cx).quiet.on);
            if quiet_on {
                saw_suppressed += 1;
                assert!(
                    !frame.pages.is_empty(),
                    "neutral sheets still have page bounds"
                );
                assert!(
                    frame.images.is_empty(),
                    "missing pages must not show blurred stand-ins during fast scroll"
                );
                assert!(frame.shell_labels.is_empty());
                assert!(frame.strip.is_some());
                assert!(
                    frame.missing > 0,
                    "missing tile count stays real, not zeroed"
                );
                assert_eq!(frame.counts.ready_rows, 0);
                assert_eq!(frame.counts.painted_rows, 0);
                let centre =
                    cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds.center());
                assert!(
                    cx.read(|cx| view
                        .read(cx)
                        .document
                        .as_ref()
                        .unwrap()
                        .text
                        .pdf_point(centre))
                        .is_none()
                );
            }
        }
        assert!(saw_suppressed >= 3, "{saw_suppressed}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fast_scroll_over_mix_paints_ready_page_beside_missing_sheet_without_flicker(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-mix", cx);
        let mut generation = 1000;
        let short = PageBox {
            view_box: [0.0, 0.0, 612.0, 400.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![short; 30];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.scale_factor = 1.0;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
        });
        // Warm page 10 at exact 1.0x sharp in paged mode so adjacent short page 11 stays cold.
        view.update(cx, |viewer, _| {
            viewer.continuous = false;
            viewer.zoom = super::super::Zoom::Manual(1.0);
        });
        warm_pages(&view, &[10], 1, &mut generation, cx);
        // Give page 11 a blurred 0.4x base without calling painted/retire_other_scales
        // so its lower-res stand-in is genuinely cached and must stay hidden as a sheet.
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(0.4);
            viewer.jump(11);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.continuous = true;
            viewer.clear_page_turn_hold();
            viewer.wheel = Default::default();
            viewer.clear_quiet();
        });
        // Compute scroll position where both page 10 (ready) and page 11 (missing) are visible.
        let boundary_top = view.update(cx, |viewer, cx| {
            viewer.jump(10);
            next(viewer, cx);
            viewer.scroll.top
        });
        view.update(cx, |viewer, cx| {
            viewer.jump(1);
            next(viewer, cx);
            viewer.wheel = Default::default();
            viewer.clear_quiet();
        });
        // Fling fast into the boundary of page 10 (ready) and page 11 (missing).
        let target_step = (boundary_top - cx.read(|cx| view.read(cx).scroll.top)) as f32;
        tick(&view, target_step * 0.4, cx);
        tick(&view, target_step * 0.35, cx);
        let mix = tick(&view, target_step * 0.25, cx);
        assert!(cx.read(|cx| view.read(cx).quiet.on));
        assert!(mix.pages.len() >= 2, "both ready and missing pages in view");
        assert!(mix.strip.is_some(), "overlay stays up independently");
        assert!(
            mix.shell_labels.is_empty(),
            "missing page uses neutral sheet"
        );
        assert!(!mix.images.is_empty(), "ready page 10 must paint sharp");
        assert!(mix.missing > 0, "missing page 11 stays counted");
        assert!(
            mix.counts.ready_rows > 0 && mix.counts.painted_rows == mix.counts.ready_rows,
            "every ready row on ready page 10 is painted: {:?}",
            mix.counts
        );
        assert!(
            mix.images
                .iter()
                .all(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 10)),
            "only ready page 10 paints tiles; missing page 11 stays a neutral sheet"
        );
        // Paint the mix frame, nudge slightly while still fast: page 10 never flickers back to a sheet.
        let keys = mix.images.into_iter().filter_map(|(_, _, k)| k).collect();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(keys, false, window, cx);
            });
        });
        let after_nudge = tick(&view, 20.0, cx);
        assert!(
            after_nudge
                .images
                .iter()
                .any(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 10)),
            "ready page 10 must not flicker back to a neutral sheet"
        );
        assert!(
            after_nudge
                .images
                .iter()
                .all(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 10)),
            "missing page 11 still paints no blurred stand-in"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn paged_mode_held_key_paints_ready_pages_and_never_blurs_missing_pages(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-paged-held-key", cx);
        let mut generation = 1000;
        let page_box = PageBox {
            view_box: [0.0, 0.0, 300.0, 400.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page_box; 10];
            doc.pages_generation += 1;
            viewer.continuous = false;
            viewer.view_mode = super::super::layout::ViewMode::Single;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            viewer.planned.clear();
            viewer.ahead.clear();
            next(viewer, cx);
        });
        // Warm pages 1, 3, and 5 sharp; give page 6 a blurred 0.4x stand-in; leave 2 and 4 cold.
        warm_pages(&view, &[1, 3, 5], 1, &mut generation, cx);
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(0.4);
            viewer.jump(6);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.jump(1);
            viewer.clear_page_turn_hold();
            viewer.wheel = Default::default();
            viewer.clear_quiet();
            next(viewer, cx);
        });
        let p1 = tick(&view, 0.0, cx);
        assert!(!p1.waiting && !p1.images.is_empty());

        // Hold PageDown: 1 -> 2 (missing: page_turn_hold keeps sharp page 1).
        cx.executor().advance_clock(Duration::from_millis(50));
        let p2 = view.update(cx, |viewer, cx| {
            viewer.turn(true);
            next(viewer, cx)
        });
        assert!(p2.held, "turn to missing page 2 keeps previous sharp frame");
        assert!(p2.strip.is_none());
        assert_eq!(p2.counts.ready_rows, 0);
        assert_eq!(p2.counts.painted_rows, 0);

        // Key repeats: 2 -> 3 (already sharp: immediately ends hold and paints page 3 sharp).
        cx.executor().advance_clock(Duration::from_millis(50));
        let p3 = view.update(cx, |viewer, cx| {
            viewer.turn(true);
            next(viewer, cx)
        });
        assert!(!p3.held && !p3.waiting && !p3.images.is_empty());
        assert!(p3.counts.ready_rows > 0 && p3.counts.painted_rows == p3.counts.ready_rows);
        assert!(
            p3.images
                .iter()
                .all(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 3)),
            "ready page 3 paints sharp immediately during held key repeat"
        );

        // Key repeats: 3 -> 4 (missing), then hold limit (1s) expires -> clean shell, no blur.
        cx.executor().advance_clock(Duration::from_millis(50));
        let p4_held = view.update(cx, |viewer, cx| {
            viewer.turn(true);
            next(viewer, cx)
        });
        assert!(p4_held.held);
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        let p4_expired = tick(&view, 0.0, cx);
        assert!(!p4_expired.held && p4_expired.images.is_empty());
        assert!(!p4_expired.shell_labels.is_empty());

        // Fast held-key repeats: 4 -> 5 (ready sharp) -> 6 (cold at 1.0x, has 0.4x base).
        cx.executor().advance_clock(Duration::from_millis(20));
        let p5 = view.update(cx, |viewer, cx| {
            viewer.turn(true);
            next(viewer, cx)
        });
        assert!(
            !p5.held && !p5.waiting && !p5.images.is_empty(),
            "p5 failed: page={} held={} waiting={} images={} missing={} counts={:?}",
            cx.read(|cx| view.read(cx).page),
            p5.held,
            p5.waiting,
            p5.images.len(),
            p5.missing,
            p5.counts
        );
        assert!(p5.counts.ready_rows > 0 && p5.counts.painted_rows == p5.counts.ready_rows);
        assert!(
            p5.images
                .iter()
                .all(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 5)),
            "ready page 5 paints sharp on fast held-key repeat"
        );
        cx.executor().advance_clock(Duration::from_millis(20));
        let p6 = view.update(cx, |viewer, cx| {
            viewer.turn(true);
            next(viewer, cx)
        });
        assert!(
            p6.images.iter().all(|(_, _, key)| key.is_none()),
            "missing page 6 must not show its blurred 0.4x stand-in during held key repeat"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn dark_theme_fast_scroll_paints_ready_pages_with_themed_overlay_and_per_page_sheets(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-dark-theme", cx);
        let mut generation = 1000;
        cx.update(|_, cx| {
            cx.global_mut::<Settings>().active.dark = true;
        });
        view.update(cx, |viewer, cx| {
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(0.75);
        });
        warm_pages(&view, &[8, 9], 1, &mut generation, cx);
        // Fling fast into missing pages first so quiet overlay activates, then draw in dark theme.
        for dy in [500.0, 900.0, 1100.0, 1100.0] {
            tick(&view, dy, cx);
        }
        cx.update(|window, cx| {
            view.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear(cx);
        });
        assert!(cx.read(|cx| view.read(cx).quiet.on));
        let dark_theme = Theme::new(true);
        assert_ne!(
            dark_theme.overlay,
            gpui::rgb(0xffffff).into(),
            "dark theme overlay pill uses dark surface, not white"
        );
        // Continue fast scroll onto ready page 8 or 9 and draw full window in dark theme.
        let mut saw_sharp_in_dark = false;
        for _ in 0..8 {
            let frame = tick(&view, 500.0, cx);
            if frame
                .images
                .iter()
                .any(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 8 || k.page == 9))
            {
                saw_sharp_in_dark = true;
                assert!(frame.strip.is_some());
                assert!(!frame.pages.is_empty());
                cx.update(|window, cx| {
                    view.update(cx, |_, cx| cx.notify());
                    window.draw(cx).clear(cx);
                });
                break;
            }
        }
        assert!(
            saw_sharp_in_dark,
            "ready sharp page must paint in dark theme"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stop_on_half_finished_tall_page_wakes_once_per_completed_row_and_never_on_first_partial_page(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-tall-row-wake", cx);
        let mut generation = 1000u64;
        let tall = PageBox {
            view_box: [0.0, 0.0, 512.0, 2048.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, _| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![tall; 4];
            doc.pages_generation += 1;
            viewer.options.tile = 256;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.scale_factor = 1.0;
            viewer.jump(2);
        });
        // Prepare page 2 cold: must plan at least 2 visible tile rows, 2 tiles per row.
        let initial = tick(&view, 0.0, cx);
        assert!(initial.images.is_empty());
        let pump =
            |viewer: &mut Viewer, generation: &mut u64, pending: &mut Vec<(u64, TileKey)>| {
                let doc = viewer.document.as_mut().unwrap();
                while let Some(key) = doc.tiles.next_visible_request(*generation, &viewer.ledger) {
                    pending.push((*generation, key));
                    *generation += 1;
                }
            };
        let upload_and_pump = |viewer: &mut Viewer,
                               gen_id: u64,
                               key: &TileKey,
                               generation: &mut u64,
                               pending: &mut Vec<(u64, TileKey)>|
         -> bool {
            let doc = viewer.document.as_mut().unwrap();
            assert_eq!(
                doc.tiles.delivered(gen_id, true, &mut viewer.ledger),
                crate::tiles::Delivery::Ready(key.clone())
            );
            let image =
                crate::viewport::page_picture(image::RgbaImage::new(key.rect[2], key.rect[3]))
                    .unwrap();
            doc.tiles.uploaded(key, image, &mut viewer.ledger);
            pump(viewer, generation, pending);
            viewer.should_notify_after_tile(Some(key))
        };

        // Part A: first appearance of page 2 (not painted yet).
        // Complete one full row while further rows remain missing: must NOT wake paint.
        view.update(cx, |viewer, cx| {
            let planned = viewer.planned.clone();
            let mut row_ys: Vec<u32> = planned.iter().map(|k| k.rect[1]).collect();
            row_ys.sort_unstable();
            row_ys.dedup();
            assert!(
                row_ys.len() >= 2,
                "tall page needs >=2 visible rows, got {row_ys:?}"
            );
            for &y in &row_ys {
                let count = planned.iter().filter(|k| k.rect[1] == y).count();
                assert!(count >= 2, "row y={y} needs >=2 tiles, got {count}");
            }
            let mut pending = Vec::new();
            pump(viewer, &mut generation, &mut pending);
            let mut checked_partial_row = false;
            let mut wakes = 0usize;
            while !pending.is_empty() {
                // Prefer tiles on the row closest to completing so one row finishes early.
                let idx = (0..pending.len())
                    .min_by_key(|&i| {
                        let y = pending[i].1.rect[1];
                        let doc = viewer.document.as_ref().unwrap();
                        planned
                            .iter()
                            .filter(|k| k.rect[1] == y && doc.tiles.image(k).is_none())
                            .count()
                    })
                    .unwrap();
                let (gen_id, key) = pending.remove(idx);
                let woke = upload_and_pump(viewer, gen_id, &key, &mut generation, &mut pending);
                let doc = viewer.document.as_ref().unwrap();
                let (all_ready, ready_rows) = doc.tiles.page_ready_summary(&planned);
                if !all_ready {
                    assert!(
                        !woke,
                        "first partly-drawn page must not wake paint (ready_rows={ready_rows})"
                    );
                    if ready_rows >= 1 && !checked_partial_row {
                        checked_partial_row = true;
                        let partial = next(viewer, cx);
                        assert!(
                            partial.images.is_empty(),
                            "first partly-drawn page stays shell"
                        );
                        assert_eq!(partial.counts.ready_rows, ready_rows);
                        assert_eq!(partial.counts.painted_rows, 0);
                    }
                } else {
                    assert!(woke, "completing the first page must wake paint once");
                    wakes += 1;
                }
            }
            assert!(
                checked_partial_row,
                "must observe a complete row before page finishes"
            );
            assert_eq!(wakes, 1);
        });
        let first_complete = tick(&view, 0.0, cx);
        assert!(!first_complete.waiting && !first_complete.images.is_empty());
        assert_eq!(
            first_complete.counts.painted_rows,
            first_complete.counts.ready_rows
        );
        let first_keys = first_complete
            .images
            .into_iter()
            .filter_map(|(_, _, k)| k)
            .collect();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(first_keys, false, window, cx);
            });
        });

        // Part B: scroll down on the already-sharp tall page so 2 new tile rows enter view, then stop.
        let scroll_down = tick(&view, 450.0, cx);
        assert!(scroll_down.waiting && !scroll_down.images.is_empty());
        view.update(cx, |viewer, cx| {
            let planned = viewer.planned.clone();
            let doc = viewer.document.as_ref().unwrap();
            let mut missing_ys: Vec<u32> = planned
                .iter()
                .filter(|k| doc.tiles.image(k).is_none())
                .map(|k| k.rect[1])
                .collect();
            missing_ys.sort_unstable();
            missing_ys.dedup();
            assert!(
                missing_ys.len() >= 2,
                "expected at least 2 new missing rows after scrolling tall page, got {missing_ys:?}"
            );
            for &y in &missing_ys {
                let count = planned
                    .iter()
                    .filter(|k| k.rect[1] == y && doc.tiles.image(k).is_none())
                    .count();
                assert!(count >= 2, "missing row y={y} needs >=2 tiles, got {count}");
            }

            let mut pending = Vec::new();
            pump(viewer, &mut generation, &mut pending);
            let mut first_completed_y = None;
            let mut row_wakes = 0usize;
            while !pending.is_empty() {
                let idx = (0..pending.len())
                    .min_by_key(|&i| {
                        let y = pending[i].1.rect[1];
                        let doc = viewer.document.as_ref().unwrap();
                        planned
                            .iter()
                            .filter(|k| k.rect[1] == y && doc.tiles.image(k).is_none())
                            .count()
                    })
                    .unwrap();
                let (gen_id, key) = pending.remove(idx);
                let woke = upload_and_pump(viewer, gen_id, &key, &mut generation, &mut pending);
                let doc = viewer.document.as_ref().unwrap();
                let row_done = planned
                    .iter()
                    .filter(|k| k.rect[1] == key.rect[1])
                    .all(|k| doc.tiles.image(k).is_some());
                if !row_done {
                    assert!(!woke, "single tile of incomplete row must not wake paint");
                } else {
                    assert!(
                        woke,
                        "completing row y={} on already-sharp tall page must wake paint once",
                        key.rect[1]
                    );
                    row_wakes += 1;
                    if first_completed_y.is_none() && !doc.tiles.all_ready(&planned) {
                        first_completed_y = Some(key.rect[1]);
                        let mid = next(viewer, cx);
                        assert!(mid.waiting && mid.missing > 0);
                        assert_eq!(
                            mid.counts.painted_rows, mid.counts.ready_rows,
                            "completed row on already-sharp page must be painted immediately"
                        );
                        for tile in planned.iter().filter(|k| k.rect[1] == key.rect[1]) {
                            assert!(
                                mid.images
                                    .iter()
                                    .any(|(_, _, shown)| shown.as_ref() == Some(tile)),
                                "tile {:?} of completed row must be painted",
                                tile.rect
                            );
                        }
                        for &other_y in &missing_ys {
                            if other_y != key.rect[1] {
                                for tile in planned.iter().filter(|k| k.rect[1] == other_y) {
                                    assert!(
                                        mid.images
                                            .iter()
                                            .all(|(_, _, shown)| shown.as_ref() != Some(tile)),
                                        "unfinished row y={other_y} must not be painted yet"
                                    );
                                }
                            }
                        }
                    }
                }
            }
            assert!(
                first_completed_y.is_some(),
                "must reveal the first finished row while another row is still missing"
            );
            assert_eq!(
                row_wakes,
                missing_ys.len(),
                "must wake paint exactly once per completed row"
            );
            let done = next(viewer, cx);
            assert_eq!(done.missing, 0);
            assert_eq!(done.counts.painted_rows, done.counts.ready_rows);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
