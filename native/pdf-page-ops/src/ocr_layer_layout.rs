//! Word-frame and upright line vertical-band layout for structured OCR layers.
//!
//! Aligns multi-word upright OCR lines to a uniform vertical band (`Tf` and
//! vertical origin) while preserving each word's horizontal ink span, tracking
//! skewed baselines in stepped horizontal runs, keeping tight italic gaps inline
//! for PDF.js, and isolating vertical outliers (such as drop caps and floating
//! speckles) from neighbor rows.

use super::{
    actual_text_utf16be, encode_companion_cids, number_object, utf16be, word_has_astral,
    LayerContent, OcrPageFonts, OcrStructuredLine, OcrStructuredWord, MIN_OCR_SHOW_NUMBER,
    OCR_FONT_ADVANCE, OCR_FONT_ASCENT, OCR_FONT_DESCENT,
};
use crate::Result;
use lopdf::{content::Operation as ContentOperation, dictionary, Object, StringFormat};

/// The share of a box's extent a fitted word keeps at least, when a turned
/// box is too short to hold the word's run and height.
const MIN_FIT_SHARE: f64 = 0.25;
/// Maximum height ratio above a line's reference word height before a word is
/// treated as a vertical outlier (such as a multi-line drop cap) and keeps its
/// own ink box instead of inflating the rest of the line.
const MAX_LINE_BAND_WORD_HEIGHT_RATIO: f64 = 2.4;
/// Maximum vertical distance (in multiples of reference word height) from the
/// line's median vertical center for a word to join the shared line band.
const MAX_WORD_CENTER_OFFSET_RATIO: f64 = 1.0;
/// Maximum baseline slope (|dy/dx|, ~14 degrees) trusted when projecting words
/// onto a skewed upright line's baseline.
const MAX_TRUSTED_BASELINE_SLOPE: f64 = 0.25;
/// Maximum baseline vertical drift across a line (as a share of line band
/// height) that collapses to one flat horizontal band so PDF.js merges the
/// line into a single span.
const FLAT_BASELINE_DRIFT_RATIO: f64 = 0.25;
/// Vertical quantization step (as a share of line band height) for sloped
/// upright lines. Exceeds PDF.js's 0.25 `VERTICAL_SHIFT_RATIO` so PDF.js
/// flushes a new horizontal span instead of accumulating tens of pixels of
/// vertical drift inside one horizontal span.
const SLOPED_VERTICAL_STEP_RATIO: f64 = 0.30;
/// Minimum horizontal gap (as a share of `Tf` font size) between adjacent LTR
/// words on a shared upright band so PDF.js merges the space inline
/// (`SPACE_IN_FLOW_MIN_FACTOR = 0.102`) instead of emitting an unscaled
/// standalone space span that overlaps the following word.
const MIN_INLINE_SPACE_GAP_RATIO: f64 = 0.11;
/// Target maximum effective horizontal gap (as a share of `Tf` font size)
/// inside an upright inline run so PDF.js merges wider normal/justified spaces
/// inline (`SPACE_IN_FLOW_MAX_FACTOR = 0.60`) via a uniform run-wide `Tm`
/// horizontal advance scale compensated in `Tz` (leaving each word's rendered
/// `Trm` and glyph box unchanged).
const MAX_INLINE_SPACE_GAP_RATIO: f64 = 0.55;
/// Maximum inter-word gap (as a share of `Tf` font size) still treated as an
/// inline word space rather than a column or tab separation.
const MAX_INLINE_WORD_GAP_RATIO: f64 = 2.0;
/// Upper bound on a run's `Tm` horizontal advance scale (`2.0 / 0.55 ≈ 3.64`).
const MAX_HORIZONTAL_ADVANCE_SCALE: f64 = 3.65;
/// Minimum fraction of a word's horizontal width preserved when trimming its
/// right edge to open an inline space gap.
const MIN_WORD_LENGTH_AFTER_GAP_TRIM_RATIO: f64 = 0.50;
/// Maximum ratio of the unified band height to the tallest core word height.
/// Guards against inflating a skewed line that has no usable baseline.
const MAX_LINE_BAND_TO_WORD_RATIO: f64 = 2.0;

/// A word fitted to its box: where its glyph box starts (the descent line's
/// start), the run's direction and up axes, its length, its height, and its
/// horizontal `Tm` advance scale (compensated in `Tz` so `Trm` is invariant).
pub(crate) struct WordFrame {
    pub(crate) start: (f64, f64),
    pub(crate) along: (f64, f64),
    pub(crate) up: (f64, f64),
    pub(crate) length: f64,
    pub(crate) height: f64,
    pub(crate) advance_scale: f64,
}

#[derive(Clone, Copy)]
struct UprightBandPlacement {
    bottom: f64,
    height: f64,
}

#[derive(Clone, Copy)]
pub(crate) struct LineRowEdge {
    left: f64,
    right: f64,
    origin_x: f64,
    slope: f64,
    rel_y: f64,
}

impl LineRowEdge {
    fn overlaps_horizontally(&self, bbox: [f64; 4]) -> bool {
        self.left < bbox[2] && bbox[0] < self.right
    }

    fn y_at(&self, x: f64) -> f64 {
        self.rel_y + self.slope * (x.clamp(self.left, self.right) - self.origin_x)
    }
}

struct UprightBandCandidate {
    slope: f64,
    core: Vec<bool>,
    min_rel_top: f64,
    band_rel_bottom: f64,
    max_rel_bottom: f64,
    band_height: f64,
    min_mid_x: f64,
    drift: f64,
}

/// The direction in the layer's text space of a line turned `degrees`
/// counterclockwise in the raster, whose pixels the layer scales by `scale`;
/// exact at quarter turns.
fn line_axes(degrees: f64, scale: (f64, f64)) -> (f64, f64) {
    let quarter = degrees / 90.0;
    let (cos, sin) = if quarter.fract() == 0.0 {
        match quarter.rem_euclid(4.0) as i64 {
            0 => (1.0, 0.0),
            1 => (0.0, 1.0),
            2 => (-1.0, 0.0),
            _ => (0.0, -1.0),
        }
    } else {
        let (sin, cos) = degrees.to_radians().sin_cos();
        (cos, sin)
    };
    let (x, y) = (cos * scale.0, sin * scale.1);
    let length = x.hypot(y);
    (x / length, y / length)
}

/// Fits a word's run to its ink box in text space (the displayed page's
/// points, y up), given in points from the top. An upright line keeps the box
/// exactly: the run spans its width and the glyph box its height. A line its
/// text angle turns by `axes` fits the turned rectangle whose bounding box is
/// the word's box, so the run follows the line. When no such rectangle keeps a
/// quarter of the box's extent each way, the rectangle that keeps it shrinks
/// about the box's centre until its bounding box fits the word's box.
fn fit_word(bbox: [f64; 4], page_height: f64, axes: (f64, f64)) -> WordFrame {
    let [left, top, right, bottom] = bbox;
    let (width, height) = (right - left, bottom - top);
    let low = (left, page_height - bottom);
    let (cos, sin) = axes;
    let along = (cos, sin);
    let up = (-sin, cos);
    let (major, minor, extent_along, extent_across) = if cos.abs() >= sin.abs() {
        (cos.abs(), sin.abs(), width, height)
    } else {
        (sin.abs(), cos.abs(), height, width)
    };
    let determinant = major * major - minor * minor;
    let run_height = if determinant > 1e-6 {
        (major * extent_across - minor * extent_along) / determinant
    } else {
        0.0
    }
    .max(extent_across * MIN_FIT_SHARE);
    let length = ((extent_along - minor * run_height) / major).max(extent_along * MIN_FIT_SHARE);
    let envelope = |length: f64, run_height: f64| {
        (
            length * cos.abs() + run_height * sin.abs(),
            length * sin.abs() + run_height * cos.abs(),
        )
    };
    let (envelope_width, envelope_height) = envelope(length, run_height);
    let shrink = (width / envelope_width)
        .min(height / envelope_height)
        .min(1.0);
    let (length, run_height) = (length * shrink, run_height * shrink);
    let (envelope_width, envelope_height) = envelope(length, run_height);
    let corners = [
        (0.0, 0.0),
        (length * along.0, length * along.1),
        (run_height * up.0, run_height * up.1),
        (
            length * along.0 + run_height * up.0,
            length * along.1 + run_height * up.1,
        ),
    ];
    let min_x = corners
        .iter()
        .map(|corner| corner.0)
        .fold(f64::INFINITY, f64::min);
    let min_y = corners
        .iter()
        .map(|corner| corner.1)
        .fold(f64::INFINITY, f64::min);
    WordFrame {
        start: (
            low.0 - min_x + (width - envelope_width).max(0.0) / 2.0,
            low.1 - min_y + (height - envelope_height).max(0.0) / 2.0,
        ),
        along,
        up,
        length,
        height: run_height,
        advance_scale: 1.0,
    }
}

fn median_f64(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) * 0.5
    } else {
        values[mid]
    })
}

/// Estimates the top edge of `line`'s body words along its validated baseline
/// slope so the preceding line can detect words (such as drop caps) intruding
/// into it.
fn neighbor_top_edge(line: &OcrStructuredLine) -> Option<LineRowEdge> {
    if line.text_angle.is_some_and(|angle| angle % 360.0 != 0.0) || line.words.is_empty() {
        return None;
    }
    if let Some(candidate) = select_upright_band_candidate(line, None, None) {
        return Some(LineRowEdge {
            left: line.bbox[0],
            right: line.bbox[2],
            origin_x: line.bbox[0],
            slope: candidate.slope,
            rel_y: candidate.min_rel_top,
        });
    }
    // Without a validated shared band, do not extrapolate an unvalidated
    // baseline slope; keep body words while rejecting oversized and floating
    // vertical outliers.
    let ref_height = reference_word_height(&line.words);
    let height_ok = |word: &OcrStructuredWord| {
        !ref_height
            .is_some_and(|h| (word.bbox[3] - word.bbox[1]) > h * MAX_LINE_BAND_WORD_HEIGHT_RATIO)
    };
    let mut alnum_centers: Vec<f64> = line
        .words
        .iter()
        .filter(|word| height_ok(word) && word.text.chars().any(char::is_alphanumeric))
        .map(|word| (word.bbox[1] + word.bbox[3]) * 0.5)
        .collect();
    let med_center = if alnum_centers.is_empty() {
        let mut centers: Vec<f64> = line
            .words
            .iter()
            .filter(|word| height_ok(word))
            .map(|word| (word.bbox[1] + word.bbox[3]) * 0.5)
            .collect();
        median_f64(&mut centers)
    } else {
        median_f64(&mut alnum_centers)
    };
    let mut min_top = f64::INFINITY;
    for word in &line.words {
        if !height_ok(word) {
            continue;
        }
        if let (Some(h), Some(center)) = (ref_height, med_center) {
            let word_center = (word.bbox[1] + word.bbox[3]) * 0.5;
            if (word_center - center).abs() > h * MAX_WORD_CENTER_OFFSET_RATIO {
                continue;
            }
        }
        min_top = min_top.min(word.bbox[1]);
    }
    if !min_top.is_finite() {
        return None;
    }
    Some(LineRowEdge {
        left: line.bbox[0],
        right: line.bbox[2],
        origin_x: line.bbox[0],
        slope: 0.0,
        rel_y: min_top,
    })
}

fn reference_word_height(words: &[OcrStructuredWord]) -> Option<f64> {
    let mut alnum_words: Vec<(f64, usize)> = words
        .iter()
        .filter_map(|word| {
            let alnum_count = word.text.chars().filter(|ch| ch.is_alphanumeric()).count();
            (alnum_count > 0).then_some((word.bbox[3] - word.bbox[1], alnum_count))
        })
        .collect();
    if alnum_words.is_empty() {
        let mut all_heights: Vec<f64> = words
            .iter()
            .map(|word| word.bbox[3] - word.bbox[1])
            .collect();
        all_heights.sort_by(f64::total_cmp);
        return all_heights
            .get(all_heights.len() / 2)
            .copied()
            .filter(|height| *height > 0.0);
    }
    alnum_words.sort_by(|left, right| left.0.total_cmp(&right.0));
    let height = if alnum_words.len() == 2 {
        let (short_height, short_alnum) = alnum_words[0];
        let (tall_height, _) = alnum_words[1];
        if tall_height > short_height * MAX_LINE_BAND_WORD_HEIGHT_RATIO {
            if short_alnum >= 2 {
                short_height
            } else {
                // Ambiguous 2-word height mismatch (e.g. drop cap beside a
                // 1-char body word): retain individual boxes instead of
                // inflating the shorter word.
                return None;
            }
        } else {
            tall_height
        }
    } else {
        alnum_words[alnum_words.len() / 2].0
    };
    (height > 0.0).then_some(height)
}

fn evaluate_upright_band(
    line: &OcrStructuredLine,
    height_ok: &[bool],
    ref_height: f64,
    slope: f64,
    prev_bottom_edge: Option<LineRowEdge>,
    next_top_edge: Option<LineRowEdge>,
) -> Option<UprightBandCandidate> {
    let line_left = line.bbox[0];
    let mut centers = Vec::with_capacity(line.words.len());
    let mut rel_tops = Vec::with_capacity(line.words.len());
    let mut rel_bottoms = Vec::with_capacity(line.words.len());
    for (word, &ok) in line.words.iter().zip(height_ok) {
        if !ok {
            continue;
        }
        let mid_x = (word.bbox[0] + word.bbox[2]) * 0.5;
        let offset = slope * (mid_x - line_left);
        let rel_top = word.bbox[1] - offset;
        let rel_bottom = word.bbox[3] - offset;
        rel_tops.push(rel_top);
        rel_bottoms.push(rel_bottom);
        centers.push((rel_top + rel_bottom) * 0.5);
    }
    if centers.len() < 2 {
        return None;
    }
    let med_center = median_f64(&mut centers)?;
    let med_top = median_f64(&mut rel_tops)?;
    let med_bottom = median_f64(&mut rel_bottoms)?;

    let line_mid_x = (line.bbox[0] + line.bbox[2]) * 0.5;
    let line_mid_offset = slope * (line_mid_x - line_left);
    let check_prev = prev_bottom_edge.filter(|edge| {
        edge.overlaps_horizontally(line.bbox) && med_top + line_mid_offset >= edge.y_at(line_mid_x)
    });
    let check_next = next_top_edge.filter(|edge| {
        edge.overlaps_horizontally(line.bbox)
            && med_bottom + line_mid_offset <= edge.y_at(line_mid_x)
    });

    let mut core = vec![false; line.words.len()];
    let mut core_count = 0usize;
    let mut min_rel_top = f64::INFINITY;
    let mut max_rel_bottom = f64::NEG_INFINITY;
    let mut max_core_word_height = 0.0f64;
    let mut min_mid_x = f64::INFINITY;
    let mut max_mid_x = f64::NEG_INFINITY;
    let mut core_alnum_rel_bottoms = Vec::with_capacity(line.words.len());

    for (index, (word, &ok)) in line.words.iter().zip(height_ok).enumerate() {
        if !ok {
            continue;
        }
        let mid_x = (word.bbox[0] + word.bbox[2]) * 0.5;
        let offset = slope * (mid_x - line_left);
        let rel_top = word.bbox[1] - offset;
        let rel_bottom = word.bbox[3] - offset;
        let rel_center = (rel_top + rel_bottom) * 0.5;
        if (rel_center - med_center).abs() > ref_height * MAX_WORD_CENTER_OFFSET_RATIO {
            continue;
        }
        // Exclude words (such as drop caps) that intrude into an adjacent row
        // while the line's body sits clear of that row.
        if check_prev.is_some_and(|edge| word.bbox[1] < edge.y_at(mid_x))
            || check_next.is_some_and(|edge| word.bbox[3] > edge.y_at(mid_x))
        {
            continue;
        }
        core[index] = true;
        core_count += 1;
        min_rel_top = min_rel_top.min(rel_top);
        max_rel_bottom = max_rel_bottom.max(rel_bottom);
        max_core_word_height = max_core_word_height.max(word.bbox[3] - word.bbox[1]);
        min_mid_x = min_mid_x.min(mid_x);
        max_mid_x = max_mid_x.max(mid_x);
        if word.text.chars().any(char::is_alphanumeric) {
            core_alnum_rel_bottoms.push(rel_bottom);
        }
    }

    let full_height = max_rel_bottom - min_rel_top;
    if core_count < 2
        || !(full_height > 0.0 && full_height <= max_core_word_height * MAX_LINE_BAND_TO_WORD_RATIO)
    {
        return None;
    }

    // Anchor the line band bottom at the typographical baseline (hOCR baseline
    // when sane inside the line, else the median alphanumeric word bottom)
    // rather than the deepest descender. PDF.js places `TextLayer` spans at
    // `baseline - 0.8 * Tf .. baseline + 0.2 * Tf`, so anchoring at the
    // descender bottom double-counts descenders and shifts selection downward.
    let min_sane_bottom = min_rel_top + ref_height * 0.5;
    let baseline_rel_bottom = line
        .baseline
        .filter(|baseline| baseline.slope.abs() <= MAX_TRUSTED_BASELINE_SLOPE)
        .map(|baseline| {
            line.bbox[3] + baseline.intercept + (baseline.slope - slope) * (line_mid_x - line_left)
        })
        .filter(|&y| y >= min_sane_bottom && y <= max_rel_bottom + 1.0)
        .map(|y| y.min(max_rel_bottom));
    let band_rel_bottom = baseline_rel_bottom
        .or_else(|| {
            median_f64(&mut core_alnum_rel_bottoms)
                .filter(|&y| y >= min_sane_bottom && y <= max_rel_bottom)
        })
        .unwrap_or(max_rel_bottom);
    let band_height = band_rel_bottom - min_rel_top;
    if !band_height.is_finite() || band_height <= 0.0 {
        return None;
    }

    Some(UprightBandCandidate {
        slope,
        core,
        min_rel_top,
        band_rel_bottom,
        max_rel_bottom,
        band_height,
        min_mid_x,
        drift: slope.abs() * (max_mid_x - min_mid_x),
    })
}

fn select_upright_band_candidate(
    line: &OcrStructuredLine,
    prev_bottom_edge: Option<LineRowEdge>,
    next_top_edge: Option<LineRowEdge>,
) -> Option<UprightBandCandidate> {
    if line.words.len() < 2 {
        return None;
    }
    let ref_height = reference_word_height(&line.words)?;
    let height_ok: Vec<bool> = line
        .words
        .iter()
        .map(|word| (word.bbox[3] - word.bbox[1]) <= ref_height * MAX_LINE_BAND_WORD_HEIGHT_RATIO)
        .collect();
    if height_ok.iter().filter(|&&ok| ok).count() < 2 {
        return None;
    }

    let flat = evaluate_upright_band(
        line,
        &height_ok,
        ref_height,
        0.0,
        prev_bottom_edge,
        next_top_edge,
    );
    let sloped = line
        .baseline
        .filter(|baseline| {
            baseline.slope.abs() > 0.0 && baseline.slope.abs() <= MAX_TRUSTED_BASELINE_SLOPE
        })
        .and_then(|baseline| {
            evaluate_upright_band(
                line,
                &height_ok,
                ref_height,
                baseline.slope,
                prev_bottom_edge,
                next_top_edge,
            )
        });

    match (flat, sloped) {
        (Some(flat), Some(sloped)) => {
            if sloped.drift <= FLAT_BASELINE_DRIFT_RATIO * sloped.band_height
                || flat.band_height <= sloped.band_height
            {
                Some(flat)
            } else {
                Some(sloped)
            }
        }
        (Some(flat), None) => Some(flat),
        (None, Some(sloped)) => Some(sloped),
        (None, None) => None,
    }
}

fn upright_line_word_vertical_bands(
    line: &OcrStructuredLine,
    raster_height: f64,
    prev_bottom_edge: Option<LineRowEdge>,
    next_top_edge: Option<LineRowEdge>,
) -> (
    Option<Vec<Option<UprightBandPlacement>>>,
    Option<LineRowEdge>,
) {
    let fallback_bottom_edge = || {
        let mut max_bottom = f64::NEG_INFINITY;
        for word in &line.words {
            max_bottom = max_bottom.max(word.bbox[3]);
        }
        max_bottom.is_finite().then_some(LineRowEdge {
            left: line.bbox[0],
            right: line.bbox[2],
            origin_x: line.bbox[0],
            slope: 0.0,
            rel_y: max_bottom,
        })
    };

    let Some(chosen) = select_upright_band_candidate(line, prev_bottom_edge, next_top_edge) else {
        return (None, fallback_bottom_edge());
    };

    let line_left = line.bbox[0];
    let step = chosen.band_height * SLOPED_VERTICAL_STEP_RATIO;
    let base_offset = chosen.slope * (chosen.min_mid_x - line_left);
    let placements = line
        .words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            if !chosen.core[index] {
                return None;
            }
            let mid_x = (word.bbox[0] + word.bbox[2]) * 0.5;
            let offset = if chosen.slope == 0.0 {
                0.0
            } else {
                let raw_offset = chosen.slope * (mid_x - line_left);
                ((raw_offset - base_offset) / step).round() * step + base_offset
            };
            let raw_top = chosen.min_rel_top + offset;
            let raw_bottom = chosen.band_rel_bottom + offset;
            let (bottom, height) = if chosen.band_height >= raster_height {
                (raster_height, raster_height)
            } else if raw_top < 0.0 {
                (chosen.band_height, chosen.band_height)
            } else if raw_bottom > raster_height {
                (raster_height, chosen.band_height)
            } else {
                (raw_bottom, chosen.band_height)
            };
            Some(UprightBandPlacement { bottom, height })
        })
        .collect();
    let resolved_bottom_edge = Some(LineRowEdge {
        left: line.bbox[0],
        right: line.bbox[2],
        origin_x: line_left,
        slope: chosen.slope,
        rel_y: chosen.max_rel_bottom,
    });
    (Some(placements), resolved_bottom_edge)
}

fn is_plain_ltr_bmp_word(word: &OcrStructuredWord) -> bool {
    !crate::text_layer::contains_rtl(&word.text) && !word.text.chars().any(|ch| ch as u32 > 0xFFFF)
}

fn same_vertical_band(left: UprightBandPlacement, right: UprightBandPlacement) -> bool {
    (left.bottom - right.bottom).abs() < 1e-6 && (left.height - right.height).abs() < 1e-6
}

fn band_font_size_pt(height_pt: f64) -> f64 {
    (height_pt * 1000.0 / (OCR_FONT_ASCENT - OCR_FONT_DESCENT)).max(0.001)
}

/// Computes a uniform horizontal `Tm` advance scale (`>= 1.0`) for each
/// contiguous run of plain LTR BMP words sharing an upright vertical band.
///
/// Compensating `Tm` horizontal scale `k` with `Tz = scale / k` leaves the
/// rendered text matrix `Trm` and every word's exact glyph box invariant while
/// scaling PDF.js's `textAdvanceScale` so normal and justified inter-word gaps
/// up to `MAX_INLINE_WORD_GAP_RATIO * Tf` fall inside PDF.js's inline merge
/// window (`<= 0.60 * Tf`) instead of emitting overlapping `" "` spans.
fn upright_run_advance_scales(
    line: &OcrStructuredLine,
    bands: &[Option<UprightBandPlacement>],
    sx: f64,
    sy: f64,
) -> Vec<f64> {
    let mut scales = vec![1.0; line.words.len()];
    let mut run_start = 0usize;
    while run_start < line.words.len() {
        let Some(start_band) = bands[run_start] else {
            run_start += 1;
            continue;
        };
        if !is_plain_ltr_bmp_word(&line.words[run_start]) {
            run_start += 1;
            continue;
        }
        let height_pt = start_band.height * sy;
        let size_pt = band_font_size_pt(height_pt);
        let mut run_end = run_start;
        let mut max_gap_pt = f64::NEG_INFINITY;
        while run_end + 1 < line.words.len() {
            let word = &line.words[run_end];
            let next_word = &line.words[run_end + 1];
            let Some(next_band) = bands[run_end + 1] else {
                break;
            };
            if !word.space_after
                || !same_vertical_band(start_band, next_band)
                || !is_plain_ltr_bmp_word(next_word)
            {
                break;
            }
            let gap_pt = (next_word.bbox[0] - word.bbox[2]) * sx;
            if gap_pt < -height_pt * 0.25 || gap_pt > size_pt * MAX_INLINE_WORD_GAP_RATIO {
                break;
            }
            max_gap_pt = max_gap_pt.max(gap_pt);
            run_end += 1;
        }
        if run_end > run_start && max_gap_pt > size_pt * MAX_INLINE_SPACE_GAP_RATIO {
            let run_scale = (max_gap_pt / (size_pt * MAX_INLINE_SPACE_GAP_RATIO))
                .clamp(1.0, MAX_HORIZONTAL_ADVANCE_SCALE);
            for scale in &mut scales[run_start..=run_end] {
                *scale = run_scale;
            }
        }
        run_start = run_end + 1;
    }
    scales
}

/// Computes the `WordFrame` for every word in `line`, along with the resolved
/// bottom edge of the line's body for row-intrusion checks on the following row.
pub(crate) fn layout_line_word_frames(
    line: &OcrStructuredLine,
    raster_height_px: f64,
    scale: (f64, f64),
    prev_bottom_edge: Option<LineRowEdge>,
    next_line: Option<&OcrStructuredLine>,
) -> (Vec<WordFrame>, Option<LineRowEdge>) {
    let (sx, sy) = scale;
    // A line keeps the upright page's axes unless it is turned: a baseline's
    // slope is Tesseract's fit to its ink, and words turned by it read worse
    // in PDF.js, Poppler and PDFKit than words that fill upright boxes.
    let axes = line_axes(line.text_angle.unwrap_or(0.0), scale);
    let page_height = raster_height_px * sy;
    let (upright_bands, next_prev_edge) = if axes == (1.0, 0.0) {
        upright_line_word_vertical_bands(
            line,
            raster_height_px,
            prev_bottom_edge,
            next_line.and_then(neighbor_top_edge),
        )
    } else {
        (None, None)
    };
    let advance_scales = upright_bands
        .as_deref()
        .map(|bands| upright_run_advance_scales(line, bands, sx, sy));
    let frames = line
        .words
        .iter()
        .enumerate()
        .map(|(word_index, word)| {
            let [left, top, right, bottom] = word.bbox;
            match upright_bands.as_ref().and_then(|bands| bands[word_index]) {
                Some(band) => {
                    let mut length = (right - left) * sx;
                    let height = band.height * sy;
                    let advance_scale = advance_scales
                        .as_ref()
                        .map_or(1.0, |scales| scales[word_index]);
                    // On tight gaps (such as italic overhang), PDF.js flushes a
                    // standalone unscaled space span when the effective gap is
                    // at or below 0.102 * fontSize. Trimming the preceding
                    // word's right edge slightly opens an inline gap while
                    // preserving exact merged line width and next-word start
                    // position.
                    if word.space_after && is_plain_ltr_bmp_word(word) {
                        if let (Some(next_word), Some(Some(next_band))) = (
                            line.words.get(word_index + 1),
                            upright_bands
                                .as_ref()
                                .and_then(|bands| bands.get(word_index + 1)),
                        ) {
                            let next_scale = advance_scales
                                .as_ref()
                                .map_or(1.0, |scales| scales[word_index + 1]);
                            if same_vertical_band(band, *next_band)
                                && (advance_scale - next_scale).abs() < 1e-9
                                && is_plain_ltr_bmp_word(next_word)
                            {
                                let gap_pt = (next_word.bbox[0] - right) * sx;
                                let size_pt = band_font_size_pt(height);
                                let min_gap_pt =
                                    size_pt * MIN_INLINE_SPACE_GAP_RATIO * advance_scale;
                                if gap_pt < min_gap_pt && gap_pt >= -height * 0.25 {
                                    let trimmed = length - (min_gap_pt - gap_pt);
                                    if trimmed >= length * MIN_WORD_LENGTH_AFTER_GAP_TRIM_RATIO
                                        && trimmed > 0.001
                                    {
                                        length = trimmed;
                                    }
                                }
                            }
                        }
                    }
                    WordFrame {
                        start: (left * sx, page_height - band.bottom * sy),
                        along: (1.0, 0.0),
                        up: (0.0, 1.0),
                        length,
                        height,
                        advance_scale,
                    }
                }
                None => fit_word(
                    [left * sx, top * sy, right * sx, bottom * sy],
                    page_height,
                    axes,
                ),
            }
        })
        .collect();
    (frames, next_prev_edge)
}

/// Draws one word. BMP-only words use Tesseract's glyphless font with one
/// UTF-16 code per advance, keeping their operations byte-stable. Words
/// containing an astral scalar use the page's compact 2-byte companion font
/// with one advance per emitted CID; mirrored RTL companion words compensate
/// each `Tf` size step with `Tz = Z * S / S_i` and wrap the word (excluding
/// trailing space) in a word-scoped `/Span /ActualText` marked-content span.
pub(crate) fn word_operations(
    word: &OcrStructuredWord,
    frame: &WordFrame,
    fonts: &OcrPageFonts,
    content: &mut LayerContent,
) -> Result<()> {
    let matrix = |direction: f64, x: f64, y: f64| {
        ContentOperation::new(
            "Tm",
            vec![
                number_object(direction * frame.along.0 * frame.advance_scale),
                number_object(direction * frame.along.1 * frame.advance_scale),
                number_object(frame.up.0),
                number_object(frame.up.1),
                number_object(x),
                number_object(y),
            ],
        )
    };
    let size =
        (frame.height * 1000.0 / (OCR_FONT_ASCENT - OCR_FONT_DESCENT)).max(MIN_OCR_SHOW_NUMBER);
    let baseline = -OCR_FONT_DESCENT * size / 1000.0;
    let origin = (
        frame.start.0 + frame.up.0 * baseline,
        frame.start.1 + frame.up.1 * baseline,
    );
    let right_to_left_letters = crate::text_layer::contains_rtl(&word.text);
    let unit = OCR_FONT_ADVANCE * size * frame.advance_scale;

    if !word_has_astral(&word.text) {
        let font = fonts
            .bmp
            .as_deref()
            .ok_or("BMP OCR font is missing for a BMP word")?;
        let glyphs = word.text.encode_utf16().count() as f64;
        let scale = (frame.length * 100_000.0 / (glyphs * unit)).max(MIN_OCR_SHOW_NUMBER);
        let text = if word.space_after {
            format!("{} ", word.text)
        } else {
            word.text.clone()
        };
        let select = |size: f64| {
            ContentOperation::new("Tf", vec![Object::Name(font.to_vec()), number_object(size)])
        };
        let show = |units: &[u16]| {
            ContentOperation::new(
                "TJ",
                vec![Object::Array(vec![Object::String(
                    utf16be(units),
                    StringFormat::Hexadecimal,
                )])],
            )
        };
        content.push(select(size))?;
        content.push(ContentOperation::new("Tz", vec![number_object(scale)]))?;
        if !right_to_left_letters {
            content.push(matrix(1.0, origin.0, origin.1))?;
            return content.push(show(&text.encode_utf16().collect::<Vec<_>>()));
        }
        let end = (
            origin.0 + frame.along.0 * frame.length,
            origin.1 + frame.along.1 * frame.length,
        );
        let advance = size * OCR_FONT_ADVANCE / 1000.0 * scale / 100.0;
        let mut index = 0;
        for character in text.chars() {
            if unicode_bidi::bidi_class(character) != unicode_bidi::BidiClass::NSM {
                content.push(select(size + (index as f64 + 1.0) * 0.001))?;
            }
            let offset = advance * index as f64;
            content.push(matrix(
                -1.0,
                end.0 - frame.along.0 * offset,
                end.1 - frame.along.1 * offset,
            ))?;
            content.push(show(character.encode_utf16(&mut [0; 2])))?;
            index += character.len_utf16();
        }
        return content.push(select(size));
    }

    let companion = fonts
        .companion
        .as_ref()
        .ok_or("Astral companion OCR font is missing for an astral word")?;
    let scalar_count = word.text.chars().count();
    let scale = (frame.length * 100_000.0 / (scalar_count as f64 * unit)).max(MIN_OCR_SHOW_NUMBER);
    let select = |size: f64| {
        ContentOperation::new(
            "Tf",
            vec![Object::Name(companion.name.clone()), number_object(size)],
        )
    };
    let show_cids = |bytes: Vec<u8>| {
        ContentOperation::new(
            "TJ",
            vec![Object::Array(vec![Object::String(
                bytes,
                StringFormat::Hexadecimal,
            )])],
        )
    };
    content.push(select(size))?;
    content.push(ContentOperation::new("Tz", vec![number_object(scale)]))?;
    if !right_to_left_letters {
        content.push(matrix(1.0, origin.0, origin.1))?;
        let trailing = word.space_after.then_some(' ');
        return content.push(show_cids(encode_companion_cids(
            &companion.codebook,
            word.text.chars().chain(trailing),
        )?));
    }

    let end = (
        origin.0 + frame.along.0 * frame.length,
        origin.1 + frame.along.1 * frame.length,
    );
    let advance = size * OCR_FONT_ADVANCE / 1000.0 * scale / 100.0;
    content.uses_actual_text = true;
    content.push(ContentOperation::new(
        "BDC",
        vec![
            Object::Name(b"Span".to_vec()),
            Object::Dictionary(dictionary! {
                "ActualText" => Object::String(
                    actual_text_utf16be(&word.text),
                    StringFormat::Hexadecimal,
                ),
                "EVBOcrWord" => true,
            }),
        ],
    ))?;

    for (index, character) in word.text.chars().enumerate() {
        if unicode_bidi::bidi_class(character) != unicode_bidi::BidiClass::NSM {
            let stepped_size = size + (index as f64 + 1.0) * 0.001;
            let compensated_scale = (scale * size / stepped_size).max(MIN_OCR_SHOW_NUMBER);
            content.push(select(stepped_size))?;
            content.push(ContentOperation::new(
                "Tz",
                vec![number_object(compensated_scale)],
            ))?;
        }
        let offset = advance * index as f64;
        content.push(matrix(
            -1.0,
            end.0 - frame.along.0 * offset,
            end.1 - frame.along.1 * offset,
        ))?;
        content.push(show_cids(encode_companion_cids(
            &companion.codebook,
            std::iter::once(character),
        )?))?;
    }
    content.push(ContentOperation::new("EMC", Vec::new()))?;
    if word.space_after {
        let stepped_size = size + (scalar_count as f64 + 1.0) * 0.001;
        let compensated_scale = (scale * size / stepped_size).max(MIN_OCR_SHOW_NUMBER);
        content.push(select(stepped_size))?;
        content.push(ContentOperation::new(
            "Tz",
            vec![number_object(compensated_scale)],
        ))?;
        let offset = advance * scalar_count as f64;
        content.push(matrix(
            -1.0,
            end.0 - frame.along.0 * offset,
            end.1 - frame.along.1 * offset,
        ))?;
        content.push(show_cids(encode_companion_cids(
            &companion.codebook,
            std::iter::once(' '),
        )?))?;
    }
    content.push(select(size))?;
    content.push(ContentOperation::new("Tz", vec![number_object(scale)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr_layer::{OcrLineBaseline, OcrTextDirection};

    fn word(text: &str, bbox: [f64; 4], space_after: bool) -> OcrStructuredWord {
        OcrStructuredWord {
            text: text.to_string(),
            bbox,
            direction: OcrTextDirection::Ltr,
            space_after,
        }
    }

    fn line_from_words(
        words: Vec<OcrStructuredWord>,
        baseline: Option<OcrLineBaseline>,
    ) -> OcrStructuredLine {
        let left = words
            .iter()
            .map(|w| w.bbox[0])
            .fold(f64::INFINITY, f64::min);
        let top = words
            .iter()
            .map(|w| w.bbox[1])
            .fold(f64::INFINITY, f64::min);
        let right = words
            .iter()
            .map(|w| w.bbox[2])
            .fold(f64::NEG_INFINITY, f64::max);
        let bottom = words
            .iter()
            .map(|w| w.bbox[3])
            .fold(f64::NEG_INFINITY, f64::max);
        OcrStructuredLine {
            bbox: [left, top, right, bottom],
            direction: OcrTextDirection::Ltr,
            baseline,
            text_angle: None,
            words,
        }
    }

    fn assert_frame_box(frame: &WordFrame, expected: [f64; 4], page_height: f64, label: &str) {
        let [left, top, right, bottom] = expected;
        assert!(
            (frame.start.0 - left).abs() < 1e-3,
            "{label} left: {} != {left}",
            frame.start.0
        );
        assert!(
            (frame.start.1 - (page_height - bottom)).abs() < 1e-3,
            "{label} bottom: {} != {}",
            frame.start.1,
            page_height - bottom
        );
        assert!(
            (frame.length - (right - left)).abs() < 1e-3,
            "{label} length: {} != {}",
            frame.length,
            right - left
        );
        assert!(
            (frame.height - (bottom - top)).abs() < 1e-3,
            "{label} height: {} != {}",
            frame.height,
            bottom - top
        );
    }

    #[test]
    fn aligns_upright_line_words_to_a_uniform_vertical_band() {
        let line = line_from_words(
            vec![
                word("Еще", [50.0, 100.0, 120.0, 132.0], true),
                word("вопрос:", [132.0, 110.0, 230.0, 142.0], true),
                word("ли", [242.0, 110.0, 275.0, 132.0], true),
                word("—", [287.0, 119.0, 320.0, 123.0], true),
                word("Вы,", [332.0, 100.0, 380.0, 138.0], false),
            ],
            Some(OcrLineBaseline {
                slope: 0.001,
                intercept: -10.0,
            }),
        );
        let (frames, _) = layout_line_word_frames(&line, 400.0, (1.0, 1.0), None, None);
        assert_eq!(frames.len(), line.words.len());
        for (entry, frame) in line.words.iter().zip(&frames) {
            assert_eq!(frame.height, frames[0].height);
            assert_eq!(frame.start.1, frames[0].start.1);
            // Anchored at cap-top (100) to typographical baseline (~132.17).
            assert_frame_box(
                frame,
                [entry.bbox[0], 100.0, entry.bbox[2], 132.165],
                400.0,
                &entry.text,
            );
        }
    }

    #[test]
    fn tracks_skewed_baseline_in_quantized_steps_and_handles_noisy_or_unbaselined_lines() {
        // 1. Skewed 3-degree upright line (~0.052 slope): words keep a constant
        //    cap-to-baseline height (32 px) stepping cleanly along the baseline.
        let slope = 0.052;
        let base_at = |x: f64| 132.0 + slope * (x - 40.0);
        let mut skewed = line_from_words(
            vec![
                word(
                    "Left",
                    [40.0, base_at(70.0) - 32.0, 100.0, base_at(70.0)],
                    true,
                ),
                word(
                    "mid",
                    [240.0, base_at(270.0) - 22.0, 300.0, base_at(270.0) + 10.0],
                    true,
                ),
                word(
                    "Right",
                    [460.0, base_at(500.0) - 32.0, 540.0, base_at(500.0)],
                    false,
                ),
            ],
            None,
        );
        skewed.baseline = Some(OcrLineBaseline {
            slope,
            intercept: 132.0 - skewed.bbox[3],
        });
        let (frames, _) = layout_line_word_frames(&skewed, 400.0, (1.0, 1.0), None, None);
        for (entry, frame) in skewed.words.iter().zip(&frames) {
            assert_eq!(frame.height, frames[0].height);
            assert!((frame.height - 32.0).abs() < 1e-2);
            assert!((frame.start.0 - entry.bbox[0]).abs() < 1e-2);
            assert!((frame.length - (entry.bbox[2] - entry.bbox[0])).abs() < 1e-2);
        }
        assert!(frames[2].start.1 < frames[0].start.1 - 15.0);

        // 2. Noisy baseline slope on a flat line falls back to the tighter flat band.
        let noisy = line_from_words(
            vec![
                word("Flat", [50.0, 100.0, 120.0, 130.0], true),
                word("line", [400.0, 100.0, 470.0, 130.0], false),
            ],
            Some(OcrLineBaseline {
                slope: 0.15,
                intercept: 0.0,
            }),
        );
        let (noisy_frames, _) = layout_line_word_frames(&noisy, 400.0, (1.0, 1.0), None, None);
        assert_frame_box(&noisy_frames[0], [50.0, 100.0, 120.0, 130.0], 400.0, "Flat");
        assert_frame_box(
            &noisy_frames[1],
            [400.0, 100.0, 470.0, 130.0],
            400.0,
            "line",
        );

        // 3. Unbaselined skewed line keeps individual word boxes.
        let unbaselined = line_from_words(
            vec![
                word("High", [50.0, 100.0, 120.0, 130.0], true),
                word("Low", [400.0, 190.0, 470.0, 220.0], false),
            ],
            None,
        );
        let (unbaselined_frames, _) =
            layout_line_word_frames(&unbaselined, 400.0, (1.0, 1.0), None, None);
        assert_frame_box(
            &unbaselined_frames[0],
            [50.0, 100.0, 120.0, 130.0],
            400.0,
            "High",
        );
        assert_frame_box(
            &unbaselined_frames[1],
            [400.0, 190.0, 470.0, 220.0],
            400.0,
            "Low",
        );
    }

    #[test]
    fn isolates_drop_caps_floating_outliers_and_clamps_sloped_neighbor_edges() {
        // 1. Oversized drop cap + floating speckle stay isolated from body words.
        let outlier_line = line_from_words(
            vec![
                word("В", [40.0, 100.0, 110.0, 220.0], true),
                word("этом", [125.0, 110.0, 195.0, 132.0], true),
                word("вопросе", [207.0, 110.0, 310.0, 142.0], true),
                word("*", [320.0, 30.0, 330.0, 40.0], true),
                word("опять", [345.0, 100.0, 420.0, 132.0], false),
            ],
            None,
        );
        let (frames, _) = layout_line_word_frames(&outlier_line, 400.0, (1.0, 1.0), None, None);
        assert_frame_box(&frames[0], [40.0, 100.0, 110.0, 220.0], 400.0, "drop cap");
        assert_frame_box(&frames[3], [320.0, 30.0, 330.0, 40.0], 400.0, "speckle");
        for idx in [1usize, 2, 4] {
            let bbox = outlier_line.words[idx].bbox;
            assert_frame_box(
                &frames[idx],
                [bbox[0], 100.0, bbox[2], 132.0],
                400.0,
                "body",
            );
        }

        // 2. Ordinary 2-line drop cap ("When") intruding into the following row
        //    keeps its own box while body words stay clear of row 2.
        let row1 = line_from_words(
            vec![
                word("When", [40.0, 100.0, 140.0, 171.0], true),
                word("people", [155.0, 120.0, 250.0, 159.0], true),
                word("speak", [265.0, 120.0, 350.0, 151.0], false),
            ],
            None,
        );
        let row2 = line_from_words(
            vec![
                word("quietly", [155.0, 169.0, 255.0, 208.0], true),
                word("here", [270.0, 169.0, 340.0, 200.0], false),
            ],
            None,
        );
        let (row1_frames, row1_edge) =
            layout_line_word_frames(&row1, 400.0, (1.0, 1.0), None, Some(&row2));
        let (row2_frames, _) = layout_line_word_frames(&row2, 400.0, (1.0, 1.0), row1_edge, None);
        assert_frame_box(&row1_frames[0], [40.0, 100.0, 140.0, 171.0], 400.0, "When");
        assert_frame_box(
            &row1_frames[1],
            [155.0, 120.0, 250.0, 155.0],
            400.0,
            "people",
        );
        assert_frame_box(
            &row1_frames[2],
            [265.0, 120.0, 350.0, 155.0],
            400.0,
            "speak",
        );
        assert_frame_box(
            &row2_frames[0],
            [155.0, 169.0, 255.0, 204.0],
            400.0,
            "quietly",
        );
        assert_frame_box(&row2_frames[1], [270.0, 169.0, 340.0, 204.0], 400.0, "here");

        // 3. Upward outlier in a following block stays isolated from the upper row.
        let upper = line_from_words(
            vec![
                word("Upper", [40.0, 60.0, 140.0, 100.0], true),
                word("row", [155.0, 60.0, 240.0, 100.0], false),
            ],
            None,
        );
        let lower = line_from_words(
            vec![
                word("*", [40.0, 93.0, 55.0, 118.0], true),
                word("Lower", [70.0, 111.0, 170.0, 150.0], true),
                word("row", [185.0, 111.0, 270.0, 142.0], false),
            ],
            None,
        );
        let (_, upper_edge) =
            layout_line_word_frames(&upper, 400.0, (1.0, 1.0), None, Some(&lower));
        let (lower_frames, _) =
            layout_line_word_frames(&lower, 400.0, (1.0, 1.0), upper_edge, None);
        assert_frame_box(&lower_frames[0], [40.0, 93.0, 55.0, 118.0], 400.0, "*");
        assert_frame_box(
            &lower_frames[1],
            [70.0, 111.0, 170.0, 146.0],
            400.0,
            "Lower",
        );
        assert_frame_box(&lower_frames[2], [185.0, 111.0, 270.0, 146.0], 400.0, "row");

        // 4. Sloped upper row clamps its edge projection to its own horizontal
        //    extent so clear words in a wider lower row stay aligned.
        let sloped_upper = line_from_words(
            vec![
                word("Short", [40.0, 60.0, 130.0, 90.0], true),
                word("upper", [145.0, 76.0, 239.0, 106.0], false),
            ],
            Some(OcrLineBaseline {
                slope: 0.1,
                intercept: -4.0,
            }),
        );
        let wide_lower = line_from_words(
            vec![
                word("many", [210.0, 130.0, 290.0, 155.0], true),
                word("people", [305.0, 125.0, 410.0, 160.0], true),
                word("read", [425.0, 130.0, 490.0, 155.0], true),
                word("Sphinx", [505.0, 125.0, 560.0, 160.0], false),
            ],
            None,
        );
        let (_, sloped_edge) =
            layout_line_word_frames(&sloped_upper, 400.0, (1.0, 1.0), None, Some(&wide_lower));
        let (wide_frames, _) =
            layout_line_word_frames(&wide_lower, 400.0, (1.0, 1.0), sloped_edge, None);
        for frame in &wide_frames {
            assert_eq!(frame.height, wide_frames[0].height);
            assert_eq!(frame.start.1, wide_frames[0].start.1);
        }

        // 5. Noisy baseline slope on a flat next row does not disable
        //    drop-cap isolation on the preceding row.
        let noisy_next = line_from_words(
            vec![
                word("alpha", [40.0, 169.0, 140.0, 208.0], true),
                word("beta", [200.0, 169.0, 300.0, 208.0], true),
                word("gamma", [400.0, 169.0, 500.0, 208.0], false),
            ],
            Some(OcrLineBaseline {
                slope: 0.15,
                intercept: 0.0,
            }),
        );
        let (noisy_row1_frames, _) =
            layout_line_word_frames(&row1, 400.0, (1.0, 1.0), None, Some(&noisy_next));
        assert_frame_box(
            &noisy_row1_frames[0],
            [40.0, 100.0, 140.0, 171.0],
            400.0,
            "When (noisy next)",
        );
        assert_frame_box(
            &noisy_row1_frames[1],
            [155.0, 120.0, 250.0, 155.0],
            400.0,
            "people (noisy next)",
        );
        assert_frame_box(
            &noisy_row1_frames[2],
            [265.0, 120.0, 350.0, 155.0],
            400.0,
            "speak (noisy next)",
        );

        // 6. A floating mark above the next row's body words does not pull the
        //    neighbor edge upward and disable drop-cap isolation.
        let upper_drop = line_from_words(
            vec![
                word("W", [40.0, 100.0, 70.0, 170.0], true),
                word("Hello", [80.0, 100.0, 150.0, 132.0], true),
                word("world", [160.0, 100.0, 240.0, 132.0], false),
            ],
            None,
        );
        let next_with_speckle = line_from_words(
            vec![
                word("next", [80.0, 150.0, 150.0, 182.0], true),
                word("line", [160.0, 150.0, 240.0, 182.0], true),
                word(".", [300.0, 120.0, 306.0, 128.0], false),
            ],
            None,
        );
        let (drop_frames, _) = layout_line_word_frames(
            &upper_drop,
            400.0,
            (1.0, 1.0),
            None,
            Some(&next_with_speckle),
        );
        assert_frame_box(&drop_frames[0], [40.0, 100.0, 70.0, 170.0], 400.0, "W");
        assert_frame_box(&drop_frames[1], [80.0, 100.0, 150.0, 132.0], 400.0, "Hello");
        assert_frame_box(
            &drop_frames[2],
            [160.0, 100.0, 240.0, 132.0],
            400.0,
            "world",
        );

        // 7. Two-word line with a drop cap beside a 1-character body word
        //    retains individual boxes instead of inflating the body word.
        let drop_pair = line_from_words(
            vec![
                word("Я", [40.0, 100.0, 110.0, 220.0], true),
                word("и", [125.0, 110.0, 145.0, 142.0], false),
            ],
            None,
        );
        let (drop_pair_frames, _) =
            layout_line_word_frames(&drop_pair, 400.0, (1.0, 1.0), None, None);
        assert_frame_box(
            &drop_pair_frames[0],
            [40.0, 100.0, 110.0, 220.0],
            400.0,
            "Я",
        );
        assert_frame_box(
            &drop_pair_frames[1],
            [125.0, 110.0, 145.0, 142.0],
            400.0,
            "и",
        );
    }

    #[test]
    fn trims_tight_italic_gap_to_keep_inline_space_without_moving_next_word() {
        let tight = line_from_words(
            vec![
                word("this", [50.0, 100.0, 130.0, 140.0], true),
                word("justified", [132.0, 100.0, 280.0, 140.0], false),
            ],
            None,
        );
        let (frames, _) = layout_line_word_frames(&tight, 400.0, (1.0, 1.0), None, None);
        let gap = frames[1].start.0 - (frames[0].start.0 + frames[0].length);
        let size = frames[0].height * 1000.0 / (OCR_FONT_ASCENT - OCR_FONT_DESCENT);
        assert!(
            gap > size * 0.105 && gap < size * 0.15,
            "gap={gap}, size={size}"
        );
        assert!((frames[0].advance_scale - 1.0).abs() < 1e-6);
        assert!((frames[1].start.0 - 132.0).abs() < 1e-3);
        assert!((frames[1].length - 148.0).abs() < 1e-3);
    }

    #[test]
    fn scales_horizontal_advance_for_justified_and_x_height_gaps_without_crossing_columns() {
        // 1. Justified line (cap-to-baseline height 44 px, gaps 42..45 px = ~1.0x size):
        //    assigns one uniform run advance_scale keeping every word's exact ink width
        //    and mapping every gap inside PDF.js's [0.102, 0.60] * fontSize inline window.
        let justified = line_from_words(
            vec![
                word("к", [1184.0, 2822.0, 1212.0, 2851.0], true),
                word("печати", [1254.0, 2821.0, 1430.0, 2851.0], true),
                word("большую", [1474.0, 2808.0, 1715.0, 2864.0], true),
                word("помощь,", [1758.0, 2821.0, 1976.0, 2860.0], true),
                word("свя-", [2021.0, 2821.0, 2123.0, 2851.0], false),
            ],
            Some(OcrLineBaseline {
                slope: 0.0,
                intercept: -13.0,
            }),
        );
        let (j_frames, _) = layout_line_word_frames(&justified, 3508.0, (0.24, 0.24), None, None);
        let j_scale = j_frames[0].advance_scale;
        assert!(j_scale > 1.5 && j_scale <= MAX_HORIZONTAL_ADVANCE_SCALE);
        let j_size = band_font_size_pt(j_frames[0].height);
        for (idx, (entry, frame)) in justified.words.iter().zip(&j_frames).enumerate() {
            assert!((frame.advance_scale - j_scale).abs() < 1e-9);
            assert!(
                (frame.length - (entry.bbox[2] - entry.bbox[0]) * 0.24).abs() < 1e-6,
                "word {idx} width changed"
            );
            if idx + 1 < j_frames.len() {
                let eff_gap =
                    (j_frames[idx + 1].start.0 - (frame.start.0 + frame.length)) / j_scale;
                assert!(
                    eff_gap > j_size * 0.105 && eff_gap <= j_size * 0.56,
                    "idx={idx} eff_gap={eff_gap} j_size={j_size}"
                );
            }
        }

        // 2. Column/tab gap (> 2.0 * size) splits runs so left/right columns keep
        //    independent advance_scale and do not collapse the tab gap.
        let columns = line_from_words(
            vec![
                word("Chapter", [40.0, 100.0, 140.0, 140.0], true),
                word("One", [156.0, 100.0, 210.0, 140.0], true),
                word("42", [500.0, 100.0, 540.0, 140.0], false),
            ],
            None,
        );
        let (c_frames, _) = layout_line_word_frames(&columns, 400.0, (1.0, 1.0), None, None);
        for frame in &c_frames {
            assert!((frame.advance_scale - 1.0).abs() < 1e-9);
        }

        // 3. Mixed wide + tight gap in one run opens the tight gap relative to the
        //    run's advance_scale so both gaps stay inside PDF.js's inline range.
        let mixed = line_from_words(
            vec![
                word("italic", [50.0, 100.0, 170.0, 140.0], true),
                word("word", [173.0, 100.0, 260.0, 140.0], true),
                word("stretched", [305.0, 100.0, 440.0, 140.0], false),
            ],
            None,
        );
        let (m_frames, _) = layout_line_word_frames(&mixed, 400.0, (1.0, 1.0), None, None);
        let m_scale = m_frames[0].advance_scale;
        assert!(m_scale > 1.8);
        let m_size = band_font_size_pt(m_frames[0].height);
        for idx in 0..2 {
            let eff_gap = (m_frames[idx + 1].start.0
                - (m_frames[idx].start.0 + m_frames[idx].length))
                / m_scale;
            assert!(
                eff_gap > m_size * 0.105 && eff_gap <= m_size * 0.56,
                "mixed idx={idx} eff_gap={eff_gap} m_size={m_size}"
            );
        }
    }
}
