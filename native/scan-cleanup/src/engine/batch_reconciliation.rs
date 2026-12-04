//! Cross-page classification reconciliation.
use crate::engine::page_statistics::{
    bucket_classification, classification_bucket, dimensions_within_tolerance, median, ramp_local,
    robust_typographic_median,
};
use crate::engine::page_workflow::PageResultMetadata;
use crate::split::{CutterCorridor, DocumentPrior, LayoutClassification, LayoutDecisionBasis};
use serde::{Deserialize, Serialize};
/// A page's first-pass layout verdict, kept as provenance when reconciliation
/// analyzes the page again under the document prior.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Tier1Provenance {
    pub(crate) verdict: LayoutClassification,
    pub(crate) confidence: f64,
    pub(crate) candidate_cutter_ratio: Option<f64>,
    pub(crate) whitespace_score: f64,
    #[serde(default)]
    pub(crate) basis: LayoutDecisionBasis,
}

pub(crate) struct ReconciliationPolicy {
    pub(crate) minimum_confidence: f64,
    pub(crate) minimum_support: usize,
}

/// The policy an analyze manifest reconciles its pages under.
pub(crate) const MANIFEST_RECONCILIATION_POLICY: ReconciliationPolicy = ReconciliationPolicy {
    minimum_confidence: 0.60,
    minimum_support: 2,
};

/// A spread cohort backs cuts on abstaining sheets only with this many
/// accepted spread anchors, this share of its informative votes, and the
/// central 80% of its cutters inside this band.
const CORRIDOR_MIN_ANCHORS: usize = 4;
const CORRIDOR_MIN_SPREAD_SHARE: f64 = 0.75;
const CORRIDOR_MAX_SCATTER: f64 = 0.15;
/// How far beyond its anchors' p10..p90 band a page's cut may sit, and how
/// many nearby anchors estimate where its own scan put the gutter.
const CORRIDOR_PADDING: f64 = 0.03;
const CORRIDOR_NEIGHBOR_ANCHORS: usize = 4;

/// What document reconciliation reads from one analyzed page. The browser
/// engine returns it beside the page's metadata, which does not carry it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReconciliationCandidate {
    pub(crate) cutter_x: Option<f64>,
    pub(crate) tier1_verdict: LayoutClassification,
    pub(crate) tier1_confidence: f64,
    pub(crate) candidate_cutter_ratio: Option<f64>,
    pub(crate) whitespace_score: f64,
    pub(crate) rotated_width: usize,
    pub(crate) rotated_height: usize,
    pub(crate) calibration_stroke_width_px: Option<f64>,
    pub(crate) calibration_x_height_px: Option<f64>,
    pub(crate) reconciliation_eligible: bool,
    pub(crate) excluded: bool,
    pub(crate) document_prior: Option<crate::split::DocumentPrior>,
    /// What the first pass rests on. A whole-sheet fallback casts no vote.
    #[serde(default)]
    pub(crate) tier1_basis: LayoutDecisionBasis,
}

impl ReconciliationCandidate {
    pub(crate) fn of(metadata: &PageResultMetadata) -> Self {
        Self {
            cutter_x: metadata.cutter_x_px,
            tier1_verdict: metadata.tier1_verdict,
            tier1_confidence: metadata.tier1_confidence,
            candidate_cutter_ratio: metadata.candidate_cutter_ratio,
            whitespace_score: metadata.whitespace_score,
            rotated_width: metadata.rotated_width,
            rotated_height: metadata.rotated_height,
            calibration_stroke_width_px: metadata.calibration_stroke_width_px,
            calibration_x_height_px: metadata.calibration_x_height_px,
            reconciliation_eligible: metadata.reconciliation_eligible,
            excluded: metadata.excluded,
            document_prior: metadata.document_prior,
            tier1_basis: metadata.layout_decision_basis.unwrap_or_default(),
        }
    }

    /// Puts back the reconciliation inputs a page's metadata file does not
    /// carry, when this candidate was taken from that same analysis.
    #[cfg(any(test, all(target_family = "wasm", feature = "wasm-exports")))]
    pub(crate) fn restore(self, metadata: &mut PageResultMetadata) -> Result<(), String> {
        let restored = Self {
            tier1_confidence: self.tier1_confidence,
            candidate_cutter_ratio: self.candidate_cutter_ratio,
            whitespace_score: self.whitespace_score,
            rotated_width: self.rotated_width,
            rotated_height: self.rotated_height,
            calibration_stroke_width_px: self.calibration_stroke_width_px,
            calibration_x_height_px: self.calibration_x_height_px,
            reconciliation_eligible: self.reconciliation_eligible,
            ..Self::of(metadata)
        };
        if restored != self {
            return Err("A reconciliation candidate does not belong to its page analysis".into());
        }
        metadata.tier1_confidence = self.tier1_confidence;
        metadata.candidate_cutter_ratio = self.candidate_cutter_ratio;
        metadata.whitespace_score = self.whitespace_score;
        metadata.rotated_width = self.rotated_width;
        metadata.rotated_height = self.rotated_height;
        metadata.calibration_stroke_width_px = self.calibration_stroke_width_px;
        metadata.calibration_x_height_px = self.calibration_x_height_px;
        metadata.reconciliation_eligible = self.reconciliation_eligible;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReconciliationAction {
    pub(crate) index: usize,
    pub(crate) change: PageReconciliation,
}

/// How document reconciliation revises one analyzed page.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum PageReconciliation {
    /// Analyze the page again under the document prior; its first verdict
    /// stays as provenance.
    #[serde(rename_all = "camelCase")]
    Rerun {
        prior: crate::split::DocumentPrior,
        tier1: Tier1Provenance,
    },
    /// Take the document's layout decision without analyzing again.
    /// Never changes layout or evidence domains (those always emit `Rerun`).
    #[serde(rename_all = "camelCase")]
    Update {
        prior: crate::split::DocumentPrior,
        classification: LayoutClassification,
        confidence: f64,
        cutter_x: Option<f64>,
        tier1_verdict: LayoutClassification,
        cluster_agreement: f64,
        output_count: usize,
        decision_basis: LayoutDecisionBasis,
        first_pass_confidence: f64,
    },
}

impl PageReconciliation {
    /// Revises one page's analysis: the page's own for an update, the rerun
    /// under the prior for a rerun.
    pub(crate) fn apply(&self, metadata: &mut PageResultMetadata) {
        match *self {
            Self::Rerun { prior, tier1 } => {
                preserve_tier1_provenance_after_rerun(metadata, tier1, prior)
            }
            Self::Update {
                prior,
                classification,
                confidence,
                cutter_x,
                tier1_verdict,
                cluster_agreement,
                output_count,
                decision_basis,
                first_pass_confidence,
            } => {
                metadata.layout_decision_basis = Some(decision_basis);
                metadata.first_pass_confidence = Some(first_pass_confidence);
                if decision_basis != LayoutDecisionBasis::AbstentionFallback {
                    metadata.suggested_keep_half = None;
                }
                metadata.layout_classification = classification;
                metadata.layout_confidence = confidence;
                metadata.cutter_x_px = cutter_x;
                metadata.tier1_verdict = tier1_verdict;
                metadata.reconciled = false;
                metadata.cluster_agreement = cluster_agreement;
                metadata.document_prior = Some(prior);
                metadata.output_count = output_count;
                if classification != LayoutClassification::TwoPageSpread {
                    metadata.split_seam = None;
                }
            }
        }
    }
}

pub(crate) fn reconcile_classification_batch(
    results: &[ReconciliationCandidate],
    policy: ReconciliationPolicy,
) -> Vec<ReconciliationAction> {
    let mut actions = Vec::new();
    let eligible = results
        .iter()
        .enumerate()
        .filter(|(_, result)| result.reconciliation_eligible && result.document_prior.is_none())
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    for index in eligible {
        let metadata = results[index];
        if let Some(cluster) = clusters.iter_mut().find(|cluster| {
            let representative = results[cluster[0]];
            dimensions_within_tolerance(metadata.rotated_width, representative.rotated_width)
                && dimensions_within_tolerance(
                    metadata.rotated_height,
                    representative.rotated_height,
                )
        }) {
            cluster.push(index);
        } else {
            clusters.push(vec![index]);
        }
    }

    for cluster in clusters {
        // A whole-sheet fallback never voted: it looked for a spread and
        // could not decide, so it is no evidence for a single page.
        let confident = cluster
            .iter()
            .copied()
            .filter(|&index| {
                let result = results[index];
                result.tier1_confidence >= policy.minimum_confidence
                    && result.tier1_basis != LayoutDecisionBasis::AbstentionFallback
            })
            .collect::<Vec<_>>();
        let mut support = [0usize; 3];
        let mut confidence_sum = [0.0_f64; 3];
        for &index in &confident {
            let metadata = results[index];
            let bucket = classification_bucket(metadata.tier1_verdict);
            support[bucket] += 1;
            confidence_sum[bucket] += metadata.tier1_confidence;
        }
        let Some(dominant_bucket) = (0..support.len())
            .filter(|&bucket| support[bucket] >= policy.minimum_support)
            .max_by(|&left, &right| {
                support[left]
                    .cmp(&support[right])
                    .then_with(|| confidence_sum[left].total_cmp(&confidence_sum[right]))
            })
        else {
            continue;
        };
        let tied = (0..support.len()).any(|bucket| {
            bucket != dominant_bucket
                && support[bucket] == support[dominant_bucket]
                && (confidence_sum[bucket] - confidence_sum[dominant_bucket]).abs() < 1e-9
        });
        if tied {
            continue;
        }
        let dominant_layout = bucket_classification(dominant_bucket);
        let dominant_count = support[dominant_bucket];
        let consensus = dominant_count as f64 / confident.len().max(1) as f64;
        let mean_confidence = confidence_sum[dominant_bucket] / dominant_count as f64;
        // Layout analysis may use the 150 DPI working raster, but its cutter
        // is scaled back to the rotated input plane before it reaches page
        // metadata. `rotated_width` is that same plane, so this ratio remains
        // comparable across pages.
        let anchors = confident
            .iter()
            .filter_map(|&index| {
                let metadata = results[index];
                (metadata.tier1_verdict == LayoutClassification::TwoPageSpread)
                    .then_some(metadata.cutter_x)
                    .flatten()
                    .map(|cutter| (index, cutter / metadata.rotated_width.max(1) as f64))
            })
            .collect::<Vec<_>>();
        let mut cutter_ratios = anchors.iter().map(|&(_, ratio)| ratio).collect::<Vec<_>>();
        cutter_ratios.sort_by(f64::total_cmp);
        let cutter_ratio_median = (dominant_layout == LayoutClassification::TwoPageSpread)
            .then(|| median(&cutter_ratios))
            .flatten();
        if dominant_layout == LayoutClassification::TwoPageSpread && cutter_ratio_median.is_none() {
            continue;
        }
        // Interquartile scatter: a scanned book drifts a few points across
        // its length, and a wide gutter lets equally good cuts land at the
        // fold or mid-valley. Neither is the erratic cohort this penalizes.
        let cutter_spread = quantile(&cutter_ratios, 0.75) - quantile(&cutter_ratios, 0.25);
        let cutter_consistency = 1.0 - ramp_local(cutter_spread, 0.03, 0.12) * 0.40;
        let agreement_strength =
            (consensus * (0.65 + 0.25 * mean_confidence) * cutter_consistency).clamp(0.0, 0.95);
        let mut widths = cluster
            .iter()
            .map(|&index| results[index].rotated_width as f64)
            .collect::<Vec<_>>();
        let mut heights = cluster
            .iter()
            .map(|&index| results[index].rotated_height as f64)
            .collect::<Vec<_>>();
        widths.sort_by(f64::total_cmp);
        heights.sort_by(f64::total_cmp);
        let document_stroke_width_px = robust_typographic_median(
            cluster
                .iter()
                .filter_map(|&index| results[index].calibration_stroke_width_px),
        );
        let document_x_height_px = robust_typographic_median(
            cluster
                .iter()
                .filter_map(|&index| results[index].calibration_x_height_px),
        );
        let prior = crate::split::DocumentPrior {
            dominant_layout,
            cutter_ratio_median,
            cluster_dims: crate::split::ClusterDimensions {
                width: median(&widths).unwrap_or(1.0),
                height: median(&heights).unwrap_or(1.0),
            },
            agreement_strength,
            stroke_width_median_px: document_stroke_width_px,
            x_height_median_px: document_x_height_px,
            cutter_corridor: None,
        };
        if prior.validate().is_err() {
            continue;
        }
        let corridor_band = (dominant_layout == LayoutClassification::TwoPageSpread
            && anchors.len() >= CORRIDOR_MIN_ANCHORS
            && consensus >= CORRIDOR_MIN_SPREAD_SHARE)
            .then(|| {
                (
                    quantile(&cutter_ratios, 0.10),
                    quantile(&cutter_ratios, 0.90),
                )
            })
            .filter(|(p10, p90)| p90 - p10 <= CORRIDOR_MAX_SCATTER);

        for index in cluster {
            let metadata = results[index];
            let prior = corridor_band.map_or(prior, |band| DocumentPrior {
                cutter_corridor: Some(page_corridor(&anchors, index, band, confident.len())),
                ..prior
            });
            let authoritative = metadata.tier1_basis != LayoutDecisionBasis::AbstentionFallback;
            let decision = crate::split::reconcile_layout_decision(
                metadata.tier1_verdict,
                metadata.tier1_confidence,
                metadata.cutter_x,
                authoritative,
                metadata.rotated_width,
                metadata.rotated_height,
                prior,
                policy.minimum_confidence,
            );
            // Any reconciliation that changes the layout changes the per-leaf
            // evidence domains, so Auto mode must be recomputed on the final
            // rectangles rather than reusing the tier-1 recommendation. A
            // weak or abstaining page under a spread prior is analyzed again,
            // where only a cut verified on its own pixels can make it a spread.
            let rerun_with_prior = decision.reconciliation.reconciled
                || (prior.dominant_layout == LayoutClassification::TwoPageSpread
                    && (metadata.tier1_confidence < policy.minimum_confidence || !authoritative));
            if rerun_with_prior {
                actions.push(ReconciliationAction {
                    index,
                    change: PageReconciliation::Rerun {
                        prior,
                        tier1: Tier1Provenance {
                            verdict: metadata.tier1_verdict,
                            confidence: metadata.tier1_confidence,
                            candidate_cutter_ratio: metadata.candidate_cutter_ratio,
                            whitespace_score: metadata.whitespace_score,
                            basis: metadata.tier1_basis,
                        },
                    },
                });
                continue;
            }

            actions.push(ReconciliationAction {
                index,
                change: PageReconciliation::Update {
                    prior,
                    classification: decision.classification,
                    confidence: decision.confidence,
                    cutter_x: decision.cutter_x,
                    tier1_verdict: decision.reconciliation.tier1_verdict,
                    cluster_agreement: decision.reconciliation.cluster_agreement,
                    output_count: if metadata.excluded {
                        0
                    } else if decision.classification == LayoutClassification::TwoPageSpread {
                        2
                    } else {
                        1
                    },
                    decision_basis: crate::split::reconciled_decision_basis(
                        metadata.tier1_basis,
                        &decision,
                        prior,
                    ),
                    first_pass_confidence: metadata.tier1_confidence,
                },
            });
        }
    }
    actions
}

/// Linear-interpolated quantile of an ascending, non-empty slice.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        1 => sorted[0],
        length => {
            let position = q.clamp(0.0, 1.0) * (length - 1) as f64;
            let lower = position.floor() as usize;
            let upper = position.ceil() as usize;
            sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64)
        }
    }
}

/// The cohort corridor as one page reads it: its expected cutter is the
/// median of its nearest accepted anchors in document order, so a scan that
/// drifts across a volume is followed locally, and the band stretches to keep
/// that expectation inside it.
fn page_corridor(
    anchors: &[(usize, f64)],
    index: usize,
    (p10, p90): (f64, f64),
    considered_count: usize,
) -> CutterCorridor {
    let mut nearest = anchors
        .iter()
        .filter(|&&(anchor, _)| anchor != index)
        .copied()
        .collect::<Vec<_>>();
    nearest.sort_by_key(|&(anchor, _)| (anchor.abs_diff(index), anchor));
    let mut local = nearest
        .iter()
        .take(CORRIDOR_NEIGHBOR_ANCHORS)
        .map(|&(_, ratio)| ratio)
        .collect::<Vec<_>>();
    local.sort_by(f64::total_cmp);
    let expected = median(&local)
        .unwrap_or((p10 + p90) * 0.5)
        .clamp(0.20, 0.80);
    CutterCorridor {
        low_ratio: (p10.min(expected) - CORRIDOR_PADDING).clamp(0.20, expected),
        high_ratio: (p90.max(expected) + CORRIDOR_PADDING).clamp(expected, 0.80),
        expected_ratio: expected,
        anchor_count: anchors.len(),
        considered_count,
    }
}

pub(crate) fn preserve_tier1_provenance_after_rerun(
    metadata: &mut PageResultMetadata,
    tier1: crate::engine::batch_reconciliation::Tier1Provenance,
    prior: crate::split::DocumentPrior,
) {
    // A rerun that abstained again keeps the same class it could not prove
    // twice; it must not turn a weak first verdict into a confident one.
    if metadata.layout_decision_basis == Some(LayoutDecisionBasis::AbstentionFallback)
        && metadata.layout_classification == tier1.verdict
    {
        metadata.layout_confidence = metadata.layout_confidence.min(tier1.confidence);
    }
    // The page's own first pass did not reach this layout; the prior's
    // corridor or narrowed search did.
    if metadata.layout_classification != tier1.verdict
        && metadata.layout_decision_basis == Some(LayoutDecisionBasis::LocalEvidence)
    {
        metadata.layout_decision_basis = Some(LayoutDecisionBasis::CohortReconciled);
    }
    metadata.first_pass_confidence = Some(tier1.confidence);
    metadata.tier1_verdict = tier1.verdict;
    metadata.tier1_confidence = tier1.confidence;
    metadata.candidate_cutter_ratio = tier1.candidate_cutter_ratio;
    metadata.whitespace_score = tier1.whitespace_score;
    metadata.reconciled = metadata.layout_classification != tier1.verdict;
    metadata.cluster_agreement = if metadata.layout_classification == prior.dominant_layout {
        prior.agreement_strength
    } else {
        -prior.agreement_strength
    };
    metadata.document_prior = Some(prior);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split::LayoutClassification;
    fn candidate(
        verdict: LayoutClassification,
        confidence: f64,
        cutter_x: Option<f64>,
        candidate_cutter_ratio: Option<f64>,
    ) -> ReconciliationCandidate {
        ReconciliationCandidate {
            cutter_x,
            tier1_verdict: verdict,
            tier1_confidence: confidence,
            candidate_cutter_ratio,
            whitespace_score: 0.9,
            rotated_width: 240,
            rotated_height: 200,
            calibration_stroke_width_px: None,
            calibration_x_height_px: None,
            reconciliation_eligible: true,
            excluded: false,
            document_prior: None,
            tier1_basis: LayoutDecisionBasis::LocalEvidence,
        }
    }

    #[test]
    fn batch_policy_threshold_preserves_confident_minority_layouts() {
        for threshold in [0.60, 0.90] {
            for (majority, minority, cutter) in [
                (
                    LayoutClassification::SingleUncutPage,
                    LayoutClassification::TwoPageSpread,
                    Some(120.0),
                ),
                (
                    LayoutClassification::TwoPageSpread,
                    LayoutClassification::SingleUncutPage,
                    None,
                ),
            ] {
                for confidence in [threshold - 0.01, threshold] {
                    let majority_cutter =
                        (majority == LayoutClassification::TwoPageSpread).then_some(120.0);
                    let candidates = [
                        candidate(majority, 1.0, majority_cutter, Some(0.5)),
                        candidate(majority, 1.0, majority_cutter, Some(0.5)),
                        candidate(minority, confidence, cutter, Some(0.5)),
                    ];
                    let actions = reconcile_classification_batch(
                        &candidates,
                        ReconciliationPolicy {
                            minimum_confidence: threshold,
                            minimum_support: 2,
                        },
                    );
                    let change = actions
                        .iter()
                        .find(|action| action.index == 2)
                        .unwrap()
                        .change;
                    if confidence >= threshold {
                        match change {
                            PageReconciliation::Update {
                                classification,
                                cutter_x,
                                output_count,
                                ..
                            } => {
                                assert_eq!(classification, minority);
                                assert_eq!(cutter_x, cutter);
                                assert_eq!(output_count, usize::from(cutter.is_some()) + 1);
                            }
                            PageReconciliation::Rerun { .. } => {
                                panic!("confident minority must not rerun")
                            }
                        }
                    } else {
                        assert!(matches!(change, PageReconciliation::Rerun { .. }));
                    }
                }
            }
        }
    }

    #[test]
    fn invalid_cluster_prior_is_dropped_before_actions_are_built() {
        let mut candidates = vec![
            candidate(
                LayoutClassification::TwoPageSpread,
                0.92,
                Some(120.0),
                Some(0.5),
            ),
            candidate(
                LayoutClassification::TwoPageSpread,
                0.91,
                Some(120.0),
                Some(0.5),
            ),
            candidate(
                LayoutClassification::TwoPageSpread,
                0.90,
                Some(120.0),
                Some(0.5),
            ),
        ];
        for candidate in &mut candidates {
            candidate.rotated_width = 0;
            candidate.rotated_height = 0;
        }

        assert!(reconcile_classification_batch(
            &candidates,
            ReconciliationPolicy {
                minimum_confidence: 0.60,
                minimum_support: 2,
            },
        )
        .is_empty());
    }

    fn update_of(
        candidates: &[ReconciliationCandidate],
        index: usize,
    ) -> (
        LayoutClassification,
        Option<f64>,
        crate::split::DocumentPrior,
    ) {
        let actions = reconcile_classification_batch(candidates, MANIFEST_RECONCILIATION_POLICY);
        match actions
            .iter()
            .find(|action| action.index == index)
            .expect("the page is reconciled")
            .change
        {
            PageReconciliation::Update {
                classification,
                cutter_x,
                prior,
                ..
            } => (classification, cutter_x, prior),
            PageReconciliation::Rerun { .. } => panic!("the page must not rerun"),
        }
    }

    #[test]
    fn an_offcut_page_keeps_its_cutter_through_reconciliation() {
        let offcut = |confidence| {
            candidate(
                LayoutClassification::PageWithOffcut,
                confidence,
                Some(200.0),
                Some(200.0 / 240.0),
            )
        };
        let single = || candidate(LayoutClassification::SingleUncutPage, 1.0, None, None);

        // A cohort of offcut pages agrees with each of its members.
        let cohort = [offcut(0.9), offcut(0.9), offcut(0.9)];
        for index in 0..cohort.len() {
            let (classification, cutter_x, prior) = update_of(&cohort, index);
            assert_eq!(prior.dominant_layout, LayoutClassification::PageWithOffcut);
            assert_eq!(classification, LayoutClassification::PageWithOffcut);
            assert_eq!(cutter_x, Some(200.0));
        }

        // A confident offcut page among single pages keeps its own verdict.
        let minority = [single(), single(), offcut(0.9)];
        let (classification, cutter_x, prior) = update_of(&minority, 2);
        assert_eq!(prior.dominant_layout, LayoutClassification::SingleUncutPage);
        assert_eq!(classification, LayoutClassification::PageWithOffcut);
        assert_eq!(cutter_x, Some(200.0));

        // A doubtful one becomes a single page, so its evidence domain grows
        // back to the full raster and reconciliation must rerun analysis.
        let doubtful = [single(), single(), offcut(0.5)];
        let actions = reconcile_classification_batch(&doubtful, MANIFEST_RECONCILIATION_POLICY);
        let change = actions
            .iter()
            .find(|action| action.index == 2)
            .expect("the doubtful offcut is reconciled")
            .change;
        assert!(matches!(
            change,
            PageReconciliation::Rerun {
                prior: crate::split::DocumentPrior {
                    dominant_layout: LayoutClassification::SingleUncutPage,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn an_offcut_cutter_does_not_enter_the_spread_cutter_median() {
        let spread = || {
            candidate(
                LayoutClassification::TwoPageSpread,
                0.9,
                Some(120.0),
                Some(0.5),
            )
        };
        let spreads = [spread(), spread(), spread()];
        let with_offcut = [
            spread(),
            spread(),
            spread(),
            candidate(
                LayoutClassification::PageWithOffcut,
                0.9,
                Some(60.0),
                Some(0.25),
            ),
        ];

        let median =
            |candidates: &[ReconciliationCandidate]| update_of(candidates, 0).2.cutter_ratio_median;
        assert_eq!(median(&spreads), Some(0.5));
        assert_eq!(median(&with_offcut), Some(0.5));
        let (classification, cutter_x, ..) = update_of(&with_offcut, 3);
        assert_eq!(classification, LayoutClassification::PageWithOffcut);
        assert_eq!(cutter_x, Some(60.0));
    }

    fn spread_at(ratio: f64) -> ReconciliationCandidate {
        candidate(
            LayoutClassification::TwoPageSpread,
            0.95,
            Some(ratio * 240.0),
            Some(ratio),
        )
    }

    fn abstaining(confidence: f64) -> ReconciliationCandidate {
        ReconciliationCandidate {
            tier1_basis: LayoutDecisionBasis::AbstentionFallback,
            ..candidate(
                LayoutClassification::SingleUncutPage,
                confidence,
                None,
                None,
            )
        }
    }

    fn change_of(actions: &[ReconciliationAction], index: usize) -> PageReconciliation {
        actions
            .iter()
            .find(|action| action.index == index)
            .expect("the page is reconciled")
            .change
    }

    #[test]
    fn a_whole_sheet_fallback_casts_no_vote_and_is_always_analyzed_again() {
        // Even a fallback that still reports certainty, as stored results
        // from before the basis existed did, is neither a vote nor a
        // confident minority.
        let mut candidates = (0..4).map(|_| spread_at(0.5)).collect::<Vec<_>>();
        candidates.push(abstaining(1.0));
        candidates.push(abstaining(0.0));
        let actions = reconcile_classification_batch(&candidates, MANIFEST_RECONCILIATION_POLICY);
        for index in [4, 5] {
            match change_of(&actions, index) {
                PageReconciliation::Rerun { prior, tier1 } => {
                    assert_eq!(tier1.basis, LayoutDecisionBasis::AbstentionFallback);
                    let corridor = prior.cutter_corridor.expect("four anchors pass the gate");
                    assert_eq!((corridor.anchor_count, corridor.considered_count), (4, 4));
                }
                PageReconciliation::Update { .. } => panic!("a fallback must be analyzed again"),
            }
        }
    }

    #[test]
    fn a_drifting_book_keeps_strong_agreement_and_reads_its_cutter_locally() {
        // CPA Vol. 3: 51 accepted spreads drifting from 47% to 56% across the
        // volume, with an abstaining sheet near each end.
        let mut candidates = (0..51)
            .map(|index| spread_at(0.47 + 0.09 * index as f64 / 50.0))
            .collect::<Vec<_>>();
        candidates.insert(1, abstaining(0.0));
        candidates.push(abstaining(0.0));
        let actions = reconcile_classification_batch(&candidates, MANIFEST_RECONCILIATION_POLICY);
        let corridor_of = |index| match change_of(&actions, index) {
            PageReconciliation::Rerun { prior, .. } => {
                assert!(prior.agreement_strength >= 0.80, "{prior:?}");
                prior
                    .cutter_corridor
                    .expect("a drifting book passes the gate")
            }
            PageReconciliation::Update { .. } => panic!("a fallback must be analyzed again"),
        };
        let early = corridor_of(1);
        let late = corridor_of(candidates.len() - 1);
        assert!(early.expected_ratio < 0.48, "{early:?}");
        assert!(late.expected_ratio > 0.55, "{late:?}");
        for corridor in [early, late] {
            assert!(
                corridor.low_ratio <= 0.47 && corridor.high_ratio >= 0.56,
                "{corridor:?}"
            );
            assert_eq!((corridor.anchor_count, corridor.considered_count), (51, 51));
        }
    }

    #[test]
    fn an_erratic_or_small_cohort_never_backs_a_cut() {
        let erratic = [0.30, 0.70, 0.32, 0.68, 0.35, 0.65]
            .into_iter()
            .map(spread_at)
            .chain([abstaining(0.0)])
            .collect::<Vec<_>>();
        let small = [
            spread_at(0.5),
            spread_at(0.5),
            spread_at(0.5),
            abstaining(0.0),
        ];
        let minority = [
            spread_at(0.5),
            spread_at(0.5),
            spread_at(0.5),
            spread_at(0.5),
            candidate(LayoutClassification::SingleUncutPage, 0.9, None, None),
            candidate(LayoutClassification::SingleUncutPage, 0.9, None, None),
            abstaining(0.0),
        ];
        for candidates in [&erratic[..], &small[..], &minority[..]] {
            let actions =
                reconcile_classification_batch(candidates, MANIFEST_RECONCILIATION_POLICY);
            match change_of(&actions, candidates.len() - 1) {
                PageReconciliation::Rerun { prior, .. } => {
                    assert_eq!(prior.cutter_corridor, None, "{prior:?}")
                }
                PageReconciliation::Update { .. } => panic!("a fallback must be analyzed again"),
            }
        }
    }

    #[test]
    fn an_abstaining_rerun_never_raises_a_weak_first_verdict() {
        let prior = crate::split::DocumentPrior {
            dominant_layout: LayoutClassification::TwoPageSpread,
            cutter_ratio_median: Some(0.5),
            cluster_dims: crate::split::ClusterDimensions {
                width: 240.0,
                height: 200.0,
            },
            agreement_strength: 0.9,
            stroke_width_median_px: None,
            x_height_median_px: None,
            cutter_corridor: None,
        };
        let tier1 = Tier1Provenance {
            verdict: LayoutClassification::SingleUncutPage,
            confidence: 0.000_336,
            candidate_cutter_ratio: Some(0.70),
            whitespace_score: 0.999,
            basis: LayoutDecisionBasis::AbstentionFallback,
        };
        let mut rerun = crate::engine::document_analysis::tests::metadata(
            0,
            LayoutClassification::SingleUncutPage,
            0.5,
        );
        rerun.layout_decision_basis = Some(LayoutDecisionBasis::AbstentionFallback);
        preserve_tier1_provenance_after_rerun(&mut rerun, tier1, prior);
        assert_eq!(rerun.layout_confidence, 0.000_336);
        assert_eq!(rerun.first_pass_confidence, Some(0.000_336));
        assert_eq!(rerun.cluster_agreement, -0.9);

        // A cut the rerun found on the page's own pixels under the prior is
        // the cohort's doing, not the first pass's.
        let mut recovered = crate::engine::document_analysis::tests::metadata(
            0,
            LayoutClassification::TwoPageSpread,
            0.93,
        );
        preserve_tier1_provenance_after_rerun(&mut recovered, tier1, prior);
        assert_eq!(
            recovered.layout_decision_basis,
            Some(LayoutDecisionBasis::CohortReconciled)
        );
        assert!(recovered.reconciled);
        assert_eq!(recovered.layout_confidence, 0.93);
    }
}
