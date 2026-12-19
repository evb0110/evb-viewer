use crate::parallel::{self, prelude::*};
use crate::{BinaryImage, GrayImage};
#[cfg(test)]
use std::collections::VecDeque;

/// Rectangular grayscale erosion (the local maximum) with black outside.
///
/// This follows the dark-foreground convention used by scan cleanup: erosion
/// shrinks dark structures, while dilation expands them.
pub fn erode_gray(source: &GrayImage, radius_x: usize, radius_y: usize) -> GrayImage {
    rectangular_gray(source, radius_x, radius_y, true)
}

/// Rectangular grayscale dilation (the local minimum) with white outside.
pub fn dilate_gray(source: &GrayImage, radius_x: usize, radius_y: usize) -> GrayImage {
    rectangular_gray(source, radius_x, radius_y, false)
}

/// Rectangular grayscale morphological gradient (`erode_gray - dilate_gray`,
/// i.e. local maximum minus local minimum) computed in a single band-fused pass.
pub fn morphological_gradient_gray(
    source: &GrayImage,
    radius_x: usize,
    radius_y: usize,
) -> GrayImage {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return GrayImage::new(width, height, 0);
    }
    let radius_x = radius_x.min(width - 1);
    let radius_y = radius_y.min(height - 1);
    if radius_x == 0 && radius_y == 0 {
        return GrayImage::new(width, height, 0);
    }
    let parallel = width.saturating_mul(height) >= PARALLEL_PIXELS;
    if radius_x == 1 && radius_y == 1 && width >= 3 && height >= 3 {
        return morphological_gradient_3x3(source, parallel);
    }
    let band_rows = default_band_rows(height, radius_y, parallel);
    let mut output = GrayImage::new(width, height, 0);
    for_each_chunk(
        output.data_mut(),
        width * band_rows,
        parallel,
        |scratch: &mut GradientBandScratch, (band, out_rows)| {
            let first_y = band * band_rows;
            let count = out_rows.len() / width;
            let end_y = first_y + count;
            scratch.max_band.resize(count * width, 0);
            scratch.min_band.resize(count * width, 0);
            compute_band_extreme(
                source,
                first_y,
                end_y,
                radius_x,
                radius_y,
                true,
                &mut scratch.max_band,
                &mut scratch.band,
            );
            compute_band_extreme(
                source,
                first_y,
                end_y,
                radius_x,
                radius_y,
                false,
                &mut scratch.min_band,
                &mut scratch.band,
            );
            for ((d, &mx), &mn) in out_rows
                .iter_mut()
                .zip(&scratch.max_band)
                .zip(&scratch.min_band)
            {
                *d = mx.saturating_sub(mn);
            }
        },
    );
    output
}

fn default_band_rows(height: usize, radius_y: usize, parallel: bool) -> usize {
    if !parallel {
        return height;
    }
    let block_len = radius_y * 2 + 1;
    height
        .div_ceil(parallel::current_num_threads().saturating_mul(2).max(1))
        .max(block_len.saturating_mul(2))
        .max(MINIMUM_BAND_ROWS)
        .min(height)
}

fn for_each_chunk<S: Default>(
    data: &mut [u8],
    chunk_len: usize,
    parallel: bool,
    f: impl Fn(&mut S, (usize, &mut [u8])) + Sync + Send,
) {
    if parallel {
        data.par_chunks_mut(chunk_len)
            .enumerate()
            .for_each_init(S::default, f);
    } else {
        let mut scratch = S::default();
        data.chunks_mut(chunk_len)
            .enumerate()
            .for_each(|item| f(&mut scratch, item));
    }
}

#[derive(Default)]
struct GradientBandScratch {
    band: BandedGrayScratch,
    max_band: Vec<u8>,
    min_band: Vec<u8>,
}

#[derive(Default)]
pub struct BandedGrayScratch {
    horiz_scratch: HorizontalGrayScratch,
    horiz_rows: Vec<u8>,
    vert: VerticalGrayScratch,
}

/// Computes rectangular grayscale erosion (`maximum = true`) or dilation
/// (`maximum = false`) for output rows `first_y..end_y` into `out_rows`
/// (length `(end_y - first_y) * source.width()`), keeping all intermediate
/// state inside `scratch` with zero full-image allocations.
#[allow(clippy::too_many_arguments)]
pub fn rectangular_gray_band_into(
    source: &GrayImage,
    first_y: usize,
    end_y: usize,
    radius_x: usize,
    radius_y: usize,
    maximum: bool,
    out_rows: &mut [u8],
    scratch: &mut BandedGrayScratch,
) {
    let width = source.width();
    let height = source.height();
    debug_assert_eq!(out_rows.len(), (end_y - first_y) * width);
    if width == 0 || height == 0 || first_y >= end_y {
        return;
    }
    let rx = radius_x.min(width - 1);
    let ry = radius_y.min(height - 1);
    compute_band_extreme(source, first_y, end_y, rx, ry, maximum, out_rows, scratch);
}

#[allow(clippy::too_many_arguments)]
fn compute_band_extreme(
    source: &GrayImage,
    first_y: usize,
    end_y: usize,
    radius_x: usize,
    radius_y: usize,
    maximum: bool,
    out_rows: &mut [u8],
    scratch: &mut BandedGrayScratch,
) {
    let width = source.width();
    let height = source.height();
    if radius_y == 0 {
        for y in first_y..end_y {
            let dst = &mut out_rows[(y - first_y) * width..(y - first_y + 1) * width];
            if radius_x == 0 {
                dst.copy_from_slice(source.row(y));
            } else {
                horizontal_gray_line(
                    source.row(y),
                    radius_x,
                    maximum,
                    dst,
                    &mut scratch.horiz_scratch,
                );
            }
        }
        return;
    }
    if radius_y >= height - 1 {
        let mut combined = vec![0u8; width];
        if radius_x == 0 {
            combined.copy_from_slice(source.row(0));
            for y in 1..height {
                combine_gray_in_place(&mut combined, source.row(y), maximum);
            }
        } else {
            let mut row_tmp = vec![0u8; width];
            horizontal_gray_line(
                source.row(0),
                radius_x,
                maximum,
                &mut combined,
                &mut scratch.horiz_scratch,
            );
            for y in 1..height {
                horizontal_gray_line(
                    source.row(y),
                    radius_x,
                    maximum,
                    &mut row_tmp,
                    &mut scratch.horiz_scratch,
                );
                combine_gray_in_place(&mut combined, &row_tmp, maximum);
            }
        }
        for row in out_rows.chunks_exact_mut(width) {
            row.copy_from_slice(&combined);
        }
        return;
    }
    if radius_x == 0 {
        vertical_gray_band_with(
            width,
            height,
            |r| source.row(r),
            first_y,
            out_rows,
            radius_y,
            maximum,
            &mut scratch.vert,
        );
        return;
    }
    let block_len = radius_y * 2 + 1;
    let min_src = (first_y.saturating_sub(radius_y) / block_len) * block_len;
    let last_low_block_end = (((end_y - 1).saturating_sub(radius_y) / block_len) + 1) * block_len;
    let last_high_end = (end_y - 1).saturating_add(radius_y) + 1;
    let max_src = last_low_block_end.max(last_high_end).min(height);
    let src_count = max_src - min_src;
    scratch.horiz_rows.resize(src_count * width, 0);
    for (idx, r) in (min_src..max_src).enumerate() {
        let dst = &mut scratch.horiz_rows[idx * width..(idx + 1) * width];
        horizontal_gray_line(
            source.row(r),
            radius_x,
            maximum,
            dst,
            &mut scratch.horiz_scratch,
        );
    }
    let horiz = &scratch.horiz_rows;
    vertical_gray_band_with(
        width,
        height,
        |r| {
            let off = (r - min_src) * width;
            &horiz[off..off + width]
        },
        first_y,
        out_rows,
        radius_y,
        maximum,
        &mut scratch.vert,
    );
}

fn morphological_gradient_3x3(source: &GrayImage, parallel: bool) -> GrayImage {
    let width = source.width();
    let height = source.height();
    let mut output = GrayImage::new(width, height, 0);
    for_each_chunk(
        output.data_mut(),
        width,
        parallel,
        |(v_max, v_min): &mut (Vec<u8>, Vec<u8>), (y, dst)| {
            v_max.resize(width, 0);
            v_min.resize(width, 0);
            let top = source.row(y.saturating_sub(1));
            let mid = source.row(y);
            let bot = source.row((y + 1).min(height - 1));
            combine_gray_into(v_max, top, mid, true);
            combine_gray_in_place(v_max, bot, true);
            combine_gray_into(v_min, top, mid, false);
            combine_gray_in_place(v_min, bot, false);
            let (vx, vn) = (v_max.as_slice(), v_min.as_slice());
            dst[0] = vx[0].max(vx[1]).saturating_sub(vn[0].min(vn[1]));
            for x in 1..width - 1 {
                dst[x] = vx[x - 1]
                    .max(vx[x])
                    .max(vx[x + 1])
                    .saturating_sub(vn[x - 1].min(vn[x]).min(vn[x + 1]));
            }
            dst[width - 1] = vx[width - 2]
                .max(vx[width - 1])
                .saturating_sub(vn[width - 2].min(vn[width - 1]));
        },
    );
    output
}

const PARALLEL_PIXELS: usize = 65_536;
const MINIMUM_BAND_ROWS: usize = 64;

/// Separable sliding-window extreme using band-fused horizontal logarithmic
/// doubling + vertical van Herk / Gil-Werman prefix/suffix blocks.
/// Min and max on `u8` are associative and idempotent, so every pass is
/// bit-identical to the direct rectangular window.
fn rectangular_gray(
    source: &GrayImage,
    radius_x: usize,
    radius_y: usize,
    maximum: bool,
) -> GrayImage {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return source.clone();
    }
    let parallel = width.saturating_mul(height) >= PARALLEL_PIXELS;
    let clamped_y = radius_y.min(height - 1);
    let band_rows = default_band_rows(height, clamped_y, parallel);
    rectangular_gray_banded(source, radius_x, clamped_y, maximum, band_rows, parallel)
}

fn pack_gray(source: &GrayImage) -> GrayImage {
    let width = source.width();
    let height = source.height();
    if source.stride() == width {
        return source.clone();
    }
    let mut packed = GrayImage::new(width, height, 0);
    for (y, row) in packed.data_mut().chunks_exact_mut(width).enumerate() {
        row.copy_from_slice(source.row(y));
    }
    packed
}

fn rectangular_gray_banded(
    source: &GrayImage,
    radius_x: usize,
    radius_y: usize,
    maximum: bool,
    band_rows: usize,
    parallel: bool,
) -> GrayImage {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return source.clone();
    }
    let radius_x = radius_x.min(width - 1);
    let radius_y = radius_y.min(height - 1);
    if radius_x == 0 && radius_y == 0 {
        return pack_gray(source);
    }
    if radius_x == 1 && radius_y == 1 && width >= 3 && height >= 3 {
        return rectangular_gray_3x3(source, maximum, parallel);
    }
    let band_rows = band_rows.clamp(1, height);
    let mut output = GrayImage::new(width, height, 0);
    for_each_chunk(
        output.data_mut(),
        width * band_rows,
        parallel,
        |scratch: &mut BandedGrayScratch, (band, rows)| {
            let first_y = band * band_rows;
            let end_y = first_y + rows.len() / width;
            compute_band_extreme(
                source, first_y, end_y, radius_x, radius_y, maximum, rows, scratch,
            );
        },
    );
    output
}

/// Single-pass L1-resident 3x3 grayscale extreme (eliminates the full-image
/// horizontal intermediate buffer and van Herk suffix allocation for radius 1).
fn rectangular_gray_3x3(source: &GrayImage, maximum: bool, parallel: bool) -> GrayImage {
    let width = source.width();
    let height = source.height();
    let mut output = GrayImage::new(width, height, 0);
    let extreme = |a: u8, b: u8| if maximum { a.max(b) } else { a.min(b) };
    for_each_chunk(
        output.data_mut(),
        width,
        parallel,
        |v_row: &mut Vec<u8>, (y, dst)| {
            v_row.resize(width, 0);
            let top = source.row(y.saturating_sub(1));
            let mid = source.row(y);
            let bot = source.row((y + 1).min(height - 1));
            combine_gray_into(v_row, top, mid, maximum);
            combine_gray_in_place(v_row, bot, maximum);
            let v = v_row.as_slice();
            dst[0] = extreme(v[0], v[1]);
            combine_gray_into(
                &mut dst[1..width - 1],
                &v[..width - 2],
                &v[1..width - 1],
                maximum,
            );
            combine_gray_in_place(&mut dst[1..width - 1], &v[2..width], maximum);
            dst[width - 1] = extreme(v[width - 2], v[width - 1]);
        },
    );
    output
}

#[derive(Default)]
struct HorizontalGrayScratch {
    buf_a: Vec<u8>,
    buf_b: Vec<u8>,
}

/// Computes the clamped horizontal `[x - radius, x + radius]` extreme into `dst`.
///
/// Requires `1 <= radius < src.len()`.
fn horizontal_gray_line(
    src: &[u8],
    radius: usize,
    maximum: bool,
    dst: &mut [u8],
    scratch: &mut HorizontalGrayScratch,
) {
    let width = src.len();
    debug_assert_eq!(dst.len(), width);
    debug_assert!(radius > 0 && radius < width);
    if radius >= width - 1 {
        dst.fill(row_extreme(src, maximum));
        return;
    }

    let window = radius * 2 + 1;
    let padded_len = width + radius * 2;
    scratch.buf_a.resize(padded_len, 0);
    scratch.buf_b.resize(padded_len, 0);

    scratch.buf_a[..radius].fill(src[0]);
    scratch.buf_a[radius..radius + width].copy_from_slice(src);
    scratch.buf_a[radius + width..padded_len].fill(src[width - 1]);

    let mut src_is_a = true;
    let mut span = 1usize;
    let mut active_len = padded_len;
    while span * 2 < window {
        let next_len = active_len - span;
        if src_is_a {
            combine_gray_into(
                &mut scratch.buf_b[..next_len],
                &scratch.buf_a[..next_len],
                &scratch.buf_a[span..span + next_len],
                maximum,
            );
        } else {
            combine_gray_into(
                &mut scratch.buf_a[..next_len],
                &scratch.buf_b[..next_len],
                &scratch.buf_b[span..span + next_len],
                maximum,
            );
        }
        src_is_a = !src_is_a;
        active_len = next_len;
        span *= 2;
    }

    let rem = window - span;
    debug_assert_eq!(active_len, width + rem);
    let current = if src_is_a {
        &scratch.buf_a[..active_len]
    } else {
        &scratch.buf_b[..active_len]
    };
    combine_gray_into(dst, &current[..width], &current[rem..rem + width], maximum);
}

#[derive(Default)]
struct VerticalGrayScratch {
    prefix_row: Vec<u8>,
    suffix_buf: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn vertical_gray_band_with<'a>(
    width: usize,
    height: usize,
    row_at: impl Fn(usize) -> &'a [u8],
    first_y: usize,
    rows: &mut [u8],
    radius_y: usize,
    maximum: bool,
    scratch: &mut VerticalGrayScratch,
) {
    let end_y = first_y + rows.len() / width;
    let block_len = radius_y * 2 + 1;

    scratch.prefix_row.resize(width, 0);
    let mut prefix_pos: Option<usize> = None;
    let mut suffix_block: Option<usize> = None;

    for y in first_y..end_y {
        let low = y.saturating_sub(radius_y);
        let high = y.saturating_add(radius_y).min(height - 1);
        let low_block = low / block_len;
        let high_block = high / block_len;
        let high_block_start = high_block * block_len;

        match prefix_pos {
            Some(prev_high) if prev_high == high => {}
            Some(prev_high) if prev_high / block_len == high_block && prev_high < high => {
                for r in (prev_high + 1)..=high {
                    combine_gray_in_place(&mut scratch.prefix_row, row_at(r), maximum);
                }
            }
            _ => {
                scratch.prefix_row.copy_from_slice(row_at(high_block_start));
                for r in (high_block_start + 1)..=high {
                    combine_gray_in_place(&mut scratch.prefix_row, row_at(r), maximum);
                }
            }
        }
        prefix_pos = Some(high);

        let local_y = y - first_y;
        let dst_row = &mut rows[local_y * width..(local_y + 1) * width];

        if low_block == high_block && low % block_len == 0 {
            dst_row.copy_from_slice(&scratch.prefix_row);
            continue;
        }

        if suffix_block != Some(low_block) {
            let b_start = low_block * block_len;
            let b_end = (b_start + block_len).min(height);
            let b_len = b_end - b_start;
            scratch.suffix_buf.resize(b_len * width, 0);
            scratch.suffix_buf[(b_len - 1) * width..b_len * width]
                .copy_from_slice(row_at(b_end - 1));
            for i in (0..b_len - 1).rev() {
                let src_row = row_at(b_start + i);
                let (left_part, right_part) = scratch.suffix_buf.split_at_mut((i + 1) * width);
                let dst_suffix = &mut left_part[i * width..];
                let next_suffix = &right_part[..width];
                combine_gray_into(dst_suffix, src_row, next_suffix, maximum);
            }
            suffix_block = Some(low_block);
        }

        let suffix_offset = (low - low_block * block_len) * width;
        let s_row = &scratch.suffix_buf[suffix_offset..suffix_offset + width];
        if low_block == high_block {
            dst_row.copy_from_slice(s_row);
        } else {
            combine_gray_into(dst_row, s_row, &scratch.prefix_row, maximum);
        }
    }
}

#[inline]
fn row_extreme(src: &[u8], maximum: bool) -> u8 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        row_extreme_wasm_simd(src, maximum)
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if maximum {
            row_extreme_neon::<true>(src)
        } else {
            row_extreme_neon::<false>(src)
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            return unsafe {
                if maximum {
                    row_extreme_avx2::<true>(src)
                } else {
                    row_extreme_avx2::<false>(src)
                }
            };
        }
        if maximum {
            src.iter().copied().max().unwrap_or(0)
        } else {
            src.iter().copied().min().unwrap_or(255)
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    {
        if maximum {
            src.iter().copied().max().unwrap_or(0)
        } else {
            src.iter().copied().min().unwrap_or(255)
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn row_extreme_neon<const MAXIMUM: bool>(src: &[u8]) -> u8 {
    use core::arch::aarch64::{
        uint8x16_t, vdupq_n_u8, vld1q_u8, vmaxq_u8, vmaxvq_u8, vminq_u8, vminvq_u8,
    };

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        if MAXIMUM {
            vmaxq_u8(a, b)
        } else {
            vminq_u8(a, b)
        }
    }

    let len = src.len();
    let init = if MAXIMUM { 0u8 } else { 255u8 };
    let mut acc = init;
    let mut i = 0usize;
    if len >= 16 {
        let ptr = src.as_ptr();
        // SAFETY: `i + 64 <= len` / `i + 16 <= len` keeps every load within `src`.
        unsafe {
            let mut a0 = vdupq_n_u8(init);
            if len >= 64 {
                let mut a1 = a0;
                let mut a2 = a0;
                let mut a3 = a0;
                while i + 64 <= len {
                    a0 = op::<MAXIMUM>(a0, vld1q_u8(ptr.add(i)));
                    a1 = op::<MAXIMUM>(a1, vld1q_u8(ptr.add(i + 16)));
                    a2 = op::<MAXIMUM>(a2, vld1q_u8(ptr.add(i + 32)));
                    a3 = op::<MAXIMUM>(a3, vld1q_u8(ptr.add(i + 48)));
                    i = i.wrapping_add(64);
                }
                a0 = op::<MAXIMUM>(op::<MAXIMUM>(a0, a1), op::<MAXIMUM>(a2, a3));
            }
            while i + 16 <= len {
                a0 = op::<MAXIMUM>(a0, vld1q_u8(ptr.add(i)));
                i = i.wrapping_add(16);
            }
            acc = if MAXIMUM {
                vmaxvq_u8(a0)
            } else {
                vminvq_u8(a0)
            };
        }
    }
    for &v in &src[i..] {
        acc = if MAXIMUM { acc.max(v) } else { acc.min(v) };
    }
    acc
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn row_extreme_avx2<const MAXIMUM: bool>(src: &[u8]) -> u8 {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_loadu_si256,
        _mm256_max_epu8, _mm256_min_epu8, _mm256_set1_epi8, _mm_max_epu8, _mm_min_epu8,
        _mm_storeu_si128,
    };

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: __m256i, b: __m256i) -> __m256i {
        if MAXIMUM {
            _mm256_max_epu8(a, b)
        } else {
            _mm256_min_epu8(a, b)
        }
    }

    let len = src.len();
    let init = if MAXIMUM { 0u8 } else { 255u8 };
    let mut acc = init;
    let mut i = 0usize;
    if len >= 32 {
        let ptr = src.as_ptr();
        let mut a0 = _mm256_set1_epi8(init as i8);
        if len >= 128 {
            let mut a1 = a0;
            let mut a2 = a0;
            let mut a3 = a0;
            while i + 128 <= len {
                a0 = op::<MAXIMUM>(a0, _mm256_loadu_si256(ptr.add(i).cast::<__m256i>()));
                a1 = op::<MAXIMUM>(a1, _mm256_loadu_si256(ptr.add(i + 32).cast::<__m256i>()));
                a2 = op::<MAXIMUM>(a2, _mm256_loadu_si256(ptr.add(i + 64).cast::<__m256i>()));
                a3 = op::<MAXIMUM>(a3, _mm256_loadu_si256(ptr.add(i + 96).cast::<__m256i>()));
                i = i.wrapping_add(128);
            }
            a0 = op::<MAXIMUM>(op::<MAXIMUM>(a0, a1), op::<MAXIMUM>(a2, a3));
        }
        while i + 32 <= len {
            a0 = op::<MAXIMUM>(a0, _mm256_loadu_si256(ptr.add(i).cast::<__m256i>()));
            i = i.wrapping_add(32);
        }
        let lo = _mm256_castsi256_si128(a0);
        let hi = _mm256_extracti128_si256(a0, 1);
        let folded = if MAXIMUM {
            _mm_max_epu8(lo, hi)
        } else {
            _mm_min_epu8(lo, hi)
        };
        let mut lanes = [0u8; 16];
        _mm_storeu_si128(lanes.as_mut_ptr().cast::<__m128i>(), folded);
        for &v in &lanes {
            acc = if MAXIMUM { acc.max(v) } else { acc.min(v) };
        }
    }
    for &v in &src[i..] {
        acc = if MAXIMUM { acc.max(v) } else { acc.min(v) };
    }
    acc
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn row_extreme_wasm_simd(src: &[u8], maximum: bool) -> u8 {
    use core::arch::wasm32::{u8x16_max, u8x16_min, u8x16_splat, v128, v128_load};

    let len = src.len();
    let mut acc = if maximum { 0u8 } else { 255u8 };
    let mut i = 0usize;
    if len >= 16 {
        let ptr = src.as_ptr();
        let mut v_acc = u8x16_splat(acc);
        // SAFETY: `i + 16 <= len` keeps every unaligned 16-byte load within `src`.
        unsafe {
            while i + 16 <= len {
                let v = v128_load(ptr.add(i).cast::<v128>());
                v_acc = if maximum {
                    u8x16_max(v_acc, v)
                } else {
                    u8x16_min(v_acc, v)
                };
                i += 16;
            }
        }
        let mut lanes = [0u8; 16];
        // SAFETY: `lanes` is 16 writable bytes.
        unsafe {
            core::arch::wasm32::v128_store(lanes.as_mut_ptr().cast::<v128>(), v_acc);
        }
        for &v in &lanes {
            acc = if maximum { acc.max(v) } else { acc.min(v) };
        }
    }
    for &v in &src[i..] {
        acc = if maximum { acc.max(v) } else { acc.min(v) };
    }
    acc
}

#[inline]
fn combine_gray_in_place(dst: &mut [u8], src: &[u8], maximum: bool) {
    assert_eq!(dst.len(), src.len());
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if maximum {
            combine_gray_in_place_wasm_simd::<true>(dst, src);
        } else {
            combine_gray_in_place_wasm_simd::<false>(dst, src);
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if maximum {
            combine_gray_in_place_neon::<true>(dst, src);
        } else {
            combine_gray_in_place_neon::<false>(dst, src);
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                if maximum {
                    combine_gray_in_place_avx2::<true>(dst, src);
                } else {
                    combine_gray_in_place_avx2::<false>(dst, src);
                }
            }
            return;
        }
        if maximum {
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = (*d).max(s);
            }
        } else {
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = (*d).min(s);
            }
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    if maximum {
        for (d, &s) in dst.iter_mut().zip(src) {
            *d = (*d).max(s);
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(src) {
            *d = (*d).min(s);
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn combine_gray_in_place_neon<const MAXIMUM: bool>(dst: &mut [u8], src: &[u8]) {
    use core::arch::aarch64::{uint8x16_t, vld1q_u8, vmaxq_u8, vminq_u8, vst1q_u8};

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        if MAXIMUM {
            vmaxq_u8(a, b)
        } else {
            vminq_u8(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let mut i = 0usize;
    // SAFETY: `dst.len() == src.len() == len`; every `i + 64 <= len` / `i + 16 <= len`
    // stays strictly within both slices.
    unsafe {
        while i + 64 <= len {
            for off in [0usize, 16, 32, 48] {
                let dp = d_ptr.add(i.wrapping_add(off));
                let sp = s_ptr.add(i.wrapping_add(off));
                vst1q_u8(dp, op::<MAXIMUM>(vld1q_u8(dp), vld1q_u8(sp)));
            }
            i = i.wrapping_add(64);
        }
        while i + 16 <= len {
            let dp = d_ptr.add(i);
            let sp = s_ptr.add(i);
            vst1q_u8(dp, op::<MAXIMUM>(vld1q_u8(dp), vld1q_u8(sp)));
            i = i.wrapping_add(16);
        }
    }
    for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
        *d = if MAXIMUM { (*d).max(s) } else { (*d).min(s) };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn combine_gray_in_place_avx2<const MAXIMUM: bool>(dst: &mut [u8], src: &[u8]) {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8, _mm256_storeu_si256,
    };

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: __m256i, b: __m256i) -> __m256i {
        if MAXIMUM {
            _mm256_max_epu8(a, b)
        } else {
            _mm256_min_epu8(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let mut i = 0usize;
    while i + 128 <= len {
        for off in [0usize, 32, 64, 96] {
            let dp = d_ptr.add(i.wrapping_add(off)).cast::<__m256i>();
            let sp = s_ptr.add(i.wrapping_add(off)).cast::<__m256i>();
            _mm256_storeu_si256(
                dp,
                op::<MAXIMUM>(_mm256_loadu_si256(dp), _mm256_loadu_si256(sp)),
            );
        }
        i = i.wrapping_add(128);
    }
    while i + 32 <= len {
        let dp = d_ptr.add(i).cast::<__m256i>();
        let sp = s_ptr.add(i).cast::<__m256i>();
        _mm256_storeu_si256(
            dp,
            op::<MAXIMUM>(_mm256_loadu_si256(dp), _mm256_loadu_si256(sp)),
        );
        i = i.wrapping_add(32);
    }
    for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
        *d = if MAXIMUM { (*d).max(s) } else { (*d).min(s) };
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn combine_gray_in_place_wasm_simd<const MAXIMUM: bool>(dst: &mut [u8], src: &[u8]) {
    use core::arch::wasm32::{u8x16_max, u8x16_min, v128, v128_load, v128_store};

    #[inline(always)]
    fn op<const MAXIMUM: bool>(a: v128, b: v128) -> v128 {
        if MAXIMUM {
            u8x16_max(a, b)
        } else {
            u8x16_min(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let s_ptr = src.as_ptr();
    let mut i = 0usize;

    // SAFETY: `dst.len() == src.len() == len`; every `i + 64 <= len` / `i + 16 <= len`
    // access stays strictly within both slices. `v128_load` / `v128_store` accept
    // unaligned addresses on wasm32.
    unsafe {
        while i + 64 <= len {
            for off in [0usize, 16, 32, 48] {
                let d = v128_load(d_ptr.add(i + off).cast::<v128>());
                let s = v128_load(s_ptr.add(i + off).cast::<v128>());
                v128_store(d_ptr.add(i + off).cast::<v128>(), op::<MAXIMUM>(d, s));
            }
            i += 64;
        }
        while i + 16 <= len {
            let d = v128_load(d_ptr.add(i).cast::<v128>());
            let s = v128_load(s_ptr.add(i).cast::<v128>());
            v128_store(d_ptr.add(i).cast::<v128>(), op::<MAXIMUM>(d, s));
            i += 16;
        }
    }
    for (d, &s) in dst[i..].iter_mut().zip(&src[i..]) {
        *d = if MAXIMUM { (*d).max(s) } else { (*d).min(s) };
    }
}

#[inline]
fn combine_gray_into(dst: &mut [u8], left: &[u8], right: &[u8], maximum: bool) {
    assert_eq!(dst.len(), left.len());
    assert_eq!(dst.len(), right.len());
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if maximum {
            combine_gray_into_wasm_simd::<true>(dst, left, right);
        } else {
            combine_gray_into_wasm_simd::<false>(dst, left, right);
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if maximum {
            combine_gray_into_neon::<true>(dst, left, right);
        } else {
            combine_gray_into_neon::<false>(dst, left, right);
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                if maximum {
                    combine_gray_into_avx2::<true>(dst, left, right);
                } else {
                    combine_gray_into_avx2::<false>(dst, left, right);
                }
            }
            return;
        }
        if maximum {
            for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
                *d = l.max(r);
            }
        } else {
            for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
                *d = l.min(r);
            }
        }
    }
    #[cfg(not(any(
        all(target_arch = "wasm32", target_feature = "simd128"),
        all(target_arch = "aarch64", target_feature = "neon"),
        target_arch = "x86_64"
    )))]
    if maximum {
        for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
            *d = l.max(r);
        }
    } else {
        for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
            *d = l.min(r);
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn combine_gray_into_neon<const MAXIMUM: bool>(dst: &mut [u8], left: &[u8], right: &[u8]) {
    use core::arch::aarch64::{uint8x16_t, vld1q_u8, vmaxq_u8, vminq_u8, vst1q_u8};

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        if MAXIMUM {
            vmaxq_u8(a, b)
        } else {
            vminq_u8(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let l_ptr = left.as_ptr();
    let r_ptr = right.as_ptr();
    let mut i = 0usize;
    // SAFETY: `dst.len() == left.len() == right.len() == len`; every `i + 64 <= len`
    // and `i + 16 <= len` stays strictly within all three slices.
    unsafe {
        while i + 64 <= len {
            for off in [0usize, 16, 32, 48] {
                let l = vld1q_u8(l_ptr.add(i.wrapping_add(off)));
                let r = vld1q_u8(r_ptr.add(i.wrapping_add(off)));
                vst1q_u8(d_ptr.add(i.wrapping_add(off)), op::<MAXIMUM>(l, r));
            }
            i = i.wrapping_add(64);
        }
        while i + 16 <= len {
            let l = vld1q_u8(l_ptr.add(i));
            let r = vld1q_u8(r_ptr.add(i));
            vst1q_u8(d_ptr.add(i), op::<MAXIMUM>(l, r));
            i = i.wrapping_add(16);
        }
    }
    for ((d, &l), &r) in dst[i..].iter_mut().zip(&left[i..]).zip(&right[i..]) {
        *d = if MAXIMUM { l.max(r) } else { l.min(r) };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn combine_gray_into_avx2<const MAXIMUM: bool>(dst: &mut [u8], left: &[u8], right: &[u8]) {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8, _mm256_storeu_si256,
    };

    #[inline(always)]
    unsafe fn op<const MAXIMUM: bool>(a: __m256i, b: __m256i) -> __m256i {
        if MAXIMUM {
            _mm256_max_epu8(a, b)
        } else {
            _mm256_min_epu8(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let l_ptr = left.as_ptr();
    let r_ptr = right.as_ptr();
    let mut i = 0usize;
    while i + 128 <= len {
        for off in [0usize, 32, 64, 96] {
            let l = _mm256_loadu_si256(l_ptr.add(i.wrapping_add(off)).cast::<__m256i>());
            let r = _mm256_loadu_si256(r_ptr.add(i.wrapping_add(off)).cast::<__m256i>());
            _mm256_storeu_si256(
                d_ptr.add(i.wrapping_add(off)).cast::<__m256i>(),
                op::<MAXIMUM>(l, r),
            );
        }
        i = i.wrapping_add(128);
    }
    while i + 32 <= len {
        let l = _mm256_loadu_si256(l_ptr.add(i).cast::<__m256i>());
        let r = _mm256_loadu_si256(r_ptr.add(i).cast::<__m256i>());
        _mm256_storeu_si256(d_ptr.add(i).cast::<__m256i>(), op::<MAXIMUM>(l, r));
        i = i.wrapping_add(32);
    }
    for ((d, &l), &r) in dst[i..].iter_mut().zip(&left[i..]).zip(&right[i..]) {
        *d = if MAXIMUM { l.max(r) } else { l.min(r) };
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn combine_gray_into_wasm_simd<const MAXIMUM: bool>(dst: &mut [u8], left: &[u8], right: &[u8]) {
    use core::arch::wasm32::{u8x16_max, u8x16_min, v128, v128_load, v128_store};

    #[inline(always)]
    fn op<const MAXIMUM: bool>(a: v128, b: v128) -> v128 {
        if MAXIMUM {
            u8x16_max(a, b)
        } else {
            u8x16_min(a, b)
        }
    }

    let len = dst.len();
    let d_ptr = dst.as_mut_ptr();
    let l_ptr = left.as_ptr();
    let r_ptr = right.as_ptr();
    let mut i = 0usize;

    // SAFETY: `dst.len() == left.len() == right.len() == len`; every `i + 64 <= len`
    // and `i + 16 <= len` access stays strictly within all three slices.
    unsafe {
        while i + 64 <= len {
            for off in [0usize, 16, 32, 48] {
                let l = v128_load(l_ptr.add(i + off).cast::<v128>());
                let r = v128_load(r_ptr.add(i + off).cast::<v128>());
                v128_store(d_ptr.add(i + off).cast::<v128>(), op::<MAXIMUM>(l, r));
            }
            i += 64;
        }
        while i + 16 <= len {
            let l = v128_load(l_ptr.add(i).cast::<v128>());
            let r = v128_load(r_ptr.add(i).cast::<v128>());
            v128_store(d_ptr.add(i).cast::<v128>(), op::<MAXIMUM>(l, r));
            i += 16;
        }
    }
    for ((d, &l), &r) in dst[i..].iter_mut().zip(&left[i..]).zip(&right[i..]) {
        *d = if MAXIMUM { l.max(r) } else { l.min(r) };
    }
}

/// Rectangular binary dilation with white outside the image.
pub fn dilate(source: &BinaryImage, radius_x: usize, radius_y: usize) -> BinaryImage {
    rectangular_binary(source, radius_x, radius_y, true)
}

/// Rectangular binary erosion with white outside the image.
pub fn erode(source: &BinaryImage, radius_x: usize, radius_y: usize) -> BinaryImage {
    rectangular_binary(source, radius_x, radius_y, false)
}

pub fn open(source: &BinaryImage, radius_x: usize, radius_y: usize) -> BinaryImage {
    dilate(&erode(source, radius_x, radius_y), radius_x, radius_y)
}

pub fn close(source: &BinaryImage, radius_x: usize, radius_y: usize) -> BinaryImage {
    erode(&dilate(source, radius_x, radius_y), radius_x, radius_y)
}

fn rectangular_binary(
    source: &BinaryImage,
    radius_x: usize,
    radius_y: usize,
    any: bool,
) -> BinaryImage {
    let word_parallel = source.width().saturating_mul(source.height()) >= 65_536
        || (radius_x >= 20 && radius_y <= 5)
        || (radius_y >= 20 && radius_x <= 5);
    if word_parallel {
        return rectangular_binary_words(source, radius_x, radius_y, any);
    }
    rectangular_binary_scalar(source, radius_x, radius_y, any)
}

fn rectangular_binary_words(
    source: &BinaryImage,
    radius_x: usize,
    radius_y: usize,
    any: bool,
) -> BinaryImage {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return BinaryImage::new(width, height);
    }
    // Out-of-bounds pixels are zero for both dilation (OR) and erosion (AND).
    // For erosion, any window that extends outside the image produces zero.
    if !any && (radius_x.saturating_mul(2) >= width || radius_y.saturating_mul(2) >= height) {
        return BinaryImage::new(width, height);
    }
    if radius_x == 0 && radius_y == 0 {
        return source.clone();
    }

    if radius_x == 0 {
        return vertical_binary_words(source, radius_y, any);
    }

    let horizontal = horizontal_binary_words(source, radius_x, any);
    if radius_y == 0 {
        return horizontal;
    }

    vertical_binary_words(&horizontal, radius_y, any)
}

fn horizontal_binary_words(source: &BinaryImage, radius_x: usize, any: bool) -> BinaryImage {
    let width = source.width();
    let words_per_line = source.words_per_line();
    let mut output = source.clone();
    // For OR, a radius of `width - 1` already spans every pixel in the row.
    // For AND, `radius_x * 2 < width` was checked by the caller.
    let eff_radius = radius_x.min(width - 1);
    let half_span = eff_radius + 1;
    let padding_mask = if width.is_multiple_of(32) {
        u32::MAX
    } else {
        u32::MAX << (32 - width % 32)
    };

    output
        .words_mut()
        .par_chunks_mut(words_per_line)
        .for_each(|row| {
            // An all-zero row stays all-zero under both horizontal dilation and erosion.
            if row.iter().all(|&word| word == 0) {
                return;
            }
            // Combining `in[x..=x+r]` (rightward) followed by `buf[x-r..=x]`
            // (leftward) with an idempotent associative op (`|` or `&`) and
            // zero-padded boundaries yields the exact symmetric window
            // `[-r, +r]` in O(log r) in-place word-parallel passes.
            horizontal_double_right(row, half_span, any);
            horizontal_double_left(row, half_span, any);
            row[words_per_line - 1] &= padding_mask;
        });
    output
}

/// Computes `row[x] = op_{k=0}^{len-1} row_padded[x + k]` in place, where bits
/// past the row end are zero.
fn horizontal_double_right(row: &mut [u32], len: usize, any: bool) {
    let words_per_line = row.len();
    let mut span = 1usize;
    while span < len {
        let step = span.min(len - span);
        let word_shift = step / 32;
        let bit_shift = (step % 32) as u32;
        if bit_shift == 0 {
            let limit = words_per_line.saturating_sub(word_shift);
            if any {
                for w in 0..limit {
                    row[w] |= row[w + word_shift];
                }
            } else {
                for w in 0..limit {
                    row[w] &= row[w + word_shift];
                }
                row[limit..].fill(0);
            }
        } else {
            let inv_shift = 32 - bit_shift;
            let limit = words_per_line.saturating_sub(word_shift + 1);
            if any {
                for w in 0..limit {
                    row[w] |=
                        (row[w + word_shift] << bit_shift) | (row[w + word_shift + 1] >> inv_shift);
                }
                if word_shift < words_per_line {
                    row[limit] |= row[words_per_line - 1] << bit_shift;
                }
            } else {
                for w in 0..limit {
                    row[w] &=
                        (row[w + word_shift] << bit_shift) | (row[w + word_shift + 1] >> inv_shift);
                }
                if word_shift < words_per_line {
                    row[limit] &= row[words_per_line - 1] << bit_shift;
                    row[limit + 1..].fill(0);
                } else {
                    row.fill(0);
                }
            }
        }
        span += step;
    }
}

/// Computes `row[x] = op_{k=0}^{len-1} row_padded[x - k]` in place, where bits
/// before bit 0 are zero.
fn horizontal_double_left(row: &mut [u32], len: usize, any: bool) {
    let words_per_line = row.len();
    let mut span = 1usize;
    while span < len {
        let step = span.min(len - span);
        let word_shift = step / 32;
        let bit_shift = (step % 32) as u32;
        if bit_shift == 0 {
            if any {
                for w in (word_shift..words_per_line).rev() {
                    row[w] |= row[w - word_shift];
                }
            } else {
                for w in (word_shift..words_per_line).rev() {
                    row[w] &= row[w - word_shift];
                }
                row[..word_shift.min(words_per_line)].fill(0);
            }
        } else {
            let inv_shift = 32 - bit_shift;
            if any {
                for w in (word_shift + 1..words_per_line).rev() {
                    row[w] |=
                        (row[w - word_shift] >> bit_shift) | (row[w - word_shift - 1] << inv_shift);
                }
                if word_shift < words_per_line {
                    row[word_shift] |= row[0] >> bit_shift;
                }
            } else {
                for w in (word_shift + 1..words_per_line).rev() {
                    row[w] &=
                        (row[w - word_shift] >> bit_shift) | (row[w - word_shift - 1] << inv_shift);
                }
                if word_shift < words_per_line {
                    row[word_shift] &= row[0] >> bit_shift;
                    row[..word_shift].fill(0);
                } else {
                    row.fill(0);
                }
            }
        }
        span += step;
    }
}

#[derive(Default)]
struct VerticalBinaryScratch {
    prefix_row: Vec<u32>,
    suffix_buf: Vec<u32>,
}

/// O(1)-per-pixel van Herk / Gil-Werman vertical binary morphology over packed
/// 32-bit words, row-major and parallelized across output row bands.
fn vertical_binary_words(horizontal: &BinaryImage, radius_y: usize, any: bool) -> BinaryImage {
    let width = horizontal.width();
    let height = horizontal.height();
    let words_per_line = horizontal.words_per_line();
    let src_words = horizontal.words();
    let mut output = BinaryImage::new(width, height);

    if any && radius_y >= height {
        let mut combined = vec![0u32; words_per_line];
        for src_row in src_words.chunks_exact(words_per_line) {
            for (dst, &val) in combined.iter_mut().zip(src_row) {
                *dst |= val;
            }
        }
        for dst_row in output.words_mut().chunks_exact_mut(words_per_line) {
            dst_row.copy_from_slice(&combined);
        }
        output.clear_padding();
        return output;
    }

    // Both `any` (`radius_y < height`) and `!any` (`2 * radius_y < height`)
    // guarantee `block_len = 2 * radius_y + 1` fits without overflow.
    let block_len = radius_y * 2 + 1;
    let band_rows = height
        .div_ceil(parallel::current_num_threads().saturating_mul(2).max(1))
        .max(block_len.saturating_mul(2))
        .max(MINIMUM_BAND_ROWS)
        .min(height);

    output
        .words_mut()
        .par_chunks_mut(words_per_line * band_rows)
        .enumerate()
        .for_each_init(
            VerticalBinaryScratch::default,
            |scratch, (band, band_out)| {
                let first_y = band * band_rows;
                let band_height = band_out.len() / words_per_line;
                let end_y = first_y + band_height;
                let (active_start, active_end) = if any {
                    (first_y, end_y)
                } else {
                    (first_y.max(radius_y), end_y.min(height - radius_y))
                };
                if active_start >= active_end {
                    return;
                }

                scratch.prefix_row.resize(words_per_line, 0);
                let mut prefix_pos: Option<usize> = None;
                let mut suffix_block: Option<usize> = None;

                for y in active_start..active_end {
                    let (low, high) = if any {
                        (
                            y.saturating_sub(radius_y),
                            y.saturating_add(radius_y).min(height - 1),
                        )
                    } else {
                        (y - radius_y, y + radius_y)
                    };
                    let low_block = low / block_len;
                    let high_block = high / block_len;
                    let high_block_start = high_block * block_len;

                    // Advance running prefix to `high`.
                    match prefix_pos {
                        Some(prev_high) if prev_high == high => {}
                        Some(prev_high)
                            if prev_high / block_len == high_block && prev_high < high =>
                        {
                            for r in (prev_high + 1)..=high {
                                let src_row =
                                    &src_words[r * words_per_line..(r + 1) * words_per_line];
                                combine_words_in_place(&mut scratch.prefix_row, src_row, any);
                            }
                        }
                        _ => {
                            scratch.prefix_row.copy_from_slice(
                                &src_words[high_block_start * words_per_line
                                    ..(high_block_start + 1) * words_per_line],
                            );
                            for r in (high_block_start + 1)..=high {
                                let src_row =
                                    &src_words[r * words_per_line..(r + 1) * words_per_line];
                                combine_words_in_place(&mut scratch.prefix_row, src_row, any);
                            }
                        }
                    }
                    prefix_pos = Some(high);

                    let local_y = y - first_y;
                    let dst_row =
                        &mut band_out[local_y * words_per_line..(local_y + 1) * words_per_line];

                    if low_block == high_block && low % block_len == 0 {
                        dst_row.copy_from_slice(&scratch.prefix_row);
                        continue;
                    }

                    // Populate suffix table for `low_block` once per block.
                    if suffix_block != Some(low_block) {
                        let b_start = low_block * block_len;
                        let b_end = (b_start + block_len).min(height);
                        let b_len = b_end - b_start;
                        scratch.suffix_buf.resize(b_len * words_per_line, 0);
                        let last_src =
                            &src_words[(b_end - 1) * words_per_line..b_end * words_per_line];
                        scratch.suffix_buf[(b_len - 1) * words_per_line..b_len * words_per_line]
                            .copy_from_slice(last_src);
                        for i in (0..b_len - 1).rev() {
                            let src_row = &src_words[(b_start + i) * words_per_line
                                ..(b_start + i + 1) * words_per_line];
                            let (left_part, right_part) =
                                scratch.suffix_buf.split_at_mut((i + 1) * words_per_line);
                            let dst_suffix = &mut left_part[i * words_per_line..];
                            let next_suffix = &right_part[..words_per_line];
                            combine_words_into(dst_suffix, src_row, next_suffix, any);
                        }
                        suffix_block = Some(low_block);
                    }

                    let suffix_offset = (low - low_block * block_len) * words_per_line;
                    let s_row = &scratch.suffix_buf[suffix_offset..suffix_offset + words_per_line];
                    if low_block == high_block {
                        dst_row.copy_from_slice(s_row);
                    } else {
                        combine_words_into(dst_row, s_row, &scratch.prefix_row, any);
                    }
                }
            },
        );
    output.clear_padding();
    output
}

#[inline]
fn combine_words_in_place(dst: &mut [u32], src: &[u32], any: bool) {
    if any {
        for (d, &s) in dst.iter_mut().zip(src) {
            *d |= s;
        }
    } else {
        for (d, &s) in dst.iter_mut().zip(src) {
            *d &= s;
        }
    }
}

#[inline]
fn combine_words_into(dst: &mut [u32], left: &[u32], right: &[u32], any: bool) {
    if any {
        for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
            *d = l | r;
        }
    } else {
        for ((d, &l), &r) in dst.iter_mut().zip(left).zip(right) {
            *d = l & r;
        }
    }
}

fn rectangular_binary_scalar(
    source: &BinaryImage,
    radius_x: usize,
    radius_y: usize,
    any: bool,
) -> BinaryImage {
    if source.width() == 0 || source.height() == 0 {
        return BinaryImage::new(source.width(), source.height());
    }
    let mut horizontal = BinaryImage::new(source.width(), source.height());
    for y in 0..source.height() {
        let mut left = 0usize;
        let mut right = radius_x.min(source.width() - 1);
        let mut count = (left..=right).filter(|&x| source.get(x, y)).count();
        for x in 0..source.width() {
            horizontal.set(
                x,
                y,
                if any {
                    count > 0
                } else {
                    count == radius_x.saturating_mul(2).saturating_add(1)
                },
            );
            let next_left = (x + 1).saturating_sub(radius_x);
            let next_right = (x + 1).saturating_add(radius_x).min(source.width() - 1);
            while left < next_left {
                if source.get(left, y) {
                    count -= 1;
                }
                left += 1;
            }
            while right < next_right {
                right += 1;
                if source.get(right, y) {
                    count += 1;
                }
            }
        }
    }
    let mut output = BinaryImage::new(source.width(), source.height());
    for x in 0..source.width() {
        let mut top = 0usize;
        let mut bottom = radius_y.min(source.height() - 1);
        let mut count = (top..=bottom).filter(|&y| horizontal.get(x, y)).count();
        for y in 0..source.height() {
            output.set(
                x,
                y,
                if any {
                    count > 0
                } else {
                    count == radius_y.saturating_mul(2).saturating_add(1)
                },
            );
            let next_top = (y + 1).saturating_sub(radius_y);
            let next_bottom = (y + 1).saturating_add(radius_y).min(source.height() - 1);
            while top < next_top {
                if horizontal.get(x, top) {
                    count -= 1;
                }
                top += 1;
            }
            while bottom < next_bottom {
                bottom += 1;
                if horizontal.get(x, bottom) {
                    count += 1;
                }
            }
        }
    }
    output
}

#[inline(always)]
fn propagate_bits_right(mut o: u32, m: u32) -> u32 {
    if o == 0 || o == m {
        return o;
    }
    let mut p = m;
    o |= (o >> 1) & p;
    p &= p >> 1;
    o |= (o >> 2) & p;
    p &= p >> 2;
    o |= (o >> 4) & p;
    p &= p >> 4;
    o |= (o >> 8) & p;
    p &= p >> 8;
    o |= (o >> 16) & p;
    o
}

#[inline(always)]
fn propagate_bits_left(mut o: u32, m: u32) -> u32 {
    if o == 0 || o == m {
        return o;
    }
    let mut p = m;
    o |= (o << 1) & p;
    p &= p << 1;
    o |= (o << 2) & p;
    p &= p << 2;
    o |= (o << 4) & p;
    p &= p << 4;
    o |= (o << 8) & p;
    p &= p << 8;
    o |= (o << 16) & p;
    o
}

/// Reconstructs the marker by geodesic dilation constrained by the mask.
pub fn reconstruct_binary(marker: &BinaryImage, mask: &BinaryImage) -> BinaryImage {
    assert_eq!(
        (marker.width(), marker.height()),
        (mask.width(), mask.height())
    );
    let width = marker.width();
    let height = marker.height();
    let mut output = marker.and(mask);
    if width == 0 || height == 0 {
        return output;
    }
    let wpl = output.words_per_line();
    let mask_words = mask.words();

    // Two word-parallel causal + anti-causal sweeps settle almost all connected
    // geometry in ~0.3 ms without touching a pixel queue.
    for _ in 0..2 {
        let mut changed = false;
        {
            let out_words = output.words_mut();
            for y in 0..height {
                let row_off = y * wpl;
                let mut carry_right = 0u32;
                for wx in 0..wpl {
                    let idx = row_off + wx;
                    let m = mask_words[idx];
                    let prev = out_words[idx];
                    if m == 0 {
                        carry_right = 0;
                        continue;
                    }
                    let up = if y > 0 { out_words[idx - wpl] } else { 0 };
                    let seeded = prev | ((up | carry_right) & m);
                    let next = propagate_bits_right(seeded, m);
                    if next != prev {
                        out_words[idx] = next;
                        changed = true;
                    }
                    carry_right = (next & 1) << 31;
                }
            }
            for y in (0..height).rev() {
                let row_off = y * wpl;
                let mut carry_left = 0u32;
                for wx in (0..wpl).rev() {
                    let idx = row_off + wx;
                    let m = mask_words[idx];
                    let prev = out_words[idx];
                    if m == 0 {
                        carry_left = 0;
                        continue;
                    }
                    let down = if y + 1 < height {
                        out_words[idx + wpl]
                    } else {
                        0
                    };
                    let seeded = prev | ((down | carry_left) & m);
                    let next = propagate_bits_left(seeded, m);
                    if next != prev {
                        out_words[idx] = next;
                        changed = true;
                    }
                    carry_left = next >> 31;
                }
            }
        }
        if !changed {
            return output;
        }
    }

    // Seed remaining non-causal frontier bits word-by-word and finish via DFS.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    {
        let out_words = output.words_mut();
        for y in 0..height {
            let row_off = y * wpl;
            for wx in 0..wpl {
                let idx = row_off + wx;
                let m = mask_words[idx];
                let o = out_words[idx];
                let remaining = m & !o;
                if remaining == 0 {
                    continue;
                }
                let from_left = (o >> 1)
                    | if wx > 0 {
                        (out_words[idx - 1] & 1) << 31
                    } else {
                        0
                    };
                let from_right = (o << 1)
                    | if wx + 1 < wpl {
                        out_words[idx + 1] >> 31
                    } else {
                        0
                    };
                let from_up = if y > 0 { out_words[idx - wpl] } else { 0 };
                let from_down = if y + 1 < height {
                    out_words[idx + wpl]
                } else {
                    0
                };
                let mut seeds = remaining & (from_left | from_right | from_up | from_down);
                if seeds != 0 {
                    out_words[idx] = o | seeds;
                    let base_x = wx * 32;
                    while seeds != 0 {
                        let bit = seeds.leading_zeros() as usize;
                        seeds &= !(1u32 << (31 - bit));
                        stack.push((base_x + bit, y));
                    }
                }
            }
        }
    }

    let out_words = output.words_mut();
    while let Some((x, y)) = stack.pop() {
        let mut try_visit = |nx: usize, ny: usize| {
            let idx = ny * wpl + (nx >> 5);
            let bit = 1u32 << (31 - (nx & 31));
            if (mask_words[idx] & bit) != 0 && (out_words[idx] & bit) == 0 {
                out_words[idx] |= bit;
                stack.push((nx, ny));
            }
        };
        if x > 0 {
            try_visit(x - 1, y);
        }
        if x + 1 < width {
            try_visit(x + 1, y);
        }
        if y > 0 {
            try_visit(x, y - 1);
        }
        if y + 1 < height {
            try_visit(x, y + 1);
        }
    }
    output
}

/// Grayscale reconstruction by dilation, where marker values may only rise up to the mask.
pub fn reconstruct_gray(marker: &GrayImage, mask: &GrayImage) -> GrayImage {
    assert_eq!(
        (marker.width(), marker.height()),
        (mask.width(), mask.height())
    );
    let mut output = marker.clone();
    reconstruct_gray_in_place::<false>(&mut output, mask);
    output
}

/// Grayscale reconstruction by erosion, where marker values may only fall to
/// the mask. Running the dual directly in place matches the inverted-dilation
/// formulation bit-for-bit without allocating three inverted copies.
pub fn reconstruct_gray_by_erosion(marker: &GrayImage, mask: &GrayImage) -> GrayImage {
    assert_eq!(
        (marker.width(), marker.height()),
        (mask.width(), mask.height())
    );
    let mut output = marker.clone();
    reconstruct_gray_in_place::<true>(&mut output, mask);
    output
}

fn reconstruct_gray_in_place<const EROSION: bool>(output: &mut GrayImage, mask: &GrayImage) {
    let width = output.width();
    let height = output.height();
    if width == 0 || height == 0 {
        return;
    }
    let stride = width + 2;
    let padded_len = (height + 2) * stride;
    let sentinel = if EROSION { 255u8 } else { 0u8 };
    let mut out = vec![sentinel; padded_len];
    let mut msk = vec![sentinel; padded_len];

    for y in 0..height {
        let dst_off = (y + 1) * stride + 1;
        let src_out = output.row(y);
        let src_msk = mask.row(y);
        let dst_out = &mut out[dst_off..dst_off + width];
        let dst_msk = &mut msk[dst_off..dst_off + width];
        dst_msk.copy_from_slice(src_msk);
        combine_gray_into(dst_out, src_out, src_msk, EROSION);
    }

    // Two causal + anti-causal sweeps on the 1-pixel sentinel-bordered buffer
    // settle the vast majority of pixels without touching the hierarchical queue.
    // Row slices carry the horizontal neighbor in a register and let LLVM drop
    // bounds checks inside both passes.
    for _ in 0..2 {
        let mut changed = false;
        for y in 1..=height {
            let up_start = (y - 1) * stride;
            let (before, rest) = out.split_at_mut(y * stride);
            let up = &before[up_start + 1..up_start + 1 + width];
            let cur_row = &mut rest[..stride];
            let msk_row = &msk[y * stride + 1..y * stride + 1 + width];
            let mut left = cur_row[0];
            let mut diff = 0u8;
            if EROSION {
                for ((c, &u), &m) in cur_row[1..=width].iter_mut().zip(up).zip(msk_row) {
                    let cur = *c;
                    let next = cur.min(left).min(u).max(m);
                    diff |= next ^ cur;
                    *c = next;
                    left = next;
                }
            } else {
                for ((c, &u), &m) in cur_row[1..=width].iter_mut().zip(up).zip(msk_row) {
                    let cur = *c;
                    let next = cur.max(left).max(u).min(m);
                    diff |= next ^ cur;
                    *c = next;
                    left = next;
                }
            }
            if diff != 0 {
                changed = true;
            }
        }
        for y in (1..=height).rev() {
            let (before, after) = out.split_at_mut((y + 1) * stride);
            let cur_row = &mut before[y * stride..(y + 1) * stride];
            let dn = &after[1..1 + width];
            let msk_row = &msk[y * stride + 1..y * stride + 1 + width];
            let mut right = cur_row[width + 1];
            let mut diff = 0u8;
            if EROSION {
                for ((c, &d), &m) in cur_row[1..=width].iter_mut().zip(dn).zip(msk_row).rev() {
                    let cur = *c;
                    let next = cur.min(right).min(d).max(m);
                    diff |= next ^ cur;
                    *c = next;
                    right = next;
                }
            } else {
                for ((c, &d), &m) in cur_row[1..=width].iter_mut().zip(dn).zip(msk_row).rev() {
                    let cur = *c;
                    let next = cur.max(right).max(d).min(m);
                    diff |= next ^ cur;
                    *c = next;
                    right = next;
                }
            }
            if diff != 0 {
                changed = true;
            }
        }
        if !changed {
            for y in 0..height {
                let src_off = (y + 1) * stride + 1;
                output
                    .row_mut(y)
                    .copy_from_slice(&out[src_off..src_off + width]);
            }
            return;
        }
    }

    // Vincent's 256-bucket hierarchical queue: monotonic level order guarantees
    // every remaining pixel settles on its first pop (O(N), bit-exact).
    let mut buckets: [Vec<u32>; 256] = std::array::from_fn(|_| Vec::new());
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
    for y in 1..=height {
        let row = y * stride;
        let up_out = &out[(y - 1) * stride..row];
        let cur_out = &out[row..row + stride];
        let dn_out = &out[(y + 1) * stride..(y + 2) * stride];
        let up_msk = &msk[(y - 1) * stride..row];
        let cur_msk = &msk[row..row + stride];
        let dn_msk = &msk[(y + 1) * stride..(y + 2) * stride];
        let end_x = width + 1;
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        let mut x = seed_reconstruct_row_neon::<EROSION>(
            row,
            end_x,
            up_out,
            cur_out,
            dn_out,
            up_msk,
            cur_msk,
            dn_msk,
            &mut buckets,
        );
        #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
        let mut x = 1usize;
        #[cfg(target_arch = "x86_64")]
        if use_avx2 {
            // SAFETY: AVX2 availability was checked before the row loop.
            unsafe {
                x = seed_reconstruct_row_avx2::<EROSION>(
                    row,
                    end_x,
                    up_out,
                    cur_out,
                    dn_out,
                    up_msk,
                    cur_msk,
                    dn_msk,
                    &mut buckets,
                );
            }
        }
        if EROSION {
            while x < end_x {
                let v = cur_out[x];
                if (v.max(cur_msk[x - 1]) < cur_out[x - 1])
                    || (v.max(cur_msk[x + 1]) < cur_out[x + 1])
                    || (v.max(up_msk[x]) < up_out[x])
                    || (v.max(dn_msk[x]) < dn_out[x])
                {
                    buckets[usize::from(v)].push((row.wrapping_add(x)) as u32);
                }
                x = x.wrapping_add(1);
            }
        } else {
            while x < end_x {
                let v = cur_out[x];
                if (v.min(cur_msk[x - 1]) > cur_out[x - 1])
                    || (v.min(cur_msk[x + 1]) > cur_out[x + 1])
                    || (v.min(up_msk[x]) > up_out[x])
                    || (v.min(dn_msk[x]) > dn_out[x])
                {
                    buckets[usize::from(v)].push((row.wrapping_add(x)) as u32);
                }
                x = x.wrapping_add(1);
            }
        }
    }

    if EROSION {
        for level in 0..256usize {
            let v = level as u8;
            while let Some(idx_u32) = buckets[level].pop() {
                let idx = idx_u32 as usize;
                if out[idx] != v {
                    continue;
                }
                for nidx in [
                    idx.wrapping_sub(1),
                    idx.wrapping_add(1),
                    idx.wrapping_sub(stride),
                    idx.wrapping_add(stride),
                ] {
                    let cand = v.max(msk[nidx]);
                    if cand < out[nidx] {
                        out[nidx] = cand;
                        buckets[usize::from(cand)].push(nidx as u32);
                    }
                }
            }
        }
    } else {
        for level in (0..256usize).rev() {
            let v = level as u8;
            while let Some(idx_u32) = buckets[level].pop() {
                let idx = idx_u32 as usize;
                if out[idx] != v {
                    continue;
                }
                for nidx in [
                    idx.wrapping_sub(1),
                    idx.wrapping_add(1),
                    idx.wrapping_sub(stride),
                    idx.wrapping_add(stride),
                ] {
                    let cand = v.min(msk[nidx]);
                    if cand > out[nidx] {
                        out[nidx] = cand;
                        buckets[usize::from(cand)].push(nidx as u32);
                    }
                }
            }
        }
    }

    for y in 0..height {
        let src_off = (y + 1) * stride + 1;
        output
            .row_mut(y)
            .copy_from_slice(&out[src_off..src_off + width]);
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[allow(clippy::too_many_arguments)]
#[inline]
fn seed_reconstruct_row_neon<const EROSION: bool>(
    row: usize,
    end_x: usize,
    up_out: &[u8],
    cur_out: &[u8],
    dn_out: &[u8],
    up_msk: &[u8],
    cur_msk: &[u8],
    dn_msk: &[u8],
    buckets: &mut [Vec<u32>; 256],
) -> usize {
    use core::arch::aarch64::{
        vld1q_u8, vmaxq_u8, vmaxvq_u8, vminq_u8, vorrq_u8, vqsubq_u8, vst1q_u8,
    };
    let uo = up_out.as_ptr();
    let co = cur_out.as_ptr();
    let do_ = dn_out.as_ptr();
    let um = up_msk.as_ptr();
    let cm = cur_msk.as_ptr();
    let dm = dn_msk.as_ptr();
    let mut x = 1usize;
    // SAFETY: `1 <= x` and `x + 16 <= end_x == width + 1`, while each padded row has
    // length `stride == width + 2`, so `x - 1..x + 17` stays strictly in bounds.
    unsafe {
        while x + 16 <= end_x {
            let v = vld1q_u8(co.add(x));
            let any = if EROSION {
                let d_l = vqsubq_u8(
                    vld1q_u8(co.add(x - 1)),
                    vmaxq_u8(v, vld1q_u8(cm.add(x - 1))),
                );
                let d_r = vqsubq_u8(
                    vld1q_u8(co.add(x + 1)),
                    vmaxq_u8(v, vld1q_u8(cm.add(x + 1))),
                );
                let d_u = vqsubq_u8(vld1q_u8(uo.add(x)), vmaxq_u8(v, vld1q_u8(um.add(x))));
                let d_d = vqsubq_u8(vld1q_u8(do_.add(x)), vmaxq_u8(v, vld1q_u8(dm.add(x))));
                vorrq_u8(vorrq_u8(d_l, d_r), vorrq_u8(d_u, d_d))
            } else {
                let d_l = vqsubq_u8(
                    vminq_u8(v, vld1q_u8(cm.add(x - 1))),
                    vld1q_u8(co.add(x - 1)),
                );
                let d_r = vqsubq_u8(
                    vminq_u8(v, vld1q_u8(cm.add(x + 1))),
                    vld1q_u8(co.add(x + 1)),
                );
                let d_u = vqsubq_u8(vminq_u8(v, vld1q_u8(um.add(x))), vld1q_u8(uo.add(x)));
                let d_d = vqsubq_u8(vminq_u8(v, vld1q_u8(dm.add(x))), vld1q_u8(do_.add(x)));
                vorrq_u8(vorrq_u8(d_l, d_r), vorrq_u8(d_u, d_d))
            };
            if vmaxvq_u8(any) != 0 {
                let mut flags = [0u8; 16];
                vst1q_u8(flags.as_mut_ptr(), any);
                for (k, &flag) in flags.iter().enumerate() {
                    if flag != 0 {
                        let ix = x.wrapping_add(k);
                        buckets[usize::from(cur_out[ix])].push((row.wrapping_add(ix)) as u32);
                    }
                }
            }
            x = x.wrapping_add(16);
        }
    }
    x
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn seed_reconstruct_row_avx2<const EROSION: bool>(
    row: usize,
    end_x: usize,
    up_out: &[u8],
    cur_out: &[u8],
    dn_out: &[u8],
    up_msk: &[u8],
    cur_msk: &[u8],
    dn_msk: &[u8],
    buckets: &mut [Vec<u32>; 256],
) -> usize {
    use core::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8,
        _mm256_movemask_epi8, _mm256_or_si256, _mm256_setzero_si256, _mm256_subs_epu8,
        _mm256_testz_si256,
    };
    let uo = up_out.as_ptr();
    let co = cur_out.as_ptr();
    let do_ = dn_out.as_ptr();
    let um = up_msk.as_ptr();
    let cm = cur_msk.as_ptr();
    let dm = dn_msk.as_ptr();
    let zero = _mm256_setzero_si256();
    let mut x = 1usize;
    while x + 32 <= end_x {
        let v = _mm256_loadu_si256(co.add(x).cast::<__m256i>());
        let any = if EROSION {
            let d_l = _mm256_subs_epu8(
                _mm256_loadu_si256(co.add(x - 1).cast::<__m256i>()),
                _mm256_max_epu8(v, _mm256_loadu_si256(cm.add(x - 1).cast::<__m256i>())),
            );
            let d_r = _mm256_subs_epu8(
                _mm256_loadu_si256(co.add(x + 1).cast::<__m256i>()),
                _mm256_max_epu8(v, _mm256_loadu_si256(cm.add(x + 1).cast::<__m256i>())),
            );
            let d_u = _mm256_subs_epu8(
                _mm256_loadu_si256(uo.add(x).cast::<__m256i>()),
                _mm256_max_epu8(v, _mm256_loadu_si256(um.add(x).cast::<__m256i>())),
            );
            let d_d = _mm256_subs_epu8(
                _mm256_loadu_si256(do_.add(x).cast::<__m256i>()),
                _mm256_max_epu8(v, _mm256_loadu_si256(dm.add(x).cast::<__m256i>())),
            );
            _mm256_or_si256(_mm256_or_si256(d_l, d_r), _mm256_or_si256(d_u, d_d))
        } else {
            let d_l = _mm256_subs_epu8(
                _mm256_min_epu8(v, _mm256_loadu_si256(cm.add(x - 1).cast::<__m256i>())),
                _mm256_loadu_si256(co.add(x - 1).cast::<__m256i>()),
            );
            let d_r = _mm256_subs_epu8(
                _mm256_min_epu8(v, _mm256_loadu_si256(cm.add(x + 1).cast::<__m256i>())),
                _mm256_loadu_si256(co.add(x + 1).cast::<__m256i>()),
            );
            let d_u = _mm256_subs_epu8(
                _mm256_min_epu8(v, _mm256_loadu_si256(um.add(x).cast::<__m256i>())),
                _mm256_loadu_si256(uo.add(x).cast::<__m256i>()),
            );
            let d_d = _mm256_subs_epu8(
                _mm256_min_epu8(v, _mm256_loadu_si256(dm.add(x).cast::<__m256i>())),
                _mm256_loadu_si256(do_.add(x).cast::<__m256i>()),
            );
            _mm256_or_si256(_mm256_or_si256(d_l, d_r), _mm256_or_si256(d_u, d_d))
        };
        if _mm256_testz_si256(any, any) == 0 {
            let mut mask = !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(any, zero)) as u32);
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask.wrapping_sub(1);
                let ix = x.wrapping_add(k);
                buckets[usize::from(cur_out[ix])].push((row.wrapping_add(ix)) as u32);
            }
        }
        x = x.wrapping_add(32);
    }
    x
}

/// Fills grayscale minima that are not connected to the image frame.
pub fn fill_gray_holes(source: &GrayImage) -> GrayImage {
    if source.width() == 0 || source.height() == 0 {
        return source.clone();
    }
    let mut marker = GrayImage::new(source.width(), source.height(), 255);
    for x in 0..source.width() {
        marker.set(x, 0, 0);
        marker.set(x, source.height() - 1, 0);
    }
    for y in 0..source.height() {
        marker.set(0, y, 0);
        marker.set(source.width() - 1, y, 0);
    }
    reconstruct_gray_in_place::<true>(&mut marker, source);
    marker
}

#[cfg(test)]
pub(crate) fn neighbors4(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let mut result = [(usize::MAX, usize::MAX); 4];
    let mut count = 0;
    if x > 0 {
        result[count] = (x - 1, y);
        count += 1;
    }
    if x + 1 < width {
        result[count] = (x + 1, y);
        count += 1;
    }
    if y > 0 {
        result[count] = (x, y - 1);
        count += 1;
    }
    if y + 1 < height {
        result[count] = (x, y + 1);
        count += 1;
    }
    result.into_iter().take(count)
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
fn next_random(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
fn reference_rectangular_gray(
    source: &GrayImage,
    radius_x: usize,
    radius_y: usize,
    maximum: bool,
) -> GrayImage {
    let width = source.width();
    let height = source.height();
    let identity = if maximum { 0 } else { 255 };
    let mut output = GrayImage::new(width, height, identity);
    if width == 0 || height == 0 {
        return output;
    }
    let mut horizontal = vec![identity; width * height];
    for y in 0..height {
        let row = source.row(y);
        for x in 0..width {
            let x_lo = x.saturating_sub(radius_x);
            let x_hi = x.saturating_add(radius_x).min(width - 1);
            let mut value = identity;
            for &sample in &row[x_lo..=x_hi] {
                value = if maximum {
                    value.max(sample)
                } else {
                    value.min(sample)
                };
            }
            horizontal[y * width + x] = value;
        }
    }
    for y in 0..height {
        let y_lo = y.saturating_sub(radius_y);
        let y_hi = y.saturating_add(radius_y).min(height - 1);
        for x in 0..width {
            let mut value = identity;
            for sample_y in y_lo..=y_hi {
                let sample = horizontal[sample_y * width + x];
                value = if maximum {
                    value.max(sample)
                } else {
                    value.min(sample)
                };
            }
            output.set(x, y, value);
        }
    }
    output
}

#[cfg(any(
    test,
    all(
        feature = "wasm-simd-oracle",
        target_arch = "wasm32",
        target_os = "unknown",
        target_feature = "simd128"
    )
))]
pub(crate) fn verify_simd_oracle() -> Result<(), (usize, usize)> {
    fn check_gray(
        case_id: usize,
        actual: &GrayImage,
        expected: &GrayImage,
    ) -> Result<(), (usize, usize)> {
        if actual.width() != expected.width()
            || actual.height() != expected.height()
            || actual.stride() != expected.stride()
        {
            return Err((case_id, 0));
        }
        let width = expected.width();
        for y in 0..expected.height() {
            let actual_row = actual.row(y);
            let expected_row = expected.row(y);
            if let Some(x) = actual_row
                .iter()
                .zip(expected_row)
                .position(|(actual_value, expected_value)| actual_value != expected_value)
            {
                return Err((case_id, y * width + x));
            }
        }
        Ok(())
    }

    let mut case_id = 0usize;

    // Whole-row fixture with samples strictly in (0, 255) across width 17 so the
    // 16-lane `row_extreme_wasm_simd` loop and scalar tail cannot mask an inverted
    // identity accumulator with boundary 0/255 samples.
    let mut interior = GrayImage::with_stride(17, 3, 18, 128);
    for y in 0..3 {
        for x in 0..17 {
            interior.set(x, y, (32 + ((x * 11 + y * 29) % 192)) as u8);
        }
    }
    case_id += 1;
    check_gray(
        case_id,
        &erode_gray(&interior, 16, 0),
        &reference_rectangular_gray(&interior, 16, 0, true),
    )?;
    case_id += 1;
    check_gray(
        case_id,
        &dilate_gray(&interior, 16, 0),
        &reference_rectangular_gray(&interior, 16, 0, false),
    )?;

    let mut state = 0x5349_4d44_4752_4159_u64;
    for (width, height, stride_pad) in [
        (15, 9, 0),
        (16, 17, 3),
        (17, 16, 1),
        (31, 11, 0),
        (63, 19, 2),
        (64, 15, 0),
        (65, 21, 5),
        (129, 13, 0),
    ] {
        let mut image = GrayImage::with_stride(width, height, width + stride_pad, 200);
        for y in 0..height {
            for x in 0..width {
                image.set(x, y, (next_random(&mut state) >> 56) as u8);
            }
        }
        for (rx, ry) in [
            (0, 0),
            (0, 3),
            (3, 0),
            (1, 1),
            (5, 4),
            (16, 8),
            (32, 12),
            (width - 1, 2),
            (2, height - 1),
            (width + 5, height + 5),
        ] {
            case_id += 1;
            check_gray(
                case_id,
                &erode_gray(&image, rx, ry),
                &reference_rectangular_gray(&image, rx, ry, true),
            )?;
            case_id += 1;
            check_gray(
                case_id,
                &dilate_gray(&image, rx, ry),
                &reference_rectangular_gray(&image, rx, ry, false),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_reconstruct_binary(marker: &BinaryImage, mask: &BinaryImage) -> BinaryImage {
        let mut output = marker.and(mask);
        let mut queue = VecDeque::new();
        for y in 0..output.height() {
            for x in 0..output.width() {
                if output.get(x, y) {
                    queue.push_back((x, y));
                }
            }
        }
        while let Some((x, y)) = queue.pop_front() {
            for (nx, ny) in neighbors4(x, y, output.width(), output.height()) {
                if mask.get(nx, ny) && !output.get(nx, ny) {
                    output.set(nx, ny, true);
                    queue.push_back((nx, ny));
                }
            }
        }
        output
    }

    fn reference_reconstruct_gray(marker: &GrayImage, mask: &GrayImage) -> GrayImage {
        let mut output = marker.clone();
        for y in 0..output.height() {
            for x in 0..output.width() {
                output.set(x, y, output.get(x, y).min(mask.get(x, y)));
            }
        }
        let mut buckets = (0..256).map(|_| Vec::<usize>::new()).collect::<Vec<_>>();
        for y in 0..output.height() {
            for x in 0..output.width() {
                let value = output.get(x, y);
                if value != 0 {
                    buckets[value as usize].push(y * output.width() + x);
                }
            }
        }
        let mut finalized = vec![false; output.width() * output.height()];
        for level in (1..=255usize).rev() {
            while let Some(index) = buckets[level].pop() {
                if finalized[index] {
                    continue;
                }
                let x = index % output.width();
                let y = index / output.width();
                if output.get(x, y) as usize != level {
                    continue;
                }
                finalized[index] = true;
                for (nx, ny) in neighbors4(x, y, output.width(), output.height()) {
                    let neighbor_index = ny * output.width() + nx;
                    if finalized[neighbor_index] {
                        continue;
                    }
                    let candidate = (level as u8).min(mask.get(nx, ny));
                    if candidate > output.get(nx, ny) {
                        output.set(nx, ny, candidate);
                        buckets[candidate as usize].push(neighbor_index);
                    }
                }
            }
        }
        output
    }

    fn fixture() -> BinaryImage {
        let mut image = BinaryImage::new(9, 7);
        for y in 2..5 {
            for x in 2..7 {
                image.set(x, y, true);
            }
        }
        image.set(4, 3, false);
        image
    }

    #[test]
    fn erosion_treats_pixels_outside_the_image_as_white() {
        let mut image = BinaryImage::new(5, 5);
        for y in 0..5 {
            for x in 0..5 {
                image.set(x, y, true);
            }
        }
        let eroded = erode(&image, 1, 1);
        assert_eq!(eroded.count_black(), 9);
        assert!(!eroded.get(0, 2));
        assert!(!eroded.get(4, 2));
        assert!(!eroded.get(2, 0));
        assert!(!eroded.get(2, 4));
        assert!(eroded.get(2, 2));
    }

    #[test]
    fn dilation_keeps_white_outside_semantics() {
        let mut image = BinaryImage::new(5, 5);
        image.set(0, 0, true);
        let dilated = dilate(&image, 1, 1);
        assert_eq!(dilated.count_black(), 4);
        assert!(dilated.get(0, 0));
        assert!(dilated.get(1, 1));
    }

    #[test]
    fn opening_and_closing_are_idempotent() {
        let image = fixture();
        let opened = open(&image, 1, 1);
        let closed = close(&image, 1, 1);
        assert_eq!(open(&opened, 1, 1), opened);
        assert_eq!(close(&closed, 1, 1), closed);
    }

    #[test]
    fn reconstruction_stays_in_mask_and_contains_marker() {
        let mask = fixture();
        let mut marker = BinaryImage::new(9, 7);
        marker.set(2, 2, true);
        let reconstructed = reconstruct_binary(&marker, &mask);
        assert_eq!(reconstructed.and(&mask), reconstructed);
        assert_eq!(reconstructed.and(&marker), marker);
        assert!(reconstructed.count_black() > marker.count_black());
    }

    #[test]
    fn boundary_seeded_binary_reconstruction_matches_all_marker_queue() {
        let mut state = 0x5034_425f_5245_434f;
        for _ in 0..160 {
            let width = next_random(&mut state) as usize % 31;
            let height = next_random(&mut state) as usize % 23;
            let mut marker = BinaryImage::new(width, height);
            let mut mask = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    marker.set(x, y, next_random(&mut state) >> 62 == 0);
                    mask.set(x, y, next_random(&mut state) >> 61 != 0);
                }
            }
            assert_eq!(
                reconstruct_binary(&marker, &mask),
                reference_reconstruct_binary(&marker, &mask)
            );
        }
    }

    #[test]
    fn word_parallel_large_bricks_are_bit_exact_to_scalar_morphology() {
        let mut state = 0x91e1_0da5_u64;
        let mut image = BinaryImage::new(103, 97);
        for y in 0..image.height() {
            for x in 0..image.width() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                image.set(x, y, state >> 61 == 0);
            }
        }
        for (radius_x, radius_y) in [(40, 2), (2, 40), (75, 5), (5, 75)] {
            for any in [false, true] {
                assert_eq!(
                    rectangular_binary_words(&image, radius_x, radius_y, any),
                    rectangular_binary_scalar(&image, radius_x, radius_y, any),
                    "radius=({radius_x},{radius_y}) any={any}"
                );
            }
        }
    }

    #[test]
    fn grayscale_morphology_uses_dark_foreground_convention() {
        let mut image = GrayImage::new(5, 5, 200);
        image.set(2, 2, 20);
        let dilated = dilate_gray(&image, 1, 1);
        let eroded = erode_gray(&image, 1, 1);
        assert_eq!(dilated.get(1, 1), 20);
        assert_eq!(dilated.get(3, 3), 20);
        assert_eq!(eroded.get(2, 2), 200);
    }

    #[test]
    fn parallel_grayscale_morphology_is_bit_exact() {
        let mut state = 0x5047_5241_595f_4d4f;
        let width = 257;
        let height = 263;
        let stride = width + 5;
        let mut image = GrayImage::with_stride(width, height, stride, 0);
        for value in image.data_mut() {
            *value = next_random(&mut state) as u8;
        }
        for (radius_x, radius_y) in [(0, 0), (1, 3), (9, 9)] {
            for maximum in [false, true] {
                assert_eq!(
                    rectangular_gray(&image, radius_x, radius_y, maximum),
                    reference_rectangular_gray(&image, radius_x, radius_y, maximum),
                    "radius=({radius_x},{radius_y}) maximum={maximum}"
                );
            }
        }
    }

    fn random_gray(width: usize, height: usize, padding: usize, state: &mut u64) -> GrayImage {
        let mut image = GrayImage::with_stride(width, height, width + padding, 0);
        for value in image.data_mut() {
            *value = (next_random(state) >> 32) as u8;
        }
        image
    }

    #[test]
    fn banded_grayscale_morphology_is_bit_exact_for_any_band_split() {
        let mut state = 0x4241_4e44_4d4f_5250;
        for (width, height, padding) in [(1, 9, 2), (9, 1, 0), (63, 65, 3), (129, 70, 1)] {
            let image = random_gray(width, height, padding, &mut state);
            for (radius_x, radius_y) in [(0, 0), (0, 5), (5, 0), (2, 17), (40, 1), (3, 200)] {
                for maximum in [false, true] {
                    let expected = reference_rectangular_gray(&image, radius_x, radius_y, maximum);
                    for band_rows in [1, 2, 7, 64, height] {
                        for parallel in [false, true] {
                            assert_eq!(
                                rectangular_gray_banded(
                                    &image,
                                    radius_x,
                                    radius_y.min(height - 1),
                                    maximum,
                                    band_rows,
                                    parallel,
                                ),
                                expected,
                                "{width}x{height} radius=({radius_x},{radius_y}) \
                                 maximum={maximum} band={band_rows} parallel={parallel}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn grayscale_morphology_is_bit_exact_across_the_parallel_threshold() {
        let mut state = 0x5448_5245_5348_4f4c;
        // 255x257 stays serial, 256x256 is the first parallel size.
        for (width, height) in [(255, 257), (256, 256), (300, 230)] {
            let image = random_gray(width, height, 3, &mut state);
            for (radius_x, radius_y) in [(1, 1), (0, 12), (12, 0), (7, 130), (usize::MAX, 3)] {
                for maximum in [false, true] {
                    assert_eq!(
                        rectangular_gray(&image, radius_x, radius_y, maximum),
                        reference_rectangular_gray(&image, radius_x, radius_y, maximum),
                        "{width}x{height} radius=({radius_x},{radius_y}) maximum={maximum}"
                    );
                }
            }
        }
    }

    fn reference_rectangular_binary(
        source: &BinaryImage,
        radius_x: usize,
        radius_y: usize,
        any: bool,
    ) -> BinaryImage {
        let (width, height) = (source.width(), source.height());
        let mut output = BinaryImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let mut window = (y as isize - radius_y as isize..=y as isize + radius_y as isize)
                    .flat_map(|sample_y| {
                        (x as isize - radius_x as isize..=x as isize + radius_x as isize)
                            .map(move |sample_x| (sample_x, sample_y))
                    })
                    .map(|(sample_x, sample_y)| {
                        sample_x >= 0
                            && sample_y >= 0
                            && (sample_x as usize) < width
                            && (sample_y as usize) < height
                            && source.get(sample_x as usize, sample_y as usize)
                    });
                output.set(
                    x,
                    y,
                    if any {
                        window.any(|black| black)
                    } else {
                        window.all(|black| black)
                    },
                );
            }
        }
        output
    }

    #[test]
    fn aud6_binary_windows_cross_packed_word_boundaries() {
        // Keep the longer rows shallow so full-word shifts and padding can be
        // checked with a direct pixel-window oracle.
        type RadiusCase = (usize, usize, &'static [(usize, usize)]);
        let cases: &[RadiusCase] = &[
            (1, 8, &[(0, 1), (1, 0)]),
            (63, 8, &[(1, 2), (31, 0)]),
            (64, 9, &[(2, 1), (31, 0)]),
            (65, 8, &[(0, 3), (32, 0)]),
            (129, 9, &[(1, 2), (33, 1), (47, 0)]),
            (9, 44, &[(1, 20), (0, 44)]),
        ];
        for &(width, height, radii) in cases {
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    let black = if width < height {
                        (1..width - 1).contains(&x) || (x + y) % 7 == 0
                    } else if y % 4 == 0 {
                        (x + y * 7) % 33 == 0
                    } else {
                        x != width / 4 + y % 3
                    };
                    image.set(x, y, black);
                }
            }
            for &(radius_x, radius_y) in radii {
                for any in [false, true] {
                    let expected = reference_rectangular_binary(&image, radius_x, radius_y, any);
                    let context =
                        format!("{width}x{height}, radii=({radius_x},{radius_y}), dilation={any}");
                    assert_eq!(
                        rectangular_binary_words(&image, radius_x, radius_y, any),
                        expected,
                        "packed {context}"
                    );
                    assert_eq!(
                        rectangular_binary(&image, radius_x, radius_y, any),
                        expected,
                        "dispatch {context}"
                    );
                }
            }
        }
    }

    #[test]
    fn aud6_grayscale_windows_match_clipped_extrema_on_ramps_and_impulses() {
        let mut image = GrayImage::with_stride(13, 11, 16, 254);
        for y in 0..image.height() {
            for x in 0..image.width() {
                image.set(x, y, (20 + x * 9 + y * 6 + (x * y) % 19) as u8);
            }
        }
        image.set(12, 0, 0);
        image.set(3, 8, 240);
        for (radius_x, radius_y) in [(0, 0), (1, 0), (0, 1), (2, 3), (4, 2), (12, 10)] {
            for maximum in [false, true] {
                let expected = reference_rectangular_gray(&image, radius_x, radius_y, maximum);
                assert_eq!(
                    rectangular_gray(&image, radius_x, radius_y, maximum),
                    expected
                );
                assert_eq!(
                    rectangular_gray_banded(&image, radius_x, radius_y, maximum, 4, false),
                    expected
                );
            }
        }
    }

    #[test]
    fn aud6_reconstruction_follows_a_winding_path_and_clamps_to_the_mask() {
        let path = [
            ".........",
            ".s####...",
            ".....#...",
            ".##b##.d.",
            ".#.....d.",
            ".#####...",
            ".....#...",
            ".....#...",
        ];
        let mut binary_mask = BinaryImage::new(9, 8);
        let mut binary_expected = BinaryImage::new(9, 8);
        let mut gray_mask = GrayImage::new(9, 8, 0);
        let mut gray_expected = GrayImage::new(9, 8, 0);
        for (y, row) in path.iter().enumerate() {
            for (x, point) in row.bytes().enumerate() {
                binary_mask.set(x, y, point != b'.');
                let (ceiling, level) = match point {
                    b'.' => (0, 0),
                    b'd' => (210, 0),
                    b's' => (180, 180),
                    b'b' => (90, 90),
                    _ if y < 3 || (y == 3 && x > 3) => (210, 180),
                    _ => (210, 90),
                };
                gray_mask.set(x, y, ceiling);
                gray_expected.set(x, y, level);
                binary_expected.set(x, y, level != 0);
            }
        }
        let mut binary_marker = BinaryImage::new(9, 8);
        let mut gray_marker = GrayImage::new(9, 8, 0);
        for (x, y) in [(0, 0), (1, 1)] {
            binary_marker.set(x, y, true);
            gray_marker.set(x, y, 240);
        }
        assert_eq!(
            reconstruct_binary(&binary_marker, &binary_mask),
            binary_expected
        );
        assert_eq!(reconstruct_gray(&gray_marker, &gray_mask), gray_expected);

        let complement = |mut image: GrayImage| {
            for sample in image.data_mut() {
                *sample = 255 - *sample;
            }
            image
        };
        assert_eq!(
            reconstruct_gray_by_erosion(&complement(gray_marker), &complement(gray_mask)),
            complement(gray_expected)
        );
    }

    #[test]
    fn aud6_hole_fill_uses_the_lowest_four_connected_spill_level() {
        let mut image = GrayImage::new(9, 8, 180);
        for (x, y) in [(0, 1), (1, 1), (2, 1), (2, 2), (2, 3), (1, 3)] {
            image.set(x, y, 30);
        }
        image.set(3, 3, 100);
        image.set(4, 3, 35);
        image.set(4, 4, 50);
        image.set(1, 4, 170);
        image.set(0, 5, 10);
        image.set(1, 6, 20);
        let mut expected = image.clone();
        expected.set(4, 3, 100);
        expected.set(4, 4, 100);
        expected.set(1, 6, 180);
        assert_eq!(fill_gray_holes(&image), expected);
    }

    #[test]
    fn aud6_binary_morphology_saturates_huge_radii_without_overflow() {
        let mut dot = BinaryImage::new(8, 8);
        dot.set(4, 4, true);
        let mut solid = BinaryImage::new(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                solid.set(x, y, true);
            }
        }
        let empty = BinaryImage::new(8, 8);

        assert_eq!(dilate(&dot, usize::MAX, usize::MAX).count_black(), 64);
        assert_eq!(erode(&solid, usize::MAX, usize::MAX), empty);
        assert_eq!(
            rectangular_binary_scalar(&dot, usize::MAX, usize::MAX, true),
            solid
        );
        assert_eq!(
            rectangular_binary_scalar(&solid, usize::MAX, usize::MAX, false),
            empty
        );

        for (radius_x, radius_y, expected_black) in [
            (usize::MAX, usize::MAX, 64),
            (usize::MAX, 1, 24),
            (1, usize::MAX, 24),
        ] {
            let scalar_dilated = rectangular_binary_scalar(&dot, radius_x, radius_y, true);
            assert_eq!(scalar_dilated.count_black(), expected_black);
            assert_eq!(
                rectangular_binary_words(&dot, radius_x, radius_y, true),
                scalar_dilated
            );
            assert_eq!(dilate(&dot, radius_x, radius_y), scalar_dilated);
            assert_eq!(erode(&solid, radius_x, radius_y), empty);
            assert_eq!(
                rectangular_binary_scalar(&solid, radius_x, radius_y, false),
                empty
            );
            assert_eq!(
                rectangular_binary_words(&solid, radius_x, radius_y, false),
                empty
            );
        }
    }

    #[test]
    fn binary_morphology_paths_match_brute_force_across_the_parallel_threshold() {
        let mut state = 0x4249_4e4d_4f52_5048;
        for (width, height) in [(1, 1), (33, 7), (255, 257), (256, 256)] {
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, next_random(&mut state) >> 62 != 0);
                }
            }
            for (radius_x, radius_y) in [(0, 0), (1, 2), (3, 0), (0, 4)] {
                for any in [false, true] {
                    let expected = reference_rectangular_binary(&image, radius_x, radius_y, any);
                    assert_eq!(
                        rectangular_binary_words(&image, radius_x, radius_y, any),
                        expected,
                        "words {width}x{height} radius=({radius_x},{radius_y}) any={any}"
                    );
                    assert_eq!(
                        rectangular_binary_scalar(&image, radius_x, radius_y, any),
                        expected,
                        "scalar {width}x{height} radius=({radius_x},{radius_y}) any={any}"
                    );
                    assert_eq!(
                        rectangular_binary(&image, radius_x, radius_y, any),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn grayscale_morphology_preserves_zero_and_one_dimensions() {
        for (width, height) in [(0, 0), (0, 1), (1, 0), (1, 1), (1, 17), (17, 1)] {
            let mut image = GrayImage::with_stride(width, height, width + 3, 200);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, (x * 17 + y * 29) as u8);
                }
            }
            for (radius_x, radius_y) in [(0, 0), (1, 3), (usize::MAX, usize::MAX)] {
                let expected_erode = reference_rectangular_gray(&image, radius_x, radius_y, true);
                let actual_erode = erode_gray(&image, radius_x, radius_y);
                let expected_dilate = reference_rectangular_gray(&image, radius_x, radius_y, false);
                let actual_dilate = dilate_gray(&image, radius_x, radius_y);
                assert_eq!(
                    (actual_erode.width(), actual_erode.height()),
                    (width, height)
                );
                assert_eq!(
                    (actual_dilate.width(), actual_dilate.height()),
                    (width, height)
                );
                for y in 0..height {
                    for x in 0..width {
                        assert_eq!(
                            actual_erode.get(x, y),
                            expected_erode.get(x, y),
                            "erode {width}x{height}, radius=({radius_x},{radius_y}), pixel=({x},{y})"
                        );
                        assert_eq!(
                            actual_dilate.get(x, y),
                            expected_dilate.get(x, y),
                            "dilate {width}x{height}, radius=({radius_x},{radius_y}), pixel=({x},{y})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn grayscale_hole_fill_preserves_frame_connected_minima() {
        let mut image = GrayImage::new(7, 7, 180);
        image.set(3, 3, 20);
        image.set(0, 3, 30);
        image.set(1, 3, 30);
        let filled = fill_gray_holes(&image);
        assert_eq!(filled.get(3, 3), 180);
        assert_eq!(filled.get(0, 3), 30);
        assert_eq!(filled.get(1, 3), 30);
    }

    #[test]
    fn grayscale_reconstruction_matches_naive_fixed_point() {
        let mut marker = GrayImage::new(19, 13, 0);
        let mut mask = GrayImage::new(19, 13, 0);
        let mut state = 0x917c_4ad3_u64;
        for y in 0..mask.height() {
            for x in 0..mask.width() {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                let ceiling = (state >> 32) as u8;
                mask.set(x, y, ceiling);
                marker.set(x, y, ceiling.saturating_sub((state >> 24) as u8));
            }
        }
        let mut expected = marker.clone();
        for y in 0..expected.height() {
            for x in 0..expected.width() {
                expected.set(x, y, expected.get(x, y).min(mask.get(x, y)));
            }
        }
        loop {
            let before = expected.clone();
            for y in 0..expected.height() {
                for x in 0..expected.width() {
                    let value = neighbors4(x, y, expected.width(), expected.height())
                        .fold(expected.get(x, y), |value, (nx, ny)| {
                            value.max(expected.get(nx, ny))
                        })
                        .min(mask.get(x, y));
                    expected.set(x, y, value);
                }
            }
            if expected == before {
                break;
            }
        }
        assert_eq!(reconstruct_gray(&marker, &mask), expected);
    }

    #[test]
    fn vincent_gray_reconstruction_matches_hierarchical_queue() {
        let mut state = 0x5034_475f_5245_434f;
        for _ in 0..160 {
            let width = next_random(&mut state) as usize % 29;
            let height = next_random(&mut state) as usize % 21;
            let mut marker = GrayImage::new(width, height, 0);
            let mut mask = GrayImage::new(width, height, 0);
            for y in 0..height {
                for x in 0..width {
                    marker.set(x, y, next_random(&mut state) as u8);
                    mask.set(x, y, next_random(&mut state) as u8);
                }
            }
            assert_eq!(
                reconstruct_gray(&marker, &mask),
                reference_reconstruct_gray(&marker, &mask)
            );
        }
    }

    #[test]
    fn binary_word_morphology_matches_scalar_across_edge_widths_and_radii() {
        let mut state = 0x5641_4e48_4552_4b31_u64;
        for (width, height) in [
            (1, 1),
            (2, 5),
            (7, 13),
            (31, 33),
            (32, 32),
            (33, 31),
            (63, 65),
            (64, 64),
            (65, 63),
            (103, 97),
        ] {
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    image.set(x, y, next_random(&mut state) >> 62 != 0);
                }
            }
            for (rx, ry) in [
                (0, 0),
                (1, 0),
                (0, 1),
                (1, 1),
                (15, 2),
                (16, 16),
                (31, 32),
                (32, 31),
                (33, 33),
                (64, 5),
                (5, 64),
                (width, height),
                (width + 3, height + 3),
            ] {
                for any in [false, true] {
                    assert_eq!(
                        rectangular_binary_words(&image, rx, ry, any),
                        rectangular_binary_scalar(&image, rx, ry, any),
                        "{width}x{height} radius=({rx},{ry}) any={any}"
                    );
                }
            }
            // Extreme radii must not overflow.
            assert_eq!(
                rectangular_binary_words(&image, usize::MAX, usize::MAX, false),
                BinaryImage::new(width, height)
            );
            let dilated_max = rectangular_binary_words(&image, usize::MAX, usize::MAX, true);
            assert_eq!(
                dilated_max,
                rectangular_binary_scalar(&image, width, height, true)
            );
        }
    }

    #[test]
    fn reconstruct_gray_by_erosion_matches_inverted_dilation() {
        let mut state = 0x4552_4f53_494f_4e31_u64;
        for (width, height, stride_pad) in [(0, 0, 0), (1, 1, 2), (17, 19, 3), (33, 25, 0)] {
            let mut marker = GrayImage::with_stride(width, height, width + stride_pad, 0);
            let mut mask = GrayImage::with_stride(width, height, width + stride_pad, 0);
            for y in 0..height {
                for x in 0..width {
                    marker.set(x, y, next_random(&mut state) as u8);
                    mask.set(x, y, next_random(&mut state) as u8);
                }
            }
            let invert_ref = |img: &GrayImage| {
                let mut out = img.clone();
                for y in 0..img.height() {
                    for (t, &v) in out.row_mut(y).iter_mut().zip(img.row(y)) {
                        *t = 255 - v;
                    }
                }
                out
            };
            let expected = invert_ref(&reconstruct_gray(&invert_ref(&marker), &invert_ref(&mask)));
            assert_eq!(reconstruct_gray_by_erosion(&marker, &mask), expected);
        }
    }

    #[test]
    fn grayscale_morphology_matches_reference_across_simd_edge_widths_and_radii() {
        assert_eq!(verify_simd_oracle(), Ok(()));
    }
}
