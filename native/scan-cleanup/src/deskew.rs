use crate::engine::prepare::build_analysis_image_cow;
use scan_primitives::parallel::{self, prelude::*};
use scan_primitives::{
    morphology::{open, reconstruct_binary},
    threshold::{otsu_from_histogram, otsu_threshold, threshold_global},
    BinaryImage, GrayImage,
};

const LOW_SCORE_FLOOR: f64 = 1_000.0;
const ACCEPTANCE_CONFIDENCE: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeskewResult {
    pub angle_degrees: f64,
    pub confidence: f64,
    pub accepted: bool,
}

pub fn detect_skew(source: &GrayImage, dpi: f64) -> DeskewResult {
    detect_skew_excluding(source, dpi, None)
}

/// Otsu threshold computed strictly over unmasked pixels (`!excluded`).
/// Returns `0` (forcing abstention) when the unmasked region has fewer than 64
/// pixels or lacks ink-level contrast (`p95 - dark_level < 32`), so empty or
/// lightly streaked paper margins around a masked photograph are never split
/// into hallucinated ink.
fn deskew_threshold_excluding(working: &GrayImage, excluded: &BinaryImage) -> u8 {
    let mut histogram = [0u64; 256];
    let mut total = 0u64;
    for y in 0..working.height() {
        let row = working.row(y);
        for (x, &v) in row.iter().enumerate() {
            if !excluded.get(x, y) {
                histogram[usize::from(v)] += 1;
                total += 1;
            }
        }
    }
    if total < 64 {
        return 0;
    }
    let percentile = |target: u64| -> u8 {
        let mut seen = 0u64;
        for (level, &count) in histogram.iter().enumerate() {
            seen += count;
            if seen >= target.max(1) {
                return level as u8;
            }
        }
        255
    };
    // Sparse text often covers only 1-4% of the page, so measure the dark
    // tail at the 32-pixel floor that `score_skew` itself requires rather than
    // a fixed 5th percentile that lands on paper.
    let dark_level = percentile(32);
    let p95 = percentile((total * 19).div_ceil(20));
    if p95.saturating_sub(dark_level) < 32 {
        return 0;
    }
    otsu_from_histogram(&histogram).min(p95.saturating_sub(18))
}

/// Detects page skew while ignoring pixels inside `exclude` (such as detected
/// photographs and outer acquisition borders whose internal edges or framing
/// should not rotate the page).
pub(crate) fn detect_skew_excluding(
    source: &GrayImage,
    dpi: f64,
    exclude: Option<&BinaryImage>,
) -> DeskewResult {
    let working = build_analysis_image_cow(source, dpi, 150.0);
    let excluded = exclude.map(|mask| {
        if mask.width() == working.width() && mask.height() == working.height() {
            scan_primitives::morphology::dilate(mask, 2, 2)
        } else {
            let (bw, bh) = (working.width(), working.height());
            let (mw, mh) = (mask.width(), mask.height());
            let scaled = BinaryImage::from_fn_parallel(bw, bh, |x, y| {
                let sx = (x * mw / bw.max(1)).min(mw.saturating_sub(1));
                let sy = (y * mh / bh.max(1)).min(mh.saturating_sub(1));
                mask.get(sx, sy)
            });
            scan_primitives::morphology::dilate(&scaled, 2, 2)
        }
    });
    let threshold = excluded.as_ref().map_or_else(
        || otsu_threshold(&working),
        |mask| deskew_threshold_excluding(&working, mask),
    );
    let mut binary = threshold_global(&working, threshold);
    if let Some(excluded) = excluded {
        let excluded_area = excluded.count_black();
        let total_area = binary.width().saturating_mul(binary.height()).max(1);
        binary = binary.subtract(&excluded);
        // When photographs/borders dominate the page and very little non-picture
        // ink remains, abstain rather than rotating the photo to fit sparse
        // captions or dust specks.
        if excluded_area * 4 >= total_area && binary.count_black() * 400 < total_area {
            return DeskewResult::default();
        }
    }
    let shadow_seed = open(&binary, 75, 5);
    let without_shadows = binary.subtract(&reconstruct_binary(&shadow_seed, &binary));
    score_skew(&without_shadows)
}

pub fn score_skew(binary: &BinaryImage) -> DeskewResult {
    let ink_points = collect_ink_points(binary);
    if ink_points.len() < 32 {
        return DeskewResult::default();
    }
    let coarse: Vec<(f64, f64)> = (-7..=7)
        .into_par_iter()
        .map(|angle| {
            (
                f64::from(angle),
                projection_score_points(
                    binary.width(),
                    binary.height(),
                    &ink_points,
                    f64::from(angle),
                ),
            )
        })
        .collect();
    let average = coarse.iter().map(|entry| entry.1).sum::<f64>() / coarse.len() as f64;
    let &(mut best_angle, mut best_score) = coarse
        .iter()
        .max_by(|left, right| left.1.total_cmp(&right.1))
        .unwrap();
    let mut step = 0.5;
    for _ in 0..10 {
        let minus = best_angle - step;
        let plus = best_angle + step;
        let score_candidate = |candidate: f64| {
            (-7.0..=7.0).contains(&candidate).then(|| {
                projection_score_points(binary.width(), binary.height(), &ink_points, candidate)
            })
        };
        let (minus_score, plus_score) =
            parallel::join(|| score_candidate(minus), || score_candidate(plus));
        if let Some(score) = minus_score {
            if score > best_score {
                best_angle = minus;
                best_score = score;
            }
        }
        if let Some(score) = plus_score {
            if score > best_score {
                best_angle = plus;
                best_score = score;
            }
        }
        step *= 0.5;
    }
    let confidence = if best_score > LOW_SCORE_FLOOR && average > 0.0 {
        best_score / average - 1.0
    } else {
        0.0
    };
    let accepted = confidence >= ACCEPTANCE_CONFIDENCE;
    DeskewResult {
        angle_degrees: if accepted { -best_angle } else { 0.0 },
        confidence,
        accepted,
    }
}

#[cfg(test)]
fn projection_score(binary: &BinaryImage, correction_degrees: f64) -> f64 {
    let ink_points = collect_ink_points(binary);
    projection_score_points(
        binary.width(),
        binary.height(),
        &ink_points,
        correction_degrees,
    )
}

fn collect_ink_points(binary: &BinaryImage) -> Vec<(usize, usize)> {
    let mut points = Vec::with_capacity(binary.count_black());
    for y in 0..binary.height() {
        let row_start = y * binary.words_per_line();
        for (word_x, &packed) in binary.words()[row_start..row_start + binary.words_per_line()]
            .iter()
            .enumerate()
        {
            let mut remaining = packed;
            while remaining != 0 {
                let bit_x = remaining.leading_zeros() as usize;
                points.push((word_x * 32 + bit_x, y));
                remaining &= !(1 << (31 - bit_x));
            }
        }
    }
    points
}

fn projection_score_points(
    width: usize,
    height: usize,
    ink_points: &[(usize, usize)],
    correction_degrees: f64,
) -> f64 {
    let tangent = correction_degrees.to_radians().tan();
    let center_x = width as f64 * 0.5;
    let padding = (width as f64 * 7.0f64.to_radians().tan()).ceil() as isize + 2;
    let mut profile = vec![0u32; height + (padding * 2) as usize];
    for &(x, y) in ink_points {
        let shifted = (y as f64 + tangent * (x as f64 - center_x)).round() as isize + padding;
        if shifted >= 0 && shifted < profile.len() as isize {
            profile[shifted as usize] += 1;
        }
    }
    profile
        .windows(2)
        .map(|rows| {
            let difference = f64::from(rows[1]) - f64::from(rows[0]);
            difference * difference
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_page(width: usize, height: usize) -> BinaryImage {
        let mut page = BinaryImage::new(width, height);
        for line in 0..10 {
            let top = 20 + line * 18;
            for word in 0..6 {
                let left = 16 + word * 28 + line % 3;
                let word_width = 17 + (word * 7 + line) % 9;
                for y in top..top + 5 {
                    for x in left..(left + word_width).min(width - 5) {
                        page.set(x, y, true);
                    }
                }
            }
        }
        page
    }

    fn rotate(source: &BinaryImage, angle_degrees: f64) -> BinaryImage {
        let mut output = BinaryImage::new(source.width(), source.height());
        let angle = angle_degrees.to_radians();
        let (sine, cosine) = angle.sin_cos();
        let cx = source.width() as f64 * 0.5;
        let cy = source.height() as f64 * 0.5;
        for y in 0..output.height() {
            for x in 0..output.width() {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let sx = cosine * dx + sine * dy + cx;
                let sy = -sine * dx + cosine * dy + cy;
                if sx >= 0.0
                    && sy >= 0.0
                    && sx < source.width() as f64
                    && sy < source.height() as f64
                {
                    output.set(
                        x,
                        y,
                        source.get(
                            sx.round().min((source.width() - 1) as f64) as usize,
                            sy.round().min((source.height() - 1) as f64) as usize,
                        ),
                    );
                }
            }
        }
        output
    }

    #[test]
    fn recovers_known_rotation_with_high_confidence() {
        let page = rotate(&text_page(220, 220), 3.25);
        let result = score_skew(&page);
        assert!(result.accepted, "confidence={}", result.confidence);
        assert!(
            (result.angle_degrees - 3.25).abs() <= 0.15,
            "angle={}",
            result.angle_degrees
        );
    }

    #[test]
    fn rejects_low_information_page() {
        let result = score_skew(&BinaryImage::new(100, 100));
        assert!(!result.accepted);
        assert_eq!(result.angle_degrees, 0.0);
    }

    #[test]
    fn absolute_score_floor_rejects_a_flat_low_energy_profile() {
        let mut page = BinaryImage::new(160, 160);
        for index in 0..40 {
            page.set(20 + index * 3, 20 + index * 3, true);
        }
        let maximum_score = (-7..=7)
            .map(|angle| projection_score(&page, f64::from(angle)))
            .fold(0.0, f64::max);
        assert!(maximum_score <= LOW_SCORE_FLOOR, "score={maximum_score}");
        let result = score_skew(&page);
        assert!(!result.accepted);
        assert_eq!(result.confidence, 0.0);
        assert_eq!(result.angle_degrees, 0.0);
    }

    #[test]
    fn detect_skew_excluding_ignores_tilted_photograph_region() {
        let tilted = rotate(&text_page(220, 220), 3.25);
        let mut gray = GrayImage::new(220, 220, 235);
        let mut picture_mask = BinaryImage::new(220, 220);
        for y in 0..220 {
            for x in 0..220 {
                if tilted.get(x, y) {
                    gray.set(x, y, 40);
                }
                if (10..210).contains(&x) && (10..210).contains(&y) {
                    picture_mask.set(x, y, true);
                }
            }
        }
        let unmasked = detect_skew(&gray, 150.0);
        assert!(unmasked.accepted && (unmasked.angle_degrees - 3.25).abs() <= 0.3);

        let masked = detect_skew_excluding(&gray, 150.0, Some(&picture_mask));
        assert!(!masked.accepted);
        assert_eq!(masked.angle_degrees, 0.0);
    }

    #[test]
    fn detect_skew_excluding_keeps_faint_text_beside_dark_photo_and_abstains_on_blank_noisy_margins(
    ) {
        // Left half: dark photo (masked). Right half: faint tilted text (luma 165 on 235 paper).
        let tilted_text = rotate(&text_page(220, 220), -3.0);
        let mut mixed = GrayImage::new(440, 220, 235);
        let mut mask = BinaryImage::new(440, 220);
        for y in 0..220 {
            for x in 0..210 {
                mixed.set(x, y, 30 + ((x + y) % 25) as u8);
                mask.set(x, y, true);
            }
            for x in 0..220 {
                if tilted_text.get(x, y) {
                    mixed.set(220 + x, y, 165);
                }
            }
        }
        let recovered = detect_skew_excluding(&mixed, 150.0, Some(&mask));
        assert!(
            recovered.accepted && (recovered.angle_degrees - (-3.0)).abs() <= 0.35,
            "expected ~-3 deg skew from faint unmasked text, got {:?}",
            recovered
        );

        // Dark masked photo with blank, lightly textured paper margins (224..238):
        // must NOT split paper noise into ink and hallucinate a skew angle.
        let mut photo_with_noisy_margins = GrayImage::new(440, 220, 235);
        for y in 0..220 {
            for x in 0..440 {
                if mask.get(x, y) {
                    photo_with_noisy_margins.set(x, y, 35);
                } else {
                    photo_with_noisy_margins.set(x, y, 226 + ((x * 3 + y * 7) % 12) as u8);
                }
            }
        }
        let abstained = detect_skew_excluding(&photo_with_noisy_margins, 150.0, Some(&mask));
        assert!(
            !abstained.accepted,
            "expected abstention on noisy blank margins, got {:?}",
            abstained
        );

        // Light masked photo (232..240) beside short tilted luma-226 paper streaks
        // on 235 paper must also abstain instead of falling back to full-image Otsu.
        let mut light_photo_with_streaks = GrayImage::new(440, 220, 235);
        for y in 0..220 {
            for x in 0..210 {
                light_photo_with_streaks.set(x, y, 232 + ((x + y) % 9) as u8);
            }
            for x in 0..220 {
                if tilted_text.get(x, y) {
                    light_photo_with_streaks.set(220 + x, y, 226);
                }
            }
        }
        let streak_abstained = detect_skew_excluding(&light_photo_with_streaks, 150.0, Some(&mask));
        assert!(
            !streak_abstained.accepted,
            "expected abstention on shallow paper streaks beside light photo, got {:?}",
            streak_abstained
        );
    }
}
