use crate::clock::Instant;
use crate::{
    background::{normalize_illumination, smooth_for_binarization},
    calibration::{CalibrationConfig, PageCalibration},
    thin_strokes::restored_thin_strokes_with_paper,
    BinarizationMode, CleanupOptions, DespeckleLevel,
};
use scan_primitives::parallel::prelude::*;
use scan_primitives::{
    morphology::{
        dilate, erode_gray, morphological_gradient_gray, rectangular_gray_band_into,
        BandedGrayScratch,
    },
    threshold::{
        otsu_from_histogram, otsu_threshold, threshold_global, threshold_global_biased,
        threshold_local, threshold_local_biased, threshold_local_biased_excluding,
        threshold_local_multiscale_biased_excluding_for_consensus,
        threshold_local_multiscale_biased_for_consensus, LocalThreshold,
    },
    BinaryImage, ComponentMap, GrayImage,
};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::VecDeque, sync::OnceLock};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BinarizationStageTimings {
    pub preparation_ms: f64,
    pub thresholding_ms: f64,
    pub postprocess_ms: f64,
}

// Corpus calibration keeps Wolf below the 0.3 reference setting: 0.3 erased
// the Stage-B thin-stroke golden, while 0.2 retained it without adding noise.
const WOLF_K: f64 = 0.20;
const SAUVOLA_K: f64 = 0.34;
const WOLF_MINIMUM_PERCENTILE: f64 = 0.01;
const WOLF_HARD_INK: u8 = 48;
const WOLF_HARD_PAPER: u8 = 248;
const STROKE_EDGE_THRESHOLD: u16 = 24;
const TILE_PAPER_DELTA: u8 = 48;
const TILE_PAPER_FRACTION_FLOOR: f64 = 0.97;
const MIN_QUALIFYING_PAPER_TILES: usize = 4;
const UNIFORM_PAPER_MAXIMUM_RANGE: u8 = 8;
/// Local ink shallower than this is paper texture, whatever the page's depth.
const LOCAL_MIDPOINT_MIN_DEPTH: i16 = 24;
/// A mark at least this fraction of the page's ink depth below its paper is
/// print: a light dash or pencil note. Show-through and paper texture stay
/// far shallower (a tenth of the depth on the owner's 1915 book).
const LOCAL_MARK_DEPTH_FRACTION: f32 = 0.3;
/// Smallest window, in pixels, in which a mark's ink core is measured.
const LOCAL_INK_MIN_RADIUS: usize = 4;
/// Reach to a stroke's own core: across a hairline, short of the stem it meets.
const OWN_INK_RADIUS_MM: f64 = 0.25;
/// A hairline far shallower than the ink around it is cut this far toward its
/// own core instead, which keeps it whole without widening anything darker.
const OWN_CUT_DEPTH_FRACTION: f32 = 0.7;
/// Where the local cut sits between paper (0) and ink core (1). The printed
/// edge of a stroke wider than the scanner's blur is at one half; a hairline
/// narrower than the blur peaks only near that depth, so an exact half cut
/// breaks serifs and joins on soft scans. Cutting slightly toward paper keeps
/// them, while a wide stroke grows by about an eighth of the blur's width per
/// edge, inside the stroke-neutral tolerance.
const LOCAL_CUT_DEPTH_FRACTION: f32 = 0.45;
const FALLBACK_X_HEIGHT_AT_300_DPI_PX: f64 = 17.0;
const OCR_DARK_BACKGROUND_MIN_BORDER_COVERAGE: f64 = 0.85;
const OCR_DARK_BACKGROUND_BORDER_OFFSET: u8 = 48;
const OCR_DARK_BACKGROUND_MIN_HIGHLIGHT_DELTA: u8 = 96;
const OCR_DARK_BACKGROUND_THRESHOLD_FRACTION: f64 = 0.55;
const OCR_DARK_BACKGROUND_MIN_COMPONENT_AREA: usize = 24;
const OCR_DARK_BACKGROUND_MIN_HIGHLIGHT_SAMPLES: usize = 4;
// A rule is preserved only when the source itself contains a long, thin run
// of dark pixels. The geometry is intentionally shared with the render-side
// fallback, while the raw plane remains the authority for every candidate.
pub(crate) const RULE_RAW_DEPTH: u8 = 72;
const RULE_MINIMUM_SPAN_MM: f64 = 15.0;
// Running-head rules in the reference scans run up to ~3.5 mm; above
// 2 mm the aspect requirement tightens to 8:1 so short thick blocks
// (caption fragments, stamps) cannot ride the exemption.
const RULE_MAXIMUM_THICKNESS_MM: f64 = 4.0;
const RULE_THIN_THICKNESS_MM: f64 = 2.0;

// These are shared with the final bleed filter. A rescue may recover a raw
// candidate only when it has the same crisp-or-deep evidence that the final
// filter trusts for retaining a printed component. The filter still gets the
// last word, because a rescued component can merge with a shallow strike.
pub(crate) const BLEED_CRISPNESS_FLOOR: u16 = 32;
pub(crate) const BLEED_SHALLOW_DEPTH: u8 = 80;
const RESCUE_CANDIDATE_DEPTH: u8 = 24;
const RESCUE_ROW_SIGNAL_DEPTH: u8 = 24;
const RESCUE_ROW_SIGNAL_CRISPNESS: u16 = 18;
// Absolute raw threshold used only for locating the captured dark core whose
// immediately adjacent ring Wolf may have admitted as antialiasing.
const RESCUE_SOLID_DEPTH: u8 = 128;
// Must recognize captured healthy ink while leaving pale captured skeletons rescue-eligible.
const RESCUE_SOLID_CAPTURED_MEDIAN: u8 = 96;
// A missing structural stroke may defeat the solid-core skip only when it is
// materially below paper and lies beyond the captured ink's immediate halo.
const RESCUE_STRUCTURAL_DEPTH: u8 = 64;
// Wolf may admit a gray antialias halo around a fully captured dark core. The
// cap is applied only to components that satisfy the same two-sided solid-core
// evidence used to deny unnecessary faint-stroke rescue.
const WOLF_SOLID_STROKE_CEILING: u8 = 128;
// A deep-missing body must remain a substantial part of the nearby raw
// candidate field. This protects captured faint skeletons while allowing a
// few detached dark samples around an otherwise complete solid glyph.
const WOLF_SOLID_MAXIMUM_DEEP_MISSING_DENOMINATOR: usize = 4;

// These are the tracked stroke-weight oracle's calibration constants. The
// production guard deliberately uses the same component census, line grouping,
// 32 mm comparison population, and >1.6x decision boundary as the judge in
// scripts/diagnostics/stroke-weight-oracle. Keep this as the single owner of
// the Rust-side ridge-width measurement used by all three interventions below.
const STROKE_BUDGET_CALIBRATION_DPI: f64 = 300.0;
const STROKE_BUDGET_COMPONENT_AREA_MIN_PX: usize = 8;
const STROKE_BUDGET_COMPONENT_HEIGHT_MIN_PX_AT_300_DPI: f64 = 12.0;
const STROKE_BUDGET_COMPONENT_HEIGHT_MAX_PX_AT_300_DPI: f64 = 70.0;
const STROKE_BUDGET_COMPONENT_WIDTH_MIN_PX_AT_300_DPI: f64 = 2.0;
const STROKE_BUDGET_COMPONENT_WIDTH_MAX_PX_AT_300_DPI: f64 = 200.0;
const STROKE_BUDGET_LINE_CLUSTER_GAP_HEIGHT_FRACTION: f64 = 0.72;
const STROKE_BUDGET_MINIMUM_LINE_COMPONENTS: usize = 8;
// A quarter of a line over tolerance is systemic/bimodal evidence, not the
// sparse one-off weight defect this budget is allowed to rewrite.
const STROKE_BUDGET_SYSTEMIC_OFFENDER_DENOMINATOR: usize = 4;
const STROKE_BUDGET_LOCAL_WINDOW_MM: f64 = 32.0;
const STROKE_BUDGET_MINIMUM_LOCAL_COMPONENTS: usize = 7;
const STROKE_BUDGET_TOLERANCE_RATIO: f64 = 1.6;
/// Ridge widths are twice an integer chamfer distance, so measured values sit
/// on a 2-pixel lattice regardless of DPI, and odd true stroke widths inflate
/// by one pixel. A local budget is only meaningful where its tolerance margin
/// (median * (ratio - 1)) exceeds this quantization step; below that, one
/// lattice step reads as an offense and ordinary small print gets eroded.
const RIDGE_WIDTH_QUANTIZATION_STEP_PX: f64 = 2.0;
/// Fraction of a proposed rescue cluster allowed to touch already-captured
/// ink before the cluster is judged halo accretion rather than missing
/// stroke material.
const RESCUE_ACCRETION_FRACTION_CAP: f64 = 0.55;
/// A rescued cluster clear of captured ink must cover a full stop to be read
/// as a mark; a smaller one is a gray pixel in the gap between two letters.
const RESCUE_STANDALONE_MINIMUM_MM2: f64 = 0.12;

// OpenCV DIST_L2 with maskSize=5 is the oracle's distance transform. These
// documented chamfer weights reproduce it without introducing a second width
// proxy (maximum radius, run length, or area/extent) into the mechanism.
const DISTANCE_L2_5_CARDINAL: u32 = 65_536;
const DISTANCE_L2_5_DIAGONAL: u32 = 91_750;
const DISTANCE_L2_5_KNIGHT: u32 = 143_976;
const DISTANCE_L2_5_INFINITY: u32 = u32::MAX - DISTANCE_L2_5_KNIGHT;
const DISTANCE_L2_5_SCALE: f32 = 1.0 / 65_536.0;

#[derive(Clone, Debug)]
struct StrokeBudgetComponent {
    center_x: f64,
    center_y: f64,
    ridge_width_px: f64,
}

/// Minimum consecutive solid bars required to treat a run as a 1D barcode.
/// Standard linear barcodes carry at least 12 bars (Codabar 1-char = 12,
/// Code 128 1-char = 13, ITF 4-digit = 14, Code 39 1-char = 15, EAN-8 = 22,
/// EAN-13/UPC-A = 30), staying clear of short vertical punctuation/table marks.
const BARCODE_RUN_MINIMUM_BARS: usize = 12;
/// Maximum bar or baseline slant |dx/dy| (~7 degrees) tolerated for a slightly skewed scan.
const BARCODE_BAR_MAX_SLOPE: f64 = 0.12;
/// Narrow bars in a 1D barcode are distinctly taller than they are wide.
const BARCODE_MIN_HEIGHT_TO_NARROW_WIDTH: f64 = 2.2;
/// Widest bar or space relative to the narrow (1-module) bar width. Standard
/// 1D symbologies use up to 4 modules (Code 128, EAN/UPC, Code 93); the extra
/// margin covers +/- 1-2 px thresholding jitter on noisy scans.
const BARCODE_MAX_WIDTH_TO_NARROW_RATIO: f64 = 5.2;
const BARCODE_MAX_GAP_TO_NARROW_RATIO: f64 = 5.2;
const BARCODE_MAX_MEDIAN_GAP_TO_NARROW_RATIO: f64 = 2.8;
/// Upper bound on work-list steps spent splitting one stroke-budget line's
/// barcode candidate runs on internal gaps. Over the bound, strokes in the
/// over-budget run stay conservatively exempt so they are left unmodified.
const BARCODE_PARTITION_MAX_STEPS: usize = 64;

#[derive(Clone, Debug)]
struct StrokeBudgetLine {
    center_y: f64,
    intervention_enabled: bool,
    components: Vec<StrokeBudgetComponent>,
    excluded_x_ranges: Vec<(f64, f64)>,
}

#[derive(Clone, Debug)]
struct LineStrokeBudget {
    dpi: f64,
    minimum_component_area: usize,
    maximum_center_gap: f64,
    lines: Vec<StrokeBudgetLine>,
}

#[derive(Clone, Copy, Debug)]
struct LocalStrokeBudget {
    median_width_px: f64,
    maximum_width_px: f64,
}

#[derive(Clone, Copy, Debug)]
struct InitialStrokeBudgetOffender {
    label: u32,
    maximum_width_px: f64,
    before_width_px: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct LineStrokeBudgetInterventions {
    raster_width: usize,
    raster_height: usize,
    source_components_normalized: usize,
    source_pixels_removed: usize,
    source_components_unreachable: usize,
    smoothing_components_capped: usize,
    smoothing_pixels_suppressed: usize,
    rescue_components_capped: usize,
    rescue_bridge_components_capped: usize,
    rescue_pixels_suppressed: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StrokeBudgetAdditionStage {
    Smoothing,
    Rescue,
}

struct StrokeBudgetAnalysis {
    budget: Option<LineStrokeBudget>,
    offenders: Vec<InitialStrokeBudgetOffender>,
    map: ComponentMap,
    runs: scan_primitives::ComponentRuns,
    sums_x: Vec<u64>,
    sums_y: Vec<u64>,
    ridge_widths: Vec<f64>,
}

impl LineStrokeBudget {
    fn from_binary(
        source: &BinaryImage,
        dpi: f64,
    ) -> Option<(Self, Vec<InitialStrokeBudgetOffender>, ComponentMap)> {
        let analysis = Self::analyze_binary(source, dpi)?;
        Some((analysis.budget?, analysis.offenders, analysis.map))
    }

    fn analyze_binary(source: &BinaryImage, dpi: f64) -> Option<StrokeBudgetAnalysis> {
        if source.width() == 0 || source.height() == 0 {
            return None;
        }
        Self::analyze_binary_with_map(ComponentMap::from_binary(source), dpi)
    }

    fn analyze_binary_with_map(map: ComponentMap, dpi: f64) -> Option<StrokeBudgetAnalysis> {
        let runs = map.runs_by_component();
        let eligibility = stroke_budget_eligibility(dpi);
        let (sums_x, sums_y) = map.coordinate_sums_by_component();
        let mut ridge_widths = vec![f64::NAN; map.components().len() + 1];
        let mut measured = map
            .components()
            .par_chunks(64)
            .map_init(
                || (Vec::<u32>::new(), Vec::<u32>::new()),
                |(distances, ridge), chunk| {
                    let mut out = Vec::with_capacity(chunk.len());
                    for component in chunk {
                        let width = component.right - component.left + 1;
                        let height = component.bottom - component.top + 1;
                        if component.area < eligibility.minimum_area
                            || !(eligibility.minimum_height..=eligibility.maximum_height)
                                .contains(&height)
                            || !(eligibility.minimum_width..=eligibility.maximum_width)
                                .contains(&width)
                        {
                            continue;
                        }
                        let ridge_width_px = component_ridge_width_from_runs(
                            runs.runs_for(component.label),
                            component,
                            distances,
                            ridge,
                        );
                        if ridge_width_px <= 0.0 {
                            continue;
                        }
                        out.push((
                            component.label,
                            height,
                            StrokeBudgetComponent {
                                center_x: sums_x[component.label as usize] as f64
                                    / component.area as f64,
                                center_y: sums_y[component.label as usize] as f64
                                    / component.area as f64,
                                ridge_width_px,
                            },
                        ));
                    }
                    out
                },
            )
            .flatten()
            .collect::<Vec<_>>();
        for &(label, _, ref component) in &measured {
            ridge_widths[label as usize] = component.ridge_width_px;
        }
        if measured.len() < STROKE_BUDGET_MINIMUM_LINE_COMPONENTS {
            return Some(StrokeBudgetAnalysis {
                budget: None,
                offenders: Vec::new(),
                map,
                runs,
                sums_x,
                sums_y,
                ridge_widths,
            });
        }
        let mut heights = measured
            .iter()
            .map(|(_, height, _)| *height as f64)
            .collect::<Vec<_>>();
        let Some(median_height) = median_f64(&mut heights) else {
            return Some(StrokeBudgetAnalysis {
                budget: None,
                offenders: Vec::new(),
                map,
                runs,
                sums_x,
                sums_y,
                ridge_widths,
            });
        };
        let maximum_center_gap =
            (STROKE_BUDGET_LINE_CLUSTER_GAP_HEIGHT_FRACTION * median_height).max(2.0);
        measured.sort_by(|left, right| {
            left.2
                .center_y
                .total_cmp(&right.2.center_y)
                .then_with(|| left.2.center_x.total_cmp(&right.2.center_x))
        });
        let (grouped, group_medians) = group_stroke_budget_components(measured, maximum_center_gap);
        let mut lines = Vec::new();
        let mut offenders = Vec::new();
        let mut budget_scratch = Vec::new();
        for (mut group, center_y) in grouped.into_iter().zip(group_medians) {
            if group.len() < STROKE_BUDGET_MINIMUM_LINE_COMPONENTS {
                continue;
            }
            group.sort_by(|left, right| left.1.center_x.total_cmp(&right.1.center_x));
            let (barcode_exempt, excluded_x_ranges) =
                detect_barcode_runs_in_line(&group, &map, &runs);
            let kept_group: Vec<(u32, StrokeBudgetComponent)> = group
                .into_iter()
                .enumerate()
                .filter_map(|(index, item)| (!barcode_exempt[index]).then_some(item))
                .collect();
            if kept_group.len() < STROKE_BUDGET_MINIMUM_LINE_COMPONENTS {
                continue;
            }
            let components = kept_group
                .iter()
                .map(|(_, component)| component.clone())
                .collect::<Vec<_>>();
            let mut line = StrokeBudgetLine {
                center_y,
                intervention_enabled: true,
                components,
                excluded_x_ranges,
            };
            let mut line_offenders = Vec::new();
            for (label, component) in &kept_group {
                if let Some(local_budget) = local_stroke_budget_with_scratch(
                    &line,
                    component.center_x,
                    dpi,
                    &mut budget_scratch,
                ) {
                    if component.ridge_width_px > local_budget.maximum_width_px {
                        line_offenders.push(InitialStrokeBudgetOffender {
                            label: *label,
                            maximum_width_px: local_budget.maximum_width_px,
                            before_width_px: component.ridge_width_px,
                        });
                    }
                }
            }
            line.intervention_enabled = line_offenders
                .len()
                .saturating_mul(STROKE_BUDGET_SYSTEMIC_OFFENDER_DENOMINATOR)
                < kept_group.len();
            if line.intervention_enabled {
                offenders.extend(line_offenders);
            }
            lines.push(line);
        }
        let budget = (!lines.is_empty()).then_some(Self {
            dpi,
            minimum_component_area: eligibility.minimum_area,
            maximum_center_gap,
            lines,
        });
        Some(StrokeBudgetAnalysis {
            budget,
            offenders,
            map,
            runs,
            sums_x,
            sums_y,
            ridge_widths,
        })
    }

    #[cfg(test)]
    fn local_budget_at(&self, center_x: f64, center_y: f64) -> Option<LocalStrokeBudget> {
        let mut scratch = Vec::new();
        self.local_budget_at_with_scratch(center_x, center_y, &mut scratch)
    }

    fn local_budget_at_with_scratch(
        &self,
        center_x: f64,
        center_y: f64,
        scratch: &mut Vec<f64>,
    ) -> Option<LocalStrokeBudget> {
        let line = self
            .lines
            .iter()
            .filter(|line| line.intervention_enabled)
            .filter_map(|line| {
                let distance = (line.center_y - center_y).abs();
                (distance <= self.maximum_center_gap).then_some((line, distance))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))?
            .0;
        local_stroke_budget_with_scratch(line, center_x, self.dpi, scratch)
    }
}

fn group_stroke_budget_components(
    measured: Vec<(u32, usize, StrokeBudgetComponent)>,
    maximum_center_gap: f64,
) -> (Vec<Vec<(u32, StrokeBudgetComponent)>>, Vec<f64>) {
    // `measured` is sorted ascending by finite `center_y` and `maximum_center_gap >= 2.0`,
    // so `group_medians` remains strictly increasing and always <= the next `center_y`.
    // Therefore only the last group can ever be the closest match.
    let mut grouped = Vec::<Vec<(u32, StrokeBudgetComponent)>>::new();
    let mut group_medians = Vec::<f64>::new();
    for (label, _, component) in measured {
        let matches_last = group_medians
            .last()
            .is_some_and(|&center| (component.center_y - center).abs() <= maximum_center_gap);
        if matches_last {
            let index = grouped.len() - 1;
            let group = &mut grouped[index];
            group.push((label, component));
            // `measured` is sorted by `center_y` ascending, so every group stays
            // sorted by `center_y` and its median updates in O(1).
            let middle = group.len() / 2;
            group_medians[index] = if group.len().is_multiple_of(2) {
                (group[middle - 1].1.center_y + group[middle].1.center_y) * 0.5
            } else {
                group[middle].1.center_y
            };
        } else {
            group_medians.push(component.center_y);
            grouped.push(vec![(label, component)]);
        }
    }
    (grouped, group_medians)
}

fn local_stroke_budget_with_scratch(
    line: &StrokeBudgetLine,
    center_x: f64,
    dpi: f64,
    widths: &mut Vec<f64>,
) -> Option<LocalStrokeBudget> {
    if line
        .excluded_x_ranges
        .iter()
        .any(|&(left, right)| (left..=right).contains(&center_x))
    {
        return None;
    }
    let window_px = STROKE_BUDGET_LOCAL_WINDOW_MM * dpi.max(1.0) / 25.4;
    let start = line
        .components
        .partition_point(|component| (component.center_x - center_x) < -window_px);
    let end = line
        .components
        .partition_point(|component| (component.center_x - center_x) <= window_px);
    if end.saturating_sub(start) < STROKE_BUDGET_MINIMUM_LOCAL_COMPONENTS {
        return None;
    }
    widths.clear();
    widths.extend(
        line.components[start..end]
            .iter()
            .map(|component| component.ridge_width_px),
    );
    median_f64(widths)
        .filter(|median_width_px| {
            median_width_px * (STROKE_BUDGET_TOLERANCE_RATIO - 1.0)
                > RIDGE_WIDTH_QUANTIZATION_STEP_PX
        })
        .map(|median_width_px| LocalStrokeBudget {
            median_width_px,
            maximum_width_px: median_width_px * STROKE_BUDGET_TOLERANCE_RATIO,
        })
}

#[derive(Clone, Copy, Debug)]
struct BarcodeBar {
    group_index: usize,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
    center_x: f64,
    ref_y: f64,
    ref_cx: f64,
    slope: f64,
    height: usize,
    median_row_width: f64,
}

impl BarcodeBar {
    fn center_x_at(&self, y: f64) -> f64 {
        self.ref_cx + self.slope * (y - self.ref_y)
    }
}

/// Horizontal gap between two adjacent bars along their shared middle row so
/// skewed bars whose axis-aligned bounding boxes overlap still keep their true
/// positive module gap.
fn barcode_bar_gap(prev: BarcodeBar, curr: BarcodeBar) -> f64 {
    let band_top = prev.top.max(curr.top) as f64;
    let band_bottom = prev.bottom.min(curr.bottom) as f64;
    let shared_y = 0.5 * (band_top + band_bottom);
    (curr.center_x_at(shared_y) - prev.center_x_at(shared_y))
        - 0.5 * (prev.median_row_width + curr.median_row_width)
}

/// Detects horizontal 1D linear barcode runs within one stroke-budget line so
/// wide barcode bars are never eroded to match narrow bars.
///
/// Scope and limits: covers upright or mildly skewed (<= ~7 deg) horizontal 1D
/// barcodes with at least 12 distinct bars, including noisy scans and taller
/// EAN/UPC guard bars. Does not cover 2D barcodes (QR/DataMatrix/PDF417),
/// tiny <12-bar codes (such as 2-digit ITF), or heavily merged barcodes whose
/// bars fused into fewer than 12 components.
fn detect_barcode_runs_in_line(
    group: &[(u32, StrokeBudgetComponent)],
    map: &ComponentMap,
    runs: &scan_primitives::ComponentRuns,
) -> (Vec<bool>, Vec<(f64, f64)>) {
    let mut exempt = vec![false; group.len()];
    let mut excluded_x_ranges = Vec::new();
    if group.len() < BARCODE_RUN_MINIMUM_BARS {
        return (exempt, excluded_x_ranges);
    }
    let components = map.components();
    let mut widths_scratch = Vec::new();
    let mut centers_scratch = Vec::new();
    let mut candidates = Vec::new();
    let mut non_bars = Vec::new();
    for (group_index, &(label, _)) in group.iter().enumerate() {
        let component = &components[label as usize - 1];
        if let Some(bar) = analyze_barcode_bar(
            group_index,
            component,
            runs.runs_for(label),
            &mut widths_scratch,
            &mut centers_scratch,
        ) {
            candidates.push(bar);
        } else {
            non_bars.push((
                component.left,
                component.right,
                component.top,
                component.bottom,
            ));
        }
    }
    if candidates.len() < BARCODE_RUN_MINIMUM_BARS {
        return (exempt, excluded_x_ranges);
    }
    let mut mid_ys: Vec<f64> = candidates
        .iter()
        .map(|bar| 0.5 * (bar.top + bar.bottom) as f64)
        .collect();
    if let Some(line_mid_y) = median_f64(&mut mid_ys) {
        candidates.sort_by(|left, right| {
            left.center_x_at(line_mid_y)
                .total_cmp(&right.center_x_at(line_mid_y))
        });
    }

    // Partition candidate bars into contiguous horizontal runs, breaking on
    // wide gaps, vertical misalignment, or an intervening non-bar glyph at the
    // same vertical band (while ignoring digits sitting purely below the bars).
    let mut remaining_partition_steps = BARCODE_PARTITION_MAX_STEPS;
    let mut run_start = 0usize;
    for index in 1..=candidates.len() {
        let split_here = if index == candidates.len() {
            true
        } else {
            let prev = candidates[index - 1];
            let curr = candidates[index];
            let min_height = prev.height.min(curr.height);
            let max_top_step = (0.18 * min_height as f64).round().max(3.0) as usize;
            let max_bottom_step = (0.30 * min_height as f64).round().max(4.0) as usize;
            let gap = barcode_bar_gap(prev, curr);
            let separated = gap < -0.5 || gap > min_height.max(4) as f64;
            let inline_non_bar = !separated && {
                let band_top = prev.top.max(curr.top);
                let band_bottom = prev.bottom.min(curr.bottom);
                let band_height = band_bottom.saturating_sub(band_top);
                let shared_y = 0.5 * (band_top + band_bottom) as f64;
                let prev_edge = prev.center_x_at(shared_y) + 0.5 * prev.median_row_width;
                let curr_edge = curr.center_x_at(shared_y) - 0.5 * curr.median_row_width;
                band_height > 0
                    && non_bars.iter().any(|&(nl, nr, nt, nb)| {
                        let nc = (nl + nr) as f64 * 0.5;
                        if nc < prev_edge || nc > curr_edge || nt >= band_bottom || nb <= band_top {
                            return false;
                        }
                        let overlap = band_bottom.min(nb).saturating_sub(band_top.max(nt));
                        overlap.saturating_mul(4) >= band_height
                    })
            };
            separated
                || inline_non_bar
                || curr.top.abs_diff(prev.top) > max_top_step
                || curr.bottom.abs_diff(prev.bottom) > max_bottom_step
        };
        if split_here {
            collect_valid_barcode_subruns(
                &candidates[run_start..index],
                &mut remaining_partition_steps,
                &mut exempt,
                &mut excluded_x_ranges,
            );
            run_start = index;
        }
    }
    (exempt, excluded_x_ranges)
}

fn analyze_barcode_bar(
    group_index: usize,
    component: &scan_primitives::Component,
    comp_runs: &[(u32, u32, u32)],
    widths: &mut Vec<f64>,
    centers: &mut Vec<(usize, f64)>,
) -> Option<BarcodeBar> {
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    if height < 8 || height * 4 < width * 3 {
        return None;
    }
    let trim = if height >= 10 {
        (height / 10).clamp(1, 3)
    } else {
        0
    };
    let interior_top = component.top + trim;
    let interior_bottom = component.bottom.saturating_sub(trim);
    if interior_bottom < interior_top + 3 {
        return None;
    }
    let interior_rows = interior_bottom - interior_top + 1;
    widths.clear();
    centers.clear();
    let mut cursor = 0usize;
    while cursor < comp_runs.len() {
        let y = comp_runs[cursor].0 as usize;
        let mut end = cursor + 1;
        while end < comp_runs.len() && comp_runs[end].0 as usize == y {
            end += 1;
        }
        if (interior_top..=interior_bottom).contains(&y) && end - cursor == 1 {
            let (_, x0, x1) = comp_runs[cursor];
            let run_width = (x1 - x0) as f64;
            widths.push(run_width);
            centers.push((y, (x0 + x1) as f64 * 0.5));
        }
        cursor = end;
    }
    let single_rows = widths.len();
    if single_rows * 10 < interior_rows * 9 || centers.len() < 4 {
        return None;
    }
    let mut sorted_widths = widths.clone();
    let median_row_width = median_f64(&mut sorted_widths)?;
    if median_row_width < 1.0 {
        return None;
    }
    let width_tol = (0.22 * median_row_width).max(1.25);
    let consistent_rows = widths
        .iter()
        .filter(|&&w| (w - median_row_width).abs() <= width_tol)
        .count();
    if consistent_rows * 20 < single_rows * 17 {
        return None;
    }
    let sample = (centers.len() / 4).clamp(1, 3);
    let top_y = centers[..sample]
        .iter()
        .map(|&(y, _)| y as f64)
        .sum::<f64>()
        / sample as f64;
    let top_cx = centers[..sample].iter().map(|&(_, cx)| cx).sum::<f64>() / sample as f64;
    let bot_slice = &centers[centers.len() - sample..];
    let bot_y = bot_slice.iter().map(|&(y, _)| y as f64).sum::<f64>() / sample as f64;
    let bot_cx = bot_slice.iter().map(|&(_, cx)| cx).sum::<f64>() / sample as f64;
    let slope = (bot_cx - top_cx) / (bot_y - top_y).max(1.0);
    if slope.abs() > BARCODE_BAR_MAX_SLOPE {
        return None;
    }
    let center_tol = (0.25 * median_row_width).max(1.5);
    let straight_rows = centers
        .iter()
        .filter(|&&(y, cx)| (cx - (top_cx + slope * (y as f64 - top_y))).abs() <= center_tol)
        .count();
    if straight_rows * 10 < centers.len() * 9 {
        return None;
    }
    let drift = (slope * height.saturating_sub(1) as f64).abs();
    let overhang_tol = (0.30 * median_row_width).max(2.2);
    if width as f64 > median_row_width + drift + overhang_tol {
        return None;
    }
    if (component.area as f64) < 0.78 * median_row_width * height as f64 {
        return None;
    }
    Some(BarcodeBar {
        group_index,
        left: component.left,
        right: component.right,
        top: component.top,
        bottom: component.bottom,
        center_x: (component.left + component.right) as f64 * 0.5,
        ref_y: top_y,
        ref_cx: top_cx,
        slope,
        height,
        median_row_width,
    })
}

fn mark_barcode_bars_exempt(
    run: &[BarcodeBar],
    exempt: &mut [bool],
    excluded_x_ranges: &mut Vec<(f64, f64)>,
) {
    if run.is_empty() {
        return;
    }
    for bar in run {
        exempt[bar.group_index] = true;
    }
    let min_left = run.iter().map(|bar| bar.left).min().unwrap() as f64;
    let max_right = run.iter().map(|bar| bar.right).max().unwrap() as f64 + 1.0;
    excluded_x_ranges.push((min_left, max_right));
}

fn collect_valid_barcode_subruns(
    initial_run: &[BarcodeBar],
    remaining_steps: &mut usize,
    exempt: &mut [bool],
    excluded_x_ranges: &mut Vec<(f64, f64)>,
) {
    if initial_run.len() < BARCODE_RUN_MINIMUM_BARS {
        return;
    }
    let mut pending = vec![initial_run];
    let mut widths = Vec::new();
    while let Some(run) = pending.pop() {
        if run.len() < BARCODE_RUN_MINIMUM_BARS {
            continue;
        }
        if *remaining_steps == 0 {
            // Over the step bound: leave every stroke in this candidate run
            // untouched instead of spending quadratic work or risking erosion.
            mark_barcode_bars_exempt(initial_run, exempt, excluded_x_ranges);
            return;
        }
        *remaining_steps -= 1;
        widths.clear();
        widths.extend(run.iter().map(|bar| bar.median_row_width));
        widths.sort_by(f64::total_cmp);
        let narrow_width = widths[widths.len() / 10];
        let max_allowed_gap = BARCODE_MAX_GAP_TO_NARROW_RATIO * narrow_width + 2.5;
        if let Some((split_idx, _)) = run
            .windows(2)
            .enumerate()
            .filter_map(|(index, pair)| {
                let gap = barcode_bar_gap(pair[0], pair[1]);
                (gap > max_allowed_gap).then_some((index + 1, gap))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
        {
            if run.len() - split_idx >= BARCODE_RUN_MINIMUM_BARS {
                pending.push(&run[split_idx..]);
            }
            if split_idx >= BARCODE_RUN_MINIMUM_BARS {
                pending.push(&run[..split_idx]);
            }
            continue;
        }
        if is_valid_barcode_run(run, narrow_width) {
            mark_barcode_bars_exempt(run, exempt, excluded_x_ranges);
        }
    }
}

fn is_valid_barcode_run(run: &[BarcodeBar], narrow_width: f64) -> bool {
    if run.len() < BARCODE_RUN_MINIMUM_BARS || narrow_width < 1.0 {
        return false;
    }
    let mut heights: Vec<f64> = run.iter().map(|bar| bar.height as f64).collect();
    let Some(median_height) = median_f64(&mut heights) else {
        return false;
    };
    if median_height < BARCODE_MIN_HEIGHT_TO_NARROW_WIDTH * narrow_width {
        return false;
    }
    let min_bar_width = (0.55 * narrow_width - 1.0).max(1.0);
    let max_bar_width = BARCODE_MAX_WIDTH_TO_NARROW_RATIO * narrow_width + 1.5;
    let mut wide_bars = 0usize;
    for bar in run {
        if !(min_bar_width..=max_bar_width).contains(&bar.median_row_width) {
            return false;
        }
        if bar.median_row_width >= 1.45 * narrow_width {
            wide_bars += 1;
        }
    }
    // Every standard 1D symbology carries multiple wide bars (start/stop + data).
    // Requiring at least two rejects uniform vertical-stem runs with one bloated glyph.
    if wide_bars < 2 {
        return false;
    }
    let mut gaps: Vec<f64> = run
        .windows(2)
        .map(|pair| barcode_bar_gap(pair[0], pair[1]).max(0.0))
        .collect();
    // In fixed-pitch text a swollen stem takes space from the next gap.
    // Check both left-aligned and centered glyphs before protecting the row.
    for alignment in [0.0, 0.5] {
        let advances = run.windows(2).zip(&gaps).map(|(pair, gap)| {
            let (a, b) = (pair[0].median_row_width, pair[1].median_row_width);
            gap + a + alignment * (b - a)
        });
        let min = advances.clone().fold(f64::INFINITY, f64::min);
        let max = advances.fold(0.0, f64::max);
        if max - min < 0.5 * narrow_width {
            return false;
        }
    }
    // Equal spaces between stems or rules are not evidence of a code, except
    // for bimodal uniform-gap symbologies such as Pharmacode (1:3 narrow/wide
    // bars separated by constant ~2-module spaces).
    gaps.sort_by(f64::total_cmp);
    let varied_gaps = gaps[gaps.len() - 2] - gaps[1] >= 0.5 * narrow_width;
    if !varied_gaps {
        let mut strict_narrow = 0usize;
        let mut strict_wide = 0usize;
        let bimodal = run.iter().all(|bar| {
            if bar.median_row_width <= 1.35 * narrow_width + 0.5 {
                strict_narrow += 1;
                true
            } else if bar.median_row_width >= 2.4 * narrow_width - 0.5 {
                strict_wide += 1;
                true
            } else {
                false
            }
        });
        let median_gap = gaps[gaps.len() / 2];
        let uniform_code_gaps =
            median_gap >= 1.25 * narrow_width - 0.5 && median_gap <= 2.6 * narrow_width + 1.0;
        if !(bimodal
            && strict_narrow >= 3
            && strict_wide >= 3
            && strict_wide * 4 >= run.len()
            && uniform_code_gaps)
        {
            return false;
        }
    }
    let Some(median_gap) = median_f64(&mut gaps) else {
        return false;
    };
    if median_gap > BARCODE_MAX_MEDIAN_GAP_TO_NARROW_RATIO * narrow_width + 2.0 {
        return false;
    }
    let end_sample = (run.len() / 4).clamp(1, 3);
    let mut start_tops: Vec<f64> = run[..end_sample].iter().map(|b| b.top as f64).collect();
    let mut end_tops: Vec<f64> = run[run.len() - end_sample..]
        .iter()
        .map(|b| b.top as f64)
        .collect();
    let (Some(start_top), Some(end_top)) = (median_f64(&mut start_tops), median_f64(&mut end_tops))
    else {
        return false;
    };
    let start_x = run[..end_sample].iter().map(|b| b.center_x).sum::<f64>() / end_sample as f64;
    let end_x = run[run.len() - end_sample..]
        .iter()
        .map(|b| b.center_x)
        .sum::<f64>()
        / end_sample as f64;
    let top_slope = (end_top - start_top) / (end_x - start_x).max(1.0);
    if top_slope.abs() > BARCODE_BAR_MAX_SLOPE {
        return false;
    }
    let top_tol = (0.12 * median_height).max(3.0);
    let mut bottom_offsets = Vec::with_capacity(run.len());
    for bar in run {
        let expected_top = start_top + top_slope * (bar.center_x - start_x);
        if (bar.top as f64 - expected_top).abs() > top_tol {
            return false;
        }
        bottom_offsets.push(bar.bottom as f64 - expected_top);
    }
    let mut sorted_bottoms = bottom_offsets.clone();
    let Some(median_bottom) = median_f64(&mut sorted_bottoms) else {
        return false;
    };
    let tight_bottom_tol = (0.12 * median_height).max(3.0);
    let guard_bottom_tol = (0.28 * median_height).max(4.0);
    let min_bottom = median_bottom - tight_bottom_tol;
    let max_bottom = median_bottom + guard_bottom_tol;
    let mut tight_bottom_count = 0usize;
    for offset in bottom_offsets {
        if !(min_bottom..=max_bottom).contains(&offset) {
            return false;
        }
        if (offset - median_bottom).abs() <= tight_bottom_tol {
            tight_bottom_count += 1;
        }
    }
    tight_bottom_count * 4 >= run.len() * 3
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StrokeBudgetEligibility {
    minimum_area: usize,
    minimum_height: usize,
    maximum_height: usize,
    minimum_width: usize,
    maximum_width: usize,
}

fn stroke_budget_eligibility(dpi: f64) -> StrokeBudgetEligibility {
    let scale = dpi.max(1.0) / STROKE_BUDGET_CALIBRATION_DPI;
    // Rust's round is half-away-from-zero. The Python oracle deliberately uses
    // the same rule; changing either side is covered by the conformance pin.
    StrokeBudgetEligibility {
        minimum_area: ((STROKE_BUDGET_COMPONENT_AREA_MIN_PX as f64) * (scale * scale).max(0.25))
            .round()
            .max(2.0) as usize,
        minimum_height: (STROKE_BUDGET_COMPONENT_HEIGHT_MIN_PX_AT_300_DPI * scale)
            .round()
            .max(1.0) as usize,
        maximum_height: (STROKE_BUDGET_COMPONENT_HEIGHT_MAX_PX_AT_300_DPI * scale)
            .round()
            .max(1.0) as usize,
        minimum_width: (STROKE_BUDGET_COMPONENT_WIDTH_MIN_PX_AT_300_DPI * scale)
            .round()
            .max(1.0) as usize,
        maximum_width: (STROKE_BUDGET_COMPONENT_WIDTH_MAX_PX_AT_300_DPI * scale)
            .round()
            .max(1.0) as usize,
    }
}

fn median_f64(values: &mut [f64]) -> Option<f64> {
    let len = values.len();
    if len == 0 {
        return None;
    }
    let middle = len / 2;
    let (_, &mut upper, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
    Some(if len.is_multiple_of(2) {
        let lower = values[..middle]
            .iter()
            .copied()
            .max_by(f64::total_cmp)
            .unwrap_or(upper);
        (lower + upper) * 0.5
    } else {
        upper
    })
}

fn binary_image_from_fn(
    width: usize,
    height: usize,
    mut predicate: impl FnMut(usize, usize) -> bool,
) -> BinaryImage {
    let mut output = BinaryImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            if predicate(x, y) {
                output.set(x, y, true);
            }
        }
    }
    output
}

fn component_ridge_width(source: &BinaryImage, map: &ComponentMap, label: u32) -> f64 {
    let Some(component) = map.components().get(label as usize - 1) else {
        return 0.0;
    };
    let mut distances = Vec::new();
    let mut ridge = Vec::new();
    component_ridge_width_with_scratch(source, map, component, &mut distances, &mut ridge)
}

fn component_ridge_width_from_runs(
    component_runs: &[(u32, u32, u32)],
    component: &scan_primitives::Component,
    distances: &mut Vec<u32>,
    ridge: &mut Vec<u32>,
) -> f64 {
    if component_runs.is_empty() {
        return 0.0;
    }
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    let padded_width = width + RIDGE_PADDING * 2;
    let padded_height = height + RIDGE_PADDING * 2;
    let len = padded_width * padded_height;
    // `distances` is kept all-zero across calls by clearing only the written
    // runs below, avoiding a full bounding-box `memset` on sparse glyphs.
    if distances.len() < len {
        distances.resize(len, 0);
    }
    let grid = &mut distances[..len];
    let left = component.left;
    let top = component.top;
    // Any component with `min(width, height) < 65_000` has max chamfer distance
    // <= `65_000 * 65_536 + 143_976 < u32::MAX`, so wrapping adds cannot overflow.
    let no_overflow = width.min(height) < 65_000;

    // Forward chamfer pass directly over sorted runs: every read is strictly
    // prior in raster order (either already computed or 0 for background).
    for &(ry, rx0, rx1) in component_runs {
        let y = (ry as usize).wrapping_sub(top).wrapping_add(RIDGE_PADDING);
        let x0 = (rx0 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let x1 = (rx1 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let (head, cur_tail) = grid.split_at_mut(y.wrapping_mul(padded_width));
        let cur = &mut cur_tail[..padded_width];
        let row_m1 =
            &head[y.wrapping_sub(1).wrapping_mul(padded_width)..y.wrapping_mul(padded_width)];
        let row_m2 = &head[y.wrapping_sub(2).wrapping_mul(padded_width)
            ..y.wrapping_sub(1).wrapping_mul(padded_width)];
        let mut prev = cur[x0.wrapping_sub(1)];
        let m1_win = &row_m1[x0.wrapping_sub(2)..x1.wrapping_add(2)];
        let m2_win = &row_m2[x0.wrapping_sub(1)..x1.wrapping_add(1)];
        if no_overflow {
            for ((dst, m1), m2) in cur[x0..x1]
                .iter_mut()
                .zip(m1_win.windows(5))
                .zip(m2_win.windows(3))
            {
                let d = prev
                    .min(m1[2])
                    .wrapping_add(DISTANCE_L2_5_CARDINAL)
                    .min(m1[1].min(m1[3]).wrapping_add(DISTANCE_L2_5_DIAGONAL))
                    .min(
                        m1[0]
                            .min(m2[0])
                            .min(m2[2])
                            .min(m1[4])
                            .wrapping_add(DISTANCE_L2_5_KNIGHT),
                    );
                *dst = d;
                prev = d;
            }
        } else {
            for ((dst, m1), m2) in cur[x0..x1]
                .iter_mut()
                .zip(m1_win.windows(5))
                .zip(m2_win.windows(3))
            {
                let d = prev
                    .min(m1[2])
                    .saturating_add(DISTANCE_L2_5_CARDINAL)
                    .min(m1[1].min(m1[3]).saturating_add(DISTANCE_L2_5_DIAGONAL))
                    .min(
                        m1[0]
                            .min(m2[0])
                            .min(m2[2])
                            .min(m1[4])
                            .saturating_add(DISTANCE_L2_5_KNIGHT),
                    );
                *dst = d;
                prev = d;
            }
        }
    }

    // Backward chamfer pass in exact reverse raster order over the runs.
    for &(ry, rx0, rx1) in component_runs.iter().rev() {
        let y = (ry as usize).wrapping_sub(top).wrapping_add(RIDGE_PADDING);
        let x0 = (rx0 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let x1 = (rx1 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let (cur_head, tail) = grid.split_at_mut(y.wrapping_add(1).wrapping_mul(padded_width));
        let cur = &mut cur_head
            [y.wrapping_mul(padded_width)..y.wrapping_add(1).wrapping_mul(padded_width)];
        let row_p1 = &tail[..padded_width];
        let row_p2 = &tail[padded_width..padded_width.wrapping_mul(2)];
        let mut next_val = cur[x1];
        let p1_win = &row_p1[x0.wrapping_sub(2)..x1.wrapping_add(2)];
        let p2_win = &row_p2[x0.wrapping_sub(1)..x1.wrapping_add(1)];
        if no_overflow {
            for ((dst, p1), p2) in cur[x0..x1]
                .iter_mut()
                .zip(p1_win.windows(5))
                .zip(p2_win.windows(3))
                .rev()
            {
                let existing = *dst;
                let d = next_val
                    .min(p1[2])
                    .wrapping_add(DISTANCE_L2_5_CARDINAL)
                    .min(p1[1].min(p1[3]).wrapping_add(DISTANCE_L2_5_DIAGONAL))
                    .min(
                        p1[0]
                            .min(p2[0])
                            .min(p2[2])
                            .min(p1[4])
                            .wrapping_add(DISTANCE_L2_5_KNIGHT),
                    );
                let out = existing.min(d);
                *dst = out;
                next_val = out;
            }
        } else {
            for ((dst, p1), p2) in cur[x0..x1]
                .iter_mut()
                .zip(p1_win.windows(5))
                .zip(p2_win.windows(3))
                .rev()
            {
                let existing = *dst;
                let d = next_val
                    .min(p1[2])
                    .saturating_add(DISTANCE_L2_5_CARDINAL)
                    .min(p1[1].min(p1[3]).saturating_add(DISTANCE_L2_5_DIAGONAL))
                    .min(
                        p1[0]
                            .min(p2[0])
                            .min(p2[2])
                            .min(p1[4])
                            .saturating_add(DISTANCE_L2_5_KNIGHT),
                    );
                let out = existing.min(d);
                *dst = out;
                next_val = out;
            }
        }
    }

    // Extract 3x3 ridge maxima directly over the runs using branchless neighbor max.
    ridge.clear();
    for &(ry, rx0, rx1) in component_runs {
        let y = (ry as usize).wrapping_sub(top).wrapping_add(RIDGE_PADDING);
        let x0 = (rx0 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let x1 = (rx1 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let prev =
            &grid[y.wrapping_sub(1).wrapping_mul(padded_width)..y.wrapping_mul(padded_width)];
        let curr =
            &grid[y.wrapping_mul(padded_width)..y.wrapping_add(1).wrapping_mul(padded_width)];
        let next = &grid[y.wrapping_add(1).wrapping_mul(padded_width)
            ..y.wrapping_add(2).wrapping_mul(padded_width)];
        for ((p, c), n) in prev[x0.wrapping_sub(1)..x1.wrapping_add(1)]
            .windows(3)
            .zip(curr[x0.wrapping_sub(1)..x1.wrapping_add(1)].windows(3))
            .zip(next[x0.wrapping_sub(1)..x1.wrapping_add(1)].windows(3))
        {
            let value = c[1];
            let max_nb = c[0]
                .max(c[2])
                .max(p[0].max(p[1]).max(p[2]))
                .max(n[0].max(n[1]).max(n[2]));
            if value >= max_nb {
                ridge.push(value);
            }
        }
    }

    // Restore scratch buffer to all-zero for the next component.
    for &(ry, rx0, rx1) in component_runs {
        let y = (ry as usize).wrapping_sub(top).wrapping_add(RIDGE_PADDING);
        let x0 = (rx0 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let x1 = (rx1 as usize)
            .wrapping_sub(left)
            .wrapping_add(RIDGE_PADDING);
        let row_offset = y.wrapping_mul(padded_width);
        grid[row_offset.wrapping_add(x0)..row_offset.wrapping_add(x1)].fill(0);
    }

    median_ridge_width_u32(ridge)
}

fn component_ridge_width_with_scratch(
    source: &BinaryImage,
    map: &ComponentMap,
    component: &scan_primitives::Component,
    distances: &mut Vec<u32>,
    ridge: &mut Vec<u32>,
) -> f64 {
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    let padded_width = width + RIDGE_PADDING * 2;
    let padded_height = height + RIDGE_PADDING * 2;
    distances.clear();
    distances.resize(padded_width * padded_height, 0);
    let mut has_black = false;
    for y in 0..height {
        let source_y = component.top + y;
        let row_offset = (y + RIDGE_PADDING) * padded_width + RIDGE_PADDING;
        for x in 0..width {
            let source_x = component.left + x;
            if source.get(source_x, source_y) && map.label_at(source_x, source_y) == component.label
            {
                distances[row_offset + x] = DISTANCE_L2_5_INFINITY;
                has_black = true;
            }
        }
    }
    if !has_black {
        return 0.0;
    }
    finish_component_ridge_width(distances, padded_width, padded_height, ridge)
}

fn finish_component_ridge_width(
    distances: &mut [u32],
    padded_width: usize,
    padded_height: usize,
    ridge: &mut Vec<u32>,
) -> f64 {
    relax_chamfer_distances(
        distances,
        padded_width,
        RIDGE_PADDING..padded_width - RIDGE_PADDING,
        RIDGE_PADDING..padded_height - RIDGE_PADDING,
    );
    ridge.clear();
    let col_start = RIDGE_PADDING;
    let col_end = padded_width - RIDGE_PADDING;
    for y in RIDGE_PADDING..padded_height - RIDGE_PADDING {
        let prev = &distances[(y - 1) * padded_width..y * padded_width];
        let curr = &distances[y * padded_width..(y + 1) * padded_width];
        let next = &distances[(y + 1) * padded_width..(y + 2) * padded_width];
        for x in col_start..col_end {
            let value = curr[x];
            if value == 0 {
                continue;
            }
            if value >= curr[x - 1]
                && value >= curr[x + 1]
                && value >= prev[x - 1]
                && value >= prev[x]
                && value >= prev[x + 1]
                && value >= next[x - 1]
                && value >= next[x]
                && value >= next[x + 1]
            {
                ridge.push(value);
            }
        }
    }
    median_ridge_width_u32(ridge)
}

fn median_ridge_width_u32(values: &mut [u32]) -> f64 {
    let len = values.len();
    if len == 0 {
        return 0.0;
    }
    let mid = len / 2;
    let (_, &mut upper, _) = values.select_nth_unstable(mid);
    if len.is_multiple_of(2) {
        let lower = values[..mid].iter().copied().max().unwrap_or(upper);
        (ridge_width_px(lower) + ridge_width_px(upper)) * 0.5
    } else {
        ridge_width_px(upper)
    }
}

const RIDGE_PADDING: usize = 2;

/// The component's L2.5 chamfer distance field, padded so every component
/// pixel has the two-pixel neighbourhood the masks read.
fn padded_component_distances(component: &BinaryImage) -> (Vec<u32>, usize, usize) {
    let width = component.width() + RIDGE_PADDING * 2;
    let height = component.height() + RIDGE_PADDING * 2;
    let mut distances = vec![0u32; width * height];
    for y in 0..component.height() {
        for x in 0..component.width() {
            if component.get(x, y) {
                distances[(y + RIDGE_PADDING) * width + x + RIDGE_PADDING] = DISTANCE_L2_5_INFINITY;
            }
        }
    }
    relax_chamfer_distances(
        &mut distances,
        width,
        RIDGE_PADDING..width - RIDGE_PADDING,
        RIDGE_PADDING..height - RIDGE_PADDING,
    );
    (distances, width, height)
}

/// The two chamfer passes over a window whose foreground holds the
/// infinity sentinel. Distances outside the window are read as final, so a
/// window holding every pixel an edit can change ends with the values a
/// pass over the whole field would give.
fn relax_chamfer_distances(
    distances: &mut [u32],
    width: usize,
    columns: std::ops::Range<usize>,
    rows: std::ops::Range<usize>,
) {
    let col_start = columns.start;
    let col_end = columns.end;
    if col_start >= col_end || rows.start >= rows.end {
        return;
    }
    for y in rows.clone() {
        let (head, cur_tail) = distances.split_at_mut(y.wrapping_mul(width));
        let cur = &mut cur_tail[..width];
        let row_m1 = &head[y.wrapping_sub(1).wrapping_mul(width)..y.wrapping_mul(width)];
        let row_m2 =
            &head[y.wrapping_sub(2).wrapping_mul(width)..y.wrapping_sub(1).wrapping_mul(width)];
        let mut prev = cur[col_start.wrapping_sub(1)];
        for ((dst, m1), m2) in cur[col_start..col_end]
            .iter_mut()
            .zip(row_m1[col_start.wrapping_sub(2)..col_end.wrapping_add(2)].windows(5))
            .zip(row_m2[col_start.wrapping_sub(1)..col_end.wrapping_add(1)].windows(3))
        {
            let cur_val = *dst;
            if cur_val != DISTANCE_L2_5_INFINITY {
                prev = cur_val;
                continue;
            }
            let d = prev
                .min(m1[2])
                .saturating_add(DISTANCE_L2_5_CARDINAL)
                .min(m1[1].min(m1[3]).saturating_add(DISTANCE_L2_5_DIAGONAL))
                .min(
                    m1[0]
                        .min(m2[0])
                        .min(m2[2])
                        .min(m1[4])
                        .saturating_add(DISTANCE_L2_5_KNIGHT),
                );
            *dst = d;
            prev = d;
        }
    }
    for y in rows.rev() {
        let (cur_head, tail) = distances.split_at_mut(y.wrapping_add(1).wrapping_mul(width));
        let cur = &mut cur_head[y.wrapping_mul(width)..y.wrapping_add(1).wrapping_mul(width)];
        let row_p1 = &tail[..width];
        let row_p2 = &tail[width..width.wrapping_mul(2)];
        let mut next_val = cur[col_end];
        for ((dst, p1), p2) in cur[col_start..col_end]
            .iter_mut()
            .zip(row_p1[col_start.wrapping_sub(2)..col_end.wrapping_add(2)].windows(5))
            .zip(row_p2[col_start.wrapping_sub(1)..col_end.wrapping_add(1)].windows(3))
            .rev()
        {
            let existing = *dst;
            if existing == 0 {
                next_val = 0;
                continue;
            }
            let d = next_val
                .min(p1[2])
                .saturating_add(DISTANCE_L2_5_CARDINAL)
                .min(p1[1].min(p1[3]).saturating_add(DISTANCE_L2_5_DIAGONAL))
                .min(
                    p1[0]
                        .min(p2[0])
                        .min(p2[2])
                        .min(p1[4])
                        .saturating_add(DISTANCE_L2_5_KNIGHT),
                );
            let out = existing.min(d);
            *dst = out;
            next_val = out;
        }
    }
}

/// The distance at a padded pixel when it is a ridge maximum of its 3x3
/// neighbourhood, otherwise zero.
#[inline]
fn ridge_value(distances: &[u32], width: usize, x: usize, y: usize) -> u32 {
    let row_m1 = &distances[(y - 1) * width..y * width];
    let row = &distances[y * width..(y + 1) * width];
    let value = row[x];
    if value == 0 {
        return 0;
    }
    let row_p1 = &distances[(y + 1) * width..(y + 2) * width];
    if value >= row[x - 1]
        && value >= row[x + 1]
        && value >= row_m1[x - 1]
        && value >= row_m1[x]
        && value >= row_m1[x + 1]
        && value >= row_p1[x - 1]
        && value >= row_p1[x]
        && value >= row_p1[x + 1]
    {
        value
    } else {
        0
    }
}

fn ridge_width_px(value: u32) -> f64 {
    f64::from(value as f32 * DISTANCE_L2_5_SCALE) * 2.0
}

#[cfg(test)]
fn ridge_width_of_isolated_component(component: &BinaryImage) -> f64 {
    if component.count_black() == 0 {
        return 0.0;
    }
    let (distances, width, height) = padded_component_distances(component);
    let mut ridge = Vec::new();
    for y in RIDGE_PADDING..height - RIDGE_PADDING {
        for x in RIDGE_PADDING..width - RIDGE_PADDING {
            let value = ridge_value(&distances, width, x, y);
            if value != 0 {
                ridge.push(ridge_width_px(value));
            }
        }
    }
    median_f64(&mut ridge).unwrap_or_default()
}

/// A component's distance field and ridge, kept current while boundary
/// pixels are removed one at a time. A removal lowers distances only within
/// the field's largest distance of the pixel, so the passes rerun on that
/// window and the ridge is retallied around it; measuring the whole
/// component after every removal cost a dense 600 DPI page over half a
/// second.
struct RidgeField {
    distances: Vec<u32>,
    width: usize,
    height: usize,
    ridge: Vec<u32>,
    ridge_counts: std::collections::BTreeMap<u32, usize>,
    ridge_total: usize,
    reach: usize,
    black: usize,
}

impl RidgeField {
    fn new(component: &BinaryImage) -> Self {
        let (distances, width, height) = padded_component_distances(component);
        let largest = distances.iter().copied().max().unwrap_or(0);
        let mut field = Self {
            reach: (largest / DISTANCE_L2_5_CARDINAL) as usize + 1,
            ridge: vec![0; distances.len()],
            distances,
            width,
            height,
            ridge_counts: std::collections::BTreeMap::new(),
            ridge_total: 0,
            black: component.count_black(),
        };
        field.retally_ridge(
            RIDGE_PADDING..width - RIDGE_PADDING,
            RIDGE_PADDING..height - RIDGE_PADDING,
        );
        field
    }

    /// Makes component pixel `(x, y)` paper.
    fn remove(&mut self, x: usize, y: usize) {
        let (x, y) = (x + RIDGE_PADDING, y + RIDGE_PADDING);
        if self.distances[y * self.width + x] == 0 {
            return;
        }
        self.distances[y * self.width + x] = 0;
        self.black -= 1;
        let window = |center: usize, size: usize, margin: usize| {
            center.saturating_sub(margin).max(RIDGE_PADDING)
                ..(center + margin + 1).min(size - RIDGE_PADDING)
        };
        let (columns, rows) = (
            window(x, self.width, self.reach),
            window(y, self.height, self.reach),
        );
        for row in rows.clone() {
            for column in columns.clone() {
                let distance = &mut self.distances[row * self.width + column];
                if *distance != 0 {
                    *distance = DISTANCE_L2_5_INFINITY;
                }
            }
        }
        relax_chamfer_distances(&mut self.distances, self.width, columns, rows);
        self.retally_ridge(
            window(x, self.width, self.reach + 1),
            window(y, self.height, self.reach + 1),
        );
    }

    fn retally_ridge(&mut self, columns: std::ops::Range<usize>, rows: std::ops::Range<usize>) {
        for y in rows {
            for x in columns.clone() {
                let index = y * self.width + x;
                let value = ridge_value(&self.distances, self.width, x, y);
                let previous = std::mem::replace(&mut self.ridge[index], value);
                if previous == value {
                    continue;
                }
                if previous != 0 {
                    let count = self.ridge_counts.entry(previous).or_default();
                    *count -= 1;
                    if *count == 0 {
                        self.ridge_counts.remove(&previous);
                    }
                    self.ridge_total -= 1;
                }
                if value != 0 {
                    *self.ridge_counts.entry(value).or_default() += 1;
                    self.ridge_total += 1;
                }
            }
        }
    }

    /// The median ridge width, as `ridge_width_of_isolated_component` measures it.
    fn width(&self) -> f64 {
        if self.black == 0 || self.ridge_total == 0 {
            return 0.0;
        }
        let nth = |rank: usize| {
            let mut seen = 0;
            for (&value, &count) in &self.ridge_counts {
                seen += count;
                if seen > rank {
                    return value;
                }
            }
            0
        };
        let middle = self.ridge_total / 2;
        if self.ridge_total.is_multiple_of(2) {
            (ridge_width_px(nth(middle - 1)) + ridge_width_px(nth(middle))) * 0.5
        } else {
            ridge_width_px(nth(middle))
        }
    }
}

fn establish_line_stroke_budget_with_map(
    source: &BinaryImage,
    map: Option<ComponentMap>,
    dpi: f64,
) -> (
    BinaryImage,
    Option<LineStrokeBudget>,
    LineStrokeBudgetInterventions,
) {
    let analysis = match map {
        Some(m) if source.width() > 0 && source.height() > 0 => {
            LineStrokeBudget::analyze_binary_with_map(m, dpi)
        }
        _ => LineStrokeBudget::analyze_binary(source, dpi),
    };
    let Some(analysis) = analysis else {
        let interventions = LineStrokeBudgetInterventions {
            raster_width: source.width(),
            raster_height: source.height(),
            ..LineStrokeBudgetInterventions::default()
        };
        return (source.clone(), None, interventions);
    };
    let Some(budget) = analysis.budget else {
        let interventions = LineStrokeBudgetInterventions {
            raster_width: source.width(),
            raster_height: source.height(),
            ..LineStrokeBudgetInterventions::default()
        };
        return (source.clone(), None, interventions);
    };
    establish_line_stroke_budget_from_parts(
        source,
        budget,
        &analysis.offenders,
        &analysis.map,
        &analysis.runs,
    )
}

fn establish_line_stroke_budget_from_parts(
    source: &BinaryImage,
    budget: LineStrokeBudget,
    offenders: &[InitialStrokeBudgetOffender],
    initial_map: &ComponentMap,
    runs: &scan_primitives::ComponentRuns,
) -> (
    BinaryImage,
    Option<LineStrokeBudget>,
    LineStrokeBudgetInterventions,
) {
    let mut normalized = source.clone();
    let mut interventions = LineStrokeBudgetInterventions {
        raster_width: source.width(),
        raster_height: source.height(),
        ..LineStrokeBudgetInterventions::default()
    };
    let normalized_offenders = offenders
        .par_iter()
        .map(|offender| {
            let component = initial_map.components().get(offender.label as usize - 1)?;
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            let mut isolated = BinaryImage::new(width, height);
            for &(ry, rx0, rx1) in runs.runs_for(offender.label) {
                let y = ry as usize - component.top;
                for x in rx0 as usize..rx1 as usize {
                    isolated.set(x - component.left, y, true);
                }
            }
            let result = normalize_offender_component(
                &isolated,
                offender.before_width_px,
                offender.maximum_width_px,
                budget.minimum_component_area,
                &topology_preserving_boundary_removal,
            );
            Some((offender, component, result))
        })
        .collect::<Vec<_>>();
    for entry in normalized_offenders {
        let Some((offender, component, result)) = entry else {
            continue;
        };
        let Some((isolated, removed, current_width)) = result else {
            interventions.source_components_unreachable += 1;
            continue;
        };
        interventions.source_components_normalized += 1;
        interventions.source_pixels_removed += removed;
        if current_width > offender.maximum_width_px {
            interventions.source_components_unreachable += 1;
        }
        for &(ry, rx0, rx1) in runs.runs_for(offender.label) {
            let source_y = ry as usize;
            let local_y = source_y - component.top;
            for source_x in rx0 as usize..rx1 as usize {
                if !isolated.get(source_x - component.left, local_y) {
                    normalized.set(source_x, source_y, false);
                }
            }
        }
    }
    (normalized, Some(budget), interventions)
}

fn line_stroke_budget_has_offenders(source: &BinaryImage, dpi: f64) -> bool {
    LineStrokeBudget::from_binary(source, dpi)
        .is_some_and(|(_, offenders, _)| !offenders.is_empty())
}

fn inactive_line_stroke_budget_interventions(
    source: &BinaryImage,
) -> LineStrokeBudgetInterventions {
    LineStrokeBudgetInterventions {
        raster_width: source.width(),
        raster_height: source.height(),
        ..LineStrokeBudgetInterventions::default()
    }
}

struct Pass1RescueReuse {
    retained: BinaryImage,
    additions: Option<(BinaryImage, BinaryImage)>,
}

#[derive(Default)]
struct FaintRescueCache {
    local_paper: Option<GrayImage>,
    raw_text_row_profile: Option<Vec<usize>>,
    candidates_empty: Option<bool>,
    components: Option<(ComponentMap, scan_primitives::ComponentRuns)>,
    row_signal: Option<Option<BinaryImage>>,
    pass1_rescue: Option<Pass1RescueReuse>,
}

#[allow(clippy::too_many_arguments)]
fn finish_thresholded_with_line_budget(
    thresholded: &BinaryImage,
    normalized: &GrayImage,
    raw_source: &GrayImage,
    options: &CleanupOptions,
    calibration: PageCalibration,
    picture_mask: Option<&BinaryImage>,
    precomputed_picture_owner: Option<&BinaryImage>,
    picture_owner_slot: Option<&mut Option<BinaryImage>>,
    text_vicinity: Option<&BinaryImage>,
    requested_mode: BinarizationMode,
    selected_mode: BinarizationMode,
    spread_fallback: bool,
    output_exclusion: Option<&BinaryImage>,
    raw_gradient_bounds: Option<&mut Option<RawGradientBounds>>,
    raw_paper_reference: Option<&mut Option<u8>>,
    capture_detail: bool,
) -> (BinaryImage, bool, LineStrokeBudgetInterventions) {
    let mut local_paper_reference = None;
    let paper_slot = raw_paper_reference.unwrap_or(&mut local_paper_reference);
    // The midpoint cut still drops the faintest hairlines. Restore them
    // before despeckling, so a glyph's stems and joins stay one component.
    // The local thresholds keep such hairlines themselves.
    let completed = (selected_mode == BinarizationMode::Otsu).then(|| {
        thresholded.or(&restored_thin_strokes_with_paper(
            thresholded,
            raw_source,
            calibration,
            capture_detail,
            Some(paper_slot),
        ))
    });
    let thresholded = completed.as_ref().unwrap_or(thresholded);
    let mut local_picture_owner = None;
    let picture_slot = picture_owner_slot.unwrap_or(&mut local_picture_owner);
    let mut local_gradient_bounds = None;
    let gradient_slot = raw_gradient_bounds.unwrap_or(&mut local_gradient_bounds);
    let mut rescue_cache = FaintRescueCache::default();
    let mut preview_interventions = inactive_line_stroke_budget_interventions(thresholded);
    // Shadowed bindings would stay alive to the end of the function, so each
    // dead stage is moved out or dropped before the next one allocates.
    let mut reuse_pass1 = PostprocessReuse::default();
    let (postprocessed, preview_fallback) = postprocess_binary_with_diagnostics_and_raw_budgeted(
        thresholded,
        Some(normalized),
        Some(raw_source),
        options,
        calibration,
        None,
        &mut preview_interventions,
        Some(paper_slot),
        Some(&mut reuse_pass1),
    );
    let rescued = rescue_component_scoped_faint_strokes_budgeted(
        &postprocessed,
        raw_source,
        picture_mask,
        precomputed_picture_owner,
        Some(picture_slot),
        text_vicinity,
        None,
        requested_mode,
        selected_mode,
        options.dpi,
        spread_fallback,
        None,
        false,
        &mut preview_interventions,
        Some(gradient_slot),
        Some(paper_slot),
        Some(&mut rescue_cache),
    );
    drop(postprocessed);
    let preview = without_exclusion(rescued, output_exclusion);
    if !line_stroke_budget_has_offenders(&preview, options.dpi) {
        return (preview, preview_fallback, preview_interventions);
    }
    drop(preview);

    let (source, budget, mut interventions) = establish_line_stroke_budget_with_map(
        thresholded,
        reuse_pass1.source_components.take(),
        options.dpi,
    );
    let (postprocessed, fallback) = if interventions.source_components_normalized == 0
        && reuse_pass1.smoothed_candidate.is_some()
    {
        drop(source);
        let despeckled = reuse_pass1.despeckled.take();
        let despeckled_ref = despeckled.as_ref().unwrap_or(thresholded);
        let smoothed_candidate = reuse_pass1.smoothed_candidate.take().unwrap();
        let preserved_rules = reuse_pass1.preserved_rules.take();
        let smoothed = cap_added_ink_to_stroke_budget(
            despeckled_ref,
            smoothed_candidate,
            None,
            budget.as_ref(),
            StrokeBudgetAdditionStage::Smoothing,
            &mut interventions,
        );
        drop(despeckled);
        let output = match preserved_rules {
            Some(rules) => smoothed.or(&rules),
            None => smoothed,
        };
        (output, preview_fallback)
    } else {
        drop(reuse_pass1);
        let res = postprocess_binary_with_diagnostics_and_raw_budgeted(
            &source,
            Some(normalized),
            Some(raw_source),
            options,
            calibration,
            budget.as_ref(),
            &mut interventions,
            Some(paper_slot),
            None,
        );
        drop(source);
        res
    };
    let can_reuse_pass1_rescue = interventions.source_components_normalized == 0
        && interventions.smoothing_pixels_suppressed == 0
        && rescue_cache.pass1_rescue.is_some();
    let rescued = if can_reuse_pass1_rescue {
        drop(postprocessed);
        let pass1 = rescue_cache.pass1_rescue.take().unwrap();
        drop(rescue_cache);
        match pass1.additions {
            Some((rescued, source_supported_rescued)) => {
                let candidate = pass1.retained.or(&rescued);
                cap_added_ink_to_stroke_budget(
                    &pass1.retained,
                    candidate,
                    Some(&source_supported_rescued),
                    budget.as_ref(),
                    StrokeBudgetAdditionStage::Rescue,
                    &mut interventions,
                )
            }
            None => pass1.retained,
        }
    } else {
        rescue_cache.pass1_rescue = None;
        let res = rescue_component_scoped_faint_strokes_budgeted(
            &postprocessed,
            raw_source,
            picture_mask,
            precomputed_picture_owner,
            Some(picture_slot),
            text_vicinity,
            None,
            requested_mode,
            selected_mode,
            options.dpi,
            spread_fallback,
            budget.as_ref(),
            false,
            &mut interventions,
            Some(gradient_slot),
            Some(paper_slot),
            Some(&mut rescue_cache),
        );
        drop(postprocessed);
        drop(rescue_cache);
        res
    };
    let mut output = without_exclusion(rescued, output_exclusion);
    if let Some(final_analysis) = LineStrokeBudget::analyze_binary(&output, options.dpi) {
        if let Some(final_budget) = final_analysis.budget {
            if !final_analysis.offenders.is_empty() {
                let (normalized, _, final_interventions) = establish_line_stroke_budget_from_parts(
                    &output,
                    final_budget,
                    &final_analysis.offenders,
                    &final_analysis.map,
                    &final_analysis.runs,
                );
                interventions.source_components_normalized +=
                    final_interventions.source_components_normalized;
                interventions.source_pixels_removed += final_interventions.source_pixels_removed;
                interventions.source_components_unreachable +=
                    final_interventions.source_components_unreachable;
                output = normalized;
            }
        }
    }
    (output, fallback, interventions)
}

fn without_exclusion(image: BinaryImage, exclusion: Option<&BinaryImage>) -> BinaryImage {
    match exclusion {
        Some(mask) => image.into_subtract(mask),
        None => image,
    }
}

fn normalize_offender_component<F>(
    component: &BinaryImage,
    before_width_px: f64,
    maximum_width_px: f64,
    minimum_component_area: usize,
    can_remove: &F,
) -> Option<(BinaryImage, usize, f64)>
where
    F: Fn(&BinaryImage, usize, usize) -> bool,
{
    let before_topology = binary_topology_signature(component);
    let before_sub_floor = component_count_below_area(component, minimum_component_area);
    let mut candidate = component.clone();
    let mut removed = 0usize;
    let mut current_width = before_width_px;
    while current_width > maximum_width_px {
        let (removed_in_ring, measured_width) = erode_one_topology_preserving_boundary_ring(
            &mut candidate,
            maximum_width_px,
            can_remove,
        );
        if removed_in_ring == 0 {
            break;
        }
        removed += removed_in_ring;
        current_width = measured_width;
    }
    if removed == 0 {
        return None;
    }
    // The simple-point predicate is the primary topology guarantee. Keep a
    // whole-component release-build backstop so a future predicate regression
    // can only make an offender unreachable, never publish a split or hole.
    if before_topology != binary_topology_signature(&candidate)
        || component_count_below_area(&candidate, minimum_component_area) > before_sub_floor
    {
        return None;
    }
    Some((candidate, removed, current_width))
}

fn erode_one_topology_preserving_boundary_ring<F>(
    component: &mut BinaryImage,
    target_width_px: f64,
    can_remove: &F,
) -> (usize, f64)
where
    F: Fn(&BinaryImage, usize, usize) -> bool,
{
    let mut boundary = Vec::new();
    for y in 0..component.height() {
        for x in 0..component.width() {
            if !component.get(x, y) {
                continue;
            }
            let touches_paper = x == 0
                || y == 0
                || x + 1 == component.width()
                || y + 1 == component.height()
                || !component.get(x - 1, y)
                || !component.get(x + 1, y)
                || !component.get(x, y - 1)
                || !component.get(x, y + 1);
            if touches_paper {
                boundary.push((x, y));
            }
        }
    }
    let mut removed = 0usize;
    let mut field = RidgeField::new(component);
    for (x, y) in boundary {
        if component.get(x, y) && can_remove(component, x, y) {
            component.set(x, y, false);
            field.remove(x, y);
            removed += 1;
            let current_width = field.width();
            if current_width <= target_width_px {
                return (removed, current_width);
            }
        }
    }
    (removed, field.width())
}

fn topology_preserving_boundary_removal(component: &BinaryImage, x: usize, y: usize) -> bool {
    let mut pattern = 0u16;
    for offset_y in 0..3isize {
        for offset_x in 0..3isize {
            let sample_x = x as isize + offset_x - 1;
            let sample_y = y as isize + offset_y - 1;
            if sample_x >= 0
                && sample_y >= 0
                && sample_x < component.width() as isize
                && sample_y < component.height() as isize
                && component.get(sample_x as usize, sample_y as usize)
            {
                pattern |= 1 << (offset_y * 3 + offset_x);
            }
        }
    }
    let neighbor_count = (pattern & !(1 << 4)).count_ones();
    if pattern & (1 << 4) == 0 || neighbor_count < 2 {
        return false;
    }
    let changed = pattern & !(1 << 4);
    neighborhood_component_count(pattern, true, true)
        == neighborhood_component_count(changed, true, true)
        && neighborhood_component_count(pattern, false, false)
            == neighborhood_component_count(changed, false, false)
}

fn binary_topology_signature(source: &BinaryImage) -> (usize, usize) {
    let ink_components = ComponentMap::from_binary(source).components().len();
    let padded = binary_image_from_fn(source.width() + 2, source.height() + 2, |x, y| {
        x == 0
            || y == 0
            || x == source.width() + 1
            || y == source.height() + 1
            || !source.get(x - 1, y - 1)
    });
    let paper_components = ComponentMap::from_binary(&padded).components().len();
    (ink_components, paper_components.saturating_sub(1))
}

fn component_count_below_area(source: &BinaryImage, minimum_area: usize) -> usize {
    ComponentMap::from_binary(source)
        .components()
        .iter()
        .filter(|component| component.area < minimum_area)
        .count()
}

fn cap_added_ink_to_stroke_budget(
    base: &BinaryImage,
    candidate: BinaryImage,
    source_supported_additions: Option<&BinaryImage>,
    budget: Option<&LineStrokeBudget>,
    stage: StrokeBudgetAdditionStage,
    interventions: &mut LineStrokeBudgetInterventions,
) -> BinaryImage {
    let Some(budget) = budget else {
        return candidate;
    };
    assert_eq!(
        (base.width(), base.height()),
        (candidate.width(), candidate.height())
    );
    assert!(source_supported_additions.is_none_or(|mask| {
        mask.width() == candidate.width() && mask.height() == candidate.height()
    }));
    let adds_ink = candidate
        .words()
        .iter()
        .zip(base.words())
        .any(|(&c, &b)| (c & !b) != 0);
    if !adds_ink {
        return candidate;
    }
    let Some(analysis) = LineStrokeBudget::analyze_binary(&candidate, budget.dpi) else {
        return candidate;
    };
    let map = analysis.map;
    let runs = analysis.runs;
    let sums_x = analysis.sums_x;
    let sums_y = analysis.sums_y;
    let ridge_widths = analysis.ridge_widths;
    let comparison_budget = analysis.budget.as_ref().unwrap_or(budget);
    let mut capped_components = 0usize;
    let mut capped_pixels = 0usize;
    let component_caps = map
        .components()
        .par_chunks(64)
        .map_init(
            || (Vec::<u32>::new(), Vec::<u32>::new(), Vec::<f64>::new()),
            |(distances, ridge, widths_scratch), chunk| {
                let mut out = Vec::new();
                for component in chunk {
                    let label_idx = component.label as usize;
                    let center_x = sums_x[label_idx] as f64 / component.area as f64;
                    let center_y = sums_y[label_idx] as f64 / component.area as f64;
                    let Some(local_budget) = comparison_budget.local_budget_at_with_scratch(
                        center_x,
                        center_y,
                        widths_scratch,
                    ) else {
                        continue;
                    };
                    let precomputed_width = ridge_widths[label_idx];
                    if !precomputed_width.is_nan()
                        && precomputed_width <= local_budget.maximum_width_px
                    {
                        continue;
                    }
                    let comp_runs = runs.runs_for(component.label);
                    let mut has_added = false;
                    let mut has_base = false;
                    for &(ry, rx0, rx1) in comp_runs {
                        let start = rx0 as usize;
                        let end = rx1 as usize;
                        let row_words = base.row_words(ry as usize);
                        let first = start >> 5;
                        let last = (end - 1) >> 5;
                        let left_mask = u32::MAX >> (start & 31);
                        let end_off = end & 31;
                        let right_mask = if end_off == 0 {
                            u32::MAX
                        } else {
                            u32::MAX << (32 - end_off)
                        };
                        if first == last {
                            let mask = left_mask & right_mask;
                            let w = row_words[first];
                            has_base |= (w & mask) != 0;
                            has_added |= (!w & mask) != 0;
                        } else {
                            let wf = row_words[first];
                            has_base |= (wf & left_mask) != 0;
                            has_added |= (!wf & left_mask) != 0;
                            for &w in &row_words[first + 1..last] {
                                has_base |= w != 0;
                                has_added |= w != u32::MAX;
                            }
                            let wl = row_words[last];
                            has_base |= (wl & right_mask) != 0;
                            has_added |= (!wl & right_mask) != 0;
                        }
                        if has_added && has_base {
                            break;
                        }
                    }
                    if !has_added || !has_base {
                        continue;
                    }
                    let candidate_width = if !precomputed_width.is_nan() {
                        precomputed_width
                    } else {
                        component_ridge_width_from_runs(comp_runs, component, distances, ridge)
                    };
                    // The cap is an offender guard, not a normalizer. A line/component
                    // already within the oracle's >1.6x tolerance is bit-for-bit untouched.
                    if candidate_width <= local_budget.maximum_width_px {
                        continue;
                    }
                    let width = component.right - component.left + 1;
                    let height = component.bottom - component.top + 1;
                    let mut added = 0usize;
                    let mut isolated_candidate = BinaryImage::new(width, height);
                    let mut base_overlap = BinaryImage::new(width, height);
                    let mut protected_overlap = BinaryImage::new(width, height);
                    for &(ry, rx0, rx1) in comp_runs {
                        let y = ry as usize;
                        let local_y = y - component.top;
                        for x in rx0 as usize..rx1 as usize {
                            let local_x = x - component.left;
                            isolated_candidate.set(local_x, local_y, true);
                            if base.get(x, y) {
                                base_overlap.set(local_x, local_y, true);
                            } else {
                                added += 1;
                                if source_supported_additions.is_some_and(|mask| mask.get(x, y)) {
                                    protected_overlap.set(local_x, local_y, true);
                                }
                            }
                        }
                    }
                    let base_map = ComponentMap::from_binary(&base_overlap);
                    let base_width = base_map
                        .components()
                        .iter()
                        .map(|base_component| {
                            component_ridge_width(&base_overlap, &base_map, base_component.label)
                        })
                        .fold(0.0f64, f64::max);
                    // A merge can evade the ridge cap when two already complete glyphs have
                    // the same maximum ridge as the merged silhouette. Above tolerance,
                    // reject that bridge rather than directionally shaving both glyphs.
                    let rescue_crosses_full_weight = stage == StrokeBudgetAdditionStage::Rescue
                        && base_map.components().len() > 1
                        && base_width >= local_budget.median_width_px
                        && candidate_width >= base_width;
                    let protect_source_support = stage == StrokeBudgetAdditionStage::Rescue
                        && base_width < local_budget.median_width_px;
                    let mut capped = isolated_candidate.clone();
                    let mut removed = 0usize;
                    if base_width >= local_budget.maximum_width_px || rescue_crosses_full_weight {
                        for y in 0..height {
                            for x in 0..width {
                                if capped.get(x, y)
                                    && !base_overlap.get(x, y)
                                    && !(protect_source_support && protected_overlap.get(x, y))
                                {
                                    capped.set(x, y, false);
                                    removed += 1;
                                }
                            }
                        }
                    } else {
                        let (trimmed, reached_budget) = trim_added_ink_to_budget(
                            &mut capped,
                            &base_overlap,
                            protect_source_support.then_some(&protected_overlap),
                            local_budget.maximum_width_px,
                        );
                        removed = trimmed;
                        // When ordinary additions cannot be brought within tolerance by
                        // simple-point trimming, fall back to the base delta. The fragment
                        // floor below rejects that fallback if it would detach debris.
                        // Source-supported faint rescue is different: keep every protected
                        // pixel and publish only safe pale-shell trimming.
                        if !reached_budget && !protect_source_support {
                            if base_width < local_budget.maximum_width_px {
                                capped = base_overlap.clone();
                                removed = added;
                            } else {
                                continue;
                            }
                        }
                    }
                    if removed == 0 {
                        continue;
                    }
                    let before_sub_floor = component_count_below_area(
                        &isolated_candidate,
                        comparison_budget.minimum_component_area,
                    );
                    if component_count_below_area(&capped, comparison_budget.minimum_component_area)
                        > before_sub_floor
                    {
                        if !rescue_crosses_full_weight
                            || base_width >= local_budget.maximum_width_px
                        {
                            continue;
                        }
                        capped = isolated_candidate.clone();
                        let (trimmed, reached_budget) = trim_added_ink_to_budget(
                            &mut capped,
                            &base_overlap,
                            None,
                            local_budget.maximum_width_px,
                        );
                        if !reached_budget
                            || component_count_below_area(
                                &capped,
                                comparison_budget.minimum_component_area,
                            ) > before_sub_floor
                        {
                            continue;
                        }
                        removed = trimmed;
                    }
                    out.push((
                        component,
                        isolated_candidate,
                        capped,
                        removed,
                        rescue_crosses_full_weight,
                    ));
                }
                out
            },
        )
        .flatten()
        .collect::<Vec<_>>();
    let mut output = candidate;
    for (component, isolated_candidate, capped, removed, rescue_crosses_full_weight) in
        component_caps
    {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        capped_components += 1;
        capped_pixels += removed;
        if rescue_crosses_full_weight {
            interventions.rescue_bridge_components_capped += 1;
        }
        for y in 0..height {
            for x in 0..width {
                if isolated_candidate.get(x, y) && !capped.get(x, y) {
                    output.set(component.left + x, component.top + y, false);
                }
            }
        }
    }
    match stage {
        StrokeBudgetAdditionStage::Smoothing => {
            interventions.smoothing_components_capped += capped_components;
            interventions.smoothing_pixels_suppressed += capped_pixels;
        }
        StrokeBudgetAdditionStage::Rescue => {
            interventions.rescue_components_capped += capped_components;
            interventions.rescue_pixels_suppressed += capped_pixels;
        }
    }
    if capped_components == 0 {
        return output;
    }
    output
}

fn trim_added_ink_to_budget(
    candidate: &mut BinaryImage,
    base: &BinaryImage,
    protected: Option<&BinaryImage>,
    maximum_width_px: f64,
) -> (usize, bool) {
    let mut removed = 0usize;
    let mut field = RidgeField::new(candidate);
    let mut current_width = field.width();
    while current_width > maximum_width_px {
        let mut boundary = Vec::new();
        for y in 0..candidate.height() {
            for x in 0..candidate.width() {
                if !candidate.get(x, y)
                    || base.get(x, y)
                    || protected.is_some_and(|mask| mask.get(x, y))
                {
                    continue;
                }
                let touches_paper = x == 0
                    || y == 0
                    || x + 1 == candidate.width()
                    || y + 1 == candidate.height()
                    || !candidate.get(x - 1, y)
                    || !candidate.get(x + 1, y)
                    || !candidate.get(x, y - 1)
                    || !candidate.get(x, y + 1);
                if touches_paper {
                    boundary.push((x, y));
                }
            }
        }
        let before_ring = removed;
        for (x, y) in boundary {
            if candidate.get(x, y)
                && !base.get(x, y)
                && topology_preserving_boundary_removal(candidate, x, y)
            {
                candidate.set(x, y, false);
                field.remove(x, y);
                removed += 1;
                current_width = field.width();
                if current_width <= maximum_width_px {
                    return (removed, true);
                }
            }
        }
        if removed == before_ring {
            break;
        }
        current_width = field.width();
    }
    (removed, current_width <= maximum_width_px)
}

/// Raw Auto-routing measurements from the canonical, at-most-256px routing
/// sample. These values intentionally describe the decision basis rather than
/// the working-resolution raster that receives the selected threshold.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BinarizationDiagnostics {
    pub route: BinarizationMode,
    pub robust_contrast: f64,
    pub illumination_deviation: f64,
    pub edge_density: f64,
    pub estimated_stroke_width_px: f64,
    pub dark_border_coverage: f64,
    pub otsu_adaptive_agreement: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spread_plan: Option<SpreadBinarizationPlanDiagnostics>,
    // Actual base-page decision, not a fresh classification of a detail crop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capture_detail_applied: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpreadBinarizationPlanDiagnostics {
    pub route: BinarizationMode,
    pub threshold_anchor: u8,
    pub threshold_radius: usize,
    pub stroke_width_anchor_px: f64,
    pub x_height_anchor_px: f64,
    pub document_anchor: bool,
    pub joint_candidate_route: BinarizationMode,
    pub left_candidate_route: BinarizationMode,
    pub right_candidate_route: BinarizationMode,
    pub decision: SpreadBinarizationPlanDecision,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SpreadBinarizationPlanDecision {
    SharedJoint,
    PerLeafAnchorDrift,
    PerLeafRadiusDrift,
    PerLeafFaintInkDrift,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SpreadBinarizationPlan {
    route: BinarizationMode,
    threshold_anchor: u8,
    threshold_radius: usize,
    x_height_anchor_px: f64,
    route_diagnostics: BinarizationDiagnostics,
    diagnostics: SpreadBinarizationPlanDiagnostics,
}

impl SpreadBinarizationPlan {
    pub(crate) fn diagnostics(self) -> BinarizationDiagnostics {
        let mut diagnostics = self.route_diagnostics;
        diagnostics.route = self.route;
        diagnostics.spread_plan = Some(self.diagnostics);
        diagnostics
    }

    pub(crate) fn uses_per_leaf_fallback(self) -> bool {
        self.diagnostics.decision != SpreadBinarizationPlanDecision::SharedJoint
    }

    pub(crate) fn at_dpi(mut self, dpi: f64, calibration: PageCalibration) -> Self {
        let threshold_radius =
            threshold_radius_for_x_height_at_dpi(self.x_height_anchor_px, dpi, calibration);
        self.threshold_radius = threshold_radius;
        self.diagnostics.threshold_radius = threshold_radius;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SpreadBinarizationPlans {
    pub left: SpreadBinarizationPlan,
    pub right: SpreadBinarizationPlan,
}

impl SpreadBinarizationPlans {
    pub(crate) fn for_half(
        self,
        half: crate::domain::geometry::PageHalf,
    ) -> SpreadBinarizationPlan {
        match half {
            crate::domain::geometry::PageHalf::Left => self.left,
            crate::domain::geometry::PageHalf::Right => self.right,
            crate::domain::geometry::PageHalf::Full => self.left,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BwResult {
    pub normalized: GrayImage,
    pub binary: BinaryImage,
    pub mode: BinarizationMode,
}

pub fn clean_black_and_white(source: &GrayImage, options: &CleanupOptions) -> BwResult {
    clean_black_and_white_with_calibration_config(source, options, CalibrationConfig::default())
}

#[doc(hidden)]
pub fn clean_black_and_white_with_calibration_config(
    source: &GrayImage,
    options: &CleanupOptions,
    calibration_config: CalibrationConfig,
) -> BwResult {
    let normalized = if options.normalize_illumination {
        normalize_illumination(source, options.dpi)
    } else {
        source.clone()
    };
    let calibration = PageCalibration::estimate(&normalized, options.dpi, calibration_config);
    let (binary, mode) =
        binarize_normalized_calibrated(&normalized, source, options, calibration, None, None);
    BwResult {
        normalized,
        binary,
        mode,
    }
}

/// Binarizes an already illumination-normalized image. Keeping normalization out of
/// this step lets callers resample gray tones exactly once before thresholding.
pub fn binarize_normalized(
    normalized: &GrayImage,
    options: &CleanupOptions,
) -> (BinaryImage, BinarizationMode) {
    let calibration =
        PageCalibration::estimate(normalized, options.dpi, CalibrationConfig::default());
    binarize_normalized_calibrated(normalized, normalized, options, calibration, None, None)
}

fn binarize_normalized_calibrated(
    normalized: &GrayImage,
    raw_source: &GrayImage,
    options: &CleanupOptions,
    calibration: PageCalibration,
    picture_mask: Option<&BinaryImage>,
    text_vicinity: Option<&BinaryImage>,
) -> (BinaryImage, BinarizationMode) {
    let threshold_input = smooth_for_binarization(normalized, options.dpi);
    let diagnostics = resolve_binarization_diagnostics(&threshold_input, options);
    let mode = diagnostics.route;
    (
        binarize_with_mode(
            threshold_input,
            normalized,
            raw_source,
            options,
            mode,
            calibration,
            picture_mask,
            text_vicinity,
        ),
        mode,
    )
}

pub(crate) struct BinarizationInput<'a> {
    pub normalized: &'a GrayImage,
    pub raw_source: &'a GrayImage,
    pub routing_diagnostics: BinarizationDiagnostics,
    pub global_threshold_source: Option<&'a GrayImage>,
    pub options: &'a CleanupOptions,
    pub calibration: PageCalibration,
    pub picture_mask: Option<&'a BinaryImage>,
    pub text_vicinity: Option<&'a BinaryImage>,
    pub spread_plan: Option<&'a SpreadBinarizationPlan>,
    pub detect_dark_background: bool,
}

pub(crate) struct RawGradientBounds {
    pub gradient: GrayImage,
}

pub(crate) fn raw_gradient_radius(dpi: f64) -> usize {
    (dpi * 0.12 / 25.4).round().clamp(1.0, 4.0) as usize
}

pub(crate) fn compute_raw_gradient_bounds(raw: &GrayImage, dpi: f64) -> RawGradientBounds {
    let radius = raw_gradient_radius(dpi);
    RawGradientBounds {
        gradient: morphological_gradient_gray(raw, radius, radius),
    }
}

#[cfg(test)]
pub(crate) fn binarize_normalized_with_diagnostics(
    input: BinarizationInput<'_>,
) -> (
    BinaryImage,
    BinarizationDiagnostics,
    bool,
    BinarizationStageTimings,
) {
    binarize_normalized_with_diagnostics_shared(input, None, None, None)
}

// Four observations combine here: a mostly white form can have substantial
// paper shading yet very little edge density, its fine printed gaps still
// carry contrast, and ordinary clipping already turns its reliable dark core
// black. Apply only to the new one-bit raster's threshold input. Keep the raw
// image for every subsequent source-support and ink-ownership decision.
fn use_soft_scan_detail(options: &CleanupOptions, diagnostics: &BinarizationDiagnostics) -> bool {
    // A photo placed at one pixel per PDF point may be measured at 300 DPI
    // for physical windows. Use its original placement here, not that
    // provisional density, without changing the calibration of genuine scans.
    let source_placement_dpi = options.source_dpi() / options.placement_scale;
    options.binarization == BinarizationMode::Auto
        && options.output_mode == crate::OutputMode::Bw
        && options.explicitly_requested_bw
        && options.normalize_illumination
        && !options.ocr_mode
        && !options.source_has_bilevel_layer
        && !options.trusted_mrc_source_available
        && (72.0..=240.0).contains(&source_placement_dpi)
        && diagnostics.robust_contrast >= 28.0
        && diagnostics.estimated_stroke_width_px <= 2.0
        && diagnostics.illumination_deviation >= 2.5
        && (0.04..=0.19).contains(&diagnostics.edge_density)
        && diagnostics.dark_border_coverage < 0.12
        && diagnostics.otsu_adaptive_agreement < 0.94
}

pub(crate) fn soft_capture_detail_enabled(
    options: &CleanupOptions,
    diagnostics: &BinarizationDiagnostics,
    source: &GrayImage,
    spread_plan: Option<&SpreadBinarizationPlan>,
) -> bool {
    diagnostics.route == BinarizationMode::Otsu
        && spread_plan.is_none()
        && source.width().saturating_mul(source.height()) <= 8_000_000
        // Detail requests replay a trusted base leaf, not the original page
        // overrides. A fresh render owns proof of explicit B&W selection.
        && options.capture_detail_replay.unwrap_or_else(|| {
            use_soft_scan_detail(options, diagnostics)
        })
}

/// A short pen stroke may belong to a long rule. Looking only at the
/// surviving fraction of that component can miss the entire pen stroke.
/// Allow a one-pixel change to an edge, but keep any more distant original
/// ink and its original joining pixels. Dilation only selects pixels from
/// the ordinary final output; it never paints a new halo around the marks.
pub(crate) fn conserve_soft_capture_marks(
    candidate: &BinaryImage,
    reference: &BinaryImage,
) -> BinaryImage {
    let missing = reference.subtract(&dilate(candidate, 1, 1));
    let joins = dilate(&missing, 1, 1).and(reference);
    let mut conserved = candidate.or(&joins);
    reconnect_small_stroke_tips(&mut conserved, reference);
    conserved
}

/// A one-pixel neighborhood can account for every foreground sample and
/// still break an arch into two stems. Only bridge separate narrow fragments
/// at a tip, never a gap inside a connected letter. The old final raster
/// must contain the entire short cross-stroke, including both endpoints.
fn reconnect_small_stroke_tips(ink: &mut BinaryImage, reference: &BinaryImage) {
    let map = ComponentMap::from_binary(ink);
    let mut previous = None;
    map.for_each_run(|y, start, end, label| {
        let Some((row, gap, left_label)) = previous.replace((y, end, label)) else {
            return;
        };
        // Both ends of a gap can be within one pixel of surviving ink.
        if row != y || label == left_label || start - gap > 2 {
            return;
        }
        let left = &map.components()[left_label as usize - 1];
        let right = &map.components()[label as usize - 1];
        let height = left.bottom.max(right.bottom) + 1 - left.top.min(right.top);
        let width = left.right.max(right.right) + 1 - left.left.min(right.left);
        let wider_stem = (left.right + 1 - left.left).max(right.right + 1 - right.left);
        // One small glyph, not two complete letters or a fleck. At least
        // one side is no heavier than a two-pixel stem at this height.
        if height > 18
            || 4 * width > 5 * height
            || 3 * wider_stem > 2 * height
            || left.area.min(right.area) > 2 * height
            || (left.bottom + 1 - left.top).min(right.bottom + 1 - right.top) < 4
            || (y != left.top.max(right.top) && y != left.bottom.min(right.bottom))
            || !(gap - 1..=start).all(|x| reference.get(x, y))
        {
            return;
        }
        for x in gap..start {
            ink.set(x, y, true);
        }
    });
}

/// Reconstruct contrast at the native one-bit sampling grid. A rounded
/// separable [1,4,6,4,1] blur supplies a local reference; the bounded detail
/// term leaves smooth shade and JPEG-level noise alone and cannot change
/// geometry, the original raster, or the output representation.
fn sharpen_capture_detail(source: &GrayImage) -> GrayImage {
    fn binomial(a: u8, b: u8, c: u8, d: u8, e: u8) -> u8 {
        ((u16::from(a) + 4 * u16::from(b) + 6 * u16::from(c) + 4 * u16::from(d) + u16::from(e) + 8)
            / 16) as u8
    }
    let width = source.width();
    let height = source.height();
    if width < 5 || height < 5 {
        return source.clone();
    }
    let mut blur = GrayImage::new(width, height, 0);
    blur.data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, out)| {
            let row = source.row(y);
            for (x, px) in out.iter_mut().enumerate() {
                *px = binomial(
                    row[x.saturating_sub(2)],
                    row[x.saturating_sub(1)],
                    row[x],
                    row[(x + 1).min(width - 1)],
                    row[(x + 2).min(width - 1)],
                );
            }
        });
    let mut sharp = GrayImage::new(width, height, 0);
    sharp
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, out)| {
            let a = blur.row(y.saturating_sub(2));
            let b = blur.row(y.saturating_sub(1));
            let c = blur.row(y);
            let d = blur.row((y + 1).min(height - 1));
            let e = blur.row((y + 2).min(height - 1));
            let source = source.row(y);
            for (x, px) in out.iter_mut().enumerate() {
                let raw = i16::from(source[x]);
                let detail = raw - i16::from(binomial(a[x], b[x], c[x], d[x], e[x]));
                let offset = if detail.abs() >= 4 {
                    (detail * 3 / 2).clamp(-42, 42)
                } else {
                    0
                };
                *px = (raw + offset).clamp(0, 255) as u8;
            }
        });
    sharp
}

pub(crate) fn binarize_normalized_with_diagnostics_shared(
    input: BinarizationInput<'_>,
    protected_picture_slot: Option<&mut Option<BinaryImage>>,
    raw_gradient_bounds: Option<&mut Option<RawGradientBounds>>,
    raw_paper_reference: Option<&mut Option<u8>>,
) -> (
    BinaryImage,
    BinarizationDiagnostics,
    bool,
    BinarizationStageTimings,
) {
    let BinarizationInput {
        normalized,
        raw_source,
        routing_diagnostics,
        global_threshold_source,
        options,
        calibration,
        picture_mask,
        text_vicinity,
        spread_plan,
        detect_dark_background,
    } = input;
    let mut timings = BinarizationStageTimings::default();
    let preparation_started = Instant::now();
    let mut diagnostics = spread_plan.map_or(routing_diagnostics, |plan| plan.diagnostics());
    timings.preparation_ms += preparation_started.elapsed().as_secs_f64() * 1_000.0;
    let dark_background_started = Instant::now();
    let dark_background_mask = if options.ocr_mode && detect_dark_background {
        dark_background_ocr_mask(raw_source)
    } else {
        None
    };
    timings.thresholding_ms += dark_background_started.elapsed().as_secs_f64() * 1_000.0;
    let dark_background = dark_background_mask.is_some();
    let capture_detail_started = Instant::now();
    let detail = global_threshold_source
        .filter(|source| soft_capture_detail_enabled(options, &diagnostics, source, spread_plan))
        .map(|source| {
            (
                sharpen_capture_detail(source),
                options
                    .normalize_illumination
                    .then(|| sharpen_capture_detail(normalized)),
            )
        });
    timings.preparation_ms += capture_detail_started.elapsed().as_secs_f64() * 1_000.0;
    let detail_applied = detail.is_some();
    diagnostics.capture_detail_applied = detail_applied;
    let binary = dark_background_mask.unwrap_or_else(|| {
        let threshold_input = (diagnostics.route != BinarizationMode::Otsu).then(|| {
            let prep_started = Instant::now();
            let smoothed = smooth_for_binarization(normalized, options.dpi);
            timings.preparation_ms += prep_started.elapsed().as_secs_f64() * 1_000.0;
            smoothed
        });
        let thresholding_started = Instant::now();
        let (threshold_gray, threshold_raw) = detail
            .as_ref()
            .map_or((normalized, global_threshold_source), |(raw, sharpened)| {
                (sharpened.as_ref().unwrap_or(normalized), Some(raw))
            });
        let binary = threshold_with_mode(
            threshold_input.as_ref(),
            threshold_gray,
            threshold_raw,
            options,
            diagnostics.route,
            calibration,
            spread_plan,
        );
        drop(threshold_input);
        timings.thresholding_ms += thresholding_started.elapsed().as_secs_f64() * 1_000.0;
        binary
    });
    drop(detail);
    let postprocess_started = Instant::now();
    let (binary, despeckle_fallback, _) = if dark_background {
        let interventions = inactive_line_stroke_budget_interventions(&binary);
        (binary, false, interventions)
    } else {
        finish_thresholded_with_line_budget(
            &binary,
            normalized,
            raw_source,
            options,
            calibration,
            picture_mask,
            None,
            protected_picture_slot,
            text_vicinity,
            options.binarization,
            diagnostics.route,
            should_rescue_spread_fallback(spread_plan, &diagnostics),
            None,
            raw_gradient_bounds,
            raw_paper_reference,
            detail_applied,
        )
    };
    timings.postprocess_ms += postprocess_started.elapsed().as_secs_f64() * 1_000.0;
    (binary, diagnostics, despeckle_fallback, timings)
}

/// Mixed-mode binarization with picture pixels omitted from threshold
/// statistics and held white through despeckling and morphological smoothing.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn binarize_normalized_with_diagnostics_excluding(
    normalized: &GrayImage,
    raw_source: &GrayImage,
    routing_diagnostics: BinarizationDiagnostics,
    global_threshold_source: Option<&GrayImage>,
    options: &CleanupOptions,
    calibration: PageCalibration,
    picture_mask: &BinaryImage,
    text_vicinity: Option<&BinaryImage>,
    spread_plan: Option<&SpreadBinarizationPlan>,
) -> (
    BinaryImage,
    BinarizationDiagnostics,
    bool,
    BinarizationStageTimings,
) {
    binarize_normalized_with_diagnostics_excluding_shared(
        normalized,
        raw_source,
        routing_diagnostics,
        global_threshold_source,
        options,
        calibration,
        picture_mask,
        None,
        text_vicinity,
        spread_plan,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn binarize_normalized_with_diagnostics_excluding_shared(
    normalized: &GrayImage,
    raw_source: &GrayImage,
    routing_diagnostics: BinarizationDiagnostics,
    global_threshold_source: Option<&GrayImage>,
    options: &CleanupOptions,
    calibration: PageCalibration,
    picture_mask: &BinaryImage,
    precomputed_picture_owner: Option<&BinaryImage>,
    text_vicinity: Option<&BinaryImage>,
    spread_plan: Option<&SpreadBinarizationPlan>,
    raw_gradient_bounds: Option<&mut Option<RawGradientBounds>>,
    raw_paper_reference: Option<&mut Option<u8>>,
) -> (
    BinaryImage,
    BinarizationDiagnostics,
    bool,
    BinarizationStageTimings,
) {
    let mut timings = BinarizationStageTimings::default();
    let preparation_started = Instant::now();
    assert_eq!(
        (normalized.width(), normalized.height()),
        (picture_mask.width(), picture_mask.height())
    );
    if let Some(source) = global_threshold_source {
        assert_eq!(
            (normalized.width(), normalized.height()),
            (source.width(), source.height())
        );
    }
    let protected_picture_mask = precomputed_picture_owner.map_or_else(
        || Cow::Owned(protected_picture_mask(picture_mask, options.dpi)),
        Cow::Borrowed,
    );
    let diagnostics = spread_plan.map_or(routing_diagnostics, |plan| plan.diagnostics());
    timings.preparation_ms += preparation_started.elapsed().as_secs_f64() * 1_000.0;
    let dark_background_started = Instant::now();
    let dark_background_mask = if options.ocr_mode {
        dark_background_ocr_mask(raw_source)
    } else {
        None
    }
    .map(|mask| mask.subtract(&protected_picture_mask))
    .filter(|mask| mask.count_black() > 0);
    timings.thresholding_ms += dark_background_started.elapsed().as_secs_f64() * 1_000.0;
    let dark_background = dark_background_mask.is_some();
    let binary = dark_background_mask.unwrap_or_else(|| {
        let threshold_input = (diagnostics.route != BinarizationMode::Otsu).then(|| {
            let prep_started = Instant::now();
            let mut masked_input = normalized.clone();
            let masked_width = masked_input.width();
            masked_input
                .data_mut()
                .par_chunks_mut(masked_width)
                .enumerate()
                .for_each(|(y, row)| {
                    for (x, value) in row.iter_mut().enumerate() {
                        if protected_picture_mask.get(x, y) {
                            *value = 255;
                        }
                    }
                });
            let smoothed = smooth_for_binarization(&masked_input, options.dpi);
            drop(masked_input);
            timings.preparation_ms += prep_started.elapsed().as_secs_f64() * 1_000.0;
            smoothed
        });
        let thresholding_started = Instant::now();
        let binary = threshold_with_mode_excluding(
            threshold_input.as_ref(),
            normalized,
            global_threshold_source,
            options,
            diagnostics.route,
            calibration,
            &protected_picture_mask,
            spread_plan,
        );
        drop(threshold_input);
        timings.thresholding_ms += thresholding_started.elapsed().as_secs_f64() * 1_000.0;
        binary
    });
    let postprocess_started = Instant::now();
    let (binary, despeckle_fallback, _) = if dark_background {
        let interventions = inactive_line_stroke_budget_interventions(&binary);
        (binary, false, interventions)
    } else {
        finish_thresholded_with_line_budget(
            &binary,
            normalized,
            raw_source,
            options,
            calibration,
            Some(picture_mask),
            Some(&protected_picture_mask),
            None,
            text_vicinity,
            options.binarization,
            diagnostics.route,
            should_rescue_spread_fallback(spread_plan, &diagnostics),
            Some(&protected_picture_mask),
            raw_gradient_bounds,
            raw_paper_reference,
            false,
        )
    };
    timings.postprocess_ms += postprocess_started.elapsed().as_secs_f64() * 1_000.0;
    (binary, diagnostics, despeckle_fallback, timings)
}

pub(crate) fn picture_protection_radius(dpi: f64) -> usize {
    (dpi * 0.35 / 25.4).round().clamp(1.0, 12.0) as usize
}

fn should_rescue_spread_fallback(
    spread_plan: Option<&SpreadBinarizationPlan>,
    diagnostics: &BinarizationDiagnostics,
) -> bool {
    let Some(plan) = spread_plan else {
        return false;
    };
    if !plan.uses_per_leaf_fallback() {
        return false;
    }

    // Local routes already have their own faint-stroke rescue. A divergent
    // Otsu leaf needs the same protection only when its evidence is sparse;
    // dense Otsu leaves must retain ordinary Otsu mass (the joint plan's
    // fallback rescue can otherwise add a visible amount of extra ink).
    matches!(
        diagnostics.route,
        BinarizationMode::Sauvola | BinarizationMode::Wolf
    ) || (diagnostics.route == BinarizationMode::Otsu && diagnostics.edge_density <= 0.32)
}

fn binarize_with_mode(
    threshold_input: GrayImage,
    normalized: &GrayImage,
    raw_source: &GrayImage,
    options: &CleanupOptions,
    mode: BinarizationMode,
    calibration: PageCalibration,
    picture_mask: Option<&BinaryImage>,
    text_vicinity: Option<&BinaryImage>,
) -> BinaryImage {
    let binary = threshold_with_mode(
        Some(&threshold_input),
        normalized,
        None,
        options,
        mode,
        calibration,
        None,
    );
    // The smoothed threshold input is dead once thresholded; free it before
    // postprocessing allocates its own full-page stages.
    drop(threshold_input);
    let (output, _, _) = finish_thresholded_with_line_budget(
        &binary,
        normalized,
        raw_source,
        options,
        calibration,
        picture_mask,
        None,
        None,
        text_vicinity,
        options.binarization,
        mode,
        false,
        None,
        None,
        None,
        false,
    );
    output
}

fn threshold_with_mode(
    threshold_input: Option<&GrayImage>,
    normalized: &GrayImage,
    global_threshold_source: Option<&GrayImage>,
    options: &CleanupOptions,
    mode: BinarizationMode,
    calibration: PageCalibration,
    spread_plan: Option<&SpreadBinarizationPlan>,
) -> BinaryImage {
    let radius = spread_plan.map_or_else(
        || calibration.threshold_radius(options.dpi),
        |plan| plan.threshold_radius,
    );
    let bias = i16::from(options.thickness) * crate::THICKNESS_GRAY_STEP;
    match mode {
        BinarizationMode::Otsu => {
            let source = global_threshold_source.unwrap_or(normalized);
            let decision = paper_ink_midpoint_threshold(source, None);
            let threshold = if decision.uniform_empty {
                decision.threshold
            } else {
                spread_plan.map_or(decision.threshold, |plan| plan.threshold_anchor)
            };
            if decision.uniform_empty {
                return threshold_global_biased(source, threshold, 0);
            }
            // When `global_threshold_source` is absent, `source` is `normalized`,
            // so a precomputed `threshold_input` is already `smooth_for_binarization(source, dpi)`.
            let precomputed_smoothed = global_threshold_source
                .is_none()
                .then_some(threshold_input)
                .flatten();
            threshold_local_midpoint(
                source,
                (options.normalize_illumination && global_threshold_source.is_some())
                    .then_some(normalized),
                precomputed_smoothed,
                None,
                options.dpi,
                radius,
                decision,
                threshold,
                bias,
            )
        }
        BinarizationMode::Sauvola => {
            let smoothed = threshold_input.map_or_else(
                || Cow::Owned(smooth_for_binarization(normalized, options.dpi)),
                Cow::Borrowed,
            );
            threshold_local_for_route(
                &smoothed,
                normalized,
                radius,
                LocalThreshold::Sauvola { k: SAUVOLA_K },
                bias,
                calibration,
                options.dpi,
                spread_plan.map(|plan| plan.threshold_radius),
                spread_plan.map(|plan| plan.x_height_anchor_px),
            )
        }
        BinarizationMode::Wolf | BinarizationMode::Auto => {
            let smoothed = threshold_input.map_or_else(
                || Cow::Owned(smooth_for_binarization(normalized, options.dpi)),
                Cow::Borrowed,
            );
            threshold_local_for_route(
                &smoothed,
                normalized,
                radius,
                LocalThreshold::Wolf {
                    k: WOLF_K,
                    deviation_floor: 2.0,
                    minimum_percentile: WOLF_MINIMUM_PERCENTILE,
                    hard_ink: WOLF_HARD_INK,
                    hard_paper: WOLF_HARD_PAPER,
                },
                bias,
                calibration,
                options.dpi,
                spread_plan.map(|plan| plan.threshold_radius),
                spread_plan.map(|plan| plan.x_height_anchor_px),
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn threshold_with_mode_excluding(
    threshold_input: Option<&GrayImage>,
    normalized: &GrayImage,
    global_threshold_source: Option<&GrayImage>,
    options: &CleanupOptions,
    mode: BinarizationMode,
    calibration: PageCalibration,
    picture_mask: &BinaryImage,
    spread_plan: Option<&SpreadBinarizationPlan>,
) -> BinaryImage {
    let radius = spread_plan.map_or_else(
        || calibration.threshold_radius(options.dpi),
        |plan| plan.threshold_radius,
    );
    let bias = i16::from(options.thickness) * crate::THICKNESS_GRAY_STEP;
    match mode {
        BinarizationMode::Otsu => {
            let source = global_threshold_source.unwrap_or(normalized);
            let decision = paper_ink_midpoint_threshold(source, Some(picture_mask));
            let threshold = if decision.uniform_empty {
                decision.threshold
            } else {
                spread_plan.map_or(decision.threshold, |plan| plan.threshold_anchor)
            };
            if decision.uniform_empty {
                return threshold_global_biased(source, threshold, 0).subtract(picture_mask);
            }
            threshold_local_midpoint(
                source,
                (options.normalize_illumination && global_threshold_source.is_some())
                    .then_some(normalized),
                None,
                Some(picture_mask),
                options.dpi,
                radius,
                decision,
                threshold,
                bias,
            )
        }
        BinarizationMode::Sauvola => {
            let threshold_input = threshold_input
                .expect("Sauvola picture-excluding route supplies masked smoothed input");
            threshold_local_for_route_excluding(
                threshold_input,
                normalized,
                picture_mask,
                radius,
                LocalThreshold::Sauvola { k: SAUVOLA_K },
                bias,
                calibration,
                options.dpi,
                spread_plan.map(|plan| plan.threshold_radius),
                spread_plan.map(|plan| plan.x_height_anchor_px),
            )
        }
        BinarizationMode::Wolf | BinarizationMode::Auto => {
            let threshold_input = threshold_input
                .expect("Wolf picture-excluding route supplies masked smoothed input");
            threshold_local_for_route_excluding(
                threshold_input,
                normalized,
                picture_mask,
                radius,
                LocalThreshold::Wolf {
                    k: WOLF_K,
                    deviation_floor: 2.0,
                    minimum_percentile: WOLF_MINIMUM_PERCENTILE,
                    hard_ink: WOLF_HARD_INK,
                    hard_paper: WOLF_HARD_PAPER,
                },
                bias,
                calibration,
                options.dpi,
                spread_plan.map(|plan| plan.threshold_radius),
                spread_plan.map(|plan| plan.x_height_anchor_px),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GlobalThresholdDecision {
    threshold: u8,
    uniform_empty: bool,
    /// The page's dominant paper and ink-core levels. Equal when the page
    /// has no measurable ink.
    paper: u8,
    ink_core: u8,
}

fn paper_ink_midpoint_threshold(
    image: &GrayImage,
    exclusion: Option<&BinaryImage>,
) -> GlobalThresholdDecision {
    let histogram = match exclusion {
        None => histogram_gray(image),
        Some(mask) => {
            assert_eq!(
                (image.width(), image.height()),
                (mask.width(), mask.height())
            );
            histogram_gray_excluding(image, mask)
        }
    };
    let total = histogram.iter().sum::<usize>();
    if total == 0 {
        return GlobalThresholdDecision {
            threshold: 127,
            uniform_empty: true,
            paper: 127,
            ink_core: 127,
        };
    }
    let darkest = histogram.iter().position(|&count| count > 0).unwrap_or(0) as u8;
    let lightest = histogram
        .iter()
        .rposition(|&count| count > 0)
        .unwrap_or(255) as u8;
    let darkest_end = usize::from(darkest).saturating_add(2).min(255);
    let darkest_three = histogram[usize::from(darkest)..=darkest_end]
        .iter()
        .sum::<usize>();
    // Otsu has no foreground class to separate on a normalized blank leaf.
    // A narrow range is not enough to prove that case: faint uniform print
    // can sit only a few levels below paper. The shortcut is valid only when
    // the dark end is itself the dominant paper class. Its exclusive
    // threshold must also bypass thickness bias or the paper class floods.
    if lightest.saturating_sub(darkest) <= UNIFORM_PAPER_MAXIMUM_RANGE
        && darkest_three.saturating_mul(5) >= total
    {
        return GlobalThresholdDecision {
            threshold: darkest,
            uniform_empty: true,
            paper: darkest,
            ink_core: darkest,
        };
    }
    let otsu = otsu_from_histogram(&histogram.map(|count| count as u64));
    let dark_count = histogram[..=otsu as usize].iter().sum::<usize>();
    if dark_count < 16 {
        return GlobalThresholdDecision {
            threshold: otsu,
            uniform_empty: false,
            paper: otsu,
            ink_core: otsu,
        };
    }
    let percentile = |rank: usize| {
        let mut cumulative = 0usize;
        histogram
            .iter()
            .position(|frequency| {
                cumulative += *frequency;
                cumulative > rank
            })
            .unwrap_or(255) as u8
    };
    // On clean uniform paper, the Otsu boundary is sensitive to how many
    // antialiased edge pixels happen to be present. Anchor the destructive
    // threshold at the physical paper/ink endpoints instead: a low quantile
    // of the Otsu-dark class estimates the ink core, while the page's 70th
    // percentile estimates its dominant paper. Their midpoint preserves the
    // 50% glyph boundary across paper shades and tints.
    let ink_core = percentile(dark_count.saturating_sub(1) / 10);
    let paper = percentile(total.saturating_sub(1) * 7 / 10);
    let threshold = if paper <= ink_core.saturating_add(8) {
        otsu
    } else {
        ((u16::from(ink_core) + u16::from(paper)) / 2) as u8
    };
    GlobalThresholdDecision {
        threshold,
        uniform_empty: false,
        paper,
        ink_core,
    }
}

/// Cuts each stroke between the paper and the ink core around it.
///
/// A scanned stroke's printed edge lies at the half-maximum between its paper
/// and its ink, so a cut there keeps the printed weight. The page-wide cut
/// is that midpoint only where the ink is as dark as the page's ink and the
/// paper as light as its paper: elsewhere a faint passage thins and a shaded
/// gutter fills. Here the paper is measured within `radius` of each pixel and
/// the ink core within a third of it, and the cut sits at
/// `LOCAL_CUT_DEPTH_FRACTION` of their distance, or at `OWN_CUT_DEPTH_FRACTION`
/// of the pixel's own depth where that keeps more. Where the nearby ink is
/// shallower than `LOCAL_MARK_DEPTH_FRACTION` of the page's ink there is no
/// stroke to measure, and the page-wide cut applies, as it did before.
///
/// When `source` is the raw plane, `illuminated` is the same leaf after
/// illumination normalization, and a pixel that plane places within that
/// mark depth of its paper stays paper. On raw paper, grain whose local
/// extremes differ by more than the mark depth would otherwise pass for a
/// stroke and put the cut inside the paper, and a gutter shadow wider than
/// the paper window would fall under the page-wide cut.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `base + 32` must not exceed
/// `src_row.len()`, `paper_row.len()`, or `illum_row.len()` (when `Some`).
unsafe fn midpoint_candidates_word_avx2(
    src_row: &[u8],
    paper_row: &[u8],
    illum: Option<(&[u8], u8)>,
    base: usize,
    max_local_paper: u8,
    min_drop: Option<u8>,
) -> u32 {
    use core::arch::x86_64::{
        _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256,
        _mm256_max_epu8, _mm256_min_epu8, _mm256_movemask_epi8, _mm256_set1_epi8, _mm256_subs_epu8,
        _mm256_xor_si256,
    };
    let mut ok = _mm256_set1_epi8(-1);
    if let Some((irow, floor_u8)) = illum {
        let sign = _mm256_set1_epi8(0x80u8 as i8);
        let iv = _mm256_loadu_si256(irow.as_ptr().add(base).cast());
        let floor_s = _mm256_set1_epi8((floor_u8 ^ 0x80) as i8);
        ok = _mm256_cmpgt_epi8(floor_s, _mm256_xor_si256(iv, sign));
    }
    if let Some(min_drop_u8) = min_drop {
        let pv = _mm256_loadu_si256(paper_row.as_ptr().add(base).cast());
        let sv = _mm256_loadu_si256(src_row.as_ptr().add(base).cast());
        let clamped_paper = _mm256_min_epu8(pv, _mm256_set1_epi8(max_local_paper as i8));
        let drop = _mm256_subs_epu8(clamped_paper, sv);
        let v_min = _mm256_set1_epi8(min_drop_u8 as i8);
        let drop_ok = _mm256_cmpeq_epi8(_mm256_max_epu8(drop, v_min), drop);
        ok = _mm256_and_si256(ok, drop_ok);
    }
    (_mm256_movemask_epi8(ok) as u32).reverse_bits()
}

#[inline]
fn midpoint_candidates_word(
    src_row: &[u8],
    paper_row: &[u8],
    illum: Option<(&[u8], u8)>,
    base: usize,
    max_local_paper: u8,
    min_drop: Option<u8>,
    #[cfg(target_arch = "x86_64")] has_avx2: bool,
) -> u32 {
    if illum.is_none() && min_drop.is_none() {
        return u32::MAX;
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vandq_u8, vcgeq_u8, vcltq_u8, vdupq_n_u8, vgetq_lane_u32, vld1q_u8, vminq_u8,
            vpaddq_u8, vqsubq_u8, vreinterpretq_u32_u8,
        };
        const BIT_WEIGHTS: [u8; 16] = [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
        // SAFETY: `base + 32 <= width == src_row.len() == paper_row.len()`.
        unsafe {
            let weights = vld1q_u8(BIT_WEIGHTS.as_ptr());
            let mut ok0 = vdupq_n_u8(0xff);
            let mut ok1 = vdupq_n_u8(0xff);
            if let Some((irow, floor_u8)) = illum {
                let ip = irow.as_ptr();
                let vf = vdupq_n_u8(floor_u8);
                ok0 = vcltq_u8(vld1q_u8(ip.add(base)), vf);
                ok1 = vcltq_u8(vld1q_u8(ip.add(base + 16)), vf);
            }
            if let Some(min_drop_u8) = min_drop {
                let pp = paper_row.as_ptr();
                let sp = src_row.as_ptr();
                let v_max_p = vdupq_n_u8(max_local_paper);
                let v_min_d = vdupq_n_u8(min_drop_u8);
                let p0 = vminq_u8(vld1q_u8(pp.add(base)), v_max_p);
                let p1 = vminq_u8(vld1q_u8(pp.add(base + 16)), v_max_p);
                let s0 = vld1q_u8(sp.add(base));
                let s1 = vld1q_u8(sp.add(base + 16));
                ok0 = vandq_u8(ok0, vcgeq_u8(vqsubq_u8(p0, s0), v_min_d));
                ok1 = vandq_u8(ok1, vcgeq_u8(vqsubq_u8(p1, s1), v_min_d));
            }
            let q1 = vpaddq_u8(vandq_u8(ok0, weights), vandq_u8(ok1, weights));
            let q2 = vpaddq_u8(q1, q1);
            let q3 = vpaddq_u8(q2, q2);
            u32::from_be(vgetq_lane_u32::<0>(vreinterpretq_u32_u8(q3)))
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            i8x16_bitmask, u8x16_ge, u8x16_lt, u8x16_min, u8x16_splat, u8x16_sub_sat, v128,
            v128_and, v128_load,
        };
        // SAFETY: `base + 32 <= width == src_row.len() == paper_row.len()`.
        let (m0, m1) = unsafe {
            let mut ok0 = u8x16_splat(0xff);
            let mut ok1 = u8x16_splat(0xff);
            if let Some((irow, floor_u8)) = illum {
                let ip = irow.as_ptr();
                let vf = u8x16_splat(floor_u8);
                ok0 = u8x16_lt(v128_load(ip.add(base).cast::<v128>()), vf);
                ok1 = u8x16_lt(v128_load(ip.add(base + 16).cast::<v128>()), vf);
            }
            if let Some(min_drop_u8) = min_drop {
                let pp = paper_row.as_ptr();
                let sp = src_row.as_ptr();
                let v_max_p = u8x16_splat(max_local_paper);
                let v_min_d = u8x16_splat(min_drop_u8);
                let p0 = u8x16_min(v128_load(pp.add(base).cast::<v128>()), v_max_p);
                let p1 = u8x16_min(v128_load(pp.add(base + 16).cast::<v128>()), v_max_p);
                let s0 = v128_load(sp.add(base).cast::<v128>());
                let s1 = v128_load(sp.add(base + 16).cast::<v128>());
                ok0 = v128_and(ok0, u8x16_ge(u8x16_sub_sat(p0, s0), v_min_d));
                ok1 = v128_and(ok1, u8x16_ge(u8x16_sub_sat(p1, s1), v_min_d));
            }
            (i8x16_bitmask(ok0), i8x16_bitmask(ok1))
        };
        (u32::from(m0.reverse_bits()) << 16) | u32::from(m1.reverse_bits())
    }
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        #[cfg(target_arch = "x86_64")]
        if has_avx2 {
            // SAFETY: `has_avx2` verified AVX2 support and `base + 32 <= width`.
            return unsafe {
                midpoint_candidates_word_avx2(
                    src_row,
                    paper_row,
                    illum,
                    base,
                    max_local_paper,
                    min_drop,
                )
            };
        }
        let mut mask = 0u32;
        for bit in 0..32 {
            let x = base + bit;
            if let Some((irow, floor_u8)) = illum {
                if irow[x] >= floor_u8 {
                    continue;
                }
            }
            if let Some(min_drop_u8) = min_drop {
                let lp = paper_row[x].min(max_local_paper);
                if lp.saturating_sub(src_row[x]) < min_drop_u8 {
                    continue;
                }
            }
            mask |= 1u32 << (31 - bit);
        }
        mask
    }
}

#[allow(clippy::too_many_arguments)]
fn threshold_local_midpoint(
    source: &GrayImage,
    illuminated: Option<&GrayImage>,
    precomputed_smoothed: Option<&GrayImage>,
    exclusion: Option<&BinaryImage>,
    dpi: f64,
    radius: usize,
    page: GlobalThresholdDecision,
    page_threshold: u8,
    bias: i16,
) -> BinaryImage {
    let page_depth = i16::from(page.paper) - i16::from(page.ink_core);
    let minimum_depth = ((f32::from(page_depth) * LOCAL_MARK_DEPTH_FRACTION).round() as i16)
        .max(LOCAL_MIDPOINT_MIN_DEPTH);
    let illuminated_paper = illuminated.map(|plane| {
        let paper = paper_ink_midpoint_threshold(plane, exclusion).paper;
        (
            plane,
            (i16::from(paper) - minimum_depth + bias).clamp(0, 255) as u8,
        )
    });
    let smoothed = precomputed_smoothed.map_or_else(
        || Cow::Owned(smooth_for_binarization(source, dpi)),
        Cow::Borrowed,
    );
    // Excluded pixels take the value that cannot win the local extreme.
    let neutral = |value: u8| match exclusion {
        None => Cow::Borrowed(smoothed.as_ref()),
        Some(mask) => {
            let mut image = smoothed.as_ref().clone();
            let img_w = image.width();
            for y in 0..image.height() {
                let row = image.row_mut(y);
                for (wi, &word) in mask.row_words(y).iter().enumerate() {
                    if word == 0 {
                        continue;
                    }
                    let x0 = wi * 32;
                    let x1 = (x0 + 32).min(img_w);
                    if word == u32::MAX {
                        row[x0..x1].fill(value);
                    } else {
                        let mut rem = word;
                        while rem != 0 {
                            let bit = rem.leading_zeros() as usize;
                            rem &= !(1u32 << (31 - bit));
                            let x = x0 + bit;
                            if x < img_w {
                                row[x] = value;
                            }
                        }
                    }
                }
            }
            Cow::Owned(image)
        }
    };
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return BinaryImage::new(width, height);
    }
    let paper_source = neutral(0);
    // A mark's own core sets its cut: a light dash printed beside dark digits
    // keeps its stroke instead of falling under theirs. The paper window stays
    // wide enough to see past a large glyph's interior.
    let ink_radius = (radius / 3).max(LOCAL_INK_MIN_RADIUS);
    let ink_source = neutral(255);
    // A hairline beside a heavy stem peaks far below that stem's core, so its
    // own core, measured across the hairline alone, keeps it from breaking.
    let own_radius = ((dpi * OWN_INK_RADIUS_MM / 25.4).round() as usize).max(1);
    // Only enforce the shallow-pixel veto on normal-contrast pages where
    // page_depth >= minimum_depth; faint-only pages (e.g. paper 240, ink 224)
    // must fall through to `page_threshold` so their faint print stays intact.
    let pixel_depth_floor = if page_depth >= minimum_depth {
        ((f32::from(minimum_depth) * 0.72).round() as i16).max(LOCAL_MIDPOINT_MIN_DEPTH)
    } else {
        0
    };
    let max_local_paper = i16::from(page.paper).saturating_add(6).min(255) as u8;
    let min_pixel_drop = if pixel_depth_floor > 0 {
        (pixel_depth_floor - bias).max(12)
    } else {
        i16::MIN
    };
    // If `pixel_depth_floor > 0` and `min_pixel_drop > 255`, no pixel can satisfy
    // `local_paper - src_val >= min_pixel_drop`, so the output is all white.
    if pixel_depth_floor > 0 && min_pixel_drop > 255 {
        return BinaryImage::new(width, height);
    }
    let min_drop_u8 = (pixel_depth_floor > 0).then_some(min_pixel_drop as u8);
    // `round()` is monotone on non-negative floats, so rounding each LUT entry
    // upfront matches `cut.min(own_cut).round() as i16` bit-for-bit with zero
    // floating-point operations in the inner pixel loop.
    let mut local_cut_i16 = [0i16; 256];
    let mut own_cut_i16 = [0i16; 256];
    for d in 0..256 {
        local_cut_i16[d] = (f32::from(d as u8) * LOCAL_CUT_DEPTH_FRACTION).round() as i16;
        own_cut_i16[d] = (f32::from(d as u8) * OWN_CUT_DEPTH_FRACTION).round() as i16;
    }
    let page_threshold_clamped = (i16::from(page_threshold) + bias).clamp(0, 255);
    // Stream paper, ink, and own_ink extremes per horizontal band in L2-resident
    // scratch instead of materializing three full-page GrayImages (~105 MiB at 600 DPI).
    let mut output = BinaryImage::new(width, height);
    let wpl = output.words_per_line();
    let max_r = radius.max(ink_radius).max(own_radius).min(height - 1);
    let block_len = max_r * 2 + 1;
    let parallel = width.saturating_mul(height) >= 65_536;
    let band_rows = if parallel {
        height
            .div_ceil(
                scan_primitives::parallel::current_num_threads()
                    .saturating_mul(2)
                    .max(1),
            )
            .max(block_len.saturating_mul(2))
            .max(64)
            .min(height)
    } else {
        height
    };
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[derive(Default)]
    struct MidpointBandScratch {
        morph: BandedGrayScratch,
        paper_band: Vec<u8>,
        ink_band: Vec<u8>,
        own_band: Vec<u8>,
    }
    let process_band = |scratch: &mut MidpointBandScratch,
                        (band, out_words): (usize, &mut [u32])| {
        let first_y = band * band_rows;
        let count = out_words.len() / wpl;
        let end_y = first_y + count;
        let pixels = count * width;
        scratch.paper_band.resize(pixels, 0);
        scratch.ink_band.resize(pixels, 0);
        scratch.own_band.resize(pixels, 0);
        rectangular_gray_band_into(
            &paper_source,
            first_y,
            end_y,
            radius,
            radius,
            true,
            &mut scratch.paper_band,
            &mut scratch.morph,
        );
        rectangular_gray_band_into(
            &ink_source,
            first_y,
            end_y,
            ink_radius,
            ink_radius,
            false,
            &mut scratch.ink_band,
            &mut scratch.morph,
        );
        rectangular_gray_band_into(
            &ink_source,
            first_y,
            end_y,
            own_radius,
            own_radius,
            false,
            &mut scratch.own_band,
            &mut scratch.morph,
        );
        let full_words = width / 32;
        let rem_base = full_words * 32;
        for local_y in 0..count {
            let y = first_y + local_y;
            let row_off = local_y * width;
            let src_row = source.row(y);
            let paper_row = &scratch.paper_band[row_off..row_off + width];
            let ink_row = &scratch.ink_band[row_off..row_off + width];
            let own_row = &scratch.own_band[row_off..row_off + width];
            let illum_row = illuminated_paper.map(|(plane, floor)| (plane.row(y), floor));
            let out_row = &mut out_words[local_y * wpl..(local_y + 1) * wpl];
            let eval_candidate = |x: usize| -> bool {
                let local_paper = i16::from(paper_row[x].min(max_local_paper));
                let src_val = i16::from(src_row[x]);
                let local_depth_i = local_paper - i16::from(ink_row[x]);
                let threshold_clamped = if local_depth_i >= minimum_depth {
                    let mut cut = local_cut_i16[local_depth_i as usize];
                    let own_i = local_paper - i16::from(own_row[x]);
                    if own_i >= minimum_depth {
                        cut = cut.min(own_cut_i16[own_i as usize]);
                    }
                    (local_paper - cut + bias).clamp(0, 255)
                } else {
                    page_threshold_clamped
                };
                src_val < threshold_clamped
            };
            for (wi, target) in out_row.iter_mut().enumerate().take(full_words) {
                let base = wi * 32;
                let mut candidates = midpoint_candidates_word(
                    src_row,
                    paper_row,
                    illum_row,
                    base,
                    max_local_paper,
                    min_drop_u8,
                    #[cfg(target_arch = "x86_64")]
                    has_avx2,
                );
                if candidates == 0 {
                    continue;
                }
                let mut word = 0u32;
                while candidates != 0 {
                    let bit = candidates.leading_zeros() as usize;
                    let bm = 1u32 << (31 - bit);
                    candidates &= !bm;
                    if eval_candidate(base + bit) {
                        word |= bm;
                    }
                }
                *target = word;
            }
            if rem_base < width {
                let mut word = 0u32;
                for bit in 0..(width - rem_base) {
                    let x = rem_base + bit;
                    if let Some((irow, floor_u8)) = illum_row {
                        if irow[x] >= floor_u8 {
                            continue;
                        }
                    }
                    if let Some(min_drop_u8) = min_drop_u8 {
                        if paper_row[x].min(max_local_paper).saturating_sub(src_row[x])
                            < min_drop_u8
                        {
                            continue;
                        }
                    }
                    if eval_candidate(x) {
                        word |= 1u32 << (31 - bit);
                    }
                }
                out_row[full_words] = word;
            }
        }
    };
    if parallel {
        output
            .words_mut()
            .par_chunks_mut(wpl * band_rows)
            .enumerate()
            .for_each_init(MidpointBandScratch::default, process_band);
    } else {
        let mut scratch = MidpointBandScratch::default();
        output
            .words_mut()
            .chunks_mut(wpl * band_rows)
            .enumerate()
            .for_each(|item| process_band(&mut scratch, item));
    }
    drop(ink_source);
    drop(paper_source);
    drop(smoothed);
    match exclusion {
        Some(mask) => output.into_subtract(mask),
        None => output,
    }
}

#[allow(clippy::too_many_arguments)]
fn threshold_local_for_route_excluding(
    threshold_input: &GrayImage,
    normalized: &GrayImage,
    picture_mask: &BinaryImage,
    legacy_radius: usize,
    method: LocalThreshold,
    bias: i16,
    calibration: PageCalibration,
    raster_dpi: f64,
    shared_threshold_radius: Option<usize>,
    shared_x_height_px: Option<f64>,
) -> BinaryImage {
    if !calibration.config.multiscale_local_threshold {
        return threshold_local_biased_excluding(
            threshold_input,
            picture_mask,
            legacy_radius,
            method,
            bias,
        );
    }
    let [small_radius, medium_radius, large_radius] = multiscale_threshold_radii(
        calibration,
        raster_dpi,
        shared_threshold_radius,
        shared_x_height_px,
    );
    threshold_local_multiscale_biased_excluding_for_consensus(
        threshold_input,
        picture_mask,
        [small_radius, medium_radius, large_radius],
        method,
        bias,
        |x, y| sobel_gradient_magnitude(normalized, x, y) > STROKE_EDGE_THRESHOLD,
    )
}

fn threshold_local_for_route(
    threshold_input: &GrayImage,
    normalized: &GrayImage,
    legacy_radius: usize,
    method: LocalThreshold,
    bias: i16,
    calibration: PageCalibration,
    raster_dpi: f64,
    shared_threshold_radius: Option<usize>,
    shared_x_height_px: Option<f64>,
) -> BinaryImage {
    if !calibration.config.multiscale_local_threshold {
        return threshold_local_biased(threshold_input, legacy_radius, method, bias);
    }

    let [small_radius, medium_radius, large_radius] = multiscale_threshold_radii(
        calibration,
        raster_dpi,
        shared_threshold_radius,
        shared_x_height_px,
    );
    threshold_local_multiscale_biased_for_consensus(
        threshold_input,
        [small_radius, medium_radius, large_radius],
        method,
        bias,
        |x, y| sobel_gradient_magnitude(normalized, x, y) > STROKE_EDGE_THRESHOLD,
    )
}

fn multiscale_threshold_radii(
    calibration: PageCalibration,
    raster_dpi: f64,
    shared_threshold_radius: Option<usize>,
    shared_x_height_px: Option<f64>,
) -> [usize; 3] {
    shared_threshold_radius.map_or_else(
        || calibration.multiscale_threshold_radii(raster_dpi),
        |base_radius| {
            let shared_x_height = shared_x_height_px.unwrap_or_else(|| {
                // Legacy callers without a spread plan have no explicit
                // x-height. Keep their old radius-derived behavior, while
                // spread plans carry the unclamped document/leaf estimate.
                base_radius as f64 / 1.5
            }) * raster_dpi.max(1.0)
                / calibration.effective_dpi.max(1.0);
            [1.0, 2.5, 5.0]
                .map(|scale| (scale * shared_x_height).round() as usize)
                .map(|radius| radius.clamp(8, 256))
        },
    )
}

fn sobel_gradient_magnitude(image: &GrayImage, x: usize, y: usize) -> u16 {
    if image.width() == 0 || image.height() == 0 {
        return 0;
    }
    let left = x.saturating_sub(1);
    let right = x.saturating_add(1).min(image.width() - 1);
    let top = y.saturating_sub(1);
    let bottom = y.saturating_add(1).min(image.height() - 1);
    let top_left = i32::from(image.get(left, top));
    let top_center = i32::from(image.get(x, top));
    let top_right = i32::from(image.get(right, top));
    let center_left = i32::from(image.get(left, y));
    let center_right = i32::from(image.get(right, y));
    let bottom_left = i32::from(image.get(left, bottom));
    let bottom_center = i32::from(image.get(x, bottom));
    let bottom_right = i32::from(image.get(right, bottom));
    let gradient_x =
        -top_left + top_right - 2 * center_left + 2 * center_right - bottom_left + bottom_right;
    let gradient_y =
        -top_left - 2 * top_center - top_right + bottom_left + 2 * bottom_center + bottom_right;

    ((gradient_x.unsigned_abs() + gradient_y.unsigned_abs() + 2) / 4).min(u32::from(u16::MAX))
        as u16
}

#[cfg(test)]
fn postprocess_binary_with_diagnostics_and_raw(
    binary: &BinaryImage,
    normalized: Option<&GrayImage>,
    raw: Option<&GrayImage>,
    options: &CleanupOptions,
    calibration: PageCalibration,
) -> (BinaryImage, bool) {
    let mut interventions = LineStrokeBudgetInterventions::default();
    postprocess_binary_with_diagnostics_and_raw_budgeted(
        binary,
        normalized,
        raw,
        options,
        calibration,
        None,
        &mut interventions,
        None,
        None,
    )
}

#[derive(Default)]
struct PostprocessReuse {
    source_components: Option<ComponentMap>,
    despeckled: Option<BinaryImage>,
    smoothed_candidate: Option<BinaryImage>,
    preserved_rules: Option<BinaryImage>,
}

#[allow(clippy::too_many_arguments)]
fn postprocess_binary_with_diagnostics_and_raw_budgeted(
    binary: &BinaryImage,
    normalized: Option<&GrayImage>,
    raw: Option<&GrayImage>,
    options: &CleanupOptions,
    calibration: PageCalibration,
    budget: Option<&LineStrokeBudget>,
    interventions: &mut LineStrokeBudgetInterventions,
    raw_paper_reference: Option<&mut Option<u8>>,
    mut reuse_out: Option<&mut PostprocessReuse>,
) -> (BinaryImage, bool) {
    let level = options.effective_despeckle_level();
    let matching_raw =
        raw.filter(|image| image.width() == binary.width() && image.height() == binary.height());
    let shared_components = (matching_raw.is_some() || level != DespeckleLevel::Off)
        .then(|| ComponentMap::from_binary(binary));
    let rule_components = matching_raw.map(|image| {
        rule_scale_component_flags_with_map(
            binary,
            shared_components
                .as_ref()
                .expect("shared components exist when raw plane is present"),
            image,
            options.dpi,
            raw_paper_reference,
        )
    });
    let (despeckled, despeckle_fallback) = if level != DespeckleLevel::Off {
        let outcome = despeckle_connected_impl_with_map(
            binary,
            shared_components
                .as_ref()
                .expect("shared components exist when despeckle is active"),
            normalized,
            rule_components.as_deref(),
            options.dpi,
            calibration,
            level,
            true,
        );
        (Cow::Owned(outcome.image), outcome.fallback)
    } else {
        (Cow::Borrowed(binary), false)
    };
    let preserved_rules = rule_components.and_then(|flags| {
        flags.iter().any(|&flag| flag).then(|| {
            shared_components
                .as_ref()
                .expect("shared components exist when rule flags are present")
                .retain(|component| flags[component.label as usize])
        })
    });
    if let Some(reuse) = reuse_out.as_deref_mut() {
        reuse.source_components = shared_components;
    } else {
        drop(shared_components);
    }
    let smoothed_candidate = smooth_edges_for_page(&despeckled, options.dpi);
    if let Some(reuse) = reuse_out {
        debug_assert!(budget.is_none());
        reuse.despeckled = match despeckled {
            Cow::Owned(img) => Some(img),
            Cow::Borrowed(_) => None,
        };
        reuse.smoothed_candidate = Some(smoothed_candidate.clone());
        reuse.preserved_rules = preserved_rules.clone();
        let output = match preserved_rules {
            Some(rules) => smoothed_candidate.or(&rules),
            None => smoothed_candidate,
        };
        return (output, despeckle_fallback);
    }
    let smoothed = cap_added_ink_to_stroke_budget(
        &despeckled,
        smoothed_candidate,
        None,
        budget,
        StrokeBudgetAdditionStage::Smoothing,
        interventions,
    );
    drop(despeckled);
    let output = match preserved_rules {
        Some(rules) => smoothed.or(&rules),
        None => smoothed,
    };
    (output, despeckle_fallback)
}

pub(crate) fn resolve_binarization_diagnostics(
    image: &GrayImage,
    options: &CleanupOptions,
) -> BinarizationDiagnostics {
    let mut diagnostics = measure_binarization_diagnostics(image, options);
    diagnostics.route = resolve_route_for_diagnostics(&diagnostics, options);
    diagnostics
}

fn measure_binarization_diagnostics(
    image: &GrayImage,
    options: &CleanupOptions,
) -> BinarizationDiagnostics {
    let sample = image.downscale_to_fit(256, 256);
    let otsu = threshold_global(&sample, otsu_threshold(&sample));
    let adaptive_radius =
        ((sample.width().min(sample.height()) as f64 * 0.035).round() as usize).clamp(4, 12);
    let adaptive = threshold_local(
        &sample,
        adaptive_radius,
        LocalThreshold::Wolf {
            k: WOLF_K,
            deviation_floor: 2.0,
            minimum_percentile: WOLF_MINIMUM_PERCENTILE,
            hard_ink: WOLF_HARD_INK,
            hard_paper: WOLF_HARD_PAPER,
        },
    );
    let robust_contrast =
        f64::from(image_percentile(&sample, 0.95)) - f64::from(image_percentile(&sample, 0.05));
    let illumination_deviation = tile_paper_deviation(&sample);
    let edge_density = edge_density(&sample);
    // The route threshold is calibrated in the bounded measurement sample's
    // pixels. Keep this estimate in that same space: scaling it back into the
    // canonical input makes the <=8 Sauvola gate depend on page dimensions and
    // silently kills the route on ordinary production pages.
    let estimated_stroke_width_px = estimated_stroke_width(&otsu);
    let dark_border_coverage = dark_border_coverage(&sample, otsu_threshold(&sample));
    let otsu_adaptive_agreement = binary_agreement(&otsu, &adaptive);
    BinarizationDiagnostics {
        route: options.binarization,
        robust_contrast,
        illumination_deviation,
        edge_density,
        estimated_stroke_width_px,
        dark_border_coverage,
        otsu_adaptive_agreement,
        capture_detail_applied: false,
        spread_plan: None,
    }
}

/// Resolves a symmetric spread candidate first, then keeps each leaf's own
/// threshold anchor and scale whenever the evidence is materially different.
/// Both leaves take the same route: Auto's midpoint route or the explicit
/// choice. The joint and leaf routes are still reported as candidates.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_spread_binarization_plans(
    routing_joint: &GrayImage,
    routing_left: &GrayImage,
    routing_right: &GrayImage,
    canonical_left: &GrayImage,
    canonical_right: &GrayImage,
    canonical_left_picture_mask: Option<&BinaryImage>,
    canonical_right_picture_mask: Option<&BinaryImage>,
    canonical_dpi: f64,
    options: &CleanupOptions,
    calibration: PageCalibration,
    document_stroke_width_px: Option<f64>,
    document_x_height_px: Option<f64>,
) -> SpreadBinarizationPlans {
    let joint = measure_binarization_diagnostics(routing_joint, options);
    let left_candidate = measure_binarization_diagnostics(routing_left, options);
    let right_candidate = measure_binarization_diagnostics(routing_right, options);
    let joint_route = match options.binarization {
        BinarizationMode::Auto => resolve_route_for_diagnostics(&joint, options),
        explicit => explicit,
    };
    let left_route = resolve_route_for_diagnostics(&left_candidate, options);
    let right_route = resolve_route_for_diagnostics(&right_candidate, options);
    let canonical_dpi = canonical_dpi.max(1.0);
    // Absolute gray-level anchors are measured on the full canonical leaf.
    // Downscaling is valid for route features, but it blends away the ink core
    // this histogram threshold deliberately anchors to. Picture ownership is
    // excluded, not whitened into the paper population.
    let left_protected =
        canonical_left_picture_mask.map(|mask| protected_picture_mask(mask, canonical_dpi));
    let right_protected =
        canonical_right_picture_mask.map(|mask| protected_picture_mask(mask, canonical_dpi));
    let left_anchor = full_leaf_intensity_anchor(canonical_left, left_protected.as_ref());
    let right_anchor = full_leaf_intensity_anchor(canonical_right, right_protected.as_ref());
    // Reconciliation must not depend on the output render. Measure it on the
    // full canonical leaves, retaining the established semantics of comparing
    // clamped pixel radii (rather than raw x-heights). The selected radii are
    // subsequently expressed in working pixels for the actual threshold.
    let left_calibration =
        PageCalibration::estimate(canonical_left, canonical_dpi, calibration.config);
    let right_calibration =
        PageCalibration::estimate(canonical_right, canonical_dpi, calibration.config);
    let left_x_height = leaf_x_height(left_calibration, None, calibration, canonical_dpi);
    let right_x_height = leaf_x_height(right_calibration, None, calibration, canonical_dpi);
    let left_reference_radius =
        threshold_radius_for_x_height_at_dpi(left_x_height, canonical_dpi, calibration);
    let right_reference_radius =
        threshold_radius_for_x_height_at_dpi(right_x_height, canonical_dpi, calibration);
    let anchor_drift = relative_difference(f64::from(left_anchor), f64::from(right_anchor)) > 0.20;
    let radius_drift =
        relative_difference(left_reference_radius as f64, right_reference_radius as f64) > 0.20;
    let faint_ink_drift = !anchor_drift
        && !radius_drift
        && relative_difference(
            faint_ink_fraction(canonical_left, left_protected.as_ref()),
            faint_ink_fraction(canonical_right, right_protected.as_ref()),
        ) > 0.20;
    let decision = if anchor_drift {
        SpreadBinarizationPlanDecision::PerLeafAnchorDrift
    } else if radius_drift {
        SpreadBinarizationPlanDecision::PerLeafRadiusDrift
    } else if faint_ink_drift {
        SpreadBinarizationPlanDecision::PerLeafFaintInkDrift
    } else {
        SpreadBinarizationPlanDecision::SharedJoint
    };
    let shared_x_height = document_x_height_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or((left_x_height + right_x_height) / 2.0);
    let shared_anchor = midpoint_u8(left_anchor, right_anchor);
    let shared_stroke_width = document_stroke_width_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| {
            let left_stroke = leaf_stroke_width(
                left_calibration,
                left_candidate.estimated_stroke_width_px,
                calibration,
                canonical_dpi,
            );
            let right_stroke = leaf_stroke_width(
                right_calibration,
                right_candidate.estimated_stroke_width_px,
                calibration,
                canonical_dpi,
            );
            (left_stroke + right_stroke) / 2.0
        });
    let common_diagnostics =
        |route: BinarizationMode,
         threshold_anchor: u8,
         threshold_radius: usize,
         x_height_anchor_px: f64,
         document_anchor: bool,
         decision: SpreadBinarizationPlanDecision| {
            SpreadBinarizationPlanDiagnostics {
                route,
                threshold_anchor,
                threshold_radius,
                stroke_width_anchor_px: shared_stroke_width,
                x_height_anchor_px,
                document_anchor,
                joint_candidate_route: joint_route,
                left_candidate_route: left_route,
                right_candidate_route: right_route,
                decision,
            }
        };
    let shared_route =
        if left_route == BinarizationMode::Otsu || joint_route == BinarizationMode::Otsu {
            BinarizationMode::Otsu
        } else {
            left_route
        };
    let shared_plan = SpreadBinarizationPlan {
        route: shared_route,
        threshold_anchor: shared_anchor,
        threshold_radius: threshold_radius_for_x_height(shared_x_height, options, calibration),
        x_height_anchor_px: shared_x_height,
        route_diagnostics: left_candidate,
        diagnostics: common_diagnostics(
            shared_route,
            shared_anchor,
            threshold_radius_for_x_height(shared_x_height, options, calibration),
            shared_x_height,
            document_x_height_px.is_some() || document_stroke_width_px.is_some(),
            decision,
        ),
    };
    if decision == SpreadBinarizationPlanDecision::SharedJoint {
        return SpreadBinarizationPlans {
            left: shared_plan,
            right: SpreadBinarizationPlan {
                route_diagnostics: right_candidate,
                ..shared_plan
            },
        };
    }

    let left_plan = leaf_plan(
        left_route,
        left_anchor,
        left_calibration,
        left_candidate.estimated_stroke_width_px,
        options,
        calibration,
        canonical_dpi,
        document_stroke_width_px,
        document_x_height_px,
        left_candidate,
        common_diagnostics,
        decision,
    );
    let right_plan = leaf_plan(
        right_route,
        right_anchor,
        right_calibration,
        right_candidate.estimated_stroke_width_px,
        options,
        calibration,
        canonical_dpi,
        document_stroke_width_px,
        document_x_height_px,
        right_candidate,
        common_diagnostics,
        decision,
    );
    SpreadBinarizationPlans {
        left: left_plan,
        right: right_plan,
    }
}

#[allow(clippy::too_many_arguments)]
fn leaf_plan<F>(
    route: BinarizationMode,
    threshold_anchor: u8,
    leaf_calibration: PageCalibration,
    estimated_stroke_width_px: f64,
    options: &CleanupOptions,
    spread_calibration: PageCalibration,
    canonical_dpi: f64,
    document_stroke_width_px: Option<f64>,
    document_x_height_px: Option<f64>,
    route_diagnostics: BinarizationDiagnostics,
    diagnostics: F,
    decision: SpreadBinarizationPlanDecision,
) -> SpreadBinarizationPlan
where
    F: Fn(
        BinarizationMode,
        u8,
        usize,
        f64,
        bool,
        SpreadBinarizationPlanDecision,
    ) -> SpreadBinarizationPlanDiagnostics,
{
    let x_height_anchor_px = if leaf_calibration.valid {
        leaf_x_height(leaf_calibration, None, spread_calibration, canonical_dpi)
    } else {
        document_x_height_px
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_else(|| {
                leaf_x_height(leaf_calibration, None, spread_calibration, canonical_dpi)
            })
    };
    let threshold_radius =
        threshold_radius_for_x_height(x_height_anchor_px, options, spread_calibration);
    let stroke_width_anchor_px = document_stroke_width_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or_else(|| {
            leaf_stroke_width(
                leaf_calibration,
                estimated_stroke_width_px,
                spread_calibration,
                canonical_dpi,
            )
        });
    let mut plan_diagnostics = diagnostics(
        route,
        threshold_anchor,
        threshold_radius,
        x_height_anchor_px,
        document_x_height_px.is_some() || document_stroke_width_px.is_some(),
        decision,
    );
    plan_diagnostics.stroke_width_anchor_px = stroke_width_anchor_px;
    SpreadBinarizationPlan {
        route,
        threshold_anchor,
        threshold_radius,
        x_height_anchor_px,
        route_diagnostics,
        diagnostics: plan_diagnostics,
    }
}

fn faint_ink_fraction(image: &GrayImage, protected: Option<&BinaryImage>) -> f64 {
    let (width, height) = (image.width(), image.height());
    let mut histogram = [0usize; 256];
    if let Some(protected) = protected {
        debug_assert_eq!((protected.width(), protected.height()), (width, height));
        for y in 0..height {
            let row = image.row(y);
            for (x, &value) in row.iter().enumerate() {
                let effective = if protected.get(x, y) { 255 } else { value };
                histogram[usize::from(effective)] += 1;
            }
        }
    } else {
        for y in 0..height {
            for &value in image.row(y) {
                histogram[usize::from(value)] += 1;
            }
        }
    }
    let pixel_count = width.saturating_mul(height);
    let target = pixel_count.saturating_sub(1).saturating_mul(3) / 4;
    let mut cumulative = 0usize;
    let paper = histogram
        .iter()
        .position(|frequency| {
            cumulative += frequency;
            cumulative > target
        })
        .unwrap_or(255) as u8;
    let threshold = paper.saturating_sub(24);
    let faint_count: usize = histogram[..usize::from(threshold)].iter().sum();
    faint_count as f64 / pixel_count.max(1) as f64
}

pub(crate) fn protected_picture_mask(mask: &BinaryImage, dpi: f64) -> BinaryImage {
    let radius = picture_protection_radius(dpi);
    dilate(mask, radius, radius)
}

fn full_leaf_intensity_anchor(
    image: &GrayImage,
    protected_picture_mask: Option<&BinaryImage>,
) -> u8 {
    paper_ink_midpoint_threshold(image, protected_picture_mask).threshold
}

fn leaf_x_height(
    leaf_calibration: PageCalibration,
    document_x_height_px: Option<f64>,
    spread_calibration: PageCalibration,
    working_dpi: f64,
) -> f64 {
    document_x_height_px
        .filter(|value| value.is_finite() && *value > 0.0)
        .or_else(|| {
            leaf_calibration
                .valid
                .then_some(
                    leaf_calibration.x_height_px * spread_calibration.effective_dpi.max(1.0)
                        / working_dpi.max(1.0),
                )
                .filter(|value| value.is_finite() && *value > 0.0)
        })
        .unwrap_or(
            FALLBACK_X_HEIGHT_AT_300_DPI_PX * spread_calibration.effective_dpi.max(1.0) / 300.0,
        )
}

fn leaf_stroke_width(
    leaf_calibration: PageCalibration,
    estimated_stroke_width_px: f64,
    spread_calibration: PageCalibration,
    working_dpi: f64,
) -> f64 {
    leaf_calibration
        .valid
        .then_some(
            leaf_calibration.stroke_width_px * spread_calibration.effective_dpi.max(1.0)
                / working_dpi.max(1.0),
        )
        .filter(|value| value.is_finite() && *value > 0.0)
        .or_else(|| {
            (estimated_stroke_width_px.is_finite() && estimated_stroke_width_px > 0.0)
                .then_some(estimated_stroke_width_px)
        })
        .unwrap_or_else(|| spread_calibration.stroke_width_px.max(1.0))
}

fn threshold_radius_for_x_height(
    x_height_anchor_px: f64,
    options: &CleanupOptions,
    calibration: PageCalibration,
) -> usize {
    threshold_radius_for_x_height_at_dpi(x_height_anchor_px, options.dpi, calibration)
}

fn threshold_radius_for_x_height_at_dpi(
    x_height_anchor_px: f64,
    dpi: f64,
    calibration: PageCalibration,
) -> usize {
    (1.5 * x_height_anchor_px * dpi.max(1.0) / calibration.effective_dpi.max(1.0))
        .round()
        .clamp(8.0, 64.0) as usize
}

fn relative_difference(left: f64, right: f64) -> f64 {
    (left - right).abs() / left.abs().max(right.abs()).max(f64::EPSILON)
}

fn midpoint_u8(left: u8, right: u8) -> u8 {
    ((u16::from(left) + u16::from(right)) / 2) as u8
}

fn resolve_route_for_diagnostics(
    _diagnostics: &BinarizationDiagnostics,
    options: &CleanupOptions,
) -> BinarizationMode {
    match options.binarization {
        BinarizationMode::Auto => BinarizationMode::Otsu,
        explicit => explicit,
    }
}

fn image_percentile(image: &GrayImage, fraction: f64) -> u8 {
    let mut histogram = [0usize; 256];
    for y in 0..image.height() {
        for &value in image.row(y) {
            histogram[value as usize] += 1;
        }
    }
    let count = image.width().saturating_mul(image.height());
    if count == 0 {
        return 255;
    }
    let target = ((count - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as usize;
    let mut cumulative = 0usize;
    for (value, frequency) in histogram.into_iter().enumerate() {
        cumulative += frequency;
        if cumulative > target {
            return value as u8;
        }
    }
    255
}

/// Return the intensity of a small, non-empty upper-tail class. A percentile
/// can fall back to the dark background when bright type covers less than one
/// percent of a page, which is common on a sparse title or cover. Requiring a
/// few samples keeps isolated compression specks from defining the polarity.
fn upper_tail_highlight(image: &GrayImage, background: u8) -> u8 {
    let mut histogram = [0usize; 256];
    for y in 0..image.height() {
        for &value in image.row(y) {
            if value > background {
                histogram[value as usize] += 1;
            }
        }
    }
    let mut samples = 0usize;
    for value in (usize::from(background) + 1..=255).rev() {
        samples += histogram[value];
        if samples >= OCR_DARK_BACKGROUND_MIN_HIGHLIGHT_SAMPLES {
            return value as u8;
        }
    }
    background
}

/// Stage-1 dark-cover screening gate for OCR polarity normalization. Computes
/// the global highlight threshold on the 256x256 proxy when dark border
/// coverage and highlight contrast both clear the dark-cover cutoffs.
fn dark_background_ocr_threshold(source: &GrayImage) -> Option<u8> {
    let sample = source.downscale_to_fit(256, 256);
    let background = image_percentile(&sample, 0.50);
    let dark_border = dark_border_coverage(
        &sample,
        background.saturating_add(OCR_DARK_BACKGROUND_BORDER_OFFSET),
    );
    let highlight = upper_tail_highlight(&sample, background);
    let highlight_delta = highlight.saturating_sub(background);
    if dark_border < OCR_DARK_BACKGROUND_MIN_BORDER_COVERAGE
        || highlight_delta < OCR_DARK_BACKGROUND_MIN_HIGHLIGHT_DELTA
    {
        return None;
    }
    let threshold = (f64::from(background)
        + f64::from(highlight_delta) * OCR_DARK_BACKGROUND_THRESHOLD_FRACTION)
        .round()
        .clamp(0.0, 255.0) as u8;
    Some(threshold)
}

/// Returns `true` when `source` passes stage 1 of [`dark_background_ocr_mask`].
/// Any page where `dark_background_ocr_mask` returns `Some` is guaranteed to
/// return `true` here.
pub(crate) fn is_dark_background_ocr_candidate(source: &GrayImage) -> bool {
    dark_background_ocr_threshold(source).is_some()
}

/// OCR pages can be scans of dark covers with bright printed type. The normal
/// cleanup routes intentionally assume dark ink on light paper, so their local
/// thresholds interpret the cover texture as ink and erase the type. Detect
/// this page-level polarity only for OCR preprocessing and keep the mask
/// global: it is a shared raster decision, not a fixture-specific crop.
pub(crate) fn dark_background_ocr_mask(source: &GrayImage) -> Option<BinaryImage> {
    dark_background_ocr_mask_impl(source, None)
}

/// Polarity-only OCR retains small marks bracketed by nearby real glyphs.
pub(crate) fn dark_background_ocr_polarity_mask(
    source: &GrayImage,
    dpi: f64,
) -> Option<BinaryImage> {
    dark_background_ocr_mask_impl(source, Some(dpi))
}

fn dark_background_ocr_mask_impl(
    source: &GrayImage,
    polarity_dpi: Option<f64>,
) -> Option<BinaryImage> {
    let threshold = dark_background_ocr_threshold(source)?;
    let mask = threshold_global(source, threshold).invert();
    let components = ComponentMap::from_binary(&mask);
    let mask = if let Some(dpi) = polarity_dpi {
        let mut seeds = vec![false; components.components().len() + 1];
        for component in components.components() {
            seeds[component.label as usize] =
                component.area >= OCR_DARK_BACKGROUND_MIN_COMPONENT_AREA;
        }
        // Specks alone must never establish a dark-cover foreground.
        if !seeds.iter().any(|&seed| seed) {
            return None;
        }
        let mut keep = seeds.clone();
        protect_line_supported_marks_impl(components.components(), &seeds, dpi, &mut keep, true);
        drop_marks_in_grain(&components, &seeds, dpi, &mut keep);
        components.retain(|component| keep[component.label as usize])
    } else {
        components.retain(|component| component.area >= OCR_DARK_BACKGROUND_MIN_COMPONENT_AREA)
    };
    (mask.count_black() > 0).then_some(mask)
}

fn tile_paper_deviation(image: &GrayImage) -> f64 {
    let paper = paper_reference(image);
    let paper_floor = paper.saturating_sub(TILE_PAPER_DELTA);
    let filtered_paper = tile_paper_values(image, Some(paper_floor));
    if filtered_paper.len() >= MIN_QUALIFYING_PAPER_TILES {
        return paper_spread(&filtered_paper);
    }
    paper_spread(&tile_paper_values(image, None))
}

#[inline]
pub(crate) fn accumulate_histogram_u32_4way(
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

fn histogram_gray(image: &GrayImage) -> [usize; 256] {
    let width = image.width();
    let height = image.height();
    let pixels = width.saturating_mul(height);
    if pixels == 0 {
        return [0usize; 256];
    }
    let threads = scan_primitives::parallel::current_num_threads();
    if image.stride() == width {
        let data = &image.data()[..pixels];
        if threads > 1 && pixels >= 262_144 {
            let chunk_size = pixels.div_ceil(threads).max(65_536);
            return data
                .par_chunks(chunk_size)
                .map(|chunk| {
                    let mut h0 = [0u32; 256];
                    let mut h1 = [0u32; 256];
                    let mut h2 = [0u32; 256];
                    let mut h3 = [0u32; 256];
                    accumulate_histogram_u32_4way(chunk, &mut h0, &mut h1, &mut h2, &mut h3);
                    let mut out = [0usize; 256];
                    for i in 0..256 {
                        out[i] = h0[i] as usize + h1[i] as usize + h2[i] as usize + h3[i] as usize;
                    }
                    out
                })
                .reduce(
                    || [0usize; 256],
                    |mut a, b| {
                        for i in 0..256 {
                            a[i] = a[i].wrapping_add(b[i]);
                        }
                        a
                    },
                );
        }
        let mut h0 = [0u32; 256];
        let mut h1 = [0u32; 256];
        let mut h2 = [0u32; 256];
        let mut h3 = [0u32; 256];
        accumulate_histogram_u32_4way(data, &mut h0, &mut h1, &mut h2, &mut h3);
        let mut out = [0usize; 256];
        for i in 0..256 {
            out[i] = h0[i] as usize + h1[i] as usize + h2[i] as usize + h3[i] as usize;
        }
        out
    } else {
        let mut h0 = [0u32; 256];
        let mut h1 = [0u32; 256];
        let mut h2 = [0u32; 256];
        let mut h3 = [0u32; 256];
        for y in 0..height {
            accumulate_histogram_u32_4way(image.row(y), &mut h0, &mut h1, &mut h2, &mut h3);
        }
        let mut out = [0usize; 256];
        for i in 0..256 {
            out[i] = h0[i] as usize + h1[i] as usize + h2[i] as usize + h3[i] as usize;
        }
        out
    }
}

fn histogram_gray_excluding(image: &GrayImage, mask: &BinaryImage) -> [usize; 256] {
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    let width = image.width();
    let words_per_line = mask.words_per_line();
    let mask_words = mask.words();
    for y in 0..image.height() {
        let row = image.row(y);
        let word_row = &mask_words[y * words_per_line..(y + 1) * words_per_line];
        for (word_idx, &word) in word_row.iter().enumerate() {
            if word == u32::MAX {
                continue;
            }
            let x0 = word_idx * 32;
            let x1 = (x0 + 32).min(width);
            if word == 0 {
                accumulate_histogram_u32_4way(&row[x0..x1], &mut h0, &mut h1, &mut h2, &mut h3);
            } else {
                let valid_bits = x1 - x0;
                let valid_mask = if valid_bits == 32 {
                    u32::MAX
                } else {
                    !0u32 << (32 - valid_bits)
                };
                let mut included = (!word) & valid_mask;
                while included != 0 {
                    let bit = included.leading_zeros() as usize;
                    let idx = row[x0 + bit] as usize;
                    h0[idx] = h0[idx].wrapping_add(1);
                    included &= !(1u32 << (31 - bit));
                }
            }
        }
    }
    let mut out = [0usize; 256];
    for i in 0..256 {
        out[i] = h0[i] as usize + h1[i] as usize + h2[i] as usize + h3[i] as usize;
    }
    out
}

pub(crate) fn paper_reference(image: &GrayImage) -> u8 {
    let histogram = histogram_gray(image);
    let target = image
        .width()
        .saturating_mul(image.height())
        .saturating_sub(1)
        .saturating_mul(3)
        / 4;
    let mut cumulative = 0usize;
    histogram
        .iter()
        .position(|frequency| {
            cumulative += frequency;
            cumulative > target
        })
        .unwrap_or(255) as u8
}

/// Recover faint print that a selected local threshold dropped, but only as
/// compact raw-plane components aligned with an independent text-row signal.
/// Faint rescue runs for a selected local route or a selected Otsu route, but
/// only after the component-, row-, picture-, and raw-plane gates below pass.
pub(crate) fn rescue_component_scoped_faint_strokes(
    damaged: &BinaryImage,
    raw: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    text_vicinity: Option<&BinaryImage>,
    row_evidence_exclusion: Option<&BinaryImage>,
    requested_mode: BinarizationMode,
    selected_mode: BinarizationMode,
    dpi: f64,
    spread_fallback: bool,
) -> BinaryImage {
    let mut interventions = LineStrokeBudgetInterventions::default();
    rescue_component_scoped_faint_strokes_budgeted(
        damaged,
        raw,
        picture_mask,
        None,
        None,
        text_vicinity,
        row_evidence_exclusion,
        requested_mode,
        selected_mode,
        dpi,
        spread_fallback,
        None,
        true,
        &mut interventions,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn rescue_component_scoped_faint_strokes_budgeted(
    damaged: &BinaryImage,
    raw: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    precomputed_picture_owner: Option<&BinaryImage>,
    picture_owner_slot: Option<&mut Option<BinaryImage>>,
    text_vicinity: Option<&BinaryImage>,
    row_evidence_exclusion: Option<&BinaryImage>,
    requested_mode: BinarizationMode,
    selected_mode: BinarizationMode,
    dpi: f64,
    spread_fallback: bool,
    budget: Option<&LineStrokeBudget>,
    compute_lazy_budget: bool,
    interventions: &mut LineStrokeBudgetInterventions,
    raw_gradient_bounds: Option<&mut Option<RawGradientBounds>>,
    raw_paper_reference: Option<&mut Option<u8>>,
    rescue_cache: Option<&mut FaintRescueCache>,
) -> BinaryImage {
    let faint_rescue_enabled = spread_fallback
        || selected_mode == BinarizationMode::Otsu
        || (matches!(
            requested_mode,
            BinarizationMode::Sauvola | BinarizationMode::Wolf
        ) && matches!(
            selected_mode,
            BinarizationMode::Sauvola | BinarizationMode::Wolf
        ));
    if (!faint_rescue_enabled && selected_mode != BinarizationMode::Wolf)
        || damaged.width() == 0
        || damaged.height() == 0
    {
        return damaged.clone();
    }
    assert_eq!(
        (damaged.width(), damaged.height()),
        (raw.width(), raw.height())
    );
    debug_assert!(picture_mask.is_none_or(|mask| {
        mask.width() == damaged.width() && mask.height() == damaged.height()
    }));
    debug_assert!(precomputed_picture_owner.is_none_or(|mask| {
        mask.width() == damaged.width() && mask.height() == damaged.height()
    }));
    debug_assert!(text_vicinity.is_none_or(|mask| {
        mask.width() == damaged.width() && mask.height() == damaged.height()
    }));
    debug_assert!(row_evidence_exclusion.is_none_or(|mask| {
        mask.width() == damaged.width() && mask.height() == damaged.height()
    }));

    let paper = match raw_paper_reference {
        Some(slot) => *slot.get_or_insert_with(|| paper_reference(raw)),
        None => paper_reference(raw),
    };
    let owned_picture_owner;
    let picture_owner: Option<&BinaryImage> = if let Some(owner) = precomputed_picture_owner {
        Some(owner)
    } else if let Some(mask) = picture_mask {
        match picture_owner_slot {
            Some(slot) => Some(slot.get_or_insert_with(|| protected_picture_mask(mask, dpi))),
            None => {
                owned_picture_owner = protected_picture_mask(mask, dpi);
                Some(&owned_picture_owner)
            }
        }
    } else {
        None
    };
    let candidate_threshold = paper.saturating_sub(RESCUE_CANDIDATE_DEPTH);
    let build_candidates_and_components =
        || -> Option<(ComponentMap, scan_primitives::ComponentRuns)> {
            let mut candidates = if candidate_threshold == u8::MAX {
                BinaryImage::from_row_words(raw.width(), raw.height(), |_y, out| out.fill(u32::MAX))
            } else {
                scan_primitives::threshold::threshold_global(raw, candidate_threshold + 1)
            };
            if let Some(owner) = picture_owner {
                candidates = candidates.into_subtract(owner);
            }
            if candidates.count_black() == 0 {
                return None;
            }
            let map = ComponentMap::from_binary(&candidates);
            let runs = map.runs_by_component();
            Some((map, runs))
        };
    let gradient_radius = raw_gradient_radius(dpi);
    let local_gradient_bounds;
    let gradient_bounds = match raw_gradient_bounds {
        Some(slot) => slot.get_or_insert_with(|| compute_raw_gradient_bounds(raw, dpi)),
        None => {
            local_gradient_bounds = compute_raw_gradient_bounds(raw, dpi);
            &local_gradient_bounds
        }
    };
    let raw_gradient = &gradient_bounds.gradient;
    // The crispness window is intentionally small, but depth must see past a
    // complete glyph interior to the nearby paper. A wider local paper field
    // does that for text while leaving a broad shadow's interior shallow.
    let paper_radius = (dpi * 0.80 / 25.4).round().clamp(3.0, 12.0) as usize;
    let row_tolerance = (dpi * 0.65 / 25.4).round().clamp(1.0, 8.0) as usize;
    let need_independent_row_profile =
        text_vicinity.is_none() || selected_mode == BinarizationMode::Wolf;

    let owned_components;
    let owned_row_signal;
    let local_paper_owned;
    let independent_row_profile_owned;
    let record_pass1 = budget.is_none() && !compute_lazy_budget;
    let mut rescue_cache = rescue_cache;
    let (components, component_runs, row_signal, local_paper, independent_row_profile): (
        &ComponentMap,
        &scan_primitives::ComponentRuns,
        Option<&BinaryImage>,
        &GrayImage,
        Option<&[usize]>,
    ) = if let Some(cache) = rescue_cache.as_deref_mut() {
        if cache.candidates_empty == Some(true) {
            return damaged.clone();
        }
        if cache.components.is_none() {
            match build_candidates_and_components() {
                Some(pair) => {
                    cache.candidates_empty = Some(false);
                    cache.components = Some(pair);
                }
                None => {
                    cache.candidates_empty = Some(true);
                    return damaged.clone();
                }
            }
        }
        cache.row_signal.get_or_insert_with(|| {
            text_vicinity.map(|mask| {
                let horizontal = (dpi * 3.0 / 25.4).round().max(2.0) as usize;
                dilate(mask, horizontal, row_tolerance)
            })
        });
        cache
            .local_paper
            .get_or_insert_with(|| erode_gray(raw, paper_radius, paper_radius));
        if need_independent_row_profile {
            cache.raw_text_row_profile.get_or_insert_with(|| {
                raw_text_row_profile(
                    raw,
                    picture_owner,
                    row_evidence_exclusion,
                    raw_gradient,
                    paper,
                    dpi,
                )
            });
        }
        let (ref map, ref runs) = cache.components.as_ref().unwrap();
        let signal = cache.row_signal.as_ref().and_then(Option::as_ref);
        let lp = cache.local_paper.as_ref().unwrap();
        let profile = need_independent_row_profile
            .then_some(cache.raw_text_row_profile.as_deref())
            .flatten();
        (map, runs, signal, lp, profile)
    } else {
        match build_candidates_and_components() {
            Some(pair) => {
                owned_components = pair;
            }
            None => return damaged.clone(),
        }
        owned_row_signal = text_vicinity.map(|mask| {
            let horizontal = (dpi * 3.0 / 25.4).round().max(2.0) as usize;
            dilate(mask, horizontal, row_tolerance)
        });
        local_paper_owned = erode_gray(raw, paper_radius, paper_radius);
        let profile = if need_independent_row_profile {
            independent_row_profile_owned = raw_text_row_profile(
                raw,
                picture_owner,
                row_evidence_exclusion,
                raw_gradient,
                paper,
                dpi,
            );
            Some(independent_row_profile_owned.as_slice())
        } else {
            None
        };
        (
            &owned_components.0,
            &owned_components.1,
            owned_row_signal.as_ref(),
            &local_paper_owned,
            profile,
        )
    };
    let minimum_independent_row_support = (dpi * 0.30 / 25.4).round().max(4.0) as usize;
    let mut retained = damaged.clone();
    let candidate_cutoff = paper.saturating_sub(RESCUE_CANDIDATE_DEPTH);

    if selected_mode == BinarizationMode::Wolf {
        let damaged_components = ComponentMap::from_binary(damaged);
        let damaged_runs = damaged_components.runs_by_component();
        let removals: Vec<Vec<(usize, usize)>> = damaged_components
            .components()
            .par_chunks(64)
            .map_init(
                || (Vec::<u8>::new(), Vec::<usize>::new()),
                |(captured_raw, component_rows), chunk| {
                    let mut local_remove = Vec::new();
                    for component in chunk {
                        if !is_text_like_rescue_component(
                            component,
                            dpi,
                            RescueAdmission::HaloStrip,
                        ) {
                            continue;
                        }
                        let comp_runs = damaged_runs.runs_for(component.label);
                        captured_raw.clear();
                        let comp_h = component.bottom - component.top + 1;
                        component_rows.clear();
                        component_rows.resize(comp_h, 0);
                        let mut row_aligned = false;
                        let mut touches_picture_owner = false;
                        for &(ry, rx0, rx1) in comp_runs {
                            let y = ry as usize;
                            let x0 = rx0 as usize;
                            let x1 = rx1 as usize;
                            let raw_row = raw.row(y);
                            captured_raw.extend_from_slice(&raw_row[x0..x1]);
                            component_rows[y - component.top] += x1 - x0;
                            if let Some(owner) = picture_owner {
                                if !touches_picture_owner && (x0..x1).any(|x| owner.get(x, y)) {
                                    touches_picture_owner = true;
                                }
                            }
                            if let Some(signal) = row_signal.as_ref() {
                                if !row_aligned && (x0..x1).any(|x| signal.get(x, y)) {
                                    row_aligned = true;
                                }
                            }
                        }
                        if touches_picture_owner {
                            continue;
                        }
                        if let Some(profile) = independent_row_profile.as_ref() {
                            row_aligned |= (component.top..=component.bottom).any(|y| {
                                profile[y]
                                    >= minimum_independent_row_support
                                        + component_rows[y - component.top]
                            });
                        }
                        if !row_aligned {
                            continue;
                        }
                        let captured_median_raw = median_u8_in_place(captured_raw);
                        if captured_median_raw
                            .is_none_or(|median| median > RESCUE_SOLID_CAPTURED_MEDIAN)
                        {
                            continue;
                        }
                        let left = component.left.saturating_sub(gradient_radius);
                        let right = component
                            .right
                            .saturating_add(gradient_radius)
                            .min(raw.width() - 1);
                        let top = component.top.saturating_sub(gradient_radius);
                        let bottom = component
                            .bottom
                            .saturating_add(gradient_radius)
                            .min(raw.height() - 1);
                        let mut missing = 0usize;
                        let mut deep_missing = 0usize;
                        for y in top..=bottom {
                            let raw_row = raw.row(y);
                            let lp_row = local_paper.row(y);
                            let dmg_words = damaged.row_words(y);
                            let pic_words = picture_owner.map(|owner| owner.row_words(y));
                            for x in left..=right {
                                let sample = raw_row[x];
                                if sample > candidate_cutoff
                                    || ((dmg_words[x >> 5] >> (31 - (x & 31))) & 1 != 0)
                                    || pic_words
                                        .is_some_and(|pw| (pw[x >> 5] >> (31 - (x & 31))) & 1 != 0)
                                {
                                    continue;
                                }
                                missing += 1;
                                if sample <= lp_row[x].saturating_sub(RESCUE_SOLID_DEPTH) {
                                    deep_missing += 1;
                                }
                            }
                        }
                        if missing > 0
                            && deep_missing
                                .saturating_mul(WOLF_SOLID_MAXIMUM_DEEP_MISSING_DENOMINATOR)
                                >= missing
                        {
                            continue;
                        }
                        for &(ry, rx0, rx1) in comp_runs {
                            let y = ry as usize;
                            let raw_row = raw.row(y);
                            for (x, &raw_px) in raw_row
                                .iter()
                                .enumerate()
                                .take(rx1 as usize)
                                .skip(rx0 as usize)
                            {
                                if raw_px >= WOLF_SOLID_STROKE_CEILING
                                    && has_adjacent_damaged_core(damaged, raw, x, y)
                                    && !has_coherent_damaged_noncore_run(damaged, raw, x, y)
                                {
                                    local_remove.push((x, y));
                                }
                            }
                        }
                    }
                    local_remove
                },
            )
            .filter_map(|v| (!v.is_empty()).then_some(v))
            .collect();
        for batch in removals {
            for (x, y) in batch {
                retained.set(x, y, false);
            }
        }
    }

    if !faint_rescue_enabled {
        if record_pass1 {
            if let Some(cache) = rescue_cache {
                cache.pass1_rescue = Some(Pass1RescueReuse {
                    retained: retained.clone(),
                    additions: None,
                });
            }
        }
        return retained;
    }

    let additions: Vec<Vec<(usize, usize, bool)>> = components
        .components()
        .par_chunks(64)
        .map_init(
            || {
                (
                    Vec::<u8>::new(),
                    Vec::<usize>::new(),
                    Vec::<(usize, usize, u8, u8, bool)>::new(),
                )
            },
            |(captured_raw, component_rows, missing_samples), chunk| {
                let mut local_add = Vec::new();
                for component in chunk {
                    if !is_text_like_rescue_component(component, dpi, RescueAdmission::Additive) {
                        continue;
                    }
                    let comp_runs = component_runs.runs_for(component.label);
                    let mut missing = 0usize;
                    let mut qualifying_missing = 0usize;
                    captured_raw.clear();
                    missing_samples.clear();
                    let comp_h = component.bottom - component.top + 1;
                    component_rows.clear();
                    component_rows.resize(comp_h, 0);
                    let mut row_aligned = false;
                    for &(ry, rx0, rx1) in comp_runs {
                        let y = ry as usize;
                        let x0 = rx0 as usize;
                        let x1 = rx1 as usize;
                        let raw_row = raw.row(y);
                        let lp_row = local_paper.row(y);
                        let grad_row = raw_gradient.row(y);
                        let damaged_words = damaged.row_words(y);
                        let signal_words = row_signal.map(|s| s.row_words(y));
                        component_rows[y - component.top] += x1 - x0;
                        for x in x0..x1 {
                            if !row_aligned {
                                if let Some(sw) = signal_words {
                                    if (sw[x >> 5] >> (31 - (x & 31))) & 1 != 0 {
                                        row_aligned = true;
                                    }
                                }
                            }
                            let sample = raw_row[x];
                            if (damaged_words[x >> 5] >> (31 - (x & 31))) & 1 != 0 {
                                captured_raw.push(sample);
                                continue;
                            }
                            missing += 1;
                            let lp = lp_row[x];
                            let crisp_or_deep = is_crisp_or_deep_sample(sample, lp, grad_row[x]);
                            missing_samples.push((x, y, sample, lp, crisp_or_deep));
                            if crisp_or_deep {
                                qualifying_missing += 1;
                            }
                        }
                    }
                    if missing == 0
                        || qualifying_missing < 2
                        || qualifying_missing.saturating_mul(4) < missing
                    {
                        continue;
                    }
                    if row_signal.is_none() {
                        if let Some(profile) = independent_row_profile.as_ref() {
                            row_aligned = (component.top..=component.bottom).any(|y| {
                                profile[y]
                                    >= minimum_independent_row_support
                                        + component_rows[y - component.top]
                            });
                        }
                    }
                    if !row_aligned {
                        continue;
                    }
                    let captured_median_raw = median_u8_in_place(captured_raw);
                    let solid_core_already_captured = captured_median_raw.is_some_and(|median| {
                        median <= RESCUE_SOLID_CAPTURED_MEDIAN
                            && if selected_mode == BinarizationMode::Wolf {
                                missing_samples
                                    .iter()
                                    .filter(|&&(_, _, sample, sample_paper, _)| {
                                        sample <= sample_paper.saturating_sub(RESCUE_SOLID_DEPTH)
                                    })
                                    .count()
                                    .saturating_mul(WOLF_SOLID_MAXIMUM_DEEP_MISSING_DENOMINATOR)
                                    < missing
                            } else {
                                !missing_samples
                                    .iter()
                                    .any(|&(x, y, sample, sample_paper, _)| {
                                        is_component_relative_deep_missing(
                                            sample,
                                            sample_paper,
                                            median,
                                        ) || is_structural_deep_missing(
                                            raw,
                                            candidate_cutoff,
                                            picture_owner,
                                            damaged,
                                            x,
                                            y,
                                            sample,
                                            sample_paper,
                                        )
                                    })
                            }
                    });
                    if solid_core_already_captured {
                        continue;
                    }
                    local_add.reserve(qualifying_missing);
                    for &(x, y, sample, lp, crisp_or_deep) in missing_samples.iter() {
                        if crisp_or_deep {
                            local_add.push((x, y, sample < lp.saturating_sub(BLEED_SHALLOW_DEPTH)));
                        }
                    }
                }
                local_add
            },
        )
        .filter_map(|v| (!v.is_empty()).then_some(v))
        .collect();
    if additions.is_empty() {
        if record_pass1 {
            if let Some(cache) = rescue_cache {
                cache.pass1_rescue = Some(Pass1RescueReuse {
                    retained: retained.clone(),
                    additions: None,
                });
            }
        }
        return retained;
    }
    let mut rescued = BinaryImage::new(damaged.width(), damaged.height());
    let mut source_supported_rescued = BinaryImage::new(damaged.width(), damaged.height());
    for batch in additions {
        for (x, y, supported) in batch {
            rescued.set(x, y, true);
            if supported {
                source_supported_rescued.set(x, y, true);
            }
        }
    }
    if rescued.count_black() == 0 {
        if record_pass1 {
            if let Some(cache) = rescue_cache {
                cache.pass1_rescue = Some(Pass1RescueReuse {
                    retained: retained.clone(),
                    additions: None,
                });
            }
        }
        return retained;
    }
    let rescued = drop_boundary_accretion_clusters(&rescued, &retained, dpi);
    if rescued.count_black() == 0 {
        if record_pass1 {
            if let Some(cache) = rescue_cache {
                cache.pass1_rescue = Some(Pass1RescueReuse {
                    retained: retained.clone(),
                    additions: None,
                });
            }
        }
        return retained;
    }
    let source_supported_rescued = source_supported_rescued.and(&rescued);
    let candidate = retained.or(&rescued);
    if record_pass1 {
        if let Some(cache) = rescue_cache {
            cache.pass1_rescue = Some(Pass1RescueReuse {
                retained,
                additions: Some((rescued, source_supported_rescued)),
            });
        }
        return candidate;
    }
    let lazy_budget = (budget.is_none() && compute_lazy_budget)
        .then(|| LineStrokeBudget::from_binary(damaged, dpi).map(|(b, _, _)| b))
        .flatten();
    let effective_budget = budget.or(lazy_budget.as_ref());
    cap_added_ink_to_stroke_budget(
        &retained,
        candidate,
        Some(&source_supported_rescued),
        effective_budget,
        StrokeBudgetAdditionStage::Rescue,
        interventions,
    )
}

/// Rescue exists to recover stroke material the threshold missed entirely:
/// faded fragments and broken glyph parts that stand on their own. A cluster
/// of proposed pixels that mostly hugs already-captured ink is not missing
/// material — it is the gray halo around a complete stroke, and re-adding it
/// thickens exactly the words whose halos are darkest, amplifying the page's
/// existing weight contrast. Keep a cluster only when most of its pixels sit
/// clear of captured ink; junction pixels of a kept fragment stay with it.
fn drop_boundary_accretion_clusters(
    proposed: &BinaryImage,
    captured: &BinaryImage,
    dpi: f64,
) -> BinaryImage {
    if proposed.count_black() == 0 {
        return proposed.clone();
    }
    let standalone_minimum = RESCUE_STANDALONE_MINIMUM_MM2 * (dpi / 25.4).powi(2);
    let map = ComponentMap::from_binary(proposed);
    let runs = map.runs_by_component();
    let mut kept = proposed.clone();
    for component in map.components() {
        let comp_runs = runs.runs_for(component.label);
        let mut hugging = 0usize;
        for &(ry, rx0, rx1) in comp_runs {
            let y = ry as usize;
            let y_lo = y.saturating_sub(1);
            let y_hi = (y + 1).min(captured.height() - 1);
            for x in rx0 as usize..rx1 as usize {
                let x_lo = x.saturating_sub(1);
                let x_hi = (x + 1).min(captured.width() - 1);
                let adjacent = (y_lo..=y_hi).any(|neighbor_y| {
                    (x_lo..=x_hi).any(|neighbor_x| captured.get(neighbor_x, neighbor_y))
                });
                if adjacent {
                    hugging += 1;
                }
            }
        }
        if (hugging as f64) <= RESCUE_ACCRETION_FRACTION_CAP * component.area as f64
            && (hugging > 0 || component.area as f64 >= standalone_minimum)
        {
            continue;
        }
        for &(ry, rx0, rx1) in comp_runs {
            let y = ry as usize;
            for x in rx0 as usize..rx1 as usize {
                kept.set(x, y, false);
            }
        }
    }
    kept
}

fn has_coherent_damaged_noncore_run(
    damaged: &BinaryImage,
    raw: &GrayImage,
    x: usize,
    y: usize,
) -> bool {
    const MINIMUM_RUN: usize = 5;
    let anchor = raw.get(x, y);
    let width = raw.width() as isize;
    let height = raw.height() as isize;
    [(1isize, 0isize), (0, 1), (1, 1), (1, -1)]
        .into_iter()
        .any(|(dx, dy)| {
            let mut length = 1usize;
            let mut reaches_beyond_core_ring = false;
            for sign in [-1isize, 1] {
                for step in 1..MINIMUM_RUN {
                    let sample_x = x as isize + dx * step as isize * sign;
                    let sample_y = y as isize + dy * step as isize * sign;
                    if sample_x < 0 || sample_y < 0 || sample_x >= width || sample_y >= height {
                        break;
                    }
                    let sx = sample_x as usize;
                    let sy = sample_y as usize;
                    let sample = raw.get(sx, sy);
                    if sample < RESCUE_SOLID_DEPTH || sample != anchor || !damaged.get(sx, sy) {
                        break;
                    }
                    length += 1;
                    reaches_beyond_core_ring |= !has_adjacent_damaged_core(damaged, raw, sx, sy);
                }
            }
            length >= MINIMUM_RUN && reaches_beyond_core_ring
        })
}

fn has_adjacent_damaged_core(damaged: &BinaryImage, raw: &GrayImage, x: usize, y: usize) -> bool {
    let left = x.saturating_sub(1);
    let right = x.saturating_add(1).min(raw.width() - 1);
    let top = y.saturating_sub(1);
    let bottom = y.saturating_add(1).min(raw.height() - 1);
    for sample_y in top..=bottom {
        let raw_row = raw.row(sample_y);
        let dmg_words = damaged.row_words(sample_y);
        for sample_x in left..=right {
            if (sample_x != x || sample_y != y)
                && raw_row[sample_x] < RESCUE_SOLID_DEPTH
                && ((dmg_words[sample_x >> 5] >> (31 - (sample_x & 31))) & 1 != 0)
            {
                return true;
            }
        }
    }
    false
}

fn is_component_relative_deep_missing(raw: u8, local_paper: u8, captured_median: u8) -> bool {
    let absolute_deep = raw <= local_paper.saturating_sub(RESCUE_SOLID_DEPTH);
    let faded_relative_depth = u16::from(local_paper.saturating_sub(captured_median)) * 2 / 5;
    absolute_deep
        || (local_paper <= 240 && u16::from(raw) + faded_relative_depth <= u16::from(local_paper))
}

#[allow(clippy::too_many_arguments)]
fn is_structural_deep_missing(
    raw_img: &GrayImage,
    candidate_cutoff: u8,
    picture_owner: Option<&BinaryImage>,
    damaged: &BinaryImage,
    x: usize,
    y: usize,
    raw: u8,
    local_paper: u8,
) -> bool {
    if raw > local_paper.saturating_sub(RESCUE_STRUCTURAL_DEPTH) {
        return false;
    }
    let left = x.saturating_sub(1);
    let right = x.saturating_add(1).min(damaged.width() - 1);
    let top = y.saturating_sub(1);
    let bottom = y.saturating_add(1).min(damaged.height() - 1);
    // `(x, y)` is in the 8-connected candidate component, so any 8-neighbor in
    // `candidates` (`raw <= candidate_cutoff && !picture_owner`) shares its label.
    !(top..=bottom).any(|sample_y| {
        let raw_row = raw_img.row(sample_y);
        (left..=right).any(|sample_x| {
            (sample_x != x || sample_y != y)
                && damaged.get(sample_x, sample_y)
                && raw_row[sample_x] <= candidate_cutoff
                && picture_owner.is_none_or(|o| !o.get(sample_x, sample_y))
        })
    })
}

fn median_u8_in_place(values: &mut [u8]) -> Option<u8> {
    let len = values.len();
    if len == 0 {
        return None;
    }
    let middle = len / 2;
    let (_, &mut upper, _) = values.select_nth_unstable(middle);
    Some(if len.is_multiple_of(2) {
        let lower = values[..middle].iter().copied().max().unwrap_or(upper);
        ((u16::from(lower) + u16::from(upper)) / 2) as u8
    } else {
        upper
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `raw.len() == raw_gradient.len()`.
unsafe fn count_raw_text_signals_slice_avx2(
    raw: &[u8],
    raw_gradient: &[u8],
    depth_threshold: u8,
    crisp_threshold: u8,
) -> (usize, usize) {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8,
        _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8,
    };
    let len = raw.len();
    let v_depth = _mm256_set1_epi8(depth_threshold as i8);
    let v_crisp = _mm256_set1_epi8(crisp_threshold as i8);
    let rp = raw.as_ptr();
    let gp = raw_gradient.as_ptr();
    let mut count = 0usize;
    let mut i = 0usize;
    while i + 32 <= len {
        let r = _mm256_loadu_si256(rp.add(i).cast());
        let g = _mm256_loadu_si256(gp.add(i).cast());
        let dark = _mm256_cmpeq_epi8(_mm256_min_epu8(r, v_depth), r);
        let crisp = _mm256_cmpeq_epi8(_mm256_max_epu8(g, v_crisp), g);
        let hit = _mm256_or_si256(dark, crisp);
        count = count.wrapping_add((_mm256_movemask_epi8(hit) as u32).count_ones() as usize);
        i = i.wrapping_add(32);
    }
    (count, i)
}

#[inline]
fn count_raw_text_signals_slice(
    raw: &[u8],
    raw_gradient: &[u8],
    depth_threshold: u8,
    crisp_threshold: u8,
) -> usize {
    let len = raw.len().min(raw_gradient.len());
    let mut count = 0usize;
    let mut i = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let v_depth = u8x16_splat(depth_threshold);
        let v_crisp = u8x16_splat(crisp_threshold);
        while i + 16 <= len {
            let r = unsafe { v128_load(raw.as_ptr().add(i) as *const v128) };
            let g = unsafe { v128_load(raw_gradient.as_ptr().add(i) as *const v128) };
            let dark = u8x16_le(r, v_depth);
            let crisp = u8x16_ge(g, v_crisp);
            let hit = v128_or(dark, crisp);
            count += (u8x16_bitmask(hit) as u32).count_ones() as usize;
            i += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddlvq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vld1q_u8, vorrq_u8, vsubq_u8,
        };
        let rp = raw.as_ptr();
        let gp = raw_gradient.as_ptr();
        // SAFETY: `i + 16 <= len <= raw.len().min(raw_gradient.len())`.
        unsafe {
            let v_depth = vdupq_n_u8(depth_threshold);
            let v_crisp = vdupq_n_u8(crisp_threshold);
            let zero = vdupq_n_u8(0);
            while i + 16 <= len {
                let mut acc = zero;
                let end = (i + 255 * 16).min(len & !15);
                while i < end {
                    let r = vld1q_u8(rp.add(i));
                    let g = vld1q_u8(gp.add(i));
                    let hit = vorrq_u8(vcleq_u8(r, v_depth), vcgeq_u8(g, v_crisp));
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
        // `raw[..len].len() == raw_gradient[..len].len()`.
        let (simd_count, consumed) = unsafe {
            count_raw_text_signals_slice_avx2(
                &raw[..len],
                &raw_gradient[..len],
                depth_threshold,
                crisp_threshold,
            )
        };
        count = count.wrapping_add(simd_count);
        i = consumed;
    }
    while i < len {
        if raw[i] <= depth_threshold || raw_gradient[i] >= crisp_threshold {
            count = count.wrapping_add(1);
        }
        i = i.wrapping_add(1);
    }
    count
}

fn raw_text_row_profile(
    raw: &GrayImage,
    picture_owner: Option<&BinaryImage>,
    row_evidence_exclusion: Option<&BinaryImage>,
    raw_gradient: &GrayImage,
    paper: u8,
    dpi: f64,
) -> Vec<usize> {
    let width = raw.width();
    let depth_threshold = paper.saturating_sub(RESCUE_ROW_SIGNAL_DEPTH);
    let crisp_threshold = RESCUE_ROW_SIGNAL_CRISPNESS as u8;
    let mut profile = vec![0usize; raw.height()];
    match (picture_owner, row_evidence_exclusion) {
        (None, None) => {
            for (y, row_count) in profile.iter_mut().enumerate() {
                *row_count = count_raw_text_signals_slice(
                    raw.row(y),
                    raw_gradient.row(y),
                    depth_threshold,
                    crisp_threshold,
                );
            }
        }
        _ => {
            let wpl = picture_owner
                .or(row_evidence_exclusion)
                .map_or(0, BinaryImage::words_per_line);
            let pic_words = picture_owner.map(BinaryImage::words);
            let excl_words = row_evidence_exclusion.map(BinaryImage::words);
            for (y, row_count) in profile.iter_mut().enumerate() {
                let raw_row = raw.row(y);
                let grad_row = raw_gradient.row(y);
                let row_word_offset = y * wpl;
                let mut count = 0usize;
                for word_idx in 0..wpl {
                    let excluded_word = pic_words.map_or(0, |w| w[row_word_offset + word_idx])
                        | excl_words.map_or(0, |w| w[row_word_offset + word_idx]);
                    if excluded_word == u32::MAX {
                        continue;
                    }
                    let x0 = word_idx * 32;
                    let x1 = (x0 + 32).min(width);
                    if excluded_word == 0 {
                        count += count_raw_text_signals_slice(
                            &raw_row[x0..x1],
                            &grad_row[x0..x1],
                            depth_threshold,
                            crisp_threshold,
                        );
                    } else {
                        let valid_bits = x1 - x0;
                        let valid_mask = if valid_bits == 32 {
                            u32::MAX
                        } else {
                            !0u32 << (32 - valid_bits)
                        };
                        let mut active = (!excluded_word) & valid_mask;
                        while active != 0 {
                            let bit = active.leading_zeros() as usize;
                            let x = x0 + bit;
                            if raw_row[x] <= depth_threshold || grad_row[x] >= crisp_threshold {
                                count += 1;
                            }
                            active &= !(1u32 << (31 - bit));
                        }
                    }
                }
                *row_count = count;
            }
        }
    }
    let band_radius = (dpi * 0.45 / 25.4).round().clamp(1.0, 6.0) as usize;
    let mut banded = vec![0usize; raw.height()];
    for (y, target) in banded.iter_mut().enumerate() {
        *target = (y.saturating_sub(band_radius)
            ..=y.saturating_add(band_radius)
                .min(raw.height().saturating_sub(1)))
            .map(|sample_y| profile[sample_y])
            .max()
            .unwrap_or(0);
    }
    banded
}

/// Which of the two rescue passes is asking whether a component is text-like.
///
/// The passes need different extent bounds because they can do different damage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RescueAdmission {
    /// Additive faint-ink rescue. It can turn paper into ink, so a component
    /// larger than a single glyph in any direction must never be admitted.
    Additive,
    /// Subtractive Wolf halo strip. It can only remove halo, never fabricate
    /// ink, so the longest-side bound does not apply and is actively harmful:
    /// the halo is what fuses adjacent letters into one multi-letter blob, so
    /// an extent cap rejects exactly the components whose halo most needs
    /// removing, leaving them at full Wolf weight beside de-haloed neighbours.
    /// Height still confines admission to text-line-sized material.
    HaloStrip,
}

/// Checks the extent perpendicular to a horizontal morphology bridge.
///
/// A bridge can join a whole text line or several rule fragments, so the
/// component width is not a trustworthy thickness measure after that pass.
/// Keeping this predicate shared makes the halo and rule recovery passes use
/// the same fusion-aware admission rule without changing either threshold.
pub(crate) fn is_horizontally_fused_extent_admissible(
    component: &scan_primitives::Component,
    maximum_cross_bridge_extent: usize,
) -> bool {
    let height = component.bottom - component.top + 1;
    height <= maximum_cross_bridge_extent
}

fn is_text_like_rescue_component(
    component: &scan_primitives::Component,
    dpi: f64,
    admission: RescueAdmission,
) -> bool {
    let px_per_mm = dpi.max(1.0) / 25.4;
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    let major = width.max(height);
    let minor = width.min(height);
    let aspect = major as f64 / minor.max(1) as f64;
    let average_stroke = component.area as f64 / major.max(1) as f64;
    let maximum_extent = (px_per_mm * 8.0).round().max(4.0) as usize;
    let maximum_area = (px_per_mm * 4.5).round().max(16.0).powf(2.0) as usize;
    let minimum_stroke = (px_per_mm * 0.08).max(0.75);
    let maximum_stroke = (px_per_mm * 2.5).max(2.0);

    let extent_admitted = match admission {
        RescueAdmission::Additive => {
            major <= maximum_extent && aspect <= 10.0 && component.area <= maximum_area
        }
        RescueAdmission::HaloStrip => {
            is_horizontally_fused_extent_admissible(component, maximum_extent)
        }
    };

    component.area >= 2
        && extent_admitted
        && minor >= 1
        && average_stroke >= minimum_stroke
        && average_stroke <= maximum_stroke
}

pub(crate) fn is_crisp_or_deep_sample(sample: u8, local_paper: u8, gradient: u8) -> bool {
    sample < local_paper.saturating_sub(BLEED_SHALLOW_DEPTH)
        || u16::from(gradient) >= BLEED_CRISPNESS_FLOOR
}

fn tile_paper_values(image: &GrayImage, paper_floor: Option<u8>) -> Vec<f64> {
    let mut paper = Vec::with_capacity(16);
    for tile_y in 0..4 {
        let top = tile_y * image.height() / 4;
        let bottom = ((tile_y + 1) * image.height() / 4).max(top + 1);
        for tile_x in 0..4 {
            let left = tile_x * image.width() / 4;
            let right = ((tile_x + 1) * image.width() / 4).max(left + 1);
            let mut histogram = [0usize; 256];
            let mut count = 0usize;
            let mut visible_paper = 0usize;
            for y in top..bottom.min(image.height()) {
                for x in left..right.min(image.width()) {
                    let value = image.get(x, y);
                    histogram[value as usize] += 1;
                    visible_paper += usize::from(paper_floor.is_none_or(|floor| value >= floor));
                    count += 1;
                }
            }
            if paper_floor.is_some()
                && visible_paper as f64 / (count.max(1) as f64) < TILE_PAPER_FRACTION_FLOOR
            {
                continue;
            }
            let target = ((count.saturating_sub(1)) as f64 * 0.8).round() as usize;
            let mut cumulative = 0usize;
            let value = histogram
                .into_iter()
                .enumerate()
                .find_map(|(value, frequency)| {
                    cumulative += frequency;
                    (cumulative > target).then_some(value as f64)
                })
                .unwrap_or(255.0);
            paper.push(value);
        }
    }
    paper
}

fn paper_spread(paper: &[f64]) -> f64 {
    let mean = paper.iter().sum::<f64>() / paper.len().max(1) as f64;
    (paper
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / paper.len().max(1) as f64)
        .sqrt()
}

fn edge_density(image: &GrayImage) -> f64 {
    if image.width() < 2 || image.height() < 2 {
        return 0.0;
    }
    let mut edges = 0usize;
    let mut count = 0usize;
    for y in 1..image.height() {
        for x in 1..image.width() {
            let value = image.get(x, y);
            let gradient = value.abs_diff(image.get(x - 1, y)) as usize
                + value.abs_diff(image.get(x, y - 1)) as usize;
            edges += usize::from(gradient >= 32);
            count += 1;
        }
    }
    edges as f64 / count.max(1) as f64
}

fn estimated_stroke_width(binary: &BinaryImage) -> f64 {
    // Run lengths live in 1..=32, so a fixed histogram replaces collecting
    // and sorting millions of runs; rows accumulate independently over packed words.
    let width = binary.width();
    let height = binary.height();
    let wpl = binary.words_per_line();
    let words = binary.words();
    let (histogram, total) = (0..height)
        .into_par_iter()
        .map(|y| {
            let mut local = [0usize; 33];
            let mut count = 0usize;
            let mut run_len = 0usize;
            let row = &words[y * wpl..(y + 1) * wpl];
            for (wx, &word) in row.iter().enumerate() {
                let valid_bits = (width - wx * 32).min(32);
                if word == 0 {
                    if run_len > 0 {
                        if run_len <= 32 {
                            local[run_len] += 1;
                            count += 1;
                        }
                        run_len = 0;
                    }
                    continue;
                }
                if word == u32::MAX && valid_bits == 32 {
                    run_len += 32;
                    continue;
                }
                let mut rem = valid_bits;
                let mut w = word;
                while rem > 0 {
                    if (w & 0x8000_0000) == 0 {
                        if run_len > 0 {
                            if run_len <= 32 {
                                local[run_len] += 1;
                                count += 1;
                            }
                            run_len = 0;
                        }
                        let zeros = (w.leading_zeros() as usize).min(rem);
                        w = w.checked_shl(zeros as u32).unwrap_or(0);
                        rem -= zeros;
                    } else {
                        let ones = (w.leading_ones() as usize).min(rem);
                        run_len += ones;
                        w = w.checked_shl(ones as u32).unwrap_or(0);
                        rem -= ones;
                    }
                }
            }
            if run_len > 0 && run_len <= 32 {
                local[run_len] += 1;
                count += 1;
            }
            (local, count)
        })
        .reduce(
            || ([0usize; 33], 0usize),
            |(mut left, left_count), (right, right_count)| {
                for (target, value) in left.iter_mut().zip(right) {
                    *target += value;
                }
                (left, left_count + right_count)
            },
        );
    if total == 0 {
        return 0.0;
    }
    let mut cumulative = 0usize;
    for (length, &count) in histogram.iter().enumerate() {
        cumulative += count;
        if cumulative > total / 2 {
            return length as f64;
        }
    }
    0.0
}

fn dark_border_coverage(image: &GrayImage, threshold: u8) -> f64 {
    let band = image.width().min(image.height()).div_ceil(30).max(1);
    let mut dark = 0usize;
    let mut count = 0usize;
    for y in 0..image.height() {
        for x in 0..image.width() {
            if x < band || y < band || x + band >= image.width() || y + band >= image.height() {
                dark += usize::from(image.get(x, y) < threshold);
                count += 1;
            }
        }
    }
    dark as f64 / count.max(1) as f64
}

fn binary_agreement(left: &BinaryImage, right: &BinaryImage) -> f64 {
    let mut matching = 0usize;
    let count = left.width().saturating_mul(left.height());
    for y in 0..left.height() {
        for x in 0..left.width() {
            matching += usize::from(left.get(x, y) == right.get(x, y));
        }
    }
    matching as f64 / count.max(1) as f64
}

pub fn binary_to_gray(binary: &BinaryImage) -> GrayImage {
    let width = binary.width();
    let height = binary.height();
    let mut output = GrayImage::new(width, height, 255);
    let wpl = binary.words_per_line();
    let words = binary.words();
    for y in 0..height {
        let row_words = &words[y * wpl..(y + 1) * wpl];
        let out_row = output.row_mut(y);
        for (wi, &word) in row_words.iter().enumerate() {
            if word == 0 {
                continue;
            }
            let base = wi * 32;
            if word == u32::MAX {
                let end = (base + 32).min(width);
                out_row[base..end].fill(0);
                continue;
            }
            let mut w = word;
            while w != 0 {
                let bit = w.leading_zeros() as usize;
                let x = base + bit;
                if x >= width {
                    break;
                }
                out_row[x] = 0;
                w &= !(1u32 << (31 - bit));
            }
        }
    }
    output
}

pub fn smooth_edges(source: &BinaryImage) -> BinaryImage {
    smooth_edges_with_profile(source, SmoothProfile::Legacy)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SmoothProfile {
    Legacy,
    TopologySafe,
}

fn smooth_edges_for_page(source: &BinaryImage, dpi: f64) -> BinaryImage {
    let profile = resolve_smooth_profile(source, dpi);
    let smoothed = smooth_edges_with_profile(source, profile);
    if !smoothing_exceeds_page_growth_limit(source, &smoothed, profile) {
        return smoothed;
    }
    if profile == SmoothProfile::TopologySafe {
        return source.clone();
    }
    let topology_safe = smooth_edges_with_profile(source, SmoothProfile::TopologySafe);
    if smoothing_exceeds_page_growth_limit(source, &topology_safe, SmoothProfile::TopologySafe) {
        source.clone()
    } else {
        topology_safe
    }
}

fn smoothing_exceeds_page_growth_limit(
    source: &BinaryImage,
    smoothed: &BinaryImage,
    profile: SmoothProfile,
) -> bool {
    if profile == SmoothProfile::Legacy {
        return smoothing_exceeds_edge_growth_limit(source, smoothed);
    }
    let growth = smoothed.count_black().saturating_sub(source.count_black());
    (growth as u128) * 100 > (source.count_black() as u128) * 8
}

fn smoothing_exceeds_edge_growth_limit(source: &BinaryImage, smoothed: &BinaryImage) -> bool {
    let growth = smoothed.count_black().saturating_sub(source.count_black());
    growth > 64 || (growth as u128) * 40 > (binary_edge_length(source) as u128) * 9
}

fn binary_edge_length(source: &BinaryImage) -> usize {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return 0;
    }
    let wpl = source.words_per_line();
    let words = source.words();
    let tail_bits = width % 32;
    let tail_mask = if tail_bits == 0 {
        u32::MAX
    } else {
        !0u32 << (32 - tail_bits)
    };
    let mut edges = 0usize;
    for y in 0..height {
        let row = &words[y * wpl..(y + 1) * wpl];
        if y == 0 {
            edges += row.iter().map(|w| w.count_ones() as usize).sum::<usize>();
        }
        if y + 1 == height {
            edges += row.iter().map(|w| w.count_ones() as usize).sum::<usize>();
        } else {
            let next_row = &words[(y + 1) * wpl..(y + 2) * wpl];
            for (&a, &b) in row.iter().zip(next_row) {
                edges += (a ^ b).count_ones() as usize;
            }
        }
        edges += usize::from((row[0] >> 31) != 0);
        let right_bit = if tail_bits == 0 { 0 } else { 32 - tail_bits };
        edges += usize::from(((row[wpl - 1] >> right_bit) & 1) != 0);
        for wx in 0..wpl {
            let cur = row[wx];
            let next_msb = if wx + 1 < wpl { row[wx + 1] >> 31 } else { 0 };
            let shifted = (cur << 1) | next_msb;
            let mask = if wx + 1 == wpl {
                if tail_bits == 0 {
                    !1u32
                } else if tail_bits == 1 {
                    0u32
                } else {
                    tail_mask & !(1u32 << right_bit)
                }
            } else {
                u32::MAX
            };
            edges += ((cur ^ shifted) & mask).count_ones() as usize;
        }
    }
    edges
}

fn resolve_smooth_profile(source: &BinaryImage, _dpi: f64) -> SmoothProfile {
    let stroke_width = estimated_stroke_width(source);
    if (1.0..=12.0).contains(&stroke_width) {
        SmoothProfile::TopologySafe
    } else {
        SmoothProfile::Legacy
    }
}

fn smooth_edges_with_profile(source: &BinaryImage, profile: SmoothProfile) -> BinaryImage {
    if source.width() < 3 || source.height() < 3 {
        return source.clone();
    }
    if profile == SmoothProfile::TopologySafe {
        return smooth_edges_with_topology_lut(source);
    }
    BinaryImage::from_fn_parallel(source.width(), source.height(), |x, y| {
        if x == 0 || y == 0 || x + 1 == source.width() || y + 1 == source.height() {
            return source.get(x, y);
        }
        let north = source.get(x, y - 1);
        let south = source.get(x, y + 1);
        let west = source.get(x - 1, y);
        let east = source.get(x + 1, y);
        let diagonals = [
            source.get(x - 1, y - 1),
            source.get(x + 1, y - 1),
            source.get(x - 1, y + 1),
            source.get(x + 1, y + 1),
        ];
        let cardinal_count = [north, south, west, east]
            .into_iter()
            .filter(|value| *value)
            .count();
        let neighbor_count = cardinal_count + diagonals.into_iter().filter(|value| *value).count();
        let center = source.get(x, y);
        if !center {
            neighbor_count >= 5 && ((north && south) || (west && east))
        } else {
            neighbor_count > 1
        }
    })
}

static TOPOLOGY_SMOOTH_LUT: OnceLock<[bool; 512]> = OnceLock::new();
static TOPOLOGY_SMOOTH_MSB_LUT: OnceLock<[bool; 512]> = OnceLock::new();

fn topology_smooth_lut() -> &'static [bool; 512] {
    TOPOLOGY_SMOOTH_LUT.get_or_init(|| {
        let mut lut = [false; 512];
        for (pattern, output) in lut.iter_mut().enumerate() {
            *output = topology_checked_center(pattern as u16);
        }
        lut
    })
}

fn reverse_3_bits(row: u16) -> u16 {
    ((row & 1) << 2) | (row & 2) | ((row & 4) >> 2)
}

fn topology_smooth_msb_lut() -> &'static [bool; 512] {
    TOPOLOGY_SMOOTH_MSB_LUT.get_or_init(|| {
        let lut = topology_smooth_lut();
        let mut msb_lut = [false; 512];
        for (msb_pattern, output) in msb_lut.iter_mut().enumerate() {
            let pattern = msb_pattern as u16;
            let original = reverse_3_bits(pattern & 7)
                | (reverse_3_bits((pattern >> 3) & 7) << 3)
                | (reverse_3_bits((pattern >> 6) & 7) << 6);
            *output = lut[original as usize];
        }
        msb_lut
    })
}

fn smooth_edges_with_topology_lut(source: &BinaryImage) -> BinaryImage {
    let width = source.width();
    let height = source.height();
    if width < 3 || height < 3 {
        return source.clone();
    }
    let msb_lut = topology_smooth_msb_lut();
    let wpl = source.words_per_line();
    let src_words = source.words();
    let fill_row = |y: usize, out_row: &mut [u32]| {
        if y == 0 || y + 1 == height {
            let row_start = y * wpl;
            out_row.copy_from_slice(&src_words[row_start..row_start + wpl]);
            return;
        }
        let top_row = &src_words[(y - 1) * wpl..y * wpl];
        let mid_row = &src_words[y * wpl..(y + 1) * wpl];
        let bot_row = &src_words[(y + 1) * wpl..(y + 2) * wpl];
        for (wx, target) in out_row.iter_mut().enumerate() {
            let t = top_row[wx];
            let m = mid_row[wx];
            let b = bot_row[wx];
            let t_prev = if wx > 0 { top_row[wx - 1] & 1 } else { 0 };
            let m_prev = if wx > 0 { mid_row[wx - 1] & 1 } else { 0 };
            let b_prev = if wx > 0 { bot_row[wx - 1] & 1 } else { 0 };
            let t_next = if wx + 1 < wpl {
                top_row[wx + 1] >> 31
            } else {
                0
            };
            let m_next = if wx + 1 < wpl {
                mid_row[wx + 1] >> 31
            } else {
                0
            };
            let b_next = if wx + 1 < wpl {
                bot_row[wx + 1] >> 31
            } else {
                0
            };
            let t_ext = (u64::from(t_prev) << 33) | (u64::from(t) << 1) | u64::from(t_next);
            let m_ext = (u64::from(m_prev) << 33) | (u64::from(m) << 1) | u64::from(m_next);
            let b_ext = (u64::from(b_prev) << 33) | (u64::from(b) << 1) | u64::from(b_next);
            // `msb_lut[0]` is `false` and `m == 0` implies border bits in this word are 0.
            if (t_ext | m_ext | b_ext) == 0 {
                continue;
            }
            let base_x = wx * 32;
            if wx > 0 && base_x + 32 < width {
                let t_any = ((t_ext >> 2) | (t_ext >> 1) | t_ext) as u32;
                let m_any = ((m_ext >> 2) | (m_ext >> 1) | m_ext) as u32;
                let b_any = ((b_ext >> 2) | (b_ext >> 1) | b_ext) as u32;
                let any_black = t_any | m_any | b_any;
                let t_all = ((t_ext >> 2) & (t_ext >> 1) & t_ext) as u32;
                let m_all = ((m_ext >> 2) & (m_ext >> 1) & m_ext) as u32;
                let b_all = ((b_ext >> 2) & (b_ext >> 1) & b_ext) as u32;
                let all_black = t_all & m_all & b_all;
                let mut word = all_black;
                let mut active = any_black & !all_black;
                while active != 0 {
                    let bit = active.leading_zeros() as usize;
                    let shift = 31 - bit;
                    active &= !(1u32 << shift);
                    let pattern = (((t_ext >> shift) & 7)
                        | (((m_ext >> shift) & 7) << 3)
                        | (((b_ext >> shift) & 7) << 6)) as usize;
                    if msb_lut[pattern] {
                        word |= 1u32 << shift;
                    }
                }
                *target = word;
            } else {
                let mut word = 0u32;
                let valid_bits = (width - base_x).min(32);
                for bit in 0..valid_bits {
                    let x = base_x + bit;
                    let shift = 31 - bit;
                    let black = if x == 0 || x + 1 == width {
                        (m & (1u32 << shift)) != 0
                    } else {
                        let pattern = (((t_ext >> shift) & 7)
                            | (((m_ext >> shift) & 7) << 3)
                            | (((b_ext >> shift) & 7) << 6))
                            as usize;
                        msb_lut[pattern]
                    };
                    if black {
                        word |= 1u32 << shift;
                    }
                }
                *target = word;
            }
        }
    };
    if scan_primitives::parallel::current_num_threads() > 1 {
        let mut out_words = vec![0u32; wpl * height];
        out_words
            .par_chunks_mut(wpl)
            .enumerate()
            .for_each(|(y, out_row)| fill_row(y, out_row));
        BinaryImage::from_row_words(width, height, |y, row| {
            row.copy_from_slice(&out_words[y * wpl..(y + 1) * wpl]);
        })
    } else {
        BinaryImage::from_row_words(width, height, fill_row)
    }
}

fn topology_checked_center(pattern: u16) -> bool {
    let center = pattern & (1 << 4) != 0;
    let proposed = legacy_center_decision(pattern);
    if proposed == center {
        return center;
    }
    let neighbor_count = (pattern & !(1 << 4)).count_ones();
    if center && neighbor_count < 2 {
        return center;
    }
    let changed = if proposed {
        pattern | (1 << 4)
    } else {
        pattern & !(1 << 4)
    };
    let preserves_ink = neighborhood_component_count(pattern, true, true)
        == neighborhood_component_count(changed, true, true);
    let preserves_paper = neighborhood_component_count(pattern, false, false)
        == neighborhood_component_count(changed, false, false);
    if preserves_ink && preserves_paper {
        proposed
    } else {
        center
    }
}

fn legacy_center_decision(pattern: u16) -> bool {
    let center = pattern & (1 << 4) != 0;
    let black = |bit: usize| pattern & (1 << bit) != 0;
    let north = black(1);
    let west = black(3);
    let east = black(5);
    let south = black(7);
    let neighbor_count = (pattern & !(1 << 4)).count_ones();
    if !center && neighbor_count >= 5 && ((north && south) || (west && east)) {
        true
    } else if center && neighbor_count <= 1 {
        false
    } else {
        center
    }
}

fn neighborhood_component_count(pattern: u16, black: bool, eight_connected: bool) -> usize {
    let mut visited = [false; 9];
    let mut count = 0usize;
    for start in 0..9 {
        if visited[start] || ((pattern & (1 << start) != 0) != black) {
            continue;
        }
        count += 1;
        let mut stack = [0usize; 9];
        let mut length = 1usize;
        stack[0] = start;
        visited[start] = true;
        while length > 0 {
            length -= 1;
            let current = stack[length];
            let current_x = current % 3;
            let current_y = current / 3;
            for (candidate, candidate_visited) in visited.iter_mut().enumerate() {
                if *candidate_visited || ((pattern & (1 << candidate) != 0) != black) {
                    continue;
                }
                let candidate_x = candidate % 3;
                let candidate_y = candidate / 3;
                let delta_x = current_x.abs_diff(candidate_x);
                let delta_y = current_y.abs_diff(candidate_y);
                let adjacent = if eight_connected {
                    delta_x <= 1 && delta_y <= 1 && delta_x + delta_y > 0
                } else {
                    delta_x + delta_y == 1
                };
                if adjacent {
                    *candidate_visited = true;
                    stack[length] = candidate;
                    length += 1;
                }
            }
        }
    }
    count
}

pub fn despeckle_connected(source: &BinaryImage, dpi: f64) -> BinaryImage {
    despeckle_connected_with_calibration_config(source, dpi, CalibrationConfig::default())
}

#[doc(hidden)]
pub fn despeckle_connected_with_calibration_config(
    source: &BinaryImage,
    dpi: f64,
    calibration_config: CalibrationConfig,
) -> BinaryImage {
    let calibration = PageCalibration::estimate_from_binary(source, dpi, calibration_config);
    despeckle_connected_impl(source, None, dpi, calibration, DespeckleLevel::Normal, true).image
}

pub(crate) fn despeckle_connected_calibrated(
    source: &BinaryImage,
    dpi: f64,
    calibration: PageCalibration,
) -> BinaryImage {
    despeckle_connected_calibrated_with_map(source, dpi, calibration).0
}

pub(crate) fn despeckle_connected_calibrated_with_map(
    source: &BinaryImage,
    dpi: f64,
    calibration: PageCalibration,
) -> (BinaryImage, Option<ComponentMap>) {
    let components = ComponentMap::from_binary(source);
    let outcome = despeckle_connected_impl_with_map(
        source,
        &components,
        None,
        None,
        dpi,
        calibration,
        DespeckleLevel::Normal,
        true,
    );
    // Content-box preprocessing has no grayscale evidence and treats an all-small
    // page as potential marginalia/photo structure. Keep its historical fail-open
    // behavior; output despeckling still uses the required top-decile anchors.
    let unchanged = outcome.fallback || outcome.all_kept;
    let image = if outcome.fallback {
        source.clone()
    } else {
        outcome.image
    };
    (image, unchanged.then_some(components))
}

struct DespeckleOutcome {
    image: BinaryImage,
    fallback: bool,
    all_kept: bool,
}

fn rule_scale_component_flags_with_map(
    source: &BinaryImage,
    components: &ComponentMap,
    raw: &GrayImage,
    dpi: f64,
    raw_paper_reference: Option<&mut Option<u8>>,
) -> Vec<bool> {
    debug_assert_eq!(
        (source.width(), source.height()),
        (raw.width(), raw.height())
    );
    let minimum_span = (dpi.max(1.0) * RULE_MINIMUM_SPAN_MM / 25.4)
        .round()
        .max(24.0) as usize;
    let maximum_thickness = (dpi.max(1.0) * RULE_MAXIMUM_THICKNESS_MM / 25.4)
        .round()
        .max(2.0) as usize;
    let thin_thickness = (dpi.max(1.0) * RULE_THIN_THICKNESS_MM / 25.4)
        .round()
        .max(2.0) as usize;
    let mut flags = vec![false; components.components().len() + 1];
    let mut any_geometry_candidate = false;
    for component in components.components() {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let aspect_floor = if height <= thin_thickness { 4 } else { 8 };
        if width >= minimum_span
            && width >= height.saturating_mul(aspect_floor)
            && height <= maximum_thickness
        {
            flags[component.label as usize] = true;
            any_geometry_candidate = true;
        }
    }
    if !any_geometry_candidate {
        return flags;
    }
    let paper = match raw_paper_reference {
        Some(slot) => *slot.get_or_insert_with(|| paper_reference(raw)),
        None => paper_reference(raw),
    };
    let dark_floor = paper.saturating_sub(RULE_RAW_DEPTH);
    let mut raw_dark_pixels = vec![0usize; components.components().len() + 1];
    components.for_each_run(|y, x0, x1, label| {
        let label_idx = label as usize;
        if !flags[label_idx] {
            return;
        }
        let row = raw.row(y);
        let mut dark = 0usize;
        for &value in &row[x0..x1] {
            dark += usize::from(value <= dark_floor);
        }
        raw_dark_pixels[label_idx] += dark;
    });
    for component in components.components() {
        let label = component.label as usize;
        if flags[label] {
            flags[label] = raw_dark_pixels[label] >= minimum_span
                && raw_dark_pixels[label].saturating_mul(2) >= component.area;
        }
    }
    flags
}

fn despeckle_connected_impl(
    source: &BinaryImage,
    normalized: Option<&GrayImage>,
    dpi: f64,
    calibration: PageCalibration,
    level: DespeckleLevel,
    use_attachment_graph: bool,
) -> DespeckleOutcome {
    let components = ComponentMap::from_binary(source);
    despeckle_connected_impl_with_map(
        source,
        &components,
        normalized,
        None,
        dpi,
        calibration,
        level,
        use_attachment_graph,
    )
}

#[allow(clippy::too_many_arguments)]
fn despeckle_connected_impl_with_map(
    source: &BinaryImage,
    components: &ComponentMap,
    normalized: Option<&GrayImage>,
    protected_rule_components: Option<&[bool]>,
    dpi: f64,
    calibration: PageCalibration,
    level: DespeckleLevel,
    use_attachment_graph: bool,
) -> DespeckleOutcome {
    if components.components().is_empty() || level == DespeckleLevel::Off {
        return DespeckleOutcome {
            image: source.clone(),
            fallback: false,
            all_kept: true,
        };
    }
    let component_radii = component_maximum_inscribed_radius_squared(source, components);
    let pixel_count = source.width().saturating_mul(source.height()).max(1);
    let calibration = PageCalibration::estimate_from_components(
        components.components(),
        &component_radii,
        source.count_black() as f64 / pixel_count as f64,
        dpi,
        calibration.config,
    );
    let (mut keep, fallback) = despeckle_keep_decision(
        components.components(),
        &component_radii,
        dpi,
        calibration,
        level,
        use_attachment_graph,
    );
    if let Some(protected) = protected_rule_components {
        debug_assert_eq!(protected.len(), components.components().len() + 1);
        for component in components.components() {
            let label = component.label as usize;
            if protected[label] {
                keep[label] = true;
            }
        }
    }
    if let Some(gray) =
        normalized.filter(|gray| gray.width() == source.width() && gray.height() == source.height())
    {
        let more_cautious = match level {
            DespeckleLevel::Aggressive => Some(DespeckleLevel::Normal),
            DespeckleLevel::Normal => Some(DespeckleLevel::Cautious),
            DespeckleLevel::Cautious | DespeckleLevel::Off => None,
        };
        let cautious_keep = more_cautious.map(|cautious_level| {
            despeckle_keep_decision(
                components.components(),
                &component_radii,
                dpi,
                calibration,
                cautious_level,
                use_attachment_graph,
            )
            .0
        });
        protect_high_contrast_components(
            calibration,
            source,
            components,
            gray,
            cautious_keep.as_deref(),
            &mut keep,
        );
    }
    DespeckleOutcome {
        image: components.retain(|component| keep[component.label as usize]),
        fallback,
        all_kept: components
            .components()
            .iter()
            .all(|component| keep[component.label as usize]),
    }
}

fn despeckle_keep_decision(
    components: &[scan_primitives::Component],
    component_radii: &[u32],
    dpi: f64,
    calibration: PageCalibration,
    requested_level: DespeckleLevel,
    use_attachment_graph: bool,
) -> (Vec<bool>, bool) {
    let (substantial_area, minimum_radius_squared) =
        despeckle_seed_thresholds(calibration, dpi, requested_level);
    let mut seeds = vec![false; components.len() + 1];
    for component in components {
        let label = component.label as usize;
        seeds[label] =
            component.area >= substantial_area && component_radii[label] >= minimum_radius_squared;
    }
    let fallback = !seeds.iter().any(|&seed| seed);
    let level = if fallback {
        let mut areas = components
            .iter()
            .map(|component| component.area)
            .collect::<Vec<_>>();
        areas.sort_unstable();
        let top_decile = areas[(areas.len() * 9) / 10];
        for component in components {
            seeds[component.label as usize] = component.area >= top_decile;
        }
        DespeckleLevel::Cautious
    } else {
        requested_level
    };
    let parameters = DespeckleParameters::for_level(level, dpi);
    let mut keep = seeds.clone();
    if use_attachment_graph {
        propagate_attachment_keeps(components, &seeds, parameters, &mut keep);
        protect_line_supported_marks(components, &seeds, dpi, &mut keep);
    }
    (keep, fallback)
}

#[derive(Clone, Copy)]
struct DespeckleParameters {
    distance_factor: f64,
    parent_area_ratio: f64,
    maximum_hops: u8,
    seed_stroke_area_factor: f64,
}

impl DespeckleParameters {
    fn for_level(level: DespeckleLevel, dpi: f64) -> Self {
        let dpi_factor = (dpi / 300.0).clamp(0.5, 4.0);
        match level {
            DespeckleLevel::Off | DespeckleLevel::Cautious => Self {
                distance_factor: 100.0,
                parent_area_ratio: 0.125 * dpi_factor,
                maximum_hops: 5,
                seed_stroke_area_factor: 0.35,
            },
            DespeckleLevel::Normal => Self {
                distance_factor: 42.0,
                parent_area_ratio: 0.175 * dpi_factor,
                maximum_hops: 3,
                seed_stroke_area_factor: 0.5,
            },
            DespeckleLevel::Aggressive => Self {
                distance_factor: 12.0,
                parent_area_ratio: 0.225 * dpi_factor,
                maximum_hops: 3,
                seed_stroke_area_factor: 0.75,
            },
        }
    }
}

fn despeckle_seed_thresholds(
    calibration: PageCalibration,
    dpi: f64,
    level: DespeckleLevel,
) -> (usize, u32) {
    let scale = (dpi / 300.0).clamp(0.5, 4.0);
    if calibration.config.despeckle_substantial_area && calibration.valid {
        let stroke_width = calibration.stroke_width_px * dpi.max(1.0) / calibration.effective_dpi;
        let area = (DespeckleParameters::for_level(level, dpi).seed_stroke_area_factor
            * stroke_width.powi(2))
        .round()
        .max(16.0) as usize;
        let minimum_radius_squared = (stroke_width * 0.5).powi(2).round().max(1.0) as u32;
        (area, minimum_radius_squared)
    } else {
        (
            calibration.despeckle_substantial_area(dpi),
            scale.powi(2).ceil().max(1.0) as u32,
        )
    }
}

fn component_maximum_inscribed_radius_squared(
    source: &BinaryImage,
    components: &ComponentMap,
) -> Vec<u32> {
    components.maximum_inscribed_radius_squared(source)
}

fn protect_high_contrast_components(
    calibration: PageCalibration,
    source: &BinaryImage,
    components: &ComponentMap,
    normalized: &GrayImage,
    more_cautious_keep: Option<&[bool]>,
    keep: &mut [bool],
) {
    const INKY_CONTRAST_THRESHOLD: f64 = 40.0;
    // A large round seal can be thinner than a text stroke. Require the
    // component itself to trace a ring: a long rail, corner or clamp can
    // have just as much ink and contrast. Separate lettering inside is fine.
    let ring = |c: &scan_primitives::Component| {
        let (w, h) = (c.right + 1 - c.left, c.bottom + 1 - c.top);
        // Punch-hole shadows also trace rings. Only rescue outlines above
        // punch size, using four text heights if the resolution is unknown.
        let minimum_diameter = if calibration.effective_dpi > 1.0 {
            10.0 * calibration.effective_dpi / 25.4
        } else {
            4.0 * calibration.x_height_px
        };
        if !calibration.valid
            || (w.min(h) as f64) < minimum_diameter
            || w.max(h) * 2 > w.min(h) * 3
            || w.min(h) as f64 <= calibration.x_height_px
            || (c.area as f64) < calibration.x_height_px.powi(2)
        {
            return false;
        }
        let radius = |x: usize, start: usize, size: usize| {
            ((2 * (x - start) + 1) as f64 / size as f64 - 1.).powi(2)
        };
        let mut quadrants = [false; 4];
        for (x, y) in components.pixels_for(c.label) {
            let (dx, dy) = (radius(x, c.left, w), radius(y, c.top, h));
            if !(0.5..=1.25).contains(&(dx + dy)) {
                return false;
            }
            if dx.min(dy) > 0.25 {
                quadrants[usize::from(x > c.left + w / 2) + 2 * usize::from(y > c.top + h / 2)] =
                    true;
            }
        }
        quadrants.into_iter().all(|present| present)
    };
    let candidate = |c: &scan_primitives::Component| {
        more_cautious_keep.is_none_or(|decision| decision[c.label as usize]) || ring(c)
    };
    let has_candidates = components
        .components()
        .iter()
        .any(|component| !keep[component.label as usize] && candidate(component));
    if !has_candidates {
        return;
    }
    let (ink_sums, ink_counts) = components.gray_sums_by_component(normalized);
    for component in components.components() {
        let label = component.label as usize;
        if keep[label] || ink_counts[label] == 0 || !candidate(component) {
            continue;
        }
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let radius = width.min(height).div_ceil(2).clamp(2, 12);
        let left = component.left.saturating_sub(radius);
        let right = component
            .right
            .saturating_add(radius)
            .min(normalized.width() - 1);
        let top = component.top.saturating_sub(radius);
        let bottom = component
            .bottom
            .saturating_add(radius)
            .min(normalized.height() - 1);
        let mut paper_sum = 0u64;
        let mut paper_count = 0usize;
        for y in top..=bottom {
            let row = normalized.row(y);
            for (x, &value) in row[left..=right].iter().enumerate() {
                if !source.get(left + x, y) {
                    paper_sum += u64::from(value);
                    paper_count += 1;
                }
            }
        }
        if paper_count == 0 {
            continue;
        }
        let ink_mean = ink_sums[label] as f64 / ink_counts[label] as f64;
        let paper_mean = paper_sum as f64 / paper_count as f64;
        if paper_mean - ink_mean >= INKY_CONTRAST_THRESHOLD {
            keep[label] = true;
        }
    }
}

struct AttachmentCandidate {
    component_index: usize,
    label: usize,
    max_distance_squared: u64,
    expanded_left: usize,
    expanded_right: usize,
    expanded_top: usize,
    expanded_bottom: usize,
}

/// Propagates despeckle keep decisions by BFS from seed components without
/// materializing a dense quadratic attachment graph.
///
/// A candidate `c` is reachable from `parent` only when `gap_distance^2 <=
/// round(c.area * distance_factor)`, which depends solely on `c.area`. That
/// bounds `c`'s reach to an expanded box around `c` that `parent`'s bounding
/// box must intersect. Indexing non-seed expanded boxes into a 2D spatial grid
/// (with a Y-interval overflow list for wide/tall non-seed components) keeps
/// every query local even when a page contains a huge table border or rule.
fn propagate_attachment_keeps(
    components: &[scan_primitives::Component],
    seeds: &[bool],
    parameters: DespeckleParameters,
    keep: &mut [bool],
) {
    if parameters.maximum_hops == 0 || components.is_empty() {
        return;
    }
    let mut candidates = Vec::new();
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for (component_index, component) in components.iter().enumerate() {
        max_x = max_x.max(component.right);
        max_y = max_y.max(component.bottom);
        let label = component.label as usize;
        if seeds[label] {
            continue;
        }
        let max_distance_squared =
            (component.area as f64 * parameters.distance_factor).round() as u64;
        let reach = max_distance_squared.isqrt() as usize;
        let expand = reach.saturating_add(1);
        candidates.push(AttachmentCandidate {
            component_index,
            label,
            max_distance_squared,
            expanded_left: component.left.saturating_sub(expand),
            expanded_right: component.right.saturating_add(expand),
            expanded_top: component.top.saturating_sub(expand),
            expanded_bottom: component.bottom.saturating_add(expand),
        });
    }
    if candidates.is_empty() {
        return;
    }
    const MAX_CELLS_PER_CANDIDATE: usize = 32;
    let cell_size = 64usize.max(max_x.max(max_y) / 256 + 1);
    let grid_cols = max_x / cell_size + 1;
    let grid_rows = max_y / cell_size + 1;
    let mut cells = vec![Vec::<usize>::new(); grid_cols * grid_rows];
    let mut large_candidates = Vec::<usize>::new();
    for (cand_idx, cand) in candidates.iter().enumerate() {
        let cx_start = cand.expanded_left.min(max_x) / cell_size;
        let cx_end = cand.expanded_right.min(max_x) / cell_size;
        let cy_start = cand.expanded_top.min(max_y) / cell_size;
        let cy_end = cand.expanded_bottom.min(max_y) / cell_size;
        let cell_count = (cx_end - cx_start + 1).saturating_mul(cy_end - cy_start + 1);
        if cell_count <= MAX_CELLS_PER_CANDIDATE {
            for cy in cy_start..=cy_end {
                let row_offset = cy * grid_cols;
                for cx in cx_start..=cx_end {
                    cells[row_offset + cx].push(cand_idx);
                }
            }
        } else {
            large_candidates.push(cand_idx);
        }
    }
    large_candidates.sort_unstable_by_key(|&idx| candidates[idx].expanded_top);
    let mut prefix_max_bottom = Vec::with_capacity(large_candidates.len());
    let mut running_max_bottom = 0usize;
    for &idx in &large_candidates {
        running_max_bottom = running_max_bottom.max(candidates[idx].expanded_bottom);
        prefix_max_bottom.push(running_max_bottom);
    }

    let mut hops = vec![u8::MAX; keep.len()];
    let mut queue = VecDeque::new();
    for component in components {
        let label = component.label as usize;
        if seeds[label] {
            hops[label] = 0;
            queue.push_back(label);
        }
    }
    while let Some(label) = queue.pop_front() {
        if hops[label] >= parameters.maximum_hops {
            continue;
        }
        let next_hops = hops[label] + 1;
        let parent = &components[label - 1];
        let parent_area = parent.area as f64;
        let cx_start = parent.left / cell_size;
        let cx_end = parent.right / cell_size;
        let cy_start = parent.top / cell_size;
        let cy_end = parent.bottom / cell_size;
        for cy in cy_start..=cy_end {
            let row_offset = cy * grid_cols;
            for cx in cx_start..=cx_end {
                let cell = &mut cells[row_offset + cx];
                let mut i = 0;
                while i < cell.len() {
                    let cand = &candidates[cell[i]];
                    if keep[cand.label] {
                        cell.swap_remove(i);
                        continue;
                    }
                    if parent.left <= cand.expanded_right
                        && parent.right >= cand.expanded_left
                        && parent.top <= cand.expanded_bottom
                        && parent.bottom >= cand.expanded_top
                    {
                        let candidate = &components[cand.component_index];
                        if parent_area >= candidate.area as f64 * parameters.parent_area_ratio
                            && component_gap_distance_squared(parent, candidate)
                                <= cand.max_distance_squared
                        {
                            hops[cand.label] = next_hops;
                            keep[cand.label] = true;
                            queue.push_back(cand.label);
                            cell.swap_remove(i);
                            continue;
                        }
                    }
                    i += 1;
                }
            }
        }
        if !large_candidates.is_empty() {
            let upper = large_candidates
                .partition_point(|&idx| candidates[idx].expanded_top <= parent.bottom);
            let mut i = upper;
            while i > 0 {
                i -= 1;
                if prefix_max_bottom[i] < parent.top {
                    break;
                }
                let cand = &candidates[large_candidates[i]];
                if keep[cand.label] {
                    continue;
                }
                if parent.left <= cand.expanded_right
                    && parent.right >= cand.expanded_left
                    && parent.top <= cand.expanded_bottom
                    && parent.bottom >= cand.expanded_top
                {
                    let candidate = &components[cand.component_index];
                    if parent_area >= candidate.area as f64 * parameters.parent_area_ratio
                        && component_gap_distance_squared(parent, candidate)
                            <= cand.max_distance_squared
                    {
                        hops[cand.label] = next_hops;
                        keep[cand.label] = true;
                        queue.push_back(cand.label);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct LineAnchorSpan {
    y_min: usize,
    y_max: usize,
    left: usize,
    right: usize,
}

fn protect_line_supported_marks(
    components: &[scan_primitives::Component],
    seeds: &[bool],
    dpi: f64,
    keep: &mut [bool],
) {
    protect_line_supported_marks_impl(components, seeds, dpi, keep, false);
}

fn protect_line_supported_marks_impl(
    components: &[scan_primitives::Component],
    seeds: &[bool],
    dpi: f64,
    keep: &mut [bool],
    local_glyph_reach: bool,
) {
    // Cautious mode treats an entire bracketed text row as supporting evidence.
    // This protects long dot leaders and isolated punctuation without making
    // them graph bridges: they are retained but never added to the Dijkstra queue.
    let scale = (dpi / 300.0).clamp(0.5, 4.0);
    let horizontal_reach = (224.0 * scale).round() as usize;
    let vertical_reach = (9.0 * scale).round().max(2.0) as usize;
    let mut max_mark_y = None;
    for mark in components {
        let label = mark.label as usize;
        if !keep[label] && mark.area >= 2 && !seeds[label] {
            let mark_center_y = (mark.top + mark.bottom) / 2;
            max_mark_y =
                Some(max_mark_y.map_or(mark_center_y, |prev: usize| prev.max(mark_center_y)));
        }
    }
    let Some(max_mark_y) = max_mark_y else {
        return;
    };
    const MAX_BANDS_PER_ANCHOR: usize = 32;
    let band_size = vertical_reach.max(16).max(max_mark_y / 4096 + 1);
    let num_bands = max_mark_y / band_size + 1;
    let mut bands = vec![Vec::<LineAnchorSpan>::new(); num_bands];
    let mut tall_anchors = Vec::<LineAnchorSpan>::new();
    for anchor in components {
        if !seeds[anchor.label as usize] {
            continue;
        }
        let anchor_center_y = (anchor.top + anchor.bottom) / 2;
        let line_tolerance = vertical_reach.max((anchor.bottom - anchor.top).div_ceil(2));
        let y_min = anchor_center_y.saturating_sub(line_tolerance);
        if y_min > max_mark_y {
            continue;
        }
        let y_max = anchor_center_y.saturating_add(line_tolerance);
        let span = LineAnchorSpan {
            y_min,
            y_max,
            left: anchor.left,
            right: anchor.right,
        };
        let b_start = y_min / band_size;
        let b_end = y_max.min(max_mark_y) / band_size;
        if b_end - b_start < MAX_BANDS_PER_ANCHOR {
            for band in &mut bands[b_start..=b_end] {
                band.push(span);
            }
        } else {
            tall_anchors.push(span);
        }
    }
    for mark in components {
        let label = mark.label as usize;
        if keep[label] || mark.area < 2 || seeds[label] {
            continue;
        }
        let mark_center_y = (mark.top + mark.bottom) / 2;
        let mut supported_left = false;
        let mut supported_right = false;
        let band = &bands[mark_center_y / band_size];
        for anchor in band.iter().chain(tall_anchors.iter()) {
            if mark_center_y < anchor.y_min || mark_center_y > anchor.y_max {
                continue;
            }
            let horizontal_reach = if local_glyph_reach {
                horizontal_reach.min(anchor.y_max.saturating_sub(anchor.y_min).max(2))
            } else {
                horizontal_reach
            };
            if anchor.right < mark.left && mark.left - anchor.right - 1 <= horizontal_reach {
                supported_left = true;
            }
            if mark.right < anchor.left && anchor.left - mark.right - 1 <= horizontal_reach {
                supported_right = true;
            }
            if supported_left && supported_right {
                break;
            }
        }
        if supported_left && supported_right {
            keep[label] = true;
        }
    }
}

/// A printed dot has few small marks around it. Grain between two letters looks
/// like a dot to the row rule, but it comes in crowds.
fn drop_marks_in_grain(map: &ComponentMap, seeds: &[bool], dpi: f64, keep: &mut [bool]) {
    const MOST_MARKS_AROUND_A_DOT: usize = 8;
    let cell = (24.0 * (dpi / 300.0).clamp(0.5, 4.0)).round() as usize;
    let columns = map.width() / cell + 1;
    let rows = map.height() / cell + 1;
    let cell_of = |mark: &scan_primitives::Component| {
        (
            (mark.left + mark.right) / 2 / cell,
            (mark.top + mark.bottom) / 2 / cell,
        )
    };
    let marks = || {
        map.components()
            .iter()
            .filter(|mark| mark.area >= 2 && !seeds[mark.label as usize])
    };
    let mut counts = vec![0usize; columns * rows];
    for mark in marks() {
        let (column, row) = cell_of(mark);
        counts[row * columns + column] += 1;
    }
    for mark in marks() {
        let (column, row) = cell_of(mark);
        let around = (row.saturating_sub(1)..=(row + 1).min(rows - 1))
            .flat_map(|y| {
                (column.saturating_sub(1)..=(column + 1).min(columns - 1))
                    .map(move |x| y * columns + x)
            })
            .map(|index| counts[index])
            .sum::<usize>();
        if around > MOST_MARKS_AROUND_A_DOT {
            keep[mark.label as usize] = false;
        }
    }
}

fn component_gap_distance_squared(
    left: &scan_primitives::Component,
    right: &scan_primitives::Component,
) -> u64 {
    let x_gap = axis_gap(left.left, left.right, right.left, right.right) as u64;
    let y_gap = axis_gap(left.top, left.bottom, right.top, right.bottom) as u64;
    x_gap * x_gap + y_gap * y_gap
}

fn axis_gap(first_start: usize, first_end: usize, second_start: usize, second_end: usize) -> usize {
    if first_end < second_start {
        second_start - first_end - 1
    } else if second_end < first_start {
        first_start - second_end - 1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_conservation_reconnects_only_reference_supported_stem_tips() {
        for gap in [1, 2] {
            let mut stems = BinaryImage::new(20, 12);
            for y in 2..9 {
                for x in [4, 5, 6 + gap, 7 + gap] {
                    stems.set(x, y, true);
                }
            }
            let mut arch = stems.clone();
            for x in 6..6 + gap {
                arch.set(x, 2, true);
            }
            // Every original pixel already has a nearby peer. That alone
            // would miss both of these single-letter connectivity failures.
            assert_eq!(arch.subtract(&dilate(&stems, 1, 1)).count_black(), 0);
            assert_eq!(conserve_soft_capture_marks(&stems, &arch), arch);
            assert_eq!(conserve_soft_capture_marks(&stems, &stems), stems);

            // An open counter must not be filled just because the old
            // threshold bridged its opening as well.
            let mut closed = arch.clone();
            for x in 6..6 + gap {
                closed.set(x, 8, true);
            }
            assert_eq!(conserve_soft_capture_marks(&arch, &closed), arch);
        }
    }

    #[test]
    fn capture_conservation_keeps_a_pen_branch_without_refilling_letter_gaps() {
        let mut reference = BinaryImage::new(160, 40);
        for x in 3..156 {
            reference.set(x, 27, true);
        }
        let mut candidate = reference.clone();
        // A small pen lobe connected to a much longer form rule.
        for y in 20..27 {
            reference.set(43, y, true);
        }
        // The two halves of the printed shape still carry their own ink.
        for y in 4..14 {
            for x in 24..33 {
                reference.set(x, y, true);
                candidate.set(x, y, x != 28);
            }
        }
        let output = conserve_soft_capture_marks(&candidate, &reference);
        assert!((20..28).all(|y| output.get(43, y)));
        assert!((4..14).all(|y| !output.get(28, y)));
        assert_eq!(output.subtract(&reference).count_black(), 0);
    }

    #[test]
    fn grayscale_percentiles_and_faint_fraction_ignore_stride_padding() {
        let image = GrayImage::from_vec(
            3,
            2,
            6,
            vec![10, 20, 30, 255, 255, 255, 40, 50, 60, 255, 255, 255],
        )
        .unwrap();
        assert_eq!(image_percentile(&image, 0.5), 40);
        assert_eq!(paper_reference(&image), 40);

        let uniform = GrayImage::from_vec(
            3,
            2,
            6,
            vec![100, 100, 100, 0, 0, 0, 100, 100, 100, 0, 0, 0],
        )
        .unwrap();
        assert_eq!(faint_ink_fraction(&uniform, None), 0.0);
        let mut protected = BinaryImage::new(3, 2);
        protected.set(0, 0, true);
        let mut with_ink = GrayImage::new(3, 2, 220);
        with_ink.set(0, 0, 20);
        with_ink.set(1, 1, 40);
        assert_eq!(faint_ink_fraction(&with_ink, Some(&protected)), 1.0 / 6.0);
        assert_eq!(faint_ink_fraction(&with_ink, None), 2.0 / 6.0);
    }

    #[test]
    fn dark_background_ocr_mask_keeps_bright_printed_strokes() {
        let mut source = GrayImage::new(256, 256, 24);
        for y in (64..192).step_by(20) {
            for stroke_y in y..y + 7 {
                for x in 32..224 {
                    source.set(x, stroke_y, 220);
                }
            }
        }

        assert!(is_dark_background_ocr_candidate(&source));
        let mask = dark_background_ocr_mask(&source).expect("dark cover should be detected");
        assert!(mask.get(64, 64), "bright print must become OCR ink");
        assert!(!mask.get(8, 8), "dark cover must remain background");
    }

    #[test]
    fn dark_background_ocr_mask_detects_sparse_bright_print() {
        let mut source = GrayImage::new(256, 256, 24);
        for y in 128..130 {
            for x in 64..224 {
                source.set(x, y, 220);
            }
        }

        assert!(is_dark_background_ocr_candidate(&source));
        let mask =
            dark_background_ocr_mask(&source).expect("sparse bright print should be detected");
        assert!(
            mask.get(100, 128),
            "sparse bright print must become OCR ink"
        );
        assert!(!mask.get(8, 8), "dark cover must remain background");
    }

    #[test]
    fn dark_background_ocr_mask_falls_back_when_highlights_are_only_specks() {
        let mut source = GrayImage::new(256, 256, 24);
        for (x, y) in [(64, 64), (96, 96), (128, 128), (160, 160)] {
            source.set(x, y, 220);
        }

        // Stage 1 conservatively flags dark covers with enough bright samples;
        // stage 2 filters isolated 1px specks out of the final mask.
        assert!(is_dark_background_ocr_candidate(&source));
        assert!(
            dark_background_ocr_mask(&source).is_none(),
            "isolated bright specks must not suppress the normal OCR route"
        );
    }

    #[test]
    fn is_dark_background_ocr_candidate_rejects_light_pages() {
        let mut light_page = GrayImage::new(256, 256, 242);
        for y in (40..200).step_by(16) {
            for x in 32..224 {
                light_page.set(x, y, 20);
            }
        }
        assert!(!is_dark_background_ocr_candidate(&light_page));
        assert!(dark_background_ocr_mask(&light_page).is_none());
    }

    fn binary_fixture(bytes: &[u8]) -> BinaryImage {
        let gray = crate::io::png::decode_gray(bytes, 1_000_000, 2_000).unwrap();
        let mut binary = BinaryImage::new(gray.width(), gray.height());
        for y in 0..gray.height() {
            for x in 0..gray.width() {
                binary.set(x, y, gray.get(x, y) < 128);
            }
        }
        binary
    }

    fn assert_binary_eq(left: &BinaryImage, right: &BinaryImage) {
        assert_eq!(
            (left.width(), left.height()),
            (right.width(), right.height())
        );
        for y in 0..left.height() {
            for x in 0..left.width() {
                assert_eq!(left.get(x, y), right.get(x, y), "pixel ({x}, {y})");
            }
        }
    }

    fn solid_component_line(widths: &[usize]) -> BinaryImage {
        let mut image = BinaryImage::new(20 + widths.len() * 28, 48);
        for (index, &width) in widths.iter().enumerate() {
            let left = 10 + index * 28;
            for y in 14..34 {
                for x in left..left + width {
                    image.set(x, y, true);
                }
            }
        }
        image
    }

    #[test]
    fn added_ink_never_removes_strokes_or_fattens_one_past_the_line_budget() {
        // The last stroke of each line is the one smoothing tries to thicken.
        for (widths, added_right) in [
            (&[4, 4, 4, 4, 4, 4, 4, 6], 6),
            (&[4, 4, 4, 4, 4, 4, 4, 8], 8),
        ] {
            let base = solid_component_line(widths);
            let (budget, _, _) = LineStrokeBudget::from_binary(&base, 300.0).unwrap();
            let left = 10 + 7 * 28;
            let mut candidate = base.clone();
            for y in 14..34 {
                candidate.set(left - 1, y, true);
                candidate.set(left + added_right, y, true);
            }
            let guarded = cap_added_ink_to_stroke_budget(
                &base,
                candidate.clone(),
                None,
                Some(&budget),
                StrokeBudgetAdditionStage::Smoothing,
                &mut LineStrokeBudgetInterventions::default(),
            );
            assert_eq!(
                base.subtract(&guarded).count_black(),
                0,
                "base ink was removed"
            );
            let width = |image: &BinaryImage| {
                let map = ComponentMap::from_binary(image);
                component_ridge_width(image, &map, map.label_at(left + 3, 24))
            };
            let limit = budget
                .local_budget_at(left as f64 + 3.0, 24.0)
                .map_or(0.0, |local| local.maximum_width_px)
                .max(width(&base));
            assert!(
                width(&guarded) <= limit,
                "{widths:?}: {} > {limit}",
                width(&guarded)
            );
        }
    }

    #[test]
    fn page_edge_smoothing_never_widens_a_stroke() {
        // Rows alternate between two widths, as a scanned stroke edge does.
        let stroke = |wide: usize, narrow: usize| {
            let mut image = BinaryImage::new(120, 120);
            for y in 16..100 {
                let width = if y % 2 == 0 { wide } else { narrow };
                let left = 30 + (wide - width) / 2;
                for x in left..left + width {
                    image.set(x, y, true);
                }
            }
            image
        };
        for (wide, narrow) in [(7, 5), (13, 11), (6, 6), (17, 17)] {
            let image = stroke(wide, narrow);
            for dpi in [150.0, 300.0, 600.0] {
                let rows = 84.0;
                let before = image.count_black() as f64 / rows;
                let after = smooth_edges_for_page(&image, dpi).count_black() as f64 / rows;
                assert!(
                    after < before + 0.5,
                    "{wide}/{narrow} px stroke at {dpi} dpi widened from {before} to {after} px"
                );
            }
        }
    }

    #[test]
    fn ridge_field_matches_a_full_measurement_after_every_removal() {
        let mut seed = 0x9e37_79b9_u32;
        let mut random = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize % bound
        };
        for _ in 0..40 {
            let (width, height) = (8 + random(40), 8 + random(30));
            let mut component = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    let (dx, dy) = (x.abs_diff(width / 2), y.abs_diff(height / 2));
                    if dx * dx * height * height + dy * dy * width * width
                        < width * width * height * height / 5
                        || random(9) == 0
                    {
                        component.set(x, y, true);
                    }
                }
            }
            let mut field = RidgeField::new(&component);
            for _ in 0..component.count_black() {
                let (x, y) = (random(width), random(height));
                if !component.get(x, y) {
                    continue;
                }
                component.set(x, y, false);
                field.remove(x, y);
                assert_eq!(field.distances, padded_component_distances(&component).0);
                assert_eq!(
                    field.width().to_bits(),
                    ridge_width_of_isolated_component(&component).to_bits()
                );
            }
        }
    }

    #[test]
    fn release_backstop_rejects_a_faulty_removal_predicate() {
        let mut dumbbell = BinaryImage::new(17, 9);
        for y in 1..8 {
            for x in 1..7 {
                dumbbell.set(x, y, true);
            }
            for x in 10..16 {
                dumbbell.set(x, y, true);
            }
        }
        for x in 7..10 {
            dumbbell.set(x, 4, true);
        }
        let before_width = ridge_width_of_isolated_component(&dumbbell);
        assert!(normalize_offender_component(
            &dumbbell,
            before_width,
            2.0,
            STROKE_BUDGET_COMPONENT_AREA_MIN_PX,
            &|_, _, _| true,
        )
        .is_none());
    }

    #[test]
    fn heavy_stroke_normalization_keeps_every_glyphs_topology() {
        let left = 10 + 7 * 28;
        let plain = solid_component_line(&[4, 4, 4, 4, 4, 4, 4, 8]);
        let mut counter = solid_component_line(&[4, 4, 4, 4, 4, 4, 4, 22]);
        for y in 18..30 {
            for x in left + 8..left + 14 {
                counter.set(x, y, false);
            }
        }
        for (name, source) in [("plain", plain), ("counter", counter)] {
            let (normalized, budget, _) =
                establish_line_stroke_budget_with_map(&source, None, 300.0);
            assert!(budget.is_some(), "{name}");
            assert_ne!(
                normalized, source,
                "{name}: the heavy stroke was not normalized"
            );
            assert_eq!(
                binary_topology_signature(&normalized),
                binary_topology_signature(&source),
                "{name}: normalization split a stroke or opened or closed a counter"
            );
        }
    }

    fn black_count(image: &BinaryImage) -> usize {
        (0..image.height())
            .map(|y| (0..image.width()).filter(|&x| image.get(x, y)).count())
            .sum()
    }

    fn has_ink_near(image: &BinaryImage, point: (usize, usize), radius: usize) -> bool {
        let (x, y) = point;
        (y.saturating_sub(radius)..=(y + radius).min(image.height() - 1)).any(|sample_y| {
            (x.saturating_sub(radius)..=(x + radius).min(image.width() - 1))
                .any(|sample_x| image.get(sample_x, sample_y))
        })
    }

    fn tiny_component_count(image: &BinaryImage, maximum_area: usize) -> usize {
        ComponentMap::from_binary(image)
            .components()
            .iter()
            .filter(|component| component.area <= maximum_area)
            .count()
    }

    #[test]
    fn shallow_paper_gradient_remains_blank() {
        let mut source = GrayImage::new(720, 960, 250);
        let mut state = 0x5eed_2f01_u64 ^ 17;
        for y in 0..source.height() {
            for x in 0..source.width() {
                let horizontal = x as f64 / source.width() as f64;
                let vertical = y as f64 / source.height() as f64;
                let blend = horizontal * 0.65 + vertical * 0.35;
                let base = 242.0 + 8.0 * blend;
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let noise = -2 + ((state >> 16) as u32 % 5) as i16;
                source.set(x, y, (base.round() as i16 + noise) as u8);
            }
        }
        let options = CleanupOptions {
            dpi: 300.0,
            binarization: BinarizationMode::Auto,
            despeckle: false,
            ..CleanupOptions::default()
        };

        let result = clean_black_and_white(&source, &options);
        let threshold = paper_ink_midpoint_threshold(&result.normalized, None);
        let minimum = result.normalized.data().iter().copied().min().unwrap();
        let maximum = result.normalized.data().iter().copied().max().unwrap();
        let diagnostics = resolve_binarization_diagnostics(
            &smooth_for_binarization(&result.normalized, options.dpi),
            &options,
        );
        assert_eq!(
            result.binary.count_black(),
            0,
            "shallow paper texture became ink: mode={:?}, threshold={threshold:?}, range={minimum}..={maximum}, diagnostics={diagnostics:?}, components={}",
            result.mode,
            ComponentMap::from_binary(&result.binary).components().len(),
        );
    }

    #[test]
    fn spread_plan_is_symmetric_and_overrides_leaf_route_selection() {
        let options = CleanupOptions {
            dpi: 300.0,
            binarization: BinarizationMode::Auto,
            normalize_illumination: false,
            despeckle: false,
            ..CleanupOptions::default()
        };
        let mut left = GrayImage::new(256, 256, 242);
        let mut right = GrayImage::new(256, 256, 242);
        for y in 32..224 {
            for x in 24..232 {
                if (x / 12 + y / 18) % 5 == 0 {
                    left.set(x, y, 54);
                    right.set(x, y, if x < 128 { 54 } else { 92 });
                }
            }
        }
        let mut normalized = GrayImage::new(512, 256, 242);
        for y in 0..256 {
            for x in 0..256 {
                normalized.set(x, y, left.get(x, y));
                normalized.set(x + 256, y, right.get(x, y));
            }
        }
        let calibration =
            PageCalibration::estimate(&normalized, options.dpi, CalibrationConfig::default());
        let plans = resolve_spread_binarization_plans(
            &normalized,
            &left,
            &right,
            &left,
            &right,
            None,
            None,
            options.dpi,
            &options,
            calibration,
            Some(2.5),
            Some(18.0),
        );
        let swapped = resolve_spread_binarization_plans(
            &normalized,
            &right,
            &left,
            &right,
            &left,
            None,
            None,
            options.dpi,
            &options,
            calibration,
            Some(2.5),
            Some(18.0),
        );

        assert_eq!(plans.left.route, swapped.right.route);
        assert_eq!(plans.right.route, swapped.left.route);
        assert_eq!(plans.left.threshold_anchor, swapped.right.threshold_anchor);
        assert_eq!(plans.left.threshold_radius, swapped.right.threshold_radius);
        assert!(plans.left.diagnostics.document_anchor);
        assert_eq!(
            plans.left.diagnostics.left_candidate_route,
            swapped.right.diagnostics.right_candidate_route
        );
        assert_eq!(
            plans.left.diagnostics.right_candidate_route,
            swapped.right.diagnostics.left_candidate_route
        );

        let (_, left_diagnostics, _, _) = binarize_normalized_with_diagnostics(BinarizationInput {
            normalized: &left,
            raw_source: &left,
            routing_diagnostics: resolve_binarization_diagnostics(&left, &options),
            global_threshold_source: None,
            options: &options,
            calibration,
            picture_mask: None,
            text_vicinity: None,
            spread_plan: Some(&plans.left),
            detect_dark_background: true,
        });
        let (_, right_diagnostics, _, _) =
            binarize_normalized_with_diagnostics(BinarizationInput {
                normalized: &right,
                raw_source: &right,
                routing_diagnostics: resolve_binarization_diagnostics(&right, &options),
                global_threshold_source: None,
                options: &options,
                calibration,
                picture_mask: None,
                text_vicinity: None,
                spread_plan: Some(&plans.right),
                detect_dark_background: true,
            });
        assert_eq!(left_diagnostics.route, plans.left.route);
        assert_eq!(right_diagnostics.route, plans.right.route);
        assert_eq!(
            left_diagnostics.spread_plan.unwrap().threshold_radius,
            plans.left.threshold_radius
        );
        assert_eq!(
            right_diagnostics.spread_plan.unwrap().threshold_radius,
            plans.right.threshold_radius
        );
    }

    #[test]
    fn spread_reconciliation_is_carried_from_canonical_samples_across_working_dpi() {
        let mut routing_left = GrayImage::new(128, 192, 242);
        for y in 20..172 {
            for x in (12..116).step_by(13) {
                for stroke_x in x..x + 3 {
                    routing_left.set(stroke_x, y, 48);
                }
            }
        }
        let routing_right = routing_left.clone();
        let working_left = routing_left.clone();
        let mut working_right = GrayImage::new(128, 192, 242);
        for y in 20..172 {
            for x in (12..116).step_by(13) {
                for stroke_x in x..x + 3 {
                    working_right.set(stroke_x, y, 198);
                }
            }
        }
        let mut routing_joint = GrayImage::new(256, 192, 242);
        for y in 0..192 {
            for x in 0..128 {
                routing_joint.set(x, y, routing_left.get(x, y));
                routing_joint.set(x + 128, y, routing_right.get(x, y));
            }
        }

        let mut decisions = Vec::new();
        let mut routes = Vec::new();
        for dpi in [298.0, 299.0, 300.0, 600.0] {
            let options = CleanupOptions {
                dpi,
                normalize_illumination: false,
                despeckle: false,
                ..CleanupOptions::default()
            };
            let calibration =
                PageCalibration::estimate(&routing_joint, 150.0, CalibrationConfig::default());
            let plans = resolve_spread_binarization_plans(
                &routing_joint,
                &routing_left,
                &routing_right,
                &routing_left,
                &routing_right,
                None,
                None,
                150.0,
                &options,
                calibration,
                Some(2.5),
                Some(18.0),
            );
            decisions.push(plans.left.diagnostics.decision);
            routes.push((plans.left.route, plans.right.route));
        }

        assert!(
            decisions
                .iter()
                .all(|decision| *decision == SpreadBinarizationPlanDecision::SharedJoint),
            "working DPI must not reopen canonical spread reconciliation: {decisions:?}"
        );
        assert!(routes.windows(2).all(|pair| pair[0] == pair[1]));

        let options = CleanupOptions {
            dpi: 300.0,
            normalize_illumination: false,
            despeckle: false,
            ..CleanupOptions::default()
        };
        let calibration =
            PageCalibration::estimate(&routing_joint, 150.0, CalibrationConfig::default());
        let substituted = resolve_spread_binarization_plans(
            &routing_joint,
            &routing_left,
            &routing_right,
            &working_left,
            &working_right,
            None,
            None,
            300.0,
            &options,
            calibration,
            Some(2.5),
            Some(18.0),
        );
        assert_ne!(
            substituted.left.diagnostics.decision,
            SpreadBinarizationPlanDecision::SharedJoint,
            "the mutation control must fail when reconciliation reads working rasters"
        );
    }

    fn faint_text_fixture() -> (GrayImage, BinaryImage) {
        let mut raw = GrayImage::new(240, 100, 232);
        let mut text_vicinity = BinaryImage::new(240, 100);
        for y in 34..49 {
            text_vicinity.set(20, y, true);
            for x in 20..220 {
                if x % 19 < 2 {
                    raw.set(x, y, 198);
                }
            }
        }
        (raw, text_vicinity)
    }

    #[test]
    fn explicit_wolf_and_sauvola_rescue_faint_text_rows_dropped_by_thresholding() {
        let (raw, text_vicinity) = faint_text_fixture();
        let normalized = GrayImage::new(raw.width(), raw.height(), 232);
        for mode in [BinarizationMode::Wolf, BinarizationMode::Sauvola] {
            let options = CleanupOptions {
                dpi: 300.0,
                binarization: mode,
                normalize_illumination: false,
                despeckle: false,
                ..CleanupOptions::default()
            };
            let calibration =
                PageCalibration::estimate(&normalized, options.dpi, CalibrationConfig::default());
            let (damaged, _) = postprocess_binary_with_diagnostics_and_raw_budgeted(
                &threshold_with_mode(
                    Some(&normalized),
                    &normalized,
                    None,
                    &options,
                    mode,
                    calibration,
                    None,
                ),
                Some(&normalized),
                Some(&normalized),
                &options,
                calibration,
                None,
                &mut LineStrokeBudgetInterventions::default(),
                None,
                None,
            );
            assert!(!damaged.get(38, 40));
            let (routed, diagnostics, _, _) =
                binarize_normalized_with_diagnostics(BinarizationInput {
                    normalized: &normalized,
                    raw_source: &raw,
                    routing_diagnostics: resolve_binarization_diagnostics(&raw, &options),
                    global_threshold_source: None,
                    options: &options,
                    calibration,
                    picture_mask: None,
                    text_vicinity: Some(&text_vicinity),
                    spread_plan: None,
                    detect_dark_background: true,
                });
            assert_eq!(diagnostics.route, mode);
            assert!(
                routed.get(38, 40),
                "{mode:?} binarizer did not recover the row-aligned faint stroke"
            );
            let rescued = rescue_component_scoped_faint_strokes(
                &damaged,
                &raw,
                None,
                Some(&text_vicinity),
                None,
                mode,
                mode,
                options.dpi,
                false,
            );
            assert!(
                rescued.get(38, 40),
                "{mode:?} did not recover the row-aligned faint stroke"
            );
            assert!(rescued.count_black() > damaged.count_black());
        }
    }

    #[test]
    fn postprocess_exempts_a_raw_supported_horizontal_rule_component() {
        let mut raw = GrayImage::new(420, 120, 220);
        let mut binary = BinaryImage::new(420, 120);
        for y in 58..60 {
            for x in 48..372 {
                raw.set(x, y, 120);
                binary.set(x, y, true);
            }
        }
        // A nearby isolated mark remains eligible for normal despeckling; the
        // rule exemption must not turn the whole page into a pass-through.
        raw.set(12, 12, 210);
        binary.set(12, 12, true);
        let options = CleanupOptions {
            dpi: 300.0,
            despeckle: true,
            despeckle_level: DespeckleLevel::Normal,
            ..CleanupOptions::default()
        };
        let calibration =
            PageCalibration::estimate(&raw, options.dpi, CalibrationConfig::default());
        let (cleaned, _) = postprocess_binary_with_diagnostics_and_raw(
            &binary,
            Some(&raw),
            Some(&raw),
            &options,
            calibration,
        );

        assert!((48..372).all(|x| (58..60).all(|y| cleaned.get(x, y))));
        assert!(
            !cleaned.get(12, 12),
            "ordinary speckle must remain removable"
        );
    }

    #[test]
    fn local_midpoint_keeps_a_light_dash_printed_beside_dark_digits() {
        // A contents line "14 - 28" whose dash printed far lighter than the
        // digits around it: a third of their depth below the paper.
        let mut image = GrayImage::new(320, 240, 223);
        for row in 0..4 {
            let top = 30 + row * 50;
            for glyph in 0..6 {
                // The dash's line leaves a gap between its numbers.
                if row == 2 && (glyph == 2 || glyph == 3) {
                    continue;
                }
                let left = 20 + glyph * 50;
                for y in top..top + 24 {
                    for x in left..left + 4 {
                        image.set(x, y, 40);
                        image.set(x + 12, y, 40);
                    }
                }
            }
        }
        for y in 140..144 {
            for x in 130..150 {
                image.set(x, y, 160);
            }
        }
        let page = paper_ink_midpoint_threshold(&image, None);

        let mask =
            threshold_local_midpoint(&image, None, None, None, 300.0, 36, page, page.threshold, 0);

        let dash = (140..144)
            .flat_map(|y| (130..150).map(move |x| (x, y)))
            .filter(|&(x, y)| mask.get(x, y))
            .count();
        assert!(dash >= 72, "the dash kept {dash} of 80 pixels");
        assert!(!mask.get(160, 142), "the paper beside the dash stays white");
    }

    #[test]
    fn full_leaf_intensity_anchor_is_scale_stable_with_picture_exclusion() {
        let mut small = GrayImage::new(240, 180, 248);
        let mut small_picture = BinaryImage::new(240, 180);
        for y in 18..162 {
            for x in (16..168).step_by(14) {
                small.set(x, y, 6);
                small.set(x + 1, y, 72);
            }
        }
        for y in 30..150 {
            for x in 176..228 {
                small.set(x, y, 118 + ((x + y) % 32) as u8);
                small_picture.set(x, y, true);
            }
        }
        let mut large = GrayImage::new(480, 360, 255);
        let mut large_picture = BinaryImage::new(480, 360);
        for y in 0..large.height() {
            for x in 0..large.width() {
                large.set(x, y, small.get(x / 2, y / 2));
                large_picture.set(x, y, small_picture.get(x / 2, y / 2));
            }
        }

        let small_protected = protected_picture_mask(&small_picture, 150.0);
        let large_protected = protected_picture_mask(&large_picture, 300.0);
        let small_anchor = full_leaf_intensity_anchor(&small, Some(&small_protected));
        let large_anchor = full_leaf_intensity_anchor(&large, Some(&large_protected));

        assert!(
            (i16::from(small_anchor) - i16::from(large_anchor)).abs() <= 1,
            "full-leaf anchor drifted across scale: {small_anchor} vs {large_anchor}",
        );
        assert!(
            small_anchor < 150,
            "anchor was measured after destructive downscaling"
        );
    }

    /// Whish's dictionary spread: blotchy paper grain whose local extremes
    /// differ by more than the mark depth, and a gutter shadow wider than the
    /// paper window. The raw-plane cut must keep both white and the print whole.
    #[test]
    fn raw_plane_cut_keeps_paper_grain_and_gutter_shade_white() {
        let (width, height) = (720, 480);
        let mut raw = GrayImage::new(width, height, 0);
        let mut state = 0x2545_f491_u32;
        for cell_y in (0..height).step_by(4) {
            for cell_x in (0..width).step_by(4) {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let grain = 165 + ((state >> 24) % 48) as u8;
                for y in cell_y..(cell_y + 4).min(height) {
                    for x in cell_x..(cell_x + 4).min(width) {
                        let shade = (80.0 + x as f64 * 0.8).min(255.0) as u8;
                        raw.set(x, y, grain.min(shade));
                    }
                }
            }
        }
        let is_stroke = |x: usize, y: usize| {
            (200..700).contains(&x) && (40..60).contains(&(y % 60)) && (x % 40) < 30 && (x % 10) < 3
        };
        for y in 0..height {
            for x in 0..width {
                if is_stroke(x, y) {
                    raw.set(x, y, 55);
                }
            }
        }
        let options = CleanupOptions {
            dpi: 300.0,
            ..CleanupOptions::default()
        };
        let normalized = normalize_illumination(&raw, options.dpi);
        let calibration =
            PageCalibration::estimate(&normalized, options.dpi, CalibrationConfig::default());
        let binary = threshold_with_mode(
            None,
            &normalized,
            Some(&raw),
            &options,
            BinarizationMode::Otsu,
            calibration,
            None,
        );

        let black_fraction = |xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| {
            let total = xs.len() * ys.len();
            let black = ys
                .flat_map(|y| xs.clone().map(move |x| (x, y)))
                .filter(|&(x, y)| binary.get(x, y))
                .count();
            black as f64 / total as f64
        };
        let paper = black_fraction(200..700, 4..30);
        let shade = black_fraction(8..120, 4..470);
        let strokes = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| is_stroke(x, y));
        let (kept, total) = strokes.fold((0usize, 0usize), |(kept, total), (x, y)| {
            (kept + usize::from(binary.get(x, y)), total + 1)
        });
        assert!(paper < 0.005, "grainy paper filled {:.1}%", paper * 100.0);
        assert!(shade < 0.005, "gutter shade filled {:.1}%", shade * 100.0);
        assert!(
            kept * 100 >= total * 98,
            "print kept {kept} of {total} pixels"
        );
    }

    #[test]
    fn router_diagnostics_are_finite_and_bounded() {
        let mut image = GrayImage::new(160, 120, 238);
        for y in 18..102 {
            for x in (14..146).step_by(16) {
                for stroke_x in x..(x + 3) {
                    image.set(stroke_x, y, 42 + (y / 8) as u8);
                }
            }
        }
        let diagnostics = resolve_binarization_diagnostics(&image, &CleanupOptions::default());
        for value in [
            diagnostics.robust_contrast,
            diagnostics.illumination_deviation,
            diagnostics.edge_density,
            diagnostics.estimated_stroke_width_px,
            diagnostics.dark_border_coverage,
            diagnostics.otsu_adaptive_agreement,
        ] {
            assert!(value.is_finite());
            assert!(value >= 0.0);
        }
        assert!(diagnostics.edge_density <= 1.0);
        assert!(diagnostics.dark_border_coverage <= 1.0);
        assert!(diagnostics.otsu_adaptive_agreement <= 1.0);
    }

    #[test]
    fn stroke_width_diagnostic_matches_for_exact_integer_upscale() {
        let mut canonical = GrayImage::new(256, 192, 242);
        for y in 18..174 {
            for x in (16..240).step_by(14) {
                for stroke_x in x..x + 3 {
                    canonical.set(stroke_x, y, 46 + (y % 24) as u8);
                }
            }
        }
        let mut full_resolution = GrayImage::new(1_024, 768, 255);
        for y in 0..full_resolution.height() {
            for x in 0..full_resolution.width() {
                full_resolution.set(x, y, canonical.get(x / 4, y / 4));
            }
        }
        let options = CleanupOptions::default();
        let canonical_diagnostics = resolve_binarization_diagnostics(&canonical, &options);
        let full_resolution_diagnostics =
            resolve_binarization_diagnostics(&full_resolution, &options);

        assert_eq!(
            full_resolution_diagnostics.estimated_stroke_width_px,
            canonical_diagnostics.estimated_stroke_width_px,
            "stroke width must stay in bounded routing-sample pixels",
        );
        assert_eq!(
            canonical_diagnostics.dark_border_coverage,
            full_resolution_diagnostics.dark_border_coverage
        );
    }

    #[test]
    fn attachment_graph_preserves_diacritic_but_removes_equal_sized_far_blob() {
        let mut image = BinaryImage::new(80, 45);
        for y in 20..28 {
            for x in 15..28 {
                image.set(x, y, true);
            }
        }
        for y in 15..18 {
            for x in 18..21 {
                image.set(x, y, true);
            }
        }
        for y in 4..7 {
            for x in 55..58 {
                image.set(x, y, true);
            }
        }
        for &(x, y) in &[(2, 2), (70, 38), (45, 22)] {
            image.set(x, y, true);
        }
        let cleaned = despeckle_connected(&image, 300.0);
        let calibration =
            PageCalibration::estimate_from_binary(&image, 300.0, CalibrationConfig::default());
        let graph_disabled = despeckle_connected_impl(
            &image,
            None,
            300.0,
            calibration,
            DespeckleLevel::Normal,
            false,
        )
        .image;
        assert!(
            cleaned.get(18, 15),
            "nearby diacritic must remain through attachment graph"
        );
        assert!(
            !graph_disabled.get(18, 15),
            "fixture must prove the attachment graph is load-bearing"
        );
        assert!(
            !cleaned.get(55, 4),
            "equal-sized isolated blob must be removed"
        );
        assert!(!cleaned.get(2, 2));
        assert!(!cleaned.get(70, 38));
    }

    #[test]
    fn despeckle_fallback_preserves_pages_without_a_substantial_seed() {
        let mut image = BinaryImage::new(120, 80);
        for index in 0..20 {
            let left = 4 + (index % 10) * 11;
            let top = 5 + (index / 10) * 30;
            let width = 2 + index % 3;
            let height = 2 + (index / 3) % 3;
            for y in top..top + height {
                for x in left..left + width {
                    image.set(x, y, true);
                }
            }
        }
        let calibration =
            PageCalibration::estimate_from_binary(&image, 300.0, CalibrationConfig::default());
        let outcome = despeckle_connected_impl(
            &image,
            None,
            300.0,
            calibration,
            DespeckleLevel::Normal,
            true,
        );
        assert!(outcome.fallback);
        assert!(black_count(&outcome.image) > 0);
        // Historical content fallback is the unmodified input. Its first
        // component map is exactly the map the old semantic pass relabelled.
        let (cleaned, map) = despeckle_connected_calibrated_with_map(&image, 300.0, calibration);
        assert_eq!(cleaned, image);
        let map = map.expect("fallback must hand on the existing component map");
        let relabelled = ComponentMap::from_binary(&cleaned);
        assert_eq!(map.components(), relabelled.components());
        for y in 0..cleaned.height() {
            for x in 0..cleaned.width() {
                assert_eq!(map.label_at(x, y), relabelled.label_at(x, y));
            }
        }
    }

    #[test]
    fn semantic_despeckle_reuses_only_an_unchanged_component_map() {
        let mut image = BinaryImage::new(100, 55);
        for y in 20..32 {
            for x in 8..20 {
                image.set(x, y, true);
            }
        }
        for with_speck in [false, true] {
            if with_speck {
                // Existing default-despeckle speck-chain fixture.
                for (left, top) in [(25, 23), (39, 23), (53, 23), (67, 23), (81, 23), (95, 23)] {
                    for y in top..top + 2 {
                        for x in left..left + 2 {
                            image.set(x, y, true);
                        }
                    }
                }
            }
            let calibration =
                PageCalibration::estimate_from_binary(&image, 300.0, CalibrationConfig::default());
            let old = despeckle_connected_impl(
                &image,
                None,
                300.0,
                calibration,
                DespeckleLevel::Normal,
                true,
            );
            let expected = if old.fallback {
                image.clone()
            } else {
                old.image
            };
            let (cleaned, map) =
                despeckle_connected_calibrated_with_map(&image, 300.0, calibration);
            assert_eq!(cleaned, expected);
            assert_eq!(map.is_some(), !with_speck);
            if let Some(map) = map {
                let relabelled = ComponentMap::from_binary(&expected);
                assert_eq!(map.components(), relabelled.components());
                for y in 0..expected.height() {
                    for x in 0..expected.width() {
                        assert_eq!(map.label_at(x, y), relabelled.label_at(x, y));
                    }
                }
            }
        }
    }

    #[test]
    fn pencil_only_page_survives_top_decile_fallback_anchors() {
        let mut image = BinaryImage::new(140, 90);
        for row in 0..3 {
            for column in 0..12 {
                let left = 6 + column * 11;
                let top = 8 + row * 25;
                for offset in 0..7 {
                    image.set(left + offset, top + offset, true);
                }
            }
        }
        let calibration =
            PageCalibration::estimate_from_binary(&image, 300.0, CalibrationConfig::default());
        let outcome = despeckle_connected_impl(
            &image,
            None,
            300.0,
            calibration,
            DespeckleLevel::Normal,
            true,
        );
        assert!(outcome.fallback);
        assert_eq!(outcome.image, image);
    }

    #[test]
    fn raising_the_despeckle_level_never_retains_more_specks_or_erases_the_glyph() {
        for specks in [
            &[(31, 22)][..],
            &[(31, 22), (46, 23), (63, 21), (82, 40)],
            &[(82, 40), (90, 8), (4, 4)],
            // A chain of specks each within reach of the last.
            &[(25, 23), (39, 23), (53, 23), (67, 23), (81, 23), (95, 23)],
        ] {
            let mut image = BinaryImage::new(100, 55);
            for y in 20..32 {
                for x in 8..20 {
                    image.set(x, y, true);
                }
            }
            for &(left, top) in specks {
                for y in top..top + 2 {
                    for x in left..left + 2 {
                        image.set(x, y, true);
                    }
                }
            }
            let calibration =
                PageCalibration::estimate_from_binary(&image, 300.0, CalibrationConfig::default());
            let mut retained = usize::MAX;
            let mut cautious = 0;
            for level in [
                DespeckleLevel::Off,
                DespeckleLevel::Cautious,
                DespeckleLevel::Normal,
                DespeckleLevel::Aggressive,
            ] {
                let cleaned =
                    despeckle_connected_impl(&image, None, 300.0, calibration, level, true).image;
                let count = black_count(&cleaned);
                assert!(
                    count <= retained,
                    "{level:?} kept more ink: {count} > {retained}"
                );
                assert!(
                    (20..32).all(|y| (8..20).all(|x| cleaned.get(x, y))),
                    "{level:?} erased the glyph"
                );
                if level == DespeckleLevel::Cautious {
                    cautious = count;
                }
                if level == DespeckleLevel::Normal && specks.len() > 4 {
                    assert!(
                        count < cautious,
                        "the default level kept a whole speck chain"
                    );
                }
                retained = count;
            }
            assert!(
                retained < black_count(&image),
                "aggressive removed no speck"
            );
        }
    }

    #[test]
    fn cautious_despeckle_protects_bracketed_line_punctuation_only() {
        let mut image = BinaryImage::new(90, 50);
        for left in [10, 60] {
            for y in 20..28 {
                for x in left..left + 8 {
                    image.set(x, y, true);
                }
            }
        }
        for y in 23..25 {
            for x in 40..42 {
                image.set(x, y, true);
            }
        }
        for y in 3..5 {
            for x in 40..42 {
                image.set(x, y, true);
            }
        }
        let cleaned = despeckle_connected(&image, 300.0);
        assert!(cleaned.get(40, 23), "bracketed punctuation must remain");
        assert!(!cleaned.get(40, 3), "unsupported dust must be removed");
    }

    #[test]
    fn corpus_glyph_goldens_preserve_diacritics_and_arabic_dots() {
        let cases = [
            (
                "Pointed transliteration diacritics",
                binary_fixture(include_bytes!(
                    "../tests/fixtures/glyphs/pointed-diacritics-input.png"
                )),
                300.0,
                &[(953, 18), (220, 11), (205, 41), (413, 89), (676, 221)][..],
                3,
            ),
            (
                "Arabic consonant dots",
                binary_fixture(include_bytes!(
                    "../tests/fixtures/glyphs/arabic-dots-input.png"
                )),
                150.0,
                &[(189, 75), (457, 75), (757, 216), (634, 248), (1246, 74)][..],
                5,
            ),
        ];
        for (name, source, dpi, protected_points, radius) in cases {
            let despeckled = despeckle_connected(&source, dpi);
            assert_eq!(
                resolve_smooth_profile(&despeckled, dpi),
                SmoothProfile::TopologySafe,
                "{name} must exercise the topology-safe LUT"
            );
            let cleaned = smooth_edges_for_page(&despeckled, dpi);
            for &point in protected_points {
                assert!(
                    has_ink_near(&source, point, radius),
                    "bad {name} annotation"
                );
                assert!(
                    has_ink_near(&cleaned, point, radius),
                    "{name} lost protected mark near {point:?}"
                );
            }
            let retention = black_count(&cleaned) as f64 / black_count(&source).max(1) as f64;
            assert!(
                retention >= 0.985,
                "{name} retained only {:.2}% of ink",
                retention * 100.0
            );
        }
    }

    #[test]
    fn diacritic_page_is_untouched_when_rescue_stays_within_budget() {
        let raw = crate::io::png::decode_gray(
            include_bytes!("../tests/fixtures/glyphs/pointed-diacritics-input.png"),
            1_000_000,
            2_000,
        )
        .unwrap();
        let options = CleanupOptions {
            dpi: 300.0,
            normalize_illumination: true,
            ..CleanupOptions::default()
        };
        let normalized = normalize_illumination(&raw, options.dpi);
        let calibration =
            PageCalibration::estimate(&normalized, options.dpi, CalibrationConfig::default());
        let threshold_input = smooth_for_binarization(&normalized, options.dpi);
        let mode = resolve_binarization_diagnostics(&threshold_input, &options).route;
        let thresholded = threshold_with_mode(
            Some(&threshold_input),
            &normalized,
            None,
            &options,
            mode,
            calibration,
            None,
        );
        // Production completes Otsu output with restored thin strokes before
        // the preview pipeline runs, so the reference starts from the same raster.
        let completed = if mode == BinarizationMode::Otsu {
            thresholded.or(&restored_thin_strokes_with_paper(
                &thresholded,
                &raw,
                calibration,
                false,
                None,
            ))
        } else {
            thresholded.clone()
        };
        let mut expected_interventions = LineStrokeBudgetInterventions::default();
        let (expected, _) = postprocess_binary_with_diagnostics_and_raw_budgeted(
            &completed,
            Some(&normalized),
            Some(&raw),
            &options,
            calibration,
            None,
            &mut expected_interventions,
            None,
            None,
        );
        let expected = rescue_component_scoped_faint_strokes_budgeted(
            &expected,
            &raw,
            None,
            None,
            None,
            None,
            None,
            options.binarization,
            mode,
            options.dpi,
            false,
            None,
            false,
            &mut expected_interventions,
            None,
            None,
            None,
        );

        let (_, expected_offenders, _) = LineStrokeBudget::from_binary(&expected, options.dpi)
            .expect("diacritic fixture must have eligible lines");
        assert!(expected_offenders.is_empty());
        let (actual, _, _) = finish_thresholded_with_line_budget(
            &thresholded,
            &normalized,
            &raw,
            &options,
            calibration,
            None,
            None,
            None,
            None,
            options.binarization,
            mode,
            false,
            None,
            None,
            None,
            false,
        );

        assert_binary_eq(&actual, &expected);
    }

    #[test]
    fn supersampled_thin_strokes_use_final_raster_calibration() {
        let mut binary = BinaryImage::new(1_200, 400);
        for y in 40..80 {
            for x in 40..80 {
                binary.set(x, y, true);
            }
        }
        let mut protected_endpoints = Vec::new();
        for column in 0..12 {
            let left = 650 + column * 35;
            let top = 120;
            protected_endpoints.push((left, top));
            for y in top..top + 20 {
                for x in left..left + 2 {
                    binary.set(x, y, true);
                }
                for x in left + 10..left + 12 {
                    binary.set(x, y, true);
                }
            }
            for y in top + 18..top + 20 {
                for x in left..left + 12 {
                    binary.set(x, y, true);
                }
            }
        }
        let normalized = binary_to_gray(&binary);
        let analysis_calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 4.0,
            x_height_px: 18.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let options = CleanupOptions {
            dpi: 1_200.0,
            despeckle: true,
            despeckle_level: DespeckleLevel::Normal,
            ..CleanupOptions::default()
        };

        let (cleaned, fallback) = postprocess_binary_with_diagnostics_and_raw(
            &binary,
            Some(&normalized),
            Some(&normalized),
            &options,
            analysis_calibration,
        );

        assert!(!fallback);
        for endpoint in protected_endpoints {
            assert!(
                cleaned.get(endpoint.0, endpoint.1),
                "supersampled two-pixel stroke endpoint was erased at {endpoint:?}"
            );
        }
        let retention = black_count(&cleaned) as f64 / black_count(&binary) as f64;
        assert!(
            retention >= 0.99,
            "supersampled thin-stroke retention was only {retention:.4}"
        );
    }

    #[test]
    fn toc_corpus_golden_still_removes_isolated_speckles() {
        let source = binary_fixture(include_bytes!(
            "../tests/fixtures/glyphs/toc-speckles-input.png"
        ));
        let cleaned = despeckle_connected(&source, 150.0);
        let before_tiny = tiny_component_count(&source, 7);
        let after_tiny = tiny_component_count(&cleaned, 7);
        assert!(
            before_tiny >= 5,
            "Table-of-contents fixture needs a real speckle load, found {before_tiny}"
        );
        assert!(
            after_tiny * 2 <= before_tiny,
            "Table-of-contents tiny components were not reduced enough: {before_tiny} -> {after_tiny}"
        );
        let retention = black_count(&cleaned) as f64 / black_count(&source).max(1) as f64;
        assert!(
            retention >= 0.97,
            "Table-of-contents text ink retention was {retention:.4}"
        );
    }

    #[test]
    fn edge_smoothing_fills_dents_and_trims_isolated_bumps() {
        let mut image = BinaryImage::new(7, 7);
        for y in 2..5 {
            for x in 2..5 {
                image.set(x, y, true);
            }
        }
        image.set(3, 3, false);
        image.set(5, 5, true);
        let smoothed = smooth_edges(&image);
        assert!(smoothed.get(3, 3), "one-pixel dent must be filled");
        assert!(!smoothed.get(5, 5), "one-pixel bump must be trimmed");
    }

    #[test]
    fn topology_lut_exhaustively_preserves_local_components() {
        let lut = topology_smooth_lut();
        let mut changed_patterns = 0usize;
        for pattern in 0u16..512 {
            let center = pattern & (1 << 4) != 0;
            let actual = lut[pattern as usize];
            assert_eq!(actual, topology_checked_center(pattern));
            assert!(actual == center || actual == legacy_center_decision(pattern));
            if actual != center {
                changed_patterns += 1;
                let changed = if actual {
                    pattern | (1 << 4)
                } else {
                    pattern & !(1 << 4)
                };
                assert_eq!(
                    neighborhood_component_count(pattern, true, true),
                    neighborhood_component_count(changed, true, true),
                    "ink topology changed for {pattern:09b}"
                );
                assert_eq!(
                    neighborhood_component_count(pattern, false, false),
                    neighborhood_component_count(changed, false, false),
                    "paper topology changed for {pattern:09b}"
                );
            }
            if center && (pattern & !(1 << 4)).count_ones() <= 1 {
                assert!(
                    actual,
                    "isolated marks and endpoints must survive {pattern:09b}"
                );
            }
            assert_eq!(actual, lut[rotate_pattern_clockwise(pattern) as usize]);
        }
        assert!(
            changed_patterns > 0,
            "topology profile must retain useful smoothing"
        );
        assert!(lut[16], "an isolated punctuation pixel must survive");
        assert!(lut[48], "a one-neighbor stroke endpoint must survive");
        assert!(lut[47], "a topology-safe boundary dent should be filled");
    }

    fn rotate_pattern_clockwise(pattern: u16) -> u16 {
        let mut rotated = 0u16;
        for y in 0..3 {
            for x in 0..3 {
                if pattern & (1 << (y * 3 + x)) != 0 {
                    rotated |= 1 << (x * 3 + (2 - y));
                }
            }
        }
        rotated
    }

    #[test]
    fn edge_smoothing_uses_topology_profile_for_fragile_strokes_at_every_dpi() {
        let mut image = BinaryImage::new(11, 9);
        for y in 2..7 {
            for x in 2..5 {
                image.set(x, y, true);
            }
        }
        image.set(8, 6, true);
        assert_eq!(estimated_stroke_width(&image), 3.0);
        assert!(
            smooth_edges_for_page(&image, 300.0).get(8, 6),
            "topology profile must retain isolated punctuation"
        );
        assert!(
            smooth_edges_for_page(&image, 72.0).get(8, 6),
            "low-DPI punctuation must not fall back to destructive legacy smoothing"
        );
    }

    fn reference_despeckle_graph_and_anchors(
        components: &[scan_primitives::Component],
        seeds: &[bool],
        parameters: DespeckleParameters,
        dpi: f64,
    ) -> Vec<bool> {
        let mut graph = vec![Vec::<(usize, u64)>::new(); components.len() + 1];
        let mut by_left = (0..components.len()).collect::<Vec<_>>();
        by_left.sort_unstable_by_key(|&index| components[index].left);
        let maximum_area = components
            .iter()
            .map(|component| component.area)
            .max()
            .unwrap_or(0);
        let horizontal_reach = (maximum_area as f64 * 100.0).sqrt().ceil() as usize;
        for (position, &left_index) in by_left.iter().enumerate() {
            let left = &components[left_index];
            for &right_index in &by_left[position + 1..] {
                let right = &components[right_index];
                if right.left > left.right.saturating_add(horizontal_reach + 1) {
                    break;
                }
                let distance_squared = component_gap_distance_squared(left, right);
                if distance_squared <= left.area.max(right.area) as u64 * 100 {
                    graph[left.label as usize].push((right.label as usize, distance_squared));
                    graph[right.label as usize].push((left.label as usize, distance_squared));
                }
            }
        }
        let mut keep = seeds.to_vec();
        let mut hops = vec![u8::MAX; keep.len()];
        let mut queue = VecDeque::new();
        for component in components {
            let label = component.label as usize;
            if seeds[label] {
                hops[label] = 0;
                queue.push_back(label);
            }
        }
        while let Some(label) = queue.pop_front() {
            if hops[label] >= parameters.maximum_hops {
                continue;
            }
            let parent = &components[label - 1];
            for &(neighbor, distance_squared) in &graph[label] {
                let candidate = &components[neighbor - 1];
                if seeds[neighbor]
                    || (parent.area as f64) < candidate.area as f64 * parameters.parent_area_ratio
                    || distance_squared
                        > (candidate.area as f64 * parameters.distance_factor).round() as u64
                {
                    continue;
                }
                let next_hops = hops[label] + 1;
                if next_hops >= hops[neighbor] {
                    continue;
                }
                hops[neighbor] = next_hops;
                keep[neighbor] = true;
                queue.push_back(neighbor);
            }
        }
        let scale = (dpi / 300.0).clamp(0.5, 4.0);
        let anchor_horizontal_reach = (224.0 * scale).round() as usize;
        let anchor_vertical_reach = (9.0 * scale).round().max(2.0) as usize;
        let anchors = components
            .iter()
            .filter(|component| seeds[component.label as usize])
            .collect::<Vec<_>>();
        for mark in components {
            let label = mark.label as usize;
            if keep[label] || mark.area < 2 || seeds[label] {
                continue;
            }
            let mark_center_y = (mark.top + mark.bottom) / 2;
            let mut supported_left = false;
            let mut supported_right = false;
            for anchor in &anchors {
                let anchor_center_y = (anchor.top + anchor.bottom) / 2;
                let line_tolerance =
                    anchor_vertical_reach.max((anchor.bottom - anchor.top).div_ceil(2));
                if mark_center_y.abs_diff(anchor_center_y) > line_tolerance {
                    continue;
                }
                if anchor.right < mark.left
                    && mark.left - anchor.right - 1 <= anchor_horizontal_reach
                {
                    supported_left = true;
                }
                if mark.right < anchor.left
                    && anchor.left - mark.right - 1 <= anchor_horizontal_reach
                {
                    supported_right = true;
                }
            }
            if supported_left && supported_right {
                keep[label] = true;
            }
        }
        keep
    }

    #[test]
    fn spatial_despeckle_graph_and_line_anchors_match_brute_force_reference() {
        let mut components = Vec::new();
        let mut seeds = vec![false];
        let mut add =
            |left: usize, top: usize, right: usize, bottom: usize, area: usize, seed: bool| {
                let label = (components.len() + 1) as u32;
                components.push(scan_primitives::Component {
                    label,
                    area,
                    left,
                    top,
                    right,
                    bottom,
                });
                seeds.push(seed);
            };

        // Wide table border seed and tall vertical border seed (spanning many grid cells and Y-bands).
        add(20, 40, 2400, 46, 14_000, true);
        add(20, 40, 26, 2800, 16_000, true);
        // Large thin non-seed rule (exercises `large_candidates` overflow list).
        add(80, 900, 1900, 901, 2_400, false);
        add(60, 860, 74, 920, 900, true);

        // Multi-hop chains (1..=6 hops) plus exact rounding boundaries.
        add(300, 300, 320, 324, 240, true);
        add(328, 304, 332, 308, 20, false);
        add(346, 306, 349, 309, 12, false);
        add(362, 307, 364, 309, 8, false);
        add(374, 308, 375, 309, 4, false);
        add(383, 308, 384, 309, 3, false);
        add(392, 308, 392, 309, 2, false);

        // Dot leader bracketed by two row anchors (including exact reach & tolerance boundaries).
        add(100, 1500, 120, 1524, 300, true);
        add(520, 1502, 540, 1522, 280, true);
        for step in 0..16 {
            let x = 140 + step * 24;
            add(x, 1510, x + 1, 1511, 4, false);
        }
        // Single-pixel mark (area == 1) must not be line-anchor protected.
        add(310, 1511, 310, 1511, 1, false);
        // Mark just beyond vertical tolerance and mark just inside.
        add(315, 1524, 316, 1525, 3, false);
        add(315, 1538, 316, 1539, 3, false);

        // Pseudo-random speckled cloud across the page.
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            rng >> 32
        };
        for _ in 0..320 {
            let x = (next() % 2350) as usize + 30;
            let y = (next() % 2700) as usize + 50;
            let w = (next() % 28) as usize + 1;
            let h = (next() % 30) as usize + 1;
            let is_seed = next() % 7 == 0;
            let area = if is_seed {
                (w * h).max(40)
            } else {
                ((next() % 25) as usize + 1).min(w * h)
            };
            add(x, y, x + w - 1, y + h - 1, area, is_seed);
        }

        for dpi in [150.0, 300.0, 600.0] {
            for level in [
                DespeckleLevel::Cautious,
                DespeckleLevel::Normal,
                DespeckleLevel::Aggressive,
            ] {
                let parameters = DespeckleParameters::for_level(level, dpi);
                let expected =
                    reference_despeckle_graph_and_anchors(&components, &seeds, parameters, dpi);
                let mut actual = seeds.clone();
                propagate_attachment_keeps(&components, &seeds, parameters, &mut actual);
                protect_line_supported_marks(&components, &seeds, dpi, &mut actual);
                assert_eq!(
                    actual, expected,
                    "spatial despeckle diverged at dpi={dpi}, level={level:?}"
                );
            }
        }
    }

    fn reference_trim_added_ink_to_budget(
        candidate: &mut BinaryImage,
        base: &BinaryImage,
        protected: Option<&BinaryImage>,
        maximum_width_px: f64,
    ) -> (usize, bool) {
        let mut removed = 0usize;
        let mut current_width = ridge_width_of_isolated_component(candidate);
        while current_width > maximum_width_px {
            let mut boundary = Vec::new();
            for y in 0..candidate.height() {
                for x in 0..candidate.width() {
                    if !candidate.get(x, y)
                        || base.get(x, y)
                        || protected.is_some_and(|mask| mask.get(x, y))
                    {
                        continue;
                    }
                    let touches_paper = x == 0
                        || y == 0
                        || x + 1 == candidate.width()
                        || y + 1 == candidate.height()
                        || !candidate.get(x - 1, y)
                        || !candidate.get(x + 1, y)
                        || !candidate.get(x, y - 1)
                        || !candidate.get(x, y + 1);
                    if touches_paper {
                        boundary.push((x, y));
                    }
                }
            }
            let before_ring = removed;
            for (x, y) in boundary {
                if candidate.get(x, y)
                    && !base.get(x, y)
                    && topology_preserving_boundary_removal(candidate, x, y)
                {
                    candidate.set(x, y, false);
                    removed += 1;
                    current_width = ridge_width_of_isolated_component(candidate);
                    if current_width <= maximum_width_px {
                        return (removed, true);
                    }
                }
            }
            if removed == before_ring {
                break;
            }
            current_width = ridge_width_of_isolated_component(candidate);
        }
        (removed, current_width <= maximum_width_px)
    }

    #[test]
    fn incremental_trim_added_ink_matches_full_recomputation_bit_for_bit() {
        // Case 1: thick O-ring glyph with a 3-px added halo and an inner hole.
        let mut base = BinaryImage::new(36, 40);
        let mut candidate = BinaryImage::new(36, 40);
        let mut protected = BinaryImage::new(36, 40);
        for y in 4..36 {
            for x in 4..32 {
                let outer_candidate = (4..32).contains(&x) && (4..36).contains(&y);
                let inner_hole = (13..23).contains(&x) && (13..27).contains(&y);
                if outer_candidate && !inner_hole {
                    candidate.set(x, y, true);
                }
                let outer_base = (8..28).contains(&x) && (8..32).contains(&y);
                let base_hole = (11..25).contains(&x) && (11..29).contains(&y);
                if outer_base && !base_hole {
                    base.set(x, y, true);
                }
                if y < 9 && (6..14).contains(&x) {
                    protected.set(x, y, true);
                }
            }
        }
        for use_protected in [false, true] {
            for max_width in [16.0, 10.0, 7.5, 6.0, 4.0, 2.0] {
                let mut actual_img = candidate.clone();
                let mut expected_img = candidate.clone();
                let prot = use_protected.then_some(&protected);
                let actual = trim_added_ink_to_budget(&mut actual_img, &base, prot, max_width);
                let expected =
                    reference_trim_added_ink_to_budget(&mut expected_img, &base, prot, max_width);
                assert_eq!(
                    actual, expected,
                    "trim stopping diverged for protected={use_protected}, max_width={max_width}"
                );
                assert_eq!(
                    actual_img, expected_img,
                    "trim pixels diverged for protected={use_protected}, max_width={max_width}"
                );
            }
        }
    }

    #[test]
    fn word_at_a_time_topology_smoothing_matches_naive_pixel_lut() {
        let lut = topology_smooth_lut();
        let naive = |source: &BinaryImage| {
            BinaryImage::from_fn_parallel(source.width(), source.height(), |x, y| {
                if x == 0 || y == 0 || x + 1 == source.width() || y + 1 == source.height() {
                    return source.get(x, y);
                }
                let mut pattern = 0usize;
                for offset_y in 0..3 {
                    for offset_x in 0..3 {
                        if source.get(x + offset_x - 1, y + offset_y - 1) {
                            pattern |= 1 << (offset_y * 3 + offset_x);
                        }
                    }
                }
                lut[pattern]
            })
        };
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_bit = |threshold: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 56) < threshold
        };
        for width in [0, 1, 2, 3, 4, 31, 32, 33, 63, 64, 65, 97] {
            for height in [0, 1, 2, 3, 7, 35] {
                for density in [0u64, 32, 128, 224, 256] {
                    let mut source = BinaryImage::new(width, height);
                    for y in 0..height {
                        for x in 0..width {
                            if next_bit(density) {
                                source.set(x, y, true);
                            }
                        }
                    }
                    assert_eq!(
                        smooth_edges_with_topology_lut(&source),
                        naive(&source),
                        "topology smoothing diverged for {width}x{height} density={density}"
                    );
                }
            }
        }
    }

    #[test]
    fn unnormalized_otsu_keeps_faded_stroke_shoulders_in_both_paths() {
        let (width, height) = (320usize, 240usize);
        let mut raw = GrayImage::new(width, height, 240);
        // Dark ink block anchors page_ink_core near 20.
        for y in 20..50 {
            for x in 20..120 {
                raw.set(x, y, 20);
            }
        }
        // Local faded stroke (core 170, shoulders 190) far from the dark block.
        for y in 150..162 {
            for x in 80..220 {
                raw.set(x, y, if (154..158).contains(&y) { 170 } else { 190 });
            }
        }
        let options = CleanupOptions {
            dpi: 150.0,
            normalize_illumination: false,
            ..CleanupOptions::default()
        };
        let calibration = PageCalibration::estimate(&raw, 150.0, CalibrationConfig::default());
        let picture_mask = BinaryImage::new(width, height);

        let regular = threshold_with_mode(
            None,
            &raw,
            Some(&raw),
            &options,
            BinarizationMode::Otsu,
            calibration,
            None,
        );
        let excluding = threshold_with_mode_excluding(
            None,
            &raw,
            Some(&raw),
            &options,
            BinarizationMode::Otsu,
            calibration,
            &picture_mask,
            None,
        );

        for (label, mask) in [("regular", &regular), ("excluding", &excluding)] {
            let shoulder_ink = (100..200)
                .filter(|&x| mask.get(x, 151) && mask.get(x, 160))
                .count();
            assert!(
                shoulder_ink >= 80,
                "{label} Otsu with normalize_illumination=false dropped faded stroke shoulders ({shoulder_ink}/100)"
            );
        }
    }

    #[test]
    fn local_midpoint_preserves_faint_print_16_levels_below_paper() {
        let mut raw = GrayImage::new(220, 220, 240);
        for row in 0..4 {
            let y0 = 40 + row * 36;
            for y in y0..y0 + 10 {
                for x in 40..180 {
                    if (x / 10) % 2 == 0 {
                        raw.set(x, y, 224);
                    }
                }
            }
        }
        let page = GlobalThresholdDecision {
            paper: 240,
            ink_core: 224,
            threshold: 232,
            uniform_empty: false,
        };
        let mask = threshold_local_midpoint(&raw, None, None, None, 150.0, 12, page, 232, 0);
        let kept = (40..180)
            .filter(|&x| (x / 10) % 2 == 0 && mask.get(x, 45))
            .count();
        assert!(
            kept >= 60,
            "expected faint 224-on-240 print to stay black under page fallback, got {kept}"
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_1d_barcode(
        image: &mut BinaryImage,
        start_x: usize,
        top_y: usize,
        bar_height: usize,
        module_px: usize,
        widths_in_modules: &[usize],
        guard_bar_indices: &[usize],
        skew_dx_per_row: f64,
        noisy: bool,
    ) -> Vec<(usize, usize, usize)> {
        let mut bars = Vec::new();
        let mut x_cursor = start_x;
        let mut bar_index = 0usize;
        for (slot, &modules) in widths_in_modules.iter().enumerate() {
            let span = modules * module_px;
            if slot % 2 == 0 {
                let extra_bottom = if guard_bar_indices.contains(&bar_index) {
                    (bar_height * 18) / 100
                } else {
                    0
                };
                let bar_top = (top_y as f64 + (x_cursor - start_x) as f64 * skew_dx_per_row)
                    .round()
                    .max(1.0) as usize;
                let bar_bottom = bar_top + bar_height + extra_bottom;
                for y in bar_top..bar_bottom {
                    let row_shift = -((y - bar_top) as f64 * skew_dx_per_row).round() as isize;
                    let left_jitter = isize::from(noisy && (y + bar_index).is_multiple_of(7));
                    let right_jitter = -isize::from(noisy && (y + bar_index * 3).is_multiple_of(9));
                    let x0 = (x_cursor as isize + row_shift + left_jitter).max(0) as usize;
                    let x1 = ((x_cursor + span) as isize + row_shift + right_jitter)
                        .max(x0 as isize + 1) as usize;
                    for x in x0..x1.min(image.width()) {
                        if y < image.height() {
                            image.set(x, y, true);
                        }
                    }
                }
                bars.push((x_cursor, span, bar_top + bar_height / 2));
                bar_index += 1;
            }
            x_cursor += span;
        }
        bars
    }

    #[test]
    fn linear_1d_barcodes_keep_wide_bars_in_stroke_budget() {
        // Real 1D barcodes where median bar width is 2 modules and only the
        // 4-module bars (< 25% of bars) exceed 1.6x median, so without barcode
        // exemption LineStrokeBudget erodes every 4-module bar.
        let code128_short: &[usize] = &[
            2, 1, 1, 2, 3, 2, 1, 1, 2, 2, 3, 2, 1, 3, 1, 1, 2, 3, 1, 2, 1, 2, 4, 1, 2, 3, 3, 1, 1,
            1, 2,
        ];
        let code128_long: &[usize] = &[
            2, 1, 1, 2, 3, 2, // Start C
            2, 2, 2, 1, 2, 2, // 01
            2, 2, 2, 2, 2, 1, // 02
            1, 2, 1, 4, 2, 1, // 66
            1, 1, 2, 2, 1, 4, // 69
            4, 1, 1, 1, 1, 3, // 97 (4-module bar)
            2, 2, 1, 2, 1, 3, // 09
            1, 1, 1, 3, 4, 1, // Check 93 (4-module bar)
            2, 3, 3, 1, 1, 1, 2, // Stop
        ];
        let code93_modules: &[usize] = &[
            1, 1, 1, 1, 4, 1, // Start (4-module bar)
            1, 2, 2, 1, 2, 1, // A
            2, 1, 2, 1, 2, 1, // B
            2, 1, 1, 2, 2, 1, // C
            2, 2, 1, 1, 2, 1, // D
            1, 1, 2, 1, 2, 2, // E
            1, 1, 1, 1, 4, 1, 1, // Stop (4-module bar)
        ];
        // EAN-13 with taller guard bars and two 4-module bars in the left half.
        let ean13_modules: &[usize] = &[
            1, 1, 1, // left guard (bars 0, 1)
            2, 2, 2, 1, 1, 2, 2, 2, 2, 2, 1, 2, 1, 1, 1, 4, 1, 4, 1, 1, 2, 2, 1, 2, 1, 1, 1, 1,
            1, // center guard (bars 14, 15)
            2, 2, 2, 1, 2, 1, 2, 2, 1, 2, 1, 3, 2, 2, 2, 1, 2, 1, 2, 2, 2, 1, 2, 2, 1, 1,
            1, // right guard (bars 28, 29)
        ];

        for (name, modules, module_px, bar_height, guard_indices, skew, noisy) in [
            (
                "code128-clean",
                code128_short,
                2usize,
                60usize,
                &[][..],
                0.0,
                false,
            ),
            (
                "code128-noisy-skewed",
                code128_long,
                3,
                48,
                &[][..],
                0.03,
                true,
            ),
            (
                "code128-skewed-overlapping-bboxes",
                code128_short,
                2,
                60,
                &[][..],
                0.07,
                true,
            ),
            ("code93-clean", code93_modules, 2, 52, &[][..], 0.0, false),
            (
                "ean13-guard-bars-noisy",
                ean13_modules,
                3,
                48,
                &[0usize, 1, 14, 15, 28, 29][..],
                0.0,
                true,
            ),
        ] {
            let mut source = BinaryImage::new(720, 160);
            let bars = draw_1d_barcode(
                &mut source,
                48,
                32,
                bar_height,
                module_px,
                modules,
                guard_indices,
                skew,
                noisy,
            );
            let (normalized, _, interventions) =
                establish_line_stroke_budget_with_map(&source, None, 300.0);
            assert_eq!(
                interventions.source_components_normalized, 0,
                "{name}: barcode wide bars were normalized ({interventions:?})"
            );
            assert_binary_eq(&normalized, &source);
            assert!(
                bars.iter().any(|&(_, span, _)| span >= 4 * module_px),
                "{name}: test fixture must contain 4-module wide bars"
            );
        }

        // Also exercise the full threshold + postprocess + line-budget B&W path
        // on the Code 128 barcode.
        let mut expected = BinaryImage::new(384, 240);
        draw_1d_barcode(&mut expected, 96, 80, 60, 2, code128_short, &[], 0.0, false);
        let source = binary_to_gray(&expected);
        let options = CleanupOptions {
            dpi: 300.0,
            normalize_illumination: false,
            binarization: BinarizationMode::Otsu,
            ..CleanupOptions::default()
        };
        let calibration =
            PageCalibration::estimate(&source, options.dpi, CalibrationConfig::default());
        let smoothed = smooth_for_binarization(&source, options.dpi);
        let thresholded = threshold_with_mode(
            Some(&smoothed),
            &source,
            None,
            &options,
            BinarizationMode::Otsu,
            calibration,
            None,
        );
        let (actual, _, interventions) = finish_thresholded_with_line_budget(
            &thresholded,
            &source,
            &source,
            &options,
            calibration,
            None,
            None,
            None,
            None,
            options.binarization,
            BinarizationMode::Otsu,
            false,
            None,
            None,
            None,
            false,
        );
        assert_eq!(
            interventions.source_components_normalized, 0,
            "full B&W path must not normalize Code 128 barcode bars ({interventions:?})"
        );
        for y in 95..125 {
            for x in 0..384 {
                assert_eq!(
                    actual.get(x, y),
                    expected.get(x, y),
                    "Code 128 central row pixel ({x}, {y}) changed in B&W output"
                );
            }
        }

        // End-to-end 300-DPI clean_page on a small 28-px barcode that stays
        // within LineStrokeBudget height even after 2x bilevel enlargement.
        let mut small_page = BinaryImage::new(600, 320);
        draw_1d_barcode(
            &mut small_page,
            120,
            120,
            28,
            2,
            code128_short,
            &[],
            0.0,
            false,
        );
        let small_gray = binary_to_gray(&small_page);
        let cleaned = crate::engine::render::clean_page(
            &small_gray,
            &CleanupOptions {
                dpi: 300.0,
                layout: crate::LayoutMode::Single,
                output_mode: crate::OutputMode::Bw,
                crop_content: false,
                match_page_size: false,
                manual_skew_degrees: Some(0.0),
                normalize_illumination: false,
                ..CleanupOptions::default()
            },
            0,
        )
        .expect("clean_page B&W succeeded");
        let output_gray = cleaned.outputs[0].image.to_gray();
        let scale = output_gray.width() / small_gray.width();
        assert!(scale >= 1);
        let mid_y = 134 * scale;
        let mut runs = Vec::new();
        let mut x = 0usize;
        while x < output_gray.width() {
            if output_gray.get(x, mid_y) < 128 {
                let start = x;
                while x < output_gray.width() && output_gray.get(x, mid_y) < 128 {
                    x += 1;
                }
                runs.push(x - start);
            } else {
                x += 1;
            }
        }
        let expected_bars: Vec<usize> = code128_short
            .iter()
            .step_by(2)
            .map(|&m| m * 2 * scale)
            .collect();
        assert_eq!(
            runs.len(),
            expected_bars.len(),
            "clean_page changed bar count: got {runs:?}, expected {expected_bars:?}"
        );
        assert_eq!(
            runs, expected_bars,
            "each Code 128 bar must retain its width"
        );
    }

    #[test]
    fn inline_barcode_stays_intact_while_bloated_text_on_same_row_is_normalized() {
        let mut source = BinaryImage::new(1120, 120);
        let code128_short: &[usize] = &[
            2, 1, 1, 2, 3, 2, 1, 1, 2, 2, 3, 2, 1, 3, 1, 1, 2, 3, 1, 2, 1, 2, 4, 1, 2, 3, 3, 1, 1,
            1, 2,
        ];
        draw_1d_barcode(&mut source, 24, 24, 52, 2, code128_short, &[], 0.0, false);

        // Ten hollow 'O'-like glyphs on the same horizontal band; the last one is bloated.
        let mut draw_hollow = |left: usize, stroke: usize, outer_w: usize| {
            for y in 30..70 {
                for x in left..left + outer_w {
                    let on_border = y < 30 + stroke
                        || y >= 70 - stroke
                        || x < left + stroke
                        || x >= left + outer_w - stroke;
                    if on_border {
                        source.set(x, y, true);
                    }
                }
            }
        };
        for i in 0..9 {
            draw_hollow(420 + i * 40, 4, 24);
        }
        draw_hollow(420 + 9 * 40, 9, 30);

        let (normalized, _, interventions) =
            establish_line_stroke_budget_with_map(&source, None, 300.0);
        assert!(
            interventions.source_components_normalized >= 1,
            "bloated text glyph on the same row as a barcode should still normalize: {interventions:?}"
        );
        // Every pixel inside the barcode region must be unchanged.
        for y in 0..source.height() {
            for x in 0..380 {
                assert_eq!(
                    normalized.get(x, y),
                    source.get(x, y),
                    "barcode pixel ({x}, {y}) was modified"
                );
            }
        }
    }

    #[test]
    fn serifed_and_uniform_vertical_stems_are_not_exempt_as_barcodes() {
        // 14 serifed 'I' glyphs (tightly spaced), last one bloated -> must normalize.
        let mut serifed = BinaryImage::new(400, 96);
        for i in 0..14 {
            let left = 16 + i * 24;
            let stem = if i == 13 { 8 } else { 4 };
            let serif = stem + 8;
            for y in 24..64 {
                let is_serif = !(27..61).contains(&y);
                let (x0, x1) = if is_serif {
                    (left, left + serif)
                } else {
                    (left + 4, left + 4 + stem)
                };
                for x in x0..x1 {
                    serifed.set(x, y, true);
                }
            }
        }
        let (_, _, serif_interventions) =
            establish_line_stroke_budget_with_map(&serifed, None, 300.0);
        assert!(
            serif_interventions.source_components_normalized >= 1,
            "bloated serifed 'I' should still normalize: {serif_interventions:?}"
        );

        // 14 tightly spaced sans-serif narrow stems with only ONE bloated stem -> must normalize.
        let mut uniform = BinaryImage::new(320, 96);
        let mut x_cursor = 20usize;
        for i in 0..14 {
            let width = if i == 13 { 9 } else { 4 };
            for y in 24..64 {
                for x in x_cursor..x_cursor + width {
                    uniform.set(x, y, true);
                }
            }
            x_cursor += width + 6;
        }
        let (_, _, uniform_interventions) =
            establish_line_stroke_budget_with_map(&uniform, None, 300.0);
        assert!(
            uniform_interventions.source_components_normalized >= 1,
            "single bloated vertical stem among uniform stems should still normalize: {uniform_interventions:?}"
        );
    }

    #[test]
    fn two_thick_stems_are_normalized_in_the_rendered_page() {
        let render = |dpi, height: usize, fixed_pitch, thick: [usize; 2]| {
            let mut image = GrayImage::new(576, 320, 255);
            let mut x = 80;
            for i in 0..14 {
                let width = if thick.contains(&i) { 8 } else { 4 };
                for y in 160 - height / 2..160 - height / 2 + height {
                    for col in x..x + width {
                        image.set(col, y, 0);
                    }
                }
                x += if fixed_pitch { 16 } else { width + 12 };
            }
            let options = CleanupOptions {
                dpi,
                layout: crate::LayoutMode::Single,
                crop_content: false,
                normalize_illumination: false,
                match_page_size: false,
                manual_skew_degrees: Some(0.0),
                margins_mm: None,
                margins_pixels: Some([0.; 4]),
                ..Default::default()
            };
            let page = crate::engine::render::clean_page(&image, &options, 0).unwrap();
            page.outputs[0].image.to_gray().into_owned()
        };
        let widths = |row: &[u8]| {
            row.split(|&p| p >= 128)
                .filter(|r| !r.is_empty())
                .map(<[u8]>::len)
                .collect::<Vec<_>>()
        };
        for (dpi, height, expected) in [(300.0, 29, 14), (600.0, 57, 7)] {
            let raster = render(dpi, height, false, [12, 13]);
            let row = widths(raster.row(raster.height() / 2));
            assert_eq!(row.len(), 14);
            assert_eq!(row[12..], [expected, expected], "{dpi} dpi");
        }

        // Boundary erosion stops once the stroke budget is met. Compare every
        // row with ordinary text, since the middle row alone can remain intact.
        let ordinary = render(600.0, 56, false, [6, 11]);
        let fixed = render(600.0, 56, true, [6, 11]);
        assert_eq!(fixed.height(), ordinary.height());
        let mut narrowed = false;
        for y in 0..fixed.height() {
            let row = widths(fixed.row(y));
            assert_eq!(row, widths(ordinary.row(y)), "row {y}");
            narrowed |= row.len() == 14 && row[6] < 8 && row[11] < 8;
        }
        assert!(narrowed);
    }

    #[test]
    fn uniform_gap_pharmacode_is_preserved_without_eroding_wide_bars() {
        // Standard Laetus Pharmacode: 1-module narrow bars, 3-module wide bars,
        // and uniform 2-module gaps throughout (12 bars encoding 100101100101).
        let pharmacode_modules: &[usize] = &[
            3, 2, 1, 2, 1, 2, 3, 2, 1, 2, 3, 2, 3, 2, 1, 2, 1, 2, 3, 2, 1, 2, 3,
        ];
        for (name, module_px, bar_height, skew, noisy) in [
            ("pharmacode-clean", 2usize, 52usize, 0.0, false),
            ("pharmacode-noisy-skewed", 2, 52, 0.03, true),
        ] {
            let mut source = BinaryImage::new(360, 140);
            draw_1d_barcode(
                &mut source,
                40,
                32,
                bar_height,
                module_px,
                pharmacode_modules,
                &[],
                skew,
                noisy,
            );
            let (normalized, _, interventions) =
                establish_line_stroke_budget_with_map(&source, None, 300.0);
            assert_eq!(
                interventions.source_components_normalized, 0,
                "{name}: uniform-gap Pharmacode wide bars were normalized ({interventions:?})"
            );
            assert_binary_eq(&normalized, &source);
        }

        // End-to-end 300-DPI clean_page on a compact uniform-gap Pharmacode.
        let mut page = BinaryImage::new(480, 280);
        draw_1d_barcode(
            &mut page,
            100,
            100,
            28,
            2,
            pharmacode_modules,
            &[],
            0.0,
            false,
        );
        let gray = binary_to_gray(&page);
        let cleaned = crate::engine::render::clean_page(
            &gray,
            &CleanupOptions {
                dpi: 300.0,
                layout: crate::LayoutMode::Single,
                output_mode: crate::OutputMode::Bw,
                crop_content: false,
                match_page_size: false,
                manual_skew_degrees: Some(0.0),
                normalize_illumination: false,
                ..CleanupOptions::default()
            },
            0,
        )
        .expect("clean_page B&W succeeded");
        let output_gray = cleaned.outputs[0].image.to_gray();
        let scale = output_gray.width() / gray.width();
        let mid_y = 114 * scale;
        let runs: Vec<usize> = output_gray
            .row(mid_y)
            .split(|&p| p >= 128)
            .filter(|r| !r.is_empty())
            .map(<[u8]>::len)
            .collect();
        let expected: Vec<usize> = pharmacode_modules
            .iter()
            .step_by(2)
            .map(|&m| m * 2 * scale)
            .collect();
        assert_eq!(
            runs, expected,
            "uniform-gap Pharmacode bar widths must stay intact in clean_page"
        );
    }

    #[test]
    fn barcode_partition_bounds_work_and_leaves_over_budget_strokes_unmodified() {
        let make_tick_row = |bar_count: usize, wide_period: usize| {
            let gap = 30usize;
            let bar_height = 52usize;
            let mut x = 32usize;
            let mut bars = Vec::with_capacity(bar_count);
            for index in 0..bar_count {
                let width = if index % wide_period == 4 { 10 } else { 4 };
                bars.push((x, width));
                x += width + gap;
            }
            let mut image = BinaryImage::new(x + 32, 140);
            for &(left, width) in &bars {
                for y in 40..40 + bar_height {
                    for px in left..left + width {
                        image.set(px, y, true);
                    }
                }
            }
            image
        };

        // 160 equally-spaced wide-gap bars exceed BARCODE_PARTITION_MAX_STEPS
        // (64), so partitioning stops early and leaves all strokes untouched.
        let over_budget = make_tick_row(160, 15);
        let (over_normalized, _, over_interventions) =
            establish_line_stroke_budget_with_map(&over_budget, None, 300.0);
        assert_eq!(
            over_interventions.source_components_normalized, 0,
            "over-budget barcode partition must leave strokes unmodified: {over_interventions:?}"
        );
        assert_binary_eq(&over_normalized, &over_budget);

        // A small 20-bar tick row stays within the step bound, rejects the
        // widely-spaced ticks as a barcode, and still normalizes oversized ticks.
        let within_budget = make_tick_row(20, 10);
        let (_, _, within_interventions) =
            establish_line_stroke_budget_with_map(&within_budget, None, 300.0);
        assert!(
            within_interventions.source_components_normalized > 0,
            "within-budget non-barcode oversized ticks should still normalize: {within_interventions:?}"
        );
    }

    #[test]
    fn group_stroke_budget_components_matches_all_groups_scan() {
        let mut measured = Vec::new();
        let mut label = 1u32;
        for line in 0..80 {
            let base_y = 40.0 + line as f64 * 18.0;
            for col in 0..45 {
                let jitter = ((line * 13 + col * 7) % 7) as f64 - 3.0;
                measured.push((
                    label,
                    12usize,
                    StrokeBudgetComponent {
                        center_x: 50.0 + col as f64 * 22.0,
                        center_y: base_y + jitter * 0.6,
                        ridge_width_px: 2.0,
                    },
                ));
                label += 1;
            }
        }
        // Include exact gap-boundary steps too.
        for extra in 0..10 {
            measured.push((
                label,
                12,
                StrokeBudgetComponent {
                    center_x: 100.0 + extra as f64 * 10.0,
                    center_y: 1600.0 + extra as f64 * 6.0,
                    ridge_width_px: 2.0,
                },
            ));
            label += 1;
        }
        measured.sort_by(|left, right| {
            left.2
                .center_y
                .total_cmp(&right.2.center_y)
                .then_with(|| left.2.center_x.total_cmp(&right.2.center_x))
        });

        let gap = 6.0;
        let (got_groups, got_medians) = group_stroke_budget_components(measured.clone(), gap);

        let mut want_groups = Vec::<Vec<(u32, StrokeBudgetComponent)>>::new();
        let mut want_medians = Vec::<f64>::new();
        for (lbl, _, component) in measured {
            let mut best = None;
            for (index, &center) in want_medians.iter().enumerate() {
                let distance = (component.center_y - center).abs();
                if distance <= gap && best.is_none_or(|(_, best_distance)| distance < best_distance)
                {
                    best = Some((index, distance));
                }
            }
            if let Some((index, _)) = best {
                let group = &mut want_groups[index];
                group.push((lbl, component));
                let middle = group.len() / 2;
                want_medians[index] = if group.len().is_multiple_of(2) {
                    (group[middle - 1].1.center_y + group[middle].1.center_y) * 0.5
                } else {
                    group[middle].1.center_y
                };
            } else {
                want_medians.push(component.center_y);
                want_groups.push(vec![(lbl, component)]);
            }
        }

        assert_eq!(got_medians.len(), want_medians.len());
        for (a, b) in got_medians.iter().zip(&want_medians) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        assert_eq!(got_groups.len(), want_groups.len());
        for (g, w) in got_groups.iter().zip(&want_groups) {
            assert_eq!(g.len(), w.len());
            for ((gl, gc), (wl, wc)) in g.iter().zip(w) {
                assert_eq!(gl, wl);
                assert_eq!(gc.center_x.to_bits(), wc.center_x.to_bits());
                assert_eq!(gc.center_y.to_bits(), wc.center_y.to_bits());
            }
        }
    }
}
