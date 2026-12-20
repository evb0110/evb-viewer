use super::*;

const WIDTH: usize = 1000;
const HEIGHT: usize = 600;

fn paint(binary: &mut BinaryImage, x0: usize, y0: usize, width: usize, height: usize) {
    for y in y0..y0 + height {
        for x in x0..x0 + width {
            binary.set(x, y, true);
        }
    }
}

/// Glyph-sized boxes of a contents column starting at `left`.
fn column(binary: &mut BinaryImage, left: usize, right: usize) {
    for row in 0..18 {
        let mut x = left;
        while x + 6 <= right {
            paint(binary, x, 40 + row * 28, 6, 11);
            x += 9;
        }
    }
}

fn support(binary: &BinaryImage, owned: Option<&BinaryImage>) -> ProtectedSupport {
    let faint = BinaryImage::new(binary.width(), binary.height());
    ProtectedSupport::measure(SupportInput {
        binary,
        faint: &faint,
        owned,
        dpi: 150.0,
        x_height_px: Some(11.0),
    })
}

fn local_corridor(cut: f64) -> (f64, f64) {
    let reach = LOCAL_REPAIR_REACH_FRACTION * WIDTH as f64;
    (
        (cut - reach).max(LOCAL_REPAIR_DOMAIN.0 * WIDTH as f64),
        (cut + reach).min(LOCAL_REPAIR_DOMAIN.1 * WIDTH as f64),
    )
}

#[test]
fn a_cut_through_the_starts_of_a_contents_column_moves_to_clean_paper() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    column(&mut binary, 100, 440);
    // The facing column begins at 540; the old cut ran through its starts.
    column(&mut binary, 540, 900);
    let support = support(&binary, None);
    let cut = support
        .certify(545.0, (545.0, 545.0), local_corridor(545.0), 545.0)
        .unwrap();
    assert_eq!(cut.certification, CutterCertification::Repaired);
    // Nearest certified column: the facing column's first glyph minus the
    // 1 mm repair clearance.
    assert!(cut.x < 540.0 - 5.0 && cut.x > 440.0 + 5.0, "cut {}", cut.x);
    assert_eq!(cut.x, 533.0);
}

#[test]
fn a_safe_cut_is_kept_and_an_unsafe_fold_strip_collapses() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    column(&mut binary, 100, 440);
    column(&mut binary, 560, 900);
    let support = support(&binary, None);
    let kept = support
        .certify(500.0, (480.0, 520.0), local_corridor(500.0), 500.0)
        .unwrap();
    assert_eq!(kept.certification, CutterCertification::Kept);
    assert_eq!(kept.x, 500.0);
    // A fold strip reaching into the facing column's starts.
    let collapsed = support
        .certify(500.0, (480.0, 565.0), local_corridor(500.0), 500.0)
        .unwrap();
    assert_eq!(collapsed.certification, CutterCertification::FoldCollapsed);
    assert_eq!(collapsed.x, 500.0);
}

#[test]
fn a_path_between_strokes_of_a_word_or_through_a_glyph_hole_is_blocked() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    // Two letters two pixels apart, and an 'o' with a hollow middle.
    paint(&mut binary, 494, 300, 5, 11);
    paint(&mut binary, 501, 300, 5, 11);
    for (x0, y0, w, h) in [
        (600, 300, 10, 2),
        (600, 309, 10, 2),
        (600, 300, 2, 11),
        (608, 300, 2, 11),
    ] {
        paint(&mut binary, x0, y0, w, h);
    }
    let support = support(&binary, None);
    assert!(!support.clean(499, 501));
    assert!(!support.clean(604, 605));
    assert!(support.clean(560, 580));
}

#[test]
fn a_bordered_plate_and_its_caption_stay_whole_on_one_leaf() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    column(&mut binary, 100, 440);
    // A plate with a dark left edge from 530 and a caption under it.
    paint(&mut binary, 530, 60, 4, 420);
    paint(&mut binary, 530, 60, 360, 4);
    paint(&mut binary, 530, 476, 360, 4);
    paint(&mut binary, 886, 60, 4, 420);
    for glyph in 0..6 {
        paint(&mut binary, 532 + glyph * 9, 500, 6, 11);
    }
    let support = support(&binary, None);
    let cut = support
        .certify(536.0, (530.0, 540.0), local_corridor(536.0), 536.0)
        .unwrap();
    assert_eq!(cut.certification, CutterCertification::Repaired);
    assert!(cut.x <= 530.0 - 6.0 && cut.x >= 440.0 + 6.0);
}

#[test]
fn a_borderless_graphic_cannot_supply_scanner_frame_support() {
    let mut binary = BinaryImage::new(1200, 900);
    column(&mut binary, 120, 548);
    column(&mut binary, 652, 1080);
    paint(&mut binary, 552, 30, 96, 500);
    let mut raw = GrayImage::new(1200, 900, 255);
    for y in 0..900 {
        for x in 0..1200 {
            if binary.get(x, y) {
                raw.set(x, y, 0);
            }
        }
    }
    let owned = scanner_frame_support(&raw, &binary, 150.0);
    assert!(!support(&binary, Some(&owned)).cut_clear(645.0));
}

#[test]
fn an_owned_rail_does_not_block_the_cut_it_runs_under() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    column(&mut binary, 100, 440);
    column(&mut binary, 560, 900);
    paint(&mut binary, 499, 0, 3, HEIGHT);
    let unowned = support(&binary, None);
    let repaired = unowned
        .certify(500.0, (500.0, 500.0), local_corridor(500.0), 500.0)
        .unwrap();
    assert_eq!(repaired.certification, CutterCertification::Repaired);
    let mut owned = BinaryImage::new(WIDTH, HEIGHT);
    paint(&mut owned, 498, 0, 5, HEIGHT);
    let kept = support(&binary, Some(&owned))
        .certify(500.0, (500.0, 500.0), local_corridor(500.0), 500.0)
        .unwrap();
    assert_eq!(kept.certification, CutterCertification::Kept);
}

#[test]
fn a_binding_band_does_not_make_a_detached_edge_speck_protected() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    column(&mut binary, 100, 440);
    paint(&mut binary, 434, 300, 6, 11);
    paint(&mut binary, 453, 0, 128, HEIGHT);
    paint(&mut binary, 450, HEIGHT - 1, 1, 1);
    let certify = |support: &ProtectedSupport| {
        support.certify(500.0, (500.0, 500.0), local_corridor(500.0), 500.0)
    };

    let measured = support(&binary, None);
    assert!(
        !measured.clean(453, 453),
        "the unowned band stays protected"
    );
    let cut = certify(&measured).expect("the paper corridor has the required clearance");
    assert_eq!(cut.x, 446.0);
    assert_eq!(cut.certification, CutterCertification::Repaired);

    // A corroborated speck leaves just six clear columns on either side.
    paint(&mut binary, 446, 320, 1, 1);
    assert!(
        certify(&support(&binary, None)).is_none(),
        "a tiny mark near an actual glyph still blocks the repair"
    );
}

#[test]
fn an_unowned_plate_border_in_the_measured_fold_blocks_the_cut() {
    let mut source = GrayImage::new(WIDTH, HEIGHT, 245);
    for y in 0..HEIGHT {
        for x in 480..520 {
            source.set(x, y, (150 + x.abs_diff(500) * 5).min(245) as u8);
        }
    }
    let protect = |source: &GrayImage| {
        let mut owned = BinaryImage::new(WIDTH, HEIGHT);
        own_tonal_fold(&mut owned, source, (480, 520), 150.0);
        let ink = scan_primitives::threshold::threshold_global(source, 180);
        support(&ink, Some(&owned))
    };
    assert!(protect(&source).clean(480, 520), "a bare shadow is owned");
    for y in 90..510 {
        for x in 498..501 {
            source.set(x, y, 30);
        }
    }
    let support = protect(&source);
    let cut = support
        .certify(499.0, (480.0, 520.0), local_corridor(499.0), 499.0)
        .unwrap();
    assert_eq!(cut.certification, CutterCertification::Repaired);
    assert!((cut.x - 499.0).abs() >= 7.0);
}

#[test]
fn a_thin_printed_rule_near_the_raster_edge_still_blocks_the_cut() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    paint(&mut binary, 400, 1, 200, 1);
    assert!(!support(&binary, None).clean(499, 501));
}

#[test]
fn content_filling_the_corridor_leaves_no_automatic_cut() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    // An authored spread-crossing picture.
    paint(&mut binary, 150, 100, 700, 400);
    let support = support(&binary, None);
    assert!(support
        .certify(500.0, (500.0, 500.0), local_corridor(500.0), 500.0)
        .is_none());
}

#[test]
fn ties_prefer_clearance_then_the_expectation_then_the_smaller_column() {
    let mut binary = BinaryImage::new(WIDTH, HEIGHT);
    // One glyph at the proposed cut with paper either side.
    paint(&mut binary, 495, 300, 11, 11);
    let support = support(&binary, None);
    let cut = support
        .certify(500.0, (500.0, 500.0), local_corridor(500.0), 500.0)
        .unwrap();
    // Columns 488 and 512 are equally near; equal clearance, equal distance
    // to the expectation, so the smaller column wins.
    assert_eq!(cut.x, 488.0);
    let leaning = support
        .certify(500.0, (500.0, 500.0), local_corridor(500.0), 520.0)
        .unwrap();
    assert_eq!(leaning.x, 512.0);
}

#[test]
fn padded_bilevel_bottom_bar_clears_gutter_and_scanner_frame_support_while_crossing_text_blocks() {
    let (w, h) = (1400usize, 1000usize);
    let mut raw = GrayImage::new(w, h, 255);
    let mut binary = BinaryImage::new(w, h);
    // Shifted padded bilevel bottom platen bar + right-edge vertical line.
    for y in 986..992 {
        for x in 50..1394 {
            raw.set(x, y, 0);
            binary.set(x, y, true);
        }
    }
    for y in 400..992 {
        for x in 1390..1394 {
            raw.set(x, y, 0);
            binary.set(x, y, true);
        }
    }
    // Two distinct page bodies on either side of the gutter (x = 700).
    for row in 0..14 {
        let y0 = 90 + row * 52;
        for x in 150..580 {
            for y in y0..y0 + 12 {
                raw.set(x, y, 0);
                binary.set(x, y, true);
            }
        }
        for x in 820..1260 {
            for y in y0..y0 + 12 {
                raw.set(x, y, 0);
                binary.set(x, y, true);
            }
        }
    }

    let gutter = GutterProfile::measure(&binary, 150.0);
    match gutter.probe(600.0, 800.0, 700.0) {
        GutterProbe::Cut {
            x,
            left_occupied,
            right_occupied,
            ..
        } => {
            assert!((x - 700.0).abs() <= 20.0, "unexpected cut x={x}");
            assert!(left_occupied && right_occupied);
        }
        _ => panic!("padded bilevel bottom platen bar should not block a clean spread gutter"),
    }

    let frame = scanner_frame_support(&raw, &binary, 150.0);
    assert!(
        frame.get(700, 988),
        "scanner_frame_support must own the padded bilevel bottom bar across the cut"
    );
    let support = ProtectedSupport::measure(SupportInput {
        binary: &binary,
        faint: &binary,
        owned: Some(&frame),
        dpi: 150.0,
        x_height_px: Some(12.0),
    });
    assert!(
        support.cut_clear(700.0),
        "cut must certify once padded bilevel bottom bar is owned"
    );

    // Adding real crossing text across the gutter must still block the cut.
    for x in 560..840 {
        for y in 400..414 {
            raw.set(x, y, 0);
            binary.set(x, y, true);
        }
    }
    let blocked_frame = scanner_frame_support(&raw, &binary, 150.0);
    let blocked_support = ProtectedSupport::measure(SupportInput {
        binary: &binary,
        faint: &binary,
        owned: Some(&blocked_frame),
        dpi: 150.0,
        x_height_px: Some(12.0),
    });
    assert!(
        !blocked_support.cut_clear(700.0),
        "real content crossing the gutter must remain protected"
    );
}
