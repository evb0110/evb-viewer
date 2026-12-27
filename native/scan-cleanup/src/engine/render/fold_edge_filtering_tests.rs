use super::*;
use crate::split::FoldBand;

#[test]
fn leaves_non_spread_input_unchanged() {
    let binary = BinaryImage::from_fn_parallel(8, 8, |x, y| x == y);
    let split = crate::split::single_page(8, 8);
    let plan = ComposedRenderPlan::new(
        Rect::new(0.0, 0.0, 8.0, 8.0),
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        8,
        8,
        Rect::new(0.0, 0.0, 8.0, 8.0),
    );
    let Output { kept, removed, .. } = run(Input {
        binary: Cow::Borrowed(&binary),
        spread_source: None,
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        acquisition_edge_mask: None,
        manual_protected_mask: None,
        half: PageHalf::Full,
        split: &split,
        region: Rect::new(0.0, 0.0, 8.0, 8.0),
        render_plan: &plan,
        source_content_box: None,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
    });
    assert_eq!(kept, binary);
    assert_eq!(removed.map_or(0, |mask| mask.count_black()), 0);
}

#[test]
fn rail_stage_without_measured_gutter_preserves_all_component_labels() {
    let binary = BinaryImage::from_fn_parallel(16, 16, |x, y| x == 7 && (4..12).contains(&y));
    let split = crate::split::single_page(16, 16);
    let region = Rect::new(0.0, 0.0, 16.0, 16.0);
    let plan = ComposedRenderPlan::new(
        region,
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        16,
        16,
        region,
    );
    let geometry = prepare_fold_geometry(FoldGeometryInput {
        half: PageHalf::Left,
        region,
        render_plan: &plan,
        source_content_box: None,
    })
    .expect("the synthetic fold samples must map");
    let context = prepare_filter_context(FilterContextInput {
        binary: &binary,
        spread_source: None,
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        manual_protected_mask: None,
        half: PageHalf::Left,
        region,
        render_plan: &plan,
        fold_geometry: &geometry,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
        split: &split,
    });
    let labels = classify_rail_candidates(&context);
    assert!(labels.iter().all(|claimed| !claimed));
}

#[test]
fn rail_stage_groups_aligned_ragged_components_and_marks_them_for_removal() {
    let height = 180;
    let mut split = crate::split::detect_split(
        &GrayImage::new(800, height, 255),
        300.0,
        crate::LayoutMode::TwoPage,
        None,
    );
    split.cutter_x = Some(400.0);
    split.diagnostics.fold_band = FoldBand::measured(390.0, 410.0);
    let region = Rect::new(400.0, 0.0, 400.0, height as f64);
    let plan = ComposedRenderPlan::new(
        region,
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        400,
        height,
        Rect::new(0.0, 0.0, 400.0, height as f64),
    );
    let mut binary = BinaryImage::new(400, height);
    for y in 25..145 {
        binary.set(0, y, true);
        binary.set(1, y, true);
        if y % 4 != 0 {
            for x in 2..6 {
                binary.set(x, y, true);
            }
        }
    }
    let geometry = prepare_fold_geometry(FoldGeometryInput {
        half: PageHalf::Right,
        region,
        render_plan: &plan,
        source_content_box: None,
    })
    .expect("the synthetic fold samples must map");
    let context = prepare_filter_context(FilterContextInput {
        binary: &binary,
        spread_source: None,
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        manual_protected_mask: None,
        half: PageHalf::Right,
        region,
        render_plan: &plan,
        fold_geometry: &geometry,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
        split: &split,
    });
    let labels = classify_rail_candidates(&context);
    assert!(labels.iter().any(|claimed| *claimed));
    let kept = retain_fragments(&context, &labels);
    assert_eq!(kept.count_black(), 0);
}

fn scanedge_left_shadow_fixture() -> &'static GrayImage {
    static FIXTURE: std::sync::OnceLock<GrayImage> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| {
        crate::io::png::decode_gray(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/leaf-edge/scanedge-left-shadow.png"
            )),
            crate::domain::options::DEFAULT_MAX_PIXELS,
            crate::domain::options::DEFAULT_MAX_DIMENSION,
        )
        .unwrap()
    })
}

fn assert_single_page_scanner_shadow_renders_as_paper(mirror: bool, crop_content: bool) {
    let fixture = scanedge_left_shadow_fixture();
    let mut source = fixture.clone();
    if mirror {
        for y in 0..fixture.height() {
            for x in 0..fixture.width() {
                source.set(x, y, fixture.get(fixture.width() - 1 - x, y));
            }
        }
    }
    let mut control = source.clone();
    for y in 40..1160 {
        for x in 0..5 {
            control.set(if mirror { source.width() - 1 - x } else { x }, y, 222);
        }
    }
    let options = CleanupOptions {
        dpi: 300.0,
        layout: crate::LayoutMode::Single,
        match_page_size: false,
        crop_content,
        ..CleanupOptions::default()
    };
    let output = clean_page(&source, &options, 0).unwrap().outputs.remove(0);
    let expected = clean_page(&control, &options, 0).unwrap().outputs.remove(0);
    assert_eq!(output.metadata.crop_rect, expected.metadata.crop_rect);
    let crop = output.metadata.crop_rect;
    // The output may sit on a finer grid than the scan's own.
    let scale = output.metadata.render_dpi / options.dpi;
    let start = if mirror {
        ((source.width() as f64 - 8.0 - crop.x) * scale).max(0.0) as usize
    } else {
        (-crop.x * scale).max(0.0) as usize
    };
    let band = (8.0 * scale).ceil() as usize;
    let densest_edge_column = (start..(start + band).min(output.image.width()))
        .map(|x| {
            (0..output.image.height())
                .filter(|&y| output.image.get(x, y) == 0)
                .count()
        })
        .max()
        .unwrap_or(0);
    assert_eq!(
        densest_edge_column, 0,
        "scanner shadow survived: mirror={mirror}, crop={crop_content}"
    );
    assert_eq!(
        crate::io::png::encode_gray(&output.image.to_gray()).unwrap(),
        crate::io::png::encode_gray(&expected.image.to_gray()).unwrap(),
        "removing the shadow changed rendered margin text"
    );
}

#[test]
fn single_page_scanner_shadow_left_uncropped_renders_as_paper_without_changing_margin_text() {
    assert_single_page_scanner_shadow_renders_as_paper(false, false);
}

#[test]
fn single_page_scanner_shadow_left_cropped_renders_as_paper_without_changing_margin_text() {
    assert_single_page_scanner_shadow_renders_as_paper(false, true);
}

#[test]
fn single_page_scanner_shadow_right_uncropped_renders_as_paper_without_changing_margin_text() {
    assert_single_page_scanner_shadow_renders_as_paper(true, false);
}

#[test]
fn single_page_scanner_shadow_right_cropped_renders_as_paper_without_changing_margin_text() {
    assert_single_page_scanner_shadow_renders_as_paper(true, true);
}

#[test]
fn manual_protection_unconditionally_vetoes_fold_edge_fragment_and_rail_removal() {
    let height = 180;
    let mut split = crate::split::detect_split(
        &GrayImage::new(800, height, 255),
        300.0,
        crate::LayoutMode::TwoPage,
        None,
    );
    split.cutter_x = Some(400.0);
    split.diagnostics.fold_band = FoldBand::measured(390.0, 410.0);
    let region = Rect::new(400.0, 0.0, 400.0, height as f64);
    let plan = ComposedRenderPlan::new(
        region,
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        400,
        height,
        Rect::new(0.0, 0.0, 400.0, height as f64),
    );
    let mut binary = BinaryImage::new(400, height);
    let mut manual = BinaryImage::new(400, height);
    let mut crossing_spread = GrayImage::new(800, height, 245);
    for y in 50..56 {
        for x in 394..404 {
            crossing_spread.set(x, y, 25);
        }
        for x in 0..4 {
            binary.set(x, y, true);
            manual.set(x, y, true);
        }
    }
    let Output { kept, .. } = run(Input {
        binary: Cow::Borrowed(&binary),
        spread_source: Some(&crossing_spread),
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        acquisition_edge_mask: None,
        manual_protected_mask: Some(&manual),
        half: PageHalf::Right,
        split: &split,
        region,
        render_plan: &plan,
        source_content_box: None,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
    });
    assert_eq!(
        kept.count_black(),
        binary.count_black(),
        "manual protection must unconditionally veto fold-edge fragment removal"
    );

    // Also verify manual protection vetoes a measured ragged rail on the fold.
    let mut rail = BinaryImage::new(400, height);
    let mut rail_manual = BinaryImage::new(400, height);
    for y in 25..145 {
        rail.set(0, y, true);
        rail.set(1, y, true);
        if y % 4 != 0 {
            for x in 2..6 {
                rail.set(x, y, true);
            }
        }
    }
    for y in 60..80 {
        for x in 0..6 {
            rail_manual.set(x, y, true);
        }
    }
    let Output {
        kept: kept_rail, ..
    } = run(Input {
        binary: Cow::Borrowed(&rail),
        spread_source: None,
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        acquisition_edge_mask: None,
        manual_protected_mask: Some(&rail_manual),
        half: PageHalf::Right,
        split: &split,
        region,
        render_plan: &plan,
        source_content_box: None,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
    });
    assert_eq!(
        kept_rail.count_black(),
        rail.count_black(),
        "manual protection must unconditionally veto measured fold-rail removal"
    );
}

#[test]
fn missing_spread_source_and_blank_speck_never_erase_unproved_fold_marks() {
    let height = 120;
    let mut split = crate::split::detect_split(
        &GrayImage::new(800, height, 255),
        300.0,
        crate::LayoutMode::TwoPage,
        None,
    );
    split.cutter_x = Some(400.0);
    let region = Rect::new(400.0, 0.0, 400.0, height as f64);
    let plan = ComposedRenderPlan::new(
        region,
        Affine::IDENTITY,
        Affine::IDENTITY,
        None,
        400,
        height,
        Rect::new(0.0, 0.0, 400.0, height as f64),
    );
    let mut binary = BinaryImage::new(400, height);
    for y in 50..54 {
        for x in 0..3 {
            binary.set(x, y, true);
        }
    }
    // Without spread_source, facing-page origin is NOT proved.
    let Output { kept, .. } = run(Input {
        binary: Cow::Borrowed(&binary),
        spread_source: None,
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        acquisition_edge_mask: None,
        manual_protected_mask: None,
        half: PageHalf::Right,
        split: &split,
        region,
        render_plan: &plan,
        source_content_box: None,
        blank_leaf: false,
        dpi: 300.0,
        canonical_dpi: 300.0,
    });
    assert_eq!(
        kept.count_black(),
        binary.count_black(),
        "missing spread_source must never prove facing-page origin"
    );

    // Even on a blank leaf, an unproved fold-corridor mark must survive.
    let clean_spread = GrayImage::new(800, height, 245);
    let Output {
        kept: blank_kept, ..
    } = run(Input {
        binary: Cow::Borrowed(&binary),
        spread_source: Some(&clean_spread),
        picture_mask: None,
        text_mask: None,
        text_vicinity_mask: None,
        acquisition_edge_mask: None,
        manual_protected_mask: None,
        half: PageHalf::Right,
        split: &split,
        region,
        render_plan: &plan,
        source_content_box: None,
        blank_leaf: true,
        dpi: 300.0,
        canonical_dpi: 300.0,
    });
    assert_eq!(
        blank_kept.count_black(),
        binary.count_black(),
        "blank_speck branch must not erase an unproved mark in the fold corridor"
    );
}
