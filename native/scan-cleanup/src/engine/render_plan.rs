//! Shared analysis/render planning. Both paths consume these exact region and
//! margin decisions so classification and cleanup cannot drift.

use crate::{
    content::{checked_content_with_margins_for_dimensions, ContentResult},
    dewarp::DewarpModel,
    engine::render::PageHalf,
    split::{FoldBand, LayoutClassification, SplitResult},
    LayoutMode,
};
use scan_primitives::{Affine, Point, Rect};

/// The final cleanup mapping in rotated-source coordinates.
///
/// `DewarpOptions` points are serialized in source-rotated page coordinates.
/// The renderer first moves those points into the page region and applies the
/// deskew affine. The resulting cylindrical model therefore lives in deskewed
/// region coordinates. Mapping an output point back to the source reverses the
/// crop placement, cylindrical dewarp, deskew, and region placement in that
/// order, without an intermediate full-resolution raster.
#[derive(Clone, Debug)]
pub(crate) struct ComposedRenderPlan {
    region: Rect,
    deskew_forward: Affine,
    deskew_inverse: Affine,
    dewarp: Option<DewarpModel>,
    canvas_width: usize,
    canvas_height: usize,
    output_rect: Rect,
    lattice: Option<OutputLattice>,
}

/// An enlarged output grid over a leaf's base output rectangle. Final-grid
/// edge coordinate `X` lies at base edge coordinate `X / scale`, so the
/// enlarged grid covers the base grid's edges exactly; `window` is the
/// integer final-grid rectangle this plan rasterizes (the whole leaf, or a
/// tile of it on the same lattice).
#[derive(Clone, Copy, Debug)]
struct OutputLattice {
    scale_x: f64,
    scale_y: f64,
    window_x: f64,
    window_y: f64,
    window_width: usize,
    window_height: usize,
}

impl ComposedRenderPlan {
    pub(crate) fn new(
        region: Rect,
        deskew_forward: Affine,
        deskew_inverse: Affine,
        dewarp: Option<DewarpModel>,
        canvas_width: usize,
        canvas_height: usize,
        output_rect: Rect,
    ) -> Self {
        Self {
            region,
            deskew_forward,
            deskew_inverse,
            dewarp,
            canvas_width,
            canvas_height,
            output_rect,
            lattice: None,
        }
    }

    /// The same mapping rasterized on an enlarged lattice. `leaf_rect` is the
    /// whole leaf's base output rectangle, `scale` the exact final-to-base
    /// ratio per axis, and `window` the integer final-grid rectangle to
    /// render. Only the affine form is enlarged.
    pub(crate) fn enlarged(
        region: Rect,
        deskew_forward: Affine,
        deskew_inverse: Affine,
        leaf_rect: Rect,
        scale: (f64, f64),
        window: Rect,
    ) -> Self {
        Self {
            region,
            deskew_forward,
            deskew_inverse,
            dewarp: None,
            canvas_width: 0,
            canvas_height: 0,
            output_rect: leaf_rect,
            lattice: Some(OutputLattice {
                scale_x: scale.0,
                scale_y: scale.1,
                window_x: window.x,
                window_y: window.y,
                window_width: window.width.max(1.0) as usize,
                window_height: window.height.max(1.0) as usize,
            }),
        }
    }

    pub(crate) fn has_dewarp(&self) -> bool {
        self.dewarp.is_some()
    }

    pub(crate) fn is_enlarged(&self) -> bool {
        self.lattice.is_some()
    }

    /// The source rectangle this plan's leaf owns. An enlarged sampler keeps
    /// every tap inside it, so a leaf never reads across a split gutter.
    pub(crate) fn region(&self) -> Rect {
        self.region
    }

    pub(crate) fn output_rect(&self) -> Rect {
        self.output_rect
    }

    pub(crate) fn output_width(&self) -> usize {
        self.lattice.map_or_else(
            || self.output_rect.width.ceil().max(1.0) as usize,
            |lattice| lattice.window_width,
        )
    }

    pub(crate) fn output_height(&self) -> usize {
        self.lattice.map_or_else(
            || self.output_rect.height.ceil().max(1.0) as usize,
            |lattice| lattice.window_height,
        )
    }

    /// Exact affine form of the composed inverse mapping when no cylindrical
    /// stage is present. This preserves the optimized affine rasterizer while
    /// keeping the mapping definition in one plan. It maps output edge
    /// coordinates to source edge coordinates; samplers add the half-pixel
    /// centre themselves.
    pub(crate) fn affine_inverse(&self) -> Option<Affine> {
        self.dewarp.is_none().then(|| {
            let to_base = self.lattice.map_or(Affine::IDENTITY, |lattice| {
                Affine::translation(lattice.window_x, lattice.window_y).then(Affine::scaling(
                    1.0 / lattice.scale_x,
                    1.0 / lattice.scale_y,
                ))
            });
            to_base
                .then(Affine::translation(self.output_rect.x, self.output_rect.y))
                .then(self.deskew_inverse)
                .then(Affine::translation(self.region.x, self.region.y))
        })
    }

    /// Raw affine coefficients matching [`Self::output_to_source`] bit-for-bit
    /// when no cylindrical dewarp is active, so row-hoisted mask rasterization
    /// avoids redundant per-pixel option checks and repeated transforms.
    #[allow(clippy::type_complexity)]
    pub(crate) fn affine_output_to_source_parts(
        &self,
    ) -> Option<(Affine, Rect, Rect, Option<(f64, f64, f64, f64)>)> {
        self.dewarp.is_none().then(|| {
            (
                self.deskew_inverse,
                self.output_rect,
                self.region,
                self.lattice.map(|lattice| {
                    (
                        lattice.window_x,
                        lattice.window_y,
                        lattice.scale_x,
                        lattice.scale_y,
                    )
                }),
            )
        })
    }

    /// The source array position under an output pixel. The unenlarged plan
    /// keeps its established corner convention; an enlarged lattice maps the
    /// pixel centre, so a coarse mask lands where the enlarged gray samples it.
    pub(crate) fn output_pixel_to_source(&self, output: Point) -> Option<Point> {
        if self.lattice.is_none() {
            return self.output_to_source(output);
        }
        let source = self.output_to_source(Point::new(output.x + 0.5, output.y + 0.5))?;
        Some(Point::new(source.x - 0.5, source.y - 0.5))
    }

    pub(crate) fn output_to_source(&self, output: Point) -> Option<Point> {
        let canvas = match self.lattice {
            None => Point::new(output.x + self.output_rect.x, output.y + self.output_rect.y),
            Some(lattice) => Point::new(
                (output.x + lattice.window_x) / lattice.scale_x + self.output_rect.x,
                (output.y + lattice.window_y) / lattice.scale_y + self.output_rect.y,
            ),
        };
        let deskewed = if let Some(model) = &self.dewarp {
            if canvas.x < 0.0
                || canvas.y < 0.0
                || canvas.x > self.canvas_width as f64
                || canvas.y > self.canvas_height as f64
            {
                return None;
            }
            model.map_unit_to_source(
                canvas.x / self.canvas_width.max(1) as f64,
                canvas.y / self.canvas_height.max(1) as f64,
            )?
        } else {
            canvas
        };
        let local = self.deskew_inverse.apply(deskewed);
        Some(Point::new(local.x + self.region.x, local.y + self.region.y))
    }

    pub(crate) fn source_to_output(&self, source: Point) -> Option<Point> {
        let local = Point::new(source.x - self.region.x, source.y - self.region.y);
        let deskewed = self.deskew_forward.apply(local);
        let canvas = if let Some(model) = &self.dewarp {
            let unit = model.map_source_to_unit_approx(deskewed)?;
            Point::new(
                unit.x * self.canvas_width as f64,
                unit.y * self.canvas_height as f64,
            )
        } else {
            deskewed
        };
        let base = Point::new(canvas.x - self.output_rect.x, canvas.y - self.output_rect.y);
        Some(self.lattice.map_or(base, |lattice| {
            Point::new(
                base.x * lattice.scale_x - lattice.window_x,
                base.y * lattice.scale_y - lattice.window_y,
            )
        }))
    }
}

/// The resolution a low-DPI continuous-tone B&W leaf is enlarged towards
/// before thresholding: the source's tone transitions place a finer one-bit
/// contour than its own grid can.
pub(crate) const BILEVEL_ENLARGEMENT_TARGET_DPI: f64 = 600.0;
/// Below this gain the extra work buys no visible contour.
pub(crate) const BILEVEL_ENLARGEMENT_MIN_SCALE: f64 = 1.25;
/// A 150 dpi scan or preview reaches the target. A coarser raster stops at
/// four times its own grid: past that its working set grows with the square
/// of the scale while the contour it can place no longer sharpens.
pub(crate) const BILEVEL_ENLARGEMENT_MAX_SCALE: f64 = 4.0;
/// One enlarged leaf's pixel budget. Otsu's working set at this size (two
/// gray planes, the smoothed plane, local extrema and the component stages)
/// stays inside the per-page resident budget on desktop and in WASM.
pub(crate) const BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS: u64 = 24_000_000;

/// Whether a page's options leave room for an enlarged bilevel grid: the
/// Otsu route (Auto resolves to it) on a continuous-tone source, outside OCR,
/// matched document canvases and cylindrical dewarp. The output mode and the
/// leaf's own size decide the rest.
pub(crate) fn bilevel_enlargement_route(
    binarization: crate::BinarizationMode,
    match_page_size: bool,
    ocr: bool,
    source_has_bilevel_layer: bool,
    dewarp: bool,
) -> bool {
    matches!(
        binarization,
        crate::BinarizationMode::Auto | crate::BinarizationMode::Otsu
    ) && !match_page_size
        && !ocr
        && !source_has_bilevel_layer
        && !dewarp
}

/// The final grid of a leaf: its exact per-axis scale and dimensions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BilevelEnlargement {
    pub(crate) scale_x: f64,
    pub(crate) scale_y: f64,
    pub(crate) width: usize,
    pub(crate) height: usize,
}

impl BilevelEnlargement {
    /// The enlarged grid's isotropic resolution, derived from the longer axis
    /// so rounding error on the shorter axis never magnifies physical extent
    /// across extreme aspect ratios.
    pub(crate) fn render_dpi(self, dpi: f64) -> f64 {
        let scale = if self.width >= self.height {
            self.scale_x
        } else {
            self.scale_y
        };
        dpi * scale
    }
}

/// The enlarged grid admitted for a `width` x `height` leaf at `dpi`, or
/// `None` when the leaf stays on its own grid. Callers decide eligibility;
/// this owns only the arithmetic and the memory and dimension caps, so the
/// renderer and the resource planner agree on every leaf.
pub(crate) fn admit_bilevel_enlargement(
    dpi: f64,
    width: usize,
    height: usize,
    max_pixels: u64,
    max_dimension: u32,
) -> Option<BilevelEnlargement> {
    if !dpi.is_finite() || dpi <= 0.0 || width == 0 || height == 0 {
        return None;
    }
    if dpi >= BILEVEL_ENLARGEMENT_TARGET_DPI - 1.0 {
        return None;
    }
    let pixel_cap = max_pixels.min(BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS) as f64;
    let (width_f, height_f) = (width as f64, height as f64);
    let scale = (BILEVEL_ENLARGEMENT_TARGET_DPI / dpi)
        .min(BILEVEL_ENLARGEMENT_MAX_SCALE)
        .min((pixel_cap / (width_f * height_f)).sqrt())
        .min(f64::from(max_dimension) / width_f.max(height_f));
    if !scale.is_finite() || scale < BILEVEL_ENLARGEMENT_MIN_SCALE {
        return None;
    }
    let fits = |final_width: f64, final_height: f64| {
        final_width * final_height <= pixel_cap
            && final_width.max(final_height) <= f64::from(max_dimension)
    };
    let (mut final_width, mut final_height) = (
        (width_f * scale).round().max(1.0),
        (height_f * scale).round().max(1.0),
    );
    if !fits(final_width, final_height) {
        final_width = (width_f * scale).floor().max(1.0);
        final_height = (height_f * scale).floor().max(1.0);
    }
    let (scale_x, scale_y) = (final_width / width_f, final_height / height_f);
    (fits(final_width, final_height) && scale_x.min(scale_y) >= BILEVEL_ENLARGEMENT_MIN_SCALE)
        .then_some(BilevelEnlargement {
            scale_x,
            scale_y,
            width: final_width as usize,
            height: final_height as usize,
        })
}

pub(crate) fn content_result_for_dimensions(
    width: usize,
    height: usize,
    dpi: f64,
    content: Option<Rect>,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
) -> Result<ContentResult, String> {
    checked_content_with_margins_for_dimensions(
        width,
        height,
        dpi,
        content,
        margins_mm,
        margins_pixels,
    )
}

fn leaf_edges(width: usize, cutter: f64, band: FoldBand) -> (f64, f64) {
    let cutter = cutter.round().clamp(1.0, width.saturating_sub(1) as f64);
    // The fold the cutter runs through is not page, so both leaves stop at
    // their near edge. The cutter stays put: moving it would hand one leaf
    // material the other leaf had already been assigned.
    let (fold_left, fold_right) = band.edges(cutter, width);
    let left_edge = fold_left.round().clamp(1.0, cutter);
    let right_edge = fold_right
        .round()
        .clamp(cutter, width.saturating_sub(1) as f64);
    (left_edge, right_edge)
}

/// Widths retained on the upright grid by a known split. Until a split is
/// measured, review has only the nominal half-sheet dimensions.
pub fn planned_leaf_widths(options: &crate::CleanupOptions, width: usize) -> (f64, f64) {
    let w = width as f64;
    let Some(cutter) = options.resolved_split_x(width).filter(|_| width >= 2) else {
        return (w / 2., w / 2.);
    };
    let band = options
        .sealed_leaf_boundaries()
        .map_or_else(FoldBand::default, |edges| {
            FoldBand::sealed(
                cutter,
                edges.left_end_x_normalized * w,
                edges.right_start_x_normalized * w,
            )
        });
    let (left, right) = leaf_edges(width, cutter, band);
    (left, w - right)
}

pub(crate) fn output_regions(
    width: usize,
    height: usize,
    split: &SplitResult,
    layout: LayoutMode,
) -> Vec<(Rect, PageHalf)> {
    let full = Rect::new(0.0, 0.0, width as f64, height as f64);
    let Some(cutter) = split.cutter_x else {
        return vec![(full, PageHalf::Full)];
    };
    // A cutter needs a pixel on each side; below two columns the clamp bounds
    // invert and there is nothing to split.
    if width < 2 {
        return vec![(full, PageHalf::Full)];
    }
    let (left_edge, right_edge) = leaf_edges(width, cutter, split.diagnostics.fold_band);
    let left = Rect::new(0.0, 0.0, left_edge, height as f64);
    let right = Rect::new(right_edge, 0.0, width as f64 - right_edge, height as f64);
    match split.classification {
        LayoutClassification::TwoPageSpread => {
            vec![(left, PageHalf::Left), (right, PageHalf::Right)]
        }
        LayoutClassification::PageWithOffcut => {
            if matches!(layout, LayoutMode::KeepLeft)
                || !matches!(layout, LayoutMode::KeepRight) && left.width >= right.width
            {
                vec![(left, PageHalf::Left)]
            } else {
                vec![(right, PageHalf::Right)]
            }
        }
        LayoutClassification::SingleUncutPage => vec![(full, PageHalf::Full)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deskew(width: f64, height: f64, degrees: f64) -> (Affine, Affine) {
        let forward = Affine::translation(-width * 0.5, -height * 0.5)
            .then(Affine::rotation_radians(-degrees.to_radians()))
            .then(Affine::translation(width * 0.5, height * 0.5));
        (forward, forward.inverse().unwrap())
    }

    fn assert_close(left: Point, right: Point) {
        assert!(
            (left.x - right.x).abs() < 1e-9 && (left.y - right.y).abs() < 1e-9,
            "{left:?} != {right:?}",
        );
    }

    #[test]
    fn enlarged_lattice_lands_on_the_leaf_edges_exactly() {
        let region = Rect::new(37.0, 0.0, 400.0, 600.0);
        let leaf = Rect::new(12.25, 8.5, 301.0, 455.0);
        let grid = admit_bilevel_enlargement(200.0, 301, 455, u64::MAX, 100_000).unwrap();
        assert_eq!((grid.width, grid.height), (903, 1_365));
        let (forward, inverse) = deskew(region.width, region.height, 1.3);
        let plan = ComposedRenderPlan::enlarged(
            region,
            forward,
            inverse,
            leaf,
            (grid.scale_x, grid.scale_y),
            Rect::new(0.0, 0.0, grid.width as f64, grid.height as f64),
        );
        let base = ComposedRenderPlan::new(region, forward, inverse, None, 400, 600, leaf);
        assert_eq!((plan.output_width(), plan.output_height()), (903, 1_365));
        // The final grid's far edge is the base grid's far edge.
        for (final_point, base_point) in [
            (Point::new(0.0, 0.0), Point::new(0.0, 0.0)),
            (Point::new(903.0, 1_365.0), Point::new(301.0, 455.0)),
            (Point::new(451.5, 682.5), Point::new(150.5, 227.5)),
        ] {
            let source = plan.output_to_source(final_point).unwrap();
            assert_close(source, base.output_to_source(base_point).unwrap());
            assert_close(plan.affine_inverse().unwrap().apply(final_point), source);
            assert_close(plan.source_to_output(source).unwrap(), final_point);
        }
        // An output pixel's centre lands on its source sample position.
        let centre = plan.output_pixel_to_source(Point::new(0.0, 0.0)).unwrap();
        let edge = plan
            .output_to_source(Point::new(0.5, 0.5))
            .map(|point| Point::new(point.x - 0.5, point.y - 0.5))
            .unwrap();
        assert_close(centre, edge);
    }

    #[test]
    fn an_enlarged_tile_samples_the_full_leaf_lattice() {
        let region = Rect::new(0.0, 0.0, 500.0, 700.0);
        let leaf = Rect::new(3.0, 4.75, 480.0, 690.0);
        let grid = admit_bilevel_enlargement(150.0, 480, 690, u64::MAX, 100_000).unwrap();
        let (forward, inverse) = deskew(region.width, region.height, -0.7);
        let full = ComposedRenderPlan::enlarged(
            region,
            forward,
            inverse,
            leaf,
            (grid.scale_x, grid.scale_y),
            Rect::new(0.0, 0.0, grid.width as f64, grid.height as f64),
        );
        let tile = ComposedRenderPlan::enlarged(
            region,
            forward,
            inverse,
            leaf,
            (grid.scale_x, grid.scale_y),
            Rect::new(613.0, 1_021.0, 257.0, 199.0),
        );
        assert_eq!((tile.output_width(), tile.output_height()), (257, 199));
        for point in [
            Point::new(0.5, 0.5),
            Point::new(17.5, 3.5),
            Point::new(256.5, 198.5),
        ] {
            let in_full = Point::new(point.x + 613.0, point.y + 1_021.0);
            assert_close(
                tile.affine_inverse().unwrap().apply(point),
                full.affine_inverse().unwrap().apply(in_full),
            );
        }
    }

    #[test]
    fn admission_respects_gain_resolution_and_memory_caps() {
        // The target, and its minimum useful gain.
        let grid = admit_bilevel_enlargement(200.0, 1_000, 1_500, u64::MAX, 100_000).unwrap();
        assert_eq!((grid.width, grid.height), (3_000, 4_500));
        assert!(admit_bilevel_enlargement(480.0, 100, 100, u64::MAX, 100_000).is_some());
        assert!(admit_bilevel_enlargement(500.0, 100, 100, u64::MAX, 100_000).is_none());
        assert!(admit_bilevel_enlargement(599.5, 100, 100, u64::MAX, 100_000).is_none());
        assert!(admit_bilevel_enlargement(f64::NAN, 100, 100, u64::MAX, 100_000).is_none());
        // A raster coarser than 150 dpi stops at four times its own grid.
        let coarse = admit_bilevel_enlargement(75.0, 246, 403, u64::MAX, 100_000).unwrap();
        assert_eq!((coarse.width, coarse.height), (984, 1_612));
        // The leaf budget scales a large leaf down rather than past it.
        let capped = admit_bilevel_enlargement(200.0, 3_000, 4_000, u64::MAX, 100_000).unwrap();
        assert!((capped.width * capped.height) as u64 <= BILEVEL_ENLARGEMENT_MAX_LEAF_PIXELS);
        assert!(capped.scale_x >= BILEVEL_ENLARGEMENT_MIN_SCALE && capped.scale_x < 1.5);
        assert!(admit_bilevel_enlargement(200.0, 5_000, 5_000, u64::MAX, 100_000).is_none());
        // The caller's pixel and dimension guardrails bind too.
        let pixels = admit_bilevel_enlargement(150.0, 600, 800, 2_000_000, 100_000).unwrap();
        assert!((pixels.width * pixels.height) as u64 <= 2_000_000);
        assert!(admit_bilevel_enlargement(150.0, 600, 800, 500_000, 100_000).is_none());
        let tall = admit_bilevel_enlargement(200.0, 500, 9_000, u64::MAX, 20_000).unwrap();
        assert!(tall.height <= 20_000 && tall.scale_y > 2.2);
        // Each axis keeps its own exact ratio of final to base pixels.
        let odd = admit_bilevel_enlargement(170.0, 333, 517, u64::MAX, 100_000).unwrap();
        assert_eq!(odd.scale_x, odd.width as f64 / 333.0);
        assert_eq!(odd.scale_y, odd.height as f64 / 517.0);
    }
}
