use super::*;
use crate::CleanupOptions;
use scan_primitives::{BinaryImage, GrayImage};

fn deferred_output(
    source_page_index: usize,
    half: PageHalf,
    height: usize,
    spread_content_top: Option<f64>,
) -> GeometryOutput {
    GeometryOutput {
        options: CleanupOptions::default(),
        source_page_index,
        half,
        width: 700,
        height,
        paper_width: 700.0,
        paper_height: height as f64,
        content_detected: false,
        spread_content_top,
        top_paper_rows: spread_content_top.map_or(0, |top| top as usize),
        optical_content_bounds_x: None,
        fold_side_near_paper_run: 0,
        outer_near_paper_edge_runs: NearPaperEdgeRuns::default(),
        ink_anchor_x: None,
        has_size_voting_surplus: false,
    }
}

#[test]
fn matched_canvas_dimension_uses_nearest_rank_ninetieth_percentile() {
    assert_eq!(robust_quantile_dimension([60, 60].into_iter()), 60);
    assert_eq!(
        robust_quantile_dimension([80, 80, 80, 80, 80, 80, 80, 80, 80, 140].into_iter()),
        80
    );
}

#[test]
fn background_publication_guard_handles_coarse_grid_rounding_boundary() {
    let canvas = DocumentCanvas {
        width_points: 411.0,
        height_points: 595.0,
        width_px: 1_713,
        height_px: 2_479,
    };
    let expected = background_canvas_dimensions(&canvas, 150.0);
    assert_eq!(expected, (856, 1_240));
    for (actual, expected_target) in [
        (expected, expected),
        ((855, 1_239), expected),
        ((857, 1_241), expected),
    ] {
        assert_eq!(
            background_dimensions_to_publish(
                actual.0,
                actual.1,
                expected_target.0,
                expected_target.1,
            ),
            expected,
            "actual background dimensions: {actual:?}",
        );
    }
}

#[test]
fn matched_canvas_for_options_uses_the_page_dpi_grid() {
    let document_canvas = DocumentCanvas {
        width_points: 612.0,
        height_points: 792.0,
        width_px: 2_550,
        height_px: 3_300,
    };
    let options = CleanupOptions {
        dpi: 150.0,
        ..CleanupOptions::default()
    };

    let canvas = matched_canvas_for_options(document_canvas, &options).unwrap();

    assert_eq!(canvas.width_px, 1_275);
    assert_eq!(canvas.height_px, 1_650);
    assert_eq!(canvas.width_points, document_canvas.width_points);
    assert_eq!(canvas.height_points, document_canvas.height_points);
}

#[test]
fn a_placeholder_scan_uses_the_matched_papers_units_for_margins() {
    let options = CleanupOptions {
        dpi: 72.0,
        source_dpi: Some(72.0),
        margins_mm: Some(crate::MarginsMm::default()),
        crop_content: true,
        ..CleanupOptions::default()
    }
    .at_scan_resolution(1439, 2027);
    for (width, height, margin) in [(527, 748, 14), (1439, 2027, 59)] {
        let canvas = DocumentCanvas {
            width_points: width as f64,
            height_points: height as f64,
            width_px: width,
            height_px: height,
        };
        let placement = plan_canvas_placement_for(
            1308,
            2001,
            1439.0,
            2027.0,
            true,
            &options,
            PageHalf::Full,
            &canvas,
        );
        assert_eq!(placement.requested_margins, [margin; 4]);
    }
}

#[test]
fn matched_canvas_uses_each_pages_placement_dpi() {
    let canvas = DocumentCanvas {
        width_points: 612.0,
        height_points: 792.0,
        width_px: 2550,
        height_px: 3300,
    };
    let mut scan = deferred_output(0, PageHalf::Full, 1000, None);
    scan.options.match_page_size = true;
    scan.options.dpi = 300.0;
    let mut placeholder = scan.clone();
    placeholder.options.placement_scale = 300.0 / 72.0;
    for output in [scan, placeholder] {
        let actual = matched_canvas_for_options(canvas, &output.options).unwrap();
        let dpi = output.options.placement_dpi();
        assert_eq!(
            (actual.width_px, actual.height_px),
            (
                (612.0 * dpi / 72.0).round() as usize,
                (792.0 * dpi / 72.0).round() as usize
            )
        );
    }
}

#[test]
fn matched_canvas_uses_one_paper_scale_across_an_off_center_spread_cutter() {
    let options = CleanupOptions {
        dpi: 150.0,
        margins_pixels: Some([30.0; 4]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 1_102.0 / 150.0 * 72.0,
        height_points: 1_626.0 / 150.0 * 72.0,
        width_px: 1_102,
        height_px: 1_626,
    };
    let left_paper = matched_output_paper_dimensions_for(
        2_203,
        1_573,
        OrthogonalRotation::None,
        crate::engine::render::PageHalf::Left,
    );
    let right_paper = matched_output_paper_dimensions_for(
        2_203,
        1_573,
        OrthogonalRotation::None,
        crate::engine::render::PageHalf::Right,
    );
    assert_eq!(left_paper, (1_101.5, 1_573.0));
    assert_eq!(right_paper, left_paper);

    let left = plan_canvas_placement_for(
        876,
        1_407,
        left_paper.0,
        left_paper.1,
        true,
        &options,
        crate::engine::render::PageHalf::Left,
        &canvas,
    );
    let right = plan_canvas_placement_for(
        607,
        1_405,
        right_paper.0,
        right_paper.1,
        true,
        &options,
        crate::engine::render::PageHalf::Right,
        &canvas,
    );

    assert_eq!(left.paper_scale, right.paper_scale);
    assert!(left.content_height.abs_diff(right.content_height) <= 2);
    assert_eq!((left.content_width, left.content_height), (876, 1_407));
    assert_eq!((right.content_width, right.content_height), (607, 1_405));
    assert_eq!((left.left, left.top), (113, 30));
    assert_eq!((right.left, right.top), (247, 30));
    assert_eq!(canvas.width_px - left.left - left.content_width, left.left);
    assert!((canvas.width_px - right.left - right.content_width).abs_diff(right.left) <= 1);
}

#[test]
fn cropped_matched_canvas_keeps_native_scale_instead_of_downscaling_by_original_paper() {
    let options = CleanupOptions {
        dpi: 150.0,
        crop_content: true,
        match_page_size: true,
        margins_mm: Some(crate::MarginsMm {
            left_mm: 2.0,
            top_mm: 2.0,
            right_mm: 2.0,
            bottom_mm: 2.0,
        }),
        ..CleanupOptions::default()
    };
    // Original source paper is 513.12 x 683.04 pt (1069 x 1423 px at 150 DPI),
    // while the matched canvas is sized to the largest cropped page (360 x 590 pt).
    let canvas = DocumentCanvas {
        width_points: 360.0,
        height_points: 590.0,
        width_px: 750,
        height_px: 1_229,
    };
    let placement = plan_canvas_placement_for(
        432,
        1_085,
        1_069.0,
        1_423.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert_eq!(placement.paper_scale, 1.0);
    assert!(!placement.undersized_paper);
    assert_eq!(
        (placement.content_width, placement.content_height),
        (432, 1_085)
    );
    assert!(canvas_placement_warning_events(placement, &canvas, true).is_empty());
}

#[test]
fn cropped_matched_canvas_absorbs_one_pixel_grid_rounding_without_resampling() {
    let options = CleanupOptions {
        dpi: 300.0,
        crop_content: true,
        match_page_size: true,
        margins_mm: Some(crate::MarginsMm {
            left_mm: 5.0,
            top_mm: 5.0,
            right_mm: 5.0,
            bottom_mm: 5.0,
        }),
        ..CleanupOptions::default()
    };
    // 5 mm at 300 DPI = 59.0551 px per side (118 px total).
    // Canvas height 1619 leaves inner_height = 1501 for a 1502 px crop
    // (within CANVAS_GRID_TOLERANCE_PX), and Math.ceil inflates width_px by
    // < 1 px over exact 300 DPI; neither should force a 1-px raster resample.
    let canvas = DocumentCanvas {
        width_points: 1_282.1 / 300.0 * 72.0,
        height_points: 1_618.1 / 300.0 * 72.0,
        width_px: 1_283,
        height_px: 1_619,
    };
    let placement = plan_canvas_placement_for(
        1_165,
        1_505,
        1_700.0,
        2_400.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert!(!placement.overflow);
    assert_eq!(
        (placement.content_width, placement.content_height),
        (1_165, 1_505)
    );
    assert_eq!(placement.top, 57);
    assert!(placement.left + placement.content_width <= canvas.width_px);
    assert!(placement.top + placement.content_height <= canvas.height_px);
    assert!(canvas_placement_warning_events(placement, &canvas, true).is_empty());

    // Larger oversize crops still trigger overflow fitting instead of eroding margins.
    let oversized = plan_canvas_placement_for(
        1_165,
        1_560,
        1_700.0,
        2_400.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert!(oversized.overflow);
    assert!(oversized.content_height < 1_560);
}

#[test]
fn matched_canvas_uses_one_overflow_fit_across_an_off_center_spread_cutter() {
    let options = CleanupOptions {
        dpi: 150.0,
        margins_pixels: Some([0.0; 4]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 1_102.0 / 150.0 * 72.0,
        height_points: 1_626.0 / 150.0 * 72.0,
        width_px: 1_102,
        height_px: 1_626,
    };
    let paper = matched_output_paper_dimensions_for(
        2_261,
        1_573,
        OrthogonalRotation::None,
        crate::engine::render::PageHalf::Left,
    );
    let leaves = [(1_198, 1_198), (599, 599)];
    let shared_fit = leaves
        .into_iter()
        .map(|(width, height)| {
            canvas_fit_for(width, height, paper.0, paper.1, true, &options, &canvas).overflow_fit
        })
        .reduce(f64::min)
        .unwrap();
    assert!(shared_fit < 1.0);

    let left = plan_canvas_placement_for_with_optical_center_and_fit(
        leaves[0].0,
        leaves[0].1,
        paper.0,
        paper.1,
        true,
        &options,
        crate::engine::render::PageHalf::Left,
        &canvas,
        None,
        Some(shared_fit),
    );
    let right = plan_canvas_placement_for_with_optical_center_and_fit(
        leaves[1].0,
        leaves[1].1,
        paper.0,
        paper.1,
        true,
        &options,
        crate::engine::render::PageHalf::Right,
        &canvas,
        None,
        Some(shared_fit),
    );

    assert!(left.overflow);
    assert!(right.overflow);
    assert_eq!(
        left.content_width * leaves[1].0,
        right.content_width * leaves[0].0
    );
    assert_eq!(
        left.content_height * leaves[1].1,
        right.content_height * leaves[0].1
    );
}

#[test]
fn an_empty_half_fits_alone_and_leaves_its_neighbour_at_full_scale() {
    let options = CleanupOptions {
        dpi: 72.0,
        margins_mm: None,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 400.0,
        height_points: 500.0,
        width_px: 400,
        height_px: 500,
    };
    let leaf = |half, width, height, content_detected| GeometryOutput {
        options: options.clone(),
        width,
        content_detected,
        ..deferred_output(0, half, height, None)
    };
    let sizes = |right_has_content| {
        plan_canvas_placements(
            &[
                leaf(PageHalf::Left, 400, 500, true),
                leaf(PageHalf::Right, 500, 1_000, right_has_content),
            ],
            &canvas,
        )
        .iter()
        .map(|p| (p.content_width, p.content_height))
        .collect::<Vec<_>>()
    };
    assert_eq!(sizes(false), [(400, 500), (250, 500)]);
    assert_eq!(sizes(true), [(200, 250), (250, 500)]);
}

#[test]
fn fold_tail_with_pale_edge_glyph_is_never_trimmed() {
    let options = CleanupOptions {
        dpi: 150.0,
        margins_pixels: Some([0.0; 4]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 1_102.0 / 150.0 * 72.0,
        height_points: 1_626.0 / 150.0 * 72.0,
        width_px: 1_102,
        height_px: 1_626,
    };
    let paper = matched_output_paper_dimensions_for(
        2_261,
        1_573,
        OrthogonalRotation::None,
        crate::engine::render::PageHalf::Left,
    );
    let mut leaf = GrayImage::new(1_198, 64, 255);
    // Reviewer regression: a pale gray-246 glyph reaching the fold-side
    // edge is still writing, not disposable paper. No later white column
    // may be skipped over even though fitting requires horizontal trim.
    for y in 20..44 {
        leaf.set(1_197, y, 246);
    }
    let run = fold_side_near_paper_run_in_gray(&leaf, crate::engine::render::PageHalf::Left);
    let fit = canvas_fit_for(
        leaf.width(),
        leaf.height(),
        paper.0,
        paper.1,
        true,
        &options,
        &canvas,
    );
    let trim = fold_trim_for(
        leaf.width(),
        crate::engine::render::PageHalf::Left,
        run,
        fit,
    );

    assert_eq!(run, 0);
    assert_eq!(trim.total(), 0);
    assert!(fit.overflow_fit < 1.0);
}

#[test]
fn provably_white_fold_tail_restores_shared_fit_without_changing_leaf_scale() {
    let options = CleanupOptions {
        dpi: 150.0,
        margins_pixels: Some([0.0; 4]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 1_102.0 / 150.0 * 72.0,
        height_points: 1_626.0 / 150.0 * 72.0,
        width_px: 1_102,
        height_px: 1_626,
    };
    let paper = matched_output_paper_dimensions_for(
        2_261,
        1_573,
        OrthogonalRotation::None,
        crate::engine::render::PageHalf::Left,
    );
    let mut left_raster = GrayImage::new(1_198, 1_198, 0);
    for y in 0..left_raster.height() {
        for x in 1_118..left_raster.width() {
            left_raster.set(x, y, 255);
        }
    }
    let left_fit = canvas_fit_for(
        left_raster.width(),
        left_raster.height(),
        paper.0,
        paper.1,
        true,
        &options,
        &canvas,
    );
    let left_trim = fold_trim_for(
        left_raster.width(),
        crate::engine::render::PageHalf::Left,
        fold_side_near_paper_run_in_gray(&left_raster, crate::engine::render::PageHalf::Left),
        left_fit,
    );
    let shared_fit = canvas_fit_for(
        left_trim.effective_width(left_raster.width()),
        left_raster.height(),
        paper.0,
        paper.1,
        true,
        &options,
        &canvas,
    )
    .overflow_fit
    .min(canvas_fit_for(599, 599, paper.0, paper.1, true, &options, &canvas).overflow_fit);

    let left = plan_canvas_placement(
        CanvasPlacementRequest {
            width: 1_198,
            height: 1_198,
            paper_width: paper.0,
            paper_height: paper.1,
            content_detected: true,
            options: &options,
            half: crate::engine::render::PageHalf::Left,
            optical_content_bounds_x: None,
            shared_overflow_fit: Some(shared_fit),
            fold_trim: left_trim,
            outer_near_paper_runs: Default::default(),
            ink_anchor_x: None,
        },
        &canvas,
    );
    let right = plan_canvas_placement(
        CanvasPlacementRequest {
            width: 599,
            height: 599,
            paper_width: paper.0,
            paper_height: paper.1,
            content_detected: true,
            options: &options,
            half: crate::engine::render::PageHalf::Right,
            optical_content_bounds_x: None,
            shared_overflow_fit: Some(shared_fit),
            fold_trim: Default::default(),
            outer_near_paper_runs: Default::default(),
            ink_anchor_x: None,
        },
        &canvas,
    );

    assert_eq!(shared_fit, 1.0);
    assert!(left_trim.right > 0);
    assert!(!left.overflow);
    assert!(!right.overflow);
    let left_scale = left.content_width as f64 / 1_198.0;
    let right_scale = right.content_width as f64 / 599.0;
    assert!((left_scale - right_scale).abs() < 0.001);
    assert_eq!(left.fold_trim_right, left_trim.right);
    assert!(left.fold_clip_right > 0);
    assert_eq!(left.fold_clip_left, 0);
    assert!(left.materialization_source_offset_right > 0);
}

#[test]
fn matched_canvas_aligns_the_intrinsic_raster_inside_the_canvas() {
    let options = CleanupOptions {
        dpi: 360.0,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 700.0 / 360.0 * 72.0,
        height_points: 1_000.0 / 360.0 * 72.0,
        width_px: 700,
        height_px: 1_000,
    };

    let cropped = plan_canvas_placement_for(
        580,
        820,
        700.0,
        1_000.0,
        false,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    let uncropped = plan_canvas_placement_for(
        700,
        1_000,
        700.0,
        1_000.0,
        false,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );

    assert_eq!((cropped.left, cropped.top), (60, 0));
    assert_eq!((uncropped.left, uncropped.top), (0, 0));
    assert_eq!(cropped.content_width, 580);
    assert_eq!(cropped.content_height, 820);
}

#[test]
fn spread_vertical_alignment_pins_asymmetric_crop_headroom_to_one_anchor() {
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };
    let placement = |top| CanvasPlacement {
        content_width: 700,
        content_height: 700,
        left: 0,
        top,
        requested_margins: [0; 4],
        optical_content_centered: false,
        optical_content_fit_failed: false,
        optical_content_bounds_x: None,
        intrinsic_overflow_left: 0,
        intrinsic_overflow_right: 0,
        intrinsic_overflow_top: 0,
        fold_trim_left: 0,
        fold_trim_right: 0,
        fold_clip_left: 0,
        fold_clip_right: 0,
        materialization_left: 0,
        materialization_source_offset_left: 0,
        materialization_source_offset_right: 0,
        margins_reduced: false,
        margins_unavailable: false,
        overflow: false,
        ink_aligned: false,
        paper_scale: 1.0,
        undersized_paper: false,
    };
    let mut placements = vec![
        Some((placement(100), canvas)),
        Some((placement(100), canvas)),
    ];

    align_spread_vertical_placements(
        &mut placements,
        &[1_000, 1_000],
        &[Some(20.0), Some(120.0)],
        &[20, 120],
        &canvas,
    );

    let first = placements[0].as_ref().unwrap().0;
    let second = placements[1].as_ref().unwrap().0;
    let first_content_top = first.top as f64 + 20.0 * 0.7;
    let second_content_top = second.top as f64 + 120.0 * 0.7;
    assert_eq!(first.top, 170);
    assert_eq!(second.top, 100);
    assert!((first_content_top - second_content_top).abs() <= 0.5);
}

#[test]
fn deferred_spread_placement_uses_the_shared_vertical_content_anchor() {
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };
    let placement = |top| CanvasPlacement {
        content_width: 700,
        content_height: 700,
        left: 0,
        top,
        requested_margins: [0; 4],
        optical_content_centered: false,
        optical_content_fit_failed: false,
        optical_content_bounds_x: None,
        intrinsic_overflow_left: 0,
        intrinsic_overflow_right: 0,
        intrinsic_overflow_top: 0,
        fold_trim_left: 0,
        fold_trim_right: 0,
        fold_clip_left: 0,
        fold_clip_right: 0,
        materialization_left: 0,
        materialization_source_offset_left: 0,
        materialization_source_offset_right: 0,
        margins_reduced: false,
        margins_unavailable: false,
        overflow: false,
        ink_aligned: false,
        paper_scale: 1.0,
        undersized_paper: false,
    };
    let mut placements = vec![placement(100), placement(100)];
    let outputs = [
        deferred_output(7, PageHalf::Left, 1_000, Some(20.0)),
        deferred_output(7, PageHalf::Right, 1_000, Some(120.0)),
    ];

    align_deferred_spread_vertical_placements(
        &mut placements,
        &outputs,
        &HashMap::from([(7, 1.0)]),
        &canvas,
    );

    assert_eq!(placements[0].top, 170);
    assert_eq!(placements[1].top, 100);
    assert_eq!(placements[0].intrinsic_overflow_top, 0);
    assert_eq!(placements[1].intrinsic_overflow_top, 0);
}

#[test]
fn deferred_vertical_alignment_leaves_a_single_page_unchanged() {
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };
    let original = CanvasPlacement {
        content_width: 700,
        content_height: 700,
        left: 150,
        top: 125,
        requested_margins: [10, 20, 30, 40],
        optical_content_centered: false,
        optical_content_fit_failed: false,
        optical_content_bounds_x: None,
        intrinsic_overflow_left: 0,
        intrinsic_overflow_right: 0,
        intrinsic_overflow_top: 0,
        fold_trim_left: 0,
        fold_trim_right: 0,
        fold_clip_left: 0,
        fold_clip_right: 0,
        materialization_left: 150,
        materialization_source_offset_left: 0,
        materialization_source_offset_right: 0,
        margins_reduced: false,
        margins_unavailable: false,
        overflow: false,
        ink_aligned: false,
        paper_scale: 1.0,
        undersized_paper: false,
    };
    let mut placements = vec![original];
    let outputs = [deferred_output(3, PageHalf::Full, 1_000, Some(60.0))];

    align_deferred_spread_vertical_placements(
        &mut placements,
        &outputs,
        &HashMap::<usize, f64>::new(),
        &canvas,
    );

    assert_eq!(placements, [original]);
}

#[test]
fn matched_canvas_aligns_intrinsic_whitespace_with_the_raster() {
    let options = CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };

    // The intrinsic raster carries 50 px of synthetic paper to its left.
    // Placement aligns that raster as one unit; source-space crop origins
    // remain mapping metadata and cannot move the raster on the canvas.
    let placement = plan_canvas_placement_for(
        850,
        1_000,
        800.0,
        1_000.0,
        false,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert_eq!(placement.left, 75);

    let mut intrinsic = GrayImage::new(850, 1_000, 255);
    intrinsic.set(50, 100, 0);
    let composed = place_on_white_canvas(
        &intrinsic,
        canvas.width_px,
        canvas.height_px,
        placement.left,
        placement.top,
    );
    assert_eq!(composed.get(100, 100), 255);
    assert_eq!(composed.get(125, 100), 0);
}

#[test]
fn matched_canvas_centers_transformed_optical_ink_not_intrinsic_raster() {
    let options = CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };
    let mut binary = BinaryImage::new(580, 820);
    binary.set(100, 100, true);
    binary.set(120, 100, true);
    let optical_raster = CleanupRaster::Bilevel(binary);
    let optical_bounds = optical_content_bounds_x(&optical_raster);
    assert_eq!(optical_bounds, Some((100.0, 121.0)));
    let optical_center = optical_content_center_x(&optical_raster);
    assert_eq!(optical_center, Some(110.5));

    let placement = plan_canvas_placement_for_with_optical_center(
        580,
        820,
        700.0,
        1_000.0,
        false,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
        optical_bounds,
    );

    assert_eq!(placement.left, 390);
    let scaled_center = optical_center.unwrap() * placement.content_width as f64 / 580.0;
    let placed_center = placement.left as f64 + scaled_center;
    assert!((placed_center - 500.0).abs() <= 0.5);
}

#[test]
fn optical_bounds_ignore_a_sparse_corner_folio() {
    let mut binary = BinaryImage::new(400, 240);
    for y in 90..150 {
        for x in 100..300 {
            binary.set(x, y, true);
        }
    }
    binary.set(4, 4, true);
    let bounds = optical_binary_bounds_x(&binary).expect("title ink");
    assert!(bounds.0 >= 100.0);
    assert!(bounds.1 <= 300.0);

    let options = CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 480.0,
        height_points: 288.0,
        width_px: 480,
        height_px: 288,
    };
    let placement = plan_canvas_placement_for_with_optical_center(
        400,
        240,
        400.0,
        240.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
        Some(bounds),
    );
    let scale = placement.content_width as f64 / 400.0;
    let center = placement.left as f64 + (bounds.0 + bounds.1) * 0.5 * scale;
    assert!((center - canvas.width_px as f64 / 2.0).abs() <= 0.5);
}

#[test]
fn optical_placement_boundary_handles_empty_and_full_bleed_pages() {
    let options = CleanupOptions {
        dpi: 100.0,
        margins_pixels: Some([20.0; 4]),
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 480.0,
        height_points: 288.0,
        width_px: 480,
        height_px: 288,
    };
    let empty = BinaryImage::new(400, 240);
    let empty_placement = plan_canvas_placement_for_with_optical_center(
        400,
        240,
        400.0,
        240.0,
        false,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
        optical_binary_bounds_x(&empty),
    );
    assert!(!empty_placement.optical_content_centered);
    assert_eq!(empty_placement.optical_content_bounds_x, None);

    let full_bleed = plan_canvas_placement_for_with_optical_center(
        400,
        240,
        400.0,
        240.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
        Some((0.0, 400.0)),
    );
    let scale = full_bleed.content_width as f64 / 400.0;
    assert!(
        full_bleed.left as f64 + 400.0 * scale
            <= canvas.width_px as f64 - options.margins_pixels.unwrap()[2] + 0.5
    );
    assert_eq!(full_bleed.intrinsic_overflow_right, 0);
}

#[test]
fn matched_canvas_centers_optical_box_when_white_raster_tail_overhangs() {
    let options = CleanupOptions {
        dpi: 299.0,
        margins_mm: None,
        margins_pixels: Some([59.0; 4]),
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 2_196.0 / 299.0 * 72.0,
        height_points: 3_241.0 / 299.0 * 72.0,
        width_px: 2_196,
        height_px: 3_241,
    };
    let optical_bounds = Some((10.0, 1_811.0));
    let placement = plan_canvas_placement_for_with_optical_center(
        2_038,
        2_940,
        2_196.0,
        3_241.0,
        true,
        &options,
        crate::engine::render::PageHalf::Left,
        &canvas,
        optical_bounds,
    );

    // The white tail may not push the payload past the canvas: the raster
    // slides back inside, and the ink center drifts from ideal by at most
    // the tail width it displaced.
    assert!(placement.left + placement.content_width <= canvas.width_px);
    assert_eq!(placement.left, canvas.width_px - placement.content_width);
    assert_eq!(placement.intrinsic_overflow_right, 0);
    let scaled_center = 910.5 * placement.content_width as f64 / 2_038.0;
    let drift = (placement.left as f64 + scaled_center - 1_098.0).abs();
    assert!(
        drift <= 30.0,
        "center drift {drift} exceeds the displaced tail"
    );
}

#[test]
fn sparse_left_title_leaf_centers_visible_stencil_with_proven_outer_overhang() {
    let options = CleanupOptions {
        dpi: 299.0,
        margins_mm: None,
        margins_pixels: Some([59.0; 4]),
        page_alignment: crate::PageAlignment::TopCenter,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 2_196.0 / 299.0 * 72.0,
        height_points: 3_241.0 / 299.0 * 72.0,
        width_px: 2_196,
        height_px: 3_241,
    };
    let left = plan_canvas_placement(
        CanvasPlacementRequest {
            width: 2_298,
            height: 2_810,
            paper_width: 2_196.0,
            paper_height: 3_136.0,
            content_detected: true,
            options: &options,
            half: crate::engine::render::PageHalf::Left,
            optical_content_bounds_x: Some((336.0, 2_002.0)),
            shared_overflow_fit: Some(1.0),
            fold_trim: FoldSideTrim {
                left: 0,
                right: 219,
            },
            outer_near_paper_runs: NearPaperEdgeRuns {
                left: 300,
                right: 0,
            },
            ink_anchor_x: None,
        },
        &canvas,
    );
    let right = plan_canvas_placement(
        CanvasPlacementRequest {
            width: 1_605,
            height: 3_098,
            paper_width: 2_196.0,
            paper_height: 3_136.0,
            content_detected: true,
            options: &options,
            half: crate::engine::render::PageHalf::Right,
            optical_content_bounds_x: Some((175.0, 1_301.0)),
            shared_overflow_fit: Some(1.0),
            fold_trim: FoldSideTrim::default(),
            outer_near_paper_runs: NearPaperEdgeRuns::default(),
            ink_anchor_x: None,
        },
        &canvas,
    );

    assert_eq!(left.intrinsic_overflow_left, 71);
    assert_eq!(left.intrinsic_overflow_right, 31);
    assert_eq!(left.materialization_source_offset_left, 71);
    assert_eq!(left.materialization_source_offset_right, 219);
    let left_optical_center = -71.0 + (336.0 + 2_002.0) * 0.5;
    assert_eq!(left_optical_center, canvas.width_px as f64 * 0.5);
    // The balanced facing leaf is pinned to its pre-fix placement.
    assert_eq!(right.left, 360);
    assert_eq!(right.intrinsic_overflow_left, 0);
    assert_eq!(right.intrinsic_overflow_right, 0);
}

#[test]
fn a_measured_optical_box_is_published_without_moving_the_placement() {
    let options = CleanupOptions {
        dpi: 100.0,
        margins_mm: None,
        margins_pixels: Some([20.0; 4]),
        page_alignment: crate::PageAlignment::TopCenter,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 480.0,
        height_points: 288.0,
        width_px: 480,
        height_px: 288,
    };
    // Ink that sits well left of the middle of its retained raster: the
    // condition that used to pull the whole leaf sideways.
    let optical_content_bounds_x = Some((10.0, 200.0));
    let output = GeometryOutput {
        options: options.clone(),
        source_page_index: 0,
        half: crate::engine::render::PageHalf::Full,
        width: 400,
        height: 240,
        paper_width: 400.0,
        paper_height: 240.0,
        content_detected: true,
        spread_content_top: None,
        top_paper_rows: 0,
        optical_content_bounds_x,
        fold_side_near_paper_run: 0,
        outer_near_paper_edge_runs: NearPaperEdgeRuns::default(),
        ink_anchor_x: None,
        has_size_voting_surplus: false,
    };

    let placed = plan_canvas_placement_with_shared_fit(&output, &canvas, None, None);
    let geometric = plan_canvas_placement_for(
        output.width,
        output.height,
        output.paper_width,
        output.paper_height,
        output.content_detected,
        &options,
        output.half,
        &canvas,
    );

    // One physical placement policy: the retained content rectangle is
    // aligned inside the requested margin box, and a measurement only this
    // raster can make does not move it away from where the lossless
    // assembler and the preview fitter place the same page.
    assert_eq!(
        placed,
        CanvasPlacement {
            optical_content_bounds_x,
            ..geometric
        }
    );
    assert!(!placed.optical_content_centered);
    assert_eq!(placed.intrinsic_overflow_left, 0);
    assert_eq!(placed.intrinsic_overflow_right, 0);
    // The measurement itself is still published for this output.
    assert_eq!(placed.optical_content_bounds_x, optical_content_bounds_x);
}

#[test]
fn deferred_sparse_leaf_uses_carried_optical_bounds_and_outer_edge_proof() {
    let options = CleanupOptions {
        dpi: 299.0,
        margins_mm: None,
        margins_pixels: Some([59.0; 4]),
        page_alignment: crate::PageAlignment::TopCenter,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 2_196.0 / 299.0 * 72.0,
        height_points: 3_241.0 / 299.0 * 72.0,
        width_px: 2_196,
        height_px: 3_241,
    };
    let output = GeometryOutput {
        options: options.clone(),
        source_page_index: 0,
        half: crate::engine::render::PageHalf::Left,
        width: 2_298,
        height: 2_810,
        paper_width: 2_196.0,
        paper_height: 3_136.0,
        content_detected: true,
        spread_content_top: None,
        top_paper_rows: 0,
        optical_content_bounds_x: Some((336.0, 2_002.0)),
        fold_side_near_paper_run: 219,
        outer_near_paper_edge_runs: NearPaperEdgeRuns {
            left: 300,
            right: 0,
        },
        ink_anchor_x: None,
        has_size_voting_surplus: false,
    };
    let shared_plan = SharedSpreadOverflowPlan {
        shared_fit: 1.0,
        trims: vec![FoldSideTrim {
            left: 0,
            right: 219,
        }],
    };

    let deferred = plan_canvas_placement_with_shared_fit(
        &output,
        &canvas,
        Some(&shared_plan),
        Some(shared_plan.trims[0]),
    );
    let in_memory = plan_canvas_placement(
        CanvasPlacementRequest {
            width: output.width,
            height: output.height,
            paper_width: output.paper_width,
            paper_height: output.paper_height,
            content_detected: output.content_detected,
            options: &options,
            half: output.half,
            optical_content_bounds_x: PLACEMENT_CENTERING_BOUNDS_X,
            shared_overflow_fit: Some(shared_plan.shared_fit),
            fold_trim: shared_plan.trims[0],
            outer_near_paper_runs: output.outer_near_paper_edge_runs,
            ink_anchor_x: None,
        },
        &canvas,
    );

    assert_eq!(
        deferred,
        CanvasPlacement {
            optical_content_bounds_x: output.optical_content_bounds_x,
            ..in_memory
        }
    );
    // The carried ownership box is still published for this leaf even
    // though it no longer moves it.
    assert_eq!(deferred.optical_content_bounds_x, Some((336.0, 2_002.0)));
    // The retained raster is aligned inside the requested margin box. Its
    // fold-side tail is still conserved rather than clipped away, so the
    // overhang the materializer has to account for is reported and the
    // published origin stays inside the canvas.
    assert_eq!(deferred.left, 59);
    assert_eq!(deferred.intrinsic_overflow_left, 0);
    assert_eq!(deferred.intrinsic_overflow_right, 161);
    assert_eq!(deferred.materialization_source_offset_right, 219);
}

#[test]
fn outer_edge_glyph_blocks_optical_overhang() {
    let options = CleanupOptions {
        dpi: 100.0,
        margins_mm: None,
        margins_pixels: Some([0.0; 4]),
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 360.0,
        width_px: 1_000,
        height_px: 500,
    };
    let mut leaf = GrayImage::new(1_000, 500, 255);
    leaf.set(0, 250, 0);
    let outer_run = edge_near_paper_run_in_gray(&leaf, HorizontalEdge::Left);
    let placement = plan_canvas_placement(
        CanvasPlacementRequest {
            width: 1_000,
            height: 500,
            paper_width: 1_000.0,
            paper_height: 500.0,
            content_detected: true,
            options: &options,
            half: crate::engine::render::PageHalf::Full,
            optical_content_bounds_x: Some((300.0, 950.0)),
            shared_overflow_fit: None,
            fold_trim: FoldSideTrim::default(),
            outer_near_paper_runs: NearPaperEdgeRuns {
                left: outer_run,
                right: 0,
            },
            ink_anchor_x: None,
        },
        &canvas,
    );

    assert_eq!(outer_run, 0);
    assert_eq!(placement.left, 0);
    assert_eq!(placement.intrinsic_overflow_left, 0);
    assert_eq!(placement.intrinsic_overflow_right, 0);
}

#[test]
fn matched_canvas_records_and_clips_a_white_left_raster_tail() {
    let options = CleanupOptions {
        dpi: 100.0,
        margins_mm: None,
        margins_pixels: Some([0.0; 4]),
        page_alignment: crate::PageAlignment::Center,
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 360.0,
        width_px: 1_000,
        height_px: 500,
    };
    let placement = plan_canvas_placement_for_with_optical_center(
        1_000,
        500,
        1_000.0,
        500.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
        Some((300.0, 950.0)),
    );

    // A full-width raster cannot shift at all: it stays at the origin
    // with no overhang, and every source pixel keeps its coordinate.
    assert_eq!(placement.left, 0);
    assert_eq!(placement.intrinsic_overflow_left, 0);
    assert_eq!(placement.intrinsic_overflow_right, 0);

    let mut source = GrayImage::new(1_000, 500, 255);
    source.set(625, 250, 0);
    let materialized = place_on_white_canvas_with_source_offset(
        &source,
        canvas.width_px,
        canvas.height_px,
        placement.left,
        placement.top,
        placement.intrinsic_overflow_left,
    );
    assert_eq!(materialized.get(625, 250), 0);
}

#[test]
fn matched_gray_primary_with_intrinsic_margins_is_materialized_on_canvas() {
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 600.0,
        width_px: 12,
        height_px: 10,
    };
    let placement = CanvasPlacement {
        content_width: 6,
        content_height: 4,
        left: 3,
        top: 2,
        requested_margins: [0; 4],
        optical_content_centered: false,
        optical_content_fit_failed: false,
        optical_content_bounds_x: None,
        intrinsic_overflow_left: 0,
        intrinsic_overflow_right: 0,
        intrinsic_overflow_top: 0,
        fold_trim_left: 0,
        fold_trim_right: 0,
        fold_clip_left: 0,
        fold_clip_right: 0,
        materialization_left: 3,
        materialization_source_offset_left: 0,
        materialization_source_offset_right: 0,
        margins_reduced: false,
        margins_unavailable: false,
        overflow: false,
        ink_aligned: false,
        paper_scale: 1.0,
        undersized_paper: false,
    };
    let source = GrayImage::new(10, 8, 0);
    let materialized = materialize_gray_primary_on_canvas(&source, placement, &canvas);

    assert_eq!((materialized.width(), materialized.height()), (12, 10));
    assert_eq!(materialized.get(2, 2), 255);
    assert_eq!(materialized.get(3, 2), 0);
    assert_eq!(materialized.get(8, 5), 0);
    assert_eq!(materialized.get(9, 2), 255);
}

#[test]
fn matched_canvas_keeps_requested_margins_on_the_final_grid() {
    let options = CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::Center,
        margins_pixels: Some([20.0; 4]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    };

    let placement = plan_canvas_placement_for(
        1_000,
        1_000,
        1_000.0,
        1_000.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );

    assert_eq!(placement.requested_margins, [20; 4]);
    assert_eq!((placement.left, placement.top), (20, 20));
    assert_eq!(
        (placement.content_width, placement.content_height),
        (960, 960)
    );
    let intrinsic = GrayImage::new(1_000, 1_000, 0);
    let composed = place_on_white_canvas(
        &intrinsic.resample_to_dimensions(placement.content_width, placement.content_height),
        canvas.width_px,
        canvas.height_px,
        placement.left,
        placement.top,
    );
    assert_eq!(composed.get(19, 20), 255);
    assert_eq!(composed.get(20, 20), 0);
    assert_eq!(composed.get(979, 979), 0);
    assert_eq!(composed.get(980, 979), 255);
}

#[test]
fn matched_canvas_converts_millimeter_margins_on_the_final_grid() {
    let options = CleanupOptions {
        dpi: 360.0,
        page_alignment: crate::PageAlignment::Center,
        margins_mm: Some(crate::MarginsMm {
            left_mm: 5.0,
            top_mm: 5.0,
            right_mm: 5.0,
            bottom_mm: 5.0,
        }),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 200.0,
        height_points: 200.0,
        width_px: 1_000,
        height_px: 1_000,
    };

    let placement = plan_canvas_placement_for(
        1_000,
        1_000,
        1_000.0,
        1_000.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );

    // 5 mm at 360 DPI is 70.866 px: reserve the nearest final-grid
    // pixel. Alignment/cropping may leave a larger band, never a smaller
    // one.
    assert_eq!(placement.requested_margins, [71; 4]);
    assert_eq!((placement.left, placement.top), (71, 71));
    assert_eq!(
        (placement.content_width, placement.content_height),
        (858, 858)
    );
    let intrinsic = GrayImage::new(1_000, 1_000, 0);
    let composed = place_on_white_canvas(
        &intrinsic.resample_to_dimensions(placement.content_width, placement.content_height),
        canvas.width_px,
        canvas.height_px,
        placement.left,
        placement.top,
    );
    assert_eq!(composed.get(70, 71), 255);
    assert_eq!(composed.get(71, 71), 0);
    assert_eq!(composed.get(928, 928), 0);
    assert_eq!(composed.get(929, 928), 255);
}

#[test]
fn matched_canvas_honors_every_alignment_inside_asymmetric_margins() {
    let canvas = DocumentCanvas {
        width_points: 144.0,
        height_points: 129.6,
        width_px: 200,
        height_px: 180,
    };
    let cases = [
        (crate::PageAlignment::TopLeft, (11, 13)),
        (crate::PageAlignment::TopCenter, (67, 13)),
        (crate::PageAlignment::TopRight, (123, 13)),
        (crate::PageAlignment::CenterLeft, (11, 67)),
        (crate::PageAlignment::Center, (67, 67)),
        (crate::PageAlignment::CenterRight, (123, 67)),
        (crate::PageAlignment::BottomLeft, (11, 121)),
        (crate::PageAlignment::BottomCenter, (67, 121)),
        (crate::PageAlignment::BottomRight, (123, 121)),
    ];

    for (page_alignment, expected) in cases {
        let options = CleanupOptions {
            dpi: 100.0,
            page_alignment,
            margins_pixels: Some([11.0, 13.0, 17.0, 19.0]),
            ..CleanupOptions::default()
        };
        let placement = plan_canvas_placement_for(
            60,
            40,
            200.0,
            180.0,
            true,
            &options,
            crate::engine::render::PageHalf::Full,
            &canvas,
        );

        assert_eq!(placement.requested_margins, [11, 13, 17, 19]);
        assert_eq!(
            (placement.content_width, placement.content_height),
            (60, 40)
        );
        assert_eq!((placement.left, placement.top), expected);
    }
}

#[test]
fn matched_canvas_keeps_bottom_right_alignment_when_margins_are_reduced() {
    let options = CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::BottomRight,
        margins_pixels: Some([8.0, 9.0, 4.0, 3.0]),
        ..CleanupOptions::default()
    };
    let canvas = DocumentCanvas {
        width_points: 7.2,
        height_points: 5.76,
        width_px: 10,
        height_px: 8,
    };

    let placement = plan_canvas_placement_for(
        4,
        4,
        10.0,
        8.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );

    assert!(placement.margins_reduced);
    assert_eq!(placement.requested_margins, [6, 5, 3, 2]);
    assert_eq!((placement.content_width, placement.content_height), (1, 1));
    assert_eq!((placement.left, placement.top), (6, 5));
}

fn ink_anchor_canvas() -> DocumentCanvas {
    DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    }
}

fn ink_anchor_options(anchor: Option<crate::PlacementAnchor>) -> CleanupOptions {
    CleanupOptions {
        dpi: 100.0,
        page_alignment: crate::PageAlignment::Ink,
        margins_pixels: Some([20.0; 4]),
        placement_anchors: crate::PlacementAnchors {
            full: anchor,
            ..crate::PlacementAnchors::default()
        },
        ..CleanupOptions::default()
    }
}

fn ink_anchored_placement(
    anchor: Option<crate::PlacementAnchor>,
    height: usize,
    optical_content_bounds_x: Option<(f64, f64)>,
) -> CanvasPlacement {
    let canvas = ink_anchor_canvas();
    plan_canvas_placement_for_with_optical_center(
        600,
        height,
        1_000.0,
        1_000.0,
        true,
        &ink_anchor_options(anchor),
        crate::engine::render::PageHalf::Full,
        &canvas,
        optical_content_bounds_x,
    )
}

#[test]
fn ink_anchor_places_the_leaf_vertically_where_its_source_ink_sat() {
    let anchored = |y_normalized| {
        ink_anchored_placement(
            Some(crate::PlacementAnchor::vertical(y_normalized)),
            400,
            None,
        )
    };

    // Margins bound the inner box to 960 px; the anchor is a fraction of
    // that box, measured from its top edge.
    assert_eq!(anchored(0.0).top, 20);
    assert_eq!(anchored(0.5).top, 500);
    assert_eq!(anchored(1.0).top, 580);

    // A page whose content is too tall to start where its ink sat keeps
    // the requested bottom margin instead of overhanging it.
    let tall = ink_anchored_placement(Some(crate::PlacementAnchor::vertical(0.9)), 800, None);
    assert_eq!(tall.content_height, 800);
    assert_eq!(tall.top, 180);
    assert_eq!(tall.top + tall.content_height, 980);
}

#[test]
fn ink_anchor_leaves_the_horizontal_placement_to_top_center() {
    let placed = |page_alignment, optical| {
        let canvas = ink_anchor_canvas();
        let placement = plan_canvas_placement_for_with_optical_center(
            600,
            400,
            1_000.0,
            1_000.0,
            true,
            &CleanupOptions {
                page_alignment,
                ..ink_anchor_options(Some(crate::PlacementAnchor::vertical(0.3)))
            },
            crate::engine::render::PageHalf::Full,
            &canvas,
            optical,
        );
        (
            placement.left,
            placement.content_width,
            placement.optical_content_centered,
            placement.optical_content_fit_failed,
        )
    };

    // Ink only moves content vertically. Whatever the ink's horizontal
    // position was on the source, the raster is centred like top-center —
    // and so is the optical ink box when native measured one — because a
    // page's horizontal answer is not something a scanner's gutter offset
    // should be allowed to keep.
    for optical in [None, Some((100.0, 200.0)), Some((0.0, 80.0))] {
        assert_eq!(
            placed(crate::PageAlignment::Ink, optical),
            placed(crate::PageAlignment::TopCenter, optical),
            "{optical:?}"
        );
    }
    let anchored = ink_anchored_placement(Some(crate::PlacementAnchor::vertical(0.3)), 400, None);
    assert_eq!(anchored.left + anchored.content_width / 2, 500);
    assert_eq!(anchored.top, 308);
}

#[test]
fn ink_alignment_without_an_anchor_places_exactly_like_top_center() {
    let canvas = ink_anchor_canvas();
    let placed = |page_alignment| {
        let options = CleanupOptions {
            page_alignment,
            ..ink_anchor_options(None)
        };
        let placement = plan_canvas_placement_for(
            600,
            400,
            1_000.0,
            1_000.0,
            true,
            &options,
            crate::engine::render::PageHalf::Full,
            &canvas,
        );
        (
            placement.left,
            placement.top,
            placement.content_width,
            placement.content_height,
            placement.ink_aligned,
        )
    };

    assert_eq!(
        placed(crate::PageAlignment::Ink),
        placed(crate::PageAlignment::TopCenter)
    );
}

#[test]
fn manual_placement_override_outranks_the_ink_anchor() {
    let canvas = ink_anchor_canvas();
    let options = CleanupOptions {
        placement_overrides: crate::PlacementOverrides {
            full: Some(crate::PageAlignment::BottomRight),
            ..crate::PlacementOverrides::default()
        },
        ..ink_anchor_options(Some(crate::PlacementAnchor::vertical(0.1)))
    };

    let placement = plan_canvas_placement_for(
        600,
        400,
        1_000.0,
        1_000.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );

    assert!(!placement.ink_aligned);
    assert_eq!((placement.left, placement.top), (380, 580));
}

#[test]
fn ink_anchored_spread_keeps_the_document_wide_vertical_answer() {
    let canvas = ink_anchor_canvas();
    let leaf = |y_normalized| {
        ink_anchored_placement(
            Some(crate::PlacementAnchor::vertical(y_normalized)),
            400,
            None,
        )
    };
    let first = leaf(0.1);
    let second = leaf(0.3);
    assert_eq!((first.top, second.top), (116, 308));

    let mut placements = vec![Some((first, canvas)), Some((second, canvas))];
    align_spread_vertical_placements(
        &mut placements,
        &[400, 400],
        &[Some(20.0), Some(120.0)],
        &[20, 120],
        &canvas,
    );
    assert_eq!(placements[0].unwrap().0, first);
    assert_eq!(placements[1].unwrap().0, second);

    let mut deferred = vec![first, second];
    align_deferred_spread_vertical_placements(
        &mut deferred,
        &[
            deferred_output(4, PageHalf::Left, 400, Some(20.0)),
            deferred_output(4, PageHalf::Right, 400, Some(120.0)),
        ],
        &HashMap::from([(4, 1.0)]),
        &canvas,
    );
    assert_eq!(deferred, [first, second]);

    // The same pair without ink alignment is still equalized, so the
    // no-op above is the Ink contract and not an inert call.
    let unanchored = |top| CanvasPlacement {
        ink_aligned: false,
        top,
        ..first
    };
    let mut equalized = vec![
        Some((unanchored(first.top), canvas)),
        Some((unanchored(second.top), canvas)),
    ];
    align_spread_vertical_placements(
        &mut equalized,
        &[400, 400],
        &[Some(20.0), Some(120.0)],
        &[20, 120],
        &canvas,
    );
    assert_ne!(equalized[0].unwrap().0.top, first.top);
}

/// A 60 x 100 leaf whose text block starts at `content_top`.
fn headroom_leaf(content_top: usize) -> GrayImage {
    let mut leaf = GrayImage::new(60, 100, 255);
    for y in content_top..90 {
        for x in 10..50 {
            leaf.set(x, y, 0);
        }
    }
    leaf
}

fn gray_leaf_planes<'a>(
    image: &'a GrayImage,
    half: PageHalf,
    picture_mask: Option<&'a BinaryImage>,
    tone_preservation_alpha: Option<&'a GrayImage>,
) -> GeometryPlaneView<'a> {
    GeometryPlaneView {
        image: GeometryRasterView::Gray(image),
        color_image: None,
        picture_mask,
        tone_preservation_alpha,
        mixed_layers: None,
        output_mode: OutputMode::Grayscale,
        half,
        fallback_content_top: None,
    }
}

/// Aligns a facing pair of 100-row leaves on a 100-row canvas, where the
/// leaves can share a content anchor only by trimming rows above one.
fn align_full_height_pair(
    left: &GeometryPlaneView<'_>,
    right: &GeometryPlaneView<'_>,
) -> (DocumentCanvas, [CanvasPlacement; 2]) {
    let canvas = DocumentCanvas {
        width_points: 60.0,
        height_points: 100.0,
        width_px: 60,
        height_px: 100,
    };
    let placement = CanvasPlacement {
        content_width: 60,
        content_height: 100,
        ..warning_event_placement()
    };
    let mut placements = vec![Some((placement, canvas)), Some((placement, canvas))];
    align_spread_vertical_placements(
        &mut placements,
        &[100, 100],
        &[spread_content_top(left), spread_content_top(right)],
        &[top_paper_rows(left), top_paper_rows(right)],
        &canvas,
    );
    (canvas, [placements[0].unwrap().0, placements[1].unwrap().0])
}

fn first_dark_row(image: &GrayImage) -> Option<usize> {
    (0..image.height()).find(|&y| (0..image.width()).any(|x| image.get(x, y) < 128))
}

#[test]
fn spread_anchor_still_trims_headroom_that_is_paper_in_every_plane() {
    let left = headroom_leaf(2);
    let right = headroom_leaf(20);
    let (canvas, placements) = align_full_height_pair(
        &gray_leaf_planes(&left, PageHalf::Left, None, None),
        &gray_leaf_planes(&right, PageHalf::Right, None, None),
    );

    assert_eq!(
        placements.map(|placement| (placement.top, placement.intrinsic_overflow_top)),
        [(0, 0), (0, 18)]
    );
    for (leaf, placement) in [&left, &right].into_iter().zip(placements) {
        let placed = materialize_gray_primary_on_canvas(leaf, placement, &canvas);
        assert_eq!(first_dark_row(&placed), Some(2));
    }
}

#[test]
fn spread_anchor_keeps_a_mark_inside_the_headroom_it_trims() {
    let left = headroom_leaf(2);
    // Two pixels are below the three a row needs to count as the content
    // top, so the anchor still sits at row 20 and the mark is above it.
    let mut right = headroom_leaf(20);
    right.set(30, 10, 0);
    right.set(31, 10, 0);
    let (canvas, placements) = align_full_height_pair(
        &gray_leaf_planes(&left, PageHalf::Left, None, None),
        &gray_leaf_planes(&right, PageHalf::Right, None, None),
    );

    let trimmed = placements[1].intrinsic_overflow_top;
    assert!(trimmed < 10, "trimmed {trimmed} rows through the mark");
    let placed = materialize_gray_primary_on_canvas(&right, placements[1], &canvas);
    assert_eq!(placed.get(30, 10 - trimmed), 0);
    assert_eq!(placed.get(31, 10 - trimmed), 0);
}

#[test]
fn spread_anchor_does_not_trim_marks_on_a_mostly_dark_leaf() {
    let left = headroom_leaf(2);
    // More than 75% of the right leaf is solid black, so paper_reference is
    // 0; a two-pixel mark at row 10 sits above the row-20 content anchor
    // and must not be mistaken for blank paper.
    let mut right = GrayImage::new(60, 100, 255);
    for y in 20..100 {
        for x in 0..60 {
            right.set(x, y, 0);
        }
    }
    right.set(30, 10, 0);
    right.set(31, 10, 0);
    let right_planes = gray_leaf_planes(&right, PageHalf::Right, None, None);
    assert_eq!(top_paper_rows(&right_planes), 0);

    let (canvas, placements) = align_full_height_pair(
        &gray_leaf_planes(&left, PageHalf::Left, None, None),
        &right_planes,
    );

    assert_eq!(placements[1].intrinsic_overflow_top, 0);
    let placed = materialize_gray_primary_on_canvas(&right, placements[1], &canvas);
    assert_eq!(placed.get(30, 10), 0);
    assert_eq!(placed.get(31, 10), 0);
}

#[test]
fn spread_anchor_stops_at_a_picture_mask_row() {
    let left = headroom_leaf(2);
    let right = headroom_leaf(20);
    let mut picture_mask = BinaryImage::new(60, 100);
    picture_mask.set(30, 5, true);
    let (canvas, placements) = align_full_height_pair(
        &gray_leaf_planes(&left, PageHalf::Left, None, None),
        &gray_leaf_planes(&right, PageHalf::Right, Some(&picture_mask), None),
    );

    let trimmed = placements[1].intrinsic_overflow_top;
    assert!(trimmed <= 5, "trimmed {trimmed} rows through the mask");
    let placed = compose_picture_mask(Some(picture_mask), placements[1], &canvas).unwrap();
    assert!(placed.get(30, 5 - trimmed));
}

#[test]
fn spread_anchor_stops_at_a_tone_preservation_row() {
    let left = headroom_leaf(2);
    let right = headroom_leaf(20);
    let mut tone_alpha = GrayImage::new(60, 100, 0);
    for x in 0..60 {
        tone_alpha.set(x, 7, 128);
    }
    let (canvas, placements) = align_full_height_pair(
        &gray_leaf_planes(&left, PageHalf::Left, None, None),
        &gray_leaf_planes(&right, PageHalf::Right, None, Some(&tone_alpha)),
    );

    let trimmed = placements[1].intrinsic_overflow_top;
    assert!(
        trimmed <= 7,
        "trimmed {trimmed} rows through the tone plane"
    );
    let placed = compose_tone_preservation_alpha(Some(tone_alpha), placements[1], &canvas).unwrap();
    assert_eq!(placed.get(30, 7 - trimmed), 128);
}

fn warning_event_canvas() -> DocumentCanvas {
    DocumentCanvas {
        width_points: 720.0,
        height_points: 720.0,
        width_px: 1_000,
        height_px: 1_000,
    }
}

fn warning_event_placement() -> CanvasPlacement {
    CanvasPlacement {
        content_width: 700,
        content_height: 700,
        left: 0,
        top: 0,
        requested_margins: [0; 4],
        optical_content_centered: false,
        optical_content_fit_failed: false,
        optical_content_bounds_x: None,
        intrinsic_overflow_left: 0,
        intrinsic_overflow_right: 0,
        intrinsic_overflow_top: 0,
        fold_trim_left: 0,
        fold_trim_right: 0,
        fold_clip_left: 0,
        fold_clip_right: 0,
        materialization_left: 0,
        materialization_source_offset_left: 0,
        materialization_source_offset_right: 0,
        margins_reduced: false,
        margins_unavailable: false,
        overflow: false,
        ink_aligned: false,
        paper_scale: 1.0,
        undersized_paper: false,
    }
}

#[test]
fn placement_without_conditions_reports_no_warning_events() {
    assert_eq!(
        canvas_placement_warning_events(warning_event_placement(), &warning_event_canvas(), true),
        Vec::new()
    );
}

#[test]
fn fitted_placement_reports_the_margin_box_it_was_fitted_into() {
    let placement = CanvasPlacement {
        overflow: true,
        content_width: 600,
        content_height: 500,
        requested_margins: [24, 24, 24, 24],
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasContentFitted {
            content_width: 600.0,
            content_height: 500.0,
            inner_width: 952.0,
            inner_height: 952.0,
            document_canvas_width: Some(1_000.0),
            document_canvas_height: Some(1_000.0),
        }]
    );
}

#[test]
fn intrinsic_overflow_reports_both_sides_it_extends_past() {
    let placement = CanvasPlacement {
        intrinsic_overflow_left: 7,
        intrinsic_overflow_right: 3,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasIntrinsicOverflow {
            left_px: 7,
            right_px: 3,
        }]
    );
}

#[test]
fn spread_headroom_trim_reports_the_rows_above_the_shared_anchor() {
    let placement = CanvasPlacement {
        intrinsic_overflow_top: 12,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasSpreadHeadroomTrimmed { top_px: 12 }]
    );
}

#[test]
fn fold_side_trim_reports_the_columns_each_leaf_lost() {
    let placement = CanvasPlacement {
        fold_trim_left: 5,
        fold_trim_right: 9,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasFoldColumnsDiscarded {
            left_columns: 5,
            right_columns: 9,
        }]
    );
}

#[test]
fn optical_centering_fallback_is_reported_only_with_detected_content() {
    let placement = CanvasPlacement {
        optical_content_fit_failed: true,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasOpticalCenteringFallback]
    );
    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), false),
        Vec::new()
    );
}

#[test]
fn reduced_and_unavailable_margins_report_their_own_codes() {
    let placement = CanvasPlacement {
        margins_reduced: true,
        margins_unavailable: true,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![
            CanvasWarning::MatchedCanvasMarginsReduced,
            CanvasWarning::MatchedCanvasMarginsUnavailable,
        ]
    );
}

#[test]
fn undersized_paper_reports_the_scale_it_was_placed_at() {
    let placement = CanvasPlacement {
        undersized_paper: true,
        paper_scale: 0.5,
        ..warning_event_placement()
    };

    assert_eq!(
        canvas_placement_warning_events(placement, &warning_event_canvas(), true),
        vec![CanvasWarning::MatchedCanvasPaperDownscaled {
            paper_scale: 0.5,
            document_canvas_width: 1_000.0,
            document_canvas_height: 1_000.0,
            paper_width: None,
            paper_height: None,
        }]
    );
}

#[test]
fn plain_geometry_planes_drive_ownership_and_mask_composition() {
    let canvas = warning_event_canvas();
    let placement = warning_event_placement();
    let mut mask = BinaryImage::new(8, 6);
    mask.set(2, 3, true);
    let planes = GeometryPlaneView {
        image: GeometryRasterView::Bilevel(&mask),
        color_image: None,
        picture_mask: Some(&mask),
        tone_preservation_alpha: None,
        mixed_layers: None,
        output_mode: OutputMode::Mixed,
        half: PageHalf::Full,
        fallback_content_top: None,
    };

    let ownership = content_ownership(&planes).unwrap();
    assert!(ownership.get(2, 3));
    assert_eq!(planes_optical_content_bounds_x(&planes), Some((2.0, 3.0)));

    let composed_mask = compose_picture_mask(Some(mask.clone()), placement, &canvas);
    assert_eq!(composed_mask.as_ref().unwrap().width(), canvas.width_px);
    assert_eq!(composed_mask.as_ref().unwrap().height(), canvas.height_px);
    assert!(composed_mask.as_ref().unwrap().count_black() > 0);
}

#[test]
fn composition_preserves_primary_and_tone_pixels() {
    let canvas = DocumentCanvas {
        width_points: 4.0,
        height_points: 4.0,
        width_px: 4,
        height_px: 4,
    };
    let mut placement = warning_event_placement();
    placement.content_width = 2;
    placement.content_height = 2;
    placement.left = 1;
    placement.top = 1;
    placement.materialization_left = 1;
    let mut source = GrayImage::new(2, 2, 0);
    source.set(0, 0, 10);
    source.set(1, 0, 20);
    source.set(0, 1, 30);
    source.set(1, 1, 40);
    let (GeometryRaster::Gray(primary), _) =
        compose_primary_raster(GeometryRaster::Gray(source), None, placement, &canvas)
    else {
        panic!("expected gray primary");
    };
    assert_eq!(primary.get(1, 1), 10);
    assert_eq!(primary.get(2, 1), 20);
    assert_eq!(primary.get(1, 2), 30);
    assert_eq!(primary.get(2, 2), 40);

    let mut alpha = GrayImage::new(2, 2, 0);
    alpha.set(1, 1, 200);
    let placed_alpha = compose_tone_preservation_alpha(Some(alpha), placement, &canvas).unwrap();
    assert_eq!(placed_alpha.get(2, 2), 200);
    assert_eq!(placed_alpha.get(0, 0), 0);
}

#[test]
fn mixed_restore_changes_owned_pixels_in_gray_and_color_planes() {
    let mut mask = BinaryImage::new(2, 1);
    mask.set(1, 0, true);
    let background = GrayImage::new(2, 1, 100);
    let mut color = RgbImage::new(2, 1, [20, 30, 40]);
    color.set(1, 0, [90, 80, 70]);
    let restored = restore_mixed_composite(Some(GeometryMixedLayersView {
        foreground_mask: &mask,
        foreground_alpha: None,
        background: &background,
        color_background: Some(&color),
    }))
    .unwrap();
    let (GeometryRaster::Gray(gray), Some(color)) = restored else {
        panic!("expected gray and color composite");
    };
    assert_eq!(gray.get(0, 0), 100);
    assert_eq!(gray.get(1, 0), 0);
    assert_eq!(color.get(0, 0), [20, 30, 40]);
    assert_eq!(color.get(1, 0), [0, 0, 0]);
}

#[test]
fn canvas_metadata_facts_keep_margin_and_overflow_math_plain() {
    let mut placement = warning_event_placement();
    placement.content_width = 900;
    placement.content_height = 700;
    placement.left = 10;
    placement.top = 20;
    placement.intrinsic_overflow_left = 15;
    placement.intrinsic_overflow_top = 5;
    let facts = canvas_metadata_facts(placement, &warning_event_canvas());

    assert_eq!(facts.soft_margins_pixels, [0, 15, 105, 285]);
    assert!(facts.canvas_overflow);
    assert_eq!(placement.content_width, 900);
    assert_eq!(placement.top, 20);
}

fn frame_anchor(offset_points: f64) -> crate::PlacementAnchor {
    crate::PlacementAnchor {
        y_normalized: None,
        x: Some(crate::PlacementAnchorX {
            source: crate::SheetPoint {
                x_normalized: 0.2,
                y_normalized: 0.5,
            },
            target_offset_points: offset_points,
            landmark: crate::PrintLandmarkKind::BodyLeft,
        }),
    }
}

fn frame_placement(
    options: &CleanupOptions,
    width: usize,
    landmark: Option<f64>,
    offset_points: f64,
) -> CanvasPlacement {
    plan_canvas_placement(
        CanvasPlacementRequest {
            width,
            height: 400,
            paper_width: 1_000.0,
            paper_height: 1_000.0,
            content_detected: true,
            options,
            half: crate::engine::render::PageHalf::Full,
            optical_content_bounds_x: None,
            shared_overflow_fit: None,
            fold_trim: FoldSideTrim::default(),
            outer_near_paper_runs: NearPaperEdgeRuns::default(),
            ink_anchor_x: landmark.map(|intrinsic_x| IntrinsicInkAnchor {
                intrinsic_x,
                target_offset_points: offset_points,
            }),
        },
        &ink_anchor_canvas(),
    )
}

#[test]
fn unequal_tight_crops_place_the_same_landmark_on_its_frame_target() {
    let options = ink_anchor_options(Some(frame_anchor(-72.0)));
    // 72 pt is 100 px on this canvas; the usable midpoint is 500.
    let wide = frame_placement(&options, 600, Some(100.0), -72.0);
    let narrow = frame_placement(&options, 300, Some(50.0), -72.0);
    assert_eq!(wide.left as f64 + 100.0, 400.0);
    assert_eq!(narrow.left as f64 + 50.0, 400.0);
    assert_eq!(wide.top, narrow.top);
    // A horizontal-only anchor leaves the deferred spread-top behaviour.
    assert!(!wide.ink_aligned);
}

#[test]
fn a_frame_anchor_clamps_inside_both_margins() {
    let options = ink_anchor_options(Some(frame_anchor(300.0)));
    let right = frame_placement(&options, 600, Some(100.0), 300.0);
    assert_eq!(right.left, 1_000 - 20 - 600);
    let left = frame_placement(&options, 600, Some(550.0), -300.0);
    assert_eq!(left.left, 20);
}

#[test]
fn an_infeasible_frame_anchor_keeps_the_fitted_placement_and_y() {
    let with_y = crate::PlacementAnchor {
        y_normalized: Some(0.25),
        ..frame_anchor(0.0)
    };
    let options = ink_anchor_options(Some(with_y));
    let plain = ink_anchor_options(Some(crate::PlacementAnchor::vertical(0.25)));
    let anchored = frame_placement(&options, 960, Some(100.0), 0.0);
    let ordinary = frame_placement(&plain, 960, None, 0.0);
    assert_eq!(anchored.left, ordinary.left);
    assert_eq!(anchored.top, ordinary.top);
    assert!(anchored.ink_aligned);
    // A feasible anchor moves X only; Y stays the vertical anchor's.
    let moved = frame_placement(&options, 600, Some(250.0), 0.0);
    let centred = frame_placement(&plain, 600, None, 0.0);
    assert_eq!(moved.top, centred.top);
    assert_eq!(moved.left as f64 + 250.0, 500.0);
    assert_ne!(moved.left, centred.left);
}

#[test]
fn a_frame_anchor_is_ignored_by_a_non_ink_alignment() {
    let mut options = ink_anchor_options(Some(frame_anchor(-72.0)));
    options.page_alignment = crate::PageAlignment::TopLeft;
    let placement = frame_placement(&options, 600, Some(100.0), -72.0);
    assert_eq!(placement.left, 20);
}

#[test]
fn intrinsic_ink_anchor_needs_ink_a_horizontal_anchor_and_a_projection() {
    let options = ink_anchor_options(Some(frame_anchor(10.0)));
    let half = crate::engine::render::PageHalf::Full;
    assert_eq!(
        intrinsic_ink_anchor(&options, half, Some(42.0)),
        Some(IntrinsicInkAnchor {
            intrinsic_x: 42.0,
            target_offset_points: 10.0
        })
    );
    assert_eq!(intrinsic_ink_anchor(&options, half, None), None);
    let vertical = ink_anchor_options(Some(crate::PlacementAnchor::vertical(0.2)));
    assert_eq!(intrinsic_ink_anchor(&vertical, half, Some(42.0)), None);
}

#[test]
fn letterboxed_uncut_landscape_sheet_centers_vertically_under_ink_alignment() {
    let mut options = CleanupOptions {
        dpi: 150.0,
        crop_content: true,
        match_page_size: true,
        page_alignment: crate::PageAlignment::Ink,
        margins_pixels: Some([30.0, 30.0, 30.0, 30.0]),
        ..CleanupOptions::default()
    };
    options.placement_anchors.full = Some(crate::PlacementAnchor::vertical(0.0));
    let canvas = DocumentCanvas {
        width_px: 918,
        height_px: 1258,
        width_points: 918.0 * 72.0 / 150.0,
        height_points: 1258.0 * 72.0 / 150.0,
    };
    let placement = plan_canvas_placement_for(
        1600,
        1120,
        1754.0,
        1240.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert!(placement.overflow);
    let facts = canvas_metadata_facts(placement, &canvas);
    assert!(
        facts.soft_margins_pixels[1].abs_diff(facts.soft_margins_pixels[3]) <= 1,
        "expected symmetric top/bottom margins, got {:?}",
        facts.soft_margins_pixels
    );

    // Wide crop on a portrait source sheet must stay anchored, not center.
    let portrait_wide_crop = plan_canvas_placement_for(
        1000,
        400,
        1200.0,
        1600.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert_eq!(portrait_wide_crop.top, 30);

    // Unanchored Ink placement keeps TopCenter fallback even for a landscape sheet.
    options.placement_anchors.full = None;
    let unanchored = plan_canvas_placement_for(
        1600,
        1120,
        1754.0,
        1240.0,
        true,
        &options,
        crate::engine::render::PageHalf::Full,
        &canvas,
    );
    assert_eq!(unanchored.top, 30);
}

#[test]
fn explicit_per_half_vertical_placement_does_not_move_the_other_spread_half() {
    use crate::{PageAlignment, PlacementOverrides};

    let canvas = DocumentCanvas {
        width_px: 240,
        height_px: 360,
        width_points: 240.0,
        height_points: 360.0,
    };
    let make_pair = |left_override: Option<PageAlignment>,
                     right_override: Option<PageAlignment>,
                     left_top: f64,
                     right_top: f64| {
        let options = CleanupOptions {
            dpi: 72.0,
            source_dpi: Some(72.0),
            match_page_size: true,
            page_alignment: PageAlignment::TopCenter,
            placement_overrides: PlacementOverrides {
                full: None,
                left: left_override,
                right: right_override,
            },
            margins_mm: Some(crate::MarginsMm {
                left_mm: 0.0,
                top_mm: 0.0,
                right_mm: 0.0,
                bottom_mm: 0.0,
            }),
            ..CleanupOptions::default()
        };
        let make_leaf = |half: PageHalf, spread_top: f64| GeometryOutput {
            source_page_index: 5,
            half,
            width: 96,
            height: 90,
            paper_width: 240.0,
            paper_height: 360.0,
            content_detected: true,
            options: options.clone(),
            optical_content_bounds_x: None,
            fold_side_near_paper_run: 0,
            outer_near_paper_edge_runs: NearPaperEdgeRuns::default(),
            spread_content_top: Some(spread_top),
            top_paper_rows: 0,
            ink_anchor_x: None,
            has_size_voting_surplus: false,
        };
        plan_canvas_placements(
            &[
                make_leaf(PageHalf::Left, left_top),
                make_leaf(PageHalf::Right, right_top),
            ],
            &canvas,
        )
    };

    // Top / Top -> both at top (0, 0).
    let top_top = make_pair(
        Some(PageAlignment::TopLeft),
        Some(PageAlignment::TopLeft),
        24.0,
        24.0,
    );
    assert_eq!((top_top[0].top, top_top[1].top), (0, 0));

    // Top / Bottom -> left stays at top (0), right moves to bottom (270).
    let top_bottom = make_pair(
        Some(PageAlignment::TopLeft),
        Some(PageAlignment::BottomLeft),
        24.0,
        24.0,
    );
    assert_eq!(
        (top_bottom[0].top, top_bottom[1].top),
        (0, 270),
        "placing right half at bottom must not move left half"
    );

    // Bottom / Top -> left at bottom (270), right stays at top (0).
    let bottom_top = make_pair(
        Some(PageAlignment::BottomLeft),
        Some(PageAlignment::TopLeft),
        24.0,
        24.0,
    );
    assert_eq!(
        (bottom_top[0].top, bottom_top[1].top),
        (270, 0),
        "placing left half at bottom must not move right half"
    );

    // Bottom / Bottom -> both at bottom (270, 270).
    let bottom_bottom = make_pair(
        Some(PageAlignment::BottomLeft),
        Some(PageAlignment::BottomLeft),
        24.0,
        24.0,
    );
    assert_eq!((bottom_bottom[0].top, bottom_bottom[1].top), (270, 270));

    // Default (None) / BottomLeft -> untouched left half stays at document top (0), right at bottom (270).
    let default_bottom = make_pair(None, Some(PageAlignment::BottomLeft), 24.0, 24.0);
    assert_eq!((default_bottom[0].top, default_bottom[1].top), (0, 270));

    // Untouched automatic pair (None / None) still equalizes differing content tops.
    let auto_pair = make_pair(None, None, 10.0, 40.0);
    assert_eq!(
        (auto_pair[0].top, auto_pair[1].top),
        (30, 0),
        "automatic spread pairs must keep facing-page vertical equalization"
    );
}

#[test]
fn overflowing_lone_folio_header_rule_and_corner_stamp_stay_in_export_without_shrinking_neighbour()
{
    use crate::engine::render::clean_page_with_color;
    use crate::{LayoutMode, OutputMode};

    let draw_body = || {
        let mut image = GrayImage::new(640, 800, 255);
        for row in 0..16 {
            let y0 = 120 + row * 32;
            for glyph in 0..24 {
                let x0 = 180 + glyph * 16;
                for y in y0..y0 + 14 {
                    for x in x0..x0 + 2 {
                        image.set(x, y, 20);
                    }
                    for x in x0 + 8..x0 + 10 {
                        image.set(x, y, 20);
                    }
                }
                for y in y0..y0 + 2 {
                    for x in x0..x0 + 10 {
                        image.set(x, y, 20);
                    }
                }
            }
        }
        image
    };

    let opts = CleanupOptions {
        dpi: 150.0,
        source_dpi: Some(150.0),
        layout: LayoutMode::Single,
        output_mode: OutputMode::Grayscale,
        crop_content: true,
        match_page_size: true,
        normalize_illumination: false,
        despeckle: false,
        manual_skew_degrees: Some(0.0),
        page_alignment: crate::PageAlignment::TopCenter,
        margins_mm: Some(crate::MarginsMm {
            left_mm: 0.0,
            top_mm: 0.0,
            right_mm: 0.0,
            bottom_mm: 0.0,
        }),
        ..CleanupOptions::default()
    };

    // Clean sound right-hand neighbour establishes the matched canvas (body-only size).
    let sound_image = draw_body();
    let sound_res = clean_page_with_color(&sound_image, None, &opts, 0).unwrap();
    let mut sound_out = sound_res.outputs.into_iter().next().unwrap();
    sound_out.metadata.half = PageHalf::Right;
    let body_w = sound_out.metadata.output_width;
    let body_h = sound_out.metadata.output_height;
    let canvas = DocumentCanvas {
        width_points: body_w as f64 * 72.0 / 150.0,
        height_points: body_h as f64 * 72.0 / 150.0,
        width_px: body_w,
        height_px: body_h,
    };

    // Three marks on overflowing pages that MUST never be cut from the exported page:
    // 1. Lone small folio "1" far above text (kept in shipped_bounds and exported intact).
    let mut lone_one = draw_body();
    for y in 44..57 {
        for x in 368..370 {
            lone_one.set(x, y, 15);
        }
    }
    for y in 45..47 {
        for x in 366..368 {
            lone_one.set(x, y, 15);
        }
    }
    // 2. Short printed header rule near the top (outer_horizontal_strip -> likely surplus).
    let mut header_rule = draw_body();
    for y in 10..13 {
        for x in 220..340 {
            header_rule.set(x, y, 15);
        }
    }
    // 3. Small corner stamp/ornament in the top-right corner (isolated_dark_corner -> likely surplus).
    let mut corner_stamp = draw_body();
    for y in 10..40 {
        for x in 560..590 {
            let border = !(14..36).contains(&y) || !(564..586).contains(&x);
            let cross = (23..27).contains(&y) || (573..577).contains(&x);
            if border || cross {
                corner_stamp.set(x, y, 15);
            }
        }
    }

    let cases = [
        ("lone folio '1'", lone_one, (366, 44, 370, 57), false),
        ("short header rule", header_rule, (220, 10, 340, 13), true),
        ("corner stamp", corner_stamp, (560, 10, 590, 40), true),
    ];

    for (label, img, (mx0, my0, mx1, my1), expect_surplus) in cases {
        let res = clean_page_with_color(&img, None, &opts, 0).unwrap();
        let mut left_out = res.outputs.into_iter().next().unwrap();
        left_out.metadata.half = PageHalf::Left;
        let diag = left_out
            .metadata
            .content_diagnostics
            .as_ref()
            .expect("expected content diagnostics");
        let shipped = diag.shipped_bounds.expect("expected shipped_bounds");

        // Mark must remain intact in shipped_bounds (never cut).
        assert!(
            shipped.y_px <= my0 + 2,
            "{label}: must remain inside shipped_bounds ({shipped:?})"
        );
        if expect_surplus {
            let voting = diag.size_voting_bounds.unwrap_or_else(|| {
                panic!("{label}: expected size_voting_bounds to exclude likely surplus (shipped={shipped:?})")
            });
            assert!(
                voting.y_px >= 100,
                "{label}: expected size_voting_bounds to exclude mark ({voting:?})"
            );
        }

        let left_geom = geometry_output_from_cleanup_result(&left_out, &opts);
        let right_geom = geometry_output_from_cleanup_result(&sound_out, &opts);
        assert_eq!(
            left_geom.has_size_voting_surplus, expect_surplus,
            "{label}: unexpected surplus flag"
        );
        assert!(
            !right_geom.has_size_voting_surplus,
            "{label}: sound neighbour has no surplus"
        );

        let placements = plan_canvas_placements(&[left_geom, right_geom], &canvas);
        let (left_p, right_p) = (placements[0], placements[1]);
        assert!(
            left_p.overflow,
            "{label}: left half must overflow the body-sized matched canvas"
        );
        if expect_surplus {
            assert!(
                !right_p.overflow
                    && right_p.content_width == body_w
                    && right_p.content_height == body_h,
                "{label}: sound spread neighbour must NOT shrink ({right_p:?}, body={body_w}x{body_h})"
            );
        }

        // Materialize the exported matched-canvas image and verify the mark's dark pixels survive.
        let crate::engine::render::CleanupRaster::Gray(gray) = &left_out.image else {
            panic!("{label}: expected grayscale output");
        };
        let exported = materialize_gray_primary_on_canvas(gray, left_p, &canvas);
        let crop = left_out.metadata.crop_rect;
        let sx = left_p.content_width as f64 / left_out.metadata.output_width as f64;
        let sy = left_p.content_height as f64 / left_out.metadata.output_height as f64;
        let ex0 = ((left_p.left as f64 + (mx0 as f64 - crop.x).max(0.0) * sx).floor() as usize)
            .saturating_sub(2);
        let ey0 = ((left_p.top as f64 + (my0 as f64 - crop.y).max(0.0) * sy).floor() as usize)
            .saturating_sub(2);
        let ex1 = ((left_p.left as f64 + (mx1 as f64 - crop.x).max(0.0) * sx).ceil() as usize + 2)
            .min(exported.width());
        let ey1 = ((left_p.top as f64 + (my1 as f64 - crop.y).max(0.0) * sy).ceil() as usize + 2)
            .min(exported.height());
        let mut dark_pixels = 0usize;
        for y in ey0..ey1 {
            for x in ex0..ex1 {
                if exported.get(x, y) < 200 {
                    dark_pixels += 1;
                }
            }
        }
        assert!(
            dark_pixels >= 8,
            "{label}: mark was cut or erased from exported page! dark_pixels={dark_pixels} in ({ex0}..{ex1}, {ey0}..{ey1})"
        );
    }

    // Also verify the replay path where `size_voting_content_boxes` directly excludes a
    // lone small folio "1" far above text: nothing is trimmed, the "1" stays in the
    // exported raster, and the sound spread neighbour stays at full 1.0 scale.
    let mut replay_one = draw_body();
    for y in 44..57 {
        for x in 368..370 {
            replay_one.set(x, y, 15);
        }
    }
    let mut replay_opts = opts.clone();
    replay_opts.automatic_content_boxes.left = Some(crate::NormalizedRect {
        x: 180.0 / 640.0,
        y: 44.0 / 800.0,
        width: 378.0 / 640.0,
        height: 570.0 / 800.0,
        rotation: OrthogonalRotation::None,
    });
    replay_opts.size_voting_content_boxes.left = Some(crate::NormalizedRect {
        x: 180.0 / 640.0,
        y: 120.0 / 800.0,
        width: 378.0 / 640.0,
        height: 494.0 / 800.0,
        rotation: OrthogonalRotation::None,
    });
    let replay_res = clean_page_with_color(&replay_one, None, &replay_opts, 0).unwrap();
    let mut replay_left = replay_res.outputs.into_iter().next().unwrap();
    replay_left.metadata.half = PageHalf::Left;
    let replay_left_geom = geometry_output_from_cleanup_result(&replay_left, &replay_opts);
    let replay_right_geom = geometry_output_from_cleanup_result(&sound_out, &opts);
    assert!(replay_left_geom.has_size_voting_surplus);
    let replay_placements = plan_canvas_placements(&[replay_left_geom, replay_right_geom], &canvas);
    assert!(replay_placements[0].overflow);
    assert!(
        !replay_placements[1].overflow
            && replay_placements[1].content_width == body_w
            && replay_placements[1].content_height == body_h
    );
    let crate::engine::render::CleanupRaster::Gray(replay_gray) = &replay_left.image else {
        panic!("expected grayscale output");
    };
    let replay_exported =
        materialize_gray_primary_on_canvas(replay_gray, replay_placements[0], &canvas);
    let r_crop = replay_left.metadata.crop_rect;
    let r_sx = replay_placements[0].content_width as f64 / replay_left.metadata.output_width as f64;
    let r_sy =
        replay_placements[0].content_height as f64 / replay_left.metadata.output_height as f64;
    let rx0 = ((replay_placements[0].left as f64 + (368.0 - r_crop.x).max(0.0) * r_sx).floor()
        as usize)
        .saturating_sub(2);
    let ry0 = ((replay_placements[0].top as f64 + (44.0 - r_crop.y).max(0.0) * r_sy).floor()
        as usize)
        .saturating_sub(2);
    let rx1 = ((replay_placements[0].left as f64 + (370.0 - r_crop.x).max(0.0) * r_sx).ceil()
        as usize
        + 2)
    .min(replay_exported.width());
    let ry1 =
        ((replay_placements[0].top as f64 + (57.0 - r_crop.y).max(0.0) * r_sy).ceil() as usize + 2)
            .min(replay_exported.height());
    let replay_dark = (ry0..ry1)
        .flat_map(|y| (rx0..rx1).map(move |x| (x, y)))
        .filter(|&(x, y)| replay_exported.get(x, y) < 200)
        .count();
    assert!(
        replay_dark >= 8,
        "replayed lone '1' excluded from sizeVotingContentBoxes must survive in export, got {replay_dark}"
    );
}

#[test]
fn analysis_grid_rounding_preserves_fitted_scans_and_rejects_wrong_grids() {
    assert!(analysis_aspect_matches(1536, 2500, 12, 19));
    assert!(analysis_aspect_matches(2500, 3314, 27, 35));
    assert!(!analysis_aspect_matches(1536, 2500, 19, 12));
    assert!(!analysis_aspect_matches(1536, 2500, 13, 19));
    assert!(analysis_aspect_matches(2000, 1000, 1000, 508));
    assert!(!analysis_aspect_matches(2000, 1000, 1000, 540));
}
