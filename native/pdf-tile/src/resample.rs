//! Tile-ROI cropping, packed 1-bit expansion, separable Hermite downsampling,
//! and premultiplication/unpremultiplication helpers.
//!
//! All resampling is defined in full-image downscaled pixel coordinates so that
//! cropping to any tile ROI produces bit-identical pixels to full-image downscaling
//! (zero seams across tile boundaries).

use std::sync::LazyLock;

const WEIGHT_BITS: u32 = 14;
const WEIGHT_SCALE: i32 = 1 << WEIGHT_BITS;
const WEIGHT_HALF: u32 = 1 << (WEIGHT_BITS - 1);
/// Number of output rows processed per vertical strip to cap intermediate scratch memory.
const STRIP_ROWS: usize = 64;

/// 256-entry LUT mapping one MSB-first packed byte to 8 luma values for `[0, 255]`.
static PACKED_1BIT_LUMA_NORMAL: LazyLock<Box<[[u8; 8]; 256]>> =
    LazyLock::new(|| Box::new(build_1bit_luma_lut([0, 255])));

/// 256-entry LUT mapping one MSB-first packed byte to 8 luma values for `[255, 0]`.
static PACKED_1BIT_LUMA_INVERTED: LazyLock<Box<[[u8; 8]; 256]>> =
    LazyLock::new(|| Box::new(build_1bit_luma_lut([255, 0])));

/// 256-entry LUT mapping one MSB-first packed byte to 8 opaque RGBA8 pixels for `[0, 255]`.
static PACKED_1BIT_RGBA_NORMAL: LazyLock<Box<[[u8; 32]; 256]>> =
    LazyLock::new(|| Box::new(build_1bit_rgba_lut([0, 255])));

/// 256-entry LUT mapping one MSB-first packed byte to 8 opaque RGBA8 pixels for `[255, 0]`.
static PACKED_1BIT_RGBA_INVERTED: LazyLock<Box<[[u8; 32]; 256]>> =
    LazyLock::new(|| Box::new(build_1bit_rgba_lut([255, 0])));

fn build_1bit_luma_lut(lut2: [u8; 2]) -> [[u8; 8]; 256] {
    let mut table = [[0u8; 8]; 256];
    for (byte, out) in table.iter_mut().enumerate() {
        for (bit, slot) in out.iter_mut().enumerate() {
            *slot = lut2[(byte >> (7 - bit)) & 1];
        }
    }
    table
}

fn build_1bit_rgba_lut(lut2: [u8; 2]) -> [[u8; 32]; 256] {
    let mut table = [[0u8; 32]; 256];
    for (byte, out) in table.iter_mut().enumerate() {
        for bit in 0..8 {
            let g = lut2[(byte >> (7 - bit)) & 1];
            let base = bit * 4;
            out[base] = g;
            out[base + 1] = g;
            out[base + 2] = g;
            out[base + 3] = 255;
        }
    }
    table
}

/// Exact reciprocal table matching `vello_common::util::unpremultiply`.
const fn build_unpremul_reciprocals() -> [u16; 256] {
    let mut values = [0u16; 256];
    let mut alpha = 1usize;
    while alpha < 256 {
        let round_factor = alpha / 2;
        values[alpha] = ((255 * 256 + round_factor) / alpha) as u16;
        alpha += 1;
    }
    values
}

const UNPREMUL_RECIPROCALS: [u16; 256] = build_unpremul_reciprocals();

/// Convert premultiplied RGBA8 pixels to straight RGBA8 in place using the same
/// fixed-point reciprocal rounding as `vello_common::pixmap::unpremultiply_rgba8`.
pub(crate) fn unpremultiply_rgba8_in_place(data: &mut [u8]) {
    for pixel in data.chunks_exact_mut(4) {
        let a = pixel[3];
        if a == 0 || a == 255 {
            continue;
        }
        let recip = UNPREMUL_RECIPROCALS[a as usize];
        pixel[0] = (u16::from(pixel[0]).wrapping_mul(recip).wrapping_add(128) >> 8) as u8;
        pixel[1] = (u16::from(pixel[1]).wrapping_mul(recip).wrapping_add(128) >> 8) as u8;
        pixel[2] = (u16::from(pixel[2]).wrapping_mul(recip).wrapping_add(128) >> 8) as u8;
    }
}

/// Premultiply straight RGBA8 pixels in place.
#[inline]
pub(crate) fn div_255_round(v: u16) -> u8 {
    ((v + (v >> 8) + 1) >> 8) as u8
}

#[inline]
fn hermite(t: f64) -> f64 {
    let t = t.abs();
    if t < 1.0 {
        (2.0 * t - 3.0) * t * t + 1.0
    } else {
        0.0
    }
}

/// Precomputed 1D separable resampling taps for a contiguous output range `[dst_start..dst_end)`.
struct AxisPlan {
    /// For each output pixel in `0..(dst_end - dst_start)`: `(src_start, tap_offset, tap_count)`.
    spans: Vec<(u32, u32, u16)>,
    /// Flattened 14-bit fixed-point weights (each span's weights sum to `WEIGHT_SCALE`).
    weights: Vec<u16>,
    /// Minimum source coordinate touched by any tap.
    src_min: u32,
    /// Maximum source coordinate (inclusive) touched by any tap.
    src_max: u32,
    /// True when `dst_len == src_len` (identity 1:1 copy).
    identity: bool,
}

impl AxisPlan {
    fn new(src_len: u32, dst_len: u32, dst_start: u32, dst_end: u32) -> Self {
        debug_assert!(src_len > 0 && dst_len > 0 && dst_start < dst_end && dst_end <= dst_len);
        let count = (dst_end - dst_start) as usize;
        if src_len == dst_len {
            return Self {
                spans: Vec::new(),
                weights: Vec::new(),
                src_min: dst_start,
                src_max: dst_end - 1,
                identity: true,
            };
        }

        let scale = f64::from(src_len) / f64::from(dst_len);
        let support = scale.max(1.0);
        let inv_filter_scale = 1.0 / support;
        let max_src = src_len - 1;

        let approx_taps = ((2.0 * support).ceil() as usize + 2).min(src_len as usize);
        let mut spans = Vec::with_capacity(count);
        let mut weights = Vec::with_capacity(count * approx_taps);
        let mut raw_weights = Vec::with_capacity(approx_taps);

        let mut src_min = u32::MAX;
        let mut src_max = 0u32;

        for dst_i in dst_start..dst_end {
            let center = (f64::from(dst_i) + 0.5) * scale - 0.5;
            let left = (center - support).floor().max(0.0) as u32;
            let right = (center + support).ceil().min(f64::from(max_src)) as u32;

            raw_weights.clear();
            let mut sum = 0.0f64;
            let mut first_nz: Option<u32> = None;
            let mut last_nz: u32 = left;

            for sx in left..=right {
                let w = hermite((f64::from(sx) - center) * inv_filter_scale);
                if w > 0.0 {
                    if first_nz.is_none() {
                        first_nz = Some(sx);
                    }
                    last_nz = sx;
                }
                raw_weights.push(w);
                sum += w;
            }

            let offset = weights.len() as u32;
            if sum <= 0.0 || first_nz.is_none() {
                let nearest = center.round().clamp(0.0, f64::from(max_src)) as u32;
                weights.push(WEIGHT_SCALE as u16);
                spans.push((nearest, offset, 1));
                src_min = src_min.min(nearest);
                src_max = src_max.max(nearest);
                continue;
            }

            let start_sx = first_nz.unwrap();
            let trim_start = (start_sx - left) as usize;
            let trim_end = (last_nz - left) as usize + 1;
            let trimmed = &raw_weights[trim_start..trim_end];
            let inv_sum = f64::from(WEIGHT_SCALE) / sum;

            let mut q_sum = 0i32;
            let mut max_idx = 0usize;
            let mut max_val = 0i32;

            for (i, &w) in trimmed.iter().enumerate() {
                let q = (w * inv_sum).round() as i32;
                let q = q.clamp(0, WEIGHT_SCALE);
                if q > max_val {
                    max_val = q;
                    max_idx = i;
                }
                q_sum += q;
                weights.push(q as u16);
            }

            let residual = WEIGHT_SCALE - q_sum;
            if residual != 0 {
                let slot = &mut weights[offset as usize + max_idx];
                *slot = (i32::from(*slot) + residual).clamp(0, WEIGHT_SCALE) as u16;
            }

            let tap_count = trimmed.len() as u16;
            spans.push((start_sx, offset, tap_count));
            src_min = src_min.min(start_sx);
            src_max = src_max.max(last_nz);
        }

        Self {
            spans,
            weights,
            src_min,
            src_max,
            identity: false,
        }
    }
}

/// Unpack a horizontal slice `[sx_start..sx_end)` of one packed 1-bit row into 8-bit values.
fn unpack_1bit_row_slice(
    packed_row: &[u8],
    sx_start: u32,
    sx_end: u32,
    lut2: [u8; 2],
    out: &mut [u8],
) {
    let count = (sx_end - sx_start) as usize;
    debug_assert_eq!(out.len(), count);
    if count == 0 {
        return;
    }

    let custom_lut;
    let lut: &[[u8; 8]; 256] = if lut2 == [0, 255] {
        &PACKED_1BIT_LUMA_NORMAL
    } else if lut2 == [255, 0] {
        &PACKED_1BIT_LUMA_INVERTED
    } else {
        custom_lut = build_1bit_luma_lut(lut2);
        &custom_lut
    };

    let mut sx = sx_start as usize;
    let end = sx_end as usize;
    let mut dst = 0usize;

    // Leading partial byte.
    let head_bit = sx & 7;
    if head_bit != 0 {
        let byte = packed_row.get(sx >> 3).copied().unwrap_or(0);
        let take = (8 - head_bit).min(end - sx);
        out[dst..dst + take].copy_from_slice(&lut[byte as usize][head_bit..head_bit + take]);
        sx += take;
        dst += take;
    }

    // Full aligned bytes.
    let full_bytes = (end - sx) >> 3;
    let start_byte = sx >> 3;
    for b in 0..full_bytes {
        let byte = packed_row.get(start_byte + b).copied().unwrap_or(0);
        out[dst..dst + 8].copy_from_slice(&lut[byte as usize]);
        dst += 8;
    }
    sx += full_bytes << 3;

    // Trailing partial byte.
    let tail_bits = end - sx;
    if tail_bits != 0 {
        let byte = packed_row.get(sx >> 3).copied().unwrap_or(0);
        out[dst..dst + tail_bits].copy_from_slice(&lut[byte as usize][..tail_bits]);
    }
}

/// Expand or downscale a ROI `[dx0..dx1, dy0..dy1)` of a packed 1-bit grayscale image
/// directly into an opaque RGBA8 buffer (`(dx1 - dx0) * (dy1 - dy0) * 4` bytes).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_packed_1bit_roi_opaque_rgba(
    data: &[u8],
    src_w: u32,
    src_h: u32,
    row_bytes: usize,
    lut2: [u8; 2],
    full_dst_w: u32,
    full_dst_h: u32,
    dx0: u32,
    dy0: u32,
    dx1: u32,
    dy1: u32,
) -> Vec<u8> {
    let roi_w = (dx1 - dx0) as usize;
    let roi_h = (dy1 - dy0) as usize;
    let mut out = vec![0u8; roi_w * roi_h * 4];

    // Fast path: 1:1 no downscale — expand packed bits directly to RGBA8 using 32-byte LUT.
    if full_dst_w == src_w && full_dst_h == src_h {
        let custom_lut;
        let lut: &[[u8; 32]; 256] = if lut2 == [0, 255] {
            &PACKED_1BIT_RGBA_NORMAL
        } else if lut2 == [255, 0] {
            &PACKED_1BIT_RGBA_INVERTED
        } else {
            custom_lut = build_1bit_rgba_lut(lut2);
            &custom_lut
        };

        let sx_start = dx0 as usize;
        let sx_end = dx1 as usize;
        let head_bit = sx_start & 7;
        let head_take = if head_bit != 0 {
            (8 - head_bit).min(roi_w)
        } else {
            0
        };
        let aligned_start = sx_start + head_take;
        let full_bytes = (sx_end - aligned_start) >> 3;
        let start_byte = aligned_start >> 3;
        let tail_bits = (sx_end - aligned_start) & 7;
        let tail_byte_idx = start_byte + full_bytes;

        for (ry, sy) in (dy0..dy1).enumerate() {
            let packed_row = data
                .get(sy as usize * row_bytes..(sy as usize + 1) * row_bytes)
                .unwrap_or_default();
            let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
            let mut dst = 0usize;

            if head_take != 0 {
                let byte = packed_row.get(sx_start >> 3).copied().unwrap_or(0);
                let src_slice = &lut[byte as usize][head_bit * 4..(head_bit + head_take) * 4];
                dst_row[dst..dst + head_take * 4].copy_from_slice(src_slice);
                dst += head_take * 4;
            }

            for b in 0..full_bytes {
                let byte = packed_row.get(start_byte + b).copied().unwrap_or(0);
                dst_row[dst..dst + 32].copy_from_slice(&lut[byte as usize]);
                dst += 32;
            }

            if tail_bits != 0 {
                let byte = packed_row.get(tail_byte_idx).copied().unwrap_or(0);
                dst_row[dst..dst + tail_bits * 4]
                    .copy_from_slice(&lut[byte as usize][..tail_bits * 4]);
            }
        }
        return out;
    }

    // Downscale path: unpack only the visible source slice per row, resample in vertical strips.
    let x_plan = AxisPlan::new(src_w, full_dst_w, dx0, dx1);
    let y_plan = AxisPlan::new(src_h, full_dst_h, dy0, dy1);
    let sx_min = x_plan.src_min;
    let sx_span_len = (x_plan.src_max - sx_min + 1) as usize;
    let mut unpacked_row = vec![0u8; sx_span_len];

    resample_luma_strips(
        &x_plan,
        &y_plan,
        roi_w,
        roi_h,
        dy0,
        |sy, h_out| {
            let packed_row = data
                .get(sy as usize * row_bytes..(sy as usize + 1) * row_bytes)
                .unwrap_or_default();
            unpack_1bit_row_slice(
                packed_row,
                sx_min,
                x_plan.src_max + 1,
                lut2,
                &mut unpacked_row,
            );
            resample_row_luma(&unpacked_row, sx_min, &x_plan, h_out);
        },
        |ry, luma_row| {
            let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
            for (px, &g) in dst_row.chunks_exact_mut(4).zip(luma_row) {
                px[0] = g;
                px[1] = g;
                px[2] = g;
                px[3] = 255;
            }
        },
    );

    out
}

/// Crop and optionally downscale a ROI of an 8-bit luma image (with optional same-size alpha)
/// into a premultiplied RGBA8 buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_luma8_roi_rgba(
    luma: &[u8],
    alpha: Option<&[u8]>,
    src_w: u32,
    src_h: u32,
    full_dst_w: u32,
    full_dst_h: u32,
    dx0: u32,
    dy0: u32,
    dx1: u32,
    dy1: u32,
) -> Vec<u8> {
    let roi_w = (dx1 - dx0) as usize;
    let roi_h = (dy1 - dy0) as usize;
    let mut out = vec![0u8; roi_w * roi_h * 4];
    let stride = src_w as usize;

    if full_dst_w == src_w && full_dst_h == src_h {
        let sx0 = dx0 as usize;
        match alpha {
            None => {
                for (ry, sy) in (dy0..dy1).enumerate() {
                    let src_row =
                        &luma[sy as usize * stride + sx0..sy as usize * stride + sx0 + roi_w];
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for (px, &g) in dst_row.chunks_exact_mut(4).zip(src_row) {
                        px[0] = g;
                        px[1] = g;
                        px[2] = g;
                        px[3] = 255;
                    }
                }
            }
            Some(alpha) => {
                for (ry, sy) in (dy0..dy1).enumerate() {
                    let off = sy as usize * stride + sx0;
                    let src_row = &luma[off..off + roi_w];
                    let a_row = &alpha[off..off + roi_w];
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for ((px, &g), &a) in dst_row.chunks_exact_mut(4).zip(src_row).zip(a_row) {
                        let pg = div_255_round(u16::from(g) * u16::from(a));
                        px[0] = pg;
                        px[1] = pg;
                        px[2] = pg;
                        px[3] = a;
                    }
                }
            }
        }
        return out;
    }

    let x_plan = AxisPlan::new(src_w, full_dst_w, dx0, dx1);
    let y_plan = AxisPlan::new(src_h, full_dst_h, dy0, dy1);
    let sx_min = x_plan.src_min as usize;
    let sx_max = x_plan.src_max as usize;

    match alpha {
        None => {
            resample_luma_strips(
                &x_plan,
                &y_plan,
                roi_w,
                roi_h,
                dy0,
                |sy, h_out| {
                    let row = &luma[sy as usize * stride + sx_min..=sy as usize * stride + sx_max];
                    resample_row_luma(row, x_plan.src_min, &x_plan, h_out);
                },
                |ry, g_row| {
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for (px, &g) in dst_row.chunks_exact_mut(4).zip(g_row) {
                        px[0] = g;
                        px[1] = g;
                        px[2] = g;
                        px[3] = 255;
                    }
                },
            );
        }
        Some(alpha) => {
            // Premultiply luma by alpha on only the touched source pixels, resample both luma & alpha.
            let mut premul_row = vec![0u8; sx_max - sx_min + 1];
            resample_luma_alpha_strips(
                &x_plan,
                &y_plan,
                roi_w,
                roi_h,
                dy0,
                |sy, h_luma, h_alpha| {
                    let off = sy as usize * stride + sx_min;
                    let len = sx_max - sx_min + 1;
                    let l_slice = &luma[off..off + len];
                    let a_slice = &alpha[off..off + len];
                    for ((dst, &g), &a) in premul_row.iter_mut().zip(l_slice).zip(a_slice) {
                        *dst = div_255_round(u16::from(g) * u16::from(a));
                    }
                    resample_row_luma(&premul_row, x_plan.src_min, &x_plan, h_luma);
                    resample_row_luma(a_slice, x_plan.src_min, &x_plan, h_alpha);
                },
                |ry, pg_row, a_row| {
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for ((px, &pg), &a) in dst_row.chunks_exact_mut(4).zip(pg_row).zip(a_row) {
                        let pg = pg.min(a);
                        px[0] = pg;
                        px[1] = pg;
                        px[2] = pg;
                        px[3] = a;
                    }
                },
            );
        }
    }

    out
}

/// Crop and optionally downscale a ROI of a solid-color image with an 8-bit alpha mask
/// into a premultiplied RGBA8 buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_solid_alpha_roi_rgba(
    color: [u8; 3],
    alpha: &[u8],
    src_w: u32,
    src_h: u32,
    full_dst_w: u32,
    full_dst_h: u32,
    dx0: u32,
    dy0: u32,
    dx1: u32,
    dy1: u32,
) -> Vec<u8> {
    let roi_w = (dx1 - dx0) as usize;
    let roi_h = (dy1 - dy0) as usize;
    let mut out = vec![0u8; roi_w * roi_h * 4];
    let stride = src_w as usize;
    let [r, g, b] = color;

    if full_dst_w == src_w && full_dst_h == src_h {
        let sx0 = dx0 as usize;
        for (ry, sy) in (dy0..dy1).enumerate() {
            let a_row = &alpha[sy as usize * stride + sx0..sy as usize * stride + sx0 + roi_w];
            let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
            for (px, &a) in dst_row.chunks_exact_mut(4).zip(a_row) {
                let a16 = u16::from(a);
                px[0] = div_255_round(u16::from(r) * a16);
                px[1] = div_255_round(u16::from(g) * a16);
                px[2] = div_255_round(u16::from(b) * a16);
                px[3] = a;
            }
        }
        return out;
    }

    let x_plan = AxisPlan::new(src_w, full_dst_w, dx0, dx1);
    let y_plan = AxisPlan::new(src_h, full_dst_h, dy0, dy1);
    let sx_min = x_plan.src_min as usize;
    let sx_max = x_plan.src_max as usize;

    resample_luma_strips(
        &x_plan,
        &y_plan,
        roi_w,
        roi_h,
        dy0,
        |sy, h_out| {
            let row = &alpha[sy as usize * stride + sx_min..=sy as usize * stride + sx_max];
            resample_row_luma(row, x_plan.src_min, &x_plan, h_out);
        },
        |ry, a_row| {
            let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
            for (px, &a) in dst_row.chunks_exact_mut(4).zip(a_row) {
                let a16 = u16::from(a);
                px[0] = div_255_round(u16::from(r) * a16);
                px[1] = div_255_round(u16::from(g) * a16);
                px[2] = div_255_round(u16::from(b) * a16);
                px[3] = a;
            }
        },
    );

    out
}

/// Crop and optionally downscale a ROI of an 8-bit RGB image (with optional same-size alpha)
/// into a premultiplied RGBA8 buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_rgb8_roi_rgba(
    rgb: &[u8],
    alpha: Option<&[u8]>,
    src_w: u32,
    src_h: u32,
    full_dst_w: u32,
    full_dst_h: u32,
    dx0: u32,
    dy0: u32,
    dx1: u32,
    dy1: u32,
) -> Vec<u8> {
    let roi_w = (dx1 - dx0) as usize;
    let roi_h = (dy1 - dy0) as usize;
    let mut out = vec![0u8; roi_w * roi_h * 4];
    let rgb_stride = src_w as usize * 3;
    let alpha_stride = src_w as usize;

    if full_dst_w == src_w && full_dst_h == src_h {
        let sx0 = dx0 as usize;
        match alpha {
            None => {
                for (ry, sy) in (dy0..dy1).enumerate() {
                    let row_off = sy as usize * rgb_stride + sx0 * 3;
                    let src_row = &rgb[row_off..row_off + roi_w * 3];
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for (px, s) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(3)) {
                        px[0] = s[0];
                        px[1] = s[1];
                        px[2] = s[2];
                        px[3] = 255;
                    }
                }
            }
            Some(alpha) => {
                for (ry, sy) in (dy0..dy1).enumerate() {
                    let rgb_off = sy as usize * rgb_stride + sx0 * 3;
                    let a_off = sy as usize * alpha_stride + sx0;
                    let src_row = &rgb[rgb_off..rgb_off + roi_w * 3];
                    let a_row = &alpha[a_off..a_off + roi_w];
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for ((px, s), &a) in dst_row
                        .chunks_exact_mut(4)
                        .zip(src_row.chunks_exact(3))
                        .zip(a_row)
                    {
                        let a16 = u16::from(a);
                        px[0] = div_255_round(u16::from(s[0]) * a16);
                        px[1] = div_255_round(u16::from(s[1]) * a16);
                        px[2] = div_255_round(u16::from(s[2]) * a16);
                        px[3] = a;
                    }
                }
            }
        }
        return out;
    }

    let x_plan = AxisPlan::new(src_w, full_dst_w, dx0, dx1);
    let y_plan = AxisPlan::new(src_h, full_dst_h, dy0, dy1);
    let sx_min = x_plan.src_min as usize;
    let sx_len = (x_plan.src_max - x_plan.src_min + 1) as usize;

    match alpha {
        None => {
            resample_rgb_strips(
                &x_plan,
                &y_plan,
                roi_w,
                roi_h,
                dy0,
                |sy, h_out| {
                    let off = sy as usize * rgb_stride + sx_min * 3;
                    let row = &rgb[off..off + sx_len * 3];
                    resample_row_rgb(row, x_plan.src_min, &x_plan, h_out);
                },
                |ry, rgb_row| {
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for (px, s) in dst_row.chunks_exact_mut(4).zip(rgb_row.chunks_exact(3)) {
                        px[0] = s[0];
                        px[1] = s[1];
                        px[2] = s[2];
                        px[3] = 255;
                    }
                },
            );
        }
        Some(alpha) => {
            let mut premul_row = vec![0u8; sx_len * 4];
            resample_rgba_strips(
                &x_plan,
                &y_plan,
                roi_w,
                roi_h,
                dy0,
                |sy, h_out| {
                    let rgb_off = sy as usize * rgb_stride + sx_min * 3;
                    let a_off = sy as usize * alpha_stride + sx_min;
                    let rgb_slice = &rgb[rgb_off..rgb_off + sx_len * 3];
                    let a_slice = &alpha[a_off..a_off + sx_len];
                    for ((dst, s), &a) in premul_row
                        .chunks_exact_mut(4)
                        .zip(rgb_slice.chunks_exact(3))
                        .zip(a_slice)
                    {
                        let a16 = u16::from(a);
                        dst[0] = div_255_round(u16::from(s[0]) * a16);
                        dst[1] = div_255_round(u16::from(s[1]) * a16);
                        dst[2] = div_255_round(u16::from(s[2]) * a16);
                        dst[3] = a;
                    }
                    resample_row_rgba(&premul_row, x_plan.src_min, &x_plan, h_out);
                },
                |ry, rgba_row| {
                    let dst_row = &mut out[ry * roi_w * 4..(ry + 1) * roi_w * 4];
                    for (px, s) in dst_row.chunks_exact_mut(4).zip(rgba_row.chunks_exact(4)) {
                        let a = s[3];
                        px[0] = s[0].min(a);
                        px[1] = s[1].min(a);
                        px[2] = s[2].min(a);
                        px[3] = a;
                    }
                },
            );
        }
    }

    out
}

#[inline]
fn resample_row_luma(src: &[u8], src_offset: u32, plan: &AxisPlan, dst: &mut [u8]) {
    if plan.identity {
        dst.copy_from_slice(src);
        return;
    }
    for (out, &(start_sx, w_off, taps)) in dst.iter_mut().zip(&plan.spans) {
        let s_idx = (start_sx - src_offset) as usize;
        let w_idx = w_off as usize;
        let taps = usize::from(taps);
        let mut acc = WEIGHT_HALF;
        let s_slice = &src[s_idx..s_idx + taps];
        let w_slice = &plan.weights[w_idx..w_idx + taps];
        for (&sv, &w) in s_slice.iter().zip(w_slice) {
            acc += u32::from(sv) * u32::from(w);
        }
        *out = (acc >> WEIGHT_BITS) as u8;
    }
}

#[inline]
fn resample_row_rgb(src: &[u8], src_offset: u32, plan: &AxisPlan, dst: &mut [u8]) {
    if plan.identity {
        dst.copy_from_slice(src);
        return;
    }
    for (out, &(start_sx, w_off, taps)) in dst.chunks_exact_mut(3).zip(&plan.spans) {
        let s_idx = (start_sx - src_offset) as usize * 3;
        let w_idx = w_off as usize;
        let taps = usize::from(taps);
        let mut acc_r = WEIGHT_HALF;
        let mut acc_g = WEIGHT_HALF;
        let mut acc_b = WEIGHT_HALF;
        let s_slice = &src[s_idx..s_idx + taps * 3];
        let w_slice = &plan.weights[w_idx..w_idx + taps];
        for (px, &w) in s_slice.chunks_exact(3).zip(w_slice) {
            let w = u32::from(w);
            acc_r += u32::from(px[0]) * w;
            acc_g += u32::from(px[1]) * w;
            acc_b += u32::from(px[2]) * w;
        }
        out[0] = (acc_r >> WEIGHT_BITS) as u8;
        out[1] = (acc_g >> WEIGHT_BITS) as u8;
        out[2] = (acc_b >> WEIGHT_BITS) as u8;
    }
}

#[inline]
fn resample_row_rgba(src: &[u8], src_offset: u32, plan: &AxisPlan, dst: &mut [u8]) {
    if plan.identity {
        dst.copy_from_slice(src);
        return;
    }
    for (out, &(start_sx, w_off, taps)) in dst.chunks_exact_mut(4).zip(&plan.spans) {
        let s_idx = (start_sx - src_offset) as usize * 4;
        let w_idx = w_off as usize;
        let taps = usize::from(taps);
        let mut acc_r = WEIGHT_HALF;
        let mut acc_g = WEIGHT_HALF;
        let mut acc_b = WEIGHT_HALF;
        let mut acc_a = WEIGHT_HALF;
        let s_slice = &src[s_idx..s_idx + taps * 4];
        let w_slice = &plan.weights[w_idx..w_idx + taps];
        for (px, &w) in s_slice.chunks_exact(4).zip(w_slice) {
            let w = u32::from(w);
            acc_r += u32::from(px[0]) * w;
            acc_g += u32::from(px[1]) * w;
            acc_b += u32::from(px[2]) * w;
            acc_a += u32::from(px[3]) * w;
        }
        out[0] = (acc_r >> WEIGHT_BITS) as u8;
        out[1] = (acc_g >> WEIGHT_BITS) as u8;
        out[2] = (acc_b >> WEIGHT_BITS) as u8;
        out[3] = (acc_a >> WEIGHT_BITS) as u8;
    }
}

fn strip_y_bounds(y_plan: &AxisPlan, dy0: u32, ry_start: usize, ry_end: usize) -> (u32, u32) {
    if y_plan.identity {
        return (dy0 + ry_start as u32, dy0 + ry_end as u32 - 1);
    }
    let mut min_sy = u32::MAX;
    let mut max_sy = 0u32;
    for &(start_sy, _, taps) in &y_plan.spans[ry_start..ry_end] {
        min_sy = min_sy.min(start_sy);
        max_sy = max_sy.max(start_sy + u32::from(taps) - 1);
    }
    (min_sy, max_sy)
}

#[allow(clippy::too_many_arguments)]
fn resample_luma_strips(
    _x_plan: &AxisPlan,
    y_plan: &AxisPlan,
    roi_w: usize,
    roi_h: usize,
    dy0: u32,
    mut fill_h_row: impl FnMut(u32, &mut [u8]),
    mut emit_row: impl FnMut(usize, &[u8]),
) {
    if y_plan.identity {
        let mut row_buf = vec![0u8; roi_w];
        for ry in 0..roi_h {
            fill_h_row(dy0 + ry as u32, &mut row_buf);
            emit_row(ry, &row_buf);
        }
        return;
    }

    let mut strip_buf: Vec<u8> = Vec::new();
    let mut acc_buf = vec![0u32; roi_w];
    let mut out_row = vec![0u8; roi_w];
    let mut ry_start = 0usize;

    while ry_start < roi_h {
        let ry_end = (ry_start + STRIP_ROWS).min(roi_h);
        let (sy_min, sy_max) = strip_y_bounds(y_plan, dy0, ry_start, ry_end);
        let sy_count = (sy_max - sy_min + 1) as usize;
        strip_buf.resize(sy_count * roi_w, 0);

        for sy in sy_min..=sy_max {
            let local_y = (sy - sy_min) as usize;
            fill_h_row(sy, &mut strip_buf[local_y * roi_w..(local_y + 1) * roi_w]);
        }

        for ry in ry_start..ry_end {
            let (start_sy, w_off, taps) = y_plan.spans[ry];
            acc_buf.fill(WEIGHT_HALF);
            let w_slice = &y_plan.weights[w_off as usize..w_off as usize + usize::from(taps)];
            for (t, &w) in w_slice.iter().enumerate() {
                let w = u32::from(w);
                let row_idx = (start_sy - sy_min) as usize + t;
                let src_row = &strip_buf[row_idx * roi_w..(row_idx + 1) * roi_w];
                for (acc, &sv) in acc_buf.iter_mut().zip(src_row) {
                    *acc += u32::from(sv) * w;
                }
            }
            for (dst, &acc) in out_row.iter_mut().zip(&acc_buf) {
                *dst = (acc >> WEIGHT_BITS) as u8;
            }
            emit_row(ry, &out_row);
        }

        ry_start = ry_end;
    }
}

#[allow(clippy::too_many_arguments)]
fn resample_luma_alpha_strips(
    _x_plan: &AxisPlan,
    y_plan: &AxisPlan,
    roi_w: usize,
    roi_h: usize,
    dy0: u32,
    mut fill_h_row: impl FnMut(u32, &mut [u8], &mut [u8]),
    mut emit_row: impl FnMut(usize, &[u8], &[u8]),
) {
    if y_plan.identity {
        let mut l_buf = vec![0u8; roi_w];
        let mut a_buf = vec![0u8; roi_w];
        for ry in 0..roi_h {
            fill_h_row(dy0 + ry as u32, &mut l_buf, &mut a_buf);
            emit_row(ry, &l_buf, &a_buf);
        }
        return;
    }

    let mut l_strip: Vec<u8> = Vec::new();
    let mut a_strip: Vec<u8> = Vec::new();
    let mut l_acc = vec![0u32; roi_w];
    let mut a_acc = vec![0u32; roi_w];
    let mut l_out = vec![0u8; roi_w];
    let mut a_out = vec![0u8; roi_w];
    let mut ry_start = 0usize;

    while ry_start < roi_h {
        let ry_end = (ry_start + STRIP_ROWS).min(roi_h);
        let (sy_min, sy_max) = strip_y_bounds(y_plan, dy0, ry_start, ry_end);
        let sy_count = (sy_max - sy_min + 1) as usize;
        l_strip.resize(sy_count * roi_w, 0);
        a_strip.resize(sy_count * roi_w, 0);

        for sy in sy_min..=sy_max {
            let local_y = (sy - sy_min) as usize;
            fill_h_row(
                sy,
                &mut l_strip[local_y * roi_w..(local_y + 1) * roi_w],
                &mut a_strip[local_y * roi_w..(local_y + 1) * roi_w],
            );
        }

        for ry in ry_start..ry_end {
            let (start_sy, w_off, taps) = y_plan.spans[ry];
            l_acc.fill(WEIGHT_HALF);
            a_acc.fill(WEIGHT_HALF);
            let w_slice = &y_plan.weights[w_off as usize..w_off as usize + usize::from(taps)];
            for (t, &w) in w_slice.iter().enumerate() {
                let w = u32::from(w);
                let row_idx = (start_sy - sy_min) as usize + t;
                let l_src = &l_strip[row_idx * roi_w..(row_idx + 1) * roi_w];
                let a_src = &a_strip[row_idx * roi_w..(row_idx + 1) * roi_w];
                for ((la, &lv), (aa, &av)) in
                    l_acc.iter_mut().zip(l_src).zip(a_acc.iter_mut().zip(a_src))
                {
                    *la += u32::from(lv) * w;
                    *aa += u32::from(av) * w;
                }
            }
            for ((ld, &la), (ad, &aa)) in l_out
                .iter_mut()
                .zip(&l_acc)
                .zip(a_out.iter_mut().zip(&a_acc))
            {
                *ld = (la >> WEIGHT_BITS) as u8;
                *ad = (aa >> WEIGHT_BITS) as u8;
            }
            emit_row(ry, &l_out, &a_out);
        }

        ry_start = ry_end;
    }
}

#[allow(clippy::too_many_arguments)]
fn resample_rgb_strips(
    _x_plan: &AxisPlan,
    y_plan: &AxisPlan,
    roi_w: usize,
    roi_h: usize,
    dy0: u32,
    mut fill_h_row: impl FnMut(u32, &mut [u8]),
    mut emit_row: impl FnMut(usize, &[u8]),
) {
    let row_bytes = roi_w * 3;
    if y_plan.identity {
        let mut row_buf = vec![0u8; row_bytes];
        for ry in 0..roi_h {
            fill_h_row(dy0 + ry as u32, &mut row_buf);
            emit_row(ry, &row_buf);
        }
        return;
    }

    let mut strip_buf: Vec<u8> = Vec::new();
    let mut acc_buf = vec![0u32; row_bytes];
    let mut out_row = vec![0u8; row_bytes];
    let mut ry_start = 0usize;

    while ry_start < roi_h {
        let ry_end = (ry_start + STRIP_ROWS).min(roi_h);
        let (sy_min, sy_max) = strip_y_bounds(y_plan, dy0, ry_start, ry_end);
        let sy_count = (sy_max - sy_min + 1) as usize;
        strip_buf.resize(sy_count * row_bytes, 0);

        for sy in sy_min..=sy_max {
            let local_y = (sy - sy_min) as usize;
            fill_h_row(
                sy,
                &mut strip_buf[local_y * row_bytes..(local_y + 1) * row_bytes],
            );
        }

        for ry in ry_start..ry_end {
            let (start_sy, w_off, taps) = y_plan.spans[ry];
            acc_buf.fill(WEIGHT_HALF);
            let w_slice = &y_plan.weights[w_off as usize..w_off as usize + usize::from(taps)];
            for (t, &w) in w_slice.iter().enumerate() {
                let w = u32::from(w);
                let row_idx = (start_sy - sy_min) as usize + t;
                let src_row = &strip_buf[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (acc, &sv) in acc_buf.iter_mut().zip(src_row) {
                    *acc += u32::from(sv) * w;
                }
            }
            for (dst, &acc) in out_row.iter_mut().zip(&acc_buf) {
                *dst = (acc >> WEIGHT_BITS) as u8;
            }
            emit_row(ry, &out_row);
        }

        ry_start = ry_end;
    }
}

#[allow(clippy::too_many_arguments)]
fn resample_rgba_strips(
    _x_plan: &AxisPlan,
    y_plan: &AxisPlan,
    roi_w: usize,
    roi_h: usize,
    dy0: u32,
    mut fill_h_row: impl FnMut(u32, &mut [u8]),
    mut emit_row: impl FnMut(usize, &[u8]),
) {
    let row_bytes = roi_w * 4;
    if y_plan.identity {
        let mut row_buf = vec![0u8; row_bytes];
        for ry in 0..roi_h {
            fill_h_row(dy0 + ry as u32, &mut row_buf);
            emit_row(ry, &row_buf);
        }
        return;
    }

    let mut strip_buf: Vec<u8> = Vec::new();
    let mut acc_buf = vec![0u32; row_bytes];
    let mut out_row = vec![0u8; row_bytes];
    let mut ry_start = 0usize;

    while ry_start < roi_h {
        let ry_end = (ry_start + STRIP_ROWS).min(roi_h);
        let (sy_min, sy_max) = strip_y_bounds(y_plan, dy0, ry_start, ry_end);
        let sy_count = (sy_max - sy_min + 1) as usize;
        strip_buf.resize(sy_count * row_bytes, 0);

        for sy in sy_min..=sy_max {
            let local_y = (sy - sy_min) as usize;
            fill_h_row(
                sy,
                &mut strip_buf[local_y * row_bytes..(local_y + 1) * row_bytes],
            );
        }

        for ry in ry_start..ry_end {
            let (start_sy, w_off, taps) = y_plan.spans[ry];
            acc_buf.fill(WEIGHT_HALF);
            let w_slice = &y_plan.weights[w_off as usize..w_off as usize + usize::from(taps)];
            for (t, &w) in w_slice.iter().enumerate() {
                let w = u32::from(w);
                let row_idx = (start_sy - sy_min) as usize + t;
                let src_row = &strip_buf[row_idx * row_bytes..(row_idx + 1) * row_bytes];
                for (acc, &sv) in acc_buf.iter_mut().zip(src_row) {
                    *acc += u32::from(sv) * w;
                }
            }
            for (dst, &acc) in out_row.iter_mut().zip(&acc_buf) {
                *dst = (acc >> WEIGHT_BITS) as u8;
            }
            emit_row(ry, &out_row);
        }

        ry_start = ry_end;
    }
}
