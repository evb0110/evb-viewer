//! A01. The initiating pane owns selection until it loses focus, or the system
//! takes the clipboard. Closing a tab cancels an outstanding render.
use super::{Error, Source, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    jobs::{Stop, files},
    layout::page_transform,
    output::capture::{Captured, Page, Plan},
    pilot_edit::PilotEdit,
    shell::{
        catalog::{NoticeText, Strings},
        settings::Settings,
        theme::Theme,
    },
    ui::{Button, ButtonSize, ButtonVariants, Sizable, tokens},
};
use gpui::{
    Bounds, Context, Div, FontWeight, InteractiveElement, KeyDownEvent, MouseButton, ParentElement,
    Pixels, Point, Styled, Task, Window, div, fill, point, prelude::FluentBuilder, px, rgba, size,
    transparent_black,
};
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
    Confirm(Rect),
    Reading {
        stop: Stop,
        _work: Task<()>,
    },
    Copying,
    Result {
        failure: Option<NoticeText>,
        area: Rect,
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
            Self::Select { .. } | Self::Confirm(_) | Self::Reading { .. } | Self::Copying
        )
    }

    pub(super) fn area(&self) -> Option<Rect> {
        match self {
            Self::Select { area, .. } => *area,
            Self::Confirm(area) => Some(*area),
            _ => None,
        }
    }

    pub(super) fn hint(&self, strings: &Strings) -> Option<String> {
        Some(match self {
            Self::Idle | Self::Select { .. } | Self::Confirm(_) => return None,
            Self::Reading { .. } => strings.text("toolbar.captureReading").to_owned(),
            Self::Copying => strings.text("toolbar.captureCopying").to_owned(),
            Self::Result { failure: None, .. } => strings.text("toolbar.captureCopied").to_owned(),
            Self::Result {
                failure: Some(reason),
                ..
            } => reason.render(strings),
        })
    }

    pub(super) fn down(&mut self, point: Point<Pixels>) {
        if matches!(self, Self::Select { .. } | Self::Confirm(_)) {
            *self = Self::Select {
                start: Some(point),
                area: None,
            };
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

    pub(super) fn release(&mut self, end: Point<Pixels>, pane: Rect) {
        if let Some(area) = self.drag_to(end.clamp(&pane.origin, &pane.bottom_right())) {
            *self = if area.size.width >= px(2.) && area.size.height >= px(2.) {
                Self::Confirm(area)
            } else {
                Self::Idle
            };
        }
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
        self.end_tool();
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
            Capture::Select { .. } | Capture::Confirm(_) | Capture::Reading { .. }
        ) {
            self.capture = Capture::Idle;
            self.record(serde_json::json!({"event":"capture-cancelled"}));
            cx.notify();
        }
    }

    pub(super) fn page_area(&self) -> Rect {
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
        } else if matches!(key, "enter" | "space") {
            match self.capture {
                Capture::Confirm(area) => self.capture_area(area, window, cx),
                Capture::Select { start: None, area } => {
                    self.capture = Capture::Confirm(keyboard(self.page_area(), area, key, false));
                    cx.notify();
                }
                _ => {}
            }
        } else if matches!(key, "left" | "right" | "up" | "down")
            && let Capture::Select { start: None, area } = self.capture
        {
            self.capture = Capture::Select {
                start: None,
                area: Some(keyboard(
                    self.page_area(),
                    area,
                    key,
                    event.keystroke.modifiers.shift,
                )),
            };
            cx.notify();
        }
        true
    }

    pub(super) fn capture_controls(&self, theme: Theme, cx: &mut Context<Self>) -> Option<Div> {
        let confirming = matches!(self.capture, Capture::Confirm(_));
        let hint = matches!(
            self.capture,
            Capture::Select {
                start: None,
                area: None
            }
        );
        if !confirming && !hint {
            return None;
        }
        let settings = &cx.global::<Settings>().active;
        let scale = settings.scale();
        let primary_fg = crate::ui::contrast::palette(settings.dark).primary_fg;
        let strings = &settings.strings;
        let cancel = strings.text("common.cancel").to_owned();
        let confirm = strings.text("toolbar.captureConfirm").to_owned();
        let label = strings.text("toolbar.captureHint").to_owned();
        let height = px(if confirming {
            tokens::CONTROL_HEIGHT_SM
        } else {
            tokens::CONTROL_HEIGHT_XS
        } * scale);
        let button_padding = px(tokens::SPACE_6XL * scale);
        let panel = div()
            .id("capture-controls")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .max_w_full()
            .gap(px(10.4 * scale))
            .px(px(8.8 * scale))
            .py(px(5.28 * scale))
            .rounded_full()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .when(hint, |panel| {
                panel.child(
                    div()
                        .id("capture-hint")
                        .message(Voice::Status, label.clone())
                        .text_size(px(11.2 * scale))
                        .child(label),
                )
            })
            .when(confirming, |panel| {
                panel.child(
                    Button::new("capture-confirm")
                        .primary()
                        .small()
                        .h(height)
                        .px(button_padding)
                        .bg(theme.primary)
                        .text_color(rgba(primary_fg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .tab_stop(false)
                        .label(confirm)
                        .on_click(cx.listener(|viewer, _, window, cx| {
                            if let Capture::Confirm(area) = viewer.capture {
                                viewer.capture_area(area, window, cx);
                            }
                        })),
                )
            })
            .child(
                Button::new("capture-cancel")
                    .outline()
                    .with_size(if confirming {
                        ButtonSize::Small
                    } else {
                        ButtonSize::XSmall
                    })
                    .h(height)
                    .px(button_padding)
                    .text_color(if confirming {
                        theme.primary
                    } else {
                        theme.text
                    })
                    .tab_stop(false)
                    .label(cancel)
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.cancel_capture(cx))),
            );
        Some(
            div()
                .absolute()
                .top(px(10.4 * scale))
                .left_0()
                .right_0()
                .px_2()
                .flex()
                .justify_center()
                .child(crate::ui::motion::overlay_in(panel, "capture-in")),
        )
    }

    /// Shows where the copied region was.
    pub(super) fn capture_flash(&self, theme: Theme) -> Option<impl gpui::IntoElement> {
        let Capture::Result {
            failure: None,
            area,
            ..
        } = self.capture
        else {
            return None;
        };
        let mark = gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.paint_quad(
                    fill(area, theme.primary.opacity(0.16))
                        .border_widths(px(2.))
                        .border_color(theme.primary)
                        .corner_radii(px(2.)),
                );
            },
        );
        Some(crate::ui::motion::flash(
            div().absolute().inset_0().child(mark.size_full()),
        ))
    }

    pub(super) fn paint_capture(&self, pane: Rect, theme: Theme, dark: bool, window: &mut Window) {
        let Some(area) = self.capture.area() else {
            return;
        };
        let area = area.intersect(&pane);
        let palette = crate::ui::contrast::palette(dark);
        let dim = rgba(palette.bg).opacity(if dark { 0.55 } else { 0.62 });
        for (left, top, right, bottom) in [
            (pane.left(), pane.top(), pane.right(), area.top()),
            (pane.left(), area.bottom(), pane.right(), pane.bottom()),
            (pane.left(), area.top(), area.left(), area.bottom()),
            (area.right(), area.top(), pane.right(), area.bottom()),
        ] {
            window.paint_quad(fill(
                Bounds::from_corners(point(left, top), point(right, bottom)),
                dim,
            ));
        }
        window.paint_quad(
            fill(area, transparent_black())
                .border_widths(px(1.5))
                .border_color(theme.primary)
                .corner_radii(px(2.)),
        );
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

    fn capture_area(&mut self, area: Rect, window: &mut Window, cx: &mut Context<Self>) {
        let plan = match self.region_plan(area) {
            Ok(Some(plan)) => plan,
            Ok(None) => return self.cancel_capture(cx),
            Err(error) => return self.capture_result(Err(error), area, cx),
        };
        let Some(source) = self.output_source(cx) else {
            let changed = Error::new("revision", "The document changed");
            return self.capture_result(Err(changed), area, cx);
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
            let (plan, result) = files::run(
                source.destination.clone(),
                cx.background_executor(),
                move || {
                    let result = plan.render(&source, tile, &cancel);
                    (plan, result)
                },
            )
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
                    Ok(capture) => viewer.write_capture(capture, area, cx),
                    Err(error) => viewer.capture_result(Err(error), area, cx),
                }
            });
        });
        self.capture = Capture::Reading { stop, _work: work };
        self.record(serde_json::json!({"event":"capture-reading"}));
        cx.notify();
    }

    fn capture_result(&mut self, result: Result<bool, Error>, area: Rect, cx: &mut Context<Self>) {
        self.record(serde_json::json!({"event":"capture-finished","copied":result.is_ok()}));
        let delay = if matches!(result, Ok(false)) {
            850
        } else {
            4500
        };
        self.capture = Capture::Result {
            failure: match result {
                Ok(false) => None,
                Ok(true) => Some(NoticeText::Key("common.pageTextMissing")),
                Err(error) => {
                    crate::app_log::error(&format!("capture failed: {error}"));
                    Some(NoticeText::from_error(&error, "errors.capture.failed"))
                }
            },
            area,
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

    #[cfg(target_os = "macos")]
    fn write_capture(&mut self, capture: Captured, area: Rect, cx: &mut Context<Self>) {
        self.capture = Capture::Copying;
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, capture.png);
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
        self.capture_result(Ok(capture.missing_text), area, cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn write_capture(&mut self, capture: Captured, area: Rect, cx: &mut Context<Self>) {
        // GPUI 0.3 only offers text on Linux and hides a failed write on Windows.
        // On Linux the application owns the selection after this tab closes, and a
        // background thread serves other applications.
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
                    viewer.capture_result(result.map(|()| capture.missing_text), area, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn pointer_release_keeps_selection_and_clipboard_until_confirmation(
        cx: &mut gpui::TestAppContext,
    ) {
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            let pane = Bounds::new(point(px(100.), px(40.)), size(px(400.), px(350.)));
            viewer.prepare(pane, 1., false, cx);
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("unchanged".into()));
            viewer.arm_capture(window, cx);
            viewer.capture.down(point(px(180.), px(140.)));
            viewer.end_selection(
                &gpui::MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(99.), px(39.)),
                    modifiers: Default::default(),
                    click_count: 1,
                },
                window,
                cx,
            );
            assert_eq!(
                viewer.capture.area(),
                Some(Bounds::from_corners(pane.origin, point(px(180.), px(140.)),))
            );
            assert!(matches!(viewer.capture, Capture::Confirm(_)));
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("unchanged")
            );

            viewer.capture.down(point(px(430.), px(320.)));
            viewer.capture.release(point(px(520.), px(400.)), pane);
            assert_eq!(
                viewer.capture.area(),
                Some(Bounds::from_corners(
                    point(px(430.), px(320.)),
                    pane.bottom_right(),
                ))
            );
            viewer.cancel_capture(cx);
            assert!(!viewer.capture.active());
            assert!(viewer.capture.area().is_none());
        });
    }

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

#[cfg(test)]
#[gpui::test]
fn capture_size_refusal_shows_the_active_language(cx: &mut gpui::TestAppContext) {
    crate::viewport::tab::tests::with_reader(cx, |viewer, _, cx| {
        let strings = Strings::new(crate::shell::catalog::language("de"));
        cx.global_mut::<Settings>().active.strings = strings.clone();
        viewer.capture_result(
            Ok(true),
            Bounds::from_corners(point(px(0.), px(0.)), point(px(50.), px(50.))),
            cx,
        );
        assert_eq!(
            viewer.capture.hint(&strings).as_deref(),
            Some(strings.text("common.pageTextMissing"))
        );
        let error = Plan::freeze(
            [0, 0, 5000, 100],
            [Page {
                number: 1,
                bounds: [0, 0, 5000, 100],
                matrix: [1., 0., 0., 1., 0., 0.],
            }]
            .into_iter(),
        )
        .unwrap_err();
        viewer.capture_result(
            Err(error),
            Bounds::from_corners(point(px(0.), px(0.)), point(px(50.), px(50.))),
            cx,
        );
        let expected = strings
            .text("errors.capture.smallerPixels")
            .replace("{limit}", &strings.format_uint(4096));
        assert_eq!(
            viewer.capture.hint(&strings).as_deref(),
            Some(expected.as_str())
        );
    });
}
