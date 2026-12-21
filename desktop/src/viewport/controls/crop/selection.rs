//! The first step of Crop uses the same placements and inverse PDF transform as annotations.
//! Read the MediaBox only for the drawn page, since the placement describes its visible CropBox.
use super::{CropDialog, Dialog, Panel, Scope, Viewer, format_points, text};
use crate::{
    engine::{self, Scratch},
    shell::theme::Theme,
    viewport::capture::{self, Capture},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, SharedString, Window,
    canvas, div, fill, prelude::*, px,
};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

type Rect = Bounds<Pixels>;

pub(super) enum Stage {
    Select(Capture),
    Reading,
    Edit,
}

impl Stage {
    pub(super) fn start() -> Self {
        Self::Select(Capture::Select {
            start: None,
            area: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Geometry {
    media_box: MediaBox,
    user_unit: f64,
}

#[derive(Deserialize)]
struct MediaBox {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Geometry {
    fn read(path: &Path, page: usize) -> Result<Self, engine::Error> {
        let query = json!({"kind": "pdf-operation",
            "options": {"operation": "getPageGeometry", "pages": [page]}});
        let result = engine::run(&[path], &Scratch::create()?, query)?;
        serde_json::from_value(result.report["data"].clone())
            .map_err(|err| engine::Error::new("geometry", err))
    }

    /// Opposite corners may arrive in either order, depending on both quarter turns.
    fn margins(&self, [x, y]: [f64; 2], [u, v]: [f64; 2]) -> [f64; 4] {
        let media = &self.media_box;
        [
            media.y + media.height - y.max(v),
            y.min(v) - media.y,
            x.min(u) - media.x,
            media.x + media.width - x.max(u),
        ]
        .map(|side| side.max(0.) * self.user_unit)
    }
}

impl Viewer {
    fn crop_bounds(&self, page: usize) -> Option<Rect> {
        let bounds = self.document.as_ref()?.text.placement(page)?.bounds;
        let visible = bounds.intersect(&self.page_hitbox.as_ref()?.bounds);
        (!visible.is_empty()).then_some(visible)
    }

    fn crop_down(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((page, _)) = self
            .document
            .as_ref()
            .and_then(|d| d.text.pdf_point(position))
        else {
            return;
        };
        if self
            .crop_bounds(page)
            .is_some_and(|bounds| bounds.contains(&position))
            && let Some((_, crop)) = self.crop_dialog()
            && let Stage::Select(selection) = &mut crop.stage
        {
            crop.current = page;
            selection.down(position);
            cx.notify();
        }
    }

    fn crop_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> Option<Rect> {
        let page = self.crop_dialog()?.1.current;
        let bounds = self.crop_bounds(page)?;
        let (_, crop) = self.crop_dialog()?;
        let Stage::Select(selection) = &mut crop.stage else {
            return None;
        };
        let area = selection.drag_to(position.clamp(&bounds.origin, &bounds.bottom_right()))?;
        cx.notify();
        Some(area)
    }

    fn crop_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rect) = self.crop_drag(event.position, cx) else {
            return;
        };
        if rect.size.width < px(5.) || rect.size.height < px(5.) {
            self.crop_dialog().unwrap().1.stage = Stage::start();
        } else {
            self.read_crop(rect, window, cx);
        }
    }

    pub(super) fn crop_selection_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.dismiss(window, cx);
        } else if matches!(key, "left" | "right" | "up" | "down" | "enter")
            && let Some((_, crop)) = self.crop_dialog()
            && let Stage::Select(Capture::Select { start: None, area }) = &crop.stage
        {
            let (page, area) = (crop.current, *area);
            if let Some(bounds) = self.crop_bounds(page) {
                let rect = capture::keyboard(bounds, area, key, event.keystroke.modifiers.shift);
                if key == "enter" {
                    self.read_crop(rect, window, cx);
                } else {
                    self.crop_dialog().unwrap().1.stage = Stage::Select(Capture::Select {
                        start: None,
                        area: Some(rect),
                    });
                    cx.notify();
                }
            }
        }
    }

    fn read_crop(&mut self, area: Rect, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Crop(crop),
            focus,
            ..
        }) = &self.controls.dialog
        else {
            return;
        };
        let (page, generation, focus) = (crop.current, crop.targets.generation, focus.clone());
        if !self.targets_current(generation, cx) {
            self.dismiss(window, cx);
            return;
        }
        let (Some(doc), Some(shared)) = (self.document.as_ref(), self.shared()) else {
            return;
        };
        let (Some(first), Some(last)) = (
            doc.text.pdf_point_on(page, area.origin),
            doc.text.pdf_point_on(page, area.bottom_right()),
        ) else {
            return;
        };
        let (path, lease) = (shared.read(cx).view_path(), shared.read(cx).lease());
        self.crop_dialog().unwrap().1.stage = Stage::Reading;
        let task = cx.background_executor().spawn(async move {
            let _lease = lease;
            Geometry::read(&path, page)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |viewer, window, cx| {
                // Escape can dismiss this request and a second Crop can open before its reply.
                if viewer.controls.dialog.as_ref().map(|dialog| &dialog.focus) != Some(&focus) {
                    return;
                }
                if !viewer.targets_current(generation, cx) {
                    viewer.dismiss(window, cx);
                    return;
                }
                let Ok(geometry) = result else {
                    viewer.dismiss(window, cx);
                    viewer.editor.feedback_key("errors.pageOps.crop");
                    cx.notify();
                    return;
                };
                let Some((_, crop)) = viewer.crop_dialog() else {
                    return;
                };
                crop.sizes[page - 1] = (
                    geometry.media_box.width * geometry.user_unit,
                    geometry.media_box.height * geometry.user_unit,
                );
                crop.margins = geometry
                    .margins(first, last)
                    .map(|value| format_points((value * 100.).round() / 100.));
                crop.scope = Scope::Current;
                crop.stage = Stage::Edit;
                viewer.rested = false;
                viewer.record(json!({"event": "crop-selected", "page": page}));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn crop_selection(
        &self,
        dialog: &Dialog,
        crop: &CropDialog,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hint = text(cx, "toolbar.cropHint");
        let cancel = text(cx, "common.cancel");
        let area = match &crop.stage {
            Stage::Select(selection) => selection.area(),
            _ => None,
        };
        div()
            .id(&dialog.focus)
            .track_focus(&dialog.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(hint.clone()))
            .absolute()
            .inset_0()
            .occlude()
            .cursor(CursorStyle::Crosshair)
            .flex()
            .justify_center()
            .items_start()
            .pt_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    viewer.crop_down(event.position, cx);
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                if event.dragging() {
                    viewer.crop_drag(event.position, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::crop_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::crop_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|viewer, _, window, cx| viewer.dismiss(window, cx)),
            )
            .when_some(area, |el, area| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            window.paint_quad(
                                fill(area, theme.primary.opacity(0.16))
                                    .border_widths(px(1.))
                                    .border_color(theme.primary),
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .shadow_md()
                    .bg(theme.overlay)
                    .text_color(theme.text)
                    .px_3()
                    .py_2()
                    .child(hint)
                    .child(
                        div()
                            .id("cancel-crop")
                            .role(Role::Button)
                            .cursor_pointer()
                            .text_color(theme.primary)
                            .child(cancel)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.dismiss(window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_inside_a_crop_uses_physical_media_margins_in_either_direction() {
        let page = Geometry {
            media_box: MediaBox {
                x: -10.,
                y: 20.,
                width: 612.,
                height: 792.,
            },
            user_unit: 2.,
        };
        for (first, last) in [
            ([100., 110.], [515., 710.]),
            ([515., 110.], [100., 710.]),
            ([515., 710.], [100., 110.]),
            ([100., 710.], [515., 110.]),
        ] {
            assert_eq!(page.margins(first, last), [204., 180., 220., 174.]);
        }
    }
}
