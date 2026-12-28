//! G08: a page is never blank silently. When a view that is being painted
//! has not come to rest four seconds after it changed, and nothing it needs
//! is still owed by the engine, the view is stuck: the memory budget refused
//! its tiles, their images were made but never drawn, painting failed, or
//! the engine failed them. The first time, the view drops every settled tile
//! and asks again, so each tile gets a fresh image and a fresh upload. If it
//! is still stuck, the page shows that it could not be displayed, why, and a
//! Retry. Every step is logged with the failure text.
//!
//! A tab that is not shown is never rendered, so it never gets the frame in
//! which a view sheds what it holds over its share of the memory pool, and
//! a view on screen can starve (the reported white pages: a hidden tab held
//! its tiles). A view whose tiles the budget refuses asks every window to
//! render; a view holding tiles that did not render in that round is not on
//! screen, and gives them all back at once.
use super::{Frame, Viewer, visible_shell_rect};
use crate::engine::{Error, Flaw};
use crate::shell::{
    catalog::Strings,
    settings::Settings,
    theme::{KeyboardControl, Theme},
};
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ClickEvent, Context, Global, MouseButton,
    MouseDownEvent, Pixels, Role, Task, Window, div, prelude::*, px, size,
};
use serde_json::json;
use std::time::{Duration, Instant};

/// How long a changed view may take to rest before it counts as stuck.
const STUCK_AFTER: Duration = Duration::from_secs(4);
/// How long a request may stay with the engine before the view counts as stuck.
const ENGINE_AFTER: Duration = Duration::from_secs(20);
/// A view painted this recently is on screen; a hidden tab is not judged.
const PAINTED_WITHIN: Duration = Duration::from_secs(2);
/// How long a starved multi-window view waits before asking who is on screen.
const STARVED_AFTER: Duration = Duration::from_millis(150);
/// How long views get to render after a visibility probe.
const PROBE_SETTLES: Duration = Duration::from_millis(200);
/// Minimum interval between consecutive visibility probes.
const PROBE_COOLDOWN: Duration = Duration::from_secs(1);
/// Polling interval used only while an active zoom or quiet hold defers stall checks.
const ACTIVE_HOLD_RETRY: Duration = Duration::from_secs(1);
/// Minimum age past `STUCK_AFTER` so `should_log_stall`'s strict `>` check matches on wake.
const STALL_LOG_AFTER: Duration = Duration::from_millis(4_001);
/// Minimum wait before running a due rest-watch check so a paint turn never
/// mutates render health or drops tiles synchronously on the first frame.
const DUE_REST_WATCH_FLOOR: Duration = Duration::from_millis(50);

/// The view protocol reports errors for both reads and renders. Only a
/// render of the same page, appearance and scale can reuse these answers.
pub(super) fn permanent_refusal(code: &str) -> bool {
    matches!(
        code,
        "too-large"
            | "damaged-image"
            | "unsupported-filter"
            | "corrupt-xref"
            | "invalid-request"
            | "no-pages"
            | "encrypted"
            | "needs-password"
            | "panic"
            | "process-lost"
    )
}

/// What a refused page, or a page that is painted but lacks something, says, and the label of its
/// Retry. A page over a size limit, with a damaged part or with text without a font has none:
/// asking again changes none of these.
fn notice_text(
    strings: &Strings,
    flaw: Option<Flaw>,
    error: Option<&Error>,
) -> (String, Option<String>) {
    if let Some(flaw) = flaw {
        let text = strings.text(match flaw {
            Flaw::Damaged => "common.pageImageIncomplete",
            Flaw::MissingText => "common.pageTextMissing",
        });
        return (text.to_owned(), None);
    }
    match error {
        Some(error) if error.code == "too-large" => {
            // The renderer files pictures it can only stream alone under the same code. Only a
            // refusal that speaks of a limit is about size.
            let otherwise = if error.message.contains("exceed") {
                "errors.file.pageTooLarge"
            } else {
                "common.pageRenderFailed"
            };
            (strings.size_refusal(&error.message, otherwise), None)
        }
        Some(error) if error.code == "damaged-image" => {
            let damaged = strings.text("scanCleanup.errors.damagedImage");
            (damaged.to_owned(), None)
        }
        _ => (
            strings.text("common.pageRenderFailed").to_owned(),
            Some(strings.text("common.retry").to_owned()),
        ),
    }
}

/// When a starved view last asked every window to render.
#[derive(Default)]
struct VisibilityProbe(Option<Instant>);

impl Global for VisibilityProbe {}

fn probe(cx: &App) -> Option<Instant> {
    cx.try_global::<VisibilityProbe>().and_then(|probe| probe.0)
}

fn starved_probe_delay(
    starved: bool,
    starved_elapsed: Duration,
    probe_elapsed: Option<Duration>,
) -> Option<Duration> {
    if !starved {
        return None;
    }
    let starved_wait = STARVED_AFTER.saturating_sub(starved_elapsed);
    let cooldown_wait = probe_elapsed
        .map(|elapsed| PROBE_COOLDOWN.saturating_sub(elapsed))
        .unwrap_or(Duration::ZERO);
    Some(starved_wait.max(cooldown_wait))
}

fn hidden_release_delay(
    probe_at: Option<Instant>,
    last_render: Option<Instant>,
    now: Instant,
) -> Option<Duration> {
    let at = probe_at?;
    if last_render.is_some_and(|rendered| rendered >= at) {
        return None;
    }
    Some(PROBE_SETTLES.saturating_sub(now.saturating_duration_since(at)))
}

#[derive(Clone, Copy)]
struct RestWatchInput {
    has_document: bool,
    rested: bool,
    pane_visible: bool,
    has_problem: bool,
    log_stall: bool,
    last_input: Instant,
    stall_logged_input: Option<Instant>,
    unrested_since: Instant,
    last_paint: Option<Instant>,
    waiting_in_flight: bool,
    active_hold: bool,
}

fn rest_watch_delay(input: RestWatchInput, now: Instant) -> Option<Duration> {
    if !input.has_document || input.rested || !input.pane_visible {
        return None;
    }
    let stall_wait = (input.log_stall && input.stall_logged_input != Some(input.last_input))
        .then(|| STALL_LOG_AFTER.saturating_sub(now.saturating_duration_since(input.last_input)));
    let health_wait = if input.has_problem {
        None
    } else {
        let limit = if input.waiting_in_flight {
            ENGINE_AFTER
        } else {
            STUCK_AFTER
        };
        let elapsed = now.saturating_duration_since(input.unrested_since);
        if input.active_hold {
            Some(ACTIVE_HOLD_RETRY)
        } else if elapsed < limit {
            Some(limit - elapsed)
        } else if input
            .last_paint
            .is_some_and(|painted| now.saturating_duration_since(painted) < PAINTED_WITHIN)
        {
            Some(Duration::ZERO)
        } else {
            None
        }
    };
    match (stall_wait, health_wait) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Problem {
    pub page: usize,
    pub reason: &'static str,
    pub detail: String,
    pub notice: crate::shell::catalog::NoticeText,
}

#[derive(Default)]
pub(super) struct Health {
    last_paint: Option<Instant>,
    /// When the workspace last rendered this view: only shown tabs render.
    pub last_render: Option<Instant>,
    unrested_since: Option<Instant>,
    starved_since: Option<Instant>,
    probe_task: Option<Task<()>>,
    release_task: Option<Task<()>>,
    rest_watch_task: Option<Task<()>>,
    rest_watch_deadline: Option<Instant>,
    stall_logged_input: Option<Instant>,
    pub(super) recovered: bool,
    pub problem: Option<Problem>,
    paint_error: Option<String>,
    tile_error: Option<String>,
    retry: Option<(u64, Task<()>)>,
    /// The plan whose requests got no view process.
    pub start_refused: Option<u64>,
}

impl Health {
    pub(super) fn cancel_rest_watch(&mut self) {
        self.rest_watch_task = None;
        self.rest_watch_deadline = None;
    }

    pub(super) fn clear_rest_watch(&mut self) {
        self.cancel_rest_watch();
        self.unrested_since = None;
    }

    pub(super) fn reset_unrested_since(&mut self, now: Instant) {
        self.unrested_since = Some(now);
    }
}

impl Viewer {
    /// Briefly defer a failed plan, never a new page or zoom. A cancelled
    /// request the view already withdrew does not start this timer.
    pub(super) fn retry_delayed(&self) -> bool {
        self.health
            .retry
            .as_ref()
            .is_some_and(|(plan, _)| *plan == self.generation)
    }

    pub(super) fn delay_retry(&mut self, cx: &mut Context<Self>) {
        if !self.retry_delayed() {
            self.health.retry = Some((
                self.generation,
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    let _ = this.update(cx, |viewer, cx| {
                        viewer.health.retry = None;
                        cx.notify();
                    });
                }),
            ));
        }
    }

    /// Centre each error in the visible part of its page, even at high zoom
    /// or when two different pages failed in the same spread.
    pub(super) fn page_notices(
        &self,
        frame: &Frame,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut notices = Vec::new();
        let refused = frame
            .refused
            .iter()
            .map(|(key, paper)| (key.page, *paper, Some(key), None));
        let flawed = frame
            .flawed
            .iter()
            .map(|&(page, paper, flaw)| (page, paper, None, Some(flaw)));
        for (page, paper, key, flaw) in refused.chain(flawed) {
            let Some(visible) = visible_shell_rect(paper, bounds) else {
                continue;
            };
            let settings = &cx.global::<Settings>().active;
            let theme = Theme::new(settings.dark);
            let error = self
                .document
                .as_ref()
                .and_then(|document| document.tiles.refusal(key?));
            let (message, retry) = notice_text(&settings.strings, flaw, error);
            let mut notice = div()
                .id(("retry-page", page as usize))
                .debug_selector(|| "page-notice".into())
                .cursor_default()
                .role(if retry.is_some() {
                    Role::Button
                } else {
                    Role::Label
                })
                .aria_label(match &retry {
                    Some(retry) => format!("{message}. {retry}"),
                    None => message.clone(),
                })
                .max_w(visible.size.width)
                .max_h(visible.size.height)
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .rounded_lg()
                .p_3()
                .bg(theme.elevated)
                .border_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.strong)
                .child(message)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                    cx.stop_propagation()
                })
                .when_some(retry, |notice, retry| {
                    notice
                        .keyboard_control(theme)
                        .child(div().text_color(theme.primary).child(retry))
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if let Some(doc) = viewer.document.as_mut() {
                                doc.tiles.retry_page(page);
                                viewer.health.start_refused = None;
                                viewer.rested = false;
                                window.focus(&viewer.focus, cx);
                                cx.notify();
                            }
                        }))
                })
                .into_any_element();
            let max = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
            let measured = notice.layout_as_root(max, window, cx);
            let mut at = Bounds::centered_at(visible.center(), measured).origin;
            if flaw.is_some() {
                // Leave the rows that are there to the reader.
                at.y = (visible.bottom() - measured.height - px(12.)).max(visible.top());
            }
            notice.prepaint_at(at, window, cx);
            notices.push(notice);
        }
        notices
    }

    /// Observes visibility probes so hidden tabs shed tiles right after
    /// `PROBE_SETTLES` without idle polling.
    pub(super) fn watch_visibility_probe(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<VisibilityProbe>() {
            cx.set_global(VisibilityProbe(None));
        }
        cx.observe_global::<VisibilityProbe>(|viewer, cx| {
            viewer.schedule_hidden_release(cx);
        })
        .detach();
    }

    /// After each painted frame: `failures` are the errors of tiles that
    /// could not be painted.
    pub(super) fn note_paint(&mut self, failures: Vec<String>, cx: &mut Context<Self>) {
        self.health.last_paint = Some(Instant::now());
        if let Some(error) = failures.first()
            && self.health.paint_error.as_ref() != Some(error)
        {
            self.health.paint_error = Some(error.clone());
            let line = json!({"event": "paint-failed", "page": self.page,
                "tiles": failures.len(), "error": error});
            self.record(line);
        }
        self.note_starvation(cx);
        self.sync_rest_watch(cx);
    }

    /// A tile request the engine failed.
    pub(super) fn note_tile_error(&mut self, error: String) {
        self.health.tile_error = Some(error);
    }

    /// The view came to rest: whatever was stuck is not any more.
    pub(super) fn healthy(&mut self) {
        let keep_problem = self.sync_failed_zoom() == Some(super::FailedZoomReason::Watchdog);
        let health = &mut self.health;
        health.unrested_since = None;
        health.starved_since = None;
        health.probe_task = None;
        health.cancel_rest_watch();
        health.recovered = false;
        if !keep_problem {
            health.problem = None;
        }
        health.paint_error = None;
        health.tile_error = None;
    }

    /// Arms a one-shot timer for the next stall-log or G08 render-health deadline
    /// only while a visible view has an unrested document; drops the timer at rest
    /// or when hidden so idle tabs incur zero wakeups.
    pub(crate) fn sync_rest_watch(&mut self, cx: &mut Context<Self>) {
        if self.rested || self.document.is_none() || !self.pane_visible {
            self.health.clear_rest_watch();
            return;
        }
        let now = Instant::now();
        let unrested_since = *self.health.unrested_since.get_or_insert(now);
        let waiting_in_flight = self
            .document
            .as_ref()
            .is_some_and(|document| document.tiles.wanted_in_flight() > 0);
        let Some(delay) = rest_watch_delay(
            RestWatchInput {
                has_document: true,
                rested: false,
                pane_visible: true,
                has_problem: self.health.problem.is_some(),
                log_stall: self.log.is_some(),
                last_input: self.last_input,
                stall_logged_input: self.health.stall_logged_input,
                unrested_since,
                last_paint: self.health.last_paint,
                waiting_in_flight,
                active_hold: self.zoom_settles.is_some() || self.quiet.on,
            },
            now,
        ) else {
            self.health.cancel_rest_watch();
            if self.health.problem.is_none() {
                self.health.unrested_since = None;
            }
            return;
        };
        let wait = delay.max(DUE_REST_WATCH_FLOOR);
        let needed_at = now + wait;
        if self.health.rest_watch_task.is_some()
            && self
                .health
                .rest_watch_deadline
                .is_some_and(|existing| existing <= needed_at + DUE_REST_WATCH_FLOOR)
        {
            return;
        }
        self.health.rest_watch_deadline = Some(needed_at);
        self.health.rest_watch_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.health.cancel_rest_watch();
                let stalled = viewer.should_log_stall(Instant::now());
                if viewer.log.is_some()
                    && stalled
                    && viewer.health.stall_logged_input != Some(viewer.last_input)
                {
                    viewer.health.stall_logged_input = Some(viewer.last_input);
                    let line = viewer.stall_json();
                    viewer.record(line);
                    cx.notify();
                }
                if viewer.check_health(cx) {
                    cx.notify();
                }
                viewer.sync_rest_watch(cx);
            });
        }));
    }

    #[cfg(test)]
    pub(crate) fn has_rest_watch_for_test(&self) -> bool {
        self.health.rest_watch_task.is_some()
    }

    /// Runs when a one-shot rest watch fires. Returns whether the page's state changed.
    pub(super) fn check_health(&mut self, cx: &mut Context<Self>) -> bool {
        self.release_if_hidden(cx);
        self.ask_who_is_shown(cx);
        self.check_rest_health()
    }

    fn is_starved(&self) -> bool {
        let Some(document) = &self.document else {
            return false;
        };
        !self.rested
            && self.ledger.pool().windows() > 1
            && document.tiles.missing() > 0
            && document.tiles.wanted_in_flight() == 0
            && document.tiles.draining() == 0
    }

    /// Schedules a one-shot probe when a multi-window view is blocked on tiles
    /// refused by the shared memory budget, avoiding any idle polling.
    fn note_starvation(&mut self, cx: &mut Context<Self>) {
        if !self.is_starved() {
            self.health.starved_since = None;
            self.health.probe_task = None;
            return;
        }
        let since = *self.health.starved_since.get_or_insert_with(Instant::now);
        let Some(wait) =
            starved_probe_delay(true, since.elapsed(), probe(cx).map(|at| at.elapsed()))
        else {
            return;
        };
        if self.health.probe_task.is_some() {
            return;
        }
        self.health.probe_task = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.health.probe_task = None;
                viewer.ask_who_is_shown(cx);
                viewer.note_starvation(cx);
            });
        }));
    }

    fn schedule_hidden_release(&mut self, cx: &mut Context<Self>) {
        if self.document.is_none() {
            self.health.release_task = None;
            return;
        }
        let Some(wait) = hidden_release_delay(probe(cx), self.health.last_render, Instant::now())
        else {
            self.health.release_task = None;
            return;
        };
        self.health.release_task = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let _ = this.update(cx, |viewer, cx| {
                viewer.health.release_task = None;
                viewer.release_if_hidden(cx);
            });
        }));
    }

    /// A view starved by the memory budget asks every window to render.
    fn ask_who_is_shown(&mut self, cx: &mut Context<Self>) {
        let Some(document) = &self.document else {
            return;
        };
        let starved_elapsed = self
            .health
            .starved_since
            .or(self.health.unrested_since)
            .map(|since| since.elapsed());
        let Some(wait) = starved_elapsed.and_then(|elapsed| {
            starved_probe_delay(self.is_starved(), elapsed, probe(cx).map(|at| at.elapsed()))
        }) else {
            return;
        };
        if !wait.is_zero() {
            return;
        }
        let line = json!({"event": "visibility-probe", "page": self.page,
            "missing": document.tiles.missing(), "ledger": self.ledger_json()});
        self.record(line);
        cx.set_global(VisibilityProbe(Some(Instant::now())));
        cx.refresh_windows();
    }

    /// A view that did not render after the last probe is not on screen:
    /// its tiles go back to the pool.
    fn release_if_hidden(&mut self, cx: &mut Context<Self>) {
        let Some(wait) = hidden_release_delay(probe(cx), self.health.last_render, Instant::now())
        else {
            return;
        };
        if !wait.is_zero() {
            return;
        }
        self.clear_page_turn_hold();
        self.clear_quiet();
        let Some(document) = self.document.as_mut() else {
            return;
        };
        self.multiplied.clear();
        self.label_pictures.clear();
        if document.tiles.len() == 0 && document.tiles.draining() == 0 {
            // Holding nothing, it still gives up its share of the split.
            if self.ledger.set_hidden(true) {
                cx.refresh_windows();
            }
            return;
        }
        let before = self.ledger.cpu();
        document.rotated_stand_ins.clear();
        document.dropped_stand_ins.clear();
        let images = document.tiles.release_hidden(&mut self.ledger);
        // Off screen, the view takes no share until it renders again.
        self.ledger.set_hidden(true);
        let released = before - self.ledger.cpu();
        drop(images);
        let trim_ms = if released > 0 {
            let start = Instant::now();
            crate::tiles::trim_allocator();
            Some((start.elapsed().as_secs_f64() * 1e5).round() / 100.0)
        } else {
            None
        };
        self.planned.clear();
        self.rested = false;
        let line = json!({"event": "hidden-released", "bytes": released,
            "trimMs": trim_ms, "ledger": self.ledger_json()});
        self.record(line);
        cx.refresh_windows();
    }

    fn check_rest_health(&mut self) -> bool {
        if self.rested || self.document.is_none() {
            self.health.unrested_since = None;
            return false;
        }
        let since = *self.health.unrested_since.get_or_insert_with(Instant::now);
        let on_screen = self
            .health
            .last_paint
            .is_some_and(|painted| painted.elapsed() < PAINTED_WITHIN);
        if !on_screen || self.health.problem.is_some() {
            return false;
        }
        let document = self.document.as_ref().unwrap();
        let tiles = &document.tiles;
        let waiting = tiles.wanted_in_flight() > 0;
        let limit = if waiting { ENGINE_AFTER } else { STUCK_AFTER };
        if since.elapsed() < limit || self.zoom_settles.is_some() || self.quiet.on {
            return false;
        }
        use crate::shell::catalog::NoticeText;
        let (reason, detail, notice) = if let Some(error) = &self.health.paint_error {
            (
                "paint-failed",
                error.clone(),
                NoticeText::Key("errors.file.renderFailedDescription"),
            )
        } else if let Some(error) = &self.health.tile_error {
            (
                "engine-failed",
                error.clone(),
                NoticeText::Key("errors.file.renderFailedDescription"),
            )
        } else if tiles.missing() > 0 {
            (
                "memory-refused",
                format!("{} tiles refused by the memory budget", tiles.missing()),
                NoticeText::Key("errors.file.renderMemoryTiles"),
            )
        } else if tiles.undrawn() > 0 {
            (
                "not-drawn",
                format!("{} tile images were made but never drawn", tiles.undrawn()),
                NoticeText::Key("errors.file.renderUndrawnTiles"),
            )
        } else if waiting {
            (
                "engine-silent",
                "the document engine has not answered".into(),
                NoticeText::Key("errors.file.renderEngineSilent"),
            )
        } else {
            (
                "not-at-rest",
                "the page did not finish rendering".into(),
                NoticeText::Key("errors.file.renderIncomplete"),
            )
        };
        let mut line = self.stall_json();
        line["event"] = json!(if self.health.recovered {
            "render-problem"
        } else {
            "render-stall"
        });
        line["reason"] = json!(reason);
        line["detail"] = json!(detail);
        self.record(line);
        if self.health.recovered {
            crate::app_log::error(&format!(
                "page {} render failed ({reason}): {detail}",
                self.page
            ));
            if let Some((target, focus)) = self.zoom_hold_before().map(|b| (self.zoom, b.focus))
                && self.restore_zoom_hold(false, None)
            {
                self.record_failed_zoom(target, focus, super::FailedZoomReason::Watchdog);
            } else {
                self.clear_page_turn_hold();
            }
            self.health.problem = Some(Problem {
                page: self.page,
                reason,
                detail,
                notice,
            });
        } else {
            self.health.recovered = true;
            self.renew_tiles();
        }
        true
    }

    /// Drops every settled tile so the next frame asks for fresh ones.
    fn renew_tiles(&mut self) {
        if let Some(document) = self.document.as_mut() {
            document.tiles.discard_settled(&mut self.ledger);
            if self.last_complete_frame.as_ref().is_some_and(|f| {
                f.document_id != document.id || !document.tiles.has_live_leases(&f.keys)
            }) {
                self.last_complete_frame = None;
            }
        }
        self.health.unrested_since = Some(Instant::now());
        self.health.paint_error = None;
        self.planned.clear();
        self.rested = false;
    }

    /// The notice's Retry.
    pub(super) fn retry_render(&mut self, cx: &mut Context<Self>) {
        self.record(json!({"event": "render-retry", "page": self.page}));
        let failed = self.take_failed_zoom(Some(super::FailedZoomReason::Watchdog));
        (self.health.problem, self.health.recovered) = (None, false);
        if let Some((zoom, focus)) = failed {
            self.zoom_to(zoom, focus);
        } else {
            self.renew_tiles();
        }
        self.sync_rest_watch(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        engine::{Error, Flaw},
        shell::catalog::Strings,
    };

    #[test]
    fn a_size_refusal_names_the_picture_and_the_limit_and_offers_no_retry() {
        let strings = Strings::default();
        for (message, words) in [
            (
                "Embedded JPEG image 16000x12500 (200000000 px) exceeds the 160000000 px ceiling",
                "The image is 16000×12500 pixels (200 MP). The limit is 160 MP.",
            ),
            (
                "s600.jpg: Image dimensions are too large to combine safely: 20000x30000 exceeds the 512000000 px limit",
                "The image is 20000×30000 pixels (600 MP). The limit is 512 MP.",
            ),
            (
                "Direct scan exceeds its expanded pixel budget",
                "This page is too large to display.",
            ),
            (
                "Streamed image reused as a mask",
                strings.text("common.pageRenderFailed"),
            ),
        ] {
            let error = Error::new("too-large", message);
            assert_eq!(
                super::notice_text(&strings, None, Some(&error)),
                (words.to_owned(), None)
            );
        }
        let picture = Error::new("damaged-image", "The Flate picture has no readable rows");
        assert_eq!(
            super::notice_text(&strings, None, Some(&picture)),
            (
                "A picture in this PDF is damaged and could not be read.".to_owned(),
                None
            )
        );
        for (flaw, words) in [
            (
                Flaw::Damaged,
                "A picture on this page is damaged. Only part of it is shown.",
            ),
            (
                Flaw::MissingText,
                "Some fonts are missing. This page may look different.",
            ),
        ] {
            assert_eq!(
                super::notice_text(&strings, Some(flaw), None),
                (words.to_owned(), None)
            );
        }
        let damaged = Error::new("corrupt-xref", "broken");
        assert!(
            super::notice_text(&strings, None, Some(&damaged))
                .1
                .is_some()
        );
    }

    use super::*;

    #[test]
    fn transient_engine_failures_do_not_refuse_a_page() {
        for code in [
            "cancelled",
            "io",
            "timeout",
            "ended",
            "out-of-budget",
            "native-failure",
        ] {
            assert!(!permanent_refusal(code), "{code}");
        }
        for code in [
            "too-large",
            "damaged-image",
            "unsupported-filter",
            "corrupt-xref",
            "invalid-request",
            "panic",
            "process-lost",
        ] {
            assert!(permanent_refusal(code), "{code}");
        }
    }

    #[test]
    fn starved_probe_delay_skips_unstarved_and_respects_starved_and_cooldown_windows() {
        assert_eq!(
            starved_probe_delay(false, Duration::from_secs(5), None),
            None
        );
        assert_eq!(
            starved_probe_delay(true, Duration::ZERO, None),
            Some(STARVED_AFTER)
        );
        assert_eq!(
            starved_probe_delay(true, Duration::from_millis(50), None),
            Some(STARVED_AFTER - Duration::from_millis(50))
        );
        assert_eq!(
            starved_probe_delay(true, STARVED_AFTER, None),
            Some(Duration::ZERO)
        );
        assert_eq!(
            starved_probe_delay(true, STARVED_AFTER, Some(Duration::from_millis(250))),
            Some(PROBE_COOLDOWN - Duration::from_millis(250))
        );
        assert_eq!(
            starved_probe_delay(true, STARVED_AFTER, Some(PROBE_COOLDOWN)),
            Some(Duration::ZERO)
        );
    }

    #[gpui::test]
    fn held_page_frames_are_kept_only_while_the_reader_can_paint_them(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{HeldFrame, HoldKind, PageTurnHold, tab};

        tab::tests::with_reader(cx, |viewer, _, cx| {
            let frame = HeldFrame {
                document_id: viewer.document.as_ref().unwrap().id,
                view: None,
                zoom: 1.0,
                scale_factor: 1.0,
                origin: (0.0, 0.0),
                keys: Vec::new(),
                places: Vec::new(),
                pages: Vec::new(),
                images: Vec::new(),
            };
            viewer.last_complete_frame = Some(frame.clone());
            viewer.page_turn_hold = Some(PageTurnHold {
                frame: frame.clone(),
                kind: HoldKind::Turn(false),
                marks: Vec::new(),
                pressed: false,
                deadline: None,
            });

            let at = Instant::now() - PROBE_SETTLES;
            cx.set_global(VisibilityProbe(Some(at)));
            viewer.health.last_render = Some(at);
            viewer.release_if_hidden(cx);
            assert!(viewer.last_complete_frame.is_some());
            assert!(viewer.page_turn_hold.is_some());

            viewer.health.last_render = None;
            viewer.release_if_hidden(cx);
            assert!(viewer.last_complete_frame.is_none());
            assert!(viewer.page_turn_hold.is_none());

            viewer.last_complete_frame = Some(frame.clone());
            viewer.page_turn_hold = Some(PageTurnHold {
                frame,
                kind: HoldKind::Turn(false),
                marks: Vec::new(),
                pressed: false,
                deadline: None,
            });
            viewer.close_session_cold(cx);
            assert!(viewer.last_complete_frame.is_none());
            assert!(viewer.page_turn_hold.is_none());
        });
    }

    #[test]
    fn hidden_release_delay_skips_rendered_views_and_waits_for_settle_otherwise() {
        let now = Instant::now();
        let probe_at = now - Duration::from_millis(80);
        assert_eq!(hidden_release_delay(None, None, now), None);
        assert_eq!(
            hidden_release_delay(Some(probe_at), Some(probe_at), now),
            None
        );
        assert_eq!(
            hidden_release_delay(
                Some(probe_at),
                Some(probe_at + Duration::from_millis(10)),
                now
            ),
            None
        );
        assert_eq!(
            hidden_release_delay(
                Some(probe_at),
                Some(probe_at - Duration::from_millis(50)),
                now
            ),
            Some(PROBE_SETTLES - Duration::from_millis(80))
        );
        let settled_probe = now - PROBE_SETTLES;
        assert_eq!(
            hidden_release_delay(Some(settled_probe), None, now),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn rest_watch_delay_skips_idle_and_hidden_views_and_tracks_deadlines() {
        let now = Instant::now();
        let base = RestWatchInput {
            has_document: true,
            rested: false,
            pane_visible: true,
            has_problem: false,
            log_stall: false,
            last_input: now,
            stall_logged_input: None,
            unrested_since: now,
            last_paint: Some(now),
            waiting_in_flight: false,
            active_hold: false,
        };
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    has_document: false,
                    ..base
                },
                now
            ),
            None
        );
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    rested: true,
                    ..base
                },
                now
            ),
            None
        );
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    pane_visible: false,
                    ..base
                },
                now
            ),
            None
        );
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    has_problem: true,
                    ..base
                },
                now
            ),
            None
        );
        assert_eq!(rest_watch_delay(base, now), Some(STUCK_AFTER));
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    waiting_in_flight: true,
                    ..base
                },
                now
            ),
            Some(ENGINE_AFTER)
        );
        // Stall logging fires at 4s even while waiting up to 20s for the engine.
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    waiting_in_flight: true,
                    log_stall: true,
                    ..base
                },
                now
            ),
            Some(STALL_LOG_AFTER)
        );
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    unrested_since: now - STUCK_AFTER,
                    ..base
                },
                now
            ),
            Some(Duration::ZERO)
        );
        // Past the deadline with stale last_paint (not painting): disarm until next paint.
        assert_eq!(
            rest_watch_delay(
                RestWatchInput {
                    unrested_since: now - STUCK_AFTER,
                    last_paint: Some(now - PAINTED_WITHIN),
                    ..base
                },
                now
            ),
            None
        );
    }

    fn pressure_before_first_paint(viewer: &mut Viewer, cx: &mut Context<Viewer>) {
        viewer.rested = false;
        viewer.pane_visible = true;
        viewer.sync_rest_watch(cx);
        viewer.health.unrested_since = Some(Instant::now() - STUCK_AFTER);
        viewer.upload_planned_tiles_for_test(cx);
        let tiles = &viewer.document.as_ref().unwrap().tiles;
        assert!(tiles.viewport_ready() && tiles.undrawn() > 0);
        viewer.release_for_memory(crate::viewport::ReleaseScope::KeepVisiblePage);
    }

    #[gpui::test]
    fn pressure_before_failed_paint_still_recovers(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("pressure-failure", cx);
        view.update_in(cx, |viewer, window, cx| {
            pressure_before_first_paint(viewer, cx);
            viewer.painted(Vec::new(), false, window, cx);
            viewer.note_paint(vec!["texture upload refused".into()], cx);
            assert!(viewer.has_rest_watch_for_test());
            assert!(viewer.check_rest_health());
            assert!(!viewer.document.as_ref().unwrap().tiles.viewport_ready());
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn pressure_before_successful_paint_reports_rest_once(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("pressure-success", cx);
        let path = dir.join("trace");
        view.update_in(cx, |viewer, window, cx| {
            viewer.log = crate::workspace::session::Trace::open(&path);
            pressure_before_first_paint(viewer, cx);
            viewer.painted(viewer.planned.clone(), false, window, cx);
            viewer.note_paint(Vec::new(), cx);
            assert!(viewer.has_rested_document());
            viewer.painted(viewer.planned.clone(), false, window, cx);
            viewer.log = None;
        });
        let trace = std::fs::read_to_string(path).unwrap();
        assert_eq!(trace.matches(r#""event":"rest""#).count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn idle_and_hidden_views_arm_no_rest_watch_and_stalled_views_recover(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab;

        let (dir, view, cx) = tab::tests::editable_tab("rest-watch", cx);
        view.update(cx, |viewer, cx| {
            // Rested document arms no watch timer.
            viewer.rested = true;
            viewer.healthy();
            assert!(!viewer.has_rest_watch_for_test());

            // Unrested visible document arms one-shot watch; hiding disarms immediately.
            viewer.pane_visible = true;
            viewer.rested = false;
            viewer.health.last_paint = Some(Instant::now());
            viewer.sync_rest_watch(cx);
            assert!(viewer.has_rest_watch_for_test());

            // Hiding an unrested tab disarms and clears the stall clock so time spent
            // hidden never counts as a render stall when the tab returns to screen.
            viewer.health.unrested_since = Some(Instant::now() - STUCK_AFTER);
            viewer.set_pane_visible(false);
            assert!(!viewer.has_rest_watch_for_test());
            assert!(viewer.health.unrested_since.is_none());

            viewer.set_pane_visible(true);
            viewer.health.last_paint = Some(Instant::now());
            viewer.sync_rest_watch(cx);
            assert!(viewer.has_rest_watch_for_test());
        });
        cx.executor().advance_clock(DUE_REST_WATCH_FLOOR);
        cx.run_until_parked();

        view.update(cx, |viewer, cx| {
            assert!(!viewer.health.recovered);
            assert!(viewer.health.problem.is_none());

            // Staying visible past STUCK_AFTER fires stage-1 render-stall recovery
            // after the due-watch floor rather than synchronously on the paint turn.
            viewer.health.unrested_since = Some(Instant::now() - STUCK_AFTER);
            viewer.health.last_paint = Some(Instant::now());
            viewer.sync_rest_watch(cx);
            assert!(viewer.has_rest_watch_for_test());
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            assert!(!viewer.health.recovered);
            assert!(viewer.health.problem.is_none());
        });
        cx.executor().advance_clock(DUE_REST_WATCH_FLOOR);
        cx.run_until_parked();

        view.update(cx, |viewer, cx| {
            assert!(viewer.health.recovered);
            assert!(viewer.health.problem.is_none());
            assert!(viewer.has_rest_watch_for_test());

            // Staying stalled past STUCK_AFTER again promotes to render-problem and disarms.
            viewer.health.unrested_since = Some(Instant::now() - STUCK_AFTER);
            viewer.health.last_paint = Some(Instant::now());
            viewer.sync_rest_watch(cx);
        });
        cx.executor().advance_clock(DUE_REST_WATCH_FLOOR);
        cx.run_until_parked();

        view.update(cx, |viewer, cx| {
            assert!(viewer.health.problem.is_some());
            assert!(!viewer.has_rest_watch_for_test());

            // Explicit Retry clears the problem and re-arms the watch.
            viewer.retry_render(cx);
            assert!(viewer.health.problem.is_none());
            assert!(!viewer.health.recovered);
            assert!(viewer.has_rest_watch_for_test());

            // Closing the document disarms immediately.
            viewer.close_confirmed(cx);
            assert!(!viewer.has_rest_watch_for_test());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn health_renewal_keeps_held_zoom_leases_and_invalidates_unheld_saved_frame(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::point;

        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();

            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            assert!(!keys1.is_empty());
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            let held_bytes: u64 = keys1.iter().map(|k| k.bytes()).sum();
            assert!(viewer.last_complete_frame.is_some());
            assert!(viewer.ledger.cpu() >= held_bytes);
            assert!(viewer.ledger.gpu() >= held_bytes);

            // Start a zoom hold to 2.0x and stall before target tiles arrive.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let during = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            assert!(!during.images.is_empty());

            // Health renewal must NOT retire held keys.
            viewer.renew_tiles();
            for _ in 0..3 {
                let _ = viewer.retire_painted_tiles(&[], cx);
            }
            assert!(
                viewer.ledger.cpu() >= held_bytes,
                "held zoom CPU lease drained after renew_tiles: cpu={} < held={held_bytes}",
                viewer.ledger.cpu()
            );
            assert!(
                viewer.ledger.gpu() >= held_bytes,
                "held zoom GPU lease drained after renew_tiles: gpu={} < held={held_bytes}",
                viewer.ledger.gpu()
            );
            let after_renew = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            assert_eq!(after_renew.zoom, 1.0);
            assert_eq!(after_renew.images.len(), frame1.images.len());
            assert!(
                viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .tiles
                    .has_live_leases(&keys1)
            );

            // A second document filling the pool must see the held picture's real charge
            // and refuse coexistence above the pool limit instead of over-admitting.
            let target_keys = viewer
                .geometry
                .as_ref()
                .map(|g| viewer.current_visible_keys(g))
                .unwrap_or_default();
            let target_need: u64 = target_keys.iter().map(|k| k.bytes() * 2).sum();
            assert!(target_need > 0);
            let cap = pool.policy().pool_bytes();
            // Without held_bytes*2 charged, hog + target_need = cap - held_bytes (would fit).
            // With held_bytes*2 still charged, hog + held_bytes*2 + target_need = cap + held_bytes > cap.
            let hog_bytes = cap.saturating_sub(target_need + held_bytes);
            let hog = other.reserve_required(hog_bytes);
            assert!(pool.total_used() + target_need > cap);

            let _ = viewer.prepare(bounds, 2.0, false, cx);
            assert!(
                viewer.page_turn_hold.is_none(),
                "coexistence gate must roll back when held leases + second document exceed pool"
            );
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            other.release(hog);

            // Settle back at 1.0x with no active hold, then renew: saved complete frame
            // without live leases must be invalidated.
            viewer.clear_failed_zoom();
            let frame_back = viewer.prepare(bounds, 2.0, false, cx);
            let keys_back: Vec<_> = frame_back
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys_back, cx);
            assert!(viewer.last_complete_frame.is_some());

            viewer.renew_tiles();
            assert!(
                viewer.last_complete_frame.is_none(),
                "saved complete frame without live leases must be invalidated on renewal"
            );
        });
    }

    #[gpui::test]
    fn second_watchdog_failure_ends_zoom_hold_with_error_and_retry(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::point;

        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys1, cx);
            assert!(viewer.last_complete_frame.is_some());

            // Begin zoom to 2.0x and stall without delivering target tiles.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            assert!(viewer.page_turn_hold.is_some());
            assert_eq!(viewer.zoom, Zoom::Manual(2.0));

            // Stage-1 watchdog failure renews tiles while keeping the zoom hold.
            viewer.health.unrested_since =
                Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
            viewer.health.last_paint = Some(Instant::now());
            assert!(viewer.check_rest_health());
            assert!(viewer.health.recovered);
            assert!(viewer.health.problem.is_none());
            assert!(viewer.page_turn_hold.is_some());

            // Stage-2 (terminal) watchdog failure must end the zoom hold, roll back to
            // the last sharp geometry, and keep the error + Retry visible even after resting.
            viewer.health.unrested_since =
                Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
            viewer.health.last_paint = Some(Instant::now());
            assert!(viewer.check_rest_health());
            assert!(
                viewer.page_turn_hold.is_none(),
                "terminal watchdog failure must end the pending zoom hold"
            );
            assert!(!viewer.zoom_waiting_sharp);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!(viewer.health.problem.is_some());

            // Restored sharp geometry rests immediately on the next paint: error + Retry stay.
            let settled = viewer.prepare(bounds, 2.0, false, cx);
            assert!(!settled.images.is_empty());
            viewer.rested = true;
            viewer.healthy();
            assert!(
                viewer.health.problem.is_some(),
                "error and Retry must remain visible after resting at the rolled-back sharp view"
            );

            // Explicit Retry clears the problem and retries the failed 2.0x zoom.
            viewer.retry_render(cx);
            assert!(viewer.health.problem.is_none());
            assert_eq!(viewer.zoom, Zoom::Manual(2.0));
            assert!(viewer.page_turn_hold.is_some());
        });
    }

    #[gpui::test]
    fn failed_zoom_next_page_clears_error_and_re_enables_recovery(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::point;

        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.continuous = false;
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys1, cx);

            // Fail a zoom on page 1 after two watchdog timeouts.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            assert_eq!(viewer.page, 1);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!(viewer.health.problem.is_some());
            assert!(viewer.failed_zoom.is_some());

            // Navigate Next to page 2 and paint sharply.
            viewer.jump(2);
            assert_eq!(viewer.page, 2);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame2 = viewer.prepare(bounds, 2.0, false, cx);
            let keys2: Vec<_> = frame2
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys2, cx);
            viewer.rested = true;
            viewer.healthy();

            assert!(
                viewer.health.problem.is_none(),
                "page 1 failed-zoom error must be cleared after moving to page 2"
            );
            assert!(
                viewer.failed_zoom.is_none(),
                "page 1 failed-zoom record must be cleared after moving to page 2"
            );

            // Retry on page 2 must NOT apply page 1's failed 2.0x zoom.
            viewer.retry_render(cx);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));

            // A new independent render stall on page 2 must still trigger automatic stage-1 recovery.
            viewer.rested = false;
            viewer.health.unrested_since =
                Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
            viewer.health.last_paint = Some(Instant::now());
            assert!(
                viewer.check_rest_health(),
                "new independent render failure on page 2 must still recover automatically"
            );
            assert!(viewer.health.recovered);
            assert!(viewer.health.problem.is_none());

            // Changed geometry (viewport resize) and changed document edition must also clear a failed zoom.
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame2b = viewer.prepare(bounds, 2.0, false, cx);
            let keys2b: Vec<_> = frame2b
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys2b, cx);
            viewer.rested = true;
            viewer.healthy();

            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            assert!(viewer.health.problem.is_some());
            assert!(viewer.failed_zoom.is_some());

            // Resize viewport -> geometry changed -> failed zoom & error cleared.
            let resized = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(700.)));
            let _ = viewer.prepare(resized, 2.0, false, cx);
            assert!(
                viewer.failed_zoom.is_none(),
                "changed viewport geometry must clear failed_zoom"
            );
            assert!(
                viewer.health.problem.is_none(),
                "changed viewport geometry must clear associated health.problem"
            );

            // Re-settle, fail zoom again, then bump document edition -> cleared.
            deliver_tiles(viewer, &mut generation);
            let frame2c = viewer.prepare(resized, 2.0, false, cx);
            let keys2c: Vec<_> = frame2c
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys2c, cx);
            viewer.rested = true;
            viewer.healthy();

            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(resized, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            assert!(viewer.health.problem.is_some());
            viewer.document.as_mut().unwrap().pages_generation += 1;
            let _ = viewer.prepare(resized, 2.0, false, cx);
            assert!(
                viewer.failed_zoom.is_none(),
                "changed document edition must clear failed_zoom"
            );
            assert!(
                viewer.health.problem.is_none(),
                "changed document edition must clear associated health.problem"
            );
        });
    }

    #[gpui::test]
    fn watchdog_failure_followed_by_memory_refusal_never_keeps_unrelated_problem(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::catalog::NoticeText;
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::point;

        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let pool = viewer.ledger.pool().clone();
            let mut other = pool.join();

            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys1, cx);

            // 1. Watchdog failure on zoom to 2.0x.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            assert!(viewer.health.problem.is_some());
            assert!(viewer.failed_zoom.is_some());

            // 2. Follow with a memory-limited zoom refusal to 4.0x.
            let cap = pool.policy().pool_bytes();
            let hog =
                other.reserve_required(cap.saturating_sub(pool.total_used()).saturating_sub(1024));
            viewer.zoom_to(Zoom::Manual(4.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            assert_eq!(viewer.zoom, Zoom::Manual(1.0));
            assert!(viewer.health.problem.is_none());
            assert!(viewer.failed_zoom.is_some());
            assert_eq!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("zoom.memoryLimited")
            );

            // 3. An unrelated render problem must NEVER be kept by a memory-refusal retry.
            viewer.health.problem = Some(Problem {
                page: viewer.page,
                reason: "engine-silent",
                detail: "unrelated".into(),
                notice: NoticeText::Key("errors.file.renderEngineSilent"),
            });
            viewer.rested = true;
            viewer.healthy();
            assert!(
                viewer.health.problem.is_none(),
                "memory retry must never keep an unrelated health.problem"
            );
            assert!(
                viewer.failed_zoom.is_some(),
                "memory retry remains available on the restored view"
            );

            // 4. Retry on the restored view still works once memory is free.
            other.release(hog);
            viewer.retry_failed_zoom(cx);
            assert_eq!(viewer.zoom, Zoom::Manual(4.0));
            assert!(viewer.failed_zoom.is_none());
            assert_ne!(
                viewer.editor.feedback_state().map(|n| n.key()),
                Some("zoom.memoryLimited")
            );
        });
    }

    #[gpui::test]
    fn retry_failed_zoom_clears_associated_problem_and_restored_retry_works(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::point;

        let mut generation = 1;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            viewer.zoom = Zoom::Manual(1.0);
            viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys1, cx);

            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            viewer.rested = true;
            viewer.healthy();
            assert!(viewer.health.problem.is_some());
            assert!(viewer.failed_zoom.is_some());

            // retry_failed_zoom must clear the associated health.problem before taking the record.
            viewer.retry_failed_zoom(cx);
            assert!(
                viewer.health.problem.is_none(),
                "retry_failed_zoom must clear the associated watchdog problem before zoom_to"
            );
            assert_eq!(viewer.zoom, Zoom::Manual(2.0));
            assert!(viewer.page_turn_hold.is_some());
        });
    }

    #[gpui::test]
    fn noop_search_reveal_keeps_failed_zoom_and_retry(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{Zoom, tab, tests::deliver_tiles};
        use gpui::{Bounds, point, size};

        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        tab::tests::with_reader(cx, |viewer, _, cx| {
            let mut generation = 1;
            viewer.zoom = Zoom::Manual(1.0);
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            deliver_tiles(viewer, &mut generation);
            let frame1 = viewer.prepare(bounds, 2.0, false, cx);
            let keys1: Vec<_> = frame1
                .images
                .iter()
                .filter_map(|(_, _, k)| k.clone())
                .collect();
            let _ = viewer.retire_painted_tiles(&keys1, cx);

            // Fail a 2.0x zoom via the second watchdog failure so failed_zoom + health.problem exist.
            viewer.zoom_to(Zoom::Manual(2.0), viewer.centre());
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            for _ in 0..2 {
                viewer.health.unrested_since =
                    Some(Instant::now() - ENGINE_AFTER - Duration::from_secs(1));
                viewer.health.last_paint = Some(Instant::now());
                assert!(viewer.check_rest_health());
            }
            let _ = viewer.prepare(bounds, 2.0, false, cx);
            viewer.rested = true;
            viewer.healthy();
            assert!(viewer.failed_zoom.is_some());
            assert!(viewer.health.problem.is_some());

            // A search reveal for a hit already fully inside the viewport moves nothing:
            // it must NOT clear failed_zoom or its Retry/error.
            let moved = viewer.reveal_hit(1, (0.2, [100.0, 100.0, 200.0, 120.0]));
            assert!(!moved, "hit already in view must be a no-op reveal");
            assert!(
                viewer.failed_zoom.is_some(),
                "no-op search reveal must not clear failed_zoom"
            );
            assert!(
                viewer.health.problem.is_some(),
                "no-op search reveal must not clear the associated failed-zoom error"
            );

            // A search reveal that actually moves (different page) DOES clear failed_zoom.
            let _ = viewer.reveal_hit(2, (0.5, [100.0, 100.0, 200.0, 120.0]));
            assert_eq!(viewer.page, 2);
            assert!(
                viewer.failed_zoom.is_none(),
                "search reveal moving to another page must clear failed_zoom"
            );
            assert!(viewer.health.problem.is_none());
        });
    }
}
