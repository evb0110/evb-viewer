//! Matched-canvas placement for the lossless route, in PDF points.
//!
//! The lossless assembler never rasterizes: each output is a window onto the
//! source page, optionally scaled, written by the PageOps split request.
//! This module decides that window and transform, and projects the same
//! decision onto the preview's pixel canvas, so the preview and the assembled
//! page are one program.
use crate::domain::geometry::{AppliedMargins, PageHalf};
use crate::engine::render::{AnalysisOutputMetadata, CleanupMetadata};
use crate::engine::render::{CleanupWarningEvent, WarningExtentUnit};
use crate::protocol::manifest_v3::DocumentCanvas;
use crate::{CleanupOptions, OrthogonalRotation, PageAlignment};
use scan_primitives::Rect;
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::ops::{Add, Div, Mul, Sub};

/// Paper that is already the canvas needs no scaling at all; anything past
/// this is a real difference in the paper the scanner produced.
const CONTENT_SCALE_EPSILON: f64 = 0.001;
/// A sheet rounded onto the shared grid may land one pixel past the rectangle
/// it is identical to; only paper needing more grid than that is larger.
const GRID_TOLERANCE_PX: GridPx = GridPx(1.0);

/// The source page's view box in PDF user space, its display rotation, and the
/// resolution of its raster, which is the grid margins are fitted on.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfPageGeometry {
    pub x_points: f64,
    pub y_points: f64,
    pub width_points: f64,
    pub height_points: f64,
    pub rotation: i64,
    pub source_dpi: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_unit: Option<f64>,
}

impl PdfPageGeometry {
    pub(crate) fn effective_user_unit(&self) -> f64 {
        match self.user_unit {
            Some(unit) if unit.is_finite() && unit > 0.0 => unit,
            _ => 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContentTransform {
    pub scale: f64,
    pub translate_x: f64,
    pub translate_y: f64,
}

/// Where one lossless output lands on the preview's pixel canvas.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewPlacement {
    pub canvas_width_px: usize,
    pub canvas_height_px: usize,
    pub content_width_px: usize,
    pub content_height_px: usize,
    pub offset_x_px: usize,
    pub offset_y_px: usize,
    pub margins: AppliedMargins,
    pub canvas_overflow: bool,
}

/// The window `split-pages` cuts from the source page and the transform it
/// applies first, plus the conditions the placement had to report.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LosslessPlacement {
    pub crop_rect: PdfRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_transform: Option<ContentTransform>,
    /// The crop this output owns, in the source page's unrotated user space,
    /// when the page box is a canvas around it. `split-pages` clips the
    /// page's paint to it, so the canvas margin stays paper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_clip_rect: Option<PdfRect>,
    /// The content changed scale to reach the canvas.
    #[serde(default)]
    pub content_scaled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warning_events: Vec<CleanupWarningEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewPlacement>,
}

/// Physical PDF points, 1/72 in: the document canvas, millimetre margins, anchor offsets.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
#[repr(transparent)]
struct PhysPt(f64);

impl PhysPt {
    fn get(self) -> f64 {
        self.0
    }

    fn to_user(self, unit: f64) -> UserPt {
        UserPt(self.0 / unit)
    }

    fn grid_px_at_dpi(self, dpi: f64) -> GridPx {
        GridPx((self.0 / 72.0 * dpi).round().max(1.0))
    }

    fn to_rounded_px(self, px_per_pt: f64) -> f64 {
        (self.0 * px_per_pt).round()
    }

    fn px_per_pt(self, pixels: usize) -> f64 {
        pixels as f64 / self.0
    }
}

impl Mul<f64> for PhysPt {
    type Output = Self;

    fn mul(self, rhs: f64) -> Self {
        Self(self.0 * rhs)
    }
}

impl Div<GridPx> for PhysPt {
    type Output = Self;

    fn div(self, rhs: GridPx) -> Self {
        Self(self.0 / rhs.0)
    }
}

/// The page's own user space, `/UserUnit` physical points to the unit: page geometry, crops, the output box.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
#[repr(transparent)]
struct UserPt(f64);

impl UserPt {
    fn get(self) -> f64 {
        self.0
    }

    fn to_phys(self, unit: f64) -> PhysPt {
        PhysPt(self.0 * unit)
    }

    fn max(self, other: Self) -> Self {
        Self(self.0.max(other.0))
    }
}

impl Add for UserPt {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl Sub for UserPt {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl Div for UserPt {
    type Output = f64;

    fn div(self, rhs: Self) -> f64 {
        self.0 / rhs.0
    }
}

impl Mul<f64> for UserPt {
    type Output = Self;

    fn mul(self, rhs: f64) -> Self {
        Self(self.0 * rhs)
    }
}

/// Pixels of a raster grid at a stated resolution.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
#[repr(transparent)]
struct GridPx(f64);

impl GridPx {
    fn get(self) -> f64 {
        self.0
    }
}

impl Add for GridPx {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl Mul<f64> for GridPx {
    type Output = Self;

    fn mul(self, rhs: f64) -> Self {
        Self(self.0 * rhs)
    }
}

#[derive(Clone, Copy, Debug)]
struct Insets<U> {
    left: U,
    top: U,
    right: U,
    bottom: U,
}

fn quarter_turns(degrees: f64) -> i64 {
    ((degrees / 90.0).round() as i64).rem_euclid(4)
}

/// Turns margins named on the displayed sheet back into the unrotated page
/// space `split-pages` works in.
fn orient_insets<U: Copy>(insets: Insets<U>, degrees: f64) -> Insets<U> {
    let Insets {
        left,
        top,
        right,
        bottom,
    } = insets;
    match quarter_turns(degrees) {
        1 => Insets {
            left: top,
            top: right,
            right: bottom,
            bottom: left,
        },
        2 => Insets {
            left: right,
            top: bottom,
            right: left,
            bottom: top,
        },
        3 => Insets {
            left: bottom,
            top: left,
            right: top,
            bottom: right,
        },
        _ => insets,
    }
}

fn grid_at_dpi(width: PhysPt, height: PhysPt, dpi: f64) -> (GridPx, GridPx) {
    (width.grid_px_at_dpi(dpi), height.grid_px_at_dpi(dpi))
}

/// Overflow of the retained region inside its frame, after paper scaling.
/// Both sizes must use the same axes and units.
pub fn retained_fit(frame: (f64, f64), region: (f64, f64), paper_scale: f64) -> f64 {
    crate::engine::render::paper_fit(frame, (region.0 * paper_scale, region.1 * paper_scale))
        .min(1.)
}

/// Reduces a margin pair that leaves no content pixel on its axis to the pair
/// that leaves one, keeping the requested ratio. The raster route applies the
/// same rule in `canvas_fit_for`.
fn fit_margin_axis(leading: f64, trailing: f64, total: f64) -> (f64, f64) {
    let sum = leading + trailing;
    if sum < total || sum == 0.0 {
        return (leading, trailing);
    }
    let available = (total - 1.0).max(0.0);
    let fitted = available.min((available * leading / sum).round());
    (fitted, available - fitted)
}

/// A horizontal Ink landmark on the displayed sheet: where it lies across
/// the placed content's displayed width, and its print frame's offset from
/// the usable midpoint in page units.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayedAnchorX {
    fraction: f64,
    offset: f64,
}

fn alignment_offset(
    available_width: f64,
    available_height: f64,
    alignment: PageAlignment,
    ink: Option<(f64, f64)>,
    ink_x: Option<(DisplayedAnchorX, f64)>,
) -> (f64, f64) {
    use PageAlignment::*;
    if alignment == Ink {
        let y = ink.map_or(0.0, |(anchor, content_height)| {
            (anchor * (available_height + content_height))
                .max(0.0)
                .min(available_height.max(0.0))
        });
        // The raster route's origin, without its pixel rounding.
        let x = ink_x
            .and_then(|(anchor, content_width)| {
                let limits = (0.0, available_width + content_width);
                crate::engine::ink_placement::HorizontalAnchor {
                    target: crate::engine::ink_placement::frame_target(limits, anchor.offset),
                    scale: 1.0,
                    anchor: anchor.fraction * content_width,
                    retained: (0.0, content_width),
                    limits,
                }
                .origin()
            })
            .unwrap_or(available_width / 2.0);
        return (x, y);
    }
    let x = match alignment {
        TopLeft | CenterLeft | BottomLeft => 0.0,
        TopRight | CenterRight | BottomRight => available_width,
        _ => available_width / 2.0,
    };
    let y = match alignment {
        TopLeft | TopCenter | TopRight => 0.0,
        BottomLeft | BottomCenter | BottomRight => available_height,
        _ => available_height / 2.0,
    };
    (x, y)
}

/// Places a box of `width` x `height` around content that keeps its size.
/// Alignment names the edges of the displayed sheet, so the free space is
/// resolved on the presented rectangle and turned back into page space.
fn place_box(
    content: PdfRect,
    width: f64,
    height: f64,
    alignment: PageAlignment,
    anchor: Option<f64>,
    anchor_x: Option<DisplayedAnchorX>,
    display_degrees: f64,
) -> PdfRect {
    let turns = quarter_turns(display_degrees);
    let swaps_axes = turns % 2 == 1;
    let available_width = if swaps_axes {
        height - content.height
    } else {
        width - content.width
    };
    let available_height = if swaps_axes {
        width - content.width
    } else {
        height - content.height
    };
    let content_height = if swaps_axes {
        content.width
    } else {
        content.height
    };
    let content_width = if swaps_axes {
        content.height
    } else {
        content.width
    };
    let (x, y) = alignment_offset(
        available_width,
        available_height,
        alignment,
        anchor.map(|anchor| (anchor, content_height)),
        anchor_x.map(|anchor| (anchor, content_width)),
    );
    let insets = orient_insets(
        Insets {
            left: x,
            top: y,
            right: available_width - x,
            bottom: available_height - y,
        },
        (turns * 90) as f64,
    );
    PdfRect {
        x: content.x - insets.left,
        y: content.y - insets.bottom,
        width,
        height,
    }
}

/// Where a rectangle measured on the rendered analysis raster lands in the
/// page's own PDF user space, through the cleanup rotation and the display
/// rotation the page carries.
pub(crate) fn analysis_rect_to_pdf(
    rect: Rect,
    input_width: f64,
    input_height: f64,
    cleanup_rotation: OrthogonalRotation,
    page: &PdfPageGeometry,
) -> PdfRect {
    let unrotate = |x: f64, y: f64| match cleanup_rotation {
        OrthogonalRotation::Clockwise90 => (y, input_height - x),
        OrthogonalRotation::Clockwise180 => (input_width - x, input_height - y),
        OrthogonalRotation::Clockwise270 => (input_width - y, x),
        OrthogonalRotation::None => (x, y),
    };
    let to_pdf = |(x, y): (f64, f64)| {
        let marker_x = x / input_width;
        let marker_y = y / input_height;
        let (width, height) = (page.width_points, page.height_points);
        match quarter_turns(page.rotation as f64) {
            1 => (
                page.x_points + marker_y * width,
                page.y_points + marker_x * height,
            ),
            2 => (
                page.x_points + (1.0 - marker_x) * width,
                page.y_points + marker_y * height,
            ),
            3 => (
                page.x_points + (1.0 - marker_y) * width,
                page.y_points + (1.0 - marker_x) * height,
            ),
            _ => (
                page.x_points + marker_x * width,
                page.y_points + (1.0 - marker_y) * height,
            ),
        }
    };
    let corners = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x, rect.y + rect.height),
        (rect.x + rect.width, rect.y + rect.height),
    ]
    .map(|(x, y)| to_pdf(unrotate(x, y)));
    let left = corners
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min);
    let right = corners
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let bottom = corners
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min);
    let top = corners
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    PdfRect {
        x: left,
        y: bottom,
        width: right - left,
        height: top - bottom,
    }
}

struct FittedMargins {
    visual: Insets<PhysPt>,
    page_left: UserPt,
    page_bottom: UserPt,
    inner_width: UserPt,
    inner_height: UserPt,
    reduced: bool,
}

/// The horizontal Ink landmark of one lossless output, on its displayed
/// crop. The source point is normalized on the upright sheet, which is the
/// displayed page under the cleanup rotation, so its share of the crop's
/// width is also its share of the placed content's displayed width.
fn displayed_anchor_x(
    options: &CleanupOptions,
    output: &AnalysisOutputMetadata,
    cleanup_rotation: OrthogonalRotation,
    unit: f64,
) -> Option<DisplayedAnchorX> {
    if options.placement_for(output.half) != PageAlignment::Ink {
        return None;
    }
    let anchor = options.placement_anchor_for(output.half)?.x?;
    let sheet_width = match cleanup_rotation {
        OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270 => output.input_height,
        OrthogonalRotation::None | OrthogonalRotation::Clockwise180 => output.input_width,
    } as f64;
    let crop = output.crop_rect;
    let fraction = (anchor.source.x_normalized * sheet_width - crop.x) / crop.width;
    (crop.width > 0.0 && fraction.is_finite()).then_some(DisplayedAnchorX {
        fraction,
        offset: PhysPt(anchor.target_offset_points).to_user(unit).get(),
    })
}

/// Fit a detected upright crop in physical points using the export grid.
pub fn cropped_fit(
    canvas: DocumentCanvas,
    options: &CleanupOptions,
    width: f64,
    height: f64,
) -> f64 {
    let (_, frame) = margin_frames(canvas, options.source_dpi(), options, 0., 1.);
    let fitted = frame(
        true,
        PdfRect {
            x: 0.,
            y: 0.,
            width,
            height,
        },
    );
    retained_fit(
        (fitted.inner_width.get(), fitted.inner_height.get()),
        (width, height),
        1.,
    )
}

fn margin_frames(
    canvas: DocumentCanvas,
    dpi: f64,
    options: &CleanupOptions,
    display_degrees: f64,
    unit: f64,
) -> (bool, impl Fn(bool, PdfRect) -> FittedMargins) {
    let swaps_axes = quarter_turns(display_degrees) % 2 == 1;
    let canvas_width = PhysPt(canvas.width_points);
    let canvas_height = PhysPt(canvas.height_points);
    let (box_width, box_height) = if swaps_axes {
        (canvas_height.to_user(unit), canvas_width.to_user(unit))
    } else {
        (canvas_width.to_user(unit), canvas_height.to_user(unit))
    };
    let (grid_width, grid_height) = grid_at_dpi(canvas_width, canvas_height, dpi);
    let grid_dpi = grid_width.get() / canvas_width.get() * 72.0;
    let points_per_pixel_x = canvas_width / grid_width;
    let points_per_pixel_y = canvas_height / grid_height;
    let margins_mm = options
        .margins_mm
        .map(crate::MarginsMm::values)
        .unwrap_or([0.0; 4]);
    let placement_scale = options.matched_margin_scale(canvas.width_points, canvas.height_points);
    let requested = margins_mm.map(|millimeters| {
        (millimeters * grid_dpi * placement_scale / 25.4)
            .round()
            .max(0.0)
    });
    let margins_requested = requested.iter().any(|margin| *margin > 0.0);
    let absorb_px = (2.5 / 72.0 * grid_dpi).max(GRID_TOLERANCE_PX.get());
    let fit_margins = move |available: bool, crop: PdfRect| {
        let [left, top, right, bottom] = if available { requested } else { [0.0; 4] };
        let (mut left_px, mut right_px) = fit_margin_axis(left, right, grid_width.get());
        let (mut top_px, mut bottom_px) = fit_margin_axis(top, bottom, grid_height.get());
        let reduced = left_px != left || top_px != top || right_px != right || bottom_px != bottom;
        // Match raster `canvas_fit_for`: absorb sub-2.5 pt overflow into up to
        // 25% of the requested margin sum before scaling content down.
        if available && !reduced {
            let crop_phys_x = UserPt(crop.width).to_phys(unit);
            let crop_phys_y = UserPt(crop.height).to_phys(unit);
            let (visual_crop_w, visual_crop_h) = if swaps_axes {
                (crop_phys_y, crop_phys_x)
            } else {
                (crop_phys_x, crop_phys_y)
            };
            let scaled_w = visual_crop_w.get() / points_per_pixel_x.get();
            let scaled_h = visual_crop_h.get() / points_per_pixel_y.get();
            let absorb_axis = |leading: &mut f64, trailing: &mut f64, total: f64, scaled: f64| {
                let sum = *leading + *trailing;
                let inner = (total - sum).max(1.0);
                let limit = absorb_px.min((sum * 0.25).max(GRID_TOLERANCE_PX.get()));
                if scaled <= inner || scaled > total || scaled > inner + limit {
                    return;
                }
                let trim = scaled - inner;
                let a = (trim * 0.5).min(*leading);
                let b = (trim - a).min(*trailing);
                *leading -= a + (trim - a - b).min(*leading - a);
                *trailing -= b;
            };
            absorb_axis(&mut left_px, &mut right_px, grid_width.get(), scaled_w);
            absorb_axis(&mut top_px, &mut bottom_px, grid_height.get(), scaled_h);
        }
        let reduced = reduced
            || left + top + right + bottom
                > left_px + top_px + right_px + bottom_px + GRID_TOLERANCE_PX.get();
        let visual = Insets {
            left: points_per_pixel_x * left_px,
            top: points_per_pixel_y * top_px,
            right: points_per_pixel_x * right_px,
            bottom: points_per_pixel_y * bottom_px,
        };
        let oriented = orient_insets(visual, display_degrees);
        let page_left = oriented.left.to_user(unit);
        let page_right = oriented.right.to_user(unit);
        let page_top = oriented.top.to_user(unit);
        let page_bottom = oriented.bottom.to_user(unit);
        FittedMargins {
            visual,
            page_left,
            page_bottom,
            inner_width: points_per_pixel_x
                .to_user(unit)
                .max(box_width - page_left - page_right),
            inner_height: points_per_pixel_y
                .to_user(unit)
                .max(box_height - page_top - page_bottom),
            reduced,
        }
    };
    (margins_requested, fit_margins)
}

/// Plans every analysis output of one page onto the document canvas, or keeps
/// each output at its own crop when there is no canvas.
pub(crate) fn plan_lossless_page(
    outputs: &mut [AnalysisOutputMetadata],
    page: &PdfPageGeometry,
    cleanup_rotation: OrthogonalRotation,
    options: &CleanupOptions,
    canvas: Option<DocumentCanvas>,
    preview: bool,
) {
    let crops = outputs
        .iter()
        .map(|output| {
            analysis_rect_to_pdf(
                output.crop_rect,
                output.input_width as f64,
                output.input_height as f64,
                cleanup_rotation,
                page,
            )
        })
        .collect::<Vec<_>>();
    let Some(canvas) = canvas else {
        for (output, crop) in outputs.iter_mut().zip(crops) {
            let width_px = output.crop_rect.width.round().max(1.0) as usize;
            let height_px = output.crop_rect.height.round().max(1.0) as usize;
            output.pdf_placement = Some(LosslessPlacement {
                crop_rect: crop,
                content_transform: None,
                source_clip_rect: None,
                content_scaled: false,
                warning_events: Vec::new(),
                preview: preview.then_some(PreviewPlacement {
                    canvas_width_px: width_px,
                    canvas_height_px: height_px,
                    content_width_px: width_px,
                    content_height_px: height_px,
                    offset_x_px: 0,
                    offset_y_px: 0,
                    margins: AppliedMargins::from([0.0; 4]),
                    canvas_overflow: false,
                }),
            });
        }
        return;
    };
    let unit = page.effective_user_unit();
    let display_degrees = page.rotation as f64 + f64::from(options.rotation.degrees());
    let turns = quarter_turns(display_degrees);
    let swaps_axes = turns % 2 == 1;
    let canvas_width = PhysPt(canvas.width_points);
    let canvas_height = PhysPt(canvas.height_points);
    // Physical canvas in the page's unrotated axes, and the same canvas in the
    // page's own user space where split-pages writes MediaBox while keeping
    // the source page's /UserUnit.
    let (phys_box_width, phys_box_height) = if swaps_axes {
        (canvas_height, canvas_width)
    } else {
        (canvas_width, canvas_height)
    };
    let (box_width, box_height) = (phys_box_width.to_user(unit), phys_box_height.to_user(unit));
    // Margins are fitted on the pixel grid this page's raster would carry,
    // which is the grid the raster route fits them on.
    let dpi = page.source_dpi;
    let (margins_requested, fit_margins) =
        margin_frames(canvas, dpi, options, display_degrees, unit);
    // The raster route's rule: margins frame detected content, so an output
    // whose detection abstained keeps its whole page without them.
    let margins_available =
        |output: &AnalysisOutputMetadata| options.crop_content && output.content_box.is_some();
    let frames = outputs
        .iter()
        .zip(&crops)
        .map(|(output, &crop)| fit_margins(margins_available(output), crop))
        .collect::<Vec<_>>();
    // Split halves share one frame: the oriented sheet divided by output count.
    let paper = |half: PageHalf| -> (UserPt, UserPt) {
        let divisor = if half == PageHalf::Full { 1.0 } else { 2.0 };
        if swaps_axes {
            (
                UserPt(page.width_points),
                UserPt(page.height_points / divisor),
            )
        } else {
            (
                UserPt(page.width_points / divisor),
                UserPt(page.height_points),
            )
        }
    };
    let scales = outputs
        .iter()
        .zip(&crops)
        .zip(&frames)
        .map(|((output, crop), fitted)| {
            let (paper_width, paper_height) = paper(output.half);
            let paper_scale = if options.crop_content && output.content_box.is_some() {
                1.0
            } else {
                crate::engine::render::paper_fit(
                    (box_width.get(), box_height.get()),
                    (paper_width.get(), paper_height.get()),
                )
            };
            let leaf_fit = retained_fit(
                (fitted.inner_width.get(), fitted.inner_height.get()),
                (crop.width, crop.height),
                paper_scale,
            );
            (paper_scale, leaf_fit)
        })
        .collect::<Vec<_>>();
    let shared_spread_fit = (outputs.len() == 2
        && outputs.iter().any(|output| output.half == PageHalf::Left)
        && outputs.iter().any(|output| output.half == PageHalf::Right))
    .then(|| {
        scales
            .iter()
            .map(|(_, leaf_fit)| *leaf_fit)
            .fold(f64::INFINITY, f64::min)
    });
    let preview_grid = preview.then(|| canvas.at_dpi(canvas.dpi().floor().max(1.0)));
    for (((output, crop), fitted), (paper_scale, leaf_fit)) in
        outputs.iter_mut().zip(crops).zip(frames).zip(scales)
    {
        let (paper_width, paper_height) = paper(output.half);
        let mut warning_events = Vec::new();
        if margins_requested && !margins_available(output) {
            warning_events.push(CleanupWarningEvent::MatchedCanvasMarginsUnavailable);
        }
        if fitted.reduced {
            warning_events.push(CleanupWarningEvent::MatchedCanvasMarginsReduced);
        }
        let fit = shared_spread_fit.unwrap_or(leaf_fit);
        let scale = crate::engine::render::matched_output_scale(paper_scale, fit);
        let paper_reduced = paper_scale < 1. - CONTENT_SCALE_EPSILON;
        if paper_reduced {
            warning_events.push(CleanupWarningEvent::MatchedCanvasPaperDownscaled {
                unit: WarningExtentUnit::Pt,
                scale_percent_tenths: crate::engine::render::fitted_percent_tenths(scale),
                document_canvas_width: phys_box_width.get(),
                document_canvas_height: phys_box_height.get(),
                paper_width: Some(paper_width.to_phys(unit).get()),
                paper_height: Some(paper_height.to_phys(unit).get()),
            });
        }
        let canvas_overflow = fit < 1.0 - 1e-9;
        if canvas_overflow && !paper_reduced && scale < 1. - 1e-9 {
            warning_events.push(CleanupWarningEvent::MatchedCanvasContentFitted {
                unit: WarningExtentUnit::Pt,
                content_width: (UserPt(crop.width) * scale).to_phys(unit).get(),
                content_height: (UserPt(crop.height) * scale).to_phys(unit).get(),
                inner_width: fitted.inner_width.to_phys(unit).get(),
                inner_height: fitted.inner_height.to_phys(unit).get(),
                document_canvas_width: None,
                document_canvas_height: None,
                scale_percent_tenths: Some(crate::engine::render::fitted_percent_tenths(scale)),
            });
        }
        let alignment = options.placement_for(output.half);
        let anchor = options
            .placement_anchor_for(output.half)
            .and_then(|anchor| anchor.y_normalized);
        let anchor_x = displayed_anchor_x(options, output, cleanup_rotation, unit);
        let content_scaled = canvas_overflow || (scale - 1.0).abs() > CONTENT_SCALE_EPSILON;
        let (crop_rect, content_transform, placed_content) = if content_scaled {
            let placed = place_box(
                PdfRect {
                    x: crop.x * scale,
                    y: crop.y * scale,
                    width: crop.width * scale,
                    height: crop.height * scale,
                },
                fitted.inner_width.get(),
                fitted.inner_height.get(),
                alignment,
                anchor,
                anchor_x,
                display_degrees,
            );
            let transform = ContentTransform {
                scale,
                translate_x: -(UserPt(placed.x) - fitted.page_left).get(),
                translate_y: -(UserPt(placed.y) - fitted.page_bottom).get(),
            };
            let placed_content = PdfRect {
                x: crop.x * scale + transform.translate_x,
                y: crop.y * scale + transform.translate_y,
                width: crop.width * scale,
                height: crop.height * scale,
            };
            let crop_rect = PdfRect {
                x: 0.0,
                y: 0.0,
                width: box_width.get(),
                height: box_height.get(),
            };
            (crop_rect, Some(transform), placed_content)
        } else {
            let inner = place_box(
                crop,
                fitted.inner_width.get(),
                fitted.inner_height.get(),
                alignment,
                anchor,
                anchor_x,
                display_degrees,
            );
            let crop_rect = PdfRect {
                x: (UserPt(inner.x) - fitted.page_left).get(),
                y: (UserPt(inner.y) - fitted.page_bottom).get(),
                width: box_width.get(),
                height: box_height.get(),
            };
            let placed_content = PdfRect {
                x: crop.x - crop_rect.x,
                y: crop.y - crop_rect.y,
                width: crop.width,
                height: crop.height,
            };
            (crop_rect, None, placed_content)
        };
        let preview = preview_grid.map(|grid| {
            let display = page_rect_to_display(placed_content, box_width, box_height, turns);
            let scale_x = canvas_width.px_per_pt(grid.width_px);
            let scale_y = canvas_height.px_per_pt(grid.height_px);
            let content_width_px = (UserPt(display.width).to_phys(unit).to_rounded_px(scale_x)
                as usize)
                .clamp(1, grid.width_px);
            let content_height_px = (UserPt(display.height).to_phys(unit).to_rounded_px(scale_y)
                as usize)
                .clamp(1, grid.height_px);
            PreviewPlacement {
                canvas_width_px: grid.width_px,
                canvas_height_px: grid.height_px,
                content_width_px,
                content_height_px,
                offset_x_px: (UserPt(display.x)
                    .to_phys(unit)
                    .to_rounded_px(scale_x)
                    .max(0.0) as usize)
                    .min(grid.width_px - content_width_px),
                offset_y_px: (UserPt(display.y)
                    .to_phys(unit)
                    .to_rounded_px(scale_y)
                    .max(0.0) as usize)
                    .min(grid.height_px - content_height_px),
                margins: AppliedMargins::from([
                    fitted.visual.left.to_rounded_px(scale_x),
                    fitted.visual.top.to_rounded_px(scale_y),
                    fitted.visual.right.to_rounded_px(scale_x),
                    fitted.visual.bottom.to_rounded_px(scale_y),
                ]),
                canvas_overflow,
            }
        });
        output.pdf_placement = Some(LosslessPlacement {
            crop_rect,
            content_transform,
            source_clip_rect: Some(crop),
            content_scaled,
            warning_events,
            preview,
        });
    }
}

/// A rectangle on the output page's unrotated user space (origin bottom-left)
/// seen on the displayed sheet (origin top-left) under `turns` clockwise
/// quarter turns.
fn page_rect_to_display(
    rect: PdfRect,
    box_width: UserPt,
    box_height: UserPt,
    turns: i64,
) -> PdfRect {
    match turns {
        1 => PdfRect {
            x: rect.y,
            y: rect.x,
            width: rect.height,
            height: rect.width,
        },
        2 => PdfRect {
            x: (box_width - (UserPt(rect.x) + UserPt(rect.width))).get(),
            y: rect.y,
            width: rect.width,
            height: rect.height,
        },
        3 => PdfRect {
            x: (box_height - (UserPt(rect.y) + UserPt(rect.height))).get(),
            y: (box_width - (UserPt(rect.x) + UserPt(rect.width))).get(),
            width: rect.height,
            height: rect.width,
        },
        _ => PdfRect {
            x: rect.x,
            y: (box_height - (UserPt(rect.y) + UserPt(rect.height))).get(),
            width: rect.width,
            height: rect.height,
        },
    }
}

/// [`record_source_preservation`] on metadata bytes the caller holds: the
/// rewritten JSON, or `None` when the output is a spread half, which keeps no
/// compact source page.
pub(crate) fn record_source_preservation_json(
    metadata_json: &[u8],
    page: &PdfPageGeometry,
    options: &CleanupOptions,
) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    let mut metadata: CleanupMetadata = serde_json::from_slice(metadata_json)?;
    if metadata.half != PageHalf::Full {
        return Ok(None);
    }
    let crop = analysis_rect_to_pdf(
        metadata.crop_rect,
        metadata.input_width as f64,
        metadata.input_height as f64,
        metadata.rotation,
        page,
    );
    let unit = page.effective_user_unit();
    let target_width = PhysPt(
        metadata
            .matched_canvas_target_width_points
            .unwrap_or(metadata.canvas_width as f64 / metadata.render_dpi * 72.0),
    )
    .to_user(unit);
    let target_height = PhysPt(
        metadata
            .matched_canvas_target_height_points
            .unwrap_or(metadata.canvas_height as f64 / metadata.render_dpi * 72.0),
    )
    .to_user(unit);
    metadata.source_pdf_placement = if metadata.uniform_canvas {
        plan_source_preservation_from_final_placement(
            crop,
            target_width.get(),
            target_height.get(),
            &metadata,
            page,
        )
    } else {
        plan_source_preservation(crop, target_width.get(), target_height.get(), options)
    };
    Ok(Some(serde_json::to_vec(&metadata)?))
}

fn plan_source_preservation_from_final_placement(
    crop: PdfRect,
    target_width: f64,
    target_height: f64,
    metadata: &CleanupMetadata,
    page: &PdfPageGeometry,
) -> Option<LosslessPlacement> {
    if metadata.rotation != OrthogonalRotation::None
        || quarter_turns(page.rotation as f64) != 0
        || metadata.matched_canvas_intrinsic_overflow_left != 0
        || metadata.matched_canvas_intrinsic_overflow_right != 0
        || metadata.matched_canvas_intrinsic_overflow_top != 0
        || metadata.fold_clip_left != 0
        || metadata.fold_clip_right != 0
    {
        return None;
    }
    let canvas_w = metadata.canvas_width;
    let canvas_h = metadata.canvas_height;
    let content_w = metadata
        .matched_canvas_content_width
        .unwrap_or(metadata.output_width);
    let content_h = metadata
        .matched_canvas_content_height
        .unwrap_or(metadata.output_height);
    if canvas_w == 0
        || canvas_h == 0
        || content_w == 0
        || content_h == 0
        || crop.width <= 0.0
        || crop.height <= 0.0
        || metadata.placement_offset_x + content_w > canvas_w
        || metadata.placement_offset_y + content_h > canvas_h
    {
        return None;
    }
    let user_per_px_x = target_width / canvas_w as f64;
    let user_per_px_y = target_height / canvas_h as f64;
    let dest_w = content_w as f64 * user_per_px_x;
    let dest_h = content_h as f64 * user_per_px_y;
    let dest_left = metadata.placement_offset_x as f64 * user_per_px_x;
    let dest_bottom = (canvas_h - metadata.placement_offset_y - content_h) as f64 * user_per_px_y;
    let scale_x = dest_w / crop.width;
    let scale_y = dest_h / crop.height;
    if !scale_x.is_finite() || !scale_y.is_finite() || scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    let scale = scale_x.min(scale_y);
    let slack_x = (dest_w - crop.width * scale).max(0.0);
    let slack_y = (dest_h - crop.height * scale).max(0.0);
    Some(LosslessPlacement {
        crop_rect: PdfRect {
            x: 0.0,
            y: 0.0,
            width: target_width,
            height: target_height,
        },
        content_transform: Some(ContentTransform {
            scale,
            translate_x: dest_left + slack_x * 0.5 - crop.x * scale,
            translate_y: dest_bottom + slack_y * 0.5 - crop.y * scale,
        }),
        source_clip_rect: Some(crop),
        content_scaled: true,
        warning_events: Vec::new(),
        preview: None,
    })
}

fn plan_source_preservation(
    crop: PdfRect,
    target_width: f64,
    target_height: f64,
    options: &CleanupOptions,
) -> Option<LosslessPlacement> {
    let scale = (target_width / crop.width).min(target_height / crop.height);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let placed = place_box(
        PdfRect {
            x: crop.x * scale,
            y: crop.y * scale,
            width: crop.width * scale,
            height: crop.height * scale,
        },
        target_width,
        target_height,
        options.placement_for(PageHalf::Full),
        options
            .placement_anchor_for(PageHalf::Full)
            .and_then(|anchor| anchor.y_normalized),
        None,
        0.0,
    );
    Some(LosslessPlacement {
        crop_rect: PdfRect {
            x: 0.0,
            y: 0.0,
            width: target_width,
            height: target_height,
        },
        content_transform: Some(ContentTransform {
            scale,
            translate_x: -placed.x,
            translate_y: -placed.y,
        }),
        source_clip_rect: Some(crop),
        content_scaled: true,
        warning_events: Vec::new(),
        preview: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: f64, height: f64, rotation: i64) -> PdfPageGeometry {
        PdfPageGeometry {
            x_points: 0.0,
            y_points: 0.0,
            width_points: width,
            height_points: height,
            rotation,
            source_dpi: 300.0,
            user_unit: None,
        }
    }

    fn output(half: PageHalf, crop: Rect, input: (usize, usize)) -> AnalysisOutputMetadata {
        AnalysisOutputMetadata {
            half,
            source_region: crop,
            content_box: Some(crop),
            content_diagnostics: None,
            text_tone_diagnostics: None,
            crop_rect: crop,
            applied_margins: AppliedMargins::from([0.0; 4]),
            input_width: input.0,
            input_height: input.1,
            pdf_placement: None,
            print_landmarks: None,
        }
    }

    fn options(margins: [f64; 4], alignment: PageAlignment) -> CleanupOptions {
        CleanupOptions {
            page_alignment: alignment,
            margins_mm: Some(crate::MarginsMm {
                left_mm: margins[0],
                top_mm: margins[1],
                right_mm: margins[2],
                bottom_mm: margins[3],
            }),
            ..CleanupOptions::default()
        }
    }

    fn letter() -> DocumentCanvas {
        DocumentCanvas {
            width_points: 612.0,
            height_points: 792.0,
            width_px: 2550,
            height_px: 3300,
        }
    }

    #[test]
    fn abstained_content_detection_keeps_full_page_unscaled_without_matched_margins() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(0.0, 0.0, 100.0, 100.0),
            (100, 100),
        )];
        outputs[0].content_box = None;
        let options = CleanupOptions {
            dpi: 100.0,
            crop_content: true,
            match_page_size: true,
            ..options([5.08; 4], PageAlignment::TopCenter)
        };
        let canvas = DocumentCanvas {
            width_points: 72.0,
            height_points: 72.0,
            width_px: 100,
            height_px: 100,
        };
        let raster = crate::engine::output_geometry::plan_canvas_placement_for(
            100,
            100,
            100.0,
            100.0,
            false,
            &options,
            PageHalf::Full,
            &canvas,
        );
        assert!(raster.margins_unavailable);
        assert_eq!(raster.requested_margins, [0; 4]);
        plan_lossless_page(
            &mut outputs,
            &PdfPageGeometry {
                source_dpi: 100.0,
                ..page(72.0, 72.0, 0)
            },
            OrthogonalRotation::None,
            &options,
            Some(canvas),
            true,
        );
        let placement = outputs[0].pdf_placement.as_ref().unwrap();
        let preview = placement.preview.unwrap();
        assert_eq!(
            preview.margins,
            AppliedMargins::from([0.0; 4]),
            "lossless placement must omit unavailable margins just as raster placement does"
        );
        assert!(
            !placement.content_scaled,
            "abstaining must retain the full page at its original scale"
        );
        assert!(placement.content_transform.is_none());
        assert_eq!(
            (preview.content_width_px, preview.content_height_px),
            (100, 100)
        );
        assert_eq!((preview.offset_x_px, preview.offset_y_px), (0, 0));
        assert!(placement
            .warning_events
            .contains(&CleanupWarningEvent::MatchedCanvasMarginsUnavailable));
    }

    #[test]
    fn a_sheet_without_a_detected_box_reports_paper_reduction_on_both_routes() {
        let canvas = DocumentCanvas {
            width_points: 600.,
            height_points: 800.,
            width_px: 600,
            height_px: 800,
        };
        let options = CleanupOptions {
            dpi: 72.,
            crop_content: true,
            match_page_size: true,
            ..Default::default()
        };
        let raster = crate::engine::output_geometry::plan_canvas_placement_for(
            900,
            1200,
            900.,
            1200.,
            false,
            &options,
            PageHalf::Full,
            &canvas,
        );
        assert!(raster.undersized_paper);
        assert_eq!((raster.content_width, raster.content_height), (600, 800));
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(0., 0., 900., 1200.),
            (900, 1200),
        )];
        outputs[0].content_box = None;
        plan_lossless_page(
            &mut outputs,
            &page(900., 1200., 0),
            OrthogonalRotation::None,
            &options,
            Some(canvas),
            false,
        );
        let placed = outputs[0].pdf_placement.as_ref().unwrap();
        assert!((placed.content_transform.unwrap().scale - raster.paper_scale).abs() < 1e-9);
        assert!(placed.warning_events.iter().any(|e| matches!(
            e,
            CleanupWarningEvent::MatchedCanvasPaperDownscaled {
                scale_percent_tenths: 667,
                ..
            }
        )));
    }

    #[test]
    fn maps_an_analysis_rect_through_the_display_rotation() {
        let rect = Rect::new(10.0, 20.0, 30.0, 40.0);
        let upright = analysis_rect_to_pdf(
            rect,
            100.0,
            200.0,
            OrthogonalRotation::None,
            &page(612.0, 792.0, 0),
        );
        assert!((upright.x - 61.2).abs() < 1e-9 && (upright.y - 554.4).abs() < 1e-9);
        assert!((upright.width - 183.6).abs() < 1e-9 && (upright.height - 158.4).abs() < 1e-9);
        let turned = analysis_rect_to_pdf(
            rect,
            100.0,
            200.0,
            OrthogonalRotation::None,
            &page(612.0, 792.0, 90),
        );
        assert!((turned.x - 61.2).abs() < 1e-9 && (turned.y - 79.2).abs() < 1e-9);
        assert!((turned.width - 122.4).abs() < 1e-9 && (turned.height - 237.6).abs() < 1e-9);
    }

    #[test]
    fn maps_a_cleanup_rotated_spread_onto_page_halves() {
        let page = page(200.0, 100.0, 0);
        let left = analysis_rect_to_pdf(
            Rect::new(0.0, 0.0, 250.0, 1000.0),
            1000.0,
            500.0,
            OrthogonalRotation::Clockwise90,
            &page,
        );
        let right = analysis_rect_to_pdf(
            Rect::new(250.0, 0.0, 250.0, 1000.0),
            1000.0,
            500.0,
            OrthogonalRotation::Clockwise90,
            &page,
        );
        assert_eq!(
            (left.x, left.y, left.width, left.height),
            (0.0, 0.0, 200.0, 50.0)
        );
        assert_eq!(
            (right.x, right.y, right.width, right.height),
            (0.0, 50.0, 200.0, 50.0)
        );
    }

    #[test]
    fn keeps_same_scale_paper_unscaled_and_aligns_it_top_center() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(50.0, 50.0, 400.0, 500.0),
            (500, 600),
        )];
        plan_lossless_page(
            &mut outputs,
            &page(612.0, 792.0, 0),
            OrthogonalRotation::None,
            &options([5.0; 4], PageAlignment::TopCenter),
            Some(letter()),
            true,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        assert_eq!(placement.content_transform, None);
        assert!(!placement.content_scaled);
        assert!(placement.warning_events.is_empty());
        assert_eq!(placement.crop_rect.width, 612.0);
        assert_eq!(placement.crop_rect.height, 792.0);
        let preview = placement.preview.unwrap();
        assert_eq!(
            (preview.canvas_width_px, preview.canvas_height_px),
            (2550, 3300)
        );
        // Top margin 5 mm at 300 DPI, centred horizontally.
        assert_eq!(preview.offset_y_px, 59);
        let free = preview.canvas_width_px - preview.content_width_px;
        assert!(preview.offset_x_px.abs_diff(free / 2) <= 1);
    }

    #[test]
    fn measures_margins_on_a_placeholder_page_at_the_scan_resolution() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(200.0, 300.0, 1600.0, 2600.0),
            (2060, 3235),
        )];
        let geometry = PdfPageGeometry {
            source_dpi: 72.0,
            ..page(2060.0, 3235.0, 0)
        };
        plan_lossless_page(
            &mut outputs,
            &geometry,
            OrthogonalRotation::None,
            &CleanupOptions {
                dpi: 72.0,
                source_dpi: Some(72.0),
                ..options([5.0; 4], PageAlignment::TopCenter)
            },
            Some(DocumentCanvas {
                width_points: 2060.0,
                height_points: 3235.0,
                width_px: 2060,
                height_px: 3235,
            }),
            true,
        );
        let preview = outputs[0].pdf_placement.clone().unwrap().preview.unwrap();
        // A 300 dpi page placed at one pixel per point: 5 mm is 59 of its
        // pixels, as on the raster route, not the 14 a 72 dpi page has.
        assert_eq!(preview.offset_y_px, 59);
    }

    #[test]
    fn scales_a_smaller_sheet_up_to_the_canvas() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(0.0, 0.0, 250.0, 330.0),
            (250, 330),
        )];
        let uncropped = CleanupOptions {
            crop_content: false,
            ..options([0.0; 4], PageAlignment::Center)
        };
        plan_lossless_page(
            &mut outputs,
            &page(306.0, 396.0, 0),
            OrthogonalRotation::None,
            &uncropped,
            Some(letter()),
            false,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        let transform = placement.content_transform.unwrap();
        assert!(placement.content_scaled);
        assert!((transform.scale - 2.0).abs() < 1e-12);
        assert!(placement.preview.is_none());
    }

    fn points(width: f64, height: f64) -> DocumentCanvas {
        DocumentCanvas {
            width_points: width,
            height_points: height,
            width_px: width as usize,
            height_px: height as usize,
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> PdfRect {
        PdfRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_leaf_centred_on_the_canvas_is_clipped_to_the_crop_it_owns() {
        // A 200 pt spread whose leaves are cropped to 20..95 and 105..180.
        let mut outputs = [
            output(
                PageHalf::Left,
                Rect::new(20.0, 0.0, 75.0, 100.0),
                (200, 100),
            ),
            output(
                PageHalf::Right,
                Rect::new(105.0, 0.0, 75.0, 100.0),
                (200, 100),
            ),
        ];
        plan_lossless_page(
            &mut outputs,
            &page(200.0, 100.0, 0),
            OrthogonalRotation::None,
            &options([0.0; 4], PageAlignment::Center),
            Some(points(100.0, 100.0)),
            false,
        );
        let [left, right] = outputs.map(|output| output.pdf_placement.unwrap());
        // The 100 pt page box reaches 12.5 pt past the crop on both sides, onto
        // the facing leaf; the clip stays the crop.
        assert_eq!(left.content_transform, None);
        assert_eq!(left.crop_rect, rect(7.5, 0.0, 100.0, 100.0));
        assert_eq!(left.source_clip_rect, Some(rect(20.0, 0.0, 75.0, 100.0)));
        assert_eq!(right.crop_rect, rect(92.5, 0.0, 100.0, 100.0));
        assert_eq!(right.source_clip_rect, Some(rect(105.0, 0.0, 75.0, 100.0)));
        assert_eq!(
            serde_json::to_value(&left).unwrap()["sourceClipRect"],
            serde_json::json!({"x": 20.0, "y": 0.0, "width": 75.0, "height": 100.0})
        );
    }

    #[test]
    fn a_scaled_leaf_is_clipped_in_source_space() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(53.0, 48.0, 200.0, 300.0),
            (306, 396),
        )];
        let uncropped = CleanupOptions {
            crop_content: false,
            ..options([0.0; 4], PageAlignment::Center)
        };
        plan_lossless_page(
            &mut outputs,
            &page(306.0, 396.0, 0),
            OrthogonalRotation::None,
            &uncropped,
            Some(letter()),
            false,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        let transform = placement.content_transform.unwrap();
        assert!((transform.scale - 2.0).abs() < 1e-12);
        assert_eq!(placement.crop_rect, rect(0.0, 0.0, 612.0, 792.0));
        // The crop as the source page has it, not as the canvas shows it.
        let clip = placement.source_clip_rect.unwrap();
        assert!((clip.x - 53.0).abs() < 1e-9 && (clip.y - 48.0).abs() < 1e-9);
        assert!((clip.width - 200.0).abs() < 1e-9 && (clip.height - 300.0).abs() < 1e-9);
        // The transform puts it in the middle of the canvas, 400 x 600 pt.
        assert!((clip.x * transform.scale + transform.translate_x - 106.0).abs() < 1e-9);
        assert!((clip.y * transform.scale + transform.translate_y - 96.0).abs() < 1e-9);
    }

    #[test]
    fn cropped_matched_canvas_places_lossless_content_unscaled_without_paper_downscale_warning() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(150.0, 80.0, 210.0, 520.0),
            (513, 683),
        )];
        plan_lossless_page(
            &mut outputs,
            &page(513.0, 683.0, 0),
            OrthogonalRotation::None,
            &options([2.0; 4], PageAlignment::TopCenter),
            Some(points(360.0, 590.0)),
            false,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        assert!(!placement.content_scaled);
        assert_eq!(placement.content_transform, None);
        assert_eq!(placement.crop_rect.width, 360.0);
        assert_eq!(placement.crop_rect.height, 590.0);
        assert!(placement.warning_events.is_empty());
    }

    #[test]
    fn a_quarter_turned_page_is_clipped_in_its_unrotated_space() {
        // Displayed 100 x 200, stored 200 x 100 with /Rotate 90.
        let geometry = page(200.0, 100.0, 90);
        let crop = Rect::new(10.0, 20.0, 60.0, 150.0);
        let mut outputs = [output(PageHalf::Full, crop, (100, 200))];
        plan_lossless_page(
            &mut outputs,
            &geometry,
            OrthogonalRotation::None,
            &options([0.0; 4], PageAlignment::Center),
            Some(points(100.0, 200.0)),
            false,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        assert_eq!(placement.content_transform, None);
        assert_eq!(placement.crop_rect, rect(-5.0, -10.0, 200.0, 100.0));
        assert_eq!(
            placement.source_clip_rect,
            Some(rect(20.0, 10.0, 150.0, 60.0))
        );
        assert_eq!(
            placement.source_clip_rect,
            Some(analysis_rect_to_pdf(
                crop,
                100.0,
                200.0,
                OrthogonalRotation::None,
                &geometry
            ))
        );
    }

    #[test]
    fn an_output_without_a_canvas_has_no_clip() {
        let mut outputs = [output(
            PageHalf::Left,
            Rect::new(20.0, 0.0, 75.0, 100.0),
            (200, 100),
        )];
        plan_lossless_page(
            &mut outputs,
            &page(200.0, 100.0, 0),
            OrthogonalRotation::None,
            &options([0.0; 4], PageAlignment::Center),
            None,
            false,
        );
        let placement = outputs[0].pdf_placement.clone().unwrap();
        // The page box is the crop, so there is nothing outside it to clip.
        assert_eq!(placement.crop_rect, rect(20.0, 0.0, 75.0, 100.0));
        assert_eq!(placement.source_clip_rect, None);
        assert!(serde_json::to_value(&placement)
            .unwrap()
            .get("sourceClipRect")
            .is_none());
    }

    #[test]
    fn a_preserved_source_page_is_clipped_to_its_crop() {
        let crop = rect(20.0, 10.0, 75.0, 80.0);
        let placement = plan_source_preservation(
            crop,
            100.0,
            100.0,
            &options([0.0; 4], PageAlignment::Center),
        )
        .unwrap();
        // The crop fills the height and leaves 3.125 pt of canvas at each side.
        assert_eq!(placement.crop_rect, rect(0.0, 0.0, 100.0, 100.0));
        assert_eq!(placement.content_transform.unwrap().scale, 1.25);
        assert_eq!(placement.source_clip_rect, Some(crop));
    }

    #[test]
    fn reduces_a_margin_pair_that_leaves_no_content() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(0.0, 0.0, 250.0, 333.0),
            (250, 333),
        )];
        plan_lossless_page(
            &mut outputs,
            &page(60.0, 80.0, 0),
            OrthogonalRotation::None,
            &options([25.0, 1.0, 1.0, 25.0], PageAlignment::TopCenter),
            Some(DocumentCanvas {
                width_points: 60.0,
                height_points: 80.0,
                width_px: 250,
                height_px: 333,
            }),
            false,
        );
        let events = outputs[0].pdf_placement.clone().unwrap().warning_events;
        assert!(events.contains(&CleanupWarningEvent::MatchedCanvasMarginsReduced));
    }

    #[test]
    fn fits_a_margin_axis_keeping_its_ratio() {
        assert_eq!(fit_margin_axis(10.0, 20.0, 100.0), (10.0, 20.0));
        assert_eq!(fit_margin_axis(60.0, 60.0, 100.0), (50.0, 49.0));
        assert_eq!(fit_margin_axis(0.0, 0.0, 1.0), (0.0, 0.0));
    }

    #[test]
    fn places_ink_at_its_anchor_within_the_free_space() {
        let ink = |anchor| {
            alignment_offset(
                100.0,
                200.0,
                PageAlignment::Ink,
                Some((anchor, 100.0)),
                None,
            )
        };
        assert_eq!(ink(0.25), (50.0, 75.0));
        assert_eq!(ink(1.0), (50.0, 200.0));
        assert_eq!(ink(0.0), (50.0, 0.0));
        assert_eq!(
            alignment_offset(100.0, 200.0, PageAlignment::Ink, None, None),
            alignment_offset(100.0, 200.0, PageAlignment::TopCenter, None, None)
        );
    }

    #[test]
    fn places_a_quarter_turned_page_against_the_named_visual_edge() {
        let content = PdfRect {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 300.0,
        };
        let upright = place_box(
            content,
            400.0,
            500.0,
            PageAlignment::TopLeft,
            None,
            None,
            0.0,
        );
        assert_eq!((upright.x, upright.y), (100.0, -100.0));
        // Turned a quarter clockwise, the displayed top edge is the page's left.
        let turned = place_box(
            content,
            400.0,
            500.0,
            PageAlignment::TopLeft,
            None,
            None,
            90.0,
        );
        assert_eq!((turned.x, turned.y), (100.0, 100.0));
    }

    #[test]
    fn converts_matched_canvas_into_user_unit_coordinates_without_doubling() {
        let mut outputs = [output(
            PageHalf::Full,
            Rect::new(0.0, 0.0, 612.0, 792.0),
            (612, 792),
        )];
        let geometry = PdfPageGeometry {
            source_dpi: 72.0,
            user_unit: Some(2.0),
            ..page(306.0, 396.0, 0)
        };
        let canvas = DocumentCanvas {
            width_points: 612.0,
            height_points: 792.0,
            width_px: 612,
            height_px: 792,
        };
        plan_lossless_page(
            &mut outputs,
            &geometry,
            OrthogonalRotation::None,
            &CleanupOptions {
                dpi: 72.0,
                source_dpi: Some(72.0),
                crop_content: false,
                match_page_size: true,
                ..CleanupOptions::default()
            },
            Some(canvas),
            true,
        );
        let placement = outputs[0].pdf_placement.as_ref().unwrap();
        assert!(!placement.content_scaled);
        assert!(placement.content_transform.is_none());
        assert!((placement.crop_rect.width - 306.0).abs() < 1e-6);
        assert!((placement.crop_rect.height - 396.0).abs() < 1e-6);
        let preview = placement.preview.unwrap();
        assert_eq!(
            (preview.content_width_px, preview.content_height_px),
            (612, 792)
        );
        assert_eq!((preview.offset_x_px, preview.offset_y_px), (0, 0));

        let mut smaller_canvas_outputs = [output(
            PageHalf::Full,
            Rect::new(0.0, 0.0, 612.0, 792.0),
            (612, 792),
        )];
        plan_lossless_page(
            &mut smaller_canvas_outputs,
            &geometry,
            OrthogonalRotation::None,
            &CleanupOptions {
                dpi: 72.0,
                source_dpi: Some(72.0),
                crop_content: false,
                match_page_size: true,
                ..CleanupOptions::default()
            },
            Some(DocumentCanvas {
                width_points: 306.0,
                height_points: 396.0,
                width_px: 306,
                height_px: 396,
            }),
            false,
        );
        let downscaled = smaller_canvas_outputs[0].pdf_placement.as_ref().unwrap();
        assert!(downscaled.content_scaled);
        let transform = downscaled.content_transform.unwrap();
        assert!((transform.scale - 0.5).abs() < 1e-6);
        assert!((downscaled.crop_rect.width - 153.0).abs() < 1e-6);
        assert!((downscaled.crop_rect.height - 198.0).abs() < 1e-6);
        assert!(downscaled.warning_events.iter().any(|event| matches!(
            event,
            CleanupWarningEvent::MatchedCanvasPaperDownscaled {
                document_canvas_width,
                paper_width: Some(paper_width),
                ..
            } if (*document_canvas_width - 306.0).abs() < 1e-6
                && (*paper_width - 612.0).abs() < 1e-6
        )));
    }

    fn frame_anchor(x_normalized: f64, offset_points: f64) -> crate::PlacementAnchor {
        crate::PlacementAnchor {
            y_normalized: None,
            x: Some(crate::PlacementAnchorX {
                source: crate::SheetPoint {
                    x_normalized,
                    y_normalized: 0.5,
                },
                target_offset_points: offset_points,
                landmark: crate::PrintLandmarkKind::BodyLeft,
            }),
        }
    }

    #[test]
    fn a_frame_anchor_moves_ink_horizontally_inside_the_free_space() {
        let anchor = DisplayedAnchorX {
            fraction: 0.25,
            offset: -50.0,
        };
        // Usable 300 wide, content 200: target 100, landmark 50 in.
        let placed = alignment_offset(
            100.0,
            200.0,
            PageAlignment::Ink,
            None,
            Some((anchor, 200.0)),
        );
        assert_eq!(placed, (50.0, 0.0));
        let clamped = alignment_offset(
            100.0,
            200.0,
            PageAlignment::Ink,
            None,
            Some((
                DisplayedAnchorX {
                    offset: 200.0,
                    ..anchor
                },
                200.0,
            )),
        );
        assert_eq!(clamped.0, 100.0);
        let ignored = alignment_offset(
            100.0,
            200.0,
            PageAlignment::TopLeft,
            None,
            Some((anchor, 200.0)),
        );
        assert_eq!(ignored.0, 0.0);
    }

    #[test]
    fn a_frame_anchor_on_a_quarter_turned_page_moves_the_displayed_x() {
        let content = PdfRect {
            x: 100.0,
            y: 100.0,
            width: 200.0,
            height: 300.0,
        };
        let anchor = DisplayedAnchorX {
            fraction: 0.5,
            offset: 50.0,
        };
        let centred = place_box(content, 400.0, 500.0, PageAlignment::Ink, None, None, 90.0);
        let anchored = place_box(
            content,
            400.0,
            500.0,
            PageAlignment::Ink,
            None,
            Some(anchor),
            90.0,
        );
        // A quarter turn shows the page's bottom inset as the displayed left.
        assert_eq!(centred.y, 0.0);
        assert_eq!(anchored.y, -50.0);
        assert_eq!(anchored.x, centred.x);
    }

    fn landmark_offsets(geometry: PdfPageGeometry) -> Vec<usize> {
        let mut outputs = [
            output(
                PageHalf::Left,
                Rect::new(100.0, 50.0, 300.0, 400.0),
                (1000, 500),
            ),
            output(
                PageHalf::Right,
                Rect::new(600.0, 50.0, 200.0, 400.0),
                (1000, 500),
            ),
        ];
        let options = CleanupOptions {
            dpi: 72.0,
            source_dpi: Some(72.0),
            crop_content: true,
            match_page_size: true,
            page_alignment: PageAlignment::Ink,
            margins_mm: Some(crate::MarginsMm {
                left_mm: 0.0,
                top_mm: 0.0,
                right_mm: 0.0,
                bottom_mm: 0.0,
            }),
            placement_anchors: crate::PlacementAnchors {
                left: Some(frame_anchor(0.15, -100.0)),
                right: Some(frame_anchor(0.65, -100.0)),
                ..crate::PlacementAnchors::default()
            },
            ..CleanupOptions::default()
        };
        plan_lossless_page(
            &mut outputs,
            &geometry,
            OrthogonalRotation::None,
            &options,
            Some(DocumentCanvas {
                width_points: 500.0,
                height_points: 500.0,
                width_px: 500,
                height_px: 500,
            }),
            true,
        );
        outputs
            .iter()
            .map(|output| {
                output
                    .pdf_placement
                    .as_ref()
                    .unwrap()
                    .preview
                    .unwrap()
                    .offset_x_px
            })
            .collect()
    }

    #[test]
    fn unequal_lossless_crops_place_one_landmark_on_one_frame_target() {
        let geometry = PdfPageGeometry {
            source_dpi: 72.0,
            ..page(1000.0, 500.0, 0)
        };
        // Each landmark lies 50 points into its crop; the frame target is
        // 100 points left of the 250-point midpoint.
        for offset in landmark_offsets(geometry) {
            assert_eq!(offset + 50, 150);
        }
    }

    #[test]
    fn a_frame_offset_honours_user_unit_exactly_once() {
        let geometry = PdfPageGeometry {
            source_dpi: 72.0,
            user_unit: Some(2.0),
            ..page(500.0, 250.0, 0)
        };
        for offset in landmark_offsets(geometry) {
            assert_eq!(offset + 50, 150);
        }
    }

    #[test]
    fn source_preservation_places_explicit_left_margin_on_the_left_and_falls_back_on_overflow() {
        use crate::engine::output_geometry::{
            apply_canvas_metadata, geometry_output_from_cleanup_result, plan_canvas_placements,
        };
        use crate::engine::render::clean_page_with_color;
        use crate::io::png::RgbImage;
        use crate::{LayoutMode, ManualContentBoxes, NormalizedRect, OutputMode};

        let geometry = page(72.0, 72.0, 0);
        let mut gray = scan_primitives::GrayImage::new(300, 300, 240);
        let mut color = RgbImage::new(300, 300, [240, 240, 240]);
        for y in 40..220 {
            for x in 40..220 {
                gray.set(x, y, 80);
                color.set(x, y, [40, 90, 200]);
            }
        }
        let run_case = |left_mm: f64, overflow_left: usize| -> Option<LosslessPlacement> {
            let mut opts = options([left_mm, 0.0, 0.0, 0.0], PageAlignment::TopLeft);
            opts.dpi = 300.0;
            opts.source_dpi = Some(300.0);
            opts.layout = LayoutMode::Single;
            opts.output_mode = OutputMode::Color;
            opts.crop_content = true;
            opts.match_page_size = true;
            opts.normalize_illumination = false;
            opts.despeckle = false;
            opts.manual_content_boxes = ManualContentBoxes {
                full: Some(NormalizedRect {
                    x: 0.03,
                    y: 0.04,
                    width: 0.8,
                    height: 0.78,
                    rotation: OrthogonalRotation::None,
                }),
                left: None,
                right: None,
            };
            let mut result = clean_page_with_color(&gray, Some(&color), &opts, 0).unwrap();
            let output = &mut result.outputs[0];
            let left_pt = left_mm * 72.0 / 25.4;
            let left_px = (left_mm * 300.0 / 25.4).round() as usize;
            let canvas = DocumentCanvas {
                width_points: 57.60 + left_pt,
                height_points: 56.16,
                width_px: output.metadata.output_width + left_px,
                height_px: output.metadata.output_height,
            };
            let geometry_output = geometry_output_from_cleanup_result(output, &opts);
            let placement = plan_canvas_placements(&[geometry_output], &canvas)[0];
            apply_canvas_metadata(&mut output.metadata, placement, &canvas);
            output.metadata.matched_canvas_intrinsic_overflow_left = overflow_left;

            let rewritten = record_source_preservation_json(
                &serde_json::to_vec(&output.metadata).unwrap(),
                &geometry,
                &opts,
            )
            .unwrap()
            .unwrap();
            let parsed: CleanupMetadata = serde_json::from_slice(&rewritten).unwrap();
            parsed.source_pdf_placement
        };

        // 0 mm left margin: artwork starts at x = 0.
        let zero = run_case(0.0, 0).expect("0 mm case should preserve source");
        let zero_clip = zero.source_clip_rect.unwrap();
        let zero_ct = zero.content_transform.unwrap();
        let zero_x = zero_clip.x * zero_ct.scale + zero_ct.translate_x;
        assert!(zero_x.abs() < 0.25, "expected x ~ 0, got {zero_x}");

        // 4 mm left margin (11.34 pt): artwork must land at x ~ 11.34 pt, not 0.
        let four = run_case(4.0, 0).expect("4 mm case should preserve source");
        let four_clip = four.source_clip_rect.unwrap();
        let four_ct = four.content_transform.unwrap();
        let four_x = four_clip.x * four_ct.scale + four_ct.translate_x;
        let expected_left_pt = 4.0 * 72.0 / 25.4;
        assert!(
            (four_x - expected_left_pt).abs() < 0.3,
            "expected left margin ~ {expected_left_pt} pt, got {four_x} pt"
        );
        assert!(
            (four.crop_rect.width - (57.60 + expected_left_pt)).abs() < 0.01,
            "canvas width should grow by 4 mm"
        );

        // Unrepresentable clipped intrinsic overflow falls back to raster export.
        assert!(
            run_case(4.0, 12).is_none(),
            "clipped intrinsic overflow must fall back to raster instead of shifting content"
        );
    }

    #[test]
    fn lossless_absorbs_small_overflow_into_margins_like_raster() {
        let geom = page(400.0, 600.0, 0);
        let opts = CleanupOptions {
            dpi: 300.0,
            crop_content: true,
            match_page_size: true,
            ..options([10.0; 4], PageAlignment::Center)
        };
        let margin_pt = 20.0 * 72.0 / 25.4;
        // Canvas inner width is 300 pt; 10 mm each side gives 25% cap = 14.17 pt > 2.5 pt.
        let canvas_w = 300.0 + margin_pt;
        let canvas_h = 400.0 + margin_pt;
        let canvas = DocumentCanvas {
            width_points: canvas_w,
            height_points: canvas_h,
            width_px: (canvas_w / 72.0 * 300.0).round() as usize,
            height_px: (canvas_h / 72.0 * 300.0).round() as usize,
        };
        let run = |content_w_pt: f64| {
            let mut outputs = vec![output(
                PageHalf::Full,
                Rect::new(200.0, 500.0, content_w_pt * 10.0, 4000.0),
                (4000, 6000),
            )];
            plan_lossless_page(
                &mut outputs,
                &geom,
                OrthogonalRotation::None,
                &opts,
                Some(canvas),
                true,
            );
            outputs.pop().unwrap().pdf_placement.unwrap()
        };

        // 2.0 pt overflow (<= 2.5 pt and <= 25% of 56.7 pt margins): absorbed, no scale, reported margin adjustment.
        let absorbed = run(302.0);
        assert!(
            !absorbed.content_scaled,
            "2.0 pt overflow should be absorbed into margins without scaling"
        );
        assert!(
            absorbed.content_transform.is_none(),
            "absorbed page must stay unscaled"
        );
        assert!(
            absorbed.warning_events == [CleanupWarningEvent::MatchedCanvasMarginsReduced],
            "absorbed page must report only the margin adjustment: {:?}",
            absorbed.warning_events
        );

        // 4.0 pt overflow (> 2.5 pt): scaled uniformly into untrimmed inner width with scale_percent_tenths.
        let fitted = run(304.0);
        assert!(fitted.content_scaled, "4.0 pt overflow must scale down");
        let transform = fitted.content_transform.expect("expected transform");
        assert!((cropped_fit(canvas, &opts, 304., 400.) - transform.scale).abs() < 1e-9);
        let expected_scale = 300.0 / 304.0;
        assert!(
            (transform.scale - expected_scale).abs() < 1e-3,
            "scale {} != expected {}",
            transform.scale,
            expected_scale
        );
        assert!(fitted.warning_events.iter().any(|event| matches!(
            event,
            CleanupWarningEvent::MatchedCanvasContentFitted {
                scale_percent_tenths: Some(tenths),
                ..
            } if (*tenths - (expected_scale * 1000.0).round() as i64).abs() <= 1
        )));

        // Rotated 90-degree sheet swaps axes and still absorbs 2.0 pt overflow on visual width.
        let rotated_geom = page(600.0, 400.0, 90);
        let mut rot_outputs = vec![output(
            PageHalf::Full,
            Rect::new(200.0, 500.0, 3020.0, 4000.0),
            (4000, 6000),
        )];
        plan_lossless_page(
            &mut rot_outputs,
            &rotated_geom,
            OrthogonalRotation::None,
            &opts,
            Some(canvas),
            true,
        );
        let rot_absorbed = rot_outputs.pop().unwrap().pdf_placement.unwrap();
        assert!(
            !rot_absorbed.content_scaled
                && rot_absorbed.warning_events
                    == [CleanupWarningEvent::MatchedCanvasMarginsReduced],
            "rotated 2.0 pt overflow must also be absorbed without scaling"
        );
    }
}
