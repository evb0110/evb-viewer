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

#[test]
fn drifting_rail_ends_before_the_joined_digit() {
    let ink = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (11..19).contains(&x)
            && (578..590).contains(&y)
            && !((13..17).contains(&x) && (580..588).contains(&y))
    });
    let mut gray = GrayImage::new(800, 600, 255);
    let mut source = ink.clone();
    for y in 0..600 {
        for x in 0..19 {
            if y < 580 && (y / 150..y / 150 + 8).contains(&x) {
                source.set(x, y, true);
                gray.set(x, y, 120);
            } else if ink.get(x, y) {
                gray.set(x, y, 20);
            }
        }
    }
    let (clean, removed) =
        suppress_scanner_edge_bands(&source, &gray, &BinaryImage::new(800, 600), None, 150.);
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
    let calibration = PageCalibration {
        effective_dpi: 150.,
        stroke_width_px: 3.,
        x_height_px: 12.,
        valid: true,
        config: CalibrationConfig::default(),
    };
    paper_cleanup::whiten_unmarked_paper(&mut gray, None, calibration, 150.);
    assert_authored_pixels(&ink, |x, y| gray.get(x, y) == 20);
    for y in 0..580 {
        for x in y / 150..y / 150 + 8 {
            assert!(removed.get(x, y) && !clean.get(x, y));
            assert_eq!(gray.get(x, y), 255);
        }
    }
}

#[test]
fn noisy_strip_keeps_dark_ink_and_leaves_an_unproven_row_alone() {
    let ink = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (9..18).contains(&x) && (300..302).contains(&y)
    });
    let mut source = ink.clone();
    let mut gray = GrayImage::new(800, 600, 255);
    for y in 0..600 {
        let width = if y == 250 { 3 } else { 9 + y % 5 };
        for x in 0..width {
            source.set(x, y, true);
            gray.set(x, y, [90, 100, 110, 120, 130][(x + y) % 5]);
        }
        for x in 9..18 {
            if ink.get(x, y) {
                gray.set(x, y, 20);
            }
        }
    }
    let (clean, removed) =
        suppress_scanner_edge_bands(&source, &gray, &BinaryImage::new(800, 600), None, 150.);
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
    assert!((0..3).all(|x| clean.get(x, 250)));
    assert!((0..600).filter(|&y| y != 250).all(|y| removed.get(0, y)));
}

#[test]
fn full_height_shadow_does_not_take_a_joined_line_with_it() {
    let line = BinaryImage::from_fn_parallel(800, 600, |x, y| {
        (10..650).contains(&x) && (300..302).contains(&y)
    });
    let mut source = line.clone();
    let mut gray = GrayImage::new(800, 600, 255);
    for y in 20..580 {
        for x in 0..10 {
            source.set(x, y, true);
            gray.set(x, y, 120);
        }
    }
    for y in 300..302 {
        gray.row_mut(y)[10..650].fill(20);
    }
    let (clean, removed) =
        suppress_scanner_edge_bands(&source, &gray, &BinaryImage::new(800, 600), None, 150.);
    assert_authored_pixels(&line, |x, y| clean.get(x, y) && !removed.get(x, y));
    assert!((20..580).all(|y| removed.get(5, y)));
}

#[test]
fn pinholes_borrow_only_the_shared_rail_and_never_relay_support() {
    let mut gray = GrayImage::new(800, 600, 255);
    let mut source = BinaryImage::new(800, 600);
    for y in 0..600 {
        let broken = matches!(y, 100 | 200..=201 | 300..=303);
        let width = if y == 100 { 18 } else { 12 };
        for x in 0..width {
            if !broken || x != 4 {
                source.set(x, y, true);
                gray.set(x, y, if broken && x == 8 { 20 } else { 120 });
            }
        }
    }
    let (clean, removed) =
        suppress_scanner_edge_bands(&source, &gray, &BinaryImage::new(800, 600), None, 150.);
    for y in [100, 200, 201] {
        assert!(removed.get(3, y) && removed.get(11, y));
        assert!(!removed.get(4, y) && clean.get(8, y));
    }
    assert!((12..18).all(|x| clean.get(x, 100)));
    assert!((300..=303).all(|y| clean.get(3, y) && clean.get(11, y)));
}

fn inset_rule(lean: bool) {
    for scale in [1, 2, 4] {
        let (w, h) = (800 * scale, 600 * scale);
        let ink = BinaryImage::from_fn_parallel(w, h, |x, y| {
            let y = y / scale;
            let left = 30 + if lean { y.saturating_sub(50) / 100 } else { 0 };
            (50..550).contains(&y) && (left..left + 4).contains(&(x / scale))
        });
        let (clean, removed) = suppress_scanner_edge_bands(
            &ink,
            &GrayImage::new(w, h, 20),
            &BinaryImage::new(w, h),
            None,
            150. * scale as f64,
        );
        assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
    }
}
#[test]
fn straight_inset_rule_survives_at_all_resolutions() {
    inset_rule(false);
}
#[test]
fn slanted_inset_rule_survives_at_all_resolutions() {
    inset_rule(true);
}

fn claimed_stripe(w: usize, picture: bool) {
    let h = 600;
    let (width, height) = if picture { (10, 350) } else { (4, 70) };
    let ink =
        BinaryImage::from_fn_parallel(w, h, |x, y| x < width && (100..100 + height).contains(&y));
    let claim =
        BinaryImage::from_fn_parallel(w, h, |x, y| ink.get(x, y) && y >= 100 + height * 2 / 3);
    let empty = BinaryImage::new(w, h);
    let (clean, removed) = suppress_scanner_edge_bands(
        &ink,
        &GrayImage::new(w, h, 140),
        if picture { &claim } else { &empty },
        (!picture).then_some(&claim),
        150.,
    );
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
}

#[test]
fn picture_owns_the_rest_of_its_band() {
    claimed_stripe(800, true);
}

#[test]
fn text_owns_a_short_pale_stripe() {
    claimed_stripe(800, false);
}

#[test]
fn text_owns_a_pale_heading_on_a_narrow_page() {
    let ink = BinaryImage::from_fn_parallel(120, 600, |x, y| (10..110).contains(&x) && y < 10);
    let text = BinaryImage::from_fn_parallel(120, 600, |x, y| ink.get(x, y) && x < 45);
    let (clean, removed) = suppress_scanner_edge_bands(
        &ink,
        &GrayImage::new(120, 600, 140),
        &BinaryImage::new(120, 600),
        Some(&text),
        150.,
    );
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
}

#[test]
fn black_rail_pieces_share_coverage_but_not_pixels() {
    let ink = BinaryImage::from_fn_parallel(800, 600, |x, y| x < 8 && !(230..370).contains(&y));
    let (clean, removed) = suppress_scanner_edge_bands(
        &ink,
        &GrayImage::new(800, 600, 0),
        &BinaryImage::new(800, 600),
        None,
        150.,
    );
    assert_eq!(clean.count_black(), 0);
    assert_eq!(removed.count_black(), 460 * 8);
}

fn panel_control(dark: bool, bed: bool) {
    for s in [1, 2, 4] {
        for w in [1240 * s, 800 * s] {
            let h = 1754 * s;
            let mask = BinaryImage::from_fn_parallel(w, h, |x, y| {
                if dark {
                    (47 * s..220 * s).contains(&x) && (50 * s..1700 * s).contains(&y)
                } else if bed {
                    x < 90 * s || y < 50 * s
                } else {
                    x < 480 * s || (x < 700 * s && y < 50 * s)
                }
            });
            let (clean, removed) = suppress_scanner_edge_bands(
                &mask,
                &GrayImage::new(w, h, if dark { 20 } else { 140 }),
                &BinaryImage::new(w, h),
                None,
                150. * s as f64,
            );
            if bed {
                assert_eq!(clean.count_black(), 0);
            } else {
                assert_authored_pixels(&mask, |x, y| clean.get(x, y) && !removed.get(x, y));
            }
        }
    }
}
#[test]
fn broad_inset_dark_panel_survives() {
    panel_control(true, false);
}
#[test]
fn printed_pale_l_survives() {
    panel_control(false, false);
}
#[test]
fn physical_pale_bed_is_cleaned() {
    panel_control(false, true);
}

#[test]
fn dark_width_and_absolute_depth_are_independent_limits() {
    for (tone, right) in [(20, 147), (140, 220)] {
        let ink = BinaryImage::from_fn_parallel(1240, 1754, |x, y| {
            (47..right).contains(&x) && (50..1700).contains(&y)
        });
        let (clean, removed) = suppress_scanner_edge_bands(
            &ink,
            &GrayImage::new(1240, 1754, tone),
            &BinaryImage::new(1240, 1754),
            None,
            150.,
        );
        assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
    }
}

fn full_width_heading(scale: usize, rotated: bool) {
    let (w, h) = if rotated { (1754, 1240) } else { (1240, 1754) };
    let (w, h) = (w * scale, h * scale);
    let ink = BinaryImage::from_fn_parallel(w, h, |x, y| {
        let (x, y) = if rotated { (y, w - 1 - x) } else { (x, y) };
        x < 480 * scale || y < 90 * scale
    });
    let (clean, removed) = suppress_scanner_edge_bands(
        &ink,
        &GrayImage::new(w, h, 140),
        &BinaryImage::new(w, h),
        None,
        150. * scale as f64,
    );
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
}

#[test]
fn printed_full_width_heading_survives() {
    full_width_heading(1, false);
    full_width_heading(4, false);
}

#[test]
fn rotated_full_width_heading_survives_at_600_dpi() {
    full_width_heading(4, true);
    full_width_heading(1, true);
}

#[test]
fn nested_frames_cannot_starve_the_opposite_rail() {
    let (w, h) = (1240, 1754);
    let frames = BinaryImage::from_fn_parallel(w, h, |x, y| {
        [
            (20, 0, 1200, 1500),
            (25, 5, 1190, 1490),
            (30, 10, 1180, 650),
        ]
        .into_iter()
        .any(|(l, t, width, height)| {
            (l..l + width).contains(&x)
                && (t..t + height).contains(&y)
                && (x == l || x + 1 == l + width || y == t || y + 1 == t + height)
        })
    });
    let source = BinaryImage::from_fn_parallel(w, h, |x, y| frames.get(x, y) || y >= h - 20);
    let (clean, removed) = suppress_scanner_edge_bands(
        &source,
        &GrayImage::new(w, h, 20),
        &BinaryImage::new(w, h),
        None,
        150.,
    );
    assert_authored_pixels(&frames, |x, y| clean.get(x, y) && !removed.get(x, y));
    assert_eq!(removed.count_black(), w * 20);
}

fn border_with_printed_panel(scale: usize, rotated: bool) {
    let (w, h) = if rotated { (1800, 1000) } else { (1000, 1800) };
    let (w, h) = (w * scale, h * scale);
    let ink = BinaryImage::from_fn_parallel(w, h, |x, y| {
        let (x, y) = if rotated { (y, w - 1 - x) } else { (x, y) };
        let (x, y) = (x / scale, y / scale);
        (400..1400).contains(&y) && (x < 30 || (x < 430 && (750..1050).contains(&y)))
    });
    let (clean, removed) = suppress_scanner_edge_bands(
        &ink,
        &GrayImage::new(w, h, 140),
        &BinaryImage::new(w, h),
        None,
        150. * scale as f64,
    );
    assert_authored_pixels(&ink, |x, y| clean.get(x, y) && !removed.get(x, y));
}

#[test]
fn tall_border_keeps_its_printed_panel() {
    border_with_printed_panel(1, false);
    border_with_printed_panel(4, false);
}

#[test]
fn rotated_tall_border_keeps_its_printed_panel() {
    border_with_printed_panel(4, true);
    border_with_printed_panel(1, true);
}
