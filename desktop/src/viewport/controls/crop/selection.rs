//! The first step of Crop uses the same placements and inverse PDF transform as annotations.
//! Read the full page geometry (`mediaBox`, `cropBox`, `rotation`, `userUnit`) for the drawn
//! page, since the placement describes its visible CropBox.
use super::{CropDialog, Dialog, Panel, Viewer, text};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    engine::{self, Scratch},
    layout::PageBox,
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui::tokens,
    viewport::{
        capture::{self, Capture},
        unit::Unit,
    },
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, SharedString, Window,
    canvas, div, fill, point, prelude::*, px, rgba, size,
};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

type Rect = Bounds<Pixels>;

pub(super) enum Stage {
    Select(Capture),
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

impl Unit {
    pub(super) const ALL: [Self; 3] = [Self::Pt, Self::Mm, Self::In];

    pub(super) fn step(self) -> f64 {
        match self {
            Self::Pt | Self::Mm => 1.0,
            Self::In => 0.01,
        }
    }

    pub(super) fn label_key(self) -> &'static str {
        match self {
            Self::Pt => "crop.unitPoints",
            Self::Mm => "crop.unitMillimeters",
            Self::In => "crop.unitInches",
        }
    }

    pub(super) fn format_points(self, pts: f64, strings: &Strings) -> String {
        strings.format_decimal(self.points_to_unit(pts), self.max_fraction_digits().into())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub(super) struct PdfBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

fn default_user_unit() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Geometry {
    pub media_box: PdfBox,
    #[serde(default)]
    pub crop_box: Option<PdfBox>,
    #[serde(default)]
    pub rotation: i32,
    #[serde(default = "default_user_unit")]
    pub user_unit: f64,
}

pub(super) fn normalize_crop_rotation(rotation: i32) -> u16 {
    match rotation.rem_euclid(360) {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

fn to_display_normalized_point(x: f64, y: f64, media_box: PdfBox, rotation: u16) -> (f64, f64) {
    let norm_x = ((x - media_box.x) / media_box.width.max(1.0)).clamp(0.0, 1.0);
    let norm_y = ((y - media_box.y) / media_box.height.max(1.0)).clamp(0.0, 1.0);
    match rotation {
        90 => (norm_y, norm_x),
        180 => (1.0 - norm_x, norm_y),
        270 => (1.0 - norm_y, 1.0 - norm_x),
        _ => (norm_x, 1.0 - norm_y),
    }
}

/// Maps an unrotated PDF box into normalized display coordinates (`0..=1`),
/// matching Stable's `boxToDisplayNormalizedRect` (`app/utils/pdfCropCoordinates.ts`).
pub(super) fn box_to_display_normalized_rect(
    box_rect: PdfBox,
    media_box: PdfBox,
    rotation: i32,
) -> NormalizedRect {
    if media_box.width <= 0.0 || media_box.height <= 0.0 {
        return NormalizedRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
    }
    let rot = normalize_crop_rotation(rotation);
    let corners = [
        to_display_normalized_point(box_rect.x, box_rect.y, media_box, rot),
        to_display_normalized_point(box_rect.x + box_rect.width, box_rect.y, media_box, rot),
        to_display_normalized_point(box_rect.x, box_rect.y + box_rect.height, media_box, rot),
        to_display_normalized_point(
            box_rect.x + box_rect.width,
            box_rect.y + box_rect.height,
            media_box,
            rot,
        ),
    ];
    let left = corners
        .iter()
        .map(|(x, _)| *x)
        .fold(f64::INFINITY, f64::min)
        .clamp(0.0, 1.0);
    let top = corners
        .iter()
        .map(|(_, y)| *y)
        .fold(f64::INFINITY, f64::min)
        .clamp(0.0, 1.0);
    let right = corners
        .iter()
        .map(|(x, _)| *x)
        .fold(f64::NEG_INFINITY, f64::max)
        .clamp(0.0, 1.0);
    let bottom = corners
        .iter()
        .map(|(_, y)| *y)
        .fold(f64::NEG_INFINITY, f64::max)
        .clamp(0.0, 1.0);
    NormalizedRect {
        x: left,
        y: top,
        width: (right - left).max(0.0),
        height: (bottom - top).max(0.0),
    }
}

impl Geometry {
    pub(super) fn from_page_box(page: &PageBox) -> Self {
        let [x0, y0, x1, y1] = page.view_box;
        Self {
            media_box: PdfBox {
                x: x0.min(x1),
                y: y0.min(y1),
                width: (x1 - x0).abs(),
                height: (y1 - y0).abs(),
            },
            crop_box: None,
            rotation: i32::from(page.rotation),
            user_unit: if page.user_unit > 0.0 {
                page.user_unit
            } else {
                1.0
            },
        }
    }

    pub(super) fn read(path: &Path, page: usize) -> Result<Self, engine::Error> {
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

    /// Display aspect ratio (`width / height`), accounting for quarter turns.
    pub(super) fn display_aspect_ratio(&self) -> f64 {
        let quarter = matches!(normalize_crop_rotation(self.rotation), 90 | 270);
        let width = if quarter {
            self.media_box.height
        } else {
            self.media_box.width
        }
        .max(1.0);
        let height = if quarter {
            self.media_box.width
        } else {
            self.media_box.height
        }
        .max(1.0);
        width / height
    }

    /// Normalized display rect of the existing `cropBox` if present (`previewCurrentStyle`).
    pub(super) fn current_crop_preview(&self) -> Option<NormalizedRect> {
        self.crop_box
            .map(|crop_box| box_to_display_normalized_rect(crop_box, self.media_box, self.rotation))
    }

    /// Normalized display rect for physical point margins `[top, bottom, left, right]`.
    pub(super) fn margins_preview(&self, physical_margins: [f64; 4]) -> NormalizedRect {
        let unit = if self.user_unit > 0.0 {
            self.user_unit
        } else {
            1.0
        };
        let [top, bottom, left, right] = physical_margins.map(|m| (m / unit).max(0.0));
        let pdf_box = PdfBox {
            x: self.media_box.x + left,
            y: self.media_box.y + bottom,
            width: (self.media_box.width - left - right).max(0.0),
            height: (self.media_box.height - top - bottom).max(0.0),
        };
        box_to_display_normalized_rect(pdf_box, self.media_box, self.rotation)
    }
}

/// Computes the 4 non-overlapping surrounding cutout bands around `cutout` inside `outer`.
fn cutout_bands(outer: Rect, cutout: Rect) -> [Option<Rect>; 4] {
    let clamped = cutout.intersect(&outer);
    if clamped.is_empty() {
        return [Some(outer), None, None, None];
    }
    let band = |origin: Point<Pixels>, bottom_right: Point<Pixels>| {
        let rect = Bounds::from_corners(origin, bottom_right);
        (!rect.is_empty()).then_some(rect)
    };
    let top = band(outer.origin, point(outer.right(), clamped.top()));
    let bottom = band(point(outer.left(), clamped.bottom()), outer.bottom_right());
    let left = band(
        point(outer.left(), clamped.top()),
        point(clamped.left(), clamped.bottom()),
    );
    let right = band(
        point(clamped.right(), clamped.top()),
        point(outer.right(), clamped.bottom()),
    );
    [top, bottom, left, right]
}

impl Viewer {
    fn crop_bounds(&self, page: usize) -> Option<Rect> {
        let bounds = self.document.as_ref()?.text.placement(page)?.bounds;
        let visible = bounds.intersect(&self.page_hitbox.as_ref()?.bounds);
        (!visible.is_empty()).then_some(visible)
    }

    pub(in crate::viewport) fn cancel_crop_drag(&mut self) {
        if let Some((_, crop)) = self.crop_dialog()
            && !crop.geometry_read.is_waiting()
            && matches!(
                &crop.stage,
                Stage::Select(Capture::Select { start: Some(_), .. })
            )
        {
            crop.stage = Stage::start();
        }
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
            && !crop.geometry_read.is_waiting()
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
        if crop.geometry_read.is_waiting() {
            return None;
        }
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
            && !crop.geometry_read.is_waiting()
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
        let Some((_, crop)) = self.crop_dialog() else {
            return;
        };
        crop.geometry_read.load_in(
            (page, generation),
            window,
            cx,
            |viewer| {
                viewer
                    .crop_dialog()
                    .map(|(_, crop)| &mut crop.geometry_read)
            },
            move || {
                let _lease = lease;
                Geometry::read(&path, page)
            },
            move |viewer, _, result, window, cx| {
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
                    viewer
                        .editor
                        .feedback_unchanged("errors.pageOps.crop", None);
                    return;
                };
                let margins_pt = geometry
                    .margins(first, last)
                    .map(|value| (value * 100.).round() / 100.);
                viewer.enter_crop_edit(page, geometry, margins_pt, window, cx);
                viewer.rested = false;
                viewer.record(json!({"event": "crop-selected", "page": page}));
            },
        );
        cx.notify();
    }

    /// Physical display dimensions `(width_pt, height_pt)` of the active drag selection on `page`.
    fn crop_selection_dimensions(&self, page: usize, area: Rect) -> Option<(f64, f64)> {
        let doc = self.document.as_ref()?;
        let page_box = doc.pages.get(page.checked_sub(1)?)?;
        let first = doc.text.pdf_point_on(page, area.origin)?;
        let last = doc.text.pdf_point_on(page, area.bottom_right())?;
        let user_unit = if page_box.user_unit > 0.0 {
            page_box.user_unit
        } else {
            1.0
        };
        let dx = (last[0] - first[0]).abs() * user_unit;
        let dy = (last[1] - first[1]).abs() * user_unit;
        if (page_box.rotation + self.rotation) % 180 == 90 {
            Some((dy, dx))
        } else {
            Some((dx, dy))
        }
    }

    pub(super) fn crop_selection(
        &self,
        dialog: &Dialog,
        crop: &CropDialog,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let pad = |value: f32| px(value * scale);
        let palette = crate::ui::contrast::palette(active.dark);
        // Stable `PdfCropOverlay.vue`: `--app-crop-cutout-fill` dims outside the cutout.
        let cutout_fill = rgba(palette.bg).opacity(if active.dark { 0.48 } else { 0.55 });
        let hint = text(cx, "toolbar.cropHint");
        let area = match &crop.stage {
            Stage::Select(selection) => selection.area(),
            _ => None,
        };
        let dimensions_label = area.and_then(|rect| {
            let (width_pt, height_pt) = self.crop_selection_dimensions(crop.current, rect)?;
            let strings = &active.strings;
            let unit_label = strings.text(crop.unit.label_key());
            Some(format!(
                "{} × {} {}",
                crop.unit.format_points(width_pt, strings),
                crop.unit.format_points(height_pt, strings),
                unit_label
            ))
        });
        let overlay_origin = self
            .page_hitbox
            .as_ref()
            .map(|hitbox| hitbox.bounds.origin)
            .unwrap_or_default();
        let overlay_size = self
            .page_hitbox
            .as_ref()
            .map(|hitbox| hitbox.bounds.size)
            .unwrap_or_else(|| size(px(0.), px(0.)));

        div()
            .id(&dialog.focus)
            .track_focus(&dialog.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(hint))
            .absolute()
            .inset_0()
            .occlude()
            .cursor(CursorStyle::Crosshair)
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
                let border_width = pad(tokens::DROP_INDICATOR_HEIGHT);
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            for band in cutout_bands(bounds, area).into_iter().flatten() {
                                window.paint_quad(fill(band, cutout_fill));
                            }
                            window.paint_quad(
                                fill(area, gpui::transparent_black())
                                    .border_widths(border_width)
                                    .border_color(theme.primary)
                                    .corner_radii(px(1.)),
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .when_some(area.zip(dimensions_label), |el, (rect, label)| {
                let rel_left = (rect.left() - overlay_origin.x).max(pad(tokens::SPACE_3XL));
                let badge_height = pad(24.0);
                let gap = pad(tokens::SPACE_SM);
                let below = rect.bottom() - overlay_origin.y + gap;
                let max_top = (overlay_size.height - badge_height - gap).max(gap);
                let rel_top = if below <= max_top {
                    below
                } else {
                    (rect.top() - overlay_origin.y - badge_height - gap).max(gap)
                };
                el.child(
                    div()
                        .id("crop-live-dimensions")
                        .debug_selector(|| "crop-live-dimensions".into())
                        .message(Voice::Quiet, label.clone())
                        .absolute()
                        .left(rel_left)
                        .top(rel_top)
                        .px(pad(tokens::SPACE_3XL))
                        .py(pad(tokens::SPACE_XS))
                        .rounded(pad(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.overlay)
                        .text_color(theme.strong)
                        .text_size(pad(tokens::TEXT_SIZE_KICKER))
                        .shadow_sm()
                        .whitespace_nowrap()
                        .child(label),
                )
            })
            .into_any_element()
    }

    /// Reserve the same row throughout selection so the page cannot move under a drag.
    pub(in crate::viewport) fn crop_hint(
        &self,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Panel::Crop(crop) = &self.controls.dialog.as_ref()?.panel else {
            return None;
        };
        let Stage::Select(selection) = &crop.stage else {
            return None;
        };
        let dragging = selection.area().is_some();
        let scale = cx.global::<Settings>().active.scale();
        let pad = |value: f32| px(value * scale);
        let hint = text(cx, "toolbar.cropHint");
        let cancel = text(cx, "common.cancel");
        Some(
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .occlude()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.chrome)
                .child(
                    div()
                        .id("crop-hint")
                        .when(!dragging, |el| el.debug_selector(|| "crop-hint".into()))
                        .when(dragging, |el| el.invisible())
                        .flex()
                        .items_center()
                        .gap(pad(tokens::SPACE_3XL))
                        .max_w_full()
                        .bg(theme.chrome)
                        .text_color(theme.muted)
                        .text_size(pad(tokens::TEXT_SIZE_KICKER))
                        .px(pad(tokens::SPACE_9XL))
                        .py(pad(tokens::SPACE_SM))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().min_w_0().whitespace_normal().child(hint))
                        .child(
                            div()
                                .id("cancel-crop")
                                .flex_none()
                                .cursor_default()
                                .debug_selector(|| "cancel-crop".into())
                                .role(Role::Button)
                                .aria_label(SharedString::from(cancel.clone()))
                                .rounded(pad(tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(theme.strong_border)
                                .bg(theme.overlay)
                                .control_states(theme.raised, false)
                                .text_color(theme.text)
                                .px(pad(tokens::SPACE_3XL))
                                .py(pad(tokens::SPACE_XS))
                                .child(cancel)
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.dismiss(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{Strings, language};

    #[test]
    fn drawing_inside_a_crop_uses_physical_media_margins_in_either_direction() {
        let page = Geometry {
            media_box: PdfBox {
                x: -10.,
                y: 20.,
                width: 612.,
                height: 792.,
            },
            crop_box: None,
            rotation: 0,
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

    #[test]
    fn geometry_deserializes_crop_box_rotation_and_maps_preview_across_rotations() {
        let parsed: Geometry = serde_json::from_value(json!({
            "mediaBox": { "x": 0.0, "y": 0.0, "width": 200.0, "height": 400.0 },
            "cropBox": { "x": 20.0, "y": 40.0, "width": 100.0, "height": 200.0 },
            "rotation": 90,
            "userUnit": 2.0,
        }))
        .unwrap();
        assert_eq!(parsed.rotation, 90);
        assert!((parsed.display_aspect_ratio() - 2.0).abs() < 1e-6);

        let current = parsed.current_crop_preview().expect("cropBox preview");
        // For 90 deg: display x <- normY (40..240 / 400 = 0.1..0.6), display y <- normX (20..120 / 200 = 0.1..0.6).
        assert!((current.x - 0.1).abs() < 1e-6);
        assert!((current.y - 0.1).abs() < 1e-6);
        assert!((current.width - 0.5).abs() < 1e-6);
        assert!((current.height - 0.5).abs() < 1e-6);

        // Unrotated margins [top=80, bottom=40, left=40, right=60] in physical points (userUnit=2 -> half in PDF units).
        let unrotated = Geometry {
            rotation: 0,
            ..parsed
        };
        let preview = unrotated.margins_preview([80.0, 40.0, 40.0, 60.0]);
        assert!((preview.x - 0.1).abs() < 1e-6);
        assert!((preview.y - 0.1).abs() < 1e-6);
        assert!((preview.width - 0.75).abs() < 1e-6);
        assert!((preview.height - 0.85).abs() < 1e-6);
    }

    #[test]
    fn crop_units_convert_and_format_with_locale_decimal_separator() {
        let en = Strings::default();
        let de = Strings::new(language("de"));
        assert!((Unit::In.points_to_unit(72.0) - 1.0).abs() < 1e-9);
        assert!((Unit::Mm.points_to_unit(72.0) - 25.4).abs() < 1e-9);
        assert!((Unit::In.unit_to_points(1.5) - 108.0).abs() < 1e-9);
        assert_eq!(Unit::Mm.format_points(72.0, &en), "25.4");
        assert_eq!(Unit::Mm.format_points(72.0, &de), "25,4");
        assert_eq!(Unit::In.format_points(90.0, &de), "1,25");
        assert_eq!(Unit::Pt.step(), 1.0);
        assert_eq!(Unit::Mm.step(), 1.0);
        assert_eq!(Unit::In.step(), 0.01);
    }

    #[test]
    fn cutout_bands_partition_outer_area_around_selection_without_overlap() {
        let outer = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(200.)));
        let inner = Bounds::new(point(px(20.), px(30.)), size(px(40.), px(50.)));
        let bands: Vec<Rect> = cutout_bands(outer, inner).into_iter().flatten().collect();
        assert_eq!(bands.len(), 4);
        let band_area: f32 = bands
            .iter()
            .map(|r| f32::from(r.size.width) * f32::from(r.size.height))
            .sum();
        let expected = 100. * 200. - 40. * 50.;
        assert!((band_area - expected).abs() < 0.01);
        for band in &bands {
            assert!(band.intersect(&inner).is_empty());
        }
    }

    #[gpui::test]
    fn the_drag_readout_is_as_wide_as_the_drag_on_a_turned_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-turned", cx);
        for (page, turned) in [(0, 0), (0, 90), (90, 0), (90, 90), (180, 90)] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let doc = viewer.document.as_mut().unwrap();
                    doc.pages[0].rotation = page;
                    doc.pages_generation = doc.pages_generation.wrapping_add(1);
                    viewer.rotation = turned;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                let origin = viewer.document.as_ref().unwrap().text.placement(1);
                let origin = origin.unwrap().bounds.origin + point(px(16.), px(16.));
                let area = Bounds::new(origin, size(px(80.), px(40.)));
                let (width, height) = viewer.crop_selection_dimensions(1, area).unwrap();
                assert!((width / height - 2.0).abs() < 0.01, "{page} {turned}");
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_blur_abandons_only_the_held_rectangle(cx: &mut gpui::TestAppContext) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::{Modifiers, MouseButton::Left};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-blur", cx);
        let page = view.update_in(cx, |viewer, window, cx| {
            let target = viewer.document.as_ref().map(|doc| doc.id);
            viewer.dispatch(
                Action::Reader(Command::Crop),
                Origin::Keyboard,
                target,
                window,
                cx,
            );
            viewer.crop_bounds(1).unwrap()
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let start = page.origin + point(px(16.), px(16.));
        let end = page.origin + point(px(96.), px(116.));
        let leave = |cx: &mut gpui::VisualTestContext| {
            cx.deactivate_window();
            cx.update(|window, _| {
                assert!(!window.is_window_active());
                window.activate_window();
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        cx.simulate_mouse_down(start, Left, Modifiers::none());
        cx.simulate_mouse_move(end, Left, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("crop-live-dimensions").is_some());
        leave(cx);
        assert!(cx.debug_bounds("crop-live-dimensions").is_none());
        assert!(cx.debug_bounds("crop-hint").is_some());
        cx.simulate_mouse_up(end, Left, Modifiers::none());
        let gutter = point(page.left() - px(3.), end.y);
        cx.simulate_mouse_down(gutter, Left, Modifiers::none());
        cx.simulate_mouse_up(end, Left, Modifiers::none());
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("crop-live-dimensions").is_some(),
            "arrows work again"
        );
        leave(cx);
        assert!(
            cx.debug_bounds("crop-live-dimensions").is_some(),
            "keyboard choice stays"
        );

        // Deliver the release and loss of activation in one turn, before the
        // background geometry read can answer.
        cx.simulate_mouse_down(start, Left, Modifiers::none());
        view.update_in(cx, |viewer, window, cx| {
            viewer.crop_up(
                &MouseUpEvent {
                    position: end,
                    button: Left,
                    ..Default::default()
                },
                window,
                cx,
            );
            viewer.cancel_pointer(cx);
            let (_, crop) = viewer.crop_dialog().unwrap();
            assert!(crop.geometry_read.is_waiting());
            let Stage::Select(selection) = &crop.stage else {
                panic!("waiting for geometry")
            };
            assert_eq!(selection.area(), Some(Bounds::from_corners(start, end)));
            viewer.dismiss(window, cx);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crop_overlay_hides_hint_dims_outside_and_shows_live_dimensions_while_dragging(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
        use gpui::Modifiers;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("crop-overlay", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(
                    Action::Reader(Command::Crop),
                    Origin::Keyboard,
                    target,
                    window,
                    cx,
                );
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // The row must lie outside the entire interactive page surface, even at high zoom.
        let surface = view.read_with(cx, |viewer, _| viewer.page_hitbox.as_ref().unwrap().bounds);
        assert!(cx.debug_bounds("crop-hint").unwrap().top() >= surface.bottom());
        assert!(cx.debug_bounds("cancel-crop").is_some());
        assert!(cx.debug_bounds("crop-live-dimensions").is_none());

        // A pane narrower than the hint wraps it; the pill and Cancel stay inside.
        let wide = cx.update(|window, _| window.viewport_size());
        let one_line = cx.debug_bounds("crop-hint").unwrap().size;
        cx.simulate_resize(size(one_line.width * 0.7, wide.height));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let hint = cx.debug_bounds("crop-hint").unwrap();
        let cancel = cx.debug_bounds("cancel-crop").unwrap();
        assert!(hint.left() >= px(0.) && hint.right() <= one_line.width * 0.7);
        assert!(hint.size.height > one_line.height);
        assert!(cancel.right() <= hint.right());
        assert!(
            hint.top()
                >= view.read_with(cx, |viewer, _| viewer
                    .page_hitbox
                    .as_ref()
                    .unwrap()
                    .bounds
                    .bottom())
        );
        cx.simulate_resize(wide);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Start drag across page 1: hint hides and live dimensions pill appears.
        let page_bounds = view.read_with(cx, |viewer, _| viewer.crop_bounds(1).unwrap());
        let start = page_bounds.origin + point(px(16.), px(16.));
        let mid = page_bounds.origin + point(px(96.), px(116.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(mid, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.debug_bounds("crop-hint").is_none(),
            "hint pill should hide while dragging"
        );
        assert!(
            cx.debug_bounds("crop-live-dimensions").is_some(),
            "live dimensions pill should show while dragging"
        );

        assert_eq!(
            surface,
            view.read_with(cx, |viewer, _| viewer.page_hitbox.as_ref().unwrap().bounds)
        );
        // Escape cancels drag cleanly.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controls.dialog_kind()),
            None
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
