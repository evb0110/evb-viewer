use super::*;

fn measured_fold_edges(split: &SplitResult) -> (f64, f64) {
    match split.diagnostics.fold_band {
        FoldBand::Measured {
            left_x_px,
            right_x_px,
        } => (left_x_px, right_x_px),
        other => panic!("expected a measured fold band, got {other:?}"),
    }
}

fn add_text_lines(gray: &mut GrayImage, x1: usize, x2: usize) {
    for y in (28..gray.height().saturating_sub(28)).step_by(18) {
        for x in x1..x2 {
            gray.set(x, y, 20);
            gray.set(x, y + 1, 20);
        }
    }
}

fn add_vertical_fold(gray: &mut GrayImage, x: usize) {
    for y in 4..gray.height().saturating_sub(4) {
        gray.set(x, y, 95);
        if x + 1 < gray.width() {
            gray.set(x + 1, y, 175);
        }
    }
}

fn ruled_index_fixture(rule_x: usize) -> GrayImage {
    let mut gray = GrayImage::new(900, 760, 245);
    add_text_lines(&mut gray, 80, 145);
    add_text_lines(&mut gray, 215, 850);
    for y in 4..gray.height().saturating_sub(4) {
        gray.set(rule_x, y, 72);
        gray.set(rule_x + 1, y, 165);
    }
    gray
}

fn scanner_shadow_fixture(shadow_x: usize) -> GrayImage {
    let mut gray = GrayImage::new(900, 760, 245);
    add_text_lines(&mut gray, 42, 858);
    for y in 4..gray.height().saturating_sub(4) {
        for x in shadow_x.saturating_sub(5)..=(shadow_x + 5).min(gray.width() - 1) {
            let distance = x.abs_diff(shadow_x) as u8;
            gray.set(x, y, 112 + distance * 15);
        }
    }
    gray
}

fn add_sparse_title(gray: &mut GrayImage, left: usize, right: usize) {
    let center = (left + right) / 2;
    let half_width = (right - left) / 9;
    for y in (gray.height() * 2 / 5..gray.height() * 3 / 5).step_by(14) {
        for x in center.saturating_sub(half_width)..(center + half_width).min(gray.width()) {
            gray.set(x, y, 35);
            if y + 1 < gray.height() {
                gray.set(x, y + 1, 35);
            }
        }
    }
}

fn add_faint_surface_valley(gray: &mut GrayImage, x: usize) {
    for y in 5..gray.height().saturating_sub(5) {
        for sample_x in x.saturating_sub(8)..=(x + 8).min(gray.width() - 1) {
            gray.set(sample_x, y, gray.get(sample_x, y).saturating_sub(3));
        }
    }
}

#[test]
fn repairs_a_cut_in_a_narrow_clear_gutter_at_150_dpi() {
    use super::cutter_safety::{ProtectedSupport, SupportInput};
    use crate::domain::source_geometry::CutterCertification;

    for (clear_columns, expected_cut) in [(8, Some(44.0)), (7, Some(43.0)), (6, None), (0, None)] {
        let mut ink = BinaryImage::new(100, 80);
        for y in 0..ink.height() {
            for x in (0..40).chain(40 + clear_columns..ink.width()) {
                ink.set(x, y, true);
            }
        }
        let support = ProtectedSupport::measure(SupportInput {
            binary: &ink,
            faint: &ink,
            owned: None,
            dpi: 150.0,
            x_height_px: Some(11.0),
        });
        let cut = support.certify(55.0, (55.0, 55.0), (30.0, 65.0), 55.0);
        assert_eq!(
            cut.map(|cut| (cut.x, cut.certification)),
            expected_cut.map(|x| (x, CutterCertification::Repaired)),
            "{clear_columns} clear columns"
        );
    }
}

#[test]
fn locates_known_two_page_gutter() {
    let mut gray = GrayImage::new(360, 240, 245);
    add_text_lines(&mut gray, 20, 160);
    add_text_lines(&mut gray, 202, 340);
    add_vertical_fold(&mut gray, 180);
    let result = detect_split(&gray, 300.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    assert!(
        (result.cutter_x.unwrap() - 181.0).abs() <= 5.0,
        "{result:?}"
    );
    assert!(result.confidence > 0.0);
    let seam = result.split_seam.as_ref().unwrap();
    assert!(seam.points.len() >= gray.height() / 3);
    assert!(seam.points.last().unwrap().y >= gray.height() as f64 - 3.0);
}

#[test]
fn one_contaminated_outer_edge_recovers_an_observed_spread() {
    let mut gray = GrayImage::new(660, 420, 245);
    add_text_lines(&mut gray, 0, 300);
    for y in 0..gray.height() {
        for x in 29..39 {
            gray.set(x, y, 245);
        }
    }
    add_text_lines(&mut gray, 360, 625);
    add_vertical_fold(&mut gray, 330);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    assert!(
        result.diagnostics.outer_margin_recovery,
        "left={} right={} bilateral={} page={}..{} surface={}..{} gutter={} fold={} agreement={} aspect={} whitespace={} central={} evidence={}",
        result.diagnostics.left_outer_margin_score,
        result.diagnostics.right_outer_margin_score,
        result.diagnostics.bilateral_score,
        result.diagnostics.left_page_score,
        result.diagnostics.right_page_score,
        result.diagnostics.left_surface_score,
        result.diagnostics.right_surface_score,
        result.diagnostics.gutter_score,
        result.diagnostics.fold_score,
        result.diagnostics.agreement_score,
        result.diagnostics.aspect_spread_score,
        result.diagnostics.whitespace_score,
        result.diagnostics.central_position_gate_passed,
        result.diagnostics.evidence_agreement_gate_passed,
    );
    assert_eq!(
        result.diagnostics.outer_margin_weak_edge,
        Some(OuterMarginSide::Left),
        "{result:#?}"
    );
    let (_, expected_independent_spread_cues) = spread_confidence(
        result.diagnostics.whitespace_score,
        result.diagnostics.bilateral_score,
        result.diagnostics.right_outer_margin_score,
        result.diagnostics.fold_score,
        result.diagnostics.soft_gutter_score,
        result.diagnostics.aspect_spread_score,
    );
    assert_eq!(
        result.diagnostics.independent_spread_cues,
        expected_independent_spread_cues,
    );
    assert_eq!(result.confidence, result.diagnostics.evidence_product);
}

#[test]
fn manual_cutter_in_auto_mode_remains_a_two_page_spread() {
    let gray = GrayImage::new(300, 180, 245);
    let result = detect_split(&gray, 300.0, LayoutMode::Auto, Some(151.0));
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(result.cutter_x, Some(151.0));
    assert_eq!(result.pages.len(), 2);
    assert!(result.split_seam.is_none());
}

#[test]
fn curved_seam_dynamic_program_tracks_a_non_vertical_gutter_with_crossing_text() {
    let mut gray = GrayImage::new(320, 220, 238);
    let mut binary = BinaryImage::new(320, 220);
    let expected = (0..gray.height())
        .map(|y| 160.0 + 4.0 * (std::f64::consts::TAU * y as f64 / gray.height() as f64).sin())
        .collect::<Vec<_>>();
    for (y, &x) in expected.iter().enumerate() {
        let x = x.round() as usize;
        gray.set(x, y, 45);
        binary.set(x, y, true);
    }
    for y in (24..gray.height().saturating_sub(24)).step_by(18) {
        let center = expected[y].round() as usize;
        for x in center.saturating_sub(14)..=center.saturating_sub(9) {
            gray.set(x, y, 35);
            if y + 1 < gray.height() {
                gray.set(x, y + 1, 35);
            }
        }
        for x in center.saturating_add(9)..=(center + 14).min(gray.width() - 1) {
            gray.set(x, y, 35);
            if y + 1 < gray.height() {
                gray.set(x, y + 1, 35);
            }
        }
    }
    let seam = refine_curved_seam(&gray, &binary, 160.0, 0.0).unwrap();
    let seam_error = seam
        .points
        .iter()
        .zip(&expected)
        .map(|(point, expected_x)| (point.x - expected_x).abs())
        .sum::<f64>()
        / expected.len() as f64;
    let straight_error = expected
        .iter()
        .map(|expected_x| (160.0 - expected_x).abs())
        .sum::<f64>()
        / expected.len() as f64;
    assert!(seam_error < 1.0, "seam error {seam_error}");
    assert!(seam_error < straight_error * 0.5);
}

#[test]
fn manual_override_is_authoritative() {
    let gray = GrayImage::new(200, 100, 255);
    let result = detect_split(&gray, 300.0, LayoutMode::TwoPage, Some(84.0));
    assert_eq!(result.cutter_x, Some(84.0));
    assert_eq!(result.confidence, 1.0);
}

#[test]
fn forced_two_page_locates_off_center_spread_gutter_and_splits_continuous_tone_spread() {
    // 1) A scanned two-page text spread whose physical gutter sits slightly left
    // of center (x = 170 on a 360px sheet) should cut at the real gutter rather
    // than blindly slicing at 0.50 and leaving the spine crease on the left leaf.
    let mut spread = GrayImage::new(360, 240, 236);
    add_text_lines(&mut spread, 20, 145);
    add_text_lines(&mut spread, 195, 340);
    add_vertical_fold(&mut spread, 170);
    let spread_result = detect_split(&spread, 150.0, LayoutMode::TwoPage, None);
    assert_eq!(
        spread_result.classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(
        spread_result.decision_basis,
        LayoutDecisionBasis::ExplicitOverride
    );
    let cutter = spread_result
        .cutter_x
        .expect("forced spread must have a cutter");
    assert!(
        (cutter - 170.0).abs() <= 6.0,
        "forced two-page should locate the off-center gutter near 170, got {cutter}"
    );

    // 2) A full-bleed dark photograph spread (no whitespace gutter) under
    // LayoutMode::TwoPage must still split cleanly near the center as an
    // ExplicitOverride rather than falling back to a single uncut page.
    let mut photo = GrayImage::new(360, 240, 110);
    for y in 0..240 {
        for x in 0..360 {
            let v = (90 + ((x * 7 + y * 11) % 60)) as u8;
            photo.set(x, y, v);
        }
    }
    let photo_result = detect_split(&photo, 150.0, LayoutMode::TwoPage, None);
    assert_eq!(
        photo_result.classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(
        photo_result.decision_basis,
        LayoutDecisionBasis::ExplicitOverride
    );
    let photo_cutter = photo_result
        .cutter_x
        .expect("forced photo spread must split");
    assert!(
        (photo_cutter - 180.0).abs() <= 2.0,
        "forced two-page without spread cues should fall back cleanly near center, got {photo_cutter}"
    );

    // 3) A 2-column raster at 300 DPI downscales to a 1-column analysis raster
    // and must return an explicit midpoint split without panicking in gutter measurement.
    let narrow = GrayImage::new(2, 100, 255);
    let narrow_result = detect_split(&narrow, 300.0, LayoutMode::TwoPage, None);
    assert_eq!(
        narrow_result.classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(
        narrow_result.decision_basis,
        LayoutDecisionBasis::ExplicitOverride
    );
    assert_eq!(narrow_result.cutter_x, Some(1.0));
}

#[test]
fn a_fold_without_two_page_bodies_abstains() {
    let mut gray = GrayImage::new(360, 240, 235);
    add_vertical_fold(&mut gray, 180);
    let result = detect_split(&gray, 300.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert!(result.diagnostics.abstained);
}

#[test]
fn portrait_two_column_page_is_not_a_spread() {
    let mut gray = GrayImage::new(300, 460, 245);
    add_text_lines(&mut gray, 24, 136);
    add_text_lines(&mut gray, 164, 276);
    add_vertical_fold(&mut gray, 150);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert!(result.diagnostics.bilateral_score < 0.32, "{result:?}");
}

/// Marginal notes, a wide gap at 27% of the width, then two text columns
/// with a narrow gap between them at 50%.
fn margin_gap_and_central_gap_fixture() -> GrayImage {
    let mut gray = GrayImage::new(1000, 600, 245);
    add_text_lines(&mut gray, 50, 250);
    add_text_lines(&mut gray, 290, 497);
    add_text_lines(&mut gray, 503, 950);
    gray
}

#[test]
fn a_gap_inside_the_decision_gate_outranks_a_wider_one_outside_it() {
    let ink = |gray: &GrayImage| {
        BinaryImage::from_fn_parallel(gray.width(), gray.height(), |x, y| gray.get(x, y) < 128)
    };
    let both = whitespace_candidate(&ink(&margin_gap_and_central_gap_fixture()), true, None)
        .expect("both gaps qualify");
    assert_eq!((both.start, both.end), (497, 503), "{both:?}");

    // Without a gap the gate accepts, the wide one is still returned.
    let mut margin_only = margin_gap_and_central_gap_fixture();
    add_text_lines(&mut margin_only, 490, 510);
    let fallback =
        whitespace_candidate(&ink(&margin_only), true, None).expect("the wide gap qualifies");
    assert_eq!((fallback.start, fallback.end), (250, 290), "{fallback:?}");
}

#[test]
fn a_column_gap_preferred_over_a_margin_gap_is_still_not_a_spread() {
    let result = detect_split(
        &margin_gap_and_central_gap_fixture(),
        150.0,
        LayoutMode::Auto,
        None,
    );
    // The column gap is the candidate now and passes the position gate.
    // No fold or gutter stands behind it, so the page is not cut.
    assert_eq!(result.diagnostics.whitespace_x, 500.0, "{result:?}");
    assert!(result.diagnostics.central_position_gate_passed);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:?}"
    );
}

#[test]
fn whitespace_without_gutter_evidence_is_not_a_spread() {
    let mut gray = GrayImage::new(660, 420, 245);
    add_text_lines(&mut gray, 35, 300);
    add_text_lines(&mut gray, 360, 625);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:?}"
    );
    assert!(result.diagnostics.abstained, "{result:?}");
    assert_eq!(result.diagnostics.soft_gutter_score, 0.0, "{result:?}");
    assert!(result.diagnostics.aspect_spread_score > 0.0, "{result:?}");
}

fn facing_pair_split(gray: &GrayImage) -> SplitResult {
    let threshold = otsu_threshold(gray);
    detect_split_at_analysis_level_with_threshold(
        gray,
        150.0,
        LayoutMode::Auto,
        None,
        threshold,
        None,
        true,
    )
}

#[test]
fn a_declared_facing_pair_is_cut_at_its_middle_without_a_fold() {
    // A born-digital spread: flat paper, no fold, and one blank page.
    let mut gray = GrayImage::new(660, 420, 255);
    add_text_lines(&mut gray, 380, 610);
    let undeclared = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        undeclared.classification,
        LayoutClassification::SingleUncutPage
    );

    let result = facing_pair_split(&gray);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    assert_eq!(result.cutter_x, Some(330.0));

    // Two text bodies with a gap that is not at the middle still split
    // where the PDF says the pages meet.
    let mut offset = GrayImage::new(660, 420, 255);
    add_text_lines(&mut offset, 40, 300);
    add_text_lines(&mut offset, 345, 620);
    assert_eq!(facing_pair_split(&offset).cutter_x, Some(330.0));
}

/// Justified lines of glyph stems: every line starts on the same column,
/// so the block's left edge is a full-height vertical edge.
fn add_justified_glyph_lines(gray: &mut GrayImage, x1: usize, x2: usize) {
    for top in (40..gray.height().saturating_sub(40)).step_by(22) {
        for y in top..top + 12 {
            for x in (x1..x2).filter(|x| (x - x1) % 7 < 2 || x - x1 < 3) {
                gray.set(x, y, 15);
            }
        }
    }
}

#[test]
fn a_justified_column_edge_does_not_place_the_cut() {
    // A born-digital spread: flat paper between two justified pages.
    let mut gray = GrayImage::new(1300, 950, 255);
    add_justified_glyph_lines(&mut gray, 100, 560);
    add_justified_glyph_lines(&mut gray, 740, 1200);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    let cutter = result.cutter_x.expect("a spread has a cutter");
    assert!(
        (cutter - 650.0).abs() <= 13.0,
        "cut at {cutter}, not in the middle of the 560..740 gutter: {result:#?}"
    );
}

#[test]
fn justified_column_edge_with_gutter_speck_and_sparse_tail_does_not_place_the_cut() {
    // Reproduces a clean B&W scan (such as a table of contents) where the
    // left page has a sparse trailing line below `quiet_limit`, a tiny dust
    // speck sits in the white gutter, and the right page starts with a crisp
    // vertical column of aligned paragraph numbers.
    let mut gray = GrayImage::new(1300, 950, 255);
    add_justified_glyph_lines(&mut gray, 100, 520);
    // Sparse trailing line on the left page extending to x=555 (below quiet_limit).
    for y in 420..428 {
        for x in (522..555).filter(|x| x % 5 < 3) {
            gray.set(x, y, 15);
        }
    }
    // Isolated 6px dust speck inside the clean white gutter.
    for y in 300..303 {
        for x in 615..617 {
            gray.set(x, y, 15);
        }
    }
    // Right page justified column starting at x=740.
    add_justified_glyph_lines(&mut gray, 740, 1200);

    for mode in [LayoutMode::Auto, LayoutMode::TwoPage] {
        let result = detect_split(&gray, 150.0, mode, None);
        assert_eq!(
            result.classification,
            LayoutClassification::TwoPageSpread,
            "{mode:?}: {result:#?}"
        );
        let cutter = result.cutter_x.expect("a spread has a cutter");
        assert!(
            (cutter - 647.5).abs() <= 30.0,
            "{mode:?}: cut at {cutter} drifted to the column edge instead of the 555..740 gutter: {result:#?}"
        );
    }
}

#[test]
fn ink_across_the_middle_overrides_a_declared_facing_pair() {
    let mut gray = GrayImage::new(660, 420, 255);
    add_text_lines(&mut gray, 40, 620);
    let result = facing_pair_split(&gray);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:#?}"
    );
}

#[test]
fn soft_shadow_gutter_counts_without_a_crisp_fold_line() {
    let mut gray = GrayImage::new(660, 420, 245);
    add_text_lines(&mut gray, 35, 300);
    add_text_lines(&mut gray, 360, 625);
    for y in 8..gray.height().saturating_sub(8) {
        for x in 316usize..=344 {
            let distance = x.abs_diff(330) as f64;
            let darkness = ((1.0_f64 - distance / 15.0).max(0.0) * 25.0).round() as u8;
            gray.set(x, y, 245 - darkness);
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:?}"
    );
    assert!(result.diagnostics.soft_gutter_score >= 0.25, "{result:?}");
    assert!(
        result.diagnostics.soft_gutter_coverage >= 0.75,
        "{result:?}"
    );
    // The cut runs along the shadow's right edge, so the fold sits between
    // Measuring the shadow leaves the cut itself where it was; only the
    // left leaf pulls back into the fold.
    let cutter = result.cutter_x.unwrap();
    assert!((cutter - 330.0).abs() <= 8.0);
    let (gutter_left, gutter_right) = measured_fold_edges(&result);
    assert!(gutter_left < cutter, "{gutter_left}..{cutter}");
    assert!(
        cutter - gutter_left <= 660.0 * MAX_GUTTER_BAND_FRACTION,
        "{gutter_left}..{cutter}"
    );
    assert!(gutter_right > cutter, "{cutter}..{gutter_right}");
    assert!(
        gutter_right - cutter <= 660.0 * MAX_GUTTER_BAND_FRACTION,
        "{cutter}..{gutter_right}"
    );
}

#[test]
fn coherent_faint_valley_recovers_a_sparse_title_spread() {
    let mut gray = GrayImage::new(660, 420, 245);
    add_sparse_title(&mut gray, 24, 310);
    add_sparse_title(&mut gray, 350, 636);
    add_faint_surface_valley(&mut gray, 330);

    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    assert!(result.diagnostics.sparse_spread_recovered, "{result:#?}");
    assert!(!result.diagnostics.gutter_gate_passed, "{result:#?}");
    assert!(
        !result.diagnostics.independent_gutter_gate_passed,
        "{result:#?}"
    );
    assert_eq!(result.diagnostics.gutter_darkness_score, 0.0, "{result:#?}");
    assert_eq!(result.diagnostics.soft_gutter_score, 0.0, "{result:#?}");
    assert!(
        result.diagnostics.sparse_gutter_score >= 0.35,
        "{result:#?}"
    );
    assert!(
        result.diagnostics.sparse_gutter_mean_depression >= 0.80,
        "{result:#?}"
    );
    assert!((result.cutter_x.unwrap() - 330.0).abs() <= 12.0);
}

#[test]
fn landscape_single_without_a_central_valley_is_not_sparse_recovered() {
    let mut gray = GrayImage::new(660, 420, 245);
    for y in (30..390).step_by(16) {
        for x in 28..632 {
            gray.set(x, y, 35);
            gray.set(x, y + 1, 35);
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:#?}"
    );
    assert!(!result.diagnostics.sparse_spread_recovered);
}

#[test]
fn disagreeing_fold_and_whitespace_abstain() {
    let mut gray = GrayImage::new(660, 420, 245);
    add_text_lines(&mut gray, 35, 300);
    add_text_lines(&mut gray, 360, 625);
    add_vertical_fold(&mut gray, 240);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:?}"
    );
    assert!(result.diagnostics.abstained, "{result:?}");
    assert!(result.diagnostics.agreement_score < 1.0, "{result:?}");
}

#[test]
fn split_analysis_deskews_before_collecting_cues() {
    let mut level = GrayImage::new(660, 420, 245);
    add_text_lines(&mut level, 35, 300);
    add_text_lines(&mut level, 360, 625);
    add_vertical_fold(&mut level, 330);
    let tilted = rotate_gray(&level, 3.0);
    let result = detect_split(&tilted, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:?}"
    );
    assert!(
        result.diagnostics.deskew_angle_degrees.abs() >= 2.0,
        "{result:?}"
    );
    assert!((result.cutter_x.unwrap() - 330.0).abs() <= 12.0);
}

#[test]
fn aligned_rows_prevent_discarding_a_narrow_side() {
    let mut gray = GrayImage::new(660, 936, 245);
    add_text_lines(&mut gray, 45, 530);
    add_vertical_fold(&mut gray, 570);
    for y in (28..gray.height().saturating_sub(28)).step_by(18).take(10) {
        gray.set(610, y, 20);
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{result:?}"
    );
    assert!(result.diagnostics.offcut_empty_score >= 0.95, "{result:?}");
    assert!(
        result.diagnostics.offcut_no_text_rows_score < 0.90,
        "{result:?}"
    );
}

#[test]
fn auto_layout_distinguishes_real_margin_spread_and_empty_offcut() {
    let mut margin = GrayImage::new(660, 936, 245);
    add_text_lines(&mut margin, 45, 530);
    add_text_lines(&mut margin, 600, 635);
    let margin = detect_split(&margin, 150.0, LayoutMode::Auto, None);
    assert_eq!(margin.classification, LayoutClassification::SingleUncutPage);

    let mut spread = GrayImage::new(660, 420, 245);
    add_text_lines(&mut spread, 35, 300);
    add_text_lines(&mut spread, 360, 625);
    add_vertical_fold(&mut spread, 330);
    let spread = detect_split(&spread, 150.0, LayoutMode::Auto, None);
    assert_eq!(spread.classification, LayoutClassification::TwoPageSpread);

    let mut offcut = GrayImage::new(660, 936, 245);
    add_text_lines(&mut offcut, 45, 530);
    add_vertical_fold(&mut offcut, 570);
    let offcut = detect_split(&offcut, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        offcut.classification,
        LayoutClassification::PageWithOffcut,
        "{offcut:?}"
    );
    assert!(offcut.confidence > 0.0 && offcut.confidence < 1.0);
    assert_eq!(offcut.confidence, offcut.diagnostics.evidence_product);
}

/// A shaded leaf lying on lighter paper, with print beyond its lower edge.
fn shaded_leaf_on_lighter_paper() -> GrayImage {
    let falloff = |x: usize, y: usize, centre: (f64, f64), radius: f64| {
        let distance = (x as f64 - centre.0).hypot(y as f64 - centre.1);
        (1.0 - distance / radius).clamp(0.0, 1.0)
    };
    let mut gray = GrayImage::new(720, 960, 253);
    for y in 96..840 {
        for x in 68..648 {
            let shade = falloff(x, y, (640.0, 830.0), 220.0) * 54.0
                + falloff(x, y, (640.0, 110.0), 180.0) * 38.0;
            let grain = ((x / 19 + y / 23) % 7) as f64;
            gray.set(x, y, (226.0 - shade + grain).round() as u8);
        }
    }
    for y in (128..768).step_by(40) {
        for word in 0..12 {
            let left = 96 + word * 42;
            for (x, y, width, height) in [
                (left, y, 28, 6),
                (left, y, 6, 18),
                (left + 12, y + 10, 16, 5),
            ] {
                for y in y..y + height {
                    for x in x..x + width {
                        gray.set(x, y, 78);
                    }
                }
            }
        }
    }
    gray
}

#[test]
fn a_leaf_lying_on_lighter_paper_is_one_page_either_way_up() {
    let upright = shaded_leaf_on_lighter_paper();
    let (width, height) = (upright.width(), upright.height());
    let mut turned = GrayImage::new(width, height, 0);
    for y in 0..height {
        for x in 0..width {
            turned.set(width - 1 - x, height - 1 - y, upright.get(x, y));
        }
    }
    let options = crate::CleanupOptions {
        dpi: 300.0,
        ..crate::CleanupOptions::default()
    };
    for (name, sheet) in [("upright", upright), ("turned", turned)] {
        let found = crate::engine::analyze::analyze_page(&sheet, &options).unwrap();
        assert_eq!(
            found.classification,
            LayoutClassification::SingleUncutPage,
            "{name}: cut at {:?}",
            found.cutter_x
        );
    }
}

#[test]
fn populated_offcut_uses_its_dark_boundary_and_sparse_secondary_strip() {
    fn add_glyph(
        image: &mut GrayImage,
        left: usize,
        top: usize,
        width: usize,
        height: usize,
        value: u8,
    ) {
        for y in top..top + height {
            for x in left..left + 3.min(width) {
                image.set(x, y, value);
            }
        }
        for y in top..top + 3.min(height) {
            for x in left..left + width {
                image.set(x, y, value);
            }
        }
        for y in top + height / 2..top + height / 2 + 2 {
            for x in left..left + width.saturating_sub(2) {
                image.set(x, y, value);
            }
        }
    }

    let mut image = GrayImage::new(900, 760, 245);
    for line in 0..7 {
        for column in 0..20 {
            if (line * 17 + column * 11) % 13 != 0 {
                add_glyph(
                    &mut image,
                    90 + column * 28,
                    125 + line * (510 / 7),
                    10,
                    15,
                    65,
                );
            }
        }
    }
    for y in 0..image.height() {
        for x in 678..693 {
            image.set(x, y, 96);
        }
    }
    for line in 0..5 {
        for column in 0..4 {
            add_glyph(&mut image, 735 + column * 25, 220 + line * 55, 9, 14, 90);
        }
    }

    let result = detect_split(&image, 300.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::PageWithOffcut,
        "{result:#?}"
    );
    assert!(
        (result.cutter_x.unwrap() - 686.0).abs() <= 3.0,
        "{result:#?}"
    );
    assert!(
        result.diagnostics.offcut_boundary_score >= 0.55,
        "{result:#?}"
    );
    assert!(result.diagnostics.offcut_empty_score < 0.95, "{result:#?}");
    assert!(
        result.diagnostics.offcut_populated_score >= 0.80,
        "{result:#?}"
    );
    assert!(
        result.diagnostics.offcut_no_text_rows_score >= 0.90,
        "{result:#?}"
    );

    // The dark boundary separates the neighboring fragment from the page.
    // Its own print does not invalidate a clear cut.
    let mut options = crate::CleanupOptions {
        dpi: 300.0,
        crop_content: false,
        ..crate::CleanupOptions::default()
    };
    let result = crate::engine::render::analyze_page(&image, &options).unwrap();
    assert_eq!(result.classification, LayoutClassification::PageWithOffcut);
    assert!((result.cutter_x.unwrap() - 686.0).abs() <= 3.0);
    assert_eq!(result.outputs[0].source_region.width, 686.0);

    // A scalar pin carries no evidence that the printed strip is discardable.
    options.layout = LayoutMode::PageWithOffcut;
    options.automatic_split = Some(crate::NormalizedSplit {
        x: 686.0 / 900.0,
        rotation: crate::OrthogonalRotation::None,
    });
    let pinned = crate::engine::render::analyze_page(&image, &options).unwrap();
    assert_eq!(pinned.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(pinned.outputs[0].source_region.width, 900.0);

    // A manual cut still takes precedence even when it crosses print.
    for y in 340..354 {
        image.row_mut(y)[658..712].fill(22);
    }
    options.layout = LayoutMode::KeepLeft;
    options.manual_split_x = options.automatic_split;
    let operator = crate::engine::render::analyze_page(&image, &options).unwrap();
    assert_eq!(
        operator.classification,
        LayoutClassification::PageWithOffcut
    );
    assert_eq!(operator.outputs[0].source_region.width, 686.0);
}

#[test]
fn ruled_index_and_scanner_shadow_strips_stay_single_pages() {
    let fixtures = [
        ("ruled-index-20.8pct", ruled_index_fixture(187)),
        ("scanner-shadow-17.8pct", scanner_shadow_fixture(160)),
        ("scanner-shadow-26.7pct", scanner_shadow_fixture(240)),
    ];

    for (name, image) in fixtures {
        let result = detect_split(&image, 300.0, LayoutMode::Auto, None);
        assert_eq!(
            result.classification,
            LayoutClassification::SingleUncutPage,
            "{name}: {result:#?}"
        );
    }
}

#[test]
fn explicit_document_prior_keeps_confident_local_layouts_and_cutters() {
    for (layout, cutter, dominant) in [
        (
            LayoutClassification::TwoPageSpread,
            Some(300.0),
            LayoutClassification::SingleUncutPage,
        ),
        (
            LayoutClassification::SingleUncutPage,
            None,
            LayoutClassification::TwoPageSpread,
        ),
        (
            LayoutClassification::PageWithOffcut,
            Some(50.0),
            LayoutClassification::SingleUncutPage,
        ),
    ] {
        let mut local = detect_split(
            &GrayImage::new(600, 400, 255),
            150.0,
            LayoutMode::Single,
            None,
        );
        local.classification = layout;
        local.confidence = 0.60;
        local.cutter_x = cutter;
        local.diagnostics.decision_x = 300.0;
        local.diagnostics.whitespace_score = 0.9;
        local.apply_document_prior(
            600,
            400,
            DocumentPrior {
                dominant_layout: dominant,
                cutter_ratio_median: (dominant == LayoutClassification::TwoPageSpread)
                    .then_some(0.5),
                cluster_dims: ClusterDimensions {
                    width: 600.0,
                    height: 400.0,
                },
                agreement_strength: 0.9,
                stroke_width_median_px: None,
                x_height_median_px: None,
                cutter_corridor: None,
            },
        );
        assert_eq!(local.classification, layout);
        assert_eq!(local.cutter_x, cutter);
        assert_eq!(local.confidence, 0.60);
        assert!(!local.reconciliation.reconciled);
        assert_eq!(local.pages.len(), usize::from(cutter.is_some()) + 1);
    }
}

fn add_fold_crossing_text_with_value(gray: &mut GrayImage, center: usize, value: u8) {
    for y in (48..gray.height().saturating_sub(48)).step_by(18) {
        for x in center.saturating_sub(8)..=center.saturating_sub(2) {
            gray.set(x, y, value);
            if y + 1 < gray.height() {
                gray.set(x, y + 1, value);
            }
        }
        for x in center.saturating_add(2)..=(center + 8).min(gray.width() - 1) {
            gray.set(x, y, value);
            if y + 1 < gray.height() {
                gray.set(x, y + 1, value);
            }
        }
    }
}

#[test]
fn spread_leaves_exclude_the_fold_shadow_and_a_shadowless_cut_stays_adjacent() {
    let mut gray = GrayImage::new(1200, 800, 245);
    add_text_lines(&mut gray, 60, 560);
    add_text_lines(&mut gray, 640, 1140);
    for y in 0..800 {
        for x in 590..=610 {
            gray.set(x, y, 150);
        }
    }
    let banded = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(banded.classification, LayoutClassification::TwoPageSpread);
    let (gutter_left, gutter_right) = measured_fold_edges(&banded);
    let cutter = banded.cutter_x.expect("a spread cuts somewhere");
    // The cut still lands in the fold, and the left leaf pulls back to the
    // near edge of it.
    assert!((590.0..=610.0).contains(&cutter), "{cutter}");
    assert!(gutter_left <= 592.0, "{gutter_left}");
    assert!(gutter_right >= 608.0, "{gutter_right}");
    assert_eq!(banded.pages[0].points[1].x, gutter_left);
    assert_eq!(banded.pages[1].points[0].x, gutter_right);

    let plain = split_at(
        1200,
        800,
        600.0,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence),
        LayoutClassification::TwoPageSpread,
        0.9,
        SplitDiagnostics::default(),
    );
    assert_eq!(plain.pages[0].points[1].x, 600.0);
    assert_eq!(plain.pages[1].points[0].x, 600.0);
}

#[test]
fn a_carried_cutter_trims_the_same_shadow_without_moving_the_leaf_it_anchors() {
    let mut gray = GrayImage::new(1200, 800, 245);
    add_text_lines(&mut gray, 60, 560);
    add_text_lines(&mut gray, 640, 1140);
    for y in 0..800 {
        for x in 590..=610 {
            gray.set(x, y, 150);
        }
    }
    let shadow_only = gray.clone();
    add_fold_crossing_text_with_value(&mut gray, 600, 120);
    let shadow_only_result = detect_split(&shadow_only, 150.0, LayoutMode::Auto, None);
    let measured = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    let cutter = measured.cutter_x.expect("a spread cuts somewhere");
    let (clean_left, clean_right) = measured_fold_edges(&shadow_only_result);
    let (text_left, text_right) = measured_fold_edges(&measured);
    assert!(
        text_left >= clean_left,
        "left endpoint expanded: {clean_left}..{text_left}"
    );
    assert!(
        text_right <= clean_right,
        "right endpoint expanded: {text_right}..{clean_right}"
    );
    assert!(
        text_left > clean_left || text_right < clean_right,
        "crossing text did not shrink either measured endpoint: {clean_left}..{clean_right} -> {text_left}..{text_right}"
    );
    // The clean pass inherits nothing but the cutter, so it has to find the
    // same shadow again and leave the right leaf exactly where the analyze
    // pass left it.
    let carried = detect_split(&gray, 150.0, LayoutMode::Auto, Some(cutter));
    assert_eq!(carried.cutter_x, Some(cutter));
    assert_eq!(
        carried.diagnostics.fold_band,
        measured.diagnostics.fold_band
    );
    assert_eq!(carried.pages[1].points[0].x, measured.pages[1].points[0].x);

    let shadowless = GrayImage::new(1200, 800, 245);
    let unavailable = detect_split(&shadowless, 150.0, LayoutMode::Auto, Some(600.0));
    assert_eq!(unavailable.pages[0].points[1].x, 600.0);
    assert_eq!(unavailable.pages[1].points[0].x, 600.0);
    assert_eq!(
        unavailable.diagnostics.fold_band,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::MeasurementUnavailable),
    );
}

#[test]
fn manual_cutter_stays_authoritative_when_fold_text_adjusts_endpoints() {
    let cutter = 600.0;
    let mut shadow_only = GrayImage::new(1200, 800, 245);
    add_text_lines(&mut shadow_only, 60, 560);
    add_text_lines(&mut shadow_only, 640, 1140);
    for y in 0..shadow_only.height() {
        for x in 590..=610 {
            shadow_only.set(x, y, 150);
        }
    }
    let mut supported = shadow_only.clone();
    add_fold_crossing_text_with_value(&mut supported, cutter as usize, 120);

    let clean = detect_split(&shadow_only, 150.0, LayoutMode::Auto, Some(cutter));
    let adjusted = detect_split(&supported, 150.0, LayoutMode::Auto, Some(cutter));
    assert_eq!(clean.cutter_x, Some(cutter));
    assert_eq!(adjusted.cutter_x, Some(cutter));
    let (clean_left, clean_right) = measured_fold_edges(&clean);
    let (adjusted_left, adjusted_right) = measured_fold_edges(&adjusted);
    assert!(adjusted_left >= clean_left);
    assert!(adjusted_right <= clean_right);
    assert!(
        adjusted_left > clean_left || adjusted_right < clean_right,
        "supported text did not adjust either endpoint: {clean_left}..{clean_right} -> {adjusted_left}..{adjusted_right}"
    );
    assert_eq!(adjusted.pages[0].points[1].x, adjusted_left);
    assert_eq!(adjusted.pages[1].points[0].x, adjusted_right);
}

#[test]
fn only_a_deep_full_height_fold_makes_an_unbalanced_sheet_a_spread() {
    // A pale photographic plate facing a text page: the two leaves can
    // never balance their ink, so only the fold can carry the decision.
    let sheet = |fold_value: u8, fold_rows: std::ops::Range<usize>| {
        let mut gray = GrayImage::new(1200, 800, 245);
        for y in 40..760 {
            for x in 40..560 {
                gray.set(x, y, 238 - u8::try_from((x + y) % 3).unwrap());
            }
        }
        for y in 60..64 {
            for x in 40..150 {
                gray.set(x, y, 150);
            }
        }
        add_text_lines(&mut gray, 640, 1140);
        for y in fold_rows {
            for x in 592..=608 {
                gray.set(x, y, fold_value);
            }
        }
        gray
    };
    for (name, gray, expected) in [
        (
            "deep full-height fold",
            sheet(120, 0..800),
            LayoutClassification::TwoPageSpread,
        ),
        (
            "fold over half the height",
            sheet(120, 200..600),
            LayoutClassification::SingleUncutPage,
        ),
        (
            "shallow fold",
            sheet(232, 0..800),
            LayoutClassification::SingleUncutPage,
        ),
    ] {
        let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
        assert_eq!(result.classification, expected, "{name}: {result:?}");
    }
}

#[test]
fn a_document_prior_never_reuses_a_shadow_measured_for_another_cutter() {
    let prior = DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.50),
        cluster_dims: ClusterDimensions {
            width: 1200.0,
            height: 800.0,
        },
        agreement_strength: 0.90,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: None,
    };
    // A weak spread a single-page cohort reconciles loses its cutter; the
    // shadow measured at that cutter must not survive it.
    let mut moved = split_at(
        1200,
        800,
        700.0,
        FoldBand::measured(690.0, 710.0),
        LayoutClassification::TwoPageSpread,
        0.4,
        SplitDiagnostics {
            decision_x: 700.0,
            whitespace_score: 0.6,
            ..SplitDiagnostics::default()
        },
    );
    moved.apply_document_prior(
        1200,
        800,
        DocumentPrior {
            dominant_layout: LayoutClassification::SingleUncutPage,
            cutter_ratio_median: None,
            ..prior
        },
    );
    assert_eq!(moved.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(moved.cutter_x, None);
    assert_eq!(
        moved.diagnostics.fold_band,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::CutterInvalidated)
    );
    assert_eq!(moved.pages.len(), 1);
    assert_eq!(moved.pages[0].points[1].x, 1200.0);

    let mut kept = split_at(
        1200,
        800,
        600.0,
        FoldBand::measured(590.0, 610.0),
        LayoutClassification::TwoPageSpread,
        0.8,
        SplitDiagnostics {
            decision_x: 600.0,
            whitespace_score: 0.6,
            ..SplitDiagnostics::default()
        },
    );
    kept.apply_document_prior(1200, 800, prior);
    assert_eq!(measured_fold_edges(&kept), (590.0, 610.0));
    assert_eq!(kept.pages[0].points[1].x, 590.0);
    assert_eq!(kept.pages[1].points[0].x, 610.0);
}

#[test]
fn typed_fold_band_serializes_cutter_invalidation_reason() {
    let prior = DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.50),
        cluster_dims: ClusterDimensions {
            width: 1200.0,
            height: 800.0,
        },
        agreement_strength: 0.90,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: None,
    };
    // A weak spread a single-page cohort reconciles loses its cutter; the
    // shadow measured at that cutter must not survive it.
    let mut moved = split_at(
        1200,
        800,
        700.0,
        FoldBand::measured(690.0, 710.0),
        LayoutClassification::TwoPageSpread,
        0.4,
        SplitDiagnostics {
            decision_x: 700.0,
            whitespace_score: 0.6,
            ..SplitDiagnostics::default()
        },
    );
    moved.apply_document_prior(
        1200,
        800,
        DocumentPrior {
            dominant_layout: LayoutClassification::SingleUncutPage,
            cutter_ratio_median: None,
            ..prior
        },
    );

    let diagnostics = serde_json::to_value(moved.diagnostics).unwrap();
    assert_eq!(diagnostics["foldBand"]["reason"], "cutter-invalidated");
}

#[test]
fn outer_margin_recovery_diagnostics_serialize_scores_and_weak_edge() {
    let diagnostics = serde_json::to_value(SplitDiagnostics {
        left_outer_margin_score: 0.0,
        right_outer_margin_score: 0.64,
        outer_margin_recovery: true,
        outer_margin_weak_edge: Some(OuterMarginSide::Left),
        ..SplitDiagnostics::default()
    })
    .unwrap();
    assert_eq!(diagnostics["leftOuterMarginScore"], 0.0);
    assert_eq!(diagnostics["rightOuterMarginScore"], 0.64);
    assert_eq!(diagnostics["outerMarginRecovery"], true);
    assert_eq!(diagnostics["outerMarginWeakEdge"], "left");
}

fn add_slanted_binary_lines(
    binary: &mut BinaryImage,
    left: usize,
    right: usize,
    angle_degrees: f64,
) {
    let slope = angle_degrees.to_radians().tan();
    let center_x = (left + right) as f64 * 0.5;
    for base_y in (24..binary.height().saturating_sub(24)).step_by(18) {
        for x in left..right {
            let y = (base_y as f64 + slope * (x as f64 - center_x)).round() as isize;
            for offset in 0..3 {
                let sample_y = y + offset;
                if sample_y >= 0 && sample_y < binary.height() as isize {
                    binary.set(x, sample_y as usize, true);
                }
            }
        }
    }
}

#[test]
fn per_leaf_deskew_scores_opposing_leaf_angles() {
    let mut binary = BinaryImage::new(420, 300);
    add_slanted_binary_lines(&mut binary, 18, 190, 3.0);
    add_slanted_binary_lines(&mut binary, 230, 402, -3.0);
    let candidate = score_candidate_leaf_deskew(
        &binary,
        FoldCandidate {
            x: 210.0,
            score: 1.0,
            ..FoldCandidate::default()
        },
    );
    assert!(candidate.joint_deskew_score >= 0.5, "{candidate:?}");
    assert!(
        candidate.left_deskew_angle_degrees * candidate.right_deskew_angle_degrees < 0.0,
        "{candidate:?}"
    );
}

#[test]
fn resolution_limited_offcut_abstains_without_changing_spread_results() {
    let diagnostics = SplitDiagnostics {
        evidence_product: 0.7,
        offcut_boundary_score: 1.0,
        offcut_empty_score: 1.0,
        offcut_width_score: 1.0,
        offcut_no_text_rows_score: 0.7,
        ..SplitDiagnostics::default()
    };
    let mut offcut = split_at(
        660,
        936,
        570.0,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::NotApplicable),
        LayoutClassification::PageWithOffcut,
        0.7,
        diagnostics,
    );
    offcut.abstain_from_resolution_limited_offcut();
    assert_eq!(offcut.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(offcut.cutter_x, None);
    assert_eq!(offcut.pages, vec![page_polygon(0.0, 660.0, 936)]);
    assert!(offcut.diagnostics.abstained);

    let mut spread = split_at(
        660,
        420,
        330.0,
        FoldBand::unmeasured(FoldBandUnmeasuredReason::NoFoldEvidence),
        LayoutClassification::TwoPageSpread,
        0.8,
        SplitDiagnostics::default(),
    );
    let expected = spread.clone();
    spread.abstain_from_resolution_limited_offcut();
    assert_eq!(spread.classification, expected.classification);
    assert_eq!(spread.cutter_x, expected.cutter_x);
    assert_eq!(spread.pages, expected.pages);
}

/// Nearest-neighbour enlargement: the same printed page scanned at an
/// integer multiple of the resolution.
fn enlarged(gray: &GrayImage, factor: usize) -> GrayImage {
    let mut out = GrayImage::new(gray.width() * factor, gray.height() * factor, 0);
    for y in 0..out.height() {
        for x in 0..out.width() {
            out.set(x, y, gray.get(x / factor, y / factor));
        }
    }
    out
}

fn leaf_x_extents(result: &SplitResult) -> Vec<(f64, f64)> {
    result
        .pages
        .iter()
        .map(|page| {
            let xs = page.points.iter().map(|point| point.x);
            (
                xs.clone().fold(f64::INFINITY, f64::min),
                xs.fold(f64::NEG_INFINITY, f64::max),
            )
        })
        .collect()
}

#[test]
fn layout_decisions_and_leaf_geometry_are_the_same_at_150_300_and_600_dpi() {
    let page = |width, height, columns: &[(usize, usize)], fold: Option<usize>| {
        let mut gray = GrayImage::new(width, height, 245);
        for &(left, right) in columns {
            add_text_lines(&mut gray, left, right);
        }
        if let Some(x) = fold {
            add_vertical_fold(&mut gray, x);
        }
        gray
    };
    let cases = [
        (
            "spread",
            page(660, 420, &[(35, 300), (360, 625)], Some(330)),
            LayoutClassification::TwoPageSpread,
        ),
        (
            "single with a wide margin note",
            page(660, 936, &[(45, 530), (600, 635)], None),
            LayoutClassification::SingleUncutPage,
        ),
        (
            "page with an empty offcut",
            page(660, 936, &[(45, 530)], Some(570)),
            LayoutClassification::PageWithOffcut,
        ),
        (
            "portrait two-column page",
            page(300, 460, &[(24, 136), (164, 276)], Some(150)),
            LayoutClassification::SingleUncutPage,
        ),
        (
            "two columns without a gutter",
            page(660, 420, &[(35, 300), (360, 625)], None),
            LayoutClassification::SingleUncutPage,
        ),
    ];
    for (name, base, expected) in cases {
        let reference = detect_split(&base, 150.0, LayoutMode::Auto, None);
        assert_eq!(reference.classification, expected, "{name}: {reference:?}");
        let reference_leaves = leaf_x_extents(&reference);
        for factor in [2, 4] {
            let scan = enlarged(&base, factor);
            let result = detect_split(&scan, 150.0 * factor as f64, LayoutMode::Auto, None);
            assert_eq!(
                result.classification, expected,
                "{name} x{factor}: {result:?}"
            );
            let tolerance = 0.01 * scan.width() as f64;
            let scale = factor as f64;
            match (reference.cutter_x, result.cutter_x) {
                (None, None) => {}
                (Some(base_cut), Some(cut)) => assert!(
                    (cut - base_cut * scale).abs() <= tolerance,
                    "{name} x{factor}: cutter {cut} vs {}",
                    base_cut * scale
                ),
                other => panic!("{name} x{factor}: cutter changed {other:?}"),
            }
            let leaves = leaf_x_extents(&result);
            assert_eq!(leaves.len(), reference_leaves.len(), "{name} x{factor}");
            for (&(left, right), &(base_left, base_right)) in leaves.iter().zip(&reference_leaves) {
                assert!(
                    (left - base_left * scale).abs() <= tolerance
                        && (right - base_right * scale).abs() <= tolerance,
                    "{name} x{factor}: leaf {left}..{right} vs {}..{}",
                    base_left * scale,
                    base_right * scale
                );
            }
        }
    }
}

#[test]
fn spread_leaves_never_leave_ink_in_the_fold_they_exclude() {
    let spread = || {
        let mut gray = GrayImage::new(1200, 800, 245);
        add_text_lines(&mut gray, 60, 560);
        add_text_lines(&mut gray, 640, 1140);
        for y in 0..800 {
            for x in 590..=610 {
                gray.set(x, y, 150);
            }
        }
        gray
    };
    let mut crossing_dark = spread();
    add_fold_crossing_text_with_value(&mut crossing_dark, 600, 35);
    let mut crossing_pale = spread();
    add_fold_crossing_text_with_value(&mut crossing_pale, 600, 120);
    let mut dotted_column = spread();
    for y in (30..770).step_by(6) {
        dotted_column.set(593, y, 25);
        dotted_column.set(594, y, 25);
    }
    let mut margin_glyphs = spread();
    for y in (48..752).step_by(18) {
        for x in 603..610 {
            margin_glyphs.set(x, y, 35);
            margin_glyphs.set(x, y + 1, 35);
        }
    }
    let cases = [
        ("shadow only", spread()),
        ("dark text across the fold", crossing_dark),
        ("pale text across the fold", crossing_pale),
        ("an inked column inside the shadow", dotted_column),
        ("margin glyphs under the shadow", margin_glyphs),
    ];
    for (name, gray) in cases {
        let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
        assert_eq!(
            result.classification,
            LayoutClassification::TwoPageSpread,
            "{name}: {result:?}"
        );
        let cutter = result.cutter_x.expect("a spread has a cutter");
        assert!((585.0..=615.0).contains(&cutter), "{name}: cutter {cutter}");
        let leaves = leaf_x_extents(&result);
        let (gap_left, gap_right) = (leaves[0].1, leaves[1].0);
        assert!(
            gap_left <= cutter && cutter <= gap_right,
            "{name}: {leaves:?}"
        );
        for x in gap_left.ceil() as usize..gap_right.floor() as usize {
            for y in 0..gray.height() {
                assert!(
                    gray.get(x, y) >= 140,
                    "{name}: ink at ({x}, {y}) falls between the leaves {leaves:?}"
                );
            }
        }
    }
}

#[test]
fn thick_dark_spine_with_left_table_rule_splits_as_spread_not_offcut() {
    let mut gray = GrayImage::new(1200, 800, 244);
    add_text_lines(&mut gray, 110, 540);
    add_text_lines(&mut gray, 650, 1120);
    // Vertical left table border on the left leaf.
    for y in 50..740 {
        for x in 90..93 {
            gray.set(x, y, 25);
        }
    }
    // Thick dark physical spine (~3.2% width, wider than the 2.5% quiet-run cap).
    for y in 0..800 {
        for x in 581..620 {
            let d = (x as f64 - 600.0).abs();
            let v = if d <= 8.0 {
                20
            } else {
                (20.0 + (d - 8.0) * 14.0).min(244.0) as u8
            };
            gray.set(x, y, v);
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "thick spine spread must not be downgraded to offcut or single: {result:#?}"
    );
    let cutter = result.cutter_x.expect("spread has a cutter");
    assert!(
        (580.0..=620.0).contains(&cutter),
        "cutter {cutter} must sit in the physical spine"
    );
}

#[test]
fn saturated_vertical_table_border_does_not_steal_cutter_from_grayscale_spine() {
    let mut gray = GrayImage::new(1200, 800, 242);
    add_text_lines(&mut gray, 70, 535);
    add_text_lines(&mut gray, 665, 1130);
    // Crisp 2 px vertical table border near the inner margin of the right leaf
    // with bright paper on both sides (zero darkness beside the rule).
    for y in 60..740 {
        gray.set(660, y, 18);
        gray.set(661, y, 18);
    }
    // Broad continuous-tone spine shadow centered at x=600.
    for y in 12..788 {
        for x in 580..=620 {
            let d = (x as f64 - 600.0).abs();
            let drop = ((1.0 - d / 21.0).max(0.0) * 65.0).round() as u8;
            gray.set(x, y, 242u8.saturating_sub(drop));
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    let cutter = result.cutter_x.expect("spread has a cutter");
    assert!(
        (582.0..=618.0).contains(&cutter),
        "cutter {cutter} was pulled off the spine valley toward the table rule: {result:#?}"
    );
}

#[test]
fn tall_shadow_streak_inside_gutter_band_does_not_disable_glyph_protection() {
    let mut gray = GrayImage::new(1200, 800, 245);
    add_text_lines(&mut gray, 60, 560);
    add_text_lines(&mut gray, 640, 1140);
    // Wide gutter shadow covering x=540..=660 so both leaves' inner print falls in the band.
    for y in 0..800 {
        for x in 540..=660 {
            let d = (x as f64 - 600.0).abs();
            let shade = (165.0 + (d / 60.0) * 55.0).min(230.0) as u8;
            gray.set(x, y, shade);
        }
        // Tall vertical shadow streaks (< 60% column occupancy, > 40 rows tall,
        // disconnected from glyphs) inside the band so raw row_has_support merges
        // into a long run and only the glyph-only path protects the endpoints.
        for x in [586usize, 587, 612, 613] {
            if (120..520).contains(&y) {
                gray.set(x, y, 95);
            }
        }
    }
    // Distinct inner margin glyph columns under the gutter shadow at x=562..580 and x=618..636.
    for y in (60..740).step_by(24) {
        for x in (562..582).step_by(5) {
            for dy in 0..8 {
                for dx in 0..3 {
                    gray.set(x + dx, y + dy, 30);
                }
            }
        }
        for x in (618..638).step_by(5) {
            for dy in 0..8 {
                for dx in 0..3 {
                    gray.set(x + dx, y + dy, 30);
                }
            }
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{result:#?}"
    );
    let leaves = leaf_x_extents(&result);
    assert!(
        leaves[0].1 >= 580.0,
        "left leaf excluded inner glyph column: leaves={leaves:?}"
    );
    assert!(
        leaves[1].0 <= 618.0,
        "right leaf excluded inner glyph column: leaves={leaves:?}"
    );
}

#[test]
fn two_column_leaf_facing_blank_leaf_does_not_split_between_columns() {
    let mut gray = GrayImage::new(1200, 800, 245);
    // Strong physical binding fold at x=600 separating blank left leaf from right leaf.
    for y in 0..800 {
        for x in 592..=608 {
            let d = (x as f64 - 600.0).abs();
            let v = (40.0 + d * 20.0).min(245.0) as u8;
            gray.set(x, y, v);
        }
    }
    // Two-column abbreviations list on the right leaf with a flat gap around x=810 (67.5%).
    add_justified_glyph_lines(&mut gray, 650, 770);
    add_justified_glyph_lines(&mut gray, 850, 1130);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    if let Some(cutter) = result.cutter_x {
        assert!(
            (cutter - 810.0).abs() > 50.0,
            "cutter {cutter} split between the two columns on one printed leaf: {result:#?}"
        );
    }
    for &(left, right) in &leaf_x_extents(&result) {
        let overlaps_col1 = left < 770.0 && right > 650.0;
        let overlaps_col2 = left < 1130.0 && right > 850.0;
        if overlaps_col1 || overlaps_col2 {
            assert!(
                overlaps_col1 && overlaps_col2,
                "both columns of the right leaf must stay together: leaves={:?}",
                leaf_x_extents(&result)
            );
        }
    }
}

#[test]
fn a_spread_prior_never_grafts_its_median_onto_a_weak_single_page() {
    let prior = DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.50),
        cluster_dims: ClusterDimensions {
            width: 1200.0,
            height: 800.0,
        },
        agreement_strength: 0.90,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: None,
    };
    // Only detection can verify a cut on the page's own pixels; the
    // reconciliation arithmetic keeps the page whole and records that it
    // disagrees with its cohort.
    let kept = reconcile_layout_decision(
        LayoutClassification::SingleUncutPage,
        0.35,
        None,
        true,
        1200,
        800,
        prior,
        0.60,
    );
    assert_eq!(kept.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(kept.cutter_x, None);
    assert!(!kept.reconciliation.reconciled);
    assert!(kept.reconciliation.cluster_agreement < 0.0);

    // A whole-sheet fallback never holds the confident-minority guarantee,
    // whatever score it carries.
    let fallback = reconcile_layout_decision(
        LayoutClassification::TwoPageSpread,
        0.95,
        Some(600.0),
        false,
        1200,
        800,
        DocumentPrior {
            dominant_layout: LayoutClassification::SingleUncutPage,
            cutter_ratio_median: None,
            ..prior
        },
        0.60,
    );
    assert_eq!(
        fallback.classification,
        LayoutClassification::SingleUncutPage
    );
    assert!(fallback.reconciliation.reconciled);
}

fn cohort_prior(corridor: Option<CutterCorridor>) -> DocumentPrior {
    DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.53),
        cluster_dims: ClusterDimensions {
            width: 980.0,
            height: 684.0,
        },
        agreement_strength: 0.85,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: corridor,
    }
}

const CPA_CORRIDOR: CutterCorridor = CutterCorridor {
    low_ratio: 0.44,
    high_ratio: 0.58,
    expected_ratio: 0.53,
    anchor_count: 8,
    considered_count: 9,
};

fn resolve_with_prior(gray: &GrayImage, prior: DocumentPrior) -> SplitResult {
    let analysis = prepare_analysis(gray, 150.0, true, None);
    let gutter = analysis.source_gutter(Some(prior));
    resolve_against_spread_prior(
        gray,
        &analysis,
        &gutter,
        prior,
        0.0,
        SplitDiagnostics::default(),
    )
}

#[test]
fn a_cohort_cut_stays_in_the_sheets_own_gutter_instead_of_the_median() {
    // Cohort page 48: the right leaf starts before the cohort's median
    // cutter. Cutting at the median would slice its first column.
    let mut gray = GrayImage::new(980, 684, 245);
    add_text_lines(&mut gray, 60, 436);
    add_text_lines(&mut gray, 492, 920);
    let result = resolve_with_prior(&gray, cohort_prior(Some(CPA_CORRIDOR)));
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(result.decision_basis, LayoutDecisionBasis::CohortReconciled);
    let cutter = result.cutter_x.unwrap();
    assert!(
        (446.0..=482.0).contains(&cutter),
        "the cut keeps a clearance from both columns: {cutter}"
    );
    assert!(result.cohort_conflict.is_none());
}

#[test]
fn a_cohort_cut_on_a_skewed_sheet_never_slices_source_space_ink() {
    // A right-only leaf scanned 3 degrees off: its text block starts left
    // of the median cutter at the top and right of it at the bottom. The
    // cutter is a straight source-space column, so the cut it emits must
    // clear the block on the unrotated pixels, not only after deskew.
    let mut level = GrayImage::new(980, 684, 245);
    add_text_lines(&mut level, 470, 920);
    let tilted = rotate_gray(&level, 3.0);
    let result = resolve_with_prior(&tilted, cohort_prior(Some(CPA_CORRIDOR)));
    let ink_left_of = |edge: f64| {
        (0..tilted.height())
            .flat_map(|y| (0..tilted.width()).map(move |x| (x, y)))
            .filter(|&(x, y)| (x as f64) < edge && tilted.get(x, y) < 128)
            .count()
    };
    match result.classification {
        LayoutClassification::TwoPageSpread => {
            let right_leaf_left = result.pages[1].points[0].x;
            assert_eq!(ink_left_of(right_leaf_left), 0, "{result:?}");
        }
        _ => assert_eq!(result.pages.len(), 1, "{result:?}"),
    }
}

#[test]
fn a_keep_half_suggestion_carries_the_verified_cut_of_an_off_center_sheet() {
    // A blank left side and a text block starting at x=438, short of the
    // middle: keeping the right half at 50% would slice 52 px of text.
    let mut gray = GrayImage::new(980, 684, 245);
    add_text_lines(&mut gray, 438, 920);
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    let suggestion = result.suggested_keep_half.expect("{result:?}");
    assert_eq!(suggestion.side, LeafSide::Right);
    let cutter = suggestion.cutter_ratio * 980.0;
    assert!(
        cutter < 438.0,
        "the kept half starts before its text: {cutter}"
    );
    let mut mirrored = GrayImage::new(980, 684, 245);
    add_text_lines(&mut mirrored, 60, 542);
    let mirrored = detect_split(&mirrored, 150.0, LayoutMode::Auto, None);
    let suggestion = mirrored.suggested_keep_half.expect("{mirrored:?}");
    assert_eq!(suggestion.side, LeafSide::Left);
    assert!(
        suggestion.cutter_ratio * 980.0 > 980.0 - 438.0,
        "{suggestion:?}"
    );
}

#[test]
fn a_folio_in_the_outer_margin_withholds_the_keep_half_suggestion() {
    // The off-center sheet above, with a folio at x=20..31 in the left
    // half's outer margin, which leaf occupancy does not read.
    let mut gray = GrayImage::new(980, 684, 245);
    add_text_lines(&mut gray, 438, 920);
    for x in 20..32 {
        for y in 640..652 {
            gray.set(x, y, 20);
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(result.suggested_keep_half, None, "{result:?}");

    let mut mirrored = GrayImage::new(980, 684, 245);
    add_text_lines(&mut mirrored, 60, 542);
    for x in 948..960 {
        for y in 640..652 {
            mirrored.set(x, y, 20);
        }
    }
    let mirrored = resolve_with_prior(&mirrored, cohort_prior(None));
    assert_eq!(mirrored.suggested_keep_half, None, "{mirrored:?}");
}

#[test]
fn a_prior_band_outside_the_cuttable_middle_leaves_the_sheet_whole() {
    let mut gray = GrayImage::new(980, 684, 245);
    add_text_lines(&mut gray, 60, 920);
    let narrow = CutterCorridor {
        low_ratio: 0.20,
        high_ratio: 0.24,
        expected_ratio: 0.22,
        ..CPA_CORRIDOR
    };
    let prior = DocumentPrior {
        cutter_ratio_median: Some(0.22),
        ..cohort_prior(Some(narrow))
    };
    let result = resolve_with_prior(&gray, prior);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(
        result.decision_basis,
        LayoutDecisionBasis::AbstentionFallback
    );
    assert_eq!(
        result.cohort_conflict.map(|conflict| conflict.reason),
        Some(CohortConflictReason::NoSafeCutter)
    );
    // An ungated prior's tolerance band can miss the middle too.
    let ungated = resolve_with_prior(
        &gray,
        DocumentPrior {
            cutter_ratio_median: Some(0.20),
            ..cohort_prior(None)
        },
    );
    assert_eq!(
        ungated.classification,
        LayoutClassification::SingleUncutPage
    );
    assert!(ungated.cohort_conflict.is_none());
}

#[test]
fn a_cohort_admits_a_one_sided_leaf_only_when_its_corridor_passed_the_gate() {
    // Cohort page 72: two columns on the left leaf, nothing on the right.
    let mut gray = GrayImage::new(980, 684, 245);
    add_text_lines(&mut gray, 66, 228);
    add_text_lines(&mut gray, 262, 440);
    let gated = resolve_with_prior(&gray, cohort_prior(Some(CPA_CORRIDOR)));
    assert_eq!(gated.classification, LayoutClassification::TwoPageSpread);
    assert!(gated.cutter_x.unwrap() > 450.0);

    // A prior that never passed the cohort gate cannot vouch for a blank
    // leaf, and it names no conflict it was not strong enough to hold.
    assert_eq!(gated.suggested_keep_half, None);
    let ungated = resolve_with_prior(&gray, cohort_prior(None));
    let suggestion = ungated.suggested_keep_half.unwrap();
    assert_eq!(suggestion.side, LeafSide::Left);
    // The suggestion carries its verified cut, clear of the left column.
    assert!(suggestion.cutter_ratio * 980.0 >= 440.0, "{suggestion:?}");
    assert_eq!(
        ungated.classification,
        LayoutClassification::SingleUncutPage
    );
    assert_eq!(
        ungated.decision_basis,
        LayoutDecisionBasis::AbstentionFallback
    );
    assert!(ungated.confidence <= ABSTENTION_MAX_CONFIDENCE);
    assert!(ungated.cohort_conflict.is_none());

    // Two page bodies near its median are what an ungated prior accepted.
    let mut bilateral = gray.clone();
    add_text_lines(&mut bilateral, 560, 920);
    let two_bodies = resolve_with_prior(&bilateral, cohort_prior(None));
    assert_eq!(
        two_bodies.classification,
        LayoutClassification::TwoPageSpread
    );
}

#[test]
fn content_across_the_corridor_is_single_page_proof_and_sparse_content_a_conflict() {
    let mut crossing = GrayImage::new(980, 684, 245);
    add_text_lines(&mut crossing, 60, 920);
    let proven = resolve_with_prior(&crossing, cohort_prior(Some(CPA_CORRIDOR)));
    assert_eq!(proven.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(proven.decision_basis, LayoutDecisionBasis::LocalEvidence);
    assert!(proven.confidence >= CROSSING_SINGLE_CONFIDENCE);
    assert!(proven.cohort_conflict.is_none());

    // One title line across the middle blocks every cut without proving
    // one page: the sheet stays whole and names the conflict.
    let mut sparse = GrayImage::new(980, 684, 245);
    for x in 300..700 {
        sparse.set(x, 300, 20);
        sparse.set(x, 301, 20);
    }
    let unresolved = resolve_with_prior(&sparse, cohort_prior(Some(CPA_CORRIDOR)));
    assert_eq!(
        unresolved.classification,
        LayoutClassification::SingleUncutPage
    );
    assert_eq!(
        unresolved.decision_basis,
        LayoutDecisionBasis::AbstentionFallback
    );
    let conflict = unresolved.cohort_conflict.unwrap();
    assert_eq!(conflict.reason, CohortConflictReason::ContentCrossesGutter);
    assert_eq!(
        conflict.expected_classification,
        CohortExpectedLayout::Spread
    );
    assert_eq!((conflict.support_count, conflict.considered_count), (8, 9));
    assert_eq!(conflict.verified_safe_cutter_ratio, None);
}

#[test]
fn an_unobserved_spread_cue_is_never_single_page_certainty() {
    // Cohort page 54: the widest quiet run sits outside the central gate, so
    // the spread gates never measure anything. The fallback abstains.
    let mut gray = GrayImage::new(980, 684, 245);
    for x in 704..772 {
        for y in 66..82 {
            if x % 13 < 2 || y < 68 {
                gray.set(x, y, 20);
            }
        }
    }
    let result = detect_split(&gray, 150.0, LayoutMode::Auto, None);
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(
        result.decision_basis,
        LayoutDecisionBasis::AbstentionFallback
    );
    assert!(result.confidence <= ABSTENTION_MAX_CONFIDENCE, "{result:?}");
    // The empty left leaf is measured, not inferred from sparse ink.
    assert_eq!(
        result.suggested_keep_half.map(|suggestion| suggestion.side),
        Some(LeafSide::Right)
    );

    // Portrait geometry and text across the middle are positive proof.
    let mut portrait = GrayImage::new(684, 980, 245);
    add_text_lines(&mut portrait, 60, 620);
    let portrait = detect_split(&portrait, 150.0, LayoutMode::Auto, None);
    assert_eq!(portrait.decision_basis, LayoutDecisionBasis::LocalEvidence);
    let mut crossing = GrayImage::new(980, 684, 245);
    add_text_lines(&mut crossing, 60, 920);
    let crossing = detect_split(&crossing, 150.0, LayoutMode::Auto, None);
    assert_eq!(crossing.decision_basis, LayoutDecisionBasis::LocalEvidence);
    assert!(crossing.confidence >= 0.60, "{crossing:?}");

    // Content that blocks every cut without filling the corridor proves
    // neither layout: the sheet stays whole, unresolved.
    let mut title = GrayImage::new(980, 684, 245);
    for x in 300..700 {
        title.set(x, 300, 20);
        title.set(x, 301, 20);
    }
    let title = detect_split(&title, 150.0, LayoutMode::Auto, None);
    assert_eq!(title.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(
        title.decision_basis,
        LayoutDecisionBasis::AbstentionFallback
    );
    assert!(title.confidence <= ABSTENTION_MAX_CONFIDENCE, "{title:?}");
    assert_eq!(title.suggested_keep_half, None);

    // An explicit choice says so.
    let forced = detect_split(&gray, 150.0, LayoutMode::Single, None);
    assert_eq!(forced.decision_basis, LayoutDecisionBasis::ExplicitOverride);
}

#[test]
fn a_corridor_validates_its_order_and_only_rides_on_a_spread_prior() {
    assert!(cohort_prior(Some(CPA_CORRIDOR)).validate().is_ok());
    for corridor in [
        CutterCorridor {
            expected_ratio: 0.60,
            ..CPA_CORRIDOR
        },
        CutterCorridor {
            anchor_count: 0,
            ..CPA_CORRIDOR
        },
        CutterCorridor {
            anchor_count: 10,
            ..CPA_CORRIDOR
        },
        CutterCorridor {
            low_ratio: f64::NAN,
            ..CPA_CORRIDOR
        },
    ] {
        assert!(
            cohort_prior(Some(corridor)).validate().is_err(),
            "{corridor:?}"
        );
    }
    assert!(DocumentPrior {
        dominant_layout: LayoutClassification::SingleUncutPage,
        cutter_ratio_median: None,
        ..cohort_prior(Some(CPA_CORRIDOR))
    }
    .validate()
    .is_err());
}

#[test]
fn keep_half_uses_detected_off_center_cut_on_spread_and_middle_on_single() {
    // Build a synthetic off-center two-page spread: left leaf text shifted right
    // by a wide left margin so the real gutter sits around x = 0.57, not 0.50.
    let width = 1200usize;
    let height = 800usize;
    let gutter = 684usize; // 0.57 * 1200
    let mut spread = GrayImage::new(width, height, 245);
    for line in 0..22 {
        let top = 80 + line * 28;
        // Left page block: x = 260..630 (crosses geometric center x = 600!)
        for y in top..top + 10 {
            for x in (260..630).step_by(9) {
                for dx in 0..5 {
                    spread.set(x + dx, y, 25);
                }
            }
        }
        // Right page block: x = 735..1120
        for y in top..top + 10 {
            for x in (735..1120).step_by(9) {
                for dx in 0..5 {
                    spread.set(x + dx, y, 25);
                }
            }
        }
    }
    // Subtle fold crease at the real off-center gutter.
    for y in 40..height - 40 {
        for dx in 0..6 {
            spread.set(gutter - 3 + dx, y, 195);
        }
    }

    let auto = detect_split(&spread, 150.0, LayoutMode::Auto, None);
    assert_eq!(auto.classification, LayoutClassification::TwoPageSpread);
    let auto_cut = auto.cutter_x.expect("auto spread should measure a cut");
    assert!(
        auto_cut > width as f64 * 0.54,
        "expected off-center cut > 0.54, got {}",
        auto_cut / width as f64
    );

    let keep_left = detect_split(&spread, 150.0, LayoutMode::KeepLeft, None);
    assert_eq!(
        keep_left.classification,
        LayoutClassification::PageWithOffcut
    );
    assert_eq!(
        keep_left.decision_basis,
        LayoutDecisionBasis::ExplicitOverride
    );
    assert_eq!(
        keep_left.cutter_x,
        Some(auto_cut),
        "KeepLeft should keep the detected off-center cut instead of 0.5"
    );

    let keep_right = detect_split(&spread, 150.0, LayoutMode::KeepRight, None);
    assert_eq!(
        keep_right.classification,
        LayoutClassification::PageWithOffcut
    );
    assert_eq!(
        keep_right.decision_basis,
        LayoutDecisionBasis::ExplicitOverride
    );
    assert_eq!(
        keep_right.cutter_x,
        Some(auto_cut),
        "KeepRight should keep the detected off-center cut instead of 0.5"
    );

    // An explicit manual cut still wins over detection.
    let manual = detect_split(&spread, 150.0, LayoutMode::KeepLeft, Some(500.0));
    assert_eq!(manual.cutter_x, Some(500.0));

    // A single page without a spread cut falls back to the geometric middle.
    let mut single = GrayImage::new(700, 900, 245);
    for line in 0..20 {
        let top = 80 + line * 32;
        for y in top..top + 10 {
            for x in (100..600).step_by(9) {
                for dx in 0..5 {
                    single.set(x + dx, y, 25);
                }
            }
        }
    }
    let unmeasured_left = detect_split(&single, 150.0, LayoutMode::KeepLeft, None);
    assert_eq!(unmeasured_left.cutter_x, Some(350.0));
}
