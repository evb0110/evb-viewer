use crate::domain::source_geometry::{
    encode_ribbon, quantize_left, quantize_right, quantize_row, CertifiedLeafBoundaries,
    CutterCertification, Knot, SourceCleanupGeometry, SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
};
use crate::engine::render::{analyze_page, clean_page, CleanupRaster, PageHalf};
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

fn divider_sheet(bar: usize, slope: f64, broken: bool, sparse: bool) -> GrayImage {
    let mut image = GrayImage::new(1290, 1101, 255);
    for y in 0..1101 {
        let center = (659.0 + slope * (y as f64 - 550.0)).round() as usize;
        if !broken || y % 180 < 166 {
            let start = center - bar / 2;
            image.row_mut(y)[start..start + bar].fill(if broken { 28 } else { 0 });
        }
        for side in 0..2 {
            if sparse && side == 0 {
                if (200..850).contains(&y) {
                    for x in 90..530 {
                        image.set(x, y, (65 + (x * y) % 130) as u8);
                    }
                }
            } else if (100..1000).contains(&y)
                && y % 32 < 12
                && (!sparse || (310..380).contains(&y))
            {
                for i in 0..if sparse { 14 } else { 42 } {
                    let start = 70 + side * 670 + i * 12;
                    image.row_mut(y)[start..start + 6].fill(0);
                }
            }
        }
    }
    image
}

#[test]
fn divider_bar_splits_and_cleans_both_inner_edges() {
    for (bar, slope, broken, sparse) in [
        (10, 0.0, false, false),
        (15, 0.0, true, false),
        (23, 0.02618, false, false),
        (15, 0.0, false, true),
    ] {
        let mut sheet = divider_sheet(bar, slope, broken, sparse);
        if sparse {
            // A clean full-bleed rule alone cannot disambiguate a plate
            // and caption. Keep that control before adding scanner texture.
            let plain = analyze_page(&sheet, &options(None, None)).unwrap();
            assert_eq!(plain.classification, LayoutClassification::SingleUncutPage);
            for y in 0..sheet.height() {
                if y % 5 == 1 {
                    sheet.set(652, y, 255);
                }
                if y % 7 == 3 {
                    sheet.set(667, y, 0);
                }
            }
        }
        for layout in [LayoutMode::Auto, LayoutMode::TwoPage] {
            let mut request = options(None, None);
            request.layout = layout;
            request.crop_content = false;
            request.output_mode = if broken {
                OutputMode::Grayscale
            } else {
                OutputMode::Bw
            };
            let prior = (sparse && matches!(layout, LayoutMode::Auto))
                .then(|| spread_book(sheet.width(), sheet.height()));
            let page = crate::engine::render::clean_page_with_color_and_document_prior(
                &sheet, None, &request, 0, prior,
            )
            .unwrap();
            assert_eq!(page.outputs.len(), 2, "{bar} {layout:?} sparse={sparse}");
            let print = scan_primitives::BinaryImage::from_fn_parallel(
                sheet.width(),
                sheet.height(),
                |x, y| !(600..710).contains(&x) && sheet.get(x, y) < 128 && (!sparse || x >= 710),
            );
            assert_print_survives(&print, &page);
            if sparse {
                let geometry = page.source_cleanup_geometry.as_ref().unwrap();
                let mask = crate::domain::source_geometry::rasterize_ribbons(
                    &geometry.ribbons(),
                    sheet.width(),
                    sheet.height(),
                );
                assert!(
                    (0..sheet.height()).all(|y| mask.get(659, y)),
                    "{layout:?} {:?}",
                    geometry.ribbons()
                );
            }
            for leaf in page.outputs {
                let image = leaf.image;
                let left = leaf.metadata.half == PageHalf::Left;
                let w = image.width();
                let edge = if left { w - w / 18..w } else { 0..w / 18 };
                let ink = (image.height() / 10..image.height() * 9 / 10)
                    .filter(|&y| edge.clone().any(|x| image.get(x, y) < 128))
                    .count();
                assert!(
                    // Keep the detached one-pixel teeth at x667 outside the solid core.
                    ink < if sparse && !left && matches!(layout, LayoutMode::TwoPage) {
                        765
                    } else {
                        image.height() / 20
                    },
                    "{bar} {layout:?} left={left} retained {ink} rows"
                );
            }
        }
    }
}

#[test]
fn divider_bar_does_not_extend_a3_newsletter_rule_ownership() {
    for (layout, margin) in [(LayoutMode::Single, 0), (LayoutMode::Auto, 45)] {
        let mut sheet = GrayImage::new(2480, 1754, 255);
        for y in margin..1754 - margin {
            let row = sheet.row_mut(y);
            row[1216..1263].fill(0);
            if (120..1630).contains(&y) && y % 28 < 11 {
                for x in (100..1150).step_by(13) {
                    row[x..x + 6].fill(0);
                    row[x + 1210..x + 1216].fill(0);
                }
            }
        }
        let mut request = options(None, None);
        request.layout = layout;
        let result = analyze_page(&sheet, &request).unwrap();
        let geometry = result.source_cleanup_geometry.unwrap();
        let mask =
            crate::domain::source_geometry::rasterize_ribbons(&geometry.ribbons(), 2480, 1754);
        if margin == 0 {
            assert_eq!(result.classification, LayoutClassification::SingleUncutPage);
            assert_eq!(result.cutter_x, None);
            assert_eq!(mask.count_black(), 0);
        } else {
            // The existing fold detector already calls this a spread.
            // Keep its cut and never extend the inset mask into the margins.
            assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
            assert!(
                (result.cutter_x.unwrap() - 1269.462).abs() < 0.01,
                "{:?}",
                result.cutter_x
            );
            assert!(mask.count_black() <= 81_634);
            assert!(!mask.get(1240, 0) && !mask.get(1240, 1753));
        }
    }
}

#[test]
fn divider_bar_negative_slopes() {
    for (w, ratio, slope, width, shoulder) in
        [(1258, 0.503, -0.009, 12, 5), (1317, 0.491, -0.007, 16, 1)]
    {
        let mut sheet = GrayImage::new(w, 1078, 255);
        for y in 0..1078 {
            let center = (ratio * w as f64 + slope * (y as f64 - 539.0)).round() as usize;
            let l = center - width / 2;
            let r = l + width + if y % 5 == 1 { shoulder } else { 0 };
            let row = sheet.row_mut(y);
            row[l..r].fill(0);
            if (80..1000).contains(&y) && y % 28 < 11 {
                for i in 0..39 {
                    for x in [60 + i * 12, w - 70 - i * 12] {
                        row[x..x + 6].fill(0);
                    }
                }
                if width == 12 && y / 28 % 6 == 0 {
                    row[r..r + 8].fill(0);
                }
            }
        }
        let result = analyze_page(&sheet, &options(None, None)).unwrap();
        assert_eq!(
            result.classification,
            LayoutClassification::TwoPageSpread,
            "{w} {:?}",
            result.split_diagnostics
        );
        // The pre-existing cutter may move into the blank inner margin.
        let cut = result.cutter_x.unwrap();
        assert!((522.0..(w - 526) as f64).contains(&cut));

        let geometry = result.source_cleanup_geometry.unwrap();
        let mask = crate::domain::source_geometry::rasterize_ribbons(&geometry.ribbons(), w, 1078);
        // The first cut clears the bar. Remove its core only across clear paper.
        // The second grazes its lower end,
        // where the independent track must remove every tap on the left leaf.
        assert_eq!(cut, if w == 1258 { 615. } else { 638. });
        assert!(
            (0..1078)
                .filter(|&y| {
                    let x = (ratio * w as f64 + slope * (y as f64 - 539.0)).round() as usize;
                    mask.get(x, y)
                })
                .count()
                > 800
        );
        for y in 0..1078 {
            let x = (ratio * w as f64 + slope * (y as f64 - 539.0)).round() as usize;
            assert!(
                (x - width / 2..cut as usize).all(|u| mask.get(u, y)),
                "{w} row {y}"
            );
            if w == 1317 {
                assert!(mask.get(x, y), "{w} row {y}");
            } else {
                assert!((0..x - width / 2).all(|u| !mask.get(u, y)), "{w} row {y}");
            }
            if width == 12 && (80..1000).contains(&y) && y % 28 < 11 && y / 28 % 6 == 0 {
                let edge = x + width / 2 + if y % 5 == 1 { shoulder } else { 0 };
                assert!((edge..edge + 8).all(|u| !mask.get(u, y)));
            }
        }
    }
}

#[test]
fn divider_bar_partial_core_cannot_claim_a_certain_single() {
    let mut sheet = divider_sheet(4, 0.009, false, false);
    for y in 0..1101 {
        if y % 100 >= 63 || y == 0 {
            sheet.row_mut(y)[620..700].fill(255);
        }
    }
    let result = analyze_page(&sheet, &options(None, None)).unwrap();
    assert!(
        result.classification != LayoutClassification::SingleUncutPage || result.confidence <= 0.5
    );
}

#[test]
fn divider_bar_keeps_the_independently_repaired_gutter() {
    for (w, mid, drift, spans) in [
        (1258, 634, 5, [10, 11, 11, 11, 12, 13, 13, 15, 18, 19]),
        (1317, 648, 4, [11, 17, 17, 15, 16, 16, 15, 16, 16, 17]),
    ] {
        let mut sheet = GrayImage::new(w, 1078, 255);
        for y in 0..1078 {
            let x = (mid as f64 + drift as f64 * (539.0 - y as f64) / 539.0).round() as usize;
            let span = spans[y * 10 / 1078];
            let l = x - span / 2;
            let row = sheet.row_mut(y);
            // 33 ragged shoulders over the last 15%, all under 5 mm.
            let width = if w == 1258 && y >= 913 && (y - 913) % 5 <= ((y - 913) / 5) % 4 {
                29
            } else {
                span
            };
            row[l..l + width].fill(0);
            if (80..1000).contains(&y) && y % 28 < 11 {
                for i in 0..39 {
                    for start in [60 + i * 12, w - 70 - i * 12] {
                        row[start..start + 6].fill(0);
                    }
                }
            }
        }
        let result = analyze_page(&sheet, &options(None, None)).unwrap();
        assert_eq!(
            result.classification,
            LayoutClassification::TwoPageSpread,
            "{w}"
        );
        let cut = result.cutter_x.unwrap();
        // The existing certificate repairs onto clear paper beside the wedge.
        assert_eq!(cut, if w == 1258 { 614. } else { 640. });
        let geometry = result.source_cleanup_geometry.unwrap();
        let mask = crate::domain::source_geometry::rasterize_ribbons(&geometry.ribbons(), w, 1078);
        let mut remaining = [false; 2];
        for y in 0..1078 {
            for x in 550..w - 550 {
                if sheet.get(x, y) == 0 && !mask.get(x, y) {
                    remaining[usize::from(x >= cut.round() as usize)] = true;
                }
            }
        }
        assert_ne!(remaining, [true, true], "{w} cut {cut}");
        for y in 80..1000 {
            for x in (0..530).chain(w - 530..w) {
                assert!(
                    sheet.get(x, y) != 0 || !mask.get(x, y),
                    "{w} lost print {x} {y}"
                );
            }
        }
    }
}

#[test]
fn divider_bar_grain_is_cut_support_only() {
    // Scanner speckles persist for several rows. The wider left shoulder
    // also has a white scratch across the first eighth of the sheet.
    for persistence in [1, 4] {
        for (w, h, mid, slope, profile) in [
            (
                1290,
                1102,
                647,
                0.009,
                &[
                    9, 42, 74, 100, 100, 100, 95, 96, 75, 71, 72, 69, 65, 51, 45, 31,
                ][..],
            ),
            (
                1317,
                1078,
                648,
                -0.007,
                &[
                    23, 36, 38, 53, 56, 80, 95, 98, 97, 94, 98, 98, 100, 100, 100, 99, 96, 86, 60,
                    51, 37, 25,
                ][..],
            ),
            (
                1290,
                1102,
                647,
                -0.009,
                &[
                    25, 71, 99, 100, 100, 100, 99, 94, 78, 66, 60, 66, 82, 91, 92, 82, 67, 46, 18,
                ][..],
            ),
        ] {
            let mut sheet = GrayImage::new(w, h, 255);
            let mut seed = 72u32;
            let axis =
                |y: usize| (mid as f64 + slope * (y as f64 - h as f64 / 2.0)).round() as usize;
            let offset = profile.iter().position(|&v| v == 100).unwrap() + 1;
            let mut samples = vec![0; profile.len()];
            for y in 0..h {
                let row = sheet.row_mut(y);
                for (i, &density) in profile.iter().enumerate() {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    if (y + i) % persistence == 0 || y == 0 {
                        samples[i] = seed % 100;
                    }
                    if samples[i] < density && !(w == 1317 && y < 125 && (8..11).contains(&i)) {
                        row[axis(y) + i - offset] = 0;
                    }
                }
                if (70..h - 70).contains(&y) && y % 27 < 11 {
                    for i in 0..43 {
                        for start in [
                            axis(y) - offset - 9 - i * 12,
                            axis(y) - offset + profile.len() + 3 + i * 12,
                        ] {
                            row[start..start + 6].fill(0);
                        }
                    }
                }
            }
            let ink = super::local_ink(&sheet, 150.0);
            let owner = super::measure_tracks(&super::TrackSearch {
                raw: &sheet,
                ink: &ink,
                dpi: 150.,
                binding_hints: &[if persistence > 1 && w == 1317 {
                    655.
                } else {
                    mid as f64
                }],
                allow_divider: true,
                seam_supported: false,
                color: None,
                outer_sides: [true, true],
                manual_protected: None,
                x_height_px: Some(11.),
            });
            if persistence > 1 && w == 1317 {
                assert!(owner.divider.divider_x.is_some());
            }
            let mut support = scan_primitives::BinaryImage::new(w, h);
            for &(x, y) in &owner.divider.clear {
                support.set(x, y, true);
            }
            for y in (70..h - 70).filter(|y| y % 27 < 11) {
                let left = axis(y) - offset - 9;
                let right = axis(y) - offset + profile.len() + 3;
                assert!(
                    (left..left + 6)
                        .chain(right..right + 6)
                        .all(|x| !support.get(x, y)),
                    "print entered cutter support at {y}"
                );
            }
            // Grain is evidence for a cut only at measured black pixels.
            assert!((0..h).any(|y| support.get(mid, y)));
            assert!((0..h).all(|y| !support.get(mid, y) || sheet.get(mid, y) == 0));
            let must_split = w == 1317 || slope < 0. && persistence == 4;
            let result = crate::engine::render::analyze_page_with_document_prior(
                &sheet,
                &options(None, None),
                Some(spread_book(w, h)),
            )
            .unwrap();
            if !must_split && result.classification == LayoutClassification::SingleUncutPage {
                assert!(result.cutter_x.is_none());
                continue;
            }
            assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
            let geometry = result.source_cleanup_geometry.unwrap();
            let mask = crate::domain::source_geometry::rasterize_ribbons(&geometry.ribbons(), w, h);
            assert!((0..h).filter(|&y| mask.get(axis(y), y)).count() >= 50);
            assert!((0..h).all(|y| !mask.get(axis(y), y) || sheet.get(axis(y), y) == 0));
            assert!((0..h).any(|y| sheet.get(axis(y) + 7, y) == 0 && !mask.get(axis(y) + 7, y)));
        }
    }
}

#[test]
fn divider_bar_narrow_grain_beside_print() {
    let mut missed = Vec::new();
    for (w, h, mid, left, right, slope) in [
        (1290, 1102, 648, 2, 4, 0.0),
        (1222, 1045, 622, 2, 2, 0.0),
        (1317, 1078, 648, 9, 4, -0.007),
    ] {
        let axis = |y: usize| {
            (mid as isize + (slope * (y as f64 - h as f64 / 2.)).round() as isize) as usize
        };
        let mut sheet = GrayImage::new(w, h, 255);
        for y in 0..h {
            let x = axis(y);
            let row = sheet.row_mut(y);
            row[x - left..=x + right].fill(0);
            // Two neighbours change tone 70–145 times. A scratch interrupts
            // the otherwise solid left shoulder in the first band.
            if left == 9 && y < 125 {
                row[x - 7..x - 4].fill(255);
            }
            // Sparse pinholes break false diagonal paths through the solid shoulder.
            if left == 9 && y % 55 == 8 {
                row[x - left..x - 1].fill(255);
                row[x + 2] = 255;
            }
            if y % 16 < 5 {
                row[x + right - 1] = 255;
            }
            if y % 26 < 8 {
                row[x + right] = 255;
            }
            if (69..h - 70).contains(&y) && y % 47 < 11 {
                for i in 0..40 {
                    for a in [x - left - 8 - i * 12, x + right + 3 + i * 12] {
                        row[a..a + 6].fill(0);
                    }
                }
            }
        }
        let ink = super::local_ink(&sheet, 150.);
        let owner = super::measure_tracks(&super::TrackSearch {
            raw: &sheet,
            ink: &ink,
            dpi: 150.,
            binding_hints: &[if left == 9 { 655. } else { mid as f64 }],
            allow_divider: true,
            seam_supported: false,
            color: None,
            outer_sides: [true, true],
            manual_protected: None,
            x_height_px: Some(11.),
        });
        let mut support = scan_primitives::BinaryImage::new(w, h);
        for &(x, y) in &owner.divider.clear {
            support.set(x, y, true);
        }
        let mut blocked = 0;
        for y in 0..h {
            let x = axis(y);
            let edge = x + right;
            blocked += usize::from(sheet.get(edge, y) == 0 && !support.get(edge, y));
            if sheet.get(edge + 3, y) == 0 {
                assert!(!support.get(edge + 3, y) && !support.get(x - left - 3, y));
            }
        }
        // Protected edge rows can suggest the middle without clearing the cut.
        let limit = match w {
            1290 => 758,
            1222 => 720,
            _ => 742,
        };
        if blocked.abs_diff(limit) > 3 || owner.divider.divider_x.is_none() {
            missed.push((w, blocked, owner.divider.divider_x));
        }
    }
    assert!(missed.is_empty(), "{missed:?}");
}

fn check_serifs(period: usize, manual: bool) {
    let (w, h) = (1200, 800);
    let mut sheet = GrayImage::new(w, h, 255);
    for y in 0..h {
        let row = sheet.row_mut(y);
        row[596..604].fill(0);
        if y % 12 == 10 {
            row[604] = 0;
        }
        if y % period < 11 {
            for i in 0..36 {
                for x in [565 - i * 12, 619 + i * 12] {
                    row[x..x + 6].fill(0);
                }
            }
            // The 2-row serif reaches across the old cut on 7% of rows.
            row[607..612].fill(0);
            if y % period < 2 {
                row[605..607].fill(0);
            }
        }
    }
    let mut split = crate::split::observed_spread_at(w, h, 606., 0.9);
    if manual {
        split.diagnostics.fold_band = crate::split::FoldBand::measured(600., 607.);
    }
    let output = super::resolve(
        super::Input {
            rotated: &sheet,
            color: None,
            layout_plane: &sheet,
            threshold: Some(128),
            raw_source: &sheet,
            prepare_quality_raster: false,
            effective_dpi: 150.,
            calibration: super::PageCalibration::estimate(&sheet, 150., Default::default()),
            scale_x: 1.,
            full_width: w,
            full_height: h,
            options: &options(None, manual.then_some(606.)),
            document_prior: None,
            manual_protected: None,
        },
        &mut split,
    );
    if manual {
        assert_eq!(split.cutter_x, Some(606.));
    } else {
        // Both serif densities repair onto paper on the independent pass.
        assert_eq!(split.cutter_x, Some(589.));
    }
    let Some(cut) = split.cutter_x else {
        return;
    };
    let (left, right) = split.diagnostics.fold_band.edges(cut, w);
    let mask = output
        .ownership_mask
        .unwrap_or_else(|| std::sync::Arc::new(scan_primitives::BinaryImage::new(w, h)));
    let mut remaining = [false; 2];
    for y in 0..h {
        for x in 596..605 {
            if sheet.get(x, y) == 0 && !mask.get(x, y) {
                remaining[usize::from(x >= cut.round() as usize)] = true;
            }
        }
        for x in 0..w {
            if sheet.get(x, y) == 0 && !mask.get(x, y) {
                assert_ne!(
                    x < left.round() as usize,
                    x >= right.round() as usize,
                    "lost {x} {y}"
                );
            }
        }
        if y % period < 2 {
            assert!((605..612).all(|x| !mask.get(x, y)));
        }
    }
    assert_ne!(remaining, [true, true]);
}

#[test]
fn divider_bar_sparse_serifs() {
    check_serifs(28, false);
}
#[test]
fn divider_bar_six_percent_strokes() {
    check_serifs(33, false);
}
#[test]
fn divider_bar_manual_inset_over_letters() {
    check_serifs(28, true);
}

fn trial_cut(
    sheet: &GrayImage,
    old: f64,
    layout: LayoutMode,
    fold: Option<(f64, f64)>,
    keep: Option<&scan_primitives::BinaryImage>,
) -> (crate::split::SplitResult, super::Output) {
    let (w, h) = (sheet.width(), sheet.height());
    let mut split = crate::split::observed_spread_at(w, h, old, 0.9);
    if let Some((a, b)) = fold {
        split.diagnostics.fold_band = crate::split::FoldBand::measured(a, b);
    }
    seeded_trial(sheet, split, layout, keep)
}

fn seeded_trial(
    sheet: &GrayImage,
    split: crate::split::SplitResult,
    layout: LayoutMode,
    keep: Option<&scan_primitives::BinaryImage>,
) -> (crate::split::SplitResult, super::Output) {
    prior_trial(sheet, split, layout, keep, None)
}

fn prior_trial(
    sheet: &GrayImage,
    mut split: crate::split::SplitResult,
    layout: LayoutMode,
    keep: Option<&scan_primitives::BinaryImage>,
    document_prior: Option<crate::split::DocumentPrior>,
) -> (crate::split::SplitResult, super::Output) {
    let (w, h) = (sheet.width(), sheet.height());
    let mut request = options(None, None);
    request.layout = layout;
    let output = super::resolve(
        super::Input {
            rotated: sheet,
            color: None,
            layout_plane: sheet,
            threshold: Some(160),
            raw_source: sheet,
            prepare_quality_raster: false,
            effective_dpi: 150.,
            calibration: super::PageCalibration::estimate(sheet, 150., Default::default()),
            scale_x: 1.,
            full_width: w,
            full_height: h,
            options: &request,
            document_prior,
            manual_protected: keep,
        },
        &mut split,
    );
    (split, output)
}

#[test]
fn divider_bar_sustained_stems_stay_on_their_own_leaf() {
    for height in [30, 60, 200] {
        for width in 1..=3 {
            let mut sheet = divider_sheet(8, 0., false, false);
            for y in 300..300 + height {
                let row = sheet.row_mut(y);
                row[655 - width..655].fill(0);
                row[663..663 + width].fill(0);
            }
            let (split, output) = trial_cut(&sheet, 659., LayoutMode::Auto, None, None);
            let (l, r) = split
                .diagnostics
                .fold_band
                .edges(split.cutter_x.unwrap(), sheet.width());
            let mask = output.ownership_mask.unwrap();
            for y in 300..300 + height {
                for x in (655 - width..655).chain(663..663 + width) {
                    assert!(
                        !mask.get(x, y) && ((x as f64) < l) != ((x as f64) >= r),
                        "{width} {height} {x} {y}"
                    );
                }
            }
        }
    }
}

fn inclined_sheet(slope: f64, width: usize) -> GrayImage {
    let mut sheet = GrayImage::new(1200, 800, 255);
    for y in 0..800 {
        let x = (600. + slope * (y as f64 - 400.)).round() as usize;
        let l = x - width / 2;
        let r = l + width;
        let row = sheet.row_mut(y);
        row[l..r].fill(0);
        if y % 23 < 11 {
            for i in 0..40 {
                for a in [l - 8 - 12 * i, r + 2 + 12 * i] {
                    row[a..a + 6].fill(0);
                }
            }
        }
    }
    sheet
}

#[test]
fn divider_bar_failed_forced_trial_keeps_the_original_cut() {
    let sheet = inclined_sheet(0.024, 6);
    let (split, output) = trial_cut(&sheet, 602., LayoutMode::TwoPage, None, None);
    assert_eq!(split.cutter_x, Some(602.));
    assert!(output.geometry.unwrap().leaf_boundaries.is_none());
}

#[test]
fn divider_bar_cannot_cut_through_an_unproved_contact() {
    let mut sheet = inclined_sheet(0.010, 13);
    for y in 0..2 {
        sheet.row_mut(y)[603..610].fill(0);
    }
    let (split, output) = prior_trial(
        &sheet,
        crate::split::single_page(1200, 800),
        LayoutMode::Auto,
        None,
        Some(spread_book(1200, 800)),
    );
    assert!(split.cutter_x.is_none() && split.diagnostics.abstained);
    assert!(output
        .ownership_mask
        .is_none_or(|mask| (0..2).all(|y| (603..610).all(|x| !mask.get(x, y)))));
}

fn tonal_gutter(protect: bool) {
    let mut sheet = GrayImage::new(1200, 800, 255);
    let mut keep = scan_primitives::BinaryImage::new(1200, 800);
    for y in 0..800 {
        for x in 580usize..620 {
            sheet.set(x, y, (100 + 7 * x.abs_diff(600)) as u8);
        }
        if (320..340).contains(&y) {
            keep.set(605, y, true);
        }
    }
    if !protect {
        sheet.set(611, 300, 0);
    }
    let (split, _) = trial_cut(
        &sheet,
        600.,
        LayoutMode::Auto,
        Some((580., 620.)),
        protect.then_some(&keep),
    );
    assert_eq!(split.diagnostics.fold_band.has_suppression(600.), !protect);
}

#[test]
fn divider_bar_tonal_gutter_ignores_a_single_speck() {
    tonal_gutter(false);
}
#[test]
fn divider_bar_manual_protection_over_tonal_gutter() {
    tonal_gutter(true);
}

#[test]
fn divider_bar_long_attached_rules() {
    for slope in [0., 0.005] {
        for n in [200, 400, 600, 610, 720] {
            for start in [0, 800 - n] {
                let mut sheet = inclined_sheet(slope, 8);
                let edge = |y: usize| (600. + slope * (y as f64 - 400.)).round() as usize + 4;
                for y in start..start + n {
                    sheet.set(edge(y), y, 0);
                }
                let (split, output) = trial_cut(&sheet, 600., LayoutMode::Auto, None, None);
                if split.cutter_x.is_none() {
                    // An uncertified sheet must keep both the rule and the central strip.
                    if let Some(mask) = output.ownership_mask {
                        for y in start..start + n {
                            assert!(!mask.get(edge(y), y) && !mask.get(edge(y) - 4, y));
                        }
                    }
                    continue;
                }
                let mask = output.ownership_mask;
                let r = split
                    .cutter_x
                    .map_or(0., |cut| split.diagnostics.fold_band.edges(cut, 1200).1);
                for y in start..start + n {
                    assert!(
                        mask.as_ref().is_none_or(|m| !m.get(edge(y), y)) && edge(y) as f64 >= r,
                        "{slope} {n} {start} {y}"
                    );
                }
            }
        }
    }
}

#[test]
fn divider_bar_failed_single_needs_review() {
    let mut sheet = inclined_sheet(0.024, 6);
    for y in (0..800).step_by(9) {
        let x = (600. + 0.024 * (y as f64 - 400.)).round() as usize;
        sheet.set(x + 3, y, 0);
    }
    for layout in [LayoutMode::Auto, LayoutMode::Single] {
        let (split, output) =
            seeded_trial(&sheet, crate::split::single_page(1200, 800), layout, None);
        assert_eq!(split.cutter_x, None);
        assert_eq!(
            split.diagnostics.abstained,
            matches!(layout, LayoutMode::Auto)
        );
        assert!(output.ownership_mask.is_none_or(|mask| !mask.get(600, 400)));
    }
}

#[test]
fn divider_bar_protected_dot_vetoes_inset() {
    let mut sheet = GrayImage::new(1200, 800, 255);
    let mut keep = scan_primitives::BinaryImage::new(1200, 800);
    sheet.set(610, 100, 0);
    keep.set(610, 100, true);
    let (split, _) = trial_cut(
        &sheet,
        600.,
        LayoutMode::Auto,
        Some((580., 620.)),
        Some(&keep),
    );
    assert!(!split.diagnostics.fold_band.has_suppression(600.));
}

#[test]
fn divider_bar_small_landscape_offcut() {
    let mut sheet = inclined_sheet(0., 8);
    for y in (0..800).step_by(10) {
        sheet.set(604, y, 0);
    }
    let mut split = crate::split::observed_spread_at(1200, 800, 600., 0.9);
    split.classification = LayoutClassification::PageWithOffcut;
    let (split, output) = seeded_trial(&sheet, split, LayoutMode::Auto, None);
    assert_eq!(split.classification, LayoutClassification::SingleUncutPage);
    assert!(output.geometry.unwrap().leaf_boundaries.is_none());
}

#[test]
fn divider_bar_independent_gutter_repairs_first() {
    let mut sheet = inclined_sheet(0.005, 14);
    for y in 0..800 {
        sheet.row_mut(y)[609..640].fill(255);
    }
    for y in 0..5 {
        sheet.row_mut(y)[605..609].fill(0);
    }
    let (split, _) = trial_cut(&sheet, 606., LayoutMode::Auto, None, None);
    assert!(split.cutter_x.unwrap() > 609.);
}

#[path = "../../../tests/support/authored.rs"]
mod authored;

/// Compare authored pixels with both final rasters in source coordinates.
/// The fixture supplies print independently of scanner ink, even at a join.
fn assert_print_survives(
    print: &scan_primitives::BinaryImage,
    page: &crate::engine::render::PageCleanupResult,
) {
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
fn divider_bar_paragraph_keeps_letters_touching_the_grain() {
    use scan_primitives::BinaryImage;
    for (scale, gap, indent) in [(1, 1, false), (1, 2, true), (2, 3, true)] {
        let (w, h) = (1290 * scale, 1100 * scale);
        let mut sheet = GrayImage::new(w, h, 255);
        let mut print = BinaryImage::new(w, h);
        for y in 0..h {
            let row = y / scale;
            let center = (650. - 0.004 * (row as f64 - 100.)).round() as usize;
            let edge = center + 6;
            sheet.row_mut(y)[(center - 6) * scale..edge * scale].fill(0);
            if row % 7 == 0 {
                sheet.row_mut(y)[edge * scale..(edge + 1) * scale].fill(0);
            }
            if !(90..1010).contains(&row) || (row - 90) % 30 >= 16 {
                continue;
            }
            let line = (row - 90) / 30;
            let first = usize::from(indent);
            let start = 656 + gap + if indent && line == 0 { 45 } else { 0 };
            if (line == first || line == first + 1) && (row - 90) % 30 == 8 {
                sheet.row_mut(y)[edge * scale..start * scale].fill(0);
            }
            for i in 0..26 {
                let right = if i == 0 {
                    start
                } else {
                    start + 20 * i + if line == first + 1 { 25 } else { 0 }
                };
                for x in [70 + i * 20, right] {
                    let n = if i == 0 && line == first { 16 } else { 9 };
                    for dx in 0..n {
                        if dx < 3 || dx >= n - 3 || (6..9).contains(&((row - 90) % 30)) {
                            for xx in (x + dx) * scale..(x + dx + 1) * scale {
                                print.set(xx, y, true);
                                sheet.set(xx, y, 0);
                            }
                        }
                    }
                }
            }
        }
        let mut opts = options(None, None);
        opts.dpi = 150. * scale as f64;
        opts.layout = LayoutMode::TwoPage;
        opts.manual_skew_degrees = Some(0.);
        let page = clean_page(&sheet, &opts, 0).unwrap();
        assert_eq!(page.outputs.len(), 2);
        assert_print_survives(&print, &page);
    }
}

#[test]
fn divider_bar_preserves_the_existing_auto_cut_and_one_page_rule() {
    let sheet = uneven_newsprint();
    for layout in [LayoutMode::Single, LayoutMode::Auto] {
        let mut opts = options(None, None);
        opts.layout = layout;
        opts.manual_skew_degrees = Some(0.);
        opts.crop_content = false;
        let page = clean_page(&sheet, &opts, 0).unwrap();
        if matches!(layout, LayoutMode::Auto) {
            // The existing fold detector already splits this dense sheet.
            // The trial must not move its independently certified cut.
            assert_eq!(page.outputs.len(), 2);
            assert_eq!(page.cutter_x, Some(602.));
            continue;
        }
        assert_eq!(page.outputs.len(), 1);
        let leaf = &page.outputs[0];
        let transform = leaf.metadata.forward_transform.as_ref().unwrap();
        for y in 0..800 {
            for x in 596..604 + usize::from(y % 7 == 0) {
                let p =
                    transform.apply(scan_primitives::Point::new(x as f64 + 0.5, y as f64 + 0.5));
                assert!(
                    leaf.image.get(p.x as usize, p.y as usize) < 128,
                    "rule {x} {y}"
                );
            }
        }
    }
}

#[test]
fn divider_bar_retains_certified_offcut() {
    let mut sheet = inclined_sheet(0., 8);
    for y in (0..800).step_by(10) {
        sheet.set(604, y, 0);
    }
    // A genuinely safe offcut has a white corridor independent of the rule.
    for y in 0..800 {
        sheet.row_mut(y)[610..635].fill(255);
    }
    let mut split = crate::split::observed_spread_at(1200, 800, 620., 0.9);
    split.classification = LayoutClassification::PageWithOffcut;
    split.diagnostics.offcut_populated_score = 1.;
    let (split, _) = seeded_trial(&sheet, split, LayoutMode::Auto, None);
    assert_eq!(split.classification, LayoutClassification::PageWithOffcut);
    assert_eq!(split.cutter_x, Some(620.));
}

fn uneven_newsprint() -> GrayImage {
    let mut sheet = inclined_sheet(0., 8);
    for y in (0..800).step_by(7) {
        sheet.set(604, y, 0);
    }
    sheet
}

#[test]
fn divider_review_white_gutter_cannot_erase_a_nearby_rule() {
    let mut sheet = uneven_newsprint();
    for y in 0..800 {
        sheet.row_mut(y)[614..650].fill(255);
    }
    let (split, output) = trial_cut(&sheet, 630., LayoutMode::Auto, None, None);
    assert_eq!(split.cutter_x, Some(630.));
    assert!(output
        .ownership_mask
        .is_none_or(|m| !(0..800).any(|y| m.get(600, y))));
}

#[test]
fn divider_review_auto_keeps_a_newspaper_whole() {
    let sheet = uneven_newsprint();
    let (split, output) = seeded_trial(
        &sheet,
        crate::split::single_page(1200, 800),
        LayoutMode::Auto,
        None,
    );
    assert_eq!(split.cutter_x, None);
    assert!(split.diagnostics.abstained);
    let rule = scan_primitives::BinaryImage::from_fn_parallel(1200, 800, |x, y| {
        (596..604 + usize::from(y % 7 == 0)).contains(&x)
    });
    authored::assert_authored_pixels(&rule, |x, y| {
        output.ownership_mask.as_ref().is_none_or(|m| !m.get(x, y))
    });
}

#[test]
fn divider_review_missing_axis_cannot_claim_a_stem() {
    let mut sheet = inclined_sheet(0., 14);
    for y in 397..403 {
        sheet.row_mut(y)[593..607].fill(255);
        sheet.row_mut(y)[593..596].fill(0);
    }
    let (_, output) = trial_cut(&sheet, 600., LayoutMode::Auto, None, None);
    assert!(output
        .ownership_mask
        .is_none_or(|m| !(397..403).any(|y| m.get(595, y))));
}

fn spread_book(w: usize, h: usize) -> crate::split::DocumentPrior {
    use crate::split::{ClusterDimensions, CutterCorridor, DocumentPrior};
    DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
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
fn divider_review_only_an_independent_book_corridor_can_promote_a_single() {
    let mut sheet = uneven_newsprint();
    let book = spread_book(1200, 800);
    let mut weak = book;
    weak.cutter_corridor.as_mut().unwrap().anchor_count = 1;
    let mut drift = book;
    let c = drift.cutter_corridor.as_mut().unwrap();
    (c.low_ratio, c.high_ratio, c.expected_ratio) = (0.53, 0.55, 0.54);
    for prior in [weak, drift, spread_book(1400, 900), book] {
        let (split, output) = prior_trial(
            &sheet,
            crate::split::single_page(1200, 800),
            LayoutMode::Auto,
            None,
            Some(prior),
        );
        assert_eq!(split.cutter_x.is_some(), prior == book, "{prior:?}");
        for y in 0..800 {
            for x in 596..604 + usize::from(y % 7 == 0) {
                assert!(
                    output.ownership_mask.as_ref().is_none_or(|m| !m.get(x, y)),
                    "rule {x} {y} {prior:?}"
                );
            }
        }
        if prior == book {
            assert_eq!(
                split.decision_basis,
                crate::split::LayoutDecisionBasis::CohortReconciled
            );
        }
    }
    for y in (100..710).step_by(90) {
        sheet.row_mut(y)[100..1100].fill(0);
        sheet.row_mut(y + 1)[100..1100].fill(0);
    }
    let (split, output) = prior_trial(
        &sheet,
        crate::split::single_page(1200, 800),
        LayoutMode::Auto,
        None,
        Some(book),
    );
    assert!(split.cutter_x.is_none());
    let print =
        scan_primitives::BinaryImage::from_fn_parallel(1200, 800, |x, y| sheet.get(x, y) == 0);
    authored::assert_authored_pixels(&print, |x, y| {
        output.ownership_mask.as_ref().is_none_or(|m| !m.get(x, y))
    });
}

#[test]
fn divider_rail_sealed_plan() {
    let mut sheet = divider_sheet(15, 0., true, false);
    for y in 0..sheet.height() {
        sheet.row_mut(y)[1280..1285].fill(0);
    }
    let mut opts = options(None, None);
    opts.layout = LayoutMode::TwoPage;
    opts.crop_content = false;
    opts.manual_skew_degrees = Some(0.);
    let plan = analyze_page(&sheet, &opts).unwrap();
    let cut = plan.cutter_x.unwrap() / sheet.width() as f64;
    let geometry = plan.source_cleanup_geometry.unwrap();
    assert_eq!(geometry.ribbons().len(), 2);
    let mask = crate::domain::source_geometry::rasterize_ribbons(
        &geometry.ribbons(),
        sheet.width(),
        sheet.height(),
    );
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
        let mut img = GrayImage::new(w, h, 255);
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
        for y in 0..h {
            let x = axis(y);
            let a = x - bar / 2 - next() % 3;
            let b = x + bar / 2 + next() % 3;
            spans.push((a, b));
            let row = img.row_mut(y);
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
        }
        let mut opts = options(None, None);
        opts.layout = LayoutMode::TwoPage;
        opts.dpi = dpi as f64;
        opts.crop_content = false;
        opts.manual_skew_degrees = Some(0.);
        let p = clean_page(&img, &opts, 0).unwrap();
        assert_eq!(p.outputs.len(), 2);
        let print = scan_primitives::BinaryImage::from_fn_parallel(w, h, |x, y| {
            let (a, b) = spans[y];
            !(a..b).contains(&x) && img.get(x, y) == 0
        });
        assert_print_survives(&print, &p);
        for leaf in &p.outputs {
            let f = leaf.metadata.forward_transform.as_ref().unwrap();
            let mut residual = 0;
            for (y, &(a, b)) in spans.iter().enumerate() {
                residual += usize::from((a..b).any(|x| {
                    let q = f.apply(scan_primitives::Point::new(x as f64 + 0.5, y as f64 + 0.5));
                    q.x >= 0.
                        && q.y >= 0.
                        && q.x < leaf.image.width() as f64
                        && q.y < leaf.image.height() as f64
                        && leaf.image.get(q.x as usize, q.y as usize) < 128
                }));
            }
            assert_eq!(residual, 0, "{dpi} {bar} {:?}", leaf.metadata.half);
        }
    }
}

#[test]
fn divider_bar_grain_on_one_side_does_not_authorize_an_opposite_stem() {
    for mirror in [false, true] {
        let mut sheet = divider_sheet(8, 0., false, false);
        for y in (0..sheet.height()).step_by(5) {
            sheet.set(if mirror { 662 } else { 655 }, y, 255);
        }
        let stem = if mirror { 654 } else { 663 };
        for y in 300..330 {
            sheet.set(stem, y, 0);
        }
        let (split, result) = trial_cut(&sheet, 659., LayoutMode::Auto, None, None);
        assert!(split.cutter_x.is_some());
        let mask = result.ownership_mask.unwrap();
        assert!((300..330).all(|y| !mask.get(stem, y)));
        assert!(mask.get(659, 150));
    }
}

fn fragmented_bar() -> GrayImage {
    let mut sheet = divider_sheet(14, 0., false, false);
    for i in 1..20 {
        for y in i * 55..i * 55 + 4 {
            sheet.row_mut(y)[652..666].fill(255);
        }
    }
    sheet
}

#[test]
fn divider_beside_a_certified_cut_stops_at_intervening_print() {
    for letter in [false, true] {
        let mut sheet = uneven_newsprint();
        for y in 0..800 {
            sheet.row_mut(y)[605..640].fill(255);
        }
        if letter {
            for y in 422..434 {
                sheet.row_mut(y)[607..609].fill(0);
            }
        }
        let (split, out) = trial_cut(&sheet, 611., LayoutMode::Auto, None, None);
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
fn divider_twenty_pieces_bridge_only_empty_paper() {
    let sheet = fragmented_bar();
    let ink = super::local_ink(&sheet, 150.);
    let mut owner = super::measure_tracks(&super::TrackSearch {
        raw: &sheet,
        ink: &ink,
        dpi: 150.,
        binding_hints: &[659.],
        allow_divider: true,
        seam_supported: true,
        color: None,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(11.),
    });
    let pieces = owner.divider.clone().beside_cut(659, &ink.ink, 150., None);
    owner.adopt_divider(pieces, sheet.width(), sheet.height());
    let mask = owner.mask(sheet.width(), sheet.height());
    for i in 0..20 {
        assert!(mask.get(659, i * 55 + 25), "piece {i}");
    }
}

#[test]
fn divider_protected_gaps_survive_wire_replay() {
    let sheet = divider_sheet(14, 0., false, false);
    let mut keep = scan_primitives::BinaryImage::new(sheet.width(), sheet.height());
    for i in 1..20 {
        keep.set(659, i * 55, true);
    }
    let ink = super::local_ink(&sheet, 150.);
    let mut owner = super::measure_tracks(&super::TrackSearch {
        raw: &sheet,
        ink: &ink,
        dpi: 150.,
        binding_hints: &[659.],
        allow_divider: true,
        seam_supported: true,
        color: None,
        outer_sides: [true, true],
        manual_protected: Some(&keep),
        x_height_px: Some(11.),
    });
    let pieces = owner
        .divider
        .clone()
        .beside_cut(659, &ink.ink, 150., Some(&keep));
    owner.adopt_divider(pieces, sheet.width(), sheet.height());
    let record = SourceCleanupGeometry {
        schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
        rotation_degrees: OrthogonalRotation::None,
        grid_width_px: sheet.width() as u32,
        grid_height_px: sheet.height() as u32,
        leaf_boundaries: None,
        vertical_ownership: owner.encoded(),
    };
    record.validate(OrthogonalRotation::None, None).unwrap();
    assert_eq!(record.vertical_ownership.len(), 20);
    let replay: SourceCleanupGeometry =
        serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
    let mask = crate::domain::source_geometry::rasterize_ribbons(
        &replay.ribbons(),
        sheet.width() * 2,
        sheet.height() * 2,
    );
    for i in 1..20 {
        assert!(!mask.get(1318, i * 110));
    }
    for i in 0..20 {
        assert!(mask.get(1318, i * 110 + 50), "piece {i}");
    }
}

fn divider_letter(start: usize, end: usize) {
    let mut sheet = inclined_sheet(0., 14);
    for y in 0..800 {
        sheet.row_mut(y)[570..593].fill(255);
        sheet.row_mut(y)[607..630].fill(255);
    }
    sheet.set(592, 100, 0);
    for y in 396..408 {
        sheet.row_mut(y)[start..end].fill(0);
    }
    let (split, out) = prior_trial(
        &sheet,
        crate::split::single_page(1200, 800),
        LayoutMode::Auto,
        None,
        Some(spread_book(1200, 800)),
    );
    // A joined stroke has no proven boundary, even when it touches only one side.
    if start <= 607 {
        assert!(split.cutter_x.is_none());
        assert!(out
            .ownership_mask
            .is_none_or(|m| (396..408).all(|y| (start.min(593)..end).all(|x| !m.get(x, y)))));
        return;
    }
    let cut = split.cutter_x.expect("a paper gap separates the letter");
    assert!((593.0..607.0).contains(&cut));
    let mask = out.ownership_mask.unwrap();
    for y in 396..408 {
        assert!((start..end).all(|x| !mask.get(x, y)));
        assert_eq!(mask.get(600, y), start == 608, "{start} row {y}");
    }
    assert!(mask.get(600, 100));
}
#[test]
fn divider_letter_joined() {
    divider_letter(607, 615)
}
#[test]
fn divider_letter_one_pixel_away() {
    divider_letter(608, 616)
}
#[test]
fn divider_letter_crossing() {
    divider_letter(585, 615)
}

#[test]
fn divider_auto_rule_identity() {
    let sheet = uneven_newsprint();
    let mut opts = options(None, None);
    opts.layout = LayoutMode::Auto;
    opts.manual_skew_degrees = Some(0.);
    opts.crop_content = false;
    let page = clean_page(&sheet, &opts, 0).unwrap();
    assert_eq!(page.cutter_x, Some(602.));
    let mut lost = 0;
    let mut owned = 0;
    let geometry = page.source_cleanup_geometry.as_ref().unwrap();
    let mask = crate::domain::source_geometry::rasterize_ribbons(&geometry.ribbons(), 1200, 800);
    for y in 0..800 {
        for x in 596..604 + usize::from(y % 7 == 0) {
            let leaf = &page.outputs[usize::from(x >= 602)];
            let p = leaf
                .metadata
                .forward_transform
                .as_ref()
                .unwrap()
                .apply(scan_primitives::Point::new(x as f64 + 0.5, y as f64 + 0.5));
            owned += usize::from(mask.get(x, y));
            lost += usize::from(
                p.x < 0.
                    || p.y < 0.
                    || p.x >= leaf.image.width() as f64
                    || p.y >= leaf.image.height() as f64
                    || leaf.image.get(p.x as usize, p.y as usize) >= 128,
            );
        }
    }
    assert_eq!((owned, lost), (0, 0));
}
