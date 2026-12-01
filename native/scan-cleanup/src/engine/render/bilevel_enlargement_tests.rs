//! Low-DPI continuous-tone B&W leaves thresholded on an enlarged grid.

use super::*;

const PAPER: f64 = 235.0;
const INK: f64 = 30.0;

fn bw_options(dpi: f64) -> CleanupOptions {
    CleanupOptions {
        dpi,
        output_mode: OutputMode::Bw,
        crop_content: false,
        match_page_size: false,
        layout: crate::LayoutMode::Single,
        ..CleanupOptions::default()
    }
}

fn render_with(source: &GrayImage, options: &CleanupOptions, enlarge: bool) -> CleanupResult {
    clean_page_with_color_and_calibration_config(
        source,
        None,
        None,
        None,
        None,
        options,
        0,
        CalibrationConfig::default(),
        None,
        None,
        PageRenderPolicy {
            enlarge_bilevel: enlarge,
            ..PageRenderPolicy::COMPLETE
        },
        &mut PageStageTimings::default(),
    )
    .unwrap()
    .outputs
    .remove(0)
}

fn segment_distance(point: (f64, f64), from: (f64, f64), to: (f64, f64)) -> f64 {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let along =
        (((point.0 - from.0) * dx + (point.1 - from.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (point.0 - from.0 - along * dx).hypot(point.1 - from.1 - along * dy)
}

/// Print-like marks drawn at 600 dpi: round bowls, slanted stems, a serifed
/// letter, a hairline, and a curved stroke with detached dots.
fn ground_truth_600() -> BinaryImage {
    BinaryImage::from_fn_parallel(1_500, 900, |x, y| {
        let point = (x as f64 + 0.5, y as f64 + 0.5);
        let ring = |cx: f64, cy: f64, inner: f64, outer: f64| {
            let distance = (point.0 - cx).hypot(point.1 - cy);
            (inner..=outer).contains(&distance)
        };
        let stroke = |from, to, half_width| segment_distance(point, from, to) <= half_width;
        let rect = |left: f64, top: f64, right: f64, bottom: f64| {
            (left..right).contains(&point.0) && (top..bottom).contains(&point.1)
        };
        ring(150.3, 220.7, 44.0, 66.0)
            || ring(420.6, 210.2, 47.5, 63.5)
            || stroke((600.0, 120.0), (700.0, 330.0), 8.5)
            || stroke((760.0, 120.0), (690.0, 330.0), 6.0)
            || stroke((830.0, 120.0), (960.0, 330.0), 7.5)
            || rect(1_000.0, 130.0, 1_200.0, 148.0)
            || rect(1_091.0, 130.0, 1_109.0, 330.0)
            || rect(1_050.0, 312.0, 1_150.0, 330.0)
            || stroke((700.0, 520.0), (1_000.0, 580.0), 2.5)
            || (ring(400.0, 520.0, 88.0, 104.0) && point.1 > 520.0)
            || stroke((304.0, 520.0), (330.0, 470.0), 8.0)
            || ring(380.0, 430.0, 0.0, 9.5)
            || ring(412.0, 431.0, 0.0, 9.5)
            || ring(401.0, 668.0, 0.0, 10.5)
            || stroke((1_100.0, 480.0), (1_300.0, 700.0), 9.0)
            || stroke((1_300.0, 480.0), (1_100.0, 700.0), 9.0)
    })
}

/// The ground truth scanned at 200 dpi: each source pixel is the ink
/// coverage of a 3 x 3 block that starts `phase` pixels into the 600-dpi grid.
fn scan_at_200(truth: &BinaryImage, phase: (usize, usize)) -> GrayImage {
    let width = (truth.width() - phase.0) / 3;
    let height = (truth.height() - phase.1) / 3;
    let mut source = GrayImage::new(width, height, 255);
    for y in 0..height {
        for x in 0..width {
            let mut ink = 0usize;
            for dy in 0..3 {
                for dx in 0..3 {
                    ink += usize::from(truth.get(3 * x + phase.0 + dx, 3 * y + phase.1 + dy));
                }
            }
            let coverage = ink as f64 / 9.0;
            source.set(x, y, (PAPER - (PAPER - INK) * coverage).round() as u8);
        }
    }
    source
}

struct ContourScore {
    disagreement: usize,
    darkened_paper: usize,
}

/// The output read back on the 600-dpi truth grid through its forward
/// transform. Darkened paper is ink farther than two truth pixels from any
/// printed mark.
fn contour_score(
    output: &CleanupResult,
    truth: &BinaryImage,
    phase: (usize, usize),
) -> ContourScore {
    let CleanupRaster::Bilevel(binary) = &output.image else {
        panic!("B&W output must stay bilevel");
    };
    let forward = output.metadata.forward_transform.unwrap();
    let near_ink = BinaryImage::from_fn_parallel(truth.width(), truth.height(), |x, y| {
        (x.saturating_sub(2)..(x + 3).min(truth.width())).any(|nx| {
            (y.saturating_sub(2)..(y + 3).min(truth.height())).any(|ny| truth.get(nx, ny))
        })
    });
    let mut score = ContourScore {
        disagreement: 0,
        darkened_paper: 0,
    };
    let covered_width = (truth.width() - phase.0) / 3 * 3;
    let covered_height = (truth.height() - phase.1) / 3 * 3;
    for y in phase.1..phase.1 + covered_height {
        for x in phase.0..phase.0 + covered_width {
            let source = Point::new(
                (x as f64 + 0.5 - phase.0 as f64) / 3.0,
                (y as f64 + 0.5 - phase.1 as f64) / 3.0,
            );
            let mapped = forward.apply(source);
            let (column, row) = (mapped.x.floor(), mapped.y.floor());
            let ink = column >= 0.0
                && row >= 0.0
                && (column as usize) < binary.width()
                && (row as usize) < binary.height()
                && binary.get(column as usize, row as usize);
            score.disagreement += usize::from(ink != truth.get(x, y));
            score.darkened_paper += usize::from(ink && !near_ink.get(x, y));
        }
    }
    score
}

#[test]
fn enlarged_threshold_follows_the_printed_contour_closer_than_the_source_grid() {
    let truth = ground_truth_600();
    let options = bw_options(200.0);
    let (mut enlarged_total, mut base_total) = (0, 0);
    for phase in [(0, 0), (1, 2), (2, 1)] {
        let source = scan_at_200(&truth, phase);
        let enlarged = render_with(&source, &options, true);
        let base = render_with(&source, &options, false);
        assert_eq!(
            enlarged.metadata.binarization_mode,
            Some(crate::BinarizationMode::Otsu)
        );
        assert_eq!(enlarged.metadata.render_dpi, 600.0);
        assert_eq!(base.metadata.render_dpi, 200.0);
        let enlarged_score = contour_score(&enlarged, &truth, phase);
        let base_score = contour_score(&base, &truth, phase);
        assert_eq!(
            enlarged_score.darkened_paper, 0,
            "phase {phase:?} inked paper away from every mark",
        );
        assert!(
            enlarged_score.disagreement * 10 <= base_score.disagreement * 6,
            "phase {phase:?}: enlarged {} vs source grid {} disagreeing truth pixels",
            enlarged_score.disagreement,
            base_score.disagreement,
        );
        enlarged_total += enlarged_score.disagreement;
        base_total += base_score.disagreement;
    }
    assert!(enlarged_total * 10 <= base_total * 6);
}

#[test]
fn enlarged_leaf_metadata_keeps_the_physical_page_and_the_callers_resolutions() {
    let source = scan_at_200(&ground_truth_600(), (1, 2));
    let options = CleanupOptions {
        crop_content: true,
        margins_mm: Some(crate::MarginsMm {
            left_mm: 1.5,
            top_mm: 3.0,
            right_mm: 2.5,
            bottom_mm: 4.0,
        }),
        ..bw_options(200.0)
    };
    let enlarged = render_with(&source, &options, true);
    let base = render_with(&source, &options, false);
    let metadata = &enlarged.metadata;
    let scale_x = metadata.output_width as f64 / base.metadata.output_width as f64;
    let scale_y = metadata.output_height as f64 / base.metadata.output_height as f64;
    assert!(scale_x > 2.9 && scale_y > 2.9);
    assert_eq!(metadata.source_dpi, 200.0);
    assert_eq!(metadata.requested_render_dpi, 200.0);
    assert!(!metadata.raster_scale_limited);
    assert!(metadata.warning_events.is_empty());
    assert!((metadata.render_dpi - 200.0 * scale_x).abs() < 1e-9);
    assert_eq!(
        (enlarged.image.width(), enlarged.image.height()),
        (metadata.output_width, metadata.output_height),
    );
    assert_eq!(metadata.intrinsic_raster_width, Some(metadata.output_width));
    assert_eq!(
        metadata.intrinsic_raster_height,
        Some(metadata.output_height)
    );
    assert_eq!(metadata.crop_rect, base.metadata.crop_rect);
    assert_eq!(
        (metadata.input_width, metadata.input_height),
        (source.width(), source.height())
    );
    let points = |pixels: usize, dpi: f64| pixels as f64 / dpi * 72.0;
    assert!(
        (points(metadata.output_width, metadata.render_dpi)
            - points(base.metadata.output_width, 200.0))
        .abs()
            <= 0.5
    );
    assert!(
        (points(metadata.output_height, metadata.render_dpi)
            - points(base.metadata.output_height, 200.0))
        .abs()
            <= 0.5
    );
    let forward = metadata.forward_transform.unwrap();
    let inverse = metadata.inverse_transform.unwrap();
    let base_forward = base.metadata.forward_transform.unwrap();
    for point in [
        Point::new(0.0, 0.0),
        Point::new(123.25, 77.5),
        Point::new(source.width() as f64, source.height() as f64),
    ] {
        let mapped = forward.apply(point);
        let back = inverse.apply(mapped);
        assert!((back.x - point.x).abs() < 1e-9 && (back.y - point.y).abs() < 1e-9);
        let on_base = base_forward.apply(point);
        assert!((mapped.x - on_base.x * scale_x).abs() < 1e-6);
        assert!((mapped.y - on_base.y * scale_y).abs() < 1e-6);
    }
}

#[test]
fn rotated_and_deskewed_leaves_enlarge_on_the_same_geometry() {
    let source = scan_at_200(&ground_truth_600(), (2, 1));
    for rotation in [
        OrthogonalRotation::None,
        OrthogonalRotation::Clockwise90,
        OrthogonalRotation::Clockwise180,
        OrthogonalRotation::Clockwise270,
    ] {
        let options = CleanupOptions {
            rotation,
            manual_skew_degrees: Some(1.5),
            crop_content: true,
            ..bw_options(200.0)
        };
        let enlarged = render_with(&source, &options, true);
        let base = render_with(&source, &options, false);
        assert_eq!(enlarged.metadata.render_dpi, 600.0, "{rotation:?}");
        let scale_x = enlarged.metadata.output_width as f64 / base.metadata.output_width as f64;
        let scale_y = enlarged.metadata.output_height as f64 / base.metadata.output_height as f64;
        assert!(
            (enlarged.metadata.output_width as f64 / enlarged.metadata.render_dpi
                - base.metadata.output_width as f64 / 200.0)
                .abs()
                * 72.0
                <= 0.5
        );
        let forward = enlarged.metadata.forward_transform.unwrap();
        let base_forward = base.metadata.forward_transform.unwrap();
        for point in [Point::new(10.0, 20.0), Point::new(250.5, 140.25)] {
            let (mapped, on_base) = (forward.apply(point), base_forward.apply(point));
            assert!(
                (mapped.x - on_base.x * scale_x).abs() < 1e-6,
                "{rotation:?}"
            );
            assert!(
                (mapped.y - on_base.y * scale_y).abs() < 1e-6,
                "{rotation:?}"
            );
        }
    }
}

#[test]
fn bicubic_enlargement_is_interpolating_and_reproduces_a_tone_ramp() {
    let mut noise = GrayImage::new(40, 30, 0);
    let mut ramp = GrayImage::new(40, 30, 0);
    for y in 0..30 {
        for x in 0..40 {
            noise.set(x, y, ((x * 37 + y * 91 + x * y * 13) % 251) as u8);
            ramp.set(x, y, (20 + 3 * x + 2 * y) as u8);
        }
    }
    let leaf = Rect::new(0.0, 0.0, 40.0, 30.0);
    let inverse = Affine::scaling(1.0 / 3.0, 1.0 / 3.0);
    let enlarged = render_affine_gray_bicubic(&noise, 120, 90, inverse, leaf, 255);
    // Output pixel 3k + 1 is centred on source pixel k.
    for y in 2..28 {
        for x in 2..38 {
            assert_eq!(
                enlarged.get(3 * x + 1, 3 * y + 1),
                noise.get(x, y),
                "x={x}, y={y}"
            );
        }
    }
    let enlarged = render_affine_gray_bicubic(&ramp, 120, 90, inverse, leaf, 255);
    for y in 6..84 {
        for x in 6..114 {
            let source_x = (x as f64 + 0.5) / 3.0 - 0.5;
            let source_y = (y as f64 + 0.5) / 3.0 - 0.5;
            let expected = 20.0 + 3.0 * source_x + 2.0 * source_y;
            assert!((f64::from(enlarged.get(x, y)) - expected).abs() <= 0.5 + 1e-6);
        }
    }
}

#[test]
fn bicubic_taps_stop_at_the_leaf_and_read_paper_past_the_raster() {
    // A pale leaf beside a black sibling across the split.
    let mut spread = GrayImage::new(40, 20, 0);
    for y in 0..20 {
        for x in 0..20 {
            spread.set(x, y, 200);
        }
    }
    let leaf = Rect::new(0.0, 0.0, 20.0, 20.0);
    let inverse = Affine::scaling(1.0 / 3.0, 1.0 / 3.0);
    let clamped = render_affine_gray_bicubic(&spread, 60, 60, inverse, leaf, 255);
    let interior_rows = 6..54;
    for y in interior_rows.clone() {
        for x in 30..60 {
            assert_eq!(clamped.get(x, y), 200, "the gutter leaked at x={x}, y={y}");
        }
    }
    // The same window sampled as one leaf does read the sibling.
    let whole = render_affine_gray_bicubic(
        &spread,
        60,
        60,
        inverse,
        Rect::new(0.0, 0.0, 40.0, 20.0),
        255,
    );
    assert!(interior_rows.into_iter().any(|y| whole.get(59, y) < 150));
    // Past the raster's outer edge is paper, as for the other samplers.
    let beyond = render_affine_gray_bicubic(
        &GrayImage::new(10, 10, 0),
        40,
        40,
        Affine::translation(-5.0, -5.0).then(Affine::scaling(0.5, 0.5)),
        Rect::new(0.0, 0.0, 10.0, 10.0),
        255,
    );
    assert_eq!(beyond.get(0, 0), 255);
    assert_eq!(beyond.get(39, 39), 255);
    assert_eq!(beyond.get(20, 20), 0);
    // Output pixel 5 samples a quarter pixel outside the raster edge.
    assert!(beyond.get(5, 20) > 0 && beyond.get(5, 20) < 255);
    // Uniform gray-200 paper stays exactly 200 across the raster edge (no
    // negative Catmull-Rom fringe when paper fill is supplied directly).
    let uniform = GrayImage::new(20, 20, 200);
    let plan = ComposedRenderPlan::enlarged(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        Affine::IDENTITY,
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 20.0, 20.0),
        (2.0, 2.0),
        Rect::new(0.0, 0.0, 40.0, 40.0),
    );
    let raw_rendered = super::source_gray::render_source_gray(&uniform, &plan, 40, 40);
    for y in 0..40 {
        for x in 0..40 {
            assert_eq!(raw_rendered.get(x, y), 200, "paper fringe at {x},{y}");
        }
    }
}

#[test]
fn an_enlarged_tile_reproduces_the_full_leaf_interior() {
    let source = scan_at_200(&ground_truth_600(), (0, 0));
    let options = bw_options(200.0);
    let full = render_with(&source, &options, true);
    let crop = crate::NormalizedRect {
        x: 0.2,
        y: 0.15,
        width: 0.45,
        height: 0.4,
        rotation: OrthogonalRotation::None,
    };
    let tile = render_with(
        &source,
        &CleanupOptions {
            render_crop: Some(crop),
            ..options
        },
        true,
    );
    let region = tile.metadata.render_region.unwrap();
    assert_eq!(tile.metadata.render_dpi, full.metadata.render_dpi);
    assert_eq!(
        (tile.metadata.output_width, tile.metadata.output_height),
        (full.metadata.output_width, full.metadata.output_height),
    );
    assert_eq!(tile.image.width(), region.width as usize);
    for y in 0..tile.image.height() {
        for x in 0..tile.image.width() {
            assert_eq!(
                tile.image.get(x, y),
                full.image.get(region.x as usize + x, region.y as usize + y),
                "x={x}, y={y}",
            );
        }
    }
}

#[test]
fn routes_the_enlargement_does_not_serve_stay_on_the_source_grid() {
    let source = scan_at_200(&ground_truth_600(), (0, 0));
    let base = bw_options(200.0);
    let (width, height) = (source.width() as f64, source.height() as f64);
    let cases = [
        (
            "matched canvas",
            CleanupOptions {
                match_page_size: true,
                ..base.clone()
            },
        ),
        (
            "bilevel source",
            CleanupOptions {
                source_has_bilevel_layer: true,
                ..base.clone()
            },
        ),
        (
            "dewarp",
            CleanupOptions {
                dewarp: Some(crate::DewarpOptions {
                    top_curve: vec![
                        Point::new(0.0, 0.0),
                        Point::new(width / 2.0, 6.0),
                        Point::new(width, 0.0),
                    ],
                    bottom_curve: vec![
                        Point::new(0.0, height),
                        Point::new(width / 2.0, height - 6.0),
                        Point::new(width, height),
                    ],
                    depth: 0.08,
                }),
                ..base.clone()
            },
        ),
        (
            "sauvola",
            CleanupOptions {
                binarization: crate::BinarizationMode::Sauvola,
                ..base.clone()
            },
        ),
        (
            "wolf",
            CleanupOptions {
                binarization: crate::BinarizationMode::Wolf,
                ..base.clone()
            },
        ),
        (
            "ocr",
            CleanupOptions {
                ocr_mode: true,
                ..base.clone()
            },
        ),
        (
            "grayscale",
            CleanupOptions {
                output_mode: OutputMode::Grayscale,
                ..base.clone()
            },
        ),
        (
            "mixed",
            CleanupOptions {
                output_mode: OutputMode::Mixed,
                ..base.clone()
            },
        ),
        (
            "near target",
            CleanupOptions {
                dpi: 500.0,
                ..base.clone()
            },
        ),
    ];
    for (label, options) in cases {
        for output in clean_page(&source, &options, 0).unwrap().outputs {
            assert_eq!(output.metadata.render_dpi, options.dpi, "{label}");
            assert!(
                output.metadata.output_width <= source.width() + 64,
                "{label} grew to {}",
                output.metadata.output_width,
            );
        }
    }
    // A detail tile replays its base page's lattice and never enlarges itself.
    let tile = clean_page_with_color_and_calibration_config(
        &source,
        None,
        None,
        None,
        None,
        &base,
        0,
        CalibrationConfig::default(),
        None,
        None,
        PageRenderPolicy::DETAIL_TILE,
        &mut PageStageTimings::default(),
    )
    .unwrap()
    .outputs
    .remove(0);
    assert_eq!(tile.metadata.render_dpi, 200.0);
    assert_eq!(tile.metadata.output_width, source.width());
}

#[test]
fn the_pixel_budget_scales_an_enlarged_leaf_down_without_a_limit_warning() {
    let source = scan_at_200(&ground_truth_600(), (0, 0));
    let pixels = (source.width() * source.height()) as u64;
    let options = CleanupOptions {
        max_pixels: pixels * 4,
        ..bw_options(200.0)
    };
    let output = render_with(&source, &options, true);
    let enlarged = (output.metadata.output_width * output.metadata.output_height) as u64;
    assert!(enlarged <= pixels * 4, "{enlarged} > {}", pixels * 4);
    assert!(output.metadata.render_dpi > 200.0 * 1.25 && output.metadata.render_dpi < 600.0);
    assert!(!output.metadata.raster_scale_limited);
    assert!(output.metadata.warning_events.is_empty());
    // Below the minimum useful gain the leaf keeps its own grid.
    let unenlarged = render_with(
        &source,
        &CleanupOptions {
            max_pixels: pixels * 3 / 2,
            ..bw_options(200.0)
        },
        true,
    );
    assert_eq!(unenlarged.metadata.render_dpi, 200.0);
    assert_eq!(unenlarged.metadata.output_width, source.width());
}

#[test]
fn extreme_aspect_enlargement_keeps_both_physical_axes_within_half_a_point() {
    let grid = admit_bilevel_enlargement(220.0, 302, 8_000, u64::MAX, 100_000).unwrap();
    let render_dpi = grid.render_dpi(220.0);
    let base_w_pt = 302.0 / 220.0 * 72.0;
    let base_h_pt = 8_000.0 / 220.0 * 72.0;
    let final_w_pt = grid.width as f64 / render_dpi * 72.0;
    let final_h_pt = grid.height as f64 / render_dpi * 72.0;
    assert!(
        (final_w_pt - base_w_pt).abs() <= 0.1,
        "{final_w_pt} vs {base_w_pt}"
    );
    assert!(
        (final_h_pt - base_h_pt).abs() <= 1e-6,
        "{final_h_pt} vs {base_h_pt}"
    );
}

#[test]
fn auxiliary_mask_mapping_never_reads_across_the_split_boundary() {
    let leaf = Rect::new(0.0, 0.0, 20.0, 20.0);
    let deskew = Affine::translation(-10.0, -10.0)
        .then(Affine::rotation_radians(0.1))
        .then(Affine::translation(10.0, 10.0));
    let plan = ComposedRenderPlan::enlarged(
        leaf,
        deskew,
        deskew.inverse().unwrap(),
        Rect::new(0.0, 0.0, 20.0, 20.0),
        (2.0, 2.0),
        Rect::new(0.0, 0.0, 40.0, 40.0),
    );
    let mut sibling_mask = BinaryImage::new(40, 20);
    for y in 0..20 {
        for x in 20..40 {
            sibling_mask.set(x, y, true);
        }
    }
    let rendered = render_binary_mask(&sibling_mask, 40, 40, |point| {
        map_auxiliary_mask_point(&plan, 1.0, 1.0, point)
    });
    assert_eq!(rendered.count_black(), 0);
}

#[test]
fn blank_margin_crop_of_an_enlarged_text_page_stays_enlarged_bw() {
    let top_text = scan_at_200(&ground_truth_600(), (0, 0));
    let mut page = GrayImage::new(top_text.width(), top_text.height() * 4, 240);
    for y in 0..top_text.height() {
        for x in 0..top_text.width() {
            page.set(x, y, top_text.get(x, y));
        }
    }
    let mut options = bw_options(200.0);
    let full = render_with(&page, &options, true);
    assert_eq!(full.metadata.output_mode, OutputMode::Bw);
    assert!(full.metadata.render_dpi >= 599.0);
    options.render_crop = Some(crate::NormalizedRect {
        x: 0.1,
        y: 0.75,
        width: 0.8,
        height: 0.2,
        rotation: OrthogonalRotation::None,
    });
    let cropped = render_with(&page, &options, true);
    assert_eq!(cropped.metadata.output_mode, OutputMode::Bw);
    assert_eq!(cropped.metadata.render_dpi, full.metadata.render_dpi);
}
