//! Explicit `LayoutMode::TwoPage` fallback when a spread carries no whitespace
//! gutter (for example, a full-bleed continuous-tone spread or a narrow raster).

use super::{
    split_at, spread_at, AnalysisImage, FoldBand, FoldBandUnmeasuredReason, LayoutClassification,
    LayoutDecisionBasis, SoftGutterCandidate, SplitDiagnostics, SplitResult,
};
use scan_primitives::GrayImage;

pub(super) fn forced_two_page_fallback(
    gray: &GrayImage,
    analysis: &AnalysisImage<'_>,
    prior_ratio: Option<(f64, f64)>,
    physical_spine: Option<SoftGutterCandidate>,
    diagnostics: &mut SplitDiagnostics,
) -> SplitResult {
    if analysis.gray.width() < 2 {
        let mut result = split_at(
            gray.width(),
            gray.height(),
            gray.width() as f64 * 0.5,
            FoldBand::unmeasured(FoldBandUnmeasuredReason::MeasurementUnavailable),
            LayoutClassification::TwoPageSpread,
            1.0,
            *diagnostics,
        );
        result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
        return result;
    }
    let width_f = analysis.gray.width() as f64;
    let decision_x = prior_ratio
        .filter(|&(ratio, _)| (0.42..=0.58).contains(&ratio))
        .map(|(ratio, _)| ratio * width_f)
        .or_else(|| {
            physical_spine
                .filter(|spine| {
                    spine.score >= 0.45
                        && spine.mean_depression >= 12.0
                        && spine.vertical_coverage >= 0.85
                        && (0.46..=0.54).contains(&(spine.x / width_f))
                })
                .map(|spine| spine.x)
        })
        .unwrap_or(width_f * 0.5);
    diagnostics.decision_x = decision_x;
    let mut result = spread_at(gray, analysis, decision_x, 1.0, diagnostics);
    result.decision_basis = LayoutDecisionBasis::ExplicitOverride;
    result
}
