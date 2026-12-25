use crate::morphology::dilate_gray;
use crate::parallel::{self, prelude::*};
use crate::{BinaryImage, GrayImage};

const DOCUMENTED_MAX_INTEGRAL_PIXELS: u64 = 1 << 32;
const _: () =
    assert!(DOCUMENTED_MAX_INTEGRAL_PIXELS <= u64::MAX / (u8::MAX as u64 * u8::MAX as u64));

/// Otsu threshold using dark `< threshold`; tied best-score plateaus use their midpoint.
pub fn otsu_threshold(image: &GrayImage) -> u8 {
    let histogram = image.histogram();
    otsu_from_histogram(&histogram)
}

/// Otsu threshold with excluded pixels omitted from the histogram.
pub fn otsu_threshold_excluding(image: &GrayImage, excluded: &BinaryImage) -> u8 {
    assert_eq!(
        (image.width(), image.height()),
        (excluded.width(), excluded.height())
    );
    let mut histogram = [0u64; 256];
    for y in 0..image.height() {
        for x in 0..image.width() {
            if !excluded.get(x, y) {
                histogram[image.get(x, y) as usize] += 1;
            }
        }
    }
    otsu_from_histogram(&histogram)
}

/// Otsu threshold of a precomputed 256-bin histogram, with the same dark
/// `< threshold` convention and plateau midpoint tie-break.
pub fn otsu_from_histogram(histogram: &[u64; 256]) -> u8 {
    let total: u64 = histogram.iter().sum();
    if total == 0 {
        return 0;
    }
    let weighted_total: u64 = histogram
        .iter()
        .enumerate()
        .map(|(value, count)| value as u64 * count)
        .sum();
    let mut background_count = 0u64;
    let mut background_sum = 0u64;
    let mut best_score = -1.0f64;
    let mut first_best = 0u8;
    let mut last_best = 0u8;
    for threshold in 1..=255u16 {
        let value = threshold as usize - 1;
        background_count += histogram[value];
        background_sum += value as u64 * histogram[value];
        let foreground_count = total - background_count;
        if background_count == 0 || foreground_count == 0 {
            continue;
        }
        let mean_difference = background_sum as f64 / background_count as f64
            - (weighted_total - background_sum) as f64 / foreground_count as f64;
        let score =
            background_count as f64 * foreground_count as f64 * mean_difference * mean_difference;
        let tolerance = best_score.abs().max(1.0) * 1e-12;
        if score > best_score + tolerance {
            best_score = score;
            first_best = threshold as u8;
            last_best = threshold as u8;
        } else if (score - best_score).abs() <= tolerance {
            if threshold != u16::from(last_best) + 1 {
                // A separate, equally good plateau: do not average through a
                // worse threshold. Prefer keeping more dark pixels on ties.
                first_best = threshold as u8;
            }
            last_best = threshold as u8;
        }
    }
    ((u16::from(first_best) + u16::from(last_best)) / 2) as u8
}

pub const DEFAULT_MOKJI_MAX_EDGE_WIDTH: usize = 5;
pub const DEFAULT_MOKJI_MIN_EDGE_MAGNITUDE: u8 = 26;

/// Mokji's edge-co-occurrence threshold for dark foreground images.
///
/// The dilation uses a square of side `(max_edge_width + 1) * 2 - 1`.
/// Under the dark-foreground morphology convention this yields the darkest
/// neighbour. Eligible pairs differ by at least `min_edge_magnitude`, and the
/// result is the frequency-weighted mean of their midpoints.
pub fn mokji_threshold(image: &GrayImage, max_edge_width: usize, min_edge_magnitude: u8) -> u8 {
    assert!(max_edge_width >= 1, "Mokji max edge width must be positive");
    assert!(
        min_edge_magnitude >= 1,
        "Mokji minimum edge magnitude must be positive"
    );
    if image.width() <= max_edge_width.saturating_mul(2)
        || image.height() <= max_edge_width.saturating_mul(2)
    {
        return 128;
    }
    let darkest = dilate_gray(image, max_edge_width, max_edge_width);
    let mut midpoint_twice_sum = 0u64;
    let mut pair_count = 0u64;
    for y in max_edge_width..image.height() - max_edge_width {
        for x in max_edge_width..image.width() - max_edge_width {
            let low = darkest.get(x, y);
            let high = image.get(x, y);
            if high.saturating_sub(low) >= min_edge_magnitude {
                midpoint_twice_sum += u64::from(low) + u64::from(high);
                pair_count += 1;
            }
        }
    }
    if pair_count == 0 {
        128
    } else {
        ((midpoint_twice_sum as f64 * 0.5 / pair_count as f64).round() as u16).min(255) as u8
    }
}

pub fn threshold_global(image: &GrayImage, threshold: u8) -> BinaryImage {
    threshold_global_biased(image, threshold, 0)
}

#[inline]
fn pack_threshold_word_32(chunk: &[u8], threshold: u8) -> u32 {
    debug_assert_eq!(chunk.len(), 32);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_lt, u8x16_splat, v128, v128_load};
        let v_threshold = u8x16_splat(threshold);
        let ptr = chunk.as_ptr();
        // SAFETY: `chunk.len() == 32` and wasm32 `v128_load` accepts unaligned
        // byte pointers. `i8x16_bitmask` packs lane 0 into bit 0 (LSB-first),
        // while `BinaryImage` stores pixel 0 in bit 31 (MSB-first), so
        // `reverse_bits` preserves exact bit order for each 16-pixel half.
        let (lo_mask, hi_mask) = unsafe {
            let lo = v128_load(ptr.cast::<v128>());
            let hi = v128_load(ptr.add(16).cast::<v128>());
            (
                i8x16_bitmask(u8x16_lt(lo, v_threshold)),
                i8x16_bitmask(u8x16_lt(hi, v_threshold)),
            )
        };
        (u32::from(lo_mask.reverse_bits()) << 16) | u32::from(hi_mask.reverse_bits())
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vandq_u8, vcltq_u8, vdupq_n_u8, vgetq_lane_u32, vld1q_u8, vpaddq_u8,
            vreinterpretq_u32_u8,
        };
        const WEIGHTS: [u8; 16] = [
            0x80, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01, 0x80, 0x40, 0x20, 0x10, 0x08, 0x04,
            0x02, 0x01,
        ];
        let ptr = chunk.as_ptr();
        // SAFETY: `chunk.len() == 32` and `WEIGHTS.len() == 16`.
        unsafe {
            let v_threshold = vdupq_n_u8(threshold);
            let weights = vld1q_u8(WEIGHTS.as_ptr());
            let lo_bits = vandq_u8(vcltq_u8(vld1q_u8(ptr), v_threshold), weights);
            let hi_bits = vandq_u8(vcltq_u8(vld1q_u8(ptr.add(16)), v_threshold), weights);
            let p1 = vpaddq_u8(lo_bits, hi_bits);
            let p2 = vpaddq_u8(p1, p1);
            let p3 = vpaddq_u8(p2, p2);
            u32::from_be(vgetq_lane_u32(vreinterpretq_u32_u8(p3), 0))
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    {
        let mut word = 0u32;
        for (bit, &value) in chunk.iter().enumerate() {
            word |= u32::from(value < threshold) << (31 - bit);
        }
        word
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn threshold_row_avx2(source_row: &[u8], output_row: &mut [u32], threshold: u8) {
    use core::arch::x86_64::{
        __m256i, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_set1_epi8,
        _mm256_xor_si256,
    };
    let sign = _mm256_set1_epi8(-128i8);
    let v_threshold = _mm256_set1_epi8((threshold ^ 0x80) as i8);
    let mut chunks = source_row.chunks_exact(32);
    for (target, chunk) in output_row.iter_mut().zip(&mut chunks) {
        let v = _mm256_xor_si256(_mm256_loadu_si256(chunk.as_ptr().cast::<__m256i>()), sign);
        let cmp = _mm256_cmpgt_epi8(v_threshold, v);
        *target = (_mm256_movemask_epi8(cmp) as u32).reverse_bits();
    }
    let remainder = chunks.remainder();
    if !remainder.is_empty() {
        let mut word = 0u32;
        for (bit, &value) in remainder.iter().enumerate() {
            word |= u32::from(value < threshold) << (31 - bit);
        }
        output_row[output_row.len() - 1] = word;
    }
}

pub fn threshold_global_biased(image: &GrayImage, threshold: u8, bias: i16) -> BinaryImage {
    const PARALLEL_PIXELS: usize = 65_536;
    let threshold = (i16::from(threshold) + bias).clamp(0, 255) as u8;
    let width = image.width();
    let height = image.height();
    let mut output = BinaryImage::new(width, height);
    if width == 0 || height == 0 {
        return output;
    }
    let words_per_line = output.words_per_line();
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
    let threshold_row = |(y, output_row): (usize, &mut [u32])| {
        let source_row = image.row(y);
        #[cfg(target_arch = "x86_64")]
        if use_avx2 {
            // SAFETY: AVX2 availability was checked once before dispatching rows.
            unsafe {
                threshold_row_avx2(source_row, output_row, threshold);
            }
            return;
        }
        let mut chunks = source_row.chunks_exact(32);
        for (target, chunk) in output_row.iter_mut().zip(&mut chunks) {
            *target = pack_threshold_word_32(chunk, threshold);
        }
        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            let mut word = 0u32;
            for (bit, &value) in remainder.iter().enumerate() {
                word |= u32::from(value < threshold) << (31 - bit);
            }
            output_row[output_row.len() - 1] = word;
        }
    };
    if width.saturating_mul(height) >= PARALLEL_PIXELS {
        output
            .words_mut()
            .par_chunks_mut(words_per_line)
            .enumerate()
            .for_each(threshold_row);
    } else {
        output
            .words_mut()
            .chunks_mut(words_per_line)
            .enumerate()
            .for_each(threshold_row);
    }
    output
}

#[derive(Clone, Copy, Debug)]
pub enum LocalThreshold {
    Sauvola {
        k: f64,
    },
    Wolf {
        k: f64,
        deviation_floor: f64,
        minimum_percentile: f64,
        hard_ink: u8,
        hard_paper: u8,
    },
}

pub fn threshold_local(image: &GrayImage, radius: usize, method: LocalThreshold) -> BinaryImage {
    threshold_local_biased(image, radius, method, 0)
}

pub fn threshold_local_biased(
    image: &GrayImage,
    radius: usize,
    method: LocalThreshold,
    bias: i16,
) -> BinaryImage {
    local_threshold(image, None, [radius], method, bias, true, SingleScale)
}

/// Produces a three-scale local-threshold consensus in one traversal for an
/// unmasked image. Window statistics stream through row strips in `O(width)`
/// memory per worker, avoiding full-page summed-area tables and intermediate
/// scale masks.
pub fn threshold_local_multiscale_biased_for_consensus(
    image: &GrayImage,
    radii: [usize; 3],
    method: LocalThreshold,
    bias: i16,
    supports_small_scale: impl Fn(usize, usize) -> bool + Sync,
) -> BinaryImage {
    local_threshold(
        image,
        None,
        radii,
        method,
        bias,
        false,
        ConsensusScale(supports_small_scale),
    )
}

pub fn threshold_local_biased_excluding(
    image: &GrayImage,
    excluded: &BinaryImage,
    radius: usize,
    method: LocalThreshold,
    bias: i16,
) -> BinaryImage {
    local_threshold(
        image,
        Some(excluded),
        [radius],
        method,
        bias,
        true,
        SingleScale,
    )
}

/// Produces a three-scale local-threshold consensus in one traversal while
/// omitting pixels selected by `excluded`.
pub fn threshold_local_multiscale_biased_excluding_for_consensus(
    image: &GrayImage,
    excluded: &BinaryImage,
    radii: [usize; 3],
    method: LocalThreshold,
    bias: i16,
    supports_small_scale: impl Fn(usize, usize) -> bool + Sync,
) -> BinaryImage {
    local_threshold(
        image,
        Some(excluded),
        radii,
        method,
        bias,
        false,
        ConsensusScale(supports_small_scale),
    )
}

trait ScaleDecision<const N: usize>: Sync {
    fn decide(&self, x: usize, y: usize, eval: impl FnMut(usize) -> bool) -> bool;
}

struct SingleScale;

impl ScaleDecision<1> for SingleScale {
    #[inline(always)]
    fn decide(&self, _x: usize, _y: usize, mut eval: impl FnMut(usize) -> bool) -> bool {
        eval(0)
    }
}

struct ConsensusScale<F>(F);

impl<F: Fn(usize, usize) -> bool + Sync> ScaleDecision<3> for ConsensusScale<F> {
    #[inline(always)]
    fn decide(&self, x: usize, y: usize, mut eval: impl FnMut(usize) -> bool) -> bool {
        // Short-circuit: evaluate medium (1) first; only evaluate large (2) if
        // medium is black; if both agree, skip small (0) and `supports_small_scale`;
        // otherwise evaluate small (0) first so its fast integer reject skips
        // the caller's edge/gradient check on ~90% of paper pixels.
        (eval(1) && eval(2)) || (eval(0) && (self.0)(x, y))
    }
}

#[cfg(test)]
fn consensus(
    x: usize,
    y: usize,
    [small, medium, large]: [bool; 3],
    supports_small_scale: &(impl Fn(usize, usize) -> bool + Sync),
) -> bool {
    (medium && large) || (small && supports_small_scale(x, y))
}

/// Shared local-threshold pass for one or more window radii.
///
/// `floor_local_wolf_deviation` selects the legacy single-window Wolf
/// numerator floor; consensus scales leave local deviations unfloored and
/// abstain on low-variance pages instead.
#[allow(clippy::too_many_arguments)]
fn local_threshold<const N: usize>(
    image: &GrayImage,
    excluded: Option<&BinaryImage>,
    radii: [usize; N],
    method: LocalThreshold,
    bias: i16,
    floor_local_wolf_deviation: bool,
    decision: impl ScaleDecision<N>,
) -> BinaryImage {
    let max_halo_radius = radii
        .iter()
        .copied()
        .map(|radius| radius.min(image.height().saturating_sub(1)))
        .max()
        .unwrap_or(0);
    let rows = default_strip_rows(image.height(), max_halo_radius);
    local_threshold_in_strips(
        image,
        excluded,
        radii,
        method,
        bias,
        floor_local_wolf_deviation,
        decision,
        rows,
    )
}

#[inline(always)]
fn classify_hard_ink_and_paper_32(chunk: &[u8], hard_ink: u8, hard_paper: u8) -> (u32, u32) {
    debug_assert_eq!(chunk.len(), 32);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_ge, u8x16_le, u8x16_splat, v128, v128_load};
        let v_ink = u8x16_splat(hard_ink);
        let v_paper = u8x16_splat(hard_paper);
        let ptr = chunk.as_ptr();
        // SAFETY: `chunk.len() == 32`; `v128_load` accepts unaligned pointers.
        let (ink_lo, ink_hi, paper_lo, paper_hi) = unsafe {
            let lo = v128_load(ptr.cast::<v128>());
            let hi = v128_load(ptr.add(16).cast::<v128>());
            (
                i8x16_bitmask(u8x16_le(lo, v_ink)),
                i8x16_bitmask(u8x16_le(hi, v_ink)),
                i8x16_bitmask(u8x16_ge(lo, v_paper)),
                i8x16_bitmask(u8x16_ge(hi, v_paper)),
            )
        };
        let ink = (u32::from(ink_lo.reverse_bits()) << 16) | u32::from(ink_hi.reverse_bits());
        let paper = (u32::from(paper_lo.reverse_bits()) << 16) | u32::from(paper_hi.reverse_bits());
        (ink, paper)
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vandq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vgetq_lane_u32, vld1q_u8, vpaddq_u8,
            vreinterpretq_u32_u8,
        };
        const WEIGHTS: [u8; 16] = [
            0x80, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01, 0x80, 0x40, 0x20, 0x10, 0x08, 0x04,
            0x02, 0x01,
        ];
        let ptr = chunk.as_ptr();
        // SAFETY: `chunk.len() == 32` and `WEIGHTS.len() == 16`.
        unsafe {
            let v_ink = vdupq_n_u8(hard_ink);
            let v_paper = vdupq_n_u8(hard_paper);
            let weights = vld1q_u8(WEIGHTS.as_ptr());
            let lo = vld1q_u8(ptr);
            let hi = vld1q_u8(ptr.add(16));
            let ink_p1 = vpaddq_u8(
                vandq_u8(vcleq_u8(lo, v_ink), weights),
                vandq_u8(vcleq_u8(hi, v_ink), weights),
            );
            let paper_p1 = vpaddq_u8(
                vandq_u8(vcgeq_u8(lo, v_paper), weights),
                vandq_u8(vcgeq_u8(hi, v_paper), weights),
            );
            let p2 = vpaddq_u8(ink_p1, paper_p1);
            let p3 = vpaddq_u8(p2, p2);
            let words = vreinterpretq_u32_u8(p3);
            (
                u32::from_be(vgetq_lane_u32(words, 0)),
                u32::from_be(vgetq_lane_u32(words, 1)),
            )
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon")
    )))]
    {
        let mut ink = 0u32;
        let mut paper = 0u32;
        for (bit, &value) in chunk.iter().enumerate() {
            let mask = 1u32 << (31 - bit);
            if value <= hard_ink {
                ink |= mask;
            } else if value >= hard_paper {
                paper |= mask;
            }
        }
        (ink, paper)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn classify_hard_ink_and_paper_32_avx2(
    chunk: &[u8],
    hard_ink: u8,
    hard_paper: u8,
) -> (u32, u32) {
    use core::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8,
        _mm256_movemask_epi8, _mm256_set1_epi8,
    };
    let v = _mm256_loadu_si256(chunk.as_ptr().cast::<__m256i>());
    let v_ink = _mm256_set1_epi8(hard_ink as i8);
    let v_paper = _mm256_set1_epi8(hard_paper as i8);
    let ink_cmp = _mm256_cmpeq_epi8(_mm256_min_epu8(v, v_ink), v);
    let paper_cmp = _mm256_cmpeq_epi8(_mm256_max_epu8(v, v_paper), v);
    (
        (_mm256_movemask_epi8(ink_cmp) as u32).reverse_bits(),
        (_mm256_movemask_epi8(paper_cmp) as u32).reverse_bits(),
    )
}

#[allow(clippy::too_many_arguments)]
fn local_threshold_in_strips<const N: usize>(
    image: &GrayImage,
    excluded: Option<&BinaryImage>,
    radii: [usize; N],
    method: LocalThreshold,
    bias: i16,
    floor_local_wolf_deviation: bool,
    decision: impl ScaleDecision<N>,
    strip_rows: usize,
) -> BinaryImage {
    let width = image.width();
    let height = image.height();
    if let Some(excluded) = excluded {
        assert_eq!((excluded.width(), excluded.height()), (width, height));
    }
    if width == 0 || height == 0 {
        return BinaryImage::new(width, height);
    }
    let excluded = excluded.filter(|mask| mask.count_black() > 0);
    let strip_rows = strip_rows.clamp(1, height);
    let global_min = match method {
        LocalThreshold::Wolf {
            minimum_percentile, ..
        } => excluded.map_or_else(
            || grayscale_percentile(image, minimum_percentile),
            |excluded| grayscale_percentile_excluding(image, excluded, minimum_percentile),
        ),
        LocalThreshold::Sauvola { .. } => 0,
    };
    let max_deviations = match method {
        LocalThreshold::Wolf { .. } => (0..height.div_ceil(strip_rows))
            .into_par_iter()
            .map(|strip| {
                let mut windows = StreamingWindows::new(image, excluded, radii);
                let mut maxima = [1.0f64; N];
                let mut best_num = [0u64; N];
                let mut best_count = [0u64; N];
                for y in strip * strip_rows..((strip + 1) * strip_rows).min(height) {
                    windows.advance_to(y);
                    for (index, maximum) in maxima.iter_mut().enumerate() {
                        *maximum = maximum.max(windows.row_max_variance_tracked(
                            index,
                            &mut best_num[index],
                            &mut best_count[index],
                        ));
                    }
                }
                maxima
            })
            .reduce(
                || [1.0; N],
                |left, right| std::array::from_fn(|index| left[index].max(right[index])),
            )
            .map(f64::sqrt),
        LocalThreshold::Sauvola { .. } => [1.0; N],
    };
    let low_variance: [bool; N] = std::array::from_fn(|index| {
        matches!(
            method,
            LocalThreshold::Wolf {
                deviation_floor,
                ..
            } if !floor_local_wolf_deviation && max_deviations[index] <= deviation_floor
        )
    });
    let wolf_can_fast_reject_above_mean: [bool; N] = std::array::from_fn(|index| match method {
        LocalThreshold::Wolf {
            k, deviation_floor, ..
        } => k >= 0.0 && bias <= 0 && max_deviations[index] >= deviation_floor,
        LocalThreshold::Sauvola { k } => k >= 0.0 && bias <= 0,
    });
    let mut output = BinaryImage::new(width, height);
    let words_per_line = output.words_per_line();
    // Word-packed 32-pixel interior fast path for unmasked Wolf (both single-scale
    // `N == 1` and 3-scale consensus `N == 3`). Skips all `<= hard_ink` and
    // `>= hard_paper` pixels in 32-pixel words (~75-85% of a scanned page) and
    // avoids per-pixel bounds clamping and exclusion branches on interior words.
    if excluded.is_none() {
        if let LocalThreshold::Wolf {
            k,
            deviation_floor,
            hard_ink,
            hard_paper,
            ..
        } = method
        {
            let denoms: [f64; N] =
                std::array::from_fn(|index| max_deviations[index].max(deviation_floor));
            let bias_f = f64::from(bias);
            let gmin_f = f64::from(global_min);
            let max_radius = radii
                .iter()
                .copied()
                .map(|r| r.min(width))
                .max()
                .unwrap_or(0);
            let interior_start = max_radius.min(width);
            let interior_end = width.saturating_sub(max_radius).max(interior_start);
            let spans_x: [u64; N] = std::array::from_fn(|index| {
                if interior_start < interior_end {
                    (2 * radii[index] + 1) as u64
                } else {
                    0
                }
            });
            output
                .words_mut()
                .par_chunks_mut(words_per_line * strip_rows)
                .enumerate()
                .for_each(|(strip, output_rows)| {
                    let mut windows = StreamingWindows::new(image, None, radii);
                    for (local_y, output_row) in output_rows.chunks_mut(words_per_line).enumerate()
                    {
                        let y = strip * strip_rows + local_y;
                        windows.advance_to(y);
                        let row_spans: [u64; N] = std::array::from_fn(|index| {
                            (windows.windows[index].end - windows.windows[index].first) as u64
                        });
                        let interior_counts: [u64; N] =
                            std::array::from_fn(|index| spans_x[index] * row_spans[index]);
                        let interior_counts_f: [f64; N] =
                            std::array::from_fn(|index| interior_counts[index] as f64);
                        let gmin_interiors: [u64; N] = std::array::from_fn(|index| {
                            u64::from(global_min) * interior_counts[index]
                        });
                        let source_row = image.row(y);

                        let eval_pixel_clamped = |x: usize, value: u8| -> bool {
                            if value <= hard_ink {
                                return true;
                            }
                            if value >= hard_paper {
                                return false;
                            }
                            decision.decide(x, y, |index| {
                                if low_variance[index] {
                                    return false;
                                }
                                let radius = radii[index];
                                let x0 = x.saturating_sub(radius);
                                let x1 = x.saturating_add(radius).min(width - 1) + 1;
                                let c = (x1 - x0) as u64 * row_spans[index];
                                let prefix = &windows.windows[index].prefix;
                                let sum = prefix.sums[x1].wrapping_sub(prefix.sums[x0]);
                                if wolf_can_fast_reject_above_mean[index]
                                    && value >= global_min
                                    && u64::from(value) * c > sum
                                    && sum >= u64::from(global_min) * c
                                {
                                    return false;
                                }
                                let squared_sum =
                                    prefix.squares[x1].wrapping_sub(prefix.squares[x0]);
                                let count_f = c as f64;
                                let mean = sum as f64 / count_f;
                                let variance =
                                    (squared_sum as f64 / count_f - mean * mean).max(0.0);
                                let deviation = variance.sqrt();
                                let local_deviation = if floor_local_wolf_deviation {
                                    deviation.max(deviation_floor)
                                } else {
                                    deviation
                                };
                                let normalized = local_deviation / denoms[index];
                                let threshold = mean - k * (1.0 - normalized) * (mean - gmin_f);
                                f64::from(value) < (threshold + bias_f).clamp(0.0, 255.0)
                            })
                        };

                        let full_words = width / 32;
                        #[cfg(target_arch = "x86_64")]
                        let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
                        for (wi, out_word) in output_row.iter_mut().enumerate().take(full_words) {
                            let base_x = wi * 32;
                            let mut word = 0u32;
                            if base_x >= interior_start && base_x + 32 <= interior_end {
                                let chunk = &source_row[base_x..base_x + 32];
                                #[cfg(target_arch = "x86_64")]
                                let (ink_mask, paper_mask) = if use_avx2 {
                                    // SAFETY: AVX2 availability was checked once for the row.
                                    unsafe {
                                        classify_hard_ink_and_paper_32_avx2(
                                            chunk, hard_ink, hard_paper,
                                        )
                                    }
                                } else {
                                    classify_hard_ink_and_paper_32(chunk, hard_ink, hard_paper)
                                };
                                #[cfg(not(target_arch = "x86_64"))]
                                let (ink_mask, paper_mask) =
                                    classify_hard_ink_and_paper_32(chunk, hard_ink, hard_paper);
                                word = ink_mask;
                                let mut remaining = !(ink_mask | paper_mask);
                                while remaining != 0 {
                                    let bit = remaining.leading_zeros() as usize;
                                    let bit_mask = 1u32 << (31 - bit);
                                    remaining &= !bit_mask;
                                    let x = base_x + bit;
                                    let value = chunk[bit];
                                    let is_black = decision.decide(x, y, |index| {
                                        if low_variance[index] {
                                            return false;
                                        }
                                        let r = radii[index];
                                        let prefix = &windows.windows[index].prefix;
                                        let sum =
                                            prefix.sums[x + r + 1].wrapping_sub(prefix.sums[x - r]);
                                        let count_u64 = interior_counts[index];
                                        if wolf_can_fast_reject_above_mean[index]
                                            && value >= global_min
                                            && u64::from(value).wrapping_mul(count_u64) > sum
                                            && sum >= gmin_interiors[index]
                                        {
                                            return false;
                                        }
                                        let squared_sum = prefix.squares[x + r + 1]
                                            .wrapping_sub(prefix.squares[x - r]);
                                        let count_f = interior_counts_f[index];
                                        let mean = sum as f64 / count_f;
                                        let variance =
                                            (squared_sum as f64 / count_f - mean * mean).max(0.0);
                                        let deviation = variance.sqrt();
                                        let local_deviation = if floor_local_wolf_deviation {
                                            deviation.max(deviation_floor)
                                        } else {
                                            deviation
                                        };
                                        let normalized = local_deviation / denoms[index];
                                        let threshold =
                                            mean - k * (1.0 - normalized) * (mean - gmin_f);
                                        f64::from(value) < (threshold + bias_f).clamp(0.0, 255.0)
                                    });
                                    if is_black {
                                        word |= bit_mask;
                                    }
                                }
                            } else {
                                for (bit, &value) in
                                    source_row[base_x..base_x + 32].iter().enumerate()
                                {
                                    if eval_pixel_clamped(base_x + bit, value) {
                                        word |= 1u32 << (31 - bit);
                                    }
                                }
                            }
                            *out_word = word;
                        }
                        let rem_base = full_words * 32;
                        if rem_base < width {
                            let mut word = 0u32;
                            for (bit, &value) in source_row[rem_base..width].iter().enumerate() {
                                if eval_pixel_clamped(rem_base + bit, value) {
                                    word |= 1u32 << (31 - bit);
                                }
                            }
                            output_row[full_words] = word;
                        }
                    }
                });
            return output;
        }
    }
    output
        .words_mut()
        .par_chunks_mut(words_per_line * strip_rows)
        .enumerate()
        .for_each(|(strip, output_rows)| {
            let mut windows = StreamingWindows::new(image, excluded, radii);
            for (local_y, output_row) in output_rows.chunks_mut(words_per_line).enumerate() {
                let y = strip * strip_rows + local_y;
                windows.advance_to(y);
                let source_row = image.row(y);
                for (x, &value) in source_row.iter().enumerate() {
                    if excluded.is_some_and(|excluded| excluded.get(x, y)) {
                        continue;
                    }
                    if matches!(
                        method,
                        LocalThreshold::Wolf {
                            hard_ink,
                            hard_paper,
                            ..
                        } if value > hard_ink && value >= hard_paper
                    ) {
                        continue;
                    }
                    let is_black = decision.decide(x, y, |index| {
                        match method {
                            LocalThreshold::Wolf { hard_ink, .. } if value <= hard_ink => {
                                return windows.has_included_samples(index, x);
                            }
                            LocalThreshold::Wolf { hard_paper, .. } if value >= hard_paper => {
                                return false;
                            }
                            LocalThreshold::Wolf { .. } if low_variance[index] => {
                                return false;
                            }
                            LocalThreshold::Wolf { .. } | LocalThreshold::Sauvola { .. }
                                if wolf_can_fast_reject_above_mean[index]
                                    && windows.is_at_or_above_mean_and_global_min(
                                        index, x, value, global_min,
                                    ) =>
                            {
                                return false;
                            }
                            _ => {}
                        }
                        let Some((mean, deviation)) = windows.mean_and_deviation(index, x) else {
                            return false;
                        };
                        let threshold = match method {
                            LocalThreshold::Sauvola { k } => {
                                mean * (1.0 + k * (deviation / 128.0 - 1.0))
                            }
                            LocalThreshold::Wolf {
                                k, deviation_floor, ..
                            } => {
                                let local_deviation = if floor_local_wolf_deviation {
                                    deviation.max(deviation_floor)
                                } else {
                                    deviation
                                };
                                let normalized =
                                    local_deviation / max_deviations[index].max(deviation_floor);
                                mean - k * (1.0 - normalized) * (mean - f64::from(global_min))
                            }
                        };
                        f64::from(value) < (threshold + f64::from(bias)).clamp(0.0, 255.0)
                    });
                    if is_black {
                        output_row[x / 32] |= 1 << (31 - x % 32);
                    }
                }
            }
        });
    output
}

/// Row strips per worker: enough strips to balance the pool, each long
/// enough that refilling a strip's leading window halo stays a small share
/// of its work.
fn default_strip_rows(height: usize, max_halo_radius: usize) -> usize {
    const MINIMUM_STRIP_ROWS: usize = 32;
    let minimum_rows = MINIMUM_STRIP_ROWS.max(max_halo_radius.saturating_mul(2));
    height
        .div_ceil(parallel::current_num_threads().saturating_mul(2).max(1))
        .max(minimum_rows)
}

/// Exact window sums for consecutive rows of one strip.
///
/// For each radius it keeps `u32` column sums of the rows inside the current
/// vertical window (safe up to 66,051 rows of `255^2`) plus `u64` horizontal
/// prefix sums. A window sum is then one prefix difference, keeping working
/// set `O(width)` per worker and letting column updates auto-vectorize cleanly.
struct StreamingWindows<'a, const N: usize> {
    image: &'a GrayImage,
    excluded: Option<&'a BinaryImage>,
    windows: [ColumnWindow; N],
}

struct ColumnWindow {
    radius: usize,
    /// Rows `first..end` are summed into `columns`.
    first: usize,
    end: usize,
    columns: ColumnAccum,
    prefix: PrefixSums,
}

#[derive(Clone)]
struct ColumnAccum {
    sums: Vec<u32>,
    squares: Vec<u32>,
    /// Included-pixel counts; empty when nothing is excluded.
    counts: Vec<u32>,
}

impl ColumnAccum {
    fn new(len: usize, masked: bool) -> Self {
        Self {
            sums: vec![0; len],
            squares: vec![0; len],
            counts: if masked { vec![0; len] } else { Vec::new() },
        }
    }
}

#[derive(Clone)]
struct PrefixSums {
    sums: Vec<u64>,
    squares: Vec<u64>,
    /// Included-pixel counts; empty when nothing is excluded.
    counts: Vec<u64>,
}

impl PrefixSums {
    fn new(len: usize, masked: bool) -> Self {
        Self {
            sums: vec![0; len],
            squares: vec![0; len],
            counts: if masked { vec![0; len] } else { Vec::new() },
        }
    }
}

impl<'a, const N: usize> StreamingWindows<'a, N> {
    fn new(image: &'a GrayImage, excluded: Option<&'a BinaryImage>, radii: [usize; N]) -> Self {
        let width = image.width();
        let height = image.height();
        // `66_051 * 255^2 <= u32::MAX`; every supported raster is far below 65,535 rows.
        assert!(
            height <= 65_535,
            "StreamingWindows column sums require height <= 65535 (got {height})"
        );
        let masked = excluded.is_some();
        Self {
            image,
            excluded,
            windows: radii.map(|radius| ColumnWindow {
                radius,
                first: 0,
                end: 0,
                columns: ColumnAccum::new(width, masked),
                prefix: PrefixSums::new(width + 1, masked),
            }),
        }
    }

    /// Moves every window to the clamped rows around `y`. Rows must advance
    /// monotonically within a strip.
    fn advance_to(&mut self, y: usize) {
        let height = self.image.height();
        for window in &mut self.windows {
            let first = y.saturating_sub(window.radius);
            let end = y.saturating_add(window.radius).min(height - 1) + 1;
            if (first, end) == (window.first, window.end) {
                continue;
            }
            if self.excluded.is_none() {
                if window.first + 1 == first && window.end + 1 == end {
                    let leaving = self.image.row(window.first);
                    let entering = self.image.row(window.end);
                    window.first = first;
                    window.end = end;
                    slide_columns_and_prefix(
                        leaving,
                        entering,
                        &mut window.columns.sums,
                        &mut window.columns.squares,
                        &mut window.prefix.sums,
                        &mut window.prefix.squares,
                    );
                    continue;
                }
                if window.first == first && window.end + 1 == end {
                    let entering = self.image.row(window.end);
                    window.end = end;
                    step_columns_and_prefix::<true>(
                        entering,
                        &mut window.columns.sums,
                        &mut window.columns.squares,
                        &mut window.prefix.sums,
                        &mut window.prefix.squares,
                    );
                    continue;
                }
                if window.first + 1 == first && window.end == end {
                    let leaving = self.image.row(window.first);
                    window.first = first;
                    step_columns_and_prefix::<false>(
                        leaving,
                        &mut window.columns.sums,
                        &mut window.columns.squares,
                        &mut window.prefix.sums,
                        &mut window.prefix.squares,
                    );
                    continue;
                }
            }
            if first >= window.end {
                window.columns.sums.fill(0);
                window.columns.squares.fill(0);
                window.columns.counts.fill(0);
                window.first = first;
                window.end = first;
            }
            while window.first < first {
                accumulate_row::<false>(
                    &mut window.columns,
                    self.image,
                    self.excluded,
                    window.first,
                );
                window.first += 1;
            }
            while window.end < end {
                accumulate_row::<true>(&mut window.columns, self.image, self.excluded, window.end);
                window.end += 1;
            }
            prefix_sums_u32(&window.columns.sums, &mut window.prefix.sums);
            prefix_sums_u32(&window.columns.squares, &mut window.prefix.squares);
            if self.excluded.is_some() {
                prefix_sums_u32(&window.columns.counts, &mut window.prefix.counts);
            }
        }
    }

    fn mean_and_deviation(&self, index: usize, x: usize) -> Option<(f64, f64)> {
        let (mean, variance) = self.mean_and_variance(index, x)?;
        Some((mean, variance.sqrt()))
    }

    fn mean_and_variance(&self, index: usize, x: usize) -> Option<(f64, f64)> {
        let window = &self.windows[index];
        let x0 = x.saturating_sub(window.radius);
        let x1 = x.saturating_add(window.radius).min(self.image.width() - 1) + 1;
        let prefix = &window.prefix;
        let sum = prefix.sums[x1].wrapping_sub(prefix.sums[x0]);
        let squared_sum = prefix.squares[x1].wrapping_sub(prefix.squares[x0]);
        let count = if self.excluded.is_some() {
            let count = prefix.counts[x1].wrapping_sub(prefix.counts[x0]);
            if count == 0 {
                return None;
            }
            count as f64
        } else {
            x1.wrapping_sub(x0)
                .wrapping_mul(window.end.wrapping_sub(window.first)) as f64
        };
        let mean = sum as f64 / count;
        let variance = (squared_sum as f64 / count - mean * mean).max(0.0);
        Some((mean, variance))
    }

    fn row_max_variance_tracked(
        &self,
        index: usize,
        tracked_best_num: &mut u64,
        tracked_best_count: &mut u64,
    ) -> f64 {
        let width = self.image.width();
        if width == 0 {
            return 0.0;
        }
        let window = &self.windows[index];
        let radius = window.radius;
        let row_span = window.end - window.first;
        let interior_start = radius;
        let interior_end = width.saturating_sub(radius);
        let interior_count = if interior_start < interior_end {
            ((2 * radius + 1) as u64).saturating_mul(row_span as u64)
        } else {
            0
        };
        if interior_start >= interior_end || interior_count == 0 || interior_count > 16_000_000 {
            let mut best = 0.0f64;
            for x in 0..width {
                if let Some((_, v)) = self.mean_and_variance(index, x) {
                    best = best.max(v);
                }
            }
            return best;
        }
        let mut best = 0.0f64;
        for x in 0..interior_start {
            if let Some((_, v)) = self.mean_and_variance(index, x) {
                best = best.max(v);
            }
        }
        let sums = &window.prefix.sums;
        let squares = &window.prefix.squares;
        let span_x = 2 * radius + 1;
        let mut best_num = if *tracked_best_count == interior_count {
            *tracked_best_num
        } else {
            0u64
        };
        let full_row_included = self.excluded.is_none()
            || window.prefix.counts[width] == (width as u64).saturating_mul(row_span as u64);
        if full_row_included {
            let count_f = interior_count as f64;
            let len = interior_end - interior_start;
            let s0_slice = &sums[..len];
            let s1_slice = &sums[span_x..span_x + len];
            let q0_slice = &squares[..len];
            let q1_slice = &squares[span_x..span_x + len];
            for (((&s0, &s1), &q0), &q1) in
                s0_slice.iter().zip(s1_slice).zip(q0_slice).zip(q1_slice)
            {
                let s = s1.wrapping_sub(s0);
                let sq = q1.wrapping_sub(q0);
                let num = sq
                    .wrapping_mul(interior_count)
                    .wrapping_sub(s.wrapping_mul(s));
                if num > best_num {
                    best_num = num;
                    let mean = s as f64 / count_f;
                    let v = (sq as f64 / count_f - mean * mean).max(0.0);
                    best = best.max(v);
                }
            }
        } else {
            let counts = &window.prefix.counts;
            let interior_count_f = interior_count as f64;
            for x in interior_start..interior_end {
                let x0 = x - radius;
                let x1 = x0 + span_x;
                let count = counts[x1].wrapping_sub(counts[x0]);
                if count == interior_count {
                    let s = sums[x1].wrapping_sub(sums[x0]);
                    let sq = squares[x1].wrapping_sub(squares[x0]);
                    let num = sq
                        .wrapping_mul(interior_count)
                        .wrapping_sub(s.wrapping_mul(s));
                    if num > best_num {
                        best_num = num;
                        let mean = s as f64 / interior_count_f;
                        let v = (sq as f64 / interior_count_f - mean * mean).max(0.0);
                        best = best.max(v);
                    }
                } else if count > 0 {
                    let s = sums[x1].wrapping_sub(sums[x0]);
                    let sq = squares[x1].wrapping_sub(squares[x0]);
                    let count_f = count as f64;
                    let mean = s as f64 / count_f;
                    let v = (sq as f64 / count_f - mean * mean).max(0.0);
                    best = best.max(v);
                }
            }
        }
        if *tracked_best_count == interior_count {
            *tracked_best_num = best_num;
        } else if interior_count > *tracked_best_count {
            *tracked_best_count = interior_count;
            *tracked_best_num = best_num;
        }
        for x in interior_end..width {
            if let Some((_, v)) = self.mean_and_variance(index, x) {
                best = best.max(v);
            }
        }
        best
    }

    #[inline(always)]
    fn is_at_or_above_mean_and_global_min(
        &self,
        index: usize,
        x: usize,
        value: u8,
        global_min: u8,
    ) -> bool {
        if value < global_min {
            return false;
        }
        let window = &self.windows[index];
        let x0 = x.saturating_sub(window.radius);
        let x1 = x.saturating_add(window.radius).min(self.image.width() - 1) + 1;
        let count = if self.excluded.is_some() {
            window.prefix.counts[x1].wrapping_sub(window.prefix.counts[x0])
        } else {
            x1.wrapping_sub(x0)
                .wrapping_mul(window.end.wrapping_sub(window.first)) as u64
        };
        let sum = window.prefix.sums[x1].wrapping_sub(window.prefix.sums[x0]);
        u64::from(value).wrapping_mul(count) > sum
            && sum >= u64::from(global_min).wrapping_mul(count)
    }

    fn has_included_samples(&self, index: usize, x: usize) -> bool {
        if self.excluded.is_none() {
            return true;
        }
        let window = &self.windows[index];
        let x0 = x.saturating_sub(window.radius);
        let x1 = x.saturating_add(window.radius).min(self.image.width() - 1) + 1;
        window.prefix.counts[x1] > window.prefix.counts[x0]
    }
}

fn accumulate_row<const ADD: bool>(
    columns: &mut ColumnAccum,
    image: &GrayImage,
    excluded: Option<&BinaryImage>,
    y: usize,
) {
    let row = image.row(y);
    match excluded {
        None => {
            for ((sum, square), &value) in
                columns.sums.iter_mut().zip(&mut columns.squares).zip(row)
            {
                let v = u32::from(value);
                let v2 = v.wrapping_mul(v);
                if ADD {
                    *sum = sum.wrapping_add(v);
                    *square = square.wrapping_add(v2);
                } else {
                    *sum = sum.wrapping_sub(v);
                    *square = square.wrapping_sub(v2);
                }
            }
        }
        Some(excluded) => {
            let width = row.len();
            let wpl = excluded.words_per_line();
            let word_row = &excluded.words()[y * wpl..(y + 1) * wpl];
            for (word_idx, &word) in word_row.iter().enumerate() {
                if word == u32::MAX {
                    continue;
                }
                let x0 = word_idx * 32;
                let x1 = (x0 + 32).min(width);
                if word == 0 {
                    for (x, &byte) in row.iter().enumerate().take(x1).skip(x0) {
                        let v = u32::from(byte);
                        let v2 = v.wrapping_mul(v);
                        if ADD {
                            columns.sums[x] = columns.sums[x].wrapping_add(v);
                            columns.squares[x] = columns.squares[x].wrapping_add(v2);
                            columns.counts[x] = columns.counts[x].wrapping_add(1);
                        } else {
                            columns.sums[x] = columns.sums[x].wrapping_sub(v);
                            columns.squares[x] = columns.squares[x].wrapping_sub(v2);
                            columns.counts[x] = columns.counts[x].wrapping_sub(1);
                        }
                    }
                } else {
                    let valid_bits = x1 - x0;
                    let valid_mask = if valid_bits == 32 {
                        u32::MAX
                    } else {
                        !0u32 << (32 - valid_bits)
                    };
                    let mut included = (!word) & valid_mask;
                    while included != 0 {
                        let bit = included.leading_zeros() as usize;
                        included &= !(1u32 << (31 - bit));
                        let x = x0.wrapping_add(bit);
                        let v = u32::from(row[x]);
                        let v2 = v.wrapping_mul(v);
                        if ADD {
                            columns.sums[x] = columns.sums[x].wrapping_add(v);
                            columns.squares[x] = columns.squares[x].wrapping_add(v2);
                            columns.counts[x] = columns.counts[x].wrapping_add(1);
                        } else {
                            columns.sums[x] = columns.sums[x].wrapping_sub(v);
                            columns.squares[x] = columns.squares[x].wrapping_sub(v2);
                            columns.counts[x] = columns.counts[x].wrapping_sub(1);
                        }
                    }
                }
            }
        }
    }
}

fn slide_columns_and_prefix(
    leaving: &[u8],
    entering: &[u8],
    col_sums: &mut [u32],
    col_squares: &mut [u32],
    pre_sums: &mut [u64],
    pre_squares: &mut [u64],
) {
    // Pass 1: loop-independent u32 column updates (explicit SIMD on NEON/AVX2).
    let len = col_sums
        .len()
        .min(col_squares.len())
        .min(leaving.len())
        .min(entering.len());
    #[cfg(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    ))]
    let mut x = 0usize;
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    let x = 0usize;
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddw_high_u16, vaddw_u16, vget_low_u16, vget_low_u8, vld1q_u32, vld1q_u8,
            vmlal_high_u16, vmlal_u16, vmlsl_high_u16, vmlsl_u16, vmovl_high_u8, vmovl_u8,
            vst1q_u32, vsubw_high_u16, vsubw_u16,
        };
        let lp = leaving.as_ptr();
        let ep = entering.as_ptr();
        let sp = col_sums.as_mut_ptr();
        let qp = col_squares.as_mut_ptr();
        // SAFETY: `x + 16 <= len` keeps all loads and stores strictly within slice bounds.
        unsafe {
            while x + 16 <= len {
                let lv = vld1q_u8(lp.add(x));
                let en = vld1q_u8(ep.add(x));
                let lv_lo = vmovl_u8(vget_low_u8(lv));
                let lv_hi = vmovl_high_u8(lv);
                let en_lo = vmovl_u8(vget_low_u8(en));
                let en_hi = vmovl_high_u8(en);

                let lv0 = vget_low_u16(lv_lo);
                let en0 = vget_low_u16(en_lo);
                let s0 = vsubw_u16(vaddw_u16(vld1q_u32(sp.add(x)), en0), lv0);
                let q0 = vmlsl_u16(vmlal_u16(vld1q_u32(qp.add(x)), en0, en0), lv0, lv0);
                vst1q_u32(sp.add(x), s0);
                vst1q_u32(qp.add(x), q0);

                let s1 = vsubw_high_u16(vaddw_high_u16(vld1q_u32(sp.add(x + 4)), en_lo), lv_lo);
                let q1 = vmlsl_high_u16(
                    vmlal_high_u16(vld1q_u32(qp.add(x + 4)), en_lo, en_lo),
                    lv_lo,
                    lv_lo,
                );
                vst1q_u32(sp.add(x + 4), s1);
                vst1q_u32(qp.add(x + 4), q1);

                let lv2 = vget_low_u16(lv_hi);
                let en2 = vget_low_u16(en_hi);
                let s2 = vsubw_u16(vaddw_u16(vld1q_u32(sp.add(x + 8)), en2), lv2);
                let q2 = vmlsl_u16(vmlal_u16(vld1q_u32(qp.add(x + 8)), en2, en2), lv2, lv2);
                vst1q_u32(sp.add(x + 8), s2);
                vst1q_u32(qp.add(x + 8), q2);

                let s3 = vsubw_high_u16(vaddw_high_u16(vld1q_u32(sp.add(x + 12)), en_hi), lv_hi);
                let q3 = vmlsl_high_u16(
                    vmlal_high_u16(vld1q_u32(qp.add(x + 12)), en_hi, en_hi),
                    lv_hi,
                    lv_hi,
                );
                vst1q_u32(sp.add(x + 12), s3);
                vst1q_u32(qp.add(x + 12), q3);

                x = x.wrapping_add(16);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                x = slide_columns_avx2(leaving, entering, col_sums, col_squares, len);
            }
        }
    }
    for (((cs, csq), &sub_b), &add_b) in col_sums[x..len]
        .iter_mut()
        .zip(col_squares[x..len].iter_mut())
        .zip(leaving[x..len].iter())
        .zip(entering[x..len].iter())
    {
        let sub = u32::from(sub_b);
        let add = u32::from(add_b);
        *cs = cs.wrapping_add(add).wrapping_sub(sub);
        *csq = csq
            .wrapping_add(add.wrapping_mul(add))
            .wrapping_sub(sub.wrapping_mul(sub));
    }
    // Pass 2: L1-resident running prefix scan.
    prefix_pair_u32(col_sums, col_squares, pre_sums, pre_squares);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn slide_columns_avx2(
    leaving: &[u8],
    entering: &[u8],
    col_sums: &mut [u32],
    col_squares: &mut [u32],
    len: usize,
) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi32, _mm256_cvtepu8_epi32, _mm256_loadu_si256,
        _mm256_mullo_epi32, _mm256_storeu_si256, _mm256_sub_epi32, _mm_loadl_epi64,
    };
    let lp = leaving.as_ptr();
    let ep = entering.as_ptr();
    let sp = col_sums.as_mut_ptr();
    let qp = col_squares.as_mut_ptr();
    let mut x = 0usize;
    while x + 8 <= len {
        let lv = _mm256_cvtepu8_epi32(_mm_loadl_epi64(lp.add(x).cast::<__m128i>()));
        let en = _mm256_cvtepu8_epi32(_mm_loadl_epi64(ep.add(x).cast::<__m128i>()));
        let s = _mm256_sub_epi32(
            _mm256_add_epi32(_mm256_loadu_si256(sp.add(x).cast::<__m256i>()), en),
            lv,
        );
        let q = _mm256_sub_epi32(
            _mm256_add_epi32(
                _mm256_loadu_si256(qp.add(x).cast::<__m256i>()),
                _mm256_mullo_epi32(en, en),
            ),
            _mm256_mullo_epi32(lv, lv),
        );
        _mm256_storeu_si256(sp.add(x).cast::<__m256i>(), s);
        _mm256_storeu_si256(qp.add(x).cast::<__m256i>(), q);
        x = x.wrapping_add(8);
    }
    x
}

fn step_columns_and_prefix<const ADD: bool>(
    row: &[u8],
    col_sums: &mut [u32],
    col_squares: &mut [u32],
    pre_sums: &mut [u64],
    pre_squares: &mut [u64],
) {
    for ((cs, csq), &b) in col_sums
        .iter_mut()
        .zip(col_squares.iter_mut())
        .zip(row.iter())
    {
        let v = u32::from(b);
        let v2 = v.wrapping_mul(v);
        if ADD {
            *cs = cs.wrapping_add(v);
            *csq = csq.wrapping_add(v2);
        } else {
            *cs = cs.wrapping_sub(v);
            *csq = csq.wrapping_sub(v2);
        }
    }
    prefix_pair_u32(col_sums, col_squares, pre_sums, pre_squares);
}

#[inline]
fn prefix_pair_u32(
    col_sums: &[u32],
    col_squares: &[u32],
    pre_sums: &mut [u64],
    pre_squares: &mut [u64],
) {
    let (Some((_, pre_s)), Some((_, pre_sq))) =
        (pre_sums.split_first_mut(), pre_squares.split_first_mut())
    else {
        return;
    };
    let mut run_s = 0u64;
    let mut run_sq = 0u64;
    for (((&cs, &csq), ps), psq) in col_sums
        .iter()
        .zip(col_squares.iter())
        .zip(pre_s.iter_mut())
        .zip(pre_sq.iter_mut())
    {
        run_s = run_s.wrapping_add(u64::from(cs));
        run_sq = run_sq.wrapping_add(u64::from(csq));
        *ps = run_s;
        *psq = run_sq;
    }
}

fn prefix_sums_u32(columns: &[u32], prefix: &mut [u64]) {
    let Some((_, prefix)) = prefix.split_first_mut() else {
        return;
    };
    let mut running = 0u64;
    for (target, &value) in prefix.iter_mut().zip(columns) {
        running = running.wrapping_add(u64::from(value));
        *target = running;
    }
}

fn grayscale_percentile(image: &GrayImage, fraction: f64) -> u8 {
    let count = image.width().saturating_mul(image.height());
    if count == 0 {
        return 255;
    }
    let histogram = image.histogram();
    let target = ((count - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as u64;
    let mut cumulative = 0u64;
    for (value, frequency) in histogram.into_iter().enumerate() {
        cumulative += frequency;
        if cumulative > target {
            return value as u8;
        }
    }
    255
}

fn grayscale_percentile_excluding(image: &GrayImage, excluded: &BinaryImage, fraction: f64) -> u8 {
    let mut histogram = [0usize; 256];
    let mut count = 0usize;
    for y in 0..image.height() {
        for x in 0..image.width() {
            if !excluded.get(x, y) {
                histogram[image.get(x, y) as usize] += 1;
                count += 1;
            }
        }
    }
    if count == 0 {
        return 255;
    }
    let target = ((count - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as usize;
    let mut cumulative = 0usize;
    for (value, frequency) in histogram.into_iter().enumerate() {
        cumulative += frequency;
        if cumulative > target {
            return value as u8;
        }
    }
    255
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn reference_threshold_local_biased(
        image: &GrayImage,
        radius: usize,
        method: LocalThreshold,
        bias: i16,
    ) -> BinaryImage {
        let global_min = match method {
            LocalThreshold::Wolf {
                minimum_percentile, ..
            } => reference_grayscale_percentile(image, minimum_percentile),
            LocalThreshold::Sauvola { .. } => 0,
        };
        let mut max_deviation = 1.0f64;
        reference_for_each_local_stat(image, radius, |_x, _y, _mean, deviation| {
            max_deviation = max_deviation.max(deviation);
        });
        let mut output = BinaryImage::new(image.width(), image.height());
        reference_for_each_local_stat(image, radius, |x, y, mean, deviation| {
            let threshold = match method {
                LocalThreshold::Sauvola { k } => mean * (1.0 + k * (deviation / 128.0 - 1.0)),
                LocalThreshold::Wolf {
                    k, deviation_floor, ..
                } => {
                    let normalized =
                        deviation.max(deviation_floor) / max_deviation.max(deviation_floor);
                    mean - k * (1.0 - normalized) * (mean - f64::from(global_min))
                }
            };
            let value = image.get(x, y);
            let black = match method {
                LocalThreshold::Wolf { hard_ink, .. } if value <= hard_ink => true,
                LocalThreshold::Wolf { hard_paper, .. } if value >= hard_paper => false,
                _ => f64::from(value) < (threshold + f64::from(bias)).clamp(0.0, 255.0),
            };
            output.set(x, y, black);
        });
        output
    }

    fn reference_threshold_local_for_consensus(
        image: &GrayImage,
        radius: usize,
        method: LocalThreshold,
        bias: i16,
    ) -> BinaryImage {
        if image.width() == 0 || image.height() == 0 {
            return BinaryImage::new(image.width(), image.height());
        }
        let global_min = match method {
            LocalThreshold::Wolf {
                minimum_percentile, ..
            } => reference_grayscale_percentile(image, minimum_percentile),
            LocalThreshold::Sauvola { .. } => 0,
        };
        let mut max_deviation = 1.0f64;
        reference_for_each_local_stat(image, radius, |_x, _y, _mean, deviation| {
            max_deviation = max_deviation.max(deviation);
        });
        let low_variance_wolf = matches!(
            method,
            LocalThreshold::Wolf {
                deviation_floor,
                ..
            } if max_deviation <= deviation_floor
        );
        let mut output = BinaryImage::new(image.width(), image.height());
        reference_for_each_local_stat(image, radius, |x, y, mean, deviation| {
            let threshold = match method {
                LocalThreshold::Sauvola { k } => mean * (1.0 + k * (deviation / 128.0 - 1.0)),
                LocalThreshold::Wolf {
                    k, deviation_floor, ..
                } => {
                    let normalized = deviation / max_deviation.max(deviation_floor);
                    mean - k * (1.0 - normalized) * (mean - f64::from(global_min))
                }
            };
            let value = image.get(x, y);
            let black = match method {
                LocalThreshold::Wolf { hard_ink, .. } if value <= hard_ink => true,
                LocalThreshold::Wolf { hard_paper, .. } if value >= hard_paper => false,
                LocalThreshold::Wolf { .. } if low_variance_wolf => false,
                _ => f64::from(value) < (threshold + f64::from(bias)).clamp(0.0, 255.0),
            };
            output.set(x, y, black);
        });
        output
    }

    fn reference_multiscale_consensus(
        image: &GrayImage,
        radii: [usize; 3],
        method: LocalThreshold,
        bias: i16,
        supports_small_scale: impl Fn(usize, usize) -> bool + Sync,
    ) -> BinaryImage {
        let scales = radii
            .map(|radius| reference_threshold_local_for_consensus(image, radius, method, bias));
        BinaryImage::from_fn_parallel(image.width(), image.height(), |x, y| {
            (scales[1].get(x, y) && scales[2].get(x, y))
                || (scales[0].get(x, y) && supports_small_scale(x, y))
        })
    }

    fn reference_grayscale_percentile(image: &GrayImage, fraction: f64) -> u8 {
        let mut values = Vec::with_capacity(image.width() * image.height());
        for y in 0..image.height() {
            values.extend_from_slice(image.row(y));
        }
        if values.is_empty() {
            return 255;
        }
        values.sort_unstable();
        let target = ((values.len() - 1) as f64 * fraction.clamp(0.0, 1.0)).round() as usize;
        values[target]
    }

    fn reference_horizontal_window_stats(
        image: &GrayImage,
        y: usize,
        radius: usize,
    ) -> (Vec<u32>, Vec<u32>) {
        let mut sums = vec![0u32; image.width()];
        let mut squares = vec![0u32; image.width()];
        let mut sum = 0u32;
        let mut square = 0u32;
        for x in 0..image.width() {
            if x == 0 {
                for sx in 0..=radius.min(image.width().saturating_sub(1)) {
                    let value = u32::from(image.get(sx, y));
                    sum += value;
                    square += value * value;
                }
            } else {
                let entering = x
                    .saturating_add(radius)
                    .min(image.width().saturating_sub(1));
                if entering
                    > (x - 1)
                        .saturating_add(radius)
                        .min(image.width().saturating_sub(1))
                {
                    let value = u32::from(image.get(entering, y));
                    sum += value;
                    square += value * value;
                }
                if x > radius {
                    let leaving = x - radius - 1;
                    let value = u32::from(image.get(leaving, y));
                    sum -= value;
                    square -= value * value;
                }
            }
            sums[x] = sum;
            squares[x] = square;
        }
        (sums, squares)
    }

    fn reference_for_each_local_stat(
        image: &GrayImage,
        radius: usize,
        mut visit: impl FnMut(usize, usize, f64, f64),
    ) {
        if image.width() == 0 || image.height() == 0 {
            return;
        }
        let mut rows = VecDeque::<(usize, Vec<u32>, Vec<u32>)>::new();
        let mut vertical_sum = vec![0u64; image.width()];
        let mut vertical_square = vec![0u64; image.width()];
        let mut next_row = 0usize;
        for y in 0..image.height() {
            let first_row = y.saturating_sub(radius);
            let last_row = y.saturating_add(radius).min(image.height() - 1);
            while rows.front().is_some_and(|row| row.0 < first_row) {
                let (_, sums, squares) = rows.pop_front().unwrap();
                for x in 0..image.width() {
                    vertical_sum[x] -= u64::from(sums[x]);
                    vertical_square[x] -= u64::from(squares[x]);
                }
            }
            while next_row <= last_row {
                let (sums, squares) = reference_horizontal_window_stats(image, next_row, radius);
                for x in 0..image.width() {
                    vertical_sum[x] += u64::from(sums[x]);
                    vertical_square[x] += u64::from(squares[x]);
                }
                rows.push_back((next_row, sums, squares));
                next_row += 1;
            }
            let vertical_count = last_row - first_row + 1;
            for x in 0..image.width() {
                let horizontal_count =
                    x.saturating_add(radius).min(image.width() - 1) - x.saturating_sub(radius) + 1;
                let count = (horizontal_count * vertical_count) as f64;
                let mean = vertical_sum[x] as f64 / count;
                let deviation = (vertical_square[x] as f64 / count - mean * mean)
                    .max(0.0)
                    .sqrt();
                visit(x, y, mean, deviation);
            }
        }
    }

    fn random_image(width: usize, height: usize, padding: usize, state: &mut u64) -> GrayImage {
        let stride = width + padding;
        let mut data = vec![0u8; stride * height];
        for value in &mut data {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *value = (*state >> 32) as u8;
        }
        GrayImage::from_vec(width, height, stride, data).unwrap()
    }

    #[test]
    fn otsu_uses_midpoint_of_empty_tied_plateau() {
        let image = GrayImage::from_vec(4, 1, 4, vec![10, 10, 200, 200]).unwrap();
        assert_eq!(otsu_threshold(&image), 105);
        assert_eq!(threshold_global(&image, 10).count_black(), 0);
    }

    #[test]
    fn otsu_never_averages_across_an_inferior_gap() {
        let image = GrayImage::from_vec(6, 1, 6, vec![0, 106, 106, 149, 149, 255]).unwrap();
        let threshold = otsu_threshold(&image);
        // Both optimal plateaus are disjoint. Prefer the darker-pixel
        // preserving (higher threshold) optimum, not the inferior gap.
        assert_eq!(threshold, 202);
        assert_eq!(threshold_global(&image, threshold).count_black(), 5);
    }

    #[test]
    fn mokji_uses_edge_midpoints_and_falls_back_without_edges() {
        let flat = GrayImage::new(31, 21, 190);
        assert_eq!(
            mokji_threshold(
                &flat,
                DEFAULT_MOKJI_MAX_EDGE_WIDTH,
                DEFAULT_MOKJI_MIN_EDGE_MAGNITUDE
            ),
            128
        );

        let mut edge = GrayImage::new(31, 21, 30);
        for y in 0..edge.height() {
            for x in 15..edge.width() {
                edge.set(x, y, 230);
            }
        }
        assert_eq!(mokji_threshold(&edge, 5, 26), 130);
    }
    #[test]
    fn local_methods_find_dark_center() {
        let mut image = GrayImage::new(9, 9, 220);
        image.set(4, 4, 20);
        assert!(threshold_local(&image, 2, LocalThreshold::Sauvola { k: 0.34 }).get(4, 4));
        assert!(threshold_local(
            &image,
            2,
            LocalThreshold::Wolf {
                k: 0.5,
                deviation_floor: 2.0,
                minimum_percentile: 0.01,
                hard_ink: 48,
                hard_paper: 248,
            }
        )
        .get(4, 4));
    }

    #[test]
    fn wolf_uses_a_robust_minimum_and_hard_ink_paper_bounds() {
        let mut image = GrayImage::new(20, 20, 220);
        image.set(0, 0, 0);
        image.set(1, 1, 40);
        image.set(2, 2, 252);
        assert_eq!(grayscale_percentile(&image, 0.01), 220);
        let binary = threshold_local(
            &image,
            3,
            LocalThreshold::Wolf {
                k: 0.3,
                deviation_floor: 2.0,
                minimum_percentile: 0.01,
                hard_ink: 48,
                hard_paper: 248,
            },
        );
        assert!(binary.get(1, 1));
        assert!(!binary.get(2, 2));
    }

    #[test]
    fn grayscale_percentile_ignores_stride_padding() {
        let image = GrayImage::from_vec(
            3,
            2,
            6,
            vec![10, 20, 30, 255, 255, 255, 40, 50, 60, 255, 255, 255],
        )
        .unwrap();
        assert_eq!(
            grayscale_percentile(&image, 0.5),
            reference_grayscale_percentile(&image, 0.5)
        );
        assert_eq!(grayscale_percentile(&image, 0.5), 40);
    }

    #[test]
    fn wolf_excludes_masked_pixels_from_the_minimum_percentile() {
        let image = GrayImage::from_vec(6, 1, 6, vec![20, 20, 90, 110, 0, 250]).unwrap();
        let mut excluded = BinaryImage::new(6, 1);
        excluded.set(4, 0, true);
        excluded.set(5, 0, true);
        let method = LocalThreshold::Wolf {
            k: 0.5,
            deviation_floor: 2.0,
            minimum_percentile: 0.65,
            hard_ink: 0,
            hard_paper: 255,
        };

        // The included samples select 90, leaving only the first pixel black.
        let mask = threshold_local_biased_excluding(&image, &excluded, 1, method, -27);
        assert_eq!(mask.words(), &[0b100000 << 26]);
    }

    #[test]
    fn wolf_rounds_the_minimum_percentile_rank_over_sample_intervals() {
        let image = GrayImage::from_vec(4, 1, 4, vec![60, 80, 100, 140]).unwrap();
        let method = LocalThreshold::Wolf {
            k: 0.5,
            deviation_floor: 2.0,
            minimum_percentile: 0.4,
            hard_ink: 0,
            hard_paper: 255,
        };

        // The rank rounds to 1 of the three intervals, selecting 80.
        let mask = threshold_local_biased(&image, 1, method, 0);
        assert_eq!(mask.words(), &[0b1010 << 28]);
    }

    /// Compact serial summed-area table reference for unit testing streaming equivalence.
    struct ReferenceTable {
        width: usize,
        height: usize,
        stride: usize,
        sums: Vec<u64>,
        squared_sums: Vec<u64>,
        counts: Option<Vec<u64>>,
    }

    impl ReferenceTable {
        fn new(image: &GrayImage, excluded: Option<&BinaryImage>) -> Self {
            let (width, height) = (image.width(), image.height());
            let stride = width + 1;
            let len = stride * (height + 1);
            let mut sums = vec![0u64; len];
            let mut squared_sums = vec![0u64; len];
            let mut counts = excluded.map(|_| vec![0u64; len]);
            for y in 0..height {
                let mut rs = 0u64;
                let mut rsq = 0u64;
                let mut rc = 0u64;
                for x in 0..width {
                    if !excluded.is_some_and(|m| m.get(x, y)) {
                        let v = u64::from(image.get(x, y));
                        rs += v;
                        rsq += v * v;
                        rc += 1;
                    }
                    let idx = (y + 1) * stride + (x + 1);
                    let up = y * stride + (x + 1);
                    sums[idx] = sums[up] + rs;
                    squared_sums[idx] = squared_sums[up] + rsq;
                    if let Some(c) = counts.as_mut() {
                        c[idx] = c[up] + rc;
                    }
                }
            }
            Self {
                width,
                height,
                stride,
                sums,
                squared_sums,
                counts,
            }
        }

        fn rect_sum(&self, table: &[u64], x0: usize, y0: usize, x1: usize, y1: usize) -> u64 {
            table[y1 * self.stride + x1] + table[y0 * self.stride + x0]
                - table[y0 * self.stride + x1]
                - table[y1 * self.stride + x0]
        }

        fn mean_and_deviation(&self, x: usize, y: usize, radius: usize) -> Option<(f64, f64)> {
            let x0 = x.saturating_sub(radius);
            let y0 = y.saturating_sub(radius);
            let x1 = x.saturating_add(radius).min(self.width - 1) + 1;
            let y1 = y.saturating_add(radius).min(self.height - 1) + 1;
            let count = match &self.counts {
                Some(counts) => {
                    let c = self.rect_sum(counts, x0, y0, x1, y1);
                    if c == 0 {
                        return None;
                    }
                    c as f64
                }
                None => ((x1 - x0) * (y1 - y0)) as f64,
            };
            let sum = self.rect_sum(&self.sums, x0, y0, x1, y1);
            let sq = self.rect_sum(&self.squared_sums, x0, y0, x1, y1);
            let mean = sum as f64 / count;
            let variance = (sq as f64 / count - mean * mean).max(0.0);
            Some((mean, variance.sqrt()))
        }
    }

    #[test]
    fn fused_unmasked_multiscale_consensus_is_bit_exact_to_independent_scales() {
        let mut state = 0x3141_5926_5358_9793;
        let method = LocalThreshold::Wolf {
            k: 0.2,
            deviation_floor: 2.0,
            minimum_percentile: 0.01,
            hard_ink: 48,
            hard_paper: 248,
        };
        let radii = [2, 7, 19];
        let supports_small_scale = |x: usize, y: usize| (x * 7 + y * 13) % 19 < 8;
        for (width, height, padding) in
            [(1, 1, 0), (1, 7, 3), (7, 1, 2), (29, 17, 5), (137, 131, 3)]
        {
            let image = random_image(width, height, padding, &mut state);
            let expected =
                reference_multiscale_consensus(&image, radii, method, -4, supports_small_scale);
            let actual = threshold_local_multiscale_biased_for_consensus(
                &image,
                radii,
                method,
                -4,
                supports_small_scale,
            );
            assert_eq!(
                actual.words(),
                expected.words(),
                "{width}x{height} with {padding} padding"
            );
        }
    }

    #[test]
    fn fused_unmasked_multiscale_consensus_preserves_zero_dimensions() {
        let method = LocalThreshold::Sauvola { k: 0.34 };
        for (width, height) in [(0, 0), (0, 3), (3, 0)] {
            let mut state = 0x70d6_5f21_49bc_8a12;
            let image = random_image(width, height, 4, &mut state);
            let actual = threshold_local_multiscale_biased_for_consensus(
                &image,
                [0, 1, usize::MAX],
                method,
                0,
                |_, _| true,
            );
            assert_eq!((actual.width(), actual.height()), (width, height));
            assert_eq!(actual.count_black(), 0);
        }
    }

    #[test]
    fn consensus_wolf_abstains_on_low_variance_paper_but_keeps_hard_ink() {
        let mut image = GrayImage::new(31, 23, 220);
        for y in 0..image.height() {
            for x in 0..image.width() {
                image.set(x, y, 219 + ((x * 5 + y * 3) % 3) as u8);
            }
        }
        let method = LocalThreshold::Wolf {
            k: 0.2,
            deviation_floor: 2.0,
            minimum_percentile: 0.01,
            hard_ink: 48,
            hard_paper: 248,
        };
        let flat_consensus_scale =
            local_threshold(&image, None, [4], method, 0, false, SingleScale);
        assert_eq!(flat_consensus_scale.count_black(), 0);

        image.set(15, 11, 40);
        let with_hard_ink = local_threshold(&image, None, [4], method, 0, false, SingleScale);
        assert!(with_hard_ink.get(15, 11));
    }

    #[test]
    fn local_thresholds_are_byte_identical_to_sliding_window_reference() {
        let mut state = 0x4f1b_a923_d7e6_508c;
        let cases = [(1, 1, 0), (2, 7, 3), (17, 13, 0), (33, 19, 5), (64, 41, 1)];
        let methods = [
            LocalThreshold::Sauvola { k: 0.34 },
            LocalThreshold::Sauvola { k: 0.17 },
            LocalThreshold::Wolf {
                k: 0.2,
                deviation_floor: 2.0,
                minimum_percentile: 0.01,
                hard_ink: 48,
                hard_paper: 248,
            },
            LocalThreshold::Wolf {
                k: 0.57,
                deviation_floor: 5.5,
                minimum_percentile: 0.13,
                hard_ink: 31,
                hard_paper: 239,
            },
        ];
        for (width, height, padding) in cases {
            let image = random_image(width, height, padding, &mut state);
            for radius in [0, 1, 3, 16, usize::MAX] {
                for method in methods {
                    for bias in [-23, 0, 19] {
                        let expected =
                            reference_threshold_local_biased(&image, radius, method, bias);
                        let actual = threshold_local_biased(&image, radius, method, bias);
                        assert_eq!(
                            actual.words(),
                            expected.words(),
                            "{width}x{height}, radius {radius}, method {method:?}, bias {bias}"
                        );
                    }
                }
            }
        }
    }

    /// Serial table-driven thresholding oracle for verifying exact equivalence.
    fn table_reference<const N: usize>(
        image: &GrayImage,
        excluded: Option<&BinaryImage>,
        table: &ReferenceTable,
        radii: [usize; N],
        method: LocalThreshold,
        bias: i16,
        floor_local_wolf_deviation: bool,
        decide: impl Fn(usize, usize, [bool; N]) -> bool,
    ) -> BinaryImage {
        let (width, height) = (image.width(), image.height());
        if width == 0 || height == 0 {
            return BinaryImage::new(width, height);
        }
        let global_min = match method {
            LocalThreshold::Wolf {
                minimum_percentile, ..
            } => excluded.map_or_else(
                || grayscale_percentile(image, minimum_percentile),
                |excluded| grayscale_percentile_excluding(image, excluded, minimum_percentile),
            ),
            LocalThreshold::Sauvola { .. } => 0,
        };
        let mut max_deviations = [1.0f64; N];
        if matches!(method, LocalThreshold::Wolf { .. }) {
            for y in 0..height {
                for x in 0..width {
                    for (index, &radius) in radii.iter().enumerate() {
                        max_deviations[index] = max_deviations[index]
                            .max(table.mean_and_deviation(x, y, radius).map_or(0.0, |v| v.1));
                    }
                }
            }
        }
        let mut output = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                if excluded.is_some_and(|excluded| excluded.get(x, y)) {
                    continue;
                }
                let value = image.get(x, y);
                let mut black = [false; N];
                for (index, &radius) in radii.iter().enumerate() {
                    let Some((mean, deviation)) = table.mean_and_deviation(x, y, radius) else {
                        continue;
                    };
                    let threshold = match method {
                        LocalThreshold::Sauvola { k } => {
                            mean * (1.0 + k * (deviation / 128.0 - 1.0))
                        }
                        LocalThreshold::Wolf {
                            k, deviation_floor, ..
                        } => {
                            let local = if floor_local_wolf_deviation {
                                deviation.max(deviation_floor)
                            } else {
                                deviation
                            };
                            let normalized = local / max_deviations[index].max(deviation_floor);
                            mean - k * (1.0 - normalized) * (mean - f64::from(global_min))
                        }
                    };
                    let low_variance = matches!(
                        method,
                        LocalThreshold::Wolf { deviation_floor, .. }
                            if !floor_local_wolf_deviation
                                && max_deviations[index] <= deviation_floor
                    );
                    black[index] = match method {
                        LocalThreshold::Wolf { hard_ink, .. } if value <= hard_ink => true,
                        LocalThreshold::Wolf { hard_paper, .. } if value >= hard_paper => false,
                        LocalThreshold::Wolf { .. } if low_variance => false,
                        _ => f64::from(value) < (threshold + f64::from(bias)).clamp(0.0, 255.0),
                    };
                }
                output.set(x, y, decide(x, y, black));
            }
        }
        output
    }

    fn patterned_mask(width: usize, height: usize, state: &mut u64) -> BinaryImage {
        let mut excluded = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                excluded.set(x, y, (x / 5 + y / 4) % 3 == 0 || *state >> 61 == 0);
            }
        }
        excluded
    }

    const WOLF: LocalThreshold = LocalThreshold::Wolf {
        k: 0.2,
        deviation_floor: 2.0,
        minimum_percentile: 0.01,
        hard_ink: 48,
        hard_paper: 248,
    };

    #[test]
    fn streaming_windows_match_full_and_masked_tables_from_any_strip_start() {
        let mut state = 0x5354_5245_414d_5749;
        for (width, height, padding) in [(1, 1, 0), (1, 9, 2), (9, 1, 1), (23, 17, 3)] {
            let image = random_image(width, height, padding, &mut state);
            let excluded = patterned_mask(width, height, &mut state);
            let full = ReferenceTable::new(&image, None);
            let masked = ReferenceTable::new(&image, Some(&excluded));
            let radii = [0, 1, 4, height.saturating_sub(1), usize::MAX];
            for strip_start in [0, height / 2, height - 1] {
                let mut unmasked_windows = StreamingWindows::new(&image, None, radii);
                let mut masked_windows = StreamingWindows::new(&image, Some(&excluded), radii);
                for y in strip_start..height {
                    unmasked_windows.advance_to(y);
                    masked_windows.advance_to(y);
                    for x in 0..width {
                        for (index, radius) in radii.into_iter().enumerate() {
                            let bits = |value: Option<(f64, f64)>| {
                                value.map(|value| (value.0.to_bits(), value.1.to_bits()))
                            };
                            assert_eq!(
                                bits(unmasked_windows.mean_and_deviation(index, x)),
                                bits(full.mean_and_deviation(x, y, radius)),
                                "{width}x{height} ({x},{y}) radius {radius}"
                            );
                            assert_eq!(
                                bits(masked_windows.mean_and_deviation(index, x)),
                                bits(masked.mean_and_deviation(x, y, radius)),
                                "masked {width}x{height} ({x},{y}) radius {radius}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn streaming_strips_are_bit_exact_to_table_driven_thresholds() {
        let mut state = 0x5354_5249_5045_5845;
        let methods = [
            LocalThreshold::Sauvola { k: 0.34 },
            WOLF,
            LocalThreshold::Wolf {
                k: 0.57,
                deviation_floor: 5.5,
                minimum_percentile: 0.13,
                hard_ink: 31,
                hard_paper: 239,
            },
        ];
        let supports_small_scale = |x: usize, y: usize| (x * 7 + y * 13) % 19 < 8;
        for (width, height, padding) in [(1, 1, 0), (5, 1, 2), (1, 6, 0), (37, 29, 3), (70, 67, 1)]
        {
            let image = random_image(width, height, padding, &mut state);
            let excluded = patterned_mask(width, height, &mut state);
            let full = ReferenceTable::new(&image, None);
            let masked = ReferenceTable::new(&image, Some(&excluded));
            for strip_rows in [1, 3, 7, 32, height] {
                for method in methods {
                    for bias in [-11, 0, 9] {
                        for mask in [None, Some(&excluded)] {
                            let table = if mask.is_none() { &full } else { &masked };
                            for floor in [false, true] {
                                for radius in [0, 2, 9, height, usize::MAX] {
                                    let single = |_: usize, _: usize, [black]: [bool; 1]| black;
                                    assert_eq!(
                                        local_threshold_in_strips(
                                            &image,
                                            mask,
                                            [radius],
                                            method,
                                            bias,
                                            floor,
                                            SingleScale,
                                            strip_rows,
                                        ),
                                        table_reference(
                                            &image,
                                            mask,
                                            table,
                                            [radius],
                                            method,
                                            bias,
                                            floor,
                                            single,
                                        ),
                                        "{width}x{height} strip {strip_rows} radius {radius} \
                                     {method:?} bias {bias} masked {} floor {floor}",
                                        mask.is_some()
                                    );
                                }
                            }
                            let decide = |x: usize, y: usize, black: [bool; 3]| {
                                consensus(x, y, black, &supports_small_scale)
                            };
                            for radii in [[2, 7, 19], [0, 1, usize::MAX], [8, 20, 40]] {
                                assert_eq!(
                                    local_threshold_in_strips(
                                        &image,
                                        mask,
                                        radii,
                                        method,
                                        bias,
                                        false,
                                        ConsensusScale(&supports_small_scale),
                                        strip_rows,
                                    ),
                                    table_reference(
                                        &image, mask, table, radii, method, bias, false, decide,
                                    ),
                                    "{width}x{height} strip {strip_rows} radii {radii:?} \
                                 {method:?} bias {bias} masked {}",
                                    mask.is_some()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn public_threshold_entry_points_match_table_driven_thresholds() {
        let mut state = 0x5055_424c_4943_4150;
        let image = random_image(137, 131, 3, &mut state);
        let excluded = patterned_mask(137, 131, &mut state);
        let full = ReferenceTable::new(&image, None);
        let masked = ReferenceTable::new(&image, Some(&excluded));
        let supports_small_scale = |x: usize, y: usize| (x * 7 + y * 13) % 19 < 8;
        let decide =
            |x: usize, y: usize, black: [bool; 3]| consensus(x, y, black, &supports_small_scale);
        let single = |_: usize, _: usize, [black]: [bool; 1]| black;
        let radii = [2, 7, 19];
        assert_eq!(
            threshold_local_multiscale_biased_for_consensus(
                &image,
                radii,
                WOLF,
                -4,
                supports_small_scale
            ),
            table_reference(&image, None, &full, radii, WOLF, -4, false, decide)
        );
        assert_eq!(
            threshold_local_multiscale_biased_excluding_for_consensus(
                &image,
                &excluded,
                radii,
                WOLF,
                -4,
                supports_small_scale
            ),
            table_reference(
                &image,
                Some(&excluded),
                &masked,
                radii,
                WOLF,
                -4,
                false,
                decide
            )
        );
        assert_eq!(
            threshold_local_biased_excluding(&image, &excluded, 9, WOLF, 3),
            table_reference(&image, Some(&excluded), &masked, [9], WOLF, 3, true, single)
        );
        assert_eq!(
            threshold_local_biased(&image, 9, WOLF, 3),
            table_reference(&image, None, &full, [9], WOLF, 3, true, single)
        );
    }

    #[test]
    fn threshold_global_biased_word_path_matches_pixel_loop_across_sizes() {
        let mut state = 0x474c_4f42_414c_5448_u64;
        for (width, height, pad) in [(0, 0, 0), (1, 1, 0), (33, 17, 5), (257, 263, 3)] {
            let mut image = GrayImage::with_stride(width, height, width + pad, 0);
            for y in 0..height {
                for x in 0..width {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    image.set(x, y, (state >> 56) as u8);
                }
            }
            for (threshold, bias) in [(0, 0), (128, -10), (200, 100), (10, -50)] {
                let effective = (i16::from(threshold) + bias).clamp(0, 255) as u8;
                let mut expected = BinaryImage::new(width, height);
                for y in 0..height {
                    for x in 0..width {
                        expected.set(x, y, image.get(x, y) < effective);
                    }
                }
                assert_eq!(
                    threshold_global_biased(&image, threshold, bias),
                    expected,
                    "{width}x{height} threshold={threshold} bias={bias}"
                );
            }
        }
    }

    #[test]
    fn empty_exclusion_mask_matches_unmasked_and_preserves_deviation_floor_policy() {
        let mut state = 0x05a0_e397_1122_3344;
        // Include a low-variance paper patch where `floor_local_wolf_deviation = true`
        // (single-window excluding) and `false` (3-scale consensus) differ.
        let mut low_var = GrayImage::new(41, 37, 220);
        for y in 0..low_var.height() {
            for x in 0..low_var.width() {
                low_var.set(x, y, 219 + ((x * 5 + y * 3) % 3) as u8);
            }
        }
        let noisy = random_image(67, 53, 4, &mut state);
        let radii = [2, 6, 15];
        let supports_small = |x: usize, y: usize| (x * 7 + y * 13) % 19 < 8;
        let single_ref = |_: usize, _: usize, [black]: [bool; 1]| black;
        let consensus_ref =
            |x: usize, y: usize, black: [bool; 3]| consensus(x, y, black, &supports_small);

        for image in [&low_var, &noisy] {
            let empty = BinaryImage::new(image.width(), image.height());
            let masked_integrals = ReferenceTable::new(image, Some(&empty));
            for bias in [-7, 0, 5] {
                assert_eq!(
                    threshold_local_biased_excluding(image, &empty, 6, WOLF, bias),
                    table_reference(
                        image,
                        Some(&empty),
                        &masked_integrals,
                        [6],
                        WOLF,
                        bias,
                        true,
                        single_ref,
                    ),
                );
                assert_eq!(
                    threshold_local_biased_excluding(image, &empty, 6, WOLF, bias),
                    threshold_local_biased(image, 6, WOLF, bias),
                );
                assert_eq!(
                    threshold_local_multiscale_biased_excluding_for_consensus(
                        image,
                        &empty,
                        radii,
                        WOLF,
                        bias,
                        supports_small,
                    ),
                    table_reference(
                        image,
                        Some(&empty),
                        &masked_integrals,
                        radii,
                        WOLF,
                        bias,
                        false,
                        consensus_ref,
                    ),
                );
                assert_eq!(
                    threshold_local_multiscale_biased_excluding_for_consensus(
                        image,
                        &empty,
                        radii,
                        WOLF,
                        bias,
                        supports_small,
                    ),
                    threshold_local_multiscale_biased_for_consensus(
                        image,
                        radii,
                        WOLF,
                        bias,
                        supports_small,
                    ),
                );
            }
        }
    }

    #[test]
    #[should_panic]
    fn empty_exclusion_mask_still_validates_dimensions() {
        let image = GrayImage::new(10, 10, 200);
        let wrong_size = BinaryImage::new(10, 9);
        let _ = threshold_local_biased_excluding(&image, &wrong_size, 3, WOLF, 0);
    }

    #[test]
    fn partial_mask_fast_paths_and_consensus_short_circuit_are_bit_exact() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut state = 0x05b0_abcd_ef01_2345;
        let image = random_image(97, 83, 3, &mut state);
        // Large contiguous excluded picture box in the middle leaves fully-included
        // rows above/below, partially-masked boundary windows, and fully-excluded
        // interior windows.
        let mut excluded = BinaryImage::new(image.width(), image.height());
        for y in 26..58 {
            for x in 30..68 {
                excluded.set(x, y, true);
            }
        }
        let masked_integrals = ReferenceTable::new(&image, Some(&excluded));
        let radii = [2, 6, 14];
        let support_fn = |x: usize, y: usize| (x * 11 + y * 5) % 17 < 6;
        let consensus_ref =
            |x: usize, y: usize, black: [bool; 3]| consensus(x, y, black, &support_fn);

        for bias in [-12, 0, 8] {
            let calls = AtomicUsize::new(0);
            let actual = threshold_local_multiscale_biased_excluding_for_consensus(
                &image,
                &excluded,
                radii,
                WOLF,
                bias,
                |x, y| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    support_fn(x, y)
                },
            );
            let expected = table_reference(
                &image,
                Some(&excluded),
                &masked_integrals,
                radii,
                WOLF,
                bias,
                false,
                consensus_ref,
            );
            assert_eq!(actual, expected, "partial mask multiscale bias={bias}");
            let unexcluded_pixels = image.width() * image.height() - excluded.count_black();
            // Short-circuiting must skip `supports_small_scale` whenever
            // `medium && large` is already true (and on `hard_paper` pixels).
            assert!(
                calls.load(Ordering::Relaxed) < unexcluded_pixels,
                "expected short-circuit to skip supports_small_scale on some pixels"
            );
        }
    }

    #[test]
    fn threshold_global_biased_preserves_msb_bit_order_across_all_32_positions() {
        for bit in 0..32usize {
            let mut image = GrayImage::new(65, 3, 200);
            image.set(bit, 0, 10);
            image.set(32 + bit, 1, 10);
            image.set(64, 2, 10);
            let actual = threshold_global_biased(&image, 100, 0);
            for y in 0..3 {
                for x in 0..65 {
                    let expected =
                        (y == 0 && x == bit) || (y == 1 && x == 32 + bit) || (y == 2 && x == 64);
                    assert_eq!(actual.get(x, y), expected, "bit={bit} ({x},{y})");
                }
            }
        }
    }
}
