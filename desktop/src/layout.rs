//! The viewport planner (section 5.1): pure geometry, no GPUI and no engine.
//! Page boxes come from the engine's page geometry. Layout units are logical
//! pixels; at scale 1 one PDF point (times UserUnit) is one logical pixel, as
//! in the Electron reader. Device pixels are layout units times the window's
//! scale factor. Projections between scroll offsets and page anchors are
//! ported from `pdfViewportGeometry.ts` and checked against goldens recorded
//! from it (W3, `tests/fixtures/viewport-geometry.json`).
//!
//! Rows hold one page, or two in the facing modes (M15, goldens in
//! `tests/fixtures/viewport-geometry-facing.json`). The browser's physical
//! scroll segments are not ported: scroll offsets are `f64` here, so the
//! viewport origin of a very long document stays exact without them (W1).
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The frame around and between pages, in layout units at scale 1.
pub const GUTTER: f64 = 20.0;
pub const WHITEBOARD_STRIP_HEIGHT: f64 = 36.0;
pub const ZOOM_MIN: f64 = 0.1;
pub const ZOOM_MAX: f64 = 64.0;
const ZOOM_STEP: f64 = 0.25;
const ZOOM_MULTIPLICATIVE_HIGH: f64 = 10.0;
/// Maximum width-equalization scale factor (`PAGE_WIDTH_EQUALIZATION_MAX_FACTOR` in Stable).
pub const EQUALIZE_MAX_FACTOR: f64 = 8.0;

/// `Math.min(Math.max(value, low), high)`: unlike `f64::clamp` it never
/// panics when `low > high`, and then yields `high`, as the TypeScript does.
fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

fn non_negative_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn positive_or_one(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

/// Rounds a length down to the device-pixel grid of `step` (one device
/// pixel in layout units), absorbing only arithmetic drift.
pub fn snap(value: f64, step: Option<f64>) -> f64 {
    let Some(step) = step.filter(|step| step.is_finite() && *step > 0.0) else {
        return value;
    };
    if !value.is_finite() || value <= 0.0 {
        return step;
    }
    let steps_per_pixel = 1.0 / step;
    let steps = value * steps_per_pixel;
    (steps + 4.0 * f64::EPSILON * steps).floor().max(1.0) / steps_per_pixel
}

/// A quarter turn count: 0, 90, 180 or 270 degrees.
pub fn quarter(degrees: i64) -> u16 {
    (degrees.rem_euclid(360) / 90 * 90) as u16
}

/// One page as the engine reports it: the crop box in PDF user space, its
/// /Rotate and /UserUnit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageBox {
    pub view_box: [f64; 4],
    pub rotation: u16,
    pub user_unit: f64,
}

impl PageBox {
    /// The page's size in layout units at scale 1, turned by the page
    /// rotation plus the view rotation.
    pub fn turned_size(&self, view_rotation: u16) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.view_box;
        let (width, height) = ((x1 - x0) * self.user_unit, (y1 - y0) * self.user_unit);
        if (self.rotation + view_rotation) % 180 == 90 {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// The PDF-to-device transform of a page raster, as `createPdfPageViewport`
/// computes it: `scale` is device pixels per point, `rotation` the total
/// quarter turn. Returns the matrix and the raster's unrounded size.
pub fn page_transform(
    view_box: [f64; 4],
    user_unit: f64,
    scale: f64,
    rotation: u16,
) -> ([f64; 6], f64, f64) {
    let [x0, y0, x1, y1] = view_box;
    let total = scale * user_unit;
    let (page_width, page_height) = (x1 - x0, y1 - y0);
    let swaps = rotation % 180 == 90;
    let width = non_negative_zero((if swaps { page_height } else { page_width }) * total);
    let height = non_negative_zero((if swaps { page_width } else { page_height }) * total);
    let [a, b, c, d] = match rotation {
        90 => [0.0, total, total, 0.0],
        180 => [-total, 0.0, 0.0, total],
        270 => [0.0, -total, -total, 0.0],
        _ => [total, 0.0, 0.0, -total],
    };
    let (corner0_x, corner0_y) = (a * x0 + c * y0, b * x0 + d * y0);
    let (corner1_x, corner1_y) = (a * x1 + c * y1, b * x1 + d * y1);
    let e = non_negative_zero(0.0 - corner0_x.min(corner1_x));
    let f = non_negative_zero(0.0 - corner0_y.min(corner1_y));
    let matrix = [a, b, c, d, e, f].map(non_negative_zero);
    (matrix, width, height)
}

/// A page box snapped to the device grid and the raster size behind it,
/// as `resolvePdfPagePixelGrid` sizes pages, layers and canvases.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelGrid {
    pub css_width: f64,
    pub css_height: f64,
    pub pixel_width: u32,
    pub pixel_height: u32,
}

pub fn pixel_grid(raw_width: f64, raw_height: f64, output_scale: f64) -> PixelGrid {
    let output_scale = positive_or_one(output_scale);
    let step = Some(1.0 / output_scale);
    let css_width = snap(raw_width, step);
    let css_height = snap(raw_height, step);
    PixelGrid {
        css_width,
        css_height,
        pixel_width: (css_width * output_scale)
            .round()
            .clamp(1.0, f64::from(u32::MAX)) as u32,
        pixel_height: (css_height * output_scale)
            .round()
            .clamp(1.0, f64::from(u32::MAX)) as u32,
    }
}

pub fn clamp_manual_zoom(value: f64) -> f64 {
    clamp(
        if value.is_finite() { value } else { 1.0 },
        ZOOM_MIN,
        ZOOM_MAX,
    )
}

pub fn clamp_fit_scale(value: f64) -> f64 {
    clamp_manual_zoom(value)
}

/// One zoom command step. Below actual size and above 1000% it scales
/// multiplicatively by the same quarter-page ratio; the inverse step returns
/// to the same scale.
pub fn step_zoom(scale: f64, direction: i8) -> f64 {
    let ratio = 1.0 - ZOOM_STEP;
    let next = if direction > 0 {
        if scale >= ZOOM_MULTIPLICATIVE_HIGH {
            scale / ratio
        } else {
            (scale / ratio).min(scale + ZOOM_STEP)
        }
    } else if scale > ZOOM_MULTIPLICATIVE_HIGH {
        (scale * ratio).max(ZOOM_MULTIPLICATIVE_HIGH)
    } else {
        (scale * ratio).max(scale - ZOOM_STEP)
    };
    clamp_manual_zoom(next)
}

/// D48: Continuous Fit Width (with equalize off) ignores extreme width outliers
/// wider than `2x` the median row width of each row shape, inclusive within a
/// small floating-point tolerance (`1e-6`). Keeps portrait+landscape A4 (1.41x)
/// and A4+A3 foldouts (2x) inside Fit Width while preventing a few wrong-DPI
/// oversized scans from shrinking an entire document.
pub const FIT_WIDTH_OUTLIER_FACTOR: f64 = 2.0;
/// D48: Maximum aspect-ratio deviation (`±10%` of the document's median page
/// aspect `h / w`) for a `> 2x` width outlier to be treated as a same-shape
/// wrong-DPI scan and downscaled view-only to the median page width in
/// continuous layout.
pub const SAME_SHAPE_OUTLIER_ASPECT_TOLERANCE: f64 = 0.10;
const FIT_WIDTH_OUTLIER_EPSILON: f64 = 1e-6;

/// Standard median of positive finite values (average of the two middle items
/// when the count is even).
fn median_positive(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

/// Scales same-shape extreme width outliers (`width > 2x` median page width and
/// aspect ratio `h / w` within `±10%` of the median page aspect) down to the
/// median page width (view-only per-page scale factors, D48). Genuine wide
/// foldouts with different aspect ratios stay at scale `1.0`.
pub fn normalize_same_shape_outlier_pages(pages: &[(f64, f64)]) -> (Vec<(f64, f64)>, Vec<f64>) {
    let mut widths: Vec<f64> = pages
        .iter()
        .map(|&(w, _)| w)
        .filter(|w| w.is_finite() && *w > 0.0)
        .collect();
    let mut aspects: Vec<f64> = pages
        .iter()
        .filter_map(|&(w, h)| {
            (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some(h / w)
        })
        .collect();
    if widths.is_empty() || aspects.is_empty() {
        return (pages.to_vec(), vec![1.0; pages.len()]);
    }
    let median_w = median_positive(&mut widths);
    let median_aspect = median_positive(&mut aspects);
    let width_cap = median_w * FIT_WIDTH_OUTLIER_FACTOR * (1.0 + FIT_WIDTH_OUTLIER_EPSILON);
    let min_aspect =
        median_aspect * (1.0 - SAME_SHAPE_OUTLIER_ASPECT_TOLERANCE - FIT_WIDTH_OUTLIER_EPSILON);
    let max_aspect =
        median_aspect * (1.0 + SAME_SHAPE_OUTLIER_ASPECT_TOLERANCE + FIT_WIDTH_OUTLIER_EPSILON);
    let mut sizes = Vec::with_capacity(pages.len());
    let mut scales = Vec::with_capacity(pages.len());
    for &(w, h) in pages {
        let factor = if w.is_finite()
            && h.is_finite()
            && w > width_cap
            && h > 0.0
            && (min_aspect..=max_aspect).contains(&(h / w))
        {
            median_w / w
        } else {
            1.0
        };
        sizes.push((w * factor, h * factor));
        scales.push(factor);
    }
    (sizes, scales)
}

/// Computes the continuous Fit Width base row width `(columns, base_width)` for
/// each row shape in order of first occurrence.
///
/// When `ignore_outliers` is true (equalize off, D48), each shape's base width
/// is the widest row `<= 2x` that shape's median row width (inclusive with a
/// small float tolerance). Wider rows do not shrink the Fit Width scale and
/// scroll sideways instead. When `ignore_outliers` is false (equalize on),
/// every row contributes its widest width.
fn continuous_fit_width_shapes(
    widths: &[f64],
    view_mode: ViewMode,
    ignore_outliers: bool,
) -> Vec<(usize, f64)> {
    let total = widths.len();
    let mut grouped: Vec<(usize, Vec<f64>)> = Vec::new();
    for (start, end) in view_mode.rows(total) {
        let columns = end - start + 1;
        let width: f64 = (start..=end)
            .map(|p| widths.get(p - 1).copied().unwrap_or(0.0))
            .filter(|w| w.is_finite() && *w > 0.0)
            .sum();
        if width <= 0.0 {
            continue;
        }
        match grouped.iter_mut().find(|(shape, _)| *shape == columns) {
            Some((_, list)) => list.push(width),
            None => grouped.push((columns, vec![width])),
        }
    }
    grouped
        .into_iter()
        .map(|(columns, mut list)| {
            let base = if ignore_outliers {
                let median = median_positive(&mut list);
                let cap = median * FIT_WIDTH_OUTLIER_FACTOR * (1.0 + FIT_WIDTH_OUTLIER_EPSILON);
                list.iter()
                    .copied()
                    .filter(|&w| w <= cap)
                    .fold(0.0_f64, f64::max)
                    .max(median)
            } else {
                list.into_iter().fold(0.0_f64, f64::max)
            };
            (columns, base)
        })
        .collect()
}

/// Resolves continuous Fit Width scale from precomputed per-shape base widths.
fn scale_from_fit_width_shapes(shapes: &[(usize, f64)], raw_width: f64) -> Option<f64> {
    let available_for = |columns: usize| raw_width - GUTTER * (columns as f64 + 1.0);
    let mut best_available = 0.0;
    let mut best_base = 0.0;
    for &(columns, width) in shapes {
        let candidate = available_for(columns);
        if candidate <= 0.0 || width <= 0.0 {
            continue;
        }
        if best_base <= 0.0
            || best_available <= 0.0
            || candidate / width < best_available / best_base
        {
            best_available = candidate;
            best_base = width;
        }
    }
    (best_base > 0.0 && best_available > 0.0).then(|| clamp_fit_scale(best_available / best_base))
}

/// The fit-width scale of one page in a viewport `raw_width` wide. In
/// continuous scroll (D48, equalize off) the widest non-outlier row (`<= 2x`
/// shape median) fits; wider rows scroll sideways. Facing rows fit their two
/// pages and the gutter between them.
#[cfg(test)]
pub fn fit_width_scale(
    widths: &[f64],
    page: usize,
    raw_width: f64,
    continuous: bool,
    view_mode: ViewMode,
) -> f64 {
    if continuous {
        let shapes = continuous_fit_width_shapes(widths, view_mode, true);
        if let Some(scale) = scale_from_fit_width_shapes(&shapes, raw_width) {
            return scale;
        }
    }
    let total = widths.len();
    let current = if total == 0 {
        (1, 1)
    } else {
        view_mode.row_bounds(page, total)
    };
    let available = raw_width - GUTTER * ((current.1 - current.0 + 1) as f64 + 1.0);
    let base: f64 = if total == 0 {
        0.0
    } else {
        (current.0..=current.1)
            .map(|p| widths.get(p - 1).copied().unwrap_or(0.0))
            .filter(|w| w.is_finite() && *w > 0.0)
            .sum()
    };
    if base > 0.0 && available > 0.0 {
        clamp_fit_scale(available / base)
    } else {
        1.0
    }
}

/// The scale that shows a whole page's height.
pub fn fit_height_scale(height: f64, raw_height: f64) -> f64 {
    let available = raw_height - GUTTER * 2.0;
    if height > 0.0 && available > 0.0 {
        clamp_fit_scale(available / height)
    } else {
        1.0
    }
}

/// Lower median of positive finite page widths, matching Stable's
/// `resolveEqualizationReferenceWidth` (`normalizePageMetrics.ts`, L06).
pub fn equalization_reference_width(widths: &[f64]) -> f64 {
    let mut positive: Vec<f64> = widths
        .iter()
        .copied()
        .filter(|width| width.is_finite() && *width > 0.0)
        .collect();
    if positive.is_empty() {
        return 0.0;
    }
    positive.sort_by(f64::total_cmp);
    positive[(positive.len() - 1) / 2]
}

/// Per-page scale factor for width equalization (`equalizePageMetricToReferenceWidth`, L06).
pub fn equalization_scale(width: f64, reference_width: f64) -> f64 {
    if !reference_width.is_finite() || reference_width <= 0.0 || !width.is_finite() || width <= 0.0
    {
        return 1.0;
    }
    // A page that stays wider than the rest makes Fit Width leave a margin beside all others.
    (reference_width / width).min(EQUALIZE_MAX_FACTOR)
}

/// Returns equalized `(width, height)` page dimensions and per-page scale factors
/// using the lower median of known positive widths, at most `8` (L06).
pub fn equalize_page_sizes(pages: &[(f64, f64)]) -> (Vec<(f64, f64)>, Vec<f64>) {
    let widths: Vec<f64> = pages.iter().map(|page| page.0).collect();
    let reference = equalization_reference_width(&widths);
    let mut sizes = Vec::with_capacity(pages.len());
    let mut scales = Vec::with_capacity(pages.len());
    for &(width, height) in pages {
        let factor = equalization_scale(width, reference);
        sizes.push((width * factor, height * factor));
        scales.push(factor);
    }
    (sizes, scales)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MetricsKey {
    document_id: u64,
    pages_generation: u64,
    rotation: u16,
    equalize_widths: bool,
    normalize_same_shape_outliers: bool,
    view_mode: ViewMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GeometryKey {
    metrics: MetricsKey,
    continuous: bool,
    row_start: usize,
    scale_bits: u64,
    target_row_height_bits: u64,
    viewport_w_bits: u64,
    viewport_h_bits: u64,
    scale_factor_bits: u32,
    nav_top_inset_bits: u64,
    trailing_height_bits: u64,
    right_to_left: bool,
}

/// Constant-time (O(1) on cache hit) layout and fit-scale cache for large documents
/// (V-R12, L06). Precomputes turned/equalized page metrics and per-shape widest row
/// widths once per `(document, pages_generation, rotation, equalize_widths, view_mode)`,
/// and reuses `Arc<Geometry>` across scroll, rest, and tile-arrival frames.
#[derive(Default)]
pub struct LayoutCache {
    metrics_key: Option<MetricsKey>,
    sizes: Vec<(f64, f64)>,
    page_scales: Vec<f64>,
    /// Widest base row width for each column count `(columns, widest_width)` in first-seen order.
    fit_width_shapes: Vec<(usize, f64)>,
    trailing_height: f64,
    geometry_key: Option<GeometryKey>,
    geometry: Option<Arc<Geometry>>,
}

impl LayoutCache {
    pub fn set_trailing_height(&mut self, height: f64) {
        self.trailing_height = height;
    }
    pub fn clear(&mut self) {
        self.metrics_key = None;
        self.sizes.clear();
        self.page_scales.clear();
        self.fit_width_shapes.clear();
        self.geometry_key = None;
        self.geometry = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_metrics(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        normalize_same_shape_outliers: bool,
        view_mode: ViewMode,
    ) -> MetricsKey {
        let normalize_same_shape_outliers = normalize_same_shape_outliers && !equalize_widths;
        let key = MetricsKey {
            document_id,
            pages_generation,
            rotation,
            equalize_widths,
            normalize_same_shape_outliers,
            view_mode,
        };
        if self.metrics_key == Some(key) && self.sizes.len() == pages.len() {
            return key;
        }
        let raw: Vec<(f64, f64)> = pages
            .iter()
            .map(|page| page.turned_size(rotation))
            .collect();
        let (sizes, page_scales) = if equalize_widths {
            equalize_page_sizes(&raw)
        } else if normalize_same_shape_outliers {
            normalize_same_shape_outlier_pages(&raw)
        } else {
            let ones = vec![1.0; raw.len()];
            (raw, ones)
        };
        let widths: Vec<f64> = sizes.iter().map(|s| s.0).collect();
        let shapes = continuous_fit_width_shapes(&widths, view_mode, !equalize_widths);
        self.sizes = sizes;
        self.page_scales = page_scales;
        self.fit_width_shapes = shapes;
        self.metrics_key = Some(key);
        self.geometry_key = None;
        self.geometry = None;
        key
    }

    /// Ensures cached page metrics and per-page equalization / outlier scale factors
    /// are up to date for the current document state.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_metrics(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        normalize_same_shape_outliers: bool,
        view_mode: ViewMode,
    ) {
        self.ensure_metrics(
            document_id,
            pages_generation,
            pages,
            rotation,
            equalize_widths,
            normalize_same_shape_outliers,
            view_mode,
        );
    }

    /// Per-page equalization / D48 same-shape outlier scale factor for one-based
    /// `page` (`1.0` when neither applies).
    pub fn page_scale(&self, page: usize) -> f64 {
        page.checked_sub(1)
            .and_then(|index| self.page_scales.get(index).copied())
            .unwrap_or(1.0)
    }

    /// O(1) continuous or paged fit-width scale using the cached page metrics and shape maxima.
    #[allow(clippy::too_many_arguments)]
    pub fn fit_width_scale(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        page: usize,
        raw_width: f64,
        continuous: bool,
        view_mode: ViewMode,
    ) -> f64 {
        self.ensure_metrics(
            document_id,
            pages_generation,
            pages,
            rotation,
            equalize_widths,
            continuous && !equalize_widths,
            view_mode,
        );
        if continuous
            && let Some(scale) = scale_from_fit_width_shapes(&self.fit_width_shapes, raw_width)
        {
            return scale;
        }
        let total = self.sizes.len();
        let current = if total == 0 {
            (1, 1)
        } else {
            view_mode.row_bounds(page, total)
        };
        let available = raw_width - GUTTER * ((current.1 - current.0 + 1) as f64 + 1.0);
        let base: f64 = if total == 0 {
            0.0
        } else {
            (current.0..=current.1)
                .map(|p| self.sizes.get(p - 1).map_or(0.0, |s| s.0))
                .filter(|w| w.is_finite() && *w > 0.0)
                .sum()
        };
        if base > 0.0 && available > 0.0 {
            clamp_fit_scale(available / base)
        } else {
            1.0
        }
    }

    /// O(1) fit-height scale for the row containing `page` using the cached page metrics.
    #[allow(clippy::too_many_arguments)]
    pub fn fit_height_scale(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        page: usize,
        raw_height: f64,
        view_mode: ViewMode,
    ) -> f64 {
        self.ensure_metrics(
            document_id,
            pages_generation,
            pages,
            rotation,
            equalize_widths,
            false,
            view_mode,
        );
        let total = self.sizes.len();
        let (first, last) = view_mode.row_bounds(page, total);
        let height = self
            .sizes
            .get(first.max(1) - 1..last.min(total))
            .unwrap_or_default()
            .iter()
            .map(|size| size.1)
            .fold(0.0, f64::max);
        fit_height_scale(height, raw_height)
    }

    /// Returns a cached `Arc<Geometry>` when the layout inputs are unchanged (O(1) at rest
    /// and during scroll), rebuilding only on zoom, viewport, rotation, mode, or page changes.
    #[allow(clippy::too_many_arguments)]
    pub fn geometry(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        view_mode: ViewMode,
        right_to_left: bool,
        continuous: bool,
        page: usize,
        scale: f64,
        target_row_height: Option<f64>,
        viewport: (f64, f64),
        scale_factor: f32,
        navigation_top_inset: f64,
    ) -> Arc<Geometry> {
        let target_row_height = if continuous {
            target_row_height.filter(|height| height.is_finite() && *height > 0.0)
        } else {
            None
        };
        let metrics = self.ensure_metrics(
            document_id,
            pages_generation,
            pages,
            rotation,
            equalize_widths,
            continuous && !equalize_widths && target_row_height.is_none(),
            view_mode,
        );
        let (first, last) = view_mode.row_bounds(page, self.sizes.len());
        let row_start = if continuous { 0 } else { first };
        let trailing_height = if !pages.is_empty() && (continuous || last == pages.len()) {
            self.trailing_height
        } else {
            0.
        };
        let key = GeometryKey {
            metrics,
            continuous,
            row_start,
            scale_bits: if target_row_height.is_some() {
                0
            } else {
                scale.to_bits()
            },
            target_row_height_bits: target_row_height.map_or(0, f64::to_bits),
            viewport_w_bits: viewport.0.to_bits(),
            viewport_h_bits: viewport.1.to_bits(),
            scale_factor_bits: scale_factor.to_bits(),
            nav_top_inset_bits: navigation_top_inset.to_bits(),
            trailing_height_bits: trailing_height.to_bits(),
            right_to_left,
        };
        if self.geometry_key == Some(key)
            && let Some(cached) = &self.geometry
        {
            return Arc::clone(cached);
        }
        let (shown, effective_mode) = if continuous {
            (self.sizes.clone(), view_mode)
        } else {
            let row = self
                .sizes
                .get(first.max(1) - 1..last.min(self.sizes.len()))
                .unwrap_or_default()
                .to_vec();
            let mode = if row.len() > 1 {
                ViewMode::Facing
            } else {
                ViewMode::Single
            };
            (row, mode)
        };
        let mut built = Geometry::layout(&LayoutInput {
            pages: shown,
            scale,
            target_row_height,
            gap: GUTTER,
            scale_row_gap: continuous,
            padding: GUTTER,
            round_step: Some(1.0 / f64::from(scale_factor)),
            viewport_width: viewport.0,
            viewport_height: viewport.1,
            padding_inline: GUTTER,
            navigation_top_inset,
            view_mode: effective_mode,
            right_to_left,
        });
        if trailing_height > 0. {
            built.physical_scroll_height += trailing_height;
            built.content_height = built.viewport_height.max(built.physical_scroll_height);
        }
        let built = Arc::new(built);
        self.geometry_key = Some(key);
        self.geometry = Some(Arc::clone(&built));
        built
    }

    /// Builds a single-row `Geometry` for paged-mode read-ahead of the row
    /// containing `page` without evicting the active row's cached `Geometry`.
    #[allow(clippy::too_many_arguments)]
    pub fn paged_row_geometry(
        &mut self,
        document_id: u64,
        pages_generation: u64,
        pages: &[PageBox],
        rotation: u16,
        equalize_widths: bool,
        view_mode: ViewMode,
        right_to_left: bool,
        page: usize,
        scale: f64,
        viewport: (f64, f64),
        scale_factor: f32,
    ) -> Geometry {
        self.ensure_metrics(
            document_id,
            pages_generation,
            pages,
            rotation,
            equalize_widths,
            false,
            view_mode,
        );
        let (first, last) = view_mode.row_bounds(page, self.sizes.len());
        let row = self
            .sizes
            .get(first.max(1) - 1..last.min(self.sizes.len()))
            .unwrap_or_default()
            .to_vec();
        let effective_mode = if row.len() > 1 {
            ViewMode::Facing
        } else {
            ViewMode::Single
        };
        Geometry::layout(&LayoutInput {
            pages: row,
            scale,
            target_row_height: None,
            gap: GUTTER,
            scale_row_gap: false,
            padding: GUTTER,
            round_step: Some(1.0 / f64::from(scale_factor)),
            viewport_width: viewport.0,
            viewport_height: viewport.1,
            padding_inline: GUTTER,
            navigation_top_inset: 0.0,
            view_mode: effective_mode,
            right_to_left,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn bottom(&self) -> f64 {
        self.top + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    /// One-based first and last page of the row.
    pub start_page: usize,
    pub end_page: usize,
    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    pub left: f64,
    pub top: f64,
    /// Part of the position, so whatever places the view anew drops it.
    pub slack: Slack,
}

/// How far the view may lie outside its normal scroll range on each axis:
/// below its start when negative, past its end when positive. Zooming in
/// around a point makes it, zooming scales it and scrolling uses it up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Slack {
    pub x: f64,
    pub y: f64,
}

/// The least of the page that stays in view, in layout units.
pub const KEEP_VISIBLE: f64 = 64.0;

/// Where one axis of a view may lie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisRange {
    /// The normal range.
    pub min: f64,
    pub max: f64,
    /// The positions that still show `KEEP_VISIBLE` of the content.
    pub reach: (f64, f64),
}

impl AxisRange {
    /// How far `position` lies outside the normal range.
    pub fn excess(&self, position: f64) -> f64 {
        position - clamp(position, self.min, self.max)
    }

    /// The normal range with `slack` beyond it.
    pub fn widened(&self, slack: f64) -> (f64, f64) {
        (
            (self.min + slack.min(0.0)).max(self.reach.0).min(self.min),
            (self.max + slack.max(0.0)).min(self.reach.1).max(self.max),
        )
    }

    /// Scrolls from `from` to `to`: up to the normal range or to where the
    /// view already is. Returns the position and the slack left.
    pub fn scroll(&self, from: f64, to: f64, slack: f64) -> (f64, f64) {
        let held = if slack == 0.0 { 0.0 } else { self.excess(from) };
        let (low, high) = self.widened(held);
        let position = clamp(to, low, high);
        (position, self.excess(position))
    }

    /// Zooms by `factor` into this range: `keeping` is the position that
    /// keeps the fixed point, `slack` what the view had before. Zooming in
    /// always gets there, zooming out only as far as the scaled slack goes.
    /// Returns the position and the slack, which a zoom back can use again.
    pub fn zoom(&self, keeping: f64, slack: f64, factor: f64) -> (f64, f64) {
        let scaled = slack * factor;
        let needed = self.excess(keeping);
        let slack = if factor >= 1.0
            && needed != 0.0
            && (needed.abs() > scaled.abs() || needed.signum() != scaled.signum())
        {
            needed
        } else {
            scaled
        };
        let (low, high) = self.widened(slack);
        (clamp(keeping, low, high), slack)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Affinity {
    Start,
    Center,
    /// The bottom of a page at the bottom of the viewport. Only the old app writes it.
    End,
}

/// A point on a page held at a point of the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Anchor {
    pub page: usize,
    /// Beyond 0 to 1 beside the page, where a wider page is in view too.
    pub page_x_fraction: f64,
    pub page_y_fraction: f64,
    pub viewport_x_fraction: f64,
    pub viewport_y_fraction: f64,
    pub affinity: Affinity,
    /// Signed distance from the nearest page edge inside a divider.
    #[serde(default)]
    pub row_gap_fraction: Option<f64>,
    #[serde(default)]
    pub pointer_y: Option<f64>,
}

impl Anchor {
    /// The top of `page` at the top of the viewport, where navigation puts it.
    pub fn page_start(page: usize) -> Self {
        Self {
            page,
            page_x_fraction: 0.5,
            page_y_fraction: 0.0,
            viewport_x_fraction: 0.5,
            viewport_y_fraction: 0.0,
            affinity: Affinity::Start,
            row_gap_fraction: None,
            pointer_y: None,
        }
    }
}

/// Which viewport edges a page fills before a zoom or fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct EdgeHold {
    pub top: bool,
    pub bottom: bool,
}

/// The edges a page fills: no other page shows between it and that edge.
pub fn read_edge_hold(
    page_top_in_viewport: f64,
    page_height: f64,
    viewport_height: f64,
    gutter: f64,
) -> Option<EdgeHold> {
    let top = page_top_in_viewport <= gutter + 0.5;
    let bottom = page_top_in_viewport + page_height >= viewport_height - gutter - 0.5;
    (top || bottom).then_some(EdgeHold { top, bottom })
}

fn hold_page_edges(
    scroll_top: f64,
    page: Rect,
    viewport_height: f64,
    gutter: f64,
    hold: EdgeHold,
) -> f64 {
    let bottom_held = if hold.bottom {
        scroll_top.min(page.top + page.height + gutter - viewport_height)
    } else {
        scroll_top
    };
    if hold.top {
        bottom_held.max(page.top - gutter)
    } else {
        bottom_held
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Visibility {
    pub range: Option<(usize, usize)>,
}

/// How pages pair into rows: `single` one per row, `facing` 1–2, 3–4, …,
/// and `facing-first-single` a lone cover, then 2–3, 4–5, … (A28).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewMode {
    #[default]
    Single,
    Facing,
    FacingFirstSingle,
}

impl ViewMode {
    pub const ALL: [Self; 3] = [Self::Single, Self::Facing, Self::FacingFirstSingle];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Facing => "facing",
            Self::FacingFirstSingle => "facing-first-single",
        }
    }

    pub fn from_json_str(value: &str) -> Option<Self> {
        match value {
            "single" => Some(Self::Single),
            "facing" => Some(Self::Facing),
            "facing-first-single" => Some(Self::FacingFirstSingle),
            _ => None,
        }
    }

    /// The first and last page of the row holding `page`, as
    /// `getPageRowBoundsForViewMode` resolves it.
    pub fn row_bounds(self, page: usize, total: usize) -> (usize, usize) {
        let page = page.clamp(1, total.max(1));
        if self == Self::Single || total <= 1 {
            return (page, page);
        }
        if self == Self::Facing {
            let start = if page.is_multiple_of(2) {
                page - 1
            } else {
                page
            };
            return (start, (start + 1).min(total));
        }
        if page == 1 || (page == total && total.is_multiple_of(2)) {
            return (page, page);
        }
        let start = if page.is_multiple_of(2) {
            page
        } else {
            page - 1
        };
        (start, (start + 1).min(total))
    }

    /// A page turn selects the start of the destination spread in either
    /// direction, as in `stepBySpread`. The preceding page may be its right half.
    pub fn turn_targets(self, page: usize, total: usize) -> (Option<usize>, Option<usize>) {
        let (first, last) = self.row_bounds(page, total);
        let previous = (first > 1).then(|| self.row_bounds(first - 1, total).0);
        let next = (last < total).then(|| last + 1);
        (previous, next)
    }

    /// The number of the row holding `page`, from 0.
    pub fn row_index(self, page: usize, total: usize) -> usize {
        let first = self.row_bounds(page, total).0;
        match self {
            Self::Single => first - 1,
            Self::Facing => (first - 1) / 2,
            Self::FacingFirstSingle => first / 2,
        }
    }

    /// The first page of row `index`.
    pub fn row_start(self, index: usize) -> usize {
        match self {
            Self::Single => index + 1,
            Self::Facing => 2 * index + 1,
            Self::FacingFirstSingle => (2 * index).max(1),
        }
    }

    pub fn row_count(self, total: usize) -> usize {
        self.row_index(total, total) + 1
    }

    /// Every row of a `total`-page document, in order.
    pub fn rows(self, total: usize) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        let mut page = 1;
        while page <= total {
            let row = self.row_bounds(page, total);
            rows.push(row);
            page = row.1 + 1;
        }
        rows
    }
}

/// Inputs of one layout: page sizes at scale 1 as turned, the zoom, and
/// the viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutInput {
    pub pages: Vec<(f64, f64)>,
    pub scale: f64,
    /// Available row height for per-row continuous Fit Height (`rowScaleMode: 'fit-height'`).
    pub target_row_height: Option<f64>,
    pub gap: f64,
    /// Continuous scroll scales the divider with the zoom (uniform scale only).
    pub scale_row_gap: bool,
    pub padding: f64,
    /// One device pixel in layout units, when page boxes snap to it.
    pub round_step: Option<f64>,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub padding_inline: f64,
    pub navigation_top_inset: f64,
    pub view_mode: ViewMode,
    /// The lower page of a pair stands on the right. A page alone in its row stays in the middle.
    pub right_to_left: bool,
}

/// Page and row boxes in scroll coordinates for one layout.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Geometry {
    pub inset_top: f64,
    pub row_gap: Option<f64>,
    pub inset_inline: Option<f64>,
    pub navigation_top_inset: Option<f64>,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub content_width: f64,
    pub content_height: f64,
    pub physical_scroll_origin: f64,
    pub physical_scroll_height: f64,
    pub page_rects: Vec<Rect>,
    pub rows: Vec<Row>,
    /// Per-row scale factors when per-row continuous Fit Height is active;
    /// empty for uniform layouts.
    #[serde(skip)]
    pub row_scales: Vec<f64>,
}

impl Geometry {
    /// One row per page, as `buildPageLayoutMetrics` and
    /// `createPdfViewportGeometryFromLayout` lay out single view mode.
    pub fn layout(input: &LayoutInput) -> Self {
        let scale = positive_or_one(input.scale);
        let per_row_target = input
            .target_row_height
            .filter(|height| height.is_finite() && *height > 0.0);
        let gap = if input.gap.is_finite() {
            input.gap.max(0.0)
        } else {
            0.0
        };
        let padding = if input.padding.is_finite() {
            input.padding.max(0.0)
        } else {
            0.0
        };
        let step = input
            .round_step
            .filter(|step| step.is_finite() && *step > 0.0);
        let dimension = |value: f64| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                0.0
            }
        };
        let widths: Vec<f64> = input.pages.iter().map(|page| dimension(page.0)).collect();
        let heights: Vec<f64> = input.pages.iter().map(|page| dimension(page.1)).collect();
        // Per-row continuous Fit Height has no uniform zoom, so it keeps the
        // unscaled gutter between rows (`buildPageLayoutMetrics.ts`).
        let row_gap = if per_row_target.is_none() && input.scale_row_gap {
            (gap * scale * 64.0).round() / 64.0
        } else {
            gap
        };
        // A fitted height rounds down to a device pixel. Split the remainder
        // between the edges and leave enough gap to hide the adjacent row.
        let spare = per_row_target.map_or(0., |h| (h - snap(h, step)).max(0.) / 2.);
        let padding = padding + spare;
        let row_gap = row_gap + spare;
        let count = heights.len();
        let bounds = input.view_mode.rows(count);
        let row_heights: Vec<f64> = bounds
            .iter()
            .map(|&(start, end)| {
                (start..=end)
                    .map(|page| heights[page - 1])
                    .fold(0.0, f64::max)
            })
            .collect();
        let row_count = bounds.len();
        let row_scales: Vec<f64> = match per_row_target {
            Some(target) => row_heights
                .iter()
                .map(|&height| {
                    if height > 0.0 {
                        clamp_fit_scale(target / height)
                    } else {
                        scale
                    }
                })
                .collect(),
            None => Vec::new(),
        };
        let row_scale = |row: usize| row_scales.get(row).copied().unwrap_or(scale);
        // Row tops: the sum of the row heights above plus the dividers.
        // Without snapping the TypeScript scales a prefix of base heights;
        // with snapping it sums snapped heights, or multiplies one when all
        // rows are equal.
        let mut sums = Vec::with_capacity(row_count + 1);
        sums.push(0.0);
        if per_row_target.is_some() {
            let mut running = 0.0;
            for (row_index, &height) in row_heights.iter().enumerate() {
                let scaled = height * row_scale(row_index);
                running += match step {
                    Some(_) => snap(scaled, step),
                    None => scaled,
                };
                sums.push(running);
            }
        } else {
            match step {
                None => {
                    let mut running = 0.0;
                    for height in &row_heights {
                        running += height;
                        sums.push(running * scale);
                    }
                }
                Some(_) => {
                    let positive = row_heights.iter().copied().filter(|height| *height > 0.0);
                    let min = positive.clone().fold(f64::INFINITY, f64::min);
                    let max = row_heights.iter().copied().fold(0.0, f64::max);
                    if min.is_finite() && (max - min).abs() <= 1e-9 {
                        let snapped = snap(min * scale, step);
                        sums.extend((1..=row_count).map(|rows| rows as f64 * snapped));
                    } else {
                        let mut running = 0.0;
                        for height in &row_heights {
                            running += snap(height * scale, step);
                            sums.push(running);
                        }
                    }
                }
            }
        }
        let row_top = |row: usize| padding + sums[row] + row as f64 * row_gap;
        let content_height =
            padding + padding + sums[row_count] + row_count.saturating_sub(1) as f64 * row_gap;
        let page_width = |row: usize, index: usize| snap(widths[index] * row_scale(row), step);
        let page_height = |row: usize, index: usize| snap(heights[index] * row_scale(row), step);
        let padding_inline = input.padding_inline.max(0.0);
        let row_width = |row: usize, &(start, end): &(usize, usize)| {
            (start..=end)
                .map(|page| page_width(row, page - 1))
                .sum::<f64>()
                + (end - start) as f64 * gap
        };
        let widest = match step {
            // `maxRowBaseWidthByColumns`: the widest base row of each shape.
            None => bounds
                .iter()
                .enumerate()
                .map(|(row, &(start, end))| {
                    (start..=end).map(|page| widths[page - 1]).sum::<f64>() * row_scale(row)
                        + (end - start) as f64 * gap
                })
                .fold(0.0, f64::max),
            Some(_) => bounds
                .iter()
                .enumerate()
                .map(|(row, range)| row_width(row, range))
                .fold(0.0, f64::max),
        };
        let content_width = input.viewport_width.max(widest + padding_inline * 2.0);
        let mut page_rects = Vec::with_capacity(count);
        let mut rows = Vec::with_capacity(row_count);
        for (row_index, range) in bounds.iter().enumerate() {
            let mut left = padding_inline.max((content_width - row_width(row_index, range)) / 2.0);
            let top = 0.0 + row_top(row_index);
            for index in range.0 - 1..range.1 {
                let width = page_width(row_index, index);
                page_rects.push(Rect {
                    left,
                    top,
                    width,
                    height: page_height(row_index, index),
                });
                left += width + gap;
            }
            let first = page_rects[range.0 - 1];
            let last = page_rects[range.1 - 1];
            if input.right_to_left && range.0 < range.1 {
                page_rects[range.0 - 1].left = last.left + last.width - first.width;
                page_rects[range.1 - 1].left = first.left;
            }
            let row_height = snap(row_heights[row_index] * row_scale(row_index), step);
            rows.push(Row {
                start_page: range.0,
                end_page: range.1,
                rect: Rect {
                    left: first.left,
                    top: first.top,
                    width: last.left + last.width - first.left,
                    height: if row_height == 0.0 {
                        first.height
                    } else {
                        row_height
                    },
                },
            });
        }
        Self {
            inset_top: padding,
            row_gap: Some(row_gap),
            inset_inline: Some(padding_inline),
            navigation_top_inset: Some(
                input
                    .navigation_top_inset
                    .min(input.viewport_height)
                    .max(0.0),
            ),
            viewport_width: input.viewport_width,
            viewport_height: input.viewport_height,
            content_width,
            content_height: input.viewport_height.max(0.0 + content_height),
            physical_scroll_origin: 0.0,
            physical_scroll_height: 0.0 + content_height,
            page_rects,
            rows,
            row_scales,
        }
    }

    /// Scale of the row holding one-based geometry `page` (`row_scales` in
    /// per-row continuous Fit Height, else `fallback`).
    pub fn scale_for_page(&self, page: usize, fallback: f64) -> f64 {
        if self.row_scales.is_empty() || self.rows.is_empty() {
            return fallback;
        }
        let page = page.clamp(1, self.page_rects.len().max(1));
        let index = self.rows.partition_point(|row| row.end_page < page);
        self.row_scales
            .get(index.min(self.rows.len() - 1))
            .copied()
            .unwrap_or(fallback)
    }

    /// The row holding `page`, found by bisection.
    pub fn row_for_page(&self, page: usize) -> Option<&Row> {
        if self.rows.is_empty() {
            return None;
        }
        let page = page.clamp(1, self.page_rects.len().max(1));
        let index = self.rows.partition_point(|row| row.end_page < page);
        self.rows.get(index.min(self.rows.len() - 1))
    }

    /// The first row whose bottom is not above `top`.
    fn first_row_reaching(&self, top: f64) -> usize {
        self.rows
            .partition_point(|row| row.rect.top + row.rect.height < top)
    }

    /// The space a start anchor keeps above its row: the top padding, or
    /// the divider where it is thinner (so no strip of the previous row
    /// shows). The divider grows with zoom; the space above a landing does
    /// not. Stable keeps the whole divider.
    pub fn start_anchor_inset(&self, page: usize) -> f64 {
        let start = self.row_for_page(page).map_or(1, |row| row.start_page);
        if start > 1 {
            self.row_gap
                .map_or(self.inset_top, |gap| gap.min(self.inset_top))
        } else {
            self.inset_top
        }
    }

    /// Bounds horizontal scrolling to the rows visible at `scroll_top`
    /// (plus the anchor row), so an off-screen wider page never pulls a
    /// fitting row off centre.
    pub fn visible_horizontal_bounds(
        &self,
        scroll_top: f64,
        anchor_page: Option<usize>,
    ) -> (f64, f64) {
        let max_track = (self.content_width - self.viewport_width).max(0.0);
        if max_track <= 0.0 || self.rows.is_empty() {
            return (0.0, 0.0);
        }
        let margin = self.inset_inline.unwrap_or(self.inset_top).max(0.0);
        let (width, left) = self.widest_row(scroll_top, anchor_page);
        if width <= 0.0 {
            return (0.0, max_track);
        }
        let content_viewport_width = (self.viewport_width - margin * 2.0).max(0.0);
        if width <= content_viewport_width {
            let centred = clamp(
                left - ((self.viewport_width - width) / 2.0).max(0.0),
                0.0,
                max_track,
            );
            return (centred, centred);
        }
        let min = clamp(left - margin, 0.0, max_track);
        let max = clamp(left + width + margin - self.viewport_width, min, max_track);
        (min, max)
    }

    /// Width and left edge of the widest row in view at `scroll_top`, or
    /// that of `anchor_page` if it is wider.
    fn widest_row(&self, scroll_top: f64, anchor_page: Option<usize>) -> (f64, f64) {
        let document_top = scroll_top + self.physical_scroll_origin;
        let document_bottom = document_top + self.viewport_height;
        let mut widest = (0.0, 0.0);
        let mut inspect = |row: &Row| {
            if row.rect.width > widest.0 {
                widest = (row.rect.width, row.rect.left);
            }
        };
        for row in &self.rows[self.first_row_reaching(document_top)..] {
            if row.rect.top > document_bottom {
                break;
            }
            inspect(row);
        }
        if let Some(page) = anchor_page
            && let Some(row) = self.row_for_page(page)
        {
            inspect(row);
        }
        widest
    }

    /// The horizontal range at `scroll_top`, for the rows in view there and
    /// `anchor_page`'s.
    pub fn horizontal_range(&self, scroll_top: f64, anchor_page: Option<usize>) -> AxisRange {
        let (min, max) = self.visible_horizontal_bounds(scroll_top, anchor_page);
        let (width, left) = self.widest_row(scroll_top, anchor_page);
        let kept = KEEP_VISIBLE.min(width);
        AxisRange {
            min,
            max,
            reach: (left + kept - self.viewport_width, left + width - kept),
        }
    }

    pub fn vertical_range(&self) -> AxisRange {
        let (top, bottom) = match (self.rows.first(), self.rows.last()) {
            (Some(first), Some(last)) => (first.rect.top, last.rect.bottom()),
            _ => (0.0, 0.0),
        };
        let kept = KEEP_VISIBLE.min(bottom - top);
        AxisRange {
            min: 0.0,
            max: (self.content_height - self.viewport_height).max(0.0),
            reach: (top + kept - self.viewport_height, bottom - kept),
        }
    }

    /// `scroll` within its range in this layout, its slack untouched.
    pub fn settled(&self, scroll: Scroll) -> Scroll {
        let (low, high) = self.vertical_range().widened(scroll.slack.y);
        let top = clamp(scroll.top, low, high);
        let (low, high) = self.horizontal_range(top, None).widened(scroll.slack.x);
        Scroll {
            left: clamp(scroll.left, low, high),
            top,
            slack: scroll.slack,
        }
    }

    /// `from` scrolled by `(dx, dy)`.
    pub fn scrolled(&self, from: Scroll, dx: f64, dy: f64) -> Scroll {
        let (top, y) = self
            .vertical_range()
            .scroll(from.top, from.top + dy, from.slack.y);
        let (left, x) =
            self.horizontal_range(top, None)
                .scroll(from.left, from.left + dx, from.slack.x);
        Scroll {
            left,
            top,
            slack: Slack { x, y },
        }
    }

    /// The page nearest to a content point, and the point of it that is.
    fn nearest_point(&self, (x, y): (f64, f64)) -> Option<(usize, (f64, f64))> {
        let below = self.first_row_reaching(y);
        let rows = below.saturating_sub(1)..(below + 1).min(self.rows.len());
        self.rows[rows]
            .iter()
            .flat_map(|row| row.start_page - 1..row.end_page)
            .map(|index| {
                let rect = self.page_rects[index];
                let point = (
                    clamp(x, rect.left, rect.left + rect.width),
                    clamp(y, rect.top, rect.bottom()),
                );
                (index, point)
            })
            .min_by(|(_, a), (_, b)| {
                let distance = |point: &(f64, f64)| (point.0 - x).hypot(point.1 - y);
                distance(a).total_cmp(&distance(b))
            })
    }

    /// `scroll` in `to`, the same pages at another zoom: the point of a page
    /// under the viewport point `focus`, or the nearest one, stays in place.
    pub fn zoomed(&self, scroll: Scroll, to: &Self, focus: (f64, f64)) -> Scroll {
        let Some((index, (x, y))) =
            self.nearest_point((scroll.left + focus.0, scroll.top + focus.1))
        else {
            return Scroll::default();
        };
        let (Some(was), Some(is)) = (self.page_rects.get(index), to.page_rects.get(index)) else {
            return Scroll::default();
        };
        let across = is.width / was.width.max(1.0);
        let down = is.height / was.height.max(1.0);
        let (top, slack_y) = to.vertical_range().zoom(
            is.top + (y - was.top) * down - (y - scroll.top),
            scroll.slack.y,
            down,
        );
        let (left, slack_x) = to.horizontal_range(top, None).zoom(
            is.left + (x - was.left) * across - (x - scroll.left),
            scroll.slack.x,
            across,
        );
        Scroll {
            left,
            top,
            slack: Slack {
                x: slack_x,
                y: slack_y,
            },
        }
    }

    /// `scroll` with the content span `from..to` of `page` in view:
    /// unchanged when it shows already, else moved the least that shows it
    /// with `margin` beside it (its start, when it is wider than the view).
    /// A page that fits the view does not move.
    pub fn reveal_across(&self, scroll: Scroll, page: usize, [from, to]: [f64; 2]) -> Scroll {
        const MARGIN: f64 = 24.0;
        let right = scroll.left + self.viewport_width;
        let left = if from >= scroll.left && to <= right {
            scroll.left
        } else if from < scroll.left || to - from + MARGIN * 2.0 > self.viewport_width {
            from - MARGIN
        } else {
            to + MARGIN - self.viewport_width
        };
        let (left, x) =
            self.horizontal_range(scroll.top, Some(page))
                .scroll(scroll.left, left, scroll.slack.x);
        Scroll {
            left,
            slack: Slack { x, ..scroll.slack },
            ..scroll
        }
    }

    /// The scroll that puts an anchor's page point at its viewport point,
    /// keeping the page on the edges `edge_hold` names.
    pub fn scroll_for_anchor(&self, anchor: &Anchor, edge_hold: Option<EdgeHold>) -> Scroll {
        if self.page_rects.is_empty() {
            return Scroll::default();
        }
        let page_number = anchor.page.clamp(1, self.page_rects.len());
        let rect = self.page_rects[page_number - 1];
        let page = Rect {
            top: rect.top - self.physical_scroll_origin
                + anchor.row_gap_fraction.unwrap_or(0.0) * self.row_gap.unwrap_or(0.0),
            ..rect
        };
        let content_height = self.viewport_height.max(self.physical_scroll_height);
        let start_inset = self.start_anchor_inset(page_number);
        let navigation_top_inset = self.navigation_top_inset.unwrap_or(0.0);
        let top_clearance = if anchor.affinity == Affinity::Start {
            // A space above the page never reaches into the page before.
            let inset = match (anchor.pointer_y, self.row_gap) {
                (Some(above), Some(gap)) if page_number > 1 => above.min(gap) - above,
                (Some(above), _) => above.min(self.inset_top) - above,
                (None, _) => start_inset,
            };
            inset
                + if anchor.viewport_y_fraction == 0.0 {
                    navigation_top_inset
                } else {
                    0.0
                }
        } else {
            0.0
        };
        let left = clamp(
            page.left + anchor.page_x_fraction * page.width
                - clamp(anchor.viewport_x_fraction, 0.0, 1.0) * self.viewport_width,
            0.0,
            (self.content_width - self.viewport_width).max(0.0),
        );
        let top = clamp(
            page.top + anchor.page_y_fraction * page.height
                - anchor
                    .pointer_y
                    .unwrap_or(clamp(anchor.viewport_y_fraction, 0.0, 1.0) * self.viewport_height)
                - top_clearance,
            0.0,
            (content_height - self.viewport_height).max(0.0),
        );
        let top = match edge_hold {
            Some(hold) => clamp(
                hold_page_edges(top, page, self.viewport_height, self.inset_top, hold),
                0.0,
                (content_height - self.viewport_height).max(0.0),
            ),
            None => top,
        };
        let (min_left, max_left) = self.visible_horizontal_bounds(top, Some(anchor.page));
        Scroll {
            left: clamp(left, min_left, max_left),
            top,
            slack: Slack::default(),
        }
    }

    /// Free scrolling uses the larger of page and viewport coverage. Equal scores
    /// keep reading order. The viewport owns explicit jump destinations.
    pub fn page_indicator(&self, scroll: Scroll, previous: usize) -> usize {
        let left = scroll.left;
        let top = scroll.top + self.physical_scroll_origin;
        let right = left + self.viewport_width;
        let bottom = top + self.viewport_height;
        let at_end = top > 0.0
            && self.content_height > self.viewport_height
            && bottom >= self.content_height - 0.5;
        let viewport_area = self.viewport_width * self.viewport_height;
        // With no leaf inside the pane the end still names the last page.
        let mut page = match self.page_rects.len() {
            last if at_end && last > 0 => last,
            _ => previous,
        };
        let mut fraction = -1.0;
        for row in &self.rows[self.first_row_reaching(top)..] {
            if row.rect.top > bottom {
                break;
            }
            for candidate in row.start_page..=row.end_page {
                let rect = self.page_rects[candidate - 1];
                let width = (right.min(rect.left + rect.width) - left.max(rect.left)).max(0.0);
                let height = (bottom.min(rect.top + rect.height) - top.max(rect.top)).max(0.0);
                if width <= 0.0 || height <= 0.0 {
                    continue;
                }
                // The last leaf of a spread can be entirely outside a narrow pane.
                if at_end && candidate == self.page_rects.len() {
                    return candidate;
                }
                let area = (rect.width * rect.height).min(viewport_area);
                let visible = (width * height / area * 1_000_000.).round();
                if visible > fraction {
                    page = candidate;
                    fraction = visible;
                }
            }
        }
        page
    }

    /// What the view's top edge shows, so that another size or zoom can show
    /// it there again: the point of a page, or the space above one.
    pub fn top_anchor(&self, scroll: Scroll) -> Anchor {
        let x = scroll.left + self.viewport_width / 2.0;
        let top = scroll.top;
        let index = self.rows.partition_point(|row| row.rect.bottom() <= top);
        let Some(row) = self.rows.get(index).or(self.rows.last()) else {
            return Anchor::page_start(1);
        };
        // Of a facing pair the page that reaches the edge, then the nearer one.
        let away = |page: &usize| {
            let rect = self.page_rects[page - 1];
            let aside = (rect.left - x).max(x - rect.left - rect.width).max(0.0);
            (rect.bottom() <= top, aside)
        };
        let page = (row.start_page..=row.end_page)
            .min_by(|a, b| {
                let (a, b) = (away(a), away(b));
                a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
            })
            .unwrap_or(row.start_page);
        let rect = self.page_rects[page - 1];
        let above = rect.top - top;
        let start = Anchor {
            page_x_fraction: (x - rect.left) / rect.width.max(1.0),
            ..Anchor::page_start(page)
        };
        if above <= 0.0 {
            Anchor {
                page_y_fraction: clamp(-above / rect.height.max(1.0), 0.0, 1.0),
                affinity: Affinity::Center,
                ..start
            }
        } else {
            let rests = (above - self.start_anchor_inset(page)).abs() < 0.5;
            Anchor {
                pointer_y: (!rests).then_some(above),
                ..start
            }
        }
    }

    /// The page point under the viewport point `fraction`.
    pub fn anchor_from_scroll(&self, scroll: Scroll, fraction: (f64, f64)) -> Anchor {
        let x = scroll.left + self.viewport_width * fraction.0;
        let y = scroll.top + self.physical_scroll_origin + self.viewport_height * fraction.1;
        let anchor = |page: usize, page_x: f64, page_y: f64| Anchor {
            page,
            page_x_fraction: page_x,
            page_y_fraction: page_y,
            viewport_x_fraction: clamp(fraction.0, 0.0, 1.0),
            viewport_y_fraction: clamp(fraction.1, 0.0, 1.0),
            affinity: Affinity::Center,
            row_gap_fraction: None,
            pointer_y: None,
        };
        let row_count = self.rows.len();
        if row_count == 0 || self.page_rects.is_empty() {
            return anchor(1, clamp(x, 0.0, 1.0), clamp(y, 0.0, 1.0));
        }
        let (mut low, mut high) = (0_isize, row_count as isize - 1);
        let mut containing = None;
        while low <= high {
            let middle = low + (high - low) / 2;
            let rect = self.rows[middle as usize].rect;
            if y < rect.top {
                high = middle - 1;
            } else if y > rect.top + rect.height {
                low = middle + 1;
            } else {
                containing = Some(middle as usize);
                break;
            }
        }
        let holds = |index: usize| {
            let rect = self.rows[index].rect;
            y >= rect.top && y <= rect.top + rect.height
        };
        let last = row_count as isize - 1;
        let candidates: Vec<usize> = match containing {
            Some(index) => {
                let mut rows = Vec::with_capacity(3);
                if index > 0 && holds(index - 1) {
                    rows.push(index - 1);
                }
                rows.push(index);
                if index + 1 < row_count && holds(index + 1) {
                    rows.push(index + 1);
                }
                rows
            }
            None => vec![
                high.clamp(0, last.max(0)) as usize,
                low.clamp(0, last.max(0)) as usize,
            ],
        };
        let mut containing_page = None;
        let mut horizontal: Option<(usize, f64)> = None;
        let mut nearest = None;
        let mut nearest_distance = f64::INFINITY;
        let mut seen = Vec::with_capacity(3);
        for row_index in candidates {
            if seen.contains(&row_index) {
                continue;
            }
            seen.push(row_index);
            let row = self.rows[row_index];
            for page in row.start_page..=row.end_page {
                let index = page - 1;
                let Some(rect) = self.page_rects.get(index) else {
                    continue;
                };
                let vertically = y >= rect.top && y <= rect.top + rect.height;
                let distance = if vertically {
                    0.0
                } else {
                    (rect.top + rect.height / 2.0 - y).abs()
                };
                if distance < nearest_distance {
                    nearest_distance = distance;
                    nearest = Some(index);
                }
                if !vertically {
                    continue;
                }
                if x >= rect.left && x <= rect.left + rect.width {
                    containing_page = Some(index);
                    break;
                }
                let distance = (rect.left + rect.width / 2.0 - x).abs();
                if horizontal.is_none_or(|(_, best)| distance < best) {
                    horizontal = Some((index, distance));
                }
            }
            if containing_page.is_some() {
                break;
            }
        }
        let index = containing_page
            .or(horizontal.map(|(index, _)| index))
            .or(nearest);
        let rect = index
            .and_then(|index| self.page_rects.get(index))
            .copied()
            .unwrap_or(Rect {
                left: 0.0,
                top: 0.0,
                width: 1.0,
                height: 1.0,
            });
        anchor(
            index.map_or(0, |index| index + 1),
            clamp((x - rect.left) / rect.width.max(1.0), 0.0, 1.0),
            clamp((y - rect.top) / rect.height.max(1.0), 0.0, 1.0),
        )
    }

    /// Candidate rows for painting, not a statement that a particular leaf is visible.
    /// The rounded raster origin, snapped extent and rounded-up viewport may
    /// meet up to two device pixels outside the logical bounds.
    pub fn raster_candidates(&self, scroll: Scroll, output_scale: f64) -> Option<(usize, usize)> {
        let padding = 2.0 / positive_or_one(output_scale);
        let top = scroll.top - padding;
        let bottom = scroll.top + self.viewport_height + padding;
        let first = self.rows.get(self.first_row_reaching(top))?;
        let end = self.rows.partition_point(|row| row.rect.top <= bottom);
        let last = self.rows.get(end.checked_sub(1)?)?;
        (first.start_page <= last.end_page).then_some((first.start_page, last.end_page))
    }

    /// The pages visible below the navigation inset.
    pub fn visibility(&self, scroll: Scroll, top_inset: f64) -> Visibility {
        let viewport_top = scroll.top + top_inset;
        let viewport_bottom = scroll.top + self.viewport_height;
        let mut visible = Visibility::default();
        let first = self
            .rows
            .get(self.first_row_reaching(viewport_top))
            .map_or(self.page_rects.len(), |row| row.start_page - 1);
        for (index, rect) in self.page_rects.iter().enumerate().skip(first) {
            if rect.top > viewport_bottom {
                break;
            }
            if self.visible_area(rect, scroll, top_inset) > 0.0 {
                let page = index + 1;
                visible.range = Some((visible.range.map_or(page, |range| range.0), page));
            }
        }
        visible
    }

    pub fn visible_area(&self, rect: &Rect, scroll: Scroll, inset: f64) -> f64 {
        let height =
            rect.bottom().min(scroll.top + self.viewport_height) - rect.top.max(scroll.top + inset);
        let width = (rect.left + rect.width).min(scroll.left + self.viewport_width)
            - rect.left.max(scroll.left);
        height.max(0.) * width.max(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::LazyLock;

    static GOLDENS: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../tests/fixtures/viewport-geometry.json")).unwrap()
    });

    fn number(value: &Value) -> f64 {
        value
            .as_f64()
            .unwrap_or_else(|| panic!("not a number: {value}"))
    }

    fn close(actual: f64, expected: f64, what: &str) {
        assert!(
            (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
            "{what}: {actual} != {expected}"
        );
    }

    fn scroll(value: &Value) -> Scroll {
        Scroll {
            left: number(&value["left"]),
            top: number(&value["top"]),
            ..Default::default()
        }
    }

    fn assert_rect(actual: &Rect, expected: &Value, what: &str) {
        for (field, value) in [
            ("left", actual.left),
            ("top", actual.top),
            ("width", actual.width),
            ("height", actual.height),
        ] {
            close(value, number(&expected[field]), &format!("{what}.{field}"));
        }
    }

    fn assert_anchor(actual: &Anchor, expected: &Value, what: &str) {
        assert_eq!(
            actual.page as u64,
            expected["page"].as_u64().unwrap(),
            "{what}.page"
        );
        close(
            actual.page_x_fraction,
            number(&expected["pageXFraction"]),
            what,
        );
        close(
            actual.page_y_fraction,
            number(&expected["pageYFraction"]),
            what,
        );
        close(
            actual.viewport_x_fraction,
            number(&expected["viewportXFraction"]),
            what,
        );
        close(
            actual.viewport_y_fraction,
            number(&expected["viewportYFraction"]),
            what,
        );
    }

    fn visibility(value: &Value) -> Visibility {
        Visibility {
            range: value["range"].as_object().map(|range| {
                (
                    range["start"].as_u64().unwrap() as usize,
                    range["end"].as_u64().unwrap() as usize,
                )
            }),
        }
    }

    /// How much more than the top padding Stable keeps above `page`'s row:
    /// its divider past the first row, where that is the thicker one.
    fn stable_landing_excess(geometry: &Geometry, page: usize) -> f64 {
        match geometry.row_for_page(page) {
            Some(row) if row.start_page > 1 => {
                (geometry.row_gap.unwrap_or(0.0) - geometry.inset_top).max(0.0)
            }
            _ => 0.0,
        }
    }

    /// Every projection of one geometry against its recorded answers.
    fn check_queries(geometry: &Geometry, case: &Value, name: &str) -> usize {
        let mut checked = 0;
        for query in case["scrollForAnchor"].as_array().unwrap() {
            let anchor: Anchor = serde_json::from_value(query["anchor"].clone()).unwrap();
            let hold: Option<EdgeHold> = serde_json::from_value(query["edgeHold"].clone()).unwrap();
            let actual = geometry.scroll_for_anchor(&anchor, hold);
            let what = format!("{name} scrollForAnchor {query}");
            let mut left = number(&query["result"]["left"]);
            let mut top = number(&query["result"]["top"]);
            // Wanted difference from Stable: a start landing leaves at most
            // the top padding above the row, so it rests that much lower.
            let lower = stable_landing_excess(geometry, anchor.page);
            // A held top edge already rests there in Stable.
            let held = hold.is_some_and(|hold| hold.top);
            if anchor.affinity == Affinity::Start && !held && lower > 0.0 {
                let end = geometry
                    .viewport_height
                    .max(geometry.physical_scroll_height)
                    - geometry.viewport_height;
                top = (top + lower).min(end.max(0.0));
                // Resting lower can put a wider previous row out of view.
                let (min, max) = geometry.visible_horizontal_bounds(actual.top, Some(anchor.page));
                left = left.clamp(min, max);
            }
            close(actual.left, left, &what);
            close(actual.top, top, &what);
            checked += 1;
        }
        for query in case["anchorFromScroll"].as_array().unwrap() {
            let fraction = (
                number(&query["fraction"]["x"]),
                number(&query["fraction"]["y"]),
            );
            let actual = geometry.anchor_from_scroll(scroll(&query["scroll"]), fraction);
            assert_anchor(
                &actual,
                &query["result"],
                &format!("{name} anchorFromScroll {query}"),
            );
            checked += 1;
        }
        for query in case["indicator"].as_array().unwrap() {
            let previous = query["previous"].as_u64().unwrap() as usize;
            let actual = geometry.page_indicator(scroll(&query["scroll"]), previous);
            let mut expected = query["result"].as_u64().unwrap() as usize;
            // Wanted difference from Stable: at the end it names the last leaf
            // even when a narrow pane shows only the other leaf of that spread.
            let at = scroll(&query["scroll"]);
            let leaf = geometry.page_rects[expected - 1];
            let hidden =
                leaf.left >= at.left + geometry.viewport_width || leaf.left + leaf.width <= at.left;
            if expected == geometry.page_rects.len() && hidden && actual + 1 == expected {
                let shown = geometry.page_rects[actual - 1];
                assert_eq!(shown.top, leaf.top, "{name} indicator {query}");
                expected = actual;
            }
            assert_eq!(actual, expected, "{name} indicator {query}");
            checked += 1;
        }
        for query in case["visibility"].as_array().unwrap() {
            let actual = geometry.visibility(scroll(&query["scroll"]), number(&query["topInset"]));
            assert_eq!(
                actual,
                visibility(&query["result"]),
                "{name} visibility {query}"
            );
            checked += 1;
        }
        for query in case["horizontalBounds"].as_array().unwrap() {
            let anchor = query["anchorPage"].as_u64().map(|page| page as usize);
            let (min, max) =
                geometry.visible_horizontal_bounds(number(&query["scrollTop"]), anchor);
            let what = format!("{name} horizontalBounds {query}");
            close(min, number(&query["result"]["minLeft"]), &what);
            close(max, number(&query["result"]["maxLeft"]), &what);
            checked += 1;
        }
        for query in case["startInset"].as_array().unwrap() {
            let page = query["page"].as_u64().unwrap() as usize;
            close(
                geometry.start_anchor_inset(page),
                number(&query["result"]) - stable_landing_excess(geometry, page),
                &format!("{name} startInset"),
            );
            checked += 1;
        }
        checked
    }

    #[test]
    fn a_landing_never_leaves_more_than_the_top_padding_above_the_page() {
        for scale in [0.5, 1.0, 3.7] {
            let geometry = noldeke(scale);
            let inset = geometry.row_gap.unwrap().min(GUTTER);
            let end = geometry.physical_scroll_height - geometry.viewport_height;
            for page in [1, 2, 4] {
                let scroll = geometry.scroll_for_anchor(&Anchor::page_start(page), None);
                let wanted = if page == 1 { GUTTER } else { inset };
                // The last page can rest lower, at the end of the document.
                let top = (geometry.page_rects[page - 1].top - wanted).min(end);
                assert!(
                    (scroll.top - top).abs() <= 0.5,
                    "scale {scale} page {page}: {} is not {top}",
                    scroll.top
                );
                assert_eq!(geometry.page_indicator(scroll, 1), page, "scale {scale}");
            }
        }
    }

    fn noldeke(scale: f64) -> Geometry {
        Geometry::layout(&LayoutInput {
            pages: vec![
                (672.0, 993.6),
                (672.0, 1008.0),
                (672.0, 993.6),
                (672.0, 1008.0),
            ],
            scale,
            target_row_height: None,
            gap: GUTTER,
            scale_row_gap: true,
            padding: GUTTER,
            round_step: Some(0.5),
            viewport_width: 1000.0,
            viewport_height: 756.0,
            padding_inline: GUTTER,
            navigation_top_inset: 0.0,
            view_mode: ViewMode::Single,
            right_to_left: false,
        })
    }

    /// Re-anchors a scroll from one layout to another at a viewport point,
    /// as a zoom does: the page point under the pointer stays under it.
    fn rezoom(from: &Geometry, scroll: Scroll, to: &Geometry, pointer: (f64, f64)) -> Scroll {
        let anchor = from.anchor_from_scroll(
            scroll,
            (
                pointer.0 / from.viewport_width,
                pointer.1 / from.viewport_height,
            ),
        );
        let rect = from.page_rects[anchor.page - 1];
        let hold = read_edge_hold(
            rect.top - scroll.top,
            rect.height,
            from.viewport_height,
            from.inset_top,
        );
        to.scroll_for_anchor(&anchor, hold)
    }

    /// Section 3.6 row 2, the planner half: 100 → 210 → 100 returns to the
    /// same anchor and scale and the same scroll, and the 210% layout in
    /// between keeps the pointer's page point under the pointer.
    #[test]
    fn race_row_2_a_reversed_zoom_returns_to_the_same_anchor() {
        let at_100 = noldeke(1.0);
        let at_210 = noldeke(2.1);
        let pointer = (620.0, 300.0);
        let start = Scroll {
            top: 1180.0,
            ..Default::default()
        };
        let point = at_100.anchor_from_scroll(start, (pointer.0 / 1000.0, pointer.1 / 756.0));
        let middle = rezoom(&at_100, start, &at_210, pointer);
        let under = at_210.anchor_from_scroll(middle, (pointer.0 / 1000.0, pointer.1 / 756.0));
        assert_eq!(under.page, point.page);
        assert!((under.page_y_fraction - point.page_y_fraction).abs() < 1e-3);
        assert!((under.page_x_fraction - point.page_x_fraction).abs() < 1e-3);
        let end = rezoom(&at_210, middle, &at_100, pointer);
        assert!((end.top - start.top).abs() <= 0.5, "{end:?} != {start:?}");
        assert!((end.left - start.left).abs() <= 0.5, "{end:?} != {start:?}");
    }

    /// Pages as a view lays them out in 1440x812 at `scale`.
    fn zoom_layout(pages: &[(f64, f64)], view_mode: ViewMode, scale: f64) -> Geometry {
        Geometry::layout(&LayoutInput {
            pages: pages.to_vec(),
            scale,
            target_row_height: None,
            gap: GUTTER,
            scale_row_gap: true,
            padding: GUTTER,
            round_step: Some(0.5),
            viewport_width: 1440.0,
            viewport_height: 812.0,
            padding_inline: GUTTER,
            navigation_top_inset: 0.0,
            view_mode,
            right_to_left: false,
        })
    }

    /// Steps of equal ratio from one scale to another, the first left out.
    fn scales(from: f64, to: f64, steps: i32) -> impl Iterator<Item = f64> {
        (1..=steps).map(move |step| from * (to / from).powf(f64::from(step) / f64::from(steps)))
    }

    /// Where the point at `part` of `page` lies in the view.
    fn seen(geometry: &Geometry, scroll: Scroll, page: usize, part: (f64, f64)) -> (f64, f64) {
        let rect = geometry.page_rects[page - 1];
        (
            rect.left + part.0 * rect.width - scroll.left,
            rect.top + part.1 * rect.height - scroll.top,
        )
    }

    const PLAN: (f64, f64) = (2384.0, 1684.0);

    /// Zooms around a point of a page and back, and says how far it strayed.
    fn zoom_there_and_back(
        pages: &[(f64, f64)],
        mode: ViewMode,
        [from, to]: [f64; 2],
        (page, part): (usize, (f64, f64)),
    ) -> f64 {
        let mut geometry = zoom_layout(pages, mode, from);
        let start = geometry.scroll_for_anchor(&Anchor::page_start(page), None);
        let (mut scroll, focus) = (start, seen(&geometry, start, page, part));
        let mut strayed = 0.0_f64;
        for scale in scales(from, to, 10).chain(scales(to, from, 10)) {
            let next = zoom_layout(pages, mode, scale);
            scroll = geometry.zoomed(scroll, &next, focus);
            assert_eq!(next.settled(scroll), scroll, "a frame moves nothing");
            geometry = next;
            let now = seen(&geometry, scroll, page, part);
            strayed = strayed
                .max((now.0 - focus.0).abs())
                .max((now.1 - focus.1).abs());
        }
        assert!(
            (scroll.left - start.left).abs() < 0.5 && (scroll.top - start.top).abs() < 0.5,
            "{scroll:?} is not {start:?}"
        );
        strayed
    }

    #[test]
    fn zooming_keeps_the_point_there_and_back_in_every_layout() {
        let turned = (PLAN.1, PLAN.0);
        let book = [(420.0, 595.0); 6];
        let mixed = [(420.0, 595.0), (842.0, 595.0), (420.0, 595.0)];
        let (single, facing) = (ViewMode::Single, ViewMode::Facing);
        for (name, pages, mode, zooms, at) in [
            ("plan", &[PLAN][..], single, [0.22, 0.52], (1, (0.95, 0.1))),
            (
                "past the width",
                &[PLAN],
                single,
                [0.22, 3.0],
                (1, (0.95, 0.1)),
            ),
            ("left edge", &[PLAN], single, [0.22, 0.52], (1, (0.03, 0.5))),
            ("turned", &[turned], single, [0.22, 0.52], (1, (0.95, 0.3))),
            ("first page", &book, single, [0.5, 1.6], (1, (0.9, 0.02))),
            ("last page", &book, single, [0.5, 1.6], (6, (0.1, 0.97))),
            ("facing", &book, facing, [0.5, 1.4], (4, (0.95, 0.4))),
            ("mixed", &mixed, single, [0.5, 1.4], (2, (0.05, 0.5))),
        ] {
            let strayed = zoom_there_and_back(pages, mode, zooms, at);
            assert!(strayed < 0.5, "{name}: the point moved {strayed} px");
        }
    }

    #[test]
    fn a_pointer_beside_the_page_keeps_the_nearest_point() {
        let before = zoom_layout(&[PLAN], ViewMode::Single, 0.22);
        let after = zoom_layout(&[PLAN], ViewMode::Single, 0.52);
        let start = Scroll::default();
        let edge = seen(&before, start, 1, (1.0, 0.5));
        let scroll = before.zoomed(start, &after, (edge.0 + 200.0, edge.1));
        let now = seen(&after, scroll, 1, (1.0, 0.5));
        assert!((now.0 - edge.0).abs() < 0.5 && (now.1 - edge.1).abs() < 0.5);
    }

    #[test]
    fn zooming_out_of_a_normal_place_ends_in_the_normal_range() {
        let mut geometry = zoom_layout(&[PLAN], ViewMode::Single, 1.5);
        let mut scroll = geometry.scrolled(Scroll::default(), 1e6, 1e6);
        assert_eq!(scroll.slack, Slack::default());
        for scale in scales(1.5, 0.22, 12) {
            let next = zoom_layout(&[PLAN], ViewMode::Single, scale);
            scroll = geometry.zoomed(scroll, &next, (100.0, 700.0));
            geometry = next;
            let across = geometry.horizontal_range(scroll.top, None);
            assert_eq!(across.excess(scroll.left), 0.0);
            assert_eq!(geometry.vertical_range().excess(scroll.top), 0.0);
        }
    }

    #[test]
    fn scrolling_uses_the_slack_up_without_a_jump() {
        let before = zoom_layout(&[PLAN], ViewMode::Single, 0.22);
        let after = zoom_layout(&[PLAN], ViewMode::Single, 0.52);
        let focus = seen(&before, Scroll::default(), 1, (0.95, 0.1));
        let mut scroll = before.zoomed(Scroll::default(), &after, focus);
        let slack = scroll.slack.x;
        assert!(slack > 100.0);
        // It never grows, and a step across leaves the height alone.
        assert_eq!(after.scrolled(scroll, 50.0, 0.0), scroll);
        for _ in 0..200 {
            let next = after.scrolled(scroll, -7.0, 0.0);
            assert!((0.0..=7.0).contains(&(scroll.left - next.left)));
            assert_eq!(next.top, scroll.top);
            scroll = next;
        }
        assert_eq!((scroll.left, scroll.slack.x), (0.0, 0.0));
        assert_eq!(after.scrolled(scroll, 500.0, 0.0).left, 0.0);
    }

    /// The page at the top edge may be narrower than what the view shows below it.
    #[test]
    fn the_top_edge_keeps_the_place_across_beside_a_narrow_page() {
        let pages = [(300.0, 400.0), PLAN, (300.0, 400.0)];
        for view_mode in [ViewMode::Single, ViewMode::Facing] {
            let geometry = zoom_layout(&pages, view_mode, 1.5);
            let across = geometry.vertical_range();
            for top in [geometry.page_rects[0].bottom() - 10.0, across.max / 2.0] {
                let (min, max) = geometry.visible_horizontal_bounds(top, None);
                assert!(max - min > 1000.0);
                for left in [min, min + 200.0, max - 200.0, max] {
                    let scroll = Scroll {
                        left,
                        top,
                        ..Scroll::default()
                    };
                    let back = geometry.scroll_for_anchor(&geometry.top_anchor(scroll), None);
                    assert!((back.left - left).abs() < 1e-6, "{back:?} != {scroll:?}");
                    assert!((back.top - top).abs() < 1e-6, "{back:?} != {scroll:?}");
                }
            }
        }
    }

    #[test]
    fn some_of_the_page_always_stays_in_view() {
        let start = zoom_layout(&[PLAN], ViewMode::Single, 0.3);
        let mut geometry = zoom_layout(&[PLAN], ViewMode::Single, 1.0);
        let mut scroll = start.zoomed(Scroll::default(), &geometry, (1070.0, 30.0));
        for scale in scales(1.0, 0.1, 20) {
            let next = zoom_layout(&[PLAN], ViewMode::Single, scale);
            scroll = geometry.zoomed(scroll, &next, (1435.0, 5.0));
            geometry = next;
            let rect = geometry.page_rects[0];
            let shown = (rect.left + rect.width - scroll.left).min(1440.0)
                - (rect.left - scroll.left).max(0.0);
            assert!(shown >= KEEP_VISIBLE - 1e-6, "{scale}: {shown} px");
        }
        let across = AxisRange {
            min: 0.0,
            max: 0.0,
            reach: (-1000.0, 300.0),
        };
        assert_eq!(across.zoom(900.0, 0.0, 2.0).0, 300.0);
    }

    static FACING: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../tests/fixtures/viewport-geometry-facing.json"
        ))
        .unwrap()
    });

    static FIT_WIDTH_GOLDENS: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../tests/fixtures/fit-width-golden.json")).unwrap()
    });

    #[test]
    fn layouts_and_projections_reproduce_the_typescript_goldens() {
        let mut checked = check_layouts(&GOLDENS);
        for case in GOLDENS["handGeometries"].as_array().unwrap() {
            let geometry: Geometry = serde_json::from_value(case["geometry"].clone()).unwrap();
            checked += check_queries(&geometry, case, case["name"].as_str().unwrap());
        }
        assert!(checked > 4_000, "only {checked} recorded answers checked");
    }

    /// One, an even and an odd number of pages, with and without a page alone at the start.
    #[test]
    fn right_to_left_mirrors_the_pair_and_nothing_else() {
        use ViewMode::{Facing, FacingFirstSingle, Single};
        let pairs_of = |mode, count| match (mode, count) {
            (Facing, 4) => vec![(1, 2), (3, 4)],
            (Facing, 5) => vec![(1, 2), (3, 4)],
            (FacingFirstSingle, 4) => vec![(2, 3)],
            (FacingFirstSingle, 5) => vec![(2, 3), (4, 5)],
            _ => Vec::new(),
        };
        for mode in [Single, Facing, FacingFirstSingle] {
            for count in [1, 4, 5] {
                let layout = |right_to_left| {
                    Geometry::layout(&LayoutInput {
                        // The pages of a pair differ in size.
                        pages: (1..=count).map(|n| (400.0 + n as f64, 600.0)).collect(),
                        scale: 1.5,
                        target_row_height: None,
                        gap: GUTTER,
                        scale_row_gap: true,
                        padding: GUTTER,
                        round_step: Some(0.5),
                        viewport_width: 900.0,
                        viewport_height: 700.0,
                        padding_inline: GUTTER,
                        navigation_top_inset: 0.0,
                        view_mode: mode,
                        right_to_left,
                    })
                };
                let (ltr, rtl) = (layout(false), layout(true));
                let what = format!("{mode:?}, {count} pages");
                assert_eq!(rtl.rows, ltr.rows, "{what}");
                assert_eq!(rtl.content_width, ltr.content_width, "{what}");
                let mut expected = ltr.page_rects.clone();
                for (low, high) in pairs_of(mode, count) {
                    let (first, second) = (ltr.page_rects[low - 1], ltr.page_rects[high - 1]);
                    expected[high - 1].left = first.left;
                    expected[low - 1].left = first.left + second.width + GUTTER;
                    let row = rtl.row_for_page(low).unwrap().rect;
                    let y = row.top + 10.0 - 350.0;
                    let at = |x: f64| {
                        let scroll = Scroll {
                            left: x - 450.0,
                            top: y,
                            ..Scroll::default()
                        };
                        rtl.anchor_from_scroll(scroll, (0.5, 0.5)).page
                    };
                    assert_eq!(at(row.left + 5.0), high, "{what}: the left page");
                    assert_eq!(
                        at(row.left + row.width - 5.0),
                        low,
                        "{what}: the right page"
                    );
                }
                assert_eq!(rtl.page_rects, expected, "{what}");
            }
        }
    }

    #[test]
    fn page_turns_target_the_first_page_of_the_neighboring_row() {
        use ViewMode::{Facing, FacingFirstSingle, Single};
        assert_eq!(Single.turn_targets(1, 0), (None, None));
        assert_eq!(Single.turn_targets(7, 8), (Some(6), Some(8)));
        assert_eq!(Facing.turn_targets(2, 8), (None, Some(3)));
        assert_eq!(Facing.turn_targets(3, 8), (Some(1), Some(5)));
        assert_eq!(Facing.turn_targets(7, 7), (Some(5), None));
        assert_eq!(FacingFirstSingle.turn_targets(1, 8), (None, Some(2)));
        assert_eq!(FacingFirstSingle.turn_targets(3, 8), (Some(1), Some(4)));
        assert_eq!(FacingFirstSingle.turn_targets(8, 8), (Some(6), None));
    }

    /// D48: shared continuous and paged Fit Width outlier golden cases also
    /// verified in TypeScript (`resolvePdfFitWidthDimensions.test.ts`).
    #[test]
    fn fit_width_outlier_goldens_match_shared_fixture() {
        let cases = FIT_WIDTH_GOLDENS["fits"].as_array().unwrap();
        assert_eq!(cases.len(), 5);
        for case in cases {
            let widths: Vec<f64> = case["pages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|page| number(&page["width"]))
                .collect();
            let mode: ViewMode = serde_json::from_value(case["viewMode"].clone()).unwrap();
            close(
                fit_width_scale(
                    &widths,
                    case["page"].as_u64().unwrap() as usize,
                    number(&case["rawWidth"]),
                    case["continuousScroll"].as_bool().unwrap(),
                    mode,
                ),
                number(&case["fitWidth"]),
                case["name"].as_str().unwrap_or("fit-width-golden"),
            );
        }
    }

    /// A28: facing and cover-first rows, odd page counts included.
    #[test]
    fn facing_layouts_and_fits_reproduce_the_typescript_goldens() {
        let checked = check_layouts(&FACING);
        assert!(checked > 10_000, "only {checked} recorded answers checked");
        let mut fits = 0;
        for case in FACING["fits"].as_array().unwrap() {
            let widths: Vec<f64> = case["pages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|page| number(&page["width"]))
                .collect();
            let mode: ViewMode = serde_json::from_value(case["viewMode"].clone()).unwrap();
            close(
                fit_width_scale(
                    &widths,
                    case["page"].as_u64().unwrap() as usize,
                    number(&case["rawWidth"]),
                    case["continuousScroll"].as_bool().unwrap(),
                    mode,
                ),
                number(&case["fitWidth"]),
                &case.to_string(),
            );
            fits += 1;
        }
        assert_eq!(fits, 108);
        // Cover alignment with an odd count: 1 | 2 3 | 4 5, and facing 1 2 | 3 4 | 5.
        assert_eq!(
            ViewMode::FacingFirstSingle.rows(5),
            [(1, 1), (2, 3), (4, 5)]
        );
        assert_eq!(ViewMode::Facing.rows(5), [(1, 2), (3, 4), (5, 5)]);
        assert_eq!(
            ViewMode::FacingFirstSingle.rows(4),
            [(1, 1), (2, 3), (4, 4)]
        );
    }

    fn check_layouts(goldens: &Value) -> usize {
        let mut checked = 0;
        for case in goldens["layouts"].as_array().unwrap() {
            let input = &case["input"];
            let name = input["name"].as_str().unwrap();
            let viewport = &input["viewport"];
            let layout = LayoutInput {
                pages: input["pages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|page| (number(&page["width"]), number(&page["height"])))
                    .collect(),
                scale: number(&input["scale"]),
                target_row_height: None,
                gap: number(&input["gap"]),
                scale_row_gap: input["scaleRowGap"].as_bool().unwrap(),
                padding: number(&input["padding"]),
                round_step: input["dimensionRoundStep"].as_f64(),
                viewport_width: number(&viewport["width"]),
                viewport_height: number(&viewport["height"]),
                padding_inline: number(&viewport["paddingInline"]),
                navigation_top_inset: number(&viewport["navigationTopInset"]),
                view_mode: serde_json::from_value(input["viewMode"].clone()).unwrap_or_default(),
                right_to_left: false,
            };
            let geometry = Geometry::layout(&layout);
            let expected: Geometry = serde_json::from_value(case["geometry"].clone()).unwrap();
            for (field, actual, wanted) in [
                ("insetTop", geometry.inset_top, expected.inset_top),
                (
                    "rowGap",
                    geometry.row_gap.unwrap(),
                    expected.row_gap.unwrap(),
                ),
                (
                    "contentWidth",
                    geometry.content_width,
                    expected.content_width,
                ),
                (
                    "contentHeight",
                    geometry.content_height,
                    expected.content_height,
                ),
                (
                    "physicalScrollHeight",
                    geometry.physical_scroll_height,
                    expected.physical_scroll_height,
                ),
                (
                    "navigationTopInset",
                    geometry.navigation_top_inset.unwrap(),
                    expected.navigation_top_inset.unwrap(),
                ),
            ] {
                close(actual, wanted, &format!("{name} {field}"));
            }
            assert_eq!(
                geometry.page_rects.len(),
                expected.page_rects.len(),
                "{name}"
            );
            for (index, rect) in geometry.page_rects.iter().enumerate() {
                assert_rect(
                    rect,
                    &case["geometry"]["pageRects"][index],
                    &format!("{name} page {}", index + 1),
                );
            }
            assert_eq!(geometry.rows.len(), expected.rows.len(), "{name}");
            for (index, row) in geometry.rows.iter().enumerate() {
                let wanted = &case["geometry"]["rows"][index];
                assert_eq!(
                    (row.start_page as u64, row.end_page as u64),
                    (
                        wanted["startPage"].as_u64().unwrap(),
                        wanted["endPage"].as_u64().unwrap()
                    ),
                    "{name} row {}",
                    index + 1
                );
                assert_rect(
                    &row.rect,
                    &wanted["rect"],
                    &format!("{name} row {}", index + 1),
                );
            }
            checked += check_queries(&geometry, case, name);
        }
        checked
    }

    #[test]
    fn page_indicator_at_the_document_edges() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../tests/fixtures/page-indicator-edges.json"))
                .unwrap();
        for case in cases {
            let geometry = Geometry::layout(&LayoutInput {
                pages: vec![(180., 100.); 10],
                scale: 1.,
                target_row_height: None,
                gap: 0.,
                scale_row_gap: false,
                padding: 0.,
                round_step: None,
                viewport_width: 180.,
                viewport_height: number(&case["height"]),
                padding_inline: 0.,
                navigation_top_inset: 0.,
                view_mode: ViewMode::Single,
                right_to_left: false,
            });
            let at = Scroll {
                top: number(&case["top"]),
                ..Default::default()
            };
            assert_eq!(
                geometry.page_indicator(at, 9) as u64,
                case["page"],
                "{case}"
            );
        }
    }

    /// R01 of section 5.1: two 100×100 pages at x=0 and 120 in a 500 wide
    /// viewport, current page 2.
    #[test]
    fn r01_visibility_controls_reproduce_the_typescript_goldens() {
        let cases = GOLDENS["r01"].as_array().unwrap();
        assert_eq!(cases.len(), 3);
        for case in cases {
            let geometry: Geometry = serde_json::from_value(case["geometry"].clone()).unwrap();
            let at = scroll(&case["scroll"]);
            let indicator = geometry.page_indicator(at, 2);
            assert_eq!(
                indicator as u64,
                case["indicator"].as_u64().unwrap(),
                "{}",
                case["interval"]
            );
            assert_eq!(
                geometry.visibility(at, 0.0),
                visibility(&case["visibility"]),
                "{}",
                case["interval"]
            );
        }
        // The section 5.1 statement itself, independent of the recording.
        let rows = |top: f64, bottom: f64| {
            let geometry: Geometry = serde_json::from_value(cases[0]["geometry"].clone()).unwrap();
            let geometry = Geometry {
                viewport_height: bottom - top,
                ..geometry
            };
            let at = Scroll {
                top,
                ..Default::default()
            };
            (geometry.page_indicator(at, 2), geometry.visibility(at, 0.0))
        };
        assert_eq!(rows(50.0, 70.0).0, 1, "a partial tie picks page 1");
        assert_eq!(
            rows(0.0, 100.0).0,
            1,
            "a whole spread follows reading order after scrolling"
        );
        assert_eq!(rows(150.0, 160.0).1.range, None, "no visible page");
    }

    #[test]
    fn page_transforms_reproduce_the_typescript_viewport() {
        for case in GOLDENS["pageViewports"].as_array().unwrap() {
            let view_box: [f64; 4] = serde_json::from_value(case["viewBox"].clone()).unwrap();
            let (matrix, width, height) = page_transform(
                view_box,
                number(&case["userUnit"]),
                number(&case["scale"]),
                case["rotation"].as_u64().unwrap() as u16,
            );
            let what = case.to_string();
            close(width, number(&case["width"]), &what);
            close(height, number(&case["height"]), &what);
            for (index, value) in matrix.iter().enumerate() {
                close(*value, number(&case["transform"][index]), &what);
            }
        }
    }

    #[test]
    fn pixel_grids_zoom_steps_and_fits_reproduce_the_typescript() {
        for case in GOLDENS["pixelGrids"].as_array().unwrap() {
            let grid = pixel_grid(
                number(&case["width"]),
                number(&case["height"]),
                number(&case["outputScale"]),
            );
            let result = &case["result"];
            let what = case.to_string();
            close(grid.css_width, number(&result["cssWidth"]), &what);
            close(grid.css_height, number(&result["cssHeight"]), &what);
            assert_eq!(
                u64::from(grid.pixel_width),
                result["pixelWidth"].as_u64().unwrap(),
                "{what}"
            );
            assert_eq!(
                u64::from(grid.pixel_height),
                result["pixelHeight"].as_u64().unwrap(),
                "{what}"
            );
        }
        for case in GOLDENS["zoomSteps"].as_array().unwrap() {
            let scale = number(&case["scale"]);
            let direction = case["direction"].as_i64().unwrap() as i8;
            let expected = number(&case["result"]);
            // The historical TypeScript golden clamped at 10.0 (1000%).
            if direction > 0 && expected == 10.0 && scale >= 9.75 {
                continue;
            }
            close(step_zoom(scale, direction), expected, &case.to_string());
        }
        for case in GOLDENS["clamps"].as_array().unwrap() {
            let value = case["value"].as_f64().unwrap_or(f64::NAN);
            if value > 10.0 {
                continue;
            }
            close(
                clamp_manual_zoom(value),
                number(&case["manual"]),
                &case.to_string(),
            );
            close(
                clamp_fit_scale(value),
                number(&case["fit"]),
                &case.to_string(),
            );
        }
        for case in GOLDENS["fits"].as_array().unwrap() {
            let pages: Vec<(f64, f64)> = case["pages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|page| (number(&page["width"]), number(&page["height"])))
                .collect();
            let widths: Vec<f64> = pages.iter().map(|page| page.0).collect();
            let page = case["page"].as_u64().unwrap() as usize;
            let continuous = case["continuousScroll"].as_bool().unwrap();
            let what = case.to_string();
            close(
                fit_width_scale(
                    &widths,
                    page,
                    number(&case["rawWidth"]),
                    continuous,
                    ViewMode::Single,
                ),
                number(&case["fitWidth"]),
                &what,
            );
            close(
                fit_height_scale(pages[page - 1].1, number(&case["rawHeight"])),
                number(&case["fitHeight"]),
                &what,
            );
        }
    }

    #[test]
    fn equalize_page_sizes_uses_lower_median_and_enlarges_at_most_eight_times() {
        // Mixed-size fixture: 2 standard US Letter pages (612x792), 1 narrow slip (306x792),
        // 1 oversized scan (6120x7920 = 10x), and 1 tiny label (50x50 = 12.24x smaller).
        // Sorted widths: [50, 306, 612, 612, 6120] -> lower median index (5-1)/2 = 2 -> 612.
        let pages = [
            (612.0, 792.0),
            (306.0, 792.0),
            (612.0, 792.0),
            (6120.0, 7920.0),
            (50.0, 50.0),
        ];
        let (sizes, scales) = equalize_page_sizes(&pages);
        close(scales[0], 1.0, "standard page keeps 1.0");
        close(scales[1], 2.0, "half-width page scales 2x to match median");
        close(scales[2], 1.0, "second standard page keeps 1.0");
        close(scales[3], 0.1, "10x oversized scan takes the common width");
        close(scales[4], EQUALIZE_MAX_FACTOR, "tiny page clamps at 8x");

        close(sizes[0].0, 612.0, "p1 width");
        close(sizes[1].0, 612.0, "p2 equalized width");
        close(sizes[1].1, 1584.0, "p2 preserves aspect ratio");
        close(sizes[3].0, 612.0, "p4 equalized width");
        close(sizes[4].0, 400.0, "p5 clamped 50 * 8");

        // Even count picks lower median (index (4-1)/2 = 1), matching normalizePageMetrics.ts.
        close(
            equalization_reference_width(&[400.0, 600.0, 1200.0, 2400.0]),
            600.0,
            "even count lower median",
        );
    }

    #[test]
    fn trailing_whiteboard_strip_extends_only_the_final_row_without_moving_pages() {
        let pages = vec![
            PageBox {
                view_box: [0., 0., 595., 842.],
                rotation: 0,
                user_unit: 1.
            };
            3
        ];
        let mut cache = LayoutCache::default();
        for view_mode in [
            ViewMode::Single,
            ViewMode::Facing,
            ViewMode::FacingFirstSingle,
        ] {
            for scale in [0.15, 1., 4.] {
                for (continuous, page, final_row) in
                    [(true, 1, true), (false, 1, false), (false, 3, true)]
                {
                    for width in [350., 900.] {
                        let geometry = |cache: &mut LayoutCache| {
                            cache.geometry(
                                1,
                                1,
                                &pages,
                                0,
                                false,
                                view_mode,
                                false,
                                continuous,
                                page,
                                scale,
                                None,
                                (width, 500.),
                                1.,
                                0.,
                            )
                        };
                        cache.set_trailing_height(0.);
                        let ordinary = geometry(&mut cache);
                        cache.set_trailing_height(WHITEBOARD_STRIP_HEIGHT + GUTTER);
                        let board = geometry(&mut cache);
                        assert_eq!(ordinary.page_rects, board.page_rects);
                        assert_eq!(ordinary.rows, board.rows);
                        let extra = if final_row {
                            WHITEBOARD_STRIP_HEIGHT + GUTTER
                        } else {
                            0.
                        };
                        close(
                            board.physical_scroll_height,
                            ordinary.physical_scroll_height + extra,
                            "flow extent",
                        );
                        close(
                            board.content_height,
                            500_f64.max(ordinary.physical_scroll_height + extra),
                            "scroll length",
                        );
                        cache.set_trailing_height(0.);
                        assert_eq!(*ordinary, *geometry(&mut cache));
                    }
                }
            }
        }
    }

    #[test]
    fn layout_cache_reuses_21601_page_geometry_and_matches_uncached_fit_width() {
        let mut pages = Vec::with_capacity(21_601);
        for index in 0..21_601 {
            let width = if index % 1000 == 0 { 842.0 } else { 612.0 };
            pages.push(PageBox {
                view_box: [0.0, 0.0, width, 792.0],
                rotation: 0,
                user_unit: 1.0,
            });
        }
        let mut cache = LayoutCache::default();
        let cached_fw =
            cache.fit_width_scale(1, 1, &pages, 0, false, 1, 1000.0, true, ViewMode::Single);
        let raw_widths: Vec<f64> = pages.iter().map(|p| p.turned_size(0).0).collect();
        let uncached_fw = fit_width_scale(&raw_widths, 1, 1000.0, true, ViewMode::Single);
        close(cached_fw, uncached_fw, "cached fit-width matches uncached");

        let g1 = cache.geometry(
            1,
            1,
            &pages,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            1,
            cached_fw,
            None,
            (1000.0, 800.0),
            2.0,
            0.0,
        );
        let g2 = cache.geometry(
            1,
            1,
            &pages,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            500,
            cached_fw,
            None,
            (1000.0, 800.0),
            2.0,
            0.0,
        );
        assert!(
            Arc::ptr_eq(&g1, &g2),
            "continuous scroll across pages must reuse the cached Arc<Geometry> in O(1)"
        );

        // Enabling equalize_widths invalidates the cache and scales the 842 pt pages down to 612 pt.
        let eq_fw = cache.fit_width_scale(1, 1, &pages, 0, true, 1, 1000.0, true, ViewMode::Single);
        let g3 = cache.geometry(
            1,
            1,
            &pages,
            0,
            true,
            ViewMode::Single,
            false,
            true,
            1,
            eq_fw,
            None,
            (1000.0, 800.0),
            2.0,
            0.0,
        );
        assert!(
            !Arc::ptr_eq(&g1, &g3),
            "equalize_widths toggle invalidates cache"
        );
        close(
            cache.page_scale(1),
            612.0 / 842.0,
            "page 1 (842 pt) equalizes down to median 612 pt",
        );
        close(cache.page_scale(2), 1.0, "median page keeps 1.0 scale");
        assert!(
            eq_fw > cached_fw,
            "equalizing wider outlier pages increases continuous fit-width scale"
        );
    }

    #[test]
    fn per_row_continuous_fit_height_scales_each_row_independently_and_reuses_cache() {
        let pages = vec![
            PageBox {
                view_box: [0.0, 0.0, 5.0, 5.0], // 600/5 = 120 -> clamps to 64 (320 px)
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 500.0, 600.0], // unclamped -> 1.0 (600 px)
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 5000.0, 8000.0], // 600/8000 = 0.075 -> clamps to 0.10 (800 px)
                rotation: 0,
                user_unit: 1.0,
            },
            PageBox {
                view_box: [0.0, 0.0, 500.0, 300.0], // unclamped -> 2.0 (600 px)
                rotation: 0,
                user_unit: 1.0,
            },
        ];
        let mut cache = LayoutCache::default();
        let g1 = cache.geometry(
            1,
            1,
            &pages,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            1,
            1.0,
            Some(600.0),
            (900.0, 640.0),
            1.0,
            0.0,
        );
        let g2 = cache.geometry(
            1,
            1,
            &pages,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            3,
            0.1,
            Some(600.0),
            (900.0, 640.0),
            1.0,
            0.0,
        );
        assert!(
            Arc::ptr_eq(&g1, &g2),
            "per-row continuous Fit Height must reuse Arc<Geometry> across page changes"
        );
        close(g1.scale_for_page(1, 1.0), ZOOM_MAX, "clamped 6400% row");
        close(g1.scale_for_page(2, 1.0), 1.0, "unclamped 100% row");
        close(g1.scale_for_page(3, 1.0), ZOOM_MIN, "clamped 10% row");
        close(g1.scale_for_page(4, 1.0), 2.0, "unclamped 200% row");
        close(g1.page_rects[0].height, 320.0, "row 0 clamped height");
        close(g1.page_rects[1].height, 600.0, "row 1 fitted height");
        close(g1.page_rects[2].height, 800.0, "row 2 clamped height");
        close(g1.page_rects[3].height, 600.0, "row 3 fitted height");
        close(
            g1.row_gap.unwrap(),
            GUTTER,
            "per-row Fit Height keeps unscaled gutter",
        );
        close(
            g1.content_height,
            20.0 + 320.0 + 600.0 + 800.0 + 600.0 + 3.0 * 20.0 + 20.0,
            "content height sums per-row heights and unscaled gutters",
        );
    }

    #[test]
    fn d48_continuous_fit_width_ignores_extreme_outliers_across_shapes_and_rotations() {
        let raw_w = 1040.0; // single available = 1000, facing available = 980
        let page = |w: f64, h: f64| PageBox {
            view_box: [0.0, 0.0, w, h],
            rotation: 0,
            user_unit: 1.0,
        };
        let mut cache = LayoutCache::default();

        // 1. Exactly 2x (A4 + A3 foldout) and within float tolerance: included in Fit Width.
        let a4_a3 = vec![
            page(500.0, 700.0),
            page(500.0, 700.0),
            page(1000.0, 700.0), // exactly 2.0x median (500)
            page(500.0, 700.0),
            page(1000.0 * (1.0 + 1e-9), 700.0), // float tolerance above 2.0x
        ];
        close(
            cache.fit_width_scale(1, 1, &a4_a3, 0, false, 1, raw_w, true, ViewMode::Single),
            1000.0 / (1000.0 * (1.0 + 1e-9)),
            "exactly 2x foldout stays inside Fit Width",
        );

        // 2. Just over 2x (2.01x) and extreme wrong-DPI scan (8.87x): ignored in continuous Fit Width,
        // even when currently positioned on the outlier page itself.
        let just_over = vec![
            page(500.0, 700.0),
            page(500.0, 700.0),
            page(1005.0, 700.0), // 2.01x median (500) -> outlier
            page(500.0, 700.0),
            page(4435.0, 6250.0), // 8.87x median -> extreme outlier
        ];
        let s_p1 =
            cache.fit_width_scale(2, 1, &just_over, 0, false, 1, raw_w, true, ViewMode::Single);
        let s_p3 =
            cache.fit_width_scale(2, 1, &just_over, 0, false, 3, raw_w, true, ViewMode::Single);
        let s_p5 =
            cache.fit_width_scale(2, 1, &just_over, 0, false, 5, raw_w, true, ViewMode::Single);
        close(
            s_p1,
            1000.0 / 500.0,
            "just-over-2x and extreme outliers ignored on ordinary page",
        );
        close(
            s_p3,
            s_p1,
            "continuous Fit Width stays invariant on 2.01x outlier page",
        );
        close(
            s_p5,
            s_p1,
            "continuous Fit Width stays invariant on 8.87x outlier page",
        );

        // Paged mode fits the current page directly, including outliers.
        close(
            cache.fit_width_scale(
                2,
                1,
                &just_over,
                0,
                false,
                5,
                raw_w,
                false,
                ViewMode::Single,
            ),
            1000.0 / 4435.0,
            "paged Fit Width still fits current outlier page",
        );

        // Equalize on: the 8.87x scan takes the common width too, and every page fills the view.
        close(
            cache.fit_width_scale(2, 1, &just_over, 0, true, 1, raw_w, true, ViewMode::Single),
            1000.0 / 500.0,
            "equalize on leaves no margin for an oversized page",
        );

        // 3. Majority wide: median is wide, so wide pages fit.
        let majority_wide = vec![
            page(500.0, 700.0),
            page(2000.0, 700.0),
            page(2000.0, 700.0),
            page(2000.0, 700.0),
            page(500.0, 700.0),
        ];
        close(
            cache.fit_width_scale(
                3,
                1,
                &majority_wide,
                0,
                false,
                1,
                raw_w,
                true,
                ViewMode::Single,
            ),
            1000.0 / 2000.0,
            "majority wide document fits wide pages",
        );

        // 4. Facing mode: per-shape median ignores outlier spread without affecting normal spreads.
        let facing = vec![
            page(500.0, 700.0),
            page(500.0, 700.0), // spread 1: 1000
            page(500.0, 700.0),
            page(500.0, 700.0), // spread 2: 1000
            page(500.0, 700.0),
            page(2500.0, 700.0), // spread 3: 3000 > 2*1000 -> outlier
            page(500.0, 700.0),
            page(500.0, 700.0), // spread 4: 1000
        ];
        close(
            cache.fit_width_scale(4, 1, &facing, 0, false, 1, raw_w, true, ViewMode::Facing),
            980.0 / 1000.0,
            "facing mode ignores outlier 2-col spread",
        );
        close(
            cache.fit_width_scale(4, 1, &facing, 0, false, 6, raw_w, true, ViewMode::Facing),
            980.0 / 1000.0,
            "facing mode stays invariant on outlier spread",
        );

        // 5. Rotated 90 deg: a tall page (500x2000) becomes wide (2000x500 > 2*700) and is ignored.
        let rotated = vec![
            page(500.0, 700.0),
            page(500.0, 700.0),
            page(500.0, 2000.0), // width=500 at 0 deg, width=2000 at 90 deg (> 2*700)
            page(500.0, 700.0),
        ];
        close(
            cache.fit_width_scale(5, 1, &rotated, 0, false, 1, raw_w, true, ViewMode::Single),
            1000.0 / 500.0,
            "at 0 deg all pages share width 500",
        );
        close(
            cache.fit_width_scale(5, 1, &rotated, 90, false, 1, raw_w, true, ViewMode::Single),
            1000.0 / 700.0,
            "at 90 deg turned tall outlier (2000 > 2*700) is ignored",
        );

        // 6. Horizontal bounds: ordinary pages center cleanly with zero sideways drift;
        // outlier page allows full horizontal scroll; leaving outlier re-centers automatically.
        let geom = cache.geometry(
            2,
            1,
            &just_over,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            1,
            s_p1,
            None,
            (raw_w, 800.0),
            1.0,
            0.0,
        );
        assert!(
            geom.content_width > raw_w,
            "outlier makes document wider than viewport"
        );
        let p1_top = geom.page_rects[0].top - geom.inset_top;
        let (min1, max1) = geom.visible_horizontal_bounds(p1_top, None);
        close(
            min1,
            max1,
            "ordinary page 1 locks horizontal scroll to centered position",
        );
        let p1_screen_left = geom.page_rects[0].left - min1;
        close(
            p1_screen_left,
            (raw_w - geom.page_rects[0].width) / 2.0,
            "ordinary page 1 is horizontally centered on open",
        );
        let p2_top = geom.page_rects[1].top - geom.inset_top;
        let (min2, max2) = geom.visible_horizontal_bounds(p2_top, None);
        close(
            min2,
            min1,
            "vertical scroll across ordinary pages has zero sideways drift",
        );
        close(
            max2,
            min1,
            "vertical scroll across ordinary pages stays locked",
        );

        let p5_top = geom.page_rects[4].top - geom.inset_top;
        let (min5, max5) = geom.visible_horizontal_bounds(p5_top, None);
        assert!(
            max5 - min5 < 1.0,
            "same-shape 8.87x outlier page 5 is downscaled to median width and needs no horizontal scroll"
        );
        close(
            geom.page_rects[4].width,
            geom.page_rects[0].width,
            "same-shape wrong-DPI outlier renders at median page width in continuous layout",
        );
        close(
            cache.page_scale(5),
            500.0 / 4435.0,
            "same-shape outlier keeps exact median/width per-page scale",
        );
        // Different-shape outlier (page 3: 1005x700, aspect 0.697 vs median 1.40 -> outside ±10%)
        // stays at scale 1.0 and scrolls sideways.
        close(
            cache.page_scale(3),
            1.0,
            "different-shape wide page (>10% aspect diff) is NOT downscaled",
        );
        let p3_top = geom.page_rects[2].top - geom.inset_top;
        let (min3, max3) = geom.visible_horizontal_bounds(p3_top, None);
        assert!(
            max3 - min3 > 900.0,
            "different-shape wide foldout page 3 scrolls horizontally across its full width"
        );
        let (back_min, back_max) = geom.visible_horizontal_bounds(p1_top, None);
        close(
            back_min,
            min1,
            "returning from wide foldout to ordinary page re-centers",
        );
        close(
            back_max,
            min1,
            "returning from wide foldout to ordinary page does not stay stranded",
        );

        // 7. Aspect tolerance boundary (±10%): +9.9% downscales, +10.1% does not.
        // Also persists at manual zoom (no jump to 9x), while paged & Fit Height stay unchanged.
        let boundary = vec![
            page(500.0, 700.0), // aspect 1.40
            page(500.0, 700.0),
            page(500.0, 700.0),
            page(2000.0, 2000.0 * 1.40 * 1.099), // +9.9% aspect -> same-shape -> downscale
            page(2000.0, 2000.0 * 1.40 * 1.101), // +10.1% aspect -> different-shape -> keep 1.0
        ];
        let g_manual = cache.geometry(
            6,
            1,
            &boundary,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            1,
            1.5,
            None,
            (raw_w, 800.0),
            1.0,
            0.0,
        );
        close(
            cache.page_scale(4),
            500.0 / 2000.0,
            "+9.9% aspect outlier downscales at manual zoom",
        );
        close(
            cache.page_scale(5),
            1.0,
            "+10.1% aspect outlier keeps scale 1.0",
        );
        close(
            g_manual.page_rects[3].width,
            500.0 * 1.5,
            "downscaled outlier width stays ordinary at manual zoom",
        );
        close(
            g_manual.page_rects[4].width,
            2000.0 * 1.5,
            "different-shape outlier keeps full width at manual zoom",
        );

        // Paged mode and Fit Height do NOT downscale same-shape outliers.
        let _ = cache.geometry(
            6,
            1,
            &boundary,
            0,
            false,
            ViewMode::Single,
            false,
            false,
            4,
            1.5,
            None,
            (raw_w, 800.0),
            1.0,
            0.0,
        );
        close(
            cache.page_scale(4),
            1.0,
            "paged mode leaves same-shape outlier unscaled",
        );
        let _ = cache.geometry(
            6,
            1,
            &boundary,
            0,
            false,
            ViewMode::Single,
            false,
            true,
            4,
            1.0,
            Some(760.0),
            (raw_w, 800.0),
            1.0,
            0.0,
        );
        close(
            cache.page_scale(4),
            1.0,
            "continuous Fit Height leaves same-shape outlier unscaled",
        );
    }

    #[test]
    fn zoom_max_6400_clamp_steps_and_large_document_geometry_stay_exact() {
        assert_eq!(ZOOM_MIN, 0.1);
        assert_eq!(ZOOM_MAX, 64.0);
        close(clamp_manual_zoom(50.0), 50.0, "5000% is allowed");
        close(clamp_manual_zoom(64.0), 64.0, "6400% is allowed");
        close(clamp_manual_zoom(100.0), 64.0, "above 6400% clamps to 64.0");
        close(clamp_fit_scale(100.0), 64.0, "fit scale clamps to 64.0");

        // Multiplicative steps between 1000% and 6400% reach 6400% in ~7 steps and reverse cleanly.
        let mut s = 10.0;
        let mut up = Vec::new();
        for _ in 0..16 {
            let next = step_zoom(s, 1);
            if (next - s).abs() < 1e-9 {
                break;
            }
            assert!(next > s);
            up.push(next);
            s = next;
        }
        close(s, 64.0, "step_zoom reaches 6400%");
        assert!(
            (6..=10).contains(&up.len()),
            "expected smooth multiplicative steps from 1000% to 6400%, got {}",
            up.len()
        );
        close(
            step_zoom(step_zoom(10.0, 1), -1),
            10.0,
            "step down reverses step up at 1000%",
        );
        close(step_zoom(10.0, -1), 9.75, "below 1000% keeps existing step");

        // A0 landscape at 6400% on 2x HiDPI fits in u32 without overflow.
        let a0 = PageBox {
            view_box: [0.0, 0.0, 3370.39, 2383.94],
            rotation: 0,
            user_unit: 1.0,
        };
        let (w, h) = a0.turned_size(0);
        let pg = pixel_grid(w * ZOOM_MAX, h * ZOOM_MAX, 2.0);
        assert_eq!(pg.pixel_width, 431_409);
        assert_eq!(pg.pixel_height, 305_144);

        // 1000-page document at 6400%: far-end anchor/scroll round-trips in f64 without precision loss.
        let pages = vec![(612.0, 792.0); 1000];
        let g = Geometry::layout(&LayoutInput {
            pages,
            scale: ZOOM_MAX,
            target_row_height: None,
            gap: GUTTER,
            scale_row_gap: true,
            padding: GUTTER,
            round_step: Some(0.5),
            viewport_width: 1200.0,
            viewport_height: 800.0,
            padding_inline: GUTTER,
            navigation_top_inset: 0.0,
            view_mode: ViewMode::Single,
            right_to_left: false,
        });
        assert!(g.content_height > 50_000_000.0);
        let anchor = Anchor {
            page: 1000,
            page_x_fraction: 0.5,
            page_y_fraction: 0.5,
            viewport_x_fraction: 0.5,
            viewport_y_fraction: 0.5,
            affinity: Affinity::Center,
            row_gap_fraction: None,
            pointer_y: None,
        };
        let scroll = g.scroll_for_anchor(&anchor, None);
        let back = g.anchor_from_scroll(scroll, (0.5, 0.5));
        assert_eq!(back.page, 1000);
        assert!((back.page_x_fraction - 0.5).abs() < 1e-6);
        assert!((back.page_y_fraction - 0.5).abs() < 1e-6);
        assert_eq!(g.visibility(scroll, 0.0).range, Some((1000, 1000)));
    }
}
