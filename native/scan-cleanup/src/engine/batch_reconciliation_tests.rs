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
        rotated_dpi: 150.0,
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

/// `page` scanned at `dpi` instead, on a sheet `width` inches at 150 dpi wide.
fn measured_at(page: ReconciliationCandidate, width: f64, dpi: f64) -> ReconciliationCandidate {
    let scale = dpi / 150.0;
    let px = |value: f64| (value * scale).round();
    ReconciliationCandidate {
        rotated_width: px(width) as usize,
        rotated_height: px(f64::from(page.rotated_height as u32)) as usize,
        rotated_dpi: dpi,
        cutter_x: page.cutter_x.map(|x| x / 240.0 * px(width)),
        ..page
    }
}

#[test]
fn the_order_of_other_sheets_does_not_change_a_sheets_cohort() {
    // Widths 1.5% apart: the middle sheet belongs with both, the outer two
    // not with each other, so whichever came first used to own the middle.
    let narrow = measured_at(spread_at(0.5), 1970.0, 150.0);
    let middle = measured_at(abstaining(0.0), 2000.0, 150.0);
    let wide = measured_at(
        candidate(LayoutClassification::SingleUncutPage, 0.9, None, None),
        2030.0,
        150.0,
    );
    let prior_of_middle = |others: [ReconciliationCandidate; 5]| {
        let mut pages = others.to_vec();
        pages.push(middle);
        let index = pages.len() - 1;
        match change_of(
            &reconcile_classification_batch(&pages, MANIFEST_RECONCILIATION_POLICY),
            index,
        ) {
            PageReconciliation::Rerun { prior, .. } | PageReconciliation::Update { prior, .. } => {
                (prior.dominant_layout, prior.cutter_ratio_median)
            }
        }
    };
    let spreads_first = prior_of_middle([narrow, narrow, narrow, wide, wide]);
    let singles_first = prior_of_middle([wide, wide, narrow, narrow, narrow]);
    assert_eq!(spreads_first, singles_first);
    assert_eq!(
        spreads_first,
        (LayoutClassification::TwoPageSpread, Some(0.5))
    );
}

#[test]
fn a_sheet_analyzed_at_another_resolution_keeps_its_cohort() {
    let calibrated = |page: ReconciliationCandidate, stroke, x_height| ReconciliationCandidate {
        calibration_stroke_width_px: Some(stroke),
        calibration_x_height_px: Some(x_height),
        ..page
    };
    let fine = calibrated(measured_at(spread_at(0.5), 240.0, 150.0), 3.0, 12.0);
    let coarse = measured_at(abstaining(0.0), 240.0, 100.0);
    let actions = reconcile_classification_batch(
        &[fine, fine, fine, fine, coarse],
        MANIFEST_RECONCILIATION_POLICY,
    );
    let PageReconciliation::Rerun { prior, .. } = change_of(&actions, 4) else {
        panic!("a fallback in a spread cohort must be analyzed again");
    };
    assert_eq!(prior.dominant_layout, LayoutClassification::TwoPageSpread);
    // The prior is stated in the pixels of the sheet that reads it.
    assert!(prior.applies_to_dimensions(coarse.rotated_width, coarse.rotated_height));
    assert_eq!(prior.stroke_width_median_px, Some(2.0));
    assert_eq!(prior.x_height_median_px, Some(8.0));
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
        let actions = reconcile_classification_batch(candidates, MANIFEST_RECONCILIATION_POLICY);
        match change_of(&actions, candidates.len() - 1) {
            PageReconciliation::Rerun { prior, .. } => {
                assert_eq!(prior.cutter_corridor, None, "{prior:?}")
            }
            PageReconciliation::Update { .. } => panic!("a fallback must be analyzed again"),
        }
    }
}

#[test]
fn a_page_reads_its_nearest_other_anchors_preferring_the_earlier_on_a_tie() {
    let anchors = [
        (1, 0.21),
        (3, 0.33),
        (4, 0.44),
        (5, 0.79),
        (6, 0.66),
        (9, 0.69),
    ];
    // Page 5 skips its own anchor; 4 and 6 are one page away, 3 two,
    // and 1 wins its tie with 9.
    let corridor = page_corridor(&anchors, 5, (0.30, 0.70), anchors.len());
    assert!(
        (corridor.expected_ratio - (0.33 + 0.44) * 0.5).abs() < 1e-12,
        "{corridor:?}"
    );
    // A page past the last anchor reads the four before it.
    let corridor = page_corridor(&anchors, 12, (0.30, 0.70), anchors.len());
    assert!(
        (corridor.expected_ratio - (0.66 + 0.69) * 0.5).abs() < 1e-12,
        "{corridor:?}"
    );
    // Fewer anchors than the neighbourhood are all read.
    let corridor = page_corridor(&anchors[..2], 0, (0.30, 0.70), 2);
    assert!(
        (corridor.expected_ratio - (0.21 + 0.33) * 0.5).abs() < 1e-12,
        "{corridor:?}"
    );
}

#[test]
fn a_fallback_takes_cohort_confidence_only_when_the_cohort_backs_it() {
    let single = || candidate(LayoutClassification::SingleUncutPage, 0.9, None, None);
    let offcut = || {
        candidate(
            LayoutClassification::PageWithOffcut,
            0.9,
            Some(60.0),
            Some(0.25),
        )
    };
    let update = |candidates: &[ReconciliationCandidate]| {
        let actions = reconcile_classification_batch(candidates, MANIFEST_RECONCILIATION_POLICY);
        match change_of(&actions, candidates.len() - 1) {
            PageReconciliation::Update {
                confidence,
                decision_basis,
                ..
            } => (confidence, decision_basis),
            PageReconciliation::Rerun { .. } => panic!("a single cohort updates in place"),
        }
    };

    // Three singles beside two offcuts agree too weakly to vouch for
    // the fallback, so it keeps its own capped confidence.
    let (confidence, basis) = update(&[
        single(),
        single(),
        single(),
        offcut(),
        offcut(),
        abstaining(0.4),
    ]);
    assert_eq!(basis, LayoutDecisionBasis::AbstentionFallback);
    assert_eq!(confidence, 0.4);
    // A legacy fallback that still reports certainty is capped too.
    let (confidence, basis) = update(&[
        single(),
        single(),
        single(),
        offcut(),
        offcut(),
        abstaining(1.0),
    ]);
    assert_eq!(basis, LayoutDecisionBasis::AbstentionFallback);
    assert!(confidence <= crate::split::ABSTENTION_MAX_CONFIDENCE);

    // A unanimous cohort backs it and lends it its agreement.
    let (confidence, basis) = update(&[single(), single(), single(), abstaining(0.4)]);
    assert_eq!(basis, LayoutDecisionBasis::CohortReconciled);
    assert!(confidence > 0.4, "{confidence}");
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

#[test]
fn only_certified_spread_cuts_anchor_the_cohort_corridor() {
    // Spread cuts reach the batch already certified, repaired ones included;
    // a sheet whose automatic cut could not be certified arrives as a
    // whole-sheet fallback and must neither vote nor anchor the corridor.
    let mut withdrawn = candidate(LayoutClassification::SingleUncutPage, 0.5, None, Some(0.62));
    withdrawn.tier1_basis = LayoutDecisionBasis::AbstentionFallback;
    let candidates = [
        candidate(
            LayoutClassification::TwoPageSpread,
            0.9,
            Some(120.0),
            Some(0.5),
        ),
        candidate(
            LayoutClassification::TwoPageSpread,
            0.9,
            Some(118.0),
            Some(0.49),
        ),
        // A locally repaired cut keeps its Tier 1 status and votes.
        candidate(
            LayoutClassification::TwoPageSpread,
            0.85,
            Some(112.0),
            Some(0.47),
        ),
        candidate(
            LayoutClassification::TwoPageSpread,
            0.9,
            Some(121.0),
            Some(0.5),
        ),
        withdrawn,
    ];
    let actions = reconcile_classification_batch(
        &candidates,
        ReconciliationPolicy {
            minimum_confidence: 0.6,
            minimum_support: 2,
        },
    );
    let rerun = actions
        .iter()
        .find(|action| action.index == 4)
        .expect("the withdrawn sheet is rerun against the cohort");
    let PageReconciliation::Rerun { prior, .. } = rerun.change else {
        panic!("an uncertified sheet is rerun, never moved by the batch");
    };
    let corridor = prior
        .cutter_corridor
        .expect("a spread cohort has a corridor");
    assert_eq!(corridor.anchor_count, 4);
    let median = prior.cutter_ratio_median.unwrap();
    assert!((median - 119.0 / 240.0).abs() < 1e-9, "median {median}");
    // The batch never moves a certified cut by itself.
    for action in actions.iter().filter(|action| action.index < 4) {
        if let PageReconciliation::Update { cutter_x, .. } = action.change {
            assert_eq!(cutter_x, candidates[action.index].cutter_x);
        }
    }
}

#[test]
fn a_divider_proposal_cannot_supply_its_own_book_evidence() {
    let mut pages = [abstaining(0.5); 6];
    // A newspaper of ambiguous full-height rules has no independent gutters.
    assert!(reconcile_classification_batch(&pages, MANIFEST_RECONCILIATION_POLICY).is_empty());
    pages[..4].fill(spread_at(0.5));
    for basis in [
        LayoutDecisionBasis::CohortReconciled,
        LayoutDecisionBasis::ExplicitOverride,
        LayoutDecisionBasis::LocalEvidence,
    ] {
        pages[3].tier1_basis = basis;
        let actions = reconcile_classification_batch(&pages, MANIFEST_RECONCILIATION_POLICY);
        let PageReconciliation::Rerun { prior, .. } = change_of(&actions, 4) else {
            panic!("expected a cohort rerun")
        };
        assert_eq!(
            prior.cutter_corridor.is_some(),
            basis == LayoutDecisionBasis::LocalEvidence
        );
    }
}
