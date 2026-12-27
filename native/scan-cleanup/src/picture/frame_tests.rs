use super::*;

fn refine(source: &GrayImage, seed: &BinaryImage) -> PhotoFrameRefinement {
    let none = BinaryImage::new(source.width(), source.height());
    refine_corroborated_photo_frames(source, None, seed, &none, &none, 150.)
}

#[test]
fn three_sides_fill_both_a_sky_hole_and_an_open_bite_in_any_orientation() {
    for turn in 0..4 {
        let mut source = GrayImage::new(240, 240, 244);
        let mut seed = BinaryImage::new(240, 240);
        let point = |mut x, mut y| {
            for _ in 0..turn {
                (x, y) = (239 - y, x);
            }
            (x, y)
        };
        for y in 50..190 {
            for x in 30usize..210 {
                let (u, v) = point(x, y);
                // The top vanishes into the paper. The horizon is not a frame.
                if y >= 100 {
                    source.set(u, v, 60 + ((x + y) % 83) as u8);
                }
                if !(x > 130 && y < 90 || (60..80).contains(&x) && (65..80).contains(&y)) {
                    seed.set(u, v, true);
                }
            }
        }
        let result = refine(&source, &seed);
        assert_eq!(result.owner.count_black(), 180 * 140, "turn {turn}");
        for y in 50..190 {
            for x in 30usize..210 {
                let (u, v) = point(x, y);
                assert!(result.owner.get(u, v));
            }
        }
    }
}

#[test]
fn bright_and_dark_photos_lose_the_paper_halo_but_keep_the_last_pixel() {
    for sky in [40, 225, 242] {
        let mut source = GrayImage::new(320, 260, 244);
        let mut seed = BinaryImage::new(320, 260);
        for y in 20..240 {
            for x in 20..300 {
                seed.set(x, y, true);
                if (50..270).contains(&x) && (50..210).contains(&y) {
                    source.set(
                        x,
                        y,
                        if y < 115 {
                            sky
                        } else {
                            80 + ((x + y) % 89) as u8
                        },
                    );
                }
            }
        }
        let result = refine(&source, &seed);
        assert_eq!(result.owner.count_black(), 220 * 160, "sky {sky}");
        assert!(result.owner.get(50, 50) && result.owner.get(269, 209));
        assert!(result.trimmed_paper.get(49, 100));
    }
}

#[test]
fn stacked_photos_leave_the_paper_and_close_caption_outside() {
    let mut source = GrayImage::new(300, 400, 245);
    let mut seed = BinaryImage::new(300, 400);
    for y in 35..345 {
        for x in 35..265 {
            seed.set(x, y, true);
            if (50..250).contains(&x) && ((50..180).contains(&y) || (192..330).contains(&y)) {
                source.set(x, y, 80 + ((x + y) % 89) as u8);
            }
        }
    }
    for x in 60..210 {
        if x % 9 < 4 {
            for y in 348..358 {
                source.set(x, y, 20);
            }
        }
    }
    let result = refine(&source, &seed);
    assert_eq!(result.owner.count_black(), 200 * (130 + 138));
    assert!(!result.owner.get(90, 184));
    assert!(result.trimmed_paper.get(90, 184));
    assert!(!result.owner.get(90, 351));
}

#[test]
fn oval_ruled_table_and_unframed_drawing_keep_their_masks() {
    for shape in 0..3 {
        let mut source = GrayImage::new(240, 240, 244);
        let mut seed = BinaryImage::new(240, 240);
        for y in 40..200 {
            for x in 30usize..210 {
                let ink = match shape {
                    0 => ((x as f64 - 120.) / 90.).powi(2) + ((y as f64 - 120.) / 80.).powi(2) < 1.,
                    1 => (x - 30) % 30 < 2 || (y - 40) % 40 < 2 || x >= 208 || y >= 198,
                    _ => x.abs_diff(y) < 5 || x.abs_diff(240 - y) < 5,
                };
                if ink {
                    source.set(x, y, 80);
                    seed.set(x, y, true);
                }
            }
        }
        let result = refine(&source, &seed);
        assert_eq!(result.owner.count_black(), seed.count_black());
        assert_eq!(result.owner.subtract(&seed).count_black(), 0);
    }
}
#[test]
fn a_tilted_frame_does_not_restore_triangles_of_paper() {
    let dpi = 150.;

    // 4. Slight skew (~3.5 degrees) fitted as a quadrilateral instead of a
    // forced axis-aligned bounding box that restores triangular grey corners.
    let (sw, sh) = (520, 440);
    let mut skewed = GrayImage::new(sw, sh, 244);
    let theta = 3.5_f64.to_radians();
    let (cos_t, sin_t) = (theta.cos(), theta.sin());
    let (cx, cy) = (260.0, 220.0);
    let (hx, hy) = (130.0, 100.0);
    let mut true_skew = BinaryImage::new(sw, sh);
    for y in 0..sh {
        for x in 0..sw {
            let dx = x as f64 - cx;
            let dy = y as f64 - cy;
            let lx = dx * cos_t + dy * sin_t;
            let ly = -dx * sin_t + dy * cos_t;
            if lx.abs() <= hx && ly.abs() <= hy {
                true_skew.set(x, y, true);
                let v = if ly < -15.0 {
                    224
                } else {
                    65 + (((x * 11 + y * 7) % 100) as u8)
                };
                skewed.set(x, y, v);
            }
        }
    }
    let fill_rect_mask = |mask: &mut BinaryImage, l, t, r, b| {
        for y in t..=b {
            for x in l..=r {
                mask.set(x, y, true);
            }
        }
    };
    let mut skew_seed = BinaryImage::new(sw, sh);
    fill_rect_mask(&mut skew_seed, 90, 80, 430, 360);
    let empty_s = BinaryImage::new(sw, sh);

    let skew_res =
        refine_corroborated_photo_frames(&skewed, None, &skew_seed, &empty_s, &empty_s, dpi);
    let mut skew_missing = 0usize;
    let mut skew_excess = 0usize;
    for y in 0..sh {
        for x in 0..sw {
            match (true_skew.get(x, y), skew_res.owner.get(x, y)) {
                (true, false) => skew_missing += 1,
                (false, true) => skew_excess += 1,
                _ => {}
            }
        }
    }
    // Axis-aligned bounding box of a 3.5 deg tilted 260x200 photo adds ~3,600
    // triangular grey corner pixels; quadrilateral fit stays far tighter.
    assert!(
        skew_missing <= 20,
        "skewed photo lost {skew_missing} interior pixels"
    );
    assert!(
        skew_excess < 1_500,
        "skewed photo was forced to axis-aligned box ({skew_excess} excess paper px)"
    );
}
