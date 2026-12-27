use crate::{
    deskew::{detect_skew, score_skew},
    engine::{batch_reconciliation::MANIFEST_RECONCILIATION_POLICY, prepare::build_analysis_level},
    protocol::manifest_v3::SplitSeamPolyline,
    LayoutMode,
};
use scan_primitives::{
    morphology::{open, reconstruct_binary},
    threshold::{otsu_threshold, threshold_global},
    Affine, BinaryImage, Component, ComponentMap, GrayImage, Point, Polygon,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::sync::OnceLock;

mod column_edge;
pub(crate) mod cutter_safety;
mod forced_two_page;
use cutter_safety::{GutterProbe, GutterProfile};

pub(crate) const SPLIT_ANALYSIS_DPI: f64 = 150.0;
const MAX_EVIDENCE_DISAGREEMENT: f64 = 0.04;
const MAX_OFFCUT_WIDTH_FRACTION: f64 = 0.30;
const EMPTY_OFFCUT_SCORE: f64 = 0.95;
/// Most the background's tone may differ between the two sides of a leaf.
const BACKGROUND_TONE_TOLERANCE: f64 = 6.0;
/// Least the leaf's paper must differ from the background it lies on.
const BACKGROUND_MIN_CONTRAST: f64 = 12.0;
const MAX_UNANCHORED_OFFCUT_WIDTH_FRACTION: f64 = 0.18;
const MIN_CUTTER_ANGLE_DEGREES: f64 = -7.0;
const MAX_CUTTER_ANGLE_DEGREES: f64 = 7.0;
const CUTTER_ANGLE_STEP_DEGREES: f64 = 0.5;
const TOP_CUTTER_CANDIDATES: usize = 8;
const TOP_DESKEW_CANDIDATE_GROUPS: usize = 2;
const CURVED_SEAM_BAND_WIDTH_FRACTION: f64 = 0.015;
/// What a fully saturated fold is worth on its own in [`bilateral_page_score`],
/// chosen to clear that score's 0.08 gate and nothing more: the two leaves of a
/// folded sheet are proven separate by the fold itself, so the bilateral test
/// must stop asking them to look equally printed.
const FOLDED_SHEET_BILATERAL_FLOOR: f64 = 0.10;
const MAX_GUTTER_BAND_FRACTION: f64 = 0.03;
const MAX_OFFSET_GUTTER_BAND_FRACTION: f64 = 0.08;
const MIN_GUTTER_BAND_DEPRESSION: f64 = 6.0;
const GUTTER_BAND_PAPER_ROW_SHARE: f64 = 0.10;
const GUTTER_BAND_INK_ROW_SHARE: f64 = 0.10;
const GUTTER_BAND_MAX_COLUMN_CONTRAST: f64 = 60.0;
// Keep the ordinary bilateral min() policy as the default. The recovery lane
// below is deliberately much stricter and can only repair one contaminated
// outer edge when the other local evidence is saturated.
const OUTER_MARGIN_STANDARD_FLOOR: f64 = 0.02;
const OUTER_MARGIN_RECOVERY_STRONG_EDGE: f64 = 0.20;
const OUTER_MARGIN_RECOVERY_BILATERAL: f64 = 0.20;
const OUTER_MARGIN_RECOVERY_PAGE_SCORE: f64 = 0.20;
const OUTER_MARGIN_RECOVERY_SURFACE_SCORE: f64 = 0.15;
const OUTER_MARGIN_RECOVERY_GUTTER: f64 = 0.55;
const OUTER_MARGIN_RECOVERY_AGREEMENT: f64 = 0.90;
const OUTER_MARGIN_RECOVERY_ASPECT: f64 = 0.35;
const OUTER_MARGIN_RECOVERY_MIN_SIDE_FRACTION: f64 = 0.34;
const FOLD_SUPPORT_MAX_COLUMN_FRACTION: f64 = 0.60;
const FOLD_SUPPORT_MAX_COMPONENT_WIDTH_FRACTION: f64 = 0.03;
const FOLD_SUPPORT_MAX_COMPONENT_HEIGHT_FRACTION: f64 = 0.12;
const FOLD_SUPPORT_MAX_COMPONENT_AREA_FRACTION: f64 = 0.003;
const FOLD_SUPPORT_AMBIGUOUS_FILL: f64 = 0.20;
const FOLD_SUPPORT_MIN_REPEATED_ROWS: usize = 3;
const FOLD_SUPPORT_PIXEL_CONTRAST: f64 = 24.0;
// A broad connected run inside the fold corridor is scanner texture, even
// when thresholding fragments it into many small components. Real glyph rows
// stay short relative to the page height.
const FOLD_SUPPORT_MAX_ROW_HEIGHT_FRACTION: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutClassification {
    SingleUncutPage,
    PageWithOffcut,
    TwoPageSpread,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OuterMarginSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClusterDimensions {
    #[serde(rename = "widthPx")]
    pub width: f64,
    #[serde(rename = "heightPx")]
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentPrior {
    pub dominant_layout: LayoutClassification,
    pub cutter_ratio_median: Option<f64>,
    pub cluster_dims: ClusterDimensions,
    pub agreement_strength: f64,
    /// Robust document-level body-text calibration, measured in the analysis
    /// raster's effective-DPI pixels. These anchors let a spread share one
    /// threshold scale without making a noisy leaf's local estimate the
    /// document policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_width_median_px: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_height_median_px: Option<f64>,
    /// Present only on a spread prior whose cohort passed the gate that lets
    /// it back a cut on a page whose own evidence abstained: enough accepted
    /// spread anchors, a dominant share of the informative votes and a stable
    /// band of cutters. The page still has to show a clean cut inside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutter_corridor: Option<CutterCorridor>,
}

/// Where a spread cohort's accepted cutters fall, as ratios of the oriented
/// analysis width, and where this page's nearest anchors put it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CutterCorridor {
    pub low_ratio: f64,
    pub high_ratio: f64,
    pub expected_ratio: f64,
    pub anchor_count: usize,
    pub considered_count: usize,
}

impl CutterCorridor {
    fn validate(self) -> Result<(), String> {
        let ratios = [self.low_ratio, self.expected_ratio, self.high_ratio];
        if ratios
            .iter()
            .any(|ratio| !ratio.is_finite() || !(0.20..=0.80).contains(ratio))
            || self.low_ratio > self.expected_ratio
            || self.expected_ratio > self.high_ratio
        {
            return Err("A cutter corridor needs ordered ratios within 0.20..=0.80".into());
        }
        if self.anchor_count == 0 || self.anchor_count > self.considered_count {
            return Err("A cutter corridor needs anchors within its considered votes".into());
        }
        Ok(())
    }
}

/// What a page's layout rests on. A fallback is not proof: the detector
/// looked for a spread, could not verify one, and kept the whole sheet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutDecisionBasis {
    #[default]
    LocalEvidence,
    ExplicitOverride,
    CohortReconciled,
    AbstentionFallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CohortExpectedLayout {
    Single,
    Spread,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CohortConflictReason {
    NoSafeCutter,
    ContentCrossesGutter,
    AmbiguousLayout,
}

/// One leaf of a sheet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LeafSide {
    Left,
    Right,
}

/// On a whole-sheet fallback only: the one leaf a verified clean cut leaves
/// holding content, the other being empty paper, and that cut as a fraction of
/// the sheet's width. Keeping the half anywhere else, such as the middle of an
/// off-center sheet, could slice the content the cut was verified to clear.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeepHalfSuggestion {
    pub side: LeafSide,
    pub cutter_ratio: f64,
}

/// A sheet that stayed whole although a strong cohort of same-geometry sheets
/// says it is a spread, because no cut could be verified on its own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CohortConflict {
    pub expected_classification: CohortExpectedLayout,
    pub support_count: usize,
    pub considered_count: usize,
    pub reason: CohortConflictReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_safe_cutter_ratio: Option<f64>,
}

impl DocumentPrior {
    pub fn validate(self) -> Result<(), String> {
        if !self.cluster_dims.width.is_finite()
            || !self.cluster_dims.height.is_finite()
            || self.cluster_dims.width <= 0.0
            || self.cluster_dims.height <= 0.0
        {
            return Err("Document prior cluster dimensions must be positive and finite".into());
        }
        if !self.agreement_strength.is_finite() || !(0.0..=1.0).contains(&self.agreement_strength) {
            return Err("Document prior agreement strength must be within 0..=1".into());
        }
        for (value, label) in [
            (self.stroke_width_median_px, "stroke width"),
            (self.x_height_median_px, "x-height"),
        ] {
            if value.is_some_and(|value| !value.is_finite() || value <= 0.0) {
                return Err(format!(
                    "Document prior {label} median must be positive and finite"
                ));
            }
        }
        if self
            .cutter_ratio_median
            .is_some_and(|ratio| !ratio.is_finite() || !(0.20..=0.80).contains(&ratio))
        {
            return Err("Document prior cutter ratio must be within 0.20..=0.80".into());
        }
        if self.dominant_layout == LayoutClassification::TwoPageSpread
            && self.cutter_ratio_median.is_none()
        {
            return Err("A spread document prior requires a cutter ratio".into());
        }
        if let Some(corridor) = self.cutter_corridor {
            if self.dominant_layout != LayoutClassification::TwoPageSpread {
                return Err("Only a spread document prior carries a cutter corridor".into());
            }
            corridor.validate()?;
        }
        Ok(())
    }

    pub(crate) fn applies_to_dimensions(self, width: usize, height: usize) -> bool {
        self.validate().is_ok()
            && dimension_matches(width, self.cluster_dims.width)
            && dimension_matches(height, self.cluster_dims.height)
    }

    /// Where a cohort-backed cut may run, as width ratios `(low, high,
    /// expected)`: the cohort's corridor, or a band about the legacy median
    /// that narrows with weaker agreement.
    pub(crate) fn repair_corridor(self, median: f64) -> (f64, f64, f64) {
        self.cutter_corridor.map_or_else(
            || {
                let tolerance = match self.agreement_strength {
                    strength if strength >= 0.80 => 0.10,
                    strength if strength >= 0.45 => 0.06,
                    _ => 0.035,
                };
                (median - tolerance, median + tolerance, median)
            },
            |corridor| {
                (
                    corridor.low_ratio,
                    corridor.high_ratio,
                    corridor.expected_ratio,
                )
            },
        )
    }

    pub(crate) fn with_cluster_dimensions(mut self, width: usize, height: usize) -> Self {
        self.cluster_dims = ClusterDimensions {
            width: width as f64,
            height: height as f64,
        };
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconciliationMetadata {
    pub tier1_verdict: LayoutClassification,
    pub reconciled: bool,
    pub cluster_agreement: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutDecision {
    pub classification: LayoutClassification,
    pub confidence: f64,
    pub cutter_x: Option<f64>,
    pub reconciliation: ReconciliationMetadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FoldBandUnmeasuredReason {
    NotApplicable,
    NoFoldEvidence,
    FoldEvidenceUnquantified,
    CutterInvalidated,
    MeasurementUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum FoldBand {
    Measured {
        left_x_px: f64,
        right_x_px: f64,
    },
    Unmeasured {
        reason: FoldBandUnmeasuredReason,
        nominal_half_width_px: f64,
    },
}

impl Default for FoldBand {
    fn default() -> Self {
        Self::unmeasured(FoldBandUnmeasuredReason::NotApplicable)
    }
}

impl FoldBand {
    pub(crate) fn measured(left_x_px: f64, right_x_px: f64) -> Self {
        Self::Measured {
            left_x_px,
            right_x_px,
        }
    }

    pub(crate) fn unmeasured(reason: FoldBandUnmeasuredReason) -> Self {
        Self::Unmeasured {
            reason,
            nominal_half_width_px: 0.0,
        }
    }

    fn unquantified_evidence() -> Self {
        Self::unmeasured(FoldBandUnmeasuredReason::FoldEvidenceUnquantified)
    }

    pub(crate) fn edges(self, cutter_x: f64, width: usize) -> (f64, f64) {
        let maximum = width as f64;
        let cutter_x = cutter_x.clamp(0.0, maximum);
        match self {
            Self::Measured {
                left_x_px,
                right_x_px,
            } => (
                left_x_px.clamp(0.0, cutter_x),
                right_x_px.clamp(cutter_x, maximum),
            ),
            Self::Unmeasured { .. } => (cutter_x, cutter_x),
        }
    }

    pub(crate) fn has_suppression(self, cutter_x: f64) -> bool {
        match self {
            Self::Measured {
                left_x_px,
                right_x_px,
            } => left_x_px < cutter_x - 0.5 || right_x_px > cutter_x + 0.5,
            Self::Unmeasured { .. } => false,
        }
    }

    pub(crate) fn needs_raw_remeasurement(self, cutter_x: f64) -> bool {
        match self {
            Self::Measured {
                left_x_px,
                right_x_px,
            } => left_x_px >= cutter_x - 0.5 || right_x_px <= cutter_x + 0.5,
            Self::Unmeasured { .. } => true,
        }
    }

    pub(crate) fn scale_x(&mut self, scale_x: f64, full_width: usize) {
        match self {
            Self::Measured {
                left_x_px,
                right_x_px,
            } => {
                *left_x_px = (*left_x_px / scale_x).clamp(0.0, full_width as f64);
                *right_x_px = (*right_x_px / scale_x).clamp(0.0, full_width as f64);
            }
            Self::Unmeasured {
                nominal_half_width_px,
                ..
            } => {
                *nominal_half_width_px =
                    (*nominal_half_width_px / scale_x).clamp(0.0, full_width as f64);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitDiagnostics {
    pub fold_band: FoldBand,
    pub analysis_dpi: f64,
    pub deskew_angle_degrees: f64,
    pub deskew_confidence: f64,
    pub cutter_slope: f64,
    pub left_deskew_angle_degrees: f64,
    pub right_deskew_angle_degrees: f64,
    pub left_deskew_confidence: f64,
    pub right_deskew_confidence: f64,
    pub whitespace_x: f64,
    pub fold_x: f64,
    pub decision_x: f64,
    pub whitespace_score: f64,
    pub bilateral_score: f64,
    pub left_page_score: f64,
    pub right_page_score: f64,
    pub left_content_score: f64,
    pub right_content_score: f64,
    pub left_surface_score: f64,
    pub right_surface_score: f64,
    pub left_ink_pixels: usize,
    pub right_ink_pixels: usize,
    pub left_outer_margin_score: f64,
    pub right_outer_margin_score: f64,
    pub outer_margin_score: f64,
    pub gutter_score: f64,
    pub agreement_score: f64,
    pub fold_score: f64,
    pub gutter_darkness_score: f64,
    pub soft_gutter_score: f64,
    pub soft_gutter_coverage: f64,
    pub soft_gutter_continuity: f64,
    pub soft_gutter_mean_depression: f64,
    pub sparse_gutter_score: f64,
    pub sparse_gutter_coverage: f64,
    pub sparse_gutter_continuity: f64,
    pub sparse_gutter_mean_depression: f64,
    pub aspect_ratio: f64,
    pub aspect_spread_score: f64,
    pub aspect_single_score: f64,
    pub independent_spread_cues: usize,
    pub offcut_boundary_score: f64,
    pub offcut_empty_score: f64,
    pub offcut_populated_score: f64,
    pub offcut_width_score: f64,
    pub offcut_no_text_rows_score: f64,
    pub alternative_product: f64,
    pub evidence_product: f64,
    pub whitespace_gate_passed: bool,
    pub central_position_gate_passed: bool,
    pub bilateral_gate_passed: bool,
    pub outer_margin_gate_passed: bool,
    pub gutter_gate_passed: bool,
    pub independent_gutter_gate_passed: bool,
    pub aspect_support_gate_passed: bool,
    pub evidence_agreement_gate_passed: bool,
    pub outer_margin_recovery: bool,
    pub outer_margin_weak_edge: Option<OuterMarginSide>,
    pub sparse_spread_recovered: bool,
    pub abstained: bool,
}

/// Physical fold observed on the sheet even when an operator places the
/// divider elsewhere. Kept separate from `diagnostics.fold_band` (which
/// belongs to `cutter_x` and shapes leaf edges) so moving the divider never
/// truncates a leaf at the automatic fold while source cleanup still knows
/// where the spine lies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PhysicalFold {
    pub cutter_x: f64,
    pub fold_band: FoldBand,
}

#[derive(Clone, Debug)]
pub struct SplitResult {
    pub classification: LayoutClassification,
    pub confidence: f64,
    /// Where the right leaf begins, and the only leaf edge that survives the
    /// analyze-to-clean handoff.
    pub cutter_x: Option<f64>,
    pub pages: Vec<Polygon>,
    pub split_seam: Option<SplitSeamPolyline>,
    pub diagnostics: SplitDiagnostics,
    pub reconciliation: ReconciliationMetadata,
    pub decision_basis: LayoutDecisionBasis,
    pub cohort_conflict: Option<CohortConflict>,
    /// On a whole-sheet fallback only: the one leaf that holds content when a
    /// clean cut was verified and the other leaf is empty paper.
    pub suggested_keep_half: Option<KeepHalfSuggestion>,
    /// Physical fold observed behind an explicit divider override.
    pub(crate) physical_fold: Option<PhysicalFold>,
}

impl SplitResult {
    /// Re-measure a split against the full-resolution raw source. This keeps
    /// the conservative shadow test at the same physical cap even when layout
    /// illumination has flattened the fold ramp at analysis resolution.
    pub(crate) fn remeasure_gutter_band_from_source(
        &mut self,
        gray: &GrayImage,
        output_width: usize,
        output_height: usize,
    ) {
        let band = self
            .cutter_x
            .filter(|&cutter| {
                self.classification == LayoutClassification::TwoPageSpread
                    && self.decision_basis != LayoutDecisionBasis::CohortReconciled
                    && self.diagnostics.fold_band.needs_raw_remeasurement(cutter)
            })
            .and_then(|cutter| gutter_shadow_band(gray, cutter));
        if let Some((left, right)) = band {
            self.diagnostics.fold_band = FoldBand::measured(left, right);
            self.pages = match self.cutter_x {
                Some(cutter) => leaf_polygons(
                    output_width,
                    output_height,
                    cutter,
                    self.diagnostics.fold_band,
                ),
                None => vec![page_polygon(0.0, output_width as f64, output_height)],
            };
        }
        if let Some(physical) = &mut self.physical_fold {
            if physical
                .fold_band
                .needs_raw_remeasurement(physical.cutter_x)
            {
                if let Some((left, right)) = gutter_shadow_band(gray, physical.cutter_x) {
                    physical.fold_band = FoldBand::measured(left, right);
                }
            }
        }
    }

    pub(crate) fn apply_document_prior(
        &mut self,
        width: usize,
        height: usize,
        prior: DocumentPrior,
    ) {
        // A spread this pass admitted only through the prior's corridor was
        // a whole-sheet fallback on its own evidence; record it that way.
        let cohort_cut = self.decision_basis == LayoutDecisionBasis::CohortReconciled
            && self.classification == LayoutClassification::TwoPageSpread;
        let decision = reconcile_layout_decision(
            self.classification,
            self.confidence,
            self.cutter_x,
            self.decision_basis != LayoutDecisionBasis::AbstentionFallback,
            width,
            height,
            prior,
            MANIFEST_RECONCILIATION_POLICY.minimum_confidence,
        );
        let previous_cutter = self.cutter_x;
        self.classification = decision.classification;
        self.confidence = decision.confidence;
        self.cutter_x = decision.cutter_x;
        self.reconciliation = decision.reconciliation;
        self.decision_basis = reconciled_decision_basis(self.decision_basis, &decision, prior);
        if self.decision_basis != LayoutDecisionBasis::AbstentionFallback {
            self.suggested_keep_half = None;
        }
        if cohort_cut {
            self.reconciliation.tier1_verdict = LayoutClassification::SingleUncutPage;
            self.reconciliation.reconciled = true;
        }
        self.diagnostics.evidence_product = decision.confidence;
        // A shadow measured for one cutter says nothing about a different one,
        // and a prior-forced split never observed a fold shadow at all. Carry
        // both sides as one evidence decision so a prior cannot leave an
        // asymmetric band behind.
        if decision.cutter_x != previous_cutter {
            self.diagnostics.fold_band =
                FoldBand::unmeasured(FoldBandUnmeasuredReason::CutterInvalidated);
        }
        self.pages = match decision.cutter_x {
            Some(cutter) => leaf_polygons(width, height, cutter, self.diagnostics.fold_band),
            None => vec![page_polygon(0.0, width as f64, height)],
        };
        if decision.classification != LayoutClassification::TwoPageSpread {
            self.split_seam = None;
        }
    }

    /// Replays a pinned certified split's sealed leaf boundaries instead of
    /// remeasuring the raw band.
    pub(crate) fn seal_leaf_boundaries(
        &mut self,
        left_end: f64,
        right_start: f64,
        width: usize,
        height: usize,
    ) {
        let Some(cutter) = self.cutter_x else {
            return;
        };
        self.diagnostics.fold_band = if left_end < cutter - 0.5 || right_start > cutter + 0.5 {
            FoldBand::measured(left_end.min(cutter), right_start.max(cutter))
        } else {
            FoldBand::unmeasured(FoldBandUnmeasuredReason::CutterInvalidated)
        };
        self.pages = leaf_polygons(width, height, cutter, self.diagnostics.fold_band);
    }

    /// Both leaves meet at the cut: the fold strip beside it is not clean.
    pub(crate) fn collapse_fold_band(&mut self, width: usize, height: usize) {
        let Some(cutter) = self.cutter_x else {
            return;
        };
        self.diagnostics.fold_band =
            FoldBand::unmeasured(FoldBandUnmeasuredReason::CutterInvalidated);
        self.pages = leaf_polygons(width, height, cutter, self.diagnostics.fold_band);
    }

    /// Moves an unsafe automatic cut to its certified column. The band and
    /// the curved seam were measured about the old column, so neither
    /// survives; the decision line moves with the cut.
    pub(crate) fn move_to_certified_cut(
        &mut self,
        cutter: f64,
        analysis_cutter: f64,
        width: usize,
        height: usize,
    ) {
        self.cutter_x = Some(cutter);
        self.diagnostics.decision_x = analysis_cutter;
        self.diagnostics.fold_band =
            FoldBand::unmeasured(FoldBandUnmeasuredReason::CutterInvalidated);
        self.split_seam = None;
        self.pages = leaf_polygons(width, height, cutter, self.diagnostics.fold_band);
    }

    /// No cut certifies for a kept half: the middle of the sheet, as before any measuring.
    pub(crate) fn fallback_keep_half_to_middle(&mut self, width: usize, height: usize) {
        let mut fallback = split_at(
            width,
            height,
            width as f64 * 0.5,
            FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence),
            LayoutClassification::PageWithOffcut,
            1.0,
            SplitDiagnostics::default(),
        );
        fallback.decision_basis = LayoutDecisionBasis::ExplicitOverride;
        *self = fallback;
    }

    /// No automatic cut certifies: the sheet stays whole and unresolved, and a
    /// page in a spread cohort names the conflict.
    pub(crate) fn withdraw_uncertified_cut(
        &mut self,
        width: usize,
        height: usize,
        prior: Option<DocumentPrior>,
    ) {
        let confidence = self.confidence.min(ABSTENTION_MAX_CONFIDENCE);
        self.classification = LayoutClassification::SingleUncutPage;
        self.confidence = confidence;
        self.cutter_x = None;
        self.split_seam = None;
        self.diagnostics.abstained = true;
        self.diagnostics.evidence_product = confidence;
        self.diagnostics.fold_band = FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable);
        self.reconciliation.tier1_verdict = LayoutClassification::SingleUncutPage;
        self.decision_basis = LayoutDecisionBasis::AbstentionFallback;
        self.suggested_keep_half = None;
        self.cohort_conflict = prior
            .and_then(|prior| prior.cutter_corridor)
            .map(|corridor| CohortConflict {
                expected_classification: CohortExpectedLayout::Spread,
                support_count: corridor.anchor_count,
                considered_count: corridor.considered_count,
                reason: CohortConflictReason::NoSafeCutter,
                verified_safe_cutter_ratio: None,
            });
        self.pages = vec![page_polygon(0.0, width as f64, height)];
    }

    pub(crate) fn has_empty_offcut_evidence(&self) -> bool {
        self.diagnostics.offcut_empty_score >= EMPTY_OFFCUT_SCORE
    }

    /// A lossy analysis level may still prove a spread from independent bilateral
    /// evidence, but it must not authorize destructive edge removal. Preserve
    /// the analysis diagnostics while converting that uncertain offcut to the
    /// classifier's normal fail-closed single-page result.
    pub(crate) fn abstain_from_resolution_limited_offcut(&mut self) {
        if self.classification != LayoutClassification::PageWithOffcut {
            return;
        }
        // A reduced raster is still authoritative when it resolved a strong
        // vertical boundary and independently proved that the narrow side is
        // not a peer page. This is the stable case the 150-DPI analysis level
        // was built to preserve; abstention remains mandatory for incomplete
        // or contradictory offcut evidence.
        if self.diagnostics.offcut_boundary_score >= 0.80
            && self.has_empty_offcut_evidence()
            && self.diagnostics.offcut_width_score > 0.0
            && self.diagnostics.offcut_no_text_rows_score >= 0.90
        {
            return;
        }
        self.withdraw_offcut();
    }

    /// Preserve both sides of a proposed offcut as one uncut sheet.
    pub(crate) fn withdraw_offcut(&mut self) {
        self.diagnostics.abstained = true;
        self.diagnostics.alternative_product = self.diagnostics.evidence_product;
        self.confidence = single_confidence(&self.diagnostics);
        self.diagnostics.evidence_product = self.confidence;
        self.classification = LayoutClassification::SingleUncutPage;
        self.reconciliation.tier1_verdict = LayoutClassification::SingleUncutPage;
        self.decision_basis = LayoutDecisionBasis::AbstentionFallback;
        self.cutter_x = None;
        self.diagnostics.fold_band = FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable);
        let width = self
            .pages
            .iter()
            .flat_map(|page| page.points.iter())
            .map(|point| point.x)
            .fold(0.0, f64::max);
        let height = self
            .pages
            .iter()
            .flat_map(|page| page.points.iter())
            .map(|point| point.y)
            .fold(0.0, f64::max);
        self.pages = vec![page_polygon(0.0, width, height.ceil() as usize)];
        self.split_seam = None;
    }
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    x: f64,
    score: f64,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct FoldCandidate {
    x: f64,
    slope: f64,
    score: f64,
    vertical_coverage: f64,
    left_deskew_angle_degrees: f64,
    right_deskew_angle_degrees: f64,
    left_deskew_confidence: f64,
    right_deskew_confidence: f64,
    joint_deskew_score: f64,
}

/// Column statistics the gutter band reads: `bright` and `dark` are the
/// luminance quantiles that separate a uniformly shadowed column from one that
/// carries ink over visible paper.
#[derive(Clone, Copy, Debug, Default)]
struct ColumnProfile {
    mean: f64,
    bright: f64,
    dark: f64,
}

#[derive(Clone, Copy, Debug, Default)]
struct SoftGutterCandidate {
    x: f64,
    score: f64,
    vertical_coverage: f64,
    continuity: f64,
    mean_depression: f64,
}

struct AnalysisImage<'a> {
    gray: Cow<'a, GrayImage>,
    binary: BinaryImage,
    /// The analysis level before deskew, kept only when deskew rotated it.
    /// Every emitted cutter is a straight column on this raster.
    unrotated_binary: Option<BinaryImage>,
    cleaned: BinaryImage,
    dpi: f64,
    deskew_angle_degrees: f64,
    deskew_confidence: f64,
    // The full-image angle-x Hough voting pass costs far more than any
    // window readout, and up to three fold searches read the same votes
    // (global candidate, whitespace-local candidate, offcut candidate).
    fold_votes: OnceLock<FoldVotes>,
}

impl AnalysisImage<'_> {
    fn fold_votes(&self) -> &FoldVotes {
        self.fold_votes.get_or_init(|| build_fold_votes(&self.gray))
    }

    /// Protected content on the raster a cutter actually cuts. A cut found
    /// on the deskewed plane is a slanted line there once it is emitted as a
    /// source column, so cuts are verified on the unrotated level.
    fn source_gutter(&self, prior: Option<DocumentPrior>) -> GutterProfile {
        let measure = if prior.is_some_and(|prior| prior.cutter_corridor.is_some()) {
            GutterProfile::measure_without_frame
        } else {
            GutterProfile::measure
        };
        measure(
            self.unrotated_binary.as_ref().unwrap_or(&self.binary),
            self.dpi,
        )
    }
}

struct FoldVotes {
    accumulator: Vec<u64>,
    slopes: Vec<f64>,
}

pub fn detect_split(
    gray: &GrayImage,
    dpi: f64,
    mode: LayoutMode,
    manual_split_x: Option<f64>,
) -> SplitResult {
    detect_split_impl(
        gray,
        None,
        dpi,
        mode,
        manual_split_x,
        false,
        None,
        None,
        false,
        true,
    )
}

/// `facing_pair` says the source PDF declares this page as two of the
/// document's own pages side by side (see `CleanupOptions::facing_pair_geometry`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn detect_split_at_analysis_level_with_threshold(
    gray: &GrayImage,
    dpi: f64,
    mode: LayoutMode,
    manual_split_x: Option<f64>,
    threshold: u8,
    document_prior: Option<DocumentPrior>,
    facing_pair: bool,
) -> SplitResult {
    detect_split_impl(
        gray,
        None,
        dpi,
        mode,
        manual_split_x,
        true,
        Some(threshold),
        document_prior,
        facing_pair,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn detect_split_at_analysis_level_with_raw(
    gray: &GrayImage,
    raw_gray: &GrayImage,
    dpi: f64,
    mode: LayoutMode,
    manual_split_x: Option<f64>,
    threshold: u8,
    document_prior: Option<DocumentPrior>,
    facing_pair: bool,
    observe_physical_fold: bool,
) -> SplitResult {
    detect_split_impl(
        gray,
        Some(raw_gray),
        dpi,
        mode,
        manual_split_x,
        true,
        Some(threshold),
        document_prior,
        facing_pair,
        observe_physical_fold,
    )
}

#[allow(clippy::too_many_arguments)]
fn detect_split_impl(
    gray: &GrayImage,
    raw_gray: Option<&GrayImage>,
    dpi: f64,
    mode: LayoutMode,
    manual_split_x: Option<f64>,
    already_bounded: bool,
    threshold: Option<u8>,
    document_prior: Option<DocumentPrior>,
    facing_pair: bool,
    observe_physical_fold: bool,
) -> SplitResult {
    // A cutter needs at least one pixel on each side; a narrower raster has
    // no legal cutter position, and the clamp below would panic on min > max.
    if gray.width() < 2 {
        return single(
            gray.width(),
            gray.height(),
            1.0,
            SplitDiagnostics::default(),
        );
    }
    if let Some(cutter) = manual_split_x {
        // A manually positioned cutter in Auto mode is an explicit spread
        // decision. Treating Auto as single here discarded the two halves on
        // the next preview and made the cutter disappear from the editor.
        let classification = if matches!(mode, LayoutMode::Auto) {
            LayoutClassification::TwoPageSpread
        } else {
            mode_classification(mode)
        };
        let cutter = cutter.clamp(1.0, gray.width().saturating_sub(1) as f64);
        // The shadow does not travel with the cutter, so re-measure it here on
        // the pixels this pass actually has. The cutter is taken as given, so
        // nothing anchored to either leaf shifts under it.
        let gutter_band = matches!(classification, LayoutClassification::TwoPageSpread)
            .then(|| gutter_shadow_band(gray, cutter))
            .flatten();
        let fold_band = if matches!(classification, LayoutClassification::TwoPageSpread) {
            gutter_band.map_or_else(
                || FoldBand::unmeasured(FoldBandUnmeasuredReason::MeasurementUnavailable),
                |(left, right)| FoldBand::measured(left, right),
            )
        } else {
            FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable)
        };
        // Observe the sheet's physical fold separately from the operator's cut.
        // Leaf edges still follow `cutter` and its cut-local `fold_band`, while
        // `diagnostics` and `physical_fold` keep the spine facts for cleanup.
        let (diagnostics, physical_fold) = if observe_physical_fold
            && matches!(
                mode,
                LayoutMode::Auto
                    | LayoutMode::TwoPage
                    | LayoutMode::KeepLeft
                    | LayoutMode::KeepRight
            ) {
            let observed = detect_split_impl(
                gray,
                raw_gray,
                dpi,
                LayoutMode::Auto,
                None,
                already_bounded,
                threshold,
                document_prior,
                facing_pair,
                false,
            );
            if observed.classification == LayoutClassification::TwoPageSpread {
                let physical_fold = observed.cutter_x.map(|observed_cutter| PhysicalFold {
                    cutter_x: observed_cutter,
                    fold_band: observed.diagnostics.fold_band,
                });
                (observed.diagnostics, physical_fold)
            } else {
                (SplitDiagnostics::default(), None)
            }
        } else {
            (SplitDiagnostics::default(), None)
        };
        let mut result = split_at(
            gray.width(),
            gray.height(),
            cutter,
            fold_band,
            classification,
            1.0,
            diagnostics,
        );
        result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
        result.physical_fold = physical_fold;
        return result;
    }
    let forced_two_page = matches!(mode, LayoutMode::TwoPage);
    let keep_half = matches!(mode, LayoutMode::KeepLeft | LayoutMode::KeepRight);
    if !matches!(
        mode,
        LayoutMode::Auto | LayoutMode::TwoPage | LayoutMode::KeepLeft | LayoutMode::KeepRight
    ) {
        let mut result = if matches!(mode, LayoutMode::Single) {
            single(
                gray.width(),
                gray.height(),
                1.0,
                SplitDiagnostics::default(),
            )
        } else {
            split_at(
                gray.width(),
                gray.height(),
                gray.width() as f64 * 0.5,
                FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence),
                mode_classification(mode),
                1.0,
                SplitDiagnostics::default(),
            )
        };
        result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
        return result;
    }

    let keep_half_result =
        |cutter: f64, fold_band: FoldBand, diagnostics: SplitDiagnostics| -> SplitResult {
            let mut result = split_at(
                gray.width(),
                gray.height(),
                cutter,
                fold_band,
                LayoutClassification::PageWithOffcut,
                1.0,
                diagnostics,
            );
            result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
            result
        };

    let analysis = prepare_analysis(gray, dpi, already_bounded, threshold);
    if facing_pair {
        if let Some(mut result) = facing_pair_decision(gray, &analysis) {
            if keep_half {
                let cutter = result.cutter_x.unwrap_or(gray.width() as f64 * 0.5);
                return keep_half_result(cutter, result.diagnostics.fold_band, result.diagnostics);
            }
            if forced_two_page {
                result.confidence = 1.0;
                result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
            }
            return result;
        }
    }
    let sheet_prior = if keep_half { None } else { document_prior };
    let prior_ratio = candidate_prior_ratio(sheet_prior);
    let aspect_ratio = analysis.gray.width() as f64 / analysis.gray.height().max(1) as f64;
    let spine_gray: Cow<'_, GrayImage> = match raw_gray.filter(|raw| {
        raw.width() == analysis.gray.width() && raw.height() == analysis.gray.height()
    }) {
        Some(raw) if analysis.deskew_angle_degrees.abs() > 0.05 => {
            Cow::Owned(rotate_gray(raw, -analysis.deskew_angle_degrees))
        }
        Some(raw) => Cow::Borrowed(raw),
        None => Cow::Borrowed(&analysis.gray),
    };
    let bed_footprint = (aspect_ratio >= 1.0)
        .then(|| detect_outer_scanner_bed_footprint(&spine_gray))
        .flatten();
    let whitespace = whitespace_candidate(&analysis.cleaned, true, prior_ratio);
    let offcut_whitespace = whitespace_candidate(&analysis.cleaned, false, None);
    let fold = (aspect_ratio >= 1.0)
        .then(|| {
            fold_line_candidate_in_footprint(
                &analysis.gray,
                analysis.fold_votes(),
                prior_ratio,
                bed_footprint,
            )
        })
        .flatten();
    let physical_spine = (aspect_ratio >= 1.0)
        .then(|| {
            physical_spine_candidate(&spine_gray, &analysis.cleaned, prior_ratio, bed_footprint)
        })
        .flatten();
    let mut diagnostics = SplitDiagnostics {
        analysis_dpi: analysis.dpi,
        deskew_angle_degrees: analysis.deskew_angle_degrees,
        deskew_confidence: analysis.deskew_confidence,
        fold_score: fold.map_or(0.0, |candidate| candidate.score),
        fold_x: fold.map_or(0.0, |candidate| candidate.x),
        aspect_ratio,
        aspect_spread_score: ramp(aspect_ratio, 1.15, 1.40),
        aspect_single_score: ramp(1.15 - aspect_ratio, 0.0, 0.35),
        ..SplitDiagnostics::default()
    };

    if aspect_ratio >= 1.0 {
        if let Some(mut result) = spread_decision(
            gray,
            &analysis,
            &spine_gray,
            whitespace,
            fold,
            physical_spine,
            bed_footprint,
            sheet_prior,
            &mut diagnostics,
        ) {
            if keep_half {
                let cutter = result.cutter_x.unwrap_or(gray.width() as f64 * 0.5);
                return keep_half_result(cutter, result.diagnostics.fold_band, result.diagnostics);
            }
            if forced_two_page {
                result.confidence = 1.0;
                result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
            }
            return result;
        }
    }
    if keep_half {
        return keep_half_result(
            gray.width() as f64 * 0.5,
            FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence),
            SplitDiagnostics::default(),
        );
    }
    if forced_two_page {
        return forced_two_page::forced_two_page_fallback(
            gray,
            &analysis,
            prior_ratio,
            physical_spine,
            &mut diagnostics,
        );
    }
    if let Some(result) = offcut_decision(
        gray,
        &analysis,
        &spine_gray,
        offcut_whitespace,
        physical_spine,
        &mut diagnostics,
    ) {
        return result;
    }

    diagnostics.abstained = whitespace.is_some() || offcut_whitespace.is_some() || fold.is_some();
    let confidence = single_confidence(&diagnostics);
    diagnostics.alternative_product = diagnostics.evidence_product;
    // Portrait geometry is itself single-page evidence. A landscape sheet is
    // proven single only by content across its middle: an unobserved spread
    // cue, after an early exit or a prior-restricted search, is unknown.
    if aspect_ratio >= 1.0 {
        let spread_prior = document_prior.filter(|prior| {
            prior.validate().is_ok() && prior.dominant_layout == LayoutClassification::TwoPageSpread
        });
        let gutter = analysis.source_gutter(spread_prior);
        if let Some(prior) = spread_prior {
            return resolve_against_spread_prior(
                gray,
                &analysis,
                &gutter,
                prior,
                confidence,
                diagnostics,
            );
        }
        let width = gutter.width() as f64;
        match gutter.probe(
            OPEN_GUTTER_BAND.0 * width,
            OPEN_GUTTER_BAND.1 * width,
            0.5 * width,
        ) {
            GutterProbe::Cut { keep_half, .. } => {
                let mut result = abstaining_single(gray, confidence, diagnostics);
                result.suggested_keep_half = keep_half;
                return result;
            }
            // Content in the way of every cut that does not fill the
            // corridor proves nothing either way: the sheet stays whole,
            // unresolved.
            GutterProbe::Blocked { .. } => return abstaining_single(gray, confidence, diagnostics),
            GutterProbe::Crossing => {}
        }
    }
    diagnostics.evidence_product = confidence;
    single(gray.width(), gray.height(), confidence, diagnostics)
}

fn prepare_analysis(
    gray: &GrayImage,
    dpi: f64,
    already_bounded: bool,
    threshold: Option<u8>,
) -> AnalysisImage<'_> {
    let (working, analysis_dpi) = if already_bounded {
        (Cow::Borrowed(gray), dpi)
    } else {
        let level = build_analysis_level(gray, dpi, SPLIT_ANALYSIS_DPI);
        (Cow::Owned(level.image), level.effective_dpi)
    };
    // Portrait sheets are overwhelmingly single-page candidates in this policy,
    // and the fold search already tolerates small line slopes. Reserve the
    // comparatively expensive global deskew pass for spread-shaped geometry.
    let should_deskew = working.width() as f64 / working.height().max(1) as f64 >= 1.15;
    let deskew = should_deskew.then(|| detect_skew(&working, analysis_dpi));
    let (deskewed, unrotated) = if deskew.is_some_and(|result| result.accepted) {
        let rotated = rotate_gray(&working, -deskew.map_or(0.0, |result| result.angle_degrees));
        (Cow::Owned(rotated), Some(working))
    } else {
        (working, None)
    };
    let threshold = if deskew.is_some_and(|result| result.accepted) {
        otsu_threshold(&deskewed)
    } else {
        threshold.unwrap_or_else(|| otsu_threshold(&deskewed))
    };
    let binary = threshold_global(&deskewed, threshold);
    let unrotated_binary = unrotated.map(|source| threshold_global(&source, threshold));
    let cleaned = shadow_cleaned_binary(&binary, analysis_dpi);
    AnalysisImage {
        gray: deskewed,
        binary,
        unrotated_binary,
        cleaned,
        dpi: analysis_dpi,
        deskew_angle_degrees: deskew.map_or(0.0, |result| result.angle_degrees),
        deskew_confidence: deskew.map_or(0.0, |result| result.confidence),
        fold_votes: OnceLock::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn spread_decision(
    original: &GrayImage,
    analysis: &AnalysisImage<'_>,
    spine_gray: &GrayImage,
    whitespace: Option<Candidate>,
    fold: Option<FoldCandidate>,
    physical_spine: Option<SoftGutterCandidate>,
    bed_footprint: Option<(usize, usize)>,
    document_prior: Option<DocumentPrior>,
    diagnostics: &mut SplitDiagnostics,
) -> Option<SplitResult> {
    let strong_physical_spine = physical_spine.filter(|spine| {
        spine.score >= 0.35
            && spine.mean_depression >= 8.0
            && spine.vertical_coverage >= 0.72
            && spine.continuity >= 0.45
    });
    let central_whitespace = whitespace.filter(|candidate| {
        let position = candidate.x / analysis.gray.width().max(1) as f64;
        (0.28..=0.72).contains(&position)
    });
    let whitespace = match (central_whitespace, strong_physical_spine) {
        (Some(candidate), _) => candidate,
        (None, Some(spine)) => {
            let half = (analysis.gray.width() as f64 * 0.015).round().max(4.0) as usize;
            let center = clamp_cutter(analysis.gray.width(), spine.x);
            Candidate {
                x: spine.x,
                score: spine.score.clamp(0.45, 0.85),
                start: center.saturating_sub(half),
                end: (center + half + 1).min(analysis.gray.width()),
            }
        }
        (None, None) => {
            if let Some(candidate) = whitespace {
                diagnostics.whitespace_score = candidate.score;
                diagnostics.whitespace_x = candidate.x;
                diagnostics.whitespace_gate_passed = candidate.score >= 0.20;
                diagnostics.central_position_gate_passed = false;
                diagnostics.abstained = true;
            }
            return None;
        }
    };
    diagnostics.whitespace_score = whitespace.score;
    diagnostics.whitespace_x = whitespace.x;
    diagnostics.whitespace_gate_passed = whitespace.score >= 0.20;
    let position = whitespace.x / analysis.gray.width().max(1) as f64;
    diagnostics.central_position_gate_passed = (0.28..=0.72).contains(&position);
    if !diagnostics.central_position_gate_passed {
        diagnostics.abstained = true;
        return None;
    }

    let local_fold = fold_candidate_near_whitespace(
        &analysis.gray,
        analysis.fold_votes(),
        &analysis.cleaned,
        whitespace,
    );
    let agrees = fold.is_some_and(|candidate| {
        let distance = (candidate.x - whitespace.x).abs() / analysis.gray.width().max(1) as f64;
        distance <= MAX_EVIDENCE_DISAGREEMENT
    });
    let agreed_global = fold.filter(|_| agrees);
    let selected_fold = match (local_fold, agreed_global) {
        (Some(local), Some(global)) if global.score > local.score => Some(global),
        (Some(local), _) => Some(local),
        (None, global) => global,
    };
    let mut fold_score = selected_fold.map_or(0.0, |candidate| candidate.score);
    let fold_x = selected_fold.map_or(whitespace.x, |candidate| candidate.x);
    let fold_darkness = gutter_darkness_score(&analysis.gray, fold_x);
    let (shadow_x, shadow_score) = darkest_gutter_position(&analysis.gray, whitespace);
    let soft_gutter = soft_gutter_candidate(&analysis.gray, whitespace);
    let sparse_gutter = sparse_gutter_candidate(&analysis.gray, whitespace);
    let (line_decision_x, mut gutter_darkness) = if shadow_score > fold_darkness {
        (shadow_x, shadow_score)
    } else {
        (fold_x, fold_darkness)
    };
    let decision_x = soft_gutter
        .filter(|candidate| {
            candidate.score > gutter_darkness.max(fold_score)
                || (gutter_darkness < 0.10 && candidate.score >= 0.35)
        })
        .map_or(line_decision_x, |candidate| candidate.x);
    let column_edge = column_edge::evaluate_column_edge(
        &analysis.gray,
        spine_gray,
        &analysis.binary,
        whitespace,
        decision_x,
        soft_gutter,
        fold,
        agrees,
        position,
    );
    let (mut decision_x, mut decision_slope) = if column_edge.rejected {
        if column_edge.disagreeing {
            fold_score = 0.0;
        }
        (column_edge.fallback_x, 0.0)
    } else {
        (
            decision_x,
            selected_fold.map_or(0.0, |candidate| candidate.slope),
        )
    };
    let soft_gutter = (!column_edge.rejected).then_some(soft_gutter).flatten();
    let mut soft_gutter_score = soft_gutter.map_or(0.0, |candidate| candidate.score);
    let mut agreement_score = if fold.is_some() && !agrees { 0.65 } else { 1.0 };
    let mut spine_anchored = false;
    // When a broad, vertically continuous physical book spine exists in the
    // admissible central band and the whitespace/edge path either missed it
    // (darkness < 0.15) or landed on a zero-darkness vertical rule, anchor the
    // cut on the physical spine valley instead of letting a printed rule win.
    if let Some(spine) = strong_physical_spine {
        let current_spine_darkness = gutter_darkness_score(&analysis.gray, decision_x)
            .max(gutter_darkness_score(spine_gray, decision_x));
        let candidate_spine_darkness = gutter_darkness_score(&analysis.gray, spine.x)
            .max(gutter_darkness_score(spine_gray, spine.x));
        let spine_much_stronger = spine.score >= soft_gutter_score + 0.15
            && candidate_spine_darkness > current_spine_darkness + 0.15;
        if (gutter_darkness < 0.15 && current_spine_darkness < 0.15) || spine_much_stronger {
            decision_x = spine.x;
            decision_slope = 0.0;
            gutter_darkness = candidate_spine_darkness;
            soft_gutter_score = spine.score;
            agreement_score = 1.0;
            spine_anchored = true;
        }
    }
    let effective_soft_gutter = if spine_anchored {
        strong_physical_spine.or(soft_gutter)
    } else {
        soft_gutter
    };
    let gutter_score = gutter_darkness.max(fold_score).max(soft_gutter_score) * agreement_score;
    let folded_sheet_balance = folded_sheet_balance(effective_soft_gutter, gutter_darkness);
    let bilateral = bilateral_page_score_in_footprint(
        &analysis.cleaned,
        &analysis.gray,
        decision_x,
        folded_sheet_balance,
        bed_footprint,
    );
    let outer_margins = outer_margin_scores(&analysis.cleaned, &analysis.binary, decision_x);
    let (mut confidence, independent_spread_cues) = spread_confidence(
        whitespace.score,
        bilateral.score,
        outer_margins.bilateral(),
        fold_score,
        soft_gutter_score,
        diagnostics.aspect_spread_score,
    );

    diagnostics.fold_x = selected_fold.map_or(diagnostics.fold_x, |candidate| candidate.x);
    diagnostics.fold_score = fold_score;
    diagnostics.decision_x = decision_x;
    diagnostics.cutter_slope = decision_slope;
    if let Some(candidate) = selected_fold {
        diagnostics.left_deskew_angle_degrees = candidate.left_deskew_angle_degrees;
        diagnostics.right_deskew_angle_degrees = candidate.right_deskew_angle_degrees;
        diagnostics.left_deskew_confidence = candidate.left_deskew_confidence;
        diagnostics.right_deskew_confidence = candidate.right_deskew_confidence;
    }
    diagnostics.bilateral_score = bilateral.score;
    diagnostics.left_page_score = bilateral.left.page_score;
    diagnostics.right_page_score = bilateral.right.page_score;
    diagnostics.left_content_score = bilateral.left.content_score;
    diagnostics.right_content_score = bilateral.right.content_score;
    diagnostics.left_surface_score = bilateral.left.surface_score;
    diagnostics.right_surface_score = bilateral.right.surface_score;
    diagnostics.left_ink_pixels = bilateral.left.ink;
    diagnostics.right_ink_pixels = bilateral.right.ink;
    diagnostics.left_outer_margin_score = outer_margins.left;
    diagnostics.right_outer_margin_score = outer_margins.right;
    diagnostics.outer_margin_score = outer_margins.bilateral();
    diagnostics.gutter_darkness_score = gutter_darkness;
    diagnostics.soft_gutter_score = soft_gutter_score;
    diagnostics.soft_gutter_coverage =
        effective_soft_gutter.map_or(0.0, |candidate| candidate.vertical_coverage);
    diagnostics.soft_gutter_continuity =
        effective_soft_gutter.map_or(0.0, |candidate| candidate.continuity);
    diagnostics.soft_gutter_mean_depression =
        effective_soft_gutter.map_or(0.0, |candidate| candidate.mean_depression);
    diagnostics.sparse_gutter_score = sparse_gutter.map_or(0.0, |candidate| candidate.score);
    diagnostics.sparse_gutter_coverage =
        sparse_gutter.map_or(0.0, |candidate| candidate.vertical_coverage);
    diagnostics.sparse_gutter_continuity =
        sparse_gutter.map_or(0.0, |candidate| candidate.continuity);
    diagnostics.sparse_gutter_mean_depression =
        sparse_gutter.map_or(0.0, |candidate| candidate.mean_depression);
    diagnostics.gutter_score = gutter_score;
    diagnostics.agreement_score = agreement_score;
    diagnostics.independent_spread_cues = independent_spread_cues;

    diagnostics.bilateral_gate_passed = bilateral.score >= 0.08;
    diagnostics.outer_margin_gate_passed = outer_margins.bilateral() >= OUTER_MARGIN_STANDARD_FLOOR;
    diagnostics.gutter_gate_passed = gutter_score >= 0.25;
    diagnostics.independent_gutter_gate_passed =
        fold_score >= 0.25 || soft_gutter_score >= 0.25 || gutter_darkness >= 0.25;
    diagnostics.aspect_support_gate_passed =
        fold_score >= 0.25 || gutter_darkness >= 0.25 || diagnostics.aspect_spread_score >= 0.15;
    diagnostics.evidence_agreement_gate_passed = spine_anchored
        || fold.is_none()
        || agrees
        || (!column_edge.disagreeing && local_fold.is_some())
        || gutter_darkness.max(soft_gutter_score) >= 0.25;

    // The bilateral minimum remains the normal policy. Recovery is local and
    // one-sided only. It needs real page surfaces on both leaves, a strong
    // body score on both leaves, a saturated gutter, matching fold evidence,
    // spread-shaped geometry, and enough width on each side to rule out an
    // outer offcut. A cohort prior is intentionally absent from this gate.
    let recovery_edge = outer_margin_recovery_edge(
        outer_margins,
        bilateral,
        decision_x,
        analysis.gray.width(),
        gutter_score,
        fold_score,
        soft_gutter_score,
        gutter_darkness,
        agreement_score,
        diagnostics.aspect_spread_score,
        diagnostics.whitespace_gate_passed,
        diagnostics.central_position_gate_passed,
        diagnostics.evidence_agreement_gate_passed,
    );
    if let Some(weak_edge) = recovery_edge {
        diagnostics.outer_margin_recovery = true;
        diagnostics.outer_margin_weak_edge = Some(weak_edge);
        let (recovered_confidence, recovered_independent_spread_cues) = spread_confidence(
            whitespace.score,
            bilateral.score,
            outer_margins.strong_edge(weak_edge),
            fold_score,
            soft_gutter_score,
            diagnostics.aspect_spread_score,
        );
        confidence = recovered_confidence;
        diagnostics.independent_spread_cues = recovered_independent_spread_cues;
    }
    diagnostics.evidence_product = diagnostics.evidence_product.max(confidence);

    let standard_spread = diagnostics.whitespace_gate_passed
        && diagnostics.bilateral_gate_passed
        && diagnostics.outer_margin_gate_passed
        && diagnostics.gutter_gate_passed
        && diagnostics.independent_gutter_gate_passed
        && diagnostics.aspect_support_gate_passed
        && diagnostics.evidence_agreement_gate_passed;

    // Sparse title and half-title pages can make the best binary whitespace
    // midpoint miss their physical gutter, even when both leaves have enough
    // ink. Recover them only when spread geometry is saturated and a faint,
    // symmetric, vertically coherent surface valley independently corroborates
    // the central gap. The local path remains deliberately strict; a strong
    // document prior may widen its position window, but can never substitute
    // for an actually observed valley or two page bodies.
    let sparse_position =
        sparse_gutter.map(|candidate| candidate.x / analysis.gray.width().max(1) as f64);
    let strong_spread_prior = document_prior.filter(|prior| {
        prior.validate().is_ok()
            && prior.dominant_layout == LayoutClassification::TwoPageSpread
            && prior.agreement_strength >= 0.80
    });
    let sparse_position_matches = sparse_position.is_some_and(|ratio| {
        strong_spread_prior.map_or_else(
            || (0.38..=0.62).contains(&ratio),
            |prior| {
                prior
                    .cutter_ratio_median
                    .is_some_and(|median| (ratio - median).abs() <= 0.10)
            },
        )
    });
    let sparse_x = sparse_gutter.map_or(decision_x, |candidate| candidate.x);
    let sparse_bilateral = bilateral_page_score(
        &analysis.cleaned,
        &analysis.gray,
        sparse_x,
        folded_sheet_balance,
    );
    let sparse_outer_margin_scores =
        outer_margin_scores(&analysis.cleaned, &analysis.binary, sparse_x);
    let sparse_outer_margins = sparse_outer_margin_scores.bilateral();
    let sparse_agreement = fold.is_none()
        || agrees
        || local_fold.is_some()
        || fold.is_some_and(|candidate| candidate.score < 0.25);
    let sparse_spread = !standard_spread
        && diagnostics.aspect_ratio >= 1.40
        && diagnostics.whitespace_gate_passed
        && sparse_position_matches
        && sparse_outer_margins >= 0.20
        && sparse_bilateral.left.page_score >= 0.01
        && sparse_bilateral.right.page_score >= 0.01
        && sparse_gutter.is_some_and(|candidate| {
            candidate.score >= 0.35
                && candidate.mean_depression >= 0.80
                && candidate.vertical_coverage >= 0.62
                && candidate.continuity >= 0.50
        })
        && sparse_agreement;

    // These are policy gates, not compensating weights. A very strong cue may
    // never make up for a missing independent cue.
    if !standard_spread && recovery_edge.is_none() && !sparse_spread {
        diagnostics.abstained = true;
        return None;
    }

    let (decision_x, confidence) = if sparse_spread {
        diagnostics.sparse_spread_recovered = true;
        diagnostics.decision_x = sparse_x;
        diagnostics.bilateral_score = sparse_bilateral.score;
        diagnostics.left_page_score = sparse_bilateral.left.page_score;
        diagnostics.right_page_score = sparse_bilateral.right.page_score;
        diagnostics.left_content_score = sparse_bilateral.left.content_score;
        diagnostics.right_content_score = sparse_bilateral.right.content_score;
        diagnostics.left_surface_score = sparse_bilateral.left.surface_score;
        diagnostics.right_surface_score = sparse_bilateral.right.surface_score;
        diagnostics.left_ink_pixels = sparse_bilateral.left.ink;
        diagnostics.right_ink_pixels = sparse_bilateral.right.ink;
        diagnostics.left_outer_margin_score = sparse_outer_margin_scores.left;
        diagnostics.right_outer_margin_score = sparse_outer_margin_scores.right;
        diagnostics.outer_margin_score = sparse_outer_margins;
        let sparse = sparse_gutter.expect("sparse spread requires a gutter candidate");
        let mean_strength = (diagnostics.aspect_spread_score
            + whitespace.score
            + sparse_outer_margins
            + sparse.score
            + sparse_bilateral
                .left
                .page_score
                .min(sparse_bilateral.right.page_score))
            / 5.0;
        let sparse_confidence = (0.52 + 0.18 * mean_strength).min(0.72);
        diagnostics.evidence_product = sparse_confidence;
        (sparse_x, sparse_confidence)
    } else {
        (decision_x, confidence)
    };

    let mut result = spread_at(original, analysis, decision_x, confidence, diagnostics);
    result.split_seam =
        refine_curved_seam(&analysis.gray, &analysis.binary, decision_x, decision_slope).map(
            |seam| seam_in_source_coordinates(seam, analysis, original.width(), original.height()),
        );
    Some(result)
}

/// A spread cut at `decision_x` on the analysis raster. The cutter itself
/// does not move: relocating it would hand the leaf on the far side material
/// the other leaf used to own. Both leaves pull back to the near edge of the
/// fold the cutter runs through.
fn spread_at(
    original: &GrayImage,
    analysis: &AnalysisImage<'_>,
    decision_x: f64,
    confidence: f64,
    diagnostics: &SplitDiagnostics,
) -> SplitResult {
    let cutter = scale_x(decision_x, analysis.gray.width(), original.width());
    let gutter_band = gutter_shadow_band(&analysis.gray, decision_x).map(|(left, right)| {
        (
            scale_x(left, analysis.gray.width(), original.width()),
            scale_x(right, analysis.gray.width(), original.width()),
        )
    });
    let fold_band = gutter_band.map_or_else(
        || fold_band_without_measurement(diagnostics),
        |(left, right)| FoldBand::measured(left, right),
    );
    split_at(
        original.width(),
        original.height(),
        cutter,
        fold_band,
        LayoutClassification::TwoPageSpread,
        confidence,
        *diagnostics,
    )
}

/// A page the PDF declares as two of its document's pages side by side is cut
/// at its exact middle, where the two pages meet, once the pixels confirm that
/// no ink crosses that line. A born-digital spread export has no fold or
/// shadow to observe, and one of its pages may be blank, so the declaration
/// stands in for the gutter and both-bodies evidence a scan must show. Ink
/// across the middle means the declaration does not describe this page (a
/// fold-out drawing, a picture printed across both pages), and the ordinary
/// observed-evidence policy decides.
fn facing_pair_decision(original: &GrayImage, analysis: &AnalysisImage<'_>) -> Option<SplitResult> {
    let cleaned = &analysis.cleaned;
    if cleaned.width() < 8 || cleaned.width() < cleaned.height() {
        return None;
    }
    let middle = cleaned.width() as f64 * 0.5;
    let reach = (cleaned.width() as f64 * 0.005).round().max(2.0);
    let left = (middle - reach) as usize;
    let right = ((middle + reach) as usize).min(cleaned.width());
    let quiet_limit = (cleaned.height() as f64 * 0.012).ceil() as usize;
    if column_counts_range(cleaned, left, right)
        .iter()
        .any(|&ink| ink > quiet_limit)
    {
        return None;
    }
    let diagnostics = SplitDiagnostics {
        analysis_dpi: analysis.dpi,
        deskew_angle_degrees: analysis.deskew_angle_degrees,
        deskew_confidence: analysis.deskew_confidence,
        decision_x: middle,
        aspect_ratio: cleaned.width() as f64 / cleaned.height().max(1) as f64,
        evidence_product: 1.0,
        ..SplitDiagnostics::default()
    };
    Some(spread_at(original, analysis, middle, 1.0, &diagnostics))
}

fn fold_band_without_measurement(diagnostics: &SplitDiagnostics) -> FoldBand {
    if diagnostics.independent_gutter_gate_passed {
        FoldBand::unquantified_evidence()
    } else {
        FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence)
    }
}

fn offcut_decision(
    original: &GrayImage,
    analysis: &AnalysisImage<'_>,
    raw_gray: &GrayImage,
    whitespace: Option<Candidate>,
    physical_spine: Option<SoftGutterCandidate>,
    diagnostics: &mut SplitDiagnostics,
) -> Option<SplitResult> {
    let edge_whitespace = whitespace.filter(|candidate| {
        let position = candidate.x / analysis.gray.width().max(1) as f64;
        !(0.28..=0.72).contains(&position)
    });
    let whitespace_fold = edge_whitespace.and_then(|candidate| {
        fold_candidate_near_whitespace(
            &analysis.gray,
            analysis.fold_votes(),
            &analysis.cleaned,
            candidate,
        )
    });
    let direct_fold =
        offcut_boundary_candidate(&analysis.gray, analysis.fold_votes(), &analysis.cleaned);
    let fold = match (whitespace_fold, direct_fold) {
        (Some(whitespace), Some(direct)) if whitespace.score >= direct.score => whitespace,
        (_, Some(direct)) => direct,
        (Some(whitespace), None) => whitespace,
        (None, None) => return None,
    };
    let position = fold.x / analysis.gray.width().max(1) as f64;
    let discarded_fraction = position.min(1.0 - position);
    if discarded_fraction >= MAX_OFFCUT_WIDTH_FRACTION || fold.vertical_coverage < 0.52 {
        return None;
    }

    if strip_is_background(raw_gray, fold.x) {
        diagnostics.abstained = true;
        return None;
    }

    let adjacent_whitespace = fold_has_adjacent_whitespace(&analysis.cleaned, fold.x);
    let whitespace_score = edge_whitespace
        .filter(|candidate| {
            (candidate.x - fold.x).abs() <= analysis.gray.width() as f64 * MAX_EVIDENCE_DISAGREEMENT
        })
        .map_or(0.0, |candidate| candidate.score)
        .max(if adjacent_whitespace { 0.85 } else { 0.0 });
    let whitespace_anchored_fold = whitespace_fold.is_some_and(|candidate| {
        (candidate.x - fold.x).abs() <= analysis.gray.width() as f64 * MAX_EVIDENCE_DISAGREEMENT
    }) || adjacent_whitespace;
    let boundary_score = fold.score * (0.7 + 0.3 * whitespace_score);
    let empty_score = smaller_side_empty_score(&analysis.cleaned, fold.x, analysis.dpi);
    let populated_score = smaller_side_sparse_score(&analysis.cleaned, fold.x);
    let discardable_score = empty_score.max(populated_score);
    let width_score = ramp(
        MAX_OFFCUT_WIDTH_FRACTION - discarded_fraction,
        0.0,
        MAX_OFFCUT_WIDTH_FRACTION - 0.10,
    );
    let no_text_rows_score = 1.0 - aligned_text_rows_score(&analysis.binary, fold.x);
    let evidence_product = boundary_score * discardable_score * width_score * no_text_rows_score;

    let gutter_band = gutter_shadow_band(&analysis.gray, fold.x);
    let decision_x = gutter_band.map_or(fold.x, |(left, right)| (left + right) * 0.5);

    diagnostics.offcut_boundary_score = boundary_score;
    diagnostics.offcut_empty_score = empty_score;
    diagnostics.offcut_populated_score = populated_score;
    diagnostics.offcut_width_score = width_score;
    diagnostics.offcut_no_text_rows_score = no_text_rows_score;

    // A landscape scan whose retained body contains an internal physical
    // two-leaf binding with printed bodies on both sides is a spread with an
    // outer edge artifact, not a single page with an offcut.
    let retained_contains_internal_spread = diagnostics.aspect_ratio >= 1.15
        && physical_spine.is_some_and(|spine| {
            let spine_strong = spine.score >= 0.25
                && spine.mean_depression >= 4.5
                && spine.vertical_coverage >= 0.65
                && spine.continuity >= 0.40;
            if !spine_strong {
                return false;
            }
            let (ret_left, ret_right) = if fold.x <= analysis.gray.width() as f64 * 0.5 {
                (
                    clamp_cutter(analysis.gray.width(), fold.x),
                    analysis.gray.width(),
                )
            } else {
                (0, clamp_cutter(analysis.gray.width(), fold.x))
            };
            let ret_width = ret_right.saturating_sub(ret_left);
            if ret_width < 16 {
                return false;
            }
            let rel = (spine.x - ret_left as f64) / ret_width as f64;
            if !(0.25..=0.75).contains(&rel) {
                return false;
            }
            let spine_col = clamp_cutter(analysis.gray.width(), spine.x);
            let left_body = side_page_score(&analysis.cleaned, &analysis.gray, ret_left, spine_col);
            let right_body =
                side_page_score(&analysis.cleaned, &analysis.gray, spine_col, ret_right);
            left_body.page_score >= 0.10 && right_body.page_score >= 0.10
        });

    if retained_contains_internal_spread
        || boundary_score < 0.45
        || (empty_score < EMPTY_OFFCUT_SCORE && populated_score < 0.80)
        || width_score <= 0.0
        || no_text_rows_score < 0.90
        || (discarded_fraction > MAX_UNANCHORED_OFFCUT_WIDTH_FRACTION && !whitespace_anchored_fold)
    {
        diagnostics.abstained = true;
        return None;
    }

    diagnostics.whitespace_score = diagnostics.whitespace_score.max(whitespace_score);
    diagnostics.whitespace_x = edge_whitespace.map_or(0.0, |candidate| candidate.x);
    diagnostics.fold_x = fold.x;
    diagnostics.decision_x = decision_x;
    diagnostics.evidence_product = diagnostics.evidence_product.max(evidence_product);

    let cutter = scale_x(decision_x, analysis.gray.width(), original.width());
    Some(split_at(
        original.width(),
        original.height(),
        cutter,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable),
        LayoutClassification::PageWithOffcut,
        evidence_product,
        *diagnostics,
    ))
}

/// Whether the strip beyond `boundary_x` is what the leaf lies on rather than
/// more paper: the same tone also shows beyond the leaf's opposite side, and
/// the leaf between them has another one. The boundary is then the leaf's own
/// edge. The test reads both sides alike, so turning the sheet cannot change it.
/// It needs the raw tones: evening out the light brings leaf and background
/// together.
fn strip_is_background(gray: &GrayImage, boundary_x: f64) -> bool {
    let width = gray.width();
    let cutter = clamp_cutter(width, boundary_x);
    let strip = cutter.min(width - cutter);
    let median = |columns: std::ops::Range<usize>| {
        let mut tones = [0usize; 256];
        for y in 0..gray.height() {
            for &tone in &gray.row(y)[columns.clone()] {
                tones[usize::from(tone)] += 1;
            }
        }
        let half = tones.iter().sum::<usize>() / 2;
        let mut seen = 0;
        tones
            .iter()
            .position(|&count| {
                seen += count;
                seen > half
            })
            .unwrap_or(0) as f64
    };
    let (left, right) = (median(0..strip), median(width - strip..width));
    let leaf = median(strip..width - strip);
    (left - right).abs() <= BACKGROUND_TONE_TOLERANCE
        && (left - leaf).abs() >= BACKGROUND_MIN_CONTRAST
        && (right - leaf).abs() >= BACKGROUND_MIN_CONTRAST
}

/// Find a physical boundary in either outer strip without requiring a white
/// gutter beside it. Populated offcuts commonly meet the retained page at a
/// dark cut or scanner seam, so a whitespace-anchored search cannot see them.
fn offcut_boundary_candidate(
    gray: &GrayImage,
    votes: &FoldVotes,
    cleaned: &BinaryImage,
) -> Option<FoldCandidate> {
    let inner = (gray.width() as f64 * MAX_OFFCUT_WIDTH_FRACTION).round() as usize;
    let outer = gray.width() / 20;
    let mut candidates = fold_line_candidates_in_range(gray, votes, outer, inner);
    candidates.extend(fold_line_candidates_in_range(
        gray,
        votes,
        gray.width().saturating_sub(inner),
        gray.width().saturating_sub(outer),
    ));
    select_fold_candidate(cleaned, candidates)
}

fn fold_has_adjacent_whitespace(cleaned: &BinaryImage, fold_x: f64) -> bool {
    let columns = column_counts(cleaned);
    let quiet_limit = (cleaned.height() as f64 * 0.012).ceil() as usize;
    let search_radius = (cleaned.width() as f64 * 0.03).ceil() as usize;
    let anchor_distance = (cleaned.width() as f64 * 0.02).ceil() as usize;
    let minimum_run = (cleaned.width() as f64 * 0.005).ceil().max(2.0) as usize;
    let fold = fold_x.round().clamp(0.0, cleaned.width() as f64) as usize;
    let left = fold.saturating_sub(search_radius);
    let right = (fold + search_radius).min(cleaned.width());
    let mut start = None;
    let anchored = |run_start: usize, run_end: usize| {
        let distance = run_start
            .saturating_sub(fold)
            .max(fold.saturating_sub(run_end));
        run_end - run_start >= minimum_run && distance <= anchor_distance
    };
    for (offset, &count) in columns[left..right].iter().enumerate() {
        let x = left + offset;
        let quiet = count <= quiet_limit;
        if quiet && start.is_none() {
            start = Some(x);
        }
        if !quiet {
            if let Some(run_start) = start.take() {
                if anchored(run_start, x) {
                    return true;
                }
            }
        }
    }
    start.is_some_and(|run_start| anchored(run_start, right))
}

fn rotate_gray(source: &GrayImage, correction_degrees: f64) -> GrayImage {
    let cx = source.width() as f64 * 0.5;
    let cy = source.height() as f64 * 0.5;
    let inverse = Affine::translation(-cx, -cy)
        .then(Affine::rotation_radians(-correction_degrees.to_radians()))
        .then(Affine::translation(cx, cy));
    let mut output = GrayImage::new(source.width(), source.height(), 255);
    for y in 0..output.height() {
        for x in 0..output.width() {
            let mapped = inverse.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            if mapped.x >= 0.0
                && mapped.y >= 0.0
                && mapped.x < source.width() as f64
                && mapped.y < source.height() as f64
            {
                output.set(
                    x,
                    y,
                    source.get(
                        mapped
                            .x
                            .floor()
                            .min(source.width().saturating_sub(1) as f64)
                            as usize,
                        mapped
                            .y
                            .floor()
                            .min(source.height().saturating_sub(1) as f64)
                            as usize,
                    ),
                );
            }
        }
    }
    output
}

fn shadow_cleaned_binary(binary: &BinaryImage, dpi: f64) -> BinaryImage {
    let shadow_radius = ((dpi / 300.0) * 60.0).round().max(12.0) as usize;
    let seed = open(
        binary,
        shadow_radius,
        ((dpi / 300.0) * 4.0).round().max(1.0) as usize,
    );
    let cleaned = binary.subtract(&reconstruct_binary(&seed, binary));
    let map = ComponentMap::from_binary(&cleaned);
    let min_area = ((dpi / 300.0).powi(2) * 3.0).round().max(2.0) as usize;
    map.retain(|component| {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let is_page_boundary = height as f64 >= cleaned.height() as f64 * 0.35
            && width as f64 <= cleaned.width() as f64 * 0.025;
        component.area >= min_area && !is_page_boundary
    })
}

fn candidate_prior_ratio(prior: Option<DocumentPrior>) -> Option<(f64, f64)> {
    // Callers must gate the prior against the full-resolution page dimensions
    // before the ratio narrows analysis-scale candidate searches.
    prior
        .filter(|prior| {
            prior.validate().is_ok()
                && prior.dominant_layout == LayoutClassification::TwoPageSpread
                && prior.agreement_strength > 0.0
        })
        .and_then(|prior| {
            prior
                .cutter_ratio_median
                .map(|ratio| (ratio, prior.agreement_strength))
        })
}

/// The band a landscape sheet without a cohort is searched for an open
/// gutter: a clean, cuttable corridor near its middle that the local spread
/// gates could not confirm or rule out.
const OPEN_GUTTER_BAND: (f64, f64) = (0.40, 0.60);
/// A whole-sheet fallback reports this at most. It looked for a spread and
/// could not decide, which is not evidence for a single page.
pub(crate) const ABSTENTION_MAX_CONFIDENCE: f64 = 0.50;
/// The local confidence of a cut admitted through the cohort corridor, before
/// the cohort's agreement is folded in by [`SplitResult::apply_document_prior`].
const COHORT_CUT_CONFIDENCE: f64 = 0.60;
/// Content filling at least this share of the corridor's columns crosses the
/// gutter decisively: the sheet is one page, whatever its cohort says.
const CROSSING_COLUMN_SHARE: f64 = 0.50;
const CROSSING_SINGLE_CONFIDENCE: f64 = 0.75;
/// How a page abstaining on its own spread evidence resolves against a spread
/// prior: a verified cut through the prior's corridor, a positive single page
/// when protected content fills that corridor, or an honest fallback that
/// names the conflict when the prior's cohort was strong enough to expect a
/// spread.
fn resolve_against_spread_prior(
    original: &GrayImage,
    analysis: &AnalysisImage<'_>,
    gutter: &GutterProfile,
    prior: DocumentPrior,
    fallback_confidence: f64,
    mut diagnostics: SplitDiagnostics,
) -> SplitResult {
    let width = gutter.width() as f64;
    let median = prior
        .cutter_ratio_median
        .expect("a validated spread prior has a cutter");
    // A prior without a corridor never passed the cohort gate. It may still
    // back a cut between two page bodies close to its median, the observed
    // valley an older reconciliation accepted, but not a one-sided sheet.
    let (low, high, expected) = prior.repair_corridor(median);
    let (low, high) = (low.max(0.28) * width, high.min(0.72) * width);
    let conflict = |reason, safe_cut: Option<f64>| {
        prior.cutter_corridor.map(|corridor| CohortConflict {
            expected_classification: CohortExpectedLayout::Spread,
            support_count: corridor.anchor_count,
            considered_count: corridor.considered_count,
            reason,
            verified_safe_cutter_ratio: safe_cut.map(|x| x / width.max(1.0)),
        })
    };
    // A prior band wholly outside the cuttable middle leaves nowhere to cut.
    if low > high {
        let mut result = abstaining_single(original, fallback_confidence, diagnostics);
        result.cohort_conflict = conflict(CohortConflictReason::NoSafeCutter, None);
        return result;
    }
    let expected = (expected * width).clamp(low, high);
    let mut suggested_keep_half = None;
    let (reason, safe_cut) = match gutter.probe(low, high, expected) {
        GutterProbe::Cut {
            x,
            left_occupied,
            right_occupied,
            keep_half,
        } => {
            let two_bodies = left_occupied && right_occupied;
            let one_sided = left_occupied != right_occupied;
            suggested_keep_half = keep_half;
            if two_bodies || (one_sided && prior.cutter_corridor.is_some()) {
                diagnostics.decision_x = x;
                diagnostics.abstained = false;
                diagnostics.evidence_product = COHORT_CUT_CONFIDENCE;
                let mut result =
                    spread_at(original, analysis, x, COHORT_CUT_CONFIDENCE, &diagnostics);
                // The shadow band was read on the deskewed plane. Whatever
                // it drops must be paper on the source raster as well, or
                // the leaves meet at the verified column alone.
                let (left_edge, right_edge) = result
                    .diagnostics
                    .fold_band
                    .edges(result.cutter_x.unwrap_or_default(), original.width());
                let to_gutter = |edge| scale_x(edge, original.width(), gutter.width());
                if !gutter.clean(to_gutter(left_edge), to_gutter(right_edge)) {
                    result = split_at(
                        original.width(),
                        original.height(),
                        scale_x(x, gutter.width(), original.width()),
                        fold_band_without_measurement(&diagnostics),
                        LayoutClassification::TwoPageSpread,
                        COHORT_CUT_CONFIDENCE,
                        diagnostics,
                    );
                }
                result.decision_basis = LayoutDecisionBasis::CohortReconciled;
                return result;
            }
            (CohortConflictReason::AmbiguousLayout, Some(x))
        }
        GutterProbe::Crossing => {
            let confidence = fallback_confidence.max(CROSSING_SINGLE_CONFIDENCE);
            diagnostics.evidence_product = confidence;
            return single(original.width(), original.height(), confidence, diagnostics);
        }
        GutterProbe::Blocked { sparse_content } => (
            if sparse_content {
                CohortConflictReason::ContentCrossesGutter
            } else {
                CohortConflictReason::NoSafeCutter
            },
            None,
        ),
    };
    let mut result = abstaining_single(original, fallback_confidence, diagnostics);
    result.cohort_conflict = conflict(reason, safe_cut);
    result.suggested_keep_half = suggested_keep_half;
    result
}

fn abstaining_single(
    original: &GrayImage,
    fallback_confidence: f64,
    mut diagnostics: SplitDiagnostics,
) -> SplitResult {
    let confidence = fallback_confidence.min(ABSTENTION_MAX_CONFIDENCE);
    diagnostics.abstained = true;
    diagnostics.evidence_product = confidence;
    let mut result = single(original.width(), original.height(), confidence, diagnostics);
    result.decision_basis = LayoutDecisionBasis::AbstentionFallback;
    result
}

fn whitespace_candidate(
    cleaned: &BinaryImage,
    central: bool,
    prior: Option<(f64, f64)>,
) -> Option<Candidate> {
    if cleaned.width() < 8 || cleaned.height() < 8 {
        return None;
    }
    let columns = column_counts(cleaned);
    let search_left = cleaned.width() / 20;
    let search_right = cleaned.width() - search_left;
    let quiet_limit = (cleaned.height() as f64 * 0.012).ceil() as usize;
    let mut best: Option<Candidate> = None;
    let mut best_in_gate = false;
    let mut start = None;
    for x in search_left..=search_right {
        let quiet = x < search_right && columns[x] <= quiet_limit;
        if quiet && start.is_none() {
            start = Some(x);
        }
        if !quiet {
            if let Some(run_start) = start.take() {
                let run_width = x - run_start;
                let midpoint = (run_start + x) as f64 * 0.5;
                let width_fraction = run_width as f64 / cleaned.width() as f64;
                let mean_ink =
                    columns[run_start..x].iter().sum::<usize>() as f64 / run_width.max(1) as f64;
                let quietness = 1.0 - (mean_ink / quiet_limit.max(1) as f64).clamp(0.0, 1.0);
                let width_score = ramp(width_fraction, 0.001, 0.025);
                let score = width_score * (0.65 + 0.35 * quietness);
                let position = midpoint / cleaned.width() as f64;
                let eligible = if central {
                    let base_window = (0.20..=0.80).contains(&position);
                    let prior_window = prior.is_none_or(|(ratio, strength)| {
                        let half_width = 0.16 - 0.08 * strength.clamp(0.0, 1.0);
                        (position - ratio).abs() <= half_width
                    });
                    base_window && prior_window
                } else {
                    !(0.28..=0.72).contains(&position)
                };
                if !eligible {
                    continue;
                }
                let candidate = Candidate {
                    x: midpoint,
                    score,
                    start: run_start,
                    end: x,
                };
                let preferred_center = prior.map_or(0.5, |(ratio, _)| ratio);
                let centrality = 1.0 - ((position - preferred_center).abs() / 0.30).min(1.0);
                let ranking = if central {
                    candidate.score * (0.25 + 0.75 * centrality)
                } else {
                    candidate.score
                };
                let current_ranking = best.map_or(-1.0, |current| {
                    let current_position = current.x / cleaned.width() as f64;
                    let current_centrality =
                        1.0 - ((current_position - preferred_center).abs() / 0.30).min(1.0);
                    if central {
                        current.score * (0.25 + 0.75 * current_centrality)
                    } else {
                        current.score
                    }
                });
                // The spread decision accepts a gutter only in the central
                // band, so a run it can accept outranks any run it cannot.
                let in_gate =
                    central && candidate.score >= 0.15 && (0.28..=0.72).contains(&position);
                if (in_gate, ranking) > (best_in_gate, current_ranking) {
                    best = Some(candidate);
                    best_in_gate = in_gate;
                }
            }
        }
    }
    best.filter(|candidate| candidate.score >= 0.15)
}

#[derive(Clone, Copy, Debug, Default)]
struct BilateralScore {
    score: f64,
    left: SideScore,
    right: SideScore,
}

/// How strongly the gutter reads as the physical fold of a folded sheet rather
/// than as a page-internal gap: a shadow that is deep, unbroken and runs the
/// whole height of the raster.
fn folded_sheet_balance(soft_gutter: Option<SoftGutterCandidate>, gutter_darkness: f64) -> f64 {
    soft_gutter.map_or(0.0, |candidate| {
        ramp(candidate.mean_depression, 8.0, 20.0)
            * ramp(candidate.vertical_coverage, 0.88, 0.97)
            * ramp(candidate.continuity, 0.80, 0.95)
            * ramp(gutter_darkness, 0.40, 0.80)
    })
}

fn bilateral_page_score(
    cleaned: &BinaryImage,
    gray: &GrayImage,
    cutter_x: f64,
    folded_sheet_balance: f64,
) -> BilateralScore {
    bilateral_page_score_in_footprint(cleaned, gray, cutter_x, folded_sheet_balance, None)
}

fn bilateral_page_score_in_footprint(
    cleaned: &BinaryImage,
    gray: &GrayImage,
    cutter_x: f64,
    folded_sheet_balance: f64,
    footprint: Option<(usize, usize)>,
) -> BilateralScore {
    let cutter = clamp_cutter(cleaned.width(), cutter_x);
    let (left_bound, right_bound) = footprint
        .filter(|&(l, r)| l < cutter && cutter < r)
        .unwrap_or((0, cleaned.width()));
    let left = side_page_score(cleaned, gray, left_bound, cutter);
    let right = side_page_score(cleaned, gray, cutter, right_bound);
    let content_balance = if left.ink == 0 || right.ink == 0 {
        0.0
    } else {
        ramp(
            left.ink.min(right.ink) as f64 / left.ink.max(right.ink) as f64,
            0.004,
            0.30,
        )
    };
    // A physically blank leaf is still a complete page. It may substitute for
    // content balance only when the grayscale raster independently exposes a
    // page-surface edge; a flat born-digital blank half never receives this
    // escape hatch.
    let blank_leaf_balance = if left.surface_score > 0.0 || right.surface_score > 0.0 {
        left.page_score.min(right.page_score)
    } else {
        0.0
    };
    // A fold that darkens the full height of the sheet proves the two leaves
    // are physically separate pages, so a pale plate facing a text page is a
    // spread even though neither their ink volumes nor their page scores can
    // balance. Both leaves must still expose their own page surface, which no
    // born-digital raster does, and the floor is a floor rather than a factor
    // because the pale leaf's own score measures how much of it was printed,
    // not whether it is a leaf.
    let folded_sheet_floor = if left.surface_score > 0.0 && right.surface_score > 0.0 {
        FOLDED_SHEET_BILATERAL_FLOOR * folded_sheet_balance
    } else {
        0.0
    };
    BilateralScore {
        score: (left.page_score.min(right.page_score) * content_balance.max(blank_leaf_balance))
            .max(folded_sheet_floor),
        left,
        right,
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SideScore {
    page_score: f64,
    content_score: f64,
    surface_score: f64,
    ink: usize,
}

fn side_page_score(binary: &BinaryImage, gray: &GrayImage, left: usize, right: usize) -> SideScore {
    let width = right.saturating_sub(left);
    if width < 2 || binary.height() < 2 {
        return SideScore::default();
    }
    let mut ink = 0usize;
    let mut min_x = right;
    let mut max_x = left;
    let mut min_y = binary.height();
    let mut max_y = 0usize;
    for y in 0..binary.height() {
        for x in left..right {
            if binary.get(x, y) {
                ink += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    let coverage = ink as f64 / (width * binary.height()) as f64;
    let half_aspect = width as f64 / binary.height() as f64;
    let shape_score = ramp(half_aspect, 0.46, 0.58) * ramp(1.35 - half_aspect, 0.0, 0.25);
    let content_score = if ink == 0 {
        0.0
    } else {
        let horizontal_span = (max_x - min_x + 1) as f64 / width as f64;
        let vertical_span = (max_y - min_y + 1) as f64 / binary.height() as f64;
        let ink_score = ramp(coverage, 0.00005, 0.006);
        let span_score = ramp(horizontal_span, 0.08, 0.45) * ramp(vertical_span, 0.06, 0.45);
        shape_score * ink_score * span_score
    };
    let surface_score = shape_score * page_surface_score(gray, left, right);
    SideScore {
        page_score: content_score.max(surface_score),
        content_score,
        surface_score,
        ink,
    }
}

fn page_surface_score(gray: &GrayImage, left: usize, right: usize) -> f64 {
    page_surface_edge_score(gray, left, right).max(page_surface_texture_score(gray, left, right))
}

fn page_surface_edge_score(gray: &GrayImage, left: usize, right: usize) -> f64 {
    let width = right.saturating_sub(left);
    if width < 8 || gray.height() < 16 {
        return 0.0;
    }
    let edge_band = (gray.height() as f64 * 0.10).ceil().max(4.0) as usize;
    let sample_step = (width / 320).max(1);
    let mut covered = 0usize;
    let mut samples = 0usize;
    for x in (left + 2..right.saturating_sub(2)).step_by(sample_step) {
        samples += 1;
        let top_end = edge_band.min(gray.height().saturating_sub(2));
        let bottom_start = gray.height().saturating_sub(edge_band).max(2);
        let internal_edge = (2..top_end)
            .chain(bottom_start..gray.height().saturating_sub(2))
            .any(|y| {
                let gradient = i16::from(gray.get(x, y + 2)) - i16::from(gray.get(x, y - 2));
                gradient.unsigned_abs() >= 28
            });
        let clipped_edge = [
            i16::from(gray.get(x, 0)) - i16::from(gray.get(x, top_end)),
            i16::from(gray.get(x, gray.height() - 1))
                - i16::from(gray.get(x, bottom_start.saturating_sub(1))),
        ]
        .into_iter()
        .any(|gradient| gradient.unsigned_abs() >= 28);
        let edge_present = internal_edge || clipped_edge;
        covered += usize::from(edge_present);
    }
    ramp(covered as f64 / samples.max(1) as f64, 0.12, 0.55)
}

fn page_surface_texture_score(gray: &GrayImage, left: usize, right: usize) -> f64 {
    const GRID: usize = 10;
    let width = right.saturating_sub(left);
    if width < GRID || gray.height() < GRID {
        return 0.0;
    }
    let inset_x = (width as f64 * 0.05).round() as usize;
    let inset_y = (gray.height() as f64 * 0.10).round() as usize;
    let inner_left = left + inset_x;
    let inner_right = right.saturating_sub(inset_x);
    let inner_top = inset_y;
    let inner_bottom = gray.height().saturating_sub(inset_y);
    let inner_width = inner_right.saturating_sub(inner_left);
    let inner_height = inner_bottom.saturating_sub(inner_top);
    if inner_width == 0 || inner_height == 0 {
        return 0.0;
    }

    let mut dark_samples = [0u8; GRID * GRID];
    for y in inner_top..inner_bottom {
        let cell_y = ((y - inner_top) * GRID / inner_height).min(GRID - 1);
        for x in inner_left..inner_right {
            if gray.get(x, y) >= 235 {
                continue;
            }
            let cell_x = ((x - inner_left) * GRID / inner_width).min(GRID - 1);
            let count = &mut dark_samples[cell_y * GRID + cell_x];
            *count = count.saturating_add(1).min(2);
        }
    }
    let occupied = dark_samples.iter().filter(|&&count| count >= 2).count();
    ramp(occupied as f64 / dark_samples.len() as f64, 0.05, 0.35)
}

#[derive(Clone, Copy, Debug, Default)]
struct OuterMarginScores {
    left: f64,
    right: f64,
}

impl OuterMarginScores {
    fn bilateral(self) -> f64 {
        self.left.min(self.right)
    }

    fn weak_edge(self) -> Option<OuterMarginSide> {
        match (
            self.left < OUTER_MARGIN_STANDARD_FLOOR,
            self.right < OUTER_MARGIN_STANDARD_FLOOR,
        ) {
            (true, false) => Some(OuterMarginSide::Left),
            (false, true) => Some(OuterMarginSide::Right),
            _ => None,
        }
    }

    fn strong_edge(self, weak: OuterMarginSide) -> f64 {
        match weak {
            OuterMarginSide::Left => self.right,
            OuterMarginSide::Right => self.left,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn outer_margin_recovery_edge(
    outer_margins: OuterMarginScores,
    bilateral: BilateralScore,
    cutter_x: f64,
    width: usize,
    gutter_score: f64,
    fold_score: f64,
    soft_gutter_score: f64,
    gutter_darkness: f64,
    agreement_score: f64,
    aspect_spread_score: f64,
    whitespace_gate_passed: bool,
    central_position_gate_passed: bool,
    evidence_agreement_gate_passed: bool,
) -> Option<OuterMarginSide> {
    outer_margins.weak_edge().filter(|&weak_edge| {
        let side_fraction = cutter_x / width.max(1) as f64;
        let strong_outer = outer_margins.strong_edge(weak_edge);
        let bilateral_surfaces = bilateral.left.surface_score
            >= OUTER_MARGIN_RECOVERY_SURFACE_SCORE
            && bilateral.right.surface_score >= OUTER_MARGIN_RECOVERY_SURFACE_SCORE;
        let bilateral_page_bodies = bilateral.left.page_score >= OUTER_MARGIN_RECOVERY_PAGE_SCORE
            && bilateral.right.page_score >= OUTER_MARGIN_RECOVERY_PAGE_SCORE;
        let independent_gutter =
            fold_score.max(soft_gutter_score).max(gutter_darkness) >= OUTER_MARGIN_RECOVERY_GUTTER;
        let offcut_rejection = (OUTER_MARGIN_RECOVERY_MIN_SIDE_FRACTION
            ..=1.0 - OUTER_MARGIN_RECOVERY_MIN_SIDE_FRACTION)
            .contains(&side_fraction);
        strong_outer >= OUTER_MARGIN_RECOVERY_STRONG_EDGE
            && bilateral.score >= OUTER_MARGIN_RECOVERY_BILATERAL
            && bilateral_surfaces
            && bilateral_page_bodies
            && gutter_score >= OUTER_MARGIN_RECOVERY_GUTTER
            && independent_gutter
            && whitespace_gate_passed
            && central_position_gate_passed
            && evidence_agreement_gate_passed
            && agreement_score >= OUTER_MARGIN_RECOVERY_AGREEMENT
            && aspect_spread_score >= OUTER_MARGIN_RECOVERY_ASPECT
            && offcut_rejection
    })
}

fn outer_margin_scores(
    cleaned: &BinaryImage,
    raw: &BinaryImage,
    cutter_x: f64,
) -> OuterMarginScores {
    let cutter = clamp_cutter(cleaned.width(), cutter_x);
    OuterMarginScores {
        left: edge_margin_score(cleaned, raw, 0, cutter, true),
        right: edge_margin_score(cleaned, raw, cutter, cleaned.width(), false),
    }
}

fn edge_margin_score(
    binary: &BinaryImage,
    raw: &BinaryImage,
    left: usize,
    right: usize,
    outer_is_left: bool,
) -> f64 {
    let width = right.saturating_sub(left);
    if width < 4 {
        return 0.0;
    }
    let columns = column_counts_range(binary, left, right);
    let quiet_limit = (binary.height() as f64 * 0.01).ceil() as usize;
    let scan = (width as f64 * 0.12).ceil().max(3.0) as usize;
    let edge_columns = if outer_is_left {
        &columns[..scan.min(columns.len())]
    } else {
        &columns[columns.len().saturating_sub(scan)..]
    };
    let quiet_ratio = edge_columns
        .iter()
        .filter(|&&ink| ink <= quiet_limit)
        .count() as f64
        / edge_columns.len().max(1) as f64;
    let quiet_score = ramp(quiet_ratio, 0.25, 0.80);
    let edge_band = (width as f64 * 0.06).ceil().max(2.0) as usize;
    let raw_columns = column_counts_range(raw, left, right);
    let outer_raw_columns: Box<dyn Iterator<Item = &usize>> = if outer_is_left {
        Box::new(raw_columns.iter().take(edge_band))
    } else {
        Box::new(raw_columns.iter().rev().take(edge_band))
    };
    let border_score = outer_raw_columns
        .map(|&ink| ink as f64 / raw.height() as f64)
        .fold(0.0, f64::max);
    let tight_crop_border = if quiet_ratio < 0.25 { 0.35 } else { 0.0 };
    quiet_score
        .max(ramp(border_score, 0.35, 0.80))
        .max(tight_crop_border)
}

fn gutter_darkness_score(gray: &GrayImage, cutter_x: f64) -> f64 {
    let cutter = clamp_cutter(gray.width(), cutter_x);
    let narrow = (gray.width() as f64 * 0.006).round().max(1.0) as usize;
    let shoulder = (gray.width() as f64 * 0.025).round().max(3.0) as usize;
    let gutter = mean_luminance(
        gray,
        cutter.saturating_sub(narrow),
        (cutter + narrow + 1).min(gray.width()),
    );
    let left = mean_luminance(
        gray,
        cutter.saturating_sub(shoulder),
        cutter.saturating_sub(narrow),
    );
    let right = mean_luminance(
        gray,
        (cutter + narrow + 1).min(gray.width()),
        (cutter + shoulder).min(gray.width()),
    );
    ramp((left + right) * 0.5 - gutter, 4.0, 32.0)
}

fn darkest_gutter_position(gray: &GrayImage, whitespace: Candidate) -> (f64, f64) {
    (whitespace.start..whitespace.end)
        .map(|x| (x as f64, gutter_darkness_score(gray, x as f64)))
        .max_by(|left, right| left.1.total_cmp(&right.1))
        .unwrap_or((whitespace.x, 0.0))
}

fn soft_gutter_candidate(gray: &GrayImage, whitespace: Candidate) -> Option<SoftGutterCandidate> {
    if gray.width() < 24 || gray.height() < 24 || whitespace.start >= whitespace.end {
        return None;
    }
    let core_radius = (gray.width() as f64 * 0.0035).round().max(1.0) as usize;
    let inner_radius = (gray.width() as f64 * 0.010).round().max(3.0) as usize;
    let shoulder_radius = (gray.width() as f64 * 0.030).round().max(7.0) as usize;
    let y_start = gray.height() / 20;
    let y_end = gray.height() - y_start;
    let y_step = ((y_end - y_start) / 160).max(1);
    let x_step = ((whitespace.end - whitespace.start) / 64).max(1);
    let sample_rows = (y_start..y_end)
        .step_by(y_step)
        .map(|y| {
            let mut prefix = Vec::with_capacity(gray.width() + 1);
            prefix.push(0_u32);
            for x in 0..gray.width() {
                prefix.push(prefix[x] + u32::from(gray.get(x, y)));
            }
            prefix
        })
        .collect::<Vec<_>>();
    let mut best: Option<SoftGutterCandidate> = None;

    for x in (whitespace.start..whitespace.end).step_by(x_step) {
        if x <= shoulder_radius || x + shoulder_radius >= gray.width() {
            continue;
        }
        let mut samples = 0usize;
        let mut depressed = 0usize;
        let mut longest_run = 0usize;
        let mut current_run = 0usize;
        let mut depression_sum = 0.0;
        for prefix in &sample_rows {
            samples += 1;
            let core = prefixed_mean_luminance(
                prefix,
                x.saturating_sub(core_radius),
                (x + core_radius + 1).min(gray.width()),
            );
            let left = prefixed_mean_luminance(
                prefix,
                x - shoulder_radius,
                x.saturating_sub(inner_radius),
            );
            let right = prefixed_mean_luminance(
                prefix,
                (x + inner_radius).min(gray.width()),
                (x + shoulder_radius).min(gray.width()),
            );
            let symmetric_dip = left.min(right) - core;
            let one_sided_ramp = (left.max(right) - core) * 0.72;
            let depression = symmetric_dip.max(one_sided_ramp);
            if core <= 249.0 && depression >= 2.5 {
                depressed += 1;
                current_run += 1;
                longest_run = longest_run.max(current_run);
                depression_sum += depression;
            } else {
                current_run = 0;
            }
        }
        let coverage = depressed as f64 / samples.max(1) as f64;
        let continuity = longest_run as f64 / samples.max(1) as f64;
        let mean_depression = depression_sum / depressed.max(1) as f64;
        let score = ramp(mean_depression, 3.0, 18.0)
            * ramp(coverage, 0.42, 0.78)
            * ramp(continuity, 0.28, 0.65);
        let candidate = SoftGutterCandidate {
            x: x as f64,
            score,
            vertical_coverage: coverage,
            continuity,
            mean_depression,
        };
        if best.is_none_or(|current| candidate.score > current.score) {
            best = Some(candidate);
        }
    }
    best.filter(|candidate| candidate.score >= 0.04)
}

/// Finds a faint, broad valley in the illumination-normalized page surface.
///
/// Unlike `soft_gutter_candidate`, this intentionally ignores high-frequency
/// edges and measures a symmetric low-frequency depression independently on
/// many rows. It is only allowed to recover spread-shaped, sparse pages in
/// `spread_decision`; keeping the permissive measurement separate from that
/// strict policy prevents landscape artwork from becoming a spread merely
/// because it contains a dark vertical feature.
fn sparse_gutter_candidate(gray: &GrayImage, whitespace: Candidate) -> Option<SoftGutterCandidate> {
    if gray.width() < 48 || gray.height() < 32 || whitespace.start >= whitespace.end {
        return None;
    }
    let core_radius = (gray.width() as f64 * 0.008).round().max(2.0) as usize;
    let inner_radius = (gray.width() as f64 * 0.018).round().max(4.0) as usize;
    let shoulder_radius = (gray.width() as f64 * 0.055).round().max(10.0) as usize;
    let y_start = gray.height() / 20;
    let y_end = gray.height() - y_start;
    let y_step = ((y_end - y_start) / 180).max(1);
    // Sparse pages often have several broad binary-white runs. Their best
    // midpoint is useful proof of a central gap but is not a reliable gutter
    // coordinate. Search a bounded neighborhood around that midpoint so the
    // grayscale page surface, rather than an arbitrary quiet-run edge, chooses
    // the physical seam.
    let neighborhood = (gray.width() as f64 * 0.12).round() as usize;
    let search_start = (whitespace.x.round() as usize)
        .saturating_sub(neighborhood)
        .max((gray.width() as f64 * 0.28).round() as usize);
    let search_end = (whitespace.x.round() as usize + neighborhood)
        .min((gray.width() as f64 * 0.72).round() as usize)
        .min(gray.width());
    let x_step = ((search_end.saturating_sub(search_start)) / 160).max(1);
    let sample_rows = (y_start..y_end)
        .step_by(y_step)
        .map(|y| {
            let mut prefix = Vec::with_capacity(gray.width() + 1);
            prefix.push(0_u32);
            for x in 0..gray.width() {
                prefix.push(prefix[x] + u32::from(gray.get(x, y)));
            }
            prefix
        })
        .collect::<Vec<_>>();
    let mut best: Option<SoftGutterCandidate> = None;

    for x in (search_start..search_end).step_by(x_step) {
        if x <= shoulder_radius || x + shoulder_radius >= gray.width() {
            continue;
        }
        let mut samples = 0usize;
        let mut depressed = 0usize;
        let mut longest_run = 0usize;
        let mut current_run = 0usize;
        let mut depression_sum = 0.0;
        for prefix in &sample_rows {
            samples += 1;
            let core = prefixed_mean_luminance(
                prefix,
                x - core_radius,
                (x + core_radius + 1).min(gray.width()),
            );
            let left = prefixed_mean_luminance(prefix, x - shoulder_radius, x - inner_radius);
            let right = prefixed_mean_luminance(
                prefix,
                x + inner_radius,
                (x + shoulder_radius).min(gray.width()),
            );
            // Subtracting the local shoulders removes slow page illumination.
            // Requiring both shoulders to be brighter rejects ordinary ramps.
            let depression = left.min(right) - core;
            if core <= 253.5 && depression >= 0.65 {
                depressed += 1;
                current_run += 1;
                longest_run = longest_run.max(current_run);
                depression_sum += depression;
            } else {
                current_run = 0;
            }
        }
        let coverage = depressed as f64 / samples.max(1) as f64;
        let continuity = longest_run as f64 / samples.max(1) as f64;
        let mean_depression = depression_sum / depressed.max(1) as f64;
        let score = ramp(mean_depression, 0.65, 5.0)
            * ramp(coverage, 0.50, 0.82)
            * ramp(continuity, 0.35, 0.70);
        let candidate = SoftGutterCandidate {
            x: x as f64,
            score,
            vertical_coverage: coverage,
            continuity,
            mean_depression,
        };
        if best.is_none_or(|current| candidate.score > current.score) {
            best = Some(candidate);
        }
    }
    best.filter(|candidate| candidate.score >= 0.04)
}

fn prefixed_mean_luminance(prefix: &[u32], left: usize, right: usize) -> f64 {
    if left >= right || right >= prefix.len() {
        return 255.0;
    }
    f64::from(prefix[right] - prefix[left]) / (right - left) as f64
}

/// Detects a wide, solid dark scanner bed occupying one outer side of a
/// landscape scan (e.g. a narrow book scanned against a black platen covering
/// at least 14% of the raster width). Returns the paper footprint `(left, right)`
/// excluding that bed, so global fold votes and leaf aspect checks measure the
/// physical book instead of the scanner bed boundary.
fn detect_outer_scanner_bed_footprint(gray: &GrayImage) -> Option<(usize, usize)> {
    let (width, height) = (gray.width(), gray.height());
    if width < 64 || height < 32 {
        return None;
    }
    let y_start = height / 10;
    let y_end = height - y_start;
    let rows = (y_end - y_start).max(1);
    let min_bed_cols = (width as f64 * 0.14).ceil() as usize;
    let max_bed_cols = (width as f64 * 0.42).floor() as usize;
    let is_dark_bed_col = |x: usize| {
        let mut dark_rows = 0usize;
        let mut sum = 0u64;
        for y in y_start..y_end {
            let value = gray.get(x, y);
            sum += u64::from(value);
            if value < 64 {
                dark_rows += 1;
            }
        }
        (sum as f64 / rows as f64) <= 52.0 && dark_rows * 10 >= rows * 8
    };
    let mut left_bed = 0usize;
    while left_bed < max_bed_cols && is_dark_bed_col(left_bed) {
        left_bed += 1;
    }
    let mut right_bed = 0usize;
    while right_bed < max_bed_cols && is_dark_bed_col(width - 1 - right_bed) {
        right_bed += 1;
    }
    let left_trim = if left_bed >= min_bed_cols {
        left_bed
    } else {
        0
    };
    let right_trim = if right_bed >= min_bed_cols {
        right_bed
    } else {
        0
    };
    if left_trim == 0 && right_trim == 0 {
        return None;
    }
    let paper_left = left_trim;
    let paper_right = width.saturating_sub(right_trim);
    if paper_right.saturating_sub(paper_left) * 2 < width {
        return None;
    }
    Some((paper_left, paper_right))
}

/// Measures a broad, vertically continuous physical book spine shadow directly
/// in grayscale across the admissible central band, without requiring a clean
/// binary whitespace run first. Uses the median luminance of a multi-pixel core
/// against both flanking paper shoulders so thin 1-2 px printed vertical rules
/// and synthetic 2 px lines never trigger it, while wide dark book bindings
/// (even > 2.5% width) are located accurately.
fn physical_spine_candidate(
    gray: &GrayImage,
    cleaned: &BinaryImage,
    prior: Option<(f64, f64)>,
    footprint: Option<(usize, usize)>,
) -> Option<SoftGutterCandidate> {
    let (width, height) = (gray.width(), gray.height());
    if width < 64 || height < 48 {
        return None;
    }
    let max_text_band_height = (height as f64 * 0.04).ceil().max(4.0) as usize;
    let crosses_text_lines = |x: usize| {
        if cleaned.width() != width || cleaned.height() != height {
            return false;
        }
        let lo = x.saturating_sub(1);
        let hi = (x + 2).min(width);
        let mut short_bands = 0usize;
        let mut run = 0usize;
        for y in 0..height {
            let has_ink = (lo..hi).any(|cx| cleaned.get(cx, y));
            if has_ink {
                run += 1;
            } else if run > 0 {
                if run <= max_text_band_height {
                    short_bands += 1;
                    if short_bands >= 5 {
                        return true;
                    }
                }
                run = 0;
            }
        }
        if run > 0 && run <= max_text_band_height {
            short_bands += 1;
        }
        short_bands >= 5
    };
    let core_radius = (width as f64 * 0.0035).round().max(2.0) as usize;
    let inner_radius = (width as f64 * 0.018).round().max(5.0) as usize;
    let shoulder_radius = (width as f64 * 0.060).round().max(12.0) as usize;
    let y_start = height / 20;
    let y_end = height - y_start;
    let y_step = ((y_end - y_start) / 160).max(1);

    let (foot_left, foot_right) = footprint.unwrap_or((0, width));
    let foot_width = foot_right.saturating_sub(foot_left);
    let (mut search_start, mut search_end) = (
        (foot_left as f64 + foot_width as f64 * 0.28).round() as usize,
        (foot_left as f64 + foot_width as f64 * 0.72).round() as usize,
    );
    if let Some((ratio, strength)) = prior {
        let half_width = 0.16 - 0.08 * strength.clamp(0.0, 1.0);
        search_start = search_start.max(((ratio - half_width) * width as f64).round() as usize);
        search_end = search_end.min(((ratio + half_width) * width as f64).round() as usize);
    }
    search_start = search_start.max(shoulder_radius + 1);
    search_end = search_end.min(width.saturating_sub(shoulder_radius + 1));
    if search_start >= search_end {
        return None;
    }
    let x_step = ((search_end - search_start) / 140).max(1);
    let sample_rows: Vec<usize> = (y_start..y_end).step_by(y_step).collect();
    let core_len = core_radius * 2 + 1;
    let shoulder_cap = (shoulder_radius - inner_radius).div_ceil(2).max(1);
    let mut core_buf = vec![0u8; core_len];
    let mut left_buf = Vec::with_capacity(shoulder_cap);
    let mut right_buf = Vec::with_capacity(shoulder_cap);
    let eval_column = |x: usize,
                       core_buf: &mut [u8],
                       left_buf: &mut Vec<u8>,
                       right_buf: &mut Vec<u8>|
     -> SoftGutterCandidate {
        let mut samples = 0usize;
        let mut depressed = 0usize;
        let mut longest_run = 0usize;
        let mut current_run = 0usize;
        let mut gap = 0usize;
        let mut depression_sum = 0.0;
        for &y in &sample_rows {
            samples += 1;
            for (slot, sx) in core_buf.iter_mut().zip(x - core_radius..=x + core_radius) {
                *slot = gray.get(sx, y);
            }
            let (_, mid, _) = core_buf.select_nth_unstable(core_len / 2);
            let core_median = f64::from(*mid);
            left_buf.clear();
            for sx in (x - shoulder_radius..x - inner_radius).step_by(2) {
                left_buf.push(gray.get(sx, y));
            }
            right_buf.clear();
            for sx in (x + inner_radius..x + shoulder_radius).step_by(2) {
                right_buf.push(gray.get(sx, y));
            }
            if left_buf.is_empty() || right_buf.is_empty() {
                gap += 1;
                if gap > 2 {
                    current_run = 0;
                }
                continue;
            }
            let li = (left_buf.len() - 1) * 3 / 4;
            let ri = (right_buf.len() - 1) * 3 / 4;
            let left = f64::from(*left_buf.select_nth_unstable(li).1);
            let right = f64::from(*right_buf.select_nth_unstable(ri).1);
            let depression = left.min(right) - core_median;
            if core_median <= 248.0 && depression >= 4.0 {
                depressed += 1;
                current_run += 1;
                gap = 0;
                longest_run = longest_run.max(current_run);
                depression_sum += depression;
            } else {
                gap += 1;
                if gap > 2 {
                    current_run = 0;
                }
            }
        }
        let coverage = depressed as f64 / samples.max(1) as f64;
        let continuity = longest_run as f64 / samples.max(1) as f64;
        let mean_depression = depression_sum / depressed.max(1) as f64;
        let score = ramp(mean_depression, 4.0, 20.0)
            * ramp(coverage, 0.55, 0.85)
            * ramp(continuity, 0.40, 0.72);
        SoftGutterCandidate {
            x: x as f64,
            score,
            vertical_coverage: coverage,
            continuity,
            mean_depression,
        }
    };
    let mut best: Option<SoftGutterCandidate> = None;

    for x in (search_start..search_end).step_by(x_step) {
        if crosses_text_lines(x) {
            continue;
        }
        let candidate = eval_column(x, &mut core_buf, &mut left_buf, &mut right_buf);
        if best.is_none_or(|current| {
            candidate
                .score
                .total_cmp(&current.score)
                .then_with(|| {
                    candidate
                        .mean_depression
                        .total_cmp(&current.mean_depression)
                })
                .is_gt()
        }) {
            best = Some(candidate);
        }
    }
    // Refine x locally at 1 px step around the winning valley center.
    let best = best.filter(|candidate| candidate.score >= 0.25)?;
    let refine_start = (best.x as usize)
        .saturating_sub(x_step * 2)
        .max(search_start);
    let refine_end = ((best.x as usize) + x_step * 2 + 1).min(search_end);
    let mut refined = best;
    for x in refine_start..refine_end {
        if crosses_text_lines(x) {
            continue;
        }
        let candidate = eval_column(x, &mut core_buf, &mut left_buf, &mut right_buf);
        if candidate
            .score
            .total_cmp(&refined.score)
            .then_with(|| {
                candidate
                    .mean_depression
                    .total_cmp(&refined.mean_depression)
            })
            .is_gt()
        {
            refined = candidate;
        }
    }
    Some(refined)
}

fn fold_line_candidate_in_footprint(
    gray: &GrayImage,
    votes: &FoldVotes,
    prior: Option<(f64, f64)>,
    footprint: Option<(usize, usize)>,
) -> Option<FoldCandidate> {
    let (foot_left, foot_right) = footprint.unwrap_or((0, gray.width()));
    let foot_width = foot_right.saturating_sub(foot_left);
    let (search_left, search_right) = prior.map_or(
        (foot_left + foot_width / 4, foot_left + foot_width * 3 / 4),
        |(ratio, strength)| {
            let half_width = 0.16 - 0.08 * strength.clamp(0.0, 1.0);
            (
                ((ratio - half_width) * gray.width() as f64)
                    .round()
                    .max(foot_left as f64) as usize,
                ((ratio + half_width) * gray.width() as f64)
                    .round()
                    .min(foot_right as f64) as usize,
            )
        },
    );
    if search_left >= search_right {
        return None;
    }
    let candidates = fold_line_candidates_in_range(gray, votes, search_left, search_right);
    candidates.into_iter().max_by(|left, right| {
        left.score
            .total_cmp(&right.score)
            .then_with(|| right.x.total_cmp(&left.x))
            .then_with(|| right.slope.total_cmp(&left.slope))
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime; `row.len() >= width`,
/// `row_up.len() >= width`, `row_dn.len() >= width`, and `width >= 8`.
unsafe fn collect_fold_row_votes_avx2(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    width: usize,
    row_votes: &mut Vec<(usize, u64)>,
) -> usize {
    use core::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_movemask_epi8,
        _mm256_or_si256, _mm256_set1_epi8, _mm256_storeu_si256, _mm256_subs_epu8,
    };
    let v8 = _mm256_set1_epi8(8);
    let rp = row.as_ptr();
    let up = row_up.as_ptr();
    let dp = row_dn.as_ptr();
    let end = width - 2;
    let mut x = 2usize;
    let mut buf = [0u8; 32];
    while x + 32 <= end {
        let hr = _mm256_loadu_si256(rp.add(x + 2).cast());
        let hl = _mm256_loadu_si256(rp.add(x - 2).cast());
        let vd = _mm256_loadu_si256(dp.add(x).cast());
        let vu = _mm256_loadu_si256(up.add(x).cast());
        let h_abs = _mm256_or_si256(_mm256_subs_epu8(hr, hl), _mm256_subs_epu8(hl, hr));
        let v_abs = _mm256_or_si256(_mm256_subs_epu8(vd, vu), _mm256_subs_epu8(vu, vd));
        let w = _mm256_subs_epu8(h_abs, v_abs);
        let hit = _mm256_cmpeq_epi8(_mm256_max_epu8(w, v8), w);
        let mut mask = _mm256_movemask_epi8(hit) as u32;
        if mask != 0 {
            _mm256_storeu_si256(buf.as_mut_ptr().cast(), w);
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                row_votes.push((x + k, u64::from(buf[k])));
            }
        }
        x = x.wrapping_add(32);
    }
    x
}

fn build_fold_votes(gray: &GrayImage) -> FoldVotes {
    let width = gray.width();
    let height = gray.height();
    if width < 8 || height < 8 {
        return FoldVotes {
            accumulator: Vec::new(),
            slopes: Vec::new(),
        };
    }
    let angle_steps = ((MAX_CUTTER_ANGLE_DEGREES - MIN_CUTTER_ANGLE_DEGREES)
        / CUTTER_ANGLE_STEP_DEGREES)
        .round() as usize
        + 1;
    let slopes = (0..angle_steps)
        .map(|index| {
            (MIN_CUTTER_ANGLE_DEGREES + index as f64 * CUTTER_ANGLE_STEP_DEGREES)
                .to_radians()
                .tan()
        })
        .collect::<Vec<_>>();
    let mut accumulator = vec![0u64; angle_steps * width];
    let center_y = height as f64 * 0.5;
    let mut row_votes: Vec<(usize, u64)> = Vec::with_capacity(width);
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    for y in 1..height - 1 {
        row_votes.clear();
        let row = gray.row(y);
        let row_up = gray.row(y - 1);
        let row_dn = gray.row(y + 1);
        let end = width - 2;
        let mut x = 2usize;
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        {
            use core::arch::aarch64::{vabdq_u8, vld1q_u8, vmaxvq_u8, vqsubq_u8, vst1q_u8};
            let rp = row.as_ptr();
            let up = row_up.as_ptr();
            let dp = row_dn.as_ptr();
            let mut buf = [0u8; 16];
            // SAFETY: `x >= 2` and `x + 16 <= width - 2`, so `x - 2 >= 0` and
            // `x + 2 + 16 <= width`.
            unsafe {
                while x + 16 <= end {
                    let hr = vld1q_u8(rp.add(x + 2));
                    let hl = vld1q_u8(rp.add(x - 2));
                    let vd = vld1q_u8(dp.add(x));
                    let vu = vld1q_u8(up.add(x));
                    let w = vqsubq_u8(vabdq_u8(hr, hl), vabdq_u8(vd, vu));
                    if vmaxvq_u8(w) >= 8 {
                        vst1q_u8(buf.as_mut_ptr(), w);
                        for (k, &weight) in buf.iter().enumerate() {
                            if weight >= 8 {
                                row_votes.push((x + k, u64::from(weight)));
                            }
                        }
                    }
                    x = x.wrapping_add(16);
                }
            }
        }
        #[cfg(target_arch = "x86_64")]
        if has_avx2 && end >= 34 {
            // SAFETY: `has_avx2` verified AVX2 support and rows have length `width >= 8`.
            x = unsafe { collect_fold_row_votes_avx2(row, row_up, row_dn, width, &mut row_votes) };
        }
        while x < end {
            let weight = row[x + 2]
                .abs_diff(row[x - 2])
                .saturating_sub(row_dn[x].abs_diff(row_up[x]));
            if weight >= 8 {
                row_votes.push((x, u64::from(weight)));
            }
            x = x.wrapping_add(1);
        }
        if row_votes.is_empty() {
            continue;
        }
        let dy = y as f64 - center_y;
        for (angle_index, &slope) in slopes.iter().enumerate() {
            let acc_row = &mut accumulator[angle_index * width..(angle_index + 1) * width];
            let offset = slope * dy;
            let floor = offset.floor();
            let frac = offset - floor;
            // When `offset` is well away from a half-integer, `(x as f64 - offset).round()`
            // is a constant integer shift `x + shift` for every integer `x` in the row.
            if (frac - 0.5).abs() > 1e-6 {
                let shift = -(if frac < 0.5 {
                    floor as isize
                } else {
                    floor as isize + 1
                });
                for &(vx, weight) in &row_votes {
                    let bin = (vx as isize).wrapping_add(shift);
                    if (bin as usize) < width {
                        let slot = &mut acc_row[bin as usize];
                        *slot = slot.wrapping_add(weight);
                    }
                }
            } else {
                for &(vx, weight) in &row_votes {
                    let bin = (vx as f64 - offset).round() as isize;
                    if bin >= 0 && (bin as usize) < width {
                        let slot = &mut acc_row[bin as usize];
                        *slot = slot.wrapping_add(weight);
                    }
                }
            }
        }
    }
    FoldVotes {
        accumulator,
        slopes,
    }
}

fn fold_line_candidates_in_range(
    gray: &GrayImage,
    votes: &FoldVotes,
    search_left: usize,
    search_right: usize,
) -> Vec<FoldCandidate> {
    if votes.accumulator.is_empty() {
        return Vec::new();
    }
    let angle_steps = votes.slopes.len();
    let slopes = &votes.slopes;
    let accumulator = &votes.accumulator;
    let search_left = search_left.clamp(2, gray.width().saturating_sub(3));
    let search_right = search_right.clamp(search_left + 1, gray.width().saturating_sub(2));
    let mut total = 0u64;
    let mut bin_count = 0usize;
    let mut responses = Vec::with_capacity(angle_steps * (search_right - search_left));
    for angle_index in 0..angle_steps {
        for x in search_left..search_right {
            let score = accumulator[angle_index * gray.width() + x];
            total += score;
            bin_count += 1;
            responses.push((angle_index, x, score));
        }
    }
    let average = total as f64 / bin_count.max(1) as f64;
    responses.sort_by(|left, right| {
        right
            .2
            .cmp(&left.2)
            .then_with(|| left.0.cmp(&right.0))
            .then_with(|| left.1.cmp(&right.1))
    });
    let suppression_x = (gray.width() as f64 * 0.003).round().max(2.0);
    let suppression_slope = 0.75_f64.to_radians().tan();
    let mut candidates: Vec<FoldCandidate> = Vec::with_capacity(TOP_CUTTER_CANDIDATES);
    for (angle_index, x, response) in responses {
        if response == 0 || candidates.len() >= TOP_CUTTER_CANDIDATES {
            break;
        }
        let coherence = if average > 0.0 {
            response as f64 / average
        } else {
            0.0
        };
        let line_strength = response as f64 / (gray.height() as f64 * 48.0);
        let response_score = ramp(coherence, 3.0, 14.0) * ramp(line_strength, 0.12, 0.75);
        // Both ramps grow with the response and the responses are sorted
        // strongest first, while the coverage ramp is at most one. Once the
        // response alone cannot reach the threshold no later line can, so
        // the column scan below is not paid for every remaining response.
        if response_score < 0.04 {
            break;
        }
        let slope = slopes[angle_index];
        if candidates.iter().any(|candidate| {
            (candidate.x - x as f64).abs() <= suppression_x
                && (candidate.slope - slope).abs() <= suppression_slope
        }) {
            continue;
        }
        let coverage = vertical_gradient_coverage(gray, x as f64, slope);
        let score = response_score * ramp(coverage, 0.04, 0.42);
        if score >= 0.04 {
            candidates.push(FoldCandidate {
                x: x as f64,
                slope,
                score,
                vertical_coverage: coverage,
                ..FoldCandidate::default()
            });
        }
    }
    candidates
}

fn fold_candidate_near_whitespace(
    gray: &GrayImage,
    votes: &FoldVotes,
    cleaned: &BinaryImage,
    whitespace: Candidate,
) -> Option<FoldCandidate> {
    let mut candidates = fold_line_candidates_in_range(
        gray,
        votes,
        whitespace.start.saturating_sub(4),
        (whitespace.end + 4).min(gray.width()),
    );
    let step = ((whitespace.end.saturating_sub(whitespace.start)) / 64).max(1);
    let vertical = (whitespace.start..whitespace.end)
        .step_by(step)
        .map(|x| x as f64)
        .filter_map(|x| vertical_boundary_candidate_at(gray, x))
        .max_by(|left, right| left.score.total_cmp(&right.score));
    if let Some(vertical) = vertical {
        candidates.push(vertical);
    }
    select_fold_candidate(cleaned, candidates)
}

fn select_fold_candidate(
    cleaned: &BinaryImage,
    mut candidates: Vec<FoldCandidate>,
) -> Option<FoldCandidate> {
    candidates.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.x.total_cmp(&right.x))
            .then_with(|| left.slope.total_cmp(&right.slope))
    });
    let group_radius = (cleaned.width() as f64 * 0.01).round().max(3.0);
    let mut scored_groups: Vec<FoldCandidate> = Vec::with_capacity(TOP_DESKEW_CANDIDATE_GROUPS);
    for candidate in &mut candidates {
        if let Some(group) = scored_groups
            .iter()
            .find(|group| (group.x - candidate.x).abs() <= group_radius)
        {
            copy_leaf_deskew_score(candidate, *group);
        } else if scored_groups.len() < TOP_DESKEW_CANDIDATE_GROUPS {
            *candidate = score_candidate_leaf_deskew(cleaned, *candidate);
            scored_groups.push(*candidate);
        }
    }
    candidates.into_iter().max_by(|left, right| {
        fold_candidate_rank(*left)
            .total_cmp(&fold_candidate_rank(*right))
            .then_with(|| right.x.total_cmp(&left.x))
            .then_with(|| right.slope.total_cmp(&left.slope))
    })
}

fn copy_leaf_deskew_score(target: &mut FoldCandidate, source: FoldCandidate) {
    target.left_deskew_angle_degrees = source.left_deskew_angle_degrees;
    target.right_deskew_angle_degrees = source.right_deskew_angle_degrees;
    target.left_deskew_confidence = source.left_deskew_confidence;
    target.right_deskew_confidence = source.right_deskew_confidence;
    target.joint_deskew_score = source.joint_deskew_score;
}

fn fold_candidate_rank(candidate: FoldCandidate) -> f64 {
    candidate.score * (1.0 + 0.12 * candidate.joint_deskew_score)
}

fn score_candidate_leaf_deskew(
    cleaned: &BinaryImage,
    mut candidate: FoldCandidate,
) -> FoldCandidate {
    let left = half_binary_for_cutter(cleaned, candidate, true);
    let right = half_binary_for_cutter(cleaned, candidate, false);
    let left_deskew = score_skew(&left);
    let right_deskew = score_skew(&right);
    candidate.left_deskew_angle_degrees = left_deskew.angle_degrees;
    candidate.right_deskew_angle_degrees = right_deskew.angle_degrees;
    candidate.left_deskew_confidence = left_deskew.confidence;
    candidate.right_deskew_confidence = right_deskew.confidence;
    candidate.joint_deskew_score = if left_deskew.accepted && right_deskew.accepted {
        0.5 + 0.5
            * ramp(
                left_deskew.confidence.min(right_deskew.confidence),
                2.0,
                6.0,
            )
    } else {
        0.0
    };
    candidate
}

fn half_binary_for_cutter(
    source: &BinaryImage,
    candidate: FoldCandidate,
    keep_left: bool,
) -> BinaryImage {
    let center_y = source.height() as f64 * 0.5;
    let boundary_at = |y: usize| candidate.x + candidate.slope * (y as f64 - center_y);
    let top = boundary_at(0);
    let bottom = boundary_at(source.height().saturating_sub(1));
    let source_left = if keep_left {
        0
    } else {
        top.min(bottom).floor().max(0.0) as usize
    };
    let source_right = if keep_left {
        top.max(bottom).ceil().min(source.width() as f64) as usize
    } else {
        source.width()
    };
    let mut half = BinaryImage::new(
        source_right.saturating_sub(source_left).max(1),
        source.height(),
    );
    for y in 0..source.height() {
        let boundary = boundary_at(y);
        for x in source_left..source_right {
            let retained = if keep_left {
                x as f64 + 0.5 < boundary
            } else {
                x as f64 + 0.5 >= boundary
            };
            if retained && source.get(x, y) {
                half.set(x - source_left, y, true);
            }
        }
    }
    half
}

fn vertical_boundary_candidate_at(gray: &GrayImage, x: f64) -> Option<FoldCandidate> {
    if gray.width() < 8 || gray.height() < 8 || x < 3.0 || x + 3.0 >= gray.width() as f64 {
        return None;
    }
    let coverage = vertical_gradient_coverage(gray, x, 0.0);
    let center = x.round() as isize;
    let mut strength = 0u64;
    for y in 1..gray.height() - 1 {
        let strongest = (-3..=3)
            .filter_map(|offset| {
                let sample = center + offset;
                if sample < 2 || sample + 2 >= gray.width() as isize {
                    return None;
                }
                let sample = sample as usize;
                let horizontal =
                    i16::from(gray.get(sample + 2, y)) - i16::from(gray.get(sample - 2, y));
                let vertical =
                    i16::from(gray.get(sample, y + 1)) - i16::from(gray.get(sample, y - 1));
                Some((horizontal.abs() - vertical.abs()).max(0) as u64)
            })
            .max()
            .unwrap_or(0);
        strength += strongest;
    }
    let mean_strength = strength as f64 / gray.height().saturating_sub(2).max(1) as f64;
    let score = ramp(coverage, 0.06, 0.40) * ramp(mean_strength, 5.0, 30.0);
    (score >= 0.04).then_some(FoldCandidate {
        x,
        score,
        vertical_coverage: coverage,
        ..FoldCandidate::default()
    })
}

fn vertical_gradient_coverage(gray: &GrayImage, center_x: f64, slope: f64) -> f64 {
    let center_y = gray.height() as f64 * 0.5;
    let mut covered = 0usize;
    for y in 1..gray.height() - 1 {
        let x = center_x + slope * (y as f64 - center_y);
        let x = x.round() as isize;
        let present = (-3..=3).any(|offset| {
            let sample = x + offset;
            if sample < 2 || sample + 2 >= gray.width() as isize {
                return false;
            }
            let sample = sample as usize;
            let horizontal =
                i16::from(gray.get(sample + 2, y)) - i16::from(gray.get(sample - 2, y));
            let vertical = i16::from(gray.get(sample, y + 1)) - i16::from(gray.get(sample, y - 1));
            horizontal.abs().saturating_sub(vertical.abs()) >= 8
        });
        covered += usize::from(present);
    }
    covered as f64 / gray.height().saturating_sub(2).max(1) as f64
}

fn refine_curved_seam(
    gray: &GrayImage,
    binary: &BinaryImage,
    center_x: f64,
    slope: f64,
) -> Option<SplitSeamPolyline> {
    if gray.width() < 8 || gray.height() < 2 || gray.width() != binary.width() {
        return None;
    }
    let band = (gray.width() as f64 * CURVED_SEAM_BAND_WIDTH_FRACTION)
        .ceil()
        .max(2.0) as usize;
    let center_y = gray.height() as f64 * 0.5;
    let ranges = (0..gray.height())
        .map(|y| {
            let predicted = center_x + slope * (y as f64 - center_y);
            let start = (predicted.floor() as isize - band as isize)
                .clamp(1, gray.width().saturating_sub(2) as isize) as usize;
            let end = (predicted.ceil() as isize + band as isize + 1)
                .clamp(start as isize + 1, gray.width().saturating_sub(1) as isize)
                as usize;
            (start, end, predicted)
        })
        .collect::<Vec<_>>();
    let (first_start, first_end, first_predicted) = ranges[0];
    let mut previous = (first_start..first_end)
        .map(|x| seam_evidence_cost(gray, binary, x, 0, first_predicted, band))
        .collect::<Vec<_>>();
    let mut predecessors = Vec::with_capacity(gray.height().saturating_sub(1));
    for y in 1..gray.height() {
        let (start, end, predicted) = ranges[y];
        let (previous_start, previous_end, _) = ranges[y - 1];
        let mut current = vec![f64::INFINITY; end - start];
        let mut row_predecessors = vec![previous_start; end - start];
        for x in start..end {
            let transition_start = x.saturating_sub(2).max(previous_start);
            let transition_end = (x + 3).min(previous_end);
            for previous_x in transition_start..transition_end {
                let smoothness = 0.10 * x.abs_diff(previous_x) as f64;
                let total = previous[previous_x - previous_start] + smoothness;
                let index = x - start;
                if total < current[index]
                    || (total == current[index] && previous_x < row_predecessors[index])
                {
                    current[index] = total;
                    row_predecessors[index] = previous_x;
                }
            }
            current[x - start] += seam_evidence_cost(gray, binary, x, y, predicted, band);
        }
        previous = current;
        predecessors.push(row_predecessors);
    }
    let (last_start, _, _) = ranges[gray.height() - 1];
    let mut x = previous
        .iter()
        .enumerate()
        .min_by(|left, right| left.1.total_cmp(right.1).then_with(|| left.0.cmp(&right.0)))
        .map(|(index, _)| last_start + index)?;
    let mut points = vec![Point::new(0.0, 0.0); gray.height()];
    for y in (0..gray.height()).rev() {
        points[y] = Point::new(x as f64 + 0.5, y as f64 + 0.5);
        if y > 0 {
            let (start, _, _) = ranges[y];
            x = predecessors[y - 1][x - start];
        }
    }
    Some(SplitSeamPolyline { points })
}

fn seam_evidence_cost(
    gray: &GrayImage,
    binary: &BinaryImage,
    x: usize,
    y: usize,
    predicted_x: f64,
    band: usize,
) -> f64 {
    let core_left = x.saturating_sub(1);
    let core_right = (x + 2).min(gray.width());
    let core = row_mean_luminance(gray, y, core_left, core_right);
    let shoulder_offset = (gray.width() as f64 * 0.010).round().max(3.0) as usize;
    let left = row_mean_luminance(
        gray,
        y,
        x.saturating_sub(shoulder_offset + 2),
        x.saturating_sub(shoulder_offset.saturating_sub(1)),
    );
    let right = row_mean_luminance(
        gray,
        y,
        (x + shoulder_offset.saturating_sub(1)).min(gray.width()),
        (x + shoulder_offset + 2).min(gray.width()),
    );
    let dark_evidence = ramp((left + right) * 0.5 - core, 2.0, 28.0);
    let ink_left = x.saturating_sub(2);
    let ink_right = (x + 3).min(binary.width());
    let ink_fraction = (ink_left..ink_right)
        .filter(|&sample_x| binary.get(sample_x, y))
        .count() as f64
        / ink_right.saturating_sub(ink_left).max(1) as f64;
    let whitespace_evidence = ramp(core, 210.0, 250.0) * (1.0 - ink_fraction);
    let evidence = dark_evidence.max(whitespace_evidence);
    let ink_penalty = 0.35 * ink_fraction * (1.0 - dark_evidence);
    let center_penalty = 0.02 * ((x as f64 - predicted_x).abs() / band.max(1) as f64);
    1.0 - evidence + ink_penalty + center_penalty
}

fn row_mean_luminance(gray: &GrayImage, y: usize, left: usize, right: usize) -> f64 {
    if left >= right || right > gray.width() {
        return 255.0;
    }
    let sum = (left..right)
        .map(|x| u64::from(gray.get(x, y)))
        .sum::<u64>();
    sum as f64 / (right - left) as f64
}

fn seam_in_source_coordinates(
    mut seam: SplitSeamPolyline,
    analysis: &AnalysisImage<'_>,
    source_width: usize,
    source_height: usize,
) -> SplitSeamPolyline {
    let inverse_deskew = (analysis.deskew_angle_degrees != 0.0).then(|| {
        let cx = analysis.gray.width() as f64 * 0.5;
        let cy = analysis.gray.height() as f64 * 0.5;
        Affine::translation(-cx, -cy)
            .then(Affine::rotation_radians(
                analysis.deskew_angle_degrees.to_radians(),
            ))
            .then(Affine::translation(cx, cy))
    });
    let scale_x = source_width as f64 / analysis.gray.width().max(1) as f64;
    let scale_y = source_height as f64 / analysis.gray.height().max(1) as f64;
    for point in &mut seam.points {
        if let Some(transform) = inverse_deskew {
            *point = transform.apply(*point);
        }
        point.x = (point.x * scale_x).clamp(0.0, source_width as f64);
        point.y = (point.y * scale_y).clamp(0.0, source_height as f64);
    }
    seam
}

fn smaller_side_empty_score(cleaned: &BinaryImage, cutter_x: f64, dpi: f64) -> f64 {
    let cutter = clamp_cutter(cleaned.width(), cutter_x);
    let boundary_band = (cleaned.width() as f64 * 0.008).round().max(2.0) as usize;
    let (left, right) = if cutter <= cleaned.width() - cutter {
        (0, cutter.saturating_sub(boundary_band))
    } else {
        (
            (cutter + boundary_band).min(cleaned.width()),
            cleaned.width(),
        )
    };
    let mut ink = 0usize;
    for y in 0..cleaned.height() {
        for x in left..right {
            ink += usize::from(cleaned.get(x, y));
        }
    }
    let area = (right - left).saturating_mul(cleaned.height());
    let dpi_scaled_speck_budget = (24.0 * (dpi / 300.0).powi(2)).round().max(4.0) as usize;
    let coverage_budget = (area as f64 * 0.0002).round() as usize;
    let budget = dpi_scaled_speck_budget.max(coverage_budget).max(1);
    if ink > budget {
        0.0
    } else {
        1.0 - 0.04 * ink as f64 / budget as f64
    }
}

/// Score a populated narrow side as an offcut only when it contains several
/// real components but substantially less ink than the retained side. This is
/// deliberately complementary to [`smaller_side_empty_score`]: a second page
/// with peer ink mass remains ineligible. This proposes a boundary; the
/// source-support check decides whether the narrow side can be discarded.
fn smaller_side_sparse_score(cleaned: &BinaryImage, cutter_x: f64) -> f64 {
    let cutter = clamp_cutter(cleaned.width(), cutter_x);
    let boundary_band = (cleaned.width() as f64 * 0.008).round().max(2.0) as usize;
    let discarded_is_left = cutter <= cleaned.width() - cutter;
    let discarded_range = if discarded_is_left {
        0..cutter.saturating_sub(boundary_band)
    } else {
        (cutter + boundary_band).min(cleaned.width())..cleaned.width()
    };
    let retained_range = if discarded_is_left {
        (cutter + boundary_band).min(cleaned.width())..cleaned.width()
    } else {
        0..cutter.saturating_sub(boundary_band)
    };
    let discarded_ink = (0..cleaned.height())
        .flat_map(|y| discarded_range.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| cleaned.get(x, y))
        .count();
    let retained_ink = (0..cleaned.height())
        .flat_map(|y| retained_range.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| cleaned.get(x, y))
        .count();
    if discarded_ink == 0 || retained_ink == 0 {
        return 0.0;
    }

    let components = ComponentMap::from_binary(cleaned)
        .components()
        .iter()
        .filter(|component| {
            let center = (component.left + component.right) / 2;
            discarded_range.contains(&center)
        })
        .count();
    if !(2..=64).contains(&components) {
        return 0.0;
    }

    let ink_ratio = discarded_ink as f64 / retained_ink as f64;
    ramp(components as f64, 2.0, 8.0) * ramp(0.50 - ink_ratio, 0.0, 0.35)
}

fn aligned_text_rows_score(binary: &BinaryImage, cutter_x: f64) -> f64 {
    let cutter = clamp_cutter(binary.width(), cutter_x);
    let discarded_is_left = cutter <= binary.width() - cutter;
    let boundary_band = (binary.width() as f64 * 0.008).round().max(2.0) as usize;
    let discarded_range = if discarded_is_left {
        0..cutter.saturating_sub(boundary_band)
    } else {
        (cutter + boundary_band).min(binary.width())..binary.width()
    };
    let retained_range = if discarded_is_left {
        (cutter + boundary_band).min(binary.width())..binary.width()
    } else {
        0..cutter.saturating_sub(boundary_band)
    };
    let discarded_bands = ink_row_bands(binary, discarded_range);
    if discarded_bands.is_empty() {
        0.0
    } else {
        let retained_bands = ink_row_bands(binary, retained_range);
        let aligned = discarded_bands
            .iter()
            .filter(|&&(start, end)| {
                let center_twice = start + end.saturating_sub(1);
                retained_bands.iter().any(|&(other_start, other_end)| {
                    let other_center_twice = other_start + other_end.saturating_sub(1);
                    center_twice.abs_diff(other_center_twice) <= 2
                })
            })
            .count();
        aligned as f64 / discarded_bands.len() as f64
    }
}

fn ink_row_bands(binary: &BinaryImage, range: std::ops::Range<usize>) -> Vec<(usize, usize)> {
    let mut bands = Vec::new();
    let mut start = None;
    for y in 0..binary.height() {
        let has_ink = range.clone().any(|x| binary.get(x, y));
        match (start, has_ink) {
            (None, true) => start = Some(y),
            (Some(band_start), false) => {
                bands.push((band_start, y));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(band_start) = start {
        bands.push((band_start, binary.height()));
    }
    bands
}

fn column_counts(binary: &BinaryImage) -> Vec<usize> {
    column_counts_range(binary, 0, binary.width())
}

fn column_counts_range(binary: &BinaryImage, left: usize, right: usize) -> Vec<usize> {
    let span = right.saturating_sub(left);
    let mut columns = vec![0usize; span];
    if span == 0 || binary.height() == 0 {
        return columns;
    }
    let wpl = binary.words_per_line();
    let words = binary.words();
    let first_word = left >> 5;
    let last_word = (right - 1) >> 5;
    let first_mask = u32::MAX >> (left & 31);
    let end_rem = right & 31;
    let last_mask = if end_rem == 0 {
        u32::MAX
    } else {
        u32::MAX << (32 - end_rem)
    };
    for y in 0..binary.height() {
        let row = &words[y * wpl..(y + 1) * wpl];
        if first_word == last_word {
            let mut w = row[first_word] & first_mask & last_mask;
            while w != 0 {
                let bit = w.leading_zeros() as usize;
                w &= !(1u32 << (31 - bit));
                let idx = (first_word << 5) + bit - left;
                columns[idx] = columns[idx].wrapping_add(1);
            }
            continue;
        }
        let mut w0 = row[first_word] & first_mask;
        while w0 != 0 {
            let bit = w0.leading_zeros() as usize;
            w0 &= !(1u32 << (31 - bit));
            let idx = (first_word << 5) + bit - left;
            columns[idx] = columns[idx].wrapping_add(1);
        }
        for (wi, &word_val) in row.iter().enumerate().take(last_word).skip(first_word + 1) {
            let mut w = word_val;
            if w == 0 {
                continue;
            }
            let base = (wi << 5) - left;
            while w != 0 {
                let bit = w.leading_zeros() as usize;
                w &= !(1u32 << (31 - bit));
                let idx = base + bit;
                columns[idx] = columns[idx].wrapping_add(1);
            }
        }
        let mut wl = row[last_word] & last_mask;
        let last_base = (last_word << 5) - left;
        while wl != 0 {
            let bit = wl.leading_zeros() as usize;
            wl &= !(1u32 << (31 - bit));
            let idx = last_base + bit;
            columns[idx] = columns[idx].wrapping_add(1);
        }
    }
    columns
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must verify AVX2 support at runtime.
unsafe fn sum_u8_slice_avx2(slice: &[u8]) -> (u64, usize) {
    use core::arch::x86_64::{
        _mm256_add_epi64, _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_loadu_si256,
        _mm256_sad_epu8, _mm256_setzero_si256, _mm_add_epi64, _mm_cvtsi128_si64,
        _mm_unpackhi_epi64,
    };
    let len = slice.len();
    let ptr = slice.as_ptr();
    let zero = _mm256_setzero_si256();
    let mut acc = zero;
    let mut i = 0usize;
    while i + 32 <= len {
        let v = _mm256_loadu_si256(ptr.add(i).cast());
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(v, zero));
        i = i.wrapping_add(32);
    }
    let lo128 = _mm256_castsi256_si128(acc);
    let hi128 = _mm256_extracti128_si256::<1>(acc);
    let sum128 = _mm_add_epi64(lo128, hi128);
    let hi64 = _mm_unpackhi_epi64(sum128, sum128);
    let total = _mm_cvtsi128_si64(_mm_add_epi64(sum128, hi64)) as u64;
    (total, i)
}

#[inline]
fn sum_u8_slice(slice: &[u8], #[cfg(target_arch = "x86_64")] has_avx2: bool) -> u64 {
    let mut sum = 0u64;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    let consumed = {
        use core::arch::aarch64::{vaddvq_u32, vdupq_n_u32, vld1q_u8, vpadalq_u16, vpaddlq_u8};
        let len = slice.len();
        let ptr = slice.as_ptr();
        let mut i = 0usize;
        // SAFETY: `i + 16 <= len == slice.len()`.
        unsafe {
            let zero = vdupq_n_u32(0);
            while i + 16 <= len {
                let mut acc32 = zero;
                let end = (i + 16_384 * 16).min(len & !15);
                while i < end {
                    let v = vld1q_u8(ptr.add(i));
                    acc32 = vpadalq_u16(acc32, vpaddlq_u8(v));
                    i = i.wrapping_add(16);
                }
                sum = sum.wrapping_add(u64::from(vaddvq_u32(acc32)));
            }
        }
        i
    };
    #[cfg(target_arch = "x86_64")]
    let consumed = if has_avx2 && slice.len() >= 32 {
        // SAFETY: `has_avx2` verified AVX2 support.
        let (simd_sum, done) = unsafe { sum_u8_slice_avx2(slice) };
        sum = sum.wrapping_add(simd_sum);
        done
    } else {
        0usize
    };
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    let consumed = 0usize;
    let rem = &slice[consumed..];
    let chunks = rem.chunks_exact(4);
    let tail = chunks.remainder();
    let mut s0 = 0u64;
    let mut s1 = 0u64;
    let mut s2 = 0u64;
    let mut s3 = 0u64;
    for c in chunks {
        s0 = s0.wrapping_add(u64::from(c[0]));
        s1 = s1.wrapping_add(u64::from(c[1]));
        s2 = s2.wrapping_add(u64::from(c[2]));
        s3 = s3.wrapping_add(u64::from(c[3]));
    }
    sum = sum
        .wrapping_add(s0)
        .wrapping_add(s1)
        .wrapping_add(s2)
        .wrapping_add(s3);
    for &v in tail {
        sum = sum.wrapping_add(u64::from(v));
    }
    sum
}

fn mean_luminance(gray: &GrayImage, left: usize, right: usize) -> f64 {
    if left >= right || right > gray.width() {
        return 255.0;
    }
    let width = gray.width();
    let height = gray.height();
    let count = height.saturating_mul(right - left);
    if count == 0 {
        return 0.0;
    }
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    let sum = if left == 0 && right == width && gray.stride() == width {
        sum_u8_slice(
            &gray.data()[..width * height],
            #[cfg(target_arch = "x86_64")]
            has_avx2,
        )
    } else {
        let mut total = 0u64;
        for y in 0..height {
            total = total.wrapping_add(sum_u8_slice(
                &gray.row(y)[left..right],
                #[cfg(target_arch = "x86_64")]
                has_avx2,
            ));
        }
        total
    };
    sum as f64 / count.max(1) as f64
}

fn ramp(value: f64, low: f64, high: f64) -> f64 {
    if high <= low {
        return f64::from(value >= high);
    }
    ((value - low) / (high - low)).clamp(0.0, 1.0)
}

fn single_confidence(diagnostics: &SplitDiagnostics) -> f64 {
    let spread_rejection = strongest_three_product([
        1.0 - diagnostics.whitespace_score,
        1.0 - diagnostics.bilateral_score,
        1.0 - diagnostics.outer_margin_score,
        1.0 - diagnostics.gutter_score,
        diagnostics.aspect_single_score,
    ]);
    let offcut_rejection = strongest_three_product([
        1.0 - diagnostics.offcut_boundary_score,
        1.0 - diagnostics.offcut_empty_score,
        1.0 - diagnostics.offcut_width_score,
        1.0 - diagnostics.offcut_no_text_rows_score,
    ]);
    spread_rejection * offcut_rejection
}

fn spread_confidence(
    whitespace: f64,
    bilateral: f64,
    outer_margins: f64,
    fold: f64,
    soft_gutter: f64,
    aspect: f64,
) -> (f64, usize) {
    let cues = [
        ramp(whitespace, 0.20, 0.80),
        ramp(bilateral, 0.08, 0.50),
        ramp(outer_margins, 0.02, 0.70),
        ramp(fold, 0.20, 0.75),
        ramp(soft_gutter, 0.20, 0.80),
        aspect,
    ];
    let independent = cues.iter().filter(|&&score| score > 0.0).count();
    let mean_strength = cues.iter().sum::<f64>() / cues.len() as f64;
    let confidence = match independent {
        6 => 0.90 + 0.10 * mean_strength,
        5 => 0.80 + 0.10 * mean_strength,
        4 => (0.55 + 0.20 * mean_strength).min(0.79),
        _ => 0.45 * mean_strength,
    };
    (confidence.clamp(0.0, 1.0), independent)
}

fn strongest_three_product<const N: usize>(mut scores: [f64; N]) -> f64 {
    scores.sort_by(f64::total_cmp);
    scores[N.saturating_sub(3)..].iter().product()
}

/// Reconciles one page's layout with its cohort's. `authoritative` is false
/// for a whole-sheet fallback: it can never claim the confident-minority
/// protection a positively proven local layout keeps, whatever its score.
///
/// A spread prior never switches a page to a spread here. That needs a cut
/// verified on the page's own pixels, which only detection can measure (see
/// [`detect_split_at_analysis_level_with_raw`]), so a cohort can never graft
/// its median onto a sheet whose content sits there.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_layout_decision(
    tier1_classification: LayoutClassification,
    tier1_confidence: f64,
    tier1_cutter_x: Option<f64>,
    authoritative: bool,
    width: usize,
    height: usize,
    prior: DocumentPrior,
    minimum_confidence: f64,
) -> LayoutDecision {
    let mut decision = LayoutDecision {
        classification: tier1_classification,
        confidence: tier1_confidence.clamp(0.0, 1.0),
        cutter_x: tier1_cutter_x,
        reconciliation: ReconciliationMetadata {
            tier1_verdict: tier1_classification,
            reconciled: false,
            cluster_agreement: 0.0,
        },
    };
    if prior.validate().is_err()
        || !dimension_matches(width, prior.cluster_dims.width)
        || !dimension_matches(height, prior.cluster_dims.height)
    {
        return decision;
    }

    let agreement = prior.agreement_strength.clamp(0.0, 1.0);
    if tier1_classification == prior.dominant_layout {
        decision.confidence = confidence_with_document_agreement(decision.confidence, agreement);
        decision.reconciliation.cluster_agreement = agreement;
        return decision;
    }

    if authoritative && tier1_confidence >= minimum_confidence {
        return decision;
    }

    if prior.dominant_layout == LayoutClassification::SingleUncutPage {
        decision.classification = prior.dominant_layout;
        decision.cutter_x = None;
        decision.confidence = confidence_with_document_agreement(decision.confidence, agreement);
        decision.reconciliation.reconciled = true;
        decision.reconciliation.cluster_agreement = agreement;
    } else {
        decision.confidence *= 1.0 - agreement * 0.5;
        decision.reconciliation.cluster_agreement = -agreement;
    }
    decision
}

/// The cohort backs a page's layout when it changed that layout, or when it
/// strongly agrees with a whole-sheet fallback that could not prove its own.
pub(crate) fn reconciled_decision_basis(
    local: LayoutDecisionBasis,
    decision: &LayoutDecision,
    prior: DocumentPrior,
) -> LayoutDecisionBasis {
    let backs_fallback = local == LayoutDecisionBasis::AbstentionFallback
        && decision.classification == prior.dominant_layout
        && decision.reconciliation.cluster_agreement >= COHORT_BACKED_FALLBACK_AGREEMENT;
    if decision.reconciliation.reconciled || backs_fallback {
        LayoutDecisionBasis::CohortReconciled
    } else {
        local
    }
}

/// How strongly a cohort must agree before it vouches for a fallback page
/// that already holds the cohort's layout.
const COHORT_BACKED_FALLBACK_AGREEMENT: f64 = 0.60;

fn confidence_with_document_agreement(page_confidence: f64, agreement: f64) -> f64 {
    1.0 - (1.0 - page_confidence.clamp(0.0, 1.0)) * (1.0 - agreement.clamp(0.0, 1.0))
}

fn dimension_matches(actual: usize, expected: f64) -> bool {
    (actual as f64 - expected).abs() / expected.max(1.0) <= 0.02
}

struct GutterProfileWindow {
    start: usize,
    profiles: Vec<ColumnProfile>,
}

impl GutterProfileWindow {
    fn compute(gray: &GrayImage, range: std::ops::Range<usize>) -> Self {
        Self {
            start: range.start,
            profiles: gutter_column_profiles(gray, range),
        }
    }

    fn slice(&self, range: std::ops::Range<usize>) -> &[ColumnProfile] {
        debug_assert!(range.start >= self.start);
        debug_assert!(range.end <= self.start + self.profiles.len());
        &self.profiles[range.start - self.start..range.end - self.start]
    }
}

fn gutter_column_profiles(gray: &GrayImage, range: std::ops::Range<usize>) -> Vec<ColumnProfile> {
    const TILE_COLS: usize = 32;
    let top = gray.height() / 20;
    let bottom = gray.height() - top;
    let rows = (bottom - top).max(1);
    let share = |fraction: f64| (rows as f64 * fraction).ceil() as u32;
    let bright_target = share(GUTTER_BAND_PAPER_ROW_SHARE);
    let dark_target = share(GUTTER_BAND_INK_ROW_SHARE);
    let total_cols = range.end.saturating_sub(range.start);
    let mut profiles = Vec::with_capacity(total_cols);
    let mut tile_x = range.start;
    while tile_x < range.end {
        let tile_end = (tile_x + TILE_COLS).min(range.end);
        let tile_len = tile_end - tile_x;
        let mut histograms = [[0u32; 256]; TILE_COLS];
        let mut sums = [0u64; TILE_COLS];
        for y in top..bottom {
            let row = &gray.row(y)[tile_x..tile_end];
            for (dx, &value) in row.iter().enumerate() {
                histograms[dx][usize::from(value)] += 1;
                sums[dx] += u64::from(value);
            }
        }
        for dx in 0..tile_len {
            profiles.push(ColumnProfile {
                mean: sums[dx] as f64 / rows as f64,
                bright: brightest_quantile(&histograms[dx], bright_target),
                dark: darkest_quantile(&histograms[dx], dark_target),
            });
        }
        tile_x = tile_end;
    }
    profiles
}

/// Measures the run of fold shadow the cutter stands in, so both leaves can
/// end at their near edge instead of carrying the fold into a page of their
/// own. The caller keeps the cutter where it was and uses the two returned
/// edges only as leaf geometry.
///
/// Each side is measured against paper from that same source leaf. The search
/// may reach [`MAX_OFFSET_GUTTER_BAND_FRACTION`] beyond the cutter, but it can
/// claim only a vertically continuous depressed run with no ink-like column.
/// The returned exclusion joins the cutter to the far edge of each proven
/// run, so an offset shadow cannot survive in the retained leaf as a pale
/// content block. A page whose fold leaves no measurable shadow yields `None`,
/// which cuts at a single column exactly as before. The band may be
/// asymmetric, since a sheet lit from one side casts its shadow mostly onto
/// one leaf.
fn gutter_shadow_band(gray: &GrayImage, cutter_x: f64) -> Option<(f64, f64)> {
    let width = gray.width();
    let legacy_cap = (width as f64 * MAX_GUTTER_BAND_FRACTION).floor() as usize;
    let search_cap = (width as f64 * MAX_OFFSET_GUTTER_BAND_FRACTION).floor() as usize;
    let center = clamp_cutter(width, cutter_x);
    let lower = center.saturating_sub(search_cap).max(1);
    let upper = (center + search_cap).min(width.saturating_sub(1));
    if legacy_cap == 0
        || search_cap == 0
        || gray.height() < 16
        || lower >= center
        || upper <= center
    {
        return None;
    }
    let profile_start = lower.saturating_sub(legacy_cap);
    let profile_end = (upper + legacy_cap + 1).min(width);
    let profiles = GutterProfileWindow::compute(gray, profile_start..profile_end);
    let band = gutter_shadow_band_unprotected(gray, cutter_x, &profiles)?;
    Some(protect_fold_band_endpoints(gray, cutter_x, band, &profiles))
}

fn gutter_shadow_band_unprotected(
    gray: &GrayImage,
    cutter_x: f64,
    profiles: &GutterProfileWindow,
) -> Option<(f64, f64)> {
    let width = gray.width();
    let legacy_cap = (width as f64 * MAX_GUTTER_BAND_FRACTION).floor() as usize;
    let search_cap = (width as f64 * MAX_OFFSET_GUTTER_BAND_FRACTION).floor() as usize;
    let legacy_band = legacy_gutter_shadow_band(gray, cutter_x, profiles);
    let center = clamp_cutter(width, cutter_x);
    let lower = center.saturating_sub(search_cap).max(1);
    let upper = (center + search_cap).min(width.saturating_sub(1));
    if legacy_cap == 0
        || search_cap == 0
        || gray.height() < 16
        || lower >= center
        || upper <= center
    {
        return None;
    }
    // Each leaf supplies its own paper reference. A dark photograph on the
    // facing leaf must not lower the retained leaf's paper floor, which was
    // the reason the pale 125R shadow straddled every old gate. The upper
    // quartile of shoulder columns tolerates ordinary text without allowing
    // one near-white outlier to define the whole leaf.
    let shoulder_reference = |from: usize, to: usize| {
        (from < to).then(|| {
            let mut slice = profiles.slice(from..to).to_vec();
            slice.sort_by(|left, right| left.mean.total_cmp(&right.mean));
            slice[(slice.len() - 1) * 3 / 4]
        })
    };
    let left_reference = shoulder_reference(lower.saturating_sub(legacy_cap), lower)
        .or_else(|| shoulder_reference(0, lower.min(legacy_cap.max(1))))?;
    let right_reference =
        shoulder_reference((upper + 1).min(width), (upper + legacy_cap + 1).min(width))
            .or_else(|| shoulder_reference(width.saturating_sub(legacy_cap.max(1)), width))?;
    let columns = profiles.slice(lower..upper + 1);
    // A shadowed column is dark over nearly its whole height and has no ink in
    // it: paper still shows through wherever glyphs are, and ink is far darker
    // than the fold it sits in. Both tests are per column, so the band can only
    // grow through columns that are shadow and nothing else.
    let shadowed = |offset: usize, reference: ColumnProfile| {
        let profile = columns[offset];
        profile.bright <= reference.bright - MIN_GUTTER_BAND_DEPRESSION
            && profile.mean - profile.dark <= GUTTER_BAND_MAX_COLUMN_CONTRAST
    };
    let center_offset = center - lower;
    let valid_run = |left_offset: usize, right_offset: usize, reference: ColumnProfile| {
        let deepest = (left_offset..=right_offset)
            .map(|offset| reference.bright - columns[offset].bright)
            .fold(f64::MIN, f64::max);
        (deepest >= MIN_GUTTER_BAND_DEPRESSION).then_some((left_offset, right_offset))
    };
    let continuous_run = |range: Box<dyn Iterator<Item = usize>>, reference: ColumnProfile| {
        let run_is_long_enough = |first: usize, last: usize| {
            let run_length = first.abs_diff(last) + 1;
            let claimed_distance = first
                .abs_diff(center_offset)
                .max(last.abs_diff(center_offset));
            let minimum_columns = search_cap
                .div_ceil(80)
                .max(2)
                .max(claimed_distance.div_ceil(4));
            run_length >= minimum_columns
        };
        let mut current: Option<(usize, usize)> = None;
        let mut runs = Vec::new();
        for offset in range {
            if columns[offset].mean - columns[offset].dark > GUTTER_BAND_MAX_COLUMN_CONTRAST + 24.0
            {
                if let Some(run) = current.take() {
                    if run_is_long_enough(run.0, run.1) {
                        runs.push(run);
                    }
                }
                break;
            }
            if shadowed(offset, reference) {
                current = Some(current.map_or((offset, offset), |(first, _)| (first, offset)));
            } else if let Some(run) = current.take() {
                if run_is_long_enough(run.0, run.1) {
                    runs.push(run);
                }
            }
        }
        if let Some(run) = current {
            if run_is_long_enough(run.0, run.1) {
                runs.push(run);
            }
        }
        runs.into_iter()
            .filter_map(|(first, last)| valid_run(first.min(last), first.max(last), reference))
            .max_by(|left, right| {
                let left_depth = (left.0..=left.1)
                    .map(|offset| reference.bright - columns[offset].bright)
                    .fold(f64::MIN, f64::max);
                let right_depth = (right.0..=right.1)
                    .map(|offset| reference.bright - columns[offset].bright)
                    .fold(f64::MIN, f64::max);
                left_depth.total_cmp(&right_depth)
            })
    };
    let left_run = continuous_run(Box::new((0..=center_offset).rev()), left_reference);
    let right_run = continuous_run(Box::new(center_offset..columns.len()), right_reference);
    let mut left_edge = left_run.map_or(center, |(first, last)| lower + first.min(last));
    let mut right_edge = right_run
        .map_or(center, |(first, last)| lower + first.max(last) + 1)
        .min(width);
    // A few extra columns beyond the legacy band are too small to establish
    // an offset fold, but large enough to move the leaf origin and perturb
    // downstream component grouping. Keep the legacy boundary in that
    // ambiguous transition; only a materially offset run may extend it. The
    // compatibility detector and clamp may be removed only after the shared
    // corpus and native integration pins prove the wider detector never
    // contracts a pre-offset band on previously covered inputs.
    let minimum_offset_extension = legacy_cap.div_ceil(8).max(4);
    if let Some((legacy_left_edge, legacy_right_edge)) = legacy_band {
        let legacy_left_edge = legacy_left_edge as usize;
        let legacy_right_edge = legacy_right_edge as usize;
        if left_edge >= legacy_left_edge || legacy_left_edge - left_edge < minimum_offset_extension
        {
            left_edge = legacy_left_edge;
        }
        if right_edge <= legacy_right_edge
            || right_edge - legacy_right_edge < minimum_offset_extension
        {
            right_edge = legacy_right_edge;
        }
    }
    (left_edge < right_edge).then_some((left_edge as f64, right_edge as f64))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FoldSupportKind {
    None,
    Confident,
    Ambiguous,
}

#[derive(Clone, Copy, Debug, Default)]
struct FoldEndpointSupport {
    kind: Option<FoldSupportKind>,
    min_x: usize,
    max_x: usize,
}

/// Keep a measured fold exclusion from swallowing source-supported material.
/// The fold detector intentionally works on grayscale columns because a
/// shadow is not ink. This second pass looks only inside the already measured
/// corridor and asks whether any dark support behaves like glyphs or repeated
/// text rows. A continuous rail or fold shadow has no such shape and leaves
/// the measured band byte-for-byte unchanged.
fn protect_fold_band_endpoints(
    gray: &GrayImage,
    cutter_x: f64,
    (left_edge, right_edge): (f64, f64),
    profiles: &GutterProfileWindow,
) -> (f64, f64) {
    let cutter = clamp_cutter(gray.width(), cutter_x) as f64;
    let left_edge = left_edge.clamp(0.0, cutter);
    let right_edge = right_edge.clamp(cutter, gray.width() as f64);
    if gray.width() < 8 || gray.height() < 8 || left_edge >= right_edge {
        return (left_edge, right_edge);
    }

    let left_support = fold_endpoint_support(
        gray,
        left_edge.round().clamp(0.0, cutter) as usize,
        cutter as usize,
        profiles,
    );
    let right_support = fold_endpoint_support(
        gray,
        cutter as usize,
        right_edge.round().clamp(cutter, gray.width() as f64) as usize,
        profiles,
    );

    let left_edge = match left_support.kind {
        Some(FoldSupportKind::Confident) => (left_edge.round() as usize
            + left_support.max_x.saturating_add(1))
        .min(cutter as usize) as f64,
        Some(FoldSupportKind::Ambiguous) => cutter,
        Some(FoldSupportKind::None) | None => left_edge,
    };
    let right_edge = match right_support.kind {
        Some(FoldSupportKind::Confident) => {
            (right_edge.round() as usize).min(cutter as usize + right_support.min_x) as f64
        }
        Some(FoldSupportKind::Ambiguous) => cutter,
        Some(FoldSupportKind::None) | None => right_edge,
    };
    (left_edge, right_edge)
}

fn fold_endpoint_support(
    gray: &GrayImage,
    left: usize,
    right: usize,
    profile_window: &GutterProfileWindow,
) -> FoldEndpointSupport {
    if left >= right || right > gray.width() || gray.height() == 0 {
        return FoldEndpointSupport::default();
    }
    let width = right - left;
    let height = gray.height();
    let max_dark_pixels_per_column =
        (height as f64 * FOLD_SUPPORT_MAX_COLUMN_FRACTION).ceil() as usize;
    let profiles = profile_window.slice(left..right);
    let thresholds: Vec<f64> = profiles
        .iter()
        .map(|profile| profile.mean - FOLD_SUPPORT_PIXEL_CONTRAST)
        .collect();
    let mut support_mask = BinaryImage::new(width, height);
    let mut column_dark = vec![0usize; width];
    let mut dark_pixels = 0usize;
    let mut min_x = width;
    let mut max_x = 0;
    let mut row_has_support = vec![false; height];
    // A fold shadow can lower the whole corridor enough that its aggregate
    // quantile contrast looks flat even when a glyph is present. Use the
    // per-pixel threshold as the first test. The occupancy cap below still
    // rejects a continuous rail or shadow before it can become support.
    // Scan row-major for sequential cache access while keeping exact per-column counts.
    for y in 0..height {
        let row = &gray.row(y)[left..right];
        for (offset, (&pixel, &threshold)) in row.iter().zip(&thresholds).enumerate() {
            if threshold > 0.0 && f64::from(pixel) < threshold {
                column_dark[offset] += 1;
            }
        }
    }
    let active_cols: Vec<usize> = (0..width)
        .filter(|&offset| {
            column_dark[offset] > 0 && column_dark[offset] <= max_dark_pixels_per_column
        })
        .collect();
    if active_cols.is_empty() {
        return FoldEndpointSupport::default();
    }
    for (y, row_support) in row_has_support.iter_mut().enumerate() {
        let row = &gray.row(y)[left..right];
        for &offset in &active_cols {
            if f64::from(row[offset]) < thresholds[offset] {
                dark_pixels += 1;
                min_x = min_x.min(offset);
                max_x = max_x.max(offset);
                *row_support = true;
                support_mask.set(offset, y, true);
            }
        }
    }
    if dark_pixels == 0 {
        return FoldEndpointSupport::default();
    }

    let mut row_bands = Vec::new();
    let mut row_start = None;
    for (y, &has_support) in row_has_support.iter().enumerate() {
        match (row_start, has_support) {
            (None, true) => row_start = Some(y),
            (Some(start), false) => {
                row_bands.push((start, y));
                row_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = row_start {
        row_bands.push((start, height));
    }

    let components = ComponentMap::from_binary(&support_mask);
    let max_component_width = (gray.width() as f64 * FOLD_SUPPORT_MAX_COMPONENT_WIDTH_FRACTION)
        .ceil()
        .max(3.0) as usize;
    let max_component_height = (height as f64 * FOLD_SUPPORT_MAX_COMPONENT_HEIGHT_FRACTION)
        .ceil()
        .max(3.0) as usize;
    let max_component_area =
        (gray.width() as f64 * height as f64 * FOLD_SUPPORT_MAX_COMPONENT_AREA_FRACTION)
            .ceil()
            .max(8.0) as usize;
    let eligible_glyphs: Vec<&Component> = components
        .components()
        .iter()
        .filter(|component| {
            component.right < width
                && component.left < width
                && component.right - component.left < max_component_width
                && component.bottom - component.top < max_component_height
                && component.area <= max_component_area
        })
        .collect();
    let glyph_like_components = eligible_glyphs.len();
    let substantial_glyphs: Vec<&Component> = eligible_glyphs
        .iter()
        .copied()
        .filter(|component| component.area >= 4)
        .collect();
    let substantial_glyph_area: usize = substantial_glyphs.iter().map(|c| c.area).sum();
    let max_row_height = (height as f64 * FOLD_SUPPORT_MAX_ROW_HEIGHT_FRACTION)
        .ceil()
        .max(3.0) as usize;
    let short_support_rows = row_bands
        .iter()
        .all(|&(top, bottom)| bottom.saturating_sub(top) <= max_row_height);
    // A wide shadow corridor can contain both real printed glyphs and a long
    // shadow streak whose union merges `row_has_support` past `max_row_height`.
    // Measure glyph-only row bands and a multi-glyph cluster independently so
    // a merged shadow streak never disables text protection.
    let mut glyph_row_has_support = vec![false; height];
    for component in &eligible_glyphs {
        for flag in &mut glyph_row_has_support[component.top..=component.bottom] {
            *flag = true;
        }
    }
    let mut glyph_row_bands = Vec::new();
    let mut g_start = None;
    for (y, &has_support) in glyph_row_has_support.iter().enumerate() {
        match (g_start, has_support) {
            (None, true) => g_start = Some(y),
            (Some(start), false) => {
                glyph_row_bands.push((start, y));
                g_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = g_start {
        glyph_row_bands.push((start, height));
    }
    let short_glyph_rows = !glyph_row_bands.is_empty()
        && glyph_row_bands
            .iter()
            .all(|&(top, bottom)| bottom.saturating_sub(top) <= max_row_height);
    // Require separated, glyph-sized rows or a substantial cluster of real
    // glyph-sized components for confident support. This keeps a textured
    // scanner shadow from shrinking the measured fold band while never letting
    // shadow streaks or curved/vertical text disable protection.
    let repeated_rows = row_bands.len() >= FOLD_SUPPORT_MIN_REPEATED_ROWS
        && row_bands.len() as f64 / height as f64 <= 0.55
        && short_support_rows;
    let glyph_like = glyph_like_components >= 2 && (short_support_rows || short_glyph_rows);
    let glyph_cluster = substantial_glyphs.len() >= 4 && substantial_glyph_area >= 32;
    let confident = repeated_rows || glyph_like || glyph_cluster;
    let fill = dark_pixels as f64 / (width * height) as f64;
    let ambiguous = !confident
        && fill <= FOLD_SUPPORT_AMBIGUOUS_FILL
        && glyph_like_components <= 2
        && (short_support_rows || short_glyph_rows)
        && !eligible_glyphs.is_empty();
    let (out_min_x, out_max_x) = if !short_support_rows && !eligible_glyphs.is_empty() {
        let mut g_min = width;
        let mut g_max = 0;
        let source_glyphs = if !substantial_glyphs.is_empty() {
            &substantial_glyphs
        } else {
            &eligible_glyphs
        };
        for component in source_glyphs {
            g_min = g_min.min(component.left);
            g_max = g_max.max(component.right);
        }
        (g_min, g_max)
    } else {
        (min_x, max_x)
    };
    FoldEndpointSupport {
        kind: Some(if confident {
            FoldSupportKind::Confident
        } else if ambiguous {
            FoldSupportKind::Ambiguous
        } else {
            FoldSupportKind::None
        }),
        min_x: out_min_x,
        max_x: out_max_x,
    }
}

/// Replays the pre-offset measurement as a stability reference. The wider
/// detector may supersede it only when the newly claimed distance is large
/// enough to establish an offset fold rather than a reference-sensitive edge.
fn legacy_gutter_shadow_band(
    gray: &GrayImage,
    cutter_x: f64,
    profiles: &GutterProfileWindow,
) -> Option<(f64, f64)> {
    let width = gray.width();
    let cap = (width as f64 * MAX_GUTTER_BAND_FRACTION).floor() as usize;
    let center = clamp_cutter(width, cutter_x);
    let lower = center.saturating_sub(cap).max(1);
    let upper = (center + cap).min(width.saturating_sub(1));
    if cap == 0 || gray.height() < 16 || lower >= center || upper <= center {
        return None;
    }
    let shoulder_reference = |from: usize, to: usize| {
        (from < to).then(|| {
            let count = (to - from) as f64;
            profiles
                .slice(from..to)
                .iter()
                .fold(ColumnProfile::default(), |sums, profile| ColumnProfile {
                    mean: sums.mean + profile.mean / count,
                    bright: sums.bright + profile.bright / count,
                    dark: sums.dark + profile.dark / count,
                })
        })
    };
    let left_reference = shoulder_reference(lower.saturating_sub(cap), lower)?;
    let right_reference = shoulder_reference((upper + 1).min(width), (upper + cap + 1).min(width))?;
    let reference = left_reference.mean.min(right_reference.mean);
    let paper_limit =
        left_reference.bright.min(right_reference.bright) - MIN_GUTTER_BAND_DEPRESSION;
    let columns = profiles.slice(lower..upper + 1);
    let shadowed = |offset: usize| {
        let profile = columns[offset];
        profile.bright <= paper_limit
            && profile.mean - profile.dark <= GUTTER_BAND_MAX_COLUMN_CONTRAST
    };
    let center_offset = center - lower;
    let valid_run = |left_offset: usize, right_offset: usize| {
        let deepest = (left_offset..=right_offset)
            .map(|offset| reference - columns[offset].mean)
            .fold(f64::MIN, f64::max);
        (deepest >= MIN_GUTTER_BAND_DEPRESSION).then_some((left_offset, right_offset, deepest))
    };
    let anchored_run = |direction: isize| {
        let mut offset = center_offset as isize + direction;
        let mut first_shadow: Option<usize> = None;
        let mut last_shadow: Option<usize> = None;
        let mut consecutive_shadow = 0usize;
        let mut longest_shadow = 0usize;
        while offset >= 0 && (offset as usize) < columns.len() {
            let current = offset as usize;
            if current.abs_diff(center_offset) > cap {
                break;
            }
            let profile = columns[current];
            if profile.mean - profile.dark > GUTTER_BAND_MAX_COLUMN_CONTRAST + 24.0 {
                break;
            }
            if shadowed(current) {
                first_shadow = Some(first_shadow.map_or(current, |first| first.min(current)));
                last_shadow = Some(last_shadow.map_or(current, |last| last.max(current)));
                consecutive_shadow += 1;
                longest_shadow = longest_shadow.max(consecutive_shadow);
            } else {
                consecutive_shadow = 0;
            }
            offset += direction;
        }
        (longest_shadow >= 2).then(|| {
            valid_run(
                first_shadow.expect("a shadow run has a first column"),
                last_shadow.expect("a shadow run has a last column"),
            )
        })?
    };

    let run = if shadowed(center_offset) {
        let mut left_offset = center_offset;
        while left_offset > 0 && shadowed(left_offset - 1) {
            left_offset -= 1;
        }
        let mut right_offset = center_offset;
        while right_offset + 1 < columns.len() && shadowed(right_offset + 1) {
            right_offset += 1;
        }
        valid_run(left_offset, right_offset)
    } else {
        let left = anchored_run(-1);
        let right = anchored_run(1);
        match (left, right) {
            (Some(left), Some(right)) => Some((left.0, right.1, left.2.max(right.2))),
            (Some(left), None) => Some((left.0, center_offset, left.2)),
            (None, Some(right)) => Some((center_offset, right.1, right.2)),
            (None, None) => None,
        }
    }?;
    let left_edge = lower + run.0;
    let right_edge = (lower + run.1 + 1)
        .min(center.saturating_add(cap))
        .min(width);
    (left_edge < right_edge).then_some((left_edge as f64, right_edge as f64))
}

/// The luminance at or above which `target` rows of the column sit.
fn brightest_quantile(histogram: &[u32; 256], target: u32) -> f64 {
    let mut seen = 0u32;
    for (value, count) in histogram.iter().enumerate().rev() {
        seen += count;
        if seen >= target {
            return value as f64;
        }
    }
    0.0
}

/// The luminance at or below which `target` rows of the column sit.
fn darkest_quantile(histogram: &[u32; 256], target: u32) -> f64 {
    let mut seen = 0u32;
    for (value, count) in histogram.iter().enumerate() {
        seen += count;
        if seen >= target {
            return value as f64;
        }
    }
    255.0
}

fn clamp_cutter(width: usize, cutter_x: f64) -> usize {
    cutter_x.round().clamp(1.0, width.saturating_sub(1) as f64) as usize
}

fn scale_x(x: f64, from_width: usize, to_width: usize) -> f64 {
    x / from_width.max(1) as f64 * to_width as f64
}

/// The result detection returns for an already-resolved single-region layout,
/// without inspecting pixels.
pub(crate) fn single_page(width: usize, height: usize) -> SplitResult {
    let mut result = single(width, height, 1.0, SplitDiagnostics::default());
    result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
    result
}

/// Construct a certified two-page spread split from neural perception's 1D gutter
/// heatmap peak (already refined in a narrow minimum-ink column band).
pub(crate) fn perception_spread_at(
    width: usize,
    height: usize,
    x: f64,
    confidence: f64,
) -> SplitResult {
    let mut diagnostics = SplitDiagnostics {
        decision_x: x,
        whitespace_x: x,
        ..SplitDiagnostics::default()
    };
    diagnostics.fold_band = FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable);
    split_at(
        width,
        height,
        x,
        diagnostics.fold_band,
        LayoutClassification::TwoPageSpread,
        confidence.clamp(0.55, 0.96),
        diagnostics,
    )
}

fn single(
    width: usize,
    height: usize,
    confidence: f64,
    mut diagnostics: SplitDiagnostics,
) -> SplitResult {
    diagnostics.fold_band = FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable);
    let reconciliation = ReconciliationMetadata {
        tier1_verdict: LayoutClassification::SingleUncutPage,
        reconciled: false,
        cluster_agreement: 0.0,
    };
    SplitResult {
        classification: LayoutClassification::SingleUncutPage,
        confidence,
        cutter_x: None,
        pages: vec![page_polygon(0.0, width as f64, height)],
        split_seam: None,
        diagnostics,
        reconciliation,
        decision_basis: LayoutDecisionBasis::LocalEvidence,
        cohort_conflict: None,
        suggested_keep_half: None,
        physical_fold: None,
    }
}

fn split_at(
    width: usize,
    height: usize,
    x: f64,
    fold_band: FoldBand,
    classification: LayoutClassification,
    confidence: f64,
    mut diagnostics: SplitDiagnostics,
) -> SplitResult {
    diagnostics.fold_band = fold_band;
    let reconciliation = ReconciliationMetadata {
        tier1_verdict: classification,
        reconciled: false,
        cluster_agreement: 0.0,
    };
    SplitResult {
        classification,
        confidence,
        cutter_x: Some(x),
        pages: leaf_polygons(width, height, x, fold_band),
        split_seam: None,
        diagnostics,
        reconciliation,
        decision_basis: LayoutDecisionBasis::LocalEvidence,
        cohort_conflict: None,
        suggested_keep_half: None,
        physical_fold: None,
    }
}

fn leaf_polygons(width: usize, height: usize, x: f64, fold_band: FoldBand) -> Vec<Polygon> {
    let (left_edge, right_edge) = fold_band.edges(x, width);
    vec![
        page_polygon(0.0, left_edge, height),
        page_polygon(right_edge, width as f64, height),
    ]
}

fn page_polygon(left: f64, right: f64, height: usize) -> Polygon {
    Polygon {
        points: vec![
            Point::new(left, 0.0),
            Point::new(right, 0.0),
            Point::new(right, height as f64),
            Point::new(left, height as f64),
        ],
    }
}

fn mode_classification(mode: LayoutMode) -> LayoutClassification {
    match mode {
        LayoutMode::PageWithOffcut | LayoutMode::KeepLeft | LayoutMode::KeepRight => {
            LayoutClassification::PageWithOffcut
        }
        LayoutMode::TwoPage => LayoutClassification::TwoPageSpread,
        LayoutMode::Auto | LayoutMode::Single => LayoutClassification::SingleUncutPage,
    }
}

#[cfg(test)]
#[path = "split_tests.rs"]
mod tests;
