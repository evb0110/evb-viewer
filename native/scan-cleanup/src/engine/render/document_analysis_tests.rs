use super::*;

#[test]
fn analysis_stage_preserves_synthetic_page_dimensions() {
    let source = GrayImage::new(24, 16, 255);
    let options = CleanupOptions {
        layout: crate::LayoutMode::Single,
        ..CleanupOptions::default()
    };
    let prepared = run(Input {
        source: &source,
        color_source: None,
        options: &options,
        prepare_quality_raster: true,
        render_policy: PageRenderPolicy::COMPLETE,
        document_prior: None,
        calibration_config: CalibrationConfig::default(),
        trusted_mrc_background: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("synthetic analysis should succeed");
    assert_eq!((prepared.full_width, prepared.full_height), (24, 16));
    assert_eq!(
        prepared.split.classification,
        LayoutClassification::SingleUncutPage
    );
}

#[test]
fn final_picture_ownership_applies_manual_zones_before_crop_extension() {
    let rotated = GrayImage::from_vec(
        128,
        128,
        128,
        (0..128)
            .flat_map(|y| {
                (0..128).map(move |x| {
                    if (40..88).contains(&x) && (40..88).contains(&y) {
                        0
                    } else {
                        255
                    }
                })
            })
            .collect(),
    )
    .expect("synthetic raster dimensions must be valid");
    let automatic = BinaryImage::from_fn_parallel(128, 128, |x, y| {
        (40..88).contains(&x) && (40..88).contains(&y)
    });
    let options = CleanupOptions {
        crop_content: true,
        manual_zones: crate::ManualZones {
            picture: vec![crate::PictureZone {
                polygon: crate::NormalizedZonePolygon {
                    points: vec![
                        crate::NormalizedZonePoint { x: 0.0, y: 0.0 },
                        crate::NormalizedZonePoint { x: 0.25, y: 0.0 },
                        crate::NormalizedZonePoint { x: 0.25, y: 0.25 },
                        crate::NormalizedZonePoint { x: 0.0, y: 0.25 },
                    ],
                    rotation: OrthogonalRotation::None,
                },
                layer: crate::PictureZoneLayer::Painter2,
            }],
            fill: vec![],
        },
        ..CleanupOptions::default()
    };
    let rotated_wolf = OnceCell::new();
    let output = finalize_picture_ownership(FinalPictureOwnershipInput {
        half: PageHalf::Full,
        physical_fold_x: None,
        rotated: &rotated,
        rotated_wolf: &rotated_wolf,
        automatic_picture_mask: Some(&automatic),
        trusted_mrc_owned_tone_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        permissive_tone_mask: None,
        picture_mask: None,
        bed: &OnceCell::from(BinaryImage::new(128, 128)),
        acquisition_edge_mask: None,
        options: &options,
        effective_dpi: 300.0,
        calibration: PageCalibration::estimate(&rotated, 300.0, CalibrationConfig::default()),
        content_evidence_complete: false,
    });
    let picture = output.picture_mask.expect("manual owner must be returned");
    let content = output
        .content_picture_mask
        .expect("crop extension must return the updated mask");
    assert!(picture.get(2, 2));
    assert!(picture.get(60, 60));
    assert_eq!(picture, content);
}

#[test]
fn identical_analysis_planes_share_one_allocation() {
    let page = GrayImage::from_vec(
        40,
        30,
        40,
        (0..30)
            .flat_map(|y| (0..40).map(move |x| if (x + y) % 7 == 0 { 30 } else { 230 }))
            .collect(),
    )
    .expect("synthetic raster dimensions must be valid");
    let analyze = |source: &GrayImage, dpi: f64, normalize_illumination: bool| {
        build_analysis_artifact(ArtifactInput {
            source,
            color_source: None,
            options: &CleanupOptions {
                dpi,
                normalize_illumination,
                ..CleanupOptions::default()
            },
            prepare_quality_raster: true,
            render_policy: PageRenderPolicy::COMPLETE,
            document_prior: None,
            calibration_config: CalibrationConfig::default(),
            trusted_mrc_background: None,
            timings: &mut PageStageTimings::default(),
        })
    };

    // At the analysis DPI with normalization off, all three planes are the
    // source itself.
    let identity = analyze(&page, 150.0, false);
    assert!(Arc::ptr_eq(
        &identity.normalized,
        &identity.layout_normalized
    ));
    assert!(Arc::ptr_eq(
        &identity.normalized,
        &identity.canonical_routing_source
    ));
    assert_eq!(identity.canonical_routing_source.data(), page.data());

    // Normalization changes the analysis planes but not the routing source.
    let normalized = analyze(&page, 150.0, true);
    assert!(!Arc::ptr_eq(
        &normalized.normalized,
        &normalized.canonical_routing_source
    ));
    assert_eq!(normalized.canonical_routing_source.data(), page.data());

    // A downscaled analysis keeps a full-resolution routing source of its own.
    let downscaled = analyze(&page, 600.0, false);
    assert_eq!(
        (
            downscaled.canonical_routing_source.width(),
            downscaled.canonical_routing_source.height()
        ),
        (40, 30)
    );
    assert_eq!(downscaled.canonical_routing_source.data(), page.data());
    assert!(downscaled.normalized.width() < 40);
}

fn fnv(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn gray_digest(plane: Option<&GrayImage>) -> Option<u64> {
    plane.map(|plane| fnv(plane.data().iter().copied()))
}

fn mask_digest(mask: Option<&BinaryImage>) -> Option<u64> {
    mask.map(|mask| fnv(mask.words().iter().flat_map(|word| word.to_le_bytes())))
}

/// A textured single page: noisy tinted paper, twenty rows of word blocks and
/// a tinted halftone photograph, so every evidence plane carries pixels.
fn textured_single_page(photo: bool) -> (GrayImage, RgbImage) {
    let (width, height) = (900usize, 1200usize);
    let mut rgb = RgbImage::new(width, height, [240, 236, 226]);
    for y in 0..height {
        for x in 0..width {
            let noise = ((x * 7919 + y * 104_729) % 13) as u8;
            let mut pixel = [234 + noise / 2, 230 + noise / 2, 220 + noise / 2];
            let photo = photo && (450..800).contains(&x) && (500..800).contains(&y);
            if photo {
                let level = 40 + ((x - 450) * 160 / 350) as u8;
                let dot = ((x / 4 + y / 4) % 2 == 0) as u8;
                pixel = [level + 30 * dot, level, level.saturating_sub(20)];
            } else if (80..820).contains(&x) && (100..900).contains(&y) {
                let row = (y - 100) % 40 < 14;
                let word = ((x - 80) / 9 + (y - 100) / 40) % 11 < 8 && (x - 80) % 9 < 6;
                if row && word {
                    pixel = [28, 28, 30];
                }
            }
            rgb.set(x, y, pixel);
        }
    }
    let gray = GrayImage::from_vec(
        width,
        height,
        width,
        (0..height)
            .flat_map(|y| {
                let rgb = &rgb;
                (0..width).map(move |x| {
                    let [r, g, b] = rgb.get(x, y);
                    ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8
                })
            })
            .collect(),
    )
    .expect("synthetic raster dimensions must be valid");
    (gray, rgb)
}

fn artifact_digest(artifact: &AnalysisArtifact) -> Vec<(&'static str, Option<u64>)> {
    vec![
        ("normalized", gray_digest(Some(&artifact.normalized))),
        ("layout", gray_digest(Some(&artifact.layout_normalized))),
        (
            "routing",
            gray_digest(Some(&artifact.canonical_routing_source)),
        ),
        ("picture", mask_digest(artifact.picture_mask.as_deref())),
        (
            "halftone",
            mask_digest(artifact.halftone_zone_mask.as_deref()),
        ),
        (
            "spatial",
            mask_digest(artifact.spatial_tone_mask.as_deref()),
        ),
        (
            "chroma",
            mask_digest(artifact.chroma_picture_mask.as_deref()),
        ),
        (
            "tonal",
            mask_digest(artifact.tonal_protection_mask.as_deref()),
        ),
        (
            "semantic",
            gray_digest(artifact.semantic_preservation_alpha.as_deref()),
        ),
        (
            "photo",
            gray_digest(artifact.photo_preservation_alpha.as_deref()),
        ),
        (
            "tone",
            gray_digest(artifact.tone_preservation_alpha.as_deref()),
        ),
        ("text", mask_digest(artifact.text_mask.as_deref())),
        (
            "vicinity",
            mask_digest(artifact.text_vicinity_mask.as_deref()),
        ),
        (
            "content",
            mask_digest(artifact.content_picture_mask.as_deref()),
        ),
        (
            "faint0",
            mask_digest(artifact.faint_stroke_masks[0].as_deref()),
        ),
        (
            "faint1",
            mask_digest(artifact.faint_stroke_masks[1].as_deref()),
        ),
        ("core", mask_digest(artifact.faint_core.as_deref())),
        (
            "recommendation",
            Some(fnv(format!(
                "{:?} {:?} {} {} {}",
                artifact.output_mode_recommendation,
                artifact.resolved_output_mode,
                matches!(
                    artifact.leaf_kinds.as_slice(),
                    [blankness_policy::LeafKind::Blank]
                ),
                artifact.preserve_confirmed_photo_tones,
                artifact.use_soft_alpha_foreground,
            )
            .into_bytes())),
        ),
    ]
}

/// A single page is one domain that borrows the page planes. Pin both the
/// evidence and the foreground choice that preview and export must share.
#[test]
fn a_single_page_artifact_is_unchanged() {
    let expected: [Vec<(&str, Option<u64>)>; 3] = [
        vec![
            ("normalized", Some(0x33465466b376721e)),
            ("layout", Some(0x466d3dc983370c7b)),
            ("routing", Some(0xefdd14c9d7af7e68)),
            ("picture", Some(0x3a5749eade93c249)),
            ("halftone", Some(0x1bc8f5d86dd958b0)),
            ("spatial", Some(0x12d19be4ceb2ff38)),
            ("chroma", Some(0x7ccb499e6a8f3c25)),
            ("tonal", Some(0xf11fc31feae72b51)),
            ("semantic", Some(0xde86377da8127c7a)),
            ("photo", Some(0x73453235aaa138c3)),
            ("tone", Some(0x73453235aaa138c3)),
            ("text", Some(0x80444e8b252dfc2b)),
            ("vicinity", Some(0xfbc5dfb774910321)),
            ("content", Some(0x617ded43e1c1c191)),
            ("faint0", None),
            ("faint1", None),
            ("core", None),
            // Auto keeps the smooth text foreground over this photograph.
            ("recommendation", Some(0x34ed920c556dcf97)),
        ],
        vec![
            ("normalized", Some(0xefdd14c9d7af7e68)),
            ("layout", Some(0xefdd14c9d7af7e68)),
            ("routing", Some(0xefdd14c9d7af7e68)),
            ("picture", Some(0x3a5749eade93c249)),
            ("halftone", Some(0x1bc8f5d86dd958b0)),
            ("spatial", Some(0x1676f33034557619)),
            ("chroma", None),
            ("tonal", Some(0x3a5749eade93c249)),
            ("semantic", Some(0x5957779c2266217c)),
            ("photo", None),
            ("tone", Some(0x73453235aaa138c3)),
            ("text", Some(0x4b318bce58c65d7d)),
            ("vicinity", Some(0x79396f061430a921)),
            ("content", Some(0x617ded43e1c1c191)),
            ("faint0", None),
            ("faint1", None),
            ("core", None),
            ("recommendation", Some(0x9e71273a55f0c980)),
        ],
        vec![
            ("normalized", Some(0x55aa80d08f2d83a6)),
            ("layout", Some(0x162eb263e9b94964)),
            ("routing", Some(0x8c65921150fe804e)),
            ("picture", Some(0x8ec9b86e2bc6be25)),
            ("halftone", None),
            ("spatial", None),
            ("chroma", None),
            ("tonal", Some(0x8ec9b86e2bc6be25)),
            ("semantic", None),
            ("photo", None),
            ("tone", None),
            ("text", Some(0xca1057a25c3695f9)),
            ("vicinity", Some(0x72e3315218b77c61)),
            ("content", Some(0x8ec9b86e2bc6be25)),
            ("faint0", None),
            ("faint1", None),
            ("core", None),
            ("recommendation", Some(0x8e38b15af9ed8699)),
        ],
    ];
    let cases = [
        (true, OutputMode::Auto, true),
        (true, OutputMode::Bw, false),
        (false, OutputMode::Auto, true),
    ];
    for ((photo, output_mode, normalize_illumination), expected) in cases.into_iter().zip(expected)
    {
        let (gray, rgb) = textured_single_page(photo);
        let options = CleanupOptions {
            dpi: 150.0,
            output_mode,
            normalize_illumination,
            crop_content: true,
            ..CleanupOptions::default()
        };
        let artifact = build_analysis_artifact(ArtifactInput {
            source: &gray,
            color_source: Some(&rgb),
            options: &options,
            prepare_quality_raster: true,
            render_policy: PageRenderPolicy::COMPLETE,
            document_prior: None,
            calibration_config: CalibrationConfig::default(),
            trusted_mrc_background: None,
            timings: &mut PageStageTimings::default(),
        });
        if photo && output_mode == OutputMode::Auto {
            assert!(artifact.use_soft_alpha_foreground);
            assert!(
                artifact
                    .output_mode_recommendation
                    .unwrap()
                    .prefer_soft_alpha_foreground
            );
        }
        assert_eq!(
            artifact_digest(&artifact),
            expected,
            "{output_mode:?} photo={photo}"
        );
    }
}

/// A 1600×1100 sheet at 150 DPI: neutral word rows on both leaves and a 40 px
/// fold at x 780..820 whose pixels `fold` paints. `extra` paints last.
fn text_spread(
    fold: impl Fn(usize, usize) -> [u8; 3],
    extra: impl Fn(usize, usize, [u8; 3]) -> [u8; 3],
) -> (GrayImage, RgbImage) {
    let (width, height) = (1600usize, 1100usize);
    let mut rgb = RgbImage::new(width, height, [228; 3]);
    for y in 0..height {
        for x in 0..width {
            let paper = 226 + ((x * 7919 + y * 104_729) % 5) as u8;
            let mut pixel = [paper; 3];
            let in_leaf = (90..720).contains(&x) || (880..1510).contains(&x);
            if (780..820).contains(&x) {
                pixel = fold(x, y);
            } else if in_leaf && (120..980).contains(&y) {
                let column = if x < 800 { x - 90 } else { x - 880 };
                let row = (y - 120) % 36 < 12;
                let word = (column / 9 + (y - 120) / 36) % 11 < 8 && column % 9 < 6;
                if row && word {
                    pixel = [26; 3];
                }
            }
            rgb.set(x, y, extra(x, y, pixel));
        }
    }
    let gray = GrayImage::from_vec(
        width,
        height,
        width,
        (0..height)
            .flat_map(|y| {
                let rgb = &rgb;
                (0..width).map(move |x| {
                    let [r, g, b] = rgb.get(x, y);
                    ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8
                })
            })
            .collect(),
    )
    .expect("synthetic raster dimensions must be valid");
    (gray, rgb)
}

fn darker_fold(x: usize) -> u8 {
    let distance = (x as f64 + 0.5 - 800.0).abs() / 20.0;
    (226.0 - 130.0 * (1.0 - distance).max(0.0)) as u8
}

fn analyze_auto_spread(gray: &GrayImage, rgb: Option<&RgbImage>) -> PreparedAnalysis {
    let options = CleanupOptions {
        dpi: 150.0,
        output_mode: OutputMode::Auto,
        crop_content: true,
        ..CleanupOptions::default()
    };
    let prepared = run(Input {
        source: gray,
        color_source: rgb,
        options: &options,
        prepare_quality_raster: true,
        render_policy: PageRenderPolicy::COMPLETE,
        document_prior: None,
        calibration_config: CalibrationConfig::default(),
        trusted_mrc_background: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("synthetic spread analysis should succeed");
    assert_eq!(
        prepared.split.classification,
        LayoutClassification::TwoPageSpread
    );
    prepared
}

#[test]
fn a_gutter_strip_does_not_color_two_clean_text_leaves() {
    let (gray, rgb) = text_spread(
        |x, _| {
            let base = darker_fold(x);
            [base.saturating_add(40), base, base]
        },
        |_, _, pixel| pixel,
    );
    let prepared = analyze_auto_spread(&gray, Some(&rgb));
    let recommendation = prepared
        .output_mode_recommendation
        .expect("Auto analysis recommends a mode");
    assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
}

#[test]
fn a_smear_across_the_fold_does_not_make_both_leaves_tonal() {
    let (gray, _) = text_spread(
        |x, _| [darker_fold(x); 3],
        |x, y, pixel| {
            if (500..700).contains(&y) && (200..1400).contains(&x) {
                let level = 160.0 + 20.0 * ((x as f64 / 180.0).sin() + (y as f64 / 70.0).cos());
                [pixel[0].min(level as u8); 3]
            } else {
                pixel
            }
        },
    );
    let prepared = analyze_auto_spread(&gray, None);
    let recommendation = prepared
        .output_mode_recommendation
        .expect("Auto analysis recommends a mode");
    assert_eq!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
    assert!(prepared
        .picture_mask
        .as_deref()
        .is_none_or(|mask| mask.count_black() == 0));
}

#[test]
fn a_photo_leaf_keeps_the_page_tonal() {
    // A text leaf and a leaf carrying a halftone photograph, with a fold.
    let (left, _) = textured_single_page(false);
    let (right, _) = textured_single_page(true);
    let gray = GrayImage::from_vec(
        1840,
        1200,
        1840,
        (0..1200)
            .flat_map(|y| {
                let (left, right) = (&left, &right);
                (0..1840).map(move |x| match x {
                    0..900 => left.get(x, y),
                    900..940 => darker_fold(x - 120),
                    _ => right.get(x - 940, y),
                })
            })
            .collect(),
    )
    .expect("synthetic raster dimensions must be valid");
    let prepared = analyze_auto_spread(&gray, None);
    let recommendation = prepared
        .output_mode_recommendation
        .expect("Auto analysis recommends a mode");
    assert_ne!(recommendation.mode, OutputMode::Bw, "{recommendation:?}");
    let picture = prepared
        .picture_mask
        .as_deref()
        .expect("a photo leaf has a picture owner");
    assert!(picture.count_black() > 0);
    let right_leaf = output_regions(
        prepared.full_width,
        prepared.full_height,
        &prepared.split,
        crate::LayoutMode::Auto,
    )[1]
    .0;
    let right_left = (right_leaf.x * prepared.scale_x).floor() as usize;
    for y in 0..picture.height() {
        for x in 0..right_left.min(picture.width()) {
            assert!(
                !picture.get(x, y),
                "picture pixel outside the right leaf at {x},{y}"
            );
        }
    }
}

#[test]
fn scale_analysis_region_matches_rounded_endpoints_without_overhang() {
    let source_right = Rect::new(1001.0, 0.0, 999.0, 1200.0);
    let scaled = super::scale_analysis_region(source_right, 0.5, 0.5, 1000, 600);
    assert_eq!(scaled, Rect::new(501.0, 0.0, 499.0, 600.0));
    let plane = GrayImage::new(1000, 600, 120);
    let cropped = super::crop_gray(&plane, scaled);
    assert_eq!((cropped.width(), cropped.height()), (499, 600));
    assert_eq!(cropped.get(498, 300), 120);

    let prepared = super::region_preparation::prepare(super::region_preparation::Input {
        analysis_normalized: &plane,
        analysis_scale_x: 0.5,
        analysis_scale_y: 0.5,
        analysis_picture_mask: None,
        analysis_acquisition_mask: None,
        faint_stroke_masks: [None, None],
        tone_picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        written_columns: None,
        options: &CleanupOptions::default(),
        half: PageHalf::Right,
        region: source_right,
        working_width: 999,
        working_height: 1200,
    });
    assert_eq!(
        (
            prepared.analysis_working.width(),
            prepared.analysis_working.height()
        ),
        (499, 600)
    );
    assert_eq!(prepared.analysis_working.get(498, 300), 120);
}

#[test]
fn a_cohort_cut_keeps_its_verified_leaf_edges_through_page_planning() {
    // The fold strip at x 520..541 sits beside a printed rule at x 503..560.
    // The cohort cut clears the rule, so the planned right leaf must still
    // begin before it, at the cut.
    let (width, height) = (980usize, 684usize);
    let mut gray = GrayImage::new(width, height, 245);
    let mut paint = |x: std::ops::Range<usize>, y: std::ops::Range<usize>, ink: u8| {
        for row in y {
            for column in x.clone() {
                gray.set(column, row, ink);
            }
        }
    };
    paint(520..541, 0..height, 140);
    for (row, y) in (54..height - 60).step_by(19).enumerate() {
        let (mut x, mut word) = (589, row % 5);
        while x < 925 {
            let end = (x + 15 + word * 7 % 27).min(925);
            paint(x..end, y..y + 4, 20);
            x = end + 6;
            word += 1;
        }
    }
    paint(503..560, 333..337, 15);
    let prior = DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.5),
        cluster_dims: crate::split::ClusterDimensions {
            width: width as f64,
            height: height as f64,
        },
        agreement_strength: 0.91,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: Some(crate::split::CutterCorridor {
            low_ratio: 0.45,
            high_ratio: 0.55,
            expected_ratio: 0.5,
            anchor_count: 10,
            considered_count: 11,
        }),
    };
    let options = CleanupOptions {
        dpi: 150.0,
        crop_content: true,
        ..CleanupOptions::default()
    };
    let prepared = run(Input {
        source: &gray,
        color_source: None,
        options: &options,
        prepare_quality_raster: true,
        render_policy: PageRenderPolicy::COMPLETE,
        document_prior: Some(prior),
        calibration_config: CalibrationConfig::default(),
        trusted_mrc_background: None,
        timings: &mut PageStageTimings::default(),
    })
    .expect("synthetic cohort analysis should succeed");
    let split = &prepared.split;
    assert_eq!(split.classification, LayoutClassification::TwoPageSpread);
    assert_eq!(
        split.decision_basis,
        crate::split::LayoutDecisionBasis::CohortReconciled
    );
    let right_leaf_left = split.pages[1]
        .points
        .iter()
        .map(|point| point.x)
        .fold(f64::INFINITY, f64::min);
    assert!(
        right_leaf_left <= 503.0,
        "the right leaf keeps the printed rule: {right_leaf_left} {split:?}"
    );
}

const SHEET: (usize, usize) = (980, 684);

/// A made-up black and white spread: two leaves of word-like text, and
/// whatever `extra` paints over them.
fn printed_sheet(leaves: &[(usize, usize)], extra: impl Fn(usize, usize) -> bool) -> GrayImage {
    let (width, height) = SHEET;
    let mut gray = GrayImage::new(width, height, 255);
    for &(left, right) in leaves {
        for (row, top) in (54..height - 60).step_by(19).enumerate() {
            let (mut x, mut word) = (left, row % 5);
            while x < right {
                let end = (x + 15 + word * 7 % 27).min(right);
                // Letters four pixels wide, two apart.
                for column in (x..end).filter(|column| (column - x) % 6 < 4) {
                    for y in top..top + 8 {
                        gray.set(column, y, 0);
                    }
                }
                x = end + 8;
                word += 1;
            }
        }
    }
    for y in 0..height {
        for x in 0..width {
            if extra(x, y) {
                gray.set(x, y, 0);
            }
        }
    }
    gray
}

const LEAVES: [(usize, usize); 2] = [(55, 440), (540, 925)];

/// The scanner's bar along the head, a few pixels inside the raster.
fn head_bar(x: usize, y: usize) -> bool {
    (4..SHEET.0 - 4).contains(&x) && (6..14).contains(&y)
}

/// [`head_bar`] joined to a piece of the sheet's right edge.
fn joined_bar(x: usize, y: usize) -> bool {
    head_bar(x, y) || ((966..976).contains(&x) && (6..150).contains(&y))
}

fn analyze_in_spread_cohort(
    gray: &GrayImage,
    strong: bool,
) -> crate::engine::render::PageAnalysisResult {
    let prior = DocumentPrior {
        dominant_layout: LayoutClassification::TwoPageSpread,
        cutter_ratio_median: Some(0.5),
        cluster_dims: crate::split::ClusterDimensions {
            width: SHEET.0 as f64,
            height: SHEET.1 as f64,
        },
        agreement_strength: 0.91,
        stroke_width_median_px: None,
        x_height_median_px: None,
        cutter_corridor: strong.then_some(crate::split::CutterCorridor {
            low_ratio: 0.45,
            high_ratio: 0.55,
            expected_ratio: 0.5,
            anchor_count: 10,
            considered_count: 11,
        }),
    };
    crate::engine::render::analyze_page_with_document_prior(
        gray,
        &CleanupOptions {
            dpi: 150.0,
            crop_content: true,
            ..CleanupOptions::default()
        },
        Some(prior),
    )
    .expect("a made-up sheet is analyzed")
}

/// The sheet is cut in the empty gutter.
fn assert_cut_in_gutter(name: &str, gray: &GrayImage) {
    let result = analyze_in_spread_cohort(gray, true);
    assert_eq!(
        result.classification,
        LayoutClassification::TwoPageSpread,
        "{name}: {:?}",
        result.cohort_conflict
    );
    let cutter = result.cutter_x.expect("a spread has a cut");
    assert!((440.0..=540.0).contains(&cutter), "{name}: {cutter}");
}

fn assert_kept_whole(name: &str, gray: &GrayImage) {
    let result = analyze_in_spread_cohort(gray, true);
    assert_eq!(
        result.classification,
        LayoutClassification::SingleUncutPage,
        "{name}: {:?}",
        result.cutter_x
    );
}

#[test]
fn a_scanner_bar_inside_the_raster_never_blocks_a_cohort_cut() {
    let spine = |x: usize, y: usize| (489..492).contains(&x) && y >= 6;
    let tilted = |x: usize, y: usize| (484 + y / 60..487 + y / 60).contains(&x) && y >= 6;
    let table = |x: usize, y: usize| {
        (540..925).contains(&x) && (300..420).contains(&y) && (y - 300) % 30 < 2
    };
    assert_cut_in_gutter("bar", &printed_sheet(&LEAVES, head_bar));
    assert_cut_in_gutter("bar joined to an edge", &printed_sheet(&LEAVES, joined_bar));
    assert_cut_in_gutter(
        "bar and dust",
        &printed_sheet(&LEAVES, |x, y| {
            joined_bar(x, y) || ((470..472).contains(&x) && y % 97 < 2)
        }),
    );
    assert_cut_in_gutter(
        "bar and spine line",
        &printed_sheet(&LEAVES, |x, y| head_bar(x, y) || spine(x, y)),
    );
    assert_cut_in_gutter(
        "bar and tilted spine line",
        &printed_sheet(&LEAVES, |x, y| head_bar(x, y) || tilted(x, y)),
    );
    assert_cut_in_gutter(
        "bar, spine line and a table beside it",
        &printed_sheet(&LEAVES, |x, y| head_bar(x, y) || spine(x, y) || table(x, y)),
    );
}

#[test]
fn a_spine_line_joined_to_a_scanner_bar_is_in_neither_leafs_content() {
    let sheet = printed_sheet(&LEAVES, |x, y| {
        head_bar(x, y) || ((489..492).contains(&x) && y >= 6)
    });
    let boxes: Vec<_> = analyze_in_spread_cohort(&sheet, true)
        .outputs
        .iter()
        .map(|output| output.content_box.expect("a printed leaf"))
        .collect();
    // Leaf coordinates: each box is its text block and nothing beside it.
    assert_eq!(boxes.len(), 2);
    for content in boxes {
        assert_eq!((content.y, content.width), (54.0, 385.0), "{content:?}");
    }
}

#[test]
fn content_across_the_gutter_keeps_a_barred_sheet_whole() {
    let picture = |x: usize, y: usize| {
        (380..620).contains(&x) && (200..460).contains(&y) && (x * 7 + y * 3) % 11 < 8
    };
    let title = |x: usize, y: usize| {
        (300..700).contains(&x) && (24..44).contains(&y) && (x - 300) % 16 < 11
    };
    assert_kept_whole(
        "picture",
        &printed_sheet(&LEAVES, |x, y| joined_bar(x, y) || picture(x, y)),
    );
    assert_kept_whole(
        "title",
        &printed_sheet(&LEAVES, |x, y| joined_bar(x, y) || title(x, y)),
    );
    assert_kept_whole("landscape page", &printed_sheet(&[(80, 900)], joined_bar));
}

#[test]
fn without_a_strong_cohort_a_scanner_bar_is_judged_as_before() {
    let result = analyze_in_spread_cohort(&printed_sheet(&LEAVES, joined_bar), false);
    assert_ne!(
        result.decision_basis,
        crate::split::LayoutDecisionBasis::CohortReconciled
    );
}

#[test]
fn manual_eraser3_wins_over_chroma_picture_ownership_in_mixed_mode() {
    use crate::engine::render::clean_page_with_color;
    use crate::{
        LayoutMode, ManualZones, NormalizedZonePoint, NormalizedZonePolygon, OutputMode,
        PictureZone, PictureZoneLayer,
    };

    let width = 850usize;
    let height = 1100usize;
    let mut color = RgbImage::new(width, height, [255, 255, 255]);
    let mut gray = GrayImage::new(width, height, 255);
    // Twelve black text lines in the upper body.
    for line in 0..12 {
        let top = 100 + line * 42;
        for glyph in 0..38 {
            let left = 90 + glyph * 16;
            for y in top..top + 14 {
                for x in left..left + 8 {
                    if x < left + 2 || y < top + 2 || y >= top + 12 {
                        color.set(x, y, [20, 20, 20]);
                        gray.set(x, y, 20);
                    }
                }
            }
        }
    }
    // 36x36 red legend square at (300, 800).
    for y in 800..836 {
        for x in 300..336 {
            color.set(x, y, [254, 0, 0]);
            gray.set(x, y, 76);
        }
    }

    let square_polygon = NormalizedZonePolygon {
        points: vec![
            NormalizedZonePoint {
                x: 275.0 / width as f64,
                y: 775.0 / height as f64,
            },
            NormalizedZonePoint {
                x: 365.0 / width as f64,
                y: 775.0 / height as f64,
            },
            NormalizedZonePoint {
                x: 365.0 / width as f64,
                y: 865.0 / height as f64,
            },
            NormalizedZonePoint {
                x: 275.0 / width as f64,
                y: 865.0 / height as f64,
            },
        ],
        rotation: crate::OrthogonalRotation::None,
    };

    let render_red_and_dark = |layers: &[PictureZoneLayer]| -> (usize, usize) {
        let options = CleanupOptions {
            dpi: 200.0,
            source_dpi: Some(200.0),
            layout: LayoutMode::Single,
            output_mode: OutputMode::Mixed,
            crop_content: false,
            match_page_size: false,
            despeckle: false,
            manual_zones: ManualZones {
                picture: layers
                    .iter()
                    .map(|&layer| PictureZone {
                        layer,
                        polygon: square_polygon.clone(),
                    })
                    .collect(),
                fill: Vec::new(),
            },
            ..CleanupOptions::default()
        };
        let result = clean_page_with_color(&gray, Some(&color), &options, 0)
            .expect("mixed cleanup should succeed");
        let output = &result.outputs[0];
        let mut red = 0usize;
        let mut dark = 0usize;
        if let Some(rgb) = output.color_image.as_ref() {
            for y in 800..836 {
                for x in 300..336 {
                    let [r, g, b] = rgb.get(x, y);
                    if r > 180 && r > g.saturating_add(80) && r > b.saturating_add(80) {
                        red += 1;
                    }
                    if r < 120 && g < 120 && b < 120 {
                        dark += 1;
                    }
                }
            }
        } else {
            match &output.image {
                CleanupRaster::Bilevel(binary) => {
                    for y in 800..836 {
                        for x in 300..336 {
                            if binary.get(x, y) {
                                dark += 1;
                            }
                        }
                    }
                }
                CleanupRaster::Gray(raster) => {
                    for y in 800..836 {
                        for x in 300..336 {
                            if raster.get(x, y) < 120 {
                                dark += 1;
                            }
                        }
                    }
                }
            }
        }
        (red, dark)
    };

    let (no_zone_red, _) = render_red_and_dark(&[]);
    assert!(
        no_zone_red >= 800,
        "without zones the red mark should stay chromatic: {no_zone_red}"
    );

    let (eraser3_red, eraser3_dark) = render_red_and_dark(&[PictureZoneLayer::Eraser3]);
    assert_eq!(
        eraser3_red, 0,
        "Eraser3 must remove independent chroma from the Mixed picture layer"
    );
    assert!(
        eraser3_dark >= 800,
        "Eraser3 should keep the mark as dark binary ink: {eraser3_dark}"
    );

    let (painter_then_eraser3_red, _) =
        render_red_and_dark(&[PictureZoneLayer::Painter2, PictureZoneLayer::Eraser3]);
    assert_eq!(
        painter_then_eraser3_red, 0,
        "Eraser3 must still override Painter2 on an independently chromatic mark"
    );

    let (eraser1_then_painter_red, _) =
        render_red_and_dark(&[PictureZoneLayer::Eraser1, PictureZoneLayer::Painter2]);
    assert!(
        eraser1_then_painter_red >= 800,
        "Painter2 must retain priority over Eraser1: {eraser1_then_painter_red}"
    );

    let (eraser1_only_red, _) = render_red_and_dark(&[PictureZoneLayer::Eraser1]);
    assert_eq!(
        eraser1_only_red, 0,
        "Eraser1 alone must also remove automatic chromatic picture ownership"
    );
}

/// The left edge of the content box of a printed page whose left margin
/// carries a light mark. `mark` gives its depth below the paper.
fn left_edge_beside(mode: OutputMode, mark: impl Fn(f64, f64) -> f64) -> f64 {
    let mut gray = GrayImage::new(900, 1200, 245);
    for (row, top) in (150..1050).step_by(26).enumerate() {
        for x in 200..720 {
            let place = x - 200 + row * 17;
            if place % 60 < 48 && place % 8 < 3 {
                for y in top..top + 11 {
                    gray.set(x, y, 30);
                }
            }
        }
    }
    for y in 400..600 {
        for x in 30..170 {
            let depth = mark(x as f64, y as f64).round() as u8;
            gray.set(x, y, 245 - depth);
        }
    }
    crate::engine::render::analyze_page_with_document_prior(
        &gray,
        &CleanupOptions {
            dpi: 150.0,
            crop_content: true,
            output_mode: mode,
            layout: crate::LayoutMode::Single,
            ..CleanupOptions::default()
        },
        None,
    )
    .expect("a made-up page is analyzed")
    .outputs[0]
        .content_box
        .expect("the page has content")
        .x
}

/// Distance to the nearest of three round letters in the margin.
fn from_letters(x: f64, y: f64, radius: f64) -> f64 {
    [70.0, 100.0, 130.0]
        .map(|center: f64| ((x - center).hypot(y - 500.0) - radius).abs())
        .into_iter()
        .fold(f64::INFINITY, f64::min)
}

const MODES: [OutputMode; 4] = [
    OutputMode::Bw,
    OutputMode::Grayscale,
    OutputMode::Color,
    OutputMode::Auto,
];

#[test]
fn the_automatic_crop_keeps_a_light_pencil_line_in_every_mode() {
    for mode in MODES {
        for depth in [40.0, 100.0] {
            let left = left_edge_beside(mode, |x, y| {
                let line = 500.0 + 25.0 * (x / 14.0).sin();
                let on = (50.0..150.0).contains(&x) && (y - line).abs() < 1.5;
                f64::from(u8::from(on)) * depth
            });
            assert!(left <= 54.0, "{mode:?}, {depth} levels: {left}");
        }
    }
}

#[test]
fn the_automatic_crop_keeps_small_light_letters() {
    for mode in MODES {
        let left = left_edge_beside(mode, |x, y| {
            f64::from(u8::from(from_letters(x, y, 6.0) <= 1.5)) * 40.0
        });
        assert!(left <= 66.0, "{mode:?}: {left}");
    }
}

/// The same letters with soft edges are print from the back of the leaf.
#[test]
fn the_automatic_crop_leaves_out_soft_letters_from_the_reverse_side() {
    for mode in MODES {
        let left = left_edge_beside(mode, |x, y| {
            40.0 * (-from_letters(x, y, 8.0).powi(2) / 8.0).exp()
        });
        assert!(left >= 190.0, "{mode:?}: {left}");
    }
}

/// The lines the darkening step counts on each leaf of a spread, in the page
/// analysis and in the finished page. `protect` gives the leaf columns from
/// that place on to a picture.
fn darkened_lines(gray: &GrayImage, protect: Option<f64>) -> [Vec<usize>; 2] {
    let point = |x, y| crate::NormalizedZonePoint { x, y };
    let options = CleanupOptions {
        dpi: 150.0,
        layout: crate::LayoutMode::TwoPage,
        manual_split_x: Some(crate::NormalizedSplit {
            x: 0.5,
            rotation: crate::OrthogonalRotation::None,
        }),
        output_mode: OutputMode::Grayscale,
        manual_zones: crate::ManualZones {
            picture: protect
                .map(|from| crate::PictureZone {
                    layer: crate::PictureZoneLayer::Painter2,
                    polygon: crate::NormalizedZonePolygon {
                        points: vec![
                            point(from, 0.05),
                            point(0.98, 0.05),
                            point(0.98, 0.95),
                            point(from, 0.95),
                        ],
                        rotation: crate::OrthogonalRotation::None,
                    },
                })
                .into_iter()
                .collect(),
            fill: Vec::new(),
        },
        ..CleanupOptions::default()
    };
    let planned = crate::engine::render::analyze_page(gray, &options).expect("a sheet is analyzed");
    let finished = crate::engine::render::clean_page_with_color(gray, None, &options, 0)
        .expect("a sheet is cleaned");
    let lines = |tone: Option<crate::text_tone::TextToneDiagnostics>| {
        tone.expect("a grey leaf has a tone finding")
            .text_line_count
    };
    [
        planned
            .outputs
            .iter()
            .map(|leaf| lines(leaf.text_tone_diagnostics))
            .collect(),
        finished
            .outputs
            .iter()
            .map(|leaf| lines(leaf.metadata.text_tone_diagnostics))
            .collect(),
    ]
}

/// A spread of signs, a closed box with a cross in it, at the given places.
fn sign_spread(width: usize, places: &[(usize, usize)]) -> GrayImage {
    let mut gray = GrayImage::new(1200, 760, 226);
    for &(left, top) in places {
        for i in 0..width {
            for j in 0..14 {
                let stroke = |at: usize, size: usize| {
                    at < 2 || at + 2 >= size || (size / 2 - 1..size / 2 + 1).contains(&at)
                };
                if stroke(i, width) || stroke(j, 14) {
                    gray.set(left + i, top + j, 50);
                }
            }
        }
    }
    gray
}

#[test]
fn each_leaf_written_in_columns_is_darkened_by_its_own_columns() {
    // Eight columns on the left leaf, eleven on the right.
    let places: Vec<_> = (0..8)
        .map(|column| 90 + column * 55)
        .chain((0..11).map(|column| 640 + column * 46))
        .flat_map(|left| (0..26).map(move |sign| (left, 140 + left % 7 + sign * 18)))
        .collect();
    let gray = sign_spread(14, &places);
    assert_eq!(darkened_lines(&gray, None), [vec![8, 11], vec![8, 11]]);
    // A picture over the last four columns takes them out of the count.
    let protect = Some((640.0 + 6.0 * 46.0 + 30.0) / 1200.0);
    assert_eq!(darkened_lines(&gray, protect), [vec![8, 7], vec![8, 7]]);
    // A leaf whose columns all belong to a picture has no line left.
    let protect = Some(0.51);
    assert_eq!(darkened_lines(&gray, protect), [vec![8, 0], vec![8, 0]]);
}

#[test]
fn a_leaf_in_rows_beside_a_leaf_in_columns_is_darkened_by_its_rows() {
    let places: Vec<_> = (0..8)
        .flat_map(|column| (0..26).map(move |sign| (90 + column * 55, 140 + sign * 18)))
        .chain((0..9).flat_map(|row| (0..24).map(move |sign| (660 + sign * 18, 150 + row * 50))))
        .collect();
    let gray = sign_spread(14, &places);
    assert_eq!(darkened_lines(&gray, None), [vec![8, 9], vec![8, 9]]);
}

#[test]
fn a_sparse_table_is_darkened_by_its_rows() {
    // Four rows of eight two-digit numbers on each leaf: too few to darken by,
    // though the numbers stand in eight columns.
    let places: Vec<_> = [80, 680]
        .into_iter()
        .flat_map(|leaf| (0..16).map(move |digit| leaf + digit * 11 + digit / 2 * 10))
        .flat_map(|left| (0..4).map(move |row| (left, 300 + row * 34)))
        .collect();
    let gray = sign_spread(8, &places);
    assert_eq!(darkened_lines(&gray, None), [vec![4, 4], vec![4, 4]]);
}
