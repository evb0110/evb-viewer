//! The page-level acquisition and cut decision, made once on the upright
//! canonical analysis plane before any leaf is measured.
//!
//! Order matters and is fixed here: the raw fold band is measured for the
//! provisional cut, vertical acquisition tracks are owned using the split's
//! provisional geometry only as search hints, and then the actual cut and the
//! fold strip it discards are certified against protected source support
//! minus that ownership. Leaf regions, crops, blankness and landmarks all read
//! the result. A pinned certified split replays its sealed boundaries and the
//! page plan's ownership instead of measuring either again.

use super::*;
use crate::domain::source_geometry::{
    CertifiedLeafBoundaries, CutterCertification, SourceCleanupGeometry,
    SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
};
#[cfg(test)]
use crate::edge_artifacts::vertical_tracks::detect_vertical_tracks;
use crate::edge_artifacts::vertical_tracks::{
    local_ink, measure_tracks, PaperColorModel, TrackSearch, VerticalOwnership,
};
use crate::split::cutter_safety::{
    own_tonal_fold, scanner_frame_support, ProtectedSupport, SupportInput, LOCAL_REPAIR_DOMAIN,
    LOCAL_REPAIR_REACH_FRACTION,
};
use crate::split::{LayoutDecisionBasis, SplitResult};
use crate::LayoutMode;
use scan_primitives::threshold::threshold_global;

pub(super) struct Input<'a> {
    /// The raw upright analysis plane, before any tone change.
    pub rotated: &'a GrayImage,
    pub color: Option<&'a RgbImage>,
    pub layout_plane: &'a GrayImage,
    pub threshold: Option<u8>,
    /// The full-resolution upright source, for the raw fold-band measurement.
    pub raw_source: &'a GrayImage,
    pub prepare_quality_raster: bool,
    pub effective_dpi: f64,
    pub calibration: PageCalibration,
    pub scale_x: f64,
    pub full_width: usize,
    pub full_height: usize,
    pub options: &'a CleanupOptions,
    pub document_prior: Option<DocumentPrior>,
    pub manual_protected: Option<&'a BinaryImage>,
}

pub(super) struct Output {
    /// Owned vertical acquisition support on the analysis grid.
    pub ownership_mask: Option<Arc<BinaryImage>>,
    pub fold_print: Option<Arc<BinaryImage>>,
    pub geometry: Option<SourceCleanupGeometry>,
}

pub(super) fn resolve(
    Input {
        rotated,
        color,
        layout_plane,
        threshold,
        raw_source,
        prepare_quality_raster,
        effective_dpi,
        calibration,
        scale_x,
        full_width,
        full_height,
        options,
        document_prior,
        manual_protected,
    }: Input<'_>,
    split: &mut SplitResult,
) -> Output {
    let sealed = options.sealed_leaf_boundaries();
    match sealed {
        Some(boundaries) => split.seal_leaf_boundaries(
            boundaries.left_end_x_normalized * full_width as f64,
            boundaries.right_start_x_normalized * full_width as f64,
            full_width,
            full_height,
        ),
        None => {
            if prepare_quality_raster && gutter_band_needs_raw_remeasurement(split) {
                split.remeasure_gutter_band_from_source(raw_source, full_width, full_height);
            }
        }
    }
    let (width, height) = (rotated.width(), rotated.height());
    let Some(threshold) = threshold.filter(|_| !options.ocr_mode && width > 0 && height > 0) else {
        return Output {
            ownership_mask: None,
            fold_print: None,
            geometry: None,
        };
    };
    let x_height = calibration.valid.then_some(calibration.x_height_px);
    let ink = std::cell::LazyCell::new(|| local_ink(rotated, effective_dpi));
    let unseeded_keep_half_spread =
        matches!(options.layout, LayoutMode::KeepLeft | LayoutMode::KeepRight)
            && options.manual_split_x.is_none()
            && options.automatic_split.is_none()
            && !matches!(
                split.diagnostics.fold_band,
                crate::split::FoldBand::Unmeasured {
                    reason: crate::split::FoldBandUnmeasuredReason::NoFoldEvidence,
                    ..
                }
            );
    let fold_print = options.manual_split_x.and_then(|_| {
        let fold = split.physical_fold?;
        let cut = split.cutter_x? * scale_x;
        let axis = fold.cutter_x * scale_x;
        // A word can displace the observed axis to either side of the fold.
        // Use the binding search corridor, but never let ink across the
        // divider corroborate a mark on the other leaf.
        let reach = crate::edge_artifacts::vertical_tracks::binding_reach(width, effective_dpi);
        let left = (cut.min(axis) - reach).max(0.0) as usize;
        let right = ((cut.max(axis) + reach).ceil() as usize).min(width);
        let dark = crate::split::cutter_safety::fold_ink(rotated, &ink.ink, left..right);
        let map = scan_primitives::ComponentMap::from_binary(&dark);
        let nominal = calibration.small_mark_text_height();
        let mut glyphs: Vec<_> = map
            .components()
            .iter()
            .filter(|c| {
                c.left > left
                    && c.right + 1 < right
                    && crate::content::is_glyph_sized(c, nominal)
                    && (c.right + 1 - c.left) as f64 <= 2.0 * nominal
            })
            .collect();
        glyphs.sort_unstable_by_key(|c| (c.top, c.left));
        let mut keep = vec![false; map.components().len() + 1];
        let cut = cut.round() as usize;
        let gap = nominal.ceil() as usize;
        // Group components on the same baseline into short, close runs.
        // A loose fragment on a frame or spine must not extend the crop.
        let mut rest = glyphs.as_mut_slice();
        while let Some(first) = rest.first() {
            let end = rest.partition_point(|c| c.top <= first.top + gap / 3);
            let (row, tail) = rest.split_at_mut(end);
            rest = tail;
            row.sort_unstable_by_key(|c| c.left);
            for run in row.chunk_by(|a, b| {
                a.right < b.left
                    && b.left <= a.right + 1 + gap
                    && (b.right < cut || a.left >= cut)
                    && a.bottom.abs_diff(b.bottom) <= gap / 2
            }) {
                if run.len() >= 3 {
                    for c in run {
                        keep[c.label as usize] = true;
                    }
                }
            }
        }
        keep.contains(&true)
            .then(|| Arc::new(map.retain(|c| keep[c.label as usize])))
    });
    // Protect this ink before tracing the binding. Otherwise the ribbon
    // can claim a word that crosses the dark trough as part of the spine.
    let combined = manual_protected
        .zip(fold_print.as_deref())
        .map(|(manual, print)| manual.or(print));
    let manual_protected = combined
        .as_ref()
        .or(manual_protected)
        .or(fold_print.as_deref());
    let (mut ownership, mut trial) = match options
        .source_cleanup_geometry
        .as_ref()
        .filter(|geometry| geometry.rotation_degrees == options.rotation)
    {
        // The page plan already measured this page: every render removes
        // exactly what it owned.
        Some(geometry) => (
            VerticalOwnership::from_ribbons(geometry.ribbons()),
            Default::default(),
        ),
        None => {
            let hints = binding_hints(split, scale_x, width, height, options);
            measure_tracks(&TrackSearch {
                raw: rotated,
                color,
                ink: &ink,
                dpi: effective_dpi,
                binding_hints: &hints,
                allow_divider: !matches!(options.layout, LayoutMode::Single),
                seam_supported: (split.classification == LayoutClassification::TwoPageSpread
                    && split.decision_basis != LayoutDecisionBasis::AbstentionFallback)
                    || unseeded_keep_half_spread
                    || (split.classification == LayoutClassification::PageWithOffcut
                        && (split.physical_fold.is_some()
                            || !matches!(
                                split.decision_basis,
                                LayoutDecisionBasis::AbstentionFallback
                                    | LayoutDecisionBasis::ExplicitOverride
                            ))),
                outer_sides: [true, true],
                manual_protected,
                x_height_px: x_height,
            })
        }
    };
    if trial.divider_detected
        && matches!(options.layout, LayoutMode::Auto)
        && !options.has_split_evidence()
        && split.classification == LayoutClassification::SingleUncutPage
    {
        split.withdraw_uncertified_cut(full_width, full_height, document_prior);
    }
    let corridor = document_prior
        .filter(|p| p.applies_to_dimensions(full_width, full_height))
        .and_then(|p| p.cutter_corridor)
        .filter(|c| c.anchor_count >= crate::engine::batch_reconciliation::CORRIDOR_MIN_ANCHORS);
    let permitted = |&x: &f64| {
        !options.has_split_evidence()
            && (matches!(options.layout, LayoutMode::TwoPage)
                || matches!(options.layout, LayoutMode::Auto)
                    && corridor.is_some_and(|c| {
                        (c.low_ratio..=c.high_ratio).contains(&(x / width as f64))
                    }))
    };
    let proposal = trial.divider_x.filter(permitted);
    let manual_physical_fold = split.physical_fold.filter(|fold| {
        options.manual_split_x.is_some() && fold.fold_band.has_suppression(fold.cutter_x)
    });
    // An offset shadow can be measured all the way back to the divider.
    // Only inset a manual leaf when the cut actually runs through the fold.
    if let (Some(fold), Some(cut)) = (manual_physical_fold, split.cutter_x) {
        let (left, right) = fold.fold_band.edges(fold.cutter_x, full_width);
        if !(left..=right).contains(&cut) {
            split.collapse_fold_band(full_width, full_height);
        }
    }
    let automatic_offcut = split.classification == LayoutClassification::PageWithOffcut
        && options.manual_split_x.is_none()
        && matches!(
            (options.layout, options.automatic_split.is_some()),
            (LayoutMode::Auto, _) | (LayoutMode::PageWithOffcut, true)
        );

    let leaf_boundaries = if sealed.is_some() {
        sealed
    } else if proposal.is_some()
        || split.classification == LayoutClassification::TwoPageSpread
        || automatic_offcut
        || unseeded_keep_half_spread
    {
        let binary = threshold_global(layout_plane, threshold);
        let mut cutter_owned = ownership.mask(width, height);
        let inset = split
            .cutter_x
            .filter(|&x| split.diagnostics.fold_band.has_suppression(x));
        let automatic = inset.map(|x| split.diagnostics.fold_band.edges(x, full_width));
        let manual = manual_physical_fold.map(|f| f.fold_band.edges(f.cutter_x, full_width));
        for (left, right) in automatic.into_iter().chain(manual) {
            own_tonal_fold(
                &mut cutter_owned,
                rotated,
                (
                    cut_columns(left * scale_x),
                    cut_columns((right * scale_x).ceil()).min(width),
                ),
                effective_dpi,
            );
        }
        let measure_support = |owned: &BinaryImage| {
            ProtectedSupport::measure(SupportInput {
                binary: &binary,
                faint: &ink.ink,
                owned: Some(owned),
                dpi: effective_dpi,
                x_height_px: x_height,
            })
        };
        if let Some(keep) = manual_protected {
            cutter_owned = cutter_owned.subtract(keep);
        }
        if let (Some((l, r)), Some(keep)) = (automatic, manual_protected) {
            let band = cut_columns(l * scale_x)..cut_columns((r * scale_x).ceil()).min(width);
            if (0..height).any(|y| band.clone().any(|x| keep.get(x, y))) {
                split.collapse_fold_band(full_width, full_height);
            }
        }
        ownership.add_cut_support(&mut cutter_owned);
        let support = measure_support(&cutter_owned);
        let scanner_support = || {
            let mut frame = scanner_frame_support(
                rotated,
                &binary,
                document_prior.is_some_and(|prior| prior.cutter_corridor.is_some()),
            );
            if let Some(protected) = manual_protected {
                frame = frame.subtract(protected);
            }
            if let Some(color) = color {
                let color_model = PaperColorModel::estimate(rotated, color);
                for y in 0..height {
                    for x in 0..width {
                        if frame.get(x, y) && color_model.is_chromatic(color.get(x, y)) {
                            frame.set(x, y, false);
                        }
                    }
                }
            }
            (frame.count_black() != 0).then(|| measure_support(&cutter_owned.or(&frame)))
        };
        let certified = if automatic_offcut {
            let cutter = split.cutter_x.expect("an offcut has a cutter").round() * scale_x;
            // A populated offcut is a fragment of the adjacent leaf. Its own
            // ink may be discarded, while the cut still has to clear print.
            let safe = if !split.has_empty_offcut_evidence()
                && split.diagnostics.offcut_populated_score > 0.0
            {
                support.cut_clear(cutter)
            } else {
                let [(kept, half)] =
                    output_regions(full_width, full_height, split, options.layout)[..]
                else {
                    unreachable!("an offcut retains exactly one region");
                };
                if half == PageHalf::Left {
                    support.clean(
                        cut_columns(kept.right() * scale_x).saturating_sub(1),
                        width - 1,
                    )
                } else {
                    support.clean(0, cut_columns((kept.x * scale_x).ceil()) + 1)
                }
            };
            if !safe {
                split.withdraw_offcut();
            }
            None
        } else if split.classification == LayoutClassification::TwoPageSpread
            || unseeded_keep_half_spread
        {
            certify_cut(
                split,
                &support,
                scanner_support,
                CertifyContext {
                    options,
                    document_prior,
                    scale_x,
                    analysis_width: width,
                    full_width,
                    full_height,
                    unseeded_keep_half_spread,
                },
            )
        } else {
            None
        };
        let result = certified.or_else(|| {
            let mid = proposal
                .filter(|_| split.classification != LayoutClassification::PageWithOffcut)?;
            let mut trial_mask = trial.mask(width, height);
            let physical = measure_support(&trial_mask);
            trial.add_cut_support(&mut trial_mask);
            let candidates = trial
                .core
                .clone()
                .map(|x| (x as f64 / scale_x).round() * scale_x)
                .filter(permitted);
            let nearest = |proof: &ProtectedSupport| {
                candidates
                    .clone()
                    .filter(|&x| proof.cut_clear(x))
                    .min_by(|a, b| (a - mid).abs().total_cmp(&(b - mid).abs()))
            };
            let x = nearest(&physical)
                .or_else(|| nearest(&measure_support(&trial_mask.or(&cutter_owned))))?;
            *split = crate::split::observed_spread_at(full_width, full_height, x / scale_x, 0.95);
            split.decision_basis = if matches!(options.layout, LayoutMode::Auto) {
                LayoutDecisionBasis::CohortReconciled
            } else {
                LayoutDecisionBasis::ExplicitOverride
            };
            split.diagnostics.decision_x = x;
            split.diagnostics.whitespace_x = 0.;
            let ratio = x / scale_x / full_width as f64;
            Some(CertifiedLeafBoundaries {
                left_end_x_normalized: ratio,
                right_start_x_normalized: ratio,
                certification: CutterCertification::Kept,
            })
        });
        if let Some(x) = split.cutter_x.filter(|_| {
            trial.divider_x.is_some()
                && split.classification == LayoutClassification::TwoPageSpread
                && (result.is_some() || options.manual_split_x.is_some())
        }) {
            let cut = cut_columns(x * scale_x).min(width - 1);
            let marks = binary.or(&ink.ink);
            trial.beside_cut(cut, &marks, effective_dpi, manual_protected);
            ownership.adopt_divider(trial, width, height);
        }
        result
    } else {
        None
    };
    let ownership_mask = (!ownership.is_empty()).then(|| Arc::new(ownership.mask(width, height)));
    Output {
        fold_print,
        ownership_mask,
        geometry: Some(SourceCleanupGeometry {
            schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
            rotation_degrees: options.rotation,
            grid_width_px: width as u32,
            grid_height_px: height as u32,
            leaf_boundaries,
            vertical_ownership: ownership.encoded(),
        }),
    }
}

/// Independent binding axes for the track search: the provisional cut, the
/// observed whitespace, decision and scored fold lines, and the sheet's middle
/// on a spread-shaped sheet. None of them alone is the track's axis.
fn binding_hints(
    split: &SplitResult,
    scale_x: f64,
    width: usize,
    height: usize,
    options: &CleanupOptions,
) -> Vec<f64> {
    let aspect = width as f64 / height.max(1) as f64;
    if aspect < 1.0 && split.classification == LayoutClassification::SingleUncutPage {
        return Vec::new();
    }
    let diag = &split.diagnostics;
    [
        split.cutter_x.map(|cutter| cutter * scale_x),
        split.physical_fold.map(|fold| fold.cutter_x * scale_x),
        (diag.decision_x > 0.0).then_some(diag.decision_x),
        (diag.whitespace_x > 0.0).then_some(diag.whitespace_x),
        (diag.fold_score > 0.0).then_some(diag.fold_x),
        (aspect >= 1.15 || options.facing_pair_geometry).then_some(width as f64 * 0.5),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[derive(Clone, Copy)]
struct CertifyContext<'a> {
    options: &'a CleanupOptions,
    document_prior: Option<DocumentPrior>,
    scale_x: f64,
    analysis_width: usize,
    full_width: usize,
    full_height: usize,
    unseeded_keep_half_spread: bool,
}

/// Certifies the page's cut before either leaf is measured. Operator cuts
/// keep their position and only lose an unsafe automatic fold inset; every
/// automatic cut is kept, collapsed, repaired inside its authorized corridor
/// or withdrawn.
fn certify_cut(
    split: &mut SplitResult,
    support: &ProtectedSupport,
    scanner_support: impl FnOnce() -> Option<ProtectedSupport>,
    context: CertifyContext<'_>,
) -> Option<CertifiedLeafBoundaries> {
    let CertifyContext {
        options,
        document_prior,
        scale_x,
        analysis_width,
        full_width,
        full_height,
        unseeded_keep_half_spread,
    } = context;
    let cutter = split.cutter_x?;
    let rounded = cutter
        .round()
        .clamp(1.0, full_width.saturating_sub(1) as f64);
    let to_analysis = |x: f64| x * scale_x;
    let (fold_left, fold_right) = split.diagnostics.fold_band.edges(rounded, full_width);
    let fold = (
        to_analysis(fold_left.round()),
        to_analysis(fold_right.round()),
    );
    let cut = to_analysis(rounded);
    // Only a manual split (or OCR mode) owns its cut coordinate. Both Auto
    // and an explicit force-two-page request without a manual split rely on an
    // automatic cut position that must be certified against protected source
    // support. An explicit force-two-page layout without an Auto-pinned split
    // never withdraws a spread back into a single page when no clean corridor
    // exists (for example, a full-bleed continuous-tone spread).
    let operator_cut = options.manual_split_x.is_some()
        || options.ocr_mode
        || (!matches!(options.layout, LayoutMode::Auto | LayoutMode::TwoPage)
            && !unseeded_keep_half_spread);
    let collapse_unsafe_fold = |split: &mut SplitResult| {
        if fold.1 - fold.0 > 0.5 && !support.clean(cut_columns(fold.0), cut_columns(fold.1) + 1) {
            split.collapse_fold_band(full_width, full_height);
        }
    };
    if operator_cut {
        // The operator owns the cut; the automatic fold inset may still not
        // discard protected print.
        collapse_unsafe_fold(split);
        return None;
    }
    let can_withdraw =
        options.pins_automatic_spread_split() || matches!(options.layout, LayoutMode::Auto);
    let width = analysis_width as f64;
    let cohort = split.decision_basis == LayoutDecisionBasis::CohortReconciled;
    let prior_corridor = document_prior.filter(|_| cohort).and_then(|prior| {
        prior
            .cutter_ratio_median
            .map(|median| prior.repair_corridor(median))
    });
    let (corridor, expected) = match prior_corridor {
        Some((low, high, expected)) => (
            (
                low.max(LOCAL_REPAIR_DOMAIN.0) * width,
                high.min(LOCAL_REPAIR_DOMAIN.1) * width,
            ),
            expected * width,
        ),
        None => {
            let reach = LOCAL_REPAIR_REACH_FRACTION * width;
            (
                (
                    (cut - reach).max(LOCAL_REPAIR_DOMAIN.0 * width),
                    (cut + reach).min(LOCAL_REPAIR_DOMAIN.1 * width),
                ),
                cut,
            )
        }
    };
    let certify = |support: &ProtectedSupport| support.certify(cut, fold, corridor, expected);
    let Some(certified) = certify(support).or_else(|| scanner_support().as_ref().and_then(certify))
    else {
        if unseeded_keep_half_spread {
            split.fallback_keep_half_to_middle(full_width, full_height);
        } else if can_withdraw {
            split.withdraw_uncertified_cut(full_width, full_height, document_prior);
        } else {
            collapse_unsafe_fold(split);
        }
        return None;
    };
    match certified.certification {
        CutterCertification::Kept => {}
        CutterCertification::FoldCollapsed => split.collapse_fold_band(full_width, full_height),
        CutterCertification::Repaired => {
            split.move_to_certified_cut(certified.x / scale_x, certified.x, full_width, full_height)
        }
    }
    if unseeded_keep_half_spread {
        split.diagnostics.fold_band = crate::split::FoldBand::unmeasured(
            crate::split::FoldBandUnmeasuredReason::NotApplicable,
        );
        return None;
    }
    let cutter = split.cutter_x?;
    let (left, right) = split.diagnostics.fold_band.edges(cutter, full_width);
    Some(CertifiedLeafBoundaries {
        left_end_x_normalized: left / full_width.max(1) as f64,
        right_start_x_normalized: right / full_width.max(1) as f64,
        certification: certified.certification,
    })
}

fn cut_columns(value: f64) -> usize {
    value.floor().max(0.0) as usize
}

#[cfg(test)]
#[path = "source_cleanup_tests.rs"]
mod tests;
