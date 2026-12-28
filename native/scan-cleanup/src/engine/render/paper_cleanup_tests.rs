use super::*;
use crate::calibration::CalibrationConfig;

fn calibration() -> PageCalibration {
    PageCalibration {
        effective_dpi: 150.0,
        stroke_width_px: 3.0,
        x_height_px: 12.0,
        valid: true,
        config: CalibrationConfig::default(),
    }
}

fn fill(image: &mut GrayImage, x: std::ops::Range<usize>, y: std::ops::Range<usize>, value: u8) {
    for row in y {
        for column in x.clone() {
            image.set(column, row, value);
        }
    }
}

#[test]
fn whitens_binding_shadows_without_losing_faint_strokes() {
    let mut page = GrayImage::new(120, 220, 255);
    for top in [20, 80, 140] {
        for y in top..top + 50 {
            let depth = (y - top).min(top + 49 - y).min(12);
            for x in 0..16 {
                let shade = (35 * (16 - x) * depth / (16 * 12)) as u8;
                page.set(x, y, 255 - shade);
            }
        }
    }
    fill(&mut page, 60..90, 100..102, 220);
    fill(&mut page, 80..88, 40..56, 40);
    fill(&mut page, 5..7, 190..192, 220);
    fill(&mut page, 11..13, 202..204, 220);
    for (left, top) in [(40, 200), (46, 205), (52, 210)] {
        fill(&mut page, left..left + 2, top..top + 2, 220);
    }

    whiten_unmarked_paper(&mut page, None, calibration(), 150.0);

    for y in 0..220 {
        for x in 0..16 {
            assert_eq!(page.get(x, y), 255, "binding shadow stayed at ({x}, {y})");
        }
    }
    for y in 100..102 {
        for x in 60..90 {
            assert_eq!(page.get(x, y), 220, "faint stroke lost its tone");
        }
    }
    for y in 40..56 {
        for x in 80..88 {
            assert_eq!(page.get(x, y), 40, "glyph lost its tone");
        }
    }
    for (left, top) in [(40, 200), (46, 205), (52, 210)] {
        for y in top..top + 2 {
            for x in left..left + 2 {
                assert_eq!(page.get(x, y), 220, "substantial speck group lost its tone");
            }
        }
    }
}

#[test]
fn keeps_a_blurred_faint_stroke_and_its_tone() {
    let mut page = GrayImage::new(400, 400, 255);
    for y in 40..360 {
        for x in 150..250 {
            let distance = x as f64 - 200.0;
            let shade = (35.0 * (-distance * distance / 32.0).exp()).round() as u8;
            page.set(x, y, 255 - shade);
        }
    }
    let original = page.clone();

    whiten_unmarked_paper(&mut page, None, calibration(), 150.0);

    for y in 40..360 {
        for x in 191..210 {
            assert_eq!(
                page.get(x, y),
                original.get(x, y),
                "blurred ink lost at ({x}, {y})"
            );
        }
    }
    assert_eq!(page.get(200, 200), 220, "the faint core was whitened");
    assert_eq!(page.get(100, 200), 255, "paper away from the stroke stayed");
}

#[test]
fn keeps_a_faint_stroke_with_smoothly_blurred_ends() {
    let mut page = GrayImage::new(400, 400, 255);
    for y in 0..400 {
        for x in 150..250 {
            let across = x as f64 - 200.0;
            let end = (60.0 - y as f64).max(y as f64 - 340.0).max(0.0);
            let shade = (35.0 * (-(across * across + end * end) / 32.0).exp()).round() as u8;
            page.set(x, y, 255 - shade);
        }
    }
    let original = page.clone();

    whiten_unmarked_paper(&mut page, None, calibration(), 150.0);

    for y in 60..341 {
        for x in 191..210 {
            assert_eq!(
                page.get(x, y),
                original.get(x, y),
                "soft ink lost at ({x}, {y})"
            );
        }
    }
    assert_eq!(page.get(100, 200), 255, "paper away from the stroke stayed");
}

#[test]
fn whitens_a_broad_binding_gradient_beside_heading_sized_text() {
    let mut page = GrayImage::new(240, 220, 255);
    for top in [20, 80, 140] {
        for y in top..top + 50 {
            let depth = (y - top).min(top + 49 - y).min(12) as f64 / 12.0;
            for x in 0..100 {
                let distance = x as f64 - 40.0;
                let shade = (35.0 * depth * (-distance * distance / 512.0).exp()).round() as u8;
                page.set(x, y, 255 - shade);
            }
        }
    }
    let heading = PageCalibration {
        x_height_px: 33.0,
        ..calibration()
    };

    whiten_unmarked_paper(&mut page, None, heading, 150.0);

    assert!(
        page.data().iter().all(|&value| value == 255),
        "broad binding shading stayed"
    );
}

#[test]
fn an_isolated_dust_speck_does_not_preserve_a_broad_paper_cloud() {
    let mut page = GrayImage::new(400, 400, 255);
    for y in 0..400 {
        for x in 0..400 {
            let distance = (x as f64 - 200.0).hypot(y as f64 - 200.0);
            let shade = (35.0 * (-distance * distance / 3200.0).exp()).round() as u8;
            page.set(x, y, 255 - shade);
        }
    }
    page.set(200, 200, 60);

    whiten_unmarked_paper(&mut page, None, calibration(), 150.0);

    assert!(
        page.data().iter().all(|&value| value == 255),
        "dust admitted the surrounding paper cloud"
    );
}

#[test]
fn keeps_every_pixel_of_a_filled_faint_rule() {
    for thickness in [22, 48] {
        let mut page = GrayImage::new(400, 400, 255);
        fill(&mut page, 60..340, 100..100 + thickness, 220);

        whiten_unmarked_paper(&mut page, None, calibration(), 150.0);

        for y in 100..100 + thickness {
            for x in 60..340 {
                assert_eq!(page.get(x, y), 220, "filled ink lost at ({x}, {y})");
            }
        }
        assert_eq!(page.get(200, 150), 255, "paper away from the rule stayed");
    }
}

#[test]
fn whitens_a_full_height_scanner_strip_on_the_raster_edge() {
    let mut page = GrayImage::new(1000, 1000, 250);
    // A scanner strip many strokes wide down the right edge, whose shading the
    // picture owner also covers, and a glyph block inside the leaf that must stay.
    fill(&mut page, 986..1000, 5..995, 120);
    fill(&mut page, 300..310, 300..340, 30);
    let mut picture = BinaryImage::new(1000, 1000);
    for y in 5..995 {
        for x in 986..1000 {
            picture.set(x, y, true);
        }
    }

    whiten_unmarked_paper(&mut page, Some(&picture), calibration(), 150.0);

    for y in 0..1000 {
        for x in 986..1000 {
            assert_eq!(page.get(x, y), 255, "scanner strip stayed at ({x}, {y})");
        }
    }
    for y in 300..340 {
        for x in 300..310 {
            assert_eq!(page.get(x, y), 30, "glyph lost its tone at ({x}, {y})");
        }
    }
}

#[test]
fn keeps_an_authored_frame_rule_and_picture_pixels_short_of_the_full_height() {
    let mut page = GrayImage::new(400, 400, 255);
    // A frame rule more than two strokes wide beside the left edge, and a picture
    // owner's dark edge band. Both stop short of the page's height: neither is a
    // scanner strip.
    fill(&mut page, 10..18, 50..350, 80);
    fill(&mut page, 0..8, 100..300, 60);
    let mut picture = BinaryImage::new(400, 400);
    for y in 100..300 {
        for x in 0..8 {
            picture.set(x, y, true);
        }
    }
    let original = page.clone();

    whiten_unmarked_paper(&mut page, Some(&picture), calibration(), 150.0);

    for y in 50..350 {
        for x in 10..18 {
            assert_eq!(
                page.get(x, y),
                original.get(x, y),
                "frame rule lost at ({x}, {y})"
            );
        }
    }
    for y in 100..300 {
        for x in 0..8 {
            assert_eq!(
                page.get(x, y),
                original.get(x, y),
                "picture pixel changed at ({x}, {y})"
            );
        }
    }
}

#[test]
fn keeps_a_frame_beside_a_full_height_scanner_strip() {
    let mut page = GrayImage::new(400, 400, 255);
    fill(&mut page, 10..18, 50..350, 80);
    fill(&mut page, 0..8, 0..400, 120);
    whiten_unmarked_paper(&mut page, None, calibration(), 150.0);
    for y in 0..400 {
        for x in 0..8 {
            assert_eq!(page.get(x, y), 255, "strip at ({x}, {y})");
        }
    }
    for y in 50..350 {
        for x in 10..18 {
            assert_eq!(page.get(x, y), 80, "frame at ({x}, {y})");
        }
    }
}

#[test]
fn whitens_paper_away_from_marks_and_keeps_every_mark_pixel() {
    let mut page = GrayImage::new(400, 400, 238);
    // A soft paper cloud far from any mark.
    for y in 250..330 {
        for x in 250..330 {
            let distance = ((x as f64 - 290.0).hypot(y as f64 - 290.0) / 40.0).min(1.0);
            page.set(x, y, (222.0 + 16.0 * distance) as u8);
        }
    }
    // A line of glyphs, a faint pencil stroke beside it, a lone glyph-sized
    // page number and an isolated dust speck.
    for glyph in 0..8 {
        fill(&mut page, 40 + glyph * 14..48 + glyph * 14, 40..56, 30);
    }
    fill(&mut page, 40..120, 70..72, 208);
    fill(&mut page, 190..196, 370..384, 40);
    fill(&mut page, 340..342, 120..122, 60);
    // A solid bar far wider than the paper neighbourhood, and a thin rule
    // along the raster edge, as a table border cut by the scan leaves.
    fill(&mut page, 200..380, 20..90, 20);
    fill(&mut page, 0..2, 10..390, 40);
    // A picture owner with its own tone.
    let mut picture = BinaryImage::new(400, 400);
    for y in 150..220 {
        for x in 40..140 {
            picture.set(x, y, true);
            page.set(x, y, 180);
        }
    }
    let original = page.clone();

    whiten_unmarked_paper(&mut page, Some(&picture), calibration(), 150.0);

    for y in 0..400 {
        for x in 0..400 {
            let before = original.get(x, y);
            let after = page.get(x, y);
            if before <= 208 {
                if (340..342).contains(&x) && (120..122).contains(&y) {
                    assert_eq!(after, 255, "the isolated speck stayed");
                } else {
                    assert_eq!(after, before, "mark or picture pixel ({x}, {y}) changed");
                }
            }
        }
    }
    assert_eq!(page.get(290, 290), 255, "the paper cloud stayed");
    assert_eq!(page.get(300, 140), 255, "plain paper was not whitened");
}

#[test]
fn a_row_wide_owned_band_takes_the_paper_above_and_below_it() {
    // A scanner bar across the whole sheet, owned by a tail zone, on paper
    // that shades from 230 above it to 240 below it.
    let mut page = GrayImage::new(60, 40, 230);
    fill(&mut page, 0..60, 34..40, 240);
    fill(&mut page, 0..60, 30..34, 10);
    let mut owned = BinaryImage::new(60, 40);
    for y in 29..35 {
        for x in 0..60 {
            owned.set(x, y, true);
        }
    }
    paint_owned_as_paper(&mut page, None, &owned);
    for x in [0, 30, 59] {
        for y in 29..35 {
            let value = page.get(x, y);
            assert!(
                (230..=240).contains(&value),
                "owned pixel ({x}, {y}) kept {value}"
            );
        }
        assert!(
            page.get(x, 29) <= page.get(x, 34),
            "paper tone runs top to bottom"
        );
    }
    // Unowned paper and marks elsewhere are untouched.
    assert_eq!(page.get(10, 10), 230);
    assert_eq!(page.get(10, 38), 240);
}

#[test]
fn dot_paper_keeps_printed_grid_but_whitens_dust() {
    let mut page = GrayImage::new(360, 420, 238);
    for y in (40..340).step_by(30) {
        for x in (40..280).step_by(30) {
            fill(&mut page, x..x + 2, y..y + 2, 190);
        }
    }
    fill(&mut page, 330..332, 350..352, 190);
    fill(&mut page, 263..265, 310..312, 190);
    fill(&mut page, 40..280, 380..382, 190);
    whiten_unmarked_paper(&mut page, None, calibration(), 150.);
    for y in (40..340).step_by(30) {
        for x in (40..280).step_by(30) {
            for py in y..y + 2 {
                for px in x..x + 2 {
                    assert_eq!(page.get(px, py), 190, "dot ({px},{py}) lost");
                }
            }
        }
    }
    assert_eq!(page.get(330, 350), 255);
    assert_eq!(page.get(331, 351), 255);
    assert_eq!(page.get(263, 310), 255);
    assert_eq!(page.get(264, 311), 255);
    assert_eq!(page.get(15, 15), 255);
    for x in 40..280 {
        assert_eq!(page.get(x, 380), 190);
    }
}

#[test]
fn dot_paper_grid_accepts_minor_jitter_without_retaining_unrelated_dust() {
    let mut page = GrayImage::new(640, 600, 238);
    let mut grid = Vec::new();
    for row in 0..3 {
        for col in 0..3 {
            grid.push((99 + 30 * col + (row % 2) * 2, 99 + 31 * row + (col % 2) * 2));
        }
    }
    let dirt = [
        (400, 100),
        (430, 100),
        (400, 130),
        (430, 130),
        (410, 320),
        (380, 320),
        (440, 320),
        (410, 290),
        (410, 350),
        (100, 500),
        (130, 500),
        (160, 500),
        (190, 500),
        (220, 500),
        (545, 530),
    ];
    for &(x, y) in grid.iter().chain(dirt.iter()) {
        fill(&mut page, x..x + 2, y..y + 2, 190);
    }
    whiten_unmarked_paper(&mut page, None, calibration(), 150.);
    for (x, y) in grid {
        assert_eq!(page.get(x, y), 190, "jittered grid dot ({x},{y})");
    }
    for (x, y) in dirt {
        assert_eq!(page.get(x, y), 255, "non-grid dust ({x},{y})");
    }
    assert_eq!(page.get(15, 15), 255);
}

#[test]
fn grayscale_output_keeps_printed_dot_ruling_and_removes_dust() {
    let mut page = GrayImage::new(420, 480, 238);
    for y in (50..350).step_by(36) {
        for x in (50..290).step_by(36) {
            fill(&mut page, x..x + 2, y..y + 2, 190);
        }
    }
    // Dark glyphs establish a nonblank page but cannot support its upper dots.
    for left in (55..260).step_by(18) {
        fill(&mut page, left..left + 3, 400..412, 40);
        fill(&mut page, left + 9..left + 12, 400..412, 40);
        fill(&mut page, left..left + 12, 400..403, 40);
    }
    fill(&mut page, 365..367, 355..357, 190);
    fill(&mut page, 50..280, 447..449, 190);
    let options = crate::CleanupOptions {
        dpi: 150.,
        output_mode: crate::OutputMode::Grayscale,
        layout: crate::LayoutMode::Single,
        crop_content: false,
        match_page_size: false,
        normalize_illumination: false,
        manual_skew_degrees: Some(0.),
        margins_mm: None,
        margins_pixels: Some([0.; 4]),
        ..Default::default()
    };
    let result = crate::engine::render::clean_page(&page, &options, 0).unwrap();
    assert_eq!(result.outputs.len(), 1);
    let output = &result.outputs[0];
    assert!(matches!(
        &output.image,
        crate::engine::render::CleanupRaster::Gray(_)
    ));
    let transform = output.metadata.forward_transform.unwrap();
    let at_source = |x: usize, y: usize| {
        let p = transform.apply(scan_primitives::Point::new(x as f64 + 0.5, y as f64 + 0.5));
        assert!(
            p.x >= 0.
                && p.y >= 0.
                && p.x < output.image.width() as f64
                && p.y < output.image.height() as f64
        );
        output.image.get(p.x.floor() as usize, p.y.floor() as usize)
    };
    assert_eq!(
        at_source(55, 400),
        40,
        "dark text must remain, not a blank verdict"
    );
    assert_eq!(at_source(365, 355), 255, "isolated dust");
    assert_eq!(at_source(100, 447), 190, "solid ruling");
    assert_eq!(at_source(15, 15), 255, "plain paper");
    for y in (50..350).step_by(36) {
        for x in (50..290).step_by(36) {
            for py in y..y + 2 {
                for px in x..x + 2 {
                    assert_eq!(at_source(px, py), 190, "printed dot ({px},{py})");
                }
            }
        }
    }
}

#[test]
fn dot_paper_keeps_small_grid_with_interstitial_dust() {
    let mut page = GrayImage::new(360, 360, 238);
    for y in [99, 159, 219] {
        for x in [99, 159, 219] {
            fill(&mut page, x..x + 2, y..y + 2, 190);
        }
    }
    fill(&mut page, 129..131, 99..101, 190);
    whiten_unmarked_paper(&mut page, None, calibration(), 150.);
    for y in [99, 159, 219] {
        for x in [99, 159, 219] {
            assert_eq!(page.get(x, y), 190, "grid dot ({x},{y}) lost");
        }
    }
    assert_eq!(page.get(129, 99), 255, "interstitial dust");
}

#[test]
fn keeps_bleed_to_edge_picture_dark_border() {
    let mut page = GrayImage::new(400, 400, 250);
    // Bleed-to-edge illustration spanning x=0..300 across the full height with a dark left border.
    fill(&mut page, 0..300, 0..400, 170);
    fill(&mut page, 0..10, 0..400, 90);
    let mut picture = BinaryImage::new(400, 400);
    for y in 0..400 {
        for x in 0..300 {
            picture.set(x, y, true);
        }
    }

    whiten_unmarked_paper(&mut page, Some(&picture), calibration(), 150.0);

    for y in [100, 200, 300] {
        for x in 0..10 {
            assert_eq!(
                page.get(x, y),
                90,
                "bleed-to-edge picture border was erased at ({x}, {y})"
            );
        }
    }
    assert_eq!(
        page.get(350, 200),
        255,
        "unmarked paper outside picture stays white"
    );
}

#[test]
fn owned_paper_paints_both_color_planes_like_separate_passes() {
    let (width, height) = (33, 17);
    let mut gray = GrayImage::new(width, height, 0);
    let mut owned = BinaryImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            gray.set(x, y, ((19 * x + 23 * y) % 256) as u8);
            owned.set(x, y, (6..10).contains(&x) || (8..11).contains(&y));
        }
    }
    // Exercise both row and column interpolation, as well as a missing or
    // differently sized color plane, which must never be painted.
    for (raw_width, color_width, raw_present, color_present) in [
        (width, width, true, true),
        (width - 1, width, true, true),
        (width, width + 1, true, true),
        (width, width, false, true),
        (width, width, true, false),
    ] {
        let mut raw = RgbImage::new(raw_width, height, [0; 3]);
        let mut color = RgbImage::new(color_width, height, [0; 3]);
        for y in 0..height {
            for x in 0..raw_width {
                raw.set(x, y, [(x * 7) as u8, (y * 11) as u8, (x + y) as u8]);
            }
            for x in 0..color_width {
                color.set(x, y, [(x * 3) as u8, (y * 5) as u8, (x + y * 9) as u8]);
            }
        }
        let mut expected_raw = raw.clone();
        let mut expected_color = color.clone();
        let mut expected_gray = gray.clone();
        if raw_present {
            paint_owned_as_paper(&mut gray.clone(), Some(&mut expected_raw), &owned);
        }
        paint_owned_as_paper(
            &mut expected_gray,
            color_present.then_some(&mut expected_color),
            &owned,
        );
        let mut actual_gray = gray.clone();
        paint_owned_as_paper_colors(
            &mut actual_gray,
            [raw_present.then_some(&mut raw), color_present.then_some(&mut color)],
            &owned,
        );
        assert_eq!(expected_gray.data(), actual_gray.data());
        for y in 0..height {
            for x in 0..raw_width {
                assert_eq!(expected_raw.get(x, y), raw.get(x, y));
            }
            for x in 0..color_width {
                assert_eq!(expected_color.get(x, y), color.get(x, y));
            }
        }
    }
}
