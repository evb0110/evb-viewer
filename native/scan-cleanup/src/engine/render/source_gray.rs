//! The scan's own gray tone in output space, for the cuts that read it.

use super::*;

/// Renders `source` into output space with the scan's paper beyond it. The
/// renderer fills output past the scan with white; beside a shaded scan edge
/// a local cut reads that white as paper and inks the shading.
pub(super) fn render_source_gray(
    source: &GrayImage,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> GrayImage {
    if !render_plan.has_dewarp() && render_plan.is_enlarged() {
        let inverse = render_plan
            .affine_inverse()
            .expect("cleanup affine render plan is available");
        return render_affine_gray_bicubic(
            source,
            width,
            height,
            inverse,
            render_plan.region(),
            paper_reference(source),
        );
    }
    if render_plan.has_dewarp() {
        return crate::dewarp::rasterize_inverse_area_with_fill(
            source,
            paper_reference(source),
            width,
            height,
            |point| render_plan.output_to_source(point),
        );
    }
    let paper_shortfall = u16::from(255 - paper_reference(source));
    if paper_shortfall == 0 {
        return render_affine_plane(source, render_plan, width, height);
    }
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    render_affine_gray_in_region_with_paper_fill(
        source,
        width,
        height,
        inverse,
        render_plan.region(),
        paper_shortfall,
    )
}

/// Renders both a white-filled tonal plane (`tonal`) and a paper-filled routing
/// plane (`routing`) through the same unenlarged affine plan in a single pass,
/// sharing coordinate stepping and row indexing across interior pixels.
pub(super) fn render_affine_gray_pair(
    tonal: &GrayImage,
    routing: &GrayImage,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
    routing_paper_reference: Option<u8>,
) -> (GrayImage, GrayImage) {
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    let region = render_plan.region();
    let paper_shortfall =
        u16::from(255 - routing_paper_reference.unwrap_or_else(|| paper_reference(routing)));
    if tonal.width() != routing.width()
        || tonal.height() != routing.height()
        || tonal.stride() != routing.stride()
    {
        let gray = render_affine_gray_in_region(tonal, width, height, inverse, region);
        let source_gray = if paper_shortfall == 0 {
            render_affine_gray_in_region(routing, width, height, inverse, region)
        } else {
            render_affine_gray_in_region_with_paper_fill(
                routing,
                width,
                height,
                inverse,
                region,
                paper_shortfall,
            )
        };
        return (gray, source_gray);
    }
    render_affine_gray_pair_in_region(
        tonal,
        routing,
        width,
        height,
        inverse,
        region,
        paper_shortfall,
    )
}

#[cfg(any(
    all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little"
    ),
    all(
        target_arch = "x86_64",
        target_feature = "sse2",
        target_endian = "little"
    ),
))]
#[inline]
fn proven_interior_4tap_bounds(
    mapped: &[(f64, f64); MAX_SAMPLE_OFFSETS],
    step_x: f64,
    step_y: f64,
    len: usize,
    source_stride: usize,
    source_height: usize,
    data_len: usize,
) -> bool {
    if len == 0 || source_stride < 2 || source_height < 2 {
        return false;
    }
    if source_height.saturating_mul(source_stride) > data_len {
        return false;
    }
    if !step_x.is_finite() || !step_y.is_finite() {
        return false;
    }
    let steps = (len - 1) as f64;
    let drift_x = (len as f64) * (step_x.abs() + 1.0) * 1e-11;
    let drift_y = (len as f64) * (step_y.abs() + 1.0) * 1e-11;
    let max_x_limit = (source_stride - 1) as f64;
    let max_y_limit = (source_height - 1) as f64;
    for &(sx, sy) in &mapped[..4] {
        let ex = sx + step_x * steps;
        let ey = sy + step_y * steps;
        let min_px = sx.min(ex) - 0.5 - drift_x;
        let max_px = sx.max(ex) - 0.5 + drift_x;
        let min_py = sy.min(ey) - 0.5 - drift_y;
        let max_py = sy.max(ey) - 0.5 + drift_y;
        if !(min_px >= 0.0 && max_px < max_x_limit && min_py >= 0.0 && max_py < max_y_limit) {
            return false;
        }
    }
    true
}

#[cfg(all(
    target_arch = "aarch64",
    target_feature = "neon",
    target_endian = "little"
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Every `bases[k] + stride + 1` must be `< data.len()`.
unsafe fn eval_4taps_neon(
    ptr: *const u8,
    stride: usize,
    bases: [usize; 4],
    fx: core::arch::aarch64::float32x4_t,
    fy: core::arch::aarch64::float32x4_t,
    mask_ff: core::arch::aarch64::uint16x4_t,
    half_f32: core::arch::aarch64::float32x4_t,
) -> u8 {
    use core::arch::aarch64::{
        vaddq_f32, vaddvq_u32, vand_u16, vcvtq_f32_u32, vcvtq_u32_f32, vld1_u16, vmovl_u16,
        vmulq_f32, vshr_n_u16, vsubq_f32,
    };
    let t_arr = [
        core::ptr::read_unaligned(ptr.add(bases[0]).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[1]).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[2]).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[3]).cast::<u16>()),
    ];
    let b_arr = [
        core::ptr::read_unaligned(ptr.add(bases[0] + stride).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[1] + stride).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[2] + stride).cast::<u16>()),
        core::ptr::read_unaligned(ptr.add(bases[3] + stride).cast::<u16>()),
    ];
    let t_u16 = vld1_u16(t_arr.as_ptr());
    let b_u16 = vld1_u16(b_arr.as_ptr());
    let v00 = vcvtq_f32_u32(vmovl_u16(vand_u16(t_u16, mask_ff)));
    let v01 = vcvtq_f32_u32(vmovl_u16(vshr_n_u16::<8>(t_u16)));
    let v10 = vcvtq_f32_u32(vmovl_u16(vand_u16(b_u16, mask_ff)));
    let v11 = vcvtq_f32_u32(vmovl_u16(vshr_n_u16::<8>(b_u16)));
    let top = vaddq_f32(v00, vmulq_f32(vsubq_f32(v01, v00), fx));
    let bot = vaddq_f32(v10, vmulq_f32(vsubq_f32(v11, v10), fx));
    let val = vaddq_f32(vaddq_f32(top, vmulq_f32(vsubq_f32(bot, top), fy)), half_f32);
    (vaddvq_u32(vcvtq_u32_f32(val)) >> 2) as u8
}

#[cfg(all(
    target_arch = "x86_64",
    target_feature = "sse2",
    target_endian = "little"
))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Every `bases[k] + stride + 1` must be `< data.len()`.
unsafe fn eval_4taps_sse2(
    ptr: *const u8,
    stride: usize,
    bases: [usize; 4],
    fx: core::arch::x86_64::__m128,
    fy: core::arch::x86_64::__m128,
    zero: core::arch::x86_64::__m128i,
    mask_ff: core::arch::x86_64::__m128i,
    half_f32: core::arch::x86_64::__m128,
) -> u8 {
    use core::arch::x86_64::{
        _mm_add_epi32, _mm_add_ps, _mm_and_si128, _mm_cvtepi32_ps, _mm_cvtsi128_si32,
        _mm_cvtsi64_si128, _mm_cvttps_epi32, _mm_mul_ps, _mm_shuffle_epi32, _mm_srli_epi16,
        _mm_sub_ps, _mm_unpacklo_epi16,
    };
    let t_u64 = u64::from(core::ptr::read_unaligned(ptr.add(bases[0]).cast::<u16>()))
        | (u64::from(core::ptr::read_unaligned(ptr.add(bases[1]).cast::<u16>())) << 16)
        | (u64::from(core::ptr::read_unaligned(ptr.add(bases[2]).cast::<u16>())) << 32)
        | (u64::from(core::ptr::read_unaligned(ptr.add(bases[3]).cast::<u16>())) << 48);
    let b_u64 = u64::from(core::ptr::read_unaligned(
        ptr.add(bases[0] + stride).cast::<u16>(),
    )) | (u64::from(core::ptr::read_unaligned(
        ptr.add(bases[1] + stride).cast::<u16>(),
    )) << 16)
        | (u64::from(core::ptr::read_unaligned(
            ptr.add(bases[2] + stride).cast::<u16>(),
        )) << 32)
        | (u64::from(core::ptr::read_unaligned(
            ptr.add(bases[3] + stride).cast::<u16>(),
        )) << 48);
    let t_vec = _mm_cvtsi64_si128(t_u64 as i64);
    let b_vec = _mm_cvtsi64_si128(b_u64 as i64);
    let v00 = _mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_and_si128(t_vec, mask_ff), zero));
    let v01 = _mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_srli_epi16::<8>(t_vec), zero));
    let v10 = _mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_and_si128(b_vec, mask_ff), zero));
    let v11 = _mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_srli_epi16::<8>(b_vec), zero));
    let top = _mm_add_ps(v00, _mm_mul_ps(_mm_sub_ps(v01, v00), fx));
    let bot = _mm_add_ps(v10, _mm_mul_ps(_mm_sub_ps(v11, v10), fx));
    let val = _mm_add_ps(
        _mm_add_ps(top, _mm_mul_ps(_mm_sub_ps(bot, top), fy)),
        half_f32,
    );
    let u = _mm_cvttps_epi32(val);
    let s1 = _mm_add_epi32(u, _mm_shuffle_epi32::<0b01_00_11_10>(u));
    let s2 = _mm_add_epi32(s1, _mm_shuffle_epi32::<0b10_11_00_01>(s1));
    ((_mm_cvtsi128_si32(s2) as u32) >> 2) as u8
}

#[inline(always)]
fn sample_tap_bilinear_safe(data: &[u8], stride: usize, base: usize, fx: f32, fy: f32) -> u32 {
    let v00 = data[base];
    let v01 = data[base + 1];
    let v10 = data[base + stride];
    let v11 = data[base + stride + 1];
    if ((v00 ^ v01) | (v00 ^ v10) | (v00 ^ v11)) == 0 {
        return u32::from(v00);
    }
    let t0 = f32::from(v00);
    let b0 = f32::from(v10);
    let top = t0 + (f32::from(v01) - t0) * fx;
    let bot = b0 + (f32::from(v11) - b0) * fx;
    (top + (bot - top) * fy + 0.5) as u32
}

#[allow(clippy::too_many_arguments)]
fn render_interior_1tap_pair(
    out_a: &mut [u8],
    out_b: &mut [u8],
    data_a: &[u8],
    data_b: &[u8],
    source_stride: usize,
    mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS],
    step_x: f64,
    step_y: f64,
) {
    let (mut sx, mut sy) = mapped[0];
    if step_y == 0.0 && !out_a.is_empty() {
        let position_y = sy - 0.5;
        let line = position_y as usize;
        let fraction_y = (position_y - line as f64) as f32;
        let off0 = line * source_stride;
        let off1 = off0 + source_stride;
        let a0 = &data_a[off0..off0 + source_stride];
        let a1 = &data_a[off1..off1 + source_stride];
        let b0 = &data_b[off0..off0 + source_stride];
        let b1 = &data_b[off1..off1 + source_stride];
        for (target_a, target_b) in out_a.iter_mut().zip(out_b.iter_mut()) {
            let position_x = sx - 0.5;
            let column = position_x as usize;
            let a00 = a0[column];
            let a01 = a0[column + 1];
            let a10 = a1[column];
            let a11 = a1[column + 1];
            let b00 = b0[column];
            let b01 = b0[column + 1];
            let b10 = b1[column];
            let b11 = b1[column + 1];
            let a_uniform = ((a00 ^ a01) | (a00 ^ a10) | (a00 ^ a11)) == 0;
            let b_uniform = ((b00 ^ b01) | (b00 ^ b10) | (b00 ^ b11)) == 0;
            if a_uniform && b_uniform {
                *target_a = a00;
                *target_b = b00;
            } else {
                let fraction_x = (position_x - column as f64) as f32;
                *target_a = if a_uniform {
                    a00
                } else {
                    let at0 = f32::from(a00);
                    let ab0 = f32::from(a10);
                    let top_a = at0 + (f32::from(a01) - at0) * fraction_x;
                    let bot_a = ab0 + (f32::from(a11) - ab0) * fraction_x;
                    (top_a + (bot_a - top_a) * fraction_y + 0.5) as u8
                };
                *target_b = if b_uniform {
                    b00
                } else {
                    let bt0 = f32::from(b00);
                    let bb0 = f32::from(b10);
                    let top_b = bt0 + (f32::from(b01) - bt0) * fraction_x;
                    let bot_b = bb0 + (f32::from(b11) - bb0) * fraction_x;
                    (top_b + (bot_b - top_b) * fraction_y + 0.5) as u8
                };
            }
            sx += step_x;
        }
        mapped[0] = (sx, sy);
        return;
    }
    let mut cached_line = usize::MAX;
    let mut a0: &[u8] = &[];
    let mut a1: &[u8] = &[];
    let mut b0: &[u8] = &[];
    let mut b1: &[u8] = &[];
    for (target_a, target_b) in out_a.iter_mut().zip(out_b.iter_mut()) {
        let position_x = sx - 0.5;
        let position_y = sy - 0.5;
        let column = position_x as usize;
        let line = position_y as usize;
        if line != cached_line {
            cached_line = line;
            let off0 = line * source_stride;
            let off1 = off0 + source_stride;
            a0 = &data_a[off0..off0 + source_stride];
            a1 = &data_a[off1..off1 + source_stride];
            b0 = &data_b[off0..off0 + source_stride];
            b1 = &data_b[off1..off1 + source_stride];
        }
        let a00 = a0[column];
        let a01 = a0[column + 1];
        let a10 = a1[column];
        let a11 = a1[column + 1];
        let b00 = b0[column];
        let b01 = b0[column + 1];
        let b10 = b1[column];
        let b11 = b1[column + 1];
        let a_uniform = ((a00 ^ a01) | (a00 ^ a10) | (a00 ^ a11)) == 0;
        let b_uniform = ((b00 ^ b01) | (b00 ^ b10) | (b00 ^ b11)) == 0;
        if a_uniform && b_uniform {
            *target_a = a00;
            *target_b = b00;
        } else {
            let fraction_x = (position_x - column as f64) as f32;
            let fraction_y = (position_y - line as f64) as f32;
            *target_a = if a_uniform {
                a00
            } else {
                let at0 = f32::from(a00);
                let ab0 = f32::from(a10);
                let top_a = at0 + (f32::from(a01) - at0) * fraction_x;
                let bot_a = ab0 + (f32::from(a11) - ab0) * fraction_x;
                (top_a + (bot_a - top_a) * fraction_y + 0.5) as u8
            };
            *target_b = if b_uniform {
                b00
            } else {
                let bt0 = f32::from(b00);
                let bb0 = f32::from(b10);
                let top_b = bt0 + (f32::from(b01) - bt0) * fraction_x;
                let bot_b = bb0 + (f32::from(b11) - bb0) * fraction_x;
                (top_b + (bot_b - top_b) * fraction_y + 0.5) as u8
            };
        }
        sx += step_x;
        sy += step_y;
    }
    mapped[0] = (sx, sy);
}

#[allow(clippy::too_many_arguments)]
fn render_interior_4tap_pair(
    out_a: &mut [u8],
    out_b: &mut [u8],
    data_a: &[u8],
    data_b: &[u8],
    source_stride: usize,
    source_height: usize,
    mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS],
    step_x: f64,
    step_y: f64,
) {
    let n = out_a.len().min(out_b.len());
    if n == 0 {
        return;
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little"
    ))]
    if proven_interior_4tap_bounds(
        mapped,
        step_x,
        step_y,
        n,
        source_stride,
        source_height,
        data_a.len().min(data_b.len()),
    ) {
        use core::arch::aarch64::{
            vaddq_f64, vcombine_f32, vcvt_f32_f64, vcvtq_f64_u64, vcvtq_u64_f64, vdup_n_u16,
            vdupq_n_f32, vdupq_n_f64, vgetq_lane_f64, vgetq_lane_u64, vld1q_f64, vsubq_f64,
        };
        let pa = data_a.as_ptr();
        let pb = data_b.as_ptr();
        // SAFETY: `proven_interior_4tap_bounds` verified every tap's
        // `line * source_stride + col + source_stride + 1 < data_a.len().min(data_b.len())`.
        unsafe {
            let half = vdupq_n_f64(0.5);
            let step_xv = vdupq_n_f64(step_x);
            let step_yv = vdupq_n_f64(step_y);
            let mask_ff = vdup_n_u16(0x00ff);
            let half_f32 = vdupq_n_f32(0.5);
            let mut sx01 = vld1q_f64([mapped[0].0, mapped[1].0].as_ptr());
            let mut sx23 = vld1q_f64([mapped[2].0, mapped[3].0].as_ptr());
            let mut sy01 = vld1q_f64([mapped[0].1, mapped[1].1].as_ptr());
            let mut sy23 = vld1q_f64([mapped[2].1, mapped[3].1].as_ptr());
            for (target_a, target_b) in out_a[..n].iter_mut().zip(&mut out_b[..n]) {
                let px01 = vsubq_f64(sx01, half);
                let px23 = vsubq_f64(sx23, half);
                let py01 = vsubq_f64(sy01, half);
                let py23 = vsubq_f64(sy23, half);
                let c01 = vcvtq_u64_f64(px01);
                let c23 = vcvtq_u64_f64(px23);
                let l01 = vcvtq_u64_f64(py01);
                let l23 = vcvtq_u64_f64(py23);
                let fx = vcombine_f32(
                    vcvt_f32_f64(vsubq_f64(px01, vcvtq_f64_u64(c01))),
                    vcvt_f32_f64(vsubq_f64(px23, vcvtq_f64_u64(c23))),
                );
                let fy = vcombine_f32(
                    vcvt_f32_f64(vsubq_f64(py01, vcvtq_f64_u64(l01))),
                    vcvt_f32_f64(vsubq_f64(py23, vcvtq_f64_u64(l23))),
                );
                let b0 = (vgetq_lane_u64::<0>(l01) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<0>(c01) as usize);
                let b1 = (vgetq_lane_u64::<1>(l01) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<1>(c01) as usize);
                let b2 = (vgetq_lane_u64::<0>(l23) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<0>(c23) as usize);
                let b3 = (vgetq_lane_u64::<1>(l23) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<1>(c23) as usize);
                let bases = [b0, b1, b2, b3];
                *target_a = eval_4taps_neon(pa, source_stride, bases, fx, fy, mask_ff, half_f32);
                *target_b = eval_4taps_neon(pb, source_stride, bases, fx, fy, mask_ff, half_f32);
                sx01 = vaddq_f64(sx01, step_xv);
                sx23 = vaddq_f64(sx23, step_xv);
                sy01 = vaddq_f64(sy01, step_yv);
                sy23 = vaddq_f64(sy23, step_yv);
            }
            mapped[0] = (vgetq_lane_f64::<0>(sx01), vgetq_lane_f64::<0>(sy01));
            mapped[1] = (vgetq_lane_f64::<1>(sx01), vgetq_lane_f64::<1>(sy01));
            mapped[2] = (vgetq_lane_f64::<0>(sx23), vgetq_lane_f64::<0>(sy23));
            mapped[3] = (vgetq_lane_f64::<1>(sx23), vgetq_lane_f64::<1>(sy23));
        }
        return;
    }
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "sse2",
        target_endian = "little"
    ))]
    if proven_interior_4tap_bounds(
        mapped,
        step_x,
        step_y,
        n,
        source_stride,
        source_height,
        data_a.len().min(data_b.len()),
    ) {
        use core::arch::x86_64::{_mm_set1_epi16, _mm_set1_ps, _mm_setr_ps, _mm_setzero_si128};
        let pa = data_a.as_ptr();
        let pb = data_b.as_ptr();
        let (mut sx0, mut sy0) = mapped[0];
        let (mut sx1, mut sy1) = mapped[1];
        let (mut sx2, mut sy2) = mapped[2];
        let (mut sx3, mut sy3) = mapped[3];
        // SAFETY: `proven_interior_4tap_bounds` verified every tap's bounds.
        unsafe {
            let zero = _mm_setzero_si128();
            let mask_ff = _mm_set1_epi16(0x00ff);
            let half_f32 = _mm_set1_ps(0.5);
            for (target_a, target_b) in out_a[..n].iter_mut().zip(&mut out_b[..n]) {
                let px0 = sx0 - 0.5;
                let py0 = sy0 - 0.5;
                let px1 = sx1 - 0.5;
                let py1 = sy1 - 0.5;
                let px2 = sx2 - 0.5;
                let py2 = sy2 - 0.5;
                let px3 = sx3 - 0.5;
                let py3 = sy3 - 0.5;
                let c0 = px0 as usize;
                let l0 = py0 as usize;
                let c1 = px1 as usize;
                let l1 = py1 as usize;
                let c2 = px2 as usize;
                let l2 = py2 as usize;
                let c3 = px3 as usize;
                let l3 = py3 as usize;
                let fx = _mm_setr_ps(
                    (px0 - c0 as f64) as f32,
                    (px1 - c1 as f64) as f32,
                    (px2 - c2 as f64) as f32,
                    (px3 - c3 as f64) as f32,
                );
                let fy = _mm_setr_ps(
                    (py0 - l0 as f64) as f32,
                    (py1 - l1 as f64) as f32,
                    (py2 - l2 as f64) as f32,
                    (py3 - l3 as f64) as f32,
                );
                let b0 = l0.wrapping_mul(source_stride).wrapping_add(c0);
                let b1 = l1.wrapping_mul(source_stride).wrapping_add(c1);
                let b2 = l2.wrapping_mul(source_stride).wrapping_add(c2);
                let b3 = l3.wrapping_mul(source_stride).wrapping_add(c3);
                let bases = [b0, b1, b2, b3];
                *target_a =
                    eval_4taps_sse2(pa, source_stride, bases, fx, fy, zero, mask_ff, half_f32);
                *target_b =
                    eval_4taps_sse2(pb, source_stride, bases, fx, fy, zero, mask_ff, half_f32);
                sx0 += step_x;
                sy0 += step_y;
                sx1 += step_x;
                sy1 += step_y;
                sx2 += step_x;
                sy2 += step_y;
                sx3 += step_x;
                sy3 += step_y;
            }
        }
        mapped[0] = (sx0, sy0);
        mapped[1] = (sx1, sy1);
        mapped[2] = (sx2, sy2);
        mapped[3] = (sx3, sy3);
        return;
    }
    let _ = source_height;
    let (mut sx0, mut sy0) = mapped[0];
    let (mut sx1, mut sy1) = mapped[1];
    let (mut sx2, mut sy2) = mapped[2];
    let (mut sx3, mut sy3) = mapped[3];
    for (target_a, target_b) in out_a[..n].iter_mut().zip(&mut out_b[..n]) {
        let px0 = sx0 - 0.5;
        let py0 = sy0 - 0.5;
        let px1 = sx1 - 0.5;
        let py1 = sy1 - 0.5;
        let px2 = sx2 - 0.5;
        let py2 = sy2 - 0.5;
        let px3 = sx3 - 0.5;
        let py3 = sy3 - 0.5;
        let c0 = px0 as usize;
        let l0 = py0 as usize;
        let c1 = px1 as usize;
        let l1 = py1 as usize;
        let c2 = px2 as usize;
        let l2 = py2 as usize;
        let c3 = px3 as usize;
        let l3 = py3 as usize;
        let fx0 = (px0 - c0 as f64) as f32;
        let fy0 = (py0 - l0 as f64) as f32;
        let fx1 = (px1 - c1 as f64) as f32;
        let fy1 = (py1 - l1 as f64) as f32;
        let fx2 = (px2 - c2 as f64) as f32;
        let fy2 = (py2 - l2 as f64) as f32;
        let fx3 = (px3 - c3 as f64) as f32;
        let fy3 = (py3 - l3 as f64) as f32;
        let b0 = l0 * source_stride + c0;
        let b1 = l1 * source_stride + c1;
        let b2 = l2 * source_stride + c2;
        let b3 = l3 * source_stride + c3;
        let sa = sample_tap_bilinear_safe(data_a, source_stride, b0, fx0, fy0)
            + sample_tap_bilinear_safe(data_a, source_stride, b1, fx1, fy1)
            + sample_tap_bilinear_safe(data_a, source_stride, b2, fx2, fy2)
            + sample_tap_bilinear_safe(data_a, source_stride, b3, fx3, fy3);
        let sb = sample_tap_bilinear_safe(data_b, source_stride, b0, fx0, fy0)
            + sample_tap_bilinear_safe(data_b, source_stride, b1, fx1, fy1)
            + sample_tap_bilinear_safe(data_b, source_stride, b2, fx2, fy2)
            + sample_tap_bilinear_safe(data_b, source_stride, b3, fx3, fy3);
        *target_a = (sa >> 2) as u8;
        *target_b = (sb >> 2) as u8;
        sx0 += step_x;
        sy0 += step_y;
        sx1 += step_x;
        sy1 += step_y;
        sx2 += step_x;
        sy2 += step_y;
        sx3 += step_x;
        sy3 += step_y;
    }
    mapped[0] = (sx0, sy0);
    mapped[1] = (sx1, sy1);
    mapped[2] = (sx2, sy2);
    mapped[3] = (sx3, sy3);
}

#[allow(clippy::too_many_arguments)]
fn render_interior_1tap_single(
    out: &mut [u8],
    source_data: &[u8],
    source_stride: usize,
    mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS],
    step_x: f64,
    step_y: f64,
) {
    let (mut sx, mut sy) = mapped[0];
    if step_y == 0.0 && !out.is_empty() {
        let position_y = sy - 0.5;
        let line = position_y as usize;
        let fraction_y = (position_y - line as f64) as f32;
        let off0 = line * source_stride;
        let off1 = off0 + source_stride;
        let s0 = &source_data[off0..off0 + source_stride];
        let s1 = &source_data[off1..off1 + source_stride];
        for target in out {
            let position_x = sx - 0.5;
            let column = position_x as usize;
            let v00 = s0[column];
            let v01 = s0[column + 1];
            let v10 = s1[column];
            let v11 = s1[column + 1];
            *target = if ((v00 ^ v01) | (v00 ^ v10) | (v00 ^ v11)) == 0 {
                v00
            } else {
                let fraction_x = (position_x - column as f64) as f32;
                let top0 = f32::from(v00);
                let bot0 = f32::from(v10);
                let top_value = top0 + (f32::from(v01) - top0) * fraction_x;
                let bottom_value = bot0 + (f32::from(v11) - bot0) * fraction_x;
                (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u8
            };
            sx += step_x;
        }
        mapped[0] = (sx, sy);
        return;
    }
    let mut cached_line = usize::MAX;
    let mut s0: &[u8] = &[];
    let mut s1: &[u8] = &[];
    for target in out {
        let position_x = sx - 0.5;
        let position_y = sy - 0.5;
        let column = position_x as usize;
        let line = position_y as usize;
        if line != cached_line {
            cached_line = line;
            let off0 = line * source_stride;
            let off1 = off0 + source_stride;
            s0 = &source_data[off0..off0 + source_stride];
            s1 = &source_data[off1..off1 + source_stride];
        }
        let v00 = s0[column];
        let v01 = s0[column + 1];
        let v10 = s1[column];
        let v11 = s1[column + 1];
        *target = if ((v00 ^ v01) | (v00 ^ v10) | (v00 ^ v11)) == 0 {
            v00
        } else {
            let fraction_x = (position_x - column as f64) as f32;
            let fraction_y = (position_y - line as f64) as f32;
            let top0 = f32::from(v00);
            let bot0 = f32::from(v10);
            let top_value = top0 + (f32::from(v01) - top0) * fraction_x;
            let bottom_value = bot0 + (f32::from(v11) - bot0) * fraction_x;
            (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u8
        };
        sx += step_x;
        sy += step_y;
    }
    mapped[0] = (sx, sy);
}

#[allow(clippy::too_many_arguments)]
fn render_interior_4tap_single(
    out: &mut [u8],
    source_data: &[u8],
    source_stride: usize,
    source_height: usize,
    mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS],
    step_x: f64,
    step_y: f64,
) {
    let n = out.len();
    if n == 0 {
        return;
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little"
    ))]
    if proven_interior_4tap_bounds(
        mapped,
        step_x,
        step_y,
        n,
        source_stride,
        source_height,
        source_data.len(),
    ) {
        use core::arch::aarch64::{
            vaddq_f64, vcombine_f32, vcvt_f32_f64, vcvtq_f64_u64, vcvtq_u64_f64, vdup_n_u16,
            vdupq_n_f32, vdupq_n_f64, vgetq_lane_f64, vgetq_lane_u64, vld1q_f64, vsubq_f64,
        };
        let ptr = source_data.as_ptr();
        // SAFETY: `proven_interior_4tap_bounds` verified every tap's bounds.
        unsafe {
            let half = vdupq_n_f64(0.5);
            let step_xv = vdupq_n_f64(step_x);
            let step_yv = vdupq_n_f64(step_y);
            let mask_ff = vdup_n_u16(0x00ff);
            let half_f32 = vdupq_n_f32(0.5);
            let mut sx01 = vld1q_f64([mapped[0].0, mapped[1].0].as_ptr());
            let mut sx23 = vld1q_f64([mapped[2].0, mapped[3].0].as_ptr());
            let mut sy01 = vld1q_f64([mapped[0].1, mapped[1].1].as_ptr());
            let mut sy23 = vld1q_f64([mapped[2].1, mapped[3].1].as_ptr());
            for target in out {
                let px01 = vsubq_f64(sx01, half);
                let px23 = vsubq_f64(sx23, half);
                let py01 = vsubq_f64(sy01, half);
                let py23 = vsubq_f64(sy23, half);
                let c01 = vcvtq_u64_f64(px01);
                let c23 = vcvtq_u64_f64(px23);
                let l01 = vcvtq_u64_f64(py01);
                let l23 = vcvtq_u64_f64(py23);
                let fx = vcombine_f32(
                    vcvt_f32_f64(vsubq_f64(px01, vcvtq_f64_u64(c01))),
                    vcvt_f32_f64(vsubq_f64(px23, vcvtq_f64_u64(c23))),
                );
                let fy = vcombine_f32(
                    vcvt_f32_f64(vsubq_f64(py01, vcvtq_f64_u64(l01))),
                    vcvt_f32_f64(vsubq_f64(py23, vcvtq_f64_u64(l23))),
                );
                let b0 = (vgetq_lane_u64::<0>(l01) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<0>(c01) as usize);
                let b1 = (vgetq_lane_u64::<1>(l01) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<1>(c01) as usize);
                let b2 = (vgetq_lane_u64::<0>(l23) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<0>(c23) as usize);
                let b3 = (vgetq_lane_u64::<1>(l23) as usize)
                    .wrapping_mul(source_stride)
                    .wrapping_add(vgetq_lane_u64::<1>(c23) as usize);
                *target = eval_4taps_neon(
                    ptr,
                    source_stride,
                    [b0, b1, b2, b3],
                    fx,
                    fy,
                    mask_ff,
                    half_f32,
                );
                sx01 = vaddq_f64(sx01, step_xv);
                sx23 = vaddq_f64(sx23, step_xv);
                sy01 = vaddq_f64(sy01, step_yv);
                sy23 = vaddq_f64(sy23, step_yv);
            }
            mapped[0] = (vgetq_lane_f64::<0>(sx01), vgetq_lane_f64::<0>(sy01));
            mapped[1] = (vgetq_lane_f64::<1>(sx01), vgetq_lane_f64::<1>(sy01));
            mapped[2] = (vgetq_lane_f64::<0>(sx23), vgetq_lane_f64::<0>(sy23));
            mapped[3] = (vgetq_lane_f64::<1>(sx23), vgetq_lane_f64::<1>(sy23));
        }
        return;
    }
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "sse2",
        target_endian = "little"
    ))]
    if proven_interior_4tap_bounds(
        mapped,
        step_x,
        step_y,
        n,
        source_stride,
        source_height,
        source_data.len(),
    ) {
        use core::arch::x86_64::{_mm_set1_epi16, _mm_set1_ps, _mm_setr_ps, _mm_setzero_si128};
        let ptr = source_data.as_ptr();
        let (mut sx0, mut sy0) = mapped[0];
        let (mut sx1, mut sy1) = mapped[1];
        let (mut sx2, mut sy2) = mapped[2];
        let (mut sx3, mut sy3) = mapped[3];
        // SAFETY: `proven_interior_4tap_bounds` verified every tap's bounds.
        unsafe {
            let zero = _mm_setzero_si128();
            let mask_ff = _mm_set1_epi16(0x00ff);
            let half_f32 = _mm_set1_ps(0.5);
            for target in out {
                let px0 = sx0 - 0.5;
                let py0 = sy0 - 0.5;
                let px1 = sx1 - 0.5;
                let py1 = sy1 - 0.5;
                let px2 = sx2 - 0.5;
                let py2 = sy2 - 0.5;
                let px3 = sx3 - 0.5;
                let py3 = sy3 - 0.5;
                let c0 = px0 as usize;
                let l0 = py0 as usize;
                let c1 = px1 as usize;
                let l1 = py1 as usize;
                let c2 = px2 as usize;
                let l2 = py2 as usize;
                let c3 = px3 as usize;
                let l3 = py3 as usize;
                let fx = _mm_setr_ps(
                    (px0 - c0 as f64) as f32,
                    (px1 - c1 as f64) as f32,
                    (px2 - c2 as f64) as f32,
                    (px3 - c3 as f64) as f32,
                );
                let fy = _mm_setr_ps(
                    (py0 - l0 as f64) as f32,
                    (py1 - l1 as f64) as f32,
                    (py2 - l2 as f64) as f32,
                    (py3 - l3 as f64) as f32,
                );
                let b0 = l0.wrapping_mul(source_stride).wrapping_add(c0);
                let b1 = l1.wrapping_mul(source_stride).wrapping_add(c1);
                let b2 = l2.wrapping_mul(source_stride).wrapping_add(c2);
                let b3 = l3.wrapping_mul(source_stride).wrapping_add(c3);
                *target = eval_4taps_sse2(
                    ptr,
                    source_stride,
                    [b0, b1, b2, b3],
                    fx,
                    fy,
                    zero,
                    mask_ff,
                    half_f32,
                );
                sx0 += step_x;
                sy0 += step_y;
                sx1 += step_x;
                sy1 += step_y;
                sx2 += step_x;
                sy2 += step_y;
                sx3 += step_x;
                sy3 += step_y;
            }
        }
        mapped[0] = (sx0, sy0);
        mapped[1] = (sx1, sy1);
        mapped[2] = (sx2, sy2);
        mapped[3] = (sx3, sy3);
        return;
    }
    let _ = source_height;
    let (mut sx0, mut sy0) = mapped[0];
    let (mut sx1, mut sy1) = mapped[1];
    let (mut sx2, mut sy2) = mapped[2];
    let (mut sx3, mut sy3) = mapped[3];
    for target in out {
        let px0 = sx0 - 0.5;
        let py0 = sy0 - 0.5;
        let px1 = sx1 - 0.5;
        let py1 = sy1 - 0.5;
        let px2 = sx2 - 0.5;
        let py2 = sy2 - 0.5;
        let px3 = sx3 - 0.5;
        let py3 = sy3 - 0.5;
        let c0 = px0 as usize;
        let l0 = py0 as usize;
        let c1 = px1 as usize;
        let l1 = py1 as usize;
        let c2 = px2 as usize;
        let l2 = py2 as usize;
        let c3 = px3 as usize;
        let l3 = py3 as usize;
        let s = sample_tap_bilinear_safe(
            source_data,
            source_stride,
            l0 * source_stride + c0,
            (px0 - c0 as f64) as f32,
            (py0 - l0 as f64) as f32,
        ) + sample_tap_bilinear_safe(
            source_data,
            source_stride,
            l1 * source_stride + c1,
            (px1 - c1 as f64) as f32,
            (py1 - l1 as f64) as f32,
        ) + sample_tap_bilinear_safe(
            source_data,
            source_stride,
            l2 * source_stride + c2,
            (px2 - c2 as f64) as f32,
            (py2 - l2 as f64) as f32,
        ) + sample_tap_bilinear_safe(
            source_data,
            source_stride,
            l3 * source_stride + c3,
            (px3 - c3 as f64) as f32,
            (py3 - l3 as f64) as f32,
        );
        *target = (s >> 2) as u8;
        sx0 += step_x;
        sy0 += step_y;
        sx1 += step_x;
        sy1 += step_y;
        sx2 += step_x;
        sy2 += step_y;
        sx3 += step_x;
        sy3 += step_y;
    }
    mapped[0] = (sx0, sy0);
    mapped[1] = (sx1, sy1);
    mapped[2] = (sx2, sy2);
    mapped[3] = (sx3, sy3);
}

fn render_affine_gray_pair_in_region(
    source_a: &GrayImage,
    source_b: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
    b_paper_shortfall: u16,
) -> (GrayImage, GrayImage) {
    let b_outside_fill = (255 - b_paper_shortfall) as u8;
    let mut out_a = GrayImage::new(width, height, 255);
    let mut out_b = GrayImage::new(width, height, b_outside_fill);
    if width == 0 || height == 0 {
        return (out_a, out_b);
    }
    let source_width = source_a.width() as isize;
    let source_height = source_a.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return (out_a, out_b);
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        let dst_start = (left - translate_x).clamp(0, width as isize) as usize;
        let dst_end = (right - translate_x).clamp(dst_start as isize, width as isize) as usize;
        if dst_start < dst_end {
            let src_start = (dst_start as isize + translate_x) as usize;
            let len = dst_end - dst_start;
            out_a
                .data_mut()
                .par_chunks_mut(width)
                .zip(out_b.data_mut().par_chunks_mut(width))
                .enumerate()
                .for_each(|(y, (row_a, row_b))| {
                    let source_y = y as isize + translate_y;
                    if source_y < top || source_y >= bottom {
                        return;
                    }
                    let sy = source_y as usize;
                    row_a[dst_start..dst_end]
                        .copy_from_slice(&source_a.row(sy)[src_start..src_start + len]);
                    row_b[dst_start..dst_end]
                        .copy_from_slice(&source_b.row(sy)[src_start..src_start + len]);
                });
        }
        return (out_a, out_b);
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let data_a = source_a.data();
    let data_b = source_b.data();
    let source_stride = source_a.stride();
    out_a
        .data_mut()
        .par_chunks_mut(width)
        .zip(out_b.data_mut().par_chunks_mut(width))
        .enumerate()
        .for_each(|(y, (row_a, row_b))| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            let render_border =
                |slice_a: &mut [u8],
                 slice_b: &mut [u8],
                 mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS]| {
                    for (target_a, target_b) in slice_a.iter_mut().zip(slice_b.iter_mut()) {
                        let mut sum_a = 0u32;
                        let mut sum_b = 0u32;
                        let mut outside_sum = 0u32;
                        for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                            sum_a += u32::from(sample_bilinear_white_in_region(
                                source_a, *sample_x, *sample_y, left, right, top, bottom,
                            ));
                            if b_paper_shortfall == 0 {
                                sum_b += u32::from(sample_bilinear_white_in_region(
                                    source_b, *sample_x, *sample_y, left, right, top, bottom,
                                ));
                            } else {
                                let (gray_tap, outside_tap) =
                                    sample_bilinear_white_and_outside_in_region(
                                        source_b, *sample_x, *sample_y, left, right, top, bottom,
                                    );
                                sum_b += u32::from(gray_tap);
                                outside_sum += u32::from(outside_tap);
                            }
                            *sample_x += step_x;
                            *sample_y += step_y;
                        }
                        *target_a = (sum_a / taps as u32) as u8;
                        let gray_b = (sum_b / taps as u32) as u8;
                        *target_b = if b_paper_shortfall == 0 || outside_sum == 0 {
                            gray_b
                        } else {
                            let outside = (outside_sum / taps as u32) as u8;
                            gray_b.saturating_sub(
                                ((u16::from(outside) * b_paper_shortfall + 127) / 255) as u8,
                            )
                        };
                    }
                };
            render_border(
                &mut row_a[..interior_start],
                &mut row_b[..interior_start],
                &mut mapped,
            );
            if taps == 1 {
                render_interior_1tap_pair(
                    &mut row_a[interior_start..interior_end],
                    &mut row_b[interior_start..interior_end],
                    data_a,
                    data_b,
                    source_stride,
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else if taps == 4 {
                render_interior_4tap_pair(
                    &mut row_a[interior_start..interior_end],
                    &mut row_b[interior_start..interior_end],
                    data_a,
                    data_b,
                    source_stride,
                    source_a.height(),
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else {
                for (target_a, target_b) in row_a[interior_start..interior_end]
                    .iter_mut()
                    .zip(&mut row_b[interior_start..interior_end])
                {
                    let mut sum_a = 0u32;
                    let mut sum_b = 0u32;
                    for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column;
                        let top_a = f32::from(data_a[base])
                            + (f32::from(data_a[base + 1]) - f32::from(data_a[base])) * fraction_x;
                        let bot_a = f32::from(data_a[base + source_stride])
                            + (f32::from(data_a[base + source_stride + 1])
                                - f32::from(data_a[base + source_stride]))
                                * fraction_x;
                        sum_a += (top_a + (bot_a - top_a) * fraction_y + 0.5) as u32;

                        let top_b = f32::from(data_b[base])
                            + (f32::from(data_b[base + 1]) - f32::from(data_b[base])) * fraction_x;
                        let bot_b = f32::from(data_b[base + source_stride])
                            + (f32::from(data_b[base + source_stride + 1])
                                - f32::from(data_b[base + source_stride]))
                                * fraction_x;
                        sum_b += (top_b + (bot_b - top_b) * fraction_y + 0.5) as u32;

                        *sample_x += step_x;
                        *sample_y += step_y;
                    }
                    *target_a = (sum_a / taps as u32) as u8;
                    *target_b = (sum_b / taps as u32) as u8;
                }
            }
            render_border(
                &mut row_a[interior_end..],
                &mut row_b[interior_end..],
                &mut mapped,
            );
        });
    (out_a, out_b)
}

/// One gray plane through the plan's affine form: the leaf's own grid by area
/// sampling, an enlarged lattice by the bicubic sampler.
pub(super) fn render_affine_plane(
    image: &GrayImage,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> GrayImage {
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    if render_plan.is_enlarged() {
        render_affine_gray_bicubic(image, width, height, inverse, render_plan.region(), 255)
    } else {
        render_affine_gray_in_region(image, width, height, inverse, render_plan.region())
    }
}

/// Renders the colour plane clipped to the leaf's region. Enlarged bilevel
/// output publishes no colour, so it returns `None`.
pub(super) fn render_rgb(
    image: Option<&RgbImage>,
    render_plan: &ComposedRenderPlan,
    width: usize,
    height: usize,
) -> Option<RgbImage> {
    let image = image.filter(|_| !render_plan.is_enlarged())?;
    let inverse = render_plan
        .affine_inverse()
        .expect("cleanup affine render plan is available");
    Some(render_affine_rgb_in_region(
        image,
        width,
        height,
        inverse,
        render_plan.region(),
    ))
}

pub(in crate::engine::render) fn render_affine_gray(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
) -> GrayImage {
    render_affine_gray_in_region(
        source,
        width,
        height,
        inverse,
        Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
    )
}

pub(in crate::engine::render) fn render_affine_gray_in_region(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
) -> GrayImage {
    let mut output = GrayImage::new(width, height, 255);
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        let dst_start = (left - translate_x).clamp(0, width as isize) as usize;
        let dst_end = (right - translate_x).clamp(dst_start as isize, width as isize) as usize;
        if dst_start < dst_end {
            let src_start = (dst_start as isize + translate_x) as usize;
            let len = dst_end - dst_start;
            output
                .data_mut()
                .par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, row)| {
                    let source_y = y as isize + translate_y;
                    if source_y < top || source_y >= bottom {
                        return;
                    }
                    let src_row = source.row(source_y as usize);
                    row[dst_start..dst_end].copy_from_slice(&src_row[src_start..src_start + len]);
                });
        }
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.stride();
    output
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            let render_border =
                |slice: &mut [u8], mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS]| {
                    for target in slice {
                        let mut sum = 0u32;
                        for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                            sum += u32::from(sample_bilinear_white_in_region(
                                source, *sample_x, *sample_y, left, right, top, bottom,
                            ));
                            *sample_x += step_x;
                            *sample_y += step_y;
                        }
                        *target = (sum / taps as u32) as u8;
                    }
                };
            render_border(&mut row[..interior_start], &mut mapped);
            if taps == 1 {
                render_interior_1tap_single(
                    &mut row[interior_start..interior_end],
                    source_data,
                    source_stride,
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else if taps == 4 {
                render_interior_4tap_single(
                    &mut row[interior_start..interior_end],
                    source_data,
                    source_stride,
                    source.height(),
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else {
                for target in &mut row[interior_start..interior_end] {
                    let mut sum = 0u32;
                    for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column;
                        let top = &source_data[base..base + 2];
                        let bottom = &source_data[base + source_stride..base + source_stride + 2];
                        let top_value = f32::from(top[0])
                            + (f32::from(top[1]) - f32::from(top[0])) * fraction_x;
                        let bottom_value = f32::from(bottom[0])
                            + (f32::from(bottom[1]) - f32::from(bottom[0])) * fraction_x;
                        sum += (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32;
                        *sample_x += step_x;
                        *sample_y += step_y;
                    }
                    *target = (sum / taps as u32) as u8;
                }
            }
            render_border(&mut row[interior_end..], &mut mapped);
        });
    output
}

fn render_affine_gray_in_region_with_paper_fill(
    source: &GrayImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
    paper_shortfall: u16,
) -> GrayImage {
    let outside_fill = (255 - paper_shortfall) as u8;
    let mut output = GrayImage::new(width, height, outside_fill);
    if width == 0 || height == 0 {
        return output;
    }
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        let dst_start = (left - translate_x).clamp(0, width as isize) as usize;
        let dst_end = (right - translate_x).clamp(dst_start as isize, width as isize) as usize;
        if dst_start < dst_end {
            let src_start = (dst_start as isize + translate_x) as usize;
            let len = dst_end - dst_start;
            output
                .data_mut()
                .par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, row)| {
                    let source_y = y as isize + translate_y;
                    if source_y < top || source_y >= bottom {
                        return;
                    }
                    let src_row = source.row(source_y as usize);
                    row[dst_start..dst_end].copy_from_slice(&src_row[src_start..src_start + len]);
                });
        }
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.stride();
    output
        .data_mut()
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            let render_border =
                |slice: &mut [u8], mapped: &mut [(f64, f64); MAX_SAMPLE_OFFSETS]| {
                    for target in slice {
                        let mut sum = 0u32;
                        let mut outside_sum = 0u32;
                        for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                            let (gray_tap, outside_tap) =
                                sample_bilinear_white_and_outside_in_region(
                                    source, *sample_x, *sample_y, left, right, top, bottom,
                                );
                            sum += u32::from(gray_tap);
                            outside_sum += u32::from(outside_tap);
                            *sample_x += step_x;
                            *sample_y += step_y;
                        }
                        let gray = (sum / taps as u32) as u8;
                        *target = if outside_sum == 0 {
                            gray
                        } else {
                            let outside = (outside_sum / taps as u32) as u8;
                            gray.saturating_sub(
                                ((u16::from(outside) * paper_shortfall + 127) / 255) as u8,
                            )
                        };
                    }
                };
            render_border(&mut row[..interior_start], &mut mapped);
            if taps == 1 {
                render_interior_1tap_single(
                    &mut row[interior_start..interior_end],
                    source_data,
                    source_stride,
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else if taps == 4 {
                render_interior_4tap_single(
                    &mut row[interior_start..interior_end],
                    source_data,
                    source_stride,
                    source.height(),
                    &mut mapped,
                    step_x,
                    step_y,
                );
            } else {
                for target in &mut row[interior_start..interior_end] {
                    let mut sum = 0u32;
                    for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column;
                        let top = &source_data[base..base + 2];
                        let bottom = &source_data[base + source_stride..base + source_stride + 2];
                        let top_value = f32::from(top[0])
                            + (f32::from(top[1]) - f32::from(top[0])) * fraction_x;
                        let bottom_value = f32::from(bottom[0])
                            + (f32::from(bottom[1]) - f32::from(bottom[0])) * fraction_x;
                        sum += (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32;
                        *sample_x += step_x;
                        *sample_y += step_y;
                    }
                    *target = (sum / taps as u32) as u8;
                }
            }
            render_border(&mut row[interior_end..], &mut mapped);
        });
    output
}

#[inline]
fn sample_bilinear_white_and_outside_in_region(
    source: &GrayImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> (u8, u8) {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    if x0 + 1 < left || x0 >= right || y0 + 1 < top || y0 >= bottom {
        return (255, 255);
    }
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    if x0 >= left && x0 + 1 < right && y0 >= top && y0 + 1 < bottom {
        let sx = x0 as usize;
        let sy = y0 as usize;
        let top_row =
            f64::from(source.get(sx, sy)) * (1.0 - fx) + f64::from(source.get(sx + 1, sy)) * fx;
        let bottom_row = f64::from(source.get(sx, sy + 1)) * (1.0 - fx)
            + f64::from(source.get(sx + 1, sy + 1)) * fx;
        let gray = (top_row * (1.0 - fy) + bottom_row * fy)
            .round()
            .clamp(0.0, 255.0) as u8;
        return (gray, 0);
    }
    let sample_pair = |sx: isize, sy: isize| -> (f64, f64) {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            (255.0, 255.0)
        } else {
            (f64::from(source.get(sx as usize, sy as usize)), 0.0)
        }
    };
    let (g00, o00) = sample_pair(x0, y0);
    let (g10, o10) = sample_pair(x0 + 1, y0);
    let (g01, o01) = sample_pair(x0, y0 + 1);
    let (g11, o11) = sample_pair(x0 + 1, y0 + 1);
    let top_row = g00 * (1.0 - fx) + g10 * fx;
    let bottom_row = g01 * (1.0 - fx) + g11 * fx;
    let gray = (top_row * (1.0 - fy) + bottom_row * fy)
        .round()
        .clamp(0.0, 255.0) as u8;
    let outside_top = o00 * (1.0 - fx) + o10 * fx;
    let outside_bottom = o01 * (1.0 - fx) + o11 * fx;
    let outside = (outside_top * (1.0 - fy) + outside_bottom * fy)
        .round()
        .clamp(0.0, 255.0) as u8;
    (gray, outside)
}

#[cfg(test)]
pub(in crate::engine::render) fn interior_column_span(
    starts: &[(f64, f64)],
    step_x: f64,
    step_y: f64,
    width: usize,
    source_width: usize,
    source_height: usize,
) -> (usize, usize) {
    interior_column_span_in_region(
        starts,
        step_x,
        step_y,
        width,
        0,
        source_width as isize,
        0,
        source_height as isize,
    )
}

#[allow(clippy::too_many_arguments)]
fn interior_column_span_in_region(
    starts: &[(f64, f64)],
    step_x: f64,
    step_y: f64,
    width: usize,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> (usize, usize) {
    let axis_span =
        |start: f64, step: f64, low_bound: f64, high_bound: f64| -> Option<(f64, f64)> {
            if high_bound < low_bound {
                return None;
            }
            if step == 0.0 {
                return (start >= low_bound && start <= high_bound)
                    .then_some((f64::NEG_INFINITY, f64::INFINITY));
            }
            let first = (low_bound - start) / step;
            let second = (high_bound - start) / step;
            Some(if step > 0.0 {
                (first, second)
            } else {
                (second, first)
            })
        };
    let mut low = 0.0_f64;
    let mut high = width as f64;
    let low_x = left as f64 + 0.5;
    let high_x = right as f64 - 1.5;
    let low_y = top as f64 + 0.5;
    let high_y = bottom as f64 - 1.5;
    for &(start_x, start_y) in starts {
        match (
            axis_span(start_x, step_x, low_x, high_x),
            axis_span(start_y, step_y, low_y, high_y),
        ) {
            (Some(x_span), Some(y_span)) => {
                low = low.max(x_span.0).max(y_span.0);
                high = high.min(x_span.1).min(y_span.1);
            }
            _ => return (0, 0),
        }
    }
    // One column of slack on each side absorbs the rounding of the span itself.
    let first = (low.ceil().max(0.0) as usize).saturating_add(1);
    let last = (high.floor().max(0.0) as usize)
        .min(width)
        .saturating_sub(1);
    if first < last {
        (first, last)
    } else {
        (0, 0)
    }
}

pub(in crate::engine::render) fn sample_bilinear_white(source: &GrayImage, x: f64, y: f64) -> u8 {
    sample_bilinear_white_in_region(
        source,
        x,
        y,
        0,
        source.width() as isize,
        0,
        source.height() as isize,
    )
}

fn sample_bilinear_white_in_region(
    source: &GrayImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> u8 {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let sample = |sx: isize, sy: isize| -> f64 {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            255.0
        } else {
            f64::from(source.get(sx as usize, sy as usize))
        }
    };
    let top_row = sample(x0, y0) * (1.0 - fx) + sample(x0 + 1, y0) * fx;
    let bottom_row = sample(x0, y0 + 1) * (1.0 - fx) + sample(x0 + 1, y0 + 1) * fx;
    (top_row * (1.0 - fy) + bottom_row * fy)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[cfg(test)]
pub(in crate::engine::render) fn render_affine_rgb(
    source: &RgbImage,
    width: usize,
    height: usize,
    inverse: Affine,
) -> RgbImage {
    render_affine_rgb_in_region(
        source,
        width,
        height,
        inverse,
        Rect::new(0.0, 0.0, source.width() as f64, source.height() as f64),
    )
}

pub(in crate::engine::render) fn render_affine_rgb_in_region(
    source: &RgbImage,
    width: usize,
    height: usize,
    inverse: Affine,
    region: Rect,
) -> RgbImage {
    let mut output = RgbImage::new(width, height, [255; 3]);
    let source_width = source.width() as isize;
    let source_height = source.height() as isize;
    let left = (region.x.floor() as isize).clamp(0, source_width);
    let right = (region.right().ceil() as isize).clamp(left, source_width);
    let top = (region.y.floor() as isize).clamp(0, source_height);
    let bottom = (region.bottom().ceil() as isize).clamp(top, source_height);
    if left >= right || top >= bottom {
        return output;
    }
    if let Some((translate_x, translate_y)) = integer_translation(inverse) {
        output
            .data_mut()
            .par_chunks_mut(width * 3)
            .enumerate()
            .for_each(|(y, row)| {
                let source_y = y as isize + translate_y;
                if source_y < top || source_y >= bottom {
                    return;
                }
                for (x, target) in row.chunks_exact_mut(3).enumerate() {
                    let source_x = x as isize + translate_x;
                    if source_x >= left && source_x < right {
                        target.copy_from_slice(&source.get(source_x as usize, source_y as usize));
                    }
                }
            });
        return output;
    }
    let sample_offsets = adaptive_sample_offsets(inverse);
    let taps = sample_offsets.len();
    let matrix = inverse.matrix;
    let (step_x, step_y) = (matrix[0][0], matrix[1][0]);
    let source_data = source.data();
    let source_stride = source.width() * 3;
    output
        .data_mut()
        .par_chunks_mut(width * 3)
        .enumerate()
        .for_each(|(y, row)| {
            let mut mapped = [(0.0, 0.0); MAX_SAMPLE_OFFSETS];
            for (slot, &(offset_x, offset_y)) in mapped.iter_mut().zip(sample_offsets) {
                let source_y = y as f64 + offset_y;
                *slot = (
                    matrix[0][0] * offset_x + matrix[0][1] * source_y + matrix[0][2],
                    matrix[1][0] * offset_x + matrix[1][1] * source_y + matrix[1][2],
                );
            }
            let (interior_start, interior_end) = interior_column_span_in_region(
                &mapped[..taps],
                step_x,
                step_y,
                width,
                left,
                right,
                top,
                bottom,
            );
            for (x, target) in row.chunks_exact_mut(3).enumerate() {
                let interior = x >= interior_start && x < interior_end;
                let mut sum = [0u32; 3];
                for (sample_x, sample_y) in mapped.iter_mut().take(taps) {
                    if interior {
                        let position_x = *sample_x - 0.5;
                        let position_y = *sample_y - 0.5;
                        let column = position_x as usize;
                        let line = position_y as usize;
                        let fraction_x = (position_x - column as f64) as f32;
                        let fraction_y = (position_y - line as f64) as f32;
                        let base = line * source_stride + column * 3;
                        let top_px = &source_data[base..base + 6];
                        let bottom_px =
                            &source_data[base + source_stride..base + source_stride + 6];
                        for (channel, total) in sum.iter_mut().enumerate() {
                            let top_value = f32::from(top_px[channel])
                                + (f32::from(top_px[channel + 3]) - f32::from(top_px[channel]))
                                    * fraction_x;
                            let bottom_value = f32::from(bottom_px[channel])
                                + (f32::from(bottom_px[channel + 3])
                                    - f32::from(bottom_px[channel]))
                                    * fraction_x;
                            *total +=
                                (top_value + (bottom_value - top_value) * fraction_y + 0.5) as u32;
                        }
                    } else {
                        let sample = sample_bilinear_rgb_white_in_region(
                            source, *sample_x, *sample_y, left, right, top, bottom,
                        );
                        for (channel, total) in sum.iter_mut().enumerate() {
                            *total += u32::from(sample[channel]);
                        }
                    }
                    *sample_x += step_x;
                    *sample_y += step_y;
                }
                for (value, total) in target.iter_mut().zip(sum) {
                    *value = (total / taps as u32) as u8;
                }
            }
        });
    output
}

pub(in crate::engine::render) fn sample_bilinear_rgb_white(
    source: &RgbImage,
    x: f64,
    y: f64,
) -> [u8; 3] {
    sample_bilinear_rgb_white_in_region(
        source,
        x,
        y,
        0,
        source.width() as isize,
        0,
        source.height() as isize,
    )
}

fn sample_bilinear_rgb_white_in_region(
    source: &RgbImage,
    x: f64,
    y: f64,
    left: isize,
    right: isize,
    top: isize,
    bottom: isize,
) -> [u8; 3] {
    let x = x - 0.5;
    let y = y - 0.5;
    let x0 = x.floor() as isize;
    let y0 = y.floor() as isize;
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let sample = |sx: isize, sy: isize| -> [u8; 3] {
        if sx < left || sy < top || sx >= right || sy >= bottom {
            [255; 3]
        } else {
            source.get(sx as usize, sy as usize)
        }
    };
    let samples = [
        sample(x0, y0),
        sample(x0 + 1, y0),
        sample(x0, y0 + 1),
        sample(x0 + 1, y0 + 1),
    ];
    let mut output = [0u8; 3];
    for (channel, target) in output.iter_mut().enumerate() {
        let top_val =
            f64::from(samples[0][channel]) * (1.0 - fx) + f64::from(samples[1][channel]) * fx;
        let bottom_val =
            f64::from(samples[2][channel]) * (1.0 - fx) + f64::from(samples[3][channel]) * fx;
        *target = (top_val * (1.0 - fy) + bottom_val * fy)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_two_pass_render_source_gray(
        source: &GrayImage,
        render_plan: &ComposedRenderPlan,
        width: usize,
        height: usize,
    ) -> GrayImage {
        let mut gray = render_affine_plane(source, render_plan, width, height);
        let beyond = render_affine_plane(
            &GrayImage::new(source.width(), source.height(), 0),
            render_plan,
            width,
            height,
        );
        let paper_shortfall = u16::from(255 - paper_reference(source));
        for (value, &outside) in gray.data_mut().iter_mut().zip(beyond.data()) {
            *value =
                value.saturating_sub(((u16::from(outside) * paper_shortfall + 127) / 255) as u8);
        }
        gray
    }

    fn seeded_gray(width: usize, height: usize, base: u8, span: u8, mut state: u64) -> GrayImage {
        let mut image = GrayImage::new(width, height, base);
        for y in 0..height {
            for x in 0..width {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let delta = ((state >> 32) % u64::from(span.max(1))) as u8;
                image.set(x, y, base.saturating_sub(delta));
            }
        }
        image
    }

    #[test]
    fn single_pass_render_source_gray_is_bit_exact_to_two_pass_affine() {
        let shaded_source = seeded_gray(48, 36, 212, 160, 0x534f_5552_4345_4752);
        let mut white_paper_source = GrayImage::new(48, 36, 255);
        for y in 4..32 {
            for x in 6..42 {
                if (x * 7 + y * 11) % 5 == 0 {
                    white_paper_source.set(x, y, 40 + ((x * 13 + y * 3) % 120) as u8);
                }
            }
        }
        assert!(paper_reference(&shaded_source) < 255);
        assert_eq!(paper_reference(&white_paper_source), 255);

        let full_region = Rect::new(0.0, 0.0, 48.0, 36.0);
        let sub_region = Rect::new(6.0, 4.0, 34.0, 26.0);
        let empty_region = Rect::new(10.0, 10.0, 0.0, 0.0);

        let rotate = Affine::translation(-24.0, -18.0)
            .then(Affine::rotation_radians(3.7_f64.to_radians()))
            .then(Affine::translation(24.0, 18.0));
        let rotate_inv = rotate.inverse().expect("rotation is invertible");
        let skew = Affine {
            matrix: [[1.03, 0.045, -1.7], [-0.032, 0.97, 1.3], [0.0, 0.0, 1.0]],
        };
        let skew_inv = skew.inverse().expect("skew is invertible");
        let downscale = Affine::scaling(0.73, 0.68);
        let downscale_inv = downscale.inverse().expect("scale is invertible");

        let cases: &[(&str, Rect, Affine, Affine, Rect, usize, usize)] = &[
            (
                "identity",
                full_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                full_region,
                48,
                36,
            ),
            (
                "integer_translation_with_outside_border",
                sub_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                Rect::new(-5.0, -4.0, 44.0, 34.0),
                44,
                34,
            ),
            (
                "rotated_and_overscanned",
                sub_region,
                rotate,
                rotate_inv,
                Rect::new(-6.0, -5.0, 48.0, 38.0),
                48,
                38,
            ),
            (
                "skewed_full_region",
                full_region,
                skew,
                skew_inv,
                Rect::new(-4.0, -3.0, 56.0, 44.0),
                56,
                44,
            ),
            (
                "scaled_sub_region",
                sub_region,
                downscale,
                downscale_inv,
                Rect::new(-3.0, -2.0, 36.0, 28.0),
                36,
                28,
            ),
            (
                "empty_region_all_outside",
                empty_region,
                Affine::IDENTITY,
                Affine::IDENTITY,
                Rect::new(0.0, 0.0, 12.0, 10.0),
                12,
                10,
            ),
        ];

        for (source_name, source) in [
            ("shaded", &shaded_source),
            ("white_paper", &white_paper_source),
        ] {
            for &(case_name, region, forward, inverse, output_rect, width, height) in cases {
                let plan = ComposedRenderPlan::new(
                    region,
                    forward,
                    inverse,
                    None,
                    width,
                    height,
                    output_rect,
                );
                let actual = render_source_gray(source, &plan, width, height);
                let expected = reference_two_pass_render_source_gray(source, &plan, width, height);
                assert_eq!(
                    actual.data(),
                    expected.data(),
                    "mismatch on {source_name}/{case_name}"
                );
                let (pair_a, pair_b) = render_affine_gray_pair(
                    &white_paper_source,
                    source,
                    &plan,
                    width,
                    height,
                    None,
                );
                let ref_a = render_affine_plane(&white_paper_source, &plan, width, height);
                assert_eq!(
                    pair_a.data(),
                    ref_a.data(),
                    "pair tonal mismatch on {source_name}/{case_name}"
                );
                assert_eq!(
                    pair_b.data(),
                    expected.data(),
                    "pair routing mismatch on {source_name}/{case_name}"
                );
            }
        }
    }
}
