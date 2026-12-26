pub(crate) mod chroma;

use crate::coherent_edges::has_coherent_edge_structure;
use crate::protocol::manifest_v3::ContentBlockEvidence;
use crate::{calibration::PageCalibration, io::png::RgbImage, OutputMode};
pub(crate) use chroma::independent_chroma_mask;
use chroma::{
    chroma_evidence, chroma_evidence_and_mask, has_significant_chroma,
    CHROMA_COMPONENT_HYSTERESIS_PIXELS, CHROMA_SATURATION_FLOOR, COLOR_PIXEL_FRACTION_FLOOR,
    COLOR_PIXEL_FRACTION_HYSTERESIS, SIGNIFICANT_CHROMA_COMPONENT_PIXELS,
};
use scan_primitives::{threshold::otsu_from_histogram, BinaryImage, GrayImage};
use serde::{Deserialize, Serialize};

const COLOR_DOMINANT_FRACTION_FLOOR: f64 = 0.18;
const COLOR_DOMINANT_MAX_TEXT_LINES: usize = 6;
// Tinted paper with sparse dark writing can use Mixed so the paper is whitened
// while independent color survives. A dark chromatic field covering most of
// the page is instead a cover or continuous-color surface; treating a small
// sticker/barcode as "text on paper" would send the empty-picture-mask Mixed
// path to destructive bilevel output.
const COLOR_TEXT_MAX_INK_FRACTION: f64 = 0.70;
#[cfg(test)]
const MIN_PICTURE_COMPONENT_PIXELS: usize = 1_024;
const PICTURE_NOISE_FLOOR: f64 = 0.012;
// `picture_mask` is produced after picture candidates have been corroborated
// by distributed continuous-tone evidence (and may also contain an explicit
// user-owned picture zone). Keep that evidence from falling through the
// generic 1.2% noise gate: the detector's own minimum retained tone component
// is 0.5% of a page, so this lower floor is still evidence-backed rather than
// a promotion for isolated dark pixels.
const CORROBORATED_PICTURE_NOISE_FLOOR: f64 = 0.005;
const PICTURE_HYSTERESIS: f64 = 0.003;
const PICTURE_BALANCE_FRACTION: f64 = 0.14;
pub(crate) const BLANK_EDGE_DIFFERENCE: u8 = 12;
const BLANK_MAX_EDGE_FRACTION: f64 = 0.0015;
const BLANK_MAX_ROBUST_LUMINANCE_RANGE: f64 = 48.0;
/// Width of the leaf edge band that carries scanner rails and fold shadow
/// rather than page content. Page margins at any scan resolution are wider
/// than this, so no printed matter falls inside the band.
pub(crate) const BLANK_EDGE_BAND_FRACTION: f64 = 0.04;
/// Coarse grid used to find page-scale pale continuous-tone regions without
/// promoting isolated scanner noise.
const PALE_TONE_GRID_SIZE: usize = 64;
/// Minimum mean depth below the paper reference for a pale-tone tile.
const PALE_TONE_MIN_DELTA: f64 = 1.0;
/// Second contour used to detach a real plate from one-level paper drift while
/// preserving the edge-attachment rejection for monotone scanner falloff.
const PALE_TONE_EDGE_DETACH_DELTA: f64 = 2.0;
/// Maximum mean depth below paper that can still represent a pale plate.
const PALE_TONE_MAX_DELTA: f64 = 24.0;
/// Largest fraction of crisp, deeper-than-pale ink admitted in a plate tile.
const PALE_TONE_MAX_INK_FRACTION: f64 = 0.005;
/// Minimum connected share of the grid required for page-scale tone.
const PALE_TONE_MIN_COMPONENT_FRACTION: f64 = 0.05;
const PALE_TONE_MIN_COMPONENT_WIDTH_FRACTION: f64 = 0.25;
const PALE_TONE_MIN_COMPONENT_HEIGHT_FRACTION: f64 = 0.125;
const STRONG_BIMODALITY: f64 = 0.78;
const BIMODALITY_HYSTERESIS: f64 = 0.055;
const MIN_LUMINANCE_MODE_DISTANCE: f64 = 60.0;
const LUMINANCE_DISTANCE_HYSTERESIS: f64 = 6.0;
const MAX_BW_MIDTONE_FRACTION: f64 = 0.16;
const MIDTONE_HYSTERESIS: f64 = 0.03;
const TONAL_MIDTONE_FRACTION: f64 = 0.24;
const MIN_TEXT_LINES: usize = 2;
const DENSE_TEXT_MIN_LINES: usize = 6;
const DENSE_TEXT_BIMODALITY: f64 = 0.67;
const DENSE_TEXT_MODE_DISTANCE: f64 = 78.0;
const DENSE_TEXT_RELATIVE_MIN_MODE_DISTANCE: f64 = 30.0;
const DENSE_TEXT_RELATIVE_MIN_SEPARATION: f64 = 0.60;
const DENSE_TEXT_RELATIVE_MAX_LUMINANCE_RANGE: f64 = 110.0;
const DENSE_TEXT_MAX_MIDTONE_FRACTION: f64 = 0.10;
const VERY_DENSE_TEXT_MIN_LINES: usize = 20;
const VERY_DENSE_TEXT_MIN_BIMODALITY: f64 = 0.80;
const VERY_DENSE_TEXT_MIN_MODE_DISTANCE: f64 = 60.0;
// Dense book spreads can devote a sizeable fraction of the raster to antialiased
// glyph edges, gutter shade, and show-through. This broader ceiling is safe only
// behind the very-high line-count, bimodality, separation, and no-picture gates
// below; the spatial-tone veto still gets the final word before B&W is applied.
const VERY_DENSE_TEXT_MAX_MIDTONE_FRACTION: f64 = 0.16;
const STRONG_SINGLE_LINE_BIMODALITY: f64 = 0.85;
const STRONG_SINGLE_LINE_MODE_DISTANCE: f64 = 144.0;
const STRONG_SINGLE_LINE_MAX_MIDTONE_FRACTION: f64 = 0.08;
const MIN_TEXT_INK_FRACTION: f64 = 0.01;
const MIN_SPARSE_TEXT_INK_FRACTION: f64 = 0.00005;
const MAX_SPARSE_TEXT_INK_FRACTION: f64 = 0.002;
const MIN_SPARSE_TEXT_MODE_DISTANCE: f64 = 36.0;
const FLAT_FEW_LINE_TEXT_MAX_LINES: usize = 5;
const FLAT_FEW_LINE_TEXT_MAX_INK_FRACTION: f64 = 0.012;
const FLAT_FEW_LINE_TEXT_MIN_MODE_DISTANCE: f64 = 28.0;
const MIN_TEXT_EDGE_TO_INK_RATIO: f64 = 0.5;
const MIN_MIXED_OWNERSHIP_OVERLAP_PIXELS: usize = 256;
const MIN_MIXED_OWNERSHIP_OVERLAP_FRACTION: f64 = 0.50;
const MAX_INDEPENDENT_OUTSIDE_TONE_FRACTION: f64 = 0.12;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputModeRecommendationReason {
    Blank,
    ColorChroma,
    TextWithPictures,
    ContinuousTone,
    BimodalText,
    UncertainTonal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputModeRecommendation {
    pub mode: OutputMode,
    pub confidence: f64,
    pub reason: OutputModeRecommendationReason,
    pub diagnostics: OutputModeDiagnostics,
    /// Physical representation chosen with Auto's semantic mode. The caller
    /// persists this so another rasterization cannot silently change it.
    pub prefer_soft_alpha_foreground: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputModeRule {
    Blank,
    ColorTextWithPictures,
    Color,
    TextWithPictures,
    Picture,
    SparseText,
    ContinuousTone,
    ConfidentText,
    DenseText,
    StrongSingleLineText,
    SpatialTone,
    BilevelFidelity,
    MixedOwnershipVeto,
    UncertainFallback,
}

/// The raw measurements and signed gate margins behind an automatic output-mode
/// decision. Positive margins satisfy a lower-bound gate. Negative margins
/// satisfy an upper-bound gate. Keeping the values in page metadata makes an
/// Auto decision reproducible instead of exposing only its final label.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputModeDiagnostics {
    pub rule: OutputModeRule,
    pub fallback_used: bool,
    pub analysis_width: usize,
    pub analysis_height: usize,
    pub otsu_threshold: u8,
    pub dark_mean: f64,
    pub light_mean: f64,
    pub midtone_lower: f64,
    pub midtone_upper: f64,
    pub p01: f64,
    pub p50: f64,
    pub p99: f64,
    pub bimodality: f64,
    pub midtone_fraction: f64,
    pub relative_midtone_fraction: f64,
    pub mode_distance: f64,
    pub ink_fraction: f64,
    pub edge_fraction: f64,
    pub robust_luminance_range: f64,
    pub colored_fraction: f64,
    pub largest_color_component_pixels: usize,
    pub mean_saturation: f64,
    pub picture_fraction: f64,
    pub text_line_count: usize,
    pub significant_color: bool,
    pub significant_picture: bool,
    pub picture_gate_margin: f64,
    pub tonal_midtone_gate_margin: f64,
    pub strong_bimodality_gate_margin: f64,
    pub confident_text_bimodality_margin: f64,
    pub confident_text_mode_distance_margin: f64,
    pub confident_text_midtone_margin: f64,
    pub dense_text_line_margin: f64,
    pub dense_text_bimodality_margin: f64,
    pub dense_text_mode_distance_margin: f64,
    pub dense_text_midtone_margin: f64,
    pub outside_tonal_fraction: f64,
    pub outside_tonal_largest_component_fraction: f64,
    pub outside_tonal_largest_component_width_fraction: f64,
    pub outside_tonal_largest_component_height_fraction: f64,
    pub coherent_outside_tonal_region: bool,
    pub destructive_mode_tonal_veto: bool,
    pub protected_text_block_count: usize,
    pub protected_text_block_picture_overlap_pixels: usize,
    pub protected_text_block_picture_overlap_fraction: f64,
    pub mixed_ownership_independent_picture_evidence: bool,
    pub mixed_ownership_veto: bool,
    pub source_dpi: f64,
    pub analysis_dpi: f64,
    pub calibrated_source_stroke_width_px: f64,
    pub calibrated_source_x_height_px: f64,
    pub soft_edge_to_ink_ratio: f64,
    pub bilevel_fidelity_veto: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LuminanceEvidence {
    otsu_threshold: u8,
    dark_mean: f64,
    light_mean: f64,
    midtone_lower: f64,
    midtone_upper: f64,
    p01: f64,
    p50: f64,
    p99: f64,
    bimodality: f64,
    midtone_fraction: f64,
    relative_midtone_fraction: f64,
    pub(crate) mode_distance: f64,
    ink_fraction: f64,
    edge_fraction: f64,
    robust_luminance_range: f64,
}

#[derive(Clone, Copy)]
pub(crate) struct PreparedModeEvidence<'a> {
    pub analysis: &'a GrayImage,
    /// `analysis` with its paper flattened: shading such as a gutter shadow
    /// removed. Equal to `analysis` when illumination is not normalized.
    pub flattened: &'a GrayImage,
    pub analysis_rgb: Option<&'a RgbImage>,
    pub picture_mask: &'a BinaryImage,
    /// True only when the owner was corroborated by distributed tone,
    /// trusted producer tone, or an explicit picture-zone override. This
    /// keeps the 0.5% floor evidence-backed instead of allowing a stain or
    /// tape patch to become a picture on one knife-edge sample.
    pub picture_tone_evidence: bool,
    pub text_line_count: usize,
    pub source_effectively_blank: bool,
}

fn picture_noise_floor(evidence: PreparedModeEvidence<'_>) -> f64 {
    if evidence.picture_tone_evidence {
        CORROBORATED_PICTURE_NOISE_FLOOR
    } else {
        PICTURE_NOISE_FLOOR
    }
}

// Binarization quantizes each antialiased edge by roughly half a render
// pixel, so the relative stem error is ~0.5/stroke_width. Measured against
// the calibrated 360 dpi book corpus: real print spans strokes 4.8–9.6 px
// and x-heights 14.4–26.4 px, is stored as bilevel JBIG2 by its own
// producer, and binarizes cleanly (≤10% stem error). The undersampled class
// this veto exists for (an 82 dpi scan) measures stroke ~2.4 px and
// x-height 8 px, where a one-pixel decision closes counters. These floors
// are a sampling-quality boundary between those measured populations, not a
// paper-shade heuristic.
// The x-height floor sits between the two measured populations: an 82 dpi
// soft scan calibrates at 8 px and visibly loses glyph topology, while
// 6 pt map labels on a 360 dpi plate calibrate at 12 px with crisp 4.8 px
// strokes and binarize cleanly (their source stores them as bilevel).
const MIN_BILEVEL_SOURCE_STROKE_WIDTH_PX: f64 = 4.0;
// In body text a half-pixel edge decision must cost at most a tenth
// of a stem. The calibrated diameter includes one pixel between the
// outermost ink centres and the first paper centres. Do not count that
// grid allowance as ink. Sparse titles keep the pencil-recovery policy.
const MIN_DENSE_TEXT_INK_WIDTH_PX: f64 = 0.5 / 0.10;
const MIN_BILEVEL_SOURCE_X_HEIGHT_PX: f64 = 10.0;
const MIN_SOFT_EDGE_TO_INK_RATIO: f64 = 0.05;
const UNCALIBRATED_BILEVEL_SOURCE_DPI_FLOOR: f64 = 180.0;

pub(crate) fn should_veto_bilevel_fidelity(
    calibration: PageCalibration,
    median_line_height: usize,
    diagnostics: &OutputModeDiagnostics,
    source_glyphs_bilevel: bool,
) -> bool {
    // A source stencil has no tonal edge to protect. Its soft analysis edges
    // and quantized stem widths only describe the downsampled preview, and
    // a continuous-tone rendition would add bytes without adding detail.
    if source_glyphs_bilevel
        || diagnostics.text_line_count == 0
        || diagnostics.soft_edge_to_ink_ratio < MIN_SOFT_EDGE_TO_INK_RATIO
    {
        return false;
    }
    if diagnostics.text_line_count >= DENSE_TEXT_MIN_LINES {
        // An unresolved preview can merge several letters into one thick
        // component. Scaling it by the PDF's DPI would certify the blur as
        // well-sampled print. Require measurable body text on the analysis
        // grid itself. A glyph's x-height cannot exceed its whole line.
        let measured_height = calibration.x_height_px.min(median_line_height as f64);
        return !calibration.valid
            || measured_height < MIN_BILEVEL_SOURCE_X_HEIGHT_PX
            || diagnostics.calibrated_source_stroke_width_px - 1.0 < MIN_DENSE_TEXT_INK_WIDTH_PX;
    }
    if calibration.valid {
        diagnostics.calibrated_source_stroke_width_px < MIN_BILEVEL_SOURCE_STROKE_WIDTH_PX
            || diagnostics.calibrated_source_x_height_px < MIN_BILEVEL_SOURCE_X_HEIGHT_PX
    } else {
        diagnostics.source_dpi < UNCALIBRATED_BILEVEL_SOURCE_DPI_FLOOR
    }
}

/// Keeps antialiased low-resolution text continuous-tone when thresholding
/// cannot preserve the source glyph topology.
///
/// This gate is independent of the paper's absolute gray or tint. It compares
/// calibrated source-space glyph sampling with the amount of soft edge ink.
/// A genuinely bilevel fax page therefore remains eligible for B&W even at a
/// low nominal DPI, while a 1–2 pixel antialiased stem stays grayscale after
/// its paper field is normalized to white.
pub(crate) fn protect_bilevel_text_fidelity(
    mut recommendation: OutputModeRecommendation,
    calibration: PageCalibration,
    source_dpi: f64,
    source_glyphs_bilevel: bool,
    median_line_height: usize,
    text_soft_edge_to_ink_ratio: Option<f64>,
) -> OutputModeRecommendation {
    let analysis_dpi = calibration.effective_dpi.max(1.0);
    let source_scale = source_dpi.max(1.0) / analysis_dpi;
    // The distance transform measures between pixel centres. Its doubled
    // radius includes one analysis pixel from the two outer half-pixels.
    // Scaling that extra pixel as ink inflates the estimate on thumbnails:
    // a 2√2 px cross at half size would appear to have a 5.66 px stem.
    // Remove the grid allowance before scaling and restore one source pixel.
    let source_stroke_width_px =
        (calibration.stroke_width_px * source_scale - (source_scale - 1.0).max(0.0)).max(0.0);
    let source_x_height_px = calibration.x_height_px * source_scale;
    let soft_edge_to_ink_ratio = text_soft_edge_to_ink_ratio.unwrap_or_else(|| {
        recommendation.diagnostics.relative_midtone_fraction
            / recommendation.diagnostics.ink_fraction.max(1e-9)
    });
    recommendation.diagnostics.source_dpi = source_dpi;
    recommendation.diagnostics.analysis_dpi = analysis_dpi;
    recommendation.diagnostics.calibrated_source_stroke_width_px = source_stroke_width_px;
    recommendation.diagnostics.calibrated_source_x_height_px = source_x_height_px;
    recommendation.diagnostics.soft_edge_to_ink_ratio = soft_edge_to_ink_ratio;
    let undersampled = should_veto_bilevel_fidelity(
        calibration,
        median_line_height,
        &recommendation.diagnostics,
        source_glyphs_bilevel,
    );
    let crisp_stencil =
        soft_edge_to_ink_ratio <= 0.35 && is_bimodal_stencil_page(&recommendation.diagnostics);
    let photographic_mixed = recommendation.mode == OutputMode::Mixed
        && recommendation.diagnostics.significant_picture
        && !is_line_art_picture(&recommendation.diagnostics);
    let fidelity_veto = recommendation.reason != OutputModeRecommendationReason::Blank
        && undersampled
        && ((recommendation.mode == OutputMode::Bw && !crisp_stencil) || photographic_mixed);
    recommendation.diagnostics.bilevel_fidelity_veto = fidelity_veto;
    if fidelity_veto {
        let preserves_color = recommendation.mode == OutputMode::Mixed
            && recommendation.diagnostics.significant_color;
        // A photographic plate plus undersampled soft text is still
        // semantically Mixed: the photograph and the foreground ink have
        // different owners. The fidelity veto selects an 8-bit soft-alpha
        // foreground later in the renderer; changing the semantic mode to
        // Grayscale would flatten the compact layered source into a full-page
        // high-resolution JPEG. Text-only B&W pages still become Grayscale,
        // while independently colored content remains Color because a
        // constant black alpha foreground cannot reproduce it.
        recommendation.mode = if preserves_color {
            OutputMode::Color
        } else if recommendation.mode == OutputMode::Mixed {
            OutputMode::Mixed
        } else {
            OutputMode::Grayscale
        };
        recommendation.confidence = if recommendation.mode == OutputMode::Mixed {
            recommendation.confidence.max(0.82)
        } else {
            0.82
        };
        recommendation.reason = match recommendation.mode {
            OutputMode::Color => OutputModeRecommendationReason::ColorChroma,
            OutputMode::Mixed => OutputModeRecommendationReason::TextWithPictures,
            OutputMode::Grayscale => OutputModeRecommendationReason::UncertainTonal,
            OutputMode::Bw | OutputMode::Auto => {
                unreachable!("fidelity veto resolves a concrete continuous representation")
            }
        };
        recommendation.diagnostics.rule = OutputModeRule::BilevelFidelity;
        recommendation.diagnostics.fallback_used = false;
    }
    recommendation
}

/// Returns whether a detector-owned picture field is a predominantly bimodal
/// drawing/map rather than a photographic plate.  The picture detector can
/// cover only the printed field's darker lobes, so a 60% area threshold would
/// classify perfectly good line-art pages as photographs whenever their paper
/// is bright.  Keep the decision tied to the same low-midtone/high-bimodality
/// evidence used by the fidelity gate and allow the compositor to use a crisp
/// stencil for smaller, sparse drawing fields as well.
pub(crate) fn is_line_art_picture(diagnostics: &OutputModeDiagnostics) -> bool {
    diagnostics.picture_fraction >= 0.20
        && diagnostics.midtone_fraction <= 0.16
        && diagnostics.bimodality >= 0.65
}

fn has_bimodal_stencil_signal(
    significant_picture: bool,
    significant_color: bool,
    text_line_count: usize,
    bimodality: f64,
    mode_distance: f64,
    midtone_fraction: f64,
    ink_fraction: f64,
    edge_fraction: f64,
) -> bool {
    if significant_picture || significant_color {
        return false;
    }
    let strong_text_or_line_art = text_line_count >= 6
        && bimodality >= 0.78
        && mode_distance >= 80.0
        && midtone_fraction <= 0.18
        && edge_fraction >= ink_fraction * 0.75;
    // At print resolution, a dense page with a very clean two-mode histogram
    // is still a stencil candidate even when the calibration estimates a
    // slightly undersized x-height. This is the common raw-book case where
    // the page is text-only but antialiased paper texture pulls the mode gap
    // just below the general 80-level boundary.
    let dense_text_stencil = text_line_count >= 20
        && bimodality >= 0.76
        && mode_distance >= 72.0
        && midtone_fraction <= 0.12
        && edge_fraction >= ink_fraction * 0.45;
    let flat_dense_text_stencil = text_line_count >= 20
        && bimodality >= 0.70
        && mode_distance >= 60.0
        && midtone_fraction <= 0.05
        && edge_fraction >= ink_fraction * 0.75;
    let dense_dark_page = text_line_count >= 20
        && bimodality >= 0.65
        && mode_distance >= 80.0
        && midtone_fraction <= 0.10
        && edge_fraction >= ink_fraction * 0.45;
    let sparse_dark_page = (1..=5).contains(&text_line_count)
        && bimodality >= 0.50
        && mode_distance >= 90.0
        && midtone_fraction <= 0.10
        && edge_fraction >= ink_fraction * 0.75;
    strong_text_or_line_art
        || dense_text_stencil
        || flat_dense_text_stencil
        || dense_dark_page
        || sparse_dark_page
}

/// A detector-independent line-art/text signal used when a gray drawing's
/// texture mask is empty. It deliberately requires text-like edge density and
/// strong luminance separation, so faint pencil and continuous-tone pages stay
/// on the tonal path. A small, shallow tone island is retained for line-art
/// pages because hatching and flat washes can be classifier-owned evidence
/// without being a photographic plate.
pub(crate) fn is_bimodal_stencil_page(diagnostics: &OutputModeDiagnostics) -> bool {
    if !has_bimodal_stencil_signal(
        diagnostics.significant_picture,
        diagnostics.significant_color,
        diagnostics.text_line_count,
        diagnostics.bimodality,
        diagnostics.mode_distance,
        diagnostics.midtone_fraction,
        diagnostics.ink_fraction,
        diagnostics.edge_fraction,
    ) {
        return false;
    }
    let isolated_line_art_tone = diagnostics.coherent_outside_tonal_region
        && diagnostics.outside_tonal_fraction <= 0.12
        && diagnostics.outside_tonal_largest_component_width_fraction <= 0.50
        && diagnostics.outside_tonal_largest_component_height_fraction <= 0.10;
    diagnostics.outside_tonal_fraction <= 0.06 || isolated_line_art_tone
}

/// A downsampled stencil can look soft, and averaging a hairline into a
/// neighbouring stroke can make a soft scan look crisp. For a text-only
/// stencil candidate use the actual samples if we have them, omitting the
/// scanner frame. A thumbnail alone cannot supply this measurement.
pub(crate) fn native_stencil_edge_ratio(
    source: &GrayImage,
    recommendation: &OutputModeRecommendation,
) -> Option<f64> {
    if recommendation.mode != OutputMode::Bw
        || !is_bimodal_stencil_page(&recommendation.diagnostics)
    {
        return None;
    }
    let tone = luminance_evidence_region(source, blank_interior_bounds(source));
    (tone.ink_fraction > 0.0).then(|| tone.relative_midtone_fraction / tone.ink_fraction)
}

/// Measures antialiased edge samples only around detected text.
///
/// A page-wide ratio confuses gray scanner bars, gutter shadows and tonal
/// pictures with soft glyph edges, which can needlessly demote an otherwise
/// safe B&W or mixed result. The vicinity mask keeps the fidelity veto tied to
/// the content it is meant to protect.
pub(crate) fn text_soft_edge_to_ink_ratio(
    analysis: &GrayImage,
    text_vicinity: &BinaryImage,
    picture_mask: Option<&BinaryImage>,
) -> Option<f64> {
    if analysis.width() == 0
        || analysis.height() == 0
        || analysis.width() != text_vicinity.width()
        || analysis.height() != text_vicinity.height()
        || picture_mask.is_some_and(|mask| {
            mask.width() != analysis.width() || mask.height() != analysis.height()
        })
    {
        return None;
    }
    let luminance = luminance_evidence(analysis);
    let relative_lower = luminance.dark_mean + (luminance.light_mean - luminance.dark_mean) * 0.15;
    let relative_upper = luminance.light_mean - (luminance.light_mean - luminance.dark_mean) * 0.15;
    // Soft tone hugging the page frame is scanner shadow, not glyph
    // antialiasing; it must not push a crisp text page into the
    // low-resolution-text veto. Same 1/20 border zone as content trimming.
    let frame_x = analysis.width().div_ceil(20).max(1);
    let frame_y = analysis.height().div_ceil(20).max(1);
    let mut ink = 0usize;
    let mut soft_edges = 0usize;
    for y in frame_y..analysis.height().saturating_sub(frame_y) {
        for x in frame_x..analysis.width().saturating_sub(frame_x) {
            if !text_vicinity.get(x, y) || picture_mask.is_some_and(|mask| mask.get(x, y)) {
                continue;
            }
            let value = analysis.get(x, y);
            ink += usize::from(value < luminance.otsu_threshold);
            soft_edges += usize::from(
                f64::from(value) >= relative_lower && f64::from(value) <= relative_upper,
            );
        }
    }
    (ink > 0).then(|| soft_edges as f64 / ink as f64)
}

/// Controls which optional binary masks mode selection materializes alongside
/// the recommendation. Scalar `OutputModeDiagnostics` are always computed
/// identically regardless of these flags.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModeMaskRequest {
    pub faint_strokes: bool,
    pub chroma_mask: bool,
}

impl ModeMaskRequest {
    #[cfg(test)]
    pub(crate) const ALL: Self = Self {
        faint_strokes: true,
        chroma_mask: true,
    };
}

/// Also returns the chroma ownership mask the recommendation measured, so a
/// Mixed page owns exactly the color that selected it.
#[cfg(test)]
pub(crate) fn recommend_output_mode_with_tone(
    evidence: PreparedModeEvidence<'_>,
    outside_tone: crate::text_tone::OutsideTonalEvidence,
) -> (
    OutputModeRecommendation,
    [Option<BinaryImage>; 2],
    Option<BinaryImage>,
) {
    recommend_output_mode_with_tone_and_masks(evidence, outside_tone, ModeMaskRequest::ALL)
}

/// Evaluates the recommendation and returns only the masks requested by the caller.
pub(crate) fn recommend_output_mode_with_tone_and_masks(
    evidence: PreparedModeEvidence<'_>,
    outside_tone: crate::text_tone::OutsideTonalEvidence,
    masks: ModeMaskRequest,
) -> (
    OutputModeRecommendation,
    [Option<BinaryImage>; 2],
    Option<BinaryImage>,
) {
    let (mut result, faint_strokes, chroma_mask) =
        recommend_output_mode_and_chroma(evidence, masks);
    result.diagnostics.outside_tonal_fraction = outside_tone.fraction;
    result.diagnostics.outside_tonal_largest_component_fraction =
        outside_tone.largest_component_fraction;
    result
        .diagnostics
        .outside_tonal_largest_component_width_fraction =
        outside_tone.largest_component_width_fraction;
    result
        .diagnostics
        .outside_tonal_largest_component_height_fraction =
        outside_tone.largest_component_height_fraction;
    result.diagnostics.coherent_outside_tonal_region = outside_tone.coherent();
    result.diagnostics.destructive_mode_tonal_veto = outside_tone.vetoes_destructive_mode();

    // Outside tone is diagnostic only; qualified owners alone decide picture mode.
    (result, faint_strokes, chroma_mask)
}

/// Exhaustive total order over `OutputModeDiagnostics` so equal-confidence,
/// equal-area leaves break ties identically regardless of slice order.
fn diagnostics_tie_break_cmp(
    a: &OutputModeDiagnostics,
    b: &OutputModeDiagnostics,
) -> std::cmp::Ordering {
    let OutputModeDiagnostics {
        rule: _,
        fallback_used: _,
        analysis_width: _,
        analysis_height: _,
        otsu_threshold: _,
        dark_mean: _,
        light_mean: _,
        midtone_lower: _,
        midtone_upper: _,
        p01: _,
        p50: _,
        p99: _,
        bimodality: _,
        midtone_fraction: _,
        relative_midtone_fraction: _,
        mode_distance: _,
        ink_fraction: _,
        edge_fraction: _,
        robust_luminance_range: _,
        colored_fraction: _,
        largest_color_component_pixels: _,
        mean_saturation: _,
        picture_fraction: _,
        text_line_count: _,
        significant_color: _,
        significant_picture: _,
        picture_gate_margin: _,
        tonal_midtone_gate_margin: _,
        strong_bimodality_gate_margin: _,
        confident_text_bimodality_margin: _,
        confident_text_mode_distance_margin: _,
        confident_text_midtone_margin: _,
        dense_text_line_margin: _,
        dense_text_bimodality_margin: _,
        dense_text_mode_distance_margin: _,
        dense_text_midtone_margin: _,
        outside_tonal_fraction: _,
        outside_tonal_largest_component_fraction: _,
        outside_tonal_largest_component_width_fraction: _,
        outside_tonal_largest_component_height_fraction: _,
        coherent_outside_tonal_region: _,
        destructive_mode_tonal_veto: _,
        protected_text_block_count: _,
        protected_text_block_picture_overlap_pixels: _,
        protected_text_block_picture_overlap_fraction: _,
        mixed_ownership_independent_picture_evidence: _,
        mixed_ownership_veto: _,
        source_dpi: _,
        analysis_dpi: _,
        calibrated_source_stroke_width_px: _,
        calibrated_source_x_height_px: _,
        soft_edge_to_ink_ratio: _,
        bilevel_fidelity_veto: _,
    } = a;
    let key = |d: &OutputModeDiagnostics| {
        (
            (
                d.rule as u8,
                d.fallback_used,
                d.analysis_width,
                d.analysis_height,
                d.otsu_threshold,
                d.largest_color_component_pixels,
                d.text_line_count,
                d.significant_color,
            ),
            (
                d.significant_picture,
                d.coherent_outside_tonal_region,
                d.destructive_mode_tonal_veto,
                d.protected_text_block_count,
                d.protected_text_block_picture_overlap_pixels,
                d.mixed_ownership_independent_picture_evidence,
                d.mixed_ownership_veto,
                d.bilevel_fidelity_veto,
            ),
        )
    };
    let floats = |d: &OutputModeDiagnostics| {
        [
            d.dark_mean,
            d.light_mean,
            d.midtone_lower,
            d.midtone_upper,
            d.p01,
            d.p50,
            d.p99,
            d.bimodality,
            d.midtone_fraction,
            d.relative_midtone_fraction,
            d.mode_distance,
            d.ink_fraction,
            d.edge_fraction,
            d.robust_luminance_range,
            d.colored_fraction,
            d.mean_saturation,
            d.picture_fraction,
            d.picture_gate_margin,
            d.tonal_midtone_gate_margin,
            d.strong_bimodality_gate_margin,
            d.confident_text_bimodality_margin,
            d.confident_text_mode_distance_margin,
            d.confident_text_midtone_margin,
            d.dense_text_line_margin,
            d.dense_text_bimodality_margin,
            d.dense_text_mode_distance_margin,
            d.dense_text_midtone_margin,
            d.outside_tonal_fraction,
            d.outside_tonal_largest_component_fraction,
            d.outside_tonal_largest_component_width_fraction,
            d.outside_tonal_largest_component_height_fraction,
            d.protected_text_block_picture_overlap_fraction,
            d.source_dpi,
            d.analysis_dpi,
            d.calibrated_source_stroke_width_px,
            d.calibrated_source_x_height_px,
            d.soft_edge_to_ink_ratio,
        ]
    };
    key(a).cmp(&key(b)).then_with(|| {
        floats(a)
            .into_iter()
            .zip(floats(b))
            .map(|(x, y)| x.total_cmp(&y))
            .find(|ord| *ord != std::cmp::Ordering::Equal)
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Joins per-leaf Auto recommendations into one page recommendation.
/// Blank leaves yield to non-blank leaves; B&W yields to any tonal or color
/// mode; conflicting non-B&W modes widen to Color when any voter carries
/// color and Grayscale otherwise. Diagnostics come from the strongest leaf
/// that chose the joined mode, or the strongest leaf when none did, so the
/// result does not depend on leaf order.
pub(crate) fn join_leaf_recommendations(
    leaves: &[OutputModeRecommendation],
) -> Option<OutputModeRecommendation> {
    let blank =
        |leaf: &OutputModeRecommendation| leaf.reason == OutputModeRecommendationReason::Blank;
    let all_blank = leaves.iter().all(blank);
    let voters: Vec<_> = leaves
        .iter()
        .filter(|leaf| all_blank || !blank(leaf))
        .collect();
    let colored = voters
        .iter()
        .any(|leaf| leaf.mode == OutputMode::Color || leaf.diagnostics.significant_color);
    let mode = voters
        .iter()
        .map(|leaf| leaf.mode)
        .reduce(|joined, mode| match (joined, mode) {
            (OutputMode::Bw, other) | (other, OutputMode::Bw) => other,
            (joined, mode) if joined == mode => joined,
            _ if colored => OutputMode::Color,
            _ => OutputMode::Grayscale,
        })?;
    let strongest = |a: &&&OutputModeRecommendation, b: &&&OutputModeRecommendation| {
        let a_area = a.diagnostics.analysis_width * a.diagnostics.analysis_height;
        let b_area = b.diagnostics.analysis_width * b.diagnostics.analysis_height;
        a.confidence
            .total_cmp(&b.confidence)
            .then(a_area.cmp(&b_area))
            .then_with(|| (a.reason as u8).cmp(&(b.reason as u8)))
            .then_with(|| {
                a.prefer_soft_alpha_foreground
                    .cmp(&b.prefer_soft_alpha_foreground)
            })
            .then_with(|| diagnostics_tie_break_cmp(&a.diagnostics, &b.diagnostics))
    };
    let source = voters
        .iter()
        .filter(|leaf| leaf.mode == mode)
        .max_by(strongest)
        .or_else(|| voters.iter().max_by(strongest))?;
    let reason = if source.mode == mode {
        source.reason
    } else if mode == OutputMode::Color {
        OutputModeRecommendationReason::ColorChroma
    } else {
        OutputModeRecommendationReason::UncertainTonal
    };
    Some(OutputModeRecommendation {
        mode,
        confidence: voters
            .iter()
            .map(|leaf| leaf.confidence)
            .fold(f64::INFINITY, f64::min),
        reason,
        ..**source
    })
}

/// Preserves protected text's continuous representation when a candidate
/// picture enclosure mostly covers that text without independent picture tone.
/// The existing analysis-resolution blocks retain this contradiction after
/// picture qualification revokes the enclosure, so it also protects ink when
/// Auto subsequently recommends B&W. Explicit user modes remain unchanged.
pub(crate) fn veto_contradictory_mixed_ownership(
    mut recommendation: OutputModeRecommendation,
    auto_mode: bool,
    protected_blocks: &[ContentBlockEvidence],
    independent_picture_evidence: bool,
) -> OutputModeRecommendation {
    let mut protected_text_block_count = 0usize;
    let mut largest_overlap_pixels = 0usize;
    let mut largest_overlap_fraction = 0.0f64;
    let mut contradiction = false;

    for block in protected_blocks {
        // Content diagnostics already filter these blocks through the
        // calibrated protection policy. Restrict the summary to blocks that
        // carry text-like evidence so a picture-only block cannot veto its
        // own Mixed recommendation.
        if !(block.text_evidence || block.heading_evidence || block.grayscale_evidence) {
            continue;
        }
        let block_area = block.bounds.width_px.saturating_mul(block.bounds.height_px);
        if block_area == 0 {
            continue;
        }
        let overlap_fraction = block.picture_mask_overlap_pixels as f64 / block_area as f64;
        protected_text_block_count += 1;
        largest_overlap_pixels = largest_overlap_pixels.max(block.picture_mask_overlap_pixels);
        largest_overlap_fraction = largest_overlap_fraction.max(overlap_fraction);
        contradiction |= block.picture_mask_overlap_pixels >= MIN_MIXED_OWNERSHIP_OVERLAP_PIXELS
            && overlap_fraction >= MIN_MIXED_OWNERSHIP_OVERLAP_FRACTION;
    }

    recommendation.diagnostics.protected_text_block_count = protected_text_block_count;
    recommendation
        .diagnostics
        .protected_text_block_picture_overlap_pixels = largest_overlap_pixels;
    recommendation
        .diagnostics
        .protected_text_block_picture_overlap_fraction = largest_overlap_fraction.clamp(0.0, 1.0);
    recommendation
        .diagnostics
        .mixed_ownership_independent_picture_evidence = independent_picture_evidence;

    let veto = auto_mode && contradiction && !independent_picture_evidence;
    recommendation.diagnostics.mixed_ownership_veto = veto;
    if veto {
        let preserves_color = recommendation.diagnostics.significant_color;
        recommendation.mode = if preserves_color {
            OutputMode::Color
        } else {
            OutputMode::Grayscale
        };
        recommendation.confidence = recommendation.confidence.min(0.82);
        recommendation.reason = if preserves_color {
            OutputModeRecommendationReason::ColorChroma
        } else {
            OutputModeRecommendationReason::UncertainTonal
        };
        recommendation.diagnostics.rule = OutputModeRule::MixedOwnershipVeto;
        recommendation.diagnostics.fallback_used = true;
    }
    recommendation
}

/// A broad coherent field can veto destructive B&W, but it is not by itself
/// a picture owner. Keep the same bounded-area qualification used by the
/// stencil path so a photographed page background or cloth does not exempt a
/// contradictory Mixed recommendation.
pub(crate) fn qualifies_independent_outside_tone(
    outside_tone: crate::text_tone::OutsideTonalEvidence,
) -> bool {
    outside_tone.coherent() && outside_tone.fraction <= MAX_INDEPENDENT_OUTSIDE_TONE_FRACTION
}

pub(crate) use crate::faint_core::faint_stroke_masks;

#[cfg(test)]
pub(crate) fn recommend_output_mode(
    evidence: PreparedModeEvidence<'_>,
) -> (OutputModeRecommendation, [Option<BinaryImage>; 2]) {
    let (recommendation, faint_strokes, _) =
        recommend_output_mode_and_chroma(evidence, ModeMaskRequest::ALL);
    (recommendation, faint_strokes)
}

/// A large photograph beside text can be separated cleanly. Independent
/// color outside the vetted plates can instead be the substrate of a table
/// or illustration, whose pale rows would be lost between saturated pixels.
/// Keep the in-sheet denominator used for the chroma census.
pub(crate) fn color_dominates_outside_pictures(
    colored_fraction: f64,
    chroma: Option<&BinaryImage>,
    pictures: &BinaryImage,
) -> bool {
    colored_fraction >= COLOR_DOMINANT_FRACTION_FLOOR
        && chroma.is_some_and(|color| {
            let outside = color.subtract(pictures).count_black();
            colored_fraction * outside as f64
                >= COLOR_DOMINANT_FRACTION_FLOOR * color.count_black() as f64
        })
}

/// Auto's mode and preserved/rejected shallow masks share a census and tonal hysteresis.
fn recommend_output_mode_and_chroma(
    evidence: PreparedModeEvidence<'_>,
    masks: ModeMaskRequest,
) -> (
    OutputModeRecommendation,
    [Option<BinaryImage>; 2],
    Option<BinaryImage>,
) {
    let luminance = if evidence.source_effectively_blank {
        luminance_evidence_region(evidence.analysis, blank_interior_bounds(evidence.analysis))
    } else {
        luminance_evidence(evidence.analysis)
    };
    let flattened_luminance = std::cell::LazyCell::new(|| {
        if std::ptr::eq(evidence.flattened, evidence.analysis) {
            luminance
        } else {
            luminance_evidence(evidence.flattened)
        }
    });
    let chroma_text_lines = if evidence.source_effectively_blank {
        0
    } else {
        evidence.text_line_count
    };
    let (chroma, chroma_mask) =
        chroma_evidence_and_mask(evidence.analysis, evidence.analysis_rgb, chroma_text_lines);
    let picture_fraction = if evidence.source_effectively_blank {
        0.0
    } else {
        let pixel_count = evidence
            .analysis
            .width()
            .saturating_mul(evidence.analysis.height())
            .max(1);
        // `picture_mask` is the vetted semantic owner. Qualification happens once
        // in picture.rs before this function; re-filtering here was the source of
        // the old non-monotonic state where diagnostics saw tone but mode selection
        // reduced pictureFraction to zero.
        let picture_pixels = evidence.picture_mask.count_black();
        picture_pixels as f64 / pixel_count as f64
    };
    let significant_color = has_significant_chroma(chroma);
    let significant_picture = picture_fraction >= picture_noise_floor(evidence);
    let dense_text_bimodality_floor = DENSE_TEXT_BIMODALITY + BIMODALITY_HYSTERESIS;
    let dense_text_mode_distance_floor = DENSE_TEXT_MODE_DISTANCE + LUMINANCE_DISTANCE_HYSTERESIS;
    let dense_text_midtone_ceiling = DENSE_TEXT_MAX_MIDTONE_FRACTION - MIDTONE_HYSTERESIS;
    let (mode, confidence, reason, rule) = (|| {
        // The raw analysis plane owns blankness before normalization and
        // segmentation. Auto consumes that verdict without reinterpreting rails.
        if evidence.source_effectively_blank {
            let range_margin = (1.0
                - luminance.robust_luminance_range / BLANK_MAX_ROBUST_LUMINANCE_RANGE)
                .clamp(0.0, 1.0);
            let edge_margin =
                (1.0 - luminance.edge_fraction / BLANK_MAX_EDGE_FRACTION).clamp(0.0, 1.0);
            return (
                OutputMode::Bw,
                (0.8 + 0.08 * range_margin + 0.08 * edge_margin).clamp(0.0, 1.0),
                OutputModeRecommendationReason::Blank,
                OutputModeRule::Blank,
            );
        }

        let picture_floor = picture_noise_floor(evidence);
        let has_text = evidence.text_line_count >= MIN_TEXT_LINES;
        let picture_margin = (picture_fraction / PICTURE_BALANCE_FRACTION).clamp(0.0, 1.0);
        let text_margin = (evidence.text_line_count as f64 / 8.0).clamp(0.0, 1.0);
        let tonal_margin = (luminance.midtone_fraction / TONAL_MIDTONE_FRACTION).clamp(0.0, 1.0);
        let weak_bimodality = ((STRONG_BIMODALITY - luminance.bimodality) / 0.35).clamp(0.0, 1.0);

        // Paper tint is not a picture owner. It can make a camera page look
        // "color text with pictures" even when the vetted picture mask is empty.
        // Mixed has a bilevel foreground, so allowing that branch without an
        // actual tone owner silently turns the whole page into destructive B&W.
        // A real detector-owned picture still qualifies through
        // `significant_picture`; unowned chroma falls through to Color and keeps
        // the camera evidence instead of inventing a Mixed layer.
        let tinted_text_with_picture_owner = evidence.picture_tone_evidence
            && chroma.paper_tint >= 8.0
            && luminance.ink_fraction <= COLOR_TEXT_MAX_INK_FRACTION;
        let dominant_color = (chroma.colored_fraction >= COLOR_DOMINANT_FRACTION_FLOOR
            && evidence.text_line_count <= COLOR_DOMINANT_MAX_TEXT_LINES)
            || color_dominates_outside_pictures(
                chroma.colored_fraction,
                chroma_mask.as_ref(),
                evidence.picture_mask,
            );
        if significant_color
            && (significant_picture || tinted_text_with_picture_owner)
            && has_text
            && !dominant_color
        {
            return (
                OutputMode::Mixed,
                (0.72 + 0.16 * picture_margin + 0.12 * text_margin).clamp(0.0, 1.0),
                OutputModeRecommendationReason::TextWithPictures,
                OutputModeRule::ColorTextWithPictures,
            );
        }

        if significant_color {
            let fraction_margin = ((chroma.colored_fraction + COLOR_PIXEL_FRACTION_HYSTERESIS)
                / COLOR_PIXEL_FRACTION_FLOOR)
                .clamp(0.0, 1.0);
            let component_margin = (chroma
                .largest_component_pixels
                .saturating_add(CHROMA_COMPONENT_HYSTERESIS_PIXELS)
                as f64
                / SIGNIFICANT_CHROMA_COMPONENT_PIXELS as f64)
                .clamp(0.0, 1.0);
            let saturation_margin =
                (chroma.mean_saturation / (CHROMA_SATURATION_FLOOR * 3.0)).clamp(0.0, 1.0);
            return (
                OutputMode::Color,
                (0.68
                    + 0.12 * fraction_margin
                    + 0.12 * component_margin
                    + 0.08 * saturation_margin)
                    .clamp(0.0, 1.0),
                OutputModeRecommendationReason::ColorChroma,
                OutputModeRule::Color,
            );
        }

        // A sheet the picture detector mostly owns is one photograph, not a
        // text page with an illustration: whatever the line detector found
        // inside it is the photograph's own periodic structure, and a Mixed
        // manifest would publish a worthless stencil over it. Real
        // text-with-picture pages in the calibrated book measure picture
        // fractions of 0.1-0.45, while a full-bleed tonal sheet measures 0.59
        // even when only its darker half seeds zones.
        if significant_picture && has_text && picture_fraction < 0.55 {
            return (
                OutputMode::Mixed,
                (0.68 + 0.18 * picture_margin + 0.14 * text_margin).clamp(0.0, 1.0),
                OutputModeRecommendationReason::TextWithPictures,
                OutputModeRule::TextWithPictures,
            );
        }

        if significant_picture {
            return (
                OutputMode::Grayscale,
                (0.66 + 0.16 * picture_margin + 0.1 * tonal_margin + 0.08 * weak_bimodality)
                    .clamp(0.0, 1.0),
                OutputModeRecommendationReason::ContinuousTone,
                OutputModeRule::Picture,
            );
        }

        // A few glyphs or a crease occupy far below one percent of a page. On
        // flat paper, absolute luminance is irrelevant: the dark Otsu class,
        // separation from the dominant paper tone, and thin edge structure
        // are the useful evidence. Route that case to binary before the broad
        // midtone fallback interprets a gray sheet as continuous-tone content.
        let sparse_ink_fraction = (MIN_SPARSE_TEXT_INK_FRACTION..=MAX_SPARSE_TEXT_INK_FRACTION)
            .contains(&luminance.ink_fraction);
        let few_line_ink_fraction = (1..=FLAT_FEW_LINE_TEXT_MAX_LINES)
            .contains(&evidence.text_line_count)
            && (MAX_SPARSE_TEXT_INK_FRACTION..=FLAT_FEW_LINE_TEXT_MAX_INK_FRACTION)
                .contains(&luminance.ink_fraction);
        let sparse_text_on_flat_paper = picture_fraction + PICTURE_HYSTERESIS < picture_floor
            && luminance.robust_luminance_range <= BLANK_MAX_ROBUST_LUMINANCE_RANGE
            && ((sparse_ink_fraction && luminance.mode_distance >= MIN_SPARSE_TEXT_MODE_DISTANCE)
                || (few_line_ink_fraction
                    && luminance.mode_distance >= FLAT_FEW_LINE_TEXT_MIN_MODE_DISTANCE))
            && luminance.edge_fraction >= luminance.ink_fraction * MIN_TEXT_EDGE_TO_INK_RATIO;
        if sparse_text_on_flat_paper {
            let separation_margin =
                ((luminance.mode_distance - MIN_SPARSE_TEXT_MODE_DISTANCE) / 96.0).clamp(0.0, 1.0);
            let edge_margin = (luminance.edge_fraction
                / luminance.ink_fraction.max(MIN_SPARSE_TEXT_INK_FRACTION))
            .clamp(0.0, 1.0);
            return (
                OutputMode::Bw,
                (0.66 + 0.16 * separation_margin + 0.08 * edge_margin).clamp(0.0, 0.9),
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::SparseText,
            );
        }

        // A classifier can miss a large line drawing when its gray wash is too
        // broad for the texture picture mask. Strongly separated, edge-dense
        // pages with no independent picture or color ownership are still
        // bimodal text/line-art pages, not uncertain full-page photographs. Keep
        // them on the 1-bit path so a fresh raster actually earns the compact
        // representation promised by Auto.
        let bimodal_stencil_page = has_bimodal_stencil_signal(
            significant_picture,
            significant_color,
            evidence.text_line_count,
            luminance.bimodality,
            luminance.mode_distance,
            luminance.midtone_fraction,
            luminance.ink_fraction,
            luminance.edge_fraction,
        );
        if bimodal_stencil_page {
            return (
                OutputMode::Bw,
                (0.76
                    + 0.08 * ((luminance.bimodality - 0.78) / 0.12).clamp(0.0, 1.0)
                    + 0.08 * ((luminance.mode_distance - 80.0) / 80.0).clamp(0.0, 1.0)
                    + 0.08
                        * (luminance.edge_fraction
                            / luminance.ink_fraction.max(MIN_TEXT_INK_FRACTION))
                        .clamp(0.0, 1.0))
                .clamp(0.0, 0.92),
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::DenseText,
            );
        }

        if luminance.midtone_fraction >= TONAL_MIDTONE_FRACTION
            && luminance.bimodality < STRONG_BIMODALITY
        {
            return (
                OutputMode::Grayscale,
                (0.64 + 0.22 * tonal_margin + 0.14 * weak_bimodality).clamp(0.0, 1.0),
                OutputModeRecommendationReason::ContinuousTone,
                OutputModeRule::ContinuousTone,
            );
        }

        let confident_text = has_text
            && picture_fraction + PICTURE_HYSTERESIS < picture_floor
            && luminance.bimodality >= STRONG_BIMODALITY + BIMODALITY_HYSTERESIS
            && luminance.mode_distance
                >= MIN_LUMINANCE_MODE_DISTANCE + LUMINANCE_DISTANCE_HYSTERESIS
            && luminance.midtone_fraction <= MAX_BW_MIDTONE_FRACTION - MIDTONE_HYSTERESIS;
        if confident_text {
            let bimodal_margin =
                ((luminance.bimodality - STRONG_BIMODALITY - BIMODALITY_HYSTERESIS) / 0.15)
                    .clamp(0.0, 1.0);
            let separation_margin = ((luminance.mode_distance
                - MIN_LUMINANCE_MODE_DISTANCE
                - LUMINANCE_DISTANCE_HYSTERESIS)
                / 100.0)
                .clamp(0.0, 1.0);
            let tonal_margin = ((MAX_BW_MIDTONE_FRACTION - luminance.midtone_fraction)
                / MAX_BW_MIDTONE_FRACTION)
                .clamp(0.0, 1.0);
            let text_margin = (evidence.text_line_count as f64 / 10.0).clamp(0.0, 1.0);
            return (
                OutputMode::Bw,
                (0.72
                    + 0.08 * bimodal_margin
                    + 0.08 * separation_margin
                    + 0.06 * tonal_margin
                    + 0.06 * text_margin)
                    .clamp(0.0, 1.0),
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::ConfidentText,
            );
        }

        // Bleed-through and paper texture widen the background mode and depress
        // Otsu bimodality even when a page still has two well-separated luminance
        // classes. Dense line structure can safely offset that weaker histogram
        // score only when the remaining text evidence is emphatically binary.
        let dense_text_relative_separation =
            luminance.mode_distance / luminance.robust_luminance_range.max(1.0);
        let dense_text_separated = luminance.mode_distance >= dense_text_mode_distance_floor
            || (luminance.mode_distance >= DENSE_TEXT_RELATIVE_MIN_MODE_DISTANCE
                && luminance.robust_luminance_range <= DENSE_TEXT_RELATIVE_MAX_LUMINANCE_RANGE
                && dense_text_relative_separation >= DENSE_TEXT_RELATIVE_MIN_SEPARATION);
        let very_dense_text = evidence.text_line_count >= VERY_DENSE_TEXT_MIN_LINES
            && luminance.bimodality >= VERY_DENSE_TEXT_MIN_BIMODALITY
            && luminance.mode_distance >= VERY_DENSE_TEXT_MIN_MODE_DISTANCE
            && luminance.midtone_fraction <= VERY_DENSE_TEXT_MAX_MIDTONE_FRACTION;
        let dense_text = picture_fraction + PICTURE_HYSTERESIS < picture_floor
            && ((evidence.text_line_count >= DENSE_TEXT_MIN_LINES
                && luminance.bimodality >= dense_text_bimodality_floor
                && dense_text_separated
                && luminance.midtone_fraction <= dense_text_midtone_ceiling)
                || very_dense_text)
            && luminance.ink_fraction >= MIN_TEXT_INK_FRACTION
            && luminance.edge_fraction >= luminance.ink_fraction * MIN_TEXT_EDGE_TO_INK_RATIO;
        if dense_text {
            let bimodal_margin =
                ((luminance.bimodality - dense_text_bimodality_floor) / 0.08).clamp(0.0, 1.0);
            let separation_margin = if luminance.mode_distance >= dense_text_mode_distance_floor {
                ((luminance.mode_distance - dense_text_mode_distance_floor) / 100.0).clamp(0.0, 1.0)
            } else {
                ((dense_text_relative_separation - DENSE_TEXT_RELATIVE_MIN_SEPARATION) / 0.4)
                    .clamp(0.0, 1.0)
            };
            let tonal_margin = ((dense_text_midtone_ceiling - luminance.midtone_fraction)
                / dense_text_midtone_ceiling)
                .clamp(0.0, 1.0);
            let text_margin = (evidence.text_line_count as f64 / 20.0).clamp(0.0, 1.0);
            return (
                OutputMode::Bw,
                (0.64
                    + 0.06 * bimodal_margin
                    + 0.06 * separation_margin
                    + 0.05 * tonal_margin
                    + 0.05 * text_margin)
                    .clamp(0.0, 0.8),
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::DenseText,
            );
        }

        // Dense or tightly spaced text can collapse to one provisional line. Keep the
        // normal two-line safety gate and admit that case only with emphatically
        // binary, text-like luminance evidence. Apply the same cross-path hysteresis
        // margins as the normal B&W gate.
        let single_line_bimodality_floor = STRONG_SINGLE_LINE_BIMODALITY + BIMODALITY_HYSTERESIS;
        let single_line_mode_distance_floor =
            STRONG_SINGLE_LINE_MODE_DISTANCE + LUMINANCE_DISTANCE_HYSTERESIS;
        let single_line_midtone_ceiling =
            STRONG_SINGLE_LINE_MAX_MIDTONE_FRACTION - MIDTONE_HYSTERESIS;
        let strong_single_line_text = evidence.text_line_count == 1
            && picture_fraction + PICTURE_HYSTERESIS < picture_floor
            && luminance.bimodality >= single_line_bimodality_floor
            && luminance.mode_distance >= single_line_mode_distance_floor
            && luminance.midtone_fraction <= single_line_midtone_ceiling
            && luminance.ink_fraction >= MIN_TEXT_INK_FRACTION
            && luminance.edge_fraction >= luminance.ink_fraction * MIN_TEXT_EDGE_TO_INK_RATIO;
        if strong_single_line_text {
            let bimodal_margin =
                ((luminance.bimodality - single_line_bimodality_floor) / 0.1).clamp(0.0, 1.0);
            let separation_margin = ((luminance.mode_distance - single_line_mode_distance_floor)
                / 100.0)
                .clamp(0.0, 1.0);
            let tonal_margin = ((single_line_midtone_ceiling - luminance.midtone_fraction)
                / single_line_midtone_ceiling)
                .clamp(0.0, 1.0);
            return (
                OutputMode::Bw,
                (0.62 + 0.03 * bimodal_margin + 0.03 * separation_margin + 0.02 * tonal_margin)
                    .clamp(0.0, 0.7),
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::StrongSingleLineText,
            );
        }

        // A text-bearing page reaching this point was cleared of picture, color
        // and broad-midtone ownership; only its histogram margins were too weak
        // for the confident gates. When the ink itself is emphatically dark
        // (full mode separation), that weakness comes from texture the cleanup
        // exists to remove — map hatching, verso show-through — and a full-page
        // continuous-tone fallback would republish it at 30-60x the encoded
        // size. Faint media (pencil, low-contrast reproduction) keeps the
        // grayscale fallback: its mode separation is genuinely small and
        // thresholding would destroy the marks.
        //
        // Shading hides that separation on a sparse page: a gutter shadow or a
        // darker fore-edge outweighs a few lines of ink and takes the dark Otsu
        // class, so the separation is measured again once the paper is flattened.
        // Midtones stay measured on the raw page, where tone is not yet removed.
        if has_text
            && luminance
                .mode_distance
                .max(flattened_luminance.mode_distance)
                >= MIN_LUMINANCE_MODE_DISTANCE
            && luminance.midtone_fraction <= MAX_BW_MIDTONE_FRACTION
        {
            return (
                OutputMode::Bw,
                0.58,
                OutputModeRecommendationReason::BimodalText,
                OutputModeRule::DenseText,
            );
        }
        (
            OutputMode::Grayscale,
            (0.52
                + 0.18 * tonal_margin
                + 0.1
                    * ((MIN_LUMINANCE_MODE_DISTANCE - luminance.mode_distance)
                        / MIN_LUMINANCE_MODE_DISTANCE)
                        .clamp(0.0, 1.0))
            .clamp(0.0, 1.0),
            OutputModeRecommendationReason::UncertainTonal,
            OutputModeRule::UncertainFallback,
        )
    })();
    let faint_strokes = if masks.faint_strokes
        && mode == OutputMode::Bw
        && reason != OutputModeRecommendationReason::Blank
    {
        faint_stroke_masks(evidence.flattened, *flattened_luminance)
    } else {
        [None, None]
    };
    let recommendation = OutputModeRecommendation {
        mode,
        confidence,
        reason,
        prefer_soft_alpha_foreground: false,
        diagnostics: OutputModeDiagnostics {
            rule,
            fallback_used: rule == OutputModeRule::UncertainFallback,
            analysis_width: evidence.analysis.width(),
            analysis_height: evidence.analysis.height(),
            otsu_threshold: luminance.otsu_threshold,
            dark_mean: luminance.dark_mean,
            light_mean: luminance.light_mean,
            midtone_lower: luminance.midtone_lower,
            midtone_upper: luminance.midtone_upper,
            p01: luminance.p01,
            p50: luminance.p50,
            p99: luminance.p99,
            bimodality: luminance.bimodality,
            midtone_fraction: luminance.midtone_fraction,
            relative_midtone_fraction: luminance.relative_midtone_fraction,
            mode_distance: luminance.mode_distance,
            ink_fraction: luminance.ink_fraction,
            edge_fraction: luminance.edge_fraction,
            robust_luminance_range: luminance.robust_luminance_range,
            colored_fraction: chroma.colored_fraction,
            largest_color_component_pixels: chroma.largest_component_pixels,
            mean_saturation: chroma.mean_saturation,
            picture_fraction,
            text_line_count: evidence.text_line_count,
            significant_color,
            significant_picture,
            picture_gate_margin: picture_fraction - picture_noise_floor(evidence),
            tonal_midtone_gate_margin: luminance.midtone_fraction - TONAL_MIDTONE_FRACTION,
            strong_bimodality_gate_margin: luminance.bimodality - STRONG_BIMODALITY,
            confident_text_bimodality_margin: luminance.bimodality
                - (STRONG_BIMODALITY + BIMODALITY_HYSTERESIS),
            confident_text_mode_distance_margin: luminance.mode_distance
                - (MIN_LUMINANCE_MODE_DISTANCE + LUMINANCE_DISTANCE_HYSTERESIS),
            confident_text_midtone_margin: (MAX_BW_MIDTONE_FRACTION - MIDTONE_HYSTERESIS)
                - luminance.midtone_fraction,
            dense_text_line_margin: evidence.text_line_count as f64 - DENSE_TEXT_MIN_LINES as f64,
            dense_text_bimodality_margin: luminance.bimodality - dense_text_bimodality_floor,
            dense_text_mode_distance_margin: luminance.mode_distance
                - dense_text_mode_distance_floor,
            dense_text_midtone_margin: dense_text_midtone_ceiling - luminance.midtone_fraction,
            outside_tonal_fraction: 0.0,
            outside_tonal_largest_component_fraction: 0.0,
            outside_tonal_largest_component_width_fraction: 0.0,
            outside_tonal_largest_component_height_fraction: 0.0,
            coherent_outside_tonal_region: false,
            destructive_mode_tonal_veto: false,
            protected_text_block_count: 0,
            protected_text_block_picture_overlap_pixels: 0,
            protected_text_block_picture_overlap_fraction: 0.0,
            mixed_ownership_independent_picture_evidence: false,
            mixed_ownership_veto: false,
            source_dpi: 0.0,
            analysis_dpi: 0.0,
            calibrated_source_stroke_width_px: 0.0,
            calibrated_source_x_height_px: 0.0,
            soft_edge_to_ink_ratio: 0.0,
            bilevel_fidelity_veto: false,
        },
    };
    (
        recommendation,
        faint_strokes,
        chroma_mask.filter(|_| masks.chroma_mask),
    )
}

/// Returns whether a bounded raw scan contains no meaningful luminance or
/// chroma evidence. Callers must evaluate this before illumination
/// normalization so preview- and source-resolution renders share one decision.
pub(crate) fn is_blank_scan_candidate(
    analysis: &GrayImage,
    analysis_rgb: Option<&RgbImage>,
) -> bool {
    // A leaf carries the scanner rail and the spread's fold shadow in its own
    // edge band. Those are sheet artifacts, not page content, and their
    // luminance spread was enough to deny a blank verso its clean white page:
    // the verso then kept whatever streak the crop locked onto. Tone evidence
    // is therefore read from the interior. Glyph structure and chroma still
    // answer for the whole leaf, so a marginal note or an edge-hugging stamp
    // keeps vetoing the verdict — the page must never be erased because its
    // only content sits near the edge.
    let interior = blank_interior_bounds(analysis);
    is_blank_luminance_region(analysis, interior)
        && !has_pale_tonal_structure_in_region(analysis, interior)
        && !has_coherent_edge_structure(analysis)
        && !has_significant_chroma(chroma_evidence(analysis, analysis_rgb, 0))
}

/// Evaluates `is_blank_luminance(luminance_evidence_region(image, region))` with
/// an early exit on `robust_luminance_range` before scanning per-pixel edges.
fn is_blank_luminance_region(
    image: &GrayImage,
    (left, top, right, bottom): (usize, usize, usize, usize),
) -> bool {
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    for y in top..bottom {
        let slice = &image.row(y)[left..right];
        let chunks = slice.chunks_exact(8);
        let remainder = chunks.remainder();
        for chunk in chunks {
            let i0 = chunk[0] as usize;
            let i1 = chunk[1] as usize;
            let i2 = chunk[2] as usize;
            let i3 = chunk[3] as usize;
            h0[i0] = h0[i0].wrapping_add(1);
            h1[i1] = h1[i1].wrapping_add(1);
            h2[i2] = h2[i2].wrapping_add(1);
            h3[i3] = h3[i3].wrapping_add(1);
            let i4 = chunk[4] as usize;
            let i5 = chunk[5] as usize;
            let i6 = chunk[6] as usize;
            let i7 = chunk[7] as usize;
            h0[i4] = h0[i4].wrapping_add(1);
            h1[i5] = h1[i5].wrapping_add(1);
            h2[i6] = h2[i6].wrapping_add(1);
            h3[i7] = h3[i7].wrapping_add(1);
        }
        for &value in remainder {
            let idx = value as usize;
            h0[idx] = h0[idx].wrapping_add(1);
        }
    }
    let mut histogram = [0u64; 256];
    for i in 0..256 {
        histogram[i] = u64::from(h0[i]) + u64::from(h1[i]) + u64::from(h2[i]) + u64::from(h3[i]);
    }
    let total = histogram.iter().sum::<u64>().max(1);
    let robust_luminance_range = luminance_histogram_percentile(&histogram, total, 0.99)
        - luminance_histogram_percentile(&histogram, total, 0.01);
    if robust_luminance_range > BLANK_MAX_ROBUST_LUMINANCE_RANGE {
        return false;
    }
    let mut strong_edges = 0usize;
    let region_width = right.saturating_sub(left);
    let region_height = bottom.saturating_sub(top);
    let edge_comparisons = if region_width == 0 || region_height == 0 {
        0
    } else {
        region_height
            .saturating_mul(region_width.saturating_sub(1))
            .saturating_add(region_height.saturating_sub(1).saturating_mul(region_width))
    };
    if region_width > 0 && region_height > 0 {
        for y in top..bottom {
            let row = &image.row(y)[left..right];
            if region_width > 1 {
                strong_edges += count_strong_diffs(&row[1..], &row[..region_width - 1]);
            }
            if y > top {
                let prev = &image.row(y - 1)[left..right];
                strong_edges += count_strong_diffs(row, prev);
            }
        }
    }
    let edge_fraction = strong_edges as f64 / edge_comparisons.max(1) as f64;
    edge_fraction <= BLANK_MAX_EDGE_FRACTION
}

fn blank_interior_bounds(analysis: &GrayImage) -> (usize, usize, usize, usize) {
    let inset_x = (analysis.width() as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;
    let inset_y = (analysis.height() as f64 * BLANK_EDGE_BAND_FRACTION).round() as usize;
    let width = analysis.width().saturating_sub(inset_x * 2);
    let height = analysis.height().saturating_sub(inset_y * 2);
    if width == 0 || height == 0 {
        return (0, 0, analysis.width(), analysis.height());
    }
    (inset_x, inset_y, inset_x + width, inset_y + height)
}

pub(crate) fn has_pale_tonal_structure(image: &GrayImage) -> bool {
    has_pale_tonal_structure_in_region(image, blank_interior_bounds(image))
}

fn has_pale_tonal_structure_in_region(
    image: &GrayImage,
    (region_left, region_top, region_right, region_bottom): (usize, usize, usize, usize),
) -> bool {
    let width = region_right.saturating_sub(region_left);
    let height = region_bottom.saturating_sub(region_top);
    let grid_width = width.min(PALE_TONE_GRID_SIZE);
    let grid_height = height.min(PALE_TONE_GRID_SIZE);
    if grid_width < 8 || grid_height < 8 {
        return false;
    }

    let mut means = vec![0.0; grid_width * grid_height];
    for grid_y in 0..grid_height {
        let top = grid_y * height / grid_height;
        let bottom = ((grid_y + 1) * height / grid_height).max(top + 1);
        for grid_x in 0..grid_width {
            let left = grid_x * width / grid_width;
            let right = ((grid_x + 1) * width / grid_width).max(left + 1);
            let mut sum = 0usize;
            let mut count = 0usize;
            for y in top..bottom.min(height) {
                for x in left..right.min(width) {
                    sum += usize::from(image.get(region_left + x, region_top + y));
                    count += 1;
                }
            }
            means[grid_y * grid_width + grid_x] = sum as f64 / count.max(1) as f64;
        }
    }

    let mut paper_levels = means.clone();
    paper_levels.sort_by(f64::total_cmp);
    let paper = paper_levels[paper_levels.len().saturating_sub(1) * 9 / 10];
    let crisp_cutoff = (paper - PALE_TONE_MAX_DELTA).floor().clamp(0.0, 255.0) as u8;
    let mut ink_fractions = vec![0.0; means.len()];
    for grid_y in 0..grid_height {
        let top = grid_y * height / grid_height;
        let bottom = ((grid_y + 1) * height / grid_height).max(top + 1);
        for grid_x in 0..grid_width {
            let left = grid_x * width / grid_width;
            let right = ((grid_x + 1) * width / grid_width).max(left + 1);
            let mut ink = 0usize;
            let mut count = 0usize;
            for y in top..bottom.min(height) {
                for x in left..right.min(width) {
                    ink += usize::from(image.get(region_left + x, region_top + y) < crisp_cutoff);
                    count += 1;
                }
            }
            ink_fractions[grid_y * grid_width + grid_x] = ink as f64 / count.max(1) as f64;
        }
    }
    let mut smoothed = vec![0.0; means.len()];
    for grid_y in 0..grid_height {
        for grid_x in 0..grid_width {
            let mut sum = 0.0;
            let mut count = 0usize;
            for neighbor_y in grid_y.saturating_sub(1)..=(grid_y + 1).min(grid_height - 1) {
                for neighbor_x in grid_x.saturating_sub(1)..=(grid_x + 1).min(grid_width - 1) {
                    sum += means[neighbor_y * grid_width + neighbor_x];
                    count += 1;
                }
            }
            smoothed[grid_y * grid_width + grid_x] = sum / count as f64;
        }
    }

    let minimum_area = (grid_width * grid_height) as f64 * PALE_TONE_MIN_COMPONENT_FRACTION;
    for minimum_delta in [PALE_TONE_MIN_DELTA, PALE_TONE_EDGE_DETACH_DELTA] {
        let candidate = smoothed
            .iter()
            .enumerate()
            .map(|(index, &value)| {
                let tile_delta = paper - means[index];
                let smoothed_delta = paper - value;
                (minimum_delta..=PALE_TONE_MAX_DELTA).contains(&tile_delta)
                    && (minimum_delta..=PALE_TONE_MAX_DELTA).contains(&smoothed_delta)
                    && ink_fractions[index] <= PALE_TONE_MAX_INK_FRACTION
            })
            .collect::<Vec<_>>();
        let mut visited = vec![false; candidate.len()];
        for seed in 0..candidate.len() {
            if !candidate[seed] || visited[seed] {
                continue;
            }
            let mut stack = vec![seed];
            visited[seed] = true;
            let mut area = 0usize;
            let mut left = grid_width;
            let mut top = grid_height;
            let mut right = 0usize;
            let mut bottom = 0usize;
            let mut tone_sum = 0.0;
            while let Some(index) = stack.pop() {
                let x = index % grid_width;
                let y = index / grid_width;
                area += 1;
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
                tone_sum += smoothed[index];
                for (neighbor_x, neighbor_y) in [
                    (x.checked_sub(1), Some(y)),
                    (
                        x.checked_add(1).filter(|&value| value < grid_width),
                        Some(y),
                    ),
                    (Some(x), y.checked_sub(1)),
                    (
                        Some(x),
                        y.checked_add(1).filter(|&value| value < grid_height),
                    ),
                ] {
                    let (Some(neighbor_x), Some(neighbor_y)) = (neighbor_x, neighbor_y) else {
                        continue;
                    };
                    let neighbor = neighbor_y * grid_width + neighbor_x;
                    if candidate[neighbor] && !visited[neighbor] {
                        visited[neighbor] = true;
                        stack.push(neighbor);
                    }
                }
            }
            let component_width = right - left + 1;
            let component_height = bottom - top + 1;
            let attached_to_edge =
                left == 0 || top == 0 || right + 1 == grid_width || bottom + 1 == grid_height;
            if !attached_to_edge
                && area as f64 >= minimum_area
                && component_width as f64
                    >= grid_width as f64 * PALE_TONE_MIN_COMPONENT_WIDTH_FRACTION
                && component_height as f64
                    >= grid_height as f64 * PALE_TONE_MIN_COMPONENT_HEIGHT_FRACTION
                && paper - tone_sum / area as f64 >= minimum_delta
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn luminance_evidence(image: &GrayImage) -> LuminanceEvidence {
    luminance_evidence_region(image, (0, 0, image.width(), image.height()))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `a.len() == b.len()`.
unsafe fn count_strong_diffs_avx2(a: &[u8], b: &[u8]) -> (usize, usize) {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_subs_epu8,
    };
    let len = a.len();
    let threshold = _mm256_set1_epi8(BLANK_EDGE_DIFFERENCE as i8);
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    let mut count = 0usize;
    let mut i = 0usize;
    while i + 32 <= len {
        let va = _mm256_loadu_si256(ap.add(i).cast());
        let vb = _mm256_loadu_si256(bp.add(i).cast());
        let diff = _mm256_or_si256(_mm256_subs_epu8(va, vb), _mm256_subs_epu8(vb, va));
        let hit = _mm256_cmpeq_epi8(_mm256_max_epu8(diff, threshold), diff);
        count = count.wrapping_add((_mm256_movemask_epi8(hit) as u32).count_ones() as usize);
        i = i.wrapping_add(32);
    }
    (count, i)
}

#[inline]
fn count_strong_diffs(a: &[u8], b: &[u8]) -> usize {
    debug_assert_eq!(a.len(), b.len());
    let len = a.len().min(b.len());
    let mut count = 0usize;
    let mut i = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let threshold = u8x16_splat(BLANK_EDGE_DIFFERENCE);
        while i + 16 <= len {
            let va = unsafe { v128_load(a.as_ptr().add(i) as *const v128) };
            let vb = unsafe { v128_load(b.as_ptr().add(i) as *const v128) };
            let diff = u8x16_sub(u8x16_max(va, vb), u8x16_min(va, vb));
            let hit = u8x16_ge(diff, threshold);
            count += (u8x16_bitmask(hit) as u32).count_ones() as usize;
            i += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{vabdq_u8, vaddlvq_u8, vcgeq_u8, vdupq_n_u8, vld1q_u8, vsubq_u8};
        let ap = a.as_ptr();
        let bp = b.as_ptr();
        // SAFETY: `i + 16 <= len <= a.len().min(b.len())`.
        unsafe {
            let threshold = vdupq_n_u8(BLANK_EDGE_DIFFERENCE);
            let zero = vdupq_n_u8(0);
            while i + 16 <= len {
                let mut acc = zero;
                let end = (i + 255 * 16).min(len & !15);
                while i < end {
                    let va = vld1q_u8(ap.add(i));
                    let vb = vld1q_u8(bp.add(i));
                    let hit = vcgeq_u8(vabdq_u8(va, vb), threshold);
                    acc = vsubq_u8(acc, hit);
                    i = i.wrapping_add(16);
                }
                count = count.wrapping_add(usize::from(vaddlvq_u8(acc)));
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    if len >= 32 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `is_x86_feature_detected!("avx2")` verified AVX2 support and
        // `a[..len].len() == b[..len].len()`.
        let (simd_count, consumed) = unsafe { count_strong_diffs_avx2(&a[..len], &b[..len]) };
        count = count.wrapping_add(simd_count);
        i = consumed;
    }
    while i < len {
        count = count.wrapping_add(usize::from(a[i].abs_diff(b[i]) >= BLANK_EDGE_DIFFERENCE));
        i = i.wrapping_add(1);
    }
    count
}

#[inline]
fn accumulate_histogram_u32_4way(
    slice: &[u8],
    h0: &mut [u32; 256],
    h1: &mut [u32; 256],
    h2: &mut [u32; 256],
    h3: &mut [u32; 256],
) {
    let chunks16 = slice.chunks_exact(16);
    let rem16 = chunks16.remainder();
    for chunk in chunks16 {
        let w0 = u64::from_ne_bytes(chunk[0..8].try_into().unwrap());
        let w1 = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
        let b0 = w0 & 0xff;
        if w0 == w1 && w0 == b0.wrapping_mul(0x0101_0101_0101_0101) {
            let idx = b0 as usize;
            h0[idx] = h0[idx].wrapping_add(16);
            continue;
        }
        let i0 = b0 as usize;
        let i1 = ((w0 >> 8) & 0xff) as usize;
        let i2 = ((w0 >> 16) & 0xff) as usize;
        let i3 = ((w0 >> 24) & 0xff) as usize;
        h0[i0] = h0[i0].wrapping_add(1);
        h1[i1] = h1[i1].wrapping_add(1);
        h2[i2] = h2[i2].wrapping_add(1);
        h3[i3] = h3[i3].wrapping_add(1);

        let i4 = ((w0 >> 32) & 0xff) as usize;
        let i5 = ((w0 >> 40) & 0xff) as usize;
        let i6 = ((w0 >> 48) & 0xff) as usize;
        let i7 = (w0 >> 56) as usize;
        h0[i4] = h0[i4].wrapping_add(1);
        h1[i5] = h1[i5].wrapping_add(1);
        h2[i6] = h2[i6].wrapping_add(1);
        h3[i7] = h3[i7].wrapping_add(1);

        let j0 = (w1 & 0xff) as usize;
        let j1 = ((w1 >> 8) & 0xff) as usize;
        let j2 = ((w1 >> 16) & 0xff) as usize;
        let j3 = ((w1 >> 24) & 0xff) as usize;
        h0[j0] = h0[j0].wrapping_add(1);
        h1[j1] = h1[j1].wrapping_add(1);
        h2[j2] = h2[j2].wrapping_add(1);
        h3[j3] = h3[j3].wrapping_add(1);

        let j4 = ((w1 >> 32) & 0xff) as usize;
        let j5 = ((w1 >> 40) & 0xff) as usize;
        let j6 = ((w1 >> 48) & 0xff) as usize;
        let j7 = (w1 >> 56) as usize;
        h0[j4] = h0[j4].wrapping_add(1);
        h1[j5] = h1[j5].wrapping_add(1);
        h2[j6] = h2[j6].wrapping_add(1);
        h3[j7] = h3[j7].wrapping_add(1);
    }
    for &value in rem16 {
        let idx = value as usize;
        h0[idx] = h0[idx].wrapping_add(1);
    }
}

fn luminance_evidence_region(
    image: &GrayImage,
    (left, top, right, bottom): (usize, usize, usize, usize),
) -> LuminanceEvidence {
    use scan_primitives::parallel::prelude::*;
    let mut histogram = [0u64; 256];
    let rows = bottom.saturating_sub(top);
    let cols = right.saturating_sub(left);
    let pixels = rows.saturating_mul(cols);
    let threads = scan_primitives::parallel::current_num_threads();
    if left == 0 && right == image.width() && image.stride() == image.width() {
        let data = &image.data()[top * image.width()..bottom * image.width()];
        if threads > 1 && pixels >= 262_144 {
            let chunk_size = data.len().div_ceil(threads).max(65_536);
            histogram = data
                .par_chunks(chunk_size)
                .map(|chunk| {
                    let mut h0 = [0u32; 256];
                    let mut h1 = [0u32; 256];
                    let mut h2 = [0u32; 256];
                    let mut h3 = [0u32; 256];
                    accumulate_histogram_u32_4way(chunk, &mut h0, &mut h1, &mut h2, &mut h3);
                    let mut out = [0u64; 256];
                    for i in 0..256 {
                        out[i] = u64::from(h0[i])
                            + u64::from(h1[i])
                            + u64::from(h2[i])
                            + u64::from(h3[i]);
                    }
                    out
                })
                .reduce(
                    || [0u64; 256],
                    |mut a, b| {
                        for i in 0..256 {
                            a[i] = a[i].wrapping_add(b[i]);
                        }
                        a
                    },
                );
        } else {
            let mut h0 = [0u32; 256];
            let mut h1 = [0u32; 256];
            let mut h2 = [0u32; 256];
            let mut h3 = [0u32; 256];
            accumulate_histogram_u32_4way(data, &mut h0, &mut h1, &mut h2, &mut h3);
            for i in 0..256 {
                histogram[i] =
                    u64::from(h0[i]) + u64::from(h1[i]) + u64::from(h2[i]) + u64::from(h3[i]);
            }
        }
    } else {
        let mut h0 = [0u32; 256];
        let mut h1 = [0u32; 256];
        let mut h2 = [0u32; 256];
        let mut h3 = [0u32; 256];
        for y in top..bottom {
            accumulate_histogram_u32_4way(
                &image.row(y)[left..right],
                &mut h0,
                &mut h1,
                &mut h2,
                &mut h3,
            );
        }
        for i in 0..256 {
            histogram[i] =
                u64::from(h0[i]) + u64::from(h1[i]) + u64::from(h2[i]) + u64::from(h3[i]);
        }
    }
    let total = histogram.iter().sum::<u64>().max(1);
    let mean = histogram
        .iter()
        .enumerate()
        .map(|(value, count)| value as f64 * *count as f64)
        .sum::<f64>()
        / total as f64;
    let total_variance = histogram
        .iter()
        .enumerate()
        .map(|(value, count)| {
            let difference = value as f64 - mean;
            difference * difference * *count as f64
        })
        .sum::<f64>();
    let threshold = otsu_from_histogram(&histogram) as usize;
    let dark_count = histogram[..threshold].iter().sum::<u64>();
    let light_count = total.saturating_sub(dark_count);
    let dark_mean = if dark_count == 0 {
        0.0
    } else {
        histogram[..threshold]
            .iter()
            .enumerate()
            .map(|(value, count)| value as f64 * *count as f64)
            .sum::<f64>()
            / dark_count as f64
    };
    let light_mean = if light_count == 0 {
        255.0
    } else {
        histogram[threshold..]
            .iter()
            .enumerate()
            .map(|(offset, count)| (threshold + offset) as f64 * *count as f64)
            .sum::<f64>()
            / light_count as f64
    };
    let between_variance =
        dark_count as f64 * light_count as f64 / total as f64 * (dark_mean - light_mean).powi(2);
    let lower = (dark_mean + 18.0).clamp(0.0, 255.0);
    let upper = (light_mean - 18.0).clamp(0.0, 255.0);
    let midtone_count = if lower < upper {
        histogram[lower.ceil() as usize..=upper.floor() as usize]
            .iter()
            .sum::<u64>()
    } else {
        0
    };
    // A fixed number of gray levels cannot describe antialiasing on both
    // charcoal paper and pale stock. This band is relative to the page's own
    // dark/light modes, excluding the endpoint 15% at either side.
    let relative_lower = (dark_mean + (light_mean - dark_mean) * 0.15).clamp(0.0, 255.0);
    let relative_upper = (light_mean - (light_mean - dark_mean) * 0.15).clamp(0.0, 255.0);
    let relative_midtone_count = if relative_lower < relative_upper {
        histogram[relative_lower.ceil() as usize..=relative_upper.floor() as usize]
            .iter()
            .sum::<u64>()
    } else {
        0
    };
    let mut strong_edges = 0usize;
    let region_width = right.saturating_sub(left);
    let region_height = bottom.saturating_sub(top);
    let edge_comparisons = if region_width == 0 || region_height == 0 {
        0
    } else {
        region_height
            .saturating_mul(region_width.saturating_sub(1))
            .saturating_add(region_height.saturating_sub(1).saturating_mul(region_width))
    };
    if region_width > 0 && region_height > 0 {
        for y in top..bottom {
            let row = &image.row(y)[left..right];
            if region_width > 1 {
                strong_edges += count_strong_diffs(&row[1..], &row[..region_width - 1]);
            }
            if y > top {
                let prev = &image.row(y - 1)[left..right];
                strong_edges += count_strong_diffs(row, prev);
            }
        }
    }
    LuminanceEvidence {
        otsu_threshold: threshold as u8,
        dark_mean,
        light_mean,
        midtone_lower: lower,
        midtone_upper: upper,
        p01: luminance_histogram_percentile(&histogram, total, 0.01),
        p50: luminance_histogram_percentile(&histogram, total, 0.50),
        p99: luminance_histogram_percentile(&histogram, total, 0.99),
        bimodality: if total_variance <= f64::EPSILON {
            0.0
        } else {
            (between_variance / total_variance).clamp(0.0, 1.0)
        },
        midtone_fraction: midtone_count as f64 / total as f64,
        relative_midtone_fraction: relative_midtone_count as f64 / total as f64,
        mode_distance: light_mean - dark_mean,
        // The darker Otsu class is relative to this page's paper tone. An
        // absolute "ink is below N" cutoff makes the same black text occupy
        // either none or all of a page merely because the paper is dark gray.
        ink_fraction: dark_count as f64 / total as f64,
        edge_fraction: strong_edges as f64 / edge_comparisons.max(1) as f64,
        robust_luminance_range: luminance_histogram_percentile(&histogram, total, 0.99)
            - luminance_histogram_percentile(&histogram, total, 0.01),
    }
}

fn luminance_histogram_percentile(histogram: &[u64; 256], total: u64, percentile: f64) -> f64 {
    let rank = ((total.saturating_sub(1)) as f64 * percentile).round() as u64;
    let mut cumulative = 0u64;
    for (value, count) in histogram.iter().enumerate() {
        cumulative += *count;
        if cumulative > rank {
            return value as f64;
        }
    }
    255.0
}

pub(crate) fn grayscale_percentile(image: &GrayImage, percentile: f64) -> u8 {
    let mut histogram = [0usize; 256];
    for y in 0..image.height() {
        for &value in image.row(y) {
            histogram[value as usize] += 1;
        }
    }
    let rank = (image.width().saturating_mul(image.height()) as f64 * percentile).floor() as usize;
    histogram_percentile(&histogram, rank)
}

fn histogram_percentile(histogram: &[usize; 256], rank: usize) -> u8 {
    let mut cumulative = 0usize;
    for (value, count) in histogram.iter().enumerate() {
        cumulative += count;
        if cumulative > rank {
            return value as u8;
        }
    }
    255
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::render::analyze_page_with_color_and_document_prior;
    use crate::CleanupOptions;
    use crate::{
        calibration::{CalibrationConfig, PageCalibration},
        picture::detect_picture_mask,
    };
    use scan_primitives::ComponentMap;
    use std::path::PathBuf;

    #[test]
    fn grayscale_percentile_ignores_stride_padding() {
        let image = GrayImage::from_vec(
            3,
            2,
            6,
            vec![10, 20, 30, 255, 255, 255, 40, 50, 60, 255, 255, 255],
        )
        .unwrap();
        assert_eq!(grayscale_percentile(&image, 0.5), 40);
    }

    #[test]
    fn soft_text_with_a_genuine_photo_uses_soft_mixed_but_line_art_uses_a_stencil() {
        let (gray, rgb) = text_page([192, 192, 192]);
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 2.0,
            x_height_px: 8.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let mut genuine_photo = classify(&gray, Some(&rgb));
        genuine_photo.mode = OutputMode::Mixed;
        genuine_photo.diagnostics.text_line_count = 8;
        genuine_photo.diagnostics.significant_picture = true;
        genuine_photo.diagnostics.significant_color = false;
        genuine_photo.diagnostics.picture_fraction = 0.55;
        genuine_photo.diagnostics.midtone_fraction = 0.42;
        genuine_photo.diagnostics.bimodality = 0.45;

        let protected_photo =
            protect_bilevel_text_fidelity(genuine_photo, calibration, 150.0, false, 8, Some(0.2));
        assert_eq!(protected_photo.mode, OutputMode::Mixed);
        assert!(protected_photo.diagnostics.bilevel_fidelity_veto);

        let mut line_art = genuine_photo;
        line_art.diagnostics.picture_fraction = 0.75;
        line_art.diagnostics.midtone_fraction = 0.12;
        line_art.diagnostics.bimodality = 0.80;
        let protected_line_art =
            protect_bilevel_text_fidelity(line_art, calibration, 150.0, false, 8, Some(0.2));
        assert_eq!(protected_line_art.mode, OutputMode::Mixed);
        assert!(!protected_line_art.diagnostics.bilevel_fidelity_veto);
    }

    #[test]
    fn a_source_stencil_keeps_dense_text_bilevel_despite_soft_analysis_edges() {
        // A 400 ppi JBIG2 book page measured on the 150 dpi analysis grid:
        // a 2√2 px distance-transform stem calibrates to 5.88 source px and
        // the downsampled stencil reads as soft. Only a gray scan should take
        // the continuous-tone fallback.
        let (gray, _) = text_page([255, 255, 255]);
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 2.0 * std::f64::consts::SQRT_2,
            x_height_px: 10.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let mut dense_text = classify(&gray, None);
        dense_text.mode = OutputMode::Bw;
        dense_text.reason = OutputModeRecommendationReason::BimodalText;
        dense_text.diagnostics.text_line_count = 40;

        let gray_scan =
            protect_bilevel_text_fidelity(dense_text, calibration, 400.0, false, 12, Some(0.65));
        assert!(gray_scan.diagnostics.bilevel_fidelity_veto);
        assert_eq!(gray_scan.mode, OutputMode::Grayscale);

        let stencil =
            protect_bilevel_text_fidelity(dense_text, calibration, 400.0, true, 12, Some(0.65));
        assert!(!stencil.diagnostics.bilevel_fidelity_veto);
        assert_eq!(stencil.mode, OutputMode::Bw);
    }

    fn synthetic_photo_value(x: usize, y: usize) -> u8 {
        // Shadow masses beside midtone fields at picture scale — what the
        // halftone classifier's rank cascade and spread verdict actually
        // see in a printed photograph (per-pixel noise is not a photo).
        if (x / 24 + y / 24).is_multiple_of(2) {
            30 + ((x * 37 + y * 61) % 24) as u8
        } else {
            120 + ((x * 13 + y * 41) % 48) as u8
        }
    }

    fn text_page(background: [u8; 3]) -> (GrayImage, RgbImage) {
        let mut rgb = RgbImage::new(360, 260, background);
        for row in 0..8 {
            for column in 0..14 {
                let left = 18 + column * 22;
                let top = 18 + row * 28;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || y < top + 2 || y >= top + 12 {
                            let value = [35, 32, 28];
                            rgb.set(x, y, value);
                        }
                    }
                }
            }
        }
        (rgb_to_gray(&rgb), rgb)
    }

    fn rgb_to_gray(rgb: &RgbImage) -> GrayImage {
        let mut gray = GrayImage::new(rgb.width(), rgb.height(), 255);
        for y in 0..rgb.height() {
            for x in 0..rgb.width() {
                let pixel = rgb.get(x, y);
                gray.set(
                    x,
                    y,
                    ((u32::from(pixel[0]) * 77
                        + u32::from(pixel[1]) * 150
                        + u32::from(pixel[2]) * 29
                        + 128)
                        >> 8) as u8,
                );
            }
        }
        gray
    }

    /// These fixtures are one page each. Several are landscape, which the
    /// split detector reads as a spread with no gutter; a single layout keeps
    /// the mode tests on the whole page they were drawn as.
    fn auto_options() -> CleanupOptions {
        CleanupOptions {
            layout: crate::LayoutMode::Single,
            output_mode: OutputMode::Auto,
            dpi: 150.0,
            normalize_illumination: false,
            crop_content: false,
            ..CleanupOptions::default()
        }
    }

    fn classify(gray: &GrayImage, rgb: Option<&RgbImage>) -> OutputModeRecommendation {
        analyze_page_with_color_and_document_prior(gray, rgb, &auto_options(), None)
            .unwrap()
            .output_mode_recommendation
            .expect("automatic mode emits a recommendation")
    }

    fn report(label: &str, recommendation: OutputModeRecommendation) {
        println!(
            "CLASSIFICATION_MATRIX\t{label}\t{:?}\t{:.6}\t{:?}",
            recommendation.mode, recommendation.confidence, recommendation.reason
        );
    }

    #[test]
    fn near_blank_flyleaf_is_explicitly_clean_bw() {
        let mut gray = GrayImage::new(620, 877, 190);
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                gray.set(x, y, 187 + ((x * 7 + y * 11) % 7) as u8);
            }
        }
        for y in 20..24 {
            for x in 20..28 {
                gray.set(x, y, 145);
            }
        }
        let picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 0,
        });
        report("blank-flyleaf", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Bw);
        assert_eq!(recommendation.reason, OutputModeRecommendationReason::Blank);
        assert!(recommendation.confidence >= 0.8);
    }

    #[test]
    fn shaded_paper_rails_are_blank_but_edge_glyphs_keep_their_ink() {
        let mut paper = RgbImage::new(620, 877, [242, 225, 205]);
        for y in 0..877 {
            for x in 0..620 {
                let shade = (x * 24 / 620) as u8;
                paper.set(x, y, [242 - shade, 225 - shade, 205 - shade]);
            }
        }
        for y in 100..760 {
            for x in 598..601 {
                paper.set(x, y, [142, 125, 105]);
            }
        }
        let gray = rgb_to_gray(&paper);
        assert!(is_blank_scan_candidate(&gray, Some(&paper)));
        assert!(independent_chroma_mask(&gray, Some(&paper), 0).is_none());
        let mut card = paper.clone();
        for y in 100..200 {
            for x in 100..200 {
                card.set(x, y, [200, 150, 100]);
            }
        }
        assert!(independent_chroma_mask(&rgb_to_gray(&card), Some(&card), 8)
            .is_some_and(|mask| mask.get(150, 150)));
        let mut fibers = RgbImage::new(1528, 2400, [242, 225, 205]);
        for x in 200..249 {
            fibers.set(x, 400 + (x - 200) / 6, [142, 125, 105]);
            fibers.set(x + 10, 404 + (x - 200) / 6, [142, 125, 105]);
        }
        assert!(is_blank_scan_candidate(
            &rgb_to_gray(&fibers),
            Some(&fibers)
        ));
        for mark_height in [18, 32] {
            for ink in [[30, 30, 30], [199, 182, 162], [30, 55, 145]] {
                let mut marked = paper.clone();
                // A serifed edge page number, beside the rail, must not borrow
                // the rail's run length merely because it is tall and narrow.
                for y in 400..400 + mark_height {
                    marked.set(613, y, ink);
                    marked.set(614, y, ink);
                }
                for x in 610..618 {
                    marked.set(x, 400, ink);
                    marked.set(x, 399 + mark_height, ink);
                }
                assert!(!is_blank_scan_candidate(
                    &rgb_to_gray(&marked),
                    Some(&marked)
                ));
            }
        }
    }

    #[test]
    fn blank_candidate_is_invariant_to_paper_luminance_and_gentle_shading() {
        for base in [72i16, 112, 152, 192, 232] {
            let mut gray = GrayImage::new(620, 877, base as u8);
            for y in 0..gray.height() {
                for x in 0..gray.width() {
                    let horizontal_shading = (x * 32 / gray.width()) as i16 - 16;
                    let paper_texture = ((x * 7 + y * 11) % 5) as i16 - 2;
                    gray.set(
                        x,
                        y,
                        (base + horizontal_shading + paper_texture).clamp(0, 255) as u8,
                    );
                }
            }
            assert!(
                is_blank_scan_candidate(&gray, None),
                "blank gray sheet at luminance {base} was treated as content",
            );
        }
    }

    #[test]
    fn compact_text_vetoes_blank_candidate_at_every_paper_luminance() {
        for background in [72u8, 112, 152, 192, 232] {
            let mut gray = GrayImage::new(620, 877, background);
            let ink = background.saturating_sub(64);
            for glyph in 0..6 {
                let left = 282 + glyph * 9;
                for y in 424..431 {
                    gray.set(left, y, ink);
                    gray.set(left + 4, y, ink);
                }
                for x in left..=left + 4 {
                    gray.set(x, 424, ink);
                    gray.set(x, 427, ink);
                }
            }
            assert!(
                !is_blank_scan_candidate(&gray, None),
                "compact text was treated as blank at luminance {background}",
            );
        }
    }

    #[test]
    fn real_gray_flyleaves_are_blank_candidates_before_normalization() {
        for page_number in 1..=3 {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
                "tests/fixtures/blank/gray-flyleaf-{page_number:02}-150dpi.png",
            ));
            let gray = crate::io::png::decode_gray(&std::fs::read(path).unwrap(), 2_000_000, 2_000)
                .unwrap();
            let luminance = luminance_evidence(&gray);
            let chroma = chroma_evidence(&gray, None, 0);
            assert!(
                is_blank_scan_candidate(&gray, None),
                "page={page_number}, luminance={luminance:?}, chroma={chroma:?}, coherent_edges={}",
                has_coherent_edge_structure(&gray),
            );
        }
    }

    #[test]
    fn auto_mode_turns_sparse_black_text_on_any_gray_paper_into_bw() {
        for background in [72u8, 112, 152, 192, 232] {
            let mut gray = GrayImage::new(620, 877, background);
            let ink = background.saturating_sub(64);
            for glyph in 0..6 {
                let left = 282 + glyph * 9;
                for y in 424..431 {
                    gray.set(left, y, ink);
                    gray.set(left + 4, y, ink);
                }
                for x in left..=left + 4 {
                    gray.set(x, 424, ink);
                    gray.set(x, 427, ink);
                }
            }
            let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
                source_effectively_blank: is_blank_scan_candidate(&gray, None),
                analysis: &gray,
                flattened: &gray,
                analysis_rgb: None,
                picture_mask: &BinaryImage::new(gray.width(), gray.height()),
                picture_tone_evidence: false,
                text_line_count: 1,
            });
            assert_eq!(
                recommendation.mode,
                OutputMode::Bw,
                "sparse text on luminance {background} resolved as {recommendation:?}; evidence={:?}",
                luminance_evidence(&gray),
            );
        }
    }

    #[test]
    fn a_few_lines_of_faint_text_on_flat_paper_are_not_left_gray() {
        let mut gray = GrayImage::new(620, 877, 205);
        for line in 0..5 {
            let top = 340 + line * 24;
            for glyph in 0..24 {
                let left = 145 + glyph * 10;
                for y in top..top + 11 {
                    gray.set(left, y, 145);
                    gray.set(left + 1, y, 145);
                }
                for x in left..left + 7 {
                    gray.set(x, top, 145);
                    gray.set(x, top + 5, 145);
                }
            }
        }

        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &BinaryImage::new(gray.width(), gray.height()),
            picture_tone_evidence: false,
            text_line_count: 5,
        });

        assert_eq!(
            recommendation.mode,
            OutputMode::Bw,
            "{recommendation:?}; evidence={:?}",
            luminance_evidence(&gray),
        );
    }

    #[test]
    fn isolated_compact_dust_does_not_look_like_text() {
        let mut gray = GrayImage::new(620, 877, 170);
        for y in 436..441 {
            for x in 308..313 {
                gray.set(x, y, 80);
            }
        }
        assert!(is_blank_scan_candidate(&gray, None));
    }

    fn leaf_with_a_fold_shadow(base: u8) -> GrayImage {
        let mut gray = GrayImage::new(620, 877, base);
        for y in 0..gray.height() {
            for x in 0..22 {
                gray.set(x, y, (26 + x * 9).min(base as usize) as u8);
            }
        }
        gray
    }

    #[test]
    fn a_fold_shadow_in_the_edge_band_does_not_deny_a_blank_verso() {
        let gray = leaf_with_a_fold_shadow(232);
        assert!(
            is_blank_scan_candidate(&gray, None),
            "the leaf's own fold shadow was read as page content: {:?}",
            luminance_evidence(&gray),
        );
    }

    #[test]
    fn a_single_full_page_pale_plate_is_never_a_blank_candidate() {
        let mut gray = GrayImage::new(1_116, 1_626, 240);
        for y in 160..1_460 {
            for x in 0..gray.width() {
                gray.set(x, y, 239);
            }
        }
        for y in 190..1_450 {
            for x in 120..1_000 {
                gray.set(x, y, 232);
            }
        }
        let interior_area = (gray.width() as f64 * (1.0 - 2.0 * BLANK_EDGE_BAND_FRACTION))
            * (gray.height() as f64 * (1.0 - 2.0 * BLANK_EDGE_BAND_FRACTION));
        let plate_area = (1_000 - 120) * (1_450 - 190);
        assert!(plate_area as f64 / interior_area >= 0.60);
        assert!(has_pale_tonal_structure(&gray));
        assert!(
            !is_blank_scan_candidate(&gray, None),
            "a pale photo plate would have been emitted blank",
        );
    }

    #[test]
    fn a_near_blank_leaf_without_a_plate_stays_a_blank_candidate() {
        let mut gray = leaf_with_a_fold_shadow(244);
        for y in 120..760 {
            for x in 22..gray.width() {
                gray.set(x, y, 243);
            }
        }
        assert!(!has_pale_tonal_structure(&gray));
        assert!(is_blank_scan_candidate(&gray, None));
    }

    #[test]
    fn ordinary_text_pages_do_not_have_pale_tonal_structure() {
        let mut dense = GrayImage::new(1_024, 1_400, 240);
        for top in (120..1_280).step_by(25) {
            for y in top..top + 4 {
                for x in 100..924 {
                    if (x / 31) % 6 != 5 {
                        dense.set(x, y, 24);
                    }
                }
            }
        }

        let mut two_column = GrayImage::new(1_024, 1_400, 240);
        for top in (140..1_260).step_by(28) {
            for y in top..top + 5 {
                for (left, right) in [(90, 480), (544, 934)] {
                    for x in left..right {
                        if (x / 29) % 5 != 4 {
                            two_column.set(x, y, 20);
                        }
                    }
                }
            }
        }

        let mut title = GrayImage::new(1_024, 1_400, 240);
        for (top, left, right) in [
            (360, 210, 814),
            (430, 150, 874),
            (510, 260, 764),
            (610, 330, 694),
        ] {
            for y in top..top + 12 {
                for x in left..right {
                    if (x / 37) % 6 != 5 {
                        title.set(x, y, 18);
                    }
                }
            }
        }

        for (label, page) in [
            ("dense", dense),
            ("two-column", two_column),
            ("title", title),
        ] {
            assert!(
                !has_pale_tonal_structure(&page),
                "ordinary {label} text was promoted to a pale plate",
            );
        }
    }

    #[test]
    fn a_spurious_line_counter_without_source_edges_does_not_veto_blank_mode() {
        let gray = GrayImage::new(620, 877, 190);
        let picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 1,
        });
        assert_eq!(recommendation.reason, OutputModeRecommendationReason::Blank);
    }

    #[test]
    fn recommends_bw_for_text_and_ignores_yellowed_paper_tint() {
        for background in [[245, 245, 245], [244, 226, 176]] {
            let (gray, rgb) = text_page(background);
            let recommendation = classify(&gray, Some(&rgb));
            if background == [244, 226, 176] {
                report("yellowed-black-ink", recommendation);
            }
            assert_eq!(
                recommendation.mode,
                OutputMode::Bw,
                "{background:?}: {recommendation:?}"
            );
            assert!(recommendation.confidence >= 0.75);
        }
    }

    #[test]
    fn uniform_light_paper_tint_and_shade_sweep_normalizes_to_bw() {
        for background in [
            [245, 245, 245],
            [205, 225, 245],
            [225, 205, 215],
            [235, 220, 175],
            [190, 215, 195],
            [165, 180, 205],
            [170, 170, 170],
        ] {
            let (_, mut rgb) = text_page(background);
            let matching_ink = background
                .map(|channel| (f64::from(channel) * 0.18).round().clamp(8.0, 64.0) as u8);
            for y in 0..rgb.height() {
                for x in 0..rgb.width() {
                    if rgb.get(x, y) != background {
                        rgb.set(x, y, matching_ink);
                    }
                }
            }
            let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
            assert_eq!(
                recommendation.mode,
                OutputMode::Bw,
                "paper={background:?} ink={matching_ink:?}: {recommendation:?}"
            );
        }
    }

    #[test]
    fn dense_text_on_dark_or_low_contrast_uniform_gray_paper_is_bw() {
        for (background, ink) in [(72_u8, 0_u8), (112, 8), (152, 96), (192, 20)] {
            let (mut gray, _) = text_page([background; 3]);
            for value in gray.data_mut() {
                if *value != background {
                    *value = ink;
                }
            }

            let recommendation = classify(&gray, None);

            assert_eq!(
                recommendation.mode,
                OutputMode::Bw,
                "paper={background} ink={ink}: {recommendation:?}; evidence={:?}",
                luminance_evidence(&gray),
            );
        }
    }

    #[test]
    fn hollow_red_seal_on_text_page_is_color() {
        let (_, mut rgb) = text_page([245; 3]);
        let center = (290_i32, 170_i32);
        for y in 135..205 {
            for x in 255..325 {
                let distance_squared = (x as i32 - center.0).pow(2) + (y as i32 - center.1).pow(2);
                if (28_i32.pow(2)..=34_i32.pow(2)).contains(&distance_squared) {
                    rgb.set(x, y, [150, 25, 32]);
                }
            }
        }
        let gray = rgb_to_gray(&rgb);
        let recommendation = classify(&gray, Some(&rgb));
        report("hollow-seal-small", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Color);
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::ColorChroma
        );
    }

    #[test]
    fn a4_hollow_seal_qualifies_only_through_its_connected_component() {
        let mut rgb = RgbImage::new(1_240, 1_754, [245; 3]);
        for row in 0..18 {
            for column in 0..24 {
                let left = 80 + column * 42;
                let top = 90 + row * 76;
                for y in top..top + 18 {
                    for x in left..left + 20 {
                        if x < left + 3 || y < top + 3 || y >= top + 15 {
                            rgb.set(x, y, [35, 32, 28]);
                        }
                    }
                }
            }
        }
        let center = (1_070_i32, 1_520_i32);
        for y in 1_475..1_565 {
            for x in 1_025..1_115 {
                let distance_squared = (x as i32 - center.0).pow(2) + (y as i32 - center.1).pow(2);
                if (36_i32.pow(2)..=41_i32.pow(2)).contains(&distance_squared) {
                    rgb.set(x, y, [150, 25, 32]);
                }
            }
        }
        let gray = rgb_to_gray(&rgb);
        let chroma = chroma_evidence(&gray, Some(&rgb), 18);
        assert!(
            chroma.colored_fraction + COLOR_PIXEL_FRACTION_HYSTERESIS < COLOR_PIXEL_FRACTION_FLOOR,
            "{chroma:?}"
        );
        assert!(
            chroma.largest_component_pixels >= SIGNIFICANT_CHROMA_COMPONENT_PIXELS,
            "{chroma:?}"
        );
        let recommendation = classify(&gray, Some(&rgb));
        report("hollow-seal-a4-component-only", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Color, "{recommendation:?}");
    }

    #[test]
    fn dark_blue_stamp_on_text_page_is_color() {
        let (_, mut rgb) = text_page([245; 3]);
        for y in 150..175 {
            for x in 255..285 {
                rgb.set(x, y, [5, 18, 55]);
            }
        }
        let gray = rgb_to_gray(&rgb);
        let recommendation = classify(&gray, Some(&rgb));
        report("dark-blue-stamp", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Color, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::ColorChroma
        );
    }

    /// A camera or scanner with misregistered color planes leaves a thin red
    /// and blue fringe on either side of every black glyph.
    fn fringed_text_page() -> RgbImage {
        let mut rgb = RgbImage::new(1_200, 1_600, [245; 3]);
        for row in 0..40 {
            for column in 0..30 {
                let left = 40 + column * 36;
                let top = 40 + row * 38;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || x >= left + 10 || y < top + 2 || y >= top + 12 {
                            rgb.set(x, y, [35, 32, 28]);
                        }
                    }
                    rgb.set(left - 1, y, [170, 80, 70]);
                    rgb.set(left + 12, y, [70, 80, 170]);
                }
            }
        }
        rgb
    }

    #[test]
    fn chromatic_fringes_on_black_text_do_not_make_a_page_color() {
        let rgb = fringed_text_page();
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("fringed-black-text", recommendation);
        assert!(
            !recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
    }

    #[test]
    fn a_red_stroke_beside_black_text_still_votes() {
        let mut rgb = fringed_text_page();
        for y in 816..819 {
            for x in 40..240 {
                rgb.set(x, y, [200, 30, 30]);
            }
        }
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("red-stroke-beside-fringed-text", recommendation);
        assert!(
            recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }

    /// An 850 x 1240 text leaf whose 4% edge band is 34 pixels wide.
    fn edge_band_leaf() -> RgbImage {
        let mut rgb = RgbImage::new(850, 1_240, [245; 3]);
        for row in 0..30 {
            for column in 0..30 {
                let left = 100 + column * 22;
                let top = 100 + row * 34;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || x >= left + 10 || y < top + 2 || y >= top + 12 {
                            rgb.set(x, y, [35, 32, 28]);
                        }
                    }
                }
            }
        }
        rgb
    }

    fn fill(
        rgb: &mut RgbImage,
        xs: std::ops::Range<usize>,
        ys: std::ops::Range<usize>,
        value: [u8; 3],
    ) {
        for y in ys {
            for x in xs.clone() {
                rgb.set(x, y, value);
            }
        }
    }

    const WEAK_TINT: [u8; 3] = [230, 205, 196];
    const VIVID_TINT: [u8; 3] = [230, 120, 92];

    #[test]
    fn auto_keeps_the_colors_of_small_legend_keys_on_a_text_page() {
        let mut rgb = edge_band_leaf();
        fill(&mut rgb, 772..784, 300..312, [210, 24, 24]);
        fill(&mut rgb, 772..784, 400..412, [24, 24, 210]);
        let options = CleanupOptions {
            dpi: 200.0,
            source_dpi: Some(200.0),
            ..auto_options()
        };
        let result = crate::engine::render::clean_page_with_color(
            &rgb_to_gray(&rgb),
            Some(&rgb),
            &options,
            0,
        )
        .unwrap();
        let pixels = result.outputs[0]
            .color_image
            .as_ref()
            .expect("Auto discarded the legend colors")
            .data();
        for (strong, weak) in [(0, 2), (2, 0)] {
            let count = pixels
                .chunks_exact(3)
                .filter(|pixel| pixel[strong].saturating_sub(pixel[weak]) > 80)
                .count();
            assert!(
                count >= 36,
                "legend channel {strong} has only {count} colored pixels"
            );
        }
    }

    #[test]
    fn small_scattered_specks_and_pale_patches_do_not_turn_text_color() {
        let mut rgb = edge_band_leaf();
        fill(&mut rgb, 772..784, 300..312, WEAK_TINT);
        for y in (400..496).step_by(8) {
            fill(&mut rgb, 772..775, y..y + 4, [24, 24, 210]);
        }
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        assert!(
            !recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }

    #[test]
    fn weak_tint_inside_the_leaf_edge_band_is_not_page_color() {
        let mut rgb = edge_band_leaf();
        // A fore-edge line that crosses the band by two columns, and a
        // gutter-shoulder blob too squat to count as an edge strip.
        fill(&mut rgb, 14..36, 420..1_170, WEAK_TINT);
        fill(&mut rgb, 3..21, 1_154..1_206, WEAK_TINT);
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("weak-edge-band-tint", recommendation);
        assert!(
            !recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }

    #[test]
    fn a_vivid_mark_at_the_leaf_edge_keeps_its_color() {
        let mut rgb = edge_band_leaf();
        fill(&mut rgb, 3..21, 1_154..1_206, VIVID_TINT);
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("vivid-edge-band-mark", recommendation);
        assert!(
            recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }

    #[test]
    fn a_weak_tint_reaching_into_the_page_keeps_its_color() {
        let mut rgb = edge_band_leaf();
        fill(&mut rgb, 3..123, 1_154..1_206, WEAK_TINT);
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("weak-tint-reaching-inward", recommendation);
        assert!(
            recommendation.diagnostics.significant_color,
            "{recommendation:?}"
        );
    }

    /// A 1240 x 1755 text page with twelve separate 8 x 35 strokes between
    /// its lines: 0.15% of the page, each far below the component arm.
    fn glossed_text_page(gloss: [u8; 3]) -> RgbImage {
        let mut rgb = RgbImage::new(1_240, 1_755, [245; 3]);
        for row in 0..36 {
            for column in 0..44 {
                let left = 120 + column * 22;
                let top = 120 + row * 42;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || x >= left + 10 || y < top + 2 || y >= top + 12 {
                            rgb.set(x, y, [35, 32, 28]);
                        }
                    }
                }
            }
        }
        for gloss_index in 0..12 {
            let left = 200 + (gloss_index % 4) * 220;
            let top = 300 + (gloss_index / 4) * 420;
            fill(&mut rgb, left..left + 35, top..top + 8, gloss);
        }
        rgb
    }

    #[test]
    fn separated_red_pen_glosses_keep_a_text_page_in_color() {
        let rgb = glossed_text_page([200, 90, 90]);
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("separated-red-pen-glosses", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Color, "{recommendation:?}");
        assert!(recommendation.diagnostics.significant_color);
    }

    #[test]
    fn the_same_area_of_pale_tint_does_not() {
        let rgb = glossed_text_page(WEAK_TINT);
        let recommendation = classify(&rgb_to_gray(&rgb), Some(&rgb));
        report("separated-pale-tint", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
    }

    #[test]
    fn dark_text_matching_tinted_stock_is_bw_but_independent_color_survives() {
        let mut blue_stock = RgbImage::new(360, 260, [205, 225, 245]);
        for row in 0..8 {
            for column in 0..14 {
                let left = 18 + column * 22;
                let top = 18 + row * 28;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || y < top + 2 || y >= top + 12 {
                            blue_stock.set(x, y, [12, 32, 76]);
                        }
                    }
                }
            }
        }
        let blue_recommendation = classify(&rgb_to_gray(&blue_stock), Some(&blue_stock));
        report("pale-blue-stock-dark-blue-ink", blue_recommendation);
        assert_eq!(
            blue_recommendation.mode,
            OutputMode::Bw,
            "{blue_recommendation:?}"
        );

        let (yellow_gray, yellow_stock) = text_page([244, 226, 176]);
        let yellow_recommendation = classify(&yellow_gray, Some(&yellow_stock));
        assert_eq!(
            yellow_recommendation.mode,
            OutputMode::Bw,
            "{yellow_recommendation:?}"
        );

        for y in 202..222 {
            for x in 244..326 {
                blue_stock.set(x, y, [150, 22, 35]);
            }
        }
        let red_mark_recommendation = classify(&rgb_to_gray(&blue_stock), Some(&blue_stock));
        assert_eq!(
            red_mark_recommendation.mode,
            OutputMode::Color,
            "an interior color mark without a picture owner should preserve the whole page: {red_mark_recommendation:?}"
        );
        assert!(red_mark_recommendation.diagnostics.significant_color);

        let red_mark_gray = rgb_to_gray(&blue_stock);
        let ownership = independent_chroma_mask(&red_mark_gray, Some(&blue_stock), 8)
            .expect("independent red mark owns Mixed background pixels");
        assert!(
            ownership.get(270, 210),
            "the independent red object was not retained"
        );
        assert!(
            !ownership.get(350, 250),
            "uniform blue paper was mistaken for independent color"
        );
        assert!(
            !ownership.get(20, 20),
            "matching blue ink was mistaken for independent color"
        );
    }

    #[test]
    fn color_photo_does_not_make_cream_paper_or_brown_ink_own_mixed_pixels() {
        let mut page = RgbImage::new(360, 260, [235, 220, 175]);
        for row in 0..8 {
            for column in 0..14 {
                let left = 18 + column * 22;
                let top = 18 + row * 28;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || y < top + 2 || y >= top + 12 {
                            page.set(x, y, [35, 30, 22]);
                        }
                    }
                }
            }
        }
        for y in 150..240 {
            for x in 230..345 {
                page.set(
                    x,
                    y,
                    [
                        30 + ((x * 11 + y * 7) % 190) as u8,
                        25 + ((x * 3 + y * 17) % 170) as u8,
                        55 + ((x * 19 + y * 5) % 180) as u8,
                    ],
                );
            }
        }

        let gray = rgb_to_gray(&page);
        let ownership = independent_chroma_mask(&gray, Some(&page), 8)
            .expect("the independent color photo owns Mixed pixels");
        assert!(ownership.get(300, 200));
        assert!(
            !ownership.get(20, 20),
            "brown ink was contaminated by the photo's dark colors"
        );
        assert!(
            !ownership.get(350, 250),
            "cream paper was contaminated by the photo's color model"
        );
    }

    #[test]
    fn a_stamp_turns_a_text_page_color_once_its_chroma_is_strong_and_never_turns_back() {
        let (_, page) = text_page([245; 3]);
        let modes: Vec<OutputMode> = (0..=60)
            .step_by(4)
            .map(|chroma| {
                let mut stamped = page.clone();
                for y in 155..180 {
                    for x in 250..282 {
                        stamped.set(x, y, [10, 10, 10 + chroma]);
                    }
                }
                classify(&rgb_to_gray(&stamped), Some(&stamped)).mode
            })
            .collect();
        assert_eq!(modes.first(), Some(&OutputMode::Bw), "{modes:?}");
        assert_eq!(modes.last(), Some(&OutputMode::Color), "{modes:?}");
        let first_color = modes
            .iter()
            .position(|&mode| mode == OutputMode::Color)
            .unwrap();
        assert!(
            modes[..first_color]
                .iter()
                .all(|&mode| mode == OutputMode::Bw)
                && modes[first_color..]
                    .iter()
                    .all(|&mode| mode == OutputMode::Color),
            "{modes:?}"
        );
    }

    #[test]
    fn recommends_grayscale_for_a_photo_like_page() {
        let mut gray = GrayImage::new(360, 260, 255);
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                let gradient = 28 + (x * 176 / gray.width()) as u8;
                let texture = ((x * 17 + y * 29 + x * y % 53) % 45) as u8;
                gray.set(x, y, gradient.saturating_add(texture));
            }
        }
        let recommendation = classify(&gray, None);
        report("photo-like-page", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Grayscale);
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::ContinuousTone
        );
    }

    #[test]
    fn ten_percent_photo_vetoes_bw_and_keeps_text_page_mixed() {
        let (mut gray, _) = text_page([245; 3]);
        for y in 115..235 {
            for x in 225..345 {
                gray.set(x, y, synthetic_photo_value(x, y));
            }
        }
        let recommendation = classify(&gray, None);
        report("ten-percent-photo", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::TextWithPictures
        );
    }

    #[test]
    fn small_corroborated_picture_on_text_page_uses_mixed() {
        let mut gray = GrayImage::new(1_000, 1_400, 245);
        for row in 0..18 {
            let top = 80 + row * 64;
            for column in 0..30 {
                let left = 70 + column * 29;
                for y in top..top + 18 {
                    for x in left..left + 14 {
                        if x < left + 2 || y < top + 2 || y >= top + 16 {
                            gray.set(x, y, 28);
                        }
                    }
                }
            }
        }
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 600..700 {
            for x in 780..880 {
                picture_mask.set(x, y, true);
                gray.set(x, y, 80 + ((x * 17 + y * 29) % 130) as u8);
            }
        }

        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: true,
            text_line_count: 18,
        });
        report("small-corroborated-picture", recommendation);
        assert!(recommendation.diagnostics.picture_fraction >= CORROBORATED_PICTURE_NOISE_FLOOR);
        assert!(
            recommendation.diagnostics.picture_fraction < PICTURE_NOISE_FLOOR,
            "fixture must stay below the ordinary picture gate: {recommendation:?}"
        );
        assert!(
            recommendation.diagnostics.significant_picture,
            "corroborated tone evidence should keep the lower picture floor: {recommendation:?}"
        );
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::TextWithPictures
        );
    }

    #[test]
    fn localized_tone_beside_text_uses_layers_instead_of_a_full_page_gray_raster() {
        let (gray, _) = text_page([205; 3]);
        let outside_tone = crate::text_tone::OutsideTonalEvidence {
            fraction: 0.025,
            largest_component_fraction: 0.02,
            largest_component_width_fraction: 0.12,
            largest_component_height_fraction: 0.10,
        };

        // With detector-corroborated ownership, localized tone beside text
        // is layered rather than flattening the sheet to an 8-bit raster.
        let mut owned_picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 40..90 {
            for x in 250..330 {
                owned_picture_mask.set(x, y, true);
            }
        }
        let (recommendation, ..) = recommend_output_mode_with_tone(
            PreparedModeEvidence {
                source_effectively_blank: is_blank_scan_candidate(&gray, None),
                analysis: &gray,
                flattened: &gray,
                analysis_rgb: None,
                picture_mask: &owned_picture_mask,
                picture_tone_evidence: true,
                text_line_count: 8,
            },
            outside_tone,
        );
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::TextWithPictures
        );
        assert!(recommendation.diagnostics.destructive_mode_tonal_veto);

        // Without detector ownership the same tone evidence must NOT promote:
        // verso show-through measures as coherent gray outside every text
        // line on plain text pages, and a promoted page would publish a
        // Mixed manifest that owns no tone at all.
        let empty_picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (unowned, ..) = recommend_output_mode_with_tone(
            PreparedModeEvidence {
                source_effectively_blank: is_blank_scan_candidate(&gray, None),
                analysis: &gray,
                flattened: &gray,
                analysis_rgb: None,
                picture_mask: &empty_picture_mask,
                picture_tone_evidence: false,
                text_line_count: 8,
            },
            outside_tone,
        );
        assert_eq!(unowned.mode, OutputMode::Bw, "{unowned:?}");
        assert_eq!(unowned.reason, OutputModeRecommendationReason::BimodalText);
        assert_eq!(unowned.diagnostics.picture_fraction, 0.0);
        assert!(!unowned.diagnostics.significant_picture);

        // The old SpatialTone second opinion promoted this same sub-floor
        // owner whenever outside-text tone was coherent. That path is gone:
        // without corroboration the legacy 1.2% floor still protects a text
        // page from a tape patch, stain, or distributed show-through.
        let mut subfloor_picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 40..70 {
            for x in 250..274 {
                subfloor_picture_mask.set(x, y, true);
            }
        }
        let (subfloor_unconfirmed, ..) = recommend_output_mode_with_tone(
            PreparedModeEvidence {
                source_effectively_blank: is_blank_scan_candidate(&gray, None),
                analysis: &gray,
                flattened: &gray,
                analysis_rgb: None,
                picture_mask: &subfloor_picture_mask,
                picture_tone_evidence: false,
                text_line_count: 8,
            },
            outside_tone,
        );
        assert_eq!(
            subfloor_unconfirmed.mode,
            OutputMode::Bw,
            "outside tone must not revive the deleted second mode owner: {subfloor_unconfirmed:?}"
        );
        assert!(!subfloor_unconfirmed.diagnostics.significant_picture);
    }

    fn protected_text_block(
        width: usize,
        height: usize,
        picture_overlap: usize,
    ) -> ContentBlockEvidence {
        ContentBlockEvidence {
            bounds: crate::protocol::manifest_v3::ContentDiagnosticRect {
                x_px: 12,
                y_px: 18,
                width_px: width,
                height_px: height,
            },
            picture_mask_overlap_pixels: picture_overlap,
            heading_evidence: false,
            grayscale_evidence: false,
            text_evidence: true,
        }
    }

    #[test]
    fn auto_mixed_veto_falls_back_for_camera_paper_and_red_cloth() {
        let (_, mut rgb) = text_page([245; 3]);
        // A narrow red cloth strip supplies chroma, while the oversized
        // detector mask incorrectly claims the printed block below it.
        for y in 0..42 {
            for x in 0..36 {
                rgb.set(x, y, [128, 18, 24]);
            }
        }
        let gray = rgb_to_gray(&rgb);
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 18..238 {
            for x in 12..340 {
                picture_mask.set(x, y, true);
            }
        }
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, Some(&rgb)),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&rgb),
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert!(recommendation.diagnostics.significant_color);

        let vetoed = veto_contradictory_mixed_ownership(
            recommendation,
            true,
            &[protected_text_block(328, 220, 328 * 220)],
            false,
        );
        assert_eq!(vetoed.mode, OutputMode::Color, "{vetoed:?}");
        assert!(vetoed.diagnostics.mixed_ownership_veto);
        assert_eq!(vetoed.diagnostics.protected_text_block_count, 1);
        assert_eq!(
            vetoed
                .diagnostics
                .protected_text_block_picture_overlap_pixels,
            328 * 220
        );
        assert_eq!(
            vetoed
                .diagnostics
                .protected_text_block_picture_overlap_fraction,
            1.0
        );
    }

    #[test]
    fn auto_mixed_veto_falls_back_to_grayscale_without_color_evidence() {
        let (gray, _) = text_page([205; 3]);
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 18..158 {
            for x in 12..340 {
                picture_mask.set(x, y, true);
            }
        }
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert!(!recommendation.diagnostics.significant_color);

        let vetoed = veto_contradictory_mixed_ownership(
            recommendation,
            true,
            &[protected_text_block(328, 140, 328 * 140)],
            false,
        );
        assert_eq!(vetoed.mode, OutputMode::Grayscale, "{vetoed:?}");
        assert!(vetoed.diagnostics.mixed_ownership_veto);
        assert_eq!(
            vetoed.reason,
            OutputModeRecommendationReason::UncertainTonal
        );

        // Revoking the false picture enclosure must not discard the same
        // protected ink's continuous representation when Auto now sees B&W.
        let empty_picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (text_only, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &empty_picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(text_only.mode, OutputMode::Bw, "{text_only:?}");
        let blocks = [protected_text_block(328, 140, 328 * 140)];
        let protected = veto_contradictory_mixed_ownership(text_only, true, &blocks, false);
        assert_eq!(protected.mode, OutputMode::Grayscale, "{protected:?}");
        assert!(protected.diagnostics.mixed_ownership_veto);
        assert_eq!(
            veto_contradictory_mixed_ownership(text_only, false, &blocks, false).mode,
            OutputMode::Bw,
            "an explicit mode remains user-owned"
        );
        assert_eq!(
            veto_contradictory_mixed_ownership(text_only, true, &blocks, true).mode,
            OutputMode::Bw,
            "independent picture evidence still corroborates ownership"
        );
    }

    #[test]
    fn independent_picture_evidence_preserves_genuine_auto_mixed() {
        let (gray, _) = text_page([245; 3]);
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 40..130 {
            for x in 230..340 {
                picture_mask.set(x, y, true);
            }
        }
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: true,
            text_line_count: 8,
        });
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        let preserved = veto_contradictory_mixed_ownership(
            recommendation,
            true,
            &[protected_text_block(328, 220, 328 * 220)],
            true,
        );
        assert_eq!(preserved.mode, OutputMode::Mixed, "{preserved:?}");
        assert!(!preserved.diagnostics.mixed_ownership_veto);
        assert!(
            preserved
                .diagnostics
                .mixed_ownership_independent_picture_evidence
        );

        let explicit_mode = veto_contradictory_mixed_ownership(
            recommendation,
            false,
            &[protected_text_block(328, 220, 328 * 220)],
            false,
        );
        assert_eq!(explicit_mode.mode, OutputMode::Mixed, "{explicit_mode:?}");
        assert!(!explicit_mode.diagnostics.mixed_ownership_veto);
    }

    #[test]
    fn broad_outside_tone_does_not_exempt_contradictory_mixed_ownership() {
        let photographed_field = crate::text_tone::OutsideTonalEvidence {
            fraction: 0.34,
            largest_component_fraction: 0.12,
            largest_component_width_fraction: 0.28,
            largest_component_height_fraction: 0.59,
        };
        assert!(!qualifies_independent_outside_tone(photographed_field));

        let localized_tone = crate::text_tone::OutsideTonalEvidence {
            fraction: 0.025,
            largest_component_fraction: 0.02,
            largest_component_width_fraction: 0.12,
            largest_component_height_fraction: 0.10,
        };
        assert!(qualifies_independent_outside_tone(localized_tone));
    }

    #[test]
    fn photo_dominant_page_stays_semantically_mixed() {
        let (mut gray, _) = text_page([245; 3]);
        for y in 92..242 {
            for x in 190..350 {
                gray.set(x, y, synthetic_photo_value(x, y));
            }
        }
        let recommendation = classify(&gray, None);
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert!(
            recommendation.diagnostics.picture_fraction >= PICTURE_NOISE_FLOOR,
            "{recommendation:?}"
        );
    }

    #[test]
    fn auto_preserves_colored_rows_outside_a_photo_even_on_a_dense_text_page() {
        let (_, mut rgb) = text_page([245; 3]);
        let mut picture = BinaryImage::new(rgb.width(), rgb.height());
        // A well-localized plate beside eight lines of text. The plate alone
        // covers enough of the leaf to exceed the color-dominance threshold.
        for y in 24..236 {
            for x in 238..342 {
                let base = synthetic_photo_value(x, y);
                rgb.set(
                    x,
                    y,
                    [base, base.saturating_sub(20), base.saturating_add(55)],
                );
                picture.set(x, y, true);
            }
        }
        let select = |rgb: &RgbImage, keep_mask| {
            let gray = rgb_to_gray(rgb);
            let (recommendation, _, chroma) = recommend_output_mode_and_chroma(
                PreparedModeEvidence {
                    source_effectively_blank: false,
                    analysis: &gray,
                    flattened: &gray,
                    analysis_rgb: Some(rgb),
                    picture_mask: &picture,
                    picture_tone_evidence: true,
                    text_line_count: 8,
                },
                ModeMaskRequest {
                    faint_strokes: false,
                    chroma_mask: keep_mask,
                },
            );
            assert_eq!(chroma.is_some(), keep_mask);
            assert!(recommendation.diagnostics.colored_fraction >= COLOR_DOMINANT_FRACTION_FLOOR);
            recommendation.mode
        };
        assert_eq!(select(&rgb, true), OutputMode::Mixed);

        // Tinted bands alternate with low-chroma rows that would be punched
        // through to white if only their saturated neighbors owned tone.
        for y in 16..240 {
            for x in 12..222 {
                if rgb.get(x, y) == [245; 3] {
                    let tint = if (y / 28) % 2 == 0 {
                        [58, 121, 45]
                    } else {
                        [138, 145, 133]
                    };
                    rgb.set(x, y, tint);
                }
            }
        }
        for keep_mask in [true, false] {
            assert_eq!(select(&rgb, keep_mask), OutputMode::Color);
        }
    }

    #[test]
    fn color_plate_with_caption_routes_to_mixed_while_a_color_cover_stays_color() {
        let (_, mut plate_page) = text_page([245; 3]);
        for y in 125..235 {
            for x in 225..345 {
                let base = synthetic_photo_value(x, y);
                let red = base;
                let green = base.saturating_sub(20);
                let blue = base.saturating_add(35);
                plate_page.set(x, y, [red, green, blue]);
            }
        }
        let plate_recommendation = classify(&rgb_to_gray(&plate_page), Some(&plate_page));
        report("color-plate-with-caption", plate_recommendation);
        assert_eq!(
            plate_recommendation.mode,
            OutputMode::Mixed,
            "{plate_recommendation:?}"
        );
        assert_eq!(
            plate_recommendation.reason,
            OutputModeRecommendationReason::TextWithPictures
        );

        let mut dominant_plate = RgbImage::new(360, 260, [242; 3]);
        let mut dominant_picture_mask = BinaryImage::new(360, 260);
        for y in 30..230 {
            for x in 60..300 {
                let colors = [[190, 35, 55], [35, 100, 205], [35, 155, 80], [225, 150, 30]];
                dominant_plate.set(x, y, colors[(x / 40 + y / 40) % colors.len()]);
                dominant_picture_mask.set(x, y, true);
            }
        }
        let dominant_gray = rgb_to_gray(&dominant_plate);
        let (dominant_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(
                &dominant_gray,
                Some(&dominant_plate),
            ),
            analysis: &dominant_gray,
            flattened: &dominant_gray,
            analysis_rgb: Some(&dominant_plate),
            picture_mask: &dominant_picture_mask,
            picture_tone_evidence: true,
            text_line_count: 4,
        });
        assert_eq!(
            dominant_recommendation.mode,
            OutputMode::Color,
            "{dominant_recommendation:?}"
        );

        let mut cover = RgbImage::new(360, 260, [28, 74, 132]);
        for y in 0..cover.height() {
            for x in 0..cover.width() {
                cover.set(
                    x,
                    y,
                    [
                        20 + ((x * 5 + y * 3) % 210) as u8,
                        35 + ((x * 7 + y * 11) % 180) as u8,
                        45 + ((x * 13 + y * 17) % 170) as u8,
                    ],
                );
            }
        }
        let cover_recommendation = classify(&rgb_to_gray(&cover), Some(&cover));
        report("pure-color-cover", cover_recommendation);
        assert_eq!(
            cover_recommendation.mode,
            OutputMode::Color,
            "{cover_recommendation:?}"
        );
        assert_eq!(
            cover_recommendation.reason,
            OutputModeRecommendationReason::ColorChroma
        );
    }

    #[test]
    fn tinted_camera_text_without_picture_owner_stays_color() {
        let (_, mut rgb) = text_page([245, 228, 214]);
        // Camera-bed color is real chroma, but it is attached to the raster
        // edge and disappears when the page crop is applied.
        for y in 0..rgb.height() {
            for x in 0..18 {
                rgb.set(x, y, [128, 18, 24]);
            }
        }
        let gray = rgb_to_gray(&rgb);
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, Some(&rgb)),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&rgb),
            picture_mask: &BinaryImage::new(gray.width(), gray.height()),
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(
            recommendation.mode,
            OutputMode::Color,
            "paper tint must not manufacture a Mixed bilevel foreground: {recommendation:?}"
        );
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::ColorChroma
        );
        assert!(!recommendation.diagnostics.significant_picture);
    }

    #[test]
    fn dark_textured_cover_with_a_small_barcode_sticker_stays_color() {
        let mut cover = RgbImage::new(360, 260, [62, 16, 12]);
        for y in 0..cover.height() {
            for x in 0..cover.width() {
                let texture = ((x * 17 + y * 29 + x * y % 31) % 26) as u8;
                cover.set(
                    x,
                    y,
                    [
                        52_u8.saturating_add(texture),
                        12_u8.saturating_add(texture / 3),
                        9_u8.saturating_add(texture / 5),
                    ],
                );
            }
        }
        for y in 205..252 {
            for x in 120..300 {
                cover.set(x, y, [194, 181, 151]);
            }
        }
        for stripe in 0..24 {
            let left = 145 + stripe * 5;
            let width = 1 + stripe % 2;
            for y in 220..238 {
                for x in left..left + width {
                    cover.set(x, y, [32, 28, 24]);
                }
            }
        }
        let gray = rgb_to_gray(&cover);
        let picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, Some(&cover)),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: Some(&cover),
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 2,
        });
        report("dark-textured-cover-with-sticker", recommendation);
        assert!(
            recommendation.diagnostics.ink_fraction > COLOR_TEXT_MAX_INK_FRACTION,
            "{recommendation:?}",
        );
        assert!(
            recommendation.diagnostics.significant_color,
            "{recommendation:?}",
        );
        assert_eq!(recommendation.mode, OutputMode::Color, "{recommendation:?}",);
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::ColorChroma,
        );
    }

    #[test]
    fn sparse_contents_page_with_a_gutter_shadow_is_bw() {
        // A table of contents: a few short lines of dark type on gray paper
        // and a soft gutter shadow along the binding edge. The shadow covers
        // more of the page than the ink does.
        let mut gray = GrayImage::new(620, 877, 222);
        for y in 0..gray.height() {
            for x in 0..56 {
                gray.set(x, y, 180 + (x * 20 / 56) as u8);
            }
        }
        for row in 0..7 {
            let top = 300 + row * 28;
            for column in 0..6 {
                let left = 140 + column * 22;
                for y in top..top + 14 {
                    for x in left..left + 12 {
                        if x < left + 2 || y < top + 2 || y >= top + 12 {
                            gray.set(x, y, 100);
                        }
                    }
                }
            }
        }

        // The app normalizes illumination by default; the shadow is judged
        // on the flattened page.
        let options = CleanupOptions {
            normalize_illumination: true,
            ..auto_options()
        };
        let recommendation =
            analyze_page_with_color_and_document_prior(&gray, None, &options, None)
                .unwrap()
                .output_mode_recommendation
                .expect("automatic mode emits a recommendation");
        report("sparse-contents-gutter-shadow", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
    }

    #[test]
    fn scanner_edge_bars_and_gutter_shadow_do_not_veto_bw() {
        let (_, half_page) = text_page([245; 3]);
        let mut rgb = RgbImage::new(760, 300, [245; 3]);
        for y in 0..half_page.height() {
            for x in 0..half_page.width() {
                rgb.set(x + 10, y + 20, half_page.get(x, y));
                rgb.set(x + 390, y + 20, half_page.get(x, y));
            }
        }
        for y in 0..rgb.height() {
            for x in 0..10 {
                rgb.set(x, y, [18; 3]);
                rgb.set(rgb.width() - 1 - x, y, [18; 3]);
            }
            for x in 370_usize..390 {
                let distance = x.abs_diff(379).min(8) as u8;
                let texture = ((x * 17 + y * 29 + x * y % 31) % 28) as u8;
                let value = 34_u8
                    .saturating_add(distance.saturating_mul(12))
                    .saturating_add(texture);
                rgb.set(x, y, [value; 3]);
            }
        }
        let gray = rgb_to_gray(&rgb);
        let calibration = PageCalibration::estimate(&gray, 150.0, CalibrationConfig::default());
        let raw_picture_mask = detect_picture_mask(&gray, 150.0, calibration);
        let raw_picture_pixels = ComponentMap::from_binary(&raw_picture_mask)
            .components()
            .iter()
            .filter(|component| component.area >= MIN_PICTURE_COMPONENT_PIXELS)
            .map(|component| component.area)
            .sum::<usize>();
        // The vetted owner now rejects the synthetic scanner rails and
        // gutter before mode selection; this fixture must not manufacture a
        // picture fraction merely to exercise the old second opinion.
        assert!(
            (raw_picture_pixels as f64 / gray.width().saturating_mul(gray.height()) as f64)
                < PICTURE_NOISE_FLOOR,
            "artifact-only rails must stay below the picture floor: pixels={raw_picture_pixels}"
        );

        let recommendation = classify(&gray, Some(&rgb));
        report("scanner-border-and-gutter", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::BimodalText
        );
    }

    #[test]
    fn full_page_halftone_plate_touching_edges_stays_tonal() {
        let mut gray = GrayImage::new(360, 260, 238);
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                let coarse_tone = 28 + (x * 176 / gray.width()) as u8;
                let irregular_screen = ((x * 17 + y * 29 + x * y % 53) % 45) as u8;
                gray.set(x, y, coarse_tone.saturating_add(irregular_screen));
            }
        }
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for y in 0..picture_mask.height() {
            for x in 0..picture_mask.width() {
                picture_mask.set(x, y, true);
            }
        }
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: true,
            text_line_count: 0,
        });
        report("full-page-edge-halftone", recommendation);
        assert_eq!(
            recommendation.mode,
            OutputMode::Grayscale,
            "{recommendation:?}"
        );
    }

    #[test]
    fn aggregate_of_many_small_picture_components_vetoes_bw() {
        let (small_gray, _) = text_page([245; 3]);
        let mut gray = GrayImage::new(1_240, 1_754, 245);
        for y in 0..small_gray.height() {
            for x in 0..small_gray.width() {
                gray.set(x + 40, y + 40, small_gray.get(x, y));
            }
        }
        let mut picture_mask = BinaryImage::new(gray.width(), gray.height());
        for thumbnail in 0..7 {
            let left = 80 + (thumbnail % 4) * 260;
            let top = 520 + (thumbnail / 4) * 260;
            for y in top..top + 80 {
                for x in left..left + 50 {
                    picture_mask.set(x, y, true);
                }
            }
        }
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: true,
            text_line_count: 8,
        });
        report("many-small-pictures", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Mixed, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::TextWithPictures
        );
    }

    #[test]
    fn dense_bleed_through_text_trades_line_evidence_for_weaker_bimodality() {
        let mut gray = GrayImage::new(360, 260, 210);
        for y in 0..gray.height() {
            for x in 0..gray.width() / 2 {
                gray.set(x, y, 180);
            }
        }
        for line in 0..8 {
            let value = if line % 2 == 0 { 20 } else { 90 };
            let top = 18 + line * 28;
            for y in top..top + 2 {
                for x in 20..260 {
                    gray.set(x, y, value);
                }
            }
        }
        let picture_mask = BinaryImage::new(gray.width(), gray.height());
        let luminance = luminance_evidence(&gray);
        assert!(
            (DENSE_TEXT_BIMODALITY + BIMODALITY_HYSTERESIS
                ..STRONG_BIMODALITY + BIMODALITY_HYSTERESIS)
                .contains(&luminance.bimodality),
            "{luminance:?}"
        );
        assert!(
            luminance.mode_distance >= DENSE_TEXT_MODE_DISTANCE + LUMINANCE_DISTANCE_HYSTERESIS,
            "{luminance:?}"
        );
        assert!(
            luminance.midtone_fraction <= DENSE_TEXT_MAX_MIDTONE_FRACTION - MIDTONE_HYSTERESIS,
            "{luminance:?}"
        );

        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::BimodalText
        );
        assert!(
            (0.7..=0.8).contains(&recommendation.confidence),
            "{recommendation:?}"
        );

        let mut low_contrast = gray.clone();
        for value in low_contrast.data_mut() {
            if *value <= 90 {
                *value = 155;
            }
        }
        let (low_contrast_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&low_contrast, None),
            analysis: &low_contrast,
            flattened: &low_contrast,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(
            low_contrast_recommendation.mode,
            OutputMode::Grayscale,
            "{low_contrast_recommendation:?}"
        );

        let mut tonal = gray.clone();
        for y in 0..tonal.height() / 2 {
            for x in 0..tonal.width() {
                tonal.set(x, y, 110 + (x % 70) as u8);
            }
        }
        let tonal_evidence = luminance_evidence(&tonal);
        assert!(
            tonal_evidence.midtone_fraction > DENSE_TEXT_MAX_MIDTONE_FRACTION - MIDTONE_HYSTERESIS,
            "{tonal_evidence:?}"
        );
        let (tonal_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&tonal, None),
            analysis: &tonal,
            flattened: &tonal,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 8,
        });
        assert_eq!(
            tonal_recommendation.mode,
            OutputMode::Grayscale,
            "{tonal_recommendation:?}"
        );
    }

    #[test]
    fn one_detected_line_needs_exceptionally_strong_text_evidence() {
        let (gray, _) = text_page([245; 3]);
        let picture_mask = BinaryImage::new(gray.width(), gray.height());
        let (recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 1,
        });
        report("strong-single-line-text", recommendation);
        assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::BimodalText
        );
        assert!(
            (0.62..=0.7).contains(&recommendation.confidence),
            "{recommendation:?}"
        );

        let (no_line_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&gray, None),
            analysis: &gray,
            flattened: &gray,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 0,
        });
        assert_eq!(
            no_line_recommendation.mode,
            OutputMode::Grayscale,
            "{no_line_recommendation:?}"
        );

        let mut faint = gray.clone();
        for value in faint.data_mut() {
            if *value < 230 {
                *value = 215;
            }
        }
        let (faint_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&faint, None),
            analysis: &faint,
            flattened: &faint,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 1,
        });
        assert_eq!(
            faint_recommendation.mode,
            OutputMode::Grayscale,
            "{faint_recommendation:?}"
        );

        let mut sparse = GrayImage::new(gray.width(), gray.height(), 245);
        for mark in 0..20 {
            let left = 12 + mark * 17;
            for y in 120..135 {
                for x in left..left + 2 {
                    sparse.set(x, y, 35);
                }
            }
        }
        let (sparse_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&sparse, None),
            analysis: &sparse,
            flattened: &sparse,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 1,
        });
        assert_eq!(
            sparse_recommendation.mode,
            OutputMode::Bw,
            "{sparse_recommendation:?}"
        );
        assert_eq!(
            sparse_recommendation.reason,
            OutputModeRecommendationReason::BimodalText
        );

        let mut solid_blob = GrayImage::new(gray.width(), gray.height(), 245);
        for y in 40..220 {
            for x in 40..320 {
                solid_blob.set(x, y, 35);
            }
        }
        let (blob_recommendation, _) = recommend_output_mode(PreparedModeEvidence {
            source_effectively_blank: is_blank_scan_candidate(&solid_blob, None),
            analysis: &solid_blob,
            flattened: &solid_blob,
            analysis_rgb: None,
            picture_mask: &picture_mask,
            picture_tone_evidence: false,
            text_line_count: 1,
        });
        assert_eq!(
            blob_recommendation.mode,
            OutputMode::Grayscale,
            "{blob_recommendation:?}"
        );
    }

    #[test]
    fn faint_pencil_text_is_grayscale_despite_bimodality() {
        let (mut gray, _) = text_page([235; 3]);
        for value in gray.data_mut() {
            if *value < 230 {
                *value = 215;
            }
        }
        let recommendation = classify(&gray, None);
        report("faint-pencil", recommendation);
        assert_eq!(
            recommendation.mode,
            OutputMode::Grayscale,
            "{recommendation:?}"
        );
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::UncertainTonal
        );
    }

    #[test]
    fn textless_halftone_page_is_grayscale_not_mixed() {
        let mut gray = GrayImage::new(360, 260, 238);
        for y in 25..235 {
            for x in 30..330 {
                let cell = (x / 4 + y / 4) % 7;
                if x % 4 < 1 + cell % 2 && y % 4 < 1 + (cell / 2) % 2 {
                    gray.set(x, y, 35 + (cell * 18) as u8);
                }
            }
        }
        let recommendation = classify(&gray, None);
        report("halftone", recommendation);
        assert_eq!(
            recommendation.mode,
            OutputMode::Grayscale,
            "{recommendation:?}"
        );
        assert_eq!(
            recommendation.reason,
            OutputModeRecommendationReason::UncertainTonal
        );
    }

    fn leaf(
        mode: OutputMode,
        confidence: f64,
        significant_color: bool,
        rule: OutputModeRule,
    ) -> OutputModeRecommendation {
        let blank = GrayImage::new(16, 16, 255);
        let (mut leaf, _) = recommend_output_mode(PreparedModeEvidence {
            analysis: &blank,
            flattened: &blank,
            analysis_rgb: None,
            picture_mask: &BinaryImage::new(16, 16),
            picture_tone_evidence: false,
            text_line_count: 0,
            source_effectively_blank: false,
        });
        leaf.mode = mode;
        leaf.confidence = confidence;
        leaf.reason = match mode {
            OutputMode::Bw => OutputModeRecommendationReason::BimodalText,
            OutputMode::Color => OutputModeRecommendationReason::ColorChroma,
            OutputMode::Mixed => OutputModeRecommendationReason::TextWithPictures,
            _ => OutputModeRecommendationReason::UncertainTonal,
        };
        leaf.diagnostics.significant_color = significant_color;
        leaf.diagnostics.rule = rule;
        leaf
    }

    #[test]
    fn leaf_join_is_the_documented_lattice() {
        use OutputMode::{Bw, Color, Grayscale, Mixed};
        // Without significant color anywhere, two different non-B&W modes meet
        // at Grayscale unless one of them is Color.
        let table = [
            (Bw, Bw, Bw),
            (Bw, Grayscale, Grayscale),
            (Bw, Color, Color),
            (Bw, Mixed, Mixed),
            (Grayscale, Grayscale, Grayscale),
            (Grayscale, Color, Color),
            (Grayscale, Mixed, Grayscale),
            (Color, Color, Color),
            (Color, Mixed, Color),
            (Mixed, Mixed, Mixed),
        ];
        for (left, right, expected) in table {
            for (first, second) in [(left, right), (right, left)] {
                let joined = join_leaf_recommendations(&[
                    leaf(first, 0.9, false, OutputModeRule::ConfidentText),
                    leaf(second, 0.7, false, OutputModeRule::UncertainFallback),
                ])
                .expect("two leaves join");
                assert_eq!(joined.mode, expected, "{first:?} with {second:?}");
                assert_eq!(joined.confidence, 0.7, "{first:?} with {second:?}");
                let source_rule = if first == expected {
                    OutputModeRule::ConfidentText
                } else {
                    OutputModeRule::UncertainFallback
                };
                assert_eq!(
                    joined.diagnostics.rule, source_rule,
                    "{first:?} with {second:?}"
                );
            }
        }
        // Significant color on either leaf turns a Grayscale and Mixed pair Color.
        for colored_leaf in [0, 1] {
            let joined = join_leaf_recommendations(&[
                leaf(
                    Grayscale,
                    0.6,
                    colored_leaf == 0,
                    OutputModeRule::UncertainFallback,
                ),
                leaf(
                    Mixed,
                    0.8,
                    colored_leaf == 1,
                    OutputModeRule::TextWithPictures,
                ),
            ])
            .expect("two leaves join");
            assert_eq!(joined.mode, Color);
            assert_eq!(joined.reason, OutputModeRecommendationReason::ColorChroma);
            assert_eq!(joined.confidence, 0.6);
        }
        // A single leaf is its own page recommendation, and no leaf is none.
        let only = leaf(Mixed, 0.8, true, OutputModeRule::TextWithPictures);
        assert_eq!(join_leaf_recommendations(&[only]), Some(only));
        assert_eq!(join_leaf_recommendations(&[]), None);
    }

    #[test]
    fn a_blank_leaf_does_not_vote() {
        let mut blank = leaf(OutputMode::Bw, 0.95, false, OutputModeRule::Blank);
        blank.reason = OutputModeRecommendationReason::Blank;
        let text = leaf(OutputMode::Bw, 0.6, false, OutputModeRule::ConfidentText);
        assert_eq!(join_leaf_recommendations(&[blank, text]), Some(text));
        assert_eq!(join_leaf_recommendations(&[text, blank]), Some(text));
        let tonal = leaf(
            OutputMode::Grayscale,
            0.55,
            false,
            OutputModeRule::UncertainFallback,
        );
        assert_eq!(join_leaf_recommendations(&[blank, tonal]), Some(tonal));
        let mut other_blank = blank;
        other_blank.confidence = 0.85;
        let joined = join_leaf_recommendations(&[blank, other_blank]).expect("blank leaves join");
        assert_eq!(joined.mode, OutputMode::Bw);
        assert_eq!(joined.reason, OutputModeRecommendationReason::Blank);
        assert_eq!(joined.confidence, 0.85);
    }

    #[test]
    fn leaf_join_ignores_leaf_order() {
        let leaves = [
            leaf(OutputMode::Bw, 0.9, false, OutputModeRule::ConfidentText),
            leaf(
                OutputMode::Grayscale,
                0.7,
                false,
                OutputModeRule::UncertainFallback,
            ),
            leaf(
                OutputMode::Mixed,
                0.8,
                false,
                OutputModeRule::TextWithPictures,
            ),
        ];
        let expected = join_leaf_recommendations(&leaves).expect("three leaves join");
        assert_eq!(expected.mode, OutputMode::Grayscale);
        for order in [[0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let permuted = order.map(|index| leaves[index]);
            assert_eq!(
                join_leaf_recommendations(&permuted),
                Some(expected),
                "{order:?}"
            );
        }

        // Equal confidence and equal area with distinct diagnostics must still
        // yield the exact same diagnostics under leaf reversal.
        let mut first = leaf(
            OutputMode::Grayscale,
            0.82,
            false,
            OutputModeRule::BilevelFidelity,
        );
        first.diagnostics.midtone_fraction = 0.14;
        first.diagnostics.text_line_count = 12;
        let mut second = leaf(
            OutputMode::Grayscale,
            0.82,
            false,
            OutputModeRule::BilevelFidelity,
        );
        second.diagnostics.midtone_fraction = 0.28;
        second.diagnostics.text_line_count = 6;
        assert_eq!(
            join_leaf_recommendations(&[first, second]),
            join_leaf_recommendations(&[second, first])
        );

        let mut third = first;
        third
            .diagnostics
            .outside_tonal_largest_component_width_fraction = 0.05;
        let mut fourth = first;
        fourth
            .diagnostics
            .outside_tonal_largest_component_width_fraction = 0.22;
        assert_eq!(
            join_leaf_recommendations(&[third, fourth]),
            join_leaf_recommendations(&[fourth, third])
        );
    }

    #[test]
    fn compact_pale_stamp_near_edge_still_vetoes_blank_page() {
        for (stamp_w, stamp_h) in [(24usize, 24usize), (24, 48)] {
            let (width, height) = (1_000usize, 1_000usize);
            let mut rgb = RgbImage::new(width, height, [230, 230, 230]);
            let mut gray = GrayImage::new(width, height, 230);
            for y in 480..(480 + stamp_h) {
                for x in 10..(10 + stamp_w) {
                    rgb.set(x, y, [250, 207, 231]);
                    gray.set(x, y, 223);
                }
            }
            let recommendation = classify(&gray, Some(&rgb));
            assert_ne!(
                recommendation.reason,
                OutputModeRecommendationReason::Blank,
                "stamp {stamp_w}x{stamp_h}"
            );
            assert!(
                recommendation.diagnostics.significant_color,
                "stamp {stamp_w}x{stamp_h}"
            );
            assert_eq!(
                recommendation.mode,
                OutputMode::Color,
                "stamp {stamp_w}x{stamp_h}"
            );
        }
    }
}
