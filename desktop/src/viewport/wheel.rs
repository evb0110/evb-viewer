//! What a wheel notch or a pinch does to the page, after Electron's
//! `documentWheelInteraction.ts`.
use crate::layout::{Geometry, Scroll};
use evb_pointer::{SCREEN_NOTCHES, SCROLL_ENDED, SCROLL_WAITED};
use gpui::{
    App, Modifiers, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, ScrollSource,
    TouchPhase, Window, px,
};
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Stable's quiet gap is only a fallback for devices without a phase signal.
const QUIET: Duration = Duration::from_millis(200);
const ZOOM_TAIL: Duration = Duration::from_millis(1400);
/// Momentum slower than this, in pixels a millisecond, turns no more pages:
/// a calm swipe is one page. A flick coasts at 3 and more.
const FAST_MOMENTUM: f64 = 1.5;

/// Lines GPUI reports for one wheel notch on X11 and Wayland, and the default
/// of the Windows setting.
const LINES_PER_NOTCH: f32 = 3.;

/// The lines of one notch here. None on macOS, whose wheel lines carry
/// acceleration instead: there one event is one notch, and finer wheels
/// report pixels.
fn lines_per_notch() -> Option<f64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
        };
        let mut lines = 0u32;
        // SAFETY: the call writes one u32 through the pointer.
        let read = unsafe {
            SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast(), 0)
        };
        // u32::MAX means a screen per notch, which arrives as pixels.
        if read != 0 && lines != 0 && lines != u32::MAX {
            return Some(f64::from(lines));
        }
    }
    (!cfg!(target_os = "macos")).then_some(f64::from(LINES_PER_NOTCH))
}

/// The wheel notches in a delta, or None for a touchpad's pixels; a high-resolution
/// wheel sends fractions of one. Lines count their vertical part. Where the system
/// moves a screen for each notch, either direction counts.
pub(super) fn notches(delta: ScrollDelta) -> Option<f64> {
    match delta {
        ScrollDelta::Lines(lines) => Some(of_lines(f64::from(lines.y), lines_per_notch())),
        ScrollDelta::Pixels(_) => screen_notches(delta).map(f64::abs),
    }
}

/// The notches in a delta where the system moves a screen for each, signed as the delta is.
pub(super) fn screen_notches(delta: ScrollDelta) -> Option<f64> {
    match delta {
        ScrollDelta::Lines(_) => None,
        ScrollDelta::Pixels(_) => SCREEN_NOTCHES.get().map(f64::from),
    }
}

fn of_lines(lines: f64, per_notch: Option<f64>) -> f64 {
    per_notch.map_or(1., |per_notch| lines.abs() / per_notch)
}

/// Chromium sends 120 logical pixels per notch on X11 and Wayland, and
/// 100 on Windows at the default three lines. Keep the OS line count and
/// pass GPUI's precise pixel deltas through unchanged.
pub(super) fn pixel_delta(delta: ScrollDelta) -> Point<Pixels> {
    let line = if cfg!(target_os = "linux") {
        120. / LINES_PER_NOTCH
    } else if cfg!(windows) {
        100. / LINES_PER_NOTCH
    } else {
        super::LINE
    };
    delta.pixel_delta(px(line))
}

/// The scroll under way, in whichever window and element it began.
#[derive(Clone, Copy, Default)]
struct Gesture {
    id: u64,
    window: u64,
    start: Point<Pixels>,
    contact: bool,
    coasting: bool,
    reversed: bool,
    last: Option<Instant>,
    delta: Point<Pixels>,
}

thread_local! {
    static GESTURE: Cell<Gesture> = Cell::default();
    static RESENDING: Cell<bool> = const { Cell::new(false) };
}

/// Where a packet belongs, or None when a press or a command ended its gesture. Fingers that move
/// begin the next one; without phases a pause or the other direction does.
fn place(event: &ScrollEvent, window: u64, now: Instant) -> Option<Point<Pixels>> {
    let mut gesture = GESTURE.get();
    // The vendored Mac and Windows backends send Touch for a scroll that coasts.
    let momentum = event.source == ScrollSource::Touch;
    let delta = pixel_delta(event.delta);
    let moves = delta != Point::default();
    let along = |of: fn(&Point<Pixels>) -> f32| of(&delta) * of(&gesture.delta);
    let reversed = along(|d| d.x.into()) + along(|d| d.y.into()) < 0.;
    let quiet = (gesture.last).is_none_or(|last| now.duration_since(last) >= QUIET);
    let started = event.touch_phase == TouchPhase::Started;
    let wheel = moves && !gesture.contact && (gesture.coasting || quiet);
    let finger = moves && gesture.contact;
    if !momentum && (started || wheel || (finger || reversed) && SCROLL_ENDED.get()) {
        SCROLL_ENDED.set(false);
        gesture = Gesture {
            id: gesture.id + 1,
            window,
            start: event.position,
            contact: started || finger,
            ..Gesture::default()
        };
    }
    let closed = matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled);
    gesture.contact &= !momentum && !closed;
    if moves {
        (gesture.last, gesture.delta) = (Some(now), delta);
        (gesture.coasting, gesture.reversed) = (momentum, reversed);
    } else if closed {
        gesture.last = None;
    }
    GESTURE.set(gesture);
    // A boundary moves nothing, and a zoom is for the point under the pointer.
    if !moves || intent(event.modifiers, cfg!(target_os = "macos")).zooms() {
        gesture.start = event.position;
    }
    (!moves || !SCROLL_ENDED.get() && gesture.window == window).then_some(gesture.start)
}

/// The window's first listener. GPUI gives a scroll to what lies under it, so a packet whose
/// pointer has moved on is sent again where its gesture began.
pub(crate) fn route(event: &ScrollEvent, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id().as_u64();
    let moves = pixel_delta(event.delta) != Point::default();
    let place = if RESENDING.get() {
        moves.then_some(event.position)
    } else {
        let place = place(event, id, cx.background_executor().now());
        if place.is_some() && (moves || event.touch_phase == TouchPhase::Started) {
            crate::workspace::session::record_input(cx);
        }
        place
    };
    if place == Some(event.position) {
        return;
    }
    cx.stop_propagation();
    let Some(place) = place else { return };
    let mut event = event.clone();
    window.defer(cx, move |window, cx| {
        RESENDING.set(true);
        let pointer = std::mem::replace(&mut event.position, place);
        window.dispatch_event(PlatformInput::Scroll(event.clone()), cx);
        // GPUI reads the pointer from each scroll: put it back, unheard by any element.
        (event.position, event.delta) = (pointer, ScrollDelta::default());
        window.dispatch_event(PlatformInput::Scroll(event), cx);
        RESENDING.set(false);
    });
}

/// A precise scroll without packets for this long has come to rest.
const REST: Duration = Duration::from_millis(50);
/// Packets that tell the speed: about 100 ms of a 60 Hz device.
const PACKETS: usize = 6;
/// How far behind the finger the view is shown, as a part of the time between two packets. With
/// the packets' own wait this is no later than showing each packet on the next frame.
const DELAY: f64 = 0.15;
/// The part of its distance to the packets' line that a frame makes up. Packets arrive up to half
/// a refresh early or late, so a frame keeps the speed and corrects its place gently.
const CORRECTION: f64 = 0.2;

/// Shows a precise scroll where it is at each frame, not at the last packet. Packets move the
/// true position, this places the view near it. It never moves against the finger. Any scroll
/// area can own one.
#[derive(Default)]
pub(super) struct Glide {
    /// When each of the newest packets was made, and how far it moved the view.
    packets: VecDeque<(Instant, [f64; 2])>,
    /// The true position and the shown one, while frames are due.
    places: Option<(Scroll, Scroll)>,
    frame: Option<Instant>,
    /// The next frame has been asked for. Two paints may come before it.
    asked: bool,
}

impl Glide {
    /// Whether to ask for a frame that moves or settles the view.
    pub(super) fn asks(&mut self) -> bool {
        self.places.is_some() && !std::mem::replace(&mut self.asked, true)
    }

    fn way(&self, axis: usize) -> f64 {
        self.packets.iter().map(|(_, by)| by[axis]).sum()
    }

    /// Ends it. What the view has not reached yet it does now, and where it is ahead it stays.
    /// Whatever else moved the view in between has the last word.
    pub(super) fn settle(&mut self, scroll: &mut Scroll) {
        if let Some((truth, shown)) = self.places
            && shown == *scroll
        {
            if (shown.left - truth.left) * self.way(0) <= 0. {
                (scroll.left, scroll.slack.x) = (truth.left, truth.slack.x);
            }
            if (shown.top - truth.top) * self.way(1) <= 0. {
                (scroll.top, scroll.slack.y) = (truth.top, truth.slack.y);
            }
        }
        *self = Self {
            asked: self.asked,
            ..Self::default()
        };
    }

    /// Before a packet: puts the view at the true position, which the packet moves. The other
    /// direction or a pause begins afresh.
    pub(super) fn resume(&mut self, now: Instant, by: [f64; 2], scroll: &mut Scroll) {
        let back = by[0] * self.way(0) + by[1] * self.way(1) < 0.;
        let late = |(last, _): &(Instant, _)| now.duration_since(*last) >= REST;
        if back || self.packets.back().is_some_and(late) {
            self.settle(scroll);
        } else if let Some((truth, shown)) = self.places.take()
            && shown == *scroll
        {
            *scroll = truth;
        }
    }

    /// After it: the packet took the true position from `before` to `scroll`. The view stays at
    /// `shown` until the next frame, or goes along while nothing tells the speed yet.
    pub(super) fn hear(&mut self, now: Instant, before: Scroll, shown: Scroll, to: &mut Scroll) {
        let made = now.checked_sub(SCROLL_WAITED.get()).unwrap_or(now);
        let at = self.packets.back().map_or(made, |last| made.max(last.0));
        self.packets
            .push_back((at, [to.left - before.left, to.top - before.top]));
        if self.packets.len() > PACKETS {
            self.packets.pop_front();
        }
        let truth = *to;
        if self.packets[0].0 < at {
            *to = shown;
        }
        self.places = Some((truth, *to));
    }

    /// Moves the view to its place at this frame.
    pub(super) fn step(&mut self, now: Instant, geometry: &Geometry, scroll: &mut Scroll) {
        self.asked = false;
        let (Some((truth, shown)), Some(&(first, _)), Some(&(last, by))) =
            (self.places, self.packets.front(), self.packets.back())
        else {
            return;
        };
        if SCROLL_ENDED.get() || shown != *scroll || now.duration_since(last) >= REST {
            return self.settle(scroll);
        }
        let elapsed = (self.frame.replace(now)).map(|at| now.duration_since(at).as_secs_f64());
        if first == last {
            return;
        }
        let count = self.packets.len() as f64;
        let delay = (last - first).as_secs_f64() / (count - 1.) * DELAY;
        let offset = [shown.left - truth.left, shown.top - truth.top];
        let [dx, dy] = [0, 1].map(|axis| {
            // The least-squares line through the packets, in time from now and distance from the
            // true position.
            let mut place = 0.;
            let points = self.packets.iter().rev().map(|(at, by)| {
                let point = (-now.duration_since(*at).as_secs_f64(), place);
                place -= by[axis];
                point
            });
            let points: Vec<(f64, f64)> = points.collect();
            let time = points.iter().map(|p| p.0).sum::<f64>() / count;
            let mean = points.iter().map(|p| p.1).sum::<f64>() / count;
            let (rise, run) = points.iter().fold((0., 0.), |(rise, run), p| {
                let t = p.0 - time;
                (rise + t * (p.1 - mean), run + t * t)
            });
            let speed = rise / run;
            let line = mean - speed * (delay + time);
            let next = match elapsed {
                Some(elapsed) if count > 2. => {
                    let kept = offset[axis] + speed * elapsed;
                    kept + (line - kept) * CORRECTION
                }
                _ => line,
            };
            // Half a packet ahead of the true position at most, and never back.
            let (way, packet) = (self.way(axis).signum(), by[axis].abs());
            (next * way)
                .clamp(packet * -1.5, packet * 0.5)
                .max(offset[axis] * way)
                * way
        });
        *scroll = geometry.scrolled(truth, dx, dy);
        self.places = Some((truth, *scroll));
    }
}

/// What the gesture under way does to the pages.
#[derive(Default)]
pub(super) struct Stream {
    pub(super) glide: Glide,
    gesture: u64,
    zoom: Option<Instant>,
    /// Whether the gesture under way has turned a page, and the travel since.
    turned: bool,
    travel: f64,
    /// Wheel notches at a page edge not yet spent on a row. A turn spends a
    /// whole one, so after part of a notch this is negative.
    notch: f64,
    sample: Option<Instant>,
    speed: Option<f64>,
    /// This gesture's momentum has slowed: it turns nothing more.
    slowed: bool,
}

impl Stream {
    /// A landing ends the scroll that moves this view, not one elsewhere.
    pub(super) fn fence(&mut self, scroll: &mut Scroll) {
        self.glide.settle(scroll);
        self.notch = 0.;
        if self.holds() {
            SCROLL_ENDED.set(true);
        }
    }

    pub(super) fn holds(&self) -> bool {
        self.gesture > 0 && self.gesture == GESTURE.get().id
    }

    pub(super) fn zooming(&self, now: Instant) -> bool {
        self.zoom.is_some_and(|t| now.duration_since(t) < QUIET)
    }

    pub(super) fn coasting(&self) -> bool {
        self.holds() && !SCROLL_ENDED.get() && GESTURE.get().coasting
    }

    pub(super) fn zoom(&mut self, now: Instant) {
        self.zoom = Some(now);
        self.turned = false;
    }

    /// A zero-delta boundary never cancels a reveal or counts as a new drive.
    pub(super) fn observe(&mut self, delta: (f64, f64), zoom: bool, now: Instant) -> bool {
        let gesture = GESTURE.get();
        if delta == (0., 0.) {
            return false;
        }
        let (new, momentum) = (!self.holds(), gesture.coasting);
        self.gesture = gesture.id;
        if gesture.reversed {
            self.notch = 0.;
        }
        if new || gesture.reversed && !momentum {
            self.turned = false;
            self.speed = None;
            self.slowed = false;
        }
        let elapsed = self
            .sample
            .replace(now)
            .map_or(16., |at| now.duration_since(at).as_secs_f64() * 1000.);
        if momentum {
            // Smoothed, so that one late packet does not end a fast run.
            let rate = delta.1.abs() / elapsed.max(8.);
            let speed = self
                .speed
                .map_or(rate, |speed| rate + (speed - rate) * (-elapsed / 50.).exp());
            self.speed = Some(speed);
            self.slowed |= speed < FAST_MOMENTUM;
        }
        if zoom {
            self.zoom(now);
        } else if new && gesture.contact {
            self.zoom = None;
        } else if self
            .zoom
            .is_some_and(|t| now.duration_since(t) <= ZOOM_TAIL)
        {
            return false;
        }
        true
    }

    /// Vertical travel of the packet just accepted, for the turns after the first.
    pub(super) fn travel(&mut self, dy: f64) {
        if self.turned && !self.slowed {
            self.travel += dy.abs();
        }
    }

    /// Wheel notches of the packet just accepted, at a page edge.
    pub(super) fn notch(&mut self, notches: f64) {
        self.notch += notches;
    }

    /// The page scrolled within itself: its edge is met afresh.
    pub(super) fn interior(&mut self) {
        self.notch = 0.;
    }

    /// Whether to turn now, at a row `height` tall. The first turn of a gesture
    /// is immediate; each further one costs that much travel, as scrolling past
    /// the row would. On a wheel a row costs one notch, turning as it begins.
    pub(super) fn turn(&mut self, height: f64, wheel: bool) -> bool {
        if self.slowed {
            return false;
        }
        if wheel {
            // Thirds of a notch do not add up to exactly one.
            if self.notch <= 1e-3 {
                return false;
            }
            self.notch -= 1.;
            self.turned = true;
        } else if !self.turned {
            self.turned = true;
            self.travel = 0.;
        } else if self.travel >= height {
            self.travel -= height;
        } else {
            return false;
        }
        true
    }

    /// Whether the gesture under way has turned a page.
    pub(super) fn turned(&self) -> bool {
        self.turned
    }
}

/// Zoom per wheel pixel: a pinch's rate, and Ctrl-wheel's, which Windows and
/// Linux touchpads send for a pinch.
const SENSITIVITY: f64 = 0.0016;
/// Command-wheel is a deliberate zoom, so it covers more scale per pixel (#2510).
const COMMAND_GAIN: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Intent {
    /// Move the page by the event's own deltas.
    Scroll,
    /// Multiply the zoom by `exp(dy * rate)`, `dy` positive toward the user.
    Zoom { rate: f64 },
}

impl Intent {
    pub(super) fn zooms(self) -> bool {
        matches!(self, Intent::Zoom { .. })
    }
}

/// Command zooms everywhere and Ctrl zooms off macOS, where Ctrl-wheel is
/// left to scrolling as Electron leaves it to the system.
pub(super) fn intent(modifiers: Modifiers, mac: bool) -> Intent {
    if modifiers.platform {
        Intent::Zoom {
            rate: SENSITIVITY * COMMAND_GAIN,
        }
    } else if modifiers.control && !mac {
        Intent::Zoom { rate: SENSITIVITY }
    } else {
        Intent::Scroll
    }
}

/// The zoom factor of one pinch update. GPUI reports the change in scale on
/// every platform: 0.1 is a tenth larger. The page follows the fingers, the
/// rate Ctrl-wheel takes from a Windows or Linux touchpad pinch.
pub(super) fn pinch_factor(delta: f32) -> Option<f64> {
    let factor = 1.0 + f64::from(delta);
    (factor.is_finite() && factor > 0.0 && factor != 1.0).then_some(factor)
}

/// A packet as the window hands it on, for tests without one.
#[cfg(test)]
impl super::Viewer {
    pub(super) fn hear(&mut self, event: &ScrollEvent, cx: &mut gpui::Context<Self>) {
        if place(event, 0, cx.background_executor().now()).is_some() {
            self.on_wheel(event, None, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    impl Stream {
        fn hear(
            &mut self,
            phase: TouchPhase,
            momentum: bool,
            delta: (f64, f64),
            zoom: bool,
            now: Instant,
        ) -> bool {
            let event = ScrollEvent {
                delta: ScrollDelta::Pixels(point(px(delta.0 as f32), px(delta.1 as f32))),
                touch_phase: phase,
                source: [ScrollSource::Pointer, ScrollSource::Touch][usize::from(momentum)],
                ..Default::default()
            };
            place(&event, 0, now).is_some() && self.observe(delta, zoom, now)
        }
    }

    fn held(control: bool, platform: bool, shift: bool) -> Modifiers {
        Modifiers {
            control,
            platform,
            shift,
            ..Default::default()
        }
    }

    #[test]
    fn the_wheel_follows_electron_across_modifiers_and_systems() {
        let pinch = Intent::Zoom { rate: SENSITIVITY };
        let command = Intent::Zoom {
            rate: SENSITIVITY * COMMAND_GAIN,
        };
        // (control, platform, shift), macOS, other systems.
        let table = [
            ((false, false, false), Intent::Scroll, Intent::Scroll),
            ((false, false, true), Intent::Scroll, Intent::Scroll),
            ((true, false, false), Intent::Scroll, pinch),
            ((true, false, true), Intent::Scroll, pinch),
            ((false, true, false), command, command),
            ((true, true, false), command, command),
            ((false, true, true), command, command),
        ];
        for ((control, platform, shift), mac, other) in table {
            let modifiers = held(control, platform, shift);
            assert_eq!(intent(modifiers, true), mac, "macOS {modifiers:?}");
            assert_eq!(intent(modifiers, false), other, "other {modifiers:?}");
        }
        let alt = Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(intent(alt, true), Intent::Scroll);
        assert_eq!(intent(alt, false), Intent::Scroll);
    }

    #[test]
    fn a_pinch_scales_by_its_own_change_and_ignores_impossible_ones() {
        assert_eq!(pinch_factor(0.1), Some(1.0 + f64::from(0.1_f32)));
        assert_eq!(pinch_factor(-0.5), Some(0.5));
        assert_eq!(pinch_factor(0.0), None, "a gesture's start and end");
        assert_eq!(pinch_factor(-1.0), None);
        assert_eq!(pinch_factor(f32::NAN), None);
        assert_eq!(pinch_factor(f32::INFINITY), None);
    }

    fn packet(y: f32, phase: gpui::TouchPhase) -> gpui::ScrollEvent {
        gpui::ScrollEvent {
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(y))),
            touch_phase: phase,
            ..Default::default()
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    #[gpui::test]
    fn discrete_wheel_notches_match_chromium(cx: &mut gpui::TestAppContext) {
        let (distance, burst) = if cfg!(windows) {
            (100., 4.220696)
        } else {
            (120., 5.629384)
        };
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut event = ScrollEvent {
                delta: gpui::ScrollDelta::Lines(gpui::point(0., -3.)),
                ..Default::default()
            };
            let top = viewer.scroll.top;
            viewer.hear(&event, cx);
            assert_eq!(viewer.scroll.top - top, distance);
            // Windows includes the user's lines-per-notch setting in the delta.
            event.delta = ScrollDelta::Lines(gpui::point(0., -6.));
            viewer.hear(&event, cx);
            assert_eq!(viewer.scroll.top - top, distance * 3.);

            // C10 sends three Ctrl+wheel packets of three notches each.
            viewer.zoom_to(super::super::Zoom::Manual(1.), viewer.centre());
            event.modifiers.control = true;
            event.delta = gpui::ScrollDelta::Lines(gpui::point(0., 9.));
            for _ in 0..3 {
                viewer.hear(&event, cx);
            }
            let ratio = viewer.scale(viewer.viewport);
            assert!((ratio - burst).abs() < 1e-6, "{ratio}");
        });
    }

    #[gpui::test]
    fn precise_wheel_motion_keeps_its_fractional_pixels(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let top = viewer.scroll.top;
            viewer.hear(&packet(-12.75, TouchPhase::Started), cx);
            assert_eq!(viewer.scroll.top - top, 12.75);
        });
    }

    /// A second of a real scroll that looked jerky: when its packets and the refreshes of a 60 Hz
    /// screen came, in tenths of a millisecond.
    const CAME: [u64; 57] = [
        0, 150, 256, 502, 618, 987, 1003, 1157, 1319, 1483, 1612, 1815, 1937, 2149, 2245, 2485,
        2586, 2815, 2928, 3150, 3249, 3486, 3581, 3821, 3946, 4321, 4470, 4655, 4761, 4987, 5135,
        5328, 5443, 5649, 5813, 5985, 6273, 6317, 6472, 6654, 6777, 7164, 7292, 7674, 7741, 7985,
        8114, 8319, 8552, 8655, 8756, 8998, 9121, 9335, 9482, 9822, 9856,
    ];
    const REFRESHES: [u64; 61] = [
        150, 331, 502, 647, 817, 987, 1157, 1320, 1483, 1646, 1815, 1983, 2149, 2322, 2485, 2671,
        2815, 2987, 3164, 3340, 3486, 3662, 3825, 3988, 4155, 4321, 4488, 4655, 4818, 4987, 5158,
        5328, 5486, 5650, 5818, 5985, 6151, 6317, 6485, 6654, 6830, 6997, 7164, 7319, 7486, 7653,
        7820, 7985, 8149, 8318, 8486, 8655, 8816, 8998, 9152, 9335, 9495, 9655, 9822, 9988, 10154,
    ];

    /// Packets through the window, each moving the view by its second number, and where the view
    /// was at each refresh. Twelve more refreshes follow the last.
    fn shown_at(
        packets: &[(u64, f32)],
        refreshes: &[u64],
        cx: &mut gpui::TestAppContext,
    ) -> Vec<f64> {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("glide", cx);
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![super::super::tab::tests::PAGE; 120];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            cx.notify();
        });
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            cx.read(|cx| view.read(cx).scroll.top)
        };
        let start = draw(cx);
        let (mut clock, mut packets) = (0, packets.iter().peekable());
        let mut shown = Vec::new();
        let last = *refreshes.last().unwrap();
        for at in (refreshes.iter().copied()).chain((1..=12).map(|n| last + n * 167)) {
            let mut wait = |until: u64, cx: &mut gpui::VisualTestContext| {
                let time = Duration::from_micros((until - clock) * 100);
                cx.executor().advance_clock(time);
                clock = until;
            };
            while let Some((came, by)) = packets.next_if(|packet| packet.0 <= at) {
                wait(*came, cx);
                cx.simulate_event(ScrollEvent {
                    position: point(px(400.), px(400.)),
                    ..packet(-by, TouchPhase::Moved)
                });
            }
            wait(at, cx);
            shown.push(draw(cx) - start);
        }
        assert!(cx.read(|cx| view.read(cx).wheel.glide.places.is_none()));
        let _ = std::fs::remove_dir_all(dir);
        shown
    }

    /// The refreshes within the movement that showed none, and the largest change from one to the
    /// next.
    fn unevenness(shown: &[f64]) -> (usize, f64) {
        let moves: Vec<f64> = shown.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let jumps = moves.windows(2).map(|pair| (pair[1] - pair[0]).abs());
        (
            moves.iter().filter(|by| by.abs() < 1.).count(),
            jumps.fold(0., f64::max),
        )
    }

    #[gpui::test]
    fn every_refresh_of_a_precise_scroll_moves_the_page_evenly(cx: &mut gpui::TestAppContext) {
        let packets = CAME.map(|at| (at, 40.));
        let halves = REFRESHES.windows(2).map(|pair| (pair[0] + pair[1]) / 2);
        let mut fast: Vec<u64> = REFRESHES.into_iter().chain(halves).collect();
        fast.sort_unstable();
        for (name, refreshes) in [("60 Hz", &REFRESHES[..]), ("120 Hz", &fast[..])] {
            let shown = shown_at(&packets, refreshes, cx);
            let direct: Vec<f64> = (refreshes.iter())
                .map(|at| packets.iter().filter(|p| p.0 <= *at).count() as f64 * 40.)
                .collect();
            // The first packets tell no speed yet.
            let moving = 4..refreshes.len();
            let (before, after) = (
                unevenness(&direct[moving.clone()]),
                unevenness(&shown[moving]),
            );
            println!(
                "{name}: {} refreshes, {before:?} to {after:?}",
                refreshes.len()
            );
            // Where no packet comes for 38 ms the page rests once it is half a packet ahead.
            assert!(
                after.0 * 6 <= before.0 && after.1 <= before.1 * 0.6,
                "{name}: {before:?} to {after:?}"
            );
            assert!(shown.is_sorted(), "{name}: never back");
            let over = shown.last().unwrap() - direct.last().unwrap();
            assert!((0. ..=20.).contains(&over), "{name}: {over}");
        }
    }

    /// Windows can move a screen for each notch, which arrives in pixels.
    #[gpui::test]
    fn a_notch_of_a_whole_screen_shows_at_once_and_ends_at_its_sum(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("screen-notch", cx);
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![super::super::tab::tests::PAGE; 120];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            viewer.zoom = super::super::Zoom::Manual(2.);
            cx.notify();
        });
        let window = cx.update(|window, _| f32::from(window.viewport_size().height));
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        };
        let roll = |notches: f32, cx: &mut gpui::VisualTestContext| {
            SCREEN_NOTCHES.set(Some(-notches));
            cx.simulate_event(ScrollEvent {
                position: point(px(400.), px(400.)),
                ..packet(-notches * window, TouchPhase::Moved)
            });
            SCREEN_NOTCHES.set(None);
        };
        let place = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| (view.read(cx).scroll.top, view.read(cx).page))
        };
        draw(cx);
        // A notch goes as far as Space, which keeps the last lines of the page area in sight.
        let (top, screen) = cx.read(|cx| (view.read(cx).scroll.top, view.read(cx).viewport.1));
        view.update(cx, |viewer, cx| {
            viewer.scroll_screen(true);
            cx.notify();
        });
        draw(cx);
        let mut sum = place(cx).0;
        let step = sum - top;
        assert!(
            step > screen * 0.8 && step < screen && screen < f64::from(window),
            "{step} of {screen} in {window}"
        );
        for notches in [
            &[1.][..],
            &[1., 1.],
            &[1., 1., 1.],
            &[1., 1., 1., -1.],
            &[0.25; 4],
        ] {
            for &notch in notches {
                roll(notch, cx);
                sum += f64::from(notch) * step;
                for _ in 0..2 {
                    draw(cx);
                    assert!((place(cx).0 - sum).abs() < 0.01, "{notches:?}");
                }
            }
            (0..15).for_each(|_| draw(cx));
            assert!((place(cx).0 - sum).abs() < 0.01, "{notches:?}: at rest");
        }

        // Page by page each notch turns one.
        view.update(cx, |viewer, cx| {
            viewer.set_continuous(false);
            viewer.zoom_to(super::super::Zoom::FitHeight, viewer.centre());
            viewer.jump(5);
            cx.notify();
        });
        draw(cx);
        for page in [6, 7, 8] {
            roll(1., cx);
            (0..2).for_each(|_| draw(cx));
            assert_eq!(place(cx).1, page);
        }
        // Sideways it turns none and goes by the width, with Shift too.
        view.update(cx, |viewer, cx| {
            viewer.zoom_to(super::super::Zoom::Manual(8.), viewer.centre());
            viewer.scroll.left = 0.;
            cx.notify();
        });
        draw(cx);
        let side = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| (view.read(cx).scroll.left, view.read(cx).scroll.top))
        };
        let step = super::super::screen_step(cx.read(|cx| view.read(cx).viewport.0));
        let (left, top) = side(cx);
        for (notch, sum, shift, way) in [
            (-1., 1., false, point(px(-900.), px(0.))),
            (1., 0., true, point(px(0.), px(900.))),
        ] {
            SCREEN_NOTCHES.set(Some(notch));
            cx.simulate_event(ScrollEvent {
                position: point(px(400.), px(400.)),
                delta: ScrollDelta::Pixels(way),
                modifiers: Modifiers {
                    shift,
                    ..Default::default()
                },
                ..Default::default()
            });
            SCREEN_NOTCHES.set(None);
            (0..2).for_each(|_| draw(cx));
            let now = side(cx);
            assert!(
                (now.0 - left - sum * step).abs() < 0.01 && now.1 == top,
                "{sum}: {now:?}"
            );
            assert_eq!(place(cx).1, 8);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_precise_scroll_stops_and_turns_without_a_step_back(cx: &mut gpui::TestAppContext) {
        let refreshes: Vec<u64> = (0..40).map(|n| n * 167).collect();
        // Slow to the end: the page rests within a pixel of the packets' sum.
        let slow: Vec<_> = (0..20)
            .map(|n| (n * 167 + 60, if n < 10 { 20. } else { 2. }))
            .collect();
        let shown = shown_at(&slow, &refreshes, cx);
        assert!(shown.is_sorted(), "{shown:?}");
        assert!((shown.last().unwrap() - 220.).abs() <= 1., "{shown:?}");

        let back: Vec<_> = (0..20)
            .map(|n| (n * 167 + 60, if n < 10 { 20. } else { -20. }))
            .collect();
        let shown = shown_at(&back, &refreshes, cx);
        let turn = shown
            .iter()
            .position(|top| *top == shown.iter().copied().fold(0., f64::max));
        let (there, again) = shown.split_at(turn.unwrap());
        assert!(
            there.is_sorted() && again.is_sorted_by(|a, b| a >= b),
            "{shown:?}"
        );
        assert!(unevenness(&shown[3..]).1 <= 50., "{shown:?}");
        assert!(shown.last().unwrap().abs() <= 20., "{shown:?}");
    }

    #[gpui::test]
    fn navigation_owns_the_landing_until_new_contact(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.hear(&packet(-35., Started), cx);
            viewer.jump(2);
            let landing = viewer.scroll;
            let coast = |y| ScrollEvent {
                source: ScrollSource::Touch,
                ..packet(y, Moved)
            };
            viewer.hear(&coast(-30.), cx);
            assert_eq!(viewer.scroll, landing);
            viewer.hear(&packet(-20., Started), cx);
            assert!(viewer.scroll.top > landing.top);
            viewer.follow_link(1, cx);
            let landing = viewer.scroll;
            viewer.hear(&coast(-16.), cx);
            assert_eq!(viewer.scroll, landing);
            viewer.turn(true);
            viewer.turn(true);
            assert_eq!(viewer.page, 3, "held keys use the pending target");
        });
    }

    /// The owner's case: a page narrower than the window, the pointer near
    /// its right edge, every packet and frame through the window.
    #[gpui::test]
    fn a_zoom_wheel_keeps_the_point_under_the_pointer_on_a_narrow_page(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::Zoom;
        let (dir, view, cx) = super::super::tab::tests::editable_tab("zoom-pointer", cx);
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        };
        // The point near the first page's right top corner, in the window.
        let corner = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let viewer = view.read(cx);
                let page = viewer.geometry.as_ref().unwrap().page_rects[0];
                (
                    f64::from(viewer.origin.0) + page.left + page.width * 0.95 - viewer.scroll.left,
                    f64::from(viewer.origin.1) + page.top + page.height * 0.1 - viewer.scroll.top,
                )
            })
        };
        view.update(cx, |viewer, cx| {
            viewer.zoom_to(Zoom::Manual(0.22), viewer.centre());
            cx.notify();
        });
        draw(cx);
        let (start, home) = (corner(cx), cx.read(|cx| view.read(cx).scroll));
        let spin = |dy: f32, cx: &mut gpui::VisualTestContext| {
            for _ in 0..10 {
                cx.simulate_event(gpui::ScrollEvent {
                    position: point(px(start.0 as f32), px(start.1 as f32)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                    modifiers: Modifiers {
                        platform: cfg!(target_os = "macos"),
                        control: !cfg!(target_os = "macos"),
                        ..Default::default()
                    },
                    ..Default::default()
                });
                draw(cx);
                let now = corner(cx);
                assert!(
                    (now.0 - start.0).abs() < 0.6 && (now.1 - start.1).abs() < 0.6,
                    "{start:?} moved to {now:?}"
                );
            }
        };
        spin(20., cx);
        let zoomed = cx.read(|cx| view.read(cx).zoom_scale_for_test());
        assert!(zoomed > 0.3, "{zoomed}");
        spin(-20., cx);
        let end = cx.read(|cx| view.read(cx).scroll);
        assert!((end.left - home.left).abs() < 0.6 && (end.top - home.top).abs() < 0.6);
        // A fit has a place of its own.
        spin(20., cx);
        view.update(cx, |viewer, _| {
            viewer.zoom_to(Zoom::FitWidth, viewer.centre());
            assert_eq!(viewer.scroll.slack, Default::default());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_flick_turns_one_fitted_page(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.set_continuous(false);
            viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
            viewer.jump(1);
            viewer.hear(&packet(-50., Started), cx);
            for y in [-46., -32., -28., -15., -8.] {
                viewer.hear(&packet(y, Moved), cx);
            }
            assert_eq!(viewer.page, 2);
            viewer.hear(&packet(-40., Started), cx);
            assert_eq!(viewer.page, 3);
        });
    }

    #[gpui::test]
    fn a_mostly_horizontal_packet_never_turns_a_fitted_page(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.set_continuous(false);
            viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
            viewer.jump(2);
            let across = |y, phase| {
                let mut event = packet(y, phase);
                event.delta = gpui::ScrollDelta::Pixels(gpui::point(gpui::px(-96.), gpui::px(y)));
                event
            };
            for y in [-1., 1., 0.] {
                viewer.hear(&across(y, Started), cx);
                assert_eq!(viewer.page, 2, "y={y}");
            }
            viewer.hear(&packet(-50., Started), cx);
            viewer.hear(&across(-1., Moved), cx);
            assert_eq!(viewer.page, 3, "wobble stays in the turning gesture");
        });
    }

    #[gpui::test]
    fn releasing_the_zoom_modifier_does_not_scroll_the_page(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::Moved;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.jump(2);
            let mut zoom = packet(-30., Moved);
            zoom.modifiers.platform = true;
            viewer.hear(&zoom, cx);
            let landing = viewer.scroll;
            viewer.hear(&packet(-20., Moved), cx);
            assert_eq!(viewer.scroll, landing);
        });
    }
    #[test]
    fn page_turns_match_the_stable_wheel_traces() {
        // Recorded at 7c7a15f337 from createWheelFlipGate. Each sample
        // contains time in ms, vertical pixels, optional momentum and line mode.
        // Calm swipes turn as Stable does. Next differs where input is long or
        // strong: the turns are those of fitted rows 800 pixels tall.
        #[derive(serde::Deserialize)]
        struct Trace {
            name: String,
            samples: Vec<Vec<i64>>,
            turns: Vec<i64>,
        }
        let traces: Vec<Trace> =
            serde_json::from_str(include_str!("../../tests/fixtures/wheel-turns.json")).unwrap();
        let start = Instant::now();
        for trace in traces {
            let mut stream = Stream::default();
            let mut turns = Vec::new();
            for sample in trace.samples {
                let now = start + Duration::from_millis(sample[0] as u64);
                let dy = sample[1] as f64;
                let momentum = sample.get(2) == Some(&1);
                if stream.hear(TouchPhase::Moved, momentum, (0., dy), false, now) {
                    let wheel = sample.get(3) == Some(&1);
                    stream.travel(dy);
                    if wheel {
                        stream.notch(1.);
                    }
                    if stream.turn(800., wheel) {
                        turns.push(sample[0]);
                    }
                }
            }
            assert_eq!(turns, trace.turns, "{}", trace.name);
        }
    }

    #[test]
    fn phased_drives_survive_delivery_gaps_and_unphased_wheels_use_quiet_or_reversal() {
        use TouchPhase::*;
        let start = Instant::now();
        let mut stream = Stream::default();
        let scroll = |stream: &mut Stream, phase, dy, ms| {
            stream.hear(
                phase,
                false,
                (0., dy),
                false,
                start + Duration::from_millis(ms),
            )
        };
        assert!(scroll(&mut stream, Started, 30., 0));
        stream.fence(&mut Scroll::default());
        assert!(scroll(&mut stream, Moved, 15., 400));
        assert!(!scroll(&mut stream, Ended, 0., 420));
        assert!(scroll(&mut stream, Started, 12., 425));
        assert!(!scroll(&mut stream, Ended, 0., 450));
        assert!(scroll(&mut stream, Moved, 15., 480));
        stream.fence(&mut Scroll::default());
        assert!(!scroll(&mut stream, Moved, 8., 500));
        assert!(scroll(&mut stream, Moved, -3., 510));
        stream.fence(&mut Scroll::default());
        assert!(scroll(&mut stream, Moved, -3., 720));
    }

    #[test]
    fn pinch_momentum_cannot_scroll_but_fresh_contact_can() {
        let now = Instant::now();
        let mut stream = Stream::default();
        stream.zoom(now);
        assert!(stream.zooming(now));
        assert!(!stream.hear(
            TouchPhase::Moved,
            true,
            (0., 4.),
            false,
            now + Duration::from_millis(900)
        ));
        assert!(stream.hear(
            TouchPhase::Started,
            false,
            (0., 4.),
            false,
            now + Duration::from_millis(910)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn appkit_momentum_reaches_next_and_never_reclaims_a_jump() {
        use objc2_app_kit::NSEventPhase as Phase;
        let mut stream = Stream::default();
        let start = Instant::now();
        let deliver = |stream: &mut Stream, ms, contact, momentum, dy| {
            let (source, touch_phase) =
                gpui_platform_macos::MacPlatform::scroll_phase(contact, momentum);
            let momentum = source == ScrollSource::Touch;
            let now = start + Duration::from_millis(ms);
            stream.hear(touch_phase, momentum, (0., dy), false, now)
        };
        assert!(deliver(&mut stream, 0, Phase::Began, Phase::None, 18.));
        assert!(!deliver(&mut stream, 10, Phase::Ended, Phase::None, 0.));
        assert!(deliver(&mut stream, 20, Phase::None, Phase::Began, 15.));
        assert!(stream.coasting());
        stream.fence(&mut Scroll::default());
        assert!(!deliver(&mut stream, 350, Phase::None, Phase::Changed, 13.));
        assert!(!deliver(&mut stream, 370, Phase::None, Phase::Ended, 0.));
        assert!(deliver(&mut stream, 380, Phase::Began, Phase::None, 20.));
        assert!(!stream.coasting());
    }

    /// What AppKit sends, as `MacPlatform::scroll_phase` hands it on, and a wheel without phases.
    #[test]
    fn after_a_press_the_coasting_is_dead_and_the_finger_scrolls_on() {
        use TouchPhase::{Ended, Moved, Started};
        const FINGER: bool = false;
        const COAST: bool = true;
        // (ms, phase, momentum, pixels) up to the press, then the same and whether it scrolls.
        let cases = [
            (
                "coasting after a flick",
                &[
                    (0, Started, FINGER, 18.),
                    (16, Ended, FINGER, 0.),
                    (24, Started, COAST, 15.),
                ][..],
                &[
                    (400, Moved, COAST, 13., false),
                    (416, Ended, COAST, 0., false),
                ][..],
            ),
            (
                "fingers rest, then lift",
                &[(0, Started, FINGER, 0.), (16, Started, FINGER, 18.)],
                &[
                    (900, Moved, FINGER, 0., false),
                    (916, Ended, FINGER, 0., false),
                    (924, Started, COAST, 9., false),
                ],
            ),
            (
                "fingers rest, scroll on and flick",
                &[(0, Started, FINGER, 0.), (16, Started, FINGER, 18.)],
                &[
                    (900, Moved, FINGER, 6., true),
                    (916, Ended, FINGER, 0., false),
                    (924, Started, COAST, 9., true),
                ],
            ),
            (
                "Magic Mouse, no rest announced and no pause",
                &[(0, Started, FINGER, 18.)],
                &[
                    (16, Moved, FINGER, 6., true),
                    (32, Moved, FINGER, 6., true),
                    (48, Ended, FINGER, 0., false),
                ],
            ),
            (
                "a wheel that spins on, then a new turn",
                &[(0, Moved, FINGER, 40.)],
                &[
                    (50, Moved, FINGER, 40., false),
                    (300, Moved, FINGER, 40., true),
                ],
            ),
        ];
        for (at, (name, before, after)) in cases.into_iter().enumerate() {
            let start = Instant::now() + Duration::from_secs(10 * at as u64);
            let mut stream = Stream::default();
            let mut hear = |ms, phase, momentum, dy| {
                let now = start + Duration::from_millis(ms);
                stream.hear(phase, momentum, (0., dy), false, now)
            };
            for &(ms, phase, momentum, dy) in before {
                assert_eq!(hear(ms, phase, momentum, dy), dy != 0., "{name}, {ms} ms");
            }
            SCROLL_ENDED.set(true);
            for &(ms, phase, momentum, dy, scrolls) in after {
                assert_eq!(hear(ms, phase, momentum, dy), scrolls, "{name}, {ms} ms");
            }
        }
    }

    const BOUNDS: [f32; 2] = [1200., 800.];

    fn paged(
        viewer: &mut super::super::Viewer,
        pages: usize,
        zoom: super::super::Zoom,
        cx: &mut gpui::Context<super::super::Viewer>,
    ) {
        let doc = viewer.document.as_mut().unwrap();
        doc.pages = vec![super::super::tab::tests::PAGE; pages];
        doc.pages_generation = doc.pages_generation.wrapping_add(1);
        viewer.continuous = false;
        viewer.zoom = zoom;
        let size = gpui::size(px(BOUNDS[0]), px(BOUNDS[1]));
        viewer.prepare(gpui::Bounds::new(Default::default(), size), 1.0, false, cx);
        viewer.jump(1);
    }

    /// One packet as the viewport hears it; `dy` is positive toward the end.
    fn drive(
        viewer: &mut super::super::Viewer,
        phase: TouchPhase,
        momentum: bool,
        at: Instant,
        dy: f64,
    ) {
        if viewer.wheel.hear(phase, momentum, (0., dy), false, at) {
            viewer.scroll_delta(0., dy, Some((at, None)));
        }
    }

    /// Fingers down for four packets, then AppKit-like decaying momentum.
    /// Returns the time of the last turn made and of the first slow packet.
    fn swipe(viewer: &mut super::super::Viewer, start: Instant, mut dy: f64) -> (Option<u64>, u64) {
        use TouchPhase::{Moved, Started};
        let (mut turned, mut slow, mut ms) = (None, 0, 0);
        for step in 0..4 {
            let phase = if step == 0 { Started } else { Moved };
            drive(viewer, phase, false, start + Duration::from_millis(ms), dy);
            ms += 16;
        }
        while dy >= 1. {
            let page = viewer.page;
            drive(viewer, Moved, true, start + Duration::from_millis(ms), dy);
            if viewer.page != page {
                turned = Some(ms);
            }
            if slow == 0 && dy / 16. < FAST_MOMENTUM {
                slow = ms;
            }
            dy *= 0.96;
            ms += 16;
        }
        (turned, slow)
    }

    #[gpui::test]
    fn a_strong_swipe_turns_as_many_pages_as_it_would_scroll(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            paged(viewer, 120, super::super::Zoom::FitHeight, cx);
            let height = viewer.row_height();
            let start = Instant::now();
            let (turned, slow) = swipe(viewer, start, 160.);
            // Travel after the first turn: three contact packets and the fast momentum.
            let mut travel = 3. * 160.;
            let mut dy = 160.;
            while dy / 16. >= FAST_MOMENTUM {
                travel += dy;
                dy *= 0.96;
            }
            let expected = 1 + (travel / height) as usize;
            assert!(expected >= 4, "{expected}");
            let got = viewer.page - 1;
            assert!(got.abs_diff(expected) <= 1, "{got} for {expected}");
            assert!(turned.unwrap() <= slow + 64, "{turned:?} after {slow}");

            // A calm swipe is one page, whatever its momentum adds up to.
            viewer.jump(1);
            swipe(viewer, start + Duration::from_secs(10), 22.);
            assert_eq!(viewer.page, 2);
        });
    }

    #[gpui::test]
    fn a_new_contact_or_reversal_starts_over(cx: &mut gpui::TestAppContext) {
        use TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            paged(viewer, 120, super::super::Zoom::FitHeight, cx);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            drive(viewer, Started, false, at(0), 100.);
            for ms in 1..20 {
                drive(viewer, Moved, true, at(ms * 16), 100.);
            }
            let flung = viewer.page;
            assert!(flung > 2);
            // Fingers land: one turn at once, then travel is counted anew.
            drive(viewer, Started, false, at(330), 20.);
            assert_eq!(viewer.page, flung + 1);
            drive(viewer, Moved, false, at(346), 100.);
            assert_eq!(viewer.page, flung + 1);
            drive(viewer, Moved, false, at(362), -20.);
            assert_eq!(viewer.page, flung);
        });
    }

    #[gpui::test]
    fn a_tall_page_is_read_through_and_only_a_fast_fling_leaves_it(cx: &mut gpui::TestAppContext) {
        use TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            paged(viewer, 120, super::super::Zoom::Manual(2.), cx);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            drive(viewer, Started, false, at(0), 10.);
            for ms in 1..200 {
                drive(viewer, Moved, true, at(ms * 16), 20.);
            }
            let max = viewer.row_height() - 800.;
            assert_eq!(viewer.page, 1, "slow momentum stops at the edge");
            assert!(viewer.scroll.top > max, "{}", viewer.scroll.top);
            viewer.jump(1);
            drive(viewer, Started, false, at(5000), 10.);
            for ms in 1..60 {
                drive(viewer, Moved, true, at(5000 + ms * 16), 120.);
            }
            assert!(viewer.page > 2, "page {}", viewer.page);
        });
    }

    #[gpui::test]
    fn every_quick_notch_is_one_row(cx: &mut gpui::TestAppContext) {
        use TouchPhase::Moved;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            paged(viewer, 120, super::super::Zoom::FitHeight, cx);
            let start = Instant::now();
            let notch = |viewer: &mut super::super::Viewer, ms, dy| {
                let at = start + Duration::from_millis(ms);
                assert!(viewer.wheel.hear(Moved, false, (0., dy), false, at));
                viewer.scroll_delta(0., dy, Some((at, Some(1.))));
            };
            notch(viewer, 0, 120.);
            assert_eq!(viewer.page, 2);
            for step in 1..10 {
                notch(viewer, step * 30, 120.);
            }
            assert_eq!(viewer.page, 11);
            notch(viewer, 1000, -120.);
            assert_eq!(viewer.page, 10);

            viewer.view_mode = crate::layout::ViewMode::Facing;
            viewer.jump(1);
            notch(viewer, 2000, 120.);
            notch(viewer, 2030, 120.);
            assert_eq!(viewer.page, 5);
        });
    }

    #[test]
    fn a_notch_is_the_platforms_lines_and_a_mac_event() {
        assert_eq!(of_lines(-0.75, Some(3.)), 0.25);
        assert_eq!(of_lines(1., Some(1.)), 1.);
        assert_eq!(of_lines(12., Some(6.)), 2.);
        assert_eq!(of_lines(-0.1, None), 1.);
    }

    #[gpui::test]
    fn parts_of_a_notch_add_up_to_one_row(cx: &mut gpui::TestAppContext) {
        use TouchPhase::Moved;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            paged(viewer, 120, super::super::Zoom::FitHeight, cx);
            let start = Instant::now();
            let mut ms = 0;
            // Slower than the quiet gap too: the parts still belong together.
            let mut turn = |viewer: &mut super::super::Viewer, notches: f64, gap| {
                ms += gap;
                let at = start + Duration::from_millis(ms);
                let dy = notches * 120.;
                assert!(viewer.wheel.hear(Moved, false, (0., dy), false, at));
                viewer.scroll_delta(0., dy, Some((at, Some(notches.abs()))));
                viewer.page
            };
            for gap in [8, 500] {
                let first = turn(viewer, 0.25, 1000);
                for _ in 0..3 {
                    assert_eq!(turn(viewer, 0.25, gap), first);
                }
                assert_eq!(turn(viewer, 0.25, gap), first + 1);
                for _ in 0..3 {
                    turn(viewer, 0.25, gap);
                }
            }
            viewer.jump(1);
            turn(viewer, 1. / 3., 500);
            for _ in 0..29 {
                turn(viewer, 1. / 3., 8);
            }
            assert_eq!(viewer.page, 11);
            // Turning back inside a notch turns at once, and leaves nothing owed.
            turn(viewer, 0.5, 8);
            assert_eq!(viewer.page, 12);
            assert_eq!(turn(viewer, -0.25, 8), 11);
            assert_eq!(turn(viewer, -0.75, 8), 11);
            assert_eq!(turn(viewer, -0.25, 8), 10);
            // A fast wheel may put several notches into one event.
            assert_eq!(turn(viewer, 3., 8), 13);
        });
    }

    /// One test for the whole frame log, because a process has one.
    #[gpui::test]
    fn a_frame_log_holds_the_travel_and_the_position_and_no_name(cx: &mut gpui::TestAppContext) {
        use evb_pointer::frames;
        let (dir, view, cx) = super::super::tab::tests::editable_tab("frame-log", cx);
        let mut scroll = |dy: f32| {
            frames::wheel(frames::now(), || {
                cx.simulate_event(ScrollEvent {
                    position: gpui::point(px(400.), px(400.)),
                    ..packet(dy, TouchPhase::Moved)
                });
            });
            frames::frame(
                || None,
                || {
                    cx.update(|window, cx| {
                        view.update(cx, |_, cx| cx.notify());
                        window.draw(cx).clear(cx);
                    });
                },
            );
            cx.read(|cx| view.read(cx).scroll.top)
        };
        let before = scroll(-10.);
        assert!(frames::take().kept.is_empty(), "nothing before the start");

        let log = dir.join("log");
        crate::application::frame_log::start(&log).unwrap();
        let top = scroll(-30.);
        assert!(top > before);
        #[cfg(target_os = "macos")]
        draw_on_a_watched_layer();

        let expected = if cfg!(target_os = "macos") { 4 } else { 3 };
        let deadline = Instant::now() + Duration::from_secs(20);
        let text = loop {
            let text = std::fs::read_to_string(dir.join("log.frames")).unwrap();
            if text.lines().count() >= expected {
                break text;
            }
            assert!(Instant::now() < deadline, "{text}");
            std::thread::sleep(Duration::from_millis(20));
        };
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let of = |event: &str| -> Vec<_> {
            lines.iter().filter(|line| line["event"] == event).collect()
        };
        let (wheels, drawn, loads) = (of("wheel"), of("frame"), of("load"));
        assert_eq!(wheels.len(), 1, "{text}");
        assert_eq!(wheels[0]["applied"][1].as_f64(), Some(top - before));
        assert_eq!(drawn[0]["scroll"][1].as_f64(), Some(top));
        assert!(
            drawn[0]["missing"].as_u64() > Some(0),
            "the page has no picture yet: {text}"
        );
        assert_eq!(drawn[0]["ready_rows"].as_u64(), Some(0));
        assert_eq!(drawn[0]["painted_rows"].as_u64(), Some(0));
        assert!(drawn[0]["layout_plan"].as_f64().is_some());
        assert_eq!(drawn[0]["uploads"], 0);
        assert_eq!(wheels[0]["stepped"], false, "packets of pixels");
        assert_eq!(drawn[0]["low_power"], false);
        assert_eq!(drawn[0]["hot"], false);
        assert!(drawn[0]["active"].is_boolean() && drawn[0]["scale"].is_number());
        let part = |name: &str| drawn[0][name].as_f64().expect(name);
        assert!(part("placing") <= part("painting") - part("started"));
        assert!(part("painting") <= part("ended"));
        assert_eq!(loads[0]["dropped"], 0);
        #[cfg(target_os = "macos")]
        assert!(drawn[1]["waited"].is_number(), "{text}");
        assert!(!text.contains("frame-log"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The real layer class with a real device, without a window.
    #[cfg(target_os = "macos")]
    fn draw_on_a_watched_layer() {
        use evb_pointer::frames;
        use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};

        let devices = objc2_metal::MTLCopyAllDevices();
        let device = devices.iter().next().expect("a Mac has a Metal device");
        // SAFETY: Plain `CAMetalLayer` calls with their documented types on a live object.
        unsafe {
            let layer: Retained<AnyObject> = msg_send![class!(CAMetalLayer), new];
            let _: () = msg_send![&*layer, setDevice: &*device];
            let size = objc2_foundation::NSSize::new(64., 64.);
            let _: () = msg_send![&*layer, setDrawableSize: size];
            gpui_platform_macos::frame_log::watch(Retained::as_ptr(&layer).cast_mut());
            frames::frame(
                || None,
                || {
                    let drawable: Option<Retained<AnyObject>> = msg_send![&*layer, nextDrawable];
                    let drawable = drawable.expect("a watched layer still gives its drawables");
                    let _: () = msg_send![&*drawable, present];
                },
            );
        }
    }
}
