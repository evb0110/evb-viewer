//! Keyboard handles over the scan preview (`ContentBoxOverlay.vue`, `CutterOverlay.vue`,
//! `ZoneEditorOverlay.vue`, `PlacementOverlay.vue`): one focusable, named button for each thing the
//! pointer can drag. Arrow keys move the focused one by 1%, with Shift by 5%, through the same
//! commit the pointer uses. The painted handles stay the only picture of them.

use super::super::Viewer;
use super::{
    Area, Grip, Rendered, Side, ZoneCorner, ZoneKind,
    controls::half_key,
    overlays::{clamp_split_x, cleaned_content_bounds},
    preview::ordered_cleaned_outputs,
};
use crate::{
    ocr::session::fill,
    scan::settings::{Half, Options, PageOverride},
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui,
};
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, Pixels, Point, Role, SharedString, Subscription,
    Toggled, Window, canvas, div, point, prelude::*, px,
};

const STEP: f64 = 0.01;
const COARSE_STEP: f64 = 0.05;

const ZONE_CORNERS: [(ZoneCorner, &str); 4] = [
    (ZoneCorner::TopLeft, "scanCleanup.zones.corners.nw"),
    (ZoneCorner::TopRight, "scanCleanup.zones.corners.ne"),
    (ZoneCorner::BottomRight, "scanCleanup.zones.corners.se"),
    (ZoneCorner::BottomLeft, "scanCleanup.zones.corners.sw"),
];

const BOX_GRIPS: [(Grip, &str); 8] = [
    (
        Grip::Corner(Side::Left, Side::Top),
        "scanCleanup.preview.resizeDirections.nw",
    ),
    (
        Grip::Side(Side::Top),
        "scanCleanup.preview.resizeDirections.n",
    ),
    (
        Grip::Corner(Side::Right, Side::Top),
        "scanCleanup.preview.resizeDirections.ne",
    ),
    (
        Grip::Side(Side::Right),
        "scanCleanup.preview.resizeDirections.e",
    ),
    (
        Grip::Corner(Side::Right, Side::Bottom),
        "scanCleanup.preview.resizeDirections.se",
    ),
    (
        Grip::Side(Side::Bottom),
        "scanCleanup.preview.resizeDirections.s",
    ),
    (
        Grip::Corner(Side::Left, Side::Bottom),
        "scanCleanup.preview.resizeDirections.sw",
    ),
    (
        Grip::Side(Side::Left),
        "scanCleanup.preview.resizeDirections.w",
    ),
];

/// What a handle edits on the shown page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Target {
    Zone(ZoneKind, usize),
    /// A corner of the selected zone.
    ZoneCorner(ZoneCorner),
    Cutter,
    ContentBox(Half, Grip),
    Placement(Half),
}

/// Where a handle stands: on which painted sheet, and where on it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// All of an area.
    Over(usize, Area),
    /// A grip of an area.
    At(usize, Area, Grip),
    /// Halfway down the line at this share of the sheet's width.
    Line(f64),
    /// Halfway down the gap between the two sheets of a spread, which moves with their widths.
    Gap([f32; 2]),
}

impl Place {
    fn bounds(self, sheets: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
        let center = match self {
            Self::Over(sheet, area) => {
                return Some(cleaned_content_bounds(*sheets.get(sheet)?, area));
            }
            Self::At(sheet, area, grip) => {
                grip_point(cleaned_content_bounds(*sheets.get(sheet)?, area), grip)
            }
            Self::Line(x) => {
                let sheet = sheets.first()?;
                point(sheet.left() + sheet.size.width * x as f32, sheet.center().y)
            }
            Self::Gap(_) => {
                let [left, right] = sheets else {
                    return None;
                };
                point(
                    (left.right() + right.left()) * 0.5,
                    left.union(right).center().y,
                )
            }
        };
        Some(ui::handle::catch_bounds(center))
    }
}

fn grip_point(area: Bounds<Pixels>, grip: Grip) -> Point<Pixels> {
    let mut at = area.center();
    let mut pull = |side| match side {
        Side::Left => at.x = area.left(),
        Side::Top => at.y = area.top(),
        Side::Right => at.x = area.right(),
        Side::Bottom => at.y = area.bottom(),
    };
    match grip {
        Grip::Move => {}
        Grip::Side(side) => pull(side),
        Grip::Corner(horizontal, vertical) => {
            pull(horizontal);
            pull(vertical);
        }
    }
    at
}

pub(super) struct Handle {
    target: Target,
    place: Place,
    focus: FocusHandle,
    _pick: Subscription,
    just_added: bool,
}

#[cfg(test)]
impl Handle {
    pub(super) fn is_placement(&self) -> bool {
        matches!(self.target, Target::Placement(_))
    }

    pub(super) fn is_box(&self) -> bool {
        matches!(self.target, Target::ContentBox(..))
    }
}

fn label(target: Target, strings: &Strings) -> String {
    match target {
        Target::Zone(kind, index) => fill(
            strings.text("scanCleanup.zones.zoneLabel"),
            &[
                ("number", (index + 1).to_string()),
                (
                    "kind",
                    strings
                        .text(match kind {
                            ZoneKind::Picture => "scanCleanup.zones.picture",
                            ZoneKind::Fill => "scanCleanup.zones.fill",
                        })
                        .to_owned(),
                ),
            ],
        ),
        Target::ZoneCorner(corner) => {
            let direction = ZONE_CORNERS
                .iter()
                .find(|(at, _)| *at == corner)
                .map_or("", |(_, key)| strings.text(key));
            fill(
                strings.text("scanCleanup.zones.resizeHandle"),
                &[("direction", direction.to_owned())],
            )
        }
        Target::Cutter => strings.text("scanCleanup.preview.cutter").to_owned(),
        Target::ContentBox(half, grip) => {
            let direction = BOX_GRIPS
                .iter()
                .find(|(at, _)| *at == grip)
                .map_or("", |(_, key)| strings.text(key));
            fill(
                strings.text("scanCleanup.preview.resizeContent"),
                &[
                    ("half", strings.text(half_key(half)).to_owned()),
                    ("direction", direction.to_owned()),
                ],
            )
        }
        Target::Placement(half) => fill(
            strings.text("scanCleanup.preview.placement"),
            &[("half", strings.text(half_key(half)).to_owned())],
        ),
    }
}

/// The rectangle of a zone drawn at the page's current turn.
fn zone_area(page: &PageOverride, kind: ZoneKind, index: usize) -> Option<Area> {
    let polygon = match kind {
        ZoneKind::Picture => &page.manual_zones.picture.get(index)?.polygon,
        ZoneKind::Fill => page.manual_zones.fill.get(index)?,
    };
    if polygon.rotation_degrees != page.rotation_degrees {
        return None;
    }
    let (x, y, w, h) = polygon.bounds()?;
    Some(Area { x, y, w, h })
}

impl Viewer {
    /// The handles the shown preview offers, in Tab order.
    fn scan_handle_places(&self, cx: &App) -> Vec<(Target, Place)> {
        let mut places = Vec::new();
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let held = self.scan_stage_held(cx);
        let Some(shown) = self
            .scan_current_preview(cx)
            .filter(|_| !held && self.scan_geometry_matches(&page, cx))
            .filter(|_| !self.scan_awaits_detection(cx))
        else {
            return places;
        };
        if self.scan_showing_original(&options) {
            self.scan_original_places(shown, &options, &page, cx, &mut places);
        } else if !page.excluded {
            let outputs = ordered_cleaned_outputs(
                &shown.outputs,
                self.scan_display_order(options.reading_order, cx),
            );
            for (sheet, output) in outputs.iter().enumerate() {
                if options.match_page_size {
                    places.push((
                        Target::Placement(output.half),
                        Place::Over(sheet, Area::PAGE),
                    ));
                }
            }
            if let [left, right] = outputs[..] {
                let widths = [left, right].map(|output| output.canvas_size.0);
                places.push((Target::Cutter, Place::Gap(widths)));
            }
        }
        places
    }

    fn scan_original_places(
        &self,
        shown: &Rendered,
        options: &Options,
        page: &PageOverride,
        cx: &App,
        places: &mut Vec<(Target, Place)>,
    ) {
        if self.scan_original_boxes_shown(options) {
            for output in &shown.outputs {
                if let Some(area) = self.scan_box(shown, output, page) {
                    places.extend(BOX_GRIPS.map(|(grip, _)| {
                        (
                            Target::ContentBox(output.half, grip),
                            Place::At(0, area, grip),
                        )
                    }));
                }
            }
        }
        if let Some(x) = self.scan_cutter_x(Some(shown), page, self.scan_page_record(cx).as_ref()) {
            places.push((Target::Cutter, Place::Line(x)));
        }
        if !self.scan.zone_editing || options.preserve_original_quality {
            return;
        }
        let zones = (0..page.manual_zones.picture.len())
            .map(|index| (ZoneKind::Picture, index))
            .chain((0..page.manual_zones.fill.len()).map(|index| (ZoneKind::Fill, index)));
        let selected = self.scan_selected_zone(cx);
        for (kind, index) in zones {
            let Some(area) = zone_area(page, kind, index) else {
                continue;
            };
            places.push((Target::Zone(kind, index), Place::Over(0, area)));
            if selected == Some((kind, index)) {
                places.extend(ZONE_CORNERS.map(|(corner, _)| {
                    (
                        Target::ZoneCorner(corner),
                        Place::At(0, area, corner.grip()),
                    )
                }));
            }
        }
    }

    /// Brings the handles in line with the shown preview. The keyboard goes to the workspace when
    /// the handle that had it is gone.
    pub(super) fn scan_sync_handles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.scan_options(cx).match_page_size {
            self.scan.active_placement = None;
            self.scan.placement_drag = None;
        }
        if self.scan.selected_zone.is_some() && self.scan_selected_zone(cx).is_none() {
            self.scan.selected_zone = None;
            self.scan.zone_drag = None;
            if matches!(
                self.scan_focused_handle(window),
                Some(Target::Zone(..) | Target::ZoneCorner(_))
            ) {
                self.scan_focus_workspace(window, cx);
            }
        }
        for handle in &mut self.scan.handles {
            handle.just_added &= handle.focus.is_focused(window);
        }
        let places = self.scan_handle_places(cx);
        // Also when a new preview moves it, some frames after the key.
        if window.last_input_was_keyboard()
            && let Some(focused) = self
                .scan
                .handles
                .iter()
                .find(|h| h.focus.is_focused(window))
            && places
                .iter()
                .any(|(target, place)| *target == focused.target && *place != focused.place)
        {
            let target = focused.target;
            // Its sheet is painted by the frame being drawn.
            cx.defer_in(window, move |viewer, _, cx| {
                viewer.scan_show_handle(target, cx)
            });
        }
        let mut old = std::mem::take(&mut self.scan.handles);
        self.scan.handles = places
            .into_iter()
            .map(|(target, place)| {
                if let Some(at) = old.iter().position(|handle| handle.target == target) {
                    return Handle {
                        place,
                        ..old.swap_remove(at)
                    };
                }
                let focus = cx.focus_handle().tab_stop(true);
                // Focus listeners run while the frame is drawn, when a view cannot ask for the next.
                let pick = cx.on_focus(&focus, window, move |_, window, cx| {
                    cx.defer_in(window, move |viewer, _, cx| {
                        viewer.scan_pick_handle(target, cx)
                    });
                });
                Handle {
                    target,
                    place,
                    focus,
                    _pick: pick,
                    just_added: false,
                }
            })
            .collect();
        if old.iter().any(|handle| handle.focus.is_focused(window)) {
            self.scan_focus_workspace(window, cx);
        }
    }

    fn scan_focus_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan.active_placement = None;
        if let Some(focus) = self.scan.focus.clone() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Reaching a zone selects it, and reaching a page shows its placement anchors. A zoomed
    /// preview scrolls to the handle.
    fn scan_pick_handle(&mut self, target: Target, cx: &mut Context<Self>) {
        self.scan.active_placement = match target {
            Target::Placement(half) => Some(half),
            _ => None,
        };
        if let Target::Zone(kind, index) = target {
            self.scan_select_zone(kind, index, cx);
        }
        self.scan_show_handle(target, cx);
        cx.notify();
    }

    /// Scrolls a zoomed preview to a handle, where the last frame painted its sheet.
    fn scan_show_handle(&mut self, target: Target, cx: &mut Context<Self>) {
        let sheets: Vec<_> = if self.scan_showing_original(&self.scan_options(cx)) {
            self.scan.image.into_iter().collect()
        } else {
            let painted = &self.scan.output_bounds;
            painted.iter().map(|(_, sheet)| *sheet).collect()
        };
        let handle = self.scan.handles.iter().find(|h| h.target == target);
        if let Some(bounds) = handle.and_then(|handle| handle.place.bounds(&sheets)) {
            self.scan_pan_into_view(bounds, cx);
        }
    }

    pub(super) fn scan_focused_handle(&self, window: &Window) -> Option<Target> {
        self.scan
            .handles
            .iter()
            .find(|handle| handle.focus.is_focused(window))
            .map(|handle| handle.target)
    }

    /// Whether the keyboard is on the divider of the spread, so its handle shows.
    pub(super) fn scan_cutter_handle_focused(&self, window: &Window) -> bool {
        self.scan_focused_handle(window) == Some(Target::Cutter)
    }

    /// Whether the keyboard is on a handle of this content box, so its grips show.
    pub(super) fn scan_box_handle_focused(&self, half: Half, window: &Window) -> bool {
        matches!(self.scan_focused_handle(window), Some(Target::ContentBox(at, _)) if at == half)
    }

    pub(super) fn scan_new_zone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = match self.scan.zone_mode {
            super::ZoneToolMode::Picture => ZoneKind::Picture,
            super::ZoneToolMode::Fill => ZoneKind::Fill,
            super::ZoneToolMode::Off => return,
        };
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        if self.scan_stage_held(cx)
            || self.scan_awaits_detection(cx)
            || !self.scan_geometry_matches(&page, cx)
            || self.scan_dragging()
        {
            return;
        }
        let (Some(image), Some(stage)) = (self.scan.image, self.scan.preview_ui.stage_bounds)
        else {
            return;
        };
        let visible = image.intersect(&stage);
        if visible.is_empty() {
            return;
        }
        let axis = |start: Pixels, length: Pixels, center: Pixels, span: Pixels| {
            let width = (f64::from(span / length) * 0.25).max(super::overlays::MIN_BOX);
            (
                (f64::from((center - start) / length) - width / 2.).clamp(0., 1. - width),
                width,
            )
        };
        let size = visible.size;
        let center = visible.center();
        let (x, w) = axis(image.left(), image.size.width, center.x, size.width);
        let (y, h) = axis(image.top(), image.size.height, center.y, size.height);
        let Some(index) = self.scan_add_zone(kind, Area { x, y, w, h }, page.rotation_degrees, cx)
        else {
            return;
        };
        self.scan_sync_handles(window, cx);
        if let Some(handle) = self
            .scan
            .handles
            .iter_mut()
            .find(|h| h.target == Target::Zone(kind, index))
        {
            handle.just_added = true;
            window.focus(&handle.focus, cx);
        }
    }

    /// The keys of the focused handle. Returns whether it took the key.
    pub(super) fn scan_handle_key(
        &mut self,
        key: &str,
        coarse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.scan_focused_handle(window) else {
            return false;
        };
        if self.scan_stage_held(cx)
            || !self.scan_geometry_matches(&self.scan_options(cx).page(self.scan.page), cx)
        {
            return false;
        }
        let fresh = self
            .scan
            .handles
            .iter_mut()
            .find(|h| h.target == target)
            .is_some_and(|h| std::mem::take(&mut h.just_added));
        let step = if coarse { COARSE_STEP } else { STEP };
        let (dx, dy) = match key {
            "left" => (-step, 0.0),
            "right" => (step, 0.0),
            "up" => (0.0, -step),
            "down" => (0.0, step),
            "delete" | "backspace"
                if matches!(target, Target::Zone(..) | Target::ZoneCorner(_)) =>
            {
                self.scan_delete_zone(cx);
                self.scan_focus_workspace(window, cx);
                return true;
            }
            "escape" => {
                if fresh {
                    self.scan_delete_zone(cx);
                }
                self.scan_focus_workspace(window, cx);
                return true;
            }
            _ => return false,
        };
        match target {
            // The workspace's own placement keys move it, by the anchors.
            Target::Placement(_) => return false,
            Target::Zone(kind, index) => self.scan_nudge_zone(kind, index, Grip::Move, dx, dy, cx),
            Target::ZoneCorner(corner) => {
                if let Some((kind, index)) = self.scan_selected_zone(cx) {
                    self.scan_nudge_zone(kind, index, corner.grip(), dx, dy, cx);
                }
            }
            Target::Cutter => self.scan_nudge_cutter(dx, cx),
            Target::ContentBox(half, grip) => self.scan_nudge_box(half, grip, dx, dy, cx),
        }
        true
    }

    fn scan_nudge_zone(
        &mut self,
        kind: ZoneKind,
        index: usize,
        grip: Grip,
        dx: f64,
        dy: f64,
        cx: &mut Context<Self>,
    ) {
        let page = self.scan_options(cx).page(self.scan.page);
        let Some(from) = zone_area(&page, kind, index) else {
            return;
        };
        let to = from.dragged(grip, dx, dy, Area::PAGE);
        if to != from {
            self.scan_commit_zone(kind, index, to, page.rotation_degrees, cx);
        }
    }

    fn scan_nudge_cutter(&mut self, dx: f64, cx: &mut Context<Self>) {
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let record = self.scan_page_record(cx);
        let Some(from) = self.scan_cutter_x(self.scan_current_preview(cx), &page, record.as_ref())
        else {
            return;
        };
        let sign = if self.scan_showing_original(&options) {
            1.0
        } else {
            self.scan_cleaned_cutter_sign(cx)
        };
        let to = clamp_split_x(from + sign * dx);
        if to != from {
            self.scan_commit_cutter(to, page.rotation_degrees, cx);
        }
    }

    /// One step is a share of the shorter side of the sheet the box lies on, so it is as long down
    /// as across.
    fn scan_nudge_box(&mut self, half: Half, grip: Grip, dx: f64, dy: f64, cx: &mut Context<Self>) {
        let page = self.scan_options(cx).page(self.scan.page);
        let Some((from, region, turned)) = self.scan_current_preview(cx).and_then(|shown| {
            let output = shown.outputs.iter().find(|output| output.half == half)?;
            Some((
                self.scan_box(shown, output, &page)?,
                output.region,
                shown.turned,
            ))
        }) else {
            return;
        };
        let (width, height) = (f64::from(turned.0).max(1.0), f64::from(turned.1).max(1.0));
        let shorter = (region.w * width).min(region.h * height);
        let to = from.dragged(grip, dx * shorter / width, dy * shorter / height, region);
        if to != from {
            self.scan_commit_box(half, to, cx);
        }
    }

    /// The handles as elements over the painted preview. `sheets` gives the painted sheets for the
    /// stage's bounds, from the same arithmetic that paints them.
    pub(super) fn scan_handle_layer(
        &self,
        theme: Theme,
        sheets: impl FnOnce(Bounds<Pixels>) -> Vec<Bounds<Pixels>> + 'static,
        cx: &App,
    ) -> AnyElement {
        let strings = &cx.global::<Settings>().active.strings;
        let selected = self.scan_selected_zone(cx);
        let handles: Vec<_> = self
            .scan
            .handles
            .iter()
            .map(|handle| {
                let element = div()
                    .id(SharedString::from(format!(
                        "scan-handle-{:?}",
                        handle.target
                    )))
                    .role(Role::Button)
                    .aria_label(label(handle.target, strings))
                    .when(handle.just_added, |el| {
                        el.aria_description(strings.text("scanCleanup.zones.added").to_owned())
                    })
                    .when(handle.target == Target::Cutter, |el| {
                        el.aria_description(
                            strings.text("scanCleanup.preview.cutterHint").to_owned(),
                        )
                    })
                    .when_some(
                        match handle.target {
                            Target::Zone(kind, index) => Some(selected == Some((kind, index))),
                            _ => None,
                        },
                        |el, pressed| {
                            el.aria_toggled(if pressed {
                                Toggled::True
                            } else {
                                Toggled::False
                            })
                        },
                    )
                    .track_focus(&handle.focus)
                    .rounded(px(ui::handle::RADIUS))
                    .focus_visible(move |style| style.border_2().border_color(theme.primary));
                (handle.place, element)
            })
            .collect();
        canvas(
            move |stage, window, cx| {
                let sheets = sheets(stage);
                let mut layer = div()
                    .relative()
                    .w(stage.size.width)
                    .h(stage.size.height)
                    .children(handles.into_iter().filter_map(|(place, element)| {
                        let at = place.bounds(&sheets)?;
                        Some(
                            element
                                .absolute()
                                .left(at.left() - stage.left())
                                .top(at.top() - stage.top())
                                .w(at.size.width)
                                .h(at.size.height),
                        )
                    }))
                    .into_any_element();
                layer.prepaint_as_root(stage.origin, stage.size.into(), window, cx);
                layer
            },
            |_, mut layer, window, cx| layer.paint(window, cx),
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}
