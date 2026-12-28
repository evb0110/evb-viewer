use super::*;
use crate::protocol::manifest_v3::CanvasScope;
use crate::split::SplitDiagnostics;
use crate::OrthogonalRotation;

pub(crate) fn metadata(
    index: usize,
    layout: LayoutClassification,
    confidence: f64,
) -> PageResultMetadata {
    let spread = layout == LayoutClassification::TwoPageSpread;
    PageResultMetadata {
        version: crate::protocol::manifest_v3::VERSION,
        source_page_index: index,
        layout_classification: layout,
        layout_confidence: confidence,
        cutter_x_px: spread.then_some(120.0),
        split_seam: None,
        rotation_degrees: OrthogonalRotation::None,
        canvas_scope: CanvasScope::default(),
        excluded: false,
        blank_outputs_skipped: 0,
        output_count: usize::from(spread) + 1,
        outputs: Vec::new(),
        tier1_verdict: layout,
        reconciled: false,
        cluster_agreement: 0.0,
        split_diagnostics: SplitDiagnostics::default(),
        document_prior: None,
        text_axis: None,
        recommended_output_mode: None,
        recommended_output_mode_confidence: None,
        recommended_output_mode_reason: None,
        soft_alpha_foreground_recommendation: None,
        output_mode_diagnostics: None,
        alternate_view: false,
        alternate_view_proposal: None,
        layout_decision_basis: Some(crate::split::LayoutDecisionBasis::LocalEvidence),
        first_pass_confidence: None,
        cohort_conflict: None,
        suggested_keep_half: None,
        source_cleanup_geometry: None,
        rotated_width: 240,
        rotated_height: 200,
        rotated_dpi: 150.0,
        candidate_cutter_ratio: Some(0.5),
        whitespace_score: 0.9,
        reconciliation_eligible: true,
        tier1_confidence: confidence,
        calibration_stroke_width_px: None,
        calibration_x_height_px: None,
    }
}

/// A spread every split gate accepted, cut near the middle of its plane.
fn proven_spread(index: usize) -> PageResultMetadata {
    let mut spread = metadata(index, LayoutClassification::TwoPageSpread, 0.9);
    let diagnostics = &mut spread.split_diagnostics;
    diagnostics.independent_spread_cues = 4;
    diagnostics.central_position_gate_passed = true;
    diagnostics.bilateral_gate_passed = true;
    diagnostics.aspect_support_gate_passed = true;
    diagnostics.evidence_agreement_gate_passed = true;
    diagnostics.decision_x = 121.0;
    spread
}

fn plain_page() -> AnalysisPage<'static> {
    AnalysisPage {
        document_prior: None,
        alternate_view: None,
        placement: None,
    }
}

fn document(pages: Vec<AnalysisPage<'_>>) -> AnalysisDocument<'_> {
    AnalysisDocument {
        pages,
        document_canvas: None,
        preview: true,
        allow_failed_pages: false,
    }
}

/// A portrait CropBox inside a landscape MediaBox: a geometry-only candidate.
fn portrait_crop_of_landscape_sheet() -> AlternateView {
    AlternateView {
        primary_width_points: 300.0,
        primary_height_points: 420.0,
        width_points: 600.0,
        height_points: 420.0,
        options: CleanupOptions::default(),
    }
}

fn analyzed(job: AnalysisJob, metadata: PageResultMetadata) -> PageAnalysis {
    PageAnalysis {
        job,
        metadata: Some(metadata),
    }
}

fn jobs(step: AnalysisStep) -> Vec<AnalysisJob> {
    match step {
        AnalysisStep::Analyze(jobs) => jobs,
        AnalysisStep::Finished(_) => panic!("the plan finished early"),
    }
}

fn finished(step: AnalysisStep) -> Vec<PageResultMetadata> {
    match step {
        AnalysisStep::Finished(pages) => pages.into_iter().map(Option::unwrap).collect(),
        AnalysisStep::Analyze(jobs) => panic!("the plan still asks for {jobs:?}"),
    }
}

#[test]
fn every_page_is_analyzed_on_its_primary_view_first() {
    let document = document(vec![plain_page(), plain_page(), plain_page()]);
    let first = jobs(next_analysis_step(&document, &[]).unwrap());
    assert_eq!(
        first
            .iter()
            .map(|job| (job.index, job.view, job.rerun))
            .collect::<Vec<_>>(),
        (0..3)
            .map(|index| (index, AnalysisView::Primary, false))
            .collect::<Vec<_>>(),
    );
    let analyses = first
        .into_iter()
        .map(|job| {
            analyzed(
                job,
                metadata(job.index, LayoutClassification::SingleUncutPage, 0.9),
            )
        })
        .collect::<Vec<_>>();
    let pages = finished(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(pages.len(), 3);
    assert!(pages.iter().all(|page| !page.alternate_view));
}

#[test]
fn a_doubtful_minority_page_is_rerun_under_the_prior_and_keeps_its_first_verdict() {
    let document = document((0..4).map(|_| plain_page()).collect());
    let mut analyses = jobs(next_analysis_step(&document, &[]).unwrap())
        .into_iter()
        .map(|job| {
            let page = if job.index == 3 {
                metadata(3, LayoutClassification::SingleUncutPage, 0.4)
            } else {
                metadata(job.index, LayoutClassification::TwoPageSpread, 0.92)
            };
            analyzed(job, page)
        })
        .collect::<Vec<_>>();
    let reruns = jobs(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(reruns.len(), 1);
    let rerun = reruns[0];
    assert_eq!(
        (rerun.index, rerun.view, rerun.rerun),
        (3, AnalysisView::Primary, true)
    );
    let prior = rerun
        .document_prior
        .expect("a rerun carries the document prior");
    assert_eq!(prior.dominant_layout, LayoutClassification::TwoPageSpread);
    analyses.push(analyzed(
        rerun,
        metadata(3, LayoutClassification::TwoPageSpread, 0.9),
    ));
    let pages = finished(next_analysis_step(&document, &analyses).unwrap());
    let page = &pages[3];
    assert_eq!(
        page.layout_classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(page.tier1_verdict, LayoutClassification::SingleUncutPage);
    assert_eq!(page.tier1_confidence, 0.4);
    assert!(page.reconciled);
    assert_eq!(page.document_prior, Some(prior));
}

#[test]
fn a_rerun_under_another_prior_is_refused() {
    let document = document((0..4).map(|_| plain_page()).collect());
    let mut analyses = jobs(next_analysis_step(&document, &[]).unwrap())
        .into_iter()
        .map(|job| {
            let layout = if job.index == 3 {
                LayoutClassification::SingleUncutPage
            } else {
                LayoutClassification::TwoPageSpread
            };
            analyzed(
                job,
                metadata(job.index, layout, if job.index == 3 { 0.4 } else { 0.92 }),
            )
        })
        .collect::<Vec<_>>();
    let mut rerun = jobs(next_analysis_step(&document, &analyses).unwrap())[0];
    rerun.document_prior = None;
    analyses.push(analyzed(
        rerun,
        metadata(3, LayoutClassification::TwoPageSpread, 0.9),
    ));
    let error = next_analysis_step(&document, &analyses).err().unwrap();
    assert!(
        error.message.contains("does not belong"),
        "{}",
        error.message
    );
}

#[test]
fn a_portrait_crop_is_kept_and_only_a_proven_spread_is_proposed() {
    let view = portrait_crop_of_landscape_sheet();
    let document = document(vec![AnalysisPage {
        document_prior: None,
        alternate_view: Some(&view),
        placement: None,
    }]);
    let primary = jobs(next_analysis_step(&document, &[]).unwrap())[0];
    let analyses = vec![analyzed(
        primary,
        metadata(0, LayoutClassification::SingleUncutPage, 0.8),
    )];
    let alternate = jobs(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(alternate.len(), 1);
    assert_eq!(
        (
            alternate[0].view,
            alternate[0].rerun,
            alternate[0].document_prior
        ),
        (AnalysisView::Alternate, false, None)
    );

    let mut weak = proven_spread(0);
    weak.split_diagnostics.bilateral_gate_passed = false;
    let mut with_weak = analyses.clone();
    with_weak.push(analyzed(alternate[0], weak));
    let kept = finished(next_analysis_step(&document, &with_weak).unwrap());
    assert_eq!(
        kept[0].layout_classification,
        LayoutClassification::SingleUncutPage
    );
    assert!(kept[0].alternate_view_proposal.is_none());

    let mut off_center = proven_spread(0);
    off_center.cutter_x_px = Some(20.0);
    let mut with_off_center = analyses.clone();
    with_off_center.push(analyzed(alternate[0], off_center));
    let kept = finished(next_analysis_step(&document, &with_off_center).unwrap());
    assert!(kept[0].alternate_view_proposal.is_none());

    let mut with_proof = analyses.clone();
    with_proof.push(analyzed(alternate[0], proven_spread(0)));
    let accepted = finished(next_analysis_step(&document, &with_proof).unwrap());
    assert_eq!(
        accepted[0].layout_classification,
        LayoutClassification::SingleUncutPage
    );
    let proposed = accepted[0].alternate_view_proposal.as_ref().unwrap();
    assert!(proposed.alternate_view);
    assert_eq!(
        proposed.layout_classification,
        LayoutClassification::TwoPageSpread
    );

    let mut declined = analyses.clone();
    declined.push(PageAnalysis {
        job: alternate[0],
        metadata: None,
    });
    let kept = finished(next_analysis_step(&document, &declined).unwrap());
    assert_eq!(
        kept[0].layout_classification,
        LayoutClassification::SingleUncutPage
    );
    assert!(kept[0].alternate_view_proposal.is_none());
}

#[test]
fn an_alternate_spread_decided_on_a_smaller_working_raster_is_still_proven() {
    let view = portrait_crop_of_landscape_sheet();
    let document = document(vec![AnalysisPage {
        document_prior: None,
        alternate_view: Some(&view),
        placement: None,
    }]);
    let primary = jobs(next_analysis_step(&document, &[]).unwrap())[0];
    let analyses = vec![analyzed(
        primary,
        metadata(0, LayoutClassification::SingleUncutPage, 0.8),
    )];
    let alternate = jobs(next_analysis_step(&document, &analyses).unwrap())[0];
    // A 4000 px sheet whose split was decided on a 1000 px working raster:
    // the cutter is in sheet pixels, the decision line in working pixels.
    let downscaled = |candidate_cutter_ratio| {
        let mut spread = proven_spread(0);
        spread.rotated_width = 4_000;
        spread.rotated_height = 3_000;
        spread.cutter_x_px = Some(2_000.0);
        spread.candidate_cutter_ratio = Some(candidate_cutter_ratio);
        spread.split_diagnostics.decision_x = candidate_cutter_ratio * 1_000.0;
        spread
    };
    let alternate_view_proposed = |candidate_cutter_ratio| {
        let mut recorded = analyses.clone();
        recorded.push(analyzed(alternate, downscaled(candidate_cutter_ratio)));
        finished(next_analysis_step(&document, &recorded).unwrap())[0]
            .alternate_view_proposal
            .is_some()
    };

    assert!(alternate_view_proposed(0.5));
    assert!(!alternate_view_proposed(0.10));
}

#[test]
fn an_undersized_crop_alone_never_starts_an_alternate_analysis() {
    let view = AlternateView {
        primary_width_points: 300.0,
        primary_height_points: 400.0,
        width_points: 600.0,
        height_points: 800.0,
        options: CleanupOptions::default(),
    };
    let document = document(vec![AnalysisPage {
        document_prior: None,
        alternate_view: Some(&view),
        placement: None,
    }]);
    let primary = jobs(next_analysis_step(&document, &[]).unwrap())[0];
    let single = metadata(0, LayoutClassification::SingleUncutPage, 0.8);
    let pages =
        finished(next_analysis_step(&document, &[analyzed(primary, single.clone())]).unwrap());
    assert!(!pages[0].alternate_view);

    // Spread evidence the first pass overruled does start one.
    let mut evidence = single;
    evidence.split_diagnostics.aspect_spread_score = 0.8;
    evidence.split_diagnostics.independent_spread_cues = 3;
    let step = next_analysis_step(&document, &[analyzed(primary, evidence)]).unwrap();
    assert_eq!(jobs(step)[0].view, AnalysisView::Alternate);
}

#[test]
fn a_batch_analyzes_a_bounded_number_of_alternate_views() {
    let view = portrait_crop_of_landscape_sheet();
    let total = MAX_ALTERNATE_VIEW_PAGES + 4;
    let pages = (0..total)
        .map(|_| AnalysisPage {
            document_prior: None,
            alternate_view: Some(&view),
            placement: None,
        })
        .collect();
    let document = document(pages);
    let mut analyses = jobs(next_analysis_step(&document, &[]).unwrap())
        .into_iter()
        .map(|job| {
            analyzed(
                job,
                metadata(job.index, LayoutClassification::SingleUncutPage, 0.8),
            )
        })
        .collect::<Vec<_>>();
    let first_batch = jobs(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(
        first_batch.iter().map(|job| job.index).collect::<Vec<_>>(),
        (0..MAX_ALTERNATE_VIEW_PAGES).collect::<Vec<_>>()
    );
    analyses.extend(
        first_batch
            .into_iter()
            .map(|job| analyzed(job, proven_spread(job.index))),
    );

    let second_batch = jobs(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(
        second_batch.iter().map(|job| job.index).collect::<Vec<_>>(),
        (MAX_ALTERNATE_VIEW_PAGES..total).collect::<Vec<_>>()
    );
    analyses.extend(
        second_batch
            .into_iter()
            .map(|job| analyzed(job, proven_spread(job.index))),
    );

    let result = finished(next_analysis_step(&document, &analyses).unwrap());
    assert_eq!(result.len(), total);
    assert!(result.iter().all(|page| page
        .alternate_view_proposal
        .as_ref()
        .is_some_and(|alt| alt.alternate_view
            && alt.layout_classification == LayoutClassification::TwoPageSpread)));
}

#[test]
fn indexed_recorded_lookup_preserves_first_occurrence_validation_and_scales_linearly() {
    let page_count = 4_000_usize;
    let doc = document((0..page_count).map(|_| plain_page()).collect());
    let first_jobs = jobs(next_analysis_step(&doc, &[]).unwrap());
    assert_eq!(first_jobs.len(), page_count);

    let mut analyses: Vec<PageAnalysis> = first_jobs
        .iter()
        .map(|&job| {
            analyzed(
                job,
                metadata(job.index, LayoutClassification::SingleUncutPage, 0.9),
            )
        })
        .collect();
    // Duplicate entry for page 0 with a conflicting layout must be ignored in favor of the first.
    analyses.push(analyzed(
        first_jobs[0],
        metadata(0, LayoutClassification::TwoPageSpread, 0.99),
    ));

    let finished_pages = finished(next_analysis_step(&doc, &analyses).unwrap());
    assert_eq!(finished_pages.len(), page_count);
    assert_eq!(
        finished_pages[0].layout_classification,
        LayoutClassification::SingleUncutPage
    );

    // Out-of-bounds page analysis is still refused.
    analyses.push(analyzed(
        AnalysisJob {
            index: page_count,
            view: AnalysisView::Primary,
            rerun: false,
            document_prior: None,
        },
        metadata(page_count, LayoutClassification::SingleUncutPage, 0.9),
    ));
    let error = next_analysis_step(&doc, &analyses).err().unwrap();
    assert!(error.message.contains("outside the document"));
}

#[test]
fn reconciling_a_doubtful_spread_or_offcut_to_single_page_reruns_and_updates_auto_mode() {
    for doubtful_layout in [
        LayoutClassification::TwoPageSpread,
        LayoutClassification::PageWithOffcut,
    ] {
        let doc = document((0..4).map(|_| plain_page()).collect());
        let mut analyses = jobs(next_analysis_step(&doc, &[]).unwrap())
            .into_iter()
            .map(|job| {
                let mut page = if job.index == 3 {
                    metadata(job.index, doubtful_layout, 0.4)
                } else {
                    metadata(job.index, LayoutClassification::SingleUncutPage, 0.92)
                };
                page.recommended_output_mode = Some(crate::OutputMode::Bw);
                analyzed(job, page)
            })
            .collect::<Vec<_>>();
        let reruns = jobs(next_analysis_step(&doc, &analyses).unwrap());
        assert_eq!(reruns.len(), 1, "{doubtful_layout:?}");
        let rerun = reruns[0];
        assert_eq!(
            (rerun.index, rerun.view, rerun.rerun),
            (3, AnalysisView::Primary, true)
        );
        let prior = rerun
            .document_prior
            .expect("reconciled single-page rerun carries the document prior");
        assert_eq!(prior.dominant_layout, LayoutClassification::SingleUncutPage);

        let mut rerun_page = metadata(3, LayoutClassification::SingleUncutPage, 0.85);
        rerun_page.recommended_output_mode = Some(crate::OutputMode::Color);
        analyses.push(analyzed(rerun, rerun_page));
        let pages = finished(next_analysis_step(&doc, &analyses).unwrap());
        let page = &pages[3];
        assert_eq!(
            page.layout_classification,
            LayoutClassification::SingleUncutPage
        );
        assert_eq!(page.tier1_verdict, doubtful_layout);
        assert!(page.reconciled);
        assert_eq!(page.recommended_output_mode, Some(crate::OutputMode::Color));
    }
}
