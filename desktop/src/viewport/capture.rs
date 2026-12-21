//! A01. The initiating pane owns selection until it loses focus, or the system
//! takes the clipboard. Closing a tab cancels an outstanding render.
use super::{Error, Source, Viewer};
use crate::{
    jobs::Stop,
    layout::page_transform,
    output::capture::{Captured, Page, Plan},
    pilot_edit::PilotEdit,
    shell::catalog::Strings,
};
use gpui::{Bounds, Context, KeyDownEvent, Pixels, Point, Task, Window, point, px, size};
use std::time::Duration;

type Rect = Bounds<Pixels>;

#[derive(Default)]
pub(super) enum Capture {
    #[default]
    Idle,
    Select {
        start: Option<Point<Pixels>>,
        area: Option<Rect>,
    },
    Reading {
        area: Rect,
        stop: Stop,
        _work: Task<()>,
    },
    Copying,
    Result {
        failure: Option<String>,
        _timer: Task<()>,
    },
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Self::Reading { stop, .. } = self {
            stop.stop();
        }
    }
}

impl Capture {
    pub(super) fn active(&self) -> bool {
        matches!(
            self,
            Self::Select { .. } | Self::Reading { .. } | Self::Copying
        )
    }

    pub(super) fn area(&self) -> Option<Rect> {
        match self {
            Self::Select { area, .. } => *area,
            Self::Reading { area, .. } => Some(*area),
            _ => None,
        }
    }

    pub(super) fn hint(&self, strings: &Strings) -> Option<String> {
        Some(match self {
            Self::Idle => return None,
            Self::Select { .. } => strings.text("toolbar.captureHint").to_owned(),
            Self::Reading { .. } => strings.text("toolbar.captureReading").to_owned(),
            Self::Copying => strings.text("toolbar.captureCopying").to_owned(),
            Self::Result { failure: None, .. } => strings.text("toolbar.captureCopied").to_owned(),
            Self::Result {
                failure: Some(reason),
                ..
            } => strings
                .text("toolbar.captureFailureReason")
                .replace("{message}", reason),
        })
    }

    pub(super) fn down(&mut self, point: Point<Pixels>) {
        if let Self::Select { start, area } = self {
            *start = Some(point);
            *area = None;
        }
    }

    pub(super) fn drag_to(&mut self, end: Point<Pixels>) -> Option<Rect> {
        let Self::Select {
            start: Some(start),
            area,
        } = self
        else {
            return None;
        };
        *area = Some(Bounds::from_corners(
            point(start.x.min(end.x), start.y.min(end.y)),
            point(start.x.max(end.x), start.y.max(end.y)),
        ));
        *area
    }
}

pub(super) fn keyboard(bounds: Rect, area: Option<Rect>, key: &str, resize: bool) -> Rect {
    let minimum = px(8.);
    let mut rect = area.unwrap_or_else(|| {
        let size = size(
            (bounds.size.width * 0.25).max(minimum),
            (bounds.size.height * 0.25).max(minimum),
        );
        Bounds::new(
            point(
                bounds.origin.x + (bounds.size.width - size.width) / 2.,
                bounds.origin.y + (bounds.size.height - size.height) / 2.,
            ),
            size,
        )
    });
    let delta = match key {
        "left" => point(-minimum, px(0.)),
        "right" => point(minimum, px(0.)),
        "up" => point(px(0.), -minimum),
        "down" => point(px(0.), minimum),
        _ => point(px(0.), px(0.)),
    };
    if resize {
        rect.size.width = (rect.size.width + delta.x).max(minimum);
        rect.size.height = (rect.size.height + delta.y).max(minimum);
    } else {
        rect.origin += delta;
    }
    rect.size.width = rect.size.width.min(bounds.size.width);
    rect.size.height = rect.size.height.min(bounds.size.height);
    rect.origin.x = rect
        .origin
        .x
        .max(bounds.left())
        .min(bounds.right() - rect.size.width);
    rect.origin.y = rect
        .origin
        .y
        .max(bounds.top())
        .min(bounds.bottom() - rect.size.height);
    rect
}

impl Viewer {
    pub(super) fn arm_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        self.area_armed = false;
        window.focus(&self.focus, cx);
        self.capture = Capture::Select {
            start: None,
            area: None,
        };
        self.record(serde_json::json!({"event":"capture-armed"}));
        cx.notify();
    }

    pub(super) fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.capture,
            Capture::Select { .. } | Capture::Reading { .. }
        ) {
            self.capture = Capture::Idle;
            self.record(serde_json::json!({"event":"capture-cancelled"}));
            cx.notify();
        }
    }

    fn page_area(&self) -> Rect {
        Bounds::new(
            point(px(self.origin.0), px(self.origin.1)),
            size(px(self.viewport.0 as f32), px(self.viewport.1 as f32)),
        )
    }

    pub(super) fn capture_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.capture.active() {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.cancel_capture(cx);
        } else if event.keystroke.modifiers.platform
            || event.keystroke.modifiers.control
            || key == "tab"
        {
            self.cancel_capture(cx);
            return false;
        } else if matches!(key, "left" | "right" | "up" | "down" | "enter")
            && matches!(self.capture, Capture::Select { start: None, .. })
        {
            let area = keyboard(
                self.page_area(),
                self.capture.area(),
                key,
                event.keystroke.modifiers.shift,
            );
            if key == "enter" {
                self.capture_area(area, window, cx);
            } else {
                self.capture = Capture::Select {
                    start: None,
                    area: Some(area),
                };
                cx.notify();
            }
        }
        true
    }

    fn region_plan(&self, area: Rect) -> Result<Option<Plan>, Error> {
        let (Some(doc), Some(geometry)) = (&self.document, &self.geometry) else {
            return Ok(None);
        };
        if !matches!(doc.source, Source::Pdf(_)) {
            return Ok(None);
        }
        let viewport = self.page_area();
        let area = viewport.intersect(&area);
        if area.size.width < px(2.) || area.size.height < px(2.) {
            return Ok(None);
        }
        let device = |offset: Pixels| (f32::from(offset) * self.scale_factor).round() as i64;
        let selected = [
            device(area.left() - viewport.left()),
            device(area.top() - viewport.top()),
            device(area.right() - viewport.left()),
            device(area.bottom() - viewport.top()),
        ];
        let placed = self.place(geometry, self.scale_factor);
        Plan::freeze(
            selected,
            placed.iter().map(|page| {
                let pdf = doc.pages[page.page - 1];
                let (x, y) = page.origin;
                Page {
                    number: page.page as u32,
                    bounds: [
                        x,
                        y,
                        x + i64::from(page.raster.0),
                        y + i64::from(page.raster.1),
                    ],
                    matrix: page_transform(pdf.view_box, pdf.user_unit, page.scale, page.rotation)
                        .0,
                }
            }),
        )
    }

    pub(super) fn capture_area(&mut self, area: Rect, window: &mut Window, cx: &mut Context<Self>) {
        let plan = match self.region_plan(area) {
            Ok(Some(plan)) => plan,
            Ok(None) => return self.cancel_capture(cx),
            Err(error) => return self.capture_result(Err(error), cx),
        };
        let Some(source) = self.output_source(cx) else {
            return self.capture_result(Err(Error::new("revision", "The document changed")), cx);
        };
        let owner = source.owner;
        let identity = |viewer: &Viewer| {
            viewer.document.as_ref().map(|doc| {
                (
                    doc.id,
                    doc.revision.clone(),
                    doc.edits.as_ref().map(PilotEdit::generation),
                )
            })
        };
        let original = identity(self);
        let pane = self.page_area();
        let tile = self.options.tile;
        let stop = Stop::default();
        let cancel = stop.clone();
        let work = cx.spawn_in(window, async move |viewer, cx| {
            let (plan, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = plan.render(&source, tile, &cancel);
                    (plan, result)
                })
                .await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                if !matches!(viewer.capture, Capture::Reading { .. }) {
                    return;
                }
                if !viewer.focus.is_focused(window)
                    || !window.is_window_active()
                    || !viewer.accepts_input()
                    || viewer.shared().is_none_or(|doc| doc.read(cx).key != owner)
                    || identity(viewer) != original
                    || viewer.page_area() != pane
                    || viewer.region_plan(area).ok().flatten().as_ref() != Some(&plan)
                {
                    return viewer.cancel_capture(cx);
                }
                match result {
                    Ok(capture) => viewer.write_capture(capture, cx),
                    Err(error) => viewer.capture_result(Err(error), cx),
                }
            });
        });
        self.capture = Capture::Reading {
            area,
            stop,
            _work: work,
        };
        self.record(serde_json::json!({"event":"capture-reading"}));
        cx.notify();
    }

    fn capture_result(&mut self, result: Result<(), Error>, cx: &mut Context<Self>) {
        self.record(serde_json::json!({"event":"capture-finished","copied":result.is_ok()}));
        let delay = if result.is_ok() { 850 } else { 4500 };
        self.capture = Capture::Result {
            failure: result.err().map(|error| error.to_string()),
            _timer: cx.spawn(async move |viewer, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.capture = Capture::Idle;
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    #[cfg(not(target_os = "linux"))]
    fn write_capture(&mut self, capture: Captured, cx: &mut Context<Self>) {
        self.capture = Capture::Copying;
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, capture.png);
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
        self.capture_result(Ok(()), cx);
    }

    #[cfg(target_os = "linux")]
    fn write_capture(&mut self, capture: Captured, cx: &mut Context<Self>) {
        // GPUI 0.3 only offers text on Linux. The application owns the selection
        // after this tab closes. A background thread serves other applications.
        #[derive(Default)]
        struct Clipboard(std::sync::Arc<std::sync::Mutex<Option<arboard::Clipboard>>>);
        impl gpui::Global for Clipboard {}
        let clipboard = cx.default_global::<Clipboard>().0.clone();
        self.capture = Capture::Copying;
        cx.notify();
        cx.spawn(async move |viewer, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut holder = clipboard.lock().unwrap_or_else(|e| e.into_inner());
                    let api = |e: arboard::Error| Error::new("clipboard", e);
                    if holder.is_none() {
                        *holder = Some(arboard::Clipboard::new().map_err(api)?);
                    }
                    holder
                        .as_mut()
                        .unwrap()
                        .set_image(arboard::ImageData {
                            width: capture.image.width() as usize,
                            height: capture.image.height() as usize,
                            bytes: capture.image.into_raw().into(),
                        })
                        .map_err(api)
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                if matches!(viewer.capture, Capture::Copying) {
                    viewer.capture_result(result, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_starts_inside_this_pane_moves_and_resizes_by_eight() {
        let pane = Bounds::new(point(px(320.), px(40.)), size(px(800.), px(640.)));
        let mut area = keyboard(pane, None, "enter", false);
        assert_eq!(
            area,
            Bounds::new(point(px(620.), px(280.)), size(px(200.), px(160.)))
        );
        area = keyboard(pane, Some(area), "left", false);
        assert_eq!(area.left(), px(612.));
        area = keyboard(pane, Some(area), "down", true);
        assert_eq!(area.size.height, px(168.));
        for _ in 0..150 {
            area = keyboard(pane, Some(area), "right", false);
            area = keyboard(pane, Some(area), "up", true);
        }
        assert_eq!((area.right(), area.size.height), (pane.right(), px(8.)));
    }
}
