use crate::engine::prepare::{analysis_target_bounds_for_size, build_analysis_image_cow};
use scan_primitives::parallel::{self, prelude::*};
use scan_primitives::{
    morphology::{open, reconstruct_binary},
    threshold::{otsu_from_histogram, threshold_global},
    BinaryImage, GrayImage,
};

const LOW_SCORE_FLOOR: f64 = 1_000.0;
const ACCEPTANCE_CONFIDENCE: f64 = 2.0;
const MAX_SKEW_DEGREES: i32 = 45;
/// Local luma transition floor used by the zero-allocation blank/smooth-page
/// pre-check. Kept below `threshold_from_histogram`'s 32-level contrast floor
/// so faint text that can pass thresholding always reaches full skew scoring.
const FAST_INK_EDGE_DELTA: u8 = 24;
/// Minimum sampled local edge transitions before allocating the 150-DPI
/// analysis image. Even a single sparse text line triggers dozens of edges,
/// while uniform, noisy, JPEG-compressed, and smoothly shaded blank pages
/// return zero without allocating or waking Rayon workers.
const FAST_INK_EDGE_MIN_HITS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeskewResult {
    pub angle_degrees: f64,
    pub confidence: f64,
    pub accepted: bool,
}

pub fn detect_skew(source: &GrayImage, dpi: f64) -> DeskewResult {
    detect_skew_excluding_in_range(source, dpi, None, 7)
}

pub fn detect_skew_in_range(source: &GrayImage, dpi: f64, max_degrees: i32) -> DeskewResult {
    detect_skew_excluding_in_range(source, dpi, None, max_degrees)
}

fn analysis_dimensions(width: usize, height: usize, dpi: f64) -> (usize, usize) {
    let (max_width, max_height) = analysis_target_bounds_for_size(width, height, dpi, 150.0);
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale =
        (width as f64 / max_width.max(1) as f64).max(height as f64 / max_height.max(1) as f64);
    let out_w = ((width as f64 / scale).round() as usize).clamp(1, width.max(1));
    let out_h = ((height as f64 / scale).round() as usize).clamp(1, height.max(1));
    (out_w, out_h)
}

fn build_analysis_from_gray_slice(
    width: usize,
    height: usize,
    gray: &[u8],
    dpi: f64,
) -> Option<GrayImage> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(gray.len()) {
        return None;
    }
    let (out_w, out_h) = analysis_dimensions(width, height, dpi);
    if out_w == width && out_h == height {
        return GrayImage::from_vec(width, height, width, gray.to_vec());
    }
    let x_ranges: Vec<(usize, usize)> = (0..out_w)
        .map(|ox| {
            let x0 = ((ox as u64 * width as u64) / out_w as u64) as usize;
            let x1 = (((ox as u64 + 1) * width as u64) / out_w as u64)
                .clamp(x0 as u64 + 1, width as u64) as usize;
            (x0, x1)
        })
        .collect();
    let mut out = GrayImage::new(out_w, out_h, 0);
    out.data_mut()
        .par_chunks_mut(out_w)
        .enumerate()
        .for_each(|(oy, out_row)| {
            let y0 = ((oy as u64 * height as u64) / out_h as u64) as usize;
            let y1 = (((oy as u64 + 1) * height as u64) / out_h as u64)
                .clamp(y0 as u64 + 1, height as u64) as usize;
            let rows = (y1 - y0) as u64;
            for (ox, target) in out_row.iter_mut().enumerate() {
                let (x0, x1) = x_ranges[ox];
                let count = rows * (x1 - x0) as u64;
                let mut sum = 0u64;
                for y in y0..y1 {
                    let row = &gray[y * width + x0..y * width + x1];
                    for &v in row {
                        sum += u64::from(v);
                    }
                }
                *target = ((sum + count / 2) / count) as u8;
            }
        });
    Some(out)
}

#[inline]
fn rgb_luma(r: u8, g: u8, b: u8) -> u8 {
    ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b) + 128) >> 8) as u8
}

fn build_analysis_from_rgb_slice(
    width: usize,
    height: usize,
    rgb: &[u8],
    dpi: f64,
) -> Option<GrayImage> {
    if width == 0
        || height == 0
        || width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len())
    {
        return None;
    }
    let (out_w, out_h) = analysis_dimensions(width, height, dpi);
    let mut out = GrayImage::new(out_w, out_h, 0);
    if out_w == width && out_h == height {
        out.data_mut()
            .par_chunks_mut(out_w)
            .enumerate()
            .for_each(|(y, out_row)| {
                let src_row = &rgb[y * width * 3..(y + 1) * width * 3];
                for (target, px) in out_row.iter_mut().zip(src_row.chunks_exact(3)) {
                    *target = rgb_luma(px[0], px[1], px[2]);
                }
            });
        return Some(out);
    }
    let x_ranges: Vec<(usize, usize)> = (0..out_w)
        .map(|ox| {
            let x0 = ((ox as u64 * width as u64) / out_w as u64) as usize;
            let x1 = (((ox as u64 + 1) * width as u64) / out_w as u64)
                .clamp(x0 as u64 + 1, width as u64) as usize;
            (x0, x1)
        })
        .collect();
    let stride = width * 3;
    out.data_mut()
        .par_chunks_mut(out_w)
        .enumerate()
        .for_each(|(oy, out_row)| {
            let y0 = ((oy as u64 * height as u64) / out_h as u64) as usize;
            let y1 = (((oy as u64 + 1) * height as u64) / out_h as u64)
                .clamp(y0 as u64 + 1, height as u64) as usize;
            let rows = (y1 - y0) as u64;
            for (ox, target) in out_row.iter_mut().enumerate() {
                let (x0, x1) = x_ranges[ox];
                let count = rows * (x1 - x0) as u64;
                let mut sum = 0u64;
                for y in y0..y1 {
                    let row = &rgb[y * stride + x0 * 3..y * stride + x1 * 3];
                    for px in row.chunks_exact(3) {
                        sum += u64::from(rgb_luma(px[0], px[1], px[2]));
                    }
                }
                *target = ((sum + count / 2) / count) as u8;
            }
        });
    Some(out)
}

fn fast_ink_probe_bounds(
    width: usize,
    height: usize,
    dpi: f64,
) -> Option<(usize, usize, usize, usize, usize, usize, usize)> {
    if width < 32 || height < 32 {
        return None;
    }
    let (out_w, out_h) = analysis_dimensions(width, height, dpi);
    let col_step = (width / out_w.max(1)).max(1);
    let row_step = ((height / out_h.max(1)).max(1) * 4).min((height / 32).max(1));
    let span = (col_step * 8).min(width / 4).max(1);
    // Skip the outer ~1% border so 1-px PDF render anti-aliasing against a
    // shaded background or thin page-edge frames do not look like interior ink.
    let margin_x = (width / 100).max(col_step * 4);
    let margin_y = (height / 100).max(col_step * 4);
    let x_end = width.saturating_sub(margin_x);
    let y_end = height.saturating_sub(margin_y);
    let x_start = margin_x.saturating_add(span);
    if x_start >= x_end || margin_y >= y_end {
        return None;
    }
    Some((row_step, col_step, span, x_start, x_end, margin_y, y_end))
}

fn has_ink_edges_gray(width: usize, height: usize, gray: &[u8], dpi: f64) -> bool {
    let Some((row_step, col_step, span, x_start, x_end, y_start, y_end)) =
        fast_ink_probe_bounds(width, height, dpi)
    else {
        return true;
    };
    let mut hits = 0usize;
    let mut y = y_start;
    while y < y_end {
        let row = &gray[y * width..(y + 1) * width];
        let mut x = x_start;
        while x < x_end {
            if row[x].abs_diff(row[x - span]) >= FAST_INK_EDGE_DELTA {
                hits += 1;
                if hits >= FAST_INK_EDGE_MIN_HITS {
                    return true;
                }
            }
            x += col_step;
        }
        y += row_step;
    }
    false
}

fn has_ink_edges_rgb(width: usize, height: usize, rgb: &[u8], dpi: f64) -> bool {
    let Some((row_step, col_step, span, x_start, x_end, y_start, y_end)) =
        fast_ink_probe_bounds(width, height, dpi)
    else {
        return true;
    };
    let stride = width * 3;
    let span_bytes = span * 3;
    let step_bytes = col_step * 3;
    let off_start = x_start * 3;
    let off_end = x_end * 3;
    let mut hits = 0usize;
    let mut y = y_start;
    while y < y_end {
        let row = &rgb[y * stride..(y + 1) * stride];
        let mut off = off_start;
        while off + 2 < off_end {
            let a = rgb_luma(row[off], row[off + 1], row[off + 2]);
            let b = rgb_luma(
                row[off - span_bytes],
                row[off - span_bytes + 1],
                row[off - span_bytes + 2],
            );
            if a.abs_diff(b) >= FAST_INK_EDGE_DELTA {
                hits += 1;
                if hits >= FAST_INK_EDGE_MIN_HITS {
                    return true;
                }
            }
            off += step_bytes;
        }
        y += row_step;
    }
    false
}

pub fn detect_skew_gray_slice(
    width: usize,
    height: usize,
    gray: &[u8],
    dpi: f64,
    max_degrees: i32,
) -> DeskewResult {
    if !(1..=MAX_SKEW_DEGREES).contains(&max_degrees)
        || width == 0
        || height == 0
        || width.checked_mul(height) != Some(gray.len())
        || !has_ink_edges_gray(width, height, gray, dpi)
    {
        return DeskewResult::default();
    }
    let Some(working) = build_analysis_from_gray_slice(width, height, gray, dpi) else {
        return DeskewResult::default();
    };
    detect_skew_working(&working, None, max_degrees)
}

pub fn detect_skew_rgb_slice(
    width: usize,
    height: usize,
    rgb: &[u8],
    dpi: f64,
    max_degrees: i32,
) -> DeskewResult {
    if !(1..=MAX_SKEW_DEGREES).contains(&max_degrees)
        || width == 0
        || height == 0
        || width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len())
        || !has_ink_edges_rgb(width, height, rgb, dpi)
    {
        return DeskewResult::default();
    }
    let Some(working) = build_analysis_from_rgb_slice(width, height, rgb, dpi) else {
        return DeskewResult::default();
    };
    detect_skew_working(&working, None, max_degrees)
}

fn threshold_from_histogram(histogram: &[u64; 256], total: u64, cap_margin: bool) -> Option<u8> {
    if total < 64 {
        return None;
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
        return None;
    }
    let otsu = otsu_from_histogram(histogram);
    Some(if cap_margin {
        otsu.min(p95.saturating_sub(18))
    } else {
        otsu
    })
}

/// Otsu threshold computed strictly over unmasked pixels (`!excluded`).
/// Returns `None` (forcing abstention) when the unmasked region has fewer than 64
/// pixels or lacks ink-level contrast (`p95 - dark_level < 32`), so empty or
/// lightly streaked paper margins around a masked photograph are never split
/// into hallucinated ink.
fn deskew_threshold_excluding(working: &GrayImage, excluded: &BinaryImage) -> Option<u8> {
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
    threshold_from_histogram(&histogram, total, true)
}

fn deskew_threshold_unmasked(working: &GrayImage) -> Option<u8> {
    let mut histogram = [0u64; 256];
    let mut total = 0u64;
    for y in 0..working.height() {
        for &v in working.row(y) {
            histogram[usize::from(v)] += 1;
            total += 1;
        }
    }
    threshold_from_histogram(&histogram, total, false)
}

/// Detects page skew while ignoring pixels inside `exclude` (such as detected
/// photographs and outer acquisition borders whose internal edges or framing
/// should not rotate the page).
pub(crate) fn detect_skew_excluding(
    source: &GrayImage,
    dpi: f64,
    exclude: Option<&BinaryImage>,
) -> DeskewResult {
    detect_skew_excluding_in_range(source, dpi, exclude, 7)
}

fn detect_skew_excluding_in_range(
    source: &GrayImage,
    dpi: f64,
    exclude: Option<&BinaryImage>,
    max_degrees: i32,
) -> DeskewResult {
    if !(1..=MAX_SKEW_DEGREES).contains(&max_degrees) {
        return DeskewResult::default();
    }
    let working = build_analysis_image_cow(source, dpi, 150.0);
    detect_skew_working(&working, exclude, max_degrees)
}

fn detect_skew_working(
    working: &GrayImage,
    exclude: Option<&BinaryImage>,
    max_degrees: i32,
) -> DeskewResult {
    if !(1..=MAX_SKEW_DEGREES).contains(&max_degrees) {
        return DeskewResult::default();
    }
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
    let Some(threshold) = excluded.as_ref().map_or_else(
        || deskew_threshold_unmasked(working),
        |mask| deskew_threshold_excluding(working, mask),
    ) else {
        return DeskewResult::default();
    };
    let mut binary = threshold_global(working, threshold);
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
    if binary.count_black() < 32 {
        return DeskewResult::default();
    }
    let shadow_seed = open(&binary, 75, 5);
    let without_shadows = binary.subtract(&reconstruct_binary(&shadow_seed, &binary));
    score_skew_in_range(&without_shadows, max_degrees)
}

pub fn score_skew(binary: &BinaryImage) -> DeskewResult {
    score_skew_in_range(binary, 7)
}

pub fn score_skew_in_range(binary: &BinaryImage, max_degrees: i32) -> DeskewResult {
    if !(1..=MAX_SKEW_DEGREES).contains(&max_degrees) {
        return DeskewResult::default();
    }
    let runs = ColumnRuns::from_binary(binary);
    if runs.total_black < 32 {
        return DeskewResult::default();
    }
    let limit = f64::from(max_degrees);
    let coarse: Vec<(f64, f64)> = (-max_degrees..=max_degrees)
        .into_par_iter()
        .map(|angle| {
            (
                f64::from(angle),
                runs.projection_score(f64::from(angle), max_degrees),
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
            (-limit..=limit)
                .contains(&candidate)
                .then(|| runs.projection_score(candidate, max_degrees))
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

/// Vertical black runs grouped by column in CSR layout so each candidate skew
/// angle computes `tangent * (x - center_x)` once per non-empty column and
/// updates the projection histogram in O(runs) via a difference array.
struct ColumnRuns {
    width: usize,
    height: usize,
    total_black: usize,
    col_offsets: Vec<usize>,
    runs: Vec<(u32, u32)>,
}

impl ColumnRuns {
    fn from_binary(binary: &BinaryImage) -> Self {
        let width = binary.width();
        let height = binary.height();
        let wpl = binary.words_per_line();
        let words = binary.words();
        if width == 0 || height == 0 {
            return Self {
                width,
                height,
                total_black: 0,
                col_offsets: vec![0; width + 1],
                runs: Vec::new(),
            };
        }
        let mut col_counts = vec![0usize; width];
        let mut prev_row = vec![0u32; wpl];
        let mut total_black = 0usize;
        for y in 0..height {
            let row = &words[y * wpl..(y + 1) * wpl];
            for (wi, (&curr, prev)) in row.iter().zip(prev_row.iter_mut()).enumerate() {
                total_black += curr.count_ones() as usize;
                let mut started = curr & !*prev;
                *prev = curr;
                let base_x = wi * 32;
                while started != 0 {
                    let bit = started.leading_zeros() as usize;
                    started &= !(1u32 << (31 - bit));
                    let x = base_x + bit;
                    if x < width {
                        col_counts[x] += 1;
                    }
                }
            }
        }
        let mut col_offsets = Vec::with_capacity(width + 1);
        let mut total_runs = 0usize;
        col_offsets.push(0);
        for &count in &col_counts {
            total_runs += count;
            col_offsets.push(total_runs);
        }
        let mut runs = vec![(0u32, 0u32); total_runs];
        let mut write_pos = col_offsets[..width].to_vec();
        let mut run_start_y = vec![0u32; width];
        prev_row.fill(0);
        for y in 0..height {
            let row = &words[y * wpl..(y + 1) * wpl];
            let y_u32 = y as u32;
            for (wi, (&curr, prev)) in row.iter().zip(prev_row.iter_mut()).enumerate() {
                let p = *prev;
                if curr == p {
                    continue;
                }
                *prev = curr;
                let base_x = wi * 32;
                let mut started = curr & !p;
                while started != 0 {
                    let bit = started.leading_zeros() as usize;
                    started &= !(1u32 << (31 - bit));
                    let x = base_x + bit;
                    if x < width {
                        run_start_y[x] = y_u32;
                    }
                }
                let mut ended = p & !curr;
                while ended != 0 {
                    let bit = ended.leading_zeros() as usize;
                    ended &= !(1u32 << (31 - bit));
                    let x = base_x + bit;
                    if x < width {
                        let slot = write_pos[x];
                        runs[slot] = (run_start_y[x], y_u32);
                        write_pos[x] = slot + 1;
                    }
                }
            }
        }
        let height_u32 = height as u32;
        for (wi, &p) in prev_row.iter().enumerate() {
            let mut ended = p;
            let base_x = wi * 32;
            while ended != 0 {
                let bit = ended.leading_zeros() as usize;
                ended &= !(1u32 << (31 - bit));
                let x = base_x + bit;
                if x < width {
                    let slot = write_pos[x];
                    runs[slot] = (run_start_y[x], height_u32);
                    write_pos[x] = slot + 1;
                }
            }
        }
        Self {
            width,
            height,
            total_black,
            col_offsets,
            runs,
        }
    }

    fn projection_score(&self, correction_degrees: f64, max_degrees: i32) -> f64 {
        let tangent = correction_degrees.to_radians().tan();
        let max_tan = f64::from(max_degrees).to_radians().tan();
        let center_x = self.width as f64 * 0.5;
        let padding = (self.width as f64 * max_tan).ceil() as isize + 2;
        let profile_len = self.height + (padding * 2) as usize;
        let profile_len_i = profile_len as isize;
        let mut diff = vec![0i32; profile_len + 1];
        // Adding an integer `y < height` to `dx` cannot perturb the rounding
        // direction (even across zero) whenever `dx`'s fractional part stays
        // further from 0.5 than the maximum ULP at `height + |dx|`.
        let max_magnitude = (self.height as f64 + self.width as f64 * (max_tan + 0.03)).max(1.0);
        let half_guard = (max_magnitude * f64::EPSILON * 4.0).max(1e-9);
        for x in 0..self.width {
            let start = self.col_offsets[x];
            let end = self.col_offsets[x + 1];
            if start == end {
                continue;
            }
            let dx = tangent * (x as f64 - center_x);
            let fl = dx.floor();
            let frac = dx - fl;
            if (frac - 0.5).abs() > half_guard {
                let shift = fl as isize + isize::from(frac >= 0.5) + padding;
                for &(y0, y1) in &self.runs[start..end] {
                    let s0 = y0 as isize + shift;
                    let s1 = y1 as isize + shift;
                    if s1 > 0 && s0 < profile_len_i {
                        diff[s0.max(0) as usize] += 1;
                        diff[s1.min(profile_len_i) as usize] -= 1;
                    }
                }
            } else {
                for &(y0, y1) in &self.runs[start..end] {
                    for y in y0..y1 {
                        let shifted = (f64::from(y) + dx).round() as isize + padding;
                        if shifted >= 0 && shifted < profile_len_i {
                            let idx = shifted as usize;
                            diff[idx] += 1;
                            diff[idx + 1] -= 1;
                        }
                    }
                }
            }
        }
        let mut sum = 0.0f64;
        let mut prev = diff[0] as u32;
        for &delta in &diff[1..profile_len] {
            let curr = (prev as i32 + delta) as u32;
            let difference = f64::from(curr) - f64::from(prev);
            sum += difference * difference;
            prev = curr;
        }
        sum
    }
}

#[cfg(test)]
fn projection_score(binary: &BinaryImage, correction_degrees: f64) -> f64 {
    ColumnRuns::from_binary(binary).projection_score(correction_degrees, 7)
}

#[cfg(test)]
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

#[cfg(test)]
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
    fn recovers_twelve_degree_rotation_in_extended_range() {
        let page = rotate(&text_page(260, 260), 12.0);
        let result = score_skew_in_range(&page, 15);
        assert!(result.accepted, "confidence={}", result.confidence);
        assert!(
            (result.angle_degrees - 12.0).abs() <= 0.25,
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

    #[test]
    fn column_runs_projection_score_is_bit_identical_to_point_reference() {
        let mut page = text_page(257, 231);
        // Include edge pixels on row 0, last row, col 0, last col, and single-pixel runs.
        for x in (0..257).step_by(7) {
            page.set(x, 0, true);
            page.set(x, 230, true);
            page.set(x, (x * 13) % 231, true);
        }
        let runs = ColumnRuns::from_binary(&page);
        let points = collect_ink_points(&page);
        assert_eq!(runs.total_black, points.len());
        let angles = [
            -7.0,
            -4.375,
            -2.5,
            -1.0,
            -0.125,
            0.0,
            0.0009765625,
            0.5,
            1.25,
            3.3333,
            7.0,
        ];
        for angle in angles {
            let fast = runs.projection_score(angle, 7);
            let reference = projection_score_points(page.width(), page.height(), &points, angle);
            assert_eq!(
                fast.to_bits(),
                reference.to_bits(),
                "projection score diverged at angle {angle}: fast={fast} vs ref={reference}"
            );
        }
    }

    #[test]
    fn score_skew_in_range_rejects_extreme_max_degrees() {
        let page = rotate(&text_page(220, 220), 4.0);
        for invalid in [0, -5, 46, 90, 180] {
            let result = score_skew_in_range(&page, invalid);
            assert!(!result.accepted, "max_degrees={invalid}");
            assert_eq!(result.angle_degrees, 0.0);
        }
    }

    #[test]
    fn detect_skew_gray_slice_abstains_on_low_contrast_noisy_blank_page() {
        let tilted_streaks = rotate(&text_page(220, 220), 4.0);
        let mut gray = vec![235u8; 220 * 220];
        for y in 0..220 {
            for x in 0..220 {
                if tilted_streaks.get(x, y) {
                    gray[y * 220 + x] = 226;
                }
            }
        }
        let result = detect_skew_gray_slice(220, 220, &gray, 150.0, 15);
        assert!(
            !result.accepted,
            "shallow low-contrast streaks must abstain, got {result:?}"
        );
    }

    #[test]
    fn detect_skew_rgb_slice_recovers_tilted_600_dpi_downscaled_scan() {
        // Replicate a 260x260 tilted 150-DPI page 4x in each axis (1040x1040 @ 600 DPI)
        // to prove streaming box-downscale matches 150-DPI accuracy without a full-res copy.
        let base = rotate(&text_page(260, 260), -8.5);
        let scale = 4usize;
        let (w, h) = (base.width() * scale, base.height() * scale);
        let mut rgb = vec![240u8; w * h * 3];
        for y in 0..base.height() {
            for x in 0..base.width() {
                if base.get(x, y) {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let idx = ((y * scale + dy) * w + (x * scale + dx)) * 3;
                            rgb[idx] = 20;
                            rgb[idx + 1] = 25;
                            rgb[idx + 2] = 35;
                        }
                    }
                }
            }
        }
        let result = detect_skew_rgb_slice(w, h, &rgb, 600.0, 15);
        assert!(result.accepted, "expected accepted skew, got {result:?}");
        assert!(
            (result.angle_degrees - (-8.5)).abs() <= 0.35,
            "expected ~-8.5 deg, got {result:?}"
        );
    }

    #[test]
    fn fast_ink_probe_rejects_blank_and_smooth_gradient_and_accepts_faint_tilted_text() {
        let (w, h) = (1200, 1600);
        // Pure white blank page at 300 DPI.
        let blank = vec![255u8; w * h];
        assert!(!has_ink_edges_gray(w, h, &blank, 300.0));
        assert!(!detect_skew_gray_slice(w, h, &blank, 300.0, 15).accepted);

        // Smooth illumination gradient across the page (165..245, global range = 80 > 32),
        // including a 1-px white PDF render border around all 4 edges.
        let mut gradient_gray = vec![0u8; w * h];
        let mut gradient_rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let v = if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                    255
                } else {
                    (165 + ((x * 50) / w) + ((y * 30) / h)) as u8
                };
                let i = y * w + x;
                gradient_gray[i] = v;
                gradient_rgb[i * 3] = v;
                gradient_rgb[i * 3 + 1] = v;
                gradient_rgb[i * 3 + 2] = v;
            }
        }
        assert!(!has_ink_edges_gray(w, h, &gradient_gray, 300.0));
        assert!(!has_ink_edges_rgb(w, h, &gradient_rgb, 300.0));
        assert!(!detect_skew_gray_slice(w, h, &gradient_gray, 300.0, 15).accepted);
        assert!(!detect_skew_rgb_slice(w, h, &gradient_rgb, 300.0, 15).accepted);

        // Faint tilted text (luma 185 on 235 paper = 50 contrast) must still pass and recover skew.
        let base = rotate(&text_page(260, 260), 6.0);
        let scale = 2usize;
        let (tw, th) = (base.width() * scale, base.height() * scale);
        let mut faint_gray = vec![235u8; tw * th];
        let mut faint_rgb = vec![235u8; tw * th * 3];
        for y in 0..base.height() {
            for x in 0..base.width() {
                if base.get(x, y) {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let i = (y * scale + dy) * tw + (x * scale + dx);
                            faint_gray[i] = 185;
                            faint_rgb[i * 3] = 185;
                            faint_rgb[i * 3 + 1] = 185;
                            faint_rgb[i * 3 + 2] = 185;
                        }
                    }
                }
            }
        }
        assert!(has_ink_edges_gray(tw, th, &faint_gray, 300.0));
        assert!(has_ink_edges_rgb(tw, th, &faint_rgb, 300.0));
        let g = detect_skew_gray_slice(tw, th, &faint_gray, 300.0, 15);
        let r = detect_skew_rgb_slice(tw, th, &faint_rgb, 300.0, 15);
        assert!(g.accepted && (g.angle_degrees - 6.0).abs() <= 0.35, "{g:?}");
        assert!(r.accepted && (r.angle_degrees - 6.0).abs() <= 0.35, "{r:?}");
    }
}
