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
use super::Viewer;
use gpui::{App, Context, Global};
use serde_json::json;
use std::time::{Duration, Instant};

/// How long a changed view may take to rest before it counts as stuck.
const STUCK_AFTER: Duration = Duration::from_secs(4);
/// How long a request may stay with the engine before the view counts as stuck.
const ENGINE_AFTER: Duration = Duration::from_secs(20);
/// A view painted this recently is on screen; a hidden tab is not judged.
const PAINTED_WITHIN: Duration = Duration::from_secs(2);
/// How long a view waits for refused tiles before asking who is on screen.
const STARVED_AFTER: Duration = Duration::from_secs(1);
/// How long views get to render after a probe.
const PROBE_SETTLES: Duration = Duration::from_millis(500);

/// When a starved view last asked every window to render.
#[derive(Default)]
struct VisibilityProbe(Option<Instant>);

impl Global for VisibilityProbe {}

fn probe(cx: &App) -> Option<Instant> {
    cx.try_global::<VisibilityProbe>().and_then(|probe| probe.0)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Problem {
    pub page: usize,
    pub reason: &'static str,
    pub detail: String,
}

#[derive(Default)]
pub(super) struct Health {
    last_paint: Option<Instant>,
    /// When the workspace last rendered this view: only shown tabs render.
    pub last_render: Option<Instant>,
    unrested_since: Option<Instant>,
    recovered: bool,
    pub problem: Option<Problem>,
    paint_error: Option<String>,
    tile_error: Option<String>,
}

impl Viewer {
    /// After each painted frame: `failures` are the errors of tiles that
    /// could not be painted.
    pub(super) fn note_paint(&mut self, failures: Vec<String>) {
        self.health.last_paint = Some(Instant::now());
        if let Some(error) = failures.first()
            && self.health.paint_error.as_ref() != Some(error)
        {
            self.health.paint_error = Some(error.clone());
            let line = json!({"event": "paint-failed", "page": self.page,
                "tiles": failures.len(), "error": error});
            self.record(line);
        }
    }

    /// A tile request the engine failed.
    pub(super) fn note_tile_error(&mut self, error: String) {
        self.health.tile_error = Some(error);
    }

    /// The view came to rest: whatever was stuck is not any more.
    pub(super) fn healthy(&mut self) {
        let health = &mut self.health;
        health.unrested_since = None;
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

    /// A view starved by the memory budget asks every window to render.
    fn ask_who_is_shown(&mut self, cx: &mut Context<Self>) {
        let Some(document) = &self.document else {
            return;
        };
        let starved = !self.rested
            && document.tiles.missing() > 0
            && document.tiles.wanted_in_flight() == 0
            && self
                .health
                .unrested_since
                .is_some_and(|since| since.elapsed() >= STARVED_AFTER);
        let recent = probe(cx).is_some_and(|at| at.elapsed() < STUCK_AFTER);
        if starved && !recent {
            let line = json!({"event": "visibility-probe", "page": self.page,
                "missing": document.tiles.missing(), "ledger": self.ledger_json()});
            self.record(line);
            cx.set_global(VisibilityProbe(Some(Instant::now())));
            cx.refresh_windows();
        }
    }

    /// A view that did not render after the last probe is not on screen:
    /// its tiles go back to the pool.
    fn release_if_hidden(&mut self, cx: &mut Context<Self>) {
        let Some(at) = probe(cx).filter(|at| at.elapsed() >= PROBE_SETTLES) else {
            return;
        };
        if self
            .health
            .last_render
            .is_some_and(|rendered| rendered >= at)
        {
            return;
        }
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
        let images = document.tiles.release_hidden(&mut self.ledger);
        // Off screen, the view takes no share until it renders again.
        self.ledger.set_hidden(true);
        drop(images);
        self.planned.clear();
        self.rested = false;
        let line = json!({"event": "hidden-released", "bytes": before - self.ledger.cpu(),
            "ledger": self.ledger_json()});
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
        if since.elapsed() < limit || self.zoom_settles.is_some() {
            return false;
        }
        let (reason, detail) = if let Some(error) = &self.health.paint_error {
            ("paint-failed", error.clone())
        } else if tiles.missing() > 0 {
            (
                "memory-refused",
                format!("{} tiles refused by the memory budget", tiles.missing()),
            )
        } else if tiles.undrawn() > 0 {
            (
                "not-drawn",
                format!("{} tile images were made but never drawn", tiles.undrawn()),
            )
        } else if waiting {
            (
                "engine-silent",
                "the document engine has not answered".into(),
            )
        } else if let Some(error) = &self.health.tile_error {
            ("engine-failed", error.clone())
        } else {
            ("not-at-rest", "the page did not finish rendering".into())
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
            self.health.problem = Some(Problem {
                page: self.page,
                reason,
                detail,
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
