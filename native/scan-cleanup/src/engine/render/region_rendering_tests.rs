use super::*;

#[test]
fn cropping_confirmed_photo_at_unit_scale_preserves_full_render_pixels() {
    let mut source = GrayImage::new(20, 20, 0);
    for y in 0..20 {
        for x in 0..20 {
            source.set(x, y, if (x + y) % 2 == 0 { 48 } else { 208 });
        }
    }
    let options = CleanupOptions {
        output_mode: OutputMode::Grayscale,
        ..CleanupOptions::default()
    };
    let region = Rect::new(0.0, 0.0, 20.0, 20.0);
    let render = |crop: Rect| {
        let plan = ComposedRenderPlan::new(
            region,
            Affine::scaling(1.0, 1.0),
            Affine::scaling(1.0, 1.0),
            None,
            20,
            20,
            crop,
        );
        prepare_render_planes(RasterPlaneInput {
            normalized: &source,
            routing_source: &source,
            routing_paper_reference: &std::sync::OnceLock::new(),
            color_source: None,
            tone_preservation_alpha: None,
            text_tone_diagnostics: None,
            options: &options,
            working_width: 20,
            working_height: 20,
            render_region: Some(crop),
            sampled_region: Some(crop),
            output_rect: region,
            render_plan: &plan,
            rendered_width: crop.width as usize,
            rendered_height: crop.height as usize,
            region,
            local_deskew_forward: Affine::scaling(1.0, 1.0),
            local_deskew_inverse: Affine::scaling(1.0, 1.0),
            dewarp_model: None,
            timings: &mut PageStageTimings::default(),
        })
        .unwrap()
        .rendered_gray
    };
    let full = render(region);
    assert_eq!(full.data(), source.data());
    let cropped = render(Rect::new(5.0, 5.0, 10.0, 10.0));
    for y in 0..10 {
        for x in 0..10 {
            assert_eq!(
                cropped.get(x, y),
                full.get(x + 5, y + 5),
                "a unit-scale photo crop must preserve the full render at ({x}, {y})"
            );
        }
    }
}

#[test]
fn blank_single_region_has_pinned_raster_and_blankness() {
    let source = GrayImage::new(12, 10, 255);
    let options = CleanupOptions {
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Bw,
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(source.width(), source.height());
    let result = run(Input {
        source: &source,
        routing_source: &source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        normalized: &source,
        analysis_normalized: &source,
        analysis_scale_x: 1.0,
        analysis_scale_y: 1.0,
        canonical_routing_sample: &source,
        canonical_leaf_source: &source,
        canonical_routing_dpi: options.dpi,
        calibration: PageCalibration::estimate(&source, options.dpi, CalibrationConfig::default()),
        color_source: None,
        acquisition_edge_mask: None,
        source_ownership_mask: None,
        analysis_picture_mask: None,
        faint_stroke_masks: [None, None],
        faint_core: None,
        source_picture_mask: None,
        halftone_zone_mask: None,
        spatial_tone_mask: None,
        chroma_picture_mask: None,
        tone_picture_mask: None,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        tone_preservation_alpha: None,
        text_mask: None,
        text_vicinity_mask: None,
        trusted_foreground_mask: None,
        options: &options,
        resolved_output_mode: options.output_mode.into(),
        source_page_index: 0,
        split: &split,
        spread_plan: None,
        spread_plan_at_dpi: &|_| None,
        region: Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
        half: PageHalf::Full,
        kind: blankness_policy::LeafKind::Blank,
        create_mixed_layers: false,
        create_mixed_composite: false,
        render_policy: PageRenderPolicy::COMPLETE,
        timings: &mut PageStageTimings::default(),
    })
    .expect("blank synthetic region should render");
    assert_eq!(result.metadata.output_width, source.width());
    assert_eq!(result.metadata.output_height, source.height());
    assert!(result.effectively_blank);
}

#[test]
fn mixed_region_processes_an_explicit_empty_picture_mask() {
    let source = GrayImage::new(12, 10, 32);
    let empty_picture = BinaryImage::new(12, 10);
    let options = CleanupOptions {
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Mixed,
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(source.width(), source.height());
    let result = run(Input {
        source: &source,
        routing_source: &source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        normalized: &source,
        analysis_normalized: &source,
        analysis_scale_x: 1.0,
        analysis_scale_y: 1.0,
        canonical_routing_sample: &source,
        canonical_leaf_source: &source,
        canonical_routing_dpi: options.dpi,
        kind: blankness_policy::LeafKind::Ordinary,
        calibration: PageCalibration::estimate(&source, options.dpi, CalibrationConfig::default()),
        color_source: None,
        acquisition_edge_mask: None,
        source_ownership_mask: None,
        analysis_picture_mask: None,
        faint_stroke_masks: [None, None],
        faint_core: None,
        source_picture_mask: Some(&empty_picture),
        halftone_zone_mask: None,
        spatial_tone_mask: None,
        chroma_picture_mask: None,
        tone_picture_mask: None,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        tone_preservation_alpha: None,
        text_mask: None,
        text_vicinity_mask: None,
        trusted_foreground_mask: None,
        options: &options,
        resolved_output_mode: options.output_mode.into(),
        source_page_index: 0,
        split: &split,
        spread_plan: None,
        spread_plan_at_dpi: &|_| None,
        region: Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
        half: PageHalf::Full,
        create_mixed_layers: true,
        create_mixed_composite: true,
        render_policy: PageRenderPolicy::COMPLETE,
        timings: &mut PageStageTimings::default(),
    })
    .expect("Mixed processing with an empty picture mask should succeed");

    assert!(!result.effectively_blank);
    assert_eq!(
        result
            .picture_mask
            .expect("empty mask is preserved")
            .count_black(),
        0
    );
    assert_eq!((result.image.width(), result.image.height()), (12, 10));
}

fn affine_planes(
    source: &GrayImage,
    color_source: Option<&RgbImage>,
    region: Rect,
    inverse: Affine,
    output_mode: OutputMode,
) -> RasterPlaneOutput {
    let (width, height) = (region.width as usize, region.height as usize);
    let forward = inverse.inverse().unwrap();
    let output_rect = Rect::new(0.0, 0.0, region.width, region.height);
    let plan = ComposedRenderPlan::new(region, forward, inverse, None, width, height, output_rect);
    prepare_render_planes(RasterPlaneInput {
        normalized: source,
        routing_source: source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        color_source,
        tone_preservation_alpha: None,
        text_tone_diagnostics: None,
        options: &CleanupOptions {
            output_mode,
            ..CleanupOptions::default()
        },
        working_width: width,
        working_height: height,
        render_region: None,
        sampled_region: None,
        output_rect,
        render_plan: &plan,
        rendered_width: width,
        rendered_height: height,
        region,
        local_deskew_forward: forward,
        local_deskew_inverse: inverse,
        dewarp_model: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("affine raster plan should be valid")
}

#[test]
fn raster_stage_preserves_grayscale_source_pixels_on_identity_plan() {
    let source = GrayImage::from_vec(4, 3, 4, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
        .expect("synthetic grayscale raster dimensions must be valid");
    let region = Rect::new(0.0, 0.0, 4.0, 3.0);
    let planes = |mode| affine_planes(&source, None, region, Affine::IDENTITY, mode);
    let output = planes(OutputMode::Bw);

    assert_eq!(output.rendered_gray.data(), source.data());
    assert_eq!(
        output.rendered_source_gray.as_ref().map(GrayImage::data),
        Some(source.data())
    );
    assert!(output.rendered_color.is_none());
    assert!(output.rendered_tone_alpha.is_none());
    // Continuous output publishes the cleaned tonal plane alone.
    let grayscale = planes(OutputMode::Grayscale);
    assert_eq!(grayscale.rendered_gray.data(), source.data());
    assert!(grayscale.rendered_source_gray.is_none());
}

#[test]
fn continuous_deskew_preserves_thin_stems_without_ringing_or_sibling_ink() {
    // Padded gray rows, saturated siblings and one-pixel stems on midtone paper.
    let mut source = GrayImage::with_stride(96, 80, 100, 0);
    let mut color = RgbImage::new(96, 80, [0; 3]);
    let region = Rect::new(4.0, 0.0, 88.0, 80.0);
    for y in 0..80 {
        for x in 0..88 {
            let stroke = x % 8 == 3 || (y == 35 && (16..84).contains(&x));
            let value = if stroke { 48 } else { 208 };
            source.set(x + 4, y, value);
            color.set(x + 4, y, [value, 250 - value, 117]);
        }
    }
    let render = |degrees: f64| {
        let inverse = Affine::translation(-44.0, -40.0)
            .then(Affine::rotation_radians(degrees.to_radians()))
            .then(Affine::translation(44.0, 40.0));
        let gray = affine_planes(&source, None, region, inverse, OutputMode::Grayscale);
        let rgb = affine_planes(&source, Some(&color), region, inverse, OutputMode::Color);
        (gray.rendered_gray, rgb.rendered_color.unwrap())
    };

    // At a quarter-pixel shift the stem should retain most of its contrast,
    // with no light halo on its paper side. This angle matches a 150 dpi scan.
    let (gray, rgb) = render(0.384765625);
    for (x, y, paper_x, paper_y) in [(43, 2, 44, 2), (80, 35, 80, 36)] {
        let stroke = gray.get(x, y);
        assert!(
            (65..=75).contains(&stroke),
            "stroke at ({x}, {y}) went from 48 to {stroke}"
        );
        assert_eq!(gray.get(paper_x, paper_y), 208);
        assert_eq!(rgb.get(x, y), [stroke, 250 - stroke, 117]);
        assert_eq!(rgb.get(paper_x, paper_y), [208, 42, 117]);
    }
    for y in 0..80 {
        for x in [0, 87] {
            assert!(gray.get(x, y) >= 208);
            let [r, g, b] = rgb.get(x, y);
            assert!(r >= 208 && g >= 42 && b >= 117);
        }
    }
    // Deskew tends continuously to the integer crop. These displacements
    // change a pixel by less than half a level, even at the outer corners.
    for angle in [0.0, 0.001] {
        let (gray, rgb) = render(angle);
        for y in 0..80 {
            assert_eq!(gray.row(y), &source.row(y)[4..92]);
            assert_eq!(rgb.row(y), &color.row(y)[12..276]);
        }
    }
}

#[test]
fn affine_reduction_and_bilevel_thresholds_keep_antialiasing() {
    let mut source = GrayImage::new(36, 36, 208);
    let mut color = RgbImage::new(36, 36, [208; 3]);
    for y in 0..36 {
        for x in (1..36).step_by(3) {
            source.set(x, y, 48);
            color.set(x, y, [48; 3]);
        }
    }
    let region = Rect::new(0.0, 0.0, 36.0, 36.0);
    // A center-only sample would turn every reduced stripe into solid ink.
    let reduced = |mode| {
        affine_planes(
            &source,
            Some(&color),
            region,
            Affine::scaling(3.0, 3.0),
            mode,
        )
    };
    assert_eq!(reduced(OutputMode::Grayscale).rendered_gray.get(3, 3), 168);
    assert_eq!(
        reduced(OutputMode::Color).rendered_color.unwrap().get(3, 3),
        [168; 3]
    );

    for mode in [OutputMode::Bw, OutputMode::Mixed] {
        let inverse = Affine::rotation_radians(0.001_f64.to_radians());
        let planes = affine_planes(&source, Some(&color), region, inverse, mode);
        assert_eq!(planes.rendered_gray.get(10, 10), 88);
        assert_eq!(planes.rendered_source_gray.unwrap().get(10, 10), 88);
        assert_eq!(
            planes.rendered_color.map(|rgb| rgb.get(10, 10)),
            (mode == OutputMode::Mixed).then_some([88; 3])
        );
    }
}

#[test]
fn raster_stage_keeps_optional_color_and_alpha_planes_aligned() {
    let source = GrayImage::new(3, 2, 80);
    let color = RgbImage::from_vec(
        3,
        2,
        vec![
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
        ],
    )
    .expect("synthetic RGB raster dimensions must be valid");
    let alpha = GrayImage::from_vec(3, 2, 3, vec![20, 40, 60, 80, 100, 120])
        .expect("synthetic alpha dimensions must be valid");
    let options = CleanupOptions {
        output_mode: OutputMode::Color,
        ..CleanupOptions::default()
    };
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 3.0, 2.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        3,
        2,
        Rect::new(0.0, 0.0, 3.0, 2.0),
    );
    let output = prepare_render_planes(RasterPlaneInput {
        normalized: &source,
        routing_source: &source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        color_source: Some(&color),
        tone_preservation_alpha: Some(&alpha),
        text_tone_diagnostics: None,
        options: &options,
        working_width: 3,
        working_height: 2,
        render_region: None,
        sampled_region: None,
        output_rect: Rect::new(0.0, 0.0, 3.0, 2.0),
        render_plan: &plan,
        rendered_width: 3,
        rendered_height: 2,
        region: Rect::new(0.0, 0.0, 3.0, 2.0),
        local_deskew_forward: Affine::scaling(1.0, 1.0),
        local_deskew_inverse: Affine::scaling(1.0, 1.0),
        dewarp_model: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("identity color plan should be valid");

    assert_eq!(
        output.rendered_color.expect("color plane is present"),
        color
    );
    let rendered_alpha = output.rendered_tone_alpha.expect("alpha plane is present");
    assert_eq!((rendered_alpha.width(), rendered_alpha.height()), (3, 2));
    assert_eq!(
        rendered_alpha.data(),
        alpha.data(),
        "an identity render must preserve tone-protection alpha bytes"
    );
    assert_eq!(output.rendered_gray, GrayImage::new(3, 2, 255));
}

#[test]
fn bw_raster_stage_skips_unused_rgb_rendering() {
    let source = GrayImage::new(3, 2, 80);
    let color = RgbImage::from_vec(
        3,
        2,
        vec![
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
        ],
    )
    .expect("synthetic RGB raster dimensions must be valid");
    let options = CleanupOptions {
        output_mode: OutputMode::Bw,
        ..CleanupOptions::default()
    };
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 3.0, 2.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        3,
        2,
        Rect::new(0.0, 0.0, 3.0, 2.0),
    );
    let output = prepare_render_planes(RasterPlaneInput {
        normalized: &source,
        routing_source: &source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        color_source: Some(&color),
        tone_preservation_alpha: None,
        text_tone_diagnostics: None,
        options: &options,
        working_width: 3,
        working_height: 2,
        render_region: None,
        sampled_region: None,
        output_rect: Rect::new(0.0, 0.0, 3.0, 2.0),
        render_plan: &plan,
        rendered_width: 3,
        rendered_height: 2,
        region: Rect::new(0.0, 0.0, 3.0, 2.0),
        local_deskew_forward: Affine::scaling(1.0, 1.0),
        local_deskew_inverse: Affine::scaling(1.0, 1.0),
        dewarp_model: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("identity bw plan should be valid");

    assert!(output.rendered_color.is_none());
    assert_eq!(output.rendered_gray, source);
}

#[test]
fn ocr_polarity_only_bw_preserves_source_pixels_independent_of_normalized_plane() {
    let mut source = GrayImage::new(64, 48, 224);
    for y in 8..40 {
        for x in 10..54 {
            if (x + y) % 7 == 0 {
                source.set(x, y, 32);
            }
        }
    }
    let mismatched_normalized = GrayImage::new(64, 48, 128);
    let options = CleanupOptions {
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Bw,
        normalize_illumination: false,
        crop_content: false,
        match_page_size: false,
        ocr_mode: true,
        ocr_polarity_only: true,
        dpi: 300.0,
        source_dpi: Some(300.0),
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(source.width(), source.height());
    let result = run(Input {
        source: &source,
        routing_source: &source,
        routing_paper_reference: &std::sync::OnceLock::new(),
        normalized: &mismatched_normalized,
        analysis_normalized: &source,
        analysis_scale_x: 1.0,
        analysis_scale_y: 1.0,
        canonical_routing_sample: &source,
        canonical_leaf_source: &source,
        canonical_routing_dpi: options.dpi,
        calibration: PageCalibration::estimate(&source, options.dpi, CalibrationConfig::default()),
        color_source: None,
        acquisition_edge_mask: None,
        source_ownership_mask: None,
        analysis_picture_mask: None,
        faint_stroke_masks: [None, None],
        faint_core: None,
        source_picture_mask: None,
        halftone_zone_mask: None,
        spatial_tone_mask: None,
        chroma_picture_mask: None,
        tone_picture_mask: None,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        tone_preservation_alpha: None,
        text_mask: None,
        text_vicinity_mask: None,
        trusted_foreground_mask: None,
        options: &options,
        resolved_output_mode: options.output_mode.into(),
        source_page_index: 0,
        split: &split,
        spread_plan: None,
        spread_plan_at_dpi: &|_| None,
        region: Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
        half: PageHalf::Full,
        kind: blankness_policy::LeafKind::Ordinary,
        create_mixed_layers: false,
        create_mixed_composite: false,
        render_policy: PageRenderPolicy::COMPLETE,
        timings: &mut PageStageTimings::default(),
    })
    .expect("ocr polarity-only region render should succeed");

    assert_eq!(result.image.to_gray().data(), source.data());
}

#[test]
fn mask_stage_preserves_overlapping_confirmed_ownership_pixels() {
    let normalized = GrayImage::new(8, 4, 255);
    let mut picture = BinaryImage::new(8, 4);
    picture.set(2, 1, true);
    let mut spatial = BinaryImage::new(8, 4);
    spatial.set(5, 1, true);
    let mut text_vicinity = BinaryImage::new(8, 4);
    text_vicinity.set(2, 1, true);
    text_vicinity.set(5, 1, true);
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 8.0, 4.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        8,
        4,
        Rect::new(0.0, 0.0, 8.0, 4.0),
    );
    let options = CleanupOptions {
        output_mode: OutputMode::Mixed,
        ..CleanupOptions::default()
    };
    let output = prepare_region_masks(MaskPreparationInput {
        normalized: &normalized,
        render_plan: &plan,
        rendered_width: 8,
        rendered_height: 4,
        source_picture_mask: Some(&picture),
        halftone_zone_mask: None,
        spatial_tone_mask: Some(&spatial),
        chroma_picture_mask: None,
        tone_picture_mask: None,
        text_vicinity_mask: Some(&text_vicinity),
        text_mask: None,
        trusted_foreground_mask: None,
        acquisition_edge_mask: None,
        half: PageHalf::Full,
        region: Rect::new(0.0, 0.0, 8.0, 4.0),
        options: &options,
        preserve_confirmed_photo_tones: true,
        text_line_count: 2,
        timings: &mut PageStageTimings::default(),
    });

    let picture = output
        .rendered_picture_mask
        .expect("confirmed ownership must produce a mask");
    assert_eq!(picture.count_black(), 2);
    assert!(picture.get(2, 1));
    assert!(picture.get(5, 1));
}

#[test]
fn blankness_policy_fails_closed_for_a_forced_blank_leaf() {
    let source = GrayImage::new(64, 64, 255);
    let options = CleanupOptions::default();
    let output = resolve_blankness_policy(BlanknessPolicyInput {
        canonical_leaf_source: &source,
        canonical_routing_dpi: 300.0,
        kind: blankness_policy::LeafKind::Blank,
        content_present: false,
        leaf_manual_override: false,
        options: &options,
        manual_protected_mask: None,
        rendered_picture_mask: None,
        rendered_text_mask: None,
        rendered_trusted_foreground_mask: None,
        half: PageHalf::Full,
    });

    assert!(output.effectively_blank);
    assert!(output.fold_edge_blank_leaf);
    assert!(output.unowned_fold_edge_blank_leaf);
    assert!(output.ink_ownership_mask.is_none());
    assert!(!output.trusted_selection_applied);
}

#[test]
fn bilevel_stage_keeps_owned_pixels_through_fold_filtering() {
    let source = GrayImage::new(8, 8, 0);
    let mut trusted = BinaryImage::new(8, 8);
    trusted.set(2, 2, true);
    trusted.set(5, 5, true);
    let split = crate::split::single_page(8, 8);
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 8.0, 8.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        8,
        8,
        Rect::new(0.0, 0.0, 8.0, 8.0),
    );
    let options = CleanupOptions {
        output_mode: OutputMode::Bw,
        source_has_bilevel_layer: true,
        ..CleanupOptions::default()
    };
    let output = process_bilevel_output(BilevelProcessingInput {
        rendered_gray: source.clone(),
        rendered_source_gray: source.clone(),
        spread_source: &source,
        canonical_routing_sample: &source,
        options: &options,
        spread_plan: None,
        calibration: PageCalibration::estimate(&source, 300.0, CalibrationConfig::default()),
        rendered_picture_mask: None,
        rendered_text_mask: None,
        rendered_text_vicinity_mask: None,
        rendered_trusted_foreground_mask: Some(&trusted),
        rendered_acquisition_edge_mask: None,
        rendered_manual_picture_mask: None,
        rendered_manual_protected_mask: None,
        ink_ownership_mask: None,
        normalized_width: 8,
        normalized_height: 8,
        source_page_index: 0,
        half: PageHalf::Full,
        split: &split,
        region: Rect::new(0.0, 0.0, 8.0, 8.0),
        render_plan: &plan,
        source_content_box: None,
        fold_edge_blank_leaf: false,
        unowned_fold_edge_blank_leaf: false,
        suppress_bilevel_collapse: false,
        effectively_blank: false,
        pale_tonal_structure: false,
        timings: &mut PageStageTimings::default(),
    });

    let CleanupRaster::Bilevel(image) = output.image else {
        panic!("trusted B&W stage must emit a binary raster");
    };
    assert_eq!(image.count_black(), 2);
    assert!(image.get(2, 2));
    assert!(image.get(5, 5));
}

#[test]
fn mixed_stage_preserves_picture_partition_and_builds_layers() {
    let source = GrayImage::new(8, 8, 96);
    let mut picture = BinaryImage::new(8, 8);
    for y in 1..7 {
        for x in 1..7 {
            picture.set(x, y, true);
        }
    }
    let options = CleanupOptions {
        output_mode: OutputMode::Mixed,
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(8, 8);
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 8.0, 8.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        8,
        8,
        Rect::new(0.0, 0.0, 8.0, 8.0),
    );
    let output = process_mixed_output(MixedProcessingInput {
        rendered_source_ownership: None,
        rendered_gray: source.clone(),
        rendered_source_gray: source.clone(),
        spread_source: &source,
        rendered_color: &None,
        rendered_picture_mask: &Some(picture),
        rendered_chroma_picture_mask: &None,
        rendered_text_vicinity_mask: &None,
        rendered_text_mask: &None,
        rendered_trusted_foreground_mask: &None,
        rendered_acquisition_edge_mask: None,
        rendered_manual_picture_mask: None,
        rendered_manual_protected_mask: None,
        canonical_routing_sample: &source,
        options: &options,
        spread_plan: None,
        calibration: PageCalibration::estimate(&source, 300.0, CalibrationConfig::default()),
        ink_ownership_mask: &None,
        source_page_index: 0,
        half: PageHalf::Full,
        split: &split,
        region: Rect::new(0.0, 0.0, 8.0, 8.0),
        render_plan: &plan,
        source_content_box: None,
        fold_edge_blank_leaf: false,
        unowned_fold_edge_blank_leaf: false,
        suppress_bilevel_collapse: false,
        pale_tonal_structure: false,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        create_mixed_layers: true,
        create_mixed_composite: true,
        deskew: DeskewResult {
            angle_degrees: 0.0,
            confidence: 1.0,
            accepted: false,
        },
        effective_dewarp: false,
        timings: &mut PageStageTimings::default(),
    });

    let CleanupRaster::Gray(image) = output.image else {
        panic!("Mixed stage must emit its gray composite");
    };
    assert_eq!((image.width(), image.height()), (8, 8));
    let layers = output
        .mixed_layers
        .expect("Mixed stage should build layers");
    assert_eq!(
        (layers.background.width(), layers.background.height()),
        (8, 8)
    );
    assert!(layers.background.get(3, 3) < 255);
    assert!(layers.color_background.is_none());
}

#[test]
fn mixed_stage_accepts_absent_picture_mask_as_picture_free_output() {
    let source = GrayImage::new(8, 8, 96);
    let options = CleanupOptions {
        output_mode: OutputMode::Mixed,
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(8, 8);
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 8.0, 8.0),
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        8,
        8,
        Rect::new(0.0, 0.0, 8.0, 8.0),
    );
    let output = process_mixed_output(MixedProcessingInput {
        rendered_source_ownership: None,
        rendered_gray: source.clone(),
        rendered_source_gray: source.clone(),
        spread_source: &source,
        rendered_color: &None,
        rendered_picture_mask: &None,
        rendered_chroma_picture_mask: &None,
        rendered_text_vicinity_mask: &None,
        rendered_text_mask: &None,
        rendered_trusted_foreground_mask: &None,
        rendered_acquisition_edge_mask: None,
        rendered_manual_picture_mask: None,
        rendered_manual_protected_mask: None,
        canonical_routing_sample: &source,
        options: &options,
        spread_plan: None,
        calibration: PageCalibration::estimate(&source, 300.0, CalibrationConfig::default()),
        ink_ownership_mask: &None,
        source_page_index: 0,
        half: PageHalf::Full,
        split: &split,
        region: Rect::new(0.0, 0.0, 8.0, 8.0),
        render_plan: &plan,
        source_content_box: None,
        fold_edge_blank_leaf: false,
        unowned_fold_edge_blank_leaf: false,
        suppress_bilevel_collapse: false,
        pale_tonal_structure: false,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        create_mixed_layers: false,
        create_mixed_composite: false,
        deskew: DeskewResult {
            angle_degrees: 0.0,
            confidence: 1.0,
            accepted: false,
        },
        effective_dewarp: false,
        timings: &mut PageStageTimings::default(),
    });

    assert!(output.mixed_layers.is_none());
    assert_eq!(output.color_image, None);
    assert_eq!(output.emitted_output_mode, OutputMode::Grayscale);
    assert_eq!((output.image.width(), output.image.height()), (8, 8));
}

#[test]
fn payload_crop_keeps_all_planes_on_one_aligned_rectangle() {
    let mut image = GrayImage::new(4, 4, 0);
    image.set(1, 1, 11);
    let mut picture_mask = BinaryImage::new(4, 4);
    picture_mask.set(1, 1, true);
    let mut tone_alpha = GrayImage::new(4, 4, 0);
    tone_alpha.set(1, 1, 22);
    let mut foreground_mask = BinaryImage::new(4, 4);
    foreground_mask.set(1, 1, true);
    let mut foreground_alpha = GrayImage::new(4, 4, 0);
    foreground_alpha.set(1, 1, 33);
    let layers = MixedLayers {
        foreground_mask,
        foreground_alpha: Some(foreground_alpha),
        background: GrayImage::new(4, 4, 44),
        color_background: None,
        source_mrc: false,
    };
    let output = apply_payload_crop(PayloadCropInput {
        image: CleanupRaster::Gray(image),
        color_image: None,
        picture_mask: Some(picture_mask),
        tone_alpha: Some(tone_alpha),
        mixed_layers: Some(layers),
        render_region: Some(Rect::new(1.0, 1.0, 2.0, 2.0)),
        sampled_region: Some(Rect::new(0.0, 0.0, 4.0, 4.0)),
    });

    let CleanupRaster::Gray(image) = output.image else {
        panic!("payload crop must retain the gray plane");
    };
    assert_eq!((image.width(), image.height()), (2, 2));
    assert_eq!(image.get(0, 0), 11);
    assert!(output.picture_mask.unwrap().get(0, 0));
    assert_eq!(output.tone_alpha.unwrap().get(0, 0), 22);
    let layers = output.mixed_layers.unwrap();
    assert!(layers.foreground_mask.get(0, 0));
    assert_eq!(layers.foreground_alpha.unwrap().get(0, 0), 33);
    assert_eq!(
        (layers.background.width(), layers.background.height()),
        (2, 2)
    );
}

/// A 150 dpi spread with a text block on its left leaf. Its right leaf is
/// empty, or holds only a two-digit folio printed at `folio_gray`.
fn spread_with_a_folio_leaf(folio_gray: Option<u8>) -> GrayImage {
    let mut spread = GrayImage::new(1_754, 1_240, 255);
    let mut hollow_glyph = |left: usize, top: usize, width, height, stroke, gray| {
        for dy in 0..height {
            for dx in 0..width {
                if dx < stroke || dx >= width - stroke || dy < stroke || dy >= height - stroke {
                    spread.set(left + dx, top + dy, gray);
                }
            }
        }
    };
    for top in (150..1_090).step_by(24) {
        for left in (120..757).step_by(9) {
            hollow_glyph(left, top, 6, 10, 2, 25);
        }
    }
    if let Some(gray) = folio_gray {
        for digit in 0..2 {
            hollow_glyph(1_315 + digit * 15, 1_060, 12, 20, 3, gray);
        }
    }
    spread
}

#[test]
fn cropped_rules_touching_any_leaf_boundary_keep_their_print() {
    let options = CleanupOptions {
        dpi: 150.,
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Grayscale,
        manual_skew_degrees: Some(0.),
        skip_blank_pages: true,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        ..CleanupOptions::default()
    };
    let mut counts = Vec::new();
    let mut expected = Vec::new();
    for length in [300, 600] {
        let start = (600 - length) / 2;
        for (x, y, w, h) in [
            (start, 0, length, 10),
            (start, 590, length, 10),
            (0, start, 10, length),
            (590, start, 10, length),
        ] {
            let mut source = GrayImage::new(640, 640, 255);
            for row in y + 20..y + 20 + h {
                source.row_mut(row)[x + 20..x + 20 + w].fill(0);
            }
            let cropped = crop_gray(&source, Rect::new(20., 20., 600., 600.));
            let result = clean_page(&cropped, &options, 0).unwrap();
            counts.push(result.outputs.first().map(|page| {
                page.image
                    .to_gray()
                    .data()
                    .iter()
                    .filter(|&&v| v < 128)
                    .count()
            }));
            expected.push(Some(length * 10));
        }
    }
    let split = CleanupOptions {
        layout: crate::LayoutMode::TwoPage,
        manual_split_x: Some(crate::NormalizedSplit {
            x: 0.5,
            rotation: options.rotation,
        }),
        ..options
    };
    for x in [590, 600] {
        let mut source = GrayImage::new(1200, 600, 255);
        for row in 150..450 {
            source.row_mut(row)[x..x + 10].fill(0);
        }
        let result = clean_page(&source, &split, 0).unwrap();
        counts.push(result.outputs.first().map(|page| {
            page.image
                .to_gray()
                .data()
                .iter()
                .filter(|&&v| v < 128)
                .count()
        }));
        expected.push(Some(3000));
    }
    assert_eq!(counts, expected);
}

#[test]
fn detached_rules_at_all_four_margins_keep_their_leaf() {
    let options = CleanupOptions {
        dpi: 150.,
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Grayscale,
        manual_skew_degrees: Some(0.),
        skip_blank_pages: true,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        ..CleanupOptions::default()
    };
    let mut counts = Vec::new();
    for (x, y, w, h) in [
        (150, 8, 300, 10),
        (150, 582, 300, 10),
        (8, 150, 10, 300),
        (582, 150, 10, 300),
    ] {
        let mut source = GrayImage::new(600, 600, 250);
        for row in y..y + h {
            source.row_mut(row)[x..x + w].fill(25);
        }
        let result = clean_page(&source, &options, 0).unwrap();
        counts.push(result.outputs.first().map(|page| {
            page.image
                .to_gray()
                .data()
                .iter()
                .filter(|&&v| v < 128)
                .count()
        }));
    }
    assert_eq!(counts, [Some(3000); 4]);

    // Same shape at the measured transition from the white scanner surround
    // to toned paper. Only this strip belongs to the scanner.
    let mut bed = GrayImage::new(600, 600, 230);
    for y in 0..8 {
        bed.row_mut(y).fill(255);
    }
    for y in 8..18 {
        bed.row_mut(y)[150..450].fill(25);
    }
    assert!(clean_page(&bed, &options, 0).unwrap().outputs.is_empty());
    for y in 22..27 {
        bed.row_mut(y)[200..202].fill(25);
    }
    assert_eq!(clean_page(&bed, &options, 0).unwrap().outputs.len(), 1);
}

#[test]
fn inset_rules_near_either_end_are_not_a_scanner_strip() {
    for (scale, bottom, paper, thickness, gap) in [(1, true, 240, 8, 16), (2, false, 250, 10, 24)] {
        let side = 600 * scale;
        let mut source = GrayImage::new(side, side, paper);
        let length = 8 * thickness;
        for i in 0..4 {
            let x = (100 + i * (length + gap)) * scale;
            for row in scale..(thickness + 1) * scale {
                let y = if bottom { side - row - 1 } else { row };
                source.row_mut(y)[x..x + length * scale].fill(25);
            }
        }
        let options = CleanupOptions {
            dpi: 150. * scale as f64,
            layout: crate::LayoutMode::Single,
            output_mode: OutputMode::Grayscale,
            manual_skew_degrees: Some(0.),
            skip_blank_pages: true,
            crop_content: false,
            match_page_size: false,
            normalize_illumination: false,
            ..CleanupOptions::default()
        };
        let result = clean_page(&source, &options, 0).unwrap();
        assert_eq!(result.outputs.len(), 1);
        let gray = result.outputs[0].image.to_gray();
        assert_eq!(
            gray.data().iter().filter(|&&v| v < 128).count(),
            4 * length * thickness * scale * scale
        );
    }
}

fn assert_skip_blank_pages_keeps_faint_folio_leaf(output_mode: OutputMode) {
    let options = CleanupOptions {
        dpi: 150.0,
        output_mode,
        match_page_size: false,
        skip_blank_pages: true,
        layout: crate::LayoutMode::TwoPage,
        manual_split_x: Some(crate::NormalizedSplit {
            x: 0.5,
            rotation: OrthogonalRotation::None,
        }),
        ..CleanupOptions::default()
    };

    // No pixel of this folio is below the level blankness counts as ink,
    // and content detection still boxes it.
    let kept = clean_page(&spread_with_a_folio_leaf(Some(226)), &options, 0).unwrap();
    assert_eq!(
        kept.outputs
            .iter()
            .map(|output| output.metadata.half)
            .collect::<Vec<_>>(),
        [PageHalf::Left, PageHalf::Right],
        "{output_mode:?}"
    );
    assert_eq!(kept.blank_outputs_skipped, 0, "{output_mode:?}");
    assert!(kept.outputs[1].metadata.content_box.is_some());

    // Two aligned printed digits form a readable line even though they
    // cover much less than one percent of the leaf.
    let printed = spread_with_a_folio_leaf(Some(35));
    let analysis = analyze_page(&printed, &options).unwrap();
    assert!(analysis.outputs[1].content_box.is_some());
    let spread = spread_with_a_folio_leaf(None);
    let plan = analyze_page(&spread, &options).unwrap();
    assert!(matches!(plan.outputs[0].blank_verdict, BlankVerdict::Kept));
    assert!(matches!(plan.outputs[1].blank_verdict, BlankVerdict::Blank));
    assert!(plan.outputs[1].content_box.is_none());
    let skipped = clean_page(&spread, &options, 0).unwrap();
    assert_eq!(skipped.outputs.len(), 1, "{output_mode:?}");
    assert_eq!(skipped.outputs[0].metadata.half, PageHalf::Left);
    assert_eq!(skipped.blank_outputs_skipped, 1, "{output_mode:?}");

    let mut reversed = spread;
    for y in 0..reversed.height() {
        reversed.row_mut(y).reverse();
    }
    let mut options = CleanupOptions {
        skip_blank_pages: false,
        ..options
    };
    // An operator's crop on the text must not keep the facing blank leaf.
    options.manual_content_boxes.right = Some(crate::NormalizedRect {
        x: 0.56,
        y: 0.08,
        width: 0.4,
        height: 0.84,
        rotation: OrthogonalRotation::None,
    });
    let plan = analyze_page(&reversed, &options).unwrap();
    assert!(matches!(plan.outputs[0].blank_verdict, BlankVerdict::Blank));
    assert!(matches!(plan.outputs[1].blank_verdict, BlankVerdict::Kept));
    let kept = clean_page(&reversed, &options, 0).unwrap();
    assert_eq!(kept.outputs.len(), 2);
    assert!(kept.outputs[0].effectively_blank);
    assert!(!kept.outputs[1].effectively_blank);
}

#[test]
fn skip_blank_pages_keeps_a_leaf_whose_only_content_is_a_faint_folio_in_bw() {
    assert_skip_blank_pages_keeps_faint_folio_leaf(OutputMode::Bw);
}

#[test]
fn skip_blank_pages_keeps_a_leaf_whose_only_content_is_a_faint_folio_in_grayscale() {
    assert_skip_blank_pages_keeps_faint_folio_leaf(OutputMode::Grayscale);
}

#[test]
fn render_source_gray_matches_two_pass_coverage_oracle() {
    // Shaded paper (~212) with deterministic varied ink and gradients so both
    // integer translation clipping and fractional deskew boundary rounding are exercised.
    let (w, h) = (96usize, 80usize);
    let mut source = GrayImage::new(w, h, 212);
    for y in 0..h {
        for x in 0..w {
            let v = if (x + y * 3) % 17 == 0 {
                24
            } else if (x * 5 + y) % 13 == 0 {
                140
            } else {
                208 + ((x + y) % 9) as u8
            };
            source.set(x, y, v);
        }
    }

    let reference = |render_plan: &ComposedRenderPlan, out_w: usize, out_h: usize| -> GrayImage {
        let mut gray = source_gray::render_affine_plane(&source, render_plan, out_w, out_h);
        let beyond = source_gray::render_affine_plane(
            &GrayImage::new(source.width(), source.height(), 0),
            render_plan,
            out_w,
            out_h,
        );
        let shortfall = u16::from(255 - paper_reference(&source));
        for (value, &outside) in gray.data_mut().iter_mut().zip(beyond.data()) {
            *value = value.saturating_sub(((u16::from(outside) * shortfall + 127) / 255) as u8);
        }
        gray
    };

    let full = Rect::new(0.0, 0.0, w as f64, h as f64);
    let subrect = Rect::new(10.0, 8.0, 70.0, 60.0);
    let empty_region = Rect::new(200.0, 200.0, 10.0, 10.0);
    let rot_small = Affine::translation(-(w as f64) * 0.5, -(h as f64) * 0.5)
        .then(Affine::rotation_radians(1.7_f64.to_radians()))
        .then(Affine::translation(w as f64 * 0.5, h as f64 * 0.5));
    let rot_large = Affine::translation(-(w as f64) * 0.5, -(h as f64) * 0.5)
        .then(Affine::rotation_radians((-3.9_f64).to_radians()))
        .then(Affine::translation(w as f64 * 0.5, h as f64 * 0.5));

    let cases = [
        ("identity-full", full, Affine::IDENTITY, w, h),
        (
            "integer-in-bounds",
            full,
            Affine::translation(-12.0, -7.0),
            64,
            52,
        ),
        (
            "integer-overshoot-all-sides",
            subrect,
            Affine::translation(5.0, 6.0),
            w,
            h,
        ),
        (
            "integer-empty-region",
            empty_region,
            Affine::IDENTITY,
            24,
            20,
        ),
        ("fractional-deskew-small", full, rot_small, w, h),
        ("fractional-deskew-subrect", subrect, rot_large, w, h),
    ];

    for (label, region, forward, out_w, out_h) in cases {
        let inverse = forward.inverse().expect("invertible affine");
        let plan = ComposedRenderPlan::new(
            region,
            forward,
            inverse,
            None,
            out_w,
            out_h,
            Rect::new(0.0, 0.0, out_w as f64, out_h as f64),
        );
        let actual = render_source_gray(&source, &plan, out_w, out_h);
        let expected = reference(&plan, out_w, out_h);
        assert_eq!(
            actual.data(),
            expected.data(),
            "{label}: render_source_gray diverged from two-pass coverage oracle"
        );
    }
}

#[test]
fn fail_closed_blank_in_auto_mode_emits_bilevel_white_bw() {
    let w = 16;
    let h = 12;
    let white = GrayImage::new(w, h, 255);
    let options = CleanupOptions {
        layout: crate::LayoutMode::Single,
        output_mode: OutputMode::Auto,
        ..CleanupOptions::default()
    };
    let split = crate::split::single_page(w, h);
    let region = Rect::new(0.0, 0.0, w as f64, h as f64);
    let render_plan = ComposedRenderPlan::new(
        region,
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        w,
        h,
        region,
    );
    let calibration = PageCalibration::estimate(&white, options.dpi, CalibrationConfig::default());
    let mut timings = PageStageTimings::default();
    let out = process_output_mode(OutputModeProcessingInput {
        kind: blankness_policy::LeafKind::Blank,
        spread_source: &white,
        rendered_gray: white.clone(),
        rendered_source_gray: Some(white.clone()),
        rendered_color: None,
        rendered_picture_mask: None,
        rendered_chroma_picture_mask: None,
        rendered_text_vicinity_mask: None,
        rendered_text_mask: None,
        rendered_trusted_foreground_mask: None,
        rendered_acquisition_edge_mask: None,
        rendered_manual_picture_mask: None,
        rendered_manual_protected_mask: None,
        rendered_faint_writing: None,
        canonical_routing_sample: &white,
        options: &options,
        resolved_output_mode: ResolvedOutputMode::Grayscale,
        spread_plan: None,
        calibration,
        source_page_index: 0,
        half: PageHalf::Full,
        split: &split,
        region,
        render_plan: &render_plan,
        source_content_box: None,
        deskew: DeskewResult {
            angle_degrees: 0.0,
            confidence: 0.0,
            accepted: false,
        },
        effective_dewarp: false,
        fold_edge_blank_leaf: false,
        unowned_fold_edge_blank_leaf: false,
        suppress_bilevel_collapse: false,
        effectively_blank: true,
        pale_tonal_structure: false,
        create_mixed_layers: false,
        create_mixed_composite: false,
        preserve_confirmed_photo_tones: false,
        use_soft_alpha_foreground: false,
        ink_ownership_mask: None,
        normalized_width: w,
        normalized_height: h,
        output_width: w,
        output_height: h,
        analyze_layout: false,
        timings: &mut timings,
        rendered_source_ownership: None,
    });
    assert_eq!(out.emitted_output_mode, OutputMode::Bw);
    match out.image {
        CleanupRaster::Bilevel(bilevel) => {
            assert_eq!(bilevel.width(), w);
            assert_eq!(bilevel.height(), h);
            assert_eq!(bilevel.count_black(), 0);
        }
        other => panic!("expected CleanupRaster::Bilevel, got {other:?}"),
    }
    assert!(out.color_image.is_none());
}

#[test]
fn auto_dewarp_abstains_when_colored_footer_falls_outside_text_envelope() {
    use crate::engine::render::clean_page_with_color;
    use crate::io::png::RgbImage;
    use crate::{
        CleanupOptions, ExperimentalOptions, LayoutMode, ManualZones, NormalizedZonePoint,
        NormalizedZonePolygon, OutputMode, PictureZone, PictureZoneLayer,
    };

    let build_curved_page = |footer_rgb: Option<[u8; 3]>| {
        let mut color = RgbImage::new(360, 300, [245, 245, 245]);
        let mut gray = GrayImage::new(360, 300, 245);
        for line in 0..7 {
            for column in 0..14 {
                let left = 38 + column * 21;
                let normalized = (left as f64 / 360.0 - 0.5) * 2.0;
                let top = 45 + line * 32 + (20.0 * normalized * normalized).round() as usize;
                for y in top..top + 13 {
                    for x in left..left + 9 {
                        if x < left + 3 || y < top + 3 || y >= top + 10 {
                            color.set(x, y, [24, 24, 24]);
                            gray.set(x, y, 24);
                        }
                    }
                }
            }
        }
        if let Some(rgb) = footer_rgb {
            let luma = ((u32::from(rgb[0]) * 77 + u32::from(rgb[1]) * 150 + u32::from(rgb[2]) * 29)
                >> 8) as u8;
            for y in 275..289 {
                for x in 90..196 {
                    color.set(x, y, rgb);
                    gray.set(x, y, luma);
                }
            }
        }
        (gray, color)
    };

    let base_options = CleanupOptions {
        dpi: 150.0,
        source_dpi: Some(150.0),
        layout: LayoutMode::Single,
        output_mode: OutputMode::Color,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        despeckle: false,
        experimental: ExperimentalOptions {
            auto_dewarp: true,
            auto_dewarp_depth: None,
        },
        ..CleanupOptions::default()
    };

    // Control: curved text alone still accepts auto-dewarp.
    let (plain_gray, plain_color) = build_curved_page(None);
    let plain_result = clean_page_with_color(&plain_gray, Some(&plain_color), &base_options, 0)
        .expect("curved text page should clean");
    assert!(
        plain_result.outputs[0].metadata.dewarp_model.is_some(),
        "curved text without outside content should still auto-dewarp"
    );

    // Blue footer illustration outside the text envelope must not be cut away.
    let (blue_gray, blue_color) = build_curved_page(Some([30, 80, 220]));
    let blue_result = clean_page_with_color(&blue_gray, Some(&blue_color), &base_options, 0)
        .expect("curved text page with blue footer should clean");
    let blue_pixels = blue_result.outputs[0]
        .color_image
        .as_ref()
        .expect("color output expected")
        .data()
        .chunks_exact(3)
        .filter(|rgb| {
            rgb[2] > 120 && rgb[2] > rgb[0].saturating_add(60) && rgb[2] > rgb[1].saturating_add(50)
        })
        .count();
    assert!(
        blue_result.outputs[0].metadata.dewarp_model.is_none(),
        "auto-dewarp should abstain when a footer illustration falls outside its envelope"
    );
    assert!(
        blue_pixels >= 1000,
        "blue footer illustration was cut away by auto-dewarp: {blue_pixels} blue pixels"
    );

    // High-luminance yellow footer (invisible to grayscale thresholding) must also veto auto-dewarp.
    let (yellow_gray, yellow_color) = build_curved_page(Some([250, 235, 30]));
    let yellow_result = clean_page_with_color(&yellow_gray, Some(&yellow_color), &base_options, 0)
        .expect("curved text page with yellow footer should clean");
    let yellow_pixels = yellow_result.outputs[0]
        .color_image
        .as_ref()
        .expect("color output expected")
        .data()
        .chunks_exact(3)
        .filter(|rgb| rgb[0] > 200 && rgb[1] > 180 && rgb[2] < 100)
        .count();
    assert!(
        yellow_result.outputs[0].metadata.dewarp_model.is_none(),
        "auto-dewarp should abstain when a bright colored footer falls outside its envelope"
    );
    assert!(
        yellow_pixels >= 1000,
        "yellow footer was cut away by auto-dewarp: {yellow_pixels} yellow pixels"
    );

    // Explicit manual Picture zone covering the footer must also preserve it.
    let mut zoned_options = base_options;
    zoned_options.manual_zones = ManualZones {
        picture: vec![PictureZone {
            layer: PictureZoneLayer::Painter2,
            polygon: NormalizedZonePolygon {
                points: vec![
                    NormalizedZonePoint {
                        x: 85.0 / 360.0,
                        y: 270.0 / 300.0,
                    },
                    NormalizedZonePoint {
                        x: 200.0 / 360.0,
                        y: 270.0 / 300.0,
                    },
                    NormalizedZonePoint {
                        x: 200.0 / 360.0,
                        y: 294.0 / 300.0,
                    },
                    NormalizedZonePoint {
                        x: 85.0 / 360.0,
                        y: 294.0 / 300.0,
                    },
                ],
                rotation: crate::OrthogonalRotation::None,
            },
        }],
        fill: Vec::new(),
    };
    let zoned_result = clean_page_with_color(&blue_gray, Some(&blue_color), &zoned_options, 0)
        .expect("zoned page should clean");
    assert!(
        zoned_result.outputs[0].metadata.dewarp_model.is_none(),
        "auto-dewarp should abstain when an explicit Picture zone falls outside its envelope"
    );
}

#[test]
fn tiny_solitary_folio_on_nearly_empty_page_is_neither_whitened_nor_dropped() {
    let mut gray = GrayImage::new(1_240, 1_754, 236);
    let mut color = RgbImage::new(1_240, 1_754, [236, 234, 230]);
    for y in 1_610..1_620 {
        for x in 618..620 {
            gray.set(x, y, 40);
            color.set(x, y, [40, 40, 40]);
        }
    }
    for output_mode in [
        OutputMode::Color,
        OutputMode::Grayscale,
        OutputMode::Bw,
        OutputMode::Auto,
    ] {
        let options = CleanupOptions {
            dpi: 150.0,
            source_dpi: Some(150.0),
            output_mode,
            layout: crate::LayoutMode::Single,
            crop_content: false,
            match_page_size: false,
            normalize_illumination: false,
            skip_blank_pages: true,
            manual_skew_degrees: Some(0.0),
            ..CleanupOptions::default()
        };
        let result = clean_page_with_color(&gray, Some(&color), &options, 0).unwrap();
        assert_eq!(
            result.outputs.len(),
            1,
            "{output_mode:?}: tiny folio leaf was dropped as blank"
        );
        assert_eq!(result.blank_outputs_skipped, 0, "{output_mode:?}");
        let output = &result.outputs[0];
        assert!(
            !output.effectively_blank,
            "{output_mode:?}: tiny folio leaf was marked effectively_blank"
        );
        if output_mode == OutputMode::Color {
            let dark_rgb = output
                .color_image
                .as_ref()
                .expect("Color output should emit RGB")
                .data()
                .chunks_exact(3)
                .filter(|rgb| rgb[0] < 180 && rgb[1] < 180 && rgb[2] < 180)
                .count();
            assert!(
                dark_rgb >= 10,
                "Color output whitened the tiny folio ({dark_rgb} dark RGB pixels)"
            );
        } else {
            let dark_pixels = output
                .image
                .to_gray()
                .data()
                .iter()
                .filter(|&&value| value < 180)
                .count();
            assert!(
                dark_pixels >= 10,
                "{output_mode:?}: tiny folio became pure white ({dark_pixels} dark pixels)"
            );
        }
    }
}

#[test]
fn annotation_and_manual_zone_veto_blank_page_removal() {
    let mut gray = GrayImage::new(800, 1_000, 240);
    let mut color = RgbImage::new(800, 1_000, [240, 238, 234]);
    for y in 498..501 {
        for x in 398..401 {
            gray.set(x, y, 40);
            color.set(x, y, [40, 40, 40]);
        }
    }
    let base = CleanupOptions {
        dpi: 150.0,
        source_dpi: Some(150.0),
        output_mode: OutputMode::Color,
        layout: crate::LayoutMode::Single,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        skip_blank_pages: true,
        manual_skew_degrees: Some(0.0),
        ..CleanupOptions::default()
    };

    let mut annotated = base.clone();
    annotated.annotation_rects.push(crate::NormalizedRect {
        x: 0.45,
        y: 0.45,
        width: 0.1,
        height: 0.1,
        rotation: OrthogonalRotation::None,
    });
    let res = clean_page_with_color(&gray, Some(&color), &annotated, 0).unwrap();
    assert_eq!(res.outputs.len(), 1, "annotated leaf was dropped as blank");
    assert_eq!(res.blank_outputs_skipped, 0);
    assert!(!res.outputs[0].effectively_blank);
    let rgb = res.outputs[0]
        .color_image
        .as_ref()
        .expect("Color output should emit RGB")
        .get(399, 499);
    assert!(
        rgb[0] < 180 && rgb[1] < 180 && rgb[2] < 180,
        "annotated leaf was whitened to pure white (rgb={rgb:?})"
    );

    let mut manual_zoned = base;
    manual_zoned.manual_zones.picture.push(crate::PictureZone {
        layer: crate::PictureZoneLayer::Painter2,
        polygon: crate::NormalizedZonePolygon {
            points: vec![
                crate::NormalizedZonePoint { x: 0.45, y: 0.45 },
                crate::NormalizedZonePoint { x: 0.55, y: 0.45 },
                crate::NormalizedZonePoint { x: 0.55, y: 0.55 },
                crate::NormalizedZonePoint { x: 0.45, y: 0.55 },
            ],
            rotation: OrthogonalRotation::None,
        },
    });
    let res = clean_page_with_color(&gray, Some(&color), &manual_zoned, 0).unwrap();
    assert_eq!(
        res.outputs.len(),
        1,
        "manual-zone leaf was dropped as blank"
    );
    assert_eq!(res.blank_outputs_skipped, 0);
    assert!(!res.outputs[0].effectively_blank);
    let rgb = res.outputs[0]
        .color_image
        .as_ref()
        .expect("Color output should emit RGB")
        .get(399, 499);
    assert!(
        rgb[0] < 180 && rgb[1] < 180 && rgb[2] < 180,
        "manual-zone leaf was whitened to pure white (rgb={rgb:?})"
    );
}

#[test]
fn grayscale_cleanup_keeps_faint_pencil_note_and_manual_protection() {
    let mut page = GrayImage::new(600, 800, 246);
    // Dark body text near top so the page is clearly nonblank.
    for row in 0..4 {
        let top = 80 + row * 28;
        for glyph in 0..18 {
            let left = 80 + glyph * 20;
            for y in top..top + 12 {
                for x in left..left + 8 {
                    page.set(x, y, 30);
                }
            }
        }
    }
    // Isolated faint pencil note: 22 levels below 246 paper, well away from body text.
    for y in 500..503 {
        for x in 120..220 {
            page.set(x, y, 224);
        }
    }
    let options = CleanupOptions {
        dpi: 150.0,
        source_dpi: Some(150.0),
        output_mode: OutputMode::Grayscale,
        layout: crate::LayoutMode::Single,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        manual_skew_degrees: Some(0.0),
        ..CleanupOptions::default()
    };
    let out = clean_page(&page, &options, 0).unwrap().outputs.remove(0);
    let rendered = out.image.to_gray();
    assert!(
        (120..220).all(|x| rendered.get(x, 501) <= 230),
        "faint 22-level pencil note was whitened in grayscale output (center={})",
        rendered.get(170, 501)
    );
    assert_eq!(
        rendered.get(500, 650),
        255,
        "plain unmarked paper away from marks should still be whitened"
    );

    // Even a very pale tonal patch (15 levels below paper) inside a hand-drawn
    // picture zone must survive, while plain paper outside it still whitens.
    let mut page2 = page;
    for y in 620..628 {
        for x in 120..180 {
            page2.set(x, y, 231);
        }
    }
    let mut manual_opts = options;
    manual_opts.manual_zones.picture.push(crate::PictureZone {
        layer: crate::PictureZoneLayer::Painter2,
        polygon: crate::NormalizedZonePolygon {
            points: vec![
                crate::NormalizedZonePoint {
                    x: 110.0 / 600.0,
                    y: 610.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 190.0 / 600.0,
                    y: 610.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 190.0 / 600.0,
                    y: 638.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 110.0 / 600.0,
                    y: 638.0 / 800.0,
                },
            ],
            rotation: OrthogonalRotation::None,
        },
    });
    let out2 = clean_page(&page2, &manual_opts, 0)
        .unwrap()
        .outputs
        .remove(0);
    let rendered2 = out2.image.to_gray();
    assert!(
        (120..180).all(|x| rendered2.get(x, 624) <= 235),
        "manual-protected faint mark was whitened (center={})",
        rendered2.get(150, 624)
    );
}

#[test]
fn small_character_beside_binding_without_facing_continuation_survives() {
    let mut spread = GrayImage::new(1_600, 1_000, 245);
    // Left leaf body text well away from the fold (pure paper near x=800).
    for row in 0..12 {
        let top = 120 + row * 60;
        for glyph in 0..24 {
            let left = 120 + glyph * 22;
            for y in top..top + 16 {
                for x in left..left + 10 {
                    spread.set(x, y, 25);
                }
            }
        }
    }
    // Right leaf body text well away from the fold.
    for row in 0..12 {
        let top = 120 + row * 60;
        for glyph in 0..24 {
            let left = 920 + glyph * 22;
            for y in top..top + 16 {
                for x in left..left + 10 {
                    spread.set(x, y, 25);
                }
            }
        }
    }
    // Small genuine character (e.g. a narrow digit or footnote marker, 5x12 px
    // at 300 DPI -> 10x24 px = 240 px^2 at 2x bilevel enlargement, well inside
    // the fold-fragment size envelope) right beside the binding on the right
    // leaf (x=801..806, y=400..412), with pure white paper immediately across
    // the cut on the left leaf.
    for y in 400..412 {
        for x in 801..806 {
            spread.set(x, y, 25);
        }
    }
    // Control: clipped foreign-page glyph crossing from the left leaf across x=800 onto x=800..804.
    for y in 600..612 {
        for x in 788..804 {
            spread.set(x, y, 25);
        }
    }
    let options = CleanupOptions {
        dpi: 300.0,
        source_dpi: Some(300.0),
        output_mode: OutputMode::Bw,
        layout: crate::LayoutMode::TwoPage,
        manual_split_x: Some(crate::NormalizedSplit {
            x: 0.5,
            rotation: OrthogonalRotation::None,
        }),
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        manual_skew_degrees: Some(0.0),
        despeckle: false,
        ..CleanupOptions::default()
    };
    let result = clean_page(&spread, &options, 0).unwrap();
    assert_eq!(result.outputs.len(), 2);
    let right = result.outputs[1].image.to_gray();
    let sx = right.width() as f64 / 800.0;
    let sy = right.height() as f64 / 1_000.0;
    let gx0 = (1.0 * sx).floor() as usize;
    let gx1 = (6.0 * sx).ceil() as usize;
    let gy0 = (400.0 * sy).floor() as usize;
    let gy1 = (412.0 * sy).ceil() as usize;
    let genuine_ink = (gy0..gy1)
        .flat_map(|y| (gx0..gx1).map(move |x| (x, y)))
        .filter(|&(x, y)| right.get(x, y) < 128)
        .count();
    let min_expected = (35.0 * sx * sy).round() as usize;
    assert!(
        genuine_ink >= min_expected,
        "genuine small character beside binding was erased (kept {genuine_ink} pixels, expected >= {min_expected} on {}x{})",
        right.width(),
        right.height(),
    );
    let fx1 = (5.0 * sx).ceil() as usize;
    let fy0 = (600.0 * sy).floor() as usize;
    let fy1 = (612.0 * sy).ceil() as usize;
    let foreign_stub = (fy0..fy1)
        .flat_map(|y| (0..fx1).map(move |x| (x, y)))
        .filter(|&(x, y)| right.get(x, y) < 128)
        .count();
    assert_eq!(
        foreign_stub, 0,
        "clipped foreign-page fragment crossing the cut should still be removed"
    );
}

#[test]
fn manual_content_box_cleans_grey_photocopy_paper_while_keeping_pencil_and_marks() {
    // Grey photocopy (paper 222) with normalization off and a hand-drawn content box.
    let mut page = GrayImage::new(600, 800, 222);
    // Dark body text inside the hand crop so the page is clearly nonblank.
    for row in 0..4 {
        let top = 120 + row * 28;
        for glyph in 0..14 {
            let left = 100 + glyph * 22;
            for y in top..top + 12 {
                for x in left..left + 8 {
                    page.set(x, y, 28);
                }
            }
        }
    }
    // Faint pencil note inside the hand crop (22 levels below 222 paper).
    for y in 420..423 {
        for x in 140..260 {
            page.set(x, y, 200);
        }
    }
    // Dust-sized real mark inside the hand crop (2x5 dark sign).
    for y in 520..525 {
        for x in 160..162 {
            page.set(x, y, 30);
        }
    }
    let mut options = CleanupOptions {
        dpi: 150.0,
        source_dpi: Some(150.0),
        output_mode: OutputMode::Grayscale,
        layout: crate::LayoutMode::Single,
        crop_content: true,
        match_page_size: false,
        normalize_illumination: false,
        manual_skew_degrees: Some(0.0),
        ..CleanupOptions::default()
    };
    options.manual_content_boxes.full = Some(crate::NormalizedRect {
        x: 80.0 / 600.0,
        y: 80.0 / 800.0,
        width: 440.0 / 600.0,
        height: 600.0 / 800.0,
        rotation: OrthogonalRotation::None,
    });
    let out = clean_page(&page, &options, 0).unwrap().outputs.remove(0);
    let rendered = out.image.to_gray();
    let fwd = out.metadata.forward_transform.unwrap();
    let map_pt = |x: usize, y: usize| {
        let pt = fwd.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        (
            pt.x.floor().clamp(0.0, (rendered.width() - 1) as f64) as usize,
            pt.y.floor().clamp(0.0, (rendered.height() - 1) as f64) as usize,
        )
    };
    let (paper_x, paper_y) = map_pt(380, 560);
    assert_eq!(
        rendered.get(paper_x, paper_y),
        255,
        "plain grey paper inside a hand-drawn content box must still be whitened"
    );
    let (pencil_mid_x, pencil_mid_y) = map_pt(200, 421);
    assert!(
        (140..260).all(|x| {
            let (ox, oy) = map_pt(x, 421);
            rendered.get(ox, oy) <= 210
        }),
        "faint pencil inside manual content box must survive (center={})",
        rendered.get(pencil_mid_x, pencil_mid_y)
    );
    let tiny_mark_dark = (520..525)
        .flat_map(|y| (160..162).map(move |x| map_pt(x, y)))
        .filter(|&(x, y)| rendered.get(x, y) < 128)
        .count();
    assert!(
        tiny_mark_dark >= 6,
        "dust-sized real mark inside manual content box must survive (kept {tiny_mark_dark} px)"
    );

    // By contrast, a hand-drawn picture zone keeps full tonal protection (paper not whitened).
    let mut pic_opts = options;
    pic_opts.manual_zones.picture.push(crate::PictureZone {
        layer: crate::PictureZoneLayer::Painter2,
        polygon: crate::NormalizedZonePolygon {
            points: vec![
                crate::NormalizedZonePoint {
                    x: 340.0 / 600.0,
                    y: 520.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 440.0 / 600.0,
                    y: 520.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 440.0 / 600.0,
                    y: 620.0 / 800.0,
                },
                crate::NormalizedZonePoint {
                    x: 340.0 / 600.0,
                    y: 620.0 / 800.0,
                },
            ],
            rotation: OrthogonalRotation::None,
        },
    });
    let pic_out = clean_page(&page, &pic_opts, 0).unwrap().outputs.remove(0);
    let pic_rendered = pic_out.image.to_gray();
    let pic_fwd = pic_out.metadata.forward_transform.unwrap();
    let map_pic = |x: usize, y: usize| {
        let pt = pic_fwd.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
        (
            pt.x.floor().clamp(0.0, (pic_rendered.width() - 1) as f64) as usize,
            pt.y.floor().clamp(0.0, (pic_rendered.height() - 1) as f64) as usize,
        )
    };
    let (zone_x, zone_y) = map_pic(380, 560);
    assert!(
        pic_rendered.get(zone_x, zone_y) <= 228,
        "hand-drawn picture zone must keep full tonal protection (got {})",
        pic_rendered.get(zone_x, zone_y)
    );
    let (outside_x, outside_y) = map_pic(300, 320);
    assert_eq!(
        pic_rendered.get(outside_x, outside_y),
        255,
        "plain paper inside content box outside the picture zone must still whiten"
    );

    // Paper inside the hand-drawn content box must also be cleaned in B&W and Mixed.
    for mode in [OutputMode::Bw, OutputMode::Mixed] {
        let mut mode_opts = pic_opts.clone();
        mode_opts.manual_zones.picture.clear();
        mode_opts.output_mode = mode;
        let mode_out = clean_page(&page, &mode_opts, 0).unwrap().outputs.remove(0);
        let mode_gray = mode_out.image.to_gray();
        let mode_fwd = mode_out.metadata.forward_transform.unwrap();
        let pt = mode_fwd.apply(Point::new(380.5, 560.5));
        let px = pt.x.floor().clamp(0.0, (mode_gray.width() - 1) as f64) as usize;
        let py = pt.y.floor().clamp(0.0, (mode_gray.height() - 1) as f64) as usize;
        assert_eq!(
            mode_gray.get(px, py),
            255,
            "plain grey photocopy paper inside manual content box must be cleaned in {mode:?}"
        );
    }
}

#[test]
fn tiny_2x5_sign_and_very_faint_pencil_folio_veto_blank_erasure_and_pale_blank() {
    // 1) Isolated 2x5 pixel dark sign on an otherwise empty 1240x1754 page at 150 DPI.
    let mut tiny_sign = GrayImage::new(1_240, 1_754, 245);
    for y in 1_620..1_625 {
        for x in 618..620 {
            tiny_sign.set(x, y, 25);
        }
    }
    for mode in [
        OutputMode::Auto,
        OutputMode::Bw,
        OutputMode::Grayscale,
        OutputMode::Color,
    ] {
        let options = CleanupOptions {
            dpi: 150.0,
            source_dpi: Some(150.0),
            output_mode: mode,
            layout: crate::LayoutMode::Single,
            skip_blank_pages: true,
            crop_content: false,
            match_page_size: false,
            normalize_illumination: false,
            manual_skew_degrees: Some(0.0),
            ..CleanupOptions::default()
        };
        let color = (mode == OutputMode::Color).then(|| {
            let mut rgb = RgbImage::new(tiny_sign.width(), tiny_sign.height(), [245; 3]);
            for y in 1_620..1_625 {
                for x in 618..620 {
                    rgb.set(x, y, [25; 3]);
                }
            }
            rgb
        });
        let result = clean_page_with_color(&tiny_sign, color.as_ref(), &options, 0).unwrap();
        assert_eq!(
            result.outputs.len(),
            1,
            "2x5 sign was dropped by skip_blank_pages in {mode:?}"
        );
        assert!(
            !result.outputs[0].effectively_blank,
            "2x5 sign was marked effectively_blank in {mode:?}"
        );
        let dark = match mode {
            OutputMode::Color => result.outputs[0]
                .color_image
                .as_ref()
                .expect("Color output must carry RGB raster")
                .data()
                .chunks_exact(3)
                .filter(|px| px[0] < 200)
                .count(),
            _ => result.outputs[0]
                .image
                .to_gray()
                .data()
                .iter()
                .filter(|&&v| v < 200)
                .count(),
        };
        assert!(dark >= 4, "2x5 sign was whitened in {mode:?} (dark={dark})");
    }

    // 2) Very faint antialiased pencil folio (~14 levels below 244 paper) on 1240x1754 page.
    let mut faint_folio = GrayImage::new(1_240, 1_754, 244);
    for y in 1_610..1_624 {
        faint_folio.set(619, y, 237);
        faint_folio.set(620, y, 230);
        faint_folio.set(621, y, 230);
        faint_folio.set(622, y, 237);
    }
    for mode in [
        OutputMode::Auto,
        OutputMode::Bw,
        OutputMode::Grayscale,
        OutputMode::Color,
    ] {
        let options = CleanupOptions {
            dpi: 150.0,
            source_dpi: Some(150.0),
            output_mode: mode,
            layout: crate::LayoutMode::Single,
            skip_blank_pages: true,
            crop_content: false,
            match_page_size: false,
            normalize_illumination: false,
            manual_skew_degrees: Some(0.0),
            ..CleanupOptions::default()
        };
        let color = (mode == OutputMode::Color).then(|| {
            let mut rgb = RgbImage::new(faint_folio.width(), faint_folio.height(), [244; 3]);
            for y in 1_610..1_624 {
                rgb.set(619, y, [237; 3]);
                rgb.set(620, y, [230; 3]);
                rgb.set(621, y, [230; 3]);
                rgb.set(622, y, [237; 3]);
            }
            rgb
        });
        let result = clean_page_with_color(&faint_folio, color.as_ref(), &options, 0).unwrap();
        assert_eq!(
            result.outputs.len(),
            1,
            "very faint pencil folio was dropped in {mode:?}"
        );
        assert!(
            !result.outputs[0].effectively_blank,
            "very faint pencil folio was marked effectively_blank in {mode:?}"
        );
        let retained = match mode {
            OutputMode::Color => result.outputs[0]
                .color_image
                .as_ref()
                .expect("Color output must carry RGB raster")
                .data()
                .chunks_exact(3)
                .filter(|px| px[0] <= 238)
                .count(),
            _ => result.outputs[0]
                .image
                .to_gray()
                .data()
                .iter()
                .filter(|&&v| v <= 238)
                .count(),
        };
        assert!(
            retained >= 10,
            "very faint pencil folio was whitened in {mode:?} (retained={retained})"
        );
    }

    // 3) Pale-blank spread half carrying a 2x5 sign in the interior must not fail closed blank.
    let mut pale_half = GrayImage::new(600, 800, 244);
    for y in 0..pale_half.height() {
        for x in 0..16 {
            pale_half.set(x, y, 140);
        }
    }
    for y in 700..705 {
        for x in 300..302 {
            pale_half.set(x, y, 30);
        }
    }
    let policy = resolve_blankness_policy(BlanknessPolicyInput {
        canonical_leaf_source: &pale_half,
        canonical_routing_dpi: 150.0,
        kind: blankness_policy::leaf_kind(&pale_half, 150., false, None),
        content_present: false,
        leaf_manual_override: false,
        options: &CleanupOptions::default(),
        manual_protected_mask: None,
        rendered_picture_mask: None,
        rendered_text_mask: None,
        rendered_trusted_foreground_mask: None,
        half: PageHalf::Left,
    });
    assert!(
        !policy.effectively_blank,
        "unexplained 2x5 mark on pale spread half must veto pale_blank_leaf erasure"
    );
}

#[test]
fn facing_page_proof_handles_diagonal_unrelated_moved_divider_and_tilted_page() {
    let build_spread = |cut_x: usize| {
        let mut spread = GrayImage::new(1_600, 1_000, 245);
        for row in 0..10 {
            let top = 120 + row * 68;
            for glyph in 0..14 {
                let left = 80 + glyph * 24;
                if left + 12 < cut_x.saturating_sub(60) {
                    for y in top..top + 16 {
                        for x in left..left + 10 {
                            spread.set(x, y, 25);
                        }
                    }
                }
            }
            for glyph in 0..14 {
                let left = cut_x + 120 + glyph * 24;
                if left + 12 < 1_540 {
                    for y in top..top + 16 {
                        for x in left..left + 10 {
                            spread.set(x, y, 25);
                        }
                    }
                }
            }
        }
        // 1) Two unrelated marks at the exact same Y height (520..532), separated
        // by a clean 1-px paper gap at cut_x: genuine right-leaf mark must survive!
        for y in 520..532 {
            for x in (cut_x - 6)..cut_x {
                spread.set(x, y, 25);
            }
            for x in (cut_x + 1)..(cut_x + 6) {
                spread.set(x, y, 25);
            }
        }
        // 2) Real 45-degree diagonal stroke crossing the cut at y=580..592
        // (shallow 20-level contrast too? Test dark diagonal here, shallow below).
        for step in 0..14usize {
            let sx = cut_x - 10 + step;
            let sy = 580 + step;
            spread.set(sx, sy, 30);
            spread.set(sx, sy + 1, 30);
        }
        // 3) Long horizontal table rule crossing the cut at y=740..743: must survive!
        for y in 740..743 {
            for x in (cut_x - 80)..(cut_x + 80) {
                spread.set(x, y, 25);
            }
        }
        spread
    };

    // Case A: Central divider, 0 skew.
    let spread = build_spread(800);
    let base_opts = CleanupOptions {
        dpi: 300.0,
        source_dpi: Some(300.0),
        output_mode: OutputMode::Bw,
        layout: crate::LayoutMode::TwoPage,
        manual_split_x: Some(crate::NormalizedSplit {
            x: 0.5,
            rotation: OrthogonalRotation::None,
        }),
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        manual_skew_degrees: Some(0.0),
        despeckle: false,
        ..CleanupOptions::default()
    };
    let result = clean_page(&spread, &base_opts, 0).unwrap();
    let right = result.outputs[1].image.to_gray();
    let sx = right.width() as f64 / 800.0;
    let sy = right.height() as f64 / 1_000.0;
    let unrelated_kept = ((520.0 * sy).floor() as usize..(532.0 * sy).ceil() as usize)
        .flat_map(|y| {
            ((1.0 * sx).floor() as usize..(6.0 * sx).ceil() as usize).map(move |x| (x, y))
        })
        .filter(|&(x, y)| right.get(x, y) < 128)
        .count();
    assert!(
        unrelated_kept >= (30.0 * sx * sy).round() as usize,
        "genuine mark beside unrelated facing-page mark at same Y was falsely erased (kept {unrelated_kept})"
    );
    let diag_remaining = ((589.0 * sy).floor() as usize..(596.0 * sy).ceil() as usize)
        .flat_map(|y| (0..(6.0 * sx).ceil() as usize).map(move |x| (x, y)))
        .filter(|&(x, y)| right.get(x, y) < 128)
        .count();
    assert_eq!(
        diag_remaining, 0,
        "real diagonal stroke crossing the cut should have its clipped stub removed (left {diag_remaining})"
    );
    let rule_kept = ((740.0 * sy).floor() as usize..(743.0 * sy).ceil() as usize)
        .flat_map(|y| (0..(70.0 * sx).ceil() as usize).map(move |x| (x, y)))
        .filter(|&(x, y)| right.get(x, y) < 128)
        .count();
    assert!(
        rule_kept >= (100.0 * sx * sy).round() as usize,
        "table rule crossing the cut must stay preserved (kept {rule_kept})"
    );

    // Case B: Non-central moved divider at x=0.42 (cut_x = 672).
    let moved_spread = build_spread(672);
    let mut moved_opts = base_opts.clone();
    moved_opts.manual_split_x = Some(crate::NormalizedSplit {
        x: 672.0 / 1_600.0,
        rotation: OrthogonalRotation::None,
    });
    let moved_res = clean_page(&moved_spread, &moved_opts, 0).unwrap();
    let moved_right = moved_res.outputs[1].image.to_gray();
    let msx = moved_right.width() as f64 / (1_600.0 - 672.0);
    let msy = moved_right.height() as f64 / 1_000.0;
    let moved_unrelated = ((520.0 * msy).floor() as usize..(532.0 * msy).ceil() as usize)
        .flat_map(|y| {
            ((1.0 * msx).floor() as usize..(6.0 * msx).ceil() as usize).map(move |x| (x, y))
        })
        .filter(|&(x, y)| moved_right.get(x, y) < 128)
        .count();
    assert!(
        moved_unrelated >= (30.0 * msx * msy).round() as usize,
        "genuine mark beside moved divider was erased (kept {moved_unrelated})"
    );
    let moved_diag = ((589.0 * msy).floor() as usize..(596.0 * msy).ceil() as usize)
        .flat_map(|y| (0..(6.0 * msx).ceil() as usize).map(move |x| (x, y)))
        .filter(|&(x, y)| moved_right.get(x, y) < 128)
        .count();
    assert_eq!(
        moved_diag, 0,
        "diagonal crossing moved divider should be removed (left {moved_diag})"
    );

    // Exercise the final strip suppression on the same print the divider
    // left alone. The one-pixel gap separates the two marks.
    for output_mode in [OutputMode::Grayscale, OutputMode::Mixed] {
        let options = CleanupOptions {
            output_mode,
            ..base_opts.clone()
        };
        let result = clean_page(&spread, &options, 0).unwrap();
        let leaf = &result.outputs[1];
        let map = leaf.metadata.forward_transform.unwrap();
        let ink = |x: usize, y: usize| {
            let p = map.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            p.x >= 0.
                && p.y >= 0.
                && p.x < leaf.image.width() as f64
                && p.y < leaf.image.height() as f64
                && leaf.image.get(p.x as usize, p.y as usize) < 128
        };
        let kept = (520..532)
            .flat_map(|y| (801..806).map(move |x| (x, y)))
            .filter(|&(x, y)| ink(x, y))
            .count();
        assert!(
            kept >= 30,
            "{output_mode:?}: only {kept} pixels of the separate mark survived"
        );
        assert!(
            (800..870).all(|x| ink(x, 741)),
            "{output_mode:?}: table rule cut back"
        );
    }

    // Case C: Tilted page (+3.5 deg skew).
    let mut tilted_opts = base_opts;
    tilted_opts.manual_skew_degrees = Some(3.5);
    let tilted_res = clean_page(&spread, &tilted_opts, 0).unwrap();
    let tilted_out = &tilted_res.outputs[1];
    let tilted_gray = tilted_out.image.to_gray();
    let fwd = tilted_out.metadata.forward_transform.unwrap();
    let sample_box = |x0: usize, x1: usize, y0: usize, y1: usize| {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let pt = fwd.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let ox = pt.x.floor() as isize;
                let oy = pt.y.floor() as isize;
                ox >= 0
                    && oy >= 0
                    && (ox as usize) < tilted_gray.width()
                    && (oy as usize) < tilted_gray.height()
                    && tilted_gray.get(ox as usize, oy as usize) < 128
            })
            .count()
    };
    let tilted_unrelated = sample_box(801, 806, 520, 532);
    assert!(
        tilted_unrelated >= 25,
        "genuine mark on tilted page beside unrelated facing mark was erased (kept {tilted_unrelated})"
    );
    let tilted_diag = sample_box(800, 805, 590, 596);
    assert_eq!(
        tilted_diag, 0,
        "diagonal stroke crossing cut on tilted page should be removed (left {tilted_diag})"
    );
    let tilted_rule = sample_box(800, 870, 740, 743);
    assert!(
        tilted_rule >= 100,
        "table rule crossing cut on tilted page must stay preserved (kept {tilted_rule})"
    );
}

#[test]
fn skipping_unused_or_identity_content_transforms_preserves_render_output() {
    fn render<const REFERENCE: bool>(
        source: &GrayImage,
        mask: &BinaryImage,
        options: &CleanupOptions,
        kind: blankness_policy::LeafKind,
    ) -> RegionSemanticOutput {
        let split = crate::split::single_page(source.width(), source.height());
        run_with_content_transforms::<REFERENCE>(Input {
            source,
            routing_source: source,
            routing_paper_reference: &std::sync::OnceLock::new(),
            normalized: source,
            analysis_normalized: source,
            analysis_scale_x: 1.0,
            analysis_scale_y: 1.0,
            canonical_routing_sample: source,
            canonical_leaf_source: source,
            canonical_routing_dpi: options.dpi,
            calibration: PageCalibration::estimate(source, options.dpi, CalibrationConfig::default()),
            color_source: None,
            acquisition_edge_mask: Some(mask),
            source_ownership_mask: None,
            analysis_picture_mask: Some(mask),
            faint_stroke_masks: [Some(mask), Some(mask)],
            faint_core: None,
            source_picture_mask: Some(mask),
            halftone_zone_mask: None,
            spatial_tone_mask: None,
            chroma_picture_mask: None,
            tone_picture_mask: Some(mask),
            preserve_confirmed_photo_tones: false,
            use_soft_alpha_foreground: false,
            tone_preservation_alpha: None,
            text_mask: None,
            text_vicinity_mask: None,
            trusted_foreground_mask: None,
            options,
            resolved_output_mode: options.output_mode.into(),
            source_page_index: 0,
            split: &split,
            spread_plan: None,
            spread_plan_at_dpi: &|_| None,
            region: Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
            half: PageHalf::Full,
            kind,
            create_mixed_layers: false,
            create_mixed_composite: false,
            render_policy: PageRenderPolicy::COMPLETE,
            timings: &mut PageStageTimings::default(),
        })
        .unwrap()
    }

    for stride in [181, 184] {
        // The odd width exercises packed mask padding; the second gray image
        // has its own row padding, which the previous identity render stripped.
        let mut source = GrayImage::with_stride(181, 151, stride, 238);
        let mut mask = BinaryImage::new(181, 151);
        for y in (24..126).step_by(12) {
            for x in (28..153).filter(|x| x % 9 < 6) {
                source.set(x, y, 35);
                source.set(x, y + 1, 45);
            }
        }
        for y in 5..15 {
            for x in 5..15 {
                mask.set(x, y, true);
            }
        }
        let mut options = CleanupOptions {
            layout: crate::LayoutMode::Single,
            output_mode: OutputMode::Grayscale,
            manual_skew_degrees: Some(0.0),
            ..CleanupOptions::default()
        };
        for case in 0..4 {
            let kind = if case == 3 {
                blankness_policy::LeafKind::Blank
            } else {
                blankness_policy::LeafKind::Ordinary
            };
            if case == 1 {
                options.automatic_content_boxes.full = Some(crate::NormalizedRect {
                    x: 0.3,
                    y: 0.3,
                    width: 0.4,
                    height: 0.4,
                });
                options.manual_skew_degrees = Some(1.75);
            } else if case == 2 {
                options.dewarp = Some(DewarpOptions {
                    top_curve: vec![
                        Point::new(10.0, 15.0),
                        Point::new(90.0, 21.0),
                        Point::new(170.0, 15.0),
                    ],
                    bottom_curve: vec![
                        Point::new(10.0, 125.0),
                        Point::new(90.0, 131.0),
                        Point::new(170.0, 125.0),
                    ],
                    depth: 0.15,
                });
                options.rotation = OrthogonalRotation::Clockwise90;
            } else if case == 3 {
                options.automatic_content_boxes.full = None;
            }
            let reference = render::<true>(&source, &mask, &options, kind);
            let candidate = render::<false>(&source, &mask, &options, kind);
            assert_eq!(
                reference.image, candidate.image,
                "case {case}, stride {stride}"
            );
            assert_eq!(reference.color_image, candidate.color_image);
            assert_eq!(reference.picture_mask, candidate.picture_mask);
            assert_eq!(
                reference.tone_preservation_alpha,
                candidate.tone_preservation_alpha
            );
            assert!(reference.mixed_layers.is_none() && candidate.mixed_layers.is_none());
            assert_eq!(reference.effectively_blank, candidate.effectively_blank);
            assert_eq!(
                serde_json::to_vec(&reference.metadata).unwrap(),
                serde_json::to_vec(&candidate.metadata).unwrap(),
            );
        }
    }
}

#[test]
fn capture_routing_reuse_matches_fresh_measurements() {
    let mut source = GrayImage::new(181, 151, 238);
    for y in (24..126).step_by(12) {
        for x in (28..153).filter(|x| x % 9 < 6) {
            source.set(x, y, 35);
            source.set(x, y + 1, 115);
        }
    }
    let split = crate::split::single_page(181, 151);
    let region = Rect::new(0.0, 0.0, 181.0, 151.0);
    let plan = ComposedRenderPlan::new(
        region,
        Affine::scaling(1.0, 1.0),
        Affine::scaling(1.0, 1.0),
        None,
        181,
        151,
        region,
    );
    for mode in [crate::BinarizationMode::Otsu, crate::BinarizationMode::Wolf] {
        let options = CleanupOptions {
            output_mode: OutputMode::Bw,
            binarization: mode,
            capture_detail_replay: Some(true),
            ..CleanupOptions::default()
        };
        let routing = resolve_binarization_diagnostics(&source, &options);
        assert_eq!(
            crate::bw::soft_capture_detail_enabled(&options, &routing, &source, None),
            mode == crate::BinarizationMode::Otsu,
        );
        let render = |recompute| {
            let mut timings = PageStageTimings::default();
            let input = BilevelProcessingInput {
                rendered_gray: source.clone(),
                rendered_source_gray: source.clone(),
                spread_source: &source,
                canonical_routing_sample: &source,
                options: &options,
                spread_plan: None,
                calibration: PageCalibration::estimate(&source, options.dpi, CalibrationConfig::default()),
                rendered_picture_mask: None,
                rendered_text_mask: None,
                rendered_text_vicinity_mask: None,
                rendered_trusted_foreground_mask: None,
                rendered_acquisition_edge_mask: None,
                rendered_manual_picture_mask: None,
                rendered_manual_protected_mask: None,
                ink_ownership_mask: None,
                normalized_width: 181,
                normalized_height: 151,
                source_page_index: 0,
                half: PageHalf::Full,
                split: &split,
                region,
                render_plan: &plan,
                source_content_box: None,
                fold_edge_blank_leaf: false,
                unowned_fold_edge_blank_leaf: false,
                suppress_bilevel_collapse: true,
                effectively_blank: false,
                pale_tonal_structure: false,
                timings: &mut timings,
            };
            if recompute {
                process_fresh_bilevel_with_capture_conservation::<true>(input)
            } else {
                process_fresh_bilevel_with_capture_conservation::<false>(input)
            }
        };
        let old = render(true);
        let new = render(false);
        assert!(old.image.bilevel().is_some());
        assert_eq!(old.image, new.image);
        assert_eq!(old.binarization_mode, new.binarization_mode);
        assert_eq!(
            serde_json::to_vec(&old.binarization_diagnostics).unwrap(),
            serde_json::to_vec(&new.binarization_diagnostics).unwrap(),
        );
        assert_eq!(old.despeckle_fallback, new.despeckle_fallback);
        assert_eq!(old.emitted_output_mode, new.emitted_output_mode);
        assert_eq!(old.conservation_warnings, new.conservation_warnings);
    }
}
