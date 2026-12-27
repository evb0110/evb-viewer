//! Summarize motion and changes to the painted page, without collecting raw
//! pointer positions, key values or any of the diagnostic trace's payloads.
use super::{Frame, Viewer};
use crate::{
    app_log::{self, Event, View},
    shell::commands::{Action, Origin},
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Observations {
    last_frame: Option<Paint>,
    paints: u32,
    last_motion: Option<(&'static str, Instant)>,
    motion: u32,
}

#[derive(PartialEq)]
struct Paint {
    page: usize,
    generation: u64,
    active: bool,
    picture: &'static str,
    opening: bool,
    rested: bool,
    quiet: bool,
    zoom_pct: u32,
    viewport: [u32; 2],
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

    pub(super) fn command_event(&self, action: Action, source: Origin, decision: &'static str) {
        app_log::interaction(|| Event::Command {
            view: self.interaction_view(),
            action: action.descriptor().0,
            source,
            decision,
        });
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

    pub(super) fn observe_painted_page(
        &mut self,
        picture: &'static str,
        opening: bool,
        missing: usize,
        zoom: f32,
        active: bool,
        cx: &gpui::App,
    ) {
        if !app_log::interactions_enabled() || self.document.is_none() {
            return;
        }
        if self.rested && self.observations.motion > 0 {
            self.flush_motion();
        }
        let zoom_pct = (zoom * 100.).round() as u32;
        let viewport = [self.viewport.0 as u32, self.viewport.1 as u32];
        let state = Paint {
            page: self.page,
            generation: self.generation,
            active,
            picture,
            opening,
            rested: self.rested,
            quiet: self.quiet.on,
            zoom_pct,
            viewport,
        };
        // A stream of identical paints can reveal an idle redraw loop.
        self.observations.paints += 1;
        if self.observations.last_frame.as_ref() == Some(&state) && self.observations.paints < 120 {
            return;
        }
        let paints = std::mem::take(&mut self.observations.paints);
        self.observations.last_frame = Some(state);
        app_log::interaction(|| Event::Frame {
            view: self.interaction_view(),
            picture,
            opening,
            missing,
            in_flight: self
                .document
                .as_ref()
                .map_or(0, |doc| doc.tiles.in_flight_len()),
            since_input_ms: self.last_input.elapsed().as_millis() as u64,
            prepare_us: (self.last_prepare_ms * 1000.) as u64,
            zoom_pct,
            continuous: self.continuous,
            viewport,
            rested: self.rested,
            quiet: self.quiet.on,
            low_power: cx.power_mode() == gpui::PowerMode::LowPower,
            active,
            paints,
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
