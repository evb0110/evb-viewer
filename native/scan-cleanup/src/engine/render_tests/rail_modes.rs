use super::{authored::assert_authored_pixels, *};

fn ornament() -> BinaryImage {
    BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (8..16).contains(&x)
            && (300..312).contains(&y)
            && !((10..14).contains(&x) && (302..310).contains(&y))
    })
}

#[test]
fn grayscale_keeps_ink_joined_to_strip() {
    let ink = ornament();
    let mut gray = GrayImage::new(800, 600, 255);
    for y in 0..600 {
        gray.row_mut(y)[..8].fill(120);
        for x in 8..16 {
            if ink.get(x, y) {
                gray.set(x, y, 20);
            }
        }
    }
    let calibration = PageCalibration {
        effective_dpi: 150.,
        stroke_width_px: 3.,
        x_height_px: 12.,
        valid: true,
        config: CalibrationConfig::default(),
    };
    paper_cleanup::whiten_unmarked_paper(&mut gray, None, calibration, 150.);
    assert_authored_pixels(&ink, |x, y| gray.get(x, y) == 20);
    assert!((0..600).all(|y| gray.row(y)[..8].iter().all(|&p| p == 255)));
}

#[test]
fn grayscale_keeps_manual_content() {
    let mut gray = GrayImage::new(400, 600, 255);
    for y in (100..500).step_by(24) {
        for x in (80..300).step_by(16) {
            for row in y..y + 12 {
                gray.row_mut(row)[x..x + 4].fill(30);
            }
        }
    }
    gray.set(55, 280, 40);
    let options = CleanupOptions {
        dpi: 150.,
        output_mode: OutputMode::Grayscale,
        layout: crate::LayoutMode::Single,
        match_page_size: false,
        manual_skew_degrees: Some(0.),
        normalize_illumination: false,
        margins_mm: None,
        margins_pixels: Some([0.; 4]),
        manual_content_boxes: crate::ManualContentBoxes {
            full: Some(crate::NormalizedRect {
                x: 0.,
                y: 0.,
                width: 1.,
                height: 1.,
                rotation: OrthogonalRotation::None,
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let out = clean_page(&gray, &options, 0).unwrap();
    assert_eq!(out.outputs[0].image.to_gray().get(55, 280), 40);
}

fn mixed_shadow(dense: bool) {
    let ink = ornament();
    let mut gray = GrayImage::new(800, 600, 255);
    let mut stencil = ink.clone();
    let mut picture = BinaryImage::new(800, 600);
    for y in 0..600 {
        for x in 0..16 {
            if dense && (100..240).contains(&y) && x == 8 {
                stencil.set(x, y, true);
            }
            if x < 8 && (dense || (100..450).contains(&y)) {
                stencil.set(x, y, true);
                gray.set(x, y, 150);
            } else if stencil.get(x, y) {
                gray.set(x, y, 20);
            }
        }
    }
    picture.set(4, 200, true);
    let (clean, removed) = suppress_scanner_edge_bands(&stencil, &gray, &picture, None, 150.);
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
    let (composite, _, layers) = compose_mixed(
        &gray,
        None,
        None,
        &clean,
        &picture,
        None,
        Some(&removed),
        None,
        None,
        150.,
        false,
        false,
        true,
        true,
    );
    let foreground = layers.unwrap().foreground_mask;
    assert_authored_pixels(&ink, |x, y| {
        foreground.get(x, y) && composite.get(x, y) < 200
    });
    assert_eq!(composite.get(3, 180), 255);
    assert!(clean.get(4, 200) && !removed.get(4, 200));
    assert!(removed.get(3, 180) && !clean.get(3, 180));
    if dense {
        assert!((100..240).all(|y| clean.get(8, y) && !removed.get(8, y)));
    }
}

#[test]
fn mixed_keeps_ink_on_shadow() {
    mixed_shadow(false);
}
#[test]
fn mixed_keeps_ink_on_dense_band() {
    mixed_shadow(true);
}

#[test]
fn mixed_boundary_zone_does_not_authorize_whitening_inset_ink() {
    // Entirely inside the old 32 mm shadow zone but clear of the scanner.
    let ink = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (110..128).contains(&x) && (160..280).contains(&y)
    });
    let gray = GrayImage::new(800, 600, 150);
    let (clean, removed) =
        suppress_scanner_edge_bands(&ink, &gray, &BinaryImage::new(800, 600), None, 150.);
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
}

#[test]
fn mixed_keeps_parallel_rule_joined_by_a_bridge() {
    let rule = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (32..40).contains(&x) && (100..450).contains(&y)
    });
    let stencil = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        rule.get(x, y) || (x < 8 && (100..450).contains(&y)) || (y == 300 && x < 32)
    });
    let gray = GrayImage::new(800, 600, 150);
    let (clean, removed) =
        suppress_scanner_edge_bands(&stencil, &gray, &BinaryImage::new(800, 600), None, 150.);
    assert_authored_pixels(&rule, |x, y| clean.get(x, y) && !removed.get(x, y));
    assert!(removed.get(5, 300));
}
