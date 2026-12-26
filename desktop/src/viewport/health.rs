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
            Flaw::Damaged => "common.pageIncomplete",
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
    recovered: bool,
    pub problem: Option<Problem>,
    paint_error: Option<String>,
    tile_error: Option<String>,
    retry: Option<(u64, Task<()>)>,
    /// The plan whose requests got no view process.
    pub start_refused: Option<u64>,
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
            .map(|&(page, paper)| (page, paper, None));
        let flawed = (frame.flawed.iter()).map(|&(page, paper, flaw)| (page, paper, Some(flaw)));
        for (page, paper, flaw) in refused.chain(flawed) {
            let Some(visible) = visible_shell_rect(paper, bounds) else {
                continue;
            };
            let settings = &cx.global::<Settings>().active;
            let theme = Theme::new(settings.dark);
            let error = self
                .document
                .as_ref()
                .and_then(|document| document.tiles.refusal(page));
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
    }

    /// A tile request the engine failed.
    pub(super) fn note_tile_error(&mut self, error: String) {
        self.health.tile_error = Some(error);
    }

    /// The view came to rest: whatever was stuck is not any more.
    pub(super) fn healthy(&mut self) {
        let health = &mut self.health;
        health.unrested_since = None;
        health.starved_since = None;
        health.probe_task = None;
        health.recovered = false;
        health.problem = None;
        health.paint_error = None;
        health.tile_error = None;
    }

    /// Runs once a second. Returns whether the page's state changed.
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
        }
        self.health.unrested_since = Some(Instant::now());
        self.health.paint_error = None;
        self.planned.clear();
        self.rested = false;
    }

    /// The notice's Retry.
    pub(super) fn retry_render(&mut self, cx: &mut Context<Self>) {
        self.record(json!({"event": "render-retry", "page": self.page}));
        self.health.problem = None;
        self.health.recovered = false;
        self.renew_tiles();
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
                "Part of this page is damaged and could not be shown.",
            ),
            (
                Flaw::MissingText,
                "Some text on this page could not be shown. Its font is not in the PDF, and no installed font has these characters.",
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
        use crate::viewport::{HeldFrame, PageTurnHold, tab};

        tab::tests::with_reader(cx, |viewer, _, cx| {
            let frame = HeldFrame {
                document_id: viewer.document.as_ref().unwrap().id,
                zoom: 1.0,
                places: Vec::new(),
                pages: Vec::new(),
                images: Vec::new(),
            };
            viewer.last_complete_frame = Some(frame.clone());
            viewer.page_turn_hold = Some(PageTurnHold {
                frame: frame.clone(),
                marks: Vec::new(),
                zoom: false,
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
                marks: Vec::new(),
                zoom: false,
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
}
