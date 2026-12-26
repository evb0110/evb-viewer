use super::*;
use evb_ml::orientation::OrientationPrediction;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Raster {
    pub width: f64,
    pub height: f64,
    pub rendered_width_px: Option<f64>,
    pub rendered_height_px: Option<f64>,
    pub preprocess_inverse: Option<Affine>,
}

impl Raster {
    /// Geometry after correcting a detected quarter turn. Keep any prior
    /// cleanup transform outside the turn so pixels map to the original render.
    pub fn turned(&self, detected: u16) -> Self {
        let turn = inverse_turn(self.width, self.height, detected);
        let (width, height) = match detected {
            90 | 270 => (self.height, self.width),
            _ => (self.width, self.height),
        };
        Self {
            width,
            height,
            rendered_width_px: Some(self.rendered_width_px.unwrap_or(self.width)),
            rendered_height_px: Some(self.rendered_height_px.unwrap_or(self.height)),
            preprocess_inverse: Some(self.preprocess_inverse.map_or(turn, |m| compose(m, turn))),
        }
    }

    /// Geometry after straightening a page tilted clockwise by `angle_degrees`.
    /// Expands bounds so corner text is not clipped and composes any prior
    /// cleanup or orientation inverse outside the straightening turn.
    pub fn deskewed(&self, angle_degrees: f64) -> Self {
        let (width, height, deskew) = inverse_deskew(self.width, self.height, angle_degrees);
        Self {
            width,
            height,
            rendered_width_px: Some(self.rendered_width_px.unwrap_or(self.width)),
            rendered_height_px: Some(self.rendered_height_px.unwrap_or(self.height)),
            preprocess_inverse: Some(
                self.preprocess_inverse
                    .map_or(deskew, |m| compose(m, deskew)),
            ),
        }
    }
}

pub fn extraction_dpi(dpi: Option<f64>) -> f64 {
    dpi.filter(|x| x.is_finite())
        .unwrap_or(300.)
        .round()
        .clamp(72., 1200.)
}

pub fn page_dpi(extraction: f64, source: Option<f64>) -> f64 {
    extraction.min(source.unwrap_or(extraction))
}

pub fn can_upsample(dpi: f64) -> bool {
    dpi > 0. && dpi < 100.
}

pub fn upsample_dpi(dpi: f64, r: &Raster, pages: &[Page]) -> Option<f64> {
    if !can_upsample(dpi) || r.width <= 0. || r.height <= 0. {
        return None;
    }
    let heights: Vec<_> = pages
        .iter()
        .flat_map(Page::words)
        .filter(|w| w.text.trim().encode_utf16().count() >= 2)
        .map(|w| w.bbox[3] - w.bbox[1])
        .filter(|&h| h > 0.)
        .collect();
    if heights.len() < 10 {
        return None;
    }
    let h = median(heights);
    if h > 18. {
        return None;
    }
    let scale = (42. / h)
        .min(200. / dpi)
        .min((20_000_000. / (r.width * r.height)).sqrt())
        .min(6000. / r.width.max(r.height));
    let target = (dpi * scale).floor();
    (target >= (dpi * 1.25).round()).then_some(target)
}

pub fn detected_turn(p: &OrientationPrediction) -> Option<u16> {
    (p.detected_degrees != 0 && p.confidence >= 0.95 && p.has_text >= 0.65)
        .then_some(p.detected_degrees)
}

/// Map straightened pixels back into a `w x h` raster tilted clockwise by `angle_degrees`.
pub fn inverse_deskew(w: f64, h: f64, angle_degrees: f64) -> (f64, f64, Affine) {
    let (s, c) = angle_degrees.to_radians().sin_cos();
    let dst_w = (w * c.abs() + h * s.abs()).ceil().max(1.);
    let dst_h = (w * s.abs() + h * c.abs()).ceil().max(1.);
    let cx = w * 0.5;
    let cy = h * 0.5;
    let dst_cx = dst_w * 0.5;
    let dst_cy = dst_h * 0.5;
    let inverse = [
        c,
        s,
        -s,
        c,
        cx - c * dst_cx + s * dst_cy,
        cy - s * dst_cx - c * dst_cy,
    ];
    (dst_w, dst_h, inverse)
}

/// Apply (360 - detected) degrees clockwise. This maps corrected pixels back.
pub fn inverse_turn(w: f64, h: f64, detected: u16) -> Affine {
    match detected {
        90 => [0., 1., -1., 0., w, 0.],
        180 => [-1., 0., 0., -1., w, h],
        270 => [0., -1., 1., 0., 0., h],
        _ => [1., 0., 0., 1., 0., 0.],
    }
}

pub fn compose([a, b, c, d, e, f]: Affine, [u, v, w, x, y, z]: Affine) -> Affine {
    [
        a * u + c * v,
        b * u + d * v,
        a * w + c * x,
        b * w + d * x,
        a * y + c * z + e,
        b * y + d * z + f,
    ]
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Readability {
    pub letter_chars: usize,
    pub letter_ratio: f64,
    pub weighted_conf: f64,
    pub quality_score: f64,
}

impl Readability {
    pub fn clearly_readable(&self) -> bool {
        self.letter_chars >= 12 && self.weighted_conf >= 82. && self.letter_ratio >= 0.8
    }

    /// Require a run of text, but little confidence in its letters. Blank
    /// pages, numbers and a few stray marks do not justify a second read.
    pub fn may_be_upside_down(&self) -> bool {
        self.letter_chars >= 12 && self.weighted_conf < 50.
    }

    pub fn beats(&self, other: &Self) -> bool {
        if self.quality_score <= other.quality_score * 1.15 {
            return false;
        }
        if self.weighted_conf >= other.weighted_conf + 5. {
            return true;
        }
        // A partial-page shadow, stamp or tilt can leave the unharmed part at
        // high confidence while erasing the rest. Accept a clearly readable
        // recovery that restores substantially more letters without trading
        // away confidence or letter purity.
        self.clearly_readable()
            && self.letter_chars >= other.letter_chars + 12
            && (!other.clearly_readable()
                || (self.weighted_conf >= other.weighted_conf - 6.
                    && self.letter_ratio >= other.letter_ratio - 0.05))
    }
}

pub fn readability(pages: &[Page]) -> Readability {
    score_words(pages.iter().flat_map(Page::words))
}

/// Readability of horizontal lines, leaving 90- and 270-degree sideways lines
/// to `sideways::doubtful` so a sideways caption cannot turn the whole page.
pub fn horizontal_readability(pages: &[Page]) -> Readability {
    score_words(
        pages
            .iter()
            .flat_map(Page::lines)
            .filter(|l| !matches!(l.text_angle, Some(90. | 270.)))
            .flat_map(|l| &l.words),
    )
}

fn score_words<'a>(words: impl Iterator<Item = &'a Word>) -> Readability {
    let (mut letter_chars, mut total, mut conf) = (0, 0, 0.);
    for w in words {
        for c in w.text.chars().filter(|c| !c.is_whitespace()) {
            total += c.len_utf16();
            if letter(c) {
                letter_chars += 1;
                conf += w.confidence.clamp(0., 100.)
            }
        }
    }
    let letter_ratio = letter_chars as f64 / total.max(1) as f64;
    let weighted_conf = conf / letter_chars.max(1) as f64;
    Readability {
        letter_chars,
        letter_ratio,
        weighted_conf,
        quality_score: letter_chars as f64 * (weighted_conf / 100.) * letter_ratio,
    }
}

/// Minimum baseline tilt (degrees) before OCR checks whether a readable page is skewed.
pub const MIN_TILT_DEGREES: f64 = 2.0;

/// Returns the median baseline tilt in degrees when recognized multi-word lines
/// are consistently slanted by at least `MIN_TILT_DEGREES`. Straight pages exit
/// without allocating.
pub fn tilted_baseline_degrees(pages: &[Page]) -> Option<f64> {
    // tan(2.0 deg) ≈ 0.03492
    const MIN_SLOPE: f64 = 0.034_92;
    let mut total_lines = 0usize;
    let mut tilted_lines = 0usize;
    let mut max_words = 0usize;
    for line in pages.iter().flat_map(Page::lines) {
        if line.words.len() < 2 {
            continue;
        }
        let Some(baseline) = line.baseline else {
            continue;
        };
        if !baseline.slope.is_finite() {
            continue;
        }
        total_lines += 1;
        max_words = max_words.max(line.words.len());
        if baseline.slope.abs() >= MIN_SLOPE {
            tilted_lines += 1;
        }
    }
    if total_lines == 0 || (total_lines == 1 && max_words < 4) || tilted_lines * 2 < total_lines {
        return None;
    }
    let mut angles: Vec<f64> = pages
        .iter()
        .flat_map(Page::lines)
        .filter(|line| line.words.len() >= 2)
        .filter_map(|line| line.baseline.map(|b| b.slope))
        .filter(|s| s.is_finite())
        .map(|s| s.atan().to_degrees())
        .collect();
    if angles.is_empty() {
        return None;
    }
    angles.sort_by(f64::total_cmp);
    let med = angles[angles.len() / 2];
    (med.abs() >= MIN_TILT_DEGREES && med.abs() <= 20.0).then_some(med)
}

/// Accept a straightened reading when it is clearly readable and either beats
/// the original reading or preserves text on a page whose line baselines agreed
/// with the measured tilt angle.
pub fn prefers_deskewed(
    first: &Readability,
    straight: &Readability,
    baseline_agreed: bool,
) -> bool {
    if !straight.clearly_readable() {
        return false;
    }
    if straight.beats(first) {
        return true;
    }
    baseline_agreed
        && straight.letter_chars * 10 >= first.letter_chars * 9
        && straight.weighted_conf >= first.weighted_conf - 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sideways;

    fn block(text: &str, confidence: f64, text_angle: Option<f64>) -> Block {
        let bbox = [100., 100., 200., 260.];
        Block {
            bbox,
            paragraphs: vec![Paragraph {
                bbox,
                lines: vec![Line {
                    kind: "line".into(),
                    bbox,
                    text_angle,
                    words: vec![Word {
                        text: text.into(),
                        bbox,
                        confidence,
                        ..Word::default()
                    }],
                    ..Line::default()
                }],
                ..Paragraph::default()
            }],
        }
    }

    #[test]
    fn sideways_block_is_left_to_sideways_retry_not_whole_page_turn() {
        for angle in [90., 270.] {
            let pages = [Page {
                blocks: vec![
                    block("10 20 30", 95., None),
                    block("uoitpac syawedis", 25., Some(angle)),
                ],
                ..Page::default()
            }];
            assert!(readability(&pages).may_be_upside_down());
            assert!(!horizontal_readability(&pages).may_be_upside_down());
            assert_eq!(sideways::doubtful(&pages).len(), 1);
        }
    }

    #[test]
    fn upside_down_horizontal_text_still_triggers_alongside_sideways_caption() {
        let initial = [Page {
            blocks: vec![
                block("gnidaer latnoziroh", 20., None),
                block("Sideways caption", 95., Some(90.)),
            ],
            ..Page::default()
        }];
        let first = horizontal_readability(&initial);
        assert!(first.may_be_upside_down());

        let turned_sideways_only = [Page {
            blocks: vec![
                block("still garbled text", 35., None),
                block("Sideways caption", 95., Some(270.)),
            ],
            ..Page::default()
        }];
        assert!(!horizontal_readability(&turned_sideways_only).clearly_readable());

        let turned_horizontal = [Page {
            blocks: vec![
                block("horizontal reading", 95., None),
                block("noitpac syawedis", 20., Some(270.)),
            ],
            ..Page::default()
        }];
        let score = horizontal_readability(&turned_horizontal);
        assert!(score.clearly_readable());
        assert!(score.beats(&first));
    }

    #[test]
    fn may_be_upside_down_respects_letter_and_confidence_bounds() {
        let page = |text, conf| {
            [Page {
                blocks: vec![block(text, conf, None)],
                ..Page::default()
            }]
        };
        assert!(!horizontal_readability(&page("abcdefghijk", 20.)).may_be_upside_down());
        assert!(horizontal_readability(&page("abcdefghijkl", 49.9)).may_be_upside_down());
        assert!(!horizontal_readability(&page("abcdefghijkl", 50.0)).may_be_upside_down());
        assert!(!horizontal_readability(&page("123456789012345", 10.)).may_be_upside_down());
    }

    #[test]
    fn beats_accepts_partial_page_recovery_without_weakening_noise_or_revert_guards() {
        let partial_shadow = Readability {
            letter_chars: 184,
            letter_ratio: 0.98,
            weighted_conf: 95.0,
            quality_score: 171.9,
        };
        let full_recovered = Readability {
            letter_chars: 333,
            letter_ratio: 0.97,
            weighted_conf: 95.7,
            quality_score: 310.4,
        };
        assert!(full_recovered.beats(&partial_shadow));

        // Arabic partial shadow has slightly lower mean confidence once all
        // remaining lines are recovered, while still clearly readable.
        let partial_arabic = Readability {
            letter_chars: 87,
            letter_ratio: 0.96,
            weighted_conf: 89.1,
            quality_score: 74.1,
        };
        let full_arabic = Readability {
            letter_chars: 211,
            letter_ratio: 0.97,
            weighted_conf: 84.2,
            quality_score: 172.7,
        };
        assert!(full_arabic.beats(&partial_arabic));

        // Adding noisy hallucinations that drop confidence or barely increase
        // quality_score must not beat an already-readable page.
        let noisy_extra = Readability {
            letter_chars: 393,
            letter_ratio: 0.94,
            weighted_conf: 88.5,
            quality_score: 326.9,
        };
        assert!(!noisy_extra.beats(&full_recovered));

        // A non-clearly-readable reading cannot use the recovery branch
        // (preserving orientation-revert semantics when !first.clearly_readable()).
        let unclear = Readability {
            letter_chars: 250,
            letter_ratio: 0.95,
            weighted_conf: 78.0,
            quality_score: 185.0,
        };
        let weak_upright = Readability {
            letter_chars: 150,
            letter_ratio: 0.95,
            weighted_conf: 75.0,
            quality_score: 106.9,
        };
        assert!(!unclear.beats(&weak_upright));
    }
}
