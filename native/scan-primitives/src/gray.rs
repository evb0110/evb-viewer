use crate::parallel::prelude::*;
use std::{borrow::Cow, ops::Range};

const HISTOGRAM_PARALLEL_PIXELS: usize = 65_536;

fn histogram_strip(strip: &[u8], width: usize, stride: usize) -> [u64; 256] {
    if strip.len() <= u32::MAX as usize {
        let mut h0 = [0u32; 256];
        let mut h1 = [0u32; 256];
        let mut h2 = [0u32; 256];
        let mut h3 = [0u32; 256];
        let mut accum_slice = |slice: &[u8]| {
            let mut chunks = slice.chunks_exact(8);
            for chunk in &mut chunks {
                let i0 = usize::from(chunk[0]);
                let i1 = usize::from(chunk[1]);
                let i2 = usize::from(chunk[2]);
                let i3 = usize::from(chunk[3]);
                h0[i0] = h0[i0].wrapping_add(1);
                h1[i1] = h1[i1].wrapping_add(1);
                h2[i2] = h2[i2].wrapping_add(1);
                h3[i3] = h3[i3].wrapping_add(1);
                let i4 = usize::from(chunk[4]);
                let i5 = usize::from(chunk[5]);
                let i6 = usize::from(chunk[6]);
                let i7 = usize::from(chunk[7]);
                h0[i4] = h0[i4].wrapping_add(1);
                h1[i5] = h1[i5].wrapping_add(1);
                h2[i6] = h2[i6].wrapping_add(1);
                h3[i7] = h3[i7].wrapping_add(1);
            }
            for &value in chunks.remainder() {
                let idx = usize::from(value);
                h0[idx] = h0[idx].wrapping_add(1);
            }
        };
        if stride == width {
            let usable = (strip.len() / stride).wrapping_mul(stride);
            accum_slice(&strip[..usable]);
        } else {
            for row_with_pad in strip.chunks_exact(stride) {
                accum_slice(&row_with_pad[..width]);
            }
        }
        let mut out = [0u64; 256];
        for i in 0..256 {
            out[i] = u64::from(h0[i])
                .wrapping_add(u64::from(h1[i]))
                .wrapping_add(u64::from(h2[i]))
                .wrapping_add(u64::from(h3[i]));
        }
        return out;
    }
    let mut h0 = [0u64; 256];
    let mut h1 = [0u64; 256];
    let mut h2 = [0u64; 256];
    let mut h3 = [0u64; 256];
    for row_with_pad in strip.chunks_exact(stride) {
        let row = &row_with_pad[..width];
        let mut chunks = row.chunks_exact(8);
        for chunk in &mut chunks {
            let i0 = usize::from(chunk[0]);
            let i1 = usize::from(chunk[1]);
            let i2 = usize::from(chunk[2]);
            let i3 = usize::from(chunk[3]);
            h0[i0] = h0[i0].wrapping_add(1);
            h1[i1] = h1[i1].wrapping_add(1);
            h2[i2] = h2[i2].wrapping_add(1);
            h3[i3] = h3[i3].wrapping_add(1);
            let i4 = usize::from(chunk[4]);
            let i5 = usize::from(chunk[5]);
            let i6 = usize::from(chunk[6]);
            let i7 = usize::from(chunk[7]);
            h0[i4] = h0[i4].wrapping_add(1);
            h1[i5] = h1[i5].wrapping_add(1);
            h2[i6] = h2[i6].wrapping_add(1);
            h3[i7] = h3[i7].wrapping_add(1);
        }
        for &value in chunks.remainder() {
            let idx = usize::from(value);
            h0[idx] = h0[idx].wrapping_add(1);
        }
    }
    for i in 0..256 {
        h0[i] = h0[i]
            .wrapping_add(h1[i])
            .wrapping_add(h2[i])
            .wrapping_add(h3[i]);
    }
    h0
}

/// Owned 8-bit grayscale image with an explicit byte stride.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrayImage {
    width: usize,
    height: usize,
    stride: usize,
    data: Vec<u8>,
}

/// Borrowed 8-bit grayscale image with an explicit byte stride.
#[derive(Clone, Copy, Debug)]
pub struct GrayView<'a> {
    width: usize,
    height: usize,
    stride: usize,
    data: &'a [u8],
}

impl GrayImage {
    /// Creates a tightly packed image filled with `value`.
    pub fn new(width: usize, height: usize, value: u8) -> Self {
        Self::with_stride(width, height, width, value)
    }

    /// Creates an image with caller-selected stride.
    pub fn with_stride(width: usize, height: usize, stride: usize, value: u8) -> Self {
        assert!(stride >= width);
        Self {
            width,
            height,
            stride,
            data: vec![value; stride.saturating_mul(height)],
        }
    }

    /// Constructs an image after validating the buffer dimensions.
    pub fn from_vec(width: usize, height: usize, stride: usize, data: Vec<u8>) -> Option<Self> {
        (stride >= width && data.len() == stride.checked_mul(height)?).then_some(Self {
            width,
            height,
            stride,
            data,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub fn stride(&self) -> usize {
        self.stride
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
    pub fn view(&self) -> GrayView<'_> {
        GrayView {
            width: self.width,
            height: self.height,
            stride: self.stride,
            data: &self.data,
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.stride + x]
    }
    pub fn set(&mut self, x: usize, y: usize, value: u8) {
        self.data[y * self.stride + x] = value;
    }

    pub fn row(&self, y: usize) -> &[u8] {
        &self.data[self.row_range(y)]
    }

    pub fn row_mut(&mut self, y: usize) -> &mut [u8] {
        let range = self.row_range(y);
        &mut self.data[range]
    }

    /// 256-bin histogram over visible pixels (ignoring stride padding), unrolled
    /// four ways to break store-to-load forwarding stalls on uniform paper runs.
    pub(crate) fn histogram(&self) -> [u64; 256] {
        if self.width == 0 || self.height == 0 {
            return [0u64; 256];
        }
        if crate::parallel::current_num_threads() <= 1
            || self.width.saturating_mul(self.height) < HISTOGRAM_PARALLEL_PIXELS
        {
            return histogram_strip(&self.data, self.width, self.stride);
        }
        let strip_rows = (16_384 / self.width).clamp(64, 4096).min(self.height);
        let strip_bytes = strip_rows * self.stride;
        self.data
            .par_chunks(strip_bytes)
            .map(|strip| histogram_strip(strip, self.width, self.stride))
            .reduce(
                || [0u64; 256],
                |mut left, right| {
                    for i in 0..256 {
                        left[i] += right[i];
                    }
                    left
                },
            )
    }

    fn row_range(&self, y: usize) -> Range<usize> {
        let start = y * self.stride;
        start..start + self.width
    }

    /// Downscales with area averaging so neither dimension exceeds its bound.
    pub fn downscale_to_fit(&self, max_width: usize, max_height: usize) -> Self {
        if self.width <= max_width && self.height <= max_height {
            return self.clone();
        }
        let scale = (self.width as f64 / max_width.max(1) as f64)
            .max(self.height as f64 / max_height.max(1) as f64);
        let scaled_dimension = |length: usize| ((length as f64 / scale).round() as usize).max(1);
        let out_width = scaled_dimension(self.width);
        let out_height = scaled_dimension(self.height);
        self.downscale_to_dimensions(out_width, out_height)
    }

    /// Downscales with area averaging to the exact requested dimensions.
    pub fn downscale_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        assert!(out_width > 0);
        assert!(out_height > 0);
        if self.width == out_width && self.height == out_height {
            return self.clone();
        }
        // Exact 2x2 area average: every tap has equal weight (out_w * out_h) and
        // `area = 4 * out_w * out_h`, so `(p00 + p01 + p10 + p11) >> 2` is
        // bit-identical to the general exact area integral.
        if self.width == out_width.saturating_mul(2) && self.height == out_height.saturating_mul(2)
        {
            return self.downscale_exact_2x2(out_width, out_height);
        }
        let x_taps = AreaTaps::new(self.width, out_width);
        let y_taps = AreaTaps::new(self.height, out_height);
        let area = self.width as u64 * self.height as u64;
        // Vertical weights sum to `self.height`, so each column accumulator is at
        // most `255 * self.height`, which fits in `u32` whenever `self.height <= 16_000_000`.
        // Horizontal sums are at most `255 * area`; for `area <= 11_000_000`
        // (`256 * area^2 < 2^55` and `sum < 2^32`), a single `u64` reciprocal
        // multiply-shift `((sum as u64) * recip) >> 55` is exact with zero divisions.
        const RECIP_SHIFT: u32 = 55;
        const MAX_U32_AREA: u64 = 11_000_000;
        const MAX_FAST_DIV_AREA: u64 = 1u64 << 28;
        const MAX_U32_HEIGHT: usize = 16_000_000;
        let mut output = Self::new(out_width, out_height, 0);
        if self.height <= MAX_U32_HEIGHT && area <= MAX_U32_AREA {
            let recip = (1u64 << RECIP_SHIFT).div_ceil(area);
            output
                .data_mut()
                .par_chunks_mut(out_width)
                .enumerate()
                .for_each_init(
                    || vec![0u32; self.width],
                    |columns, (oy, output_row)| {
                        columns.fill(0);
                        accumulate_rows_u32(columns, y_taps.get(oy), |y| self.row(y));
                        for (ox, target) in output_row.iter_mut().enumerate() {
                            let (first, weights) = x_taps.get(ox);
                            let mut sum = 0u32;
                            for (offset, &weight) in weights.iter().enumerate() {
                                sum = sum.wrapping_add(
                                    (weight as u32).wrapping_mul(columns[first + offset]),
                                );
                            }
                            *target = ((u64::from(sum).wrapping_mul(recip)) >> RECIP_SHIFT) as u8;
                        }
                    },
                );
        } else if self.height <= MAX_U32_HEIGHT && (2..MAX_FAST_DIV_AREA).contains(&area) {
            // Up to 268M pixels (e.g. 400-600 DPI scans): column sums still fit in u32 so
            // SIMD `accumulate_rows_u32` applies, while horizontal sums stay in u64 and
            // divide exactly via `ceil(2^64 / area)` (single `umulh`/`mul`).
            let recip64 = (1u128 << 64).div_ceil(u128::from(area)) as u64;
            output
                .data_mut()
                .par_chunks_mut(out_width)
                .enumerate()
                .for_each_init(
                    || vec![0u32; self.width],
                    |columns, (oy, output_row)| {
                        columns.fill(0);
                        accumulate_rows_u32(columns, y_taps.get(oy), |y| self.row(y));
                        for (ox, target) in output_row.iter_mut().enumerate() {
                            let (first, weights) = x_taps.get(ox);
                            let mut sum = 0u64;
                            for (offset, &weight) in weights.iter().enumerate() {
                                sum = sum.wrapping_add(
                                    weight.wrapping_mul(u64::from(columns[first + offset])),
                                );
                            }
                            *target = ((u128::from(sum) * u128::from(recip64)) >> 64) as u8;
                        }
                    },
                );
        } else {
            output
                .data_mut()
                .par_chunks_mut(out_width)
                .enumerate()
                .for_each_init(
                    || vec![0u64; self.width],
                    |columns, (oy, output_row)| {
                        columns.fill(0);
                        accumulate_rows(columns, y_taps.get(oy), |y| self.row(y));
                        for (ox, target) in output_row.iter_mut().enumerate() {
                            *target = (weighted_sum(columns, x_taps.get(ox), 1, 0) / area) as u8;
                        }
                    },
                );
        }
        output
    }

    fn downscale_exact_2x2(&self, out_width: usize, out_height: usize) -> Self {
        let mut output = Self::new(out_width, out_height, 0);
        output
            .data_mut()
            .par_chunks_mut(out_width)
            .enumerate()
            .for_each(|(oy, out_row)| {
                let r0 = self.row(oy * 2);
                let r1 = self.row(oy * 2 + 1);
                downscale_2x2_row(r0, r1, out_row);
            });
        output
    }

    /// Resamples to the exact requested dimensions in either direction: area
    /// averaging where the image shrinks, bilinear interpolation where it
    /// grows, so a page scaled up to a document-wide canvas keeps continuous
    /// tone instead of gaining nearest-neighbour blocks.
    pub fn resample_to_dimensions(&self, out_width: usize, out_height: usize) -> Self {
        assert!(out_width > 0);
        assert!(out_height > 0);
        if self.width == out_width && self.height == out_height {
            return self.clone();
        }
        if out_width <= self.width && out_height <= self.height {
            return self.downscale_to_dimensions(out_width, out_height);
        }
        // Each axis is resampled by the rule that fits its own direction, so a
        // page that grows in one axis and shrinks in the other is neither
        // aliased nor blocked.
        let intermediate = if out_width < self.width {
            Cow::Owned(self.downscale_to_dimensions(out_width, self.height))
        } else if out_height < self.height {
            Cow::Owned(self.downscale_to_dimensions(self.width, out_height))
        } else {
            Cow::Borrowed(self)
        };
        let x_map: Vec<(usize, usize, f64, f64)> = axis_samples(intermediate.width, out_width)
            .into_iter()
            .map(|(x0, x1, wx)| (x0, x1, 1.0 - wx, wx))
            .collect();
        let y_map = axis_samples(intermediate.height, out_height);
        let mut output = Self::new(out_width, out_height, 0);
        output
            .data_mut()
            .par_chunks_mut(out_width)
            .enumerate()
            .for_each(|(oy, row)| {
                let (y0, y1, wy) = y_map[oy];
                let wy0 = 1.0 - wy;
                let top = intermediate.row(y0);
                let bottom = intermediate.row(y1);
                for (target, &(x0, x1, wx0, wx)) in row.iter_mut().zip(&x_map) {
                    let tl = top[x0];
                    let tr = top[x1];
                    let bl = bottom[x0];
                    let br = bottom[x1];
                    if ((tl ^ tr) | (tl ^ bl) | (tl ^ br)) == 0 {
                        *target = tl;
                    } else {
                        let top_value = f64::from(tl) * wx0 + f64::from(tr) * wx;
                        let bottom_value = f64::from(bl) * wx0 + f64::from(br) * wx;
                        *target = (top_value * wy0 + bottom_value * wy)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                }
            });
        output
    }
}

/// Flattened exact area-coverage weights for reducing `source_len` samples to
/// `out_len`: the first source index each output covers and the overlap of
/// every covered source sample, in units of 1/`out_len`. Each output's
/// weights sum to `source_len`, so a fractional edge pixel counts only for
/// the share it covers and the same physical cells give the same average at
/// any whole-number resolution multiple.
pub(crate) struct AreaTaps {
    spans: Vec<(usize, usize, usize)>,
    weights: Vec<u64>,
}

impl AreaTaps {
    pub(crate) fn new(source_len: usize, out_len: usize) -> Self {
        let (source, out) = (source_len as u64, out_len as u64);
        let mut spans = Vec::with_capacity(out_len);
        let mut weights = Vec::with_capacity(source_len.saturating_add(out_len));
        for index in 0..out {
            let (low, high) = (index * source, (index + 1) * source);
            let (first, last) = (low / out, (high - 1) / out);
            let start = weights.len();
            for cell in first..=last {
                weights.push(((cell + 1) * out).min(high) - (cell * out).max(low));
            }
            spans.push((first as usize, start, weights.len()));
        }
        Self { spans, weights }
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> (usize, &[u64]) {
        let (first, start, end) = self.spans[index];
        (first, &self.weights[start..end])
    }
}

/// Adds each covered row, scaled by its vertical weight, into `columns`.
pub(crate) fn accumulate_rows<'a>(
    columns: &mut [u64],
    (first, weights): (usize, &[u64]),
    row: impl Fn(usize) -> &'a [u8],
) {
    for (offset, &weight) in weights.iter().enumerate() {
        for (sum, &value) in columns.iter_mut().zip(row(first + offset)) {
            *sum += weight * u64::from(value);
        }
    }
}

/// Exact 2x2 row box average: `out[ox] = ((r0[2*ox] + r0[2*ox+1] + r1[2*ox] + r1[2*ox+1]) >> 2) as u8`.
#[inline]
fn downscale_2x2_row(r0: &[u8], r1: &[u8], out: &mut [u8]) {
    let out_w = out.len();
    debug_assert!(r0.len() >= out_w * 2);
    debug_assert!(r1.len() >= out_w * 2);
    let mut ox = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            u16x8_add, u16x8_extadd_pairwise_u8x16, u16x8_shr, u8x16_narrow_i16x8, v128_load,
            v128_store,
        };
        let p0 = r0.as_ptr();
        let p1 = r1.as_ptr();
        let op = out.as_mut_ptr();
        while ox + 16 <= out_w {
            let ix = ox * 2;
            // SAFETY: `ix + 32 <= out_w * 2 <= r0.len(), r1.len()` and `ox + 16 <= out_w`.
            unsafe {
                let a0 = v128_load(p0.add(ix).cast());
                let b0 = v128_load(p0.add(ix + 16).cast());
                let a1 = v128_load(p1.add(ix).cast());
                let b1 = v128_load(p1.add(ix + 16).cast());
                let lo = u16x8_shr(
                    u16x8_add(
                        u16x8_extadd_pairwise_u8x16(a0),
                        u16x8_extadd_pairwise_u8x16(a1),
                    ),
                    2,
                );
                let hi = u16x8_shr(
                    u16x8_add(
                        u16x8_extadd_pairwise_u8x16(b0),
                        u16x8_extadd_pairwise_u8x16(b1),
                    ),
                    2,
                );
                v128_store(op.add(ox).cast(), u8x16_narrow_i16x8(lo, hi));
            }
            ox = ox.wrapping_add(16);
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        use core::arch::aarch64::{
            vaddq_u16, vcombine_u8, vld1q_u8, vpaddlq_u8, vshrn_n_u16, vst1q_u8,
        };
        let p0 = r0.as_ptr();
        let p1 = r1.as_ptr();
        let op = out.as_mut_ptr();
        while ox + 16 <= out_w {
            let ix = ox.wrapping_mul(2);
            // SAFETY: `ix + 32 <= out_w * 2 <= r0.len(), r1.len()` and `ox + 16 <= out_w`.
            unsafe {
                let a0 = vld1q_u8(p0.add(ix));
                let b0 = vld1q_u8(p0.add(ix + 16));
                let a1 = vld1q_u8(p1.add(ix));
                let b1 = vld1q_u8(p1.add(ix + 16));
                let lo = vshrn_n_u16::<2>(vaddq_u16(vpaddlq_u8(a0), vpaddlq_u8(a1)));
                let hi = vshrn_n_u16::<2>(vaddq_u16(vpaddlq_u8(b0), vpaddlq_u8(b1)));
                vst1q_u8(op.add(ox), vcombine_u8(lo, hi));
            }
            ox = ox.wrapping_add(16);
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability was just checked.
            unsafe {
                ox = downscale_2x2_row_avx2(r0, r1, out);
            }
        }
    }
    while ox < out_w {
        let ix = ox.wrapping_mul(2);
        let sum = u16::from(r0[ix])
            .wrapping_add(u16::from(r0[ix + 1]))
            .wrapping_add(u16::from(r1[ix]))
            .wrapping_add(u16::from(r1[ix + 1]));
        out[ox] = (sum >> 2) as u8;
        ox = ox.wrapping_add(1);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn downscale_2x2_row_avx2(r0: &[u8], r1: &[u8], out: &mut [u8]) -> usize {
    use core::arch::x86_64::{
        __m256i, _mm256_add_epi16, _mm256_loadu_si256, _mm256_maddubs_epi16, _mm256_packus_epi16,
        _mm256_permute4x64_epi64, _mm256_set1_epi8, _mm256_srli_epi16, _mm256_storeu_si256,
    };
    let out_w = out.len();
    let p0 = r0.as_ptr();
    let p1 = r1.as_ptr();
    let op = out.as_mut_ptr();
    let ones = _mm256_set1_epi8(1);
    let mut ox = 0usize;
    while ox + 32 <= out_w {
        let ix = ox.wrapping_mul(2);
        let a0 = _mm256_loadu_si256(p0.add(ix).cast::<__m256i>());
        let b0 = _mm256_loadu_si256(p0.add(ix + 32).cast::<__m256i>());
        let a1 = _mm256_loadu_si256(p1.add(ix).cast::<__m256i>());
        let b1 = _mm256_loadu_si256(p1.add(ix + 32).cast::<__m256i>());
        let lo = _mm256_srli_epi16(
            _mm256_add_epi16(
                _mm256_maddubs_epi16(a0, ones),
                _mm256_maddubs_epi16(a1, ones),
            ),
            2,
        );
        let hi = _mm256_srli_epi16(
            _mm256_add_epi16(
                _mm256_maddubs_epi16(b0, ones),
                _mm256_maddubs_epi16(b1, ones),
            ),
            2,
        );
        let packed = _mm256_permute4x64_epi64(_mm256_packus_epi16(lo, hi), 0xD8);
        _mm256_storeu_si256(op.add(ox).cast::<__m256i>(), packed);
        ox = ox.wrapping_add(32);
    }
    ox
}

/// Adds each covered row, scaled by its vertical weight, into `u32` `columns`.
#[inline]
pub(crate) fn accumulate_rows_u32<'a>(
    columns: &mut [u32],
    (first, weights): (usize, &[u64]),
    row: impl Fn(usize) -> &'a [u8],
) {
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
    for (offset, &weight_u64) in weights.iter().enumerate() {
        let weight = weight_u64 as u32;
        let src = row(first + offset);
        let len = columns.len().min(src.len());
        let mut x = 0usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{
                i32x4_add, i32x4_mul, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16,
                u32x4_extend_high_u16x8, u32x4_extend_low_u16x8, u32x4_splat, v128_load,
                v128_store,
            };
            let vw = u32x4_splat(weight);
            let sp = src.as_ptr();
            let cp = columns.as_mut_ptr();
            while x + 16 <= len {
                // SAFETY: `x + 16 <= len <= src.len(), columns.len()`.
                unsafe {
                    let bytes = v128_load(sp.add(x).cast());
                    let lo16 = u16x8_extend_low_u8x16(bytes);
                    let hi16 = u16x8_extend_high_u8x16(bytes);
                    let v0 = i32x4_mul(u32x4_extend_low_u16x8(lo16), vw);
                    let v1 = i32x4_mul(u32x4_extend_high_u16x8(lo16), vw);
                    let v2 = i32x4_mul(u32x4_extend_low_u16x8(hi16), vw);
                    let v3 = i32x4_mul(u32x4_extend_high_u16x8(hi16), vw);
                    let c0 = v128_load(cp.add(x).cast());
                    let c1 = v128_load(cp.add(x + 4).cast());
                    let c2 = v128_load(cp.add(x + 8).cast());
                    let c3 = v128_load(cp.add(x + 12).cast());
                    v128_store(cp.add(x).cast(), i32x4_add(c0, v0));
                    v128_store(cp.add(x + 4).cast(), i32x4_add(c1, v1));
                    v128_store(cp.add(x + 8).cast(), i32x4_add(c2, v2));
                    v128_store(cp.add(x + 12).cast(), i32x4_add(c3, v3));
                }
                x = x.wrapping_add(16);
            }
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        {
            use core::arch::aarch64::{
                vdupq_n_u32, vget_low_u16, vget_low_u8, vld1q_u32, vld1q_u8, vmlaq_u32,
                vmovl_high_u16, vmovl_high_u8, vmovl_u16, vmovl_u8, vst1q_u32,
            };
            let sp = src.as_ptr();
            let cp = columns.as_mut_ptr();
            // SAFETY: `x + 16 <= len <= src.len(), columns.len()`.
            unsafe {
                let vw = vdupq_n_u32(weight);
                while x + 16 <= len {
                    let bytes = vld1q_u8(sp.add(x));
                    let lo16 = vmovl_u8(vget_low_u8(bytes));
                    let hi16 = vmovl_high_u8(bytes);
                    let c0 = vmlaq_u32(vld1q_u32(cp.add(x)), vmovl_u16(vget_low_u16(lo16)), vw);
                    let c1 = vmlaq_u32(vld1q_u32(cp.add(x + 4)), vmovl_high_u16(lo16), vw);
                    let c2 = vmlaq_u32(vld1q_u32(cp.add(x + 8)), vmovl_u16(vget_low_u16(hi16)), vw);
                    let c3 = vmlaq_u32(vld1q_u32(cp.add(x + 12)), vmovl_high_u16(hi16), vw);
                    vst1q_u32(cp.add(x), c0);
                    vst1q_u32(cp.add(x + 4), c1);
                    vst1q_u32(cp.add(x + 8), c2);
                    vst1q_u32(cp.add(x + 12), c3);
                    x = x.wrapping_add(16);
                }
            }
        }
        #[cfg(target_arch = "x86_64")]
        if use_avx2 {
            // SAFETY: AVX2 availability was checked above.
            unsafe {
                x = accumulate_row_u32_avx2(columns, src, weight, len);
            }
        }
        while x < len {
            columns[x] = columns[x].wrapping_add(weight.wrapping_mul(u32::from(src[x])));
            x = x.wrapping_add(1);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn accumulate_row_u32_avx2(
    columns: &mut [u32],
    src: &[u8],
    weight: u32,
    len: usize,
) -> usize {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm256_add_epi32, _mm256_cvtepu8_epi32, _mm256_loadu_si256,
        _mm256_mullo_epi32, _mm256_set1_epi32, _mm256_storeu_si256, _mm_loadl_epi64,
    };
    let vw = _mm256_set1_epi32(weight as i32);
    let sp = src.as_ptr();
    let cp = columns.as_mut_ptr();
    let mut x = 0usize;
    while x + 16 <= len {
        let v0 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(sp.add(x).cast::<__m128i>()));
        let v1 = _mm256_cvtepu8_epi32(_mm_loadl_epi64(sp.add(x + 8).cast::<__m128i>()));
        let c0 = _mm256_add_epi32(
            _mm256_loadu_si256(cp.add(x).cast::<__m256i>()),
            _mm256_mullo_epi32(v0, vw),
        );
        let c1 = _mm256_add_epi32(
            _mm256_loadu_si256(cp.add(x + 8).cast::<__m256i>()),
            _mm256_mullo_epi32(v1, vw),
        );
        _mm256_storeu_si256(cp.add(x).cast::<__m256i>(), c0);
        _mm256_storeu_si256(cp.add(x + 8).cast::<__m256i>(), c1);
        x = x.wrapping_add(16);
    }
    x
}

/// Weighted horizontal sum of one channel of interleaved column sums.
pub(crate) fn weighted_sum(
    columns: &[u64],
    (first, weights): (usize, &[u64]),
    channels: usize,
    channel: usize,
) -> u64 {
    weights
        .iter()
        .enumerate()
        .map(|(offset, &weight)| weight * columns[(first + offset) * channels + channel])
        .sum()
}

pub(crate) fn axis_samples(source_len: usize, out_len: usize) -> Vec<(usize, usize, f64)> {
    (0..out_len)
        .map(|index| {
            if source_len == 1 || out_len == 1 {
                return (0, 0, 0.0);
            }
            let position = (index as f64 + 0.5) * source_len as f64 / out_len as f64 - 0.5;
            let clamped = position.clamp(0.0, (source_len - 1) as f64);
            let low = clamped.floor() as usize;
            let high = (low + 1).min(source_len - 1);
            (low, high, clamped - low as f64)
        })
        .collect()
}

impl<'a> GrayView<'a> {
    pub fn width(self) -> usize {
        self.width
    }
    pub fn height(self) -> usize {
        self.height
    }
    pub fn stride(self) -> usize {
        self.stride
    }
    #[inline]
    pub fn get(self, x: usize, y: usize) -> u8 {
        self.data[y * self.stride + x]
    }
    pub fn row(self, y: usize) -> &'a [u8] {
        let start = y * self.stride;
        &self.data[start..start + self.width]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_downscale(image: &GrayImage, max_width: usize, max_height: usize) -> GrayImage {
        if image.width <= max_width && image.height <= max_height {
            return image.clone();
        }
        let scale = (image.width as f64 / max_width.max(1) as f64)
            .max(image.height as f64 / max_height.max(1) as f64);
        let out_width = ((image.width as f64 / scale).round() as usize).max(1);
        let out_height = ((image.height as f64 / scale).round() as usize).max(1);
        // Brute-force exact coverage: integrate every source pixel's overlap
        // with each output cell on a grid scaled by both lengths.
        let overlap = |cell: usize, source: usize, source_len: usize, out_len: usize| {
            let (low, high) = (cell * source_len, (cell + 1) * source_len);
            ((source + 1) * out_len)
                .min(high)
                .saturating_sub((source * out_len).max(low)) as u64
        };
        let mut output = GrayImage::new(out_width, out_height, 255);
        for oy in 0..out_height {
            for ox in 0..out_width {
                let mut sum = 0u64;
                for y in 0..image.height {
                    let weight_y = overlap(oy, y, image.height, out_height);
                    for x in 0..image.width {
                        sum += weight_y
                            * overlap(ox, x, image.width, out_width)
                            * u64::from(image.get(x, y));
                    }
                }
                output.set(ox, oy, (sum / (image.width * image.height) as u64) as u8);
            }
        }
        output
    }

    #[test]
    fn preserves_padding_and_averages_pixels() {
        let image = GrayImage::from_vec(2, 2, 3, vec![0, 10, 99, 20, 30, 99]).unwrap();
        assert_eq!(image.view().row(1), &[20, 30]);
        assert_eq!(image.downscale_to_fit(1, 1).get(0, 0), 15);
    }

    #[test]
    fn fractional_horizontal_reduction_integrates_partial_pixel_coverage() {
        let source = GrayImage::from_vec(3, 1, 3, vec![0, 255, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(2, 1).data(),
            &[85, 255],
            "the first output cell covers one black pixel and half a white pixel"
        );
    }

    #[test]
    fn fractional_vertical_reduction_preserves_symmetric_tones() {
        let source = GrayImage::from_vec(1, 3, 1, vec![255, 0, 255]).unwrap();
        assert_eq!(
            source.resample_to_dimensions(1, 2).data(),
            &[170, 170],
            "equal fractional coverage must preserve the symmetry of a white-black-white column"
        );
    }

    #[test]
    fn upscaling_keeps_ink_where_the_page_scale_puts_it() {
        // A bar across the middle fifth of a small page: scaling the page to
        // twice its size has to put the bar across the middle fifth of the
        // result, and interpolate its interior rather than repeat pixels.
        let mut image = GrayImage::new(20, 20, 255);
        for y in 8..12 {
            for x in 2..18 {
                image.set(x, y, 0);
            }
        }

        let scaled = image.resample_to_dimensions(40, 40);

        assert_eq!((scaled.width(), scaled.height()), (40, 40));
        let ink_rows = (0..scaled.height())
            .filter(|&y| (0..scaled.width()).any(|x| scaled.get(x, y) < 128))
            .collect::<Vec<_>>();
        assert_eq!(*ink_rows.first().unwrap(), 16);
        assert_eq!(*ink_rows.last().unwrap(), 23);
        assert_eq!(scaled.get(20, 20), 0);
        assert_eq!(scaled.get(1, 1), 255);
        // A downscale still averages, and a mixed direction does both.
        assert_eq!(image.resample_to_dimensions(10, 10).width(), 10);
        let mixed = image.resample_to_dimensions(40, 10);
        assert_eq!((mixed.width(), mixed.height()), (40, 10));
    }

    #[test]
    fn exact_dimension_downscale_honors_independently_rounded_non_integer_ratio() {
        let image = GrayImage::new(1_000, 1_001, 127);
        let output = image.downscale_to_dimensions(667, 667);

        assert_eq!((output.width(), output.height()), (667, 667));
    }

    #[test]
    fn row_slice_downscale_is_bit_identical_to_scalar_access() {
        let mut state = 0x5036_435f_4752_4159_u64;
        for case in 0..120 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let width = 1 + state as usize % 79;
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let height = 1 + state as usize % 61;
            let stride = width + case % 7;
            let mut image = GrayImage::with_stride(width, height, stride, 231);
            for y in 0..height {
                for value in image.row_mut(y) {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    *value = state as u8;
                }
            }
            let max_width = case % 37;
            let max_height = (case * 11) % 31;
            assert_eq!(
                image.downscale_to_fit(max_width, max_height),
                reference_downscale(&image, max_width, max_height)
            );
        }
    }

    #[test]
    fn histogram_ignores_stride_padding_and_matches_scalar_count() {
        for (width, height, stride_pad) in [
            (0, 0, 0),
            (1, 1, 3),
            (3, 5, 2),
            (17, 9, 5),
            (32, 4, 0),
            (256, 256, 0),
            (301, 260, 7),
            (1, 70_000, 3),
        ] {
            let mut image = GrayImage::with_stride(width, height, width + stride_pad, 255);
            let mut expected = [0u64; 256];
            for y in 0..height {
                for x in 0..width {
                    let v = ((x * 37 + y * 53) & 0xff) as u8;
                    image.set(x, y, v);
                    expected[usize::from(v)] += 1;
                }
            }
            assert_eq!(image.histogram(), expected, "{width}x{height}+{stride_pad}");
        }
    }

    #[test]
    fn large_area_downscale_matches_exact_u64_division() {
        // 4001 * 3000 = 12_003_000 > MAX_U32_AREA (11_000_000), exercising the
        // `u32` column accumulation + `u64` 64-bit reciprocal multiply-shift path.
        let (w, h) = (4_001usize, 3_000usize);
        let (ow, oh) = (11usize, 7usize);
        let mut data = vec![0u8; w * h];
        for y in 0..h {
            let base = (y.wrapping_mul(37)) as u8;
            let row = &mut data[y * w..(y + 1) * w];
            for (x, px) in row.iter_mut().enumerate() {
                *px = base.wrapping_add((x.wrapping_mul(13)) as u8);
            }
        }
        let img = GrayImage::from_vec(w, h, w, data).unwrap();
        let got = img.downscale_to_dimensions(ow, oh);

        let x_taps = AreaTaps::new(w, ow);
        let y_taps = AreaTaps::new(h, oh);
        let area = w as u64 * h as u64;
        let mut columns = vec![0u64; w];
        for oy in 0..oh {
            columns.fill(0);
            accumulate_rows(&mut columns, y_taps.get(oy), |y| img.row(y));
            for ox in 0..ow {
                let expected = (weighted_sum(&columns, x_taps.get(ox), 1, 0) / area) as u8;
                assert_eq!(got.get(ox, oy), expected, "mismatch at ({ox}, {oy})");
            }
        }
    }
}
