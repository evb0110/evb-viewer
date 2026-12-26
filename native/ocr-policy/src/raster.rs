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

    /// Bounded variant of [`Self::deskewed`] that uniformly downscales only
    /// when the expanded canvas would exceed `max_dim` on either axis or
    /// `max_pixels` in total area. Returns the updated raster and its uniform
    /// scale factor `<= 1.0`.
    pub fn deskewed_bounded(
        &self,
        angle_degrees: f64,
        max_dim: f64,
        max_pixels: f64,
    ) -> Option<(Self, f64)> {
        let (width, height, deskew, scale) =
            inverse_deskew_bounded(self.width, self.height, angle_degrees, max_dim, max_pixels)?;
        Some((
            Self {
                width,
                height,
                rendered_width_px: Some(self.rendered_width_px.unwrap_or(self.width)),
                rendered_height_px: Some(self.rendered_height_px.unwrap_or(self.height)),
                preprocess_inverse: Some(
                    self.preprocess_inverse
                        .map_or(deskew, |m| compose(m, deskew)),
                ),
            },
            scale,
        ))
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

/// Bounded deskew geometry capping each side to `max_dim` and total area to
/// `max_pixels`. Keeps exact 1:1 scale when the expanded canvas fits; when it
/// overflows, applies a uniform downscale and folds the exact inverse scale
/// into the returned affine, alongside the effective scale `<= 1.0`.
pub fn inverse_deskew_bounded(
    w: f64,
    h: f64,
    angle_degrees: f64,
    max_dim: f64,
    max_pixels: f64,
) -> Option<(f64, f64, Affine, f64)> {
    if !(w.is_finite()
        && h.is_finite()
        && w > 0.
        && h > 0.
        && angle_degrees.is_finite()
        && max_dim.is_finite()
        && max_pixels.is_finite()
        && max_dim >= 1.
        && max_pixels >= 1.)
    {
        return None;
    }
    let (s, c) = angle_degrees.to_radians().sin_cos();
    let raw_w = (w * c.abs() + h * s.abs()).ceil().max(1.);
    let raw_h = (w * s.abs() + h * c.abs()).ceil().max(1.);
    let dim_scale = (max_dim / raw_w).min(max_dim / raw_h).min(1.);
    let pixel_scale = (max_pixels / (raw_w * raw_h)).sqrt().min(1.);
    let scale = dim_scale.min(pixel_scale);
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let (dst_w, dst_h, inv_scale) = if scale >= 1. {
        (raw_w, raw_h, 1.0)
    } else {
        let mut dw = (raw_w * scale).floor().clamp(1., max_dim);
        let mut dh = (raw_h * scale).floor().clamp(1., max_dim);
        if dw * dh > max_pixels {
            let fix = (max_pixels / (dw * dh)).sqrt();
            dw = (dw * fix).floor().clamp(1., max_dim);
            dh = (dh * fix).floor().clamp(1., max_dim);
        }
        let inv = (raw_w / dw).max(raw_h / dh);
        (dw, dh, inv)
    };
    let cx = w * 0.5;
    let cy = h * 0.5;
    let dst_cx = dst_w * 0.5;
    let dst_cy = dst_h * 0.5;
    let a = c * inv_scale;
    let b = s * inv_scale;
    let inverse = [
        a,
        b,
        -b,
        a,
        cx - a * dst_cx + b * dst_cy,
        cy - b * dst_cx - a * dst_cy,
    ];
    Some((dst_w, dst_h, inverse, 1.0 / inv_scale))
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

#[derive(Clone, Copy, Debug, Serialize)]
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

    pub fn beats(&self, upright: &Self) -> bool {
        self.quality_score > upright.quality_score * 1.15
            && self.weighted_conf >= upright.weighted_conf + 5.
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

/// Combined letter and alphanumeric readability used by page-geometry
/// verification so clean numeric or mixed tables skip wasted skew scans and
/// tilted tables can still be straightened.
#[derive(Clone, Copy, Debug)]
pub struct DeskewReadability {
    pub letters: Readability,
    pub alnum_chars: usize,
    pub alnum_ratio: f64,
    pub alnum_weighted_conf: f64,
    pub alnum_quality_score: f64,
}

impl DeskewReadability {
    pub fn clearly_readable_alnum(&self) -> bool {
        self.alnum_chars >= 12 && self.alnum_weighted_conf >= 85. && self.alnum_ratio >= 0.7
    }

    pub fn clearly_readable(&self) -> bool {
        self.letters.clearly_readable() || self.clearly_readable_alnum()
    }

    pub fn beats_upright(&self, upright: &Self) -> bool {
        if self.letters.beats(&upright.letters) {
            return true;
        }
        self.letters.letter_chars == 0
            && upright.letters.letter_chars == 0
            && self.alnum_quality_score > upright.alnum_quality_score * 1.15
            && self.alnum_weighted_conf >= upright.alnum_weighted_conf + 5.
    }
}

pub fn horizontal_deskew_readability(pages: &[Page]) -> DeskewReadability {
    let words = pages
        .iter()
        .flat_map(Page::lines)
        .filter(|l| !matches!(l.text_angle, Some(90. | 270.)))
        .flat_map(|l| &l.words);
    let (mut letter_chars, mut alnum_chars, mut total) = (0usize, 0usize, 0usize);
    let (mut letter_conf, mut alnum_conf) = (0., 0.);
    for w in words {
        let c_val = w.confidence.clamp(0., 100.);
        for c in w.text.chars().filter(|c| !c.is_whitespace()) {
            total += c.len_utf16();
            if letter(c) {
                letter_chars += 1;
                letter_conf += c_val;
                alnum_chars += 1;
                alnum_conf += c_val;
            } else if number(c) {
                alnum_chars += 1;
                alnum_conf += c_val;
            }
        }
    }
    let denom = total.max(1) as f64;
    let letter_ratio = letter_chars as f64 / denom;
    let weighted_conf = letter_conf / letter_chars.max(1) as f64;
    let alnum_ratio = alnum_chars as f64 / denom;
    let alnum_weighted_conf = alnum_conf / alnum_chars.max(1) as f64;
    DeskewReadability {
        letters: Readability {
            letter_chars,
            letter_ratio,
            weighted_conf,
            quality_score: letter_chars as f64 * (weighted_conf / 100.) * letter_ratio,
        },
        alnum_chars,
        alnum_ratio,
        alnum_weighted_conf,
        alnum_quality_score: alnum_chars as f64 * (alnum_weighted_conf / 100.) * alnum_ratio,
    }
}

/// Minimum baseline tilt (degrees) before OCR checks whether a readable page is skewed.
pub const MIN_TILT_DEGREES: f64 = 2.0;

/// Returns the median baseline tilt in degrees when horizontal multi-word lines
/// consistently lean in the same direction by at least `MIN_TILT_DEGREES`
/// (>= 75% dominant sign agreement and >= 75% within ±2 deg of the median).
/// Straight pages, opposing spreads, slanted headings, scattered map labels,
/// and sideways captions exit without allocating or triggering whole-page deskew.
pub fn tilted_baseline_degrees(pages: &[Page]) -> Option<f64> {
    // tan(2.0 deg) ≈ 0.03492
    const MIN_SLOPE: f64 = 0.034_92;
    let mut total_lines = 0usize;
    let mut pos_tilted = 0usize;
    let mut neg_tilted = 0usize;
    let mut max_words = 0usize;
    for line in pages.iter().flat_map(Page::lines) {
        if matches!(line.text_angle, Some(90. | 270.)) || line.words.len() < 2 {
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
        if baseline.slope >= MIN_SLOPE {
            pos_tilted += 1;
        } else if baseline.slope <= -MIN_SLOPE {
            neg_tilted += 1;
        }
    }
    let dominant = pos_tilted.max(neg_tilted);
    if total_lines == 0 || (total_lines == 1 && max_words < 4) || dominant * 4 < total_lines * 3 {
        return None;
    }
    let mut angles: Vec<f64> = pages
        .iter()
        .flat_map(Page::lines)
        .filter(|line| !matches!(line.text_angle, Some(90. | 270.)) && line.words.len() >= 2)
        .filter_map(|line| line.baseline.map(|b| b.slope))
        .filter(|s| s.is_finite())
        .map(|s| s.atan().to_degrees())
        .collect();
    if angles.is_empty() {
        return None;
    }
    angles.sort_by(f64::total_cmp);
    let mid = angles.len() / 2;
    let med = if angles.len() % 2 == 1 {
        angles[mid]
    } else {
        0.5 * (angles[mid - 1] + angles[mid])
    };
    if !(MIN_TILT_DEGREES..=20.0).contains(&med.abs()) {
        return None;
    }
    let consistent = angles.iter().filter(|&&a| (a - med).abs() <= 2.0).count();
    (consistent * 4 >= angles.len() * 3).then_some(med)
}

/// Slope ceiling (`tan(1.5 deg)`) for treating a horizontal line as level.
const MAX_STRAIGHT_SLOPE: f64 = 0.026_186;

/// Returns true when horizontal multi-word lines consistently lie within
/// ±1.5 deg of level (>= 2 lines, >= 75% flat). Allocates nothing.
pub fn has_straight_baselines(pages: &[Page]) -> bool {
    let mut total_lines = 0usize;
    let mut flat_lines = 0usize;
    for line in pages.iter().flat_map(Page::lines) {
        if matches!(line.text_angle, Some(90. | 270.)) || line.words.len() < 2 {
            continue;
        }
        let Some(baseline) = line.baseline else {
            continue;
        };
        if !baseline.slope.is_finite() {
            continue;
        }
        total_lines += 1;
        if baseline.slope.abs() < MAX_STRAIGHT_SLOPE {
            flat_lines += 1;
        }
    }
    total_lines >= 2 && flat_lines * 4 >= total_lines * 3
}

/// Decides whether page-geometry resolution should run a raster skew scan
/// after Reading 1.
///
/// Single owner of the straight-page fast path:
/// - Consistently tilted baselines always trigger a skew check.
/// - Clearly readable straight pages always skip.
/// - Falsely quarter-turned pages whose first reading looks upside-down
///   (`may_be_upside_down`) or sideways (`readability(pages).clearly_readable()`)
///   with no tilted baselines skip skew and go straight to upright fallback.
/// - Straight 180-deg upside-down pages with flat baselines skip skew and go
///   straight to the 180-deg flip.
/// - Straight degraded pages with abundant readable text on flat baselines
///   skip skew.
pub fn should_check_skew(
    pages: &[Page],
    first_deskew: &DeskewReadability,
    baseline_tilt: Option<f64>,
    rotated: bool,
    allow_orientation_retry: bool,
    allow_upside_down_retry: bool,
) -> bool {
    if baseline_tilt.is_some() {
        return true;
    }
    if first_deskew.clearly_readable() {
        return false;
    }
    if allow_orientation_retry
        && rotated
        && (first_deskew.letters.may_be_upside_down() || readability(pages).clearly_readable())
    {
        return false;
    }
    if has_straight_baselines(pages) {
        if allow_orientation_retry
            && allow_upside_down_retry
            && first_deskew.letters.may_be_upside_down()
        {
            return false;
        }
        let readable_straight_letters = first_deskew.letters.letter_chars >= 40
            && first_deskew.letters.weighted_conf >= 65.0
            && first_deskew.letters.letter_ratio >= 0.70;
        let readable_straight_alnum = first_deskew.alnum_chars >= 40
            && first_deskew.alnum_weighted_conf >= 70.0
            && first_deskew.alnum_ratio >= 0.65;
        if readable_straight_letters || readable_straight_alnum {
            return false;
        }
    }
    true
}

/// Accept a straightened reading when it is clearly readable and either beats
/// the original reading, recovers a collapsed page without dropping confidence,
/// or preserves text quantity and quality on a page whose line baselines agreed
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
    if !first.clearly_readable()
        && straight.letter_chars >= first.letter_chars
        && straight.quality_score > first.quality_score * 1.25
        && (first.letter_chars < 12 || straight.weighted_conf >= first.weighted_conf - 5.0)
    {
        return true;
    }
    baseline_agreed
        && (straight.letter_chars + 1 >= first.letter_chars
            || straight.letter_chars * 50 >= first.letter_chars * 49)
        && straight.weighted_conf >= first.weighted_conf - 1.0
        && straight.quality_score >= first.quality_score * 0.98
}

/// Like [`prefers_deskewed`], but also handles numeric and mixed tables without
/// ever downgrading a clearly readable prose page into a non-prose reading.
pub fn prefers_deskewed_reading(
    first: &DeskewReadability,
    straight: &DeskewReadability,
    baseline_agreed: bool,
) -> bool {
    if prefers_deskewed(&first.letters, &straight.letters, baseline_agreed) {
        return true;
    }
    if first.letters.clearly_readable() || !straight.clearly_readable_alnum() {
        return false;
    }
    if straight.alnum_quality_score > first.alnum_quality_score * 1.15
        && straight.alnum_weighted_conf >= first.alnum_weighted_conf + 5.0
    {
        return true;
    }
    if !first.clearly_readable()
        && straight.alnum_chars >= first.alnum_chars
        && straight.alnum_quality_score > first.alnum_quality_score * 1.25
        && (first.alnum_chars < 12
            || straight.alnum_weighted_conf >= first.alnum_weighted_conf - 5.0)
    {
        return true;
    }
    baseline_agreed
        && (straight.alnum_chars + 1 >= first.alnum_chars
            || straight.alnum_chars * 50 >= first.alnum_chars * 49)
        && straight.alnum_weighted_conf >= first.alnum_weighted_conf - 1.0
        && straight.alnum_quality_score >= first.alnum_quality_score * 0.98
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

    fn line_with_slope(words: &[&str], deg: f64, text_angle: Option<f64>) -> Line {
        let bbox = [10., 10., 200., 30.];
        Line {
            kind: "line".into(),
            bbox,
            text_angle,
            baseline: Some(Baseline {
                slope: deg.to_radians().tan(),
                intercept: 0.0,
            }),
            words: words
                .iter()
                .map(|w| Word {
                    text: (*w).into(),
                    bbox,
                    confidence: 95.0,
                    ..Word::default()
                })
                .collect(),
            ..Line::default()
        }
    }

    fn page_with_lines(lines: Vec<Line>) -> [Page; 1] {
        [Page {
            blocks: vec![Block {
                paragraphs: vec![Paragraph {
                    lines,
                    ..Paragraph::default()
                }],
                ..Block::default()
            }],
            ..Page::default()
        }]
    }

    #[test]
    fn tilted_baseline_rejects_opposing_spread_slanted_heading_and_scattered_angles() {
        let w = &["alpha", "beta", "gamma"];
        // Opposing two-page spread: left -4 deg, right +4 deg.
        let spread = page_with_lines(vec![
            line_with_slope(w, -4.0, None),
            line_with_slope(w, -4.0, None),
            line_with_slope(w, 4.0, None),
            line_with_slope(w, 4.0, None),
        ]);
        assert_eq!(tilted_baseline_degrees(&spread), None);

        // Half-tilted spread: left 0 deg, right +5 deg.
        let half_spread = page_with_lines(vec![
            line_with_slope(w, 0.0, None),
            line_with_slope(w, 0.0, None),
            line_with_slope(w, 5.0, None),
            line_with_slope(w, 5.0, None),
        ]);
        assert_eq!(tilted_baseline_degrees(&half_spread), None);

        // One straight body line + one slanted decorative heading.
        let slanted_heading = page_with_lines(vec![
            line_with_slope(w, 0.0, None),
            line_with_slope(w, 8.0, None),
        ]);
        assert_eq!(tilted_baseline_degrees(&slanted_heading), None);

        // Scattered map labels with inconsistent positive angles.
        let map_labels = page_with_lines(vec![
            line_with_slope(w, 3.0, None),
            line_with_slope(w, 8.0, None),
            line_with_slope(w, 15.0, None),
        ]);
        assert_eq!(tilted_baseline_degrees(&map_labels), None);

        // Sideways lines (90/270 deg) must not trigger whole-page deskew.
        let sideways = page_with_lines(vec![
            line_with_slope(w, 0.0, None),
            line_with_slope(w, 6.0, Some(90.0)),
            line_with_slope(w, 6.0, Some(270.0)),
            line_with_slope(w, 6.0, Some(90.0)),
        ]);
        assert_eq!(tilted_baseline_degrees(&sideways), None);
    }

    #[test]
    fn prefers_deskewed_rejects_ten_percent_loss_and_recovers_collapsed_high_conf() {
        let first_good = Readability {
            letter_chars: 100,
            letter_ratio: 1.0,
            weighted_conf: 95.0,
            quality_score: 95.0,
        };
        let straight_worse = Readability {
            letter_chars: 90,
            letter_ratio: 1.0,
            weighted_conf: 93.5,
            quality_score: 84.15,
        };
        assert!(
            !prefers_deskewed(&first_good, &straight_worse, true),
            "must not accept 10% letter loss on an already readable page"
        );

        let first_collapsed = Readability {
            letter_chars: 10,
            letter_ratio: 1.0,
            weighted_conf: 95.0,
            quality_score: 9.5,
        };
        let straight_recovered = Readability {
            letter_chars: 300,
            letter_ratio: 1.0,
            weighted_conf: 95.0,
            quality_score: 285.0,
        };
        assert!(
            prefers_deskewed(&first_collapsed, &straight_recovered, false),
            "must accept huge recovery on a collapsed page even when stray words had 95% conf"
        );
    }

    #[test]
    fn tilted_baseline_accepts_consistent_tilted_page_and_computes_true_median() {
        let w = &["alpha", "beta", "gamma"];
        let page = page_with_lines(vec![
            line_with_slope(w, 6.0, None),
            line_with_slope(w, 6.4, None),
            line_with_slope(w, 6.8, None),
            line_with_slope(w, 7.2, None),
        ]);
        let med = tilted_baseline_degrees(&page).expect("consistent 4-line tilt");
        assert!((med - 6.6).abs() < 1e-6, "got {med}");
    }

    #[test]
    fn deskew_readability_handles_straight_and_tilted_numeric_tables_without_downgrading_prose() {
        let table = [Page {
            blocks: vec![block("2026 $12.50 34.00 46.50 98.75", 92., None)],
            ..Page::default()
        }];
        let table_score = horizontal_deskew_readability(&table);
        assert!(
            table_score.clearly_readable(),
            "straight numeric table should be clearly readable and skip skew scan"
        );

        let collapsed = [Page {
            blocks: vec![block("12", 95., None)],
            ..Page::default()
        }];
        let collapsed_score = horizontal_deskew_readability(&collapsed);
        assert!(!collapsed_score.clearly_readable());
        assert!(prefers_deskewed_reading(
            &collapsed_score,
            &table_score,
            false
        ));

        // Readable prose must never be downgraded to a numeric-only reading.
        let prose = [Page {
            blocks: vec![block("clear archive paragraphs stay intact", 95., None)],
            ..Page::default()
        }];
        let prose_score = horizontal_deskew_readability(&prose);
        assert!(!prefers_deskewed_reading(&prose_score, &table_score, true));
    }

    #[test]
    fn inverse_deskew_bounded_maps_corners_inside_canvas_and_inverts_accurately() {
        let (dw, dh, inv, scale) =
            inverse_deskew_bounded(5_100., 6_600., 12.0, 32_767., 45_000_000.)
                .expect("bounded 600 DPI deskew");
        assert!(dw <= 32_767. && dh <= 32_767.);
        assert!(dw * dh <= 45_000_000.);
        assert!((0.9..1.0).contains(&scale));
        // Center of destination must map to exact center of source.
        let [a, b, c, d, e, f] = inv;
        let sx = a * (dw * 0.5) + c * (dh * 0.5) + e;
        let sy = b * (dw * 0.5) + d * (dh * 0.5) + f;
        assert!((sx - 2_550.).abs() < 1e-6 && (sy - 3_300.).abs() < 1e-6);
        // Angle of inverse linear part must equal +12.0 deg clockwise.
        assert!((b.atan2(a).to_degrees() - 12.0).abs() < 1e-6);
        assert!(((a.hypot(b)) * scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn should_check_skew_skips_straight_falsely_turned_and_upside_down_pages() {
        let w = &["alpha", "beta", "gamma", "delta"];
        let flat_line = |conf: f64| Line {
            kind: "line".into(),
            bbox: [10., 10., 200., 30.],
            baseline: Some(Baseline {
                slope: 0.2_f64.to_radians().tan(),
                intercept: 0.0,
            }),
            words: w
                .iter()
                .map(|word| Word {
                    text: (*word).into(),
                    bbox: [10., 10., 50., 30.],
                    confidence: conf,
                    ..Word::default()
                })
                .collect(),
            ..Line::default()
        };

        // 1. Clean straight page skips.
        let clean = page_with_lines(vec![flat_line(94.0), flat_line(92.0)]);
        let clean_score = horizontal_deskew_readability(&clean);
        assert!(!should_check_skew(
            &clean,
            &clean_score,
            tilted_baseline_degrees(&clean),
            false,
            true,
            true,
        ));

        // 2. Falsely turned 180-deg straight page (low-conf letters, no tilted baseline) skips.
        let falsely_turned_180 = page_with_lines(vec![flat_line(16.7), flat_line(18.0)]);
        let ft180_score = horizontal_deskew_readability(&falsely_turned_180);
        assert!(ft180_score.letters.may_be_upside_down());
        assert!(!should_check_skew(
            &falsely_turned_180,
            &ft180_score,
            tilted_baseline_degrees(&falsely_turned_180),
            true,
            true,
            true,
        ));

        // 3. Falsely turned 90/270-deg straight page (crisp vertical text) skips.
        let falsely_turned_90 = [Page {
            blocks: vec![block("clear upright archive lines", 95.0, Some(90.0))],
            ..Page::default()
        }];
        let ft90_score = horizontal_deskew_readability(&falsely_turned_90);
        assert_eq!(ft90_score.letters.letter_chars, 0);
        assert!(!should_check_skew(
            &falsely_turned_90,
            &ft90_score,
            tilted_baseline_degrees(&falsely_turned_90),
            true,
            true,
            true,
        ));

        // 4. Straight 180-deg upside-down page with flat baselines skips skew for 180-deg flip.
        assert!(!should_check_skew(
            &falsely_turned_180,
            &ft180_score,
            None,
            false,
            true,
            true,
        ));

        // 5. Straight degraded page with abundant readable text on flat baselines skips.
        let degraded = page_with_lines(vec![flat_line(72.0), flat_line(74.0), flat_line(71.0)]);
        let deg_score = horizontal_deskew_readability(&degraded);
        assert!(!deg_score.clearly_readable());
        assert!(!should_check_skew(
            &degraded,
            &deg_score,
            tilted_baseline_degrees(&degraded),
            false,
            true,
            true,
        ));

        // 6. Tilted baselines always check skew even when readable or turned.
        let tilted = page_with_lines(vec![
            line_with_slope(w, 5.0, None),
            line_with_slope(w, 5.1, None),
            line_with_slope(w, 4.9, None),
        ]);
        let tilted_score = horizontal_deskew_readability(&tilted);
        assert!(should_check_skew(
            &tilted,
            &tilted_score,
            tilted_baseline_degrees(&tilted),
            false,
            true,
            true,
        ));
        assert!(should_check_skew(
            &tilted,
            &tilted_score,
            tilted_baseline_degrees(&tilted),
            true,
            true,
            true,
        ));

        // 7. Collapsed page (upright or turned) still checks skew.
        let collapsed = [Page::default()];
        let col_score = horizontal_deskew_readability(&collapsed);
        assert!(should_check_skew(
            &collapsed, &col_score, None, false, true, true
        ));
        assert!(should_check_skew(
            &collapsed, &col_score, None, true, true, true
        ));
    }
}
