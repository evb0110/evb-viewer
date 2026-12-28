//! Scan cleanup preview overlays: content box, spread cutter, manual zones, and placement drag.

use super::super::Viewer;
use super::{
    Area, CutterDrag, Drag, Grip, PlacementDrag, Rendered, Shown, Side, ZoneCorner, ZoneDrag,
    ZoneDragMode, ZoneKind, ZoneToolMode, preview::PREVIEW_ZOOM_FIT,
};
use crate::scan::{
    findings,
    job::{self, Layout},
    settings::{
        Alignment, Half, Margins, Options, PageLayout, PageOverride, PictureZone, PictureZoneLayer,
        ReadingOrder, Rect, Split, ZonePolygon,
    },
};
use crate::ui;
use gpui::{
    App, BorderStyle, Bounds, Context, Corners, CursorStyle, Edges, Hitbox, Hsla, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, fill as fill_quad, point, px, quad, rgba,
    size,
};
use serde_json::{Value, json};

/// How near an edge or corner a press grips it.
pub(super) const GRIP: f32 = ui::handle::CATCH_RADIUS;
/// How near the spread divider a press grips it.
const SEAM_GRIP: f32 = 12.;
/// The smallest content box a drag leaves, as a share of the page.
pub(super) const MIN_BOX: f64 = 0.02;
/// Minimum pointer travel before a press on the cleaned page or spread divider becomes a drag.
pub(super) const PLACEMENT_DRAG_THRESHOLD: f32 = 4.0;
pub(super) const CUTTER_DRAG_THRESHOLD: f32 = 4.0;

/// Screen geometry of the vertical spread divider, shared by painting, hit testing, and drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CutterLine {
    pub(super) x: Pixels,
    pub(super) top: Pixels,
    pub(super) bottom: Pixels,
    /// Horizontal span used to convert drag pixels into normalized split deltas.
    pub(super) span_left: Pixels,
    pub(super) span_width: Pixels,
}

impl CutterLine {
    /// Returns the vertical segment clamped inside `stage`, or `None` if outside `stage`.
    pub(super) fn clipped_to(self, stage: Bounds<Pixels>) -> Option<(Pixels, Pixels)> {
        let top = self.top.max(stage.top());
        let bottom = self.bottom.min(stage.bottom());
        (bottom > top).then_some((top, bottom))
    }

    /// Divider geometry on the Original sheet (`fitted`) at normalized `cut_x`, exactly as high
    /// as the sheet.
    pub(super) fn for_original(fitted: Bounds<Pixels>, cut_x: f64) -> Option<Self> {
        let w = f32::from(fitted.size.width);
        let h = f32::from(fitted.size.height);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        Some(Self {
            x: fitted.origin.x + px(cut_x as f32 * w),
            top: fitted.top(),
            bottom: fitted.bottom(),
            span_left: fitted.left(),
            span_width: fitted.size.width,
        })
    }

    /// Divider geometry standing in the gap between the two Cleaned sheets (`left`, `right`),
    /// exactly as high as the sheets.
    pub(super) fn for_cleaned_spread(
        left: Bounds<Pixels>,
        right: Bounds<Pixels>,
        drag_offset: Option<f32>,
    ) -> Option<Self> {
        let union = left.union(&right);
        let w = f32::from(union.size.width);
        let h = f32::from(union.size.height);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let rest_x = (f32::from(left.right()) + f32::from(right.left())) * 0.5;
        let x = match drag_offset {
            Some(offset) => {
                (rest_x + offset * w).clamp(f32::from(union.left()), f32::from(union.right()))
            }
            None => rest_x,
        };
        Some(Self {
            x: px(x),
            top: union.top(),
            bottom: union.bottom(),
            span_left: union.left(),
            span_width: union.size.width,
        })
    }

    /// Hit-tests `pos` against the divider line as painted inside `stage`.
    pub(super) fn hit_test(self, stage: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
        let Some((top, bottom)) = self.clipped_to(stage) else {
            return false;
        };
        (f32::from(pos.x) - f32::from(self.x)).abs() <= SEAM_GRIP && pos.y >= top && pos.y <= bottom
    }
}

/// How the divider of a spread is drawn.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CutterState {
    pub(super) dragging: bool,
    /// The keyboard is on it.
    pub(super) focused: bool,
    /// Only a hairline while nothing is on it, for a view that shows the result.
    pub(super) quiet: bool,
}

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

/// Styled content box overlay passed from `preview.rs` to `paint_original_overlays`.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxOverlay {
    pub(super) region: Area,
    pub(super) area: Area,
    pub(super) manual: bool,
    pub(super) dragging: bool,
    pub(super) focused: bool,
}

/// Styled manual zone overlay passed from `preview.rs` to `paint_original_overlays`.
#[derive(Clone, Copy, Debug)]
pub(super) struct ZoneOverlay {
    pub(super) area: Area,
    pub(super) kind: ZoneKind,
    pub(super) is_eraser: bool,
    pub(super) selected: bool,
    pub(super) draft: bool,
}

/// Resolved theme colors for painting preview paper frames and overlays.
#[derive(Clone, Copy, Debug)]
pub(super) struct OverlayColors {
    pub(super) primary: Hsla,
    pub(super) info: Hsla,
    pub(super) warning: Hsla,
    pub(super) chrome: Hsla,
    pub(super) page: Hsla,
}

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

/// Computes the live rectangle of an active zone drag (drawing, moving, or corner-resizing).
pub(super) fn zone_drag_area(drag: &ZoneDrag) -> Area {
    let unit = Area::PAGE;
    match drag.mode {
        ZoneDragMode::Draw => zone_bounds_from_drag(drag.start, drag.now),
        ZoneDragMode::Move { original, .. } => {
            original.moved(drag.now.0 - drag.start.0, drag.now.1 - drag.start.1, unit)
        }
        ZoneDragMode::Resize {
            corner, original, ..
        } => original.dragged(
            corner.grip(),
            drag.now.0 - drag.start.0,
            drag.now.1 - drag.start.1,
            unit,
        ),
    }
}

fn paint_rect_outline(window: &mut Window, bounds: Bounds<Pixels>, thickness: f32, color: Hsla) {
    let t = px(thickness);
    if bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
        return;
    }
    for edge in [
        Bounds::new(bounds.origin, size(bounds.size.width, t)),
        Bounds::new(
            point(bounds.origin.x, bounds.origin.y + bounds.size.height - t),
            size(bounds.size.width, t),
        ),
        Bounds::new(bounds.origin, size(t, bounds.size.height)),
        Bounds::new(
            point(bounds.origin.x + bounds.size.width - t, bounds.origin.y),
            size(t, bounds.size.height),
        ),
    ] {
        window.paint_quad(fill_quad(edge, color));
    }
}

fn paint_dashed_rect_outline(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    thickness: f32,
    dash: f32,
    gap: f32,
    color: Hsla,
) {
    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let step = (dash + gap).max(1.0);
    let mut dx = 0.0_f32;
    while dx < w {
        let seg = dash.min(w - dx);
        window.paint_quad(fill_quad(
            Bounds::new(point(px(ox + dx), px(oy)), size(px(seg), px(thickness))),
            color,
        ));
        window.paint_quad(fill_quad(
            Bounds::new(
                point(px(ox + dx), px(oy + h - thickness)),
                size(px(seg), px(thickness)),
            ),
            color,
        ));
        dx += step;
    }
    let mut dy = 0.0_f32;
    while dy < h {
        let seg = dash.min(h - dy);
        window.paint_quad(fill_quad(
            Bounds::new(point(px(ox), px(oy + dy)), size(px(thickness), px(seg))),
            color,
        ));
        window.paint_quad(fill_quad(
            Bounds::new(
                point(px(ox + w - thickness), px(oy + dy)),
                size(px(thickness), px(seg)),
            ),
            color,
        ));
        dy += step;
    }
}

/// Paints Stable-styled overlays onto the Original preview canvas: optional dimmed scrim and
/// content box handles (lossless mode or active box drag), Stable's solid vertical spread cutter
/// with centered 6-dot grab pill, and manual picture/fill zone rectangles.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_original_overlays(
    window: &mut Window,
    cx: &App,
    over: &Stage,
    fitted: Bounds<Pixels>,
    boxes: Option<&[BoxOverlay]>,
    cutter: Option<(f64, CutterState)>,
    zones: &[ZoneOverlay],
    colors: OverlayColors,
) {
    let (x, y) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
    let (w, h) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let to_bounds = |area: Area| {
        Bounds::new(
            point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
            size(px(area.w as f32 * w), px(area.h as f32 * h)),
        )
    };

    // Paper is white in both themes, so what is drawn on it does not follow the theme.
    let on_paper: Hsla = rgba(ui::tokens::LIGHT.primary).into();
    if let Some(boxes) = boxes {
        // 1. Dimmed scrim outside each content box within its half region.
        let scrim: Hsla = rgba(0x17181638).into();
        for item in boxes {
            let reg = item.region;
            let bx = item.area;
            let reg_r = reg.x + reg.w;
            let reg_b = reg.y + reg.h;
            let bx_r = (bx.x + bx.w).clamp(reg.x, reg_r);
            let bx_b = (bx.y + bx.h).clamp(reg.y, reg_b);
            let bx_l = bx.x.clamp(reg.x, reg_r);
            let bx_t = bx.y.clamp(reg.y, reg_b);
            let strips = [
                // Top strip across full region width
                Area {
                    x: reg.x,
                    y: reg.y,
                    w: reg.w,
                    h: (bx_t - reg.y).max(0.0),
                },
                // Bottom strip across full region width
                Area {
                    x: reg.x,
                    y: bx_b,
                    w: reg.w,
                    h: (reg_b - bx_b).max(0.0),
                },
                // Left strip beside box
                Area {
                    x: reg.x,
                    y: bx_t,
                    w: (bx_l - reg.x).max(0.0),
                    h: (bx_b - bx_t).max(0.0),
                },
                // Right strip beside box
                Area {
                    x: bx_r,
                    y: bx_t,
                    w: (reg_r - bx_r).max(0.0),
                    h: (bx_b - bx_t).max(0.0),
                },
            ];
            for strip in strips {
                if strip.w > 1e-4 && strip.h > 1e-4 {
                    window.paint_quad(fill_quad(to_bounds(strip), scrim));
                }
            }
        }

        for item in boxes {
            let stroke = if item.manual || item.dragging {
                on_paper
            } else {
                on_paper.opacity(0.72)
            };
            paint_crop_outline(
                window,
                over,
                to_bounds(item.area),
                to_bounds(item.region),
                stroke,
                item.dragging || item.focused,
            );
        }
    }

    // 3. Vertical spread cutter line and centered grab pill (`CutterOverlay.vue`).
    if let Some((cut_x, state)) = cutter
        && let Some(line) = CutterLine::for_original(fitted, cut_x)
    {
        paint_spread_cutter(window, cx, over, line, state, colors);
    }

    // 4. Manual picture & fill zone rectangles (`ZoneEditorOverlay.vue`).
    let mouse = pointer_over(over, window.mouse_position(), window);
    for zone in zones {
        let b = to_bounds(zone.area);
        let accent = if zone.kind == ZoneKind::Fill || zone.is_eraser {
            colors.warning
        } else {
            colors.info
        };
        let fill_alpha = if zone.selected || zone.draft {
            0.22
        } else {
            0.14
        };
        window.paint_quad(fill_quad(b, accent.opacity(fill_alpha)));
        let stroke_w = if zone.selected || zone.draft {
            2.5
        } else {
            2.0
        };
        if zone.draft {
            paint_dashed_rect_outline(window, b, stroke_w, 6.0, 4.0, accent);
        } else {
            paint_rect_outline(window, b, stroke_w, accent);
        }
        if !over.held && zone.selected && !zone.draft {
            let (bl, bt) = (b.left(), b.top());
            let (br, bb) = (b.right(), b.bottom());
            let corners = [
                (point(bl, bt), (-1.0_f32, -1.0_f32)),
                (point(br, bt), (1.0, -1.0)),
                (point(br, bb), (1.0, 1.0)),
                (point(bl, bb), (-1.0, 1.0)),
            ];
            let hovered_corner = corners
                .iter()
                .position(|(pt, _)| mouse.is_some_and(|mouse| ui::handle::hits(*pt, mouse)));
            for (index, (pt, (dx, dy))) in corners.iter().enumerate() {
                let hovered = hovered_corner == Some(index);
                ui::handle::paint(window, *pt, on_paper, hovered);
                if hovered {
                    window.set_cursor_style(ui::handle::resize_cursor(*dx, *dy), &over.hitbox);
                }
            }
            let watch: Vec<Point<Pixels>> = corners.iter().map(|(pt, _)| *pt).collect();
            let over = over.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase.capture() {
                    let next = pointer_over(&over, event.position, window)
                        .and_then(|at| watch.iter().position(|pt| ui::handle::hits(*pt, at)));
                    if next != hovered_corner {
                        window.refresh();
                    }
                }
            });
        }
    }
}

/// Screen bounds of `canvas_content` on the painted Cleaned sheet `fitted`, shared by painting
/// and handle hit testing.
pub(super) fn cleaned_content_bounds(
    fitted: Bounds<Pixels>,
    canvas_content: Area,
) -> Bounds<Pixels> {
    let (ox, oy) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    if fw <= 0.0 || fh <= 0.0 {
        return Bounds::new(fitted.origin, size(px(0.0), px(0.0)));
    }
    let left = (ox + canvas_content.x.clamp(0.0, 1.0) as f32 * fw).clamp(ox, ox + fw);
    let top = (oy + canvas_content.y.clamp(0.0, 1.0) as f32 * fh).clamp(oy, oy + fh);
    let right = (ox + (canvas_content.x + canvas_content.w).clamp(0.0, 1.0) as f32 * fw)
        .clamp(left, ox + fw);
    let bottom = (oy + (canvas_content.y + canvas_content.h).clamp(0.0, 1.0) as f32 * fh)
        .clamp(top, oy + fh);
    Bounds::new(
        point(px(left), px(top)),
        size(px(right - left), px(bottom - top)),
    )
}

/// The preview area under the overlays. A held stage offers no grips: its tools wait.
#[derive(Clone)]
pub(super) struct Stage {
    pub hitbox: Hitbox,
    pub held: bool,
}

/// `position` while nothing covers the preview there, so a menu above it keeps its own pointer.
fn pointer_over(over: &Stage, position: Point<Pixels>, window: &Window) -> Option<Point<Pixels>> {
    (!over.held && over.hitbox.is_hovered(window)).then_some(position)
}

/// How near the pointer comes to an edge of a content box before its grips show.
const GRIPS_REACH: f32 = ui::handle::CATCH;

fn crop_grips_visible(bounds: Bounds<Pixels>, mouse: Option<Point<Pixels>>, active: bool) -> bool {
    let reach = px(GRIPS_REACH);
    active
        || mouse.is_some_and(|mouse| {
            bounds.dilate(reach).contains(&mouse) && !bounds.dilate(-reach).contains(&mouse)
        })
}

/// Where the grips of the box painted at `bounds` stand.
fn grip_points(bounds: Bounds<Pixels>) -> [(Grip, Point<Pixels>); 8] {
    let (left, top, right, bottom) = (bounds.left(), bounds.top(), bounds.right(), bounds.bottom());
    let middle = bounds.center();
    use Side::{Bottom, Left, Right, Top};
    [
        (Grip::Corner(Left, Top), point(left, top)),
        (Grip::Side(Top), point(middle.x, top)),
        (Grip::Corner(Right, Top), point(right, top)),
        (Grip::Side(Right), point(right, middle.y)),
        (Grip::Corner(Right, Bottom), point(right, bottom)),
        (Grip::Side(Bottom), point(middle.x, bottom)),
        (Grip::Corner(Left, Bottom), point(left, bottom)),
        (Grip::Side(Left), point(left, middle.y)),
    ]
}

/// The edge or corner of the box painted at `bounds` that a press at `at` grips.
fn grip_at(bounds: Bounds<Pixels>, at: Point<Pixels>) -> Option<Grip> {
    if !bounds.dilate(px(GRIP)).contains(&at) {
        return None;
    }
    let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= GRIP;
    let one_of = |at, low: (Pixels, Side), high: (Pixels, Side)| {
        [low, high]
            .into_iter()
            .find(|(edge, _)| near(at, *edge))
            .map(|(_, side)| side)
    };
    let across = one_of(
        at.x,
        (bounds.left(), Side::Left),
        (bounds.right(), Side::Right),
    );
    let down = one_of(
        at.y,
        (bounds.top(), Side::Top),
        (bounds.bottom(), Side::Bottom),
    );
    match (across, down) {
        (Some(h), Some(v)) => Some(Grip::Corner(h, v)),
        (Some(side), None) | (None, Some(side)) => Some(Grip::Side(side)),
        (None, None) => None,
    }
}

fn grip_cursor(grip: Grip) -> CursorStyle {
    let along = |side| match side {
        Side::Left | Side::Top => -1.0,
        Side::Right | Side::Bottom => 1.0,
    };
    match grip {
        Grip::Move => CursorStyle::Arrow,
        Grip::Side(Side::Left | Side::Right) => ui::handle::resize_cursor(1.0, 0.0),
        Grip::Side(_) => ui::handle::resize_cursor(0.0, 1.0),
        Grip::Corner(h, v) => ui::handle::resize_cursor(along(h), along(v)),
    }
}

/// Whether the whole square of a grip at `center` lies on `sheet`. One that does not would look
/// like a notch in the edge of the paper or in the cut, so it is not drawn; its edge still grips.
fn grip_fits(sheet: Bounds<Pixels>, center: Point<Pixels>) -> bool {
    let grip = ui::handle::bounds(center);
    grip.left() >= sheet.left()
        && grip.top() >= sheet.top()
        && grip.right() <= sheet.right()
        && grip.bottom() <= sheet.bottom()
}

/// The outline always shows what is kept. Only the grips wait for the pointer. `sheet` is the
/// half of the page the box belongs to. `active` keeps the grips shown.
fn paint_crop_outline(
    window: &mut Window,
    over: &Stage,
    bounds: Bounds<Pixels>,
    sheet: Bounds<Pixels>,
    stroke: Hsla,
    active: bool,
) {
    if bounds.size.width < px(4.0) || bounds.size.height < px(4.0) {
        return;
    }
    let active = active && !over.held;
    let feedback = move |mouse: Option<Point<Pixels>>| {
        (
            crop_grips_visible(bounds, mouse, active),
            mouse.and_then(|mouse| grip_at(bounds, mouse)),
        )
    };
    let now = feedback(pointer_over(over, window.mouse_position(), window));
    let (show_grips, hovered) = now;
    paint_rect_outline(window, bounds, 1.0, stroke);
    if show_grips {
        let sheet = sheet.intersect(&window.content_mask().bounds);
        for (grip, center) in grip_points(bounds) {
            if grip_fits(sheet, center) {
                ui::handle::paint(window, center, stroke, hovered == Some(grip));
            }
        }
    }
    if let Some(grip) = hovered {
        window.set_cursor_style(grip_cursor(grip), &over.hitbox);
    }
    let over = over.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
        if phase.capture() && feedback(pointer_over(&over, event.position, window)) != now {
            window.refresh();
        }
    });
}

/// Paints the vertical spread cutter line and centered 6-dot grab pill for `line`, using the same
/// rest/active colours as `ui::Sash`, clamped strictly within `stage` (`CutterOverlay.vue`).
/// A quiet divider is a hairline until the pointer, a drag or the keyboard is on it.
pub(super) fn paint_spread_cutter(
    window: &mut Window,
    cx: &App,
    over: &Stage,
    line: CutterLine,
    state: CutterState,
    colors: OverlayColors,
) {
    let stage = over.hitbox.bounds;
    let Some((y_top, y_bottom)) = line.clipped_to(stage) else {
        return;
    };
    let line_h = f32::from(y_bottom - y_top);
    if line_h <= 0.0 {
        return;
    }
    let CutterState {
        dragging,
        focused,
        quiet,
    } = state;
    let hit =
        move |mouse: Option<Point<Pixels>>| mouse.is_some_and(|mouse| line.hit_test(stage, mouse));
    let hovered = hit(pointer_over(over, window.mouse_position(), window));
    let lit = dragging || focused || hovered;
    let plain = (quiet || over.held) && !lit;
    let cursor = ui::handle::resize_cursor(1.0, 0.0);
    if dragging {
        window.set_window_cursor_style(cursor);
    } else {
        if hovered {
            window.set_cursor_style(cursor, &over.hitbox);
        }
        let over = over.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase.capture() && hit(pointer_over(&over, event.position, window)) != hovered {
                window.refresh();
            }
        });
    }
    let (border, primary) = ui::Sash::line_colors(cx);
    let line_color = if lit { primary } else { border };
    let sf = window.scale_factor();
    let hairline = window.pixel_snap(px(ui::Sash::GAP)).max(px(1.0 / sf));
    let seam_x = window.pixel_snap(line.x);
    let line_w = if lit {
        hairline + hairline + hairline
    } else {
        hairline
    };
    let line_x = if lit { seam_x - hairline } else { seam_x };

    // Contrast halo behind the line (`box-shadow: 0 0 0 1px var(--app-bg)`).
    if !plain {
        window.paint_quad(fill_quad(
            Bounds::new(
                point(line_x - hairline, y_top),
                size(line_w + hairline + hairline, px(line_h)),
            ),
            colors.chrome.opacity(0.85),
        ));
    }
    window.paint_quad(fill_quad(
        Bounds::new(point(line_x, y_top), size(line_w, px(line_h))),
        line_color,
    ));
    if plain {
        return;
    }

    // Centered rounded grab pill (`24px x 17px`, 6-dot grip, matching CutterOverlay.vue).
    let pill_w = 24.0_f32;
    let pill_h = 17.0_f32;
    let seam_f = f32::from(seam_x);
    let cy_f = f32::from(line.top + (line.bottom - line.top) * 0.5);
    let pill_x = seam_f - pill_w * 0.5;
    let pill_y = cy_f - pill_h * 0.5;
    window.paint_quad(quad(
        Bounds::new(point(px(pill_x), px(pill_y)), size(px(pill_w), px(pill_h))),
        Corners::all(px(5.0)),
        colors.chrome,
        Edges::all(px(1.5)),
        line_color,
        BorderStyle::Solid,
    ));
    for row in 0..3 {
        for col in 0..2 {
            let dot_x = seam_f - 3.0 + col as f32 * 4.0;
            let dot_y = cy_f - 5.0 + row as f32 * 4.0;
            window.paint_quad(
                fill_quad(
                    Bounds::new(point(px(dot_x), px(dot_y)), size(px(2.0), px(2.0))),
                    line_color,
                )
                .corner_radii(px(1.0)),
            );
        }
    }
}

/// Paints Stable-styled overlays onto a Cleaned output canvas: optional amber margin boundary
/// guide and 3x3 placement snap anchor dots (only when placement drag or focus is active).
/// Applied margins are measured in the pre-render crop grid for an intrinsic
/// canvas, and in the final placement grid for a matched canvas.
#[derive(Clone, Copy, Debug)]
pub(in crate::viewport) struct MarginGeometry {
    matched: bool,
    applied: [f64; 4],
    per_mm: Option<(f64, f64)>,
    requested_mm: Option<Margins>,
}

impl MarginGeometry {
    pub(super) fn from_metadata(
        m: &Value,
        p: job::PreviewPlacement,
        old: Option<Margins>,
        matched_default: bool,
    ) -> Option<Self> {
        use super::super::unit::Unit;
        let positive = |v: &Value| v.as_f64().filter(|n| n.is_finite() && *n > 0.0);
        let matched = m["uniformCanvas"].as_bool().unwrap_or(matched_default);
        let (w, h) = if matched {
            (p.canvas_width, p.canvas_height)
        } else {
            (
                positive(&m["cropRect"]["widthPx"]).unwrap_or(p.canvas_width),
                positive(&m["cropRect"]["heightPx"]).unwrap_or(p.canvas_height),
            )
        };
        // renderDpi is the final raster DPI, not the pre-render crop grid DPI.
        let raster_points = positive(&m["renderDpi"])
            .map(|dpi| (p.canvas_width * 72.0 / dpi, p.canvas_height * 72.0 / dpi));
        let points = if matched {
            positive(&m["matchedCanvasTargetWidthPoints"])
                .zip(positive(&m["matchedCanvasTargetHeightPoints"]))
                .or(raster_points)
        } else {
            raster_points
        };
        let per_mm = points.map(|(a, b)| {
            (
                Unit::Mm.unit_to_points(1.0) / a,
                Unit::Mm.unit_to_points(1.0) / b,
            )
        });
        let a = &m["appliedMargins"];
        let [l, t, r, b] = ["leftPx", "topPx", "rightPx", "bottomPx"]
            .map(|k| a[k].as_f64().filter(|x| x.is_finite() && *x >= 0.0));
        let applied = match (l, t, r, b) {
            (Some(l), Some(t), Some(r), Some(b)) => [l / w, t / h, r / w, b / h],
            _ => Self::requested(old?, per_mm?),
        };
        Some(Self {
            matched,
            applied,
            per_mm,
            requested_mm: old,
        })
    }

    fn requested(m: Margins, (x, y): (f64, f64)) -> [f64; 4] {
        [m.left_mm * x, m.top_mm * y, m.right_mm * x, m.bottom_mm * y]
    }

    pub(super) fn guide(
        self,
        raster: Area,
        fold: (f64, f64),
        current: Margins,
        fresh: bool,
    ) -> (Area, Area) {
        fn clipped(l: f64, t: f64, r: f64, b: f64) -> Area {
            let l = l.clamp(0.0, 1.0);
            let t = t.clamp(0.0, 1.0);
            let r = r.clamp(l, 1.0);
            let b = b.clamp(t, 1.0);
            Area {
                x: l,
                y: t,
                w: r - l,
                h: b - t,
            }
        }
        let [l, t, r, b] = self.applied;
        let inner = if self.matched {
            clipped(
                raster.x + raster.w * fold.0,
                raster.y,
                raster.x + raster.w * (1.0 - fold.1),
                raster.y + raster.h,
            )
        } else {
            clipped(l, t, 1.0 - r, 1.0 - b)
        };
        // Keep the actual received geometry for unrelated edits, and use the
        // new resolved request while the old preview is still visible.
        let fresh = fresh || self.requested_mm == Some(current);
        let [l, t, r, b] = if fresh {
            self.applied
        } else {
            self.per_mm
                .map_or(self.applied, |s| Self::requested(current, s))
        };
        let paper = Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
        if !self.matched {
            if fresh {
                return (inner, paper);
            }
            // A held stepper retains the old image, but the requested paper
            // size changes. Show the prospective band on the fitted sheet.
            let w = (inner.w + l + r).max(f64::EPSILON);
            let h = (inner.h + t + b).max(f64::EPSILON);
            return (clipped(l / w, t / h, 1.0 - r / w, 1.0 - b / h), paper);
        }
        let (left, top, right, bottom) = (
            inner.x - l,
            inner.y - t,
            inner.x + inner.w + r,
            inner.y + inner.h + b,
        );
        if fresh {
            return (inner, clipped(left, top, right, bottom));
        }
        // Project a prospective expanded matched canvas into the retained
        // paper while the engine prepares its new placement.
        let x = left.min(0.0);
        let y = top.min(0.0);
        let w = right.max(1.0) - x;
        let h = bottom.max(1.0) - y;
        let project = |l: f64, t: f64, r: f64, b: f64| {
            clipped((l - x) / w, (t - y) / h, (r - x) / w, (b - y) / h)
        };
        (
            project(inner.x, inner.y, inner.x + inner.w, inner.y + inner.h),
            project(left, top, right, bottom),
        )
    }
}

pub(super) fn paint_cleaned_overlays(
    window: &mut Window,
    fitted: Bounds<Pixels>,
    margin_guide: Option<(Area, Area)>,
    show_placement_anchors: bool,
    active_alignment: Alignment,
    colors: OverlayColors,
) {
    let (ox, oy) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    if fw <= 0.0 || fh <= 0.0 {
        return;
    }

    if let Some((inner, outer)) = margin_guide {
        let inner = cleaned_content_bounds(fitted, inner);
        let outer = cleaned_content_bounds(fitted, outer);
        for (l, t, r, b) in [
            (outer.left(), outer.top(), outer.right(), inner.top()),
            (outer.left(), inner.bottom(), outer.right(), outer.bottom()),
            (outer.left(), inner.top(), inner.left(), inner.bottom()),
            (inner.right(), inner.top(), outer.right(), inner.bottom()),
        ] {
            if r > l && b > t {
                window.paint_quad(fill_quad(
                    Bounds::new(point(l, t), size(r - l, b - t)),
                    colors.warning.opacity(0.10),
                ));
            }
        }
        if outer.size.width >= px(4.0) && outer.size.height >= px(4.0) {
            paint_dashed_rect_outline(window, outer, 1.0, 5.0, 3.0, colors.warning);
        }
    }

    if show_placement_anchors {
        for anchor in FIXED_ALIGNMENTS {
            if let Some((ax, ay)) = alignment_anchor_point(anchor) {
                let cx_f = ox + ax * fw;
                let cy_f = oy + ay * fh;
                let nearest = anchor == active_alignment;
                if nearest {
                    window.paint_quad(fill_quad(
                        Bounds::new(
                            point(px(cx_f - 5.5), px(cy_f - 5.5)),
                            size(px(11.0), px(11.0)),
                        ),
                        colors.page,
                    ));
                    window.paint_quad(fill_quad(
                        Bounds::new(
                            point(px(cx_f - 4.0), px(cy_f - 4.0)),
                            size(px(8.0), px(8.0)),
                        ),
                        colors.primary,
                    ));
                } else {
                    window.paint_quad(fill_quad(
                        Bounds::new(
                            point(px(cx_f - 3.5), px(cy_f - 3.5)),
                            size(px(7.0), px(7.0)),
                        ),
                        colors.primary.opacity(0.65),
                    ));
                    window.paint_quad(fill_quad(
                        Bounds::new(
                            point(px(cx_f - 2.0), px(cy_f - 2.0)),
                            size(px(4.0), px(4.0)),
                        ),
                        colors.chrome,
                    ));
                }
            }
        }
    }
}

impl ZoneCorner {
    pub(super) fn grip(self) -> Grip {
        match self {
            Self::TopLeft => Grip::Corner(Side::Left, Side::Top),
            Self::TopRight => Grip::Corner(Side::Right, Side::Top),
            Self::BottomRight => Grip::Corner(Side::Right, Side::Bottom),
            Self::BottomLeft => Grip::Corner(Side::Left, Side::Bottom),
        }
    }
}

impl Area {
    /// The whole page.
    pub(super) const PAGE: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    /// The box after its `grip` moved by `(dx, dy)`, by pointer or by key.
    pub(super) fn dragged(self, grip: Grip, dx: f64, dy: f64, within: Area) -> Area {
        match grip {
            Grip::Move => self.moved(dx, dy, within),
            Grip::Side(side) => {
                let d = if matches!(side, Side::Left | Side::Right) {
                    dx
                } else {
                    dy
                };
                self.with_side(side, self.side(side) + d, within)
            }
            Grip::Corner(h, v) => {
                self.with_side(h, self.side(h) + dx, within)
                    .with_side(v, self.side(v) + dy, within)
            }
        }
    }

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
    /// The detection record of the shown page.
    pub(super) fn scan_page_record(&self, cx: &App) -> Option<job::PageRecord> {
        self.scan_preview_records(cx)?.page(self.scan.page).cloned()
    }

    fn scan_zone_at(&self, kind: ZoneKind, index: usize, cx: &App) -> Option<super::SelectedZone> {
        let document = self.shared()?.read(cx);
        let page = self.scan.page;
        let options = &document.scan.options;
        let zones = &options
            .page_overrides
            .get(&page)
            .unwrap_or(&options.page_override_defaults)
            .manual_zones;
        let (polygon, layer) = match kind {
            ZoneKind::Picture => {
                let zone = zones.picture.get(index)?;
                (zone.polygon.clone(), Some(zone.layer))
            }
            ZoneKind::Fill => (zones.fill.get(index)?.clone(), None),
        };
        Some(super::SelectedZone {
            page,
            generation: document.generation,
            revision: document.scan.prefs_dirty,
            kind,
            index,
            polygon,
            layer,
        })
    }

    pub(super) fn scan_selected_zone(&self, cx: &App) -> Option<(ZoneKind, usize)> {
        let selected = self.scan.selected_zone.as_ref()?;
        let current = self.scan_zone_at(selected.kind, selected.index, cx)?;
        (&current == selected).then_some((selected.kind, selected.index))
    }

    pub(super) fn scan_select_zone(
        &mut self,
        kind: ZoneKind,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        self.scan.selected_zone = self.scan_zone_at(kind, index, cx);
        if let Some(layer) = self.scan.selected_zone.as_ref().and_then(|zone| zone.layer) {
            self.scan.zone_layer = layer;
        }
        cx.notify();
    }

    /// Writes `area` as the rectangle of a zone the shown page already has.
    pub(super) fn scan_commit_zone(
        &mut self,
        kind: ZoneKind,
        index: usize,
        area: Area,
        rotation: u16,
        cx: &mut Context<Self>,
    ) {
        if self.scan_selected_zone(cx) != Some((kind, index)) {
            return;
        }
        let polygon = ZonePolygon::rectangle(area.x, area.y, area.w, area.h, rotation);
        let page = self.scan.page;
        self.scan_edit(
            |o| {
                o.edit_page(page, |p| {
                    let slot = match kind {
                        ZoneKind::Picture => p
                            .manual_zones
                            .picture
                            .get_mut(index)
                            .map(|zone| &mut zone.polygon),
                        ZoneKind::Fill => p.manual_zones.fill.get_mut(index),
                    };
                    if let Some(slot) = slot {
                        *slot = polygon.clone();
                    }
                })
            },
            cx,
        );
        self.scan_select_zone(kind, index, cx);
        self.record(json!({"event": "scan-zone-updated", "page": page, "kind": format!("{kind:?}"), "index": index}));
    }

    pub(super) fn scan_delete_zone(&mut self, cx: &mut Context<Self>) {
        let Some((kind, index)) = self.scan_selected_zone(cx) else {
            return;
        };
        self.scan.selected_zone = None;
        let page = self.scan.page;
        self.scan_edit(
            |o| {
                o.edit_page(page, |p| match kind {
                    ZoneKind::Picture if index < p.manual_zones.picture.len() => {
                        p.manual_zones.picture.remove(index);
                    }
                    ZoneKind::Fill if index < p.manual_zones.fill.len() => {
                        p.manual_zones.fill.remove(index);
                    }
                    _ => {}
                })
            },
            cx,
        );
    }

    pub(super) fn scan_commit_cutter(&mut self, x: f64, rotation: u16, cx: &mut Context<Self>) {
        let page = self.scan.page;
        self.scan_edit(
            |o| {
                o.edit_page(page, |p| {
                    p.manual_split = Some(Split {
                        x_normalized: x,
                        rotation_degrees: rotation,
                    });
                })
            },
            cx,
        );
        self.record(json!({"event": "scan-cutter", "page": page, "x": x}));
    }

    /// Which way the cut moves on the source page when the Cleaned divider moves to the right:
    /// a right-to-left spread shows its halves in the opposite order.
    pub(super) fn scan_cleaned_cutter_sign(&self, cx: &App) -> f64 {
        let mirrored = self.scan_display_order(self.scan_options(cx).reading_order, cx)
            == ReadingOrder::Rtl
            && self
                .scan_current_preview(cx)
                .is_some_and(|shown| shown.outputs.len() > 1);
        if mirrored { -1.0 } else { 1.0 }
    }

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
        if page.rotation_degrees != shown.rotation || page.manual_split != shown.layout.2 {
            return None;
        }
        if let Some(drag) = &self.scan.drag
            && drag.half == output.half
        {
            return Some(drag.now);
        }
        self.scan_crop_area(page, shown.rotation, output.half, output.region)
            .or_else(|| output.content.map(|area| area.clamped_to(output.region)))
    }

    fn scan_crop_area(
        &self,
        page: &PageOverride,
        turn: u16,
        half: Half,
        region: Area,
    ) -> Option<Area> {
        let rect = page
            .manual_content_boxes
            .get(half)
            .filter(|r| r.rotation_degrees == turn)
            .or_else(|| {
                self.scan
                    .measured
                    .as_ref()
                    .filter(|(rotation, _)| *rotation == turn)
                    .and_then(|(_, boxes)| boxes.get(half))
            })?;
        Some(
            Area {
                x: region.x + rect.x_normalized,
                y: region.y + rect.y_normalized,
                w: rect.width_normalized,
                h: rect.height_normalized,
            }
            .clamped_to(region),
        )
    }

    /// Only use already measured geometry. Never guess the seam or remap a box
    /// across a changed split while the engine is preparing the actual outputs.
    pub(super) fn scan_loading_boxes(
        &self,
        options: &Options,
        own: &PageOverride,
        cx: &App,
    ) -> Vec<BoxOverlay> {
        use crate::scan::settings::LayoutMode;
        if !self.scan_original_boxes_shown(options) || own.manual_split.is_some() {
            return Vec::new();
        }
        let Some(record) = self
            .scan_page_record(cx)
            .filter(|r| r.rotation == own.rotation_degrees)
        else {
            return Vec::new();
        };
        let mut boxes = Vec::new();
        let mut add = |half, region| {
            if let Some(area) = self.scan_crop_area(own, record.rotation, half, region) {
                boxes.push(BoxOverlay {
                    region,
                    area,
                    manual: own.manual_content_boxes.get(half).is_some(),
                    dragging: false,
                    focused: false,
                });
            }
        };
        match record.layout {
            Layout::Single
                if matches!(own.layout_override, PageLayout::Auto | PageLayout::Single)
                    && options.layout_mode != LayoutMode::ForceTwoPage =>
            {
                add(Half::Full, Area::PAGE)
            }
            Layout::Spread
                if own.layout_override != PageLayout::Single
                    && options.layout_mode != LayoutMode::ForceSingle =>
            {
                if let Some(cut) = record.cut.filter(|x| *x > 0. && *x < 1.) {
                    if own.layout_override != PageLayout::KeepRight {
                        add(
                            Half::Left,
                            Area {
                                w: cut,
                                ..Area::PAGE
                            },
                        );
                    }
                    if own.layout_override != PageLayout::KeepLeft {
                        add(
                            Half::Right,
                            Area {
                                x: cut,
                                w: 1. - cut,
                                ..Area::PAGE
                            },
                        );
                    }
                }
            }
            _ => {}
        }
        boxes
    }

    /// Retained pictures remain visible while the requested layout is rendered.
    /// Only the geometry that fits the current page and choices accepts input.
    pub(super) fn scan_geometry_matches(&self, page: &PageOverride, cx: &gpui::App) -> bool {
        self.scan.shown_rendered().is_none()
            || self.scan_current_preview(cx).is_some_and(|sh| {
                sh.rotation == page.rotation_degrees
                    && sh.layout.1 == page.layout_override
                    && self.shared().is_some_and(|shared| {
                        shared.read(cx).scan.options.layout_mode == sh.layout.0
                    })
            })
    }

    /// Writes `area` as the manual box of `half` on the shown page.
    pub(super) fn scan_commit_box(&mut self, half: Half, area: Area, cx: &mut Context<Self>) {
        let Some(shown) = self.scan_current_preview(cx) else {
            return;
        };
        let page_num = self.scan.page;
        let page = self.scan_options(cx).page(page_num);
        if !self.scan_geometry_matches(&page, cx) || page.manual_split != shown.layout.2 {
            return;
        }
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
        let seam = match half {
            Half::Left => Some(output.region.w),
            Half::Right => Some(output.region.x),
            Half::Full => None,
        };
        let page = self.scan.page;
        self.record(json!({"event": "scan-crop", "page": page, "half": half.id(),
            "box": [rect.x_normalized, rect.y_normalized, rect.width_normalized, rect.height_normalized]}));
        self.scan_edit(
            |options| {
                options.edit_page(page, |p| {
                    p.box_seam = seam.or(p.box_seam);
                    p.manual_content_boxes.set(half, Some(rect));
                })
            },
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
            .scan_current_preview(cx)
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

    /// Whether the Original picture shows its content boxes: whenever they decide what is kept,
    /// except while zones are drawn there. A hidden box takes no press.
    pub(super) fn scan_original_boxes_shown(&self, options: &Options) -> bool {
        options.preserve_original_quality || (options.crop && !self.scan.zone_editing)
    }

    /// Handles a left mouse press on the Original canvas. Returns `true` if the press engaged a
    /// zone, spread cutter, or content box overlay (so zoomed panning does not fight it).
    pub(super) fn scan_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let handled = self.scan_press_inner(event, cx);
        if handled {
            self.scan_consume_auto_switch();
        }
        handled
    }

    fn scan_press_inner(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        if self.scan_stage_held(cx)
            || !self.scan_geometry_matches(&page, cx)
            || self.scan_awaits_detection(cx)
        {
            return false;
        }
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
            let near_image = p.x >= image.origin.x - px(GRIP)
                && p.x <= image.origin.x + image.size.width + px(GRIP)
                && p.y >= image.origin.y - px(GRIP)
                && p.y <= image.origin.y + image.size.height + px(GRIP);
            // PR-S08 / R2.2: resize a selected zone's corner, select/move an existing zone,
            // or draw a new one when zone editing is active.
            if !options.preserve_original_quality && near_image {
                let nx = f64::from(((f32::from(p.x) - ix) / iw).clamp(0.0, 1.0));
                let ny = f64::from(((f32::from(p.y) - iy) / ih).clamp(0.0, 1.0));
                if self.scan.zone_editing {
                    if let Some((sel_kind, sel_idx)) = self.scan_selected_zone(cx) {
                        let sel_poly = match sel_kind {
                            ZoneKind::Picture => {
                                page.manual_zones.picture.get(sel_idx).map(|z| &z.polygon)
                            }
                            ZoneKind::Fill => page.manual_zones.fill.get(sel_idx),
                        };
                        if let Some(poly) = sel_poly
                            && poly.rotation_degrees == page.rotation_degrees
                            && let Some((zx, zy, zw, zh)) = poly.bounds()
                        {
                            let corners = [
                                (
                                    ZoneCorner::TopLeft,
                                    ix + zx as f32 * iw,
                                    iy + zy as f32 * ih,
                                ),
                                (
                                    ZoneCorner::TopRight,
                                    ix + (zx + zw) as f32 * iw,
                                    iy + zy as f32 * ih,
                                ),
                                (
                                    ZoneCorner::BottomRight,
                                    ix + (zx + zw) as f32 * iw,
                                    iy + (zy + zh) as f32 * ih,
                                ),
                                (
                                    ZoneCorner::BottomLeft,
                                    ix + zx as f32 * iw,
                                    iy + (zy + zh) as f32 * ih,
                                ),
                            ];
                            if let Some((corner, _, _)) =
                                corners.into_iter().find(|&(_, hx, hy)| {
                                    (f32::from(p.x) - hx).abs() <= GRIP
                                        && (f32::from(p.y) - hy).abs() <= GRIP
                                })
                            {
                                self.scan.zone_drag = Some(ZoneDrag {
                                    kind: sel_kind,
                                    mode: ZoneDragMode::Resize {
                                        index: sel_idx,
                                        corner,
                                        original: Area {
                                            x: zx,
                                            y: zy,
                                            w: zw,
                                            h: zh,
                                        },
                                    },
                                    start: (nx, ny),
                                    now: (nx, ny),
                                    rotation: poly.rotation_degrees,
                                });
                                cx.notify();
                                return true;
                            }
                        }
                    }
                    if inside_image {
                        let hit_zone = page
                            .manual_zones
                            .fill
                            .iter()
                            .enumerate()
                            .rev()
                            .find_map(|(idx, poly)| {
                                if poly.rotation_degrees != page.rotation_degrees {
                                    return None;
                                }
                                let (zx, zy, zw, zh) = poly.bounds()?;
                                (nx >= zx && nx <= zx + zw && ny >= zy && ny <= zy + zh).then_some(
                                    (
                                        ZoneKind::Fill,
                                        idx,
                                        Area {
                                            x: zx,
                                            y: zy,
                                            w: zw,
                                            h: zh,
                                        },
                                        poly.rotation_degrees,
                                    ),
                                )
                            })
                            .or_else(|| {
                                page.manual_zones.picture.iter().enumerate().rev().find_map(
                                    |(idx, zone)| {
                                        if zone.polygon.rotation_degrees != page.rotation_degrees {
                                            return None;
                                        }
                                        let (zx, zy, zw, zh) = zone.polygon.bounds()?;
                                        (nx >= zx && nx <= zx + zw && ny >= zy && ny <= zy + zh)
                                            .then_some((
                                                ZoneKind::Picture,
                                                idx,
                                                Area {
                                                    x: zx,
                                                    y: zy,
                                                    w: zw,
                                                    h: zh,
                                                },
                                                zone.polygon.rotation_degrees,
                                            ))
                                    },
                                )
                            });
                        if let Some((kind, idx, original, rotation)) = hit_zone {
                            self.scan_select_zone(kind, idx, cx);
                            self.scan.zone_drag = Some(ZoneDrag {
                                kind,
                                mode: ZoneDragMode::Move {
                                    index: idx,
                                    original,
                                },
                                start: (nx, ny),
                                now: (nx, ny),
                                rotation,
                            });
                            cx.notify();
                            return true;
                        }
                    }
                }
                if self.scan.zone_mode != ZoneToolMode::Off && inside_image {
                    let kind = match self.scan.zone_mode {
                        ZoneToolMode::Picture => ZoneKind::Picture,
                        ZoneToolMode::Fill => ZoneKind::Fill,
                        ZoneToolMode::Off => unreachable!(),
                    };
                    self.scan.selected_zone = None;
                    self.scan.zone_drag = Some(ZoneDrag {
                        kind,
                        mode: ZoneDragMode::Draw,
                        start: (nx, ny),
                        now: (nx, ny),
                        rotation: page.rotation_degrees,
                    });
                    self.record(json!({"event": "scan-zone-start", "kind": format!("{kind:?}")}));
                    cx.notify();
                    return true;
                }
            }
            // PR-S07: grip the spread cutter line before content boxes.
            let record = self.scan_page_record(cx);
            if let Some(cut_x) =
                self.scan_cutter_x(self.scan_current_preview(cx), &page, record.as_ref())
                && let Some(line) = CutterLine::for_original(image, cut_x)
                && line.hit_test(self.scan.preview_ui.stage_bounds.unwrap_or(image), p)
            {
                if event.click_count == 2 {
                    let current_page = self.scan.page;
                    self.scan_edit(
                        |o| o.edit_page(current_page, |pg| pg.manual_split = None),
                        cx,
                    );
                    self.record(json!({"event": "scan-cutter-reset", "page": current_page}));
                    return true;
                }
                let rotation = self
                    .scan_current_preview(cx)
                    .map_or(page.rotation_degrees, |sh| sh.rotation);
                self.scan.cutter_drag = Some(CutterDrag {
                    source: self.scan.shown_rendered().cloned(),
                    split: page.manual_split,
                    original: true,
                    span: f32::from(line.span_width).max(1.0),
                    start_x: cut_x,
                    now_x: cut_x,
                    start_px: f32::from(p.x),
                    moved: false,
                    rotation,
                });
                cx.notify();
                return true;
            }
        }
        if !self.scan_original_boxes_shown(&options) {
            return false;
        }
        // Inside a box a second press zooms, and a drag on a zoomed page pans.
        let moves = event.click_count == 1 && self.scan.zoom <= PREVIEW_ZOOM_FIT;
        let hit = self.scan_current_preview(cx).and_then(|shown| {
            shown.outputs.iter().find_map(|output| {
                let area = self.scan_box(shown, output, &page)?;
                let bounds = self.scan_screen(area)?;
                let grip = grip_at(bounds, p)
                    .or_else(|| (moves && bounds.contains(&p)).then_some(Grip::Move))?;
                Some((output.half, grip, area))
            })
        });
        let (Some((half, grip, area)), Some(source), Some(image)) =
            (hit, self.scan.shown_rendered(), self.scan.image)
        else {
            return false;
        };
        if event.click_count == 2 && page.manual_content_boxes.get(half).is_some() {
            let current_page = self.scan.page;
            self.scan_edit(
                |o| o.edit_page(current_page, |pg| pg.manual_content_boxes.set(half, None)),
                cx,
            );
            self.record(
                json!({"event": "scan-crop-reset", "page": current_page, "half": half.id()}),
            );
            return true;
        }
        self.scan.drag = Some(Drag {
            source: source.clone(),
            image,
            half,
            grip,
            start: p,
            from: area,
            now: area,
        });
        self.record(json!({"event": "scan-crop-start", "half": half.id(),
            "grip": format!("{grip:?}")}));
        cx.notify();
        true
    }

    pub(super) fn scan_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(image) = self
            .scan
            .drag
            .as_ref()
            .map(|drag| drag.image)
            .or(self.scan.image)
        else {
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
            let delta_px = f32::from(event.position.x) - cutter.start_px;
            if !cutter.moved && delta_px.abs() < CUTTER_DRAG_THRESHOLD {
                return;
            }
            let span_w = cutter.span;
            let started = !cutter.moved;
            let start_x = cutter.start_x;
            cutter.moved = true;
            cutter.now_x = clamp_split_x(start_x + f64::from(delta_px / span_w));
            if started {
                self.record(json!({"event": "scan-cutter-start", "x": start_x}));
            }
            cx.notify();
            return;
        }
        let Some(drag) = &self.scan.drag else {
            return;
        };
        // A press inside the box is mostly just a click.
        let travel = event.position - drag.start;
        if drag.grip == Grip::Move
            && drag.now == drag.from
            && f32::from(travel.x).hypot(f32::from(travel.y)) < PLACEMENT_DRAG_THRESHOLD
        {
            return;
        }
        let Some(region) = self.scan_current_preview(cx).and_then(|shown| {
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
        let now = from.dragged(drag.grip, dx, dy, region);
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
        let current_page_opt = self.scan_options(cx).page(self.scan.page);
        let rotation_ok = self.scan_geometry_matches(&current_page_opt, cx);
        if let Some(zone_drag) = self.scan.zone_drag.take() {
            if !rotation_ok || zone_drag.rotation != current_page_opt.rotation_degrees {
                cx.notify();
                return;
            }
            let area = zone_drag_area(&zone_drag);
            match zone_drag.mode {
                ZoneDragMode::Draw => {
                    if area.w >= MIN_BOX && area.h >= MIN_BOX {
                        let poly = ZonePolygon::rectangle(
                            area.x,
                            area.y,
                            area.w,
                            area.h,
                            zone_drag.rotation,
                        );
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
                                        new_sel = Some((
                                            ZoneKind::Picture,
                                            p.manual_zones.picture.len() - 1,
                                        ));
                                    }
                                    ZoneKind::Fill => {
                                        p.manual_zones.fill.push(poly.clone());
                                        new_sel =
                                            Some((ZoneKind::Fill, p.manual_zones.fill.len() - 1));
                                    }
                                })
                            },
                            cx,
                        );
                        if let Some((kind, index)) = new_sel {
                            self.scan_select_zone(kind, index, cx);
                        }
                        self.record(json!({"event": "scan-zone-added", "page": page, "kind": format!("{:?}", zone_drag.kind)}));
                    }
                }
                ZoneDragMode::Move { index, original }
                | ZoneDragMode::Resize {
                    index, original, ..
                } => {
                    let changed = (area.x - original.x).abs() > 1e-6
                        || (area.y - original.y).abs() > 1e-6
                        || (area.w - original.w).abs() > 1e-6
                        || (area.h - original.h).abs() > 1e-6;
                    if changed && area.w >= MIN_BOX && area.h >= MIN_BOX {
                        self.scan_commit_zone(zone_drag.kind, index, area, zone_drag.rotation, cx);
                    }
                }
            }
            cx.notify();
            return;
        }
        if self.scan_cleaned_cutter_release(cx) {
            return;
        }
        let Some(drag) = &self.scan.drag else {
            return;
        };
        if drag.now != drag.from && !self.scan_stage_held(cx) {
            self.scan_commit_box(drag.half, drag.now, cx);
        }
        self.scan.drag = None;
        cx.notify();
    }

    pub(super) fn scan_output_painted(&mut self, half: Half, bounds: Bounds<Pixels>) {
        if let Some(entry) = self.scan.output_bounds.iter_mut().find(|(h, _)| *h == half) {
            entry.1 = bounds;
        } else {
            self.scan.output_bounds.push((half, bounds));
        }
    }

    pub(super) fn scan_cleaned_half_at(&self, pos: Point<Pixels>) -> Option<Half> {
        self.scan
            .output_bounds
            .iter()
            .copied()
            .find(|(_, b)| {
                pos.x >= b.origin.x
                    && pos.x <= b.origin.x + b.size.width
                    && pos.y >= b.origin.y
                    && pos.y <= b.origin.y + b.size.height
            })
            .map(|(half, _)| half)
    }

    /// Handles a left mouse press near the Cleaned spread divider using the same `CutterLine`
    /// geometry that paints it.
    pub(super) fn scan_cleaned_cutter_press(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.scan_stage_held(cx) {
            return false;
        }
        let Some(line) = self.scan.preview_ui.cleaned_cutter else {
            return false;
        };
        let stage = self.scan.preview_ui.stage_bounds.unwrap_or_else(|| {
            Bounds::new(
                point(line.span_left, line.top),
                size(line.span_width, line.bottom - line.top),
            )
        });
        let p = event.position;
        if !line.hit_test(stage, p) {
            return false;
        }
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        if !self.scan_geometry_matches(&page, cx) {
            return false;
        }
        if event.click_count == 2 {
            let current_page = self.scan.page;
            self.scan_edit(
                |o| o.edit_page(current_page, |pg| pg.manual_split = None),
                cx,
            );
            self.record(json!({"event": "scan-cutter-reset", "page": current_page}));
            return true;
        }
        let record = self.scan_page_record(cx);
        let cut_x = self
            .scan_cutter_x(self.scan_current_preview(cx), &page, record.as_ref())
            .unwrap_or(0.5);
        let rotation = self
            .scan_current_preview(cx)
            .map_or(page.rotation_degrees, |sh| sh.rotation);
        self.scan.cutter_drag = Some(CutterDrag {
            source: self.scan.shown_rendered().cloned(),
            split: page.manual_split,
            original: false,
            span: f32::from(line.span_width).max(1.0) * self.scan_cleaned_cutter_sign(cx) as f32,
            start_x: cut_x,
            now_x: cut_x,
            start_px: f32::from(p.x),
            moved: false,
            rotation,
        });
        cx.notify();
        true
    }

    pub(super) fn scan_cleaned_cutter_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cutter) = &mut self.scan.cutter_drag else {
            return false;
        };
        let delta_px = f32::from(event.position.x) - cutter.start_px;
        if !cutter.moved && delta_px.abs() < CUTTER_DRAG_THRESHOLD {
            return true;
        }
        let started = !cutter.moved;
        let start_x = cutter.start_x;
        cutter.moved = true;
        let dx = f64::from(delta_px / cutter.span);
        let next_x = clamp_split_x(start_x + dx);
        let changed = (next_x - cutter.now_x).abs() > 1e-6;
        if changed {
            cutter.now_x = next_x;
        }
        if started {
            self.record(json!({"event": "scan-cutter-start", "x": start_x}));
        }
        if started || changed {
            cx.notify();
        }
        true
    }

    pub(super) fn scan_cleaned_cutter_release(&mut self, cx: &mut Context<Self>) -> bool {
        let current_page_opt = self.scan_options(cx).page(self.scan.page);
        let editable =
            self.scan_geometry_matches(&current_page_opt, cx) && !self.scan_stage_held(cx);
        let Some(cutter) = self.scan.cutter_drag.take() else {
            return false;
        };
        if editable
            && cutter.split == current_page_opt.manual_split
            && cutter.rotation == current_page_opt.rotation_degrees
            && cutter.moved
            && (cutter.now_x - cutter.start_x).abs() > 1e-6
        {
            self.scan_commit_cutter(cutter.now_x, cutter.rotation, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn scan_placement_press(
        &mut self,
        half: Half,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let options = self.scan_options(cx);
        if !options.match_page_size
            || self.scan_stage_held(cx)
            || !self.scan_geometry_matches(&options.page(self.scan.page), cx)
        {
            return;
        }
        self.scan_consume_auto_switch();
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

#[cfg(test)]
mod margin_tests {
    use super::*;
    fn near(a: Area, b: Area) {
        for (a, b) in [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)] {
            assert!((a - b).abs() < 1e-6, "{a} != {b}");
        }
    }
    fn area(x: f64, y: f64, w: f64, h: f64) -> Area {
        Area { x, y, w, h }
    }
    fn matched() -> Value {
        json!({"uniformCanvas":true,"canvasWidthPx":1000,"canvasHeightPx":1000,
        "outputWidthPx":400,"outputHeightPx":500,"placementOffsetXPx":200,"placementOffsetYPx":250,
        "matchedCanvasTargetWidthPoints":720,"matchedCanvasTargetHeightPoints":720,
        "appliedMargins":{"leftPx":10.0,"topPx":20.0,"rightPx":30.0,"bottomPx":40.0}})
    }
    #[test]
    fn matched_geometry_moves_each_side_and_fold() {
        let m = matched();
        let p = job::PreviewPlacement::from_metadata(&m, (400, 500));
        let g = MarginGeometry::from_metadata(&m, p, None, true).unwrap();
        let raster = area(0.2, 0.25, 0.4, 0.5);
        let (inner, outer) = g.guide(raster, (0.0, 0.0), Margins::all(0.0), true);
        near(inner, raster);
        near(outer, area(0.19, 0.23, 0.44, 0.56));
        let (inner, outer) = g.guide(raster, (0.1, 0.2), Margins::all(0.0), true);
        near(inner, area(0.24, 0.25, 0.28, 0.5));
        near(outer, area(0.23, 0.23, 0.32, 0.56));
        let (_, outer) = g.guide(raster, (0.0, 0.0), Margins::all(5.0), false);
        let pad = super::super::super::unit::Unit::Mm.unit_to_points(5.0) / 720.0;
        near(
            outer,
            area(
                raster.x - pad,
                raster.y - pad,
                raster.w + 2.0 * pad,
                raster.h + 2.0 * pad,
            ),
        );
    }
    #[test]
    fn zero_one_side_rotation_and_clamp() {
        let mut m = matched();
        m["rotationDegrees"] = json!(90);
        m["appliedMargins"] = json!({"leftPx":10.0,"topPx":0.0,"rightPx":0.0,"bottomPx":0.0});
        let p = job::PreviewPlacement::from_metadata(&m, (400, 500));
        let g = MarginGeometry::from_metadata(&m, p, None, true).unwrap();
        let raster = area(0.002, 0.25, 0.4, 0.5);
        let (inner, outer) = g.guide(raster, (0.0, 0.0), Margins::all(0.0), true);
        near(inner, raster);
        near(outer, area(0.0, 0.25, 0.402, 0.5));
        m["appliedMargins"]["leftPx"] = json!(0.0);
        let g = MarginGeometry::from_metadata(&m, p, None, true).unwrap();
        let (inner, outer) = g.guide(raster, (0.0, 0.0), Margins::all(0.0), true);
        near(inner, outer);
    }
    #[test]
    fn unmatched_margin_uses_pre_render_grid_but_physical_live_scale() {
        let mut m = json!({"uniformCanvas":false,"canvasWidthPx":200,"canvasHeightPx":400,
          "outputWidthPx":200,"outputHeightPx":400,"renderDpi":508,
          "cropRect":{"widthPx":100,"heightPx":200},
          "appliedMargins":{"leftPx":10.0,"topPx":20.0,"rightPx":0.0,"bottomPx":0.0}});
        let p = job::PreviewPlacement::from_metadata(&m, (200, 400));
        let raster = area(0.0, 0.0, 1.0, 1.0);
        let g = MarginGeometry::from_metadata(&m, p, None, false).unwrap();
        let (inner, outer) = g.guide(raster, (0.0, 0.0), Margins::all(0.0), true);
        near(inner, area(0.1, 0.1, 0.9, 0.9));
        near(outer, raster);
        let (a, a_outer) = g.guide(raster, (0.0, 0.0), Margins::all(0.0), false);
        let (b, b_outer) = g.guide(raster, (0.0, 0.0), Margins::all(1.0), false);
        near(a, raster);
        near(a_outer, raster);
        near(b, area(0.1 / 1.1, 0.05, 0.9 / 1.1, 0.9));
        near(b_outer, raster);
        let (c, _) = g.guide(raster, (0.0, 0.0), Margins::all(5.0), false);
        let (e, _) = g.guide(raster, (0.0, 0.0), Margins::all(15.0), false);
        assert!(c.x > b.x && e.x > c.x);
        assert!(c.y > b.y && e.y > c.y);
        m.as_object_mut().unwrap().remove("appliedMargins");
        let g = MarginGeometry::from_metadata(&m, p, Some(Margins::all(1.0)), false).unwrap();
        let (inner, _) = g.guide(raster, (0.0, 0.0), Margins::all(1.0), true);
        near(inner, area(0.1, 0.05, 0.8, 0.9));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_at(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn crop_grips_show_only_near_the_edge_of_the_box_or_while_it_is_edited() {
        let bounds = box_at(20.0, 30.0, 200.0, 220.0);
        let visible = |x, y| crop_grips_visible(bounds, Some(point(px(x), px(y))), false);
        assert!(visible(18.0, 90.0) && visible(30.0, 90.0) && visible(210.0, 245.0));
        assert!(
            !visible(120.0, 140.0),
            "the middle of the box is just the page"
        );
        assert!(!visible(0.0, 0.0));
        assert!(!crop_grips_visible(bounds, None, false));
        assert!(crop_grips_visible(bounds, None, true));
    }

    #[test]
    fn a_box_as_large_as_its_sheet_draws_no_grips_but_its_edges_still_grip() {
        let sheet = box_at(20.0, 30.0, 200.0, 220.0);
        let drawn = |area| {
            grip_points(area)
                .into_iter()
                .filter(|(_, center)| grip_fits(sheet, *center))
                .count()
        };
        assert_eq!(drawn(sheet), 0);
        assert_eq!(drawn(box_at(40.0, 50.0, 100.0, 100.0)), 8);
        // It touches the left edge of the paper: that side stays free of notches.
        assert_eq!(drawn(box_at(20.0, 50.0, 100.0, 100.0)), 5);
        assert_eq!(
            grip_at(sheet, point(px(20.0), px(140.0))),
            Some(Grip::Side(Side::Left))
        );
        assert_eq!(
            grip_at(sheet, point(px(221.0), px(249.0))),
            Some(Grip::Corner(Side::Right, Side::Bottom))
        );
        assert_eq!(grip_at(sheet, point(px(120.0), px(140.0))), None);
    }
}
