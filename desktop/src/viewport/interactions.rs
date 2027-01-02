//! Summarize motion and changes to the painted page, without collecting raw
//! pointer positions, key values or any of the diagnostic trace's payloads.
use super::{Drag, Frame, Viewer};
use crate::{
    app_log::{self, Event, View},
    shell::commands::{Action, Origin},
};
use gpui::{Context, Window};
use std::time::{Duration, Instant};

const MOTION_GAP_SECS: f64 = 0.12;
const FALLBACK_PERIOD_SECS: f64 = 1.0 / 60.0;

pub(super) struct Observations {
    last_frame: Option<Paint>,
    last_motion: Option<(&'static str, Instant)>,
    motion: u32,
    last_sharp: f32,
    idle_paints: u32,
    active_motion: Option<ActiveMotion>,
    rest_memory_pending: bool,
}

impl Default for Observations {
    fn default() -> Self {
        Self {
            last_frame: None,
            last_motion: None,
            motion: 0,
            last_sharp: 1.0,
            idle_paints: 0,
            active_motion: None,
            rest_memory_pending: false,
        }
    }
}

impl Observations {
    fn flush_active(&mut self, flush_now: f64) {
        if let Some(old) = self.active_motion.take() {
            if old.samples.is_empty() {
                self.idle_paints = self.idle_paints.saturating_add(old.idle_paints);
            } else {
                old.emit(flush_now);
            }
        }
    }

    fn record_sample(
        &mut self,
        sample: MotionSample,
        zoom_pct: u32,
        continuous: bool,
        finished: bool,
    ) -> Option<ActiveMotion> {
        let motion = self.active_motion.as_mut().filter(|m| !m.finished)?;
        motion.zoom_pct = zoom_pct;
        motion.continuous = continuous;
        motion.samples.push(sample);
        if finished {
            motion.finished = true;
            return None;
        }
        if motion.samples.len() >= evb_pointer::frames::SHOWN_CAP {
            let next = ActiveMotion {
                view: motion.view,
                doc: motion.doc,
                cause: motion.cause,
                started_at: sample.handoff,
                last_input_at: motion.last_input_at,
                initial_sharp: sample.sharp,
                zoom_pct,
                continuous,
                finished: false,
                idle_paints: 0,
                samples: Vec::new(),
            };
            return self.active_motion.replace(next);
        }
        None
    }
}

impl Drop for Observations {
    fn drop(&mut self) {
        if self.active_motion.is_some() {
            self.flush_active(evb_pointer::frames::now());
        }
    }
}

#[derive(Clone, Copy)]
struct MotionSample {
    frame_id: Option<u64>,
    handoff: f64,
    work: f64,
    sharp: f32,
    period: f64,
    input_at: f64,
    busy_after: bool,
}

struct ActiveMotion {
    view: u64,
    doc: Option<u64>,
    cause: &'static str,
    started_at: f64,
    last_input_at: f64,
    initial_sharp: f32,
    zoom_pct: u32,
    continuous: bool,
    finished: bool,
    idle_paints: u32,
    samples: Vec<MotionSample>,
}

impl ActiveMotion {
    fn emit(self, flush_now: f64) {
        if let Some(event) = summarize_motion(&self, flush_now, evb_pointer::frames::fill_shown) {
            app_log::interaction(|| event);
        }
    }
}

fn round_tenths(value: f64) -> f32 {
    ((value * 10.0).round() / 10.0) as f32
}

fn summarize_motion(
    motion: &ActiveMotion,
    flush_now: f64,
    fill_shown: impl FnOnce(&mut [(u64, Option<Option<f64>>)]),
) -> Option<Event> {
    if motion.samples.is_empty() {
        return None;
    }
    let mut lookups: Vec<(u64, Option<Option<f64>>)> = motion
        .samples
        .iter()
        .filter_map(|s| s.frame_id.map(|id| (id, None)))
        .collect();
    if !lookups.is_empty() {
        fill_shown(&mut lookups);
    }
    let mut used_presented = false;
    let mut dropped = 0u32;
    let mut lookup_idx = 0usize;
    let mut resolved: Vec<(f64, f64, f32, f64, f64, bool)> =
        Vec::with_capacity(motion.samples.len());
    for sample in &motion.samples {
        let mut ts = sample.handoff;
        if sample.frame_id.is_some() {
            let found = lookups[lookup_idx].1;
            lookup_idx += 1;
            match found {
                Some(Some(presented)) => {
                    ts = presented;
                    used_presented = true;
                }
                Some(None) => {
                    dropped += 1;
                    used_presented = true;
                    continue;
                }
                None => {}
            }
        }
        if let Some(&(prev_t, ..)) = resolved.last() {
            ts = ts.max(prev_t);
        }
        resolved.push((
            ts,
            sample.work,
            sample.sharp,
            sample.period,
            sample.input_at,
            sample.busy_after,
        ));
    }
    let end_at = if motion.finished {
        motion.samples.last().map_or(flush_now, |s| s.handoff)
    } else {
        flush_now
    };
    if resolved.is_empty() {
        if dropped == 0 {
            return None;
        }
        let total_s = (end_at - motion.started_at).max(0.0);
        let unsharp_s = if motion.initial_sharp < 1.0 {
            total_s
        } else {
            0.0
        };
        let worst_work = motion.samples.iter().map(|s| s.work).fold(0.0f64, f64::max);
        return Some(Event::Motion {
            view: motion.view,
            doc: motion.doc,
            cause: motion.cause,
            sharp_pct: round_tenths(f64::from(motion.initial_sharp.clamp(0.0, 1.0)) * 100.0),
            longest_unsharp_ms: (unsharp_s * 1000.0).round() as u32,
            duration_ms: (total_s * 1000.0).round() as u32,
            frames: 0,
            late: 0,
            dropped,
            worst_frame_ms: 0.0,
            worst_work_ms: round_tenths(worst_work * 1000.0),
            clock: "presented",
            period_ms: round_tenths(motion.samples[0].period * 1000.0),
            zoom_pct: motion.zoom_pct,
            continuous: motion.continuous,
            idle_paints: motion.idle_paints,
        });
    }
    // Time-weighted sharpness: each state holds until the next frame; the span from input to the
    // first frame holds the state that was already on screen before input.
    let mut prev_t = motion.started_at.min(resolved[0].0);
    let mut prev_sharp = motion.initial_sharp;
    let mut total_s = 0.0f64;
    let mut sharp_s = 0.0f64;
    let mut unsharp_run = 0.0f64;
    let mut longest_unsharp_s = 0.0f64;
    for &(t, _, sharp, ..) in &resolved {
        let dt = (t - prev_t).max(0.0);
        total_s += dt;
        sharp_s += dt * f64::from(prev_sharp);
        if prev_sharp < 1.0 {
            unsharp_run += dt;
            longest_unsharp_s = longest_unsharp_s.max(unsharp_run);
        } else {
            unsharp_run = 0.0;
        }
        prev_t = t;
        prev_sharp = sharp;
    }
    if prev_sharp < 1.0 {
        let dt = (end_at - prev_t).max(0.0);
        total_s += dt;
        sharp_s += dt * f64::from(prev_sharp);
        unsharp_run += dt;
        longest_unsharp_s = longest_unsharp_s.max(unsharp_run);
    }
    // 100.0 means every visible page cell of the present zoom and revision was painted sharp for the entire motion.
    let sharp_pct = if total_s > 0.0 {
        round_tenths((sharp_s / total_s).clamp(0.0, 1.0) * 100.0)
    } else {
        round_tenths(f64::from(prev_sharp.clamp(0.0, 1.0)) * 100.0)
    };
    let mut late = 0u32;
    let mut worst_gap = 0.0f64;
    let mut worst_work = 0.0f64;
    if resolved.len() == 1 {
        let (t0, work0, ..) = resolved[0];
        worst_gap = (t0 - motion.started_at).max(work0).max(0.0);
        worst_work = work0.max(0.0);
    } else {
        for pair in resolved.windows(2) {
            let (prev_t, _, _, _, _, prev_busy) = pair[0];
            let (cur_t, cur_work, _, cur_period, cur_input, _) = pair[1];
            // A settled viewer waiting for the next stepped input is idle, not a late frame.
            let idle_pause = !prev_busy && cur_input > prev_t + 1.5 * cur_period;
            let gap = if idle_pause {
                (cur_t - cur_input).max(cur_work).max(0.0)
            } else {
                (cur_t - prev_t).max(0.0)
            };
            if !idle_pause && gap > 1.5 * cur_period {
                late += 1;
            }
            if gap >= worst_gap {
                worst_gap = gap;
                worst_work = cur_work.max(0.0);
            }
        }
    }
    let period_s = resolved[resolved.len() / 2].3;
    Some(Event::Motion {
        view: motion.view,
        doc: motion.doc,
        cause: motion.cause,
        sharp_pct,
        longest_unsharp_ms: (longest_unsharp_s * 1000.0).round() as u32,
        duration_ms: (total_s * 1000.0).round() as u32,
        frames: resolved.len() as u32,
        late,
        dropped,
        worst_frame_ms: round_tenths(worst_gap * 1000.0),
        worst_work_ms: round_tenths(worst_work * 1000.0),
        clock: if used_presented {
            "presented"
        } else {
            "handoff"
        },
        period_ms: round_tenths(period_s * 1000.0),
        zoom_pct: motion.zoom_pct,
        continuous: motion.continuous,
        idle_paints: motion.idle_paints,
    })
}

#[derive(PartialEq)]
struct Paint {
    page: usize,
    generation: u64,
    picture: &'static str,
    opening: bool,
}

impl Viewer {
    fn interaction_view(&self) -> View {
        View {
            view: self.tab.viewer_id.map_or(0, |id| id.as_u64()),
            doc: self.shared().map(|doc| doc.entity_id().as_u64()),
            engine: self.document.as_ref().map(|doc| doc.session.process_id()),
            page: self.page,
            generation: self.generation,
        }
    }

    pub(super) fn observe_attachment(&self) {
        if app_log::interactions_enabled() {
            let djvu = self
                .document
                .as_ref()
                .is_some_and(|doc| matches!(doc.source, super::Source::Djvu(_)));
            self.view_event(if djvu {
                "attached-djvu"
            } else {
                "attached-pdf"
            });
        }
    }

    pub(super) fn command_event(&mut self, action: Action, source: Origin, decision: &'static str) {
        if !app_log::interactions_enabled() {
            return;
        }
        if decision == "dispatched" {
            use crate::shell::catalog::Command::{NavigateBack, NavigateForward};
            if matches!(
                action,
                Action::Reader(NavigateBack) | Action::Reader(NavigateForward)
            ) {
                self.note_motion("jump");
            }
        }
        app_log::interaction(|| Event::Command {
            view: self.interaction_view(),
            action: action.descriptor().0,
            source,
            decision,
        });
    }

    #[inline]
    pub(super) fn note_motion(&mut self, cause: &'static str) {
        if app_log::interactions_enabled() {
            self.note_motion_enabled(cause);
        }
    }

    fn note_motion_enabled(&mut self, cause: &'static str) {
        if self.document.is_none() {
            return;
        }
        let now = evb_pointer::frames::now();
        let dragging = matches!(self.drag, Some(Drag::Pan(..) | Drag::Thumb(..)));
        let gliding = self.wheel.glide.asks() || self.wheel.coasting();
        if let Some(active) = self.observations.active_motion.as_mut() {
            let same_gesture = !active.finished
                && active.cause == cause
                && (dragging || gliding || now - active.last_input_at < MOTION_GAP_SECS);
            if same_gesture {
                active.last_input_at = now;
                return;
            }
            self.observations.flush_active(now);
        }
        let view = self.interaction_view();
        self.observations.active_motion = Some(ActiveMotion {
            view: view.view,
            doc: view.doc,
            cause,
            started_at: now,
            last_input_at: now,
            initial_sharp: self.observations.last_sharp,
            zoom_pct: (self.scale(self.viewport) * 100.).round() as u32,
            continuous: self.continuous,
            finished: false,
            idle_paints: std::mem::take(&mut self.observations.idle_paints),
            samples: Vec::new(),
        });
        self.observations.rest_memory_pending = true;
    }

    pub(super) fn observe_rest(&mut self, cx: &mut Context<Self>) {
        if !app_log::interactions_enabled() {
            return;
        }
        self.observations.flush_active(evb_pointer::frames::now());
        if !std::mem::take(&mut self.observations.rest_memory_pending) {
            return;
        }
        let self_id = cx.entity_id();
        let mut reader_pids = Vec::new();
        let mut add = |pid: u32| {
            if pid != 0 && pid != u32::MAX && !reader_pids.contains(&pid) {
                reader_pids.push(pid);
            }
        };
        if let Some(doc) = &self.document {
            add(doc.session.process_id());
        }
        if cx.has_global::<crate::workspace::session::Session>() {
            for ws in crate::workspace::session::workspaces(cx) {
                if let Ok(ws) = ws.read(cx) {
                    for (_, _, _, viewer) in ws.agent_tabs().1 {
                        if viewer.entity_id() != self_id
                            && let Some(doc) = &viewer.read(cx).document
                        {
                            add(doc.session.process_id());
                        }
                    }
                }
            }
        }
        let tier = self.ledger.pool().tier().map(crate::ledger::Tier::name);
        app_log::rest_memory(reader_pids, tier);
    }

    pub(super) fn view_event(&self, kind: &'static str) {
        app_log::interaction(|| Event::Input {
            view: self.interaction_view(),
            kind,
            count: 1,
        });
    }

    pub(super) fn observe_input(&mut self, kind: &'static str, detail: &serde_json::Value) {
        if !app_log::interactions_enabled() {
            return;
        }
        let motion_cause = match kind {
            "pinch" | "zoom-area" => Some("zoom"),
            "key" => match detail["key"].as_str() {
                Some("up" | "down" | "left" | "right" | "space") => Some("keys"),
                Some("pageup" | "pagedown") => Some("turn"),
                Some("home" | "end") => Some("jump"),
                _ => None,
            },
            "link" | "sidebar" | "search" | "annotation-row" => Some("jump"),
            _ => None,
        };
        if let Some(cause) = motion_cause {
            self.note_motion(cause);
        }
        let kind = match kind {
            "command" => return, // Recorded at dispatch, including refused commands.
            "key" => match detail["key"].as_str() {
                Some("pageup") => "page-up",
                Some("pagedown") => "page-down",
                Some("home") => "home",
                Some("end") => "end",
                Some("up" | "down" | "left" | "right") => "arrow",
                _ => return,
            },
            "wheel" if detail["zoom"] == true => "wheel-zoom",
            other => other,
        };
        if matches!(kind, "wheel" | "wheel-zoom" | "pinch") {
            if let Some((last, at)) = self.observations.last_motion
                && last == kind
                && at.elapsed() < Duration::from_millis(100)
            {
                self.observations.motion = self.observations.motion.saturating_add(1);
                return;
            }
            self.flush_motion();
            self.observations.last_motion = Some((kind, Instant::now()));
        } else {
            self.flush_motion();
        }
        self.observations.last_frame = None;
        self.view_event(kind);
    }

    fn flush_motion(&mut self) {
        let count = std::mem::take(&mut self.observations.motion);
        if let Some((kind, _)) = self.observations.last_motion.take()
            && count > 0
        {
            app_log::interaction(|| Event::Input {
                view: self.interaction_view(),
                kind,
                count,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_painted_page(
        &mut self,
        picture: &'static str,
        opening: bool,
        sharp_share: f32,
        paint_secs: f64,
        zoom: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !app_log::interactions_enabled() || self.document.is_none() {
            return;
        }
        let active = window.is_window_active();
        let zoom_pct = (zoom * 100.).round() as u32;
        self.observations.last_sharp = sharp_share;
        let dragging = matches!(self.drag, Some(Drag::Pan(..) | Drag::Thumb(..)));
        let is_moving =
            self.quiet.moving(Instant::now()) || self.wheel.glide.asks() || self.wheel.coasting();
        let continuous = self.continuous;
        let rested = self.rested;
        let has_gesture = self.gesture.is_some();
        let prepare_secs = self.last_prepare_ms / 1000.0;
        if let Some((cause, last_input_at)) = self
            .observations
            .active_motion
            .as_ref()
            .filter(|motion| !motion.finished)
            .map(|motion| (motion.cause, motion.last_input_at))
        {
            let handoff = evb_pointer::frames::now();
            let display_period = window
                .display(cx)
                .and_then(|d| d.refresh_interval())
                .map_or(FALLBACK_PERIOD_SECS, |d| d.as_secs_f64());
            let (frame_id, work, period) = match evb_pointer::frames::current() {
                Some((id, started, tick_period)) => {
                    evb_pointer::frames::want_shown();
                    (
                        Some(id),
                        (handoff - started).max(0.0),
                        tick_period.unwrap_or(display_period),
                    )
                }
                None => (None, (prepare_secs + paint_secs).max(0.0), display_period),
            };
            let continuous_input =
                matches!(cause, "wheel" | "trackpad" | "scrollbar" | "hand" | "keys");
            let still_moving = dragging
                || has_gesture
                || (continuous_input && (is_moving || handoff - last_input_at < MOTION_GAP_SECS));
            let busy_after = dragging || has_gesture || is_moving || sharp_share < 1.0 || !rested;
            let sample = MotionSample {
                frame_id,
                handoff,
                work,
                sharp: sharp_share,
                period,
                input_at: last_input_at,
                busy_after,
            };
            let finished = !still_moving && sharp_share >= 1.0 && rested;
            if let Some(done) = self
                .observations
                .record_sample(sample, zoom_pct, continuous, finished)
            {
                done.emit(handoff);
            }
        } else if self.rested && !opening {
            self.observations.idle_paints = self.observations.idle_paints.saturating_add(1);
        }
        if self.rested && self.observations.motion > 0 {
            self.flush_motion();
        }
        let noteworthy = opening || matches!(picture, "refused" | "damaged" | "paint-error");
        let was_noteworthy = self.observations.last_frame.is_some();
        if !noteworthy && !was_noteworthy {
            return;
        }
        let state = Paint {
            page: self.page,
            generation: self.generation,
            picture,
            opening,
        };
        if self.observations.last_frame.as_ref() == Some(&state) {
            return;
        }
        self.observations.last_frame = noteworthy.then_some(state);
        let viewport = [self.viewport.0 as u32, self.viewport.1 as u32];
        app_log::interaction(|| Event::Frame {
            view: self.interaction_view(),
            picture,
            opening,
            since_input_ms: self.last_input.elapsed().as_millis() as u64,
            prepare_us: (self.last_prepare_ms * 1000.) as u64,
            zoom_pct,
            continuous: self.continuous,
            viewport,
            rested: self.rested,
            quiet: self.quiet.on,
            low_power: cx.power_mode() == gpui::PowerMode::LowPower,
            active,
            // Other platforms report nominal. On Windows the query also mutates frame scheduling.
            #[cfg(target_os = "macos")]
            hot: matches!(
                cx.thermal_state(),
                gpui::ThermalState::Serious | gpui::ThermalState::Critical
            ),
        });
    }
}

impl Frame {
    pub(super) fn picture_kind(&self, strip: bool) -> &'static str {
        if strip {
            "strip"
        } else if self.held {
            "held"
        } else if !self.refused.is_empty() {
            "refused"
        } else if !self.damaged.is_empty() {
            "damaged"
        } else if self.images.is_empty() {
            "shell"
        } else if self.waiting || self.missing != 0 || !self.shell_labels.is_empty() {
            "partial"
        } else {
            "ready"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: Option<u64>, handoff: f64, work: f64, sharp: f32, period: f64) -> MotionSample {
        MotionSample {
            frame_id: id,
            handoff,
            work,
            sharp,
            period,
            input_at: handoff,
            busy_after: true,
        }
    }

    fn test_motion(
        cause: &'static str,
        started_at: f64,
        last_input_at: f64,
        initial_sharp: f32,
        samples: Vec<MotionSample>,
    ) -> ActiveMotion {
        ActiveMotion {
            view: 1,
            doc: Some(2),
            cause,
            started_at,
            last_input_at,
            initial_sharp,
            zoom_pct: 100,
            continuous: true,
            finished: true,
            idle_paints: 0,
            samples,
        }
    }

    #[test]
    fn sharp_pct_weights_by_time_and_counts_old_state_before_first_frame() {
        // Old state (1.0) holds for 20 ms until frame 1, which stays unsharp (0.5) for 200 ms.
        let motion = test_motion(
            "wheel",
            10.0,
            10.22,
            1.0,
            vec![
                sample(None, 10.02, 0.002, 0.5, 1.0 / 60.0),
                sample(None, 10.22, 0.003, 1.0, 1.0 / 60.0),
            ],
        );
        let Some(Event::Motion {
            sharp_pct,
            longest_unsharp_ms,
            duration_ms,
            late,
            worst_frame_ms,
            worst_work_ms,
            clock,
            ..
        }) = summarize_motion(&motion, 11.0, |_| {})
        else {
            panic!("expected motion event");
        };
        assert!((sharp_pct - 54.5).abs() < 0.2, "got {sharp_pct}");
        assert_eq!(
            (longest_unsharp_ms, duration_ms, late, clock),
            (200, 220, 1, "handoff")
        );
        assert!((worst_frame_ms - 200.0).abs() < 0.2 && (worst_work_ms - 3.0).abs() < 0.2);
    }

    #[test]
    fn presented_clock_separates_system_wait_from_work_and_counts_dropped_frames() {
        let p = 1.0 / 60.0;
        let motion = test_motion(
            "trackpad",
            1.000,
            1.050,
            1.0,
            vec![
                sample(Some(10), 1.010, 0.002, 1.0, p),
                sample(Some(11), 1.026, 0.002, 1.0, p), // dropped by Metal
                sample(Some(12), 1.042, 0.0025, 1.0, p), // presented 45 ms after frame 10
            ],
        );
        let Some(Event::Motion {
            sharp_pct,
            longest_unsharp_ms,
            frames,
            late,
            dropped,
            worst_frame_ms,
            worst_work_ms,
            clock,
            ..
        }) = summarize_motion(&motion, 2.0, |slots| {
            for (id, slot) in slots {
                *slot = match *id {
                    10 => Some(Some(1.020)),
                    11 => Some(None),
                    12 => Some(Some(1.065)),
                    _ => None,
                };
            }
        })
        else {
            panic!("expected motion event");
        };
        assert_eq!(
            (sharp_pct, longest_unsharp_ms, frames, dropped, late, clock),
            (100.0, 0, 2, 1, 1, "presented")
        );
        assert!((worst_frame_ms - 45.0).abs() < 0.2 && (worst_work_ms - 2.5).abs() < 0.2);
    }

    #[test]
    fn held_old_picture_counts_as_unsharp_until_sharp_frame() {
        let motion = test_motion(
            "zoom",
            5.000,
            5.000,
            1.0,
            vec![
                sample(None, 5.010, 0.001, 0.0, 1.0 / 60.0),
                sample(None, 5.130, 0.002, 1.0, 1.0 / 60.0),
            ],
        );
        let Some(Event::Motion {
            sharp_pct,
            longest_unsharp_ms,
            ..
        }) = summarize_motion(&motion, 6.0, |_| {})
        else {
            panic!("expected motion event");
        };
        assert_eq!(longest_unsharp_ms, 120);
        assert!((sharp_pct - 7.7).abs() < 0.2, "got {sharp_pct}");
    }

    #[gpui::test]
    fn motion_over_whole_pictures_writes_row_without_touching_tidy_task(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut results = Vec::new();
        for logged in [false, true] {
            let name = if logged {
                "motion-whole-log"
            } else {
                "motion-whole-raw"
            };
            let (dir, view, vcx) = super::super::tab::tests::editable_tab(name, cx);
            let mut run = || {
                vcx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        let area = viewer.page_hitbox.as_ref().unwrap().bounds;
                        let mut gen_id = 1000;
                        let mut frame = viewer.prepare(area, viewer.scale_factor, false, cx);
                        while frame.waiting {
                            super::super::tests::deliver_tiles(viewer, &mut gen_id);
                            frame = viewer.prepare(area, viewer.scale_factor, false, cx);
                        }
                        let keys = frame.images.into_iter().filter_map(|(_, _, k)| k).collect();
                        let _ = viewer.painted(keys, false, window, cx);
                    });
                });
                vcx.executor().advance_clock(Duration::from_millis(1200));
                vcx.run_until_parked();
                vcx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        assert!(
                            viewer.rested
                                && viewer.tidy_task.is_none()
                                && viewer.release_task.is_some()
                        );
                        let before = app_log::captured_count();
                        let pre_idle = viewer.observations.idle_paints;
                        viewer.note_motion("turn");
                        viewer.observe_painted_page("ready", false, 1.0, 0.001, 1.0, window, cx);
                        assert_eq!(app_log::captured_count(), before);
                        let state = (viewer.tidy_task.is_some(), viewer.release_task.is_some());
                        // Two idle paints while no motion runs; the next motion flushes the turn
                        // and carries the idle paint count.
                        viewer.observe_painted_page("ready", false, 1.0, 0.001, 1.0, window, cx);
                        viewer.observe_painted_page("ready", false, 1.0, 0.001, 1.0, window, cx);
                        viewer.note_motion("jump");
                        viewer.observe_painted_page("ready", false, 1.0, 0.001, 1.0, window, cx);
                        viewer.observe_rest(cx);
                        (state, pre_idle)
                    })
                })
            };
            let ((state, pre_idle), events) = if logged {
                app_log::capture_interactions(run)
            } else {
                (run(), Vec::new())
            };
            let _ = std::fs::remove_dir_all(dir);
            results.push((state, pre_idle, events));
        }
        assert_eq!(results[0].0, results[1].0);
        assert_eq!(results[1].0, (false, true));
        let pre_idle = results[1].1;
        let motions: Vec<_> = results[1]
            .2
            .iter()
            .filter(|e| matches!(e, Event::Motion { .. }))
            .collect();
        assert_eq!(motions.len(), 2);
        assert!(matches!(
            motions[0],
            Event::Motion {
                cause: "turn",
                sharp_pct,
                longest_unsharp_ms: 0,
                frames: 1,
                idle_paints,
                ..
            } if (*sharp_pct - 100.0).abs() < 0.01 && *idle_paints == pre_idle
        ));
        assert!(matches!(
            motions[1],
            Event::Motion {
                cause: "jump",
                idle_paints: 2,
                ..
            }
        ));
    }

    #[gpui::test]
    fn finished_motion_waits_for_late_presentation_time_and_dropped_last_frame(
        cx: &mut gpui::TestAppContext,
    ) {
        use evb_pointer::frames::{Tick, drawable, frame, now, shown};
        evb_pointer::frames::start();
        let (dir, view, vcx) = super::super::tab::tests::editable_tab("motion-presented", cx);
        vcx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let area = viewer.page_hitbox.as_ref().unwrap().bounds;
                let mut gen_id = 1000;
                let mut f = viewer.prepare(area, viewer.scale_factor, false, cx);
                while f.waiting {
                    super::super::tests::deliver_tiles(viewer, &mut gen_id);
                    f = viewer.prepare(area, viewer.scale_factor, false, cx);
                }
                let keys = f.images.into_iter().filter_map(|(_, _, k)| k).collect();
                let _ = viewer.painted(keys, false, window, cx);
            });
        });
        let p = 1.0 / 60.0;
        let paint_in_frame = |sharp: f32, vcx: &mut gpui::VisualTestContext| {
            let t = now();
            frame(
                || {
                    Some(Tick {
                        at: t,
                        target: t + p,
                    })
                },
                || {
                    vcx.update(|window, cx| {
                        view.update(cx, |viewer, cx| {
                            viewer.observe_painted_page(
                                "ready", false, sharp, 0.001, 1.0, window, cx,
                            );
                        });
                    });
                    drawable().expect("motion frame armed drawable")
                },
            )
        };
        let (_, events) = app_log::capture_interactions(|| {
            // 1) Last frame's presentation time arrives after paint finishes.
            vcx.update(|_, cx| view.update(cx, |v, _| v.note_motion("turn")));
            let id1 = paint_in_frame(0.0, vcx);
            let id2 = paint_in_frame(1.0, vcx);
            assert_eq!(app_log::captured_count(), 0);
            vcx.read(|cx| {
                assert!(
                    view.read(cx)
                        .observations
                        .active_motion
                        .as_ref()
                        .is_some_and(|m| m.finished)
                );
            });
            let t1 = now();
            shown(id1, Some(t1));
            shown(id2, Some(t1 + 0.050));
            // Next motion flushes the first with its late presentedTime.
            vcx.update(|_, cx| view.update(cx, |v, _| v.note_motion("turn")));
            // 2) Dropped last frame counts as dropped.
            let id3 = paint_in_frame(0.0, vcx);
            let id4 = paint_in_frame(1.0, vcx);
            shown(id3, Some(t1 + 0.100));
            shown(id4, None);
            vcx.update(|_, cx| view.update(cx, |v, _| v.note_motion("jump")));
            // 3) Single-frame motion whose only frame is dropped still reports dropped: 1.
            let id5 = paint_in_frame(1.0, vcx);
            shown(id5, None);
            vcx.update(|_, cx| view.update(cx, |v, cx| v.observe_rest(cx)));
        });
        let _ = std::fs::remove_dir_all(dir);
        let motions: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, Event::Motion { .. }))
            .collect();
        assert_eq!(motions.len(), 3);
        assert!(matches!(
            motions[0],
            Event::Motion {
                cause: "turn",
                frames: 2,
                late: 1,
                dropped: 0,
                longest_unsharp_ms: 50,
                clock: "presented",
                worst_frame_ms,
                ..
            } if (*worst_frame_ms - 50.0).abs() < 0.2
        ));
        assert!(matches!(
            motions[1],
            Event::Motion {
                cause: "turn",
                frames: 1,
                dropped: 1,
                clock: "presented",
                ..
            }
        ));
        assert!(matches!(
            motions[2],
            Event::Motion {
                cause: "jump",
                frames: 0,
                dropped: 1,
                clock: "presented",
                ..
            }
        ));
    }

    #[test]
    fn motion_rolls_over_at_sample_cap_with_same_cause() {
        let cap = evb_pointer::frames::SHOWN_CAP;
        let mut obs = Observations::default();
        let mut m = test_motion("hand", 0.0, 0.0, 0.0, Vec::new());
        m.finished = false;
        obs.active_motion = Some(m);
        let p = 1.0 / 60.0;
        let mut closed = Vec::new();
        for i in 1..=(cap + 10) {
            let t = i as f64 * p;
            if let Some(done) = obs.record_sample(sample(None, t, 0.002, 0.0, p), 100, true, false)
            {
                closed.push(summarize_motion(&done, t, |_| {}).unwrap());
            }
            assert!(obs.active_motion.as_ref().unwrap().samples.len() < cap);
        }
        assert_eq!(closed.len(), 1);
        assert!(matches!(
            closed[0],
            Event::Motion { cause: "hand", frames, sharp_pct, .. }
                if frames == cap as u32 && sharp_pct == 0.0
        ));
        let next = obs.active_motion.take().unwrap();
        assert_eq!((next.cause, next.samples.len()), ("hand", 10));
        assert!(matches!(
            summarize_motion(&next, (cap + 10) as f64 * p, |_| {}),
            Some(Event::Motion { cause: "hand", frames: 10, sharp_pct, .. }) if sharp_pct == 0.0
        ));
    }
}
