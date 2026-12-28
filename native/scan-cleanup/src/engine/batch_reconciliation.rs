//! Cross-page classification reconciliation.
use crate::engine::page_statistics::{
    bucket_classification, classification_bucket, dimensions_within_tolerance, median, ramp_local,
    robust_typographic_median,
};
use crate::engine::page_workflow::PageResultMetadata;
use crate::split::{CutterCorridor, DocumentPrior, LayoutClassification, LayoutDecisionBasis};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// A page's first-pass layout verdict, kept as provenance when reconciliation
/// analyzes the page again under the document prior.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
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
pub(crate) const CORRIDOR_MIN_ANCHORS: usize = 4;
const CORRIDOR_MIN_SPREAD_SHARE: f64 = 0.75;
const CORRIDOR_MAX_SCATTER: f64 = 0.15;
/// How far beyond its anchors' p10..p90 band a page's cut may sit, and how
/// many nearby anchors estimate where its own scan put the gutter.
const CORRIDOR_PADDING: f64 = 0.03;
const CORRIDOR_NEIGHBOR_ANCHORS: usize = 4;

/// What document reconciliation reads from one analyzed page. The browser
/// engine returns it beside the page's metadata, which does not carry it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReconciliationCandidate {
    pub(crate) cutter_x: Option<f64>,
    pub(crate) tier1_verdict: LayoutClassification,
    pub(crate) tier1_confidence: f64,
    pub(crate) candidate_cutter_ratio: Option<f64>,
    pub(crate) whitespace_score: f64,
    pub(crate) rotated_width: usize,
    pub(crate) rotated_height: usize,
    pub(crate) rotated_dpi: f64,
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
            rotated_dpi: metadata.rotated_dpi,
            calibration_stroke_width_px: metadata.calibration_stroke_width_px,
            calibration_x_height_px: metadata.calibration_x_height_px,
            reconciliation_eligible: metadata.reconciliation_eligible,
            excluded: metadata.excluded,
            document_prior: metadata.document_prior,
            tier1_basis: metadata.layout_decision_basis.unwrap_or_default(),
        }
    }

    /// Pixels of `other`'s raster per pixel of this one, for equal paper.
    fn scale_to(&self, other: &Self) -> f64 {
        other.rotated_dpi / self.rotated_dpi
    }

    /// Whether both sheets are the same paper size, whatever resolution each
    /// was analyzed at.
    fn shares_paper_size(&self, other: &Self) -> bool {
        let scale = self.scale_to(other);
        dimensions_within_tolerance(
            self.rotated_width as f64 * scale,
            other.rotated_width as f64,
        ) && dimensions_within_tolerance(
            self.rotated_height as f64 * scale,
            other.rotated_height as f64,
        )
    }

    /// Puts back the reconciliation inputs a page's metadata file does not
    /// carry, when this candidate was taken from that same analysis.
    pub(crate) fn restore(self, metadata: &mut PageResultMetadata) -> Result<(), String> {
        let restored = Self {
            tier1_confidence: self.tier1_confidence,
            candidate_cutter_ratio: self.candidate_cutter_ratio,
            whitespace_score: self.whitespace_score,
            rotated_width: self.rotated_width,
            rotated_height: self.rotated_height,
            rotated_dpi: self.rotated_dpi,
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
        metadata.rotated_dpi = self.rotated_dpi;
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
    // Sheets of one size share a cohort: every sheet whose paper matches that
    // size. A cohort built from its own reader has no first member, so the
    // order of the other sheets cannot move a sheet into another one.
    let mut sizes = BTreeMap::<_, Vec<usize>>::new();
    for &index in &eligible {
        let page = &results[index];
        sizes
            .entry((
                page.rotated_width,
                page.rotated_height,
                page.rotated_dpi.to_bits(),
            ))
            .or_default()
            .push(index);
    }

    // At a single resolution, matching extrema prove every reader has
    // exactly the same cohort and pixel scale. Keep reader order and the
    // original vote order. A chain of pairwise matches is insufficient.
    let one_cohort = sizes.len() > 1 && {
        let (&(min_width, _, dpi), _) = sizes.first_key_value().unwrap();
        let (&(max_width, _, _), _) = sizes.last_key_value().unwrap();
        let min_height = sizes.keys().map(|key| key.1).min().unwrap();
        let max_height = sizes.keys().map(|key| key.1).max().unwrap();
        sizes.keys().all(|key| key.2 == dpi)
            && dimensions_within_tolerance(min_width as f64, max_width as f64)
            && dimensions_within_tolerance(min_height as f64, max_height as f64)
    };
    let groups = if one_cohort {
        vec![sizes.into_values().flatten().collect()]
    } else {
        sizes.into_values().collect::<Vec<_>>()
    };

    for readers in groups {
        let reader = &results[readers[0]];
        let cluster = eligible
            .iter()
            .copied()
            .filter(|&index| results[index].shares_paper_size(reader))
            .collect::<Vec<_>>();
        // The prior is stated in the reading sheet's pixels.
        let scaled = |index: usize, px: f64| px * results[index].scale_to(reader);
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
                (metadata.tier1_verdict == LayoutClassification::TwoPageSpread
                    && metadata.tier1_basis == LayoutDecisionBasis::LocalEvidence)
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
            .map(|&index| scaled(index, results[index].rotated_width as f64))
            .collect::<Vec<_>>();
        let mut heights = cluster
            .iter()
            .map(|&index| scaled(index, results[index].rotated_height as f64))
            .collect::<Vec<_>>();
        widths.sort_by(f64::total_cmp);
        heights.sort_by(f64::total_cmp);
        let document_stroke_width_px =
            robust_typographic_median(cluster.iter().filter_map(|&index| {
                Some(scaled(index, results[index].calibration_stroke_width_px?))
            }));
        let document_x_height_px = robust_typographic_median(
            cluster
                .iter()
                .filter_map(|&index| Some(scaled(index, results[index].calibration_x_height_px?))),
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

        for index in readers {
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

            let decision_basis =
                crate::split::reconciled_decision_basis(metadata.tier1_basis, &decision, prior);
            // Only a cohort that takes ownership of the layout lends it its
            // agreement; a fallback the cohort did not back stays as weak as
            // its own analysis left it.
            let confidence = if decision_basis == LayoutDecisionBasis::AbstentionFallback {
                decision
                    .confidence
                    .min(metadata.tier1_confidence)
                    .min(crate::split::ABSTENTION_MAX_CONFIDENCE)
            } else {
                decision.confidence
            };
            actions.push(ReconciliationAction {
                index,
                change: PageReconciliation::Update {
                    prior,
                    classification: decision.classification,
                    confidence,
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
                    decision_basis,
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
/// that expectation inside it. `anchors` is in ascending page order, so the
/// nearest ones are found by walking outward from the page's position; an
/// equally distant pair yields the earlier page first.
fn page_corridor(
    anchors: &[(usize, f64)],
    index: usize,
    (p10, p90): (f64, f64),
    considered_count: usize,
) -> CutterCorridor {
    debug_assert!(anchors.windows(2).all(|pair| pair[0].0 < pair[1].0));
    let position = anchors.partition_point(|&(anchor, _)| anchor < index);
    let mut before = anchors[..position].iter().rev().peekable();
    let mut after = anchors[position..]
        .iter()
        .skip_while(|&&(anchor, _)| anchor == index)
        .peekable();
    let mut local = Vec::with_capacity(CORRIDOR_NEIGHBOR_ANCHORS);
    while local.len() < CORRIDOR_NEIGHBOR_ANCHORS {
        let earlier_first = match (before.peek(), after.peek()) {
            (Some(&&(earlier, _)), Some(&&(later, _))) => index - earlier <= later - index,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let next = if earlier_first {
            before.next()
        } else {
            after.next()
        };
        local.extend(next.map(|&(_, ratio)| ratio));
    }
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
#[path = "batch_reconciliation_tests.rs"]
mod tests;
