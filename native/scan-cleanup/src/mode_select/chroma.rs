//! Independent chroma analysis, verified outside-sheet geometry, and
//! boundary paper-drift filtering shared by Auto mode selection, blank-page
//! detection, and Mixed-mode chroma ownership.

use super::{histogram_percentile, BLANK_EDGE_BAND_FRACTION, MIN_TEXT_LINES};
use crate::io::png::RgbImage;
use scan_primitives::{
    morphology::dilate, parallel::prelude::*, threshold::otsu_from_histogram, BinaryImage,
    Component, ComponentMap, GrayImage,
};
use std::collections::VecDeque;

const CHROMA_NOISE_FLOOR: f64 = 18.0;
const DARK_CHROMA_NOISE_FLOOR: f64 = 36.0;
const DARK_LUMINANCE_CUTOFF: u8 = 48;
pub(super) const CHROMA_SATURATION_FLOOR: f64 = 0.08;
pub(super) const COLOR_PIXEL_FRACTION_FLOOR: f64 = 0.003;
pub(super) const COLOR_PIXEL_FRACTION_HYSTERESIS: f64 = 0.0005;
pub(super) const SIGNIFICANT_CHROMA_COMPONENT_PIXELS: usize = 500;
pub(super) const CHROMA_COMPONENT_HYSTERESIS_PIXELS: usize = 80;
/// Separate vivid pen marks: too sparse for the fraction arm and too small
/// for the component arm, but far more saturated than glyph fringes (about
/// 0.30) or paper and fold shade (0.12 to 0.16).
const VIVID_MARK_FRACTION_FLOOR: f64 = 0.001;
const VIVID_MARK_SATURATION_FLOOR: f64 = 0.40;
/// A leaf-edge strip is at least this many times longer than it is thick.
const LEAF_EDGE_STRIP_MIN_ELONGATION: usize = 3;
/// Reach of a glyph's color fringe beyond its neutral ink.
const GLYPH_FRINGE_RADIUS: usize = 2;
/// Share of a component's pixels inside one side's edge band, elongation along
/// that side, and mean saturation ceiling that identify weak edge shade.
const EDGE_SHADE_MIN_BAND_FRACTION: f64 = 0.90;
const EDGE_SHADE_MIN_ELONGATION: usize = 2;
const EDGE_SHADE_MAX_SATURATION: f64 = 0.20;

/// Verified flat neutral-white outside-sheet surround geometry thresholds.
const OUTSIDE_SHEET_MIN_LUMA: u8 = 246;
const OUTSIDE_SHEET_MAX_DEPTH_DIVISOR: usize = 8;
const OUTSIDE_SHEET_MIN_HIT_FRACTION: f64 = 0.80;
const OUTSIDE_SHEET_MAX_SLOPE: f64 = 0.12;
const OUTSIDE_SHEET_MAX_P85_RESIDUAL: f64 = 3.0;
const OUTSIDE_SHEET_RIM_MARGIN: f64 = 1.5;
const OUTSIDE_SHEET_INTERIOR_NON_INK_LUMA: u8 = 160;
const OUTSIDE_SHEET_MIN_INTERIOR_COVERAGE: f64 = 0.50;
const OUTSIDE_SHEET_MIN_INTERIOR_PAPER_FRACTION: f64 = 0.50;
const OUTSIDE_SHEET_LOCAL_OUTWARD_MAX_PX: usize = 8;

/// Neutral-pixel guard applied strictly to reference-amplified votes (pixels
/// that fail absolute chroma/saturation on their own and only trigger because
/// white-balancing against warm paper amplified near-neutral white).
pub(super) const MAX_NEUTRAL_HIGHLIGHT_SPREAD: u8 = 6;
pub(super) const MIN_NEUTRAL_HIGHLIGHT_LUMA: u8 = 235;

/// Smooth, luminance-correlated warm-paper margin/fold drift thresholds.
const SMOOTH_DRIFT_BAND_FRACTION: f64 = 0.06;
const SMOOTH_DRIFT_OUTER_BAND_FRACTION: f64 = 0.08;
const SMOOTH_DRIFT_MIN_BAND_FRACTION: f64 = 0.90;
const SMOOTH_DRIFT_MIN_OUTER_FRACTION: f64 = 0.98;
const SMOOTH_DRIFT_MAX_ANCHOR_PX: f64 = 4.0;
const SMOOTH_DRIFT_RAIL_BACKED_MAX_ANCHOR_PX: f64 = 20.0;
const SMOOTH_DRIFT_MIN_RIBBON_RATIO: f64 = 2.5;
const SMOOTH_DRIFT_MIN_WARM_FRACTION: f64 = 0.85;
const SMOOTH_DRIFT_MIN_TAIL_1PX: f64 = 0.60;
const SMOOTH_DRIFT_MIN_TAIL_2PX: f64 = 0.40;
const SMOOTH_DRIFT_MIN_LUMA_CORR_FRACTION: f64 = 0.50;
const SMOOTH_DRIFT_MIN_EDGE_SAMPLES: usize = 5;
const SMOOTH_DRIFT_PAPER_LUMA_FLOOR: u8 = 120;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ChromaEvidence {
    has_vivid_swatch: bool,
    pub colored_fraction: f64,
    pub largest_component_pixels: usize,
    pub mean_saturation: f64,
    pub paper_tint: f64,
}

#[derive(Clone, Copy, Debug)]
struct LinearBoundary {
    slope: f64,
    intercept: f64,
}

/// Verified physical sheet boundaries on each of the four leaf sides
/// `[left, top, right, bottom]`. A `Some` side carries a verified flat
/// neutral-white outside-sheet surround ending at a linear sheet edge; `None`
/// means the sheet or fold boundary sits at the leaf raster edge (`0`).
/// `local_depths` refines each verified side per scanline where a contiguous
/// on-sheet protrusion extends slightly outward from the global linear fit.
#[derive(Clone, Debug)]
struct SheetBounds {
    width: usize,
    height: usize,
    sides: [Option<LinearBoundary>; 4],
    local_depths: [Option<Vec<f64>>; 4],
    sheet_width: f64,
    sheet_height: f64,
}

impl SheetBounds {
    fn detect(gray: &GrayImage, rgb: &RgbImage) -> Self {
        let (width, height) = (gray.width(), gray.height());
        let mut sides = [None; 4];
        let mut local_depths: [Option<Vec<f64>>; 4] = [None, None, None, None];
        if width >= 32 && height >= 32 {
            for side in 0..4 {
                if let Some(line) = detect_flat_white_surround_side(gray, rgb, side) {
                    sides[side] = Some(line);
                    let is_horiz = side == 1 || side == 3;
                    let extent = if is_horiz { height } else { width };
                    let span = if is_horiz { width } else { height };
                    let mut depths = Vec::with_capacity(span);
                    for u in 0..span {
                        let d_fit = side_depth_at(Some(line), u, extent);
                        let d_floor = d_fit.floor() as usize;
                        let mut d = d_floor;
                        let limit = d_floor.saturating_sub(OUTSIDE_SHEET_LOCAL_OUTWARD_MAX_PX);
                        while d > limit && !sample_side_is_flat_white(gray, rgb, side, u, d - 1) {
                            d -= 1;
                        }
                        if d < d_floor
                            && d > 0
                            && sample_side_is_flat_white(gray, rgb, side, u, d - 1)
                        {
                            depths.push(d as f64);
                        } else {
                            depths.push(d_fit);
                        }
                    }
                    local_depths[side] = Some(depths);
                }
            }
        }
        let mid_y = height / 2;
        let mid_x = width / 2;
        let sheet_width = (width as f64
            - side_depth_at(sides[0], mid_y, width)
            - side_depth_at(sides[2], mid_y, width))
        .max(1.0);
        let sheet_height = (height as f64
            - side_depth_at(sides[1], mid_x, height)
            - side_depth_at(sides[3], mid_x, height))
        .max(1.0);
        Self {
            width,
            height,
            sides,
            local_depths,
            sheet_width,
            sheet_height,
        }
    }

    #[inline]
    fn has_verified_surround(&self) -> bool {
        self.sides.iter().any(Option::is_some)
    }

    #[inline]
    fn has_vertical_surround(&self) -> bool {
        self.sides[1].is_some() || self.sides[3].is_some()
    }

    /// Inclusive-exclusive `[x_start, x_end)` inside the left/right verified
    /// sheet boundaries on scanline `y`.
    #[inline]
    fn row_x_bounds(&self, y: usize) -> (usize, usize) {
        let x_start = if self.sides[0].is_some() {
            self.depth_at(0, y).ceil().max(0.0) as usize
        } else {
            0
        };
        let x_end = if self.sides[2].is_some() {
            let limit = (self.width.saturating_sub(1) as f64 - self.depth_at(2, y)).floor();
            if limit < 0.0 {
                0
            } else {
                ((limit as usize) + 1).min(self.width)
            }
        } else {
            self.width
        };
        (x_start.min(self.width), x_end.min(self.width))
    }

    #[inline]
    fn is_outside_vertical(&self, x: usize, y: usize) -> bool {
        (self.sides[1].is_some() && (y as f64) < self.depth_at(1, x))
            || (self.sides[3].is_some()
                && ((self.height.saturating_sub(1) - y) as f64) < self.depth_at(3, x))
    }

    #[inline]
    fn depth_at(&self, side: usize, u: usize) -> f64 {
        match &self.local_depths[side] {
            Some(depths) => depths[u],
            None => 0.0,
        }
    }

    /// Signed inward distance `[left, top, right, bottom]` from the physical
    /// sheet or fold boundary at `(x, y)`. Negative values lie outside a
    /// verified outside-sheet boundary.
    #[inline]
    fn signed_distances(&self, x: usize, y: usize) -> [f64; 4] {
        let d_left = x as f64 - self.depth_at(0, y);
        let d_top = y as f64 - self.depth_at(1, x);
        let d_right = (self.width.saturating_sub(1) - x) as f64 - self.depth_at(2, y);
        let d_bottom = (self.height.saturating_sub(1) - y) as f64 - self.depth_at(3, x);
        [d_left, d_top, d_right, d_bottom]
    }

    #[inline]
    fn is_outside_sheet(&self, x: usize, y: usize) -> bool {
        if !self.has_verified_surround() {
            return false;
        }
        let distances = self.signed_distances(x, y);
        self.sides
            .iter()
            .zip(distances)
            .any(|(side, distance)| side.is_some() && distance < 0.0)
    }

    #[inline]
    fn is_on_verified_surround_rim(&self, x: usize, y: usize) -> bool {
        if !self.has_verified_surround() {
            return false;
        }
        let distances = self.signed_distances(x, y);
        self.sides.iter().zip(distances).any(|(side, distance)| {
            side.is_some() && (-1.0..=OUTSIDE_SHEET_RIM_MARGIN).contains(&distance)
        })
    }
}

#[inline]
fn side_depth_at(boundary: Option<LinearBoundary>, u: usize, extent: usize) -> f64 {
    match boundary {
        Some(line) => (line.slope * u as f64 + line.intercept).clamp(0.0, (extent / 4) as f64),
        None => 0.0,
    }
}

#[inline]
fn raw_channel_spread(pixel: [u8; 3]) -> u8 {
    let min = pixel[0].min(pixel[1]).min(pixel[2]);
    let max = pixel[0].max(pixel[1]).max(pixel[2]);
    max - min
}

#[inline]
fn is_flat_white_surround_pixel(gray: &GrayImage, rgb: &RgbImage, x: usize, y: usize) -> bool {
    gray.get(x, y) >= OUTSIDE_SHEET_MIN_LUMA
        && raw_channel_spread(rgb.get(x, y)) <= MAX_NEUTRAL_HIGHLIGHT_SPREAD
}

#[inline]
fn sample_side_is_flat_white(
    gray: &GrayImage,
    rgb: &RgbImage,
    side: usize,
    u: usize,
    d: usize,
) -> bool {
    let (w, h) = (gray.width(), gray.height());
    let (x, y) = match side {
        0 => (d, u),
        1 => (u, d),
        2 => (w - 1 - d, u),
        _ => (u, h - 1 - d),
    };
    is_flat_white_surround_pixel(gray, rgb, x, y)
}

fn f64_percentile(values: &mut [f64], numerator: usize, denominator: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let idx = (values.len().saturating_sub(1) * numerator) / denominator.max(1);
    values.sort_by(f64::total_cmp);
    values[idx]
}

fn detect_flat_white_surround_side(
    gray: &GrayImage,
    rgb: &RgbImage,
    side: usize,
) -> Option<LinearBoundary> {
    let is_horiz = side == 1 || side == 3;
    let extent = if is_horiz {
        gray.height()
    } else {
        gray.width()
    };
    let span = if is_horiz {
        gray.width()
    } else {
        gray.height()
    };
    let max_depth = (extent / OUTSIDE_SHEET_MAX_DEPTH_DIVISOR).max(2);
    let u_start = span / 20;
    let u_end = span.saturating_sub(span / 20);
    let scan_count = u_end.saturating_sub(u_start);
    if scan_count < 16 {
        return None;
    }

    let mut hit_u = Vec::with_capacity(scan_count);
    let mut hit_d = Vec::with_capacity(scan_count);
    for u in u_start..u_end {
        if let Some(d) = (0..max_depth).find(|&d| !sample_side_is_flat_white(gray, rgb, side, u, d))
        {
            hit_u.push(u as f64);
            hit_d.push(d as f64);
        }
    }
    if (hit_u.len() as f64) < scan_count as f64 * OUTSIDE_SHEET_MIN_HIT_FRACTION || hit_u.len() < 16
    {
        return None;
    }

    let mut d_sorted = hit_d.clone();
    let median_d = f64_percentile(&mut d_sorted, 50, 100);
    if median_d < 1.0 {
        return None;
    }

    let q1 = hit_u.len() / 3;
    let q2 = (hit_u.len() * 2) / 3;
    let mut u_lo_slice = hit_u[..q1].to_vec();
    let mut d_lo_slice = hit_d[..q1].to_vec();
    let mut u_hi_slice = hit_u[q2..].to_vec();
    let mut d_hi_slice = hit_d[q2..].to_vec();
    let u_lo = f64_percentile(&mut u_lo_slice, 50, 100);
    let d_lo = f64_percentile(&mut d_lo_slice, 50, 100);
    let u_hi = f64_percentile(&mut u_hi_slice, 50, 100);
    let d_hi = f64_percentile(&mut d_hi_slice, 50, 100);
    let slope = (d_hi - d_lo) / (u_hi - u_lo).max(1.0);
    if slope.abs() > OUTSIDE_SHEET_MAX_SLOPE {
        return None;
    }

    let mut intercepts: Vec<f64> = hit_u
        .iter()
        .zip(&hit_d)
        .map(|(&u, &d)| d - slope * u)
        .collect();
    let intercept = f64_percentile(&mut intercepts, 50, 100);
    let mut residuals: Vec<f64> = hit_u
        .iter()
        .zip(&hit_d)
        .map(|(&u, &d)| (d - (slope * u + intercept)).abs())
        .collect();
    let p85_residual = f64_percentile(&mut residuals, 85, 100);
    if p85_residual > OUTSIDE_SHEET_MAX_P85_RESIDUAL {
        return None;
    }

    // Distinguish a physical sheet boundary (sustained non-flat-white paper
    // interior behind the edge) from a printed rule or frame on white paper
    // (which immediately returns to flat white behind the stroke).
    let (w, h) = (gray.width(), gray.height());
    let mut interior_total = 0usize;
    let mut interior_non_white = 0usize;
    for u in u_start..u_end {
        let d_fit = (slope * u as f64 + intercept)
            .round()
            .clamp(0.0, extent.saturating_sub(1) as f64) as usize;
        let probe_window = |start_d: usize, end_d: usize| -> (usize, usize) {
            let mut non_ink = 0usize;
            let mut non_white = 0usize;
            for d in start_d..end_d.min(extent) {
                let (x, y) = match side {
                    0 => (d, u),
                    1 => (u, d),
                    2 => (w - 1 - d, u),
                    _ => (u, h - 1 - d),
                };
                if gray.get(x, y) >= OUTSIDE_SHEET_INTERIOR_NON_INK_LUMA {
                    non_ink += 1;
                    if !is_flat_white_surround_pixel(gray, rgb, x, y) {
                        non_white += 1;
                    }
                }
            }
            (non_ink, non_white)
        };
        let near_non_white = (d_fit + 1..(d_fit + 6).min(extent))
            .filter(|&d| !sample_side_is_flat_white(gray, rgb, side, u, d))
            .count();
        let (non_ink, non_white) = probe_window(d_fit + 2, d_fit + 26);
        if non_ink > 0 {
            interior_total += 1;
            if near_non_white >= 2 && non_white * 2 >= non_ink {
                interior_non_white += 1;
            }
        }
    }
    if (interior_total as f64) < scan_count as f64 * OUTSIDE_SHEET_MIN_INTERIOR_COVERAGE
        || (interior_non_white as f64)
            < interior_total as f64 * OUTSIDE_SHEET_MIN_INTERIOR_PAPER_FRACTION
    {
        return None;
    }

    Some(LinearBoundary { slope, intercept })
}

pub(super) fn has_significant_chroma(chroma: ChromaEvidence) -> bool {
    chroma.has_vivid_swatch
        || chroma.colored_fraction + COLOR_PIXEL_FRACTION_HYSTERESIS >= COLOR_PIXEL_FRACTION_FLOOR
        || chroma
            .largest_component_pixels
            .saturating_add(CHROMA_COMPONENT_HYSTERESIS_PIXELS)
            >= SIGNIFICANT_CHROMA_COMPONENT_PIXELS
        || (chroma.colored_fraction >= VIVID_MARK_FRACTION_FLOOR
            && chroma.mean_saturation >= VIVID_MARK_SATURATION_FLOOR)
}

#[inline]
fn chroma_vector(pixel: [f64; 3]) -> [f64; 3] {
    let mean = (pixel[0] + pixel[1] + pixel[2]) / 3.0;
    [pixel[0] - mean, pixel[1] - mean, pixel[2] - mean]
}

#[inline]
fn dot(left: [f64; 3], right: [f64; 3]) -> f64 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

#[inline]
fn norm(vector: [f64; 3]) -> f64 {
    dot(vector, vector).sqrt()
}

const CHROMA_STRIP_ROWS: usize = 64;

fn dominant_ink_color(
    gray: &GrayImage,
    rgb: &RgbImage,
    sheet: &SheetBounds,
    in_sheet_count: usize,
    background: [f64; 3],
    bright_cutoff: u8,
    ink_otsu: u8,
    text_line_count: usize,
) -> Option<[f64; 3]> {
    if text_line_count == 0 {
        return None;
    }
    let ink_cutoff = ink_otsu.min(bright_cutoff.saturating_sub(12));
    let paper_chroma = chroma_vector(background);
    let paper_tint = norm(paper_chroma);
    let height = gray.height();
    let has_vert = sheet.has_vertical_surround();
    let strip_count = height.div_ceil(CHROMA_STRIP_ROWS);
    let partials: Vec<([[usize; 256]; 3], usize)> = (0..strip_count)
        .into_par_iter()
        .map(|strip| {
            let y0 = strip * CHROMA_STRIP_ROWS;
            let y1 = (y0 + CHROMA_STRIP_ROWS).min(height);
            let mut local_hist = [[0usize; 256]; 3];
            let mut local_count = 0usize;
            for y in y0..y1 {
                let (x_start, x_end) = sheet.row_x_bounds(y);
                if x_start >= x_end {
                    continue;
                }
                let gray_row = gray.row(y);
                let rgb_row = rgb.row(y);
                for (x, &luma) in gray_row.iter().enumerate().take(x_end).skip(x_start) {
                    if luma > ink_cutoff {
                        continue;
                    }
                    if has_vert && sheet.is_outside_vertical(x, y) {
                        continue;
                    }
                    let off = x * 3;
                    let pixel = [rgb_row[off], rgb_row[off + 1], rgb_row[off + 2]];
                    let ink_chroma = chroma_vector(pixel.map(f64::from));
                    let ink_tint = norm(ink_chroma);
                    let neutral_ink = ink_tint <= 18.0;
                    let same_tint_family = paper_tint >= 8.0
                        && ink_tint >= 8.0
                        && dot(paper_chroma, ink_chroma) / (paper_tint * ink_tint) >= 0.82;
                    if !neutral_ink && !same_tint_family {
                        // A seal or a photograph can occupy enough of the Otsu-dark
                        // class to corrupt independent per-channel quantiles into a
                        // color that never existed. Only samples plausibly belonging
                        // to the paper's ink family may estimate its endpoint.
                        continue;
                    }
                    local_hist[0][pixel[0] as usize] += 1;
                    local_hist[1][pixel[1] as usize] += 1;
                    local_hist[2][pixel[2] as usize] += 1;
                    local_count += 1;
                }
            }
            (local_hist, local_count)
        })
        .collect();
    let mut histograms = [[0usize; 256]; 3];
    let mut count = 0usize;
    for (local_hist, local_count) in partials {
        count += local_count;
        for channel in 0..3 {
            for bin in 0..256 {
                histograms[channel][bin] += local_hist[channel][bin];
            }
        }
    }
    let minimum_samples = in_sheet_count / 10_000;
    // Rasterized glyph edges can outnumber their solid cores by a wide margin.
    // The median of the whole Otsu-dark class therefore lands halfway between
    // paper and ink, causing the actual cores to fall beyond the modeled
    // paper->ink segment and masquerade as independent color. A low robust
    // quantile anchors the segment at the ink core while remaining insensitive
    // to a handful of compression outliers.
    (count >= minimum_samples.max(16)).then(|| {
        histograms
            .map(|histogram| histogram_percentile(&histogram, count.saturating_sub(1) / 10) as f64)
    })
}

#[derive(Clone, Copy)]
struct PaperInkSegment {
    paper: [f64; 3],
    direction: [f64; 3],
    length_squared: f64,
}

impl PaperInkSegment {
    #[inline]
    fn from_endpoints(paper: [f64; 3], ink: [f64; 3]) -> Option<Self> {
        let direction = [ink[0] - paper[0], ink[1] - paper[1], ink[2] - paper[2]];
        let length_squared = dot(direction, direction);
        (length_squared > f64::EPSILON).then_some(Self {
            paper,
            direction,
            length_squared,
        })
    }

    #[inline]
    fn explains(self, pixel: [u8; 3]) -> bool {
        let pixel = pixel.map(f64::from);
        let offset = [
            pixel[0] - self.paper[0],
            pixel[1] - self.paper[1],
            pixel[2] - self.paper[2],
        ];
        let projection = dot(offset, self.direction) / self.length_squared;
        if !(-0.08..=1.20).contains(&projection) {
            return false;
        }
        let residual = [
            offset[0] - projection * self.direction[0],
            offset[1] - projection * self.direction[1],
            offset[2] - projection * self.direction[2],
        ];
        // JPEG ringing around antialiased tinted glyphs can move a paper/ink
        // mixture by roughly twenty channel levels away from the ideal segment.
        // Keeping the tolerance below the independent-color noise floor still
        // rejects seals and photos while preventing their presence from turning
        // ordinary tinted text into Mixed-background ownership.
        norm(residual) <= 24.0
    }
}

fn paper_ink_model(
    gray: &GrayImage,
    rgb: &RgbImage,
    sheet: &SheetBounds,
    in_sheet_count: usize,
    background: [f64; 3],
    bright_cutoff: u8,
    ink_otsu: u8,
    text_line_count: usize,
) -> Option<([f64; 3], [f64; 3])> {
    let ink = dominant_ink_color(
        gray,
        rgb,
        sheet,
        in_sheet_count,
        background,
        bright_cutoff,
        ink_otsu,
        text_line_count,
    )?;
    let paper_chroma = chroma_vector(background);
    let ink_chroma = chroma_vector(ink);
    let paper_tint = norm(paper_chroma);
    let ink_tint = norm(ink_chroma);
    let neutral_ink = ink_tint <= 18.0;
    let same_tint_family = paper_tint >= 8.0
        && ink_tint >= 8.0
        && dot(paper_chroma, ink_chroma) / (paper_tint * ink_tint) >= 0.82;
    (neutral_ink || same_tint_family).then_some((background, ink))
}

pub(super) fn chroma_evidence(
    gray: &GrayImage,
    rgb: Option<&RgbImage>,
    text_line_count: usize,
) -> ChromaEvidence {
    chroma_evidence_and_mask(gray, rgb, text_line_count).0
}

/// Pixels whose color cannot be explained by the page's paper-to-ink color
/// axis. This deliberately excludes uniform tinted paper, verified outside-
/// sheet neutral surrounds, matching colored ink, and smooth warm-paper margin
/// drift, while retaining an independent seal, annotation, sticker, photograph,
/// or plate.
///
/// The mode selector, blank-page veto, and Mixed renderer share this single
/// ownership verdict.
pub(crate) fn independent_chroma_mask(
    gray: &GrayImage,
    rgb: Option<&RgbImage>,
    text_line_count: usize,
) -> Option<BinaryImage> {
    let (_, mask) = chroma_evidence_and_mask(gray, rgb, text_line_count);
    mask.filter(|mask| mask.count_black() > 0)
}

pub(super) fn chroma_evidence_and_mask(
    gray: &GrayImage,
    rgb: Option<&RgbImage>,
    text_line_count: usize,
) -> (ChromaEvidence, Option<BinaryImage>) {
    let Some(rgb) = rgb else {
        return (ChromaEvidence::default(), None);
    };
    let width = gray.width();
    let height = gray.height();
    let sheet = SheetBounds::detect(gray, rgb);
    let has_surround = sheet.has_verified_surround();
    let has_vert = sheet.has_vertical_surround();
    let (gray_histogram, in_sheet_count) = if !has_surround {
        let strip_count = height.div_ceil(CHROMA_STRIP_ROWS);
        let partials: Vec<[usize; 256]> = (0..strip_count)
            .into_par_iter()
            .map(|strip| {
                let y0 = strip * CHROMA_STRIP_ROWS;
                let y1 = (y0 + CHROMA_STRIP_ROWS).min(height);
                let mut h0 = [0usize; 256];
                let mut h1 = [0usize; 256];
                let mut h2 = [0usize; 256];
                let mut h3 = [0usize; 256];
                for y in y0..y1 {
                    let mut chunks = gray.row(y).chunks_exact(4);
                    for c in &mut chunks {
                        h0[c[0] as usize] += 1;
                        h1[c[1] as usize] += 1;
                        h2[c[2] as usize] += 1;
                        h3[c[3] as usize] += 1;
                    }
                    for &luma in chunks.remainder() {
                        h0[luma as usize] += 1;
                    }
                }
                for bin in 0..256 {
                    h0[bin] += h1[bin] + h2[bin] + h3[bin];
                }
                h0
            })
            .collect();
        let mut hist = [0usize; 256];
        for local_hist in partials {
            for bin in 0..256 {
                hist[bin] += local_hist[bin];
            }
        }
        (hist, width.saturating_mul(height))
    } else {
        let strip_count = height.div_ceil(CHROMA_STRIP_ROWS);
        let partials: Vec<([usize; 256], usize)> = (0..strip_count)
            .into_par_iter()
            .map(|strip| {
                let y0 = strip * CHROMA_STRIP_ROWS;
                let y1 = (y0 + CHROMA_STRIP_ROWS).min(height);
                let mut local_hist = [0usize; 256];
                let mut local_count = 0usize;
                for y in y0..y1 {
                    let (x_start, x_end) = sheet.row_x_bounds(y);
                    if x_start >= x_end {
                        continue;
                    }
                    let gray_row = gray.row(y);
                    if !has_vert {
                        for &luma in &gray_row[x_start..x_end] {
                            local_hist[luma as usize] += 1;
                        }
                        local_count += x_end - x_start;
                    } else {
                        for x in x_start..x_end {
                            if sheet.is_outside_vertical(x, y) {
                                continue;
                            }
                            local_hist[gray_row[x] as usize] += 1;
                            local_count += 1;
                        }
                    }
                }
                (local_hist, local_count)
            })
            .collect();
        let mut hist = [0usize; 256];
        let mut total = 0usize;
        for (local_hist, local_count) in partials {
            total += local_count;
            for bin in 0..256 {
                hist[bin] += local_hist[bin];
            }
        }
        (hist, total)
    };
    if in_sheet_count == 0 {
        return (ChromaEvidence::default(), None);
    }
    let bright_rank = (in_sheet_count as f64 * 0.7).floor() as usize;
    let bright_cutoff = histogram_percentile(&gray_histogram, bright_rank);
    let otsu_hist_u64 = gray_histogram.map(|c| c as u64);
    let ink_otsu = otsu_from_histogram(&otsu_hist_u64);

    let strip_count = height.div_ceil(CHROMA_STRIP_ROWS);
    let bg_partials: Vec<([[usize; 256]; 3], usize)> = (0..strip_count)
        .into_par_iter()
        .map(|strip| {
            let y0 = strip * CHROMA_STRIP_ROWS;
            let y1 = (y0 + CHROMA_STRIP_ROWS).min(height);
            let mut local_hist = [[0usize; 256]; 3];
            let mut local_count = 0usize;
            for y in y0..y1 {
                let (x_start, x_end) = sheet.row_x_bounds(y);
                if x_start >= x_end {
                    continue;
                }
                let gray_row = gray.row(y);
                let rgb_row = rgb.row(y);
                for (x, &luma) in gray_row.iter().enumerate().take(x_end).skip(x_start) {
                    if luma < bright_cutoff {
                        continue;
                    }
                    if has_vert && sheet.is_outside_vertical(x, y) {
                        continue;
                    }
                    let off = x * 3;
                    local_hist[0][rgb_row[off] as usize] += 1;
                    local_hist[1][rgb_row[off + 1] as usize] += 1;
                    local_hist[2][rgb_row[off + 2] as usize] += 1;
                    local_count += 1;
                }
            }
            (local_hist, local_count)
        })
        .collect();
    let mut background_histograms = [[0usize; 256]; 3];
    let mut background_count = 0usize;
    for (local_hist, local_count) in bg_partials {
        background_count += local_count;
        for channel in 0..3 {
            for bin in 0..256 {
                background_histograms[channel][bin] += local_hist[channel][bin];
            }
        }
    }
    if background_count == 0 {
        return (ChromaEvidence::default(), None);
    }
    let background = background_histograms
        .map(|histogram| histogram_percentile(&histogram, background_count / 2).max(1) as f64);
    let background_mean = background.iter().sum::<f64>() / 3.0;
    let background_chroma = chroma_vector(background);
    let background_tint = norm(background_chroma);
    let background_chroma_norm_sq = dot(background_chroma, background_chroma);
    let paper_ink_segment = paper_ink_model(
        gray,
        rgb,
        &sheet,
        in_sheet_count,
        background,
        bright_cutoff,
        ink_otsu,
        text_line_count,
    )
    .and_then(|(paper, ink)| PaperInkSegment::from_endpoints(paper, ink));

    let background_scale = [
        background_mean / background[0],
        background_mean / background[1],
        background_mean / background[2],
    ];
    let balanced_rgb = |pixel: [u8; 3]| -> [f64; 3] {
        [
            f64::from(pixel[0]) * background_scale[0],
            f64::from(pixel[1]) * background_scale[1],
            f64::from(pixel[2]) * background_scale[2],
        ]
    };

    // Evaluates pixel saturation for an already-known in-sheet pixel `(x, y)`.
    // Checks the candidate chroma/saturation threshold BEFORE computing the
    // paper-ink segment and paper-tint projections: those models can only clear
    // a pixel to `[0.0; 3]` (`None`) and never change a passing pixel's value,
    // so early rejection is bit-identical while skipping >98% of `sqrt` work.
    let in_sheet_pixel_saturation = |x: usize, y: usize, luma: u8, pixel: [u8; 3]| -> Option<f64> {
        let dark_ink = luma <= DARK_LUMINANCE_CUTOFF;
        let noise_floor = if dark_ink {
            DARK_CHROMA_NOISE_FLOOR
        } else {
            CHROMA_NOISE_FLOOR
        };
        let compared = if dark_ink {
            pixel.map(f64::from)
        } else {
            balanced_rgb(pixel)
        };
        let minimum = compared[0].min(compared[1]).min(compared[2]);
        let maximum = compared[0].max(compared[1]).max(compared[2]);
        let chroma = maximum - minimum;
        if chroma < noise_floor {
            return None;
        }
        let saturation = chroma / maximum.max(1.0);
        if saturation < CHROMA_SATURATION_FLOOR {
            return None;
        }

        let raw_min = pixel[0].min(pixel[1]).min(pixel[2]);
        let raw_max = pixel[0].max(pixel[1]).max(pixel[2]);
        let raw_spread = raw_max - raw_min;
        let raw_chroma = f64::from(raw_spread);
        let raw_saturation = raw_chroma / f64::from(raw_max).max(1.0);
        let passes_absolute_chroma =
            raw_chroma >= noise_floor && raw_saturation >= CHROMA_SATURATION_FLOOR;

        // Guard strictly reference-amplified votes: bright near-neutral pixels
        // (and 1px surround-to-paper anti-aliased blending pixels right on a
        // verified white-surround boundary) that fail absolute chroma on their
        // own must not inherit false chroma from a warm paper reference.
        if !passes_absolute_chroma
            && ((raw_spread <= MAX_NEUTRAL_HIGHLIGHT_SPREAD && luma >= MIN_NEUTRAL_HIGHLIGHT_LUMA)
                || (has_surround && sheet.is_on_verified_surround_rim(x, y)))
        {
            return None;
        }

        if paper_ink_segment.is_some_and(|seg| seg.explains(pixel)) {
            return None;
        }

        let follows_paper_tint = (dark_ink
            || (text_line_count < MIN_TEXT_LINES && luma <= bright_cutoff))
            && background_tint >= 8.0
            && {
                let pixel_chroma = chroma_vector(pixel.map(f64::from));
                let pixel_tint = norm(pixel_chroma);
                pixel_tint >= 8.0
                    && dot(background_chroma, pixel_chroma) / (background_tint * pixel_tint) >= 0.82
                    && (dark_ink || {
                        let scale =
                            dot(background_chroma, pixel_chroma) / background_chroma_norm_sq;
                        let residual = [
                            pixel_chroma[0] - scale * background_chroma[0],
                            pixel_chroma[1] - scale * background_chroma[1],
                            pixel_chroma[2] - scale * background_chroma[2],
                        ];
                        norm(residual) <= CHROMA_NOISE_FLOOR
                    })
            };
        if follows_paper_tint {
            return None;
        }

        Some(saturation)
    };

    let pixel_saturation = |x: usize, y: usize| -> Option<f64> {
        if has_surround && sheet.is_outside_sheet(x, y) {
            return None;
        }
        in_sheet_pixel_saturation(x, y, gray.get(x, y), rgb.get(x, y))
    };

    let mut chroma_mask = BinaryImage::new(width, height);
    let wpl = chroma_mask.words_per_line();
    let strip_results: Vec<(usize, Vec<f64>)> = if wpl > 0 {
        chroma_mask
            .words_mut()
            .par_chunks_mut(wpl * CHROMA_STRIP_ROWS)
            .enumerate()
            .map(|(strip, words_chunk)| {
                let y0 = strip * CHROMA_STRIP_ROWS;
                let rows_in_strip = words_chunk.len() / wpl;
                let mut local_colored = 0usize;
                let mut local_sats = Vec::new();
                for dy in 0..rows_in_strip {
                    let y = y0 + dy;
                    let (x_start, x_end) = sheet.row_x_bounds(y);
                    if x_start >= x_end {
                        continue;
                    }
                    let gray_row = gray.row(y);
                    let rgb_row = rgb.row(y);
                    let row_words = &mut words_chunk[dy * wpl..(dy + 1) * wpl];
                    for x in x_start..x_end {
                        if has_vert && sheet.is_outside_vertical(x, y) {
                            continue;
                        }
                        let off = x * 3;
                        let pixel = [rgb_row[off], rgb_row[off + 1], rgb_row[off + 2]];
                        if let Some(saturation) =
                            in_sheet_pixel_saturation(x, y, gray_row[x], pixel)
                        {
                            local_colored += 1;
                            local_sats.push(saturation);
                            row_words[x >> 5] |= 1u32 << (31 - (x & 31));
                        }
                    }
                }
                (local_colored, local_sats)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut colored = 0usize;
    let mut saturation_sum = 0.0;
    for (strip_colored, strip_sats) in strip_results {
        colored += strip_colored;
        for sat in strip_sats {
            saturation_sum += sat;
        }
    }
    if colored == 0 {
        return (
            ChromaEvidence {
                paper_tint: background_tint,
                ..ChromaEvidence::default()
            },
            Some(chroma_mask),
        );
    }

    // A photographed book carries its fore-edge, gutter or head as a thin
    // tinted strip or smooth warm-paper margin drift along the sheet/fold
    // border. Misregistered color planes fringe every black glyph; a fringe
    // lies wholly within reach of neutral ink, while a colored mark has pixels
    // of its own beyond it.
    let components = ComponentMap::from_binary(&chroma_mask);
    let fringe_pixels = (text_line_count > 0 && !components.components().is_empty()).then(|| {
        let ink_cutoff = ink_otsu.min(bright_cutoff.saturating_sub(12));
        let neutral_ink = BinaryImage::from_fn_parallel(gray.width(), gray.height(), |x, y| {
            gray.get(x, y) <= ink_cutoff && !chroma_mask.get(x, y) && !sheet.is_outside_sheet(x, y)
        });
        components.mask_counts_by_component(&dilate(
            &neutral_ink,
            GLYPH_FRINGE_RADIUS,
            GLYPH_FRINGE_RADIUS,
        ))
    });
    let drift_ctx = DriftContext {
        gray,
        rgb,
        sheet: &sheet,
        bright_cutoff,
        balanced_rgb: &balanced_rgb,
        saturation: |x, y| pixel_saturation(x, y).unwrap_or(0.0),
    };
    // A 1.5 mm legend key is only nine pixels across at analysis scale.
    // Require vivid ink in most of a compact box, after excluding fringes,
    // strips and paper drift. Sparse noise and long strokes do not qualify.
    let is_vivid_swatch = |component: &Component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        if width.min(height) < 8
            || width.max(height) > 2 * width.min(height)
            || component.area * 4 < 3 * width * height
        {
            return false;
        }
        let mut vivid = 0;
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if components.label_at(x, y) == component.label
                    && pixel_saturation(x, y).is_some_and(|s| s >= VIVID_MARK_SATURATION_FLOOR)
                {
                    vivid += 1;
                }
            }
        }
        vivid * 4 >= 3 * width * height
    };
    let mut has_vivid_swatch = false;
    let mut largest_component_pixels = 0;
    let mut partially_trimmed = false;
    for component in components.components() {
        let fringe = fringe_pixels
            .as_ref()
            .is_some_and(|inside| inside[component.label as usize] == component.area);
        let edge_strip =
            is_unverified_raster_edge_strip(component, gray.width(), gray.height(), &sheet);
        if fringe || edge_strip {
            for y in component.top..=component.bottom {
                for x in component.left..=component.right {
                    if components.label_at(x, y) == component.label {
                        colored -= 1;
                        saturation_sum -= pixel_saturation(x, y).unwrap_or(0.0);
                        chroma_mask.set(x, y, false);
                    }
                }
            }
            continue;
        }
        let shadow_removal = if text_line_count > 0 {
            classify_verified_sheet_edge_shadow_strip(component, &components, &drift_ctx)
        } else {
            BoundaryDriftRemoval::None
        };
        let drift_removal = match shadow_removal {
            BoundaryDriftRemoval::None => classify_boundary_paper_drift(
                component,
                &components,
                &drift_ctx,
                text_line_count > 0,
            ),
            other => other,
        };
        match drift_removal {
            BoundaryDriftRemoval::None => {
                largest_component_pixels = largest_component_pixels.max(component.area);
                if !has_vivid_swatch
                    && largest_component_pixels < SIGNIFICANT_CHROMA_COMPONENT_PIXELS
                {
                    has_vivid_swatch = is_vivid_swatch(component);
                }
            }
            BoundaryDriftRemoval::All => {
                for y in component.top..=component.bottom {
                    for x in component.left..=component.right {
                        if components.label_at(x, y) == component.label {
                            colored -= 1;
                            saturation_sum -= pixel_saturation(x, y).unwrap_or(0.0);
                            chroma_mask.set(x, y, false);
                        }
                    }
                }
            }
            BoundaryDriftRemoval::Pixels(to_clear) => {
                let cleared_count = to_clear.len();
                for (x, y) in to_clear {
                    colored -= 1;
                    saturation_sum -= pixel_saturation(x, y).unwrap_or(0.0);
                    chroma_mask.set(x, y, false);
                }
                if cleared_count < component.area {
                    partially_trimmed = true;
                }
            }
        }
    }
    if partially_trimmed {
        largest_component_pixels = ComponentMap::from_binary(&chroma_mask)
            .components()
            .iter()
            .map(|component| component.area)
            .max()
            .unwrap_or(0);
    }
    (
        ChromaEvidence {
            has_vivid_swatch,
            colored_fraction: colored as f64 / in_sheet_count.max(1) as f64,
            largest_component_pixels,
            mean_saturation: saturation_sum / colored.max(1) as f64,
            paper_tint: background_tint,
        },
        Some(chroma_mask),
    )
}

/// Whether a component is a thin strip confined to the raster edge band and
/// running along that edge (used by faint-stroke preservation and chroma
/// raster-edge slivers; never shifted inward onto a verified sheet).
pub(crate) fn is_leaf_edge_strip(component: &Component, width: usize, height: usize) -> bool {
    let band_x = (width as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let band_y = (height as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let component_width = component.right - component.left + 1;
    let component_height = component.bottom - component.top + 1;
    let along_side = (component.right < band_x || component.left >= width.saturating_sub(band_x))
        && component_height >= component_width * LEAF_EDGE_STRIP_MIN_ELONGATION;
    let along_top_or_bottom = (component.bottom < band_y
        || component.top >= height.saturating_sub(band_y))
        && component_width >= component_height * LEAF_EDGE_STRIP_MIN_ELONGATION;
    along_side || along_top_or_bottom
}

/// Raster-edge sliver check for chroma components: applies only along raster
/// borders that have NO verified outside-sheet surround. Once a side's physical
/// sheet edge is verified (`sheet.sides[side].is_some()`), outside-sheet pixels
/// are already excluded and any remaining pixels near that border are on-sheet.
fn is_unverified_raster_edge_strip(
    component: &Component,
    width: usize,
    height: usize,
    sheet: &SheetBounds,
) -> bool {
    let band_x = (width as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let band_y = (height as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let component_width = component.right - component.left + 1;
    let component_height = component.bottom - component.top + 1;
    let along_left = sheet.sides[0].is_none()
        && component.right < band_x
        && component_height >= component_width * LEAF_EDGE_STRIP_MIN_ELONGATION;
    let along_right = sheet.sides[2].is_none()
        && component.left >= width.saturating_sub(band_x)
        && component_height >= component_width * LEAF_EDGE_STRIP_MIN_ELONGATION;
    let along_top = sheet.sides[1].is_none()
        && component.bottom < band_y
        && component_width >= component_height * LEAF_EDGE_STRIP_MIN_ELONGATION;
    let along_bottom = sheet.sides[3].is_none()
        && component.top >= height.saturating_sub(band_y)
        && component_width >= component_height * LEAF_EDGE_STRIP_MIN_ELONGATION;
    along_left || along_right || along_top || along_bottom
}

/// Whether the verified physical sheet edge on `side` at coordinate `u` carries
/// a dark cut-rail / shadow pixel (`luma <= dark_shadow_cutoff`) within
/// `[d_edge - 1, d_edge + 6)`.
#[inline]
fn has_dark_cut_rail_at_edge(
    gray: &GrayImage,
    sheet: &SheetBounds,
    side: usize,
    u: usize,
    dark_shadow_cutoff: u8,
) -> bool {
    let Some(line) = sheet.sides[side] else {
        return false;
    };
    let (w, h) = (gray.width(), gray.height());
    let is_horiz = side == 1 || side == 3;
    let extent = if is_horiz { h } else { w };
    let d_edge = side_depth_at(Some(line), u, extent).round() as isize;
    let d_lo = (d_edge - 1).max(0) as usize;
    let d_hi = (d_edge + 6).min(extent as isize) as usize;
    for d in d_lo..d_hi {
        let (x, y) = match side {
            0 => (d, u),
            1 => (u, d),
            2 => (w - 1 - d, u),
            _ => (u, h - 1 - d),
        };
        if gray.get(x, y) <= dark_shadow_cutoff {
            return true;
        }
    }
    false
}

struct DriftContext<'a, B, S> {
    gray: &'a GrayImage,
    rgb: &'a RgbImage,
    sheet: &'a SheetBounds,
    bright_cutoff: u8,
    balanced_rgb: &'a B,
    saturation: S,
}

/// Positive-evidence check for a narrow dark physical sheet-cut shadow running
/// directly on a verified sheet edge (`sheet.sides[side].is_some()`). Clears
/// only the rail/shadow-owned pixels (`d <= band_limit` with low shadow-like
/// saturation or dark cut-rail pixels at `d <= 4 px`), so a connected vivid
/// stamp or separate on-sheet mark near the rail is always preserved.
fn classify_verified_sheet_edge_shadow_strip<B, S>(
    component: &Component,
    components: &ComponentMap,
    ctx: &DriftContext<'_, B, S>,
) -> BoundaryDriftRemoval
where
    B: Fn([u8; 3]) -> [f64; 3],
    S: Fn(usize, usize) -> f64,
{
    if !ctx.sheet.has_verified_surround() || component.area == 0 {
        return BoundaryDriftRemoval::None;
    }
    let band_x = (ctx.sheet.sheet_width * BLANK_EDGE_BAND_FRACTION).ceil();
    let band_y = (ctx.sheet.sheet_height * BLANK_EDGE_BAND_FRACTION).ceil();
    let component_width = component.right - component.left + 1;
    let component_height = component.bottom - component.top + 1;
    let dark_shadow_cutoff = ctx.bright_cutoff.saturating_sub(55);

    for (side, boundary) in ctx.sheet.sides.iter().enumerate() {
        if boundary.is_none() {
            continue;
        }
        let is_horiz = side == 1 || side == 3;
        let elongated = if is_horiz {
            component_width >= component_height * LEAF_EDGE_STRIP_MIN_ELONGATION
        } else {
            component_height >= component_width * LEAF_EDGE_STRIP_MIN_ELONGATION
        };
        if !elongated {
            continue;
        }
        let band_limit = if is_horiz { band_y } else { band_x };
        let span_len = if is_horiz {
            component_width
        } else {
            component_height
        };
        let mut inside_band = 0usize;
        let mut min_d = f64::INFINITY;
        let mut dark_shadow_span = vec![false; span_len];
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if components.label_at(x, y) != component.label {
                    continue;
                }
                let d = ctx.sheet.signed_distances(x, y)[side].max(0.0);
                if d < min_d {
                    min_d = d;
                }
                if d <= band_limit {
                    inside_band += 1;
                }
                if d <= 4.0 && ctx.gray.get(x, y) <= dark_shadow_cutoff {
                    let slot = if is_horiz {
                        x - component.left
                    } else {
                        y - component.top
                    };
                    dark_shadow_span[slot] = true;
                }
            }
        }
        let dark_span_count = dark_shadow_span.into_iter().filter(|&v| v).count();
        if min_d > 2.0
            || (inside_band as f64) < EDGE_SHADE_MIN_BAND_FRACTION * component.area as f64
            || dark_span_count * 100 < span_len * 35
        {
            continue;
        }
        // Clear only rail/shadow-owned pixels, preserving any connected high-
        // saturation stamp or non-shadow interior mark.
        let mut to_clear = Vec::with_capacity(component.area);
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if components.label_at(x, y) != component.label {
                    continue;
                }
                let d = ctx.sheet.signed_distances(x, y)[side].max(0.0);
                if d > band_limit {
                    continue;
                }
                let sat = (ctx.saturation)(x, y);
                let luma = ctx.gray.get(x, y);
                let bal = (ctx.balanced_rgb)(ctx.rgb.get(x, y));
                let dark_cut_pixel = d <= 4.0 && luma <= dark_shadow_cutoff && sat < 0.30;
                let low_sat_shadow = sat < 0.25 && (is_warm_paper_hue(bal) || d <= 6.0);
                if dark_cut_pixel || low_sat_shadow {
                    to_clear.push((x, y));
                }
            }
        }
        if to_clear.len() == component.area {
            return BoundaryDriftRemoval::All;
        }
        if !to_clear.is_empty() {
            return BoundaryDriftRemoval::Pixels(to_clear);
        }
    }
    BoundaryDriftRemoval::None
}

enum BoundaryDriftRemoval {
    None,
    All,
    Pixels(Vec<(usize, usize)>),
}

#[inline]
fn balanced_chroma_magnitude(balanced: [f64; 3]) -> f64 {
    let min = balanced[0].min(balanced[1]).min(balanced[2]);
    let max = balanced[0].max(balanced[1]).max(balanced[2]);
    max - min
}

#[inline]
fn is_warm_paper_hue(balanced: [f64; 3]) -> bool {
    let [r, g, b] = balanced;
    r >= g - 3.0 && g >= b + 6.0 && (r - g) <= 0.65 * (r - b).max(1.0)
}

/// Geometry- and smoothness-grounded verdict rejecting sheet/fold boundary paper
/// drift while preserving abrupt or independently owned chroma (stamps, seals,
/// faded marginal annotations, stickers, and color plates), including marks
/// that directly touch warm margin drift.
fn classify_boundary_paper_drift<B, S>(
    component: &Component,
    components: &ComponentMap,
    ctx: &DriftContext<'_, B, S>,
    allow_legacy_edge_shade: bool,
) -> BoundaryDriftRemoval
where
    B: Fn([u8; 3]) -> [f64; 3],
    S: Fn(usize, usize) -> f64,
{
    let (gray, rgb, sheet, bright_cutoff, balanced_rgb, saturation) = (
        ctx.gray,
        ctx.rgb,
        ctx.sheet,
        ctx.bright_cutoff,
        ctx.balanced_rgb,
        &ctx.saturation,
    );
    let (width, height) = (components.width(), components.height());
    let raster_band_x = (width as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let raster_band_y = (height as f64 * BLANK_EDGE_BAND_FRACTION).ceil() as usize;
    let area = component.area;
    if area == 0 {
        return BoundaryDriftRemoval::None;
    }

    let mut raster_sides_4pct = [0usize; 4];
    let mut saturation_sum = 0.0;
    let mut in_smooth_band = 0usize;
    let mut in_outer_band = 0usize;
    let mut warm_pixels = 0usize;
    let mut min_abs_d = f64::INFINITY;
    let mut min_abs_d_side = 0usize;
    let mut row_covered_l = vec![false; component.bottom - component.top + 1];
    let mut row_covered_r = vec![false; component.bottom - component.top + 1];
    let mut col_covered_t = vec![false; component.right - component.left + 1];
    let mut col_covered_b = vec![false; component.right - component.left + 1];

    let mut tail_1_ratios = Vec::new();
    let mut tail_2_ratios = Vec::new();
    let mut luma_corr_ok = 0usize;
    let mut smooth_samples = 0usize;
    let mut abrupt_edge_anchors: Vec<(usize, usize, isize, isize, f64)> = Vec::new();

    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if components.label_at(x, y) != component.label {
                continue;
            }
            let d = sheet.signed_distances(x, y);
            let rel = [
                d[0] / sheet.sheet_width,
                d[1] / sheet.sheet_height,
                d[2] / sheet.sheet_width,
                d[3] / sheet.sheet_height,
            ];
            // Legacy raster-band edge shade applies strictly to unshifted
            // raster borders that have no verified white surround; never shift
            // the `<0.20` saturation shortcut onto the sheet interior.
            if sheet.sides[0].is_none() && x < raster_band_x {
                raster_sides_4pct[0] += 1;
            }
            if sheet.sides[1].is_none() && y < raster_band_y {
                raster_sides_4pct[1] += 1;
            }
            if sheet.sides[2].is_none() && x >= width.saturating_sub(raster_band_x) {
                raster_sides_4pct[2] += 1;
            }
            if sheet.sides[3].is_none() && y >= height.saturating_sub(raster_band_y) {
                raster_sides_4pct[3] += 1;
            }
            saturation_sum += saturation(x, y);

            let mut nearest = 0usize;
            let mut min_rel = rel[0];
            for (side, &value) in rel.iter().enumerate().skip(1) {
                if value < min_rel {
                    min_rel = value;
                    nearest = side;
                }
            }
            let abs_d = d[nearest].max(0.0);
            if abs_d < min_abs_d {
                min_abs_d = abs_d;
                min_abs_d_side = nearest;
            }
            in_smooth_band += usize::from(min_rel <= SMOOTH_DRIFT_BAND_FRACTION);
            in_outer_band += usize::from(min_rel <= SMOOTH_DRIFT_OUTER_BAND_FRACTION);

            match nearest {
                0 => row_covered_l[y - component.top] = true,
                1 => col_covered_t[x - component.left] = true,
                2 => row_covered_r[y - component.top] = true,
                _ => col_covered_b[x - component.left] = true,
            }

            let bal_here = balanced_rgb(rgb.get(x, y));
            if is_warm_paper_hue(bal_here) {
                warm_pixels += 1;
            }

            // Probe inward normal from nearest boundary at inner edge pixels.
            let (dx, dy): (isize, isize) = match nearest {
                0 => (1, 0),
                1 => (0, 1),
                2 => (-1, 0),
                _ => (0, -1),
            };
            let step = |k: isize| -> Option<(usize, usize)> {
                let nx = x as isize + dx * k;
                let ny = y as isize + dy * k;
                (nx >= 0 && ny >= 0 && (nx as usize) < width && (ny as usize) < height)
                    .then_some((nx as usize, ny as usize))
            };
            let Some((nx1, ny1)) = step(1) else {
                continue;
            };
            if components.label_at(nx1, ny1) == component.label {
                continue;
            }
            let (Some((nx2, ny2)), Some((nx4, ny4))) = (step(2), step(4)) else {
                continue;
            };
            let g1 = gray.get(nx1, ny1);
            let g2 = gray.get(nx2, ny2);
            let g4 = gray.get(nx4, ny4);
            if g1 < SMOOTH_DRIFT_PAPER_LUMA_FLOOR
                || g2 < SMOOTH_DRIFT_PAPER_LUMA_FLOOR
                || g4 < SMOOTH_DRIFT_PAPER_LUMA_FLOOR
            {
                continue;
            }
            let c_edge = balanced_chroma_magnitude(bal_here).max(1.0);
            let c1 = balanced_chroma_magnitude(balanced_rgb(rgb.get(nx1, ny1)));
            let c2 = balanced_chroma_magnitude(balanced_rgb(rgb.get(nx2, ny2)));
            let c4 = balanced_chroma_magnitude(balanced_rgb(rgb.get(nx4, ny4)));
            let r1 = c1 / c_edge;
            let r2 = c2 / c_edge;
            tail_1_ratios.push(r1);
            tail_2_ratios.push(r2);
            if r1 < 0.50 || r2 < 0.30 {
                abrupt_edge_anchors.push((x, y, dx, dy, c_edge));
            }
            let g_edge = gray.get(x, y);
            if g4 >= g_edge.saturating_sub(1) && c4 <= c_edge + 2.0 {
                luma_corr_ok += 1;
            }
            smooth_samples += 1;
        }
    }

    let area_f = area as f64;
    // 1. Weak single-side unshifted raster-edge shade (only when that border
    // has no verified white surround; never applied on-sheet).
    let (best_side, best_count) = raster_sides_4pct
        .into_iter()
        .enumerate()
        .max_by_key(|&(_, count)| count)
        .unwrap_or((0, 0));
    let component_width = component.right - component.left + 1;
    let component_height = component.bottom - component.top + 1;
    let elongated_along_best_side = if best_side == 0 || best_side == 2 {
        component_height >= component_width * EDGE_SHADE_MIN_ELONGATION
    } else {
        component_width >= component_height * EDGE_SHADE_MIN_ELONGATION
    };
    let weak_single_side_edge_shade = allow_legacy_edge_shade
        && best_count > 0
        && elongated_along_best_side
        && best_count as f64 >= EDGE_SHADE_MIN_BAND_FRACTION * area_f
        && saturation_sum < EDGE_SHADE_MAX_SATURATION * area_f;
    if weak_single_side_edge_shade {
        return BoundaryDriftRemoval::All;
    }

    // 2. Smooth, luminance-correlated warm-paper drift anchored to verified
    // sheet or fold boundaries (handles fore-edge, head/tail, fold, and
    // L-shaped corner ribbons without any blunt saturation cutoff). When a
    // verified physical sheet edge carries a dark scanner cut rail along the
    // component's span, allow the drift to begin immediately behind that rail.
    let dark_shadow_cutoff = bright_cutoff.saturating_sub(55);
    let anchored_to_boundary = if min_abs_d <= SMOOTH_DRIFT_MAX_ANCHOR_PX {
        true
    } else if min_abs_d <= SMOOTH_DRIFT_RAIL_BACKED_MAX_ANCHOR_PX
        && sheet.sides[min_abs_d_side].is_some()
    {
        let is_horiz = min_abs_d_side == 1 || min_abs_d_side == 3;
        let (u_start, span_len) = if is_horiz {
            (component.left, component_width)
        } else {
            (component.top, component_height)
        };
        let dark_span_count = (u_start..u_start + span_len)
            .filter(|&u| {
                has_dark_cut_rail_at_edge(gray, sheet, min_abs_d_side, u, dark_shadow_cutoff)
            })
            .count();
        dark_span_count * 100 >= span_len * 35
    } else {
        false
    };
    if !anchored_to_boundary
        || (in_smooth_band as f64) < SMOOTH_DRIFT_MIN_BAND_FRACTION * area_f
        || (in_outer_band as f64) < SMOOTH_DRIFT_MIN_OUTER_FRACTION * area_f
        || (warm_pixels as f64) < SMOOTH_DRIFT_MIN_WARM_FRACTION * area_f
        || smooth_samples < SMOOTH_DRIFT_MIN_EDGE_SAMPLES
    {
        return BoundaryDriftRemoval::None;
    }

    let boundary_span = row_covered_l.iter().filter(|&&v| v).count()
        + row_covered_r.iter().filter(|&&v| v).count()
        + col_covered_t.iter().filter(|&&v| v).count()
        + col_covered_b.iter().filter(|&&v| v).count();
    let effective_thickness = area_f / (boundary_span.max(1) as f64);
    let ribbon_ratio = (boundary_span as f64) / effective_thickness.max(1.0);
    if ribbon_ratio < SMOOTH_DRIFT_MIN_RIBBON_RATIO {
        return BoundaryDriftRemoval::None;
    }

    let tail_1 = f64_percentile(&mut tail_1_ratios, 50, 100);
    let tail_2 = f64_percentile(&mut tail_2_ratios, 50, 100);
    let luma_corr_fraction = luma_corr_ok as f64 / smooth_samples as f64;
    if tail_1 < SMOOTH_DRIFT_MIN_TAIL_1PX
        || tail_2 < SMOOTH_DRIFT_MIN_TAIL_2PX
        || luma_corr_fraction < SMOOTH_DRIFT_MIN_LUMA_CORR_FRACTION
    {
        return BoundaryDriftRemoval::None;
    }

    // Partition out non-warm or abrupt portions of a joined component (for
    // example a stamp or annotation touching warm margin drift) so only genuine
    // smooth warm-paper boundary drift pixels are cleared.
    let mut preserved = vec![false; component_width * component_height];
    for &(ax, ay, dx, dy, edge_chroma) in &abrupt_edge_anchors {
        let mut cx = ax as isize;
        let mut cy = ay as isize;
        while cx >= component.left as isize
            && cx <= component.right as isize
            && cy >= component.top as isize
            && cy <= component.bottom as isize
        {
            let ux = cx as usize;
            let uy = cy as usize;
            if components.label_at(ux, uy) != component.label {
                break;
            }
            let cur_chroma = balanced_chroma_magnitude(balanced_rgb(rgb.get(ux, uy)));
            if cur_chroma < edge_chroma * 0.70 || (cur_chroma - edge_chroma).abs() > 12.0 {
                break;
            }
            preserved[(uy - component.top) * component_width + (ux - component.left)] = true;
            cx -= dx;
            cy -= dy;
        }
    }

    // Preserve abrupt warm marks embedded completely inside a connected drift
    // component (whose boundaries never touch the component's outer contour) by
    // detecting coherent boundary-parallel chromatic steps and flood-filling
    // the uniform mark interior within tight balanced-RGB bounds.
    let mut step_seeds_vert = BinaryImage::new(component_width, component_height);
    let mut step_seeds_horiz = BinaryImage::new(component_width, component_height);
    let max_bal_diff = |a: [f64; 3], b: [f64; 3]| -> f64 {
        (a[0] - b[0])
            .abs()
            .max((a[1] - b[1]).abs())
            .max((a[2] - b[2]).abs())
    };
    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if components.label_at(x, y) != component.label || gray.get(x, y) < 150 {
                continue;
            }
            let d = sheet.signed_distances(x, y);
            let rel = [
                d[0] / sheet.sheet_width,
                d[1] / sheet.sheet_height,
                d[2] / sheet.sheet_width,
                d[3] / sheet.sheet_height,
            ];
            let mut nearest = 0usize;
            let mut min_rel = rel[0];
            for (side, &value) in rel.iter().enumerate().skip(1) {
                if value < min_rel {
                    min_rel = value;
                    nearest = side;
                }
            }
            let bal_here = balanced_rgb(rgb.get(x, y));
            if !is_warm_paper_hue(bal_here) {
                continue;
            }
            let c_here = balanced_chroma_magnitude(bal_here);
            let is_vert_margin = nearest == 0 || nearest == 2;
            // Stay away from the perpendicular margin band so corner pixels
            // never mistake the perpendicular edge's ramp for a boundary-
            // parallel chromatic step.
            let perp_margin_ok = if is_vert_margin {
                d[1] >= raster_band_y as f64 && d[3] >= raster_band_y as f64
            } else {
                d[0] >= raster_band_x as f64 && d[2] >= raster_band_x as f64
            };
            if !perp_margin_ok || d[nearest] < 2.0 {
                continue;
            }
            let offsets: [(isize, isize); 2] = if is_vert_margin {
                [(0, -2), (0, 2)]
            } else {
                [(-2, 0), (2, 0)]
            };
            let mut is_step = false;
            for (odx, ody) in offsets {
                let nx = x as isize + odx;
                let ny = y as isize + ody;
                if nx < component.left as isize
                    || nx > component.right as isize
                    || ny < component.top as isize
                    || ny > component.bottom as isize
                {
                    continue;
                }
                let (ux, uy) = (nx as usize, ny as usize);
                if components.label_at(ux, uy) != component.label || gray.get(ux, uy) < 150 {
                    continue;
                }
                let bal_nb = balanced_rgb(rgb.get(ux, uy));
                let c_nb = balanced_chroma_magnitude(bal_nb);
                if c_here - c_nb >= 10.0 && max_bal_diff(bal_here, bal_nb) >= 12.0 {
                    is_step = true;
                    break;
                }
            }
            if is_step {
                if is_vert_margin {
                    step_seeds_vert.set(x - component.left, y - component.top, true);
                } else {
                    step_seeds_horiz.set(x - component.left, y - component.top, true);
                }
            }
        }
    }

    let mut queue: VecDeque<(usize, usize, [f64; 3])> = VecDeque::new();
    for (seed_mask, is_vert_margin) in [(&step_seeds_vert, true), (&step_seeds_horiz, false)] {
        let seed_components = ComponentMap::from_binary(seed_mask);
        for sc in seed_components.components() {
            let perp_span = if is_vert_margin {
                sc.right - sc.left + 1
            } else {
                sc.bottom - sc.top + 1
            };
            if sc.area < 14 || perp_span < 7 {
                continue;
            }
            for ly in sc.top..=sc.bottom {
                for lx in sc.left..=sc.right {
                    if seed_components.label_at(lx, ly) != sc.label {
                        continue;
                    }
                    let idx = ly * component_width + lx;
                    if !preserved[idx] {
                        preserved[idx] = true;
                        let gx = component.left + lx;
                        let gy = component.top + ly;
                        queue.push_back((gx, gy, balanced_rgb(rgb.get(gx, gy))));
                    }
                }
            }
        }
    }
    while let Some((cx, cy, seed_bal)) = queue.pop_front() {
        let cur_bal = balanced_rgb(rgb.get(cx, cy));
        for (odx, ody) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
            let nx = cx as isize + odx;
            let ny = cy as isize + ody;
            if nx < component.left as isize
                || nx > component.right as isize
                || ny < component.top as isize
                || ny > component.bottom as isize
            {
                continue;
            }
            let (ux, uy) = (nx as usize, ny as usize);
            let idx = (uy - component.top) * component_width + (ux - component.left);
            if preserved[idx]
                || components.label_at(ux, uy) != component.label
                || gray.get(ux, uy) < 150
            {
                continue;
            }
            let nb_bal = balanced_rgb(rgb.get(ux, uy));
            if max_bal_diff(nb_bal, cur_bal) <= 5.0 && max_bal_diff(nb_bal, seed_bal) <= 8.0 {
                preserved[idx] = true;
                queue.push_back((ux, uy, seed_bal));
            }
        }
    }

    let mut to_clear = Vec::with_capacity(area);
    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if components.label_at(x, y) != component.label {
                continue;
            }
            if preserved[(y - component.top) * component_width + (x - component.left)] {
                continue;
            }
            let d = sheet.signed_distances(x, y);
            let rel = [
                d[0] / sheet.sheet_width,
                d[1] / sheet.sheet_height,
                d[2] / sheet.sheet_width,
                d[3] / sheet.sheet_height,
            ];
            let mut nearest = 0usize;
            let mut min_rel = rel[0];
            for (side, &value) in rel.iter().enumerate().skip(1) {
                if value < min_rel {
                    min_rel = value;
                    nearest = side;
                }
            }
            if min_rel > SMOOTH_DRIFT_OUTER_BAND_FRACTION {
                continue;
            }
            let bal_here = balanced_rgb(rgb.get(x, y));
            if !is_warm_paper_hue(bal_here) {
                // Allow clearing a low-saturation cool scanner-cut rail halo
                // only when it hugs a verified physical sheet edge backed by
                // dark cut-rail pixels at this exact row/column.
                let u = if nearest == 1 || nearest == 3 { x } else { y };
                let rail_halo = sheet.sides[nearest].is_some()
                    && d[nearest] <= 6.0
                    && saturation(x, y) < 0.22
                    && has_dark_cut_rail_at_edge(gray, sheet, nearest, u, dark_shadow_cutoff);
                if !rail_halo {
                    continue;
                }
            }
            to_clear.push((x, y));
        }
    }
    if to_clear.len() == area {
        BoundaryDriftRemoval::All
    } else if to_clear.is_empty() {
        BoundaryDriftRemoval::None
    } else {
        BoundaryDriftRemoval::Pixels(to_clear)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode_select::{
        is_blank_scan_candidate, recommend_output_mode, OutputModeRecommendationReason,
        PreparedModeEvidence,
    };
    use crate::OutputMode;

    fn rgb_to_gray(rgb: &RgbImage) -> GrayImage {
        let mut gray = GrayImage::new(rgb.width(), rgb.height(), 255);
        for y in 0..rgb.height() {
            for x in 0..rgb.width() {
                let [r, g, b] = rgb.get(x, y);
                let luma =
                    ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b) + 128) >> 8) as u8;
                gray.set(x, y, luma);
            }
        }
        gray
    }

    fn draw_text_grid(rgb: &mut RgbImage, left: usize, top: usize, rows: usize, cols: usize) {
        for row in 0..rows {
            for col in 0..cols {
                let gx = left + col * 24;
                let gy = top + row * 36;
                for y in gy..(gy + 14).min(rgb.height()) {
                    for x in gx..(gx + 12).min(rgb.width()) {
                        if x < gx + 2 || x >= gx + 10 || y < gy + 2 || y >= gy + 12 {
                            rgb.set(x, y, [32, 30, 28]);
                        }
                    }
                }
            }
        }
    }

    fn fill_rect(
        rgb: &mut RgbImage,
        xs: std::ops::Range<usize>,
        ys: std::ops::Range<usize>,
        color: [u8; 3],
    ) {
        for y in ys {
            for x in xs.clone() {
                rgb.set(x, y, color);
            }
        }
    }

    #[test]
    fn bright_pale_blue_and_pale_yellow_on_neutral_white_pass_chroma_and_mask() {
        for (label, color) in [
            ("pale-blue", [234, 245, 255]),
            ("pale-yellow", [255, 255, 234]),
        ] {
            let mut rgb = RgbImage::new(400, 300, [255, 255, 255]);
            fill_rect(&mut rgb, 150..220, 120..160, color);
            let gray = rgb_to_gray(&rgb);
            assert!(
                gray.get(185, 140) >= MIN_NEUTRAL_HIGHLIGHT_LUMA,
                "{label} is bright (>= 235) and must not be suppressed by the neutral guard"
            );

            let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 0);
            assert!(
                has_significant_chroma(chroma),
                "{label} must pass chroma detection on neutral white: {chroma:?}"
            );
            let mask = mask.expect("chroma mask present");
            assert!(
                mask.get(185, 140),
                "{label} interior pixel must appear in chroma_picture_mask"
            );
            let fallback_mask = independent_chroma_mask(&gray, Some(&rgb), 0)
                .expect("Mixed fallback chroma mask must be non-empty");
            assert_eq!(
                mask.count_black(),
                fallback_mask.count_black(),
                "{label}: Auto and Mixed fallback chroma masks must match"
            );
            assert!(
                !is_blank_scan_candidate(&gray, Some(&rgb)),
                "{label} must veto blank-page classification"
            );

            let (rec, _) = recommend_output_mode(PreparedModeEvidence {
                analysis: &gray,
                flattened: &gray,
                analysis_rgb: Some(&rgb),
                picture_mask: &BinaryImage::new(gray.width(), gray.height()),
                picture_tone_evidence: false,
                text_line_count: 0,
                source_effectively_blank: false,
            });
            assert_eq!(rec.mode, OutputMode::Color, "{label}: {rec:?}");
            assert!(rec.diagnostics.significant_color, "{label}: {rec:?}");
        }
    }

    #[test]
    fn neutral_pixel_guard_exact_spread_and_luma_boundaries_on_warm_paper() {
        // Warm yellow paper where white-balancing amplifies neutral pixels
        // past the 18-level chroma floor if unguarded.
        let make_warm_page_with_patch = |patch: [u8; 3]| {
            let mut rgb = RgbImage::new(300, 300, [255, 255, 200]);
            fill_rect(&mut rgb, 120..170, 120..170, patch);
            let gray = rgb_to_gray(&rgb);
            (gray, rgb)
        };

        // Spread boundary: 6 (suppressed) vs 7 (passes), both at luma >= 235.
        let (gray_s6, rgb_s6) = make_warm_page_with_patch([242, 240, 236]); // spread=6, luma=240
        assert_eq!(raw_channel_spread([242, 240, 236]), 6);
        assert!(gray_s6.get(140, 140) >= MIN_NEUTRAL_HIGHLIGHT_LUMA);
        let (chroma_s6, mask_s6) = chroma_evidence_and_mask(&gray_s6, Some(&rgb_s6), 0);
        assert!(
            !has_significant_chroma(chroma_s6),
            "spread=6 neutral highlight on warm paper must be suppressed: {chroma_s6:?}"
        );
        assert!(
            !mask_s6.expect("mask").get(140, 140),
            "spread=6 highlight must not enter chroma_picture_mask"
        );

        let (gray_s7, rgb_s7) = make_warm_page_with_patch([242, 240, 235]); // spread=7, luma=240
        assert_eq!(raw_channel_spread([242, 240, 235]), 7);
        assert!(gray_s7.get(140, 140) >= MIN_NEUTRAL_HIGHLIGHT_LUMA);
        let (chroma_s7, mask_s7) = chroma_evidence_and_mask(&gray_s7, Some(&rgb_s7), 0);
        assert!(
            has_significant_chroma(chroma_s7),
            "spread=7 must cross the neutral guard boundary: {chroma_s7:?}"
        );
        assert!(
            mask_s7.expect("mask").get(140, 140),
            "spread=7 must appear in chroma_picture_mask"
        );

        // Luminance boundary: 235 (suppressed) vs 234 (passes), both at spread=0.
        let (gray_l235, rgb_l235) = make_warm_page_with_patch([235, 235, 235]);
        assert_eq!(gray_l235.get(140, 140), 235);
        let (chroma_l235, mask_l235) = chroma_evidence_and_mask(&gray_l235, Some(&rgb_l235), 0);
        assert!(
            !has_significant_chroma(chroma_l235),
            "luma=235 neutral highlight on warm paper must be suppressed: {chroma_l235:?}"
        );
        assert!(
            !mask_l235.expect("mask").get(140, 140),
            "luma=235 highlight must not enter chroma_picture_mask"
        );

        let (gray_l234, rgb_l234) = make_warm_page_with_patch([234, 234, 234]);
        assert_eq!(gray_l234.get(140, 140), 234);
        let (chroma_l234, mask_l234) = chroma_evidence_and_mask(&gray_l234, Some(&rgb_l234), 0);
        assert!(
            has_significant_chroma(chroma_l234),
            "luma=234 must cross the neutral luminance boundary: {chroma_l234:?}"
        );
        assert!(
            mask_l234.expect("mask").get(140, 140),
            "luma=234 must appear in chroma_picture_mask"
        );

        // Near-neutral warm-paper highlight (spread=4, luma=251) is suppressed.
        let (gray_hl, rgb_hl) = make_warm_page_with_patch([252, 251, 248]);
        assert!(!has_significant_chroma(chroma_evidence(
            &gray_hl,
            Some(&rgb_hl),
            0
        )));
    }

    #[test]
    fn verified_white_outside_sheet_surround_excluded_from_warm_flyleaf_and_blank_veto() {
        // Warm yellow flyleaf framed by a verified flat white outside-sheet
        // surround on L/T/B plus a 1px anti-aliased boundary blend pixel.
        let (w, h) = (400, 600);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 14..w, 14..(h - 14), [255, 255, 200]);
        // 1px anti-aliased blending transition along the verified sheet edge.
        for y in 14..(h - 14) {
            rgb.set(14, y, [255, 255, 248]);
        }
        for x in 14..w {
            rgb.set(x, 14, [255, 255, 248]);
            rgb.set(x, h - 15, [255, 255, 248]);
        }
        let gray = rgb_to_gray(&rgb);

        let sheet = SheetBounds::detect(&gray, &rgb);
        assert!(sheet.sides[0].is_some(), "left surround verified");
        assert!(sheet.sides[1].is_some(), "top surround verified");
        assert!(sheet.sides[2].is_none(), "right fold side has no surround");
        assert!(sheet.sides[3].is_some(), "bottom surround verified");

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 0);
        assert!(
            !has_significant_chroma(chroma),
            "neutral outside-sheet surround must not trigger Color on warm flyleaf: {chroma:?}"
        );
        assert_eq!(
            mask.expect("mask").count_black(),
            0,
            "chroma_picture_mask must not mark outside-sheet surround pixels"
        );
        assert!(
            is_blank_scan_candidate(&gray, Some(&rgb)),
            "unmarked warm flyleaf with white outside-sheet surround remains a blank candidate"
        );

        // Adding a faint marginal pastel mark as the sole content on the page
        // must veto blank classification and enter chroma_picture_mask.
        let mut with_mark = rgb.clone();
        fill_rect(&mut with_mark, 26..50, 260..292, [234, 245, 255]);
        let mark_gray = rgb_to_gray(&with_mark);
        assert!(
            !is_blank_scan_candidate(&mark_gray, Some(&with_mark)),
            "faint marginal mark as sole content must veto blank-page classification"
        );
        let mark_mask = independent_chroma_mask(&mark_gray, Some(&with_mark), 0)
            .expect("marginal mark must appear in chroma_picture_mask");
        assert!(mark_mask.get(38, 276));
        assert!(
            !mark_mask.get(5, 276),
            "outside-sheet surround stays excluded"
        );

        // Same faint marginal pastel mark as sole content on neutral white paper.
        let mut white_blank = RgbImage::new(600, 800, [255, 255, 255]);
        fill_rect(&mut white_blank, 16..42, 340..372, [234, 245, 255]);
        let white_blank_gray = rgb_to_gray(&white_blank);
        assert!(
            !is_blank_scan_candidate(&white_blank_gray, Some(&white_blank)),
            "faint pale-blue marginal mark as sole content on white paper must veto blank"
        );
        let (rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &white_blank_gray,
            flattened: &white_blank_gray,
            analysis_rgb: Some(&white_blank),
            picture_mask: &BinaryImage::new(600, 800),
            picture_tone_evidence: false,
            text_line_count: 0,
            source_effectively_blank: is_blank_scan_candidate(
                &white_blank_gray,
                Some(&white_blank),
            ),
        });
        assert_ne!(rec.reason, OutputModeRecommendationReason::Blank);
        assert_eq!(rec.mode, OutputMode::Color);
    }

    #[test]
    fn smooth_warm_paper_margin_and_fold_drift_rejected_while_abrupt_marginal_marks_and_sticker_survive(
    ) {
        // Build an 860x1200 text leaf with a wide 30px verified flat white
        // surround on left + 12px on top (p06-left / p03-left L-shape pattern),
        // dark scan rim, and smooth luminance-correlated warm yellowing fading
        // over ~24px into white paper, PLUS a smooth warm fold gradient on
        // the right fold edge.
        let (w, h) = (860, 1200);
        let mut base = RgbImage::new(w, h, [255, 255, 255]);
        draw_text_grid(&mut base, 120, 100, 28, 28);
        // Verified sheet boundary: left surround x=0..30, top surround y=0..12.
        for y in 12..h {
            base.set(30, y, [30, 32, 30]);
            base.set(31, y, [80, 78, 65]);
            for d in 0..24usize {
                let x = 32 + d;
                // Smooth warm paper decay: chroma 66 -> 10, luma 232 -> 252.
                let t = d as f64 / 23.0;
                let r = (251.0 + 4.0 * t).round() as u8;
                let g = (233.0 + 20.0 * t).round() as u8;
                let b = (185.0 + 60.0 * t).round() as u8;
                base.set(x, y, [r, g, b]);
            }
            // Right fold edge smooth warm gradient (18px wide).
            for d in 0..18usize {
                let x = w - 1 - d;
                let t = d as f64 / 17.0;
                let r = (240.0 + 14.0 * t).round() as u8;
                let g = (224.0 + 28.0 * t).round() as u8;
                let b = (192.0 + 54.0 * t).round() as u8;
                base.set(x, y, [r, g, b]);
            }
        }
        // Connected top head-edge smooth warm decay forming an L-shape with left.
        for x in 32..460 {
            base.set(x, 12, [30, 32, 30]);
            for d in 0..20usize {
                let y = 13 + d;
                let t = d as f64 / 19.0;
                let r = (250.0 + 5.0 * t).round() as u8;
                let g = (232.0 + 20.0 * t).round() as u8;
                let b = (188.0 + 56.0 * t).round() as u8;
                let cur = base.get(x, y);
                // Keep the warmer/darker of left and top gradients at the corner.
                base.set(x, y, [cur[0].min(r), cur[1].min(g), cur[2].min(b)]);
            }
        }
        let gray = rgb_to_gray(&base);
        let (rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&base),
            picture_mask: &BinaryImage::new(w, h),
            picture_tone_evidence: false,
            text_line_count: 28,
            source_effectively_blank: false,
        });
        assert!(
            !rec.diagnostics.significant_color,
            "smooth warm-paper L-margin + fold drift must not vote Color: {rec:?}"
        );
        assert_eq!(rec.mode, OutputMode::Bw, "{rec:?}");
        assert!(
            independent_chroma_mask(&gray, Some(&base), 28).is_none(),
            "Mixed fallback must also exclude smooth warm-paper margin/fold drift"
        );

        // Adversarial control 1: abrupt faded warm marginal annotation (sat ~0.22,
        // below a naive 0.24 cutoff!) elongated along the left margin MUST survive.
        let mut with_faded_note = base.clone();
        fill_rect(&mut with_faded_note, 62..76, 420..570, [250, 230, 195]);
        let note_gray = rgb_to_gray(&with_faded_note);
        let (note_rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &note_gray,
            flattened: &note_gray,
            analysis_rgb: Some(&with_faded_note),
            picture_mask: &BinaryImage::new(w, h),
            picture_tone_evidence: false,
            text_line_count: 28,
            source_effectively_blank: false,
        });
        assert!(
            note_rec.diagnostics.significant_color,
            "abrupt faded warm marginal annotation (sat ~0.22) must be preserved: {note_rec:?}"
        );
        assert_eq!(note_rec.mode, OutputMode::Color, "{note_rec:?}");
        let note_mask = independent_chroma_mask(&note_gray, Some(&with_faded_note), 28)
            .expect("faded marginal annotation must survive in Mixed fallback mask");
        assert!(note_mask.get(68, 495));

        // Adversarial control 2: abrupt 1px-antialiased faded warm marginal mark
        // (20x56 = 2.8:1, sat ~0.216) right next to the sheet edge MUST survive
        // because it lacks a smooth multi-pixel paper chroma tail.
        let mut with_aa_note = RgbImage::new(w, h, [255, 255, 255]);
        draw_text_grid(&mut with_aa_note, 120, 100, 28, 28);
        fill_rect(&mut with_aa_note, 2..22, 520..576, [250, 232, 196]); // sat ~0.216
        for y in 520..576 {
            with_aa_note.set(22, y, [252, 243, 226]); // 1px AA fringe
        }
        let aa_gray = rgb_to_gray(&with_aa_note);
        let (aa_chroma, aa_mask) = chroma_evidence_and_mask(&aa_gray, Some(&with_aa_note), 28);
        assert!(
            has_significant_chroma(aa_chroma),
            "1px-antialiased faded warm marginal mark must survive: {aa_chroma:?}"
        );
        assert!(aa_mask.expect("mask").get(12, 548));

        // Adversarial control 3: interior salmon library sticker (p02 pattern,
        // sat ~0.17, touching the right fold edge) survives while the left
        // smooth fore-edge drift is removed from chroma_picture_mask.
        let mut with_sticker = base.clone();
        fill_rect(&mut with_sticker, 320..w, 760..1080, [253, 232, 210]);
        let sticker_gray = rgb_to_gray(&with_sticker);
        let (sticker_rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &sticker_gray,
            flattened: &sticker_gray,
            analysis_rgb: Some(&with_sticker),
            picture_mask: &BinaryImage::new(w, h),
            picture_tone_evidence: false,
            text_line_count: 28,
            source_effectively_blank: false,
        });
        assert!(
            sticker_rec.diagnostics.significant_color,
            "salmon library sticker must stay Color: {sticker_rec:?}"
        );
        assert_eq!(sticker_rec.mode, OutputMode::Color, "{sticker_rec:?}");
        let sticker_mask = independent_chroma_mask(&sticker_gray, Some(&with_sticker), 28)
            .expect("salmon sticker must survive in chroma_picture_mask");
        assert!(
            sticker_mask.get(550, 900),
            "salmon sticker interior must stay owned"
        );
        assert!(
            !sticker_mask.get(35, 300),
            "smooth warm fore-edge drift must stay excluded from chroma_picture_mask"
        );
    }

    #[test]
    fn sole_pale_yellow_mark_inside_verified_sheet_survives_blank_veto_and_mixed_mask() {
        // 800 px leaf with a verified sheet edge at x=24 (24 px flat white
        // surround onto warm cream paper) and a sole 7x100 pale-yellow mark at
        // x=25..31 (700 px) sitting inside the 4% raster band (0..31).
        let (w, h) = (800, 1100);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 24..w, 0..h, [244, 242, 236]);
        fill_rect(&mut rgb, 25..32, 420..520, [255, 255, 224]);
        let gray = rgb_to_gray(&rgb);

        let sheet = SheetBounds::detect(&gray, &rgb);
        assert!(
            sheet.sides[0].is_some(),
            "left physical sheet edge at x=24 must be verified: {sheet:?}"
        );
        assert!(
            !is_blank_scan_candidate(&gray, Some(&rgb)),
            "sole pale-yellow on-sheet mark at x=25..31 must veto blank-page classification"
        );
        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 0);
        assert_eq!(
            chroma.largest_component_pixels, 700,
            "all 700 pixels of the sole on-sheet pale-yellow mark must survive: {chroma:?}"
        );
        let mask = mask.expect("chroma_picture_mask must be present");
        assert!(mask.get(28, 470));
        let mixed_mask = independent_chroma_mask(&gray, Some(&rgb), 0)
            .expect("Mixed fallback must preserve the sole on-sheet mark");
        assert!(mixed_mask.get(28, 470));
    }

    #[test]
    fn stamp_directly_touching_smooth_warm_margin_drift_is_preserved() {
        let (w, h) = (860, 1240);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 28..w, 20..h - 20, [247, 244, 236]);
        draw_text_grid(&mut rgb, 120, 110, 28, 28);
        // Smooth warm fore-edge drift along x=28..76 (sat ~0.22 at edge).
        for y in 20..h - 20 {
            for dx in 0..48 {
                let t = 1.0 - (dx as f64 / 48.0);
                let r = (247.0 - 25.0 * t).round() as u8;
                let g = (244.0 - 44.0 * t).round() as u8;
                let b = (236.0 - 70.0 * t).round() as u8;
                rgb.set(28 + dx, y, [r, g, b]);
            }
        }
        // 27x50 red stamp directly touching the warm margin drift at x=40..67.
        fill_rect(&mut rgb, 40..67, 500..550, [226, 130, 126]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        let mask = mask.expect("red stamp touching warm drift must emit chroma_picture_mask");
        let mut stamp_surviving = 0usize;
        for y in 500..550 {
            for x in 40..67 {
                if mask.get(x, y) {
                    stamp_surviving += 1;
                }
            }
        }
        assert_eq!(
            stamp_surviving, 1350,
            "all 1,350 pixels of the red stamp directly touching drift must survive"
        );
        assert!(
            has_significant_chroma(chroma),
            "stamp touching warm drift must keep significant_color: {chroma:?}"
        );
        assert!(
            !mask.get(34, 250),
            "smooth warm margin drift away from the stamp must still be cleared"
        );
    }

    #[test]
    fn flat_faded_on_sheet_stamp_is_not_removed_by_saturation_shortcut() {
        // Flat 20x45 faded stamp RGB (250, 228, 208) (sat 0.168, elongation 2.25)
        // at x=42..61 on an 860 px leaf with a verified sheet edge at x=30.
        let (w, h) = (860, 1240);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 30..w, 0..h, [245, 244, 240]);
        draw_text_grid(&mut rgb, 130, 100, 28, 28);
        fill_rect(&mut rgb, 42..62, 460..505, [250, 228, 208]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert!(
            has_significant_chroma(chroma),
            "flat faded on-sheet stamp (sat 0.168) must not be cleared by saturation shortcut: {chroma:?}"
        );
        let mask = mask.expect("faded on-sheet stamp must survive in chroma_picture_mask");
        assert!(mask.get(52, 480));
    }

    #[test]
    fn tinted_scanner_bed_patch_outside_verified_boundary_never_votes() {
        // 860x1200 cream-paper leaf with a verified 40 px white surround on the
        // left and a 35x100 slightly tinted scanner-bed patch at RGB (243, 239, 250)
        // strictly outside the fitted sheet edge (x=2..37, y=400..500).
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 40..w, 0..h, [246, 241, 228]);
        draw_text_grid(&mut rgb, 130, 100, 28, 28);
        fill_rect(&mut rgb, 2..37, 400..500, [243, 239, 250]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert!(
            !has_significant_chroma(chroma),
            "scanner-bed patch outside verified sheet boundary must not vote: {chroma:?}"
        );
        assert_eq!(chroma.largest_component_pixels, 0);
        if let Some(mask) = mask {
            assert!(!mask.get(20, 450));
        }
    }

    #[test]
    fn warm_ochre_stamp_embedded_inside_smooth_warm_margin_drift_is_preserved() {
        let (w, h) = (860, 1240);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 28..w, 20..h - 20, [247, 244, 236]);
        draw_text_grid(&mut rgb, 120, 110, 28, 28);
        // Smooth warm fore-edge drift along x=28..76.
        for y in 20..h - 20 {
            for dx in 0..48 {
                let t = 1.0 - (dx as f64 / 48.0);
                let r = (247.0 - 25.0 * t).round() as u8;
                let g = (244.0 - 44.0 * t).round() as u8;
                let b = (236.0 - 70.0 * t).round() as u8;
                rgb.set(28 + dx, y, [r, g, b]);
            }
        }
        // Abrupt ochre stamp RGB(225, 192, 156) completely embedded inside the
        // connected warm drift at x=30..42 (13 px), y=500..604 (105 px) = 1,365 px.
        fill_rect(&mut rgb, 30..43, 500..605, [225, 192, 156]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        let mask = mask.expect("ochre stamp embedded in warm drift must emit chroma_picture_mask");
        let mixed_mask = independent_chroma_mask(&gray, Some(&rgb), 28)
            .expect("Mixed fallback must preserve ochre stamp embedded in warm drift");
        let mut auto_surviving = 0usize;
        let mut mixed_surviving = 0usize;
        for y in 500..605 {
            for x in 30..43 {
                if mask.get(x, y) {
                    auto_surviving += 1;
                }
                if mixed_mask.get(x, y) {
                    mixed_surviving += 1;
                }
            }
        }
        assert_eq!(
            auto_surviving, 1365,
            "all 1,365 pixels of the embedded ochre stamp must survive in Auto"
        );
        assert_eq!(
            mixed_surviving, 1365,
            "all 1,365 pixels of the embedded ochre stamp must survive in Mixed"
        );
        assert!(
            has_significant_chroma(chroma),
            "embedded ochre stamp must keep significant_color: {chroma:?}"
        );
        assert!(
            !mask.get(34, 250),
            "smooth warm margin drift away from the stamp must still be cleared"
        );
    }

    #[test]
    fn printed_vertical_rule_on_white_sheet_does_not_exclude_margin_stamp() {
        // White paper sheet with a 1 px neutral vertical printed rule at x=56
        // and an 825-pixel (25x33) red stamp in the left margin at x=16..41
        // (strictly left of the x=56 rule, surviving on base).
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        draw_text_grid(&mut rgb, 110, 100, 28, 28);
        fill_rect(&mut rgb, 56..57, 40..h - 40, [40, 40, 40]);
        fill_rect(&mut rgb, 16..41, 450..483, [215, 70, 70]);
        let gray = rgb_to_gray(&rgb);

        let sheet = SheetBounds::detect(&gray, &rgb);
        assert!(
            sheet.sides[0].is_none(),
            "1 px printed rule on white paper must not be classified as a physical sheet edge: {sheet:?}"
        );
        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert_eq!(
            chroma.largest_component_pixels, 825,
            "all 825 pixels of the red margin stamp must survive: {chroma:?}"
        );
        assert!(has_significant_chroma(chroma));
        let mask = mask.expect("red margin stamp must remain in chroma_picture_mask");
        assert!(mask.get(28, 466));
        let (rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&rgb),
            picture_mask: &BinaryImage::new(w, h),
            picture_tone_evidence: false,
            text_line_count: 28,
            source_effectively_blank: false,
        });
        assert_eq!(rec.mode, OutputMode::Color, "{rec:?}");
    }

    #[test]
    fn verified_dark_cut_rail_never_erases_separate_red_margin_mark() {
        // 860x1200 warm-paper leaf with a verified 24 px white surround, a dark
        // scanner cut rail at x=24..26, and a separate 11x120 red margin mark
        // starting 8 px inside the verified sheet edge (x=32..43, y=420..540).
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 24..w, 0..h, [246, 241, 228]);
        fill_rect(&mut rgb, 24..27, 0..h, [80, 82, 84]);
        draw_text_grid(&mut rgb, 120, 100, 28, 28);
        fill_rect(&mut rgb, 32..43, 420..540, [218, 68, 68]);
        let gray = rgb_to_gray(&rgb);

        let sheet = SheetBounds::detect(&gray, &rgb);
        assert!(
            sheet.sides[0].is_some(),
            "left sheet edge with dark cut rail must be verified: {sheet:?}"
        );
        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert_eq!(
            chroma.largest_component_pixels, 1320,
            "all 1,320 red pixels must survive in Auto: {chroma:?}"
        );
        assert!(has_significant_chroma(chroma));
        let mask = mask.expect("red margin mark must emit chroma_picture_mask");
        let mixed_mask = independent_chroma_mask(&gray, Some(&rgb), 28)
            .expect("Mixed fallback must preserve the red margin mark");
        let mut auto_px = 0usize;
        let mut mixed_px = 0usize;
        for y in 420..540 {
            for x in 32..43 {
                auto_px += usize::from(mask.get(x, y));
                mixed_px += usize::from(mixed_mask.get(x, y));
            }
        }
        assert_eq!(auto_px, 1320);
        assert_eq!(mixed_px, 1320);
        let (rec, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&rgb),
            picture_mask: &BinaryImage::new(w, h),
            picture_tone_evidence: false,
            text_line_count: 28,
            source_effectively_blank: false,
        });
        assert_eq!(rec.mode, OutputMode::Color, "{rec:?}");
    }

    #[test]
    fn local_sheet_protrusion_outside_global_fit_retains_on_sheet_red_mark() {
        // Global linear fit lands at x=40, while on 120 of 1,080 rows the sheet
        // extends locally to x=36 carrying a 4x120 red mark (480 px).
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 40..w, 0..h, [246, 241, 228]);
        draw_text_grid(&mut rgb, 130, 100, 28, 28);
        fill_rect(&mut rgb, 36..40, 420..540, [218, 68, 68]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert_eq!(
            chroma.largest_component_pixels, 480,
            "all 480 red pixels on locally protruding rows must survive: {chroma:?}"
        );
        let mask = mask.expect("protruding on-sheet red mark must remain in chroma_picture_mask");
        assert!(mask.get(37, 480));
    }

    #[test]
    fn printed_rule_with_gray_panel_beyond_white_gap_does_not_verify_sheet_edge() {
        // 1 px printed rule at x=56, return to flat white at x=57..63, gray
        // printed panel at x=64..82, and 825-pixel red stamp at x=16..41.
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        draw_text_grid(&mut rgb, 120, 100, 28, 28);
        fill_rect(&mut rgb, 56..57, 40..h - 40, [40, 40, 40]);
        fill_rect(&mut rgb, 64..82, 40..h - 40, [210, 210, 210]);
        fill_rect(&mut rgb, 16..41, 450..483, [215, 70, 70]);
        let gray = rgb_to_gray(&rgb);

        let sheet = SheetBounds::detect(&gray, &rgb);
        assert!(
            sheet.sides[0].is_none(),
            "printed rule followed by white gap and gray panel must not verify as sheet edge: {sheet:?}"
        );
        let (chroma, _) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        assert_eq!(chroma.largest_component_pixels, 825);
        assert!(has_significant_chroma(chroma));
    }

    #[test]
    fn dark_cut_shadow_touching_red_stamp_clears_shadow_and_preserves_stamp() {
        // Verified edge at x=24 with a 6 px dark warm cut shadow (x=24..30)
        // directly touching a 14x50 red stamp (x=30..44, y=450..500 = 700 px).
        let (w, h) = (860, 1200);
        let mut rgb = RgbImage::new(w, h, [255, 255, 255]);
        fill_rect(&mut rgb, 24..w, 0..h, [246, 244, 238]);
        draw_text_grid(&mut rgb, 130, 100, 28, 28);
        // Tall dark-warm cut shadow along x=24..30 (mean sat ~0.18).
        fill_rect(&mut rgb, 24..27, 40..h - 40, [136, 132, 112]);
        fill_rect(&mut rgb, 27..30, 40..h - 40, [220, 212, 182]);
        // Connected vivid red stamp at x=30..44, y=450..500.
        fill_rect(&mut rgb, 30..44, 450..500, [220, 68, 68]);
        let gray = rgb_to_gray(&rgb);

        let (chroma, mask) = chroma_evidence_and_mask(&gray, Some(&rgb), 28);
        let mask = mask.expect("connected red stamp must emit chroma_picture_mask");
        let mut red_surviving = 0usize;
        for y in 450..500 {
            for x in 30..44 {
                red_surviving += usize::from(mask.get(x, y));
            }
        }
        assert_eq!(
            red_surviving, 700,
            "all 700 pixels of the connected red stamp must survive: {chroma:?}"
        );
        assert!(has_significant_chroma(chroma));
        assert!(
            !mask.get(26, 200),
            "dark cut shadow away from the stamp must still be cleared"
        );
    }

    #[test]
    fn smooth_warm_margin_drift_on_textless_page_does_not_veto_blank_or_vote_color() {
        // Textless 860x1240 neutral leaf with a 45 px smooth warm gradient
        // (wider than the 4% = 35 px raster band, luma >= 230).
        let (w, h) = (860, 1240);
        let mut rgb = RgbImage::new(w, h, [248, 248, 248]);
        for y in 0..h {
            for dx in 0..45 {
                let t = 1.0 - (dx as f64 / 45.0);
                let r = (248.0 - 4.0 * t).round() as u8;
                let g = (248.0 - 16.0 * t).round() as u8;
                let b = (248.0 - 46.0 * t).round() as u8;
                rgb.set(dx, y, [r, g, b]);
            }
        }
        let gray = rgb_to_gray(&rgb);

        let (chroma, _) = chroma_evidence_and_mask(&gray, Some(&rgb), 0);
        assert!(
            !has_significant_chroma(chroma),
            "smooth warm margin drift on a textless leaf must not vote Color: {chroma:?}"
        );
        assert!(
            is_blank_scan_candidate(&gray, Some(&rgb)),
            "smooth warm margin drift on a textless leaf must not veto blank detection"
        );
    }
}
