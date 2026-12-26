//! Whole-document resolution judgement for scans placed at one pixel per PDF
//! point (72 DPI).
//!
//! A PDF that places raw raster pixels at 72 DPI does not state the physical
//! resolution of the original sheet. Judging that resolution from fixed paper
//! size limits (such as 500 mm or 5905 px) misclassifies genuine large 72 DPI
//! posters as 300 DPI scans, misclassifies compact 600 DPI book scans as
//! 300 DPI, and splits books whose pages straddle a pixel cutoff.
//!
//! This module owns the resolution decision for both single-page callers and
//! whole-document jobs:
//! 1. Only pages placed near 72 DPI are candidates; explicit resolutions keep
//!    their declared DPI untouched.
//! 2. Candidate pages are measured on a DPI-independent analysis plane for
//!    aligned text-line typography (glyph height, inter-line pitch, stroke
//!    width) and single-leaf pixel dimensions.
//! 3. Evidence is pooled across pages in the same leaf-size cohort so blank
//!    pages, covers, plates, spreads, and pages of slightly varying size
//!    inherit one consistent resolution, while genuinely different cohorts or
//!    pages with strong contradicting typography keep their own resolution.
//! 4. Declared 72 DPI is the null hypothesis: it is overridden only when
//!    multi-line text evidence fits 300 or 600 DPI substantially better than
//!    72 DPI and remains physically plausible for a printed page.

use crate::background::normalize_illumination_for_layout;
use crate::engine::prepare::build_analysis_level;
use scan_primitives::components::ComponentMap;
use scan_primitives::threshold::{otsu_threshold, threshold_global};
use scan_primitives::GrayImage;

/// Nominal placement resolution used by PDFs that place one pixel per point.
pub const PLACEHOLDER_DPI: f64 = 72.0;

/// Supported inferred scan resolutions for placeholder-placed pages.
const CANDIDATE_SCAN_DPIS: [f64; 2] = [300.0, 600.0];

/// Minimum contrast (p98 - p02) required before attempting text segmentation.
const MIN_CONTRAST: u8 = 24;

/// Foreground ink fraction bounds for a text-bearing analysis plane.
const MIN_INK_FRACTION: f64 = 0.00015;
const MAX_INK_FRACTION: f64 = 0.45;

/// Minimum multi-line text evidence required to override declared 72 DPI.
const MIN_TEXT_LINES: usize = 2;
const MIN_LINED_GLYPHS: usize = 6;
const MAX_HEIGHT_IQR_RATIO: f64 = 2.4;

/// Strong local evidence thresholds allowing a single page to override its
/// document cohort (e.g. a genuine 72 DPI map/appendix inside a 300 DPI book).
const STRONG_LOCAL_LINES: usize = 3;
const STRONG_LOCAL_GLYPHS: usize = 24;
const STRONG_LOCAL_MAX_IQR: f64 = 2.2;
const STRONG_LOCAL_OVERRIDE_MARGIN: f64 = 3.5;

/// Physical typography and book-leaf priors (smooth log-normal costs; no hard
/// 500 mm or 5905 px steps).
const BODY_GLYPH_HEIGHT_MM: f64 = 1.75;
const BODY_GLYPH_HEIGHT_LOG_SIGMA: f64 = 0.34;
const BODY_LINE_PITCH_MM: f64 = 4.35;
const BODY_LINE_PITCH_LOG_SIGMA: f64 = 0.34;
const BODY_STROKE_WIDTH_MM: f64 = 0.28;
const BODY_STROKE_WIDTH_LOG_SIGMA: f64 = 0.45;
const BOOK_LEAF_LONG_MM: f64 = 235.0;
const BOOK_LEAF_LONG_LOG_SIGMA: f64 = 0.28;

const WEIGHT_GLYPH_HEIGHT: f64 = 1.0;
const WEIGHT_LINE_PITCH: f64 = 0.8;
const WEIGHT_STROKE_WIDTH: f64 = 0.4;
const WEIGHT_LEAF_SIZE: f64 = 1.1;

/// Minimum native glyph height (in 1 px = 1 pt units) to consider overriding
/// 72 DPI. Keeps normal 72 DPI body and label text (~5-10 px, <= 18 pt) at 72.
const MIN_SCAN_GLYPH_HEIGHT_PX: f64 = 10.0;

/// Minimum physical leaf long side (mm) for an inferred 300/600 DPI book page
/// (prevents a 72 DPI Letter/A4 slide with giant display text from jumping to
/// 300 DPI as a 67 mm stamp).
const MIN_INFERRED_LEAF_LONG_MM: f64 = 100.0;

/// Minimum physical leaf long side (mm) for an unsampled/blank page to inherit
/// a cohort's inferred resolution.
const MIN_INHERIT_LEAF_LONG_MM: f64 = 90.0;

/// Required cost advantage over declared 72 DPI before overriding it.
const PRIOR_MARGIN_OVER_DECLARED: f64 = 2.5;

/// Maximum plausible combined cost for an inferred 300/600 DPI scan. Rejects
/// extreme billboard-scale display text on a genuine 72 DPI poster.
const MAX_PLAUSIBLE_SCAN_COST: f64 = 7.5;

/// Maximum single-leaf long-side ratio for two pages to belong to the same
/// resolution cohort (covers normal trim variation and spread/single pairing,
/// while separating e.g. Letter appendices from large scans).
const COHORT_LEAF_RATIO_MAX: f64 = 1.38;

/// Aspect ratio threshold above which a landscape page is treated as a
/// two-page spread when computing single-leaf dimensions.
const SPREAD_ASPECT_THRESHOLD: f64 = 1.15;

/// Returns whether a declared page resolution is near the 72 DPI placeholder
/// value (one pixel per PDF point).
pub fn is_placeholder_candidate(source_dpi: f64) -> bool {
    source_dpi.is_finite() && (source_dpi - PLACEHOLDER_DPI).abs() <= 0.5
}

/// Computes single-leaf `(long_px, short_px)` dimensions in native pixels.
/// Landscape sheets wide enough to be a spread are halved along width so
/// single pages and facing spreads of the same book share one leaf scale.
pub fn single_leaf_dimensions(width_px: f64, height_px: f64) -> (f64, f64) {
    let w = width_px.max(1.0);
    let h = height_px.max(1.0);
    if w > h * SPREAD_ASPECT_THRESHOLD {
        let half_w = w * 0.5;
        (half_w.max(h), half_w.min(h))
    } else {
        (w.max(h), w.min(h))
    }
}

/// Returns whether a sheet's point dimensions are large enough that a ~72 DPI
/// placeholder placement could plausibly represent a >= 300 DPI scan leaf.
/// Used by lazy preview callers to skip rasterizing ordinary Letter/A4 sheets.
pub fn may_infer_placeholder_scan(width_pt: f64, height_pt: f64) -> bool {
    let (leaf_long_pt, _) = single_leaf_dimensions(width_pt, height_pt);
    let max_leaf_px = leaf_long_pt * ((PLACEHOLDER_DPI + 0.5) / PLACEHOLDER_DPI);
    max_leaf_px * 25.4 / CANDIDATE_SCAN_DPIS[0] >= MIN_INFERRED_LEAF_LONG_MM
}

/// Typographic evidence extracted from aligned text lines on one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageTypographyEvidence {
    pub text_line_count: usize,
    pub lined_glyph_count: usize,
    /// Median glyph height in native source pixels (at `source_dpi`).
    pub glyph_height_px: f64,
    /// Interquartile ratio `p75 / p25` of body glyph heights.
    pub height_iqr_ratio: f64,
    /// Median inter-row line pitch in native source pixels, when >= 3 rows exist.
    pub line_pitch_px: Option<f64>,
    /// Median stroke width in native source pixels, when stroke exceeds the
    /// 1-pixel binary quantization floor on the analysis grid.
    pub stroke_width_px: Option<f64>,
}

impl PageTypographyEvidence {
    fn is_usable(&self) -> bool {
        self.text_line_count >= MIN_TEXT_LINES
            && self.lined_glyph_count >= MIN_LINED_GLYPHS
            && self.glyph_height_px.is_finite()
            && self.glyph_height_px > 0.0
            && self.height_iqr_ratio.is_finite()
            && self.height_iqr_ratio <= MAX_HEIGHT_IQR_RATIO
    }

    fn is_strong_local(&self) -> bool {
        self.is_usable()
            && self.text_line_count >= STRONG_LOCAL_LINES
            && self.lined_glyph_count >= STRONG_LOCAL_GLYPHS
            && self.height_iqr_ratio <= STRONG_LOCAL_MAX_IQR
    }

    fn weight(&self) -> f64 {
        (self.lined_glyph_count.min(120)) as f64
    }
}

/// Resolution-judgement measurements for one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageResolutionSample {
    pub native_width_px: f64,
    pub native_height_px: f64,
    pub leaf_long_px: f64,
    pub leaf_short_px: f64,
    pub typography: Option<PageTypographyEvidence>,
}

/// Document-level resolution input for one page.
///
/// Unsampled pages (non-72 DPI sheets, or pages skipped during representative
/// sampling of a long document) set `sample: None` and still participate via
/// their native dimensions and `source_dpi`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DocumentPageResolutionInput {
    pub source_dpi: f64,
    pub native_width_px: f64,
    pub native_height_px: f64,
    pub sample: Option<PageResolutionSample>,
}

#[derive(Clone, Copy, Debug)]
struct GlyphBox {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    cx: f64,
    cy: f64,
    width: f64,
    height: f64,
    stroke_px: f64,
    stroke_unquantized: bool,
}

fn percentile_sorted(sorted: &[f64], q: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

fn median_of(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    percentile_sorted(values, 0.5)
}

fn contrast_span(gray: &GrayImage) -> u8 {
    let data = gray.data();
    if data.is_empty() {
        return 0;
    }
    let mut hist = [0usize; 256];
    for &px in data {
        hist[usize::from(px)] += 1;
    }
    let total = data.len();
    let lo_target = total / 50;
    let hi_target = total.saturating_sub(total / 50).max(1);
    let mut acc = 0usize;
    let mut p02 = 0u8;
    let mut p98 = 255u8;
    for (v, &count) in hist.iter().enumerate() {
        acc += count;
        if acc >= lo_target {
            p02 = v as u8;
            break;
        }
    }
    acc = 0;
    for (v, &count) in hist.iter().enumerate() {
        acc += count;
        if acc >= hi_target {
            p98 = v as u8;
            break;
        }
    }
    p98.saturating_sub(p02)
}

struct LineCluster {
    mean_stack: f64,
    ref_size: f64,
    glyphs: Vec<GlyphBox>,
}

/// Groups glyphs into text lines along either horizontal (`vertical == false`)
/// or vertical (`vertical == true`) reading order, extracts body-size lines,
/// and computes typography metrics in analysis pixels.
fn extract_oriented_typography(
    glyphs: &[GlyphBox],
    vertical: bool,
    analysis_to_native: f64,
) -> Option<PageTypographyEvidence> {
    if glyphs.len() < MIN_LINED_GLYPHS {
        return None;
    }
    // Project into `(stack_coord, read_start, read_end, glyph_size)`:
    // - horizontal text: stack = cy, read = [left, right], size = height
    // - vertical / 90°-rotated text: stack = cx, read = [top, bottom], size = width
    let mut ordered: Vec<(f64, GlyphBox)> = glyphs
        .iter()
        .map(|&g| (if vertical { g.cx } else { g.cy }, g))
        .collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut clusters: Vec<LineCluster> = Vec::new();
    for (stack, g) in ordered {
        let size = if vertical { g.width } else { g.height };
        // Scan recent clusters backwards; stop once stack separation exceeds
        // any plausible line band.
        let mut best_idx: Option<(usize, f64)> = None;
        for idx in (0..clusters.len()).rev() {
            let c = &clusters[idx];
            let dy = (stack - c.mean_stack).abs();
            let max_s = size.max(c.ref_size);
            if dy > max_s * 1.5 && idx + 8 < clusters.len() {
                break;
            }
            if dy <= max_s * 0.65
                && size >= c.ref_size * 0.45
                && size <= c.ref_size * 2.2
                && best_idx.is_none_or(|(_, best_dy)| dy < best_dy)
            {
                best_idx = Some((idx, dy));
            }
        }
        if let Some((idx, _)) = best_idx {
            let c = &mut clusters[idx];
            let n = c.glyphs.len() as f64;
            c.mean_stack = (c.mean_stack * n + stack) / (n + 1.0);
            c.ref_size = (c.ref_size * n + size) / (n + 1.0);
            c.glyphs.push(g);
        } else {
            clusters.push(LineCluster {
                mean_stack: stack,
                ref_size: size,
                glyphs: vec![g],
            });
        }
    }

    // Keep clusters that look like coherent text lines rather than scattered marks.
    struct ValidLine {
        mean_stack: f64,
        median_size: f64,
        glyphs: Vec<GlyphBox>,
    }
    let mut valid_lines = Vec::new();
    for mut cluster in clusters {
        if cluster.glyphs.len() < 3 {
            continue;
        }
        cluster.glyphs.sort_by(|a, b| {
            let ka = if vertical { a.top } else { a.left };
            let kb = if vertical { b.top } else { b.left };
            ka.total_cmp(&kb)
        });
        let mut sizes: Vec<f64> = cluster
            .glyphs
            .iter()
            .map(|g| if vertical { g.width } else { g.height })
            .collect();
        let median_size = median_of(&mut sizes);
        let min_read = cluster
            .glyphs
            .iter()
            .map(|g| if vertical { g.top } else { g.left })
            .fold(f64::INFINITY, f64::min);
        let max_read = cluster
            .glyphs
            .iter()
            .map(|g| if vertical { g.bottom } else { g.right })
            .fold(f64::NEG_INFINITY, f64::max);
        if max_read - min_read < median_size * 2.2 {
            continue;
        }
        // Reject scattered specks accidentally sharing a horizontal/vertical row.
        let mut gaps: Vec<f64> = cluster
            .glyphs
            .windows(2)
            .map(|pair| {
                let prev_end = if vertical {
                    pair[0].bottom
                } else {
                    pair[0].right
                };
                let next_start = if vertical { pair[1].top } else { pair[1].left };
                (next_start - prev_end).max(0.0)
            })
            .collect();
        let median_gap = median_of(&mut gaps);
        if median_gap > median_size * 4.0 {
            continue;
        }
        valid_lines.push(ValidLine {
            mean_stack: cluster.mean_stack,
            median_size,
            glyphs: cluster.glyphs,
        });
    }

    if valid_lines.len() < MIN_TEXT_LINES {
        return None;
    }

    // Isolate the dominant body-text height cohort so an isolated display
    // title or footnote line does not distort body glyph metrics.
    let mut weighted_sizes: Vec<(f64, usize)> = valid_lines
        .iter()
        .map(|l| (l.median_size, l.glyphs.len()))
        .collect();
    weighted_sizes.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: usize = weighted_sizes.iter().map(|(_, w)| *w).sum();
    let half_w = total_w / 2;
    let mut acc = 0usize;
    let mut body_size = weighted_sizes[0].0;
    for (s, w) in weighted_sizes {
        acc += w;
        if acc >= half_w {
            body_size = s;
            break;
        }
    }

    let body_lines: Vec<&ValidLine> = valid_lines
        .iter()
        .filter(|l| l.median_size >= body_size * 0.55 && l.median_size <= body_size * 1.85)
        .collect();

    // Collapse multi-column / facing-spread lines sharing one row band before
    // counting distinct rows and measuring inter-row pitch.
    let mut row_positions: Vec<f64> = body_lines.iter().map(|l| l.mean_stack).collect();
    row_positions.sort_by(f64::total_cmp);
    let mut row_bands: Vec<f64> = Vec::new();
    let mut band_sum = 0.0;
    let mut band_count = 0usize;
    for pos in row_positions {
        if band_count == 0 {
            band_sum = pos;
            band_count = 1;
        } else if pos - (band_sum / band_count as f64) <= body_size * 0.8 {
            band_sum += pos;
            band_count += 1;
        } else {
            row_bands.push(band_sum / band_count as f64);
            band_sum = pos;
            band_count = 1;
        }
    }
    if band_count > 0 {
        row_bands.push(band_sum / band_count as f64);
    }

    let text_line_count = row_bands.len();
    if text_line_count < MIN_TEXT_LINES {
        return None;
    }

    let mut heights = Vec::new();
    let mut unquantized_strokes = Vec::new();
    for line in &body_lines {
        for g in &line.glyphs {
            heights.push(if vertical { g.width } else { g.height });
            if g.stroke_unquantized {
                unquantized_strokes.push(g.stroke_px);
            }
        }
    }
    let lined_glyph_count = heights.len();
    if lined_glyph_count < MIN_LINED_GLYPHS {
        return None;
    }

    heights.sort_by(f64::total_cmp);
    let p25 = percentile_sorted(&heights, 0.25);
    let p50 = percentile_sorted(&heights, 0.50);
    let p75 = percentile_sorted(&heights, 0.75);
    let height_iqr_ratio = p75 / p25.max(1.0);

    let mut pitches: Vec<f64> = row_bands
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&dy| dy >= p50 * 1.15 && dy <= p50 * 5.5)
        .collect();
    let line_pitch_px = (pitches.len() >= 2).then(|| median_of(&mut pitches) * analysis_to_native);

    let stroke_width_px = (unquantized_strokes.len() * 2 >= lined_glyph_count)
        .then(|| median_of(&mut unquantized_strokes) * analysis_to_native);

    Some(PageTypographyEvidence {
        text_line_count,
        lined_glyph_count,
        glyph_height_px: p50 * analysis_to_native,
        height_iqr_ratio,
        line_pitch_px,
        stroke_width_px,
    })
}

/// Measures a single page raster for placeholder-resolution judgement.
///
/// `render_dpi` is the DPI at which `gray` was rasterized; `source_dpi` is the
/// PDF's declared placement DPI (typically ~72.0). All returned pixel sizes are
/// normalized to native `source_dpi` pixels so previews rendered at lower DPI
/// (e.g. 36 DPI) or capped at 45 MP produce the same measurements as full-size
/// renders.
pub fn measure_page_resolution(
    gray: &GrayImage,
    render_dpi: f64,
    source_dpi: f64,
) -> PageResolutionSample {
    let to_native =
        if render_dpi.is_finite() && render_dpi > 0.0 && source_dpi.is_finite() && source_dpi > 0.0
        {
            source_dpi / render_dpi
        } else {
            1.0
        };
    let native_width_px = gray.width().max(1) as f64 * to_native;
    let native_height_px = gray.height().max(1) as f64 * to_native;
    let (leaf_long_px, leaf_short_px) = single_leaf_dimensions(native_width_px, native_height_px);

    let empty = PageResolutionSample {
        native_width_px,
        native_height_px,
        leaf_long_px,
        leaf_short_px,
        typography: None,
    };

    if gray.width() < 32 || gray.height() < 32 {
        return empty;
    }

    // Bound image dimensions without assuming a guessed scan DPI.
    let level = build_analysis_level(gray, 1.0, 1.0);
    if contrast_span(&level.image) < MIN_CONTRAST {
        return empty;
    }

    let normalized = normalize_illumination_for_layout(&level.image);
    if contrast_span(&normalized) < MIN_CONTRAST {
        return empty;
    }
    let threshold = otsu_threshold(&normalized);
    let binary = threshold_global(&normalized, threshold);
    let total_pixels = binary.width().saturating_mul(binary.height()).max(1);
    let ink_pixels = binary.count_black();
    let ink_fraction = ink_pixels as f64 / total_pixels as f64;
    if !(MIN_INK_FRACTION..=MAX_INK_FRACTION).contains(&ink_fraction) {
        return empty;
    }

    let map = ComponentMap::from_binary(&binary);
    if map.components().len() < MIN_LINED_GLYPHS {
        return empty;
    }
    let radii_sq = map.maximum_inscribed_radius_squared(&binary);
    let page_long_analysis = binary.width().max(binary.height()) as f64;
    let max_glyph_span = (page_long_analysis * 0.08).max(8.0);

    let mut glyphs = Vec::new();
    for comp in map.components() {
        let w = comp.right - comp.left + 1;
        let h = comp.bottom - comp.top + 1;
        let major = w.max(h);
        let minor = w.min(h);
        if major < 4 || minor < 2 || comp.area < 4 || major as f64 > max_glyph_span {
            continue;
        }
        let wf = w as f64;
        let hf = h as f64;
        let aspect = wf / hf;
        if !(0.15..=3.8).contains(&aspect) {
            continue;
        }
        let fill = comp.area as f64 / (wf * hf);
        if !(0.12..=0.88).contains(&fill) {
            continue;
        }
        let r2 = radii_sq[comp.label as usize];
        if r2 == 0 || r2 == u32::MAX {
            continue;
        }
        let stroke_px = 2.0 * (r2 as f64).sqrt();
        let major_f = major as f64;
        if major_f < stroke_px * 1.6 || major_f > stroke_px * 15.0 {
            continue;
        }
        glyphs.push(GlyphBox {
            left: comp.left as f64,
            top: comp.top as f64,
            right: comp.right as f64 + 1.0,
            bottom: comp.bottom as f64 + 1.0,
            cx: (comp.left + comp.right) as f64 * 0.5,
            cy: (comp.top + comp.bottom) as f64 * 0.5,
            width: wf,
            height: hf,
            stroke_px,
            // r2 == 1 is the binary quantization floor (1-2 px strokes both
            // report r2 = 1 -> stroke_px = 2.0). Only include stroke width in
            // scoring when r2 >= 2 (stroke > 2.2 px on the analysis grid).
            stroke_unquantized: r2 >= 2,
        });
    }

    let analysis_scale = level.scale_x.min(level.scale_y).max(1e-6);
    let analysis_to_native = to_native / analysis_scale;

    let horiz = extract_oriented_typography(&glyphs, false, analysis_to_native);
    let vert = extract_oriented_typography(&glyphs, true, analysis_to_native);
    let typography = match (horiz, vert) {
        (Some(h), Some(v)) => {
            if v.lined_glyph_count > h.lined_glyph_count {
                Some(v)
            } else {
                Some(h)
            }
        }
        (Some(h), None) => Some(h),
        (None, Some(v)) => Some(v),
        (None, None) => None,
    };

    PageResolutionSample {
        native_width_px,
        native_height_px,
        leaf_long_px,
        leaf_short_px,
        typography,
    }
}

fn log_gaussian_cost(value: f64, target: f64, log_sigma: f64) -> f64 {
    let z = (value / target).ln() / log_sigma;
    z * z
}

fn typography_cost(ev: &PageTypographyEvidence, dpi: f64) -> f64 {
    let mm_per_px = 25.4 / dpi;
    let mut cost = WEIGHT_GLYPH_HEIGHT
        * log_gaussian_cost(
            ev.glyph_height_px * mm_per_px,
            BODY_GLYPH_HEIGHT_MM,
            BODY_GLYPH_HEIGHT_LOG_SIGMA,
        );
    if let Some(pitch_px) = ev.line_pitch_px {
        cost += WEIGHT_LINE_PITCH
            * log_gaussian_cost(
                pitch_px * mm_per_px,
                BODY_LINE_PITCH_MM,
                BODY_LINE_PITCH_LOG_SIGMA,
            );
    }
    if let Some(stroke_px) = ev.stroke_width_px {
        cost += WEIGHT_STROKE_WIDTH
            * log_gaussian_cost(
                stroke_px * mm_per_px,
                BODY_STROKE_WIDTH_MM,
                BODY_STROKE_WIDTH_LOG_SIGMA,
            );
    }
    cost
}

fn leaf_size_cost(leaf_long_px: f64, dpi: f64) -> f64 {
    let leaf_long_mm = leaf_long_px * 25.4 / dpi;
    WEIGHT_LEAF_SIZE * log_gaussian_cost(leaf_long_mm, BOOK_LEAF_LONG_MM, BOOK_LEAF_LONG_LOG_SIGMA)
}

fn scan_candidate_cost(
    sample: &PageResolutionSample,
    ev: &PageTypographyEvidence,
    dpi: f64,
) -> Option<f64> {
    let leaf_long_mm = sample.leaf_long_px * 25.4 / dpi;
    if leaf_long_mm < MIN_INFERRED_LEAF_LONG_MM || ev.glyph_height_px <= MIN_SCAN_GLYPH_HEIGHT_PX {
        return None;
    }
    Some(typography_cost(ev, dpi) + leaf_size_cost(sample.leaf_long_px, dpi))
}

fn judge_single_sample(sample: &PageResolutionSample, declared_dpi: f64) -> f64 {
    let Some(ev) = sample.typography.as_ref().filter(|e| e.is_usable()) else {
        return declared_dpi;
    };
    let declared_cost = typography_cost(ev, declared_dpi);
    let best_scan = CANDIDATE_SCAN_DPIS
        .into_iter()
        .filter_map(|dpi| scan_candidate_cost(sample, ev, dpi).map(|cost| (dpi, cost)))
        .min_by(|a, b| a.1.total_cmp(&b.1));
    match best_scan {
        Some((dpi, cost))
            if cost + PRIOR_MARGIN_OVER_DECLARED < declared_cost
                && cost <= MAX_PLAUSIBLE_SCAN_COST =>
        {
            dpi
        }
        _ => declared_dpi,
    }
}

/// Judges the scan resolution of a single page image when no whole-document
/// context is available.
pub fn resolve_single_page(gray: &GrayImage, render_dpi: f64, source_dpi: f64) -> f64 {
    if !is_placeholder_candidate(source_dpi) {
        return source_dpi;
    }
    let sample = measure_page_resolution(gray, render_dpi, source_dpi);
    judge_single_sample(&sample, source_dpi)
}

fn leaf_ratio(a: f64, b: f64) -> f64 {
    let hi = a.max(b);
    let lo = a.min(b).max(1.0);
    hi / lo
}

struct Cohort {
    anchor_leaf_long_px: f64,
    total_weight: f64,
    weighted_leaf_sum: f64,
    weighted_glyph_height_sum: f64,
    cost_declared_sum: f64,
    cost_candidate_sum: [f64; 2],
    resolved_dpi: f64,
}

/// Resolves scan DPI for every page in a document.
///
/// Non-72 DPI pages always retain their declared `source_dpi`. Candidate
/// ~72 DPI pages pool typography and leaf-size evidence per leaf-size cohort so
/// the whole document shares one consistent resolution without any hard 500 mm
/// or 5905 px cutoff, while preserving genuine 72 DPI posters and distinct
/// cohorts in mixed documents.
pub fn resolve_document_resolutions(pages: &[DocumentPageResolutionInput]) -> Vec<f64> {
    let mut results: Vec<f64> = pages.iter().map(|p| p.source_dpi).collect();

    // 1. Collect sampled 72 DPI candidate pages with usable text evidence and
    //    cluster them into leaf-size cohorts (sorted by leaf size so cohorts
    //    are deterministic regardless of page order).
    let mut usable: Vec<(usize, PageResolutionSample, PageTypographyEvidence)> = pages
        .iter()
        .enumerate()
        .filter(|(_, p)| is_placeholder_candidate(p.source_dpi))
        .filter_map(|(idx, p)| {
            let sample = p.sample?;
            let ev = sample.typography.filter(|e| e.is_usable())?;
            Some((idx, sample, ev))
        })
        .collect();

    if usable.is_empty() {
        return results;
    }

    usable.sort_by(|a, b| a.1.leaf_long_px.total_cmp(&b.1.leaf_long_px));

    let mut cohorts: Vec<Cohort> = Vec::new();
    for &(idx, sample, ev) in &usable {
        let declared_dpi = pages[idx].source_dpi;
        let w = ev.weight();
        let c_decl = typography_cost(&ev, declared_dpi);
        let c_300 = typography_cost(&ev, CANDIDATE_SCAN_DPIS[0])
            + leaf_size_cost(sample.leaf_long_px, CANDIDATE_SCAN_DPIS[0]);
        let c_600 = typography_cost(&ev, CANDIDATE_SCAN_DPIS[1])
            + leaf_size_cost(sample.leaf_long_px, CANDIDATE_SCAN_DPIS[1]);

        let target = cohorts
            .iter_mut()
            .filter(|c| {
                leaf_ratio(c.anchor_leaf_long_px, sample.leaf_long_px) <= COHORT_LEAF_RATIO_MAX
            })
            .min_by(|a, b| {
                leaf_ratio(a.anchor_leaf_long_px, sample.leaf_long_px)
                    .total_cmp(&leaf_ratio(b.anchor_leaf_long_px, sample.leaf_long_px))
            });

        if let Some(cohort) = target {
            cohort.total_weight += w;
            cohort.weighted_leaf_sum += sample.leaf_long_px * w;
            cohort.weighted_glyph_height_sum += ev.glyph_height_px * w;
            cohort.anchor_leaf_long_px = cohort.weighted_leaf_sum / cohort.total_weight;
            cohort.cost_declared_sum += c_decl * w;
            cohort.cost_candidate_sum[0] += c_300 * w;
            cohort.cost_candidate_sum[1] += c_600 * w;
        } else {
            cohorts.push(Cohort {
                anchor_leaf_long_px: sample.leaf_long_px,
                total_weight: w,
                weighted_leaf_sum: sample.leaf_long_px * w,
                weighted_glyph_height_sum: ev.glyph_height_px * w,
                cost_declared_sum: c_decl * w,
                cost_candidate_sum: [c_300 * w, c_600 * w],
                resolved_dpi: PLACEHOLDER_DPI,
            });
        }
    }

    // 2. Judge each cohort's consensus DPI from its pooled evidence.
    for cohort in &mut cohorts {
        let mean_leaf_px = cohort.weighted_leaf_sum / cohort.total_weight;
        let mean_glyph_px = cohort.weighted_glyph_height_sum / cohort.total_weight;
        let mean_decl = cohort.cost_declared_sum / cohort.total_weight;

        let mut best: Option<(f64, f64)> = None;
        for (slot, &dpi) in CANDIDATE_SCAN_DPIS.iter().enumerate() {
            let leaf_long_mm = mean_leaf_px * 25.4 / dpi;
            if leaf_long_mm < MIN_INFERRED_LEAF_LONG_MM || mean_glyph_px <= MIN_SCAN_GLYPH_HEIGHT_PX
            {
                continue;
            }
            let mean_cost = cohort.cost_candidate_sum[slot] / cohort.total_weight;
            if best.is_none_or(|(_, best_cost)| mean_cost < best_cost) {
                best = Some((dpi, mean_cost));
            }
        }

        cohort.resolved_dpi = match best {
            Some((dpi, cost))
                if cost + PRIOR_MARGIN_OVER_DECLARED < mean_decl
                    && cost <= MAX_PLAUSIBLE_SCAN_COST =>
            {
                dpi
            }
            _ => PLACEHOLDER_DPI,
        };
    }

    // 3. Assign every candidate 72 DPI page using its matching cohort, unless
    //    strong local typography decisively contradicts the cohort.
    for (idx, page) in pages.iter().enumerate() {
        if !is_placeholder_candidate(page.source_dpi) {
            continue;
        }
        let (leaf_long_px, _) = match page.sample {
            Some(s) => (s.leaf_long_px, s.leaf_short_px),
            None => single_leaf_dimensions(page.native_width_px, page.native_height_px),
        };
        let matching_cohort = cohorts
            .iter()
            .filter(|c| leaf_ratio(c.anchor_leaf_long_px, leaf_long_px) <= COHORT_LEAF_RATIO_MAX)
            .min_by(|a, b| {
                leaf_ratio(a.anchor_leaf_long_px, leaf_long_px)
                    .total_cmp(&leaf_ratio(b.anchor_leaf_long_px, leaf_long_px))
            });

        let cohort_dpi = matching_cohort
            .map(|c| {
                if c.resolved_dpi > PLACEHOLDER_DPI
                    && leaf_long_px * 25.4 / c.resolved_dpi >= MIN_INHERIT_LEAF_LONG_MM
                {
                    c.resolved_dpi
                } else {
                    page.source_dpi
                }
            })
            .unwrap_or(page.source_dpi);

        let mut page_dpi = cohort_dpi;

        if let Some((sample, ev)) = page
            .sample
            .and_then(|s| s.typography.filter(|e| e.is_strong_local()).map(|e| (s, e)))
        {
            let local_dpi = judge_single_sample(&sample, page.source_dpi);
            if (local_dpi - cohort_dpi).abs() > 1.0 {
                let cost_for = |dpi: f64| -> f64 {
                    if is_placeholder_candidate(dpi) {
                        typography_cost(&ev, dpi)
                    } else {
                        scan_candidate_cost(&sample, &ev, dpi).unwrap_or(f64::INFINITY)
                    }
                };
                let local_cost = cost_for(local_dpi);
                let cohort_cost = cost_for(cohort_dpi);
                if local_cost + STRONG_LOCAL_OVERRIDE_MARGIN < cohort_cost {
                    page_dpi = local_dpi;
                }
            }
        }

        results[idx] = page_dpi;
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws synthetic multi-line hollow-counter text glyphs at exact pixel
    /// geometry (deterministic, zero external fonts/fixtures).
    fn synthetic_text_page(
        width: usize,
        height: usize,
        glyph_w: usize,
        glyph_h: usize,
        stroke: usize,
        line_pitch: usize,
        lines: usize,
    ) -> GrayImage {
        let mut image = GrayImage::new(width, height, 236);
        let margin_x = (width / 10).max(20);
        let margin_y = (height / 10).max(20);
        let max_x = width.saturating_sub(margin_x + glyph_w + 4);
        let ascender = (glyph_h / 3).max(2);
        let mut seed = 17_u32;
        for line in 0..lines {
            let top = margin_y + line * line_pitch;
            if top + glyph_h + 2 >= height {
                break;
            }
            let mut x = margin_x + (line % 3) * (glyph_w / 2).max(2);
            while x < max_x {
                let word_len = 3 + ((seed >> 5) as usize % 5);
                for _ in 0..word_len {
                    if x >= max_x {
                        break;
                    }
                    let tall = (seed >> 2).is_multiple_of(4) && top >= ascender + 2;
                    let y0 = if tall { top - ascender } else { top };
                    for y in y0..top + glyph_h {
                        for dx in 0..glyph_w {
                            let in_hole = dx >= stroke
                                && dx + stroke < glyph_w
                                && y >= top + stroke
                                && y + stroke < top + glyph_h;
                            let in_stem = dx < stroke;
                            let draw = if y < top { in_stem } else { !in_hole };
                            if draw {
                                image.set(x + dx, y, 42);
                            }
                        }
                    }
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    x += glyph_w + (glyph_w / 3).max(2);
                }
                x += glyph_w;
            }
        }
        image
    }

    fn synthetic_graphic_poster(width: usize, height: usize) -> GrayImage {
        let mut image = GrayImage::new(width, height, 240);
        // Solid geometric blocks and framing rules (no text lines).
        for y in height / 8..height / 3 {
            for x in width / 8..width * 7 / 8 {
                image.set(x, y, 36);
            }
        }
        for y in height / 2..height * 3 / 4 {
            for x in width / 6..width / 2 {
                image.set(x, y, 60);
            }
        }
        for bar in 0..4 {
            let y0 = height * 4 / 5 + bar * (height / 30).max(6);
            for y in y0..(y0 + 4).min(height) {
                for x in width / 10..width * 9 / 10 {
                    image.set(x, y, 40);
                }
            }
        }
        image
    }

    #[test]
    fn genuine_72_dpi_posters_stay_at_72_dpi() {
        // Graphic-only A2 poster (1191x1684) and huge poster (2000x2800).
        let a2_graphic = synthetic_graphic_poster(1_191, 1_684);
        assert_eq!(resolve_single_page(&a2_graphic, 72.0, 72.0), 72.0);

        let big_graphic = synthetic_graphic_poster(2_000, 2_800);
        assert_eq!(resolve_single_page(&big_graphic, 72.0, 72.0), 72.0);

        // A2 poster with real 72 DPI labels (~12 pt -> 7 px height, 17 px pitch).
        let a2_labels = synthetic_text_page(1_191, 1_684, 5, 7, 1, 17, 18);
        assert_eq!(resolve_single_page(&a2_labels, 72.0, 72.0), 72.0);

        // Large 2000x2800 poster with 14 pt labels (~8 px height, 20 px pitch).
        let big_labels = synthetic_text_page(2_000, 2_800, 6, 8, 1, 20, 20);
        assert_eq!(resolve_single_page(&big_labels, 72.0, 72.0), 72.0);

        // Genuine 72 DPI Letter slide with giant 36 pt text (must stay 72 DPI
        // because 792 px at 300 DPI would be an implausible 67 mm sheet).
        let slide = synthetic_text_page(612, 792, 14, 22, 3, 52, 8);
        assert_eq!(resolve_single_page(&slide, 72.0, 72.0), 72.0);
    }

    #[test]
    fn compact_600_dpi_scans_below_5905_px_resolve_to_600_dpi() {
        // Octavo 3500x5200 at 600 DPI (148x220 mm): 10 pt body text (~42 px, 104 px pitch).
        let octavo = synthetic_text_page(3_500, 5_200, 26, 42, 6, 104, 28);
        assert_eq!(resolve_single_page(&octavo, 72.0, 72.0), 600.0);

        // Fine-print 600 DPI trade book 3300x5100 (7 pt -> ~28 px, 72 px pitch).
        let fine = synthetic_text_page(3_300, 5_100, 18, 28, 4, 72, 32);
        assert_eq!(resolve_single_page(&fine, 72.0, 72.0), 600.0);

        // Rendered at preview DPI (36 DPI -> half pixels) must yield identical 600 DPI.
        let half = octavo.downscale_to_fit(1_750, 2_600);
        assert_eq!(resolve_single_page(&half, 36.0, 72.0), 600.0);
    }

    #[test]
    fn straddling_600_dpi_book_and_blank_plates_share_one_resolution() {
        let p_short = synthetic_text_page(3_400, 5_800, 26, 42, 6, 104, 24);
        let p_tall = synthetic_text_page(3_400, 6_000, 26, 42, 6, 104, 24);
        let blank = GrayImage::new(3_400, 5_800, 242);
        let plate = synthetic_graphic_poster(3_400, 5_800);

        let inputs = vec![
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_400.0,
                native_height_px: 5_800.0,
                sample: Some(measure_page_resolution(&blank, 72.0, 72.0)),
            },
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_400.0,
                native_height_px: 5_800.0,
                sample: Some(measure_page_resolution(&p_short, 72.0, 72.0)),
            },
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_400.0,
                native_height_px: 5_800.0,
                sample: Some(measure_page_resolution(&plate, 72.0, 72.0)),
            },
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_400.0,
                native_height_px: 5_800.0,
                sample: None, // unsampled page in a larger book
            },
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_400.0,
                native_height_px: 6_000.0,
                sample: Some(measure_page_resolution(&p_tall, 72.0, 72.0)),
            },
        ];
        assert_eq!(resolve_document_resolutions(&inputs), vec![600.0; 5]);
    }

    #[test]
    fn spreads_use_single_leaf_dimensions_for_300_and_600_dpi() {
        // 300 DPI Folio spread (6000x4200 > 5905 px) must stay 300 DPI, not jump to 600.
        let spread_300 = synthetic_text_page(6_000, 4_200, 14, 22, 3, 56, 30);
        assert_eq!(resolve_single_page(&spread_300, 72.0, 72.0), 300.0);

        // 600 DPI mixed single (3500x5200) + spread (7000x5200) + graphic spread.
        let single_600 = synthetic_text_page(3_500, 5_200, 26, 42, 6, 104, 24);
        let spread_plate = synthetic_graphic_poster(7_000, 5_200);
        let inputs = vec![
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 3_500.0,
                native_height_px: 5_200.0,
                sample: Some(measure_page_resolution(&single_600, 72.0, 72.0)),
            },
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 7_000.0,
                native_height_px: 5_200.0,
                sample: Some(measure_page_resolution(&spread_plate, 72.0, 72.0)),
            },
        ];
        assert_eq!(resolve_document_resolutions(&inputs), vec![600.0, 600.0]);
    }

    #[test]
    fn mixed_document_preserves_explicit_dpi_and_genuine_72_dpi_pages() {
        let scan_300 = synthetic_text_page(1_800, 2_600, 13, 20, 3, 52, 24);
        let letter_72 = synthetic_text_page(612, 792, 4, 6, 1, 14, 24);
        let a2_poster_72 = synthetic_text_page(1_191, 1_684, 5, 7, 1, 17, 18);

        let inputs = vec![
            // Explicit 300 DPI page: never altered.
            DocumentPageResolutionInput {
                source_dpi: 300.0,
                native_width_px: 2_550.0,
                native_height_px: 3_300.0,
                sample: None,
            },
            // Placeholder 300 DPI page.
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 1_800.0,
                native_height_px: 2_600.0,
                sample: Some(measure_page_resolution(&scan_300, 72.0, 72.0)),
            },
            // Genuine 72 DPI Letter appendix.
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 612.0,
                native_height_px: 792.0,
                sample: Some(measure_page_resolution(&letter_72, 72.0, 72.0)),
            },
            // Genuine 72 DPI A2 poster with 12 pt labels.
            DocumentPageResolutionInput {
                source_dpi: 72.0,
                native_width_px: 1_191.0,
                native_height_px: 1_684.0,
                sample: Some(measure_page_resolution(&a2_poster_72, 72.0, 72.0)),
            },
        ];
        assert_eq!(
            resolve_document_resolutions(&inputs),
            vec![300.0, 300.0, 72.0, 72.0]
        );
    }
}
