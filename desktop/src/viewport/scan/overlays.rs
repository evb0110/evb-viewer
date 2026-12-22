//! Scan cleanup preview overlays: content box, spread cutter, manual zones, and placement drag.

use super::super::Viewer;
use super::{
    Area, CutterDrag, Drag, Grip, PlacementDrag, Rendered, Shown, Side, ZoneDrag, ZoneKind,
    ZoneToolMode,
};
use crate::scan::{
    findings,
    job::{self, Layout},
    settings::{
        Alignment, Half, PageLayout, PageOverride, PictureZone, PictureZoneLayer, Rect, Split,
        ZonePolygon,
    },
};
use gpui::{
    Bounds, Context, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, point,
    px, size,
};
use serde_json::{Value, json};

/// One keyboard step of a content box edge, as a share of the page.
pub(super) const NUDGE: f64 = 0.005;
/// How near an edge or corner a press grips it.
pub(super) const GRIP: f32 = 8.;
/// The smallest content box a drag leaves, as a share of the page.
pub(super) const MIN_BOX: f64 = 0.02;
/// Minimum pointer travel before a press on the cleaned page becomes a placement drag.
pub(super) const PLACEMENT_DRAG_THRESHOLD: f32 = 4.0;

pub(super) const FIXED_ALIGNMENTS: [Alignment; 9] = [
    Alignment::TopLeft,
    Alignment::TopCenter,
    Alignment::TopRight,
    Alignment::CenterLeft,
    Alignment::Center,
    Alignment::CenterRight,
    Alignment::BottomLeft,
    Alignment::BottomCenter,
    Alignment::BottomRight,
];

pub(super) fn alignment_grid_pos(alignment: Alignment) -> (i32, i32) {
    match alignment {
        Alignment::TopLeft => (0, 0),
        Alignment::TopCenter => (1, 0),
        Alignment::TopRight => (2, 0),
        Alignment::CenterLeft => (0, 1),
        Alignment::Center | Alignment::Ink => (1, 1),
        Alignment::CenterRight => (2, 1),
        Alignment::BottomLeft => (0, 2),
        Alignment::BottomCenter => (1, 2),
        Alignment::BottomRight => (2, 2),
    }
}

pub(super) fn alignment_at_grid(col: i32, row: i32) -> Alignment {
    let idx = (row.clamp(0, 2) * 3 + col.clamp(0, 2)) as usize;
    FIXED_ALIGNMENTS[idx]
}

pub(super) fn alignment_from_normalized(nx: f64, ny: f64) -> Alignment {
    let col = if nx < 1.0 / 3.0 {
        0
    } else if nx < 2.0 / 3.0 {
        1
    } else {
        2
    };
    let row = if ny < 1.0 / 3.0 {
        0
    } else if ny < 2.0 / 3.0 {
        1
    } else {
        2
    };
    alignment_at_grid(col, row)
}

pub(super) fn nudge_alignment(current: Alignment, dx: i32, dy: i32) -> Alignment {
    let (col, row) = alignment_grid_pos(current);
    alignment_at_grid(col + dx, row + dy)
}

pub(super) fn alignment_anchor_point(alignment: Alignment) -> Option<(f32, f32)> {
    if alignment == Alignment::Ink {
        return None;
    }
    let (col, row) = alignment_grid_pos(alignment);
    let coords = [0.15_f32, 0.5_f32, 0.85_f32];
    Some((coords[col as usize], coords[row as usize]))
}

pub(super) fn clamp_split_x(x: f64) -> f64 {
    ((x.clamp(findings::MANUAL_SPLIT_MIN, findings::MANUAL_SPLIT_MAX)) * 1000.0).round() / 1000.0
}

pub(super) fn zone_layer_key(layer: PictureZoneLayer) -> &'static str {
    match layer {
        PictureZoneLayer::Painter2 => "scanCleanup.zones.advanced.layers.painter2",
        PictureZoneLayer::Eraser1 => "scanCleanup.zones.advanced.layers.eraser1",
        PictureZoneLayer::Eraser3 => "scanCleanup.zones.advanced.layers.eraser3",
    }
}

pub(super) fn zone_bounds_from_drag(start: (f64, f64), now: (f64, f64)) -> Area {
    let x0 = start.0.min(now.0).clamp(0.0, 1.0);
    let y0 = start.1.min(now.1).clamp(0.0, 1.0);
    let x1 = start.0.max(now.0).clamp(0.0, 1.0);
    let y1 = start.1.max(now.1).clamp(0.0, 1.0);
    Area {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

impl Area {
    pub(super) fn side(&self, side: Side) -> f64 {
        match side {
            Side::Left => self.x,
            Side::Top => self.y,
            Side::Right => self.x + self.w,
            Side::Bottom => self.y + self.h,
        }
    }

    /// Intersects `self` with `within`, clamping to a valid box inside `within` that is never wider
    /// or taller than `within`.
    pub(super) fn clamped_to(self, within: Area) -> Area {
        let right_max = within.x + within.w;
        let bottom_max = within.y + within.h;
        let x0 = self.x.clamp(within.x, right_max);
        let y0 = self.y.clamp(within.y, bottom_max);
        let x1 = (self.x + self.w).clamp(within.x, right_max);
        let y1 = (self.y + self.h).clamp(within.y, bottom_max);
        let min_w = MIN_BOX.min(within.w.max(0.0));
        let min_h = MIN_BOX.min(within.h.max(0.0));
        let (x, w) = if x1 - x0 >= min_w {
            (x0, x1 - x0)
        } else {
            let x = x0.min((right_max - min_w).max(within.x));
            (x, min_w)
        };
        let (y, h) = if y1 - y0 >= min_h {
            (y0, y1 - y0)
        } else {
            let y = y0.min((bottom_max - min_h).max(within.y));
            (y, min_h)
        };
        Area { x, y, w, h }
    }

    /// Moves one side to `to`, kept inside `within` and at least `MIN_BOX` from the opposite side.
    pub(super) fn with_side(self, side: Side, to: f64, within: Area) -> Area {
        let area = self.clamped_to(within);
        let (mut l, mut t, mut r, mut b) = (area.x, area.y, area.x + area.w, area.y + area.h);
        match side {
            Side::Left => l = to.clamp(within.x, (r - MIN_BOX).max(within.x)),
            Side::Top => t = to.clamp(within.y, (b - MIN_BOX).max(within.y)),
            Side::Right => {
                r = to.clamp((l + MIN_BOX).min(within.x + within.w), within.x + within.w)
            }
            Side::Bottom => {
                b = to.clamp((t + MIN_BOX).min(within.y + within.h), within.y + within.h)
            }
        }
        Area {
            x: l,
            y: t,
            w: (r - l).max(0.0),
            h: (b - t).max(0.0),
        }
    }

    pub(super) fn moved(self, dx: f64, dy: f64, within: Area) -> Area {
        let area = self.clamped_to(within);
        let max_x = (within.x + within.w - area.w).max(within.x);
        let max_y = (within.y + within.h - area.h).max(within.y);
        Area {
            x: (area.x + dx).clamp(within.x, max_x),
            y: (area.y + dy).clamp(within.y, max_y),
            ..area
        }
    }
}

impl Viewer {
    /// Normalized X position of the spread cutter on the turned page, if this page has a cut (PR-S07).
    pub(super) fn scan_cutter_x(
        &self,
        shown: Option<&Rendered>,
        own: &PageOverride,
        record: Option<&job::PageRecord>,
    ) -> Option<f64> {
        if let Some(drag) = &self.scan.cutter_drag {
            return Some(drag.now_x);
        }
        if let Some(split) = own
            .manual_split
            .filter(|s| shown.is_none_or(|sh| s.rotation_degrees == sh.rotation))
        {
            return Some(clamp_split_x(split.x_normalized));
        }
        let spread_like = matches!(
            own.layout_override,
            PageLayout::Spread | PageLayout::KeepLeft | PageLayout::KeepRight
        ) || shown.is_some_and(|sh| sh.outputs.len() >= 2)
            || record.is_some_and(|r| r.layout == Layout::Spread || r.cut.is_some());
        if !spread_like {
            return None;
        }
        record
            .filter(|r| shown.is_none_or(|sh| r.rotation == sh.rotation))
            .and_then(|r| r.cut)
            .or_else(|| {
                shown.and_then(|sh| {
                    sh.outputs
                        .iter()
                        .find(|o| o.half == Half::Right)
                        .map(|o| o.region.x)
                })
            })
            .or(Some(0.5))
            .map(clamp_split_x)
    }

    /// The content box of `output` as the reader sees it: the one being dragged, the manual one, or the
    /// measured one. None while the preview shows the page on another turn.
    pub(super) fn scan_box(
        &self,
        shown: &Rendered,
        output: &Shown,
        page: &crate::scan::settings::PageOverride,
    ) -> Option<Area> {
        if page.rotation_degrees != shown.rotation {
            return None;
        }
        if let Some(drag) = &self.scan.drag
            && drag.half == output.half
        {
            return Some(drag.now);
        }
        let placed = |rect: &Rect| {
            Area {
                x: output.region.x + rect.x_normalized,
                y: output.region.y + rect.y_normalized,
                w: rect.width_normalized,
                h: rect.height_normalized,
            }
            .clamped_to(output.region)
        };
        let measured = self
            .scan
            .measured
            .as_ref()
            .filter(|(rotation, _)| *rotation == shown.rotation)
            .and_then(|(_, boxes)| boxes.get(output.half));
        match page.manual_content_boxes.get(output.half) {
            Some(rect) if rect.rotation_degrees == shown.rotation => Some(placed(rect)),
            // A preview rendered with a manual box reports that box; the records keep the measured one.
            _ => measured
                .map(placed)
                .or_else(|| output.content.map(|area| area.clamped_to(output.region))),
        }
    }

    /// Writes `area` as the manual box of `half` on the shown page.
    pub(super) fn scan_commit_box(&mut self, half: Half, area: Area, cx: &mut Context<Self>) {
        let Some(shown) = self.scan_current_preview() else {
            return;
        };
        let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
            return;
        };
        let rect = Rect {
            rotation_degrees: shown.rotation,
            x_normalized: area.x - output.region.x,
            y_normalized: area.y - output.region.y,
            width_normalized: area.w,
            height_normalized: area.h,
        }
        .clamped();
        let page = self.scan.page;
        self.record(json!({"event": "scan-crop", "page": page, "half": half.id(),
            "box": [rect.x_normalized, rect.y_normalized, rect.width_normalized, rect.height_normalized]}));
        self.scan_edit(
            |options| options.edit_page(page, |p| p.manual_content_boxes.set(half, Some(rect))),
            cx,
        );
    }

    /// Screen bounds of `area` on the painted original.
    pub(super) fn scan_screen(&self, area: Area) -> Option<Bounds<Pixels>> {
        let image = self.scan.image?;
        let (x, y) = (f32::from(image.origin.x), f32::from(image.origin.y));
        let (w, h) = (f32::from(image.size.width), f32::from(image.size.height));
        Some(Bounds::new(
            point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
            size(px(area.w as f32 * w), px(area.h as f32 * h)),
        ))
    }

    /// Notes where the original and its boxes were painted, for the pointer and for the log.
    pub(super) fn scan_painted(
        &mut self,
        image: Option<Bounds<Pixels>>,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        self.scan.image = image;
        let rect = |b: Bounds<Pixels>| {
            [b.origin.x, b.origin.y, b.size.width, b.size.height].map(|v| f64::from(f32::from(v)))
        };
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let boxes: Vec<Value> = self
            .scan_current_preview()
            .map(|shown| {
                shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let area = self.scan_box(shown, output, &page)?;
                        Some(json!({"half": output.half.id(),
                            "manual": page.manual_content_boxes.get(output.half).is_some(),
                            "rect": rect(self.scan_screen(area)?),
                            "normalized": [area.x, area.y, area.w, area.h]}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let line = json!({"event": "scan-layout", "page": self.scan.page,
            "image": image.map(rect), "boxes": boxes, "scaleFactor": scale,
            "dragging": self.scan.drag.is_some()});
        let text = line.to_string();
        if text != self.scan.logged {
            self.scan.logged = text;
            self.record(line);
        }
    }

    pub(super) fn scan_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let p = event.position;
        if let Some(image) = self.scan.image {
            let (ix, iy) = (f32::from(image.origin.x), f32::from(image.origin.y));
            let (iw, ih) = (
                f32::from(image.size.width).max(1.0),
                f32::from(image.size.height).max(1.0),
            );
            let inside_image = p.x >= image.origin.x
                && p.x <= image.origin.x + image.size.width
                && p.y >= image.origin.y
                && p.y <= image.origin.y + image.size.height;
            // PR-S08: draw a new manual picture or fill zone when zone-edit mode is active.
            if !options.preserve_original_quality
                && self.scan.zone_mode != ZoneToolMode::Off
                && inside_image
            {
                let nx = f64::from(((f32::from(p.x) - ix) / iw).clamp(0.0, 1.0));
                let ny = f64::from(((f32::from(p.y) - iy) / ih).clamp(0.0, 1.0));
                let kind = match self.scan.zone_mode {
                    ZoneToolMode::Picture => ZoneKind::Picture,
                    ZoneToolMode::Fill => ZoneKind::Fill,
                    ZoneToolMode::Off => unreachable!(),
                };
                self.scan.zone_drag = Some(ZoneDrag {
                    kind,
                    start: (nx, ny),
                    now: (nx, ny),
                    rotation: page.rotation_degrees,
                });
                self.record(json!({"event": "scan-zone-start", "kind": format!("{kind:?}")}));
                cx.notify();
                return;
            }
            // PR-S07: grip the spread cutter line before content boxes.
            let record = self.shared().and_then(|shared| {
                let doc = shared.read(cx);
                doc.scan
                    .current(doc.generation)
                    .and_then(|r| r.page(self.scan.page))
                    .cloned()
            });
            if let Some(cut_x) =
                self.scan_cutter_x(self.scan_current_preview(), &page, record.as_ref())
            {
                let cut_screen_x = px(ix + cut_x as f32 * iw);
                if (f32::from(p.x) - f32::from(cut_screen_x)).abs() <= GRIP
                    && p.y >= image.origin.y - px(GRIP)
                    && p.y <= image.origin.y + image.size.height + px(GRIP)
                {
                    let rotation = self
                        .scan_current_preview()
                        .map_or(page.rotation_degrees, |sh| sh.rotation);
                    self.scan.cutter_drag = Some(CutterDrag {
                        start_x: cut_x,
                        now_x: cut_x,
                        rotation,
                    });
                    self.record(json!({"event": "scan-cutter-start", "x": cut_x}));
                    cx.notify();
                    return;
                }
            }
        }
        let mut hit = None;
        for output in self
            .scan_current_preview()
            .map_or(&[][..], |s| &s.outputs[..])
        {
            let shown = self.scan_current_preview().expect("iterating its outputs");
            let Some(area) = self.scan_box(shown, output, &page) else {
                continue;
            };
            let Some(b) = self.scan_screen(area) else {
                continue;
            };
            let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= GRIP;
            let (l, t, r, bt) = (
                b.origin.x,
                b.origin.y,
                b.origin.x + b.size.width,
                b.origin.y + b.size.height,
            );
            let inside_x = p.x >= l - px(GRIP) && p.x <= r + px(GRIP);
            let inside_y = p.y >= t - px(GRIP) && p.y <= bt + px(GRIP);
            if !inside_x || !inside_y {
                continue;
            }
            let horizontal = if near(p.x, l) {
                Some(Side::Left)
            } else if near(p.x, r) {
                Some(Side::Right)
            } else {
                None
            };
            let vertical = if near(p.y, t) {
                Some(Side::Top)
            } else if near(p.y, bt) {
                Some(Side::Bottom)
            } else {
                None
            };
            let grip = match (horizontal, vertical) {
                (Some(h), Some(v)) => Grip::Corner(h, v),
                (Some(side), None) | (None, Some(side)) => Grip::Side(side),
                (None, None) => Grip::Move,
            };
            hit = Some((output.half, grip, area));
            break;
        }
        let Some((half, grip, area)) = hit else {
            return;
        };
        self.scan.drag = Some(Drag {
            half,
            grip,
            start: p,
            from: area,
            now: area,
        });
        self.record(json!({"event": "scan-crop-start", "half": half.id(),
            "grip": format!("{grip:?}")}));
        cx.notify();
    }

    pub(super) fn scan_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(image) = self.scan.image else {
            return;
        };
        let (ix, iy) = (f32::from(image.origin.x), f32::from(image.origin.y));
        let (iw, ih) = (
            f32::from(image.size.width).max(1.0),
            f32::from(image.size.height).max(1.0),
        );
        if let Some(zone_drag) = &mut self.scan.zone_drag {
            zone_drag.now = (
                f64::from(((f32::from(event.position.x) - ix) / iw).clamp(0.0, 1.0)),
                f64::from(((f32::from(event.position.y) - iy) / ih).clamp(0.0, 1.0)),
            );
            cx.notify();
            return;
        }
        if let Some(cutter) = &mut self.scan.cutter_drag {
            let nx = f64::from((f32::from(event.position.x) - ix) / iw);
            cutter.now_x = clamp_split_x(nx);
            cx.notify();
            return;
        }
        let Some(drag) = &self.scan.drag else {
            return;
        };
        let Some(region) = self.scan_current_preview().and_then(|shown| {
            shown
                .outputs
                .iter()
                .find(|o| o.half == drag.half)
                .map(|o| o.region)
        }) else {
            return;
        };
        let dx =
            f64::from(f32::from(event.position.x - drag.start.x) / f32::from(image.size.width));
        let dy =
            f64::from(f32::from(event.position.y - drag.start.y) / f32::from(image.size.height));
        let from = drag.from;
        let now = match drag.grip {
            Grip::Move => from.moved(dx, dy, region),
            Grip::Side(side) => {
                let d = if matches!(side, Side::Left | Side::Right) {
                    dx
                } else {
                    dy
                };
                from.with_side(side, from.side(side) + d, region)
            }
            Grip::Corner(h, v) => {
                from.with_side(h, from.side(h) + dx, region)
                    .with_side(v, from.side(v) + dy, region)
            }
        };
        if let Some(drag) = &mut self.scan.drag {
            drag.now = now;
        }
        cx.notify();
    }

    pub(super) fn scan_release(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(zone_drag) = self.scan.zone_drag.take() {
            let area = zone_bounds_from_drag(zone_drag.start, zone_drag.now);
            if area.w >= MIN_BOX && area.h >= MIN_BOX {
                let poly =
                    ZonePolygon::rectangle(area.x, area.y, area.w, area.h, zone_drag.rotation);
                let page = self.scan.page;
                let layer = self.scan.zone_layer;
                let mut new_sel = None;
                self.scan_edit(
                    |o| {
                        o.edit_page(page, |p| match zone_drag.kind {
                            ZoneKind::Picture => {
                                p.manual_zones.picture.push(PictureZone {
                                    polygon: poly.clone(),
                                    layer,
                                });
                                new_sel =
                                    Some((ZoneKind::Picture, p.manual_zones.picture.len() - 1));
                            }
                            ZoneKind::Fill => {
                                p.manual_zones.fill.push(poly.clone());
                                new_sel = Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                            }
                        })
                    },
                    cx,
                );
                self.scan.selected_zone = new_sel;
                self.record(json!({"event": "scan-zone-added", "page": page, "kind": format!("{:?}", zone_drag.kind)}));
            }
            cx.notify();
            return;
        }
        if let Some(cutter) = self.scan.cutter_drag.take() {
            if (cutter.now_x - cutter.start_x).abs() > 1e-6 {
                let page = self.scan.page;
                self.scan_edit(
                    |o| {
                        o.edit_page(page, |p| {
                            p.manual_split = Some(Split {
                                x_normalized: cutter.now_x,
                                rotation_degrees: cutter.rotation,
                            });
                        })
                    },
                    cx,
                );
                self.record(json!({"event": "scan-cutter", "page": page, "x": cutter.now_x}));
            }
            cx.notify();
            return;
        }
        let Some(drag) = self.scan.drag.take() else {
            return;
        };
        if drag.now != drag.from {
            self.scan_commit_box(drag.half, drag.now, cx);
        }
        cx.notify();
    }

    pub(super) fn scan_output_painted(&mut self, half: Half, bounds: Bounds<Pixels>) {
        if let Some(entry) = self.scan.output_bounds.iter_mut().find(|(h, _)| *h == half) {
            entry.1 = bounds;
        } else {
            self.scan.output_bounds.push((half, bounds));
        }
    }

    pub(super) fn scan_placement_press(
        &mut self,
        half: Half,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.scan.active_placement = Some(half);
        let Some((_, bounds)) = self
            .scan
            .output_bounds
            .iter()
            .copied()
            .find(|(h, _)| *h == half)
        else {
            cx.notify();
            return;
        };
        let options = self.scan_options(cx);
        let from = options
            .page(self.scan.page)
            .placement_overrides
            .get(half)
            .copied();
        let hover = from.unwrap_or(options.page_alignment);
        self.scan.placement_drag = Some(PlacementDrag {
            half,
            bounds,
            start: event.position,
            from,
            hover,
            moved: false,
        });
        self.record(
            json!({"event": "scan-placement-start", "page": self.scan.page, "half": half.id()}),
        );
        cx.notify();
    }

    pub(super) fn scan_placement_at(
        &self,
        bounds: Bounds<Pixels>,
        pos: Point<Pixels>,
    ) -> Alignment {
        let w = f32::from(bounds.size.width).max(1.0);
        let h = f32::from(bounds.size.height).max(1.0);
        let nx = f64::from((f32::from(pos.x - bounds.origin.x) / w).clamp(0.0, 1.0));
        let ny = f64::from((f32::from(pos.y - bounds.origin.y) / h).clamp(0.0, 1.0));
        alignment_from_normalized(nx, ny)
    }

    pub(super) fn scan_placement_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((bounds, start, already_moved)) = self
            .scan
            .placement_drag
            .as_ref()
            .map(|d| (d.bounds, d.start, d.moved))
        else {
            return;
        };
        let moved = already_moved
            || f32::from(event.position.x - start.x).hypot(f32::from(event.position.y - start.y))
                >= PLACEMENT_DRAG_THRESHOLD;
        if !moved {
            return;
        }
        let hover = self.scan_placement_at(bounds, event.position);
        if let Some(drag) = &mut self.scan.placement_drag
            && (!drag.moved || drag.hover != hover)
        {
            drag.moved = true;
            drag.hover = hover;
            cx.notify();
        }
    }

    pub(super) fn scan_placement_release(
        &mut self,
        _: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.scan.placement_drag.take() else {
            return;
        };
        if drag.moved && drag.from != Some(drag.hover) {
            let page = self.scan.page;
            self.scan_edit(
                |o| {
                    o.edit_page(page, |p| {
                        p.placement_overrides.set(drag.half, Some(drag.hover))
                    })
                },
                cx,
            );
            self.record(json!({"event": "scan-placement", "page": page, "half": drag.half.id(), "alignment": drag.hover}));
        }
        cx.notify();
    }
}
