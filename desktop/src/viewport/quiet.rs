//! Calm navigation while pages pass faster than they can be read. The page-number
//! card answers to the motion alone. Missing pages show the page list's small
//! picture, or a neutral sheet without one, and complete sharp pages always paint.
use super::{Frame, SHARPEN_FADE, Viewer};
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::{toast::popup_shadows, tokens},
};
use evb_ui::Look;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, FontFeatures, FontWeight, Pixels, SharedString, Size,
    Window, div, point, prelude::*, px,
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
const MOVING: Duration = Duration::from_millis(200);
const CARD_WINDOW: Duration = Duration::from_millis(300);
/// Without a move for this long, and in this many frames, the view no longer runs.
/// One slow frame can come before the moves it held up.
const STILL: Duration = Duration::from_millis(40);
const STILL_FRAMES: usize = 3;
/// Views a second. A page asked for now would be gone before it is drawn.
const PASSING: f64 = 15.0;
/// How long the sheets wait for late pages: those coming next after the fast
/// motion, and those in view after the view stops.
const LATE: Duration = Duration::from_millis(400);
/// One second of slowness ends the card; one second of stillness starts the tidying.
pub(super) const REST: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Quiet {
    moves: VecDeque<(Instant, f64)>,
    /// Scroll position `(left, top)` and content height of the last frame.
    last: (f64, f64, f64),
    pub(super) fullscreen: bool,
    pub(super) scrolled: bool,
    pub(super) moved: Option<Instant>,
    /// The last frame of a fast motion.
    hurried: Option<Instant>,
    still_frames: usize,
    pub(super) fast: bool,
    pub(super) passing: bool,
    /// Missing pages show bare sheets.
    pub(super) on: bool,
    /// When the motion last kept the page-number overlay alive (`Some(None)` waits
    /// for the frame that reveals a full-screen turn).
    pub(super) card: Option<Option<Instant>>,
    /// Opacity of the page-number overlay. It runs both ways and evenly, as a curve would jump at its start.
    level: f32,
    stepped: Option<Instant>,
    /// Left and right edge of the widest row since the overlay came.
    edges: Option<(Pixels, Pixels)>,
    /// Size of the overlay's card. It only grows until the overlay has gone.
    pub(super) room: Size<Pixels>,
}

/// What a frame paints of the state.
pub(super) struct Strip {
    opacity: f32,
    edges: (Pixels, Pixels),
    title: Option<SharedString>,
    number: SharedString,
}

impl Quiet {
    pub(super) fn moving(&self, now: Instant) -> bool {
        self.moved.is_some_and(|at| now.duration_since(at) < MOVING)
    }

    pub(super) fn turn(&mut self) {
        if self.fullscreen {
            self.card = Some(None);
        }
    }

    /// Notes where the view is in this frame.
    pub(super) fn observe(&mut self, now: Instant, at: [f64; 2], tall: f64, view: f64, card: f64) {
        let scrolled = std::mem::take(&mut self.scrolled);
        let age = |t| now.duration_since(t);
        let (dx, dy) = (at[0] - self.last.0, at[1] - self.last.1);
        let (step, shifted) = (dy.abs(), dy.abs() > 0.5 || dx.abs() > 0.5);
        if tall != self.last.2 || (!scrolled && shifted) {
            // A jump, a zoom or a new layout is no motion.
            self.moves.clear();
        } else if scrolled && shifted {
            if step > 0.5 {
                self.moves.push_back((now, dy));
            }
            self.moved = Some(now);
        }
        self.last = (at[0], at[1], tall);
        while (self.moves.front()).is_some_and(|(t, _)| age(*t) >= CARD_WINDOW) {
            self.moves.pop_front();
        }
        let travelled: f64 = self
            .moves
            .iter()
            .filter_map(|(t, d)| (age(*t) < SPEED_WINDOW).then_some(d.abs()))
            .sum();
        let speed = travelled / view / SPEED_WINDOW.as_secs_f64();
        self.still_frames = if step > 0.5 { 0 } else { self.still_frames + 1 };
        let still = self.still_frames >= STILL_FRAMES && self.moved.is_none_or(|t| age(t) >= STILL);
        self.fast = !still && speed >= if self.fast { SLOW } else { FAST };
        if self.fast {
            self.hurried = Some(now);
        }
        if self.moves.iter().map(|(_, d)| *d).sum::<f64>().abs() >= card {
            self.card = Some(Some(now));
        } else if self.card.flatten().is_some_and(|t| age(t) >= REST) {
            self.card = None;
        }
        self.passing = self.on && step > 0.5 && speed >= PASSING;
    }
}

impl Viewer {
    pub(super) fn clear_quiet(&mut self) {
        self.quiet = Quiet {
            fullscreen: self.quiet.fullscreen,
            ..Quiet::default()
        };
    }

    fn next_pages_ready(&self) -> bool {
        self.ahead.iter().take(self.near_ahead).all(|key| {
            self.document
                .as_ref()
                .is_some_and(|doc| doc.tiles.image(key).is_some())
        })
    }

    /// Updates whether missing pages show neutral sheets. Complete sharp pages
    /// are always painted regardless.
    pub(super) fn update_quiet(&mut self, waiting: bool, holding: bool, now: Instant) -> bool {
        let late = |at: Option<Instant>| at.is_none_or(|at| now.duration_since(at) >= LATE);
        let settled = if waiting {
            late(self.quiet.moved)
        } else {
            // While the view runs out, keep the sheets until the next pages
            // are ready or motion settles.
            self.quiet.hurried >= self.quiet.moved
                || !self.quiet.moving(now)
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
    pub(super) fn quieten(
        &mut self,
        frame: &mut Frame,
        now: Instant,
        cx: &mut gpui::Context<Self>,
    ) {
        // A real page-turn hold and the fast-scroll overlay are mutually exclusive:
        // never paint the moving page number over a held old page.
        if frame.held {
            let pending = self.quiet.card == Some(None)
                && self.quiet.fullscreen
                && self.zoom_hold_before().is_none();
            self.clear_quiet();
            if pending {
                self.quiet.card = Some(None);
            }
            return;
        }
        if self.quiet.card == Some(None) {
            self.quiet.card = self.quiet.fullscreen.then_some(Some(now));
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
        self.quiet.level = if self.quiet.card.is_some() {
            (self.quiet.level + step).min(1.0)
        } else {
            (self.quiet.level - step).max(0.0)
        };

        if self.quiet.card.is_some() || self.quiet.level > 0.0 {
            for page in &frame.pages {
                let (left, right) = self.quiet.edges.unwrap_or((page.left(), page.right()));
                self.quiet.edges = Some((left.min(page.left()), right.max(page.right())));
            }
        } else {
            self.quiet.edges = None;
            self.quiet.room = Size::default();
        }
        if let Some(edges) = self.quiet.edges {
            self.prepare_chapter(cx);
            let total = self.pages().len();
            frame.strip = Some(Strip {
                opacity: self.quiet.level,
                edges,
                title: self.reading_title(),
                number: format!("{} / {total}", self.page_text()).into(),
            });
        }
    }
}

impl Strip {
    pub(super) fn element(
        self,
        area: Bounds<Pixels>,
        room: &mut Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let (dark, scale) = (active.dark, Look::of(cx).scale(window));
        let theme = Theme::new(dark);
        // The card stands in the middle of what is seen of a wide page.
        let left = self.edges.0.max(area.left());
        let right = self.edges.1.min(area.right());
        let max = ((right - left) * 0.8).min(px(720.0 * scale));
        let (pad, line) = (px(6.0 * scale), px(tokens::CONTROL_LINE_HEIGHT_SM * scale));
        #[cfg(test)]
        let number =
            super::controls::capture_text("scroll-number", &self.number, self.number.clone(), cx);
        #[cfg(not(test))]
        let number = self.number;
        let mut card = div()
            .debug_selector(|| "quick-scroll-pill".into())
            .opacity(self.opacity)
            .min_w(room.width.min(max))
            .min_h(room.height)
            .max_w(max)
            .px(px(14.0 * scale))
            .py(pad)
            .rounded(px(tokens::RADIUS_MD * scale))
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .shadow(popup_shadows(dark))
            .text_size(px(tokens::FONT_SIZE_SM * scale))
            .line_height(line)
            .text_color(theme.text)
            .flex()
            .flex_col()
            .child(
                div()
                    .self_center()
                    .max_w_full()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
                    .child(number),
            )
            // A row of its own keeps a right-to-left title from reordering the page fraction.
            .children(self.title.map(|title| {
                #[cfg(test)]
                let label =
                    super::controls::capture_text("scroll-title", &title, title.clone(), cx);
                #[cfg(not(test))]
                let label = title;
                div()
                    .max_w_full()
                    .min_w_0()
                    .text_center()
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(label)
            }))
            .into_any_element();
        *room = card.layout_as_root(
            gpui::size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
            window,
            cx,
        );
        // The number's row is in the middle, with and without a title below it.
        let origin = point(
            (left + right - room.width) / 2.0,
            area.center().y - line / 2.0 - pad - px(1.0),
        );
        card.prepaint_at(origin, window, cx);
        card
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Drag, tab::tests::editable_tab, tests::deliver_tiles};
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
        viewer.hear(&event, cx);
    }

    /// Fingers come down for the next scroll.
    fn touch(viewer: &mut Viewer, cx: &mut Context<Viewer>) {
        let event = ScrollEvent {
            touch_phase: TouchPhase::Started,
            ..Default::default()
        };
        viewer.hear(&event, cx);
    }

    /// They leave the touchpad.
    fn lift(viewer: &mut Viewer, cx: &mut Context<Viewer>) {
        let event = ScrollEvent {
            touch_phase: TouchPhase::Ended,
            ..Default::default()
        };
        viewer.hear(&event, cx);
    }

    /// The next frame, after the view moved by `dy`.
    fn tick(view: &Entity<Viewer>, dy: f32, cx: &mut VisualTestContext) -> Frame {
        cx.executor().advance_clock(TICK);
        view.update(cx, |viewer, cx| {
            if dy != 0.0 {
                wheel(viewer, dy, cx);
            }
            viewer.glide(cx);
            next(viewer, cx)
        })
    }

    /// A hard fling: a rise over a few frames, then momentum that runs out.
    fn fling() -> Vec<f32> {
        let mut speeds = vec![60.0, 240.0, 700.0, 1500.0, 3000.0];
        while *speeds.last().unwrap() > 1.0 {
            speeds.push(speeds.last().unwrap() * 0.92);
        }
        speeds.extend([0.0; 45]);
        speeds
    }

    /// Throwaway: the path of the frames through the store, in numbers.
    fn sim_store_path(memory: u64, name: &str, cx: &mut TestAppContext) {
        use std::collections::HashMap;
        let (dir, view, cx) = editable_tab(name, cx);
        let mut generation = 1000;
        let shard: usize = std::env::var("SIM_SHARD").unwrap().parse().unwrap();
        let _ = shard;
        let forms = [11u8];
        for (name, w, h, sf, zoom) in [
            ("3026x1840", 1513.0, 920.0, 2.0f32, 4.04),
            ("1200x800", 1200.0, 800.0, 1.0, 1.9),
            ("1600x1000", 1600.0, 1000.0, 1.0, 2.5),
            ("1920x1080", 1920.0, 1080.0, 1.0, 3.0),
            ("2400x1600", 1200.0, 800.0, 2.0, 1.9),
        ] {
            for (book_name, pw, ph, zoom, mode) in [
                ("text", 612.0, 792.0, zoom, crate::layout::ViewMode::Single),
                ("layered", 595.0, 842.0, zoom, crate::layout::ViewMode::Single),
                ("narrow", 612.0, 792.0, 0.6 * f64::from(w) / 612.0, crate::layout::ViewMode::Single),
                ("two pages", 612.0, 792.0, 0.48 * f64::from(w) / 612.0, crate::layout::ViewMode::Facing),
            ] {
                for (path, on, step_on, back, step_back, rates) in [
                    ("3 on, 1 back", 17, 2.981 / 17.0, 6, 0.9935 / 6.0, [usize::MAX, 4, 2]),
                    ("3 on, 1.3 back", 17, 2.981 / 17.0, 8, 1.3 / 8.0, [usize::MAX, 4, 2]),
                    ("8 and 8, 10/s", 46, 0.174, 46, 0.174, [4, 2, 1]),
                    ("8 and 8, 5/s", 92, 0.087, 92, 0.087, [4, 2, 1]),
                    // One tile a frame; for a while on the way out, 20, 44 or 76 steps in, many come.
                    ("8 and 8, 5/s, once whole", 92, 0.087, 92, 0.087, [20, 44, 76]),
                ] {
                    for rate in rates {
                        for form in forms {
                            crate::tiles::FORM.set(form);
                            let trace = name == "3026x1840"
                                && book_name == "text"
                                && rate == 4
                                && shard < 4
                                && memory == 32
                                && path == "3 on, 1 back";
                            let area = gpui::Bounds::new(Default::default(), gpui::size(px(w), px(h)));
                            view.update(cx, |viewer, cx| {
                                let doc = viewer.document.as_mut().unwrap();
                                doc.tiles.close(&mut viewer.ledger);
                                doc.tiles.frame_painted(&mut viewer.ledger);
                                doc.tiles.frame_painted(&mut viewer.ledger);
                                viewer.ledger = crate::ledger::Pool::for_memory(Some(memory << 30)).join();
                                let page = PageBox { view_box: [0.0, 0.0, pw, ph], rotation: 0, user_unit: 1.0 };
                                doc.pages = vec![page; 30];
                                doc.pages_generation += 1;
                                viewer.continuous = true;
                                viewer.view_mode = mode;
                                viewer.zoom = super::super::Zoom::Manual(zoom);
                                viewer.clear_quiet();
                                viewer.prepare(area, sf, false, cx);
                                viewer.jump(4);
                                viewer.clear_page_turn_hold();
                                viewer.clear_quiet();
                            });
                            let mut asked: HashMap<TileKey, u32> = HashMap::new();
                            // What the window holds: bytes, the last frame that showed it, asked to go.
                            let mut glass: HashMap<gpui::ImageId, (u64, u64, bool)> = HashMap::new();
                            let (mut number, mut uploads) = (0u64, 0u32);
                            let mut up = [0u32; 3];
                            let (mut window_peak, mut gpu_peak, mut used_peak, mut uncounted) = (0u64, 0u64, 0u64, 0i64);
                            let mut start: Vec<TileKey> = Vec::new();
                            let mut frame = |dy: f64, rate: usize, asked: &mut HashMap<TileKey, u32>, start: &[TileKey], cx: &mut VisualTestContext| {
                                cx.executor().advance_clock(Duration::from_micros(16_667));
                                view.update(cx, |viewer, cx| {
                                    if dy != 0.0 {
                                        viewer.scroll_by(0.0, dy);
                                    }
                                    crate::tiles::RETIRED.take();
                                    let drawn = viewer.prepare(area, sf, false, cx);
                                    assert!((viewer.viewport.0 - f64::from(w)).abs() < 20.0 && viewer.scale_factor == sf);
                                    let planned = viewer.planned.clone();
                                    let top = viewer.scroll.top;
                                    let doc = viewer.document.as_mut().unwrap();
                                    let missing = planned.iter().filter(|key| doc.tiles.image(key).is_none()).count();
                                    number += 1;
                                    let before = uploads;
                                    for (image, key) in &drawn.unseen {
                                        doc.tiles.uploaded_unseen(key, &mut viewer.ledger);
                                        glass.entry(image.id).or_insert_with(|| { uploads += 1; (key.bytes(), 0, false) }).1 = number;
                                    }
                                    for (_, image, key) in &drawn.images {
                                        let Some(key) = key else { continue };
                                        doc.tiles.painted(key, &mut viewer.ledger);
                                        glass.entry(image.id).or_insert_with(|| { uploads += 1; (key.bytes(), 0, false) }).1 = number;
                                    }
                                    let phase = if dy > 0.0 { 0 } else if dy < 0.0 { 1 } else { 2 };
                                    up[phase] = up[phase].max(uploads - before);
                                    let held: u64 = glass.values().map(|(bytes, ..)| bytes).sum();
                                    window_peak = window_peak.max(held);
                                    gpu_peak = gpu_peak.max(viewer.ledger.gpu());
                                    used_peak = used_peak.max(viewer.ledger.used());
                                    uncounted = uncounted.max(held as i64 - viewer.ledger.gpu() as i64);
                                    let kinds = trace.then(|| doc.tiles.kinds(&planned, start, &viewer.ledger));
                                    // GPUI: what is asked to go leaves at the end of the frame that does
                                    // not show it, and of the rest at most 64 MiB stay.
                                    for image in doc.tiles.frame_painted(&mut viewer.ledger) {
                                        if let Some(entry) = glass.get_mut(&image.id) {
                                            entry.2 = true;
                                        }
                                    }
                                    glass.retain(|_, (_, shown, go)| *shown == number || !*go);
                                    let mut idle: Vec<_> = (glass.iter())
                                        .filter(|(_, (_, shown, _))| *shown != number)
                                        .map(|(id, (bytes, shown, _))| (*shown, *id, *bytes))
                                        .collect();
                                    idle.sort_by_key(|(shown, ..)| *shown);
                                    let mut over = idle.iter().map(|(.., bytes)| bytes).sum::<u64>();
                                    for (_, id, bytes) in idle {
                                        if over <= 64 << 20 {
                                            break;
                                        }
                                        glass.remove(&id);
                                        over -= bytes;
                                    }
                                    let held: u64 = glass.values().map(|(bytes, ..)| bytes).sum();
                                    uncounted = uncounted.max(held as i64 - viewer.ledger.gpu() as i64);
                                    if let Some(kinds) = kinds {
                                        println!("FRAME {number}|top {top:.0}|missing {missing} of {}|{kinds}|gone {}", planned.len(), crate::tiles::RETIRED.take().join(" "));
                                    }
                                    for _ in 0..rate.min(400) {
                                        let Some(key) = doc.tiles.next_request(generation, &viewer.ledger) else { break };
                                        doc.tiles.delivered(generation, true, &mut viewer.ledger);
                                        let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                                        doc.tiles.uploaded(&key, image, &mut viewer.ledger);
                                        *asked.entry(key).or_insert(0) += 1;
                                        generation += 1;
                                    }
                                    (missing, planned)
                                })
                            };
                            if trace {
                                println!("TRACE {path}|{rate}|form {form}");
                            }
                            for _ in 0..40 {
                                let (missing, planned) = frame(0.0, usize::MAX, &mut asked, &start, cx);
                                if !start.is_empty() && missing > 0 {
                                    println!("STILL {memory} GB|{name}|{book_name}|{path}|{rate}|{form}|missing {missing} of {}, the same view {}|gone {}", planned.len(), planned == start, crate::tiles::RETIRED.take().join(" "));
                                }
                                start = if missing == 0 { planned } else { start };
                            }
                            let cells = start.len();
                            asked.clear();
                            let mut out = 0;
                            let burst = path.ends_with("once whole").then_some(rate);
                            let rate = if burst.is_some() { 1 } else { rate };
                            let mut whole = 0;
                            for step in 0..on {
                                let rate = match burst {
                                    Some(at) if (at..at + 12).contains(&step) => 16,
                                    _ => rate,
                                };
                                let gone = frame(step_on * f64::from(h), rate, &mut asked, &start, cx).0;
                                out += u32::from(gone > 0);
                                whole += u32::from(gone == 0);
                            }
                            let there = view.update(cx, |viewer, _| viewer.document.as_ref().unwrap().tiles.present());
                            let mut needed = std::collections::HashSet::new();
                            let (mut way, mut end, mut home) = (0, 0, Vec::new());
                            let (mut passed, mut kept) = (std::collections::HashSet::new(), 0);
                            for step in 0..back {
                                // Just before the start comes into sight again.
                                if step + (1.2 / step_back) as usize == back {
                                    let now = view.update(cx, |viewer, _| viewer.document.as_ref().unwrap().tiles.present());
                                    kept = start.iter().filter(|key| now.contains(*key)).count();
                                }
                                (end, home) = frame(-step_back * f64::from(h), rate, &mut asked, &start, cx);
                                needed.extend(home.iter().cloned());
                                if f64::from(step as u32 + 1) * step_back <= 1.4 {
                                    passed.extend(home.iter().cloned());
                                }
                                way += u32::from(end > 0);
                            }
                            let mut late = 0;
                            for _ in 0..60 {
                                late += u32::from(frame(0.0, rate, &mut asked, &start, cx).0 > 0);
                            }
                            println!("UP {memory} GB|{name}|{book_name}|{path}|{rate}|{burst:?}|{cells}|{}|{}|{}", up[0], up[1], up[2]);
                            println!(
                                "SIM {memory} GB|{name}|{book_name}|{path}|{}|{form}|{cells}|{out}|{way}|{late}|{end}|{}|{uploads}|{}|{}|{}|{}|{}|{}|{whole}|{kept}|{}|{}",
                                if let Some(at) = burst { format!("whole at {at}") } else if rate > 400 { "all".into() } else { rate.to_string() },
                                asked.values().map(|n| n - 1).sum::<u32>(),
                                window_peak >> 20, gpu_peak >> 20, used_peak >> 20, uncounted >> 20,
                                needed.iter().filter(|key| !there.contains(*key)).count(),
                                home.iter().filter(|key| !there.contains(*key)).count(),
                                passed.len(),
                                passed.iter().filter(|key| !there.contains(*key)).count(),
                            );
                        }
                    }
                }
            }
        }
        // Zoom steps of a page much smaller than the glass, and of one that fills it: what is kept?
        for (w, h, sf) in [(1513.0, 920.0, 2.0f32), (1200.0, 800.0, 1.0), (1920.0, 1080.0, 1.0)] {
            for (pages, from, to) in [(1, 0.25, 0.6), (30, 0.25, 0.6), (30, 1.0, 2.4)] {
                for form in forms {
                    crate::tiles::FORM.set(form);
                    let area = gpui::Bounds::new(Default::default(), gpui::size(px(w), px(h)));
                    let (mut most, mut rest) = (0u64, Vec::new());
                    view.update(cx, |viewer, cx| {
                        let doc = viewer.document.as_mut().unwrap();
                        doc.tiles.close(&mut viewer.ledger);
                        doc.tiles.frame_painted(&mut viewer.ledger);
                        doc.tiles.frame_painted(&mut viewer.ledger);
                        viewer.ledger = crate::ledger::Pool::for_memory(Some(memory << 30)).join();
                        let page = PageBox { view_box: [0.0, 0.0, 612.0, 792.0], rotation: 0, user_unit: 1.0 };
                        doc.pages = vec![page; pages];
                        doc.pages_generation += 1;
                        viewer.continuous = true;
                        viewer.view_mode = crate::layout::ViewMode::Single;
                        viewer.zoom = super::super::Zoom::Manual(from);
                        viewer.clear_quiet();
                        viewer.prepare(area, sf, false, cx);
                        viewer.jump(if pages > 1 { 4 } else { 1 });
                        viewer.clear_page_turn_hold();
                        viewer.clear_quiet();
                    });
                    for step in 0..=8 {
                        view.update(cx, |viewer, _| viewer.zoom = super::super::Zoom::Manual(from + (to - from) * f64::from(step) / 8.0));
                        for _ in 0..12 {
                            cx.executor().advance_clock(Duration::from_micros(16_667));
                            view.update(cx, |viewer, cx| {
                                let drawn = viewer.prepare(area, sf, false, cx);
                                let doc = viewer.document.as_mut().unwrap();
                                for (_, key) in &drawn.unseen {
                                    doc.tiles.uploaded_unseen(key, &mut viewer.ledger);
                                }
                                for key in drawn.images.iter().filter_map(|(.., key)| key.as_ref()) {
                                    doc.tiles.painted(key, &mut viewer.ledger);
                                }
                                most = most.max(viewer.ledger.used());
                                doc.tiles.frame_painted(&mut viewer.ledger);
                                while let Some(key) = doc.tiles.next_request(generation, &viewer.ledger) {
                                    doc.tiles.delivered(generation, true, &mut viewer.ledger);
                                    let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                                    doc.tiles.uploaded(&key, image, &mut viewer.ledger);
                                    generation += 1;
                                }
                            });
                        }
                        rest.push(view.update(cx, |viewer, _| viewer.ledger.used() >> 20));
                    }
                    println!("ZOOM {memory} GB|{w}x{h}x{sf}|{pages} pages|{from} to {to}|{form}|{}|{rest:?}", most >> 20);
                }
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sim_store_path_2(cx: &mut TestAppContext) { sim_store_path(2, "sim-2", cx); }
    #[gpui::test]
    fn sim_store_path_4(cx: &mut TestAppContext) { sim_store_path(4, "sim-4", cx); }
    #[gpui::test]
    fn sim_store_path_8(cx: &mut TestAppContext) { sim_store_path(8, "sim-8", cx); }
    #[gpui::test]
    fn sim_store_path_32(cx: &mut TestAppContext) { sim_store_path(32, "sim-32", cx); }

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
            assert!(viewer.prepare(area, 2., false, cx).strip.is_none() && viewer.quiet.on);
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
            assert!(!frame.waiting);
            assert_eq!(frame.pages.len(), 2);
            assert!(!frame.images.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn first_badge_does_not_wait_for_a_large_outline(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-large", cx);
        view.update(cx, |v, cx| {
            book(v, 600, &mut 1000, cx);
            v.tab.sidebar = None;
            v.document
                .as_mut()
                .unwrap()
                .edits
                .as_mut()
                .unwrap()
                .import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(
                        (0..20_000)
                            .map(|i| serde_json::json!({"title":format!("Part {i}"),"pageIndex":0}))
                            .collect(),
                    ),
                    ..Default::default()
                });
        });
        let first = tick(&view, 2200., cx).strip.unwrap();
        assert!(first.title.is_none());
        cx.run_until_parked();
        view.update(cx, |v, _| {
            assert_eq!(v.reading_title().as_deref(), Some("Part 19999"))
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn reading_place_crosses_chapters_both_ways_with_the_panel_closed(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-chapters", cx);
        let long = "פרק ארוך ".repeat(100);
        view.update(cx, |viewer, cx| {
            book(viewer, 600, &mut 1000, cx);
            viewer.tab.sidebar = None;
            viewer
                .document
                .as_mut()
                .unwrap()
                .edits
                .as_mut()
                .unwrap()
                .import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(vec![
                        serde_json::json!({"title": "Early", "pageIndex": 3}),
                        serde_json::json!({"title": long.trim(), "pageIndex": 9}),
                    ]),
                    ..Default::default()
                });
            viewer.prepare_chapter(cx);
        });
        cx.run_until_parked();
        let mut chapters = Vec::new();
        // The card stays for its second after the motion, then fades.
        for dy in [1100.; 12].into_iter().chain([-1100.; 12]).chain([0.; 90]) {
            let frame = tick(&view, dy, cx);
            if let Some(strip) = frame.strip {
                view.update(cx, |viewer, _| {
                    assert_eq!(
                        strip.number.to_string(),
                        format!("{} / 600", viewer.page_text())
                    );
                    let expected = match viewer.page {
                        1..=3 => None,
                        4..=9 => Some("Early"),
                        _ => Some(long.trim()),
                    };
                    assert_eq!(strip.title.as_deref(), expected);
                    chapters.push(expected);
                });
            }
        }
        chapters.dedup();
        assert_eq!(
            chapters,
            [None, Some("Early"), Some(long.trim()), Some("Early"), None]
        );
        view.update(cx, |viewer, cx| {
            assert!(next(viewer, cx).strip.is_none());
            assert_eq!(viewer.page, 1);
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
                if viewer.quiet.card.is_some() {
                    assert!(!frame.held);
                    assert!(!frame.pages.is_empty());
                    assert!(frame.shell_labels.is_empty());
                    if frame.images.is_empty() {
                        let centre = viewer.page_hitbox.as_ref().unwrap().bounds.center();
                        let text = &viewer.document.as_ref().unwrap().text;
                        assert!(text.pdf_point(centre).is_none());
                    }
                    let number = frame.strip.as_ref().unwrap().number.clone();
                    assert_eq!(number.to_string(), format!("{} / 600", viewer.page_text()));
                    assert!(frame.strip.as_ref().unwrap().title.is_none());
                    numbers.push(number);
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
        numbers.dedup();
        assert!(numbers.len() > 3, "{numbers:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With a second clock a slow computer would end a gesture that its frames still follow.
    #[gpui::test]
    fn a_gesture_and_its_frames_share_one_clock(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-clock", cx);
        view.update(cx, |viewer, cx| {
            book(viewer, 600, &mut 1000, cx);
            wheel(viewer, 20.0, cx);
            next(viewer, cx);
            assert!(viewer.quiet.moving(cx.background_executor().now()));
            let pinch = gpui::PinchEvent {
                delta: 0.1,
                ..Default::default()
            };
            viewer.on_pinch(&pinch, None, cx);
            next(viewer, cx);
            assert!(viewer.zoom_settling(), "the fingers may go on");
        });
        cx.executor().advance_clock(Duration::from_millis(250));
        view.update(cx, |viewer, cx| {
            assert!(
                !viewer.quiet.moving(cx.background_executor().now()),
                "the gesture has ended"
            );
            next(viewer, cx);
            assert!(!viewer.zoom_settling(), "the zoom has ended");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn jumps_and_reading_speed_never_show_the_card(cx: &mut TestAppContext) {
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

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_card_comes_and_goes_with_the_motion_whatever_is_drawn(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-motion", cx);
        let mut generation = 1000;
        // Two swipes with a slow part between them, in which the fingers lift once, then rest.
        let mut motion = vec![300.0, 500.0, 400.0, 200.0];
        motion.extend([5.0; 10]);
        motion.push(0.0);
        motion.extend([5.0; 10]);
        motion.extend([-300.0, -500.0, -400.0]);
        motion.extend([0.0; 90]);
        let [ready, late] = [true, false].map(|ready| {
            view.update(cx, |viewer, cx| {
                viewer.clear_quiet();
                book(viewer, 3, &mut generation, cx);
            });
            for page in [1, 2, 3, 1] {
                view.update(cx, |viewer, _| viewer.jump(page));
                tick(&view, 0.0, cx);
                view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
                assert!(!tick(&view, 0.0, cx).waiting);
            }
            view.update(cx, |viewer, cx| {
                if !ready {
                    let tiles = &mut viewer.document.as_mut().unwrap().tiles;
                    tiles.close(&mut viewer.ledger);
                    tiles.frame_painted(&mut viewer.ledger);
                    tiles.frame_painted(&mut viewer.ledger);
                    viewer.clear_page_turn_hold();
                }
                // A jump ends the wheel's motion. This is a new one.
                touch(viewer, cx);
            });
            let frames: Vec<_> = (motion.iter())
                .map(|dy| {
                    if *dy == 0.0 {
                        view.update(cx, lift);
                    }
                    let frame = tick(&view, *dy, cx);
                    assert_eq!(frame.waiting, !ready);
                    (frame.strip).map(|strip| (strip.opacity, strip.number, strip.title))
                })
                .collect();
            frames
        });
        assert_eq!(ready, late);
        let shown: Vec<_> = (ready.iter())
            .map(|strip| strip.as_ref().map_or(0.0, |strip| strip.0))
            .collect();
        let changes = |rises: bool| {
            let pairs = shown.windows(2);
            pairs
                .filter(|at| {
                    if rises {
                        at[0] == 0.0 && at[1] > 0.0
                    } else {
                        at[0] == 1.0 && at[1] < 1.0
                    }
                })
                .count()
        };
        assert_eq!((changes(true), changes(false)), (1, 1), "{shown:?}");
        assert_eq!(shown.last(), Some(&0.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_thumb_drag_is_quiet_and_late_pages_show_their_numbers_after_it(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("quiet-drag", cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        view.update(cx, |viewer, cx| {
            book(viewer, 600, &mut 1000, cx);
            viewer.drag = Some(Drag::Thumb(gpui::Axis::Vertical, Default::default()));
        });
        for n in 0..12 {
            cx.executor().advance_clock(TICK);
            let (strip, asks) = view.update(cx, |viewer, cx| {
                viewer.scroll_by(0.0, 4000.0);
                (next(viewer, cx).strip.unwrap(), viewer.engine_asks(cx))
            });
            assert_eq!(strip.opacity, 1.0, "reduced motion has no fade");
            assert_eq!(
                asks.speculative,
                n == 0,
                "speculative work pauses while passing fast"
            );
            if n > 0 {
                assert_eq!(
                    asks.pages, 1,
                    "passing fast keeps a bounded single sharp request for the current target"
                );
                assert_eq!(asks.thumbnails, 0);
            }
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
        loop {
            let frame = tick(&view, 0.0, cx);
            if !frame.shell_labels.is_empty() {
                break;
            }
            waited += TICK;
        }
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
                touch(viewer, cx);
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
                    window.simulate_next_frame(cx);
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
        let first = tick(&view, 0.0, cx).images[0].1.id;
        let mut left = 0;
        for dy in fling() {
            let frame = tick(&view, dy, cx);
            let shown = frame.images.iter().any(|(_, image, _)| image.id == first);
            let keys = (frame.images.into_iter())
                .filter_map(|(_, _, key)| key)
                .collect();
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let gone = viewer.painted(keys, false, window, cx);
                    let gone = gone.iter().filter(|image| image.id == first).count();
                    assert!(gone == 0 || !shown, "handed back while the frame shows it");
                    left += gone;
                    deliver_tiles(viewer, &mut generation);
                });
            });
        }
        // The test window draws frames of its own between these, and none of them takes it.
        assert_eq!(left, 1);
        // The page cache may keep copies in memory. The window has what it shows.
        cx.read(|cx| {
            let viewer = view.read(cx);
            let shown: u64 = viewer.planned.iter().map(TileKey::bytes).sum();
            assert_eq!(viewer.ledger.gpu(), shown);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bare_sheets_do_not_end_on_same_key_disk_preview(cx: &mut TestAppContext) {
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
            // Show bare sheets as if after a fast fling, then stop on a cold page.
            viewer.jump(10);
            viewer.clear_page_turn_hold();
            viewer.quiet.on = true;
            viewer.quiet.fast = false;
            viewer.quiet.moved = Some(cx.background_executor().now());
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
                viewer.quiet.on && frame.waiting,
                "bare sheets must not drop onto a same-key disk preview"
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
                "bare sheets must end once sharp engine pixels arrive"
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
    fn fast_scroll_shows_the_small_picture_of_a_missing_page_until_it_is_edited(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-missing-no-blur", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            book(viewer, 40, &mut generation, cx);
            let doc = viewer.document.as_mut().unwrap();
            let cache = crate::preview_cache::DocCache::in_memory();
            for page in 1..=40 {
                let jpeg = cache.write_page_bgra(page, 128, 166, &[90; 128 * 166 * 4]);
                doc.preview_cached_jpegs.insert(page, jpeg.unwrap());
            }
            // An unsaved change: the small picture no longer shows this page.
            doc.changed_pages.insert(6, (serde_json::Value::Null, 7));
            viewer.wheel = Default::default();
            viewer.clear_quiet();
        });
        let mut saw_suppressed = 0usize;
        let mut saw_edited = false;
        for dy in [600.0, 1200.0, 700.0, 700.0, 700.0, 700.0, 1500.0] {
            let frame = tick(&view, dy, cx);
            let quiet_on = cx.read(|cx| view.read(cx).quiet.on);
            if quiet_on {
                saw_suppressed += 1;
                assert!(
                    !frame.pages.is_empty(),
                    "neutral sheets still have page bounds"
                );
                let shown: Vec<_> = frame.images.iter().map(|it| (it.0, &it.2)).collect();
                for (sheet, page) in frame.pages.iter().zip(&frame.suppressed_pages) {
                    let small = shown.iter().any(|(bounds, key)| {
                        bounds == sheet && key.as_ref().is_some_and(|key| key.page == *page as u32)
                    });
                    assert_eq!(small, *page != 6, "page {page}");
                    saw_edited |= *page == 6;
                }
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
        assert!(saw_suppressed >= 3 && saw_edited, "{saw_suppressed}");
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
            viewer.release_for_memory(super::super::ReleaseScope::KeepVisiblePage);
            assert!(!viewer.rested);
            let retained = next(viewer, cx);
            assert!(retained.waiting);
            assert_eq!(
                retained.counts.painted_rows,
                scroll_down.counts.painted_rows
            );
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

    #[gpui::test]
    fn sharp_page_keeps_text_links_and_focused_link_across_quiet_frames(cx: &mut TestAppContext) {
        use crate::selection::layer::{PageData, TextStatus};
        use serde_json::json;

        let (dir, view, cx) = editable_tab("quiet-keep-text", cx);
        let mut generation = 1000;
        let page_box = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page_box; 40];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(0.75);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
        });
        // Warm page 10 sharp, leave page 11 cold so quiet stays latched while both are in view.
        warm_pages(&view, &[10], 1, &mut generation, cx);

        // Fling fast into the boundary where page 10 (sharp) and page 11 (cold) share the viewport.
        let target_top = cx.read(|cx| {
            let viewer = view.read(cx);
            let geom = viewer.geometry.as_ref().unwrap();
            geom.scroll_for_anchor(&super::super::layout::Anchor::page_start(10), None)
                .top
                + 260.0
        });
        for dy in [800.0, 1400.0, 1800.0] {
            tick(&view, dy, cx);
        }
        let focused_key = view.update(cx, |viewer, cx| {
            viewer.scroll.top = target_top;
            wheel(viewer, 40.0, cx);
            let frame = next(viewer, cx);
            assert!(viewer.quiet.on, "quiet overlay must be active");
            assert!(
                frame
                    .images
                    .iter()
                    .any(|(_, _, key)| key.as_ref().is_some_and(|k| k.page == 10)),
                "sharp page 10 must paint while quiet is active"
            );
            assert!(
                frame.suppressed_pages.contains(&11),
                "cold page 11 must stay suppressed to keep quiet latched"
            );

            // Populate text, structure, and a link on page 10, then focus the link.
            let doc = viewer.document.as_mut().unwrap();
            let text_req = doc.text.request(1, 10);
            assert!(text_req.is_some());
            doc.text.receive(
                1,
                PageData::decode(json!({
                    "kind": "text",
                    "content": {
                        "items": [{
                            "str": "Hello",
                            "dir": "ltr",
                            "transform": [12.0, 0.0, 0.0, 12.0, 60.0, 420.0],
                            "width": 40.0,
                            "height": 12.0,
                            "fontName": "f0",
                            "hasEOL": false
                        }],
                        "styles": {
                            "f0": {
                                "fontFamily": "sans-serif",
                                "ascent": 0.8,
                                "descent": -0.2,
                                "vertical": false
                            }
                        }
                    }
                })),
            );
            assert!(doc.text.request(2, 10).is_some());
            doc.text.receive(
                2,
                PageData::decode(json!({"kind": "structure", "tree": null})),
            );
            assert!(doc.text.request(3, 10).is_some());
            doc.text.receive(
                3,
                PageData::decode(json!({
                    "kind": "annotations",
                    "nextIndex": null,
                    "annotations": [{
                        "subtype": "Link",
                        "id": "link-10",
                        "rect": [50.0, 380.0, 180.0, 440.0],
                        "url": "https://example.com"
                    }]
                })),
            );
            let place10 = doc.text.placement(10).unwrap();
            let [a, b, c, d, e, f] = place10.matrix;
            let link_pt = point(
                px((a * 100.0 + c * 410.0 + e) as f32),
                px((b * 100.0 + d * 410.0 + f) as f32),
            );
            let key = doc.text.link_key(link_pt).expect("link on page 10");
            doc.text.focus_link(key);
            assert_eq!(doc.text.status(10), TextStatus::Ready);
            assert_eq!(doc.text.focused_link(), Some(key));
            assert!(doc.text.request(4, 10).is_none());
            key
        });

        // Advance several frames while quiet stays latched; text, links, and focus must survive
        // without ever being destroyed or re-requested.
        for step in 0..5 {
            let frame = tick(&view, 2.0, cx);
            view.update(cx, |viewer, _| {
                assert!(viewer.quiet.on, "quiet must stay latched on step {step}");
                assert!(
                    frame
                        .images
                        .iter()
                        .any(|(_, _, k)| k.as_ref().is_some_and(|k| k.page == 10)),
                    "page 10 must keep painting sharp on step {step}"
                );
                let doc = viewer.document.as_mut().unwrap();
                assert_eq!(
                    doc.text.status(10),
                    TextStatus::Ready,
                    "page 10 text must not be reset to Pending on step {step}"
                );
                assert_eq!(
                    doc.text.focused_link(),
                    Some(focused_key),
                    "focused link on sharp page 10 must survive quiet frame {step}"
                );
                assert!(
                    doc.text.link_bounds(focused_key).is_some(),
                    "link geometry on sharp page 10 must stay intact on step {step}"
                );
                assert!(
                    doc.text.request(100 + step as u64, 10).is_none(),
                    "already-ready sharp page 10 must not issue new text/link requests on step {step}"
                );
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn partial_sharp_page_hides_marks_annotations_and_hits_on_blank_row(cx: &mut TestAppContext) {
        use crate::selection::layer::PageData;
        use serde_json::json;

        let (dir, view, cx) = editable_tab("quiet-partial-clip", cx);
        let mut generation = 1000;
        let tall = PageBox {
            view_box: [0.0, 0.0, 512.0, 2048.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![tall; 2];
            doc.pages_generation += 1;
            viewer.options.tile = 256 * (viewer.scale_factor.round() as u32).max(1);
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.clear_page_turn_hold();
            viewer.jump(1);
            viewer.clear_page_turn_hold();
            next(viewer, cx);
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
            let first = next(viewer, cx);
            assert!(!first.waiting && !first.images.is_empty());
        });
        let init_keys: Vec<_> = tick(&view, 0.0, cx)
            .images
            .into_iter()
            .filter_map(|(_, _, k)| k)
            .collect();
        let init_keys_len = init_keys.len();
        assert!(
            init_keys_len > 0,
            "initial tall page frame must paint sharp tiles"
        );
        let sf = cx.read(|cx| f64::from(view.read(cx).scale_factor));
        let painted_bottom = init_keys
            .iter()
            .map(|k| f64::from(k.rect[1] + k.rect[3]) / sf)
            .fold(0.0_f64, f64::max);
        // Place one item safely inside the last painted sharp row and one safely inside
        // the first newly exposed blank row right below `painted_bottom`.
        let sharp_y = (painted_bottom - 100.0).max(40.0);
        let blank_y = painted_bottom + 80.0;
        assert!(
            blank_y + 40.0 < 2048.0,
            "tall page must have unready rows below painted_bottom={painted_bottom}"
        );
        let sharp_pdf_y = 2048.0 - sharp_y;
        let blank_pdf_y = 2048.0 - blank_y;
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(init_keys, false, window, cx);
            });
        });

        let (sharp_link, blank_link) = view.update(cx, |viewer, _| {
            let doc = viewer.document.as_mut().unwrap();
            assert!(doc.text.request(1, 1).is_some());
            doc.text.receive(
                1,
                PageData::decode(json!({
                    "kind": "text",
                    "content": {
                        "items": [
                            {
                                "str": "Sharp",
                                "dir": "ltr",
                                "transform": [14.0, 0.0, 0.0, 14.0, 40.0, sharp_pdf_y],
                                "width": 60.0,
                                "height": 14.0,
                                "fontName": "f0",
                                "hasEOL": true
                            },
                            {
                                "str": "Blank",
                                "dir": "ltr",
                                "transform": [14.0, 0.0, 0.0, 14.0, 40.0, blank_pdf_y],
                                "width": 60.0,
                                "height": 14.0,
                                "fontName": "f0",
                                "hasEOL": false
                            }
                        ],
                        "styles": {
                            "f0": {
                                "fontFamily": "sans-serif",
                                "ascent": 0.8,
                                "descent": -0.2,
                                "vertical": false
                            }
                        }
                    }
                })),
            );
            assert!(doc.text.request(2, 1).is_some());
            doc.text.receive(
                2,
                PageData::decode(json!({"kind": "structure", "tree": null})),
            );
            assert!(doc.text.request(3, 1).is_some());
            doc.text.receive(
                3,
                PageData::decode(json!({
                    "kind": "annotations",
                    "nextIndex": null,
                    "annotations": [
                        {
                            "subtype": "Link",
                            "id": "link-sharp",
                            "rect": [40.0, sharp_pdf_y - 25.0, 140.0, sharp_pdf_y + 25.0],
                            "url": "https://example.com/sharp"
                        },
                        {
                            "subtype": "Link",
                            "id": "link-blank",
                            "rect": [40.0, blank_pdf_y - 25.0, 140.0, blank_pdf_y + 25.0],
                            "url": "https://example.com/blank"
                        }
                    ]
                })),
            );
            let place = doc.text.placement(1).unwrap();
            let sharp_link = doc
                .text
                .link_key(place.bounds.origin + point(px(80.0), px(sharp_y as f32)))
                .expect("sharp link key before scroll");
            let blank_link = doc
                .text
                .link_key(place.bounds.origin + point(px(80.0), px(blank_y as f32)))
                .expect("blank link key before scroll");
            let edits = doc.edits.as_mut().unwrap();
            // Highlight purely inside the blank row.
            edits
                .highlight(
                    0,
                    tall,
                    &[[
                        40.0,
                        blank_pdf_y + 10.0,
                        140.0,
                        blank_pdf_y + 10.0,
                        40.0,
                        blank_pdf_y - 10.0,
                        140.0,
                        blank_pdf_y - 10.0,
                    ]],
                )
                .unwrap();
            // Ink stroke purely inside the blank row.
            let norm_y = blank_y / 2048.0;
            edits
                .ink(
                    0,
                    &[vec![[0.1, norm_y], [0.3, norm_y + 0.005]]],
                    "#ff0000",
                    3.0,
                    1.0,
                )
                .unwrap();
            (sharp_link, blank_link)
        });

        // Scroll down by 240px so already-painted sharp rows stay visible while the blank row enters view.
        let partial = tick(&view, 240.0, cx);
        assert!(partial.waiting && partial.missing > 0);
        assert!(
            !partial.painted_clips.is_empty(),
            "partially revealed sharp page must carry painted clips (init_keys={}, images={}, held={}, suppressed={:?}, missing={}, quiet={})",
            init_keys_len,
            partial.images.len(),
            partial.held,
            partial.suppressed_pages,
            partial.missing,
            cx.read(|cx| view.read(cx).quiet.on),
        );
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let mut frame = partial;
                viewer.multiply_highlights(&mut frame, window);
                assert!(
                    frame.highlights.is_empty(),
                    "highlight purely in the blank row must not be painted on paper"
                );
                let doc = viewer.document.as_ref().unwrap();
                let placement = doc.text.placement(1).unwrap();
                let sharp_pt = placement.bounds.origin + point(px(80.0), px(sharp_y as f32));
                let blank_pt = placement.bounds.origin + point(px(80.0), px(blank_y as f32));

                // Hit-testing succeeds on the sharp row and returns None on the blank row.
                assert!(
                    doc.text.pdf_point(sharp_pt).is_some(),
                    "sharp row must remain hit-testable"
                );
                assert!(
                    doc.text.pdf_point(blank_pt).is_none(),
                    "blank unready row must reject pointer hit-testing"
                );
                assert_eq!(
                    doc.text.link_key(sharp_pt),
                    Some(sharp_link),
                    "link on sharp row must remain interactive"
                );
                assert_eq!(
                    doc.text.link_key(blank_pt),
                    None,
                    "link on blank row must not hit-test"
                );
                assert!(
                    doc.text.link_bounds(sharp_link).is_some(),
                    "link on sharp row must keep visible bounds"
                );
                assert!(
                    doc.text.link_bounds(blank_link).is_none(),
                    "link on blank row must not be exposed for focus/outline"
                );
                assert!(
                    doc.entity_at(blank_pt).is_none(),
                    "annotation on blank row must not hit-test"
                );
                let painted = viewer.paint_annotations(window, cx);
                assert!(
                    painted.is_empty(),
                    "annotations purely on the blank row must not paint, got {painted:?}"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn explicit_jump_during_latched_quiet_never_shows_strip_over_held_page(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-jump-no-strip-on-hold", cx);
        let mut generation = 1000;
        let page_box = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page_box; 80];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(0.75);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
        });
        // Warm pages 10 and 11 sharp so landing on page 10 installs last_complete_frame
        // while quiet.on is still latched (near-ahead page 12 is cold).
        warm_pages(&view, &[10, 11], 1, &mut generation, cx);

        let page10_top = cx.read(|cx| {
            let viewer = view.read(cx);
            viewer
                .geometry
                .as_ref()
                .unwrap()
                .scroll_for_anchor(&super::super::layout::Anchor::page_start(10), None)
                .top
        });
        for dy in [900.0, 1600.0, 2000.0] {
            tick(&view, dy, cx);
        }
        view.update(cx, |viewer, cx| {
            viewer.scroll.top = page10_top;
            wheel(viewer, 30.0, cx);
            let warm_frame = next(viewer, cx);
            assert!(
                viewer.quiet.on,
                "quiet must still be latched on warm page 10"
            );
            assert!(
                !warm_frame.waiting && !warm_frame.images.is_empty(),
                "warm page 10 must be complete and sharp"
            );
            assert!(
                viewer.last_complete_frame.is_some(),
                "complete sharp page must populate last_complete_frame"
            );

            // Explicit jump to distant cold page 50 while quiet was latched.
            viewer.jump(50);
        });

        for step in 0..2 {
            let frame = tick(&view, 0.0, cx);
            view.update(cx, |viewer, _| {
                assert!(
                    !(frame.held && frame.strip.is_some()),
                    "step {step}: held old page and moving page-number strip must be mutually exclusive"
                );
                assert!(
                    frame.held,
                    "step {step}: explicit jump should keep normal page-turn hold"
                );
                assert!(
                    frame.strip.is_none() && !viewer.quiet.on,
                    "step {step}: explicit jump must leave quiet cleanly"
                );
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fast_passing_withdraws_passed_pages_and_bounds_current_target_request(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-passing-bounded", cx);
        let mut generation = 1000;
        let reader_path = dir.join("passing-book.pdf");
        std::fs::write(&reader_path, b"%PDF-1.4\n").unwrap();
        let (wake_tx, _wake_rx) = std::sync::mpsc::sync_channel(64);
        let (opened, events_rx) = view.update(cx, |viewer, cx| {
            // Warm page 1 on the inert reader before switching to an unanswered
            // reader, so no automatic page-1 text read is left pending.
            book(viewer, 200, &mut generation, cx);
            let pages = viewer.document.as_ref().unwrap().pages.clone();
            let opened = super::super::reader::Readers::default().unanswered_pdf_pages(
                reader_path.clone(),
                pages,
                wake_tx,
            );
            let (client, events_rx) = opened.reader.subscribe();
            let doc = viewer.document.as_mut().unwrap();
            doc.reader = opened.reader.clone();
            doc.session = client;
            doc.text.lost_in_flight();
            viewer.health = Default::default();
            viewer.zoom = super::super::Zoom::Manual(2.0);
            viewer.drag = Some(Drag::Thumb(gpui::Axis::Vertical, Default::default()));
            (opened, events_rx)
        });

        let drain_cancelled = |viewer: &mut Viewer,
                               rx: &std::sync::mpsc::Receiver<super::super::reader::Message>|
         -> usize {
            let mut cancelled = 0;
            while let Ok(msg) = rx.try_recv() {
                if let Ok(crate::engine::Reply::Failed {
                    generation: Some(req_id),
                    error,
                }) = msg.reply
                    && error.code == "cancelled"
                {
                    let doc = viewer.document.as_mut().unwrap();
                    doc.tiles.cancelled(req_id, &mut viewer.ledger);
                    cancelled += 1;
                }
            }
            cancelled
        };

        let mut passed_pages = Vec::new();
        let mut total_cancelled = 0usize;
        for step in 0..8 {
            cx.executor().advance_clock(TICK);
            view.update(cx, |viewer, cx| {
                viewer.scroll_by(0.0, 5000.0);
                let _ = next(viewer, cx);
                let cancelled = drain_cancelled(viewer, &events_rx);
                total_cancelled += cancelled;
                if cancelled > 0 {
                    viewer.send_requests(cx);
                }
                let page = viewer.page;
                if step == 0 {
                    assert!(
                        !opened.reader.queued_tiles().is_empty(),
                        "step 0 must queue work for initial jumped page {page}"
                    );
                    passed_pages.push(page);
                    return;
                }
                assert!(
                    viewer.quiet.passing,
                    "step {step}: rapid thumb drag must enter quiet.passing"
                );
                let asks = viewer.engine_asks(cx);
                assert_eq!(
                    asks.pages, 1,
                    "step {step}: bounded to one sharp in-flight tile"
                );
                assert!(
                    !asks.speculative,
                    "step {step}: no speculative work while passing"
                );
                assert_eq!(asks.thumbnails, 0, "step {step}: no thumbnails while passing");
                assert!(
                    viewer.planned.iter().any(|key| key.page as usize == page),
                    "step {step}: current target page {page} must stay planned while passing"
                );
                for &old_page in &passed_pages {
                    if old_page != page {
                        assert!(
                            !viewer.planned.iter().any(|key| key.page as usize == old_page),
                            "step {step}: passed page {old_page} must be withdrawn from plan"
                        );
                    }
                }
                // Reader queue must have dropped all passed pages and hold only
                // one bounded sharp tile for the current target page.
                let queued = opened.reader.queued_tiles();
                assert_eq!(
                    queued,
                    vec![(page as u32, false)],
                    "step {step}: reader queue must drop passed pages and bound to one sharp tile for current page {page}"
                );
                let doc = viewer.document.as_ref().unwrap();
                assert_eq!(
                    doc.tiles.in_flight_len(),
                    1,
                    "step {step}: exactly one sharp tile may be in flight while passing"
                );
                assert!(
                    doc.tiles.base_plan().is_empty(),
                    "step {step}: no blurred underlay during fast passing"
                );
                assert!(
                    viewer.ahead.is_empty(),
                    "step {step}: no read-ahead backlog during fast passing"
                );
                passed_pages.push(page);
            });
        }
        assert!(
            total_cancelled >= 7,
            "fast passing must actively cancel passed pages from the reader, got {total_cancelled}"
        );

        // Complete the current target page via bounded 1-in-flight requests while
        // still passing: it must wake paint and render sharp with zero blur.
        cx.executor().advance_clock(TICK);
        view.update(cx, |viewer, cx| {
            let target = viewer.page;
            assert!(viewer.quiet.passing);
            let doc = viewer.document.as_ref().unwrap();
            let first_flight = doc.tiles.in_flight_entries();
            assert_eq!(
                first_flight.len(),
                1,
                "bounded passing request must admit exactly one sharp tile for target page {target}"
            );
            assert_eq!(
                first_flight[0].0.page as usize, target,
                "bounded passing request must target current page {target}"
            );
            assert!(
                !doc.tiles.is_base(&first_flight[0].0) && doc.tiles.rail_in_flight_len() == 0,
                "bounded passing request must be sharp page work, not an underlay or thumbnail"
            );

            let mut completed_target_tiles = 0usize;
            let mut woke_on_complete = false;
            for round in 0..64 {
                let in_flight = viewer.document.as_ref().unwrap().tiles.in_flight_entries();
                assert!(
                    in_flight.len() <= 1,
                    "round {round}: bounded passing request must keep at most one tile in flight, got {}",
                    in_flight.len()
                );
                let Some((key, req_id)) = in_flight.into_iter().next() else {
                    break;
                };
                if key.page as usize != target {
                    // Target page's own tiles are finished; stop once we reach a neighbor.
                    break;
                }
                let doc = viewer.document.as_mut().unwrap();
                assert_eq!(
                    doc.tiles.delivered(req_id, true, &mut viewer.ledger),
                    super::super::tiles::Delivery::Ready(key.clone())
                );
                let img = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                doc.tiles.uploaded(&key, img, &mut viewer.ledger);
                completed_target_tiles += 1;
                viewer.send_requests(cx);
                if viewer.should_notify_after_tile(Some(&key)) {
                    woke_on_complete = true;
                }
            }
            assert!(
                completed_target_tiles > 0,
                "current target page {target} must receive bounded requests while passing"
            );
            assert!(
                woke_on_complete,
                "completing target page {target} must wake paint immediately"
            );
            let frame = next(viewer, cx);
            assert!(
                !frame.images.is_empty()
                    && frame
                        .images
                        .iter()
                        .all(|(_, _, key)| key.as_ref().is_some_and(|k| k.page as usize == target)),
                "completed current target page {target} must paint sharp immediately with zero blurred stand-ins"
            );
            assert_eq!(
                frame.counts.painted_rows, frame.counts.ready_rows,
                "all ready sharp rows of target page must paint"
            );
            assert!(frame.counts.painted_rows > 0);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn partial_sharp_page_full_frame_skips_multiplied_highlights(cx: &mut TestAppContext) {
        use super::super::annotations::PLACEMENTS;

        let (dir, view, cx) = editable_tab("highlight-clip", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                book(viewer, 1, &mut 1000, cx);
                let doc = viewer.document.as_mut().unwrap();
                assert_eq!(doc.text.painted_bounds(1).len(), 1);
                assert!(doc.text.partial_painted_bounds(1).is_none());
                let edits = doc.edits.as_mut().unwrap();
                for i in 0..500 {
                    let x = 20. + 50. * f64::from(i % 10);
                    let y = 700. - 12. * f64::from(i / 10);
                    edits
                        .highlight(
                            0,
                            doc.pages[0],
                            &[[x, y, x + 20., y, x, y - 5., x + 20., y - 5.]],
                        )
                        .unwrap();
                }
                assert_eq!(doc.painted_on(0).count(), 500);
                cx.notify();
            });
            // A draw that skips the annotation pass must not pass this check.
            PLACEMENTS.set(1);
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(PLACEMENTS.get(), 0);
            assert!(view.read(cx).painted_annotation_pages.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn partial_sharp_page_resize_handles_follow_painted_area_and_keep_running_drag(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("partial-resize-handles", cx);
        let mut generation = 1000;
        let tall = PageBox {
            view_box: [0.0, 0.0, 612.0, 2048.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let reader_path = dir.join("partial-resize.pdf");
        std::fs::write(&reader_path, b"%PDF-1.4\n").unwrap();
        let (wake_tx, _wake_rx) = std::sync::mpsc::sync_channel(64);
        let _opened = view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![tall];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            next(viewer, cx);
            for _ in 0..8 {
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
            let first = next(viewer, cx);
            assert!(!first.waiting && !first.images.is_empty());
            let opened = super::super::reader::Readers::default().unanswered_pdf_pages(
                reader_path.clone(),
                vec![tall],
                wake_tx,
            );
            let (client, _events_rx) = opened.reader.subscribe();
            let doc = viewer.document.as_mut().unwrap();
            doc.reader = opened.reader.clone();
            doc.session = client;
            opened
        });
        let init_keys: Vec<_> = tick(&view, 0.0, cx)
            .images
            .into_iter()
            .filter_map(|(_, _, k)| k)
            .collect();
        let sf = cx.read(|cx| f64::from(view.read(cx).scale_factor));
        let painted_bottom = init_keys
            .iter()
            .map(|k| f64::from(k.rect[1] + k.rect[3]) / sf)
            .fold(0.0_f64, f64::max);
        assert!(painted_bottom > 240.0 && painted_bottom + 180.0 < 2048.0);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(init_keys, false, window, cx);
            });
        });

        let box_id = "evb-shape:partial-box";
        let box_top = (painted_bottom - 171.0) / 2048.0;
        let box_height = 340.0 / 2048.0;
        let box_left = 0.2_f64;
        let box_width = 0.4_f64;
        view.update(cx, |viewer, cx| {
            let entity = serde_json::from_value(serde_json::json!({
                "kind": "shape",
                "identity": {"id": box_id, "pdfRef": "21 0 R"},
                "pageIndex": 0,
                "revision": 1,
                "persistedRevision": 1,
                "deleted": false,
                "tool": "rectangle",
                "rect": {
                    "left": box_left,
                    "top": box_top,
                    "width": box_width,
                    "height": box_height
                },
                "strokeColor": "#ff0000",
                "strokeWidth": 2,
                "fill": null,
                "opacity": 1
            }))
            .unwrap();
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import(vec![entity], "rev-1").unwrap();
            viewer.commit_edits(edits, cx);
            viewer.editor.select(Some(box_id.to_owned()));
            viewer.scroll_by(0.0, 240.0);
            cx.notify();
        });
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });

        let (bottom_handle, right_handle, page_width, initial_rect, drawn_handles) =
            cx.read(|cx| {
                let viewer = view.read(cx);
                let doc = viewer.document.as_ref().unwrap();
                assert!(
                    doc.text.partial_painted_bounds(1).is_some(),
                    "page 1 must be partially revealed after scrolling into unready row"
                );
                let bounds = doc.text.placement(1).unwrap().bounds;
                let at = |nx: f64, ny: f64| {
                    point(
                        bounds.origin.x + bounds.size.width * nx as f32,
                        bounds.origin.y + bounds.size.height * ny as f32,
                    )
                };
                let bottom_handle = at(box_left + box_width * 0.5, box_top + box_height);
                let right_handle = at(box_left + box_width, box_top + box_height * 0.5);
                assert!(
                    !doc.text.painted_contains(1, bottom_handle),
                    "bottom handle must sit in the missing row"
                );
                assert!(
                    doc.text.painted_contains(1, right_handle),
                    "middle-right handle must sit in the sharp row"
                );
                let (_, edits) = viewer.edit_snapshot().unwrap();
                let rect = crate::pilot_edit::kinds::bounds(edits.get(box_id).unwrap()).unwrap();
                let drawn = viewer.painted_resize_handles.borrow().clone();
                (
                    bottom_handle,
                    right_handle,
                    f64::from(f32::from(bounds.size.width)),
                    rect,
                    drawn,
                )
            });
        assert!(
            drawn_handles.contains(&[1., 0.]) && drawn_handles.contains(&[0., -1.]),
            "handles inside painted sharp rows must be drawn: {drawn_handles:?}"
        );
        assert!(
            !drawn_handles.contains(&[0., 1.])
                && !drawn_handles.contains(&[-1., 1.])
                && !drawn_handles.contains(&[1., 1.]),
            "handles inside missing rows must not be drawn: {drawn_handles:?}"
        );

        // The handle centre is one pixel inside the band, but its catch radius crosses it.
        let clipped = right_handle + point(px(0.), px(3.));
        assert!(!cx.read(|cx| {
            view.read(cx)
                .document
                .as_ref()
                .unwrap()
                .text
                .painted_contains(1, clipped)
        }));
        let cursor = cx.read(|cx| view.read(cx).frame_cursor(clipped));
        cx.simulate_mouse_down(clipped, gpui::MouseButton::Left, gpui::Modifiers::none());
        assert!(
            cx.read(|cx| view.read(cx).editor.carry.is_none()),
            "press on clipped grip started a resize"
        );
        assert_eq!(cursor, None);
        cx.simulate_mouse_up(clipped, gpui::MouseButton::Left, gpui::Modifiers::none());
        view.update(cx, |viewer, _| {
            viewer.editor.select(Some(box_id.to_owned()))
        });

        // Half 1: handle in missing row must not advertise a cursor or start a resize gesture.
        assert_eq!(
            cx.read(|cx| view.read(cx).frame_cursor(bottom_handle)),
            None,
            "missing-row handle must not show a resize cursor"
        );
        let drag_missing_end = bottom_handle + point(px(0.0), px(60.0));
        cx.simulate_mouse_down(
            bottom_handle,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        cx.simulate_mouse_move(
            drag_missing_end,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        assert!(
            cx.read(|cx| view.read(cx).editor.carry.is_none()),
            "missing-row handle must not start a carry gesture"
        );
        cx.simulate_mouse_up(
            drag_missing_end,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            let after = crate::pilot_edit::kinds::bounds(edits.get(box_id).unwrap()).unwrap();
            assert!(
                (after.height - initial_rect.height).abs() < 1e-6
                    && (after.width - initial_rect.width).abs() < 1e-6,
                "dragging an invisible handle on bare paper must not resize the box: before={initial_rect:?}, after={after:?}"
            );
        });

        // Clicking bare paper in the missing row falls through without resizing and clears selection.
        // Re-select the box and verify Half 2: a handle in the sharp row remains usable, and a
        // running drag continues when the pointer enters the missing row.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(box_id.to_owned()));
            cx.notify();
        });
        assert_eq!(
            cx.read(|cx| view.read(cx).frame_cursor(right_handle)),
            Some(gpui::CursorStyle::ResizeLeftRight),
            "sharp-row handle must still show its resize cursor"
        );
        let mid_sharp = right_handle + point(px(24.0), px(0.0));
        let end_in_missing = point(right_handle.x + px(60.0), bottom_handle.y + px(30.0));
        assert!(
            cx.read(|cx| {
                !view
                    .read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .painted_contains(1, end_in_missing)
            }),
            "drag destination must lie inside the missing row"
        );
        cx.simulate_mouse_down(
            right_handle,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        cx.simulate_mouse_move(mid_sharp, gpui::MouseButton::Left, gpui::Modifiers::none());
        assert!(
            cx.read(|cx| view.read(cx).editor.carry.is_some()),
            "sharp-row handle must start a resize gesture"
        );
        cx.simulate_mouse_move(
            end_in_missing,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        assert!(
            cx.read(|cx| view.read(cx).editor.carry.is_some()),
            "running resize gesture must not be cancelled when pointer enters a missing row"
        );
        cx.simulate_mouse_up(
            end_in_missing,
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        cx.read(|cx| {
            let (_, edits) = view.read(cx).edit_snapshot().unwrap();
            let after = crate::pilot_edit::kinds::bounds(edits.get(box_id).unwrap()).unwrap();
            let expected_width = initial_rect.width + 60.0 / page_width;
            assert!(
                (after.width - expected_width).abs() < 0.01,
                "sharp-row handle drag ending in missing row must commit resize: expected width ~{expected_width}, got {after:?}"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn partial_sharp_page_clips_selected_note_ring_and_hides_missing_note_pin(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-partial-selected-note", cx);
        let mut generation = 1000u64;
        let tall = PageBox {
            view_box: [0.0, 0.0, 600.0, 2048.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let reader_path = dir.join("tall-note.pdf");
        std::fs::write(&reader_path, b"%PDF-1.4\n").unwrap();
        let (wake_tx, _wake_rx) = std::sync::mpsc::sync_channel(64);
        let _opened = view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![tall];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            next(viewer, cx);
            for _ in 0..16 {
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
            let opened = super::super::reader::Readers::default().unanswered_pdf_pages(
                reader_path.clone(),
                vec![tall],
                wake_tx,
            );
            let (client, _rx) = opened.reader.subscribe();
            let doc = viewer.document.as_mut().unwrap();
            doc.reader = opened.reader.clone();
            doc.session = client;
            opened
        });
        let init_keys: Vec<_> = tick(&view, 0.0, cx)
            .images
            .into_iter()
            .filter_map(|(_, _, k)| k)
            .collect();
        let sf = cx.read(|cx| f64::from(view.read(cx).scale_factor));
        let painted_bottom = init_keys
            .iter()
            .map(|k| f64::from(k.rect[1] + k.rect[3]) / sf)
            .fold(0.0_f64, f64::max);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(init_keys, false, window, cx);
            });
        });

        let sharp_note = "evb-note:near-seam";
        let missing_note = "evb-note:missing-row";
        // Place sharp_note 2px above the seam so its ring straddles the sharp/missing border.
        let seam_top = (painted_bottom - 14.0) / 2048.0;
        let missing_top = (painted_bottom + 80.0) / 2048.0;
        let note_h = 24.0 / 2048.0;
        let note_w = 24.0 / 600.0;
        view.update(cx, |viewer, cx| {
            let mk = |id: &str, top: f64, text: &str| {
                serde_json::from_value(serde_json::json!({
                    "kind": "note",
                    "identity": {"id": id, "pdfRef": "31 0 R"},
                    "pageIndex": 0,
                    "revision": 1,
                    "persistedRevision": 1,
                    "deleted": false,
                    "position": {"left": 0.3, "top": top, "width": note_w, "height": note_h},
                    "color": "#ffd400",
                    "text": text
                }))
                .unwrap()
            };
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .import(
                    vec![
                        mk(sharp_note, seam_top, "Sharp seam note"),
                        mk(missing_note, missing_top, "Missing row note"),
                    ],
                    "rev-1",
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
            viewer.scroll_by(0.0, 240.0);
            cx.notify();
        });
        // Draw once with sharp_note selected and keyboard-focused (clipped ring),
        // then with missing_note selected (suppressed).
        for id in [sharp_note, missing_note] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.editor.select(Some(id.to_owned()));
                    viewer.focus_note_marker(id, window, cx);
                    cx.notify();
                });
                window.refresh();
                let _ = window.draw(cx);
            });
        }
        cx.read(|cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.text.partial_painted_bounds(1).is_some());
            let (_, edits) = viewer.edit_snapshot().unwrap();
            let sharp_center = doc.note_pin_center(edits.get(sharp_note).unwrap()).unwrap();
            let missing_center = doc
                .note_pin_center(edits.get(missing_note).unwrap())
                .unwrap();
            assert!(doc.text.painted_contains(1, sharp_center));
            assert!(!doc.text.painted_contains(1, missing_center));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn partial_sharp_page_shows_full_live_stroke_while_gating_pen_down_and_committed_ink(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("quiet-partial-live-stroke", cx);
        let mut generation = 1000u64;
        let tall = PageBox {
            view_box: [0.0, 0.0, 612.0, 2048.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let reader_path = dir.join("tall-stroke.pdf");
        std::fs::write(&reader_path, b"%PDF-1.4\n").unwrap();
        let (wake_tx, _wake_rx) = std::sync::mpsc::sync_channel(64);
        let _opened = view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![tall];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            next(viewer, cx);
            for _ in 0..16 {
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
            let opened = super::super::reader::Readers::default().unanswered_pdf_pages(
                reader_path.clone(),
                vec![tall],
                wake_tx,
            );
            let (client, _rx) = opened.reader.subscribe();
            let doc = viewer.document.as_mut().unwrap();
            doc.reader = opened.reader.clone();
            doc.session = client;
            opened
        });
        let init_keys: Vec<_> = tick(&view, 0.0, cx)
            .images
            .into_iter()
            .filter_map(|(_, _, k)| k)
            .collect();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer.painted(init_keys, false, window, cx);
                viewer.arm(super::super::editor::Tool::Draw, cx);
                viewer.scroll_by(0.0, 240.0);
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
        });

        let (sharp_pt, blank_pt, painted_bottom_y) = cx.read(|cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            let partial = doc
                .text
                .partial_painted_bounds(1)
                .expect("page 1 must be partially revealed");
            let painted_bottom_y = partial
                .iter()
                .map(|b| f32::from(b.bottom()))
                .fold(f32::NEG_INFINITY, f32::max);
            let bounds = doc.text.placement(1).unwrap().bounds;
            let x = bounds.origin.x + bounds.size.width * 0.5;
            let sharp_pt = point(x, px(painted_bottom_y - 40.0));
            let blank_pt = point(x, px(painted_bottom_y + 80.0));
            assert!(doc.text.painted_contains(1, sharp_pt));
            assert!(!doc.text.painted_contains(1, blank_pt));
            (sharp_pt, blank_pt, painted_bottom_y)
        });

        // Pen-down on the unpainted strip stays rejected.
        view.update(cx, |viewer, _| {
            assert!(viewer.stroke_from(blank_pt));
            assert!(viewer.editor.stroke.is_none());
        });

        // Starting on the painted strip and dragging into the blank strip renders the live
        // stroke unclipped by the partial painted strip.
        let live_masks = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.stroke_from(sharp_pt));
                assert!(viewer.stroke_to(point(sharp_pt.x, px(painted_bottom_y - 10.0))));
                assert!(viewer.stroke_to(blank_pt));
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
            super::super::annotations::INK_MASKS.with(|masks| masks.borrow().clone())
        });
        assert!(
            !live_masks.is_empty()
                && live_masks
                    .iter()
                    .all(|mask| f32::from(mask.bottom()) >= f32::from(blank_pt.y)),
            "live stroke must use the page mask past the painted strip seam ({painted_bottom_y}), got {live_masks:?}"
        );

        // Committing the stroke keeps existing-annotation clipping at the partial strip seam.
        let committed_masks = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert!(viewer.stroke_end(cx));
                cx.notify();
            });
            window.refresh();
            let _ = window.draw(cx);
            super::super::annotations::INK_MASKS.with(|masks| masks.borrow().clone())
        });
        assert!(
            !committed_masks.is_empty()
                && committed_masks
                    .iter()
                    .all(|mask| f32::from(mask.bottom()) <= painted_bottom_y + 1.0),
            "committed ink must remain clipped to the painted strip seam ({painted_bottom_y}), got {committed_masks:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Eight views on and eight back in one motion, as fast as their tiles come.
    #[gpui::test]
    fn a_motion_back_to_its_start_finds_that_view_whole(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("rested-view", cx);
        let mut generation = 1000;
        let draw = |viewer: &mut Viewer, generation: &mut u64, cx: &mut Context<Viewer>| {
            next(viewer, cx);
            deliver_tiles(viewer, generation);
            let doc = viewer.document.as_mut().unwrap();
            for key in &viewer.planned {
                doc.tiles.painted(key, &mut viewer.ledger);
            }
            doc.tiles.frame_painted(&mut viewer.ledger);
            next(viewer, cx);
        };
        let (began, height) = view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(36 << 30)).join();
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(4.04);
            viewer.jump(3);
            draw(viewer, &mut generation, cx);
            (viewer.planned.clone(), viewer.viewport.1)
        });
        for way in [[1.0; 8], [-1.0; 8]].concat() {
            view.update(cx, |viewer, cx| draw(viewer, &mut generation, cx));
            cx.executor().advance_clock(Duration::from_millis(100));
            view.update(cx, |viewer, cx| {
                viewer.scroll_by(0.0, way * height);
                next(viewer, cx);
            });
        }
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.planned, began);
            assert!(viewer.document.as_ref().unwrap().tiles.all_ready(&began));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A book in a large window on a computer with 8 GB, at the top of page 4.
    fn large_window(viewer: &mut Viewer, cx: &mut Context<Viewer>) -> gpui::Bounds<Pixels> {
        let area = gpui::Bounds::new(Default::default(), gpui::size(px(1513.0), px(920.0)));
        let doc = viewer.document.as_mut().unwrap();
        doc.tiles.close(&mut viewer.ledger);
        doc.tiles.frame_painted(&mut viewer.ledger);
        doc.tiles.frame_painted(&mut viewer.ledger);
        viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
        let page = PageBox {
            view_box: [0.0, 0.0, 612.0, 792.0],
            rotation: 0,
            user_unit: 1.0,
        };
        doc.pages = vec![page; 30];
        doc.pages_generation += 1;
        viewer.continuous = true;
        viewer.zoom = super::super::Zoom::Manual(4.04);
        viewer.clear_quiet();
        viewer.prepare(area, 2.0, false, cx);
        viewer.jump(4);
        viewer.clear_page_turn_hold();
        viewer.clear_quiet();
        area
    }

    /// What left the glass keeps one copy, so a large window has room for two old views: the
    /// page just passed and the view the motion began at. Four tiles come in each frame. The
    /// last time the view is whole at the turn and none come after it: what had come was kept.
    #[gpui::test]
    fn a_large_window_keeps_the_page_just_passed_and_the_start(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("two-old-views", cx);
        let mut generation = 1000;
        let area = view.update(cx, large_window);
        let mut frame = |way: f64, tiles: usize, cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_micros(16_667));
            view.update(cx, |viewer, cx| {
                if way != 0.0 {
                    viewer.scroll_by(0.0, way * 920.0 / 6.0);
                }
                viewer.prepare(area, 2.0, false, cx);
                let doc = viewer.document.as_mut().unwrap();
                let gone = |key: &&TileKey| doc.tiles.image(key).is_none();
                let missing: Vec<_> = viewer.planned.iter().filter(gone).cloned().collect();
                for key in &viewer.planned {
                    doc.tiles.painted(key, &mut viewer.ledger);
                }
                doc.tiles.frame_painted(&mut viewer.ledger);
                let mut drawn = Vec::new();
                while drawn.len() < tiles
                    && let Some(key) = doc.tiles.next_visible_request(generation, &viewer.ledger)
                {
                    doc.tiles.delivered(generation, true, &mut viewer.ledger);
                    let image = super::super::page_picture(image::RgbaImage::new(4, 4)).unwrap();
                    doc.tiles.uploaded(&key, image, &mut viewer.ledger);
                    drawn.push(key);
                    generation += 1;
                }
                (missing, drawn)
            })
        };
        for (on, back, tiles) in [(3, 1, 4), (8, 8, 4), (3, 3, 0)] {
            view.update(cx, large_window);
            for _ in 0..40 {
                frame(0.0, usize::MAX, cx);
            }
            let (mut missing, mut lost, mut drawn) = (0, Vec::new(), Vec::new());
            let mut steps = [vec![(1.0, 4); on * 6], vec![(-1.0, tiles); back * 6]].concat();
            if tiles == 0 {
                steps[on * 6 - 1].1 = usize::MAX;
            }
            for (way, tiles) in steps {
                let (gone, came) = frame(way, tiles, cx);
                missing = gone.len();
                lost.push(gone.iter().filter(|key| drawn.contains(*key)).count());
                drawn.extend(came);
            }
            assert_eq!(missing, 0, "missing at the end of {on} on, {back} back");
            if tiles == 0 {
                let passed = &lost[on * 6..][..8];
                assert_eq!(
                    passed, [0; 8],
                    "had come and is gone from the views just passed"
                );
            }
            if back == 1 {
                let once: std::collections::HashSet<_> = drawn.iter().collect();
                assert_eq!(drawn.len(), once.len(), "drawn twice");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A zoom leaves the old size behind, and no scroll leads back to the view the motion began
    /// at. It has no room of its own then and goes first, in the first frame of the new size.
    #[gpui::test]
    fn a_zoom_gives_up_the_view_a_motion_began_at(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("zoomed-away", cx);
        let mut generation = 1000;
        let area = view.update(cx, large_window);
        let mut frame = |down: f64, cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_micros(16_667));
            view.update(cx, |viewer, cx| {
                if down != 0.0 {
                    viewer.scroll_by(0.0, down);
                }
                viewer.prepare(area, 2.0, false, cx);
                let doc = viewer.document.as_mut().unwrap();
                for key in &viewer.planned {
                    doc.tiles.painted(key, &mut viewer.ledger);
                }
                doc.tiles.frame_painted(&mut viewer.ledger);
                deliver_tiles(viewer, &mut generation);
                viewer.planned.clone()
            })
        };
        let began = (0..40).map(|_| frame(0.0, cx)).last().unwrap();
        for _ in 0..8 * 6 {
            frame(920.0 / 6.0, cx);
        }
        let kept = |cx: &VisualTestContext| {
            cx.read(|cx| {
                let tiles = &view.read(cx).document.as_ref().unwrap().tiles;
                let there = |key: &&TileKey| tiles.image(key).is_some();
                began.iter().filter(there).count()
            })
        };
        assert_eq!(kept(cx), began.len());
        view.update(cx, |viewer, cx| {
            viewer.zoom_by(0.25, area.center(), Duration::ZERO, cx)
        });
        frame(0.0, cx);
        assert_eq!(kept(cx), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn no_tidying_while_moving_and_once_after_stillness(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("step1-tidy", cx);
        let mut generation = 1000;
        let p25 = view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(0.5);
            // Warm far page 25 at 0.5x for KeepNear.
            viewer.jump(25);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            let p25 = viewer.planned[0].clone();
            viewer.jump(1);
            viewer.clear_page_turn_hold();
            viewer.clear_quiet();
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            p25
        });
        let paint = |cx: &mut VisualTestContext, gen_id: &mut u64| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let mut frame = next(viewer, cx);
                    for _ in 0..8 {
                        if !frame.waiting {
                            break;
                        }
                        deliver_tiles(viewer, gen_id);
                        frame = next(viewer, cx);
                    }
                    let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                    let _ = viewer.painted(keys, false, window, cx);
                });
            });
        };
        paint(cx, &mut generation);
        // Keep scrolling every 400 ms for 2 s: ready fires, but tidying never runs while moving.
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
            view.update(cx, |viewer, cx| wheel(viewer, 40.0, cx));
            paint(cx, &mut generation);
            cx.read(|cx| {
                let viewer = view.read(cx);
                let doc = viewer.document.as_ref().unwrap();
                assert!(viewer.rested);
                assert!(doc.tiles.image(&p25).is_some());
                assert!(viewer.tidy_task.is_some());
                assert!(viewer.release_task.is_none());
            });
        }
        // Still less than 1 s after the last move: no tidying yet.
        cx.executor().advance_clock(Duration::from_millis(900));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.tiles.image(&p25).is_some());
            assert!(viewer.tidy_task.is_some());
            assert!(viewer.release_task.is_none());
        });
        // Past 1 s stillness: tidying runs once (2 s KeepNear armed).
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            let doc = viewer.document.as_ref().unwrap();
            assert!(doc.tiles.image(&p25).is_some());
            assert!(viewer.tidy_task.is_none());
            assert!(viewer.release_task.is_some());
        });
        // KeepNear runs 2 s after tidying (= 3 s after last move), not at 2.9 s.
        cx.executor().advance_clock(Duration::from_millis(1850));
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            view.read(cx)
                .document
                .as_ref()
                .unwrap()
                .tiles
                .image(&p25)
                .is_some()
        }));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            view.read(cx)
                .document
                .as_ref()
                .unwrap()
                .tiles
                .image(&p25)
                .is_none()
        }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn card_stays_down_when_reading_at_404_percent_and_rises_once_per_fling(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("step1-card-404", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(4.04);
            viewer.jump(1);
            next(viewer, cx);
        });
        // Brisk reading at 404 % (row ~3200 px): ~1440 px in 192 ms would exceed old 6 views/s, never raises card.
        for _ in 0..12 {
            assert!(tick(&view, 120.0, cx).strip.is_none());
        }
        // Gentle scroll at 50 % (row ~396 px < view): crosses a page border without crossing a full view.
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(0.5);
            viewer.jump(1);
            next(viewer, cx);
        });
        for _ in 0..20 {
            assert!(tick(&view, 30.0, cx).strip.is_none());
        }
        // Fling at 404 % with a finger lift and 400 ms pause between two swipes: rises once, fades once.
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(4.04);
            viewer.jump(1);
            next(viewer, cx);
            touch(viewer, cx);
        });
        let mut levels = Vec::new();
        for _ in 0..6 {
            levels.push(tick(&view, 700.0, cx).strip.map_or(0.0, |s| s.opacity));
        }
        view.update(cx, lift);
        for _ in 0..25 {
            levels.push(tick(&view, 0.0, cx).strip.map_or(0.0, |s| s.opacity));
        }
        view.update(cx, touch);
        for _ in 0..6 {
            levels.push(tick(&view, 700.0, cx).strip.map_or(0.0, |s| s.opacity));
        }
        for _ in 0..90 {
            levels.push(tick(&view, 0.0, cx).strip.map_or(0.0, |s| s.opacity));
        }
        let changes = |f: fn(f32, f32) -> bool| levels.windows(2).filter(|w| f(w[0], w[1])).count();
        assert_eq!(changes(|a, b| a == 0.0 && b > 0.0), 1, "{levels:?}");
        assert_eq!(changes(|a, b| a == 1.0 && b < 1.0), 1, "{levels:?}");
        assert_eq!(levels.last(), Some(&0.0));
        // A single turn, a jump, and a zoom never raise the card.
        view.update(cx, |viewer, _| viewer.turn(true));
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, _| viewer.jump(20));
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, _| {
            viewer.zoom_to(super::super::Zoom::Manual(1.5), viewer.centre())
        });
        assert!(tick(&view, 0.0, cx).strip.is_none());
        // Space and a scrollbar track click in continuous view with the next page missing
        // are steps, not motion: no card and !quiet.on.
        view.update(cx, |viewer, cx| {
            viewer.jump(2);
            next(viewer, cx);
            viewer.scroll_screen(true);
        });
        let space = tick(&view, 0.0, cx);
        assert!(space.strip.is_none() && !cx.read(|cx| view.read(cx).quiet.on));
        view.update(cx, |viewer, cx| {
            viewer.zoom = super::super::Zoom::Manual(0.5);
            viewer.jump(2);
            next(viewer, cx);
            let before = viewer.scroll.top;
            let area = viewer.page_hitbox.as_ref().unwrap().bounds;
            let below = point(area.right() - px(4.0), area.bottom() - px(20.0));
            assert!(viewer.scrollbar_down(below));
            assert!(viewer.scroll.top > before);
        });
        let track = tick(&view, 0.0, cx);
        assert!(track.strip.is_none() && !cx.read(|cx| view.read(cx).quiet.on));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn short_fast_swipe_at_404_percent_clears_quiet_through_real_window(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("step1-window-quiet", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            book(viewer, 30, &mut generation, cx);
            viewer.zoom = super::super::Zoom::Manual(4.04);
            viewer.jump(1);
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            for _ in 0..8 {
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
            cx.notify();
        });
        cx.run_until_parked();
        for _ in 0..10 {
            if cx.update(|window, cx| window.simulate_next_frame(cx)) == 0 {
                break;
            }
            cx.run_until_parked();
        }
        // Short fast swipe at 404 % (900 px < row ~3200 px): quiet.on latches with no card.
        cx.executor().advance_clock(TICK);
        view.update(cx, |viewer, cx| {
            wheel(viewer, 900.0, cx);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| {
            let v = view.read(cx);
            v.quiet.on && v.quiet.card.is_none()
        }));
        // Leave the scrolled view's tiles missing: once glide settles, only quiet.on's
        // requested animation frames keep ticking until LATE (400 ms) clears quiet.on.
        for _ in 0..40 {
            cx.executor().advance_clock(TICK);
            let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            if asked == 0 {
                break;
            }
        }
        assert!(!cx.read(|cx| view.read(cx).quiet.on));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn opening_completes_while_scrolling_immediately(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("step1-open-scroll", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.pages = vec![page; 30];
            doc.pages_generation += 1;
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            viewer.status = super::super::Status::Presenting;
            viewer.rested = false;
            next(viewer, cx);
        });
        // Scroll fast immediately during Presenting so quiet.on latches true.
        for dy in [600.0, 1200.0, 1200.0] {
            tick(&view, dy, cx);
        }
        assert!(cx.read(|cx| {
            let v = view.read(cx);
            v.quiet.on && matches!(v.status, super::super::Status::Presenting)
        }));
        // Once the scrolled view's tiles arrive and paint, opening commits and rested turns true without waiting.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                for _ in 0..8 {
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
                let frame = next(viewer, cx);
                let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                let _ = viewer.painted(keys, false, window, cx);
                assert!(matches!(viewer.status, super::super::Status::Open));
                let frame = next(viewer, cx);
                let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                let _ = viewer.painted(keys, false, window, cx);
                assert!(viewer.rested);
                assert!(viewer.quiet.moving(cx.background_executor().now()));
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fullscreen_turn_shows_one_card_stays_across_quick_turns_and_stops_after_fade(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("fs-card-turns", cx);
        let mut generation = 1000;
        let rtl = "פרק ארוך ".repeat(40);
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            book(viewer, 30, &mut generation, cx);
            viewer
                .document
                .as_mut()
                .unwrap()
                .edits
                .as_mut()
                .unwrap()
                .import_metadata(crate::history::metadata::Metadata {
                    bookmarks: Some(vec![serde_json::json!({
                        "title": rtl.trim(),
                        "pageIndex": 1,
                    })]),
                    ..Default::default()
                });
            viewer.prepare_chapter(cx);
        });
        cx.run_until_parked();
        warm_pages(&view, &(1..=10).collect::<Vec<_>>(), 1, &mut generation, cx);
        warm_pages(&view, &[30], 1, &mut generation, cx);
        let draw_once = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                window.draw(cx).clear(cx);
            });
        };
        let drain_frames = |cx: &mut VisualTestContext| {
            let mut frames = 0;
            for _ in 0..120 {
                cx.executor().advance_clock(TICK);
                let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
                if asked == 0 {
                    break;
                }
                frames += 1;
            }
            frames
        };
        // Outside full screen: single turn, five quick turns, and jump never raise the card.
        view.update(cx, |viewer, _| viewer.turn(true));
        draw_once(cx);
        assert!(cx.read(|cx| view.read(cx).quiet.card.is_none()));
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_millis(100));
            view.update(cx, |viewer, _| viewer.turn(true));
            draw_once(cx);
            assert!(cx.read(|cx| view.read(cx).quiet.card.is_none()));
        }
        view.update(cx, |viewer, _| viewer.jump(1));
        draw_once(cx);
        assert!(cx.read(|cx| view.read(cx).quiet.card.is_none()));

        // Enter full screen at rest: no card, no endless frames.
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.dark = true;
            window.toggle_fullscreen();
            assert!(crate::shell::fullscreen(window));
        });
        draw_once(cx);
        assert!(
            drain_frames(cx) <= 1,
            "entering full screen settles without endless frames"
        );
        assert!(cx.read(|cx| view.read(cx).quiet.card.is_none()));

        // Single turn in full screen: card rises once, shows RTL bookmark + page number, fades once, stops.
        view.update(cx, |viewer, _| viewer.turn(true));
        draw_once(cx);
        assert!(cx.read(|cx| view.read(cx).quiet.card.is_some()));
        let mut levels = Vec::new();
        let mut saw_rtl = false;
        for _ in 0..100 {
            let frame = tick(&view, 0.0, cx);
            if let Some(strip) = &frame.strip {
                assert_eq!(strip.number.to_string(), "2 / 30");
                saw_rtl |= strip.title.as_deref() == Some(rtl.trim());
            }
            levels.push(frame.strip.as_ref().map_or(0.0, |s| s.opacity));
        }
        let changes = |f: fn(f32, f32) -> bool| levels.windows(2).filter(|w| f(w[0], w[1])).count();
        assert!(
            saw_rtl,
            "RTL bookmark title must appear on the full-screen card"
        );
        assert_eq!(changes(|a, b| a == 1.0 && b < 1.0), 1, "{levels:?}");
        assert_eq!(levels.last(), Some(&0.0));
        // Consume the animation frame requested while the card was visible; after it
        // paints the faded-out state, no further frames may be requested.
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        assert_eq!(
            drain_frames(cx),
            0,
            "card must not keep asking for frames after fading"
        );

        // Five quick turns in full screen: one card that stays, one fade.
        let mut quick_levels = vec![0.0];
        let mut quick_pages = Vec::new();
        for _ in 0..5 {
            view.update(cx, |viewer, _| viewer.turn(true));
            for _ in 0..6 {
                let frame = tick(&view, 0.0, cx);
                if let Some(strip) = &frame.strip {
                    quick_pages.push(strip.number.to_string());
                }
                quick_levels.push(frame.strip.as_ref().map_or(0.0, |s| s.opacity));
            }
        }
        for _ in 0..95 {
            let frame = tick(&view, 0.0, cx);
            quick_levels.push(frame.strip.as_ref().map_or(0.0, |s| s.opacity));
        }
        let q_changes =
            |f: fn(f32, f32) -> bool| quick_levels.windows(2).filter(|w| f(w[0], w[1])).count();
        assert_eq!(q_changes(|a, b| a == 0.0 && b > 0.0), 1, "{quick_levels:?}");
        assert_eq!(q_changes(|a, b| a == 1.0 && b < 1.0), 1, "{quick_levels:?}");
        assert_eq!(quick_levels.last(), Some(&0.0));
        quick_pages.dedup();
        assert_eq!(
            quick_pages,
            ["3 / 30", "4 / 30", "5 / 30", "6 / 30", "7 / 30"]
        );

        // Jump to last page raises card; turning past last page or jumping to same page does not.
        view.update(cx, |viewer, _| viewer.jump(30));
        assert_eq!(
            tick(&view, 0.0, cx).strip.unwrap().number.to_string(),
            "30 / 30"
        );
        for _ in 0..95 {
            tick(&view, 0.0, cx);
        }
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, _| viewer.turn(true));
        assert!(
            tick(&view, 0.0, cx).strip.is_none(),
            "turn at last page changes nothing and must not raise the card"
        );
        view.update(cx, |viewer, _| viewer.jump(30));
        assert!(
            tick(&view, 0.0, cx).strip.is_none(),
            "jump to current page must not raise the card"
        );

        // Slow scrolling in full screen crossing a page boundary never raises the card.
        view.update(cx, |viewer, _| viewer.jump(1));
        for _ in 0..95 {
            tick(&view, 0.0, cx);
        }
        assert!(tick(&view, 0.0, cx).strip.is_none());
        for _ in 0..50 {
            assert!(
                tick(&view, 20.0, cx).strip.is_none(),
                "slow scrolling in full screen follows the same one rule"
            );
        }
        assert!(cx.read(|cx| view.read(cx).page > 1));

        // Zoom and pinch in full screen never raise the card.
        view.update(cx, |viewer, _| {
            viewer.zoom_to(super::super::Zoom::Manual(1.5), viewer.centre())
        });
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, cx| {
            let pinch = gpui::PinchEvent {
                delta: 0.1,
                ..Default::default()
            };
            viewer.on_pinch(&pinch, None, cx);
        });
        assert!(tick(&view, 0.0, cx).strip.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fullscreen_cold_turn_counts_card_second_from_reveal(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("fs-card-cold", cx);
        let mut generation = 1000;
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.tiles.close(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            doc.tiles.frame_painted(&mut viewer.ledger);
            viewer.ledger = crate::ledger::Pool::for_memory(Some(8 << 30)).join();
            book(viewer, 10, &mut generation, cx);
            viewer.continuous = false;
            viewer.jump(1);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            let ready = next(viewer, cx);
            assert!(!ready.waiting && !ready.held);
        });
        cx.update(|window, _| {
            window.toggle_fullscreen();
            assert!(crate::shell::fullscreen(window));
        });
        view.update(cx, |viewer, _| viewer.quiet.fullscreen = true);

        // Turn to cold page 2: held for 600 ms with no card over held page 1.
        view.update(cx, |viewer, _| viewer.turn(true));
        for _ in 0..37 {
            let held = tick(&view, 0.0, cx);
            assert!(held.held, "cold page 2 stays held until tiles arrive");
            assert!(held.strip.is_none(), "card must never lie over held page 1");
        }

        // Tiles arrive at ~600 ms: card appears now and counts its 1 s from this frame.
        view.update(cx, |viewer, _| deliver_tiles(viewer, &mut generation));
        let revealed = tick(&view, 0.0, cx);
        assert!(!revealed.held);
        assert_eq!(revealed.strip.unwrap().number.to_string(), "2 / 10");

        // 900 ms after reveal (~1500 ms after turn): card must still be active.
        cx.executor().advance_clock(Duration::from_millis(900));
        let still_up = view.update(cx, next);
        assert!(
            still_up.strip.is_some() && cx.read(|cx| view.read(cx).quiet.card.is_some()),
            "slow cold page must not eat the card's 1 s lifetime"
        );

        // Past 1 s after reveal + fade: card fades once to None.
        cx.executor().advance_clock(Duration::from_millis(150));
        let mut levels = Vec::new();
        for _ in 0..30 {
            levels.push(tick(&view, 0.0, cx).strip.map_or(0.0, |s| s.opacity));
        }
        assert_eq!(levels.last(), Some(&0.0), "{levels:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fullscreen_single_page_turn_across_different_page_sizes(cx: &mut TestAppContext) {
        let (dir, view, cx) = editable_tab("fs-card-mixed-sizes", cx);
        let mut generation = 1000;
        let sizes = [
            PageBox {
                view_box: [0.0, 0.0, 612.0, 792.0],
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 1000.0, 500.0],
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 420.0, 1100.0],
                rotation: 0,
                user_unit: 1.0,
            },
        ];
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = sizes.to_vec();
            doc.pages_generation += 1;
            viewer.continuous = false;
            viewer.zoom = super::super::Zoom::Manual(1.0);
            next(viewer, cx);
            deliver_tiles(viewer, &mut generation);
            next(viewer, cx);
        });
        warm_pages(&view, &[1, 2, 3], 1, &mut generation, cx);

        // Outside full screen: no card across different page sizes.
        view.update(cx, |viewer, _| viewer.turn(true));
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, _| viewer.jump(1));
        assert!(tick(&view, 0.0, cx).strip.is_none());

        // In full screen: turning across different page sizes raises the card; turning at last page does not.
        cx.update(|window, _| {
            window.toggle_fullscreen();
            assert!(crate::shell::fullscreen(window));
        });
        view.update(cx, |viewer, _| viewer.quiet.fullscreen = true);
        view.update(cx, |viewer, _| viewer.turn(true));
        assert_eq!(
            tick(&view, 0.0, cx).strip.unwrap().number.to_string(),
            "2 / 3"
        );
        view.update(cx, |viewer, _| viewer.turn(true));
        assert_eq!(
            tick(&view, 0.0, cx).strip.unwrap().number.to_string(),
            "3 / 3"
        );
        for _ in 0..95 {
            tick(&view, 0.0, cx);
        }
        assert!(tick(&view, 0.0, cx).strip.is_none());
        view.update(cx, |viewer, _| viewer.turn(true));
        assert!(
            tick(&view, 0.0, cx).strip.is_none(),
            "turn at last page in single-page view must not raise the card"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
