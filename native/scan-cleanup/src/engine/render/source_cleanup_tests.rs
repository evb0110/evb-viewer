use crate::domain::source_geometry::{
    encode_ribbon, quantize_left, quantize_right, quantize_row, CertifiedLeafBoundaries,
    CutterCertification, Knot, SourceCleanupGeometry, SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
};
use crate::engine::render::{
    analyze_page, clean_page, render_tests::authored, CleanupRaster, PageHalf,
};
use crate::split::LayoutClassification;
use crate::{CleanupOptions, LayoutMode, NormalizedSplit, OrthogonalRotation, OutputMode};
use scan_primitives::GrayImage;

const WIDTH: usize = 1400;
const HEIGHT: usize = 900;
const RAIL_X: usize = 699;

/// A 150-DPI spread: two text blocks, a full-height binding rail between
/// them with a head flare.
fn spread() -> GrayImage {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize| {
        for y in y0..y0 + height {
            for x in x0..x0 + width {
                image.set(x, y, 0);
            }
        }
    };
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..40 {
            fill(120 + glyph * 11, y, 6, 11);
            fill(840 + glyph * 11, y, 6, 11);
        }
    }
    fill(RAIL_X, 0, 3, HEIGHT);
    for y in 0..10 {
        let spread = (10 - y) / 2;
        fill(RAIL_X - spread, y, 3 + spread * 2, 1);
    }
    image
}

fn options(automatic: Option<f64>, manual: Option<f64>) -> CleanupOptions {
    CleanupOptions {
        dpi: 150.0,
        layout: LayoutMode::Auto,
        output_mode: OutputMode::Bw,
        crop_content: true,
        match_page_size: false,
        automatic_split: automatic.map(|x| NormalizedSplit {
            x: x / WIDTH as f64,
            rotation: OrthogonalRotation::None,
        }),
        manual_split_x: manual.map(|x| NormalizedSplit {
            x: x / WIDTH as f64,
            rotation: OrthogonalRotation::None,
        }),
        ..CleanupOptions::default()
    }
}

#[test]
fn a_pinned_cut_through_an_owned_rail_is_kept_and_the_crop_excludes_the_rail() {
    let result = analyze_page(&spread(), &options(Some(700.0), None)).unwrap();
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(result.cutter_x, Some(700.0));
    let geometry = result.source_cleanup_geometry.expect("measured geometry");
    assert!(!geometry.vertical_ownership.is_empty(), "the rail is owned");
    assert_eq!(
        geometry.leaf_boundaries.map(|bounds| bounds.certification),
        Some(CutterCertification::Kept)
    );
    let left = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Left)
        .unwrap();
    let content = left.content_box.unwrap();
    assert!(
        content.right() < RAIL_X as f64 - 20.0,
        "the rail gave the crop its right edge: {content:?}"
    );
    assert!(
        content.y > 50.0,
        "the head flare gave the crop its top: {content:?}"
    );
}

#[test]
fn a_pinned_cut_through_glyph_starts_moves_to_certified_paper() {
    let result = analyze_page(&spread(), &options(Some(843.0), None)).unwrap();
    let cutter = result.cutter_x.unwrap();
    assert!(
        cutter <= 840.0 - 6.0 && cutter >= RAIL_X as f64 + 3.0,
        "cutter {cutter}"
    );
    let geometry = result.source_cleanup_geometry.unwrap();
    assert_eq!(
        geometry.leaf_boundaries.map(|bounds| bounds.certification),
        Some(CutterCertification::Repaired)
    );
    // Every glyph of the right block stays on the right leaf.
    let right = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!(right.source_region.x <= 840.0);
}

#[test]
fn an_operator_cut_keeps_its_position_and_carries_no_certified_boundaries() {
    let result = analyze_page(&spread(), &options(None, Some(843.0))).unwrap();
    assert!((result.cutter_x.unwrap() - 843.0).abs() < 1e-6);
    assert!(result
        .source_cleanup_geometry
        .unwrap()
        .leaf_boundaries
        .is_none());
}

#[test]
fn sealed_boundaries_replay_without_remeasurement() {
    let mut sealed = options(Some(700.0), None);
    sealed.source_cleanup_geometry = Some(SourceCleanupGeometry {
        schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
        rotation_degrees: OrthogonalRotation::None,
        grid_width_px: WIDTH as u32,
        grid_height_px: HEIGHT as u32,
        leaf_boundaries: Some(CertifiedLeafBoundaries {
            left_end_x_normalized: 686.0 / WIDTH as f64,
            right_start_x_normalized: 714.0 / WIDTH as f64,
            certification: CutterCertification::Kept,
        }),
        vertical_ownership: Vec::new(),
    });
    let image = spread();
    let result = analyze_page(&image, &sealed).unwrap();
    let regions: Vec<_> = result
        .outputs
        .iter()
        .map(|output| output.source_region)
        .collect();
    assert_eq!(regions[0].width, 686.0);
    assert_eq!(regions[1].x, 714.0);
    // The record's empty ownership is a verdict: nothing is owned.
    assert!(result
        .source_cleanup_geometry
        .as_ref()
        .unwrap()
        .vertical_ownership
        .is_empty());
    let auto = clean_page(&image, &sealed, 0).unwrap();
    sealed.layout = LayoutMode::TwoPage;
    let pinned = analyze_page(&image, &sealed).unwrap();
    assert_eq!(
        pinned.source_cleanup_geometry,
        result.source_cleanup_geometry
    );
    assert_eq!(
        pinned
            .outputs
            .iter()
            .map(|leaf| leaf.source_region)
            .collect::<Vec<_>>(),
        regions
    );
    let pinned = clean_page(&image, &sealed, 0).unwrap();
    for (auto, pinned) in auto.outputs.iter().zip(&pinned.outputs) {
        assert_eq!(pinned.metadata.source_region, auto.metadata.source_region);
        assert_eq!(pinned.image.to_gray(), auto.image.to_gray());
    }
    sealed.manual_split_x = options(None, Some(843.0)).manual_split_x;
    let manual = analyze_page(&image, &sealed).unwrap();
    assert!((manual.cutter_x.unwrap() - 843.0).abs() < 1e-6);
    assert!(manual
        .source_cleanup_geometry
        .unwrap()
        .leaf_boundaries
        .is_none());
}

#[test]
fn a_scalar_only_forced_spread_recertifies_the_cut_and_remeasures_the_crop() {
    let image = spread();
    let mut request = options(Some(843.0), None);
    request.layout = LayoutMode::TwoPage;
    let expected = analyze_page(&image, &request).unwrap();
    assert!(expected.cutter_x.unwrap() < 840.0);
    request.automatic_content_boxes.right = Some(crate::domain::options::NormalizedRect {
        x: 0.2,
        y: 0.2,
        width: 0.2,
        height: 0.2,
        rotation: OrthogonalRotation::None,
    });
    let result = analyze_page(&image, &request).unwrap();
    assert_eq!(result.cutter_x, expected.cutter_x);
    assert_eq!(
        result.outputs[1].content_box,
        expected.outputs[1].content_box
    );
}

#[test]
fn explicit_forced_two_page_without_manual_split_certifies_and_repairs_an_unsafe_cut() {
    // Asymmetric spread with no fold shadow and a framed plate starting at x=690,
    // so the forced-two-page midpoint fallback (x=700) lands inside the plate.
    // An explicit Force two-page request without manual_split_x still relies on
    // an automatic cut coordinate and must certify/repair it into clean paper.
    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize| {
        for y in y0..y0 + height {
            for x in x0..x0 + width {
                image.set(x, y, 0);
            }
        }
    };
    // Left text block ending at x=520.
    for row in 0..24 {
        let y = 120 + row * 28;
        for glyph in 0..34 {
            fill(110 + glyph * 12, y, 6, 11);
        }
    }
    // Right bordered plate starting at x=690 (straddling midpoint x=700).
    fill(690, 90, 4, 700);
    fill(690, 90, 600, 4);
    fill(690, 786, 600, 4);
    fill(1286, 90, 4, 700);
    for row in 0..20 {
        let y = 130 + row * 30;
        for glyph in 0..42 {
            fill(720 + glyph * 12, y, 7, 12);
        }
    }
    let mut request = options(None, None);
    request.layout = LayoutMode::TwoPage;
    let result = analyze_page(&image, &request).unwrap();
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    let cutter = result.cutter_x.expect("forced two-page keeps a cutter");
    assert!(
        (520.0 + 6.0..=690.0 - 6.0).contains(&cutter),
        "forced two-page cut sliced near or into the plate border: {cutter}"
    );
    let bounds = result
        .source_cleanup_geometry
        .expect("measured geometry")
        .leaf_boundaries
        .expect("automatic forced-spread cut must be certified");
    assert!(matches!(
        bounds.certification,
        CutterCertification::Kept | CutterCertification::Repaired
    ));
    let right = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!(
        right.source_region.x <= 684.0,
        "right leaf starts too close to or inside the plate border: {:?}",
        right.source_region
    );
}

#[test]
fn explicit_forced_two_page_keeps_split_on_full_bleed_spread_without_withdrawing() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 240);
    for y in 40..HEIGHT - 40 {
        for x in 40..WIDTH - 40 {
            // Full-bleed dark continuous-tone image crossing the entire corridor.
            let shade = (70 + ((x + y) % 25)) as u8;
            image.set(x, y, shade);
        }
    }
    let mut auto_request = options(None, None);
    auto_request.layout = LayoutMode::Auto;
    let auto = analyze_page(&image, &auto_request).unwrap();
    assert_eq!(auto.classification, LayoutClassification::SingleUncutPage);

    let mut forced_request = options(None, None);
    forced_request.layout = LayoutMode::TwoPage;
    let forced = analyze_page(&image, &forced_request).unwrap();
    assert_eq!(forced.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(forced.outputs.len(), 2);
    assert!(forced.cutter_x.is_some());
    assert!(forced
        .source_cleanup_geometry
        .expect("measured geometry")
        .leaf_boundaries
        .is_none());
}

#[test]
fn a_pinned_empty_offcut_with_new_marginal_text_is_kept_whole() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    for y in 100..800 {
        for glyph in 0..50 {
            if (y - 100) % 26 < 11 {
                let x = 120 + glyph * 16;
                image.row_mut(y)[x..x + 8].fill(0);
            }
        }
    }
    let mut request = options(Some(1190.0), None);
    request.layout = LayoutMode::PageWithOffcut;
    assert_eq!(
        analyze_page(&image, &request).unwrap().classification,
        LayoutClassification::PageWithOffcut
    );
    for y in 423..434 {
        image.row_mut(y)[1250..1256].fill(0);
        image.row_mut(y)[1260..1266].fill(0);
    }
    let result = analyze_page(&image, &request).unwrap();
    assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
    assert_eq!(result.outputs[0].source_region.width, WIDTH as f64);
}

#[test]
fn a_fractional_analysis_crop_origin_does_not_move_the_body_landmark() {
    let image = spread();
    let mut request = options(None, Some(703.0));
    request.layout = LayoutMode::TwoPage;
    request.dpi = 300.0;
    let result = analyze_page(&image, &request).unwrap();
    let right = &result.outputs[1];
    // At 150 analysis DPI, the first right-leaf sample is at column 352.
    // The first body glyph begins at analysis column 420.
    assert_eq!(right.source_region.x, 703.0);
    let left = right.print_landmarks.unwrap().body_left.unwrap();
    assert!(
        (left.x_normalized * WIDTH as f64 - 840.0).abs() < 1e-9,
        "{left:?}"
    );
}

fn rail_columns_are_paper(raster: &CleanupRaster, from: usize, scale: f64) -> bool {
    let from = (from as f64 * scale).floor() as usize;
    let rows = (100.0 * scale) as usize..(800.0 * scale) as usize;
    rows.into_iter()
        .all(|y| (from..raster.width()).all(|x| raster.get(x, y) >= 200))
}

#[test]
fn the_owned_rail_is_painted_by_neither_bilevel_nor_grayscale_output() {
    for mode in [OutputMode::Bw, OutputMode::Grayscale] {
        let mut request = options(Some(705.0), None);
        request.crop_content = false;
        request.output_mode = mode;
        let page = clean_page(&spread(), &request, 0).unwrap();
        let left = page
            .outputs
            .iter()
            .find(|output| output.metadata.half == PageHalf::Left)
            .unwrap();
        // A bilevel leaf may be enlarged onto a finer lattice.
        let scale = left.image.width() as f64 / left.metadata.source_region.width;
        assert!(
            rail_columns_are_paper(&left.image, RAIL_X - 2, scale),
            "{mode:?} output kept the rail"
        );
        // The text beside it is untouched.
        let (x, y) = ((123.0 * scale) as usize, (115.0 * scale) as usize);
        assert!(left.image.get(x, y) < 128, "{mode:?} lost a glyph");
    }
}

#[test]
fn a_moved_split_preserves_an_inset_rule_but_cleans_a_rail_meeting_the_scanner_bed() {
    let mut request = options(None, Some(742.0));
    request.crop_content = false;
    request.output_mode = OutputMode::Grayscale;
    for bed in [false, true] {
        let mut image = spread();
        for y in 0..60 {
            image.row_mut(y).fill(if bed { 0 } else { 255 });
            image.row_mut(HEIGHT - 1 - y).fill(255);
        }
        // A frame corner and the scanner bed both widen at the top of the line.
        if !bed {
            image.row_mut(59)[450..RAIL_X + 3].fill(0);
        }
        for y in 410..424 {
            image.row_mut(y)[680..684].fill(0);
            image.row_mut(y)[689..692].fill(0);
        }
        let page = clean_page(&image, &request, 0).unwrap();
        let left = &page.outputs[0];
        assert_eq!(dark(left, RAIL_X + 1, 300), !bed);
        assert!(dark(left, 682, 416) && dark(left, 690, 416));
    }
}

#[test]
fn bw_detail_zoom_replays_the_base_leafs_owned_rail() {
    check_detail_rail(OutputMode::Bw);
}

#[test]
fn tonal_detail_zoom_keeps_the_cleaned_rail_and_the_neighboring_print() {
    check_detail_rail(OutputMode::Grayscale);
    check_detail_rail(OutputMode::Color);
}

fn check_detail_rail(mode: OutputMode) {
    use crate::engine::render::*;
    use crate::protocol::manifest_v3::DetailPixelRect;

    let as_color = |gray: &GrayImage| {
        (mode == OutputMode::Color).then(|| {
            let mut rgb = scan_primitives::RgbImage::new(gray.width(), gray.height(), [255; 3]);
            for y in 0..gray.height() {
                for x in 0..gray.width() {
                    rgb.set(x, y, [gray.get(x, y); 3]);
                }
            }
            rgb
        })
    };
    let image = spread();
    let color = as_color(&image);
    let mut base_options = options(Some(711.0), None);
    base_options.output_mode = mode;
    base_options.crop_content = false;
    base_options.normalize_illumination = false;
    base_options.manual_skew_degrees = Some(0.0);
    let base = clean_page_with_color_and_calibration_config(
        &image,
        color.as_ref(),
        None,
        None,
        None,
        &base_options,
        0,
        CalibrationConfig::default(),
        None,
        PageRenderPolicy {
            enlarge_bilevel: false,
            ..PageRenderPolicy::COMPLETE
        },
        &mut PageStageTimings::default(),
    )
    .unwrap()
    .outputs
    .remove(0);
    assert_eq!(base.metadata.half, PageHalf::Left);
    assert_eq!(base.image.get(RAIL_X, 140), 255);
    assert_eq!(image.get(RAIL_X, 140), 0);
    if let Some(rgb) = &base.color_image {
        assert_eq!(rgb.get(RAIL_X, 140), [255; 3]);
    }
    let rect = DetailPixelRect {
        x_px: 1000.0,
        y_px: 200.0,
        width_px: 420.0,
        height_px: 160.0,
    };
    let plan = DetailRenderGeometry {
        source_crop: rect.clone(),
        render_region: rect.clone(),
        sampled_region: rect.clone(),
        full_source_width_px: WIDTH * 2,
        full_source_height_px: HEIGHT * 2,
        scale: 2.0,
    };
    let mut detail_source = GrayImage::new(420, 160, 255);
    for y in 0..160 {
        for x in 0..420 {
            detail_source.set(x, y, image.get(500 + x / 2, 100 + y / 2));
        }
    }
    let detail_color = as_color(&detail_source);
    let base_gray = base.image.to_gray();
    let detail = clean_detail_page_with_color(
        DetailRenderSources {
            source_crop: &detail_source,
            color_source_crop: detail_color.as_ref(),
            base_source: &image,
            base_color_source: color.as_ref(),
            base_cleaned: (mode != OutputMode::Bw)
                .then_some((base_gray.as_ref(), base.color_image.as_ref())),
        },
        &CleanupOptions {
            dpi: 300.0,
            ..base_options
        },
        0,
        &plan,
        &base.metadata,
        &mut PageStageTimings::default(),
    )
    .unwrap()
    .outputs
    .remove(0);
    assert_eq!(detail.metadata.output_mode, mode);
    if mode == OutputMode::Bw {
        assert!(matches!(detail.image, CleanupRaster::Bilevel(_)));
    }
    let pixel = |x, y| {
        if mode == OutputMode::Color {
            detail.color_image.as_ref().unwrap().get(x, y)
        } else {
            [detail.image.get(x, y); 3]
        }
    };
    let rail = 2 * (RAIL_X - 500);
    for y in 20..140 {
        assert!((rail..rail + 6).all(|x| pixel(x, y) == [255; 3]));
    }
    assert_eq!(pixel(99, 30), [0; 3]);
}

#[test]
fn tonal_and_mixed_rendering_resample_owned_taps_as_local_paper() {
    use crate::domain::options::{NormalizedZonePoint, NormalizedZonePolygon, PictureZone};
    use crate::engine::render::clean_page_with_color;
    use scan_primitives::{Point, RgbImage};

    let (width, height) = (360, 460);
    let (left, right) = (179, 182);
    let mut gray = GrayImage::new(width, height, 245);
    let mut color = RgbImage::new(width, height, [245; 3]);
    for y in 60..390 {
        for x in 110..245 {
            gray.set(x, y, 176);
            color.set(x, y, [153, 177, 212]);
        }
    }
    // Preserve a real mark just beyond the ribbon's outward rounding.
    for y in 190..240 {
        gray.set(right + 1, y, 80);
        color.set(right + 1, y, [45, 84, 131]);
    }
    let mut with_rail = gray.clone();
    let mut color_with_rail = color.clone();
    for y in 90..350 {
        for x in left..right {
            with_rail.set(x, y, 0);
            color_with_rail.set(x, y, [0; 3]);
        }
    }
    let geometry = SourceCleanupGeometry {
        schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
        rotation_degrees: OrthogonalRotation::None,
        grid_width_px: width as u32,
        grid_height_px: height as u32,
        leaf_boundaries: None,
        vertical_ownership: vec![encode_ribbon(&[90, 349].map(|y| Knot {
            y: quantize_row(y, height),
            left: quantize_left(left, width),
            right: quantize_right(right, width),
        }))],
    };
    for mode in [OutputMode::Grayscale, OutputMode::Color, OutputMode::Mixed] {
        let mut request = CleanupOptions {
            output_mode: mode,
            layout: LayoutMode::Single,
            dpi: 150.0,
            manual_skew_degrees: Some(1.2),
            normalize_illumination: false,
            crop_content: false,
            match_page_size: false,
            ..CleanupOptions::default()
        };
        request.manual_zones.picture.push(PictureZone {
            polygon: NormalizedZonePolygon {
                points: [(0.31, 0.15), (0.67, 0.15), (0.67, 0.83), (0.31, 0.83)]
                    .into_iter()
                    .map(|(x, y)| NormalizedZonePoint { x, y })
                    .collect(),
                rotation: OrthogonalRotation::None,
            },
            layer: Default::default(),
        });
        let expected = clean_page_with_color(&gray, Some(&color), &request, 0)
            .unwrap()
            .outputs
            .remove(0);
        request.source_cleanup_geometry = Some(geometry.clone());
        let actual = clean_page_with_color(&with_rail, Some(&color_with_rail), &request, 0)
            .unwrap()
            .outputs
            .remove(0);
        assert_eq!(actual.metadata.output_mode, mode);
        let forward = actual.metadata.forward_transform.unwrap();
        // Compare around the skewed rail and the adjacent printed mark.
        for y in 185..240 {
            for x in left - 3..right + 4 {
                let point = forward.apply(Point::new(x as f64, y as f64));
                let (x, y) = (point.x.round() as usize, point.y.round() as usize);
                assert_eq!(
                    actual.image.get(x, y),
                    expected.image.get(x, y),
                    "{mode:?} at {x},{y}"
                );
                if let (Some(actual), Some(expected)) = (&actual.color_image, &expected.color_image)
                {
                    assert_eq!(actual.get(x, y), expected.get(x, y), "{mode:?} at {x},{y}");
                }
                if mode == OutputMode::Mixed {
                    let actual = actual.mixed_layers.as_ref().unwrap();
                    let expected = expected.mixed_layers.as_ref().unwrap();
                    assert_eq!(actual.background.get(x, y), expected.background.get(x, y));
                    assert_eq!(
                        actual.foreground_mask.get(x, y),
                        expected.foreground_mask.get(x, y)
                    );
                }
            }
        }
    }
}

#[test]
fn a_variable_width_binding_shadow_with_specks_keeps_the_certified_cut_on_the_fold() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize, value: u8| {
        for y in y0..(y0 + height).min(HEIGHT) {
            for x in x0..(x0 + width).min(WIDTH) {
                image.set(x, y, value);
            }
        }
    };
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..40 {
            fill(120 + glyph * 11, y, 6, 11, 0);
            fill(840 + glyph * 11, y, 6, 11, 0);
        }
    }
    // Smoothly varying curved binding shadow (24..44 px wide) with hard black
    // JBIG2-like speckles embedded across the full page height.
    for y in 0..HEIGHT {
        let swell = ((y as f64 / HEIGHT as f64) * std::f64::consts::PI).sin();
        let half_w = (12.0 + 10.0 * swell).round() as usize;
        fill(RAIL_X - half_w, y, half_w * 2 + 1, 1, 198);
        if (y % 13) < 5 {
            fill(RAIL_X - 6 + ((y * 5) % 12), y, 3, 1, 0);
        }
    }

    let result = analyze_page(&image, &options(Some(RAIL_X as f64), None)).unwrap();
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    let geometry = result.source_cleanup_geometry.expect("measured geometry");
    assert!(!geometry.vertical_ownership.is_empty());
    let boundaries = geometry
        .leaf_boundaries
        .expect("spread cut must carry leaf boundaries");
    assert!(
        matches!(
            boundaries.certification,
            CutterCertification::Kept | CutterCertification::FoldCollapsed
        ),
        "spine shadow speckles pushed the cut off the fold: cert={:?} cutter={:?}",
        boundaries.certification,
        result.cutter_x
    );
    let cutter_x = result.cutter_x.expect("spread must report cutter_x");
    assert!(
        (cutter_x - RAIL_X as f64).abs() <= 20.0,
        "certified cut drifted away from fold ({RAIL_X}): {cutter_x}"
    );
    let left = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Left)
        .unwrap();
    let right = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!(
        left.content_box.unwrap().right() < (RAIL_X - 40) as f64,
        "left content box swallowed the spine shadow: {:?}",
        left.content_box
    );
    assert!(
        right.content_box.unwrap().x > 80.0,
        "right content box swallowed the spine shadow: {:?}",
        right.content_box
    );
}

#[test]
fn an_off_centre_binding_spine_on_a_short_leaf_spread_is_owned_via_fold_hint() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize, value: u8| {
        for y in y0..(y0 + height).min(HEIGHT) {
            for x in x0..(x0 + width).min(WIDTH) {
                image.set(x, y, value);
            }
        }
    };
    // Short left leaf (TOC-like) + full right leaf, with a partial-height pale
    // spine + upper black crust shifted off-centre at x = 768 (beyond
    // width * 0.5 + 0.035 * width = 749) so decision_x/whitespace_x land far
    // left of the spine while fold_x locates it.
    for row in 0..8 {
        let y = 80 + row * 26;
        for glyph in 0..38 {
            fill(100 + glyph * 11, y, 6, 11, 0);
        }
    }
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..38 {
            fill(860 + glyph * 11, y, 6, 11, 0);
        }
    }
    let spine_x = 768usize;
    fill(spine_x - 12, 0, 26, 620, 212);
    for y in 0..240 {
        if (y % 5) < 3 {
            fill(spine_x - 4 + ((y * 3) % 8), y, 4, 1, 0);
        }
    }

    let result = analyze_page(&image, &options(None, None)).unwrap();
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    let corridor_half = (0.035 * WIDTH as f64).max(8.0 * 150.0 / 25.4);
    let spine = spine_x as f64;
    assert!(
        result.split_diagnostics.fold_score > 0.0
            && (result.split_diagnostics.fold_x - spine).abs() <= corridor_half,
        "fixture must locate the spine via fold_x (fold_x={}, fold_score={})",
        result.split_diagnostics.fold_x,
        result.split_diagnostics.fold_score
    );
    assert!(
        (result.split_diagnostics.decision_x - spine).abs() > corridor_half
            && (result.split_diagnostics.whitespace_x - spine).abs() > corridor_half
            && (result.cutter_x.unwrap_or(0.0) - spine).abs() > corridor_half
            && (WIDTH as f64 * 0.5 - spine).abs() > corridor_half,
        "fixture must keep the spine outside all non-fold corridors: cutter={:?} decision={} ws={} fold={}",
        result.cutter_x,
        result.split_diagnostics.decision_x,
        result.split_diagnostics.whitespace_x,
        result.split_diagnostics.fold_x
    );
    let geometry = result.source_cleanup_geometry.expect("measured geometry");
    assert!(
        !geometry.vertical_ownership.is_empty(),
        "off-centre spine at x={spine_x} must be owned via fold_x hint"
    );
    let right = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    let right_box = right.content_box.expect("right leaf content box");
    let right_start = geometry
        .leaf_boundaries
        .map_or(result.cutter_x.unwrap_or(0.0), |b| {
            b.right_start_x_normalized * WIDTH as f64
        });
    assert!(
        right_start + right_box.x > (spine_x + 30) as f64,
        "right content box swallowed the off-centre spine crust: right_start={right_start} box={right_box:?}"
    );
}

#[test]
fn binding_hints_includes_scored_fold_x_and_skips_unscored() {
    use crate::split::{
        LayoutDecisionBasis, ReconciliationMetadata, SplitDiagnostics, SplitResult,
    };

    let mut split = SplitResult {
        classification: LayoutClassification::TwoPageSpread,
        confidence: 1.0,
        cutter_x: Some(807.0),
        pages: Vec::new(),
        split_seam: None,
        diagnostics: SplitDiagnostics {
            decision_x: 807.0,
            whitespace_x: 806.5,
            fold_x: 880.0,
            fold_score: 1.0,
            ..SplitDiagnostics::default()
        },
        reconciliation: ReconciliationMetadata {
            tier1_verdict: LayoutClassification::TwoPageSpread,
            reconciled: false,
            cluster_agreement: 1.0,
        },
        decision_basis: LayoutDecisionBasis::LocalEvidence,
        cohort_conflict: None,
        suggested_keep_half: None,
        physical_fold: None,
    };
    let options = CleanupOptions::default();

    let scored = super::binding_hints(&split, 1.0, 1652, 1180, &options);
    assert!(
        scored.iter().any(|&hint| (hint - 880.0).abs() < 1e-6),
        "scored fold_x must be included in binding_hints: {scored:?}"
    );

    split.diagnostics.fold_score = 0.0;
    let unscored = super::binding_hints(&split, 1.0, 1652, 1180, &options);
    assert!(
        unscored.iter().all(|&hint| (hint - 880.0).abs() > 1.0),
        "rejected fold_x with fold_score == 0 must not be included: {unscored:?}"
    );
}

#[test]
fn moving_the_divider_by_hand_keeps_off_centre_binding_spine_owned_and_boxes_tight() {
    use crate::split::LayoutDecisionBasis;

    let mut image = GrayImage::new(WIDTH, HEIGHT, 255);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize, value: u8| {
        for y in y0..(y0 + height).min(HEIGHT) {
            for x in x0..(x0 + width).min(WIDTH) {
                image.set(x, y, value);
            }
        }
    };
    for row in 0..8 {
        let y = 80 + row * 26;
        for glyph in 0..38 {
            fill(100 + glyph * 11, y, 6, 11, 0);
        }
    }
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..38 {
            fill(860 + glyph * 11, y, 6, 11, 0);
        }
    }
    let spine_x = 768usize;
    fill(spine_x - 12, 0, 26, 620, 212);
    for y in 0..240 {
        if (y % 5) < 3 {
            fill(spine_x - 4 + ((y * 3) % 8), y, 4, 1, 0);
        }
    }

    let moved_cut = 640.0;
    let result = analyze_page(&image, &options(None, Some(moved_cut))).unwrap();
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(result.decision_basis, LayoutDecisionBasis::ExplicitOverride);
    assert!((result.cutter_x.unwrap() - moved_cut).abs() < 1e-6);

    let corridor_half = (0.035 * WIDTH as f64).max(8.0 * 150.0 / 25.4);
    assert!(
        result.split_diagnostics.fold_score > 0.0
            && (result.split_diagnostics.fold_x - spine_x as f64).abs() <= corridor_half,
        "manual split lost the physical fold line: fold_x={} fold_score={}",
        result.split_diagnostics.fold_x,
        result.split_diagnostics.fold_score
    );
    let geometry = result.source_cleanup_geometry.expect("measured geometry");
    assert!(
        geometry.leaf_boundaries.is_none(),
        "manual split must not seal automatic leaf boundaries"
    );
    assert!(
        !geometry.vertical_ownership.is_empty(),
        "off-centre spine at x={spine_x} must stay owned after moving the divider"
    );

    let right = result
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!(
        (right.source_region.x - moved_cut).abs() < 1e-6,
        "right leaf must begin at the operator cut, not the automatic fold: {:?}",
        right.source_region
    );
    let right_box = right.content_box.expect("right leaf content box");
    assert!(
        right.source_region.x + right_box.x > (spine_x + 30) as f64,
        "moving the divider let the off-centre spine loosen the right content box: region={:?} box={right_box:?}",
        right.source_region
    );

    // KeepLeft with a manual divider past the off-centre spine keeps the spine
    // owned and keeps the left leaf's content box tight.
    let mut keep_left_opts = options(None, Some(820.0));
    keep_left_opts.layout = LayoutMode::KeepLeft;
    let keep_left = analyze_page(&image, &keep_left_opts).unwrap();
    assert_eq!(
        keep_left.classification,
        LayoutClassification::PageWithOffcut
    );
    assert!((keep_left.outputs[0].source_region.width - 820.0).abs() < 1e-6);
    assert!(
        keep_left.outputs[0].content_box.unwrap().right() < (spine_x - 30) as f64,
        "KeepLeft manual divider let the off-centre spine loosen the left box: {:?}",
        keep_left.outputs[0].content_box
    );

    // Real print standing between the operator's cut and the physical fold
    // stays inside the leaf and inside its content box.
    let mut with_margin_note = image.clone();
    for row in 0..4 {
        let y = 320 + row * 18;
        for glyph in 0..4 {
            for dy in 0..11 {
                for dx in 0..6 {
                    with_margin_note.set(680 + glyph * 10 + dx, y + dy, 0);
                }
            }
        }
    }
    let with_note = analyze_page(&with_margin_note, &options(None, Some(moved_cut))).unwrap();
    let note_right = with_note
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!((note_right.source_region.x - moved_cut).abs() < 1e-6);
    let note_box = note_right.content_box.expect("right content box");
    assert!(
        note_right.source_region.x + note_box.x <= 684.0,
        "print between the operator cut and the fold was dropped: region={:?} box={note_box:?}",
        note_right.source_region
    );
}

#[test]
fn moving_the_divider_by_hand_keeps_clean_tonal_fold_out_of_box_and_protects_crossing_print() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 245);
    let mut fill = |x0: usize, y0: usize, width: usize, height: usize, value: u8| {
        for y in y0..(y0 + height).min(HEIGHT) {
            for x in x0..(x0 + width).min(WIDTH) {
                image.set(x, y, value);
            }
        }
    };
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..40 {
            fill(120 + glyph * 11, y, 6, 11, 10);
            fill(840 + glyph * 11, y, 6, 11, 10);
        }
    }
    // Wide gradual tonal fold shadow centered at x=700 (69 px wide, > 10 mm
    // vertical-track limit at 150 DPI) dipping smoothly from 245 to 110.
    let fold_center = 700usize;
    let half_w = 34usize;
    for y in 0..HEIGHT {
        for x in (fold_center - half_w)..=(fold_center + half_w) {
            let dist = x.abs_diff(fold_center) as f64 / half_w as f64;
            let value = (110.0 + 135.0 * dist).round().clamp(110.0, 245.0) as u8;
            image.set(x, y, value);
        }
    }

    let scanned = analyze_page(&image, &options(None, None)).unwrap();
    assert_eq!(scanned.classification, LayoutClassification::TwoPageSpread);
    let scanned_right = scanned
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    let scanned_right_left = scanned_right.source_region.x + scanned_right.content_box.unwrap().x;
    assert!(
        scanned_right_left > 800.0,
        "baseline scanned right box should clear the tonal fold: {scanned_right_left}"
    );

    // Move the divider left of the tonal fold so the fold lies inside the right leaf.
    let moved_cut = 620.0;
    let moved = analyze_page(&image, &options(None, Some(moved_cut))).unwrap();
    let moved_right = moved
        .outputs
        .iter()
        .find(|output| output.half == PageHalf::Right)
        .unwrap();
    assert!((moved_right.source_region.x - moved_cut).abs() < 1e-6);
    let moved_right_left = moved_right.source_region.x + moved_right.content_box.unwrap().x;
    assert!(
        moved_right_left > 800.0,
        "clean tonal fold loosened right content box after hand move: moved_right_left={moved_right_left} region={:?} box={:?}",
        moved_right.source_region,
        moved_right.content_box
    );

    // KeepLeft with a manual divider right of the tonal fold also excludes the clean fold.
    let mut keep_left_opts = options(None, Some(780.0));
    keep_left_opts.layout = LayoutMode::KeepLeft;
    let keep_left = analyze_page(&image, &keep_left_opts).unwrap();
    assert!((keep_left.outputs[0].source_region.width - 780.0).abs() < 1e-6);
    assert!(
        keep_left.outputs[0].content_box.unwrap().right() < 600.0,
        "clean tonal fold loosened KeepLeft content box: {:?}",
        keep_left.outputs[0].content_box
    );

    // Count actual printed samples after cropping and rendering. A note is
    // darker than its local paper even when it is lighter than a dark spine.
    for (start, pitch) in [(649, 10), (688, 9)] {
        for value in [0, 78] {
            let mut marked = image.clone();
            let mut samples = Vec::new();
            for row in 0..3 {
                for glyph in 0..4 {
                    for dy in 0..11 {
                        for dx in 0..6 {
                            let x = start + glyph * pitch + dx;
                            let y = 380 + row * 18 + dy;
                            marked.set(x, y, value);
                            samples.push((x, y));
                        }
                    }
                }
            }
            let mut opts = options(None, Some(moved_cut));
            opts.manual_skew_degrees = Some(0.0);
            opts.margins_mm = None;
            opts.margins_pixels = Some([0.; 4]);
            let result = clean_page(&marked, &opts, 0).unwrap();
            let right = &result.outputs[1];
            let region = right.metadata.source_region;
            assert_eq!(region.x, moved_cut);
            let crop = right.metadata.crop_rect;
            assert!(crop.x + region.x <= start as f64);
            let raster = &right.image;
            for (x, y) in samples {
                let u = (x as f64 + 0.5 - region.x - crop.x) * raster.width() as f64 / crop.width;
                let v = (y as f64 + 0.5 - crop.y) * raster.height() as f64 / crop.height;
                assert!(
                    u >= 0.0
                        && v >= 0.0
                        && u < raster.width() as f64
                        && v < raster.height() as f64
                        && raster.get(u as usize, v as usize) < 128,
                    "lost ink at ({x},{y}) level {value}"
                );
            }
        }
    }
}

#[test]
fn a_hand_set_divider_beside_a_shadowed_fold_cleans_gutter_and_keeps_bw_mode_and_margin_print() {
    use crate::engine::render::{
        clean_page_with_color_and_document_prior_cancellable, PageStageTimings,
    };
    use std::sync::atomic::AtomicBool;

    let fold_x = 750usize;
    let mut bg = GrayImage::new(WIDTH, HEIGHT, 248);
    // Smooth tonal binding shadow centered at x = 750 (~53 px wide in the body,
    // flaring to ~79 px wide in the bottom 18% of the sheet).
    for y in 0..HEIGHT {
        let (left, right) = if y >= 740 {
            (fold_x - 30, fold_x + 48)
        } else {
            (fold_x - 26, fold_x + 26)
        };
        for x in left..=right {
            let half = ((right - left) as f64 * 0.5).max(1.0);
            let center = (left + right) as f64 * 0.5;
            let dist = ((x as f64 - center).abs() / half).min(1.0);
            let value = (182.0 + 52.0 * dist).round() as u8;
            bg.set(x, y, value);
        }
    }
    let mut image = bg.clone();
    let fill = |img: &mut GrayImage, x0: usize, y0: usize, w: usize, h: usize, value: u8| {
        for y in y0..(y0 + h).min(HEIGHT) {
            for x in x0..(x0 + w).min(WIDTH) {
                img.set(x, y, value);
            }
        }
    };
    // Left and right page text blocks.
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..40 {
            fill(&mut image, 120 + glyph * 11, y, 6, 11, 0);
            fill(&mut image, 920 + glyph * 11, y, 6, 11, 0);
        }
    }
    // Hard dark spine specks embedded in the shadow body and inside the wide
    // bottom tail flare.
    for y in (40..720).step_by(15) {
        fill(&mut image, fold_x - 4 + ((y * 3) % 8), y, 3, 5, 0);
    }
    fill(&mut image, fold_x + 10, 888, 3, 5, 0);

    // Offset broken thin vertical scanner line beside the fold at x = 714..715
    // with sparse fading tips, an intermediate dot and a bottom edge cap.
    let line_x = 714usize;
    for y in 480usize..680 {
        let lit = if (515..645).contains(&y) {
            !y.is_multiple_of(5)
        } else {
            y.is_multiple_of(4)
        };
        if lit {
            fill(&mut image, line_x, y, 2, 1, 0);
        }
    }
    fill(&mut image, line_x, 790, 2, 2, 0);
    fill(&mut image, line_x, 884, 2, 7, 0);

    let run = |src: &GrayImage, manual_cut: Option<f64>| {
        let mut opts = options(None, manual_cut);
        opts.output_mode = OutputMode::Auto;
        opts.trusted_mrc_source_available = true;
        opts.manual_skew_degrees = Some(0.0);
        opts.margins_mm = None;
        opts.margins_pixels = Some([0.0; 4]);
        let cancel = AtomicBool::new(false);
        let mut timings = PageStageTimings::default();
        clean_page_with_color_and_document_prior_cancellable(
            src,
            None,
            None,
            None,
            Some(&bg),
            &opts,
            0,
            None,
            false,
            true,
            false,
            false,
            false,
            &mut timings,
            &cancel,
        )
        .unwrap()
    };

    // Test auto, ~4.5% left (686), ~8.6% left (630), and ~4.5% right (814) of fold.
    for manual_cut in [None, Some(686.0), Some(630.0), Some(814.0)] {
        let result = run(&image, manual_cut);
        assert_eq!(result.outputs.len(), 2, "cut={manual_cut:?}");
        for output in &result.outputs {
            assert_eq!(
                output.metadata.output_mode,
                OutputMode::Bw,
                "cut={manual_cut:?} half={:?} falsely left B&W mode",
                output.metadata.half
            );
            // Count any dark pixel in the gutter corridor (source x in [704..806])
            // that survived into the rendered leaf.
            let region = output.metadata.source_region;
            let crop = output.metadata.crop_rect;
            let raster = &output.image;
            let mut surviving_gutter_ink = 0usize;
            for sy in 0..HEIGHT {
                for sx in 704..=806 {
                    let u = (sx as f64 + 0.5 - region.x - crop.x) * raster.width() as f64
                        / crop.width.max(1.0);
                    let v =
                        (sy as f64 + 0.5 - crop.y) * raster.height() as f64 / crop.height.max(1.0);
                    if u >= 0.0
                        && v >= 0.0
                        && u < raster.width() as f64
                        && v < raster.height() as f64
                        && raster.get(u as usize, v as usize) < 128
                    {
                        surviving_gutter_ink += 1;
                    }
                }
            }
            assert_eq!(
                surviving_gutter_ink, 0,
                "cut={manual_cut:?} half={:?} leaked {surviving_gutter_ink} gutter pixels",
                output.metadata.half
            );
        }
        let left_box = result.outputs[0].metadata.crop_rect;
        let right_region = result.outputs[1].metadata.source_region;
        let right_box = result.outputs[1].metadata.crop_rect;
        assert!(
            left_box.right() < 600.0,
            "cut={manual_cut:?} left crop swallowed gutter: {left_box:?}"
        );
        assert!(
            right_region.x + right_box.x > 880.0,
            "cut={manual_cut:?} right crop swallowed gutter: region={right_region:?} crop={right_box:?}"
        );
    }

    // Real print standing between a hand-set divider (630) and the physical
    // fold (750) stays intact while the fold shadow and scanner line are cleaned.
    let mut with_print = image.clone();
    let mut print_samples = Vec::new();
    for row in 0..3 {
        for glyph in 0..4 {
            for dy in 0..11 {
                for dx in 0..6 {
                    let x = 648 + glyph * 10 + dx;
                    let y = 380 + row * 18 + dy;
                    with_print.set(x, y, 0);
                    print_samples.push((x, y));
                }
            }
        }
    }
    let result = run(&with_print, Some(630.0));
    let right = &result.outputs[1];
    assert_eq!(right.metadata.output_mode, OutputMode::Bw);
    let region = right.metadata.source_region;
    let crop = right.metadata.crop_rect;
    let raster = &right.image;
    assert!(
        region.x + crop.x <= 650.0,
        "margin print between divider and fold was cropped out: region={region:?} crop={crop:?}"
    );
    for (x, y) in print_samples {
        let u = (x as f64 + 0.5 - region.x - crop.x) * raster.width() as f64 / crop.width;
        let v = (y as f64 + 0.5 - crop.y) * raster.height() as f64 / crop.height;
        assert!(
            u >= 0.0
                && v >= 0.0
                && u < raster.width() as f64
                && v < raster.height() as f64
                && raster.get(u as usize, v as usize) < 128,
            "lost real print between divider and fold at ({x},{y})"
        );
    }
    let mut surviving_gutter_ink = 0usize;
    for sy in 0..HEIGHT {
        for sx in 704..=806 {
            let u = (sx as f64 + 0.5 - region.x - crop.x) * raster.width() as f64 / crop.width;
            let v = (sy as f64 + 0.5 - crop.y) * raster.height() as f64 / crop.height;
            if u >= 0.0
                && v >= 0.0
                && u < raster.width() as f64
                && v < raster.height() as f64
                && raster.get(u as usize, v as usize) < 128
            {
                surviving_gutter_ink += 1;
            }
        }
    }
    assert_eq!(
        surviving_gutter_ink, 0,
        "gutter dirt survived beside retained margin print: {surviving_gutter_ink}"
    );
}

#[test]
fn moving_the_divider_preserves_uncertain_ink_in_fold_band_and_replays_identical_pixels() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 245);
    let fill = |img: &mut GrayImage, x0: usize, y0: usize, w: usize, h: usize, value: u8| {
        for y in y0..(y0 + h).min(HEIGHT) {
            for x in x0..(x0 + w).min(WIDTH) {
                img.set(x, y, value);
            }
        }
    };
    for row in 0..26 {
        let y = 110 + row * 26;
        for glyph in 0..40 {
            fill(&mut image, 120 + glyph * 11, y, 6, 11, 10);
            fill(&mut image, 840 + glyph * 11, y, 6, 11, 10);
        }
    }
    // Wide gradual tonal fold shadow centered at x=700 (85 px wide, with a
    // > 10 mm shaded body exceeding MAX_BINDING_RUN_MM so vertical_tracks does
    // not own it). own_tonal_fold certifies the smooth shading for the cutter,
    // so ProtectedSupport::clean passes even with uncertain marks inside the
    // fold band; blanket band ownership previously erased both marks and
    // diverged on SourceCleanupGeometry replay.
    let fold_center = 700usize;
    let half_w = 42usize;
    for y in 0..HEIGHT {
        for x in (fold_center - half_w)..=(fold_center + half_w) {
            let d = x.abs_diff(fold_center);
            let value = if d <= 20 {
                160.0 + (d as f64) * 0.5
            } else {
                170.0 + ((d - 20) as f64 / (half_w - 20) as f64) * 75.0
            };
            image.set(x, y, value.round().clamp(160.0, 245.0) as u8);
        }
    }

    // Place two marks inside the physical fold band [658..=742] that
    // ProtectedSupport::measure omits as uncertain:
    // 1. A faint noncompact diagonal pen stroke (spans 48 px > MAX_COMPACT_GLYPH_MM,
    //    lighter than global threshold, not compact).
    let mut pen_samples = Vec::new();
    for step in 0..48usize {
        let x = 716 + step / 4;
        let y = 260 + step;
        let bg = image.get(x, y);
        let stroke = bg.saturating_sub(40);
        for dx in 0..2 {
            image.set(x + dx, y, stroke);
        }
        pen_samples.push((x, y));
    }
    // 2. An isolated small printed sign (2x1 dark mark: area <= speck_area and
    //    smaller than glyph_floor, far from any compact glyph).
    let sign_x = 720usize;
    let sign_y = 520usize;
    fill(&mut image, sign_x, sign_y, 2, 1, 10);

    let moved_cut = 620.0;
    let mut opts = options(None, Some(moved_cut));
    opts.output_mode = OutputMode::Grayscale;
    opts.crop_content = false;
    opts.despeckle = false;
    opts.manual_skew_degrees = Some(0.0);
    opts.margins_mm = None;
    opts.margins_pixels = Some([0.0; 4]);

    let analysis = analyze_page(&image, &opts).unwrap();
    let geometry = analysis
        .source_cleanup_geometry
        .clone()
        .expect("measured source cleanup geometry");
    let ownership =
        crate::edge_artifacts::vertical_tracks::VerticalOwnership::from_ribbons(geometry.ribbons())
            .mask(WIDTH, HEIGHT);
    for &(x, y) in &pen_samples {
        assert!(
            !ownership.get(x, y),
            "faint noncompact pen stroke at ({x},{y}) must not be owned by fold ribbons"
        );
    }
    for dx in 0..2 {
        assert!(
            !ownership.get(sign_x + dx, sign_y),
            "isolated small printed sign at ({},{sign_y}) must not be owned by fold ribbons",
            sign_x + dx
        );
    }

    let first = clean_page(&image, &opts, 0).unwrap();
    let right = &first.outputs[1];
    let right_gray = right.image.to_gray();
    let right_gray_ref = right_gray.as_ref();
    let rx = right.metadata.source_region.x as usize;
    let darkest_pen = pen_samples
        .iter()
        .map(|&(x, y)| right_gray_ref.get(x - rx, y))
        .min()
        .unwrap();
    assert!(
        darkest_pen < 225,
        "faint noncompact pen stroke inside fold band was erased (min gray={darkest_pen})"
    );

    // Replaying the serialized SourceCleanupGeometry must remove the exact same
    // pixels as the measuring pass.
    let mut replay_opts = opts.clone();
    replay_opts.source_cleanup_geometry = Some(geometry.clone());
    let replayed = clean_page(&image, &replay_opts, 0).unwrap();
    assert_eq!(first.outputs.len(), replayed.outputs.len());
    for (a, b) in first.outputs.iter().zip(&replayed.outputs) {
        let ag = a.image.to_gray();
        let bg = b.image.to_gray();
        assert_eq!((ag.width(), ag.height()), (bg.width(), bg.height()));
        for y in 0..ag.height() {
            assert_eq!(
                ag.row(y),
                bg.row(y),
                "sealed SourceCleanupGeometry replay diverged at row {y} for half {:?}",
                a.metadata.half
            );
        }
    }

    // In B&W output without despeckle, the isolated 2x1 dark printed sign
    // omitted by ProtectedSupport::measure also survives intact and replays
    // identically (blanket band ownership previously whitened it).
    let mut bw_opts = opts.clone();
    bw_opts.output_mode = OutputMode::Bw;
    let bw_first = clean_page(&image, &bw_opts, 0).unwrap();
    let bw_right = &bw_first.outputs[1];
    let bw_gray = bw_right.image.to_gray();
    let bw_region = bw_right.metadata.source_region;
    let bw_crop = bw_right.metadata.crop_rect;
    let darkest_sign = (0..2)
        .map(|dx| {
            let u = ((sign_x + dx) as f64 + 0.5 - bw_region.x - bw_crop.x) * bw_gray.width() as f64
                / bw_crop.width;
            let v = (sign_y as f64 + 0.5 - bw_crop.y) * bw_gray.height() as f64 / bw_crop.height;
            bw_gray.get(u as usize, v as usize)
        })
        .min()
        .unwrap();
    assert!(
        darkest_sign < 128,
        "isolated small printed sign inside fold band was erased in B&W (min gray={darkest_sign})"
    );
    let mut bw_replay_opts = bw_opts;
    bw_replay_opts.source_cleanup_geometry = Some(geometry);
    let bw_replayed = clean_page(&image, &bw_replay_opts, 0).unwrap();
    for (a, b) in bw_first.outputs.iter().zip(&bw_replayed.outputs) {
        let ag = a.image.to_gray();
        let bg = b.image.to_gray();
        assert_eq!((ag.width(), ag.height()), (bg.width(), bg.height()));
        for y in 0..ag.height() {
            assert_eq!(ag.row(y), bg.row(y));
        }
    }
}

use crate::domain::source_geometry::rasterize_ribbons;
use crate::split::{observed_spread_at, single_page, DocumentPrior, SplitResult};
use scan_primitives::BinaryImage;

use crate::engine::render::{
    analyze_page_with_document_prior, clean_page_with_color_and_document_prior, CleanupResult,
};
use crate::split::FoldBand;
use LayoutClassification::{PageWithOffcut, SingleUncutPage, TwoPageSpread};
use LayoutMode::{Auto, Single, TwoPage};

// Each row callback adds scanner ink and authored marks independently.
fn sheet(w: usize, h: usize, mut draw: impl FnMut(usize, &mut [u8])) -> GrayImage {
    let mut image = GrayImage::new(w, h, 255);
    for y in 0..h {
        draw(y, image.row_mut(y));
    }
    image
}

fn blocks(row: &mut [u8], left: usize, right: usize, n: usize) {
    for i in 0..n {
        for x in [left - i * 12, right + i * 12] {
            row[x..x + 6].fill(0);
        }
    }
}

fn dense(slope: f64, width: usize) -> GrayImage {
    sheet(1200, 800, |y, row| {
        let l = (600. + slope * (y as f64 - 400.)).round() as usize - width / 2;
        row[l..l + width].fill(0);
        if y % 23 < 11 {
            blocks(row, l - 8, l + width + 2, 40);
        }
    })
}

fn newspaper() -> GrayImage {
    let mut image = dense(0., 8);
    for y in (0..800).step_by(7) {
        image.set(604, y, 0);
    }
    image
}

fn run(
    image: &GrayImage,
    mut split: SplitResult,
    layout: LayoutMode,
    prior: Option<DocumentPrior>,
    keep: Option<&BinaryImage>,
    manual_cut: Option<f64>,
) -> (SplitResult, super::Output) {
    let mut request = options(None, manual_cut);
    request.layout = layout;
    let output = super::resolve(
        super::Input {
            rotated: image,
            color: None,
            layout_plane: image,
            threshold: Some(160),
            raw_color: None,
            raw_source: image,
            prepare_quality_raster: false,
            effective_dpi: 150.,
            calibration: super::PageCalibration::estimate(image, 150., Default::default()),
            scale_x: 1.,
            full_width: image.width(),
            full_height: image.height(),
            options: &request,
            document_prior: prior,
            manual_protected: keep,
        },
        &mut split,
    );
    (split, output)
}

fn trial(image: &GrayImage, x: f64) -> (SplitResult, super::Output) {
    let split = observed_spread_at(image.width(), image.height(), x, 0.9);
    run(image, split, Auto, None, None, None)
}

fn seeded(image: &GrayImage, prior: Option<DocumentPrior>) -> (SplitResult, super::Output) {
    run(image, single_page(1200, 800), Auto, prior, None, None)
}

fn owns(output: &super::Output, x: usize, y: usize) -> bool {
    output.ownership_mask.as_ref().is_some_and(|m| m.get(x, y))
}

fn spread_book(w: usize, h: usize) -> DocumentPrior {
    use crate::split::{ClusterDimensions, CutterCorridor};
    DocumentPrior {
        dominant_layout: TwoPageSpread,
        cutter_ratio_median: Some(0.5),
        cluster_dims: ClusterDimensions {
            width: w as f64,
            height: h as f64,
        },
        agreement_strength: 1.,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: Some(CutterCorridor {
            low_ratio: 0.48,
            high_ratio: 0.52,
            expected_ratio: 0.5,
            anchor_count: 6,
            considered_count: 6,
        }),
    }
}

#[test]
fn divider_cut_and_contact_cases() {
    let book = Some(spread_book(1200, 800));
    let forced = observed_spread_at(1200, 800, 602., 0.9);
    let (s, o) = run(&dense(0.024, 6), forced, TwoPage, None, None, None);
    assert_eq!(s.cutter_x, Some(602.));
    assert!(o.geometry.unwrap().leaf_boundaries.is_none());
    for (name, a, b) in [
        ("gap", 608, 616),
        ("join", 607, 615),
        ("crossing", 585, 615),
        ("interruption", 593, 596),
    ] {
        let mut image = dense(0., 14);
        for y in 0..800 {
            image.row_mut(y)[570..593].fill(255);
            image.row_mut(y)[607..630].fill(255);
        }
        image.set(592, 100, 0);
        for y in 396..408 {
            if name == "interruption" {
                image.row_mut(y)[593..607].fill(255);
            }
            image.row_mut(y)[a..b].fill(0);
        }
        // A local spread with ample paper gets a safe ordinary repair.
        if name != "interruption" {
            let (s, o) = run(
                &image,
                observed_spread_at(1200, 800, 600., 0.9),
                Auto,
                book,
                None,
                None,
            );
            assert_eq!(
                s.cutter_x,
                Some(if name == "crossing" { 621. } else { 586. })
            );
            assert_eq!(
                s.decision_basis,
                crate::split::LayoutDecisionBasis::LocalEvidence
            );
            for y in 396..408 {
                assert!((a..b).all(|x| !owns(&o, x, y)));
                assert_eq!(owns(&o, 600, y), name == "gap");
            }
            assert_eq!(seeded(&image, book).0.cutter_x, None);
            // Close the spare white corridors so the seam itself must be safe.
            for y in (32..770).step_by(24) {
                for k in y..y + 11 {
                    image.row_mut(k)[570..590].fill(0);
                    image.row_mut(k)[610..630].fill(0);
                }
            }
        }
        let (s, o) = run(
            &image,
            observed_spread_at(1200, 800, 600., 0.9),
            Auto,
            book,
            None,
            None,
        );
        if name == "gap" {
            assert!((593.0..607.0).contains(&s.cutter_x.unwrap()));
            assert!(owns(&o, 600, 100));
        } else if name != "interruption" {
            assert!(s.cutter_x.is_none(), "{name}");
        }
        for y in 396..408 {
            assert!((a..b).all(|x| !owns(&o, x, y)), "{name}");
            if name != "interruption" {
                assert_eq!(owns(&o, 600, y), name == "gap", "{name}");
            }
        }
    }
}

#[test]
fn divider_tonal_inset() {
    for case in ["dot", "manual", "speck"] {
        let mut keep = BinaryImage::new(1200, 800);
        let mut image = sheet(1200, 800, |y, row| {
            if case != "dot" {
                for (x, value) in row.iter_mut().enumerate().take(620).skip(580) {
                    *value = (100 + 7 * x.abs_diff(600)) as u8;
                }
            }
            if (320..340).contains(&y) && case == "manual" {
                keep.set(605, y, true);
            }
        });
        if case == "dot" {
            image.set(610, 100, 0);
            keep.set(610, 100, true);
        }
        if case == "speck" {
            image.set(611, 300, 0);
        }
        let mut s = observed_spread_at(1200, 800, 600., 0.9);
        s.diagnostics.fold_band = FoldBand::measured(580., 620.);
        let protect = (case != "speck").then_some(&keep);
        let (s, _) = run(&image, s, Auto, None, protect, None);
        assert_eq!(
            s.diagnostics.fold_band.has_suppression(600.),
            case == "speck",
            "{case}"
        );
    }
}

#[test]
fn divider_existing_offcut() {
    for x in [600., 620.] {
        let mut image = newspaper();
        let mut s = observed_spread_at(1200, 800, x, 0.9);
        s.classification = PageWithOffcut;
        if x == 620. {
            for y in 0..800 {
                image.row_mut(y)[610..635].fill(255);
            }
            s.diagnostics.offcut_populated_score = 1.;
        }
        let (s, o) = run(&image, s, Auto, None, None, None);
        if x == 620. {
            assert_eq!(s.classification, PageWithOffcut);
            assert_eq!(s.cutter_x, Some(x));
        } else {
            assert_eq!(s.classification, SingleUncutPage);
            assert!(o.geometry.unwrap().leaf_boundaries.is_none());
        }
    }
}

#[test]
fn divider_rule_identity() {
    let image = newspaper();
    for layout in [Single, Auto] {
        let mut opts = options(None, None);
        opts.layout = layout;
        opts.manual_skew_degrees = Some(0.);
        opts.crop_content = false;
        let page = clean_page(&image, &opts, 0).unwrap();
        assert_eq!(
            page.outputs.len(),
            if matches!(layout, Auto) { 2 } else { 1 }
        );
        assert_eq!(page.cutter_x, (matches!(layout, Auto)).then_some(602.));
        let mask = rasterize_ribbons(&page.source_cleanup_geometry.unwrap().ribbons(), 1200, 800);
        for y in 0..800 {
            for x in 596..604 + usize::from(y % 7 == 0) {
                let leaf = &page.outputs[usize::from(matches!(layout, Auto) && x >= 602)];
                assert!(!mask.get(x, y) && dark(leaf, x, y), "{layout:?} {x} {y}");
            }
        }
    }
}

fn dark(leaf: &CleanupResult, x: usize, y: usize) -> bool {
    let f = leaf.metadata.forward_transform.as_ref().unwrap();
    let p = f.apply(scan_primitives::Point::new(x as f64 + 0.5, y as f64 + 0.5));
    p.x >= 0.
        && p.y >= 0.
        && p.x < leaf.image.width() as f64
        && p.y < leaf.image.height() as f64
        && leaf.image.get(p.x as usize, p.y as usize) < 128
}

fn spread_fixture(bar: usize, slope: f64, broken: bool, sparse: bool) -> GrayImage {
    sheet(1290, 1101, |y, row| {
        let l = (659. + slope * (y as f64 - 550.)).round() as usize - bar / 2;
        if !broken || y % 180 < 166 {
            row[l..l + bar].fill(if broken { 28 } else { 0 });
        }
        if sparse {
            if (200..850).contains(&y) {
                for (x, value) in row.iter_mut().enumerate().take(530).skip(90) {
                    *value = (65 + x * y % 130) as u8;
                }
            }
            if (310..380).contains(&y) && y % 32 < 12 {
                for x in (740..908).step_by(12) {
                    row[x..x + 6].fill(0);
                }
            }
        } else if (100..1000).contains(&y) && y % 32 < 12 {
            blocks(row, 562, 740, 42);
        }
    })
}

#[test]
fn divider_bar_splits_and_cleans_both_inner_edges() {
    for (case, bar, slope) in [
        ("straight", 10, 0.),
        ("broken", 15, 0.),
        ("tilted", 23, 0.02618),
        ("plate", 15, 0.),
    ] {
        let (broken, sparse) = (case == "broken", case == "plate");
        let mut sheet = spread_fixture(bar, slope, broken, sparse);
        if sparse {
            // A clean full-bleed rule alone cannot disambiguate a plate
            // and caption. Keep that control before adding scanner texture.
            let plain = analyze_page(&sheet, &options(None, None)).unwrap();
            assert_eq!(plain.classification, SingleUncutPage);
            for y in 0..sheet.height() {
                if y % 5 == 1 {
                    sheet.set(652, y, 255);
                }
                if y % 7 == 3 {
                    sheet.set(667, y, 0);
                }
            }
        }
        for layout in [Auto, TwoPage] {
            let mut request = options(None, None);
            request.layout = layout;
            request.crop_content = false;
            request.output_mode = if broken {
                OutputMode::Grayscale
            } else {
                OutputMode::Bw
            };
            let prior = (sparse && matches!(layout, Auto))
                .then(|| spread_book(sheet.width(), sheet.height()));
            let page =
                clean_page_with_color_and_document_prior(&sheet, None, &request, 0, prior).unwrap();
            assert_eq!(page.outputs.len(), 2, "{bar} {layout:?} sparse={sparse}");
            let print = BinaryImage::from_fn_parallel(sheet.width(), sheet.height(), |x, y| {
                !(600..710).contains(&x) && sheet.get(x, y) < 128 && (!sparse || x >= 710)
            });
            assert_print_survives(&print, &page);
            if sparse {
                let rails = page.source_cleanup_geometry.as_ref().unwrap().ribbons();
                let mask = rasterize_ribbons(&rails, 1290, 1101);
                assert!((0..1101).all(|y| mask.get(659, y)), "{layout:?}");
            }
            for leaf in page.outputs {
                let image = leaf.image;
                let left = leaf.metadata.half == PageHalf::Left;
                let w = image.width();
                let edge = if left { w - w / 18..w } else { 0..w / 18 };
                let ink = (image.height() / 10..image.height() * 9 / 10)
                    .filter(|&y| edge.clone().any(|x| image.get(x, y) < 128))
                    .count();
                // Detached one-pixel teeth stay outside the certified core.
                let teeth = sparse && !left && matches!(layout, TwoPage);
                let limit = if teeth { 765 } else { image.height() / 20 };
                assert!(ink < limit, "{case} {layout:?} {left} retained {ink} rows");
            }
        }
    }
}

#[test]
fn divider_offset_wedge() {
    let spans = [10, 11, 11, 11, 12, 13, 13, 15, 18, 19];
    let image = sheet(1258, 1078, |y, row| {
        let n = spans[y * 10 / 1078];
        let l = (634. + 5. * (539. - y as f64) / 539.).round() as usize - n / 2;
        let wide = y >= 913 && (y - 913) % 5 <= ((y - 913) / 5) % 4;
        row[l..l + if wide { 29 } else { n }].fill(0);
        if (80..1000).contains(&y) && y % 28 < 11 {
            blocks(row, 516, 732, 39);
        }
    });
    let result = analyze_page(&image, &options(None, None)).unwrap();
    assert_eq!(result.cutter_x, Some(614.));
    let plan = result.source_cleanup_geometry.unwrap();
    assert!(plan.leaf_boundaries.is_some());
    let m = rasterize_ribbons(&plan.ribbons(), 1258, 1078);
    for y in 0..1078 {
        assert!((0..530)
            .chain(728..1258)
            .all(|x| image.get(x, y) != 0 || !m.get(x, y)));
        assert!((550..614).all(|x| image.get(x, y) != 0 || m.get(x, y)));
    }
}

fn measured(
    image: &GrayImage,
    hint: f64,
    seam_supported: bool,
    keep: Option<&BinaryImage>,
) -> super::VerticalOwnership {
    let ink = super::local_ink(image, 150.);
    let mut owner = super::measure_tracks(&super::TrackSearch {
        raw: image,
        ink: &ink,
        dpi: 150.,
        binding_hints: &[hint],
        allow_divider: true,
        seam_supported,
        color: None,
        outer_sides: [true, true],
        manual_protected: keep,
        x_height_px: Some(11.),
    });
    if seam_supported {
        let pieces = owner
            .divider
            .clone()
            .beside_cut(hint as usize, &ink.ink, 150., keep);
        owner.adopt_divider(pieces, image.width(), image.height());
    }
    owner
}

#[test]
fn divider_persistent_grain() {
    let profile = [
        23, 36, 38, 53, 56, 80, 95, 98, 97, 94, 98, 98, 100, 100, 100, 99, 96, 86, 60, 51, 37, 25,
    ];
    let axis = |y: usize| (648. - 0.007 * (y as f64 - 539.)).round() as usize;
    let mut seed = 72u32;
    let mut samples = [0; 22];
    let image = sheet(1317, 1078, |y, row| {
        let l = axis(y) - 13;
        for (i, &density) in profile.iter().enumerate() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if (y + i) % 4 == 0 || y == 0 {
                samples[i] = seed % 100;
            }
            if samples[i] < density && !(y < 125 && (8..11).contains(&i)) {
                row[l + i] = 0;
            }
        }
        if (70..1008).contains(&y) && y % 27 < 11 {
            blocks(row, l - 9, l + 25, 43);
        }
    });
    let owner = measured(&image, 655., false, None);
    assert!(owner.divider.divider_x.is_some());
    assert!(owner.divider.clear.iter().any(|&(x, _)| x == 648));
    for (x, y) in owner.divider.clear {
        assert_eq!(image.get(x, y), 0);
        assert!((axis(y) - 13..axis(y) + 9).contains(&x));
    }
    let prior = Some(spread_book(1317, 1078));
    let result = analyze_page_with_document_prior(&image, &options(None, None), prior).unwrap();
    assert_eq!(result.classification, TwoPageSpread);
    let mask = rasterize_ribbons(
        &result.source_cleanup_geometry.unwrap().ribbons(),
        1317,
        1078,
    );
    assert!((0..1078).filter(|&y| mask.get(axis(y), y)).count() >= 50);
    assert!((0..1078).all(|y| !mask.get(axis(y), y) || image.get(axis(y), y) == 0));
    assert!((0..1078).any(|y| image.get(axis(y) + 7, y) == 0 && !mask.get(axis(y) + 7, y)));
}

#[test]
fn divider_serifs() {
    for (period, manual) in [(28, false), (33, false), (28, true)] {
        let (w, h) = (1200, 800);
        let sheet = sheet(w, h, |y, row| {
            row[596..604].fill(0);
            if y % 12 == 10 {
                row[604] = 0;
            }
            if y % period < 11 {
                blocks(row, 565, 619, 36);
                // The 2-row serif reaches across the old cut on 7% of rows.
                row[607..612].fill(0);
                if y % period < 2 {
                    row[605..607].fill(0);
                }
            }
        });
        let mut split = observed_spread_at(w, h, 606., 0.9);
        if manual {
            split.diagnostics.fold_band = FoldBand::measured(600., 607.);
        }
        let (split, output) = run(&sheet, split, Auto, None, None, manual.then_some(606.));
        let cut = split.cutter_x.unwrap();
        assert_eq!(cut, if manual { 606. } else { 589. });
        let (left, right) = split.diagnostics.fold_band.edges(cut, w);
        let mut remaining = [false; 2];
        for y in 0..h {
            for x in (0..w).filter(|&x| sheet.get(x, y) == 0 && !owns(&output, x, y)) {
                if (596..605).contains(&x) {
                    remaining[usize::from(x >= cut as usize)] = true;
                }
                assert_ne!(
                    x < left.round() as usize,
                    x >= right.round() as usize,
                    "lost {x} {y}"
                );
            }
            if y % period < 2 {
                assert!((605..612).all(|x| !owns(&output, x, y)));
            }
        }
        assert_ne!(remaining, [true, true]);
    }
}

#[test]
fn divider_sustained_rule_and_stem() {
    // A one-pixel rule spanning 90% of the sheet wins a global width vote.
    let mut image = dense(0., 8);
    for y in 0..800 {
        image.row_mut(y)[605..640].fill(255);
        if y < 720 {
            image.set(604, y, 0);
        }
    }
    let (s, o) = trial(&image, 611.);
    assert_eq!(s.cutter_x, Some(611.));
    assert!(owns(&o, 600, 200));
    assert!((0..720).all(|y| !owns(&o, 604, y)));
}

/// Compare authored pixels with both final rasters in source coordinates.
/// The fixture supplies print independently of scanner ink, even at a join.
fn assert_print_survives(print: &BinaryImage, page: &crate::engine::render::PageCleanupResult) {
    use scan_primitives::Point;
    let cut = page.cutter_x.unwrap().round() as usize;
    authored::assert_authored_pixels(print, |x, y| {
        page.outputs.iter().all(|leaf| {
            let transform = leaf.metadata.forward_transform.as_ref().unwrap();
            let p = transform.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let (u, v) = (p.x.floor() as isize, p.y.floor() as isize);
            let present = (v - 1..=v + 1).any(|j| {
                (u - 1..=u + 1).any(|k| {
                    (k as usize) < leaf.image.width()
                        && (j as usize) < leaf.image.height()
                        && leaf.image.get(k as usize, j as usize) < 128
                })
            });
            present == ((x >= cut) == (leaf.metadata.half == PageHalf::Right))
        })
    });
}

#[test]
fn divider_book_preserves_a_single_newspaper() {
    let mut image = newspaper();
    let book = spread_book(1200, 800);
    let mut weak = book;
    weak.cutter_corridor.as_mut().unwrap().anchor_count = 1;
    let mut drift = book;
    let c = drift.cutter_corridor.as_mut().unwrap();
    (c.low_ratio, c.high_ratio, c.expected_ratio) = (0.53, 0.55, 0.54);
    let other = spread_book(1400, 900);
    for prior in [None, Some(weak), Some(other), Some(drift), Some(book)] {
        let (s, o) = seeded(&image, prior);
        assert_eq!(s.cutter_x, None, "{prior:?}");
        assert_eq!(s.classification, SingleUncutPage);
        for y in 0..800 {
            assert!((596..604 + usize::from(y % 7 == 0)).all(|x| !owns(&o, x, y)));
        }
    }
    for y in (100..710).step_by(90) {
        for row in y..y + 2 {
            image.row_mut(row)[100..1100].fill(0);
        }
    }
    let (s, o) = seeded(&image, Some(book));
    assert!(s.cutter_x.is_none());
    let print = BinaryImage::from_fn_parallel(1200, 800, |x, y| image.get(x, y) == 0);
    authored::assert_authored_pixels(&print, |x, y| !owns(&o, x, y));
}

#[test]
fn divider_rail_sealed_plan() {
    let mut sheet = spread_fixture(15, 0., true, false);
    for y in 0..sheet.height() {
        sheet.row_mut(y)[1280..1285].fill(0);
    }
    let mut opts = options(None, None);
    opts.layout = TwoPage;
    opts.crop_content = false;
    opts.manual_skew_degrees = Some(0.);
    let plan = analyze_page(&sheet, &opts).unwrap();
    let cut = plan.cutter_x.unwrap() / sheet.width() as f64;
    let geometry = plan.source_cleanup_geometry.unwrap();
    assert_eq!(geometry.ribbons().len(), 2);
    let mask = rasterize_ribbons(&geometry.ribbons(), sheet.width(), sheet.height());
    for y in 0..sheet.height() {
        assert!(mask.get(1282, y));
        assert!(mask.get(659, y));
    }
    geometry.validate(opts.rotation, Some(cut)).unwrap();
    opts.automatic_split = Some(NormalizedSplit {
        x: cut,
        rotation: opts.rotation,
    });
    opts.source_cleanup_geometry = Some(geometry.clone());
    let page = clean_page(&sheet, &opts, 0).unwrap();
    assert_eq!(page.outputs.len(), 2);
    assert_eq!(page.source_cleanup_geometry, Some(geometry));
}

#[test]
fn divider_ragged_scan_preserves_print_and_limits_inner_strips() {
    for (dpi, bar, holes, slope) in [
        (200, 10, 2, 0.004),
        (200, 16, 4, -0.006),
        (300, 20, 3, 0.007),
        (300, 25, 5, -0.004),
    ] {
        let (w, h) = (1200 * dpi / 150, 900 * dpi / 150);

        let mut seed = 77u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as usize >> 8
        };
        let axis = |y: usize| {
            (w as f64 * 0.5 + slope * (y as f64 - h as f64 / 2.) + 1.8 * (y as f64 / 175.).sin())
                .round() as usize
        };
        let mut spans = Vec::new();
        let img = sheet(w, h, |y, row| {
            let x = axis(y);
            let a = x - bar / 2 - next() % 3;
            let b = x + bar / 2 + next() % 3;
            spans.push((a, b));

            for tap in &mut row[a..b] {
                *tap = if next() % 100 < holes { 255 } else { 0 };
            }
            // Typeset each line independently of scanner edge chatter.
            let pitch = 30 * dpi / 150;
            let top = y / pitch * pitch;
            if top >= 80 && top + pitch < h && y - top < 11 * dpi / 150 {
                let center = axis(top);
                let (a, b) = (center - bar / 2 - 2, center + bar / 2 + 2);
                for i in 0..38 {
                    for xx in [
                        a - 15 * dpi / 150 - i * 12 * dpi / 150,
                        b + (4 + i * 12) * dpi / 150,
                    ] {
                        row[xx..xx + 6 * dpi / 150].fill(0);
                    }
                }
            }
        });
        let mut opts = options(None, None);
        opts.layout = TwoPage;
        opts.dpi = dpi as f64;
        opts.crop_content = false;
        opts.manual_skew_degrees = Some(0.);
        let p = clean_page(&img, &opts, 0).unwrap();
        assert_eq!(p.outputs.len(), 2);
        let print = BinaryImage::from_fn_parallel(w, h, |x, y| {
            let (a, b) = spans[y];
            !(a..b).contains(&x) && img.get(x, y) == 0
        });
        assert_print_survives(&print, &p);
        for leaf in &p.outputs {
            for (y, &(a, b)) in spans.iter().enumerate() {
                assert!(!(a..b).any(|x| dark(leaf, x, y)), "{dpi} {bar} row {y}");
            }
        }
    }
}

#[test]
fn divider_bar_grain_on_one_side_does_not_authorize_an_opposite_stem() {
    for mirror in [false, true] {
        let mut sheet = spread_fixture(8, 0., false, false);
        for y in (0..sheet.height()).step_by(5) {
            sheet.set(if mirror { 662 } else { 655 }, y, 255);
        }
        let stem = if mirror { 654 } else { 663 };
        for y in 300..330 {
            sheet.set(stem, y, 0);
        }
        let (split, result) = trial(&sheet, 659.);
        assert!(split.cutter_x.is_some());
        let mask = result.ownership_mask.unwrap();
        assert!((300..330).all(|y| !mask.get(stem, y)));
        assert!(mask.get(659, 150));
    }
}

#[test]
fn divider_beside_a_certified_cut_stops_at_intervening_print() {
    for letter in [false, true] {
        let mut sheet = newspaper();
        for y in 0..800 {
            sheet.row_mut(y)[605..640].fill(255);
        }
        if letter {
            for y in 422..434 {
                sheet.row_mut(y)[607..609].fill(0);
            }
        }
        let (split, out) = trial(&sheet, 611.);
        assert_eq!(split.cutter_x, Some(611.));
        let mask = out.ownership_mask.unwrap();
        assert!(
            mask.get(600, 200) && mask.get(600, 700),
            "letter={letter} covered={}",
            (0..800).filter(|&y| mask.get(600, y)).count()
        );
        for y in 422..434 {
            assert_eq!(mask.get(600, y), !letter);
            assert!(!mask.get(607, y) && !mask.get(608, y));
        }
    }
}

#[test]
fn divider_twenty_piece_replay() {
    for protected in [false, true] {
        let mut image = spread_fixture(14, 0., false, false);
        let mut keep = BinaryImage::new(image.width(), image.height());
        for i in 1..20 {
            if protected {
                keep.set(659, i * 55, true);
            } else {
                for y in i * 55..i * 55 + 4 {
                    image.row_mut(y)[652..666].fill(255);
                }
            }
        }
        let owner = measured(&image, 659., true, protected.then_some(&keep));

        let record = SourceCleanupGeometry {
            schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
            rotation_degrees: OrthogonalRotation::None,
            grid_width_px: image.width() as u32,
            grid_height_px: image.height() as u32,
            leaf_boundaries: None,
            vertical_ownership: owner.encoded(),
        };
        record.validate(OrthogonalRotation::None, None).unwrap();
        if protected {
            assert_eq!(record.vertical_ownership.len(), 20);
        }
        let replay: SourceCleanupGeometry =
            serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
        let mask = rasterize_ribbons(&replay.ribbons(), 2580, 2202);
        if protected {
            assert!((1..20).all(|i| !mask.get(1318, i * 110)));
        }
        for i in 0..20 {
            assert!(mask.get(1318, i * 110 + 50), "piece {i}");
        }
    }
}

#[test]
fn divider_source_stroke_vetoes_reduced_ribbon() {
    let mut image = newspaper();
    for y in 0..800 {
        image.row_mut(y)[605..640].fill(255);
    }
    let mut source = sheet(4800, 3200, |y, row| {
        for (x, pixel) in row.iter_mut().enumerate() {
            *pixel = image.get(x / 4, y / 4);
        }
    });
    for tone in [255, 170, 0] {
        if tone != 255 {
            source.row_mut(1601)[2350..2450].fill(tone);
        }
        let mut split = observed_spread_at(4800, 3200, 2444., 0.9);
        let out = super::resolve(
            super::Input {
                rotated: &image,
                color: None,
                layout_plane: &image,
                threshold: Some(160),
                raw_color: None,
                raw_source: &source,
                prepare_quality_raster: false,
                effective_dpi: 150.,
                calibration: super::PageCalibration::estimate(&image, 150., Default::default()),
                scale_x: 0.25,
                full_width: 4800,
                full_height: 3200,
                options: &options(None, None),
                document_prior: None,
                manual_protected: None,
            },
            &mut split,
        );
        assert_eq!(split.cutter_x, Some(2444.));
        assert_eq!(owns(&out, 600, 400), tone == 255, "source tone {tone}");
    }
}

#[test]
fn divider_rejected_rows_never_clear_a_cut() {
    let mut image = spread_fixture(14, 0., false, false);
    for y in 440..452 {
        image.row_mut(y)[666..674].fill(0);
    }
    for (case, range) in [("stem", 659..660), ("rule", 641..677)] {
        image.row_mut(700)[range].fill(0);
        let owner = measured(&image, 659., false, None);
        if case == "stem" {
            assert!(owner.divider.clear.contains(&(659, 300)));
        }
        for y in [439, 440, 451, 452, 699, 700, 701] {
            if case == "stem" && y >= 699 {
                continue;
            }
            assert!(
                !owner.divider.clear.contains(&(659, y)),
                "unproved row {y} {case}"
            );
        }
    }
}

#[test]
fn divider_native_strip_selectivity() {
    use jpeg_encoder::{ColorType, Encoder};
    use zune_jpeg::{
        zune_core::{colorspace::ColorSpace, options::DecoderOptions},
        JpegDecoder,
    };
    let mut clean = 0;
    let marks = [21, 399, 780];
    for factor in [2, 3] {
        let (w, h) = (1200 * factor, 800 * factor);
        for case in ["uneven", "grain", "jpeg", "gray", "rgb"] {
            let mut grid = newspaper();
            for y in 0..800 {
                grid.row_mut(y)[605..640].fill(255);
            }
            let mut seed = 7u32;
            let mut source = sheet(w, h, |y, row| {
                for (x, p) in row.iter_mut().enumerate() {
                    let black = grid.get(x / factor, y / factor) == 0
                        || (x == 596 * factor - 1 && y % 3 == 1);
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let grain = if case == "grain" {
                        (seed >> 27) as u8
                    } else {
                        0
                    };
                    *p = match (case, black) {
                        ("uneven", true) => 0,
                        ("uneven", false) => 255,
                        ("gray", true) => 58,
                        ("gray", false) => 232,
                        (_, true) => 25 + grain,
                        (_, false) => 245 - grain,
                    };
                }
            });
            if case == "jpeg" {
                let mut encoded = Vec::new();
                Encoder::new(&mut encoded, 85)
                    .encode(source.data(), w as u16, h as u16, ColorType::Luma)
                    .unwrap();
                let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
                let bytes = JpegDecoder::new_with_options(std::io::Cursor::new(encoded), opts)
                    .decode()
                    .unwrap();
                source = GrayImage::from_vec(w, h, w, bytes).unwrap();
            }
            let image = source.downscale_to_fit(1200, 800);
            let mut rgb = (case == "rgb").then(|| {
                let mut c = scan_primitives::RgbImage::new(w, h, [245; 3]);
                for y in 0..h {
                    for x in 0..w {
                        let p = source.get(x, y);
                        c.set(x, y, [p, p, p - 1]);
                    }
                }
                c
            });
            let color = rgb.as_ref().map(|c| c.resample_to_dimensions(1200, 800));
            for stroke in [false, true] {
                // Hold the measured grid fixed to isolate marks lost in reduction.
                if stroke {
                    for y in marks {
                        for x in 589 * factor..611 * factor {
                            if let Some(c) = rgb.as_mut() {
                                c.set(x, y * factor + 1, [244, 244, 100]);
                            } else {
                                source.set(x, y * factor + 1, 170);
                            }
                        }
                    }
                }
                let mut split = observed_spread_at(w, h, (611 * factor) as f64, 0.9);
                let out = super::resolve(
                    super::Input {
                        rotated: &image,
                        color: color.as_ref(),
                        raw_color: rgb.as_ref(),
                        layout_plane: &image,
                        threshold: Some(160),
                        raw_source: &source,
                        prepare_quality_raster: false,
                        effective_dpi: 150.,
                        calibration: super::PageCalibration::estimate(
                            &image,
                            150.,
                            Default::default(),
                        ),
                        scale_x: 1. / factor as f64,
                        full_width: w,
                        full_height: h,
                        options: &options(None, None),
                        document_prior: None,
                        manual_protected: None,
                    },
                    &mut split,
                );
                assert_eq!(split.cutter_x, Some((611 * factor) as f64));
                let mask = rasterize_ribbons(&out.geometry.unwrap().ribbons(), w, h);
                let removed = marks.map(|y| mask.get(600 * factor, y * factor + 1));
                eprintln!("selectivity {case} {factor} {stroke} {removed:?}");
                if stroke {
                    for y in marks {
                        assert!(
                            (589 * factor..611 * factor).all(|x| !mask.get(x, y * factor + 1)),
                            "{case} {factor} stroke {y}"
                        );
                    }
                } else if removed == [true; 3] {
                    clean += 1;
                }
            }
        }
    }
    assert!(clean >= 8, "only {clean}/10 clean bars accepted");
}

#[test]
fn divider_native_edge_stems_keep_their_rows() {
    for factor in [2, 3, 4] {
        let (w, h) = (1200 * factor, 800 * factor);
        let mut image = newspaper();
        for y in 0..800 {
            image.row_mut(y)[605..640].fill(255);
        }
        let mut source = sheet(w, h, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                *p = if image.get(x / factor, y / factor) == 0 {
                    0
                } else {
                    245
                };
            }
        });
        let edge = 604 * factor;
        let stems = [
            (100, edge - 1, 1, 225),
            (200, edge, 1, 225),
            (300, edge, 1, 0),
            (400, edge, factor, 0),
            (500, edge - 1, 1, 0),
        ];
        for (y, x, n, tone) in stems {
            for row in y * factor..(y + 8) * factor {
                if y == 500 {
                    source.set(edge - 2, row, 245);
                }
                source.row_mut(row)[x..x + n].fill(tone);
            }
        }
        let mut split = observed_spread_at(w, h, (611 * factor) as f64, 0.9);
        let out = super::resolve(
            super::Input {
                rotated: &image,
                color: None,
                layout_plane: &image,
                threshold: Some(160),
                raw_color: None,
                raw_source: &source,
                prepare_quality_raster: false,
                effective_dpi: 150.,
                calibration: super::PageCalibration::estimate(&image, 150., Default::default()),
                scale_x: 1. / factor as f64,
                full_width: w,
                full_height: h,
                options: &options(None, None),
                document_prior: None,
                manual_protected: None,
            },
            &mut split,
        );

        let mask = rasterize_ribbons(&out.geometry.unwrap().ribbons(), w, h);
        assert!(mask.get(600 * factor, 50 * factor));
        for (y, x, n, _) in stems {
            for row in y * factor..(y + 8) * factor {
                assert!(
                    (x..x + n).all(|col| !mask.get(col, row)),
                    "lost {factor}x stem {y}"
                );
                assert!(
                    !mask.get(600 * factor, row),
                    "uncertified {factor}x row {row} at {y}"
                );
            }
        }
    }
}

#[test]
fn divider_native_color_survives_subcell_reduction() {
    let mut lost = Vec::new();
    for factor in [2, 3, 4] {
        let (w, h) = (1200 * factor, 800 * factor);
        let mut image = newspaper();
        for y in 0..800 {
            image.row_mut(y)[605..640].fill(255);
        }
        let source = sheet(w, h, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                *p = image.get(x / factor, y / factor);
            }
        });
        let mut rgb = scan_primitives::RgbImage::new(w, h, [255; 3]);
        for y in 0..h {
            for x in 0..w {
                let p = source.get(x, y);
                rgb.set(x, y, [p.saturating_add(2), p, p.saturating_add(1)]);
            }
        }
        let x = 604 * factor - 1;
        let strokes = [(210, [42, 0, 0]), (510, [0, 0, 42])];
        for (y, ink) in strokes {
            for row in y * factor..(y + 8) * factor {
                rgb.set(x, row, ink);
            }
        }
        let color = rgb.resample_to_dimensions(1200, 800);
        let mut split = observed_spread_at(w, h, (611 * factor) as f64, 0.9);
        let out = super::resolve(
            super::Input {
                rotated: &image,
                color: Some(&color),
                raw_color: Some(&rgb),
                layout_plane: &image,
                threshold: Some(160),
                raw_source: &source,
                prepare_quality_raster: false,
                effective_dpi: 150.,
                calibration: super::PageCalibration::estimate(&image, 150., Default::default()),
                scale_x: 1. / factor as f64,
                full_width: w,
                full_height: h,
                options: &options(None, None),
                document_prior: None,
                manual_protected: None,
            },
            &mut split,
        );
        assert_eq!(split.cutter_x, Some((611 * factor) as f64));
        let mask = rasterize_ribbons(&out.geometry.unwrap().ribbons(), w, h);

        assert!(
            mask.get(x, 100 * factor),
            "tinted bar retained at {factor}x"
        );
        for (y, ink) in strokes {
            let [r, g, b] = color.get(x / factor, y);
            assert!(r.max(g).max(b) - r.min(g).min(b) < 24);
            if (y * factor..(y + 8) * factor)
                .any(|row| mask.get(x, row) || mask.get(600 * factor, row))
            {
                lost.push((factor, ink));
            }
        }
    }
    assert!(lost.is_empty(), "removed native color rows {lost:?}");
}

#[test]
fn thin_round_seals_survive_bw_without_restoring_scanner_outlines() {
    // On the uncropped page a dark stroke can be a seal or part of the
    // scanner surround. Count original ink in the delivered B&W raster.

    for dpi in [100usize, 150] {
        let (w, h) = (6 * dpi, 8 * dpi);
        for kind in ["edge", "shadow", "clamp", "stamp"] {
            for thick in [1, 2, 3] {
                for inset in [0, dpi / 20, dpi / 5] {
                    let mut page = GrayImage::new(w, h, 248);
                    for y in (dpi..h - dpi).step_by(dpi / 5) {
                        for x in (dpi..w - dpi).step_by(dpi / 10) {
                            for j in y..y + dpi / 10 {
                                page.row_mut(j)[x..x + dpi / 20].fill(0);
                            }
                        }
                    }
                    let mut probe = vec![];
                    for y in 0..h {
                        for x in inset..dpi {
                            let a = x - inset;
                            let b = y.abs_diff(h / 2);
                            let s = dpi / 3;
                            let paint = match kind {
                                "edge" => {
                                    (a < thick && y > 0 && y + 1 < h)
                                        || (a < s && (y < thick || y + thick >= h))
                                }
                                "shadow" => {
                                    b < h * 2 / 5
                                        && (a.abs_diff(s / 2 + b / 16) < thick
                                            || (a < s / 2 + b / 16 && b + thick >= h * 2 / 5))
                                }
                                "clamp" => {
                                    b < s
                                        && a < s
                                        && (a < thick || b + thick >= s || a + thick >= s)
                                }
                                _ => {
                                    (s - thick).pow(2) <= a.abs_diff(s).pow(2) + b * b
                                        && a.abs_diff(s).pow(2) + b * b < s * s
                                }
                            };
                            if paint {
                                page.set(x, y, if kind == "shadow" { 80 } else { 0 });
                                probe.push((x, y));
                            }
                        }
                    }
                    let mut opts = options(None, None);
                    opts.layout = crate::LayoutMode::Single;
                    opts.dpi = dpi as f64;
                    opts.crop_content = false;
                    opts.manual_skew_degrees = Some(0.);
                    let out = clean_page(&page, &opts, 0).unwrap();
                    let seen = probe
                        .iter()
                        .filter(|&&(x, y)| dark(&out.outputs[0], x, y))
                        .count();

                    if kind == "stamp" {
                        assert_eq!(
                            seen,
                            probe.len(),
                            "seal {dpi} dpi, {thick}px, inset {inset}"
                        );
                    } else {
                        // Only this thick corner already has ink on main.
                        let limit = if (kind, dpi, thick, inset) == ("edge", 100, 3, 0) {
                            174
                        } else {
                            0
                        };
                        assert!(seen <= limit, "{kind} {dpi} dpi, {thick}px, inset {inset}");
                    }
                }
            }
        }
    }
}

#[test]
fn isolated_punch_hole_shadows_stay_removed_on_clean_paper() {
    // A narrow text column leaves both margins free of nearby ink that
    // might otherwise anchor a shadow. The right ring has a darker side.
    for dpi in [100usize, 150, 300] {
        let px = |mm: f64| (mm * dpi as f64 / 25.4).round() as usize;
        let (w, h) = (7 * dpi, 8 * dpi);
        let mut page = GrayImage::new(w, h, 248);
        for y in (dpi..h - dpi).step_by(dpi / 5) {
            for x in (5 * dpi / 2..w - 5 * dpi / 2).step_by(dpi / 10) {
                for j in y..y + dpi / 10 {
                    page.row_mut(j)[x..x + dpi / 20].fill(0);
                }
            }
        }
        let mut probes = vec![];
        for (i, diameter) in [5.5, 6.5, 8.0].into_iter().enumerate() {
            let r = px(diameter / 2.);
            for (j, stroke) in [0.25, 0.5, 0.75].into_iter().enumerate() {
                let cy = (1 + 3 * i + j) * h / 10;
                for side in [false, true] {
                    let cx = if side { w - px(12.) } else { px(10.) };
                    let mut probe = vec![];
                    for y in cy - r..=cy + r {
                        for x in cx - r..=cx + r {
                            let d = x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2);
                            if ((r - px(stroke)).pow(2)..r * r).contains(&d) {
                                page.set(x, y, if side && x < cx { 25 } else { 80 });
                                probe.push((x, y));
                            }
                        }
                    }
                    probes.push((diameter, stroke, side, probe));
                }
            }
        }
        let mut opts = options(None, None);
        opts.layout = crate::LayoutMode::Single;
        opts.dpi = dpi as f64;
        opts.crop_content = false;
        opts.manual_skew_degrees = Some(0.);
        let out = clean_page(&page, &opts, 0).unwrap();
        for (diameter, stroke, side, probe) in probes {
            let seen = probe
                .iter()
                .filter(|&&(x, y)| dark(&out.outputs[0], x, y))
                .count();
            assert_eq!(
                seen, 0,
                "{dpi} dpi, {diameter} mm, stroke {stroke} mm, shaded {side}"
            );
        }
    }
}
