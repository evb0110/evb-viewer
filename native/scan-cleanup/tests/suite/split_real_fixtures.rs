use evb_scan_cleanup::{
    engine::analyze::analyze_page,
    io::png::decode_image,
    split::{detect_split, FoldBand, LayoutClassification},
    CleanupOptions, LayoutMode,
};
use scan_primitives::GrayImage;
use std::{fs, path::Path};

fn measured_fold_edges(gray: &GrayImage, cutter_x: f64) -> (f64, f64) {
    let result = detect_split(gray, 150.0, LayoutMode::Auto, Some(cutter_x));
    assert_eq!(result.classification, LayoutClassification::TwoPageSpread);
    match result.diagnostics.fold_band {
        FoldBand::Measured {
            left_x_px,
            right_x_px,
        } => (left_x_px, right_x_px),
        other => panic!("expected a measured fold band, got {other:?}"),
    }
}

#[test]
fn carried_cutter_finds_a_distant_same_side_fold_shadow() {
    let mut page = GrayImage::new(2_200, 900, 255);
    for y in 0..page.height() {
        for x in 0..900 {
            page.set(x, y, 174);
        }
    }
    for y in (28..page.height() - 28).step_by(18) {
        for x in 1_240..2_100 {
            page.set(x, y, 20);
            page.set(x, y + 1, 20);
        }
    }
    for y in 45..855 {
        for x in 1_120..1_172 {
            page.set(x, y, 231);
        }
        for x in 1_130..1_150 {
            page.set(x, y, 184);
        }
    }

    let (left, right) = measured_fold_edges(&page, 1_003.0);
    assert_eq!(left, 1_003.0, "only the right leaf owns this shadow");
    assert!(
        (1_172.0..1_240.0).contains(&right),
        "offset shadow survived at {left}..{right}"
    );
}

#[test]
fn carried_cutter_preserves_a_legacy_one_column_fold_band() {
    let mut page = GrayImage::new(1_000, 600, 245);
    for y in 0..page.height() {
        page.set(500, y, 185);
    }

    assert_eq!(measured_fold_edges(&page, 500.0), (500.0, 501.0));
}

/// The left and right edge of both leaves' content on a public scan.
fn content_edges(scan: &GrayImage) -> [(f64, f64); 2] {
    let options = CleanupOptions {
        dpi: 113.6,
        crop_content: true,
        ..CleanupOptions::default()
    };
    let page = analyze_page(scan, &options).unwrap();
    assert_eq!(page.outputs.len(), 2);
    [0, 1].map(|leaf| {
        let output = &page.outputs[leaf];
        let content = output.content_box.expect("the leaf has text");
        let left = output.source_region.x + content.x;
        (left, left + content.width)
    })
}

#[test]
fn marks_beside_a_leaf_stay_out_of_its_content_box() {
    use evb_scan_cleanup::{engine::render::clean_page, OutputMode};
    let scan = |file: &str| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
        decode_image(&fs::read(root.join(file)).unwrap(), 10_000_000, 3_000)
            .unwrap()
            .gray
    };
    // Broken lines of the sheet's edge stand between the scan's border and
    // the text: left at x 14 and right at x 1114 on the first scan, right up
    // to x 1143 on the second.
    let first = scan("spread-bilevel-edge-03.png");
    let [left, right] = content_edges(&first);
    assert!((95.0..=112.0).contains(&left.0), "first scan: {left:?}");
    assert!(
        (1_020.0..=1_045.0).contains(&right.1),
        "first scan: {right:?}"
    );

    // The scanner bed joins the side rail below the tilted left page.
    let options = CleanupOptions {
        dpi: 113.6,
        output_mode: OutputMode::Auto,
        match_page_size: false,
        ..Default::default()
    };
    let cleaned = clean_page(&first, &options, 0).unwrap();
    let leaf = &cleaned.outputs[0].metadata;
    assert!(leaf.crop_rect.bottom() < 780.0, "{:?}", leaf.crop_rect);
    assert!((leaf.detected_skew_degrees + 0.8).abs() < 0.2);

    let [_, right] = content_edges(&scan("spread-bilevel-edge-05.png"));
    assert!(
        (1_015.0..=1_040.0).contains(&right.1),
        "second scan: {right:?}"
    );
}

#[test]
fn a_moved_divider_does_not_extend_a_short_leaf_to_the_opposite_pages_last_line() {
    use evb_scan_cleanup::{
        engine::render::clean_page, NormalizedSplit, OrthogonalRotation, OutputMode,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
    for (file, dpi, cut, height) in [
        ("spread-grammar-02.png", 107.62331838565024, 601.0, 1080),
        ("spread-grammar-02.png", 107.62331838565024, 649.0, 1080),
        ("spread-bilevel-edge-04.png", 113.6, 583.5, 2596),
    ] {
        let scan = decode_image(&fs::read(root.join(file)).unwrap(), 10_000_000, 3000).unwrap();
        let options = CleanupOptions {
            dpi,
            layout: LayoutMode::Auto,
            output_mode: OutputMode::Bw,
            crop_content: true,
            match_page_size: false,
            margins_mm: None,
            margins_pixels: Some([0.; 4]),
            manual_split_x: Some(NormalizedSplit {
                x: cut / scan.gray.width() as f64,
                rotation: OrthogonalRotation::None,
            }),
            ..Default::default()
        };
        let page = clean_page(&scan.gray, &options, 0).unwrap();
        let left = &page.outputs[0].image;
        assert_eq!(left.height(), height, "{file} at {cut}");
        if cut == 601.0 {
            assert_eq!(left.width(), 1820);
            assert_eq!(
                left.to_gray().data().iter().filter(|&&v| v < 128).count(),
                308_808
            );
        }
    }
}

#[test]
fn a_divider_moved_through_letters_leaves_their_ends_on_the_page() {
    use evb_scan_cleanup::{engine::render::clean_page, NormalizedSplit, OrthogonalRotation};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
    for (file, dpi, cut) in [
        ("spread-bilevel-edge-02.png", 113.6, 636.0),
        ("spread-bilevel-edge-06.png", 113.6, 617.0),
    ] {
        let scan = decode_image(&fs::read(root.join(file)).unwrap(), 10_000_000, 3000).unwrap();
        let options = CleanupOptions {
            dpi,
            crop_content: true,
            match_page_size: false,
            margins_pixels: Some([0.; 4]),
            manual_split_x: Some(NormalizedSplit {
                x: cut / scan.gray.width() as f64,
                rotation: OrthogonalRotation::None,
            }),
            ..Default::default()
        };
        let page = clean_page(&scan.gray, &options, 0).unwrap();
        let crop = page.outputs[0].metadata.crop_rect;
        assert!(crop.right() >= cut - 1.0, "{file}: {crop:?}");
    }
}
