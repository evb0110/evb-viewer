//! G08: a page is never blank silently. When a view that is being painted
//! has not come to rest four seconds after it changed, and nothing it needs
//! is still owed by the engine, the view is stuck: the memory budget refused
//! its tiles, their images were made but never drawn, painting failed, or
//! the engine failed them. The first time, the view drops every settled tile
//! and asks again, so each tile gets a fresh image and a fresh upload. If it
//! is still stuck, the page shows that it could not be displayed, why, and a
//! Retry. Every step is logged with the failure text.
use super::Viewer;
use gpui::Context;
use serde_json::json;
use std::time::{Duration, Instant};

/// How long a changed view may take to rest before it counts as stuck.
const STUCK_AFTER: Duration = Duration::from_secs(4);
/// How long a request may stay with the engine before the view counts as stuck.
const ENGINE_AFTER: Duration = Duration::from_secs(20);
/// A view painted this recently is on screen; a hidden tab is not judged.
const PAINTED_WITHIN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Problem {
    pub page: usize,
    pub reason: &'static str,
    pub detail: String,
}

#[derive(Default)]
pub(super) struct Health {
    last_paint: Option<Instant>,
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
    pub(super) fn check_health(&mut self) -> bool {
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
