//! What a wheel notch or a pinch does to the page, after Electron's
//! `documentWheelInteraction.ts`.
use gpui::{Modifiers, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, px};
use std::time::{Duration, Instant};

/// Stable's quiet gap is only a fallback for devices without a phase signal.
const QUIET: Duration = Duration::from_millis(200);
const ZOOM_TAIL: Duration = Duration::from_millis(1400);

/// Chromium sends 120 logical pixels per notch on X11 and Wayland, and
/// 100 on Windows at the default three lines. Keep the OS line count and
/// pass GPUI's precise pixel deltas through unchanged.
pub(super) fn pixel_delta(delta: ScrollDelta) -> Point<Pixels> {
    let line = if cfg!(target_os = "linux") {
        120. / 3.
    } else if cfg!(windows) {
        100. / 3.
    } else {
        super::LINE
    };
    delta.pixel_delta(px(line))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Motion {
    pub moving: bool,
    pub coasting: bool,
}

impl super::Viewer {
    pub(super) fn motion(&self) -> Motion {
        self.wheel.motion(Instant::now())
    }
}

/// One stream for the viewport. Command ownership lasts for the rest of the
/// gesture, even if AppKit delivers momentum long after the last contact.
#[derive(Default)]
pub(super) struct Stream {
    last: Option<Instant>,
    delta: (f64, f64),
    contact: Option<TouchPhase>,
    coasting: bool,
    fenced: bool,
    zoom: Option<Instant>,
    flip: Option<Flip>,
}

impl Stream {
    pub(super) fn fence(&mut self) {
        self.fenced = true;
    }

    fn motion(&self, now: Instant) -> Motion {
        let moving = !self.fenced && self.last.is_some_and(|t| now.duration_since(t) < QUIET);
        Motion {
            moving,
            coasting: moving && self.coasting,
        }
    }

    pub(super) fn zoom(&mut self, now: Instant) {
        self.last = Some(now);
        self.zoom = Some(now);
        self.flip = None;
        self.fenced = false;
    }

    /// A zero-delta boundary can close the contact but never cancels a
    /// reveal or counts as a new drive after momentum.
    pub(super) fn accept(
        &mut self,
        event: &ScrollEvent,
        delta: (f64, f64),
        zoom: bool,
        now: Instant,
    ) -> bool {
        // On macOS the vendored backend uses Touch exclusively for the
        // post-contact part of an AppKit scroll. Other platforms can emit
        // actual GPUI touch pans, with no separate inertia flag.
        let momentum = cfg!(target_os = "macos") && event.source == ScrollSource::Touch;
        self.observe(event.touch_phase, momentum, delta, zoom, now)
    }

    fn observe(
        &mut self,
        phase: TouchPhase,
        momentum: bool,
        delta: (f64, f64),
        zoom: bool,
        now: Instant,
    ) -> bool {
        if momentum || matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.contact = None;
        } else if phase == TouchPhase::Started {
            self.contact = Some(phase);
        }
        if delta == (0., 0.) || phase == TouchPhase::Cancelled {
            if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                self.last = None;
            }
            return false;
        }
        let started = self.contact == Some(TouchPhase::Started);
        if started {
            self.contact = Some(TouchPhase::Moved);
        }
        let reversed = delta.0 * self.delta.0 + delta.1 * self.delta.1 < 0.;
        let quiet = self.last.is_none_or(|t| now.duration_since(t) >= QUIET);
        let fresh = !momentum
            && (started || self.coasting || reversed || (self.contact.is_none() && quiet));
        if fresh {
            self.fenced = false;
            self.flip = None;
        }
        self.last = Some(now);
        self.delta = delta;
        self.coasting = momentum;
        if self.fenced {
            return false;
        }
        if zoom {
            self.zoom(now);
        } else if started {
            self.zoom = None;
        } else if self
            .zoom
            .is_some_and(|t| now.duration_since(t) <= ZOOM_TAIL)
        {
            return false;
        }
        true
    }

    pub(super) fn turn(&mut self, now: Instant, dy: f64, discrete: bool) -> bool {
        if self.coasting {
            return false;
        }
        if let Some(flip) = &mut self.flip {
            flip.driven(now, dy.abs(), discrete)
        } else {
            self.flip = Some(Flip::first(now));
            true
        }
    }

    /// Whether the gesture under way has turned a page.
    pub(super) fn turned(&self) -> bool {
        self.flip.is_some()
    }

    pub(super) fn interior(&mut self) {
        self.flip = None;
    }
}

/// Stable's createWheelFlipGate. Hold the first turn, then admit repeated
/// steps while the smoothed velocity stays close to its recent peak.
struct Flip {
    first: Instant,
    last: Instant,
    sample: Instant,
    speed: f64,
    peak: f64,
    travel: f64,
}

impl Flip {
    fn first(now: Instant) -> Self {
        Self {
            first: now,
            last: now,
            sample: now,
            speed: 0.,
            peak: 0.,
            travel: 0.,
        }
    }

    fn driven(&mut self, now: Instant, dy: f64, discrete: bool) -> bool {
        const STEP: f64 = 100.;
        let elapsed = (now.duration_since(self.sample).as_secs_f64() * 1000.).max(4.);
        self.sample = now;
        let holding = now.duration_since(self.first) < Duration::from_millis(250);
        let rate = dy / elapsed;
        let kept = (-elapsed / 50.).exp();
        self.speed = if self.speed == 0. {
            rate
        } else {
            rate + (self.speed - rate) * kept
        };
        let driven = self.speed >= self.peak * 0.9;
        if !holding {
            self.peak = self.speed + (self.peak - self.speed) * (-elapsed / 150.).exp();
        }
        self.peak = self.peak.max(self.speed);
        if driven {
            self.travel += if discrete { STEP } else { dy };
        } else {
            self.travel *= kept;
        }
        if holding
            || !driven
            || self.travel < STEP
            || now.duration_since(self.last) < Duration::from_millis(40)
        {
            return false;
        }
        self.last = now;
        self.travel = 0.;
        true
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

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
            viewer.on_wheel(&event, cx);
            assert_eq!(viewer.scroll.top - top, distance);
            // Windows includes the user's lines-per-notch setting in the delta.
            event.delta = ScrollDelta::Lines(gpui::point(0., -6.));
            viewer.on_wheel(&event, cx);
            assert_eq!(viewer.scroll.top - top, distance * 3.);

            // C10 sends three Ctrl+wheel packets of three notches each.
            viewer.zoom_to(super::super::Zoom::Manual(1.), viewer.centre());
            event.modifiers.control = true;
            event.delta = gpui::ScrollDelta::Lines(gpui::point(0., 9.));
            for _ in 0..3 {
                viewer.on_wheel(&event, cx);
            }
            let ratio = viewer.scale(viewer.viewport);
            assert!((ratio - burst).abs() < 1e-6, "{ratio}");
        });
    }

    #[gpui::test]
    fn precise_wheel_motion_keeps_its_fractional_pixels(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let top = viewer.scroll.top;
            viewer.on_wheel(&packet(-12.75, TouchPhase::Started), cx);
            assert_eq!(viewer.scroll.top - top, 12.75);
        });
    }

    #[gpui::test]
    fn navigation_owns_the_landing_until_new_contact(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.on_wheel(&packet(-35., Started), cx);
            viewer.jump(2);
            let landing = viewer.scroll;
            viewer.on_wheel(&packet(-30., Moved), cx);
            assert_eq!(viewer.scroll, landing);
            viewer.on_wheel(&packet(-20., Started), cx);
            assert!(viewer.scroll.top > landing.top);
            viewer.follow_link(1, cx);
            let landing = viewer.scroll;
            viewer.on_wheel(&packet(-16., Moved), cx);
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
    fn opening_the_page_field_stops_a_wheel_tail_with_the_shortcut_modifier(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.on_wheel(&packet(-60., Started), cx);
            let before = (viewer.zoom, viewer.scroll);
            let target = viewer.document.as_ref().map(|doc| doc.id);
            viewer.dispatch(
                Action::Reader(Command::PageNavigation),
                Origin::Keyboard,
                target,
                window,
                cx,
            );
            // A packet received while Ctrl+G (Cmd+G on Mac) is still down
            // must not zoom the page behind the newly opened field.
            let mut tail = packet(-60., Moved);
            tail.modifiers.platform = cfg!(target_os = "macos");
            tail.modifiers.control = !tail.modifiers.platform;
            viewer.on_wheel(&tail, cx);
            assert_eq!((viewer.zoom, viewer.scroll), before);
        });
    }

    #[gpui::test]
    fn explicit_scale_keeps_the_view_until_a_fresh_wheel_contact(cx: &mut gpui::TestAppContext) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            let modified = |phase| {
                let mut event = packet(-25., phase);
                event.modifiers.platform = cfg!(target_os = "macos");
                event.modifiers.control = !event.modifiers.platform;
                event
            };
            for command in [
                Command::ActualSize,
                Command::FitWidth,
                Command::FitHeight,
                Command::Zoom,
            ] {
                viewer.on_wheel(&modified(Started), cx);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(command),
                    Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
                let chosen = viewer.zoom;
                viewer.on_wheel(&modified(Moved), cx);
                assert_eq!(viewer.zoom, chosen);
                viewer.on_wheel(&modified(Started), cx);
                assert_ne!(viewer.zoom, chosen);
            }
        });
    }

    #[gpui::test]
    fn a_flick_turns_one_fitted_page(cx: &mut gpui::TestAppContext) {
        use gpui::TouchPhase::{Moved, Started};
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.set_continuous(false);
            viewer.zoom_to(crate::viewport::Zoom::FitHeight, viewer.centre());
            viewer.jump(1);
            viewer.on_wheel(&packet(-50., Started), cx);
            for y in [-46., -32., -28., -15., -8.] {
                viewer.on_wheel(&packet(y, Moved), cx);
            }
            assert_eq!(viewer.page, 2);
            viewer.on_wheel(&packet(-40., Started), cx);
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
                viewer.on_wheel(&across(y, Started), cx);
                assert_eq!(viewer.page, 2, "y={y}");
            }
            viewer.on_wheel(&packet(-50., Started), cx);
            viewer.on_wheel(&across(-1., Moved), cx);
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
            viewer.on_wheel(&zoom, cx);
            let landing = viewer.scroll;
            viewer.on_wheel(&packet(-20., Moved), cx);
            assert_eq!(viewer.scroll, landing);
        });
    }
    #[test]
    fn page_turns_match_the_stable_wheel_traces() {
        // Recorded at 7c7a15f337 from createWheelFlipGate. Each sample
        // contains time in ms, vertical pixels, optional momentum and line mode.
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
                if stream.observe(TouchPhase::Moved, momentum, (0., dy), false, now)
                    && stream.turn(now, dy, sample.get(3) == Some(&1))
                {
                    turns.push(sample[0]);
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
            stream.observe(
                phase,
                false,
                (0., dy),
                false,
                start + Duration::from_millis(ms),
            )
        };
        assert!(scroll(&mut stream, Started, 30., 0));
        stream.fence();
        assert!(
            !scroll(&mut stream, Moved, 15., 400),
            "Direct Manipulation is still open"
        );
        assert!(!scroll(&mut stream, Ended, 0., 420));
        assert!(scroll(&mut stream, Started, 12., 425));
        assert!(!scroll(&mut stream, Ended, 0., 450));
        assert!(!stream.motion(start + Duration::from_millis(451)).moving);
        assert!(scroll(&mut stream, Moved, 15., 480));
        stream.fence();
        assert!(!scroll(&mut stream, Moved, 8., 500));
        assert!(scroll(&mut stream, Moved, -3., 510));
        stream.fence();
        assert!(scroll(&mut stream, Moved, -3., 720));
        assert!(!stream.motion(start + Duration::from_millis(921)).moving);
    }

    #[test]
    fn pinch_momentum_cannot_scroll_but_fresh_contact_can() {
        let now = Instant::now();
        let mut stream = Stream::default();
        stream.zoom(now);
        assert!(stream.motion(now).moving);
        assert!(!stream.observe(
            TouchPhase::Moved,
            true,
            (0., 4.),
            false,
            now + Duration::from_millis(900)
        ));
        assert!(stream.observe(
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
            let event = gpui::ScrollEvent {
                source,
                ..packet(dy, touch_phase)
            };
            let now = start + Duration::from_millis(ms);
            stream.accept(&event, (0., dy.into()), false, now)
        };
        assert!(deliver(&mut stream, 0, Phase::Began, Phase::None, 18.));
        assert!(!deliver(&mut stream, 10, Phase::Ended, Phase::None, 0.));
        assert!(deliver(&mut stream, 20, Phase::None, Phase::Began, 15.));
        assert!(stream.motion(start + Duration::from_millis(21)).coasting);
        stream.fence();
        assert!(!deliver(&mut stream, 350, Phase::None, Phase::Changed, 13.));
        assert!(!deliver(&mut stream, 370, Phase::None, Phase::Ended, 0.));
        assert!(deliver(&mut stream, 380, Phase::Began, Phase::None, 20.));
        assert!(!stream.motion(start + Duration::from_millis(381)).coasting);
    }

    #[test]
    fn a_zero_delta_beginning_releases_a_fence_on_the_first_move() {
        let now = Instant::now();
        let mut stream = Stream::default();
        assert!(stream.observe(TouchPhase::Started, false, (0., 3.), false, now));
        stream.fence();
        assert!(!stream.observe(TouchPhase::Started, false, (0., 0.), false, now));
        assert!(stream.observe(TouchPhase::Moved, false, (0., 3.), false, now));
    }
}
